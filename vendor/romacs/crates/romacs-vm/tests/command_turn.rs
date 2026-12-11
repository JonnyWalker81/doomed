//! The turn pair (`command_loop/turn.rs`, command-loop DESIGN §2.3.1): every
//! command a step runs, and every loop entry's prologue, is a turn opened
//! by `owner--turn-start` and closed by `romacs-turn-end` on every exit,
//! with the outcome it left by.
use romacs_vm::Vm;
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;

/// Owner hooks that log, and commands for each way out of a turn.
const SETUP: &str = r#"(progn
  (defvar ct-log nil)
  (defun ct-start (kind object) (push (list 'start kind object) ct-log))
  (defun ct-end (kind outcome) (push (list 'end kind outcome) ct-log))
  (defun ct-ok () (interactive) (push 'ok ct-log))
  (defun ct-bad () (interactive) (push 'bad ct-log) (error "boom"))
  (defun ct-quit () (interactive) (signal 'quit nil))
  (defun ct-nocatch () (interactive) (throw 'ct-nowhere 1))
  (defun ct-top () (interactive) (top-level))
  (defun ct-gc () (interactive) (garbage-collect) (push (make-list 3 'x) ct-log) (garbage-collect))
  (global-set-key [f5] 'ct-ok)
  (global-set-key [f6] 'ct-bad)
  (global-set-key [f7] 'ct-quit)
  (global-set-key [f8] 'ct-nocatch)
  (global-set-key [f9] 'ct-top)
  (global-set-key [f10] 'ct-gc)
  (global-set-key [f12] 'exit-recursive-edit)
  (setq command-error-function (lambda (data _context _signal) (push (list 'report (car data)) ct-log))))"#;

fn session() -> Vm {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    eval(&mut vm, SETUP);
    vm
}

/// A session whose owner hooks log each turn.
fn logged() -> Vm {
    let mut vm = session();
    eval(&mut vm, "(progn (fset 'owner--turn-start #'ct-start) (fset 'romacs-turn-end #'ct-end))");
    vm
}

fn eval(vm: &mut Vm, source: &str) -> String {
    vm.eval_source(source).and_then(romacs_vm::Local::display).unwrap_or_else(|e| format!("VM-ERROR {e}"))
}

/// The log after a recursive edit reads KEYS.
fn edit(vm: &mut Vm, keys: &str) -> String {
    eval(vm, &format!("(progn (setq ct-log nil unread-command-events '({keys})) (recursive-edit) (reverse ct-log))"))
}

/// Every turn is closed on every exit, its outcome named: a normal end, an
/// error, a quit and a throw with no catch (each reported by the prologue
/// turn the loop re-enters by), and a throw to `exit`. The prologue's KIND
/// is `command`, its object nil; a command's object is its keys.
#[test]
fn every_open_turn_is_closed_on_every_exit() {
    let mut vm = logged();
    assert_eq!(edit(&mut vm, "f5 f6 f7 f8 f12"), "((start command nil) (end command (normal nil)) \
        (start command [f5]) ok (end command (normal nil)) \
        (start command [f6]) bad (end command (error (error \"boom\"))) \
        (start command nil) (report error) (end command (normal nil)) \
        (start command [f7]) (end command (quit)) \
        (start command nil) (report quit) (end command (normal nil)) \
        (start command [f8]) (end command (error (no-catch ct-nowhere 1))) \
        (start command nil) (report no-catch) (end command (normal nil)) \
        (start command [f12]) (end command (throw exit nil)))");
}

/// A host command thrown to `top-level`: its turn closes with the throw,
/// and the prologue turn evaluates `top-level' inside it.
#[test]
fn a_throw_to_top_level_reenters_by_the_prologue_turn() {
    let mut vm = logged();
    let ran = eval(&mut vm, "(progn (setq ct-log nil top-level '(push 'top-level-form ct-log) unread-command-events '(f9))
        (list (romacs--run-host-command) (reverse ct-log)))");
    assert_eq!(ran, "((ct-top) ((start command [f9]) (end command (throw top-level nil)) \
        (start command nil) top-level-form (end command (normal nil))))");
}

/// An embedder's event (`Vm::command_event`) runs its command as a turn,
/// closed on every exit; an error is reported by the prologue turn.
#[test]
fn a_command_event_runs_as_a_turn() {
    let mut vm = logged();
    let out = vm.command_event(romacs_vm::CommandEvent::Named("f5".into())).unwrap();
    assert!(out.signal.is_none(), "{out:?}");
    assert_eq!(eval(&mut vm, "(prog1 (reverse ct-log) (setq ct-log nil))"), "((start command [f5]) ok (end command (normal nil)))");
    let out = vm.command_event(romacs_vm::CommandEvent::Named("f6".into())).unwrap();
    assert_eq!((out.command.as_deref(), out.signal.map(|s| s.condition)), (Some("ct-bad"), Some("error".to_owned())));
    assert_eq!(eval(&mut vm, "(reverse ct-log)"), "((start command [f6]) bad (end command (error (error \"boom\"))) \
        (start command nil) (report error) (end command (normal nil)))");
}

/// An embedder's read past the events it queued, with no host keyboard,
/// ends input at once: no wait for a timer or process to queue more
/// (`romacs--read-batch-wait`), which a timer due soon prolongs and a live
/// process prolongs for as long as it lives. A lone prefix and a key the
/// maps translate into a prefix (Escape, ESC) end so.
#[test]
fn an_embedders_read_past_its_events_ends_at_once() {
    let mut vm = logged();
    eval(&mut vm, "(progn (setq romacs-batch-read-horizon 5) (run-with-timer 4 nil #'ignore)
        (define-key function-key-map [escape] [27]) (global-set-key [27 ?x] 'ct-ok))");
    let ends_at_once = |vm: &mut Vm, event: romacs_vm::CommandEvent| {
        let start = std::time::Instant::now();
        let out = vm.command_event(event.clone()).unwrap();
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "{event:?} waited {:?}", start.elapsed());
        assert_eq!(out.signal.map(|s| s.condition).as_deref(), Some("end-of-file"), "{event:?}");
    };
    ends_at_once(&mut vm, romacs_vm::CommandEvent::Character(24));
    ends_at_once(&mut vm, romacs_vm::CommandEvent::Named("escape".into()));
}

/// The same with a live process and no timer: the batch read would wait
/// for as long as the process lives.
#[test]
fn an_embedders_read_past_its_events_ends_at_once_under_a_live_process() {
    let mut vm = logged();
    assert_eq!(eval(&mut vm, "(progn (setq ct-proc (start-process \"ct-sleep\" nil \"sleep\" \"8\")) (and (process-live-p ct-proc) t))"), "t");
    let start = std::time::Instant::now();
    let out = vm.command_event(romacs_vm::CommandEvent::Character(24)).unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(1), "waited {:?}", start.elapsed());
    assert_eq!(out.signal.map(|s| s.condition).as_deref(), Some("end-of-file"));
    eval(&mut vm, "(delete-process ct-proc)");
}

/// A command that enters a recursive edit reads its keys from the events
/// queued after its own; C-M-c leaves it, and the command ends normally.
/// `this-command` is then the inner command, as in pinned GNU, whose outer
/// command sees `my-inner` (command-loop probes/exits.gnu.out).
#[test]
fn an_embedders_recursive_edit_reads_the_queued_keys() {
    use romacs_vm::CommandEvent::{Character, Named};
    let mut vm = logged();
    eval(&mut vm, "(progn (defun ct-edit () (interactive) (recursive-edit)) (global-set-key [f9] 'ct-edit)
        (global-set-key [134217731] 'exit-recursive-edit) (erase-buffer) (setq ct-log nil))");
    let out = vm.command_keys(&[Named("f9".into()), Character('a' as i64), Character(134_217_731)]).unwrap();
    assert_eq!((out.command.as_deref(), out.signal), (Some("exit-recursive-edit"), None));
    assert_eq!(eval(&mut vm, "(list (buffer-string) (recursion-depth) unread-command-events)"), "(\"a\" 0 nil)");
    // The outer turn opens on f9; the inner C-M-c's turn closes by its throw
    // to `exit`; the outer turn then closes normally, last.
    assert_eq!(eval(&mut vm, "(let ((l (reverse ct-log))) (list (car l) (and (member '(end command (throw exit nil)) l) t) (car (last l))))"),
               "((start command [f9]) t (end command (normal nil)))");
}

/// The same command with nothing queued after it: its recursive edit's read
/// ends input at once, which leaves the edit as a batch read does
/// (`romacs--batch-end-of-input`), and the command ends in that signal.
/// The edit's loop reset `this-command` at its top before that read, so the
/// outcome names no command.
#[test]
fn an_embedders_recursive_edit_with_no_more_keys_ends_in_end_of_file() {
    let mut vm = logged();
    eval(&mut vm, "(progn (setq romacs-batch-read-horizon 5) (run-with-timer 4 nil #'ignore)
        (defun ct-edit () (interactive) (recursive-edit)) (global-set-key [f9] 'ct-edit) (erase-buffer) (setq ct-log nil))");
    let start = std::time::Instant::now();
    let out = vm.command_event(romacs_vm::CommandEvent::Named("f9".into())).unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(1), "waited {:?}", start.elapsed());
    assert_eq!((out.command.as_deref(), out.signal.map(|s| s.condition).as_deref()), (None, Some("end-of-file")));
    assert_eq!(eval(&mut vm, "(recursion-depth)"), "0");
    // The outer turn closes with the end-of-file, then the loop's prologue
    // turn reports it.
    assert_eq!(eval(&mut vm, "(last (reverse ct-log) 4)"),
               "((end command (error (end-of-file \"Error reading from stdin\"))) (start command nil) (report end-of-file) (end command (normal nil)))");
    vm.command_event(romacs_vm::CommandEvent::Character('a' as i64)).unwrap();
    assert_eq!(eval(&mut vm, "(buffer-string)"), "\"a\"");
}

/// A keyboard macro's command that signals: its turn closes, and the error
/// leaves the macro with no prologue turn after it.
#[test]
fn a_macro_error_closes_its_turn_and_leaves() {
    let mut vm = logged();
    let ran = eval(&mut vm, "(progn (setq ct-log nil)
        (condition-case err (execute-kbd-macro [f6]) (error (push (list 'caller (car err)) ct-log)))
        (reverse ct-log))");
    assert_eq!(ran, "((start command nil) (end command (normal nil)) \
        (start command [f6]) bad (end command (error (error \"boom\"))) (caller error))");
}

/// An `owner--turn-start` that signals: the turn's function does not run
/// and `romacs-turn-end` is not called for it; the error is reported as
/// any command's.
#[test]
fn a_failed_turn_start_leaves_the_end_unrun() {
    let mut vm = logged();
    eval(&mut vm, "(defun ct-start (kind object) (when (equal object [f5]) (error \"no start\")) (push (list 'start kind object) ct-log))");
    assert_eq!(edit(&mut vm, "f5 f12"), "((start command nil) (end command (normal nil)) \
        (start command nil) (report error) (end command (normal nil)) \
        (start command [f12]) (end command (throw exit nil)))");
}

/// The shipped hooks are `ignore`, which the turn need not call; an advice
/// or a definition replaces them and runs. A shipped start counts as
/// started: an end redefined alone runs for every turn.
#[test]
fn shipped_hooks_are_skipped_until_replaced() {
    let mut vm = session();
    assert_eq!(eval(&mut vm, "(list (eq (symbol-function 'owner--turn-start) #'ignore) (eq (symbol-function 'romacs-turn-end) #'ignore))"), "(t t)");
    assert_eq!(edit(&mut vm, "f5 f12"), "(ok)");
    eval(&mut vm, "(progn (defun ct-advised (kind object) (push (list 'advised kind object) ct-log)) (advice-add 'owner--turn-start :before #'ct-advised))");
    assert_eq!(edit(&mut vm, "f5 f12"), "((advised command nil) (advised command [f5]) ok (advised command [f12]))");
    eval(&mut vm, "(progn (advice-remove 'owner--turn-start #'ct-advised) (fset 'romacs-turn-end #'ct-end))");
    assert_eq!(edit(&mut vm, "f5 f12"), "((end command (normal nil)) ok (end command (normal nil)) (end command (throw exit nil)))");
}

/// A `command-error-function` that throws to `top-level` from a host
/// command's error report: the report's prologue turn closes with the
/// throw, a second prologue turn evaluates `top-level` once, and the host
/// still resets to idle (GNU's depth-0 catch covers `cmd_error`,
/// keyboard.c:1143).
#[test]
fn a_report_that_throws_to_top_level_reenters_by_the_top_level_turn() {
    let mut vm = logged();
    let ran = eval(&mut vm, "(progn (setq ct-log nil top-level '(push 'top-level-form ct-log) unread-command-events '(f6)
          command-error-function (lambda (data _context _signal) (push (list 'report (car data)) ct-log) (top-level)))
        (list (romacs--run-host-command) this-command (reverse ct-log)))");
    assert_eq!(ran, "((ct-bad error \"boom\") nil ((start command [f6]) bad (end command (error (error \"boom\"))) \
        (start command nil) (report error) (end command (throw top-level nil)) \
        (start command nil) top-level-form (end command (normal nil))))");
}

/// An end hook's own throw replaces the one its turn closed on, as an
/// `unwind-protect` cleanup's does; a heap-valued throw, and the outcome
/// the end hook sees, survive collections that move inside the hook.
#[test]
fn an_end_hook_replaces_the_escape_and_heap_values_survive_it() {
    let mut vm = logged();
    vm.set_gc_moving(true);
    eval(&mut vm, "(progn (defvar ct-replace nil) (defun ct-heap () (interactive) (throw 'ct-out (list 1 (make-string 3 ?x) (vector 2))))
        (global-set-key [f4] 'ct-heap)
        (defun ct-end (kind outcome) (garbage-collect) (push (list 'end kind (copy-tree outcome t)) ct-log) (garbage-collect)
          (when (eq ct-replace 'yes) (throw 'replaced 'r))))");
    let thrown = eval(&mut vm, "(progn (setq ct-log nil unread-command-events '(f4))
        (list (catch 'ct-out (recursive-edit)) (reverse ct-log)))");
    assert_eq!(thrown, "((1 \"xxx\" [2]) ((start command nil) (end command (normal nil)) \
        (start command [f4]) (end command (throw ct-out (1 \"xxx\" [2])))))");
    let replaced = eval(&mut vm, "(progn (setq ct-replace 'yes unread-command-events '(f4))
        (prog1 (catch 'replaced (catch 'ct-out (romacs--run-host-command))) (setq ct-replace nil)))");
    assert_eq!(replaced, "r");
}

/// An end hook that signals on a normal outcome: the error replaces the
/// normal end and is reported by the prologue turn.
#[test]
fn an_end_hook_that_signals_on_a_normal_outcome() {
    let mut vm = logged();
    eval(&mut vm, "(defun ct-end (kind outcome) (push (list 'end kind outcome) ct-log)
        (when (and (eq kind 'command) (equal outcome '(normal nil)) (memq 'ok ct-log) (not (memq 'failed ct-log)))
          (push 'failed ct-log) (error \"end\")))");
    assert_eq!(edit(&mut vm, "f5 f12"), "((start command nil) (end command (normal nil)) \
        (start command [f5]) ok (end command (normal nil)) failed \
        (start command nil) (report error) (end command (normal nil)) \
        (start command [f12]) (end command (throw exit nil)))");
}

/// Both owner hooks are sampled as a turn opens: a command that defines
/// them mid-turn makes no end without a start, and the next turns pair.
#[test]
fn owner_hooks_defined_mid_turn_stay_paired() {
    let mut vm = session();
    eval(&mut vm, "(progn (defun ct-define () (interactive) (push 'define ct-log)
          (fset 'owner--turn-start #'ct-start) (fset 'romacs-turn-end #'ct-end))
        (global-set-key [f3] 'ct-define))");
    assert_eq!(edit(&mut vm, "f3 f5 f12"), "(define (start command [f5]) ok (end command (normal nil)) \
        (start command [f12]) (end command (throw exit nil)))");
}

/// The reading binding of `romacs--reading-command-keys` is restored by
/// the path its watchers need when it is restored, not when it was made: a
/// watcher a sequence-end hook installs runs where it may collect, and its
/// throw replaces the escape the read left by.
#[test]
fn a_watcher_installed_during_the_read_is_run_where_it_may_collect() {
    let mut vm = session();
    eval(&mut vm, "(progn (defvar ct-mode nil)
        (defun ct-unlet (_symbol _new operation _where)
          (when (eq operation 'unlet)
            (let ((before gcs-done)) (garbage-collect) (push (list 'collected (> gcs-done before)) ct-log))
            (remove-variable-watcher 'romacs--reading-command-keys #'ct-unlet)
            (when (eq ct-mode 'replace) (throw 'replacement 'replaced))))
        (defun ct-install () (remove-hook 'romacs--sequence-end-functions #'ct-install)
          (add-variable-watcher 'romacs--reading-command-keys #'ct-unlet)
          (when (eq ct-mode 'replace) (throw 'body 'original))))");
    let normal = eval(&mut vm, "(progn (setq ct-log nil ct-mode nil unread-command-events '(f5))
        (add-hook 'romacs--sequence-end-functions #'ct-install)
        (romacs--command-loop-step) (reverse ct-log))");
    assert_eq!(normal, "((collected t) ok)");
    let replaced = eval(&mut vm, "(progn (setq ct-log nil ct-mode 'replace unread-command-events '(f5))
        (add-hook 'romacs--sequence-end-functions #'ct-install)
        (catch 'replacement (catch 'body (romacs--command-loop-step))))");
    assert_eq!(replaced, "replaced");
}

/// The reading binding is restored by the path its own variable's watchers
/// need, not the reading name's: a sequence-end hook that deletes the alias
/// `romacs--reading-command-keys` was made (as feature unloading does)
/// leaves the binding on the aliased variable, whose watcher runs where it
/// may collect, and its throw replaces the escape the read left by.
#[test]
fn a_binding_whose_alias_the_read_deletes_is_restored_by_its_variable() {
    let mut vm = session();
    eval(&mut vm, "(progn (defvar ct-plain nil) (defvar ct-mode nil)
        (defun ct-unlet (_symbol _new operation _where)
          (when (eq operation 'unlet)
            (let ((before gcs-done)) (garbage-collect) (push (list 'collected (> gcs-done before)) ct-log))
            (when (eq ct-mode 'replace) (throw 'replacement 'replaced))))
        (add-variable-watcher 'ct-plain #'ct-unlet)
        (defun ct-unalias () (remove-hook 'romacs--sequence-end-functions #'ct-unalias)
          (internal-delete-indirect-variable 'romacs--reading-command-keys)
          (when ct-mode (throw 'body 'original)))
        (defun ct-alias (mode) (setq ct-log nil ct-mode mode unread-command-events '(f5))
          (with-no-warnings (defvaralias 'romacs--reading-command-keys 'ct-plain))
          (add-hook 'romacs--sequence-end-functions #'ct-unalias)))");
    let normal = eval(&mut vm, "(progn (ct-alias nil) (romacs--command-loop-step) (reverse ct-log))");
    assert_eq!(normal, "((collected t) ok)");
    let escaped = eval(&mut vm, "(progn (ct-alias 'escape) (list (catch 'body (romacs--command-loop-step)) (reverse ct-log)))");
    assert_eq!(escaped, "(original ((collected t)))");
    let replaced = eval(&mut vm, "(progn (ct-alias 'replace)
        (list (catch 'replacement (catch 'body (romacs--command-loop-step))) (reverse ct-log)))");
    assert_eq!(replaced, "(replaced ((collected t)))");
}

/// A turn closes with the end hook it opened with: a command that reloads
/// the shipped hooks (`romacs-turn-end` back to `ignore`) or removes the
/// end, collecting around it, still has its turn ended by the real end,
/// and later turns see the change.
#[test]
fn a_turn_closes_with_the_end_hook_it_opened_with() {
    for (undo, name) in [("(fset 'romacs-turn-end #'ignore)", "ignore"), ("(fmakunbound 'romacs-turn-end)", "void")] {
        let mut vm = logged();
        vm.set_gc_moving(true);
        eval(&mut vm, &format!("(progn (defun ct-reload () (interactive) (garbage-collect)
              (fset 'owner--turn-start #'ignore) {undo} (garbage-collect) (push 'reload ct-log))
            (global-set-key [f3] 'ct-reload))"));
        assert_eq!(edit(&mut vm, "f3 f5 f12"), "((start command nil) (end command (normal nil)) \
            (start command [f3]) reload (end command (normal nil)) ok)", "end hook made {name} mid-turn");
    }
}

/// An end hook registered by `autoload` is called by its name, as the
/// evaluator loads a named autoload, not as its `(autoload ...)` list.
#[test]
fn an_autoloaded_end_hook_is_loaded_by_name() {
    let mut vm = logged();
    eval(&mut vm, "(let ((file (make-temp-file \"ct-end\" nil \".el\"
          \"(defun romacs-turn-end (kind outcome) (push (list 'loaded-end kind outcome) ct-log))\")))
        (fmakunbound 'romacs-turn-end) (autoload 'romacs-turn-end file))");
    assert_eq!(edit(&mut vm, "f5 f12"), "((start command nil) (loaded-end command (normal nil)) \
        (start command [f5]) ok (loaded-end command (normal nil)) \
        (start command [f12]) (loaded-end command (throw exit nil)))");
}

/// An end hook reached through an alias is resolved as the turn opens: a
/// command that redefines the alias's target (collecting around it) still
/// has its turn ended by the target's definition it opened with.
#[test]
fn an_aliased_end_hooks_target_redefined_mid_turn_still_ends_it() {
    let mut vm = logged();
    vm.set_gc_moving(true);
    eval(&mut vm, "(progn (defun ct-retarget () (interactive) (garbage-collect)
          (fset 'ct-end #'ignore) (garbage-collect) (push 'retarget ct-log))
        (global-set-key [f3] 'ct-retarget))");
    assert_eq!(edit(&mut vm, "f3 f5 f12"), "((start command nil) (end command (normal nil)) \
        (start command [f3]) retarget (end command (normal nil)) (start command [f5]) ok (start command [f12]))");
}

/// A closure end hook whose only reference across its command is the
/// turn's frame (the command removes it, collecting with moving mode) is
/// still the one that ends the turn.
#[test]
fn a_closure_end_hook_held_only_by_its_turn() {
    let mut vm = logged();
    vm.set_gc_moving(true);
    eval(&mut vm, "(progn (fset 'romacs-turn-end (let ((tag (list 'closure-end)))
          (lambda (kind outcome) (push (list (car tag) kind outcome) ct-log))))
        (defun ct-drop () (interactive) (garbage-collect)
          (fmakunbound 'romacs-turn-end) (garbage-collect) (push 'drop ct-log))
        (global-set-key [f3] 'ct-drop))");
    assert_eq!(edit(&mut vm, "f3 f5 f12"), "((start command nil) (closure-end command (normal nil)) \
        (start command [f3]) drop (closure-end command (normal nil)) (start command [f5]) ok (start command [f12]))");
}

/// Collections that move (moving mode: every collection compacts) inside a
/// command and the hooks around it, with the mark active: what the step
/// holds across them (the command, the buffer it began in, the turn's
/// keys) is read back from its frames, and the mark tail sees the edit.
#[test]
fn a_collection_inside_the_command_and_the_prologue() {
    let mut vm = logged();
    vm.set_gc_moving(true);
    eval(&mut vm, "(progn (defun ct-edit () (interactive) (garbage-collect) (let (deactivate-mark) (insert \"d\")) (garbage-collect))
        (global-set-key [f2] 'ct-edit))");
    let ran = eval(&mut vm, "(progn (setq ct-log nil unread-command-events '(f2 f5 f12)
          post-command-hook (list (lambda () (garbage-collect) (push (list 'post this-command (this-command-keys-vector)) ct-log))))
        (with-temp-buffer
          (set-window-buffer (selected-window) (current-buffer))
          (insert \"abc\") (set-mark 1) (setq mark-active t)
          (let ((activate-mark-hook (list (lambda () (push 'mark-hook ct-log))))) (recursive-edit)))
        (list (reverse ct-log) last-command real-last-command))");
    assert_eq!(ran, "(((start command nil) (post nil []) (end command (normal nil)) \
        (start command [f2]) (post ct-edit [f2]) mark-hook (end command (normal nil)) \
        (start command [f5]) ok (post ct-ok [f5]) (end command (normal nil)) \
        (start command [f12]) (end command (throw exit nil))) ct-ok ct-ok)");
}

/// A keyboard macro that runs itself ends in Lisp's nesting error, not a
/// native stack overflow, after starting many times: each level is a step
/// inside a request.
#[test]
fn a_self_running_macro_ends_in_an_error() {
    let mut vm = logged();
    let ran = eval(&mut vm, "(progn (setq ct-log nil) (fset 'ct-self [f11]) (global-set-key [f11] 'ct-self)
        (list (condition-case err (progn (execute-kbd-macro [f11]) 'returned) (error (car err)))
              (let ((starts 0)) (dolist (entry ct-log) (when (equal entry '(start command [f11])) (setq starts (1+ starts)))) (> starts 10))))");
    assert_eq!(ran, "(excessive-lisp-nesting t)");
}

/// A throw no catch takes, inside a host command, is GNU's `no-catch`
/// signal at the throw, which the command's own condition case sees.
#[test]
fn a_host_command_sees_an_uncaught_throw_as_no_catch() {
    let mut vm = session();
    eval(&mut vm, "(progn (defun ct-uncaught () (interactive)
                            (setq ct-c (condition-case nil (throw 'ct-nowhere 1) (no-catch 'caught))))
                          (global-set-key [f4] 'ct-uncaught)
                          (setq ct-c nil))");
    vm.command_event(romacs_vm::CommandEvent::Named("f4".into())).unwrap();
    assert_eq!(eval(&mut vm, "ct-c"), "caught");
}

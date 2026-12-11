//! The serial two-stream fixture (command-loop DESIGN §2.1): one thread, two input streams whose command steps
//! alternate, each step's command a turn of the turn pair. Each stream keeps
//! its own command context (P17), a heap-valued event in a stream's keys
//! survives a moving collection into that stream's next turn (P18), session
//! services stay shared (P19's serial form), and no context cell leaks
//! across a switch. Streams are switched through `Vm::input_stream_select`,
//! and from Lisp (`romacs--input-stream-select`) where Lisp must switch: in
//! a `let`, a watcher, an interactive spec. B is opened from Lisp
//! (`romacs--input-stream-open`).
use romacs_vm::Vm;
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;

/// Stream A is the first stream; B is opened by `session`.
const A: usize = 0;

/// Turn hooks that log, each with the current stream's number; the commands each step
/// runs; the context cells as one list, and ways to give each a value.
const SETUP: &str = r#"(progn
  (defvar sc-log nil)
  (defvar sc-ring nil)
  (defvar sc-ev nil)
  (defvar sc-watched nil)
  (defconst sc-names '(this-command real-this-command this-original-command last-command real-last-command
                       last-repeatable-command prefix-arg current-prefix-arg last-prefix-arg last-command-event
                       undo-auto--this-command-amalgamating))
  (defun sc-start (kind object) (push (list 'start kind object (romacs--input-stream)) sc-log))
  (defun sc-end (kind outcome) (push (list 'end kind outcome (romacs--input-stream)) sc-log))
  (defun sc-cells () (mapcar #'symbol-value sc-names))
  (defun sc-set-cells (tag)
    (let ((i 0)) (dolist (name sc-names) (set name (intern (format "%s-%d" tag i))) (setq i (1+ i)))))
  (defun sc-foreign (tag)
    (let (found) (dolist (v (sc-cells)) (when (and (symbolp v) (string-prefix-p tag (symbol-name v))) (push v found))) found))
  (defun sc-a () (interactive) (push (list 'a last-command) sc-log))
  (defun sc-b () (interactive) (push (list 'b last-command) sc-log))
  (defun sc-c () (interactive) (push (list 'c last-command current-prefix-arg) sc-log))
  (defun sc-arg () (interactive) (setq prefix-arg '(4)))
  (defun sc-gc () (interactive) (garbage-collect) (push (make-list 3 'sc-garbage) sc-log) (dotimes (_ 200) (make-list 8 'junk)) (garbage-collect))
  (defun sc-keys () (interactive)
    (let ((event (aref (this-command-keys-vector) 0)))
      (push (list 'keys (eq event sc-ev) (equal event (list 'mouse-9 (list (selected-window) 1 '(0 . 0) 0)))) sc-log)))
  (defun sc-kill () (interactive) (kill-new "sc") (setq sc-ring kill-ring) (push (list 'kill num-input-keys) sc-log))
  (defun sc-yank () (interactive) (push (list 'yank (current-kill 0) (eq kill-ring sc-ring) num-input-keys) sc-log))
  (defun sc-look () (interactive) (push (list 'command (sc-foreign "a-")) sc-log))
  (defun sc-switch () (interactive)
    (push (condition-case err (list 'switched (romacs--input-stream-select 1)) (error (list 'refused (cadr err)))) sc-log)
    (push (condition-case err (list 'opened (romacs--input-stream-open)) (error (list 'refused (cadr err)))) sc-log))
  (global-set-key [f1] 'sc-a)
  (global-set-key [f2] 'sc-b)
  (global-set-key [f3] 'sc-c)
  (global-set-key [f4] 'sc-arg)
  (global-set-key [f5] 'sc-gc)
  (global-set-key [f6] 'sc-keys)
  (global-set-key [f7] 'sc-kill)
  (global-set-key [f8] 'sc-yank)
  (global-set-key [f10] 'sc-look)
  (global-set-key [f11] 'sc-switch)
  (global-set-key [mouse-9] 'sc-a)
  (fset 'owner--turn-start #'sc-start)
  (fset 'romacs-turn-end #'sc-end))"#;

/// A session with streams A and B, every collection moving: B's number.
fn session(vm: &mut Vm) -> usize {
    eval(vm, SETUP);
    vm.set_gc_moving(true);
    let b: usize = eval(vm, "(romacs--input-stream-open)").parse().expect("a stream number");
    assert_eq!(b, 1);
    b
}

fn eval(vm: &mut Vm, source: &str) -> String {
    vm.eval_source(source).and_then(romacs_vm::Local::display).unwrap_or_else(|e| format!("VM-ERROR {e}"))
}

fn select(vm: &mut Vm, stream: usize) {
    vm.input_stream_select(stream).expect("no read or step runs between steps");
}

/// One command step on STREAM reading KEY, as the P1 rig runs one: its log.
fn step(vm: &mut Vm, stream: usize, key: &str) -> String {
    select(vm, stream);
    eval(vm, &format!("(progn (setq sc-log nil unread-command-events '({key})) (romacs--command-loop-step) (reverse sc-log))"))
}

/// The context cells as Lisp on STREAM reads them, outside any turn.
fn cells(vm: &mut Vm, stream: usize) -> String {
    select(vm, stream);
    eval(vm, "(sc-cells)")
}

/// TAG-0 .. TAG-10, each cell's own value.
fn tagged(tag: &str) -> String {
    format!("({})", (0..11).map(|i| format!("{tag}-{i}")).collect::<Vec<_>>().join(" "))
}

/// Requirement 1: one thread, two streams alternating, each step's command
/// a turn of the turn pair, opened and closed on its own stream (the
/// number each hook logs).
#[test]
fn streams_alternate_turns_through_the_turn_pair() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    assert_eq!(step(&mut vm, A, "f1"), "((start command [f1] 0) (a nil) (end command (normal nil) 0))");
    assert_eq!(step(&mut vm, b, "f2"), "((start command [f2] 1) (b nil) (end command (normal nil) 1))");
    assert_eq!(step(&mut vm, A, "f1"), "((start command [f1] 0) (a sc-a) (end command (normal nil) 0))");
    assert_eq!(step(&mut vm, b, "f2"), "((start command [f2] 1) (b sc-b) (end command (normal nil) 1))");
}

/// Requirement 2, P17: each stream's `last-command` and the rest of its
/// context are its own: all eleven cells, each holding a value of its own on
/// each stream, its keys and where its single command's keys start
/// (`InputStream::single_key_start`, D4's twelfth cell).
#[test]
fn each_streams_context_cells_are_its_own() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    step(&mut vm, A, "f1");
    let a_cells = cells(&mut vm, A);
    step(&mut vm, b, "f2");
    assert_eq!(cells(&mut vm, A), a_cells, "B's step left A's cells as they were");
    assert_eq!(step(&mut vm, A, "f3"), "((start command [f3] 0) (c sc-a nil) (end command (normal nil) 0))");
    assert_eq!(step(&mut vm, b, "f3"), "((start command [f3] 1) (c sc-b nil) (end command (normal nil) 1))");
    // A prefix argument set on A is A's next command's, not B's.
    step(&mut vm, A, "f4");
    assert_eq!(step(&mut vm, b, "f3"), "((start command [f3] 1) (c sc-c nil) (end command (normal nil) 1))");
    assert_eq!(step(&mut vm, A, "f3"), "((start command [f3] 0) (c sc-arg (4)) (end command (normal nil) 0))");
    select(&mut vm, A);
    assert_eq!(eval(&mut vm, "last-prefix-arg"), "(4)");
    select(&mut vm, b);
    assert_eq!(eval(&mut vm, "last-prefix-arg"), "nil");
    // Every cell a value of its own on each stream, read back across switches.
    select(&mut vm, A);
    eval(&mut vm, "(sc-set-cells \"a\")");
    select(&mut vm, b);
    eval(&mut vm, "(sc-set-cells \"b\")");
    assert_eq!(cells(&mut vm, A), tagged("a"));
    assert_eq!(cells(&mut vm, b), tagged("b"));
    assert_eq!(cells(&mut vm, A), tagged("a"));
    // The keys: A's two keys, its single command starting after the first;
    // B's one key, at its start.
    select(&mut vm, A);
    eval(&mut vm, "(progn (setq unread-command-events '(f1)) (read-key-sequence nil)
        (setq unread-command-events '((t . f2))) (read-key-sequence nil t))");
    select(&mut vm, b);
    eval(&mut vm, "(progn (setq unread-command-events '(f3)) (read-key-sequence nil))");
    assert_eq!((vm.input_stream_single_key_start(A), vm.input_stream_single_key_start(b)), (Some(1), Some(0)));
    assert_eq!(eval(&mut vm, "(this-command-keys-vector)"), "[f3]");
    select(&mut vm, A);
    assert_eq!(eval(&mut vm, "(this-command-keys-vector)"), "[f1 f2]");
    step(&mut vm, b, "f2");
    assert_eq!(vm.input_stream_single_key_start(A), Some(1), "B's step left A's start");
    select(&mut vm, A);
    assert_eq!(eval(&mut vm, "(this-command-keys-vector)"), "[f1 f2]", "B's step left A's keys");
}

/// Requirement 3, P18: a cons event in B's keys survives A's turn and the
/// moving collections in it, and is `eq` in B's next turn, its nested
/// payload intact.
#[test]
fn a_cons_event_in_a_streams_keys_survives_a_collection() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    select(&mut vm, b);
    assert_eq!(eval(&mut vm, "(progn (setq sc-ev (list 'mouse-9 (list (selected-window) 1 '(0 . 0) 0))
        unread-command-events (list sc-ev))
        (eq (aref (read-key-sequence nil) 0) sc-ev))"), "t");
    assert_eq!(step(&mut vm, A, "f5"), "((start command [f5] 0) (sc-garbage sc-garbage sc-garbage) (end command (normal nil) 0))");
    assert_eq!(step(&mut vm, b, "f6"), "((start command [f6] 1) (keys t t) (end command (normal nil) 1))");
}

/// The collector marks and rewrites what only an inactive stream holds: a
/// fresh event in B's `last-command-event` cell and another in B's keys,
/// held by nothing else while A's turn collects.
#[test]
fn heap_values_held_only_by_an_inactive_stream_survive() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    select(&mut vm, b);
    eval(&mut vm, "(progn (setq last-command-event (list 'mouse-8 (list (selected-window) 2 (cons 3 4) 5)))
        (setq unread-command-events (list (list 'mouse-9 (list (selected-window) 6 (cons 7 8) 9))))
        (read-key-sequence nil) nil)");
    step(&mut vm, A, "f5");
    select(&mut vm, b);
    assert_eq!(eval(&mut vm, "(list (equal last-command-event (list 'mouse-8 (list (selected-window) 2 (cons 3 4) 5)))
        (equal (this-command-keys-vector) (vector (list 'mouse-9 (list (selected-window) 6 (cons 7 8) 9)))))"), "(t t)");
}

/// Requirement 4, P19's serial form: a service is one for every stream.
/// `kill-new` on A is what `current-kill` gives on B, the same ring, and
/// `num-input-keys` counts both streams' keys.
#[test]
fn shared_services_stay_shared_across_streams() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    assert_eq!(eval(&mut vm, "(progn (fmakunbound 'menu-bar-update-yank-menu) (setq kill-ring nil kill-ring-yank-pointer nil)
        (fboundp 'menu-bar-update-yank-menu))"), "nil");
    let killed = step(&mut vm, A, "f7");
    let count: i64 = killed.split("(kill ").nth(1).and_then(|rest| rest.split(')').next()).and_then(|n| n.parse().ok()).expect("count");
    assert_eq!(step(&mut vm, b, "f8"), format!("((start command [f8] 1) (yank \"sc\" t {}) (end command (normal nil) 1))", count + 1));
}

/// Requirement 5: no context cell leaks across a switch. Each stream's
/// cells hold values of their own; B sees none of A's in its pre-command
/// hook, its command, after its turn closed (its `boundary()` run), or from
/// Lisp outside a turn; and A's are intact when it is current again, and
/// after A's own turn B's are as B's turn left them.
#[test]
fn no_cell_leaks_across_a_switch() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    select(&mut vm, A);
    eval(&mut vm, "(sc-set-cells \"a\")");
    select(&mut vm, b);
    eval(&mut vm, "(sc-set-cells \"b\")");
    eval(&mut vm, "(setq pre-command-hook (list (lambda () (push (list 'pre (sc-foreign \"a-\")) sc-log))))");
    assert_eq!(step(&mut vm, b, "f10"), "((start command [f10] 1) (pre nil) (command nil) (end command (normal nil) 1))");
    eval(&mut vm, "(setq pre-command-hook nil)");
    assert_eq!(eval(&mut vm, "(sc-foreign \"a-\")"), "nil");
    let b_cells = cells(&mut vm, b);
    assert_eq!(cells(&mut vm, A), tagged("a"));
    step(&mut vm, A, "f1");
    assert_eq!(cells(&mut vm, b), b_cells, "A's turn left B's cells as B's turn left them");
}

/// Opening or switching streams is refused while a command step runs, whose
/// later writes would go to the other stream, and while a read is in
/// progress; the stream stays, and a refused open takes no number.
#[test]
fn switching_is_refused_while_a_step_runs_or_a_read_is_live() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    let refused = "(refused \"Cannot open or switch input streams while a command is being read or run\")";
    assert_eq!(step(&mut vm, A, "f11"), format!("((start command [f11] 0) {refused} {refused} (end command (normal nil) 0))"));
    assert_eq!(vm.input_stream_select(A), Ok(A), "A stayed current");
    assert_eq!(eval(&mut vm, "(progn (setq sc-log nil unread-command-events '(?x))
        (let ((input-method-function (lambda (key)
                (push (condition-case nil (romacs--input-stream-select 1) (error 'refused)) sc-log)
                (push (condition-case nil (romacs--input-stream-open) (error 'refused)) sc-log)
                (list key))))
          (read-event nil t))
        sc-log)"), "(refused refused)");
    assert_eq!(vm.input_stream_select(A), Ok(A), "A stayed current");
    assert_eq!(eval(&mut vm, "(romacs--input-stream-open)"), (b + 1).to_string(), "the refusals took no number");
}

/// A `let` of a context cell restores the stream it was made on, even when
/// another stream is current at its end, by a throw or normally, and its
/// watchers see one `set` for the restore (GNU's `let.where.kbd`).
#[test]
fn a_let_restores_the_stream_it_was_made_on() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    select(&mut vm, A);
    eval(&mut vm, "(progn (setq last-command 'sc-a-old)
        (add-variable-watcher 'last-command (lambda (_s value op where) (push (list value op where) sc-watched))))");
    assert_eq!(eval(&mut vm, "sc-watched"), "nil");
    eval(&mut vm, "(catch 'out (let ((last-command 'sc-bound)) (romacs--input-stream-select 1)
        (setq unread-command-events '(f1)) (romacs--command-loop-step) (throw 'out nil)))");
    assert_eq!(eval(&mut vm, "last-command"), "sc-a", "B's own, as its step rotated it");
    assert_eq!(eval(&mut vm, "(reverse sc-watched)"), "((sc-bound let nil) (sc-a-old set nil))");
    select(&mut vm, A);
    assert_eq!(eval(&mut vm, "last-command"), "sc-a-old");
    // A normal unbind, made on B and ended on A.
    select(&mut vm, b);
    eval(&mut vm, "(setq sc-watched nil)");
    eval(&mut vm, "(let ((last-command 'sc-bound-b)) (romacs--input-stream-select 0)
        (setq unread-command-events '(f2)) (romacs--command-loop-step))");
    assert_eq!(eval(&mut vm, "last-command"), "sc-b", "A's own, as its step rotated it");
    assert_eq!(eval(&mut vm, "(reverse sc-watched)"), "((sc-bound-b let nil) (sc-a set nil))");
    select(&mut vm, b);
    assert_eq!(eval(&mut vm, "last-command"), "sc-a");
}

/// A `let` binds the stream it is made on even when its watcher switches
/// streams before the store: A holds the bound value, B never does, on a
/// normal end and a throw.
#[test]
fn a_let_whose_watcher_switches_binds_its_own_stream() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    for exit in ["(list last-command)", "(throw 'sc-out (list last-command))"] {
        select(&mut vm, A);
        eval(&mut vm, "(setq last-command 'sc-a-lc)");
        select(&mut vm, b);
        eval(&mut vm, "(setq last-command 'sc-b-lc)");
        select(&mut vm, A);
        let switch = "(lambda (_s _v op _w) (when (eq op 'let) (romacs--input-stream-select 1)))";
        let body = eval(&mut vm, &format!("(let ((watch {switch})) (add-variable-watcher 'last-command watch)
            (unwind-protect (catch 'sc-out (let ((last-command 'sc-temporary)) {exit}))
              (remove-variable-watcher 'last-command watch)))"));
        assert_eq!(body, "(sc-b-lc)", "the body reads B, which the watcher made current: {exit}");
        assert_eq!(eval(&mut vm, "last-command"), "sc-b-lc", "B never held A's binding: {exit}");
        select(&mut vm, A);
        assert_eq!(eval(&mut vm, "last-command"), "sc-a-lc", "A's binding restored: {exit}");
    }
}

/// Nested bindings of one cell on both streams: each restores its own
/// stream, and `default-toplevel-value` and `set-default-toplevel-value`
/// on a stream reach that stream's oldest binding only.
#[test]
fn nested_bindings_on_both_streams_keep_their_own_toplevel() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    select(&mut vm, A);
    eval(&mut vm, "(setq this-command 'sc-a-top)");
    select(&mut vm, b);
    eval(&mut vm, "(setq this-command 'sc-b-top)");
    select(&mut vm, A);
    let inner = eval(&mut vm, "(let ((this-command 'sc-a1)) (romacs--input-stream-select 1)
        (let ((this-command 'sc-b1))
          (prog1 (list this-command (default-toplevel-value 'this-command)
                       (progn (set-default-toplevel-value 'this-command 'sc-b-new) (default-toplevel-value 'this-command))
                       (progn (romacs--input-stream-select 0) this-command) (default-toplevel-value 'this-command))
            (romacs--input-stream-select 1))))");
    assert_eq!(inner, "(sc-b1 sc-b-top sc-b-new sc-a1 sc-a-top)");
    assert_eq!(eval(&mut vm, "this-command"), "sc-b-new", "B's binding restored B's new toplevel");
    select(&mut vm, A);
    assert_eq!(eval(&mut vm, "this-command"), "sc-a-top", "A's binding restored A's");
    select(&mut vm, b);
}

/// The debugger's view of nested bindings on both streams: `backtrace-eval`
/// unrewinds each binding in its own stream and rewinds it after, and
/// `backtrace--locals` shows each frame its own stream's binding.
#[test]
fn the_debugger_unwinds_and_rewinds_each_stream() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    select(&mut vm, A);
    eval(&mut vm, "(setq this-command 'sc-a-top)");
    select(&mut vm, b);
    eval(&mut vm, "(setq this-command 'sc-b-top)");
    select(&mut vm, A);
    let seen = eval(&mut vm, "(progn
      (defun sc-inner () (list (backtrace-eval 'this-command 1 'sc-inner) (backtrace-eval 'this-command 2 'sc-inner) this-command
                               (backtrace--locals 1 'sc-inner) (backtrace--locals 2 'sc-inner)))
      (defun sc-mid () (let ((this-command 'sc-b-bound)) (sc-inner)))
      (defun sc-top () (let ((this-command 'sc-a-bound)) (romacs--input-stream-select 1) (sc-mid)))
      (sc-top))");
    assert_eq!(seen, "(sc-b-top sc-b-top sc-b-bound ((this-command . sc-b-bound)) ((this-command . sc-a-bound)))");
    assert_eq!(eval(&mut vm, "this-command"), "sc-b-top");
    select(&mut vm, A);
    assert_eq!(eval(&mut vm, "this-command"), "sc-a-top", "A's binding unwound, rewound and restored in A");
    select(&mut vm, b);
}

/// `call-interactively` restores the command variables it saved into the
/// stream it saved them from: an interactive spec that switches to B leaves
/// A's values in A, and the command sees B's.
#[test]
fn call_interactively_restores_the_stream_it_saved() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    let b = session(&mut vm);
    select(&mut vm, A);
    eval(&mut vm, "(setq this-command 'sc-a-tc this-original-command 'sc-a-oc real-this-command 'sc-a-rc last-command 'sc-a-lc)");
    select(&mut vm, b);
    eval(&mut vm, "(setq this-command 'sc-b-tc this-original-command 'sc-b-oc real-this-command 'sc-b-rc last-command 'sc-b-lc)");
    select(&mut vm, A);
    let ran = eval(&mut vm, "(progn
      (defun sc-ci (_x) (interactive (progn (romacs--input-stream-select 1) (list 1)))
        (list this-command this-original-command real-this-command last-command))
      (call-interactively 'sc-ci))");
    assert_eq!(ran, "(sc-b-tc sc-b-oc sc-b-rc sc-b-lc)");
    select(&mut vm, A);
    assert_eq!(eval(&mut vm, "(list this-command this-original-command real-this-command last-command)"), "(sc-a-tc sc-a-oc sc-a-rc sc-a-lc)");
}

/// A world image keeps the context cells and which stream is current. A
/// build switches no streams (`a_build_opens_and_switches_no_input_streams`),
/// so an image holds stream A, current, with a heap value built into its
/// cell; streams open after the restore as ever.
#[test]
fn a_world_image_keeps_the_cells_and_the_selection() {
    let mut vm = gnu_lisp::gnu_lisp_with("(setq last-command (list 'sc-a-heap 1))");
    // In the `gnu` target, whose allocator is the world arena, the session
    // is the restored image's, not a boot from source.
    assert!(!romacs_vm::world::arena::serves_heap() || romacs_vm::world::arena::mapped_image().is_some(), "restored from a world");
    assert_eq!(eval(&mut vm, "(list last-command (romacs--input-stream))"), "((sc-a-heap 1) 0)");
    let b: usize = eval(&mut vm, "(romacs--input-stream-open)").parse().expect("a stream number");
    select(&mut vm, b);
    assert_eq!(eval(&mut vm, "last-command"), "nil");
    select(&mut vm, A);
    assert_eq!(eval(&mut vm, "last-command"), "(sc-a-heap 1)");
}

//! The host's command and its wait in Rust (prims/keyboard.rs `host_command`,
//! command_loop/idle.rs `event`) against the Lisp they replaced, kept here as
//! a fixture: the same session runs each case through both and sees the same
//! value, reports, hook calls, debugger frames and recorded signaling
//! function. The host's wait is held to what its Lisp did.
use romacs_vm::Vm;
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;

/// The Lisp `romacs--host-command` was, and commands for each way out.
const SETUP: &str = r#"(progn
  (defvar hp-log nil)
  (defun hp-old-host-command ()
    (let ((error nil) (thrown t))
      (catch 'top-level
        (condition-case data
            (romacs--note-signals #'romacs--command-loop-step)
          ((debug t) (setq error data)))
        (when error (romacs--command-loop-prologue (list 'error error)))
        (setq thrown nil))
      (when thrown (romacs--command-loop-prologue 'top-level))
      (prog1 (cons this-command error)
        (romacs--command-loop-top))))
  (defun hp-ok () (interactive) (push 'ok hp-log))
  (defun hp-bad () (interactive) (push 'bad hp-log) (error "boom"))
  (defun hp-car () (interactive) (car 1))
  (defun hp-user () (interactive) (user-error "no"))
  (defun romacs--hp-half () (car 2))
  (defun hp-half () (interactive) (romacs--hp-half))
  (defun hp-quit () (interactive) (signal 'quit nil))
  (defun hp-nocatch () (interactive) (throw 'hp-nowhere 1))
  (defun hp-top () (interactive) (top-level))
  (global-set-key [f5] 'hp-ok)
  (global-set-key [f6] 'hp-bad)
  (global-set-key [f7] 'hp-car)
  (global-set-key [f8] 'hp-user)
  (global-set-key [f9] 'hp-half)
  (global-set-key [f10] 'hp-quit)
  (global-set-key [f11] 'hp-nocatch)
  (global-set-key [f12] 'hp-top)
  (defun hp-frames ()
    (let ((frames nil))
      (mapbacktrace (lambda (_evald function _args _flags) (push function frames)) #'hp-frames)
      (let ((above nil))
        (dolist (f (nreverse frames)) (unless (memq 'romacs--command-loop-step above) (push f above)))
        (nreverse above))))
  (setq top-level '(push 'top-level-form hp-log)
        command-error-function
        (lambda (data context signal) (push (list 'report data context signal) hp-log))))"#;

fn eval(vm: &mut Vm, source: &str) -> String {
    vm.eval_source(source).and_then(romacs_vm::Local::display).unwrap_or_else(|e| format!("VM-ERROR {e}"))
}

/// KEY run by HOST (`romacs--run-host-command` or the fixture): its value,
/// `this-command` after it, and the log.
fn run(vm: &mut Vm, host: &str, key: &str) -> String {
    eval(vm, &format!("(progn (setq hp-log nil unread-command-events '({key}))
        (list ({host}) this-command (reverse hp-log)))"))
}

/// KEY through both hosts, in one session after PREPARE (a second session
/// in the process boots from source, where the step's dispatch takes its
/// Lisp path): the same outcome, which is returned.
fn same(key: &str, prepare: &str) -> String {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    eval(&mut vm, SETUP);
    eval(&mut vm, prepare);
    let native = run(&mut vm, "romacs--run-host-command", key);
    let lisp = run(&mut vm, "hp-old-host-command", key);
    assert_eq!(native, lisp, "{key} after {prepare}: native, then the Lisp it replaced");
    native
}

/// Each way out of a command: a normal end, an error (the report gets the
/// recorded signaling function), a quit, a throw no catch takes, a throw
/// to `top-level`.
#[test]
fn every_exit_matches_the_lisp_host() {
    assert_eq!(same("f5", "nil"), "((hp-ok) nil (ok))");
    assert_eq!(same("f6", "nil"), "((hp-bad error \"boom\") nil (bad (report (error \"boom\") \"\" hp-bad)))");
    same("f7", "nil");
    same("f8", "nil");
    same("f10", "nil");
    same("f11", "nil");
    assert_eq!(same("f12", "nil"), "((hp-top) nil (top-level-form))");
}

/// The signaling function `romacs--note-signaling-function` records: a
/// primitive's, past its Lisp caller; a C half's caller's.
#[test]
fn the_recorded_signaling_function_matches() {
    assert_eq!(same("f7", "nil"), "((hp-car wrong-type-argument listp 1) nil \
        ((report (wrong-type-argument listp 1) \"\" hp-car)))");
    same("f9", "nil");
}

/// `signal-hook-function` hears each signal once, with the same arguments.
#[test]
fn the_signal_hook_matches() {
    let hook = "(setq signal-hook-function (lambda (symbol data) (push (list 'hook symbol data) hp-log)))";
    for key in ["f6", "f7", "f8", "f10"] {
        let ran = same(key, hook);
        assert_eq!(ran.matches("(hook ").count(), 1, "{key}: {ran}");
    }
}

/// The debugger, considered for the `(debug t)` clause: called with the
/// same arguments and the same frames down to the step.
#[test]
fn the_debugger_sees_the_same_frames() {
    let debugger = "(setq debug-on-error t debug-on-quit t
        debugger (lambda (&rest args) (push (list 'debugger args (hp-frames)) hp-log) nil))";
    for key in ["f6", "f7", "f10"] {
        let ran = same(key, debugger);
        assert!(ran.contains("(debugger "), "{key}: {ran}");
    }
}

/// A `command-error-function` that throws to `top-level` from the report
/// (command_turn.rs's case): the command and its error are still returned.
#[test]
fn a_report_that_throws_to_top_level_matches() {
    let report = "(setq command-error-function (lambda (data _context _signal) (push (list 'report (car data)) hp-log) (top-level)))";
    assert_eq!(same("f6", report), "((hp-bad error \"boom\") nil (bad (report error) top-level-form))");
}

/// The host's wait, as its Lisp had it (the pre-change binary's answers):
/// a C-g that quit its redisplay (a quit with no data) is the read's key,
/// which quits a read that does not inhibit quitting; the debugger and the
/// hook hear of it once, and a later error is no quit. A quit with data
/// quits on, the hook hearing that quit too, out of the read at depth 0 and
/// out of a recursive edit first inside one.
#[test]
fn the_hosts_wait_takes_a_c_g_for_the_key() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    eval(&mut vm, SETUP);
    eval(&mut vm, "(progn (setq romacs--host-input t)
        (fset 'romacs--read-host-event (lambda (&rest _) (let ((next (pop hp-queue))) (if (consp next) (signal (car next) (cdr next)) next)))))");
    let cases = [
        ("(setq hp-queue (list '(quit) 97))", "(list (condition-case e (read-event) (t (list 'out e))) (pop hp-queue))", "((out (quit)) 97)"),
        ("(setq hp-queue (list '(quit) 97))", "(let ((inhibit-quit t)) (list (read-event) (read-event)))", "(7 97)"),
        ("(setq hp-log nil hp-queue (list '(quit) 97) debug-on-quit t
            debugger (lambda (&rest args) (push (car args) hp-log) nil)
            signal-hook-function (lambda (s d) (push (list 'hook s d) hp-log)))",
         "(let ((inhibit-quit t)) (list (read-event) (read-event) (condition-case e (error \"after\") (quit 'quit) (error (cadr e))) (reverse hp-log)))",
         "(7 97 \"after\" ((hook quit nil) error (hook error (\"after\"))))"),
        ("(setq hp-log nil hp-queue (list '(quit frame-closed)))",
         "(list (condition-case e (read-event) (quit (list 'out e))) (reverse hp-log))",
         "((out (quit)) ((hook quit (frame-closed)) error (hook quit nil)))"),
        ("(setq hp-log nil debug-on-quit nil signal-hook-function nil hp-queue (list '(quit frame-closed)))",
         "(list (condition-case e (recursive-edit) (quit (list 'quit-out (recursion-depth)))) (recursion-depth))",
         "((quit-out 0) 0)"),
    ];
    for (prepare, form, expected) in cases {
        eval(&mut vm, prepare);
        assert_eq!(eval(&mut vm, form), expected, "{form}");
    }
}

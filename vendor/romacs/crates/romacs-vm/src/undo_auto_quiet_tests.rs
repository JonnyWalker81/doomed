//! The edit funnel's undo-auto notice (`Vm::undo_auto_quiet`, insdel.rs):
//! skipped exactly while `undo-auto--undoable-change` would change nothing.
use crate::Vm;

/// A VM with simple.el's undo-auto bookkeeping, its notice counting the
/// calls it receives in `n1-calls`, and the record the funnel checks; a
/// buffer with undo on, current.
fn vm() -> Vm {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(
        r#"(progn
             (defvar n1-calls 0)
             (defvar undo-auto-current-boundary-timer nil)
             (defvar undo-auto--undoably-changed-buffers nil)
             (defun undo-auto--boundary-ensure-timer ()
               (unless undo-auto-current-boundary-timer
                 (setq undo-auto-current-boundary-timer 'timer)))
             (defun undo-auto--undoable-change ()
               (setq n1-calls (1+ n1-calls))
               (unless (memq (current-buffer) undo-auto--undoably-changed-buffers)
                 (push (current-buffer) undo-auto--undoably-changed-buffers))
               (undo-auto--boundary-ensure-timer))
             (put 'undo-auto--undoable-change 'romacs--undo-auto-definition
                  (symbol-function 'undo-auto--undoable-change))
             (put 'undo-auto--boundary-ensure-timer 'romacs--undo-auto-definition
                  (symbol-function 'undo-auto--boundary-ensure-timer))
             (set-buffer (get-buffer-create "n1"))
             (setq buffer-undo-list nil))"#,
    )
    .unwrap();
    vm
}

fn calls(vm: &mut Vm, source: &str) -> i64 {
    vm.eval_source(source).unwrap();
    vm.eval_source("n1-calls").unwrap().as_integer().unwrap()
}

#[test]
fn the_notice_is_made_until_it_would_change_nothing() {
    let mut vm = vm();
    assert_eq!(calls(&mut vm, r#"(insert "a")"#), 1, "the first change lists the buffer and sets the timer");
    assert_eq!(calls(&mut vm, r#"(insert "b") (delete-region 1 2)"#), 1, "listed, timer set: nothing to change");
}

#[test]
fn a_missing_timer_or_listing_makes_the_notice() {
    let mut vm = vm();
    calls(&mut vm, r#"(insert "a")"#);
    assert_eq!(calls(&mut vm, r#"(setq undo-auto-current-boundary-timer nil) (insert "b")"#), 2);
    assert_eq!(calls(&mut vm, r#"(setq undo-auto--undoably-changed-buffers nil) (insert "c")"#), 3);
    assert_eq!(calls(&mut vm, r#"(let ((undo-auto--undoably-changed-buffers nil)) (insert "d"))"#), 4, "a dynamic binding is what the notice sees");
}

#[test]
fn a_changed_definition_makes_the_notice() {
    let mut vm = vm();
    calls(&mut vm, r#"(insert "a")"#);
    // A redefinition (as advice, tracing and debug-on-entry make) of either.
    assert_eq!(calls(&mut vm, r#"(defalias 'undo-auto--boundary-ensure-timer (lambda () nil)) (insert "b")"#), 2);
    let mut vm = self::vm();
    calls(&mut vm, r#"(insert "a")"#);
    assert_eq!(
        calls(&mut vm, r#"(let ((old (symbol-function 'undo-auto--undoable-change)))
                            (defalias 'undo-auto--undoable-change (lambda () (funcall old))))
                          (insert "b")"#),
        2
    );
}

#[test]
fn no_undo_makes_no_notice() {
    let mut vm = vm();
    assert_eq!(calls(&mut vm, r#"(setq buffer-undo-list t) (insert "a") (insert "b")"#), 0);
}

fn quiet_interiors() -> usize {
    crate::annotations::QUIET_INTERIOR.with(std::cell::Cell::get)
}

/// With undo on, an insertion inside the buffer whose notice would change
/// nothing takes the quiet path, and leaves what the general call leaves:
/// text, point, markers, undo list, modified flag. `insert-and-inherit`
/// takes the general call.
#[test]
fn a_quiet_notice_lets_an_interior_insertion_take_the_quiet_path() {
    let state = r#"(list (buffer-string) (point) (marker-position m-at) (marker-position m-at-t)
                         buffer-undo-list (buffer-modified-p) n1-calls)"#;
    let run = |edit: &str| {
        let mut vm = vm();
        vm.eval_source(r#"(progn (insert "aé€bcd") (undo-boundary) (goto-char 3)
                                 (setq m-at (copy-marker 3) m-at-t (copy-marker 3 t)))"#).unwrap();
        let before = quiet_interiors();
        vm.eval_source(edit).unwrap();
        let quiet = quiet_interiors() - before;
        (vm.eval_source(state).unwrap().display().unwrap(), quiet)
    };
    let (quiet, taken) = run(r#"(insert "xy")"#);
    let (general, untaken) = run(r#"(insert-and-inherit "xy")"#);
    assert_eq!((taken, untaken), (1, 0), "the quiet path took the first and not the second");
    assert_eq!(quiet, general);
}

/// An insertion with undo on, inside the buffer or at its end, prepares
/// once, whether its notice is due (the general call makes it) or would
/// change nothing.
#[test]
fn an_insertion_with_undo_on_prepares_once() {
    for (at, interior) in [("(goto-char 2)", 1), ("(goto-char (point-max))", 0)] {
        let mut vm = vm();
        vm.eval_source(&format!(r#"(progn (insert "abcd") {at})"#)).unwrap();
        for (setup, quiet) in [("(setq undo-auto--undoably-changed-buffers nil)", 0), ("nil", interior)] {
            vm.eval_source(setup).unwrap();
            let (prepares, quiets) = (crate::insdel::prepares(), quiet_interiors());
            vm.eval_source(r#"(insert "x")"#).unwrap();
            assert_eq!((crate::insdel::prepares() - prepares, quiet_interiors() - quiets), (1, quiet), "{at} after {setup}");
        }
        assert_eq!(vm.eval_source("n1-calls").unwrap().as_integer().unwrap(), 2, "{at}: the due notice was made");
    }
}

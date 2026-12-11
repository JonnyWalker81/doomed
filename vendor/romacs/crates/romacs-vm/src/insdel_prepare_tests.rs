//! How many times an insertion prepares its change (`insdel::prepares`):
//! once, whichever path takes it.
use crate::Vm;

fn prepares_of(setup: &str, edit: &str) -> usize {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(&format!("(progn (set-buffer (get-buffer-create \"prep\")) {setup})")).unwrap();
    vm.eval_source(edit).unwrap();
    let before = crate::insdel::prepares();
    vm.eval_source(edit).unwrap();
    crate::insdel::prepares() - before
}

#[test]
fn an_interior_insertion_prepares_once() {
    let setup = r#"(setq buffer-undo-list t) (insert "abcdef") (goto-char 3)"#;
    assert_eq!(prepares_of(setup, r#"(insert "x")"#), 1);
}

#[test]
fn an_insertion_at_the_end_with_nothing_to_run_prepares_once() {
    let setup = r#"(setq buffer-undo-list t) (insert "abcdef")"#;
    assert_eq!(prepares_of(setup, r#"(insert "x")"#), 1);
}

fn quiet_interiors() -> usize {
    crate::annotations::QUIET_INTERIOR.with(std::cell::Cell::get)
}

/// The quiet interior insertion leaves what the general call leaves: text,
/// point, markers of both insertion types around and at point, the modified
/// flag. `insert-and-inherit` takes the general call, and with no
/// properties anywhere inherits nothing: it stores through the same quiet
/// kernel (`Vm::insert_plain`), and through the general one once an
/// overlay away from point is in the buffer, all to the same state.
#[test]
fn a_quiet_interior_insertion_equals_the_general_call() {
    let state = r#"(list (buffer-string) (point) (marker-position m-before) (marker-position m-at)
                         (marker-position m-at-t) (marker-position m-after) (buffer-modified-p))"#;
    let setup = r#"(setq buffer-undo-list t) (insert "aé€bcd") (set-buffer-modified-p nil) (goto-char 4)
                   (setq m-before (copy-marker 2) m-at (copy-marker 4) m-at-t (copy-marker 4 t) m-after (copy-marker 6))"#;
    let run = |edit: &str| {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source(&format!("(progn (set-buffer (get-buffer-create \"q\")) {setup})")).unwrap();
        let (before, plain) = (quiet_interiors(), crate::insdel::plain_inserts());
        vm.eval_source(edit).unwrap();
        let ways = (quiet_interiors() - before, crate::insdel::plain_inserts() - plain);
        (vm.eval_source(state).unwrap().display().unwrap(), ways)
    };
    let (quiet, taken) = run(r#"(insert "xy")"#);
    let (plain, kernel) = run(r#"(insert-and-inherit "xy")"#);
    let (general, untaken) = run(r#"(progn (make-overlay (point-max) (point-max)) (insert-and-inherit "xy"))"#);
    assert_eq!((taken, kernel, untaken), ((1, 0), (0, 1), (0, 0)), "the quiet path, the general call's quiet kernel, its general one");
    assert_eq!(quiet, plain);
    assert_eq!(quiet, general);
}

/// `insert-before-markers' with no Lisp to run stores quietly, as `insert'
/// does, every marker at point (of either insertion type) moved past the
/// text, as the general kernel moves them once an overlay is in the
/// buffer: in the interior and appended at the end, to the same state.
#[test]
fn a_plain_insertion_before_markers_equals_the_general_call() {
    let state = r#"(list (buffer-string) (point) (marker-position m-before) (marker-position m-at)
                         (marker-position m-at-t) (marker-position m-after) (buffer-modified-p) buffer-undo-list)"#;
    for at in [4, 7] {
        let setup = format!(r#"(insert "aé€bcd") (setq buffer-undo-list nil) (set-buffer-modified-p nil) (goto-char {at})
                               (setq m-before (copy-marker 2) m-at (copy-marker {at}) m-at-t (copy-marker {at} t) m-after (copy-marker 6))"#);
        let run = |edit: &str| {
            let mut vm = Vm::new();
            vm.install_lisp_prelude().unwrap();
            vm.eval_source(&format!("(progn (set-buffer (get-buffer-create \"q\")) {setup})")).unwrap();
            let interiors = quiet_interiors();
            vm.eval_source(edit).unwrap();
            (vm.eval_source(state).unwrap().display().unwrap(), quiet_interiors() - interiors)
        };
        let (quiet, taken) = run(r#"(insert-before-markers "xy")"#);
        let (general, untaken) = run(r#"(progn (make-overlay 1 1) (insert-before-markers "xy"))"#);
        let interior = usize::from(at == 4);
        assert_eq!((taken, untaken), (interior, 0), "at {at}: quietly, then by the general kernel");
        assert_eq!(quiet, general, "at {at}");
    }
}

/// A hooked insertion goes through the `insert' call, which stores through
/// the quiet kernel only where the general kernel has nothing more to do:
/// no overlays and text of its own buffer alone; before markers or not
/// where the text has no properties, and in text with properties only an
/// `insert' that inherits nothing and moves no marker past it (its
/// read-only checks made before, as the general call's are). A read-only
/// buffer under `inhibit-read-only' stores quietly; its hooks run in each
/// case.
#[test]
fn a_hooked_insertion_stores_quietly_only_in_plain_text() {
    let run = |setup: &str, edit: &str| {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source(&format!(r#"(progn (set-buffer (get-buffer-create "h")) (setq buffer-undo-list t) (insert "abcdef")
            (setq hook-log nil) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq hook-log (cons b hook-log)))))
            {setup} (setq hook-log nil) (goto-char 3))"#)).unwrap();
        let before = crate::insdel::plain_inserts();
        vm.eval_source(edit).unwrap();
        let ran = vm.eval_source("hook-log").unwrap().display().unwrap();
        (crate::insdel::plain_inserts() - before, ran)
    };
    assert_eq!(run("nil", r#"(insert "xy")"#), (1, "(3)".into()));
    assert_eq!(run("(setq buffer-read-only t)", r#"(let ((inhibit-read-only t)) (insert "xy"))"#), (1, "(3)".into()));
    assert_eq!(run("nil", r#"(insert-before-markers "xy")"#), (1, "(3)".into()));
    assert_eq!(run("(put-text-property 5 6 'face 'bold)", r#"(insert "xy")"#), (1, "(3)".into()));
    assert_eq!(run("(put-text-property 5 6 'read-only t)", r#"(insert "xy")"#), (1, "(3)".into()));
    for (setup, edit) in [("(put-text-property 5 6 'face 'bold)", r#"(insert-and-inherit "xy")"#),
                          ("(put-text-property 5 6 'face 'bold)", r#"(insert-before-markers "xy")"#),
                          ("(make-overlay 5 6)", r#"(insert "xy")"#),
                          (r#"(make-indirect-buffer (current-buffer) "h-indirect")"#, r#"(insert "xy")"#)] {
        assert_eq!(run(setup, edit), (0, "(3)".into()), "{setup} {edit}: the general kernel");
    }
}

#[test]
fn a_read_only_buffer_refuses_an_interior_insertion() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(r#"(progn (set-buffer (get-buffer-create "q")) (setq buffer-undo-list t) (insert "abcd") (goto-char 2) (setq buffer-read-only t))"#).unwrap();
    let refused = vm.eval_source(r#"(condition-case e (progn (insert "x") 'inserted) (buffer-read-only 'refused))"#).unwrap();
    assert_eq!(refused.display().unwrap(), "refused");
}

/// An `insert' into text with properties stores through the quiet kernel
/// and leaves what the general kernel leaves once an overlay is in the
/// buffer: the text and its properties (the new text has none, as `insert'
/// inherits nothing), point and markers; inside a run, at its edges, and
/// after a character whose `read-only' is rear-nonsticky.
#[test]
fn a_plain_insertion_into_text_with_properties_equals_the_general_call() {
    let state = r#"(list (format "%S" (buffer-string)) (point) (marker-position m-at) (marker-position m-at-t) (buffer-modified-p))"#;
    for at in [2, 3, 5, 7] {
        let setup = format!(r#"(insert "abcdef") (put-text-property 2 5 'face 'bold)
                               (put-text-property 5 6 'rear-nonsticky t) (put-text-property 5 6 'read-only t)
                               (setq buffer-undo-list t) (set-buffer-modified-p nil) (goto-char {at})
                               (setq m-at (copy-marker {at}) m-at-t (copy-marker {at} t))"#);
        let run = |edit: &str| {
            let mut vm = Vm::new();
            vm.install_lisp_prelude().unwrap();
            vm.eval_source(&format!("(progn (set-buffer (get-buffer-create \"p\")) {setup})")).unwrap();
            let before = crate::insdel::plain_inserts();
            vm.eval_source(edit).unwrap();
            (vm.eval_source(state).unwrap().display().unwrap(), crate::insdel::plain_inserts() - before)
        };
        let (plain, taken) = run(r#"(insert "xy")"#);
        let (general, untaken) = run(r#"(progn (make-overlay 1 1) (insert "xy"))"#);
        assert_eq!((taken, untaken), (1, 0), "at {at}: quietly, then by the general kernel");
        assert_eq!(plain, general, "at {at}");
    }
}

/// Text that refuses an insertion refuses it whichever kernel would store
/// it: a read-only character before point (rear-sticky, as text is), one
/// after it made front-sticky, one reached through its category, or a
/// default read-only.
#[test]
fn read_only_text_refuses_a_plain_insertion() {
    for setup in ["(put-text-property 2 3 'read-only t)",
                  "(put-text-property 3 4 'front-sticky t) (put-text-property 3 4 'read-only t)",
                  "(put 'ro-category 'read-only t) (put-text-property 2 3 'category 'ro-category)",
                  "(put-text-property 1 2 'face 'bold) (set (make-local-variable 'default-text-properties) '(read-only t))"] {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source(&format!(r#"(progn (set-buffer (get-buffer-create "r")) (setq buffer-undo-list t) (insert "abcdef") {setup} (goto-char 3))"#)).unwrap();
        let refused = vm.eval_source(r#"(condition-case nil (progn (insert "x") (buffer-string)) (text-read-only 'refused))"#).unwrap();
        assert_eq!(refused.display().unwrap(), "refused", "{setup}");
    }
}

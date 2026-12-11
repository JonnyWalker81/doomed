//! A direct call site remembers a closure with captures, optionals or
//! `&rest` (`GENERAL_ENTRY`) and enters it without the generic path for as
//! long as no function cell is written (`Vm::define_function`).
use super::*;

fn text(vm: &mut Vm, source: &str) -> String {
    let value = vm.eval_source_raw(source).unwrap();
    vm.display(value).unwrap()
}

#[test]
fn a_general_closure_at_a_direct_site_skips_the_generic_path() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(let ((captured (list 40)))
           (defalias 'general-g (lambda (x &optional y &rest rest) (list (car captured) x y rest))))
         (defun general-run (i) (general-g i 1 2 3))
         (let ((i 0) (v nil)) (while (< i 1000) (setq v (general-run i)) (setq i (1+ i))) v)",
    );
    assert_eq!(result, "(40 999 1 (2 3))");
    assert!(vm.test_stats.general_hits >= 999, "only {} calls skipped the generic path", vm.test_stats.general_hits);
}

#[test]
fn a_general_entry_sees_each_writer_on_the_next_call() {
    for (writer, expected) in [
        ("(let ((n 40)) (defalias 'general-g (lambda (&rest xs) (cons n xs))))", "(40 2)"),
        ("(fset 'general-g (lambda (x &optional y) (list 'f x y)))", "(f 2 nil)"),
        ("(defun general-g (x) (list 'plain x))", "(plain 2)"),
        ("(defmacro general-g (x) x)", ""),
    ] {
        let mut vm = Vm::new();
        text(
            &mut vm,
            "(let ((n 1)) (defalias 'general-g (lambda (&rest xs) (cons n xs))))
             (defun general-run () (general-g 2)) (general-run) (general-run)",
        );
        assert!(vm.test_stats.general_hits > 0, "fixture never entered a general entry");
        vm.eval_source_raw(writer).unwrap();
        let result = vm.eval_source_raw("(general-run)").and_then(|v| vm.display(v));
        if writer.contains("defmacro") {
            assert_eq!(result, Err("(invalid-function general-g)".into()), "{writer}: {result:?}");
        } else {
            assert_eq!(result, Ok(expected.into()), "stale body after {writer}");
        }
    }
}

#[test]
fn a_running_call_keeps_its_target() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(let ((n 'old))
           (defalias 'general-g (lambda (&rest _) (defalias 'general-g (lambda (&rest _) 'new)) n)))
         (defun general-run () (general-g))
         (list (general-run) (general-run))",
    );
    assert_eq!(result, "(old new)");
}

#[test]
fn a_general_entry_keeps_the_arity_error() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(let ((n 1)) (defalias 'general-g (lambda (a b &rest xs) (list n a b xs))))
         (defun general-run () (condition-case nil (general-g 1) (wrong-number-of-arguments 'arity)))
         (list (general-run) (general-run) (general-run))",
    );
    assert_eq!(result, "(arity arity arity)");
}

#[test]
fn a_general_entry_survives_moving_collections() {
    let mut vm = Vm::new();
    vm.set_collection_floor(1);
    text(
        &mut vm,
        "(let ((captured (list 'kept))) (defalias 'general-g (lambda (&rest xs) (cons (car captured) xs))))
         (defun general-run (i) (general-g (list i) i))",
    );
    let before = vm.heap_stats().collections;
    let result = text(
        &mut vm,
        "(let ((i 0) (v nil)) (while (< i 20050) (setq v (general-run i)) (setq i (1+ i))) v)",
    );
    assert_eq!(result, "(kept (20049) 20049)");
    assert!(vm.heap_stats().collections > before, "moving collector was not exercised");
    assert!(vm.test_stats.general_hits > 20000);
}

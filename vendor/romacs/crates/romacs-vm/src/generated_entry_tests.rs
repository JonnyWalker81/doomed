//! A call site of a generated primitive with no site leaf (a T2 one, as
//! `run-hook-with-args`) remembers it (`GENERATED_ENTRY`) and enters it
//! without the generic path, at a direct site for as long as no function
//! cell is written, at a `funcall` site while it calls the same primitive.
use super::*;

fn text(vm: &mut Vm, source: &str) -> String {
    let value = vm.eval_source_raw(source).unwrap();
    vm.display(value).unwrap()
}

#[test]
fn a_t2_primitive_at_a_direct_site_skips_the_generic_path() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(defvar generated-h nil)
         (defun generated-run (i) (run-hook-with-args 'generated-h i))
         (let ((i 0) (v t)) (while (< i 1000) (setq v (generated-run i)) (setq i (1+ i))) v)",
    );
    assert_eq!(result, "nil");
    assert!(vm.test_stats.generated_hits >= 999, "only {} calls skipped the generic path", vm.test_stats.generated_hits);
}

#[test]
fn a_t2_primitive_at_a_funcall_site_skips_the_generic_path() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(defvar generated-h '(generated-f))
         (defvar generated-n 0)
         (defun generated-f (k) (setq generated-n (+ generated-n k)))
         (defun generated-run (f) (funcall f 'generated-h 1))
         (let ((i 0) (f (symbol-function 'run-hook-with-args)))
           (while (< i 1000) (generated-run f) (setq i (1+ i))))
         generated-n",
    );
    assert_eq!(result, "1000");
    assert!(vm.test_stats.generated_hits >= 999, "only {} calls skipped the generic path", vm.test_stats.generated_hits);
}

#[test]
fn a_generated_entry_sees_a_redefinition_on_the_next_call() {
    let mut vm = Vm::new();
    text(&mut vm, "(defvar generated-h nil) (defun generated-run () (run-hook-with-args 'generated-h 1)) (generated-run) (generated-run)");
    assert!(vm.test_stats.generated_hits > 0, "fixture never entered a generated entry");
    let result = text(
        &mut vm,
        "(let ((original (symbol-function 'run-hook-with-args)))
           (fset 'run-hook-with-args (lambda (&rest args) (cons 'mine args)))
           (prog1 (generated-run) (fset 'run-hook-with-args original)))",
    );
    assert_eq!(result, "(mine generated-h 1)");
    assert_eq!(text(&mut vm, "(generated-run)"), "nil");
}

#[test]
fn a_funcall_of_a_t2_primitive_s_symbol_follows_its_cell() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(defvar generated-h nil)
         (defun generated-run () (funcall 'run-hook-with-args 'generated-h 1))
         (generated-run) (generated-run)
         (let ((original (symbol-function 'run-hook-with-args)))
           (fset 'run-hook-with-args (lambda (&rest args) (cons 'mine args)))
           (prog1 (list (generated-run) (progn (fset 'run-hook-with-args original) (generated-run)))
             (fset 'run-hook-with-args original)))",
    );
    assert_eq!(result, "((mine generated-h 1) nil)");
}

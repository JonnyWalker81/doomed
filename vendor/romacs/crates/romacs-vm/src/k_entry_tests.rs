//! A continuation's call (`K_CODE[0]`, a hook member's) remembers the
//! symbols whose closures it entered (`SymbolEntry`) and enters them again
//! without resolving the symbol, for as long as no function cell is
//! written: a redefinition is seen on the next call, a running call keeps
//! its target, and an alias, a macro, an autoload and a private obarray's
//! symbol are resolved as before.
use super::*;

fn text(vm: &mut Vm, source: &str) -> String {
    match vm.eval_source_raw(source) {
        Ok(value) => vm.display(value).unwrap(),
        Err(error) => format!("error: {error}"),
    }
}

#[test]
fn a_hook_member_called_again_skips_resolving_its_symbol() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(defvar k-entry-h '(k-entry-f)) (defvar k-entry-n 0)
         (defun k-entry-f (k) (setq k-entry-n (+ k-entry-n k)))
         (let ((i 0)) (while (< i 1000) (run-hook-with-args 'k-entry-h 1) (setq i (1+ i))))
         k-entry-n",
    );
    assert_eq!(result, "1000");
    assert!(vm.test_stats.k_entry_hits >= 999, "only {} member calls skipped resolving", vm.test_stats.k_entry_hits);
}

#[test]
fn two_members_taking_turns_each_run_their_own_function() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(defvar k-entry-h '(k-entry-f k-entry-g)) (defvar k-entry-log nil)
         (defun k-entry-f (k) (push (list 'f k) k-entry-log))
         (defun k-entry-g (k) (push (list 'g k) k-entry-log))
         (let ((i 0)) (while (< i 3) (run-hook-with-args 'k-entry-h i) (setq i (1+ i))))
         (nreverse k-entry-log)",
    );
    assert_eq!(result, "((f 0) (g 0) (f 1) (g 1) (f 2) (g 2))");
    // Each keeps its own entry: only their first calls resolve.
    assert!(vm.test_stats.k_entry_hits >= 4, "only {} member calls skipped resolving", vm.test_stats.k_entry_hits);
}

#[test]
fn a_member_redefined_by_an_earlier_one_runs_its_new_definition() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(defvar k-entry-log nil)
         (defun k-entry-b () (push 'old k-entry-log))
         (defun k-entry-a () (fset 'k-entry-b (lambda () (push 'new k-entry-log))))
         (defvar k-entry-h '(k-entry-b k-entry-a k-entry-b))
         (run-hooks 'k-entry-h)
         (nreverse k-entry-log)",
    );
    assert_eq!(result, "(old new)");
}

#[test]
fn a_member_that_redefines_itself_finishes_its_running_call() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(defvar k-entry-log nil) (defvar k-entry-k 0)
         (defun k-entry-x ()
           (setq k-entry-k (1+ k-entry-k))
           (when (= k-entry-k 2) (fset 'k-entry-x (lambda () (push 'new k-entry-log))))
           (push k-entry-k k-entry-log))
         (defvar k-entry-h '(k-entry-x k-entry-x k-entry-x))
         (run-hooks 'k-entry-h)
         (nreverse k-entry-log)",
    );
    assert_eq!(result, "(1 2 new)");
}

#[test]
fn an_alias_member_follows_its_target_through_a_redefinition() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(defvar k-entry-log nil)
         (defun k-entry-t () (push 'one k-entry-log))
         (defalias 'k-entry-al 'k-entry-t)
         (defvar k-entry-h '(k-entry-al k-entry-al))
         (run-hooks 'k-entry-h)
         (defun k-entry-t () (push 'two k-entry-log))
         (run-hooks 'k-entry-h)
         (nreverse k-entry-log)",
    );
    assert_eq!(result, "(one one two two)");
}

#[test]
fn a_private_obarray_member_runs() {
    let mut vm = Vm::new();
    let result = text(
        &mut vm,
        "(defvar k-entry-log nil)
         (let ((s (intern \"k-entry-p\" (obarray-make))))
           (fset s (lambda () (push 'p k-entry-log)))
           (set 'k-entry-h (list s s))
           (run-hooks 'k-entry-h))
         k-entry-log",
    );
    assert_eq!(result, "(p p)");
}

#[test]
fn a_macro_or_autoload_member_fails_as_before() {
    let mut vm = Vm::new();
    let macro_member = text(
        &mut vm,
        "(defmacro k-entry-m () nil) (defvar k-entry-mh '(k-entry-m)) (run-hooks 'k-entry-mh)",
    );
    assert!(macro_member.contains("macro k-entry-m is not callable"), "{macro_member}");
    let autoload_member = text(
        &mut vm,
        "(fset 'k-entry-au '(autoload \"k-entry-no-such-file\" nil nil nil))
         (defvar k-entry-uh '(k-entry-au))
         (condition-case e (run-hooks 'k-entry-uh) (error (car e)))",
    );
    assert_eq!(autoload_member, "file-missing");
}

#[test]
fn remembered_members_survive_moving_collections_inside_them() {
    let mut vm = Vm::new();
    vm.set_collection_floor(1);
    vm.set_gc_moving(true);
    let before = vm.heap_stats().collections;
    let result = text(
        &mut vm,
        "(defvar k-entry-log nil)
         (defun k-entry-c (a) (let ((i 0)) (while (< i 3000) (setq i (1+ i)) (cons i i))) (push a k-entry-log))
         (defvar k-entry-h '(k-entry-c k-entry-c k-entry-c))
         (run-hook-with-args 'k-entry-h (list \"x\" 1))
         k-entry-log",
    );
    assert_eq!(result, "((\"x\" 1) (\"x\" 1) (\"x\" 1))");
    assert!(vm.heap_stats().collections > before, "the members must collect");
}

//! The hook walk and `functionp` find no symbol by name: `lambda' and
//! `autoload', the heads they compare with, are resolved once per VM.
use crate::Vm;

fn eval(vm: &mut Vm, source: &str) -> Result<String, String> {
    vm.eval_source_raw(source).and_then(|v| vm.display(v))
}

#[test]
fn a_hook_walk_and_functionp_find_no_symbol_by_name() {
    let mut vm = Vm::new();
    let setup = "(defvar walk-hook nil)
                 (setq walk-hook (list (lambda (&rest _) nil) (lambda (&rest _) nil)))
                 (fset 'walk-auto '(autoload \"walk-file\" nil nil nil))
                 (run-hook-with-args 'walk-hook 1) (run-hooks 'walk-hook)
                 (list (functionp '(lambda ())) (functionp 'walk-auto))";
    eval(&mut vm, setup).unwrap();
    let before = crate::prim::name_lookups();
    let answer = eval(&mut vm, "(list (run-hook-with-args 'walk-hook 1) (run-hooks 'walk-hook)
                                      (functionp '(lambda ())) (functionp 'walk-auto) (functionp walk-hook))");
    assert_eq!(answer, Ok("(nil nil t t nil)".into()));
    assert_eq!(crate::prim::name_lookups(), before, "a symbol was found by name");
}

// A walk's second and later members are called by `Step::Again`, the
// activation's arguments reused in place.

#[test]
fn a_member_that_edits_the_rest_of_its_list_changes_what_runs() {
    let mut vm = Vm::new();
    let source = "(defvar edit-hook nil) (defvar edit-ran nil)
                  (setq edit-hook (list (lambda (&rest _) (push 'one edit-ran) (setcdr (cdr edit-hook) (list (lambda (&rest _) (push 'added edit-ran)))))
                                        (lambda (&rest _) (push 'two edit-ran))
                                        (lambda (&rest _) (push 'dropped edit-ran))))
                  (run-hook-with-args 'edit-hook 1)
                  (nreverse edit-ran)";
    assert_eq!(eval(&mut vm, source), Ok("(one two added)".into()));
}

#[test]
fn every_member_gets_the_same_arguments_through_moving_collections() {
    let mut vm = Vm::new();
    vm.set_collection_floor(1);
    let before = vm.heap_stats().collections;
    let source = "(defvar same-hook nil) (defvar same-seen nil)
                  (let ((member (lambda (a b) (let ((i 0)) (while (< i 3000) (setq i (1+ i)) (cons i i))) (push (list a b) same-seen))))
                    (setq same-hook (list member member member member)))
                  (run-hook-with-args 'same-hook (list \"x\" 1) (list 2 \"y\"))
                  same-seen";
    let all = "((\"x\" 1) (2 \"y\"))";
    assert_eq!(eval(&mut vm, source), Ok(format!("({all} {all} {all} {all})")));
    assert!(vm.heap_stats().collections > before, "the members must collect");
}

#[test]
fn the_until_modes_stop_where_their_member_says() {
    let mut vm = Vm::new();
    let source = "(defvar until-hook nil) (defvar until-ran nil)
                  (setq until-hook (list (lambda (x) (push 1 until-ran) nil) (lambda (x) (push 2 until-ran) x) (lambda (x) (push 3 until-ran) nil)))
                  (list (run-hook-with-args-until-success 'until-hook 'found) (prog1 (reverse until-ran) (setq until-ran nil))
                        (run-hook-with-args-until-failure 'until-hook 'found) (reverse until-ran))";
    assert_eq!(eval(&mut vm, source), Ok("(found (1 2) nil (1))".into()));
}

#[test]
fn a_wrapped_walk_hands_each_member_to_its_wrapper() {
    let mut vm = Vm::new();
    let source = "(defvar wrap-hook nil) (defvar wrap-seen nil)
                  (setq wrap-hook (list 'car 'cdr 'length))
                  (run-hook-wrapped 'wrap-hook (lambda (f x) (push (funcall f x) wrap-seen) nil) '(1 2 3))
                  (nreverse wrap-seen)";
    assert_eq!(eval(&mut vm, source), Ok("(1 (2 3) 3)".into()));
}

#[test]
fn again_from_a_primitive_body_is_refused() {
    let mut vm = Vm::new();
    let result = eval(&mut vm, "(romacs--t2-again-in-body 'ignore)");
    assert!(result.as_ref().is_err_and(|e| e.contains("outside a continuation")), "{result:?}");
}

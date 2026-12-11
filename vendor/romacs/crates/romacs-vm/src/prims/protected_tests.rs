//! `Step::Protected`, GNU's internal_condition_case for native code, through
//! its test primitive `romacs--t2-protected` (protected_call_test.rs): each
//! member is called under the conditions given; one that signals is
//! reported as `(caught CONDITION . DATA)` and the walk goes on.
use crate::Vm;

fn eval(vm: &mut Vm, source: &str) -> Result<String, String> {
    vm.eval_source_raw(source).and_then(|v| vm.display(v))
}

#[test]
fn a_member_that_signals_is_caught_and_the_walk_goes_on() {
    let mut vm = Vm::new();
    let source = "(romacs--t2-protected '(error)
                    (list (lambda () 1) (lambda () (error \"x %d\" 2)) (lambda () 3)))";
    assert_eq!(eval(&mut vm, source), Ok("(1 (caught error \"x 2\") 3)".into()));
}

#[test]
fn a_throw_passes_through_to_its_catch() {
    let mut vm = Vm::new();
    let source = "(list (catch 'tag (romacs--t2-protected '(error) (list (lambda () (throw 'tag 'thrown)) (lambda () 'never))))
                        (romacs--t2-protected '(error) (list (lambda () 'after))))";
    assert_eq!(eval(&mut vm, source), Ok("(thrown (after))".into()));
}

#[test]
fn a_throw_passes_through_t_to_its_catch() {
    let mut vm = Vm::new();
    let source = "(catch 'tag (romacs--t2-protected t (list (lambda () (throw 'tag 'thrown)) (lambda () 'never))))";
    assert_eq!(eval(&mut vm, source), Ok("thrown".into()));
}

#[test]
fn the_continuation_after_a_normal_return_runs_unprotected() {
    let mut vm = Vm::new();
    // A member returning `signal-in-then' makes the continuation signal.
    let source = "(condition-case e (romacs--t2-protected '(error) (list (lambda () 'signal-in-then)))
                    (error (list 'outer (car (cdr e)))))";
    assert_eq!(eval(&mut vm, source), Ok("(outer \"in then\")".into()));
}

#[test]
fn a_protected_call_inside_a_member_catches_its_own() {
    let mut vm = Vm::new();
    let source = "(romacs--t2-protected '(error)
                    (list (lambda () (romacs--t2-protected '(error) (list (lambda () (error \"inner\")))))
                          (lambda () (error \"outer\"))))";
    assert_eq!(eval(&mut vm, source), Ok("(((caught error \"inner\")) (caught error \"outer\"))".into()));
}

#[test]
fn a_quit_is_caught_by_t_and_passes_error() {
    let mut vm = Vm::new();
    let caught = "(romacs--t2-protected t (list (lambda () (signal 'quit nil)) (lambda () 'next)))";
    assert_eq!(eval(&mut vm, caught), Ok("((caught quit) next)".into()));
    let passed = "(condition-case nil (romacs--t2-protected '(error) (list (lambda () (signal 'quit nil))))
                    (quit 'outer-quit))";
    assert_eq!(eval(&mut vm, passed), Ok("outer-quit".into()));
}

#[test]
fn a_moving_collection_in_the_member_leaves_what_is_caught_intact() {
    let mut vm = Vm::new();
    vm.set_collection_floor(1);
    let before = vm.heap_stats().collections;
    // Garbage first, so what is built after it lies in a region that moves.
    let source = "(let ((i 0)) (while (< i 3000) (setq i (1+ i)) (cons i i)))
                  (let ((kept (list 'kept 1 2)))
                    (list kept
                          (romacs--t2-protected '(error)
                            (list (lambda ()
                                    (let ((i 0)) (while (< i 12000) (setq i (1+ i)) (cons i i)))
                                    (signal 'error (list 'payload (list 'a \"b\") kept)))))))";
    assert_eq!(eval(&mut vm, source), Ok("((kept 1 2) ((caught error payload (a \"b\") (kept 1 2))))".into()));
    assert!(vm.heap_stats().collections > before, "the member must collect");
}

#[test]
fn a_caught_signal_leaves_the_handler_stack_as_it_was() {
    let mut vm = Vm::new();
    // After the protected call, an error outside it reaches the outer
    // `condition-case', not the protected call's spent handler.
    let source = "(condition-case e
                    (progn (romacs--t2-protected '(error) (list (lambda () (error \"one\"))))
                           (error \"two\"))
                    (error (car (cdr e))))";
    assert_eq!(eval(&mut vm, source), Ok("\"two\"".into()));
}

#[test]
fn a_step_is_no_larger_than_a_call() {
    // Every step goes through `take_step` by value; a variant wider than
    // `Call` widened them all and spilled its moves (`every_dispatch_is_a_jump`).
    use crate::{prim::Then, Value};
    let call = std::mem::size_of::<(Value, Vec<Value>, Then, Vec<Value>)>();
    assert_eq!(std::mem::size_of::<crate::prim::Step>(), call + std::mem::size_of::<usize>(), "a Call and its tag");
}

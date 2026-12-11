//! One-test process: `apply` allocates nothing per call. Its spread was two
//! Vecs a call, one grown element by element (`Vm::prepare_apply`). A loop
//! makes a few allocations of its own as it runs (its polls), so the measure
//! is against the same loop calling with `funcall`.
use romacs_vm::Vm;
#[path = "support/counting_alloc.rs"]
mod counting_alloc;
use counting_alloc::{Counting, measure};
#[global_allocator]
static A: Counting = Counting;

#[test]
fn an_apply_allocates_nothing() {
    let mut vm = Vm::new();
    vm.eval_source("(defun apply-run (f l) (apply f 1 2 l))
                    (defun funcall-run (f _l) (funcall f 1 2 3 4 5))
                    (defun call-loop (run n f l) (let ((i 0)) (while (< i n) (funcall run f l) (setq i (1+ i)))))
                    (setq call-f (lambda (a b c d e) a) call-l (list 3 4 5))
                    (call-loop 'apply-run 10 call-f call-l) (call-loop 'funcall-run 10 call-f call-l)").unwrap();
    // Counts of one width, so the two sources read alike.
    let more = |vm: &mut Vm, run: &str| {
        let mut count = |n: usize| measure(|| vm.eval_source(&format!("(call-loop '{run} {n} call-f call-l)")).unwrap()).1;
        let few = count(10_100);
        count(20_100).saturating_sub(few)
    };
    let (funcall, apply) = (more(&mut vm, "funcall-run"), more(&mut vm, "apply-run"));
    assert!(apply <= funcall, "10,000 more applies allocated {apply} more times, funcalls {funcall}");
}

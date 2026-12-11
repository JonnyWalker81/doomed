//! Step-requested collections and panics out of entries.
use crate::Vm;

fn eval(vm: &mut Vm, source: &str) -> String {
    let value = vm.eval_source_raw(source).unwrap();
    vm.display(value).unwrap()
}

#[test]
fn a_region_collection_asked_for_in_a_step_runs() {
    let mut vm = Vm::new();
    let collections = vm.gc.stats.collections;
    eval(&mut vm, "(let ((s (make-string 3 ?x))) (romacs--test-request-collection) (dotimes (i 1000) (list i)) s)");
    assert!(vm.gc.stats.collections > collections, "the region collection ran");
    assert!(!vm.allocation.collect_full, "it cleared its request");
}

#[test]
fn a_panic_caught_by_the_vm_puts_its_entries_back() {
    let mut vm = Vm::new();
    // An entry the evaluator begins has no guard: a panic out of it leaves
    // its count for `Vm::catching` to put back, as `eval_depth` is.
    let caught = vm.catching(|vm| {
        vm.mutator.entries += 1;
        panic!("caught");
    });
    assert!(caught.is_err());
    assert_eq!(vm.mutator.entries, 0, "the caught entry is put back");
    assert_eq!(eval(&mut vm, "(+ 1 2)"), "3");
    assert_eq!(vm.mutator.entries, 0);
}

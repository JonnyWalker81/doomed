use romacs_vm::Vm;

#[test]
fn logand_result_survives_moving_collection() {
    // GNU's answer.
    let expected = "1267650600228229401496703205376";
    let mut vm = Vm::new();
    vm.set_gc_moving(true);
    vm.set_collection_floor(1_000_000);
    vm.eval_source("(vector (make-string 1000 65))").unwrap();
    let local = vm.eval_source("(logand #x10000000000000000000000000 -1)").unwrap();
    let old = format!("{local:?}");
    let root = local.root();
    let before = vm.heap_stats().collections;
    vm.collect_garbage();
    assert!(
        vm.heap_stats().collections > before,
        "LOGAND_GC_NOT_EXERCISED"
    );
    let local = root.get(&vm).unwrap();
    assert_ne!(format!("{local:?}"), old, "LOGAND_GC_NOT_MOVED");
    assert_eq!(
        local.display().unwrap(),
        expected,
        "LOGAND_GC_RESULT_MISMATCH"
    );
}

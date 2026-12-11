//! A bignum read by the reader is traced through compaction.
use romacs_vm::Vm;

#[test]
fn radix_bignum_constant_is_traced_through_compaction() {
    // GNU's answer to reading #xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF.
    let expected = "340282366920938463463374607431768211455";
    let mut vm = Vm::new();
    vm.set_gc_moving(true);
    vm.set_collection_floor(1_000_000);
    // Dead objects before the constant guarantee a real index relocation.
    vm.eval_source("(vector (make-string 1000 65))").unwrap();
    let definition = vm.eval_source("(defun radix-retained () #xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF)");
    assert!(definition.is_ok(), "RADIX_CONSTANT_FORWARDING definition: {definition:?}");
    let local = vm
        .eval_source("(car (read-from-string \"#xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF\"))")
        .unwrap();
    let old = format!("{local:?}");
    let root = local.root();
    let before = vm.heap_stats().collections;
    vm.collect_garbage();
    assert!(
        vm.heap_stats().collections > before,
        "RADIX_GC_NOT_EXERCISED"
    );
    let local = root.get(&vm).unwrap();
    assert_ne!(format!("{local:?}"), old, "RADIX_GC_NOT_MOVED");
    assert_eq!(local.display().unwrap(), expected, "RADIX_ROOT_FORWARDING");
    drop(root);
    // The function must own a traced Form::Object, independently of our root.
    vm.collect_garbage();
    let answer = vm.eval_source("(radix-retained)").and_then(|v| v.display());
    assert_eq!(answer, Ok(expected.to_owned()), "RADIX_CONSTANT_FORWARDING");
}

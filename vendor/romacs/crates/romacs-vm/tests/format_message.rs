use romacs_vm::Vm;

#[test]
fn format_message_startup_metadata_does_not_allocate_lisp_objects() {
    let vm = Vm::new();
    assert_eq!(vm.heap_stats().allocations, 0);
    assert_eq!(vm.heap_stats().live_objects, 0);
}

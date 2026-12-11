use romacs_vm::Vm;

#[test]
fn provide_subfeatures_are_stored_and_queried() {
    let mut vm = Vm::new();
    let source = "(progn (provide 'ps '(display syntax-table field)) (list (get 'ps 'subfeatures) (featurep 'ps) (featurep 'ps 'display) (featurep 'ps 'absent)))";
    assert_eq!(vm.eval_source(source).and_then(|v| v.display()).as_deref(), Ok("((display syntax-table field) t t nil)"), "PROVIDE_SUBFEATURES");
}

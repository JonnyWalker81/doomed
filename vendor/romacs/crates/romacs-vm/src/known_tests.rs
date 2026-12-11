use super::*;

/// `type-of` and `cl-type-of` answer a symbol the VM resolved once: a
/// call finds no name.
#[test]
fn type_of_finds_no_symbol_by_name() {
    let mut vm = Vm::new();
    let before = crate::prim::name_lookups();
    let answer = vm.eval_source_raw("(list (type-of 1) (type-of \"s\") (type-of 1) (cl-type-of 1) (cl-type-of nil) (type-of 'a))")
        .and_then(|v| vm.display(v));
    assert_eq!(answer, Ok("(integer string integer fixnum null symbol)".into()));
    assert_eq!(crate::prim::name_lookups(), before);
}

use romacs_vm::{Form, Vm};
use serde_json::json;

#[test]
fn unwind_normal_completion_and_cleanup_effect() {
    let form = Form::from_json(json!([
        "let",
        [["x", 0]],
        ["vector", ["unwind-protect", 17, ["setq", "x", 9]], "x"]
    ]))
    .unwrap();
    let mut vm = Vm::new();
    let f = vm.compile(&form).unwrap();
    let outcome = vm.execute(f);
    assert_eq!(outcome.and_then(|v| v.display()), Ok("[17 9]".into()));
}

use romacs_vm::{Form, Fixed, Vm};
use serde_json::json;

fn compile(vm: &mut Vm, form: serde_json::Value) -> usize {
    vm.compile(&Form::from_json(form).unwrap()).unwrap()
}

#[test]
fn scoped_escapes_restore_specials_and_the_vm_can_be_reused() {
    let mut vm = Vm::new();
    vm.declare_special("s", Fixed::integer(3).unwrap());
    let f = compile(
        &mut vm,
        json!([
            "progn",
            [
                "catch",
                ["quote", "exit"],
                [
                    "funcall",
                    [
                        "lambda",
                        [],
                        ["let", [["s", 9]], ["throw", ["quote", "exit"], "s"]]
                    ]
                ]
            ],
            [
                "condition-case",
                "e",
                ["let", [["s", 11]], ["car", 1]],
                ["error", "s"]
            ]
        ]),
    );
    for _ in 0..3 {
        assert_eq!(vm.execute(f).unwrap().as_integer().unwrap(), 3);
    }
    let fail = compile(
        &mut vm,
        json!(["let", [["s", 29]], ["throw", ["quote", "absent"], 7]]),
    );
    assert!(vm.execute(fail).unwrap_err().contains("no-catch"));
    let read = compile(&mut vm, json!("s"));
    assert_eq!(vm.execute(read).unwrap().as_integer().unwrap(), 3);
}

#[test]
fn long_apply_and_rest_chains_do_not_retain_native_frames() {
    let mut vm = Vm::new();
    let f = compile(
        &mut vm,
        json!([
            "let",
            [["i", 0], ["s", 0]],
            [
                "while",
                ["<", "i", 100_000],
                [
                    "setq",
                    "s",
                    [
                        "apply",
                        [
                            "lambda",
                            ["a", "&optional", "b", "&rest", "xs"],
                            ["+", "a", "b", ["length", "xs"]]
                        ],
                        "i",
                        ["quote", [1, 2, 3]]
                    ],
                    "i",
                    ["1+", "i"]
                ]
            ],
            "s"
        ]),
    );
    assert_eq!(vm.execute(f).unwrap().as_integer().unwrap(), 100_002);
}

#[test]
fn malformed_argument_lists_remain_rejections() {
    // A repeated parameter is not malformed: GNU binds it again, the last
    // binding winning (tests/real_ert_load.rs).
    for form in [
        json!(["lambda", ["&rest"], 1]),
        json!(["lambda", ["&rest", "x", "y"], 1]),
        json!(["lambda", ["&optional", "&optional", "x"], 1]),
    ] {
        assert!(Vm::new().compile(&Form::from_json(form).unwrap()).is_err());
    }
}

/// Before subr.el, a place of GNU's gv (here `nth`) is not the bootstrap's:
/// the form compiles as a call and fails only when it runs, as a form of
/// any macro not yet defined does (src/expand.rs `place`).
#[test]
fn gv_places_before_subr_fail_when_run() {
    for form in [
        json!(["setf", ["nth", 0, "xs"], 2]),
        json!(["push", 1, ["nth", 0, "xs"]]),
        json!(["pop", ["nth", 0, "xs"]]),
        json!(["cl-incf", ["nth", 0, "xs"]]),
    ] {
        let mut vm = Vm::new();
        let f = compile(&mut vm, form);
        assert!(vm.execute(f).is_err());
    }
}

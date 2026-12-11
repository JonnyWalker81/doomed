use romacs_vm::{Form, Vm};
use serde_json::json;

/// Romacs's own built-in condition, which GNU's catalog lacks, reads as
/// GNU's do: its ancestry and its message, found by its name.
#[test]
fn romacs_builtin_condition_has_its_conditions_and_message() {
    let mut vm = Vm::new();
    for (property, expected) in [
        ("error-conditions", "(not-unicode-string error)"),
        ("error-message", "\"String is not Unicode text\""),
    ] {
        let form = json!(["get", ["quote", "not-unicode-string"], ["quote", property]]);
        let entry = vm.compile(&Form::from_json(form).unwrap()).unwrap();
        assert_eq!(vm.execute(entry).and_then(romacs_vm::Local::display), Ok(expected.to_owned()), "{property}");
    }
}

#[test]
fn runtime_hierarchy_and_success_arm() {
    let mut vm = Vm::new();
    let form = Form::from_json(json!(["progn",
        ["define-error", ["quote", "s49-parent"], {"string": "Parent"}],
        ["define-error", ["quote", "s49-child"], {"string": "Child"}, ["quote", "s49-parent"]],
        ["vector",
            ["condition-case", "e", ["signal", ["quote", "s49-child"], "nil"], ["s49-parent", 7], ["error", 9]],
            ["condition-case", "e", 42, [":success", ["+", "e", 1]]]]])).unwrap();
    let entry = vm.compile(&form).unwrap();
    let result = vm.execute(entry).and_then(|v| v.display());
    assert_eq!(result, Ok("[7 43]".into()));

    // json.el's load-order ancestry transition, as observed in GNU, without
    // claiming that VM2 can load the GNU library. define-error is the
    // supported substrate.
    let worlds = json!([
        ["json-end-of-file", "json-parse-error", "json-error", "error"],
        ["json-end-of-file", "end-of-file", "error", "json-error"]
    ]);
    let worlds = worlds.as_array().unwrap();
    assert_eq!(worlds.len(), 2);
    assert_ne!(worlds[0], worlds[1]);
    for (index, ancestors) in worlds.iter().enumerate() {
        let ancestors = ancestors.as_array().unwrap();
        if index == 1 {
            let redefine = Form::from_json(json!([
                "define-error", ["quote", "json-end-of-file"],
                {"string": "End of file while parsing JSON"},
                ["quote", &ancestors[1..]]
            ]))
            .unwrap();
            vm.eval_form(&redefine).unwrap();
        }
        let projection = Form::from_json(json!([
            "get",
            ["quote", "json-end-of-file"],
            ["quote", "error-conditions"]
        ]))
        .unwrap();
        let expected = format!(
            "({})",
            ancestors
                .iter()
                .map(|a| a.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(" ")
        );
        let actual = vm
            .eval_form(&projection)
            .and_then(|value| value.display());
        assert_eq!(actual, Ok(expected), "json ancestry world {index}");
        for parent in &ancestors[1..] {
            let handler = Form::from_json(json!([
                "condition-case",
                "nil",
                ["signal", ["quote", "json-end-of-file"], "nil"],
                [parent, 7],
                ["t", 9]
            ]))
            .unwrap();
            let actual = vm.eval_form(&handler).and_then(|value| value.display());
            assert_eq!(
                actual,
                Ok("7".into()),
                "json ancestry world {index}: {parent}"
            );
        }
    }
}

/// The condition properties are ordinary plist entries, as on pinned GNU
/// (answers from its `-Q --batch`): `define-error` puts them, a whole-plist
/// read shows them, built-ins included, `setplist` replaces them, and a
/// built-in's list edited in place is the one `signal` reads. A built-in's
/// go on its plist when first seen, which is no write of the symbol.
#[test]
fn condition_properties_are_the_plist() {
    let mut vm = Vm::new();
    for (source, expected) in [
        ("(progn (condition-case nil (signal 'overflow-error nil) (error nil)) (romacs--written-p 'overflow-error))", "nil"),
        ("(progn (define-error 'c10-made \"Made\") (symbol-plist 'c10-made))", "(error-conditions (c10-made error) error-message \"Made\")"),
        ("(progn (define-error 'c10-nomsg nil) (symbol-plist 'c10-nomsg))", "(error-conditions (c10-nomsg error))"),
        ("(symbol-plist 'arith-error)", "(error-conditions (arith-error error) error-message \"Arithmetic error\")"),
        ("(progn (setplist 'c10-set (list 'error-conditions (list 'c10-set 'error) 'error-message \"C!\")) \
          (condition-case e (signal 'c10-set (list 1)) (error (error-message-string e))))", "\"C!: 1\""),
        ("(progn (define-error 'c10-rep \"Old\") \
          (setplist 'c10-rep (list 'error-conditions (list 'c10-rep 'error) 'error-message \"New\")) \
          (condition-case e (signal 'c10-rep (list 2)) (error (error-message-string e))))", "\"New: 2\""),
        ("(progn (put 'c10-p 'error-conditions (list 'error)) (define-error 'c10-q \"Q\" 'c10-p) (get 'c10-q 'error-conditions))", "(c10-q c10-p error)"),
        ("(let ((l (get 'arith-error 'error-conditions))) (setcdr l (list 'c10-extra 'error)) \
          (prog1 (condition-case nil (signal 'arith-error nil) (c10-extra 'caught-extra)) (setcdr l (list 'error))))", "caught-extra"),
    ] {
        assert_eq!(vm.eval_source(source).and_then(romacs_vm::Local::display), Ok(expected.to_owned()), "{source}");
    }
}


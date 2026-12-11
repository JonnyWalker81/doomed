use romacs_vm::{Form, Vm};

/// GNU's `lexical-binding' is a special, automatically buffer-local
/// variable (lread.c DEFVAR_LISP + Fmake_variable_buffer_local), so `let',
/// `setq' and a parameter bind it; VM2 reads t, being always lexical
/// (ledger/divergences VM2-LEXBIND1).
#[test]
fn lexical_binding_is_a_special_variable_as_in_gnu() {
    let mut vm = Vm::new();
    let source = "(list lexical-binding (special-variable-p 'lexical-binding) (local-variable-if-set-p 'lexical-binding) (let ((lexical-binding nil)) lexical-binding) (funcall (lambda (lexical-binding) lexical-binding) 5) lexical-binding (progn (setq lexical-binding nil) lexical-binding))";
    let got = vm.eval_source(source).unwrap().display().unwrap();
    assert_eq!(got, "(t t t nil 5 t nil)");
}

#[test]
fn newly_supported_generalized_places_compile_with_readable_setters() {
    for json in [
        serde_json::json!(["setf", ["car", "xs"], 2]),
        serde_json::json!(["push", 1, ["car", "xs"]]),
        serde_json::json!(["pop", ["car", "xs"]]),
        serde_json::json!(["cl-incf", ["car", "xs"]]),
    ] {
        let mut vm = Vm::new();
        let function = vm.compile(&Form::from_json(json).unwrap()).unwrap();
        assert!(vm.dump_ir(function).unwrap().contains("setcar"));
        // The original input intentionally has no xs binding: runtime lookup,
        // rather than compile-time place rejection, is now the correct failure.
        assert_eq!(vm.execute(function).unwrap_err(), "(void-variable xs)");
    }
}

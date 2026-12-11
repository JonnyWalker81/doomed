//! A point primitive answers the same at a direct call site, where the
//! threaded engine reads in place (`point_reads`), and through `apply`, which
//! calls its leaf: in a multibyte, narrowed or unibyte buffer, with markers,
//! positions out of range, bignums and arguments of the wrong type.
use romacs_vm::Vm;

const SETUPS: &[&str] = &[
    "(insert \"aé🙂\\nЖb\\n\") (goto-char 3)",
    "(insert \"aé🙂\\nЖb\\n\") (narrow-to-region 2 6) (goto-char 4)",
    "(insert \"aé🙂\\nЖb\\n\") (goto-char (point-max))",
    "(insert \"aé🙂\\nЖb\\n\") (goto-char 1)",
    "(insert \"aé🙂\\nЖb\\n\") (goto-char 5)",
    "(set-buffer-multibyte nil) (insert \"ab\\ncd\") (goto-char 3)",
    "(set-buffer-multibyte nil) (insert \"ab\\ncd\") (narrow-to-region 2 4) (goto-char 2)",
];

/// Each call, as `(NAME ARGS...)`; the marker `m` is at position 4.
const CALLS: &[&str] = &[
    "(point)", "(point-min)", "(point-max)", "(buffer-size)", "(buffer-size (current-buffer))",
    "(char-after)", "(char-after 1)", "(char-after 4)", "(char-after 0)", "(char-after 99)", "(char-after m)",
    "(char-after (expt 2 70))", "(char-after 'x)",
    "(char-before)", "(char-before 1)", "(char-before 4)", "(char-before 99)", "(char-before m)", "(char-before 'x)",
    "(following-char)", "(preceding-char)", "(bobp)", "(eobp)", "(bolp)", "(eolp)",
    "(goto-char 4)", "(goto-char 0)", "(goto-char 99)", "(goto-char m)", "(goto-char (expt 2 70))", "(goto-char 'x)",
    "(forward-char)", "(forward-char 2)", "(forward-char 99)", "(forward-char -99)", "(forward-char 'x)",
    "(backward-char)", "(backward-char 2)", "(backward-char -99)",
];

/// CALL's value and point after it, or its error, at a direct site or
/// through `apply`.
fn outcome(setup: &str, call: &str, apply: bool) -> String {
    let form = if apply {
        let inner = &call[1..call.len() - 1];
        let (name, args) = inner.split_once(' ').unwrap_or((inner, ""));
        format!("(apply '{name} (list {args}))")
    } else {
        call.to_owned()
    };
    let source = format!(
        "(with-temp-buffer {setup} (let ((m (copy-marker 4))) \
           (condition-case e (let ((v {form})) (list v (point))) (error (list 'error e (point))))))"
    );
    let mut vm = Vm::new();
    vm.eval_source(&source).and_then(|v| v.display()).unwrap_or_else(|e| format!("engine error {e}"))
}

#[test]
fn direct_calls_and_apply_agree() {
    assert_eq!(outcome(SETUPS[0], "(char-after 4)", false), "(10 3)", "a direct read answers");
    assert_eq!(outcome(SETUPS[0], "(goto-char 'x)", false), "(error (wrong-type-argument integer-or-marker-p x) 3)");
    for setup in SETUPS {
        for call in CALLS {
            let direct = outcome(setup, call, false);
            let applied = outcome(setup, call, true);
            assert_eq!(direct, applied, "{call} in {setup}");
        }
    }
}

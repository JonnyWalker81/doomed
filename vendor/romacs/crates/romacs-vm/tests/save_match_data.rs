//! `save-match-data' compiled natively (`match_save.rs'), its macro
//! defined here as subr.el defines it and marked as Romacs's own, as
//! subr.el marks it; `smd-macro' is the same macro unmarked,
//! compiled as its expansion. Against pinned GNU: the pins moved as GNU
//! moves markers, by an edit (an insertion before markers too, at the end
//! as inside), `transpose-regions' and a multibyte
//! conversion. Then what no oracle answers: unset match data, which GNU's
//! batch session never has, restores as the expansion does; and the
//! marked macro compiles to the native form.
use romacs_vm::Vm;

const PRELUDE: &str = r###"(progn
(defmacro save-match-data (&rest body)
  (list 'let (list (list 'smd-saved '(match-data)))
        (list 'unwind-protect (cons 'progn body) (list 'set-match-data 'smd-saved t))))
(put 'save-match-data 'romacs-native-form (cdr (symbol-function 'save-match-data)))
(defmacro smd-macro (&rest body)
  (list 'let (list (list 'smd-saved '(match-data)))
        (list 'unwind-protect (cons 'progn body) (list 'set-match-data 'smd-saved t)))))"###;

/// One expression per line, its buffer B: each value with B as `B'.
const CASES: &str = r###"
(with-temp-buffer (insert "hello world") (goto-char 1) (re-search-forward "wor\\(ld\\)") (save-match-data (goto-char 1) (insert "XY")) (smd-state (current-buffer)))
(with-temp-buffer (insert "hello world") (goto-char 1) (re-search-forward "wor\\(ld\\)") (save-match-data (goto-char 7) (insert-before-markers "<")) (smd-state (current-buffer)))
(with-temp-buffer (insert "hello world") (goto-char 1) (re-search-forward "wor\\(ld\\)") (save-match-data (goto-char 12) (insert-before-markers ">")) (smd-state (current-buffer)))
(with-temp-buffer (insert "hello world") (goto-char 1) (re-search-forward "wor\\(ld\\)") (save-match-data (goto-char 12) (insert ">")) (smd-state (current-buffer)))
(with-temp-buffer (insert "hello world") (goto-char 1) (re-search-forward "wor\\(ld\\)") (save-match-data (transpose-regions 1 6 7 12)) (smd-state (current-buffer)))
(with-temp-buffer (insert "hello world") (goto-char 1) (re-search-forward "wor\\(ld\\)") (save-match-data (transpose-regions 1 6 7 12 t)) (smd-state (current-buffer)))
(with-temp-buffer (insert "h\u00e9llo w\u00f6rld!") (goto-char 1) (re-search-forward "w\u00f6r\\(ld\\)") (save-match-data (transpose-regions 1 3 7 12)) (smd-state (current-buffer)))
(with-temp-buffer (insert "h\u00e9llo w\u00f6rld!") (goto-char 1) (re-search-forward "w\u00f6r\\(ld\\)") (save-match-data (transpose-regions 1 3 7 12 t)) (smd-state (current-buffer)))
(with-temp-buffer (set-buffer-multibyte nil) (insert "a\303\251b\303\251c") (set-match-data (list 3 6 (current-buffer))) (save-match-data (set-buffer-multibyte t)) (list (smd-state (current-buffer)) (buffer-size)))
(with-temp-buffer (set-buffer-multibyte nil) (insert "ab\351cd\377ef") (set-match-data (list 4 6 (current-buffer))) (save-match-data (set-buffer-multibyte t)) (list (smd-state (current-buffer)) (buffer-size)))
"###;

/// The registers as `(match-data t)' gives them, the buffer as `B'.
const STATE: &str = "(defun smd-state (b) (mapcar (lambda (x) (if (eq x b) 'B x)) (match-data t)))";

/// EXPRESSION's value as character codes, its error caught.
fn printed(expression: &str) -> String {
    format!("(append (prin1-to-string (condition-case e {expression} (error (list 'signal e)))) nil)")
}

#[test]
fn native_save_match_data_moves_pins_as_pinned_gnu_moves_markers() {
    let binary = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let mut failures = Vec::new();
    for expression in CASES.lines().filter(|line| !line.is_empty()) {
        let source = printed(expression);
        let output = std::process::Command::new(&binary)
            .args(["-Q", "--batch", "--eval", PRELUDE, "--eval", STATE, "--eval", &format!("(prin1 {source})")])
            .output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let expected = String::from_utf8(output.stdout).unwrap();
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source(PRELUDE).unwrap();
        vm.eval_source(STATE).unwrap();
        let actual = vm.eval_source(&source).and_then(|v| v.display());
        if actual.as_deref() != Ok(expected.as_str()) {
            failures.push(format!("{expression}\n  GNU    {expected}\n  Romacs {actual:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn after_unset(form: &str) -> String {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(PRELUDE).unwrap();
    let probe = format!("(list ({form} (string-match \"q\" \"q\")) (match-data) (match-beginning 0) (match-data t))");
    vm.eval_source(&probe).and_then(|v| v.display()).unwrap()
}

/// Instructions for 500 uses of FORM around a body that does nothing,
/// a buffer match's two registers saved.
fn cost(form: &str) -> i64 {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(PRELUDE).unwrap();
    let probe = format!("(with-temp-buffer (insert \"hello world\") (goto-char 1) (re-search-forward \"wor\\\\(ld\\\\)\") \
        (let ((f (lambda () ({form} (+ 1 1))))) (funcall f) \
          (let ((a (romacs-instructions))) (let ((i 0)) (while (< i 500) (funcall f) (setq i (1+ i)))) (- (romacs-instructions) a))))");
    vm.eval_source(&probe).and_then(|v| v.display()).unwrap().parse().unwrap()
}

/// The marked macro compiles as the native form, which makes no marker:
/// a use costs well under half what its expansion does.
#[test]
fn save_match_data_compiles_natively() {
    let (native, expanded) = (cost("save-match-data"), cost("smd-macro"));
    assert!(native * 2 < expanded, "native {native}, expanded {expanded}");
}

#[test]
fn save_match_data_restores_unset_match_data_as_its_expansion() {
    assert_eq!(after_unset("save-match-data"), after_unset("smd-macro"));
}

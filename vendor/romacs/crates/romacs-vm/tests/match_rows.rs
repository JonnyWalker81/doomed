//! `romacs-match-rows' against `romacs--fzf-filter' of the rows' lines: fzf's
//! exact mode is its fuzzy mode with the quote's meaning turned round.
use romacs_vm::Vm;

const ROWS: &str = r##"(vector
  (vector 1 "Alpha beta" "one") (vector 20 "beta gamma" nil) (vector 300 "λόγος Alpha" "x y") (vector 4 "ALPHA" "two")
  (vector 5 "a l p h a" "three") (vector 66 "word one" "word") (vector 7 "K kelvin" "k") (vector 8 "" "") (vector 9 "naïve Word" 2.5)
  (list 10 "list row alpha" 'sym))"##;

fn run(expression: &str) -> String {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(&format!("(setq rows {ROWS})")).unwrap();
    vm.eval_source(r##"(defalias 'line (lambda (row) (mapconcat (lambda (n) (let ((c (elt row n))) (cond ((integerp c) (number-to-string c)) ((stringp c) c) (t "")))) '(0 1 2) " ")))"##).unwrap();
    vm.eval_source(expression).and_then(|v| v.display()).unwrap_or_else(|e| panic!("{expression}: {e}"))
}

/// The ids of the rows whose lines the fuzzy QUERY keeps, in their order.
fn reference(query: &str) -> String {
    run(&format!("(let ((kept (romacs--fzf-filter (mapcar 'line rows) {query:?} 'smart nil)))
        (mapcar (lambda (row) (elt row 0)) (delq nil (mapcar (lambda (row) (and (member (line row) kept) row)) rows))))"))
}

fn native(query: &str, rest: &str) -> String {
    run(&format!("(mapcar (lambda (row) (elt row 0)) (romacs-match-rows rows {query:?} '(0 1 2) {rest}))"))
}

#[test]
fn rows_match_as_their_lines_do() {
    // The query in exact mode and what it is in fuzzy mode.
    for (exact, fuzzy) in [
        ("alpha", "'alpha"), ("Alpha", "'Alpha"), ("ALPHA", "'ALPHA"), ("alpha one", "'alpha 'one"), ("beta !gamma", "'beta !gamma"),
        ("'alpha", "alpha"), ("^1", "^1"), ("two$", "two$"), ("alpha | gamma", "'alpha | 'gamma"), ("word\\ one", "'word\\ one"),
        ("λόγος", "'λόγος"), ("ΛΌΓΟΣ", "'ΛΌΓΟΣ"), ("naïve word", "'naïve 'word"), ("k", "'k"), ("30", "'30"), ("zzq", "'zzq"), ("", ""),
        ("6 w o r d", "'6 'w 'o 'r 'd"), ("a b c d e f g h i", "'a 'b 'c 'd 'e 'f 'g 'h 'i"), ("!alpha", "!alpha"), ("!'apa", "!'apa"),
    ] {
        assert_eq!(native(exact, ""), reference(fuzzy), "{exact}");
    }
}

#[test]
fn some_rows_are_looked_at() {
    assert_eq!(native("alpha", "2"), "(300 4 10)");
    assert_eq!(native("alpha", "2 2"), "(300 4)");
    assert_eq!(native("alpha", "nil 1"), "(1)");
    assert_eq!(native("alpha", "40"), "nil");
    assert_eq!(run("(romacs-match-rows nil \"a\" '(0))"), "nil");
    assert_eq!(run("(length (romacs-match-rows (append rows nil) \"alpha\" '(1)))"), "4");
    assert_eq!(run("(length (romacs-match-rows rows \"one\" '(1)))"), "1");
    assert_eq!(run("(romacs-match-rows rows \"x\" '(99))"), "nil");
}

#[test]
fn bad_arguments_are_refused() {
    for call in ["(romacs-match-rows 1 \"a\" '(0))", "(romacs-match-rows (vector 1) \"a\" '(0))", "(romacs-match-rows rows 1 '(0))",
                 "(romacs-match-rows rows \"a\" '(-1))", "(romacs-match-rows rows \"a\" 1)", "(romacs-match-rows rows \"a\" '(0) -1)"] {
        assert_eq!(run(&format!("(condition-case err {call} (error (car err)))")), "wrong-type-argument", "{call}");
    }
}

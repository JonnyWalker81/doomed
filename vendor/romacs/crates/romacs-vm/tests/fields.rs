//! editfns.c fields against pinned GNU: find_field's stickiness through
//! get-pos-property, `boundary' fields, constrain-to-field's ESCAPE-FROM-EDGE,
//! ONLY-IN-LINE and INHIBIT-CAPTURE-PROPERTY, inhibit-field-text-motion, and
//! the motion that respects fields (line-beginning-position,
//! line-end-position, beginning-of-line, end-of-line, forward-word), with
//! textprop.c previous-single-char-property-change, find_field's scan.
use romacs_vm::Vm;

/// One expression per line.
const CASES: &str = r###"
(with-temp-buffer (insert (propertize "Find file: " 'field t 'front-sticky t 'rear-nonsticky t 'read-only t 'cursor-intangible t) "~/foo bar") (list (mapcar (lambda (p) (list p (field-beginning p) (field-end p) (field-string-no-properties p) (get-pos-property p 'field))) '(1 5 11 12 13 21)) (progn (goto-char (point-max)) (list (line-beginning-position) (line-end-position) (pos-bol) (pos-eol))) (progn (beginning-of-line) (point)) (progn (forward-char 1) (point)) (progn (end-of-line) (point)) (progn (goto-char 12) (list (line-beginning-position) (line-end-position))) (progn (goto-char 5) (list (line-beginning-position) (line-end-position))) (progn (goto-char (point-max)) (list (forward-word -1) (point) (forward-word -1) (point) (forward-word -1) (point) (forward-word 1) (point)))))
(with-temp-buffer (insert (propertize "P> " 'field 'prompt 'rear-nonsticky t) "abc def") (list (mapcar (lambda (p) (list p (field-beginning p) (field-end p) (field-beginning p t) (field-end p t) (get-pos-property p 'field))) '(1 2 3 4 5 8 11)) (progn (goto-char (point-max)) (beginning-of-line) (point)) (progn (goto-char 6) (list (line-beginning-position) (line-end-position) (forward-word -2) (point))) (progn (goto-char 2) (list (line-beginning-position) (line-end-position)))))
(with-temp-buffer (insert (propertize "P> " 'field 'prompt) "abc def") (list (mapcar (lambda (p) (list p (field-beginning p) (field-end p) (get-pos-property p 'field))) '(1 3 4 5 11)) (progn (goto-char (point-max)) (beginning-of-line) (point)) (progn (goto-char 4) (list (line-beginning-position) (line-end-position)))))
(with-temp-buffer (insert (propertize "P> " 'field 'prompt) "abc def") (set (make-local-variable 'text-property-default-nonsticky) '((field . t))) (list (mapcar (lambda (p) (list p (field-beginning p) (field-end p) (get-pos-property p 'field))) '(1 3 4 5 11)) (progn (goto-char (point-max)) (beginning-of-line) (point)) (progn (goto-char 4) (list (line-beginning-position) (line-end-position)))))
(with-temp-buffer (insert "one two three four") (let ((o (make-overlay 5 14))) (overlay-put o 'field 'ov) (list (mapcar (lambda (p) (list p (field-beginning p) (field-end p) (field-string-no-properties p) (get-pos-property p 'field))) '(1 4 5 6 13 14 15 19)) (progn (goto-char 10) (list (line-beginning-position) (line-end-position) (constrain-to-field 1 10) (constrain-to-field 19 10) (constrain-to-field 3 5) (constrain-to-field 3 5 t) (constrain-to-field 17 14) (constrain-to-field 17 14 t))) (progn (goto-char 19) (list (forward-word -2) (point))))))
(with-temp-buffer (insert "one two three four") (let ((o (make-overlay 5 14 nil t nil))) (overlay-put o 'field 'ov) (list (mapcar (lambda (p) (list p (field-beginning p) (field-end p) (get-pos-property p 'field))) '(4 5 6 13 14 15)) (constrain-to-field 3 5) (constrain-to-field 16 14) (progn (move-overlay o 5 14) (delete-overlay o) (field-end 6)))))
(with-temp-buffer (insert "one two three four") (let ((o (make-overlay 5 14 nil nil t))) (overlay-put o 'field 'ov) (list (mapcar (lambda (p) (list p (field-beginning p) (field-end p) (get-pos-property p 'field))) '(4 5 6 13 14 15)) (constrain-to-field 3 5) (constrain-to-field 16 14))))
(with-temp-buffer (insert (propertize "xxx" 'field 'x) (propertize "BBB" 'field 'boundary) (propertize "yyy" 'field 'y)) (list (mapcar (lambda (p) (list p (field-beginning p) (field-end p) (field-beginning p t) (field-end p t) (field-beginning p t 2) (field-end p t 8))) '(1 2 3 4 5 6 7 8 9 10)) (constrain-to-field 9 2) (constrain-to-field 9 2 t) (constrain-to-field 1 8) (constrain-to-field 1 8 t) (constrain-to-field 5 4 t) (constrain-to-field 3 5 t)))
(with-temp-buffer (insert (propertize "aa" 'field 'a) (propertize "bb" 'field 'b) (propertize "cc" 'field 'c) "dd") (list (mapcar (lambda (p) (list p (field-beginning p) (field-end p) (field-beginning p t) (field-end p t) (field-string-no-properties p))) '(1 2 3 4 5 6 7 8 9)) (constrain-to-field 7 3) (constrain-to-field 7 3 t) (constrain-to-field 1 5) (constrain-to-field 1 5 t) (constrain-to-field nil 3) (point)))
(with-temp-buffer (insert "abc " (propertize "outer " 'field 'outer) "def") (let ((o (make-overlay 7 9))) (overlay-put o 'field 'inner) (list (mapcar (lambda (p) (list p (field-beginning p) (field-end p) (field-string-no-properties p))) '(1 5 6 7 8 9 10 11 12 14)) (constrain-to-field 1 8) (constrain-to-field 14 8) (constrain-to-field 6 10) (constrain-to-field 13 6))))
(with-temp-buffer (insert "line one\n" (propertize "pr: " 'field 'p 'rear-nonsticky t) "in\nput\nthree") (list (constrain-to-field 1 16) (constrain-to-field 1 16 nil t) (constrain-to-field 10 16 nil t) (constrain-to-field 25 12) (constrain-to-field 25 12 nil t) (constrain-to-field 14 12 nil t) (progn (goto-char 16) (list (line-beginning-position) (line-beginning-position 0) (line-beginning-position 2) (line-end-position) (line-end-position 0))) (progn (goto-char 16) (beginning-of-line 1) (point)) (progn (goto-char 16) (beginning-of-line 2) (point)) (progn (goto-char 10) (end-of-line) (point)) (progn (goto-char 18) (beginning-of-line 0) (point))))
(with-temp-buffer (insert (propertize "P: " 'field 'p 'rear-nonsticky t) "abc" (propertize "zz" 'field 'p 'cap t) "de") (put-text-property 4 6 'cap t) (list (constrain-to-field 1 5) (constrain-to-field 1 5 nil nil 'cap) (constrain-to-field 1 4 nil nil 'cap) (constrain-to-field 1 6 nil nil 'cap) (constrain-to-field 1 8 nil nil 'cap) (constrain-to-field 9 7 nil nil 'cap) (constrain-to-field 9 7) (constrain-to-field 1 9 nil nil 'cap) (constrain-to-field 1 5 nil nil 'nothing)))
(with-temp-buffer (insert (propertize "P: " 'field 'p 'rear-nonsticky t) "abc def") (goto-char (point-max)) (let ((inhibit-field-text-motion t)) (list (line-beginning-position) (constrain-to-field 1 6) (forward-word -3) (point) (progn (goto-char (point-max)) (beginning-of-line) (point)) (progn (goto-char 6) (field-beginning)))))
(with-temp-buffer (insert (propertize "P: " 'field 'p 'rear-nonsticky t) "abc def") (list (progn (goto-char 6) (constrain-to-field nil 5)) (point) (constrain-to-field nil 2) (point) (progn (goto-char 2) (constrain-to-field nil 6)) (point) (constrain-to-field (copy-marker 1) 6) (condition-case e (constrain-to-field 1 'x) (error e)) (condition-case e (constrain-to-field 1 0) (error e)) (condition-case e (constrain-to-field 99 6) (error e)) (condition-case e (field-beginning 99) (error e)) (condition-case e (field-end (make-marker)) (error e)) (condition-case e (constrain-to-field 1.0 6) (error e))))
(with-temp-buffer (insert "ab" (propertize "PROMPT" 'field 'p 'rear-nonsticky t) "cd\nef") (narrow-to-region 3 11) (list (field-beginning 9) (field-end 3) (field-beginning 5) (field-end 5) (constrain-to-field 3 10) (progn (goto-char 10) (line-beginning-position)) (condition-case e (constrain-to-field 1 10) (error e)) (condition-case e (field-beginning 2) (error e))))
(with-temp-buffer (insert (propertize "P: " 'field 'p 'rear-nonsticky t) "abc" (propertize "XY" 'field 'x 'face 'bold) "def") (list (field-string 7) (field-string-no-properties 7) (progn (goto-char 8) (field-string)) (progn (delete-field 8) (buffer-string)) (progn (delete-field 2) (buffer-string)) (progn (delete-field 4) (buffer-string)) (delete-field 1)))
(with-temp-buffer (insert (propertize "P: " 'field 'p 'rear-nonsticky t 'read-only t) "abc") (list (condition-case e (delete-field 2) (error (car e))) (buffer-string) (let ((inhibit-read-only t)) (delete-field 2) (buffer-string))))
(with-temp-buffer (insert "aaa" (propertize "bbb" 'p 1 'q 2) (propertize "ccc" 'p 1) "ddd") (let ((o (make-overlay 2 5))) (overlay-put o 'p 1) (list (mapcar (lambda (n) (list n (previous-single-char-property-change n 'p) (previous-single-char-property-change n 'q) (previous-single-char-property-change n 'p nil 3) (previous-single-char-property-change n 'p nil 9))) '(1 2 3 4 5 6 7 8 9 10 11 13)) (previous-single-char-property-change 5 'p (current-buffer)) (previous-single-char-property-change (copy-marker 10) 'p) (condition-case e (previous-single-char-property-change 20 'p) (error e)) (condition-case e (previous-single-char-property-change 'x 'p) (error e)) (condition-case e (previous-single-char-property-change 5 'p "str") (error e)) (condition-case e (previous-single-char-property-change 5 'p 'x) (error e)) (progn (narrow-to-region 4 10) (list (previous-single-char-property-change 9 'p) (previous-single-char-property-change 3 'p) (condition-case e (previous-single-char-property-change 9 'p nil 2) (error e)) (condition-case e (previous-single-char-property-change 12 'p nil 5) (error e)) (previous-single-char-property-change 9 'p nil 5) (condition-case e (previous-single-char-property-change 9 'q nil 1) (error e)))))))
(let ((s (concat "ab" (propertize "cd" 'p 1) "ef"))) (list (previous-single-char-property-change 6 'p s) (previous-single-char-property-change 4 'p s) (previous-single-char-property-change 3 'p s) (previous-single-char-property-change 2 'p s) (previous-single-char-property-change 6 'p s 4) (previous-single-char-property-change 2 'p s 1) (condition-case e (previous-single-char-property-change 2 'p s 'x) (error e)) (condition-case e (previous-single-char-property-change 9 'p s) (error e))))
(with-temp-buffer (insert "foo") (let ((o (make-overlay 1 4))) (overlay-put o 'p 'x) (list (previous-single-char-property-change 4 'p) (previous-single-char-property-change 3 'p) (previous-single-char-property-change 1 'p) (condition-case e (previous-single-char-property-change 4 'p nil 0) (error e)) (condition-case e (previous-single-char-property-change 2 'p nil 0) (error e)))))
"###;

#[test]
fn fields_match_pinned_gnu() {
    let binary = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let mut failures = Vec::new();
    for expression in CASES.lines().filter(|line| !line.is_empty()) {
        // As character codes, as tests/json.rs compares.
        let source = format!("(append (prin1-to-string (condition-case e {expression} (error (list 'signal e)))) nil)");
        let output = std::process::Command::new(&binary).args(["-Q", "--batch", "--eval", &format!("(prin1 {source})")]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let expected = String::from_utf8(output.stdout).unwrap();
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let actual = vm.eval_source(&source).and_then(|v| v.display());
        if actual.as_deref() != Ok(expected.as_str()) {
            let text = |codes: &str| codes.trim_matches(|c| c == '(' || c == ')').split_whitespace()
                .filter_map(|n| n.parse::<u32>().ok().and_then(char::from_u32)).collect::<String>();
            failures.push(format!("{expression}\n  GNU    {}\n  Romacs {:?}", text(&expected), actual.as_deref().map(text)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A field's edge bounds a line's only where no newline lies between them
/// (ONLY-IN-LINE). Pinned GNU's answers at every position of a text with a
/// field that ends in its line and one that spans a newline.
#[test]
fn a_field_bounds_a_line_up_to_its_newline() {
    const WHOLE: &str = "((1 5 10 1 1 19) (1 5 10 1 1 19) (1 5 10 1 1 19) (1 5 10 1 1 19) \
         (1 5 10 1 1 19) (5 9 10 5 5 19) (5 9 10 5 5 19) (5 9 10 5 5 19) \
         (5 9 10 5 5 19) (10 10 14 9 5 19) (10 13 14 9 1 19) (10 13 14 9 1 19) \
         (10 13 14 9 1 19) (14 18 19 13 1 19) (14 18 19 13 1 19) (14 18 19 13 1 19) \
         (14 18 19 13 1 19) (14 18 19 13 1 19) (19 19 19 18 1 19))";
    const NARROWED: &str = "((5 9 13 5 5 18) (5 9 13 5 5 18) (5 9 13 5 5 18) (5 9 13 5 5 18) \
         (5 9 13 5 5 18) (9 12 13 9 9 18) (9 12 13 9 9 18) (9 12 13 9 9 18) \
         (13 14 17 12 9 18) (13 14 17 12 9 18) (14 16 17 12 5 17) (14 16 17 12 5 17) \
         (17 17 18 16 5 17) (17 18 18 16 5 18))";
    for (insert, expected) in [
        (r#"(insert "pé> é in\nmid\nlast\n")"#, WHOLE),
        (r#"(progn (insert "xx\npé> é in\nmid\nlast\nyy") (narrow-to-region 5 18))"#, NARROWED),
        (r#"(insert "p" (string-to-multibyte (unibyte-string 200)) "> " (string-to-multibyte (unibyte-string 255)) " in\nmid\nlast\n")"#, WHOLE),
        (r#"(progn (set-buffer-multibyte nil) (insert "p" 233 "> " 233 " in\nmid\nlast\n"))"#, WHOLE),
    ] {
        let mut vm = Vm::new();
        let source = format!(r#"(progn {insert}
            (put-text-property (point-min) (+ (point-min) 4) 'field 'prompt)
            (put-text-property (+ (point-min) 9) (+ (point-min) 12) 'field 'crossing)
            (let ((p (point-min)) rows)
              (while (<= p (point-max))
                (goto-char p)
                (setq rows (cons (list (line-beginning-position) (line-end-position)
                                       (line-beginning-position 2) (line-end-position 0)
                                       (constrain-to-field (point-min) p nil t)
                                       (constrain-to-field (point-max) p nil t))
                                 rows)
                      p (1+ p)))
              (nreverse rows)))"#);
        let value = vm.eval_source(&source).and_then(|v| v.display());
        assert_eq!(value.as_deref(), Ok(expected), "{insert}");
    }
}

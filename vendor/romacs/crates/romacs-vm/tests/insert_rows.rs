//! `romacs-insert-rows' against `insert' of the same text with the same
//! properties: every state a change leaves, seen by the same Lisp.
use romacs_vm::Vm;

/// `rt-reference' prints rows as `romacs-insert-rows' documents: one string,
/// whose properties are added to it where they go, as an insertion of it keeps them.
const LISP: &str = r##"
(defalias 'rt-trim (lambda (text i)
  (while (and (> i 0) (let ((c (aref text (1- i))))
                        (or (memq c '(?. ?…)) (and (memq c '(?? ?!)) (> i 1) (memq (aref text (- i 2)) '(?. ?…))))))
    (setq i (1- i)))
  i))
(defalias 'rt-fit (lambda (text width ellipsis opts)
  ;; (SHOWN ELIDED HIDDEN): the characters of TEXT that show, whether the
  ;; ellipsis follows them, and whether the rest stays, shown as it.
  (let ((cut (or (not (plist-member opts :cut)) (plist-get opts :cut)))
        (hide (and (eq (plist-get opts :elide) 'display) (not (equal ellipsis "")))))
    (if (or (null width) (not cut) (<= (string-width text) width)) (list (length text) nil nil)
      (let* ((ew (string-width ellipsis)) (elided (or hide (> width ew)))
             (end (if elided (- width ew) width)) (i 0) (w 0))
        (while (and (< i (length text)) (<= (+ w (char-width (aref text i))) end))
          (setq w (+ w (char-width (aref text i))) i (1+ i)))
        (list (if (and elided (> ew 0)) (rt-trim text i) i) elided hide))))))
(defalias 'rt-text (lambda (value) (cond ((null value) "") ((integerp value) (number-to-string value)) (t value))))
(defalias 'rt-own (lambda (text at length into)
  (let ((from 0))
    (while (< from length)
      (let ((to (min length (or (next-property-change from text) length))) (plist (text-properties-at from text)) pairs)
        (while plist (setq pairs (cons (list (car plist) (car (cdr plist))) pairs) plist (cdr (cdr plist))))
        (mapc (lambda (pair) (add-text-properties (+ at from) (+ at to) pair into)) pairs)
        (setq from to))))))
(defalias 'rt-under (lambda (from to plist into)
  (while (< from to)
    (let ((p plist))
      (while p
        (unless (let* ((plist (text-properties-at from into)) (category (plist-get plist 'category)))
                  (or (plist-member plist (car p)) (and category (symbolp category) (plist-member (symbol-plist category) (car p)))))
          (put-text-property from (1+ from) (car p) (car (cdr p)) into))
        (setq p (cdr (cdr p)))))
    (setq from (1+ from)))))
;; A cell's mark: (cell VALUE AT SHOWN HIDDEN END SPAN-END FROM COLUMN OPTIONS ELLIPSIS): its
;; text from AT, of which SHOWN characters show, to END, its padding and gap to SPAN-END, its lead from FROM.
(defalias 'rt-cell (lambda (value column opts ellipsis right last text)
  (let* ((fit (rt-fit value (aref column 1) ellipsis opts)) (shown (nth 0 fit)) (elided (nth 1 fit)) (hidden (nth 2 fit))
         (cell (concat (substring-no-properties value 0 (if hidden (length value) shown)) (if (and elided (not hidden)) ellipsis "")))
         (visible (+ (string-width (substring value 0 shown)) (if elided (string-width ellipsis) 0)))
         (pad (if hidden 0 (max 0 (- (or (aref column 1) 0) visible))))
         (gap (if last 0 (or (plist-get opts :gap) 1)))
         (from (length text)) (at (+ from (if right pad 0))) (end (+ at (length cell)))
         (line (concat text (if right (make-string pad ?\s) "") cell (make-string (+ (if right 0 pad) gap) ?\s))))
    (cons line (list 'cell value at shown hidden end (length line) from column opts ellipsis)))))
(defalias 'rt-mark-cell (lambda (mark text)
  (let ((value (nth 0 mark)) (at (nth 1 mark)) (shown (nth 2 mark)) (hidden (nth 3 mark)) (end (nth 4 mark))
        (span-end (nth 5 mark)) (from (nth 6 mark)) (column (nth 7 mark)) (opts (nth 8 mark)) (ellipsis (nth 9 mark)))
    (rt-own value at (if hidden (length value) shown) text)
    (when hidden (add-text-properties (+ at shown) (+ at (length value)) (list 'display ellipsis) text))
    (rt-under at end (plist-get opts :under) text)
    (add-text-properties at end (aref column 3) text)
    (add-text-properties end span-end (plist-get opts :pad) text)
    (add-text-properties from span-end (plist-get opts :whole) text))))
(defalias 'rt-reference (lambda (rows columns &optional properties start count ellipsis)
  (let* ((rows (append rows nil)) (rows (nthcdr (or start 0) rows)) (rows (if count (take count rows) rows)) (ellipsis (or ellipsis ""))
         (text "") marks)
    (mapc (lambda (row)
      (let ((line (length text)) (n 0))
        (mapc (lambda (column)
          (let ((made (rt-cell (rt-text (elt row (aref column 0))) column (and (> (length column) 4) (aref column 4)) ellipsis
                               (eq (aref column 2) 'right) (= n (1- (length columns))) text)))
            (setq text (car made) marks (cons (cdr made) marks) n (1+ n))))
          columns)
        (setq text (concat text "\n") marks (cons (list 'row row line (length text)) marks))))
      rows)
    (mapc (lambda (mark)
      (if (eq (car mark) 'cell)
          (rt-mark-cell (cdr mark) text)
        (mapc (lambda (p) (add-text-properties (nth 2 mark) (nth 3 mark) (list (car p) (cond ((integerp (cdr p)) (elt (nth 1 mark) (cdr p))) ((eq (cdr p) t) (nth 1 mark)) (t (car (cdr p))))) text)) properties)))
      (nreverse marks))
    (insert text)
    (length rows))))
(defvar rt-log nil)
(defvar rt-columns (vector (vector 0 6 'right nil) (vector 1 12 nil '(face bold mouse-face highlight)) (vector 2 nil nil '(help-echo ignore face italic))))
(defvar rt-props '((rt-id . 0) (rt-row . t) (rt-kind . (entry))))
(defvar rt-rows (vector (vector 1 "alpha" "one") (vector 20 "a very long title indeed" nil) (vector 300 "λόγος и слово далеко" "x y")
                        (vector 4 (propertize "own face here" 'face 'underline 'rt-own '(a b)) (concat "p" (propertize "q" 'face 'shadow 'rt-own 2) "r"))
                        (vector 5 "漢字漢字漢字漢字" "漢") (vector "six" "" "")))
(put 'rt-button 'face 'link)
(put 'rt-button 'mouse-face 'highlight)
(defvar rt-options
  (vector (vector 0 6 'right nil '(:whole (rt-col id) :pad (rt-pad p0) :gap 2))
          (vector 1 12 nil '(face bold) '(:under (help-echo "title" face italic) :whole (rt-col title) :pad (display (space :align-to 22))))
          (vector 2 8 nil nil '(:elide display :whole (rt-col note) :under (help-echo "note")))
          (vector 3 4 'right nil '(:cut nil :gap 0 :whole (rt-col num) :pad (rt-pad p3)))
          (vector 4 5 'right nil '(:elide display :pad (rt-pad p4)))
          (vector 5 nil nil '(face shadow) '(:gap 3 :whole (rt-col last) :borrow t :ltr t))))
(defvar rt-option-rows
  (vector (vector 1 "plain title" "short" 7 "x" "end")
          (vector 22 "Wait.........x" "abc.....defgh" 12345678 "abcdefgh" "")
          (vector 333 "So…?…?.....xyz" "trailing dots...." -5 "a.b.c.d" nil)
          (vector 4 (propertize "own face title ending.." 'face 'underline 'help-echo "own") (concat "n" (propertize "ot" 'face 'shadow) "e, long one…?") 1 2 3)
          (vector 5 (propertize "button cell" 'category 'rt-button 'button '(t) 'action 'ignore 'help-echo "b" 'follow-link t 'rt-a 1 'rt-b 2 'rt-c 3)
                  "漢字漢字漢字" "Really?!.... yes" 99999 "y")
          (vector 6 "Really?!.... yes" "" "" "" (propertize "own" 'face 'bold))))
(defalias 'rt-plists (lambda () (let ((at (point-min)) out) (while (< at (point-max)) (push (list at (text-properties-at at)) out) (setq at (next-property-change at nil (point-max)))) (nreverse out))))
(defalias 'rt-state (lambda (result)
  (list result (buffer-string) (rt-plists) (point) (point-min) (point-max) (buffer-modified-p) deactivate-mark (nreverse rt-log)
        (if (eq buffer-undo-list t) t (mapcar (lambda (e) (cond ((markerp (car-safe e)) (cons 'marker (cdr e))) ((eq (car-safe e) t) 'first) (t e))) buffer-undo-list))
        (mapcar (lambda (p) (list p (next-single-property-change (point-min) p) (previous-single-property-change (point-max) p))) '(face rt-id rt-own rt-kind help-echo)))))
"##;

/// Each setup of a buffer, with point where the rows go; `(rt-go)' inserts
/// them and gives what the rest observes.
const SETUPS: &[&str] = &[
    "(rt-go)",
    "(progn (insert \"before\\nafter\\n\") (goto-char 8) (rt-go))",
    "(progn (insert \"before\\n\") (put-text-property 1 5 'face 'bold) (put-text-property 3 8 'rt-id 9) (list (rt-go) (progn (goto-char 1) (rt-go))))",
    "(progn (insert (propertize \"abc\" 'face 'bold 'rt-id 1)) (goto-char 2) (rt-go))",
    "(progn (buffer-enable-undo) (insert \"x\") (undo-boundary) (let ((a (rt-go))) (undo-boundary) (list a buffer-undo-list)))",
    "(progn (buffer-enable-undo) (setq buffer-undo-list nil) (set-buffer-modified-p nil) (rt-go))",
    "(progn (insert \"abcd\") (goto-char 3) (let* ((m (copy-marker 3)) (n (copy-marker 3 t)) (k (copy-marker 4)) (o (make-overlay 1 3)) (p (make-overlay 1 3 nil nil t)) (q (make-overlay 3 5 nil t)) (r (make-overlay 3 5)) (e (make-overlay 3 3)) (s (rt-go))) (list s (mapcar 'marker-position (list m n k)) (mapcar (lambda (v) (list (overlay-start v) (overlay-end v))) (list o p q r e)))))",
    "(progn (insert \"abcdefgh\") (narrow-to-region 3 6) (goto-char (point-min)) (list (rt-go) (progn (goto-char (point-max)) (rt-go)) (progn (widen) (buffer-string))))",
    "(progn (rt-hooks) (insert \"ab\") (goto-char 2) (setq rt-log nil) (rt-go))",
    "(progn (rt-hooks) (let ((inhibit-modification-hooks t)) (rt-go)))",
    "(progn (set (make-local-variable 'first-change-hook) (list (lambda () (push 'first rt-log)))) (set-buffer-modified-p nil) (rt-go))",
    "(progn (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (push (list b e l (point)) rt-log)))) (rt-go))",
    "(progn (set (make-local-variable 'before-change-functions) (list (lambda (b e) (error \"boom\")))) (list (condition-case err (rt-go) (error err)) (buffer-string) before-change-functions))",
    "(progn (setq buffer-read-only t) (list (condition-case err (rt-go) (error (car err))) (buffer-string)))",
    "(progn (setq buffer-read-only t) (let ((inhibit-read-only t)) (rt-go)))",
    "(progn (insert (propertize \"ro\" 'read-only t)) (list (condition-case err (rt-go) (error (car err))) (progn (goto-char 2) (condition-case err (rt-go) (error (car err)))) (progn (goto-char 1) (rt-go))))",
    "(progn (insert (propertize \"st\" 'face 'bold 'front-sticky t 'rear-nonsticky nil)) (goto-char 2) (rt-go))",
    "(let ((a (buffer-modified-tick)) (b (buffer-chars-modified-tick))) (insert \"z\") (let ((c (buffer-modified-tick)) (d (buffer-chars-modified-tick))) (setq a (rt-go)) (list a (- (buffer-modified-tick) c) (- (buffer-chars-modified-tick) d))))",
    "(progn (insert \"(a\\n\") (list (rt-go) (parse-partial-sexp (point-min) (point))))",
    "(progn (set (make-local-variable 'before-change-functions) (list (lambda (b e) (garbage-collect)))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (garbage-collect)))) (rt-go))",
];

const HELPERS: &str = r##"
(defalias 'rt-display-table (lambda () (put 'display-table 'char-table-extra-slots 18) (make-char-table 'display-table nil)))
(defalias 'rt-hooks (lambda ()
  (set (make-local-variable 'before-change-functions) (list (lambda (b e) (push (list 'before b e (point) (buffer-size) inhibit-modification-hooks) rt-log))))
  (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (push (list 'after b e l (point) (buffer-substring b e)) rt-log))))))
"##;

/// A VM with the reference and the ROWS, inserted by FUNCTION in COLUMNS.
fn session(function: &str, rows: &str, columns: &str) -> Vm {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(LISP).unwrap();
    vm.eval_source(HELPERS).unwrap();
    vm.eval_source(&format!("(defalias 'rt-go (lambda () (rt-state ({function} {rows} {columns} rt-props nil nil \"…\"))))")).unwrap();
    vm
}

/// EXPRESSION's value, printed, where FUNCTION inserts the rows.
fn printed(function: &str, expression: &str) -> String {
    printed_in(function, "rt-rows", "rt-columns", expression)
}

/// EXPRESSION's value, printed, where FUNCTION inserts ROWS in COLUMNS.
fn printed_in(function: &str, rows: &str, columns: &str, expression: &str) -> String {
    session(function, rows, columns).eval_source(expression).and_then(|v| v.display()).unwrap_or_else(|e| panic!("{expression}: {e}"))
}

/// The SETUPS where the reference and the primitive differ, ROWS in COLUMNS.
fn differences(rows: &str, columns: &str) -> Vec<String> {
    let mut failures = vec![];
    for setup in SETUPS {
        let expression = format!("(with-temp-buffer (setq rt-log nil deactivate-mark nil) {setup})");
        let (native, lisp) = (printed_in("romacs-insert-rows", rows, columns, &expression), printed_in("rt-reference", rows, columns, &expression));
        if native != lisp { failures.push(format!("{setup}\n  native {native}\n  Lisp   {lisp}")); }
    }
    failures
}

#[test]
fn rows_inserted_at_once_leave_what_inserting_their_text_does() {
    let failures = differences("rt-rows", "rt-columns");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn columns_with_options_leave_what_inserting_their_text_does() {
    let failures = differences("rt-option-rows", "rt-options");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn some_rows_are_inserted_from_a_place() {
    for (start, count) in [("nil", "2"), ("2", "nil"), ("1", "3"), ("5", "9"), ("6", "nil"), ("nil", "0")] {
        let expression = |f: &str| format!("(with-temp-buffer (list ({f} rt-rows rt-columns rt-props {start} {count} \"…\") (buffer-string)))");
        assert_eq!(printed("ignore", &expression("romacs-insert-rows")), printed("ignore", &expression("rt-reference")), "{start} {count}");
    }
}

#[test]
fn rows_go_before_markers_where_asked() {
    let expression = |insert: &str| format!("(with-temp-buffer (insert \"abcd\") (goto-char 3) (let* ((m (copy-marker 3)) (n (copy-marker 3 t)) (k (copy-marker 2)) (o (make-overlay 1 3)) (p (make-overlay 3 5)) (e (make-overlay 3 3))) {insert} (list (buffer-string) (point) (mapcar 'marker-position (list m n k)) (mapcar (lambda (v) (list (overlay-start v) (overlay-end v))) (list o p e)))))");
    assert_eq!(printed("ignore", &expression("(romacs-insert-rows (vector (vector 1 \"x\")) (vector (vector 0 2) (vector 1)) nil nil nil nil t)")),
               printed("ignore", &expression("(insert-before-markers \"1  x\n\")")));
}

#[test]
fn rows_may_be_lists() {
    let expression = |rows: &str| format!("(with-temp-buffer (list (romacs-insert-rows {rows} rt-columns rt-props 1 4) (buffer-string)))");
    assert_eq!(printed("ignore", &expression("(append rt-rows nil)")), printed("ignore", &expression("rt-rows")));
    assert_eq!(printed("ignore", "(with-temp-buffer (list (romacs-insert-rows (list (list 1 \"a\" nil)) rt-columns) (buffer-substring-no-properties 1 (point-max))))"),
               "(1 \"     1 a            \\n\")");
}

#[test]
fn rows_that_take_lisp_end_the_print() {
    for cell in ["'(button)", "\"a\\nb\"", "\"a\\tb\"", "(propertize \"x\" 'display \"y\")", "(propertize \"x\" 'invisible t)",
                 "(string-to-unibyte \"\\300\")", "(propertize \"x\" 'rt-id 3)", "1.5", "[1]"] {
        let expression = format!("(with-temp-buffer (list (romacs-insert-rows (vector (vector 1 \"a\" \"b\") (vector 2 {cell} \"c\") (vector 3 \"d\" \"e\")) rt-columns rt-props) (buffer-size) (point)))");
        assert_eq!(printed("ignore", &expression), "(1 22 23)", "{cell}");
    }
}

#[test]
fn cells_that_a_column_option_or_a_category_gives_to_lisp_end_the_print() {
    // The first row's line: "1 ", a space, "abc" in the column, a newline.
    for (column, cell, size) in [
        ("[1 4 nil nil (:borrow t)]", "\"wider\"", 8),
        ("[1 4 nil nil (:borrow t)]", "12345", 8),
        ("[1 nil nil nil (:ltr t)]", "\"a שלום\"", 7),
        ("[1 nil nil nil (:ltr t)]", "\"مرحبا\"", 7),
        ("[1 8 nil nil]", "(progn (put 'rt-hidden 'invisible t) (propertize \"x\" 'category 'rt-hidden))", 12),
        ("[1 8 nil nil]", "(progn (put 'rt-shown 'display \"y\") (propertize \"x\" 'category 'rt-shown))", 12),
        ("[1 8 nil nil]", "(propertize \"x\" 'category \"no symbol\")", 12),
    ] {
        let expression = format!("(with-temp-buffer (list (romacs-insert-rows (vector (vector 1 \"abc\") (vector 2 {cell}) (vector 3 \"d\")) (vector [0 2] {column}) nil nil nil \"…\") (buffer-size)))");
        assert_eq!(printed("ignore", &expression), format!("(1 {size})"), "{column} {cell}");
    }
    // Too narrow for the ellipsis that would show in place of its tail.
    assert_eq!(printed("ignore", "(with-temp-buffer (romacs-insert-rows [[\"\"] [\"wide\"]] [[0 0 nil nil (:elide display)]] nil nil nil \"…\"))"), "1");
    for (column, cell) in [
        ("[1 4 nil nil (:borrow t)]", "\"fits\""),
        ("[1 nil nil nil (:ltr t)]", "\"λόγος\""),
        ("[1 nil nil nil]", "\"שלום\""),
        ("[1 8 nil nil]", "(progn (put 'rt-plain 'face 'link) (propertize \"x\" 'category 'rt-plain 'button '(t)))"),
    ] {
        let expression = format!("(with-temp-buffer (romacs-insert-rows (vector (vector 1 {cell})) (vector [0 2] {column}) nil nil nil \"…\"))");
        assert_eq!(printed("ignore", &expression), "1", "{column} {cell}");
    }
}

#[test]
fn a_cut_cell_has_no_stacked_dots_before_its_ellipsis() {
    let line = |cell: &str, options: &str| printed("ignore", &format!("(with-temp-buffer (let ((e \"…\")) (romacs-insert-rows (vector (vector {cell} \"|\")) (vector [0 12 nil nil {options}] [1]) nil nil nil e) (list (buffer-substring-no-properties 1 (point-max)) (let ((at (text-property-any 1 (point-max) 'display e))) (and at (list (1- at) (next-single-property-change at 'display)))))))"));
    for (cell, cut) in [
        ("\"Wait.........x\"", "(\"Wait…        |\\n\" nil)"),
        ("\"So…?…?.....xyz\"", "(\"So…          |\\n\" nil)"),
        ("\"Really?!.... yes\"", "(\"Really?!…    |\\n\" nil)"),
        ("\"Wait?........x\"", "(\"Wait?…       |\\n\" nil)"),
        ("\"twelve chars\"", "(\"twelve chars |\\n\" nil)"),
        ("\"no dots here, long\"", "(\"no dots her… |\\n\" nil)"),
    ] {
        assert_eq!(line(cell, "nil"), cut, "{cell}");
    }
    for (cell, hidden) in [
        ("\"Wait.........x\"", "(\"Wait.........x |\\n\" (4 15))"),
        ("\"no dots here, long\"", "(\"no dots here, long |\\n\" (11 19))"),
        ("\"twelve chars\"", "(\"twelve chars |\\n\" nil)"),
    ] {
        assert_eq!(line(cell, "(:elide display)"), hidden, "{cell}");
    }
}

#[test]
fn under_yields_to_what_a_cell_or_its_category_has() {
    let expression = |f: &str| format!("(with-temp-buffer (put 'rt-link 'face 'link) (put 'rt-link 'help-echo \"cat\") (list ({f} (vector (vector (propertize \"btn\" 'category 'rt-link 'button '(t)) (propertize \"own\" 'help-echo \"mine\") \"bare\")) (vector [0 nil nil nil (:under (face italic help-echo \"col\" rt-x 1))] [1 nil nil nil (:under (help-echo \"col\" face italic))] [2 nil nil nil (:under (help-echo \"col\"))]) nil nil nil \"…\") (rt-plists)))");
    let native = printed("ignore", &expression("romacs-insert-rows"));
    assert_eq!(native, printed("ignore", &expression("rt-reference")));
    assert_eq!(native, "(1 ((1 (rt-x 1 category rt-link button (t))) (4 nil) (5 (face italic help-echo \"mine\")) (8 nil) (9 (help-echo \"col\")) (13 nil)))");
}

#[test]
fn option_columns_take_no_ellipsis_and_collectible_keys() {
    let compare = |call: &str| {
        let expression = |f: &str| format!("(with-temp-buffer (let ((rt-key (make-symbol \"rt-key\"))) (list {} (garbage-collect) (buffer-string) (rt-plists))))", call.replace("FN", f));
        let native = printed("ignore", &expression("romacs-insert-rows"));
        assert_eq!(native, printed("ignore", &expression("rt-reference")), "{call}");
        assert!(!native.starts_with("(0 "), "{call}: {native}");
    };
    compare("(FN rt-option-rows rt-options rt-props nil nil nil)");
    compare("(FN rt-option-rows (vector (vector 1 8 nil nil (list :whole (list rt-key 1) :elide 'display)) (vector 2 nil nil (list rt-key 2))) rt-props)");
}

#[test]
fn a_change_that_must_be_seen_in_pieces_is_refused() {
    for setup in [
        "(set-buffer-multibyte nil)",
        "(make-indirect-buffer (current-buffer) \"rt-indirect\")",
        "(progn (insert (propertize \"a\" 'insert-behind-hooks (list 'ignore))))",
        "(progn (insert (propertize \"a\" 'insert-in-front-hooks (list 'ignore))) (goto-char 1))",
        "(progn (insert \"ab\") (goto-char 2) (overlay-put (make-overlay 1 2) 'insert-behind-hooks (list 'ignore)))",
        "(setq buffer-display-table (rt-display-table))",
    ] {
        let expression = format!("(with-temp-buffer {setup} (let ((size (buffer-size)) (tick (buffer-modified-tick))) (list (romacs-insert-rows rt-rows rt-columns rt-props) (- (buffer-size) size) (- (buffer-modified-tick) tick))))");
        assert_eq!(printed("ignore", &expression), "(0 0 0)", "{setup}");
    }
}

#[test]
fn bad_arguments_are_refused() {
    for (call, error) in [
        ("(romacs-insert-rows 1 rt-columns)", "wrong-type-argument"),
        ("(romacs-insert-rows (vector 1) rt-columns)", "wrong-type-argument"),
        ("(romacs-insert-rows rt-rows 1)", "wrong-type-argument"),
        ("(romacs-insert-rows rt-rows (vector (vector -1)))", "wrong-type-argument"),
        ("(romacs-insert-rows rt-rows rt-columns '((a . b)))", "wrong-type-argument"),
        ("(romacs-insert-rows rt-rows rt-columns '((rt-id . 0) (rt-id . 1)))", "error"),
        ("(romacs-insert-rows rt-rows rt-columns '((face . 0)))", "error"),
        ("(let ((rows (list (vector 1 \"a\" nil)))) (setcdr rows rows) (romacs-insert-rows rows rt-columns))", "circular-list"),
        ("(let ((row (list 1 \"a\" nil))) (setcdr row row) (romacs-insert-rows (list row) rt-columns))", "circular-list"),
        ("(let ((plist (list 'face 'bold))) (setcdr (cdr plist) plist) (romacs-insert-rows rt-rows (vector (vector 0 nil nil plist))))", "circular-list"),
        ("(let ((props (list '(rt-id . 0)))) (setcdr props props) (romacs-insert-rows rt-rows rt-columns props))", "circular-list"),
        ("(romacs-insert-rows '(1 . 2) rt-columns)", "wrong-type-argument"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:gap -1)]))", "wrong-type-argument"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:gap \"1\")]))", "wrong-type-argument"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:gap)]))", "wrong-type-argument"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:whole 5)]))", "wrong-type-argument"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:pad (face))]))", "wrong-type-argument"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:under (1 2))]))", "wrong-type-argument"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:elide t)]))", "error"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:wide t)]))", "error"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:whole (rt-id 1))]) '((rt-id . 0)))", "error"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:under (rt-id 1))]) '((rt-id . 0)))", "error"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:pad (rt-id 1))]) '((rt-id . 0)))", "error"),
        ("(romacs-insert-rows rt-rows (vector [0 nil nil nil (:elide display)]) '((display . 0)))", "error"),
        ("(let ((options (list :gap 1))) (setcdr (cdr options) options) (romacs-insert-rows rt-rows (vector (vector 0 nil nil nil options))))", "circular-list"),
        ("(let ((plist (list 'face 'bold))) (setcdr (cdr plist) plist) (romacs-insert-rows rt-rows (vector (vector 0 nil nil nil (list :whole plist)))))", "circular-list"),
    ] {
        let expression = format!("(with-temp-buffer (list (condition-case err {call} (error (car err))) (buffer-size)))");
        assert_eq!(printed("ignore", &expression), format!("({error} 0)"), "{call}");
    }
}

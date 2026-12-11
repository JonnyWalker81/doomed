use romacs_vm::Vm;

#[test]
fn binary_match_data_uses_integer_registers() {
    let mut vm = Vm::new();
    let actual = match vm.eval_source("(with-temp-buffer (set-buffer-multibyte nil) (insert \"ab\") (goto-char 1) (looking-at \"ab\") (list (match-data) (match-beginning 0) (match-end 0)))") {
        Ok(v) => v.display().unwrap(),
        Err(e) => format!("VM error: {e}"),
    };
    assert_eq!(actual, "((1 3) 1 3)", "binary match-data integers");
}

#[test]
fn match_string_copies_binary_properties_and_negative_string_bounds() {
    assert_matches_pinned_gnu([
        "(with-temp-buffer (set-buffer-multibyte nil) (insert (propertize \"abb\" 'face 'a)) (set-match-data (list 3 1 (current-buffer))) (let ((s (match-string 0))) (list (substring-no-properties s) (get-text-property 0 'face s) (multibyte-string-p s))))",
        "(progn (set-match-data '(1 -1)) (match-string 0 \"aλbc\"))",
    ]);
}

#[test]
fn cyclic_match_data_reuse_is_bounded() {
    let mut vm = Vm::new();
    let result = vm.eval_source("(progn (string-match \"a\" \"a\") (let ((r (list 0))) (setcdr r r) (condition-case e (match-data nil r) (error e))))").unwrap();
    assert_eq!(
        result.display().unwrap(),
        "(error \"Circular match-data reuse list\")",
        "bounded match-data reuse"
    );
}

#[test]
fn match_string_after_actual_compaction() {
    let mut vm = Vm::new();
    vm.set_gc_moving(true);
    vm.set_collection_floor(usize::MAX);
    vm.eval_source("(dotimes (i 80) (copy-sequence \"dead\")) (setq subject (copy-sequence \"αabcβ\")) (string-match \"\\\\(ab\\\\)c\" subject)").unwrap();
    let old = format!("{:?}", vm.eval_source("subject").unwrap());
    let before = vm.heap_stats().collections;
    vm.collect_garbage();
    let new = format!("{:?}", vm.eval_source("subject").unwrap());
    assert_ne!(old, new, "fixture must move the source string");
    assert!(vm.heap_stats().collections > before, "fixture must collect");
    vm.set_collection_floor(1);
    let actual = match vm.eval_source("(list (match-string 0 subject) (match-string 1 subject) (match-beginning 0) (match-end 0))") {
        Ok(v) => v.display().unwrap(),
        Err(e) => format!("VM error: {e}"),
    };
    assert_eq!(actual, "(\"abc\" \"ab\" 1 4)", "moving-GC match-string");
}

/// Match positions over characters of every internal width (ASCII, two-
/// to four-byte UTF-8, raw bytes), in strings and buffers, against pinned GNU.
#[test]
fn match_positions_over_mixed_widths_match_pinned_gnu() {
    const CASES: &str = r###"
(let ((s (concat "aé😀b" (string (unibyte-char-to-multibyte #xe9)) "λc😀d"))) (list (string-match "\\(😀\\)\\(.\\)" s) (match-data) (string-match "😀\\(.\\)" s 3) (match-data) (string-match "x" s) (string-match "d\\'" s)))
(with-temp-buffer (insert "ab😀λ\n" (string (unibyte-char-to-multibyte #xff)) "😀c\nλd") (goto-char 2) (list (re-search-forward "\\(λ\\)\n\\(.\\)" nil t) (match-data t) (point) (re-search-backward "😀" nil t) (point) (looking-at "😀\\(.\\)") (match-data t) (progn (goto-char (point-max)) (re-search-backward "^\\(.\\)" nil t)) (match-data t) (re-search-forward "zz" nil t)))
(with-temp-buffer (insert "aé😀λb😀\nλ😀c" (string (unibyte-char-to-multibyte #xe9)) "d😀") (goto-char (point-max)) (list (re-search-backward "😀" 8 t) (match-data t) (re-search-backward "😀\\(.\\)" 2 t) (match-data t) (progn (goto-char 12) (re-search-forward "d" (1- (point-max)) t)) (point) (progn (goto-char 13) (re-search-backward "λ" 9 t)) (point)))
(let ((s "aé😀λb😀λc")) (list (string-match "λ" s -3) (match-data) (string-match "😀\\(.\\)" s -4) (match-data) (string-match "a" s -8) (condition-case e (string-match "a" s -9) (error e))))
(with-temp-buffer (insert "é😀éé😀") (narrow-to-region 3 6) (goto-char (point-min)) (list (re-search-forward "é+" nil t) (match-data t) (re-search-forward "😀" nil t)))
"###;
    assert_matches_pinned_gnu(CASES.lines().filter(|line| !line.is_empty()));
}


/// Each of EXPRESSIONS evaluated by pinned GNU and by a VM with the Lisp
/// prelude, printed the same.
fn assert_matches_pinned_gnu<'a>(expressions: impl IntoIterator<Item = &'a str>) {
    let binary = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let mut failures = Vec::new();
    for expression in expressions {
        let source = format!("(prin1-to-string (condition-case e {expression} (error (list 'signal e))))");
        let output = std::process::Command::new(&binary).args(["-Q", "--batch", "--eval", &format!("(princ {source})")]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let expected = String::from_utf8(output.stdout).unwrap();
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let actual = vm.eval_source(&source).and_then(|v| v.display()).map(|printed| {
            serde_json::from_str::<String>(&printed).unwrap_or(printed)
        }).unwrap_or_else(|e| format!("ERR {e}"));
        if actual != expected {
            failures.push(format!("{expression}\n  GNU    {expected}\n  Romacs {actual}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Searches between random edits stream across store chunks (`regexp_chunked.rs`)
/// whose seams need not align with the accessible bounds: every assertion at a
/// seam, a bound, a narrowing, case folding, raw bytes and `syntax-table'
/// properties answer as GNU's whole text does.
/// Adjacent letters share a script: GNU's `\<' also stops between
/// scripts, which the engine's word boundary does not model yet.
#[test]
fn searches_between_edits_match_pinned_gnu() {
    const RANDOM: &str = r###"
(with-temp-buffer
  (let ((seed 7) (h 0) (i 0) (r nil) (pos 1) (pat nil)
        (pieces (vector "word " "é" "→" "\n" "Foo_bar " "x" "a" "z" "AB" "  " "\t" "→é " "ü\n\n"))
        (patterns ["\\bw[a-z]*" "^é" "→$" "\\_<x" "[[:upper:]]+" "o\\b" "\\(?:é\\|→\\)+" "\n\n" "\\w\\W" "a\\=" "\\`a" "z\\'" "^$" "\\>" "\\(a\\)\\1" "\\<" "[^a-z\n]+$" "\\=."]))
    (while (< i 600) (insert (aref pieces (% i 13))) (setq i (1+ i)))
    (setq i 0)
    (while (< i 4000)
      (setq seed (% (* seed 16807) 2147483647))
      (setq pos (+ (point-min) (% (/ seed 8) (1+ (- (point-max) (point-min))))))
      (setq pat (aref patterns (% (/ seed 64) 18)))
      (goto-char pos)
      (setq r (let ((op (% seed 9)))
                (cond ((= op 0) (insert (aref pieces (% (/ seed 16) 13))) (point))
                      ((= op 1) (delete-region pos (min (point-max) (+ pos (% (/ seed 32) 5)))) (point))
                      ((= op 2) (and (re-search-forward pat (and (= 0 (% (/ seed 1024) 2)) (min (point-max) (+ pos 90))) t) (list (point) (match-beginning 0))))
                      ((= op 3) (and (re-search-backward pat (and (= 0 (% (/ seed 1024) 2)) (max (point-min) (- pos 90))) t) (list (point) (match-end 0))))
                      ((= op 4) (and (looking-at pat) (match-end 0)))
                      ((= op 5) (and (re-search-forward pat nil t 2) (progn (replace-match "Q") (point))))
                      ((= op 6) (and (re-search-backward pat nil t 2) (progn (replace-match "") (point))))
                      ((= op 7) (setq case-fold-search (not case-fold-search)) (and (search-forward "ab" nil t) (point)))
                      (t (if (and (= (point-min) 1) (> (buffer-size) 200))
                             (narrow-to-region (+ (point-min) 70) (- (point-max) 70))
                           (widen))
                         (point-min)))))
      (setq h (% (+ (* h 31) (point) (cond ((null r) 1) ((consp r) (+ (* 7 (car r)) (car (cdr r)))) (t r))) 1000000007))
      (setq i (1+ i)))
    (widen)
    (list h (buffer-size) (buffer-substring 1 120))))
;;
(with-temp-buffer
  (let ((seed 11) (h 0) (i 0) (r nil) (pos 1) (parse-sexp-lookup-properties t))
    (while (< i 500) (insert "ab-cd_ef g.h ") (setq i (1+ i)))
    (setq i 0)
    (while (< i 3000)
      (setq seed (% (* seed 16807) 2147483647))
      (setq pos (1+ (% (/ seed 8) (buffer-size))))
      (goto-char pos)
      (setq r (let ((op (% seed 5)))
                (cond ((= op 0) (insert (if (= 0 (% (/ seed 16) 2)) "x-y" "_")) (point))
                      ((= op 1) (put-text-property pos (min (point-max) (+ pos 3)) 'syntax-table (if (= 0 (% (/ seed 16) 2)) '(2) '(1))) pos)
                      ((= op 2) (and (re-search-forward "\\w+\\b" nil t) (list (point) (match-beginning 0))))
                      ((= op 3) (and (re-search-backward "\\_<[a-z]" nil t) (list (point) (match-end 0))))
                      (t (delete-region pos (min (point-max) (1+ pos))) pos))))
      (setq h (% (+ (* h 31) (point) (cond ((null r) 1) ((consp r) (+ (* 7 (car r)) (car (cdr r)))) (t r))) 1000000007))
      (setq i (1+ i)))
    (list h (buffer-size))))
;;
(with-temp-buffer
  (let ((raw (string (unibyte-char-to-multibyte #xe9))) (i 0) (found nil))
    (while (< i 300) (insert "a " raw " λ\n") (setq i (1+ i)))
    (goto-char (point-min))
    (while (re-search-forward (concat (regexp-quote raw) " \\(.\\)") nil t)
      (setq found (cons (match-beginning 1) found))
      (replace-match (concat "<" raw "\\1>")))
    (while (re-search-backward (concat raw "\\(>\\)$") nil t)
      (setq found (cons (point) found))
      (replace-match "" t t nil 1))
    (list (length found) (car found) (nth 300 found) (buffer-size) (buffer-substring 1 40))))
"###;
    assert_matches_pinned_gnu(RANDOM.split("\n;;\n").map(str::trim));
}

/// Multi-chunk (> 96 KiB, 3+ store chunks) searches crossing 32 KiB seams:
/// forward, backward, looking-at, POSIX, backreferences, assertions, raw bytes,
/// unibyte, narrowing, and syntax-table properties match pinned GNU.
#[test]
fn multi_chunk_seam_searches_match_pinned_gnu() {
    const SEAMS: &str = r###"
(with-temp-buffer
  (insert (make-string 32765 ?x) "foobar" (make-string 32763 ?y) "aaaab\nfoo_bar éé→\n" (make-string 32764 ?z) "word1 word2")
  (let ((out nil))
    (goto-char (point-min))
    (push (and (re-search-forward "foobar" nil t) (list (point) (match-beginning 0))) out)
    (goto-char (point-min))
    (push (and (re-search-forward "a+b\\|a" nil t) (list (point) (match-beginning 0))) out)
    (goto-char (point-min))
    (push (and (posix-search-forward "a\\|aa\\|aaaab" nil t) (list (point) (match-beginning 0))) out)
    (goto-char (point-min))
    (push (and (re-search-forward "\\(a+\\)\\1" nil t) (list (point) (match-beginning 1) (match-end 1))) out)
    (goto-char (point-max))
    (push (and (re-search-backward "foobar" nil t) (list (point) (match-end 0))) out)
    (goto-char (point-max))
    (push (and (re-search-backward "^foo_bar" nil t) (list (point) (match-end 0))) out)
    (goto-char 32766)
    (push (and (looking-at "foobar") (match-end 0)) out)
    (goto-char 32768)
    (push (and (looking-at "obar") (match-end 0)) out)
    (goto-char 32769)
    (push (list (looking-at "\\`") (looking-at "\\b") (looking-at "\\B")) out)
    (narrow-to-region 32766 32772)
    (goto-char (point-min))
    (push (list (looking-at "\\`foobar\\'") (re-search-forward "bar\\'" nil t) (re-search-backward "\\`foo" nil t)) out)
    (widen)
    (nreverse out)))
;;
(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (make-string 32766 ?a) "bcdef" (make-string 32766 ?g) "hijk")
  (goto-char (point-min))
  (let ((f1 (and (re-search-forward "abcdef" nil t) (point)))
        (f2 (and (search-forward "ghijk" nil t) (point)))
        (b1 (and (re-search-backward "a+bcdef" nil t) (point))))
    (list f1 f2 b1)))
;;
(let ((cases '((32755 . "abcdefghijklMNOP") (32760 . "abcdefghijklMNOP") (32760 . "abcdefghijklMNOx")))
      (out nil))
  (while cases
    (let* ((c (car cases)) (pad (car c)) (mid (cdr c)))
      (with-temp-buffer
        (insert (make-string pad ?z) mid (make-string 32768 ?z))
        (goto-char (point-min))
        (let ((case-fold-search nil))
          (re-search-forward "\\(abcdefghijklMNOP\\)\\|\\(cdefgh\\)")
          (let ((regs (list (match-string 0) (match-beginning 0) (match-end 0)
                            (match-beginning 1) (match-beginning 2))))
            (replace-match "X" t t)
            (setq out (cons (list regs (buffer-substring-no-properties (1+ pad) (+ pad 11))) out))))))
    (setq cases (cdr cases)))
  (nreverse out))
"###;
    assert_matches_pinned_gnu(SEAMS.split("\n;;\n").map(str::trim));
}

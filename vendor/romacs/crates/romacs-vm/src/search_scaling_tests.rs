//! Scaling probes: a loop of searches and edits over a buffer of N lines
//! copies O(N) bytes in all, not O(N) per edit. Counted, not timed: the
//! bytes texts copy whole or move (`text::copied_bytes'), at N and 4N.
use crate::Vm;

/// The bytes LOOP copies over a buffer of LINES lines `wordI/ABC'.
fn copied(lines: usize, body: &str) -> usize {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let source = format!(
        "(with-temp-buffer
           (let ((i 0)) (while (< i {lines}) (insert \"word\" (number-to-string i) \"/ABC (x)\\n\") (setq i (1+ i))))
           (goto-char (point-min))
           (insert \"x\")
           {body})"
    );
    let before = crate::text::copied_bytes();
    vm.eval_source(&source).unwrap();
    crate::text::copied_bytes() - before
}

/// Each loop copies at most about four times as much over four times the
/// lines (a quadratic loop copies sixteen), and a small multiple of the
/// text: a quadratic loop over 4000 lines copies thousands of times it.
fn assert_linear(name: &str, body: &str) {
    let (small, large) = (copied(1000, body), copied(4000, body));
    let text = 4000 * "word1000/ABC (x)\n".len();
    eprintln!("{name}: {small} bytes copied at 1000 lines, {large} at 4000");
    assert!(large <= 5 * small.max(256) && large <= 20 * text, "{name}: {small} bytes at 1000 lines, {large} at 4000");
}

#[test]
fn search_edit_loops_copy_linearly() {
    let loops = [
        ("re-search-forward + replace-match", r#"(while (re-search-forward "/[^\n]*$" nil t) (replace-match ""))"#),
        ("re-search-backward + replace-match", r#"(goto-char (point-max)) (while (re-search-backward "/[A-Z]+" nil t) (replace-match "-\\&") (goto-char (match-beginning 0)))"#),
        ("search-forward + delete-region", r#"(while (search-forward "/" nil t) (delete-region (1- (point)) (line-end-position)))"#),
        ("looking-at + forward-line", r#"(while (not (eobp)) (when (looking-at "word\\([0-9]+\\)") (replace-match "W\\1" t)) (forward-line 1))"#),
        ("bounded search + insert", r#"(while (re-search-forward "\\bA" (line-end-position 2) t) (insert "b") (forward-line 1))"#),
        ("char-before, forward-word, current-column", r#"(while (not (eobp)) (insert "y") (char-before) (forward-word 1) (current-column) (forward-line 1))"#),
        ("parse-partial-sexp per line", r#"(while (not (eobp)) (insert "z") (parse-partial-sexp (line-beginning-position) (line-end-position)) (forward-line 1))"#),
    ];
    for (name, body) in loops {
        assert_linear(name, body);
    }
}

const FLUSH_LINES: &str = r#"
    (goto-char (point-min))
    (while (and (not (eobp)) (re-search-forward "^word[0-9]*[05]/" nil t))
      (delete-region (save-excursion (goto-char (match-beginning 0))
                                     (forward-line 0) (point))
                     (progn (forward-line 1) (point))))"#;

const KEEP_LINES: &str = r#"
    (goto-char (point-min))
    (let ((start (point)) (end (point-max-marker)))
      (while (< (point) end)
        (if (not (re-search-forward "^word[0-9]*[05]/" end 'move))
            (delete-region start end)
          (let ((keep (line-beginning-position)))
            (when (< start keep) (delete-region start keep))))
        (setq start (save-excursion (forward-line 1) (point))))
      (set-marker end nil))"#;

fn assert_file_round_trip(name: &str, body: &str) {
    let prefix = std::env::temp_dir().join("romacs-search-scaling-");
    let prefix = prefix.to_string_lossy();
    let source = format!(
        r#"(let ((file (make-temp-file-internal {prefix:?} nil "" nil)))
             (unwind-protect
                 (progn
                   (write-region (point-min) (point-max) file nil 'silent)
                   (erase-buffer)
                   (insert-file-contents file))
               (delete-file file)))
           {body}"#
    );
    assert_linear(name, &source);
}

#[test]
fn flush_lines_after_buffer_hash_copies_linearly() {
    assert_linear("flush after buffer-hash", &format!("(buffer-hash) {FLUSH_LINES}"));
}

#[test]
fn keep_lines_after_buffer_hash_copies_linearly() {
    assert_linear("keep after buffer-hash", &format!("(buffer-hash) {KEEP_LINES}"));
}

#[test]
fn flush_lines_after_file_round_trip_copies_linearly() {
    assert_file_round_trip("flush after file round trip", FLUSH_LINES);
}

#[test]
fn keep_lines_after_file_round_trip_copies_linearly() {
    assert_file_round_trip("keep after file round trip", KEEP_LINES);
}

fn assert_control(name: &str, setup: &str) {
    assert_linear(&format!("flush: {name}"), &format!("{setup} {FLUSH_LINES}"));
    assert_linear(&format!("keep: {name}"), &format!("{setup} {KEEP_LINES}"));
}

#[test]
fn line_edits_after_buffer_string_copy_linearly() {
    assert_control("buffer-string", "(buffer-string)");
}

#[test]
fn raw_byte_line_edits_copy_linearly() {
    assert_control(
        "raw byte",
        r#"(goto-char (point-max)) (insert (unibyte-string 255)) (buffer-hash)"#,
    );
}

#[test]
fn unibyte_line_edits_copy_linearly() {
    assert_control("unibyte", "(set-buffer-multibyte nil) (buffer-hash)");
}

#[test]
fn midpoint_overwrite_then_looking_at_copies_linearly() {
    assert_linear(
        "midpoint overwrite + looking-at",
        r#"(buffer-hash)
           (let* ((mid (/ (point-max) 2))
                  (original (char-after mid))
                  (other (if (= original ?z) ?y ?z))
                  (i 0))
             (goto-char (point-min))
             (while (< i (/ (point-max) 20))
               (subst-char-in-region mid (1+ mid) original other)
               (looking-at "xword")
               (subst-char-in-region mid (1+ mid) other original)
               (looking-at "xword")
               (setq i (1+ i))))"#,
    );
}

#[test]
fn warm_search_view_keeps_gap_across_edits() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(r#"(insert (make-string 4096 ?a)) (goto-char (point-min)) (looking-at "a")"#).unwrap();
    vm.eval_source("(delete-region 1 2)").unwrap();
    let before = crate::text::copied_bytes();
    vm.eval_source(r#"(goto-char (point-min)) (looking-at "a")"#).unwrap();
    assert_eq!(crate::text::copied_bytes() - before, 0);

    vm.eval_source("(delete-region 1 2)").unwrap();
    let before = crate::text::copied_bytes();
    vm.eval_source(r#"(goto-char (point-min)) (looking-at "a")"#).unwrap();
    assert_eq!(crate::text::copied_bytes() - before, 0);
}

/// Typing after a whole-text read: keys at the top of the buffer, each
/// followed by a search at point (a per-key reader, as font-lock and
/// `looking-at` in post-command code are), copy a small multiple of the
/// text in all, not the text after point once per key.
#[test]
fn keys_at_the_top_after_a_whole_text_read_copy_linearly() {
    assert_linear(
        "keys at the top + looking-at",
        r#"(buffer-hash)
           (goto-char (point-min))
           (let ((i 0))
             (while (< i 200)
               (insert "k")
               (looking-at "word")
               (setq i (1+ i))))"#,
    );
}

/// A line's edge inside a field reads the text between it and the field's:
/// it copies nothing, and leaves no whole-text copy for the next edit to
/// keep up to date.
#[test]
fn line_edges_in_a_field_copy_nothing() {
    for (form, end) in [("(line-beginning-position)", "(- (point-max) 2)"), ("(line-end-position)", "(- (point-max) 9)"),
                        ("(field-beginning)", "(- (point-max) 2)"), ("(field-end)", "(- (point-max) 9)"),
                        ("(constrain-to-field (point-min) (point) nil t)", "(- (point-max) 2)")] {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source(
            r#"(let ((i 0))
                 (while (< i 20000) (insert "word" (number-to-string i) "/ABC (x)\n") (setq i (1+ i)))
                 (insert "prompt> in")
                 (put-text-property (- (point-max) 10) (- (point-max) 2) 'field 'prompt)
                 (goto-char (point-min)) (insert "x"))"#,
        ).unwrap();
        vm.eval_source(&format!("(goto-char {end})")).unwrap();
        let before = crate::text::copied_bytes();
        vm.eval_source(form).unwrap();
        assert_eq!(crate::text::copied_bytes() - before, 0, "{form}");
        vm.eval_source("(progn (goto-char (point-min)) (insert \"y\"))").unwrap();
        assert_eq!(crate::text::copied_bytes() - before, 0, "an edit after {form}");
    }
}

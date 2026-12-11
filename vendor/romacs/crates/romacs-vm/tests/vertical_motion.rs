//! `vertical-motion' (indent.c Fvertical_motion) against pinned GNU in
//! batch, on its initial 80-column frame: continued lines, short, empty
//! and non-ASCII lines, truncation (in a narrowing, and where invisible
//! text hides a newline), counts that run past either end or over more
//! rows than a motion goes between its polls, the argument
//! checks and `line-pixel-height`. Batch moves over paint's layout in the
//! frame's cells (VM2-VMOTION1).
use romacs_vm::Vm;
#[path = "support/cells.rs"]
mod cells;

/// One expression per line, each in a fresh buffer.
const CASES: &str = r###"
(progn (insert "short\n" (make-string 25 ?x) "\nab\n\nlast") (goto-char 3) (list (vertical-motion 1) (point) (vertical-motion 1) (point) (vertical-motion '(2 . 1)) (point) (vertical-motion -2) (point) (vertical-motion '(1.6 . 3)) (point) (vertical-motion 10) (point) (vertical-motion -20) (point)))
(progn (insert "a\n" (make-string 200 ?y) "\nλόγος é ü\n" (make-string 79 ?z) "\n" (make-string 80 ?w) "\nend") (goto-char 1) (let (out) (dotimes (_ 9) (push (list (vertical-motion 1) (point)) out)) (dotimes (_ 9) (push (list (vertical-motion -1) (point)) out)) (nreverse out)))
(progn (insert (make-string 200 ?y) "\nb") (goto-char 120) (list (vertical-motion 0) (point) (progn (goto-char 120) (vertical-motion 1)) (point) (progn (goto-char 120) (vertical-motion -1)) (point) (progn (goto-char 170) (vertical-motion -2)) (point)))
(progn (insert (make-string 200 ?y) "\nb\n" (make-string 100 ?q)) (setq truncate-lines t) (goto-char 150) (list (vertical-motion 1) (point) (vertical-motion 1) (point) (vertical-motion -2) (point)))
(progn (insert "x") (list (condition-case e (vertical-motion 'a) (error e)) (condition-case e (vertical-motion '(a . 1)) (error e)) (condition-case e (vertical-motion 1 'w) (error e)) (condition-case e (vertical-motion 1 nil 'c) (error e)) (vertical-motion 0) (vertical-motion 1) (vertical-motion -1)))
(progn (insert "ab\n" (make-string 200 ?y)) (list (line-pixel-height) (progn (goto-char 150) (line-pixel-height)) (progn (goto-char (point-max)) (line-pixel-height))))
(progn (insert "aa\n" (make-string 300 ?x) "\nbb\ncc") (setq truncate-lines t) (narrow-to-region 5 (point-max)) (goto-char 100) (list (vertical-motion -1) (point) (vertical-motion 2) (point) (vertical-motion 5) (point) (vertical-motion -9) (point)))
(progn (insert "a\nb\nc\nd\n") (setq truncate-lines t) (put-text-property 2 3 'invisible t) (goto-char 1) (list (vertical-motion 1) (point) (vertical-motion 1) (point) (vertical-motion -1) (point) (vertical-motion -1) (point)))
(progn (insert "\n\n\n") (goto-char (point-max)) (list (vertical-motion -1) (point) (vertical-motion -5) (point) (vertical-motion 5) (point)))
(progn (dotimes (i 1500) (insert (make-string (% (* i 37) 250) ?a) "\n")) (goto-char 1) (list (vertical-motion 2600) (point) (vertical-motion -2000) (point) (vertical-motion 9000) (point) (vertical-motion -9000) (point)))
(progn (dotimes (_ 1500) (insert (make-string 200 ?a) "\n")) (mapcar (lambda (at) (mapcar (lambda (n) (goto-char at) (let ((moved (vertical-motion n)) (to (point))) (list moved to (progn (vertical-motion (- moved)) (point))))) '(1023 1024 1025 2048 2500 -1023 -1024 -1025 -2048 -2500))) '(150751 150881)))
"###;

/// A VM as GNU's batch shows text: the initial 80-column terminal frame,
/// laid out in its cells.
fn batch_vm() -> Vm {
    let mut vm = Vm::new();
    vm.eval_source("(setq noninteractive t)").unwrap();
    vm.set_frame_geometry(80, 25, 1, 1).unwrap();
    cells::attach(&mut vm);
    vm.install_lisp_prelude().unwrap();
    vm
}

/// Each of CASES, in a new buffer the selected window shows, as VM
/// answers it, where pinned GNU answers otherwise.
fn differ_from_gnu(vm: &mut Vm, cases: &[String]) -> Vec<String> {
    let binary = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let mut failures = Vec::new();
    for case in cases {
        let source = format!("(progn (when (get-buffer \"vm\") (kill-buffer \"vm\")) (set-buffer (get-buffer-create \"vm\")) (set-window-buffer nil (current-buffer)) {case})");
        let output = std::process::Command::new(&binary).args(["-Q", "--batch", "--eval", &format!("(prin1 {source})")]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let expected = String::from_utf8(output.stdout).unwrap();
        let actual = vm.eval_source(&source).and_then(|v| v.display());
        if actual.as_deref() != Ok(expected.as_str()) {
            failures.push(format!("{case}\n  GNU    {expected}\n  Romacs {actual:?}"));
        }
    }
    failures
}

#[test]
fn vertical_motion_matches_pinned_gnu_in_batch() {
    let mut vm = batch_vm();
    let cases: Vec<String> = CASES.lines().filter(|line| !line.is_empty()).map(str::to_owned).collect();
    let failures = differ_from_gnu(&mut vm, &cases);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Motion from points along SETUP's text by counts small and large, each
/// answer (POINT COUNT MOVED REACHED).
fn motions(setup: &str) -> String {
    let points = "(list (point-min) (+ (point-min) 7) (/ (+ (point-min) (point-max)) 2) (- (point-max) 3) (point-max))";
    format!("(progn {setup} (set-window-start nil (point-min)) (let (out) (dolist (at {points}) (dolist (n '(0 1 3 -1 -4 200 -200 1000 -1000)) \
      (goto-char at) (push (list at n (vertical-motion n) (point)) out))) (nreverse out)))")
}

/// Lines longer than a row question first reads of them, continued and
/// truncated, with TABs and wide characters, and in a narrowing, as
/// pinned GNU's batch moves over them.
#[test]
fn vertical_motion_over_long_lines_matches_pinned_gnu() {
    let setups = [
        "(insert \"a\\n\" (make-string 40000 ?y) \"\\nb\\n\")",
        "(setq truncate-lines t) (insert (make-string 40000 ?t) \"\\nmid\\n\" (make-string 30000 ?u)) (put-text-property 5 6 'face 'bold)",
        "(dotimes (i 300) (insert (format \"%d\\t中文字\\tx%s\\n\" i (make-string (% (* i 13) 200) ?z))))",
        "(insert (make-string 30000 ?n) \"\\nmid\\n\" (make-string 30000 ?m)) (narrow-to-region 200 50000)",
    ];
    let cases: Vec<String> = setups.iter().map(|setup| motions(setup)).collect();
    let failures = differ_from_gnu(&mut batch_vm(), &cases);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Text hidden at a line's start, continued and truncated, and newlines
/// hidden there, which start no line: motion stands where pinned GNU's
/// batch stands (the iterator port answers where text is hidden,
/// VM2-VMOTION1).
#[test]
fn vertical_motion_over_hidden_starts_matches_pinned_gnu() {
    let setups = [
        "(insert \"hidden \" (make-string 200 ?s) \"\\nb\\nc\\n\") (put-text-property 1 5 'invisible t)",
        "(setq truncate-lines t) (insert \"hidden \" (make-string 200 ?s) \"\\nb\\nc\\n\") (put-text-property 1 5 'invisible t)",
        "(insert \"\\n\\nx\\ny\") (put-text-property 1 3 'invisible t)",
    ];
    let cases: Vec<String> = setups.iter().map(|setup| motions(setup)).collect();
    let failures = differ_from_gnu(&mut batch_vm(), &cases);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

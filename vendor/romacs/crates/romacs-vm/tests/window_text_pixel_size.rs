//! window-text-pixel-size, buffer-text-pixel-size and posn-at-point
//! against pinned GNU in batch. GNU measures on its initial terminal
//! frame, 80 columns by 25 lines of 1x1 characters; the VM boots with
//! that geometry and GNU's Lisp as the package ERT runner does. Each case
//! runs in a fresh buffer shown in the selected window, from one Lisp
//! expression per line.
use romacs_vm::Vm;
use std::path::Path;
#[path = "support/gui_probe.rs"]
mod gui_probe;
use gui_probe::gnu_ert_vm;

const SETUP: &str = r#"(progn (let ((ignore-window-parameters t)) (delete-other-windows)) (setq truncate-partial-width-windows 50) (dolist (b (quote ("*w*" "*side*"))) (when (get-buffer b) (kill-buffer b))) (set-buffer (get-buffer-create "*w*")) (set-window-buffer nil (current-buffer)))"#;

const CASES: &str = r###"
(list (window-text-pixel-size) (progn (insert "abc") (window-text-pixel-size)) (progn (insert "\n") (window-text-pixel-size)))
(progn (insert "abc\nde\n\n") (setq mode-line-format "%-") (list (window-text-pixel-size) (window-text-pixel-size nil nil t) (window-text-pixel-size nil nil nil nil nil t) (window-text-pixel-size nil nil nil nil nil nil t) (window-text-pixel-size nil nil nil nil nil 'mode-line) (window-text-pixel-size nil nil nil nil nil 'header-line)))
(mapcar (lambda (n) (erase-buffer) (insert (make-string n ?x)) (list n (window-text-pixel-size) (progn (insert "\n") (window-text-pixel-size)) (progn (insert "y") (window-text-pixel-size)))) '(0 1 78 79 80 81 157 158 159 160 237 238))
(progn (insert (make-string 200 ?x)) (list (window-text-pixel-size nil nil nil t) (window-text-pixel-size nil nil nil 1000) (window-text-pixel-size nil nil nil 3) (window-text-pixel-size nil nil nil 0) (window-text-pixel-size nil nil nil -5) (window-text-pixel-size nil nil nil 'x)))
(progn (insert (make-string 200 ?x)) (setq truncate-lines t) (list (window-text-pixel-size) (window-text-pixel-size nil nil nil 1000) (window-text-pixel-size nil nil nil 50)))
(progn (insert "a\tb\n\C-a\n\177x\n") (list (window-text-pixel-size) (progn (setq ctl-arrow nil) (window-text-pixel-size)) (progn (setq tab-width 4) (window-text-pixel-size))))
(progn (insert "日本語\néé́z") (list (window-text-pixel-size) (window-text-pixel-size nil 1 3) (window-text-pixel-size nil 5 8)))
(progn (insert "ab\ncdef\ngh") (list (window-text-pixel-size nil 2 6) (window-text-pixel-size nil 4 5) (window-text-pixel-size nil 5 5) (window-text-pixel-size nil 3 3) (window-text-pixel-size nil '(4 . 0))))
(progn (insert "  \n\n  ab\n cd  \n \n\n") (list (window-text-pixel-size nil t t) (window-text-pixel-size nil t nil) (window-text-pixel-size nil nil t)))
(progn (insert " \n  λx  \nμ \t\n \n") (list (window-text-pixel-size nil t t) (window-text-pixel-size nil t) (window-text-pixel-size nil nil t) (progn (erase-buffer) (insert "λ") (window-text-pixel-size nil t t)) (progn (insert " \t ") (goto-char 1) (insert " \n") (window-text-pixel-size nil t t))))
(progn (insert "ab\ncdef\ngh\nij\nkl") (list (window-text-pixel-size nil nil nil nil 2) (window-text-pixel-size nil nil nil 2 nil) (window-text-pixel-size nil nil nil 2 3 t) (window-text-pixel-size nil nil nil nil 0) (window-text-pixel-size nil nil nil nil 'x)))
(progn (insert "a\tb") (list (window-text-pixel-size nil 1 2) (window-text-pixel-size nil 1 3) (window-text-pixel-size nil 3 4)))
(progn (insert "\n\n\n") (list (window-text-pixel-size nil 1 1) (window-text-pixel-size nil 2 2) (window-text-pixel-size nil 2 3) (window-text-pixel-size nil 1 4) (window-text-pixel-size nil 1 4 nil nil nil t) (window-text-pixel-size nil 4 4)))
(progn (insert "ab") (list (window-text-pixel-size nil 1 3 nil nil nil t) (window-text-pixel-size nil 1 2 nil nil nil t) (window-text-pixel-size nil 3 1) (window-text-pixel-size nil 0 99) (window-text-pixel-size nil (copy-marker 2) (point-max-marker))))
(list (condition-case e (window-text-pixel-size nil "x") (error e)) (condition-case e (window-text-pixel-size nil '(1 . x)) (error e)) (condition-case e (window-text-pixel-size nil nil 'x) (error e)) (condition-case e (window-text-pixel-size 'w) (error e)) (condition-case e (window-text-pixel-size nil (make-marker)) (error e)))
(progn (insert "abc" (propertize "hidden" 'invisible t) "de\nfg") (list (window-text-pixel-size) (window-text-pixel-size nil 1 5) (window-text-pixel-size nil 4 10) (window-text-pixel-size nil 5 12)))
(progn (insert "one\n" (propertize "two\nthree\n" 'invisible t) "four") (list (window-text-pixel-size) (window-text-pixel-size nil 5 15) (window-text-pixel-size nil 15)))
(progn (insert "abchiddende\nfg\nhi") (put 'wtps-hide 'invisible t) (overlay-put (make-overlay 4 10) 'category 'wtps-hide) (set (make-local-variable 'char-property-alias-alist) '((invisible fold))) (overlay-put (make-overlay 13 16) 'fold t) (list (window-text-pixel-size) (window-text-pixel-size nil 1 5) (window-text-pixel-size nil 4 12) (window-text-pixel-size nil 12)))
(progn (insert "a" (propertize " " 'display '(space :align-to 10)) "b" (propertize "x" 'display '(space :width 3.7)) (propertize "x" 'display '(space :width (5))) (propertize "y" 'display '(space))) (window-text-pixel-size))
(progn (insert "ab" (propertize "c" 'display '(height 2.0)) (propertize "d" 'display '(raise 0.5)) (propertize "e" 'display '(image :type png :file "x.png")) (propertize "f" 'display '((margin left-margin) "M")) (propertize "g" 'display '(left-fringe right-arrow))) (list (window-text-pixel-size) (condition-case e nil (error e))))
(progn (insert "abcdef") (let ((o (make-overlay 2 3))) (overlay-put o 'before-string (concat "x" (propertize "hidden" 'invisible t) (propertize "y" 'display "DD") (propertize "z" 'display '(space :width 4))))) (window-text-pixel-size))
(progn (setq word-wrap t) (insert "the quick brown fox jumps over the lazy dog the quick brown fox jumps over the lazy dog and more words here") (list (window-text-pixel-size) (window-text-pixel-size nil 1 80) (window-text-pixel-size nil nil nil 20)))
(progn (setq word-wrap t) (insert (make-string 100 ?a) " " (make-string 30 ?b) "\n" (make-string 79 ?c) " d") (list (window-text-pixel-size) (window-text-pixel-size nil nil nil 40)))
(progn (insert (make-string 78 ?a) "日本" (make-string 3 ?b) "\t" (make-string 70 ?c) "\tz") (list (window-text-pixel-size)))
(progn (insert (propertize "abc" 'line-prefix "PRE") "\n" (propertize (make-string 90 ?y) 'wrap-prefix (propertize "W" 'invisible t))) (list (window-text-pixel-size) (window-text-pixel-size nil 5)))
(progn (insert "abc d\u00ADe\u200Bf‑g") (list (window-text-pixel-size) (let ((nobreak-char-display nil)) (window-text-pixel-size)) (let ((nobreak-char-display 'x)) (window-text-pixel-size))))
(progn (insert "a\u0085b\U000E0080c") (list (window-text-pixel-size) (let ((display-raw-bytes-as-hex t)) (window-text-pixel-size))))
(progn (insert "ab\ncd") (setq buffer-display-table (make-display-table)) (aset buffer-display-table ?a [?x ?y ?z]) (aset buffer-display-table ?c []) (set-display-table-slot buffer-display-table 'selective-display [?! ?!]) (list (window-text-pixel-size) (window-text-pixel-size nil 1 2) (progn (insert (propertize "inv" 'invisible 'q)) (add-to-invisibility-spec '(q . t)) (window-text-pixel-size))))
(progn (insert "abc") (narrow-to-region 2 3) (list (window-text-pixel-size) (window-text-pixel-size nil 1 9) (window-text-pixel-size nil t t)))
(progn (insert "abc") (with-temp-buffer (insert "longer text here") (list (window-text-pixel-size) (buffer-text-pixel-size) (buffer-text-pixel-size "*w*") (buffer-text-pixel-size nil nil 4) (buffer-text-pixel-size nil nil nil nil 3 7))))
(list (posn-at-point) (posn-at-point 1) (posn-at-point nil (selected-window)) (posn-at-point 1 (minibuffer-window)) (condition-case e (posn-at-point "x") (error e)) (condition-case e (posn-at-point 1 'w) (error e)))
(progn (insert "abc") (let ((o (make-overlay 1 2))) (overlay-put o 'display "X") (overlay-put o 'invisible t)) (list (window-text-pixel-size) (progn (put-text-property 2 3 'display '(when t . "Q")) (window-text-pixel-size)) (progn (put-text-property 2 3 'display '(when nil . "Q")) (window-text-pixel-size))))
(progn (insert "abcdef") (let ((o (make-overlay 2 4))) (overlay-put o 'before-string "WIN") (overlay-put o 'window (split-window))) (list (window-text-pixel-size) (window-text-pixel-size (next-window))))
(progn (setq word-wrap t) (insert (mapconcat (lambda (n) (make-string n ?w)) '(10 20 30 15 5 40 7 7 7 60 3) " ")) (list (window-text-pixel-size) (window-text-pixel-size nil nil nil 30) (window-text-pixel-size nil 1 75 nil nil nil t)))
(progn (setq word-wrap t) (insert "aaaa bbbb\tcccc " (make-string 70 ?d) "\n" (make-string 79 ?e) "\n" (make-string 78 ?f) " g") (list (window-text-pixel-size) (window-text-pixel-size nil 87 170)))
(progn (insert "ab" (propertize "X" 'display "DISPLAY") "cd" (propertize "Y" 'display '(space :width 4)) "e") (list (window-text-pixel-size nil 3 3) (window-text-pixel-size nil 3 4) (window-text-pixel-size nil 4 5) (window-text-pixel-size nil 1 3) (window-text-pixel-size nil 3 6) (window-text-pixel-size nil 6 7) (window-text-pixel-size nil 7 8)))
(progn (insert (make-string 79 ?a) "日" "b\n" (make-string 78 ?a) "\t" "c\n" (make-string 77 ?a) "\C-a\C-b" "d") (list (window-text-pixel-size) (window-text-pixel-size nil 1 80) (window-text-pixel-size nil 80 81) (window-text-pixel-size nil 163 245) (window-text-pixel-size nil 242 244)))
(progn (setq truncate-lines t) (insert (make-string 79 ?a) "日" "b\n" (make-string 78 ?a) "\tc\n\n" (make-string 120 ?z)) (list (window-text-pixel-size) (window-text-pixel-size nil 1 80) (window-text-pixel-size nil nil nil 200)))
(progn (insert (propertize "abc\n" 'invisible t) "def") (list (window-text-pixel-size) (window-text-pixel-size nil 1 3) (window-text-pixel-size nil 5) (window-text-pixel-size nil t t)))
(progn (insert "a" (propertize "b" 'display '(space :align-to 40)) "c" (propertize "d" 'display '(space :align-to (0.5 . text))) "e" (propertize "f" 'display '(space :align-to (+ left 20))) "g" (propertize "h" 'display '(space :align-to center)) "i" (propertize "j" 'display '(space :width (+ 2 3))) "k" (propertize "l" 'display '(space :width tab-width))) (list (window-text-pixel-size) (window-text-pixel-size nil 1 4)))
(progn (insert (propertize "x" 'display '(space :width -3)) (propertize "y" 'display '(space :width 0)) (propertize "z" 'display '(space :width foo)) (propertize "w" 'display '(space :align-to 0)) "q") (window-text-pixel-size))
(progn (setq truncate-lines t) (insert "a" (propertize " " 'display '(space :align-to 200)) "b\n" (propertize " " 'display '(space :width 100)) "c") (list (window-text-pixel-size) (window-text-pixel-size nil nil nil 500)))
(progn (insert "a" (propertize "X" 'display '((margin nil) "LONG")) "b") (list (window-text-pixel-size) (progn (put-text-property 2 3 'display '((margin nil) (space :width 5))) (window-text-pixel-size)) (progn (put-text-property 2 3 'display '((margin) "LONG")) (window-text-pixel-size)) (progn (put-text-property 2 3 'display '((margin left-margin) "LONG")) (window-text-pixel-size)) (progn (put-text-property 2 3 'display '((margin right-margin) (space :width 5))) (window-text-pixel-size)) (progn (put-text-property 2 3 'display '((margin foo) "LONG")) (window-text-pixel-size)) (progn (put-text-property 2 3 'display '[((margin nil) . "LONG")]) (window-text-pixel-size)) (progn (put-text-property 2 3 'display '(((margin nil) "LONG") ((margin left-margin) "Q"))) (window-text-pixel-size)) (progn (put-text-property 2 3 'display (propertize "ab" 'display '((margin nil) "LONG"))) (window-text-pixel-size))))
(progn (insert "a" (propertize "X" 'display (propertize "ab" 'display '(when (> 2 1) . "Q"))) "b") (window-text-pixel-size))
(progn (insert "abc") (let ((o (make-overlay 2 2)) (p (make-overlay 3 4))) (overlay-put o 'before-string (propertize "x" 'display '((margin nil) "WIDE"))) (overlay-put p 'display '((margin nil) (space :width 6)))) (window-text-pixel-size))
(progn (insert "ab") (let ((o (make-overlay 1 1))) (overlay-put o 'priority 1) (overlay-put o 'before-string "\t") (overlay-put o 'after-string "X") (list (window-text-pixel-size) (progn (overlay-put o 'priority -1) (window-text-pixel-size)) (progn (overlay-put o 'priority nil) (window-text-pixel-size)) (progn (move-overlay o 2 2) (overlay-put o 'priority 1) (window-text-pixel-size)))))
(progn (insert "abc") (let ((a (make-overlay 1 2)) (b (make-overlay 2 2))) (overlay-put a 'after-string "A") (overlay-put b 'after-string "\t")) (list (window-text-pixel-size) (progn (dolist (o (overlays-in 1 4)) (delete-overlay o)) (let ((a (make-overlay 2 2)) (b (make-overlay 1 2))) (overlay-put a 'after-string "A") (overlay-put b 'after-string "\t")) (window-text-pixel-size))))
(progn (insert "abc\n") (setq mode-line-format nil) (list (window-text-pixel-size nil nil nil nil nil t) (progn (setq mode-line-format "x") (window-text-pixel-size nil nil nil nil nil t)) (progn (set-window-parameter nil 'mode-line-format 'none) (prog1 (window-text-pixel-size nil nil nil nil nil t) (set-window-parameter nil 'mode-line-format nil)))))
(let ((unibyte-display-via-language-environment t)) (insert "a" (propertize "X" 'display "é中\t") "b") (overlay-put (make-overlay 2 2) 'before-string "ü中\t") (setq line-prefix "ñ中" wrap-prefix "中ö") (insert (make-string 100 ?y)) (list (window-text-pixel-size) (window-text-pixel-size nil 1 3) (window-text-pixel-size nil 3 4)))
"###;

/// window.el's callers, on side windows as keymap-popup makes them.
const CONSUMERS: &str = r###"
(let ((w (display-buffer-in-side-window (get-buffer-create "*side*") '((side . bottom))))) (with-current-buffer "*side*" (erase-buffer) (insert "a\nb\nc")) (fit-window-to-buffer w) (list (window-total-height w) (window-body-height w) (window-total-height (frame-root-window)) (window-text-pixel-size w nil t nil (frame-pixel-height) t)))
(let ((w (display-buffer-in-side-window (get-buffer-create "*side*") '((side . bottom))))) (with-current-buffer "*side*" (erase-buffer) (dotimes (i 40) (insert (format "line %d\n" i)))) (fit-window-to-buffer w) (list (window-total-height w) (progn (fit-window-to-buffer w 8 3) (window-total-height w)) (progn (with-current-buffer "*side*" (erase-buffer) (insert "x")) (fit-window-to-buffer w) (window-total-height w)) (progn (fit-window-to-buffer w nil 4) (window-total-height w))))
(let ((w (display-buffer-in-side-window (get-buffer-create "*side*") '((side . bottom))))) (with-current-buffer "*side*" (erase-buffer) (insert (make-string 200 ?w) "\nshort\n" (propertize "hidden\n" 'invisible t) "end")) (set-window-parameter w 'mode-line-format 'none) (fit-window-to-buffer w) (list (window-total-height w) (window-body-height w)))
(let ((fit-window-to-buffer-horizontally t) (w (display-buffer-in-side-window (get-buffer-create "*side*") '((side . left))))) (with-current-buffer "*side*" (erase-buffer) (insert "abc\nlonger line here\nx")) (fit-window-to-buffer w) (list (window-total-width w) (window-body-width w) (window-total-height w)))
(let ((w (split-window nil -10))) (set-window-buffer w (get-buffer-create "*side*")) (with-current-buffer "*side*" (erase-buffer) (insert "one\ntwo\n")) (list (shrink-window-if-larger-than-buffer w) (window-total-height w) (progn (with-current-buffer "*side*" (setq word-wrap t) (insert (mapconcat #'identity (make-list 40 "word") " "))) (fit-window-to-buffer w) (window-total-height w))))
"###;

fn oracle(expression: &str) -> String {
    let binary = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let source = format!("(progn {SETUP} (princ (prin1-to-string {expression})))");
    let output = std::process::Command::new(&binary).args(["-Q", "--batch", "--eval", &source])
        .env("LANG", "C.UTF-8").output().unwrap();
    assert!(output.status.success(), "{expression}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}


fn romacs(vm: &mut Vm, expression: &str) -> String {
    let source = format!("(progn {SETUP} (encode-coding-string (condition-case e (prin1-to-string {expression}) (error (format \"signal %S\" e))) 'utf-8))");
    match vm.eval_source(&source).and_then(|v| v.bytes().map(|b| String::from_utf8_lossy(b).into_owned())) {
        Ok(text) => text,
        Err(error) => format!("VM error: {error}"),
    }
}

fn compare(vm: &mut Vm, cases: &str) {
    let mut failures = vec![];
    for expression in cases.lines().filter(|line| !line.is_empty()) {
        let (expected, actual) = (oracle(expression), romacs(vm, expression));
        if expected != actual { failures.push(format!("{expression}\n  GNU:    {expected}\n  Romacs: {actual}")); }
    }
    assert!(failures.is_empty(), "{} mismatches:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn batch_text_pixel_sizes_match_pinned_gnu() {
    compare(&mut gnu_ert_vm::bootstrapped(), CASES);
}

#[test]
fn window_el_fits_side_windows_as_pinned_gnu() {
    compare(&mut gnu_ert_vm::bootstrapped(), CONSUMERS);
}

/// keymap-popup shows its popup in a bottom side window and fits it.
/// The same callers on a window-system frame with window dividers and an
/// internal border, which a batch frame never has (frame.c:5862), against
/// pinned GNU X11 on the same frame (window_dividers.el and .gnu).
#[test]
fn window_el_fits_windows_with_dividers_as_pinned_gnu() {
    let failures = gui_probe::probe(include_str!("window_dividers.el"), include_str!("window_dividers.gnu"),
                                    "window_el_fits_windows_with_dividers_as_pinned_gnu", |_, _| {});
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn keymap_popup_window_matches_pinned_gnu() {
    // keymap-popup lays its menus out with romacs-grid.el, which GNU -Q
    // does not have on its load path: both engines load it first.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let library = root.join("lisp/packages/keymap-popup/keymap-popup.el");
    let grid = root.join("lisp/ui/romacs-grid.el").canonicalize().unwrap().display().to_string();
    let journey = format!(r#"(progn (load {grid:?} nil t) (load {:?} nil t) (eval '(keymap-popup-define wtps-test-map "Test popup." :group "Files" "f" ("Find file" ignore) "s" ("Save" ignore) :group "Other" "x" ("Extra" ignore) "l" ("A longer description of a command" ignore)) t) (keymap-popup wtps-test-map) (prog1 (let ((w (cadr (window-list)))) (list (length (window-list)) (window-total-height w) (window-body-height w) (window-text-pixel-size w nil t nil (frame-pixel-height) t) (with-current-buffer (window-buffer w) (buffer-substring-no-properties (point-min) (point-max))))) (keymap-popup-dismiss)))"#, library.canonicalize().unwrap().display().to_string());
    compare(&mut gnu_ert_vm::bootstrapped(), &journey);
}

/// A host's published layout cannot answer for the terminal frame model,
/// so without an attached host layout a displayed window refuses (the
/// hosted answers are romacs-vm-gui's measure.rs); before any layout the
/// frame is like GNU's initial one.
#[test]
fn displayed_window_refuses_after_a_host_layout() {
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, column) = romacs_layout::frame_metrics(&face).unwrap();
    vm.set_frame_geometry(column * 80, line * 24, line, column).unwrap();
    vm.eval_source(r#"(progn (set-buffer (get-buffer-create "shown")) (insert "abc") (set-window-buffer nil (current-buffer)))"#).unwrap();
    let before = vm.eval_source("(list (window-text-pixel-size) (posn-at-point 1))").unwrap().display().unwrap();
    assert_eq!(before, format!("(({} . {}) nil)", 3 * column, line));
    let snapshot = vm.frame_snapshot(column * 80, line * 24).unwrap();
    let (_, ends) = romacs_layout::layout_frame(&snapshot, 1).unwrap();
    vm.display_apply_layout(&ends).unwrap();
    for (call, name) in [("(window-text-pixel-size)", "window-text-pixel-size"), ("(buffer-text-pixel-size)", "buffer-text-pixel-size"), ("(posn-at-point 1)", "posn-at-point")] {
        let refused = vm.eval_source(&format!("(condition-case e {call} (error (car (cdr e))))")).unwrap().display().unwrap();
        assert_eq!(refused, format!("\"VM2 {name} in a displayed window is unsupported\""));
    }
    assert_eq!(vm.eval_source("(condition-case e (window-text-pixel-size 'w) (error e))").unwrap().display().unwrap(), "(wrong-type-argument window-live-p w)");
}


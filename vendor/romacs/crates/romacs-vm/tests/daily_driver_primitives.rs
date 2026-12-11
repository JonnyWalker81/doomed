//! GNU DEFUNs daily commands found void, against pinned GNU in batch, each
//! through the Lisp that calls it: `other-window-for-scrolling` under
//! `scroll-other-window` and its siblings, `window-bump-use-time` under
//! `display-buffer-use-least-recent-window`, `buffer-line-statistics` under
//! so-long, `internal-lisp-face-empty-p` under `face-nontrivial-p`,
//! `bitmap-spec-p` under `face-attributes-as-vector`, `tty-type`, and
//! `x-display-pixel-width` and `-height` under `temp-buffer-max-height` and
//! `frame-geom-value-cons`.
//!
//! Known difference: GNU's `buffer-line-statistics` answers differently
//! when its gap splits a line (`prims/line_statistics.rs`); these cases put
//! the gap at the end or at a line's start. Pinned GNU crashes on a killed
//! buffer that held text (it reads the freed text); Romacs answers as for
//! an empty one, which the last test checks.
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;
#[path = "support/gnu_batch.rs"]
mod gnu_batch;
use gnu_lisp::gnu_lisp;

const CASES: &[&str] = &[
    // other-window-for-scrolling: the next window, and the commands on it.
    // GNU batch, with no redisplay, scrolls reliably only once.
    r#"(save-window-excursion
         (delete-other-windows)
         (let* ((w1 (selected-window)) (w2 (split-window)) (b (get-buffer-create "ddp-scroll")))
           (with-current-buffer b (erase-buffer) (dotimes (i 200) (insert (format "line %d\n" i))) (goto-char 1))
           (set-window-buffer w2 b) (set-window-start w2 1) (set-window-point w2 1)
           (prog1 (list (eq (other-window-for-scrolling) w2)
                        (mapcar (lambda (f) (condition-case e (progn (funcall f) (list (window-start w2) (window-point w2))) (error e)))
                                (list (lambda () (scroll-other-window 3))
                                      (lambda () (end-of-buffer-other-window nil) (window-point w2))
                                      (lambda () (beginning-of-buffer-other-window nil))
                                      (lambda () (end-of-buffer-other-window 5) (window-point w2))))
                        (eq (selected-window) w1))
             (kill-buffer b))))"#,
    // A buffer named by `other-window-scroll-buffer': its window, else one
    // `display-buffer' pops up; the default function; no other window.
    r#"(save-window-excursion
         (delete-other-windows)
         (let* ((w1 (selected-window)) (w2 (split-window)) (w3 (split-window w2))
                (b (get-buffer-create "ddp-owsb")) (c (get-buffer-create "ddp-owsb-new")))
           (set-window-buffer w3 b)
           (prog1 (list (let ((other-window-scroll-buffer b)) (eq (other-window-for-scrolling) w3))
                        (let ((other-window-scroll-buffer c)) (let ((w (other-window-for-scrolling))) (list (window-live-p w) (eq (window-buffer w) c) (eq w w1))))
                        (let ((other-window-scroll-default (lambda () w3))) (eq (other-window-for-scrolling) w3))
                        (let ((other-window-scroll-default (lambda () w1))) (condition-case e (other-window-for-scrolling) (error e)))
                        (let ((other-window-scroll-default (lambda () 3))) (condition-case e (other-window-for-scrolling) (error e)))
                        (let ((minibuffer-scroll-window w3)) (eq (other-window-for-scrolling) w2))
                        (progn (delete-other-windows) (condition-case e (other-window-for-scrolling) (error e)))
                        (condition-case e (scroll-other-window) (error e)))
             (kill-buffer b) (kill-buffer c))))"#,
    "(list other-window-scroll-default (special-variable-p 'other-window-scroll-default))",
    // window-bump-use-time: second most recent, only while the selected
    // window is the most recent.
    r"(save-window-excursion
         (delete-other-windows)
         (let* ((w1 (selected-window)) (w2 (split-window)) (w3 (split-window w2)))
           (select-window w3) (select-window w1)
           (list (window-bump-use-time w1) (window-bump-use-time)
                 (= (window-bump-use-time w2) (window-use-time w2))
                 (= (window-use-time w2) (1- (window-use-time w1)))
                 (> (window-use-time w2) (window-use-time w3))
                 (progn (select-window w2 t) (window-bump-use-time w3))
                 (condition-case e (window-bump-use-time 3) (error e)))))",
    // display-buffer-use-least-recent-window takes the least recently used
    // window and bumps it, so the next call takes another.
    r#"(save-window-excursion
         (delete-other-windows)
         (let* ((w1 (selected-window)) (w2 (split-window)) (w3 (split-window w2))
                (a (get-buffer-create "ddp-lru-a")) (b (get-buffer-create "ddp-lru-b")))
           (select-window w2) (select-window w3) (select-window w1)
           (prog1 (let* ((x (display-buffer a '(display-buffer-use-least-recent-window)))
                         (y (display-buffer b '(display-buffer-use-least-recent-window))))
                    (list (eq x w2) (eq y w3) (eq (window-buffer w2) a) (eq (window-buffer w3) b)
                          (= (window-use-time w3) (1- (window-use-time w1)))
                          (> (window-use-time w3) (window-use-time w2))))
             (kill-buffer a) (kill-buffer b))))"#,
    // buffer-line-statistics: bytes, the whole text whatever the narrowing.
    r#"(with-temp-buffer
         (list (buffer-line-statistics)
               (progn (insert "ab\ncdef\n\nxyzé") (buffer-line-statistics))
               (progn (narrow-to-region 1 3) (buffer-line-statistics))
               (progn (widen) (goto-char 3) (insert "\n") (buffer-line-statistics (current-buffer)))
               (buffer-line-statistics (buffer-name))
               (progn (goto-char (point-max)) (insert "\n") (buffer-line-statistics))
               (progn (insert (string-to-multibyte "\351")) (buffer-line-statistics))))"#,
    r"(with-temp-buffer (set-buffer-multibyte nil) (insert 200 10 65 66) (buffer-line-statistics))",
    r#"(list (condition-case e (buffer-line-statistics "ddp-no-such-buffer") (error e))
             (condition-case e (buffer-line-statistics 3) (error e))
             (let ((b (generate-new-buffer "ddp-killed"))) (kill-buffer b) (buffer-line-statistics b)))"#,
    // so-long's default predicate.
    r#"(progn (require 'so-long)
         (with-temp-buffer
           (insert (make-string 300 ?x) "\nshort\n")
           (list (so-long-statistics-excessive-p)
                 (let ((so-long-threshold 1000)) (so-long-statistics-excessive-p))
                 (funcall so-long-predicate))))"#,
    // internal-lisp-face-empty-p and face-nontrivial-p.
    r#"(progn
         (make-face 'ddp-face)
         (list (internal-lisp-face-empty-p 'default) (internal-lisp-face-empty-p 'ddp-face)
               (internal-lisp-face-empty-p 'ddp-face t) (internal-lisp-face-empty-p "ddp-face")
               (internal-lisp-face-empty-p 'ddp-face (selected-frame)) (face-nontrivial-p 'ddp-face)
               (progn (set-face-attribute 'ddp-face nil :inherit 'bold)
                      (list (internal-lisp-face-empty-p 'ddp-face) (internal-lisp-face-empty-p 'ddp-face t)
                            (face-nontrivial-p 'ddp-face) (face-nontrivial-p 'ddp-face t)))
               (condition-case e (internal-lisp-face-empty-p 'ddp-no-such-face) (error e))
               (progn (put 'ddp-face-alias 'face-alias 'ddp-face) (internal-lisp-face-empty-p 'ddp-face-alias))
               (progn (put 'ddp-bad-alias 'face-alias 'ddp-no-face) (condition-case e (internal-lisp-face-empty-p 'ddp-bad-alias) (error e)))
               (condition-case e (internal-lisp-face-empty-p 'default 3) (error e))
               (condition-case e (internal-lisp-face-empty-p 3) (error e))))"#,
    // bitmap-spec-p, and the :stipple a face vector keeps.
    r#"(mapcar #'bitmap-spec-p
         (list "gray3" '(8 2 "ab") '(8 3 "ab") '(0 1 "a") '(9 1 "ab") '(9 1 "a") 3 nil
               '(8 1 "a" 4) '(8 1 . "a") '(8 . 1) '(16 1 "é") '(16 1 "e") '(8 1 a) '(8.0 1 "a")
               (list 8 1 (string-to-multibyte "\351")) (list 16 1 (string-to-multibyte "\351"))))"#,
    r#"(list (aref (face-attributes-as-vector '(:stipple (8 1 "a"))) 11)
             (aref (face-attributes-as-vector '(:stipple "gray3")) 11)
             (aref (face-attributes-as-vector '(:stipple (8 2 "a"))) 11))"#,
    // tty-type: no terminal is a text terminal; arguments as GNU decodes them.
    r"(list (tty-type) (tty-type (frame-terminal)) (tty-type (selected-frame))
             (condition-case e (tty-type 3) (error e)) (condition-case e (tty-type 'x) (error e)))",
    // x-display-pixel-width and -height signal without a window system.
    r"(list (mapcar (lambda (a) (condition-case e (x-display-pixel-width a) (error e))) (list nil (selected-frame) (frame-terminal) 3))
             (mapcar (lambda (a) (condition-case e (x-display-pixel-height a) (error e))) (list nil (selected-frame) (frame-terminal) 'x))
             (condition-case e (frame-geom-value-cons 'left -300) (error e))
             (frame-geom-value-cons 'top 300))",
    // temp-buffer-max-height and -width without a graphic display.
    "(list (funcall temp-buffer-max-height (current-buffer)) (funcall temp-buffer-max-width (current-buffer)))",
];

fn romacs(cases: &[String]) -> Vec<String> {
    let cases = cases.to_vec();
    std::thread::Builder::new().stack_size(256 << 20).spawn(move || {
        let mut vm = gnu_lisp(&[]);
        cases.iter().map(|c| vm.eval_source(&format!("(prin1-to-string {c})")).and_then(romacs_vm::Local::display)
            .map_or_else(|e| format!("error: {e}"), |s| serde_json::from_str::<String>(&s).unwrap_or(s))).collect()
    }).unwrap().join().unwrap()
}

#[test]
fn daily_driver_primitives_match_pinned_gnu() {
    let cases: Vec<String> = CASES.iter().map(ToString::to_string).collect();
    let expected = gnu_batch::outputs(&cases.iter().map(|c| format!("(prin1 {c})")).collect::<Vec<_>>());
    let actual = romacs(&cases);
    let failures: Vec<String> = CASES.iter().zip(&expected).zip(&actual).filter(|((_, e), a)| e != a)
        .map(|((case, e), a)| format!("{case}\n  GNU    {e}\n  Romacs {a}")).collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// On a graphic display the x-display- sizes are the display record's, and
/// `temp-buffer-max-height' and `-width' halve them in lines and columns.
/// GNU batch has no graphic display to compare with.
#[test]
fn graphic_display_sizes_come_from_the_display_record() {
    let case = r"(let ((romacs-display (append '(:graphic t :pixel-width 1600 :pixel-height 900) romacs-display)))
                    (save-window-excursion
                      (delete-other-windows)
                      (list (x-display-pixel-width) (x-display-pixel-height (selected-frame)) (x-display-pixel-width (frame-terminal))
                            (= (funcall temp-buffer-max-height (current-buffer)) (/ 900 (frame-char-height) 2))
                            (= (funcall temp-buffer-max-width (current-buffer)) (/ 1600 (frame-char-width) 2))
                            (equal (frame-geom-value-cons 'left -300) (list '+ (- 1600 300 (frame-pixel-width))))
                            (condition-case e (x-display-pixel-width 3) (error e)))))";
    assert_eq!(romacs(&[case.to_string()]), ["(1600 900 1600 t t t (wrong-type-argument frame-live-p 3))"]);
}

/// What GNU batch cannot show: C-M-v and C-M-S-v scroll the other window
/// there and back, and a killed buffer that held text has no lines.
#[test]
fn other_window_scrolls_back_and_a_killed_buffer_has_no_lines() {
    let scroll = r#"(save-window-excursion
         (delete-other-windows)
         (let* ((w1 (selected-window)) (w2 (split-window)) (b (get-buffer-create "ddp-scroll-back")))
           (with-current-buffer b (dotimes (i 200) (insert (format "line %d\n" i))) (goto-char 1))
           (set-window-buffer w2 b) (set-window-start w2 1) (set-window-point w2 1)
           (prog1 (list (progn (scroll-other-window 3) (window-start w2))
                        (progn (scroll-other-window 5) (window-start w2))
                        (progn (scroll-other-window-down 8) (window-start w2))
                        (eq (selected-window) w1))
             (kill-buffer b))))"#;
    let killed = r#"(let ((b (generate-new-buffer "ddp-killed-text"))) (with-current-buffer b (insert "abc\n")) (kill-buffer b) (buffer-line-statistics b))"#;
    assert_eq!(romacs(&[scroll.to_string(), killed.to_string()]), ["(22 57 1 t)", "(0 0 0.0)"]);
}

/// What GNU batch answers wrongly or cannot make: an edit mid-line leaves
/// `buffer-line-statistics` the true counts (`VM2-LINE-STATS1`), a deleted
/// child frame has no terminal while its parent's lives, and the
/// x-display- queries take the display's own name, or any Wayland one
/// (`wayland-` and digits) on a Wayland display, refuse another's and
/// refuse a deleted frame.
#[test]
fn edits_deleted_frames_and_display_names() {
    let cases = [
        r#"(with-temp-buffer (insert "abcdefgh\nij\nklmnopqrstu\nvw") (goto-char 6) (insert "X") (buffer-line-statistics))"#,
        r"(let ((c (romacs--create-frame `((parent-frame . ,(selected-frame)) (width . 10) (height . 2)))))
            (delete-frame c)
            (list (and (terminal-live-p (frame-terminal)) t) (terminal-live-p c)
                  (let ((e (condition-case e (tty-type c) (error e)))) (list (car e) (cadr e) (eq (nth 2 e) c)))
                  (let ((e (condition-case e (controlling-tty-p c) (error e)))) (list (car e) (cadr e) (eq (nth 2 e) c)))
                  (let ((e (condition-case e (x-display-pixel-width c) (error e)))) (list (car e) (cadr e) (eq (nth 2 e) c)))))",
        r#"(let ((romacs-display (append '(:graphic t :pixel-width 1600 :pixel-height 900) romacs-display)))
             (list (x-display-pixel-width (terminal-name)) (x-display-pixel-height (terminal-name))
                   (condition-case e (x-display-pixel-width "definitely-not-a-display.invalid:12345") (error e))))"#,
        r#"(list (condition-case e (x-display-pixel-width (terminal-name)) (error e))
                 (condition-case e (x-display-pixel-height "definitely-not-a-display.invalid:12345") (error e)))"#,
        r#"(let ((romacs-display (append '(:graphic t :pixel-width 1600) romacs-display))
                 (terminal-name (symbol-function 'terminal-name)))
             (unwind-protect
                 (mapcar (lambda (names)
                           (fset 'terminal-name (lambda (&optional _) (car names)))
                           (condition-case e (x-display-pixel-width (cdr names)) (error e)))
                         '(("wayland-1" . "wayland-42") ("wayland-1" . "wayland-bogus")
                           ("wayland-1" . "wayland-") ("wayland-bogus" . "wayland-42")))
               (fset 'terminal-name terminal-name)))"#,
    ];
    assert_eq!(romacs(&cases.map(ToString::to_string)), [
        "(4 11 6.0)",
        "(t nil (wrong-type-argument terminal-live-p t) (wrong-type-argument terminal-live-p t) (wrong-type-argument frame-live-p t))",
        r#"(1600 900 (error "Cannot connect to display server definitely-not-a-display.invalid:12345"))"#,
        r#"((error "Cannot connect to display server initial_terminal") (error "Cannot connect to display server definitely-not-a-display.invalid:12345"))"#,
        r#"(1600 (error "Cannot connect to display server wayland-bogus") (error "Cannot connect to display server wayland-") (error "Cannot connect to display server wayland-42"))"#,
    ]);
}

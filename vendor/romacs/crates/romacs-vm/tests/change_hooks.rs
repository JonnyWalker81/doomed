//! Text-property primitives' change hooks and undo entries against pinned
//! GNU (insdel.c, textprop.c, undo.c): hook order, arguments and bindings,
//! character modification hooks, no-op edits, inhibited and failing hooks,
//! other buffers, strings, read-only text, the undo switches and boundaries.
use romacs_vm::Vm;

/// One expression per line.
const CASES: &str = r###"
(with-temp-buffer (insert "abcdef") (setq buffer-undo-list nil) (set-buffer-modified-p nil) (let ((log nil)) (set (make-local-variable 'first-change-hook) (list (lambda () (setq log (cons (list 'first inhibit-modification-hooks) log))))) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e inhibit-modification-hooks) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l inhibit-modification-hooks) log))))) (put-text-property 2 3 'modification-hooks (list (lambda (b e) (setq log (cons (list 'modhook b e inhibit-modification-hooks) log))))) (setq log (cons '-- log)) (list (put-text-property 1 4 'face 'bold) (put-text-property 1 4 'face 'bold) (add-text-properties 5 6 '(x 1 y 2)) (add-text-properties 5 6 '(x 1)) (remove-text-properties 5 6 '(x nil)) (remove-text-properties 5 6 '(zz nil)) (remove-list-of-text-properties 5 6 '(y)) (set-text-properties 5 6 nil) (set-text-properties 6 7 '(k v)) (nreverse log) buffer-undo-list (buffer-modified-p))))
(with-temp-buffer (insert "abc") (setq buffer-undo-list nil) (let ((log nil) (tick (buffer-modified-tick)) (chars (buffer-chars-modified-tick))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list b e l) log))))) (setq deactivate-mark nil) (list (let ((inhibit-modification-hooks t)) (put-text-property 1 2 'face 'bold)) log buffer-undo-list deactivate-mark (- (buffer-modified-tick) tick) (- (buffer-chars-modified-tick) chars) (set-text-properties 1 4 nil) (nreverse log) (set-text-properties 1 4 nil) (nreverse log))))
(with-temp-buffer (insert "abc") (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (error "boom")))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons 'after log))))) (list (condition-case err (put-text-property 1 2 'face 'bold) (error err)) before-change-functions (get-text-property 1 'face) log (buffer-modified-p) (put-text-property 1 2 'face 'bold) (nreverse log) (get-text-property 1 'face))))
(let ((other (get-buffer-create "other")) (log nil)) (with-current-buffer other (insert "xyz") (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list (buffer-name) b e l) log)))))) (with-temp-buffer (list (put-text-property 1 3 'face 'bold other) (add-text-properties 2 4 '(q 1) other) (buffer-name) (nreverse log) (with-current-buffer other (list (get-text-property 1 'face) (get-text-property 3 'q))))))
(with-temp-buffer (insert "abc") (let ((log nil) (s (copy-sequence "hello"))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons 'after log))))) (list (put-text-property 0 2 'face 'bold s) (add-text-properties 1 3 '(x 1) s) s log)))
(with-temp-buffer (insert "abcd") (put-text-property 2 3 'read-only t) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons 'before log))))) (list (condition-case err (put-text-property 1 4 'face 'bold) (error err)) log (let ((inhibit-read-only t)) (put-text-property 1 4 'face 'bold)) (nreverse log))))
(list (with-current-buffer (get-buffer-create "plain") buffer-undo-list) (with-current-buffer (get-buffer-create " hidden") buffer-undo-list) (local-variable-p 'buffer-undo-list (get-buffer-create "plain")) (default-value 'buffer-undo-list) (with-temp-buffer (insert "ab") (list buffer-undo-list (buffer-enable-undo) buffer-undo-list (progn (put-text-property 1 2 'p 1) buffer-undo-list) (undo-boundary) (progn (undo-boundary) buffer-undo-list) (progn (setq buffer-undo-list t) (put-text-property 1 2 'p 2) buffer-undo-list) (buffer-enable-undo (current-buffer)) buffer-undo-list (condition-case err (buffer-enable-undo "no-such-buffer-x") (error err)))))
(with-temp-buffer (insert "abc") (setq buffer-undo-list nil) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (let ((inhibit-modification-hooks t)) (put-text-property b e 'face 'bold))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list b e l) log))))) (list (put-text-property 1 3 'face 'bold) (add-text-properties 1 3 '(face bold)) (nreverse log) buffer-undo-list)))
(with-temp-buffer (insert "abcdef") (setq buffer-undo-list nil) (put-text-property 1 3 'a 1) (put-text-property 3 5 'a 2) (setq buffer-undo-list nil) (list (put-text-property 2 6 'a 3) buffer-undo-list (progn (setq buffer-undo-list nil) (put-text-property 1 3 'b 1) (put-text-property 3 5 'b 2) (setq buffer-undo-list nil) (remove-text-properties 1 7 '(b nil)) buffer-undo-list)))
(with-temp-buffer (insert "abcdef") (setq buffer-undo-list nil) (let ((log nil)) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list b e l) log))))) (put-text-property 1 2 'face 'bold) (put-text-property 3 4 'face '(italic)) (put-text-property 4 5 'face '(:weight bold)) (setq buffer-undo-list nil) (list (add-face-text-property 1 6 'underline) (add-face-text-property 1 6 'shadow t) (add-face-text-property 6 7 'shadow t) (add-face-text-property 6 7 'shadow) (let ((x (get-text-property 3 'face))) (add-face-text-property 3 4 'z t) (list x (get-text-property 3 'face))) (let (faces (p 1)) (while (< p 7) (setq faces (cons (get-text-property p 'face) faces)) (setq p (1+ p))) (nreverse faces)) (nreverse log) buffer-undo-list (let ((s (copy-sequence "xy"))) (add-face-text-property 0 2 'bold nil s) (add-face-text-property 0 1 'italic t s) s))))
(with-temp-buffer (insert "abc") (put-text-property 1 4 'p 1) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (let ((inhibit-modification-hooks t)) (put-text-property 1 4 'p 2))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list b e l) log))))) (list (add-text-properties 1 4 '(p 2)) (nreverse log) (get-text-property 2 'p) (progn (setq log nil) (put-text-property 1 4 'q 1) (setq log nil) (setq before-change-functions (list (lambda (b e) (let ((inhibit-modification-hooks t)) (remove-text-properties 1 4 '(q nil)))))) (list (remove-list-of-text-properties 1 4 '(q)) (nreverse log))) (progn (setq log nil) (put-text-property 1 4 'r 1) (setq log nil) (setq before-change-functions (list (lambda (b e) (let ((inhibit-modification-hooks t)) (put-text-property 1 2 'r 9))))) (list (put-text-property 1 4 'r 9) (nreverse log) (get-text-property 3 'r))))))
(list (with-temp-buffer (insert "abc") (put-text-property 1 4 'p nil) (setq buffer-undo-list nil) (list (set-text-properties 1 4 nil) buffer-undo-list)) (with-temp-buffer (set-buffer-multibyte nil) (insert "abc") (put-text-property 1 2 'p 1) (remove-text-properties 1 2 '(p nil)) (let ((tick (buffer-modified-tick))) (list (set-text-properties 1 4 nil) (- (buffer-modified-tick) tick) (set-text-properties 1 3 '(z 1)) (get-text-property 2 'z)))) (with-temp-buffer (insert "abc") (let ((o (make-overlay 1 3))) (overlay-put o 'insert-in-front-hooks (list (lambda (&rest _) nil))) (set (make-local-variable 'after-change-functions) (list (lambda (&rest _) nil))) (list (add-text-properties 1 3 '(p 1)) (get-text-property 2 'p)))))
(with-temp-buffer (insert "abcdef") (let ((m1 (copy-marker 2)) (m2 (copy-marker 4)) (log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (let ((inhibit-modification-hooks t)) (save-excursion (goto-char 1) (insert "Z")))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list b e l) log))))) (list (put-text-property m1 m2 'face 'bold) (marker-position m1) (marker-position m2) (let ((p 1) (acc nil)) (while (<= p 7) (setq acc (cons (get-text-property p 'face) acc)) (setq p (1+ p))) (nreverse acc)) (nreverse log))))
(with-temp-buffer (insert "abcdef") (put-text-property 1 4 'p 1) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (let ((inhibit-modification-hooks t)) (put-text-property 1 4 'p 2) (save-excursion (goto-char (point-max)) (insert "Z") (delete-char -1)))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list b e l) log))))) (list (add-text-properties 1 4 '(p 2)) (nreverse log) (progn (setq log nil) (setq before-change-functions (list (lambda (b e) (let ((inhibit-modification-hooks t)) (put-text-property 1 4 'p 3) (save-excursion (goto-char 1) (insert "Y")))))) (list (add-text-properties 2 5 '(p 3)) (nreverse log) (buffer-substring-no-properties 1 8) (get-text-property 2 'p) (get-text-property 3 'p) (get-text-property 4 'p) (get-text-property 5 'p))))))
(with-temp-buffer (insert "aaXYZzz") (put-text-property 1 8 'p 1) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (let ((inhibit-modification-hooks t)) (save-excursion (goto-char 1) (delete-char 1) (insert "é")) (put-text-property 3 6 'p 2) (put-text-property 3 5 'q 1))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list b e l) log))))) (list (add-text-properties 3 6 '(p 2)) (nreverse log) (get-text-property 5 'p) (get-text-property 4 'q))))
"###;

#[test]
fn property_change_hooks_match_pinned_gnu() {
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

/// The calls a form enters when run COUNT times, less the loop's own.
fn calls(vm: &mut Vm, form: &str, count: usize) -> usize {
    let mut run = |body: &str| {
        let before = vm.calls_entered();
        vm.eval_source(&format!("(let ((n {count})) (while (> n 0) {body} (setq n (1- n))))")).unwrap();
        vm.calls_entered() - before
    };
    let empty = run("nil");
    run(form) - empty
}

/// Every keystroke that inserts runs the before- and after-change hooks.
/// With one function on each hook an insertion enters 4 calls: the
/// primitive, the two hooks, and the native activation that binds
/// `inhibit-modification-hooks' around the before hook (prims/change.rs);
/// the after hook runs in the primitive's own. Its Lisp wrapper entered 25.
#[test]
fn an_insertion_with_change_hooks_enters_few_calls() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source("(progn (set-buffer (get-buffer-create \"change-calls\")) (setq buffer-undo-list t)
      (defun change-calls-before (_b _e) nil) (defun change-calls-after (_b _e _l) nil)
      (set (make-local-variable 'before-change-functions) (list 'change-calls-before))
      (set (make-local-variable 'after-change-functions) (list 'change-calls-after))
      (insert \"warm\"))").unwrap();
    assert_eq!(calls(&mut vm, "(insert \"a\")", 100), 400);
}

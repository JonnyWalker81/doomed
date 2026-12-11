//! GNU DEFUNs Romacs lacked, against pinned GNU: memory and load, groups,
//! bytes and characters, hashing, terminals, defconst-1, signal names,
//! coding-system reading and zlib decompression (alloc.c, editfns.c,
//! character.c, fns.c, term.c, terminal.c, dispnew.c, eval.c, process.c,
//! coding.c, decompress.c). Machine-dependent values are compared by shape.
//! Known difference: a failed zlib-decompress-region leaves no undo entry
//! where GNU's unwind records a zero-length insertion and deletion at END.
use romacs_vm::Vm;

/// One expression per line.
const CASES: &str = r###"
(let ((m (memory-info))) (list (length m) (mapcar #'natnump m) (>= (nth 0 m) (nth 1 m))))
(let ((file-name-handler-alist (list (cons "\\`/fake:" (lambda (op &rest args) (list op args 'handled))))) (default-directory "/fake:host:/")) (memory-info))
(list (length (load-average)) (mapcar #'integerp (load-average)) (mapcar #'floatp (load-average t)))
(list (group-name 0) (group-name 0.0) (group-name '(0 . 0)) (group-name 4294967294))
(list (condition-case e (group-name 'x) (error e)) (condition-case e (group-name "0") (error e)) (condition-case e (group-name -1) (error e)) (condition-case e (group-name 0.5) (error e)))
(list (get-byte 0 "abc") (get-byte nil "zq") (get-byte 1 (unibyte-string 97 200)) (get-byte 0 (string-to-multibyte (unibyte-string 200))) (get-byte nil ""))
(list (condition-case e (get-byte 0 "λ") (error e)) (condition-case e (get-byte 3 "abc") (error e)) (condition-case e (get-byte -1 "abc") (error e)) (condition-case e (get-byte 1.0 "abc") (error e)) (condition-case e (get-byte 0 'abc) (error e)))
(with-temp-buffer (insert "aλ" (string-to-multibyte (unibyte-string 200))) (goto-char 1) (list (get-byte) (get-byte 1) (condition-case e (get-byte 2) (error e)) (get-byte 3) (condition-case e (get-byte 4) (error e)) (condition-case e (get-byte 0) (error e)) (get-byte (copy-marker 1)) (progn (goto-char (point-max)) (get-byte)) (condition-case e (get-byte 'x) (error e))))
(with-temp-buffer (set-buffer-multibyte nil) (insert 200 65) (narrow-to-region 2 3) (list (get-byte 2) (condition-case e (get-byte 1) (error e))))
(list (byteorder) (= (sxhash-eql 1.5) (sxhash-eql (/ 3.0 2))) (= (sxhash-eql (expt 2 70)) (sxhash-eql (expt 2 70))) (natnump (sxhash-eql 'a)) (natnump (sxhash-eql "x")))
(let ((a (propertize "ab" 'face 'bold 'x 1))) (list (= (sxhash-equal-including-properties a) (sxhash-equal-including-properties (copy-sequence a))) (natnump (sxhash-equal-including-properties a)) (= (sxhash-equal-including-properties '(1 "a" [b])) (sxhash-equal-including-properties (list 1 "a" (vector 'b))))))
(with-temp-buffer (insert-byte 200 2) (insert-byte 65 1 t) (list (append (buffer-string) nil) (insert-byte 66 0) (point)))
(with-temp-buffer (set-buffer-multibyte nil) (insert-byte 200 1) (append (buffer-string) nil))
(list (condition-case e (insert-byte 256 1) (error e)) (condition-case e (insert-byte -1 1) (error e)) (condition-case e (insert-byte 'a 1) (error e)) (condition-case e (with-temp-buffer (insert-byte 65 'x)) (error e)))
(list (stringp (invocation-name)) (equal (invocation-name) invocation-name) (eq (invocation-name) invocation-name) (equal (invocation-directory) invocation-directory) (eq (invocation-directory) invocation-directory) (let ((invocation-name nil)) (invocation-name)))
(list (terminal-name) (terminal-name (frame-terminal)) (terminal-name (selected-frame)) (condition-case e (terminal-name 3) (error e)))
(list (controlling-tty-p) (controlling-tty-p (frame-terminal)) (condition-case e (controlling-tty-p 3) (error e)))
(list (condition-case e (suspend-tty) (error e)) (condition-case e (resume-tty) (error e)) (condition-case e (suspend-tty 3) (error e)) (condition-case e (resume-tty 'x) (error e)))
(list (send-string-to-terminal "") (send-string-to-terminal "" (frame-terminal)) (condition-case e (send-string-to-terminal 1) (error e)) (condition-case e (send-string-to-terminal "" 3) (error e)))
(list (split-char ?a) (split-char ?λ) (split-char #x3fff80) (split-char #x3fffff) (split-char ?雪) (split-char #x10ffff) (condition-case e (split-char -1) (error e)) (condition-case e (split-char 'a) (error e)))
(list (char-resolve-modifiers (+ ?a (ash 1 26))) (char-resolve-modifiers ?\S-a) (char-resolve-modifiers ?\C-%) (char-resolve-modifiers ?\M-a) (char-resolve-modifiers ?\C-?) (char-resolve-modifiers ?λ) (condition-case e (char-resolve-modifiers 'x) (error e)))
(progn (defconst-1 'romacs-test-defconst 42 "Doc.") (list romacs-test-defconst (get 'romacs-test-defconst 'risky-local-variable) (get 'romacs-test-defconst 'variable-documentation) (special-variable-p 'romacs-test-defconst) (defconst-1 'romacs-test-defconst 43) romacs-test-defconst (condition-case e (defconst-1 1 2) (error e)) (condition-case e (defconst-1 nil 2) (error e)) (condition-case e (defconst-1 :kw 2) (error e))))
(progn (defvar romacs-test-defconst-let 1) (list (let ((romacs-test-defconst-let 2)) (defconst-1 'romacs-test-defconst-let 3) romacs-test-defconst-let) romacs-test-defconst-let))
(signal-names)
(list (clear-face-cache) (clear-face-cache t) (external-debugging-output ?a) (external-debugging-output ?λ) (condition-case e (external-debugging-output 'x) (error e)))
(progn (defvar completing-read-function) (let (seen ignore) (let ((completing-read-function (lambda (&rest args) (setq seen args ignore completion-ignore-case) "Utf-8"))) (list (read-coding-system "Coding: " 'latin-1) (car seen) (nthcdr 2 seen) ignore))))
(progn (defvar completing-read-function) (let (seen) (let ((completing-read-function (lambda (&rest args) (setq seen args) ""))) (list (read-coding-system "Coding: ") (nthcdr 2 seen) (read-coding-system "C: " "utf-8") (nthcdr 2 seen)))))
(zlib-available-p)
(let ((gz (unibyte-string 31 139 8 0 0 0 0 0 2 255 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 136 217 91 224 24 0 0 0))) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char (point-max)) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) nil) (buffer-string) (point) (nreverse log)))))
(let ((gz (unibyte-string 120 156 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 113 76 8 207))) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char 4) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) nil) (buffer-string) (point) (nreverse log)))))
(let ((gz (concat (unibyte-string 31 139 8 0 0 0 0 0 2 255 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 136 217 91 224 24 0 0 0) (unibyte-string 31 139 8 0 0 0 0 0 2 255 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 136 217 91 224 24 0 0 0)))) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char 1) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) nil) (buffer-string) (point) (nreverse log)))))
(let ((gz (substring (unibyte-string 31 139 8 0 0 0 0 0 2 255 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 136 217 91 224 24 0 0 0) 0 20))) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char (point-max)) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) t) (buffer-string) (point) (nreverse log)))))
(let ((gz (substring (unibyte-string 31 139 8 0 0 0 0 0 2 255 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 136 217 91 224 24 0 0 0) 0 20))) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char (point-max)) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) nil) (buffer-string) (point) (nreverse log)))))
(let ((gz (substring (unibyte-string 31 139 8 0 0 0 0 0 2 255 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 136 217 91 224 24 0 0 0) 0 30))) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char 4) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) t) (buffer-string) (point) (nreverse log)))))
(let ((gz (substring (unibyte-string 120 156 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 113 76 8 207) 0 20))) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char 4) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) t) (buffer-string) (point) (nreverse log)))))
(let ((gz (concat (substring (unibyte-string 120 156 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 113 76 8 207) 0 18) "xxxx"))) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char 4) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) t) (buffer-string) (point) (nreverse log)))))
(let ((gz "hello world garbage")) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char 4) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) t) (buffer-string) (point) (nreverse log)))))
(let ((gz "hello world garbage")) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char 4) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) nil) (buffer-string) (point) (nreverse log)))))
(let ((gz "")) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char 3) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) t) (buffer-string) (point) (nreverse log)))))
(let ((gz (unibyte-string 31))) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char 3) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) t) (buffer-string) (point) (nreverse log)))))
(let ((gz (unibyte-string 31 139 9 0 0 0 0 0 0 0))) (with-temp-buffer (set-buffer-multibyte nil) (insert "AB" gz "CD") (goto-char 3) (let ((log nil)) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l) log))))) (list (zlib-decompress-region 3 (+ 3 (length gz)) t) (buffer-string) (point) (nreverse log)))))
(with-temp-buffer (set-buffer-multibyte nil) (insert "AB" (unibyte-string 31 139 8 0 0 0 0 0 2 255 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 136 217 91 224 24 0 0 0) "CD") (goto-char 5) (let* ((log nil) (m1 (copy-marker 3)) (m2 (copy-marker 37)) (m3 (copy-marker 37 t)) (m4 (copy-marker 10)) (m5 (copy-marker 38))) (set (make-local-variable 'before-change-functions) (list (lambda (b e) (setq log (cons (list 'before b e (point)) log))))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l (point)) log))))) (list (zlib-decompress-region 3 37) (point) (mapcar #'marker-position (list m1 m2 m3 m4 m5)) (nreverse log))))
(with-temp-buffer (set-buffer-multibyte nil) (insert "ABgarbageCD") (goto-char 4) (let* ((log nil) (m (copy-marker 5))) (set (make-local-variable 'after-change-functions) (list (lambda (b e l) (setq log (cons (list 'after b e l (point)) log))))) (list (zlib-decompress-region 3 10) (point) (marker-position m) log (buffer-modified-p))))
(with-temp-buffer (set-buffer-multibyte nil) (insert "AB" (unibyte-string 31 139 8 0 0 0 0 0 2 255 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 136 217 91 224 24 0 0 0) "CD") (goto-char 4) (set (make-local-variable 'after-change-functions) (list (lambda (&rest _) (error "boom")))) (list (condition-case e (zlib-decompress-region 3 37) (error e)) (point) (buffer-string)))
(list (with-temp-buffer (set-buffer-multibyte nil) (zlib-decompress-region 1 1 t)) (with-temp-buffer (set-buffer-multibyte nil) (insert "x") (list (zlib-decompress-region 1 2) (zlib-decompress-region 2 2) (buffer-string))))
(list (with-temp-buffer (insert "abc") (narrow-to-region 1 2) (goto-char 2) (get-byte)) (with-temp-buffer (set-buffer-multibyte nil) (insert 65 200) (narrow-to-region 1 2) (goto-char 2) (get-byte)) (with-temp-buffer (insert "aλ") (narrow-to-region 1 2) (goto-char 2) (condition-case e (get-byte) (error e))))
(list (with-temp-buffer (set-buffer-multibyte nil) (get-byte)) (with-temp-buffer (set-buffer-multibyte nil) (insert 200) (get-byte)) (with-temp-buffer (get-byte)) (with-temp-buffer (insert "λ") (get-byte)))
(list (with-temp-buffer (set-buffer-multibyte nil) (insert "ABgarbageCD") (set-buffer-modified-p nil) (list (zlib-decompress-region 3 10) (buffer-modified-p) (buffer-string))) (with-temp-buffer (set-buffer-multibyte nil) (insert "x") (set-buffer-modified-p nil) (list (zlib-decompress-region 2 2 t) (buffer-modified-p))) (with-temp-buffer (set-buffer-multibyte nil) (setq buffer-undo-list nil) (insert "AB" (unibyte-string 31 139 8 0 0 0 0 0 2 255 203 72 205 201 201 87 200 64 34 203 243 139 114 82 184 0 136 217 91 224 24 0 0 0) "CD") (set-buffer-modified-p nil) (setq buffer-undo-list nil) (goto-char 3) (zlib-decompress-region 3 37) (mapcar (lambda (e) (if (stringp (car-safe e)) (cons (length (car e)) (cdr e)) e)) buffer-undo-list)))
(with-temp-buffer (set-buffer-multibyte nil) (insert "ABgarbageCD") (goto-char 4) (set (make-local-variable 'before-change-functions) (list (lambda (&rest _) (goto-char 6)))) (list (zlib-decompress-region 3 10) (point)))
(with-temp-buffer (set-buffer-multibyte nil) (insert "ABgarbageCD") (goto-char 4) (set (make-local-variable 'before-change-functions) (list (lambda (&rest _) (goto-char 6) (error "early")))) (list (condition-case e (zlib-decompress-region 3 10) (error e)) (point)))
(list (with-temp-buffer (insert "x") (condition-case e (zlib-decompress-region 1 2) (error e))) (with-temp-buffer (set-buffer-multibyte nil) (insert "x") (condition-case e (zlib-decompress-region 1 5) (error e))))
(let ((p (make-pipe-process :name "t4"))) (unwind-protect (list (condition-case e (set-process-thread p 3) (error e)) (condition-case e (set-process-thread p 'a) (error e)) (condition-case e (set-process-thread 3 nil) (error e)) (condition-case e (process-thread 3) (error e)) (condition-case e (process-thread "t4") (error e)) (condition-case e (set-process-thread "t4" nil) (error e))) (delete-process p)))
"###;

#[test]
fn missing_builtins_match_pinned_gnu() {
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

/// A build without threads: every process's thread is nil, the only one
/// `set-process-thread' takes, where GNU's is the main thread.
#[test]
fn a_process_has_no_thread() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let value = vm.eval_source("(let ((p (make-pipe-process :name \"t1\"))) (unwind-protect (list (process-thread p) (set-process-thread p nil) (process-thread p) (condition-case e (set-process-thread p 3) (error e))) (delete-process p)))").unwrap();
    assert_eq!(value.display().unwrap(), "(nil nil nil (wrong-type-argument threadp 3))");
}

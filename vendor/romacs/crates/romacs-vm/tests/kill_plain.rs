//! The plain kill (`plain_kill`): `kill-buffer` of an inhibited buffer the
//! full path would only make not current, done without its phases. Against
//! pinned GNU, the state `with-temp-buffer` scopes leave; against the full
//! path, the buffer made current when the killed one was.
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;
#[path = "support/gnu_batch.rs"]
mod gnu_batch;
use gnu_lisp::gnu_lisp;

fn printed(source: &str) -> String {
    let source = source.to_owned();
    std::thread::Builder::new().stack_size(256 << 20).spawn(move || {
        let mut vm = gnu_lisp(&[]);
        vm.eval_source(&format!("(prin1-to-string {source})")).and_then(romacs_vm::Local::display)
            .map_or_else(|e| format!("error: {e}"), |s| serde_json::from_str::<String>(&s).unwrap_or(s))
    }).unwrap().join().unwrap()
}

const CASES: &[&str] = &[
    // Markers and an overlay made in the scope.
    r#"(let (m o b) (with-temp-buffer (insert "hello world") (setq b (current-buffer) m (copy-marker 3) o (make-overlay 2 5)))
         (list (buffer-live-p b) (buffer-name b) (marker-buffer m) (marker-position m) (overlay-buffer o) (overlay-start o)))"#,
    // Locals, and the buffer gone from the list.
    r#"(let (b) (with-temp-buffer (setq b (current-buffer)) (setq-local fill-column 3) (setq-local kp-local 1))
         (list (buffer-live-p b) (memq b (buffer-list)) (eq (current-buffer) (window-buffer))))"#,
    // A nested scope, then the outer one.
    r#"(let (outer inner seen) (with-temp-buffer (setq outer (current-buffer)) (with-temp-buffer (setq inner (current-buffer)))
         (setq seen (list (eq (current-buffer) outer) (buffer-live-p inner))))
         (append seen (list (buffer-live-p outer) (eq (current-buffer) (window-buffer)))))"#,
    // A body that leaves another buffer current: the kill is of a buffer not current.
    r#"(let ((start (current-buffer)) b) (with-temp-buffer (setq b (current-buffer)) (set-buffer (get-buffer-create "kp-other")))
         (list (eq (current-buffer) start) (buffer-live-p b) (buffer-live-p (get-buffer "kp-other"))))"#,
    // A temporary buffer killed while current, in its own right.
    r#"(let ((start (current-buffer)) (b (generate-new-buffer " *kp*" t)))
         (set-buffer b) (list (kill-buffer b) (buffer-live-p b) (null (memq b (buffer-list))) (buffer-live-p (current-buffer))))"#,
];

#[test]
fn plain_kill_leaves_the_state_gnu_leaves() {
    let expected = gnu_batch::outputs(&CASES.iter().map(|c| format!("(prin1 {c})")).collect::<Vec<_>>());
    for (case, expected) in CASES.iter().zip(&expected) {
        assert_eq!(&printed(case), expected, "{case}");
    }
}

/// Killing the current temporary buffer in a session where one buffer is
/// shown and another buried: the plain kill makes current the buffer the
/// full path makes current (`other-buffer''s choice) past a shown buffer,
/// twice. The full path is forced by advice on `replace-buffer-in-windows`.
#[test]
fn plain_kill_makes_current_what_the_full_path_does() {
    let scenario = r#"(lambda (force)
        (let ((ignore (lambda (&rest _) nil)) (names nil))
          (when force (advice-add 'replace-buffer-in-windows :before ignore))
          (let ((a (get-buffer-create "kp-a")) (b (get-buffer-create "kp-b")) (c (get-buffer-create "kp-c")))
            (dolist (x (buffer-list)) (unless (string-prefix-p "kp-" (buffer-name x)) (bury-buffer-internal x)))
            (set-window-buffer nil a) (bury-buffer-internal b)
            (let ((tmp (generate-new-buffer " *kp-tmp*" t)))
              (set-buffer tmp) (kill-buffer tmp) (push (buffer-name (current-buffer)) names))
            (set-window-buffer nil c)
            (let ((tmp (generate-new-buffer " *kp-tmp*" t)))
              (set-buffer tmp) (kill-buffer tmp) (push (buffer-name (current-buffer)) names)))
          (when force (advice-remove 'replace-buffer-in-windows ignore))
          (nreverse names)))"#;
    let lisp = printed(&format!("(funcall {scenario} t)"));
    let plain = printed(&format!("(funcall {scenario} nil)"));
    assert_eq!(plain, lisp, "the plain kill's successor differs from the full path's");
    // kp-a shown, so kp-c; then kp-c shown, so kp-a, kp-b being buried.
    assert_eq!(lisp, "(\"kp-c\" \"kp-a\")");
}

/// Before the windows exist, a kill takes the full path, whose
/// `(minibuffer-window)` makes them and gives the mini-window its buffer:
/// killing ` *Minibuf-0*` then keeps it, as beta's half did (Sol K3 r1 S1).
#[test]
fn plain_kill_waits_for_the_windows() {
    let mut vm = romacs_vm::Vm::new();
    let printed = vm.eval_source(r#"(prin1-to-string (let ((b (get-buffer-create " *Minibuf-0*" t))) (kill-buffer b) (list (buffer-live-p b) (eq b (window-buffer (minibuffer-window))))))"#)
        .and_then(romacs_vm::Local::display).unwrap();
    assert_eq!(printed, r#""(t t)""#);
}

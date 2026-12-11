//! `format-mode-line' (xdisp.c Fformat_mode_line) against pinned GNU.
//! Batch formats nothing, so GNU batch checks the argument checks and the
//! empty answer; the formatting itself is compared with GNU's answers on a
//! terminal frame, recorded by `fixtures/format-mode-line-tty.py` into
//! `fixtures/format-mode-line-tty.txt`.
use romacs_vm::Vm;
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;
use gnu_lisp::gnu_lisp;

/// One expression per line.
const BATCH: &str = r###"
(list noninteractive (format-mode-line "%b") (multibyte-string-p (format-mode-line "é")) (format-mode-line nil) (format-mode-line '("" mode-name) 'bold))
(condition-case e (format-mode-line "x" nil nil 'foo) (error e))
(condition-case e (format-mode-line "x" nil 'foo) (error e))
(condition-case e (let ((b (generate-new-buffer "d"))) (kill-buffer b) (format-mode-line "x" nil nil b)) (error e))
(condition-case e (progn (split-window) (format-mode-line "x" nil (frame-root-window))) (error (list (car e) (cadr e) (windowp (nth 2 e)))))
(condition-case e (funcall 'format-mode-line) (error e))
(condition-case e (apply 'format-mode-line '(1 2 3 4 5)) (error e))
(condition-case e (let ((w (split-window))) (delete-window w) (format-mode-line "x" nil w)) (error e))
(condition-case e (let ((w (split-window))) (delete-window w) (format-mode-line "x" nil w (current-buffer))) (error e))
"###;

/// EXPRESSION's value as `prin1' prints it, an error as (signal ERR).
fn printed(vm: &mut Vm, expression: &str) -> Result<String, String> {
    let value = vm.eval_source(&format!("(prin1-to-string (condition-case e {expression} (error (list 'signal e))))"))?.display()?;
    serde_json::from_str(&value).map_err(|e| format!("{e}: {value}"))
}

#[test]
fn batch_checks_its_arguments_and_formats_nothing_as_pinned_gnu() {
    let binary = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let mut vm = gnu_lisp(&[]);
    let mut failures = Vec::new();
    for expression in BATCH.lines().filter(|line| !line.is_empty()) {
        let output = std::process::Command::new(&binary).args(["-Q", "--batch", "--eval", &format!("(prin1 {expression})")]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let expected = String::from_utf8(output.stdout).unwrap();
        let actual = printed(&mut vm, expression);
        if actual.as_deref() != Ok(&*expected) {
            failures.push(format!("{expression}\n  GNU    {expected}\n  Romacs {actual:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The fixture's SETUP line, then pairs of an expression and GNU's answer
/// on a terminal frame. Romacs evaluates them interactively, as the GUI
/// session does (`noninteractive' nil). Step 2 drops GNU's internal
/// `mode-line-elt-no' property and unused `%'-specs (`%&', `%f', `%F', `%M', `%Z');
/// the rest compare by GNU's `equal-including-properties' after stripping
/// `mode-line-elt-no' from GNU's fixture values.
#[test]
fn formats_as_pinned_gnu_on_a_terminal_frame() {
    let fixture = include_str!("fixtures/format-mode-line-tty.txt");
    let mut lines = fixture.lines().filter(|line| !line.starts_with(";;"));
    let setup = lines.next().unwrap();
    let mut vm = gnu_lisp(&[]);
    vm.eval_source(&format!(
        "(setq noninteractive nil) {setup} \
         (defun fml-strip-elt-no (v) \
           (cond ((stringp v) (let ((s (copy-sequence v))) (remove-text-properties 0 (length s) '(mode-line-elt-no nil) s) s)) \
                 ((consp v) (cons (fml-strip-elt-no (car v)) (fml-strip-elt-no (cdr v)))) \
                 (t v)))"
    )).unwrap();
    let mut failures = Vec::new();
    while let (Some(expression), Some(expected)) = (lines.next(), lines.next()) {
        if expression == r#"(format-mode-line "%*%+%&")"# {
            continue;
        }
        let actual = printed(&mut vm, expression);
        let same = printed(&mut vm, &format!("(equal-including-properties {expression} (fml-strip-elt-no (car (read-from-string {expected:?}))))"));
        if same.as_deref() != Ok("t") {
            failures.push(format!("{expression}\n  GNU    {expected}\n  Romacs {actual:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(printed(&mut vm, r#"(format-mode-line "%*%+")"#).as_deref(), Ok(r#""**""#));
}

#[test]
fn unsupported_specs_render_empty_and_log_once() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(setq noninteractive nil)").unwrap();
    let _ = vm.take_display_diagnostics();
    // %e is kept (empty, no diagnostic).
    assert_eq!(printed(&mut vm, r#"(format-mode-line "<%e>")"#).as_deref(), Ok(r#""<>""#));
    assert!(vm.take_display_diagnostics().is_empty(), "%e must not log");
    // Dropped GNU specs + unknown %Q all render as "" and log exactly once each.
    let dropped = ['&', 'f', 'F', 'M', 'Z', 'Q'];
    for c in dropped {
        let form = format!(r#"(format-mode-line "<%{c}|%{c}>")"#);
        assert_eq!(printed(&mut vm, &form).as_deref(), Ok(r#""<|>""#), "%{c}");
    }
    let first = vm.take_display_diagnostics();
    let expected: Vec<String> = dropped.iter().map(|c| format!("mode-line: unsupported construct %{c}")).collect();
    assert_eq!(first, expected);
    // Expanding again emits zero repeat diagnostics.
    for c in dropped {
        assert_eq!(printed(&mut vm, &format!(r#"(format-mode-line "%{c}")"#)).as_deref(), Ok(r#""""#));
    }
    assert!(vm.take_display_diagnostics().is_empty(), "unsupported specs must log only once");
}

#[test]
fn info_header_font_lock_face_resolves_through_char_property_alias_alist() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source(r##"(progn (setq noninteractive nil)
        (defface info-header-xref '((t :foreground "#00ff00")) "info")
        (set-face-attribute 'info-header-xref nil :foreground "#00ff00")
        (setq-local char-property-alias-alist '((face font-lock-face)))
        (setq-local header-line-format (list "Next: " (propertize "Top" 'font-lock-face 'info-header-xref 'help-echo "jump"))))"##).unwrap();
    assert_eq!(
        printed(&mut vm, r#"(let ((s (format-mode-line header-line-format))) (list (get-text-property 6 'face s) (get-text-property 6 'help-echo s)))"#).as_deref(),
        Ok(r#"(info-header-xref "jump")"#),
    );
    let snap = vm.frame_snapshot(800, 480).unwrap();
    let win = &snap.windows[0].snapshot;
    let hdr = win.header_line.as_ref().expect("header line");
    let green: Vec<_> = hdr.face_runs.iter()
        .filter(|run| win.faces[run.face.0 as usize].foreground == [0, 0xff, 0])
        .map(|run| &hdr.utf8[run.bytes.clone()]).collect();
    assert_eq!(green, ["Top"], "header-line band must resolve font-lock-face via char-property-alias-alist");
    // Without the alias, font-lock-face does not resolve to face.
    vm.eval_source("(setq-local char-property-alias-alist nil)").unwrap();
    assert_eq!(printed(&mut vm, r#"(get-text-property 6 'face (format-mode-line header-line-format))"#).as_deref(), Ok("nil"));
}

#[test]
fn plus_and_at_specs_track_modified_read_only_and_remote_directory() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source(r#"(progn (setq noninteractive nil) (switch-to-buffer (get-buffer-create "plus-at")) (set-buffer-modified-p nil) (setq buffer-read-only nil))"#).unwrap();
    assert_eq!(printed(&mut vm, r#"(substring-no-properties (format-mode-line "%*%+"))"#).as_deref(), Ok(r#""--""#));
    vm.eval_source("(setq buffer-read-only t)").unwrap();
    assert_eq!(printed(&mut vm, r#"(substring-no-properties (format-mode-line "%*%+"))"#).as_deref(), Ok(r#""%%""#));
    vm.eval_source(r#"(let ((inhibit-read-only t)) (insert "x"))"#).unwrap();
    assert_eq!(printed(&mut vm, r#"(substring-no-properties (format-mode-line "%*%+"))"#).as_deref(), Ok(r#""%*""#));
    vm.eval_source("(setq buffer-read-only nil)").unwrap();
    assert_eq!(printed(&mut vm, r#"(substring-no-properties (format-mode-line "%*%+"))"#).as_deref(), Ok(r#""**""#));
    // %@: "-" for local default-directory, "@" when file-remote-p returns non-nil.
    assert_eq!(printed(&mut vm, r#"(let ((default-directory "/tmp/")) (substring-no-properties (format-mode-line "%@")))"#).as_deref(), Ok(r#""-""#));
    assert_eq!(printed(&mut vm, r#"(cl-letf (((symbol-function 'file-remote-p) (lambda (d &rest _) (string-prefix-p "/ssh:" d))))
        (list (let ((default-directory "/tmp/")) (substring-no-properties (format-mode-line "%@")))
              (let ((default-directory "/ssh:host:/tmp/")) (substring-no-properties (format-mode-line "%@")))))"#).as_deref(), Ok(r#"("-" "@")"#));
}

#[test]
fn percent_s_reads_process_status_directly_without_eval() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(setq noninteractive nil)").unwrap();
    let before = vm.mode_line_evals();
    assert_eq!(printed(&mut vm, r#"(format-mode-line "%s")"#).as_deref(), Ok(r#""no process""#));
    assert_eq!(vm.mode_line_evals(), before, "%s must not re-enter Lisp eval");
    vm.eval_source(r#"(start-process "ml-proc" (current-buffer) "/bin/sh" "-c" "sleep 2")"#).unwrap();
    let before = vm.mode_line_evals();
    assert_eq!(printed(&mut vm, r#"(format-mode-line "%s")"#).as_deref(), Ok(r#""run""#));
    assert_eq!(vm.mode_line_evals(), before, "%s with live process must not re-enter Lisp eval");
    vm.eval_source(r#"(delete-process (get-buffer-process (current-buffer)))"#).unwrap();
}

/// `%[' and `%]' show keyboard.c's command_loop_level, the recursive edits
/// keyboard.el's `recursive-edit' counts, not minibuffers: a bracket per
/// level, or GNU's ellipses past five (xdisp.c decode_mode_spec). This VM
/// does not load keyboard.el, which declares the level in a session.
#[test]
fn recursion_brackets_follow_the_command_loop_level() {
    let mut vm = gnu_lisp(&[]);
    let actual = printed(&mut vm, r#"(progn (defvar romacs--command-loop-level) (mapcar (lambda (level) (let ((noninteractive nil) (romacs--command-loop-level level)) (substring-no-properties (format-mode-line "%[x%]")))) '(0 1 2 5 6)))"#);
    assert_eq!(actual.as_deref(), Ok(r#"("x" "[x]" "[[x]]" "[[[[[x]]]]]" "[[[... x ...]]]")"#));
}

/// A mode line's keymaps and help reach `format-mode-line''s string
/// (VM2-G1B): a propertized string's own `local-map', `keymap' and
/// `help-echo', under an enclosing face too, and those of a `:propertize'
/// plist, which win over the string's; a symbol not marked
/// `risky-local-variable' gives its string's none, as in GNU.
#[test]
fn keymaps_and_help_reach_the_string() {
    let mut vm = gnu_lisp(&[]);
    vm.eval_source("(setq noninteractive nil)").unwrap();
    let map = "mode-line-buffer-identification-keymap";
    for (expression, expected) in [
        (format!("(eq (get-text-property 0 'local-map (format-mode-line mode-line-buffer-identification t)) {map})"), "t"),
        (format!("(let ((s (format-mode-line `(:propertize ,mode-line-buffer-identification face bold)))) (list (eq (get-text-property 0 'local-map s) {map}) (memq 'bold (ensure-list (get-text-property 0 'face s))) (stringp (get-text-property 0 'help-echo s))))"), "(t (bold) t)"),
        ("(get-text-property 1 'local-map (format-mode-line '(\"a\" (:propertize \"x\" local-map (keymap (mouse-1 . ignore))))))".into(), "(keymap (mouse-1 . ignore))"),
        ("(get-text-property 0 'local-map (format-mode-line `(:propertize ,(propertize \"x\" 'local-map '(keymap)) local-map (keymap (mouse-2 . ignore)))))".into(), "(keymap (mouse-2 . ignore))"),
        ("(get-text-property 0 'help-echo (format-mode-line (list (propertize \"y\" 'help-echo \"tip\"))))".into(), "\"tip\""),
        ("(progn (defvar fml-unmarked (propertize \"z\" 'help-echo \"tip\")) (get-text-property 0 'help-echo (format-mode-line 'fml-unmarked)))".into(), "nil"),
        ("(get-text-property 0 'help-echo (format-mode-line (list (propertize \"%b\" 'help-echo \"tip\"))))".into(), "\"tip\""),
    ] {
        assert_eq!(printed(&mut vm, &expression).as_deref(), Ok(expected), "{expression}");
    }
}

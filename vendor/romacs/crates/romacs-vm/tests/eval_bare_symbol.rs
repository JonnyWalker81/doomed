//! Bare `eval' arguments keep the variable semantics of pinned GNU Emacs.
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;
use romacs_vm::Vm;

fn compare(source: &str) {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    compare_in(&mut vm, source);
}

fn compare_in(vm: &mut Vm, source: &str) {
    let oracle = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let source = format!("(prin1-to-string {source})");
    let output = std::process::Command::new(oracle)
        .args([
            "-Q", "--batch", "--eval", "(setq lexical-binding t)",
            "--eval", &format!("(princ {source})"),
        ])
        .output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let gnu = String::from_utf8(output.stdout).unwrap();
    let romacs = vm.eval_source(&source).and_then(|value| value.display());
    assert_eq!(romacs, Ok(format!("{gnu:?}")), "{source}");
}

#[test]
fn current_buffer_local_can_be_bound_or_void() {
    compare(r#"(progn
      (defvar eval-symbol-local 'default)
      (list (with-temp-buffer
              (set (make-local-variable 'eval-symbol-local) (list 'local))
              (let ((value (eval 'eval-symbol-local t)))
                (makunbound 'eval-symbol-local)
                (list value
                      (condition-case e (eval 'eval-symbol-local t) (void-variable e)))))
            (with-temp-buffer (eval 'eval-symbol-local t))))"#);
}

#[test]
fn variable_alias_reads_its_base_and_signals_with_the_alias() {
    compare(r#"(progn
      (defvar eval-symbol-base 20)
      (defvaralias 'eval-symbol-alias 'eval-symbol-base)
      (list (with-temp-buffer
              (set (make-local-variable 'eval-symbol-base) 21)
              (eval 'eval-symbol-alias t))
            (eval 'eval-symbol-alias nil)
            (progn
              (makunbound 'eval-symbol-base)
              (condition-case e (eval 'eval-symbol-alias t) (void-variable e)))))"#);
}

#[test]
fn forwarded_value_comes_from_the_current_buffer() {
    compare(r#"(progn
      (set-default 'tab-width 17)
      (list (with-temp-buffer (setq tab-width 5) (eval 'tab-width t))
            (with-temp-buffer (eval 'tab-width nil))))"#);
}

#[test]
fn multibyte_flag_follows_the_current_buffer_representation() {
    compare(r#"(with-temp-buffer
      (let ((read-flag (lambda ()
                        (list enable-multibyte-characters
                              (symbol-value 'enable-multibyte-characters)
                              (eval 'enable-multibyte-characters nil)
                              (eval 'enable-multibyte-characters t)
                              (eval 'enable-multibyte-characters '((other . 1)))))))
        (set-buffer-multibyte nil)
        (let ((unibyte (funcall read-flag)))
          (set-buffer-multibyte t)
          (list unibyte (funcall read-flag)))))"#);
}

#[test]
fn keyword_nil_and_t_are_self_evaluating() {
    compare(r#"(list (eval :eval-symbol-keyword t) (eval nil t) (eval t t)
                      (eval :eval-symbol-keyword nil) (eval nil nil) (eval t nil))"#);
}

#[test]
fn void_variable_data_names_the_symbol() {
    compare(r#"(list (condition-case e (eval 'eval-symbol-void t) (void-variable e))
                      (condition-case e (eval 'eval-symbol-void nil) (void-variable e)))"#);
}

#[test]
fn void_variable_debugger_sees_the_eval_call() {
    compare(r#"(progn
      (defun eval-symbol-debugger (&rest args)
        (let (calls)
          (mapbacktrace (lambda (evaluated function arguments _flags)
            (when (or (eq function 'symbol-value)
                      (and (eq function 'eval) (eq (car arguments) 'eval-symbol-void)))
              (push (list evaluated function arguments) calls))))
          (throw 'eval-symbol-debugged (list args (nreverse calls)))))
      (catch 'eval-symbol-debugged
        (let ((debugger #'eval-symbol-debugger)
              (debug-on-error t)
              (debug-ignored-errors nil))
          (condition-case e (eval 'eval-symbol-void t)
            ((debug void-variable) (list 'caught e))))))"#);
}

#[test]
fn lexical_alist_hits_by_identity_and_misses_to_the_value_cell() {
    compare(r#"(progn
      (setq eval-symbol-value 5)
      (let ((value (list 7)) (same-name (make-symbol "eval-symbol-value")))
        (list (eq value (eval 'eval-symbol-value (list (cons 'eval-symbol-value value))))
              (eval 'eval-symbol-value (list (cons same-name 9)))
              (eval 'eval-symbol-value '((eval-symbol-value . nil)))
              (eval 'eval-symbol-value '((other . 10)))
              (eval 'eval-symbol-value 42))))"#);
}

#[test]
fn dotted_alist_miss_signals_listp() {
    compare(r#"(let ((alist (cons '(eval-symbol-bound . 12) 'tail)))
      (list (eval 'eval-symbol-bound alist)
            (condition-case e (eval 'eval-symbol-void alist)
              (wrong-type-argument (list (car e) (nth 1 e) (eq (nth 2 e) alist))))))"#);
}

#[test]
fn circular_alist_miss_signals_circular_list() {
    compare(r#"(let ((alist (list '(eval-symbol-bound . 12))))
      (setcdr alist alist)
      (list (eval 'eval-symbol-bound alist)
            (condition-case e (eval 'eval-symbol-void alist)
              (circular-list (list (car e) (eq (nth 1 e) alist))))))"#);
}

#[test]
fn a_let_bound_special_is_visible_in_both_modes() {
    compare(r#"(progn
      (defvar eval-symbol-special 3)
      (list (let ((eval-symbol-special 7))
              (list (eval 'eval-symbol-special t) (eval 'eval-symbol-special nil)))
            (eval 'eval-symbol-special t)))"#);
}

#[test]
fn advice_on_eval_can_change_the_symbol_and_result() {
    let source = r#"(progn
      (require 'nadvice)
      (setq eval-symbol-input 8 eval-symbol-output 10)
      (let ((advice (lambda (original symbol lexical)
                      (list symbol lexical (funcall original 'eval-symbol-output lexical)))))
        (advice-add 'eval :around advice)
        (unwind-protect (eval 'eval-symbol-input t)
          (advice-remove 'eval advice))))"#;
    std::thread::Builder::new().stack_size(256 << 20).spawn(move || {
        compare_in(&mut gnu_lisp::gnu_lisp(&[]), source);
    }).unwrap().join().unwrap();
}

#[test]
fn uninterned_symbols_keep_their_own_value_cells() {
    compare(r#"(progn
      (setq eval-symbol-same-name 3)
      (let ((symbol (make-symbol "eval-symbol-same-name"))
            (colon (make-symbol ":eval-symbol-keyword")))
        (set symbol 7)
        (set colon 11)
        (list (eval symbol t) (eval symbol nil) (eval colon t)
              (eval :eval-symbol-keyword nil)
              (progn
                (makunbound symbol)
                (condition-case e (eval symbol t)
                  (void-variable (list (car e) (eq (nth 1 e) symbol))))))))"#);
}

#[test]
fn dynamic_bindings_are_visible_and_ambient_lexical_bindings_are_not() {
    compare(r#"(progn
      (setq eval-symbol-mode 'global)
      (let ((form '(let ((eval-symbol-mode 'bound))
                     (list (eval 'eval-symbol-mode nil) (eval 'eval-symbol-mode t)))))
        (list (eval form nil) (eval form t) (eval 'eval-symbol-mode))))"#);
}

#[test]
fn symbol_properties_do_not_hide_a_void_value_cell() {
    compare(r#"(progn
      (put 'eval-symbol-property 'test 'property)
      (set 'eval-symbol-property 'value)
      (list (eval 'eval-symbol-property t)
            (progn
              (makunbound 'eval-symbol-property)
              (condition-case e (eval 'eval-symbol-property nil) (void-variable e)))
            (get 'eval-symbol-property 'test)))"#);
}

#[test]
fn quit_is_latched_while_inhibited_and_polled_when_uninhibited() {
    compare(r#"(progn
      (setq eval-symbol-quit 'value)
      (let ((inhibit-quit t))
        (setq quit-flag t)
        (list (eval 'eval-symbol-quit t) (eval 'eval-symbol-quit nil) quit-flag
              (condition-case nil
                  (let ((inhibit-quit nil)) (while t))
                (quit 'quit))
              quit-flag)))"#);
}

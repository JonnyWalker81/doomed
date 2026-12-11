//! `fns.c:6827`: `features` starts as `(emacs)`, so a fresh VM already has
//! the editor's own feature, as `(use-package emacs ...)` requires.
use romacs_vm::Vm;

#[test]
fn a_fresh_vm_provides_emacs() {
    let mut vm = Vm::new();
    assert_eq!(vm.heap_objects(), 0);
    assert_eq!(vm.heap_stats().allocations, 0);
    let source = "(list features (featurep 'emacs) (require 'emacs nil t))";
    assert_eq!(vm.eval_source(source).and_then(romacs_vm::Local::display).as_deref(), Ok("((emacs) t emacs)"));
}

#[test]
fn lazy_features_handles_featurep_provide_let_and_setq() {
    let mut vm = Vm::new();
    assert_eq!(vm.eval_source("(featurep 'emacs)").and_then(romacs_vm::Local::display).as_deref(), Ok("t"));
    assert_eq!(vm.eval_source("(featurep (make-symbol \"emacs\"))").and_then(romacs_vm::Local::display).as_deref(), Ok("nil"));
    assert_eq!(vm.eval_source("(featurep 'absent)").and_then(romacs_vm::Local::display).as_deref(), Ok("nil"));
    assert_eq!(vm.eval_source("(provide 'emacs)").and_then(romacs_vm::Local::display).as_deref(), Ok("emacs"));
    assert_eq!(vm.eval_source("(provide 'extra)").and_then(romacs_vm::Local::display).as_deref(), Ok("extra"));
    assert_eq!(vm.eval_source("features").and_then(romacs_vm::Local::display).as_deref(), Ok("(extra emacs)"));
    assert_eq!(vm.eval_source("(let ((features nil)) (featurep 'emacs))").and_then(romacs_vm::Local::display).as_deref(), Ok("nil"));
    assert_eq!(vm.eval_source("(featurep 'emacs)").and_then(romacs_vm::Local::display).as_deref(), Ok("t"));
    assert_eq!(vm.eval_source("(featurep (make-symbol \"emacs\"))").and_then(romacs_vm::Local::display).as_deref(), Ok("nil"));
    assert_eq!(vm.eval_source("(progn (setq features nil) (featurep 'emacs))").and_then(romacs_vm::Local::display).as_deref(), Ok("nil"));
}

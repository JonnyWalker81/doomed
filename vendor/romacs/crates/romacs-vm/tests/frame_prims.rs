//! The initial frame and terminal keep their identity across collection.
use romacs_vm::Vm;

#[test]
fn registered_frame_terminal_identity_survives_moving_collection() {
    let mut vm = Vm::new();
    vm.eval_source("(setq saved-frame (selected-frame) saved-terminal (frame-terminal) saved-frames (frame-list) saved-terminals (terminal-list))").unwrap();
    vm.collect_garbage();
    vm.collect_garbage();
    let actual = vm.eval_source("(list (eq saved-frame (selected-frame)) (eq saved-terminal (frame-terminal)) (eq (car saved-frames) saved-frame) (eq (car saved-terminals) saved-terminal) (framep saved-frame) (terminal-live-p saved-terminal) (eq (window-frame (selected-window)) saved-frame) (tty-top-frame saved-terminal))").unwrap().display().unwrap();
    assert_eq!(
        actual, "(t t t t t t t nil)",
        "registered frame/terminal identity and window backlink after moving GC"
    );
}

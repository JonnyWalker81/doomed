//! An edit's holds as bindings (`change_hold.rs`): a position held moves
//! with the text and goes when released, and a reset fires only armed.
use crate::{Value, Vm};

#[test]
fn an_anchor_fits_a_fixnum_both_ways() {
    let anchor = romacs_store::AnchorId { origin: crate::change_hold::HOLD_ORIGIN, serial: u32::MAX };
    let v = Value::integer(i64::from(anchor.serial)).unwrap();
    let serial = u32::try_from(v.as_integer().unwrap()).unwrap();
    assert_eq!(romacs_store::AnchorId { origin: crate::change_hold::HOLD_ORIGIN, serial }, anchor);
}

#[test]
fn a_held_position_moves_with_the_text_and_goes_when_released() {
    let mut vm = Vm::new();
    vm.eval_source_raw(r#"(progn (set-buffer (get-buffer-create "hold")) (insert "abcdef"))"#).unwrap();
    let at = vm.hold_position(4).unwrap().expect("a multibyte buffer holds");
    vm.eval_source_raw(r#"(progn (goto-char 1) (insert "xy"))"#).unwrap();
    assert_eq!(vm.held_position(at).unwrap(), 6);
    vm.mutator.step_bound = 0;
    vm.unbind_one().unwrap();
    assert!(vm.mutator.dynamic.is_empty());
}

#[test]
fn an_armed_reset_clears_its_hook_and_a_disarmed_one_does_not() {
    let mut vm = Vm::new();
    vm.eval_source_raw("(setq edit-hook '(a))").unwrap();
    let hook = vm.eval_source_raw("'edit-hook").unwrap();
    vm.hold_reset(hook);
    vm.unbind_one().unwrap();
    assert_eq!(vm.eval_source_raw("edit-hook").unwrap(), Value::NIL);
    vm.eval_source_raw("(setq edit-hook '(a))").unwrap();
    let at = vm.hold_reset(hook);
    vm.disarm_reset(at);
    vm.unbind_one().unwrap();
    assert_ne!(vm.eval_source_raw("edit-hook").unwrap(), Value::NIL);
    vm.mutator.step_bound = 0;
}

/// A hook's deletion over the positions its edit holds records them in the
/// undo list as GNU records its temporary markers, freed after: editfns-tests
/// `delete-region-undo-markers-2`. Pinned GNU, before a collection drops
/// entries of markers in no buffer: ("90" 5 (string string marker
/// marker marker) (-1 -1 -4) (nil nil nil)).
#[test]
fn a_hooks_deletion_records_the_held_positions_as_markers() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let got = vm.eval_source_raw("(with-temp-buffer (insert \"1234567890\") (setq buffer-undo-list nil) \
      (let ((before-change-functions (list (lambda (beg end) (delete-region (1- beg) (1+ end)))))) (delete-region 2 5)) \
      (list (buffer-string) (length buffer-undo-list) (mapcar (lambda (e) (type-of (car e))) buffer-undo-list) \
            (mapcar #'cdr (nthcdr 2 buffer-undo-list)) (mapcar (lambda (e) (marker-buffer (car e))) (nthcdr 2 buffer-undo-list))))").unwrap();
    assert_eq!(vm.display(got).unwrap(), "(\"90\" 5 (string string marker marker marker) (-1 -1 -4) (nil nil nil))");
}

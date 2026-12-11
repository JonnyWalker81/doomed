//! One-test process: the redisplay trigger's check allocates nothing. A
//! check runs after every timer and process filter; an allocation in it
//! costs what the allocator's state makes it cost at that moment, so the
//! check's cost moves with whatever else the process did (display_stages'
//! `trigger_instructions`).
use romacs_vm::{Staleness, Vm};
#[path = "support/counting_alloc.rs"]
mod counting_alloc;
use counting_alloc::{Counting, measure};
#[global_allocator]
static A: Counting = Counting;

/// A frame showing a buffer of lines, published and accepted.
const SHOWN: &str = "(progn (setq mode-line-format nil)
  (dotimes (i 200) (insert (format \"line %d of the shown text\\n\" i))) (goto-char 1)
  (make-indirect-buffer (current-buffer) \"stages-sibling\"))";

#[test]
fn a_check_allocates_nothing_found_current_or_stale() {
    let mut vm = Vm::new();
    vm.set_frame_geometry(800, 400, 20, 10).unwrap();
    vm.eval_source(SHOWN).unwrap();
    let shown = vm.frame_snapshot(800, 400).unwrap();
    let accepted = vm.display_acceptance().unwrap();
    // The first check settles what a check caches; the later ones are measured.
    assert_eq!(vm.display_stale(&shown, &accepted).unwrap(), Staleness::Current);
    let (found, allocs, _, _) = measure(|| vm.display_stale(&shown, &accepted).unwrap());
    assert_eq!((found, allocs), (Staleness::Current, 0), "a check that finds the frame current allocates nothing");
    for (i, edit) in ["(put-text-property 1 20 'face 'bold)",
                      "(with-current-buffer \"stages-sibling\" (put-text-property 1 20 'face nil))"].iter().enumerate() {
        vm.eval_source(edit).unwrap();
        let (found, allocs, _, _) = measure(|| vm.display_stale(&shown, &accepted).unwrap());
        assert!(found.is_stale(), "{edit}");
        assert_eq!(allocs, 0, "edit {i}, {edit}: a check that finds the window stale allocates nothing");
    }
}

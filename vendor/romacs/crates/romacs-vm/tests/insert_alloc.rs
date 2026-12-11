//! One-test process: an `insert` allocates nothing per call of its own. Its
//! change bracket built its registers and its hooks' arguments in fresh Vecs
//! at every insertion, whether a hook ran or not (`prims/insdel.rs`,
//! `prims/change.rs`). The text grows the buffer's storage now and then, so
//! the bar is per 100 insertions, not none. The buffers keep no undo, as a
//! temporary buffer does.
use romacs_vm::Vm;
#[path = "support/counting_alloc.rs"]
mod counting_alloc;
use counting_alloc::{Counting, measure};
#[global_allocator]
static A: Counting = Counting;

#[test]
fn an_insert_allocates_nothing_of_its_own() {
    let mut vm = Vm::new();
    vm.eval_source("(defun insert-loop (n) (let ((i 0)) (while (< i n) (insert \"abc\") (setq i (1+ i)))))
                    (defun insert-after (_beg _end _len) nil)
                    (set-buffer (get-buffer-create \"insert-plain\")) (setq buffer-undo-list t)
                    (insert (make-string 2000 ?x)) (put-text-property 1 (point-max) 'face 'bold) (goto-char 1000)
                    (insert-loop 10)
                    (set-buffer (get-buffer-create \"insert-hooked\")) (setq buffer-undo-list t)
                    (insert (make-string 2000 ?x)) (put-text-property 1 (point-max) 'face 'bold) (goto-char 1000)
                    (set (make-local-variable 'after-change-functions) '(insert-after))
                    (insert-loop 10)").unwrap();
    for buffer in ["insert-plain", "insert-hooked"] {
        vm.eval_source(&format!("(set-buffer \"{buffer}\")")).unwrap();
        let mut count = |n: usize| measure(|| vm.eval_source(&format!("(insert-loop {n})")).unwrap()).1;
        let few = count(10_100);
        let more = count(20_100).saturating_sub(few);
        assert!(more <= 100, "in {buffer}, 10,000 more inserts allocated {more} more times");
    }
}

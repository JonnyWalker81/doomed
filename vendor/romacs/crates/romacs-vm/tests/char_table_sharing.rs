//! What one char table's write shows through another. Nodes are immutable
//! and a write makes its own path from the root, so no write reaches a
//! table it was not made through. Each expected value is pinned GNU's
//! (emacs 32.0.50), except where a comment says it is not.
use romacs_vm::Vm;

fn eval(source: &str) -> String {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(source).and_then(romacs_vm::Local::display).unwrap_or_else(|e| panic!("{source}: {e:?}"))
}

#[test]
fn a_copy_does_not_see_the_originals_write() {
    assert_eq!(eval("(let* ((a (make-char-table 'x)) (b (copy-sequence a))) (aset a ?é 1) (aref b ?é))"), "nil");
    assert_eq!(eval("(let ((a (make-char-table 'x))) (aset a ?é 0) (let ((b (copy-sequence a))) (aset a ?é 1) (aref b ?é)))"), "0");
}

#[test]
fn a_child_reads_its_parents_write() {
    assert_eq!(eval("(let* ((p (make-char-table 'x)) (c (make-char-table 'x))) (set-char-table-parent c p) (aset p ?é 'pv) (aref c ?é))"), "pv");
}

#[test]
fn a_range_over_several_nodes_is_the_tables_alone() {
    assert_eq!(eval("(let* ((a (make-char-table 'x)) (b (copy-sequence a)))
        (set-char-table-range a '(#x3000 . #x23000) 'r)
        (list (aref a #x3000) (aref a #x10000) (aref a #x23000) (aref b #x3000) (aref b #x10000)))"), "(r r r nil nil)");
    assert_eq!(eval("(let ((a (make-char-table 'x))) (aset a #x10001 0) (aset a #x3001 0)
        (let ((b (copy-sequence a)))
          (set-char-table-range a '(#x3000 . #x23000) 'r)
          (list (aref a #x10001) (aref b #x10001) (aref b #x3001))))"), "(r 0 0)");
}

#[test]
fn a_copied_syntax_table_is_its_own() {
    assert_eq!(eval("(let* ((a (copy-syntax-table)) (b (copy-syntax-table a)))
        (modify-syntax-entry ?é \"w\" a) (modify-syntax-entry ?é \".\" b) (list (aref a ?é) (aref b ?é)))"), "((2) (1))");
}

/// Not GNU's: GNU stores a `#^^[' sub-char-table read from text into each
/// table as the same node and writes it in place, so a write through one
/// table shows through the other (GNU gives `w'). No Lisp in the tree
/// stores one sub-char-table into two tables.
#[test]
fn a_sub_char_table_stored_in_two_tables_is_written_through_one() {
    assert_eq!(eval("(let* ((s (car (read-from-string (concat \"#^^[1 65536\" (mapconcat (lambda (_) \" nil\") (make-list 16 0) \"\") \"]\"))))
             (a (make-char-table 'x)) (b (make-char-table 'x)))
        (set-char-table-range a '(65536 . 131071) s)
        (set-char-table-range b '(65536 . 131071) s)
        (aset a 65537 'w)
        (list (aref a 65537) (aref b 65537)))"), "(w nil)");
}

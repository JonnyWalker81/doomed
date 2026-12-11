//! VM2 hash tables: moving-collector contracts.
use romacs_vm::Vm;

/// Printed result, or the error text: a failure surfaces at the caller's
/// target assertion rather than in this helper.
fn eval(vm: &mut Vm, source: &str) -> String {
    match vm.eval_source(source).and_then(|value| value.display()) {
        Ok(printed) => printed,
        Err(error) => format!("<error: {error}>"),
    }
}

/// Collect with nothing but globals live: request code and caches dropped.
fn settle(vm: &mut Vm) {
    vm.clear_source_cache();
    vm.collect_garbage();
}

#[test]
fn identity_keys_are_found_after_compaction_moves_them() {
    let mut vm = Vm::new();
    vm.set_gc_moving(true);
    eval(
        &mut vm,
        "(setq k (cons 1 2)) (setq v (vector 7)) (setq h (make-hash-table :test 'eq))",
    );
    // A dead prefix forces every surviving private object to move.
    eval(
        &mut vm,
        "(let ((i 0)) (while (< i 2000) (cons i nil) (vector i) (setq i (1+ i)))) (puthash k (list 'cons) h) (puthash v (list 'vector) h) (puthash h (list 'self) h) nil",
    );
    let k_before = format!("{:?}", vm.eval_source("k").unwrap());
    settle(&mut vm);
    let k_after = format!("{:?}", vm.eval_source("k").unwrap());
    assert_ne!(k_before, k_after, "the key must actually move");
    assert_eq!(
        eval(
            &mut vm,
            "(list (gethash k h) (gethash v h) (gethash h h) (gethash (cons 1 2) h) (hash-table-count h))"
        ),
        "((cons) (vector) (self) nil 3)"
    );
    // Insert/remove after the move must use the rebuilt index, not a stale chain.
    assert_eq!(
        eval(
            &mut vm,
            "(progn (remhash k h) (puthash k 'again h) (list (gethash k h) (gethash v h) (hash-table-count h)))"
        ),
        "(again (vector) 3)"
    );
}

#[test]
fn strong_tables_trace_and_forward_keys_and_values() {
    let mut vm = Vm::new();
    eval(&mut vm, "(setq h (make-hash-table :test 'equal))");
    eval(
        &mut vm,
        "(let ((i 0)) (while (< i 500) (cons i nil) (setq i (1+ i)))) (dotimes (i 50) (puthash (list i (copy-sequence \"key\")) (vector i (cons i i)) h)) nil",
    );
    settle(&mut vm);
    let live = vm.heap_stats().live_objects;
    assert!(
        live >= 50 * 5,
        "keys and values must be retained, got {live}"
    );
    assert_eq!(
        eval(
            &mut vm,
            "(let ((ok 0)) (dotimes (i 50) (let ((v (gethash (list i \"key\") h))) (when (and v (= (car (aref v 1)) i)) (setq ok (1+ ok))))) ok)"
        ),
        "50"
    );
    eval(&mut vm, "(setq h nil)");
    settle(&mut vm);
    assert_eq!(
        vm.heap_objects(),
        0,
        "an unreachable table releases its graph"
    );
}

#[test]
fn weak_key_entries_die_with_their_keys_only() {
    let mut vm = Vm::new();
    eval(
        &mut vm,
        "(setq h (make-hash-table :test 'eq :weakness 'key)) (setq k (list 'kept)) (puthash (list 'dead) (list 'value) h) (puthash k (list 'value) h) (puthash 'symbol (list 'immortal) h) (puthash 7 (list 'fixnum) h) nil",
    );
    assert_eq!(eval(&mut vm, "(hash-table-count h)"), "4");
    settle(&mut vm);
    assert_eq!(
        eval(
            &mut vm,
            "(list (hash-table-count h) (gethash k h) (gethash 'symbol h) (gethash 7 h))"
        ),
        "(3 (value) (immortal) (fixnum))"
    );
    eval(&mut vm, "(setq k nil)");
    settle(&mut vm);
    assert_eq!(eval(&mut vm, "(hash-table-count h)"), "2");
    // The freed slots are reused; the table stays consistent.
    assert_eq!(
        eval(
            &mut vm,
            "(progn (puthash 'x 1 h) (puthash 'y 2 h) (list (hash-table-count h) (gethash 'x h) (gethash 'y h) (gethash 7 h)))"
        ),
        "(4 1 2 (fixnum))"
    );
}

#[test]
fn every_weakness_follows_gnu_keep_rule() {
    // E1 live key/dead value, E2 dead key/live value, E3 both live,
    // E4 both dead, E5 immortal symbol key and value.
    for (weakness, kept) in [
        ("nil", "(5 (fresh) v3 sym)"),
        ("'key", "(3 (fresh) v3 sym)"),
        ("'value", "(3 nil v3 sym)"),
        ("'key-or-value", "(4 (fresh) v3 sym)"),
        ("t", "(2 nil v3 sym)"),
    ] {
        let mut vm = Vm::new();
        eval(
            &mut vm,
            &format!(
                "(setq h (make-hash-table :test 'eq :weakness {weakness}))
                 (setq k1 (list 'k1) v2 (list 'v2) k3 (list 'k3) v3 (list 'v3))
                 (puthash k1 (list 'fresh) h) (puthash (list 'k2) v2 h) (puthash k3 v3 h)
                 (puthash (list 'k4) (list 'v4) h) (puthash 'sym 'sym h) nil"
            ),
        );
        settle(&mut vm);
        assert_eq!(
            eval(
                &mut vm,
                "(list (hash-table-count h) (gethash k1 h) (car (gethash k3 h)) (gethash 'sym h))"
            ),
            kept,
            "weakness {weakness}"
        );
    }
}

#[test]
fn weak_keys_are_ephemerons_through_a_fixpoint() {
    let mut vm = Vm::new();
    // Entry B's key is reachable only through entry A's value. B occupies the
    // earlier slot, so a single sweep in slot order would wrongly drop it.
    eval(
        &mut vm,
        "(setq h (make-hash-table :test 'eq :weakness 'key)) (setq a (list 'a))
         (let ((b (list 'b))) (puthash b (list 'b-value) h) (puthash a (list b) h))
         (let ((c (list 'c))) (puthash c (list c 'self-reference) h)) nil",
    );
    settle(&mut vm);
    assert_eq!(
        eval(
            &mut vm,
            "(list (hash-table-count h) (gethash (car (gethash a h)) h))"
        ),
        "(2 (b-value))",
        "a value referencing its own key must not keep the entry alive"
    );
    eval(&mut vm, "(setq a nil)");
    settle(&mut vm);
    assert_eq!(eval(&mut vm, "(hash-table-count h)"), "0");
    eval(&mut vm, "(setq h nil)");
    settle(&mut vm);
    assert_eq!(vm.heap_objects(), 0);
}

#[test]
fn maphash_survives_collections_inside_its_body() {
    let mut vm = Vm::new();
    vm.set_collection_floor(1);
    eval(
        &mut vm,
        "(setq h (make-hash-table :test 'eq)) (setq keys nil) (dotimes (i 64) (let ((k (cons i nil))) (push k keys) (puthash k (vector i) h)))",
    );
    let before = vm.heap_stats().collections;
    assert_eq!(
        eval(
            &mut vm,
            "(let ((sum 0) (seen 0)) (maphash (lambda (k v) (dotimes (j 300) (cons j (vector j))) (when (eq (gethash k h) v) (setq seen (1+ seen))) (setq sum (+ sum (car k) (aref v 0)))) h) (list sum seen (hash-table-count h)))"
        ),
        "(4032 64 64)"
    );
    assert!(
        vm.heap_stats().collections > before,
        "the body must have collected while maphash held slot indices"
    );
}

/// Recorded divergences (ledger/divergences H2, H3): each fails loudly or is
/// pinned to its exact VM2 answer, so a change in either direction is seen.
#[test]
fn divergences_are_loud_and_pinned() {
    let mut vm = Vm::new();
    // GNU calls FUNCTION however maphash was reached: here through `apply'
    // and a variable, which the inline walk of a written call never sees.
    assert_eq!(
        eval(
            &mut vm,
            "(let ((h (make-hash-table)) (f #'maphash) r) (puthash 'a 1 h) (puthash 'b 2 h) (list (apply #'maphash (list (lambda (k v) (push (cons k v) r)) h)) (funcall f (lambda (k _) (push k r)) h) r))"
        ),
        "(nil nil (b a (b . 2) (a . 1)))"
    );
    // H2: GNU accepts a test installed by define-hash-table-test.
    assert_eq!(
        eval(
            &mut vm,
            "(progn (define-hash-table-test 'my-test #'eq #'ignore) (condition-case e (make-hash-table :test 'my-test) (error e)))"
        ),
        "(error \"VM2 does not support user-defined hash table tests\" my-test)"
    );
    // Closures of two lambdas with the same source are equal keys, as GNU's
    // element-wise `equal' makes them (closure_key.rs).
    assert_eq!(
        eval(
            &mut vm,
            "(let ((h (make-hash-table :test 'equal)) (make (lambda () (lambda (x) x)))) (puthash (lambda (x) x) 'first h) (list (gethash (lambda (x) x) h) (progn (puthash (funcall make) 'site h) (gethash (funcall make) h))))"
        ),
        "(first site)"
    );
}

//! `#s(...)` read and print syntax: GNU reads `#s(hash-table ...)` through
//! `hash_table_from_plist` (src/lread.c:3153, dispatched at :3770-3780 from
//! the `#s(` reader state at :3852) and prints tables through
//! `print_object`'s PVEC_HASH_TABLE arm (src/print.c:2631-2675).
use romacs_vm::Vm;

/// The reader builds a table from values it holds in `external_roots`, and an
/// `eq` table hashes cons and vector keys by heap index, which compaction
/// MOVES. Collection at every safepoint between the read and each lookup must
/// leave every key findable and the printed table intact (`GNU` is GNU
/// 32.0.50's answer to the same form). Garbage allocated before the
/// read and 200000 conses after it make a collection compact the keys
/// downward inside the window; the test asserts a collection happened and
/// the `moving`-key mutant (keys hashed as if they never move) kills it.
#[test]
fn a_read_eq_table_keeps_moving_keys_across_collections() {
    const FORM: &str = r##"(let* ((dead (let ((i 0) d) (while (< i 5000) (setq d (cons i d) i (1+ i))) nil)) (h (car (read-from-string "#s(hash-table test eq data ((1) a (2 . 3) b \"s\" c [4] d))"))) (junk nil) (i 0) keys vals) (while (< i 200000) (setq junk (cons i junk) i (1+ i))) (maphash (lambda (k v) (setq keys (cons k keys))) h) (setq keys (nreverse keys)) (while keys (setq vals (cons (gethash (car keys) h) vals)) (setq keys (cdr keys))) (list (length junk) (nreverse vals) (prin1-to-string h)))"##;
    const GNU: &str = r##"(200000 (a b c d) "#s(hash-table test eq data ((1) a (2 . 3) b \"s\" c [4] d))")"##;
    let mut vm = Vm::new();
    vm.set_collection_floor(1);
    let before = vm.heap_stats().collections;
    let source = format!("(prin1-to-string {FORM})");
    // `display` takes `&Vm` and cannot collect; the `Local` must end before
    // `heap_stats` borrows the VM again.
    let shown = vm.eval_source(&source).unwrap().display().unwrap();
    let after = vm.heap_stats().collections;
    let shown: String = serde_json::from_str(&shown).unwrap();
    assert!(after > before, "the window must contain a collection ({before} -> {after})");
    assert_eq!(shown, GNU, "keys lost or table corrupted across collections");
}

/// Reading and printing tables retains nothing once the forms return: no
/// reader roots, no unrooted signal data, no printer state. Measured through
/// `load_file` after a forced collection, in live objects AND bytes; the
/// third and later identical cycles must leave the heap exactly where the
/// second left it.
#[test]
fn reading_and_printing_tables_retains_no_objects_or_bytes() {
    let dir = std::env::temp_dir().join(format!("vm2-hash-read-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hrs-cycle.el");
    std::fs::write(
        &file,
        concat!(
            ";;; -*- lexical-binding: t -*-\n",
            "(setq hrs-a (hash-table-count (car (read-from-string \"#s(hash-table test equal data (\\\"k\\\" (1 2) \\\"j\\\" [3 \\\"w\\\"] 2.5 x))\"))))\n",
            "(setq hrs-b (length (prin1-to-string (car (read-from-string \"#s(hash-table test eq data ((1) a [2] b))\")))))\n",
            "(setq hrs-c (condition-case e (read-from-string \"#s(hash-table data (a 1 b))\") (error (car e))))\n",
            "(setq hrs-d (condition-case e (read-from-string \"#s(hash-table test foo data (k v))\") (error (car e))))\n",
            "(setq hrs-e (condition-case e (read-from-string \"#s(foo 1 2)\") (error (car e))))\n",
        ),
    )
    .unwrap();
    let mut vm = Vm::new();
    let mut settle = |vm: &mut Vm| {
        vm.load_file(&file).unwrap();
        vm.collect_garbage();
        let stats = vm.heap_stats();
        (stats.live_objects, stats.live_bytes)
    };
    settle(&mut vm);
    let base = settle(&mut vm);
    eprintln!("hrs-cycle.el: live_objects={} live_bytes={} after a forced collection", base.0, base.1);
    for round in 0..4 {
        assert_eq!(settle(&mut vm), base, "round {round}: reading or printing a table retained heap state");
    }
    let value = vm.eval_source("(list hrs-a hrs-b hrs-c hrs-d hrs-e)").unwrap();
    assert_eq!(value.display().unwrap(), "(3 41 error error (#s(foo 1 2) . 11))");
}

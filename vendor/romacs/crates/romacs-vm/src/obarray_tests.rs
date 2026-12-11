use super::*;
fn run(vm: &mut Vm, text: &str) -> Value { vm.eval_source_raw(text).unwrap() }
#[test]
fn obarray_compiled_call_retains_symbol_slot() {
    for kind in 0..4 {
        let mut vm = Vm::new();
        let table = vm.allocate_object(Object::Obarray(Box::new(Obarray::new(0, false))));
        let name = vm.make_lisp_string(b"code-owned".to_vec(), false);
        let symbol = vm.obarray_intern(table, name).ok().unwrap();
        let slot = symbol.payload() as usize - 1;
        vm.set_var(slot, Value::integer(42).unwrap());
        let op = match kind {
            0 => Op::Define(slot, 0), 1 => Op::DefineMacro(slot, 0),
            2 => Op::Direct(0, slot, 0, 0), _ => Op::Sealed(0, slot, 0, 0),
        };
        let id = vm.compile(&Form::Int(0)).unwrap();
        let function = Arc::get_mut(vm.functions.change(id)).unwrap();
        function.code = vec![op];
        let index = vm.closures.len();
        vm.closures.push(Closure { function: id, captures: vec![], metadata: vec![], document: Value::NIL });
        let mut roots = [Value::reference(index, 4)];
        vm.collect(&mut roots);
        assert!(vm.reclaimable(slot), "compiled custom-symbol operand retains its original slot: {kind}");
        assert_eq!(vm.var(slot), Value::integer(42).unwrap());
    }
}
#[test]
fn obarray_condition_properties_do_not_root_dead_symbols() {
    let mut vm = Vm::new();
    let source = "(let ((s (intern \"e\" (obarray-make)))) (put s 'error-conditions (list s 'error))) nil";
    run(&mut vm, source); vm.collect(&mut []);
    let slots = vm.slots.len();
    for _ in 0..32 { run(&mut vm, source); vm.collect(&mut []); }
    assert!(vm.own_symbols().is_empty(), "a custom condition property cannot keep its dead owner alive");
    assert_eq!(vm.slots.len(), slots, "condition slots must be reused");
}
#[test]
fn obarray_dead_symbol_reclaimed_with_fully_live_heap() {
    let mut vm = Vm::new();
    let table = vm.allocate_object(Object::Obarray(Box::new(Obarray::new(0, false))));
    let name = vm.make_lisp_string(b"fully-live".to_vec(), false);
    let symbol = vm.obarray_intern(table, name).ok().unwrap();
    assert!(vm.obarray_unintern(table, symbol));
    let mut roots = [table, name];
    vm.collect(&mut roots);
    assert!(vm.own_symbols().is_empty(), "fully live object arena still sweeps dead symbols");
}

#[test]
fn obarray_identity_moves_and_retention_is_flat() {
    let mut vm = Vm::new();
    vm.set_gc_moving(true);
    assert!(!vm.objects.iter().any(|o| matches!(o, Object::Obarray(_))), "no startup obarray allocation");
    run(&mut vm, "(make-vector 100 nil)");
    run(&mut vm, "(setq ob-root (obarray-make) ob-sym (intern \"custom-name\" ob-root)) (set ob-sym (list (copy-sequence \"payload\")))");
    let before = vm.var(vm.names["ob-root"]);
    vm.collect(&mut []);
    assert_ne!(before, vm.var(vm.names["ob-root"]), "obarray must move");
    let result = run(&mut vm, "(list (eq ob-sym (intern \"custom-name\" ob-root)) (symbol-value ob-sym))");
    assert_eq!(vm.display(result).unwrap(), "(t (\"payload\"))", "symbol identity and sole-owned value survive moving collection");
    run(&mut vm, "(setq ob-keep ob-root ob-keep-sym ob-sym)");
    let source = "(setq ob-root (obarray-make) ob-sym (intern \"ephemeral\" ob-root)) (set ob-sym (list (make-vector 17 nil) (copy-sequence \"payload\"))) (setq ob-root nil ob-sym nil)";
    run(&mut vm, source); vm.collect(&mut []);
    let baseline = vm.heap_stats();
    let slots = vm.slots.len();
    for _ in 0..32 {
        run(&mut vm, source); vm.collect(&mut []);
        let now = vm.heap_stats();
        assert_eq!((now.live_objects, now.live_bytes), (baseline.live_objects, baseline.live_bytes), "obarray heap retention must be flat");
        assert_eq!(vm.slots.len(), slots, "custom-symbol slot retention must be flat");
    }
    eprintln!("obarray retention objects={} bytes={} slots={} cycles=32", baseline.live_objects, baseline.live_bytes, slots);
}
#[test]
fn obarray_unintern_storage_is_reclaimed() {
    let mut vm = Vm::new();
    run(&mut vm, "(setq ob-root (obarray-make))");
    let source = "(unintern (intern \"discarded-name\" ob-root) ob-root)";
    run(&mut vm, source); vm.collect(&mut []);
    let baseline = vm.heap_stats();
    for _ in 0..32 { run(&mut vm, source); vm.collect(&mut []); }
    assert_eq!(vm.heap_stats().live_bytes, baseline.live_bytes, "unintern must release dead entry storage");
}
#[test]
fn obarray_symbol_is_kept_by_variable_alias() {
    let mut vm = Vm::new();
    run(&mut vm, "(setq ob-root (obarray-make) ob-sym (intern \"aliased\" ob-root)) (set ob-sym 42) (defvaralias 'ob-held ob-sym) (setq ob-root nil ob-sym nil)");
    vm.collect(&mut []);
    let result = vm.eval_source_raw("(symbol-value 'ob-held)").and_then(|v| vm.display(v));
    assert_eq!(result, Ok("42".into()), "variable alias must retain custom-symbol target");
}
#[test]
fn obarray_symbol_survives_as_weak_table_value() {
    let mut vm = Vm::new();
    run(&mut vm, "(setq ob-root (obarray-make) ob-sym (intern \"held\" ob-root) ob-hash (make-hash-table :weakness 'key)) (set ob-sym 42) (puthash 'permanent ob-sym ob-hash) (setq ob-root nil ob-sym nil)");
    vm.collect(&mut []);
    let result = run(&mut vm, "(symbol-value (gethash 'permanent ob-hash))");
    assert_eq!(vm.display(result).unwrap(), "42", "weak-key table must strongly retain custom-symbol value");
}
/// A text property's key keeps its symbol: a symbol of a dead obarray that
/// only a property names survives collections, in a unibyte buffer, a
/// multibyte buffer and a string, and its slot is not given to the
/// symbols made next.  The buffers keep no undo, whose records would
/// name the key too.  The dead obarray's other symbol is reclaimed.
#[test]
fn a_text_property_key_keeps_its_obarray_symbol() {
    let mut vm = Vm::new();
    run(&mut vm, "(setq tpk-unibyte (get-buffer-create \"tpk-unibyte\") tpk-multibyte (get-buffer-create \"tpk-multibyte\") \
                        tpk-string (copy-sequence \"x\")) \
                  (let ((o (obarray-make))) \
                    (intern \"dropped\" o) \
                    (with-current-buffer tpk-unibyte (setq buffer-undo-list t) (set-buffer-multibyte nil) (insert \"x\") (put-text-property 1 2 (intern \"kept-unibyte\" o) t)) \
                    (with-current-buffer tpk-multibyte (setq buffer-undo-list t) (insert \"x\") (put-text-property 1 2 (intern \"kept-multibyte\" o) t)) \
                    (put-text-property 0 1 (intern \"kept-string\" o) t tpk-string)) \
                  nil");
    vm.collect(&mut []);
    vm.collect(&mut []);
    let names: std::collections::BTreeSet<&str> = vm.own_symbols().into_iter().map(|slot| vm.symbol_names[slot].as_str()).collect();
    assert!(!names.contains("dropped"), "the dead obarray's unnamed symbol is reclaimed: {names:?}");
    run(&mut vm, "(let ((reuse (obarray-make))) (dotimes (i 100) (intern (format \"reused-%d\" i) reuse)))");
    let keys = run(&mut vm, "(list (symbol-name (car (with-current-buffer tpk-unibyte (text-properties-at 1)))) \
                                   (symbol-name (car (with-current-buffer tpk-multibyte (text-properties-at 1)))) \
                                   (symbol-name (car (text-properties-at 0 tpk-string))))");
    assert_eq!(vm.display(keys).unwrap(), "(\"kept-unibyte\" \"kept-multibyte\" \"kept-string\")");
}

/// GNU's default obarray is the value of `obarray`'s own symbol: unintern
/// that symbol, intern a new `obarray` (a plain, unbound symbol), `set` the
/// original to another table, and a plain `intern` uses that table (pinned
/// GNU: `(t nil nil nil)`).
#[test]
fn the_default_obarray_is_the_original_obarray_variable_even_uninterned() {
    let mut vm = Vm::new();
    let got = run(&mut vm, "(let* ((s 'obarray) (o obarray) (p (obarray-make))) \
                              (unintern s o) \
                              (let ((r (intern \"obarray\" o))) \
                                (set s p) (intern \"s1-probe\") \
                                (list (and (intern-soft \"s1-probe\" p) t) (intern-soft \"s1-probe\" o) (eq r s) (boundp r))))");
    assert_eq!(vm.display(got).unwrap(), "(t nil nil nil)");
}

/// The initial obarray tells names apart as GNU's `oblookup` does, by bytes
/// and character count (romacs#326): unibyte C3 A9 (two raw-byte
/// characters) is not the multibyte "é", while an ASCII name is one symbol
/// either way; names with a raw byte or the key's escape U+FDD0 round-trip;
/// and names made from a unibyte string keep that string.
#[test]
fn initial_names_are_told_apart_by_bytes_and_characters_as_gnu() {
    let mut vm = Vm::new();
    let got = run(&mut vm, "(let* ((u (string-to-unibyte \"\\303\\251\")) (m (string 233)) \
                                   (au (string-to-unibyte \"abc\")) (am (string-to-multibyte \"abc\")) \
                                   (raw (string-to-multibyte u)) (nc (string #xfdd0 ?x)) \
                                   (sr (intern raw)) (sn (intern nc))) \
                              (list (eq (intern u) (intern m)) (length (symbol-name (intern u))) (length (symbol-name (intern m))) \
                                    (eq (intern au) (intern am)) \
                                    (eq (intern-soft (copy-sequence raw)) sr) (equal (symbol-name sr) raw) \
                                    (eq (intern-soft (copy-sequence nc)) sn) (equal (symbol-name sn) nc) \
                                    (eq u (symbol-name (make-symbol u))) \
                                    (eq u (symbol-name (intern u))) (eq sr (intern u)) \
                                    (multibyte-string-p (symbol-name (intern u))) \
                                    (unintern u obarray) (intern-soft u) (eq sr (intern-soft raw))))");
    assert_eq!(vm.display(got).unwrap(), "(nil 2 1 t t t t t t t nil nil t nil t)");
}
/// An uninterned symbol nothing reaches goes with a full collection, its
/// slot, key and name with it: the live symbols and heap stay flat across
/// rounds of `make-symbol', gensyms and read `#:' symbols.
#[test]
fn a_dropped_uninterned_symbol_is_collected_with_its_name() {
    let mut vm = Vm::new();
    vm.set_gc_verify(true);
    let live: Vec<(usize, usize)> = (0..4).map(|_| {
        run(&mut vm, "(progn (dotimes (_ 50) \
                               (put (make-symbol (concat \"dropped-\" (make-string 100 ?x))) 'p (list 1 2)) \
                               (symbol-name (make-symbol (string-to-unibyte (concat \"\\303\\251\" (make-string 100 ?y))))) \
                               (read \"#:read-dropped\")) \
                             nil)");
        vm.collect(&mut []);
        vm.collect(&mut []);
        (vm.slots.len() - vm.obarray_free_slots.len(), vm.heap_stats().live_bytes)
    }).collect();
    assert_eq!(live[1], live[3], "live symbols and bytes by round: {live:?}");
}
/// A live uninterned symbol keeps the very string it was made with across
/// a compaction, as GNU's does: its properties and multibyteness too.
#[test]
fn an_uninterned_symbol_keeps_its_own_name_across_compaction() {
    let mut vm = Vm::new();
    vm.set_gc_verify(true);
    run(&mut vm, "(setq names-junk (make-list 20000 nil))");
    run(&mut vm, "(setq names-u (string-to-unibyte \"\\303\\251\") names-s (make-symbol names-u) \
                        names-m (make-symbol (propertize (string-to-multibyte \"abc\") 'face 'bold)) \
                        names-junk nil)");
    vm.collect(&mut []);
    vm.collect(&mut []);
    let got = run(&mut vm, "(list (eq names-u (symbol-name names-s)) (multibyte-string-p (symbol-name names-m)) \
                                  (get-text-property 0 'face (symbol-name names-m)) (string-lessp names-m names-s) \
                                  (let ((print-gensym t)) (prin1-to-string names-m)))");
    assert_eq!(vm.display(got).unwrap(), "(t t bold t \"#:abc\")");
}

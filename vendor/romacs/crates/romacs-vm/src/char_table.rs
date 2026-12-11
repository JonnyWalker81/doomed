//! Character arrays retaining GNU's 64/16/32/128 subdivision history.
//! Native nodes have stable identities, independent of the moving Lisp heap.
use super::*;
use std::sync::Arc;
mod flat;
mod literal;
pub(crate) use flat::{FlatTables, TableReader};
#[cfg(test)]
mod flat_tests;
#[cfg(test)]
mod literal_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn run(vm: &mut Vm, source: &str) -> Value { vm.eval_source_raw(source).unwrap() }

    thread_local! {
        /// Calls of `wrote` on this thread.
        pub(super) static WROTE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Reads of one character that descended a table's nodes, on this thread.
        pub(super) static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Reads of a row of characters (`flat`), on this thread.
        pub(super) static ROW_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// The calls of `wrote` that WRITE makes.
    fn funnelled(write: impl FnOnce()) -> usize {
        let before = WROTE.with(std::cell::Cell::get);
        write();
        WROTE.with(std::cell::Cell::get) - before
    }

    /// Every write to a table the VM holds is counted (`Vm::char_table_at_mut`):
    /// what its flat views and syntax summaries stand on.
    #[test]
    fn every_write_to_a_held_table_moves_the_vms_count() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        run(&mut vm, "(progn (defvar count-ct (make-char-table 'x)) (put 'x 'char-table-extra-slots 1)
          (defvar count-ex (make-char-table 'x)) (defvar count-st (copy-syntax-table))
          (defvar count-cat (copy-category-table)) (defvar count-map (make-keymap))
          (define-category ?Z \"test\" count-cat))");
        let writes = [
            "(aset count-ct ?a 1)", "(aset count-ct ?é 1)", "(set-char-table-range count-ct '(#x3000 . #x23000) 'r)",
            "(set-char-table-range count-ct nil 'd)", "(set-char-table-parent count-ct count-st)",
            "(set-char-table-extra-slot count-ex 0 'e)", "(modify-syntax-entry ?é \"w\" count-st)",
            "(modify-category-entry ?é ?Z count-cat)", "(define-key count-map \"a\" 'ignore)",
            "(optimize-char-table count-ct)",
        ];
        for write in writes {
            let before = vm.char_table_writes();
            run(&mut vm, write);
            assert!(vm.char_table_writes() > before, "{write} is not counted");
        }
    }

    /// A write in place to an old table's own nodes restamps them, so a
    /// minor reads the young values it gave them.
    #[test]
    fn a_minor_keeps_what_a_write_in_place_gave() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.set_gc_verify(true);
        run(&mut vm, "(setq gc-cons-threshold 1000000000 own-table (make-char-table 'own))
          (aset own-table ?a 0) (aset own-table ?é 0)");
        vm.collect(&mut []);
        assert!(vm.collect_minor(&[]));
        run(&mut vm, "(aset own-table ?a (list 'young-a)) (aset own-table ?é (list 'young-e))");
        assert!(vm.collect_minor(&[]));
        run(&mut vm, "(dotimes (i 2000) (setq own-junk (list i i)))");
        assert!(vm.collect_minor(&[]));
        let kept = run(&mut vm, "(list (aref own-table ?a) (aref own-table ?é))");
        assert_eq!(vm.display(kept).unwrap(), "((young-a) (young-e))");
        vm.collect(&mut []);
    }

    /// A write to an old char table stores into its entry, as any table
    /// write does: `DIRTY` and its card, so a forked job sees it wrote.
    /// The nodes are immutable, so the entry's new root is the write.
    #[test]
    fn a_write_dirties_the_char_tables_entry() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        run(&mut vm, "(progn (defvar dirty-ct (make-char-table 'x)) (defvar dirty-st (copy-syntax-table)))");
        let writes = [
            ("dirty-ct", "(aset dirty-ct ?a 1)"),
            ("dirty-ct", "(aset dirty-ct ?é 1)"),
            ("dirty-ct", "(set-char-table-range dirty-ct '(#x3000 . #x23000) 'r)"),
            ("dirty-st", "(modify-syntax-entry ?é \"w\" dirty-st)"),
        ];
        for (table, write) in writes {
            vm.collect_compacting();
            let index = run(&mut vm, table).index(0).unwrap() - 1;
            assert!(vm.objects.old(index) && !vm.objects.stored_into(index), "{write}: clean before");
            run(&mut vm, write);
            let card = vm.objects.touched().iter().any(|run| run.contains(&index));
            assert!(vm.objects.stored_into(index) && card, "{write}: the entry and its card are stored into");
        }
    }

    /// A table whose root lands where a freed table's was is still another
    /// table to what keys on serials; a copy, which shares its template's
    /// root, and a new table and a literal read each take a serial of their own.
    #[test]
    fn a_table_where_a_freed_table_was_has_its_own_serial() {
        let template = CharTable::new(Value::NIL);
        let mut landed = 0;
        for _ in 0..1000 {
            let freed = CharTable::new(Value::NIL);
            let (address, serial) = (Arc::as_ptr(&freed.root), freed.serial);
            drop(freed);
            let made = CharTable::new(Value::NIL);
            if Arc::as_ptr(&made.root) == address {
                landed += 1;
                assert_ne!(made.serial, serial, "a table where a freed table was took its serial");
            }
        }
        assert!(landed > 0, "no table landed where a freed table was: the case is not exercised");
        let copy = template.clone();
        assert!(Arc::ptr_eq(&copy.root, &template.root) && copy.serial != template.serial);
        let mut vm = Vm::new();
        let literal = run(&mut vm, &format!("#^[nil nil test nil{}]", " nil".repeat(64)));
        let made = run(&mut vm, "(make-char-table 'test)");
        let serials = [vm.char_table_serial(literal), vm.char_table_serial(made), template.serial];
        assert!(serials.iter().all(|&serial| serial != 0), "{serials:?}");
        assert!(serials[0] != serials[1] && serials[0] != serials[2] && serials[1] != serials[2], "{serials:?}");
    }

    /// A read of the entries sees what a map would, in its order, once for a
    /// node two slots share, and passes nothing to the funnel nor counts an edit.
    #[test]
    fn a_read_of_the_entries_is_a_maps_walk_and_writes_nothing() {
        let int = |n| Value::integer(n).unwrap();
        let mut table = CharTable::new(Value::NIL);
        table.set(200, int(1)).unwrap();
        table.set(300, int(2)).unwrap();
        table.set(0x10005, int(3)).unwrap();
        table.set_range(0x20000, 0x2ffff, int(4)).unwrap();
        // A node two root slots share, made here by hand (`set-char-table-range`
        // with a sub-char-table shares one too): the walk visits it once.
        let mut slots = table.root.slots.clone();
        slots[5] = slots[0].clone();
        table.root = CharTableNode::made(0, 0, slots);
        let mut before = vec![];
        table.map_entries(&mut |value| before.push(*value));
        let edits = table.edits.get();
        let mut read = vec![];
        assert_eq!(funnelled(|| read = table.entry_values()), 0, "a read passes nothing");
        assert_eq!(table.edits.get(), edits, "a read counts no edit");
        let mut after = vec![];
        table.map_entries(&mut |value| after.push(*value));
        assert_eq!(read, before, "a read sees what a map would, in its order");
        assert_eq!(after, before, "a read leaves the entries as they were");
        assert!(read.contains(&int(2)) && read.contains(&int(3)) && read.contains(&int(4)));
        assert_eq!(read.iter().filter(|&&v| v == int(1)).count(), 1, "the shared node once");
    }

    /// Each way to write a table makes a new version: its edits count it,
    /// a write to what it holds makes a new root, and the old root, which a
    /// copy or a view may hold, is as it was.
    #[test]
    fn every_write_is_a_new_version() {
        let one = Value::integer(1).unwrap();
        let mut table = CharTable::new(Value::NIL);
        type Write = Box<dyn Fn(&mut CharTable)>;
        let writes: Vec<(&str, Write, bool)> = vec![
            ("a whole slot", Box::new(move |t| t.set_range(0x10000, 0x1ffff, one).unwrap()), true),
            ("a character", Box::new(move |t| t.set(200, one).unwrap()), true),
            ("an ASCII character", Box::new(move |t| t.set(5, one).unwrap()), true),
            ("a fill", Box::new(|t| t.fill(&CharTableSlot::value(Value::NIL))), true),
            ("an expansion", Box::new(move |t| { t.set(300, one).unwrap(); t.expand(256, vec![one; 128]).unwrap(); }), true),
            ("an optimization", Box::new(|t| t.set_root(optimize(&t.root, &mut |a, b| Ok::<bool, ()>(a == b)).unwrap())), true),
            ("a map", Box::new(|t| t.map_entries(&mut |value| *value = Value::NIL)), true),
            ("the default", Box::new(move |t| t.set_default(one)), false),
            ("the parent", Box::new(|t| t.set_parent(Value::NIL)), false),
        ];
        for (what, write, contents) in writes {
            table.set(65537, one).unwrap();
            let (root, edits) = (Arc::clone(&table.root), table.edits.get());
            let before: Vec<Value> = [5, 200, 300, 65537, 0x10001].iter().map(|&c| CharTableNode::get(&root, c)).collect();
            write(&mut table);
            assert!(table.edits.get() > edits, "{what}: an edit");
            assert_eq!(!Arc::ptr_eq(&root, &table.root), contents, "{what}: a new root");
            let after: Vec<Value> = [5, 200, 300, 65537, 0x10001].iter().map(|&c| CharTableNode::get(&root, c)).collect();
            assert_eq!(before, after, "{what}: the old root holds what it held");
            assert!(table.ascii.same(&CharTable::ascii_from_root(&table.root)), "{what}: the ASCII slot follows the root");
        }
        let mut extra = CharTable::new(Value::NIL);
        extra.initialize(2, Value::NIL).unwrap();
        let edits = extra.edits.get();
        extra.set_extra(0, one);
        extra.set_extras(&[one, one]);
        assert_eq!(extra.edits.get(), edits + 2, "an extra slot, then every extra slot");
    }

    fn child(node: &CharTableNodeHandle, slot: usize) -> CharTableNodeHandle {
        let CharTableSlot::Node(child) = &node.slots[slot] else { panic!("expected retained subdivision") };
        Arc::clone(child)
    }

    #[test]
    fn equal_contents_retain_distinct_subdivision_history() {
        fn assert_send<T: Send + Sync>() {}
        assert_send::<CharTable>();
        assert_send::<CharTableNodeHandle>();
        let mut plain = CharTable::new(Value::NIL);
        plain.initialize(0, Value::TRUE).unwrap();
        let mut historical = plain.clone();
        let bytes = historical.storage_bytes(true);
        // Even an equal single-character assignment must allocate every level.
        historical.set(65537, Value::TRUE).unwrap();
        let one = child(&historical.root, 1);
        let two = child(&one, 0);
        let three = child(&two, 0);
        for (node, depth, min_char, count) in [
            (&historical.root, 0, 0, 64), (&one, 1, 65536, 16),
            (&two, 2, 65536, 32), (&three, 3, 65536, 128),
        ] {
            assert_eq!((node.depth, node.min_char, node.slots.len()), (depth, min_char, count));
        }
        historical.set(65537, Value::NIL).unwrap();
        historical.set(65537, Value::TRUE).unwrap();
        let again = child(&child(&child(&historical.root, 1), 0), 0);
        assert!(!Arc::ptr_eq(&three, &again), "a write makes its path anew");
        assert_eq!(CharTableNode::get(&three, 65537), Value::TRUE);
        for index in [0, 65535, 65536, 65537, 65663, 131071, CharTable::LEN - 1] {
            assert_eq!(plain.get(index).unwrap(), historical.get(index).unwrap());
        }
        assert!(plain.uniform_print_fields().is_some());
        assert!(historical.uniform_print_fields().is_none());
        assert!(historical.storage_bytes(true) > bytes);
    }

    #[test]
    fn whole_slot_overwrites_detach_but_do_not_mutate_retained_nodes() {
        let mut table = CharTable::new(Value::NIL);
        table.set(65537, Value::TRUE).unwrap();
        let retained = child(&table.root, 1);
        let weak = Arc::downgrade(&retained);
        table.set_range(65536, 131071, Value::NIL).unwrap();
        assert_eq!(table.root.slots[1].get(), Some(Value::NIL));
        assert_eq!(table.get(65537).unwrap(), Value::NIL);
        assert_eq!(CharTableNode::get(&retained, 65537), Value::TRUE);
        assert_eq!(CharTableNode::get(&retained, 65538), Value::NIL);
        // A later write must build a new subtree, never resurrect the detached one.
        table.set(65538, Value::TRUE).unwrap();
        assert!(!Arc::ptr_eq(&retained, &child(&table.root, 1)));
        assert_eq!(CharTableNode::get(&retained, 65538), Value::NIL);
        drop(retained);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn whole_slot_overwrite_destroys_only_covered_history() {
        let mut table = CharTable::new(Value::NIL);
        table.set(1, Value::NIL).unwrap();
        let (one, two) = (child(&table.root, 0), child(&child(&table.root, 0), 0));
        table.set_range(0, 127, Value::NIL).unwrap();
        assert_eq!(child(&child(&table.root, 0), 0).slots[0].get(), Some(Value::NIL), "the block is a value");
        assert!(matches!(two.slots[0], CharTableSlot::Node(_)), "the old node keeps its child");
        table.set_range(0, 4095, Value::NIL).unwrap();
        assert_eq!(child(&table.root, 0).slots[0].get(), Some(Value::NIL));
        assert!(matches!(one.slots[0], CharTableSlot::Node(_)));
        table.set_range(0, 65535, Value::NIL).unwrap();
        assert!(table.uniform_print_fields().is_some());
        table.set(CharTable::LEN - 1, Value::TRUE).unwrap();
        table.set_range(0, CharTable::LEN - 1, Value::NIL).unwrap();
        assert!(table.uniform_print_fields().is_some());
        assert_eq!(table.storage_bytes(true), CharTable::new(Value::NIL).storage_bytes(true));
    }

    /// A copy shares its nodes until either is written: a write to one is
    /// not seen through the other (GNU's copy_char_table copies them).
    #[test]
    fn copies_share_nodes_until_written() {
        let mut original = CharTable::new(Value::NIL);
        original.set(65537, Value::TRUE).unwrap();
        original.set(0x20001, Value::TRUE).unwrap();
        let mut copy = original.clone();
        assert!(Arc::ptr_eq(&original.root, &copy.root));
        copy.set(65537, Value::NIL).unwrap();
        original.set(65538, Value::TRUE).unwrap();
        assert!(!Arc::ptr_eq(&original.root, &copy.root));
        assert_eq!(original.get(65537).unwrap(), Value::TRUE);
        assert_eq!(copy.get(65537).unwrap(), Value::NIL);
        assert_eq!(original.get(65538).unwrap(), Value::TRUE);
        assert_eq!(copy.get(65538).unwrap(), Value::NIL);
        assert!(Arc::ptr_eq(&child(&original.root, 2), &child(&copy.root, 2)), "a slot neither wrote is shared");
        assert!(copy.uniform_print_fields().is_none());
    }

    #[test]
    fn node_visits_deduplicate_shared_identity_per_walk() {
        let mut table = CharTable::new(Value::NIL);
        let shared = CharTableNode::filled(1, 0, Value::TRUE);
        let mut slots = table.root.slots.clone();
        slots[0] = CharTableSlot::Node(Arc::clone(&shared));
        slots[1] = CharTableSlot::Node(Arc::clone(&shared));
        table.root = CharTableNode::made(0, 0, slots);
        let mut count = 0;
        table.collector_visit_values(&mut HashSet::default(), 0, &mut |value| {
            if *value == Value::TRUE { count += 1; }
        });
        assert_eq!(count, 16, "each physical slot is visited once, not each incoming edge");
        let mut seen = HashSet::default();
        collector_visit_node(&table.root, &mut seen, 0, &mut |_| {});
        let mut revisits = 0;
        collector_visit_node(&shared, &mut seen, 0, &mut |_| { revisits += 1; });
        assert_eq!(revisits, 0, "shared collector state also covers a retained handle");
    }

    #[test]
    fn retained_leaf_payload_is_forwarded_by_existing_collector() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        run(&mut vm, "(make-vector 100 nil)");
        run(&mut vm, "(setq ct-leaf (make-char-table nil)) (aset ct-leaf 65537 (list (copy-sequence \"leaf-payload\")))");
        let table_value = vm.var(vm.names["ct-leaf"]);
        let data::Object::CharTable(table) = vm.object(table_value).unwrap() else { panic!() };
        let leaf = child(&child(&child(&table.root, 1), 0), 0);
        let before = CharTableNode::get(&leaf, 65537);
        vm.collect(&mut []);
        let table_value = vm.var(vm.names["ct-leaf"]);
        let data::Object::CharTable(table) = vm.object(table_value).unwrap() else { panic!() };
        let after_leaf = child(&child(&child(&table.root, 1), 0), 0);
        assert!(Arc::ptr_eq(&leaf, &after_leaf), "native identity survives moving GC");
        let after = CharTableNode::get(&leaf, 65537);
        assert_ne!(before, after, "fixture must move the payload");
        assert_eq!(vm.display(after).unwrap(), "(\"leaf-payload\")");
        assert_eq!(table.get(65537).unwrap(), after);
    }

    #[test]
    fn initial_contents_and_default_are_independent_raw_values() {
        let mut table = CharTable::new(Value::NIL);
        table.initialize(0, Value::TRUE).unwrap();
        table.default = Value::NIL;
        assert_eq!(table.get(3).unwrap(), Value::TRUE);
        table.set(3, Value::NIL).unwrap();
        table.default = Value::integer(42).unwrap();
        assert_eq!(CharTableNode::get(&table.root, 3), Value::NIL);
        assert_eq!(table.get(3).unwrap(), table.default);
        assert_eq!(table.get(4).unwrap(), Value::TRUE);
    }

    #[test]
    fn standard_case_table_is_lazy_identity_bearing_ascii_graph() {
        let mut vm = Vm::new();
        assert_eq!(vm.heap_stats().live_objects, 0, "case table must be lazy");
        let metadata = run(&mut vm, "(get 'case-table 'char-table-extra-slots)");
        assert_eq!(vm.display(metadata).unwrap(), "3", "case-table metadata exists before first standard table access");
        let extra = run(&mut vm, "(char-table-extra-slot (make-char-table 'case-table) 2)");
        assert_eq!(extra, Value::NIL);
        let got = vm.eval_source_raw("(let ((d (standard-case-table))) (list (eq d (standard-case-table)) (char-table-subtype d) (get 'case-table 'char-table-extra-slots) (aref d 65) (aref d 127) (aref d 128) (aref (char-table-extra-slot d 0) 97) (aref (char-table-extra-slot d 1) 65) (aref (char-table-extra-slot d 2) 65) (aref (char-table-extra-slot d 2) 97) (eq (char-table-extra-slot (char-table-extra-slot d 1) 2) (char-table-extra-slot d 2))))");
        assert!(got.is_ok(), "standard-case-table must be callable: {got:?}");
        assert_eq!(vm.display(got.unwrap()).unwrap(), "(t case-table 3 97 127 nil 65 97 97 65 t)", "ASCII graph and stable identity");
        // No Lisp binding retains the table: only the native standard root does.
        run(&mut vm, "(aset (standard-case-table) 65 999)");
        vm.collect(&mut []);
        let got = run(&mut vm, "(aref (standard-case-table) 65)");
        assert_eq!(vm.display(got).unwrap(), "999", "native root survives moving GC");
    }

    #[test]
    fn keymap_character_table_inherits_parent() {
        let mut vm = Vm::new();
        let value = run(&mut vm, "(let* ((m (make-keymap)) (p (make-char-table nil))) (set-char-table-range p 65 'foo) (set-char-table-parent (nth 1 m) p) (list (aref (nth 1 m) 65) (lookup-key m [65])))");
        assert_eq!(vm.display(value).unwrap(), "(foo foo)");
    }

    #[test]
    fn parent_and_range_referents_survive_moving_collection() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        assert_eq!(vm.heap_stats().live_objects, 0, "character tables must not allocate at startup");
        run(&mut vm, "(make-vector 100 nil)");
        run(&mut vm, "(setq ct-chain (make-char-table nil)) (set-char-table-parent ct-chain (make-char-table nil)) (set-char-table-range (char-table-parent ct-chain) '(128 . 4194303) (list (copy-sequence \"range-payload\")))");
        let before = vm.var(vm.names["ct-chain"]);
        vm.collect(&mut []);
        let after = vm.var(vm.names["ct-chain"]);
        assert_ne!(before, after, "fixture must move the rooted child");
        let value = run(&mut vm, "(aref ct-chain 128512)");
        assert_eq!(vm.display(value).unwrap(), "(\"range-payload\")");
    }

    #[test]
    fn interval_overwrites_match_dense_reference() {
        let mut table = CharTable::new(Value::NIL);
        let mut expected = [Value::NIL; 256];
        for step in 0..256usize {
            let start = (step * 97) % 256;
            let end = (start + step % 31).min(255);
            let value = Value::integer((step % 5) as i64).unwrap();
            table.set_range(start, end, value).unwrap();
            expected[start..=end].fill(value);
            for (i, &want) in expected.iter().enumerate() { assert_eq!(table.get(i).unwrap(), want); }
        }
    }

    #[test]
    fn broad_ranges_remain_compressed() {
        let mut vm = Vm::new();
        let result = vm.eval_source_raw("(setq ct-wide (make-char-table nil 'init)) (set-char-table-range ct-wide '(128 . 4194303) 'wide)");
        assert!(result.is_ok(), "set-char-table-range must be callable: {result:?}");
        let data::Object::CharTable(table) = vm.object(vm.var(vm.names["ct-wide"])).unwrap() else { panic!() };
        assert!(table.storage_bytes(true) < 4096, "a broad range must remain compressed");
        eprintln!("compressed 128..4194303: {} bytes", table.storage_bytes(true));
        let value = run(&mut vm, "(list (aref ct-wide 127) (aref ct-wide 128) (aref ct-wide 128512) (aref ct-wide 4194303))");
        assert_eq!(vm.display(value).unwrap(), "(init wide wide wide)");
    }

    #[test]
    fn ranges_and_parent_fallback() {
        let mut vm = Vm::new();
        let result = vm.eval_source_raw("(let ((p (make-char-table nil 'parent)) (c (make-char-table nil 'init))) (set-char-table-parent c p) (set-char-table-range c '(65 . 90) 'range) (set-char-table-range c nil 'fallback) (aset c 66 nil) (list (aref c 65) (aref c 66) (aref c 91) (progn (set-char-table-range c t nil) (set-char-table-range c nil nil) (aref c 128512))))");
        assert!(result.is_ok(), "range and parent primitives must be callable: {result:?}");
        assert_eq!(vm.display(result.unwrap()).unwrap(), "(range fallback init parent)");
    }

    #[test]
    fn extra_slots_move_and_reclaim_without_retention() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        // Startup allocation counts are guarded by the existing GC suites.
        run(&mut vm, "(put 'ct-purpose 'char-table-extra-slots 3)");
        // Dead prefix ensures both the table and its sole-owned referent move.
        run(&mut vm, "(make-vector 100 nil)");
        run(&mut vm, "(setq ct-root (make-char-table 'ct-purpose)) (set-char-table-extra-slot ct-root 1 (list (copy-sequence \"payload\") 42))");
        let table_before = vm.var(vm.names["ct-root"]);
        let data::Object::CharTable(table) = vm.object(table_before).unwrap() else { panic!() };
        let payload_before = table.extras[1];
        let collections = vm.heap_stats().collections;
        vm.collect(&mut []);
        assert!(vm.heap_stats().collections > collections);
        let table_after = vm.var(vm.names["ct-root"]);
        let data::Object::CharTable(table) = vm.object(table_after).unwrap() else { panic!() };
        let payload_after = table.extras[1];
        assert_ne!(table_before, table_after, "fixture must move table");
        assert_ne!(payload_before, payload_after, "fixture must move slot referent");
        assert_eq!(vm.display(payload_after).unwrap(), "(\"payload\" 42)");
        let source = "(setq ct-root (make-char-table 'ct-purpose)) (set-char-table-extra-slot ct-root 1 (list (make-vector 17 nil) (copy-sequence \"payload\"))) (set-char-table-extra-slot ct-root 2 ct-root) (setq ct-root nil)";
        // Warm precisely the same source/symbols before taking a baseline.
        run(&mut vm, source);
        vm.collect(&mut []);
        let baseline = vm.heap_stats();
        for _ in 0..32 {
            run(&mut vm, source);
            vm.collect(&mut []);
            let now = vm.heap_stats();
            assert_eq!((now.live_objects, now.live_bytes), (baseline.live_objects, baseline.live_bytes));
        }
        eprintln!("extra-slot retention: objects={} bytes={} across 32 cycles", baseline.live_objects, baseline.live_bytes);
    }

    #[test]
    fn extra_slot_storage_bytes_include_payload() {
        let mut table = CharTable::new(Value::NIL);
        let empty = table.storage_bytes(false);
        table.initialize(10, Value::TRUE).unwrap();
        assert_eq!(table.storage_bytes(false) - empty, 10 * size_of::<Value>());
        assert!(table.storage_bytes(true) >= table.storage_bytes(false));
    }

    #[test]
    fn constructor_nil_entries_fall_back_to_init() {
        let mut vm = Vm::new();
        let v = run(&mut vm, "(let ((ct (make-char-table nil 'initial))) (aset ct 65 nil) (list (aref ct 65) (aref ct 66)))");
        assert_eq!(vm.display(v).unwrap(), "(initial initial)");
    }

    #[test]
    fn extra_slots_construct_read_write_and_shallow_copy() {
        let mut vm = Vm::new();
        let value = vm.eval_source_raw("(progn (put 'ct-purpose 'char-table-extra-slots 3) (let* ((ct (make-char-table 'ct-purpose 'init)) (payload (list 42)) (copy nil)) (set-char-table-extra-slot ct 1 payload) (setq copy (copy-sequence ct)) (set-char-table-extra-slot copy 0 'changed) (list (char-table-subtype ct) (aref ct 65) (char-table-extra-slot ct 0) (char-table-extra-slot copy 0) (eq payload (char-table-extra-slot copy 1)) (char-table-extra-slot ct 2))))").unwrap();
        assert_eq!(vm.display(value).unwrap(), "(ct-purpose init init changed t init)");
    }
}


impl Vm {
    /// Entry I to write as the char table it is: every write to a table
    /// this VM made goes through here or `char_table_mut`, and is counted.
    pub(crate) fn char_table_at_mut(&mut self, i: usize) -> Option<&mut CharTable> {
        self.char_table_writes += 1;
        match self.objects.entry_mut(i) {
            data::Object::CharTable(table) => Some(table),
            _ => None,
        }
    }
    /// `char_table_at_mut` of the char table TABLE names.
    pub(crate) fn char_table_mut(&mut self, table: Value) -> Result<&mut CharTable> {
        let i = self.writable_object(table)?;
        self.char_table_at_mut(i).ok_or_else(|| "char-table required".into())
    }
    /// What `char_table_writes` stands at.
    pub(crate) fn char_table_writes(&self) -> u64 {
        self.char_table_writes
    }
    pub(super) fn initialize_case_table_slot(&mut self, name: &str, slot: usize) {
        // The syms_of_* Fput (PURPOSE, Qchar_table_extra_slots, N) calls
        // (casetab.c, coding.c, character.c, xdisp.c).
        let Some(count) = (match name {
            "case-table" => Some(3),
            "translation-table" => Some(2),
            "char-script-table" | "glyphless-char-display" => Some(1),
            _ => None,
        }) else { return; };
        // Realize GNU's predefined plist on first symbol access, not Vm::new.
        let property = self.intern("char-table-extra-slots");
        let tail = self.alloc_cons(Value::integer(count).unwrap(), Value::NIL);
        let plist = self.alloc_cons(property, tail);
        self.slots[slot].plist = plist;
    }

    /// GNU UNIPROP_TABLE_P: purpose `char-code-property-table', 5 extras.
    pub(crate) fn is_uniprop_table(&self, t: &CharTable) -> bool {
        // The extras first: a name lookup on every read cost more than the read.
        t.extras.len() == 5 && self.names.get("char-code-property-table")
            .is_some_and(|&slot| t.purpose == Value::reference(slot + 1, 7))
    }

    /// The codes of VALUE when it is a compressed uniprop block
    /// (GNU UNIPROP_COMPRESSED_FORM_P: a string starting with 1 or 2).
    pub(crate) fn uniprop_compressed(&self, value: Value) -> Option<Vec<u32>> {
        let codes: Vec<u32> = self.str_view(value)?.chars().collect();
        matches!(codes.first(), Some(1 | 2)).then_some(codes)
    }

    /// TABLE's own value for INDEX, its default for nil, never its parent's
    /// (char_table_ref_simple).
    pub(crate) fn char_table_own(&self, table: Value, index: usize) -> Result<Value> {
        let data::Object::CharTable(t) = self.object(table)? else { return Err("char-table required".into()); };
        let mut value = t.get(index)?;
        // GNU sub_char_table_ref uncompresses the block in place; reading
        // it without storing keeps this lookup read-only.
        if self.is_uniprop_table(t) {
            if let Some(codes) = self.uniprop_compressed(value) {
                value = uniprop_block(&codes)?[index % 128];
                if value == Value::NIL { value = t.default; }
            }
        }
        Ok(value)
    }

    /// TABLE's serial, which no other table has had (0 for a value that is
    /// not a char table).
    pub(crate) fn char_table_serial(&self, table: Value) -> u64 {
        match self.object_if(table) {
            Some(data::Object::CharTable(t)) => t.serial,
            _ => 0,
        }
    }

    /// TABLE's own runs of one value, in character order, each slot of the
    /// table once: char_table_ref_and_range walked over the characters.
    /// TABLE's version with its parents': a key any write to one of them
    /// renews, and a new parent too.
    pub(crate) fn char_table_versions(&self, mut table: Value) -> u64 {
        let mut key = 0u64;
        // A literal's parents may cycle: no chain is near this long.
        for _ in 0..1024 {
            let Some(data::Object::CharTable(t)) = self.object_if(table) else { break };
            key = (key.rotate_left(23) ^ t.serial).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ t.edits.get();
            table = t.parent;
        }
        key
    }

    pub(crate) fn char_table_edits(&self, table: Value) -> Result<u64> {
        match self.object(table)? {
            data::Object::CharTable(t) => Ok(t.edits.get()),
            _ => Err("char-table required".into()),
        }
    }

    pub(crate) fn char_table_runs(&self, table: Value) -> Result<Vec<(u32, u32, Value)>> {
        let data::Object::CharTable(t) = self.object(table)? else { return Err("char-table required".into()) };
        let (mut runs, mut at): (Vec<(u32, u32, Value)>, usize) = (Vec::new(), 0);
        while at <= crate::lstring::MAX_CHAR as usize {
            let (value, _, to) = t.span(at)?;
            match runs.last_mut() {
                Some(run) if run.2 == value => run.1 = to as u32,
                _ => runs.push((at as u32, to as u32, value)),
            }
            at = to + 1;
        }
        Ok(runs)
    }

    pub(crate) fn char_table_get(&self, mut table: Value, index: usize) -> Result<Value> {
        loop {
            let value = self.char_table_own(table, index)?;
            let data::Object::CharTable(t) = self.object(table)? else { unreachable!("checked char-table") };
            if value != Value::NIL || !matches!(self.object_if(t.parent), Some(data::Object::CharTable(_))) { return Ok(value); }
            table = t.parent;
        }
    }
}

/// GNU uniprop_table_uncompress: the 128 values of a compressed block, whose
/// CODES start with 1 (simple: start index, then values, 0 meaning nil) or
/// 2 (run-length: each value optionally followed by 128 + count).
pub(crate) fn uniprop_block(codes: &[u32]) -> Result<Vec<Value>> {
    let mut values = vec![Value::NIL; 128];
    let mut chars = codes[1..].iter().copied().peekable();
    if codes[0] == 1 {
        let start = chars.next().ok_or("incomplete Unicode property block")? as usize;
        for (index, code) in (start..128).zip(chars) {
            values[index] = if code == 0 { Value::NIL } else { Value::integer(i64::from(code)).unwrap() };
        }
    } else {
        let mut index = 0;
        while let Some(code) = chars.next() {
            let count = if chars.peek().is_some_and(|&next| next >= 128) { chars.next().unwrap() as usize - 128 } else { 1 };
            if index + count > 128 { return Err("Unicode property block exceeds 128 characters".into()); }
            values[index..index + count].fill(Value::integer(i64::from(code)).unwrap());
            index += count;
        }
    }
    Ok(values)
}

/// Cloning a handle retains native storage after its parent slot is replaced.
/// A detached handle's Lisp payloads must also be rooted and forwarded through
/// `collector_visit_node`; an Arc alone is not a Lisp GC root.
/// A node, shared by every table version and copy that holds it. Nodes are
/// immutable: a write makes new nodes along its path from the root
/// (`CharTableNode::set_range`) and the table takes the new root, so a read
/// takes no lock, and a table's root names what it holds.
pub(super) type CharTableNodeHandle = Arc<CharTableNode>;

/// A Value in a node or a table's ASCII slot. Fixed when the node is made:
/// only a moving collection rewrites one, in place, to where its object
/// went (`collector_visit_node`).
#[derive(romacs_snapshot::Snapshot)]
pub(super) struct NodeValue(std::sync::atomic::AtomicU64);

impl NodeValue {
    fn new(value: Value) -> Self {
        Self(std::sync::atomic::AtomicU64::new(value.0))
    }
    #[inline]
    pub(super) fn get(&self) -> Value {
        Value(self.0.load(std::sync::atomic::Ordering::Relaxed))
    }
    /// The collector's visit of the Value: VISIT may rewrite it.
    fn visit(&self, visit: &mut impl FnMut(&mut Value)) {
        let mut value = self.get();
        visit(&mut value);
        if value != self.get() {
            self.0.store(value.0, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[derive(romacs_snapshot::Snapshot)]
pub(super) enum CharTableSlot {
    Value(NodeValue),
    Node(CharTableNodeHandle),
}

impl Clone for CharTableSlot {
    fn clone(&self) -> Self {
        match self {
            Self::Value(value) => Self::value(value.get()),
            Self::Node(node) => Self::Node(Arc::clone(node)),
        }
    }
}

impl CharTableSlot {
    pub(super) fn value(value: Value) -> Self {
        Self::Value(NodeValue::new(value))
    }
    /// The Value, when the slot holds no node.
    #[inline]
    pub(super) fn get(&self) -> Option<Value> {
        match self {
            Self::Value(value) => Some(value.get()),
            Self::Node(_) => None,
        }
    }
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Value(a), Self::Value(b)) => a.get() == b.get(),
            (Self::Node(a), Self::Node(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

#[derive(romacs_snapshot::Snapshot)]
pub(super) struct CharTableNode {
    depth: usize,
    min_char: usize,
    slots: Vec<CharTableSlot>,
    /// The collections' epoch (`crate::epoch`) when it was made: a minor
    /// collection reads the nodes made since the last collection and passes
    /// over the rest, whatever table, sub table or cursor it reached them
    /// through. It has no default, so a node cannot be built without one.
    stamp: u64,
    /// Whether no slot holds a node, whatever its depth says (a literal
    /// may put one anywhere): a minor passes over such a node unread when
    /// it is old. Like the stamp, it has no default.
    leaf: bool,
}

impl CharTableNode {
    pub(super) const WIDTHS: [usize; 4] = [65536, 4096, 128, 1];
    pub(super) const SIZES: [usize; 4] = [64, 16, 32, 128];

    /// A node of SLOTS, made now.
    pub(super) fn made(depth: usize, min_char: usize, slots: Vec<CharTableSlot>) -> CharTableNodeHandle {
        let leaf = slots.iter().all(|slot| matches!(slot, CharTableSlot::Value(_)));
        Arc::new(Self { depth, min_char, slots, stamp: born(), leaf })
    }

    fn filled(depth: usize, min_char: usize, value: Value) -> CharTableNodeHandle {
        Self::made(depth, min_char, vec![CharTableSlot::value(value); Self::SIZES[depth]])
    }

    pub(super) fn depth(&self) -> usize {
        self.depth
    }
    pub(super) fn min_char(&self) -> usize {
        self.min_char
    }
    pub(super) fn slots(&self) -> &[CharTableSlot] {
        &self.slots
    }

    #[cfg(test)]
    pub(super) fn get(handle: &CharTableNodeHandle, index: usize) -> Value {
        Self::checked_span(handle, index).expect("valid native character table").0
    }

    /// INDEX's value under HANDLE and the inclusive range of its slot,
    /// checking each node's geometry as it is read (a literal's may be wrong).
    #[inline]
    pub(super) fn checked_span(handle: &CharTableNodeHandle, index: usize) -> Result<(Value, usize, usize)> {
        const GEOMETRY: &str = "invalid sub-char-table geometry";
        let mut node: &Self = handle;
        let mut expect: Option<(usize, usize)> = None;
        loop {
            if expect.is_some_and(|(depth, min_char)| node.depth != depth || node.min_char != min_char) {
                return Err(GEOMETRY.into());
            }
            let offset = index.checked_sub(node.min_char).ok_or(GEOMETRY)?;
            let width = *Self::WIDTHS.get(node.depth).ok_or(GEOMETRY)?;
            let slot_index = offset / width;
            let from = node.min_char + slot_index * width;
            match node.slots.get(slot_index).ok_or(GEOMETRY)? {
                CharTableSlot::Value(value) => return Ok((value.get(), from, from + width - 1)),
                CharTableSlot::Node(_) if node.depth == 3 => return Err(GEOMETRY.into()),
                CharTableSlot::Node(next) => {
                    expect = Some((node.depth + 1, from));
                    node = next;
                }
            }
        }
    }

    pub(super) fn validate_node(node: &Self, depth: usize, min_char: usize) -> Result<()> {
        if depth > 3 || node.depth != depth || node.min_char != min_char || node.slots.len() != Self::SIZES[depth] {
            return Err("invalid sub-char-table geometry".into());
        }
        Ok(())
    }
    pub(super) fn validate_traversal(node: &Self, depth: usize, min_char: usize) -> Result<()> {
        Self::validate_node(node, depth, min_char)?;
        for (i, slot) in node.slots.iter().enumerate() {
            if let CharTableSlot::Node(child) = slot {
                if depth == 3 { return Err("invalid sub-char-table geometry".into()); }
                Self::validate_traversal(child, depth + 1, min_char + i * Self::WIDTHS[depth])?;
            }
        }
        Ok(())
    }

    /// Whether a write of FROM..=TO finds the geometry it expects in the
    /// nodes it only partly covers, the ones it copies.
    fn validate_geometry(&self, depth: usize, min_char: usize, from: usize, to: usize) -> Result<()> {
        if self.depth != depth || self.min_char != min_char { return Err("invalid sub-char-table geometry".into()); }
        let width = Self::WIDTHS[depth];
        let slot_of = |c: usize| c.checked_sub(min_char).map(|offset| offset / width).filter(|&i| i < self.slots.len());
        let (first, last) = (slot_of(from), slot_of(to));
        for i in [first, if last == first { None } else { last }].into_iter().flatten() {
            let CharTableSlot::Node(child) = &self.slots[i] else { continue };
            let start = min_char + i * width;
            if from <= start && start + width - 1 <= to { continue; }
            if depth == 3 { return Err("invalid sub-char-table geometry".into()); }
            child.validate_geometry(depth + 1, start, from, to)?;
        }
        Ok(())
    }

    /// A copy of this node with FROM..=TO as VALUE: slots the range covers
    /// whole take VALUE, a slot it covers in part a new child, made from the
    /// old one or, for a Value, from a node of it. Nodes it does not reach
    /// are shared. A single character's write makes every level down to
    /// depth three, even when its value is the old one (GNU char_table_set).
    fn set_range(&self, from: usize, to: usize, value: &CharTableSlot) -> CharTableNodeHandle {
        let (depth, width) = (self.depth, Self::WIDTHS[self.depth]);
        let mut slots = self.slots.clone();
        let first = (from.max(self.min_char) - self.min_char) / width;
        for (i, slot) in slots.iter_mut().enumerate().skip(first) {
            let start = self.min_char + i * width;
            if start > to { break; }
            *slot = if from <= start && start + width - 1 <= to {
                value.clone()
            } else {
                let child = match &*slot {
                    CharTableSlot::Node(child) => Arc::clone(child),
                    CharTableSlot::Value(old) => Self::filled(depth + 1, start, old.get()),
                };
                CharTableSlot::Node(child.set_range(from, to, value))
            };
        }
        Self::made(depth, self.min_char, slots)
    }

    /// HANDLE with FROM..=TO as VALUE: written in place down the path while
    /// no one else holds its nodes (each restamped, so a minor reads it),
    /// copied from the first node that is shared. Only the table's own
    /// `&mut`, through its entry, reaches here, so the write marks it.
    fn write_range(handle: &mut CharTableNodeHandle, from: usize, to: usize, value: &CharTableSlot) {
        match Arc::get_mut(handle) {
            Some(node) => node.set_range_in_place(from, to, value),
            None => *handle = handle.set_range(from, to, value),
        }
    }
    /// `write_range` of the one character C: the path's geometry checked
    /// node by node as it goes down (GNU char_table_set), a shared node's
    /// before it is copied.
    fn write_char(handle: &mut CharTableNodeHandle, depth: usize, min_char: usize, c: usize, value: &CharTableSlot) -> Result<()> {
        let Some(node) = Arc::get_mut(handle) else {
            handle.validate_geometry(depth, min_char, c, c)?;
            *handle = handle.set_range(c, c, value);
            return Ok(());
        };
        let width = Self::WIDTHS[depth];
        let i = (c - min_char) / width;
        if node.depth != depth || node.min_char != min_char || i >= node.slots.len() {
            return Err("invalid sub-char-table geometry".into());
        }
        node.stamp = born();
        let slot = &mut node.slots[i];
        if depth == 3 {
            node.leaf &= matches!(value, CharTableSlot::Value(_));
            *slot = value.clone();
        } else if let CharTableSlot::Node(child) = slot {
            return Self::write_char(child, depth + 1, min_char + i * width, c, value);
        } else {
            let old = slot.get().expect("a value slot");
            let mut child = Self::filled(depth + 1, min_char + i * width, old);
            Self::write_char(&mut child, depth + 1, min_char + i * width, c, value)?;
            *slot = CharTableSlot::Node(child);
            node.leaf = false;
        }
        Ok(())
    }
    /// `write_char` of the ASCII character C, when the path down slot 0 is
    /// the table's alone and whole and ASCII, the table's ASCII slot, is
    /// its leaf: written in the leaf. Whether it was; when not, nothing is
    /// written.
    fn write_ascii(handle: &mut CharTableNodeHandle, ascii: &mut CharTableSlot, c: usize, value: &CharTableSlot) -> bool {
        let mut handle = handle;
        for depth in 0..3 {
            let Some(node) = Arc::get_mut(handle) else { return false };
            if node.depth != depth || node.min_char != 0 { return false; }
            let CharTableSlot::Node(child) = &mut node.slots[0] else { return false };
            handle = child;
        }
        if !matches!(ascii, CharTableSlot::Node(node) if Arc::ptr_eq(node, handle)) { return false; }
        *ascii = CharTableSlot::value(Value::NIL);
        let written = match Arc::get_mut(handle) {
            Some(leaf) if leaf.depth == 3 && leaf.min_char == 0 && c < leaf.slots.len() => {
                leaf.stamp = born();
                leaf.leaf &= matches!(value, CharTableSlot::Value(_));
                leaf.slots[c] = value.clone();
                true
            }
            _ => false,
        };
        *ascii = CharTableSlot::Node(Arc::clone(handle));
        written
    }
    fn set_range_in_place(&mut self, from: usize, to: usize, value: &CharTableSlot) {
        let (depth, width, min_char) = (self.depth, Self::WIDTHS[self.depth], self.min_char);
        self.stamp = born();
        let first = (from.max(min_char) - min_char) / width;
        for (i, slot) in self.slots.iter_mut().enumerate().skip(first) {
            let start = min_char + i * width;
            if start > to { break; }
            if from <= start && start + width - 1 <= to {
                *slot = value.clone();
            } else if let CharTableSlot::Node(child) = slot {
                Self::write_range(child, from, to, value);
            } else {
                let old = slot.get().expect("a value slot");
                let mut child = Self::filled(depth + 1, start, old);
                Self::write_range(&mut child, from, to, value);
                *slot = CharTableSlot::Node(child);
            }
            self.leaf &= matches!(slot, CharTableSlot::Value(_));
        }
    }

    pub(super) fn storage_bytes(handle: &CharTableNodeHandle, capacity: bool, seen: &mut HashSet<usize>) -> usize {
        if !seen.insert(char_table_node_id(handle)) { return 0; }
        2 * size_of::<usize>() + size_of::<Self>()
            + if capacity { handle.slots.capacity() } else { handle.slots.len() } * size_of::<CharTableSlot>()
            + handle.slots.iter().map(|slot| match slot {
                CharTableSlot::Value(_) => 0,
                CharTableSlot::Node(child) => Self::storage_bytes(child, capacity, seen),
            }).sum::<usize>()
    }
}

/// Identity stays valid while a handle is retained, including across Lisp GC.
pub(super) fn char_table_node_id(node: &CharTableNodeHandle) -> usize {
    Arc::as_ptr(node) as usize
}

/// chartab.c Foptimize_char_table of ROOT: a new root, every sub-table whose
/// slots are all values SAME as the first collapsed to that value, children
/// first.
pub(super) fn optimize<E>(root: &CharTableNode, same: &mut impl FnMut(Value, Value) -> std::result::Result<bool, E>) -> std::result::Result<CharTableNodeHandle, E> {
    let mut slots = root.slots.clone();
    for slot in &mut slots {
        if let CharTableSlot::Node(child) = slot {
            *slot = optimize_node(&Arc::clone(child), same)?;
        }
    }
    Ok(CharTableNode::made(root.depth, root.min_char, slots))
}

fn optimize_node<E>(node: &CharTableNode, same: &mut impl FnMut(Value, Value) -> std::result::Result<bool, E>) -> std::result::Result<CharTableSlot, E> {
    let optimized = optimize(node, same)?;
    let Some(first) = optimized.slots[0].get() else { return Ok(CharTableSlot::Node(optimized)) };
    for slot in &optimized.slots[1..] {
        match slot.get() {
            Some(this) if same(this, first)? => {}
            _ => return Ok(CharTableSlot::Node(optimized)),
        }
    }
    Ok(CharTableSlot::value(first))
}

/// A table's write, for the tests to count.
#[inline]
fn wrote() {
    #[cfg(test)]
    tests::WROTE.with(|n| n.set(n.get() + 1));
}

/// A read of one character that descended a table's nodes.
#[inline]
fn read() {
    #[cfg(test)]
    tests::READS.with(|n| n.set(n.get() + 1));
}
/// A read of a row of characters (`flat`).
#[inline]
fn row_read() {
    #[cfg(test)]
    tests::ROW_READS.with(|n| n.set(n.get() + 1));
}
#[cfg(test)]
pub(crate) fn reads() -> [usize; 2] {
    [&tests::READS, &tests::ROW_READS].map(|count| count.with(std::cell::Cell::get))
}
#[cfg(test)]
pub(crate) fn writes_here() -> usize {
    tests::WROTE.with(std::cell::Cell::get)
}

use crate::epoch::born;

/// The next table serial: one per table made, copied or read, never handed
/// out twice in a process or across the world image it restores.
static SERIALS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
fn fresh_serial() -> u64 {
    SERIALS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}
/// The next table serial, as a world image records it.
pub(crate) fn image_serials() -> u64 {
    SERIALS.load(std::sync::atomic::Ordering::Relaxed)
}
/// Continue a restored world's SERIALS: a table in it keeps its serial.
pub(crate) fn restore_serials(serials: u64) {
    SERIALS.fetch_max(serials, std::sync::atomic::Ordering::Relaxed);
}

/// The collector's own visit of HANDLE's Values, which forwarding rewrites in
/// place (`tests/no_remote_references.rs` keeps it there). `map_entries` and
/// `entry_values` walk in its order. Callers may share SEEN across table and
/// cursor roots during a collection, so a node is visited once.
/// With SINCE not 0, a minor collection's visit: the Values of the nodes
/// made at or after it. A node older than that holds none younger, nor do
/// its children, which are older still; an old node that is not a leaf is
/// still descended, as a literal's sub-tables may be younger than nothing
/// the stamps can show.
pub(super) fn collector_visit_node(
    handle: &CharTableNodeHandle,
    seen: &mut HashSet<usize>,
    since: u64,
    visit: &mut impl FnMut(&mut Value),
) {
    if !seen.insert(char_table_node_id(handle)) { return; }
    let written = handle.stamp >= since;
    if !written && handle.leaf { return; }
    for slot in &handle.slots {
        match slot {
            CharTableSlot::Value(value) => if written { value.visit(visit) },
            CharTableSlot::Node(child) => collector_visit_node(child, seen, since, visit),
        }
    }
}

/// HANDLE with every Value through MAP, once a node: a node met again,
/// shared within the table, is its first copy again (MADE).
fn map_node(handle: &CharTableNodeHandle, made: &mut HashMap<usize, CharTableNodeHandle>, map: &mut impl FnMut(&mut Value)) -> CharTableNodeHandle {
    if let Some(copy) = made.get(&char_table_node_id(handle)) { return Arc::clone(copy); }
    let slots = handle.slots.iter().map(|slot| match slot {
        CharTableSlot::Value(value) => {
            let mut new = value.get();
            map(&mut new);
            CharTableSlot::value(new)
        }
        CharTableSlot::Node(child) => CharTableSlot::Node(map_node(child, made, map)),
    }).collect();
    let copy = CharTableNode::made(handle.depth, handle.min_char, slots);
    made.insert(char_table_node_id(handle), Arc::clone(&copy));
    copy
}

/// INDEX's value in the table of ROOT, ASCII and DEFAULT (the default for
/// nil) and the inclusive character range of its slot.
#[inline]
fn span(root: &CharTableNodeHandle, ascii: &CharTableSlot, default: Value, index: usize) -> Result<(Value, usize, usize)> {
    read();
    if index >= CharTable::LEN { return Err("index out of range".into()); }
    let (value, from, to) = match ascii {
        _ if index >= 128 => {
            let (value, from, to) = CharTableNode::checked_span(root, index)?;
            (value, from.max(128), to)
        }
        CharTableSlot::Value(value) => (value.get(), 0, 127),
        CharTableSlot::Node(node) => {
            if node.depth != 3 || node.min_char != 0 { return Err("invalid ASCII sub-char-table".into()); }
            match node.slots.get(index) {
                Some(CharTableSlot::Value(value)) => (value.get(), index, index),
                _ => return Err("invalid ASCII sub-char-table".into()),
            }
        }
    };
    Ok((if value == Value::NIL { default } else { value }, from, to))
}

/// A char-table's own values, read without the VM, for the length of one
/// scan: its nodes are shared, not copied.  `WidthRule` reads
/// `char-width-table` through these, its parents' after it.
#[derive(Clone)]
pub(crate) struct CharTableView {
    root: CharTableNodeHandle,
    ascii: CharTableSlot,
    default: Value,
}

impl CharTableView {
    /// INDEX's value, the default for nil (nil out of range).
    pub(crate) fn get(&self, index: usize) -> Value {
        span(&self.root, &self.ascii, self.default, index).map_or(Value::NIL, |(value, ..)| value)
    }
}

/// A table's count of its writes, shared with its views (`flat`), which
/// read it to know the version they hold is still the table's.
#[derive(Default, romacs_snapshot::Snapshot)]
pub(super) struct Version(Arc<std::sync::atomic::AtomicU64>);

impl Version {
    #[inline]
    pub(super) fn get(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Only the table writes it, on its VM's thread: no read-modify-write.
    fn bump(&self) {
        self.0.store(self.get() + 1, std::sync::atomic::Ordering::Relaxed);
    }
    pub(super) fn share(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

#[derive(romacs_snapshot::Snapshot)]
pub(super) struct CharTable {
    purpose: Value,
    /// What the table holds, a version of it: a write makes a new root.
    root: CharTableNodeHandle,
    ascii: CharTableSlot,
    default: Value,
    parent: Value,
    extras: Vec<Value>,
    /// Counts the writes to its characters, default, parent and extra slots:
    /// the table's version, for what is derived from it. Its views hold it
    /// too (`flat`), to see a write with one load and no lookup of the
    /// table; only the table writes it.
    edits: Version,
    /// This table among all others, made, copied or read (`fresh_serial`):
    /// what derived data keys on, since an address may be reused or moved.
    serial: u64,
}

impl CharTable {
    /// Whether no character has a value, as a new table's: read without
    /// walking any subdivision, which a table with values has.
    pub(crate) fn is_empty(&self) -> bool {
        let nil = |slot: &CharTableSlot| slot.get() == Some(Value::NIL);
        self.default == Value::NIL && self.parent == Value::NIL && self.root.slots.iter().all(nil)
    }
}

/// A copy shares the nodes: a write to either makes its own path. Its
/// ASCII slot is read from the root, as copy_char_table's.
impl Clone for CharTable {
    fn clone(&self) -> Self {
        Self {
            purpose: self.purpose,
            root: Arc::clone(&self.root),
            ascii: Self::ascii_from_root(&self.root),
            default: self.default,
            parent: self.parent,
            extras: self.extras.clone(),
            edits: Version::default(),
            serial: fresh_serial(),
        }
    }
}

impl CharTable {
    pub const LEN: usize = 0x400000;
    pub(super) fn ascii_from_root(root: &CharTableNodeHandle) -> CharTableSlot {
        Self::root_ascii(root).clone()
    }
    fn root_ascii(root: &CharTableNodeHandle) -> &CharTableSlot {
        let mut slot = &root.slots[0];
        for _ in 0..2 {
            match slot {
                CharTableSlot::Value(_) => break,
                CharTableSlot::Node(node) => slot = &node.slots[0],
            }
        }
        slot
    }
    pub(super) fn print_slots(&self) -> Vec<CharTableSlot> {
        let mut slots = vec![CharTableSlot::value(self.default), CharTableSlot::value(self.parent),
            CharTableSlot::value(self.purpose), self.ascii.clone()];
        slots.extend(self.root.slots.iter().cloned());
        slots.extend(self.extras.iter().copied().map(CharTableSlot::value));
        slots
    }
    /// A new table sharing OTHER's nodes, as `copy-sequence` makes one.
    #[cfg(test)]
    pub(super) fn sharing_nodes_of(other: &Self) -> Self {
        Self { root: Arc::clone(&other.root), ascii: other.ascii.clone(), ..Self::new(Value::NIL) }
    }
    pub(super) fn root(&self) -> &CharTableNodeHandle {
        &self.root
    }
    pub(super) fn default(&self) -> Value {
        self.default
    }
    pub(super) fn parent(&self) -> Value {
        self.parent
    }
    /// This table among all others, and how often it was written.
    pub(super) fn edits(&self) -> (u64, u64) {
        (self.serial, self.edits.get())
    }
    /// The table's identity: never another table's, its copies' included.
    pub(super) fn serial(&self) -> u64 {
        self.serial
    }
    pub(super) fn purpose(&self) -> Value {
        self.purpose
    }
    pub(super) fn extras(&self) -> &[Value] {
        &self.extras
    }
    /// Every write passes here: a new version.
    fn touched(&mut self) {
        wrote();
        self.edits.bump();
    }
    /// ROOT as the table's contents, and its ASCII slot read from it.
    fn replace_root(&mut self, root: CharTableNodeHandle) {
        self.root = root;
        self.reset_ascii();
    }
    /// Extra slot I, which must exist, as VALUE.
    pub(super) fn set_extra(&mut self, i: usize, value: Value) {
        self.touched();
        self.extras[i] = value;
    }
    /// Every extra slot, as VALUES, one each.
    pub(super) fn set_extras(&mut self, values: &[Value]) {
        self.touched();
        self.extras.copy_from_slice(values);
    }
    pub fn new(purpose: Value) -> Self {
        Self { purpose, root: CharTableNode::filled(0, 0, Value::NIL), ascii: CharTableSlot::value(Value::NIL), default: Value::NIL, parent: Value::NIL, extras: vec![], edits: Version::default(), serial: fresh_serial() }
    }
    pub fn initialize(&mut self, count: usize, init: Value) -> Result<()> {
        self.extras.try_reserve_exact(count).map_err(|_| "Memory exhausted".to_owned())?;
        self.extras.resize(count, init);
        self.set_default(init);
        self.fill(&CharTableSlot::value(init));
        Ok(())
    }
    /// Raw fields for the uniform-table printer. A retained child is not uniform
    /// structurally, even if all of its leaves contain the same value.
    #[cfg(test)]
    pub fn uniform_print_fields(&self) -> Option<Vec<Value>> {
        let content = self.root.slots[0].get()?;
        if !self.root.slots.iter().all(|slot| slot.get() == Some(content)) { return None; }
        let mut fields = Vec::with_capacity(68 + self.extras.len());
        fields.extend([self.default, self.parent, self.purpose, self.ascii.get()?]);
        fields.extend(std::iter::repeat_n(content, 64));
        fields.extend(self.extras.iter().copied());
        Some(fields)
    }
    pub(super) fn validate_mapping(&self) -> Result<()> {
        CharTableNode::validate_traversal(&self.root, 0, 0)?;
        if !self.ascii.same(&Self::ascii_from_root(&self.root)) {
            return Err("mapping independent ASCII slot is not supported".into());
        }
        Ok(())
    }
    pub fn get(&self, index: usize) -> Result<Value> {
        self.span(index).map(|(value, ..)| value)
    }
    /// No character has a value of its own, nor a default.
    pub(crate) fn all_nil(&self) -> bool {
        fn nil(slot: &CharTableSlot) -> bool {
            match slot {
                CharTableSlot::Value(value) => value.get() == Value::NIL,
                CharTableSlot::Node(node) => node.slots.iter().all(nil),
            }
        }
        self.default == Value::NIL && nil(&self.ascii) && self.root.slots.iter().all(nil)
    }
    /// char_table_ref_and_range at slot granularity: INDEX's value (the
    /// default for nil) and the inclusive character range of its slot. ASCII
    /// reads the table's own ASCII slot, which a literal may detach from the
    /// root; the root's range for a higher character starts above it.
    #[inline]
    pub(crate) fn span(&self, index: usize) -> Result<(Value, usize, usize)> {
        span(&self.root, &self.ascii, self.default, index)
    }
    /// The table's own values, the default not applied, as maximal runs
    /// (FROM, TO, VALUE) over every character: what a copy built with
    /// `set_range` from them holds.
    pub(crate) fn own_runs(&self) -> Result<Vec<(u32, u32, Value)>> {
        let (mut runs, mut at): (Vec<(u32, u32, Value)>, usize) = (Vec::new(), 0);
        while at < Self::LEN {
            let (value, _, to) = span(&self.root, &self.ascii, Value::NIL, at)?;
            match runs.last_mut() {
                Some(run) if run.2 == value => run.1 = to as u32,
                _ => runs.push((at as u32, to as u32, value)),
            }
            at = to + 1;
        }
        Ok(runs)
    }
    /// A read view of this table's own values that shares its nodes.
    pub(crate) fn view(&self) -> CharTableView {
        CharTableView { root: self.root.clone(), ascii: self.ascii.clone(), default: self.default }
    }
    pub fn set(&mut self, index: usize, value: Value) -> Result<()> {
        self.set_range(index, index, value)
    }
    pub fn set_range(&mut self, from: usize, to: usize, value: Value) -> Result<()> {
        self.set_range_slot(from, to, CharTableSlot::value(value))
    }
    /// FROM..=TO as VALUE, in a new root. An ASCII character's write to a
    /// detached ASCII slot (a literal's) goes to that slot alone, as GNU's.
    pub(super) fn set_range_slot(&mut self, from: usize, to: usize, value: CharTableSlot) -> Result<()> {
        if from >= Self::LEN || to >= Self::LEN { return Err("index out of range".into()); }
        if from > to {
            self.touched();
            return Ok(());
        }
        if from == to && from < 128 {
            if CharTableNode::write_ascii(&mut self.root, &mut self.ascii, from, &value) {
                self.touched();
                return Ok(());
            }
            if let CharTableSlot::Node(node) = &self.ascii {
                if !self.ascii.same(Self::root_ascii(&self.root)) {
                    if node.depth != 3 || node.min_char != 0 || from >= node.slots.len() {
                        return Err("invalid ASCII sub-char-table".into());
                    }
                    let mut slots = node.slots.clone();
                    slots[from] = value;
                    self.touched();
                    self.ascii = CharTableSlot::Node(CharTableNode::made(3, 0, slots));
                    return Ok(());
                }
            }
        }
        // A refused single write finds the bad node before it writes a slot.
        if from != to { self.root.validate_geometry(0, 0, from, to)?; }
        // The ASCII slot shares the root's first leaf: let go of it, so the
        // write may find the path its own, and read it again after.
        if from < 128 { self.ascii = CharTableSlot::value(Value::NIL); }
        let wrote = if from == to {
            CharTableNode::write_char(&mut self.root, 0, 0, from, &value)
        } else {
            CharTableNode::write_range(&mut self.root, from, to, &value);
            Ok(())
        };
        if from < 128 { self.ascii = Self::ascii_from_root(&self.root); }
        wrote?;
        self.touched();
        Ok(())
    }
    /// Every root slot SLOT, as a new table's are.
    pub(super) fn fill(&mut self, slot: &CharTableSlot) {
        self.touched();
        self.replace_root(CharTableNode::made(0, 0, vec![slot.clone(); CharTableNode::SIZES[0]]));
    }
    pub(super) fn set_default(&mut self, value: Value) {
        self.touched();
        self.default = value;
    }
    pub(super) fn set_purpose(&mut self, value: Value) {
        self.touched();
        self.purpose = value;
    }
    pub(super) fn set_parent(&mut self, value: Value) {
        self.touched();
        self.parent = value;
    }
    /// The ASCII slot read again from the root, after a write below it
    /// (set_char_table_ascii).
    pub(super) fn reset_ascii(&mut self) {
        let ascii = Self::ascii_from_root(&self.root);
        if !ascii.same(&self.ascii) {
            self.touched();
            self.ascii = ascii;
        }
    }
    /// The 128-character block at FROM as the depth-three node of VALUES
    /// that a compressed block decodes to (uniprop_table_uncompress). The
    /// new slot.
    pub(super) fn expand(&mut self, from: usize, values: Vec<Value>) -> Result<CharTableSlot> {
        let expanded = CharTableSlot::Node(CharTableNode::made(3, from, values.into_iter().map(CharTableSlot::value).collect()));
        self.set_range_slot(from, from + 127, expanded.clone())?;
        Ok(expanded)
    }
    /// ROOT, made from this table's (`optimize`), as its contents.
    pub(super) fn set_root(&mut self, root: CharTableNodeHandle) {
        self.touched();
        self.replace_root(root);
    }
    /// Every character entry's Value, by `map_entries`' own walk: a read.
    pub(crate) fn entry_values(&self) -> Vec<Value> {
        let mut out = Vec::new();
        collector_visit_node(&self.root, &mut HashSet::default(), 0, &mut |value| out.push(*value));
        out
    }
    /// Rewrite every character entry (not purpose, default, parent or
    /// extras), as map_char_table + set-char-table-range would.
    pub(crate) fn map_entries(&mut self, map: &mut impl FnMut(&mut Value)) {
        let root = map_node(&self.root, &mut HashMap::default(), map);
        self.touched();
        self.replace_root(root);
    }
    /// The collector's own visit of every Value, as `collector_visit_node`'s:
    /// with SINCE not 0, of the table's own few Values and of its nodes made
    /// since.
    pub(super) fn collector_visit_values(&mut self, seen: &mut HashSet<usize>, since: u64, visit: &mut impl FnMut(&mut Value)) {
        visit(&mut self.purpose);
        visit(&mut self.default);
        visit(&mut self.parent);
        for value in &mut self.extras { visit(value); }
        match &self.ascii {
            CharTableSlot::Value(value) => value.visit(visit),
            CharTableSlot::Node(node) => collector_visit_node(node, seen, since, visit),
        }
        collector_visit_node(&self.root, seen, since, visit);
    }
    pub fn storage_bytes(&self, capacity: bool) -> usize {
        self.storage_bytes_seen(capacity, &mut HashSet::default())
    }
    pub(super) fn storage_bytes_seen(&self, capacity: bool, seen: &mut HashSet<usize>) -> usize {
        size_of::<Self>()
            + CharTableNode::storage_bytes(&self.root, capacity, seen)
            + match &self.ascii { CharTableSlot::Value(_) => 0, CharTableSlot::Node(node) => CharTableNode::storage_bytes(node, capacity, seen) }
            + if capacity { self.extras.capacity() } else { self.extras.len() } * size_of::<Value>()
    }
}

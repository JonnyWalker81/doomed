#[cfg(test)]
mod tests {
    use crate::map_keymap::*;
    use crate::*;
    #[test]
    fn map_char_table_cursor_roots_its_shared_range() {
        let mut vm = Vm::new();
        let table = char_table::CharTable::new(Value::NIL);
        let root = table.root().clone();
        let table = vm.allocate_object(data::Object::CharTable(Box::new(table)));
        let range = vm.eval_source_raw("'(0 . 4194303)").unwrap();
        let cursor = Cursor {
            stack: vec![MapFrame::Table {
                tail: Value::NIL,
                table: Chartab {
                    table,
                    frames: vec![Frame::new(root, table, 0, 4194303)],
                    val: Value::NIL,
                    from: 0,
                    to: 4194303,
                    final_emitted: false,
                    range: Some(range),
                    final_decoder: false,
                },
            }],
            internal: false,
            result: Value::NIL,
        };
        let index = vm.map_cursors.open(cursor);
        vm.collect(&mut []);
        let MapFrame::Table { table, .. } = &vm.map_cursors.0[index].as_ref().unwrap().stack[0] else { panic!("table frame") };
        assert_eq!(vm.cons_pair(table.range.unwrap()).unwrap(), (Value::integer(0).unwrap(), Value::integer(4194303).unwrap()));
        vm.map_cursors.close(index);
        assert!(vm.map_cursors.is_empty(), "a closed cursor leaves nothing open");
        vm.collect(&mut []);
        assert_eq!(vm.heap_objects(), 0);
    }

    #[test]
    fn map_keymap_cursor_only_detached_subtree_moves_and_deduplicates() {
        for detached in [false, true] {
            let mut vm = Vm::new();
            vm.set_gc_moving(true);
            for _ in 0..3 {
                vm.allocate_object(data::Object::String(Box::new(data::LispString::new(
                    "dead",
                ))));
            }
            let payload = vm.allocate_object(data::Object::String(Box::new(
                data::LispString::new("retained"),
            )));
            let mut table = char_table::CharTable::new(Value::NIL);
            table.set(65537, payload).unwrap();
            let root = table.root().clone();
            let CharTableSlot::Node(child) = root.slots()[1].clone() else {
                panic!()
            };
            if detached {
                table.set_range(65536, 131071, Value::NIL).unwrap();
            }
            let top = vm.allocate_object(data::Object::CharTable(Box::new(table)));
            let cursor = Cursor {
                stack: vec![MapFrame::Table {
                    tail: Value::NIL,
                    table: Chartab {
                        table: top,
                        frames: vec![
                            Frame::new(root, top, 0, char_table::CharTable::LEN as i64 - 1),
                            Frame::new(child.clone(), top, 65536, 131071),
                        ],
                        val: Value::NIL,
                        from: 65536,
                        to: 131071,
                        final_emitted: false,
                        range: None,
                        final_decoder: false,
                    },
                }],
                internal: false,
                result: Value::NIL,
            };
            let index = vm.map_cursors.open(cursor);
            vm.collect(&mut []);
            let MapFrame::Table { table, .. } = &vm.map_cursors.0[index].as_ref().unwrap().stack[0] else { panic!("table frame") };
            assert_ne!(table.table, top, "collection must actually compact");
            let kept = CharTableNode::get(&child, 65537);
            assert_ne!(kept, payload);
            assert_eq!(vm.str_view(kept).unwrap().bytes, b"retained");
            assert_eq!(vm.heap_objects(), 2, "the table and the payload its node keeps");
            vm.collect(&mut []);
            assert_eq!(
                vm.str_view(CharTableNode::get(&child, 65537))
                    .unwrap()
                    .bytes,
                b"retained"
            );
            // An external Arc is deliberately NOT a Lisp root.
            vm.map_cursors.close(index);
            drop(child);
            vm.collect(&mut []);
            assert_eq!(vm.heap_objects(), 0);
        }
    }

    /// Every exit from a traversal closes its cursor: an empty one at its
    /// first step, a normal end, a throw from a callback, a signal, and a
    /// throw from a nested traversal past the outer one's callback.
    #[test]
    fn every_exit_from_a_traversal_closes_its_cursor() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(setq km (list 'keymap (cons ?a 'x) (cons ?b 'y) (cons ?c 'z)) ct (make-char-table nil))").unwrap();
        vm.eval_source_raw("(progn (aset ct ?a 1) (aset ct ?b 2) nil)").unwrap();
        for (source, expected) in [
            ("(map-keymap 'ignore (list 'keymap))", "nil"),
            ("(map-char-table 'ignore (make-char-table nil))", "nil"),
            ("(let (out) (map-keymap (lambda (k v) (setq out (cons k out))) km) (nreverse out))", "(97 98 99)"),
            ("(let (out) (map-char-table (lambda (k v) (setq out (cons k out))) ct) (nreverse out))", "(97 98)"),
            ("(catch 'out (map-keymap (lambda (k v) (throw 'out k)) km))", "97"),
            ("(catch 'out (map-char-table (lambda (k v) (throw 'out v)) ct))", "1"),
            ("(condition-case e (map-keymap (lambda (k v) (car k)) km) (wrong-type-argument (car e)))", "wrong-type-argument"),
            ("(catch 'out (map-keymap (lambda (k v) (map-keymap (lambda (k2 v2) (when (eq k2 ?b) (throw 'out (list k k2)))) km)) km))", "(97 98)"),
            ("(let (out) (map-keymap (lambda (k v) (map-char-table (lambda (c n) (setq out (cons (list k c) out))) ct)) km) (length out))", "6"),
        ] {
            let value = vm.eval_source_raw(source).unwrap();
            assert_eq!(vm.display(value).unwrap(), expected, "{source}");
            assert!(vm.map_cursors.is_empty(), "a cursor left open by {source}");
        }
    }

    /// A collection in a callback, which moves the map and the table the
    /// walks are in, leaves both walks where they were.
    #[test]
    fn a_moving_collection_in_a_callback_keeps_the_walk() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        vm.eval_source_raw("(progn (dotimes (_ 50) (make-string 10 ?x)) (setq km (list 'keymap (cons ?a 'x) (cons ?b 'y) (cons ?c 'z)) ct (make-char-table nil)) (aset ct ?a (list 1)) (aset ct ?b (list 2)) nil)").unwrap();
        let source = "(let (out) (map-keymap (lambda (k v) (garbage-collect) (map-char-table (lambda (c n) (garbage-collect) (setq out (cons (list k c (car n)) out))) ct)) km) (nreverse out))";
        let value = vm.eval_source_raw(source).unwrap();
        assert_eq!(vm.display(value).unwrap(), "((97 97 1) (97 98 2) (98 97 1) (98 98 2) (99 97 1) (99 98 2))");
        assert!(vm.map_cursors.is_empty());
    }
}

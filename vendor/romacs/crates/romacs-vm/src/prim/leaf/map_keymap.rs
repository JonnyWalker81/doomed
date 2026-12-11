use super::*;
impl Leaf<'_> {
    fn unicode_property_table(&self, table: Value) -> Option<&crate::char_table::CharTable> {
        let data::Object::CharTable(table) = self.vm.object_if(table)? else {
            return None;
        };
        self.vm.is_uniprop_table(table).then_some(table)
    }
    pub(crate) fn is_uniprop(&self, table: Value) -> bool {
        self.unicode_property_table(table).is_some()
    }
    /// chartab.c Foptimize_char_table: collapse every sub-table whose slots
    /// are all values equal (or `eq' when EQ) to the first, children first,
    /// in a new root, its ASCII slot read again.
    pub(crate) fn optimize_char_table(&mut self, table: Value, eq: bool) -> std::result::Result<(), Fault> {
        let root = self.map_table_root(table);
        let optimized = char_table::optimize(&root, &mut |a, b| {
            if eq { return Ok(a == b); }
            self.equal(a, b).map_err(|e| match e {
                crate::hash::HashFault::Wrong(p, v) => Fault::Wrong(p, v),
                crate::hash::HashFault::Error("circular-list", Some(v)) => Fault::Circular(v),
                crate::hash::HashFault::Error(m, _) => Fault::Error(m.into()),
                _ => Fault::Error("equal failed".into()),
            })
        })?;
        let index = table.index_if(0).unwrap() - 1;
        if let Some(t) = self.vm.char_table_at_mut(index) {
            t.set_root(optimized);
        }
        Ok(())
    }
    /// set_char_table_ascii (table, char_table_ascii (table)).
    pub(crate) fn uniprop_reset_ascii(&mut self, table: Value) {
        let index = table.index_if(0).unwrap() - 1;
        if let Some(t) = self.vm.char_table_at_mut(index) {
            t.reset_ascii();
        }
    }
    pub(crate) fn map_table_has_decoder(&self, table: Value) -> bool {
        self.unicode_property_table(table)
            .is_some_and(|table| table.extras()[1].integer_value() == Some(0))
    }
    pub(crate) fn map_table_decode(&self, table: Value, value: Value) -> super::super::Out {
        let Some(data::Object::CharTable(table)) = self.vm.object_if(table) else {
            unreachable!()
        };
        let Some(data::Object::Vector(values)) =
            table.extras().get(4).and_then(|&v| self.vm.object_if(v))
        else {
            return Ok(value);
        };
        let index = value
            .integer_value()
            .ok_or_else(|| Fault::Wrong("integerp", value))?;
        Ok(usize::try_from(index)
            .ok()
            .and_then(|index| values.get(index))
            .copied()
            .unwrap_or(value))
    }
    pub(crate) fn map_table_slot(
        &mut self,
        table: Value,
        node: &char_table::CharTableNodeHandle,
        index: usize,
    ) -> std::result::Result<char_table::CharTableSlot, Fault> {
        let slot = node.slots()[index].clone();
        let Some(value) = slot.get() else {
            return Ok(slot);
        };
        if self.unicode_property_table(table).is_none() {
            return Ok(slot);
        }
        let Some(codes) = self.vm.uniprop_compressed(value) else {
            return Ok(slot);
        };
        if node.depth() != 2 {
            return Err(Fault::Error(
                "compressed Unicode property requires a 128-character block".into(),
            ));
        }
        let values = char_table::uniprop_block(&codes).map_err(Fault::Error)?;
        let table = table.index_if(0).unwrap() - 1;
        let table = self.vm.char_table_at_mut(table).expect("a char-table");
        table.expand(node.min_char() + index * 128, values).map_err(Fault::Error)
    }
    /// GNU sub_char_table_set's uniprop_table_uncompress: expand C's
    /// compressed block in place before a write.
    pub(crate) fn uniprop_expand(&mut self, table: Value, c: usize) -> std::result::Result<(), Fault> {
        let mut node = self.map_table_root(table);
        loop {
            let (depth, at) = {
                let current = &node;
                (current.depth(), (c - current.min_char()) / char_table::CharTableNode::WIDTHS[current.depth()])
            };
            if depth == 2 {
                return self.map_table_slot(table, &node, at).map(|_| ());
            }
            let slot = node.slots()[at].clone();
            match slot {
                char_table::CharTableSlot::Node(child) => node = child,
                char_table::CharTableSlot::Value(_) => return Ok(()),
            }
        }
    }
    /// GNU get_keymap: non-loading predicates recognize keymap autoloads;
    /// loading callers return the descriptor for a traced T2 call.
    pub(crate) fn map_resolve(
        &self,
        original: Value,
        load: bool,
    ) -> std::result::Result<Option<(Value, bool)>, Fault> {
        if original == Value::NIL {
            return Ok(None);
        }
        // Brent's cycle detection: a walk resolves every binding it meets,
        // so following a function chain allocates nothing.
        let (mut value, mut mark, mut hops) = (original, original, 0usize);
        while self.kind(value) == Kind::Symbol && value != Value::NIL {
            value = self.symbol_function(value)?;
            if value == mark {
                return Err(Fault::CyclicFunctionIndirection(original));
            }
            hops += 1;
            if hops.is_power_of_two() {
                mark = value;
            }
        }
        if let Some((head, _)) = self.pair(value) {
            if self.map_is_head(head) {
                return Ok(Some((value, false)));
            }
            if self.kind(original) == Kind::Symbol && self.obarray_lookup("autoload") == Some(head)
            {
                let mut tail = value;
                for _ in 0..4 {
                    tail = self.pair(tail).map_or(Value::NIL, |p| p.1);
                }
                if self.pair(tail).is_some_and(|p| self.map_is_head(p.0)) {
                    return Ok(Some((if load { value } else { original }, load)));
                }
            }
        }
        Ok(None)
    }

    pub(crate) fn map_is_head(&self, value: Value) -> bool {
        // The tag first: a walk asks this of every binding, and only a
        // symbol is worth the lookup by name.
        value.tag() == 7
            && self
                .vm
                .names
                .get("keymap")
                .is_some_and(|&n| value == Value::reference(n + 1, 7))
    }
    pub(crate) fn map_table_root(&self, value: Value) -> char_table::CharTableNodeHandle {
        let data::Object::CharTable(t) = self.vm.object_if(value).expect("rooted chartab") else {
            unreachable!()
        };
        t.root().clone()
    }
    pub(crate) fn map_table_default(&self, value: Value) -> Value {
        let data::Object::CharTable(t) = self.vm.object_if(value).expect("rooted chartab") else {
            unreachable!()
        };
        t.default()
    }
    pub(crate) fn map_table_parent(&self, value: Value) -> Value {
        let data::Object::CharTable(t) = self.vm.object_if(value).expect("rooted chartab") else {
            unreachable!()
        };
        if matches!(
            self.vm.object_if(t.parent()),
            Some(data::Object::CharTable(_))
        ) {
            t.parent()
        } else {
            Value::NIL
        }
    }
    pub(crate) fn map_table_validate(&self, value: Value) -> std::result::Result<(), Fault> {
        let Some(data::Object::CharTable(t)) = self.vm.object_if(value) else {
            return Err(Fault::Wrong("char-table-p", value));
        };
        t.validate_mapping().map_err(Fault::Error)
    }
    fn map_table_entry(&mut self, table: Value, index: usize) -> super::super::Out {
        let mut node = self.map_table_root(table);
        loop {
            let at = {
                let current = &node;
                (index - current.min_char()) / char_table::CharTableNode::WIDTHS[current.depth()]
            };
            match self.map_table_slot(table, &node, at)? {
                char_table::CharTableSlot::Value(value) => return Ok(value.get()),
                char_table::CharTableSlot::Node(child) => node = child,
            }
        }
    }
    pub(crate) fn map_table_first(&mut self, table: Value) -> super::super::Out {
        self.map_table_entry(table, 0)
    }
    pub(crate) fn map_table_raw_default(&mut self, table: Value, index: usize) -> super::super::Out {
        let value = self.map_table_entry(table, index)?;
        Ok(if value == Value::NIL { self.map_table_default(table) } else { value })
    }
    /// A traversal of MAP's bindings, opened and held for the activation
    /// the next `Step::Call` opens: its index, for the continuation's saved.
    pub(crate) fn map_cursor(&mut self, map: Value, internal: bool) -> Value {
        self.open_cursor(crate::map_keymap::Cursor::new(map, internal))
    }
    pub(crate) fn char_table_cursor(&mut self, table: Value) -> super::super::Out {
        let cursor = crate::map_keymap::Cursor::char_table(self, table)?;
        Ok(self.open_cursor(cursor))
    }
    fn open_cursor(&mut self, cursor: crate::map_keymap::Cursor) -> Value {
        let index = Value::integer(self.vm.map_cursors.open(cursor) as i64).expect("a cursor's index fits a fixnum");
        self.vm.hold_cursor(index);
        index
    }
    pub(crate) fn map_cursor_next(
        &mut self,
        value: Value,
    ) -> std::result::Result<crate::map_keymap::Advance, Fault> {
        // Out of the table while it steps, as a leaf, which cannot collect:
        // the walk needs the Leaf, and the table is the VM's.
        let Some((index, mut cursor)) = self.vm.map_cursors.take(value) else { return Err(Fault::Wrong("traversal-cursor-p", value)) };
        let next = cursor.next(self);
        self.vm.map_cursors.put(index, cursor);
        next
    }
}

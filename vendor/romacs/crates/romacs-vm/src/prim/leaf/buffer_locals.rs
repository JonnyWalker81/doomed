use super::*;
use crate::forwarded::Fwd;
use crate::prim::Out;
use crate::data::Object;

use crate::watchers::{NativeWrite, WriteKind};

impl Leaf<'_> {
    fn local_symbol(&mut self, symbol: Value) -> std::result::Result<Option<usize>, Fault> {
        if symbol == Value::NIL || symbol == Value::TRUE { return Ok(None); }
        Ok(Some(self.vm.indirect_variable(self.symbol_slot(symbol)?)))
    }
    pub(crate) fn has_buffer_local(&mut self, symbol: Value, buffer: Value) -> std::result::Result<bool, Fault> {
        let Some(slot) = self.local_symbol(symbol)? else { return Ok(false) };
        // enable-multibyte-characters is always local (buffer.c:5300).
        if slot == self.vm.known_captured(crate::known::Known::EnableMultibyteCharacters) { return Ok(true); }
        if let Some(fwd) = self.vm.forwarding(slot) {
            let Fwd::Buffer(i) = fwd else { return Ok(false) };
            return Ok(self.vm.per_buffer_local_p(buffer.object_index().map_err(Fault::Error)?, i));
        }
        let index = buffer.object_index().map_err(Fault::Error)?;
        Ok(self.vm.per_buffer(index).is_some_and(|b| b.locals().contains(Value::reference(slot + 1, 7))))
    }
    /// data.c Flocal_variable_if_set_p: a buffer-forwarded or automatically
    /// local variable is local once set; any other localized one asks
    /// `local-variable-p' of BUFFER.
    pub(crate) fn local_if_set(&mut self, symbol: Value, buffer: Value) -> std::result::Result<bool, Fault> {
        let Some(slot) = self.local_symbol(symbol)? else { return Ok(false) };
        if slot == self.vm.known_captured(crate::known::Known::EnableMultibyteCharacters) { return Ok(true); }
        if let Some(fwd) = self.vm.forwarding(slot) { return Ok(matches!(fwd, Fwd::Buffer(_))); }
        // truncate-lines and the case symbols are automatic locals declared
        // at their first lookup (`Vm::binding`).
        if !self.vm.localized(slot) {
            return Ok(slot == self.vm.known_captured(crate::known::Known::TruncateLines)
                || slot == self.vm.known_captured(crate::known::Known::CaseSymbolsAsWords));
        }
        if self.vm.slots[slot].localness == crate::Localness::Automatic { return Ok(true); }
        let buffer = self.decode_buffer(buffer)?;
        self.has_buffer_local(symbol, buffer)
    }
    pub(crate) fn kill_local(&mut self, symbol: Value) -> Out {
        let Some(slot) = self.local_symbol(symbol)? else { return Ok(symbol) };
        let buffer = self.decode_buffer(Value::NIL)?;
        // Fkill_local_variable reports makunbound with the current buffer, for
        // a localized variable only (a plain or forwarded one returns first).
        let localized = self.vm.forwarding(slot).is_none() && self.vm.localized(slot);
        if localized {
            self.write(NativeWrite { kind: WriteKind::ClearLocal, slot, value: Value::NIL })?;
        } else {
            self.clear_local_slot(slot, buffer)?;
        }
        Ok(symbol)
    }
    pub(in crate::prim) fn clear_local_slot(&mut self, slot: usize, buffer: Value) -> std::result::Result<(), Fault> {
        if let Some(fwd) = self.vm.forwarding(slot) {
            if let Fwd::Buffer(i) = fwd { self.vm.clear_forwarded_local(buffer.object_index().map_err(Fault::Error)?, i); }
        } else {
            let index = buffer.object_index().map_err(Fault::Error)?;
            if let Some(at) = self.vm.local_at(index, slot) {
                self.vm.store_local(index, slot, at, crate::variable_runtime::LocalStore::Kill);
            }
        }
        Ok(())
    }
    pub(crate) fn buffer_local_read(&mut self, symbol: Value, buffer: Value) -> Out {
        let slot = self.local_symbol(symbol)?;
        if buffer == Value::NIL { return Err(Fault::Wrong("bufferp", buffer)); }
        let buffer = self.decode_buffer(buffer)?;
        let Some(slot) = slot else { return Ok(symbol) };
        let value = self.vm.value_in_buffer(slot, buffer).map_err(Fault::Error)?;
        if value == Value::UNBOUND {
            Err(Fault::VoidVariable(symbol))
        } else { Ok(value) }
    }
    pub(crate) fn buffer_local_inventory(&mut self, buffer: Value) -> Out {
        // The built-ins local in every buffer appear even before their first
        // Lisp lookup, as GNU lists them all (buffer.c Fbuffer_local_variables).
        for name in crate::forwarded::always_local_names() {
            self.intern(name);
        }
        // Snapshot slot IDs, not borrowed values, before allocating list cells.
        let slots = self.vm.local_candidates(buffer.object_index().map_err(Fault::Error)?);
        let mut entries = Vec::new();
        for slot in slots {
            if self.vm.indirect_variable(slot) != slot { continue; }
            let symbol = Value::reference(slot + 1, 7);
            if self.has_buffer_local(symbol, buffer)? {
                let value = match self.buffer_local_read(symbol, buffer) {
                    Ok(value) => Some(value),
                    Err(Fault::VoidVariable(_)) => None,
                    Err(fault) => return Err(fault),
                };
                entries.push(match value { Some(v) => self.cons(symbol, v), None => symbol });
            }
        }
        Ok(self.vm.list_value(&entries))
    }
    /// `change-major-mode-hook', the symbol, unless its current binding is
    /// void or nil. The binding is `run-hooks''s own, found through any
    /// variable alias.
    pub(crate) fn change_major_mode_hook(&mut self) -> std::result::Result<Option<Value>, Fault> {
        let hook = Value::reference(self.vm.known_captured(crate::known::Known::ChangeMajorModeHook) + 1, 7);
        Ok(self.variable_value(hook)?.filter(|&value| value != Value::NIL).map(|_| hook))
    }
    pub(crate) fn reset_buffer_locals(&mut self, kill_permanent: Value) -> Out {
        let buffer = self.decode_buffer(Value::NIL)?;
        let permanent = Value::reference(self.vm.known_captured(crate::known::Known::PermanentLocal) + 1, 7);
        let permanent_hook = Value::reference(self.vm.known_captured(crate::known::Known::PermanentLocalHook) + 1, 7);
        // Only what the buffer holds: a built-in it never set has nothing to
        // reset, and one local in every buffer is reset below or never.
        for slot in self.vm.held_local_slots(buffer.index(0).unwrap() - 1) {
            if self.vm.indirect_variable(slot) != slot { continue; }
            let symbol = Value::reference(slot + 1, 7);
            if !self.has_buffer_local(symbol, buffer)? { continue; }
            let file_coding = self.vm.names.get("buffer-file-coding-system") == Some(&slot);
            if let Some(Fwd::Buffer(_)) = self.vm.forwarding(slot) {
                // buffer_permanent_local_flags (buffer.c:4811).
                if !(file_coding && kill_permanent == Value::NIL) { self.clear_local_slot(slot, buffer)?; }
                continue;
            }
            // reset_buffer_local_variables (buffer.c:1190) keeping permanent
            // locals reports every localized one, before it looks at any.
            // `truncate-lines' is per-buffer there, though a local here.
            let reported = kill_permanent == Value::NIL && slot != self.vm.known_captured(crate::known::Known::TruncateLines);
            let property = self.vm.symbol_property(symbol, permanent).map_err(Fault::Error)?;
            let builtin_permanent = slot == self.vm.known_captured(crate::known::Known::TruncateLines) || file_coding;
            if kill_permanent == Value::NIL && (property != Value::NIL || builtin_permanent) {
                if reported { self.write(NativeWrite { kind: WriteKind::Report, slot, value: Value::NIL })?; }
                if property == permanent_hook {
                    let value = match self.buffer_local_read(symbol, buffer) {
                        Ok(value) => value,
                        Err(Fault::VoidVariable(_)) => return Err(Fault::Wrong("arrayp", self.vm.forwarded_unbound_symbol())),
                        Err(fault) => return Err(fault),
                    };
                    if value == Value::NIL {
                        self.write(NativeWrite { kind: WriteKind::Report, slot, value })?;
                    } else if self.pair(value).is_some() {
                        let mut values = Vec::new();
                        let mut rest = value;
                        while let Some((item, tail)) = self.pair(rest) {
                            if item == Value::TRUE || (self.kind(item) == Kind::Symbol && self.vm.symbol_property(item, permanent_hook).map_err(Fault::Error)? != Value::NIL) {
                                values.push(item);
                            }
                            rest = tail;
                        }
                        let value = self.vm.list_value(&values);
                        self.write(NativeWrite { kind: WriteKind::StoreLocal, slot, value })?;
                    }
                }
            } else if reported {
                self.write(NativeWrite { kind: WriteKind::ClearLocal, slot, value: Value::NIL })?;
            } else {
                self.clear_local_slot(slot, buffer)?;
            }
        }
        let index = buffer.index(0).unwrap() - 1;
        if kill_permanent != Value::NIL && kill_permanent == self.intern("reset") { self.vm.reset_forwarded_visit(index); }
        let case_tables = self.standard_case_roots()?;
        match self.vm.objects.entry_mut(index) {
            Object::Buffer(b) => { b.local_keymap = Value::NIL; b.syntax_table = Value::NIL; b.category_table = Value::NIL; b.case_tables = case_tables; }
            Object::ByteBuffer(b) => { b.local_keymap = Value::NIL; b.syntax_table = Value::NIL; b.category_table = Value::NIL; b.case_tables = case_tables; }
            _ => unreachable!(),
        }
        self.vm.reset_forwarded_modes(index);
        Ok(Value::NIL)
    }
}

//! First-class obarrays over the VM's stable symbol-slot arena.
//! The initial name table remains authoritative; its Lisp wrapper is lazy.
use super::*;
use crate::data::Object;
use crate::slots::Home;
#[cfg(test)]
#[path = "obarray_tests.rs"]
mod tests;

#[derive(Clone, romacs_snapshot::Snapshot)]
pub(super) struct Entry {
    bytes: Vec<u8>,
    chars: usize,
    pub(super) symbol: Value,
    next: Option<u64>,
    present: bool,
}
#[derive(Clone, romacs_snapshot::Snapshot)]
// GC_PUBLIC: obarray accessors
pub(super) struct Obarray {
    pub(super) initial: bool,
    buckets: Vec<Option<u64>>,
    entries: HashMap<u64, Entry>,
    count: usize,
}
impl Obarray {
    pub(super) fn new(bits: u32, initial: bool) -> Self {
        Self { initial, buckets: vec![None; 1usize << bits], entries: HashMap::default(), count: 0 }
    }
    pub(super) fn len(&self) -> usize { self.count }
    pub(super) fn storage_bytes(&self, capacity: bool) -> usize {
        size_of::<Self>() + self.buckets.capacity() * size_of::<Option<u64>>()
            + self.entries.values().map(|e| size_of::<Entry>() + if capacity { e.bytes.capacity() } else { e.bytes.len() }).sum::<usize>()
    }
    pub(super) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        for entry in self.entries.values_mut().filter(|e| e.present) { visit(&mut entry.symbol); }
    }
    pub(super) fn reclaim_removed(&mut self, live: &HashSet<usize>) {
        self.entries.retain(|_, e| e.present || live.contains(&(e.symbol.payload() as usize - 1)));
        self.entries.shrink_to_fit();
    }
    fn lookup(&self, bytes: &[u8], chars: usize) -> Option<Value> {
        let mut next = self.buckets[bucket(bytes, self.buckets.len())];
        while let Some(id) = next {
            let e = &self.entries[&id];
            if e.bytes == bytes && e.chars == chars { return Some(e.symbol); }
            next = e.next;
        }
        None
    }
    fn insert(&mut self, bytes: Vec<u8>, chars: usize, symbol: Value) {
        let i = bucket(&bytes, self.buckets.len());
        self.entries.insert(symbol.0, Entry { bytes, chars, symbol, next: self.buckets[i], present: true });
        self.buckets[i] = Some(symbol.0);
        self.count += 1;
        if self.count > self.buckets.len() {
            let size = self.buckets.len() * 2;
            let old = std::mem::replace(&mut self.buckets, vec![None; size]);
            for mut next in old {
                while let Some(id) = next {
                    let e = self.entries.get_mut(&id).unwrap();
                    next = e.next;
                    let i = bucket(&e.bytes, self.buckets.len());
                    e.next = self.buckets[i];
                    self.buckets[i] = Some(id);
                }
            }
        }
    }
    fn remove(&mut self, symbol: Value) -> bool {
        let Some(e) = self.entries.get(&symbol.0).filter(|e| e.present) else { return false };
        let i = bucket(&e.bytes, self.buckets.len());
        let successor = e.next;
        if self.buckets[i] == Some(symbol.0) { self.buckets[i] = successor; }
        else {
            let mut cursor = self.buckets[i];
            while let Some(id) = cursor {
                let e = self.entries.get_mut(&id).unwrap();
                if e.next == Some(symbol.0) { e.next = successor; break; }
                cursor = e.next;
            }
        }
        self.entries.get_mut(&symbol.0).unwrap().present = false;
        self.count -= 1;
        true
    }
    /// GNU `obarray-clear`: empty buckets of the default size; removed
    /// entries stay only while their symbols live (`reclaim_removed`).
    fn clear(&mut self) {
        self.buckets = vec![None; 1 << DEFAULT_BITS];
        for entry in self.entries.values_mut() { entry.present = false; entry.next = None; }
        self.count = 0;
    }
}

/// GNU lread.c `obarray_default_bits`.
pub(super) const DEFAULT_BITS: u32 = 3;

// GNU fns.c hash_char_array and lisp.h reduce_emacs_uint_to_hash_hash/knuth_hash.
fn bucket(bytes: &[u8], size: usize) -> usize {
    let mut hash = bytes.len() as u64;
    let combine = |x: u64, y: u64| x.rotate_left(4).wrapping_add(y);
    if bytes.len() >= 8 {
        let mut i = 0;
        while i + 8 <= bytes.len() {
            hash = combine(hash, u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap()));
            i += 8.max(bytes.len() >> 3);
        }
        hash = combine(hash, u64::from_le_bytes(bytes[bytes.len() - 8..].try_into().unwrap()));
    } else {
        let mut tail = 0u64;
        let mut i = 0;
        if bytes.len() >= 4 { tail = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as u64; i = 4; }
        if bytes.len() - i >= 2 { tail = (tail << 16) + u16::from_le_bytes(bytes[i..i+2].try_into().unwrap()) as u64; i += 2; }
        if i < bytes.len() { tail = (tail << 8) + bytes[i] as u64; }
        hash = combine(hash, tail);
    }
    let reduced = (hash ^ (hash >> 32)) as u32;
    ((reduced.wrapping_mul(2654435769) as u64) >> (32 - size.trailing_zeros())) as usize
}

impl Vm {
    /// The value of `obarray`, the variable: the obarray a nil OBARRAY
    /// argument means.
    pub(super) fn initial_obarray(&mut self) -> Value {
        let slot = self.known_slot(crate::known::Known::Obarray);
        self.var(slot)
    }
    pub(super) fn resolve_obarray(&mut self, mut value: Value) -> std::result::Result<Value, prim::Fault> {
        if value == Value::NIL { value = self.initial_obarray(); }
        if matches!(self.object_if(value), Some(Object::Obarray(_))) { return Ok(value); }
        let first = match self.object_if(value) { Some(Object::Vector(v)) => v.first().copied(), _ => None };
        if let Some(first) = first {
            if matches!(self.object_if(first), Some(Object::Obarray(_))) { return Ok(first); }
            if first.integer_value() == Some(0) {
                let table = self.allocate_object(Object::Obarray(Box::new(Obarray::new(0, false))));
                if Self::image_value(value) { return Err(self.read_only_fault(value)); }
                let i = self.writable_object(value).map_err(prim::Fault::Error)?;
                // Through the slot-write seam (a big vector's slot 0).
                self.update_element(i, 0, table).map_err(|_| prim::Fault::Wrong("obarrayp", value))?;
                return Ok(table);
            }
        }
        Err(prim::Fault::Wrong("obarrayp", value))
    }
    pub(super) fn obarray_lookup_value(&self, table: Value, bytes: &[u8], chars: usize, multibyte: bool) -> Option<Value> {
        let Object::Obarray(table) = self.object_if(table)? else { return None };
        if table.initial { self.initial_lookup(bytes, multibyte) } else { table.lookup(bytes, chars) }
    }
    /// `intern' and `intern-soft''s common case, NAME a string looked up in
    /// the initial obarray (OBARRAY nil while `obarray' holds it, or that
    /// obarray itself): Some of what the obarray holds by NAME, with no
    /// resolve, fault or text. None sends any other case the general way.
    #[inline]
    pub(super) fn initial_name_lookup(&self, name: Value, obarray: Value) -> Option<Option<Value>> {
        let obarray_slot = self.known_slots[crate::known::Known::Obarray as usize];
        let table = match obarray {
            Value::NIL if obarray_slot != usize::MAX => self.var(obarray_slot),
            Value::NIL => return None,
            table => table,
        };
        let Some(Object::Obarray(table)) = self.object_if(table) else { return None };
        if !table.initial { return None; }
        let view = self.str_view(name)?;
        Some(self.initial_lookup(view.bytes, view.multibyte))
    }
    /// The symbol the initial obarray holds by the name of BYTES, by the
    /// name's own bytes: no text is made for a lookup.
    /// A name that is its own key, the common case, makes no key at all.
    #[inline(always)]
    fn initial_lookup(&self, bytes: &[u8], multibyte: bool) -> Option<Value> {
        if multibyte { self.initial_key_lookup(bytes) } else { self.initial_unibyte_lookup(bytes) }
    }
    /// `initial_lookup' of a unibyte name: its key once its bytes are scanned.
    fn initial_unibyte_lookup(&self, bytes: &[u8]) -> Option<Value> {
        self.initial_key_lookup(&crate::names::key_of(bytes, false))
    }
    /// The symbol the initial obarray holds by KEY: nil and t are no names'.
    #[inline(always)]
    fn initial_key_lookup(&self, key: &[u8]) -> Option<Value> {
        if key.len() <= 3 {
            match key {
                b"nil" => return Some(Value::NIL),
                b"t" => return Some(Value::TRUE),
                _ => {}
            }
        }
        self.names.get_bytes(key).map(|&s| Value::reference(s + 1, 7))
    }
    /// Keep NAME as the name of SYMBOL, a symbol no collection reclaims,
    /// including across a minor GC.
    pub(super) fn keep_symbol_name(&mut self, symbol: Value, name: Value) {
        match symbol {
            Value::NIL => self.constant_names[0] = name,
            Value::TRUE => self.constant_names[1] = name,
            _ => if let Some(slot) = symbol.index_if(7).and_then(|n| n.checked_sub(1)) { self.slots.set_name(slot, name) },
        }
    }
    /// The name SYMBOL was made with, or `keep_symbol_name' kept.
    pub(super) fn kept_symbol_name(&self, symbol: Value) -> Option<Value> {
        match symbol {
            Value::NIL => Some(self.constant_names[0]).filter(|&name| name != Value::UNBOUND),
            Value::TRUE => Some(self.constant_names[1]).filter(|&name| name != Value::UNBOUND),
            _ => self.slots.name(symbol.index_if(7)?.checked_sub(1)?),
        }
    }
    /// Whether SLOT's symbol is in no obarray of its own (SYMBOL_INTERNED_P
    /// with the initial obarray asked apart).
    pub(crate) fn in_no_obarray(&self, slot: usize) -> bool {
        self.slots.get(slot).is_none_or(|s| s.home != Home::Custom)
    }
    /// A fresh symbol in no obarray (GNU Fmake_symbol), named NAME, TEXT
    /// its key: reclaimed, with its name, once nothing reaches it.
    pub(crate) fn uninterned_named(&mut self, text: String, name: Value) -> Value {
        self.new_own_symbol(text, name, Home::Uninterned)
    }
    pub(super) fn obarray_intern(&mut self, table: Value, name: Value) -> std::result::Result<Value, prim::Fault> {
        let view = self.str_view(name).ok_or_else(|| prim::Fault::Wrong("stringp", name))?;
        match self.obarray_lookup_value(table, view.bytes, view.chars, view.multibyte) {
            Some(found) => Ok(found),
            None => self.obarray_add(table, name),
        }
    }
    /// A new symbol named NAME, a string TABLE holds none by: out of line,
    /// so a lookup that finds one keeps a small frame.
    #[inline(never)]
    fn obarray_add(&mut self, table: Value, name: Value) -> std::result::Result<Value, prim::Fault> {
        let view = self.str_view(name).ok_or_else(|| prim::Fault::Wrong("stringp", name))?;
        let text = crate::symkey::from_name(view);
        if matches!(self.object_if(table), Some(Object::Obarray(t)) if t.initial) {
            let key = crate::names::key_of(view.bytes, view.multibyte).into_owned().into_boxed_slice();
            let slot = self.new_slot(&text.into_owned(), key);
            let symbol = Value::reference(slot + 1, 7);
            self.keep_symbol_name(symbol, name);
            return Ok(symbol);
        }
        if Self::image_value(table) { return Err(self.read_only_fault(table)); }
        let (bytes, chars) = (view.bytes.to_vec(), view.chars);
        let symbol = self.new_own_symbol(text.into_owned(), name, Home::Custom);
        if let Object::Obarray(t) = self.object_mut(table).map_err(prim::Fault::Error)? { t.insert(bytes, chars, symbol); }
        Ok(symbol)
    }
    fn new_own_symbol(&mut self, text: String, name: Value, home: Home) -> Value {
        let id = expand::generated_id();
        let slot = if let Some(slot) = self.obarray_free_slots.pop() {
            self.allocation.consed.reused_symbols += 1;
            self.slots.set_home(slot, home);
            slot
        } else {
            let slot = self.slots.len();
            self.slots.push(Slot::with_home(home));
            self.symbol_names.push(String::new());
            slot
        };
        self.generated_slots.insert(slot, id);
        self.generated_symbols.insert(id, slot);
        self.symbol_names[slot] = text;
        self.slots.set_name(slot, name);
        Value::reference(slot + 1, 7)
    }
    pub(super) fn obarray_unintern(&mut self, table: Value, symbol: Value) -> bool {
        let initial = matches!(self.object_if(table), Some(Object::Obarray(t)) if t.initial);
        if initial {
            let name = if symbol == Value::NIL { "nil".to_owned() } else if symbol == Value::TRUE { "t".to_owned() } else { self.symbol_names[symbol.payload() as usize - 1].clone() };
            if let Some(&slot) = self.names.get(&name).filter(|&&slot| Value::reference(slot + 1, 7) == symbol) {
                self.names.remove(&name);
                self.special_changes += 1;
                self.set_initial_obarray(slot, false);
                return true;
            }
            return false;
        }
        // A frozen obarray holds what it holds: nothing to remove.
        if Self::image_value(table) { return false; }
        if let Ok(Object::Obarray(t)) = self.object_mut(table) { t.remove(symbol) } else { false }
    }
    pub(super) fn obarray_clear(&mut self, table: Value) -> std::result::Result<(), prim::Fault> {
        if Self::image_value(table) { return Err(self.read_only_fault(table)); }
        let initial = matches!(self.object_if(table), Some(Object::Obarray(t)) if t.initial);
        if initial {
            // Found before the names go (a code image's names were not made
            // through `Vm::slot`), so the variable keeps its obarray.
            self.known_slot(crate::known::Known::Obarray);
            let slots = self.names.take_slots();
            for slot in slots { self.set_initial_obarray(slot, false); }
            return Ok(());
        }
        if let Object::Obarray(t) = self.object_mut(table).map_err(prim::Fault::Error)? { t.clear(); }
        Ok(())
    }
    /// How many symbols TABLE, an obarray, holds, as `obarray_next` walks
    /// them: the initial obarray's are `nil`, `t` and the VM's other names,
    /// counted without a walk (a backing slot named "nil" or "t" is not
    /// walked).
    pub(super) fn obarray_count(&self, table: &Obarray) -> usize {
        if !table.initial { return table.len(); }
        2 + self.names.len() - ["nil", "t"].iter().filter(|name| self.names.contains_key(**name)).count()
    }
    pub(super) fn obarray_next(&self, table: Value, bucket_index: usize, current: Value) -> Option<(usize, Value)> {
        let Object::Obarray(t) = self.object_if(table)? else { return None };
        if t.initial {
            // Stable slot cursor: removal of an earlier name cannot shift it.
            if bucket_index == 0 { return Some((1, Value::NIL)); }
            if bucket_index == 1 { return Some((2, Value::TRUE)); }
            for slot in bucket_index - 2..self.slots.len() {
                if self.in_initial_obarray(slot) && !matches!(self.symbol_names[slot].as_str(), "nil" | "t") {
                    return Some((slot + 3, Value::reference(slot + 1, 7)));
                }
            }
            return None;
        }
        if current != Value::UNBOUND {
            if let Some(symbol) = t.entries.get(&current.0).and_then(|e| e.next).and_then(|id| t.entries.get(&id)).map(|e| e.symbol) { return Some((bucket_index, symbol)); }
        }
        for i in bucket_index..t.buckets.len() {
            if let Some(id) = t.buckets[i] { return Some((i + 1, t.entries[&id].symbol)); }
        }
        None
    }
}

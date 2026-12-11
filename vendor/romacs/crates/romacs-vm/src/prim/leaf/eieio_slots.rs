//! The common case of `eieio-oref' and `eieio-oset' (eieio-core.el), read
//! and written natively: a record whose class is an EIEIO class or a
//! struct class, a slot its index table names, and for a write a slot of
//! type `t' that is not read-only. Anything else is a miss, which the Lisp
//! callers answer with GNU's own code: class-allocated and missing slots,
//! unbound values, initarg names, oclosures, type checks and signals.
//! Nothing is cached: each call reads the live class.
use super::*;

/// The layout `eieio-core.el' passes with every call (`eieio--slot-layout'),
/// read from the struct definitions at load, so no offset is a Rust constant.
pub(crate) struct SlotLayout {
    /// `cl--class''s index-table and slots offsets.
    index_table: usize,
    slots: usize,
    /// `cl-slot-descriptor''s type and props offsets.
    slot_type: usize,
    slot_props: usize,
    /// `eieio--unbound'.
    unbound: Value,
    /// The symbols `cl--class', `eieio--class', `cl-structure-class' and
    /// `:read-only'.
    class_property: Value,
    eieio_class: Value,
    struct_class: Value,
    read_only: Value,
}

impl SlotLayout {
    /// The layout the vector LAYOUT holds, or None when it is not one.
    pub(crate) fn read(cx: &Leaf<'_>, layout: Value) -> Option<SlotLayout> {
        let Some(data::Object::Vector(v)) = cx.vm.object_if(layout) else { return None };
        let offset = |i: usize| v.get(i)?.integer_value().and_then(|n| usize::try_from(n).ok());
        Some(SlotLayout {
            index_table: offset(0)?,
            slots: offset(1)?,
            slot_type: offset(2)?,
            slot_props: offset(3)?,
            unbound: *v.get(4)?,
            class_property: *v.get(5)?,
            eieio_class: *v.get(6)?,
            struct_class: *v.get(7)?,
            read_only: *v.get(8)?,
        })
    }
}

impl Leaf<'_> {
    /// OBJ's slot SLOT, its record index and OBJ's class, when OBJ is an
    /// EIEIO object or a struct and its class's index table names SLOT.
    fn eieio_slot_index(&self, obj: Value, slot: Value, layout: &SlotLayout) -> Option<(usize, Value)> {
        if self.kind(slot) != Kind::Symbol {
            return None;
        }
        let Some(data::Object::Record(fields)) = self.vm.object_if(obj) else { return None };
        let tag = *fields.first()?;
        let class = if self.kind(tag) == Kind::Record {
            tag
        } else {
            self.vm.symbol_property(tag, layout.class_property).ok()?
        };
        let Some(data::Object::Record(class_fields)) = self.vm.object_if(class) else { return None };
        let metaclass = *class_fields.first()?;
        if metaclass != layout.eieio_class && metaclass != layout.struct_class {
            return None;
        }
        let index = self.vm.eq_hash_get(*class_fields.get(layout.index_table)?, slot)?;
        let index = usize::try_from(index.integer_value()?).ok()?;
        (index >= 1 && index < fields.len()).then_some((index, class))
    }

    /// `eieio-oref''s value for OBJ's SLOT, or None for a miss.
    pub(crate) fn eieio_slot_ref(&self, obj: Value, slot: Value, layout: &SlotLayout) -> Option<Value> {
        let (index, _) = self.eieio_slot_index(obj, slot, layout)?;
        let Some(data::Object::Record(fields)) = self.vm.object_if(obj) else { return None };
        let value = fields[index];
        (value != layout.unbound).then_some(value)
    }

    /// Store VALUE in OBJ's SLOT as `eieio-oset' does when the slot's type
    /// is `t' and it is not read-only; false for a miss, nothing stored.
    pub(crate) fn eieio_slot_set(&mut self, obj: Value, slot: Value, value: Value, layout: &SlotLayout) -> bool {
        let Some((index, class)) = self.eieio_slot_index(obj, slot, layout) else { return false };
        if !self.eieio_slot_plain(class, index - 1, layout) || Vm::image_value(obj) {
            return false;
        }
        let Some(i) = obj.index_if(0).and_then(|i| i.checked_sub(1)) else { return false };
        self.vm.update_element(i, index, value).is_ok()
    }

    /// Whether CLASS's slot descriptor AT has type `t' and no non-nil
    /// `:read-only' property: `eieio--validate-slot-value' passes any value.
    fn eieio_slot_plain(&self, class: Value, at: usize, layout: &SlotLayout) -> bool {
        let Some(data::Object::Record(class_fields)) = self.vm.object_if(class) else { return false };
        let Some(&slots) = class_fields.get(layout.slots) else { return false };
        let Some(data::Object::Vector(descriptors)) = self.vm.object_if(slots) else { return false };
        let Some(&descriptor) = descriptors.get(at) else { return false };
        let Some(data::Object::Record(fields)) = self.vm.object_if(descriptor) else { return false };
        if fields.get(layout.slot_type) != Some(&Value::TRUE) {
            return false;
        }
        let Some(&props) = fields.get(layout.slot_props) else { return false };
        self.alist_value(props, layout.read_only) == Some(Value::NIL)
    }

    /// `alist-get''s value for KEY in the alist ALIST, nil when absent; None
    /// when ALIST is not a proper list.
    fn alist_value(&self, alist: Value, key: Value) -> Option<Value> {
        let mut tail = alist;
        for _ in 0..1024 {
            if tail == Value::NIL {
                return Some(Value::NIL);
            }
            if !tail.tag_is(3) {
                return None;
            }
            let (entry, rest) = self.vm.cons_pair(tail).ok()?;
            if entry.tag_is(3)
                && let Ok((car, cdr)) = self.vm.cons_pair(entry)
                && car == key
            {
                return Some(cdr);
            }
            tail = rest;
        }
        None
    }
}

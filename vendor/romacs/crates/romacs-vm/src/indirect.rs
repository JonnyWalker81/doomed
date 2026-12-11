//! GNU's indirect buffers (buffer.c `make-indirect-buffer`): a base buffer
//! and its indirect buffers share one text, its text properties, its
//! modification counts and its markers' positions, while each keeps its own
//! point, narrowing, mark, local variables and overlays.
//!
//! The shared parts live in [`Shared`] cells, one value reached from every
//! member of the family, as GNU's `struct buffer_text` is reached through
//! each member's `text` pointer. An edit through one member moves the
//! others' point and narrowing as GNU's `pt_marker`, `begv_marker` and
//! `zv_marker` move: [`Vm::family_record`] gives each other member's
//! positions anchors before the edit and [`Vm::family_fetch`] reads them
//! back after it.
use crate::coordinates::ByteOffset;
use crate::data::Object;
use crate::{Result, Value, Vm};
use std::cell::UnsafeCell;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

/// A part of a buffer's text that its indirect buffers share. A clone is
/// a new, unshared copy; only [`Shared::share`] makes another handle.
///
/// Every handle to one cell is held by a different buffer object of one
/// VM's arena (`Vm::objects`), and a reference through a handle borrows the
/// object holding it. The arena lends a mutable borrow of one object only
/// while no other object is borrowed, except through a split borrow, and
/// the one split borrow of the arena (`threaded::quiet_insert`) pairs a
/// string with a buffer. So a mutable reference to a cell's value never
/// coexists with another reference to it.
// CELL(Generic)
pub(crate) struct Shared<T>(Rc<UnsafeCell<T>>);
// SAFETY: the cell's value is SnapshotSafe, and a world image maps the Rc
// and its value back where they were.
unsafe impl<T: romacs_snapshot::SnapshotSafe> romacs_snapshot::SnapshotSafe for Shared<T> {}
/// A cell shared by several holders is walked once, as an `Rc` is.
impl<T: romacs_snapshot::Schema> romacs_snapshot::Schema for Shared<T> {
    fn walk(&self, w: &mut romacs_snapshot::Walk<'_>) {
        if w.first_share(Rc::as_ptr(&self.0).cast::<u8>() as usize) {
            w.own(std::mem::size_of::<T>() + 2 * std::mem::size_of::<usize>());
            w.value(&**self);
        }
    }
    fn any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut romacs_snapshot::Settle) {
        if s.first(Rc::as_ptr(&self.0).cast::<u8>() as usize) {
            (**self).settle(s);
        }
    }
    /// Copied once, and shared by every member of the copy's family.
    fn copy(&self, c: &mut romacs_snapshot::Copier) -> Self {
        Self(c.rc(Rc::as_ptr(&self.0).cast::<u8>() as usize, |c| Rc::new(UnsafeCell::new((**self).copy(c)))))
    }
    /// A large text copied in steps, shared once made.
    fn copy_step(&self, p: &mut romacs_snapshot::Partial, c: &mut romacs_snapshot::Copier) -> Option<Self> {
        let address = Rc::as_ptr(&self.0).cast::<u8>() as usize;
        if let Some(made) = c.rc_made(address) {
            return Some(Self(made));
        }
        let copy = (**self).copy_step(p, c)?;
        Some(Self(c.rc_keep(address, Rc::new(UnsafeCell::new(copy)))))
    }
    fn weigh(&self, budget: &mut usize) {
        (**self).weigh(budget);
    }
}

impl<T> Shared<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Rc::new(UnsafeCell::new(value)))
    }
    /// Whether this handle is the value's only one: no indirect relative
    /// shares it.
    pub(crate) fn is_unique(&self) -> bool {
        Rc::strong_count(&self.0) == 1
    }
    /// Another handle to this same value, for a new indirect buffer.
    pub(crate) fn share(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
    #[cfg(test)]
    pub(crate) fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl<T> Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: see the type's documentation.
        unsafe { &*self.0.get() }
    }
}
impl<T> DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: see the type's documentation.
        unsafe { &mut *self.0.get() }
    }
}
impl<T: Clone> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self::new((**self).clone())
    }
}
impl<T: Default> Default for Shared<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}
impl<T: std::fmt::Debug> std::fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

/// The arena index of buffer object VALUE.
fn arena(value: Value) -> Result<usize> {
    value.index(0)?.checked_sub(1).ok_or_else(|| "buffer required".into())
}

/// Other members' point and narrowing across an edit of their shared text,
/// parked in the shared store (`Buffer::park`).
pub(crate) struct FamilyMarks(Vec<usize>);

impl Vm {
    /// The arena indexes of the buffers sharing buffer INDEX's text, its
    /// base first; empty for a buffer whose text is its own alone.
    pub(crate) fn text_family(&self, index: usize) -> Vec<usize> {
        let Some(Object::Buffer(b)) = self.objects.get(index) else { return Vec::new() };
        if b.base == Value::NIL && b.indirect.is_empty() {
            return Vec::new();
        }
        let base = if b.base == Value::NIL { index } else { arena(b.base).expect("live base") };
        let Object::Buffer(base_buffer) = &self.objects[base] else { return Vec::new() };
        std::iter::once(base).chain(base_buffer.indirect.iter().map(|&v| arena(v).expect("indirect buffer"))).collect()
    }

    /// Before an edit of buffer INDEX's text: park the positions of every
    /// other buffer sharing it in the shared store, or None when no other does.
    pub(crate) fn family_record(&mut self, index: usize) -> Option<FamilyMarks> {
        let family = self.text_family(index);
        if family.is_empty() {
            return None;
        }
        let mut marks = Vec::with_capacity(family.len() - 1);
        for member in family.into_iter().filter(|&m| m != index) {
            let Object::Buffer(b) = self.objects.entry_mut(member) else { continue };
            let (r, pt) = (b.accessible(), b.point);
            let place = romacs_store::Place { point: pt.0, begv: r.start.0, zv: r.end.0 };
            b.store_mut().park(member as u32, &place);
            marks.push(member);
        }
        Some(FamilyMarks(marks))
    }

    /// After the edit `family_record` prepared: each other member's point
    /// and narrowing where the edit moved their parked places.
    pub(crate) fn family_fetch(&mut self, marks: Option<FamilyMarks>) {
        let Some(FamilyMarks(marks)) = marks else { return };
        for member in marks {
            let Object::Buffer(b) = self.objects.entry_mut(member) else { continue };
            let Some(place) = b.store_mut().unpark(member as u32) else { continue };
            b.set_view(ByteOffset(place.begv)..ByteOffset(place.zv), ByteOffset(place.point));
        }
    }

    /// Fmake_indirect_buffer's storage: a live buffer NAME sharing the text
    /// of BASE (or of BASE's own base), at BASE's point and narrowing, with
    /// a new buffer's variables. CLONE and the hooks are its caller's.
    pub(crate) fn make_indirect_buffer(&mut self, base: Value, name: &str, inhibit_hooks: bool) -> Result<Value> {
        let base = match &self.objects[arena(base)?] {
            Object::Buffer(b) if b.base != Value::NIL => b.base,
            Object::Buffer(_) => base,
            // DIVERGENCES.md VM2-INDIRECT1.
            Object::ByteBuffer(_) => return Err("VM2 has no indirect buffer of a unibyte buffer".into()),
            _ => return Err("buffer required".into()),
        };
        let Object::Buffer(b) = &self.objects[arena(base)?] else { unreachable!("base buffer") };
        let mut buffer = b.share_text();
        let mut used_owners = vec![b.overlay_owner];
        for &ind in &b.indirect {
            if let Some(Object::Buffer(ib)) = self.objects.get(arena(ind)?) {
                used_owners.push(ib.overlay_owner);
            }
        }
        while used_owners.contains(&buffer.overlay_owner)
            || b.store().overlays().owner_len(buffer.overlay_owner) > 0
        {
            buffer.overlay_owner = crate::annotations::next_overlay_owner();
        }
        buffer.base = base;
        buffer.state.inhibit_buffer_hooks = inhibit_hooks;
        let slot = self.buffer_name_slot_made(name);
        let value = self.register_buffer(buffer, name.to_owned(), slot)?;
        let Object::Buffer(b) = self.objects.entry_mut(arena(base)?) else { unreachable!("base buffer") };
        b.indirect.push(value);
        Ok(value)
    }

    /// clone_per_buffer_values (buffer.c:727) from BASE to its new indirect
    /// buffer BUFFER: the per-buffer variables, with a positioned mark
    /// remade in BUFFER and the visited file forgotten, the Lisp locals
    /// (`buffer_lisp_local_variables`, which the per-buffer store carries),
    /// the keymap and tables, and copies of the overlays.
    pub(crate) fn clone_indirect_state(&mut self, buffer: Value, base: Value) -> Result<()> {
        let Object::Buffer(from) = &self.objects[arena(base)?] else { return Err("buffer required".into()) };
        let mut per_buffer = from.per_buffer.clone();
        let (keymap, cases, syntax, category) = (from.local_keymap, from.case_tables, from.syntax_table, from.category_table);
        // copy_overlays walks the overlays in tree order: ascending start,
        // equal starts latest inserted first (overlay_order::tree_order).
        let mut overlays: Vec<(Value, u32, u32, u64)> = from.overlay_values.iter().filter_map(|(&id, &v)| {
            let r = from.store().overlays().range(id)?;
            let inserted = match self.object_if(v) {
                Some(Object::Overlay(o)) => o.inserted,
                _ => 0,
            };
            Some((v, r.start as u32, r.end as u32, inserted))
        }).collect();
        overlays.sort_by_key(|&(_, start, _, inserted)| (start, std::cmp::Reverse(inserted)));
        per_buffer.reset_visit();
        // Its list is its base's (`per_buffer_owner'): a copy of the head
        // would hold the history as it stands now, past any cut.
        per_buffer.clear_local(crate::forwarded::UNDO_LIST_PLACE);
        // Its base's labeled restrictions are its base's (editfns.c keys them by buffer).
        per_buffer.set_labeled_restrictions(Value::NIL);
        let mark = per_buffer.editor_mark();
        let Object::Buffer(to) = self.objects.entry_mut(arena(buffer)?) else { return Err("buffer required".into()) };
        to.per_buffer = per_buffer;
        to.local_keymap = keymap;
        to.case_tables = cases;
        to.syntax_table = syntax;
        to.category_table = category;
        for name in ["buffer-file-name", "buffer-file-truename", "buffer-auto-save-file-name", "buffer-backed-up", "local-minor-modes"] {
            self.set_per_buffer_of(arena(buffer)?, name, Value::NIL);
        }
        self.set_per_buffer_of(arena(buffer)?, "buffer-display-count", Value::integer(0)?);
        // A mark that points somewhere is remade in BUFFER; another marker
        // is the same object in both, as GNU copies it.
        if let Some(mark) = mark
            && let Object::Marker(m) = self.object(mark)?
            && m.buffer == base
            && let Some(anchor) = m.anchor
        {
            let (bias, at) = (m.bias, self.marker_anchors(base)?.resolve(anchor).ok_or("invalid mark")?);
            let copy = self.allocate_object(Object::Marker(Box::new(crate::annotations::Marker { buffer, anchor: None, bias, last_position: 0 })));
            let anchor = self.create_buffer_marker(buffer, 0, at, bias)?;
            let Object::Marker(m) = self.objects.entry_mut(arena(copy)?) else { unreachable!("new marker") };
            m.anchor = Some(anchor);
            let Object::Buffer(to) = self.objects.entry_mut(arena(buffer)?) else { unreachable!("indirect buffer") };
            to.per_buffer.set_editor_mark(copy);
        }
        for (overlay, start, end, _) in overlays {
            self.copy_overlay(overlay, start, end, buffer)?;
        }
        Ok(())
    }

    /// copy_overlays (buffer.c): OVERLAY, at START..END of the shared text,
    /// copied into BUFFER with its insertion types and a copy of its
    /// property list.
    fn copy_overlay(&mut self, overlay: Value, start: u32, end: u32, buffer: Value) -> Result<()> {
        let source = self.overlay(overlay)?.clone();
        if source.id.is_none() { return Ok(()); }
        let copy = self.allocate_object(Object::Overlay(Box::new(crate::annotations::Overlay {
            buffer: Value::NIL,
            id: None,
            front: source.front,
            rear: source.rear,
            properties: source.properties,
            inserted: 0,
        })));
        self.attach_overlay(copy, buffer, start, end)?;
        self.note_overlay_insertion(buffer, copy)?;
        self.overlay_changed(copy)
    }

    /// Fkill_buffer (buffer.c:2019): killing a base buffer kills its
    /// indirect buffers first.
    pub(crate) fn kill_indirect_buffers(&mut self, value: Value) -> Result<()> {
        if let Some(Object::Buffer(b)) = self.objects.get(arena(value)?)
            && b.base == Value::NIL
        {
            for indirect in b.indirect.clone() {
                self.kill_buffer_model(indirect)?;
            }
        }
        Ok(())
    }

    /// Fkill_buffer (buffer.c:2111) for an indirect buffer VALUE: it leaves
    /// its base's list and takes its markers and overlays out of the text
    /// it shared.
    pub(crate) fn leave_base(&mut self, value: Value) -> Result<()> {
        let index = arena(value)?;
        let Some(Object::Buffer(b)) = self.objects.get(index) else { return Ok(()) };
        let base = b.base;
        if base == Value::NIL {
            return Ok(());
        }
        if let Object::Buffer(base) = self.objects.entry_mut(arena(base)?) {
            base.indirect.retain(|&v| v != value);
        }
        self.detach_killed_terminal_indirect(value)?;
        let mut overlays = Vec::new();
        let mut markers = Vec::new();
        for i in self.buffer_referrers(index) {
            match &self.objects[i] {
                Object::Marker(m) if m.buffer == value => markers.extend(m.anchor),
                Object::Overlay(o) if o.buffer == value => overlays.push(Value::reference(i + 1, 0)),
                _ => {}
            }
        }
        for overlay in overlays {
            self.delete_overlay_object(overlay)?;
        }
        let Object::Buffer(b) = self.objects.entry_mut(index) else { unreachable!("indirect buffer") };
        for anchor in markers {
            let _ = crate::text::apply_store_marker(b.store_mut(), anchor, None);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinates::CharOffset;

    /// Unregister BUFFER's name and drop it from the buffer list, so only
    /// the collector's explicit roots keep it.
    fn unlist(vm: &mut Vm, name: &str) {
        let slot = vm.slot(&format!("#:vm2-buffer:{name}"));
        let buffer = vm.var(slot);
        vm.set_var(slot, Value::UNBOUND);
        vm.unlist_buffer(buffer);
    }

    #[test]
    fn indirect_buffer_keeps_its_base_and_shared_properties_through_moving_collection() {
        let mut vm = Vm::new();
        // Garbage below the buffers, so collection moves them.
        for _ in 0..64 {
            vm.allocate_object(Object::String(Box::new(crate::data::LispString::new("garbage"))));
        }
        let base = vm.create_named_buffer("gc-base", false).unwrap();
        let leaf = vm.allocate_object(Object::String(Box::new(crate::data::LispString::new("λ"))));
        let vector = vm.allocate_object(Object::Vector(vec![leaf, Value::integer(7).unwrap()]));
        let key = vm.intern_property_key("probe");
        let sv = vm.intern_store_val(vector);
        let Object::Buffer(b) = vm.objects.entry_mut(arena(base).unwrap()) else { panic!() };
        assert!(b.replace(ByteOffset(0)..ByteOffset(0), "aλЖz".as_bytes()).is_ok());
        b.prop_put(1..5, &[(crate::store_val::store_key(key), sv, romacs_store::Typed::None)], false);
        let indirect = vm.make_indirect_buffer(base, "gc-indirect", false).unwrap();
        unlist(&mut vm, "gc-base");
        unlist(&mut vm, "gc-indirect");
        let mut roots = [indirect];
        vm.collect(&mut roots);
        let Object::Buffer(i) = vm.object(roots[0]).unwrap() else { panic!("indirect buffer moved away") };
        let base = i.base;
        let Object::Buffer(b) = vm.object(base).unwrap() else { panic!("base buffer reclaimed") };
        assert!(b.shares_body(i) && b.indirect == [roots[0]]);
        // The shared properties were rewritten once, from the base.
        let sk = crate::store_val::store_key(key);
        let probe = vm.store_pool.resolve(&i.store().props_ref_at(1).unwrap().0.get(sk).unwrap().value);
        let Object::Vector(v) = vm.object(probe).unwrap() else { panic!("property value lost") };
        assert!(matches!(vm.object(v[0]).unwrap(), Object::String(s) if s.as_str() == "λ"));
        assert_eq!(v[1], Value::integer(7).unwrap());
        assert_eq!(i.slice(ByteOffset(0)..i.byte_of_char(CharOffset(4)).unwrap()).unwrap(), "aλЖz");
        // Neither rooted, both go, with their directories and the property
        // graph; what stays is the VM's own (the standard case tables).
        let live = vm.heap_objects();
        vm.collect(&mut []);
        assert_eq!(live - vm.heap_objects(), 6);
    }

    #[test]
    fn edit_through_one_member_moves_the_others_positions_as_markers() {
        let mut vm = Vm::new();
        let base = vm.create_named_buffer("pos-base", false).unwrap();
        let Object::Buffer(b) = vm.objects.entry_mut(arena(base).unwrap()) else { panic!() };
        assert!(b.replace(ByteOffset(0)..ByteOffset(0), b"0123456789").is_ok());
        let indirect = vm.make_indirect_buffer(base, "pos-indirect", false).unwrap();
        let (bi, ii) = (arena(base).unwrap(), arena(indirect).unwrap());
        let Object::Buffer(i) = vm.objects.entry_mut(ii) else { panic!() };
        assert!(i.narrow(ByteOffset(2)..ByteOffset(6)).is_ok());
        i.point = ByteOffset(2);
        // An insertion at the indirect buffer's BEGV and point leaves them
        // before it and its ZV after the text past it.
        let marks = vm.family_record(bi);
        let Object::Buffer(b) = vm.objects.entry_mut(bi) else { panic!() };
        assert!(b.replace(ByteOffset(2)..ByteOffset(2), b"ab").is_ok());
        vm.family_fetch(marks);
        let Object::Buffer(i) = &vm.objects[ii] else { panic!() };
        assert_eq!((i.accessible(), i.point), (ByteOffset(2)..ByteOffset(8), ByteOffset(2)));
        // A deletion around them collapses them to its start.
        let marks = vm.family_record(bi);
        let Object::Buffer(b) = vm.objects.entry_mut(bi) else { panic!() };
        assert!(b.replace(ByteOffset(1)..ByteOffset(9), b"").is_ok());
        vm.family_fetch(marks);
        let Object::Buffer(i) = &vm.objects[ii] else { panic!() };
        assert_eq!((i.accessible(), i.point), (ByteOffset(1)..ByteOffset(1), ByteOffset(1)));
        // The marks are gone from the shared text.
        assert!(i.store().markers().is_empty());
    }
}

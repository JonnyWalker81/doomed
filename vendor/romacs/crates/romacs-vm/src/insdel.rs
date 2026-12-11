//! insdel.c's bracket around a change of the current buffer's text:
//! prepare_to_modify_buffer's checks and the hooks they find
//! (verify_interval_modification in textprop.c, report_overlay_modification
//! in buffer.c), the storage edit with its undo records (undo.c), and whether
//! signal_after_change has anything to run. The hooks themselves run in Lisp
//! (`romacs--before-change' and `romacs--after-change' in lisp/vm/insdel.el)
//! and only when one can run: an edit with no hook and no undo-auto Lisp runs
//! no Lisp at all.
use super::*;
use crate::coordinates::{ByteOffset, CharOffset};
use crate::known::Known;
use crate::prim::Fault;
use crate::properties::Key;
use data::Object;

type Faulty<T> = std::result::Result<T, Fault>;

/// What prepare_to_modify_buffer found before a change of START..END.
pub(crate) struct Prepared {
    /// `inhibit-modification-hooks' was set: no hook runs and the mark stays.
    pub inhibited: bool,
    /// The buffer keeps undo: its undo list is not t.
    pub undo: bool,
    /// `undo-auto--undoable-change` runs first (the buffer keeps undo).
    pub undoable: bool,
    /// Some Lisp must run before the change.
    pub before: bool,
    /// The changed characters' distinct `modification-hooks' values.
    pub modification_hooks: Vec<Value>,
    /// An insertion's `insert-behind-hooks' and `insert-in-front-hooks'.
    pub behind: Value,
    pub in_front: Value,
    /// Some overlay hook would run if the change met the overlays now.
    /// When other Lisp runs first, `romacs--before-change' finds them
    /// afresh after it, as report_overlay_modification does.
    pub overlays: bool,
    /// `after-change-functions' was set (not inhibited).
    pub after: bool,
    /// Something but `before-change-functions' makes BEFORE: the undo
    /// notice, a text or overlay hook, the first-change hook, the file lock
    /// or the region save (`change::quiet_before`).
    pub others: bool,
    /// `before-change-functions' as prepare read it (nil when inhibited).
    pub hooks: Value,
}

/// An insertion at point that may skip the bracket (`Vm::quiet_insertion'): whether
/// modification hooks are inhibited, and buffer, point and modified state
/// for its undo record when undo is on.
pub(crate) struct QuietInsertion {
    inhibited: bool,
    undo: Option<(usize, i64, bool)>,
    /// `deactivate-mark`'s slot, which no watcher hears.
    deactivate: usize,
}

/// TMEM: SYMBOL is in SET, a list, or SET is any other non-nil value.
fn tmem(vm: &Vm, symbol: Value, set: Value) -> bool {
    if vm.cons_pair(set).is_err() {
        return set != Value::NIL;
    }
    let mut tail = set;
    let mut walk = annotations::TailWalk::new(set);
    while let Ok((item, next)) = vm.cons_pair(tail) {
        if item == symbol {
            return true;
        }
        tail = next;
        if walk.cycle(tail) {
            return false;
        }
    }
    false
}

impl Vm {
    fn current_buffer_value(&mut self) -> Faulty<Value> {
        self.buffer_index().map_err(Fault::Error)?;
        Ok(self.buffer_cell())
    }

    /// The current buffer's point, BEGV and ZV as character positions.
    pub(crate) fn point_extent(&mut self) -> Faulty<(i64, i64, i64)> {
        let text = self.current_text().map_err(Fault::Error)?;
        let (begv, zv) = text.bounds().map_err(Fault::Error)?;
        Ok((text.pt().map_err(Fault::Error)?, begv, zv))
    }

    /// The current buffer's point as a character position.
    pub(crate) fn point_char(&mut self) -> Faulty<i64> {
        self.current_text().and_then(crate::text_access::TextRef::pt).map_err(Fault::Error)
    }

    /// The byte offset of the current buffer's character position POSITION.
    fn change_byte(&self, buffer: Value, position: i64) -> Faulty<ByteOffset> {
        let at = usize::try_from(position - 1).map_err(|_| Fault::Error("position out of range".into()))?;
        match self.object_if(buffer) {
            Some(Object::Buffer(b)) => b.byte_of_char(CharOffset(at)).map_err(Fault::Error),
            _ => Ok(ByteOffset(at)),
        }
    }


    /// A variable's current value, nil when void.
    pub(crate) fn change_value(&mut self, slot: usize) -> Faulty<Value> {
        let value = self.variable_value(slot).map_err(Fault::Error)?;
        Ok(if value == Value::UNBOUND { Value::NIL } else { value })
    }

    fn undo_auto_bound(&mut self) -> bool {
        let slot = self.known_slot(Known::UndoAutoUndoableChange);
        !matches!(self.slots[slot].function, Value::UNBOUND | Value::NIL)
    }

    /// Whether `undo-auto--undoable-change` (simple.el) would read BUFFER's
    /// state and change nothing: BUFFER is already on
    /// `undo-auto--undoably-changed-buffers` and
    /// `undo-auto-current-boundary-timer` is set, so its `memq` finds the
    /// buffer and `undo-auto--boundary-ensure-timer` finds the timer. Only
    /// while both functions are the ones simple.el defined, which it records
    /// on their plists as `romacs--undo-auto-definition`: advice, tracing,
    /// `debug-on-entry` or a redefinition replaces the function cell, and the
    /// call is made. Reads only, through the value-cell funnel, so a change
    /// in this state hands out no slot for writing.
    fn undo_auto_quiet(&mut self, buffer: Value) -> Faulty<bool> {
        let undo_quiet_key_slot = self.known_slot(Known::RomacsUndoAutoDefinition);
        let undoable_slot = self.known_slot(Known::UndoAutoUndoableChange);
        let undo_timer_helper_slot = self.known_slot(Known::UndoAutoBoundaryEnsureTimer);
        let undo_boundary_timer_slot = self.known_slot(Known::UndoAutoCurrentBoundaryTimer);
        let undo_changed_buffers_slot = self.known_slot(Known::UndoAutoUndoablyChangedBuffers);
        let key = Value::reference(undo_quiet_key_slot + 1, 7);
        let as_defined = |vm: &Self, function: usize| {
            let slot = &vm.slots[function];
            slot.function != Value::NIL && vm.plist_read(slot.plist, key) == Some(slot.function)
        };
        if !as_defined(self, undoable_slot) || !as_defined(self, undo_timer_helper_slot) {
            return Ok(false);
        }
        if self.change_value(undo_boundary_timer_slot)? == Value::NIL {
            return Ok(false);
        }
        let mut tail = self.change_value(undo_changed_buffers_slot)?;
        let limit = self.list_limit();
        for _ in 0..limit {
            let Ok((item, next)) = self.cons_pair(tail) else { return Ok(false) };
            if item == buffer { return Ok(true); }
            tail = next;
        }
        Ok(false)
    }

    /// Whether a change of BUFFER, which keeps undo, calls
    /// `undo-auto--undoable-change`: it is defined, and the call would change
    /// something.
    fn undo_notice_due(&mut self, buffer: Value) -> Faulty<bool> {
        Ok(self.undo_auto_bound() && !self.undo_auto_quiet(buffer)?)
    }

    /// The value KEY has on the property list PLIST, read without a write;
    /// None for a malformed list.
    fn plist_read(&self, mut plist: Value, key: Value) -> Option<Value> {
        for _ in 0..self.list_limit() {
            if plist == Value::NIL { return Some(Value::NIL); }
            let (item, rest) = self.cons_pair(plist).ok()?;
            let (value, next) = self.cons_pair(rest).ok()?;
            if item == key { return Some(value); }
            plist = next;
        }
        None
    }

    /// prepare_to_modify_buffer_1 for a change of START..END of the current
    /// buffer (an insertion when they are equal), up to the Lisp it runs:
    /// barf-if-buffer-read-only, verify_interval_modification's read-only
    /// checks and hooks, and what signal_before_change would run.
    pub(crate) fn prepare_change(&mut self, start: i64, end: i64) -> Faulty<Prepared> {
        let buffer = self.current_buffer_value()?;
        let index = buffer.index(0).map_err(Fault::Error)? - 1;
        let intervals = self.buffer_has_intervals(buffer);
        let overlays = self.buffer_has_overlays(index);
        // Positions are read only for the text's intervals and overlays.
        let bytes = if intervals || overlays {
            Some((self.change_byte(buffer, start)?, self.change_byte(buffer, end)?))
        } else {
            None
        };
        let prepared = self.prepare_change_at(buffer, start, end, bytes, intervals, overlays)?;
        self.noticed(buffer, prepared)
    }

    /// PREPARED with run_undoable_change's notice when it is due.
    fn noticed(&mut self, buffer: Value, mut prepared: Prepared) -> Faulty<Prepared> {
        if prepared.undo && self.undo_notice_due(buffer)? {
            (prepared.undoable, prepared.before, prepared.others) = (true, true, true);
        }
        Ok(prepared)
    }

    /// `prepare_change` for a property change of BYTES, characters START..END
    /// of BUFFER, the current one: `add_text_properties_1` gives the text an
    /// interval tree before it prepares, so the read-only checks always run.
    pub(crate) fn prepare_property_change(&mut self, buffer: Value, start: i64, end: i64, bytes: std::ops::Range<ByteOffset>) -> Faulty<Prepared> {
        let index = buffer.object_index().map_err(Fault::Error)?;
        let overlays = self.buffer_has_overlays(index);
        let prepared = self.prepare_change_at(buffer, start, end, Some((bytes.start, bytes.end)), true, overlays)?;
        self.noticed(buffer, prepared)
    }

    /// `prepare_change` of BUFFER, the current one, given the change's BYTES
    /// when the text has INTERVALS or OVERLAYS, but for the undo notice
    /// (`noticed`).
    fn prepare_change_at(&mut self, buffer: Value, start: i64, end: i64, bytes: Option<(ByteOffset, ByteOffset)>, intervals: bool, overlays: bool) -> Faulty<Prepared> {
        #[cfg(test)]
        PREPARES.with(|n| n.set(n.get() + 1));
        let read_only_slot = self.known_slot(Known::BufferReadOnly);
        let inhibit_read_only_slot = self.known_slot(Known::InhibitReadOnly);
        let inhibit_hooks_slot = self.known_slot(Known::InhibitModificationHooks);
        let after_slot = self.known_slot(Known::AfterChangeFunctions);
        let first_slot = self.known_slot(Known::FirstChangeHook);
        let lock_pending_slot = self.known_slot(Known::WarmRestartLockPending);
        let mark_active_slot = self.known_slot(Known::MarkActive);
        let select_regions_slot = self.known_slot(Known::SelectActiveRegions);
        let before_slot = self.known_slot(Known::BeforeChangeFunctions);
        let index = buffer.index(0).map_err(Fault::Error)? - 1;
        // Before anything of the change runs: a refused claim calls the
        // primitive again once it is the turn's.
        self.claim_write(index, "text")?;
        // Fbarf_if_buffer_read_only (START).
        let read_only = self.change_value(read_only_slot)?;
        if read_only != Value::NIL
            && self.change_value(inhibit_read_only_slot)? == Value::NIL
            && match bytes {
                Some((start_byte, _)) if intervals => {
                    let plist = self.char_properties(buffer, start_byte);
                    self.text_property_in(&plist, Key::INHIBIT_READ_ONLY)? == Value::NIL
                }
                _ => true,
            }
        {
            return Err(self.text_property_signal("buffer-read-only", &[buffer]));
        }
        let undo = self.undo_list_of(index) != Value::TRUE;
        let inhibited = self.change_value(inhibit_hooks_slot)? != Value::NIL;
        let (mut behind, mut in_front, mut modification_hooks) = (Value::NIL, Value::NIL, Vec::new());
        if let Some((start_byte, end_byte)) = bytes.filter(|_| intervals) {
            if start == end {
                (behind, in_front) = self.verify_insertion(buffer, start, start_byte)?;
            } else {
                self.check_text_edit(buffer, start_byte..end_byte, read_only)?;
                if !inhibited {
                    modification_hooks = self.modification_hooks_in(buffer, start_byte..end_byte)?;
                }
            }
        }
        let mut prepared = Prepared { inhibited, undo, undoable: false, before: false, modification_hooks, behind, in_front, overlays: false, after: false, others: false, hooks: Value::NIL };
        if inhibited {
            return Ok(prepared);
        }
        if let Some((start_byte, end_byte)) = bytes.filter(|_| overlays) {
            prepared.overlays = !self.overlay_change_hooks(buffer, start_byte, end_byte)?.is_empty();
        }
        let unmodified = !self.buffer_state(buffer).map_err(Fault::Error)?.modified();
        let after = self.change_value(after_slot)?;
        prepared.after = after != Value::NIL;
        prepared.others |= !prepared.modification_hooks.is_empty()
            || prepared.overlays
            || (unmodified && self.change_value(first_slot)? != Value::NIL)
            // lock_file for a visited file's first change, or its
            // warm-restart retry.
            || self.lock_due(buffer, unmodified, lock_pending_slot)?
            // select-active-regions saves the region before it changes.
            || (self.change_value(mark_active_slot)? != Value::NIL
                && self.change_value(select_regions_slot)? != Value::NIL);
        prepared.hooks = self.change_value(before_slot)?;
        prepared.before = prepared.others || prepared.hooks != Value::NIL;
        Ok(prepared)
    }

    /// Whether a change of BUFFER locks a visited file: its base's, when
    /// indirect, names one in `buffer-file-truename' and `buffer-file-name'
    /// (insdel.c:2160-2174).
    fn change_locks_file(&mut self, buffer: Value) -> Faulty<bool> {
        let truename_slot = self.known_slot(Known::BufferFileTruename);
        let filename_slot = self.known_slot(Known::BufferFileName);
        let base = match self.object_if(buffer) { Some(Object::Buffer(b)) if b.base != Value::NIL => b.base, _ => buffer };
        let mut names = |slot| -> Faulty<bool> {
            let value = if base == buffer { self.change_value(slot)? } else { self.value_in_buffer(slot, base).map_err(Fault::Error)? };
            Ok(!matches!(value, Value::NIL | Value::UNBOUND))
        };
        Ok(names(truename_slot)? && names(filename_slot)?)
    }

    /// Whether a change of BUFFER, the current one, locks its file first:
    /// GNU's first change of a visited file, or Romacs's warm-restart retry
    /// while the base has a local `warm-restart-lock-pending'. The Lisp
    /// half's `romacs--change-lock' then decides the rest.
    pub(crate) fn change_lock_due(&mut self, buffer: Value) -> Faulty<bool> {
        let unmodified = !self.buffer_state(buffer).map_err(Fault::Error)?.modified();
        let pending = self.known_slot(Known::WarmRestartLockPending);
        self.lock_due(buffer, unmodified, pending)
    }

    /// `change_lock_due` of BUFFER, UNMODIFIED or not, PENDING the slot of
    /// `warm-restart-lock-pending`.
    fn lock_due(&mut self, buffer: Value, unmodified: bool, pending: usize) -> Faulty<bool> {
        if !unmodified {
            // No buffer has ever had the retry pending: nothing to look up.
            if self.slots[pending].localness == crate::Localness::Never { return Ok(false); }
            let base = match self.object_if(buffer) { Some(Object::Buffer(b)) if b.base != Value::NIL => b.base, _ => buffer };
            let index = base.index(0).map_err(Fault::Error)? - 1;
            if !matches!(self.local_at(index, pending), Some(Ok(_))) { return Ok(false); }
        }
        self.change_locks_file(buffer)
    }

    /// verify_interval_modification for an insertion at POSITION (byte AT):
    /// read-only text refuses it by its stickiness, and the characters
    /// around it give the insert-behind and insert-in-front hooks.
    /// Whether an insertion into BUFFER's text could find a property
    /// `verify_insertion` reads: the text has one of them or a category,
    /// or `textget` would reach one through an alias or a default.
    fn insertion_reads_properties(&self, buffer: Value) -> bool {
        let Some(Object::Buffer(b)) = self.object_if(buffer) else { return true };
        let keys = [Key::READ_ONLY, Key::CATEGORY, Key::INSERT_BEHIND_HOOKS, Key::INSERT_IN_FRONT_HOOKS];
        keys.iter().any(|&key| b.store().has_prop_key(crate::store_val::store_key(key))) || self.textget_variables() != (Value::NIL, Value::NIL)
    }
    fn verify_insertion(&mut self, buffer: Value, position: i64, at: ByteOffset) -> Faulty<(Value, Value)> {
        if !self.insertion_reads_properties(buffer) { return Ok((Value::NIL, Value::NIL)); }
        let (_, begv, zv) = self.point_extent()?;
        let after = (position < zv).then(|| self.char_properties(buffer, at));
        let before = if position > begv {
            let previous = self.change_byte(buffer, position - 1)?;
            Some(self.char_properties(buffer, previous))
        } else {
            None
        };
        let slot = self.known_slot(Known::InhibitReadOnly);
        let inhibit = self.change_value(slot)?;
        if inhibit == Value::NIL || self.cons_pair(inhibit).is_ok() {
            let (read_only, category) = (Key::READ_ONLY.symbol(), Key::CATEGORY.symbol());
            let raw = |plist: &[(Key, Value)]| plist.iter().any(|(k, v)| *k == Key::READ_ONLY && *v != Value::NIL);
            let refused = |vm: &mut Self, value: Value| -> Faulty<bool> {
                Ok(value != Value::NIL && vm.text_property_find(inhibit, |item| item == value)?.is_none())
            };
            if let Some(plist) = &after {
                let value = self.text_property_in(plist, Key::READ_ONLY)?;
                if refused(self, value)? {
                    let sticky = self.text_property_in(plist, Key::FRONT_STICKY)?;
                    if tmem(self, read_only, sticky) || (!raw(plist) && tmem(self, category, sticky)) {
                        return Err(self.text_read_only(value));
                    }
                }
            }
            if let Some(plist) = &before {
                let value = self.text_property_in(plist, Key::READ_ONLY)?;
                if refused(self, value)? {
                    let nonsticky = self.text_property_in(plist, Key::REAR_NONSTICKY)?;
                    if !tmem(self, read_only, nonsticky) && (raw(plist) || !tmem(self, category, nonsticky)) {
                        return Err(self.text_read_only(value));
                    }
                }
            }
        }
        let behind = match &before { Some(plist) => self.text_property_in(plist, Key::INSERT_BEHIND_HOOKS)?, None => Value::NIL };
        let in_front = match &after { Some(plist) => self.text_property_in(plist, Key::INSERT_IN_FRONT_HOOKS)?, None => Value::NIL };
        Ok((behind, in_front))
    }

    fn text_read_only(&mut self, value: Value) -> Fault {
        let data = if self.str_view(value).is_some() { vec![value] } else { vec![] };
        self.text_property_signal("text-read-only", &data)
    }

    pub(crate) fn buffer_has_overlays(&self, index: usize) -> bool {
        match &self.objects[index] {
            Object::Buffer(b) => !b.overlay_values.is_empty(),
            Object::ByteBuffer(b) => b.shown().is_some_and(|text| !text.overlay_values.is_empty()),
            _ => false,
        }
    }

    /// overlay_change_hooks for character positions START..END of the
    /// current buffer.
    pub(crate) fn overlay_change_hooks_at(&mut self, start: i64, end: i64) -> Faulty<Vec<(Value, Value)>> {
        let buffer = self.current_buffer_value()?;
        let index = buffer.index(0).map_err(Fault::Error)? - 1;
        if !self.buffer_has_overlays(index) {
            return Ok(Vec::new());
        }
        // Earlier hooks may have shrunk the buffer below the change's
        // original bounds; GNU still selects with those bounds.
        let z = match self.object_if(buffer) {
            Some(Object::Buffer(b)) => b.len_chars() as i64 + 1,
            Some(Object::ByteBuffer(b)) => b.len_bytes() as i64 + 1,
            _ => return Ok(Vec::new()),
        };
        if start > z || end > z {
            return self.overlay_change_hooks_beyond(buffer, start, end);
        }
        let (start, end) = (self.change_byte(buffer, start)?, self.change_byte(buffer, end)?);
        self.overlay_change_hooks(buffer, start, end)
    }

    /// report_overlay_modification for bounds past Z, in character
    /// positions: ITREE_FOREACH's selection over BEGIN..END (widened by one
    /// for an insertion; an empty overlay is met at its position) and the
    /// three hook tests, all with the original bounds and insertion flag.
    fn overlay_change_hooks_beyond(&mut self, buffer: Value, begin: i64, end: i64) -> Faulty<Vec<(Value, Value)>> {
        let Some(Object::Buffer(b)) = self.object_if(buffer) else { return Ok(Vec::new()) };
        let whole = ByteOffset(0)..ByteOffset(b.len_bytes());
        let mut spans = Vec::new();
        self.visit_overlays_in(buffer, whole, |overlay, span| spans.push((span.start, span.end, overlay))).map_err(Fault::Error)?;
        let Some(Object::Buffer(b)) = self.object_if(buffer) else { return Ok(Vec::new()) };
        let mut found = Vec::new();
        for (s, e, overlay) in spans {
            let s = b.char_of_byte(s).map_err(Fault::Error)?.0 as i64 + 1;
            let e = b.char_of_byte(e).map_err(Fault::Error)?.0 as i64 + 1;
            found.push((s, e, overlay));
        }
        found.sort_by_key(|&(s, _, _)| s);
        let insertion = begin == end;
        let (low, high) = if insertion { (begin - 1, end + 1) } else { (begin, end) };
        let names = [self.intern("insert-in-front-hooks"), self.intern("insert-behind-hooks"), self.intern("modification-hooks")];
        let mut hooks = Vec::new();
        for (s, e, overlay) in found {
            if !((low < e && s < high) || (s == e && low == s)) {
                continue;
            }
            let get = |vm: &Self, name: Value| vm.overlay_property(overlay, name).unwrap_or(Value::NIL);
            if insertion && (begin == s || end == s) {
                let prop = get(self, names[0]);
                if prop != Value::NIL { hooks.push((prop, overlay)); }
            }
            if insertion && (begin == e || end == e) {
                let prop = get(self, names[1]);
                if prop != Value::NIL { hooks.push((prop, overlay)); }
            }
            if end > s && begin < e {
                let prop = get(self, names[2]);
                if prop != Value::NIL { hooks.push((prop, overlay)); }
            }
        }
        Ok(hooks)
    }

    /// report_overlay_modification's scan before a change of START..END:
    /// each overlay's insert-in-front-hooks when an insertion is at its
    /// start, insert-behind-hooks at its end, and modification-hooks when
    /// the change overlaps it, in ascending overlay order.
    pub(crate) fn overlay_change_hooks(&mut self, buffer: Value, start: ByteOffset, end: ByteOffset) -> Faulty<Vec<(Value, Value)>> {
        let Some(b) = self.overlay_store(buffer) else { return Ok(Vec::new()) };
        if b.overlay_values.is_empty() {
            return Ok(Vec::new());
        }
        // A unibyte buffer's offsets are its characters.
        let (start, end) = if matches!(self.object_if(buffer), Some(Object::ByteBuffer(_))) {
            let byte = |at: ByteOffset| b.byte_of_char(CharOffset(at.0)).map_err(Fault::Error);
            (byte(start)?, byte(end)?)
        } else {
            (start, end)
        };
        let insertion = start == end;
        // An insertion also meets the overlays that end or start at it.
        let (low, high) = if insertion {
            let c = b.char_of_byte(start).map_err(Fault::Error)?.0;
            let low = if c > 0 { b.byte_of_char(CharOffset(c - 1)).map_err(Fault::Error)? } else { start };
            let high = if end.0 < b.len_bytes() { b.byte_of_char(CharOffset(c + 1)).map_err(Fault::Error)? } else { end };
            (low, high)
        } else {
            (start, end)
        };
        let mut found = Vec::new();
        self.visit_overlays_in(buffer, low..high, |overlay, span| found.push((span.start, span.end, overlay))).map_err(Fault::Error)?;
        found.sort_by_key(|&(s, _, _)| s);
        let names = [self.intern("insert-in-front-hooks"), self.intern("insert-behind-hooks"), self.intern("modification-hooks")];
        let mut hooks = Vec::new();
        for (s, e, overlay) in found {
            let get = |vm: &Self, name: Value| vm.overlay_property(overlay, name).unwrap_or(Value::NIL);
            if insertion && (start == s || end == s) {
                let prop = get(self, names[0]);
                if prop != Value::NIL { hooks.push((prop, overlay)); }
            }
            if insertion && (start == e || end == e) {
                let prop = get(self, names[1]);
                if prop != Value::NIL { hooks.push((prop, overlay)); }
            }
            if end > s && start < e {
                let prop = get(self, names[2]);
                if prop != Value::NIL { hooks.push((prop, overlay)); }
            }
        }
        Ok(hooks)
    }

    /// Whether signal_after_change has Lisp to run now, given whether the
    /// change met overlay hooks and (an insertion) text insert hooks.
    pub(crate) fn after_change_runs(&mut self, overlays: bool, insert_hooks: bool) -> Faulty<bool> {
        let inhibit_hooks_slot = self.known_slot(Known::InhibitModificationHooks);
        let after_slot = self.known_slot(Known::AfterChangeFunctions);
        if self.change_value(inhibit_hooks_slot)? != Value::NIL {
            return Ok(false);
        }
        Ok(overlays || insert_hooks || self.change_value(after_slot)? != Value::NIL)
    }

    /// Whether an insertion at point of the current buffer may skip the
    /// general call: the text has no intervals or overlays and is its
    /// buffer's alone, and the insertion runs no Lisp before or after it.
    /// Its before entry's twins have then run (`change::quiet_before`), so
    /// the caller has made sure its text goes in. Undo, when on, is then recorded by
    /// `quiet_inserted'.
    pub(crate) fn quiet_insertion(&mut self) -> Option<QuietInsertion> {
        // Its watchers are Lisp, and this insertion is the one that runs none.
        let (deactivate, combined) = (self.known_slot(Known::DeactivateMark), self.known_slot(Known::RomacsCombinedChanges));
        if self.variable_trapped(self.indirect_variable(deactivate)) { return None; }
        let index = self.buffer_index().ok()?;
        // Another turn's buffer: the general call parks on it.
        if !self.claim_free(index) { return None; }
        let Object::Buffer(b) = &self.objects[index] else { return None };
        if b.has_intervals() || !b.overlay_values.is_empty() { return None; }
        // An edit of shared text moves the other buffers' positions: the
        // general call does that. Decided here, before any twin runs.
        if b.base != Value::NIL || !b.indirect.is_empty() || !b.state.live { return None; }
        let interior = b.point.0 != b.len_bytes();
        // An insertion whose undo notice is due calls Lisp: it goes to the
        // general call before preparing here.
        if self.undo_list_of(index) != Value::TRUE {
            let buffer = self.current_buffer_value().ok()?;
            if self.undo_notice_due(buffer).ok()? { return None; }
        }
        let Object::Buffer(b) = &self.objects[index] else { return None };
        let at = if interior { b.char_of_byte(b.point).ok()?.0 as i64 + 1 } else { b.len_chars() as i64 + 1 };
        let unmodified = !b.state.modified();
        // No intervals or overlays, and the notice is known not due.
        let buffer = self.current_buffer_value().ok()?;
        let prepared = self.prepare_change_at(buffer, at, at, None, false, false).ok()?;
        // After hooks, and deferred changes waiting to run, are the general
        // call's. A change with neither that GNU would only record under
        // `combine-after-change-calls' calls no hook when they run.
        if prepared.after || self.changes_pending_in(combined).ok()? { return None; }
        if prepared.before {
            let mut cx = crate::prim::Leaf::new(self);
            if !crate::prim::prims::change::quiet_before(&mut cx, &prepared, at).ok()? { return None; }
        }
        let undo = (self.undo_list_of(index) != Value::TRUE).then_some((index, at, unmodified));
        Some(QuietInsertion { inhibited: prepared.inhibited, undo, deactivate })
    }

    /// The rest of a quiet insertion once its text is in: record_insert,
    /// and deactivate-mark unless modification hooks are inhibited.
    pub(crate) fn quiet_inserted(&mut self, quiet: QuietInsertion, length: usize) -> Faulty<()> {
        // insert_from_string does nothing at all for an empty string.
        if length == 0 { return Ok(()); }
        if let Some((index, point, unmodified)) = quiet.undo {
            self.record_insert(index, point, length as i64, unmodified).map_err(Fault::Error)?;
        }
        if !quiet.inhibited { self.store_deactivated(quiet.deactivate)?; }
        Ok(())
    }

    /// A quiet insertion of S at point, as the bytecode `insert` op makes
    /// one (threaded.rs `quiet_insert`): false when the insertion would run
    /// Lisp or the text is shared, for the general path.
    pub(crate) fn quiet_insert_str(&mut self, s: &str) -> Faulty<bool> {
        // A watched write waiting to run goes first, on the general path.
        if !self.mutator.deferred_writes.is_empty() { return Ok(false); }
        if s.is_empty() { return Ok(true); }
        let Some(quiet) = self.quiet_insertion() else { return Ok(false) };
        let index = self.buffer_index().map_err(Fault::Error)?;
        if matches!(&self.objects[index], Object::Buffer(t) if t.base != Value::NIL || !t.indirect.is_empty()) {
            return Ok(false);
        }
        if !self.text_at_mut(index).map_err(Fault::Error)?.quiet_insert_utf8(s, false) {
            return Ok(false);
        }
        self.quiet_inserted(quiet, s.chars().count())?;
        self.display_state.version += 1;
        Ok(true)
    }

    /// A quiet insertion of the string ARG at point, as `quiet_insert_str'
    /// makes one, BEFORE moving the markers at point past it: false for a
    /// string with properties, or an insertion that would run Lisp, for the
    /// general path.
    pub(crate) fn quiet_insert_value(&mut self, arg: Value, before: bool) -> Faulty<bool> {
        if !self.mutator.deferred_writes.is_empty() { return Ok(false); }
        let Some(Object::String(s)) = self.object_if(arg) else { return Ok(false) };
        if !s.is_utf8() || !s.properties.is_empty() { return Ok(false); }
        if s.len() == 0 { return Ok(true); }
        let Some(quiet) = self.quiet_insertion() else { return Ok(false) };
        let index = self.buffer_index().map_err(Fault::Error)?;
        let source = arg.index(0).map_err(Fault::Error)? - 1;
        // A frozen region's string is past the private table: the general path.
        if source >= self.objects.len() { return Ok(false); }
        let (target, Object::String(chars)) = self.objects.entry_mut_with(index, source) else { return Ok(false) };
        let Ok(mut text) = crate::text_access::TextMut::of(target) else { return Ok(false) };
        let length = chars.len();
        if !text.quiet_insert_utf8(chars.as_str(), before) { return Ok(false) }
        self.quiet_inserted(quiet, length)?;
        self.display_state.version += 1;
        Ok(true)
    }

    /// deactivate-mark set by a change whose hooks were not inhibited.
    pub(crate) fn mark_deactivated(&mut self) -> Faulty<()> {
        let deactivate = self.known_slot(Known::DeactivateMark);
        if self.variable_trapped(self.indirect_variable(deactivate)) || !self.mutator.deferred_writes.is_empty() {
            // REENTRY(write_from_native, held): a native writer: queued for its engine's completion, or, with no engine to complete it, its watchers hold collection (rooted_write unset)
            return self.write_from_native(crate::watchers::NativeWrite::set(deactivate, Value::TRUE));
        }
        self.store_deactivated(deactivate)
    }
    /// `mark_deactivated` where no watcher hears it, DEACTIVATE being its slot.
    fn store_deactivated(&mut self, deactivate: usize) -> Faulty<()> {
        // This buffer's own binding is t already: nothing changes. An inherited
        // t is not its own, so the write still makes the binding.
        let base = self.indirect_variable(deactivate);
        if let crate::variable_runtime::Binding::Local(local) = self.binding(base, false).map_err(Fault::Error)?
            && self.local_value(local) == Value::TRUE {
            return Ok(());
        }
        self.assign_variable(deactivate, Value::TRUE).map_err(Fault::Error)
    }

    /// Run a storage kernel on ARGS outside the engine's registers, which
    /// point into its own stack: the kernel gets the reused kernel stack, and
    /// the engine's stay traced beneath it, whatever the kernel comes to do.
    /// The bracket made its read-only checks, which GNU does not repeat.
    fn edit_kernel(&mut self, args: &[Value], run: impl FnOnce(&mut Self, usize) -> Result<Value>) -> Faulty<Value> {
        self.with_kernel_stack(args, |vm, n| {
            vm.mutator.change_prepared = true;
            let result = run(vm, n);
            vm.mutator.change_prepared = false;
            result
        })
        .map_err(Fault::Error)
    }

    /// insert_from_string_1 / insert_1_both for one `insert' argument (a
    /// non-empty string or a character) at point of the current buffer,
    /// with INHERIT (sticky properties) and BEFORE_MARKERS, after its hooks:
    /// the text, then record_insert. Returns the characters inserted.
    pub(crate) fn insert_change(&mut self, arg: Value, inherit: bool, before_markers: bool) -> Faulty<i64> {
        let buffer = self.current_buffer_value()?;
        let index = buffer.index(0).map_err(Fault::Error)? - 1;
        let unmodified = !self.buffer_state(buffer).map_err(Fault::Error)?.modified();
        let point = self.point_char()?;
        let unibyte = matches!(self.objects[index], Object::ByteBuffer(_));
        // A unibyte buffer without properties has nothing to inherit.
        let inherit = inherit && !(unibyte && !self.buffer_has_intervals(buffer));
        match (inherit, before_markers) {
            (false, false) => self.edit_kernel(&[arg], |vm, n| vm.buffer_primitive(Primitive::Insert, 0, n))?,
            (false, true) => self.edit_kernel(&[arg], |vm, n| vm.outside_quit_scope(|vm| vm.primitive(Primitive::InsertBeforeMarkers, 0, n)))?,
            (true, before) => self.edit_kernel(&[arg], |vm, n| vm.annotation_insert_inherit(0, n, before))?,
        };
        let after = self.point_char()?;
        self.record_insert(index, point, after - point, unmodified).map_err(Fault::Error)?;
        Ok(after - point)
    }

    /// `insert_change' of ARG, after its hooks, by the quiet kernel
    /// (`quiet_insert_utf8'), as a quiet insertion stores: only for a
    /// character or a property-free multibyte string into a buffer with no
    /// overlays that is its own and lives; BEFORE-MARKERS moving the markers
    /// at point past it. Text with properties takes the general kernel's
    /// storage (`Text::replace`, which gives the new text none) when the
    /// insertion neither INHERITs nor moves markers; its read-only checks
    /// were the prepare's. True once the text and its undo record are in;
    /// false, nothing done, for `insert_change'.
    pub(crate) fn insert_plain(&mut self, arg: Value, inherit: bool, before_markers: bool) -> Faulty<bool> {
        // The text, copied out of its string: short on the stack.
        let (mut short, long): ([u8; 64], String);
        let text: &str = match self.object_if(arg) {
            Some(Object::String(s)) if s.is_utf8() && s.properties.is_empty() && s.as_str().len() <= 64 => {
                let n = s.as_str().len();
                short = [0; 64];
                short[..n].copy_from_slice(s.as_str().as_bytes());
                std::str::from_utf8(&short[..n]).map_err(|e| Fault::Error(e.to_string()))?
            }
            Some(Object::String(s)) if s.is_utf8() && s.properties.is_empty() => { long = s.as_str().to_owned(); &long }
            Some(_) => return Ok(false),
            None => match arg.integer_value().and_then(|c| u32::try_from(c).ok()).and_then(char::from_u32) {
                Some(c) => { short = [0; 64]; c.encode_utf8(&mut short) }
                None => return Ok(false),
            },
        };
        let index = self.buffer_index().map_err(Fault::Error)?;
        let Object::Buffer(b) = &self.objects[index] else { return Ok(false) };
        let propertied = b.has_intervals();
        if (propertied && (inherit || before_markers)) || !b.overlay_values.is_empty() || b.base != Value::NIL || !b.indirect.is_empty() || !b.state.live {
            return Ok(false);
        }
        let unmodified = !b.state.modified();
        let point = self.point_char()?;
        let mut target = self.text_at_mut(index).map_err(Fault::Error)?;
        let at = target.read().point();
        let stored = if propertied { target.replace(at..at, text.as_bytes()).is_ok() } else { target.insert_utf8_at_point(text, before_markers) };
        if !stored { return Ok(false); }
        #[cfg(test)]
        PLAIN_INSERTS.with(|n| n.set(n.get() + 1));
        self.display_state.version += 1;
        if self.undo_list_of(index) != Value::TRUE {
            self.record_insert(index, point, text.chars().count() as i64, unmodified).map_err(Fault::Error)?;
        }
        Ok(true)
    }

    /// Whether an insertion in the current buffer may bring its properties as
    /// runs (`insert_prepared'): a multibyte buffer sharing its text with no
    /// other, whose `deactivate-mark' no watcher hears.
    pub(crate) fn takes_prepared(&mut self) -> Faulty<bool> {
        let index = self.buffer_index().map_err(Fault::Error)?;
        let deactivate = self.known_slot(Known::DeactivateMark);
        Ok(matches!(self.objects[index], Object::Buffer(_))
            && self.text_family(index).is_empty()
            && !self.variable_trapped(self.indirect_variable(deactivate)))
    }

    /// `insert_change` of TEXT, in GNU's internal form, with RUNS its
    /// properties (`Properties::graft`), made by the caller of values it
    /// interned, UNINTERNED when a key of theirs is a collectible symbol, in
    /// a buffer that `takes_prepared`, after its hooks, BEFORE the markers
    /// there or after. Returns the characters inserted.
    pub(crate) fn insert_prepared(&mut self, text: &[u8], runs: Vec<(usize, romacs_store::PropSet<crate::store_val::StoreVal>)>, uninterned: bool, before: bool) -> Faulty<i64> {
        let buffer = self.current_buffer_value()?;
        let index = buffer.index(0).map_err(Fault::Error)? - 1;
        let unmodified = !self.buffer_state(buffer).map_err(Fault::Error)?.modified();
        let point = self.point_char()?;
        self.edit_kernel(&[], |vm, _| {
            let mut target = vm.text_at_mut(index)?;
            let at = target.read().point();
            target.replace_with_bias(at..at, text, before)?;
            if runs.iter().any(|(_, set)| !set.is_empty()) {
                let store_runs = romacs_store::Runs::from_runs(runs);
                if let Object::Buffer(t) = vm.objects.entry_mut(index) {
                    t.prop_splice(at.0..at.0 + text.len(), store_runs, uninterned);
                }
            }
            vm.display_state.version += 1;
            Ok(Value::NIL)
        })?;
        let after = self.point_char()?;
        self.record_insert(index, point, after - point, unmodified).map_err(Fault::Error)?;
        Ok(after - point)
    }

    /// del_range_2 for FROM..TO of the current buffer after its hooks:
    /// record_delete with marker adjustments, then the deletion. Returns the
    /// deleted text (with properties) when EXTRACT or undo needed it, else nil.
    /// FROM outside the accessible region (the hooks narrowed it) is refused
    /// before anything is recorded, as make_buffer_string_both's
    /// next-property-change refuses it in GNU (VM2-EDIT-HOOKS1).
    pub(crate) fn delete_change(&mut self, from: i64, to: i64, extract: bool) -> Faulty<Value> {
        let buffer = self.current_buffer_value()?;
        let index = buffer.index(0).map_err(Fault::Error)? - 1;
        let (_, begv, zv) = self.point_extent()?;
        if from < begv || from > to || to > zv {
            let position = Value::integer(from).map_err(Fault::Error)?;
            return Err(self.text_property_signal("args-out-of-range", &[position, position]));
        }
        let recording = self.undo_list_of(index) != Value::TRUE;
        let text = if extract || recording { self.buffer_text(buffer, from, to)? } else { Value::NIL };
        if recording {
            self.record_delete(index, from, text, true).map_err(Fault::Error)?;
        }
        let (from_v, to_v) = (Value::integer(from).map_err(Fault::Error)?, Value::integer(to).map_err(Fault::Error)?);
        self.edit_kernel(&[from_v, to_v], |vm, n| vm.buffer_primitive(Primitive::DeleteRegion, 0, n))?;
        Ok(text)
    }

    /// replace_range (insdel.c:1463) of FROM..TO of the current buffer by
    /// TEXT after its hooks, inheriting no properties. The old text's
    /// markers go to FROM and those at TO follow the new text, as
    /// adjust_markers_for_replace moves them (an empty FROM..TO is an
    /// insertion); point moves as such a marker would after FROM, and at TO
    /// as for an insertion. Undo gets record_insert and record_delete
    /// without marker adjustments, MODIFF one increment for the whole
    /// change. Returns FROM, TO and the characters inserted as the change
    /// used them, or None when nothing changed.
    pub(crate) fn replace_change(&mut self, from: i64, to: i64, text: Value) -> Faulty<Option<(i64, i64, i64)>> {
        let buffer = self.current_buffer_value()?;
        let index = buffer.index(0).map_err(Fault::Error)? - 1;
        let (point, begv, zv) = self.point_extent()?;
        let from = from.max(begv);
        let to = to.min(zv).max(from);
        let inserted = self.str_view(text).ok_or_else(|| Fault::Wrong("stringp", text))?.chars().count() as i64;
        if from == to && inserted == 0 {
            return Ok(None);
        }
        // A unibyte buffer takes the text as bytes (`unibyte_text'),
        // converted before undo records anything.
        let bytes = match self.objects[index] {
            Object::ByteBuffer(_) => Some(self.unibyte_text(text).map_err(Fault::Error)?),
            _ => None,
        };
        // Text a multibyte buffer cannot hold is refused, named at the
        // position it would have from FROM, before undo records anything
        // or point moves.
        if bytes.is_none() && let Some(view) = self.str_view(text).filter(|view| view.is_multibyte()) {
            crate::text::check_held(view.bytes(), from as usize).map_err(Fault::Error)?;
        }
        if self.undo_list_of(index) != Value::TRUE {
            let unmodified = !self.buffer_state(buffer).map_err(Fault::Error)?.modified();
            let deletion = self.buffer_text(buffer, from, to)?;
            self.record_insert(index, to, inserted, unmodified).map_err(Fault::Error)?;
            self.record_delete(index, from, deletion, false).map_err(Fault::Error)?;
        }
        let modification = *self.buffer_state(buffer).map_err(Fault::Error)?.modification;
        if let Some(bytes) = bytes {
            // ByteBuffer::replace moves the saved positions as
            // adjust_markers_for_replace does.
            let (a, z) = (self.change_byte(buffer, from)?, self.change_byte(buffer, to)?);
            let emptied = self
                .text_at_mut(index)
                .map_err(Fault::Error)?
                .replace_emptied(a..z, &bytes)
                .map_err(Fault::Error)?;
            self.evaporate_overlays(buffer, emptied).map_err(Fault::Error)?;
            self.display_state.version += 1;
        } else {
            self.replace_text(buffer, from, to, text, inserted)?;
        }
        let state = self.buffer_state_mut(buffer).map_err(Fault::Error)?;
        *state.modification = modification;
        state.modification.changed((to - from + inserted) as usize, true);
        let point = if from < point || point == to { point + from + inserted - point.min(to) } else { point };
        self.set_change_point(buffer, point)?;
        Ok(Some((from, to, inserted)))
    }

    /// Inserting TEXT at TO before its markers, then deleting FROM..TO,
    /// moves markers and overlay ends as adjust_markers_for_replace does.
    fn replace_text(&mut self, buffer: Value, from: i64, to: i64, text: Value, inserted: i64) -> Faulty<()> {
        self.set_change_point(buffer, to)?;
        if inserted > 0 {
            if from < to {
                self.edit_kernel(&[text], |vm, n| vm.outside_quit_scope(|vm| vm.primitive(Primitive::InsertBeforeMarkers, 0, n)))?;
            } else {
                self.edit_kernel(&[text], |vm, n| vm.buffer_primitive(Primitive::Insert, 0, n))?;
            }
        }
        if from < to {
            let (from_v, to_v) = (Value::integer(from).map_err(Fault::Error)?, Value::integer(to).map_err(Fault::Error)?);
            self.edit_kernel(&[from_v, to_v], |vm, n| vm.buffer_primitive(Primitive::DeleteRegion, 0, n))?;
        }
        Ok(())
    }

    fn set_change_point(&mut self, buffer: Value, position: i64) -> Faulty<()> {
        let at = self.change_byte(buffer, position)?;
        let index = buffer.index(0).map_err(Fault::Error)? - 1;
        self.text_at_mut(index).map_err(Fault::Error)?.set_point(at);
        Ok(())
    }

    /// make_buffer_string_both with properties: FROM..TO of BUFFER.
    /// insdel.c modify_text's bookkeeping once its before hooks ran: the
    /// first change's undo entry when the buffer was unmodified, then the
    /// modification counts advanced for FROM..TO, even when no text changes.
    pub(crate) fn modify_text(&mut self, from: i64, to: i64) -> Faulty<()> {
        let buffer = self.current_buffer_value()?;
        if !self.buffer_state(buffer).map_err(Fault::Error)?.modified() { self.record_first_change().map_err(Fault::Error)?; }
        self.buffer_state_mut(buffer).map_err(Fault::Error)?.modification.changed((to - from).max(0) as usize, true);
        Ok(())
    }
    pub(crate) fn buffer_text(&mut self, buffer: Value, from: i64, to: i64) -> Faulty<Value> {
        self.buffer_string(buffer, from, to, true)
    }
    /// FROM..TO of BUFFER as a string without its text properties.
    pub(crate) fn buffer_plain_text(&mut self, buffer: Value, from: i64, to: i64) -> Faulty<Value> {
        self.buffer_string(buffer, from, to, false)
    }
    fn buffer_string(&mut self, buffer: Value, from: i64, to: i64, properties: bool) -> Faulty<Value> {
        let (a, b) = (self.change_byte(buffer, from)?, self.change_byte(buffer, to)?);
        let index = buffer
            .index_if(0)
            .and_then(|i| i.checked_sub(1))
            .ok_or_else(|| Fault::Error("buffer required".into()))?;
        let object = self
            .text_substring_object(index, a..b, properties)
            .map_err(Fault::Error)?;
        Ok(self.allocate_object(object))
    }

    /// record_marker_adjustments for the deletion of characters FROM..TO of
    /// buffer INDEX's text: each marker of the buffers sharing it that the
    /// deletion moves, with the adjustment reinserting the text would undo,
    /// the last attached first as GNU's marker chain lists them. A marker at
    /// FROM that stays, or at TO that advances, moves by nothing and is not
    /// listed, so only what is listed is gathered.
    pub(crate) fn marker_adjustments(&mut self, index: usize, from: i64, to: i64) -> Result<Vec<(Value, i64)>> {
        let Object::Buffer(b) = &self.objects[index] else { return Ok(Vec::new()) };
        let (a, z) = (b.byte_of_char(CharOffset((from - 1) as usize))?.0, b.byte_of_char(CharOffset((to - 1) as usize))?.0);
        let mut inside = b.store().markers().between(a, z);
        if inside.is_empty() { return Ok(Vec::new()); }
        inside.sort_unstable_by_key(|&(anchor, ..)| anchor);
        let (one, shared) = ([index], self.text_family(index));
        let family: &[usize] = if shared.is_empty() { &one } else { &shared };
        self.referrers();
        let Object::Buffer(b) = &self.objects[index] else { unreachable!("buffer above") };
        let markers = b.store().markers();
        // (birth, marker, byte, advances). A marker that moved between the
        // family's buffers is in each chain, so each chain gives only its
        // own buffer's; a chain may still list one twice.
        let mut moved = Vec::new();
        for &owner in family {
            let buffer = Value::reference(owner + 1, 0);
            for &i in self.referrer_chain(owner) {
                let Some(Object::Marker(m)) = self.objects.get(i) else { continue };
                if m.buffer != buffer { continue; }
                let Some((anchor, at)) = m.anchor.and_then(|anchor| inside.binary_search_by_key(&anchor, |&(id, ..)| id).ok().map(|k| (anchor, inside[k].1))) else { continue };
                let advances = m.bias == romacs_store::Bias::Right;
                if at == if advances { z } else { a } { continue; }
                moved.push((markers.birth(anchor).unwrap_or(0), Value::reference(i + 1, 0), at, advances));
            }
        }
        // An edit's holds are GNU's temporary markers (`change_hold'), in
        // the chain while its hooks run and freed after: each the deletion
        // moves is recorded as a marker in no buffer.
        let mut held = Vec::new();
        for anchor in self.held_anchors(family) {
            if let Some(at) = markers.resolve(anchor) && at > a && at <= z {
                held.push((markers.birth(anchor).unwrap_or(0), at));
            }
        }
        for (birth, at) in held {
            let marker = self.allocate_object(Object::Marker(Box::new(crate::annotations::Marker {
                buffer: Value::NIL, anchor: None, bias: romacs_store::Bias::Left, last_position: 0,
            })));
            moved.push((birth, marker, at, false));
        }
        if moved.is_empty() {
            return Ok(Vec::new());
        }
        moved.sort_unstable_by_key(|&(birth, marker, ..)| (std::cmp::Reverse(birth), marker.0));
        moved.dedup_by_key(|&mut (_, marker, ..)| marker);
        let Object::Buffer(b) = &self.objects[index] else { unreachable!("buffer above") };
        moved.into_iter().map(|(_, marker, at, advances)| {
            let position = b.char_of_byte(ByteOffset(at))?.0 as i64 + 1;
            Ok((marker, if advances { to } else { from } - position))
        }).collect()
    }
}

#[cfg(test)]
mod kernel_tests {
    use crate::{Value, Vm};

    /// A kernel runs outside the engine's registers, which stay traced beneath
    /// it: what only they hold outlives a collection there.
    #[test]
    fn an_engines_registers_are_traced_under_a_kernel() {
        let mut vm = Vm::new();
        vm.set_gc_stress(0);
        let held = vm.alloc_cons(Value::NIL, Value::NIL);
        vm.mutator.stack.test_vec().push(held);
        assert!(vm.edit_kernel(&[], |vm, _| { vm.collect(&mut []); Ok(Value::NIL) }).is_ok());
        assert_eq!(vm.mutator.stack.test_vec().pop(), Some(held));
        assert!(!vm.conses.is_free(held.index(3).unwrap()), "the engine's register lost what it held");
    }
}

#[cfg(test)]
thread_local! {
    /// The edit preparations this thread has made (`prepare_change_at`).
    static PREPARES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
thread_local! {
    /// The general call's insertions stored by the quiet kernel
    /// (`Vm::insert_plain`).
    static PLAIN_INSERTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// The general call's quiet-kernel insertions on this thread so far.
#[cfg(test)]
pub(crate) fn plain_inserts() -> usize {
    PLAIN_INSERTS.with(std::cell::Cell::get)
}
/// The edit preparations this thread has made so far.
#[cfg(test)]
pub(crate) fn prepares() -> usize {
    PREPARES.with(std::cell::Cell::get)
}

impl Vm {
    /// Whether a native write of the variable S names would be a plain
    /// store: no watcher hears it, and no watched write waits before it.
    #[inline]
    pub(crate) fn typing_variable_plain(&mut self, s: Known) -> bool {
        let slot = self.known_slot(s);
        self.mutator.deferred_writes.is_empty() && !self.variable_trapped(self.indirect_variable(slot))
    }

    /// Whether the function S names is still its world's own: defined and
    /// not written since the world was restored (`romacs--written-p' nil).
    #[inline]
    pub(crate) fn typing_function_own(&mut self, s: Known) -> bool {
        let slot = self.known_slot(s);
        let cell = &self.slots[slot];
        !cell.written_since_restore && cell.function != Value::UNBOUND && cell.function != Value::NIL
    }
}

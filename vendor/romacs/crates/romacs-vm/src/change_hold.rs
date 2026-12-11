//! What a primitive holds across the Lisp it calls, kept as entries of
//! the binding stack so that every exit from their activation releases them:
//! a traversal's cursor (`Vm::map_cursors`), and for an edit
//! a position, as GNU's preserve and start/end markers (insdel.c
//! PRESERVE_VALUE, PRESERVE_START_END), a hook variable to reset should
//! a hook escape (reset_var_on_error), and the current buffer, with its
//! point or alone (record_unwind_protect_excursion,
//! record_unwind_current_buffer). Each is a binding of HOLD, an internal
//! variable no Lisp reads: its saved value is the payload (a position's
//! anchor or a cursor's index in a fixnum, the hook's symbol, nil once
//! disarmed, an excursion's marker or the buffer) and its owner the
//! position's buffer, or t for a cursor. A primitive's
//! body pushes them as it asks for a Lisp call (`Vm::bind_for_step`), and the activation that
//! call opens unbinds them on return and on escape (`unbind_one`).
use crate::*;
use data::Object;
use romacs_store::{AnchorId, Bias};

pub(crate) const HOLD: &str = "#:romacs-change-hold";
pub(crate) const HOLD_ORIGIN: u32 = 2;

impl Vm {
    /// Bind SLOT to VALUE for the continuation activation the next
    /// `Step::Call` opens, as GNU's specbind. False, with nothing done, when
    /// a watcher would hear it or it is a constant: the caller's Lisp does it.
    pub(crate) fn bind_for_step(&mut self, slot: usize, value: Value) -> Result<bool> {
        if self.variable_trapped(self.indirect_variable(slot)) || self.protected_variable_slot(slot) {
            return Ok(false);
        }
        // Counted before the store, which may fail with the binding made.
        self.mutator.step_bound += 1;
        // REENTRY(bind_variable, clean): a variable no watcher hears: it runs no Lisp
        self.bind_variable(slot, value)?;
        Ok(true)
    }

    /// Unbind what this step bound for an activation it does not open after
    /// all (its body is done): no Lisp has run since, so no watcher hears it.
    pub(crate) fn unbind_unused(&mut self) -> Result<()> {
        for _ in 0..std::mem::take(&mut self.mutator.step_bound) {
            // REENTRY(unbind_one, clean): bindings of variables no watcher hears, and holds: it runs no Lisp
            self.unbind_one()?;
        }
        Ok(())
    }

    fn push_hold(&mut self, payload: Value, owner: Value) {
        self.mutator.step_bound += 1;
        // HOST(dynamic:saved): an edit's hold, released as the binding ends
        self.mutator.dynamic.push((self.known_captured(crate::known::Known::ChangeHold), payload, owner, Let::Plain));
    }

    /// Hold POSITION of the current buffer as a left-biased anchor for the
    /// next `Step::Call`'s activation: the hold's index, or None in a
    /// unibyte buffer, whose positions stay as they are.
    pub(crate) fn hold_position(&mut self, position: i64) -> Result<Option<usize>> {
        let buffer = self.buffer_cell();
        let index = self.buffer_index()?;
        let byte = {
            let Object::Buffer(b) = &self.objects[index] else { return Ok(None) };
            // As `copy-marker', clipped to the whole buffer.
            let at = (position - 1).clamp(0, b.len_chars() as i64) as usize;
            b.byte_of_char(coordinates::CharOffset(at))?.0
        };
        let anchor = self.create_buffer_marker(buffer, HOLD_ORIGIN, byte, Bias::Left)?;
        let at = self.mutator.dynamic.len();
        self.push_hold(Value::integer(i64::from(anchor.serial))?, buffer);
        Ok(Some(at))
    }

    /// Hold the current buffer and its point for the next `Step::Call`'s
    /// activation, as record_unwind_protect_excursion: unbinding makes them
    /// current again, unless the buffer was killed meanwhile.
    pub(crate) fn hold_excursion(&mut self) -> Result<()> {
        let data = self.save_excursion_data()?;
        self.push_hold(data, Value::NIL);
        Ok(())
    }

    /// Hold the current buffer for the next `Step::Call`'s activation, as
    /// record_unwind_current_buffer: unbinding makes it current again,
    /// unless it was killed meanwhile.
    pub(crate) fn hold_current_buffer(&mut self) {
        let buffer = self.buffer_cell();
        self.push_hold(buffer, Value::NIL);
    }

    /// Hold the traversal cursor fixnum INDEX names for the next
    /// `Step::Call`'s activation: its return or escape closes the cursor.
    pub(crate) fn hold_cursor(&mut self, index: Value) {
        self.push_hold(index, Value::TRUE);
    }

    /// The anchors of the positions held in BUFFERS, by object index.
    pub(crate) fn held_anchors(&self, buffers: &[usize]) -> Vec<AnchorId> {
        let hold = self.known_captured(crate::known::Known::ChangeHold);
        // HOST(dynamic:saved): reads the holds' anchors, no saved value
        self.mutator.dynamic.iter()
            .filter(|&&(slot, _, owner, _)| slot == hold && owner.index_if(0).is_some_and(|i| buffers.iter().any(|&b| i == b + 1)))
            .filter_map(|&(_, payload, ..)| Some(AnchorId { origin: HOLD_ORIGIN, serial: u32::try_from(payload.integer_value()?).ok()? }))
            .collect()
    }

    /// The position the hold at AT has moved to (marker_position).
    pub(crate) fn held_position(&self, at: usize) -> Result<i64> {
        // HOST(dynamic:saved): a hold's payload is its anchor, not a saved value
        let (_, payload, buffer, _) = self.mutator.dynamic[at];
        let serial = u32::try_from(payload.integer_value().ok_or("a held anchor")?).map_err(|_| "a held anchor")?;
        let anchor = AnchorId { origin: HOLD_ORIGIN, serial };
        let Some(Object::Buffer(b)) = self.object_if(buffer).filter(|_| self.live_buffer_value(buffer)) else {
            return Err("Marker does not point anywhere".into());
        };
        let byte = b.store().markers().resolve(anchor).ok_or("Marker does not point anywhere")?;
        Ok(b.char_of_byte(coordinates::ByteOffset(byte))?.0 as i64 + 1)
    }

    /// Reset HOOK's binding to nil should the next `Step::Call`'s activation
    /// escape: the hold's index, for `disarm_reset`.
    pub(crate) fn hold_reset(&mut self, hook: Value) -> usize {
        let at = self.mutator.dynamic.len();
        self.push_hold(hook, Value::NIL);
        at
    }

    /// The hook ran to its end: its reset at AT does nothing.
    pub(crate) fn disarm_reset(&mut self, at: usize) {
        // HOST(dynamic:saved): a reset's payload, disarmed; no variable's saved value
        self.mutator.dynamic[at].1 = Value::NIL;
    }

    /// `unbind_one` of a hold: an anchor goes, and an armed reset stores
    /// nil in its hook's binding where it now is, as GNU's `*location =
    /// Qnil` does, which no watcher hears.
    pub(crate) fn release_hold(&mut self, payload: Value, owner: Value) -> Result<()> {
        // Unbinding runs in an escape too, where it must not fail: a killed
        // buffer's excursion or current buffer is let go.
        if owner == Value::TRUE {
            if let Some(index) = payload.integer_value() { self.map_cursors.close(index as usize); }
            return Ok(());
        }
        match self.object_if(payload) {
            Some(Object::Marker(m)) => {
                if self.live_buffer_value(m.buffer) { self.restore_excursion_data(payload)?; }
                return Ok(());
            }
            Some(Object::Buffer(_) | Object::ByteBuffer(_)) => {
                if self.live_buffer_value(payload) { self.set_buffer_cell(payload); }
                return Ok(());
            }
            _ => {}
        }
        if let Some(bits) = payload.integer_value() {
            if let Ok(serial) = u32::try_from(bits)
                && self.live_buffer_value(owner)
                && let Ok(index) = owner.index(0)
                && let Object::Buffer(b) = self.objects.entry_mut(index - 1) {
                let _ = crate::text::apply_store_marker(b.store_mut(), AnchorId { origin: HOLD_ORIGIN, serial }, None);
            }
            return Ok(());
        }
        let Some(index) = payload.index_if(7) else { return Ok(()) };
        self.assign_variable(index - 1, Value::NIL)
    }
}

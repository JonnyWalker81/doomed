//! What insdel.c's protocol finds due around a change of the current
//! buffer, read natively for the protocol's entries (prims/change.rs):
//! each answer is GNU's own test, read live where GNU reads it.
use crate::*;
use data::Object;
use prim::Fault;

type Faulty<T> = std::result::Result<T, Fault>;

impl Vm {
    /// The current buffer is unmodified (SAVE_MODIFF >= MODIFF).
    pub(crate) fn change_unmodified(&mut self) -> Faulty<bool> {
        let buffer = self.buffer_cell();
        Ok(!self.buffer_state(buffer).map_err(Fault::Error)?.modified())
    }

    /// Whether `inhibit-modification-hooks' is set.
    pub(crate) fn change_inhibited(&mut self) -> Faulty<bool> {
        let slot = self.known_slot(Known::InhibitModificationHooks);
        Ok(self.change_value(slot)? != Value::NIL)
    }

    /// prepare_to_modify_buffer_1's region save is due: the mark is active
    /// and set, `saved-region-selection' is nil, and `select-active-regions'
    /// asks for it under `transient-mark-mode' (`only' for a temporary one).
    pub(crate) fn selection_due(&mut self) -> Faulty<bool> {
        let mark_active_slot = self.known_slot(Known::MarkActive);
        let saved_selection_slot = self.known_slot(Known::SavedRegionSelection);
        let select_regions_slot = self.known_slot(Known::SelectActiveRegions);
        let transient_mark_slot = self.known_slot(Known::TransientMarkMode);
        if self.change_value(mark_active_slot)? == Value::NIL { return Ok(false); }
        let buffer = self.buffer_cell();
        let marked = self.buffer_mark_value(buffer)
            .is_some_and(|mark| matches!(self.object_if(mark), Some(Object::Marker(m)) if m.buffer != Value::NIL));
        // A void `saved-region-selection' (no simple.el) asks for none.
        let saved = self.variable_value(saved_selection_slot).map_err(Fault::Error)?;
        if !marked || saved != Value::NIL { return Ok(false); }
        // GNU's simple.el always sets the extractor; one that is nil saves
        // nothing (no simple.el), as the Lisp bracket did.
        let extract = self.slot("region-extract-function");
        if self.change_value(extract)? == Value::NIL { return Ok(false); }
        let select = self.change_value(select_regions_slot)?;
        let transient = self.change_value(transient_mark_slot)?;
        let only = Value::reference(self.slot("only") + 1, 7);
        Ok(if select == only {
            self.cons_pair(transient).is_ok_and(|(head, _)| head == only)
        } else {
            select != Value::NIL && transient != Value::NIL
        })
    }

    /// signal_after_change defers the current buffer's change under
    /// `combine-after-change-calls': `before-change-functions' is nil or
    /// only a local `syntax-ppss-flush-cache' over a nil default, and the
    /// buffer has no overlays.
    pub(crate) fn after_change_deferred(&mut self) -> Faulty<bool> {
        let combine_slot = self.known_slot(Known::CombineAfterChangeCalls);
        let before_slot = self.known_slot(Known::BeforeChangeFunctions);
        if self.change_value(combine_slot)? == Value::NIL { return Ok(false); }
        let before = self.change_value(before_slot)?;
        if before != Value::NIL && !self.only_ppss_flush(before, before_slot)? { return Ok(false); }
        let index = self.buffer_index().map_err(Fault::Error)?;
        Ok(!self.buffer_has_overlays(index))
    }

    /// BEFORE, the value of `before-change-functions' (at SLOT), is
    /// (t syntax-ppss-flush-cache) over a nil default.
    fn only_ppss_flush(&mut self, before: Value, slot: usize) -> Faulty<bool> {
        let Ok((head, rest)) = self.cons_pair(before) else { return Ok(false) };
        let Ok((member, tail)) = self.cons_pair(rest) else { return Ok(false) };
        let flush = Value::reference(self.slot("syntax-ppss-flush-cache") + 1, 7);
        Ok(head == Value::TRUE && member == flush && tail == Value::NIL
            && matches!(self.default_value(slot).map_err(Fault::Error)?, Value::NIL | Value::UNBOUND))
    }

    /// Changes deferred under `combine-after-change-calls' wait to be run
    /// (the Lisp half's queue, void before it is installed).
    pub(crate) fn after_changes_pending(&mut self) -> Faulty<bool> {
        let slot = self.known_slot(Known::RomacsCombinedChanges);
        self.changes_pending_in(slot)
    }

    /// `after_changes_pending`, SLOT the queue's.
    pub(crate) fn changes_pending_in(&mut self, slot: usize) -> Faulty<bool> {
        // The Lisp half's own plain variable, void until it is installed:
        // never buffer-local, its value cell is its value.
        if self.slots[slot].localness == crate::Localness::Never {
            return Ok(!matches!(self.var(slot), Value::NIL | Value::UNBOUND));
        }
        Ok(self.change_value(slot)? != Value::NIL)
    }
}

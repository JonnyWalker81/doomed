//! `primitive-undo`'s common entries, applied natively: a point (POS) and a
//! deletion's (TEXT . POS) with its (MARKER . ADJUSTMENT) records, as
//! simple.el applies them, while each reinsertion is one that runs no Lisp
//! (`quiet_insert_value`). The first entry that is anything else, or would
//! run Lisp or signal, is left at the head of the list for simple.el's
//! loop, which applies it as before, so what a hook or an error sees is
//! what it always saw.  So is one whose marker records run past
//! `MARKER_RECORDS` (a circular tail; the loop's own walk answers C-g) or end
//! in a dotted tail, which simple.el signals on before it inserts.
use crate::data::Object;
use crate::prim::Fault;
use crate::{Value, Vm};
use crate::quit::Steps;

type Faulty<T> = std::result::Result<T, Fault>;

/// The most (MARKER . ADJUSTMENT) records read after one deletion.
const MARKER_RECORDS: usize = 4096;

/// The (MARKER . ADJUSTMENT) records after a (TEXT . POS) entry.
struct Adjustments {
    /// The records whose marker is in this buffer at the deletion, oldest
    /// first: simple.el pushes them, and adjusts the newest first.
    valid: Vec<(Value, i64)>,
    /// The list after the records.
    rest: Value,
}

impl Vm {
    /// Apply the leading entries of LIST that `primitive-undo` would apply
    /// without running Lisp, and return the rest of it.
    pub(crate) fn undo_quietly(&mut self, mut list: Value) -> Faulty<Value> {
        let mut steps = Steps::default();
        while let Some((entry, rest)) = self.cons_pair_if(list) {
            if steps.tick() { self.native_poll()?; }
            let next = match entry.integer_value() {
                Some(_) => crate::point_reads::goto_char(self, entry).map(|_| rest),
                None => self.undo_reinsert(entry, rest)?,
            };
            let Some(next) = next else { break };
            list = next;
        }
        Ok(list)
    }

    /// Reinsert a (TEXT . POS) ENTRY followed by REST, as simple.el does:
    /// the list after its marker records, or None, having changed nothing
    /// but point, when it is not one a quiet insertion can put back. A
    /// move in another turn's buffer is no quiet one either: the general
    /// `goto-char` parks on it.
    fn undo_reinsert(&mut self, entry: Value, rest: Value) -> Faulty<Option<Value>> {
        let Some((text, pos)) = self.cons_pair_if(entry) else { return Ok(None) };
        let (Some(pos), Some(Object::String(_))) = (pos.integer_value(), self.object_if(text)) else { return Ok(None) };
        let (_, begv, zv) = self.point_extent()?;
        let Some(at) = pos.checked_abs().filter(|at| (begv..=zv).contains(at)) else { return Ok(None) };
        let Some(marks) = self.undo_adjustments(rest, at)? else { return Ok(None) };
        let goto = |vm: &mut Self, at: i64| Value::integer(at).ok().and_then(|at| crate::point_reads::goto_char(vm, at));
        if goto(self, at).is_none() || !self.quiet_insert_value(text, false)? { return Ok(None); }
        // The insertion had the buffer's claim, so point moves back.
        if pos >= 0 && goto(self, pos).is_none() { return Err(Fault::Error("undo: point not restored".into())); }
        for &(marker, adjustment) in marks.valid.iter().rev() {
            self.undo_adjust_marker(marker, adjustment)?;
        }
        Ok(Some(marks.rest))
    }

    /// The marker records heading REST, those of markers at AT in this
    /// buffer valid; None, for simple.el's loop to read them, when one's
    /// adjustment is a bignum, there are over `MARKER_RECORDS` of them, or
    /// a dotted tail ends them.
    fn undo_adjustments(&self, mut rest: Value, at: i64) -> Faulty<Option<Adjustments>> {
        let mut valid = Vec::new();
        let mut records = 0..MARKER_RECORDS;
        while let Some((record, tail)) = self.cons_pair_if(rest)
            && let Some((marker, adjustment)) = self.cons_pair_if(record)
            && let Some(Object::Marker(m)) = self.object_if(marker)
        {
            let Some(adjustment) = adjustment.integer_value() else {
                if matches!(self.object_if(adjustment), Some(Object::Bignum(_))) { return Ok(None); }
                break;
            };
            if records.next().is_none() { return Ok(None); }
            if m.buffer == self.buffer_cell() && self.marker_position_value(marker).map_err(Fault::Error)?.integer_value() == Some(at) {
                valid.push((marker, adjustment));
            }
            rest = tail;
        }
        let dotted = rest != Value::NIL && self.cons_pair_if(rest).is_none();
        Ok((!dotted).then_some(Adjustments { valid, rest }))
    }

    /// `(set-marker MARKER (- MARKER ADJUSTMENT))` in the current buffer,
    /// if MARKER still points somewhere.
    fn undo_adjust_marker(&mut self, marker: Value, adjustment: i64) -> Faulty<()> {
        let Some(at) = self.marker_position_value(marker).map_err(Fault::Error)?.integer_value() else { return Ok(()) };
        let position = Value::integer(at - adjustment).map_err(Fault::Error)?;
        self.set_marker_object(marker, position, self.buffer_cell()).map_err(Fault::Error)?;
        Ok(())
    }
}

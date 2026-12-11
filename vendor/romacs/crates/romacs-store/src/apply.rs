//! How each op changes a buffer (GNU's insdel.c and textprop.c, on the
//! store's structures), and the [`Delta`] it hands back.

use crate::buffer::{Buffer, Error, Place};
use crate::ops::{Insert, Op, OverlayEdit, PropEdit};
use crate::overlays::OverlayId;
use crate::props::{PropSet, Value};
use crate::recode::{Recode, recode};
use crate::runs::Runs;
use crate::text::Piece;
use std::ops::Range;
use std::sync::Arc;

/// P after LEN bytes are inserted at AT, P moving when at AT and MOVES.
fn shift_in(p: usize, at: usize, len: usize, moves: bool) -> usize {
    if p > at || (p == at && moves) {
        p + len
    } else {
        p
    }
}

/// P after RANGE is deleted: inside it goes to its start.
pub(crate) fn shift_out(p: usize, range: &Range<usize>) -> usize {
    if p >= range.end {
        p - range.len()
    } else {
        p.min(range.start)
    }
}

/// A changed property segment: its range, the set before, the set after.
pub type PropChange<V> = (Range<usize>, PropSet<V>, PropSet<V>);

/// Removed text with its property runs (each run's length and set).
pub type Removed<V> = (Piece, Vec<(usize, PropSet<V>)>);

/// What an op changed: what the VM's undo records and its indexes
/// (tree-sitter, syntax, search) need, so none of them reread the text.
#[derive(Clone, Debug)]
pub struct Delta<V> {
    /// The bytes the op replaced, before it.
    pub old: Range<usize>,
    /// How many bytes replaced them.
    pub new_len: usize,
    /// The text a deletion removed, with its property runs.
    pub removed: Option<Removed<V>>,
    /// What a property edit changed, segment by segment; its first
    /// segment's start is GNU's first change.
    pub props: Vec<PropChange<V>>,
    /// Overlays the op emptied that evaporated: the VM detaches them.
    pub evaporated: Vec<OverlayId>,
    /// Zero-sized overlays left at a deletion point whose store `evaporate`
    /// flag is false: callers resolving `evaporate` dynamically check these.
    pub emptied: Vec<OverlayId>,
}

impl<V> Delta<V> {
    pub(crate) fn none() -> Self {
        Self::text(0..0, 0)
    }

    fn text(old: Range<usize>, new_len: usize) -> Self {
        Self {
            old,
            new_len,
            removed: None,
            props: Vec::new(),
            evaporated: Vec::new(),
            emptied: Vec::new(),
        }
    }
}

impl<V: Value> Buffer<V> {
    pub(crate) fn apply_op(&mut self, op: &Op<V>, place: &mut Place) -> Result<Delta<V>, Error> {
        match op {
            Op::Insert(ins) => self.insert(ins, place),
            Op::Delete { range, keep } => self.delete(range, *keep, place),
            Op::Props { range, edit } => self.edit_props(range, edit, place),
            Op::Marker {
                id,
                at: Some((pos, bias)),
            } => {
                self.check_pos(*pos)?;
                Arc::make_mut(&mut self.markers).create(*id, *pos, *bias);
                Ok(Delta::none())
            }
            Op::Marker { id, at: None } => {
                Arc::make_mut(&mut self.markers).remove(*id);
                Ok(Delta::none())
            }
            Op::Overlay { id, edit } => {
                let mut delta = Delta::none();
                delta.evaporated = self.edit_overlay(*id, edit)?;
                Ok(delta)
            }
            Op::Overwrite { range, piece } => self.overwrite(range, piece, place),
            Op::SetMultibyte(how) => self.set_multibyte(*how, place),
        }
    }

    /// The text read again under HOW, every position moved with its
    /// character (`Buffer::apply` drops one that changes nothing, as GNU
    /// returns at once). GNU keeps the modified flag as it was, and so does
    /// this, and refuses a narrowed buffer.
    fn set_multibyte(&mut self, how: Recode, place: &mut Place) -> Result<Delta<V>, Error> {
        let old_len = self.text.len_bytes();
        if place.accessible() != (0..old_len) {
            return Err(Error::Narrowed);
        }
        if self.text.is_ascii() {
            self.text.set_multibyte(how.multibyte());
        } else {
            self.recode(how, place)?;
        }
        let unmodified = !self.modified();
        self.modiff += 1;
        self.chars_modiff = self.modiff;
        if unmodified {
            self.save_modiff = self.modiff;
        }
        Ok(Delta::text(0..old_len, self.text.len_bytes()))
    }

    /// The text read again under HOW, and every position it keeps (PLACE's
    /// too) moved with its character.
    fn recode(&mut self, how: Recode, place: &mut Place) -> Result<(), Error> {
        let old_len = self.text.len_bytes();
        let wanted = self.positions(place);
        let (text, moved) = recode(&self.text, how, &wanted).map_err(Error::Unheld)?;
        Self::check_len(text.len_bytes())?;
        let f = |p: usize| wanted.binary_search(&p).map_or(p, |i| moved[i]);
        let runs: Vec<_> = self
            .props
            .iter(0..old_len)
            .map(|(r, set)| (f(r.end) - f(r.start), set.clone()))
            .collect();
        self.props = Runs::from_runs(runs);
        if !self.markers.is_empty() {
            Arc::make_mut(&mut self.markers).remap(&f);
        }
        if !self.overlays.is_empty() {
            Arc::make_mut(&mut self.overlays).remap(&f);
        }
        (place.point, place.begv, place.zv) = (f(place.point), f(place.begv), f(place.zv));
        self.text = text;
        Ok(())
    }

    /// Every position the buffer keeps, PLACE's too, sorted once each.
    fn positions(&self, place: &Place) -> Vec<usize> {
        let mut out = vec![place.point, place.begv, place.zv, self.text.len_bytes()];
        out.extend(
            self.props
                .iter(0..self.text.len_bytes())
                .map(|(r, _)| r.start),
        );
        out.extend(self.markers.positions());
        out.extend(self.overlays.positions());
        out.sort_unstable();
        out.dedup();
        out
    }

    fn insert(&mut self, ins: &Insert<V>, place: &mut Place) -> Result<Delta<V>, Error> {
        self.check_visible_pos(ins.at, place)?;
        let (at, len) = (ins.at, ins.piece.len());
        Self::check_len(self.text.len_bytes().saturating_add(len))?;
        if len == 0 {
            return Ok(Delta::text(at..at, 0));
        }
        self.text.insert(at, &ins.piece);
        match ins.props.as_ref() {
            [] => self.props.insert(at, len, PropSet::default()),
            [(l, set)] if *l == len => self.props.insert(at, len, set.clone()),
            _ => {
                let runs: Runs<PropSet<V>> = Runs::from_runs(ins.props.iter().cloned());
                if runs.len() == len {
                    self.props.insert_runs(at, runs);
                } else {
                    self.props.insert(at, len, PropSet::default());
                }
            }
        }
        if !self.markers.is_empty() {
            Arc::make_mut(&mut self.markers).insert(at, len, ins.before_markers);
        }
        if !self.overlays.is_empty() {
            Arc::make_mut(&mut self.overlays).insert(at, len, ins.before_markers);
        }
        place.begv = shift_in(place.begv, at, len, false);
        place.zv = shift_in(place.zv, at, len, true);
        place.point = shift_in(place.point, at, len, ins.moves_point || ins.before_markers);
        self.modiff += 1;
        self.chars_modiff = self.modiff;
        Ok(Delta::text(at..at, len))
    }

    fn delete(
        &mut self,
        range: &Range<usize>,
        keep: bool,
        place: &mut Place,
    ) -> Result<Delta<V>, Error> {
        self.check_visible_range(range, place)?;
        if range.is_empty() {
            return Ok(Delta::text(range.clone(), 0));
        }
        let text = self.text.remove(range.clone(), keep);
        let runs = self.props.remove(range.clone());
        let removed = text.map(|t| (t, runs.runs().map(|(l, p)| (l, p.clone())).collect()));
        if !self.markers.is_empty() {
            Arc::make_mut(&mut self.markers).delete(range.start, range.end);
        }
        let (evaporated, emptied) = if self.overlays.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            Arc::make_mut(&mut self.overlays).delete_text_report(range.start, range.end)
        };
        place.begv = shift_out(place.begv, range);
        place.zv = shift_out(place.zv, range);
        place.point = shift_out(place.point, range);
        self.modiff += 1;
        self.chars_modiff = self.modiff;
        let mut delta = Delta::text(range.clone(), 0);
        delta.removed = removed;
        delta.evaporated = evaporated;
        delta.emptied = emptied;
        Ok(delta)
    }

    fn overwrite(
        &mut self,
        range: &Range<usize>,
        piece: &Piece,
        place: &Place,
    ) -> Result<Delta<V>, Error> {
        self.check_visible_range(range, place)?;
        if piece.len() != range.len() {
            return Err(Error::Range(range.clone()));
        }
        if range.is_empty() {
            return Ok(Delta::text(range.clone(), 0));
        }
        self.text.remove(range.clone(), false);
        self.text.insert(range.start, piece);
        self.modiff += 1;
        self.chars_modiff = self.modiff;
        Ok(Delta::text(range.clone(), piece.len()))
    }

    /// A property edit: `modiff` moves only when something changed, and
    /// `chars_modiff` never (GNU's `buffer-chars-modified-tick`).
    fn edit_props(
        &mut self,
        range: &Range<usize>,
        edit: &PropEdit<V>,
        place: &Place,
    ) -> Result<Delta<V>, Error> {
        self.check_visible_range(range, place)?;
        if range.is_empty() {
            return Ok(Delta::none());
        }
        let changes = match edit {
            PropEdit::Set { runs } => self.set_props(range, runs),
            PropEdit::Put { key, value, typed } => {
                self.map_props(range, |set| set.put(*key, value, typed))
            }
            PropEdit::Remove { keys } => self.map_props(range, |set| set.without(keys)),
        };
        if !changes.is_empty() {
            self.modiff += 1;
        }
        let mut delta = Delta::none();
        delta.props = changes;
        Ok(delta)
    }

    /// Map each run over RANGE through F in one pass; the segments that
    /// changed, with their old and new sets.
    fn map_props(
        &mut self,
        range: &Range<usize>,
        f: impl Fn(&PropSet<V>) -> PropSet<V>,
    ) -> Vec<PropChange<V>> {
        let mut changes = Vec::new();
        self.props.map(range.clone(), |r, was| {
            let now = f(was);
            if now != *was {
                changes.push((r, was.clone(), now.clone()));
            }
            now
        });
        changes
    }

    /// Replace RANGE's runs with RUNS (none when their lengths do not add
    /// up to RANGE's); the segments that changed.
    fn set_props(
        &mut self,
        range: &Range<usize>,
        runs: &[(usize, PropSet<V>)],
    ) -> Vec<PropChange<V>> {
        let new = if runs.iter().map(|(l, _)| l).sum::<usize>() == range.len() {
            runs.to_vec()
        } else {
            vec![(range.len(), PropSet::default())]
        };
        let mut changes = Vec::new();
        let mut at = range.start;
        for (len, now) in &new {
            for (r, was) in self.props.iter(at..at + len) {
                if was != now {
                    changes.push((r, was.clone(), now.clone()));
                }
            }
            at += len;
        }
        if !changes.is_empty() {
            self.props.splice(range.clone(), Runs::from_runs(new));
        }
        changes
    }

    /// An overlay edit; the overlays it evaporated (GNU deletes an empty
    /// `evaporate` overlay at once, on a move or a put as after a deletion).
    fn edit_overlay(&mut self, id: OverlayId, edit: &OverlayEdit) -> Result<Vec<OverlayId>, Error> {
        if let OverlayEdit::Make { range, .. } | OverlayEdit::Move { range } = edit {
            self.check_range(range)?;
        }
        let ov = Arc::make_mut(&mut self.overlays);
        let check = |ok: bool| if ok { Ok(()) } else { Err(Error::Unknown(id)) };
        match edit {
            OverlayEdit::Make { range, front_advance, rear_advance, owner } => {
                ov.make(id, range.clone(), *front_advance, *rear_advance, *owner);
                return Ok(Vec::new());
            }
            OverlayEdit::Move { range } => check(ov.move_to(id, range.clone()))?,
            OverlayEdit::Delete => { let _ = ov.delete(id); return Ok(Vec::new()); }
            OverlayEdit::Evaporate(on) => check(ov.set_evaporate(id, *on))?,
            OverlayEdit::Invisible(k) => { check(ov.set_invisible(id, *k))?; return Ok(Vec::new()); }
            OverlayEdit::Face(k) => { check(ov.set_face(id, *k))?; return Ok(Vec::new()); }
            OverlayEdit::Display(k) => { check(ov.set_display(id, *k))?; return Ok(Vec::new()); }
            OverlayEdit::ClearOwner(owner) => { let _ = ov.delete_owner(*owner); return Ok(Vec::new()); }
        }
        Ok(if ov.evaporate_if_empty(id) { vec![id] } else { Vec::new() })
    }
}

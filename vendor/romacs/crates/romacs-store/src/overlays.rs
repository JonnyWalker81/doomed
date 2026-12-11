//! Overlays' geometry: GNU's front and rear advance, evaporation and
//! creation order, in an interval tree per owner (`itree`) paired with an
//! end-ordered anchor tree. Store-level clients may set the typed fields
//! (`evaporate`, `invisible`, `face`, `display`); the VM keeps Lisp plists
//! and resolves `evaporate` dynamically on deletions from `Delta::emptied`.
//!
//! An owner is the buffer an overlay belongs to: indirect buffers share a
//! text, and each sees only its own overlays. Each owner's overlays are a
//! tree of their own, so a query reads one tree and an edit shifts every
//! owner's (a text has one or two); a tree goes with its last overlay. The
//! owners are a list each scans: a query costs O(owners + (1 + k) log o)
//! for the k overlays it finds, and an edit the same for the k it moves
//! and, for a delete, the empty ones at its start the evaporation search
//! meets (as GNU's).

use crate::anchors::{AnchorId, Anchors, Bias};
use crate::itree::{Hit, Itree};
use crate::props::{DisplayKey, FaceKey, InvisibleKey};
use std::ops::{Range, RangeInclusive};

/// An overlay's identity: its maker and serial, as an anchor's.
pub type OverlayId = AnchorId;

/// One overlay's geometry and the typed fields the store reads.
#[derive(Clone, Copy, Debug)]
pub struct Overlay {
    pub front_advance: bool,
    pub rear_advance: bool,
    /// When it last entered the buffer: GNU orders equal starts by this.
    pub inserted: u64,
    /// Whether `overlay-get` gives a non-nil `evaporate`.
    pub evaporate: bool,
    /// `invisible`, lowered for layout and motion.
    pub invisible: Option<InvisibleKey>,
    /// `face`, lowered for layout and motion.
    pub face: Option<FaceKey>,
    /// `display`, lowered for layout and motion.
    pub display: Option<DisplayKey>,
    /// The buffer it belongs to, as the VM names it.
    pub owner: u32,
}

/// One owner's overlays: start-ordered interval tree plus end-ordered anchors
/// so `next_change` and `previous_change` are expected O(log o) (treap height).
#[derive(Clone, Default)]
struct OwnerOverlays {
    by_begin: Itree,
    ends: Anchors,
}

fn end_bias(rear_advance: bool) -> Bias {
    if rear_advance {
        Bias::Right
    } else {
        Bias::Left
    }
}

/// The overlays of one text.
#[derive(Clone, Default)]
pub struct Overlays {
    trees: Vec<(u32, OwnerOverlays)>,
    inserted: u64,
}

impl Overlays {
    fn owner_tree(&self, owner: u32) -> Option<&OwnerOverlays> {
        self.trees.iter().find(|(o, _)| *o == owner).map(|(_, t)| t)
    }

    fn tree(&self, owner: u32) -> Option<&Itree> {
        self.owner_tree(owner).map(|t| &t.by_begin)
    }

    fn holding(&self, id: OverlayId) -> Option<&Itree> {
        self.trees
            .iter()
            .map(|(_, t)| &t.by_begin)
            .find(|t| t.get(id).is_some())
    }

    fn holding_owner_mut(&mut self, id: OverlayId) -> Option<&mut OwnerOverlays> {
        self.trees
            .iter_mut()
            .map(|(_, t)| t)
            .find(|t| t.by_begin.get(id).is_some())
    }

    fn holding_mut(&mut self, id: OverlayId) -> Option<&mut Itree> {
        self.holding_owner_mut(id).map(|t| &mut t.by_begin)
    }

    /// How many there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.trees.iter().map(|(_, t)| t.by_begin.len()).sum()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// ID's overlay.
    #[must_use]
    pub fn get(&self, id: OverlayId) -> Option<&Overlay> {
        self.holding(id)?.get(id)
    }

    /// Sets ID's `evaporate`; false when there is no ID. The fields that
    /// place it (its advances and owner) are fixed at `make`.
    pub fn set_evaporate(&mut self, id: OverlayId, on: bool) -> bool {
        self.holding_mut(id)
            .is_some_and(|t| t.set_evaporate(id, on))
    }

    /// Sets ID's `invisible`; false when there is no ID.
    pub fn set_invisible(&mut self, id: OverlayId, key: Option<InvisibleKey>) -> bool {
        self.holding_mut(id)
            .is_some_and(|t| t.set_invisible(id, key))
    }

    /// Sets ID's `face`; false when it is not here.
    pub fn set_face(&mut self, id: OverlayId, key: Option<FaceKey>) -> bool {
        self.holding_mut(id).is_some_and(|t| t.set_face(id, key))
    }

    /// Sets ID's `display`; false when it is not here.
    pub fn set_display(&mut self, id: OverlayId, key: Option<DisplayKey>) -> bool {
        self.holding_mut(id).is_some_and(|t| t.set_display(id, key))
    }

    /// Number of overlays belonging to OWNER.
    #[must_use]
    pub fn owner_len(&self, owner: u32) -> usize {
        self.tree(owner).map_or(0, Itree::len)
    }

    /// Drop every overlay belonging to OWNER; returns their ids.
    pub fn delete_owner(&mut self, owner: u32) -> Vec<OverlayId> {
        let Some(at) = self.trees.iter().position(|(o, _)| *o == owner) else {
            return Vec::new();
        };
        let (_, tree) = self.trees.swap_remove(at);
        let mut ids = Vec::with_capacity(tree.by_begin.len());
        tree.by_begin.walk(0, 0..=usize::MAX, &mut |h| ids.push(h.id));
        ids
    }

    /// Every overlay across all owners, ordered by creation (`inserted`).
    #[must_use]
    pub fn all_entries(&self) -> Vec<(OverlayId, Range<usize>, Overlay)> {
        let mut out = Vec::with_capacity(self.len());
        for (_, tree) in &self.trees {
            tree.by_begin.walk(0, 0..=usize::MAX, &mut |h| {
                out.push((h.id, h.begin..h.end, *h.ov));
            });
        }
        out.sort_unstable_by_key(|(_, _, ov)| ov.inserted);
        out
    }

    /// ID's start and end.
    #[must_use]
    pub fn range(&self, id: OverlayId) -> Option<Range<usize>> {
        let (b, e) = self.holding(id)?.range(id)?;
        Some(b..e)
    }

    /// Make ID over RANGE (ends ordered by the caller) for OWNER.
    pub fn make(
        &mut self,
        id: OverlayId,
        range: Range<usize>,
        front_advance: bool,
        rear_advance: bool,
        owner: u32,
    ) {
        self.delete(id);
        self.inserted += 1;
        let overlay = Overlay {
            front_advance,
            rear_advance,
            inserted: self.inserted,
            evaporate: false,
            invisible: None,
            face: None,
            display: None,
            owner,
        };
        let found = self.trees.iter().position(|(o, _)| *o == owner);
        let at = found.unwrap_or_else(|| {
            self.trees.push((owner, OwnerOverlays::default()));
            self.trees.len() - 1
        });
        let end = range.end.max(range.start);
        self.trees[at].1.by_begin.set(id, range.start, end, overlay);
        self.trees[at].1.ends.create(id, end, end_bias(rear_advance));
    }

    /// Move ID to RANGE; false when it is unknown.
    pub fn move_to(&mut self, id: OverlayId, range: Range<usize>) -> bool {
        let Some(tree) = self.holding_owner_mut(id) else {
            return false;
        };
        let Some(&overlay) = tree.by_begin.get(id) else {
            return false;
        };
        let end = range.end.max(range.start);
        tree.by_begin.set(id, range.start, end, overlay);
        tree.ends.create(id, end, end_bias(overlay.rear_advance));
        true
    }

    /// Drop ID; its record. An owner's tree goes with its last overlay.
    pub fn delete(&mut self, id: OverlayId) -> Option<Overlay> {
        let at = self
            .trees
            .iter()
            .position(|(_, t)| t.by_begin.get(id).is_some())?;
        let gone = self.trees[at].1.by_begin.remove(id);
        self.trees[at].1.ends.remove(id);
        if self.trees[at].1.by_begin.len() == 0 {
            self.trees.swap_remove(at);
        }
        gone
    }

    /// Delete ID when it is empty and evaporates (GNU does at once, on
    /// `overlay-put` and `move-overlay` as after a deletion); whether it went.
    pub fn evaporate_if_empty(&mut self, id: OverlayId) -> bool {
        let empty = self.range(id).is_some_and(|r| r.is_empty());
        let evaporates = self.get(id).is_some_and(|o| o.evaporate);
        empty && evaporates && self.delete(id).is_some()
    }

    /// LEN bytes inserted at POS. An empty overlay there that advances at
    /// its front but not its rear stays empty at POS (GNU's
    /// `itree_insert_gap`). `BEFORE_MARKERS` moves every end at POS.
    pub fn insert(&mut self, pos: usize, len: usize, before_markers: bool) {
        if len > 0 {
            for (_, tree) in &mut self.trees {
                tree.by_begin.insert_gap(pos, len, before_markers);
                tree.ends.insert(pos, len, before_markers);
            }
        }
    }

    /// A..B deleted; returns `(evaporated, emptied)`: overlays whose store
    /// `evaporate` flag was set (already removed here) and other zero-sized
    /// overlays at A (still present, for callers that resolve `evaporate`
    /// dynamically through categories).
    pub fn delete_text_report(&mut self, a: usize, b: usize) -> (Vec<OverlayId>, Vec<OverlayId>) {
        let (mut gone, mut emptied) = (Vec::new(), Vec::new());
        if a < b {
            for (_, tree) in &mut self.trees {
                let (evap, zero) = tree.by_begin.delete_gap(a, b - a);
                tree.ends.delete(a, b);
                for id in evap {
                    tree.by_begin.remove(id);
                    tree.ends.remove(id);
                    gone.push(id);
                }
                emptied.extend(zero);
            }
        }
        if !gone.is_empty() {
            self.trees.retain(|(_, t)| t.by_begin.len() != 0);
        }
        (gone, emptied)
    }

    /// A..B deleted; the overlays it emptied that evaporate are deleted and
    /// returned, for the VM to detach.
    pub fn delete_text(&mut self, a: usize, b: usize) -> Vec<OverlayId> {
        self.delete_text_report(a, b).0
    }

    /// OWNER's overlays that KEEP admits among those ending at or after
    /// REACH and starting in BEGINS (`Itree::walk`).
    fn found<'a>(
        &'a self,
        owner: u32,
        (reach, begins): (usize, RangeInclusive<usize>),
        keep: impl Fn(&Hit<'a>) -> bool,
        out: &mut Vec<(usize, u64, OverlayId)>,
    ) {
        if let Some(tree) = self.tree(owner) {
            tree.walk(reach, begins, &mut |h| {
                if keep(&h) {
                    out.push((h.begin, h.ov.inserted, h.id));
                }
            });
        }
    }

    /// HITS by start, then creation order.
    fn sorted(mut hits: Vec<(usize, u64, OverlayId)>) -> Vec<OverlayId> {
        hits.sort_unstable();
        hits.into_iter().map(|(.., id)| id).collect()
    }

    /// GNU's `overlays-in` for OWNER: overlapping BEG..END, or empty at
    /// BEG, or at END when END is the text's end Z (not a narrowed end, as
    /// buffer.c's `overlays_in`). O((1 + k) log o) for k found (the paths
    /// to them, and their sort), besides the non-empty overlays starting
    /// at BEG when BEG is END (GNU walks those too).
    #[must_use]
    pub(crate) fn overlays_in(
        &self,
        owner: u32,
        beg: usize,
        end: usize,
        z: usize,
    ) -> Vec<OverlayId> {
        let mut hits = Vec::new();
        if let Some(last) = end.checked_sub(1) {
            let overlap = |h: &Hit| h.begin < end && h.end > beg;
            self.found(owner, (beg + 1, 0..=last), overlap, &mut hits);
        }
        let ends = if end == z && end != beg {
            vec![beg, end]
        } else {
            vec![beg]
        };
        for at in ends {
            let empty = |h: &Hit| h.begin == at && h.end == at;
            self.found(owner, (at, at..=at), empty, &mut hits);
        }
        Self::sorted(hits)
    }

    /// GNU's `overlays-at` for OWNER: the overlays holding the character
    /// at POS.
    #[must_use]
    pub fn overlays_at(&self, owner: u32, pos: usize) -> Vec<OverlayId> {
        let mut hits = Vec::new();
        let holds = |h: &Hit| h.begin <= pos && pos < h.end;
        self.found(owner, (pos + 1, 0..=pos), holds, &mut hits);
        Self::sorted(hits)
    }

    /// Visit OWNER's overlays matching `(beg..end, point, include_end)` without sorting.
    pub fn visit_in(
        &self,
        owner: u32,
        beg: usize,
        end: usize,
        point: bool,
        include_end: bool,
        f: &mut impl FnMut(OverlayId, usize, usize),
    ) {
        let Some(tree) = self.tree(owner) else {
            return;
        };
        if point {
            tree.walk(beg + 1, 0..=beg, &mut |h| {
                if h.begin <= beg && beg < h.end {
                    f(h.id, h.begin, h.end);
                }
            });
            return;
        }
        if let Some(last) = end.checked_sub(1) {
            tree.walk(beg + 1, 0..=last, &mut |h| {
                if h.begin < end && h.end > beg {
                    f(h.id, h.begin, h.end);
                }
            });
        }
        let empty_at = |at: usize, f: &mut dyn FnMut(OverlayId, usize, usize)| {
            tree.walk(at, at..=at, &mut |h| {
                if h.begin == at && h.end == at {
                    f(h.id, h.begin, h.end);
                }
            });
        };
        empty_at(beg, f);
        if include_end && end != beg {
            empty_at(end, f);
        }
    }

    /// Visit OWNER's overlays meeting RANGE with their typed metadata.
    pub fn visit_range_typed(
        &self,
        owner: u32,
        range: Range<usize>,
        z: usize,
        f: &mut impl FnMut(OverlayId, Range<usize>, &Overlay),
    ) {
        let Some(tree) = self.tree(owner) else {
            return;
        };
        if let Some(last) = range.end.checked_sub(1) {
            tree.walk(range.start + 1, 0..=last, &mut |h| {
                if h.begin < range.end && h.end > range.start {
                    f(h.id, h.begin..h.end, h.ov);
                }
            });
        }
        let ends = if range.end == z && range.end != range.start {
            [Some(range.start), Some(range.end)]
        } else {
            [Some(range.start), None]
        };
        for at in ends.into_iter().flatten() {
            tree.walk(at, at..=at, &mut |h| {
                if h.begin == at && h.end == at {
                    f(h.id, h.begin..h.end, h.ov);
                }
            });
        }
    }

    /// The first start or end of OWNER's overlays after POS, else LIMIT: expected O(log o).
    #[must_use]
    pub fn next_change(&self, owner: u32, pos: usize, limit: usize) -> usize {
        let mut best = limit;
        if let Some(tree) = self.owner_tree(owner) {
            if let Some(begin) = tree.by_begin.first_begin_after(pos) {
                best = best.min(begin);
            }
            if let Some(end) = tree.ends.next_after(pos) {
                best = best.min(end);
            }
        }
        best
    }

    /// The last start or end of OWNER's overlays before POS, else LIMIT: expected O(log o).
    #[must_use]
    pub fn previous_change(&self, owner: u32, pos: usize, limit: usize) -> usize {
        let mut best = limit;
        if let Some(tree) = self.owner_tree(owner) {
            if let Some(begin) = tree.by_begin.last_begin_before(pos) {
                best = best.max(begin);
            }
            if let Some(end) = tree.ends.prev_before(pos) {
                best = best.max(end);
            }
        }
        best
    }

    /// The starts and ends of OWNER's overlays inside RANGE.
    #[must_use]
    pub fn ends_in(&self, owner: u32, range: Range<usize>) -> Vec<usize> {
        let mut out = Vec::new();
        if let Some(tree) = self.tree(owner) {
            let Some(last) = range.end.checked_sub(1) else {
                return out;
            };
            tree.walk(range.start, 0..=last, &mut |h| {
                out.extend([h.begin, h.end].into_iter().filter(|p| range.contains(p)));
            });
        }
        out
    }

    /// Every owner's starts and ends, in no order.
    #[must_use]
    pub fn positions(&self) -> Vec<usize> {
        let mut out = Vec::with_capacity(2 * self.len());
        for (_, tree) in &self.trees {
            tree.by_begin
                .walk(0, 0..=usize::MAX, &mut |h| out.extend([h.begin, h.end]));
        }
        out
    }

    /// Moves every start and end to F of it; F keeps their order.
    pub fn remap(&mut self, f: &impl Fn(usize) -> usize) {
        for (_, tree) in &mut self.trees {
            tree.by_begin.remap(f);
            tree.ends.remap(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn id(serial: u32) -> OverlayId {
        AnchorId { origin: 0, serial }
    }

    #[test]
    fn front_and_rear_advance() {
        let mut o = Overlays::default();
        o.make(id(1), 2..5, false, false, 0);
        o.make(id(2), 2..5, true, true, 0);
        o.insert(2, 1, false);
        o.insert(6, 1, false);
        assert_eq!(o.range(id(1)), Some(2..6));
        assert_eq!(o.range(id(2)), Some(3..7));
    }

    #[test]
    fn an_empty_front_advance_overlay_stays_empty() {
        let mut o = Overlays::default();
        o.make(id(1), 3..3, true, false, 0);
        o.insert(3, 2, false);
        assert_eq!(o.range(id(1)), Some(3..3));
    }

    #[test]
    fn evaporation_and_queries() {
        let mut o = Overlays::default();
        o.make(id(1), 2..4, false, false, 0);
        o.make(id(2), 6..6, false, false, 0);
        assert!(o.set_evaporate(id(1), true));
        assert_eq!(o.overlays_in(0, 0, 10, 10), vec![id(1), id(2)]);
        assert_eq!(o.overlays_at(0, 3), vec![id(1)]);
        assert_eq!(o.next_change(0, 0, 100), 2);
        assert_eq!(o.next_change(0, 2, 100), 4);
        assert_eq!(o.next_change(0, 4, 100), 6);
        assert_eq!(o.next_change(0, 6, 100), 100);
        assert_eq!(o.previous_change(0, 6, 0), 4);
        assert!(o.set_face(id(1), Some(FaceKey(7))));
        assert!(o.set_display(id(1), Some(DisplayKey(9))));
        assert_eq!(o.get(id(1)).unwrap().face, Some(FaceKey(7)));
        assert_eq!(o.get(id(1)).unwrap().display, Some(DisplayKey(9)));
        let gone = o.delete_text(1, 5);
        assert_eq!(gone, vec![id(1)]);
        assert_eq!(o.len(), 1);
        assert_eq!(o.range(id(2)), Some(2..2));
    }

    /// GNU's overlay rules written plainly, over a list.
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct M {
        id: u32,
        b: usize,
        e: usize,
        fa: bool,
        ra: bool,
        evap: bool,
        owner: u32,
        ins: u64,
    }

    fn model_insert(m: &mut [M], pos: usize, len: usize, bm: bool) {
        for o in m {
            let moves_b = if bm {
                o.b >= pos
            } else {
                o.b > pos || (o.b == pos && o.fa && (o.b != o.e || o.ra))
            };
            if o.e > pos || (o.e == pos && (bm || o.ra)) {
                o.e += len;
            }
            if moves_b {
                o.b += len;
            }
        }
    }

    fn model_delete(m: &mut Vec<M>, a: usize, b: usize) -> Vec<u32> {
        let mut gone = Vec::new();
        for o in m.iter_mut() {
            let shift = |p: usize| if p > a { a.max(p - (b - a).min(p)) } else { p };
            let touched = o.e > a;
            (o.b, o.e) = (shift(o.b), shift(o.e));
            if touched && o.b == o.e && o.evap {
                gone.push(o.id);
            }
        }
        m.retain(|o| !gone.contains(&o.id));
        gone.sort_unstable();
        gone
    }

    fn sorted(m: &[M], owner: u32, f: impl Fn(&M) -> bool) -> Vec<OverlayId> {
        let mut v: Vec<_> = m
            .iter()
            .filter(|o| o.owner == owner && f(o))
            .map(|o| (o.b, o.ins, o.id))
            .collect();
        v.sort_unstable();
        v.into_iter().map(|(.., i)| id(i)).collect()
    }

    fn check(o: &Overlays, m: &[M], len: usize, r: &mut impl FnMut(usize) -> usize) {
        for x in m {
            assert_eq!(o.range(id(x.id)), Some(x.b..x.e), "{x:?}");
        }
        assert_eq!(o.len(), m.len());
        for owner in 0..2 {
            let (beg, pos) = (r(len + 1), r(len + 1));
            let end = beg + r(len + 1 - beg);
            let z = if r(2) == 0 { end } else { len };
            let want = sorted(m, owner, |x| {
                (x.b < end && x.e > beg)
                    || (x.b == x.e
                        && (x.b == beg || (beg < x.b && x.b < end) || (x.b == end && end == z)))
            });
            assert_eq!(o.overlays_in(owner, beg, end, z), want);
            assert_eq!(
                o.overlays_at(owner, pos),
                sorted(m, owner, |x| x.b <= pos && pos < x.e)
            );
            let ends = m
                .iter()
                .filter(|x| x.owner == owner)
                .flat_map(|x| [x.b, x.e]);
            let next = ends
                .clone()
                .filter(|&p| p > pos)
                .min()
                .unwrap_or(len)
                .min(len);
            let prev = ends.clone().filter(|&p| p < pos).max().unwrap_or(0);
            assert_eq!(
                (
                    o.next_change(owner, pos, len),
                    o.previous_change(owner, pos, 0)
                ),
                (next, prev)
            );
            let mut got = o.ends_in(owner, beg..end);
            let mut want: Vec<_> = ends.filter(|p| (beg..end).contains(p)).collect();
            got.sort_unstable();
            want.sort_unstable();
            assert_eq!(got, want);
        }
    }

    fn step(
        ovs: &mut Overlays,
        model: &mut Vec<M>,
        rng: &mut impl FnMut(usize) -> usize,
        next: &mut u32,
        len: &mut usize,
    ) {
        let pick = |m: &Vec<M>, k: usize| m[k % m.len()].id;
        match rng(8) {
            0 | 1 => {
                let (b, owner, fa, ra) = (
                    rng(*len + 1),
                    u32::try_from(rng(2)).unwrap_or(0),
                    rng(2) == 0,
                    rng(2) == 0,
                );
                let e = b + rng(*len + 1 - b).min(rng(12));
                *next += 1;
                ovs.make(id(*next), b..e, fa, ra, owner);
                let ins = ovs.get(id(*next)).map_or(0, |x| x.inserted);
                model.push(M {
                    id: *next,
                    b,
                    e,
                    fa,
                    ra,
                    evap: false,
                    owner,
                    ins,
                });
            }
            2 if !model.is_empty() => {
                let k = pick(model, rng(1 << 20));
                let b = rng(*len + 1);
                let e = b + rng(*len + 1 - b).min(rng(12));
                assert!(ovs.move_to(id(k), b..e));
                let x = model.iter_mut().find(|x| x.id == k).expect("there");
                (x.b, x.e) = (b, e);
                if ovs.evaporate_if_empty(id(k)) {
                    model.retain(|x| x.id != k);
                }
            }
            3 if !model.is_empty() => {
                let k = pick(model, rng(1 << 20));
                assert!(ovs.delete(id(k)).is_some());
                model.retain(|x| x.id != k);
            }
            4 if !model.is_empty() => {
                let k = pick(model, rng(1 << 20));
                assert!(ovs.set_evaporate(id(k), true));
                model
                    .iter_mut()
                    .filter(|x| x.id == k)
                    .for_each(|x| x.evap = true);
                if ovs.evaporate_if_empty(id(k)) {
                    model.retain(|x| x.id != k);
                }
            }
            5 | 6 => {
                let (pos, add, bm) = (rng(*len + 1), 1 + rng(4), rng(4) == 0);
                ovs.insert(pos, add, bm);
                model_insert(model, pos, add, bm);
                *len += add;
            }
            _ => {
                let a = rng(*len + 1);
                let b = a + rng(*len + 1 - a).min(rng(8));
                let mut gone: Vec<u32> = ovs.delete_text(a, b).iter().map(|i| i.serial).collect();
                gone.sort_unstable();
                assert_eq!(gone, model_delete(model, a, b));
                *len -= b - a;
            }
        }
    }

    #[test]
    fn random_edits_and_queries_agree_with_gnus_rules() {
        for seed in 1..60_u64 {
            let mut state = seed;
            let mut rng = |k: usize| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                usize::try_from(state >> 33).unwrap_or(0) % k.max(1)
            };
            let (mut ovs, mut model, mut next, mut len) = (Overlays::default(), Vec::new(), 0, 40);
            for _ in 0..300 {
                step(&mut ovs, &mut model, &mut rng, &mut next, &mut len);
                check(&ovs, &model, len, &mut rng);
            }
        }
    }

    #[test]
    fn an_owner_sees_only_its_own() {
        let mut o = Overlays::default();
        o.make(id(1), 2..6, false, false, 1);
        o.make(id(2), 3..5, false, false, 2);
        assert_eq!(
            (o.overlays_at(1, 4), o.overlays_at(2, 4)),
            (vec![id(1)], vec![id(2)])
        );
        assert_eq!(o.next_change(1, 2, 99), 6);
        o.insert(0, 1, false);
        assert_eq!((o.range(id(1)), o.range(id(2))), (Some(3..7), Some(4..6)));
    }

    /// Nodes a query visits and chunks an edit copies, with M short
    /// overlays spread over the text.
    fn costs(m: u32) -> (usize, usize) {
        let mut o = Overlays::default();
        for i in 0..m {
            let b = i as usize * 10;
            o.make(id(i), b..b + 5, false, false, 0);
        }
        let mid = m as usize * 5;
        crate::itree::tests::VISITS.with(|v| v.set(0));
        for p in [mid, mid + 3, mid + 7] {
            let _ = (o.overlays_at(0, p), o.next_change(0, p, usize::MAX));
            let _ = o.overlays_in(0, p, p + 20, usize::MAX);
        }
        let visits = crate::itree::tests::VISITS.with(Cell::get);
        let snap = o.clone();
        o.insert(mid + 2, 3, false);
        let copied = crate::itree::tests::unshared(&o.trees[0].1.by_begin, &snap.trees[0].1.by_begin);
        (visits, copied)
    }

    #[test]
    fn queries_and_edits_cost_log_o_plus_hits() {
        for m in [1_000_u32, 10_000, 100_000] {
            let (visits, copied) = costs(m);
            let log = m.ilog2() as usize;
            assert!(visits <= 40 * log, "{m}: {visits} nodes visited");
            assert!(copied <= 10 * log, "{m}: {copied} chunks copied");
        }
    }

    /// Overlapping overlays (both common-end and staggered-end fixtures):
    /// `next_change` and `previous_change` stay O(log n) in both trees.
    #[test]
    fn next_and_previous_change_are_log_n_with_overlapping_overlays() {
        for n in [1_000_u32, 10_000, 100_000] {
            let log = n.ilog2() as usize;
            let (mut common, mut staggered) = (Overlays::default(), Overlays::default());
            for i in 0..n {
                let b = i as usize;
                common.make(id(i), b..n as usize + 5_000, false, false, 0);
                staggered.make(id(i), b..n as usize + 1_002 + b, false, false, 0);
            }
            crate::itree::tests::VISITS.with(|v| v.set(0));
            crate::anchors::tests::VISITS.with(|v| v.set(0));
            let p = n as usize - 10;
            assert_eq!(common.next_change(0, p, usize::MAX), p + 1);
            assert_eq!(common.previous_change(0, p, 0), p - 1);
            let q = n as usize + 10;
            assert_eq!(staggered.next_change(0, q, usize::MAX), n as usize + 1_002);
            assert_eq!(staggered.previous_change(0, q, 0), n as usize - 1);
            let itree_v = crate::itree::tests::VISITS.with(Cell::get);
            let end_v = crate::anchors::tests::VISITS.with(Cell::get);
            assert!(itree_v <= 24 * log, "{n}: itree visited {itree_v}");
            assert!(end_v <= 24 * log, "{n}: ends visited {end_v}");
        }
    }

    /// Nodes visited and snapshot chunks copied by F on O.
    fn edit_cost(o: &mut Overlays, f: impl FnOnce(&mut Overlays)) -> (usize, usize) {
        let snap = o.clone();
        crate::itree::tests::VISITS.with(|v| v.set(0));
        f(o);
        let visits = crate::itree::tests::VISITS.with(Cell::get);
        let copied = crate::itree::tests::unshared(&o.trees[0].1.by_begin, &snap.trees[0].1.by_begin);
        (visits, copied)
    }

    /// N overlays over 0..10 that do not advance at their rear: a query
    /// just past them, an insert at their end and a delete from it meet
    /// O(log N) of them and copy nothing a snapshot holds, and so does an
    /// insert where N empty overlays sit beside one it moves. With K that
    /// advance there, the insert meets O((1 + K) log N).
    #[test]
    fn work_at_a_boundary_meets_only_what_moves() {
        for n in [1_000_u32, 10_000, 100_000] {
            let (mut o, log) = (Overlays::default(), n.ilog2() as usize);
            for i in 0..n {
                o.make(id(i), 0..10, false, false, 0);
            }
            crate::itree::tests::VISITS.with(|v| v.set(0));
            assert_eq!(o.overlays_in(0, 10, 11, 12), vec![]);
            assert_eq!(o.overlays_at(0, 10), vec![]);
            let visits = crate::itree::tests::VISITS.with(Cell::get);
            assert!(visits <= 8 * log, "{n}: a query visited {visits}");
            let (visits, copied) = edit_cost(&mut o, |o| o.insert(10, 1, false));
            assert_eq!(o.range(id(0)), Some(0..10));
            assert!(visits <= 4 * log, "{n}: an insert visited {visits}");
            assert_eq!(copied, 0, "{n}: an insert that moves nothing copied");
            let (visits, copied) = edit_cost(&mut o, |o| {
                assert_eq!(o.delete_text(10, 11), vec![]);
            });
            assert!(visits <= 8 * log, "{n}: a delete visited {visits}");
            assert_eq!(copied, 0, "{n}: a delete that moves nothing copied");
            let mut e = Overlays::default();
            for i in 0..n {
                e.make(id(i), 10..10, true, false, 0);
            }
            e.make(id(n), 10..20, true, false, 0);
            let (visits, _) = edit_cost(&mut e, |e| e.insert(10, 1, false));
            assert_eq!(
                (e.range(id(0)), e.range(id(n))),
                (Some(10..10), Some(11..21))
            );
            assert!(
                visits <= 8 * log,
                "{n}: an insert past {n} empty visited {visits}"
            );
            let k = 3;
            for i in n..n + k {
                o.make(id(i), 0..10, false, true, 0);
            }
            let (visits, _) = edit_cost(&mut o, |o| o.insert(10, 1, false));
            assert_eq!((o.range(id(0)), o.range(id(n))), (Some(0..10), Some(0..11)));
            let bound = 8 * (1 + k as usize) * log;
            assert!(
                visits <= bound,
                "{n}: an insert moving {k} visited {visits}"
            );
        }
    }

    #[test]
    fn an_owner_leaves_with_its_last_overlay() {
        let mut o = Overlays::default();
        for owner in 0..100 {
            o.make(id(owner), 0..2, false, false, owner);
            assert!(o.delete(id(owner)).is_some());
        }
        o.make(id(100), 1..2, false, false, 100);
        o.make(id(101), 1..3, false, false, 101);
        assert!(o.set_evaporate(id(100), true));
        assert_eq!(o.delete_text(1, 2), vec![id(100)]);
        assert_eq!(o.trees.len(), 1);
    }
}

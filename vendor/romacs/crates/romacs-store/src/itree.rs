//! The overlays' interval tree: GNU's itree (itree.c) as a treap. Nodes
//! are ordered by start and carry their end, the largest end below them
//! (`limit`) and the largest end of the rear-advancing ones below them
//! (`rear`), all shifted by one pending offset (`lazy`, applied to
//! descendants, not the node). An edit visits only the subtrees holding an
//! overlay it moves: one whose limit passes it, or, for an insert at that
//! limit, whose `rear` is there. It shifts the rest in one tag, so it costs
//! O((1 + k) log o) for the k overlays it moves, and writes only them; the
//! search for overlays a delete empties is a query of its own, meeting the
//! empty overlays at its start. Queries prune by start and limit alike.
//! Nodes live in a chunked arena and ids in a hash trie (`persist`), so a
//! snapshot shares them. Positions are below 4 GiB, as the anchors'.

use crate::anchors::AnchorId;
use crate::overlays::Overlay;
use crate::persist::{PMap, PVec};
use crate::props::{DisplayKey, FaceKey, InvisibleKey};
use std::ops::RangeInclusive;

const NIL: u32 = u32::MAX;
/// No rear-advancing overlay below a node.
const NO_REAR: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Node {
    l: u32,
    r: u32,
    p: u32,
    begin: u32,
    end: u32,
    limit: u32,
    /// The largest end of the rear-advancing overlays in the subtree: an
    /// insert at a subtree's limit moves it only when this is there.
    rear: u32,
    lazy: u32,
    /// None for a free slot, whose `l` is the next free one.
    id: Option<AnchorId>,
    ov: Overlay,
}

fn prio(i: u32) -> u32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^ (x >> 15)
}

pub(crate) fn narrow(pos: usize) -> u32 {
    u32::try_from(pos).unwrap_or(u32::MAX - 1)
}

fn wide(pos: u32) -> usize {
    pos as usize
}

/// An overlay as a query sees it.
pub(crate) struct Hit<'a> {
    pub id: AnchorId,
    pub begin: usize,
    pub end: usize,
    pub ov: &'a Overlay,
}

/// The overlays of one text, by start.
#[derive(Clone)]
pub(crate) struct Itree {
    arena: PVec<Node>,
    slots: PMap<AnchorId, u32>,
    root: u32,
    free: u32,
}

impl Default for Itree {
    fn default() -> Self {
        Self {
            arena: PVec::default(),
            slots: PMap::default(),
            root: NIL,
            free: NIL,
        }
    }
}

/// Counts a node a walk or an edit visits, in tests.
fn visit() {
    #[cfg(test)]
    tests::VISITS.with(|v| v.set(v.get() + 1));
}

impl Itree {
    fn n(&self, t: u32) -> &Node {
        self.arena.get(t as usize)
    }

    fn n_mut(&mut self, t: u32) -> &mut Node {
        #[cfg(test)]
        tests::WRITES.with(|w| w.borrow_mut().as_mut().map(|w| w.push(t)));
        self.arena.get_mut(t as usize)
    }

    fn apply(&mut self, t: u32, d: u32) {
        if t != NIL && d != 0 {
            let n = self.n_mut(t);
            n.begin = n.begin.wrapping_add(d);
            n.end = n.end.wrapping_add(d);
            n.limit = n.limit.wrapping_add(d);
            if n.rear != NO_REAR {
                n.rear = n.rear.wrapping_add(d);
            }
            n.lazy = n.lazy.wrapping_add(d);
        }
    }

    fn push(&mut self, t: u32) {
        let Node { l, r, lazy, .. } = *self.n(t);
        if lazy != 0 {
            self.apply(l, lazy);
            self.apply(r, lazy);
            self.n_mut(t).lazy = 0;
        }
    }

    /// T's limit and rear from its own and its children's (T pushed).
    fn fix(&mut self, t: u32) {
        let Node { l, r, end, ov, .. } = *self.n(t);
        let (mut limit, mut rear) = (end, if ov.rear_advance { end } else { NO_REAR });
        for c in [l, r] {
            if c != NIL {
                let n = self.n(c);
                limit = limit.max(n.limit);
                if n.rear != NO_REAR {
                    rear = if rear == NO_REAR {
                        n.rear
                    } else {
                        rear.max(n.rear)
                    };
                }
            }
        }
        if (self.n(t).limit, self.n(t).rear) != (limit, rear) {
            let n = self.n_mut(t);
            (n.limit, n.rear) = (limit, rear);
        }
    }

    fn set_parent(&mut self, child: u32, parent: u32) {
        if child != NIL && self.n(child).p != parent {
            self.n_mut(child).p = parent;
        }
    }

    /// T split into the overlays starting before KEY and the rest.
    fn split(&mut self, t: u32, key: u32) -> (u32, u32) {
        if t == NIL {
            return (NIL, NIL);
        }
        self.push(t);
        let Node { l, r, begin, .. } = *self.n(t);
        let out = if begin < key {
            let (a, b) = self.split(r, key);
            self.n_mut(t).r = a;
            self.set_parent(a, t);
            (t, b)
        } else {
            let (a, b) = self.split(l, key);
            self.n_mut(t).l = b;
            self.set_parent(b, t);
            (a, t)
        };
        self.fix(t);
        out
    }

    fn merge(&mut self, a: u32, b: u32) -> u32 {
        if a == NIL {
            return b;
        }
        if b == NIL {
            return a;
        }
        let top = if prio(a) > prio(b) {
            self.push(a);
            let m = self.merge(self.n(a).r, b);
            self.n_mut(a).r = m;
            self.set_parent(m, a);
            a
        } else {
            self.push(b);
            let m = self.merge(a, self.n(b).l);
            self.n_mut(b).l = m;
            self.set_parent(m, b);
            b
        };
        self.fix(top);
        top
    }

    fn link_root(&mut self, t: u32) {
        self.root = t;
        self.set_parent(t, NIL);
    }

    fn place(&mut self, slot: u32) {
        self.fix(slot);
        let begin = self.n(slot).begin;
        let (before, after) = self.split(self.root, begin);
        let joined = self.merge(before, slot);
        let root = self.merge(joined, after);
        self.link_root(root);
    }

    fn push_ancestors(&mut self, i: u32) {
        let p = self.n(i).p;
        if p != NIL {
            self.push_ancestors(p);
            self.push(p);
        }
    }

    /// Takes I out of the tree, its position kept (absolute) in the node.
    fn detach(&mut self, i: u32) {
        self.push_ancestors(i);
        self.push(i);
        let Node { l, r, p, .. } = *self.n(i);
        self.set_parent(l, NIL);
        self.set_parent(r, NIL);
        let sub = self.merge(l, r);
        if p == NIL {
            self.link_root(sub);
        } else {
            let n = self.n_mut(p);
            if n.l == i {
                n.l = sub;
            } else {
                n.r = sub;
            }
            self.set_parent(sub, p);
            let mut x = p;
            while x != NIL {
                self.fix(x);
                x = self.n(x).p;
            }
        }
        let n = self.n_mut(i);
        (n.l, n.r, n.p, n.lazy) = (NIL, NIL, NIL, 0);
    }

    fn slot(&self, id: AnchorId) -> Option<u32> {
        self.slots.get(&id).copied()
    }
}

impl Itree {
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    pub(crate) fn get(&self, id: AnchorId) -> Option<&Overlay> {
        Some(&self.n(self.slot(id)?).ov)
    }

    /// ID's record, for a field no aggregate reads; None when it is not here.
    fn flags_mut(&mut self, id: AnchorId) -> Option<&mut Overlay> {
        let slot = self.slot(id)?;
        Some(&mut self.n_mut(slot).ov)
    }

    /// Sets ID's `evaporate`; false when it is not here.
    pub(crate) fn set_evaporate(&mut self, id: AnchorId, on: bool) -> bool {
        self.flags_mut(id).map(|ov| ov.evaporate = on).is_some()
    }

    /// Sets ID's `invisible`; false when it is not here.
    pub(crate) fn set_invisible(&mut self, id: AnchorId, key: Option<InvisibleKey>) -> bool {
        self.flags_mut(id).map(|ov| ov.invisible = key).is_some()
    }

    /// Sets ID's `face`; false when it is not here.
    pub(crate) fn set_face(&mut self, id: AnchorId, key: Option<FaceKey>) -> bool {
        self.flags_mut(id).map(|ov| ov.face = key).is_some()
    }

    /// Sets ID's `display`; false when it is not here.
    pub(crate) fn set_display(&mut self, id: AnchorId, key: Option<DisplayKey>) -> bool {
        self.flags_mut(id).map(|ov| ov.display = key).is_some()
    }

    /// ID's start and end.
    pub(crate) fn range(&self, id: AnchorId) -> Option<(usize, usize)> {
        let slot = self.slot(id)?;
        let Node { begin, end, .. } = *self.n(slot);
        let (mut b, mut e, mut x) = (begin, end, self.n(slot).p);
        while x != NIL {
            let n = self.n(x);
            (b, e, x) = (b.wrapping_add(n.lazy), e.wrapping_add(n.lazy), n.p);
        }
        Some((wide(b), wide(e)))
    }

    /// Puts ID over BEGIN..END, as new or moved.
    pub(crate) fn set(&mut self, id: AnchorId, begin: usize, end: usize, ov: Overlay) {
        let (begin, end) = (narrow(begin), narrow(end.max(begin)));
        if let Some(slot) = self.slot(id) {
            self.detach(slot);
            let n = self.n_mut(slot);
            (n.begin, n.end, n.limit, n.rear, n.ov) = (begin, end, end, NO_REAR, ov);
            self.place(slot);
            return;
        }
        let node = Node {
            l: NIL,
            r: NIL,
            p: NIL,
            begin,
            end,
            limit: end,
            rear: NO_REAR,
            lazy: 0,
            id: Some(id),
            ov,
        };
        let slot = if self.free == NIL {
            self.arena.push(node);
            narrow(self.arena.len() - 1)
        } else {
            let slot = self.free;
            self.free = self.n(slot).l;
            *self.n_mut(slot) = node;
            slot
        };
        self.slots.insert(id, slot);
        self.place(slot);
    }

    /// Drops ID; its record.
    pub(crate) fn remove(&mut self, id: AnchorId) -> Option<Overlay> {
        let slot = self.slots.remove(&id)?;
        self.detach(slot);
        let free = self.free;
        let n = self.n_mut(slot);
        (n.id, n.l) = (None, free);
        let ov = n.ov;
        self.free = slot;
        Some(ov)
    }

    /// LEN bytes inserted at POS (GNU's `itree_insert_gap`).
    pub(crate) fn insert_gap(&mut self, pos: usize, len: usize, before_markers: bool) {
        let (pos, len) = (narrow(pos), narrow(len));
        let mut moved = Vec::new();
        if !before_markers {
            self.front_at(self.root, 0, pos, &mut moved);
        }
        for &slot in &moved {
            self.detach(slot);
        }
        self.gap_in(self.root, pos, len, before_markers);
        for slot in moved {
            let n = self.n_mut(slot);
            n.begin = n.begin.wrapping_add(len);
            n.end = n.end.wrapping_add(len);
            (n.limit, n.rear) = (n.end, NO_REAR);
            self.place(slot);
        }
    }

    /// Nodes starting at POS that advance there and would pass a
    /// neighbour that does not: they leave and come back at their new start.
    fn front_at(&self, t: u32, off: u32, pos: u32, out: &mut Vec<u32>) {
        if t == NIL {
            return;
        }
        visit();
        let n = self.n(t);
        let limit = n.limit.wrapping_add(off);
        let rear = (n.rear != NO_REAR).then(|| n.rear.wrapping_add(off));
        if limit < pos || (limit == pos && rear != Some(pos)) {
            return;
        }
        let (b, e, child) = (
            n.begin.wrapping_add(off),
            n.end.wrapping_add(off),
            off.wrapping_add(n.lazy),
        );
        if b >= pos {
            self.front_at(n.l, child, pos, out);
        }
        if b == pos && n.ov.front_advance && (b != e || n.ov.rear_advance) {
            out.push(t);
        }
        if b <= pos {
            self.front_at(n.r, child, pos, out);
        }
    }

    /// LEN bytes at POS for subtree T. A subtree that ends before POS, or
    /// at it with no rear-advancing overlay ending there (and not before
    /// markers), holds nothing that moves: it is left unread past its root.
    fn gap_in(&mut self, t: u32, pos: u32, len: u32, bm: bool) {
        if t == NIL {
            return;
        }
        visit();
        let Node {
            l,
            r,
            begin,
            end,
            limit,
            rear,
            ov,
            ..
        } = *self.n(t);
        if limit < pos || (limit == pos && !bm && rear != pos) {
            return;
        }
        self.push(t);
        if begin > pos || (bm && begin >= pos) {
            self.apply(r, len);
        } else {
            self.gap_in(r, pos, len, bm);
        }
        self.gap_in(l, pos, len, bm);
        let shift = |at: u32, here: bool| {
            if at > pos || (at == pos && here) {
                at.wrapping_add(len)
            } else {
                at
            }
        };
        let after = (shift(begin, bm), shift(end, bm || ov.rear_advance));
        if after != (begin, end) {
            let n = self.n_mut(t);
            (n.begin, n.end) = after;
        }
        self.fix(t);
    }

    /// POS..POS+LEN deleted (GNU's `itree_delete_gap`); returns `(evaporated, emptied)`:
    /// the zero-sized overlays at POS whose store `evaporate` flag is set, and the
    /// remaining zero-sized overlays at POS (for callers like the VM that resolve
    /// `evaporate` dynamically through Lisp categories).
    pub(crate) fn delete_gap(&mut self, pos: usize, len: usize) -> (Vec<AnchorId>, Vec<AnchorId>) {
        self.del_in(self.root, narrow(pos), narrow(len));
        let (mut evaporated, mut emptied) = (Vec::new(), Vec::new());
        self.walk(pos, pos..=pos, &mut |h| {
            if h.begin == pos && h.end == pos {
                if h.ov.evaporate {
                    evaporated.push(h.id);
                } else {
                    emptied.push(h.id);
                }
            }
        });
        (evaporated, emptied)
    }

    /// POS..POS+LEN deleted for subtree T. One that ends at or before POS
    /// holds nothing that moves.
    fn del_in(&mut self, t: u32, pos: u32, len: u32) {
        if t == NIL {
            return;
        }
        visit();
        let Node {
            l,
            r,
            begin,
            end,
            limit,
            ..
        } = *self.n(t);
        if limit <= pos {
            return;
        }
        self.push(t);
        if begin > pos.saturating_add(len) {
            self.apply(r, len.wrapping_neg());
        } else {
            self.del_in(r, pos, len);
        }
        self.del_in(l, pos, len);
        let after = (
            if pos < begin {
                pos.max(begin.saturating_sub(len))
            } else {
                begin
            },
            if end > pos {
                pos.max(end.saturating_sub(len))
            } else {
                end
            },
        );
        if after != (begin, end) {
            let n = self.n_mut(t);
            (n.begin, n.end) = after;
        }
        self.fix(t);
    }

    /// Moves every start and end to F of it; F keeps their order, so the
    /// tree keeps its shape, and limits are made again: O(o).
    pub(crate) fn remap(&mut self, f: &impl Fn(usize) -> usize) {
        self.remap_in(self.root, f);
    }

    fn remap_in(&mut self, t: u32, f: &impl Fn(usize) -> usize) {
        if t == NIL {
            return;
        }
        self.push(t);
        let Node {
            l, r, begin, end, ..
        } = *self.n(t);
        let n = self.n_mut(t);
        (n.begin, n.end) = (narrow(f(wide(begin))), narrow(f(wide(end))));
        self.remap_in(l, f);
        self.remap_in(r, f);
        self.fix(t);
    }

    /// Calls `f` on the overlays a search for those ending at or after
    /// REACH and starting in BEGINS meets: each one in range, and the
    /// nodes on the paths to them, which `f` filters. A subtree ending
    /// before REACH is skipped, and so is a side whose starts lie outside
    /// BEGINS, so a query costs O(log o) for each overlay it finds.
    pub(crate) fn walk<'a>(
        &'a self,
        reach: usize,
        begins: RangeInclusive<usize>,
        f: &mut impl FnMut(Hit<'a>),
    ) {
        self.walk_in(self.root, 0, (reach, &begins), f);
    }

    fn walk_in<'a>(
        &'a self,
        t: u32,
        off: u32,
        (reach, begins): (usize, &RangeInclusive<usize>),
        f: &mut impl FnMut(Hit<'a>),
    ) {
        if t == NIL {
            return;
        }
        visit();
        let n = self.n(t);
        let (begin, limit) = (
            wide(n.begin.wrapping_add(off)),
            wide(n.limit.wrapping_add(off)),
        );
        if limit < reach {
            return;
        }
        let child = off.wrapping_add(n.lazy);
        if begin >= *begins.start() {
            self.walk_in(n.l, child, (reach, begins), f);
        }
        if let Some(id) = n.id {
            let end = wide(n.end.wrapping_add(off));
            f(Hit {
                id,
                begin,
                end,
                ov: &n.ov,
            });
        }
        if begin <= *begins.end() {
            self.walk_in(n.r, child, (reach, begins), f);
        }
    }

    /// The smallest start strictly after POS, in O(log o).
    pub(crate) fn first_begin_after(&self, pos: usize) -> Option<usize> {
        let pos = narrow(pos);
        let mut t = self.root;
        let mut off = 0u32;
        let mut best: Option<u32> = None;
        while t != NIL {
            visit();
            let n = self.n(t);
            let begin = n.begin.wrapping_add(off);
            let child = off.wrapping_add(n.lazy);
            if begin > pos {
                best = Some(best.map_or(begin, |b| b.min(begin)));
                t = n.l;
            } else {
                t = n.r;
            }
            off = child;
        }
        best.map(wide)
    }

    /// The largest start strictly before POS, in O(log o).
    pub(crate) fn last_begin_before(&self, pos: usize) -> Option<usize> {
        if pos == 0 {
            return None;
        }
        let pos = narrow(pos);
        let mut t = self.root;
        let mut off = 0u32;
        let mut best: Option<u32> = None;
        while t != NIL {
            visit();
            let n = self.n(t);
            let begin = n.begin.wrapping_add(off);
            let child = off.wrapping_add(n.lazy);
            if begin < pos {
                best = Some(best.map_or(begin, |b| b.max(begin)));
                t = n.r;
            } else {
                t = n.l;
            }
            off = child;
        }
        best.map(wide)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{Itree, NIL};
    use crate::anchors::AnchorId;
    use crate::overlays::Overlay;
    use std::cell::{Cell, RefCell};
    use std::collections::HashSet;

    thread_local! {
        /// Nodes the walks and edits on this thread visited.
        pub(crate) static VISITS: Cell<usize> = const { Cell::new(0) };
        /// The nodes written while it is Some.
        pub(super) static WRITES: RefCell<Option<Vec<u32>>> = const { RefCell::new(None) };
    }

    /// N overlays over 5..10, shifted by an insert before them so pending
    /// offsets sit below, and one more at 100..110. An insert at 50 moves
    /// only that one: it writes it, its ancestors and their children (an
    /// ancestor's offset pushed), never inside a subtree it leaves.
    #[test]
    fn an_edit_writes_only_the_paths_to_what_moves() {
        let id = |serial| AnchorId { origin: 0, serial };
        let ov = Overlay {
            front_advance: false,
            rear_advance: false,
            inserted: 0,
            evaporate: false,
            invisible: None,
            face: None,
            display: None,
            owner: 0,
        };
        let mut t = Itree::default();
        let n = 10_000;
        for i in 0..n {
            t.set(id(i), 5, 10, ov);
        }
        t.insert_gap(0, 1, false);
        t.set(id(n), 100, 110, ov);
        let mover = t.slot(id(n)).expect("made");
        let (mut path, mut x) = (HashSet::new(), mover);
        while x != NIL {
            path.insert(x);
            x = t.n(x).p;
        }
        let near: HashSet<u32> = path.iter().flat_map(|&a| [a, t.n(a).l, t.n(a).r]).collect();
        let pending = near
            .iter()
            .filter(|&&c| c != NIL && !path.contains(&c) && t.n(c).lazy != 0)
            .count();
        assert!(pending > 0, "no subtree left with an offset pending");
        WRITES.with(|w| *w.borrow_mut() = Some(Vec::new()));
        t.insert_gap(50, 1, false);
        let written = WRITES.with(|w| w.borrow_mut().take()).unwrap_or_default();
        assert_eq!(t.range(id(n)), Some((101, 111)));
        let stray: Vec<_> = written.iter().filter(|s| !near.contains(s)).collect();
        assert!(stray.is_empty(), "wrote {} nodes off the path", stray.len());
    }

    /// Chunks of A's arena not shared with B's.
    pub(crate) fn unshared(a: &Itree, b: &Itree) -> usize {
        a.arena.unshared(&b.arena)
    }
}

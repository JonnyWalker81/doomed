//! Markers and overlay ends: byte positions that move with edits, with
//! GNU's insertion types.
//!
//! Two treaps, one per bias, each ordered by position, whose subtrees carry
//! pending tags (`Tag`, applied to descendants, not the node), so an edit
//! costs O(log m) whatever the number of anchors: an insertion shifts a
//! subtree, and a deletion assigns its start to the subtree inside it.
//! Ported from `crates/romacs-vm/src/anchors.rs`. Nodes live in a chunked
//! arena and ids in a hash trie (`persist`), so a snapshot shares them and
//! its first edit copies the O(log m) chunks the edit's paths touch. Each anchor has a stable
//! id: a transaction's new markers keep theirs when the commit applies
//! them. Positions are below 4 GiB, as today's.

use crate::persist::{PMap, PVec};

/// Whether text inserted at an anchor goes before it (`Right`, GNU's
/// insertion type t) or after it (`Left`, nil).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Bias {
    Left,
    Right,
}

/// An anchor's identity: who made it (0 the core, else a transaction's
/// origin) and its serial there. Plain data, so ops can carry it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AnchorId {
    pub origin: u32,
    pub serial: u32,
}

const NIL: u32 = u32::MAX;

/// A pending change of position: `assign` (NIL for none), then `add`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Tag {
    assign: u32,
    add: u32,
}

const KEEP: Tag = Tag {
    assign: NIL,
    add: 0,
};

impl Tag {
    fn on(self, pos: u32) -> u32 {
        let base = if self.assign == NIL { pos } else { self.assign };
        base.wrapping_add(self.add)
    }

    /// This tag, then LATER.
    fn then(self, later: Tag) -> Tag {
        if later.assign == NIL {
            Tag {
                assign: self.assign,
                add: self.add.wrapping_add(later.add),
            }
        } else {
            later
        }
    }
}

/// A node, or a free slot (`id` None, `l` the next free one).
#[derive(Clone, Copy)]
struct Entry {
    l: u32,
    r: u32,
    p: u32,
    pos: u32,
    tag: Tag,
    right: bool,
    id: Option<AnchorId>,
    birth: u64,
}

fn prio(i: u32) -> u32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^ (x >> 15)
}

fn narrow(pos: usize) -> u32 {
    u32::try_from(pos).unwrap_or(u32::MAX - 1)
}

fn bias_of(right: bool) -> Bias {
    if right { Bias::Right } else { Bias::Left }
}

/// Where positions go when spans are deleted, read in ascending order.
struct SpanMap<'a> {
    spans: &'a [std::ops::Range<usize>],
    /// The first span not wholly before the last position read.
    next: usize,
    /// The bytes of the spans before it.
    gone: u32,
}

impl SpanMap<'_> {
    /// Where POS goes, POS not below the last position read.
    fn at(&mut self, pos: u32) -> u32 {
        while let Some(span) = self.spans.get(self.next).filter(|span| narrow(span.end) < pos) {
            self.gone += narrow(span.len());
            self.next += 1;
        }
        match self.spans.get(self.next) {
            Some(span) if narrow(span.start) <= pos => narrow(span.start) - self.gone,
            _ => pos - self.gone,
        }
    }
}

/// The anchors of one text.
#[derive(Clone)]
pub struct Anchors {
    arena: PVec<Entry>,
    slots: PMap<AnchorId, u32>,
    /// The left-biased tree's root, then the right-biased one's.
    roots: [u32; 2],
    /// Whether any node in each tree may carry a pending `Tag != KEEP`.
    has_tags: [bool; 2],
    free: u32,
    born: u64,
    /// The newest few anchors, kept out of the trees while they last:
    /// `save-excursion`'s point marker is made and dropped around a body
    /// that seldom edits, and a tree insertion and removal cost far more
    /// than that body's work. Edits move them here as the trees move
    /// theirs; past `PENDING_MAX` the oldest goes into its tree.
    pending: Vec<Pending>,
}

const PENDING_MAX: usize = 8;

#[derive(Clone, Copy)]
struct Pending {
    id: AnchorId,
    pos: u32,
    right: bool,
    birth: u64,
}

impl Default for Anchors {
    fn default() -> Self {
        Self {
            arena: PVec::default(),
            slots: PMap::default(),
            roots: [NIL; 2],
            has_tags: [false; 2],
            free: NIL,
            born: 0,
            pending: Vec::new(),
        }
    }
}

impl Anchors {
    #[inline(always)]
    fn e(&self, t: u32) -> &Entry {
        self.arena.get(t as usize)
    }

    #[inline(always)]
    fn e_mut(&mut self, t: u32) -> &mut Entry {
        self.arena.get_mut(t as usize)
    }

    fn apply(&mut self, t: u32, tag: Tag) {
        if t != NIL {
            let e = self.e_mut(t);
            e.pos = tag.on(e.pos);
            e.tag = e.tag.then(tag);
        }
    }

    #[cold]
    fn push_slow(&mut self, t: u32, l: u32, r: u32, tag: Tag) {
        self.apply(l, tag);
        self.apply(r, tag);
        self.e_mut(t).tag = KEEP;
    }

    #[inline(always)]
    fn push_entry(&mut self, t: u32) -> Entry {
        let e = *self.e(t);
        if e.tag != KEEP {
            self.push_slow(t, e.l, e.r, e.tag);
        }
        e
    }

    #[inline(always)]
    fn set_parent(&mut self, child: u32, parent: u32) {
        if child != NIL && self.e(child).p != parent {
            self.e_mut(child).p = parent;
        }
    }

    /// T split into the anchors before KEY and those at or after it.
    fn split(&mut self, t: u32, key: u32, tagged: bool) -> (u32, u32) {
        if t == NIL {
            return (NIL, NIL);
        }
        let Entry { l, r, pos, .. } = if tagged {
            self.push_entry(t)
        } else {
            *self.e(t)
        };
        if pos < key {
            let (a, b) = self.split(r, key, tagged);
            if a != r {
                self.e_mut(t).r = a;
                self.set_parent(a, t);
            }
            (t, b)
        } else {
            let (a, b) = self.split(l, key, tagged);
            if b != l {
                self.e_mut(t).l = b;
                self.set_parent(b, t);
            }
            (a, t)
        }
    }

    fn merge(&mut self, a: u32, b: u32, tagged: bool) -> u32 {
        if a == NIL {
            return b;
        }
        if b == NIL {
            return a;
        }
        if prio(a) > prio(b) {
            let r = if tagged {
                self.push_entry(a).r
            } else {
                self.e(a).r
            };
            let m = self.merge(r, b, tagged);
            if m != r {
                self.e_mut(a).r = m;
                self.set_parent(m, a);
            }
            a
        } else {
            let l = if tagged {
                self.push_entry(b).l
            } else {
                self.e(b).l
            };
            let m = self.merge(a, l, tagged);
            if m != l {
                self.e_mut(b).l = m;
                self.set_parent(m, b);
            }
            b
        }
    }

    fn link_root(&mut self, tree: usize, t: u32) {
        self.roots[tree] = t;
        if t == NIL {
            self.has_tags[tree] = false;
        } else {
            self.set_parent(t, NIL);
        }
    }

    /// T split into nodes with `(pos, slot) < (key, slot_tie)` and the rest.
    /// Used by `place_at` so equal-position anchors stay treap-balanced by slot.
    fn split_for_insert(&mut self, t: u32, key: u32, slot_tie: u32, tagged: bool) -> (u32, u32) {
        if t == NIL {
            return (NIL, NIL);
        }
        let Entry { l, r, pos, .. } = if tagged {
            self.push_entry(t)
        } else {
            *self.e(t)
        };
        if (pos, t) < (key, slot_tie) {
            let (a, b) = self.split_for_insert(r, key, slot_tie, tagged);
            if a != r {
                self.e_mut(t).r = a;
                self.set_parent(a, t);
            }
            (t, b)
        } else {
            let (a, b) = self.split_for_insert(l, key, slot_tie, tagged);
            if b != l {
                self.e_mut(t).l = b;
                self.set_parent(b, t);
            }
            (a, t)
        }
    }

    /// Iterative top-down treap insert of isolated SLOT (at POS in TREE):
    /// 1 pass, zero recursion, O(1) expected mutations. Ties at equal POS
    /// break by SLOT so many anchors at one position stay O(log n) deep.
    fn place_at(&mut self, slot: u32, pos: u32, tree: usize) {
        let slot_prio = prio(slot);
        let tagged = self.has_tags[tree];
        let mut cur = self.roots[tree];
        let mut parent = NIL;
        let mut go_left = false;
        while cur != NIL && slot_prio <= prio(cur) {
            let Entry { l, r, pos: cur_pos, .. } = if tagged {
                self.push_entry(cur)
            } else {
                *self.e(cur)
            };
            parent = cur;
            if (pos, slot) < (cur_pos, cur) {
                go_left = true;
                cur = l;
            } else {
                go_left = false;
                cur = r;
            }
        }
        if cur != NIL {
            let (sl, sr) = self.split_for_insert(cur, pos, slot, tagged);
            let e = self.e_mut(slot);
            (e.l, e.r, e.p) = (sl, sr, parent);
            self.set_parent(sl, slot);
            self.set_parent(sr, slot);
        } else if parent != NIL {
            self.e_mut(slot).p = parent;
        }
        if parent == NIL {
            self.roots[tree] = slot;
        } else if go_left {
            self.e_mut(parent).l = slot;
        } else {
            self.e_mut(parent).r = slot;
        }
    }

    fn place(&mut self, slot: u32) {
        let Entry { pos, right, .. } = *self.e(slot);
        self.place_at(slot, pos, usize::from(right));
    }

    #[cold]
    fn push_ancestors_deep(&mut self, i: u32) {
        let p = self.e(i).p;
        if p != NIL {
            self.push_ancestors_deep(p);
            let _ = self.push_entry(p);
        }
    }

    fn push_ancestors(&mut self, i: u32) {
        let mut path = [0_u32; 64];
        let mut n = 0_usize;
        let mut last_dirty = 0_usize;
        let mut p = self.e(i).p;
        while p != NIL {
            let e = self.e(p);
            if n < path.len() {
                path[n] = p;
                n += 1;
                if e.tag != KEEP {
                    last_dirty = n;
                }
            } else {
                self.push_ancestors_deep(p);
                let _ = self.push_entry(p);
                last_dirty = n;
                break;
            }
            p = e.p;
        }
        for &node in path[..last_dirty].iter().rev() {
            let _ = self.push_entry(node);
        }
    }

    fn detach(&mut self, i: u32) -> u32 {
        let tree = usize::from(self.e(i).right);
        let tagged = self.has_tags[tree];
        let Entry { l, r, p, pos, .. } = if tagged {
            self.push_ancestors(i);
            self.push_entry(i)
        } else {
            *self.e(i)
        };
        let sub = self.merge(l, r, tagged);
        if p == NIL {
            self.link_root(tree, sub);
        } else {
            let e = self.e_mut(p);
            if e.l == i {
                e.l = sub;
            } else {
                e.r = sub;
            }
            self.set_parent(sub, p);
        }
        let e = self.e_mut(i);
        (e.l, e.r, e.p, e.tag) = (NIL, NIL, NIL, KEEP);
        pos
    }

    /// Moves the anchors of TREE at or after KEY by ADD: a walk down one
    /// path, tagging each right subtree it leaves (no split, no merge).
    fn shift_from(&mut self, tree: usize, key: u32, add: u32) {
        let mut t = self.roots[tree];
        while t != NIL {
            let Entry { l, r, pos, .. } = self.push_entry(t);
            if pos >= key {
                self.e_mut(t).pos = pos.wrapping_add(add);
                if r != NIL {
                    self.has_tags[tree] = true;
                    self.apply(r, Tag { assign: NIL, add });
                }
                t = l;
            } else {
                t = r;
            }
        }
    }

    #[inline(always)]
    fn slot(&self, id: AnchorId) -> Option<u32> {
        self.slots.get(&id).copied()
    }

    fn has_in_range(&self, t: u32, above: Tag, (a, b): (u32, u32)) -> bool {
        if t == NIL {
            return false;
        }
        let e = self.e(t);
        let pos = above.on(e.pos);
        if (a..=b).contains(&pos) {
            return true;
        }
        let below = e.tag.then(above);
        (pos >= a && self.has_in_range(e.l, below, (a, b)))
            || (pos <= b && self.has_in_range(e.r, below, (a, b)))
    }

    fn collect(&self, t: u32, above: Tag, (a, b): (u32, u32), out: &mut Vec<(u32, u32)>) {
        if t == NIL {
            return;
        }
        let e = self.e(t);
        let pos = above.on(e.pos);
        let below = e.tag.then(above);
        if pos >= a {
            self.collect(e.l, below, (a, b), out);
        }
        if (a..=b).contains(&pos) {
            out.push((t, pos));
        }
        if pos <= b {
            self.collect(e.r, below, (a, b), out);
        }
    }
}

impl Anchors {
    /// How many anchors there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len() + self.pending.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.len() == 0 && self.pending.is_empty()
    }

    /// Whether the trees hold no anchor (pending ones aside).
    fn trees_empty(&self) -> bool {
        self.slots.len() == 0
    }

    fn pending_index(&self, id: AnchorId) -> Option<usize> {
        self.pending.iter().position(|p| p.id == id)
    }

    /// Put the oldest pending anchor into its tree.
    fn settle_oldest(&mut self) {
        let p = self.pending.remove(0);
        let bias = bias_of(p.right);
        self.create_in_tree(p.id, p.pos as usize, bias, p.birth);
    }

    #[inline]
    fn resolve_entry(&self, slot: u32) -> Option<usize> {
        let e = self.e(slot);
        let mut pos = e.pos;
        if self.has_tags[usize::from(e.right)] {
            let mut x = e.p;
            while x != NIL {
                let e = self.e(x);
                pos = e.tag.on(pos);
                x = e.p;
            }
        }
        usize::try_from(pos).ok()
    }

    /// Where ID is, None for an unknown id.
    #[must_use]
    pub fn resolve(&self, id: AnchorId) -> Option<usize> {
        if let Some(i) = self.pending_index(id) {
            return usize::try_from(self.pending[i].pos).ok();
        }
        self.resolve_entry(self.slot(id)?)
    }

    /// ID's insertion type.
    #[must_use]
    pub fn bias(&self, id: AnchorId) -> Option<Bias> {
        if let Some(i) = self.pending_index(id) {
            return Some(bias_of(self.pending[i].right));
        }
        Some(bias_of(self.e(self.slot(id)?).right))
    }

    /// When ID was made relative to the others: GNU's marker chain order.
    #[must_use]
    pub fn birth(&self, id: AnchorId) -> Option<u64> {
        if let Some(i) = self.pending_index(id) {
            return Some(self.pending[i].birth);
        }
        Some(self.e(self.slot(id)?).birth)
    }

    fn move_slot(&mut self, slot: u32, pos: usize, bias: Bias) {
        let right = bias == Bias::Right;
        if self.resolve_entry(slot) == Some(pos) && self.e(slot).right == right {
            return;
        }
        self.detach(slot);
        let e = self.e_mut(slot);
        e.pos = narrow(pos);
        e.right = right;
        self.place(slot);
    }

    fn fresh_entry(id: AnchorId, pos: usize, bias: Bias, birth: u64) -> Entry {
        Entry {
            l: NIL,
            r: NIL,
            p: NIL,
            pos: narrow(pos),
            tag: KEEP,
            right: bias == Bias::Right,
            id: Some(id),
            birth,
        }
    }

    /// Make ID at POS, or move it there when it exists.
    pub fn create(&mut self, id: AnchorId, pos: usize, bias: Bias) {
        if let Some(i) = self.pending_index(id) {
            (self.pending[i].pos, self.pending[i].right) = (narrow(pos), bias == Bias::Right);
            return;
        }
        if let Some(old) = self.slot(id) {
            self.move_slot(old, pos, bias);
            return;
        }
        if self.pending.len() == PENDING_MAX {
            self.settle_oldest();
        }
        self.pending.push(Pending { id, pos: narrow(pos), right: bias == Bias::Right, birth: self.born });
        self.born += 1;
    }

    /// Put ID, known to neither the trees nor the pending set, at POS in
    /// its tree with BIRTH.
    fn create_in_tree(&mut self, id: AnchorId, pos: usize, bias: Bias, birth: u64) {
        let mut created = NIL;
        let entry = Self::fresh_entry(id, pos, bias, birth);
        let existing = self.slots.insert_or_get(id, || {
            let slot = if self.free == NIL {
                self.arena.push(entry);
                narrow(self.arena.len() - 1)
            } else {
                let slot = self.free;
                self.free = self.arena.get(slot as usize).l;
                *self.arena.get_mut(slot as usize) = entry;
                slot
            };
            created = slot;
            slot
        });
        debug_assert!(existing.is_none(), "create_in_tree: {id:?} already in a tree");
        self.place_at(created, narrow(pos), usize::from(bias == Bias::Right));
    }

    /// Drop ID and return its last byte position; None when it is unknown.
    pub fn remove_with_pos(&mut self, id: AnchorId) -> Option<usize> {
        if let Some(i) = self.pending_index(id) {
            return usize::try_from(self.pending.remove(i).pos).ok();
        }
        let slot = self.slots.remove(&id)?;
        let pos = self.detach(slot);
        let free = self.free;
        let e = self.e_mut(slot);
        (e.id, e.l) = (None, free);
        self.free = slot;
        usize::try_from(pos).ok()
    }

    /// Drop ID; false when it is unknown.
    pub fn remove(&mut self, id: AnchorId) -> bool {
        self.remove_with_pos(id).is_some()
    }

    /// Move ID to POS with BIAS; false when it is unknown.
    pub fn set(&mut self, id: AnchorId, pos: usize, bias: Bias) -> bool {
        if let Some(i) = self.pending_index(id) {
            (self.pending[i].pos, self.pending[i].right) = (narrow(pos), bias == Bias::Right);
            return true;
        }
        let Some(slot) = self.slot(id) else {
            return false;
        };
        self.move_slot(slot, pos, bias);
        true
    }

    /// LEN bytes inserted at POS: anchors after it move, and those at it
    /// move when right-biased or `BEFORE_MARKERS` (`insert-before-markers`).
    pub fn insert(&mut self, pos: usize, len: usize, before_markers: bool) {
        if self.is_empty() || len == 0 {
            return;
        }
        let pos = narrow(pos);
        for p in &mut self.pending {
            if p.pos > pos || (p.pos == pos && (before_markers || p.right)) {
                p.pos = p.pos.wrapping_add(narrow(len));
            }
        }
        if self.trees_empty() {
            return;
        }
        let left = if before_markers {
            pos
        } else {
            pos.saturating_add(1)
        };
        self.shift_from(0, left, narrow(len));
        self.shift_from(1, pos, narrow(len));
    }

    /// A..B deleted: anchors inside go to A, those after it move back.
    pub fn delete(&mut self, a: usize, b: usize) {
        if self.is_empty() || a >= b {
            return;
        }
        let (a, b) = (narrow(a), narrow(b));
        for p in &mut self.pending {
            if p.pos > b {
                p.pos -= b - a;
            } else if p.pos > a {
                p.pos = a;
            }
        }
        if self.trees_empty() {
            return;
        }
        for tree in 0..2 {
            let tagged = self.has_tags[tree];
            let (lo, rest) = self.split(self.roots[tree], a + 1, tagged);
            let (mid, hi) = self.split(rest, b.saturating_add(1), tagged);
            if mid != NIL || hi != NIL {
                self.has_tags[tree] = true;
            }
            self.apply(mid, Tag { assign: a, add: 0 });
            self.apply(
                hi,
                Tag {
                    assign: NIL,
                    add: (b - a).wrapping_neg(),
                },
            );
            let tagged = self.has_tags[tree];
            let t = self.merge(lo, mid, tagged);
            let root = self.merge(t, hi, tagged);
            self.link_root(tree, root);
        }
    }

    /// SPANS deleted: ascending, disjoint and non-empty ranges of the
    /// positions as they are. Each anchor goes where deleting the spans one
    /// by one leaves it: inside or at the end of one, to its start. One
    /// walk over the anchors between the first span's start and the last
    /// one's end, and a shift of those after them.
    pub fn delete_spans(&mut self, spans: &[std::ops::Range<usize>]) {
        let (Some(first), Some(last)) = (spans.first(), spans.last()) else { return };
        if self.is_empty() {
            return;
        }
        for p in &mut self.pending {
            p.pos = SpanMap { spans, next: 0, gone: 0 }.at(p.pos);
        }
        if self.trees_empty() {
            return;
        }
        let (a, b) = (narrow(first.start), narrow(last.end));
        let gone = narrow(spans.iter().map(std::ops::Range::len).sum());
        for tree in 0..2 {
            let tagged = self.has_tags[tree];
            let (lo, rest) = self.split(self.roots[tree], a + 1, tagged);
            let (mid, hi) = self.split(rest, b.saturating_add(1), tagged);
            if mid != NIL || hi != NIL {
                self.has_tags[tree] = true;
            }
            self.remap_spans(mid, &mut SpanMap { spans, next: 0, gone: 0 });
            self.apply(hi, Tag { assign: NIL, add: gone.wrapping_neg() });
            let tagged = self.has_tags[tree];
            let t = self.merge(lo, mid, tagged);
            let root = self.merge(t, hi, tagged);
            self.link_root(tree, root);
        }
    }

    /// Each anchor of the subtree T, in order, moved by MAP.
    fn remap_spans(&mut self, t: u32, map: &mut SpanMap<'_>) {
        if t == NIL {
            return;
        }
        let Entry { l, r, pos, .. } = self.push_entry(t);
        self.remap_spans(l, map);
        self.e_mut(t).pos = map.at(pos);
        self.remap_spans(r, map);
    }

    /// Whether any anchor lies at positions A..=B.
    #[must_use]
    pub fn any_between(&self, a: usize, b: usize) -> bool {
        if self.is_empty() || a > b {
            return false;
        }
        let range = (narrow(a), narrow(b));
        self.pending.iter().any(|p| p.pos >= range.0 && p.pos <= range.1)
            || self.roots.iter().any(|&root| self.has_in_range(root, KEEP, range))
    }

    /// The anchors at positions A..=B, ordered by position, left-biased
    /// first at a position, with position and bias.
    #[must_use]
    pub fn between(&self, a: usize, b: usize) -> Vec<(AnchorId, usize, Bias)> {
        let range = (narrow(a), narrow(b));
        let mut sides = [Vec::new(), Vec::new()];
        for (tree, out) in sides.iter_mut().enumerate() {
            self.collect(self.roots[tree], KEEP, range, out);
        }
        let [left, right] = sides;
        let mut left = left.into_iter().peekable();
        let mut right = right.into_iter().peekable();
        let mut out = Vec::with_capacity(left.len() + right.len());
        loop {
            let take_left = match (left.peek(), right.peek()) {
                (Some(x), Some(y)) => x.1 <= y.1,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            let next = if take_left { left.next() } else { right.next() };
            let Some((t, pos)) = next else { break };
            if let Some(id) = self.e(t).id {
                let pos = usize::try_from(pos).unwrap_or(usize::MAX);
                out.push((id, pos, bias_of(!take_left)));
            }
        }
        if self.pending.iter().any(|p| p.pos >= range.0 && p.pos <= range.1) {
            for p in self.pending.iter().filter(|p| p.pos >= range.0 && p.pos <= range.1) {
                out.push((p.id, p.pos as usize, bias_of(p.right)));
            }
            out.sort_by_key(|&(_, pos, bias)| (pos, bias));
        }
        out
    }

    /// The smallest anchor position strictly after POS, in O(log m).
    #[must_use]
    pub fn next_after(&self, pos: usize) -> Option<usize> {
        let key = narrow(pos);
        let mut best: Option<u32> = None;
        for (tree, &root) in self.roots.iter().enumerate() {
            let tagged = self.has_tags[tree];
            let mut t = root;
            let mut above = KEEP;
            while t != NIL {
                #[cfg(test)]
                tests::visit();
                let e = self.e(t);
                let p = if tagged { above.on(e.pos) } else { e.pos };
                if tagged {
                    above = e.tag.then(above);
                }
                if p > key {
                    best = Some(best.map_or(p, |b| b.min(p)));
                    t = e.l;
                } else {
                    t = e.r;
                }
            }
        }
        for p in self.pending.iter().filter(|p| p.pos > key) {
            best = Some(best.map_or(p.pos, |b| b.min(p.pos)));
        }
        best.map(|p| p as usize)
    }

    /// The largest anchor position strictly before POS, in O(log m).
    #[must_use]
    pub fn prev_before(&self, pos: usize) -> Option<usize> {
        if pos == 0 {
            return None;
        }
        let key = narrow(pos);
        let mut best: Option<u32> = None;
        for (tree, &root) in self.roots.iter().enumerate() {
            let tagged = self.has_tags[tree];
            let mut t = root;
            let mut above = KEEP;
            while t != NIL {
                #[cfg(test)]
                tests::visit();
                let e = self.e(t);
                let p = if tagged { above.on(e.pos) } else { e.pos };
                if tagged {
                    above = e.tag.then(above);
                }
                if p < key {
                    best = Some(best.map_or(p, |b| b.max(p)));
                    t = e.r;
                } else {
                    t = e.l;
                }
            }
        }
        for p in self.pending.iter().filter(|p| p.pos < key) {
            best = Some(best.map_or(p.pos, |b| b.max(p.pos)));
        }
        best.map(|p| p as usize)
    }

    /// Every anchor's position, in no order.
    #[must_use]
    pub fn positions(&self) -> Vec<usize> {
        let mut found = Vec::with_capacity(self.len());
        for root in self.roots {
            self.collect(root, KEEP, (0, u32::MAX), &mut found);
        }
        found.into_iter().map(|(_, pos)| pos as usize).chain(self.pending.iter().map(|p| p.pos as usize)).collect()
    }

    /// Moves every anchor to F of its position; F keeps their order, so
    /// the trees keep their shape: O(m).
    pub fn remap(&mut self, f: &impl Fn(usize) -> usize) {
        for p in &mut self.pending {
            p.pos = narrow(f(p.pos as usize));
        }
        let mut todo: Vec<u32> = self.roots.into_iter().filter(|&t| t != NIL).collect();
        while let Some(t) = todo.pop() {
            let Entry { l, r, pos, .. } = self.push_entry(t);
            self.e_mut(t).pos = narrow(f(pos as usize));
            todo.extend([l, r].into_iter().filter(|&c| c != NIL));
        }
        self.has_tags = [false; 2];
    }

    /// The anchors at positions A..=B in the order they were made: GNU's
    /// marker chain and overlay order.
    #[must_use]
    pub fn in_range(&self, a: usize, b: usize) -> Vec<AnchorId> {
        let mut found: Vec<_> = self
            .between(a, b)
            .into_iter()
            .filter_map(|(id, ..)| Some((self.birth(id)?, id)))
            .collect();
        found.sort_unstable();
        found.into_iter().map(|(_, id)| id).collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// Nodes visited by `next_after` and `prev_before` on this thread.
        pub(crate) static VISITS: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn visit() {
        VISITS.with(|v| v.set(v.get() + 1));
    }

    fn id(serial: u32) -> AnchorId {
        AnchorId { origin: 0, serial }
    }

    #[test]
    fn insertion_types_and_insert_before_markers() {
        let mut t = Anchors::default();
        t.create(id(1), 5, Bias::Left);
        t.create(id(2), 5, Bias::Right);
        t.create(id(3), 9, Bias::Left);
        t.insert(5, 3, false);
        assert_eq!(
            (t.resolve(id(1)), t.resolve(id(2)), t.resolve(id(3))),
            (Some(5), Some(8), Some(12))
        );
        t.insert(5, 1, true);
        assert_eq!((t.resolve(id(1)), t.resolve(id(2))), (Some(6), Some(9)));
    }

    #[test]
    fn deletion_collapses_and_later_insertions_split_by_bias() {
        let mut t = Anchors::default();
        t.create(id(1), 2, Bias::Right);
        t.create(id(2), 4, Bias::Left);
        t.create(id(3), 10, Bias::Left);
        t.delete(1, 6);
        assert_eq!(
            (t.resolve(id(1)), t.resolve(id(2)), t.resolve(id(3))),
            (Some(1), Some(1), Some(5))
        );
        t.insert(1, 2, false);
        assert_eq!((t.resolve(id(1)), t.resolve(id(2))), (Some(3), Some(1)));
        let at: Vec<_> = t
            .between(0, 3)
            .into_iter()
            .map(|(i, p, _)| (i.serial, p))
            .collect();
        assert_eq!(at, vec![(2, 1), (1, 3)]);
    }

    #[test]
    fn ids_survive_removal_and_reuse_of_slots() {
        let mut t = Anchors::default();
        t.create(id(1), 1, Bias::Left);
        assert!(t.remove(id(1)));
        t.create(id(2), 7, Bias::Left);
        assert_eq!(t.resolve(id(1)), None);
        assert_eq!(t.resolve(id(2)), Some(7));
        assert!(t.birth(id(2)) > Some(0));
        assert!(!t.any_between(0, 6));
        assert!(t.any_between(7, 7));
        assert!(t.any_between(0, 10));
        assert!(!t.any_between(8, 10));
    }

    /// A plain model: every anchor's position and bias, edited by walking.
    #[derive(Default)]
    struct Model(Vec<(AnchorId, usize, Bias)>);

    impl Model {
        fn insert(&mut self, pos: usize, len: usize, before_markers: bool) {
            for (_, p, b) in &mut self.0 {
                if *p > pos || (*p == pos && (before_markers || *b == Bias::Right)) {
                    *p += len;
                }
            }
        }
        fn delete(&mut self, a: usize, b: usize) {
            for (_, p, _) in &mut self.0 {
                if *p > b {
                    *p -= b - a;
                } else if *p > a {
                    *p = a;
                }
            }
        }
        fn sorted(&self) -> Vec<(AnchorId, usize, Bias)> {
            let mut v = self.0.clone();
            v.sort_by_key(|&(i, p, b)| (p, b, i));
            v
        }
    }

    struct Lcg(u64);

    impl Lcg {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            usize::try_from(self.0 >> 33).unwrap_or(0) % n.max(1)
        }
    }

    fn step(t: &mut Anchors, m: &mut Model, r: &mut Lcg, next: &mut u32, len: &mut usize) {
        let bias = if r.below(2) == 0 {
            Bias::Left
        } else {
            Bias::Right
        };
        match r.below(6) {
            0 | 1 => {
                let (new, pos) = (id(*next), r.below(*len + 1));
                *next += 1;
                t.create(new, pos, bias);
                m.0.push((new, pos, bias));
            }
            2 if !m.0.is_empty() => {
                let which = r.below(m.0.len());
                let (moved, pos) = (m.0[which].0, r.below(*len + 1));
                assert!(t.set(moved, pos, bias));
                m.0[which] = (moved, pos, bias);
            }
            3 if !m.0.is_empty() => {
                let (gone, ..) = m.0.swap_remove(r.below(m.0.len()));
                assert!(t.remove(gone));
            }
            4 => {
                let (pos, n, before) = (r.below(*len + 1), 1 + r.below(5), r.below(4) == 0);
                t.insert(pos, n, before);
                m.insert(pos, n, before);
                *len += n;
            }
            _ => {
                let from = r.below(*len + 1);
                let to = from + r.below(*len - from + 1);
                t.delete(from, to);
                m.delete(from, to);
                *len -= to - from;
            }
        }
    }

    #[test]
    fn random_edits_agree_with_a_plain_model() {
        for seed in 1..40 {
            let (mut t, mut m, mut r) = (Anchors::default(), Model::default(), Lcg(seed));
            let (mut next, mut len) = (0, 50);
            for _ in 0..400 {
                step(&mut t, &mut m, &mut r, &mut next, &mut len);
                for &(i, p, b) in &m.0 {
                    assert_eq!((t.resolve(i), t.bias(i)), (Some(p), Some(b)), "seed {seed}");
                }
                let mut got = t.between(0, len);
                got.sort_by_key(|&(i, p, b)| (p, b, i));
                assert_eq!(got, m.sorted(), "seed {seed}");
                let order: Vec<_> = t.between(0, len).iter().map(|&(_, p, b)| (p, b)).collect();
                assert!(order.is_sorted(), "seed {seed}");
                let probe = r.below(len + 2);
                let exp_next = m.0.iter().map(|&(_, p, _)| p).filter(|&p| p > probe).min();
                let exp_prev = m.0.iter().map(|&(_, p, _)| p).filter(|&p| p < probe).max();
                assert_eq!(t.next_after(probe), exp_next, "seed {seed} next({probe})");
                assert_eq!(t.prev_before(probe), exp_prev, "seed {seed} prev({probe})");
            }
        }
    }

    /// Nodes the first edit after a snapshot copied, for M anchors.
    fn copied(m: u32, edit: impl Fn(&mut Anchors)) -> usize {
        let mut t = Anchors::default();
        for i in 0..m {
            let bias = if i % 3 == 0 { Bias::Right } else { Bias::Left };
            t.create(id(i), i as usize * 4, bias);
        }
        let snap = t.clone();
        edit(&mut t);
        for i in (0..m).step_by(97) {
            assert_eq!(
                snap.resolve(id(i)),
                Some(i as usize * 4),
                "the snapshot moved"
            );
        }
        t.arena.unshared(&snap.arena)
    }

    #[test]
    fn the_first_edit_after_a_snapshot_copies_a_path() {
        // The arena has m / 512 chunks; an edit copies O(log m) of them.
        for m in [1_000_u32, 10_000, 100_000] {
            let log = m.ilog2() as usize;
            let mid = m as usize * 2;
            let insert = copied(m, |t| t.insert(mid, 3, false));
            let delete = copied(m, |t| t.delete(mid / 2, mid + mid / 2));
            let set = copied(m, |t| assert!(t.set(id(7), mid, Bias::Left)));
            for n in [insert, delete, set] {
                assert!(n <= 10 * log, "{m} anchors: {n} nodes copied");
            }
        }
    }

    #[test]
    fn in_range_gives_creation_order() {
        let mut t = Anchors::default();
        for (serial, pos, bias) in [
            (1, 9, Bias::Left),
            (2, 3, Bias::Right),
            (3, 6, Bias::Left),
            (4, 3, Bias::Left),
        ] {
            t.create(id(serial), pos, bias);
        }
        let serials = |v: Vec<AnchorId>| v.into_iter().map(|i| i.serial).collect::<Vec<_>>();
        assert_eq!(serials(t.in_range(3, 9)), vec![1, 2, 3, 4]);
        assert_eq!(serials(t.in_range(3, 6)), vec![2, 3, 4]);
    }
}

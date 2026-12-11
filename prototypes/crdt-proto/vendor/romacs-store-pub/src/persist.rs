//! Shared storage for the anchor registry, so a snapshot does not copy it:
//! a vector of 512-entry chunks under a 32-wide trie of chunk pointers,
//! whose top level (at most 32 pointers) is held inline (a clone copies
//! it, the first write after it one path), and a hash trie of entries (a
//! clone is O(1), a write copies one path of 32-wide nodes). The trie is
//! over chunks, not entries: one over entries paid a `make_mut` a level on
//! every tree write, 1.6x the markers row; a flat directory of chunks made
//! the first write after each snapshot copy a pointer per chunk.

use std::hash::{BuildHasher, Hash};
use std::sync::Arc;

const BITS: u32 = 5;
const WIDTH: usize = 1 << BITS;
const MASK: usize = WIDTH - 1;

/// Entries a chunk holds.
const CHUNK: usize = 512;

/// A chunk of entries, or up to 32 children by the chunk number's bits.
enum VNode<T> {
    Leaf(Vec<T>),
    Inner(Vec<Arc<VNode<T>>>),
}

impl<T: Clone> Clone for VNode<T> {
    fn clone(&self) -> Self {
        match self {
            VNode::Leaf(items) => VNode::Leaf(items.clone()),
            VNode::Inner(kids) => {
                #[cfg(test)]
                tests::count_refs(kids.len());
                VNode::Inner(kids.clone())
            }
        }
    }
}

/// A vector of chunks under a trie of chunk pointers, each node shared
/// until written: a clone copies the top level (at most 32 pointers), and
/// a write copies the O(log m) nodes above the chunk it touches, and it.
pub(crate) struct PVec<T> {
    /// Up to 32 subtrees, each `height` levels above its chunks.
    top: Vec<Arc<VNode<T>>>,
    height: u32,
    len: usize,
}

impl<T> Clone for PVec<T> {
    fn clone(&self) -> Self {
        #[cfg(test)]
        tests::count_refs(self.top.len());
        Self {
            top: self.top.clone(),
            height: self.height,
            len: self.len,
        }
    }
}

impl<T> Default for PVec<T> {
    fn default() -> Self {
        Self {
            top: Vec::new(),
            height: 0,
            len: 0,
        }
    }
}

/// Chunk C's entries under NODE, SHIFT the bits its levels take.
#[inline(always)]
fn chunk<T>(mut node: &VNode<T>, c: usize, mut shift: u32) -> &[T] {
    loop {
        match node {
            VNode::Leaf(items) => return items,
            VNode::Inner(kids) => {
                shift -= BITS;
                match kids.get((c >> shift) & MASK) {
                    Some(kid) => node = kid,
                    None => return &[],
                }
            }
        }
    }
}

/// A node at SHIFT bits above the chunks, empty.
fn fresh<T>(shift: u32) -> Arc<VNode<T>> {
    Arc::new(if shift == 0 {
        VNode::Leaf(Vec::new())
    } else {
        VNode::Inner(Vec::with_capacity(WIDTH))
    })
}

/// Chunk C's entries under NODE, unshared, made when it is the next one.
#[inline(always)]
fn chunk_mut<T: Clone>(mut node: &mut Arc<VNode<T>>, c: usize, mut shift: u32) -> &mut Vec<T> {
    loop {
        match Arc::make_mut(node) {
            VNode::Leaf(items) => return items,
            VNode::Inner(kids) => {
                shift -= BITS;
                let k = (c >> shift) & MASK;
                if k == kids.len() {
                    kids.push(fresh(shift));
                }
                node = &mut kids[k];
            }
        }
    }
}

impl<T: Clone> PVec<T> {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub(crate) fn get(&self, i: usize) -> &T {
        let (c, off) = (i / CHUNK, i % CHUNK);
        if self.height == 0 {
            if let VNode::Leaf(items) = &*self.top[c] {
                return &items[off];
            }
            unreachable!("height 0 holds only leaves")
        }
        self.get_deep(c, off)
    }

    #[cold]
    fn get_deep(&self, c: usize, off: usize) -> &T {
        let shift = BITS * self.height;
        &chunk(&self.top[c >> shift], c, shift)[off]
    }

    #[inline(always)]
    pub(crate) fn get_mut(&mut self, i: usize) -> &mut T {
        let (c, off) = (i / CHUNK, i % CHUNK);
        if self.height == 0 {
            if let VNode::Leaf(items) = Arc::make_mut(&mut self.top[c]) {
                return &mut items[off];
            }
            unreachable!("height 0 holds only leaves")
        }
        self.get_mut_deep(c, off)
    }

    #[cold]
    fn get_mut_deep(&mut self, c: usize, off: usize) -> &mut T {
        let shift = BITS * self.height;
        &mut chunk_mut(&mut self.top[c >> shift], c, shift)[off]
    }

    pub(crate) fn push(&mut self, x: T) {
        let c = self.len / CHUNK;
        if c >> (BITS * self.height) == WIDTH {
            let below = std::mem::take(&mut self.top);
            self.top = vec![Arc::new(VNode::Inner(below))];
            self.height += 1;
        }
        let shift = BITS * self.height;
        if c >> shift == self.top.len() {
            self.top.push(fresh(shift));
        }
        chunk_mut(&mut self.top[c >> shift], c, shift).push(x);
        self.len += 1;
    }

    /// How many of this vector's chunks are not shared with OTHER's.
    #[cfg(test)]
    pub(crate) fn unshared(&self, other: &Self) -> usize {
        let same = other.height == self.height;
        self.top
            .iter()
            .enumerate()
            .map(|(i, t)| unshared(t, other.top.get(i).filter(|_| same)))
            .sum()
    }
}

#[cfg(test)]
fn unshared<T>(mine: &Arc<VNode<T>>, theirs: Option<&Arc<VNode<T>>>) -> usize {
    if theirs.is_some_and(|t| Arc::ptr_eq(mine, t)) {
        return 0;
    }
    match (&**mine, theirs.map(|t| &**t)) {
        (VNode::Leaf(_), _) => 1,
        (VNode::Inner(kids), Some(VNode::Inner(other))) => kids
            .iter()
            .enumerate()
            .map(|(i, k)| unshared(k, other.get(i)))
            .sum(),
        (VNode::Inner(kids), _) => kids.iter().map(|k| unshared(k, None)).sum(),
    }
}

/// An inner node's children, by the next five bits of the hash.
type Kids<K, V> = Box<[Option<Arc<MNode<K, V>>>; WIDTH]>;

enum MNode<K, V> {
    Leaf(Vec<(u64, K, V)>),
    Inner(Kids<K, V>),
}

impl<K: Clone, V: Clone> Clone for MNode<K, V> {
    fn clone(&self) -> Self {
        match self {
            MNode::Leaf(items) => MNode::Leaf(items.clone()),
            MNode::Inner(kids) => MNode::Inner(kids.clone()),
        }
    }
}

/// Entries a leaf holds before it splits (unless the hash is used up).
const LEAF: usize = 32;

/// A hash trie of 32-wide nodes, copied by path on write.
pub(crate) struct PMap<K, V> {
    root: Arc<MNode<K, V>>,
    len: usize,
}

impl<K, V> Clone for PMap<K, V> {
    fn clone(&self) -> Self {
        Self {
            root: Arc::clone(&self.root),
            len: self.len,
        }
    }
}

impl<K, V> Default for PMap<K, V> {
    fn default() -> Self {
        Self {
            root: Arc::new(MNode::Leaf(Vec::new())),
            len: 0,
        }
    }
}

fn hash(k: &impl Hash) -> u64 {
    let h = rustc_hash::FxBuildHasher
        .hash_one(k)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^ (h >> 29)
}

fn slot(h: u64, shift: u32) -> usize {
    usize::try_from(h >> shift).unwrap_or(0) & MASK
}

impl<K: Clone + Eq + Hash, V: Clone> PMap<K, V> {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn get(&self, k: &K) -> Option<&V> {
        let (h, mut node, mut shift) = (hash(k), &*self.root, 0);
        loop {
            match node {
                MNode::Inner(kids) => {
                    node = kids[slot(h, shift)].as_deref()?;
                    shift += BITS;
                }
                MNode::Leaf(items) => {
                    return items
                        .iter()
                        .find(|(eh, ek, _)| *eh == h && ek == k)
                        .map(|e| &e.2);
                }
            }
        }
    }

    /// Set K to V; the old value, if any.
    pub(crate) fn insert(&mut self, k: K, v: V) -> Option<V> {
        let old = put(&mut self.root, hash(&k), 0, k, v);
        if old.is_none() {
            self.len += 1;
        }
        old
    }

    /// Insert `make()` under K when K is absent (returning None); when K is
    /// already present, return `Some(existing)` without calling `make`.
    pub(crate) fn insert_or_get(&mut self, k: K, make: impl FnOnce() -> V) -> Option<V> {
        let existing = put_if_absent(&mut self.root, hash(&k), 0, k, make);
        if existing.is_none() {
            self.len += 1;
        }
        existing
    }

    pub(crate) fn remove(&mut self, k: &K) -> Option<V> {
        let (h, mut node, mut shift) = (hash(k), &mut self.root, 0);
        let old = loop {
            match Arc::make_mut(node) {
                MNode::Inner(kids) => {
                    node = kids[slot(h, shift)].as_mut()?;
                    shift += BITS;
                }
                MNode::Leaf(items) => {
                    let i = items.iter().position(|(eh, ek, _)| *eh == h && ek == k)?;
                    break items.swap_remove(i).2;
                }
            }
        };
        self.len -= 1;
        Some(old)
    }
}

fn put<K: Clone + Eq, V: Clone>(
    mut node: &mut Arc<MNode<K, V>>,
    h: u64,
    mut shift: u32,
    k: K,
    v: V,
) -> Option<V> {
    loop {
        let cur = Arc::make_mut(node);
        if let MNode::Leaf(items) = cur {
            if let Some(e) = items.iter_mut().find(|(eh, ek, _)| *eh == h && *ek == k) {
                return Some(std::mem::replace(&mut e.2, v));
            }
            if items.len() < LEAF || shift + BITS >= u64::BITS {
                items.push((h, k, v));
                return None;
            }
            let mut kids: Kids<K, V> = Box::new(std::array::from_fn(|_| None));
            for (eh, ek, ev) in items.drain(..) {
                let kid =
                    kids[slot(eh, shift)].get_or_insert_with(|| Arc::new(MNode::Leaf(Vec::new())));
                put(kid, eh, shift + BITS, ek, ev);
            }
            *cur = MNode::Inner(kids);
        }
        match cur {
            MNode::Inner(kids) => {
                node =
                    kids[slot(h, shift)].get_or_insert_with(|| Arc::new(MNode::Leaf(Vec::new())));
                shift += BITS;
            }
            MNode::Leaf(_) => return None,
        }
    }
}

fn put_if_absent<K: Clone + Eq, V: Clone>(
    mut node: &mut Arc<MNode<K, V>>,
    h: u64,
    mut shift: u32,
    k: K,
    make: impl FnOnce() -> V,
) -> Option<V> {
    loop {
        let cur = Arc::make_mut(node);
        if let MNode::Leaf(items) = cur {
            if let Some(e) = items.iter().find(|(eh, ek, _)| *eh == h && *ek == k) {
                return Some(e.2.clone());
            }
            let v = make();
            if items.len() < LEAF || shift + BITS >= u64::BITS {
                items.push((h, k, v));
                return None;
            }
            let mut kids: Kids<K, V> = Box::new(std::array::from_fn(|_| None));
            for (eh, ek, ev) in items.drain(..) {
                let kid =
                    kids[slot(eh, shift)].get_or_insert_with(|| Arc::new(MNode::Leaf(Vec::new())));
                put(kid, eh, shift + BITS, ek, ev);
            }
            *cur = MNode::Inner(kids);
            let kid = match cur {
                MNode::Inner(kids) => {
                    kids[slot(h, shift)].get_or_insert_with(|| Arc::new(MNode::Leaf(Vec::new())))
                }
                MNode::Leaf(_) => unreachable!(),
            };
            let _ = put(kid, h, shift + BITS, k, v);
            return None;
        }
        match cur {
            MNode::Inner(kids) => {
                node =
                    kids[slot(h, shift)].get_or_insert_with(|| Arc::new(MNode::Leaf(Vec::new())));
                shift += BITS;
            }
            MNode::Leaf(_) => return None,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static REFS: Cell<usize> = const { Cell::new(0) };
    }

    /// A clone of the chunk directory copied N pointers.
    pub(crate) fn count_refs(n: usize) {
        REFS.with(|r| r.set(r.get() + n));
    }

    /// The pointers chunk directories copied since the last call.
    pub(crate) fn take_copied_refs() -> usize {
        REFS.with(|r| r.replace(0))
    }

    #[test]
    fn a_vector_grows_and_shares_untouched_nodes() {
        let mut v = PVec::default();
        for i in 0..5_000 {
            v.push(i);
        }
        assert_eq!((v.len(), *v.get(0), *v.get(4_999)), (5_000, 0, 4_999));
        let snap = v.clone();
        *v.get_mut(1_234) = 7;
        assert_eq!((*v.get(1_234), *snap.get(1_234)), (7, 1_234));
        assert_eq!(v.unshared(&snap), 1);
    }

    #[test]
    fn a_write_after_a_clone_copies_one_path_whatever_the_size() {
        for n in [1_000, 100_000, 300_000] {
            let mut v = PVec::default();
            for i in 0..n {
                v.push(i);
            }
            assert!((0..n).all(|i| *v.get(i) == i));
            let _ = take_copied_refs();
            let snap = v.clone();
            *v.get_mut(n / 2) = 0;
            v.push(n);
            let copied = take_copied_refs();
            assert!(copied <= WIDTH + 2 * 3 * WIDTH, "{n}: {copied}");
            assert_eq!((*snap.get(n / 2), *v.get(n)), (n / 2, n));
            assert!(v.unshared(&snap) <= 2);
        }
    }

    #[test]
    fn a_map_splits_its_leaves_and_keeps_every_key() {
        let mut m = PMap::default();
        for i in 0..10_000_u32 {
            assert_eq!(m.insert(i, i * 2), None);
        }
        let snap = m.clone();
        assert_eq!(m.insert(5, 0), Some(10));
        assert_eq!(m.remove(&6), Some(12));
        assert_eq!(
            (m.len(), m.get(&5), m.get(&6), m.get(&9_999)),
            (9_999, Some(&0), None, Some(&19_998))
        );
        assert_eq!(
            (snap.len(), snap.get(&5), snap.get(&6)),
            (10_000, Some(&10), Some(&12))
        );
    }
}

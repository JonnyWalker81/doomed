//! GNU-compatible Lisp hash tables (`src/fns.c` at the pinned GNU revision).
//!
//! Slot model: GNU keeps entries in a `key_and_value` slot array with a LIFO
//! free list, and `maphash` walks slot indices (`DOHASH_SAFE`). Iteration
//! order and mutation during iteration are therefore functions of the slot
//! model alone, which is reproduced exactly: growth sizes, free-list order
//! and the `clrhash` reset (only when the table has entries).
//!
//! Moving collection: a key's hash may read a private heap index, which
//! compaction changes. Such entries carry a `moving` bit; the collector
//! rewrites every key and value and marks the table stale when a moving key's
//! bits change, and the bucket index is rebuilt before the next lookup.
//! Content-hashed keys (numbers, symbols, strings, trees of those) are never
//! re-hashed. Slot indices never move, so iteration order is independent of
//! collection. No borrowed `&Value` outlives a single primitive call.
use super::*;
use crate::table::Stores;
#[cfg(test)]
#[path = "fixnum_hash_tests.rs"]
mod fixnum_tag_tests;
#[path = "hash_walk.rs"]
mod walk;
use walk::{WALK_CHUNK, Walk};
#[path = "hash_kinds.rs"]
mod kinds;
pub(super) use kinds::{Native, Test, Weakness};

#[cfg(feature = "test-hooks")]
thread_local! {
    /// Stores into declaration tables (`Vm::declaration_hash_put` and
    /// `Vm::declaration_hash_remove`) this thread's VMs made.
    static DECLARATION_STORES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
/// The stores into declaration tables this thread's VMs have made: tables
/// that are no one buffer's, so a store into one is a store every buffer
/// shares (`tests/locals_shared_stores.rs`). Only under the `test-hooks`
/// feature, which only test targets enable.
#[cfg(feature = "test-hooks")]
pub fn declaration_stores() -> u64 {
    DECLARATION_STORES.with(std::cell::Cell::get)
}
#[inline]
fn count_declaration_store() {
    #[cfg(feature = "test-hooks")]
    DECLARATION_STORES.with(|stores| stores.set(stores.get() + 1));
}

/// Marks an unused slot. `UNBOUND` is never a Lisp-visible value, and tag 7
/// is neither marked nor rewritten by the collector.
pub(super) const UNUSED: Value = Value::UNBOUND;
const END: u32 = u32::MAX;
/// GNU's index cannot exceed 2^31 - 1 buckets: `:size` 2^30 and above fail.
const MAXIMUM_SIZE: i64 = 1 << 30;

#[inline]
fn immediate_identity_key(key: Value) -> bool {
    key.0 & 3 == 1 || symbol_identity_key(key)
}
#[inline]
fn symbol_identity_key(key: Value) -> bool {
    key.0 & 7 == 7 || key == Value::NIL || key == Value::TRUE
}


#[derive(Clone, romacs_snapshot::Snapshot)]
// GC_PUBLIC: hash table accessors
pub(super) struct HashTable {
    pub(super) test: Test,
    pub(super) weakness: Weakness,
    /// Private buffer-local tables can compact their unobservable slot layout.
    pub(super) local_bindings: bool,
    /// GNU `table_size`: observable through `hash-table-size` and growth.
    size: usize,
    /// Materialized slots `0..keys.len()`; slots beyond are untouched and free.
    keys: Vec<Value>,
    values: Vec<Value>,
    hashes: Vec<u64>,
    moving: Vec<bool>,
    next: Vec<u32>,
    buckets: Vec<u32>,
    /// Freed slots, most recently freed last (GNU's free-list head).
    free: Vec<u32>,
    count: usize,
    stale: bool,
}
impl HashTable {
    pub(super) fn new(test: Test, weakness: Weakness, size: usize) -> Self {
        Self {
            test,
            weakness,
            local_bindings: false,
            size,
            keys: vec![],
            values: vec![],
            hashes: vec![],
            moving: vec![],
            next: vec![],
            buckets: vec![END; 8],
            free: vec![],
            count: 0,
            stale: false,
        }
    }
    pub(super) fn new_local_bindings() -> Self {
        let mut table = Self::new(Test::Eq, Weakness::Key, 65);
        table.local_bindings = true;
        table
    }
    /// Sweeping removes edges but ordinary GNU tables retain their slot array.
    /// Only private local tables shed dead slots and capacity after collection.
    pub(super) fn compact_local_bindings(&mut self) {
        if !self.local_bindings || self.count == self.keys.len() {
            return;
        }
        let mut compact = Self::new_local_bindings();
        for (i, key, value) in self.entries() {
            compact.insert(key, value, self.hashes[i], self.moving[i]);
        }
        // Existing hashes may refer to pre-compaction buffer indices. Preserve
        // invalidation until the normal lazy rehash can recompute them.
        compact.stale = self.stale;
        *self = compact;
    }
    pub(super) fn count(&self) -> usize {
        self.count
    }
    pub(super) fn size(&self) -> usize {
        self.size
    }
    /// The free list as later inserts observe it, the slot the next one
    /// takes last. A bottom run that continues the fresh slot order, the
    /// last materialized slot down, is dropped: such a table takes the same
    /// slots as one that never materialized them. With the count it fixes
    /// where later entries iterate.
    pub(super) fn free_slots(&self) -> &[u32] {
        let len = self.keys.len();
        let fresh = self.free.iter().enumerate().take_while(|&(k, &slot)| slot as usize + k + 1 == len).count();
        &self.free[fresh..]
    }
    /// The hash slot I's lookups compare, which a key mutated since its
    /// insertion no longer has; None when it read a heap index, which a
    /// collection moves.
    pub(super) fn content_hash(&self, i: usize) -> Option<u64> {
        (!self.moving[i]).then(|| self.hashes[i])
    }
    pub(super) fn entry(&self, i: usize) -> Option<(Value, Value)> {
        let key = *self.keys.get(i)?;
        (key != UNUSED).then(|| (key, self.values[i]))
    }
    pub(super) fn entries(&self) -> impl Iterator<Item = (usize, Value, Value)> + '_ {
        self.keys
            .iter()
            .zip(&self.values)
            .enumerate()
            .filter(|(_, (k, _))| **k != UNUSED)
            .map(|(i, (k, v))| (i, *k, *v))
    }
    /// First used slot at or after `from` (one `DOHASH_SAFE` step).
    pub(super) fn next_used(&self, from: usize) -> Option<usize> {
        (from..self.keys.len()).find(|&i| self.keys[i] != UNUSED)
    }
    fn bucket(&self, hash: u64) -> usize {
        (mix(hash) as usize) & (self.buckets.len() - 1)
    }
    /// Head of the collision chain for `hash`; END when empty.
    fn chain(&self, hash: u64) -> u32 {
        debug_assert!(!self.stale, "hash table lookup through a stale index");
        self.buckets[self.bucket(hash)]
    }
    #[inline]
    fn identity_slot(&self, key: Value, hash: u64) -> Option<usize> {
        let mut at = self.chain(hash);
        while at != END {
            let slot = at as usize;
            if self.keys[slot] == key {
                return Some(slot);
            }
            at = self.next[slot];
        }
        None
    }
    /// Every native test handles fixnums by identity, as do `eq` and
    /// `eql` for symbols. Request the arena's barrier after the lookup.
    #[inline]
    pub(super) fn put_immediate_key<'a, const FIXNUM_KEY: bool>(
        &mut self, key: Value, value: Value, outside_image: bool,
        stores: impl FnOnce() -> Stores<'a>,
    ) -> bool {
        if self.stale || !FIXNUM_KEY && !matches!(self.test, Test::Eq | Test::Eql) {
            return false;
        }
        let found = self.identity_slot(key, key.0);
        if let Some(slot) = found
            && outside_image
            && self.weakness == Weakness::None
            && value.0 & 3 == 1
        {
            self.values[slot] = value;
        } else {
            self.put(stores(), found, key, value, key.0, false);
        }
        true
    }
    /// `puthash` after a lookup that found slot FOUND, or none. Every table
    /// tells its stores, weak ones too: a key-weak table holds its value while
    /// the key lives, so a generational collector needs the edge, and the
    /// barrier's slow path decides what a store means for the table it is in.
    #[inline]
    fn put(&mut self, mut stores: Stores<'_>, found: Option<usize>, key: Value, value: Value, hash: u64, moving: bool) {
        if let Some(slot) = found {
            stores.stored(value);
            self.values[slot] = value;
        } else {
            stores.stored(key);
            stores.stored(value);
            self.insert(key, value, hash, moving);
        }
    }
    /// GNU `hash_put` after a failed lookup, including `maybe_resize_hash_table`.
    fn insert(&mut self, key: Value, value: Value, hash: u64, moving: bool) {
        assert!(!self.stale && key != UNUSED);
        if self.free.is_empty() && self.keys.len() == self.size {
            let base = self.size.max(6);
            self.size = if self.size == 0 {
                6
            } else if base <= 64 {
                base * 4
            } else {
                base * 2
            };
        }
        let i = match self.free.pop() {
            Some(i) => i as usize,
            None => {
                self.keys.push(UNUSED);
                self.values.push(Value::NIL);
                self.hashes.push(0);
                self.moving.push(false);
                self.next.push(END);
                self.keys.len() - 1
            }
        };
        self.keys[i] = key;
        self.values[i] = value;
        self.hashes[i] = hash;
        self.moving[i] = moving;
        self.count += 1;
        if self.keys.len() * 2 > self.buckets.len() {
            self.rebuild();
        } else {
            let b = self.bucket(hash);
            self.next[i] = self.buckets[b];
            self.buckets[b] = i as u32;
        }
    }
    /// GNU `hash_remove_from_table` for a slot found by lookup.
    fn remove(&mut self, i: usize) {
        assert!(!self.stale);
        let b = self.bucket(self.hashes[i]);
        if self.buckets[b] == i as u32 {
            self.buckets[b] = self.next[i];
        } else {
            let mut at = self.buckets[b];
            while self.next[at as usize] != i as u32 {
                at = self.next[at as usize];
            }
            self.next[at as usize] = self.next[i];
        }
        self.release(i);
    }
    fn release(&mut self, i: usize) {
        self.keys[i] = UNUSED;
        self.values[i] = Value::NIL;
        self.moving[i] = false;
        self.next[i] = END;
        self.free.push(i as u32);
        self.count -= 1;
    }
    /// GNU `hash_clear`: a table with no entries keeps its free-list order.
    fn clear(&mut self) {
        if self.count == 0 {
            return;
        }
        self.keys.clear();
        self.values.clear();
        self.hashes.clear();
        self.moving.clear();
        self.next.clear();
        self.free.clear();
        self.buckets = vec![END; 8];
        self.count = 0;
        self.stale = false;
    }
    /// Collector removal of a dead weak entry; the chain is rebuilt lazily.
    pub(super) fn sweep(&mut self, i: usize) {
        self.release(i);
        self.stale = true;
    }
    fn rebuild(&mut self) {
        let wanted = (self.keys.len() * 2).next_power_of_two().max(8);
        self.buckets.clear();
        self.buckets.resize(wanted, END);
        for i in 0..self.keys.len() {
            self.next[i] = END;
            if self.keys[i] != UNUSED {
                let b = self.bucket(self.hashes[i]);
                self.next[i] = self.buckets[b];
                self.buckets[b] = i as u32;
            }
        }
    }
    /// A strong table's slots, its keys and its values in step, which the
    /// mark reads in parts; None for a weak one, whose entries the mark's
    /// rounds decide. A free slot's key is `UNUSED`.
    pub(super) fn strong_slots(&self) -> Option<(&[Value], &[Value])> {
        (self.weakness == Weakness::None).then_some((&self.keys, &self.values))
    }
    /// Strong edges. Weak tables are visited by the collector's fixpoint.
    pub(super) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        for i in 0..self.keys.len() {
            if self.keys[i] != UNUSED {
                visit(&mut self.keys[i]);
                visit(&mut self.values[i]);
            }
        }
    }
    /// Compaction forwarding. A moved index-hashed key invalidates the index.
    pub(super) fn forward(&mut self, rewrite: &mut impl FnMut(&mut Value)) {
        for i in 0..self.keys.len() {
            if self.keys[i] == UNUSED {
                continue;
            }
            let old = self.keys[i];
            rewrite(&mut self.keys[i]);
            rewrite(&mut self.values[i]);
            if self.moving[i] && self.keys[i] != old {
                self.stale = true;
            }
        }
    }
    pub(super) fn storage_bytes(&self, capacity: bool) -> usize {
        let per = 2 * size_of::<Value>() + size_of::<u64>() + size_of::<bool>() + 4;
        size_of::<Self>()
            + if capacity {
                self.keys.capacity() * per + self.buckets.capacity() * 4 + self.free.capacity() * 4
            } else {
                self.keys.len() * per + self.buckets.len() * 4 + self.free.len() * 4
            }
    }
}

/// splitmix64 finalizer, for bucket selection only. Hashes are not Lisp-visible.
fn mix(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
/// GNU `sxhash_combine`.
fn combine(x: u64, y: u64) -> u64 {
    (x << 4).wrapping_add(x >> 60).wrapping_add(y)
}
const HASH_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

#[inline]
fn fold_hash_bytes(bytes: &[u8], hash: u64) -> u64 {
    bytes.iter().fold(hash, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Only a standalone Lisp hash supplies a stop probe. Table hashing and
/// rehashing always finish, and use the same byte fold.
fn hash_bytes<const POLL: bool>(bytes: &[u8], vm: &Vm) -> Option<u64> {
    use crate::quit::KERNEL_CHUNK;
    if !POLL || bytes.len() <= KERNEL_CHUNK {
        return Some(fold_hash_bytes(bytes, HASH_OFFSET));
    }
    let mut hash = HASH_OFFSET;
    for (index, chunk) in bytes.chunks(KERNEL_CHUNK).enumerate() {
        if index != 0 && vm.own_stop_due() { return None; }
        hash = fold_hash_bytes(chunk, hash);
    }
    Some(hash)
}
const SXHASH_MAX_DEPTH: usize = 3;
const SXHASH_MAX_LEN: usize = 7;

/// Lisp-visible failures, converted to GNU-shaped signals at the boundary.
pub(super) enum HashFault {
    Error(&'static str, Option<Value>),
    Wrong(&'static str, Value),
    Arity(Primitive, usize),
    Internal(String),
    /// A polled `equal` walk its quit probe stopped (`Walk::polled`).
    Stopped,
}
type Hashed<T> = std::result::Result<T, HashFault>;

struct Lookup<T> {
    index: usize,
    found: Option<T>,
    hash: u64,
    moving: bool,
}

/// Comparison view of a Lisp object for GNU `internal_equal` and `sxhash`.
enum Shape<'a> {
    Atom,
    Cons,
    Float(u64),
    Bignum(&'a data::Bignum),
    Text { bytes: &'a [u8], chars: usize },
    Vector(&'a [Value]),
    BoolVector(&'a data::BoolVector),
    Record(&'a [Value]),
    /// Its function, captures, docstring (its own slot, as GNU's) and the
    /// slots it keeps (`make-interpreted-closure`'s), empty for an ordinary
    /// compiled closure.
    Closure(usize, &'a [Value], Value, &'a [Value]),
    Marker(Value, Option<u32>),
    Overlay(Value, Option<(u32, u32)>, &'a [(Value, Value)]),
    /// A tree-sitter node: the tree and node `ts_node_eq' compares.
    TreesitNode((usize, usize)),
    CharTable(&'a crate::char_table::CharTable),
    /// A symbol with position: its bare symbol and position.
    Positioned(Value, Value),
    Opaque,
}

pub(super) fn is_hash_primitive(p: Primitive) -> bool {
    (Primitive::MakeHashTable as usize..=Primitive::HashValueAt as usize).contains(&(p as usize))
}

impl Vm {
    fn moving_reference(v: Value) -> bool {
        !Self::image_value(v) && (matches!(v.tag(), 3..=5) || v.tag() == 0 && v != Value::NIL)
    }
    fn anchor_byte(&self, buffer: Value, anchor: romacs_store::AnchorId) -> Option<u32> {
        u32::try_from(self.marker_anchors(buffer).ok()?.resolve(anchor)?).ok()
    }
    /// Whether closures of functions F and G are of one lambda for `equal`:
    /// the same compiled function, or two whose source keys agree
    /// (`closure_key`), as GNU's `equal` compares closures slot by slot.
    fn same_lambda(&self, f: usize, g: usize) -> bool {
        f == g || matches!((self.functions.get(f).and_then(|f| f.key), self.functions.get(g).and_then(|g| g.key)), (Some(a), Some(b)) if a == b)
    }
    /// A closure's capture as `equal` reads it: the value a cell holds.
    fn captured(&self, capture: Value) -> Value {
        capture.index_if(5).map_or(capture, |cell| self.read_capture_cell(cell))
    }
    /// Whether two closure environments (GNU's alist of `(NAME . VALUE)`
    /// bindings, bare special declarations and `t`) have the same entries in
    /// order, a binding by its name alone.
    fn same_environment_shape(&self, mut a: Value, mut b: Value) -> bool {
        loop {
            match (self.cons_pair(a), self.cons_pair(b)) {
                (Ok((x, rest_a)), Ok((y, rest_b))) => {
                    let name = |v: Value| self.cons_pair(v).map_or(v, |(name, _)| name);
                    if self.cons_pair(x).is_ok() != self.cons_pair(y).is_ok() || name(x) != name(y) { return false; }
                    (a, b) = (rest_a, rest_b);
                }
                (Err(_), Err(_)) => return a == b,
                _ => return false,
            }
        }
    }

    fn shape(&self, v: Value) -> Shape<'_> {
        match v.tag() {
            3 => Shape::Cons,
            4 => match self.closures.get(v.payload() as usize) {
                Some(c) => Shape::Closure(c.function, &c.captures, c.metadata.get(4).copied().unwrap_or(c.document), &c.metadata),
                None => Shape::Opaque,
            },
            0 if v == Value::NIL => Shape::Atom,
            0 => match self.object_if(v) {
                Some(data::Object::Float(f)) => Shape::Float(f.to_bits()),
                Some(data::Object::Bignum(n)) => Shape::Bignum(n),
                Some(data::Object::String(s) | data::Object::RawString(s)) => Shape::Text {
                    bytes: s.bytes(),
                    chars: s.len(),
                },
                Some(data::Object::Bytes(b)) => Shape::Text {
                    bytes: b,
                    chars: b.len(),
                },
                Some(data::Object::Vector(a)) => Shape::Vector(a),
                Some(data::Object::BoolVector(a)) => Shape::BoolVector(a),
                Some(data::Object::Record(a)) => Shape::Record(a),
                Some(data::Object::CharTable(t)) => Shape::CharTable(t),
                Some(data::Object::SymbolWithPos(symbol, pos)) => Shape::Positioned(*symbol, *pos),
                Some(data::Object::Marker(m)) => Shape::Marker(
                    m.buffer,
                    m.anchor.and_then(|a| self.anchor_byte(m.buffer, a)),
                ),
                Some(data::Object::Overlay(o)) => Shape::Overlay(
                    o.buffer,
                    o.id.and_then(|id| {
                        let r = self.overlay_store(o.buffer)?.store().overlays().range(id)?;
                        Some((r.start as u32, r.end as u32))
                    }),
                    &o.properties,
                ),
                Some(data::Object::Treesit(t)) => match &**t {
                    crate::treesit::Object::Node(n) => Shape::TreesitNode(n.node.identity()),
                    _ => Shape::Opaque,
                },
                _ => Shape::Opaque,
            },
            _ => Shape::Atom,
        }
    }
    /// Public hashes cannot expose the arena indices repaired by table rehashing.
    pub(super) fn public_sxhash<const POLL: bool>(&self, v: Value) -> Option<u64> {
        self.sxhash_mode::<POLL>(v, 0, &mut false, true)
    }

    fn sxhash_mode<const POLL: bool>(&self, v: Value, depth: usize, moving: &mut bool, public: bool) -> Option<u64> {
        if depth > SXHASH_MAX_DEPTH { return Some(0); }
        Some(match self.shape(v) {
            Shape::Atom if public && Self::moving_reference(v) => v.tag() as u64,
            Shape::Atom => v.0,
            Shape::Float(bits) => bits,
            Shape::Bignum(n) => hash_bytes::<POLL>(&n.to_signed_bytes_le(), self)?,
            Shape::Text { bytes, .. } => hash_bytes::<POLL>(bytes, self)?,
            Shape::BoolVector(bits) => combine(bits.len as u64, hash_bytes::<POLL>(&bits.bytes, self)?),
            Shape::Cons => self.sxhash_cons::<POLL>(v, depth, moving, public)?,
            Shape::Vector(items) | Shape::Record(items) => items.iter().take(SXHASH_MAX_LEN)
                .try_fold(items.len() as u64, |h, &x| {
                    Some(combine(h, self.sxhash_mode::<POLL>(x, depth + 1, moving, public)?))
                })?,
            // What every two `equal' closures share: the number of bindings
            // in a kept environment, or the number of captures.
            Shape::Closure(_, captures, _, slots) => match slots.get(2) {
                Some(&env) => crate::closure_key::environment_values(self, env).map_or(0, |values| values.len()) as u64,
                None => captures.len() as u64,
            },
            Shape::Marker(buffer, at) => {
                *moving |= Self::moving_reference(buffer);
                combine(if public { 0 } else { buffer.0 }, at.map_or(0, u64::from))
            }
            Shape::Overlay(_, range, _) => {
                let (a, b) = range.unwrap_or((0, 0));
                combine(a as u64, b as u64)
            }
            // Coherent with `equal' (VM2-TREESIT-HASH): GNU hashes the
            // node object's address, so `equal' nodes differ there.
            Shape::TreesitNode((tree, id)) => combine(tree as u64, id as u64),
            // What every two `equal' tables share without a walk of their
            // characters: purpose, default and how many extra slots.
            Shape::CharTable(t) => combine(
                combine(self.sxhash_mode::<POLL>(t.purpose(), depth + 1, moving, public)?,
                        self.sxhash_mode::<POLL>(t.default(), depth + 1, moving, public)?),
                t.extras().len() as u64),
            // Its symbol's, coherent with `equal' with the flag on or off.
            Shape::Positioned(symbol, _) => self.sxhash_mode::<POLL>(symbol, depth, moving, public)?,
            Shape::Opaque => {
                *moving |= Self::moving_reference(v);
                if public { 0 } else { v.0 }
            }
        })
    }

    fn sxhash_cons<const POLL: bool>(&self, mut tail: Value, depth: usize, moving: &mut bool, public: bool) -> Option<u64> {
        let mut hash = 0;
        if depth < SXHASH_MAX_DEPTH {
            for _ in 0..SXHASH_MAX_LEN {
                let Ok((car, cdr)) = self.cons_pair(tail) else { break };
                hash = combine(hash, self.sxhash_mode::<POLL>(car, depth + 1, moving, public)?);
                tail = cdr;
            }
        }
        if tail != Value::NIL {
            hash = combine(hash, self.sxhash_mode::<POLL>(tail, depth + 1, moving, public)?);
        }
        Some(hash)
    }

    /// The table's hash function: (hash, depends on a moving heap index).
    fn hash_key(&self, test: Test, key: Value) -> (u64, bool) {
        let identity = || Self::identity_hash(self.sympos_bare(key));
        match test {
            Test::Eq => identity(),
            Test::Eql => match self.object_if(key) {
                Some(data::Object::Float(f)) => (f.to_bits(), false),
                Some(data::Object::Bignum(n)) => (fold_hash_bytes(&n.to_signed_bytes_le(), HASH_OFFSET), false),
                _ => identity(),
            },
            Test::Equal | Test::User(_, Native::EqualIncludingProperties) => {
                let mut moving = false;
                let hash = self.sxhash_mode::<false>(key, 0, &mut moving, false).unwrap_or_else(|| unreachable!());
                (hash, moving)
            }
            Test::User(_, Native::FunctionEqual) => match crate::profiler::code_identity(&self.closures, key) {
                // A closure's compiled function is a stable index.
                Some(crate::profiler::Identity::Code(function)) => (combine(function as u64, 4), false),
                // An explicit closure's body can move while the closure
                // does not, which `forward' would not notice: one bucket.
                Some(crate::profiler::Identity::Body(_)) => (combine(0, 5), false),
                _ => identity(),
            },
        }
    }
    /// An `eq` hash: KEY's own bits, and whether a compaction can move it.
    fn identity_hash(key: Value) -> (u64, bool) {
        (key.0, Self::moving_reference(key))
    }
    /// GNU `Feql`: floats by bit pattern, so 0.0 and -0.0 differ and NaNs
    /// with identical bits match.
    pub(super) fn eql(&self, a: Value, b: Value) -> bool {
        self.lisp_eq(a, b)
            || matches!((self.shape(a), self.shape(b)),
                        (Shape::Float(x), Shape::Float(y)) if x == y)
            || matches!((self.shape(a), self.shape(b)),
                        (Shape::Bignum(x), Shape::Bignum(y)) if x == y)
    }
    fn keys_match(&self, test: Test, a: Value, b: Value) -> Hashed<bool> {
        Ok(match test {
            Test::Eq => self.lisp_eq(a, b),
            Test::Eql => self.eql(a, b),
            Test::Equal => self.equal(a, b)?,
            Test::User(_, Native::FunctionEqual) => self.function_equal(a, b),
            Test::User(_, Native::EqualIncludingProperties) => self.equal_including_properties(a, b)?,
        })
    }
    /// GNU `internal_equal` (plain `equal`): cycle-aware and depth-limited.
    pub(super) fn equal(&self, a: Value, b: Value) -> Hashed<bool> {
        self.equal_at(a, b, 0, &mut Walk::default(), false)
    }
    /// `equal' for a primitive whose faults travel as text
    /// (`primitive_condition').
    pub(super) fn equal_text(&self, a: Value, b: Value) -> Result<bool> {
        self.equal(a, b).map_err(|fault| match fault {
            HashFault::Error(message, _) => message.to_owned(),
            HashFault::Internal(text) => text,
            _ => "equal failed".to_owned(),
        })
    }
    /// `equal` called as itself, at its engine site: the walk polled
    /// (`Walk::polled`), UNBOUND on a fault or a stop, which the primitive's
    /// full call raises or polls (`equal_primitive`).
    #[inline(never)]
    pub(super) fn equal_site_kernel(&self, a: Value, b: Value) -> Value {
        match self.equal_at(a, b, 0, &mut Walk::polled(), false) {
            Ok(true) => Value::TRUE,
            Ok(false) => Value::NIL,
            Err(_) => Value::UNBOUND,
        }
    }
    /// `equal` called as itself, inside the scope its call target grants:
    /// the walk polled; stopped, the poll quits (`native_poll_text`), or,
    /// with nothing to quit for after all, the walk runs again unpolled.
    /// Nothing is made, so a stop anywhere is consistent.
    pub(super) fn equal_primitive(&mut self, a: Value, b: Value) -> Result<bool> {
        match self.equal_at(a, b, 0, &mut Walk::polled(), false) {
            Err(HashFault::Stopped) => {
                self.native_poll_text()?;
                self.equal_text(a, b)
            }
            Ok(equal) => Ok(equal),
            Err(_) => self.equal_text(a, b),
        }
    }
    /// `equal' for a kernel: UNBOUND on a fault, which the primitive raises.
    #[inline(never)]
    pub(super) fn equal_kernel(&self, a: Value, b: Value) -> Value {
        match self.equal(a, b) {
            Ok(true) => Value::TRUE,
            Ok(false) => Value::NIL,
            Err(_) => Value::UNBOUND,
        }
    }
    /// internal_equal with EQUAL_INCLUDING_PROPERTIES: strings must also
    /// carry equal text properties at every position.
    pub(crate) fn equal_including_properties(&self, a: Value, b: Value) -> Hashed<bool> {
        self.equal_at(a, b, 0, &mut Walk::default(), true)
    }
    /// fns.c `internal_equal`'s guard past depth 10: whether A and B, a
    /// container pair, are already being compared, which makes them equal
    /// so far; recorded if not. Past depth 200, an error.
    fn equal_pair_seen(&self, a: Value, b: Value, depth: usize, walk: &mut Walk) -> Hashed<bool> {
        if depth > 200 {
            return Err(HashFault::Error("Stack overflow in equal", None));
        }
        let container = matches!(self.shape(a), Shape::Cons | Shape::Vector(_) | Shape::Record(_) | Shape::Closure(..)
            | Shape::Marker(..) | Shape::Overlay(..) | Shape::Opaque);
        if !container {
            return Ok(false);
        }
        let pairs = walk.seen.get_or_insert_default().entry(a.0).or_default();
        if pairs.contains(&b.0) {
            return Ok(true);
        }
        pairs.push(b.0);
        Ok(false)
    }
    fn equal_at(
        &self,
        mut a: Value,
        mut b: Value,
        mut depth: usize,
        walk: &mut Walk,
        props: bool,
    ) -> Hashed<bool> {
        loop {
            if depth > 10 && self.equal_pair_seen(a, b, depth, walk)? {
                return Ok(true);
            }
            if a == b {
                return Ok(true);
            }
            // Only conses, closures and heap objects compare by content, and
            // the tag says so without classifying either operand.
            match (a.tag(), b.tag()) {
                (3, 3) => {
                    let (tail, other, verdict) = self.equal_spine(a, b, depth, walk, false, props)?;
                    if let Some(verdict) = verdict {
                        return Ok(verdict);
                    }
                    a = tail;
                    b = other;
                    depth += 1;
                    continue;
                }
                (0, 0) if a != Value::NIL && b != Value::NIL => {}
                (4, 4) => {}
                _ => return Ok(self.lisp_eq(a, b)),
            }
            if let (Some(data::Object::String(x) | data::Object::RawString(x)), Some(data::Object::String(y) | data::Object::RawString(y)))
                = (self.object_if(a), self.object_if(b))
            {
                return Ok(x.len() == y.len() && x.bytes() == y.bytes() && (!props || self.string_intervals_equal(a, b)?));
            }
            match (self.shape(a), self.shape(b)) {
                (Shape::Float(x), Shape::Float(y)) => return Ok(x == y),
                (Shape::Bignum(x), Shape::Bignum(y)) => return Ok(x == y),
                (Shape::BoolVector(x), Shape::BoolVector(y)) => return Ok(x == y),
                // fns.c: symbol and position with the flag off, the symbol alone with it on.
                (Shape::Positioned(sym, at), Shape::Positioned(other, there)) => return Ok(sym == other && (at == there || self.symbols_with_pos_enabled())),
                (Shape::Text { bytes: x, chars: m }, Shape::Text { bytes: y, chars: n }) => {
                    return Ok(m == n && x == y && (!props || self.string_intervals_equal(a, b)?));
                }
                (Shape::Vector(x), Shape::Vector(y))
                | (Shape::Record(x), Shape::Record(y)) => return self.equal_items(x, y, depth, walk, props),
                (Shape::Closure(f, x, doc_x, slots_x), Shape::Closure(g, y, doc_y, slots_y)) => {
                    // Closures that keep their slots (make-interpreted-closure)
                    // are compared by what those slots hold now, as GNU's
                    // `equal' compares the slot vector: a caller may have
                    // changed the body or the interactive modes since. The
                    // environment slot (2) is compared by its shape (special
                    // declarations, bound names), its values as the captures,
                    // which hold them current. Other closures, which expose
                    // no body, compare by their source key.
                    if !slots_x.is_empty() && !slots_y.is_empty() {
                        if slots_x.len() != slots_y.len() { return Ok(false); }
                        for (i, (&a, &b)) in slots_x.iter().zip(slots_y).enumerate() {
                            let same = if i == 2 { self.same_environment_shape(a, b) } else { self.equal_at(a, b, depth + 1, walk, props)? };
                            if !same { return Ok(false); }
                        }
                    } else if slots_x.is_empty() && slots_y.is_empty() {
                        if !self.same_lambda(f, g) { return Ok(false); }
                    } else {
                        // One keeps its slots: its key as they stand now. GNU
                        // gives an ordinary lexical closure the environment
                        // of its captured bindings alone, or `(t)` when it
                        // captures nothing, so a kept environment matches it
                        // only when it ends in `t` exactly then.
                        let current = |slots: &[Value], f: usize| if slots.is_empty() { self.functions.get(f).and_then(|f| f.key) } else { crate::closure_key::of_slots(self, slots) };
                        if !matches!((current(slots_x, f), current(slots_y, g)), (Some(a), Some(b)) if a == b) { return Ok(false); }
                        let (kept, captures) = if slots_x.is_empty() { (slots_y, x) } else { (slots_x, y) };
                        let marked = self.list_values(kept[2]).is_ok_and(|env| env.contains(&Value::TRUE));
                        if kept[2] != Value::NIL && marked != captures.is_empty() { return Ok(false); }
                    }
                    // GNU compares the environment's values: those its slot
                    // holds now for a closure that keeps its slots (a caller
                    // may have replaced a binding), else what the captures'
                    // cells hold.
                    if !self.equal_at(doc_x, doc_y, depth + 1, walk, props)? { return Ok(false); }
                    let values = |slots: &[Value], captures: &[Value]| match slots.get(2) {
                        Some(&env) => crate::closure_key::environment_values(self, env),
                        None => Some(captures.iter().map(|&c| self.captured(c)).collect()),
                    };
                    let (Some(x), Some(y)) = (values(slots_x, x), values(slots_y, y)) else { return Ok(false) };
                    if x.len() != y.len() { return Ok(false); }
                    for (&x, &y) in x.iter().zip(&y) {
                        if !self.equal_at(x, y, depth + 1, walk, props)? { return Ok(false); }
                    }
                    return Ok(true);
                }
                (Shape::Marker(x, p), Shape::Marker(y, q)) => {
                    return Ok(x == y && (x == Value::NIL || p == q));
                }
                // fns.c internal_equal: treesit_node_eq.
                (Shape::TreesitNode(x), Shape::TreesitNode(y)) => return Ok(x == y),
                (Shape::CharTable(x), Shape::CharTable(y)) => return self.char_tables_equal((a, x), (b, y), depth, walk, props),
                (Shape::Overlay(x, r, p), Shape::Overlay(y, s, q)) => {
                    if x != y || r != s || p.len() != q.len() {
                        return Ok(false);
                    }
                    for (&(k, v), &(l, w)) in p.iter().zip(q) {
                        if !self.equal_at(k, l, depth + 1, walk, props)?
                            || !self.equal_at(v, w, depth + 1, walk, props)?
                        {
                            return Ok(false);
                        }
                    }
                    return Ok(true);
                }
                _ => return Ok(false),
            }
        }
    }
    /// fns.c internal_equal over two char-tables, by what they hold: the
    /// same purpose, default, parent and extra slots, and `equal' values
    /// for every character, read a run of equal slots at a time, a
    /// compressed Unicode property block decoded. GNU compares their
    /// sub-char-table layout too (VM2-CHAR-TABLE-EQUAL). A pair met again
    /// inside itself is taken as equal from the first, as GNU takes every
    /// pair past its depth limit, so a table that holds itself is no
    /// exponential walk.
    fn char_tables_equal(&self, (a, x): (Value, &crate::char_table::CharTable), (b, y): (Value, &crate::char_table::CharTable),
                         depth: usize, walk: &mut Walk, props: bool) -> Hashed<bool> {
        let pairs = walk.seen.get_or_insert_default().entry(a.0).or_default();
        if pairs.contains(&b.0) { return Ok(true); }
        pairs.push(b.0);
        let same = |a: Value, b: Value, walk: &mut Walk| self.equal_at(a, b, depth + 1, walk, props);
        if !same(x.purpose(), y.purpose(), walk)? || !same(x.default(), y.default(), walk)?
            || !same(x.parent(), y.parent(), walk)? || x.extras().len() != y.extras().len() {
            return Ok(false);
        }
        for (&a, &b) in x.extras().iter().zip(y.extras()) {
            if !same(a, b, walk)? { return Ok(false); }
        }
        let internal = |e: String| HashFault::Internal(e);
        // A compressed block's 128 values, its nil ones the default
        // (char_table_own's decoding), or None for a plain value.
        let block = |t: &crate::char_table::CharTable, value: Value| -> Hashed<Option<Vec<Value>>> {
            if !self.is_uniprop_table(t) { return Ok(None); }
            let Some(codes) = self.uniprop_compressed(value) else { return Ok(None) };
            Ok(Some(crate::char_table::uniprop_block(&codes).map_err(internal)?.into_iter()
                .map(|v| if v == Value::NIL { t.default() } else { v }).collect()))
        };
        let mut at = 0usize;
        while at <= crate::lstring::MAX_CHAR as usize {
            let ((u, _, to_a), (v, _, to_b)) = (x.span(at).map_err(internal)?, y.span(at).map_err(internal)?);
            let to = to_a.min(to_b);
            match (block(x, u)?, block(y, v)?) {
                (None, None) => if !same(u, v, walk)? { return Ok(false); },
                (p, q) => for c in at..=to {
                    let one = |values: &Option<Vec<Value>>, plain: Value| values.as_ref().map_or(plain, |values| values[c % 128]);
                    if !same(one(&p, u), one(&q, v), walk)? { return Ok(false); }
                },
            }
            at = to + 1;
        }
        Ok(true)
    }
    /// compare_string_intervals: the same properties, with `equal' values,
    /// over every run of either string (the texts are already equal).
    fn string_intervals_equal(&self, a: Value, b: Value) -> Hashed<bool> {
        let internal = |_: crate::prim::Fault| HashFault::Internal("text property runs".into());
        let mut starts = self.property_run_starts(a).map_err(internal)?;
        starts.extend(self.property_run_starts(b).map_err(internal)?);
        starts.sort_unstable();
        starts.dedup();
        let len = self.str_view(a).map_or(0, |v| v.chars as i64);
        for at in starts.into_iter().filter(|&at| at < len) {
            let x = self.annotation_raw(a, at as usize).map_err(HashFault::Internal)?;
            let y = self.annotation_raw(b, at as usize).map_err(HashFault::Internal)?;
            if x.len() != y.len() { return Ok(false); }
            for (key, value) in &x {
                let Some((_, other)) = y.iter().find(|(k, _)| k == key) else { return Ok(false) };
                if !self.equal(*value, *other)? { return Ok(false); }
            }
        }
        Ok(true)
    }
    fn equal_items(
        &self,
        x: &[Value],
        y: &[Value],
        depth: usize,
        walk: &mut Walk,
        props: bool,
    ) -> Hashed<bool> {
        if x.len() != y.len() {
            return Ok(false);
        }
        // A chunk at a time, a polled walk asked between.
        for (x, y) in x.chunks(WALK_CHUNK).zip(y.chunks(WALK_CHUNK)) {
            for (&x, &y) in x.iter().zip(y) {
                if !self.equal_at(x, y, depth + 1, walk, props)? {
                    return Ok(false);
                }
            }
            if walk.stopped(x.len(), self) { return Err(HashFault::Stopped); }
        }
        Ok(true)
    }
    /// GNU's `FOR_EACH_TAIL` walk of two lists. Returns the final non-cons
    /// tails to compare, or a verdict. `b_circular` is the
    /// `internal_equal_cycle` mode: a cycle in `a` then proves equality.
    fn equal_spine(
        &self,
        mut a: Value,
        mut b: Value,
        depth: usize,
        walk: &mut Walk,
        b_circular: bool,
        props: bool,
    ) -> Hashed<(Value, Value, Option<bool>)> {
        // GNU `FOR_EACH_TAIL_STEP_CYCLEP`: the tortoise starts at the head and
        // only advances at power-of-two steps that are multiples of 4096.
        let mut tortoise = a;
        let mut steps = 0usize;
        while a.tag() == 3 {
            if b.tag() != 3 {
                return Ok((a, b, Some(false)));
            }
            let (x, a_next) = self.cons_pair(a).map_err(HashFault::Internal)?;
            let (y, b_next) = self.cons_pair(b).map_err(HashFault::Internal)?;
            if !self.equal_at(x, y, depth + 1, walk, props)? {
                return Ok((a, b, Some(false)));
            }
            b = b_next;
            if a_next == b {
                return Ok((a, b, Some(true)));
            }
            a = a_next;
            if a == tortoise {
                // Cycle in `a`: GNU `internal_equal_cycle` walks `b` instead.
                let verdict = if b_circular {
                    true
                } else {
                    b.tag() == 3 && self.equal_spine(b, a, depth, walk, true, props)?.2 == Some(true)
                };
                return Ok((a, b, Some(verdict)));
            }
            steps += 1;
            // The tortoise's own count paces a polled walk's asks.
            if steps.is_multiple_of(WALK_CHUNK) {
                if steps.is_power_of_two() { tortoise = a; }
                if walk.stopped(WALK_CHUNK, self) { return Err(HashFault::Stopped); }
            }
        }
        if walk.spine_ended(steps, self) { return Err(HashFault::Stopped); }
        if b_circular {
            return Ok((a, b, Some(false)));
        }
        Ok((a, b, None))
    }

    /// GNU's read-only error for an already checked frozen table.
    fn check_table_writable(v: Value) -> Hashed<()> {
        if Self::image_value(v) {
            return Err(HashFault::Error(crate::frozen::READ_ONLY, Some(v)));
        }
        Ok(())
    }
    /// The table V, private or frozen, for reading.
    fn table(&self, v: Value) -> Hashed<&HashTable> {
        match self.object_if(v) {
            Some(data::Object::HashTable(t)) => Ok(t),
            _ => Err(HashFault::Wrong("hash-table-p", v)),
        }
    }
    /// A table of TEST over ENTRIES, hashed by this VM: how a frozen table
    /// is built at attachment and a thawed one on its copy (`frozen.rs`).
    pub(crate) fn table_from_entries(&self, test: Test, entries: &[(Value, Value)]) -> HashTable {
        let mut table = HashTable::new(test, Weakness::None, entries.len().max(1));
        for &(key, value) in entries {
            let (hash, moving) = self.hash_key(test, key);
            table.insert(key, value, hash, moving);
        }
        table
    }
    /// Build an ordinary JSON hash table before publishing it. Its values
    /// have no older owner, so insertion into these local vectors cannot
    /// need a write barrier. An equal key keeps its slot and spelling.
    pub(super) fn table_from_json(&self, entries: &[[Value; 2]]) -> Hashed<HashTable> {
        let mut table = HashTable::new(Test::Equal, Weakness::None, entries.len());
        // Small objects fit without growing. Cap the reservation because a
        // document can mention the same key any number of times.
        let capacity = entries.len().min(8);
        table.keys.reserve_exact(capacity);
        table.values.reserve_exact(capacity);
        table.hashes.reserve_exact(capacity);
        table.moving.reserve_exact(capacity);
        table.next.reserve_exact(capacity);
        if capacity > 4 {
            table.buckets.resize(16, END);
        }
        for &[key, value] in entries {
            let (hash, moving) = self.hash_key(Test::Equal, key);
            if let Some(slot) = self.table_key_slot(&table, key, hash)? {
                table.values[slot] = value;
            } else {
                table.insert(key, value, hash, moving);
            }
        }
        Ok(table)
    }

    fn table_mut(&mut self, i: usize) -> (&mut HashTable, Stores<'_>) {
        self.objects.hash_mut(i).expect("checked hash table")
    }
    /// Compute replacement hashes while the old table is still borrowed.
    #[cold]
    fn moving_hashes(&self, t: &HashTable) -> Vec<(usize, (u64, bool))> {
        t.entries()
            .filter(|(slot, _, _)| t.moving[*slot])
            .map(|(slot, key, _)| (slot, self.hash_key(t.test, key)))
            .collect()
    }
    /// The same keys and values, in new chains: nothing is stored.
    #[cold]
    fn fresh_table(&mut self, i: usize, hashes: Vec<(usize, (u64, bool))>) {
        let (table, _) = self.table_mut(i);
        for (slot, (hash, moving)) in hashes {
            table.hashes[slot] = hash;
            table.moving[slot] = moving;
        }
        table.rebuild();
        table.stale = false;
    }
    /// Rehash TABLE if a collection left it stale, so that lookups in it
    /// are indexed again. Frozen tables never become stale.
    pub(super) fn freshen_table(&mut self, table: Value) {
        let Ok(t) = self.table(table) else { return };
        if !t.stale { return; }
        let Some(index) = table.index_if(0).and_then(|i| i.checked_sub(1)) else { return };
        if t.test == Test::Eq {
            // An `eq` hash is its key's own: rehashed in place, nothing copied.
            let (t, _) = self.table_mut(index);
            for slot in 0..t.keys.len() {
                if t.keys[slot] != UNUSED && t.moving[slot] {
                    (t.hashes[slot], t.moving[slot]) = Self::identity_hash(t.keys[slot]);
                }
            }
            t.rebuild();
            t.stale = false;
        } else {
            let hashes = self.moving_hashes(t);
            self.fresh_table(index, hashes);
        }
    }
    /// GNU `hash_find`: `eq` first, then the stored hash and the test.
    fn table_lookup<T>(
        &mut self,
        table: Value,
        key: Value,
        hit: impl FnOnce(&HashTable, usize) -> T,
    ) -> Hashed<Lookup<T>> {
        let t = self.table(table)?;
        let index = table.payload() as usize - 1;
        let t = if t.stale {
            self.freshen_table(table);
            self.table(table)?
        } else {
            t
        };
        let (hash, moving, slot) = if matches!(t.test, Test::Eq | Test::Eql) && immediate_identity_key(key) {
            (key.0, false, t.identity_slot(key, key.0))
        } else {
            let (hash, moving) = self.hash_key(t.test, key);
            (hash, moving, self.table_key_slot(t, key, hash)?)
        };
        let found = slot.map(|slot| hit(t, slot));
        Ok(Lookup { index, found, hash, moving })
    }
    #[inline]
    fn table_key_slot(&self, table: &HashTable, key: Value, hash: u64) -> Hashed<Option<usize>> {
        let mut at = table.chain(hash);
        while at != END {
            let slot = at as usize;
            let stored = table.keys[slot];
            if key == stored || table.hashes[slot] == hash && self.keys_match(table.test, key, stored)? {
                return Ok(Some(slot));
            }
            at = table.next[slot];
        }
        Ok(None)
    }
    #[inline]
    fn hash_put(&mut self, table: Value, key: Value, value: Value) -> Hashed<Value> {
        if key.0 & 3 == 1
            && let Some(index) = table.index_if(0)
            && self.objects.put_hash_immediate_key::<true>(index.wrapping_sub(1), key, value)
        {
            return Ok(value);
        }
        self.hash_put_general(table, key, value)
    }
    #[inline(never)]
    fn hash_put_general(&mut self, table: Value, key: Value, value: Value) -> Hashed<Value> {
        // Bare in `eq` and `eql` tables while the flag is set, found by its symbol; an `equal` table keeps it, weak keys stay collectable.
        let key = if matches!(self.table(table)?.test, Test::Eq | Test::Eql) { self.sympos_bare(key) } else { key };
        if symbol_identity_key(key)
            && let Some(index) = table.index_if(0)
            && self.objects.put_hash_immediate_key::<false>(index.wrapping_sub(1), key, value)
        {
            return Ok(value);
        }
        let Lookup { index, found, hash, moving } = self.table_lookup(table, key, |_, slot| slot)?;
        Self::check_table_writable(table)?;
        let (table, stores) = self.table_mut(index);
        table.put(stores, found, key, value, hash, moving);
        Ok(value)
    }
    fn hash_remove(&mut self, table: Value, key: Value) -> Hashed<Value> {
        let Lookup { index, found, .. } = self.table_lookup(table, key, |_, slot| slot)?;
        Self::check_table_writable(table)?;
        if let Some(slot) = found {
            self.table_mut(index).0.remove(slot);
        }
        Ok(Value::NIL)
    }
    pub(super) fn hash_call(
        &mut self,
        p: Primitive,
        start: usize,
        n: usize,
        error: &mut Option<String>,
        signal: &mut Option<(Value, Value)>,
    ) -> Option<Value> {
        let fault = match self.hash_primitive(p, start, n) {
            Ok(v) => return Some(v),
            Err(fault) => fault,
        };
        match self.hash_fault_signal(fault) {
            Ok((name, condition, data)) => {
                *error = Some(name.into());
                *signal = Some((condition, data));
            }
            Err(message) => *error = Some(message),
        }
        None
    }
    /// Ordinary `Result` adapter for callers without a signal channel.
    pub(super) fn hash_primitive_result(
        &mut self,
        p: Primitive,
        start: usize,
        n: usize,
    ) -> Result<Value> {
        let (mut error, mut signal) = (None, None);
        self.hash_call(p, start, n, &mut error, &mut signal)
            .ok_or_else(|| error.unwrap_or_else(|| "hash table error".into()))
    }
    /// The `eq' table TABLE's value for KEY, read without rehashing: a
    /// table a moving collection left stale is scanned instead.
    pub(super) fn eq_hash_get(&self, table: Value, key: Value) -> Option<Value> {
        let t = self.table(table).ok()?;
        if t.stale || t.test != Test::Eq {
            return t.entries().find(|(_, k, _)| *k == key).map(|(_, _, v)| v);
        }
        t.identity_slot(key, key.0).map(|slot| t.values[slot])
    }
    pub(super) fn declaration_hash_get(
        &mut self,
        table: Value,
        key: Value,
    ) -> Result<Option<Value>> {
        self.table_lookup(table, key, |t, slot| t.values[slot])
            .map(|found| found.found)
            .map_err(|_| "hash table required".into())
    }

    pub(crate) fn completion_hash_find(&mut self, table: Value, key: Value) -> std::result::Result<Option<(Value, Value)>, prim::Fault> {
        let found = self.table_lookup(table, key, |t, slot| (t.keys[slot], t.values[slot])).map_err(|fault| match fault {
            HashFault::Wrong(predicate, value) => prim::Fault::Wrong(predicate, value),
            HashFault::Error(message, value) => match value {
                Some(value) if message == "circular-list" => prim::Fault::Circular(value),
                _ => prim::Fault::Error(message.into()),
            },
            HashFault::Internal(message) => prim::Fault::Error(message),
            HashFault::Arity(_, _) | HashFault::Stopped => unreachable!(),
        })?;
        Ok(found.found)
    }
    pub(super) fn declaration_hash_entries(&self, table: Value) -> Result<Vec<(Value, Value)>> {
        let table = self.table(table).map_err(|_| "hash table required")?;
        Ok(table.entries().map(|(_, key, value)| (key, value)).collect())
    }
    pub(super) fn declaration_hash_remove(&mut self, table: Value, key: Value) -> Result<()> {
        count_declaration_store();
        self.hash_remove(table, key).map(|_| ()).map_err(|_| "hash table required".into())
    }
    pub(super) fn declaration_hash_put(
        &mut self,
        table: Value,
        key: Value,
        value: Value,
    ) -> Result<()> {
        count_declaration_store();
        self.hash_put(table, key, value).map(|_| ()).map_err(|_| "hash table required".into())
    }
    #[inline]
    fn hash_primitive(&mut self, p: Primitive, start: usize, n: usize) -> Hashed<Value> {
        use Primitive::*;
        let stack = &self.mutator.stack;
        match p {
            Gethash if n == 2 => self.hash_get(stack[start + 1], stack[start], Value::NIL),
            Gethash if n == 3 => self.hash_get(stack[start + 1], stack[start], stack[start + 2]),
            Puthash if n == 3 => self.hash_put(stack[start + 2], stack[start], stack[start + 1]),
            Remhash if n == 2 => self.hash_remove(stack[start + 1], stack[start]),
            HashTableCount if n == 1 => {
                let count = self.table(stack[start])?.count() as i64;
                Ok(Value::fixnum(count).expect("a table's count fits a fixnum"))
            }
            Gethash | Puthash | Remhash | HashTableCount => Err(HashFault::Arity(p, n)),
            _ => self.hash_other_primitive(p, start, n),
        }
    }
    #[inline]
    pub(crate) fn hash_get(&mut self, table: Value, key: Value, default: Value) -> Hashed<Value> {
        let found = self.table_lookup(table, key, |t, slot| t.values[slot])?;
        Ok(found.found.unwrap_or(default))
    }
    fn hash_other_primitive(&mut self, p: Primitive, start: usize, n: usize) -> Hashed<Value> {
        use Primitive::*;
        let arity = match p {
            MakeHashTable => true,
            DefineHashTableTest => n == 3,
            HashTableContainsP | HashNext | HashKeyAt | HashValueAt => n == 2,
            _ => n == 1,
        };
        if !arity {
            return Err(HashFault::Arity(p, n));
        }
        let args = &self.mutator.stack[start..start + n];
        let truth = |b: bool| if b { Value::TRUE } else { Value::NIL };
        match p {
            MakeHashTable => {
                let options = self.hash_table_options(args)?;
                self.make_hash_table(options)
            }
            HashTableP => Ok(truth(self.table(args[0]).is_ok())),
            HashTableContainsP => Ok(truth(self.table_lookup(args[1], args[0], |_, _| ())?.found.is_some())),
            Clrhash => {
                let v = args[0];
                self.table(v)?;
                Self::check_table_writable(v)?;
                self.table_mut(v.payload() as usize - 1).0.clear();
                Ok(v)
            }
            DefineHashTableTest => {
                let (name, functions) = (args[0], [args[1], args[2]]);
                let property = self.intern("hash-table-test");
                let value = self.list_value(&functions);
                self.put_symbol_property(name, property, value)
                    .map_err(HashFault::Internal)?;
                Ok(value)
            }
            HashNext | HashKeyAt | HashValueAt => self.hash_iterate(p, args[0], args[1]),
            _ => self.hash_table_property(p, args[0]),
        }
    }
    fn hash_table_property(&mut self, p: Primitive, value: Value) -> Hashed<Value> {
        use Primitive::*;
        let table = self.table(value)?;
        match p {
            HashTableSize => Ok(Value::integer(table.size() as i64).unwrap()),
            HashTableTest => {
                let name = match table.test {
                    Test::Eq => "eq",
                    Test::Eql => "eql",
                    Test::Equal => "equal",
                    Test::User(name, _) => return Ok(name),
                };
                Ok(self.intern(name))
            }
            HashTableWeakness => {
                let name = table.weakness.name();
                Ok(if name == "nil" {
                    Value::NIL
                } else {
                    self.intern(name)
                })
            }
            HashTableRehashSize | HashTableRehashThreshold => {
                let nominal = if p == HashTableRehashSize {
                    1.5
                } else {
                    0.8125
                };
                Ok(self.allocate_object(data::Object::Float(nominal)))
            }
            CopyHashTable => {
                let copy = table.clone();
                Ok(self.allocate_object(data::Object::HashTable(Box::new(copy))))
            }
            HashTableKeys | HashTableValues => {
                // subr-x pushes in maphash order, so the result is reversed.
                let mut items: Vec<_> = table
                    .entries()
                    .map(|(_, k, v)| if p == HashTableKeys { k } else { v })
                    .collect();
                items.reverse();
                Ok(self.list_value(&items))
            }
            _ => unreachable!("hash primitive dispatch"),
        }
    }
    fn hash_iterate(&self, p: Primitive, table: Value, at: Value) -> Hashed<Value> {
        let at = at.as_integer().map_err(|_| HashFault::Wrong("integerp", at))?.max(0) as usize;
        let table = self.table(table)?;
        if p == Primitive::HashNext {
            let next = table.next_used(at);
            return Ok(next.map_or(Value::NIL, |i| Value::integer(i as i64).unwrap()));
        }
        // Primitive calls never collect, so the slot found by HashNext
        // is still the one the lowered loop reads.
        let (key, value) = table.entry(at)
            .ok_or_else(|| HashFault::Internal("maphash slot vanished".into()))?;
        Ok(if p == Primitive::HashKeyAt { key } else { value })
    }
    /// GNU `hash_table_from_plist` (lread.c:3153), for the reader's
    /// `#s(hash-table ...)`. PLIST is everything after `hash-table`. Only
    /// `test`, `weakness`, `purecopy` and `data` are consulted, each by
    /// `plist_get` (first pair wins; a trailing key without a value is
    /// ignored), so older printers' `size`/`rehash-size` are ignored; the
    /// data checks precede `make-hash-table`'s own argument checks.
    pub(super) fn hash_table_from_plist(&mut self, plist: &[Value]) -> Hashed<Value> {
        let get = |name: Value| {
            plist
                .chunks_exact(2)
                .find(|pair| pair[0] == name)
                .map_or(Value::NIL, |pair| pair[1])
        };
        let mut params = vec![];
        for (key, keyword) in [("test", ":test"), ("weakness", ":weakness"), ("purecopy", ":purecopy")] {
            let value = get(self.intern(key));
            if value != Value::NIL {
                params.push(self.intern(keyword));
                params.push(value);
            }
        }
        let data = get(self.intern("data"));
        if data != Value::NIL && data.tag() != 3 {
            return Err(HashFault::Error("Hash table data is not a list", None));
        }
        // list_length: FOR_EACH_TAIL, then CHECK_LIST_END on the final tail.
        // FOR_EACH_TAIL signals a list that reaches itself (circular_list).
        let mut items = vec![];
        let (mut tail, mut slow) = (data, data);
        while tail.tag() == 3 {
            let (car, cdr) = self.cons_pair(tail).map_err(HashFault::Internal)?;
            items.push(car);
            tail = cdr;
            if items.len() % 2 == 0 {
                slow = self.cons_pair(slow).map_err(HashFault::Internal)?.1;
                if slow == tail && tail.tag() == 3 {
                    return Err(HashFault::Error("circular-list", Some(data)));
                }
            }
        }
        if tail != Value::NIL {
            return Err(HashFault::Wrong("listp", tail));
        }
        if items.len() % 2 == 1 {
            return Err(HashFault::Error("Hash table data length is odd", None));
        }
        params.push(self.intern(":size"));
        params.push(Value::integer(items.len() as i64 / 2).map_err(HashFault::Internal)?);
        let options = self.hash_table_options(&params)?;
        let table = self.make_hash_table(options)?;
        for pair in items.chunks_exact(2) {
            self.hash_put(table, pair[0], pair[1])?;
        }
        Ok(table)
    }
    /// The `(CONDITION . DATA)` a hash fault signals; `Err` carries an
    /// internal fault's text, which has no Lisp condition.
    #[cold]
    pub(super) fn hash_fault_signal(
        &mut self,
        fault: HashFault,
    ) -> Result<(&'static str, Value, Value)> {
        let (condition, data) = match fault {
            HashFault::Wrong(predicate, value) => {
                ("wrong-type-argument", vec![self.intern(predicate), value])
            }
            HashFault::Arity(p, n) => (
                "wrong-number-of-arguments",
                vec![
                    Value::reference(p as usize, 6),
                    Value::integer(n as i64).unwrap(),
                ],
            ),
            HashFault::Error("circular-list", Some(list)) => ("circular-list", vec![list]),
            HashFault::Error(message, datum) => {
                let text = self.allocate_object(data::Object::String(Box::new(
                    data::LispString::new(message),
                )));
                let mut values = vec![text];
                values.extend(datum);
                ("error", values)
            }
            HashFault::Internal(message) => return Err(message),
            HashFault::Stopped => unreachable!("only `equal' called as itself polls"),
        };
        let symbol = self.intern(condition);
        let data = self.list_value(&data);
        Ok((condition, symbol, data))
    }
    /// The predicate VM2 has natively that the `define-hash-table-test'
    /// definition USER, the (TEST HASH) of the symbol NAME, names:
    /// `function-equal' with any hash (no hash that agrees with it can be
    /// told from the native one), `equal-including-properties' with
    /// `sxhash-equal-including-properties'.
    fn native_test(&mut self, name: Value, user: Value) -> Option<Native> {
        let (predicate, tail) = self.cons_pair(user).ok()?;
        let hash = self.cons_pair(tail).ok()?.0;
        if name.tag() != 7 {
            return None;
        }
        if predicate == self.intern("function-equal") {
            return Some(Native::FunctionEqual);
        }
        let including = (self.intern("equal-including-properties"), self.intern("sxhash-equal-including-properties"));
        ((predicate, hash) == including).then_some(Native::EqualIncludingProperties)
    }
    /// GNU `Fmake_hash_table`: pairs are consumed from the end, so the first
    /// occurrence of a keyword wins and the last invalid keyword is reported.
    fn hash_table_options(&self, args: &[Value]) -> Hashed<(Value, Value, Value)> {
        if args.len() % 2 == 1 {
            return Err(HashFault::Error("Odd number of arguments", None));
        }
        let (mut test, mut weakness, mut size) = (Value::NIL, Value::NIL, Value::NIL);
        for pair in args.chunks_exact(2).rev() {
            let keyword = if pair[0].tag() == 7 && pair[0] != UNUSED {
                self.symbol_names
                    .get((pair[0].0 >> 3) as usize - 1)
                    .map(String::as_str)
            } else {
                None
            };
            match keyword {
                Some(":test") => test = pair[1],
                Some(":weakness") => weakness = pair[1],
                Some(":size") => size = pair[1],
                Some(":rehash-threshold" | ":rehash-size" | ":purecopy") => {}
                _ => {
                    return Err(HashFault::Error("Invalid keyword argument", Some(pair[0])));
                }
            }
        }
        Ok((test, weakness, size))
    }
    fn resolve_hash_test(&mut self, test: Value) -> Hashed<Test> {
        Ok(if test == Value::NIL || test == self.intern("eql") {
            Test::Eql
        } else if test == self.intern("eq") {
            Test::Eq
        } else if test == self.intern("equal") {
            Test::Equal
        } else {
            let property = self.intern("hash-table-test");
            let user = self.symbol_property(test, property).unwrap_or(Value::NIL);
            let defined = self.cons_pair(user).is_ok_and(|(_, tail)| tail.tag() == 3);
            match self.native_test(test, user) {
                Some(native) => Test::User(test, native),
                None => {
                    return Err(HashFault::Error(
                        if defined {
                            "VM2 does not support user-defined hash table tests"
                        } else {
                            "Invalid hash table test"
                        },
                        Some(test),
                    ));
                }
            }
        })
    }
    fn make_hash_table(&mut self, (test, weakness, size): (Value, Value, Value)) -> Hashed<Value> {
        let test = self.resolve_hash_test(test)?;
        let size = if size == Value::NIL {
            0
        } else {
            match size.integer_value() {
                Some(n) if n >= 0 => n,
                _ => return Err(HashFault::Error("Invalid hash table size", Some(size))),
            }
        };
        let weak = if weakness == Value::NIL {
            Weakness::None
        } else if weakness == self.intern("key") {
            Weakness::Key
        } else if weakness == self.intern("value") {
            Weakness::Value
        } else if weakness == self.intern("key-or-value") {
            Weakness::KeyOrValue
        } else if weakness == Value::TRUE || weakness == self.intern("key-and-value") {
            Weakness::KeyAndValue
        } else {
            return Err(HashFault::Error(
                "Invalid hash table weakness",
                Some(weakness),
            ));
        };
        if size >= MAXIMUM_SIZE {
            return Err(HashFault::Error("Hash table too large", None));
        }
        let table = HashTable::new(test, weak, size as usize);
        Ok(self.allocate_object(data::Object::HashTable(Box::new(table))))
    }
    /// GNU 30+ printed representation: `eql`, nil weakness and size are implicit.
    pub(super) fn display_table(&self, t: &HashTable, depth: usize) -> Result<String> {
        let bytes = self.print_table(t, None, |vm, v| vm.display_depth(v, depth + 1).map(String::into_bytes))?;
        String::from_utf8(bytes).map_err(|e| e.to_string())
    }
    /// GNU `print_object`'s PVEC_HASH_TABLE arm (print.c:2631-2675): the
    /// prefix `#s(hash-table`, ` test NAME` unless `eql`, ` weakness NAME`
    /// unless nil, then ` data (K V ...)` only when the table has entries,
    /// in entry order. ELEMENT prints each key and value with the CALLER's
    /// printer, so `prin1`/`princ` and their escapes apply inside the table
    /// exactly as they do outside it.
    /// `#s(hash-table ...)`, with at most LIMIT entries (print-length) then
    /// "...".
    pub(super) fn print_table(
        &self,
        t: &HashTable,
        limit: Option<usize>,
        mut element: impl FnMut(&Self, Value) -> Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        let mut out = "#s(hash-table".to_owned();
        match t.test {
            Test::Eq => out.push_str(" test eq"),
            Test::Equal => out.push_str(" test equal"),
            Test::User(name, _) => {
                out.push_str(" test ");
                out.push_str(&String::from_utf8_lossy(&element(self, name)?));
            }
            Test::Eql => {}
        }
        if t.weakness != Weakness::None {
            out.push_str(" weakness ");
            out.push_str(t.weakness.name());
        }
        let mut out = out.into_bytes();
        if t.count() > 0 {
            let mut items = vec![];
            let shown = limit.unwrap_or(usize::MAX).min(t.count());
            for (_, k, v) in t.entries().take(shown) {
                items.push(element(self, k)?);
                items.push(element(self, v)?);
            }
            if shown < t.count() { items.push(b"...".to_vec()); }
            out.extend_from_slice(b" data (");
            out.extend(items.join(&b' '));
            out.push(b')');
        }
        out.push(b')');
        Ok(out)
    }
}

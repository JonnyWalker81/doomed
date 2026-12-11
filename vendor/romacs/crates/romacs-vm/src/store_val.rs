//! Counted handles for Lisp values stored inside `romacs-store`.
//!
//! `StoreVal` implements `romacs_store::Value`. Immediates (`nil`, fixnums) and
//! store-synthesized sticky key lists need no pool slot; every other Lisp
//! `Value` is deduplicated by `eq` into a slot of `StorePool`. Reference counts
//! live in an append-only `CountPool` behind an `Arc`, so `Clone` and `Drop`
//! work from any thread without touching the VM heap.
//!
//! Minor GC only traces slots added or revived since the last collection
//! (`added_since_gc`), keeping minor-GC work O(newly added) rather than O(pool
//! size). Dead slots from `added_since_gc` are reclaimed at `settle_minor`; all
//! dead slots are reclaimed at full collections before compaction rewrites live
//! values and rebuilds the `eq` table.

use crate::{HashMap, Value, Vm};
use romacs_store::{Key, PropSet, Runs, Typed};
use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

const CHUNK_SHIFT: u32 = 10;
const CHUNK_LEN: usize = 1 << CHUNK_SHIFT;
const CHUNK_MASK: usize = CHUNK_LEN - 1;
const MAX_CHUNKS: usize = 2048;

/// Append-only backing chunks for `CountPool`; fresh copies start empty so
/// copied handles recount themselves into the snapshot's pool.
#[derive(Debug, romacs_snapshot::Snapshot)]
struct CountChunks {
    // CELL(Plain): atomic refcounts only, holds no Lisp Value.
    chunks: Box<[OnceLock<Box<[AtomicU32; CHUNK_LEN]>>]>,
}

impl Default for CountChunks {
    fn default() -> Self {
        let chunks = (0..MAX_CHUNKS).map(|_| OnceLock::new()).collect::<Vec<_>>().into_boxed_slice();
        Self { chunks }
    }
}

/// Append-only atomic reference counts shared by all `StoreVal::Handle`s of one VM.
#[derive(Debug, Default, romacs_snapshot::Snapshot)]
pub(crate) struct CountPool {
    /// A snapshot starts with zero counts; each copied `Handle` increments its
    /// slot on this shared copy so counts match live snapshot handles even when
    /// background readers hold clones of the source.
    #[snapshot(fresh)]
    inner: CountChunks,
}

impl CountPool {
    fn chunk(&self, idx: u32) -> &[AtomicU32; CHUNK_LEN] {
        let c = (idx as usize) >> CHUNK_SHIFT;
        self.inner.chunks[c].get_or_init(|| Box::new(std::array::from_fn(|_| AtomicU32::new(0))))
    }

    fn inc(&self, idx: u32) -> u32 {
        self.chunk(idx)[(idx as usize) & CHUNK_MASK].fetch_add(1, Ordering::Relaxed)
    }

    fn dec(&self, idx: u32) {
        self.chunk(idx)[(idx as usize) & CHUNK_MASK].fetch_sub(1, Ordering::Release);
    }

    pub(crate) fn load(&self, idx: u32) -> u32 {
        self.inner.chunks[(idx as usize) >> CHUNK_SHIFT]
            .get()
            .map_or(0, |c| c[(idx as usize) & CHUNK_MASK].load(Ordering::Acquire))
    }
}

/// Counted reference to one deduplicated slot of a VM's `StorePool`.
#[derive(Debug, romacs_snapshot::Snapshot)]
#[snapshot(copied = Handle::after_copy)]
pub(crate) struct Handle {
    idx: u32,
    counts: Arc<CountPool>,
}

impl Handle {
    #[inline] pub(crate) fn slot(&self) -> u32 { self.idx }
    fn after_copy(self) -> Self { self.counts.inc(self.idx); self }
}
impl Clone for Handle {
    fn clone(&self) -> Self { self.counts.inc(self.idx); Self { idx: self.idx, counts: Arc::clone(&self.counts) } }
}
impl Drop for Handle {
    fn drop(&mut self) { self.counts.dec(self.idx); }
}
impl PartialEq for Handle {
    fn eq(&self, other: &Self) -> bool { self.idx == other.idx && Arc::ptr_eq(&self.counts, &other.counts) }
}
impl Eq for Handle {}

/// A Lisp value stored in `romacs-store`.
#[derive(Clone, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum StoreVal { Nil, Int(i64), KeyList(Arc<Vec<Key>>), Handle(Handle) }

impl romacs_store::Value for StoreVal {
    fn is_nil(&self) -> bool { matches!(self, Self::Nil) }
    fn key_list(keys: &[Key]) -> Self { if keys.is_empty() { Self::Nil } else { Self::KeyList(Arc::new(keys.to_vec())) } }
    fn fixnum(n: u64) -> Self { Self::Int(n as i64) }
}

/// VM-owned pool deduplicating `eq` Lisp objects stored in `romacs-store`.
#[derive(Debug, Default, romacs_snapshot::Snapshot)]
pub(crate) struct StorePool {
    /// Slot table; `Value::NIL` marks a free slot (since `nil` is inline).
    values: Vec<Value>,
    /// Deduplication map from `Value` bit pattern to pool slot index.
    by_value: HashMap<u64, u32>,
    /// Free slot indices available for reuse.
    free: Vec<u32>,
    /// Slots allocated or revived since the last collection (minor-GC roots).
    added_since_gc: Vec<u32>,
    /// Shared atomic reference counts for all handles issued by this pool.
    counts: Arc<CountPool>,
}

impl StorePool {
    /// Intern `value` into a counted `StoreVal`, deduplicating by `eq`.
    pub(crate) fn intern(&mut self, value: Value) -> StoreVal {
        if value == Value::NIL {
            return StoreVal::Nil;
        }
        if let Some(n) = value.integer_value() {
            return StoreVal::Int(n);
        }
        if let Some(&idx) = self.by_value.get(&value.0) {
            if self.counts.inc(idx) == 0 {
                self.added_since_gc.push(idx);
            }
            return StoreVal::Handle(Handle { idx, counts: Arc::clone(&self.counts) });
        }
        let idx = self.alloc_slot(value);
        self.by_value.insert(value.0, idx);
        self.counts.inc(idx);
        self.added_since_gc.push(idx);
        StoreVal::Handle(Handle { idx, counts: Arc::clone(&self.counts) })
    }

    fn alloc_slot(&mut self, value: Value) -> u32 {
        if let Some(idx) = self.free.pop() {
            self.values[idx as usize] = value;
            return idx;
        }
        let max_slots = MAX_CHUNKS * CHUNK_LEN;
        assert!(self.values.len() < max_slots, "StorePool capacity exceeded ({max_slots} distinct objects)");
        let idx = self.values.len() as u32;
        self.values.push(value);
        idx
    }

    /// Resolve a `StoreVal` that needs no cons allocation (`None` only for `KeyList`).
    pub(crate) fn resolve_immediate(&self, val: &StoreVal) -> Option<Value> {
        match val {
            StoreVal::Nil => Some(Value::NIL),
            StoreVal::Int(n) => Value::fixnum(*n),
            StoreVal::Handle(h) => {
                debug_assert!(Arc::ptr_eq(&h.counts, &self.counts), "StoreVal resolved against another VM's pool");
                Some(self.values[h.idx as usize])
            }
            StoreVal::KeyList(_) => None,
        }
    }

    /// Resolve a VM-stored `StoreVal` back to its Lisp `Value` without mutation.
    #[inline]
    pub(crate) fn resolve(&self, val: &StoreVal) -> Value {
        match self.resolve_immediate(val) {
            Some(v) => v,
            None => unreachable!("VM buffer props hold only immediate/handle Values"),
        }
    }

    /// Trace live pool roots for minor GC (only `added_since_gc`, O(newly added)).
    pub(crate) fn mark_minor_roots(&self, out: &mut Vec<Value>) {
        for &idx in &self.added_since_gc {
            let v = self.values[idx as usize];
            if v != Value::NIL && self.counts.load(idx) > 0 {
                out.push(v);
            }
        }
    }

    /// Trace pool slots held outside `vm.objects` buffers (`counts > vm_owned`),
    /// so external handles (Rust locals, background snapshots) stay rooted while
    /// unreachable in-heap buffer cycles can be collected.
    pub(crate) fn mark_external_roots(&self, vm_owned: &[u32], out: &mut Vec<Value>) {
        for (i, &v) in self.values.iter().enumerate() {
            if v != Value::NIL && self.counts.load(i as u32) > vm_owned.get(i).copied().unwrap_or(0) {
                out.push(v);
            }
        }
    }

    /// Count handles owned by RUNS's property sets (each distinct `PropSet` `Arc`
    /// counted once via SEEN_SETS) into VM_OWNED.
    pub(crate) fn count_runs_handles(
        &self,
        runs: &Runs<PropSet<StoreVal>>,
        seen_sets: &mut crate::HashSet<usize>,
        vm_owned: &mut Vec<u32>,
    ) {
        if runs.props_is_empty() {
            return;
        }
        if vm_owned.len() < self.values.len() {
            vm_owned.resize(self.values.len(), 0);
        }
        for (_, set) in runs.iter(0..runs.len()) {
            if let Some(ptr) = set.arc_ptr()
                && seen_sets.insert(ptr)
            {
                for p in set.props() {
                    if let StoreVal::Handle(h) = &p.value {
                        vm_owned[h.slot() as usize] += 1;
                    }
                }
            }
        }
    }

    /// Trace every live property value (and uninterned keys when UNINTERNED) of
    /// RUNS during full GC or `gc_check`.
    pub(crate) fn trace_runs_props(
        &self,
        runs: &Runs<PropSet<StoreVal>>,
        uninterned: bool,
        mut push: impl FnMut(Value),
    ) {
        if runs.props_is_empty() {
            return;
        }
        let mut seen = crate::HashSet::default();
        for (_, set) in runs.iter(0..runs.len()) {
            let Some(ptr) = set.arc_ptr() else { continue };
            if !seen.insert(ptr) {
                continue;
            }
            for p in set.props() {
                if let StoreVal::Handle(h) = &p.value {
                    push(self.values[h.slot() as usize]);
                }
                if uninterned {
                    push(key_from_store(p.key).symbol());
                }
            }
        }
    }

    /// Trace all store property pools owned by a `ByteBuffer` (its main store,
    /// any held multibyte buffer, and its display mirror).
    pub(crate) fn trace_byte_buffer_props(
        &self,
        b: &crate::bytes::ByteBuffer,
        mut push: impl FnMut(Value),
    ) {
        self.trace_runs_props(b.store().props(), b.has_uninterned_key, &mut push);
        if let Some(h) = &b.held {
            self.trace_runs_props(h.store().props(), h.has_uninterned_key, &mut push);
        }
        if let Some(m) = b.shown() {
            self.trace_runs_props(m.store().props(), m.has_uninterned_key, &mut push);
        }
    }

    /// Reclaim any slot added since the last collection whose count fell to 0, O(newly added).
    pub(crate) fn settle_minor(&mut self) {
        let mut added = std::mem::take(&mut self.added_since_gc);
        for idx in added.drain(..) { self.reclaim_slot(idx); }
        self.added_since_gc = added;
    }
    /// Reclaim all slots whose reference count is 0 and clear `added_since_gc`.
    pub(crate) fn reclaim_dead(&mut self) {
        self.added_since_gc.clear();
        for i in 0..self.values.len() { self.reclaim_slot(i as u32); }
    }
    fn reclaim_slot(&mut self, idx: u32) {
        let slot = &mut self.values[idx as usize];
        if *slot != Value::NIL && self.counts.load(idx) == 0 {
            let old = std::mem::replace(slot, Value::NIL);
            self.by_value.remove(&old.0);
            self.free.push(idx);
        }
    }
    /// Rewrite live values after compaction and rebuild the `eq` dedup map.
    pub(crate) fn rewrite(&mut self, rewrite: &mut impl FnMut(&mut Value)) {
        self.by_value.clear();
        for (i, slot) in self.values.iter_mut().enumerate() {
            if *slot != Value::NIL { rewrite(slot); self.by_value.insert(slot.0, i as u32); }
        }
    }
    pub(crate) fn allocated_slots(&self) -> usize { self.by_value.len() }
    pub(crate) fn live_slots(&self) -> usize {
        self.values.iter().enumerate().filter(|&(i, &v)| v != Value::NIL && self.counts.load(i as u32) > 0).count()
    }
}

/// Encode a VM property key (`nil`, `t`, or symbol) bijectively into a store `Key`.
#[inline]
pub(crate) fn store_key(key: crate::properties::Key) -> Key {
    let v = key.symbol();
    if v == Value::NIL { Key(0) }
    else if v == Value::TRUE { Key(1) }
    else if let Some(slot) = v.index_if(7) { Key((slot + 1) as u32) }
    else { unreachable!("property key must be nil, t, or symbol") }
}

/// Decode a store `Key` back into the VM property key it came from.
#[inline]
pub(crate) fn key_from_store(key: Key) -> crate::properties::Key {
    let v = match key.0 { 0 => Value::NIL, 1 => Value::TRUE, n => Value::reference(n as usize - 1, 7) };
    crate::properties::Key::of(v).unwrap_or_else(|| unreachable!("store key decodes to valid property key"))
}

/// `Plist` view over one store property run at a byte offset (`display.rs`).
pub(crate) struct StoreRunAt<'a> { set: Option<&'a PropSet<StoreVal>>, pool: &'a StorePool, end: usize }

impl<'a> StoreRunAt<'a> {
    pub(crate) fn new(store: &'a romacs_store::Buffer<StoreVal>, pool: &'a StorePool, at: usize, limit: usize) -> Self {
        match store.props_ref_at(at) {
            Some((set, run)) => Self { set: Some(set), pool, end: run.end.min(limit) },
            None => Self { set: None, pool, end: limit },
        }
    }
    #[inline] pub(crate) fn end(&self) -> usize { self.end }
}

impl crate::properties::Plist for StoreRunAt<'_> {
    fn property(&self, key: crate::properties::Key) -> Option<Value> {
        self.set?.get(store_key(key)).map(|p| self.pool.resolve(&p.value))
    }
}

/// Cached single-key reader over `Runs<PropSet<StoreVal>>` (`syntax_scan`, `regexp_syntax`).
pub(crate) struct StoreKeyReader<'a> {
    runs: &'a Runs<PropSet<StoreVal>>,
    pool: &'a StorePool,
    key: Key,
    // CELL(Passing): A reader borrowing its runs, so no collection runs while it holds the run it read.
    cached: std::cell::Cell<(usize, usize, Option<Value>)>,
    // CELL(Plain): caches unset span offsets and generation only; holds no Lisp Value.
    shared_unset: Option<(&'a std::cell::Cell<(u64, usize, usize)>, u64)>,
}

impl<'a> StoreKeyReader<'a> {
    pub(crate) fn new(runs: &'a Runs<PropSet<StoreVal>>, pool: &'a StorePool, key: crate::properties::Key) -> Self {
        let store_k = store_key(key);
        let initial = if runs.has_prop_key(store_k) { (0, 0, None) } else { (0, usize::MAX, None) };
        Self { runs, pool, key: store_k, cached: std::cell::Cell::new(initial), shared_unset: None }
    }

    pub(crate) fn new_cached(
        runs: &'a Runs<PropSet<StoreVal>>,
        pool: &'a StorePool,
        key: crate::properties::Key,
        shared: (&'a std::cell::Cell<(u64, usize, usize)>, u64),
    ) -> Self {
        let store_k = store_key(key);
        let initial = if !runs.has_prop_key(store_k) {
            (0, usize::MAX, None)
        } else {
            let (g, s, e) = shared.0.get();
            if g == shared.1 && s < e { (s, e, None) } else { (0, 0, None) }
        };
        Self { runs, pool, key: store_k, cached: std::cell::Cell::new(initial), shared_unset: Some(shared) }
    }

    #[inline]
    pub(crate) fn get(&self, byte: usize) -> Option<Value> {
        let (start, end, val) = self.cached.get();
        if byte >= start && byte < end { return val; }
        if self.unset_until(byte) > byte { None } else { self.cached.get().2 }
    }

    #[inline]
    pub(crate) fn unset_until(&self, byte: usize) -> usize {
        let (start, end, val) = self.cached.get();
        if byte >= start && byte < end {
            return if val.is_some() { byte } else { end };
        }
        let len = self.runs.len();
        if byte >= len {
            self.cached.set((len, usize::MAX, None));
            return usize::MAX;
        }
        let bit = romacs_store::props::key_bit(self.key);
        let exact = romacs_store::props::key_is_exact_bit(self.key);
        let keyed = |s: &PropSet<StoreVal>| exact || s.get(self.key).is_some();
        // A read behind the last stretch is a backward scan's: its stretch
        // reaches back to the key's run before it, so the next reads hit it.
        let next_unset = |until: usize| {
            let from = if byte < start { self.runs.find_last_in(0..byte, bit, keyed).map_or(0, |(r, _)| r.end) } else { byte };
            self.cached.set((from, until, None));
            if let Some((cell, epoch)) = self.shared_unset { cell.set((epoch, from, until)); }
            until
        };
        match self.runs.find_first_in(byte..len, bit, keyed) {
            None => next_unset(usize::MAX),
            Some((r, _)) if r.start > byte => next_unset(r.start),
            Some((r, set)) => {
                self.cached.set((r.start, r.end, set.get(self.key).map(|p| self.pool.resolve(&p.value))));
                byte
            }
        }
    }
}

/// Merge PAIRS under own properties on RANGE in STORE; with OWN_WINS own keys
/// take precedence (category defaults), else PAIRS wins on collisions (sticky inherit).
pub(crate) fn merge_sticky_props(
    store: &mut romacs_store::Buffer<StoreVal>,
    range: Range<usize>,
    pairs: &[(crate::properties::Key, StoreVal)],
    own_wins: bool,
) -> bool {
    let base_pairs: Vec<_> = pairs.iter().map(|(k, v)| (store_key(*k), v.clone(), Typed::None)).collect();
    let base_set = PropSet::from_pairs(&base_pairs);
    let mut changed = false;
    store.map_props_direct(range, |_, own| {
        let next = if own.is_empty() {
            base_set.clone()
        } else {
            let extra: Vec<_> = own
                .props()
                .iter()
                .filter(|p| own_wins || base_set.get(p.key).is_none())
                .map(|p| (p.key, p.value.clone(), p.typed.clone()))
                .collect();
            if extra.is_empty() { base_set.clone() } else { base_set.put_many(&extra) }
        };
        changed |= &next != own;
        next
    });
    changed
}

impl Vm {
    /// Whether KEY is a collectible (uninterned or private-obarray) symbol.
    #[inline]
    pub(crate) fn is_uninterned_key(&self, key: crate::properties::Key) -> bool {
        !key.is_builtin()
            && key.symbol().index_if(7).is_some_and(|slot| self.reclaimable(slot - 1))
    }

    /// Intern a Lisp value into a counted `StoreVal`.
    pub(crate) fn intern_store_val(&mut self, value: Value) -> StoreVal {
        self.store_pool.intern(value)
    }

    /// Resolve a `StoreVal` back to a Lisp `Value`, allocating a list for `KeyList`.
    #[cfg_attr(not(test), expect(dead_code, reason = "Allocating fallback for store-synthesized KeyList"))]
    pub(crate) fn resolve_store_val(&mut self, val: &StoreVal) -> Value {
        if let Some(v) = self.store_pool.resolve_immediate(val) {
            return v;
        }
        let StoreVal::KeyList(keys) = val else {
            return Value::NIL;
        };
        let mut list = Value::NIL;
        for &key in keys.iter().rev() {
            let sym = key_from_store(key).symbol();
            list = self.alloc_cons(sym, list);
        }
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use romacs_snapshot::{Copier, Schema};
    use romacs_store::{Buffer, Op, Piece, Place, PropEdit, PropSet, Typed};

    #[test]
    fn dedup_keeps_one_slot_per_eq_object() {
        let mut vm = Vm::new();
        let sym = vm.intern("font-lock-keyword-face");
        let handles: Vec<StoreVal> = (0..10_000).map(|_| vm.intern_store_val(sym)).collect();
        assert_eq!(vm.store_pool.allocated_slots(), 1);
        assert_eq!(vm.store_pool.live_slots(), 1);
        assert!(handles.iter().all(|h| *h == handles[0]));
        assert_eq!(vm.resolve_store_val(&handles[0]), sym);

        // Immediates use zero pool slots.
        let nil = vm.intern_store_val(Value::NIL);
        let num = vm.intern_store_val(Value::fixnum(42).unwrap());
        assert_eq!(vm.store_pool.allocated_slots(), 1);
        assert_eq!(vm.resolve_store_val(&nil), Value::NIL);
        assert_eq!(vm.resolve_store_val(&num), Value::fixnum(42).unwrap());

        drop(handles);
        assert_eq!(vm.store_pool.live_slots(), 0);
        vm.collect(&mut []);
        assert_eq!(vm.store_pool.allocated_slots(), 0);
    }

    #[test]
    fn young_cons_survives_minor_gc_and_compaction_eq() {
        let mut vm = Vm::new();
        vm.gc.stress.verify = true;
        // Promote existing objects so a fresh cons is strictly young.
        vm.collect(&mut []);
        let payload = vm.intern("young-marker");
        let cons = vm.alloc_cons(payload, Value::fixnum(7).unwrap());
        let handle = vm.intern_store_val(cons);

        // Run minor GC with no external root for `cons`: only `handle` keeps it alive.
        assert!(vm.collect_minor(&[]));
        let after_minor = vm.resolve_store_val(&handle);
        assert_eq!(after_minor, cons);
        assert_eq!(vm.cons_pair(after_minor).unwrap().0, payload);

        // Allocate garbage before `cons` and compact: `cons` moves and stays `eq` through `handle`.
        let mut garbage = Vec::new();
        for i in 0..200 {
            garbage.push(vm.alloc_cons(Value::fixnum(i).unwrap(), Value::NIL));
        }
        drop(garbage);
        vm.collect_compacting();
        let after_compact = vm.resolve_store_val(&handle);
        assert_eq!(vm.cons_pair(after_compact).unwrap(), (payload, Value::fixnum(7).unwrap()));
        // Dedup map was rebuilt with the moved Value bits.
        let again = vm.intern_store_val(after_compact);
        assert_eq!(again, handle);
        assert_eq!(vm.store_pool.allocated_slots(), 1);
    }

    #[test]
    fn dropped_young_handle_reclaimed_at_minor_gc_without_stale_dedup() {
        let mut vm = Vm::new();
        vm.gc.stress.verify = true;
        vm.collect(&mut []);

        let c1 = vm.alloc_cons(Value::fixnum(1).unwrap(), Value::NIL);
        let h1 = vm.intern_store_val(c1);
        drop(h1);
        assert!(vm.collect_minor(&[]));
        // Dead young slot was reclaimed during settle_minor so c1's bits cannot alias a new cons.
        assert_eq!(vm.store_pool.allocated_slots(), 0);

        let c2 = vm.alloc_cons(Value::fixnum(2).unwrap(), Value::NIL);
        let h2 = vm.intern_store_val(c2);
        assert!(vm.collect_minor(&[]));
        let resolved = vm.resolve_store_val(&h2);
        assert_eq!(resolved, c2);
        assert_eq!(vm.cons_pair(resolved).unwrap().0, Value::fixnum(2).unwrap());
    }

    #[test]
    fn dropping_store_buffer_releases_handles_for_collection() {
        let mut vm = Vm::new();
        vm.gc.stress.verify = true;
        vm.collect(&mut []);

        let only_in_store = vm.alloc_cons(Value::fixnum(99).unwrap(), Value::NIL);
        let val = vm.intern_store_val(only_in_store);
        let mut buf: Buffer<StoreVal> = Buffer::new(&Piece::plain("hello"), true);
        let set = PropSet::default().put(Key(0), &val, &Typed::None);
        let mut place = Place::whole(5);
        buf.apply(
            Op::Props { range: 0..5, edit: PropEdit::Set { runs: Arc::from([(5, set)]) } },
            &mut place,
        )
        .unwrap();
        drop(val);

        // While buffer lives, `only_in_store` survives both minor and full GC.
        assert!(vm.collect_minor(&[]));
        vm.collect(&mut []);
        assert_eq!(vm.store_pool.live_slots(), 1);

        // Dropping the killed buffer's store releases the handle; full GC collects it.
        let before = vm.conses.live();
        drop(buf);
        assert_eq!(vm.store_pool.live_slots(), 0);
        vm.collect(&mut []);
        assert_eq!(vm.store_pool.allocated_slots(), 0);
        assert!(vm.conses.live() < before, "cons only referenced by dropped store buffer must be collected");
    }

    #[test]
    fn cross_thread_clone_and_drop_update_counts() {
        let mut vm = Vm::new();
        let sym = vm.intern("threaded-prop");
        let h = vm.intern_store_val(sym);
        let h_bg = h.clone();
        let t = std::thread::spawn(move || {
            let copies: Vec<StoreVal> = (0..64).map(|_| h_bg.clone()).collect();
            assert_eq!(copies.len(), 64);
            drop(copies);
            drop(h_bg);
        });
        t.join().unwrap();
        assert_eq!(vm.store_pool.live_slots(), 1);
        drop(h);
        assert_eq!(vm.store_pool.live_slots(), 0);
    }

    #[test]
    fn snapshot_copy_rebinds_counts_without_mutating_source() {
        let mut vm = Vm::new();
        let s1 = vm.intern("snap-a");
        let s2 = vm.intern("snap-b");
        let h1 = vm.intern_store_val(s1);
        let h1_extra_outside_snapshot = h1.clone();
        let h2 = vm.intern_store_val(s2);

        let mut copier = Copier::new();
        let copied_pool = vm.store_pool.copy(&mut copier);
        let copied_h1 = h1.copy(&mut copier);
        let copied_h2 = h2.copy(&mut copier);

        // Source pool still sees 2 refs for h1 (h1 + h1_extra_outside_snapshot),
        // while copied pool sees exact count 1 for copied_h1.
        assert_eq!(copied_pool.resolve_immediate(&copied_h1), Some(s1));
        assert_eq!(copied_pool.resolve_immediate(&copied_h2), Some(s2));
        assert_eq!(copied_pool.live_slots(), 2);
        drop(copied_h1);
        assert_eq!(copied_pool.live_slots(), 1);
        drop(copied_h2);
        assert_eq!(copied_pool.live_slots(), 0);

        // Source is unaffected by dropping copies.
        assert_eq!(vm.store_pool.live_slots(), 2);
        drop(h1_extra_outside_snapshot);
        drop(h1);
        drop(h2);
        assert_eq!(vm.store_pool.live_slots(), 0);
    }

    #[test]
    fn minor_gc_does_not_scale_with_pool_size() {
        let mut vm = Vm::new();
        // Fill pool with 20,000 distinct old cons cells.
        let mut held = Vec::with_capacity(20_000);
        for i in 0..20_000i64 {
            let c = vm.alloc_cons(Value::fixnum(i).unwrap(), Value::NIL);
            held.push(vm.intern_store_val(c));
        }
        // Promote everything to old generation.
        vm.collect(&mut []);
        assert_eq!(vm.store_pool.live_slots(), 20_000);
        assert!(vm.store_pool.added_since_gc.is_empty());

        // Minor GC with 20,000 old pool slots touches 0 pool slots.
        let mut out = Vec::new();
        vm.store_pool.mark_minor_roots(&mut out);
        assert_eq!(out.len(), 0);
        assert!(vm.collect_minor(&[]));

        // Adding 1 young object causes minor GC to trace only that 1 slot.
        let young = vm.alloc_cons(Value::fixnum(777).unwrap(), Value::NIL);
        let h_young = vm.intern_store_val(young);
        vm.store_pool.mark_minor_roots(&mut out);
        assert_eq!(out, vec![young]);
        assert!(vm.collect_minor(&[]));
        assert_eq!(vm.resolve_store_val(&h_young), young);
        drop(held);
    }

    #[test]
    fn key_list_round_trips_to_symbol_list() {
        let mut vm = Vm::new();
        let nil_k = crate::properties::Key::of(Value::NIL).unwrap();
        let true_k = crate::properties::Key::of(Value::TRUE).unwrap();
        let face_k = crate::properties::Key::FACE;
        assert_eq!(key_from_store(store_key(nil_k)), nil_k);
        assert_eq!(key_from_store(store_key(true_k)), true_k);
        assert_eq!(key_from_store(store_key(face_k)), face_k);
        assert!(store_key(face_k).0 < 32);

        let kl = <StoreVal as romacs_store::Value>::key_list(&[store_key(nil_k), store_key(true_k), store_key(face_k)]);
        let list = vm.resolve_store_val(&kl);
        let (first, tail) = vm.cons_pair(list).unwrap();
        assert_eq!(first, Value::NIL);
        let (second, tail) = vm.cons_pair(tail).unwrap();
        assert_eq!(second, Value::TRUE);
        let (third, end) = vm.cons_pair(tail).unwrap();
        assert_eq!(third, face_k.symbol());
        assert_eq!(end, Value::NIL);

        let empty = <StoreVal as romacs_store::Value>::key_list(&[]);
        assert!(romacs_store::Value::is_nil(&empty));
        assert_eq!(vm.resolve_store_val(&empty), Value::NIL);
    }

    #[test]
    fn young_cons_text_property_survives_minor_and_compacting_gc_eq() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        vm.eval_source_raw(
            "(progn
               (set-buffer (get-buffer-create \"*prop-minor-gc*\"))
               (insert \"abcdef\")
               (setq prop-cell (cons 'alpha 'beta))
               (put-text-property 1 5 'p prop-cell)
               (setq prop-cell nil))",
        )
        .unwrap();
        let before = vm.eval_source_raw("(get-text-property 2 'p)").unwrap();
        assert_eq!(vm.store_pool.live_slots(), 1);
        assert!(vm.collect_minor(&[]));
        let after_minor = vm.eval_source_raw("(get-text-property 2 'p)").unwrap();
        assert_eq!(after_minor, before, "young cons property must survive minor GC eq");
        vm.eval_source_raw("(garbage-collect)").unwrap();
        let ok = vm
            .eval_source_raw("(let ((c (get-text-property 2 'p))) (and (consp c) (eq (car c) 'alpha) (eq (cdr c) 'beta)))")
            .unwrap();
        assert_eq!(ok, Value::TRUE, "cons property must survive compacting full GC");
        // Removing the property releases its pool handle immediately.
        vm.eval_source_raw("(remove-text-properties 1 5 '(p nil))").unwrap();
        assert_eq!(vm.store_pool.live_slots(), 0);
        vm.eval_source_raw("(garbage-collect)").unwrap();
        assert_eq!(vm.store_pool.allocated_slots(), 0);
    }

    #[test]
    fn kill_buffer_releases_text_property_handles_and_uninterned_keys() {
        let mut vm = Vm::new();
        vm.eval_source_raw(
            "(progn
               (set-buffer (get-buffer-create \"*prop-kill*\"))
               (insert \"hello world\")
               (put-text-property 1 6 'face (list 'bold 'italic))
               (put-text-property 1 6 (make-symbol \"ephemeral-key\") (cons 1 2))
               (put-text-property 6 11 nil 'nil-key-val)
               (put-text-property 6 11 t 't-key-val))",
        )
        .unwrap();
        assert_eq!(vm.eval_source_raw("(get-text-property 7 nil)").unwrap(), vm.intern("nil-key-val"));
        assert_eq!(vm.eval_source_raw("(get-text-property 7 t)").unwrap(), vm.intern("t-key-val"));
        assert!(vm.store_pool.live_slots() >= 2);
        // Full GC while buffer is live preserves both values and uninterned key.
        vm.eval_source_raw("(garbage-collect)").unwrap();
        assert_eq!(vm.eval_source_raw("(car (get-text-property 2 'face))").unwrap(), vm.intern("bold"));
        // Killing the buffer drops all handles immediately and full GC reclaims every slot.
        vm.eval_source_raw("(kill-buffer \"*prop-kill*\")").unwrap();
        assert_eq!(vm.store_pool.live_slots(), 0);
        vm.eval_source_raw("(garbage-collect)").unwrap();
        assert_eq!(vm.store_pool.allocated_slots(), 0);
    }

    #[test]
    fn text_body_syntax_changes_track_store_property_writes_and_resets() {
        let mut pool = StorePool::default();
        let mut body = crate::text::Text::new(&vec![b'x'; 2000]).unwrap();
        let sk = store_key(crate::properties::Key::SYNTAX_TABLE);
        let fk = store_key(crate::properties::Key::FACE);
        let v = |n: i64| Value::integer(n).unwrap();

        body.prop_put(10..20, &[(sk, pool.intern(v(2)), Typed::None)], false);
        body.prop_put(20..30, &[(sk, pool.intern(v(3)), Typed::None)], false);
        body.prop_put(30..40, &[(sk, pool.intern(v(2)), Typed::None)], false);
        let log = body.take_syntax_changes();
        assert!(!log.all && !log.hull);
        assert_eq!(log.ranges, vec![10..40]);

        // Rewriting the same value or another key records no change.
        body.prop_put(10..20, &[(sk, pool.intern(v(2)), Typed::None)], false);
        body.prop_put(0..50, &[(fk, pool.intern(Value::TRUE), Typed::None)], false);
        assert!(!body.has_syntax_changes());

        // Overwriting across gaps and differing values notes only changed runs.
        body.prop_put(5..40, &[(sk, pool.intern(v(2)), Typed::None)], false);
        assert_eq!(body.take_syntax_changes().ranges, vec![5..10, 20..30]);

        // Removing notes only runs that had syntax-table.
        body.prop_remove(50..90, &[sk]);
        assert!(!body.has_syntax_changes());
        body.prop_put(60..70, &[(sk, pool.intern(v(4)), Typed::None)], false);
        body.take_syntax_changes();
        body.prop_remove(45..100, &[sk]);
        assert_eq!(body.take_syntax_changes().ranges, vec![60..70]);

        // Reset with syntax-table sets `all`.
        body.prop_put(60..70, &[(sk, pool.intern(Value::NIL), Typed::None)], false);
        body.take_syntax_changes();
        body.prop_reset();
        let reset = body.take_syntax_changes();
        assert!(reset.all && reset.ranges.is_empty());
        assert!(!body.has_syntax_changes());
    }

    #[test]
    fn string_properties_gc_and_uninterned_keys_reclaim_cleanly() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        vm.eval_source_raw(
            "(progn
               (setq str-uk (make-symbol \"str-ephemeral\"))
               (setq str-s (copy-sequence \"abcdef\"))
               (let ((cell (cons 'str-a 'str-b)))
                 (put-text-property 1 5 'face cell str-s)
                 (put-text-property 2 4 str-uk (list 9 10) str-s))
               (setq str-sub (concat (substring str-s 1 4) \"!\")))",
        )
        .unwrap();
        let before = vm.eval_source_raw("(get-text-property 2 'face str-s)").unwrap();
        assert_eq!(vm.store_pool.live_slots(), 2);
        // Minor GC keeps young cons `eq` on both original and sliced/concatenated string.
        assert!(vm.collect_minor(&[]));
        assert_eq!(vm.eval_source_raw("(get-text-property 2 'face str-s)").unwrap(), before);
        assert_eq!(vm.eval_source_raw("(get-text-property 1 'face str-sub)").unwrap(), before);
        // Full compacting GC preserves cons values and uninterned key across both strings.
        vm.eval_source_raw("(garbage-collect)").unwrap();
        assert_eq!(
            vm.eval_source_raw("(and (eq (get-text-property 2 'face str-s) (get-text-property 1 'face str-sub)) (equal (get-text-property 2 str-uk str-s) '(9 10)) (equal (get-text-property 1 str-uk str-sub) '(9 10)))").unwrap(),
            Value::TRUE,
        );
        // Dropping both strings + uninterned key reclaims every pool slot cleanly.
        vm.eval_source_raw("(progn (setq str-s nil str-sub nil str-uk nil) (garbage-collect))").unwrap();
        assert_eq!(vm.store_pool.live_slots(), 0);
        assert_eq!(vm.store_pool.allocated_slots(), 0);
    }

    /// A warm reader, read forward and backward in any order, answers what
    /// a fresh one does and each byte's own property: an unset stretch it
    /// remembers, widened back on a backward read, holds no value.
    #[test]
    fn a_warm_reader_reads_what_the_runs_hold() {
        let mut vm = Vm::new();
        let keys = ["face", "syntax-table", "x"].map(|name| crate::properties::Key::of(vm.intern(name)).unwrap());
        let mut seed = 11u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize % n
        };
        for round in 0..60 {
            let mut runs = Runs::new(600, PropSet::default());
            let mut values = vec![[None; 3]; 600];
            for write in 0..round * 3 {
                let (start, key) = (next(500), next(3));
                let end = start + 1 + next(8);
                let value = (next(4) != 0).then(|| if next(5) == 0 { Value::NIL } else { Value::fixnum(i64::from(write)).unwrap() });
                match value {
                    Some(value) => { let held = vm.intern_store_val(value); runs.put_props(start..end, &[(store_key(keys[key]), held, Typed::None)]); }
                    None => { runs.remove_props(start..end, &[store_key(keys[key])]); }
                }
                for row in &mut values[start..end] {
                    row[key] = value;
                }
            }
            for (k, key) in keys.into_iter().enumerate() {
                let reader = StoreKeyReader::new(&runs, &vm.store_pool, key);
                for at in [599, 0, 300, 600, 599].into_iter().chain(0..610).chain((0..610).rev()) {
                    let value = values.get(at).and_then(|row| row[k]);
                    let fresh = StoreKeyReader::new(&runs, &vm.store_pool, key);
                    let until = reader.unset_until(at);
                    assert_eq!(reader.get(at), value, "round {round}, key {k} at {at}");
                    assert_eq!(fresh.get(at), value, "round {round}, key {k} at {at}, fresh");
                    assert_eq!(until, fresh.unset_until(at), "round {round}, key {k} unset from {at}");
                    assert_eq!(until == at, value.is_some(), "round {round}, key {k} unset from {at}");
                    assert!(values[at.min(600)..until.min(600)].iter().all(|row| row[k].is_none()), "round {round}, key {k} unset from {at} until {until}");
                }
            }
        }
    }
}

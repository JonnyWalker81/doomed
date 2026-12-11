//! The heap boundary. `Value` is a tagged index into arenas that compaction
//! rewrites, so it is crate-private: no public item may name it (the crate
//! root denies `private_interfaces`). Embedders receive a [`Local`], which
//! holds a shared borrow of the `Vm` that produced it. Every operation that can
//! collect takes `&mut Vm`, so a `Local` cannot be alive across one: holding a
//! result across another evaluation or `collect_garbage` is a borrow error,
//! not silent corruption. A value that must outlive a collection is kept as a
//! [`Rooted`], which the collector traces and rewrites. See `GC.md`,
//! "Heap boundary".
use crate::coordinates::ByteOffset;
use crate::{Result, Value, Vm};
use std::cell::RefCell;
use std::fmt;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

/// A Lisp value valid while its `Vm` is borrowed. It cannot be constructed
/// outside this crate, cannot be passed back into a `&mut Vm` call, and every
/// read goes through the `Vm` it came from.
#[derive(Clone, Copy)]
pub struct Local<'vm> {
    value: Value,
    vm: &'vm Vm,
}

impl<'vm> Local<'vm> {
    pub(crate) fn new(vm: &'vm Vm, value: Value) -> Self {
        Self { value, vm }
    }
    /// Keep this value across collections. The collector traces and
    /// rewrites it until the `Rooted` is dropped.
    pub fn root(self) -> Rooted {
        let slot = Arc::new(AtomicU64::new(self.value.0));
        let mut slots = self.vm.rooted.slots.borrow_mut();
        // Dropped handles are otherwise pruned only by `collect`; bound the
        // list when no collection runs (amortized: at each power of two).
        if slots.len() >= 64 && slots.len().is_power_of_two() {
            slots.retain(|w| w.strong_count() > 0);
        }
        slots.push(Arc::downgrade(&slot));
        drop(slots);
        Rooted {
            slot,
            vm: self.vm.rooted.id,
        }
    }
    pub fn is_nil(self) -> bool {
        self.value == Value::NIL
    }
    /// Exactly the symbol `t`.
    pub fn is_t(self) -> bool {
        self.value == Value::TRUE
    }
    pub fn as_integer(self) -> Result<i64> {
        self.value.as_integer()
    }
    pub fn display(self) -> Result<String> {
        self.vm.display(self.value)
    }
    pub fn cons_pair(self) -> Result<(Local<'vm>, Local<'vm>)> {
        let (car, cdr) = self.vm.cons_pair(self.value)?;
        Ok((Local::new(self.vm, car), Local::new(self.vm, cdr)))
    }
    pub fn typed_value(self) -> Result<serde_json::Value> {
        self.vm.typed_value(self.value)
    }
    /// `eq`: the same object (or immediate) of the same `Vm`.
    pub fn eq(self, other: Local<'_>) -> bool {
        std::ptr::eq(self.vm, other.vm) && self.value == other.value
    }
    /// Bytes of a unibyte or multibyte string.
    pub fn bytes(self) -> Result<&'vm [u8]> {
        self.vm.bytes_value(self.value)
    }
    /// UTF-8 text of a string value (ASCII unibyte or UTF-8 multibyte);
    /// `None` for non-strings or strings holding raw non-UTF-8 bytes.
    pub fn as_str(self) -> Option<&'vm str> {
        self.vm.str_view(self.value)?.as_str()
    }
    /// The node this buffer occupies in the order arena, for image tests.
    #[cfg(feature = "test-hooks")]
    pub fn buffer_order_node(self) -> Option<u32> {
        self.vm.order_node(self.value)
    }
    /// A copy of the bytes of this frozen backing (`romacs--seed-build`).
    ///
    /// # Errors
    ///
    /// When this is no frozen backing, or its memfd cannot be read.
    #[cfg(feature = "test-hooks")]
    pub fn seed_backing_bytes(self) -> Result<Vec<u8>> {
        self.vm.backing_bytes(self.value)
    }
    /// How this closure holds its body: `eager`, `pending` or `lazy`.
    ///
    /// # Errors
    ///
    /// When this is no closure.
    #[cfg(feature = "test-hooks")]
    pub fn function_body_kind(self) -> Result<&'static str> {
        self.vm.function_body_kind(self.value)
    }
    /// Overlays of this buffer covering a UTF-8 byte boundary. The visitor
    /// receives each overlay as a `Local` of the same borrow.
    pub fn visit_overlays_at(
        self,
        position: ByteOffset,
        mut visitor: impl FnMut(Local<'vm>, Range<ByteOffset>),
    ) -> Result<()> {
        let vm = self.vm;
        vm.visit_overlays_at(self.value, position, |o, r| visitor(Local::new(vm, o), r))
    }
    /// Overlays of this buffer intersecting a half-open UTF-8 byte range.
    pub fn visit_overlays_in(
        self,
        range: Range<ByteOffset>,
        mut visitor: impl FnMut(Local<'vm>, Range<ByteOffset>),
    ) -> Result<()> {
        let vm = self.vm;
        vm.visit_overlays_in(self.value, range, |o, r| visitor(Local::new(vm, o), r))
    }
    /// Next overlay endpoint of this buffer strictly after `position`.
    pub fn next_overlay_change_byte(self, position: ByteOffset) -> Result<ByteOffset> {
        self.vm.next_overlay_change_byte(self.value, position)
    }
    /// One property of this overlay by symbol name; nil when absent.
    pub fn overlay_property_named(self, key: &str) -> Result<Local<'vm>> {
        Ok(Local::new(
            self.vm,
            self.vm.overlay_property_named(self.value, key)?,
        ))
    }
}

impl PartialEq for Local<'_> {
    fn eq(&self, other: &Self) -> bool {
        Local::eq(*self, *other)
    }
}

impl fmt::Debug for Local<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The tagged bits, as `Value`'s Debug printed them: an observation
        // only. No public constructor accepts bits, so this cannot forge.
        f.debug_tuple("Local").field(&self.value).finish()
    }
}

impl PartialEq<Fixed> for Local<'_> {
    fn eq(&self, other: &Fixed) -> bool {
        self.value == other.0
    }
}

impl PartialEq<Local<'_>> for Fixed {
    fn eq(&self, other: &Local<'_>) -> bool {
        self.0 == other.value
    }
}

/// A value that no collection can move: `nil`, `t`, or a fixnum. It names no
/// private heap object, so it may be held for any length of time and passed
/// back into the VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fixed(Value);

impl Fixed {
    pub const NIL: Self = Self(Value::NIL);
    pub const T: Self = Self(Value::TRUE);
    pub fn integer(n: i64) -> Result<Self> {
        Value::integer(n).map(Self)
    }
    pub fn as_integer(self) -> Result<i64> {
        self.0.as_integer()
    }
}

/// An argument passed into the VM: a value that cannot move, or a rooted one
/// (checked against the receiving VM).
#[derive(Clone, Copy, Debug)]
pub enum Arg<'r> {
    Fixed(Fixed),
    Rooted(&'r Rooted),
}

impl From<Fixed> for Arg<'_> {
    fn from(value: Fixed) -> Self {
        Arg::Fixed(value)
    }
}

impl<'r> From<&'r Rooted> for Arg<'r> {
    fn from(value: &'r Rooted) -> Self {
        Arg::Rooted(value)
    }
}

/// Payload of the hidden `Form::Object` variant: a heap object carried by a
/// macro expansion inside the crate. Not constructible or readable outside.
#[derive(Clone, Debug, romacs_snapshot::Snapshot)]
pub struct FormObject(pub(crate) Arc<Rooted>);

impl FormObject {
    pub(crate) fn new(vm: &Vm, value: Value) -> Self {
        Self(Arc::new(Local::new(vm, value).root()))
    }

    pub(crate) fn value(&self, vm: &Vm) -> Result<Value> {
        Ok(self.0.get(vm)?.value)
    }
}

impl Vm {
    /// Collect now. No embedder-held `Local` can exist across this call, so
    /// there is nothing outside the VM to root or rewrite.
    pub fn collect_garbage(&mut self) {
        self.gc.collection_log.explicit = true;
        // REENTRY(collect, collector): embedder API: no engine runs and handles are rooted
        self.collect(&mut []);
    }
    /// Collect now and compact the tables: every live entry moves down and
    /// no entry is left free. A capture takes this (`publish_world'); other
    /// collections free in place and compact only on demand (gc.rs
    /// `compacts').
    pub fn collect_compacting(&mut self) {
        self.allocation.compact = true;
        // REENTRY(collect, collector): embedder API: no engine runs and handles are rooted
        self.collect(&mut []);
    }
    /// The command loop's idle collection: as `collect_garbage`, but
    /// abandoned, with nothing collected or counted, if the host has a key
    /// press queued while it is still marking, which changes nothing but
    /// caches: the key waits for no collection that has not begun moving
    /// the heap. Whether it collected.
    pub fn collect_garbage_until_key(&mut self) -> bool {
        // REENTRY(collect_until_key, collector): embedder API: no engine runs and handles are rooted
        self.collect_until_key(&mut [], true)
    }
    /// The calls entered so far: one for every Lisp function called and for
    /// every primitive called that can itself call Lisp (the backtrace's
    /// call counter; a leaf primitive enters nothing). It depends on the
    /// Lisp run alone, not on the host or its load, so the difference
    /// across a command pins how much Lisp that command runs.
    pub fn calls_entered(&self) -> usize {
        self.mutator.backtrace.calls_entered()
    }
    /// How many times `where-is-internal` walked keymaps for their
    /// bindings, which its cache saves: what a test of that cache counts.
    pub fn where_is_walks(&self) -> usize {
        let walks = self.names.get(crate::where_is::WALKS).and_then(|&slot| self.var(slot).integer_value());
        walks.and_then(|walks| usize::try_from(walks).ok()).unwrap_or(0)
    }
    /// Evaluate a UTF-8 source file sequentially in this persistent strand.
    /// This call may mark and compact; the result borrows the VM.
    pub fn eval_source(&mut self, source: &str) -> Result<Local<'_>> {
        // REENTRY(eval_source_raw, boundary): embedder API: the result is a Local borrowing the VM
        let value = self.eval_source_raw(source)?;
        Ok(Local::new(self, value))
    }
    pub fn eval_form(&mut self, form: &crate::Form) -> Result<Local<'_>> {
        // REENTRY(eval_form_raw, boundary): embedder API: the result is a Local borrowing the VM
        let value = self.eval_form_raw(form)?;
        Ok(Local::new(self, value))
    }
    /// Execute a live zero-argument function. Invalid or retired IDs return an
    /// `"invalid function"` error; IDs returned by `compile` remain live. Its
    /// end is a request's (`finish_request`): a collection due runs, then what
    /// collections left pending (VM2-GC-FINALIZER).
    pub fn execute(&mut self, function: usize) -> Result<Local<'_>> {
        // REENTRY(execute_raw, boundary): embedder API: the result is a Local borrowing the VM
        let outcome = self.execute_raw(function);
        // REENTRY(finish_request, collector): the outcome is its root, rewritten in place
        let value = self.finish_request(outcome)?;
        Ok(Local::new(self, value))
    }
    pub fn load_file(&mut self, path: &std::path::Path) -> Result<Local<'_>> {
        // REENTRY(load_file_raw, boundary): embedder API: the result is a Local borrowing the VM
        let value = self.load_file_raw(path)?;
        Ok(Local::new(self, value))
    }
    pub fn install_lisp_prelude(&mut self) -> Result<Local<'_>> {
        let value = self.install_lisp_prelude_raw()?;
        Ok(Local::new(self, value))
    }
    pub fn invoke_prepared(
        &mut self,
        handle: crate::PreparedHandle,
        args: &[Arg<'_>],
    ) -> Result<Local<'_>> {
        let args = args
            .iter()
            .map(|a| match a {
                Arg::Fixed(f) => Ok(f.0),
                Arg::Rooted(r) => r.get(self).map(|l| l.value),
            })
            .collect::<Result<Vec<Value>>>()?;
        // REENTRY(invoke_prepared_raw, boundary): embedder API: arguments come from Rooted handles
        let value = self.invoke_prepared_raw(handle, &args)?;
        Ok(Local::new(self, value))
    }
    /// Read one datum, returning its UTF-8 byte end offset. Comments and
    /// whitespace alone return None.
    pub fn read_source(&mut self, source: &str) -> Result<Option<(Local<'_>, usize)>> {
        // REENTRY(read_source_raw, boundary): the embedder's read: its caller holds no Value
        let read = self.read_source_raw(source)?;
        Ok(read.map(|(value, end)| (Local::new(self, value), end)))
    }
    pub fn declare_special(&mut self, name: &str, value: Fixed) {
        self.declare_special_raw(name, value.0);
    }
    /// Bind a special variable to a rooted heap value of this VM.
    pub fn declare_special_rooted(&mut self, name: &str, value: &Rooted) -> Result<()> {
        let value = value.get(self)?.value;
        self.declare_special_raw(name, value);
        Ok(())
    }
}

static NEXT_VM: AtomicU64 = AtomicU64::new(1);

/// The VM side of `Rooted`: weak references to every live handle's slot.
/// Only `collect` reads it; a dropped handle's weak entry is pruned there.
#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct RootSet {
    id: u64,
    // CELL(Rooted): Root registrations, kept as Value bits.
    slots: RefCell<Vec<Weak<AtomicU64>>>,
}

impl RootSet {
    /// No embedder handle is live.
    pub(crate) fn is_empty(&self) -> bool {
        self.slots.borrow().iter().all(|slot| slot.strong_count() == 0)
    }
}

impl Default for RootSet {
    fn default() -> Self {
        Self {
            id: NEXT_VM.fetch_add(1, Ordering::Relaxed),
            slots: RefCell::default(),
        }
    }
}

/// A value kept alive and current across collections. It holds no borrow, so
/// it can be stored anywhere; reading it requires the `Vm` it belongs to,
/// which yields an ordinary `Local`. Dropping it releases the root.
#[derive(romacs_snapshot::Snapshot)]
pub struct Rooted {
    slot: Arc<AtomicU64>,
    vm: u64,
}

impl Rooted {
    pub fn get<'vm>(&self, vm: &'vm Vm) -> Result<Local<'vm>> {
        if vm.rooted.id != self.vm {
            return Err("rooted value belongs to another VM".into());
        }
        Ok(Local::new(vm, Value(self.slot.load(Ordering::Relaxed))))
    }
}

impl fmt::Debug for Rooted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Rooted(..)")
    }
}

impl Vm {
    /// Every collection, automatic or explicit, enters here. Live `Rooted`
    /// slots are appended to the caller's roots and written back forwarded.
    pub(crate) fn collect(&mut self, roots: &mut [Value]) {
        // REENTRY(collect_until_key, collector): every collection: the caller's roots are traced and forwarded
        self.collect_until_key(roots, false);
    }
    /// Collect, or with `until_key` stop while marking once the host has a key
    /// press queued, leaving the heap as it was: whether it collected.
    pub(crate) fn collect_until_key(&mut self, roots: &mut [Value], until_key: bool) -> bool {
        self.profile_collection_begin();
        let start = crate::host::collection_clock();
        // An automatic collection due only by what was made since the last
        // one is a minor; whatever asks for a collection by name gets a full.
        let minor = !until_key && !self.gc.collection_log.explicit && self.minor_chosen();
        let late = self.collection_late(minor);
        let last = std::mem::take(&mut self.gc.times);
        let collected = if minor { self.collect_minor_rooted(roots) } else { self.collect_rooted(roots, until_key) };
        if !collected {
            self.gc.times = last;
        }
        if collected && until_key {
            // What it freed goes back while nobody waits. Elsewhere the
            // next allocations want it, and would fault it in again.
            crate::gc_mark::trim_after_graves(self.gc.stress.threads);
        }
        let elapsed = start.map(|start| u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX));
        // The stall watchdog's meter counts a mark given up for a key too:
        // the evaluator spent that time collecting all the same.
        if let Some(ns) = elapsed { crate::host::note_collection_time(ns); }
        if collected {
            self.count_collection(elapsed.unwrap_or(0));
            self.note_collection(elapsed, until_key, minor, late);
        }
        self.profile_collection_end();
        collected
    }
    /// `collect_marked', and, when one is due, a mark twin's check of what it
    /// freed (`twin.rs'): forked from the state the collection starts from.
    fn collect_twinned(&mut self, roots: &mut [Value], until_key: bool) -> bool {
        let twin = crate::twin::fork_marks(self, roots);
        let collected = self.collect_at_wait(roots, until_key);
        if let Some(twin) = twin && collected {
            crate::twin::check(self, twin);
        }
        collected
    }
    /// A minor from ROOTS and the live `Rooted` slots, which it only reads:
    /// nothing moves.
    fn collect_minor_rooted(&mut self, roots: &[Value]) -> bool {
        let slots = self.rooted.slots.get_mut();
        slots.retain(|w| w.strong_count() > 0);
        let mut all = roots.to_vec();
        all.extend(slots.iter().filter_map(Weak::upgrade).map(|s| Value(s.load(Ordering::Relaxed))));
        self.collect_minor(&all)
    }
    fn collect_rooted(&mut self, roots: &mut [Value], until_key: bool) -> bool {
        let live: Vec<Arc<AtomicU64>> = {
            let slots = self.rooted.slots.get_mut();
            slots.retain(|w| w.strong_count() > 0);
            slots.iter().filter_map(Weak::upgrade).collect()
        };
        if live.is_empty() {
            return self.collect_twinned(roots, until_key);
        }
        let mut all = roots.to_vec();
        all.extend(live.iter().map(|s| Value(s.load(Ordering::Relaxed))));
        if !self.collect_twinned(&mut all, until_key) {
            return false;
        }
        roots.copy_from_slice(&all[..roots.len()]);
        for (slot, value) in live.iter().zip(&all[roots.len()..]) {
            slot.store(value.0, Ordering::Relaxed);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use crate::{Form, Vm};
    use serde_json::json;

    #[test]
    fn form_object_constants_follow_compaction_and_release_roots() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        for _ in 0..64 {
            vm.make_lisp_string(b"garbage".to_vec(), true);
        }
        let value = vm.make_lisp_string(b"retained".to_vec(), true);
        let form = super::FormObject::new(&vm, value);
        let clone = form.clone();
        vm.collect_garbage();
        let moved = clone.value(&vm).unwrap();
        assert_ne!(moved, value, "fixture must actually move the object");
        assert_eq!(vm.source_string(moved).unwrap(), "retained");
        drop(form);
        vm.collect_garbage();
        assert_eq!(vm.source_string(clone.value(&vm).unwrap()).unwrap(), "retained");
        drop(clone);
        vm.collect_garbage();
        assert!(vm.rooted.slots.borrow().is_empty());
    }

    /// A host whose key press shows from the Nth look on.
    struct KeyAfter(usize);
    impl crate::HostInput for KeyAfter {
        fn input_pending(&mut self) -> bool { false }
        fn key_pending(&mut self) -> bool {
            self.0 = self.0.saturating_sub(1);
            self.0 == 0
        }
        fn redisplay(&mut self, _: crate::HostFrame) -> std::result::Result<Vec<crate::WindowEnd>, String> { Ok(vec![]) }
        fn next_event(&mut self, _: Option<std::time::Duration>) -> std::result::Result<crate::HostEvent, String> {
            Err("no events".into())
        }
    }

    /// A host that panics at its Nth look for a key.
    struct PanicAfter(usize);
    impl crate::HostInput for PanicAfter {
        fn input_pending(&mut self) -> bool { false }
        fn key_pending(&mut self) -> bool {
            self.0 = self.0.saturating_sub(1);
            assert!(self.0 > 0, "the host failed");
            false
        }
        fn redisplay(&mut self, _: crate::HostFrame) -> std::result::Result<Vec<crate::WindowEnd>, String> { Ok(vec![]) }
        fn next_event(&mut self, _: Option<std::time::Duration>) -> std::result::Result<crate::HostEvent, String> {
            Err("no events".into())
        }
    }

    /// A panic part way through a mark leaves no marks: the next mark would
    /// stop at the entries the first reached, and sweep what they hold.
    #[test]
    fn an_unwinding_mark_leaves_no_marks_behind() {
        let mut vm = Vm::new();
        // On one thread, which does all the looking the fixture counts.
        vm.set_gc_threads(1);
        vm.eval_source_raw("(defvar kept nil) (let ((i 0)) (while (< i 300000) (setq kept (cons i kept)) (setq i (1+ i))))").unwrap();
        vm.collect_garbage();
        vm.set_host_input(Some(Box::new(PanicAfter(3))));
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| vm.collect_garbage_until_key()));
        assert!(unwound.is_err(), "the fixture panics part way through");
        assert!(vm.has_host_input(), "the host is back after the panic");
        vm.set_host_input(None);
        vm.collect_garbage();
        vm.eval_source_raw("(let ((i 0)) (while (< i 300000) (cons i nil) (setq i (1+ i))))").unwrap();
        vm.collect_garbage();
        assert_eq!(vm.eval_source_raw("(apply '+ kept)").unwrap().as_integer().unwrap(), 300_000 * 299_999 / 2);
    }

    /// A long vector of immediates pushes nothing to trace, and still counts
    /// as work: the key is looked for all the way through it.
    #[test]
    fn a_long_vector_is_no_blind_stretch_for_a_key_press() {
        let mut vm = Vm::new();
        // On one thread, which does all the work and so all the looking.
        vm.set_gc_threads(1);
        vm.eval_source_raw("(defvar kept (make-vector 4000000 0))").unwrap();
        vm.set_host_input(Some(Box::new(KeyAfter(100))));
        assert!(!vm.collect_garbage_until_key(), "the hundredth look came before the end");
        vm.set_host_input(None);
    }

    /// A full collection a key press abandons has consumed nothing: the
    /// records of what was stored since the last collection stand, and the
    /// minor after it reads them all.
    #[test]
    fn an_abandoned_collection_leaves_a_minor_its_records() {
        let stored = || {
            let mut vm = Vm::new();
            vm.install_lisp_prelude().unwrap();
            vm.set_gc_threads(1);
            vm.set_gc_verify(true);
            vm.eval_source_raw("(setq left-list (list 1 2) left-symbol nil left-chars (make-char-table 'left) left-buffer (get-buffer-create \"left\"))
              (aset left-chars ?a 0) (set-buffer left-buffer) (insert \"hello world\")").unwrap();
            vm.collect(&mut []);
            vm.eval_source_raw("(setcar left-list (list 1)) (setq left-symbol (list 2)) (aset left-chars ?a (list 3))
              (set-buffer left-buffer) (put-text-property 1 4 'left (list 4)) (fset 'left-function #'(lambda () '(5)))").unwrap();
            vm
        };
        // How often a collection of this heap looks for a key, on a twin of it.
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut twin = stored();
        twin.set_host_input(Some(Box::new(Looks(count.clone()))));
        assert!(twin.collect_garbage_until_key(), "no key: it collects");
        // The last look that still ends it comes after the whole mark:
        // every record has been visited by then. (Later looks are the
        // record's, once the collection is over.)
        let abandoned = (1..=count.get()).rev().find_map(|look| {
            let mut vm = stored();
            vm.set_host_input(Some(Box::new(KeyAfter(look))));
            let ended = !vm.collect_garbage_until_key();
            vm.set_host_input(None);
            ended.then_some(vm)
        });
        let mut vm = abandoned.expect("a key at some look ends the full collection");
        assert!(vm.collect_minor(&[]));
        let kept = vm.eval_source_raw("(progn (set-buffer left-buffer) (equal (list (car left-list) left-symbol (aref left-chars ?a) (get-text-property 2 'left) (left-function)) '((1) (2) (3) (4) (5))))").unwrap();
        assert_eq!(kept, crate::Value::TRUE, "what was stored before the abandoned collection survives the minor");
    }

    /// A collection a key press abandoned is no collection: the report
    /// stays the last completed one's.
    #[test]
    fn an_abandoned_collection_keeps_the_last_report() {
        let mut vm = Vm::new();
        let mut kept = [vm.alloc_cons(crate::Value::NIL, crate::Value::NIL)];
        vm.collect(&mut kept);
        let before = vm.gc.times.entries;
        assert_ne!(before, [0; 4], "a report");
        vm.set_host_input(Some(Box::new(KeyAfter(1))));
        assert!(!vm.collect_garbage_until_key());
        assert_eq!(vm.gc.times.entries, before);
        vm.set_host_input(None);
    }

    /// An idle collection gives way to a key press that arrives while it
    /// marks, in a small heap and a large one: nothing is collected, counted
    /// or moved, and a later collection collects as ever.
    #[test]
    fn an_idle_collection_gives_way_to_a_key_press() {
        let _alone = crate::gc_mark::test::alone();
        let abandoned = |vm: &mut Vm, looks| {
            vm.set_host_input(Some(Box::new(KeyAfter(looks))));
            let (objects, collections) = (vm.heap_objects(), vm.heap_stats().collections);
            assert!(!vm.collect_garbage_until_key(), "collected with a key press queued");
            assert_eq!((vm.heap_objects(), vm.heap_stats().collections), (objects, collections), "an abandoned collection changed the heap");
            vm.set_host_input(None);
        };
        for threads in [1, 4] {
            let mut vm = Vm::new();
            vm.set_gc_stress(0);
            vm.set_gc_threads(threads);
            vm.eval_source_raw("(dotimes (_ 2000) (cons 1 2))").unwrap();
            abandoned(&mut vm, 1);
            // Live values a collection must keep through an abandoned one.
            let kept = vm.eval_source("(setq kept (make-list 100000 (list 1 2)))").unwrap().root();
            vm.eval_source_raw("(dotimes (_ 20000) (cons 1 2))").unwrap();
            abandoned(&mut vm, 1);
            let objects = vm.heap_objects();
            assert!(vm.collect_garbage_until_key(), "no key, no collection");
            assert!(vm.heap_objects() < objects, "garbage stayed");
            assert_eq!(kept.get(&vm).unwrap().display().unwrap().len(), "(".len() + 100_000 * "(1 2) ".len());
            assert_eq!(vm.eval_source("(list (romacs--collect-idle) (length kept))").unwrap().display().unwrap(), "(t 100000)");
        }
    }

    /// Each collection leaves one record, and a full log only counts.
    #[test]
    fn collections_leave_records_for_the_usage_log() {
        let mut vm = Vm::new();
        vm.set_gc_stress(0);
        let take = |vm: &mut Vm| {
            let taken = vm.take_collections();
            vm.display(taken).unwrap().split_whitespace().map(str::to_owned).collect::<Vec<_>>().join(" ")
        };
        take(&mut vm);
        // Durations, times and sizes vary: only the record's shape is compared.
        let shape = |text: String| {
            let words: Vec<&str> = text.split(' ').collect();
            let [dropped, kind, _ms, met, command, _at, _objects, _bytes, _late] = words[..] else { panic!("{text}") };
            format!("{dropped} {kind} MS {met} {command} T OBJECTS BYTES LATE))")
        };
        vm.collect_garbage();
        assert_eq!(shape(take(&mut vm)), "(0 (explicit MS nil nil T OBJECTS BYTES LATE))");
        vm.set_host_input(Some(Box::new(KeyAfter(usize::MAX))));
        assert!(vm.collect_garbage_until_key());
        assert_eq!(shape(take(&mut vm)), "(0 (idle MS nil nil T OBJECTS BYTES LATE))");
        // The key arrives after the last point the collection gives way.
        vm.set_host_input(Some(Box::new(KeyAfter(2))));
        assert!(vm.collect_garbage_until_key());
        assert_eq!(shape(take(&mut vm)), "(0 (idle MS key nil T OBJECTS BYTES LATE))");
        vm.set_host_input(None);
        vm.eval_source_raw("(setq real-this-command 'forward-char)").unwrap();
        take(&mut vm);
        vm.collect(&mut []);
        assert_eq!(shape(take(&mut vm)), r#"(0 (automatic MS command "forward-char" T OBJECTS BYTES LATE))"#);
        // The loop's tail has cleared the running command.
        vm.eval_source_raw("(setq real-this-command nil real-last-command 'next-line)").unwrap();
        take(&mut vm);
        vm.collect(&mut []);
        assert_eq!(shape(take(&mut vm)), r#"(0 (automatic MS command "next-line" T OBJECTS BYTES LATE))"#);
        // Idle again: the command has ended, whatever the variable holds.
        vm.idle_since = Some(crate::host::monotonic());
        vm.set_host_input(Some(Box::new(KeyAfter(usize::MAX))));
        vm.collect(&mut []);
        assert_eq!(shape(take(&mut vm)), "(0 (automatic MS nil nil T OBJECTS BYTES LATE))");
        vm.set_host_input(None);
        for _ in 0..crate::gc::COLLECTION_RECORDS + 44 {
            vm.collect(&mut []);
        }
        let taken = take(&mut vm);
        assert!(taken.starts_with("(44 (automatic"), "{}", &taken[..40]);
        assert_eq!(taken.matches("automatic").count(), crate::gc::COLLECTION_RECORDS);
        assert_eq!(take(&mut vm), "(0)", "taken means emptied");
    }

    /// A host that counts its looks for a key press and never has one.
    // CELL(Plain)
    struct Looks(std::rc::Rc<std::cell::Cell<usize>>);
    impl crate::HostInput for Looks {
        fn input_pending(&mut self) -> bool { false }
        fn key_pending(&mut self) -> bool {
            self.0.set(self.0.get() + 1);
            false
        }
        fn redisplay(&mut self, _: crate::HostFrame) -> std::result::Result<Vec<crate::WindowEnd>, String> { Ok(vec![]) }
        fn next_event(&mut self, _: Option<std::time::Duration>) -> std::result::Result<crate::HostEvent, String> {
            Err("no events".into())
        }
    }

    /// A key press at an idle collection's last look, after its mark found
    /// a finalizer unreachable, leaves the finalizer where it was: only a
    /// collection that finishes queues it to run.
    #[test]
    fn an_abandoned_collection_dooms_no_finalizer() {
        let made = || {
            let mut vm = Vm::new();
            vm.set_gc_stress(0);
            // On one thread, where the looks can be counted.
            vm.set_gc_threads(1);
            vm.eval_source_raw("(progn (make-finalizer (lambda () nil)) nil)").unwrap();
            vm
        };
        // The looks a collection of this heap takes: the record's is the
        // last, and the one before it follows the mark.
        let looks = {
            let mut vm = made();
            let seen = std::rc::Rc::new(std::cell::Cell::new(0));
            vm.set_host_input(Some(Box::new(Looks(seen.clone()))));
            assert!(vm.collect_garbage_until_key());
            assert_eq!(vm.doomed_finalizers.len(), 1, "the fixture's finalizer is unreachable");
            seen.get() - 1
        };
        let mut vm = made();
        vm.set_host_input(Some(Box::new(KeyAfter(looks))));
        assert!(!vm.collect_garbage_until_key());
        assert_eq!((vm.finalizers.len(), vm.doomed_finalizers.len()), (1, 0), "an abandoned collection doomed a finalizer");
        vm.set_host_input(None);
        assert!(vm.collect_garbage_until_key());
        assert_eq!((vm.finalizers.len(), vm.doomed_finalizers.len()), (0, 1));
    }

    #[test]
    fn dropped_rooted_slots_are_bounded_without_collection() {
        let mut vm = Vm::new();
        // Counts collections, so no forced ones (`ROMACS_GC_STRESS`).
        vm.set_gc_stress(0);
        vm.set_collection_floor(usize::MAX);
        let before = vm.heap_stats().collections;
        for _ in 0..10_000 {
            drop(vm.eval_source("nil").unwrap().root());
        }
        assert_eq!(
            vm.heap_stats().collections,
            before,
            "fixture must not collect"
        );
        let slots = vm.rooted.slots.borrow().len();
        assert!(
            slots <= 128,
            "dropped Rooted slots retained without collection: {slots}"
        );
    }

    // Moved from tests/executor.rs: the public API can no longer carry one
    // VM's object into another (`Rooted::get` refuses), so the entry
    // validation behind it is exercised here with raw values.
    #[test]
    fn foreign_arena_reference_cannot_bypass_entry_validation() {
        let mut owner = Vm::new();
        let f = owner
            .compile(&Form::from_json(json!(["lambda", [], 42])).unwrap())
            .unwrap();
        let closure = owner.execute_raw(f).unwrap();
        for args in [
            json!(["funcall", "foreign"]),
            json!(["funcall", "foreign", 1, 2, 3]),
        ] {
            let mut other = Vm::new();
            other.declare_special_raw("foreign", closure);
            let f = other.compile(&Form::from_json(args).unwrap()).unwrap();
            assert!(
                other
                    .execute_raw(f)
                    .unwrap_err()
                    .contains("invalid closure")
            );
        }
    }
}

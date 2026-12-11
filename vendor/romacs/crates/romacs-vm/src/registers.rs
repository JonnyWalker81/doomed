//! The register files and their one owner (lisp-speed.md §13.3, §13.6 I6):
//! the running engine's, those set aside beneath nested runs, and the file
//! natives borrow for their arguments. Engines and their frames hold raw
//! pointers into these allocations, so nothing outside this module can
//! reallocate, drop or swap one: the fields are private, there is no
//! `Default`, and the current file is reached only as a slice (`Deref`),
//! whose shape cannot change. Every allocation change is a method here.
//!
//! What a file may hold, and the trade it makes. An engine's exit does not
//! clear what its run wrote (`leave`): that would cost every call from Rust
//! in proportion to how deep its callee went, which a Lisp call's return
//! does not pay. The file goes back with how far it was written
//! (`threaded::Program::dirty`, NIL above it); the next run on it clears
//! only its own entry window and counts the rest as written
//! (`stack_used`); every collection clears, before it marks or moves, each
//! idle file up to its extent and each running file above its traced top.
//! So no stale slot above a traced top is traced as a root or survives a
//! move. What a collection may still keep alive is a value of an earlier
//! run in a slot of a live frame, below the traced top, that its own run
//! has not written yet: such a slot is a root, traced and forwarded, and
//! keeps alive all its value reaches (a list head keeps the whole list), at
//! every collection while that frame lives, a long run's (a wait loop's)
//! included; a weak entry or finalizer of it waits as long. The slots are
//! bounded by the live frames' sizes, not what they reach. One run already
//! has this retention, where a returned call's slots lie under the next
//! frame's unwritten ones; across runs the value is an earlier command's
//! (`threaded::request_tests`,
//! `a_collection_frees_what_an_earlier_call_from_rust_left`).
use crate::Value;
use std::ops::{Deref, DerefMut};

/// A new register file's slots.
pub(crate) const FILE_START: usize = 4096;
/// A file longer than this is cut back to `FILE_START` when its engine ends.
pub(crate) const SPARE_CAP: usize = 131_072;

#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct Registers {
    /// The running engine's file, or the kernel's while a native borrows it;
    /// empty outside any engine.
    current: Vec<Value>,
    /// Files of engines suspended across a nested run, traced and forwarded
    /// in place: their frames keep raw pointers into them.
    suspended: Vec<Vec<Value>>,
    /// The file natives borrow for their arguments, reused across calls
    /// (`enter_kernel`): empty between them.
    kernel: Vec<Value>,
}

impl Deref for Registers {
    type Target = [Value];
    #[inline]
    fn deref(&self) -> &[Value] {
        &self.current
    }
}
impl DerefMut for Registers {
    #[inline]
    fn deref_mut(&mut self) -> &mut [Value] {
        &mut self.current
    }
}

impl Registers {
    /// No file at all. Only `Vm::new` makes one, and the engine's modules may
    /// not (`tools/lib/smells.py`, `vm_replacements`): a second owner would
    /// let safe code swap a running engine's file away.
    pub(crate) const fn new() -> Self {
        Registers { current: Vec::new(), suspended: Vec::new(), kernel: Vec::new() }
    }
    /// The current file's base, for the frames' raw pointers: the `Vec`'s
    /// own, which materializes no reference to the slots, so a pointer taken
    /// here stays valid across later borrows of the file (`Vec::as_mut_ptr`).
    /// The slice's method, which `Deref` would otherwise reach, borrows the
    /// whole file mutably and would end every pointer taken before it.
    #[inline]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut Value {
        self.current.as_mut_ptr()
    }
    /// The current file's base, as `as_mut_ptr`, for offsets.
    #[inline]
    pub(crate) fn as_ptr(&self) -> *const Value {
        self.current.as_ptr()
    }
    /// How many files are set aside beneath the current one.
    #[inline]
    pub(crate) fn depth(&self) -> usize {
        self.suspended.len()
    }
    /// No engine runs and none is set aside.
    #[inline]
    pub(crate) fn at_rest(&self) -> bool {
        self.current.is_empty() && self.suspended.is_empty()
    }
    /// File I, in file order: the suspended ones, then the current one.
    #[inline]
    pub(crate) fn file(&self, i: usize) -> &[Value] {
        self.suspended.get(i).unwrap_or(&self.current)
    }
    /// File I, writable in place.
    #[inline]
    pub(crate) fn file_mut(&mut self, i: usize) -> &mut [Value] {
        self.suspended.get_mut(i).unwrap_or(&mut self.current)
    }
    /// Every file, in file order.
    pub(crate) fn files(&self) -> impl Iterator<Item = &[Value]> {
        self.suspended.iter().chain(std::iter::once(&self.current)).map(Vec::as_slice)
    }
    /// Every file, writable in place.
    pub(crate) fn files_mut(&mut self) -> impl Iterator<Item = &mut [Value]> {
        self.suspended.iter_mut().chain(std::iter::once(&mut self.current)).map(Vec::as_mut_slice)
    }
    /// Set the current file aside, still traced, its allocation unmoved for
    /// the frames' raw pointers: an engine's for a nested run, or for a
    /// storage kernel's.
    #[inline]
    pub(crate) fn suspend(&mut self) {
        let file = std::mem::take(&mut self.current);
        self.suspended.push(file);
    }
    /// Take back the file `suspend` set aside. The nested run has returned
    /// its own: overwriting a file would free its engine's.
    #[inline]
    pub(crate) fn resume(&mut self) {
        assert!(self.current.is_empty(), "a nested run returned its registers");
        self.current = self.suspended.pop().expect("a suspended register stack");
    }
    /// Make ARGS the current file's first slots, in the reused kernel file,
    /// with the current one set aside beneath it (`leave_kernel` undoes it).
    #[inline]
    pub(crate) fn enter_kernel(&mut self, args: &[Value]) {
        self.suspend();
        self.current = std::mem::take(&mut self.kernel);
        self.current.clear();
        self.current.extend_from_slice(args);
    }
    /// Return the kernel file, emptied: untraced between calls, nothing it
    /// held may stay in it.
    #[inline]
    pub(crate) fn leave_kernel(&mut self) {
        self.current.clear();
        self.kernel = std::mem::take(&mut self.current);
        self.resume();
    }
    /// An engine's entry: FILE (a spare, or empty) becomes the current file,
    /// at least SIZE slots, ARGS in its first ones. Past them it holds NIL,
    /// or what the file's last run left below its dirty extent
    /// (`threaded::Program`): the entry clears that up to CLEAR (its own
    /// window, or the extent if lower); its frames overwrite the rest, or a
    /// collection clears it (the engine's `stack_used` covers it).
    /// The current file must be empty, as its caller set it aside: taking a
    /// file over it would free a running engine's.
    #[inline]
    pub(crate) fn enter(&mut self, file: Vec<Value>, size: usize, args: &[Value], clear: usize) {
        assert!(self.current.is_empty(), "a nested run's caller set its registers aside");
        self.current = file;
        // Growth is NIL; what a spare's last run left is the entry's to clear.
        if self.current.len() < size.max(FILE_START) {
            self.current.resize(size.max(FILE_START), Value::NIL);
        }
        self.current[..args.len()].copy_from_slice(args);
        if clear > args.len() {
            self.current[args.len()..clear].fill(Value::NIL);
        }
    }
    /// An engine's end: give its file back for the next run, with how many
    /// of its first slots may still hold what it wrote (USED; NIL above):
    /// the next run overwrites them or a collection clears them
    /// (`threaded::Program::clear_registers`), not this exit, whose cost
    /// would grow with how deep the run went. A file a deep run grew is
    /// kept, up to a cap; past it, cut back, not dropped: an empty file
    /// means "no program" to the spares.
    #[inline]
    pub(crate) fn leave(&mut self, used: usize) -> (Vec<Value>, usize) {
        let mut used = used.min(self.current.len());
        if self.current.len() > SPARE_CAP {
            self.current.truncate(FILE_START);
            self.current.shrink_to_fit();
            used = used.min(FILE_START);
        }
        (std::mem::take(&mut self.current), used)
    }
    /// Grow the current file to SIZE slots, NIL-filled. It may move: every
    /// pointer into it must be rebased (`threaded::grow_registers`).
    pub(crate) fn grow(&mut self, size: usize) {
        self.current.resize(size, Value::NIL);
    }
    /// Outside any engine, after a caught panic: every file but the kernel's
    /// is dropped with the engines that pointed into them.
    pub(crate) fn reset(&mut self) {
        self.suspended.clear();
        self.current = Vec::new();
    }
    /// The current file as a `Vec`, for tests that stage arguments by hand.
    #[cfg(test)]
    pub(crate) fn test_vec(&mut self) -> &mut Vec<Value> {
        &mut self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "a nested run returned its registers")]
    fn resuming_over_a_live_file_panics() {
        let mut registers = Registers::new();
        registers.suspend();
        registers.test_vec().push(Value::NIL);
        registers.resume();
    }

    #[test]
    #[should_panic(expected = "a nested run's caller set its registers aside")]
    fn entering_over_a_live_file_panics() {
        let mut registers = Registers::new();
        registers.test_vec().push(Value::NIL);
        registers.enter(Vec::new(), 1, &[], 0);
    }

    /// A set-aside file keeps its allocation beneath a kernel's and a nested
    /// engine's, and comes back in file order.
    #[test]
    fn a_suspended_file_stays_where_it_is() {
        let mut registers = Registers::new();
        registers.enter(Vec::new(), 1, &[Value::TRUE], 0);
        let base = registers.as_ptr();
        assert_eq!(registers.len(), FILE_START);
        registers.enter_kernel(&[Value::NIL, Value::TRUE]);
        assert_eq!((registers.depth(), &registers[..]), (1, &[Value::NIL, Value::TRUE][..]));
        assert_eq!(registers.file(0).as_ptr(), base);
        registers.leave_kernel();
        registers.suspend();
        registers.enter(Vec::new(), 1, &[], 0);
        assert_eq!(registers.files().map(<[Value]>::as_ptr).next(), Some(base));
        let (spare, dirty) = registers.leave(0);
        assert_eq!((spare.len(), dirty), (FILE_START, 0));
        registers.resume();
        assert_eq!((registers.as_ptr(), registers[0]), (base, Value::TRUE));
        // What the run wrote stays, below the extent it reports, for the next
        // run or a collection to clear.
        let (file, dirty) = registers.leave(1);
        assert_eq!((dirty, file[0]), (1, Value::TRUE));
        assert!(file[1..].iter().all(|&v| v == Value::NIL) && registers.at_rest());
    }
}

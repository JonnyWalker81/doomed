//! The audited core of the threaded engine (lisp-speed.md §13.6): every
//! `unsafe` the typed handlers (`threaded_hot.rs`, which forbids it) rely
//! on, behind capabilities they cannot forge, keep or mix.
//!
//! The trusted base is this module, `threaded_code.rs` (validation),
//! `registers.rs` (the files' one owner) and `threaded.rs` (lowering, and
//! the legacy handlers, `unsafe fn`s with their own contracts). The typed
//! handlers' bodies are not trusted: whatever safe code they hold, they
//! reach the engine only through what `Hot`, `Regs`, `Pc` and `Next` offer
//! here. Each site names the invariant it rests on:
//!
//! - I1, the file: `WINDOW` (256) initialised slots lie above every window
//!   (`frame_room`), so a 257-slot view from the base of a frame one register
//!   wide or more stays in its file. The file moves only by growth, and
//!   `Registers` alone changes its allocation (I6), neither reachable
//!   through `Hot`.
//! - I2 and I5, windows: a view borrows its `Regs` and the `Hot` exclusively,
//!   so nothing else reads or writes the file while it lives.
//! - I3, validated code: a `Code` is made only by `threaded_code.rs`, which
//!   holds every register operand inside its frame, one register wide or
//!   more, and every branch inside the code, ends it with `terminator`, whose
//!   handler is here, and installs every typed handler itself, from the
//!   operation it checked. A handler's `Pc` offers only the operands its kind
//!   names (`Bytes`, `Wides`, `Kernel`, `Branch`, `Map`, `Vars`, `Prim`,
//!   `Closure`, `Direct`), and validation writes each of those from that
//!   operation: registers of the frame, an argument window inside the frame,
//!   a validated closure site, a symbol slot (an index the VM's safe code
//!   checks), and for a `Kernel` or `Direct` the fallback or kernel it runs.
//! - I4, instruction pointers: a `Pc` points into a `Code` that outlives the
//!   handler holding it: code is replaced or cleared only while no engine
//!   runs it (`Program::retire_code`, `lower_function`), and `Hot` reaches
//!   no code.
//! - I7, one run: `Hot`, `Regs`, `Pc`, `Wide` and `Next` carry one
//!   invariant brand `'f`, which `enter` picks for each handler call; a body
//!   is generic over it, so it can neither keep a capability past its call
//!   (none is `'static`) nor pair two calls' capabilities.
use super::{
    bind_step, cold_dispatch_step, cold_lent, direct_generic, fail, float_op, global_now, lend,
    make_closure_at, nconc2_value, next, point_op, poll_resume, pop_fast_frame, pop_slow_frame,
    quiet_insert, ret_needs_slow, ret_slow, safe_half, sequence_read_value, set_global_now,
    slot_version_matches, through_op, type_pred, unbind_step, Eng, Engine, Handler, Inst, Value,
};
use std::marker::PhantomData;

/// One handler call's brand (I7): invariant in `'f`.
type Brand<'f> = PhantomData<fn(&'f ()) -> &'f ()>;

/// The engine as a typed handler sees it: its budget, non-collecting heap
/// reads, writes, and allocations, and nothing that frees or moves a register
/// file or code, or collects (I1, I4).
pub(super) struct Hot<'f, 'x, 'a> {
    e: Eng<'x, 'a>,
    _f: Brand<'f>,
}

/// The running frame's registers: one per engine, moved along dispatch, made
/// only here, and not `Copy`, so none outlives the handler it was given to.
#[repr(transparent)]
pub(super) struct Regs<'f>(*mut Value, Brand<'f>);

/// The running instruction, of a typed handler of kind K. Operands are read
/// by value, so no reference into the code outlives a read, and a collection
/// may rewrite the code's Values.
#[repr(transparent)]
pub(super) struct Pc<'f, K>(*const Inst, Brand<'f>, PhantomData<K>);
impl<K> Clone for Pc<'_, K> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<K> Copy for Pc<'_, K> {}

/// A handler whose two byte operands are registers of its frame.
pub(super) enum Bytes {}
/// A handler whose two wide operands are registers of its frame.
pub(super) enum Wides {}
/// A sealed kernel call's fast path: its result and first argument as byte
/// registers, and the kernel's general path behind `legacy`.
pub(super) enum Kernel {}
/// A jump: no operand but its branch.
pub(super) enum Branch {}
/// `romacs--map-list`'s ops: the cursor's three registers (argument, tail,
/// count) and the branch, and for `MapCall` its call behind `invoke`.
pub(super) enum Map {}
/// A late binding's or a capture cell's op: its two registers as wide
/// operands, the symbol slot it names (an index, not a register), and its
/// general path behind `slow`.
pub(super) enum Vars {}
/// A primitive kernel's op (wide `Op::Sealed`, `Op::Direct`'s specialized
/// kernel, or a `Kernel`'s fallback): its destination, argument window
/// (`arg`), count (`argc`), and its general path behind `sealed`.
pub(super) enum Prim {}
/// `Op::Closure`: its destination register, inner function id, and capture
/// site index.
pub(super) enum Closure {}
/// `Op::Direct` with a specialized kernel: its symbol slot, cell version,
/// kernel behind `invoke_direct`, and redefinition miss behind `direct_miss`.
pub(super) enum Direct {}
/// `Op::Call` (and `Op::MapCall`'s turn): callee register `b`, argument window `c..c+d`.
pub(super) enum Call {}
/// Cold ops (`Catch`, `Condition`, `Protect`, `LeaveProtect`, `ResumeExit`,
/// `PopHandlers`, `Define`, `DefineMacro`) and the slow path of `Vars` ops.
pub(super) enum Cold {}

/// Proof that an engine step already left an error or escape pending.
pub(super) struct Stopped(());
/// Outcome of an in-place dynamic binding step (`bind_step`, `unbind_step`).
pub(super) enum Step {
    Done,
    Slow,
    Stop(Stopped),
}
/// A numeric kernel's non-fixnum fallback selector.
#[derive(Clone, Copy)]
pub(super) enum FloatOp {
    Add, Sub, Mul, Div, Less, Greater, LessEqual, GreaterEqual, Equal,
}
impl FloatOp {
    fn handler(self) -> Handler {
        match self {
            Self::Add => t_not_fixnums_add,
            Self::Sub => t_not_fixnums_sub,
            Self::Mul => t_not_fixnums_mul,
            Self::Div => t_not_fixnums_div,
            Self::Less => t_not_fixnums_less,
            Self::Greater => t_not_fixnums_greater,
            Self::LessEqual => t_not_fixnums_less_equal,
            Self::GreaterEqual => t_not_fixnums_greater_equal,
            Self::Equal => t_not_fixnums_equal,
        }
    }
}
/// A pure VM read kernel selector (`through_op`).
#[derive(Clone, Copy)]
pub(super) enum ThroughOp {
    DeepEqual, Member, Get, Nthcdr, SymbolFunction, SymbolValue, MatchBeginning, MatchEnd,
}
/// An in-place point/buffer read or motion selector (`point_reads`).
#[derive(Clone, Copy)]
pub(super) enum PointOp {
    CurrentBuffer, Point, PointMin, PointMax, BufferSize, GotoChar, CharAfter, CharBefore,
    FollowingChar, PrecedingChar, Bobp, Eobp, Bolp, Eolp, ForwardChar, BackwardChar,
}
/// A heap-object type predicate selector (`type_pred`).
#[derive(Clone, Copy)]
pub(super) enum TypePred {
    Integer, Number, String,
}
/// A list-traversal kernel selector (`traversal::op`).
#[derive(Clone, Copy)]
pub(super) enum TraversalOp {
    Car, Cdr, Memq, Assq, Nth, PlistGet,
}

/// A register operand of a frame wider than a byte, which validation
/// proved lies inside the frame: made only from a `Pc`'s operand.
#[derive(Clone, Copy)]
pub(super) struct Wide<'f>(usize, Brand<'f>);

/// Where an instruction goes. It can only be dispatched to, so a handler
/// takes one step at most and reads nothing through it.
#[repr(transparent)]
pub(super) struct Next<'f>(*const Inst, Brand<'f>);

impl Hot<'_, '_, '_> {
    /// Spend one unit of the engine's budget: whether it is gone, a poll due.
    #[inline]
    pub(super) fn spend(&mut self) -> bool {
        self.e.budget -= 1;
        self.e.budget < 0
    }
    /// Cons I's car and cdr, if the heap holds a cons at I.
    #[inline]
    pub(super) fn pair(&self, i: usize) -> Option<(Value, Value)> {
        self.e.vm.conses.get(i).copied()
    }
    /// The car and cdr of X, any cons, a mapped image's included; None for
    /// anything else.
    #[inline]
    pub(super) fn cons(&self, x: Value) -> Option<(Value, Value)> {
        super::traversal::pair(self.e.vm, x)
    }
    /// Whether SLOT's symbol is special now: a late binding of it is dynamic.
    #[inline]
    pub(super) fn special(&self, slot: usize) -> bool {
        self.e.vm.slot_is_special(slot)
    }
    /// Capture cell I's value, through its lexical pair if it has one.
    #[inline]
    pub(super) fn capture_cell(&self, i: usize) -> Value {
        self.e.vm.read_capture_cell(i)
    }
    /// Capture cell I's value when it has no lexical pair, which a read
    /// leaves to the general path.
    #[inline]
    pub(super) fn unpaired_cell(&self, i: usize) -> Option<Value> {
        self.e.vm.unpaired_cell(i)
    }
    /// Set capture cell I, and its lexical pair if it has one.
    #[inline]
    pub(super) fn set_capture_cell(&mut self, i: usize, value: Value) {
        self.e.vm.write_capture_cell(i, value);
    }
    /// Allocate a cons cell inline (for `list`).
    #[inline]
    pub(super) fn alloc_cons(&mut self, car: Value, cdr: Value) -> Value {
        self.e.vm.alloc_cons(car, cdr)
    }
    /// Allocate a cons cell out of line (for `cons`).
    #[inline]
    pub(super) fn alloc_cons_unflagged(&mut self, car: Value, cdr: Value) -> Value {
        self.e.vm.alloc_cons_unflagged(car, cdr)
    }
    /// Allocate a capture cell holding VALUE.
    #[inline]
    pub(super) fn alloc_cell(&mut self, value: Value) -> usize {
        self.e.vm.alloc_cell_unflagged(value)
    }
    /// Plain writable global store; false leaves the write to `slow`.
    #[inline]
    pub(super) fn set_global_now(&mut self, slot: usize, value: Value) -> bool {
        set_global_now(&mut self.e, slot, value)
    }
    /// Direct global or forwarded variable read; UNBOUND leaves the read to `slow`.
    #[inline]
    pub(super) fn global_now(&self, slot: usize) -> Value {
        global_now(self.e.vm, slot)
    }
    /// Whether `Op::Return` must take the slow path (dynamic bindings, controls,
    /// profiler hooks, or a non-derived caller mark).
    #[inline]
    pub(super) fn ret_needs_slow(&self) -> bool {
        ret_needs_slow(&self.e)
    }
    /// In-place dynamic bind when no watcher runs.
    #[inline]
    pub(super) fn bind_step(&mut self, slot: usize, value: Value) -> Step {
        match bind_step(&mut self.e, slot, value) {
            Some(true) => Step::Done,
            Some(false) => Step::Stop(Stopped(())),
            None => Step::Slow,
        }
    }
    /// In-place dynamic unbind when no watcher runs.
    #[inline]
    pub(super) fn unbind_step(&mut self, n: usize) -> Step {
        match unbind_step(&mut self.e, n) {
            Some(true) => Step::Done,
            Some(false) => Step::Stop(Stopped(())),
            None => Step::Slow,
        }
    }
    /// Whether SLOT's function-cell version still matches VERSION.
    #[inline]
    pub(super) fn slot_version_matches(&self, slot: usize, version: u64) -> bool {
        slot_version_matches(self.e.vm, slot, version)
    }
    /// Float arithmetic or comparison for a numeric kernel's non-fixnum case.
    #[inline]
    pub(super) fn float_kernel(&mut self, op: FloatOp, x: Value, y: Value) -> Value {
        float_op(self.e.vm, op, x, y)
    }
    /// Pure VM read kernel; UNBOUND falls back to `sealed`.
    #[inline]
    pub(super) fn through(&self, op: ThroughOp, x: Value, y: Value) -> Value {
        through_op(&self.e, op, x, y)
    }
    /// In-place `aset` on a private array, string, or char table.
    #[inline]
    pub(super) fn aset(&mut self, array: Value, index: Value, value: Value) -> bool {
        self.e.vm.aset_kernel(array, index, value)
    }
    /// Proper-list length; UNBOUND falls back to `sealed`.
    #[inline]
    pub(super) fn list_length(&self, x: Value) -> Value {
        self.e.vm.list_length_kernel(x)
    }
    /// Sequence length (`argc == 1`) or element read (`argc == 2`); UNBOUND on miss.
    #[inline]
    pub(super) fn sequence_read(&self, x: Value, y: Value, argc: usize) -> Value {
        sequence_read_value(self.e.vm, x, y, argc)
    }
    /// Quiet UTF-8 buffer insertion when it runs no Lisp.
    #[inline]
    pub(super) fn quiet_insert(&mut self, s: Value) -> Option<bool> {
        quiet_insert(self.e.vm, s)
    }
    /// In-place point/buffer read or motion; None falls back to `sealed`.
    #[inline]
    pub(super) fn point_read(&mut self, op: PointOp, x: Value) -> Option<Value> {
        point_op(self.e.vm, op, x)
    }
    /// Heap-object type predicate (bignum, float, string).
    #[inline]
    pub(super) fn type_pred(&self, pred: TypePred, x: Value) -> bool {
        type_pred(self.e.vm, pred, x)
    }
    /// `car-safe` or `cdr-safe` of X; None falls back to `sealed`.
    #[inline]
    pub(super) fn safe_half(&self, x: Value, cdr: bool) -> Option<Value> {
        safe_half(self.e.vm, x, cdr)
    }
    /// In-place two-argument `nconc` on a private list; UNBOUND on miss.
    #[inline]
    pub(super) fn nconc2(&mut self, list: Value, tail: Value) -> Value {
        nconc2_value(self.e.vm, list, tail)
    }
    /// `Vm::sympos_eq`, which stays out of line (cold).
    #[inline]
    pub(super) fn sympos_eq(&self, x: Value, y: Value) -> bool { self.e.vm.sympos_eq(x, y) }
    /// `Vm::positioned_symbolp`, which stays out of line (cold).
    #[inline]
    pub(super) fn positioned_symbolp(&self, x: Value) -> bool { self.e.vm.positioned_symbolp(x) }
    /// List-traversal kernel; UNBOUND falls back to `sealed`.
    #[inline]
    pub(super) fn traversal(&mut self, op: TraversalOp, x: Value, y: Value) -> Value {
        super::traversal::op(self.e.vm, op, x, y)
    }
    /// In-place `setcar` (0) or `setcdr` (1) on a private cons.
    #[inline]
    pub(super) fn set_half(&mut self, x: Value, field: usize, y: Value) -> bool {
        super::traversal::store_half(self.e.vm, x, field, y)
    }
    /// End the run with MESSAGE, as an error the driver unwinds.
    #[inline]
    pub(super) fn fail(mut self, message: &str) -> Value {
        fail(&mut self.e, message)
    }
}

impl<'f> Hot<'f, '_, '_> {
    /// Allocate a closure capturing from this call's frame R at SITE.
    #[inline]
    pub(super) fn make_closure(&mut self, r: &Regs<'f>, function: usize, site: usize) -> Value {
        make_closure_at(&mut self.e, r.0 as usize, function, site)
    }
    /// Run a cold or slow-path instruction step without suspending.
    #[inline]
    pub(super) fn cold_step(&mut self, pc: Pc<'f, Cold>) -> Step {
        match cold_dispatch_step(&mut self.e, pc.into_lend()) {
            Some(true) => Step::Done,
            Some(false) => Step::Stop(Stopped(())),
            None => Step::Slow,
        }
    }
}

impl<'f> Regs<'f> {
    /// The frame's base, the capability spent: what dispatch hands on.
    #[inline]
    fn into_raw(self) -> *mut Value {
        self.0
    }
    /// 257 slots from the frame's base: a byte operand and the register after
    /// it, a binary kernel's second argument. The view borrows the engine
    /// exclusively as well as this capability, so nothing that goes through
    /// the engine, a shared read of the file included, runs while it lives.
    #[inline]
    pub(super) fn window<'w>(&'w mut self, _hot: &'w mut Hot<'f, '_, '_>) -> &'w mut [Value; 257] {
        // UNSAFE(a frame is an offset into its engine's register file, which no reference type can name)
        // SAFETY: I3: a typed handler's operands are validated below its
        // frame's width, so the frame is one register wide or more, and I1
        // puts 256 initialised slots past it; I5 makes this the one reference
        // to them while it lives, and I7 makes this run's file its frame's.
        unsafe { &mut *self.0.cast::<[Value; 257]>() }
    }
    /// Register AT of a frame wider than a byte: what its `Wide` operand
    /// names, read or written through the slot. Borrows as `window` does.
    #[inline]
    pub(super) fn slot<'w>(&'w mut self, _hot: &'w mut Hot<'f, '_, '_>, at: Wide<'f>) -> &'w mut Value {
        // UNSAFE(a frame is an offset into its engine's register file, which no reference type can name)
        // SAFETY: I3: `code::validate` proved AT below the frame's width, and
        // I1 puts that width and 256 initialised slots past the base; I5
        // makes this the one reference to it while it lives, and I7 makes AT
        // an operand of this frame's code.
        unsafe { &mut *self.0.add(at.0) }
    }
}

impl<'f> Next<'f> {
    /// The instruction, the capability spent: what dispatch hands on.
    #[inline]
    fn into_raw(self) -> *const Inst {
        self.0
    }
    /// Hand a validated successor pointer into orchestration's `lend::Pc`,
    /// bounded by this handler call's brand `'f`.
    #[inline]
    fn into_lend(self) -> lend::LendPc<'f> {
        Pc::<'f, Branch>(self.0, self.1, PhantomData).into_lend()
    }
}

impl<'f, K> Pc<'f, K> {
    #[inline]
    fn inst(&self) -> &Inst {
        // UNSAFE(a Pc is dispatch's raw instruction pointer: a reference would tie each handler to its code's lifetime)
        // SAFETY: I3, I4 and I7: a Pc is made from an instruction of validated
        // code that outlives its handler's call, and this reference never
        // leaves this module.
        unsafe { &*self.0 }
    }
    /// A `Const`'s Value.
    #[inline]
    pub(super) fn value(self) -> Value {
        self.inst().value()
    }
    /// The cold half of this instruction (`inst::Cold`), off dispatch's path.
    #[inline]
    fn cold<'h>(self, hot: &'h Hot<'f, '_, '_>) -> &'h super::inst::Cold {
        hot.e.cold(self.inst().at(), self.0)
    }
    #[inline]
    fn step(self, distance: isize) -> Next<'f> {
        // UNSAFE(a branch is a pointer offset within validated code, as dispatch takes it)
        // SAFETY: I3: every instruction's branch distance lands in its code,
        // and 1 does too, as validated code ends in the terminator and no
        // typed handler is handed the terminator's Pc.
        Next(unsafe { self.0.offset(distance) }, PhantomData)
    }
    /// The following instruction.
    #[inline]
    pub(super) fn next(self) -> Next<'f> {
        self.step(1)
    }
    /// This instruction's branch target (`Inst::branch`).
    #[inline]
    pub(super) fn branch(self) -> Next<'f> {
        self.step(self.inst().branch() as isize)
    }
    /// Whether TO runs backward from here: a loop's poll.
    #[inline]
    pub(super) fn is_back(self, to: &Next<'f>) -> bool {
        to.0 <= self.0
    }
    /// Hand a validated instruction pointer into orchestration's `lend::Pc`,
    /// bounded by this handler call's brand `'f`.
    #[inline]
    fn into_lend(self) -> lend::LendPc<'f> {
        // UNSAFE(a validated Pc crosses from typed handlers into orchestration's lend::Pc)
        // SAFETY: I3, I4 and I7: `self.0` points to an instruction of live validated code
        // for this handler call's brand `'f`.
        unsafe { lend::LendPc::new(self.0) }
    }
}

impl Pc<'_, Bytes> {
    /// The byte operands, registers of the frame that validation found
    /// below 256 (`code::install_typed`).
    #[inline]
    pub(super) fn a(self) -> usize {
        (self.inst().a & 0xff) as usize
    }
    #[inline]
    pub(super) fn b(self) -> usize {
        (self.inst().b & 0xff) as usize
    }
}

impl Pc<'_, Kernel> {
    /// The result register and the first argument's, as bytes
    /// (`code::kernel_bytes`).
    #[inline]
    pub(super) fn a(self) -> usize {
        (self.inst().a & 0xff) as usize
    }
    #[inline]
    pub(super) fn d(self) -> usize {
        (self.inst().c() & 0xff) as usize
    }
}

impl<'f> Pc<'f, Map> {
    /// The cursor's registers, from the window validation held inside the
    /// frame (`Op::window`, `code::install_typed`).
    #[inline]
    pub(super) fn argument(self) -> Wide<'f> {
        Wide(self.inst().c() as usize, PhantomData)
    }
    #[inline]
    pub(super) fn tail(self) -> Wide<'f> {
        Wide(self.inst().c() as usize + 1, PhantomData)
    }
    #[inline]
    pub(super) fn count(self) -> Wide<'f> {
        Wide(self.inst().c() as usize + 2, PhantomData)
    }
    /// The register holding the function a turn calls.
    #[inline]
    pub(super) fn callee(self) -> Wide<'f> {
        Wide(self.inst().b as usize, PhantomData)
    }
}

impl<'f> Pc<'f, Vars> {
    /// The op's registers, which validation held inside the frame
    /// (`code::install_typed`), and the symbol slot it names.
    #[inline]
    pub(super) fn wide_a(self) -> Wide<'f> {
        Wide(self.inst().a as usize, PhantomData)
    }
    #[inline]
    pub(super) fn wide_b(self) -> Wide<'f> {
        Wide(self.inst().b as usize, PhantomData)
    }
    #[inline]
    pub(super) fn slot(self) -> usize {
        self.inst().c() as usize
    }
}

impl<'f> Pc<'f, Wides> {
    /// The full operands, registers of a frame wider than a byte (`Regs::slot`).
    #[inline]
    pub(super) fn wide_a(self) -> Wide<'f> {
        Wide(self.inst().a as usize, PhantomData)
    }
    #[inline]
    pub(super) fn wide_b(self) -> Wide<'f> {
        Wide(self.inst().b as usize, PhantomData)
    }
}

impl<'f> Pc<'f, Prim> {
    /// The result register validation held inside the frame (`code::install_typed`).
    #[inline]
    pub(super) fn dest(self) -> Wide<'f> {
        Wide(self.inst().a as usize, PhantomData)
    }
    /// The call's argument count (`c..c+argc` inside the frame).
    #[inline]
    pub(super) fn argc(self) -> usize {
        self.inst().d() as usize
    }
    /// Argument INDEX of the call's validated window, when INDEX < argc.
    #[inline]
    pub(super) fn arg(self, index: usize) -> Option<Wide<'f>> {
        (index < self.argc()).then(|| Wide(self.inst().c() as usize + index, PhantomData))
    }
}

impl<'f> Pc<'f, Closure> {
    /// The destination register, inner function id, and validated capture site.
    #[inline]
    pub(super) fn dest(self) -> Wide<'f> {
        Wide(self.inst().a as usize, PhantomData)
    }
    #[inline]
    pub(super) fn function(self) -> usize {
        self.inst().b as usize
    }
    #[inline]
    pub(super) fn site(self) -> usize {
        self.inst().c() as usize
    }
}

impl<'f> Pc<'f, Direct> {
    /// The called symbol slot.
    #[inline]
    pub(super) fn slot(self) -> usize {
        self.inst().b as usize
    }
    /// The function-cell version its kernel was chosen under (`Cold::version`).
    #[inline]
    pub(super) fn version(self, hot: &Hot<'f, '_, '_>) -> u64 {
        self.cold(hot).version
    }
}

impl<'f> Pc<'f, Call> {
    /// The callee register validation held inside the frame (`code::install_typed`).
    #[inline]
    pub(super) fn callee(self) -> Wide<'f> {
        Wide(self.inst().b as usize, PhantomData)
    }
}

/// HANDLER on the frame R and the instruction AT: every way out of a typed
/// handler is this one call.
#[inline]
fn call(handler: Handler, hot: Hot<'_, '_, '_>, r: Regs<'_>, at: *const Inst) -> Value {
    let r = r.into_raw();
    // UNSAFE(a Handler is an unsafe fn pointer: the threaded engine's calling convention)
    // SAFETY: I1, I3, I4, I7: R is the running frame, made only by `enter`,
    // and AT an instruction of its function's validated code (a `Pc`'s or a
    // `Next`'s of the same call), which is what every `Handler` requires.
    unsafe { handler(hot.e, r, at) }
}
/// Run TO in the same frame.
#[inline]
pub(super) fn go<'f>(hot: Hot<'f, '_, '_>, r: Regs<'f>, to: Next<'f>) -> Value {
    call(next, hot, r, to.into_raw())
}
/// Hand PC to the kernel this typed handler is the fast path of
/// (`Cold::kernel`): its other cases. Out of line, so the hot path's
/// dispatch does not merge with this one.
#[inline(never)]
#[cold]
pub(super) fn legacy<'f>(hot: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Kernel>) -> Value {
    let kernel = pc.cold(&hot).kernel;
    call(kernel, hot, r, pc.0)
}
/// A `MapCall`'s turn: TARGET, the function in its callee register, on
/// the one argument at its cursor, as `Op::Call` calls. Inlined: it is that
/// op's hot path.
#[inline]
pub(super) fn invoke<'f>(hot: Hot<'f, '_, '_>, _r: Regs<'f>, pc: Pc<'f, Map>, target: Value) -> Value {
    let start = pc.inst().c() as usize;
    super::invoke(hot.e, pc.into_lend(), target, start, 1)
}
/// Hand PC to the engine's general path (`t_cold`), which reads
/// its op, validated as every op is (I3). Out of line, as `legacy` is.
#[inline(never)]
#[cold]
pub(super) fn slow<'f>(hot: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    call(t_cold, hot, r, pc.0)
}
/// Hand PC to the primitive's general call (`t_sealed_call`).
#[inline(never)]
#[cold]
pub(super) fn sealed<'f>(hot: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    call(t_sealed_call, hot, r, pc.0)
}
/// Hand a cold op that requires a lend (variable watcher) to orchestration.
#[inline(never)]
#[cold]
pub(super) fn cold_lend<'f>(hot: Hot<'f, '_, '_>, pc: Pc<'f, Cold>) -> Value {
    cold_lent(hot.e, pc.into_lend())
}
/// Hand a return with bindings, controls, profiler, or native mark to `ret_slow`.
#[inline(never)]
#[cold]
pub(super) fn return_slow<'f>(hot: Hot<'f, '_, '_>, pc: Pc<'f, Wides>) -> Value {
    ret_slow(hot.e, pc.into_lend())
}
/// Pop a caller frame with POP (null at the top activation) and dispatch its return PC.
#[inline]
fn return_via(mut e: Eng<'_, '_>, value: Value, pop: fn(&mut Engine<'_>, Value) -> *const Inst) -> Value {
    let next_pc = pop(&mut e, value);
    if next_pc.is_null() {
        return value;
    }
    let regs = e.regs;
    // UNSAFE(returning to a caller frame: raw frame and instruction pointers, the threaded calling convention)
    // SAFETY: POP popped a validated caller `Frame`, stored VALUE in its
    // destination register, and updated `Engine::regs` to the caller's live frame.
    unsafe { next(e, regs, next_pc) }
}
/// Fast return: pop a derived caller frame, store VALUE, and dispatch its return PC.
#[inline]
pub(super) fn return_fast(hot: Hot<'_, '_, '_>, value: Value) -> Value {
    return_via(hot.e, value, pop_fast_frame)
}
/// Slow return: pop a caller frame after `ret_slow` checks, leave its activation, and dispatch.
#[inline]
pub(super) fn return_popped(e: Eng<'_, '_>, value: Value) -> Value {
    return_via(e, value, pop_slow_frame)
}
/// Dispatch `Op::Call` (or `Op::MapCall`'s turn) to TARGET.
#[inline]
pub(super) fn invoke_call<'f>(hot: Hot<'f, '_, '_>, _r: Regs<'f>, pc: Pc<'f, Call>, target: Value) -> Value {
    let i = pc.inst();
    super::invoke(hot.e, pc.into_lend(), target, i.c() as usize, i.d() as usize)
}
/// Dispatch `Op::Sealed`'s general primitive call.
#[inline]
pub(super) fn invoke_prim<'f>(hot: Hot<'f, '_, '_>, _r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let (start, argc, target) = (pc.inst().c() as usize, pc.inst().d() as usize, pc.cold(&hot).target);
    super::invoke(hot.e, pc.into_lend(), target, start, argc)
}
/// Dispatch an unspecialized `Op::Direct` call through its site entry cache.
#[inline]
pub(super) fn direct_call<'f>(hot: Hot<'f, '_, '_>, pc: Pc<'f, Direct>) -> Value {
    super::direct(hot.e, pc.into_lend())
}
/// Hand a wide numeric kernel's non-fixnum case to its float handler.
#[inline(never)]
#[cold]
pub(super) fn not_fixnums<'f>(hot: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Prim>, op: FloatOp) -> Value {
    call(op.handler(), hot, r, pc.0)
}
/// Hand a wide `car`/`cdr` miss (mapped cons or non-cons) to its general handler.
#[inline(never)]
#[cold]
pub(super) fn mapped_half<'f>(hot: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Prim>, cdr: bool) -> Value {
    call(if cdr { t_mapped_cdr } else { t_mapped_car }, hot, r, pc.0)
}
/// Hand a validated `Op::Direct` call to its specialized kernel (`Cold::kernel`).
#[inline]
pub(super) fn invoke_direct<'f>(hot: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Direct>) -> Value {
    let kernel = pc.cold(&hot).kernel;
    call(kernel, hot, r, pc.0)
}
/// Hand an invalidated `Op::Direct` call to `threaded::direct_generic`.
#[inline(never)]
#[cold]
pub(super) fn direct_miss<'f>(hot: Hot<'f, '_, '_>, _r: Regs<'f>, pc: Pc<'f, Direct>) -> Value {
    direct_generic(hot.e, pc.into_lend())
}
/// Stop the run after an engine step left an error or escape pending.
#[inline]
pub(super) fn stop(_: Hot<'_, '_, '_>, _: Stopped) -> Value {
    Value::UNBOUND
}
/// Poll, then run TO.
#[inline]
pub(super) fn poll<'f>(hot: Hot<'f, '_, '_>, _r: Regs<'f>, to: Next<'f>) -> Value {
    poll_resume(hot.e, to.into_lend())
}

/// A typed handler's body on what dispatch passed: its capabilities, under a
/// brand of this call alone (I7). BODY must be generic over the brand, so a
/// body that names `'static` or keeps a capability does not compile.
#[inline]
fn enter<'x, 'a, K, F>(e: Eng<'x, 'a>, r: *mut Value, pc: *const Inst, body: F) -> Value
where
    F: for<'f> FnOnce(Hot<'f, 'x, 'a>, Regs<'f>, Pc<'f, K>) -> Value,
{
    body(Hot { e, _f: PhantomData }, Regs(r, PhantomData), Pc(pc, PhantomData, PhantomData))
}

/// The handler of the instruction validated code ends with: reached only by
/// running off a function's end or branching to it, which lowering never
/// emits. It reads neither its frame nor its code.
pub(super) fn terminator(mut e: Eng<'_, '_>, _: *mut Value, _: *const Inst) -> Value {
    fail(&mut e, "ran past the end of lowered code")
}

/// Each typed handler as a `Handler`: an aligned entry of its own, which
/// makes the capabilities from what dispatch passes. `link_section` needs
/// `unsafe`, so the entries live here; the bodies are `threaded_hot.rs`'s.
/// Each names its kind, the `Pc` its body gets (I3); `is_typed` names them
/// all, for validation.
macro_rules! handlers {
    ($($name:ident: $kind:ident),* $(,)?) => {
        // Each on its own 64-byte line, as `threaded::control_tests` checks:
        // packed handlers once cost a fifth more cycles (dispatch-spike.md §3).
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        core::arch::global_asm!($(concat!(
            ".pushsection .text.vm2.", stringify!($name), ",\"ax\",@progbits\n.p2align 6\n.popsection"
        )),*);
        $(
            #[cfg_attr(
                all(target_os = "linux", target_arch = "x86_64"),
                // UNSAFE(link_section is unsafe in Rust; it puts each handler on a cache line of its own)
                // SAFETY: a section of this binary's own text, laid out by the
                // `global_asm!` above; it holds only this handler's code.
                unsafe(link_section = concat!(".text.vm2.", stringify!($name)))
            )]
            /// # Safety
            /// R is the running engine's current frame (`Engine::regs`) and PC an
            /// instruction of the validated code of the function running in it.
            // UNSAFE(the Handler signature: raw frame and instruction pointers, the threaded calling convention)
            pub(super) unsafe fn $name(e: Eng<'_, '_>, r: *mut Value, pc: *const Inst) -> Value {
                enter::<$kind, _>(e, r, pc, super::hot::$name)
            }
        )*
        /// Whether HANDLER is a typed one: only validation may install it.
        pub(super) fn is_typed(handler: Handler) -> bool {
            false $(|| std::ptr::fn_addr_eq(handler, $name as Handler))*
        }
    };
}
handlers!(
    t_mov: Bytes, t_mov_wide: Wides, t_constant: Bytes, t_constant_wide: Wides,
    t_unless: Bytes, t_unless_wide: Wides, t_jump: Branch, t_map_call: Map, t_map_next: Map,
    t_car: Kernel, t_cdr: Kernel, t_add: Kernel, t_sub: Kernel, t_mul: Kernel, t_inc: Kernel, t_dec: Kernel,
    t_less: Kernel, t_greater: Kernel, t_less_equal: Kernel, t_greater_equal: Kernel, t_equal: Kernel,
    t_divide: Kernel, t_null: Kernel, t_consp: Kernel, t_eq: Kernel,
    t_bind_late: Vars, t_unbind_late: Vars, t_read_late: Vars, t_late_forwarded: Vars, t_write_late: Vars,
    t_read_cell: Vars, t_write_cell: Vars,
    t_cell: Vars, t_assign_global: Vars, t_bind: Vars, t_unbind: Vars, t_global: Vars,
    t_return: Wides, t_call: Call, t_sealed_call: Prim, t_cold: Cold,
    t_closure: Closure, t_direct: Direct, t_direct_kernel: Direct,
    t_not_fixnums_add: Prim, t_not_fixnums_sub: Prim, t_not_fixnums_mul: Prim, t_not_fixnums_div: Prim,
    t_not_fixnums_less: Prim, t_not_fixnums_greater: Prim, t_not_fixnums_less_equal: Prim,
    t_not_fixnums_greater_equal: Prim, t_not_fixnums_equal: Prim,
    t_add_wide: Prim, t_sub_wide: Prim, t_mul_wide: Prim, t_inc_wide: Prim, t_dec_wide: Prim,
    t_less_wide: Prim, t_greater_wide: Prim, t_less_equal_wide: Prim, t_greater_equal_wide: Prim,
    t_equal_wide: Prim, t_divide_wide: Prim,
    t_deep_equal: Prim, t_member: Prim, t_get: Prim, t_nthcdr: Prim,
    t_symbol_function: Prim, t_symbol_value: Prim, t_match_beginning: Prim, t_match_end: Prim,
    t_max: Prim, t_min: Prim,
    t_aset: Prim, t_length: Prim, t_list: Prim, t_insert_string: Prim,
    t_remainder: Prim, t_sequence_read: Prim, t_nconc2: Prim, t_cons: Prim,
    t_current_buffer: Prim, t_point: Prim, t_point_min: Prim, t_point_max: Prim, t_buffer_size: Prim,
    t_goto_char: Prim, t_char_after: Prim, t_char_before: Prim, t_following_char: Prim, t_preceding_char: Prim,
    t_bobp: Prim, t_eobp: Prim, t_bolp: Prim, t_eolp: Prim, t_forward_char: Prim, t_backward_char: Prim,
    t_consp_wide: Prim, t_listp: Prim, t_symbolp: Prim, t_integerp: Prim, t_numberp: Prim, t_stringp: Prim,
    t_car_safe: Prim, t_cdr_safe: Prim,
    t_car_wide: Prim, t_cdr_wide: Prim, t_mapped_car: Prim, t_mapped_cdr: Prim,
    t_null_wide: Prim, t_eq_wide: Prim, t_memq: Prim, t_assq: Prim, t_nth: Prim, t_plist_get: Prim,
    t_setcar: Prim, t_setcdr: Prim,
);

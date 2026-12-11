//! The engine's lends: every way a running engine reaches a collection point.
//! Each one suspends the engine (its state and code moved to the Vm, its
//! registers set aside when Lisp runs nested), takes the permission
//! (`crate::brand::Gc`), and hands what the call returned straight to a leaf.
//! Only this module suspends an engine, so raw code cannot make a collection
//! look permitted to the funnel (`Vm::collect_marked`).
//!
//! What a nested call runs (`Nested`, the watched writes) is mostly code not yet
//! converted: each callee roots what it is handed, as its file's census rows
//! say. The handoff is read from traced storage (a register, a `RootFrame`)
//! here, at the call. A load is converted: it goes on under this permission.
//!
//! The requests over a VM below are the same thing without an engine: what
//! orchestration over a `Vm` (`crate::loader`, `crate::command`,
//! `crate::host_input`) may ask.
use super::*;
use crate::brand::{Gc, Key, Mx, Plain};
use std::marker::PhantomData;

/// The crate's key (`crate::brand::Key`): named only here.
struct EngineKey;
// SAFETY: the one key; it reaches only this module's collecting operations.
unsafe impl Key for EngineKey {}

/// A test's permission, minted as the top level mints one: a test's own
/// engine runs keep no Value in a Rust local across their calls.
#[cfg(test)]
pub(super) fn test_gc<'b>() -> Gc<'static, 'b> {
    Gc::top(&EngineKey)
}

// SAFETY: a primitive is an index into the static primitive table.
unsafe impl Plain for Primitive {}

/// An engine in orchestration.
pub(super) type Orch<'e, 'b, 'a> = Mx<'e, 'b, Engine<'a>>;

/// An instruction of the running engine's code, valid for 'x: where
/// orchestration resumes, and what raw mode dispatches through
/// (`continue_at`).
#[derive(Clone, Copy)]
pub(super) struct Pc<'x>(*const Inst, PhantomData<&'x Inst>);
pub(super) type LendPc<'x> = Pc<'x>;
// SAFETY: a code address. Orchestration reads only the instruction's plain
// operands through it (`a`, `b`, `late_bind`, `late_write`); constants stay
// engine code, traced in place while the engine's state is with the Vm.
unsafe impl Plain for Pc<'_> {}
impl<'x> Pc<'x> {
    /// # Safety
    /// PC names an instruction of the running engine's code, and that code
    /// stays in place for 'x (lowered code is never moved while it runs).
    #[inline(always)]
    pub(super) unsafe fn new(pc: *const Inst) -> Self {
        Pc(pc, PhantomData)
    }
    #[inline(always)]
    pub(super) fn get(self) -> *const Inst {
        self.0
    }
    #[inline]
    pub(super) fn k_call() -> Pc<'static> { Pc(K_CODE.as_ptr(), PhantomData) }
    /// `K_CODE[1]`, where a parked step's continuation runs on `K_RES`
    /// (`t2_resume`). Invariant: its operands name only a continuation
    /// activation's own header and saved registers, so it is good exactly
    /// when ENGINE's current frame is such an activation, as checked here.
    pub(super) fn k_resume(engine: &Engine<'_>) -> Pc<'static> {
        debug_assert_eq!(engine.function, K_FUNCTION, "K_CODE runs only in a continuation activation");
        Pc(&raw const K_CODE[1], PhantomData)
    }
    #[inline]
    pub(super) fn is_k(self, index: usize) -> bool { std::ptr::eq(self.0, std::ptr::from_ref(&K_CODE[index])) }
    #[inline(always)]
    fn inst(self) -> &'x Inst {
        // SAFETY: `new`'s contract: a live instruction for 'x.
        unsafe { &*self.0 }
    }
    /// The instruction's operands (`inst::Inst`).
    #[inline(always)]
    pub(super) fn a(self) -> usize { self.inst().a as usize }
    #[inline]
    pub(super) fn b(self) -> usize { self.inst().b as usize }
    #[inline]
    pub(super) fn c(self) -> usize { self.inst().c() as usize }
    #[inline]
    pub(super) fn d(self) -> usize { self.inst().d() as usize }
    #[inline]
    pub(super) fn site(self) -> usize { self.inst().site as usize }
    /// Its index in its code, where its cold half is (`Engine::op`).
    #[inline]
    pub(super) fn at(self) -> usize { self.inst().at() }
    #[inline]
    pub(super) fn call_kind(self) -> CallKind { self.inst().call_kind() }
    /// The first argument and the count of the call it makes, if it makes one.
    #[inline]
    pub(super) fn call_window(self) -> Option<(usize, usize)> { self.inst().call_window() }
    // A `Vars` op's operands, as `code::install_vars` wrote them.
    /// A late binding's slot and cell (Op::BindLate).
    pub(super) fn late_bind(self) -> (usize, usize) { (self.c(), self.a()) }
    /// A late write's slot and value register (Op::WriteLate).
    pub(super) fn late_write(self) -> (usize, usize) { (self.c(), self.b()) }
    /// A global write's slot and value register (Op::SetGlobal).
    pub(super) fn set_global(self) -> (usize, usize) { (self.c(), self.a()) }
    /// A dynamic binding's slot and value register (Op::Bind).
    pub(super) fn bind(self) -> (usize, usize) { (self.c(), self.a()) }
    /// A dynamic unbinding's count (Op::Unbind).
    pub(super) fn unbind_count(self) -> usize { self.c() }
}

impl Engine<'_> {
    /// The operation PC, an instruction of the running function, checked.
    #[inline]
    pub(super) fn op(&self, pc: Pc<'_>) -> Op {
        self.cold(pc.at(), pc.get()).op
    }
}

impl Engine<'_> {
    /// Hand this engine's state to the Vm across a nested call that may
    /// collect. Its registers stay where they are. The caller must reach the
    /// Vm through `self.vm` alone until `resume_code`.
    fn suspend_code(&mut self) {
        // Its first register as a slot of its file: the record holds no address.
        let regs = (self.regs as usize).wrapping_sub(self.vm.mutator.stack.as_ptr() as usize) / std::mem::size_of::<Value>();
        let record = Suspended {
            code: std::mem::take(&mut self.code),
            entries: std::mem::take(&mut self.entries),
            apply_function: self.apply_function.take(),
            controls: std::mem::take(&mut self.controls),
            escape: self.escape.take(),
            file: self.vm.mutator.stack.depth(),
            function: self.function,
            regs,
            stack_used: std::mem::take(&mut self.stack_used),
            spread_end: std::mem::take(&mut self.spread_end),
        };
        self.vm.mutator_rest.suspended.push(record);
    }
    /// Take this engine's state back, as the collector left it.
    fn resume_code(&mut self) {
        let record = self.vm.mutator_rest.suspended.pop().expect("this engine's suspended state");
        self.code = record.code;
        self.entries = record.entries;
        self.apply_function = record.apply_function;
        self.controls = record.controls;
        self.escape = record.escape;
        // Down to its top, if a collection cleared above it meanwhile.
        self.stack_used = record.stack_used;
        self.spread_end = record.spread_end;
        self.sync_call_flags();
        self.sync_used_limit();
    }
    /// The current frame's offset in the register stack.
    #[inline(always)]
    pub(super) fn frame_base(&self) -> usize {
        (self.regs as usize - self.vm.mutator.stack.as_ptr() as usize) / std::mem::size_of::<Value>()
    }
    /// Register I of the current frame, bounds-checked: for orchestration's
    /// leaves, off the hot path.
    #[inline(always)]
    pub(super) fn reg(&self, i: usize) -> Value {
        self.vm.mutator.stack[self.frame_base() + i]
    }
    /// Set register I of the current frame, bounds-checked.
    #[inline(always)]
    pub(super) fn set_reg(&mut self, i: usize, value: Value) {
        let at = self.frame_base() + i;
        self.vm.mutator.stack[at] = value;
    }
    /// Registers `START..START+LEN` of the current frame, bounds-checked.
    #[inline]
    pub(super) fn regs_slice(&self, start: usize, len: usize) -> &[Value] {
        let from = self.frame_base() + start;
        &self.vm.mutator.stack[from..from + len]
    }
    /// RUN with only this engine's state and code suspended: the registers
    /// stay in place (a watcher, a reader body, a handler callback, a
    /// collection), so `e.regs` is still the frame's.
    fn code_suspended<T>(&mut self, run: impl FnOnce(&mut Vm) -> T) -> T {
        self.suspend_code();
        let out = run(self.vm);
        self.resume_code();
        out
    }
    /// RUN as a nested engine run: this engine suspended, its register file
    /// set aside (traced, its allocation unmoved). The run has a file of its
    /// own, so this one comes back as it was.
    fn suspended<T>(&mut self, run: impl FnOnce(&mut Vm) -> T) -> T {
        self.suspend_code();
        self.vm.suspend_stack();
        let out = run(self.vm);
        self.vm.resume_stack();
        self.resume_code();
        self.vm.end_nested_execution();
        self.code.resize_with(self.vm.functions.len(), Code::none);
        out
    }
}

/// Leave ENGINE parked at a `Step::Park` (`execute_args_inner`): its state
/// and code go to the Vm, its registers stay where they are in its turn's
/// file, and nothing it bound or caught is unwound.
pub(super) fn park_engine(engine: &mut Engine<'_>) {
    engine.suspend_code();
}
/// Take a parked ENGINE's state back (`park_engine`), its running
/// activation and first register read from the record.
pub(super) fn restore_parked(engine: &mut Engine<'_>) {
    let record = engine.vm.mutator_rest.suspended.last().expect("a parked engine's suspended state");
    let (function, regs, file) = (record.function, record.regs, record.file);
    debug_assert_eq!(file, engine.vm.mutator.stack.depth(), "a parked engine's file is its turn's current one");
    engine.function = function;
    engine.regs = engine.vm.mutator.stack.as_mut_ptr().wrapping_add(regs);
    engine.resume_code();
    engine.code.resize_with(engine.vm.functions.len(), Code::none);
}

/// An embedder's request, from no engine: BODY holds the top-level permission
/// (`Gc::top`), and what it returns is plain. Counted in `rooting_brand_rules`.
pub(crate) fn toplevel<A: Plain, N: Plain + 'static>(vm: &mut Vm, a: A, body: for<'m, 'b, 'g> fn(Mx<'m, 'b, Vm>, Gc<'g, 'b>, A) -> N) -> N {
    crate::brand::orchestrate(crate::brand::Eng::lend(vm, Gc::top(&EngineKey)), a, body, |_, next| next)
}
/// Orchestration over the VM under a permission already held: a suspended
/// engine's nested load.
fn over_vm<'g, A: Plain, N: Plain + 'static>(vm: &'g mut Vm, gc: Gc<'g, '_>, a: A, body: for<'m, 'b, 'p> fn(Mx<'m, 'b, Vm>, Gc<'p, 'b>, A) -> N) -> N {
    crate::brand::orchestrate(crate::brand::Eng::lend(vm, gc), a, body, |_, next| next)
}
/// Evaluate the text SOURCE as a request, THEN consuming its value at once.
pub(crate) fn eval_text<'b, B: Plain, R: Plain>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, source: &str, b: B,
    then: impl FnOnce(&mut Vm, B, Result<Value>) -> R + Copy + 'static) -> R {
    // REENTRY(eval_source_raw, clean): the source is text; the requester holds no Value and THEN consumes the value at once
    m.request(&EngineKey, gc, |vm| vm.eval_source_raw(source), b, then)
}
/// Run the code of FUNCTION as a request, THEN consuming its value at once.
pub(crate) fn run_function<'b, B: Plain, R: Plain>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, function: usize, b: B,
    then: impl FnOnce(&mut Vm, B, Result<Value>) -> R + Copy + 'static) -> R {
    // REENTRY(execute_raw, clean): the function is an index; the requester holds no Value and THEN consumes the value at once
    m.request(&EngineKey, gc, |vm| vm.execute_raw(function), b, then)
}
/// Compile FORM as a request: the function that runs it.
/// Compile the form rooted at FRAME's slot I as it is, a datum.
pub(crate) fn compile_rooted<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, (frame, i): (&RootFrame, usize)) -> Result<usize> {
    m.request(&EngineKey, gc, |vm| {
        let form = vm.rooted(frame, i);
        // REENTRY(compile_request, held): an open compiler builder holds collection; the form is FRAME's
        vm.compile_request(crate::node::Node::V(form)).map(|(function, _)| function)
    }, (), |_, (), compiled| compiled)
}
/// Replace the top-level form rooted at FRAME's slot I by its macro
/// expansion, a macro's autoload loaded first: false when it has none
/// (`Vm::expand_rooted`).
pub(crate) fn expand_toplevel<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, (frame, i): (&RootFrame, usize), source: bool) -> Result<bool> {
    // REENTRY(expand_rooted, rooted): the form and its expansion are FRAME's; the requester holds no Value
    m.request(&EngineKey, gc, |vm| vm.expand_rooted(frame, i, source), (), |_, (), expanded| expanded)
}
/// The function rooted first in FRAME, called on the rest, THEN consuming its
/// value at once.
pub(crate) fn call_frame<'b, B: Plain, R: Plain>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, frame: &RootFrame, b: B,
    then: impl FnOnce(&mut Vm, B, Result<Value>) -> R + Copy + 'static) -> R {
    m.request(&EngineKey, gc, |vm| with_frame_values(vm, frame, |vm, f, args| {
        // REENTRY(reader_call, rooted): the function and arguments are the frame's, copied just before; the requester holds no Value
        vm.reader_call(f, args)
    }), b, then)
}
/// RUN on the function rooted first in FRAME and the arguments after it,
/// copied out for a call that roots them again (`Vm::reader_call`): on the
/// stack, as far as the call's registers go.
fn with_frame_values<T>(vm: &mut Vm, frame: &RootFrame, run: impl FnOnce(&mut Vm, Value, &[Value]) -> T) -> T {
    let values = vm.rooted_values(frame);
    let n = values.len();
    if n <= TRAMPOLINE_ARITY + 1 {
        let mut copy = [Value::NIL; TRAMPOLINE_ARITY + 1];
        copy[..n].copy_from_slice(values);
        run(vm, copy[0], &copy[1..n])
    } else {
        let copy = values.to_vec();
        run(vm, copy[0], &copy[1..])
    }
}
/// `call_frame` under GUARD (`Vm::guarded_call`).
pub(crate) fn call_frame_guarded<'b, B: Plain, R: Plain>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, frame: &RootFrame, guard: crate::prim::Guard, b: B,
    then: impl FnOnce(&mut Vm, B, Result<super::Guarded>) -> R + Copy + 'static) -> R {
    m.request(&EngineKey, gc, |vm| with_frame_values(vm, frame, |vm, f, args| {
        vm.guarded_call(f, args, guard)
    }), b, then)
}
/// `call_frame` while an escape is pending, as an exit's cleanup runs: the
/// escape is kept across the call, rooted, and pending after it unless the
/// call made its own, which replaces it (`Vm::call_lisp_at_write`).
pub(crate) fn call_frame_keeping_escape<'b, B: Plain, R: Plain>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, frame: &RootFrame, b: B,
    then: impl FnOnce(&mut Vm, B, Result<Value>) -> R + Copy + 'static) -> R {
    m.request(&EngineKey, gc, |vm| with_frame_values(vm, frame, |vm, f, args| {
        // REENTRY(call_lisp_at_write, rooted): the function and arguments are the frame's, copied just before; the pending escape is rooted across the call by call_lisp_at_write; the requester holds no Value
        vm.call_lisp_at_write(f, args).map(|()| Value::NIL)
    }), b, then)
}
/// The prepared Lisp SOURCE (`Vm::call_prepared_source_propagating`) on the
/// arguments rooted in FRAME, as a request, THEN consuming its value at once.
pub(crate) fn call_source<'b, B: Plain, R: Plain>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, source: &'static str, frame: Option<&RootFrame>, b: B,
    then: impl FnOnce(&mut Vm, B, Result<Value>) -> R + Copy + 'static) -> R {
    m.request(&EngineKey, gc, |vm| {
        let args = frame.map_or_else(Vec::new, |frame| vm.rooted_values(frame).to_vec());
        // REENTRY(call_prepared_source_propagating, rooted): the arguments are the frame's, read just before; the requester holds no Value
        vm.call_prepared_source_propagating(source, &args)
    }, b, then)
}
/// A redisplay's freeze of the frame, whose Lisp (a mode-line `:eval`, the
/// window-change and pre-redisplay functions) may collect, as a request: THEN
/// gets the frame at once, with when the freeze began.
pub(crate) fn redisplay<'b, B: Plain, R: Plain>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, b: B,
    then: impl FnOnce(&mut Vm, B, (std::time::Instant, Result<romacs_layout_input::FrameSnapshot>)) -> R + Copy + 'static) -> R {
    m.request(&EngineKey, gc, |vm| {
        // REENTRY(freeze_host_frame, clean): the requester holds no Value and takes the owned snapshot at once.
        vm.freeze_host_frame()
    }, b, then)
}
/// The top-level frame whose id is FRAME (None, the selected frame's)
/// resized to WIDTH and HEIGHT: its root window first, whose Lisp may
/// collect, as a request; then the frame's geometry, at the line height and
/// column width it had before. A frame gone meanwhile is left.
pub(crate) fn resize<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, (frame, width, height): (Option<u64>, u32, u32)) -> Result<()> {
    m.request(&EngineKey, gc, |vm| {
        let cell = (vm.window_state.line, vm.window_state.column);
        let frame = vm.ensure_windows().and_then(|()| match frame {
            Some(id) => Ok(id),
            None => Ok(vm.frame(vm.selected_top_frame())?.id),
        });
        // REENTRY(resize_root_window, clean): the size, line and column are plain, read before; the requester holds no Value
        (cell, frame.and_then(|frame| vm.resize_root_window(frame, width, height).map(|()| frame)))
    }, (width, height), |vm, (width, height), ((line, column), resized)| {
        let Ok(root) = vm.frame_of_id(resized?) else { return Ok(()) };
        vm.set_top_frame_geometry(root, width, height, line, column)
    })
}
/// A writer whose Values are rooted: its watchers are free to collect.
fn rooted_writer<T>(vm: &mut Vm, run: impl FnOnce(&mut Vm) -> T) -> T {
    let rooted = std::mem::replace(&mut vm.mutator.rooted_write, true);
    let out = run(vm);
    vm.mutator.rooted_write = rooted;
    out
}
/// WAIT blocked on where it is (`Vm::block`), a wait that could not park.
/// Its caller has rooted every Value it holds and its engine is suspended.
/// The poll's events, one per descriptor, or its errno.
pub(crate) fn block<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, wait: &crate::quit::WaitRecord) -> std::result::Result<Vec<i16>, i32> {
    m.request(&EngineKey, gc, |vm| vm.block(wait), (), |_, (), ready| ready.map_err(|e| e.raw_os_error().unwrap_or(libc::EIO)))
}

/// Bind SLOT's variable to the value rooted in FRAME at I, as `let` does.
pub(crate) fn bind_from<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, slot: usize, frame: &RootFrame, i: usize) -> Result<()> {
    m.request(&EngineKey, gc, |vm| rooted_writer(vm, |vm| {
        let value = vm.rooted(frame, i);
        // REENTRY(bind_variable, rooted): the value is the frame's, read just before; the requester holds no Value
        vm.bind_variable(slot, value)
    }), (), |_, (), bound| bound)
}
/// Set SLOT's variable to the value rooted in FRAME at I, as `set` does.
pub(crate) fn write_from<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, slot: usize, frame: &RootFrame, i: usize) -> Result<()> {
    m.request(&EngineKey, gc, |vm| rooted_writer(vm, |vm| {
        let value = vm.rooted(frame, i);
        // REENTRY(set_variable_value, rooted): the value is the frame's, read just before; the requester holds no Value
        vm.set_variable_value(slot, value)
    }), (), |_, (), written| written)
}
/// GNU `unbind_to` on normal completion, down to MARK (`Vm::unbind`).
pub(crate) fn unbind_to<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, mark: usize) -> Result<()> {
    // REENTRY(unbind, clean): the binding stack is traced; the requester holds no Value
    m.request(&EngineKey, gc, |vm| rooted_writer(vm, |vm| vm.unbind(vm.mutator.dynamic.len() - mark)), (), |_, (), unbound| unbound)
}
/// Unwinding under an escape, down to MARK (`Vm::unwind`).
pub(crate) fn unwind_to<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, mark: usize) {
    // REENTRY(unwind, clean): the binding stack is traced; the requester holds no Value
    m.request(&EngineKey, gc, |vm| rooted_writer(vm, |vm| vm.unwind(vm.mutator.dynamic.len() - mark)), (), |_, (), ()| ());
}
/// `unwind_to`, an escape a restore makes replacing the one in flight, as a
/// `let`'s restore does when an engine unwinds it (`Vm::unwind_with`).
pub(crate) fn unwind_replacing_to<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>, mark: usize) {
    m.request(&EngineKey, gc, |vm| rooted_writer(vm, |vm| vm.unwind_with(vm.mutator.dynamic.len() - mark, true)), (), |_, (), ()| ());
}

/// Lisp a suspended engine runs nested.
pub(super) enum Nested<'f> {
    /// Compile FORM as request code and run it as an `eval` (the signal
    /// hook, the debugger).
    Form(&'f Form),
    /// `autoload-do-load' of FUNDEF and FUNCTION, rooted in the frame
    /// (FUNCTION first: the call is retried from it).
    Autoload(&'f RootFrame),
    /// The closure of a `(lambda ...)' list, rooted in the frame.
    LambdaList(&'f RootFrame),
    /// A collection's aftermath: its runner (`romacs--run-finalizers').
    Aftermath(Imm),
    /// The loader primitive P on the arguments rooted in the frame.
    Loader(Primitive, &'f RootFrame),
}
impl Nested<'_> {
    fn run(self, vm: &mut Vm, gc: Gc<'_, '_>) -> Result<Value> {
        stacker::maybe_grow(512 * 1024, 2 * 1024 * 1024, || match self {
            Nested::Form(form) => {
                // Request code, as `eval_form_raw' compiles: the next
                // collection retires it and the objects it quotes (a
                // signal's data), where code compiled outright would stay.
                // REENTRY(compile_request, suspended): FORM is Rust data whose objects are rooted
                let (function, _) = vm.compile_request(form)?;
                vm.mutator.propagate_next = true;
                // REENTRY(execute_raw, suspended): the function is an index; its value is the caller's to consume
                let result = vm.execute_raw(function);
                vm.mutator.propagate_next = false;
                vm.release_request_entry(function);
                result
            }
            Nested::Autoload(frame) => {
                let (function, fundef) = (vm.rooted(frame, 0), vm.rooted(frame, 1));
                let args = vm.autoload_args(fundef, function, Value::NIL);
                let outcome = over_vm(vm, gc, &args, |mut m, gc, args| crate::autoload::do_load(&mut m, gc, args));
                let result = vm.autoload_result(args, outcome);
                if result.is_ok() {
                    vm.refresh_macro_captures(vm.rooted(frame, 0));
                }
                result
            }
            Nested::LambdaList(frame) => {
                let list = vm.rooted(frame, 0);
                // REENTRY(lambda_list_closure, suspended): the list stays in the caller's frame
                vm.lambda_list_closure(list)
            }
            // REENTRY(run_aftermath, suspended): the runner is an `Imm`, which no collection frees
            Nested::Aftermath(runner) => vm.run_aftermath(runner.get(), true),
            Nested::Loader(Primitive::ReadHostEvent, frame) => {
                let out = vm.root_frame(&[Value::NIL]);
                let outcome = over_vm(vm, gc, (frame, &out), |mut m, gc, (args, out)| crate::host_input::wait_for_event(&mut m, gc, args, (out, 0)));
                let [value] = vm.release_frame(out);
                outcome.map(|()| value)
            }
            Nested::Loader(p, frame) if crate::loader::loads(p) => {
                let out = vm.root_frame(&[Value::NIL]);
                let outcome = over_vm(vm, gc, (p, frame, &out), |mut m, gc, (p, args, out)| crate::loader::load_primitive(&mut m, gc, p, args, (out, 0)));
                let [value] = vm.release_frame(out);
                outcome.map(|()| value)
            }
            Nested::Loader(p, frame) => {
                let args = vm.rooted_values(frame).to_vec();
                // REENTRY(loader_primitive, suspended): the arguments stay in the caller's frame
                vm.loader_primitive(p, &args)
            }
        })
    }
}

/// Run CALL nested, then THEN on its result.
pub(super) fn nested<'a, 'b, B: Plain, R: Plain>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, call: Nested<'_>, b: B,
    then: impl FnOnce(&mut Engine<'a>, B, Result<Value>) -> R + Copy + 'static) -> R {
    let e = m.raw(&EngineKey);
    let result = e.suspended(|vm| call.run(vm, gc));
    then(e, b, result)
}

/// Expand and compile the lazy function FUNCTION (`Vm::force_lazy`), nested from
/// raw mode: the hold makes the funnel refuse whatever it reaches, so the caller
/// may keep Values in Rust locals across it (under its builder's hold too).
/// Named and counted: a deferred collection is latency debt.
pub(super) fn deferred(e: &mut Engine<'_>, function: usize) -> Result<()> {
    e.vm.mutator.gc_holds += 1;
    // REENTRY(force_lazy, held): the hold is open, so the funnel refuses what it reaches: the raw caller may keep Values
    let out = e.suspended(|vm| stacker::maybe_grow(512 * 1024, 2 * 1024 * 1024, || vm.force_lazy(function)));
    e.vm.mutator.gc_holds -= 1;
    out
}

/// Collect at this engine's poll: whether it collected (false when refused,
/// a hold open or another engine running unsuspended).
pub(super) fn collect<'b>(m: &mut Orch<'_, 'b, '_>, _gc: Gc<'_, 'b>, until_key: bool) -> bool {
    // REENTRY(collect_until_key, collector): the facade's collection: the code is suspended, its roots traced
    m.raw(&EngineKey).code_suspended(|vm| vm.collect_until_key(&mut [], until_key))
}

/// A parked step's wait made in place, where its engine may not park
/// (`Step::Park`): as a reading primitive's wait is, its code suspended.
pub(super) fn block_engine<'b>(m: &mut Orch<'_, 'b, '_>, _gc: Gc<'_, 'b>) -> std::result::Result<Vec<i16>, i32> {
    let e = m.raw(&EngineKey);
    let wait = e.park.take().expect("a parked step's wait");
    e.code_suspended(|vm| vm.block(&wait)).map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))
}

/// A variable write whose watchers may run Lisp, and so collect.
pub(super) enum Write<'f> {
    /// SLOT's variable set to register REG of the current frame.
    Set(usize, usize),
    /// SLOT's variable bound to the value rooted in the frame at the index.
    Bind(usize, &'f RootFrame, usize),
}
/// Make WRITE with this engine suspended, the writer's own Values rooted by
/// it (`rooted_write`), then THEN on its outcome.
pub(super) fn watched<'a, 'b, B: Plain, R: Plain>(m: &mut Orch<'_, 'b, 'a>, _gc: Gc<'_, 'b>, write: Write<'_>, b: B,
    then: impl FnOnce(&mut Engine<'a>, B, Result<()>) -> R + Copy + 'static) -> R {
    let e = m.raw(&EngineKey);
    // Handed to the write at once; suspending the code leaves it in place.
    let set = match write {
        Write::Set(_, reg) => e.reg(reg),
        Write::Bind(..) => Value::NIL,
    };
    let outcome = e.code_suspended(|vm| rooted_writer(vm, |vm| match write {
        // REENTRY(set_variable_value, suspended): it roots the value it was given; the caller's stay in registers
        Write::Set(slot, _) => vm.set_variable_value(slot, set),
        Write::Bind(slot, frame, i) => {
            let value = vm.rooted(frame, i);
            // REENTRY(bind_variable, suspended): the value is read from the frame just before; the caller's stay in registers
            vm.bind_variable(slot, value)
        }
    }));
    then(e, b, outcome)
}
/// Write I of a queue's FRAME (`Vm::take_deferred`), this engine suspended, its
/// watchers free to collect; then THEN on its outcome.
pub(super) fn deferred_write<'a, 'b, B: Plain, R: Plain>(m: &mut Orch<'_, 'b, 'a>, _gc: Gc<'_, 'b>,
    (frame, i): (&RootFrame, usize), b: B,
    then: impl FnOnce(&mut Engine<'a>, B, std::result::Result<(), prim::Fault>) -> R + Copy + 'static) -> R {
    let e = m.raw(&EngineKey);
    // REENTRY(perform_deferred, suspended): the write is in the queue's frame, read back
    let outcome = e.code_suspended(|vm| rooted_writer(vm, |vm| vm.perform_deferred(frame, i)));
    then(e, b, outcome)
}
/// Unbind N bindings, their unlet watchers free to collect; the first
/// restore that signals is consumed and its escape handed to THEN, like
/// unbind_to's pop.
pub(super) fn unbind<'a, 'b, B: Plain, R: Plain>(m: &mut Orch<'_, 'b, 'a>, _gc: Gc<'_, 'b>, n: usize, b: B,
    then: impl FnOnce(&mut Engine<'a>, B, Option<Escape>) -> R + Copy + 'static) -> R {
    let e = m.raw(&EngineKey);
    let escape = e.code_suspended(|vm| rooted_writer(vm, |vm| {
        for _ in 0..n {
            // REENTRY(unbind_one, suspended): the binding stack is traced and the caller's Values are in its frame
            if vm.unbind_one().is_err() {
                return vm.mutator.propagated_escape.take();
            }
        }
        None
    }));
    then(e, b, escape)
}

/// Pop N bindings as an engine's exit does (`Vm::unwind`): a restore that
/// signals keeps its value and the escape in flight stays; the unlet watchers
/// are free to collect.
pub(super) fn unwind<'b>(m: &mut Orch<'_, 'b, '_>, _gc: Gc<'_, 'b>, n: usize) {
    // REENTRY(unwind, suspended): the binding stack is traced and the caller's Values are in its frame
    m.raw(&EngineKey).code_suspended(|vm| rooted_writer(vm, |vm| vm.unwind(n)));
}

/// A reading primitive (`read`, `read-from-string`: `prim::Body::Reader`),
/// which may run Lisp: TARGET on the ARGC arguments at register offset START,
/// in place, its body orchestration over the VM under this permission; its
/// step handed to THEN. An escape from its Lisp stays in `propagated_escape`.
pub(super) fn read<'a, 'b, B: Plain, R: Plain>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, (target, start, argc): (Imm, usize, usize), b: B,
    then: impl FnOnce(&mut Engine<'a>, B, std::result::Result<prim::Step, Option<(Value, Value)>>) -> R + Copy + 'static) -> R {
    let e = m.raw(&EngineKey);
    let step = e.code_suspended(|vm| {
        let index = vm.reading_primitive(target.get(), argc)?;
        let _native = crate::stall_sample::NativeGuard::enter(target.get().0);
        crate::gap_probe::enter(vm, move || prim::generated(target.get()).map_or("(reader)", |d| d.name));
        let out = vm.root_frame(&[Value::NIL; 3]);
        let signalled = over_vm(vm, gc, (index, start, argc, &out), |mut m, gc, (index, start, argc, out)| {
            prim::reader_body(index)(prim::ReadCall { m: &mut m, gc, start, argc, out })
        });
        let [value, condition, data] = vm.release_frame(out);
        crate::gap_probe::exit(vm);
        if !signalled {
            Ok(prim::Step::Done(value))
        } else if condition == Value::NIL {
            // The body's fault was an escape, which waits in
            // `propagated_escape` for `read_body` to take first (`prim::land`).
            Err(None)
        } else {
            Err(Some((condition, data)))
        }
    });
    then(e, b, step)
}

/// A `handler-bind' handler: FUNCTION on OBJECT (both rooted in the frame)
/// through the reader trampoline, which sets the registers aside itself.
pub(super) fn callback<'a, 'b, B: Plain, R: Plain>(m: &mut Orch<'_, 'b, 'a>, _gc: Gc<'_, 'b>, frame: &RootFrame, b: B,
    then: impl FnOnce(&mut Engine<'a>, B, Result<Value>) -> R + Copy + 'static) -> R {
    let e = m.raw(&EngineKey);
    let result = e.code_suspended(|vm| {
        let (function, object) = (vm.rooted(frame, 0), vm.rooted(frame, 1));
        // REENTRY(reader_call, suspended): FUNCTION and OBJECT stay in the caller's frame; the reader boundary forwards the registers
        vm.reader_call(function, &[object])
    });
    then(e, b, result)
}

#[cfg(test)]
pub(crate) mod test_requests {
    use super::*;
    /// A collection now, for a test standing in for Lisp that collects.
    pub(crate) fn collect_now<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>) {
        m.request(&EngineKey, gc, |vm| { vm.collect(&mut []); }, (), |_, (), ()| ());
    }
}

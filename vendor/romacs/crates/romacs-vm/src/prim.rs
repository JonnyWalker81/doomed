//! Declarative primitives: the PRIMITIVE-DOCTRINE harness, with its three-tier
//! GC boundary (doctrine section 3) enforced by types rather than review.
//!
//! A primitive is declared ONCE with `defsubr!` in any `src/prims/*.rs` file.
//! `build.rs` finds every declaration and generates `GENERATED` (sorted by
//! name, so no append-only ordinal and no shared hand-edited table) plus a JSON
//! manifest that the differential harness and introspection read.
//!
//! The invariant: no collection can occur between entry and exit of Rust
//! primitive code. Collection happens only at engine wait points
//! (`poll_resume`) and request boundaries, and allocation never collects.
//!
//! * T1 leaf, `fn(cx, args..) { .. }` returning `Out`. The body receives
//!   `&mut Leaf`, never `&mut Vm`. `Leaf` exposes reads and allocation only and
//!   lives in a private module, so its `vm` field is private even to
//!   `prims::*` (compile-fail probe, `tests/primitive_gc_boundary.rs`). Every
//!   invocation also runs under a debug assertion that the collection count is
//!   unchanged, which catches a future allocator that collects.
//! * T2 call request, `fn(cx, args..) -> Step { .. }`. A body that must call
//!   Lisp returns `Step::Call { f, args, then, saved }` instead of calling. The
//!   engine performs `f` as an ordinary Lisp call from a continuation
//!   activation whose registers hold `saved`, so every Value that must survive
//!   the callback is a traced, forwarded register, never a Rust local. `then` is
//!   a `fn` pointer, not a closure, so it cannot capture Rust state; it receives
//!   the callback's value plus the saved registers and returns the next `Step`.
//! * T3 Lisp prelude: loops that call Lisp per element are ordinary compiled
//!   Lisp over leaf cursors (`prims/prelude.el`), following the `maphash`
//!   expansion precedent. All loop state is then Lisp registers by construction.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Result depends only on arguments; no observable writes. Stageable.
    Pure,
    /// Reads mutable world state (buffers, specials) but writes none.
    Reads,
    /// Mutates its arguments (setcar-like). Write-barrier candidate.
    MutatesArgs,
    /// Writes hidden global state (match data, current buffer, ...).
    Global,
}

/// Every way a leaf may fail. Each maps to GNU's condition AND data, so no
/// primitive formats a string that `route_escape` must later guess from.
#[allow(dead_code)]
pub(crate) enum Fault {
    /// `(wrong-type-argument PREDICATE VALUE)`, GNU `wrong_type_argument`.
    Wrong(&'static str, Value),
    /// Named boundary for strings that cannot be consumed as Unicode text.
    NotUnicode(Value),
    /// `(error MESSAGE)`, preserving the complete diagnostic.
    Error(String),
    /// Reader signals carry their own condition rather than generic errors.
    EndOfFile,
    ReadSyntax(String),
    /// A signal whose condition symbol and data list the body already built
    /// (the reader knows GNU's exact data); signalled as given.
    Signal(Value, Value),
    /// `(circular-list LIST)`.
    Circular(Value),
    /// `(args-out-of-range A)`, GNU `data.c:string-to-number`.
    Range1(Value),
    /// `(args-out-of-range A B)`, GNU `data.c:140`.
    Range(Value, Value),
    /// `(args-out-of-range A B C)`, GNU `data.c:146`.
    Range3(Value, Value, Value),
    /// `(void-function ORIGINAL-FUNCTION)`, GNU `eval.c:2752`.
    VoidFunction(Value),
    /// `(void-variable SYMBOL)`, GNU `data.c:1657`.
    VoidVariable(Value),
    /// `(cyclic-function-indirection SYMBOL)`, GNU `data.c:916`.
    CyclicFunctionIndirection(Value),
    /// `(cyclic-variable-indirection SYMBOL)`, GNU `eval.c:658`.
    CyclicVariableIndirection(Value),
    /// `(wrong-number-of-arguments FUNCTION COUNT)`, GNU `eval.c:3311`.
    WrongNumberOfArguments(Value, Value),
    /// `(setting-constant SYMBOL)`, GNU `data.c:908`.
    SettingConstant(Value),
    /// A variable watcher's signal, already raised and searched, waiting in
    /// `propagated_escape': the engine resumes it rather than signalling
    /// again, so handlers run once.
    Escape,
    /// Another turn holds this buffer (`turn_claims.rs`): the running turn,
    /// queued for it, parks at its primitive's entry and calls it again
    /// once the claim is its own (`Vm::call_generated`): the claim, then
    /// the id of the very buffer it writes, which may be an indirect one.
    Claim(u64, u64),
}
pub(crate) type Out = std::result::Result<Value, Fault>;

/// The variable slot holding the closure -> interactive-spec table.
pub(crate) const INTERACTIVE_TABLE: &str = "#:vm2-interactive-specs";
/// The echo area's current message (xdisp.c echo_area_buffer contents).
pub(crate) const ECHO_AREA_MESSAGE: &str = "#:vm2-echo-area-message";
/// Non-nil once an embedder renders the echo area (`Vm::set_echo_area_host`).
pub(crate) const ECHO_AREA_HOST: &str = "#:vm2-echo-area-host";
/// The echo-area message printing last made, which later prints extend.
pub(crate) const ECHO_AREA_PRINTED: &str = "#:vm2-echo-area-printed";
/// Lazy native root, traced and forwarded like INTERACTIVE_TABLE.
pub(crate) const FONT_ALTERNATIVE_FAMILIES: &str = "#:vm2-font-alternative-families";
/// xfaces.c Vface_alternative_font_registry_alist: staticpro'd, not a Lisp variable.
pub(crate) const FONT_ALTERNATIVE_REGISTRIES: &str = "#:vm2-font-alternative-registries";
/// The open display's font-objects, a vector `Display::font_objects` indexes:
/// traced as this slot's value, as GNU's font cache is.
pub(crate) const FONT_OBJECTS: &str = "#:vm2-font-objects";

/// A T2 continuation. A plain `fn` pointer: it cannot capture Rust state, so
/// the only Values it sees are the callback's result and the saved registers.
pub(crate) type Then = fn(&mut Leaf<'_>, Value, &[Value]) -> Next;
/// What a T2 body (or continuation) asks the engine to do next.
pub(crate) enum Step {
    /// Request collection at the engine's traced boundary, never inside a leaf.
    Collect,
    /// The command loop's idle collection there (`Vm::collect_garbage_until_key'):
    /// t when it collected, nil when held or abandoned for a key press.
    CollectIdle,
    /// An ordinary poll of the engine at the next instruction, nil returned:
    /// a collection due, a job's memory, a collection's aftermath through the
    /// gate, a quit (`threaded::poll_resume').
    Safepoint,
    /// Return this value from the primitive.
    Done(Value),
    /// Establish non-unwinding signal handlers for the dynamic extent of BODY.
    Handle { body: Value, handlers: Vec<(Value, Value)> },
    /// Call `f` with `args` as an ordinary Lisp call, then run `then` with its
    /// value and `saved`. The engine copies `f`, `args` and `saved` into the
    /// continuation activation's registers before any wait point.
    Call {
        f: Value,
        args: Vec<Value>,
        then: Then,
        saved: Vec<Value>,
    },
    /// As `Call`, under PROTECT's guard (GNU's `internal_condition_case`, with
    /// a catch and a `handler-bind` as the Lisp forms would put them): a
    /// signal from `f` the guard catches unwinds to here and runs its
    /// `caught` with `(condition . data)` and `saved`, a throw to its tag its
    /// `thrown` with the value thrown. Every continuation, `then` after a
    /// normal return too, runs outside the guard.
    Protected {
        f: Value,
        args: Vec<Value>,
        protect: &'static Protect,
        saved: Vec<Value>,
    },
    /// From a continuation only: call `f` with the arguments its activation
    /// was called with, as they stand, after writing `value` to its saved
    /// register `register`, and run the same continuation after. Nothing is
    /// copied: a walk calling each member with the same arguments (a hook)
    /// changes one register a member.
    Again { f: Value, register: usize, value: Value },
    /// Wait for WAIT, then run `then` with what it woke with (`park::woke`)
    /// and `saved`. At an entry that may park (`Vm::may_park`), the engine
    /// leaves without unwinding and its turn waits off the native stack
    /// (`park.rs`); anywhere else it blocks in place.
    Park {
        /// Boxed: every step moves by value (`a_step_is_no_larger_than_a_call`).
        wait: Box<crate::quit::WaitRecord>,
        then: Then,
        saved: Vec<Value>,
    },
}
/// A protected call's continuations and its guard, a primitive's const
/// (`&CONST` is `'static`): `Step::Protected` stays the size of `Call`,
/// which every step moves.
pub(crate) struct Protect {
    pub(crate) guard: Guard,
    pub(crate) then: Then,
    pub(crate) caught: Then,
    pub(crate) thrown: Then,
    /// The call's `unwind-protect`, outside its guard: an escape the guard
    /// leaves runs this cleanup on its outcome, `(throw TAG VALUE)`,
    /// `(quit)` or `(error (CONDITION . DATA))` as `romacs-turn-end` takes
    /// it, and the saved registers. Its steps run as any continuation's;
    /// when the last is `Done` the escape goes on, unless one the cleanup
    /// made replaced it.
    pub(crate) unwound: Option<Then>,
    /// Whether the call's activation is one GNU counts no eval level for:
    /// Lisp's `eval''s request (`threaded::count_level`).
    pub(crate) free_level: bool,
}
/// What a protected call establishes around its call, outermost first, as
/// `(catch TAG (condition-case nil (handler-bind-1 F '(t) BIND) CATCHES))`
/// would: a native call (`Step::Protected`) and an orchestration's
/// (`command_loop::call_to`) push it alike (`Vm::push_guard`).
#[derive(Clone, Copy)]
pub(crate) struct Guard {
    pub(crate) catches: Catches,
    /// A catch for this tag, outermost.
    pub(crate) tag: Option<crate::known::Known>,
    /// A `handler-bind` handler for every condition, innermost: called with
    /// the error object before anything unwinds.
    pub(crate) bind: Option<crate::known::Known>,
}
impl Guard {
    /// Nothing caught, bound or handled: a protected call for its
    /// `unwound` cleanup alone.
    pub(crate) const NONE: Guard = Guard { catches: Catches::Nothing, tag: None, bind: None };
}
/// The conditions a guard's condition case catches.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Catches {
    /// None: no condition case.
    Nothing,
    /// t: every signal, quit included (keyboard.c safe_run_hooks).
    Everything,
    /// `error' and its children.
    Errors,
    /// `(debug t)`: every signal, the debugger considered first
    /// (keyboard.c's C handler `error` of `command_loop`).
    DebugAll,
    /// `(debug quit)`.
    DebugQuit,
}
pub(crate) type Next = std::result::Result<Step, Fault>;

/// The two declarable tiers. Control primitives stay hand-written in the engine.
#[derive(Clone, Copy)]
pub(crate) enum Body {
    Leaf(LeafBody),
    Call(fn(&mut Leaf<'_>, &[Value]) -> Next),
    /// A primitive that reads, and so may call Lisp: orchestration over the
    /// VM under its engine's permission (`threaded_lend::read`).
    Reader(ReaderBody),
}
pub(crate) type LeafBody = fn(&mut Leaf<'_>, &[Value]) -> Out;
/// A reading primitive's body: its outcome goes to the call's frame, and it
/// returns whether it signalled.
pub(crate) type ReaderBody = for<'r, 'm, 'b, 'g> fn(ReadCall<'r, 'm, 'b, 'g>) -> bool;
/// A reading primitive's call (`Body::Reader`): orchestration over the VM
/// under GC, its engine's permission. Its ARGC arguments stay in the engine's
/// registers from START (`code_suspended` keeps them in place), and its
/// outcome goes to OUT, a frame of three (`land`).
pub(crate) struct ReadCall<'r, 'm, 'b, 'g> {
    pub m: &'r mut crate::brand::Mx<'m, 'b, Vm>,
    pub gc: crate::brand::Gc<'g, 'b>,
    pub start: usize,
    pub argc: usize,
    pub out: &'r crate::gc::RootFrame,
}
/// A reading primitive's OUTCOME, written where its caller reads it: the value
/// first in OUT, or a signal's condition and data after it. The condition
/// stays nil when the escape waits in `propagated_escape`. Whether it signalled.
pub(crate) fn land(vm: &mut Vm, out: &crate::gc::RootFrame, outcome: Out) -> bool {
    match outcome {
        Ok(value) => {
            vm.set_rooted(out, 0, value);
            false
        }
        Err(fault) => {
            if let Some((condition, data)) = vm.step_fault(fault) {
                vm.set_rooted(out, 1, condition);
                vm.set_rooted(out, 2, data);
            }
            true
        }
    }
}
/// The reading primitive at INDEX's body (`Body::Reader`).
pub(crate) fn reader_body(index: usize) -> ReaderBody {
    match descriptor(index) {
        Some(Descriptor::Generated(PrimDesc { body: Body::Reader(f), .. })) => *f,
        _ => unreachable!("a reading primitive (`generated_step`)"),
    }
}

pub(crate) struct PrimDesc {
    pub name: &'static str,
    pub min: usize,
    pub max: Option<usize>,
    pub effect: Effect,
    pub gnu: &'static str,
    pub file: &'static str,
    pub line: u32,
    pub body: Body,
}

/// The only view of the VM a leaf primitive gets. It lives in its own module so
/// the `vm` field is private even to `prims::*` (a child of `prim` would
/// otherwise see `prim`'s private fields): a leaf body cannot name `Vm`, so it
/// cannot call `collect`, `execute` or `load`. Proven by compile-fail probe.
pub(crate) use leaf::graphics::{IMAGE_ERROR_LOG, ImageEnv};
pub(crate) use leaf::inotify::{Record as InotifyRecord, records as inotify_records};
pub(crate) use leaf::agent_log::AgentLogs;
mod leaf {
    use super::super::*;
    use super::Fault;

    mod kind;
    pub(crate) use kind::Kind;

    pub(crate) struct Leaf<'a> {
        vm: &'a mut Vm,
    }
    #[allow(dead_code)]
    /// The encoding facts and annotations a concat source already holds.
    pub(crate) struct ConcatPart<'a> {
        pub(crate) bytes: &'a [u8],
        pub(crate) chars: usize,
        pub(crate) multibyte: bool,
        // False for an octet vector whose bytes have no stored ASCII flag.
        pub(crate) ascii: bool,
        pub(crate) utf8: bool,
        pub(crate) properties: Option<&'a data::StringProperties>,
    }

    impl<'a> Leaf<'a> {
        pub(crate) fn new(vm: &'a mut Vm) -> Self {
            Leaf { vm }
        }
        /// A `Step::Call` Vec holding VALUES, an emptied one reused when the
        /// engine handed one back (`MutatorRest::step_vecs`): a call from a
        /// hot native path allocates nothing.
        pub(crate) fn step_vec(&mut self, values: &[Value]) -> Vec<Value> {
            self.vm.mutator_rest.step_vecs.take(values)
        }
        /// Hand back a `step_vec` no step took, for the next to reuse.
        pub(crate) fn give_step_vec(&mut self, used: Vec<Value>) {
            self.vm.mutator_rest.step_vecs.give(used);
        }
        /// The input stream's command keys (`command_loop::Streams`).
        pub(crate) fn command_keys(&self) -> &[Value] {
            self.vm.streams().keys(self.vm.stream())
        }
        /// Where the stream's single command's keys start.
        pub(crate) fn single_command_key_start(&self) -> usize {
            self.vm.streams().single_key_start(self.vm.stream())
        }
        /// The raw keys of the stream's last key sequence.
        pub(crate) fn raw_command_keys(&self) -> &[Value] {
            self.vm.streams().raw_keys(self.vm.stream())
        }
        /// keyboard.c `command_loop_1`'s top, after a host's command
        /// (`command_loop::reset`).
        pub(crate) fn command_loop_top(&mut self) -> std::result::Result<(), Fault> {
            crate::command_loop::reset(self.vm).map_err(Fault::Error)
        }
        /// `command_loop_top` after reading `this-command`, which it
        /// clears: the command that ran.
        pub(crate) fn command_loop_finish(&mut self) -> std::result::Result<Value, Fault> {
            crate::command_loop::finish(self.vm).map_err(Fault::Error)
        }
        /// `call-interactively`'s command variables and `current-prefix-arg`
        /// from the current stream, and that stream's number, a fixnum
        /// (`Vm::command_context`).
        pub(crate) fn command_context(&mut self) -> ([Value; 5], Value) {
            let (values, stream) = self.vm.command_context();
            (values, Value::integer(i64::try_from(stream.number()).unwrap_or(i64::MAX)).unwrap_or(Value::NIL))
        }
        /// The command variables restored into the stream numbered STREAM
        /// (`Vm::restore_command_context`).
        pub(crate) fn restore_command_context(&mut self, stream: Value, values: [Value; 4]) -> std::result::Result<(), Fault> {
            let stream = stream.integer_value().and_then(|n| usize::try_from(n).ok()).and_then(|n| self.vm.streams().id(n))
                .ok_or_else(|| Fault::Error("call-interactively's saved stream is gone".into()))?;
            self.vm.restore_command_context(stream, values).map_err(Fault::Error)
        }
        /// The current input stream's number (`Vm::input_stream_current`).
        pub(crate) fn input_stream_current(&self) -> usize {
            self.vm.input_stream_current()
        }
        /// A new input stream: its number (`Vm::input_stream_open`).
        pub(crate) fn input_stream_open(&mut self) -> std::result::Result<usize, Fault> {
            self.vm.input_stream_open().map_err(Fault::Error)
        }
        /// Make input stream N current: the previous one's number
        /// (`Vm::input_stream_select`).
        pub(crate) fn input_stream_select(&mut self, n: usize) -> std::result::Result<usize, Fault> {
            self.vm.input_stream_select(n).map_err(Fault::Error)
        }
        /// Write the stream's command keys (`Streams::store`).
        pub(crate) fn store_command_keys(&mut self, store: crate::command_loop::Store<'_>) {
            self.vm.store_stream(store);
        }
        pub(crate) fn current_message(&mut self) -> super::Out {
            self.vm.current_message().map_err(Fault::Error)
        }
        pub(crate) fn echo_current(&mut self) -> bool {
            self.vm.echo_current()
        }
        /// The automatic collection's trigger (`Vm::collection_budget').
        pub(crate) fn collection_budget(&self) -> (f64, f64) {
            self.vm.collection_budget()
        }
        /// `memory-use-counts': (CONSES FLOATS VECTOR-CELLS SYMBOLS STRING-CHARS INTERVALS STRINGS).
        pub(crate) fn consed(&self) -> [u64; 7] {
            let c = &self.vm.allocation.consed;
            let symbols = self.vm.slots.len() as u64 + c.reused_symbols;
            [c.conses, c.floats, c.vector_cells, symbols, c.string_chars, 0, c.strings]
        }
        /// `Vm::collection_share'.
        pub(crate) fn collection_share(&self) -> f64 {
            self.vm.collection_share()
        }
        pub(crate) fn set_font_alternative_families(&mut self, raw: Value, names: Vec<Vec<String>>) {
            let slot = self.vm.slot(super::FONT_ALTERNATIVE_FAMILIES);
            self.vm.set_var(slot, raw);
            self.vm.display_state.set_font_alternative_families(names);
        }
        pub(crate) fn set_font_alternative_registries(&mut self, raw: Value) {
            let slot = self.vm.slot(super::FONT_ALTERNATIVE_REGISTRIES);
            self.vm.set_var(slot, raw);
            self.vm.display_state.free_realized_faces();
        }
        /// xdisp.c safe_calln (see `Vm::safe_call').
        pub(crate) fn safe_call(&mut self, function: Value, args: &[Value]) -> Value {
            // REENTRY(safe_call, held): a leaf: its engine is not suspended
            self.vm.safe_call(function, args)
        }
        /// What a function `:height' of the face NAME came to, None for none.
        pub(crate) fn note_face_height(&mut self, name: String, height: Option<i64>) {
            match height {
                Some(height) => { self.vm.display_state.face_heights.insert(name, height); }
                None => { self.vm.display_state.face_heights.remove(&name); }
            }
        }
        /// A DOC file, read and indexed once per path and modification time.
        pub(crate) fn doc_file_read(&mut self, path: &std::path::Path) -> Option<std::sync::Arc<crate::prim::prims::doc::DocFile>> {
            let modified = crate::host::metadata(path).and_then(|m| m.modified()).ok()?;
            if let Some((cached, at, file)) = &self.vm.doc_file && cached == path && *at == modified {
                return Some(file.clone());
            }
            let file = std::sync::Arc::new(crate::prim::prims::doc::DocFile::new(crate::host::read_file(path).ok()?));
            self.vm.doc_file = Some((path.to_path_buf(), modified, file.clone()));
            Some(file)
        }
        pub(crate) fn idle_since(&self) -> Option<std::time::Instant> { self.vm.idle_since }
        pub(crate) fn redisplay_since_mark(&self) -> Option<Option<u64>> { self.vm.redisplay_since_mark }
        pub(crate) fn set_redisplay_since_mark(&mut self, mark: Option<Option<u64>>) { self.vm.redisplay_since_mark = mark; }
        pub(crate) fn set_idle_since(&mut self, since: Option<std::time::Instant>) {
            self.vm.idle_since = since;
            crate::compiled_lisp::note_idle(since);
        }
        pub(crate) fn local_zone(&self) -> crate::LocalZone { self.vm.local_zone.clone() }
        pub(crate) fn recent_keys(&mut self, include_commands: bool) -> Value { self.vm.recent_keys_value(include_commands) }
        pub(crate) fn record_recent_key(&mut self, value: Value, command: bool) { self.vm.record_recent_value(value, command) }
        pub(crate) fn clear_recent_keys(&mut self) { self.vm.recent_keys.clear() }
        pub(crate) fn lossage_limit(&self) -> usize { self.vm.lossage_limit() }
        pub(crate) fn set_lossage_limit(&mut self, limit: usize) { self.vm.set_lossage_limit(limit) }
        pub(crate) fn set_local_zone(&mut self, zone: crate::LocalZone) {
            self.vm.local_zone = zone;
            self.vm.zone_cache = None;
        }
        /// The zone rule last read for RULE from a file of identity FILE
        /// (`Vm::zone_cache`).
        pub(crate) fn cached_zone(&self, rule: Option<&str>, file: Option<(i64, i64, u64)>) -> Option<std::sync::Arc<crate::prim::prims::time::ZoneRule>> {
            self.vm.zone_cache.as_ref().filter(|(cached, at, _)| cached.as_deref() == rule && *at == file).map(|(_, _, zone)| zone.clone())
        }
        pub(crate) fn cache_zone(&mut self, rule: Option<String>, file: Option<(i64, i64, u64)>, zone: std::sync::Arc<crate::prim::prims::time::ZoneRule>) {
            self.vm.zone_cache = Some((rule, file, zone));
        }
        /// WRITE from this leaf (`Vm::write_from_native'). A failure comes back
        /// only from a write made at once: with no engine to complete the
        /// leaf, a watcher's signal stays pending as itself and a `throw',
        /// which the leaf cannot carry out, is refused by name.
        pub(crate) fn write(&mut self, write: crate::watchers::NativeWrite) -> std::result::Result<(), Fault> {
            // REENTRY(write_from_native, held): a native writer: queued for its engine's completion, or, with no engine to complete it, its watchers hold collection (rooted_write unset)
            self.vm.write_from_native(write).map_err(|fault| match fault {
                Fault::Error(text) => self.watcher_fault(text),
                fault => fault,
            })
        }
        fn watcher_fault(&mut self, text: String) -> Fault {
            match self.vm.mutator.propagated_escape {
                Some(crate::threaded::Escape::Signal(..) | crate::threaded::Escape::Error { .. }) => Fault::Escape,
                Some(crate::threaded::Escape::Throw(..)) => {
                    self.vm.mutator.propagated_escape = None;
                    Fault::Error("VM2 throw out of a variable watcher of a native write is unsupported".into())
                }
                _ => Fault::Error(text),
            }
        }
        /// A VM-owned Lisp value kept in the internal symbol NAME's value
        /// cell ("#:vm2-..."), rooted like every symbol value; None unset.
        pub(crate) fn internal_value(&mut self, name: &str) -> Option<Value> {
            let slot = self.vm.slot(name);
            Some(self.vm.var(slot)).filter(|&v| v != Value::UNBOUND)
        }
        pub(crate) fn set_internal_value(&mut self, name: &str, value: Value) {
            let slot = self.vm.slot(name);
            self.vm.set_var(slot, value);
        }
        /// Fget: SYMBOL's KEY property, read as `symbol-plist' reads it.
        pub(crate) fn symbol_property(&mut self, symbol: Value, key: Value) -> std::result::Result<Value, Fault> {
            let plist = self.observed_symbol_plist(symbol)?;
            Ok(self.vm.plist_lookup(plist, key))
        }
        pub(crate) fn put_symbol_property(&mut self, symbol: Value, key: Value, value: Value) -> std::result::Result<(), Fault> {
            self.vm.put_symbol_property(symbol, key, value).map(|_| ()).map_err(Fault::Error)
        }
        /// Findirect_variable: the end of SYMBOL's variable alias chain.
        pub(crate) fn indirect_variable_symbol(&self, symbol: Value) -> std::result::Result<Value, Fault> {
            let slot = self.symbol_slot(symbol)?;
            Ok(Value::reference(self.vm.indirect_variable(slot) + 1, 7))
        }
        pub(crate) fn trapped_variable(&self, symbol: Value) -> std::result::Result<bool, Fault> {
            let slot = self.symbol_slot(symbol)?;
            Ok(self.vm.variable_trapped(self.vm.indirect_variable(slot)))
        }
        /// xfaces.c clear_face_cache with face_change: realize every face
        /// afresh and republish every window.
        pub(crate) fn clear_face_cache(&mut self) {
            self.vm.display_state.faces_changed();
            self.vm.display_state.free_realized_faces();
        }
        pub(crate) fn request_redisplay(&mut self) {
            self.vm.display_state.free_realized_faces();
        }
        pub(crate) fn trap_variable(&mut self, symbol: Value, trapped: bool) -> std::result::Result<(), Fault> {
            let slot = self.symbol_slot(symbol)?;
            let base = self.vm.indirect_variable(slot);
            self.vm.set_variable_trapped(base, trapped);
            Ok(())
        }
        pub(crate) fn set_font_selection_order(&mut self, order: [romacs_layout_input::FontSelectionAttribute; 4]) {
            self.vm.display_state.set_font_selection_order(order);
        }
        pub(crate) fn decode_buffer(&mut self, value: Value) -> std::result::Result<Value, Fault> {
            if value == Value::NIL {
                let index = self.vm.buffer_index().map_err(|e| Fault::Error(e.to_string()))?;
                return Ok(Value::reference(index + 1, 0));
            }
            if !matches!(self.kind(value), Kind::Buffer | Kind::ByteBuffer) {
                return Err(Fault::Wrong("bufferp", value));
            }
            Ok(value)
        }
        /// A line boundary without moving point (GNU editfns.c).
        pub fn line_boundary_position(&mut self, count: Value, end: bool) -> super::Out {
            let byte = self.line_boundary_byte(count, end)?;
            self.position_of_byte(byte)
        }
        /// The position of byte BYTE of the current buffer's text.
        pub(crate) fn position_of_byte(&mut self, byte: usize) -> super::Out {
            let index = self.vm.buffer_index().map_err(Fault::Error)?;
            let position = match &self.vm.objects[index] {
                data::Object::Buffer(b) => b.char_of_byte(crate::coordinates::ByteOffset(byte)).map_err(Fault::Error)?.0,
                _ => byte,
            };
            Value::integer(position as i64 + 1).map_err(Fault::Error)
        }
        /// `line_boundary_position' as the byte offset of the current buffer's text.
        pub(crate) fn line_boundary_byte(&mut self, count: Value, end: bool) -> std::result::Result<usize, Fault> {
            // CHECK_INTEGER: a bignum counts past either end of the buffer.
            let count = if count == Value::NIL { 1 } else if let Some(n) = count.integer_value() { n } else {
                match self.bigint_value(count) {
                    Some(n) if n.sign() == num_bigint::Sign::Minus => Value::MIN_FIXNUM,
                    Some(_) => Value::MAX_FIXNUM,
                    None => return Err(Fault::Wrong("integerp", count)),
                }
            };
            let text = self.vm.current_text().map_err(Fault::Error)?;
            let (point, range) = (text.point().0, text.accessible());
            let (low, high) = (range.start.0, range.end.0);
            // editfns.c eol: find_before_next_newline (PT, 0, N - (N <= 0)):
            // the COUNTth newline from point, or the accessible end when
            // there are fewer; bol: the start of the line COUNT - 1 lines on.
            Ok(if end { crate::prim::line_end_after(&text, low, high, point, count - i64::from(count <= 0)) }
                else { crate::prim::line_beginning(&text, low, high, point, count.saturating_sub(1)) })
        }
        /// Point of the current buffer as a 1-based character position.
        pub(crate) fn point(&mut self) -> std::result::Result<i64, Fault> {
            self.vm.current_text().and_then(crate::text_access::TextRef::pt).map_err(Fault::Error)
        }
        /// The interactive spec a compiled closure was created with (GNU's
        /// CLOSURE_INTERACTIVE slot), as `(SPEC . THUNK)`: THUNK evaluates a
        /// non-string SPEC in the closure's own lexical environment, or is nil.
        /// VM2 closures have no such slot, so the compiler registers it in a
        /// key-weak `eq` table held by an ordinary traced variable slot. The
        /// entry holds the slot's value as GNU makes it: SPEC, or
        /// `[SPEC MODES]' for a command with modes.
        pub(crate) fn interactive_spec(&mut self, closure: Value) -> Option<(Value, Value)> {
            let (form, thunk) = self.vm.interactive_entry(closure)?;
            Some((self.vector_get(form, Value::integer(0).unwrap()).unwrap_or(form), thunk))
        }
        /// The MODES of a closure's `(interactive SPEC . MODES)', or nil.
        pub(crate) fn interactive_modes(&mut self, closure: Value) -> Value {
            let Some((form, _)) = self.vm.interactive_entry(closure) else { return Value::NIL };
            self.vector_get(form, Value::integer(1).unwrap()).unwrap_or(Value::NIL)
        }
        pub(crate) fn closure_document(&self, closure: Value) -> Value {
            closure.index_if(4).and_then(|i| self.vm.closures.get(i))
                .map(|c| c.metadata.get(4).copied().unwrap_or(c.document)).unwrap_or(Value::NIL)
        }
        /// A closure's (REQUIRED, POSITIONAL, REST) parameter counts.
        pub(crate) fn closure_arity(&self, closure: Value) -> Option<(usize, usize, bool)> {
            let c = self.vm.closures.get(closure.index_if(4)?)?;
            let f = self.vm.functions.get(c.function)?;
            Some((f.required, f.arity, f.rest))
        }
        pub(crate) fn set_interactive_spec(&mut self, closure: Value, spec: Value, thunk: Value) -> std::result::Result<(), Fault> {
            self.vm.register_interactive_spec(closure, spec, thunk).map_err(Fault::Error)
        }
        pub(crate) fn lifecycle_buffer(&mut self, arg: Value, create: bool, inhibit: bool) -> std::result::Result<(Value, bool), Fault> {
            if matches!(self.kind(arg), Kind::Buffer | Kind::ByteBuffer) { return Ok((arg, false)); }
            let name = self.vm.buffer_name_text(arg).ok_or_else(|| Fault::Wrong("stringp", arg))?;
            if !create {
                return self.vm.named_buffer(&name).map(|buffer| (buffer, false))
                    .ok_or_else(|| Fault::Error(format!("No buffer named {name}")));
            }
            let (buffer, created) = self.vm.get_or_make_buffer(name).map_err(|error| {
                match self.vm.mutator.propagated_escape.take() {
                    Some(crate::threaded::Escape::Signal(condition, data)) => Fault::Signal(condition, data),
                    Some(crate::threaded::Escape::Error { condition, object, .. }) => {
                        let (_, data) = self.vm.cons_pair(object).expect("normalized signal object");
                        Fault::Signal(condition, data)
                    }
                    escape => {
                        self.vm.mutator.propagated_escape = escape;
                        Fault::Error(error)
                    }
                }
            })?;
            if !created { return Ok((buffer, false)); }
            self.vm.buffer_state_mut(buffer).map_err(Fault::Error)?.inhibit_buffer_hooks = inhibit;
            Ok((buffer, true))
        }
        pub(crate) fn kill_buffer(&mut self, buffer: Value) -> std::result::Result<(), Fault> {
            self.vm.kill_buffer_model(buffer).map_err(Fault::Error)
        }
        /// `save-excursion` begins: its marker, recorded where it is made
        /// for `backtrace-eval`'s unrewind (`Backtrace::excursions`).
        pub(crate) fn save_excursion_data(&mut self) -> std::result::Result<Value, Fault> {
            let marker = self.vm.save_excursion_data().map_err(Fault::Error)?;
            // The excursion is its caller's: not this primitive's own
            // activation, when the call recorded one.
            let natives = &self.vm.mutator.backtrace.frames;
            let own = natives.last().is_some_and(|native| crate::prim::name(native.function) == Some("romacs--save-excursion"));
            let mut at = self.vm.backtrace_top();
            if own { at = self.vm.backtrace_step(at).map_or(at, |(_, below)| below); }
            let dynamic = self.vm.mutator.dynamic.len();
            // `backtrace-eval` and the restore read it: a frame without windows records none.
            let window = self.vm.excursion_window().unwrap_or(Value::NIL);
            self.vm.mutator.backtrace.excursion_begin(marker, window, at, dynamic);
            Ok(marker)
        }
        pub(crate) fn restore_excursion_data(&mut self, data: Value) -> std::result::Result<Value, Fault> {
            let window = self.vm.mutator.backtrace.excursion_end(data);
            let buffer = self.vm.restore_excursion_data(data).map_err(Fault::Error)?;
            self.vm.restore_excursion_window(window, buffer).map_err(Fault::Error)?;
            Ok(buffer)
        }
        pub(crate) fn save_restriction_data(&mut self) -> std::result::Result<Value, Fault> {
            self.vm.save_restriction_data().map_err(Fault::Error)
        }
        pub(crate) fn restore_restriction_data(&mut self, data: Value) -> std::result::Result<(), Fault> {
            self.vm.restore_restriction_data(data).map_err(Fault::Error)
        }
        /// BUFFER's state, None for any other object: no error is made.
        pub(crate) fn buffer_state(&self, buffer: Value) -> Option<&crate::bytes::BufferState> {
            match self.vm.object_if(buffer)? {
                data::Object::Buffer(b) => Some(&b.state),
                data::Object::ByteBuffer(b) => Some(&b.state),
                _ => None,
            }
        }
        #[inline(always)]
        pub fn pair(&self, v: Value) -> Option<(Value, Value)> {
            if v.tag() != 3 { return None; }
            // A match, not `or_else': the closure would not inline here.
            match self.vm.private_cons(v) {
                Some(pair) => Some(pair),
                None => self.vm.cons_pair(v).ok(),
            }
        }
        #[inline(always)]
        pub fn cons(&mut self, car: Value, cdr: Value) -> Value {
            self.vm.alloc_cons(car, cdr)
        }
        /// ENCODE_FILE: the host bytes of the file name VALUE.
        pub fn file_name_bytes(&self, value: Value) -> std::result::Result<Vec<u8>, Fault> {
            self.vm.file_name_bytes(value).ok_or_else(|| Fault::Wrong("stringp", value))
        }
        /// The model's name for the buffer name string VALUE.
        pub fn buffer_name_text(&self, value: Value) -> std::result::Result<String, Fault> {
            self.vm.buffer_name_text(value).ok_or_else(|| Fault::Wrong("stringp", value))
        }
        /// The Lisp string of the model's buffer name NAME.
        pub fn buffer_name_value(&mut self, name: &str) -> Value {
            self.vm.buffer_name_value(name)
        }
        pub fn buffer_name_exists(&self, name: &str) -> bool {
            (name == "*scratch*" && self.vm.scratch_unmade()) || self.vm.buffer_name_slot(name)
                .is_some_and(|slot| {
                    self.vm.buffer_state(self.vm.var(slot)).ok()
                        .is_some_and(|state| state.live && state.name.as_deref() == Some(name))
                })
        }
        /// GNU concat2 retains NAME's text properties, not those of IGNORE.
        pub fn buffer_name_string(&mut self, name: Value, bytes: Vec<u8>, multibyte: bool) -> Value {
            let properties = match self.vm.object_if(name) {
                Some(data::Object::String(s) | data::Object::RawString(s)) => Some(s.properties.clone()),
                _ => None,
            };
            if let Some(properties) = properties.filter(|p| !p.is_empty()) {
                let mut string = data::LispString::from_bytes(bytes, multibyte);
                let len = string.bytes().len();
                string.properties = properties.into_for_len(len);
                let string = Box::new(string);
                let object = if string.is_utf8() { data::Object::String(string) }
                    else { data::Object::RawString(string) };
                self.vm.allocate_object(object)
            } else {
                self.vm.make_lisp_string(bytes, multibyte)
            }
        }
        pub fn string(&mut self, text: &str) -> Value {
            self.vm
                .allocate_object(data::Object::String(Box::new(data::LispString::new(text))))
        }
        /// keymap.c's flush of where_is_cache (`Vm::note_keymap_change').
        pub(crate) fn note_keymap_change(&mut self) {
            self.vm.note_keymap_change();
        }
        pub(crate) fn keymap_generation(&self) -> u64 {
            self.vm.keymap_generation()
        }
        /// Whether `string_view`, `string_bytes` and the other text readers
        /// accept V, with nothing copied and no error built: `is_string`, and
        /// for an executable-image string, its pages readable and its text
        /// valid.
        pub fn is_readable_string(&self, v: Value) -> bool {
            self.vm.str_view(v).is_some()
        }
        /// String V's text, borrowed: nothing copied, None for a value that
        /// is no readable string (`is_readable_string`).
        #[inline(always)]
        pub(crate) fn string_ref(&self, v: Value) -> Option<crate::lstring::StrView<'_>> {
            self.vm.str_view(v)
        }
        pub fn string_view(
            &self,
            v: Value,
        ) -> std::result::Result<crate::lstring::OwnedStr, Fault> {
            self.vm
                .str_view(v)
                .map(|view| view.to_owned())
                .ok_or_else(|| Fault::Wrong("stringp", v))
        }
        /// String V's text from character FROM on, through its own cursor
        /// (`Vm::str_view_from`), borrowed.
        pub(crate) fn string_view_from(&self, v: Value, from: usize) -> std::result::Result<crate::lstring::StrView<'_>, Fault> {
            self.vm.str_view_from(v, from).ok_or_else(|| Fault::Wrong("stringp", v))
        }
        /// String V's length in characters and whether it is multibyte, with
        /// nothing copied.
        pub(crate) fn string_shape(&self, v: Value) -> std::result::Result<(usize, bool), Fault> {
            self.vm.str_view(v).map(|view| (view.chars, view.multibyte)).ok_or_else(|| Fault::Wrong("stringp", v))
        }
        /// The character at index N of string V, read through the string's
        /// own cursor (`Vm::str_view_from`), with nothing copied; None past
        /// the end.
        pub(crate) fn string_char(&self, v: Value, n: usize) -> std::result::Result<Option<u32>, Fault> {
            Ok(self.vm.str_view_from(v, n).ok_or_else(|| Fault::Wrong("stringp", v))?.chars().next())
        }
        /// GNU string-lessp's order, compared in place: a symbol orders by
        /// its name, a string by its characters.
        pub(crate) fn string_order(&self, a: Value, b: Value) -> std::result::Result<std::cmp::Ordering, Fault> {
            self.with_text(a, |a| self.with_text(b, |b| a.chars().cmp(b.chars())))?
        }
        /// GNU string-equal's test (fns.c:339) on V and W as text, a symbol by
        /// its name: the same character count, byte count and bytes, read in
        /// place, with nothing copied but an escaped symbol name's decoding.
        pub(crate) fn string_equal(&self, v: Value, w: Value) -> std::result::Result<bool, Fault> {
            self.with_text(v, |a| self.with_text(w, |b| (a.chars, a.bytes) == (b.chars, b.bytes)))?
        }
        /// F of V's text, read where it lies: a symbol's name as `symbol-name'
        /// gives it (`read_symbol_name'), or a string's.
        pub(crate) fn with_text<R>(&self, v: Value, f: impl FnOnce(crate::lstring::StrView<'_>) -> R) -> std::result::Result<R, Fault> {
            // A string first: the common case, and no symbol is one.
            if let Some(view) = self.vm.str_view(v) { return Ok(f(view)); }
            match self.symbol_key(v) {
                Some(key) => Ok(self.read_symbol_name(v, key, f)),
                None => Err(Fault::Wrong("stringp", v)),
            }
        }
        /// V's key when it is a symbol (`nil' and `t' too): its name, escaped
        /// where it is not Unicode text (`symkey'), so read through
        /// `read_symbol_name' wherever it is compared as text.
        pub(crate) fn symbol_key(&self, v: Value) -> Option<&str> {
            if v == Value::NIL { Some("nil") } else if v == Value::TRUE { Some("t") }
                else { self.symbol_index(v).map(|slot| self.vm.symbol_names[slot].as_str()) }
        }
        /// F of symbol V's name, KEY its key, as `symbol-name' gives it: an
        /// ASCII key as itself; else the string an obarray or `make-symbol'
        /// kept, else the name KEY stands for (`symkey::with_name').  The one place a symbol's
        /// name is read as text to compare it: string=, string-lessp,
        /// string-version-lessp and string-collate-equalp reach it through
        /// `with_text', assoc-string and Fcompare_strings' other callers
        /// through `with_compared', and value< directly.
        pub(crate) fn read_symbol_name<R>(&self, v: Value, key: &str, f: impl FnOnce(crate::lstring::StrView<'_>) -> R) -> R {
            if key.is_ascii() {
                return f(crate::lstring::StrView { bytes: key.as_bytes(), chars: key.len(), multibyte: true });
            }
            let saved = self.vm.kept_symbol_name(v);
            if let Some(view) = saved.and_then(|name| self.vm.str_view(name)) { return f(view); }
            crate::symkey::with_name(key, f)
        }
        /// Whether the current buffer's text is multibyte (a unibyte buffer
        /// is a byte buffer), as `enable-multibyte-characters' says.
        pub(crate) fn buffer_multibyte(&mut self) -> std::result::Result<bool, Fault> {
            let i = self.vm.buffer_index().map_err(Fault::Error)?;
            Ok(matches!(self.vm.objects[i], data::Object::Buffer(_)))
        }
        /// Owned word flags from the current syntax table, ignoring text
        /// syntax properties as GNU's string case conversion does.
        pub(crate) fn casing_word_flags(&mut self, codes: &[u32], defaults: &[u8]) -> std::result::Result<Vec<bool>, Fault> {
            use romacs_regex::SyntaxClass;
            let slot = self.vm.known_captured(crate::known::Known::CaseSymbolsAsWords);
            let value = self.vm.variable_value(slot).map_err(Fault::Error)?;
            let symbols = value != Value::NIL && value != Value::UNBOUND;
            let i = self.vm.buffer_index().map_err(Fault::Error)?;
            let table = match &self.vm.objects[i] {
                data::Object::Buffer(b) => b.syntax_table,
                data::Object::ByteBuffer(b) => b.syntax_table,
                _ => unreachable!("buffer_index validates"),
            };
            let [table, standard] = self.syntax_tables(table).map(|table| self.vm.char_table_reader(table));
            let lookup = |table: &crate::char_table::TableReader<'_>, code| table.get(code).ok().map(|entry| self.vm.syntax_entry_class(entry));
            Ok(codes.iter().zip(defaults).map(|(&code, &default)| {
                let class = lookup(&table, code)
                    .or_else(|| lookup(&standard, code))
                    .unwrap_or(match default { 1 => SyntaxClass::Word, 2 => SyntaxClass::Symbol, _ => SyntaxClass::Punctuation });
                class == SyntaxClass::Word || (symbols && class == SyntaxClass::Symbol)
            }).collect())
        }
        /// syntax_prefix_flag_p of each of CODES in the current buffer's
        /// syntax table, as casing a buffer region reads it.
        pub(crate) fn casing_prefix_flags(&mut self, codes: &[u32]) -> std::result::Result<Vec<bool>, Fault> {
            let i = self.vm.buffer_index().map_err(Fault::Error)?;
            let table = match &self.vm.objects[i] {
                data::Object::Buffer(b) => b.syntax_table,
                data::Object::ByteBuffer(b) => b.syntax_table,
                _ => unreachable!("buffer_index validates"),
            };
            let [table, standard] = self.syntax_tables(table).map(|table| self.vm.char_table_reader(table));
            let code_of = |table: &crate::char_table::TableReader<'_>, code: u32| table.get(code).ok()
                .and_then(|entry| self.vm.cons_pair(entry).ok()).and_then(|(n, _)| n.integer_value());
            Ok(codes.iter().map(|&code| {
                let entry = code_of(&table, code).or_else(|| code_of(&standard, code));
                entry.is_some_and(|n| (n >> 20) & 1 != 0)
            }).collect())
        }
        /// TABLE, a buffer's syntax table or nil, and the standard syntax
        /// table once it is made, each ready to read flat: a reader of
        /// what is no table gives no entry.
        fn syntax_tables(&mut self, table: Value) -> [Value; 2] {
            let standard = self.vm.names.get("#:vm2-standard-syntax").map_or(Value::NIL, |&slot| self.vm.var(slot));
            self.vm.flatten_table(table);
            self.vm.flatten_table(standard);
            [table, standard]
        }
        pub fn make_string(&mut self, bytes: impl Into<data::StrBytes>, multibyte: bool) -> Value {
            self.vm.make_lisp_string(bytes, multibyte)
        }
        pub fn make_multibyte_string(&mut self, bytes: impl Into<data::StrBytes>, chars: usize, utf8: bool) -> Value {
            self.vm.make_multibyte_lisp_string(bytes, chars, utf8)
        }
        pub fn byte_string(&mut self, bytes: &[u8]) -> Value {
            self.vm.byte_string(bytes)
        }
        /// Owned Unicode text; non-ASCII unibyte data requires `string_bytes`.
        pub fn string_text(&self, v: Value) -> std::result::Result<String, Fault> {
            self.vm
                .str_view(v)
                .ok_or_else(|| Fault::Wrong("stringp", v))?
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| Fault::NotUnicode(v))
        }
        /// Owned storage bytes (UTF-8 for multibyte strings, raw for unibyte).
        pub fn string_bytes(&self, v: Value) -> std::result::Result<Vec<u8>, Fault> {
            self.vm
                .str_view(v)
                .map(|view| view.bytes().to_vec())
                .ok_or_else(|| Fault::Wrong("stringp", v))
        }
        /// GNU `fetch_string_char_advance` at byte offset AT of the string V
        /// as it is NOW, without copying it: the raw byte on unibyte storage,
        /// STRING_CHAR on multibyte. Returns the code and its byte width, or
        /// None when V is no longer a string or AT is not the start of a
        /// whole character in it. A caller that saved AT across Lisp gets
        /// None, never a panic, if that Lisp changed the string's bytes.
        pub fn string_char_at(&self, v: Value, at: usize) -> Option<(u32, usize)> {
            let view = self.vm.str_view(v)?;
            let bytes = view.bytes().get(at..).filter(|b| !b.is_empty())?;
            if !view.is_multibyte() {
                return Some((u32::from(bytes[0]), 1));
            }
            let width = match bytes[0] {
                0x00..=0x7f => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                0xf8 => 5,
                _ => return None,
            };
            let whole = bytes.get(..width)?;
            whole[1..].iter().all(|b| b & 0xc0 == 0x80).then(|| crate::lstring::string_char(whole))
        }
        pub(crate) fn concat_part(&self, value: Value) -> Option<ConcatPart<'_>> {
            match self.vm.object_if(value) {
                Some(data::Object::String(s) | data::Object::RawString(s)) => Some(ConcatPart {
                    bytes: s.bytes(), chars: s.len(), multibyte: s.is_multibyte(),
                    ascii: s.is_ascii(), utf8: s.is_utf8(), properties: Some(&s.properties),
                }),
                Some(data::Object::Bytes(bytes)) => Some(ConcatPart {
                    bytes, chars: bytes.len(), multibyte: false, ascii: false, utf8: false, properties: None,
                }),
                None => self.vm.str_view(value).map(|view| ConcatPart {
                    bytes: view.bytes(), chars: view.len(), multibyte: view.is_multibyte(),
                    ascii: !view.is_multibyte(), utf8: true, properties: None,
                }),
                _ => None,
            }
        }
        pub(crate) fn concat_stop_due(&self) -> bool {
            self.vm.own_stop_due()
        }
        pub(crate) fn concat_result(&mut self, string: data::LispString) -> Value {
            let object = string.into_concat_object(self.vm);
            self.vm.allocate_object(object)
        }

        pub fn concat_ascii(&mut self, args: &[Value]) -> Option<Value> {
            self.concat_ascii_joined::<false>(args, None).unwrap_or_else(|_| unreachable!())
        }
        /// Join ASCII parts, or return None to use concat's general path.
        /// The result-list caller can stop while assembling its long output.
        pub fn concat_ascii_joined<const POLL: bool>(&mut self, args: &[Value], separator: Option<Value>)
            -> std::result::Result<Option<Value>, Fault> {
            use crate::quit::{KERNEL_CHUNK, POLL_STEPS};
            let part = |value| self.concat_part(value).filter(|part| part.ascii)
                .map(|part| (part.bytes, part.properties));
            let separator = match separator {
                Some(value) => {
                    let Some(separator) = part(value) else { return Ok(None); };
                    separator
                }
                None => (&[][..], None),
            };
            let mut size = separator.0.len().saturating_mul(args.len().saturating_sub(1));
            for (index, &arg) in args.iter().enumerate() {
                if POLL && index != 0 && index.is_multiple_of(POLL_STEPS as usize) && self.vm.own_stop_due() {
                    self.quittable(Self::native_poll)?;
                    return Ok(None);
                }
                let Some((text, _)) = part(arg) else { return Ok(None); };
                size = size.saturating_add(text.len());
            }
            let mut bytes = data::StrBytes::with_capacity(size);
            let mut properties = data::StringProperties::default();
            let mut append = |(text, props): (&[u8], Option<&data::StringProperties>)| {
                if let Some(props) = props.filter(|props| !props.is_empty()) { properties.append_at(bytes.len(), props); }
                if POLL && text.len() > KERNEL_CHUNK {
                    for (index, chunk) in text.chunks(KERNEL_CHUNK).enumerate() {
                        if index != 0 && self.vm.own_stop_due() { return false; }
                        bytes.extend_from_slice(chunk);
                    }
                } else {
                    bytes.extend_from_slice(text);
                }
                true
            };
            for (index, &arg) in args.iter().enumerate() {
                if index > 0 && ((POLL && index.is_multiple_of(POLL_STEPS as usize) && self.vm.own_stop_due())
                    || !append(separator))
                    || !append(part(arg).expect("validated ASCII argument"))
                {
                    self.quittable(Self::native_poll)?;
                    return Ok(None);
                }
            }
            let mut string = data::LispString::from_ascii(bytes, false);
            let len = string.bytes().len();
            string.properties = properties.into_for_len(len);
            Ok(Some(self.concat_result(string)))
        }
        pub fn clear_string(&mut self, value: Value) -> std::result::Result<Value, Fault> {
            if Vm::image_value(value) { return Err(self.read_only(value)); }
            self.vm.display_state.string_written(value.object_index().ok());
            let bytes=self.string_view(value)?.bytes.len();
            // The old text is wiped where it lies, not only replaced.
            let i = self.writable_object(value)?;
            let entry = self.vm.objects.unlogged_entry_mut(i);
            match entry {
                data::Object::String(string) | data::Object::RawString(string) => string.wipe(),
                data::Object::Bytes(old) => zeroize::Zeroize::zeroize(old),
                _ => {}
            }
            *entry = data::Object::Bytes(vec![0;bytes]);
            Ok(Value::NIL)
        }
        pub fn sxhash(&self, value: Value) -> Value {
            let hash = self.vm.public_sxhash::<false>(value).unwrap_or_else(|| unreachable!());
            Self::sxhash_fixnum(hash)
        }
        pub fn sxhash_quittable(&mut self, value: Value) -> super::Out {
            match self.vm.public_sxhash::<true>(value) {
                Some(hash) => Ok(Self::sxhash_fixnum(hash)),
                None => self.finish_sxhash_stop(value),
            }
        }
        #[cold]
        #[inline(never)]
        fn finish_sxhash_stop(&mut self, value: Value) -> super::Out {
            self.quittable(Self::native_poll)?;
            Ok(self.sxhash(value))
        }
        fn sxhash_fixnum(hash: u64) -> Value {
            Value::fixnum((hash & ((1u64 << 60) - 1)) as i64).unwrap_or_else(|| unreachable!())
        }
        pub fn string_to_syntax(&mut self, string: Value) -> super::Out {
            let description = self.string_view(string)?;
            Ok(match crate::regexp::parse_syntax_descriptor(&description).map_err(Fault::Error)? {
                None => Value::NIL,
                Some((code, matching)) => self.vm.regexp_syntax_entry(code,
                    matching.map_or(Value::NIL, |c| Value::integer(i64::from(c)).unwrap())),
            })
        }
        pub fn sxhash_eq(&mut self, value: Value) -> super::Out {
            const MASK: u64 = (1 << 60) - 1;
            if !matches!(value.tag(), 0 | 3 | 4 | 5) || value == Value::NIL {
                return Ok(Value::integer((value.0 & MASK) as i64).unwrap());
            }
            let slot = self.vm.slot("#:vm2-sxhash-eq");
            if self.vm.var(slot) == Value::UNBOUND {
                let table = hash::HashTable::new_local_bindings();
                let cell_value = self.vm.allocate_object(data::Object::HashTable(Box::new(table)));
                self.vm.set_var(slot, cell_value);
            }
            let table = self.vm.var(slot);
            if let Some(hash) = self.vm.declaration_hash_get(table, value).map_err(Fault::Error)? {
                return Ok(hash);
            }
            let counter = self.vm.slot("#:vm2-next-eq-hash");
            let hash = self.vm.var(counter).integer_value().unwrap_or(0);
            let value_hash = Value::integer(hash).map_err(Fault::Error)?;
            self.vm.set_var(counter, Value::integer(((hash as u64 + 1) & MASK) as i64).unwrap());
            self.vm.declaration_hash_put(table, value, value_hash).map_err(Fault::Error)?;
            Ok(value_hash)
        }
        pub fn fill_string(&mut self, value: Value, code: u32) -> std::result::Result<Value, Fault> {
            if Vm::image_value(value) { return Err(self.read_only(value)); }
            self.vm.display_state.string_written(value.object_index().ok());
            let view = self.string_view(value)?;
            let mut bytes = Vec::new();
            if view.multibyte {
                let mut encoded=[0;5]; let width=crate::lstring::char_string(code,&mut encoded);
                if width * view.chars != view.bytes.len() { return Err(Fault::Error("Attempt to change byte length of a string".into())); }
                for _ in 0..view.chars { bytes.extend_from_slice(&encoded[..width]); }
            } else { bytes.resize(view.chars, code as u8); }
            let old = self.object_mut(value)?;
            let properties = match old { data::Object::String(s) | data::Object::RawString(s) => Some(s.properties.clone()), _=>None };
            let mut string = data::LispString::from_bytes(bytes, view.multibyte);
            if let Some(mut properties) = properties {
                // Resize the original layers, retaining stamps, ordering and run identity.
                // After each resize, the following old character starts at the new offset.
                if !properties.is_empty() {
                    let mut byte = 0;
                    let new_width = if view.multibyte { string.bytes().len() / view.chars } else { 1 };
                    for code in view.chars() {
                        let old_width = if view.multibyte {
                            let mut encoded = [0; 5];
                            crate::lstring::char_string(code, &mut encoded)
                        } else { 1 };
                        if old_width != new_width {
                            properties.resize_character(byte..byte + old_width, new_width);
                        }
                        byte += new_width;
                    }
                }
                string.properties = properties;
            }
            *old = if !view.multibyte && matches!(old,data::Object::Bytes(_)) { data::Object::Bytes(string.bytes().to_vec()) }
                else if string.is_utf8() { data::Object::String(Box::new(string)) } else { data::Object::RawString(Box::new(string)) };
            Ok(value)
        }
        pub fn record(&mut self, values: Vec<Value>) -> std::result::Result<Value, Fault> {
            self.vm.allocate_record(values).map_err(Fault::Error)
        }
        pub fn record_type(&self, value: Value) -> Value {
            let Some(data::Object::Record(slots)) = self.vm.object_if(value) else { unreachable!() };
            let tag = slots[0];
            match self.vm.object_if(tag) {
                Some(data::Object::Record(class)) if class.len() > 1 => class[1],
                _ => tag,
            }
        }
        pub fn vector(&mut self, values: &[Value]) -> Value {
            self.vm
                .allocate_object(data::Object::Vector(values.to_vec()))
        }
        /// Allocate a vector that takes VALUES without copying (make-vector
        /// reserves fallibly, so a large vector is never held twice).
        pub fn vector_from(&mut self, values: Vec<Value>) -> Value {
            self.vm.allocate_object(data::Object::Vector(values))
        }
        /// GNU editfns.c Fpropertize: `Fcopy_sequence (STRING)` (bytes,
        /// multibyteness and existing text properties), then
        /// `Fadd_text_properties` over the whole copy, one property at a time
        /// in PROPERTIES order. A key already present keeps its place (its
        /// stamp) and takes the new value; a new key goes first, as
        /// textprop.c add_properties prepends it.
        pub fn propertized_copy(
            &mut self,
            string: Value,
            properties: &[(crate::properties::Key, Value)],
        ) -> std::result::Result<Value, Fault> {
            let view = self.string_ref(string).ok_or_else(|| Fault::Wrong("stringp", string))?;
            let mut copy = data::LispString::from_bytes(data::StrBytes::from_slice(view.bytes), view.multibyte);
            if let Some(data::Object::String(s) | data::Object::RawString(s)) = self.vm.object_if(string) {
                copy.properties = s.properties.clone();
            }
            let len = copy.bytes().len();
            if len > 0 && !properties.is_empty() {
                let uninterned = properties.iter().any(|(k, _)| self.vm.is_uninterned_key(*k));
                let pairs: Vec<_> = properties.iter().map(|&(k, v)| (crate::store_val::store_key(k), self.vm.intern_store_val(v), romacs_store::Typed::None)).collect();
                copy.properties.put_pairs(len, 0..len, &pairs, uninterned);
            }
            let object = self.vm.string_object(copy);
            Ok(self.vm.allocate_object(object))
        }
        /// A string of TEXT whose `face` is each run's value over its byte
        /// range (UTF-8 offsets), as `propertize' would give each piece.
        pub fn faced_text(&mut self, text: String, runs: &[(std::ops::Range<usize>, Value)]) -> Value {
            let multibyte = !text.is_ascii();
            let mut string = data::LispString::from_bytes(text.into_bytes(), multibyte);
            let len = string.bytes().len();
            for (range, face) in runs {
                string.properties.put_value(len, range.clone(), crate::properties::Key::FACE, *face, false, &mut self.vm.store_pool);
            }
            let object = self.vm.string_object(string);
            self.vm.allocate_object(object)
        }
        pub fn vector_values(&self, v: Value) -> std::result::Result<Vec<Value>, Fault> {
            match self.vm.object_if(v) {
                Some(data::Object::Vector(a)) => Ok(a.clone()),
                _ => Err(Fault::Wrong("vectorp", v)),
            }
        }
        /// `vectorp`: where `vector_len` and `vector_values` answer, with
        /// nothing copied and no error built.
        pub fn is_vector(&self, v: Value) -> bool {
            matches!(self.vm.object_if(v), Some(data::Object::Vector(_)))
        }
        pub fn vector_len(&self, v: Value) -> std::result::Result<usize, Fault> {
            match self.vm.object_if(v) {
                Some(data::Object::Vector(a)) => Ok(a.len()),
                _ => Err(Fault::Wrong("vectorp", v)),
            }
        }
        pub fn vector_get(&self, v: Value, index: Value) -> std::result::Result<Value, Fault> {
            let n = index
                .integer_value()
                .ok_or_else(|| Fault::Wrong("integerp", index))?;
            match self.vm.object_if(v) {
                Some(data::Object::Vector(a)) => usize::try_from(n)
                    .ok()
                    .and_then(|i| a.get(i).copied())
                    .ok_or_else(|| Fault::Range(v, index)),
                _ => Err(Fault::Wrong("vectorp", v)),
            }
        }
        pub fn vector_set(
            &mut self,
            v: Value,
            index: Value,
            value: Value,
        ) -> std::result::Result<Value, Fault> {
            let n = index
                .integer_value()
                .ok_or_else(|| Fault::Wrong("integerp", index))?;
            if !matches!(self.vm.object_if(v), Some(data::Object::Vector(_))) {
                return Err(Fault::Wrong("vectorp", v));
            }
            let object = self.writable_object(v)?;
            let slot = usize::try_from(n).map_err(|_| Fault::Range(v, index))?;
            self.vm.update_element(object, slot, value).map_err(|_| Fault::Range(v, index))?;
            Ok(value)
        }
        pub fn setcar(&mut self, v: Value, value: Value) -> std::result::Result<Value, Fault> {
            self.set_pair(v, value, true)
        }
        pub fn setcdr(&mut self, v: Value, value: Value) -> std::result::Result<Value, Fault> {
            self.set_pair(v, value, false)
        }
        fn set_pair(
            &mut self,
            v: Value,
            value: Value,
            car: bool,
        ) -> std::result::Result<Value, Fault> {
            // Image and frozen conses are readable, never writable.
            if Vm::image_value(v) && v.tag() == 3 {
                return Err(self.read_only(v));
            }
            let i = v
                .index_if(3)
                .filter(|&i| i < self.vm.conses.len())
                .ok_or_else(|| Fault::Wrong("consp", v))?;
            if car {
                self.vm.conses.set_car(i, value);
            } else {
                self.vm.conses.set_cdr(i, value);
            }
            Ok(value)
        }
        /// `read-from-string`'s START and END over STRING, as character indexes.
        pub(crate) fn read_range(&mut self, string: Value, start: Value, end: Value) -> std::result::Result<(usize, usize), Fault> {
            let len = self.vm.str_view(string).ok_or_else(|| Fault::Wrong("stringp", string))?.len() as i64;
            let index = |v: Value, default| {
                if v == Value::NIL { Ok(default) }
                else { v.as_integer().map_err(|_| Fault::Wrong("integerp", v)) }
            };
            let a = index(start, 0)?;
            let b = index(end, len)?;
            let a = if a < 0 { len + a } else { a };
            let b = if b < 0 { len + b } else { b };
            if a < 0 || b < a || b > len {
                return Err(Fault::Range3(string, start, end));
            }
            Ok((a as usize, b as usize))
        }
        /// What `read-from-string` returns for READ, begun at character
        /// START: (OBJECT . POSITION).
        pub(crate) fn string_read(&mut self, read: crate::reader::Read, start: usize) -> std::result::Result<Value, Fault> {
            let (value, end) = read.map_err(|(message, signal)| {
                if let Some((condition, data)) = signal { Fault::Signal(condition, data) }
                else if message.starts_with("end-of-file") { Fault::EndOfFile }
                else { Fault::ReadSyntax(message) }
            })?.map(|(value, _, end)| (value, end)).ok_or_else(|| Fault::EndOfFile)?;
            let position = Value::integer((start + end) as i64).map_err(Fault::Error)?;
            Ok(self.cons(value, position))
        }
        /// `read-from-string' with no permission, so calling no Lisp: no
        /// `\N{NAME}' by name. For leaves reading Romacs's own constant Lisp.
        pub fn read_from_string(&mut self, string: Value, start: Value, end: Value) -> std::result::Result<Value, Fault> {
            let (a, b) = self.read_range(string, start, end)?;
            let read = self.vm.read_string_unlent(string, a, b);
            self.string_read(read, a)
        }
        /// `read`'s STREAM: itself, or `standard-input`'s value for nil.
        pub(crate) fn read_stream(&mut self, stream: Value) -> std::result::Result<Value, Fault> {
            let stream = if stream == Value::NIL {
                let symbol = self.intern("standard-input");
                self.variable_value(symbol)?.unwrap_or(Value::TRUE)
            } else { stream };
            if stream == Value::TRUE {
                return Err(self.read_error("Reader interactive stdin is not wired"));
            }
            Ok(stream)
        }
        /// What `read` returns for READ from STREAM.
        pub(crate) fn stream_read(&mut self, read: crate::reader::Read, stream: Value) -> std::result::Result<Value, Fault> {
            let result = read.map_err(|(message, signal)| {
                if let Some((condition, data)) = signal { Fault::Signal(condition, data) }
                else if message.starts_with("end-of-file") { self.read_eof(stream) }
                else if message.starts_with("Reader ") || message.contains("stream is not wired") { self.read_error(&message) }
                else { Fault::ReadSyntax(message) }
            })?;
            match result {
                Some((value, _, _)) => Ok(value),
                None => Err(self.read_eof(stream)),
            }
        }
        fn read_error(&mut self, message: &str) -> Fault {
            let condition=self.vm.intern("error");
            let text=self.vm.make_lisp_string(message.as_bytes().to_vec(),true);
            let data=self.vm.list_value(&[text]);
            Fault::Signal(condition,data)
        }
        fn read_eof(&mut self, stream: Value) -> Fault {
            if matches!(self.vm.object_if(stream),Some(data::Object::Buffer(_)|data::Object::ByteBuffer(_))) {
                let condition=self.vm.intern("end-of-file");
                let data=self.vm.list_value(&[stream]);
                Fault::Signal(condition,data)
            }else{Fault::EndOfFile}
        }
        /// The registers of match group N, if it matched.
        pub(crate) fn match_group(&self, n: usize) -> Option<(usize, usize)> {
            self.vm.mutator.regexp.groups.get(n).copied().flatten()
        }
        pub fn translate_match_data(&mut self, delta: i64) {
            self.vm.regexp_translate_match_data(delta);
        }
        pub fn set_match_data(&mut self, list: Value, reseat: Value) -> std::result::Result<Value, Fault> {
            self.vm.regexp_set_match_data(list, reseat)
        }
        /// Owned integer payload: no arena borrow escapes the leaf boundary.
        pub fn bigint_value(&self, v: Value) -> Option<num_bigint::BigInt> { self.vm.bigint_value(v) }
        pub(crate) fn bignum_ref(&self, v: Value) -> Option<&crate::data::Bignum> { self.vm.bignum_ref(v) }
        pub(crate) fn int_ref(&self, v: Value) -> Option<crate::numbers::bignum_ops::IntRef<'_>> { self.vm.int_ref(v) }
        pub fn bigint(&mut self, n: num_bigint::BigInt) -> Value { self.vm.bigint(n) }
        pub fn float(&mut self, value: f64) -> Value { self.vm.allocate_float(value) }
        /// GNU `marker_position`: `None` if V is not a marker, `Some(None)`
        /// if it points nowhere, else its 1-based character position.
        pub fn marker_position(&self, v: Value) -> Option<Option<i64>> {
            if !matches!(self.vm.object_if(v), Some(data::Object::Marker(_))) {
                return None;
            }
            Some(self.vm.marker_position_value(v).ok().and_then(|p| p.integer_value()))
        }
        /// `floatp`: where `float_value` answers, with no error built.
        pub fn is_float(&self, v: Value) -> bool {
            matches!(self.vm.object_if(v), Some(data::Object::Float(_)))
        }
        pub fn float_value(&self, v: Value) -> std::result::Result<f64, Fault> {
            match self.vm.object_if(v) {
                Some(data::Object::Float(n)) => Ok(*n),
                _ => Err(Fault::Wrong("floatp", v)),
            }
        }
        pub fn eq(&self, a: Value, b: Value) -> bool {
            self.vm.lisp_eq(a, b)
        }
        pub fn eql(&self, a: Value, b: Value) -> bool {
            self.vm.eql(a, b)
        }
        /// `Vm::quick_cmp'.
        pub fn quick_compare(&self, a: Value, b: Value) -> Option<Option<std::cmp::Ordering>> {
            self.vm.quick_cmp(a, b)
        }
        /// Reuses GNU-compatible cycle/depth handling, preserving its typed errors.
        pub fn equal(&self, a: Value, b: Value) -> std::result::Result<bool, hash::HashFault> {
            self.vm.equal(a, b)
        }
        pub fn equal_including_properties(&self, a: Value, b: Value) -> std::result::Result<bool, hash::HashFault> {
            self.vm.equal_including_properties(a, b)
        }
        /// V's slot when it is a symbol other than nil and t, or one with
        /// position while `symbols-with-pos-enabled` is set; builds no error.
        #[inline]
        fn symbol_index(&self, v: Value) -> Option<usize> {
            v.index_if(7).or_else(|| self.vm.sympos_bare(v).index_if(7))
                .and_then(|i| i.checked_sub(1))
                .filter(|&i| i < self.vm.slots.len())
        }
        #[inline]
        fn symbol_slot(&self, v: Value) -> std::result::Result<usize, Fault> {
            self.symbol_index(v).ok_or_else(|| Fault::Wrong("symbolp", v))
        }
        pub(crate) fn symbol_name_ref(&self, v: Value) -> std::result::Result<&str, Fault> {
            let v = self.vm.sympos_bare(v);
            if v == Value::NIL || v == Value::TRUE { return Ok(if v == Value::NIL { "nil" } else { "t" }); }
            Ok(&self.vm.symbol_names[self.symbol_slot(v)?])
        }
        pub fn symbol_name(&self, v: Value) -> std::result::Result<String, Fault> {
            self.symbol_name_ref(v).map(str::to_owned)
        }
        /// Like GNU's JSON reader, every empty JSON array uses one vector.
        pub(crate) fn json_empty_vector(&mut self) -> Value {
            if self.vm.json_empty_vector == Value::NIL {
                self.vm.json_empty_vector = self.vector_from(Vec::new());
            }
            self.vm.json_empty_vector
        }
        /// Outermost saved default, before alias resolution (GNU eval.c:747).
        /// `None` means no saved binding; a saved void value is a condition.
        pub fn saved_default_cell(&mut self, v: Value) -> std::result::Result<Option<Value>, Fault> {
            if v == Value::NIL || v == Value::TRUE { return Ok(None); }
            let slot = self.symbol_slot(v)?;
            let Some(binding) = self.vm.default_toplevel_binding(slot) else { return Ok(None) };
            self.vm.tracked_saved(slot, binding, crate::world::Access::SavedRead);
            // HOST(dynamic:saved): saved-binding accessor: checks the tracking on the entry first (F2)
            let value = self.vm.mutator.dynamic[binding].1;
            if value == Value::UNBOUND { Err(Fault::VoidVariable(v)) } else { Ok(Some(value)) }
        }
        /// Update only the oldest saved default, leaving all active cells intact.
        pub fn saved_default_cell_set(&mut self, v: Value, value: Value) -> std::result::Result<bool, Fault> {
            if v == Value::NIL || v == Value::TRUE { return Ok(false); }
            let slot = self.symbol_slot(v)?;
            let Some(binding) = self.vm.default_toplevel_binding(slot) else { return Ok(false) };
            self.vm.tracked_saved(slot, binding, crate::world::Access::SavedWrite);
            self.vm.check_boolean_default(slot, value).map_err(Fault::Error)?;
            // HOST(dynamic:saved): saved-binding accessor: checks the tracking on the entry first (F2)
            self.vm.mutator.dynamic[binding].1 = value;
            Ok(true)
        }
        pub fn provide_feature(&mut self, feature: Value, subfeatures: Value) -> std::result::Result<(), Fault> {
            self.vm.provide_feature(feature, subfeatures)
        }
        /// The value saved by the oldest local let of V in BUFFER, if any.
        pub fn local_toplevel_cell(&mut self, v: Value, buffer: Value) -> std::result::Result<Option<Value>, Fault> {
            if v == Value::NIL || v == Value::TRUE { return Ok(None); }
            let slot = self.symbol_slot(v)?;
            let Some(binding) = self.vm.local_toplevel_binding(slot, buffer) else { return Ok(None) };
            self.vm.tracked_saved(slot, binding, crate::world::Access::SavedRead);
            // HOST(dynamic:saved): saved-binding accessor: checks the tracking on the entry first (F2)
            let value = self.vm.mutator.dynamic[binding].1;
            if value == Value::UNBOUND { Err(Fault::VoidVariable(v)) } else { Ok(Some(value)) }
        }
        /// Replace that saved value; false when there is no such let.
        pub fn local_toplevel_cell_set(&mut self, v: Value, buffer: Value, value: Value) -> std::result::Result<bool, Fault> {
            if v == Value::NIL || v == Value::TRUE { return Ok(false); }
            let slot = self.symbol_slot(v)?;
            let Some(binding) = self.vm.local_toplevel_binding(slot, buffer) else { return Ok(false) };
            self.vm.tracked_saved(slot, binding, crate::world::Access::SavedWrite);
            // HOST(dynamic:saved): saved-binding accessor: checks the tracking on the entry first (F2)
            self.vm.mutator.dynamic[binding].1 = value;
            Ok(true)
        }
        /// Resolve the current buffer's binding, including dynamic/local redirects.
        pub fn effective_cell(&mut self, v: Value) -> std::result::Result<Value, Fault> {
            if v == Value::NIL || v == Value::TRUE { return Ok(v); }
            let slot = self.symbol_slot(v)?;
            let value = self.vm.variable_value(slot).map_err(Fault::Error)?;
            if value == Value::UNBOUND { Err(Fault::VoidVariable(v)) } else { Ok(value) }
        }
        /// Raw/default value cell, not buffer-local variable resolution.
        pub fn default_cell(&mut self, v: Value) -> std::result::Result<Value, Fault> {
            if v == Value::NIL || v == Value::TRUE {
                return Ok(v);
            }
            let base = self.vm.indirect_variable(self.symbol_slot(v)?);
            let value = self.vm.default_value(base).map_err(Fault::Error)?;
            if value == Value::UNBOUND {
                Err(Fault::VoidVariable(v))
            } else {
                Ok(value)
            }
        }
        pub fn default_cell_set(
            &mut self,
            v: Value,
            value: Value,
        ) -> std::result::Result<Value, Fault> {
            if v == Value::NIL || v == Value::TRUE {
                return Err(Fault::SettingConstant(v));
            }
            let slot = self.vm.indirect_variable(self.symbol_slot(v)?);
            if self.vm.protected_variable_slot(slot) || self.vm.interned_keyword_slot(slot) {
                return Err(Fault::SettingConstant(v));
            }
            self.write(crate::watchers::NativeWrite { kind: crate::watchers::WriteKind::SetDefault, slot, value })?;
            Ok(value)
        }
        /// GNU `SYMBOL_CONSTANT_P` (lisp.h): nil, t, keywords and the
        /// read-only built-ins VM2 protects.
        pub fn variable_constant(&self, v: Value) -> std::result::Result<bool, Fault> {
            if v == Value::NIL || v == Value::TRUE {
                return Ok(true);
            }
            let slot = self.symbol_slot(v)?;
            Ok(self.vm.protected_variable_slot(slot) || self.vm.interned_keyword_slot(slot))
        }
        /// GNU `SYMBOL_FORWARDED`: V is a built-in variable. Not followed
        /// through aliases (an alias is `SYMBOL_VARALIAS`).
        pub fn variable_forwarded(&mut self, v: Value) -> std::result::Result<bool, Fault> {
            if v == Value::NIL || v == Value::TRUE {
                return Ok(false);
            }
            let slot = self.symbol_slot(v)?;
            Ok(self.vm.forwarding(slot).is_some())
        }
        /// One step of GNU's `SYMBOL_VARALIAS` redirect; `None` if V is not
        /// an alias. nil and t are never aliases.
        pub fn variable_alias(&self, v: Value) -> std::result::Result<Option<Value>, Fault> {
            if v == Value::NIL || v == Value::TRUE {
                return Ok(None);
            }
            let slot = self.symbol_slot(v)?;
            Ok(match self.vm.variable_redirects.get(slot) {
                Some(Some(VariableRedirect::Alias(base))) => Some(Value::reference(base + 1, 7)),
                _ => None,
            })
        }
        /// GNU `SYMBOL_LOCALIZED`: V itself has buffer-local bindings
        /// (made local, or automatically buffer-local). Not followed through
        /// aliases: an alias is `SYMBOL_VARALIAS`, never localized.
        pub fn variable_localized(&mut self, v: Value) -> std::result::Result<bool, Fault> {
            if v == Value::NIL || v == Value::TRUE {
                return Ok(false);
            }
            let slot = self.symbol_slot(v)?;
            Ok(self.vm.localized(slot))
        }
        /// A live dynamic (`let`) binding of V, GNU's `specpdl` scan in
        /// `Fdefvaralias`. Bindings record the variable at the chain's end.
        pub fn variable_let_bound(&self, v: Value) -> std::result::Result<bool, Fault> {
            if v == Value::NIL || v == Value::TRUE {
                return Ok(false);
            }
            let slot = self.vm.indirect_variable(self.symbol_slot(v)?);
            // HOST(dynamic:saved): reads the bound variable, owner or flag, not the saved value
            Ok(self.vm.mutator.dynamic.iter().any(|(bound, ..)| *bound == slot))
        }
        /// GNU `find_symbol_value`: the current binding through aliases,
        /// `None` when void. nil and t are their own values.
        pub fn variable_value(&mut self, v: Value) -> std::result::Result<Option<Value>, Fault> {
            if v == Value::NIL || v == Value::TRUE {
                return Ok(Some(v));
            }
            let slot = self.symbol_slot(v)?;
            let value = self.vm.variable_value(slot).map_err(Fault::Error)?;
            Ok((value != Value::UNBOUND).then_some(value))
        }
        /// GNU `set_internal (..., SET_INTERNAL_BIND)` of an unbound variable.
        pub fn variable_bound(&mut self, v: Value, value: Value) -> std::result::Result<(), Fault> {
            let slot = self.symbol_slot(v)?;
            self.write(crate::watchers::NativeWrite { kind: crate::watchers::WriteKind::Bound, slot, value })
        }
        /// GNU `Fset`.
        pub fn variable_set(&mut self, v: Value, value: Value) -> std::result::Result<(), Fault> {
            if v == Value::NIL || v == Value::TRUE {
                return Err(Fault::SettingConstant(v));
            }
            let slot = self.symbol_slot(v)?;
            self.write(crate::watchers::NativeWrite::set(slot, value))
        }
        /// GNU C's `Vname = value`, which no watcher hears (`variable_set` is
        /// `Fset`): a variable C assigns directly, or Romacs's own state.
        pub fn store_variable(&mut self, v: Value, value: Value) -> std::result::Result<(), Fault> {
            let slot = self.symbol_slot(v)?;
            self.vm.assign_variable(slot, value).map_err(Fault::Error)
        }
        /// Publish NEW as an alias of BASE once `defvaralias` has validated
        /// it. nil and t are immediates in VM2, so an alias of either targets
        /// the named slot, holding its own constant value.
        pub fn make_variable_alias(&mut self, new: Value, base: Value) -> std::result::Result<(), Fault> {
            let slot = self.symbol_slot(new)?;
            self.write(crate::watchers::NativeWrite { kind: crate::watchers::WriteKind::Alias, slot, value: base })
        }
        /// `make_variable_alias` once NEW's watchers have been told.
        pub(in crate::prim) fn alias_now(&mut self, new: usize, base: Value) -> std::result::Result<(), Fault> {
            let base = if base == Value::NIL || base == Value::TRUE {
                let slot = self.vm.slot(if base == Value::NIL { "nil" } else { "t" });
                self.vm.set_var(slot, base);
                slot
            } else {
                let slot = self.symbol_slot(base)?;
                // GNU binds an interned keyword to itself (lread.c intern);
                // VM2 self-evaluates keywords without a value cell, so give
                // the cell its GNU value before an alias can read it.
                if self.vm.interned_keyword_slot(slot) && self.vm.var(slot) == Value::UNBOUND {
                    self.vm.set_var(slot, base);
                }
                slot
            };
            self.vm.make_variable_alias(new, base);
            Ok(())
        }
        /// Mark SYMBOL itself special, without following its value redirect.
        /// GNU eval.c:908 also permits constant symbols; this does not write
        /// their value cells. Compiled lexical bindings, unlike interpreter
        /// environments, are not visible to GNU's lexbound_p.
        pub fn declare_variable_special(&mut self, symbol: Value) -> std::result::Result<(), Fault> {
            self.set_declared_special(symbol, true)
        }
        /// Clear the symbol's declaration without following a variable alias.
        pub fn make_variable_non_special(&mut self, symbol: Value) -> std::result::Result<(), Fault> {
            self.set_declared_special(symbol, false)
        }
        /// SYMBOL's own declaration, a Lisp write of it: nil and t are
        /// special whatever is declared (`special-variable-p`).
        fn set_declared_special(&mut self, symbol: Value, special: bool) -> std::result::Result<(), Fault> {
            if symbol == Value::NIL || symbol == Value::TRUE { return Ok(()); }
            let slot = self.symbol_slot(symbol)?;
            if self.vm.slots[slot].declared_special != special {
                self.vm.slots[slot].declared_special = special;
                self.vm.special_changes += 1;
            }
            Ok(())
        }
        /// GNU LOADHIST_ATTACH (lread.h), also outside an active load.
        pub fn attach_load_history(&mut self, entry: Value) -> std::result::Result<(), Fault> {
            self.vm.attach_load_history(entry).map_err(Fault::Error)
        }
        /// Declaration metadata only: GNU custom.el's custom-autoload/custom-add-load.
        pub fn custom_autoload_metadata(&mut self, symbol: Value, load: Value, noset: Value) -> super::Out {
            self.custom_load_metadata(symbol, load, Some(noset))
        }
        pub fn custom_load_metadata(&mut self, symbol: Value, load: Value, noset: Option<Value>) -> super::Out {
            self.symbol_slot(symbol)?;
            let put_fault = |fault| match fault {
                annotations::PlistFault::Symbol(v) => Fault::Wrong("symbolp", v),
                annotations::PlistFault::Plistp(v) => Fault::Wrong("plistp", v),
                annotations::PlistFault::Circular(v) => Fault::Circular(v),
            };
            if let Some(noset) = noset {
                let autoload = self.intern("custom-autoload");
                let marker = if noset == Value::NIL { Value::TRUE } else { self.intern("noset") };
                self.vm.put_symbol_property_checked(symbol, autoload, marker).map_err(put_fault)?;
            }
            self.custom_list_metadata(symbol, load, "custom-loads")
        }
        pub fn custom_list_metadata(&mut self, symbol: Value, load: Value, property: &str) -> super::Out {
            self.symbol_slot(symbol)?;
            let put_fault = |fault| match fault {
                annotations::PlistFault::Symbol(v) => Fault::Wrong("symbolp", v),
                annotations::PlistFault::Plistp(v) => Fault::Wrong("plistp", v),
                annotations::PlistFault::Circular(v) => Fault::Circular(v),
            };
            let key = self.intern(property);
            let loads = self.vm.symbol_property(symbol, key).map_err(Fault::Error)?;
            let mut tail = loads;
            let mut seen = std::collections::HashSet::new();
            while tail != Value::NIL {
                if !seen.insert(tail.0) { return Err(Fault::Circular(tail)); }
                let (item, next) = self.pair(tail).ok_or_else(|| Fault::Wrong("listp", tail))?;
                if self.equal(item, load).map_err(|e| match e {
                    hash::HashFault::Wrong(p, v) => Fault::Wrong(p, v),
                    hash::HashFault::Error("circular-list", Some(v)) => Fault::Circular(v),
                    hash::HashFault::Error(m, _) => Fault::Error(m.into()),
                    _ => Fault::Error("equal failed".into()),
                })? { return Ok(Value::NIL); }
                tail = next;
            }
            let loads = self.cons(load, loads);
            self.vm.put_symbol_property_checked(symbol, key, loads).map_err(put_fault)?;
            Ok(loads)
        }
        /// `(put SYMBOL 'variable-documentation DOC)`, GNU eval.c:723.
        pub fn put_variable_documentation(&mut self, v: Value, doc: Value) -> std::result::Result<(), Fault> {
            let key = self.vm.intern("variable-documentation");
            self.vm.put_symbol_property_checked(v, key, doc).map_err(|fault| match fault {
                annotations::PlistFault::Symbol(v) => Fault::Wrong("symbolp", v),
                annotations::PlistFault::Plistp(v) => Fault::Wrong("plistp", v),
                annotations::PlistFault::Circular(v) => Fault::Circular(v),
            })?;
            Ok(())
        }
        /// GNU calls `display-warning`, which writes to stderr in batch.
        pub fn batch_warning(&self, kind: &str, text: &str) {
            // HOST(escape): stdout and stderr are sends another process reads
            eprintln!("Warning ({kind}): {text}");
        }
        /// The slot whose function cell symbol V names: `nil` and `t`, which
        /// are not slot references, by their names, None if not yet made. The
        /// one lookup for reading and writing a cell and its macro flag.
        fn cell_slot(&self, v: Value) -> std::result::Result<Option<usize>, Fault> {
            if v == Value::NIL || v == Value::TRUE {
                let name = if v == Value::NIL { "nil" } else { "t" };
                return Ok(self.vm.names.get(name).copied());
            }
            self.symbol_slot(v).map(Some)
        }
        /// The function cell itself; aliases are not followed and void is nil.
        pub fn symbol_function(&self, v: Value) -> std::result::Result<Value, Fault> {
            let Some(slot) = self.cell_slot(v)? else { return Ok(Value::NIL) };
            let value = self.vm.slots[slot].function;
            Ok(if value == Value::UNBOUND {
                Value::NIL
            } else {
                value
            })
        }
        /// Reconstruct the Lisp macro descriptor from the versioned slot flag.
        /// Leaf allocation cannot compact, so RAW stays valid until returned.
        pub fn symbol_definition(&mut self, v: Value) -> std::result::Result<Value, Fault> {
            let raw = self.symbol_function(v)?;
            if self.cell_slot(v)?.is_some_and(|slot| self.vm.is_macro(slot)) {
                let tag = self.intern("macro");
                Ok(self.cons(tag, raw))
            } else {
                Ok(raw)
            }
        }
        /// Writes a function cell without executing or validating a callable descriptor.
        pub fn set_symbol_function(
            &mut self,
            v: Value,
            value: Value,
        ) -> std::result::Result<Value, Fault> {
            if v == Value::NIL {
                return if value == Value::NIL {
                    Ok(value)
                } else {
                    Err(Fault::SettingConstant(v))
                };
            }
            let slot = match self.cell_slot(v)? {
                Some(slot) => slot,
                None => self.vm.slot("t"),
            };
            let (definition, is_macro) = if let Some((head, body)) = self.pair(value) {
                if head == self.intern("macro") {
                    (body, true)
                } else {
                    (value, false)
                }
            } else {
                (value, false)
            };
            let mut target = self.vm.sympos_bare(definition);
            let mut seen = HashSet::default();
            while !is_macro && target != Value::NIL && self.kind(target) == Kind::Symbol {
                if target == self.vm.sympos_bare(v) || !seen.insert(target.0) {
                    return Err(Fault::CyclicFunctionIndirection(v));
                }
                target = self.vm.sympos_bare(self.symbol_function(target)?);
            }
            // Keep compiler/dispatch cache invalidation identical to defalias.
            self.vm
                .define_function(slot, definition, is_macro)
                .expect("function version exhausted");
            Ok(value)
        }
        /// `defalias`'s cell write (data.c:971): the autoload-queue record of
        /// a non-nil old definition (autoload.rs), then `set_symbol_function`.
        pub fn defalias_function(&mut self, v: Value, value: Value) -> std::result::Result<Value, Fault> {
            if v != Value::NIL && v != Value::TRUE && let Ok(slot) = self.symbol_slot(v) {
                self.vm.autoload_note_defalias(slot);
            }
            self.set_symbol_function(v, value)
        }
        pub fn symbol_written_p(&self, symbol: Value) -> crate::prim::Out {
            let slot = self.vm.plist_owner(symbol).map_err(|_| Fault::Wrong("symbolp", symbol))?;
            Ok(if slot.is_some_and(|i| self.vm.slots[i].written_since_restore) { Value::TRUE } else { Value::NIL })
        }
        /// GNU `XSYMBOL (SYMBOL)->u.s.plist` (data.c:818): the plist owned by
        /// the symbol object itself; uninterned twins never share it.
        pub fn symbol_plist(&self, symbol: Value) -> std::result::Result<Value, Fault> {
            self.vm.symbol_plist(symbol).map_err(|_| Fault::Wrong("symbolp", symbol))
        }
        /// GNU `set_symbol_plist` (lisp.h): install PLIST exactly as given.
        pub fn set_symbol_plist(&mut self, symbol: Value, plist: Value) -> std::result::Result<Value, Fault> {
            self.vm.set_symbol_plist(symbol, plist).map_err(|_| Fault::Wrong("symbolp", symbol))
        }
        pub fn is_obarray(&self, value: Value) -> bool {
            matches!(self.vm.object_if(value), Some(data::Object::Obarray(_)))
        }
        pub fn make_obarray(&mut self, size: Value) -> super::Out {
            let bits = if size == Value::NIL { obarray::DEFAULT_BITS } else {
                let n = size.integer_value().filter(|&n| n >= 0).ok_or_else(|| Fault::Wrong("wholenump", size))? as u64;
                let bits = 64 - n.leading_zeros();
                if bits > 31 { return Err(Fault::Range1(size)); }
                bits
            };
            Ok(self.vm.allocate_object(data::Object::Obarray(Box::new(obarray::Obarray::new(bits, false)))))
        }
        pub fn resolve_obarray(&mut self, value: Value) -> super::Out { self.vm.resolve_obarray(value) }
        /// `Vm::initial_name_lookup': NAME in the initial obarray, when
        /// OBARRAY names it and NAME is a string.
        #[inline]
        pub fn initial_name_lookup(&self, name: Value, obarray: Value) -> Option<Option<Value>> {
            self.vm.initial_name_lookup(name, obarray)
        }
        pub fn intern_in(&mut self, table: Value, name: Value) -> super::Out { self.vm.obarray_intern(table, name) }
        /// The Lisp name NAME looks a symbol up by: a string itself, or a
        /// symbol's `symbol-name' (decoded from its key, symkey.rs).
        fn lookup_name(&mut self, name: Value) -> std::result::Result<Value, Fault> {
            if self.kind(name) == Kind::Symbol { self.symbol_name_value(name) }
            else if self.vm.str_view(name).is_some() { Ok(name) }
            else { Err(Fault::Wrong("stringp", name)) }
        }
        pub fn lookup_in(&mut self, table: Value, name: Value) -> super::Out {
            let symbol = self.kind(name) == Kind::Symbol;
            let text = self.lookup_name(name)?;
            let view = self.vm.str_view(text).expect("lookup name is a string");
            let found = self.vm.obarray_lookup_value(table, view.bytes, view.chars, view.multibyte);
            Ok(found.filter(|&v| !symbol || v == name).unwrap_or(Value::NIL))
        }
        pub fn unintern_in(&mut self, table: Value, name: Value) -> super::Out {
            let found = self.lookup_in(table, name)?;
            // nil is both a legitimate interned symbol and the missing sentinel.
            if found == Value::NIL {
                let text = self.lookup_name(name)?;
                let is_nil = self.vm.str_view(text).is_some_and(|view| view.bytes == b"nil");
                if !is_nil || self.vm.obarray_lookup_value(table, b"nil", 3, false) != Some(Value::NIL) { return Ok(Value::NIL); }
            }
            Ok(if self.vm.obarray_unintern(table, found) { Value::TRUE } else { Value::NIL })
        }
        pub fn clear_obarray(&mut self, table: Value) -> std::result::Result<(), Fault> { self.vm.obarray_clear(table) }
        pub fn obarray_next(&self, table: Value, bucket: usize, current: Value) -> Option<(usize, Value)> {
            self.vm.obarray_next(table, bucket, current)
        }
        pub fn symbol_name_value(&mut self, symbol: Value) -> super::Out {
            if let Some(name) = self.vm.kept_symbol_name(symbol) { return Ok(name); }
            let name = self.symbol_name(symbol)?;
            let value = if name.is_ascii() {
                self.byte_string(name.as_bytes())
            } else {
                crate::symkey::with_name(&name, |view| self.make_string(view.bytes.to_vec(), view.multibyte))
            };
            self.vm.keep_symbol_name(symbol, value);
            Ok(value)
        }
        /// VALUE as the compiler reads a macro's expansion.
        pub fn expansion_datum(&self, value: Value) -> std::result::Result<Form, Fault> {
            self.vm.expansion_form(value, 0).map_err(Fault::Error)
        }
        /// FORM as a Lisp object.
        pub fn form_value(&mut self, form: &Form) -> std::result::Result<Value, Fault> {
            self.vm.literal(form).map_err(Fault::Error)
        }
        /// The symbol K names, interned once per VM.
        pub(crate) fn known_symbol(&mut self, k: crate::known::Known) -> Value { self.vm.known_symbol(k) }
        /// The VM, for a T2 chain outside `prim` whose steps work on it
        /// directly (`command_loop`).
        pub(crate) fn vm_mut(&mut self) -> &mut Vm { self.vm }
        /// Whether V is a module function's closure (`crate::module`).
        pub(crate) fn is_module_function(&self, v: Value) -> bool { crate::module::is_function(self.vm, v) }
        /// A module function's docstring, nil for none.
        pub(crate) fn module_function_documentation(&self, v: Value) -> Value {
            v.index_if(4).and_then(|i| self.vm.closures.get(i)).map_or(Value::NIL, |c| c.document)
        }
        /// A module function's (MIN, MAX), MAX negative for `many'.
        pub(crate) fn module_function_arity(&self, v: Value) -> Option<(isize, isize)> { crate::module::function_facts(self.vm, v) }
        pub fn intern(&mut self, name: &str) -> Value {
            #[cfg(test)]
            super::NAME_LOOKUPS.with(|lookups| lookups.set(lookups.get() + 1));
            self.vm.intern(name)
        }
        /// The private object V names, for writing; a frozen or image value
        /// is refused with `read_only`.
        pub(crate) fn object_mut(&mut self, v: Value) -> std::result::Result<&mut data::Object, Fault> {
            let i = self.writable_object(v)?;
            Ok(self.vm.objects.entry_mut(i))
        }
        /// The char table V names, to write (`Vm::char_table_at_mut`).
        pub(crate) fn char_table_mut(&mut self, v: Value) -> std::result::Result<&mut char_table::CharTable, Fault> {
            let i = self.writable_object(v)?;
            Ok(self.vm.char_table_at_mut(i).expect("a checked char-table"))
        }
        /// As `object_mut`, the object's index, for a store that names its slot.
        pub(crate) fn writable_object(&mut self, v: Value) -> std::result::Result<usize, Fault> {
            if Vm::image_value(v) { return Err(self.read_only(v)); }
            self.vm.writable_object(v).map_err(Fault::Error)
        }
        /// GNU's `CHECK_IMPURE` signal for a write to the frozen or image
        /// object V (`frozen.rs`).
        pub fn read_only(&mut self, v: Value) -> Fault {
            let (condition, data) = self.vm.read_only_signal(v);
            Fault::Signal(condition, data)
        }
        /// Fresh symbol whose name is the caller's Lisp string (GNU Fmake_symbol).
        pub fn make_named_symbol(&mut self, name: Value) -> super::Out {
            let view = self.vm.str_view(name).ok_or_else(|| Fault::Wrong("stringp", name))?;
            let key = crate::symkey::from_name(view).into_owned();
            Ok(self.vm.uninterned_named(key, name))
        }
        /// The window tree, through window.rs's own surface: reads, writes
        /// and allocation only, never evaluation or collection.
        pub fn windows(&mut self) -> crate::window::Windows<'_> {
            crate::window::Windows::new(self.vm)
        }
        /// GNU `get_keymap (OBJECT, 0, 0)` (keymap.c:178): OBJECT if it is a
        /// keymap, else the keymap at the end of its function chain, else
        /// None. Autoloaded keymaps are not loaded (DIVERGENCES.md
        /// VM2-AUTOLOAD1).
        pub fn keymap(&self, v: Value) -> Option<Value> {
            if v == Value::NIL { return None; }
            self.vm.resolve_keymap(v)
        }
        pub fn use_global_map(&mut self, map: Value) -> std::result::Result<Value, Fault> {
            self.vm.ensure_keymaps();
            let map = self.vm.resolve_keymap(map).ok_or_else(|| Fault::Wrong("keymapp", map))?;
            let slot = self.vm.names["#:vm2-global-keymap"];
            self.vm.set_var(slot, map);
            Ok(Value::NIL)
        }
        pub fn current_local_map(&mut self) -> std::result::Result<Value, Fault> {
            let index = self.vm.buffer_index().map_err(Fault::Error)?;
            Ok(*self.vm.local_keymap(index))
        }
        pub fn obarray_lookup(&self, name: &str) -> Option<Value> {
            match name {
                "nil" => Some(Value::NIL),
                "t" => Some(Value::TRUE),
                _ => self.vm.names.get(name).map(|&i| Value::reference(i + 1, 7)),
            }
        }
        /// Snapshot of the default obarray; excludes uninterned/generated slots.
        pub fn obarray_symbols(&self) -> Vec<Value> {
            let mut symbols = vec![Value::NIL, Value::TRUE];
            symbols.extend(
                self.vm
                    .names
                    .slots()
                    .filter(|&i| !matches!(self.vm.symbol_names[i].as_str(), "nil" | "t"))
                    .map(|i| Value::reference(i + 1, 7)),
            );
            symbols.sort_unstable_by_key(|v| v.0);
            symbols
        }
        /// `symbolp`: exactly where `kind` answers Symbol, without the
        /// object classification `kind` runs first.
        pub fn is_symbol(&self, v: Value) -> bool {
            v == Value::NIL || v == Value::TRUE || self.symbol_index(v).is_some()
        }
        /// `stringp`: exactly where `kind` answers String or Bytes (a unibyte
        /// string with octets above 127 is `Bytes`), by `kind`'s own arms.
        pub fn is_string(&self, v: Value) -> bool {
            matches!(
                self.vm.object_if(v),
                Some(data::Object::String(_) | data::Object::RawString(_) | data::Object::Bytes(_))
            )
        }
        pub fn kind(&self, v: Value) -> Kind {
            if v == Value::NIL || v == Value::TRUE {
                return Kind::Symbol;
            }
            if v == Value::UNBOUND {
                return Kind::Unbound;
            }
            match v.tag() {
                1 => Kind::Integer,
                3 if self.pair(v).is_some() => Kind::Cons,
                4 if (v.payload() as usize) < self.vm.closures.len() => Kind::Closure,
                5 if (v.payload() as usize) < self.vm.cells.len() => Kind::Cell,
                6 if super::descriptor(v.payload() as usize).is_some() => Kind::Subr,
                7 if self.symbol_index(v).is_some() => Kind::Symbol,
                // A private object first: an executable-image string is past
                // the private table, so `object_if' answers None for it.
                0 => self.object_kind(v),
                _ => Kind::Invalid,
            }
        }
        /// The kind of the object V names, a private one or an
        /// executable-image string.
        #[inline]
        fn object_kind(&self, v: Value) -> Kind {
            match self.vm.object_if(v) {
                Some(data::Object::Float(_)) => Kind::Float,
                Some(data::Object::Bignum(_)) => Kind::Bignum,
                Some(data::Object::String(_) | data::Object::RawString(_)) => Kind::String,
                Some(data::Object::Bytes(_)) => Kind::Bytes,
                Some(data::Object::Vector(_)) => Kind::Vector,
                Some(data::Object::BoolVector(_)) => Kind::BoolVector,
                Some(data::Object::Record(_)) => Kind::Record,
                Some(data::Object::Buffer(_)) => Kind::Buffer,
                Some(data::Object::Marker(_)) => Kind::Marker,
                Some(data::Object::Overlay(_)) => Kind::Overlay,
                Some(data::Object::ByteBuffer(_)) => Kind::ByteBuffer,
                Some(data::Object::HashTable(_)) => Kind::HashTable,
                Some(data::Object::Obarray(_)) => Kind::Obarray,
                Some(data::Object::Free) => Kind::Invalid,
                Some(data::Object::SyntaxTable(_)) => Kind::SyntaxTable,
                Some(data::Object::CharTable(_)) => Kind::CharTable,
                Some(data::Object::SubCharTable(_)) => Kind::SubCharTable,
                Some(data::Object::Window(_)) => Kind::Window,
                Some(data::Object::Frame(_)) => Kind::Frame,
                Some(data::Object::Terminal(_)) => Kind::Terminal,
                Some(data::Object::WindowConfiguration(_)) => Kind::WindowConfiguration,
                Some(data::Object::Sqlite(_)) => Kind::Sqlite,
                Some(data::Object::Process(_)) => Kind::Process,
                Some(data::Object::Finalizer(_)) => Kind::Finalizer,
                Some(data::Object::Module(native)) => match &**native {
                    crate::module::Native::UserPtr { .. } => Kind::UserPtr,
                    crate::module::Native::Function(_) => Kind::Invalid,
                },
                Some(data::Object::SymbolWithPos(..)) => Kind::SymbolWithPos,
                Some(data::Object::Backing(_)) => Kind::Backing,
                Some(data::Object::FileChunks(_)) => Kind::Invalid,
                Some(data::Object::Treesit(t)) => match &**t {
                    crate::treesit::Object::Parser(_) => Kind::TreesitParser,
                    crate::treesit::Object::Node(_) => Kind::TreesitNode,
                    crate::treesit::Object::Query(_) => Kind::TreesitQuery,
                    crate::treesit::Object::Task(_) => Kind::Invalid,
                },
                None => Kind::Invalid,
            }
        }
        pub fn dense_keymap(&mut self, prompt: Value) -> Value {
            self.vm.ensure_keymaps();
            self.vm.dense_keymap(prompt)
        }
        pub fn standard_case_table(&mut self) -> super::Out {
            if self.vm.standard_case_tables[0] != Value::NIL {
                return Ok(self.vm.standard_case_tables[0]);
            }
            // GNU casetab.c:init_casetab_once, before Lisp Unicode enrichment.
            // This entire construction is a non-collecting leaf window.
            let purpose = self.intern("case-table");
            let mut tables = Vec::new();
            for kind in 0..4 {
                let mut table = char_table::CharTable::new(purpose);
                table.initialize(3, Value::NIL).map_err(Fault::Error)?;
                for i in 0..128usize {
                    let mapped = match kind {
                        0 | 2 if (65..=90).contains(&i) => i + 32,
                        1 | 3 if (97..=122).contains(&i) => i - 32,
                        3 if (65..=90).contains(&i) => i + 32,
                        _ => i,
                    };
                    table.set(i, Value::integer(mapped as i64).unwrap()).map_err(Fault::Error)?;
                }
                tables.push(table);
            }
            let mut values = [Value::NIL; 4];
            for (i, table) in tables.into_iter().enumerate() {
                self.vm.native_case_serials[i] = table.serial();
                values[i] = self.vm.allocate_object(data::Object::CharTable(Box::new(table)));
            }
            self.vm.char_table_at_mut(values[0].index(0).unwrap() - 1).expect("made").set_extras(&values[1..]);
            self.vm.char_table_at_mut(values[2].index(0).unwrap() - 1).expect("made").set_extra(2, values[3]);
            self.vm.standard_case_tables = values;
            Ok(values[0])
        }
        /// Existing char-table lookup, including defaults and parent fallback.
        /// Callers validate the Lisp character index before entering the substrate.
        pub fn char_table_element(&self, table: Value, index: usize) -> super::Out {
            self.vm.char_table_get(table, index).map_err(Fault::Error)
        }
        /// The value of a VM-private `#:vm2-' slot, unbound reading as nil.
        pub fn marker_last_position(&mut self, marker: Value) -> super::Out {
            let last = match self.vm.object_if(marker) {
                Some(data::Object::Marker(m)) => m.last_position,
                _ => return Err(Fault::Wrong("markerp", marker)),
            };
            match self.vm.marker_position_value(marker).map_err(Fault::Error)? {
                Value::NIL => Value::integer(last).map_err(Fault::Error),
                position => Ok(position),
            }
        }
        /// The fontset registry.
        pub fn fontsets(&self) -> &crate::fontsets::Registry { &self.vm.display_state.fontsets }
        pub fn fontsets_mut(&mut self) -> &mut crate::fontsets::Registry { &mut self.vm.display_state.fontsets }
        /// What painting reads, the host brought up to date.
        pub fn fontset_state(&mut self) -> std::sync::Arc<romacs_layout_input::FontsetState> { self.vm.fontset_state() }
        /// free_realized_fontsets: rules changed, so what was resolved from
        /// them goes, and every window lays out again.
        pub fn note_fontset_change(&mut self) {
            self.vm.fontset_state();
            self.clear_face_cache();
        }
        pub fn char_table_edits(&self, table: Value) -> std::result::Result<u64, Fault> {
            self.vm.char_table_edits(table).map_err(Fault::Error)
        }
        /// TABLE's runs of one value, in character order.
        pub fn char_table_runs(&self, table: Value) -> std::result::Result<Vec<(u32, u32, Value)>, Fault> {
            self.vm.char_table_runs(table).map_err(Fault::Error)
        }
        /// Fset or Fset_default of a plain global variable.
        pub fn store_variable_named(&mut self, name: &str, value: Value) -> std::result::Result<(), Fault> {
            let symbol = self.intern(name);
            self.store_variable(symbol, value)
        }
        /// The one string naming font NAME: GNU's font-object holds its name,
        /// and face-font and query-font answer that very string, which
        /// display-fill-column-indicator.el compares with eq.
        pub fn font_name_string(&mut self, name: &str) -> super::Out {
            const NAMES: &str = "#:vm2-font-names";
            let table = match self.hidden_value(NAMES) {
                Value::NIL => {
                    let table = self.vm.allocate_object(data::Object::HashTable(Box::new(crate::hash::HashTable::new(crate::hash::Test::Equal, crate::hash::Weakness::None, 0))));
                    self.set_hidden_value(NAMES, table);
                    table
                }
                table => table,
            };
            let text = self.string(name);
            match self.vm.declaration_hash_get(table, text).map_err(Fault::Error)? {
                Some(shared) => Ok(shared),
                None => {
                    self.vm.declaration_hash_put(table, text, text).map_err(Fault::Error)?;
                    Ok(text)
                }
            }
        }
        /// SYMBOL, an alias, made plain and void.
        pub fn delete_variable_alias(&mut self, symbol: Value) {
            if let Some(slot) = symbol.index_if(7).and_then(|n| n.checked_sub(1)) { self.vm.delete_variable_alias(slot); }
        }
        /// Fprint_preprocess.
        pub fn print_preprocess_only(&mut self, object: Value) -> std::result::Result<(), Fault> {
            self.vm.print_preprocess_only(object).map_err(Fault::Error)
        }
        pub fn hidden_value(&mut self, name: &str) -> Value {
            let slot = self.vm.slot(name);
            match self.vm.var(slot) { Value::UNBOUND => Value::NIL, value => value }
        }
        pub fn set_hidden_value(&mut self, name: &str, value: Value) {
            let slot = self.vm.slot(name);
            self.vm.set_var(slot, value);
        }
        /// TABLE's own value at INDEX or its default, ignoring the parent.
        pub fn char_table_own_element(&self, table: Value, index: usize) -> super::Out {
            self.vm.char_table_own(table, index).map_err(Fault::Error)
        }
        pub fn make_char_table(&mut self, purpose: Value, init: Value) -> super::Out {
            let mut plist = self.symbol_plist(purpose)?;
            let property = self.intern("char-table-extra-slots");
            let mut count = Value::NIL;
            for _ in 0..self.list_limit() {
                let Some((key, tail)) = self.pair(plist) else { break };
                let Some((value, tail)) = self.pair(tail) else { break };
                if key == property { count = value; break; }
                plist = tail;
            }
            let n = if count == Value::NIL { 0 } else {
                count.as_integer().ok().filter(|&n| n >= 0)
                    .ok_or_else(|| Fault::Wrong("wholenump", count))? as usize
            };
            let mut table = char_table::CharTable::new(purpose);
            table.initialize(n, init).map_err(Fault::Error)?;
            let slot = self.vm.literal_table_slot(init);
            table.fill(&slot);
            Ok(self.vm.allocate_object(data::Object::CharTable(Box::new(table))))
        }
        pub fn char_table_extra(&mut self, table: Value, n: Value, set: Option<Value>) -> super::Out {
            let Some(data::Object::CharTable(t)) = self.vm.object_if(table) else {
                return Err(Fault::Wrong("char-table-p", table));
            };
            let i = n.as_integer().map_err(|_| Fault::Wrong("fixnump", n))?;
            if i < 0 || i as usize >= t.extras().len() { return Err(Fault::Range(table, n)); }
            let old = t.extras()[i as usize];
            if let Some(value) = set {
                self.char_table_mut(table)?.set_extra(i as usize, value);
                Ok(value)
            } else { Ok(old) }
        }
        pub fn char_table_subtype(&self, table: Value) -> std::result::Result<Value, Fault> {
            match self.vm.object_if(table) {
                Some(data::Object::CharTable(t)) => Ok(t.purpose()),
                _ => Err(Fault::Wrong("char-table-p", table)),
            }
        }
        pub fn char_table_parent(&mut self, table: Value, parent: Option<Value>) -> super::Out {
            let Some(data::Object::CharTable(t)) = self.vm.object_if(table) else {
                return Err(Fault::Wrong("char-table-p", table));
            };
            let old = t.parent();
            if let Some(parent) = parent {
                if parent != Value::NIL && !matches!(self.vm.object_if(parent), Some(data::Object::CharTable(_))) {
                    return Err(Fault::Wrong("char-table-p", parent));
                }
                let mut next = parent;
                let mut seen = HashSet::default();
                while let Some(data::Object::CharTable(t)) = self.vm.object_if(next) {
                    if next == table || !seen.insert(next.0) { return Err(Fault::Error("Attempt to make a chartable be its own parent".into())); }
                    next = t.parent();
                }
                self.char_table_mut(table)?.set_parent(parent);
                Ok(parent)
            } else { Ok(old) }
        }
        pub fn set_char_table_range(&mut self, table: Value, range: Value, value: Value) -> super::Out {
            if !matches!(self.vm.object_if(table), Some(data::Object::CharTable(_))) {
                return Err(Fault::Wrong("char-table-p", table));
            }
            let bounds = if range == Value::NIL { None }
            else if range == Value::TRUE { Some((0, char_table::CharTable::LEN - 1)) }
            else if let Some(c) = range.integer_value().filter(|&n| n >= 0 && n < char_table::CharTable::LEN as i64) {
                Some((c as usize, c as usize))
            } else if let Some((from, to)) = self.pair(range) {
                let character = |v: Value| v.integer_value().filter(|&n| n >= 0 && n < char_table::CharTable::LEN as i64)
                    .map(|n| n as usize).ok_or_else(|| Fault::Wrong("characterp", v));
                Some((character(from)?, character(to)?))
            } else { return Err(Fault::Error("Invalid RANGE argument to ‘set-char-table-range’".into())); };
            let slot = self.vm.literal_table_slot(value);
            let t = self.char_table_mut(table)?;
            if let Some((from, to)) = bounds { t.set_range_slot(from, to, slot).map_err(Fault::Error)?; }
            else { t.set_default(value); }
            Ok(value)
        }
        pub fn list_limit(&self) -> usize {
            self.vm.list_limit()
        }
        /// More links than an alias chain of distinct symbols can have.
        pub fn symbol_limit(&self) -> usize {
            self.vm.slots.len()
        }
        /// GNU `substring': type-check ARRAY, normalize its bounds and
        /// copy the requested elements or characters once.
        pub(crate) fn substring(&mut self, array: Value, from: Value, to: Value) -> super::Out {
            let source = self.vm.array_source(array).ok_or_else(|| Fault::Wrong("arrayp", array))?;
            let size = source.len() as i64;
            let bound = |v: Value, default: i64| -> std::result::Result<i64, Fault> {
                if v == Value::NIL { return Ok(default); }
                let n = v.integer_value().ok_or_else(|| Fault::Wrong("integerp", v))?;
                Ok(if n < 0 { n + size } else { n })
            };
            let start = bound(from, 0)?;
            let end = bound(to, size)?;
            if !(0 <= start && start <= end && end <= size) {
                return Err(Fault::Range3(array, from, to));
            }
            let copied = source.copy(start as usize..end as usize);
            let result = self.vm.copied(copied);
            Ok(self.vm.allocate_object(result))
        }
        /// A copy of STRING's already-validated character range.
        pub(crate) fn string_slice(&mut self, string: Value, from: usize, to: usize) -> super::Out {
            let Some(source @ (data::ArraySource::String(_) | data::ArraySource::Plain(_))) = self.vm.array_source(string) else {
                return Err(Fault::Wrong("arrayp", string));
            };
            let copied = source.copy(from..to);
            let result = self.vm.copied(copied);
            Ok(self.vm.allocate_object(result))
        }
        /// Stream the current buffer's text from character position START to
        /// END as store chunks, without materializing a contiguous copy.
        pub fn scan_region<R>(&mut self, start: i64, end: i64, scan: impl FnOnce(&romacs_store::Text, std::ops::Range<usize>, bool) -> R) -> std::result::Result<Option<R>, Fault> {
            self.vm.with_region_chunks(start, end, scan).map_err(Fault::Error)
        }
    }
    // Buffer text for prims/fileio.rs (src/prim/leaf/fileio.rs). A child
    // module, so it sees `vm`.
    mod map_keymap;
    mod keymap_copy;
    mod active_keymaps;
    mod where_is;
    mod category;
    mod fileio;
    pub(crate) use fileio::{metadata_modtime, visited_modtime_matches};
    mod filelock;
    mod file_attributes;
    mod accounts;
    mod terminal;
    mod process_jobs;
    mod animate;
    mod load_progress;
    mod model;
    mod document;
    mod browser;
    mod browser_wait;
    pub(crate) use browser::page_id as browser_page;
    pub(crate) use browser_wait::{browser_call, browser_wait};
    mod effects;
    mod clipboard;
    mod keyboard;
    mod filesave;
    mod charset;
    mod coding;
    mod point_predicates;
    mod point_motion;
    mod point_position;
    mod subst_char;
    mod translate_region;
    mod transpose_regions;
    mod json;
    mod overlays;
    mod invisible;
    mod buffer_locals;
    mod frozen;
    mod records;
    pub(crate) use records::Source;
    mod eieio_slots;
    pub(crate) use eieio_slots::SlotLayout;
    mod isolate;
    mod keeper;
    mod host_calls;
    mod display_stats;
    mod fontify_stops;
    mod line_events;
    mod markdown;
    mod spell;
    mod compiled_lisp;
    mod casetab;
    mod casing;
    pub(crate) use casing::{CaseMapping, RegionCase};
    mod string_compare;
    pub(crate) use string_compare::Span;
    mod modification;
    mod buffer_lifecycle;
    mod editor_mark;
    mod printing;
    mod bool_vector;
    mod search;
    mod skip_chars;
    mod word_motion;
    mod field;
    mod syntax_scan;
    pub(crate) use syntax_scan::{NearParen, Op as SyntaxOp, Outcome as SyntaxOutcome};
    mod face;
    pub(crate) use face::{FaceKeys, FaceProps};
    mod font;
    mod value_order;
    mod completion;
    pub(crate) use completion::{OrderlessPass, OrderlessSpec};
    pub(crate) use insert_rows::PrintedRows;
    mod backtrace;
    mod profiler;
    mod text_properties;
    pub(crate) use text_properties::{PropertyBegin, Retry};
    mod undo;
    mod insdel;
    mod sqlite;
    mod foreign;
    pub(crate) mod treesit;
    pub(crate) mod inotify;
    pub(crate) mod file_watch;
    pub(crate) mod remote;
    pub(crate) mod remote_proc;
    pub(crate) mod agent_log;
    mod process; mod process_output; mod process_wait; mod process_framing;
    mod call_process_wait;
    mod gnutls;
    pub(crate) use process::{CallOutput, Select, Target, strerror};
    pub(crate) use call_process_wait::call_process;
    #[cfg(test)]
    pub(crate) use call_process_wait::{ChildEnd, call_process_reap, call_process_stop, wait_child};
    mod random;
    mod labeled_restrictions;
    mod hash_walk;
    mod insert_rows;
    mod match_rows;
    mod width;
    pub(crate) mod graphics;
    mod coding_safe;
    mod coding_mule;
    mod display_elements;
    mod display_hosted;
    pub(crate) use display_hosted::{Elements, FaceKey, Shown, ShownKind};
    #[cfg(test)]
    pub(crate) use display_hosted::{NO_RUNS, RUN_CHARS};
    mod text_pixel_size;
    mod line_move;
    mod quit_poll;
    mod bidi;
    pub(crate) use text_pixel_size::{TextSizeArgs, LineLabels};
    mod session;
    mod world;
    mod macro_record;
    mod finalizer;
    mod sympos;
}
#[cfg(test)]
thread_local! {
    /// The symbols this thread's primitives have found by name (`Leaf::intern`).
    static NAME_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// The symbols this thread's primitives have found by name so far.
#[cfg(test)]
pub(crate) fn name_lookups() -> usize {
    NAME_LOOKUPS.with(std::cell::Cell::get)
}
pub(crate) use leaf::{Leaf, Kind, NearParen, SyntaxOp, SyntaxOutcome, CallOutput, Target, strerror, TextSizeArgs, Elements, FaceKey, FaceKeys, FaceProps, Shown, ShownKind, LineLabels};
#[cfg(test)]
pub(crate) use leaf::{NO_RUNS, RUN_CHARS};

/// The stretches SPECS, a list, make in WINDOW's header or mode line
/// (Leaf::band_stretches).
pub(crate) fn band_stretches(vm: &mut Vm, window: Value, specs: Value) -> std::result::Result<Vec<Option<romacs_layout_input::StretchWidth>>, Fault> {
    Leaf::new(vm).band_stretches(window, specs)
}

/// The display elements WINDOW shows of its buffer from FROM, a line
/// start, to TO, as a host paints them (Leaf::window_shown_elements).
pub(crate) fn window_shown_elements(vm: &mut Vm, window: Value, from: i64, to: i64) -> std::result::Result<Elements, Fault> {
    Leaf::new(vm).window_shown_elements(window, from, to)
}

/// What `type-of` names V, for Rust with no leaf of its own (a seed's
/// refusals, `frozen/seed.rs`); a record by its kind alone.
pub(crate) fn type_name(vm: &mut Vm, v: Value) -> &'static str {
    let kind = Leaf::new(vm).kind(v);
    kind.type_name().map_or(if kind == Kind::Record { "record" } else { "object" }, crate::known::Known::name)
}

pub(crate) fn window_text_shows_glyphs(vm: &mut Vm, window: Value, from: usize, to: usize) -> std::result::Result<bool, Fault> {
    Leaf::new(vm).window_text_shows_glyphs(window, from, to)
}

/// The columns PREFIX, a `wrap-prefix' or `line-prefix' value, takes
/// (`Leaf::prefix_columns`).
pub(crate) fn prefix_columns(vm: &mut Vm, prefix: Value) -> std::result::Result<usize, Fault> {
    Leaf::new(vm).prefix_columns(prefix)
}

/// The line numbers WINDOW shows from position FIRST (`Leaf::window_line_numbers`).
pub(crate) fn window_line_numbers(vm: &mut Vm, window: Value, first: i64) -> std::result::Result<Option<LineLabels>, Fault> {
    Leaf::new(vm).window_line_numbers(window, first)
}

/// The first position from POS before END where redisplay calls
/// `fontification-functions` in the current buffer as WINDOW shows it,
/// PAST the stretch a call at POS left as it was (`Leaf::fontify_next`).
pub(crate) fn fontify_next(vm: &mut Vm, window: Value, pos: i64, end: i64, past: bool) -> std::result::Result<Option<i64>, Fault> {
    Leaf::new(vm).fontify_next(window, pos, end, past)
}

/// The current buffer's `point-max`.
pub(crate) fn point_max(vm: &mut Vm) -> std::result::Result<i64, Fault> {
    Ok(Leaf::new(vm).buffer_shape()?.zv)
}

/// The effective `text-quoting-style' (Leaf::text_quoting_style).
pub(crate) fn text_quoting_style(vm: &mut Vm) -> std::result::Result<&'static str, Fault> {
    Leaf::new(vm).text_quoting_style()
}

/// Realize C-initialized coding variables before their first Lisp observation.
/// Like the charset slot hook, this preserves allocation-free VM construction.
pub(crate) fn initialize_coding_slot(vm: &mut Vm, name: &str) {
    if matches!(name, "coding-system-list" | "coding-system-alist" | "coding-category-list")
        || name.starts_with("coding-category-")
    {
        assert!(Leaf::new(vm).coding_init().is_ok(), "coding seed initialization failed");
    }
}
#[cfg(test)]
#[path = "leaf_tests.rs"]
mod leaf_tests;
#[cfg(test)]
#[path = "quit_reach_tests.rs"]
mod quit_reach_tests;

/// GNU's CHECK_* macros as types: the parameter type IS the check, so arity,
/// coercion and the signalled predicate are declared, never re-implemented.
pub(crate) trait Arg: Sized {
    fn check(cx: &Leaf<'_>, v: Value) -> std::result::Result<Self, Fault>;
}
impl Arg for Value {
    #[inline(always)]
    fn check(_: &Leaf<'_>, v: Value) -> std::result::Result<Self, Fault> {
        Ok(v)
    }
}
/// CHECK_INTEGER (fixnums only until VM2 has bignums).
pub(crate) struct Integer(pub i64);
impl Arg for Integer {
    #[inline(always)]
    fn check(_: &Leaf<'_>, v: Value) -> std::result::Result<Self, Fault> {
        v.integer_value()
            .map(Integer)
            .ok_or_else(|| Fault::Wrong("integerp", v))
    }
}
/// CHECK_LIST: nil or a cons.
pub(crate) struct List(pub Value);
impl Arg for List {
    #[inline(always)]
    fn check(_: &Leaf<'_>, v: Value) -> std::result::Result<Self, Fault> {
        if v == Value::NIL || v.tag() == 3 {
            Ok(List(v))
        } else {
            Err(Fault::Wrong("listp", v))
        }
    }
}

/// Declare required arguments, then `; optional a: Ty, b: Ty`, then
/// `; rest args` (MANY). Omitted optional arguments are checked as nil;
/// rest is an uncoerced `&[Value]`. Both suffixes work with T1 and `-> Step` T2.
/// Arity and the adapter's left-to-right checks are derived from the signature.
macro_rules! defsubr {
    (name = $name:literal, gnu = $gnu:literal, effect = $eff:ident,
     fn $id:ident ($($params:tt)*) -> Step $body:block) => {
        $crate::prim::defsubr!(@emit $name, $gnu, $eff, Call, Next, [], $id, ($($params)*), $body);
    };
    // A reading primitive: the header gives its arity, and its arguments
    // stay in the engine's registers (`ReadCall`), for its leaves to read.
    (name = $name:literal, gnu = $gnu:literal, effect = $eff:ident,
     fn $id:ident ($cx:ident $(, $arg:ident : $ty:ty)* $(; optional $($opt:ident : $oty:ty),+)? $(,)?) -> Reader $body:block) => {
        pub(crate) fn $id($cx: $crate::prim::ReadCall<'_, '_, '_, '_>) -> bool $body
        #[allow(non_snake_case)]
        pub(crate) mod $id {
            pub(crate) const DESC: $crate::prim::PrimDesc = $crate::prim::PrimDesc {
                name: $name,
                min: [stringify!($cx), $(stringify!($arg)),*].len() - 1,
                max: Some([stringify!($cx), $(stringify!($arg),)* $($(stringify!($opt)),+)?].len() - 1),
                effect: $crate::prim::Effect::$eff,
                gnu: $gnu,
                file: file!(),
                line: line!(),
                body: $crate::prim::Body::Reader(super::$id),
            };
        }
    };
    (name = $name:literal, gnu = $gnu:literal, effect = $eff:ident,
     fn $id:ident ($($params:tt)*) $body:block) => {
        $crate::prim::defsubr!(@emit $name, $gnu, $eff, Leaf, Out, [], $id, ($($params)*), $body);
    };
    // A primitive whose body declares an expected lint, `#[expect(LINT,
    // reason = "...")]`: one that cannot fail, say.
    (name = $name:literal, gnu = $gnu:literal, effect = $eff:ident,
     #[$meta:meta] fn $id:ident ($($params:tt)*) $body:block) => {
        $crate::prim::defsubr!(@emit $name, $gnu, $eff, Leaf, Out, [$meta], $id, ($($params)*), $body);
    };
    (@max $count:expr) => { Some($count) };
    (@max $count:expr, $rest:ident) => { None };
    (@emit $name:literal, $gnu:literal, $eff:ident, $tier:ident, $out:ident, [$($meta:meta)?], $id:ident,
     ($cx:ident $(, $arg:ident : $ty:ty)*
      $(; optional $($opt:ident : $oty:ty),+)? $(; rest $rest:ident)? $(,)?), $body:block) => {
        $(#[$meta])?
        #[allow(unused_variables, unused_mut)]
        pub(crate) fn $id($cx: &mut $crate::prim::Leaf<'_> $(, $arg: $ty)*
            $($(, $opt: $oty)+)? $(, $rest: &[Value])?) -> $crate::prim::$out $body
        #[allow(non_snake_case)]
        pub(crate) mod $id {
            use super::*;
            pub(crate) const DESC: $crate::prim::PrimDesc = $crate::prim::PrimDesc {
                name: $name,
                min: [stringify!($cx), $(stringify!($arg)),*].len() - 1,
                max: $crate::prim::defsubr!(@max
                    [stringify!($cx), $(stringify!($arg),)* $($(stringify!($opt)),+)?].len() - 1
                    $(, $rest)?),
                effect: $crate::prim::Effect::$eff,
                gnu: $gnu,
                file: file!(),
                line: line!(),
                body: $crate::prim::Body::$tier(adapter),
            };
            #[allow(unused_mut, unused_variables, unused_assignments)]
            fn adapter(cx: &mut $crate::prim::Leaf<'_>, args: &[Value]) -> $crate::prim::$out {
                let mut i = 0;
                $( let $arg = <$ty as $crate::prim::Arg>::check(cx, args[i])?; i += 1; )*
                $($( let $opt = <$oty as $crate::prim::Arg>::check(
                    cx, args.get(i).copied().unwrap_or(Value::NIL))?; i += 1; )+)?
                $(let $rest = args.get(i..).unwrap_or(&[]);)?
                super::$id(cx $(, $arg)* $($(, $opt)+)? $(, $rest)?)
            }
        }
    };
}
pub(crate) use defsubr;

#[path = "prims/mod.rs"]
pub(crate) mod prims;

include!(concat!(env!("OUT_DIR"), "/generated_prims.rs"));
include!(concat!(env!("OUT_DIR"), "/variable_sites.rs"));

/// The single ordinal lookup boundary for legacy and generated subrs.
#[derive(Clone, Copy)]
pub(crate) enum Descriptor {
    Legacy(&'static str, Primitive),
    Generated(&'static PrimDesc),
}
impl Descriptor {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Legacy(name, _) => name,
            Self::Generated(d) => d.name,
        }
    }
    // Traversal kernels specialize a legacy descriptor at compile time. Keep
    // this projection inline across gate-profile codegen units so their next
    // handler remains a sibling call (traversal's bounded-stack regression).
    #[inline(always)]
    pub(crate) fn legacy(self) -> Option<Primitive> {
        match self {
            Self::Legacy(_, p) => Some(p),
            Self::Generated(_) => None,
        }
    }
}
#[inline(always)]
pub(crate) fn descriptor(index: usize) -> Option<Descriptor> {
    if index < PRIMITIVES.len() {
        let &(name, p) = PRIMITIVES.get(index)?;
        Some(Descriptor::Legacy(name, p))
    } else {
        GENERATED
            .get(index - PRIMITIVES.len())
            .map(Descriptor::Generated)
    }
}
pub(crate) fn legacy(v: Value) -> Option<Primitive> {
    descriptor(v.index_if(6)?)?.legacy()
}
#[path = "prim/legacy_arity.rs"]
mod legacy_arity;

pub(crate) fn arity(value: Value) -> Option<(usize, Option<usize>)> {
    Some(match descriptor(value.index_if(6)?)? {
        Descriptor::Legacy(_, primitive) => legacy_arity::arity(primitive),
        Descriptor::Generated(desc) => (desc.min, desc.max),
    })
}

/// The subr, legacy or generated, named NAME (no two share a name, which
/// the index checks as it is built): how
/// Rust names a subr it calls, and how a code graph's subrs cross to
/// another VM (`frozen/code.rs`).
pub(crate) fn subr_named(name: &str) -> Option<Value> {
    // Built once from the static descriptors and never written again, so
    // every mutator can read it.
    static BY_NAME: std::sync::OnceLock<rustc_hash::FxHashMap<&'static str, usize>> = std::sync::OnceLock::new();
    let by_name = BY_NAME.get_or_init(|| {
        let mut by_name = rustc_hash::FxHashMap::default();
        for (i, d) in (0..count()).filter_map(|i| Some((i, descriptor(i)?))) {
            let earlier = by_name.insert(d.name(), i);
            assert!(earlier.is_none(), "two subrs are named {}", d.name());
        }
        by_name
    });
    by_name.get(name).map(|&i| Value::reference(i, 6))
}

pub(crate) fn name(v: Value) -> Option<&'static str> {
    Some(descriptor(v.index_if(6)?)?.name())
}
pub(crate) fn count() -> usize {
    PRIMITIVES.len() + GENERATED.len()
}
pub(crate) fn legacy_value(p: Primitive) -> Option<Value> {
    (0..PRIMITIVES.len())
        .find(|&i| descriptor(i).and_then(Descriptor::legacy) == Some(p))
        .map(|i| Value::reference(i, 6))
}

/// A watcher that is a native leaf subr, which can run at a write point
/// without re-entering the engine. Symbols are resolved to their function.
pub(crate) fn native_watcher(vm: &Vm, mut watcher: Value) -> Option<&'static PrimDesc> {
    for _ in 0..64 {
        if let Some(d) = generated(watcher) { return matches!(d.body, Body::Leaf(_)).then_some(d); }
        let slot = watcher.index_if(7)?.checked_sub(1)?;
        watcher = vm.slots.get(slot)?.function;
    }
    None
}
/// `Leaf::alias_now`, for a write the watchers have heard (`Vm::perform_write`).
pub(crate) fn alias_now(vm: &mut Vm, new: usize, base: Value) -> std::result::Result<(), Fault> {
    Leaf::new(vm).alias_now(new, base)
}
/// `Leaf::clear_local_slot`, likewise.
pub(crate) fn clear_local_slot(vm: &mut Vm, slot: usize, buffer: Value) -> std::result::Result<(), Fault> {
    Leaf::new(vm).clear_local_slot(slot, buffer)
}
pub(crate) fn call_native_watcher(vm: &mut Vm, watcher: Value, args: &[Value]) -> crate::Result<()> {
    let Some(d) = native_watcher(vm, watcher) else { return Err("VM2 variable watcher is not a native subr".into()); };
    let Body::Leaf(f) = d.body else { unreachable!("native_watcher checks the body") };
    let (condition, data) = if args.len() < d.min || d.max.is_some_and(|m| args.len() > m) {
        let n = Value::integer(args.len() as i64).unwrap();
        vm.condition("wrong-number-of-arguments", &[watcher, n])
    } else {
        match vm.outside_quit_scope(|vm| no_collection(vm, |vm| f(&mut Leaf::new(vm), args))) {
            Ok(_) => return Ok(()),
            Err(Fault::Escape) => return Err(format!("variable watcher {} signalled", d.name)),
            Err(fault) => vm.fault(fault),
        }
    };
    // funcall_subr passes the watcher's own signal through the write.
    vm.mutator.propagated_escape = Some(crate::threaded::Escape::Signal(condition, data));
    Err(format!("variable watcher {} signalled", d.name))
}
/// Tag-6 payloads at or above `PRIMITIVES.len()` name generated primitives.
#[inline(always)]
pub(crate) fn generated(v: Value) -> Option<&'static PrimDesc> {
    match descriptor(v.index_if(6)?)? {
        Descriptor::Generated(d) => Some(d),
        _ => None,
    }
}

/// The most arguments a leaf takes on the site path.
pub(crate) const LEAF_ARGUMENTS: usize = 8;

/// Leaves that write and still run with no activation, audited: they run no
/// Lisp, read no frame and do not collect. `intern' may make a symbol;
/// `romacs--timer-stop-idle' ends idleness, once or twice a key; the point
/// motions (prims/point_motion.rs) and `goto-char' write only point, and `set-buffer' only
/// the current buffer's cell (or makes `*scratch*').
pub(crate) const SITE_WRITERS: &[&str] = &["intern", "intern-soft", "romacs--timer-stop-idle",
    "forward-char", "backward-char", "forward-line", "beginning-of-line", "end-of-line", "set-buffer", "goto-char"];

/// Whether a call site may run D with ARGC arguments and no activation:
/// nothing can see the missing frame. Stack readers are `Step' primitives
/// (`stack_readers_keep_their_frame'), and Lisp the leaf reaches records the
/// frame first (`Vm::record_site_leaf'). A leaf that writes is kept out
/// unless it is one of `SITE_WRITERS', which were audited for this.
pub(crate) fn site_leaf(d: &PrimDesc, argc: usize) -> Option<LeafBody> {
    let Body::Leaf(f) = d.body else { return None };
    let audited =
        matches!(d.effect, Effect::Pure | Effect::Reads) || SITE_WRITERS.contains(&d.name);
    (audited
        && argc >= d.min && d.max.is_none_or(|max| argc <= max) && argc <= LEAF_ARGUMENTS)
        .then_some(f)
}

/// Run `run` with the VM and assert, in debug builds, that it did not collect.
/// Every leaf body and T2 continuation goes through here: Values held in Rust
/// locals during the call are valid only because nothing in it can collect.
fn no_collection<R>(vm: &mut Vm, run: impl FnOnce(&mut Vm) -> R) -> R {
    #[cfg(debug_assertions)]
    let before = vm.gc.stats.collections;
    let out = run(vm);
    #[cfg(debug_assertions)]
    assert_eq!(
        vm.gc.stats.collections, before,
        "a primitive leaf reached a collection point"
    );
    out
}

impl Vm {
    /// NAME under the user's home, as fileio.c expands `~' and `~/REST'
    /// (`get_homedir'): the home directory, joined to REST. None for any
    /// other name, `~user' included. No file name handler is asked.
    pub(crate) fn expand_home_name(&mut self, name: &str) -> crate::Result<Option<String>> {
        let Some(rest) = name.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with('/')) else { return Ok(None) };
        let home = no_collection(self, |vm| prims::expand_file_name::home_directory(&mut Leaf::new(vm)));
        let home = match home {
            Ok(home) => home,
            Err(fault) => {
                let (condition, data) = self.fault(fault);
                self.mutator.propagated_escape = Some(crate::threaded::Escape::Signal(condition, data));
                return Err("expand-file-name signalled".into());
            }
        };
        let mut joined = String::from_utf8_lossy(&home).into_owned();
        if joined.is_empty() { joined.push('/'); }
        if joined.ends_with('/') && rest.starts_with('/') { joined.pop(); }
        joined.push_str(rest);
        Ok(Some(joined))
    }

    /// The legacy `expand-file-name' row (kept for its ordinal) runs the
    /// defsubr's expansion, refusing where a file name handler would be called.
    pub(crate) fn expand_file_name_legacy(&mut self, name: Value, default: Value) -> crate::Result<Value> {
        let expanded = no_collection(self, |vm| prims::expand_file_name::expand(&mut Leaf::new(vm), name, default));
        match expanded {
            Ok(Some(value)) => Ok(value),
            Ok(None) => Err("VM2 expand-file-name matching file name handler is unsupported".into()),
            Err(fault) => {
                let (condition, data) = self.fault(fault);
                self.mutator.propagated_escape = Some(crate::threaded::Escape::Signal(condition, data));
                Err("expand-file-name signalled".into())
            }
        }
    }
    /// load-with-code-conversion for a source without a coding cookie that
    /// is not UTF-8: the detection walk over the coding priority, as
    /// `insert-file-contents' decides, then the chosen system's decoding,
    /// as internal multibyte text (raw-text's bytes as raw-byte characters).
    /// `last-coding-system-used' is left as it was.
    pub(crate) fn detected_source(&mut self, bytes: &[u8]) -> crate::Result<Vec<u8>> {
        let decoded = no_collection(self, |vm| {
            let mut cx = Leaf::new(vm);
            let undecided = cx.intern("undecided");
            let spec = cx.coding_spec(undecided)?;
            if spec == Value::NIL { return Err(Fault::Error("no undecided coding system to detect with".into())) }
            let attrs = cx.vector_get(spec, Value::integer(0).unwrap())?;
            let found = cx.coding_detect(bytes, attrs)?.0.unwrap_or(undecided);
            let last = cx.intern("last-coding-system-used");
            let previous = cx.variable_value(last)?.unwrap_or(Value::NIL);
            let string = cx.make_string(bytes.to_vec(), false);
            let decoded = cx.coding_convert_string(string, found, Value::NIL, Value::NIL, false);
            cx.store_variable(last, previous)?;
            let view = cx.string_view(decoded?)?;
            if view.is_multibyte() { return Ok(view.bytes().to_vec()) }
            let mut out = Vec::with_capacity(view.bytes().len());
            for &byte in view.bytes() {
                let mut encoded = [0; 5];
                let code = if byte < 128 { u32::from(byte) } else { crate::lstring::BYTE8_OFFSET + u32::from(byte) };
                let n = crate::lstring::char_string(code, &mut encoded);
                out.extend_from_slice(&encoded[..n]);
            }
            Ok(out)
        });
        decoded.map_err(|fault| {
            let (condition, data) = self.fault(fault);
            let text = format!("source coding detection signalled {}", self.display(condition).unwrap_or_default());
            self.mutator.propagated_escape = Some(crate::threaded::Escape::Signal(condition, data));
            text
        })
    }
    /// Legacy fset shares the checked Leaf cell writer without exposing Vm to leaves.
    pub(crate) fn set_function_leaf(
        &mut self,
        symbol: Value,
        definition: Value,
    ) -> std::result::Result<Value, Fault> {
        no_collection(self, |vm| {
            Leaf::new(vm).set_symbol_function(symbol, definition)
        })
    }
    pub(crate) fn register_generated(&mut self) {
        for (i, d) in GENERATED.iter().enumerate() {
            let slot = self.slot(d.name);
            self.slots[slot].function = Value::reference(PRIMITIVES.len() + i, 6);
        }
    }
    /// Enter one generated primitive. Arity and every fault become GNU
    /// condition+data, except `Fault::Escape' (None), whose escape waits in
    /// `propagated_escape'. A leaf's value comes back as `Step::Done`.
    pub(crate) fn call_generated(
        &mut self,
        target: Value,
        start: usize,
        argc: usize,
    ) -> std::result::Result<Step, Option<(Value, Value)>> {
        let d = generated(target).expect("generated primitive");
        debug_assert!(!self.mutator.native_quit, "{} entered inside a caller's quit scope", d.name);
        self.arity_check(d, target, argc)?;
        // Copied off the register stack, which the body may widen; on the
        // native stack for the common argument counts.
        let mut small = [Value::NIL; 8];
        let heap;
        let args: &[Value] = if argc <= small.len() {
            small[..argc].copy_from_slice(&self.mutator.stack[start..start + argc]);
            &small[..argc]
        } else {
            heap = self.mutator.stack[start..start + argc].to_vec();
            &heap
        };
        self.turn_claims.enter();
        let step = crate::gap_probe::within(self, move || d.name, |vm| no_collection(vm, |vm| {
            let mut cx = Leaf::new(vm);
            match d.body {
                Body::Leaf(f) => f(&mut cx, args).map(Step::Done),
                Body::Call(f) => f(&mut cx, args),
                Body::Reader(_) => unreachable!("a reading primitive is lent from its engine (`read_body`)"),
            }
        }));
        self.turn_claims.parks = false;
        self.entry_step(step, target, args)
    }
    /// A primitive TARGET's outcome at its entry with ARGS: a refused claim
    /// parks to call it again (`turn_claims::park_for_claim`).
    fn entry_step(&mut self, step: std::result::Result<Step, Fault>, target: Value, args: &[Value]) -> std::result::Result<Step, Option<(Value, Value)>> {
        match step {
            Err(Fault::Claim(buffer, written)) => Ok(crate::turn_claims::park_for_claim(buffer, written, target, args)),
            step => step.map_err(|fault| self.step_fault(fault)),
        }
    }
    /// The arity error D, the generated primitive TARGET, raises for ARGC
    /// arguments, if it does.
    fn arity_check(&mut self, d: &PrimDesc, target: Value, argc: usize) -> std::result::Result<(), Option<(Value, Value)>> {
        if argc < d.min || d.max.is_some_and(|m| argc > m) {
            let n = Value::integer(argc as i64).unwrap();
            return Err(Some(self.condition("wrong-number-of-arguments", &[target, n])));
        }
        Ok(())
    }
    /// The reading primitive TARGET's index, for `reader_body`, once ARGC
    /// arguments pass its arity.
    pub(crate) fn reading_primitive(&mut self, target: Value, argc: usize) -> std::result::Result<usize, Option<(Value, Value)>> {
        let d = generated(target).expect("generated primitive");
        self.arity_check(d, target, argc)?;
        Ok(target.index_if(6).expect("a subr"))
    }
    /// F on ARGS, with no activation or `Step': the value, or UNBOUND with
    /// FAULT set. ARGS are the caller's registers, read in place: no
    /// collection runs while F does, and Lisp F runs uses a stack set aside
    /// above them, so nothing writes them meanwhile.
    #[inline(never)]
    pub(crate) fn leaf_value(&mut self, f: LeafBody, args: &[Value], fault: &mut Option<Fault>) -> Value {
        debug_assert!(!self.mutator.native_quit, "a site leaf entered inside a caller's quit scope");
        self.turn_claims.enter();
        let value = no_collection(self, |vm| f(&mut Leaf::new(vm), args));
        self.turn_claims.parks = false;
        match value {
            Ok(value) => value,
            Err(failed) => {
                *fault = Some(failed);
                Value::UNBOUND
            }
        }
    }
    /// A leaf TARGET's fault with ARGS, as `call_generated' reports one.
    pub(crate) fn leaf_step(&mut self, fault: Fault, target: Value, args: &[Value]) -> std::result::Result<Step, Option<(Value, Value)>> {
        self.entry_step(Err(fault), target, args)
    }
    /// Run a T2 continuation with the callback's value and the saved registers.
    pub(crate) fn resume_generated(
        &mut self,
        then: Then,
        result: Value,
        saved: &[Value],
    ) -> std::result::Result<Step, Option<(Value, Value)>> {
        crate::gap_probe::within(self, move || "(continuation)", |vm| no_collection(vm, |vm| then(&mut Leaf::new(vm), result, saved)))
            .map_err(|fault| self.step_fault(fault))
    }
    fn step_fault(&mut self, fault: Fault) -> Option<(Value, Value)> {
        (!matches!(fault, Fault::Escape)).then(|| self.fault(fault))
    }
    /// FAULT as condition+data. A pending `Fault::Escape' is taken and
    /// signalled afresh, by callers that cannot resume it.
    pub(super) fn fault(&mut self, fault: Fault) -> (Value, Value) {
        match fault {
            Fault::Escape => match self.mutator.propagated_escape.take() {
                Some(crate::threaded::Escape::Signal(condition, data)) => (condition, data),
                Some(crate::threaded::Escape::Error { condition, object, .. }) => {
                    (condition, self.cons_pair(object).expect("normalized signal object").1)
                }
                _ => {
                    let text = self.make_lisp_string(b"VM2 variable watcher escape was lost".to_vec(), false);
                    self.condition("error", &[text])
                }
            },
            // Raised only where it parks (`claim_write`'s `parks`).
            Fault::Claim(..) => {
                debug_assert!(false, "a refused claim reached no primitive's entry");
                let text = self.make_lisp_string(b"Buffer is busy".to_vec(), false);
                self.condition("error", &[text])
            }
            Fault::Wrong(pred, v) => {
                let p = self.intern(pred);
                self.condition("wrong-type-argument", &[p, v])
            }
            Fault::NotUnicode(v) => self.condition("not-unicode-string", &[v]),
            Fault::Error(message) => {
                let text = self.make_lisp_string(message.into_bytes(), true);
                self.condition("error", &[text])
            }
            Fault::EndOfFile => self.condition("end-of-file", &[]),
            Fault::Signal(condition, data) => (condition, data),
            Fault::ReadSyntax(message) => {
                let text = self.make_lisp_string(message.into_bytes(), true);
                self.condition("invalid-read-syntax", &[text])
            }
            Fault::Circular(v) => self.condition("circular-list", &[v]),
            Fault::Range1(a) => self.condition("args-out-of-range", &[a]),
            Fault::Range(a, b) => self.condition("args-out-of-range", &[a, b]),
            Fault::Range3(a, b, c) => self.condition("args-out-of-range", &[a, b, c]),
            Fault::VoidFunction(f) => self.condition("void-function", &[f]),
            Fault::VoidVariable(symbol) => self.condition("void-variable", &[symbol]),
            Fault::CyclicFunctionIndirection(symbol) => {
                self.condition("cyclic-function-indirection", &[symbol])
            }
            Fault::CyclicVariableIndirection(symbol) => {
                self.condition("cyclic-variable-indirection", &[symbol])
            }
            Fault::WrongNumberOfArguments(f, count) => {
                self.condition("wrong-number-of-arguments", &[f, count])
            }
            Fault::SettingConstant(symbol) => self.condition("setting-constant", &[symbol]),
        }
    }
    fn condition(&mut self, name: &str, data: &[Value]) -> (Value, Value) {
        let c = self.intern(name);
        (c, self.list_value(data))
    }
    /// Evaluate the VM's own Lisp (`prims::PRELUDES`) as the runtime tree
    /// holds it: callback loops written in Lisp over leaf cursors, so their
    /// state is registers, and the Lisp of the process, inotify, isolate and
    /// window-change primitives. Its definitions stand in for GNU's C, so no
    /// `load-history` entry names them. A world build records what it read;
    /// a file that signals, or a process with no runtime tree, gets an error
    /// naming the file or the reason, and none runs a copy compiled into the
    /// executable.
    pub(crate) fn install_lisp_prelude_raw(&mut self) -> Result<Value> {
        let mut value = Value::NIL;
        for path in prims::PRELUDES {
            let file = crate::host::runtime_lisp(path)?;
            let source = crate::host::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            // REENTRY(eval_source_raw, boundary): VM setup: no caller Values
            value = self.eval_source_raw(&source).map_err(|e| format!("{}: {e}", file.display()))?;
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_faults_preserve_gnu_condition_and_data() {
        let mut vm = Vm::new();
        let symbol = vm.intern("fault-test-symbol");
        let other = vm.intern("fault-test-other");
        let count = Value::integer(3).unwrap();
        // GNU xsignal1/2/3 construct list1/2/3 (eval.c:2084-2098).
        // Distinct, nontrivial payloads detect omission, reordering or wrapping.
        let function = vm.list_value(&[symbol, other]);
        let cases = [
            (
                Fault::Wrong("integerp", symbol),
                "wrong-type-argument",
                vec![vm.intern("integerp"), symbol],
            ),
            (Fault::Circular(function), "circular-list", vec![function]),
            (
                Fault::Range(function, other),
                "args-out-of-range",
                vec![function, other],
            ),
            (
                Fault::Range3(function, other, count),
                "args-out-of-range",
                vec![function, other, count],
            ),
            (
                Fault::VoidFunction(function),
                "void-function",
                vec![function],
            ),
            (Fault::VoidVariable(symbol), "void-variable", vec![symbol]),
            (
                Fault::CyclicFunctionIndirection(symbol),
                "cyclic-function-indirection",
                vec![symbol],
            ),
            (
                Fault::WrongNumberOfArguments(function, count),
                "wrong-number-of-arguments",
                vec![function, count],
            ),
            (
                Fault::SettingConstant(Value::NIL),
                "setting-constant",
                vec![Value::NIL],
            ),
        ];
        // `(error MESSAGE)` carries a fresh string, so compare its text.
        let (condition, data) = vm.fault(Fault::Error("Marker does not point anywhere".into()));
        assert_eq!(condition, vm.intern("error"));
        let (message, tail) = vm.cons_pair(data).expect("proper condition data");
        assert_eq!(tail, Value::NIL, "extra condition data for error");
        assert_eq!(vm.source_string(message).unwrap(), "Marker does not point anywhere");
        for (fault, name, expected) in cases {
            let (condition, mut data) = vm.fault(fault);
            assert_eq!(condition, vm.intern(name), "condition for {name}");
            for value in expected {
                let (actual, tail) = vm.cons_pair(data).expect("proper condition data");
                assert_eq!(actual, value, "data element for {name}");
                data = tail;
            }
            assert_eq!(data, Value::NIL, "extra condition data for {name}");
        }
    }

    #[test]
    fn fault_surface_has_typed_gnu_conditions() {
        // Keep additions representable as typed faults, not string diagnostics.
        let source = include_str!("prim.rs");
        let faults = source
            .split("pub(crate) enum Fault {")
            .nth(1)
            .unwrap()
            .split("\n}")
            .next()
            .unwrap();
        for variant in [
            "VoidFunction",
            "VoidVariable",
            "CyclicFunctionIndirection",
            "Range3",
            "WrongNumberOfArguments",
            "SettingConstant",
        ] {
            assert!(
                faults.contains(&format!("{variant}(")),
                "missing typed Fault::{variant}"
            );
        }
    }

    defsubr! { name = "romacs--zero-arity-test", gnu = "data.c:688", effect = Pure,
    fn zero_arity(cx) { Ok(Value::NIL) }}

    #[test]
    fn zero_argument_declarations_count_only_lisp_parameters() {
        assert_eq!(zero_arity::DESC.min, 0);
        assert_eq!(zero_arity::DESC.max, Some(0));
        let mut vm = Vm::new();
        let Body::Leaf(body) = zero_arity::DESC.body else {
            panic!("expected leaf")
        };
        assert!(matches!(body(&mut Leaf::new(&mut vm), &[]), Ok(Value::NIL)));
    }

    defsubr! { name = "romacs--optional-leaf-test", gnu = "data.c:1", effect = Pure,
    fn optional_leaf(cx, required: Integer; optional first: Value, second: List) {
        let tail = cx.cons(first, second.0);
        Ok(cx.cons(Value::integer(required.0).unwrap(), tail))
    }}
    defsubr! { name = "romacs--many-leaf-test", gnu = "data.c:1", effect = Pure,
    fn many_leaf(cx; rest args) { Ok(Value::integer(args.len() as i64).unwrap()) }}
    defsubr! { name = "romacs--optional-call-test", gnu = "data.c:1", effect = Pure,
    fn optional_call(cx, required: Integer; optional extra: Value) -> Step {
        Ok(Step::Done(extra))
    }}
    defsubr! { name = "romacs--many-call-test", gnu = "data.c:1", effect = Pure,
    fn many_call(cx, required: Integer; rest args) -> Step {
        Ok(Step::Done(Value::integer(args.len() as i64).unwrap()))
    }}
    defsubr! { name = "romacs--mixed-leaf-test", gnu = "data.c:1", effect = Pure,
    fn mixed_leaf(cx; optional extra: Value; rest args) {
        Ok(cx.cons(extra, Value::integer(args.len() as i64).unwrap()))
    }}
    defsubr! { name = "romacs--mixed-call-test", gnu = "data.c:1", effect = Pure,
    fn mixed_call(cx; optional extra: Value; rest args) -> Step {
        Ok(Step::Done(cx.cons(extra, Value::integer(args.len() as i64).unwrap())))
    }}

    fn arity_result(
        vm: &mut Vm,
        d: &PrimDesc,
        args: &[Value],
    ) -> std::result::Result<Value, Fault> {
        let mut cx = Leaf::new(vm);
        match d.body {
            Body::Leaf(f) => f(&mut cx, args),
            Body::Reader(_) => unreachable!("the arity fixtures declare no reading primitive"),
            Body::Call(f) => match f(&mut cx, args)? {
                Step::Done(v) => Ok(v),
                Step::Call { .. } | Step::Protected { .. } | Step::Again { .. } | Step::Handle { .. } | Step::Park { .. } | Step::Collect | Step::CollectIdle | Step::Safepoint => panic!("expected immediate test result"),
            },
        }
    }

    #[test]
    fn widened_arity_optional_defaults_and_checks_follow_parameter_order() {
        let mut vm = Vm::new();
        let one = Value::integer(1).unwrap();
        assert_eq!(
            (optional_leaf::DESC.min, optional_leaf::DESC.max),
            (1, Some(3))
        );
        for (args, expected) in [
            (vec![one], "(1 nil)"),
            (vec![one, one], "(1 1)"),
            (vec![one, one, Value::NIL], "(1 1)"),
        ] {
            let result = arity_result(&mut vm, &optional_leaf::DESC, &args);
            let Ok(value) = result else {
                panic!("optional leaf failed")
            };
            assert_eq!(vm.display(value).unwrap(), expected);
        }
        assert!(matches!(
            arity_result(&mut vm, &optional_leaf::DESC, &[Value::NIL, one, one]),
            Err(Fault::Wrong("integerp", Value::NIL))
        ));
        assert!(
            matches!(arity_result(&mut vm, &optional_leaf::DESC, &[one, one, one]),
            Err(Fault::Wrong("listp", v)) if v == one)
        );
        assert_eq!(
            (optional_call::DESC.min, optional_call::DESC.max),
            (1, Some(2))
        );
        assert!(matches!(
            arity_result(&mut vm, &optional_call::DESC, &[one]),
            Ok(Value::NIL)
        ));
        assert!(
            matches!(arity_result(&mut vm, &optional_call::DESC, &[one, one]), Ok(v) if v == one)
        );
    }

    #[test]
    fn widened_arity_many_and_optional_many_work_for_both_tiers() {
        let mut vm = Vm::new();
        let one = Value::integer(1).unwrap();
        for (d, required) in [(&many_leaf::DESC, 0), (&many_call::DESC, 1)] {
            assert_eq!((d.min, d.max), (required, None));
            for count in [0, 1, 32] {
                let args = vec![one; required + count];
                assert!(
                    matches!(arity_result(&mut vm, d, &args), Ok(v) if v.integer_value() == Some(count as i64))
                );
            }
        }
        for d in [&mixed_leaf::DESC, &mixed_call::DESC] {
            assert_eq!((d.min, d.max), (0, None));
            for (args, expected) in [
                (vec![], "(nil . 0)"),
                (vec![one], "(1 . 0)"),
                (vec![one; 4], "(1 . 3)"),
            ] {
                let Ok(v) = arity_result(&mut vm, d, &args) else {
                    panic!("mixed arity failed")
                };
                assert_eq!(vm.display(v).unwrap(), expected);
            }
        }
    }

    // Exercise the build-time declaration parser with the same runtime harness.
    #[allow(dead_code)]
    mod arity_registry {
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/build.rs"));

        #[test]
        fn widened_arity_registry_accepts_optional_and_many() {
            for (signature, min, max) in [
                ("cx", 0, Some(0)),
                ("cx, required: Value; optional extra: Value", 1, Some(2)),
                ("cx, required: Value; rest args", 1, None),
                (
                    "cx, required: Value; optional extra: Value; rest args",
                    1,
                    None,
                ),
                ("cx; optional first: List, second: Value,", 0, Some(2)),
                ("cx; rest args,", 0, None),
            ] {
                let source = format!(
                    "defsubr! {{ name = \"arity-probe\", gnu = \"data.c:1\", effect = Pure, fn probe({signature}) {{ Ok(Value::NIL) }} }}"
                );
                let path = std::path::Path::new("arity-probe.rs");
                let ts = tokens(path, &source);
                let parsed = std::panic::catch_unwind(|| {
                    declaration(path, &ts, 0, "probe", "arity-probe.rs")
                });
                assert!(
                    parsed.is_ok(),
                    "widened arity declaration must be accepted: {signature}"
                );
                let row = parsed.unwrap();
                assert_eq!(
                    (row.arity, row.max),
                    (min, max),
                    "derived arity for {signature}"
                );
            }
        }

        #[test]
        fn widened_arity_registry_rejects_malformed_suffixes() {
            for signature in [
                "cx; optional",
                "cx; optional a: Value; optional b: Value",
                "cx; rest args; optional a: Value",
                "cx, a: Value; rest a",
            ] {
                let source = format!(
                    "defsubr! {{ name = \"arity-probe\", gnu = \"data.c:1\", effect = Pure, fn probe({signature}) {{ Ok(Value::NIL) }} }}"
                );
                let path = std::path::Path::new("arity-probe.rs");
                let ts = tokens(path, &source);
                assert!(
                    std::panic::catch_unwind(|| declaration(
                        path,
                        &ts,
                        0,
                        "probe",
                        "arity-probe.rs"
                    ))
                    .is_err(),
                    "malformed signature accepted: {signature}"
                );
            }
        }
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "a primitive leaf reached a collection point")]
    fn leaf_guard_rejects_a_collection() {
        let mut vm = Vm::new();
        no_collection(&mut vm, |vm| vm.collect(&mut []));
    }

    #[test]
    fn installed_prelude_defines_mapcar() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude_raw().unwrap();
        let v = vm
            .eval_source_raw("(mapcar (lambda (x) (* x x)) '(1 2 3))")
            .unwrap();
        assert_eq!(vm.display(v).unwrap(), "(1 4 9)");
    }

    #[test]
    fn leaf_guard_passes_allocation() {
        let mut vm = Vm::new();
        let v = no_collection(&mut vm, |vm| Leaf::new(vm).cons(Value::NIL, Value::NIL));
        assert_eq!(vm.display(v).unwrap(), "(nil)");
    }
}

/// GNU forward-line's motion of COUNT lines from byte POINT of TEXT
/// within the bytes R: the new point and the lines short.
pub(crate) fn line_motion(text: &(impl crate::text::Newlines + ?Sized), r: std::ops::Range<usize>, point: usize, count: i64) -> (usize, i64) {
    if count > 0 {
        let wanted = crate::text::newline_count(count);
        let found = text.newlines_after(point, r.end, wanted);
        if let Some(last) = found.last.filter(|_| found.count == wanted) { return (last + 1, 0); }
        // Short of lines: a last line without its newline counts as one moved.
        let partial = found.last.map_or(point, |i| i + 1) < r.end;
        return (r.end, count - found.lines() - i64::from(partial));
    }
    // The start of point's line, then -COUNT lines back.
    let wanted = crate::text::newline_count(count).saturating_add(1);
    let found = text.newlines_before(point, r.start, wanted);
    match found.last.filter(|_| found.count == wanted) {
        Some(last) => (last + 1, 0),
        None => (r.start, count + found.lines()),
    }
}

/// The start of the line LINES lines from the one holding byte POINT of
/// TEXT, within LOW..HIGH (`forward-line' from that line's start): at LOW
/// or HIGH when there are fewer lines.
pub(crate) fn line_beginning(text: &(impl crate::text::Newlines + ?Sized), low: usize, high: usize, point: usize, lines: i64) -> usize {
    if lines < 0 {
        // Point's line start is one newline back, then -LINES more.
        let wanted = crate::text::newline_count(lines).saturating_add(1);
        let found = text.newlines_before(point, low, wanted);
        return found.last.filter(|_| found.count == wanted).map_or(low, |i| i + 1);
    }
    let start = text.previous_newline(point, low).map_or(low, |i| i + 1);
    if lines == 0 { return start; }
    let wanted = crate::text::newline_count(lines);
    let found = text.newlines_after(start, high, wanted);
    found.last.filter(|_| found.count == wanted).map_or(high, |i| i + 1)
}

/// GNU find_before_next_newline from byte POINT of TEXT within LOW..HIGH:
/// for COUNT > 0 the COUNTth newline on, else the -COUNTth newline back;
/// with fewer newlines, HIGH or LOW.
pub(crate) fn line_end_after(text: &(impl crate::text::Newlines + ?Sized), low: usize, high: usize, point: usize, count: i64) -> usize {
    if count == 0 { return point; }
    let wanted = crate::text::newline_count(count);
    let (found, short) = if count > 0 { (text.newlines_after(point, high, wanted), high) }
        else { (text.newlines_before(point, low, wanted), low) };
    found.last.filter(|_| found.count == wanted).unwrap_or(short)
}

#[cfg(test)]
mod line_scan_tests {
    use super::{line_beginning, line_end_after};

    /// The character-vector walks the byte scans replaced, in characters.
    fn bol_chars(chars: &[char], low: usize, high: usize, point: usize, lines: i64) -> usize {
        let mut pos = point;
        while pos > low && chars[pos - 1] != '\n' { pos -= 1; }
        if lines >= 0 {
            for _ in 0..lines {
                while pos < high && chars[pos] != '\n' { pos += 1; }
                if pos == high { break; }
                pos += 1;
            }
        } else {
            for _ in lines..0 {
                if pos == low { break; }
                pos -= 1;
                while pos > low && chars[pos - 1] != '\n' { pos -= 1; }
            }
        }
        pos
    }
    fn eol_chars(chars: &[char], low: usize, high: usize, point: usize, count: i64) -> usize {
        let mut pos = point;
        if count > 0 {
            for _ in 0..count {
                match (pos..high).find(|&at| chars[at] == '\n') { Some(at) => pos = at + 1, None => return high }
            }
            return pos - 1;
        }
        for _ in count..0 {
            match (low..pos).rev().find(|&at| chars[at] == '\n') { Some(at) => pos = at, None => return low }
        }
        pos
    }

    #[test]
    fn byte_scans_agree_with_character_walks() {
        let text = "λx\n\nnaïve 日本\nend\n\nlast é";
        let chars: Vec<char> = text.chars().collect();
        let byte = |c: usize| text.char_indices().nth(c).map_or(text.len(), |(b, _)| b);
        let char_of = |b: usize| text[..b].chars().count();
        for (low, high) in [(0, chars.len()), (2, chars.len() - 3), (5, 5)] {
            for point in low..=high {
                for count in -4..=4 {
                    let (bl, bh, bp) = (byte(low), byte(high), byte(point));
                    assert_eq!(char_of(line_beginning(text.as_bytes(), bl, bh, bp, count)), bol_chars(&chars, low, high, point, count), "bol {low}..{high} at {point} by {count}");
                    assert_eq!(char_of(line_end_after(text.as_bytes(), bl, bh, bp, count)), eol_chars(&chars, low, high, point, count), "eol {low}..{high} at {point} by {count}");
                }
            }
        }
        // A store of many chunks scans as its flat text does.
        let long = text.repeat(6000);
        let rope = crate::text::Text::new(long.as_bytes()).unwrap();
        let body: &crate::text::TextBody = &rope;
        assert!(body.store_text().chunks(0..long.len()).unwrap().count() > 4);
        for point in (0..long.len()).step_by(97).filter(|&b| long.is_char_boundary(b)) {
            for count in [-30, -2, -1, 0, 1, 2, 30] {
                for (low, high) in [(0, long.len()), (1200, long.len() - 900)] {
                    let point = point.clamp(low, high);
                    assert_eq!(line_beginning(body, low, high, point, count), line_beginning(long.as_bytes(), low, high, point, count));
                    assert_eq!(line_end_after(body, low, high, point, count), line_end_after(long.as_bytes(), low, high, point, count));
                }
            }
        }
    }
}

#[cfg(test)]
mod site_leaf_tests {
    /// `site_leaf' runs Pure and Reads leaves and `SITE_WRITERS' with no
    /// activation, so none of them may read the stack: such a primitive is a
    /// `Step' one.
    #[test]
    fn stack_readers_keep_their_frame() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/prims");
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            for form in text.split("defsubr! {").skip(1) {
                let header = form.split('{').next().unwrap();
                let quiet = header.contains("effect = Pure") || header.contains("effect = Reads")
                    || super::SITE_WRITERS.iter().any(|name| header.contains(&format!("name = \"{name}\"")));
                let reads_stack = form.split("defsubr!").next().unwrap().split("\n}}").next().unwrap()
                    .contains("cx.backtrace") || form.split("\n}}").next().unwrap().contains("cx.inspect_frames");
                assert!(!(quiet && reads_stack && !header.contains("-> Step")),
                    "{}: a stack reader must be a Step primitive: {}", path.display(), header.trim());
            }
        }
    }
}

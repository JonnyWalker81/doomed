//! The mutator's context: the state one running Lisp thread keeps, as GNU's
//! `struct thread_state` does, gathered off `Vm` into one inline struct
//! (`Vm::mutator`). On one thread this only puts that state in one place;
//! a second mutator (GNU's cooperative threads) would be a second
//! `Mutator`, not a second `Vm`. Fields move here slice by slice; each keeps
//! its collector class (`tests/no_remote_references.rs`) and is carried in
//! a world image as it was on `Vm`.
use crate::{Form, GeneratedName, Let, NameSet, Value, backtrace, gap_probe, quit, regexp, registers, threaded, watchers};

/// What one mutator is in the middle of. Reached by field path
/// (`vm.mutator.FIELD`), never through an accessor, so a borrow of one
/// field leaves the rest of `Vm` free.
#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct Mutator {
    /// How many entries from Rust run (`execute_args_on`): a capture's check
    /// (`world_quiescent`), put back after a caught panic (`Vm::catching`).
    // GC_CLASS(Free)
    pub(crate) entries: u32,
    /// The input stream this mutator's steps and Lisp read (command-loop
    /// DESIGN §2.1; GNU's `current_kboard`).
    // GC_CLASS(Free)
    pub(crate) current_stream: crate::command_loop::StreamId,
    /// search.c's match data (`m_search_regs`): the last successful match.
    // GC_CLASS(Free)
    pub(crate) regexp: regexp::MatchState,
    /// What the `save-match-data` forms running saved (`match_save.rs`):
    /// numbers only, the match buffers kept in their forms' registers.
    // GC_CLASS(Free)
    pub(crate) match_saves: crate::match_save::Saves,
    /// The current buffer as `buffer_index` last resolved it: the slot's
    /// value then, a live buffer, and its object index. Kept by value, not
    /// by writer: `let` and its unwinding write the slot like any special
    /// variable, and a different value simply resolves again. Killing a
    /// buffer and a collection (which may move buffers) drop it.
    // The current buffer as last resolved: a collection and a kill clear it,
    // and a slot holding another value resolves afresh (buffer.rs).
    // GC_CLASS(Cache)
    pub(crate) resolved_buffer: Option<(Value, usize)>,
    /// While this mutator's turn is parked (`Vm::park_bindings`): the
    /// current buffer and match buffer outside its bindings, written back
    /// when it resumes.
    // GC_CLASS(Root)
    pub(crate) parked_bases: Option<[Value; 2]>,
    /// A storage kernel runs inside insdel's bracket, which checked read-only.
    // GC_CLASS(Free)
    pub(crate) change_prepared: bool,
    // The compile in progress: the loader's and the compiler's state for
    // the forms being compiled now.
    // GC_CLASS(Free)
    pub(crate) compile_depth: usize,
    // GC_CLASS(Free)
    pub(crate) pending_specials: NameSet<String>,
    /// Names a one-argument top-level `(defvar NAME)` declared in the file
    /// being loaded: special for the rest of that file only (GNU Fdefvar,
    /// eval.c:990-996, consing onto the `internal-interpreter-environment'
    /// that readevalloop binds once per file). Saved and restored per load.
    // GC_CLASS(Free)
    pub(crate) file_specials: crate::LocalSpecials,
    /// Set by the loader for exactly one root compilation of a file's form,
    /// so that compilation (and nothing nested in it) starts from
    /// `file_specials`.
    // GC_CLASS(Free)
    pub(crate) seed_file_specials: bool,
    /// The next built function is a loading file's form (`Builder::file_level`):
    /// set by the loader around its top-level compile, and by a deferred
    /// form's thunk made in one.
    // GC_CLASS(Free)
    pub(crate) file_level_request: bool,
    /// Loading a file GNU would read as source (no compiled form,
    /// `Vm::gnu_loads_compiled'): GNU's readevalloop interprets its forms,
    /// so its `let's bind late (`Op::BindLate'), as `eval''s do.
    // GC_CLASS(Free)
    pub(crate) interpreting_source: bool,
    /// R215: compile a failing form as a deferred reach-time expansion.
    // GC_CLASS(Free)
    pub(crate) defer_expansion_errors: bool,
    /// Compiling for `eval', which GNU interprets: a macro call whose
    /// expansion escapes, or a call whose function a form run before it may
    /// still define, defers to its reach (`defer_expansion_errors'), and a
    /// `lambda' with nothing to capture compiles at its first call.
    // GC_CLASS(Free)
    pub(crate) evaluating: bool,
    /// The next form compiled is a deferred call reached (`force_lazy'): its
    /// own expansion signals there, the forms inside it defer as ever.
    // GC_CLASS(Free)
    pub(crate) strict_root: bool,
    /// The head of the deferred call being reached, while it compiles: with
    /// no function, that call compiles to signal void-function at once, not
    /// to defer again. Consumed by the call's own compilation.
    // GC_CLASS(Free)
    pub(crate) reached_head: Option<String>,
    /// As `reached_head', for a head no name reaches.
    // GC_CLASS(Free)
    pub(crate) reached_generated: Option<GeneratedName>,
    /// Set for the builder about to be created (`Builder::loader_order`).
    // GC_CLASS(Free)
    pub(crate) loader_order_request: bool,
    /// Consumed by the next `function` call: keep every capture register.
    // GC_CLASS(Free)
    pub(crate) keep_captures: bool,
    /// Consumed by the next lambda compiled: the closure slots `closure`
    /// takes out of its body (an interactive spec and its modes), which its
    /// structural key covers as GNU's `equal` compares them (`closure_key`).
    // GC_CLASS(Free)
    pub(crate) closure_key_extra: Vec<Form>,
    /// Eager `lambda' bodies being compiled around the current form.
    // GC_CLASS(Free)
    pub(crate) lambda_depth: usize,
    /// What a guarded compile's expansions name (`compile_guarded`); None
    /// outside one, where nothing collects them.
    // GC_CLASS(Free)
    pub(crate) expanded_symbols: Option<NameSet<String>>,
    // The bindings, handlers, activations' record and roots of the Lisp
    // this mutator runs, and the escapes leaving it (GNU's specpdl and
    // handler list).
    // GC_CLASS(Free)
    pub(crate) expanding: Vec<usize>,
    /// GNU `eval` with a nil LEXICAL argument: every binding the form makes
    /// is dynamic (src/eval.c Feval, `internal-interpreter-environment' nil).
    // GC_CLASS(Free)
    pub(crate) dynamic_scope: bool,
    /// An escape leaving a reentrant `eval`'s engine, re-raised by the caller's
    /// engine. Traced by the collector while present.
    // GC_CLASS(Root)
    pub(crate) propagated_escape: Option<threaded::Escape>,
    // GC_CLASS(Root)
    pub(crate) signal_handlers: Vec<threaded::SignalHandler>,
    // GC_CLASS(Root)
    pub(crate) backtrace: backtrace::Backtrace,
    /// Variables whose watchers run now, each trapped again as its call ends
    /// (`Vm::notify_watchers_at`), or as a panic is caught (`Vm::catching`).
    // GC_CLASS(Free)
    pub(crate) retrap: Vec<usize>,
    /// R215: compile `lambda' bodies lazily (GNU's non-eager load regime).
    // GC_CLASS(Free)
    pub(crate) lazy_regime: bool,
    /// The error objects (CONDITION . DATA) of the `no-catch'es throws that
    /// found no live catch made, while those errors escape, the newest last:
    /// an error with one of these very objects, made afresh for each signal,
    /// is that throw, not one Lisp signalled (`defer_escape' holds it again
    /// as the throw). Each retires when its error is caught; they are weak
    /// (gc.rs), so one whose error a Rust caller discards goes at the next
    /// collection and keeps nothing alive.
    // Weak: one whose error a Rust caller discarded goes at the next collection.
    // GC_CLASS(Cache)
    pub(crate) thrown_no_catch: Vec<Value>,
    /// Open frames that keep heap Values in untraced Rust storage across a
    /// call that can run Lisp: compiler builders and watcher notifications
    /// from native writers (`gc.rs`, `Vm::may_collect`).
    // GC_CLASS(Free)
    pub(crate) gc_holds: usize,
    // GC_CLASS(Root)
    pub(crate) external_roots: Vec<Value>,
    /// The `let` bindings in effect: (variable, saved value, buffer current
    /// when bound, kind).
    // GC_CLASS(Root)
    pub(crate) dynamic: Vec<(usize, Value, Value, Let)>,
    /// The bindings a primitive's body made for the continuation activation
    /// its `Step::Call` opens (`Vm::bind_for_step`): the engine counts them
    /// inside it, so its return and its escapes unbind them.
    // GC_CLASS(Free)
    pub(crate) step_bound: usize,
    // Quitting and the escapes being unwound: the host's `C-g' word, and
    // what routes a quit or an escape through the engines (quit.rs).
    /// A primitive Lisp called runs a native loop that stops consistently at
    /// its polls, so a poll may quit (`Vm::native_poll`, `Leaf::quittable`).
    /// Off in redisplay, which never unwinds half done, and wherever Rust
    /// reaches the same loop without a caller that would unwind. Granted at
    /// a primitive's own entry only, and off in any Lisp or primitive entered
    /// below it (`Vm::outside_quit_scope`).
    // GC_CLASS(Free)
    pub(crate) native_quit: bool,
    // GC_CLASS(Free)
    pub(crate) propagated_escape_hooked: bool,
    // GC_CLASS(Free)
    pub(crate) propagated_eval_depth: Option<usize>,
    /// Set immediately before executing an `eval` form; consumed by the engine.
    // GC_CLASS(Free)
    pub(crate) propagate_next: bool,
    /// The host's `C-g', shared with its input thread (quit.rs).
    // GC_CLASS(Free)
    pub(crate) quit: std::sync::Arc<quit::QuitSignal>,
    /// A quit (or `throw-on-input' throw) `maybe_quit' raised from C-g or
    /// `quit-flag' is unwinding: no `catch' or `condition-case' has ended it
    /// since. An unwind-protect cleanup that replaces it keeps it set, so
    /// what leaves an expansion it began in is told apart from an error the
    /// macro raised after catching a quit (`quit_watched').
    // GC_CLASS(Free)
    pub(crate) quit_unwinding: bool,
    /// The writer notifying watchers is an engine write suspended for it,
    /// whose own Values the write roots (`threaded::watched_write`).
    // GC_CLASS(Free)
    pub(crate) rooted_write: bool,
    /// Whether this run's outermost engine may leave at a `Step::Park` for
    /// its turn to wait off the native stack (`Vm::may_park`).
    // GC_CLASS(Free)
    pub(crate) parkable: bool,
    /// The id of the window selected when this turn began or last resumed,
    /// if any was (`Vm::turn_blocks_at`).
    // GC_CLASS(Free)
    pub(crate) turn_window: Option<u64>,
    /// Window configurations this turn took and has not yet restored, as
    /// `save-window-excursion' holds one (`Vm::turn_blocks_at`).
    // GC_CLASS(Free)
    pub(crate) window_configs: u32,
    /// undo.c's point_before_last_command_or_undo and its buffer: this
    /// turn's, as each turn's commands note it.
    // GC_CLASS(Root)
    pub(crate) command_point: (i64, Value),
    /// keyboard.c force_quit_count: `C-g's in a row that found `quit-flag'
    /// set in this turn.
    // GC_CLASS(Free)
    pub(crate) force_quit_count: u8,
    /// A native call's writes its watchers will hear (`watchers.rs`), each with
    /// the buffer current then, until the engine that called it completes it.
    /// Never traced: no collection runs while it holds any (`may_collect`).
    // A native call's watched writes, from the write to its engine's drain;
    // `may_collect` refuses while any waits (`watchers.rs`).
    // GC_CLASS(Transient)
    pub(crate) deferred_writes: Vec<(watchers::NativeWrite, Value)>,
    /// Escapes being unwound, in any engine: routing takes it, the driver gives
    /// it back. While nonzero no aftermath starts (`Vm::aftermath_held`).
    // GC_CLASS(Free)
    pub(crate) unwinding: usize,
    /// Runs of aftermath in progress (`Vm::run_aftermath'): while nonzero an
    /// interrupt naming the job waits (`threaded::isolate_quit'), so
    /// finalizers and `post-gc-hook' never take it.
    // GC_CLASS(Free)
    pub(crate) aftermath_runs: usize,
    /// Whether this is its process's own mutator, the one that takes the
    /// process's OS signals (`host.rs`'s mailbox: an isolate's interrupt and
    /// termination, `sigusr1'/`sigusr2' events, the call deadline's slot).
    /// True for every `Vm` made today; a second mutator in one process (a
    /// twin, a cooperative thread) is made without it, and reads only its
    /// own `quit` word.
    // Which mutator takes the process's OS signals (`Mutator::process_signals`).
    // GC_CLASS(Free)
    pub(crate) process_signals: bool,
    // The running engines: their register files and how deep they run.
    // GC_CLASS(Free)
    pub(crate) execution_fatal: bool,
    /// Active Lisp evaluation depth, shared by reentrant execution engines.
    // GC_CLASS(Free)
    pub(crate) eval_depth: usize,
    /// Engines between entry and exit, suspended or not; those not in
    /// `suspended` hold untraced registers and code.
    // GC_CLASS(Free)
    pub(crate) running_engines: usize,
    /// The register files, the running engine's current (`registers.rs`).
    // Every register file: the current, the suspended and the kernel's
    // (registers.rs); the kernel's is empty between calls.
    // GC_CLASS(Root)
    pub(crate) stack: registers::Registers,
}

impl Mutator {
    /// A fresh context: its own `C-g' word, as a hosted VM's
    /// (`gap_probe::as_hosted`), its process's OS signals its own, an empty
    /// register file (`Registers::new`), and every other field empty.
    // SMELL(long-function): the context's one constructor, a field a line
    pub(crate) fn new() -> Self {
        Mutator {
            entries: 0,
            current_stream: crate::command_loop::MAIN,
            regexp: Default::default(),
            match_saves: Default::default(),
            resolved_buffer: Default::default(),
            parked_bases: None,
            change_prepared: Default::default(),
            compile_depth: Default::default(),
            pending_specials: Default::default(),
            file_specials: Default::default(),
            seed_file_specials: Default::default(),
            file_level_request: Default::default(),
            interpreting_source: Default::default(),
            defer_expansion_errors: Default::default(),
            evaluating: Default::default(),
            strict_root: Default::default(),
            reached_head: Default::default(),
            reached_generated: Default::default(),
            loader_order_request: Default::default(),
            keep_captures: Default::default(),
            closure_key_extra: Default::default(),
            lambda_depth: Default::default(),
            expanded_symbols: Default::default(),
            expanding: Default::default(),
            dynamic_scope: Default::default(),
            propagated_escape: Default::default(),
            signal_handlers: Default::default(),
            backtrace: Default::default(),
            retrap: Default::default(),
            lazy_regime: Default::default(),
            thrown_no_catch: Default::default(),
            gc_holds: Default::default(),
            external_roots: Default::default(),
            dynamic: Default::default(),
            native_quit: Default::default(),
            propagated_escape_hooked: Default::default(),
            propagated_eval_depth: Default::default(),
            propagate_next: Default::default(),
            quit: gap_probe::as_hosted(std::sync::Arc::default()),
            quit_unwinding: Default::default(),
            rooted_write: Default::default(),
            parkable: false,
            turn_window: None,
            window_configs: 0,
            command_point: (0, Value::NIL),
            force_quit_count: 0,
            deferred_writes: Default::default(),
            step_bound: 0,
            unwinding: Default::default(),
            aftermath_runs: Default::default(),
            process_signals: true,
            execution_fatal: Default::default(),
            eval_depth: Default::default(),
            running_engines: Default::default(),
            stack: registers::Registers::new(),
        }
    }
}

/// The part of a mutator's context a world image never holds, renewed at
/// restore (`#[snapshot(at_rest)]` on `Vm::mutator_rest`): what the running
/// engines parked, which holds addresses and lowered code. The derive lets
/// only the image's root have at-rest fields, so it is a struct of its own
/// beside `Mutator`; a second mutator swaps both. Checked idle before a
/// capture (`Vm::world_quiescent`).
#[derive(Default)]
pub(crate) struct MutatorRest {
    /// The instruction and registers of the leaf a site is running with no
    /// activation, as addresses; (0, 0) otherwise. Lisp that leaf reaches
    /// records the activation first (`Vm::record_site_leaf`).
    // GC_CLASS(Free)
    pub(crate) site_leaf: (usize, usize),
    // Lowered code, which adds nothing to its function's ops, and registers.
    // GC_CLASS(Root)
    pub(crate) execution: threaded::Program,
    /// Programs of finished nested engine runs (registers NIL above what
    /// their runs left, all NIL after a collection; lowered code kept),
    /// reused by the next nested run
    /// (`threaded::Vm::end_nested_execution`). Code invalidation and the
    /// collector reach them as they reach `execution`.
    // GC_CLASS(Root)
    pub(crate) spare_programs: Vec<threaded::Program>,
    /// Suspended engines' own state, owned here until they resume: traced and
    /// forwarded in place, and dropped with the engine by a caught panic.
    // GC_CLASS(Root)
    pub(crate) suspended: Vec<threaded::Suspended>,
    /// The engine this turn parked at a `Step::Park`, whose suspended record
    /// is on top of `suspended`, until it resumes (`park.rs`).
    // GC_CLASS(Free)
    pub(crate) parked_engine: Option<Box<threaded::ParkedEngine>>,
    /// The compiled regexp patterns this mutator's searches use
    /// (`regexp.rs`): their SIMD searchers hold function pointers, and a
    /// pattern whose syntax table a collection may move goes at every
    /// collection (`forget_table_bound_patterns`).
    // A pattern's syntax table goes at every collection (`forget_table_bound_patterns`).
    // GC_CLASS(Cache)
    pub(crate) regexp_cache: regexp::PatternCache,
    /// The T2 continuations a continuation activation's `K_THEN` names by
    /// index, for every engine of this mutator (`threaded::take_step`).
    // GC_CLASS(Free)
    pub(crate) continuations: crate::step_call::Continuations,
    /// Emptied `Step::Call` Vecs for the next request (`Leaf::step_vec`).
    // GC_CLASS(Free)
    pub(crate) step_vecs: crate::step_call::StepVecs,
    /// Every running and suspended engine's Lisp activations, oldest first:
    /// each engine owns those from its `frames_base`. A frame holds no
    /// Value: the registers and code it points at are traced where they live.
    // GC_CLASS(Free)
    pub(crate) frames: Vec<crate::threaded::Frame>,
    /// How many of `frames` hold a debug-on-exit flag
    /// (`threaded::Frame::exit_flag`), for `Vm::debug_hooks_changed`.
    // GC_CLASS(Free)
    pub(crate) flagged_frames: usize,
}

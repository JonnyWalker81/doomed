//! VM construction, built-in primitive registration, and startup special declarations.
use crate::{
    CALL_OBSERVING, CALL_PROFILER, GcAccounting, HashMap, HashSet, LocalZone, NameSet, PRIMITIVES,
    Primitive, RECENT_KEYS, Result, TreesitRedisplay, Value, Vm, buffer_order, cell_pairs,
    change_hold, char_table, charset, command_loop, command_set, display, environment, file_watch,
    forwarded, frozen, functions, gc_image, gc_mark, handle, isolate, known, loader, macro_record,
    mutator, names, prim, process_jobs, profiler, properties, random, regexp, request_code, slots,
    source_cache, store_val, subprocess, threaded, treesit, typing, window, world,
};
#[cfg(test)]
use crate::TestStats;

impl Vm {
    /// The specials that say how text properties are read and yanked
    /// (textprop.c, subr.el), and the slots `get-text-property' reads.
    fn declare_text_property_specials(&mut self) {
        self.declare_special_raw("default-text-properties", Value::NIL);
        self.declare_special_raw("char-property-alias-alist", Value::NIL);
        for name in ["text-property-default-nonsticky", "yank-excluded-properties", "yank-handled-properties"] {
            self.declare_special_name(name);
        }
    }

    // SMELL(long-function): the VM's one constructor, a field a line
    pub fn new() -> Self {
        // emacs_wd is taken when Emacs starts, not when first used.
        let _ = environment::startup_directory();
        let mut vm = Self {
            charsets: charset::Registry::default(),
            standard_case_tables: [Value::NIL; 4],
            json_empty_vector: Value::NIL,
            known_slots: [usize::MAX; known::KNOWN_COUNT],
            print_number_index: 0,
            display_state: display::DisplayState::new(),
            window_state: window::WindowState::default(),
            world_version: 1,
            call_flags: 0,
            #[cfg(test)]
            test_stats: TestStats::default(),
            mutator: mutator::Mutator::new(),
            mutator_rest: mutator::MutatorRest::default(),
            owner_turns: Default::default(),
            turn_claims: Default::default(),
            treesit_queries: treesit::query_memo::Memo::default(),
            file_name_patterns: regexp::FileNamePatterns::default(),
            flat_tables: char_table::FlatTables::default(),
            string_pool: Default::default(),
            constant_names: [Value::UNBOUND; 2],
            store_pool: store_val::StorePool::default(),
            next_anchor_serial: 1,
            payload_settled: 0,
            images: Default::default(),
            lambda_lists: Default::default(),
            pane_headers: crate::display::HeaderParts::default(),
            loader: loader::Loader::default(),
            source_cache: source_cache::SourceCache::default(),
            macros_inhibited: false,
            profiler: profiler::Profiler::default(),
            deferred_event: None,
            typing: typing::Typing::default(),
            ui_key: None,
            visual: Box::default(),
            idle_since: None,
            redisplay_since_mark: None,
            treesit_redisplay: TreesitRedisplay::default(),
            deferred_escapes: 0,
            face_keys: crate::prim::FaceKeys::EMPTY,
            keymap_generation: 0,
            process_jobs: process_jobs::Jobs::default(),
            subprocesses: subprocess::Table::default(),
            environment_snapshot: Some(environment::snapshot()),
            trapped: HashSet::default(),
            doc_file: None,
            terminal_bindings: crate::terminal::binding::TerminalRegistry::default(),
            buffer_order: buffer_order::BufferOrder::default(),
            window_change_seen: Vec::new(),
            macro_record: macro_record::MacroRecord::default(),
            regions: frozen::Regions::default(),
            isolates: isolate::Isolates::default(),
            keeper: None,
            live_image: world::save::Saver::default(),
            inotify: None,
            file_watch: file_watch::FileWatch::default(),
            remote: std::sync::Arc::new(romacs_remote::client::RemoteManager::default()),
            agent_logs: prim::AgentLogs::default(),
            defun_start_epoch: 0, suspension_ids: 0,
            variable_redirects: Vec::new(),
            forwarded: forwarded::Forwarded::default(),
            streams: command_loop::Streams::default(),
            reads: command_loop::Reads::default(),
            gc: GcAccounting::new(),
            world_image: gc_image::WorldImage::default(),
            job_budget: None,
            allocation: Default::default(),
            names: names::Names::default(),
            symbol_names: vec![],
            native_case_serials: [0; 4],
            char_table_writes: 0,
            list_indexes: crate::list_index::ListIndexes::default(),
            obarray_free_slots: Vec::new(),
            generated_symbols: HashMap::default(),
            generated_slots: HashMap::default(),
            slots: slots::Slots::default(),
            unmade_specials: NameSet::default(),
            special_changes: 0,
            kept_memo: Default::default(),
            functions: functions::Functions::default(),
            request_code: request_code::RequestCode::default(),
            reader_trampolines: Vec::new(),
            closures: Default::default(),
            cells: Default::default(),
            cell_pairs: cell_pairs::CellPairs::default(),
            random: random::Random::from_entropy(),
            tracking: None,
            map_cursors: Default::default(),
            local_zone: LocalZone::Process,
            zone_cache: None,
            recent_keys: std::collections::VecDeque::new(),
            lossage_limit: RECENT_KEYS,
            conses: Default::default(),
            objects: Default::default(),
            referrers: None,
            completion_walks: 0,
            command_set: command_set::CommandSet::default(),
            completion_case_memo: None,
            finalizers: vec![],
            doomed_finalizers: Default::default(),
            post_gc_due: false,
            undo_offers_due: false,
            rooted: handle::RootSet::default(),
            settle: gc_mark::ArenaSettle,
        };
        // The built-in property keys are the first symbols, each at its
        // place among them: Rust names them as constants.
        for (index, name) in properties::Key::BUILTIN.iter().enumerate() {
            assert_eq!(vm.slot(name), index, "the built-in property key `{name}' is not symbol {index}");
        }
        for index in 0..PRIMITIVES.len() {
            let d = prim::descriptor(index).unwrap();
            let i = vm.slot(d.name());
            vm.slots[i].function = Value::reference(index, 6);
        }
        vm.register_generated();
        let not = vm.slot("not");
        vm.slots[not].function = Value::reference(Primitive::Null as usize, 6);
        vm.declare_special_raw("#:vm2-current-buffer", Value::NIL);
        vm.declare_special_raw(change_hold::HOLD, Value::NIL);
        vm.declare_special_raw("enable-multibyte-characters", Value::TRUE);
        vm.declare_special_raw(
            "most-positive-fixnum",
            Value::integer(Value::MAX_FIXNUM).unwrap(),
        );
        vm.declare_special_raw(
            "most-negative-fixnum",
            Value::integer(Value::MIN_FIXNUM).unwrap(),
        );
        vm.initialize_loader();
        vm.initialize_autoload();
        vm.declare_fileio_specials();
        // HOST(slot:exec-path, slot:initial-environment, slot:process-environment): declares the
        // environment specials by name; reads no slot
        for name in ["process-environment", "initial-environment", "exec-path"] { vm.declare_special_name(name); }
        // C specials are special before their symbols are first interned, so
        // already-read forms compile their bindings dynamically.
        for name in forwarded::C_SPECIALS.iter().map(|v| v.name).filter(|name| !forwarded::NOT_SPECIAL.contains(name)) {
            vm.declare_special_name(name);
        }
        vm.capture_symbol_slots();
        vm.declare_special_raw("inhibit-eol-conversion", Value::NIL);
        vm.declare_special_raw("text-quoting-style", Value::NIL);
        vm.declare_special_raw("internal--text-quoting-flag", Value::TRUE);
        vm.declare_text_property_specials();
        vm.declare_special_raw("font-lock-defaults", Value::NIL);
        // keyboard.c:13843: the command that entered the innermost
        // minibuffer, which read_minibuf binds (lisp/vm/minibuf.el).
        vm.declare_special_raw("current-minibuffer-command", Value::NIL);
        for name in [
            "kill-ring",
            "kill-buffer-hook",
            "kill-buffer-query-functions",
            "kill-ring-yank-pointer",
            "yank-undo-function",
            // minibuf.c's DEFVAR that call-interactively adds to
            // (callint.c:792-795). The command variables it saves and
            // restores are input-stream cells (forwarded.rs, Fwd::Stream).
            "command-history",
            // minibuf.c / buffer.c DEFVARs read by call-interactively's
            // add-to-history fallback and `*' code. GNU's buffer-read-only
            // is per-buffer; VM2's is one global (DIVERGENCES VM2-CALLINT1).
            "history-delete-duplicates",
            "buffer-read-only",
            "inhibit-read-only",
            "inhibit-mouse-event-check",
        ] {
            vm.declare_special_raw(name, Value::NIL);
        }
        vm.declare_special_raw("kill-ring-max", Value::integer(120).unwrap());
        // minibuf.c: DEFVAR_LISP ("history-length", ...) = make_fixnum (100).
        vm.declare_special_raw("history-length", Value::integer(100).unwrap());
        vm.declare_special_raw("case-fold-search", Value::TRUE);
        vm.declare_special_raw("completion-ignore-case", Value::NIL);
        vm.declare_special_raw("completion-regexp-list", Value::NIL);
        vm.declare_special_raw("case-symbols-as-words", Value::NIL);
        // Declared automatically local at its first lookup (`Vm::binding`).
        vm.declare_special_raw("inhibit-changing-match-data", Value::NIL);
        vm.declare_special_raw("#:vm2-match-buffer", Value::NIL);
        vm.declare_special_raw("#:vm2-standard-syntax", Value::NIL);
        vm.declare_special_raw("parse-sexp-lookup-properties", Value::NIL);
        vm.initialize_conditions();
        for name in ["float-output-format", "print-gensym", "print-continuous-numbering", "print-number-table", "print-integers-as-characters", "print-unreadable-function", "print-charset-text-property", "print-symbols-bare"] {
            vm.declare_special_raw(name, Value::NIL);
        }
        vm.declare_special_raw("print-quoted", Value::TRUE);
        vm.declare_special_raw("standard-output", Value::TRUE);
        // xdisp.c: GNU ERT uses the native log limit when collecting results.
        vm.declare_special_raw("message-log-max", Value::integer(1000).unwrap());
        vm.declare_special_raw("meta-prefix-char", Value::integer(27).unwrap());
        let command_error_default = vm.intern("command-error-default-function");
        vm.declare_special_raw("command-error-function", command_error_default);
        let ignore = vm.intern("ignore");
        vm.declare_special_raw("pre-redisplay-function", ignore);
        vm.declare_special_raw("this-command-keys-shift-translated", Value::NIL);
        // HOST(delayed-variable): declares the variable; reads no slot
        vm.declare_special_raw("transient-mark-mode", Value::NIL);
        vm.declare_special_raw("standard-input", Value::TRUE);
        for name in ["print-length", "print-level", "print-escape-nonascii", "print-escape-multibyte", "print-escape-control-characters", "print-circle", "print-escape-newlines", "menu-bar-mode", "truncate-lines"] {
            vm.declare_special_raw(name, Value::NIL);
        }
        vm.declare_special_raw("buffer-list-update-hook", Value::NIL);
        vm.declare_special_raw("macroexp--dynvars", Value::NIL);
        vm.declare_special_raw("menu-bar-lines", Value::integer(0).unwrap());
        vm.declare_special_name("major-mode");
        // GNU's DEFVAR macros mark every built-in variable special.
        for name in forwarded::Forwarded::names() {
            vm.declare_special_name(name);
        }
        for k in [known::Known::KeyNull, known::Known::KeyFalse] {
            let slot = vm.known_slot(k);
            vm.set_var(slot, Value::reference(slot + 1, 7));
        }
        vm.finish_initialization()
    }

    fn finish_initialization(mut self) -> Self {
        // Code-image loading reuses this constructor before replacing the
        // symbol catalog. Intrinsic redirects must therefore start cold too;
        // retaining Plain here would mask an image's already-interned plist.
        self.variable_redirects.clear();
        self.slots.clear_written_since_restore();
        self
    }

    /// The symbols the VM reads by slot from its first form on, interned in
    /// this order: the quit polls', the face primitives', `debug-on-event''s
    /// and the user signals', and the echo guard's public functions.
    fn capture_symbol_slots(&mut self) {
        for k in crate::quit::QUIT_NAMES { self.known_slot(k); }
        self.face_keys = crate::prim::FaceKeys::new(self);
        use known::Known as K;
        for k in [
            K::CurrentBuffer, K::ChangeHold, K::EnableMultibyteCharacters, K::SymbolsWithPosEnabled,
            K::MostPositiveFixnum, K::MostNegativeFixnum, K::CharPropertyAliasAlist,
            K::DefaultTextProperties, K::CaseSymbolsAsWords, K::TruncateLines,
            K::PermanentLocal, K::PermanentLocalHook, K::ChangeMajorModeHook,
            K::DebugOnEvent, K::Sigusr2, K::Sigusr1, K::CurrentMessage, K::MinibufferDepth,
            K::TimerList, K::TimerIdleList, K::RomacsTimerPassBudget, K::UnreadCommandEvents,
            K::InternalTimerStartIdle, K::RomacsTimerRun,
        ] {
            self.known_slot(k);
        }
        for k in crate::prim::prims::process_wait::WAIT_NAMES { self.known_slot(k); }
    }

    /// Embedder pacing in place of `gc-cons-threshold' and
    /// `gc-cons-percentage': collect once the heap holds at least OBJECTS and
    /// twice what the last collection retained. Hosts and tests use it to
    /// force or defer collection. Checked only at strand wait points; not a
    /// hard memory limit.
    pub fn set_collection_floor(&mut self, objects: usize) {
        self.gc.floor = Some(objects.max(1));
    }

    /// The collector's measure of the heap: private objects plus the
    /// weight of the frozen regions attached (`frozen.rs`).
    pub fn heap_objects(&self) -> usize {
        self.private_objects() + self.region_weight()
    }

    pub(crate) fn private_objects(&self) -> usize {
        self.conses.live() + self.cells.live() + self.closures.live() + self.objects.live()
    }

    /// Update one bit of `Vm::call_flags`, keeping the call fast-path summary in sync.
    #[inline]
    pub(crate) fn set_call_flag(&mut self, bit: u8, on: bool) {
        if on { self.call_flags |= bit; } else { self.call_flags &= !bit; }
    }

    /// Recompute `Vm::call_flags` from `profiler` and `backtrace` after restoring
    /// a snapshot whose `#[snapshot(at_rest)]` profiler was renewed idle.
    pub(crate) fn sync_call_flags(&mut self) {
        self.call_flags = (u8::from(self.profiler.active) * CALL_PROFILER)
            | (u8::from(self.mutator.backtrace.observing()) * CALL_OBSERVING);
    }

    /// Execute a live zero-argument function. Invalid or retired IDs return an
    /// `"invalid function"` error; IDs returned by `compile` remain live.
    pub(crate) fn execute_raw(&mut self, function: usize) -> Result<Value> {
        // REENTRY(execute_rooted, clean): no roots
        self.execute_rooted(function, &mut [])
    }

    /// Keep embedder-held Values alive and rewrite them across automatic GC.
    /// Values omitted here must not be used after a collecting execution.
    pub(crate) fn execute_rooted(&mut self, function: usize, roots: &mut [Value]) -> Result<Value> {
        self.require_live_function(function)?;
        let f = &self.functions[function];
        if f.arity != 0 || f.captures != 0 {
            return Err("entry function needs arguments or captures".into());
        }
        let frame = self.root_frame(roots);
        // REENTRY(execute, rooted): ROOTS are a frame, written back after
        let outcome = threaded::execute(self, function);
        for (i, root) in roots.iter_mut().enumerate() {
            *root = self.rooted(&frame, i);
        }
        self.drop_frame(frame);
        outcome
    }
}

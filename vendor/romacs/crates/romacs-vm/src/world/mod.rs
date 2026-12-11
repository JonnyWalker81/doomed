//! World builds, the VM's side (DESIGN-M1 §5, §6): the recipe runs with
//! `host::Mode::Build`, and the VM marks where it is in the build and keeps
//! the P tracking.
//!
//! The tracking keeps the builder from computing anything from the values that
//! restore rebuilds (§6.2): the environment lists, `default-directory`, the
//! variables on the delayed list once startup has set them, and the random
//! state. Outside startup, a read or write of a tracked binding is noted as
//! not captured, naming the root and the site: what made it runs live. A `let` is exempt: it moves the
//! tracked value aside and back unread, and a binding it makes after the tracking
//! is the `let`'s own; the value it saved is still the root's (F2). So is
//! `boundp` of a bound root: that it is bound is no per-process fact.
//!
//! Root 6 keeps the startup re-run reading what the first run read (F1):
//! while startup runs, every variable it reads, every property it reads and
//! every function cell it calls through is recorded as an input, and after
//! it a write to an input is not captured, whatever value it stores. Reads
//! pass.
//! An in-place mutation has no write site, so the content of each input is
//! digested as startup ends and compared at the end of the recipe.
//!
//! A tracked variable's redirect becomes `Forwarded(Fwd::Tracked(slot))`, so
//! every access already takes the forwarded paths, whose `Tracking` arms check
//! the tracking and act through the redirect the tracking keeps. While startup
//! runs every variable is wrapped so, to observe its reads. No path of an
//! untracked variable changes. Calls are observed through the backtrace's
//! token counter (`Backtrace::observe`).
pub mod arena;
pub mod image;
pub mod store;
pub mod save;
pub mod safe;

use crate::data::Object;
use crate::forwarded::Fwd;
use crate::{Value, VariableRedirect, Vm, host};
use serde_json::json;

/// A tracked value's root (§6.2). `Observed` is no root: a variable startup
/// may read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Root {
    Observed = 0,
    Environment = 1,
    Directory = 2,
    Delayed = 3,
    Reseed = 4,
    Random = 5,
    Input = 6,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Read,
    Write,
    /// Of the value a `let` saved.
    SavedRead,
    SavedWrite,
}

/// What startup read (root 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Input {
    Variable(usize),
    /// A symbol's property, by its key symbol's slot.
    Property(usize, usize),
    /// A symbol's whole plist, as `symbol-plist` reads it.
    Plist(usize),
    Function(usize),
}

/// The P tracking of a build.
#[derive(Default)]
pub(crate) struct Tracking {
    cells: rustc_hash::FxHashMap<usize, Cell>,
    random: bool,
    /// The roots not interned when the build began, tracked as they are.
    pending: Vec<(&'static str, Root)>,
    /// The delayed list as startup began.
    delayed: Vec<usize>,
    /// The delayed list of the last startup run, which a later one computes
    /// again.
    superseded: Vec<usize>,
    /// Startup is running: variables are wrapped and reads are inputs.
    observing: bool,
    /// The inputs in first-read order, each once.
    inputs: Vec<Input>,
    seen: rustc_hash::FxHashSet<Input>,
    /// Each input's content digest as startup ended, or the kind of object
    /// that made it undigestable.
    digests: Vec<Result<String, &'static str>>,
    /// The variables startup wrote, each once, and their content digests
    /// as it ended; and the last superseded run's.
    outputs: Vec<usize>,
    output_digests: Vec<(usize, Result<String, &'static str>)>,
    /// Each as the superseded run left it and as the next run began.
    pub(super) previous_outputs: Vec<(usize, Result<String, &'static str>, Result<String, &'static str>)>,
}

/// A tracked variable: its root, the redirect the tracking keeps, and the
/// dynamic entries that bound it when it was tracked and are still bound. A
/// `let` of any other entry is newer than the tracking.
struct Cell {
    root: Root,
    redirect: Option<VariableRedirect>,
    older: Vec<usize>,
}

impl Vm {
    /// The VM is made: the recipe starts, and per-process host facts may no
    /// longer be read outside startup. In build mode the environment lists,
    /// `shell-file-name` (each process's SHELL), `default-directory` and the
    /// random state are tracked. A no-op outside build mode.
    pub fn world_begin(&mut self) {
        if host::mode() == host::Mode::Build {
            self.tracking = Some(Box::default());
            // HOST(slot:initial-environment, slot:process-environment): tracks the environment
            // lists by name; reads no slot
            let roots = [("process-environment", Root::Environment), ("initial-environment", Root::Environment),
                         // HOST(slot:exec-path): tracks the environment lists by name; reads no
                         // slot
                         ("exec-path", Root::Environment), ("shell-file-name", Root::Environment),
                         ("default-directory", Root::Directory)];
            for (name, root) in roots {
                // A build interns nothing a source boot does not, or symbols
                // would number differently: a root not interned yet is
                // tracked as it is (`observe_new_variable`).
                match self.names.get(name) {
                    Some(&slot) => self.track_variable(slot, root),
                    None => self.tracking_mut().pending.push((name, root)),
                }
            }
            self.tracking_mut().random = true;
        }
        host::begin_recipe();
    }

    /// Lift the tracking once the build has checked it (§5 step 4): every
    /// tracked variable gets back the redirect the tracking kept, so no build
    /// redirect is ever captured.
    pub fn world_lift(&mut self) {
        let Some(tracking) = self.tracking.take() else { return };
        for (slot, cell) in tracking.cells {
            self.variable_redirects[slot] = cell.redirect;
        }
    }

    /// Drop the values restore rebuilds before the capture collection
    /// (§5 step 5): the environment lists, with the strings they share, and
    /// the lowered code, whose handlers are addresses in this executable;
    /// each function is lowered again at its first call.
    pub fn world_normalize(&mut self) {
        self.mutator_rest.execution = crate::threaded::Program::default();
        self.mutator_rest.spare_programs.clear();
        // Compiled patterns' SIMD searchers hold function pointers; each is
        // compiled again at its first search.
        self.mutator_rest.regexp_cache = Default::default();
        self.file_name_patterns = crate::regexp::FileNamePatterns::default();
        // Compiled queries are plain Rust data (`query::Program`), but the
        // memo is keyed by each grammar's `TSLanguage` address, which moves
        // with each process; each is compiled again at first use.
        self.treesit_queries = crate::treesit::query_memo::Memo::default();
        self.flat_tables.forget();
        self.string_pool.clear();
        self.lambda_lists.clear();
        // An escape deferred in the builder is that session's own.
        self.drop_deferred_escapes();
        self.pane_headers = crate::display::HeaderParts::default();
        self.idle_since = None;
        // HOST(slot:exec-path, slot:initial-environment, slot:process-environment): clears the
        // environment lists before a world capture; restore rebuilds them
        for name in ["process-environment", "initial-environment", "exec-path"] {
            let slot = self.slot(name);
            self.set_var(slot, Value::NIL);
        }
        self.environment_snapshot = None;
        self.isolate_forget_claim();
    }

    /// A top-level form of a loaded file ends: a re-seed form's variable is
    /// tracked from here (root 4); the build host's form leaves `system-name`
    /// to be read again.
    pub(crate) fn world_form_done(&mut self) {
        if self.tracking.is_none() {
            return;
        }
        if let Some(name) = host::reseed_output() {
            let slot = self.slot(name);
            self.track_variable(slot, Root::Reseed);
        }
        // The build host is baked, unrecorded, into `emacs-build-system'
        // only: `system-name' does not keep it, so a later reader in the
        // build asks the host, and its read is keyed.
        if host::at_baked_host() {
            self.forget_system_name();
        }
    }

    /// `romacs--startup-phase`: the startup function's run begins (ON) or
    /// ends. While it runs, its reads are observed. At its end the variables
    /// then on the delayed list are tracked, and writes to its inputs are not captured.
    /// A no-op outside build mode.
    pub(crate) fn startup_phase(&mut self, on: bool) {
        if host::mode() != host::Mode::Build || !host::switch_startup(on) {
            return;
        }
        if on {
            // A later run supersedes the earlier: it computes the delayed
            // variables again and reads its own inputs, and restore takes
            // only it (`romacs-startup-function').
            if host::startups() > 1 {
                self.supersede_startup();
            }
            let slot = self.slot("custom-delayed-init-variables");
            let mut tail = self.variable_value(slot).unwrap_or(Value::NIL);
            let mut delayed = Vec::new();
            while let Ok((symbol, rest)) = self.cons_pair(tail) {
                if let Some(slot) = symbol.index_if(7).and_then(|i| i.checked_sub(1)) {
                    delayed.push(self.indirect_variable(slot));
                }
                tail = rest;
            }
            // Once the first run ends the list is t: a later run computes
            // the first run's variables.
            if delayed.is_empty() {
                delayed = self.tracking_mut().superseded.clone();
            }
            self.tracking_mut().delayed = delayed;
            self.tracking_mut().observing = true;
            for slot in 0..self.variable_redirects.len() {
                if self.variable_redirects[slot].is_some() {
                    self.track_variable(slot, Root::Observed);
                }
            }
            self.mutator.backtrace.observe();
            self.set_call_flag(crate::CALL_OBSERVING, true);
        } else {
            self.end_startup();
        }
    }

    /// A later startup run begins: the earlier run's delayed variables and
    /// inputs leave the tracking, which the later run tracks again as it ends.
    fn supersede_startup(&mut self) {
        let tracking = self.tracking_mut();
        let earlier: Vec<usize> = tracking.cells.iter()
            .filter(|(_, cell)| matches!(cell.root, Root::Delayed | Root::Input)).map(|(&slot, _)| slot).collect();
        tracking.inputs.clear();
        tracking.seen.clear();
        tracking.digests.clear();
        tracking.outputs.clear();
        let previous = std::mem::take(&mut tracking.output_digests);
        let previous = previous.into_iter().map(|(slot, first)| (slot, first, self.input_digest(Input::Variable(slot)))).collect();
        self.tracking_mut().previous_outputs = previous;
        for slot in earlier {
            if let Some(cell) = self.tracking_mut().cells.remove(&slot) {
                self.variable_redirects[slot] = cell.redirect;
            }
        }
    }

    fn end_startup(&mut self) {
        let calls = self.mutator.backtrace.observed();
        self.set_call_flag(crate::CALL_OBSERVING, false);
        let tracking = self.tracking_mut();
        tracking.observing = false;
        let observed: Vec<usize> = tracking.cells.iter().filter(|(_, cell)| cell.root == Root::Observed).map(|(&slot, _)| slot).collect();
        for slot in observed {
            let cell = self.tracking_mut().cells.remove(&slot).expect("an observed cell");
            self.variable_redirects[slot] = cell.redirect;
        }
        for slot in calls {
            self.observe_function(slot);
        }
        let delayed = std::mem::take(&mut self.tracking_mut().delayed);
        self.tracking_mut().superseded = delayed.clone();
        let names: Vec<&str> = delayed.iter().map(|&slot| self.symbol_names[slot].as_str()).collect();
        host::record("delayed", json!({"symbols": names}));
        for slot in delayed {
            self.track_variable(slot, Root::Delayed);
        }
        let inputs = self.tracking_mut().inputs.clone();
        for &input in &inputs {
            if let Input::Variable(slot) = input {
                self.track_variable(slot, Root::Input);
            }
        }
        let digests: Vec<_> = inputs.iter().map(|&input| self.input_digest(input)).collect();
        for (&input, digest) in inputs.iter().zip(&digests) {
            let mut item = self.input_json(input);
            match digest {
                Ok(digest) => {
                    item["digest"] = json!(digest);
                    host::record("input", item);
                }
                // Its later changes could not be found.
                Err(kind) => {
                    item["object"] = json!(kind);
                    host::note_uncaptured("undigestable", item);
                }
            }
        }
        self.tracking_mut().digests = digests;
        let outputs = std::mem::take(&mut self.tracking_mut().outputs);
        let output_digests = outputs.into_iter().map(|slot| (slot, self.input_digest(Input::Variable(slot)))).collect();
        self.tracking_mut().output_digests = output_digests;
    }

    fn tracking_mut(&mut self) -> &mut Tracking {
        self.tracking.as_mut().expect("a build's tracking")
    }

    /// Put the variable at SLOT behind the tracking as ROOT; a tracked one keeps
    /// its root. A buffer-local variable cannot be tracked, which is noted
    /// as not captured; one is not observed.
    pub(crate) fn track_variable(&mut self, slot: usize, root: Root) {
        self.forwarding(slot);
        let redirect = self.variable_redirects.get(slot).copied().flatten();
        match redirect {
            Some(VariableRedirect::Forwarded(Fwd::Tracked(_))) => {}
            Some(VariableRedirect::Plain | VariableRedirect::PlainWritable | VariableRedirect::Forwarded(_)) => {
                // HOST(dynamic:saved): reads the bound variable, not the saved value
                let older = (0..self.mutator.dynamic.len()).filter(|&at| self.mutator.dynamic[at].0 == slot).collect();
                self.tracking_mut().cells.insert(slot, Cell { root, redirect, older });
                self.variable_redirects[slot] = Some(VariableRedirect::Forwarded(Fwd::Tracked(slot as u32)));
            }
            _ if root == Root::Observed => {}
            _ => host::note_uncaptured("untrackable", json!({"root": root as u8, "symbol": self.symbol_names[slot]})),
        }
    }

    /// While startup runs, a variable whose redirect is first resolved is
    /// observed too.
    pub(crate) fn observe_new_variable(&mut self, slot: usize) {
        let pending = self.tracking.as_ref().and_then(|tracking| tracking.pending.iter().position(|(name, _)| *name == self.symbol_names[slot]));
        if let Some(at) = pending {
            let (_, root) = self.tracking_mut().pending.swap_remove(at);
            self.track_variable(slot, root);
        } else if self.tracking.as_ref().is_some_and(|tracking| tracking.observing) {
            self.track_variable(slot, Root::Observed);
        }
    }
}

fn access_name(access: Access) -> &'static str {
    match access {
        Access::Read => "read",
        Access::Write => "write",
        Access::SavedRead | Access::SavedWrite => "saved",
    }
}

impl Vm {
    /// Reclassify the plain write path after a watcher change, including the
    /// redirect a world build will put back when tracking ends.
    pub(super) fn refresh_plain_write_redirect(&mut self, slot: usize) {
        use VariableRedirect::{Plain, PlainWritable};
        let redirect = self.plain_write_redirect(slot);
        if let Some(live @ Some(Plain | PlainWritable)) = self.variable_redirects.get_mut(slot) {
            *live = Some(redirect);
        }
        if let Some(cell) = self.tracking.as_mut().and_then(|tracking| tracking.cells.get_mut(&slot))
            && matches!(cell.redirect, Some(Plain | PlainWritable))
        {
            cell.redirect = Some(redirect);
        }
    }

    fn tracked_cell(&self, slot: usize) -> Option<&Cell> {
        self.tracking.as_ref()?.cells.get(&slot)
    }

    /// SLOT's own redirect: the one the tracking keeps while it is tracked, else
    /// the one it has. The localness inspections ask this, so a tracked
    /// buffer-local variable (a tainted `defvar-local`) stays buffer-local
    /// to them.
    pub(crate) fn kept_redirect(&self, slot: usize) -> Option<VariableRedirect> {
        match self.tracked_cell(slot) {
            Some(cell) => cell.redirect,
            None => self.variable_redirects.get(slot).copied().flatten(),
        }
    }

    /// The forwarding the tracking keeps for SLOT, for the kind queries.
    pub(crate) fn tracked_forwarding(&self, slot: usize) -> Option<Fwd> {
        match self.tracked_cell(slot)?.redirect {
            Some(VariableRedirect::Forwarded(fwd)) => Some(fwd),
            _ => None,
        }
    }

    /// F on the variable at SLOT as its own redirect has it, unchecked. The
    /// redirect F leaves is the one the tracking keeps; one F made buffer-local
    /// (`make-local-variable`, already noted) leaves the tracking. Any other
    /// variable is F's as it is.
    pub(crate) fn untracked<T>(&mut self, slot: usize, f: impl FnOnce(&mut Vm) -> T) -> T {
        let Some(own) = self.tracked_cell(slot).map(|cell| cell.redirect) else {
            return f(self);
        };
        let tracked = std::mem::replace(&mut self.variable_redirects[slot], own);
        let result = f(self);
        let before = own;
        let own = self.variable_redirects[slot];
        // Made buffer-local by F: leaves the tracking. One tracked while
        // buffer-local already (a tainted `defvar-local`) stays.
        if own != before && matches!(own, Some(VariableRedirect::Localized | VariableRedirect::LocalizedForwarded(_))) {
            self.tracking_mut().cells.remove(&slot);
        } else {
            self.variable_redirects[slot] = tracked;
            if let Some(cell) = self.tracking.as_mut().and_then(|tracking| tracking.cells.get_mut(&slot)) {
                cell.redirect = own;
            }
        }
        result
    }

    /// Whether `boundp` of SLOT answers t without a read: its value is
    /// tracked, as the process's, but that it is bound is not. An unbound
    /// root is read through the tracking, and a read startup observes stays
    /// its input.
    pub(crate) fn tracked_and_bound(&mut self, slot: usize) -> bool {
        self.tracked_cell(slot).is_some_and(|cell| cell.root != Root::Observed)
            && self.untracked(slot, |vm| vm.variable_value(slot)).is_ok_and(|value| value != Value::UNBOUND)
    }

    /// An ACCESS to the tracked variable at SLOT, then F through its own
    /// redirect.
    pub(crate) fn tracked<T>(&mut self, slot: usize, access: Access, f: impl FnOnce(&mut Vm) -> T) -> T {
        let buffer = self.buffer_cell();
        self.tracked_access(slot, access, buffer);
        self.untracked(slot, f)
    }

    /// Note ACCESS to the tracked variable at SLOT in BUFFER as not captured, unless
    /// startup is running or a `let` newer than the tracking holds the binding
    /// (`default-directory`'s in BUFFER). A saved value is always the root's.
    /// An input notes writes only. While startup runs, a read of an
    /// observed variable makes it an input.
    pub(crate) fn tracked_access(&mut self, slot: usize, access: Access, buffer: Value) {
        let Some(cell) = self.tracked_cell(slot) else { return };
        let read = matches!(access, Access::Read | Access::SavedRead);
        if host::in_startup() {
            if cell.root == Root::Observed {
                // HOST(pure): the world recorder's own output, not a process's
                if read { self.observe(Input::Variable(slot)) } else { self.output(slot) }
            }
            return;
        }
        if (cell.root == Root::Input && read) || host::reseed_reads(&self.symbol_names[slot]) {
            return;
        }
        let per_buffer = matches!(cell.redirect, Some(VariableRedirect::Forwarded(Fwd::Buffer(_))));
        let saved = matches!(access, Access::SavedRead | Access::SavedWrite);
        // HOST(dynamic:saved): reads the bound variable, owner or flag, not the saved value
        let shadowed = !saved && self.mutator.dynamic.iter().enumerate().any(|(at, &(bound, _, owner, kind))|
            bound == slot && !cell.older.contains(&at) && (!per_buffer || kind == crate::Let::Default || owner == buffer)
                && self.binding_here(slot, owner));
        if !shadowed {
            let within = self.innermost_function();
            host::note_uncaptured("per-process", json!({"root": cell.root as u8, "access": access_name(access),
                                         "symbol": self.symbol_names[slot], "in": within, "calls": self.innermost_calls(8)}));
        }
    }

    /// The functions of the innermost COUNT Lisp calls, innermost first,
    /// for a reader of what was not captured to find the code that made it.
    pub(super) fn innermost_calls(&self, count: usize) -> Vec<String> {
        self.backtrace_functions().take(count).filter_map(|function| self.symbol_name_of(function)).collect()
    }

    /// The function the innermost Lisp call is in, for the reader of what
    /// was not captured: the site names the top-level form, this the code under it.
    pub(super) fn innermost_function(&self) -> Option<String> {
        self.backtrace_functions().next().and_then(|function| self.symbol_name_of(function))
    }

    /// ACCESS to the value a `let` saved in dynamic entry AT, by
    /// `default-toplevel-value` and its kin. The oldest entry newer than the
    /// tracking saved the root's value.
    pub(crate) fn tracked_saved(&mut self, slot: usize, at: usize, access: Access) {
        if self.tracked_cell(slot).is_some_and(|cell| !cell.older.contains(&at)) {
            self.tracked_access(slot, access, Value::NIL);
        }
    }

    /// The tracked variable at SLOT lost its innermost binding, the dynamic
    /// entry past the stack's end.
    pub(crate) fn tracked_unbound(&mut self, slot: usize) {
        let at = self.mutator.dynamic.len();
        if let Some(cell) = self.tracking.as_mut().and_then(|tracking| tracking.cells.get_mut(&slot)) {
            cell.older.retain(|&older| older != at);
        }
    }

    /// A `let` of the tracked variable at SLOT is made or ends: its watchers
    /// would be handed the root's value, so outside startup a build does not
    /// capture a watched root. An input's value may be read.
    pub(crate) fn tracked_watched(&mut self, slot: usize) {
        if self.variable_trapped(slot) && !host::in_startup()
            && self.tracked_cell(slot).is_some_and(|cell| !matches!(cell.root, Root::Observed | Root::Input))
        {
            host::note_uncaptured("per-process", json!({"root": self.tracked_cell(slot).unwrap().root as u8, "access": "watched",
                                         "symbol": self.symbol_names[slot]}));
        }
    }

    /// A backtrace's read of the binding of SLOT in dynamic entry AT,
    /// OWNER's, whether it is current or a newer `let` saved it. A binding
    /// older than the tracking holds the root's value.
    pub(crate) fn tracked_binding(&mut self, slot: usize, at: usize, owner: Value) {
        if self.tracked_cell(slot).is_some_and(|cell| cell.older.contains(&at)) {
            self.tracked_access(slot, Access::SavedRead, owner);
        }
    }

    fn observe(&mut self, input: Input) {
        let tracking = self.tracking_mut();
        if tracking.seen.insert(input) {
            tracking.inputs.push(input);
        }
    }

    /// Startup wrote the variable at SLOT. A variable the primitives set to
    /// report the operation they just did is none of its outputs: startup
    /// computes nothing there for the session, whose every read reports
    /// its own (GNU's coding.c sets `last-coding-system-used' at each
    /// decode and encode).
    fn output(&mut self, slot: usize) {
        const REPORTS: &[&str] = &["last-coding-system-used"];
        if REPORTS.contains(&self.symbol_names[slot].as_str()) {
            return;
        }
        let tracking = self.tracking_mut();
        if !tracking.outputs.contains(&slot) {
            tracking.outputs.push(slot);
        }
    }

    /// While startup runs, `get` of SYMBOL's property KEY (None: its whole
    /// plist) is an input. After it, a write of one is not captured.
    pub(crate) fn tracked_property(&mut self, symbol: Value, key: Option<Value>, access: Access, _stored: Option<Value>) {
        let Some(tracking) = self.tracking.as_ref() else { return };
        let (Some(slot), key) = (symbol.index_if(7).and_then(|i| i.checked_sub(1)), key.and_then(|k| k.index_if(7)).map(|i| i - 1)) else { return };
        if tracking.observing {
            if access == Access::Read {
                self.observe(key.map_or(Input::Plist(slot), |key| Input::Property(slot, key)));
            }
            return;
        }
        let written = tracking.seen.contains(&Input::Plist(slot)) || match key {
            Some(key) => tracking.seen.contains(&Input::Property(slot, key)),
            None => tracking.inputs.iter().any(|&input| matches!(input, Input::Property(s, _) if s == slot)),
        };
        if access == Access::Write && written {
            let property = key.map(|key| self.symbol_names[key].clone());
            host::note_uncaptured("per-process", json!({"root": Root::Input as u8, "access": "write", "symbol": self.symbol_names[slot], "property": property}));
        }
    }

    /// A write of SLOT's function cell: an input's is not captured.
    pub(crate) fn tracked_function(&mut self, slot: usize) {
        if self.tracking.as_ref().is_some_and(|tracking| !tracking.observing && tracking.seen.contains(&Input::Function(slot))) {
            host::note_uncaptured("per-process", json!({"root": Root::Input as u8, "access": "write", "symbol": self.symbol_names[slot], "function": true}));
        }
    }

    /// A call through SLOT, and every symbol its function cell names in turn.
    fn observe_function(&mut self, mut slot: usize) {
        for _ in 0..self.slots.len() {
            if self.tracking_mut().seen.contains(&Input::Function(slot)) {
                return;
            }
            self.observe(Input::Function(slot));
            match self.slots[slot].function.index_if(7).and_then(|i| i.checked_sub(1)) {
                Some(next) => slot = next,
                None => return,
            }
        }
    }

    /// The content check that canonicalize will make: each input whose
    /// content changed since startup ended is noted as not captured, naming it. A mutation in
    /// place (`setcar`, `puthash`) has no write site; this finds it.
    pub fn world_check_inputs(&mut self) {
        let Some(tracking) = self.tracking.as_ref() else { return };
        let checks: Vec<(Input, String)> = tracking.inputs.iter().copied().zip(tracking.digests.iter().cloned())
            .filter_map(|(input, digest)| Some((input, digest.ok()?))).collect();
        for (input, digest) in checks {
            if self.input_digest(input).as_ref() != Ok(&digest) {
                let mut item = self.input_json(input);
                item["access"] = json!("changed");
                item["root"] = json!(Root::Input as u8);
                host::note_uncaptured("per-process", item);
            }
        }
    }

    fn input_json(&self, input: Input) -> serde_json::Value {
        let name = |slot: usize| self.symbol_names[slot].clone();
        match input {
            Input::Variable(slot) => json!({"input": "variable", "symbol": name(slot)}),
            Input::Property(slot, key) => json!({"input": "property", "symbol": name(slot), "property": name(key)}),
            Input::Plist(slot) => json!({"input": "plist", "symbol": name(slot)}),
            Input::Function(slot) => json!({"input": "function", "symbol": name(slot)}),
        }
    }

    fn input_digest(&mut self, input: Input) -> Result<String, &'static str> {
        let value = match input {
            Input::Variable(slot) => self.untracked(slot, |vm| vm.default_value(slot)).unwrap_or(Value::UNBOUND),
            Input::Property(slot, key) => self.plist_lookup(self.slots[slot].plist, Value::reference(key + 1, 7)),
            Input::Plist(slot) => self.slots[slot].plist,
            Input::Function(slot) => self.slots[slot].function,
        };
        self.content_digest(value)
    }

    /// SHA-256 of VALUE's content: the structure and bytes of the conses,
    /// strings with their text properties, vectors, records, bool vectors,
    /// char tables, syntax tables, hash tables (with their test, weakness,
    /// size, free list and each entry's stored hash), closures and cells it
    /// reaches, each once; a later reach names the first by its order. A
    /// stored hash that read a heap index digests as only that fact.
    /// Every object leads with its kind and every variable-length field with
    /// its length, so no two contents share a byte stream. Nothing depends
    /// on an arena index, which a collection moves. An object whose
    /// observable state this cannot read, such as a buffer, a marker or a
    /// process, is an error naming its kind.
    fn content_digest(&self, value: Value) -> Result<String, &'static str> {
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();
        let mut seen = rustc_hash::FxHashMap::default();
        let mut stack = vec![value];
        while let Some(v) = stack.pop() {
            hasher.update(v.tag().to_le_bytes());
            if matches!(v.tag(), 0 | 3 | 4 | 5) {
                let order = seen.len();
                let first = *seen.entry(v.0).or_insert(order);
                hasher.update([u8::from(first != order)]);
                if first != order {
                    hasher.update(first.to_le_bytes());
                    continue;
                }
            }
            match (v.tag(), self.object_if(v)) {
                (3, _) => {
                    let (car, cdr) = self.cons_pair(v).expect("a cons");
                    stack.extend([cdr, car]);
                }
                (4, _) => {
                    let closure = &self.closures[v.payload() as usize];
                    hasher.update(closure.function.to_le_bytes());
                    hasher.update([closure.captures.len(), closure.metadata.len()].map(usize::to_le_bytes).concat());
                    stack.push(closure.document);
                    stack.extend(closure.metadata.iter().chain(&closure.captures).rev());
                }
                (5, _) => stack.push(self.read_capture_cell(v.payload() as usize)),
                (7, _) if v != Value::UNBOUND => {
                    let slot = v.payload() as usize - 1;
                    let name = &self.symbol_names[slot];
                    framed(&mut hasher, name.as_bytes());
                    let interned = self.names.get(name) == Some(&slot);
                    hasher.update([u8::from(interned)]);
                    if !interned {
                        hasher.update(v.0.to_le_bytes());
                    }
                }
                (_, Some(Object::String(text) | Object::RawString(text))) => {
                    hasher.update([b's', u8::from(text.is_multibyte())]);
                    framed(&mut hasher, text.bytes());
                    stack.extend(property_runs(&text.properties, &self.store_pool, text.bytes().len(), &mut hasher));
                }
                (_, Some(Object::Bytes(bytes))) => {
                    hasher.update([b'y']);
                    framed(&mut hasher, bytes);
                }
                (_, Some(Object::Float(f))) => {
                    hasher.update([b'f']);
                    hasher.update(f.to_bits().to_le_bytes());
                }
                (_, Some(Object::Bignum(n))) => {
                    hasher.update([b'n']);
                    framed(&mut hasher, &n.to_signed_bytes_le());
                }
                (_, Some(object @ (Object::Vector(items) | Object::Record(items)))) => {
                    hasher.update([if matches!(object, Object::Record(_)) { b'r' } else { b'v' }]);
                    hasher.update(items.len().to_le_bytes());
                    stack.extend(items.iter().rev());
                }
                (_, Some(Object::BoolVector(bits))) => {
                    hasher.update([b'b']);
                    framed(&mut hasher, bits.printed().as_bytes());
                }
                (_, Some(Object::CharTable(table))) => {
                    hasher.update([b'c']);
                    stack.extend(char_table_content(table, &mut hasher)?);
                }
                (_, Some(Object::SyntaxTable(entries))) => {
                    hasher.update([b't']);
                    hasher.update(entries.len().to_le_bytes());
                    for (&at, &class) in entries {
                        hasher.update(at.to_le_bytes());
                        hasher.update([class as u8]);
                    }
                }
                (_, Some(Object::HashTable(table))) => {
                    hasher.update([b'h', table.test.code(), table.weakness as u8]);
                    if let crate::hash::Test::User(name, _) = table.test { hasher.update(name.0.to_le_bytes()); }
                    hasher.update([table.size(), table.count()].map(usize::to_le_bytes).concat());
                    let free: Vec<u8> = table.free_slots().iter().flat_map(|slot| slot.to_le_bytes()).collect();
                    framed(&mut hasher, &free);
                    for (slot, key, value) in table.entries() {
                        match table.content_hash(slot) {
                            Some(hash) => {
                                hasher.update([b'k']);
                                hasher.update(hash.to_le_bytes());
                            }
                            None => hasher.update([b'i']),
                        }
                        stack.extend([value, key]);
                    }
                }
                (_, Some(object)) => return Err(object_kind(object)),
                _ => {
                    hasher.update([b'_']);
                    hasher.update(v.0.to_le_bytes());
                }
            }
        }
        Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    /// A use of the random state (root 5).
    pub(crate) fn track_random(&self) {
        if self.random_tracked() {
            host::note_uncaptured("per-process", json!({"root": Root::Random as u8, "access": "read", "symbol": "random state"}));
        }
    }

    /// Whether a use of the random state now is not captured (root 5).
    pub(crate) fn random_tracked(&self) -> bool {
        self.tracking.as_ref().is_some_and(|tracking| tracking.random) && !host::in_startup()
    }
}

/// BYTES into HASHER, after their length.
fn framed(hasher: &mut sha2::Sha256, bytes: &[u8]) {
    use sha2::Digest;
    hasher.update(bytes.len().to_le_bytes());
    hasher.update(bytes);
}

/// TEXT's property runs as Lisp sees them, their count and each run's
/// bounds into HASHER: the property keys' symbols and the values, for the
/// caller to digest.
fn property_runs(
    properties: &crate::data::StringProperties,
    pool: &crate::store_val::StorePool,
    len: usize,
    hasher: &mut sha2::Sha256,
) -> Vec<Value> {
    use sha2::Digest;
    let runs: Vec<_> = if properties.is_empty() {
        Vec::new()
    } else {
        properties.runs().iter(0..len).collect()
    };
    hasher.update(runs.len().to_le_bytes());
    let mut values = Vec::new();
    for (range, set) in runs {
        hasher.update([range.start, range.end, set.props().len()].map(usize::to_le_bytes).concat());
        for p in set.props() {
            values.extend([crate::store_val::key_from_store(p.key).symbol(), pool.resolve(&p.value)]);
        }
    }
    values.reverse();
    values
}

/// TABLE's mapping, as `aref` reads it, ASCII slot included: the count of
/// extras and each run of characters that share a value, into HASHER; the
/// purpose, default, parent, extras and run values, for the caller to
/// digest.
fn char_table_content(table: &crate::char_table::CharTable, hasher: &mut sha2::Sha256) -> Result<Vec<Value>, &'static str> {
    use sha2::Digest;
    let mut values = vec![table.purpose(), table.default(), table.parent()];
    hasher.update(table.extras().len().to_le_bytes());
    values.extend(table.extras());
    let span = |at| table.span(at).map_err(|_| "char-table");
    let (mut from, (mut value, _, mut to)) = (0, span(0)?);
    while to + 1 < crate::char_table::CharTable::LEN {
        let (next, start, end) = span(to + 1)?;
        if next != value {
            hasher.update([from, to].map(usize::to_le_bytes).concat());
            values.push(value);
            (from, value) = (start, next);
        }
        to = end;
    }
    hasher.update([from, to].map(usize::to_le_bytes).concat());
    values.push(value);
    values.reverse();
    Ok(values)
}

/// The kind of an object whose content `content_digest` cannot read.
fn object_kind(object: &Object) -> &'static str {
    match object {
        Object::Window(_) => "window",
        Object::Frame(_) => "frame",
        Object::Terminal(_) => "terminal",
        Object::WindowConfiguration(_) => "window-configuration",
        Object::Sqlite(_) => "sqlite",
        Object::Treesit(_) => "treesit",
        Object::Process(_) => "process",
        Object::SubCharTable(_) => "sub-char-table",
        Object::Buffer(_) => "buffer",
        Object::Marker(_) => "marker",
        Object::Overlay(_) => "overlay",
        Object::ByteBuffer(_) => "byte buffer",
        Object::Obarray(_) => "obarray",
        _ => "object",
    }
}

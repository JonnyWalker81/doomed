//! Variable designation, and where a variable's value is: its symbol's
//! slot, a built-in's native storage, or the current buffer's own locals
//! (`local_vars.rs`); never its Lisp-visible plist.

#[cfg(test)]
#[path = "variable_read_tests.rs"]
mod variable_read_tests;

#[cfg(test)]
mod reclamation_tests {
    use super::*;

    #[test]
    fn unrelated_global_reads_do_not_visit_symbols_with_local_bindings() {
        let mut vm = Vm::new();
        for name in ["make-local-variable", "make-variable-buffer-local", "set-buffer", "get-buffer-create"] {
            assert_eq!(vm.eval_source_raw(&format!("(fboundp '{name})")).unwrap(), Value::TRUE, "missing {name}");
        }
        vm.eval_source_raw("(defvar redirect-global 17) (defvar redirect-local 1) (defvar redirect-auto 2)").unwrap();
        assert_eq!(vm.eval_source_raw("(let ((redirect-global 19)) redirect-global)").unwrap(), Value::integer(19).unwrap());
        assert_eq!(vm.eval_source_raw("redirect-global").unwrap(), Value::integer(17).unwrap());
        vm.eval_source_raw("(set-buffer (get-buffer-create \"redirect-A\")) (make-local-variable 'redirect-local) (setq redirect-local 5) (make-variable-buffer-local 'redirect-auto) (setq redirect-auto 6)").unwrap();
        assert_eq!(vm.eval_source_raw("(+ redirect-local 0)").unwrap(), Value::integer(5).unwrap(), "localized read");
        assert_eq!(vm.eval_source_raw("(let ((redirect-local 9)) redirect-local)").unwrap(), Value::integer(9).unwrap());
        assert_eq!(vm.eval_source_raw("redirect-local").unwrap(), Value::integer(5).unwrap());
        vm.eval_source_raw("(set-buffer (get-buffer-create \"redirect-B\"))").unwrap();
        assert_eq!(vm.eval_source_raw("redirect-local").unwrap(), Value::integer(1).unwrap(), "other buffer inherits default");
        assert_eq!(vm.eval_source_raw("(let ((redirect-local 8)) (set-buffer (get-buffer-create \"redirect-A\")) redirect-local)").unwrap(), Value::integer(5).unwrap(), "localized default binding is buffer-qualified");
        assert_eq!(vm.eval_source_raw("redirect-local").unwrap(), Value::integer(5).unwrap());
        vm.eval_source_raw("(set-buffer (get-buffer-create \"redirect-B\"))").unwrap();
        assert_eq!(vm.eval_source_raw("redirect-local").unwrap(), Value::integer(1).unwrap(), "default restored");
        assert_eq!(vm.eval_source_raw("redirect-auto").unwrap(), Value::integer(2).unwrap(), "automatic local leaves the other buffer default alone");
        vm.eval_source_raw("(set-buffer (get-buffer-create \"redirect-A\"))").unwrap();
        assert_eq!(vm.eval_source_raw("redirect-auto").unwrap(), Value::integer(6).unwrap());
        // The per-buffer table is held by the symbol's value redirect, as in
        // GNU (SYMBOL_LOCALIZED), never on its Lisp plist. The plist used to
        // hold it under a name-keyed slot Lisp could overwrite; now no plist
        // operation can reach it: symbol-plist does not show it, and
        // replacing or clearing the plist keeps both the table and the
        // set-only redirect.
        let local = vm.slot("redirect-local");
        let redirect = vm.variable_redirects[local];
        assert_eq!(redirect, Some(VariableRedirect::Localized));
        assert_eq!(vm.eval_source_raw("(symbol-plist 'redirect-local)").unwrap(), Value::NIL, "local table hidden from the plist");
        vm.eval_source_raw("(setplist 'redirect-local (list 'note 1))").unwrap();
        assert_eq!(vm.variable_value(local).unwrap(), Value::integer(5).unwrap(), "plist replacement keeps the local value");
        vm.eval_source_raw("(setplist 'redirect-local nil)").unwrap();
        assert_eq!(vm.variable_value(local).unwrap(), Value::integer(5).unwrap(), "plist clearing keeps the local value");
        assert_eq!(vm.variable_redirects[local], redirect, "clearing a plist cannot clear its redirect");
        // A plist populated before the symbol is ever a variable does not
        // make it localized, and later localization still works.
        vm.eval_source_raw("(put 'redirect-late-owner 'note 1)").unwrap();
        vm.declare_special_raw("redirect-late-owner", Value::integer(4).unwrap());
        let late = vm.slot("redirect-late-owner");
        assert_eq!(vm.variable_value(late).unwrap(), Value::integer(4).unwrap(), "a plist alone is not a local table");
        vm.eval_source_raw("(make-local-variable 'redirect-late-owner) (setq redirect-late-owner 6)").unwrap();
        assert_eq!(vm.variable_value(late).unwrap(), Value::integer(6).unwrap(), "plist populated before localization");
        assert_eq!(vm.eval_source_raw("(get 'redirect-late-owner 'note)").unwrap(), Value::integer(1).unwrap(), "localization keeps the plist");
        let global = vm.slot("redirect-global");
        let mut probes = Vec::new();
        for count in [0, 100, 2_000, 20_000] {
            for i in vm.names.len()..count { vm.slot(&format!("redirect-padding-{i}")); }
            vm.test_stats.variable_read_probes.set(0);
            for _ in 0..32 {
                assert_eq!(vm.variable_value(global).unwrap(), Value::integer(17).unwrap());
            }
            probes.push((count, vm.test_stats.variable_read_probes.get()));
        }
        eprintln!("global read symbol visits: {probes:?}");
        assert_eq!(probes.iter().map(|(_, probes)| probes).sum::<usize>(), 0, "unrelated global reads must not inspect symbols at any symbol count: {probes:?}");
    }

    /// `localized` answers from the slot's own redirect, and asks the
    /// tracking only of a tracked variable: for every other kind of
    /// redirect it answers as the redirect the tracking keeps.
    #[test]
    fn localized_agrees_with_the_kept_redirect_for_every_kind() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defvar lk-plain 1) (defvar lk-auto 2) (make-variable-buffer-local 'lk-auto)
          (defvar lk-explicit 3) (make-local-variable 'lk-explicit) (defvaralias 'lk-alias 'lk-plain)
          (make-local-variable 'undo-limit)").unwrap();
        let mut seen = Vec::new();
        for name in ["lk-plain", "lk-auto", "lk-explicit", "lk-alias", "undo-limit", "inhibit-modification-hooks", "undo-strong-limit", "print-length", "fill-column", "most-positive-fixnum", "never-a-variable"] {
            let slot = vm.slot(name);
            let fast = vm.localized(slot);
            let redirect = vm.variable_redirects[slot];
            let kept = matches!(vm.kept_redirect(slot), Some(VariableRedirect::Localized | VariableRedirect::LocalizedForwarded(_)));
            assert_eq!(fast, kept, "{name}: {redirect:?}");
            seen.push(std::mem::discriminant(&redirect.expect("resolved")));
        }
        for kind in [VariableRedirect::Plain, VariableRedirect::PlainWritable, VariableRedirect::Localized, VariableRedirect::Alias(0),
                     VariableRedirect::LocalizedForwarded(forwarded::Fwd::Int(0)), VariableRedirect::Forwarded(forwarded::Fwd::Int(0))] {
            assert!(seen.contains(&std::mem::discriminant(&kind)), "no case of {kind:?}");
        }
    }

    #[test]
    fn a_killed_buffers_locals_go_with_it() {
        let mut vm = Vm::new();
        let mut counts = Vec::new();
        for _ in 0..3 {
            vm.eval_source_raw("(dotimes (i 1000) (with-temp-buffer (make-local-variable 's124-pool)))").unwrap();
            let slot = vm.slot("s124-pool");
            let redirect = vm.variable_redirects[slot];
            assert_eq!(redirect, Some(VariableRedirect::Localized));
            vm.collect(&mut []);
            assert_eq!(vm.variable_redirects[slot], redirect, "a kill retains the symbol redirect");
            assert!(vm.localized(slot));
            counts.push(vm.slots.len());
        }
        assert_eq!(counts[0], counts[2], "locals take no symbol slots: {counts:?}");
    }
}
use super::*;

#[cfg(test)]
thread_local! {
    /// The variables this thread's VMs have read through `Vm::variable_value`.
    static VARIABLE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// The variables this thread's VMs have read through `Vm::variable_value`.
#[cfg(test)]
pub(crate) fn variable_reads() -> usize {
    VARIABLE_READS.with(std::cell::Cell::get)
}

/// Where the current buffer has a variable's value (`Vm::binding`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Binding {
    /// The default: the symbol's value cell or a built-in's native storage.
    Default,
    /// The current buffer's local.
    Local(LocalEntry),
}

/// A buffer's local of a variable: the buffer's object index, and where the
/// entry is in its store, good until the store next changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LocalEntry {
    pub(crate) buffer: usize,
    pub(crate) at: usize,
}

/// A change to one buffer's local of a variable (`Vm::store_local`).
#[derive(Clone, Copy, Debug)]
pub(crate) enum LocalStore {
    /// Give the buffer a local with this value, unless it has one.
    Make(Value),
    /// Store this value in the local it has.
    Set(Value),
    /// Drop the local it has.
    Kill,
}

/// Where one buffer's value of a variable is read from.
#[derive(Clone, Copy)]
enum Place {
    /// A symbol slot's value cell: the variable's default.
    Slot(usize),
    /// The buffer's local of the variable, this symbol.
    Local(Value),
    /// A built-in's native storage.
    Native(forwarded::Fwd),
    /// Found at each read: an alias, a per-buffer or a tracked built-in.
    Each,
}

/// Variables a primitive reads at every call, and where their values in one
/// buffer are (`Vm::read_places`): GNU reads a C variable, into which
/// set-buffer swapped the buffer's binding. A place holds for its buffer
/// until the buffer's locals change which variables they hold
/// (`LocalVars::version`) or a collection moves the buffer
/// (`Forwarded::collection_epoch`), and while the variable's redirect is the one
/// it was found under (an alias, a tracking and a first localization each
/// change it).
#[derive(Clone, Copy)]
pub(crate) struct Places<const N: usize> {
    symbols: [usize; N],
    buffer: Value,
    /// The buffer's object index and its locals' version when found.
    index: usize,
    version: u32,
    epoch: u64,
    /// Each variable's redirect when found, and where it was found.
    found: [(Option<VariableRedirect>, Place); N],
}
impl<const N: usize> Places<N> {
    /// Of the variables at symbol slots SYMBOLS, none found yet.
    pub(crate) fn new(symbols: [usize; N]) -> Self {
        Self { symbols, buffer: Value::UNBOUND, index: 0, version: 0, epoch: 0, found: [(None, Place::Each); N] }
    }
    /// The symbol slot of variable I.
    pub(crate) fn symbol(&self, i: usize) -> usize {
        self.symbols[i]
    }
}

impl Vm {
    /// GNU eval.c:747: search oldest-first for this exact symbol, without
    /// following aliases. A buffer's local's lets (`SPECPDL_LET_LOCAL`) are
    /// excluded, and so is a stream cell's made on another stream, whose
    /// saved value is that stream's. Saved values are already traced by
    /// `dynamic`.
    pub(super) fn default_toplevel_binding(&mut self, slot: usize) -> Option<usize> {
        // HOST(dynamic:saved): reads the bound variable, owner or flag, not the saved value
        self.mutator.dynamic.iter().position(|&(bound, _, owner, kind)| bound == slot && kind != Let::Local && self.binding_here(slot, owner))
    }

    /// GNU eval.c:766: the oldest SPECPDL_LET_LOCAL of exactly this symbol
    /// in BUFFER, by the symbol each binding recorded and its owner buffer.
    pub(super) fn local_toplevel_binding(&mut self, slot: usize, buffer: Value) -> Option<usize> {
        let symbol = Value::reference(slot + 1, 7);
        self.mutator.backtrace.bindings.iter().filter(|(_, bound)| *bound == symbol).map(|(at, _)| *at).find(|&at| {
            // HOST(dynamic:saved): reads the bound variable, owner or flag, not the saved value
            let (_, _, owner, kind) = self.mutator.dynamic[at];
            owner == buffer && kind == Let::Local
        })
    }

    // Shared with the assignment engine; this is its existing protection set.
    pub(super) fn protected_variable_slot(&self, slot: usize) -> bool {
        let base = self.indirect_variable(slot);
        // An alias inherits its base's constness (GNU copies trapped_write,
        // eval.c:720), including nil, t and keywords as bases.
        self.native_constant_slot(base)
            || (base != slot && (matches!(self.symbol_names[base].as_str(), "nil" | "t") || self.interned_keyword_slot(base)))
    }
    fn native_constant_slot(&self, slot: usize) -> bool {
        use crate::known::Known as K;
        // Read directly: called from `new_slot` during `Vm::new()` before
        // `capture_symbol_slots` populates these entries (`usize::MAX` until then).
        slot == self.known_slots[K::EnableMultibyteCharacters as usize]
            || slot == self.known_slots[K::MostPositiveFixnum as usize]
            || slot == self.known_slots[K::MostNegativeFixnum as usize]
    }
    pub(super) fn lazy_automatic_slot(&self, slot: usize) -> bool {
        use crate::known::Known as K;
        slot == self.known_slots[K::TruncateLines as usize]
            || slot == self.known_slots[K::CaseSymbolsAsWords as usize]
    }
    /// Whether SLOT is a keyword GNU makes constant: only a `:' name interned
    /// in the obarray is SYMBOL_NOWRITE (lread.c intern_sym); an uninterned
    /// `:x' is an ordinary variable.
    pub(crate) fn interned_keyword_slot(&self, slot: usize) -> bool {
        let name = &self.symbol_names[slot];
        name.starts_with(':') && self.names.get(name) == Some(&slot)
    }
    /// Follow GNU's variable-alias chain (`indirect_variable`, data.c:1291) to
    /// the variable that actually holds the value. `defvaralias` refuses
    /// cycles, so the walk ends; the bound is defence, not semantics.
    pub(super) fn indirect_variable(&self, mut slot: usize) -> usize {
        for _ in 0..self.variable_redirects.len() {
            match self.variable_redirects.get(slot) {
                Some(Some(VariableRedirect::Alias(base))) => slot = *base,
                _ => break,
            }
        }
        slot
    }
    /// GNU `Fdefvaralias` (eval.c:631-726) after its checks: both variables
    /// become special and NEW redirects to BASE. Interning BASE's or NEW's
    /// plist later must not demote the alias to a plist redirect.
    pub(super) fn make_variable_alias(&mut self, new: usize, base: usize) {
        for slot in [new, base] {
            self.slots.mark_written_since_restore(slot);
            self.declare_special_slot(slot, true);
        }
        self.variable_redirects.resize(self.variable_redirects.len().max(new.max(base) + 1), None);
        self.variable_redirects[new] = Some(VariableRedirect::Alias(base));
    }
    /// `makunbound` of SLOT, an alias: the alias undone, SLOT plain again by
    /// its name's initial redirect, and void (GNU data.c:782-786).
    fn unalias_void(&mut self, slot: usize) {
        self.variable_redirects[slot] = None;
        let name = self.symbol_names[slot].clone();
        self.initialize_variable_redirect(&name, slot);
        self.set_var(slot, Value::UNBOUND);
    }
    /// SYMBOL's alias undone (Finternal_delete_indirect_variable): plain and
    /// void.
    pub(super) fn delete_variable_alias(&mut self, slot: usize) {
        self.variable_redirects[slot] = None;
        self.set_var(slot, Value::UNBOUND);
    }
    // Redirects contain stable slot IDs, never untraced moving-heap Values.
    // Publication is set-only: GNU data.c:2385-2408 removes a local entry
    // without reverting SYMBOL_LOCALIZED. Killing a buffer must never clear
    // this redirect; nor does kill-local-variable.
    pub(super) fn initialize_variable_redirect(&mut self, name: &str, slot: usize) {
        self.variable_redirects.resize(self.variable_redirects.len().max(slot + 1), None);
        if self.variable_redirects[slot].is_none() && self.in_initial_obarray(slot)
            && let Some(fwd) = crate::forwarded::Forwarded::lookup(name) {
            self.variable_redirects[slot] = Some(VariableRedirect::Forwarded(fwd));
        }
        if self.variable_redirects[slot].is_none() {
            let redirect = if self.slots[slot].localness == Localness::Never {
                self.plain_write_redirect(slot)
            } else {
                VariableRedirect::Localized
            };
            self.variable_redirects[slot] = Some(redirect);
        }
        if self.tracking.is_some() {
            self.observe_new_variable(slot);
        }
    }
    /// The redirect for a slot value, reserving direct assignment for writes
    /// that cannot need a watcher, a constant check or first-use localization.
    pub(super) fn plain_write_redirect(&self, slot: usize) -> VariableRedirect {
        if self.native_constant_slot(slot)
            || self.lazy_automatic_slot(slot)
            || matches!(self.symbol_names[slot].as_str(), "nil" | "t")
            || self.interned_keyword_slot(slot)
            || self.variable_trapped(slot)
            || self.mutator.retrap.contains(&slot)
        {
            VariableRedirect::Plain
        } else {
            VariableRedirect::PlainWritable
        }
    }
    /// Declare SLOT's variable one with buffer-local values, LOCALNESS
    /// unless it was so declared before, retaining native forwarding: a
    /// write of the symbol's declaration, once a variable.
    pub(super) fn declare_local(&mut self, slot: usize, localness: Localness) {
        if self.slots[slot].localness == Localness::Never {
            self.slots[slot].localness = localness;
        }
        self.variable_redirects.resize(self.variable_redirects.len().max(slot + 1), None);
        if let Some(VariableRedirect::Forwarded(fwd @ (forwarded::Fwd::Bool(_) | forwarded::Fwd::Int(_) | forwarded::Fwd::Obj(_)))) = self.variable_redirects[slot] {
            if fwd == forwarded::Fwd::Int(self.forwarded.eval_limit_index as u16) {
                self.forwarded.eval_limit_symbol = slot;
                self.forwarded.eval_limit_fast = 0;
            }
            self.variable_redirects[slot] = Some(VariableRedirect::LocalizedForwarded(fwd));
        } else if !matches!(self.variable_redirects[slot], Some(VariableRedirect::Forwarded(_) | VariableRedirect::LocalizedForwarded(_) | VariableRedirect::Alias(_) | VariableRedirect::Localized)) {
            self.variable_redirects[slot] = Some(VariableRedirect::Localized);
        }
    }
    /// Whether the variable at SLOT (the end of its alias chain) may have
    /// buffer-local values: GNU's `SYMBOL_LOCALIZED`, as a tracking keeps it.
    #[inline]
    pub(super) fn localized(&mut self, slot: usize) -> bool {
        match self.variable_redirects.get(slot).copied().flatten() {
            Some(VariableRedirect::Localized | VariableRedirect::LocalizedForwarded(_)) => true,
            // Only a tracked variable's redirect is not its own: the
            // tracking keeps that.
            Some(VariableRedirect::Forwarded(forwarded::Fwd::Tracked(_))) => {
                matches!(self.kept_redirect(slot), Some(VariableRedirect::Localized | VariableRedirect::LocalizedForwarded(_)))
            }
            Some(_) => false,
            None => self.localized_first(slot),
        }
    }
    /// `localized` of a slot whose redirect is not resolved yet.
    #[cold]
    fn localized_first(&mut self, slot: usize) -> bool {
        // Code images rebuild slots without interning; uninterned slots are
        // never forwarded. Resolve the redirect once.
        if !self.in_initial_obarray(slot) {
            return self.slots[slot].localness != Localness::Never;
        }
        let name = self.symbol_names[slot].clone();
        self.initialize_variable_redirect(&name, slot);
        self.localized(slot)
    }
    /// Where the variable at SLOT has its value in the current buffer: the
    /// buffer's local, else the default. With CREATE, for a set: an
    /// automatically local variable gets the buffer's local, made with its
    /// default's value, unless a `let' of its default made in this buffer
    /// is in effect (GNU `let_shadows_buffer_binding_p`).
    pub(super) fn binding(&mut self, slot: usize, create: bool) -> Result<Binding> {
        // An alias has no binding of its own: GNU follows SYMBOL_VARALIAS in
        // every reader and writer (data.c:1629, 1719, ...).
        let slot = self.indirect_variable(slot);
        // Built-in automatic locals are declared at their first lookup, so
        // cold VM and code-image construction see none. A tracked one is
        // declared inside the tracking's access, under its own redirect,
        // which the access then reaches (`Vm::tracked`): declared here, its
        // kept redirect would stay plain and never localize.
        if self.lazy_automatic_slot(slot)
            && self.slots[slot].localness == Localness::Never
            && !matches!(self.variable_redirects.get(slot).copied().flatten(), Some(VariableRedirect::Forwarded(forwarded::Fwd::Tracked(_))))
        {
            self.declare_local(slot, Localness::Automatic);
        }
        if !self.localized(slot) { return Ok(Binding::Default); }
        let buffer = self.buffer_index()?;
        let Some(found) = self.local_at(buffer, slot) else { return Ok(Binding::Default) };
        let at = match found {
            Ok(at) => return Ok(Binding::Local(LocalEntry { buffer, at })),
            Err(at) => at,
        };
        if !create || self.slots[slot].localness == Localness::Explicit { return Ok(Binding::Default); }
        // Assignment within a default binding belongs to that binding in
        // its originating buffer, not to a newly created local entry.
        let current = self.buffer_cell();
        // HOST(dynamic:saved): reads the bound variable, owner or flag, not the saved value
        let shadowed = self.mutator.dynamic.iter().rev().any(|(bound, _, owner, kind)| {
            *kind == Let::Default && *bound == slot && (*owner == current || (*owner == Value::NIL && self.names.get("#:vm2-buffer:*scratch*").is_some_and(|i| self.var(*i) == current)))
        });
        if shadowed { return Ok(Binding::Default); }
        let value = if let Some(fwd) = self.localized_forwarded(slot) { self.forwarded_value(fwd)? } else { self.var(slot) };
        self.store_local(buffer, slot, Err(at), LocalStore::Make(value));
        Ok(Binding::Local(LocalEntry { buffer, at }))
    }
    /// The local value of the variable at SLOT in the buffer at object
    /// INDEX, if it has one there.
    #[inline]
    fn local_here(&self, index: usize, slot: usize) -> Option<Value> {
        self.per_buffer(index)?.locals().get(Value::reference(slot + 1, 7))
    }
    /// Where the variable at SLOT's local is, Ok, or would go, Err, in the
    /// store of the buffer at object INDEX; None when INDEX is no buffer.
    pub(super) fn local_at(&self, index: usize, slot: usize) -> Option<std::result::Result<usize, usize>> {
        Some(self.per_buffer(index)?.locals().find(Value::reference(slot + 1, 7)))
    }
    /// A buffer's local value, UNBOUND when void.
    #[inline]
    pub(super) fn local_value(&self, local: LocalEntry) -> Value {
        self.per_buffer(local.buffer).map_or(Value::UNBOUND, |b| b.locals().value_at(local.at))
    }
    /// The one way a buffer's Lisp locals change, but for a kill's
    /// wholesale clear (`PerBuffer::retain_locals`) and an indirect clone's
    /// copy (`Vm::clone_indirect_state`): STORE to the local of the
    /// variable at SLOT in the buffer at object INDEX, whose entry `local_at`
    /// found AT, with nothing changed in that store since. A store that would
    /// change nothing (a Make where there is a local, a Set or Kill where
    /// there is none) writes nothing.
    pub(crate) fn store_local(&mut self, index: usize, slot: usize, at: std::result::Result<usize, usize>, store: LocalStore) {
        if at.is_ok() == matches!(store, LocalStore::Make(_)) {
            return;
        }
        let Some(per_buffer) = self.per_buffer_mut(index) else { return };
        let (locals, symbol) = (per_buffer.locals_mut(), Value::reference(slot + 1, 7));
        match (store, at) {
            (LocalStore::Make(value), Err(at)) => locals.insert_at(at, symbol, value),
            (LocalStore::Set(value), Ok(at)) => locals.set_at(at, symbol, value),
            (LocalStore::Kill, Ok(at)) => locals.remove_at(at, symbol),
            _ => unreachable!("returned above"),
        }
    }
    /// SLOT's value in BUFFER, as `buffer-local-value' reads it: its
    /// buffer-local value there, else its default.  UNBOUND when void.
    pub(crate) fn value_in_buffer(&mut self, slot: usize, buffer: Value) -> Result<Value> {
        // Always local (PER_BUFFER_IDX -1): BUFFER's representation.
        if slot == self.known_captured(crate::known::Known::EnableMultibyteCharacters) {
            return Ok(if matches!(self.object(buffer)?, data::Object::ByteBuffer(_)) { Value::NIL } else { Value::TRUE });
        }
        // A tracked variable's tracking is checked here, for BUFFER: its
        // forwarding below is the one the tracking keeps, none for a tracked
        // buffer-local variable.
        if matches!(self.access_forwarding(slot), Some(forwarded::Fwd::Tracked(_))) {
            self.tracked_access(slot, crate::world::Access::Read, buffer);
        }
        if let Some(fwd) = self.forwarding(slot) {
            return match fwd {
                forwarded::Fwd::Buffer(i) => Ok(self.forwarded_buffer_value(buffer.object_index()?, i)),
                forwarded::Fwd::Tracked(_) => Ok(self.var(slot)),
                _ => self.forwarded_value(fwd),
            };
        }
        if self.localized(slot) {
            if let Some(value) = self.per_buffer(buffer.object_index()?).and_then(|b| b.locals().get(Value::reference(slot + 1, 7))) {
                return Ok(value);
            }
            if let Some(fwd) = self.localized_forwarded(slot) {
                return self.forwarded_default(fwd);
            }
        }
        Ok(self.var(slot))
    }
    /// The live cell of a plain symbol, or UNBOUND for the full variable
    /// read. The buffer representation and the two lazily localized
    /// variables still have work to do even with a plain redirect.
    #[inline]
    pub(super) fn plain_symbol_value(&self, symbol: Value) -> Value {
        if matches!(symbol, Value::NIL | Value::TRUE) {
            return symbol;
        }
        let Some(slot) = symbol.index_if(7).and_then(|i| i.checked_sub(1)) else {
            return Value::UNBOUND;
        };
        if matches!(self.variable_redirects.get(slot), Some(Some(VariableRedirect::Plain | VariableRedirect::PlainWritable)))
            && slot != self.known_captured(crate::known::Known::EnableMultibyteCharacters)
            && !self.lazy_automatic_slot(slot)
        {
            self.var(slot)
        } else {
            Value::UNBOUND
        }
    }

    fn symbol_value(&mut self, symbol: Value) -> Result<Value> {
        let value = self.plain_symbol_value(symbol);
        if value != Value::UNBOUND {
            return Ok(value);
        }
        let slot = symbol.index_if(7).and_then(|i| i.checked_sub(1)).ok_or("symbol required")?;
        let value = self.variable_value(slot)?;
        if value == Value::UNBOUND { Err("unbound variable".into()) } else { Ok(value) }
    }

    #[inline]
    pub(super) fn variable_value(&mut self, slot: usize) -> Result<Value> {
        #[cfg(test)]
        VARIABLE_READS.with(|reads| reads.set(reads.get() + 1));
        // A plain global: no alias, no buffer's local, no native storage,
        // and no tracking (whose redirect is its own), so its slot holds
        // its value, a `let''s included.
        if let Some(Some(VariableRedirect::Plain | VariableRedirect::PlainWritable)) = self.variable_redirects.get(slot)
            && slot != self.known_captured(crate::known::Known::EnableMultibyteCharacters)
            && !self.lazy_automatic_slot(slot)
        {
            return Ok(self.var(slot));
        }
        self.variable_value_placed(slot)
    }
    /// Where a resolved, untracked variable's value is follows from its
    /// redirect alone (a tracked one's redirect is not its own): what
    /// `binding' and `native_forwarding' would find, without asking each in
    /// turn. An alias, a tracked or unresolved one, and the built-ins whose
    /// value is computed or made local at their first lookup go the general
    /// way.
    #[inline(never)]
    fn variable_value_placed(&mut self, slot: usize) -> Result<Value> {
        if slot != self.known_captured(crate::known::Known::EnableMultibyteCharacters) && !self.lazy_automatic_slot(slot) {
            match self.variable_redirects.get(slot).copied().flatten() {
                Some(VariableRedirect::Forwarded(fwd)) if !matches!(fwd, forwarded::Fwd::Tracked(_)) => return self.forwarded_value(fwd),
                Some(VariableRedirect::Localized) => {
                    let buffer = self.buffer_index()?;
                    return Ok(self.local_here(buffer, slot).unwrap_or_else(|| self.var(slot)));
                }
                Some(VariableRedirect::LocalizedForwarded(fwd @ (forwarded::Fwd::Bool(_) | forwarded::Fwd::Int(_) | forwarded::Fwd::Obj(_)))) => {
                    let buffer = self.buffer_index()?;
                    return match self.local_here(buffer, slot) {
                        Some(value) => Ok(value),
                        None => self.forwarded_value(fwd),
                    };
                }
                _ => {}
            }
        }
        self.variable_value_general(slot)
    }
    fn variable_value_general(&mut self, slot: usize) -> Result<Value> {
        let base = self.indirect_variable(slot);
        if base == self.known_captured(crate::known::Known::EnableMultibyteCharacters) {
            return Ok(if self.buffer_text_p() { Value::TRUE } else { Value::NIL });
        }
        let binding = self.binding(base, false)?;
        if let Binding::Local(local) = binding {
            return Ok(self.local_value(local));
        }
        match self.native_forwarding(base) {
            Some(fwd) => self.forwarded_value(fwd),
            None => Ok(self.var(base)),
        }
    }
    /// The values of PLACES' variables in the current buffer, each as
    /// `variable_value` gives it, read where they were found: None when
    /// the places no longer hold, or one of them is found at each read,
    /// for [`Self::find_places`].
    #[inline]
    pub(crate) fn read_places<const N: usize>(&self, places: &Places<N>) -> Option<[Value; N]> {
        if places.buffer != self.buffer_cell() || places.epoch != self.forwarded.collection_epoch {
            return None;
        }
        let locals = self.per_buffer(places.index)?.locals();
        if locals.version() != places.version {
            return None;
        }
        // By index: every call of a search or a scan comes through here.
        let mut values = [Value::NIL; N];
        let mut i = 0;
        while i < N {
            let (redirect, place) = places.found[i];
            if self.variable_redirects.get(places.symbols[i]).copied().flatten() != redirect {
                return None;
            }
            values[i] = match place {
                Place::Slot(slot) => self.var(slot),
                Place::Local(symbol) => locals.get(symbol)?,
                Place::Native(fwd) => self.forwarded.stored(fwd)?,
                Place::Each => return None,
            };
            i += 1;
        }
        Some(values)
    }
    /// The values of PLACES' variables in the current buffer, each read
    /// with `variable_value`, and PLACES made theirs there.
    #[cold]
    pub(crate) fn find_places<const N: usize>(&mut self, places: &mut Places<N>) -> Result<[Value; N]> {
        let mut values = [Value::NIL; N];
        for (i, value) in values.iter_mut().enumerate() {
            let symbol = places.symbols[i];
            *value = self.variable_value(symbol)?;
            // After the read, which resolves a lazy redirect.
            places.found[i] = (self.variable_redirects.get(symbol).copied().flatten(), self.variable_place(symbol)?);
        }
        places.index = self.buffer_index()?;
        places.buffer = self.buffer_cell();
        places.version = self.per_buffer(places.index).map_or(0, |b| b.locals().version());
        places.epoch = self.forwarded.collection_epoch;
        Ok(values)
    }
    /// Where `variable_value` reads SLOT's value in the current buffer.
    fn variable_place(&mut self, slot: usize) -> Result<Place> {
        use forwarded::Fwd;
        if slot == self.known_captured(crate::known::Known::EnableMultibyteCharacters) || self.indirect_variable(slot) != slot {
            return Ok(Place::Each);
        }
        let local = matches!(self.binding(slot, false)?, Binding::Local(_)).then(|| Place::Local(Value::reference(slot + 1, 7)));
        Ok(match self.native_forwarding(slot) {
            Some(fwd @ (Fwd::Obj(_) | Fwd::Bool(_) | Fwd::Int(_))) => local.unwrap_or(Place::Native(fwd)),
            Some(Fwd::Buffer(_) | Fwd::Stream(_) | Fwd::Tracked(_)) => Place::Each,
            None => local.unwrap_or(Place::Slot(slot)),
        })
    }
    pub(super) fn set_variable_value(&mut self, slot: usize, value: Value) -> Result<()> {
        let base = self.indirect_variable(slot);
        let mut value = value;
        if self.variable_trapped(base) {
            // The value is rooted across its watchers and read back.
            let frame = self.root_frame(&[value]);
            let notified = self.notify_set(base, &frame);
            [value] = self.release_frame(frame);
            notified?;
        }
        self.assign_variable(slot, value)
    }
    /// `set_variable_value` once the watchers have been told: the store,
    /// which a tracked variable makes through the tracking.
    pub(super) fn assign_variable(&mut self, slot: usize, value: Value) -> Result<()> {
        let base = self.indirect_variable(slot);
        if let Some(fwd) = self.native_forwarding(base) {
            if value == Value::UNBOUND {
                return self.set_forwarded(base, fwd, value, forwarded::SetFlag::Set).map_err(forwarded::fault_text);
            }
            let Binding::Local(local) = self.binding(base, true)? else {
                return self.set_forwarded(base, fwd, value, forwarded::SetFlag::Set).map_err(forwarded::fault_text);
            };
            let value = Self::localized_value(fwd, value).map_err(forwarded::fault_text)?;
            self.store_local(local.buffer, base, Ok(local.at), LocalStore::Set(value));
            return Ok(());
        }
        match self.binding(base, true)? {
            Binding::Local(local) => self.store_local(local.buffer, base, Ok(local.at), LocalStore::Set(value)),
            Binding::Default => self.set_var(base, value),
        }
        Ok(())
    }
    /// GNU `default_value` (data.c:1960) of the variable at SLOT, the end of
    /// its alias chain: UNBOUND when void.
    pub(super) fn default_value(&mut self, slot: usize) -> Result<Value> {
        match self.native_forwarding(slot) {
            Some(fwd) => self.forwarded_default(fwd),
            None => Ok(self.var(slot)),
        }
    }
    /// GNU `set_default_internal` (data.c:2063) at SLOT, after its checks.
    pub(super) fn set_default_value(&mut self, slot: usize, value: Value) -> std::result::Result<(), crate::prim::Fault> {
        match self.native_forwarding(slot) {
            Some(fwd) => self.set_forwarded_default(slot, fwd, value, forwarded::SetFlag::Set),
            None => {
                self.set_var(slot, value);
                Ok(())
            }
        }
    }
    /// `set_variable_value's notifications of the value in FRAME.
    fn notify_set(&mut self, base: usize, frame: &crate::gc::RootFrame) -> Result<()> {
        if self.rooted(frame, 0) == Value::UNBOUND {
            // REENTRY(notify_watchers_at, rooted): VALUE is read from the caller's frame before each call
            return self.notify_watchers_at(base, Value::UNBOUND, "makunbound", Some(Value::NIL));
        }
        // REENTRY(notify_watchers, rooted): VALUE is read from the caller's frame before each call
        self.notify_watchers(base, self.rooted(frame, 0), "set")?;
        // set_internal's set_default_internal reports again.
        if let Some(forwarded::Fwd::Buffer(i)) = self.forwarding(base) {
            let buffer = self.buffer_index()?;
            // REENTRY(notify_watchers_at, rooted): VALUE is read from the caller's frame before each call
            if self.sets_shadowed_default(base, i, buffer) { self.notify_watchers_at(base, self.rooted(frame, 0), "set", Some(Value::NIL))?; }
        }
        Ok(())
    }
    /// Declare the forwarded global built-in at SLOT one with buffer-local
    /// values.
    /// A stream cell has no buffer-local values (`forwarded::not_buffer_local`).
    pub(super) fn promote_forwarded_local(&mut self, slot: usize, explicit: bool) -> Result<()> {
        if matches!(self.forwarding(slot), Some(forwarded::Fwd::Stream(_))) { return Err(forwarded::not_buffer_local(self, slot)); }
        if matches!(self.forwarding(slot), Some(forwarded::Fwd::Bool(_)))
            // HOST(dynamic:saved): reads saved values of a localized Boolean, which the tracking never
            // holds
            && self.mutator.dynamic.iter().any(|(bound, old, _, _)| *bound == slot && *old != Value::NIL && *old != Value::TRUE) {
            return Err(format!("VM2 localized Boolean default requires nil or t: {}", self.symbol_names[slot]));
        }
        if !self.localized(slot) {
            self.declare_local(slot, if explicit { Localness::Explicit } else { Localness::Automatic });
        }
        Ok(())
    }
    /// GNU `specbind`: record the binding, then `do_specbind` notifies the
    /// watchers and stores, so unbinding restores the value saved before
    /// any watcher ran, and a watcher's signal leaves the binding to undo.
    /// A per-buffer variable's default binding goes through
    /// set_default_internal, which reports `set'.
    pub(super) fn bind_variable(&mut self, slot: usize, value: Value) -> Result<()> {
        let base = self.indirect_variable(slot);
        // A `let' moves a tracked value aside and back unread; a watcher
        // would see it, so a build does not capture that.
        if let Some(forwarded::Fwd::Tracked(cell)) = self.native_forwarding(base) {
            self.tracked_watched(base);
            // REENTRY(bind_variable, clean): a tracked variable's binding, again through the tracking: VALUE is passed on and nothing is used after
            return self.untracked(cell as usize, |vm| vm.bind_variable(slot, value));
        }
        let mut local = self.binding(base, false)?;
        let forwarded = self.native_forwarding(base).filter(|_| local == Binding::Default);
        let binding = match (forwarded, local) {
            (Some(fwd), _) => self.forwarded_binding(base, fwd).map_err(forwarded::fault_text)?,
            (None, Binding::Local(at)) => (base, self.local_value(at), self.buffer_cell(), Let::Local),
            (None, Binding::Default) => self.default_binding(base),
        };
        if base != self.known_captured(crate::known::Known::CurrentBuffer) {
            self.mutator.backtrace.bind(self.mutator.dynamic.len(), Value::reference(base + 1, 7));
        }
        // HOST(dynamic:saved): specbind: pushes a new binding, saving the value it shadows
        self.mutator.dynamic.push(binding);
        let mut value = value;
        if self.variable_trapped(base) {
            // The value is rooted across its watchers and read back.
            let frame = self.root_frame(&[value]);
            let notified = if matches!(forwarded, Some(forwarded::Fwd::Buffer(_))) && binding.3 == Let::Default {
                // REENTRY(notify_watchers_at, rooted): VALUE is a frame, read back for the store; the old value is a binding
                self.notify_watchers_at(base, value, "set", Some(Value::NIL))
            } else {
                // REENTRY(notify_watchers, rooted): VALUE is a frame, read back for the store; the old value is a binding
                self.notify_watchers(base, value, "let")
            };
            [value] = self.release_frame(frame);
            notified?;
            // set_internal finds the binding to store into after the watchers.
            local = self.binding(base, false)?;
        }
        if let Some(fwd) = forwarded {
            return self.store_forwarded_binding(base, fwd, value, binding.3, binding.2).map_err(forwarded::fault_text);
        }
        let value = match self.localized_forwarded(base) {
            Some(fwd) => Self::localized_value(fwd, value).map_err(forwarded::fault_text)?,
            None => value,
        };
        match local {
            Binding::Local(local) => self.store_local(local.buffer, base, Ok(local.at), LocalStore::Set(value)),
            Binding::Default => self.set_var(base, value),
        }
        Ok(())
    }
    /// The binding a `let` of the default value of the variable at BASE
    /// saves.
    fn default_binding(&mut self, base: usize) -> (usize, Value, Value, Let) {
        let kind = if self.localized(base) { Let::Default } else { Let::Plain };
        let saved = self.var(base);
        (base, saved, self.buffer_cell(), kind)
    }
    pub(super) fn make_local_variable(&mut self, slot: usize) -> Result<()> {
        if self.protected_variable_slot(slot) || self.interned_keyword_slot(slot) { return Err("setting constant".into()); }
        // A tracked variable's forwarding is `Fwd::Tracked`, whose arm acts
        // through the tracking: the kept forwarding would never localize it.
        if let Some(fwd) = self.access_forwarding(slot) { return self.make_forwarded_local(slot, fwd); }
        let value = self.variable_value(slot)?;
        if !self.localized(slot) {
            self.declare_local(slot, Localness::Explicit);
        }
        let index = self.buffer_index()?;
        if let Some(at) = self.local_at(index, slot) {
            self.store_local(index, slot, at, LocalStore::Make(value));
        }
        Ok(())
    }
    /// `special-variable-p' of SLOT's symbol: declared special now.
    #[inline(always)]
    pub(crate) fn slot_is_special(&self, slot: usize) -> bool {
        self.slots[slot].declared_special
    }
    /// Declare SLOT's symbol special, or not, as the VM's own startup does.
    pub(crate) fn declare_special_slot(&mut self, slot: usize, special: bool) {
        if self.slots[slot].declared_special != special {
            self.slots.set_special(slot, special);
            self.special_changes += 1;
        }
    }
    /// Declare NAME's symbol in the initial obarray special, made or not yet
    /// (`unmade_specials`).
    pub(crate) fn declare_special_name(&mut self, name: &str) {
        match self.names.get(name) {
            Some(&slot) => self.declare_special_slot(slot, true),
            None => { self.unmade_specials.insert(name.to_owned()); }
        }
    }
    /// Whether NAME's symbol in the initial obarray is special, made or not
    /// yet: what the compiler asks of a name it binds.
    pub(crate) fn special_name(&self, name: &str) -> bool {
        match self.names.get(name) {
            Some(&slot) => self.slots[slot].declared_special,
            None => self.unmade_specials.contains(name),
        }
    }
    pub(super) fn variable_primitive(&mut self, p: Primitive, start: usize, n: usize) -> Result<Value> {
        use Primitive::*;
        if n != if matches!(p, DefvarSetDefault | Set) { 2 } else { 1 } { return Err("wrong primitive arity".into()); }
        let symbol = self.mutator.stack[start];
        if p == SymbolValue { return self.symbol_value(symbol); }
        if symbol == Value::NIL || symbol == Value::TRUE {
            return match p {
                SpecialVariableP => Ok(Value::TRUE),
                Fboundp | CustomVariableP => Ok(Value::NIL),
                _ => Err("setting constant".into())
            };
        }
        let slot = symbol.index(7).map_err(|_| "symbol required")?.checked_sub(1).ok_or("symbol required")?;
        // Every value operation acts on the variable at the end of the alias
        // chain; function-cell and declaration queries stay on SYMBOL itself.
        if p == Makunbound && matches!(self.variable_redirects.get(slot), Some(Some(VariableRedirect::Alias(_)))) {
            // GNU data.c:782-786: makunbound of an alias undoes the alias and
            // leaves the alias itself void; the base keeps its value.
            if self.protected_variable_slot(slot) { return Err("setting constant".into()); }
            self.unalias_void(slot);
            return Ok(symbol);
        }
        let original = slot;
        let slot = if matches!(p, Fboundp | SpecialVariableP | CustomVariableP) { slot } else { self.indirect_variable(slot) };
        let truth = |b| if b {Value::TRUE} else {Value::NIL};
        match p {
            Fboundp => Ok(truth(self.slots[slot].function != Value::UNBOUND && self.slots[slot].function != Value::NIL)),
            Set | Makunbound => {
                // ORIGINAL, not the resolved base: an alias of nil, t or a
                // keyword is itself constant (GNU copies trapped_write).
                if self.protected_variable_slot(original) || self.interned_keyword_slot(slot) { return Err("setting constant".into()); }
                let value = if p == Set { self.mutator.stack[start+1] } else { Value::UNBOUND };
                // A write nothing hears stores at once; a heard one waits for
                // its engine's drain (`Vm::write_from_native`).
                if self.mutator.deferred_writes.is_empty() && !self.variable_trapped(slot) {
                    self.assign_variable(slot, value)?;
                } else {
                    // REENTRY(write_from_native, held): set and makunbound: queued for the legacy call's engine, which always runs here, so the watchers run at the drain; with no engine, at once with collection held (rooted_write unset)
                    self.write_from_native(crate::watchers::NativeWrite::set(slot, value)).map_err(crate::watchers::fault_text)?;
                }
                Ok(if p == Set { value } else { symbol })
            }
            MakeLocalVariable => { self.make_local_variable(slot)?; Ok(symbol) }
            SpecialVariableP => Ok(truth(self.slot_is_special(slot))),
            CustomVariableP => {
                let property = self.intern("standard-value");
                Ok(truth(self.symbol_property(symbol, property)? != Value::NIL))
            }
            MakeVariableBufferLocal if self.access_forwarding(slot).is_some() => {
                match self.access_forwarding(slot) {
                    Some(forwarded::Fwd::Buffer(_)) => Ok(symbol),
                    Some(forwarded::Fwd::Tracked(_)) => self.tracked(slot, crate::world::Access::Write, |vm| vm.variable_primitive(p, start, n)),
                    _ => { self.promote_forwarded_local(slot, false)?; Ok(symbol) }
                }
            }
            MakeVariableBufferLocal => {
                // data.c Fmake_variable_buffer_local: a plain void variable's
                // default becomes nil; a localized one keeps it.
                if !self.localized(slot) && self.var(slot) == Value::UNBOUND { self.set_var(slot, Value::NIL); }
                if self.slots[slot].localness != Localness::Automatic { self.slots[slot].localness = Localness::Automatic; }
                self.declare_local(slot, Localness::Automatic);
                Ok(symbol)
            }
            // A built-in variable is always bound (GNU Fboundp), so `defvar'
            // never replaces its value.
            // These read or write the toplevel or saved value, never a let's.
            DefvarBoundp | DefvarSetDefault if matches!(self.native_forwarding(slot), Some(forwarded::Fwd::Tracked(_))) => {
                let access = if p == DefvarBoundp { crate::world::Access::SavedRead } else { crate::world::Access::SavedWrite };
                self.tracked(slot, access, |vm| vm.variable_primitive(p, start, n))
            }
            DefvarBoundp if self.native_forwarding(slot).is_some() => Ok(Value::TRUE),
            DefvarSetDefault if self.native_forwarding(slot).is_some() => {
                let fwd = self.native_forwarding(slot).unwrap();
                let value = self.mutator.stack[start+1];
                self.set_forwarded_default(slot, fwd, value, forwarded::SetFlag::Set).map_err(forwarded::fault_text)?;
                Ok(value)
            }
            // GNU Fdefvar (eval.c:944): nothing to set when the current
            // default is bound and no let shadows an unbound toplevel value.
            DefvarBoundp => {
                // HOST(dynamic:saved): saved-binding accessor: defvar's boundp; variable_primitive
                // checks a tracked variable first (F2)
                let shadowed_unbound = self.mutator.dynamic.iter().find(|(s,_,_,kind)| *s==slot && *kind != Let::Local).is_some_and(|(_,v,_,_)| *v == Value::UNBOUND);
                Ok(truth(self.var(slot) != Value::UNBOUND && !shadowed_unbound))
            }
            // GNU Fdefvar without a value at a loading file's own level: the
            // name is special for the rest of the file, and macroexp.el's
            // `macroexp--dynvars' records it as macroexpand--all-toplevel does.
            DefvarFileLocal => {
                let name = self.symbol_names[original].clone();
                if self.mutator.file_specials.insert(name) {
                    let dynvars = self.slot("macroexp--dynvars");
                    let declared = self.variable_value(dynvars)?;
                    let declared = self.keymap_cons(symbol, declared);
                    // REENTRY(set_variable_value, held): the file-local defvar's `macroexp--dynvars`, in place beside defvar's set-default; its engine is not suspended, so nothing collects
                    self.set_variable_value(dynvars, declared)?;
                }
                Ok(symbol)
            }
            // GNU defvar, after the value: Fset_default of a void current
            // binding (a let's too), else a let-shadowed unbound toplevel
            // binding's saved value written in place, without notification.
            // A current binding the value itself bound is set, as GNU sets it
            // where no let shadowed (DefvarBoundp decided before the value ran).
            DefvarSetDefault => {
                let value = self.mutator.stack[start+1];
                let shadow = if self.var(slot) == Value::UNBOUND { None } else {
                    // HOST(dynamic:saved): saved-binding accessor: defvar's set-default;
                    // variable_primitive checks a tracked variable first (F2)
                    self.mutator.dynamic.iter_mut().find(|(s,_,_,kind)| *s==slot && *kind != Let::Local).filter(|(_,v,_,_)| *v == Value::UNBOUND)
                };
                if let Some((_,old,_,_)) = shadow { *old = value; }
                else {
                    // REENTRY(notify_watchers_at, held): defvar's set-default, in place: a tracked variable's defvar records its saved write at the call, which a queued store would repeat as a plain write
                    self.notify_watchers_at(slot, value, "set", Some(Value::NIL))?;
                    self.set_var(slot, value);
                }
                Ok(value)
            }
            _ => Err("invalid variable primitive".into()),
        }
    }
}

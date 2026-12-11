//! The silent exchange of a binding's saved value with its variable's
//! current one: `backtrace-eval`'s unrewind (GNU `specpdl_unrewind`), and a
//! turn's switch out and back in (GNU `rebind_for_thread_switch` and
//! `unbind_for_thread_switch`, thread.c). No variable watcher hears either.
use super::{Vm, Result, Value, Let, forwarded};

/// The variable a disabled binding binds (`Vm::disable_binding`).
pub(crate) const INERT_BINDING: &str = "#:vm2-inert-binding";

/// A turn's bindings set aside by `Vm::park_bindings`, for
/// `Vm::restore_bindings`. It holds no Value: the bindings stay in the
/// turn's mutator, its bases in `Mutator::parked_bases`.
#[must_use = "a parked turn's bindings come back only through restore_bindings"]
#[derive(Debug)]
pub(crate) struct ParkedBindings {
    from: usize,
    depth: usize,
}

impl Vm {
    /// Set aside the current mutator's bindings above `from_depth`: each, newest
    /// first, puts back the value it saved and saves the turn's own. The
    /// current buffer and match buffer then visible, the turn's outer ones,
    /// are kept in the mutator. Refused while a world is built and when the
    /// mutator is already parked.
    pub(crate) fn park_bindings(&mut self, from_depth: usize) -> Result<ParkedBindings> {
        if self.tracking.is_some() {
            return Err("a turn parked while a world is built".into());
        }
        if self.mutator.parked_bases.is_some() {
            return Err("a turn parked twice".into());
        }
        let depth = self.mutator.dynamic.len();
        if from_depth > depth {
            return Err("a turn parked above its bindings".into());
        }
        self.exchange_quietly((from_depth..depth).rev());
        let match_buffer = self.var(self.names["#:vm2-match-buffer"]);
        self.mutator.parked_bases = Some([self.buffer_cell(), match_buffer]);
        self.mutator.resolved_buffer = None;
        Ok(ParkedBindings { from: from_depth, depth })
    }
    /// Re-establish PARKED in the current mutator, its own: the current
    /// buffer and match buffer it kept come back, then each binding, oldest
    /// first, saves the value its variable has now (another turn's write
    /// included) and puts back the turn's. Refused, PARKED handed back, only
    /// when this mutator is not the one parked as PARKED says.
    pub(crate) fn restore_bindings(&mut self, parked: ParkedBindings) -> std::result::Result<(), (ParkedBindings, String)> {
        if self.mutator.dynamic.len() != parked.depth {
            return Err((parked, "a turn resumed on another binding stack".into()));
        }
        let Some([buffer, match_buffer]) = self.mutator.parked_bases.take() else {
            return Err((parked, "a turn resumed that was not parked".into()));
        };
        self.mutator.resolved_buffer = None;
        // A buffer killed meanwhile stays killed: the other turn's current one
        // stays, as an unbinding to a killed buffer leaves it (`restore_binding`).
        if buffer == Value::NIL || self.live_buffer_value(buffer) {
            self.set_buffer_cell(buffer);
        }
        self.set_var(self.names["#:vm2-match-buffer"], match_buffer);
        self.exchange_quietly(parked.from..parked.depth);
        Ok(())
    }
    /// Exchange each binding at AT in turn with no watcher trapped. A
    /// binding whose exchange errs binds nothing from then on: none is
    /// expected, since every saved value came from the cell it goes back to.
    fn exchange_quietly(&mut self, at: impl Iterator<Item = usize>) {
        let trapped = std::mem::take(&mut self.trapped);
        for at in at {
            if let Err(error) = self.exchange_binding(at) {
                debug_assert!(false, "binding {at} could not be exchanged: {error}");
                self.disable_binding(at);
            }
        }
        self.trapped = trapped;
    }
}

impl Vm {
    /// One binding: the variable takes the value the binding saved, and the
    /// binding saves the one it had. A buffer's local binding is swapped
    /// while the buffer has one, made again since or not (GNU
    /// `local-variable-p`), and a stream cell's while its stream lives; one
    /// whose storage is gone can be neither undone nor redone, so it becomes
    /// a binding of nothing (GNU `SPECPDL_NOP`). The caller hides the watchers.
    pub(super) fn exchange_binding(&mut self, at: usize) -> Result<()> {
        // HOST(dynamic:saved): a binding exchange swaps the saved value with the current one
        // (eval.c specpdl_unrewind); never while a world is built, so no tracking sees it
        let (slot, saved, owner, kind) = self.mutator.dynamic[at];
        // An edit hold keeps its payload in the mutator that will release it.
        if slot == self.known_captured(crate::known::Known::ChangeHold) { return Ok(()); }
        // A plain special's value is its cell, whatever buffer is current
        // (its unbinding's `set_var`), and no watcher hears an exchange.
        if kind == Let::Plain && slot != self.known_captured(crate::known::Known::CurrentBuffer) && self.forwarding_ref(slot).is_none() {
            let current = self.replace_var(slot, saved);
            // HOST(dynamic:saved): a binding exchange swaps the saved value with the current one
            // (eval.c specpdl_unrewind); never while a world is built, so no tracking sees it
            self.mutator.dynamic[at].1 = current;
            return Ok(());
        }
        let default = kind == Let::Default;
        let symbol = self.mutator.backtrace.binding_symbol(at);
        let base = symbol.and_then(|symbol| symbol.index_if(7)).map(|index| index - 1);
        let lisp_local = self.backtrace_lisp_local(at);
        let present = if lisp_local { self.owner_local(slot, owner).is_some() } else {
            match self.forwarding_ref(slot) {
                Some(forwarded::Fwd::Buffer(i)) if !default => self.live_buffer_value(owner)
                    && owner.index_if(0).is_some_and(|index| self.per_buffer_local_p(index - 1, i)),
                Some(forwarded::Fwd::Stream(_)) => self.binding_stream(slot, owner).is_some(),
                _ => true,
            }
        };
        if !present {
            self.disable_binding(at);
            return Ok(());
        }
        let current = match lisp_local.then(|| self.owner_local(slot, owner)).flatten() {
            Some(local) => self.local_value(local),
            None => self.backtrace_live_value(slot, owner, default)?,
        };
        let frame = self.root_frame(&[current]);
        let restored = self.restore_binding(slot, base, saved, owner, kind);
        let [current] = self.release_frame(frame);
        restored?;
        // HOST(dynamic:saved): a binding exchange swaps the saved value with the current one
        // (eval.c specpdl_unrewind); never while a world is built, so no tracking sees it
        self.mutator.dynamic[at].1 = current;
        Ok(())
    }
    /// The binding at AT binds nothing from now on: unbinding it, or
    /// exchanging it again, changes no variable and tells no watcher. Its
    /// named-binding record stays in place, naming the inert variable,
    /// which no locals list shows.
    fn disable_binding(&mut self, at: usize) {
        let nothing = self.intern(INERT_BINDING);
        let slot = nothing.index_if(7).expect("inert binding symbol") - 1;
        // HOST(dynamic:saved): a binding exchange makes a binding whose storage is gone inert
        // (eval.c SPECPDL_NOP); never while a world is built, so no tracking sees it
        self.mutator.dynamic[at] = (slot, Value::NIL, Value::NIL, Let::Plain);
        if let Ok(i) = self.mutator.backtrace.bindings.binary_search_by_key(&at, |(depth, _)| *depth) {
            self.mutator.backtrace.bindings[i].1 = nothing;
        }
    }
}

#[cfg(test)]
#[path = "binding_exchange_tests.rs"]
mod binding_exchange_tests;

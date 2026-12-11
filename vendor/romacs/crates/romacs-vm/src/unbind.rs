//! Dynamic binding unwinding, watcher notification, and variable restoration.
use crate::{Let, Result, Value, Vm, forwarded, known};

impl Vm {
    /// Unwinding pops every binding; one whose restore signals keeps its
    /// value, as GNU's popped entry does. That signal is dropped and the
    /// escape already in flight kept (see `unbind_one`), rooted across the
    /// watchers, which may collect.
    pub(crate) fn unwind(&mut self, n: usize) {
        self.unwind_with(n, false);
    }

    /// `unwind`, except that with REPLACE an escape a restore makes (an
    /// unlet watcher's signal or throw) replaces the one in flight, as the
    /// engine's own unwinding routes it (`threaded::unbind_from`).
    pub(crate) fn unwind_with(&mut self, n: usize, replace: bool) {
        for _ in 0..n {
            let mut escape = self.mutator.propagated_escape.take();
            let pending = (std::mem::take(&mut self.mutator.propagated_escape_hooked), self.mutator.propagated_eval_depth.take());
            let mut values = vec![];
            if let Some(escape) = &mut escape { escape.visit_values(&mut |value| values.push(*value)); }
            let frame = self.root_frame(&values);
            // REENTRY(unbind_one, rooted): with REPLACE, an escape the restore makes replaces the pending one instead; the escape in flight is a frame across the restore; `rooted_write` says whether the watchers may collect, as the caller's Values allow
            let replaced = self.unbind_one().is_err() && replace && self.mutator.propagated_escape.is_some();
            if replaced {
                self.drop_frame(frame);
                continue;
            }
            let mut rooted = self.rooted_values(&frame).iter();
            if let Some(escape) = &mut escape { escape.visit_values(&mut |value| *value = *rooted.next().expect("each value was rooted")); }
            self.drop_frame(frame);
            self.mutator.propagated_escape = escape;
            (self.mutator.propagated_escape_hooked, self.mutator.propagated_eval_depth) = pending;
        }
    }

    /// GNU `unbind_to` on normal completion: a restore that signals
    /// propagates, and the bindings under it unwind with that escape.
    pub(crate) fn unbind(&mut self, n: usize) -> Result<()> {
        for left in (0..n).rev() {
            // REENTRY(unbind_one, clean): no Value in this frame, and the binding stack is traced; `rooted_write` says whether the watchers may collect, as the caller's Values allow
            if let Err(error) = self.unbind_one() {
                // REENTRY(unwind, clean): no Value in this frame; `unwind` roots the signal it carries
                self.unwind(left);
                return Err(error);
            }
        }
        Ok(())
    }

    /// GNU `unbind_to` for the innermost binding: pop it, then notify its
    /// watchers and restore (`do_one_unbind`). A watcher's signal, left in
    /// propagated_escape, aborts the restore. A plain variable reports
    /// `unlet'; a localized default (SPECPDL_LET_DEFAULT, or a SPECPDL_LET
    /// whose variable became local) restores through set_default_internal,
    /// which reports `set'.
    pub(crate) fn unbind_one(&mut self) -> Result<()> {
        // HOST(dynamic:saved): unbind: restores the saved value as the binding ends
        let (slot, value, owner, kind) = self.mutator.dynamic.pop().expect("compiler balances bindings");
        if slot == self.known_captured(known::Known::ChangeHold) { return self.release_hold(value, owner); }
        let symbol = self.mutator.backtrace.bindings.last().filter(|(at, _)| *at == self.mutator.dynamic.len()).map(|(_, symbol)| *symbol);
        // REENTRY(unbind, clean): backtrace bookkeeping, runs no Lisp
        self.mutator.backtrace.unbind(self.mutator.dynamic.len());
        let base = symbol.and_then(|symbol| symbol.index_if(7)).map(|index| index - 1);
        // A `let' moves a tracked value back unread; a watcher would see it.
        if let Some(forwarded::Fwd::Tracked(cell)) = self.native_forwarding(slot) {
            self.tracked_unbound(cell as usize);
            self.tracked_watched(cell as usize);
            return self.untracked(cell as usize, |vm| vm.restore_binding(slot, base, value, owner, kind));
        }
        self.restore_binding(slot, base, value, owner, kind)
    }

    /// `unbind_one`'s restore of the popped binding of SLOT (BASE its
    /// variable, when the backtrace names one) to VALUE.
    pub(crate) fn restore_binding(&mut self, slot: usize, base: Option<usize>, value: Value, owner: Value, kind: Let) -> Result<()> {
        // A local let restores the owner's current local binding, if it
        // still has one (GNU do_one_unbind, SPECPDL_LET_LOCAL): the local
        // may have been killed and made again inside the let.
        // The popped value and owner are no longer traced as a binding: a
        // watcher sees them from a root frame, and the restore reads them back.
        // GNU do_one_unbind (SPECPDL_LET_LOCAL, eval.c:3871-3882) restores
        // only if OWNER still has its local binding.
        if let Some(base) = base && kind == Let::Local && !matches!(self.forwarding(slot), Some(forwarded::Fwd::Buffer(_))) {
            if self.owner_local(base, owner).is_none() {
                return Ok(());
            }
            let (mut value, mut owner) = (value, owner);
            if self.variable_trapped(base) {
                let frame = self.root_frame(&[value, owner]);
                // REENTRY(notify_watchers_at, rooted): the popped VALUE and OWNER are a frame, read back for the restore
                let notified = self.notify_watchers_at(base, value, "unlet", Some(owner));
                [value, owner] = self.release_frame(frame);
                notified?;
            }
            // set_internal finds OWNER's binding after the watchers (data.c:
            // 1730-1760): one may have killed it or made another. With none
            // left the default takes it.
            let target = self.owner_local(base, owner);
            // set-buffer-local-toplevel-value may have saved any object; an
            // integer binding refuses a non-integer and keeps its value.
            let value = match self.localized_forwarded(base) {
                Some(forwarded::Fwd::Int(_)) if value.integer_value().is_none() => {
                    let (predicate, condition) = (self.intern("integerp"), self.intern("wrong-type-argument"));
                    let data = self.list_value(&[predicate, value]);
                    self.mutator.propagated_escape = Some(crate::threaded::Escape::Signal(condition, data));
                    return Err(forwarded::fault_text(crate::prim::Fault::Wrong("integerp", value)));
                }
                Some(forwarded::Fwd::Bool(_)) => if value == Value::NIL { Value::NIL } else { Value::TRUE },
                _ => value,
            };
            match target {
                Some(local) => self.store_local(local.buffer, base, Ok(local.at), crate::variable_runtime::LocalStore::Set(value)),
                None => self.set_var(base, value),
            }
            return Ok(());
        }
        if let Some(fwd) = self.native_forwarding(slot) {
            // REENTRY(unbind_forwarded, rooted): it roots OLD and OWNER itself
            return self.unbind_forwarded(slot, fwd, value, owner, kind);
        }
        let value = self.unlet_watchers(base, value)?;
        if slot != self.known_captured(known::Known::CurrentBuffer) || value == Value::NIL || self.live_buffer_value(value) {
            self.set_var(slot, value);
        }
        Ok(())
    }

    /// The watchers of the variable at BASE told of an unbinding that puts
    /// VALUE back: the value read back, unless one signalled.
    fn unlet_watchers(&mut self, base: Option<usize>, value: Value) -> Result<Value> {
        let Some(base) = base.filter(|&base| self.variable_trapped(base)) else { return Ok(value) };
        let frame = self.root_frame(&[value]);
        // REENTRY(notify_watchers_at, rooted): the popped VALUE and OWNER are a frame, read back for the restore
        let notified = if self.localized(base) { self.notify_watchers_at(base, value, "set", Some(Value::NIL)) }
            // REENTRY(notify_watchers, rooted): the popped VALUE is a frame, read back for the restore
            else { self.notify_watchers(base, value, "unlet") };
        let [value] = self.release_frame(frame);
        notified.map(|()| value)
    }

    /// OWNER's local of the variable at BASE, if OWNER is live and still has
    /// one.
    pub(crate) fn owner_local(&self, base: usize, owner: Value) -> Option<crate::variable_runtime::LocalEntry> {
        if !self.live_buffer_value(owner) {
            return None;
        }
        let buffer = owner.index_if(0)? - 1;
        Some(crate::variable_runtime::LocalEntry { buffer, at: self.local_at(buffer, base)?.ok()? })
    }
}

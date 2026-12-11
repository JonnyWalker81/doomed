//! GNU data.c variable watchers: the SYMBOL_TRAPPED_WRITE check and
//! notify_variable_watchers. Watchers run before the write they observe.
//! A native leaf subr runs in place, as GNU calls a subr directly; any other
//! watcher is funcalled, from whatever write point reached it.
//!
//! A native call keeps Values in Rust locals, so it cannot run Lisp that may
//! collect. Its writes of a trapped variable wait in `deferred_writes`, the
//! store with its notifications, until the engine that called it has published
//! the call's outcome (`threaded::drained`). So those watchers run after the
//! rest of the call, before the next instruction, and may collect and throw.
use crate::*;
use crate::gc::RootFrame;
use crate::prim::Fault;

/// What a native write does: the watchers are told, then its store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum WriteKind {
    /// GNU `Fset` of VALUE.
    Set,
    /// GNU `set_internal` of VALUE with `SET_INTERNAL_BIND`: `let` reported.
    Bound,
    /// GNU `Fset_default` of VALUE.
    SetDefault,
    /// `defvaralias`: the variable becomes an alias of the symbol VALUE.
    Alias,
    /// A kept local: `makunbound` reported with VALUE, and no store.
    Report,
    /// `makunbound` reported with nil, then the current buffer's binding goes.
    ClearLocal,
    /// A permanent hook's filter: `makunbound` reported with VALUE, then stored.
    StoreLocal,
    /// `defalias-fset-function` (data.c:993), the variable being the function's
    /// symbol: VALUE is (HOOK DEFINITION . DOCSTRING). The hook stores the
    /// definition, then a non-nil docstring is put (data.c:1021).
    Defalias,
}
const WRITE_KINDS: [WriteKind; 8] = [WriteKind::Set, WriteKind::Bound, WriteKind::SetDefault, WriteKind::Alias,
    WriteKind::Report, WriteKind::ClearLocal, WriteKind::StoreLocal, WriteKind::Defalias];
/// A write of the variable at SLOT that its watchers hear.
#[derive(Clone, Copy, romacs_snapshot::Snapshot)]
pub(crate) struct NativeWrite {
    pub(crate) kind: WriteKind,
    pub(crate) slot: usize,
    pub(crate) value: Value,
}
impl NativeWrite {
    pub(crate) fn set(slot: usize, value: Value) -> Self {
        Self { kind: WriteKind::Set, slot, value }
    }
}

/// A legacy primitive's text for FAULT, from a write it made or queued: the
/// writes it makes fail only with text.
pub(crate) fn fault_text(fault: Fault) -> String {
    match fault {
        Fault::Error(text) => text,
        _ => "a native write failed".into(),
    }
}

impl Vm {
    /// WRITE from native code: at once when nothing can hear it or no engine
    /// will complete this call; else queued, as is whatever follows a queued
    /// write, so the writes keep their order. A native body that queues calls
    /// no Lisp in place afterwards: a nested engine's first native return
    /// would drain this queue inside that call.
    pub(crate) fn write_from_native(&mut self, write: NativeWrite) -> std::result::Result<(), Fault> {
        let heard = write.kind == WriteKind::Defalias || self.variable_trapped(self.indirect_variable(write.slot));
        if !self.mutator.deferred_writes.is_empty() || (heard && self.mutator.running_engines > self.mutator_rest.suspended.len()) {
            let buffer = self.buffer_cell();
            self.mutator.deferred_writes.push((write, buffer));
            return Ok(());
        }
        if !heard && write.kind == WriteKind::Set {
            return self.assign_variable(write.slot, write.value).map_err(Fault::Error);
        }
        // REENTRY(perform_write, held): at once: nothing hears it, or no engine will complete it and its watchers hold collection (rooted_write unset)
        self.perform_write(write)
    }
    /// The queue, for a drain whose watchers may collect: a frame holding each
    /// write's symbol, value, buffer and kind, and how many writes.
    pub(crate) fn take_deferred(&mut self) -> Option<(RootFrame, usize)> {
        if self.mutator.deferred_writes.is_empty() { return None; }
        let writes = std::mem::take(&mut self.mutator.deferred_writes);
        let values: Vec<Value> = writes.iter().flat_map(|(write, buffer)| {
            let kind = WRITE_KINDS.iter().position(|&kind| kind == write.kind).expect("every kind is listed");
            [Value::reference(write.slot + 1, 7), write.value, *buffer, Value::integer(i64::try_from(kind).expect("a small index")).expect("a small index")]
        }).collect();
        Some((self.root_frame(&values), writes.len()))
    }
    /// Write number I of a frame `take_deferred` made, in the buffer it was
    /// made in: the buffer current now is current again after, or a watcher's
    /// own `set-buffer` stands when that was the same one. If a watcher has
    /// killed that buffer the write runs in the current one, as GNU's C goes on
    /// with `current_buffer`, but what it meant for a binding of the killed
    /// buffer has nothing left to do.
    pub(crate) fn perform_deferred(&mut self, frame: &RootFrame, i: usize) -> std::result::Result<(), Fault> {
        // A queued `set`'s own store fault keeps GNU's condition, as the legacy
        // call's text did (`forwarded_condition`); the value is the queue's, rooted.
        match self.perform_queued(frame, i) {
            Err(Fault::Error(error)) if self.mutator.propagated_escape.is_none() && self.queued_kind(frame, i) == WriteKind::Set => {
                let value = self.rooted(frame, 4 * i + 1);
                Err(self.forwarded_condition(&error, value).map_or_else(|| Fault::Error(error), |(condition, data)| Fault::Signal(condition, data)))
            }
            outcome => outcome,
        }
    }
    fn queued_kind(&self, frame: &RootFrame, i: usize) -> WriteKind {
        let index = self.rooted(frame, 4 * i + 3).integer_value().and_then(|index| usize::try_from(index).ok()).expect("a kind's index");
        WRITE_KINDS[index]
    }
    fn perform_queued(&mut self, frame: &RootFrame, i: usize) -> std::result::Result<(), Fault> {
        let slot = usize::try_from(self.rooted(frame, 4 * i).payload()).expect("a symbol's slot") - 1;
        let kind = self.queued_kind(frame, i);
        let write = NativeWrite { kind, slot, value: self.rooted(frame, 4 * i + 1) };
        let buffer = self.rooted(frame, 4 * i + 2);
        if !self.live_buffer_value(buffer) {
            let kind = if matches!(kind, WriteKind::ClearLocal | WriteKind::StoreLocal) { WriteKind::Report } else { kind };
            // REENTRY(perform_write, rooted): the write is in the queue's frame, the buffer current before it in its own, read back
            return self.perform_write(NativeWrite { kind, ..write });
        }
        let current = self.buffer_cell();
        if buffer == current {
            // REENTRY(perform_write, rooted): the write is in the queue's frame, the buffer current before it in its own, read back
            return self.perform_write(write);
        }
        let saved = self.root_frame(&[current]);
        self.set_buffer_cell(buffer);
        // REENTRY(perform_write, rooted): the write is in the queue's frame, the buffer current before it in its own, read back
        let outcome = self.perform_write(write);
        let [current] = self.release_frame(saved);
        if self.live_buffer_value(current) { self.set_buffer_cell(current); }
        outcome
    }
    /// Tell the watchers, then store. A watcher's escape waits in
    /// `propagated_escape` behind `Fault::Error`; a store's fault is itself.
    fn perform_write(&mut self, write: NativeWrite) -> std::result::Result<(), Fault> {
        let NativeWrite { kind, slot, value } = write;
        if kind == WriteKind::Set {
            // REENTRY(set_variable_value, clean): a tail call, which roots VALUE itself
            return self.set_variable_value(slot, value).map_err(Fault::Error);
        }
        // The value and the buffer are rooted across the watchers, read back.
        let frame = self.root_frame(&[value, self.buffer_cell()]);
        // REENTRY(perform_rooted, rooted): VALUE and the buffer are in FRAME, read back
        let outcome = self.perform_rooted(kind, slot, &frame);
        self.drop_frame(frame);
        outcome
    }
    /// A watched `set-default` of SLOT to the value in FRAME: its first
    /// `set`, then GNU `set_default_internal`'s store (data.c:2085), whose
    /// `set_internal` reports a second `set` for a global built-in, not for a
    /// per-buffer one nor a KBOARD or Lisp stream cell (its class, pinned
    /// GNU).
    fn set_default_reported(&mut self, slot: usize, frame: &RootFrame) -> std::result::Result<(), Fault> {
        // REENTRY(notify_watchers_at, rooted): VALUE is in FRAME, read back
        self.notify_watchers_at(slot, self.rooted(frame, 0), "set", Some(Value::NIL)).map_err(Fault::Error)?;
        let Some(fwd) = self.native_forwarding(slot) else {
            self.set_var(slot, self.rooted(frame, 0));
            return Ok(());
        };
        let again = self.forwarding(slot).is_some_and(|fwd| match fwd {
            crate::forwarded::Fwd::Buffer(_) | crate::forwarded::Fwd::Tracked(_) => false,
            crate::forwarded::Fwd::Stream(i) => crate::forwarded::stream_class(i) == crate::forwarded::StreamClass::Global,
            _ => true,
        });
        if again {
            // REENTRY(notify_watchers_at, rooted): VALUE is in FRAME, read back
            self.notify_watchers_at(slot, self.rooted(frame, 0), "set", Some(Value::NIL)).map_err(Fault::Error)?;
        }
        self.set_forwarded_default(slot, fwd, self.rooted(frame, 0), crate::forwarded::SetFlag::Set)
    }
    fn perform_rooted(&mut self, kind: WriteKind, slot: usize, frame: &RootFrame) -> std::result::Result<(), Fault> {
        let reported = |vm: &mut Vm, value: Value, operation: &str, place: Value| {
            // REENTRY(notify_watchers_at, rooted): VALUE and the buffer are in FRAME, read back
            vm.notify_watchers_at(slot, value, operation, Some(place)).map_err(Fault::Error)
        };
        match kind {
            WriteKind::Set => unreachable!("`perform_write' makes it"),
            WriteKind::Bound => {
                // REENTRY(notify_watchers, rooted): VALUE is in FRAME, read back
                self.notify_watchers(slot, self.rooted(frame, 0), "let").map_err(Fault::Error)?;
                self.assign_variable(slot, self.rooted(frame, 0)).map_err(Fault::Error)
            }
            WriteKind::SetDefault => self.set_default_reported(slot, frame),
            WriteKind::Alias => {
                // eval.c:713: NEW's watchers see the alias before it is made.
                reported(self, self.rooted(frame, 0), "defvaralias", Value::NIL)?;
                prim::alias_now(self, slot, self.rooted(frame, 0))
            }
            WriteKind::Report => reported(self, self.rooted(frame, 0), "makunbound", self.rooted(frame, 1)),
            WriteKind::ClearLocal => {
                reported(self, Value::NIL, "makunbound", self.rooted(frame, 1))?;
                prim::clear_local_slot(self, slot, self.rooted(frame, 1))
            }
            WriteKind::Defalias => {
                let symbol = Value::reference(slot + 1, 7);
                let (hook, rest) = self.cons_pair(self.rooted(frame, 0)).map_err(Fault::Error)?;
                let (definition, _) = self.cons_pair(rest).map_err(Fault::Error)?;
                // REENTRY(call_lisp_at_write, rooted): the hook, definition and docstring are FRAME's list, read back after the hook
                self.call_lisp_at_write(hook, &[symbol, definition]).map_err(Fault::Error)?;
                // Read back: the hook may have collected.
                let property = self.intern("function-documentation");
                let (_, rest) = self.cons_pair(self.rooted(frame, 0)).map_err(Fault::Error)?;
                let (_, documentation) = self.cons_pair(rest).map_err(Fault::Error)?;
                if documentation == Value::NIL { return Ok(()); }
                self.put_symbol_property(symbol, property, documentation).map(|_| ()).map_err(Fault::Error)
            }
            WriteKind::StoreLocal => {
                reported(self, self.rooted(frame, 0), "makunbound", self.rooted(frame, 1))?;
                self.assign_variable(slot, self.rooted(frame, 0)).map_err(Fault::Error)
            }
        }
    }
    pub(crate) fn variable_trapped(&self, base: usize) -> bool {
        !self.trapped.is_empty() && self.trapped.contains(&base)
    }
    pub(crate) fn set_variable_trapped(&mut self, base: usize, trapped: bool) {
        if trapped { self.trapped.insert(base); } else { self.trapped.remove(&base); }
        self.refresh_plain_write_redirect(base);
    }
    /// Call each watcher of SLOT's base variable with (SYMBOL NEWVAL
    /// OPERATION WHERE), WHERE being the buffer of a buffer-local binding.
    /// PLACE overrides WHERE (set-default and makunbound report nil,
    /// kill-local-variable the current buffer).
    pub(crate) fn notify_watchers(&mut self, slot: usize, newval: Value, operation: &str) -> Result<()> {
        // REENTRY(notify_watchers_at, clean): a tail call
        self.notify_watchers_at(slot, newval, operation, None)
    }
    pub(crate) fn notify_watchers_at(&mut self, slot: usize, newval: Value, operation: &str, place: Option<Value>) -> Result<()> {
        let base = self.indirect_variable(slot);
        if !self.trapped.contains(&base) { return Ok(()); }
        let symbol = Value::reference(base + 1, 7);
        let property = self.intern("watchers");
        let tail = self.symbol_property(symbol, property)?;
        let place = match place {
            Some(place) => place,
            None if self.local_if_set(base)? => {
                self.buffer_index()?;
                self.buffer_cell()
            }
            None => Value::NIL,
        };
        let newval = if newval == Value::UNBOUND { Value::NIL } else { newval };
        let operation = self.intern(operation);
        // A watcher may collect only for a writer that rooted its own frame
        // (an engine write, `threaded::watched_write'); any other native
        // writer may keep Values in locals, so it holds collection.
        // GNU untraps the variable while its watchers run (no recursion),
        // and traps it again as they end; a panic out of them, by whatever
        // catches it (`Vm::catching`).
        self.trapped.remove(&base);
        self.mutator.retrap.push(base);
        let held = usize::from(!self.mutator.rooted_write);
        self.mutator.gc_holds += held;
        // The list, the value and the place are rooted and read back after
        // each watcher. The live list's next link is read after each call:
        // a watcher removed by an earlier one is not called.
        let frame = self.root_frame(&[tail, newval, place]);
        let mut result = Ok(());
        while let Ok((watcher, _)) = self.cons_pair(self.rooted(&frame, 0)) {
            let args = [symbol, self.rooted(&frame, 1), operation, self.rooted(&frame, 2)];
            result = if prim::native_watcher(self, watcher).is_some() {
                prim::call_native_watcher(self, watcher, &args)
            } else {
                // REENTRY(call_lisp_at_write, rooted): the list, value and place are a frame, read back after each watcher
                self.call_lisp_at_write(watcher, &args)
            };
            if result.is_err() { break; }
            let rest = self.cons_pair(self.rooted(&frame, 0)).map_or(Value::NIL, |(_, rest)| rest);
            self.set_rooted(&frame, 0, rest);
        }
        self.drop_frame(frame);
        self.mutator.gc_holds -= held;
        let owed = self.mutator.retrap.pop();
        debug_assert_eq!(owed, Some(base), "the re-trap owed by this call");
        self.trapped.insert(base);
        result
    }
    /// Flocal_variable_if_set_p for the current buffer: a local binding, an
    /// automatically buffer-local variable, or a per-buffer C variable.
    fn local_if_set(&mut self, base: usize) -> Result<bool> {
        if matches!(self.forwarding(base), Some(crate::forwarded::Fwd::Buffer(_))) { return Ok(true); }
        if matches!(self.binding(base, false)?, crate::variable_runtime::Binding::Local(_)) { return Ok(true); }
        Ok(self.localized(base) && self.slots[base].localness == crate::Localness::Automatic)
    }
    /// calln (FUNCTION, ARGS...) at a write point (a variable watcher, a
    /// `defalias-fset-function'); the engine grows its code cache for
    /// functions FUNCTION compiled (`lower_function'). A non-local exit is
    /// left in `propagated_escape' for the writer; an escape already pending
    /// there survives a FUNCTION that returns, rooted across it.
    pub(crate) fn call_lisp_at_write(&mut self, watcher: Value, args: &[Value]) -> Result<()> {
        let mut pending = self.mutator.propagated_escape.take();
        let hooked = std::mem::take(&mut self.mutator.propagated_escape_hooked);
        let depth = self.mutator.propagated_eval_depth.take();
        let mut held = vec![];
        if let Some(escape) = &mut pending { escape.visit_values(&mut |v| held.push(*v)); }
        let frame = self.root_frame(&held);
        // REENTRY(reader_call, rooted): a pending escape is a frame, read back
        let result = self.reader_call(watcher, args);
        let mut i = 0;
        if let Some(escape) = &mut pending { escape.visit_values(&mut |v| { *v = self.rooted(&frame, i); i += 1; }); }
        self.drop_frame(frame);
        if result.is_ok() {
            self.mutator.propagated_escape = pending;
            self.mutator.propagated_escape_hooked = hooked;
            self.mutator.propagated_eval_depth = depth;
        }
        result.map(|_| ())
    }
    /// xdisp.c safe_calln: FUNCTION's value, or nil when it exits
    /// non-locally (the exit is dropped; an escape already pending
    /// survives). Called where `call_lisp_at_write' may be; its callers are
    /// leaves, whose unsuspended engine holds collection.
    pub(crate) fn safe_call(&mut self, function: Value, args: &[Value]) -> Value {
        let pending = (self.mutator.propagated_escape.take(), std::mem::take(&mut self.mutator.propagated_escape_hooked), self.mutator.propagated_eval_depth.take());
        // REENTRY(reader_call, held): called from leaves, whose engine is not suspended
        let result = self.reader_call(function, args);
        (self.mutator.propagated_escape, self.mutator.propagated_escape_hooked, self.mutator.propagated_eval_depth) = pending;
        result.unwrap_or(Value::NIL)
    }
}

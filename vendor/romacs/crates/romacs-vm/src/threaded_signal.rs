//! Pre-unwind signal search shared by ordinary and reentrant engines.
use super::*;

#[derive(Clone, romacs_snapshot::Snapshot)]
pub(crate) enum SignalHandler {
    /// A condition case's clause: CHOICES its conditions, DEBUG whether it
    /// lists `debug` too (a native guard's, which builds no list).
    Condition { choices: Value, debug: bool },
    Catch(Value),
    Bind { conditions: Value, function: Value, group: usize },
    Mask(usize),
    /// A compile-time macro expansion (`Vm::expanding_alone'): every signal
    /// it raises stops here and no catch beneath it is live, so no handler
    /// around the compilation sees an escape GNU would raise at the form's
    /// reach, inside the form's own handlers.
    Boundary,
    /// A job's claim (`romacs--isolate-claim'), above its handler's entry:
    /// signal search passes it by, and the job runs while it stands
    /// (`Vm::isolate_claim').
    Job(u64),
}

impl SignalHandler {
    pub(crate) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        match self {
            Self::Condition { choices: value, .. } | Self::Catch(value) => visit(value),
            Self::Bind { conditions, function, .. } => { visit(conditions); visit(function); }
            Self::Mask(_) | Self::Boundary | Self::Job(_) => {}
        }
    }
}

pub(crate) fn member(vm: &Vm, wanted: Value, mut values: Value) -> bool {
    let mut walk = crate::annotations::TailWalk::new(values);
    while let Ok((value, tail)) = vm.cons_pair(values) {
        if value == wanted { return true; }
        values = tail;
        if walk.cycle(values) { break; }
    }
    false
}

fn matches(vm: &Vm, conditions: Value, mut choices: Value) -> bool {
    if choices.tag() != 3 { return choices == Value::TRUE || member(vm, choices, conditions); }
    let mut walk = crate::annotations::TailWalk::new(choices);
    while let Ok((choice, tail)) = vm.cons_pair(choices) {
        if choice == Value::TRUE || member(vm, choice, conditions) { return true; }
        choices = tail;
        if walk.cycle(choices) { break; }
    }
    false
}

/// Where `Vm::push_guard` put a guard's handlers: each one's index in
/// `signal_handlers`, and the catch's tag.
#[derive(Clone, Copy)]
pub(crate) struct Pushed {
    pub(crate) mark: usize,
    pub(crate) catch: Option<(usize, Value)>,
    pub(crate) condition: Option<(usize, Value)>,
    pub(crate) bind: Option<usize>,
}

impl Vm {
    /// GUARD's handlers on the signal search's stack, outermost first, as
    /// the Lisp forms push theirs: a catch, a condition case, then a
    /// `handler-bind` handler. Truncating to the mark takes them away.
    pub(crate) fn push_guard(&mut self, guard: crate::prim::Guard) -> Pushed {
        use crate::prim::Catches;
        let mark = self.mutator.signal_handlers.len();
        let catch = guard.tag.map(|tag| {
            let tag = self.known_symbol(tag);
            self.mutator.signal_handlers.push(SignalHandler::Catch(tag));
            (mark, tag)
        });
        let clause = match guard.catches {
            Catches::Nothing => None,
            Catches::Everything => Some((Value::TRUE, false)),
            Catches::Errors => Some((self.known_symbol(crate::known::Known::Error), false)),
            Catches::DebugAll => Some((Value::TRUE, true)),
            Catches::DebugQuit => Some((self.known_symbol(crate::known::Known::Quit), true)),
        };
        let condition = clause.map(|(choices, debug)| {
            let at = self.mutator.signal_handlers.len();
            self.mutator.signal_handlers.push(SignalHandler::Condition { choices, debug });
            (at, choices)
        });
        let bind = guard.bind.map(|function| {
            let at = self.mutator.signal_handlers.len();
            let function = self.known_symbol(function);
            self.mutator.signal_handlers.push(SignalHandler::Bind { conditions: Value::TRUE, function, group: at });
            at
        });
        Pushed { mark, catch, condition, bind }
    }
    /// FUNCTION on ARGS under GUARD, for orchestration, which has no engine
    /// to land in (`call_frame_guarded`): what its condition case takes is
    /// taken here, as `land` takes it, and any other escape stays pending.
    /// A tag is a native call's alone: orchestration lands no throw.
    pub(crate) fn guarded_call(&mut self, function: Value, args: &[Value], guard: crate::prim::Guard) -> Result<Guarded> {
        debug_assert!(guard.tag.is_none(), "orchestration lands no throw");
        let pushed = self.push_guard(guard);
        // REENTRY(reader_call, rooted): FUNCTION and ARGS are the caller's copy, which the call roots in its registers; what is kept across it is symbols and indices
        let result = self.reader_call(function, args);
        self.mutator.signal_handlers.truncate(pushed.mark);
        let error = match result {
            Ok(value) => return Ok(Guarded::Returned(value)),
            Err(error) => error,
        };
        let taken = match self.mutator.propagated_escape {
            Some(Escape::Error { object, target, .. }) if pushed.condition.is_some_and(|(at, _)| target == Some(at)) => {
                self.retire_thrown_no_catch(object);
                Guarded::Caught(object)
            }
            // A signal no search saw, as the call's entry raises one past
            // `max-lisp-eval-depth' (`execute_args_on').
            Some(Escape::Signal(condition, data)) => match pushed.condition {
                Some((_, choices)) if {
                    let conditions = self.signal_conditions(condition);
                    matches(self, conditions, choices)
                } => Guarded::Caught(self.alloc_cons(condition, data)),
                _ => return Err(error),
            },
            _ => return Err(error),
        };
        self.mutator.propagated_escape = None;
        self.mutator.propagated_escape_hooked = false;
        self.mutator.propagated_eval_depth = None;
        // Caught: a quit from C-g unwinding to here ends here.
        self.mutator.quit_unwinding = false;
        Ok(taken)
    }
}

/// What a guarded call came back with (`Vm::guarded_call`).
pub(crate) enum Guarded {
    Returned(Value),
    /// The `(condition . data)` its condition case caught.
    Caught(Value),
}

pub(super) fn release_control(e: &mut Engine<'_>, control: &Control) {
    let mark = match control.kind {
        ControlKind::HandlerBind { mark } => Some(mark),
        _ => control.registry,
    };
    if let Some(mark) = mark {
        debug_assert!(mark <= e.vm.mutator.signal_handlers.len());
        e.vm.mutator.signal_handlers.truncate(mark);
    }
}

/// A normalized error has already completed its non-unwinding search.  Carry
/// its selected condition target through eval/load and cleanup unchanged.
/// The pending escape (`e.escape`) is engine state, traced, while the hook,
/// the handlers and the debugger run Lisp. Whether one replaced it.
pub(super) fn prepare_signal<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, hooked: bool, failed_depth: Option<usize>) -> bool {
    // Only a signal is the hook's, and only one not yet normalized searched:
    // a throw or a region's normal end routes with no Lisp at all.
    let signal = m.leaf((), |e, ()| matches!(e.escape, Some(Escape::Signal(..))));
    if !signal {
        return false;
    }
    let mut replaced = !hooked && signal_hook(m, gc.by_ref(), failed_depth);
    let signalled = m.leaf((), |e, ()| {
        let Some(&Escape::Signal(condition, data)) = e.escape.as_ref() else { return false };
        let object = e.vm.list_value(&[condition]);
        let index = object.index(3).unwrap();
        e.vm.conses.set_cdr(index, data);
        let conditions = e.vm.signal_conditions(condition);
        e.escape = Some(Escape::Error { condition, object, conditions, target: None });
        true
    });
    if signalled {
        replaced |= search(m, gc.by_ref());
        if !replaced && m.leaf((), |e, ()| debugger_wanted(e)) && call_debugger(m, gc.by_ref(), failed_depth) {
            prepare_signal(m, gc, false, None);
            replaced = true;
        }
    }
    replaced
}

/// Whether CONDITION's handler search ends at a compile-time expansion's
/// `Boundary': GNU signals it only at the form's reach, where
/// `signal-hook-function' hears of it, so it hears nothing now. A
/// `handler-bind' that matches first may leave before the boundary, so
/// the hook hears that signal now (and again at the reach, if it does not).
pub(super) fn speculative(e: &mut Engine<'_>, condition: Value) -> bool {
    let conditions = e.vm.signal_conditions(condition);
    let mut at = e.vm.mutator.signal_handlers.len();
    while at != 0 {
        at -= 1;
        match e.vm.mutator.signal_handlers[at] {
            SignalHandler::Mask(skip) => at = skip,
            SignalHandler::Boundary => return true,
            SignalHandler::Condition { choices, .. } | SignalHandler::Bind { conditions: choices, .. }
                if matches(e.vm, conditions, choices) => return false,
            _ => {}
        }
    }
    false
}

/// GNU signal_or_quit after its handler search: whether the debugger is
/// considered for the pending error, then maybe_call_debugger's tests that
/// need no Lisp. It is considered with `debug-on-signal', when no handler
/// catches the error, or when the catching clause lists `debug' (the
/// command loop's catch-all is `(debug t)', GNU's C handler `error').
/// `romacs--call-debugger-p' (lisp/vm/prelude.el) makes the rest.
fn debugger_wanted(e: &mut Engine<'_>) -> bool {
    let Some(Escape::Error { conditions, target, .. }) = e.escape.as_ref() else { return false; };
    let (conditions, clause, debug) = match target.and_then(|at| e.vm.mutator.signal_handlers.get(at)) {
        // A compile-time expansion's escape: GNU signals it at the form's
        // reach, where the debugger is considered then.
        Some(SignalHandler::Boundary) => return false,
        Some(SignalHandler::Condition { choices, debug }) => (*conditions, *choices, *debug),
        _ => (*conditions, Value::NIL, false),
    };
    let set = |e: &mut Engine<'_>, name: &str| {
        let slot = e.vm.slot(name);
        !matches!(e.vm.variable_value(slot), Ok(Value::NIL | Value::UNBOUND) | Err(_))
    };
    let considered = clause == Value::NIL
        || debug
        || (clause.tag() == 3 && { let debug = e.vm.intern("debug"); member(e.vm, debug, clause) })
        || set(e, "debug-on-signal");
    if !considered || set(e, "inhibit-debugger") { return false; }
    let quit = e.vm.intern("quit");
    let wanted = if member(e.vm, quit, conditions) { set(e, "debug-on-quit") } else { set(e, "debug-on-error") };
    let helper = e.vm.slot(DEBUGGER_HELPER);
    wanted && !matches!(e.vm.slots[helper].function, Value::NIL | Value::UNBOUND)
}

/// The Lisp half of maybe_call_debugger's tests.
pub(super) const DEBUGGER_HELPER: &str = "romacs--call-debugger-p";

/// What a handler search finds at one handler.
enum Found {
    /// The search ends here (a boundary, or a condition case that takes it).
    Stop,
    /// A mask: resume below it.
    Skip(usize),
    /// Nothing here.
    Next,
    /// A `handler-bind' handler to call: its function and the error object
    /// rooted in the frame, and its group.
    Bind(RootFrame, usize),
}
// SAFETY: a root frame and indices.
unsafe impl Plain for Found {}
fn search<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>) -> bool {
    let mut at = m.leaf((), |e, ()| e.vm.mutator.signal_handlers.len());
    while at != 0 {
        at -= 1;
        let found = m.leaf(at, |e, at| {
            let handler = e.vm.mutator.signal_handlers[at].clone();
            let Some(Escape::Error { object, conditions, .. }) = e.escape.as_ref() else { return Found::Stop };
            let (conditions, object) = (*conditions, *object);
            match handler {
                SignalHandler::Mask(skip) => Found::Skip(skip),
                SignalHandler::Boundary => {
                    if let Some(Escape::Error { target, .. }) = e.escape.as_mut() { *target = Some(at); }
                    Found::Stop
                }
                SignalHandler::Condition { choices, .. } if matches(e.vm, conditions, choices) => {
                    if let Some(Escape::Error { target, .. }) = e.escape.as_mut() { *target = Some(at); }
                    Found::Stop
                }
                SignalHandler::Bind { conditions: choices, function, group } if matches(e.vm, conditions, choices) => {
                    Found::Bind(e.vm.root_frame(&[function, object]), group)
                }
                _ => Found::Next,
            }
        });
        match found {
            Found::Stop => break,
            Found::Skip(skip) => at = skip,
            Found::Next => {}
            Found::Bind(frame, group) => {
                if handler_callback(m, gc.by_ref(), frame, group) { return true; }
            }
        }
    }
    false
}

/// A `handler-bind' handler's call: the engine suspended (its controls and
/// inline caches forwarded in place, its instruction allocations unmoved),
/// the reader boundary forwarding its registers; the handler's function and
/// the error object rooted in FRAME.
fn handler_callback<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, frame: RootFrame, group: usize) -> bool {
    let (mask, saved_depth, token) = m.leaf(group, |e, group| {
        let mask = e.vm.mutator.signal_handlers.len();
        e.vm.mutator.signal_handlers.push(SignalHandler::Mask(group));
        let saved_depth = e.swap_eval_depth();
        (mask, saved_depth, e.vm.max_ensure_room(200))
    });
    let (escaped, hooked, depth) = lend::callback(m, gc.by_ref(), &frame, (), |e, (), result| {
        let replacement = e.vm.mutator.propagated_escape.take();
        let hooked = std::mem::take(&mut e.vm.mutator.propagated_escape_hooked);
        let depth = e.vm.mutator.propagated_eval_depth.take();
        e.fatal_image_failure |= e.vm.mutator.execution_fatal;
        e.code.resize_with(e.vm.functions.len(), Code::none);
        let escaped = match (result, replacement) {
            (_, Some(escape)) => { e.escape = Some(escape); true }
            (Err(error), None) => {
                let message = e.vm.make_lisp_string(error.into_bytes(), true);
                let data = e.vm.list_value(&[message]);
                e.escape = Some(Escape::Signal(e.vm.intern("error"), data));
                true
            }
            (Ok(_), None) => false,
        };
        (escaped, hooked, depth)
    });
    m.leaf(frame, |e, frame| e.vm.drop_frame(frame));
    if escaped { prepare_signal(m, gc, hooked, depth); }
    m.leaf((token, saved_depth, mask), |e, (token, saved_depth, mask)| {
        if let Some(old) = token { e.vm.restore_stack_limits(old); }
        e.vm.mutator.eval_depth = saved_depth;
        e.vm.mutator.signal_handlers.truncate(mask);
    });
    escaped
}

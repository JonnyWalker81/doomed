//! The turn pair (command-loop DESIGN §2.3.1): a turn brackets one run of
//! Lisp the loop dispatches (a command, the loop's prologue). `turn` opens
//! it with `(owner--turn-start KIND OBJECT)`, runs its body, and closes it on
//! every exit, normal or not: `(romacs-turn-end KIND OUTCOME)` iff the start
//! returned, then the step's typing end. On beta nothing keeps a label stack
//! (§2.7): KIND goes to the owner hooks and no further. The Lisp entry
//! `romacs--turn` lands with its first caller (L1b-0).
//!
//! A turn is a T2 chain (`prim::Step`) in its caller's continuation
//! activation, its body a call of a T2 primitive under an unwind cleanup
//! (`Protect::unwound`), so a wait in the body parks the turn (`park.rs`)
//! with nothing of it on the native stack. Its state is the activation's
//! saved registers (`T_*`).
use super::{Known, get, put_raw};
use crate::prim::{Fault, Guard, Leaf, Next, Protect, Step, Then};
use crate::quit::BusyState;
use crate::typing::StepId;
use crate::{Value, Vm};


/// A step id, or a count, as a saved register.
pub(super) fn fixnum(n: u64) -> Value {
    Value::integer(i64::try_from(n).expect("a step id or count")).expect("a step id or count is a fixnum")
}
/// A saved step id (`fixnum`).
pub(super) fn step_id(v: Value) -> StepId {
    StepId::try_from(v.integer_value().expect("a saved step id")).expect("a saved step id")
}

/// The command loop's write of NAME (`super::put`), its failure a fault.
pub(super) fn put(vm: &mut Vm, name: Known, value: Value) -> Result<(), Fault> {
    put_raw(vm, name, value).map_err(Fault::Error)
}

/// keyboard.c `safe_run_hooks` of the hook NAME through
/// `romacs--safe-run-hooks`, then THEN on SAVED; not asked for when the
/// hook's value is nil.
pub(super) fn run_hook(cx: &mut Leaf<'_>, hook: Known, then: Then, saved: &[Value]) -> Next {
    if get(cx.vm_mut(), hook) == Value::NIL { return then(cx, Value::NIL, saved); }
    let f = cx.known_symbol(Known::RomacsSafeRunHooks);
    let name = cx.known_symbol(hook);
    let args = cx.step_vec(&[name]);
    let saved = cx.step_vec(saved);
    Ok(Step::Call { f, args, then, saved })
}

/// The command that ran becomes the last one; a repeatable one unless its
/// key was a mouse event (a cons).
pub(super) fn rotate(vm: &mut Vm) -> Result<(), Fault> {
    let (this, real) = (get(vm, Known::ThisCommand), get(vm, Known::RealThisCommand));
    put(vm, Known::LastCommand, this)?;
    put(vm, Known::RealLastCommand, real)?;
    let event = get(vm, Known::LastCommandEvent);
    if vm.cons_pair(event).is_err() { put(vm, Known::LastRepeatableCommand, real)?; }
    Ok(())
}

/// What the owner hook NAME is: `None` when void (a VM with no prelude),
/// which is not called and starts nothing; `Some(false)` for the shipped
/// no-op (`ignore`, keyboard.el), which need not be called; `Some(true)` for
/// any other definition, advice included, which is called.
fn hook(vm: &mut Vm, name: Known) -> Option<bool> {
    let ignore = vm.known_symbol(Known::Ignore);
    definition(vm, name).map(|f| f != ignore)
}

/// The owner hook NAME's definition, `None` when void.
fn definition(vm: &mut Vm, name: Known) -> Option<Value> {
    let hook = vm.known_symbol(name);
    match Leaf::new(vm).symbol_function(hook) {
        Ok(Value::NIL) | Err(_) => None,
        Ok(f) => Some(f),
    }
}

/// What closes a turn opening now: `romacs-turn-end` followed through its
/// aliases as `indirect-function` does, to the function it reaches, or to
/// the last name when that is an autoload (called by name, so the
/// evaluator loads it). Nil when void or `ignore`, not called.
fn end_callable(vm: &mut Vm) -> Value {
    let ignore = vm.known_symbol(Known::Ignore);
    let mut name = vm.known_symbol(Known::RomacsTurnEnd);
    // A cycle of aliases ends at a name, whose call signals as GNU's does.
    for _ in 0..ALIAS_LIMIT {
        if name == ignore { return Value::NIL; }
        let f = match Leaf::new(vm).symbol_function(name) {
            Ok(Value::NIL) | Err(_) => return Value::NIL,
            Ok(f) => f,
        };
        if f.index_if(7).is_some() { name = f; continue; }
        return if vm.autoload_object(f) { name } else { f };
    }
    name
}

/// The aliases `end_callable` follows before calling the name it reached.
const ALIAS_LIMIT: usize = 64;

/// The KIND the owner hooks receive for a turn labelled LABEL: the
/// prologue's is `command` (ownership's agreed set, Sol R3-S-B).
fn owner_kind(vm: &mut Vm, label: Value) -> Value {
    if label == vm.known_symbol(Known::CommandPrologue) { vm.known_symbol(Known::Command) } else { label }
}

/// A turn to open: LABEL and OBJECT for the owner hooks, the command
/// step's typing STEP to end at its close, the VALUE the caller's step
/// answers after the close, and its body, BODY (a T2 primitive) on ARGS,
/// run busy as a command when BUSY.
pub(super) struct Turn<'a> {
    pub(super) label: Value,
    pub(super) object: Value,
    pub(super) step: Option<StepId>,
    pub(super) value: Value,
    pub(super) body: Value,
    pub(super) args: &'a [Value],
    pub(super) busy: bool,
}

/// The turn's saved registers: its label, typing step (nil without one), the end callable it opened with (nil for none), whether its start
/// returned, the busy state around its body (t to enter, nil to leave it,
/// a fixnum once entered), the value its caller answers, then its body and
/// the body's arguments, which the body's call takes.
const T_LABEL: usize = 0;
const T_STEP: usize = 1;
const T_END: usize = 2;
const T_STARTED: usize = 3;
const T_BUSY: usize = 4;
const T_VALUE: usize = 5;
const T_BODY: usize = 6;

/// Open TURN. Both owner hooks are read as the turn opens, and the end's
/// definition kept for its close: a definition made during the turn (a
/// reload of keyboard.el) neither ends a turn it did not start nor leaves one
/// unended. The start is called unless it is the shipped no-op (which
/// starts the turn uncalled) or void (which starts nothing).
pub(super) fn turn(cx: &mut Leaf<'_>, turn: &Turn<'_>) -> Next {
    let vm = cx.vm_mut();
    let start = hook(vm, Known::OwnerTurnStart);
    let end = end_callable(vm);
    let step = turn.step.map_or(Value::NIL, fixnum);
    let started = if start == Some(false) { Value::TRUE } else { Value::NIL };
    let busy = if turn.busy { Value::TRUE } else { Value::NIL };
    let mut saved = vec![turn.label, step, end, started, busy, turn.value, turn.body];
    saved.extend_from_slice(turn.args);
    if start != Some(true) { return open(cx, Value::NIL, &saved); }
    let f = cx.known_symbol(Known::OwnerTurnStart);
    let kind = owner_kind(cx.vm_mut(), turn.label);
    let args = cx.step_vec(&[kind, turn.object]);
    let saved = cx.step_vec(&saved);
    Ok(Step::Protected { f, args, protect: &START, saved })
}

/// The start's call: an escape from it ends the turn unstarted.
const START: Protect = Protect { guard: Guard::NONE, then: started, caught: started, thrown: started, unwound: Some(typing_unwound), free_level: false };

fn started(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    saved[T_STARTED] = Value::TRUE;
    open(cx, Value::NIL, &saved)
}

/// The turn's body, busy as a command when asked: the evaluator is busy
/// (quittable on one `C-g`) only while a command runs, not during
/// key-sequence reads or hooks between keys.
fn open(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let mut state = saved[..T_BODY].to_vec();
    if state[T_BUSY] == Value::TRUE {
        let vm = cx.vm_mut();
        let prev = vm.mutator.quit.busy_state();
        if prev != BusyState::Command { vm.enter_busy(); }
        state[T_BUSY] = fixnum(u64::from(prev.as_u8()));
    }
    let f = saved[T_BODY];
    let args = cx.step_vec(&saved[T_BODY + 1..]);
    let state = cx.step_vec(&state);
    Ok(Step::Protected { f, args, protect: &BODY, saved: state })
}

/// The body's call: its close on every exit.
const BODY: Protect = Protect { guard: Guard::NONE, then: body_returned, caught: body_returned, thrown: body_returned, unwound: Some(body_unwound), free_level: false };

/// The busy state the body entered left, back to the one around it.
fn leave_busy(vm: &mut Vm, saved: &[Value]) {
    let Some(prev) = saved[T_BUSY].integer_value() else { return };
    let prev = BusyState::from_u8(u8::try_from(prev).expect("a saved busy state"));
    if prev == BusyState::Command { return; }
    if prev == BusyState::Idle { vm.leave_busy(); } else { vm.restore_busy_state(prev); }
}

/// The body returned VALUE: the turn closes on `(normal VALUE)`.
fn body_returned(cx: &mut Leaf<'_>, value: Value, saved: &[Value]) -> Next {
    let vm = cx.vm_mut();
    leave_busy(vm, saved);
    let head = vm.known_symbol(Known::Normal);
    let outcome = vm.list_value(&[head, value]);
    close(cx, outcome, saved, &CLOSE)
}

/// An escape left the body: the turn closes on its OUTCOME, and the escape
/// goes on unless the close's own replaces it.
fn body_unwound(cx: &mut Leaf<'_>, outcome: Value, saved: &[Value]) -> Next {
    leave_busy(cx.vm_mut(), saved);
    close(cx, outcome, saved, &CLOSE_UNWOUND)
}

/// `(romacs-turn-end KIND OUTCOME)` through the end the turn opened with,
/// when its start returned; then THEN's typing end.
fn close(cx: &mut Leaf<'_>, outcome: Value, saved: &[Value], protect: &'static Protect) -> Next {
    if saved[T_STARTED] == Value::NIL || saved[T_END] == Value::NIL { return (protect.then)(cx, Value::NIL, saved); }
    let kind = owner_kind(cx.vm_mut(), saved[T_LABEL]);
    let args = cx.step_vec(&[kind, outcome]);
    let saved = cx.step_vec(saved);
    Ok(Step::Protected { f: saved[T_END], args, protect, saved })
}

/// The close after a normal end: an escape from the end hook ends the
/// typing as a failed step's.
const CLOSE: Protect = Protect { guard: Guard::NONE, then: closed, caught: closed, thrown: closed, unwound: Some(typing_unwound), free_level: false };
/// The close under an escape: the step's typing ends failed either way.
const CLOSE_UNWOUND: Protect = Protect { guard: Guard::NONE, then: typing_unwound, caught: typing_unwound, thrown: typing_unwound, unwound: Some(typing_unwound), free_level: false };

/// The turn closed: the step's typing ends, and the caller's step answers
/// its value.
fn closed(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    if let Some(id) = saved[T_STEP].integer_value() { cx.vm_mut().typing_end(step_id(Value::integer(id).expect("a step id")), true); }
    Ok(Step::Done(saved[T_VALUE]))
}

/// An escape ends the step's typing as a failed step's, and goes on.
fn typing_unwound(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    if saved[T_STEP] != Value::NIL { cx.vm_mut().typing_end(step_id(saved[T_STEP]), false); }
    Ok(Step::Done(Value::NIL))
}

/// `romacs--command-loop-prologue ENTRY`: keyboard.c `command_loop_1`'s
/// start as one turn (`command-prologue`, owner KIND `command`), run when a
/// shell enters or re-enters its loop. ENTRY `(error DATA)` reports DATA
/// (`romacs--cmd-error`), ENTRY `top-level` evaluates `top-level` under its
/// catch (`romacs--top-level-1`); then `prefix-arg`, `last-prefix-arg` and
/// `deactivate-mark` are cleared and the command keys too,
/// `post-command-hook` runs, and the last command rotates
/// (`romacs--command-loop-recover`). Value: nil.
pub(crate) fn command_loop_prologue(cx: &mut Leaf<'_>, entry: Value) -> Next {
    let label = cx.known_symbol(Known::CommandPrologue);
    let body = cx.known_symbol(Known::RomacsCommandLoopRecover);
    turn(cx, &Turn { label, object: Value::NIL, step: None, value: Value::NIL, body, args: &[entry], busy: false })
}

/// `romacs--command-loop-recover ENTRY`, the prologue's body:
/// `romacs--command-loop-resume` as it was, whole, in GNU's order
/// (keyboard.c:1323-1356), with the entry's report first.
pub(crate) fn command_loop_recover(cx: &mut Leaf<'_>, entry: Value) -> Next {
    match report(cx.vm_mut(), entry) {
        Some((f, args)) => {
            let args = cx.step_vec(&args);
            Ok(Step::Call { f, args, then: reported, saved: Vec::new() })
        }
        None => reported(cx, Value::NIL, &[]),
    }
}

fn reported(cx: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    let vm = cx.vm_mut();
    for name in [Known::PrefixArg, Known::LastPrefixArg, Known::DeactivateMark] { put(vm, name, Value::NIL)?; }
    vm.store_stream(super::Store::Keys(&[], 0));
    run_hook(cx, Known::PostCommandHook, recovered, &[])
}

fn recovered(cx: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    rotate(cx.vm_mut())?;
    Ok(Step::Done(Value::NIL))
}

/// The call a shell's ENTRY asks the prologue to run first: the report of
/// `(error DATA)` (`romacs--cmd-error` on DATA), `top-level`'s form
/// (`romacs--top-level-1`), or none.
fn report(vm: &mut Vm, entry: Value) -> Option<(Value, Vec<Value>)> {
    if entry == vm.known_symbol(Known::TopLevel) {
        return Some((vm.known_symbol(Known::RomacsTopLevel1), Vec::new()));
    }
    let error = vm.known_symbol(Known::Error);
    let (head, rest) = vm.cons_pair(entry).ok()?;
    let data = (head == error).then(|| vm.cons_pair(rest).ok()).flatten()?.0;
    Some((vm.known_symbol(Known::RomacsCmdError), vec![data]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threaded::Escape;

    #[test]
    fn owner_hooks_are_called_unless_shipped_or_void() {
        let mut vm = Vm::new();
        assert_eq!(hook(&mut vm, Known::OwnerTurnStart), None);
        vm.eval_source("(defalias 'owner--turn-start #'ignore)").unwrap();
        assert_eq!(hook(&mut vm, Known::OwnerTurnStart), Some(false));
        vm.eval_source("(defun owner--turn-start (_kind _object) nil)").unwrap();
        assert_eq!(hook(&mut vm, Known::OwnerTurnStart), Some(true));
    }

    #[test]
    fn outcomes_name_how_a_turn_ended() {
        let mut vm = Vm::new();
        let value = vm.intern("v");
        let shown = |vm: &mut Vm, v: Value| vm.display(v).unwrap();
        let (tag, quit, error) = (vm.intern("done"), vm.known_symbol(Known::Quit), vm.known_symbol(Known::Error));
        let thrown = vm.exit_outcome(&Escape::Throw(tag, value));
        assert_eq!(shown(&mut vm, thrown), "(throw done v)");
        let quitted = vm.exit_outcome(&Escape::Signal(quit, Value::NIL));
        assert_eq!(shown(&mut vm, quitted), "(quit)");
        let data = vm.list_value(&[value]);
        let failed = vm.exit_outcome(&Escape::Signal(error, data));
        assert_eq!(shown(&mut vm, failed), "(error (error v))");
    }
}

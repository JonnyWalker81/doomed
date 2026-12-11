//! One pass of keyboard.c `command_loop_1` (command-loop DESIGN §2.3) as a
//! T2 chain (`prim::Step`), so a wait in its command parks the turn
//! (`park.rs`) with nothing of the loop on the native stack: the step's
//! typing begins, the loop's top resets the running command, a key
//! sequence is read (`romacs--command-loop-read`, a reader), and its
//! command runs as a turn (`turn.rs`, `romacs--command-turn`) between
//! `pre-command-hook` and `post-command-hook`, the last command rotating
//! after it. The step's own writes tell no watcher, as GNU's C assigns
//! them. Every exit, normal or not, ends the step's typing once: in the
//! command's turn when one ran, else here (`Protect::unwound`).
use super::turn::{Turn, fixnum, put, rotate, run_hook, step_id};
use super::{Done, Known, M, Store, escape, fboundp_at, get, landed};
use crate::brand::Gc;
use crate::prim::{Fault, Guard, Leaf, Next, Protect, ReadCall, Step};
use crate::{Value, Vm};

/// `romacs--command-loop-step`: one pass of the command loop. Value: the
/// keys read, or nil at the end of an executing keyboard macro.
pub(crate) fn command_loop_step(cx: &mut Leaf<'_>) -> Next {
    let vm = cx.vm_mut();
    let id = vm.typing_begin();
    if let Err(error) = reset(vm) {
        vm.typing_end(id, false);
        return Err(Fault::Error(error));
    }
    let f = cx.known_symbol(Known::RomacsCommandLoopRead);
    let saved = cx.step_vec(&[fixnum(id)]);
    Ok(Step::Protected { f, args: Vec::new(), protect: &READ, saved })
}

/// The read, an escape from which ends the step's typing.
const READ: Protect = Protect { guard: Guard::NONE, then: read, caught: read, thrown: read, unwound: Some(read_unwound), free_level: false };

fn read_unwound(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    cx.vm_mut().typing_end(step_id(saved[0]), false);
    Ok(Step::Done(Value::NIL))
}

/// The KEYS read: at a macro's end, or for a command not run, the step is
/// over; else the command's turn, whose close ends the step's typing.
fn read(cx: &mut Leaf<'_>, keys: Value, saved: &[Value]) -> Next {
    let id = step_id(saved[0]);
    let vm = cx.vm_mut();
    let (command, buffer, tick) = match resolve(vm, keys) {
        Ok(Some(command)) => command,
        Ok(None) => {
            vm.typing_end(id, true);
            return Ok(Step::Done(keys));
        }
        Err(fault) => {
            vm.typing_end(id, false);
            return Err(fault);
        }
    };
    let label = vm.known_symbol(Known::Command);
    let body = vm.known_symbol(Known::RomacsCommandTurn);
    super::turn::turn(cx, &Turn { label, object: keys, step: Some(id), value: keys, body, args: &[command, buffer, tick], busy: true })
}

/// `romacs--command-loop-read`: the command loop's read
/// (`read_key_sequence` with CMD-LOOP and CAN-RETURN-SWITCH-FRAME),
/// `romacs--reading-command-keys` bound. Value: the keys, or nil.
pub(crate) fn command_loop_read(call: ReadCall<'_, '_, '_, '_>) -> bool {
    let ReadCall { m, mut gc, out, .. } = call;
    let outcome = super::activation_value(m, gc.by_ref(), |m, mut gc, at| {
        super::ensure_lisp_half(m, gc.by_ref(), at)?;
        reading(m, gc, |m, gc| super::keyseq::read(m, gc, at, (false, true, true), out))
    });
    m.leaf((out, outcome), |vm, (out, outcome)| {
        let keys = vm.rooted(out, 0);
        landed(vm, out, outcome.map(|()| keys))
    })
}

/// The selected window's buffer made current.
pub(super) fn window_buffer_current(vm: &mut Vm) -> crate::Result<()> {
    let window = vm.selected_window_value()?;
    let buffer = vm.window(window)?.buffer;
    Leaf::new(vm).make_current(buffer);
    Ok(())
}

/// keyboard.c `command_loop_1`'s top, which a host also runs after each
/// command (`romacs--command-loop-top`, a leaf) so idle timers and
/// redisplay see no command running: the window's buffer current, and the
/// running command's variables nil, telling no watcher.
/// `(prog1 this-command (romacs--command-loop-top))`: the command that ran,
/// read before `reset` clears it. Nothing here collects.
pub(crate) fn finish(vm: &mut Vm) -> crate::Result<Value> {
    let command = super::get(vm, Known::ThisCommand);
    reset(vm)?;
    Ok(command)
}
pub(crate) fn reset(vm: &mut Vm) -> crate::Result<()> {
    window_buffer_current(vm)?;
    // A variable already nil is left: the step's own top follows the
    // host's after each command, which reset them.
    let stream = vm.stream();
    for name in [Known::DeactivateMark, Known::ThisCommand, Known::RealThisCommand, Known::ThisOriginalCommand, Known::ThisCommandKeysShiftTranslated] {
        let slot = vm.known_slot(name);
        if !super::nil_at(vm, slot, stream) { super::write_at(vm, slot, stream, Value::NIL)?; }
    }
    Ok(())
}

/// BODY with `romacs--reading-command-keys` bound to t: in a leaf when no
/// watcher sees the variable, else as `let` binds it, by request. The
/// restore is chosen when it happens, from the binding made (`watched_since`),
/// as a watcher added during the read (by a filter, an input method, a
/// sequence-end hook) must run where it may collect, and its escape replace
/// the read's.
fn reading<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, body: impl FnOnce(&mut M<'_, 'b>, Gc<'_, 'b>) -> Done<()>) -> Done<()> {
    let mark = m.leaf((), |vm, ()| vm.mutator.dynamic.len());
    let bound = if let Some(bound) = m.leaf((), |vm, ()| bind_unwatched(vm)) {
        bound
    } else {
        let values = m.leaf((), |vm, ()| vm.root_frame(&[Value::TRUE]));
        let slot = m.leaf((), |vm, ()| vm.known_slot(Known::RomacsReadingCommandKeys));
        let bound = crate::threaded::bind_from(m, gc.by_ref(), slot, &values, 0);
        m.leaf((values, bound), |vm, (values, bound)| {
            vm.drop_frame(values);
            bound.map_err(|error| escape(vm, error))
        })
    };
    let outcome = bound.and_then(|()| body(m, gc.by_ref()));
    if m.leaf(mark, |vm, mark| watched_since(vm, mark)) { return super::restore(m, gc, mark, outcome, true); }
    let unbound = m.leaf((mark, outcome.is_ok()), |vm, (mark, normal)| {
        let n = vm.mutator.dynamic.len() - mark;
        // REENTRY(unbind, clean): unbinds that binding in a leaf only when, at the restore, no watcher sees the variable each binding made since the mark restores (its backtrace record, as unbind_one notifies it, not the reading name's alias now; `restore` by request otherwise): no Lisp; nothing heap is used after
        if normal { return vm.unbind(n).map_err(|error| escape(vm, error)); }
        // REENTRY(unwind, clean): unwinds that binding under an escape in a leaf only when, at the restore, no watcher sees the variable each binding made since the mark restores (`restore` by request otherwise, keeping or replacing the escape): no Lisp; nothing heap is used after
        vm.unwind(n);
        Ok(())
    });
    outcome.and(unbound)
}

/// Whether a watcher sees `romacs--reading-command-keys`.
fn watched(vm: &mut Vm) -> bool {
    let slot = vm.known_slot(Known::RomacsReadingCommandKeys);
    vm.variable_trapped(vm.indirect_variable(slot))
}

/// Whether a watcher sees a binding made since MARK: the variable each one
/// is restored to, as `unbind_one` notifies it, not where the reading name
/// points now (the read may have deleted the alias it was bound through).
/// A bind that failed before recording one left nothing to restore.
fn watched_since(vm: &Vm, mark: usize) -> bool {
    vm.mutator.backtrace.bindings.iter().rev().take_while(|&&(at, _)| at >= mark)
        .any(|&(_, symbol)| symbol.index_if(7).is_some_and(|index| vm.variable_trapped(index - 1)))
}

/// `romacs--reading-command-keys` bound to t in this leaf, when no watcher
/// sees it (none can run); `None` when one does.
fn bind_unwatched(vm: &mut Vm) -> Option<Done<()>> {
    if watched(vm) { return None; }
    let slot = vm.known_slot(Known::RomacsReadingCommandKeys);
    // REENTRY(bind_variable, clean): binds romacs--reading-command-keys to t, an immediate, in a leaf only when no watcher sees it: no Lisp; nothing heap is used after
    Some(vm.bind_variable(slot, Value::TRUE).map_err(|error| escape(vm, error)))
}

/// After the read of KEYS: the window's buffer current and
/// `num-input-keys` counted; at a macro's end (no keys) nothing more. Else
/// the command resolved (`this-original-command`, its remapping),
/// `last-command-event`, `deactivate-mark` reset again (filters and timers
/// ran during the read, keyboard.c:1488), and the command with the buffer
/// and its modification count as it begins.
fn resolve(vm: &mut Vm, keys: Value) -> Result<Option<(Value, Value, Value)>, Fault> {
    window_buffer_current(vm).map_err(Fault::Error)?;
    let count = get(vm, Known::NumInputKeys).integer_value().unwrap_or(0) + 1;
    put(vm, Known::NumInputKeys, Value::integer(count).map_err(Fault::Error)?)?;
    if keys == Value::NIL { return Ok(None); }
    let last = last_event(vm, keys)?;
    put(vm, Known::LastCommandEvent, last)?;
    put(vm, Known::DeactivateMark, Value::NIL)?;
    let binding = get(vm, Known::RomacsKeySequenceCommand);
    put(vm, Known::ThisOriginalCommand, binding)?;
    let remapped = get(vm, Known::RomacsKeySequenceRemapped);
    let command = if remapped == Value::NIL { binding } else { remapped };
    let buffer = Leaf::new(vm).current_buffer()?;
    if vm.route_waiting_quit(buffer, last) { return Ok(None); }
    // A waiting turn's buffer takes commands: one that writes it parks on
    // its claim (`turn_claims.rs`).
    vm.note_command_owner(buffer);
    Ok(Some((command, buffer, modified_tick(vm)?)))
}

/// The last event of the key vector KEYS, nil when empty.
fn last_event(vm: &mut Vm, keys: Value) -> Result<Value, Fault> {
    let cx = Leaf::new(vm);
    match cx.vector_len(keys)?.checked_sub(1) {
        Some(last) => cx.vector_get(keys, Value::integer(i64::try_from(last).unwrap_or(i64::MAX)).map_err(Fault::Error)?),
        None => Ok(Value::NIL),
    }
}

/// The current buffer's modification count, a fixnum.
fn modified_tick(vm: &mut Vm) -> Result<Value, Fault> {
    let modification = Leaf::new(vm).buffer_modification(Value::NIL)?;
    Value::integer(i64::try_from(modification.modiff).unwrap_or(i64::MAX)).map_err(Fault::Error)
}

/// The command turn's saved registers: the buffer current as it began, its
/// modification count then, and `command-execute`'s backtrace mark.
const BUFFER: usize = 0;
const TICK: usize = 1;
const MARK: usize = 2;

/// `romacs--command-turn COMMAND BUFFER TICK`, the command's turn's body:
/// keyboard.c `command_loop_1` from `this-command` to the macro's keys, the
/// last command rotated and the keys cleared on the way. BUFFER and TICK
/// are the buffer current as it began and its modification count. Value:
/// nil.
pub(crate) fn command_turn(cx: &mut Leaf<'_>, command: Value, buffer: Value, tick: Value) -> Next {
    let vm = cx.vm_mut();
    vm.record_recent_value(command, true);
    put(vm, Known::ThisCommand, command)?;
    put(vm, Known::RealThisCommand, command)?;
    run_hook(cx, Known::PreCommandHook, dispatch, &[buffer, tick])
}

/// After `pre-command-hook`: the command; `undefined` for none.
fn dispatch(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let vm = cx.vm_mut();
    let command = get(vm, Known::ThisCommand);
    if command == Value::NIL {
        let f = cx.known_symbol(Known::Undefined);
        return Ok(Step::Call { f, args: Vec::new(), then: commanded, saved: cx.step_vec(saved) });
    }
    // The command itself: the undo boundary first, natively while its Lisp
    // would add none (`dispatch::undo_boundary`).
    if fboundp_at(vm, Known::UndoAutoAddBoundary) && !super::dispatch::undo_boundary(vm).map_err(|()| Fault::Escape)? {
        let f = cx.known_symbol(Known::UndoAutoAddBoundary);
        return Ok(Step::Call { f, args: Vec::new(), then: bounded, saved: cx.step_vec(saved) });
    }
    bounded(cx, Value::NIL, saved)
}

/// Point noted, then `romacs--command-execute` (keyboard.el), one request
/// for the display's delete-selection policy and `command-execute`, run
/// natively while its Lisp would do no more (`dispatch::execute`): the
/// command then called through `call-interactively` as `command-execute`
/// calls it, a command with a native twin running it in place of its Lisp.
fn bounded(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let vm = cx.vm_mut();
    vm.note_command_point().map_err(Fault::Error)?;
    // REENTRY(execute, clean): dispatch::execute decides on the command's symbol and plist in a leaf, writing debug-on-next-call and the prefix variables only when no watcher sees them and both functions are Romacs's own (`ready`): no Lisp; nothing heap is used after
    if !super::dispatch::execute(vm).map_err(|()| Fault::Escape)? {
        let f = cx.known_symbol(Known::RomacsCommandExecute);
        return Ok(Step::Call { f, args: Vec::new(), then: commanded, saved: cx.step_vec(saved) });
    }
    let mark = super::dispatch::enter_command_execute(vm);
    let command = get(vm, Known::ThisCommand);
    let target = super::dispatch::native(vm, command).unwrap_or(command);
    let f = cx.known_symbol(Known::CallInteractively);
    let args = cx.step_vec(&[target]);
    let saved = cx.step_vec(&[saved[BUFFER], saved[TICK], fixnum(mark as u64)]);
    Ok(Step::Protected { f, args, protect: &EXECUTE, saved })
}

/// `call-interactively` under `command-execute`'s backtrace record, which
/// every exit leaves.
const EXECUTE: Protect = Protect { guard: Guard::NONE, then: executed, caught: executed, thrown: executed, unwound: Some(execute_unwound), free_level: false };

fn leave_execute(vm: &mut Vm, saved: &[Value]) {
    let mark = usize::try_from(saved[MARK].integer_value().expect("a saved mark")).expect("a saved mark");
    vm.mutator.backtrace.leave(mark);
}

fn execute_unwound(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    leave_execute(cx.vm_mut(), saved);
    Ok(Step::Done(Value::NIL))
}

fn executed(cx: &mut Leaf<'_>, value: Value, saved: &[Value]) -> Next {
    leave_execute(cx.vm_mut(), saved);
    commanded(cx, value, &saved[..MARK])
}

/// After the command: `last-prefix-arg`, then `post-command-hook`.
fn commanded(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let vm = cx.vm_mut();
    let arg = get(vm, Known::CurrentPrefixArg);
    put(vm, Known::LastPrefixArg, arg)?;
    run_hook(cx, Known::PostCommandHook, posted, saved)
}

/// After `post-command-hook`: the command rotated and the keys cleared,
/// then keyboard.c `command_loop_1`'s mark handling (`mark_asks`).
fn posted(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let vm = cx.vm_mut();
    rotate(vm)?;
    vm.store_stream(Store::Keys(&[], 0));
    let call = |cx: &mut Leaf<'_>, f: Known, args: &[Value]| {
        let f = cx.known_symbol(f);
        let args = cx.step_vec(args);
        Ok(Step::Call { f, args, then: marked, saved: Vec::new() })
    };
    match mark_asks(vm, saved[BUFFER], saved[TICK])? {
        None => marked(cx, Value::NIL, &[]),
        Some(true) => call(cx, Known::DeactivateMark, &[]),
        Some(false) => {
            let hook = cx.known_symbol(Known::ActivateMarkHook);
            call(cx, Known::RunHooks, &[hook])
        }
    }
}

/// The keyboard macro being defined takes the command's keys, unless a
/// prefix argument carries on to the next command.
fn marked(cx: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    let vm = cx.vm_mut();
    if get(vm, Known::DefiningKbdMacro) != Value::NIL && get(vm, Known::PrefixArg) == Value::NIL {
        let f = cx.known_symbol(Known::RomacsFinalizeKbdMacroChars);
        return Ok(Step::Call { f, args: Vec::new(), then: finished, saved: Vec::new() });
    }
    Ok(Step::Done(Value::NIL))
}

fn finished(_: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    Ok(Step::Done(Value::NIL))
}

/// What the mark asks after a command, the one-command transient mark mode
/// stepped down on the way: nothing, `deactivate-mark` (`Some(true)`), or
/// `activate-mark-hook` (`Some(false)`) after a change of BUFFER or of its
/// modification count TICK, not asked for while it is nil.
fn mark_asks(vm: &mut Vm, buffer: Value, tick: Value) -> Result<Option<bool>, Fault> {
    if get(vm, Known::MarkActive) == Value::NIL { return Ok(None); }
    let mode = get(vm, Known::TransientMarkMode);
    let (identity, only) = (vm.known_symbol(Known::Identity), vm.known_symbol(Known::Only));
    if mode == identity { put(vm, Known::TransientMarkMode, Value::NIL)?; } else if mode == only { put(vm, Known::TransientMarkMode, identity)?; }
    if get(vm, Known::DeactivateMark) != Value::NIL {
        return Ok(fboundp_at(vm, Known::DeactivateMark).then_some(true));
    }
    let changed = Leaf::new(vm).current_buffer()? != buffer || modified_tick(vm)? != tick;
    Ok((changed && get(vm, Known::ActivateMarkHook) != Value::NIL).then_some(false))
}

#[cfg(test)]
mod tests {
    use crate::Vm;

    /// A step's typing ends on every exit: a command that signals, one that
    /// throws past the step, and one that returns.
    #[test]
    fn a_step_ends_its_typing_on_every_exit() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        for (command, form) in [
            ("t-err", "(error \"in the command\")"),
            ("t-throw", "(throw 't-out 'thrown)"),
            ("t-ok", "'fine"),
        ] {
            vm.eval_source(&format!("(defun {command} () (interactive) (setq t-ran '{command}) {form})")).unwrap();
            vm.eval_source("(setq t-ran nil unread-command-events (list 'f12))").unwrap();
            vm.eval_source(&format!("(global-set-key [f12] '{command})")).unwrap();
            let outcome = vm.eval_source("(catch 't-out (condition-case nil (romacs--command-loop-step) (error 'signalled)))");
            assert!(outcome.is_ok(), "{command}: {outcome:?}");
            let ran = vm.eval_source_raw("t-ran").and_then(|v| vm.display(v)).unwrap();
            assert_eq!(ran, command, "the step ran the command");
            assert_eq!(vm.typing_steps(), 0, "{command}: the step's typing ended");
        }
    }
}

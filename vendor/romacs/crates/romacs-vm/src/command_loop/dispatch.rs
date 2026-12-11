//! The command's dispatch, run natively while its Lisp is the world's own
//! (`romacs--written-p' nil) and would do nothing beyond what is done
//! here: simple.el's undo boundary between commands, and
//! `romacs--command-execute' (keyboard.el) with `command-execute'
//! (simple.el) up to `call-interactively'. Each twin decides with nothing
//! written and declines whenever the Lisp would do anything more, which
//! then runs in its place. Lisp chooses, Rust carries out.
use super::{Done, Known, fboundp_at, get, put};
use crate::prim::{Fault, Kind, Leaf};
use crate::{Value, Vm};

/// Whether the function NAME is still its world's own: defined, and not
/// written since the world was restored (redefined or advised).
fn own(vm: &mut Vm, name: Known) -> bool {
    let slot = vm.known_slot(name);
    let cell = &vm.slots[slot];
    !cell.written_since_restore && cell.function != Value::UNBOUND && cell.function != Value::NIL
}

/// The commands with a native twin, a subr under the command's name that
/// the loop calls in place of its Lisp (prims/command_twins.rs), each
/// with the functions that Lisp calls and the twin does not (it calls the
/// rest, `message' for one, by name): the twin does what they would.
const NATIVE: &[(Known, &str, &[Known])] = &[
    (Known::OtherWindow, "other-window",
     &[Known::WindowNoOtherP, Known::NextWindow, Known::PreviousWindow, Known::WindowParameter, Known::SelectWindow]),
    (Known::KeyboardQuit, "keyboard-quit", &[]),
];

/// The native twin to call for COMMAND, a symbol: its subr while COMMAND
/// and every function its Lisp calls are the world's own, so a redefined
/// or advised one runs its Lisp; else None.
pub(crate) fn native(vm: &mut Vm, command: Value) -> Option<Value> {
    let &(name, subr, calls) = NATIVE.iter().find(|&&(name, _, _)| vm.known_symbol(name) == command)?;
    (own(vm, name) && calls.iter().all(|&call| own(vm, call))).then(|| crate::prim::subr_named(subr)).flatten()
}

/// Whether the loop's write of the variable NAME is the plain store a
/// Lisp `setq' would make: no watcher hears it, none waits before it.
fn plain(vm: &mut Vm, name: Known) -> bool {
    let slot = vm.known_slot(name);
    vm.mutator.deferred_writes.is_empty() && !vm.variable_trapped(vm.indirect_variable(slot))
}

/// Whether FUNCTIONS are all the world's own and VARIABLES all plain.
fn ready(vm: &mut Vm, functions: &[Known], variables: &[Known]) -> bool {
    functions.iter().all(|&name| own(vm, name)) && variables.iter().all(|&name| plain(vm, name))
}

/// SYMBOL's PROPERTY, as `get' reads a plist; nil past a malformed one.
fn property(cx: &Leaf<'_>, symbol: Value, property: Value) -> Result<Value, Fault> {
    let mut tail = cx.symbol_plist(symbol)?;
    for _ in 0..=cx.list_limit() {
        let Some((key, rest)) = cx.pair(tail) else { break };
        let Some((value, rest)) = cx.pair(rest) else { break };
        if key == property { return Ok(value); }
        tail = rest;
    }
    Ok(Value::NIL)
}

/// `undo-auto--add-boundary' when it would add no boundary: no buffer it
/// visits (`undo-auto--undoably-changed-buffers', and the current one
/// after a command that did not amalgamate) has an undo list whose car is
/// a change (`undo-auto--needs-boundary-p'). Then only its two writes are
/// left, made here; true when it answered.
pub(super) fn undo_boundary(vm: &mut Vm) -> Done<bool> {
    const FUNCTIONS: [Known; 5] = [Known::UndoAutoAddBoundary, Known::UndoAutoBoundaries, Known::UndoAutoEnsureBoundary,
        Known::UndoAutoNeedsBoundaryP, Known::AddToList];
    const VARIABLES: [Known; 2] = [Known::UndoAutoThisCommandAmalgamating, Known::UndoAutoUndoablyChangedBuffers];
    if !ready(vm, &FUNCTIONS, &VARIABLES) { return Ok(false); }
    let amalgamating = get(vm, Known::UndoAutoThisCommandAmalgamating);
    let changed = get(vm, Known::UndoAutoUndoablyChangedBuffers);
    let undo_list = vm.known_symbol(Known::BufferUndoList);
    let quiet = {
        let mut cx = Leaf::new(vm);
        quiet(&mut cx, changed, amalgamating == Value::NIL, undo_list)
    };
    match quiet {
        Ok(false) => Ok(false),
        Ok(true) => {
            put(vm, Known::UndoAutoThisCommandAmalgamating, Value::NIL)?;
            put(vm, Known::UndoAutoUndoablyChangedBuffers, Value::NIL)?;
            Ok(true)
        }
        Err(fault) => {
            super::signal(vm, fault);
            Err(())
        }
    }
}

/// Whether no buffer of CHANGED, nor the current one when COMMAND, needs a
/// boundary; false too for a list the Lisp alone should walk.
fn quiet(cx: &mut Leaf<'_>, changed: Value, command: bool, undo_list: Value) -> Result<bool, Fault> {
    let current = cx.current_buffer()?;
    let needs = |cx: &mut Leaf<'_>, buffer: Value| -> Result<bool, Fault> {
        if !cx.lifecycle_live_p(buffer) { return Ok(false); }
        let list = cx.buffer_local_read(undo_list, buffer)?;
        Ok(cx.pair(list).is_some_and(|(head, _)| head != Value::NIL))
    };
    let (mut tail, mut listed) = (changed, false);
    for _ in 0..=cx.list_limit() {
        let Some((buffer, rest)) = cx.pair(tail) else { break };
        listed |= buffer == current;
        if needs(cx, buffer)? { return Ok(false); }
        tail = rest;
    }
    if tail != Value::NIL { return Ok(false); }
    Ok(!(command && !listed && needs(cx, current)?))
}

/// `romacs--command-execute' and `command-execute' when they would only
/// clear `debug-on-next-call' and move the (nil) prefix argument, then call
/// `call-interactively' on `this-command': a symbol with no prefix
/// argument, no delete-selection action, not disabled, not obsolete, and
/// no keyboard macro or autoload behind it. The writes made here; true
/// when the caller is to call `call-interactively' on `this-command'.
pub(super) fn execute(vm: &mut Vm) -> Done<bool> {
    const FUNCTIONS: [Known; 2] = [Known::RomacsCommandExecute, Known::CommandExecute];
    const VARIABLES: [Known; 3] = [Known::DebugOnNextCall, Known::CurrentPrefixArg, Known::PrefixArg];
    if !ready(vm, &FUNCTIONS, &VARIABLES) || get(vm, Known::PrefixArg) != Value::NIL { return Ok(false); }
    // keyboard.el's delete-selection request answers nil, and does nothing,
    // for a command with no such action.
    let selection = fboundp_at(vm, Known::RomacsDeleteSelectionBeforeCommand);
    if selection && !own(vm, Known::RomacsDeleteSelectionBeforeCommand) { return Ok(false); }
    // Its policy acts only on a region `use-region-p' finds active, which
    // none is while `mark-active' is nil (romacs-editing.el).
    let selection = selection && !(own(vm, Known::UseRegionP) && own(vm, Known::RegionActiveP)
        && get(vm, Known::MarkActive) == Value::NIL);
    let command = get(vm, Known::ThisCommand);
    let properties = [Known::DeleteSelection, Known::Disabled, Known::ByteObsoleteInfo].map(|name| vm.known_symbol(name));
    let autoload = vm.known_symbol(Known::Autoload);
    let plain = {
        let cx = Leaf::new(vm);
        plain_command(&cx, command, properties, selection, autoload)
    };
    match plain {
        Ok(false) => Ok(false),
        Ok(true) => {
            put(vm, Known::DebugOnNextCall, Value::NIL)?;
            put(vm, Known::CurrentPrefixArg, Value::NIL)?;
            put(vm, Known::PrefixArg, Value::NIL)?;
            Ok(true)
        }
        Err(fault) => {
            super::signal(vm, fault);
            Err(())
        }
    }
}

fn plain_command(cx: &Leaf<'_>, command: Value, [selection_key, disabled, obsolete]: [Value; 3], selection: bool, autoload: Value)
    -> Result<bool, Fault> {
    if command == Value::NIL || !cx.is_symbol(command) { return Ok(false); }
    if selection && property(cx, command, selection_key)? != Value::NIL { return Ok(false); }
    if property(cx, command, disabled)? != Value::NIL || property(cx, command, obsolete)? != Value::NIL { return Ok(false); }
    // `indirect-function', then a function called as one: no autoload, and
    // no keyboard macro or other array. A void one, nil,
    // `call-interactively' refuses either way.
    let mut function = command;
    for _ in 0..=cx.list_limit() {
        if function == Value::NIL || !cx.is_symbol(function) { break; }
        function = cx.symbol_function(function)?;
    }
    if cx.pair(function).is_some_and(|(head, _)| head == autoload) { return Ok(false); }
    Ok(matches!(cx.kind(function), Kind::Subr | Kind::Closure | Kind::Cons | Kind::Symbol))
}

/// `command-execute`'s activation, called on `this-command`, as the Lisp
/// call would leave it on the backtrace while the command runs: the
/// debugger and `backtrace-frames` see it between the loop and
/// `call-interactively`. The mark to leave it at; an exit past the step
/// leaves it with the step's own.
pub(super) fn enter_command_execute(vm: &mut Vm) -> usize {
    let function = vm.known_symbol(Known::CommandExecute);
    let command = get(vm, Known::ThisCommand);
    let args = vm.mutator.backtrace.copied(&[command]);
    let dynamic = vm.mutator.dynamic.len();
    vm.mutator.backtrace.enter(function, args, dynamic)
}

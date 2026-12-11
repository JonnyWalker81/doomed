//! Native twins of commands GNU writes in Lisp: subrs under the commands'
//! names that the command loop calls in place of their Lisp while that
//! Lisp is the world's own (command_loop/dispatch.rs `native'). A twin
//! does the common case itself and hands any other to the command's own
//! Lisp (`lisp_body'), so each case does what the Lisp does.
use super::*;
use crate::known::Known;

/// COMMAND's own Lisp called on ARGS, its answer the twin's: for a case the
/// twin leaves to it. A world with no Lisp for it has only the twin, which
/// then signals as calling a void function would.
pub(super) fn lisp_body(cx: &mut Leaf<'_>, command: Known, args: Vec<Value>) -> Next {
    let symbol = cx.known_symbol(command);
    let function = cx.symbol_function(symbol)?;
    if function == Value::NIL || crate::prim::name(function).is_some() {
        return Err(Fault::Signal(cx.intern("void-function"), cx.cons(symbol, Value::NIL)));
    }
    Ok(Step::Call { f: function, args, then: answered, saved: vec![] })
}

pub(super) fn answered(_: &mut Leaf<'_>, value: Value, _: &[Value]) -> Next { Ok(Step::Done(value)) }

/// The function named NAME called on ARGS, its answer the caller's: for a
/// case a primitive's index leaves to GNU's walk.
#[expect(clippy::unnecessary_wraps, reason = "a primitive's body answers a Next")]
pub(super) fn handed_to(cx: &mut Leaf<'_>, name: &str, args: &[Value]) -> Next {
    let (f, args) = (cx.intern(name), cx.step_vec(args));
    Ok(Step::Call { f, args, then: answered, saved: Vec::new() })
}

/// Whether variable K is nil or void.
pub(super) fn nil(cx: &mut Leaf<'_>, k: Known) -> std::result::Result<bool, Fault> {
    Ok(cx.known_value(k)?.is_none_or(|v| v == Value::NIL))
}

// The native twin the command loop would call for COMMAND now in place of
// its Lisp (command_loop/dispatch.rs `native'), or nil: for tests and for
// telling which commands run natively.
defsubr! { name = "romacs--native-command", gnu = "romacs:command-loop", effect = Reads,
fn native_command(cx, command: Value) {
    Ok(cx.native_command(command))
}}

// simple.el `keyboard-quit': with no active mark, no keyboard macro being
// defined, no completion in a region and `debug-on-quit' nil, its Lisp
// clears `saved-region-selection', calls `deactivate-mark' and, when
// fbound, `kmacro-keyboard-quit' (which then do nothing unless redefined
// or advised) and signals `quit', and so does this, calling those two by
// name; else it is the Lisp.
defsubr! { name = "keyboard-quit", gnu = "simple.el:9826", effect = Global,
fn keyboard_quit(cx) -> Step {
    let quiet = nil(cx, Known::MarkActive)? && nil(cx, Known::DefiningKbdMacro)?
        && nil(cx, Known::CompletionInRegionMode)? && nil(cx, Known::DebugOnQuit)?
        && cx.known_unwatched(Known::SavedRegionSelection);
    if !quiet { return lisp_body(cx, Known::KeyboardQuit, vec![]); }
    cx.assign_unwatched(Known::SavedRegionSelection, Value::NIL)?;
    Ok(Step::Call { f: cx.known_symbol(Known::DeactivateMark), args: vec![], then: deactivated, saved: vec![] })
}}

fn deactivated(cx: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    let kmacro = cx.known_symbol(Known::KmacroKeyboardQuit);
    if !cx.fboundp(kmacro) { return quit(cx, Value::NIL, &[]); }
    Ok(Step::Call { f: kmacro, args: vec![], then: quit, saved: vec![] })
}

fn quit(cx: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    Err(Fault::Signal(cx.known_symbol(Known::Quit), Value::NIL))
}

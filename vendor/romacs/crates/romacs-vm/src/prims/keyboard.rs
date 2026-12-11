//! GNU src/keyboard.c and src/macros.c: the command loop, its key reader,
//! the `read-event' family and keyboard macros.
//!
//! Tier: T2 (PRIMITIVE-DOCTRINE section 3), like prims/minibuf.rs. The
//! command loop's step (`command_loop_1`), its prologue and the key reader
//! (`read_key_sequence`, `read_char`) are Rust (`crate::command_loop`):
//! reading primitives (`Body::Reader`) that call the Lisp they keep (the
//! hooks, `command-execute`, input methods, filters). The shells around
//! them (`command_loop_2`, the recursive edit) and keyboard macros are
//! lisp/vm/keyboard.el, the "Lisp half": each of those entry points below
//! enters it with one `Step::Call`. The host's command, the shell a GUI
//! runs for each key, is a protected call here (`host_command`). The VM's prelude
//! installs it; a bare `Vm::new()` that skipped the prelude installs it on
//! first use. This command's keys
//! (`this-command-keys` and its siblings) are the input stream's. The Rust
//! half also keeps `recent-keys` recording and `ding`.
use super::*;
use crate::known::Known;

/// The Lisp half, evaluated once per VM from the runtime tree, with the
/// prelude or else on first use, with minibuf.c's (prims/minibuf.rs), whose recursive edit is this
/// command loop. window.c's change functions, which the loop's redisplays
/// run, are the prelude's (prims/mod.rs `PRELUDES`): a session that reads
/// no key has them too, as GNU's are C.
const LISP_HALF: [&str; 3] = ["vm/hooks.el", "vm/keyboard.el", "vm/minibuf.el"];

/// Call HELPER of the Lisp half with ARGS, installing the half first.
pub(crate) fn enter(cx: &mut Leaf<'_>, helper: &str, args: Vec<Value>) -> Next {
    let f = cx.intern(helper);
    if cx.symbol_function(f)? != Value::NIL {
        return Ok(Step::Call { f, args, then: super::returned, saved: vec![] });
    }
    let saved = std::iter::once(f).chain(args).collect();
    install(cx, installed, saved)
}

/// Evaluate the Lisp half, then continue with THEN and SAVED.
pub(crate) fn install(cx: &mut Leaf<'_>, then: Then, saved: Vec<Value>) -> Next {
    let form = half_form(cx)?;
    let eval = cx.intern("eval");
    Ok(Step::Call { f: eval, args: vec![form, Value::TRUE], then, saved })
}

/// The Lisp half as one `progn' form, for `eval'.
fn half_form(cx: &mut Leaf<'_>) -> std::result::Result<Value, Fault> {
    let mut forms = Value::NIL;
    for half in LISP_HALF.iter().rev() {
        let form = super::lisp_half(cx, half)?;
        forms = cx.cons(form, forms);
    }
    let progn = cx.intern("progn");
    Ok(cx.cons(progn, forms))
}

/// The Lisp half as one form, for the key reader to evaluate on first use
/// in a VM that skipped the prelude.
pub(crate) fn lisp_half_form(vm: &mut crate::Vm) -> std::result::Result<Value, Fault> {
    half_form(&mut Leaf::new(vm))
}

/// Whether the Lisp half is installed in this VM.
pub(crate) fn is_installed(cx: &mut Leaf<'_>) -> std::result::Result<bool, Fault> {
    let probe = cx.intern("romacs--recursive-edit-1");
    Ok(cx.symbol_function(probe)? != Value::NIL)
}

/// After the one-time install, enter the helper.
fn installed(_: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    Ok(Step::Call { f: saved[0], args: saved[1..].to_vec(), then: super::returned, saved: vec![] })
}

/// character.c char_resolve_modifier_mask.
pub(crate) fn resolve_modifier_mask(mut c: i64) -> i64 {
    const CHAR_SHIFT: i64 = 0x200_0000;
    const CHAR_CTL: i64 = 0x400_0000;
    const MODIFIER_MASK: i64 = 0xfc0_0000;
    if c & !MODIFIER_MASK >= 0x80 {
        return c;
    }
    if c & CHAR_SHIFT != 0 {
        let low = c & 0o377;
        if (b'A' as i64..=b'Z' as i64).contains(&low) {
            c &= !CHAR_SHIFT;
        } else if (b'a' as i64..=b'z' as i64).contains(&low) {
            c = (c & !CHAR_SHIFT) - (b'a' - b'A') as i64;
        } else if c & !MODIFIER_MASK <= 0x20 {
            c &= !CHAR_SHIFT;
        }
    }
    if c & CHAR_CTL != 0 {
        if c & 0o377 == b' ' as i64 {
            c &= !0o177 & !CHAR_CTL;
        } else if c & 0o377 == b'?' as i64 {
            c = 0o177 | (c & !0o177 & !CHAR_CTL);
        } else if (0o101..=0o132).contains(&(c & 0o137)) || (0o100..=0o137).contains(&(c & 0o177)) {
            c &= 0o37 | (!0o177 & !CHAR_CTL);
        }
    }
    c
}

defsubr! { name = "execute-kbd-macro", gnu = "macros.c:276", effect = Global,
fn execute_kbd_macro(cx, macro_: Value; optional count: Value, loopfunc: Value) -> Step {
    enter(cx, "romacs--execute-kbd-macro", vec![macro_, count, loopfunc])
}}

defsubr! { name = "recursive-edit", gnu = "keyboard.c:781", effect = Global,
fn recursive_edit(cx) -> Step { enter(cx, "romacs--recursive-edit", vec![]) }}

// command_loop_2 one command at a time, for an embedder's loop (the GUI):
// `romacs--host-command', which says what ran.
defsubr! { name = "romacs--run-host-command", gnu = "keyboard.c:1158", effect = Global,
fn run_host_command(cx) -> Step { host_command(cx) }}

// keyboard.c command_loop_2 one command at a time, for a host whose own loop
// calls this whenever input waits (the GUI): read one key sequence, from the
// unread queues, a keyboard macro, then the host, and run its command as
// command_loop_1 does (`romacs--command-loop-step').  A signal ends the
// command and is reported by the loop's prologue turn
// (`romacs--command-loop-prologue'), outside the handler and inside the catch
// of `top-level', as GNU's depth-0 catch covers cmd_error; a throw to
// `top-level', from the command or from that report, re-enters by a prologue
// turn that evaluates `top-level'.  Either way `post-command-hook' runs for
// that command too.  Value: (COMMAND . ERROR), COMMAND `this-command' and
// ERROR nil or the (CONDITION . DATA) signalled.  The host waits for the
// next input at the top of the loop (`romacs--command-loop-top').
defsubr! { name = "romacs--host-command", gnu = "keyboard.c:1158", effect = Global,
fn host_command_subr(cx) -> Step { host_command(cx) }}

/// `romacs--host-command`, the Lisp half installed first: its handler and
/// its report are the half's.
fn host_command(cx: &mut Leaf<'_>) -> Next {
    if !is_installed(cx)? { return install(cx, host_command_installed, vec![]); }
    Ok(host_step(cx))
}
#[expect(clippy::unnecessary_wraps, reason = "a continuation, a `Then`, answers a `Next`")]
fn host_command_installed(cx: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    Ok(host_step(cx))
}
/// The step, as `(catch 'top-level (condition-case data (handler-bind-1
/// #'romacs--command-loop-step '(t) #'romacs--note-signaling-function)
/// ((debug t) ...)))`. The saved register is the error, nil so far.
const HOST_COMMAND: Protect = Protect {
    guard: Guard { catches: Catches::DebugAll, tag: Some(Known::TopLevel), bind: Some(Known::RomacsNoteSignalingFunction) },
    then: host_finish,
    caught: host_failed,
    thrown: host_thrown,
    unwound: None,
    free_level: false,
};
/// The error's report, inside the catch of `top-level` still.
const HOST_REPORT: Protect = Protect {
    guard: Guard { catches: Catches::Nothing, tag: Some(Known::TopLevel), bind: None },
    then: host_finish,
    caught: host_finish,
    thrown: host_thrown,
    unwound: None,
    free_level: false,
};
fn host_step(cx: &mut Leaf<'_>) -> Step {
    let f = cx.known_symbol(Known::RomacsCommandLoopStep);
    let saved = cx.step_vec(&[Value::NIL]);
    Step::Protected { f, args: Vec::new(), protect: &HOST_COMMAND, saved }
}
/// The step signalled ERROR, `(condition . data)`: the prologue reports it.
#[expect(clippy::unnecessary_wraps, reason = "a continuation, a `Then`, answers a `Next`")]
fn host_failed(cx: &mut Leaf<'_>, error: Value, _: &[Value]) -> Next {
    let f = cx.known_symbol(Known::RomacsCommandLoopPrologue);
    let kind = cx.known_symbol(Known::Error);
    let tail = cx.cons(error, Value::NIL);
    let entry = cx.cons(kind, tail);
    let args = cx.step_vec(&[entry]);
    let saved = cx.step_vec(&[error]);
    Ok(Step::Protected { f, args, protect: &HOST_REPORT, saved })
}
/// A throw to `top-level`, from the step or its report: the prologue's
/// `top-level` turn, outside the catch.
#[expect(clippy::unnecessary_wraps, reason = "a continuation, a `Then`, answers a `Next`")]
fn host_thrown(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let f = cx.known_symbol(Known::RomacsCommandLoopPrologue);
    let top = cx.known_symbol(Known::TopLevel);
    let args = cx.step_vec(&[top]);
    let saved = cx.step_vec(saved);
    Ok(Step::Call { f, args, then: host_finish, saved })
}
/// `(prog1 (cons this-command error) (romacs--command-loop-top))`.
fn host_finish(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let command = cx.command_loop_finish()?;
    Ok(Step::Done(cx.cons(command, saved[0])))
}

// command_loop_2 one command for an embedder with no host keyboard, whose
// keys it queued: `romacs--transport-command' of the Lisp half, which ends
// input at once where a read finds the queues empty.
defsubr! { name = "romacs--run-transport-command", gnu = "romacs:keyboard", effect = Global,
fn run_transport_command(cx) -> Step { enter(cx, "romacs--transport-command", vec![]) }}

// read_char's special events (focus-in, focus-out), for an embedder's loop:
// `romacs--special-event' of the Lisp half runs the event's binding.
defsubr! { name = "romacs--run-special-event", gnu = "keyboard.c:3113", effect = Global,
fn run_special_event(cx, event: Value) -> Step { enter(cx, "romacs--special-event", vec![event]) }}

// cmd_error's default report: `romacs--command-error-default-function' of
// the Lisp half.
defsubr! { name = "command-error-default-function", gnu = "keyboard.c:1049", effect = Global,
fn command_error_default_function(cx, data: Value, context: Value, signal: Value) -> Step {
    enter(cx, "romacs--command-error-default-function", vec![data, context, signal])
}}

defsubr! { name = "top-level", gnu = "keyboard.c:1199", effect = Global,
fn top_level(cx) -> Step { enter(cx, "romacs--top-level", vec![]) }}

defsubr! { name = "exit-recursive-edit", gnu = "keyboard.c:1223", effect = Global,
fn exit_recursive_edit(cx) -> Step { enter(cx, "romacs--exit-recursive-edit", vec![Value::NIL]) }}

defsubr! { name = "abort-recursive-edit", gnu = "keyboard.c:1234", effect = Global,
fn abort_recursive_edit(cx) -> Step { enter(cx, "romacs--exit-recursive-edit", vec![Value::TRUE]) }}

// Fread_key_sequence: the keys read (crate::command_loop), as
// make_event_array gives them. DISABLE-TEXT-CONVERSION has no Romacs meaning.
defsubr! { name = "read-key-sequence", gnu = "keyboard.c:11961", effect = Global,
fn read_key_sequence(call, prompt: Value; optional continue_echo: Value, dont_downcase_last: Value,
                     can_return_switch_frame: Value, cmd_loop: Value, disable_text_conversion: Value) -> Reader {
    crate::command_loop::read_key_sequence_vs(call, true)
}}

defsubr! { name = "read-key-sequence-vector", gnu = "keyboard.c:12022", effect = Global,
fn read_key_sequence_vector(call, prompt: Value; optional continue_echo: Value, dont_downcase_last: Value,
                            can_return_switch_frame: Value, cmd_loop: Value, disable_text_conversion: Value) -> Reader {
    crate::command_loop::read_key_sequence_vs(call, false)
}}

// One pass of keyboard.c command_loop_1 (crate::command_loop, step.rs):
// the keys read, or nil at the end of an executing keyboard macro.
defsubr! { name = "romacs--command-loop-step", gnu = "keyboard.c:1318", effect = Global,
fn command_loop_step(cx) -> Step { crate::command_loop::command_loop_step(cx) }}

// Internal: the command loop step's read of a key sequence, a reader
// (crate::command_loop, step.rs). Value: the keys, or nil.
defsubr! { name = "romacs--command-loop-read", gnu = "romacs:keyboard", effect = Global,
fn command_loop_read(call) -> Reader { crate::command_loop::command_loop_read(call) }}

// Internal: the step's command's turn's body, from `this-command' to the
// macro's keys (crate::command_loop, step.rs). Value: nil.
defsubr! { name = "romacs--command-turn", gnu = "romacs:keyboard", effect = Global,
fn command_turn(cx, command: Value, buffer: Value, tick: Value) -> Step { crate::command_loop::command_turn(cx, command, buffer, tick) }}

// command_loop_1's top, which a host runs after each command: no command
// running, the selected window's buffer current. Value: nil.
defsubr! { name = "romacs--command-loop-top", gnu = "keyboard.c:1363", effect = Global,
fn command_loop_top(cx) {
    cx.command_loop_top()?;
    Ok(Value::NIL)
}}

// The number of the input stream current on this mutator, which its steps
// and Lisp read (command-loop DESIGN §2.1; GNU's `current_kboard`).
defsubr! { name = "romacs--input-stream", gnu = "romacs:input-stream", effect = Reads,
fn input_stream(cx) {
    Value::integer(i64::try_from(cx.input_stream_current()).unwrap_or(i64::MAX)).map_err(Fault::Error)
}}

// A new input stream (command-loop DESIGN §2.1; GNU makes a KBOARD per
// terminal): its number, a fixnum. Signals while a read is in progress, a
// command step runs or a world is built (`Vm::input_stream_open`).
defsubr! { name = "romacs--input-stream-open", gnu = "romacs:input-stream", effect = Global,
fn input_stream_open(cx) {
    Value::integer(i64::try_from(cx.input_stream_open()?).unwrap_or(i64::MAX)).map_err(Fault::Error)
}}

// Make the input stream numbered ID current on this mutator: its steps and
// Lisp read that stream's command context. Value: the previous stream's
// number. Signals while a read is in progress, a command step runs or a
// world is built.
defsubr! { name = "romacs--input-stream-select", gnu = "romacs:input-stream", effect = Global,
fn input_stream_select(cx, id: Value) {
    let n = id.integer_value().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| Fault::Wrong("natnump", id))?;
    Value::integer(i64::try_from(cx.input_stream_select(n)?).unwrap_or(i64::MAX)).map_err(Fault::Error)
}}

// command_loop_1's start as one turn, with a shell's ENTRY: nil, (error
// DATA) or `top-level' (crate::command_loop, turn.rs). Value: nil.
defsubr! { name = "romacs--command-loop-prologue", gnu = "keyboard.c:1323", effect = Global,
fn command_loop_prologue(cx, entry: Value) -> Step { crate::command_loop::command_loop_prologue(cx, entry) }}

// Internal: the prologue turn's body (crate::command_loop, turn.rs).
// Value: nil.
defsubr! { name = "romacs--command-loop-recover", gnu = "romacs:keyboard", effect = Global,
fn command_loop_recover(cx, entry: Value) -> Step { crate::command_loop::command_loop_recover(cx, entry) }}

// keyboard.c command_loop at depth 0, which batch startup enters after a
// throw to `top-level' (src/batch.rs): command_loop_2 reporting errors.
defsubr! { name = "romacs--run-command-loop", gnu = "keyboard.c:1113", effect = Global,
fn run_command_loop(cx) -> Step { enter(cx, "romacs--command-loop-2", vec![Value::TRUE]) }}

// The command loop's own read, also the corpus's (keyseq.rs):
// the keys, or nil at the end of an executing macro, with the binding in
// `romacs--key-sequence-command' and its remapping in
// `romacs--key-sequence-remapped' (keyboard.c read_key_sequence_cmd and
// read_key_sequence_remapped).
defsubr! { name = "romacs--read-key-sequence", gnu = "keyboard.c:10901", effect = Global,
fn romacs_read_key_sequence(call, dont_downcase_last: Value; optional command: Value, can_return_switch_frame: Value) -> Reader {
    crate::command_loop::read_key_sequence(call)
}}

// The GUI's idle pass, keyboard.c read_char's checks before it blocks for a
// command key with no time limit: special events, process output, worker
// messages, the timers, with AUTO-SAVE the idle auto-save, then whether to
// collect. Each enters Lisp only for the work it finds. Value: (RAN MESSAGE
// MICROS COLLECT): whether anything ran, whether a message waits to be
// shown, the microseconds until the next thing is due (or nil), and whether
// the host should collect now.
defsubr! { name = "romacs--idle-round", gnu = "keyboard.c:2830", effect = Global,
fn romacs_idle_round(call; optional auto_save: Value) -> Reader {
    // REENTRY(idle_round, rooted): the Reader call carries its engine permission and rooted result
    crate::command_loop::idle_round(call)
}}

// keyboard.c read_filtered_event (NO-SWITCH-FRAME, ASCII-REQUIRED, ERROR-NONASCII).
defsubr! { name = "read-event", gnu = "keyboard.c:10749", effect = Global,
fn read_event(call; optional prompt: Value, inherit_input_method: Value, seconds: Value) -> Reader {
    crate::command_loop::read_filtered_event(call, false, false)
}}

// Fread_char: a character with its modifier bits resolved where they have a
// code of their own, or nil.
defsubr! { name = "read-char", gnu = "keyboard.c:10700", effect = Global,
fn read_char(call; optional prompt: Value, inherit_input_method: Value, seconds: Value) -> Reader {
    crate::command_loop::read_filtered_event(call, true, true)
}}

defsubr! { name = "read-char-exclusive", gnu = "keyboard.c:10784", effect = Global,
fn read_char_exclusive(call; optional prompt: Value, inherit_input_method: Value, seconds: Value) -> Reader {
    crate::command_loop::read_filtered_event(call, true, false)
}}

pub(crate) const CHAR_META: i64 = 0x800_0000;

/// alloc.c make_event_array: a unibyte string when every event is a
/// character that fits after discarding the meta bit (which moves to 0x80),
/// else a vector.
pub(crate) fn event_array(cx: &mut Leaf<'_>, events: &[Value]) -> Value {
    let bytes: Option<Vec<u8>> = events.iter().map(|e| {
        let c = e.integer_value()?;
        (c & (CHAR_META - 1) < 0o200).then_some((c as u8 & 0x7f) | if c & CHAR_META != 0 { 0x80 } else { 0 })
    }).collect();
    match bytes {
        Some(bytes) => cx.make_string(bytes, false),
        None => cx.vector(events),
    }
}

// keyboard.c record_char: the Lisp half records each event read, and the
// command loop each command as (nil . COMMAND).
defsubr! { name = "romacs--record-input", gnu = "keyboard.c:3476", effect = Global,
fn record_input(cx, event: Value; optional command: Value) {
    cx.record_recent_key(event, command != Value::NIL);
    Ok(Value::NIL)
}}

defsubr! { name = "ding", gnu = "dispnew.c:6854", effect = Global,
fn ding(cx; optional arg: Value) -> Step {
    // dispnew.c Fding and bitch_at_user: batch writes BEL to stdout. A
    // display with a keyboard macro running ends the macro with a
    // `user-error', unless ARG.
    let noninteractive = cx.intern("noninteractive");
    if cx.variable_value(noninteractive)?.unwrap_or(Value::NIL) != Value::NIL {
        use std::io::Write;
        // HOST(escape): `ding`'s BEL on stdout: a send
        std::io::stdout().write_all(b"\x07").map_err(|e| Fault::Error(e.to_string()))?;
        return Ok(Step::Done(Value::NIL));
    }
    let macro_ = cx.intern("executing-kbd-macro");
    if arg == Value::NIL && cx.variable_value(macro_)?.unwrap_or(Value::NIL) != Value::NIL {
        let message = cx.string("Keyboard macro terminated by a command ringing the bell");
        let data = cx.cons(message, Value::NIL);
        return Err(Fault::Signal(cx.intern("user-error"), data));
    }
    // ring_bell: `ring-bell-function' when set; VM2's displays have no
    // audible or visible bell of their own.
    let function = cx.intern("ring-bell-function");
    let f = cx.variable_value(function)?.unwrap_or(Value::NIL);
    if f == Value::NIL {
        return Ok(Step::Done(Value::NIL));
    }
    Ok(Step::Call { f, args: vec![], then: done_nil, saved: vec![] })
}}

fn done_nil(_: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    Ok(Step::Done(Value::NIL))
}

// Drain queued host input, then let the Lisp half end any macro being
// defined and drop `unread-command-events'.
defsubr! { name = "discard-input", gnu = "keyboard.c:12400", effect = Global,
fn discard_input(cx) -> Step {
    cx.discard_host_input();
    enter(cx, "romacs--discard-input", vec![])
}}

// macros.c: defining a keyboard macro, whose events read_char stores
// (lisp/vm/keyboard.el `romacs--store-kbd-macro-char').
defsubr! { name = "start-kbd-macro", gnu = "macros.c:43", effect = Global,
fn start_kbd_macro(cx, append: Value; optional no_exec: Value) -> Step {
    enter(cx, "romacs--start-kbd-macro", vec![append, no_exec])
}}

defsubr! { name = "end-kbd-macro", gnu = "macros.c:137", effect = Global,
fn end_kbd_macro(cx; optional repeat: Value, loopfunc: Value) -> Step {
    enter(cx, "romacs--end-kbd-macro-command", vec![repeat, loopfunc])
}}

defsubr! { name = "call-last-kbd-macro", gnu = "macros.c:228", effect = Global,
fn call_last_kbd_macro(cx; optional prefix: Value, loopfunc: Value) -> Step {
    enter(cx, "romacs--call-last-kbd-macro", vec![prefix, loopfunc])
}}

defsubr! { name = "store-kbd-macro-event", gnu = "macros.c:219", effect = Global,
fn store_kbd_macro_event(cx, event: Value) -> Step {
    enter(cx, "romacs--store-kbd-macro-char", vec![event])
}}

defsubr! { name = "cancel-kbd-macro-events", gnu = "macros.c:210", effect = Global,
fn cancel_kbd_macro_events(cx) -> Step { enter(cx, "romacs--cancel-kbd-macro-events", vec![]) }}

// kbd_buffer_get_event's USER_SIGNAL_EVENT: a pending SIGUSR1 or SIGUSR2
// as the event read_char reads next, or nil. One `debug-on-event' names is
// no event: as GNU's handle_user_signal does, it sets `quit-flag' with
// `debug-on-quit', so the read returns the quit into the debugger.
defsubr! { name = "romacs--take-user-signal", gnu = "keyboard.c:8561", effect = Global,
fn take_user_signal(cx) {
    Ok(user_signal(cx))
}}

/// `romacs--take-user-signal`'s answer, for the host wait's rounds too.
pub(crate) fn user_signal(cx: &mut Leaf<'_>) -> Value {
    if !cx.process_signals() { return Value::NIL; }
    match crate::host::take_user_signal() {
        Some(event) if cx.debugs_on_event(event) => { cx.debug_event(); Value::NIL }
        Some(event) => cx.intern(event),
        None => Value::NIL,
    }
}

defsubr! { name = "input-pending-p", gnu = "keyboard.c:12076", effect = Global,
fn input_pending_p(cx; optional check_timers: Value) -> Step {
    // Requeued input first; else, with CHECK-TIMERS, the ripe timers run
    // (readable_events' READABLE_EVENTS_DO_TIMERS_NOW), then the host's
    // input is looked at, with what the timers requeued.
    if check_timers == Value::NIL || pending(cx)? || crate::prim::prims::timer::next_deadline(cx)? != Some(0) {
        return timers_ran(cx, Value::NIL, &[]);
    }
    let check = crate::prim::subr_named("romacs--timer-check").ok_or_else(|| Fault::VoidFunction(cx.intern("romacs--timer-check")))?;
    Ok(Step::Call { f: check, args: Vec::new(), then: timers_ran, saved: Vec::new() })
}}

fn timers_ran(cx: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    Ok(Step::Done(if pending(cx)? { Value::TRUE } else { Value::NIL }))
}

defsubr! { name = "romacs--input-pending-p", gnu = "keyboard.c:8052", effect = Reads,
fn romacs_input_pending_p(cx) {
    // get_input_pending with no timers: `input-pending-p' as a leaf, for
    // the command loop's polls, which run no timer.
    Ok(if pending(cx)? { Value::TRUE } else { Value::NIL })
}}

/// `requeued_events_pending_p`, then the host keyboard's readable events.
fn pending(cx: &mut Leaf<'_>) -> std::result::Result<bool, Fault> {
    crate::prim::prims::timer::input_pending(cx)
}

// What the display saw of native key repeat since the last call, for the
// usage log (lisp/session/romacs-usage-log.el): (REPEATS AFTER-PRESS
// LONGEST-HOLD-MS), AFTER-PRESS a vector of counts by the usage log's
// doubling buckets; nil with no display.
defsubr! { name = "romacs--take-key-repeats", gnu = "romacs:display", effect = Global,
fn take_key_repeats(cx) { cx.take_key_repeats() }}

defsubr! { name = "current-input-mode", gnu = "keyboard.c:12967", effect = Reads,
fn current_input_mode(cx) {
    // A frame that is not a tty's, as every VM2 frame is (VM2-WIN5):
    // interrupt-driven input, no flow control, 8-bit Meta, C-g to quit.
    let items = [Value::TRUE, Value::NIL, Value::TRUE, Value::integer(7).map_err(Fault::Error)?];
    Ok(items.iter().rev().fold(Value::NIL, |tail, &v| cx.cons(v, tail)))
}}

defsubr! { name = "set-input-meta-mode", gnu = "keyboard.c:12852", effect = Reads,
fn set_input_meta_mode(_cx, meta: Value; optional terminal: Value) {
    // decode_tty_terminal finds no tty in VM2, so nothing changes.
    let _ = (meta, terminal);
    Ok(Value::NIL)
}}

// keyboard.c parse_modifiers: parse SYMBOL's name once, caching
// (BASE MASK) on its `event-symbol-element-mask' and (BASE MODIFIERS...)
// on its `event-symbol-elements', and return the latter.
defsubr! { name = "internal-event-symbol-parse-modifiers", gnu = "keyboard.c:7609", effect = Global,
fn internal_event_symbol_parse_modifiers(cx, symbol: Value) {
    cx.symbol_name(symbol)?;
    cx.cache_event_symbol_elements(symbol)?;
    let elements_key = cx.intern("event-symbol-elements");
    cx.symbol_property(symbol, elements_key)
}}

// keyboard.c Fevent_convert_list: (MODIFIER... BASE) as the event it
// denotes, `(control a)' as C-a and `(down click mouse-1)' as down-mouse-1;
// keymaps read list keys the same way (keymap.rs `key_event_from_list').
// mouse.el's `mouse--click-1-maybe-follows-link' calls it on every mouse-1.
defsubr! { name = "event-convert-list", gnu = "keyboard.c:7832", effect = Global,
fn event_convert_list(cx, event_desc: Value) {
    cx.event_convert_list(event_desc)
}}

// A deadline on one call the host admits, an agent's evaluation
// (lisp/agents/romacs-agent-tools.el): MILLISECONDS after it is armed the call is
// quit at its next safepoint, as by C-g, unless it ended first. GENERATION
// names the call; nil disarms.
// What a quit from C-g left pending when it interrupted a macro's
// expansion, taken at the form's reach or at the end of the body that was
// compiling (lib.rs `expansion_failed'): the escape deferred under ID is
// raised here, once, if it still waits; otherwise nil. With ID nil every
// one that waits is dropped, as at a worker's job's end.
defsubr! { name = "romacs--take-deferred-escape", gnu = "romacs:keyboard", effect = Global,
fn take_deferred_escape(cx, id: Value) { cx.take_deferred_escape(id) }}

// Arm the deadline of call GENERATION, a positive fixnum, to fall MILLISECONDS, a
// non-negative fixnum, from now, and return t; or with GENERATION nil disarm the current one
// and return nil.  A deadline that falls while its call still runs sets `quit-flag' at the
// next safepoint, as C-g does: it quits when `inhibit-quit' lets it.
defsubr! { name = "romacs--call-deadline", gnu = "romacs:keyboard", effect = Global,
fn call_deadline(cx, generation: Value; optional milliseconds: Value) { cx.call_deadline(generation, milliseconds) }}

defsubr! { name = "char-resolve-modifiers", gnu = "character.c:883", effect = Pure,
fn char_resolve_modifiers(_cx, character: Value) {
    let c = character.integer_value().ok_or_else(|| Fault::Wrong("fixnump", character))?;
    Ok(Value::integer(resolve_modifier_mask(c)).unwrap())
}}

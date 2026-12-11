use super::*;
use super::hook_walk;

defsubr! { name = "bufferp", gnu = "data.c:481", effect = Reads,
fn bufferp(cx, object: Value) { Ok(if cx.lifecycle_buffer_p(object) { Value::TRUE } else { Value::NIL }) }}
// A FRAME's own buffers come first; VM2 keeps none (VM2-FRAME1), so a
// live frame's list is the buffer list.
defsubr! { name = "buffer-list", gnu = "buffer.c:424", effect = Reads,
fn buffer_list(cx; optional frame: Value) {
    if frame != Value::NIL { cx.windows().decode_live_frame(frame)?; }
    Ok(cx.lifecycle_list())
}}

defsubr! { name = "get-buffer-create", gnu = "buffer.c:568", effect = Global,
fn get_buffer_create(cx, name: Value; optional inhibit: Value) -> Step {
    let (buffer, created) = cx.lifecycle_buffer(name, true, inhibit != Value::NIL)?;
    if !created || inhibit != Value::NIL { return Ok(Step::Done(buffer)); }
    list_updated(cx, buffer)
}}

/// `buffer-list-update-hook' run (`run-hooks'), natively, then RESULT.
fn list_updated(cx: &mut Leaf<'_>, result: Value) -> Next {
    let hook = cx.known_symbol(Known::BufferListUpdateHook);
    match hook_walk::start(cx, hook)? {
        None => Ok(Step::Done(result)),
        Some(walk) => list_walk(cx, [&walk[..], &[result]].concat()),
    }
}
fn list_walk(cx: &mut Leaf<'_>, mut saved: Vec<Value>) -> Next {
    match hook_walk::next(cx, &mut saved[..hook_walk::WIDTH], &[])? {
        Some(f) => Ok(Step::Call { f, args: vec![], then: list_walked, saved }),
        None => Ok(Step::Done(saved[hook_walk::WIDTH])),
    }
}
fn list_walked(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    hook_walk::past(cx, &mut saved[..hook_walk::WIDTH]);
    list_walk(cx, saved)
}

#[cfg(test)]
mod tests {
    use crate::{Value, Vm};

    #[test]
    fn lifecycle_native_smoke() {
        let mut vm = Vm::new();
        for source in [
            "(let* ((events nil) (buffer-list-update-hook (list (lambda () (setq events (cons 'list events))))) (kill-buffer-hook (list (lambda () (setq events (cons 'kill events))))) (kill-buffer-query-functions (list (lambda () (setq events (cons 'query events)) t)))) (let ((b (get-buffer-create \"life-normal\"))) (and (kill-buffer b) (not (buffer-live-p b)) (equal events '(list kill query list)))))",
            "(let* ((events nil) (buffer-list-update-hook (list (lambda () (setq events t)))) (kill-buffer-hook (list (lambda () (setq events t)))) (kill-buffer-query-functions (list (lambda () nil)))) (let ((b (get-buffer-create (generate-new-buffer-name \"life-inhibited\") t))) (and (kill-buffer b) (not events))))",
            "(let ((kill-buffer-query-functions (list (lambda () nil)))) (let ((b (get-buffer-create \"life-veto\"))) (and (not (kill-buffer b)) (buffer-live-p b))))",
            "(let ((old (current-buffer)) (b (get-buffer-create \"life-error\")) (kill-buffer-query-functions (list (lambda () (error \"query\"))))) (condition-case nil (kill-buffer b) (error nil)) (and (eq old (current-buffer)) (buffer-live-p b)))",
            "(let ((b (get-buffer-create \"life-dead\"))) (with-current-buffer b (kill-buffer b)) (and (not (buffer-live-p b)) (buffer-live-p (current-buffer)) (not (kill-buffer b))))",
        ] {
            assert_eq!(vm.eval_source_raw(source).unwrap(), Value::TRUE, "{source}");
        }
    }
}

defsubr! { name = "kill-buffer", gnu = "buffer.c:1902", effect = Global,
fn kill_buffer(cx; optional arg: Value) -> Step {
    let buffer = if arg == Value::NIL { cx.decode_buffer(arg)? }
        else { cx.lifecycle_buffer(arg, false, false)?.0 };
    if !cx.lifecycle_killable(buffer) { return Ok(Step::Done(Value::NIL)); }
    // A plain kill (`plain_kill') does what the Lisp half would: the next
    // buffer is made current, then the finish.
    if let Some(next) = cx.plain_kill(buffer)? {
        cx.make_current(next);
        cx.kill_buffer(buffer)?;
        return Ok(Step::Done(Value::TRUE));
    }
    let inhibit = cx.buffer_state(buffer).unwrap().inhibit_buffer_hooks;
    let mut saved = vec![Value::NIL; K_WIDTH];
    saved[K_PHASE] = fixnum(QUERY);
    saved[K_BUFFER] = buffer;
    saved[K_INHIBIT] = flag(inhibit);
    saved[K_PREVIOUS] = cx.current_buffer()?;
    saved[K_ALLOW] = Value::TRUE;
    kill_run(cx, saved)
}}

// Fkill_buffer after its plain case, as a run of phases whose Lisp calls
// return to `kill_called'. Registers:
//   [PHASE, BUFFER, INHIBIT, PREVIOUS, ALLOW, HELD, TAIL, WALK..]
// PREVIOUS is the buffer current at entry, made current again after the
// hooks, with its point (record_unwind_protect_excursion), by the hold
// taken before the first Lisp call (HELD t) or, with none made, directly.
// TAIL is the indirect buffers not yet killed; WALK the hook being run.
const K_PHASE: usize = 0;
const K_BUFFER: usize = 1;
const K_INHIBIT: usize = 2;
const K_PREVIOUS: usize = 3;
const K_ALLOW: usize = 4;
const K_HELD: usize = 5;
const K_TAIL: usize = 6;
const K_WALK: usize = 7;
const K_WIDTH: usize = K_WALK + hook_walk::WIDTH;

// The phases, in order; a phase whose Lisp call is pending stays the
// phase until `kill_called' takes its value.
const QUERY: i64 = 0;
const QUERYING: i64 = 1;
const SAVE: i64 = 2;
const HOOK: i64 = 3;
const HOOKING: i64 = 4;
const RESTORE: i64 = 5;
const INDIRECT: i64 = 6;
const INDIRECTS: i64 = 7;
const WINDOWS: i64 = 8;
const CURRENT: i64 = 9;
const MINI: i64 = 10;
const UNLOCK: i64 = 11;
const PROCESSES: i64 = 12;
const FINISH: i64 = 13;

fn fixnum(n: i64) -> Value { Value::integer(n).expect("a phase") }
fn flag(b: bool) -> Value { if b { Value::TRUE } else { Value::NIL } }

/// A Lisp call of the hooks' part, PREVIOUS held across it first.
fn hooks_call(cx: &mut Leaf<'_>, mut saved: Vec<Value>, phase: i64, f: Value, args: Vec<Value>) -> Next {
    if saved[K_HELD] == Value::NIL {
        let buffer = cx.current_buffer()?;
        cx.make_current(saved[K_PREVIOUS]);
        cx.hold_excursion()?;
        cx.make_current(buffer);
        saved[K_HELD] = Value::TRUE;
    }
    saved[K_PHASE] = fixnum(phase);
    Ok(Step::Call { f, args, then: kill_called, saved })
}

fn call(mut saved: Vec<Value>, phase: i64, f: Value, args: Vec<Value>) -> Next {
    saved[K_PHASE] = fixnum(phase);
    Ok(Step::Call { f, args, then: kill_called, saved })
}

// The phase is a local between Lisp calls, which alone change whether
// BUFFER is live; each call stores the phase it returns to.
fn kill_run(cx: &mut Leaf<'_>, mut saved: Vec<Value>) -> Next {
    let buffer = saved[K_BUFFER];
    let live = cx.lifecycle_live_p(buffer);
    let mut phase = saved[K_PHASE].integer_value().unwrap_or(FINISH);
    loop {
        match phase {
            // run_hook_with_args_until_failure of the query functions, in
            // BUFFER.
            QUERY => {
                phase = SAVE;
                if saved[K_INHIBIT] != Value::NIL { continue; }
                cx.make_current(buffer);
                let hook = cx.known_symbol(Known::KillBufferQueryFunctions);
                if let Some(walk) = hook_walk::start(cx, hook)? {
                    saved[K_WALK..].copy_from_slice(&walk);
                    phase = QUERYING;
                }
            }
            QUERYING => match hook_walk::next(cx, &mut saved[K_WALK..], &[])? {
                Some(f) => return hooks_call(cx, saved, QUERYING, f, vec![]),
                None => phase = SAVE,
            },
            SAVE => {
                phase = HOOK;
                let save = cx.known_symbol(Known::KillBufferPossiblySave);
                if live && cx.kill_asks_to_save(buffer)? && cx.fboundp(save) {
                    return hooks_call(cx, saved, SAVE, save, vec![buffer]);
                }
            }
            HOOK => {
                phase = RESTORE;
                if saved[K_ALLOW] == Value::NIL || !live || saved[K_INHIBIT] != Value::NIL { continue; }
                cx.make_current(buffer);
                let hook = cx.known_symbol(Known::KillBufferHook);
                if let Some(walk) = hook_walk::start(cx, hook)? {
                    saved[K_WALK..].copy_from_slice(&walk);
                    phase = HOOKING;
                }
            }
            HOOKING => match hook_walk::next(cx, &mut saved[K_WALK..], &[])? {
                Some(f) => return hooks_call(cx, saved, HOOKING, f, vec![]),
                None => phase = RESTORE,
            },
            RESTORE => {
                if saved[K_HELD] != Value::NIL {
                    saved[K_HELD] = Value::NIL;
                    cx.release_hold()?;
                } else if cx.lifecycle_live_p(saved[K_PREVIOUS]) {
                    cx.make_current(saved[K_PREVIOUS]);
                }
                if saved[K_ALLOW] == Value::NIL { return Ok(Step::Done(Value::NIL)); }
                // The hooks ran Lisp, which may have parked: the checks at
                // entry again before anything changes, as buffer.c's after
                // its hooks. A buffer a turn waits in since stays.
                if live && !cx.lifecycle_killable(buffer) { return Ok(Step::Done(Value::NIL)); }
                phase = INDIRECT;
            }
            // A base buffer's indirect buffers die before it, and one that
            // survives its kill keeps the base alive (buffer.c:2019).
            INDIRECT => {
                phase = WINDOWS;
                if live && cx.buffer_base(buffer) == Value::NIL {
                    saved[K_TAIL] = cx.indirect_buffers(buffer);
                    phase = INDIRECTS;
                }
            }
            INDIRECTS => {
                let Some((other, rest)) = cx.pair(saved[K_TAIL]) else {
                    phase = WINDOWS;
                    continue;
                };
                if cx.buffer_base(other) != buffer {
                    saved[K_TAIL] = rest;
                    continue;
                }
                let f = cx.known_symbol(Known::KillBuffer);
                return call(saved, INDIRECTS, f, vec![other]);
            }
            // replace_buffer_in_windows (buffer.c:2044), skipped for a
            // buffer no window named (`windows_may_name').
            WINDOWS => {
                phase = CURRENT;
                if live && cx.windows_may_name(buffer) {
                    let f = cx.known_symbol(Known::ReplaceBufferInWindows);
                    return call(saved, WINDOWS, f, vec![buffer]);
                }
            }
            // The buffer stops being current, for `other-buffer''s choice
            // (buffer.c:2059); one that is its own choice is not killed.
            CURRENT => {
                phase = MINI;
                if live && cx.current_buffer()? == buffer {
                    match other_choice(cx, buffer)? {
                        Some(other) => chosen(cx, &mut saved, other),
                        None => {
                            let f = cx.known_symbol(Known::OtherBuffer);
                            return call(saved, CURRENT, f, vec![buffer]);
                        }
                    }
                }
            }
            // Nor is the minibuffer's only fallback.
            MINI => {
                phase = UNLOCK;
                if !live { continue; }
                if saved[K_ALLOW] == Value::NIL { return Ok(Step::Done(Value::NIL)); }
                if cx.minibuffer_buffer()? == Some(cx.current_buffer()?) {
                    match other_choice(cx, buffer)? {
                        Some(other) if other == buffer => return Ok(Step::Done(Value::NIL)),
                        Some(_) => {}
                        None => {
                            let f = cx.known_symbol(Known::OtherBuffer);
                            return call(saved, MINI, f, vec![buffer]);
                        }
                    }
                }
            }
            // unlock_buffer: a modified buffer's file is unlocked.
            UNLOCK => {
                phase = PROCESSES;
                if live && let Some(truename) = cx.kill_unlocks(buffer)? {
                    let f = cx.known_symbol(Known::UnlockFile);
                    return call(saved, UNLOCK, f, vec![truename]);
                }
            }
            // kill_buffer_processes (process.c), absent only in a VM without
            // the process prelude.
            PROCESSES => {
                phase = FINISH;
                let f = cx.known_symbol(Known::KillBufferProcesses);
                if live && cx.buffer_process(buffer) != Value::NIL && cx.fboundp(f) {
                    return call(saved, PROCESSES, f, vec![buffer]);
                }
            }
            _ => {
                if !live { return Ok(Step::Done(Value::TRUE)); }
                // And again after the later phases' Lisp, which may park too
                // (an indirect buffer's query functions).
                if !cx.lifecycle_killable(buffer) { return Ok(Step::Done(Value::NIL)); }
                let inhibited = cx.buffer_state(buffer).is_some_and(|s| s.inhibit_buffer_hooks);
                cx.kill_buffer(buffer)?;
                return if inhibited { Ok(Step::Done(Value::TRUE)) } else { list_updated(cx, Value::TRUE) };
            }
        }
    }
}

/// `other-buffer''s choice against BUFFER where it needs no Lisp: no frame
/// `buffer-predicate', and a candidate found. None where `other-buffer'
/// must be called.
fn other_choice(cx: &mut Leaf<'_>, buffer: Value) -> std::result::Result<Option<Value>, Fault> {
    let frame = cx.windows().decode_live_frame(Value::NIL)?;
    let key = cx.known_symbol(Known::BufferPredicate);
    if cx.windows().stored_frame_parameter(frame, key)? != Value::NIL { return Ok(None); }
    cx.other_buffer_unpredicated(buffer, false)
}

/// OTHER, `other-buffer''s choice for the current BUFFER: BUFFER itself
/// keeps it, any other is made current.
fn chosen(cx: &mut Leaf<'_>, saved: &mut [Value], other: Value) {
    if other == saved[K_BUFFER] { saved[K_ALLOW] = Value::NIL; }
    else if cx.lifecycle_live_p(other) { cx.make_current(other); }
}

/// The VALUE of the Lisp call the phase in SAVED made.
fn kill_called(cx: &mut Leaf<'_>, value: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    let buffer = saved[K_BUFFER];
    match saved[K_PHASE].integer_value().unwrap_or(FINISH) {
        QUERYING => {
            if value == Value::NIL {
                saved[K_ALLOW] = Value::NIL;
                saved[K_PHASE] = fixnum(RESTORE);
            } else {
                hook_walk::past(cx, &mut saved[K_WALK..]);
            }
        }
        SAVE => {
            saved[K_ALLOW] = flag(value != Value::NIL);
            if cx.lifecycle_live_p(buffer) { cx.make_current(buffer); }
            saved[K_PHASE] = fixnum(HOOK);
        }
        HOOKING => hook_walk::past(cx, &mut saved[K_WALK..]),
        INDIRECTS => {
            let (other, rest) = cx.pair(saved[K_TAIL]).ok_or_else(|| Fault::Wrong("consp", saved[K_TAIL]))?;
            if cx.lifecycle_live_p(other) {
                // `error', for its message's quotes (format-message).
                let f = cx.intern("error");
                let message = cx.string("Unable to kill buffer whose indirect buffer `%s' cannot be killed");
                let name = cx.live_buffer_name(other).unwrap_or_default().to_owned();
                let name = cx.string(&name);
                return Ok(Step::Call { f, args: vec![message, name], then: super::returned, saved: vec![] });
            }
            saved[K_TAIL] = rest;
        }
        CURRENT => {
            if value != Value::NIL { chosen(cx, &mut saved, value); }
            saved[K_PHASE] = fixnum(MINI);
        }
        MINI => {
            if value == buffer { return Ok(Step::Done(Value::NIL)); }
            saved[K_PHASE] = fixnum(UNLOCK);
        }
        WINDOWS => saved[K_PHASE] = fixnum(CURRENT),
        UNLOCK => saved[K_PHASE] = fixnum(PROCESSES),
        _ => saved[K_PHASE] = fixnum(FINISH),
    }
    kill_run(cx, saved)
}

// The first candidate (`other_buffer_candidate') in the buffer list that
// FRAME's `buffer-predicate' accepts, preferring one no visible window shows
// unless VISIBLE-OK; else `get-scratch-buffer-create''s, nil if it signals.
// VM2 keeps no frame buffer list (VM2-FRAME1), so the buffer list alone is
// scanned, read once at entry. With no predicate no Lisp runs during the
// scan, so one walk of the windows finds the visible buffers; with one, each
// candidate is put to it in order and its windows are asked after it
// answers, as GNU's loop does.
defsubr! { name = "other-buffer", gnu = "buffer.c:1758", effect = Global,
fn other_buffer(cx; optional buffer: Value, visible_ok: Value, frame: Value) -> Step {
    let frame = cx.windows().decode_live_frame(frame)?;
    let key = cx.known_symbol(Known::BufferPredicate);
    let pred = cx.windows().stored_frame_parameter(frame, key)?;
    if pred != Value::NIL {
        let order = cx.lifecycle_list();
        return other_buffer_ask(cx, [buffer, visible_ok, pred, Value::NIL, order]);
    }
    match cx.other_buffer_unpredicated(buffer, visible_ok != Value::NIL)? {
        Some(b) => Ok(Step::Done(b)),
        None => other_buffer_fallback(cx),
    }
}}
/// `other-buffer''s scan under a frame predicate, SCAN being BUFFER,
/// VISIBLE-OK, the predicate, the first accepted buffer a visible window
/// shows (nil for none) and the buffers not yet scanned: the next candidate
/// is put to the predicate.
fn other_buffer_ask(cx: &mut Leaf<'_>, scan: [Value; 5]) -> Next {
    let [buffer, visible_ok, pred, notsogood, mut tail] = scan;
    while let Some((b, rest)) = cx.pair(tail) {
        if cx.other_buffer_candidate(b, buffer) {
            let saved = vec![buffer, visible_ok, pred, notsogood, tail];
            return Ok(Step::Call { f: pred, args: vec![b], then: other_buffer_answered, saved });
        }
        tail = rest;
    }
    if notsogood == Value::NIL { other_buffer_fallback(cx) } else { Ok(Step::Done(notsogood)) }
}
/// The predicate's ANSWER for the buffer at the head of the scan's tail.
fn other_buffer_answered(cx: &mut Leaf<'_>, answer: Value, saved: &[Value]) -> Next {
    let (buffer, visible_ok, pred, mut notsogood, tail) = (saved[0], saved[1], saved[2], saved[3], saved[4]);
    let (b, rest) = cx.pair(tail).ok_or_else(|| Fault::Wrong("consp", tail))?;
    if answer != Value::NIL {
        let visible = cx.intern("visible");
        if visible_ok != Value::NIL || cx.windows().get_buffer_window(b, visible)? == Value::NIL {
            return Ok(Step::Done(b));
        }
        if notsogood == Value::NIL { notsogood = b; }
    }
    other_buffer_ask(cx, [buffer, visible_ok, pred, notsogood, rest])
}
/// buffer.c safe_calln (Qget_scratch_buffer_create), in the lifecycle
/// half: nil when it signals; a throw reaches the caller, as in GNU.
fn other_buffer_fallback(cx: &mut Leaf<'_>) -> Next {
    let source = cx.string("(condition-case nil (let ((inhibit-redisplay t)) (get-scratch-buffer-create)) (t nil))");
    let read = cx.read_from_string(source, Value::NIL, Value::NIL)?;
    let form = cx.pair(read).expect("read-from-string returns (OBJECT . POSITION)").0;
    let f = cx.intern("eval");
    Ok(Step::Call { f, args: vec![form, Value::TRUE], then: super::returned, saved: vec![] })
}

// The kill's question before `replace-buffer-in-windows` (buffer.c:2044):
// t when it must call it for BUFFER (`windows_may_name').
defsubr! { name = "romacs--windows-may-name-p", gnu = "buffer.c:2044", effect = Reads,
fn windows_may_name_p(cx, buffer: Value) {
    Ok(if cx.windows_may_name(buffer) { Value::TRUE } else { Value::NIL })
}}
// window.el, right after defining `replace-buffer-in-windows', which
// window.c's replace_buffer_in_windows calls by name: DEFINITION, the one it
// made, unwrapped from any advice a reload kept around it, is what a kill
// may skip for a buffer no window names.
defsubr! { name = "romacs--window-replacer-defined", gnu = "window.c:3722", effect = Global,
fn window_replacer_defined(cx, definition: Value) {
    cx.note_window_replacer(definition);
    Ok(Value::NIL)
}}

defsubr! { name = "make-indirect-buffer", gnu = "buffer.c:807", effect = Global,
fn make_indirect_buffer(cx, base_buffer: Value, name: Value; optional clone: Value, inhibit_buffer_hooks: Value) -> Step {
    let inhibit = inhibit_buffer_hooks != Value::NIL;
    let (buffer, base) = cx.indirect_buffer(base_buffer, name, clone != Value::NIL, inhibit)?;
    if clone == Value::NIL { return made(cx, buffer, inhibit); }
    // A clone forgets its base's save query and file number and runs its
    // hook in BUFFER (buffer.c:938), the current buffer held across.
    let stale = cx.intern("buffer-stale-function");
    let mut calls = vec![
        (cx.intern("set"), vec![cx.intern("buffer-save-without-query"), Value::NIL]),
        (cx.intern("set"), vec![cx.intern("buffer-file-number"), Value::NIL]),
    ];
    if cx.has_buffer_local(stale, base)? { calls.push((cx.intern("kill-local-variable"), vec![stale])); }
    let mut saved = vec![buffer, flag(inhibit), Value::NIL];
    for (f, args) in calls.into_iter().rev() {
        saved[C_CALLS] = cx.cons(f, saved[C_CALLS]);
        let args = args.into_iter().rev().fold(Value::NIL, |tail, arg| cx.cons(arg, tail));
        saved[C_CALLS] = cx.cons(args, saved[C_CALLS]);
    }
    cx.hold_current_buffer();
    cx.make_current(buffer);
    clone_run(cx, saved)
}}

// A clone's calls in BUFFER. Registers: [BUFFER, INHIBIT, CALLS, WALK..],
// CALLS the calls left, each its ARGS then its function, before the walk
// of `clone-indirect-buffer-hook'.
const C_BUFFER: usize = 0;
const C_INHIBIT: usize = 1;
const C_CALLS: usize = 2;
const C_WALK: usize = 3;

fn clone_run(cx: &mut Leaf<'_>, mut saved: Vec<Value>) -> Next {
    if let Some((args, rest)) = cx.pair(saved[C_CALLS]) {
        let (f, rest) = cx.pair(rest).expect("a clone call's function");
        saved[C_CALLS] = rest;
        let mut list = Vec::new();
        let mut tail = args;
        while let Some((arg, next)) = cx.pair(tail) { list.push(arg); tail = next; }
        return Ok(Step::Call { f, args: list, then: clone_called, saved });
    }
    if saved.len() == C_WALK {
        let hook = cx.intern("clone-indirect-buffer-hook");
        saved.extend(hook_walk::start(cx, hook)?.unwrap_or([Value::NIL; hook_walk::WIDTH]));
    }
    if saved[C_WALK] != Value::NIL && let Some(f) = hook_walk::next(cx, &mut saved[C_WALK..], &[])? {
        return Ok(Step::Call { f, args: vec![], then: clone_walked, saved });
    }
    cx.release_hold()?;
    made(cx, saved[C_BUFFER], saved[C_INHIBIT] != Value::NIL)
}
fn clone_called(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    clone_run(cx, saved.to_vec())
}
fn clone_walked(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    hook_walk::past(cx, &mut saved[C_WALK..]);
    clone_run(cx, saved)
}

/// The indirect BUFFER made: the buffer list's hook runs unless INHIBIT.
fn made(cx: &mut Leaf<'_>, buffer: Value, inhibit: bool) -> Next {
    if inhibit { Ok(Step::Done(buffer)) } else { list_updated(cx, buffer) }
}

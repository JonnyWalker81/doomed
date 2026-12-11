//! insdel.c's protocol around a change of the current buffer's text, ported
//! phase by phase: prepare_to_modify_buffer_1 before it (undo-auto's notice,
//! the text's modification hooks, the file lock, the region save, then
//! signal_before_change and `deactivate-mark'), and signal_after_change
//! after it. The checks and decisions are native and Lisp is called only
//! where GNU calls Lisp: a hook member that has no native twin.
//!
//! signal_before_change's and signal_after_change's hook calls run in an
//! activation of their own (`romacs--signal-before-change',
//! `romacs--signal-after-change'), entered only when one of them calls
//! Lisp: its `inhibit-modification-hooks' binding, the positions it holds
//! and the hook variable it resets on an escape are bindings of that
//! activation (change_hold.rs), which its return and its escapes unbind.
//! A before-change list of twins only (`syntax-ppss-flush-cache') runs here
//! with no activation and no binding, which nothing it reads can tell.
use super::*;
use super::hook_walk;
use super::insdel::fixnum;
use crate::insdel::Prepared;
use crate::known::Known;

type Answer<T> = std::result::Result<T, Fault>;

/// Where a change's caller goes on once an entry that called Lisp is done:
/// its continuation (prims/insdel.rs), named by a register. A before
/// entry's gets registers [PRESERVE, OVERLAYS, CALLER..], an after
/// entry's [CALLER..]. After the last change of an insertion that runs
/// nothing more (`InsertReturn') or of a deletion (`DeleteDone'), the
/// primitive returns: its after hooks then run in its own activation.
#[derive(Clone, Copy)]
pub(crate) enum Resume { InsertEdit, InsertNext, DeleteEdit, DeleteDone, InsertReturn }

/// An entry's outcome: done at once, with the before entry's PRESERVE and
/// OVERLAYS (nil for an after entry), so the caller goes straight on; or a
/// Lisp call made, after which the caller's continuation runs.
pub(crate) enum Entered { Done(Value, Value), Called(Step) }

impl Resume {
    fn code(self) -> Value { fixnum(self as i64) }
    fn then(code: Value) -> Then {
        match code.integer_value() {
            Some(0) => super::insdel::insert_edit,
            Some(1) => super::insdel::insert_next,
            Some(2) => super::insdel::delete_edit,
            Some(3) => super::insdel::delete_done,
            _ => returned_nil,
        }
    }
    /// The value the primitive returns after this change, when it returns
    /// next: a deletion's result, the caller's first register.
    fn returns(code: Value, caller: &[Value]) -> Option<Value> {
        match code.integer_value() {
            Some(3) => Some(caller[0]),
            Some(4) => Some(Value::NIL),
            _ => None,
        }
    }
}

fn returned_nil(_: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    Ok(Step::Done(Value::NIL))
}

fn flag(b: bool) -> Value { if b { Value::TRUE } else { Value::NIL } }
/// A change position from a register or an argument.
pub(super) fn position(v: Value) -> Answer<i64> { v.integer_value().ok_or_else(|| Fault::Wrong("fixnump", v)) }
fn list(cx: &mut Leaf<'_>, values: &[Value]) -> Value {
    values.iter().rev().fold(Value::NIL, |tail, &v| cx.cons(v, tail))
}

// ---------------------------------------------------------------------------
// Before: prepare_to_modify_buffer_1 from its undo notice on.
//
// Registers, then the caller's own:
//   [PHASE, RESUME, BEG, END, PRESERVE, HOOKS, FUNCTIONS, HELD, OVERLAYS, WALK..]
// HOOKS are the text's modification hook lists not yet run and FUNCTIONS
// the rest of the one running; HELD the hold of PRESERVE across them;
// OVERLAYS the (PROP . OVERLAY) hooks signal_before_change met.
const PHASE: usize = 0;
const RESUME: usize = 1;
const BEG: usize = 2;
const END: usize = 3;
const PRESERVE: usize = 4;
const HOOKS: usize = 5;
const FUNCTIONS: usize = 6;
const HELD: usize = 7;
const OVERLAYS: usize = 8;
const WALK: usize = 9;
const WIDTH: usize = WALK + hook_walk::WIDTH;

const UNDO: i64 = 0;
const MODIFY: i64 = 1;
const LOCK: i64 = 2;
const SELECT: i64 = 3;
const SELECTED: i64 = 4;
const SIGNAL: i64 = 5;
const SIGNALLED: i64 = 6;
const DONE: i64 = 7;
/// Inhibited after the text's hooks: no lock, signal or `deactivate-mark'.
const INHIBITED: i64 = 8;

/// The before entry for a change of BEG..END prepared as PREPARED (its
/// read-only checks made, its modification hooks found), PRESERVE the
/// caller's position to relocate, the caller's registers CALLER.
pub(crate) fn before(cx: &mut Leaf<'_>, beg: i64, end: i64, preserve: Option<i64>, prepared: Prepared,
                     resume: Resume, caller: &[Value]) -> Answer<Entered> {
    let preserve = preserve.map_or(Value::NIL, fixnum);
    if !prepared.before {
        if !prepared.inhibited { cx.change_deactivates_mark(false)?; }
        return Ok(Entered::Done(preserve, Value::NIL));
    }
    let hooks = list(cx, &prepared.modification_hooks);
    let mut saved = vec![fixnum(if prepared.undoable { UNDO } else { MODIFY }), resume.code(), fixnum(beg), fixnum(end),
                         preserve, hooks, Value::NIL, Value::NIL, Value::NIL];
    saved.extend_from_slice(&[Value::NIL; hook_walk::WIDTH]);
    saved.extend_from_slice(caller);
    Ok(match before_run(cx, &mut saved)? {
        Some(step) => Entered::Called(step),
        None => Entered::Done(saved[PRESERVE], saved[OVERLAYS]),
    })
}

/// The before entry of an insertion at AT, prepared as PREPARED, when it
/// calls no Lisp: `before-change-functions' are twins only and nothing
/// else is due. Decided with nothing done, then done (the twins run, with
/// no activation and no binding, which nothing they read can tell): true;
/// false, with nothing done, for the general call. `deactivate-mark' is
/// the quiet insertion's own.
pub(crate) fn quiet_before(cx: &mut Leaf<'_>, prepared: &Prepared, at: i64) -> Answer<bool> {
    if !prepared.before { return Ok(true); }
    if prepared.others || prepared.inhibited || !cx.typing_variable_plain(Known::InhibitModificationHooks) {
        return Ok(false);
    }
    let hook = cx.known_symbol(Known::BeforeChangeFunctions);
    let Some(twins) = hook_walk::twins_of(cx, hook, prepared.hooks)? else { return Ok(false) };
    twins.run(cx, &[fixnum(at), fixnum(at)])
}

/// The before entry's phases from SAVED's on: a Lisp call to make, or None
/// once done, with PRESERVE and OVERLAYS in SAVED.
fn before_run(cx: &mut Leaf<'_>, saved: &mut Vec<Value>) -> Answer<Option<Step>> {
    loop {
        let step = match saved[PHASE].integer_value() {
            Some(UNDO) => {
                saved[PHASE] = fixnum(MODIFY);
                Some((cx.known_symbol(Known::UndoAutoUndoableChange), vec![]))
            }
            Some(MODIFY) => modify(cx, saved)?,
            Some(LOCK) => match lock(cx, saved)? {
                Lock::Call(call) => Some(call),
                Lock::Install => return super::insdel::install_half(cx, before_called, std::mem::take(saved)).map(Some),
                Lock::Next => None,
            },
            Some(SELECT) => select(cx, saved)?,
            Some(SIGNAL) => signal(cx, saved)?,
            Some(DONE) => {
                cx.change_deactivates_mark(false)?;
                return Ok(None);
            }
            _ => return Ok(None),
        };
        if let Some((f, args)) = step {
            return Ok(Some(Step::Call { f, args, then: before_called, saved: std::mem::take(saved) }));
        }
    }
}

/// A Lisp call of the before entry has returned VALUE.
fn before_called(cx: &mut Leaf<'_>, value: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    match saved[PHASE].integer_value() {
        // prepare_to_modify_buffer_1 stores the region C's way, unheard.
        Some(SELECTED) => {
            let selection = cx.known_symbol(Known::SavedRegionSelection);
            cx.store_variable(selection, value)?;
            saved[PHASE] = fixnum(SIGNAL);
        }
        Some(SIGNALLED) => {
            let (preserve, overlays) = cx.pair(value).unwrap_or((value, Value::NIL));
            if saved[PRESERVE] != Value::NIL { saved[PRESERVE] = preserve; }
            saved[OVERLAYS] = overlays;
            saved[PHASE] = fixnum(DONE);
        }
        _ => {}
    }
    match before_run(cx, &mut saved)? {
        Some(step) => Ok(step),
        None => {
            let mut resumed = vec![saved[PRESERVE], saved[OVERLAYS]];
            resumed.extend_from_slice(&saved[WIDTH..]);
            Resume::then(saved[RESUME])(cx, Value::NIL, &resumed)
        }
    }
}

/// verify_interval_modification's hooks: each function of each list with
/// the original BEG and END, PRESERVE held across them; then the early
/// return when modification hooks are now inhibited.
fn modify(cx: &mut Leaf<'_>, saved: &mut [Value]) -> Answer<Option<(Value, Vec<Value>)>> {
    loop {
        if let Some((f, rest)) = cx.pair(saved[FUNCTIONS]) {
            saved[FUNCTIONS] = rest;
            if saved[PRESERVE] != Value::NIL && saved[HELD] == Value::NIL {
                if let Some(at) = cx.hold_position(position(saved[PRESERVE])?)? { saved[HELD] = fixnum(at as i64); }
            }
            return Ok(Some((f, vec![saved[BEG], saved[END]])));
        }
        let Some((functions, rest)) = cx.pair(saved[HOOKS]) else { break };
        (saved[FUNCTIONS], saved[HOOKS]) = (functions, rest);
    }
    if let Some(at) = saved[HELD].integer_value() {
        saved[PRESERVE] = fixnum(cx.held_position(at as usize)?);
        saved[HELD] = Value::NIL;
        cx.release_hold()?;
    }
    saved[PHASE] = fixnum(if cx.change_inhibited()? { INHIBITED } else { LOCK });
    Ok(None)
}

enum Lock { Call((Value, Vec<Value>)), Install, Next }

/// lock_file before a visited file's first change, and Romacs's
/// warm-restart retry: the Lisp half's `romacs--change-lock' decides.
fn lock(cx: &mut Leaf<'_>, saved: &mut [Value]) -> Answer<Lock> {
    if !cx.change_lock_due()? {
        saved[PHASE] = fixnum(SELECT);
        return Ok(Lock::Next);
    }
    if super::insdel::half_missing(cx)? { return Ok(Lock::Install); }
    saved[PHASE] = fixnum(SELECT);
    Ok(Lock::Call((cx.known_symbol(Known::ChangeLock), vec![])))
}

/// select-active-regions: `region-extract-function' saves the region.
fn select(cx: &mut Leaf<'_>, saved: &mut [Value]) -> Answer<Option<(Value, Vec<Value>)>> {
    if !cx.selection_due()? {
        saved[PHASE] = fixnum(SIGNAL);
        return Ok(None);
    }
    saved[PHASE] = fixnum(SELECTED);
    let extract = cx.known_symbol(Known::RegionExtractFunction);
    let f = cx.variable_value(extract)?.unwrap_or(Value::NIL);
    Ok(Some((f, vec![Value::NIL])))
}

/// signal_before_change: here while each step is native. A first-change
/// hook to run, a hook member with no twin or an overlay's hooks go to
/// `romacs--signal-before-change' from where the walk stands; so does any
/// hook while `inhibit-modification-hooks' has a watcher, which hears its
/// binding.
fn signal(cx: &mut Leaf<'_>, saved: &mut [Value]) -> Answer<Option<(Value, Vec<Value>)>> {
    let (beg, end) = (saved[BEG], saved[END]);
    let first = cx.known_symbol(Known::FirstChangeHook);
    let first = cx.change_unmodified()? && cx.variable_value(first)?.unwrap_or(Value::NIL) != Value::NIL;
    let mut walk = [Value::NIL; hook_walk::WIDTH];
    let mut lisp = first;
    if !first {
        let watched = !cx.typing_variable_plain(Known::InhibitModificationHooks);
        let hook = cx.known_symbol(Known::BeforeChangeFunctions);
        if let Some(w) = hook_walk::start(cx, hook)? {
            walk = w;
            lisp = watched || hook_walk::next(cx, &mut walk, &[beg, end])?.is_some();
            if !lisp { walk = [Value::NIL; hook_walk::WIDTH]; }
        }
        lisp = lisp || (cx.has_overlays()? && !cx.overlay_change_hooks(position(beg)?, position(end)?)?.is_empty());
    }
    if !lisp {
        saved[PHASE] = fixnum(DONE);
        return Ok(None);
    }
    saved[PHASE] = fixnum(SIGNALLED);
    let mut args = vec![beg, end, saved[PRESERVE], flag(first), Value::NIL];
    args.extend_from_slice(&walk);
    Ok(Some((cx.known_symbol(Known::SignalBeforeChange), args)))
}

// ---------------------------------------------------------------------------
// signal_before_change's hooks, in their own activation.
//
// Arguments: (BEG END PRESERVE FIRST BOUND HOOK TAIL RESUME STATE): FIRST
// runs `first-change-hook' first; HOOK nil, the walk of
// `before-change-functions' done already; BOUND, `inhibit-modification-hooks'
// bound by the caller (`romacs--bound-change', for a watched binding).
// Registers:
//   [S-PHASE, S-BEG, S-END, S-PRESERVE, BEG-HOLD, END-HOLD, PRESERVE-HOLD,
//    RESET, ARGS-BEG, ARGS-END, S-OVERLAYS, PAIRS, S-FUNCTIONS, CURRENT, WALK..]
// PAIRS are the overlay hooks not yet started, S-FUNCTIONS the rest of the
// one running and CURRENT its overlay (`overlay_next' takes them after PAIRS).
const S_PHASE: usize = 0;
const S_BEG: usize = 1;
const BEG_HOLD: usize = 4;
const RESET: usize = 7;
const ARGS: usize = 8;
const S_OVERLAYS: usize = 10;
const PAIRS: usize = 11;
const S_WALK: usize = 14;
const S_WIDTH: usize = S_WALK + hook_walk::WIDTH;

const FIRST: i64 = 0;
const BEFORE: i64 = 1;
const OVERLAY: i64 = 2;
const SIGNAL_DONE: i64 = 3;

defsubr! { name = "romacs--signal-before-change", gnu = "insdel.c:2310", effect = Global,
fn signal_before_change(cx, beg: Value, end: Value, preserve: Value, first: Value, bound: Value; rest walk) -> Step {
    if walk.len() != hook_walk::WIDTH { return Err(Fault::Error("a hook walk of four registers".into())); }
    let mut args = vec![beg, end, preserve, first, bound];
    args.extend_from_slice(walk);
    if bound == Value::NIL && !bind_inhibition(cx)? {
        return bounce(cx, Known::SignalBeforeChange, args);
    }
    let mut saved = vec![Value::NIL; S_WIDTH];
    saved[S_PHASE] = fixnum(if first != Value::NIL { FIRST } else { BEFORE });
    saved[S_BEG..S_BEG + 3].copy_from_slice(&[beg, end, preserve]);
    if first == Value::NIL { saved[S_WALK..].copy_from_slice(walk); }
    let next = signal_run(cx, saved);
    unbound_if_done(cx, next)
}}

/// A body's step: a `Done' leaves no activation, so what the body bound for
/// one is unbound here (no Lisp has run since it was bound).
fn unbound_if_done(cx: &mut Leaf<'_>, next: Next) -> Next {
    if let Ok(Step::Done(_)) = next { cx.unbind_unused()?; }
    next
}

/// `inhibit-modification-hooks' bound to t for this activation: false when
/// a watcher hears it, for the Lisp `let' (`bounce').
fn bind_inhibition(cx: &mut Leaf<'_>) -> Answer<bool> {
    let inhibit = cx.known_symbol(Known::InhibitModificationHooks);
    cx.bind_for_step(inhibit, Value::TRUE)
}

/// Run the entry NAME again on ARGS, its BOUND argument set, inside the
/// Lisp half's `romacs--bound-change', whose `let' the watchers hear.
fn bounce(cx: &mut Leaf<'_>, name: Known, mut args: Vec<Value>) -> Next {
    if super::insdel::half_missing(cx)? {
        let mut saved = vec![fixnum(name as i64)];
        saved.extend(args);
        return super::insdel::install_half(cx, rebounce, saved);
    }
    let bound = if matches!(name, Known::SignalBeforeChange) { 4 } else { 6 };
    args[bound] = Value::TRUE;
    let mut call = vec![cx.known_symbol(name)];
    call.extend(args);
    Ok(Step::Call { f: cx.intern("romacs--bound-change"), args: call, then: super::returned, saved: vec![] })
}

fn rebounce(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let before = saved[0].integer_value() == Some(Known::SignalBeforeChange as i64);
    bounce(cx, if before { Known::SignalBeforeChange } else { Known::SignalAfterChange }, saved[1..].to_vec())
}

/// Hold the positions FROM.. of BEG, END and PRESERVE not held yet, as
/// PRESERVE_VALUE and PRESERVE_START_END make their markers before the
/// Lisp they are held across: PRESERVE first, as the undo list records them.
fn hold(cx: &mut Leaf<'_>, saved: &mut [Value], from: usize) -> Answer<()> {
    for i in [2, 0, 1].into_iter().filter(|&i| i >= from) {
        if saved[BEG_HOLD + i] != Value::NIL { continue; }
        if let Some(p) = saved[S_BEG + i].integer_value() && let Some(at) = cx.hold_position(p)? {
            saved[BEG_HOLD + i] = fixnum(at as i64);
        }
    }
    Ok(())
}

/// Position I (BEG, END, PRESERVE) where its hold has moved it, or as it was.
fn fetch(cx: &Leaf<'_>, saved: &[Value], i: usize) -> Answer<Value> {
    match saved[BEG_HOLD + i].integer_value() {
        Some(at) => Ok(fixnum(cx.held_position(at as usize)?)),
        None => Ok(saved[S_BEG + i]),
    }
}

fn signal_run(cx: &mut Leaf<'_>, mut saved: Vec<Value>) -> Next {
    loop {
        let call = match saved[S_PHASE].integer_value() {
            Some(FIRST) => first_change(cx, &mut saved)?,
            Some(BEFORE) => before_change(cx, &mut saved)?,
            Some(OVERLAY) => overlay_change(cx, &mut saved)?,
            _ => {
                let preserve = fetch(cx, &saved, 2)?;
                let overlays = saved[S_OVERLAYS];
                return Ok(Step::Done(if overlays == Value::NIL { preserve } else { cx.cons(preserve, overlays) }));
            }
        };
        if let Some((f, args)) = call {
            return Ok(Step::Call { f, args, then: signal_called, saved });
        }
    }
}

fn signal_called(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    if saved[S_PHASE].integer_value() != Some(OVERLAY) {
        hook_walk::past(cx, &mut saved[S_WALK..]);
    }
    signal_run(cx, saved)
}

/// `first-change-hook', run as `run-hooks' runs it; then a fresh walk of
/// `before-change-functions'.
fn first_change(cx: &mut Leaf<'_>, saved: &mut [Value]) -> Answer<Option<(Value, Vec<Value>)>> {
    if saved[S_WALK] == Value::NIL {
        let hook = cx.known_symbol(Known::FirstChangeHook);
        let Some(w) = hook_walk::start(cx, hook)? else {
            start_before(cx, saved)?;
            return Ok(None);
        };
        saved[S_WALK..].copy_from_slice(&w);
    }
    if let Some(f) = hook_walk::next(cx, &mut saved[S_WALK..], &[])? {
        hold(cx, saved, 0)?;
        return Ok(Some((f, vec![])));
    }
    start_before(cx, saved)?;
    Ok(None)
}

/// The walk of `before-change-functions' from its start.
fn start_before(cx: &mut Leaf<'_>, saved: &mut [Value]) -> Answer<()> {
    let hook = cx.known_symbol(Known::BeforeChangeFunctions);
    let w = hook_walk::start(cx, hook)?.unwrap_or([Value::NIL; hook_walk::WIDTH]);
    saved[S_WALK..].copy_from_slice(&w);
    saved[S_PHASE] = fixnum(BEFORE);
    Ok(())
}

/// `before-change-functions' with the held BEG and END, reset to nil
/// should a member escape (reset_var_on_error); then the overlay hooks
/// found where the change now is.
fn before_change(cx: &mut Leaf<'_>, saved: &mut [Value]) -> Answer<Option<(Value, Vec<Value>)>> {
    if saved[S_WALK] != Value::NIL {
        if saved[RESET] == Value::NIL {
            hold(cx, saved, 0)?;
            (saved[ARGS], saved[ARGS + 1]) = (fetch(cx, saved, 0)?, fetch(cx, saved, 1)?);
            saved[RESET] = fixnum(cx.hold_reset(saved[S_WALK]) as i64);
        }
        let args = [saved[ARGS], saved[ARGS + 1]];
        if let Some(f) = hook_walk::next(cx, &mut saved[S_WALK..], &args)? { return Ok(Some((f, args.to_vec()))); }
        if let Some(at) = saved[RESET].integer_value() { cx.disarm_reset(at as usize); }
    }
    saved[S_PHASE] = fixnum(OVERLAY);
    if cx.has_overlays()? {
        let (beg, end) = (fetch(cx, saved, 0)?, fetch(cx, saved, 1)?);
        let pairs: Vec<Value> = cx.overlay_change_hooks(position(beg)?, position(end)?)?.into_iter()
            .map(|(prop, ov)| cx.cons(prop, ov)).collect();
        saved[S_OVERLAYS] = list(cx, &pairs);
        (saved[PAIRS], saved[ARGS], saved[ARGS + 1]) = (saved[S_OVERLAYS], beg, end);
    }
    Ok(None)
}

/// report_overlay_modification before the change: OVERLAY nil BEG END.
fn overlay_change(cx: &mut Leaf<'_>, saved: &mut [Value]) -> Answer<Option<(Value, Vec<Value>)>> {
    match overlay_next(cx, saved, PAIRS)? {
        Some((f, overlay)) => {
            hold(cx, saved, 2)?;
            Ok(Some((f, vec![overlay, Value::NIL, saved[ARGS], saved[ARGS + 1]])))
        }
        None => {
            saved[S_PHASE] = fixnum(SIGNAL_DONE);
            Ok(None)
        }
    }
}

/// The next overlay hook function with its overlay, from the pairs at
/// SAVED[AT] ((PROP . OVERLAY) ..) not yet started and, after them, the
/// rest of the running PROP and its overlay: a pair runs when its turn
/// comes only if its overlay is still the current buffer's.
fn overlay_next(cx: &mut Leaf<'_>, saved: &mut [Value], at: usize) -> Answer<Option<(Value, Value)>> {
    let (functions, current) = (at + 1, at + 2);
    loop {
        if let Some((f, rest)) = cx.pair(saved[functions]) {
            saved[functions] = rest;
            return Ok(Some((f, saved[current])));
        }
        let Some((pair, rest)) = cx.pair(saved[at]) else { return Ok(None) };
        saved[at] = rest;
        let Some((prop, overlay)) = cx.pair(pair) else { continue };
        if cx.overlay_buffer(overlay)? == cx.current_buffer()? {
            (saved[functions], saved[current]) = (prop, overlay);
        }
    }
}

// ---------------------------------------------------------------------------
// After: signal_after_change.
//
// Registers, then the caller's own:
//   [A-PHASE, A-RESUME, A-BEG, A-END, LENGTH, BEHIND, IN-FRONT, A-OVERLAYS]
const A_PHASE: usize = 0;
const A_RESUME: usize = 1;
const A_BEG: usize = 2;
const A_WIDTH: usize = 8;

const DEFER: i64 = 0;
const DRAIN: i64 = 1;
const AFTER: i64 = 2;
const AFTER_DONE: i64 = 3;

/// The after entry for a change that left BEG..END in place of LENGTH
/// characters, BEHIND and IN-FRONT the insert hooks its insertion met and
/// OVERLAYS the hooks its before entry found, the caller's registers CALLER.
#[allow(clippy::too_many_arguments)]
pub(crate) fn after(cx: &mut Leaf<'_>, beg: i64, end: i64, length: i64, behind: Value, in_front: Value, overlays: Value,
                    resume: Resume, caller: &[Value]) -> Answer<Entered> {
    if cx.change_inhibited()? { return Ok(Entered::Done(Value::NIL, Value::NIL)); }
    let deferred = cx.after_change_deferred()?;
    // Nothing to run, decided before any register is built: `after_run'
    // would find no change pending and `after_signal' no Lisp.
    if !deferred && !cx.after_changes_pending()? && !after_has_lisp(cx, length == 0, behind, in_front, overlays)? {
        return Ok(Entered::Done(Value::NIL, Value::NIL));
    }
    let mut saved = cx.step_vec(&[fixnum(if deferred { DEFER } else { DRAIN }), resume.code(),
                                  fixnum(beg), fixnum(end), fixnum(length), behind, in_front, overlays]);
    saved.extend_from_slice(caller);
    let entered = match after_run(cx, &mut saved)? {
        Some(step) => Entered::Called(step),
        None => Entered::Done(Value::NIL, Value::NIL),
    };
    // Emptied when a Call took it; still ours when the hooks ran in place.
    cx.give_step_vec(saved);
    Ok(entered)
}

/// The after entry's phases from SAVED's on: a Lisp call to make, or None
/// once done.
fn after_run(cx: &mut Leaf<'_>, saved: &mut Vec<Value>) -> Answer<Option<Step>> {
    let call = match saved[A_PHASE].integer_value() {
        // The deferred-change queue is the Lisp half's.
        Some(DEFER) => {
            saved[A_PHASE] = fixnum(AFTER_DONE);
            Some((Known::DeferAfterChange, saved[A_BEG..A_BEG + 3].to_vec()))
        }
        Some(DRAIN) if cx.after_changes_pending()? => {
            saved[A_PHASE] = fixnum(AFTER);
            Some((Known::CombineAfterChangeExecute, vec![]))
        }
        Some(DRAIN | AFTER) => {
            saved[A_PHASE] = fixnum(AFTER_DONE);
            let Some(args) = after_signal(cx, saved)? else { return Ok(None) };
            // The primitive's last step: its own activation binds.
            if let Some(result) = Resume::returns(saved[A_RESUME], &saved[A_WIDTH..])
                && bind_inhibition(cx)? {
                let next = signalled_after(cx, &args, result);
                cx.give_step_vec(args);
                return next.map(Some);
            }
            Some((Known::SignalAfterChange, args))
        }
        _ => None,
    };
    let Some((name, args)) = call else { return Ok(None) };
    if !matches!(name, Known::SignalAfterChange) && super::insdel::half_missing(cx)? {
        saved[A_PHASE] = fixnum(if matches!(name, Known::DeferAfterChange) { DEFER } else { DRAIN });
        return super::insdel::install_half(cx, after_called, std::mem::take(saved)).map(Some);
    }
    Ok(Some(Step::Call { f: cx.known_symbol(name), args, then: after_called, saved: std::mem::take(saved) }))
}

/// signal_after_change's arguments when it has Lisp to run: the hooks,
/// the overlays' or, after an insertion, the text's insert hooks.
fn after_signal(cx: &mut Leaf<'_>, saved: &[Value]) -> Answer<Option<Vec<Value>>> {
    let (behind, in_front, overlays) = (saved[A_BEG + 3], saved[A_BEG + 4], saved[A_BEG + 5]);
    if !after_has_lisp(cx, saved[A_BEG + 2] == fixnum(0), behind, in_front, overlays)? {
        return Ok(None);
    }
    let mut args = cx.step_vec(&saved[A_BEG..A_BEG + 6]);
    args.push(Value::NIL);
    Ok(Some(args))
}

/// Whether signal_after_change has Lisp to run: `after-change-functions',
/// the OVERLAYS' hooks or, after an INSERTION, the text's BEHIND and
/// IN-FRONT insert hooks.
fn after_has_lisp(cx: &mut Leaf<'_>, insertion: bool, behind: Value, in_front: Value, overlays: Value) -> Answer<bool> {
    let hook = cx.known_symbol(Known::AfterChangeFunctions);
    Ok(cx.variable_value(hook)?.unwrap_or(Value::NIL) != Value::NIL || overlays != Value::NIL
        || (insertion && (behind != Value::NIL || in_front != Value::NIL)))
}

fn after_called(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    match after_run(cx, &mut saved)? {
        Some(step) => Ok(step),
        None => Resume::then(saved[A_RESUME])(cx, Value::NIL, &saved[A_WIDTH..]),
    }
}

// ---------------------------------------------------------------------------
// signal_after_change's hooks, in their own activation.
//
// Arguments: (BEG END LENGTH BEHIND IN-FRONT OVERLAYS BOUND). Registers:
//   [T-PHASE, T-BEG, T-END, T-LENGTH, T-BEHIND, T-IN-FRONT, T-RESET,
//    T-PAIRS, T-FUNCTIONS, T-CURRENT, WALK.., RESULT]
// RESULT is the value the activation returns once the hooks have run.
const T_PHASE: usize = 0;
const T_BEG: usize = 1;
const T_RESET: usize = 6;
const T_PAIRS: usize = 7;
const T_FUNCTIONS: usize = 8;
const T_WALK: usize = 10;
const T_RESULT: usize = T_WALK + hook_walk::WIDTH;
const T_WIDTH: usize = T_RESULT + 1;

const T_HOOK: i64 = 0;
const T_OVERLAY: i64 = 1;
const T_BEHIND: i64 = 2;
const T_IN_FRONT: i64 = 3;
const T_DONE: i64 = 4;

defsubr! { name = "romacs--signal-after-change", gnu = "insdel.c:2381", effect = Global,
fn signal_after_change(cx, beg: Value, end: Value, length: Value, behind: Value, in_front: Value, overlays: Value, bound: Value) -> Step {
    if bound == Value::NIL && !bind_inhibition(cx)? {
        return bounce(cx, Known::SignalAfterChange, vec![beg, end, length, behind, in_front, overlays, bound]);
    }
    signalled_after(cx, &[beg, end, length, behind, in_front, overlays], Value::NIL)
}}

/// signal_after_change's hooks with ARGS (BEG END LENGTH BEHIND IN-FRONT
/// OVERLAYS), `inhibit-modification-hooks' bound for this activation,
/// which then returns RESULT.
fn signalled_after(cx: &mut Leaf<'_>, args: &[Value], result: Value) -> Next {
    let mut saved = cx.step_vec(&[Value::NIL; T_WIDTH]);
    saved[T_PHASE] = fixnum(T_HOOK);
    saved[T_BEG..T_BEG + 5].copy_from_slice(&args[..5]);
    (saved[T_PAIRS], saved[T_RESULT]) = (args[5], result);
    let hook = cx.known_symbol(Known::AfterChangeFunctions);
    if let Some(w) = hook_walk::start(cx, hook)? {
        saved[T_WALK..T_RESULT].copy_from_slice(&w);
        saved[T_RESET] = fixnum(cx.hold_reset(hook) as i64);
    }
    let next = after_hooks(cx, saved);
    unbound_if_done(cx, next)
}

fn after_hooks(cx: &mut Leaf<'_>, mut saved: Vec<Value>) -> Next {
    loop {
        let phase = saved[T_PHASE].integer_value();
        let call = match phase {
            Some(T_HOOK) => after_change(cx, &mut saved)?,
            Some(T_OVERLAY) => overlay_next(cx, &mut saved, T_PAIRS)?.map(|(f, overlay)| {
                (f, vec![overlay, Value::TRUE, saved[T_BEG], saved[T_BEG + 1], saved[T_BEG + 2]])
            }),
            Some(T_BEHIND) | Some(T_IN_FRONT) => insert_hook(cx, &mut saved),
            _ => {
                let result = saved[T_RESULT];
                cx.give_step_vec(saved);
                return Ok(Step::Done(result));
            }
        };
        match call {
            Some((f, args)) => return Ok(Step::Call { f, args, then: hooks_called, saved }),
            None if phase == Some(T_OVERLAY) => {
                // report_interval_modification runs only after an insertion.
                let insertion = saved[T_BEG + 2] == fixnum(0);
                saved[T_PHASE] = fixnum(if insertion { T_BEHIND } else { T_DONE });
                saved[T_FUNCTIONS] = saved[T_BEG + 3];
            }
            None => {}
        }
    }
}

fn hooks_called(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let mut saved = cx.step_vec(saved);
    if saved[T_PHASE].integer_value() == Some(T_HOOK) {
        hook_walk::past(cx, &mut saved[T_WALK..T_RESULT]);
    }
    after_hooks(cx, saved)
}

/// `after-change-functions' with BEG END LENGTH, reset to nil should a
/// member escape.
fn after_change(cx: &mut Leaf<'_>, saved: &mut [Value]) -> Answer<Option<(Value, Vec<Value>)>> {
    if saved[T_WALK] != Value::NIL {
        let args = [saved[T_BEG], saved[T_BEG + 1], saved[T_BEG + 2]];
        if let Some(f) = hook_walk::next(cx, &mut saved[T_WALK..T_RESULT], &args)? { return Ok(Some((f, cx.step_vec(&args)))); }
        if let Some(at) = saved[T_RESET].integer_value() { cx.disarm_reset(at as usize); }
    }
    saved[T_PHASE] = fixnum(T_OVERLAY);
    Ok(None)
}

/// report_interval_modification: the insert-behind hooks, then the
/// insert-in-front hooks unless they are the same list, with BEG END.
fn insert_hook(cx: &mut Leaf<'_>, saved: &mut [Value]) -> Option<(Value, Vec<Value>)> {
    loop {
        if let Some((f, rest)) = cx.pair(saved[T_FUNCTIONS]) {
            saved[T_FUNCTIONS] = rest;
            return Some((f, vec![saved[T_BEG], saved[T_BEG + 1]]));
        }
        if saved[T_PHASE].integer_value() == Some(T_IN_FRONT) {
            saved[T_PHASE] = fixnum(T_DONE);
            return None;
        }
        saved[T_PHASE] = fixnum(T_IN_FRONT);
        let (behind, in_front) = (saved[T_BEG + 3], saved[T_BEG + 4]);
        saved[T_FUNCTIONS] = if in_front == behind { Value::NIL } else { in_front };
    }
}

//! keyboard.c `read_char`'s wait for the host keyboard and the GUI's idle
//! pass, as one round of checks in Rust: background callbacks, special
//! events, process output, isolate messages, page events, timers, auto-save and idle
//! collection. Each check is a read here first; Lisp runs only for the work
//! it finds (a callback, an event's binding, output, a ripe timer, a save).
//! The round never blocks: it answers when the next thing is due, and its
//! caller waits (the host's wait, `event`, or the GUI loop).
//!
//! The policy users change stays Lisp-visible: `auto-save-interval`,
//! `auto-save-timeout`, `romacs-gc-idle-delay`, `romacs-gc-idle-factor` are
//! read on every round, and `do-auto-save` runs through `romacs--auto-save`.
use super::{Args, Done, M, Known, bound, escape, fboundp_at, put, var};
use crate::brand::Gc;
use crate::gc::RootFrame;
use crate::prim::{Catches, Guard, Leaf};
use crate::threaded::{self, Guarded};
use crate::{Value, Vm};
use std::time::Duration;

/// What the round's checks before the timers ran.
#[derive(Clone, Copy)]
struct Output {
    /// Background callbacks, special events, process output or isolate
    /// messages ran.
    dispatched: bool,
}

/// The slots of a round's frame: the last call's value, and the event read.
const VALUE: usize = 0;
const EVENT: usize = 1;

fn frame(vm: &mut Vm) -> RootFrame {
    vm.root_frame(&[Value::NIL; 2])
}

/// NAME called with no arguments, its value in OWN's `VALUE`: with QUIET,
/// `inhibit-quit` bound to t around it, as `read_char`'s wait runs its Lisp
/// (a C-g typed meanwhile is the read's key, keyboard.c
/// `quit_throw_to_read_char`, not a `quit` through the read's caller).
fn call_quiet<'b>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, own: &RootFrame, name: Known, quiet: bool) -> Done<()> {
    super::non_command_scope(m, gc, |m, gc| {
        if !quiet { return call_into(m, gc, own, name, (), |_, ()| Args::none()); }
        let values = m.leaf((), |vm, ()| vm.root_frame(&[Value::TRUE]));
        bound(m, gc, &["inhibit-quit"], values, |m, gc| call_into(m, gc, own, name, (), |_, ()| Args::none()))
    })
}

/// NAME called on what ARGS gives, its value in OWN's `VALUE`.
fn call_into<'b, A: crate::brand::Plain>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, own: &RootFrame, name: Known, a: A,
    args: impl FnOnce(&mut Vm, A) -> Args + Copy + 'static) -> Done<()> {
    let frame = m.leaf(a, move |vm, a| {
        let Args { values: [first, second], count } = args(vm, a);
        let call = [vm.known_symbol(name), first, second];
        vm.root_frame(&call[..=count])
    });
    super::call_to(m, gc, frame, Some((own, VALUE)))
}

/// Whether OWN's last call answered non-nil.
fn answered(m: &mut M<'_, '_>, own: &RootFrame) -> bool {
    m.leaf(own, |vm, own| vm.rooted(own, VALUE) != Value::NIL)
}

/// The checks before the timers, in `read_char`'s order; each enters Lisp
/// only for work it finds. READ is `read_char`'s own wait, which reports a
/// special event's error and runs background callbacks; the GUI's pass
/// reports the error as the command loop does (`romacs--file-notify-idle`).
/// PROCESSES: whether process output is read here.
fn dispatch<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, own: &RootFrame, read: bool, processes: bool) -> Done<Output> {
    let mut dispatched = false;
    if read && m.leaf((), background_due) {
        call_quiet(m, gc.by_ref(), own, Known::RomacsProcessDispatchReady, read)?;
        dispatched = true;
    }
    let notify = if read { Known::RomacsFileNotifyDispatch } else { Known::RomacsFileNotifyIdle };
    if m.leaf(read, move |vm, _| {
        if vm.file_watch_pending() {
            let _ = Leaf::new(vm).file_watch_drain_to_special();
        }
        (var(vm, Known::RomacsSpecialEvents) != Value::NIL || var(vm, Known::RomacsInotifyWatchList) != Value::NIL)
            && fboundp_at(vm, notify)
    }) {
        call_quiet(m, gc.by_ref(), own, notify, read)?;
        dispatched |= answered(m, own);
    }
    if processes && m.leaf((), |vm, ()| has_processes(vm) && fboundp_at(vm, Known::RomacsProcessIdle)) {
        call_quiet(m, gc.by_ref(), own, Known::RomacsProcessIdle, read)?;
        dispatched |= answered(m, own);
    }
    if m.leaf((), |vm, ()| (var(vm, Known::RomacsIsolates) != Value::NIL || var(vm, Known::RomacsIsolateWaiting) != Value::NIL)
        && fboundp_at(vm, Known::RomacsIsolateIdle)) {
        call_quiet(m, gc.by_ref(), own, Known::RomacsIsolateIdle, read)?;
        dispatched |= answered(m, own);
    }
    // Page events (browser_host.rs): one atomic load when none wait.
    if m.leaf((), |vm, ()| vm.browser_events_pending() && fboundp_at(vm, Known::RomacsBrowserDispatch)) {
        call_quiet(m, gc.by_ref(), own, Known::RomacsBrowserDispatch, read)?;
        dispatched |= answered(m, own);
    }
    Ok(Output { dispatched })
}

/// Whether any process exists, as a non-empty `process-list` says.
fn has_processes(vm: &mut Vm) -> bool {
    let slot = vm.known_slot(Known::ProcessAlist);
    !matches!(vm.var(slot), Value::NIL | Value::UNBOUND)
}

/// Completed background commands' callbacks run while the command loop
/// waits for a command's keys outside any minibuffer read
/// (`lisp/vm/process.el` runs them between commands only).
fn background_due(vm: &mut Vm, (): ()) -> bool {
    // The native flag first: the variables only once a command completed.
    vm.background_processes_ready()
        && var(vm, Known::RomacsReadingCommandKeys) != Value::NIL
        && var(vm, Known::RomacsMinibufLevel).integer_value().unwrap_or(0) == 0
        && fboundp_at(vm, Known::RomacsProcessDispatchReady)
}

/// `read_char`'s requeued events or the host's pending input (including a pending quit).
fn input_waits(vm: &mut Vm) -> bool {
    super::read_char::unread_p(vm) || Leaf::new(vm).host_input_pending()
}

/// The current idle time in seconds, while the command loop idles.
fn idle_seconds(vm: &Vm) -> Option<f64> {
    vm.idle_since.map(|since| since.elapsed().as_secs_f64())
}

/// VALUE, a number, as float seconds; None for anything else.
#[expect(clippy::cast_precision_loss, reason = "seconds as Lisp compares them")]
fn seconds(vm: &mut Vm, value: Value) -> Option<f64> {
    if let Some(n) = value.integer_value() { return Some(n as f64); }
    let cx = Leaf::new(vm);
    if cx.is_float(value) { cx.float_value(value).ok() } else { None }
}

/// A variable holding a number, as float seconds.
fn number(vm: &mut Vm, name: Known) -> Option<f64> {
    let value = var(vm, name);
    seconds(vm, value)
}

/// The input events read, and their count at the last auto-save: no
/// auto-save is due unless the first is past the second.
fn save_counts(vm: &mut Vm) -> (i64, i64) {
    let events = var(vm, Known::NumNonmacroInputEvents).integer_value().unwrap_or(0);
    (events, var(vm, Known::RomacsLastAutoSave).integer_value().unwrap_or(0))
}

/// keyboard.c `read_char`'s auto-save by event count: more than
/// `auto-save-interval` input events, and at least 20, since the last.
fn auto_save_due(vm: &mut Vm) -> bool {
    let (events, last) = save_counts(vm);
    events > last && auto_save_due_at(vm, events, last)
}
fn auto_save_due_at(vm: &mut Vm, events: i64, last: i64) -> bool {
    let interval = var(vm, Known::AutoSaveInterval).integer_value().unwrap_or(0);
    interval > 0 && events - last > interval.max(20)
}

/// keyboard.c `read_char`'s idle auto-save delay: `auto-save-timeout`
/// seconds, slowed logarithmically by the size of the last buffer read
/// outside the minibuffer (four quarters up to about 50k), or None when
/// there is nothing new to save.
fn auto_save_delay(vm: &mut Vm) -> Done<Option<f64>> {
    let (events, last) = save_counts(vm);
    auto_save_delay_at(vm, events, last)
}
fn auto_save_delay_at(vm: &mut Vm, events: i64, last: i64) -> Done<Option<f64>> {
    let timeout = var(vm, Known::AutoSaveTimeout).integer_value().filter(|&t| t > 0);
    let Some(timeout) = timeout else { return Ok(None) };
    if var(vm, Known::Noninteractive) != Value::NIL || var(vm, Known::ExecutingKbdMacro) != Value::NIL || events <= last {
        return Ok(None);
    }
    // The size of the last buffer outside the minibuffer, which only this
    // delay reads: noted when the delay is asked for.
    let minibuffer = Leaf::new(vm).windows().window_minibuffer_p(Value::NIL).map_err(|fault| super::signal(vm, fault))?;
    if minibuffer == Value::NIL {
        let shape = Leaf::new(vm).buffer_shape().map_err(|fault| super::signal(vm, fault))?;
        put(vm, Known::RomacsLastNonMinibufferSize, Value::integer(shape.z - 1).unwrap_or(Value::NIL))?;
    }
    let mut size = 1 + (var(vm, Known::RomacsLastNonMinibufferSize).integer_value().unwrap_or(0) >> 8);
    let mut level = 0;
    while size > 64 {
        level += 1;
        size -= size >> 2;
    }
    #[expect(clippy::cast_precision_loss, reason = "seconds, as keyboard.el's integer division gave them")]
    Ok(Some(((level.max(4) * timeout) / 4) as f64))
}

/// When the command loop should collect while idle: once idle for
/// `romacs-gc-idle-delay` seconds with no input pending, and more than
/// 1/`romacs-gc-idle-factor` of the way to an automatic collection. `IN_LISP`,
/// a wait inside Lisp, counts only the objects allocated (all a collection
/// there reclaims). IDLE: the seconds idle, None when not idle. Some(0.0)
/// to collect now, Some(seconds) until then.
fn collect_due(vm: &mut Vm, in_lisp: bool) -> Option<f64> {
    // The heap's arithmetic first: the clock, the delay and the input polls
    // only once it is enough.
    let factor = var(vm, Known::RomacsGcIdleFactor).integer_value().filter(|&f| f >= 0)?;
    #[expect(clippy::cast_precision_loss, reason = "a small factor")]
    if !vm.collection_share_over(factor as f64, in_lisp) { return None; }
    let idle = idle_seconds(vm)?;
    let delay = number(vm, Known::RomacsGcIdleDelay)?;
    (!input_waits(vm)).then_some((delay - idle).max(0.0))
}

/// How a `timers` pass runs: the host's outer idle round (`IdleRound`, which
/// starts idleness, reaches a safe point and lets a parking host run each
/// ripe timer as its own turn), or a `read_char` wait (`ReadWait`, which
/// runs ripe timers directly with `inhibit-quit` bound because the host's
/// outer loop is not running).
#[derive(Clone, Copy, PartialEq, Eq)]
enum TimerPass {
    IdleRound,
    ReadWait,
}

/// One `timer_check` pass, Lisp entered only for a ripe timer (the pass,
/// `romacs--timer-check`): whether a timer ran, and the seconds until the
/// next is due. In `IdleRound`, idleness starts first
/// (`internal-timer-start-idle` called only when redefined or advised), a
/// safe point is reached when one has work to do, and a parking host defers
/// ripe timers to `Vm::run_timer_turn`. In `ReadWait`, ripe timers run
/// directly with `inhibit-quit` bound.
fn timers<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, own: &RootFrame, pass: TimerPass) -> Done<(bool, Option<f64>)> {
    if pass == TimerPass::IdleRound {
        start_idle(m, gc.by_ref(), own)?;
        if m.leaf((), |vm, ()| safepoint_due(vm)) {
            call_into(m, gc.by_ref(), own, Known::RomacsSafepoint, (), |_, ()| Args::none())?;
        }
    }
    let due = m.leaf((), |vm, ()| vm.next_timer_deadline().map(|due| due.map(|left| left.as_secs_f64())).map_err(|error| escape(vm, error)))?;
    // In the outer idle round, a host that parks turns runs each ripe timer as
    // a turn of its own (`Vm::run_timer_turn`): the pass only answers when the
    // next is due. Inside `read_char`'s wait (`ReadWait`), the outer loop is
    // not running, so ripe timers run here instead of spinning at 0.0.
    if pass == TimerPass::IdleRound && m.leaf((), |vm, ()| vm.host_parks()) {
        return Ok((false, due.map(|left| left.max(0.0))));
    }
    match due {
        Some(left) if left <= 0.0 => {
            call_quiet(m, gc, own, Known::RomacsTimerCheck, pass == TimerPass::ReadWait)?;
            Ok((true, m.leaf(own, |vm, own| seconds(vm, vm.rooted(own, VALUE)))))
        }
        due => Ok((false, due)),
    }
}

/// keyboard.c `timer_start_idle`: unless already idle, Emacs is idle from
/// now on and its idle timers rearmed; a redefined or advised
/// `internal-timer-start-idle` is called to do that.
fn start_idle<'b>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, own: &RootFrame) -> Done<()> {
    let redefined = m.leaf((), |vm, ()| {
        crate::prim::prims::timer::start_idle(&mut Leaf::new(vm)).map(|f| f.is_some()).map_err(|fault| super::signal(vm, fault))
    })?;
    if redefined { call_into(m, gc, own, Known::InternalTimerStartIdle, (), |_, ()| Args::none())?; }
    Ok(())
}

/// Whether a safe point has work: a collection due, a collection's
/// aftermath (finalizers, `post-gc-hook`), a quit or an interrupt, or an
/// inspection.
fn safepoint_due(vm: &Vm) -> bool {
    vm.collection_due() || vm.aftermath_flagged() || vm.process_safepoint_pending() || vm.quit_poll_due()
        || crate::host::inspect_pending()
}

/// What the GUI's idle pass did (crates/romacs-vm-gui `timers::idle`).
#[derive(Clone, Copy)]
pub(super) struct Pass {
    pub(super) ran: bool,
    pub(super) message: bool,
    pub(super) delay: Option<f64>,
    pub(super) collect: bool,
}

/// The GUI's idle pass, `read_char`'s checks before it blocks for a key with
/// no time limit: the dispatches, then the idle form of the timer pass
/// (`romacs--timer-check-idle`), then with `AUTO_SAVE` the idle auto-save,
/// then, on a pass where none of those ran and no message waits to be
/// shown, whether to collect.
pub(super) fn pass<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, auto_save: bool) -> Done<Pass> {
    let own = m.leaf((), |vm, ()| frame(vm));
    let outcome = pass_in(m, gc.by_ref(), &own, auto_save);
    m.leaf(own, Vm::drop_frame);
    outcome
}

fn pass_in<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, own: &RootFrame, auto_save: bool) -> Done<Pass> {
    let output = dispatch(m, gc.by_ref(), own, false, true)?;
    let (timers_ran, timer_delay) = timers(m, gc.by_ref(), own, TimerPass::IdleRound)?;
    let mut saved = false;
    let mut save_delay = None;
    if auto_save && m.leaf((), |vm, ()| fboundp_at(vm, Known::RomacsAutoSave)) {
        match m.leaf((), |vm, ()| idle_save_due(vm))? {
            Some(left) if left > 0.0 => save_delay = Some(left),
            Some(_) => {
                call_into(m, gc.by_ref(), own, Known::RomacsAutoSave, (), |_, ()| Args::none())?;
                saved = true;
            }
            None => {}
        }
    }
    let ran = output.dispatched || timers_ran || saved;
    let (message, collect) = m.leaf(ran, |vm, ran| {
        let shown = var(vm, Known::RomacsEchoShown);
        let (noninteractive, echo) = (vm.known_slot(Known::Noninteractive), vm.known_slot(Known::EchoAreaMessage));
        let message = vm.current_message_at(noninteractive, echo).unwrap_or(Value::NIL) != shown;
        let collect = if ran || message { None } else { collect_due(vm, false) };
        (message, collect)
    });
    let delay = [save_delay, timer_delay, collect.filter(|&left| left > 0.0)].into_iter().flatten().reduce(f64::min);
    Ok(Pass { ran, message, delay, collect: collect == Some(0.0) })
}

/// `read_char`'s auto-saves before a command's first key, for a host that
/// waits for that key itself: by event count at once, else once the idle
/// delay has passed. Some(0.0) to save now, Some(seconds) until it is due,
/// None when none is.
fn idle_save_due(vm: &mut Vm) -> Done<Option<f64>> {
    // Nothing new since the last save, the common case, first; the input
    // polls last.
    let (events, last) = save_counts(vm);
    if events <= last { return Ok(None); }
    let delay = if auto_save_due_at(vm, events, last) { None } else {
        let Some(delay) = auto_save_delay_at(vm, events, last)? else { return Ok(None) };
        Some(delay)
    };
    if input_waits(vm) { return Ok(None); }
    Ok(match delay {
        None => Some(0.0),
        Some(delay) => idle_seconds(vm).map(|idle| (delay - idle).max(0.0)),
    })
}

/// `read_char`'s host source: its auto-saves for a command's keys (after
/// `auto-save-interval` events, and while idle), then the host wait for at
/// most SECONDS, a pointer's host event made a mouse event. An event a timer
/// or filter queued in `unread-command-events` meanwhile is the wait's own
/// input, read as the keyboard's (`kbd_buffer_get_event`), unless the wait
/// was `read_char`'s auto-save `sit_for`, which leaves it requeued. Its
/// answer in the activation AT's result: (EVENT RECORDED QUIT), RECORDED
/// when it was queued as (no-record . EVENT) and QUIT when it is the quit
/// character from the keyboard; nil when the wait ended with none.
pub(super) fn host_input<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, at: usize, seconds: Option<f64>) -> Done<()> {
    let own = m.leaf((), |vm, ()| frame(vm));
    let outcome = host_input_in(m, gc.by_ref(), at, &own, seconds);
    m.leaf(own, Vm::drop_frame);
    outcome
}

fn host_input_in<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, at: usize, own: &RootFrame, seconds: Option<f64>) -> Done<()> {
    let reading = m.leaf((), |vm, ()| var(vm, Known::RomacsReadingCommandKeys) != Value::NIL);
    if reading && m.leaf((), |vm, ()| auto_save_due(vm) && !input_waits(vm) && fboundp_at(vm, Known::RomacsAutoSave)) {
        call_into(m, gc.by_ref(), own, Known::RomacsAutoSave, (), |_, ()| Args::none())?;
    }
    let sit = if reading && seconds.is_none() { m.leaf((), |vm, ()| auto_save_delay(vm))? } else { None };
    pointer_input(m, gc.by_ref(), own, seconds, sit)?;
    super::step(m, gc, at, (at, own, sit.is_some()), |vm, (at, own, sit)| {
        let mut event = vm.rooted(own, EVENT);
        let quit = event.integer_value() == Some(7);
        let mut recorded = false;
        if event == Value::NIL && !sit
            && let unread = var(vm, Known::UnreadCommandEvents)
            && let Some((head, rest)) = Leaf::new(vm).pair(unread) {
            event = head;
            if let Some((tag, inner)) = Leaf::new(vm).pair(event) {
                if tag == Value::TRUE {
                    event = inner;
                } else if tag == vm.known_symbol(Known::NoRecord) {
                    event = inner;
                    recorded = true;
                }
            }
            vm.set_rooted(own, EVENT, event);
            super::store(vm, at, Known::UnreadCommandEvents, rest)?;
        }
        let event = vm.rooted(own, EVENT);
        vm.reads.act(at).result = if event == Value::NIL {
            Value::NIL
        } else {
            vm.list_value(&[event, if recorded { Value::TRUE } else { Value::NIL }, if quit { Value::TRUE } else { Value::NIL }])
        };
        Ok(())
    })
}

/// The host wait's event in OWN's `EVENT`, a pointer's host event made a
/// mouse event (`romacs--pointer-event`); one outside every window is no
/// input, and the wait goes on for what is left of SECONDS.
fn pointer_input<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, own: &RootFrame, seconds: Option<f64>, sit: Option<f64>) -> Done<()> {
    // Under a host that parks turns, a read that waits is a fallback block:
    // a timed one is `sit-for''s (`read-event' with SECONDS).
    m.leaf(seconds, |vm, seconds| if seconds.is_none_or(|seconds| seconds > 0.0) && !input_waits(vm) {
        vm.count_turn_block(if seconds.is_some() { "read-timed" } else { "read" });
    });
    let end = seconds.map(|seconds| crate::host::monotonic() + duration(seconds));
    loop {
        let left = end.map(|end| end.saturating_duration_since(crate::host::monotonic()).as_secs_f64());
        host_char(m, gc.by_ref(), own, left, sit)?;
        let pointer = m.leaf(own, |vm, own| {
            let event = vm.rooted(own, EVENT);
            let pointer = Leaf::new(vm).pair(event).is_some_and(|(head, _)| head == vm.known_symbol(Known::RomacsPointer));
            // A key ends a run of clicks or turns (button_down_time = 0).
            if !pointer && event != Value::NIL && var(vm, Known::RomacsPointerLast) != Value::NIL {
                put(vm, Known::RomacsPointerLast, Value::NIL)?;
            }
            Ok(pointer)
        })?;
        if !pointer { return Ok(()); }
        call_into(m, gc.by_ref(), own, Known::RomacsPointerEvent, own, |vm, own| Args::one(vm.rooted(own, EVENT)))?;
        let event = m.leaf(own, |vm, own| {
            let event = vm.rooted(own, VALUE);
            vm.set_rooted(own, EVENT, event);
            event != Value::NIL
        });
        if event { return Ok(()); }
    }
}

fn duration(seconds: f64) -> Duration {
    Duration::try_from_secs_f64(seconds.clamp(0.0, 1e9)).unwrap_or(Duration::ZERO)
}

/// keyboard.c `kbd_buffer_get_event`'s wait for the host keyboard: the next
/// host event in OWN's `EVENT`, running timers as they fall due, or nil once
/// SECONDS pass or a timer queues input. Without SECONDS Emacs is idle
/// meanwhile, so idle timers run too, and it collects garbage as the
/// host's idle pass does, once what it ran is on screen. After `AUTO_SAVE`
/// idle seconds with no input, it auto-saves once and waits on. A VM
/// without the process prelude runs no timers.
fn host_char<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, own: &RootFrame, seconds: Option<f64>, auto_save: Option<f64>) -> Done<()> {
    let timers = m.leaf(own, |vm, own| {
        vm.set_rooted(own, EVENT, Value::NIL);
        fboundp_at(vm, Known::RomacsTimerRun)
    });
    let idle = timers && seconds.is_none();
    if idle { start_idle(m, gc.by_ref(), own)?; }
    let outcome = wait(m, gc, own, seconds, auto_save, timers);
    // keyboard.c `timer_stop_idle`, however the wait ended.
    if idle { m.leaf((), |vm, ()| Leaf::new(vm).set_idle_since(None)); }
    outcome
}

fn timers_pass<'b>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, own: &RootFrame) -> Done<()> {
    timers(m, gc, own, TimerPass::ReadWait).map(|_| ())
}

/// The rounds of `host_char`, `inhibit-quit` bound to t.
fn wait<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, own: &RootFrame, seconds: Option<f64>, auto_save: Option<f64>, timers: bool) -> Done<()> {
    let start = crate::host::monotonic();
    let end = seconds.map(|seconds| start + duration(seconds));
    let mut save_at = auto_save.map(|seconds| start + duration(seconds));
    // The timers' run count when the host last redisplayed for this wait.
    let mut shown: Option<i64> = None;
    let mut collect_ok = true;
    loop {
        // Each round, as wait_reading_process_output's: completed background
        // commands' callbacks, special events, the processes' ready output,
        // the workers' messages, then one timer_check pass, which runs each
        // ripe timer at most once.
        let output = dispatch(m, gc.by_ref(), own, true, timers)?;
        if timers { timers_pass(m, gc.by_ref(), own)?; }
        if let Some(at) = save_at
            && crate::host::monotonic() >= at
            && !m.leaf((), |vm, ()| input_waits(vm)) {
            save_at = None;
            shown = None;
            call_quiet(m, gc.by_ref(), own, Known::RomacsAutoSave, true)?;
        }
        let now = crate::host::monotonic();
        let left = end.map(|end| end.saturating_duration_since(now));
        if m.leaf((), |vm, ()| super::read_char::unread_p(vm)) || left.is_some_and(|left| left.is_zero()) {
            return Ok(());
        }
        // Requeued input and the time limit come first, then the deadline,
        // from the timers as they are now: one a callback or timer added and
        // ripe already gives 0 and another round, so a timer that keeps
        // rescheduling itself never starves the keyboard or the limit.
        let (ran, delay, collect) = m.leaf((timers, end.is_none() && collect_ok), |vm, (timers, may_collect)| {
            let ran = if timers { var(vm, Known::RomacsTimersRun).integer_value().unwrap_or(0) } else { 0 };
            // A status change reaped after this round's dispatch, by a
            // timer's process wait or the dispatch's own select, wakes
            // nothing once its child is reaped: the next round, which
            // reports it, comes at once, as GNU's status_notify follows
            // timer_check in the same round.
            let status = timers && has_processes(vm) && Leaf::new(vm).process_ticks_pending();
            let mut delay = if status { Some(0.0) } else if timers { vm.next_timer_deadline().ok().flatten().map(|d| d.as_secs_f64()) } else { None };
            // A child with no pidfd (macOS) whose output ended wakes nothing
            // as it exits: the next round asks after it in 100ms.
            if timers && has_processes(vm) && Leaf::new(vm).process_exit_unwatched() {
                delay = Some(delay.map_or(0.1, |d| d.min(0.1)));
            }
            let collect = if may_collect { collect_due(vm, true) } else { None };
            (ran, delay, collect)
        });
        let current = shown == Some(ran) && !output.dispatched;
        let mut delay = delay;
        if let Some(at) = save_at {
            let to_save = at.saturating_duration_since(now).as_secs_f64();
            delay = Some(delay.map_or(to_save, |delay| delay.min(to_save)));
        }
        match collect {
            Some(left) if left > 0.0 => delay = Some(delay.map_or(left, |delay| delay.min(left))),
            Some(_) if !current => delay = Some(0.0),
            _ => {}
        }
        // A collection held or abandoned for a key is not tried again in
        // this wait.
        if collect == Some(0.0) && current {
            call_quiet(m, gc.by_ref(), own, Known::RomacsCollectIdle, true)?;
            if !answered(m, own) { collect_ok = false; }
        }
        let limit = match (delay, left) {
            (Some(delay), Some(left)) => Some(delay.min(left.as_secs_f64())),
            (delay, left) => delay.or(left.map(|left| left.as_secs_f64())),
        };
        event(m, gc.by_ref(), own, limit, current)?;
        shown = Some(ran);
        // read_char: an event `special-event-map' binds runs its binding at
        // once and is never input; the read goes on, and redisplays first
        // what the binding changed. It quits as the read's caller does, as
        // GNU runs it outside the wait.
        if dispatch_host_special(m, gc.by_ref(), own)? { shown = None; }
        if m.leaf(own, |vm, own| vm.rooted(own, EVENT) != Value::NIL) { return Ok(()); }
    }
}

/// The host's wait's guard: `(condition-case err ... ((debug quit) ...))`.
const HOST_WAIT: Guard = Guard { catches: Catches::DebugQuit, tag: None, bind: None };

/// One host event into OWN's `EVENT`: a user signal (SIGUSR1, SIGUSR2)
/// first, as `kbd_buffer_get_event`'s; then a C-g left as `quit-flag` (a
/// timer's `with-local-quit`), the read's key; else the host's, waiting at
/// most LIMIT seconds, DISPLAY when the screen is to be redisplayed first.
/// A signal `debug-on-event` names sets `quit-flag` and clears
/// `inhibit-quit` (`Vm::debug_event`): that one is no key, but quits into
/// the debugger in the host's wait, which quits as the read's caller does.
///
/// The wait's `quit` is one of two. A C-g that quit the wait's redisplay
/// (no data) is the read's key, as one typed in the wait itself. Once the
/// frame has closed (its data says so) `romacs--host-event-quit` quits on.
fn event<'b>(m: &mut M<'_, 'b>, mut gc: Gc<'_, 'b>, own: &RootFrame, limit: Option<f64>, current: bool) -> Done<()> {
    let taken = m.leaf(own, |vm, own| {
        let flagged = var(vm, Known::QuitFlag) == Value::TRUE;
        let mut event = crate::prim::prims::keyboard::user_signal(&mut Leaf::new(vm));
        let debugging = !flagged && var(vm, Known::QuitFlag) == Value::TRUE;
        if event == Value::NIL && flagged && !debugging {
            put(vm, Known::QuitFlag, Value::NIL)?;
            event = Value::integer(7).unwrap_or(Value::NIL);
        }
        vm.set_rooted(own, EVENT, event);
        Ok(event != Value::NIL)
    })?;
    if taken { return Ok(()); }
    let frame = m.leaf((limit, current), |vm, (limit, current)| {
        let seconds = limit.map_or(Value::NIL, |limit| Leaf::new(vm).float(limit));
        let call = [vm.known_symbol(Known::RomacsReadHostEvent), seconds, if current { Value::TRUE } else { Value::NIL }];
        vm.root_frame(&call)
    });
    let quits = threaded::call_frame_guarded(m, gc.by_ref(), &frame, HOST_WAIT, own, |vm, own, outcome| {
        let event = match outcome {
            Ok(Guarded::Returned(event)) => event,
            Ok(Guarded::Caught(object)) => match Leaf::new(vm).pair(object) {
                Some((_, Value::NIL)) => Value::integer(7).unwrap_or(Value::NIL),
                _ => return Ok(true),
            },
            Err(error) => {
                escape(vm, error);
                return Err(());
            }
        };
        vm.set_rooted(own, EVENT, event);
        Ok(false)
    });
    m.leaf(frame, |vm, frame| {
        vm.drop_frame(frame);
        vm.reads.callouts += 1;
    });
    if quits? {
        call_into(m, gc, own, Known::RomacsHostEventQuit, (), |_, ()| Args::none())?;
        m.leaf(own, |vm, own| {
            let event = vm.rooted(own, VALUE);
            vm.set_rooted(own, EVENT, event);
        });
    }
    if m.leaf((), |vm, ()| vm.mutator.quit.forced()) {
        m.leaf((), |vm, ()| vm.poll_quit().map_err(|error| escape(vm, error)))?;
    }
    Ok(())
}

/// Whether EVENT is one `special-event-map` binds: a symbol or an event
/// list whose head the map binds.
pub(crate) fn special(vm: &mut Vm, event: Value) -> bool {
    let head = match Leaf::new(vm).pair(event) {
        Some((head, _)) => head,
        None if event != Value::NIL && event.integer_value().is_none() && Leaf::new(vm).kind(event) == crate::prim::Kind::Symbol => event,
        None => return false,
    };
    let map = var(vm, Known::SpecialEventMap);
    // A binding only a menu filter could tell is none: no such map is made.
    vm.lookup_one_event(map, head, false, false).is_ok_and(|binding| binding != Value::NIL)
}

fn dispatch_host_special<'b>(m: &mut M<'_, 'b>, gc: Gc<'_, 'b>, own: &RootFrame) -> Done<bool> {
    if !m.leaf(own, |vm, own| special(vm, vm.rooted(own, EVENT))) { return Ok(false); }
    super::non_command_scope(m, gc, |m, gc| {
        call_into(m, gc, own, Known::RomacsSpecialEvent, own, |vm, own| Args::one(vm.rooted(own, EVENT)))
    })?;
    m.leaf(own, |vm, own| vm.set_rooted(own, EVENT, Value::NIL));
    Ok(true)
}


/// What one idle round did, for a host that waits for its keys itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IdleRound {
    /// Background callbacks, events, process output, isolate messages, a
    /// timer or an auto-save ran: check again before blocking, and
    /// redisplay.
    pub ran: bool,
    /// The echo area holds a message the display has not shown
    /// (`romacs--echo-shown`).
    pub message: bool,
    /// How long until the next thing is due; None when nothing is.
    pub delay: Option<Duration>,
    /// The host should collect now (`romacs-gc-idle-delay`).
    pub collect: bool,
}

impl Vm {
    /// The GUI's idle pass (`pass`), with the idle auto-save when
    /// `AUTO_SAVE`, run from Rust as `romacs--idle-round` runs it from Lisp.
    /// It is `read_char`'s wait (`Vm::eval_as_wait`): a quit that ends it is
    /// the next key, and the answer None.
    ///
    /// # Errors
    /// A signal the round's Lisp ends with.
    pub fn idle_round(&mut self, auto_save: bool) -> crate::Result<Option<IdleRound>> {
        let round = self.as_wait(|vm| {
            let ran = crate::threaded::toplevel(vm, auto_save, |mut m, gc, auto_save| {
                pass(&mut m, gc, auto_save).map(|p| (p.ran, p.message, p.delay, p.collect))
            });
            let ran = ran.map_err(|()| {
                let (condition, data) = vm.fault(crate::prim::Fault::Escape);
                format!("{}: {}", vm.display(condition).unwrap_or_default(), vm.display(data).unwrap_or_default())
            });
            // REENTRY(finish_request, collector): the round's outcome is plain
            vm.finish_request(ran.as_ref().map(|_| Value::NIL).map_err(Clone::clone))?;
            ran
        })?;
        Ok(round.map(|(ran, message, delay, collect)| IdleRound { ran, message, delay: delay.and_then(|d| Duration::try_from_secs_f64(d.max(0.0)).ok()), collect }))
    }
}

/// `romacs--idle-round`: the GUI's idle pass (`pass`), with the idle
/// auto-save when its first argument is non-nil. Value: (RAN MESSAGE
/// MICROS COLLECT), MICROS the microseconds until the next thing is due
/// or nil, COLLECT non-nil when the host should collect now.
pub(crate) fn idle_round(call: crate::prim::ReadCall<'_, '_, '_, '_>) -> bool {
    let place = super::place(&call);
    let crate::prim::ReadCall { m, gc, out, .. } = call;
    let auto_save = m.leaf(place, |vm, place| super::arg(vm, place, 0) != Value::NIL);
    let outcome = pass(m, gc, auto_save).map(|p| (p.ran, p.message, p.delay, p.collect));
    m.leaf((out, outcome), |vm, (out, outcome)| {
        let value = outcome.map(|(ran, message, delay, collect)| {
            let flag = |on: bool| if on { Value::TRUE } else { Value::NIL };
            #[expect(clippy::cast_possible_truncation, reason = "microseconds of a delay, saturated")]
            let micros = delay.map_or(Value::NIL, |delay| Value::integer((delay * 1e6).ceil() as i64).unwrap_or(Value::NIL));
            vm.list_value(&[flag(ran), flag(message), micros, flag(collect)])
        });
        super::landed(vm, out, value)
    })
}

#[cfg(test)]
mod tests {
    use crate::Vm;

    fn shown(vm: &mut Vm, source: &str) -> String {
        let value = vm.eval_source_raw(source).unwrap();
        vm.display(value).unwrap()
    }

    /// A VM whose round callees log their calls to `calls`, in `timer.el`s
    /// place a handler that calls a timer's function, and `ripe`, a maker of
    /// timers due a second ago.
    fn logging_vm() -> Vm {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        shown(&mut vm, "(progn (defvar timer-list nil) (defvar timer-idle-list nil) (defvar calls nil) (defvar ran nil)
            (defun timer-event-handler (timer) (apply (aref timer 5) (aref timer 6)))
            (defun ripe (function)
              (let* ((s (1- (float-time))) (whole (floor s)))
                (vector nil (/ whole 65536) (% whole 65536) 0 nil function nil nil 0 nil)))
            (dolist (f '(romacs--auto-save romacs--collect-idle romacs--process-idle romacs--isolate-idle
                         romacs--file-notify-idle romacs--safepoint romacs--browser-dispatch))
              (fset f `(lambda (&rest _) (push ',f calls) nil)))
            nil)");
        vm
    }

    /// A round with nothing due enters no Lisp and answers that nothing ran;
    /// a ripe timer runs and the round says so.
    #[test]
    fn a_round_with_nothing_due_enters_no_lisp() {
        let mut vm = logging_vm();
        assert_eq!(shown(&mut vm, "(list (car (romacs--idle-round nil)) calls)"), "(nil nil)");
        assert_eq!(shown(&mut vm, "(progn (setq timer-list (list (ripe (lambda () (push 'timer ran)))))
                                          (list (car (romacs--idle-round nil)) ran calls))"),
            "(t (timer) nil)");
    }

    /// The round run as a nested step while an outer call is parked inside
    /// Lisp: its timer runs, and that timer's own round runs the next one,
    /// each answering for itself, the inner timer left triggered.
    #[test]
    fn a_round_runs_nested_in_a_parked_call() {
        let mut vm = logging_vm();
        let got = shown(&mut vm, "(progn
            (setq timer-list (list (ripe (lambda ()
                                           (push 'outer ran)
                                           (setq timer-list (list (ripe (lambda () (push 'inner ran)))))
                                           (push (car (romacs--idle-round nil)) ran)))))
            (let ((round (romacs--idle-round nil)))
              (list (car round) (reverse ran) (mapcar (lambda (timer) (aref timer 0)) timer-list) calls)))");
        assert_eq!(got, "(t (outer inner t) (t) nil)");
    }

    /// A browser host with no pages, whose pending flag the test sets, and
    /// the events its next drain gives.
    struct Pages(std::sync::Arc<std::sync::atomic::AtomicBool>, Vec<crate::BrowserEvent>);
    impl crate::BrowserHost for Pages {
        fn open(&mut self, _: &crate::BrowserOpen) -> Result<u64, String> { Err("none".into()) }
        fn navigate(&mut self, _: u64, _: &str) -> Result<(), String> { Err("none".into()) }
        fn go(&mut self, _: u64, _: crate::BrowserGo) -> Result<(), String> { Err("none".into()) }
        fn resize(&mut self, _: u64, _: u32, _: u32, _: f32) -> Result<(), String> { Err("none".into()) }
        fn set_hidden(&mut self, _: u64, _: bool) -> Result<(), String> { Err("none".into()) }
        fn focus(&mut self, _: u64, _: bool) -> Result<(), String> { Err("none".into()) }
        fn key(&mut self, _: u64, _: &crate::BrowserKey) -> Result<(), String> { Err("none".into()) }
        fn mouse(&mut self, _: u64, _: &crate::BrowserMouse) -> Result<(), String> { Err("none".into()) }
        fn text(&mut self, _: u64, _: &str) -> Result<(), String> { Err("none".into()) }
        fn close(&mut self, _: u64) -> Result<(), String> { Err("none".into()) }
        fn page_state(&mut self, _: u64) -> Result<crate::BrowserPageState, String> { Err("none".into()) }
        fn settled(&mut self, _: u64) -> Result<bool, String> { Err("none".into()) }
        fn call(&mut self, _: u64, _: &str, _: &str) -> Result<crate::BrowserTicket, String> { Err("none".into()) }
        fn take_reply(&mut self, _: u64) -> Option<Result<String, String>> { None }
        fn cancel(&mut self, _: u64) {}
        fn answer(&mut self, _: u64, _: bool, _: &[String]) -> Result<(), String> { Err("none".into()) }
        fn download(&mut self, _: u64, _: crate::BrowserDownloadAction) -> Result<(), String> { Err("none".into()) }
        fn watch(&mut self, _: u64) -> Result<crate::BrowserTicket, String> { Err("none".into()) }
        fn unwatch(&mut self, _: u64) {}
        fn take_events(&mut self) -> Vec<crate::BrowserEvent> { std::mem::take(&mut self.1) }
        fn status(&mut self) -> crate::BrowserStatus { crate::BrowserStatus::default() }
        fn cef_runtime(&mut self, _: &[std::path::PathBuf]) -> Option<std::path::PathBuf> { None }
        fn shutdown(&mut self) {}
        fn pending_flag(&mut self) -> std::sync::Arc<std::sync::atomic::AtomicBool> { self.0.clone() }
    }

    /// Bar 3 of the browser's first slice: with a browser attached and no
    /// page event pending, a round calls no Lisp; with one pending, it
    /// calls `romacs--browser-dispatch` once.
    #[test]
    fn page_events_reach_lisp_only_when_pending() {
        use std::sync::atomic::Ordering;
        let mut vm = logging_vm();
        let pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        vm.set_browser_host(Some(Box::new(Pages(pending.clone(), Vec::new()))));
        assert_eq!(shown(&mut vm, "(list (car (romacs--idle-round nil)) calls)"), "(nil nil)");
        pending.store(true, Ordering::Release);
        assert_eq!(shown(&mut vm, "(list (car (romacs--idle-round nil)) calls)"), "(nil (romacs--browser-dispatch))");
        pending.store(false, Ordering::Release);
        assert_eq!(shown(&mut vm, "(progn (setq calls nil) (list (car (romacs--idle-round nil)) calls))"), "(nil nil)");
        vm.set_browser_host(None);
    }

    /// A page's popup reaches Lisp as its opener's `popup` event, the new
    /// page's id (above the session's own, still a fixnum) in its fields.
    #[test]
    fn a_popup_event_names_its_page() {
        use crate::{BrowserEvent, BrowserEventKind, BrowserField};
        let mut vm = logging_vm();
        let fields = vec![(":popup-page", BrowserField::Int((1 << 32) + 1)), (":url", BrowserField::Text("https://id.example/".into())),
                          (":disposition", BrowserField::Symbol("popup"))];
        let popup = BrowserEvent { page: 3, kind: BrowserEventKind::Popup, fields, ..BrowserEvent::default() };
        vm.set_browser_host(Some(Box::new(Pages(std::sync::Arc::default(), vec![popup]))));
        let got = shown(&mut vm, "(let ((event (car (romacs-browser--take-events)))) (list event (fixnump (plist-get (nthcdr 2 event) :popup-page))))");
        assert_eq!(got, "((3 popup :popup-page 4294967297 :url \"https://id.example/\" :disposition popup) t)");
        vm.set_browser_host(None);
    }
}

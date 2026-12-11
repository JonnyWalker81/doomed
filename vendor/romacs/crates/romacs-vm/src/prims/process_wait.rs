//! GNU process.c wait_reading_process_output and Faccept_process_output,
//! with no redisplay and no WAIT_FOR_CELL. A round's checks, its timer
//! deadline and a zero select run here with no Lisp; a ripe timer, a
//! status change, the output read (with its filter) and a connection's end
//! are Lisp calls, and a select that can block parks (`Step::Park`).
use super::*;
use crate::prim::leaf::Select;
use crate::subprocess::Slot;
use crate::Known;

type Faulty<T> = std::result::Result<T, Fault>;

/// The variables and symbols the wait reads, each resolved as the VM
/// starts (`Vm::capture_symbol_slots`).
pub(crate) const WAIT_NAMES: [Known; 21] = [
    Known::RomacsProcessDispatches,
    Known::UnreadCommandEvents,
    Known::RomacsSpecialEvents,
    Known::RomacsTimersRun,
    Known::RomacsTimerCheck,
    Known::RomacsStatusNotify,
    Known::RomacsDrainProcess,
    Known::RomacsReadProcessOutput,
    Known::RomacsConnectFinished,
    Known::RomacsTlsFinished,
    Known::RomacsServerAcceptConnection,
    Known::Terminated,
    Known::Input,
    Known::Writable,
    Known::Connect,
    Known::Tls,
    Known::Run,
    Known::Listen,
    Known::Minimum,
    Known::Forever,
    Known::Idle,
];

/// A wait with no end blocks this long a round, in microseconds.
const FOREVER_MICROS: i64 = 100_000_000_000;
/// Once output came, a round blocks at most this long.
const AFTER_OUTPUT_MICROS: i64 = 10_000;

#[derive(Clone, Copy, PartialEq)]
enum Limit { Timeout, Minimum, Forever, Idle }

/// A wait's state between its rounds and across its Lisp calls; times in
/// microseconds of the wall clock, as `float-time' reads it.
#[derive(Clone, Copy)]
struct Wait {
    limit: Limit,
    end: Option<i64>,
    got: i64,
    prev_nbytes: i64,
    got_output_end: Option<i64>,
    timer_delay: Option<i64>,
    timers_run: Value,
    wait_proc: Value,
    just: i64,
    read_kbd: bool,
    send_proc: Value,
    timeout: i64,
    ready: Value,
    /// Answer as `accept-process-output': t or nil, not the count.
    boolean: bool,
}

/// What a round does next.
enum Flow { Again(Wait), Finish(Wait), Step(Step) }

fn now_micros() -> i64 {
    match crate::host::clock().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_micros()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_micros()).unwrap_or(i64::MAX),
    }
}

fn fixnum(n: i64) -> Faulty<Value> {
    Value::integer(n).map_err(Fault::Error)
}

fn optional(n: Option<i64>) -> Faulty<Value> {
    n.map_or(Ok(Value::NIL), fixnum)
}

fn flag(b: bool) -> Value {
    if b { Value::TRUE } else { Value::NIL }
}

#[expect(clippy::cast_possible_truncation, reason = "seconds of a wait, as microseconds")]
fn micros_of(seconds: f64) -> i64 {
    (seconds * 1e6) as i64
}

impl Wait {
    /// How many registers `save` writes.
    const SAVED: usize = 14;
    fn new(cx: &mut Leaf<'_>, limit: Limit, seconds: f64, wait_proc: Value, just: i64) -> Faulty<Wait> {
        let prev_nbytes = if wait_proc == Value::NIL { 0 } else { cx.process_nbytes(wait_proc)? };
        Ok(Wait {
            limit, end: (limit == Limit::Timeout).then(|| now_micros().saturating_add(micros_of(seconds))),
            got: -1, prev_nbytes, got_output_end: None, timer_delay: None, timers_run: cx.wait_value(Known::RomacsTimersRun)?,
            wait_proc, just, read_kbd: false, send_proc: Value::NIL, timeout: 0, ready: Value::NIL, boolean: false,
        })
    }
    fn save(&self, cx: &mut Leaf<'_>) -> Faulty<Vec<Value>> {
        let limit = match self.limit { Limit::Timeout => 0, Limit::Minimum => 1, Limit::Forever => 2, Limit::Idle => 3 };
        Ok(cx.step_vec(&[
            fixnum(limit)?, optional(self.end)?, fixnum(self.got)?, fixnum(self.prev_nbytes)?, optional(self.got_output_end)?,
            optional(self.timer_delay)?, self.timers_run, self.wait_proc, fixnum(self.just)?, flag(self.read_kbd),
            self.send_proc, fixnum(self.timeout)?, self.ready, flag(self.boolean),
        ]))
    }
    fn load(saved: &[Value]) -> Wait {
        let int = |v: Value| v.integer_value().unwrap_or(0);
        let opt = |v: Value| v.integer_value();
        let limit = match int(saved[0]) { 0 => Limit::Timeout, 1 => Limit::Minimum, 2 => Limit::Forever, _ => Limit::Idle };
        Wait {
            limit, end: opt(saved[1]), got: int(saved[2]), prev_nbytes: int(saved[3]), got_output_end: opt(saved[4]),
            timer_delay: opt(saved[5]), timers_run: saved[6], wait_proc: saved[7], just: int(saved[8]),
            read_kbd: saved[9] != Value::NIL, send_proc: saved[10], timeout: int(saved[11]), ready: saved[12],
            boolean: saved[13] != Value::NIL,
        }
    }
}

defsubr! { name = "romacs--wait-reading-process-output", gnu = "process.c:5358", effect = Global,
fn wait_reading_process_output(cx, limit: Value, wait_proc: Value, just_wait_proc: Value; optional read_kbd: Value, send_proc: Value) -> Step {
    // LIMIT is a positive number of seconds, `minimum' or `forever', or
    // `idle': one round, which reads what is ready once and returns.
    // JUST-WAIT-PROC is 0, 1 (read only WAIT-PROC) or -1 (and run no
    // timers). READ-KBD ends the wait once special events or requeued
    // input wait for read_char, or a timer ran. SEND-PROC, not in GNU, is
    // the process the calling send writes: the wait is one round. Answer
    // GNU's got_some_output.
    let (kind, seconds) = wait_limit(cx, limit)?;
    let just = just_wait_proc.integer_value().ok_or_else(|| Fault::Wrong("fixnump", just_wait_proc))?;
    let mut wait = Wait::new(cx, kind, seconds, wait_proc, just)?;
    wait.read_kbd = read_kbd != Value::NIL;
    wait.send_proc = send_proc;
    round(cx, wait)
}}

/// LIMIT as a kind of wait and its seconds.
fn wait_limit(cx: &Leaf<'_>, limit: Value) -> Faulty<(Limit, f64)> {
    for (slot, kind) in [(Known::Minimum, Limit::Minimum), (Known::Forever, Limit::Forever), (Known::Idle, Limit::Idle)] {
        if limit == cx.wait_symbol(slot) { return Ok((kind, 0.0)) }
    }
    let seconds = super::process::select_seconds(cx, limit)?.ok_or_else(|| Fault::Wrong("numberp", limit))?;
    Ok((Limit::Timeout, seconds))
}

defsubr! { name = "accept-process-output", gnu = "process.c:4853", effect = Global,
fn accept_process_output(cx; optional process: Value, seconds: Value, millisec: Value, just_this_one: Value) -> Step {
    if process != Value::NIL && !cx.processp(process) { return Err(Fault::Wrong("processp", process)); }
    let just_this_one = if process == Value::NIL { Value::NIL } else { just_this_one };
    let seconds = accept_seconds(cx, seconds, millisec)?;
    let (limit, seconds) = match seconds {
        None if process != Value::NIL => (Limit::Forever, 0.0),
        Some(s) if s > 0.0 => (Limit::Timeout, s),
        _ => (Limit::Minimum, 0.0),
    };
    let just = if just_this_one == Value::NIL { 0 } else if just_this_one.integer_value().is_some() { -1 } else { 1 };
    let mut wait = Wait::new(cx, limit, seconds, process, just)?;
    wait.boolean = true;
    round(cx, wait)
}}

/// SECONDS plus MILLISEC as seconds, None for no limit: each an integer
/// when both are given.
fn accept_seconds(cx: &Leaf<'_>, seconds: Value, millisec: Value) -> Faulty<Option<f64>> {
    let integer = |v: Value| v.integer_value().ok_or_else(|| Fault::Wrong("fixnump", v));
    #[expect(clippy::cast_precision_loss, reason = "milliseconds as Lisp's float seconds")]
    let to_seconds = |n: i64| n as f64;
    if millisec != Value::NIL {
        let millis = to_seconds(integer(millisec)?) / 1000.0;
        if seconds == Value::NIL { return Ok(Some(millis)) }
        return Ok(Some(millis + to_seconds(integer(seconds)?)));
    }
    if seconds == Value::NIL { return Ok(None) }
    // A bignum: a wait with no end in sight, or none.
    if seconds.integer_value().is_none() && let Some(n) = cx.bigint_value(seconds) { return Ok(Some(if n.sign() == num_bigint::Sign::Minus { 0.0 } else { 1e9 })) }
    super::process::select_seconds(cx, seconds)
}

defsubr! { name = "romacs--drain-process", gnu = "process.c:5581", effect = Global,
fn drain_process(cx, proc: Value, got_some_output: Value) -> Step {
    // Read what the process PROC, no longer running, has left, until a
    // read finds nothing; answer GOT-SOME-OUTPUT raised to the largest read.
    if !cx.process_infd(proc) { return Ok(Step::Done(got_some_output)); }
    drain_read(cx, proc, got_some_output)
}}

fn drain_read(cx: &mut Leaf<'_>, proc: Value, got: Value) -> Next {
    let args = cx.step_vec(&[proc]);
    let saved = cx.step_vec(&[proc, got]);
    Ok(Step::Call { f: cx.wait_symbol(Known::RomacsReadProcessOutput), args, then: drained, saved })
}

fn drained(cx: &mut Leaf<'_>, nread: Value, saved: &[Value]) -> Next {
    let (proc, got) = (saved[0], saved[1]);
    let n = nread.integer_value().unwrap_or(-1);
    if n < 0 { return Ok(Step::Done(got)); }
    let got = if got.integer_value().unwrap_or(-1) < n { nread } else { got };
    if n == 0 { Ok(Step::Done(got)) } else { drain_read(cx, proc, got) }
}

/// Rounds until one needs Lisp, or the wait ends.
fn round(cx: &mut Leaf<'_>, mut wait: Wait) -> Next {
    loop {
        match top(cx, wait)? {
            Flow::Again(next) => wait = next,
            Flow::Finish(done) => return finish(cx, done),
            Flow::Step(step) => return Ok(step),
        }
    }
}

/// A continuation's FLOW, the rounds going on from it.
fn resume(cx: &mut Leaf<'_>, flow: Flow) -> Next {
    match flow {
        Flow::Again(wait) => round(cx, wait),
        Flow::Finish(wait) => finish(cx, wait),
        Flow::Step(step) => Ok(step),
    }
}

/// Call the wait's function SLOT on ARGS, then THEN with WAIT.
fn call(cx: &mut Leaf<'_>, slot: Known, args: &[Value], then: Then, wait: &Wait) -> Faulty<Flow> {
    let saved = wait.save(cx)?;
    let args = cx.step_vec(args);
    Ok(Flow::Step(Step::Call { f: cx.wait_symbol(slot), args, then, saved }))
}

/// A round's start: GNU's maybe_quit, the time left, the timers.
fn top(cx: &mut Leaf<'_>, mut wait: Wait) -> Faulty<Flow> {
    if !wait.read_kbd { cx.maybe_quit()?; }
    wait.timeout = match (wait.limit, wait.end) {
        (Limit::Timeout, Some(end)) => {
            let now = now_micros();
            if end <= now { return Ok(Flow::Finish(wait)); }
            end - now
        }
        (Limit::Forever, _) => FOREVER_MICROS,
        _ => 0,
    };
    if wait.just >= 0 {
        match super::timer::next_deadline(cx)? {
            Some(0) => return call(cx, Known::RomacsTimerCheck, &[], timers_checked, &wait),
            deadline => wait.timer_delay = deadline.map(|nanos| nanos / 1000),
        }
    }
    after_timers(cx, wait)
}

fn timers_checked(cx: &mut Leaf<'_>, delay: Value, saved: &[Value]) -> Next {
    let mut wait = Wait::load(saved);
    wait.timer_delay = delay_micros(cx, delay);
    let flow = after_timers(cx, wait)?;
    resume(cx, flow)
}

/// `romacs--timer-check''s answer, in microseconds: 0, seconds, or nil.
fn delay_micros(cx: &Leaf<'_>, delay: Value) -> Option<i64> {
    delay.integer_value().map(|s| s.saturating_mul(1_000_000)).or_else(|| cx.float_value(delay).ok().map(micros_of))
}

/// Past the timers: what read_char waits for, then the status changes.
fn after_timers(cx: &mut Leaf<'_>, wait: Wait) -> Faulty<Flow> {
    if wait.read_kbd
        && (cx.wait_value(Known::UnreadCommandEvents)? != Value::NIL
            || cx.wait_value(Known::RomacsSpecialEvents)? != Value::NIL
            || cx.wait_value(Known::RomacsTimersRun)? != wait.timers_run)
    {
        return Ok(Flow::Finish(wait));
    }
    // A status change never takes back output this wait delivered.
    if cx.process_ticks_pending() && !cx.process_input_pending()? {
        return call(cx, Known::RomacsStatusNotify, &[Value::NIL, wait.wait_proc], notified, &wait);
    }
    before_select(cx, wait)
}

fn notified(cx: &mut Leaf<'_>, got: Value, saved: &[Value]) -> Next {
    let mut wait = Wait::load(saved);
    wait.got = wait.got.max(got.integer_value().unwrap_or(-1));
    let flow = before_select(cx, wait)?;
    resume(cx, flow)
}

/// PROC's status, brought up to date.
fn status(cx: &mut Leaf<'_>, proc: Value) -> Faulty<Value> {
    cx.update_status(proc);
    cx.process_slot(proc, Slot::Status)
}

/// Whether PROC's :nowait connection has not completed.
fn connecting(cx: &mut Leaf<'_>, proc: Value) -> Faulty<bool> {
    let status = status(cx, proc)?;
    Ok(cx.pair(status).is_some_and(|(head, _)| head == cx.wait_symbol(Known::Connect)))
}

/// Whether no filter or sentinel call is left (`romacs--process-spent-p').
fn spent(cx: &mut Leaf<'_>) -> Faulty<bool> {
    let left = cx.wait_value(Known::RomacsProcessDispatches)?;
    Ok(left != Value::NIL && left.integer_value().is_some_and(|n| n <= 0))
}

/// A wait on a process no longer running reads what it left and ends;
/// one with no call left ends; else the select, its timeout cut to the
/// next timer.
fn before_select(cx: &mut Leaf<'_>, mut wait: Wait) -> Faulty<Flow> {
    let proc = wait.wait_proc;
    if proc != Value::NIL && status(cx, proc)? != cx.wait_symbol(Known::Run) && !connecting(cx, proc)? {
        let got = fixnum(wait.got)?;
        return call(cx, Known::RomacsDrainProcess, &[proc, got], drained_wait, &wait);
    }
    if spent(cx)? { return Ok(Flow::Finish(wait)); }
    if wait.got > 0 && wait.timeout > AFTER_OUTPUT_MICROS { wait.timeout = AFTER_OUTPUT_MICROS; }
    match wait.timer_delay {
        Some(delay) if wait.just >= 0 && delay < wait.timeout => {
            let end = now_micros().saturating_add(wait.timeout);
            if wait.got_output_end.is_none_or(|g| end < g) { wait.got_output_end = Some(end); }
            wait.timeout = delay;
        }
        _ => wait.got_output_end = None,
    }
    if wait.timeout > 0 {
        return select(cx, wait);
    }
    let ready = poll(cx, &wait)?;
    after_select(cx, wait, ready)
}

/// The select that can block: a park on what it waits for (`Step::Park`),
/// its answer taken from what woke it (`polled`). One already past its
/// deadline polls in place.
fn select(cx: &mut Leaf<'_>, wait: Wait) -> Faulty<Flow> {
    #[expect(clippy::cast_precision_loss, reason = "a wait's seconds, as Lisp's float")]
    let seconds = wait.timeout as f64 / 1e6;
    let just_this = wait.just != 0;
    match cx.process_select_prepare(wait.wait_proc, just_this, Some(seconds), wait.read_kbd, wait.send_proc)? {
        Select::Answer(ready) => after_select(cx, wait, ready),
        Select::Wait(fds, deadline) if deadline.is_some_and(|end| end <= crate::quit::past()) => {
            let args = (wait.wait_proc, just_this, wait.read_kbd, wait.send_proc);
            let ready = super::process::select_in_place(cx, args, super::process::select_wait(fds, deadline))?;
            after_select(cx, wait, ready)
        }
        Select::Wait(fds, deadline) => {
            let mut saved = wait.save(cx)?;
            for &(fd, events) in &fds {
                saved.extend([fixnum(i64::from(fd))?, fixnum(i64::from(events))?]);
            }
            // Its process's output is this wait's alone while it is parked.
            let held = cx.process_read_fd(wait.wait_proc);
            Ok(Flow::Step(Step::Park { wait: Box::new(super::process::select_wait(fds, deadline).holding(held)), then: polled, saved }))
        }
    }
}

/// The select's answer from what woke its park: its descriptors follow the
/// wait's saved state.
fn polled(cx: &mut Leaf<'_>, woke: Value, saved: &[Value]) -> Next {
    let wait = Wait::load(saved);
    let int = |v: Value| v.integer_value().unwrap_or(-1);
    let fds: Vec<(std::os::fd::RawFd, i16)> = saved[Wait::SAVED..].chunks_exact(2)
        .map(|pair| (i32::try_from(int(pair[0])).unwrap_or(-1), i16::try_from(int(pair[1])).unwrap_or(0)))
        .collect();
    let ready = crate::park::woke_events(cx, woke);
    let ready = cx.process_select_finish(wait.wait_proc, wait.just != 0, wait.read_kbd, wait.send_proc, &fds, ready)?;
    let flow = after_select(cx, wait, ready)?;
    resume(cx, flow)
}

fn drained_wait(cx: &mut Leaf<'_>, got: Value, saved: &[Value]) -> Next {
    let mut wait = Wait::load(saved);
    wait.got = got.integer_value().unwrap_or(wait.got);
    finish(cx, wait)
}

/// The zero select, in place.
fn poll(cx: &mut Leaf<'_>, wait: &Wait) -> Faulty<Value> {
    let just_this = wait.just != 0;
    let args = (wait.wait_proc, just_this, wait.read_kbd, wait.send_proc);
    match cx.process_select_prepare(wait.wait_proc, just_this, Some(0.0), wait.read_kbd, wait.send_proc)? {
        Select::Answer(value) => Ok(value),
        Select::Wait(fds, deadline) => super::process::select_in_place(cx, args, super::process::select_wait(fds, deadline)),
    }
}

/// What the select found: the wait's end, nothing, a connection's end, a
/// server's client, or output to read.
fn after_select(cx: &mut Leaf<'_>, mut wait: Wait, ready: Value) -> Faulty<Flow> {
    // `terminated', `input' or `writable'.
    if [Known::Terminated, Known::Input, Known::Writable].into_iter().any(|slot| ready == cx.wait_symbol(slot)) { return Ok(Flow::Finish(wait)); }
    if ready == Value::NIL {
        if cx.process_ticks_pending() {
            return call(cx, Known::RomacsStatusNotify, &[Value::NIL, wait.wait_proc], notified_idle, &wait);
        }
        return nothing_ready(cx, wait);
    }
    if ready == Value::TRUE { return Ok(end_round(wait)); }
    if let Some((head, rest)) = cx.pair(ready) {
        let finished = if head == cx.wait_symbol(Known::Connect) { Some(Known::RomacsConnectFinished) } else if head == cx.wait_symbol(Known::Tls) { Some(Known::RomacsTlsFinished) } else { None };
        if let Some(slot) = finished {
            let args = list_items(cx, rest);
            return call(cx, slot, &args, called_back, &wait);
        }
    }
    if status(cx, ready)? == cx.wait_symbol(Known::Listen) {
        return call(cx, Known::RomacsServerAcceptConnection, &[ready], called_back, &wait);
    }
    wait.ready = ready;
    call(cx, Known::RomacsReadProcessOutput, &[ready, Value::TRUE], read, &wait)
}

fn list_items(cx: &Leaf<'_>, mut list: Value) -> Vec<Value> {
    let mut items = Vec::new();
    while let Some((head, rest)) = cx.pair(list) {
        items.push(head);
        list = rest;
    }
    items
}

fn called_back(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    resume(cx, end_round(Wait::load(saved)))
}

fn read(cx: &mut Leaf<'_>, nread: Value, saved: &[Value]) -> Next {
    let mut wait = Wait::load(saved);
    let n = nread.integer_value().unwrap_or(-1);
    let ready = std::mem::replace(&mut wait.ready, Value::NIL);
    if (wait.wait_proc == Value::NIL || wait.wait_proc == ready) && wait.got < n { wait.got = n; }
    if n > 0 && wait.wait_proc == ready { wait.limit = Limit::Minimum; }
    resume(cx, end_round(wait))
}

fn notified_idle(cx: &mut Leaf<'_>, got: Value, saved: &[Value]) -> Next {
    let mut wait = Wait::load(saved);
    wait.got = wait.got.max(got.integer_value().unwrap_or(-1));
    let flow = nothing_ready(cx, wait)?;
    resume(cx, flow)
}

/// The select found nothing: a short wait ends, as does one whose process
/// sent output, or one past its end or its output's.
fn nothing_ready(cx: &mut Leaf<'_>, wait: Wait) -> Faulty<Flow> {
    let proc = wait.wait_proc;
    if matches!(wait.limit, Limit::Minimum | Limit::Idle) || (proc != Value::NIL && cx.process_nbytes(proc)? != wait.prev_nbytes) {
        return Ok(Flow::Finish(wait));
    }
    let mut cmp = if wait.limit == Limit::Timeout { wait.end } else { None };
    if wait.got > 0 && wait.timeout > 0 {
        match wait.got_output_end {
            None => return Ok(Flow::Finish(wait)),
            Some(end) => if cmp.is_none_or(|c| end < c) { cmp = Some(end); },
        }
    }
    if cmp.is_some_and(|c| c <= now_micros()) { return Ok(Flow::Finish(wait)); }
    Ok(end_round(wait))
}

/// The round's end: one round for `idle' and a send's wait.
fn end_round(wait: Wait) -> Flow {
    if wait.limit == Limit::Idle || wait.send_proc != Value::NIL { Flow::Finish(wait) } else { Flow::Again(wait) }
}

/// GNU's maybe_quit as the wait ends, and its answer: the bytes the
/// awaited process sent, else the largest read.
fn finish(cx: &mut Leaf<'_>, mut wait: Wait) -> Next {
    if !wait.read_kbd { cx.maybe_quit()?; }
    if wait.wait_proc != Value::NIL {
        let nbytes = cx.process_nbytes(wait.wait_proc)?;
        if nbytes != wait.prev_nbytes { wait.got = nbytes - wait.prev_nbytes; }
    }
    Ok(Step::Done(if wait.boolean { flag(wait.got > 0) } else { fixnum(wait.got)? }))
}

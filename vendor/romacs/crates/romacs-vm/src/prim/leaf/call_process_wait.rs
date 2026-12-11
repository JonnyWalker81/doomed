//! callproc.c's wait for a synchronous child (`call-process`): its output
//! read until the pipe closes, then its end, each wait a park
//! (`Step::Park`), quittable; a quit's stop of the child (SIGINT to its
//! group, a second C-g's SIGKILL, an unattended caller's grace) and its
//! reaping, made in place; and the quit raised again once the output read
//! before it is inserted. Between parks the child's descriptors and the
//! output read so far are a `subprocess::ChildWait`, kept by the id its
//! continuation saves beside the call's token. `process.rs` spawns the child.
use super::{Fault, Leaf, Value};
use crate::prim::{Next, Step};
use crate::quit::{Quit, WaitRecord};
use crate::subprocess::{self as sp, ChildWait};
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::time::Duration;

/// The tokens of the quits call-process's waits took and returned with the
/// output read before them, ((quit . TOKEN) . BYTES), not yet raised again
/// nor retired: a list in a hidden variable, which the collector traces.
const REQUITS: &str = "#:vm2-call-process-quits";

type Result<T> = std::result::Result<T, Fault>;

/// What became of call-process's child when its quit's stop ended: reaped
/// (dead, its status taken), or handed, still alive, to the reaper of deleted
/// children, which reports its death by no longer owning it
/// (`subprocess::Table::owns`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildEnd {
    Reaped,
    HandedOff,
}

/// A call-process child's spawn from the primitive's arguments: its pid and
/// the pipe its output comes from, or None when the call does not wait.
pub(crate) type Spawn = fn(&mut Leaf<'_>, &[Value]) -> Result<Option<(i32, Option<OwnedFd>)>>;

/// How long a quit waits for a killed child to end before it leaves
/// the child to the reaper and returns.
const KILL_GRACE: Duration = Duration::from_millis(100);

/// How long an unattended cancellation gives its child's SIGINT: well
/// inside `isolate-interrupt-timeout`, the spawner's own escalation.
const CANCEL_GRACE: Duration = Duration::from_millis(200);

/// How often a wait without a pidfd asks whether the child has ended.
const CHILD_TICK: Duration = Duration::from_millis(10);

/// `romacs--call-process-run` on ARGS, its last the call's token: the child
/// SPAWN makes, waited for (`wait_child`).
pub(crate) fn call_process(cx: &mut Leaf<'_>, args: &[Value], spawn: Spawn) -> Next {
    let Some((pid, reader)) = spawn(cx, args)? else { return Ok(Step::Done(Value::NIL)) };
    wait_child(cx, pid, reader, args[args.len() - 1])
}

/// The wait for child PID: what it writes to READER until the pipe closes,
/// then its end. Its outcome is (STATUS . BYTES); a C-g ends the child as
/// `call_process_cleanup` does (`call_process_stop`) and answers the quit,
/// or ((quit . TOKEN) . BYTES) with the output read before it. An inhibited
/// press stays in `quit-flag`.
pub(crate) fn wait_child(cx: &mut Leaf<'_>, pid: i32, reader: Option<OwnedFd>, token: Value) -> Next {
    let pidfd = crate::host::pidfd_open(pid);
    let id = cx.vm.subprocesses.insert_wait(ChildWait { pid, pidfd, reader, bytes: Vec::new(), budget_expired: false });
    round(cx, id, token)
}

/// A round of the wait for child ID: its quit looked at, then a park on its
/// output pipe, else its pidfd, else a tick.
fn round(cx: &mut Leaf<'_>, id: u64, token: Value) -> Next {
    let child = cx.vm.subprocesses.wait_mut(id);
    let expired = child.budget_expired;
    let bytes = std::mem::take(&mut child.bytes);
    let looked = look(cx, &bytes, token, expired);
    cx.vm.subprocesses.wait_mut(id).bytes = bytes;
    let active = match looked {
        Ok((active, expired)) => {
            cx.vm.subprocesses.wait_mut(id).budget_expired = expired;
            active
        }
        Err((outcome, grace)) => {
            let child = cx.vm.subprocesses.take_wait(id);
            stop_after_quit(cx, child.pid, child.pidfd.as_ref(), grace.then_some(CANCEL_GRACE));
            return outcome.map(Step::Done);
        }
    };
    let child = cx.vm.subprocesses.wait_mut(id);
    let watched = child.reader.as_ref().or(child.pidfd.as_ref()).map(AsRawFd::as_raw_fd);
    let pid = child.pid;
    let (fds, tick) = match watched {
        Some(fd) => (vec![(fd, libc::POLLIN)], None),
        // No pidfd (pidfd_open failed): the child's end is asked
        // every tick, left for the caller's wait to reap.
        None if sp::exited(pid) => return finish(cx, id),
        None => (Vec::new(), Some(CHILD_TICK)),
    };
    let quit = if active { Quit::Due } else { Quit::Never };
    let id_value = Value::integer(i64::try_from(id).expect("a wait id")).expect("a wait id is a fixnum");
    let saved = cx.step_vec(&[id_value, token]);
    Ok(Step::Park { wait: Box::new(WaitRecord::child(fds, tick, quit, active)), then: polled, saved })
}

/// The round's park woke: output read, the child ended, or nothing yet.
fn polled(cx: &mut Leaf<'_>, woke: Value, saved: &[Value]) -> Next {
    let id = u64::try_from(saved[0].integer_value().expect("a wait id")).expect("a wait id");
    let token = saved[1];
    let revents = match crate::park::woke_events(cx, woke) {
        Ok(revents) => revents,
        Err(errno) => {
            drop(cx.vm.subprocesses.take_wait(id));
            return Err(cx.file_errno("Waiting for process", &std::io::Error::from_raw_os_error(errno)));
        }
    };
    if revents.first().is_none_or(|&r| r == 0) { return round(cx, id, token); }
    if cx.vm.subprocesses.wait_mut(id).reader.is_none() { return finish(cx, id); }
    // Read into the output's own tail, no buffer kept between parks.
    let child = cx.vm.subprocesses.wait_mut(id);
    let start = child.bytes.len();
    child.bytes.resize(start + 64 * 1024, 0);
    let read = child.reader.as_ref().expect("a reader, checked above");
    let read = sp::read(read.as_fd(), &mut child.bytes[start..]);
    match read {
        Ok(n) if n > 0 => child.bytes.truncate(start + n),
        Ok(_) | Err(_) => {
            child.bytes.truncate(start);
            child.reader = None;
        }
    }
    round(cx, id, token)
}

/// Child ID ended: reaped, its status and output the answer.
fn finish(cx: &mut Leaf<'_>, id: u64) -> Next {
    let child = cx.vm.subprocesses.take_wait(id);
    match sp::wait_blocking(child.pid) {
        Ok(status) => {
            let text = cx.make_string(child.bytes, false);
            Ok(Step::Done(cx.cons(Value::integer(status.into()).expect("a wait status is a fixnum"), text)))
        }
        Err(e) => Err(cx.file_errno("Waiting for process", &e)),
    }
}

/// Stop a child after its quit was taken. Further interrupts reach the
/// child cleanup and leave the quit's unwind state intact.
fn stop_after_quit(cx: &mut Leaf<'_>, pid: i32, pidfd: Option<&OwnedFd>, grace: Option<Duration>) {
    let unwinding = cx.vm.mutator.quit_unwinding;
    let end = call_process_stop(cx, pid, pidfd, grace);
    debug_assert!(end == ChildEnd::Reaped || cx.vm.subprocesses.owns(pid), "a handed-off child has one owner");
    cx.vm.mutator.quit_unwinding = unwinding;
}

/// The wait's look at its quit before it parks: a worker's interrupt or
/// termination (one an `inhibit-quit' since unbound held, or one whose wake
/// ended the last wait), then a C-g or the call's budget, EXPIRED saying it
/// expired at an earlier look. Ok((whether the wait quits for a press, the
/// budget's expiry)) to wait; or the quit taken, the call's outcome with the
/// BYTES read before it and TOKEN, and whether the stop gives the child its
/// grace.
fn look(cx: &mut Leaf<'_>, bytes: &[u8], token: Value, expired: bool) -> std::result::Result<(bool, bool), (Result<Value>, bool)> {
    let vm = &mut *cx.vm;
    let outer = std::mem::replace(&mut vm.mutator.native_quit, true);
    let (quit, grace, expired) = match vm.worker_quit() {
        Some(quit) => (Some(quit), true, expired),
        None => {
            let (quit, now) = vm.native_poll_child();
            (quit, expired || now, expired || now)
        }
    };
    let active = vm.native_quit_reached();
    vm.mutator.native_quit = outer;
    let Some(quit) = quit else { return Ok((active, expired)) };
    Err((cx.call_process_quit_result(bytes.to_vec(), quit, token), grace))
}

/// `call_process_cleanup` for a quit: SIGINT to the child's process group
/// (its own, made by spawn's setsid), then a wait in place for it to die,
/// which a further C-g ends with SIGKILL, as "If you quit, the process is
/// killed with SIGINT, or SIGKILL if you quit again". The child is reaped
/// here, or, if SIGKILL has not ended it within `KILL_GRACE` (a child in
/// uninterruptible sleep), left to the reaper of deleted children
/// (`reap_children`, the host's reaper once the VM goes), with no status
/// made up for it: the quit returns either way. Without a pidfd (PIDFD None)
/// the child's end is asked every `CHILD_TICK`, so the wait still hears the
/// stop. A worker's quit or an expired call budget gives GRACE
/// ([`CANCEL_GRACE`]) for the SIGINT before it sends SIGKILL by itself, as
/// the second C-g would; the main VM's quit gives None and waits for that
/// C-g. What became of the child is the answer (`ChildEnd`).
pub(crate) fn call_process_stop(cx: &mut Leaf<'_>, pid: i32, pidfd: Option<&OwnedFd>, grace: Option<Duration>) -> ChildEnd {
    // The group's signal, else the child's.
    let kill = |signal| {
        let _ = crate::host::kill(-pid, signal).or_else(|_| crate::host::kill(pid, signal));
    };
    kill(libc::SIGINT);
    let fds: Vec<_> = pidfd.map(|fd| (fd.as_raw_fd(), libc::POLLIN)).into_iter().collect();
    let tick = pidfd.is_none().then_some(CHILD_TICK);
    let mut deadline = grace.map(|grace| crate::host::monotonic() + grace);
    while !sp::exited(pid) {
        let vm = &mut *cx.vm;
        let asked = vm.mutator.quit.take_deadline() || vm.worker_quit().is_some();
        let again = vm.terminal_stopping() || vm.mutator.quit.take_one() != 0;
        if asked {
            deadline.get_or_insert_with(|| crate::host::monotonic() + CANCEL_GRACE);
        }
        let left = deadline.map(|end| end.saturating_duration_since(crate::host::monotonic()));
        if again || left.is_some_and(|left| left.is_zero()) {
            kill(libc::SIGKILL);
            break;
        }
        let timeout = match (tick, left) { (Some(tick), Some(left)) => Some(tick.min(left)), (tick, left) => tick.or(left) };
        if cx.block(&WaitRecord::child(fds.clone(), timeout, Quit::Due, false).at("call-process-reap")).is_err() {
            if deadline.is_some() { kill(libc::SIGKILL); }
            break;
        }
    }
    // An unattended stop ends the whole group: a
    // helper the leader left behind (a shell starts its `&' jobs with
    // SIGINT ignored) would outlive the cancel. The leader is not reaped
    // yet (`sp::exited' waits with WNOWAIT), so its group id cannot have
    // been reused, and this SIGKILL reaches only the child's own group.
    if deadline.is_some() { kill(libc::SIGKILL); }
    call_process_reap(cx, pid, &fds, KILL_GRACE)
}

/// Child PID reaped within GRACE, FDS (its pidfd, if any) waited on in
/// place and its end asked every `CHILD_TICK`; or, still alive at the
/// deadline, handed to the reaper of deleted children, its one owner from
/// then on, with no status made up for it.
pub(crate) fn call_process_reap(cx: &mut Leaf<'_>, pid: i32, fds: &[(RawFd, i16)], grace: Duration) -> ChildEnd {
    let end = crate::host::monotonic() + grace;
    while !sp::exited(pid) {
        let left = end.saturating_duration_since(crate::host::monotonic());
        if left.is_zero() { break; }
        let _ = cx.block(&WaitRecord::child(fds.to_vec(), Some(left.min(CHILD_TICK)), Quit::Never, false).at("call-process-reap"));
    }
    if sp::exited(pid) {
        // Dead, or no child of ours any more: nothing left to own.
        let _ = sp::wait_blocking(pid);
        return ChildEnd::Reaped;
    }
    cx.vm.subprocesses.deleted.push((pid, None));
    ChildEnd::HandedOff
}

impl Leaf<'_> {
    /// The quit call-process's wait took, raised again once the output read
    /// before it is inserted (`romacs--call-process-quit`): C-g's, as
    /// `maybe_quit` raised it, so the expansion it leaves defers it
    /// (`quit_watched`). Only TOKEN, the wait's own and not yet raised,
    /// makes it C-g's, and is taken: any other (from a macro, say, or a
    /// token already raised) signals a plain quit, which an expansion treats
    /// as any error.
    pub(crate) fn call_process_requit(&mut self, token: Value) -> Fault {
        if self.take_requit(token) { self.vm.mutator.quit_unwinding = true; }
        Fault::Signal(self.sym("quit"), Value::NIL)
    }

    /// TOKEN, outstanding (in [`REQUITS`]) until raised again or retired,
    /// as the token of a quit a call-process wait took and returns with the
    /// output read before it. TOKEN is the caller's fresh cons, known by
    /// `eq` alone, so no number or other value stands for it.
    pub(crate) fn issue_requit(&mut self, token: Value) {
        let outstanding = self.hidden_value(REQUITS);
        let outstanding = self.cons(token, outstanding);
        self.set_hidden_value(REQUITS, outstanding);
    }

    /// Whether TOKEN is outstanding, which it then is not.
    pub(crate) fn take_requit(&mut self, token: Value) -> bool {
        let (mut kept, mut found, mut tail) = (Vec::new(), false, self.hidden_value(REQUITS));
        while let Some((car, cdr)) = self.pair(tail) {
            if car == token { found = true } else { kept.push(car) }
            tail = cdr;
        }
        if found {
            let rest = kept.into_iter().rev().fold(Value::NIL, |list, t| self.cons(t, list));
            self.set_hidden_value(REQUITS, rest);
        }
        found
    }
}

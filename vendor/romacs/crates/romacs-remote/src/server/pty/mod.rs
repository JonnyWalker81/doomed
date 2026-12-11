//! Daemon-owned persistent PTYs (`PtyOpen`, `PtyList`, `PtyAttach`,
//! `PtyDetach`, `PtyClose`): they outlive the client session that opened
//! them, keep draining their master into a bounded ring while no client is
//! attached, and replay that ring to the next client that attaches. Only
//! the attached session may type into, resize or signal one.
mod pump;
mod ring;

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use romacs_keeper::spawn;
use romacs_remote_proto::msg::{ErrorCode, Event, Frame, PtyInfo, Response, RpcError};
use rustix::pipe::{PipeFlags, pipe_with};
use rustix::process::Signal;
use rustix::termios::{Winsize, tcgetpgrp, tcsetwinsize};

use self::ring::{Ring, osc_title};
use super::proc;

/// Persistent PTY ids start here, disjoint from a session's `ProcSpawn` ids.
pub const PERSISTENT_ID_BASE: u64 = 1 << 40;
/// Recent raw output kept per PTY for replay on attach.
pub const RING_CAP: usize = 256 * 1024;
/// Frames a subscriber may have queued before the reader waits for it.
const MAX_BACKLOG: usize = 256;
/// How long a full subscriber may hold the reader before it is dropped.
const STALL_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// How long typed input may wait for room in a PTY that is not reading.
const INPUT_TIMEOUT: Duration = Duration::from_secs(5);
const SIGHUP: i32 = 1;
const SIGKILL: i32 = 9;

/// Whether `proc_id` names a persistent PTY rather than a session process.
pub fn is_persistent_id(proc_id: u64) -> bool {
    proc_id >= PERSISTENT_ID_BASE
}

/// What `PtyOpen` asks for.
pub struct OpenSpec {
    pub name: Option<String>,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
}

type ExitStatus = (Option<i32>, Option<i32>);

struct Subscriber {
    session: u64,
    tx: Sender<Frame>,
}

struct PtyState {
    ring: Ring,
    cols: u16,
    rows: u16,
    subscriber: Option<Subscriber>,
    /// The child's status once reaped, before the reader delivers it.
    reaped: Option<ExitStatus>,
    /// The status delivered after the child's last output.
    exit: Option<ExitStatus>,
    title: Option<String>,
}

impl PtyState {
    /// Send `ev` to the subscriber, dropping it once its session is gone.
    fn forward(&mut self, ev: Event) {
        let Some(sub) = &self.subscriber else { return };
        if sub.tx.send(Frame::Event(ev)).is_err() {
            self.subscriber = None;
        }
    }

    fn drop_subscriber(&mut self, session: u64) {
        if self.subscriber.as_ref().is_some_and(|s| s.session == session) {
            self.subscriber = None;
        }
    }

    /// Make `next` the subscriber; a different session it replaces is told
    /// it is detached, so its client ends instead of waiting on silence.
    fn replace_subscriber(&mut self, proc_id: u64, next: Option<Subscriber>) {
        let old = std::mem::replace(&mut self.subscriber, next);
        let new_session = self.subscriber.as_ref().map(|s| s.session);
        if let Some(old) = old.filter(|o| Some(o.session) != new_session) {
            let _ = old.tx.send(Frame::Event(Event::PtyDetached { proc_id }));
        }
    }

    fn is_owner(&self, session: u64) -> bool {
        self.subscriber.as_ref().is_some_and(|s| s.session == session)
    }
}

struct PersistentPty {
    proc_id: u64,
    name: Option<String>,
    pid: i32,
    pidfd: OwnedFd,
    cwd: String,
    /// Non-blocking: the reader polls it, and input waits for room bounded.
    master: OwnedFd,
    /// Serializes input so concurrent writes never interleave.
    input: Mutex<()>,
    /// Set once the PTY is closed or its exit delivered: input stops.
    closed: AtomicBool,
    /// Write end of the reader's wake pipe.
    wake: OwnedFd,
    state: Mutex<PtyState>,
    exited: Condvar,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PersistentPty {
    fn info(&self, st: &PtyState) -> PtyInfo {
        PtyInfo {
            proc_id: self.proc_id,
            name: self.name.clone(),
            pid: self.pid.cast_unsigned(),
            cwd: self.cwd.clone(),
            cols: st.cols,
            rows: st.rows,
            attached: st.subscriber.is_some(),
            running: st.exit.is_none(),
            exit_code: st.exit.and_then(|e| e.0),
            signal: st.exit.and_then(|e| e.1),
            title: st.title.clone(),
        }
    }

    fn running(&self) -> bool {
        lock(&self.state).exit.is_none()
    }

    fn wake(&self) {
        let _ = rustix::io::write(&self.wake, &[1]);
    }

    /// The state, locked, if `session` is the attached one.
    fn owned_state(&self, session: u64) -> Result<MutexGuard<'_, PtyState>, RpcError> {
        let st = lock(&self.state);
        if st.is_owner(session) {
            return Ok(st);
        }
        let msg = format!("Persistent PTY {} is attached to another client", self.proc_id);
        Err(RpcError::new(ErrorCode::PermissionDenied, msg))
    }

    /// Write all of `data`, waiting for room at most `INPUT_TIMEOUT` and
    /// never past the PTY's close.
    fn write_input(&self, data: &[u8]) -> Result<(), RpcError> {
        let _serial = lock(&self.input);
        let deadline = Instant::now() + INPUT_TIMEOUT;
        let mut rest = data;
        while !rest.is_empty() {
            if self.closed.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return Err(RpcError::new(ErrorCode::Io, "Persistent PTY input blocked or closed"));
            }
            match rustix::io::write(&self.master, rest) {
                Ok(n) => rest = &rest[n..],
                Err(rustix::io::Errno::AGAIN) => pump::wait_writable(&self.master),
                Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(RpcError::from_io(&e.into())),
            }
        }
        Ok(())
    }

    /// Hold the reader while the subscriber's queue is full, so a slow live
    /// client throttles the PTY as ssh would. One stalled past
    /// `STALL_TIMEOUT` is told it is detached and dropped, and the PTY runs
    /// on into its ring.
    fn throttle(&self) {
        let Some((session, tx)) = lock(&self.state).subscriber.as_ref().map(|s| (s.session, s.tx.clone())) else {
            return;
        };
        let start = Instant::now();
        while tx.len() > MAX_BACKLOG {
            if start.elapsed() >= STALL_TIMEOUT {
                let mut st = lock(&self.state);
                if st.is_owner(session) {
                    st.replace_subscriber(self.proc_id, None);
                }
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn publish(&self, data: &[u8]) {
        let mut st = lock(&self.state);
        st.ring.push(data);
        if let Some(title) = osc_title(data) {
            st.title = Some(title);
        }
        st.forward(Event::ProcOutput { proc_id: self.proc_id, stderr: false, data: data.to_vec() });
    }

    /// Record the exit; report whether an attached client was told of it.
    fn finish(&self, status: ExitStatus) -> bool {
        let mut st = lock(&self.state);
        self.closed.store(true, Ordering::Relaxed);
        st.exit = Some(status);
        let (exit_code, signal) = status;
        st.forward(Event::ProcExit { proc_id: self.proc_id, exit_code, signal });
        self.exited.notify_all();
        st.subscriber.is_some()
    }

    fn wait_exited(&self, timeout: Duration) -> bool {
        let st = lock(&self.state);
        let (st, _) = self
            .exited
            .wait_timeout_while(st, timeout, |s| s.exit.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        st.exit.is_some()
    }

    /// Resize the PTY; the caller holds its state.
    fn resize(&self, st: &mut PtyState, cols: u16, rows: u16) {
        let ws = Winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        let _ = tcsetwinsize(self.master.as_fd(), ws);
        st.cols = cols;
        st.rows = rows;
    }

    /// Ask the foreground job to redraw, as a reattached screen starts blank.
    fn redraw(&self) {
        if let Ok(pgrp) = tcgetpgrp(self.master.as_fd()) {
            let _ = rustix::process::kill_process_group(pgrp, Signal::WINCH);
        }
    }
}

type PtyMap = Arc<Mutex<HashMap<u64, Arc<PersistentPty>>>>;

/// Every persistent PTY of one daemon, shared by all its client sessions.
pub struct PtyRegistry {
    next_id: AtomicU64,
    next_session: AtomicU64,
    ptys: PtyMap,
}

impl Default for PtyRegistry {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(first_id()),
            next_session: AtomicU64::new(1),
            ptys: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

/// The first id of a daemon: random bits above `PERSISTENT_ID_BASE`, so a
/// stale id from an earlier daemon does not name a new one's PTY.
fn first_id() -> u64 {
    let mut seed = [0u8; 4];
    let _ = getrandom::fill(&mut seed);
    PERSISTENT_ID_BASE + (u64::from(u32::from_le_bytes(seed)) << 16)
}

fn not_found(proc_id: u64) -> RpcError {
    RpcError::new(ErrorCode::NotFound, format!("Unknown persistent PTY {proc_id}"))
}

impl PtyRegistry {
    /// A fresh id naming one client session's subscriptions.
    pub fn new_session(&self) -> u64 {
        self.next_session.fetch_add(1, Ordering::Relaxed)
    }

    fn get(&self, proc_id: u64) -> Result<Arc<PersistentPty>, RpcError> {
        lock(&self.ptys).get(&proc_id).cloned().ok_or_else(|| not_found(proc_id))
    }

    /// Spawn a PTY for `spec`, or return the running one of its name.
    pub fn open(&self, spec: OpenSpec) -> Result<Response, RpcError> {
        let mut map = lock(&self.ptys);
        if let Some(name) = &spec.name {
            if let Some(pty) = map.values().find(|p| p.name.as_ref() == Some(name) && p.running()) {
                let info = pty.info(&lock(&pty.state));
                return Ok(Response::PtyOpened { info, created: false });
            }
            map.retain(|_, p| p.name.as_ref() != Some(name));
        }
        let (pty, wake) = self.spawn(spec)?;
        let pty = Arc::new(pty);
        let info = pty.info(&lock(&pty.state));
        if let Err(err) = pump::start(&pty, wake, Arc::clone(&self.ptys)) {
            let _ = spawn::signal(&pty.pidfd, None, SIGKILL);
            return Err(err);
        }
        map.insert(pty.proc_id, pty);
        Ok(Response::PtyOpened { info, created: true })
    }

    /// Spawn the child; return its PTY and the read end of its wake pipe.
    fn spawn(&self, spec: OpenSpec) -> Result<(PersistentPty, OwnedFd), RpcError> {
        let program = default_program(&spec.program);
        let cwd = resolve_cwd(&spec.cwd);
        let (wake_rx, wake_tx) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)
            .map_err(|e| RpcError::from_io(&e.into()))?;
        let child = proc::spawn_pty(&program, &spec.args, &cwd, &spec.env, (spec.cols, spec.rows))?;
        rustix::io::ioctl_fionbio(&child.master, true).map_err(|e| RpcError::from_io(&e.into()))?;
        let pty = PersistentPty {
            proc_id: self.next_id.fetch_add(1, Ordering::Relaxed),
            name: spec.name,
            pid: child.pid,
            pidfd: child.pidfd,
            cwd,
            master: child.master,
            input: Mutex::new(()),
            closed: AtomicBool::new(false),
            wake: wake_tx,
            state: Mutex::new(PtyState {
                ring: Ring::new(RING_CAP),
                cols: spec.cols,
                rows: spec.rows,
                subscriber: None,
                reaped: None,
                exit: None,
                title: None,
            }),
            exited: Condvar::new(),
        };
        Ok((pty, wake_rx))
    }

    pub fn list(&self) -> Response {
        let map = lock(&self.ptys);
        let mut infos: Vec<PtyInfo> = map.values().map(|p| p.info(&lock(&p.state))).collect();
        infos.sort_by_key(|i| i.proc_id);
        Response::PtyList(infos)
    }

    /// Subscribe `session` to the PTY, taking it over from any other
    /// session, after replaying its ring; an exited PTY is then forgotten.
    pub fn attach(&self, proc_id: u64, session: u64, tx: &Sender<Frame>, cols: u16, rows: u16) -> Result<Response, RpcError> {
        let pty = self.get(proc_id)?;
        let (info, exited) = {
            let mut st = lock(&pty.state);
            pty.resize(&mut st, cols, rows);
            let replay = st.ring.contents();
            if !replay.is_empty() {
                let _ = tx.send(Frame::Event(Event::ProcOutput { proc_id, stderr: false, data: replay }));
            }
            st.replace_subscriber(proc_id, Some(Subscriber { session, tx: tx.clone() }));
            if let Some((exit_code, signal)) = st.exit {
                st.forward(Event::ProcExit { proc_id, exit_code, signal });
            }
            (pty.info(&st), st.exit.is_some())
        };
        if exited {
            lock(&self.ptys).remove(&proc_id);
        } else {
            pty.redraw();
        }
        Ok(Response::PtyAttached(info))
    }

    /// Unsubscribe `session` from the PTY; a newer subscriber is kept.
    pub fn detach(&self, proc_id: u64, session: u64) -> Result<Response, RpcError> {
        let pty = self.get(proc_id)?;
        lock(&pty.state).drop_subscriber(session);
        Ok(Response::Ok)
    }

    /// Unsubscribe `session` from every PTY: its client went away.
    pub fn detach_session(&self, session: u64) {
        for pty in lock(&self.ptys).values() {
            lock(&pty.state).drop_subscriber(session);
        }
    }

    /// Forget the PTY and hang it up: SIGHUP, then SIGKILL after a bound.
    pub fn close(&self, proc_id: u64) -> Result<Response, RpcError> {
        let pty = lock(&self.ptys).remove(&proc_id).ok_or_else(|| not_found(proc_id))?;
        pty.closed.store(true, Ordering::Relaxed);
        if pty.running() {
            let _ = spawn::signal(&pty.pidfd, None, SIGHUP);
            if !pty.wait_exited(CLOSE_GRACE) {
                let _ = spawn::signal(&pty.pidfd, None, SIGKILL);
                pty.wait_exited(CLOSE_GRACE);
            }
        }
        Ok(Response::Ok)
    }

    /// Type `data` into the PTY, for its attached `session` only.
    pub fn input(&self, proc_id: u64, session: u64, data: &[u8], eof: bool) -> Result<Response, RpcError> {
        let pty = self.get(proc_id)?;
        drop(pty.owned_state(session)?);
        pty.write_input(data)?;
        if eof {
            pty.write_input(&[0x04])?;
        }
        Ok(Response::Ok)
    }

    /// Resize the PTY, for its attached `session` only.
    pub fn resize(&self, proc_id: u64, session: u64, cols: u16, rows: u16) -> Result<Response, RpcError> {
        let pty = self.get(proc_id)?;
        let mut st = pty.owned_state(session)?;
        pty.resize(&mut st, cols, rows);
        Ok(Response::Ok)
    }

    /// Signal the PTY's child, for its attached `session` only.
    pub fn signal(&self, proc_id: u64, session: u64, sig: i32) -> Result<Response, RpcError> {
        let pty = self.get(proc_id)?;
        let _owner = pty.owned_state(session)?;
        let _ = spawn::signal(&pty.pidfd, None, sig);
        Ok(Response::Ok)
    }
}

fn default_program(program: &str) -> String {
    if !program.is_empty() {
        return program.to_owned();
    }
    std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".to_owned())
}

fn resolve_cwd(cwd: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_owned());
    match cwd.strip_prefix('~') {
        _ if cwd.is_empty() => home,
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
        _ => cwd.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_cwd;

    #[test]
    fn resolve_cwd_expands_home() {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_owned());
        assert_eq!(resolve_cwd(""), home);
        assert_eq!(resolve_cwd("~"), home);
        assert_eq!(resolve_cwd("~/src"), format!("{home}/src"));
        assert_eq!(resolve_cwd("/etc"), "/etc");
    }
}

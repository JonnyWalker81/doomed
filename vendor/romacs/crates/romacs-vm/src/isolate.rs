//! Isolates: worker VMs in child processes that exchange frozen values and text
//! (vm-concurrency design §4, §4.6). This is the substrate the Lisp half
//! (lisp/vm/isolate.el) drives: spawning a worker with a control socket,
//! packets in either direction, waiting on the sockets and
//! on the workers' pidfds, signals, and the children a worker reports so the
//! parent can reach their process groups after a kill.
//!
//! A packet is a frame: KIND, GENERATION, then either the frozen encoding
//! inline (below a page) or a sealed memfd passed beside the packet. The
//! same frame carries a job, a result, an error or a message; what the value
//! means is the Lisp half's. A frozen value waits in the peer's inbox as
//! bytes or a descriptor until Lisp takes it, when it is attached as a
//! frozen region (`frozen.rs`). A text frame carries inline UTF-8 and is
//! delivered as an ordinary string.
//!
//! Lifecycle, as the design states it: a worker installs `PR_SET_PDEATHSIG`
//! and checks its parent's pid; SIGTERM ends its loop and drops its VM, whose
//! subprocess table sends SIGHUP to each unreaped child's group; after a
//! SIGKILL the parent signals, through the pidfds the worker reported and had
//! not retired, the original process group of each such child
//! (`PIDFD_SIGNAL_PROCESS_GROUP`, Linux 6.9+); a kernel without the flag
//! signals the leader alone and says so. SIGUSR1 is the interrupt the
//! engine's safepoints turn into `quit` (`threaded.rs`).
use super::*;
use crate::frozen::{Backing, INLINE_LIMIT};
use std::collections::VecDeque;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

const HEADER: usize = 10;
/// A packet buffer: the header, an inline frozen encoding, and slack for
/// hello.
const PACKET: usize = INLINE_LIMIT + 1024;
const FLAG_SEALED: u8 = 1;
/// How long a worker has to end after SIGTERM, past `isolate-kill-timeout',
/// the spawner's own escalation while it lives.
const TERMINATION_SECONDS: u32 = 2;

/// Frame kinds. `fork' (spawner to zygote: make a child, whose socket
/// rides beside the frame), `forked' (zygote to spawner: its pid and
/// pidfd) and `reaped' (zygote to spawner: a child's wait status) are the
/// zygote protocol (worker-vms design §2.2); `died` is never sent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Kind {
    Hello = 1, Job = 2, Result = 3, Error = 4, Message = 5, Child = 6, Retire = 7, Bye = 8, Died = 9, Interrupt = 10,
    Fork = 11, Forked = 12, Reaped = 13, Memory = 14, Text = 15,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Kind::Hello => "hello", Kind::Job => "job", Kind::Result => "result", Kind::Error => "error", Kind::Message => "message",
            Kind::Child => "child", Kind::Retire => "retire", Kind::Bye => "bye", Kind::Died => "died", Kind::Interrupt => "interrupt",
            Kind::Fork => "fork", Kind::Forked => "forked", Kind::Reaped => "reaped", Kind::Memory => "memory", Kind::Text => "text",
        }
    }
    /// The kinds Lisp posts (`romacs--isolate-post').
    const POSTED: [Kind; 10] = [Kind::Hello, Kind::Job, Kind::Result, Kind::Error, Kind::Message, Kind::Child, Kind::Retire,
                               Kind::Bye, Kind::Interrupt, Kind::Text];
    /// `memory` is among them, never among `POSTED`:
    /// only Rust sends it (a job child's `job_memory_exit`).
    const RECEIVED: [Kind; 14] = [Kind::Hello, Kind::Job, Kind::Result, Kind::Error, Kind::Message, Kind::Child, Kind::Retire, Kind::Bye,
                                  Kind::Interrupt, Kind::Fork, Kind::Forked, Kind::Reaped, Kind::Memory, Kind::Text];
    pub(crate) fn parse(name: &str) -> Option<Self> {
        Self::POSTED.into_iter().find(|k| k.name() == name)
    }
    fn of(byte: u8) -> Option<Self> {
        Self::RECEIVED.into_iter().find(|k| *k as u8 == byte)
    }
}

pub(crate) enum Payload {
    None,
    Frozen(Backing),
    /// A frame whose value cannot be read (a sealed frame that came
    /// without its descriptor): taken as its generation's frame error.
    Unreadable(&'static str),
    Text(String),
    Status(i32),
    /// A `fork' frame's socket, the child's end.
    Socket(OwnedFd),
}

fn inline_text(bytes: &[u8]) -> Result<&str> {
    if bytes.len() > INLINE_LIMIT {
        return Err(format!("Isolate text frame exceeds the {INLINE_LIMIT}-byte inline limit"));
    }
    std::str::from_utf8(bytes).map_err(|_| "Isolate text frame requires valid UTF-8".into())
}

fn receive_text(bytes: &[u8], flags: u8, fds: &[OwnedFd]) -> std::io::Result<Payload> {
    if flags != 0 || !fds.is_empty() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "Isolate text frame must be inline"));
    }
    let text = inline_text(bytes).map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    Ok(Payload::Text(text.to_owned()))
}

fn decode_generation(bytes: [u8; 8]) -> std::io::Result<u64> {
    let generation = u64::from_le_bytes(bytes);
    if generation > Value::MAX_FIXNUM as u64 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "isolate frame generation is outside the fixnum range"));
    }
    Ok(generation)
}

/// What a frame reports, taken as it is read rather than queued for Lisp:
/// a worker's subprocess spawned (`child`) or reaped (`retire`), a
/// zygote's child forked (`forked`, for the spawner's worker ID) or reaped
/// (`reaped`).
pub(crate) enum Report {
    Child(i32, Option<OwnedFd>),
    Retire(i32),
    Forked { id: u64, pid: i32, pidfd: Option<OwnedFd> },
    Reaped { pid: i32, status: i32 },
}

/// How a worker ended: its wait status, or unknown (a forked worker,
/// which only its zygote can reap, dead before the zygote's report came).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Exit { Status(i32), Unknown }

/// A frame of KIND and GENERATION whose body is INTS.
fn report_frame(kind: Kind, generation: u64, ints: &[i32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER + 4 * ints.len());
    bytes.push(kind as u8);
    bytes.extend_from_slice(&generation.to_le_bytes());
    bytes.push(0);
    for int in ints { bytes.extend_from_slice(&int.to_le_bytes()); }
    bytes
}

pub(crate) struct Frame {
    pub(crate) kind: Kind,
    pub(crate) generation: u64,
    pub(crate) payload: Payload,
}

/// One end of a control socket and the frames read from it.
pub(crate) struct Peer {
    socket: std::sync::Arc<OwnedFd>,
    inbox: VecDeque<Frame>,
    closed: bool,
}

impl Peer {
    fn new(socket: OwnedFd) -> Self {
        Peer { socket: std::sync::Arc::new(socket), inbox: VecDeque::new(), closed: false }
    }

    /// Send a frame; with WAIT, a full peer buffer is waited for (the
    /// worker's replies are mandatory), giving up on termination or a
    /// closed peer.
    fn send(&self, kind: Kind, generation: u64, payload: &Payload, wait: bool) -> std::io::Result<()> {
        let mut bytes = Vec::with_capacity(HEADER + 64);
        bytes.push(kind as u8);
        bytes.extend_from_slice(&generation.to_le_bytes());
        bytes.push(0);
        let mut fd = None;
        match payload {
            Payload::None => {}
            Payload::Text(text) => bytes.extend_from_slice(text.as_bytes()),
            Payload::Status(status) => bytes.extend_from_slice(&status.to_le_bytes()),
            Payload::Frozen(Backing::Inline(inline)) => bytes.extend_from_slice(inline),
            Payload::Frozen(Backing::Sealed(file)) => { bytes[9] = FLAG_SEALED; fd = Some(file.as_fd()); }
            Payload::Socket(socket) => fd = Some(socket.as_fd()),
            // Only a received frame is unreadable.
            Payload::Unreadable(reason) => return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, *reason)),
        }
        self.send_bytes(&bytes, fd, wait)
    }

    /// Send BYTES, one packet, with FD beside it; WAIT as `send'.
    fn send_bytes(&self, bytes: &[u8], fd: Option<BorrowedFd<'_>>, wait: bool) -> std::io::Result<()> {
        loop {
            match crate::host::send_packet(self.socket.as_fd(), bytes, fd) {
                Err(e) if wait && e.kind() == std::io::ErrorKind::WouldBlock => {
                    if crate::host::terminate_pending() { return Err(e); }
                    let ready = crate::subprocess::poll(&[(self.socket.as_raw_fd(), libc::POLLOUT)], Some(std::time::Duration::from_millis(200)))?;
                    if ready.first().is_some_and(|r| r & (libc::POLLERR | libc::POLLHUP) != 0) { return Err(e); }
                }
                other => return other,
            }
        }
    }

    /// Read every packet the socket holds now (`receive` each): how many.
    fn drain(&mut self, mut report: impl FnMut(Report)) -> std::io::Result<usize> {
        let mut read = 0;
        while !self.closed {
            match self.receive(&mut report) {
                Ok(Received::Frame) => read += 1,
                Ok(Received::Nothing) | Ok(Received::Closed) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(read)
    }

    /// Read one packet into the inbox: the frame, or a process report,
    /// which REPORT takes.
    fn receive(&mut self, report: &mut impl FnMut(Report)) -> std::io::Result<Received> {
        let received = match crate::host::recv_packet(self.socket.as_fd(), PACKET) {
            // A peer that died with frames of ours unread: the error comes
            // once, ahead of its own last frames and then the close.
            Err(e) if e.raw_os_error() == Some(libc::ECONNRESET) => crate::host::recv_packet(self.socket.as_fd(), PACKET),
            first => first,
        };
        let received = match received {
            Ok(received) => received,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(Received::Nothing),
            Err(e) => return Err(e),
        };
        let Some((bytes, mut fds)) = received else {
            self.closed = true;
            return Ok(Received::Closed);
        };
        if bytes.len() < HEADER { return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "short isolate frame")); }
        let kind = Kind::of(bytes[0]).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "unknown isolate frame"))?;
        let generation = decode_generation(bytes[1..9].try_into().unwrap())?;
        let sealed = bytes[9] & FLAG_SEALED != 0;
        let body = &bytes[HEADER..];
        let int = |at: usize| -> std::io::Result<i32> {
            let bytes = body.get(at..at + 4).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "short report frame"))?;
            Ok(i32::from_le_bytes(bytes.try_into().unwrap()))
        };
        let payload = match kind {
            Kind::Child | Kind::Retire | Kind::Forked | Kind::Reaped => {
                report(match kind {
                    Kind::Child => Report::Child(int(0)?, fds.pop()),
                    Kind::Retire => Report::Retire(int(0)?),
                    Kind::Forked => Report::Forked { id: generation, pid: int(0)?, pidfd: fds.pop() },
                    _ => Report::Reaped { pid: int(0)?, status: int(4)? },
                });
                return Ok(Received::Frame);
            }
            Kind::Fork => Payload::Socket(fds.pop().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "fork frame without a socket"))?),
            Kind::Hello => Payload::Text(String::from_utf8_lossy(body).into_owned()),
            Kind::Text => receive_text(body, bytes[9], &fds)?,
            Kind::Bye | Kind::Interrupt | Kind::Memory => Payload::None,
            Kind::Job | Kind::Result | Kind::Error | Kind::Message => {
                if sealed {
                    fds.pop().map_or(Payload::Unreadable("sealed frame without a descriptor"),
                                     |fd| Payload::Frozen(Backing::Sealed(std::sync::Arc::new(std::fs::File::from(fd)))))
                } else {
                    Payload::Frozen(Backing::Inline(std::sync::Arc::new(body.to_vec())))
                }
            }
            Kind::Died => unreachable!("never sent"),
        };
        self.inbox.push_back(Frame { kind, generation, payload });
        Ok(Received::Frame)
    }
}

enum Received { Frame, Nothing, Closed }

/// Read what worker ID's socket holds: its subprocess reports into its
/// children, and a zygote's fork reports into FORKED and REAPED. Whether
/// anything was read.
fn drain_worker(id: u64, worker: &mut Worker, forked: &mut Vec<(u64, i32, Option<OwnedFd>)>, reaped: &mut Vec<(u64, i32, i32)>) -> std::io::Result<bool> {
    let children = &mut worker.children;
    let read = worker.peer.drain(|report| match report {
        Report::Child(pid, pidfd) => { children.insert(pid, pidfd); }
        Report::Retire(pid) => { children.remove(&pid); }
        Report::Forked { id: child, pid, pidfd } => forked.push((child, pid, pidfd)),
        Report::Reaped { pid, status } => reaped.push((id, pid, status)),
    })?;
    Ok(read > 0)
}

/// Whether forked WORKER, of zygote ZYGOTE, is gone without a pidfd to
/// say so: never forked and its zygote dead (or forgotten), or forked
/// with no pidfd and its socket closed.
fn unforkable(workers: &HashMap<u64, Worker>, zygote: u64, worker: &Worker) -> bool {
    if worker.pid == 0 {
        workers.get(&zygote).is_none_or(|z| z.status.is_some())
    } else {
        worker.pidfd.is_none() && worker.peer.closed
    }
}

/// A worker this VM spawned, or had a zygote fork.
pub(crate) struct Worker {
    peer: Peer,
    /// 0 for a forked worker until its zygote's `forked' report.
    pid: i32,
    pidfd: Option<OwnedFd>,
    /// The children it reported and has not retired: pid to pidfd.
    children: HashMap<i32, Option<OwnedFd>>,
    status: Option<Exit>,
    /// The zygote that forks it, which alone can reap it.
    zygote: Option<u64>,
    /// The wait status its zygote reported.
    reported: Option<i32>,
    /// The strongest signal asked of it before its zygote reported it,
    /// sent once the report comes (`Vm::isolate_signal`).
    held: Option<i32>,
}

impl Worker {
    /// Send it SIGNAL, through its pidfd when it has one. Gone already is
    /// no error for a forked worker, which its zygote reaps.
    fn signal(&self, signal: i32) -> std::io::Result<()> {
        let sent = match &self.pidfd {
            Some(pidfd) => crate::host::pidfd_send_signal(pidfd.as_fd(), signal, false),
            None => crate::host::kill(self.pid, signal),
        };
        match sent {
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) && self.zygote.is_some() => Ok(()),
            other => other,
        }
    }

    /// It ended as EXIT: published as one Died frame.
    fn die(&mut self, exit: Exit) {
        self.status = Some(exit);
        let payload = match exit { Exit::Status(status) => Payload::Status(status), Exit::Unknown => Payload::None };
        self.peer.inbox.push_back(Frame { kind: Kind::Died, generation: 0, payload });
    }

    /// Its pidfd has turned readable: its exit, reaping it when it is
    /// this VM's child.
    fn exited(&self) -> Option<Exit> {
        match self.zygote {
            Some(_) => Some(self.reported.map_or(Exit::Unknown, Exit::Status)),
            None => crate::subprocess::wait_status(self.pid, rustix::process::WaitOptions::empty()).map(Exit::Status),
        }
    }
}

/// The pool's memory, measured off the evaluator: reading a process's
/// `smaps_rollup' walks its page tables, milliseconds each, tens with a
/// pool running, which a session must not wait for at a dispatch.
#[derive(Default)]
struct PoolMemory {
    /// The processes to measure, as the evaluator last saw them.
    // CELL(Plain)
    pids: std::sync::Mutex<Vec<i32>>,
    /// Their proportional memory together, in kilobytes.
    kilobytes: std::sync::atomic::AtomicU64,
}

impl PoolMemory {
    /// Measure every half second, at a worker's priority, until the VM
    /// that owns MEMORY is gone.
    fn sample(memory: std::sync::Weak<PoolMemory>) {
        // HOST(thread): the pool's memory sampler thread, which holds no Vm
        crate::host::lower_priority(crate::host::Priority::Worker);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let Some(memory) = memory.upgrade() else { return };
            let pids = memory.pids.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            let total = pids.iter().filter_map(|&pid| crate::host::process_pss(pid)).sum();
            memory.kilobytes.store(total, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[derive(Default)]
pub(crate) struct Isolates {
    workers: HashMap<u64, Worker>,
    /// In a spawner, from its first use (`isolate_pool_memory').
    pool_memory: Option<std::sync::Arc<PoolMemory>>,
    next: u64,
    /// In a worker: the socket to its spawner.
    parent: Option<Peer>,
    /// In a worker: the running job's claim, the index of its marker entry
    /// on the signal-handler stack and its generation
    /// (`Vm::isolate_claim').
    claim: Option<(usize, u64)>,
    /// In a zygote: the sockets of children asked for, by generation,
    /// from their `fork' frames until forked.
    fork_sockets: HashMap<u64, OwnedFd>,
    /// In a zygote: its children not yet reaped, pid to pidfd.
    forked: HashMap<i32, OwnedFd>,
    /// In a zygote: children forked and not yet reported, by generation:
    /// pid and the gate's write end, which lets the child run.
    unreleased: HashMap<u64, (i32, OwnedFd)>,
}

impl Isolates {
    pub(crate) fn is_empty(&self) -> bool {
        self.workers.is_empty() && self.parent.is_none() && self.pool_memory.is_none() && self.claim.is_none()
    }
}

/// The build this process is, as its embedder named it once at start
/// (`set_build_id`), else this crate's own (`VM2_COMPILER_ID`, its sources
/// and features): a worker's binary identity. A fork has its zygote's, being
/// its image.
static BUILD_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Name the build this process is, once, before it spawns or serves a
/// worker: the executable's `ROMACS_BUILD_ID`. A later call is ignored.
pub fn set_build_id(id: &str) {
    let _ = BUILD_ID.set(id.to_owned());
}

/// This process's binary identity (`set_build_id`).
pub(crate) fn build_id() -> &'static str {
    BUILD_ID.get().map_or(env!("VM2_COMPILER_ID"), String::as_str)
}

/// The hello a worker sends first: binary identity and boot.
pub(crate) fn hello(boot: &str) -> String {
    format!("romacs-isolate\n{}\n{boot}", build_id())
}

/// The worker's parent socket, for what runs off the VM: the reports of the
/// commands it starts (`process_jobs.rs`, `subprocess.rs`) and a job's
/// memory exit. Weak, so it ends with the VM's parent peer; a forked child
/// drops the zygote's and adopts its own (`fork_child_reinit').
static PARENT_SOCKET: std::sync::Mutex<std::sync::Weak<OwnedFd>> = std::sync::Mutex::new(std::sync::Weak::new());

fn parent_socket() -> Option<std::sync::Arc<OwnedFd>> {
    PARENT_SOCKET.lock().unwrap_or_else(std::sync::PoisonError::into_inner).upgrade()
}

/// How long a `memory' frame or a command's report waits for room in the
/// spawner's socket; past it the frame or report is lost.
const REPORT_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Send BYTES to the spawner over SOCKET, one packet with PIDFD beside it,
/// waiting up to REPORT_WAIT for room.
fn send_report(socket: BorrowedFd<'_>, bytes: &[u8], pidfd: Option<BorrowedFd<'_>>) -> std::io::Result<()> {
    let deadline = crate::host::monotonic() + REPORT_WAIT;
    loop {
        match crate::host::send_packet(socket, bytes, pidfd) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let left = deadline.saturating_duration_since(crate::host::monotonic());
                if left.is_zero() { return Err(e); }
                crate::subprocess::poll(&[(socket.as_raw_fd(), libc::POLLOUT)], Some(left))?;
            }
            sent => return sent,
        }
    }
}

/// The fixed exit status of a job child that grew past its budget: a
/// diagnostic only; the reason travels as a `memory' frame.
const JOB_MEMORY_EXIT: i32 = 87;

/// End this job child at once, its heap grown past its budget: native, no
/// Lisp and no unwinding. One `memory' frame tells its spawner first, which
/// replies for the job with the budget it forked the child under; if that
/// frame finds no room the death reads as an ordinary one. The job's handlers,
/// finalizers, `post-gc-hook' and cleanups never see it; as for any death, its
/// spawner signals the groups of the commands it reported.
pub(crate) fn job_memory_exit() -> ! {
    if let Some(socket) = parent_socket() {
        let _ = send_report(socket.as_fd(), &report_frame(Kind::Memory, 0, &[]), None);
    }
    crate::host::exit_at_once(JOB_MEMORY_EXIT)
}

/// A child PID was spawned by this process: a worker reports it with a
/// pidfd, so its spawner can reach the child's group at the worker's death
/// (`subprocess::spawn`, `process_jobs`). Best effort: a command it could not
/// report outlives it, as after a crash (VM2-ISOLATE-MEMORY).
pub(crate) fn child_spawned(pid: i32) {
    if let Some(socket) = parent_socket() {
        let pidfd = crate::host::pidfd_open(pid);
        let _ = send_report(socket.as_fd(), &report_frame(Kind::Child, 0, &[pid]), pidfd.as_ref().map(|fd| fd.as_fd()));
    }
}

/// A child PID was reaped: its report is retired.
pub(crate) fn child_reaped(pid: i32) {
    if let Some(socket) = parent_socket() {
            let _ = crate::host::send_packet(socket.as_fd(), &report_frame(Kind::Retire, 0, &[pid]), None);
    }
}

impl Vm {
    /// Spawn a worker: PROGRAM with ARGS, its id. The first frame it sends
    /// is its hello, which `isolate_take` returns for the Lisp half to check.
    pub(crate) fn isolate_start(&mut self, program: &std::path::Path, args: &[std::ffi::OsString]) -> Result<u64> {
        let (ours, theirs) = crate::host::socketpair().map_err(|e| e.to_string())?;
        let pid = crate::host::spawn_isolate(program, args, theirs).map_err(|e| format!("Cannot start isolate worker: {e}"))?;
        let pidfd = crate::host::pidfd_open(pid);
        self.isolates.next += 1;
        let id = self.isolates.next;
        self.isolates.workers.insert(id, Worker { peer: Peer::new(ours), pid, pidfd, children: HashMap::default(), status: None, zygote: None, reported: None, held: None });
        Ok(id)
    }

    /// Ask zygote ZYGOTE, a worker that became one, for a child: a socket
    /// pair, the child's end sent in a `fork' frame. The child's id, its
    /// pid and pidfd known once the zygote reports it forked.
    pub(crate) fn isolate_fork_request(&mut self, zygote: u64) -> Result<u64> {
        let (ours, theirs) = crate::host::socketpair().map_err(|e| e.to_string())?;
        let id = self.isolates.next + 1;
        let peer = &self.isolates.workers.get(&zygote).ok_or_else(|| format!("no isolate {zygote}"))?.peer;
        peer.send(Kind::Fork, id, &Payload::Socket(theirs), false).map_err(|e| format!("Cannot ask zygote {zygote} to fork: {e}"))?;
        self.isolates.next = id;
        let worker = Worker { peer: Peer::new(ours), pid: 0, pidfd: None, children: HashMap::default(), status: None, zygote: Some(zygote), reported: None, held: None };
        self.isolates.workers.insert(id, worker);
        Ok(id)
    }

    /// In a zygote: fork the child the `fork' frame of GENERATION asked
    /// for. In the zygote, the child's pid; in the child, None, once it is
    /// a worker of the spawner's own (`fork_child_reinit'). The child runs
    /// nothing until `isolate_release' has reported it to the spawner: a
    /// zygote that dies first ends it unrun, so a job the spawner never
    /// heard was forked never ran. Refused while a thread other than the
    /// caller and the parked main thread runs: a fork keeps only the caller.
    pub(crate) fn isolate_fork(&mut self, generation: u64) -> Result<Option<i32>> {
        let socket = self.isolates.fork_sockets.remove(&generation).ok_or_else(|| format!("no fork asked as {generation}"))?;
        if let Some(refusal) = self.isolate_fork_refusal() { return Err(refusal); }
        let (gate, release) = crate::host::pipe().map_err(|e| format!("fork gate: {e}"))?;
        let zygote = crate::host::pid() as i32;
        let pid = crate::host::fork_isolate().map_err(|e| format!("fork: {e}"))?;
        if pid == 0 {
            drop(release);
            self.fork_child_reinit(socket, zygote, gate)?;
            return Ok(None);
        }
        drop((socket, gate));
        self.isolates.unreleased.insert(generation, (pid, release));
        Ok(Some(pid))
    }

    /// In a zygote: report the child forked for GENERATION to the
    /// spawner, with its pidfd, then let it run.
    pub(crate) fn isolate_release(&mut self, generation: u64) -> Result<()> {
        let (pid, release) = self.isolates.unreleased.remove(&generation).ok_or_else(|| format!("no child forked as {generation}"))?;
        let pidfd = crate::host::pidfd_open(pid);
        let parent = self.isolates.parent.as_ref().ok_or("a zygote serves a spawner")?;
        parent.send_bytes(&report_frame(Kind::Forked, generation, &[pid]), pidfd.as_ref().map(|fd| fd.as_fd()), true)
            .map_err(|e| format!("Cannot report a fork: {e}"))?;
        if let Some(pidfd) = pidfd { self.isolates.forked.insert(pid, pidfd); }
        crate::host::open_gate(release).map_err(|e| format!("Cannot release a child: {e}"))
    }

    /// The proportional memory of worker ID, or of every live worker, in
    /// kilobytes: a page shared between them counts once across the sum.
    pub(crate) fn isolate_pss(&self, id: Option<u64>) -> Result<u64> {
        let live = |worker: &Worker| if worker.status.is_none() && worker.pid != 0 { crate::host::process_pss(worker.pid) } else { None };
        Ok(match id {
            Some(id) => live(self.isolates.workers.get(&id).ok_or_else(|| format!("no isolate {id}"))?).unwrap_or(0),
            None => self.isolates.workers.values().filter_map(live).sum(),
        })
    }

    /// The pool's proportional memory in kilobytes, as last measured off
    /// the evaluator; the first use measures here, the pool being new.
    pub(crate) fn isolate_pool_memory(&mut self) -> u64 {
        let pids: Vec<i32> = self.isolates.workers.values().filter(|w| w.status.is_none() && w.pid != 0).map(|w| w.pid).collect();
        if let Some(memory) = &self.isolates.pool_memory {
            *memory.pids.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = pids;
            return memory.kilobytes.load(std::sync::atomic::Ordering::Relaxed);
        }
        let total: u64 = pids.iter().filter_map(|&pid| crate::host::process_pss(pid)).sum();
        let memory = std::sync::Arc::new(PoolMemory { pids: std::sync::Mutex::new(pids), kilobytes: total.into() });
        let sampler = std::sync::Arc::downgrade(&memory);
        // Without the thread the figure stays as first measured.
        // HOST(pure): starts a thread of this process, no outside resource (rule 5)
        let _ = std::thread::Builder::new().name("romacs-pool-memory".into()).stack_size(64 * 1024).spawn(move || PoolMemory::sample(sampler));
        self.isolates.pool_memory = Some(memory);
        total
    }

    /// The job whose claim stands: its marker entry is still at its index on
    /// the signal-handler stack, above the job's handler. Whatever removes that
    /// entry ends the claim with no code of its own: the handler's normal exit
    /// or landing (truncation to its mark), its engine's end, a caught panic
    /// (`Vm::catching`). O(1).
    pub(crate) fn isolate_claim(&self) -> Option<u64> {
        let (index, generation) = self.isolates.claim?;
        matches!(self.mutator.signal_handlers.get(index), Some(&crate::threaded::SignalHandler::Job(g)) if g == generation)
            .then_some(generation)
    }
    /// `romacs--isolate-claim': GENERATION's job runs from here, inside the
    /// handler that encloses the call, under a marker entry above it. Jobs
    /// do not nest.
    pub(crate) fn isolate_claim_job(&mut self, generation: u64) -> Result<()> {
        if let Some(running) = self.isolate_claim() {
            return Err(format!("Job {running} already runs here"));
        }
        self.isolates.claim = Some((self.mutator.signal_handlers.len(), generation));
        self.mutator.signal_handlers.push(crate::threaded::SignalHandler::Job(generation));
        Ok(())
    }
    /// Forget a claim whose entry is gone, as a world is normalized.
    pub(crate) fn isolate_forget_claim(&mut self) {
        self.isolates.claim = None;
    }

    /// In a child: BYTES of growth over the zygote's heap pace its
    /// collections (`set_job_budget`).
    pub(crate) fn isolate_job_budget(&mut self, bytes: usize) {
        self.set_job_budget(bytes);
    }

    /// In a zygote: its children not yet reaped.
    pub(crate) fn isolate_forked(&self) -> usize {
        self.isolates.forked.len()
    }

    /// Why this worker cannot fork now, or None.
    pub(crate) fn isolate_fork_refusal(&self) -> Option<String> {
        match crate::host::other_threads() {
            Ok(others) if others.is_empty() => None,
            Ok(others) => Some(format!("Threads {others:?} run beside the zygote's evaluator")),
            Err(e) => Some(format!("Cannot list threads: {e}")),
        }
    }

    /// In a child just forked from ZYGOTE, over SOCKET to the spawner: what
    /// is per process, reset (as `world_reinit' does for a restored
    /// process), then its hello. The heap, symbols and features are the
    /// zygote's, which is the point; a job brings its directory and
    /// bindings.
    /// It waits at GATE for the zygote's release, and exits unrun if the
    /// zygote ends first.
    fn fork_child_reinit(&mut self, socket: OwnedFd, zygote: i32, gate: OwnedFd) -> Result<()> {
        crate::host::forked_child_reset(zygote).map_err(|e| e.to_string())?;
        // HOST(escape): the worker exits when its gate closes unwritten: its parent sees the status
        if !crate::host::await_gate(gate) { std::process::exit(0); }
        // The zygote's children, requests and socket are not this child's.
        self.isolates.forked.clear();
        self.isolates.unreleased.clear();
        self.isolates.fork_sockets.clear();
        self.isolates.claim = None;
        self.isolates.parent = None;
        self.isolate_adopt_parent(socket);
        self.random = crate::random::Random::from_entropy();
        self.idle_since = None;
        self.gc.stress.rearm();
        self.reset_collection_counters();
        // A finalizer runs once: in the zygote, not in each child.
        self.finalizers.clear();
        self.doomed_finalizers.clear();
        self.post_gc_due = false;
        self.undo_offers_due = false;
        let hello = Payload::Text(hello("fork"));
        self.isolates.parent.as_ref().expect("adopted").send(Kind::Hello, 0, &hello, true).map_err(|e| e.to_string())
    }

    /// Reserve room in the heap's tables for NEEDED more entries: a
    /// zygote's children then push into it instead of copying a whole
    /// table to grow it.
    pub(crate) fn isolate_reserve(&mut self, needed: usize) {
        self.conses.reserve(needed);
        self.objects.reserve(needed / 4);
        self.closures.reserve(needed / 16);
        self.cells.reserve(needed / 16);
        self.slots.reserve(needed / 16);
        // The baseline of its children's budgets.
        self.measure_retained_payload();
    }

    /// In a worker: descriptor FD is the socket to the spawner (peer 0).
    pub(crate) fn isolate_adopt_parent(&mut self, socket: OwnedFd) {
        let _ = crate::host::set_nonblocking(socket.as_fd());
        let peer = Peer::new(socket);
        *PARENT_SOCKET.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = std::sync::Arc::downgrade(&peer.socket);
        self.isolates.parent = Some(peer);
    }

    pub(crate) fn isolate_has_parent(&self) -> bool {
        self.isolates.parent.is_some()
    }

    /// In a worker: the spawner's socket has closed, so it is gone.
    pub(crate) fn isolate_parent_closed(&self) -> bool {
        self.isolates.parent.as_ref().is_some_and(|p| p.closed)
    }

    /// Whether an isolate's pending interrupt or termination quits here,
    /// taken if so: at an engine safepoint, or at a worker's wait that it
    /// ended (`process_select`), which reaches no safepoint before it waits
    /// again.
    pub(crate) fn isolate_quit_taken(&mut self) -> bool {
        if !self.mutator.process_signals { return false; }
        // A termination quits once, whatever `inhibit-quit' says: the
        // worker's loop then ends (`romacs--isolate-terminated-p'). It
        // supersedes an interrupt still pending and the job's claim, so the
        // cleanup it unwinds through cannot take the older interrupt.
        if crate::host::take_terminate_quit() {
            crate::host::take_interrupt();
            self.isolates.claim = None;
            return true;
        }
        let slot = self.slot("inhibit-quit");
        if self.variable_value(slot).is_ok_and(|v| v != Value::NIL && v != Value::UNBOUND) {
            return false;
        }
        // Held, not taken, while a run of aftermath masks the job: taken now
        // it would find no job to quit and be lost.
        if self.mutator.aftermath_runs > 0 { return false; }
        let taken = crate::host::take_interrupt();
        taken && self.isolate_interrupt_targets_running()
    }

    /// In a worker, the quit a native wait raises once its poll ended with
    /// nothing ready: a pending interrupt or termination the safepoint would
    /// take (`isolate_quit_taken`), raised here since the wait's loop reaches
    /// no safepoint before it waits again. None to go on waiting.
    pub(crate) fn worker_quit(&mut self) -> Option<crate::prim::Fault> {
        if !self.process_interrupt_pending() || !self.isolate_quit_taken() {
            return None;
        }
        self.mutator.quit_unwinding = true;
        Some(crate::prim::Fault::Signal(self.intern("quit"), Value::NIL))
    }

    /// At an engine safepoint after SIGUSR1: whether the spawner's interrupt
    /// names the running job. The spawner sends an `interrupt' frame for a
    /// generation before the signal, so the frame is readable here: those
    /// naming the running generation are taken, and the answer is yes; one
    /// naming a queued job stays for the loop to cancel that job; a late one
    /// (its job done) is dropped. Without a frame the signal is nobody's.
    pub(crate) fn isolate_interrupt_targets_running(&mut self) -> bool {
        let running = self.isolate_claim();
        // No spawner to name a generation: the signal is taken as it is.
        let Some(parent) = self.isolates.parent.as_mut() else { return true };
        let Some(running) = running else { return false };
        let _ = parent.drain(|_| {});
        let before = parent.inbox.len();
        parent.inbox.retain(|frame| frame.kind != Kind::Interrupt || frame.generation != running);
        let targeted = parent.inbox.len() != before;
        // One quit per job: a safepoint after the job's body (its cleanup,
        // its handler) must not quit again.
        if targeted { self.isolates.claim = None; }
        targeted
    }

    fn peer(&self, id: u64) -> Result<&Peer> {
        if id == 0 {
            self.isolates.parent.as_ref().ok_or_else(|| "this VM has no parent isolate".into())
        } else {
            self.isolates.workers.get(&id).map(|w| &w.peer).ok_or_else(|| format!("no isolate {id}"))
        }
    }

    fn peer_mut(&mut self, id: u64) -> Result<&mut Peer> {
        if id == 0 {
            self.isolates.parent.as_mut().ok_or_else(|| "this VM has no parent isolate".into())
        } else {
            self.isolates.workers.get_mut(&id).map(|w| &mut w.peer).ok_or_else(|| format!("no isolate {id}"))
        }
    }

    /// Send VALUE as a frame of KIND with GENERATION to peer ID. Data is
    /// frozen unless KIND is text, which sends only the string's bytes.
    pub(crate) fn isolate_post(&mut self, id: u64, kind: Kind, generation: u64, value: Value) -> std::result::Result<(), crate::frozen::FreezeError> {
        let payload = match kind {
            Kind::Hello => Payload::Text(self.str_view(value).map(|v| String::from_utf8_lossy(v.bytes()).into_owned()).unwrap_or_default()),
            Kind::Text => {
                let view = self.str_view(value).ok_or_else(|| crate::frozen::FreezeError::Failed("Isolate text frame requires a string".into()))?;
                let text = inline_text(view.bytes()).map_err(crate::frozen::FreezeError::Failed)?;
                Payload::Text(text.to_owned())
            }
            Kind::Bye | Kind::Interrupt => Payload::None,
            _ => {
                let backing = match self.frozen_backing(value) {
                    Some(backing) => backing,
                    None => {
                        let bytes = self.encode_frozen(value).map_err(crate::frozen::FreezeError::Refused)?;
                        Backing::new(bytes).map_err(|e| crate::frozen::FreezeError::Failed(e.to_string()))?
                    }
                };
                Payload::Frozen(backing)
            }
        };
        let peer = self.peer(id).map_err(crate::frozen::FreezeError::Failed)?;
        // A worker's frames to its spawner are mandatory: they wait.
        peer.send(kind, generation, &payload, id == 0).map_err(|e| match e.kind() {
            std::io::ErrorKind::WouldBlock => crate::frozen::FreezeError::QueueFull,
            _ if matches!(e.raw_os_error(), Some(libc::EPIPE | libc::ECONNRESET | libc::ENOTCONN)) => crate::frozen::FreezeError::PeerGone,
            _ => crate::frozen::FreezeError::Failed(format!("isolate send: {e}")),
        })
    }

    /// In a worker, the wake pipe its spawner's interrupt (SIGUSR1) and
    /// termination (SIGTERM) write (`host::catch_isolate_signals'): the
    /// signal lands on any thread, so every wait the worker makes polls this
    /// beside its own descriptors, and drains it on waking; the flags, not
    /// the bytes, say what happened.
    pub(crate) fn worker_wake_fd(&self) -> Option<RawFd> {
        // The pipe is the process's: only its own mutator drains it.
        if !self.mutator.process_signals { return None; }
        self.isolates.parent.as_ref().and(crate::host::isolate_wake_fd())
    }

    /// The descriptors a wait on the isolates needs: every peer's socket
    /// and every live worker's pidfd, readable when something happened.
    pub(crate) fn isolate_fds(&self) -> Vec<(RawFd, i16)> {
        let mut fds = Vec::new();
        if let Some(parent) = &self.isolates.parent && !parent.closed {
            fds.push((parent.socket.as_raw_fd(), libc::POLLIN));
        }
        if let Some(wake) = self.worker_wake_fd() {
            fds.push((wake, libc::POLLIN));
        }
        fds.extend(self.isolates.forked.values().map(|pidfd| (pidfd.as_raw_fd(), libc::POLLIN)));
        for worker in self.isolates.workers.values() {
            if !worker.peer.closed { fds.push((worker.peer.socket.as_raw_fd(), libc::POLLIN)); }
            if worker.status.is_none() && let Some(pidfd) = &worker.pidfd { fds.push((pidfd.as_raw_fd(), libc::POLLIN)); }
        }
        fds
    }

    /// Wait up to TIMEOUT (None: as long as it takes) for a frame or a
    /// worker's death, reading what is ready: whether anything was. In a
    /// worker, a pending interrupt or termination ends the wait at once.
    /// A worker's socket closing with nothing in it is no news: the worker
    /// is exiting, and exit closes its descriptors before its pidfd turns
    /// readable, so the wait goes on for the death that follows.
    /// EXTRA, polled beside them, ends the wait when one is ready, read by
    /// nothing here: an owner's loop waits on its processes so (`process_wait_fds`).
    pub(crate) fn isolate_wait(&mut self, timeout: Option<std::time::Duration>, extra: &[(RawFd, i16)]) -> Result<bool> {
        // Interrupted or terminating: no wait, but what the sockets hold is
        // still read (the frame naming the interrupt's job is there).
        let interrupted = self.process_interrupt_pending() || (self.mutator.process_signals && crate::host::terminate_pending());
        let timeout = if interrupted { Some(std::time::Duration::ZERO) } else { timeout };
        let deadline = timeout.map(|timeout| crate::host::monotonic() + timeout);
        loop {
            let timeout = deadline.map(|deadline| deadline.saturating_duration_since(crate::host::monotonic()));
            let mut fds = self.isolate_fds();
            fds.extend_from_slice(extra);
            if fds.is_empty() {
                if let Some(timeout) = timeout { std::thread::sleep(timeout.min(std::time::Duration::from_millis(50))); }
                return Ok(interrupted);
            }
            // The main VM's wait ends on a C-g, as a process wait does
            // (`poll_quittable'): `isolate-await' pumps it, half a second at
            // a time. A worker reads its wake pipe and its spawner's socket
            // here itself, and keeps its own poll.
            let main = self.isolates.parent.is_none() && self.worker_wake_fd().is_none();
            let ready = if main { self.poll_quittable(&fds, timeout) } else { crate::subprocess::poll(&fds, timeout) }
                .map_err(|e| e.to_string())?;
            let ready: Vec<RawFd> = fds.iter().zip(ready).filter(|(_, r)| *r != 0).map(|((fd, _), _)| *fd).collect();
            let mut news = false;
            if let Some(wake) = self.worker_wake_fd() && ready.contains(&wake) {
                crate::host::drain_isolate_wake();
                news = true;
            }
            let interrupted = interrupted || self.process_interrupt_pending();
            if ready.is_empty() { return Ok(interrupted); }
            news |= extra.iter().any(|(fd, _)| ready.contains(fd));
            if let Some(parent) = &mut self.isolates.parent && ready.contains(&parent.socket.as_raw_fd()) {
                let before = parent.inbox.len();
                let _ = parent.drain(|_| {}).map_err(|e| e.to_string())?;
                news |= parent.inbox.len() != before || parent.closed;
            }
            news |= self.reap_forked(&ready);
            // Every report is read and applied before any death is settled:
            // an exited worker's last frames first, and a zygote's `forked'
            // or `reaped' report before its children's deaths.
            let (mut forked, mut reaped, mut exited) = (Vec::new(), Vec::new(), Vec::new());
            for (&id, worker) in self.isolates.workers.iter_mut() {
                let gone = worker.status.is_none() && worker.pidfd.as_ref().is_some_and(|fd| ready.contains(&fd.as_raw_fd()));
                if gone || ready.contains(&worker.peer.socket.as_raw_fd()) {
                    let before = worker.peer.inbox.len();
                    let read = drain_worker(id, worker, &mut forked, &mut reaped).map_err(|e| e.to_string())?;
                    news |= (read && !worker.peer.closed) || worker.peer.inbox.len() != before;
                }
                if gone { exited.push(id); }
            }
            self.apply_fork_reports(forked, reaped);
            for id in exited {
                news = true;
                let worker = self.isolates.workers.get_mut(&id).expect("listed");
                if let Some(exit) = worker.exited() { worker.die(exit); }
            }
            news |= self.settle_unforked();
            if news || interrupted { return Ok(true); }
        }
    }

    /// In a zygote: reap each child whose pidfd is in READY and report its
    /// status to the spawner, which cannot reap a process it did not fork.
    /// Whether any was reaped.
    fn reap_forked(&mut self, ready: &[RawFd]) -> bool {
        let exited: Vec<i32> = self.isolates.forked.iter().filter(|(_, fd)| ready.contains(&fd.as_raw_fd())).map(|(&pid, _)| pid).collect();
        let mut reaped = false;
        for pid in exited {
            let Some(status) = crate::subprocess::wait_status(pid, rustix::process::WaitOptions::empty()) else { continue };
            self.isolates.forked.remove(&pid);
            reaped = true;
            if let Some(parent) = &self.isolates.parent {
                let _ = parent.send_bytes(&report_frame(Kind::Reaped, 0, &[pid, status]), None, true);
            }
        }
        reaped
    }

    /// Apply the zygotes' reports read: a forked worker learns its pid and
    /// pidfd; a reaped one its status, should its death not be settled yet.
    fn apply_fork_reports(&mut self, forked: Vec<(u64, i32, Option<OwnedFd>)>, reaped: Vec<(u64, i32, i32)>) {
        let workers = &mut self.isolates.workers;
        for (id, pid, pidfd) in forked {
            if let Some(worker) = workers.get_mut(&id) && worker.pid == 0 {
                (worker.pid, worker.pidfd) = (pid, pidfd);
                if let Some(signal) = worker.held.take() { let _ = worker.signal(signal); }
            }
        }
        for (zygote, pid, status) in reaped {
            if let Some(worker) = workers.values_mut().find(|w| w.zygote == Some(zygote) && w.pid == pid) {
                worker.reported = Some(status);
            }
        }
    }

    /// A worker never forked dies (status unknown) once its zygote has,
    /// whose socket, read before its death was settled, held no `forked'
    /// report for it: the zygote released no such child, so it ran
    /// nothing. Whether any died.
    fn settle_unforked(&mut self) -> bool {
        let workers = &mut self.isolates.workers;
        let orphans: Vec<u64> = workers.iter()
            .filter(|(_, w)| w.status.is_none() && w.zygote.is_some_and(|z| unforkable(workers, z, w)))
            .map(|(&id, _)| id).collect();
        for id in &orphans { workers.get_mut(id).expect("listed").die(Exit::Unknown); }
        !orphans.is_empty()
    }

    /// The next frame from peer ID as `(KIND GENERATION VALUE)`, or nil
    /// when none waits. Its value is taken as `take_backing` says: a data
    /// graph attached as a frozen region, a code graph placed as private
    /// copies (or an ordinary string for text and hello). A frame whose
    /// value is malformed is spent, and taken as `(frame-error GENERATION
    /// (KIND REASON))` (O7m §4.2), so its receiver answers its generation
    /// and serves the next frame. A frame that cannot be attached now, every
    /// region id being live, stays queued and the error is signalled.
    pub(crate) fn isolate_take(&mut self, id: u64) -> Result<Value> {
        let Some(frame) = self.peer_mut(id)?.inbox.pop_front() else { return Ok(Value::NIL) };
        let generation = Value::integer(frame.generation as i64)?;
        let value = match frame.payload {
            Payload::None => Value::NIL,
            Payload::Socket(socket) => {
                self.isolates.fork_sockets.insert(frame.generation, socket);
                Value::NIL
            }
            Payload::Text(text) => self.make_lisp_string(text.into_bytes(), true),
            Payload::Status(status) => Value::integer(i64::from(status))?,
            Payload::Frozen(backing) => match self.take_backing(&backing) {
                Ok(root) => root,
                Err(crate::frozen::Taken::Full(error)) => {
                    self.peer_mut(id)?.inbox.push_front(Frame { payload: Payload::Frozen(backing), ..frame });
                    return Err(error);
                }
                Err(crate::frozen::Taken::Malformed(reason)) => return Ok(self.frame_error(frame.kind, generation, reason)),
            },
            Payload::Unreadable(reason) => return Ok(self.frame_error(frame.kind, generation, reason.into())),
        };
        let kind = self.intern(frame.kind.name());
        Ok(self.list_value(&[kind, generation, value]))
    }

    /// A spent frame of KIND at GENERATION whose value could not be read,
    /// as taken: `(frame-error GENERATION (KIND REASON))`.
    fn frame_error(&mut self, kind: Kind, generation: Value, reason: String) -> Value {
        let (spent, kind) = (self.intern("frame-error"), self.intern(kind.name()));
        let reason = self.make_lisp_string(reason.into_bytes(), true);
        let detail = self.list_value(&[kind, reason]);
        self.list_value(&[spent, generation, detail])
    }

    /// Send worker ID SIGNAL. One its zygote has not reported yet holds it
    /// until the report (`apply_fork_reports`), the strongest asked (SIGKILL
    /// over SIGTERM over the rest): its zygote releases it then, so a kill
    /// asked before still lands.
    pub(crate) fn isolate_signal(&mut self, id: u64, signal: i32) -> Result<()> {
        let strength = |signal: i32| match signal { libc::SIGKILL => 2, libc::SIGTERM => 1, _ => 0 };
        let worker = self.isolates.workers.get_mut(&id).ok_or_else(|| format!("no isolate {id}"))?;
        if worker.status.is_some() { return Ok(()); }
        if worker.pid == 0 {
            worker.held = Some(worker.held.filter(|&held| strength(held) > strength(signal)).unwrap_or(signal));
            return Ok(());
        }
        worker.signal(signal).map_err(|e| e.to_string())
    }

    /// The worker's exit once it has exited, reaping it. A death seen here
    /// is published as the wait's is: one Died frame, whichever path sees
    /// it first, so a waiter after the reap still learns of it. A forked
    /// worker's is seen at its pidfd, or at its zygote's end.
    pub(crate) fn isolate_reap(&mut self, id: u64) -> Result<Option<Exit>> {
        let worker = self.isolates.workers.get(&id).ok_or_else(|| format!("no isolate {id}"))?;
        let exit = match (worker.status, worker.zygote) {
            (Some(_), _) => None,
            (None, None) => worker.exited(),
            (None, Some(zygote)) => match &worker.pidfd {
                Some(pidfd) => {
                    let ready = crate::subprocess::poll_now(&[(pidfd.as_raw_fd(), libc::POLLIN)]).map_err(|e| e.to_string())?;
                    if ready.first().is_some_and(|r| *r != 0) { worker.exited() } else { None }
                }
                None => unforkable(&self.isolates.workers, zygote, worker).then_some(Exit::Unknown),
            },
        };
        if let Some(exit) = exit {
            // Its last frames and reports first, as the wait reads them.
            let (mut forked, mut reaped) = (Vec::new(), Vec::new());
            let _ = drain_worker(id, self.isolates.workers.get_mut(&id).expect("found"), &mut forked, &mut reaped);
            self.apply_fork_reports(forked, reaped);
            self.isolates.workers.get_mut(&id).expect("found").die(exit);
        }
        Ok(self.isolates.workers.get(&id).expect("found").status)
    }

    pub(crate) fn isolate_pid(&self, id: u64) -> Option<i32> {
        self.isolates.workers.get(&id).map(|w| w.pid).filter(|&pid| pid != 0)
    }

    /// SIGHUP to the original process group of every child the worker
    /// reported and did not retire, through its pidfd: what the worker's own
    /// subprocess table would have done had it shut down. The outcomes, one
    /// per child: `(PID . ok)`, `(PID . gone)` (ESRCH: the group is no more),
    /// `(PID . leader-only)` (no PIDFD_SIGNAL_PROCESS_GROUP on this kernel:
    /// the leader alone was signalled), `(PID . ERRNO-TEXT)`.
    pub(crate) fn isolate_signal_children(&mut self, id: u64) -> Result<Value> {
        let worker = self.isolates.workers.get_mut(&id).ok_or_else(|| format!("no isolate {id}"))?;
        // Reports still in the socket, from a worker that died or was killed.
        let (mut forked, mut reaped) = (Vec::new(), Vec::new());
        let _ = drain_worker(id, worker, &mut forked, &mut reaped);
        let children = std::mem::take(&mut worker.children);
        self.apply_fork_reports(forked, reaped);
        self.settle_unforked();
        let mut outcomes = Vec::new();
        for (pid, pidfd) in children {
            let outcome = match pidfd {
                None => "unreachable".to_owned(),
                Some(pidfd) => match crate::host::pidfd_send_signal(pidfd.as_fd(), libc::SIGHUP, true) {
                    Ok(()) => "ok".into(),
                    Err(e) if e.raw_os_error() == Some(libc::ESRCH) => "gone".into(),
                    Err(e) if e.raw_os_error() == Some(libc::EINVAL) => match crate::host::pidfd_send_signal(pidfd.as_fd(), libc::SIGHUP, false) {
                        Ok(()) => "leader-only".into(),
                        Err(e) => e.to_string(),
                    },
                    Err(e) => e.to_string(),
                },
            };
            let pid = Value::integer(i64::from(pid))?;
            let outcome = self.intern(&outcome);
            outcomes.push(self.keymap_cons(pid, outcome));
        }
        Ok(self.list_value(&outcomes))
    }

    /// The children worker ID reported and has not retired.
    pub(crate) fn isolate_children(&self, id: u64) -> Vec<i32> {
        self.isolates.workers.get(&id).map(|w| w.children.keys().copied().collect()).unwrap_or_default()
    }

    /// Forget worker ID: its socket closes; its pidfd is dropped.
    pub(crate) fn isolate_close(&mut self, id: u64) -> bool {
        self.isolates.workers.remove(&id).is_some()
    }

    pub(crate) fn isolate_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.isolates.workers.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Frames waiting from peer ID.
    pub(crate) fn isolate_inbox_len(&self, id: u64) -> usize {
        self.peer(id).map_or(0, |p| p.inbox.len())
    }
}

/// A worker's start: SIGTERM once its spawner's thread is gone, the
/// spawner PARENT checked against the pid this process has now (a parent
/// gone before the prctl leaves another), the isolate signals caught, and
/// descriptor FD taken as the control socket.
pub fn worker_socket(fd: i32, parent: Option<i32>) -> std::result::Result<OwnedFd, String> {
    // Before any VM: a zygote must hold no thread, and an isolate inherits
    // whatever asks for them.
    crate::gc_mark::forbid_threads();
    // HOST(thread): the isolate worker's own startup, before its VM serves
    crate::host::set_parent_death_signal(libc::SIGTERM).map_err(|e| e.to_string())?;
    if let Some(parent) = parent && crate::host::parent_pid() != parent {
        return Err(format!("isolate worker: parent {parent} is gone"));
    }
    // HOST(thread): the isolate worker's own startup, before its VM serves
    crate::host::catch_isolate_signals().map_err(|e| e.to_string())?;
    crate::host::limit_termination(TERMINATION_SECONDS);
    // UNSAFE(a descriptor inherited by number has no safe owner: from_raw_fd is unsafe)
    // SAFETY: the launcher put the socket at FD and nothing else owns it, so
    // this one owner closes it once.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// A worker that cannot boot as its spawner asked, for REASON: its hello
/// over SOCKET says `unavailable` and why, in place of a boot. The spawner
/// settles the worker's jobs with that (the `world-refused` row in
/// `lisp/vm/isolate-lifecycle.el`) and ends the worker, rather than starting it
/// again. Until then the socket stays open, however long the spawner
/// takes, so a job it writes meanwhile finds a worker, not a closed
/// socket, and is settled by the refusal; and a zygote's unforked children
/// die only after it. What arrives meanwhile is read and dropped, but for
/// the sockets of children a zygote is asked to fork: those stay open with
/// the worker, so a job posted to such a child finds it until the refusal
/// is handled. A spawner gone closes the socket, or its death signal ends
/// the worker.
///
/// # Errors
///
/// When the hello cannot be sent or the socket read.
pub fn refuse(socket: OwnedFd, reason: &str) -> std::result::Result<(), String> {
    // HOST(thread): the isolate worker's own startup, before its VM serves
    let _ = crate::host::set_nonblocking(socket.as_fd());
    let text = hello(&format!("{REFUSED}\n{}", reason.replace('\n', " ")));
    let mut peer = Peer::new(socket);
    peer.send(Kind::Hello, 0, &Payload::Text(text), true).map_err(|e| e.to_string())?;
    while !peer.closed {
        crate::subprocess::poll(&[(peer.socket.as_raw_fd(), libc::POLLIN)], None).map_err(|e| e.to_string())?;
        peer.receive(&mut |_| {}).map_err(|e| e.to_string())?;
        peer.inbox.retain(|frame| matches!(frame.payload, Payload::Socket(_)));
    }
    Ok(())
}

/// The boot a refusing worker's hello names (`refuse`).
const REFUSED: &str = "unavailable";

/// The reason a worker's hello TEXT gives for refusing to boot as asked
/// (`refuse`), or None for a worker that booted.
pub(crate) fn refusal(text: &str) -> Option<&str> {
    let mut lines = text.splitn(4, '\n').skip(2);
    (lines.next() == Some(REFUSED)).then(|| lines.next().unwrap_or(""))
}

impl Vm {
    /// Serve a spawner over SOCKET as a worker that booted as BOOT says:
    /// the hello, then the Lisp loop until the spawner's bye or a
    /// termination signal.
    /// A child forked from it serves the same loop, from the zygote's
    /// fork onward, and exits here: no main thread is left to return to.
    pub fn serve_isolate(&mut self, socket: OwnedFd, boot: &str) -> std::result::Result<(), String> {
        self.isolate_adopt_parent(socket);
        let text = hello(boot);
        self.isolates.parent.as_ref().expect("adopted").send(Kind::Hello, 0, &Payload::Text(text), true).map_err(|e| e.to_string())?;
        let served = self.eval_source("(romacs--isolate-serve)").map(|_| ());
        if crate::host::forked_child() {
            let shutdown = self.shutdown_background_processes();
            // HOST(escape): stdout and stderr are sends another process reads
            // HOST(thread): the isolate worker's end, after its VM served
            if let Err(error) = served.as_ref().and(shutdown.as_ref()) { eprintln!("isolate worker: {error}"); }
            // HOST(escape): ends the process: its parent sees the status
            // HOST(thread): the isolate worker's end, after its VM served
            std::process::exit(i32::from(served.is_err() || shutdown.is_err()));
        }
        served
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(kind: Kind, generation: u64, flags: u8, body: &[u8]) -> Vec<u8> {
        let mut packet = report_frame(kind, generation, &[]);
        packet[9] = flags;
        packet.extend_from_slice(body);
        packet
    }

    fn assert_refused(peer: &mut Peer, sender: &OwnedFd, packet: &[u8], fd: Option<BorrowedFd<'_>>, reason: &str) {
        crate::host::send_packet(sender.as_fd(), packet, fd).unwrap();
        let error = peer.receive(&mut |_| panic!("unexpected process report"))
            .err().unwrap_or_else(|| panic!("accepted {reason}"));
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains(reason), "{error}");
        assert!(peer.inbox.is_empty());
    }

    #[test]
    fn wire_generations_must_fit_a_nonnegative_fixnum() {
        let (receiver, sender) = crate::host::socketpair().unwrap();
        let mut vm = Vm::new();
        vm.isolates.parent = Some(Peer::new(receiver));
        let frozen = vm.encode_frozen(Value::TRUE).unwrap_or_else(|_| panic!("t must freeze"));
        let max = Value::MAX_FIXNUM as u64;
        for (kind, body) in [(Kind::Text, b"payload".as_slice()), (Kind::Message, frozen.as_slice())] {
            let peer = vm.isolates.parent.as_mut().unwrap();
            for generation in [max + 1, u64::MAX] {
                assert_refused(peer, &sender, &packet(kind, generation, 0, body), None, "generation");
            }
            crate::host::send_packet(sender.as_fd(), &packet(kind, max, 0, body), None).unwrap();
            assert!(matches!(peer.receive(&mut |_| unreachable!()).unwrap(), Received::Frame));
            let value = vm.isolate_take(0).unwrap();
            let [tag, generation, _] = vm.list_values(value).unwrap().try_into().unwrap();
            assert_eq!(tag, vm.intern(kind.name()));
            assert_eq!(generation.integer_value(), Some(Value::MAX_FIXNUM));
        }
    }

    #[test]
    fn text_packets_must_fit_inline_and_carry_no_flags_or_descriptor() {
        let (receiver, sender) = crate::host::socketpair().unwrap();
        let mut peer = Peer::new(receiver);
        let extra_byte = vec![b'x'; INLINE_LIMIT + 1];
        let truncated = vec![b'x'; PACKET];
        for (body, flags, fd, reason) in [
            (extra_byte.as_slice(), 0, None, "inline limit"),
            (truncated.as_slice(), 0, None, "larger than its buffer"),
            (b"text", FLAG_SEALED, None, "must be inline"),
            (b"text", 0, Some(sender.as_fd()), "must be inline"),
        ] {
            assert_refused(&mut peer, &sender, &packet(Kind::Text, 0, flags, body), fd, reason);
        }
    }

    #[test]
    fn a_worker_text_reply_waits_for_socket_space() {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        use std::time::Duration;

        let (worker, parent) = crate::host::socketpair().unwrap();
        rustix::net::sockopt::set_socket_send_buffer_size(&worker, INLINE_LIMIT * 2).unwrap();
        // Fill the worker's socket with equally sized packets before it starts the reply.
        let peer = Peer::new(worker);
        let filler = Payload::Text("x".repeat(INLINE_LIMIT));
        let mut queued = 0;
        loop {
            match peer.send(Kind::Text, 0, &filler, false) {
                Ok(()) => queued += 1,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("filling worker socket: {e}"),
            }
        }
        assert!(queued > 0);
        let (started, sending) = channel();
        let (done, result) = channel();
        let worker = std::thread::spawn(move || {
            let mut vm = Vm::new();
            vm.isolates.parent = Some(peer);
            let value = vm.make_lisp_string(vec![b'y'; INLINE_LIMIT], true);
            started.send(()).unwrap();
            done.send(vm.isolate_post(0, Kind::Text, 17, value).is_ok()).unwrap();
        });
        sending.recv_timeout(Duration::from_secs(5)).unwrap();
        let was_waiting = result.recv_timeout(Duration::from_millis(100));
        for _ in 0..queued {
            crate::host::recv_packet(parent.as_fd(), PACKET).unwrap().unwrap();
        }
        let sent = result.recv_timeout(Duration::from_secs(5));
        let reply = crate::host::recv_packet(parent.as_fd(), PACKET);
        drop(parent);
        worker.join().unwrap();
        assert_eq!(was_waiting, Err(RecvTimeoutError::Timeout));
        assert_eq!(sent, Ok(true));
        let (bytes, fds) = reply.unwrap().unwrap();
        assert!(fds.is_empty());
        assert_eq!(bytes, packet(Kind::Text, 17, 0, &[b'y'; INLINE_LIMIT]));
    }

    /// A peer that dies with a frame of ours unread: the reset comes first,
    /// and its last frame and report still come through, then the close.
    #[test]
    fn a_peer_dead_with_our_frame_unread_still_delivers_its_last_frames() {
        let (ours, theirs) = crate::host::socketpair().unwrap();
        let mut peer = Peer::new(ours);
        peer.send(Kind::Interrupt, 7, &Payload::None, false).unwrap();
        crate::host::send_packet(theirs.as_fd(), &report_frame(Kind::Memory, 0, &[]), None).unwrap();
        crate::host::send_packet(theirs.as_fd(), &report_frame(Kind::Child, 0, &[42]), None).unwrap();
        drop(theirs);
        let mut reported = Vec::new();
        let mut report = |report| if let Report::Child(pid, _) = report { reported.push(pid) };
        assert!(matches!(peer.receive(&mut report).unwrap(), Received::Frame), "its memory frame");
        assert!(matches!(peer.receive(&mut report).unwrap(), Received::Frame), "its report");
        assert!(matches!(peer.receive(&mut report).unwrap(), Received::Closed), "then the close");
        assert_eq!(peer.inbox.iter().map(|frame| frame.kind).collect::<Vec<_>>(), [Kind::Memory]);
        assert_eq!(reported, [42]);
        assert!(peer.closed);
    }
}

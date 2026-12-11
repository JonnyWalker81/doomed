//! Isolate worker processes (`isolate.rs`): their seqpacket control sockets,
//! passed descriptors, isolate and user signals, zygote/mark-twin forks, and
//! thread/process inspection helpers.
use std::ffi::OsString;
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

use super::clock::reset_instruction_counter;
use super::inspect::{forget_inherited, note_sigusr2_inspect};
use super::os;
use super::process::{clear_termination, command, set_process_name, wake_termination_pipe};
use super::record::{Fact, building, gate, p_read};
use super::store::set_blocking;
use super::sys;

/// FD nonblocking: a worker's inherited control socket.
// HOST(escape): changes a descriptor's flags: no inverse (the closing rule)
pub fn set_nonblocking(fd: BorrowedFd<'_>) -> io::Result<()> {
    set_blocking(fd, false)
}

/// A connected pair of close-on-exec, nonblocking `SOCK_SEQPACKET` sockets:
/// one packet per `send_packet`, received whole or not at all; a full
/// buffer makes a send fail with `WouldBlock` rather than wait.
// HOST(acquisition): a pipe, socket pair, eventfd or pty: a descriptor made
pub fn socketpair() -> io::Result<(OwnedFd, OwnedFd)> {
    gate(|| "socketpair".into())?;
    // macOS has no unix SOCK_SEQPACKET: it refuses with EPROTONOSUPPORT,
    // and so isolate workers do not start there.
    sys::socketpair(rustix::net::SocketType::SEQPACKET, true)
}

/// BYTES as one packet on SOCKET, with FD passed beside it (`SCM_RIGHTS`);
/// `WouldBlock` when the peer's buffer is full (a bounded queue).
// HOST(escape): a packet to an isolate worker: a send
pub fn send_packet(socket: BorrowedFd<'_>, bytes: &[u8], fd: Option<BorrowedFd<'_>>) -> io::Result<()> {
    gate(|| "sendmsg".into())?;
    sendmsg_packet(socket, bytes, fd)
}

/// `send_packet`'s sendmsg.
fn sendmsg_packet(socket: BorrowedFd<'_>, bytes: &[u8], fd: Option<BorrowedFd<'_>>) -> io::Result<()> {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    let fds = fd.as_slice();
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !fds.is_empty() {
        control.push(SendAncillaryMessage::ScmRights(fds));
    }
    loop {
        #[cfg(target_os = "linux")]
        let flags = SendFlags::NOSIGNAL;
        // No MSG_NOSIGNAL on macOS: SO_NOSIGPIPE on the socket.
        #[cfg(not(target_os = "linux"))]
        let flags = { rustix::net::sockopt::set_socket_nosigpipe(socket, true).map_err(os)?; SendFlags::empty() };
        match rustix::net::sendmsg(socket, &[io::IoSlice::new(bytes)], &mut control, flags) {
            Ok(_) => return Ok(()),
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(os(error)),
        }
    }
}

/// One packet from SOCKET, up to CAPACITY bytes, with the descriptors passed
/// beside it (close-on-exec); None once the peer has closed. A packet the
/// buffer cannot hold whole is an error, never a prefix.
// HOST(block): one packet, consumed; an inherited socket whose O_NONBLOCK could not be set can wait
// (rule 2); on socketpair's nonblocking sockets it never does: a take. SCM_RIGHTS fds are part of it
pub fn recv_packet(socket: BorrowedFd<'_>, capacity: usize) -> io::Result<Option<(Vec<u8>, Vec<OwnedFd>)>> {
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};
    let mut bytes = vec![0u8; capacity];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let received = loop {
        #[cfg(target_os = "linux")]
        let flags = RecvFlags::CMSG_CLOEXEC;
        #[cfg(not(target_os = "linux"))]
        let flags = RecvFlags::empty();
        match rustix::net::recvmsg(socket, &mut [io::IoSliceMut::new(&mut bytes)], &mut control, flags) {
            Ok(received) => break received,
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(os(error)),
        }
    };
    let fds: Vec<OwnedFd> = control.drain().flat_map(|message| match message {
        RecvAncillaryMessage::ScmRights(fds) => fds.collect(),
        _ => Vec::new(),
    }).collect();
    if received.bytes == 0 && fds.is_empty() { return Ok(None); }
    if received.flags.contains(ReturnFlags::TRUNC) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "isolate packet larger than its buffer"));
    }
    bytes.truncate(received.bytes);
    Ok(Some((bytes, fds)))
}

/// `PIDFD_SIGNAL_PROCESS_GROUP` (linux/pidfd.h, Linux 6.9): SIGNAL goes to
/// the process group of the process PIDFD names.
const PIDFD_SIGNAL_PROCESS_GROUP: libc::c_uint = 1 << 2;

/// SIGNAL through PIDFD, to the process or, with GROUP, to its whole
/// process group (Linux 6.9 and later; `EINVAL` before). A pidfd names one
/// process for good, so this never reaches a reused pid: a reaped process
/// gives `ESRCH`, while its group, still alive without it, is signalled.
// HOST(escape): a signal to a process
pub fn pidfd_send_signal(pidfd: BorrowedFd<'_>, signal: i32, group: bool) -> io::Result<()> {
    gate(|| format!("pidfd signal {signal}"))?;
    sys::pidfd_send_signal(pidfd, signal, if group { PIDFD_SIGNAL_PROCESS_GROUP } else { 0 })
}

/// prctl(PR_SET_PDEATHSIG): SIGNAL once the thread that made this process
/// exits. The caller checks `parent_pid` after, for a parent gone before.
// HOST(escape): sets the kernel's death signal: a process attribute the host keeps
pub fn set_parent_death_signal(signal: i32) -> io::Result<()> {
    gate(|| "pdeathsig".into())?;
    let signal = rustix::process::Signal::from_named_raw(signal).ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
    #[cfg(target_os = "linux")]
    { rustix::process::set_parent_process_death_signal(Some(signal)).map_err(os) }
    #[cfg(target_os = "macos")]
    { sys::on_parent_exit(signal.as_raw()) }
}

// HOST(pure): a process, user or system query
pub fn parent_pid() -> i32 {
    if building() {
        p_read(Fact::Pid, "ppid".into());
        return 0;
    }
    crate::host_calls::counted("ppid", || std::os::unix::process::parent_id() as i32)
}

/// The worker's end of an isolate's signals: SIGUSR1 notes an interrupt for
/// the engine's safepoints, SIGTERM a termination for its loop. Either
/// also writes a byte to the wake pipe, which the worker's isolate wait
/// polls: the signal may land on any of the process's threads (the main
/// one waits in a join), so only the pipe reliably ends a blocked wait.
static INTERRUPT: AtomicBool = AtomicBool::new(false);
static TERMINATE: AtomicBool = AtomicBool::new(false);
/// Seconds a worker has to end after its first SIGTERM, or 0: no limit
/// (`limit_termination`).
static TERMINATE_LIMIT: AtomicU32 = AtomicU32::new(0);
/// The wake pipe's read and write ends, or -1.
static WAKE_READ: AtomicI32 = AtomicI32::new(-1);
static WAKE_WRITE: AtomicI32 = AtomicI32::new(-1);

fn wake_isolate_wait() {
    let fd = WAKE_WRITE.load(Ordering::SeqCst);
    // Async-signal-safe; a full pipe already wakes the wait.
    if fd >= 0 { sys::wake(fd); }
}

extern "C" fn note_interrupt(_: libc::c_int) {
    INTERRUPT.store(true, Ordering::SeqCst);
    wake_isolate_wait();
}

extern "C" fn note_terminate(_: libc::c_int) {
    let first = !TERMINATE.swap(true, Ordering::SeqCst);
    // alarm(2) is async-signal-safe; SIGALRM's default action ends the
    // process, whatever it is blocked in.
    let seconds = TERMINATE_LIMIT.load(Ordering::SeqCst);
    if first && seconds > 0 { sys::alarm(seconds); }
    wake_isolate_wait();
}

/// The read end of the wake pipe, once `catch_isolate_signals' made it.
// HOST(pure): the wake pipe's descriptor number
pub fn isolate_wake_fd() -> Option<RawFd> {
    let fd = WAKE_READ.load(Ordering::SeqCst);
    (fd >= 0).then_some(fd)
}

/// Empty the wake pipe: the flags, not the bytes, say what happened.
// HOST(take): empties the wake pipe: consumed host input
pub fn drain_isolate_wake() {
    if let Some(fd) = isolate_wake_fd() {
        sys::drain(fd);
    }
}

/// For `romacs--test-block' alone (prims/block_test_hooks.rs): write the
/// file READY, then sleep SECONDS polling nothing, std's sleep retrying a
/// signal's EINTR, so no signal ends the wait. Test builds only.
// HOST(acquisition): the test hook that blocks, but first makes the file READY (acquisition comes first)
#[cfg(any(test, feature = "test-hooks"))]
pub fn test_block(ready: &Path, seconds: u64) -> io::Result<()> {
    std::fs::write(ready, b"")?;
    std::thread::sleep(std::time::Duration::from_secs(seconds));
    Ok(())
}

/// A worker ends within SECONDS of its first SIGTERM: a termination is a
/// flag its loop reads, which a worker blocked inside a primitive never
/// does, and with its spawner gone nothing else would end it.
// HOST(pure): a process-wide flag of this process: no host access
pub fn limit_termination(seconds: u32) {
    TERMINATE_LIMIT.store(seconds, Ordering::SeqCst);
}

// HOST(acquisition): installs the SIGUSR1 and SIGTERM handlers and makes the wake pipe
pub fn catch_isolate_signals() -> io::Result<()> {
    if WAKE_READ.load(Ordering::SeqCst) < 0 {
        use std::os::fd::IntoRawFd;
        gate(|| "isolate wake pipe".into())?;
        let (read, write) = sys::pipe_cloexec(true)?;
        // For the process's life: a handler may write to it at any time.
        WAKE_WRITE.store(write.into_raw_fd(), Ordering::SeqCst);
        WAKE_READ.store(read.into_raw_fd(), Ordering::SeqCst);
    }
    for (signal, handler) in [(libc::SIGUSR1, note_interrupt as extern "C" fn(libc::c_int)), (libc::SIGTERM, note_terminate)] {
        gate(|| format!("handle signal {signal}"))?;
        sys::catch_signal(signal, handler, 0)?;
    }
    Ok(())
}

/// An interrupt or a termination was signalled and not yet taken: two
/// relaxed loads, for the engine's safepoints.
// HOST(pure): looks at a signal flag, takes nothing
#[expect(clippy::inline_always, reason = "polled on every evaluator safepoint")]
#[inline(always)]
pub fn interrupt_pending() -> bool {
    INTERRUPT.load(Ordering::Relaxed) || TERMINATE.load(Ordering::Relaxed)
}

/// What the engine's safepoints poll: an interrupt or termination, or a
/// user signal that arrived since one last looked, which may be a debug
/// event (`Vm::take_debug_event'). Three relaxed loads.
// HOST(pure): looks at a signal flag, takes nothing
#[expect(clippy::inline_always, reason = "polled on every evaluator safepoint")]
#[inline(always)]
pub fn safepoint_pending() -> bool {
    interrupt_pending() || USER_SIGNAL_ARRIVED.load(Ordering::Relaxed)
}

/// keyboard.c handle_user_signal: SIGUSR1 and SIGUSR2 are input, counted
/// here until read as `sigusr1' and `sigusr2' events, never the end of the
/// process. An isolate worker gives SIGUSR1 its own meaning afterwards
/// (`catch_isolate_signals').
static USER_SIGNALS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
/// In the order store_user_signal_events reads them: GNU's list holds
/// SIGUSR2 first, the one registered last.
const USER_SIGNAL_EVENTS: [(libc::c_int, &str); 2] = [(libc::SIGUSR2, "sigusr2"), (libc::SIGUSR1, "sigusr1")];
/// A user signal arrived since a safepoint last looked: it may name
/// `debug-on-event', which GNU's handler acts on at once
/// (`Vm::take_debug_event').
static USER_SIGNAL_ARRIVED: AtomicBool = AtomicBool::new(false);

extern "C" fn note_user_signal(signal: libc::c_int) {
    let index = usize::from(signal == libc::SIGUSR1);
    USER_SIGNALS[index].fetch_add(1, Ordering::SeqCst);
    USER_SIGNAL_ARRIVED.store(true, Ordering::SeqCst);
    // SIGUSR2 also asks for a snapshot, which `debug-on-event' leaves alone.
    if signal == libc::SIGUSR2 {
        note_sigusr2_inspect();
    }
    // A waiting session wakes to read it, as GNU's select returns on a
    // signal; write(2) is async-signal-safe, and the end is non-blocking.
    wake_termination_pipe();
}

/// Forget that a user signal arrived: the safepoints stop asking.
// HOST(pure): clears a flag of this process: no host access
pub fn clear_user_signal_arrival() {
    USER_SIGNAL_ARRIVED.store(false, Ordering::SeqCst);
}

/// The user signal events, in USER_SIGNAL_EVENTS's order: bit I of a mask
/// is the Ith.
pub const USER_SIGNAL_NAMES: [&str; 2] = [USER_SIGNAL_EVENTS[0].1, USER_SIGNAL_EVENTS[1].1];

/// Whether a user signal of MASK is pending: one relaxed load each, for a
/// native probe (a search, a process wait) to stop for a debug event.
// HOST(pure): looks at a signal flag, takes nothing
#[inline]
pub fn user_signal_waiting(mask: u8) -> bool {
    USER_SIGNALS.iter().enumerate().any(|(i, count)| mask & 1 << i != 0 && count.load(Ordering::Relaxed) != 0)
}

/// Take one pending user signal of each event in MASK: whether any was.
// HOST(take): takes a signal the host delivered: consumed, nonblocking
pub fn take_user_signals(mask: u8) -> bool {
    USER_SIGNALS.iter().enumerate().filter(|&(i, count)| {
        mask & 1 << i != 0 && count.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok()
    }).count() != 0
}

// HOST(acquisition): installs the SIGUSR1 and SIGUSR2 handlers
pub fn catch_user_signals() -> io::Result<()> {
    for (signal, _) in USER_SIGNAL_EVENTS {
        sys::catch_signal(signal, note_user_signal, libc::SA_RESTART)?;
    }
    Ok(())
}

/// A pending user signal's event, SIGUSR2's first, taking it.
// HOST(take): takes a signal the host delivered: consumed, nonblocking
pub fn take_user_signal() -> Option<&'static str> {
    USER_SIGNALS.iter().zip(USER_SIGNAL_EVENTS).find_map(|(count, (_, event))| {
        count.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .ok().map(|_| event)
    })
}

/// Take the pending interrupt, if any.
// HOST(take): takes a signal the host delivered: consumed, nonblocking
pub fn take_interrupt() -> bool {
    INTERRUPT.swap(false, Ordering::SeqCst)
}

// HOST(pure): looks at a signal flag, takes nothing
pub fn terminate_pending() -> bool {
    TERMINATE.load(Ordering::SeqCst)
}

/// A termination's one `quit`: true the first time after SIGTERM, so the
/// engine leaves the Lisp it runs once and the worker's loop can end.
static TERMINATE_QUIT: AtomicBool = AtomicBool::new(false);

// HOST(take): takes a signal the host delivered: consumed, nonblocking
pub fn take_terminate_quit() -> bool {
    TERMINATE.load(Ordering::SeqCst) && !TERMINATE_QUIT.swap(true, Ordering::SeqCst)
}

/// A worker process: PROGRAM with ARGS after `--isolate 0`, SOCKET as its
/// standard input, this process's stderr. Its standard output is null: a
/// worker's Lisp is batch, but the output it would write (`ding''s BEL,
/// `princ' to t) is no one's, and this process's may be a session's log.
/// Its pid; the caller reaps.
/// Spawned, never forked, as a world builder is (`World::start_builder`):
/// no pre_exec, so no driver's atfork handler runs.
// HOST(acquisition): starts a child process (a spawn)
pub fn spawn_isolate(program: &Path, args: &[OsString], socket: OwnedFd) -> io::Result<i32> {
    let mut command = command(program)?;
    command.arg("--isolate").arg("0").args(args).stdin(socket).stdout(std::process::Stdio::null());
    Ok(command.spawn()?.id() as i32)
}

/// End this process now with CODE: no destructor, atexit handler or
/// buffered output of it runs, so a forked child leaves nothing it shares
/// with its parent flushed twice.
// HOST(escape): ends the process: its parent sees it
pub fn exit_at_once(code: i32) -> ! {
    sys::exit_at_once(code)
}

/// This process was forked from a zygote (`fork_isolate`).
static FORKED: AtomicBool = AtomicBool::new(false);

/// The threads of this process other than its main thread and the
/// caller (/proc/self/task): those a fork from the caller would lose.
// HOST(pure): reads /proc/self/task
pub fn other_threads() -> io::Result<Vec<i32>> {
    #[cfg(not(target_os = "linux"))]
    { Err(io::Error::new(io::ErrorKind::Unsupported, "listing a process's threads (/proc/self/task) is Linux-only")) }
    #[cfg(target_os = "linux")]
    {
        let (main, caller) = (std::process::id() as i32, rustix::thread::gettid().as_raw_nonzero().get());
        let mut others = Vec::new();
        for entry in std::fs::read_dir("/proc/self/task")? {
            let tid = entry?.file_name().to_string_lossy().parse::<i32>().map_err(io::Error::other)?;
            if tid != main && tid != caller { others.push(tid); }
        }
        Ok(others)
    }
}

/// fork(2) from a zygote isolate, which checked that no thread but the
/// caller and its parked main thread exists (`other_threads`): 0 in the child, whose one
/// thread is the caller, else the child's pid. The child resets what is
/// its own with `forked_child_reset`.
// HOST(acquisition): starts a child process (a spawn)
pub fn fork_isolate() -> io::Result<i32> {
    // Every signal is blocked across the fork: the parent puts its mask back
    // at once, the child only at the end of `forked_child_reset`, so a signal
    // sent the child meanwhile (its spawner's held SIGTERM, at the fork
    // report) waits in the kernel instead of being cleared with the zygote's.
    let saved = sys::block_signals();
    let pid = fork();
    match pid {
        Ok(0) => {
            FORKED.store(true, Ordering::SeqCst);
            *FORK_MASK.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(saved);
        }
        _ => sys::restore_signals(&saved),
    }
    pid
}

/// In a child `fork_isolate` made: the signal mask to put back once its
/// reset is done. Only the forking thread touches it, the child's only one.
static FORK_MASK: std::sync::Mutex<Option<sys::SignalMask>> = std::sync::Mutex::new(None);

/// The signal mask a forked child puts back when its reset ends, however
/// it ends (`forked_child_reset`).
struct RestoreForkMask(Option<sys::SignalMask>);

impl Drop for RestoreForkMask {
    // HOST(pure): this thread's own signal mask, which no other party observes, put back
    fn drop(&mut self) {
        if let Some(mask) = self.0.take() { sys::restore_signals(&mask); }
    }
}

/// fork(2) from a process whose other threads run on (a mark twin's,
/// `twin.rs`): 0 in the child, else the child's pid. The child has the
/// caller's thread alone, so a lock another thread held stays held in it:
/// the allocator's is held across the fork (`arena::across_fork`), and the
/// child takes no other lock and ends with `exit_at_once`. It reads only
/// what the forking thread itself wrote, which is what lets the fork be a
/// lazy one where the heap is in a file (`romacs_allocator::file_heap`). It
/// dies with the forking thread, even one that ends without unwinding
/// (`_exit`), and ends at once if that thread was gone before it could ask.
// HOST(acquisition): starts a child process (a spawn)
pub(crate) fn fork_threaded() -> io::Result<i32> {
    let parent = std::process::id();
    let pid = crate::world::arena::across_fork(|| romacs_allocator::file_heap::lazily(fork))?;
    if pid == 0 && (set_parent_death_signal(libc::SIGKILL).is_err() || std::os::unix::process::parent_id() != parent) {
        exit_at_once(0);
    }
    Ok(pid)
}

fn fork() -> io::Result<i32> {
    gate(|| "fork".into())?;
    sys::fork()
}

/// Whether this process is a child forked from a zygote: it ends with
/// `exit`, since no main thread is left to return to.
// HOST(pure): a process, user or system query
pub fn forked_child() -> bool {
    FORKED.load(Ordering::SeqCst)
}

/// In a child just forked from ZYGOTE: its process name, no signal noted
/// yet, a wake pipe of its own (the zygote's would wake both), SIGTERM
/// once the zygote is gone (fork clears it), and its own instruction
/// counter (the inherited one counts the zygote's thread).
// HOST(acquisition): in a forked child: its own wake pipe and handlers, then its name and death signal
pub fn forked_child_reset(zygote: i32) -> io::Result<()> {
    // What was sent the child since the fork is its own: delivered once the
    // reset is done, however it ends.
    let _restore = RestoreForkMask(FORK_MASK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take());
    set_process_name("romacs-worker")?;
    // Every signal the zygote had pending is the zygote's, not the child's:
    // its quits, its termination, its user signals (input the zygote never
    // read), and an inspection asked of it.
    INTERRUPT.store(false, Ordering::SeqCst);
    TERMINATE.store(false, Ordering::SeqCst);
    TERMINATE_QUIT.store(false, Ordering::SeqCst);
    clear_termination();
    for count in &USER_SIGNALS { count.store(0, Ordering::SeqCst); }
    USER_SIGNAL_ARRIVED.store(false, Ordering::SeqCst);
    forget_inherited();
    for end in [WAKE_READ.swap(-1, Ordering::SeqCst), WAKE_WRITE.swap(-1, Ordering::SeqCst)] {
        if end >= 0 { let _ = sys::close(end); }
    }
    catch_isolate_signals()?;
    reset_instruction_counter();
    set_parent_death_signal(libc::SIGTERM)?;
    if parent_pid() != zygote {
        return Err(io::Error::other(format!("zygote {zygote} is gone")));
    }
    Ok(())
}

/// The calling thread's id.
// HOST(pure): a process, user or system query
pub fn thread_id() -> i32 {
    #[cfg(target_os = "linux")]
    { crate::host_calls::counted("tid", || rustix::thread::gettid().as_raw_nonzero().get()) }
    #[cfg(not(target_os = "linux"))]
    { crate::host_calls::counted("tid", sys::thread_id) }
}

/// macOS has no affinity masks: every live thread may run on every
/// online processor. TID is not checked for being alive.
#[cfg(not(target_os = "linux"))]
pub fn thread_affinity(_tid: i32) -> Option<(u32, u64)> {
    use std::hash::{Hash, Hasher};
    let count = u32::try_from(super::process::processors(super::process::Processors::Online)).ok()?;
    let mut digest = std::collections::hash_map::DefaultHasher::new();
    for _ in 0..count { true.hash(&mut digest); }
    Some((count, digest.finish()))
}

/// The processors thread TID may run on: how many, and a digest of which;
/// None once it is gone.
// HOST(pure): a process, user or system query
#[cfg(target_os = "linux")]
pub fn thread_affinity(tid: i32) -> Option<(u32, u64)> {
    use std::hash::{Hash, Hasher};
    let cpus = rustix::thread::sched_getaffinity(rustix::process::Pid::from_raw(tid)).ok()?;
    let (mut count, mut digest) = (0, std::collections::hash_map::DefaultHasher::new());
    for cpu in 0..rustix::thread::CpuSet::MAX_CPU {
        let set = cpus.is_set(cpu);
        count += u32::from(set);
        set.hash(&mut digest);
    }
    Some((count, digest.finish()))
}

/// PID's proportional set size, in kilobytes (/proc/PID/smaps_rollup);
/// None once it is gone.
// HOST(pure): a process, user or system query
pub fn process_pss(pid: i32) -> Option<u64> {
    let rollup = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    rollup.lines().find_map(|line| line.strip_prefix("Pss:")?.split_whitespace().next()?.parse().ok())
}

/// Wait at GATE, a pipe's read end, until one byte arrives (true) or the
/// write end closes unwritten (false); a termination ends the wait too.
// HOST(escape): waits for the gate's byte, then closes its read end, which a later write sees as
// EPIPE (rule 1: escape first)
pub fn await_gate(gate: OwnedFd) -> bool {
    let mut byte = [0u8];
    loop {
        match rustix::io::read(&gate, &mut byte) {
            Ok(1) => return true,
            Err(rustix::io::Errno::INTR) if !terminate_pending() => {}
            _ => return false,
        }
    }
}

/// Open GATE, the write end `await_gate` waits on: one byte, then closed.
// HOST(escape): writes the gate's byte, waking the process that waits
pub fn open_gate(gate: OwnedFd) -> io::Result<()> {
    self::gate(|| "gate".into())?;
    rustix::io::write(&gate, &[1u8]).map(drop).map_err(os)
}

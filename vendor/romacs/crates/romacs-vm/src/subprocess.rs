//! GNU process.c and callproc.c operating-system mechanics: process objects'
//! native state, descriptors, spawning, reaping and polling. Nothing here
//! calls Lisp; the wait loop that runs filters, sentinels and timers is Lisp
//! (lisp/vm/subprocess.el) over the leaf primitives in prims/process.rs.
use crate::Value;
use std::collections::BTreeMap;
use std::io;
use rustix::termios::Termios;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};

/// Lisp-visible slots of GNU's `struct Lisp_Process`, traced by the collector.
#[derive(Clone, Copy)]
pub(crate) enum Slot {
    Name,
    Command,
    Filter,
    Sentinel,
    Log,
    Buffer,
    Childp,
    Plist,
    Type,
    Mark,
    Status,
    Decode,
    Encode,
    /// GNU proc_decode_coding_system: what output is decoded with, set where
    /// setup_process_coding_systems runs and by each read; nil until then.
    Decoder,
    Stderrproc,
    TtyName,
}
pub(crate) const SLOTS: usize = Slot::TtyName as usize + 1;

/// The hidden variable that holds GNU's `Vprocess_alist`: (NAME . PROCESS)
/// for every process `process-list` names.
pub(crate) const PROCESS_ALIST: &str = "#:vm2-process-alist";

/// A process object. Its descriptors live in [`Table`] under `serial`, so a
/// moved or copied object never owns an OS resource.
#[derive(Clone, romacs_snapshot::Snapshot)]
// GC_PUBLIC: process accessors
pub(crate) struct Process {
    pub slots: [Value; SLOTS],
    pub serial: u64,
    /// GNU p->pid: 0 for none, -2 for a pty-only process.
    pub pid: i64,
    /// A copy's process has ended (`world::save`): its pipes, pty and
    /// child were never the copy's.
    #[snapshot(fresh)]
    pub alive: bool,
    pub tick: u64,
    pub update_tick: u64,
    /// GNU raw_status and raw_status_new: a wait status not yet converted.
    pub raw_status: Option<i32>,
    pub kill_without_query: bool,
    pub inherit_coding: bool,
    pub pty_in: bool,
    pub pty_out: bool,
    pub nbytes_read: u64,
    pub readmax: usize,
}

impl Process {
    pub(crate) fn new(serial: u64, readmax: usize) -> Self {
        Process {
            slots: [Value::NIL; SLOTS],
            serial,
            pid: 0,
            alive: false,
            tick: 0,
            update_tick: 0,
            raw_status: None,
            kill_without_query: false,
            inherit_coding: false,
            pty_in: false,
            pty_out: false,
            nbytes_read: 0,
            readmax,
        }
    }
    pub(crate) fn get(&self, slot: Slot) -> Value {
        self.slots[slot as usize]
    }
    pub(crate) fn set(&mut self, slot: Slot, value: Value) {
        self.slots[slot as usize] = value;
    }
    pub(crate) fn visit_values(&mut self, f: &mut dyn FnMut(&mut Value)) {
        self.slots.iter_mut().for_each(f);
    }
    pub(crate) fn storage_bytes(&self) -> usize {
        size_of::<Process>()
    }
}

#[derive(Default, Clone, Copy)]
pub(crate) struct StreamDecodeState { pub utf16_surrogate: u32, pub utf16_bom_checked: bool }

/// GNU's open_fd[] and infd/outfd for one process.
#[derive(Default)]
pub(crate) struct Channel {
    pub infd: Option<OwnedFd>,
    pub outfd: Option<OwnedFd>,
    /// open_fd[SUBPROCESS_STDIN]: a pipe process's unread input end.
    pub child_stdin: Option<OwnedFd>,
    /// open_fd[SUBPROCESS_STDOUT]: write end lent to a child as stderr.
    pub child_stdout: Option<OwnedFd>,
    /// A Linux pidfd: readable when the child exits (GNU's SIGCHLD wakeup).
    pub pidfd: Option<OwnedFd>,
    /// The child's pid, also its process group (POSIX_SPAWN_SETSID).
    pub pid: i32,
    /// GNU decoding_buf: undecoded bytes held over to the next read.
    pub carryover: Vec<u8>,
    /// Per-channel UTF-16 streaming decoder state across reads.
    pub decode: StreamDecodeState,
    /// GNU write_queue: bytes not yet written, taken as the peer reads.
    pub pending: std::collections::VecDeque<u8>,
    /// `set-process-framing': output split into frames before Lisp sees it.
    pub framer: Option<crate::framing::Framer>,
    /// add_process_read_fd: the wait polls `infd'.
    pub reading: bool,
    /// :nowait connection addresses still to try (NON_BLOCKING_CONNECT_FD).
    pub connecting: Option<Vec<std::net::SocketAddr>>,
    /// CODING_MODE_LAST_BLOCK: EOF was seen and the carryover flushed.
    pub last_block: bool,
    /// TLS session `gnutls-boot' started; reads/writes use it when READY.
    pub tls: Option<Box<crate::tls::Session>>,
    /// `gnutls-deinit' stage while no session is attached.
    pub tls_stage: u8,
    pub remote_proc: Option<(String, u64)>,
}

#[derive(Default)]
pub(crate) struct Table {
    channels: BTreeMap<u64, Channel>,
    next: u64,
    /// GNU process_tick.
    pub tick: u64,
    /// GNU update_tick.
    pub update_tick: u64,
    /// GNU deleted_pid_list: killed children not yet reaped, with an unlink path.
    pub deleted: Vec<(i32, Option<std::path::PathBuf>)>,
    /// GNU last_read_channel, as a serial.
    pub last_read: u64,
    /// How many selects found something ready: the command loop's idle
    /// wait asks whether its pass handled anything.
    pub activity: u64,
    /// GNU connect_counter: how many connections servers have accepted,
    /// naming those whose peer has no host.
    pub connect_counter: u64,
    /// What `process_read' reads into, kept from read to read: only its
    /// first is zeroed.  Empty while a read holds it.
    pub read_buffer: Vec<u8>,
    /// `call-process' children waited for across parks, by wait id.
    waits: BTreeMap<u64, ChildWait>,
    next_wait: u64,
}

/// A `call-process' child between its wait's parks: its descriptors and
/// the output read so far (`prim/leaf/call_process_wait.rs`).
pub(crate) struct ChildWait {
    pub pid: i32,
    pub pidfd: Option<OwnedFd>,
    pub reader: Option<OwnedFd>,
    pub bytes: Vec<u8>,
    pub budget_expired: bool,
}

impl Table {
    /// No channel, no child waited for and no child left to reap.
    pub(crate) fn is_empty(&self) -> bool {
        self.channels.is_empty() && self.waits.is_empty() && self.deleted.is_empty()
    }
    /// What keeps the table from being empty: each kind with its children's pids.
    pub(crate) fn held(&self) -> String {
        let deleted: Vec<i32> = self.deleted.iter().map(|(pid, _)| *pid).collect();
        let channels: Vec<i32> = self.channels.values().map(|c| c.pid).collect();
        format!("channels {channels:?}, call-process waits {}, deleted unreaped {deleted:?}", self.waits.len())
    }
    pub(crate) fn insert_wait(&mut self, child: ChildWait) -> u64 {
        self.next_wait += 1;
        self.waits.insert(self.next_wait, child);
        self.next_wait
    }
    /// The child wait ID, which its continuation's saved id names until
    /// `take_wait`.
    pub(crate) fn wait_mut(&mut self, id: u64) -> &mut ChildWait {
        self.waits.get_mut(&id).expect("a call-process wait outlives its continuation")
    }
    pub(crate) fn take_wait(&mut self, id: u64) -> ChildWait {
        self.waits.remove(&id).expect("a call-process wait outlives its continuation")
    }
    pub(crate) fn insert(&mut self, channel: Channel) -> u64 {
        self.next += 1;
        self.channels.insert(self.next, channel);
        self.next
    }
    pub(crate) fn get(&self, serial: u64) -> Option<&Channel> {
        self.channels.get(&serial)
    }
    pub(crate) fn get_mut(&mut self, serial: u64) -> Option<&mut Channel> {
        self.channels.get_mut(&serial)
    }
    /// deactivate_process: close every descriptor.
    pub(crate) fn remove(&mut self, serial: u64) -> Option<Channel> {
        self.channels.remove(&serial)
    }
    /// Whether PID, a child handed to the reaper of deleted children, is still
    /// owned there: false once it is reaped, the positive notice of its death.
    pub(crate) fn owns(&self, pid: i32) -> bool {
        self.deleted.iter().any(|&(owned, _)| owned == pid)
    }
    /// Whether killed children wait to be reaped (`reap_deleted`).
    pub(crate) fn has_deleted(&self) -> bool {
        !self.deleted.is_empty()
    }
    /// Reap killed children recorded by `delete-process' and `call-process'.
    pub(crate) fn reap_deleted(&mut self) {
        self.deleted.retain(|(pid, file)| {
            let done = reaped(*pid);
            if done && let Some(file) = file {
                // HOST(via reap_children): the reap's unlink
                let _ = crate::host::remove_file(file);
            }
            if done { crate::isolate::child_reaped(*pid); }
            !done
        });
    }
}

impl Drop for Table {
    /// shut_down_emacs's kill_buffer_processes (Qnil): SIGHUP to the group of
    /// each child not yet reaped (unreaped, so its pid is not reused). The
    /// host outlives the VM, so these and the deleted children then pass to
    /// the host's reaper where GNU leaves them to init.
    fn drop(&mut self) {
        let waited = self.hang_up_waits();
        let deleted = std::mem::take(&mut self.deleted).into_iter().map(|(pid, file)| {
            // HOST(thread): the VM's end: its table drops with it, and no turn follows
            Orphan { pid, pidfd: crate::host::pidfd_open(pid), file }
        });
        let live = self.channels.values_mut().filter(|c| c.pidfd.is_some() && c.pid > 0).map(|c| {
            // HOST(thread): the VM's end: its table drops with it, and no turn follows
            let _ = crate::host::kill(-c.pid, libc::SIGHUP);
            Orphan { pid: c.pid, pidfd: c.pidfd.take(), file: None }
        });
        let orphans: Vec<Orphan> = deleted.chain(live).chain(waited).collect();
        REAPER.adopt(orphans, spawn_reaper);
    }
}

impl Table {
    /// SIGHUP to the group of each `call-process` child a parked turn waits
    /// for, as shut_down_emacs's kill_buffer_processes: the session ends
    /// with them (`Vm::end_session`), or the VM does.
    fn hang_up_waits(&mut self) -> Vec<Orphan> {
        std::mem::take(&mut self.waits).into_values().map(|c| {
            // HOST(thread): the session's or the VM's end: no turn resumes after it
            let _ = crate::host::kill(-c.pid, libc::SIGHUP);
            Orphan { pid: c.pid, pidfd: c.pidfd, file: None }
        }).collect()
    }
    /// `hang_up_waits` at the session's end, the children to the reaper.
    pub(crate) fn end_waits(&mut self) {
        let orphans = self.hang_up_waits();
        if !orphans.is_empty() { REAPER.adopt(orphans, spawn_reaper); }
    }
}

/// A child no VM owns any more: its pid, a pidfd readable once it exits, and
/// a file to unlink once it is reaped.
struct Orphan {
    pid: i32,
    pidfd: Option<OwnedFd>,
    file: Option<std::path::PathBuf>,
}

/// The host's one reaper thread, shared by every VM. An orphan's pid stays
/// registered here, its only owner, until it is waited for exactly once:
/// unreaped, the pid cannot be reused, and no second waiter exists to reap a
/// reused one.
#[derive(Default)]
struct Reaper {
    // CELL(Plain)
    state: std::sync::Mutex<Reaping>,
}

#[derive(Default)]
struct Reaping {
    orphans: Vec<Orphan>,
    /// The running thread's eventfd, None until a start succeeds.
    wake: Option<std::fs::File>,
}

static REAPER: Reaper = Reaper { state: std::sync::Mutex::new(Reaping { orphans: Vec::new(), wake: None }) };

/// Starts the reaper's thread: production's [`spawn_reaper`], or a test's.
type Start = fn(Box<dyn FnOnce() + Send>) -> io::Result<()>;

fn spawn_reaper(run: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    // HOST(pure): starts a thread of this process, no outside resource (rule 5)
    std::thread::Builder::new().name("romacs-reaper".into()).stack_size(64 * 1024).spawn(run).map(drop)
}

impl Reaper {
    fn lock(&self) -> std::sync::MutexGuard<'_, Reaping> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Register ORPHANS and wake the thread, or start it. A start that fails
    /// keeps every orphan registered; the next handoff, a VM's drop or a
    /// process creation, tries again.
    fn adopt(&'static self, orphans: Vec<Orphan>, start: Start) {
        let mut state = self.lock();
        let fresh = !orphans.is_empty();
        for orphan in orphans {
            match state.orphans.iter_mut().find(|o| o.pid == orphan.pid) {
                Some(known) => known.file = known.file.take().or(orphan.file),
                None => state.orphans.push(orphan),
            }
        }
        if let Some(wake) = &state.wake {
            if !fresh {
                return;
            }
            let _ = std::io::Write::write(&mut &*wake, &1u64.to_ne_bytes());
        } else if !state.orphans.is_empty() {
            state.wake = self.start(start).ok();
        }
    }

    fn start(&'static self, start: Start) -> io::Result<std::fs::File> {
        // HOST(via process_spawn): the reaper starts with a spawn
        // An eventfd duplicated on Linux, a pipe's two ends on macOS.
        let (read_end, wake) = crate::host::wake_pair()?;
        let (read_end, wake) = (std::fs::File::from(read_end), std::fs::File::from(wake));
        start(Box::new(move || self.run(read_end)))?;
        Ok(wake)
    }

    /// Poll the orphans' pidfds and WAKE, then reap whichever ended. Only
    /// this thread removes orphans, so the polled descriptors stay open. An
    /// orphan without a pidfd is checked every 100ms.
    fn run(&self, wake: std::fs::File) {
        loop {
            let (fds, timeout) = {
                let state = self.lock();
                let fds: Vec<_> = std::iter::once(wake.as_raw_fd()).chain(state.orphans.iter().filter_map(|o| o.pidfd.as_ref().map(|fd| fd.as_raw_fd()))).map(|fd| (fd, libc::POLLIN)).collect();
                (fds, state.orphans.iter().any(|o| o.pidfd.is_none()).then(|| std::time::Duration::from_millis(100)))
            };
            let _ = poll(&fds, timeout);
            let _ = std::io::Read::read(&mut &wake, &mut [0; 8]);
            self.lock().orphans.retain(|o| !reap(o));
        }
    }
}

/// Wait for ORPHAN without blocking, then unlink its file: true once it is
/// no longer this host's child to wait for.
fn reap(orphan: &Orphan) -> bool {
    if !reaped(orphan.pid) {
        return false;
    }
    if let Some(file) = &orphan.file {
        // HOST(thread): the host's reaper thread, which holds no Vm
        let _ = crate::host::remove_file(file);
    }
    true
}

/// Wait for PID without blocking: true once it is no longer this host's
/// child to wait for (reaped now, or not a child).
fn reaped(pid: i32) -> bool {
    let Some(pid) = child(pid) else { return true };
    loop {
        // HOST(take): reaps a finished child without blocking: its exit is consumed
        match rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG) {
            Err(rustix::io::Errno::INTR) => {}
            Ok(None) => return false,
            Ok(Some(_)) | Err(_) => return true,
        }
    }
}

/// The child PID names: None for 0 or a negative number, which waitpid
/// would read as a process group.
fn child(pid: i32) -> Option<rustix::process::Pid> {
    if pid > 0 { rustix::process::Pid::from_raw(pid) } else { None }
}

pub(crate) fn last_error() -> io::Error {
    io::Error::last_os_error()
}

pub(crate) fn set_nonblocking(fd: BorrowedFd<'_>) -> io::Result<()> {
    let flags = rustix::fs::fcntl_getfl(fd)?;
    // HOST(pure): in-process: this session's own end of a pipe, pty or socket it made
    Ok(rustix::fs::fcntl_setfl(fd, flags | rustix::fs::OFlags::NONBLOCK)?)
}

pub(crate) fn dup(fd: &OwnedFd) -> io::Result<OwnedFd> {
    // HOST(pure): in-process: a duplicate in this process's own descriptor table
    fd.try_clone()
}

/// The terminal modes of the pty on FD, or None if it is not one.
pub(crate) fn terminal_modes(fd: BorrowedFd<'_>) -> Option<Termios> {
    // HOST(pure): a terminal's modes: a query
    rustix::termios::tcgetattr(fd).ok()
}

/// sysdep.c child_setup_tty: the terminal modes a pty child starts with.
pub(crate) fn child_setup_tty(fd: BorrowedFd<'_>) {
    use rustix::termios::{ControlModes, InputModes, LocalModes, OptionalActions, OutputModes, SpecialCodeIndex};
    let Some(mut s) = terminal_modes(fd) else { return };
    s.output_modes |= OutputModes::OPOST;
    s.output_modes &= !OutputModes::ONLCR;
    #[cfg(target_os = "linux")]
    { s.output_modes &= !(OutputModes::NLDLY | OutputModes::CRDLY | OutputModes::TABDLY | OutputModes::BSDLY
        | OutputModes::VTDLY | OutputModes::FFDLY); }
    // rustix names no delay masks on macOS; termios.h has them all.
    #[cfg(not(target_os = "linux"))]
    { s.output_modes &= !OutputModes::from_bits_retain((libc::NLDLY | libc::CRDLY | libc::TABDLY | libc::BSDLY | libc::VTDLY | libc::FFDLY) as _); }
    s.local_modes &= !LocalModes::ECHO;
    s.local_modes |= LocalModes::ISIG;
    #[cfg(target_os = "linux")]
    {
        s.input_modes &= !(InputModes::IUCLC | InputModes::ISTRIP);
        s.output_modes &= !(OutputModes::OLCUC | OutputModes::TAB3);
    }
    // No IUCLC or OLCUC on macOS; TAB3 lies in TABDLY, cleared above.
    #[cfg(not(target_os = "linux"))]
    { s.input_modes &= !InputModes::ISTRIP; }
    s.control_modes = (s.control_modes & !ControlModes::CSIZE) | ControlModes::CS8;
    s.special_codes[SpecialCodeIndex::VERASE] = 0xff;
    s.special_codes[SpecialCodeIndex::VKILL] = 0xff;
    // GNU keeps ICANON on and sets VEOF to C-d (sysdep.c:588-606).
    s.local_modes |= LocalModes::ICANON;
    s.special_codes[SpecialCodeIndex::VEOF] = 4;
    s.special_codes[SpecialCodeIndex::VEOL] = 0xff;
    // HOST(pure): in-process: the modes of a pty this session made, before any child has it
    let _ = rustix::termios::tcsetattr(fd, OptionalActions::Now, &s);
}

/// The pty's end-of-file character (process_send_eof sends it).
pub(crate) fn tty_eof_char(fd: BorrowedFd<'_>) -> u8 {
    terminal_modes(fd).map_or(4, |s| s.special_codes[rustix::termios::SpecialCodeIndex::VEOF])
}

/// A close-on-exec duplicate of FD numbered 3 or above, so placing a child's
/// standard descriptors cannot close it first.
fn duplicate_above_stdio(fd: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    // HOST(pure): in-process: a duplicate in this process's own descriptor table
    Ok(rustix::io::fcntl_dupfd_cloexec(fd, 3)?)
}

/// What a spawned child gets: GNU emacs_spawn's arguments.
pub(crate) struct Spawn<'a> {
    pub argv: &'a [Vec<u8>],
    pub env: &'a [Vec<u8>],
    pub dir: &'a [u8],
    pub stdin: BorrowedFd<'a>,
    pub stdout: BorrowedFd<'a>,
    pub stderr: BorrowedFd<'a>,
    /// pty_in: make STDIN the controlling terminal.
    pub controlling_tty: bool,
}

/// emacs_spawn: POSIX_SPAWN_SETSID, default SIGINT/SIGQUIT/SIGPROF, an
/// empty signal mask, the given descriptors and environment.
pub(crate) fn spawn(spec: &Spawn<'_>) -> io::Result<i32> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;
    // A process creation retries a reaper that failed to start.
    REAPER.adopt(Vec::new(), spawn_reaper);
    // A program named by a path and no controlling terminal: posix_spawn,
    // which a fork's page-table copy would make cost what the heap weighs.
    if !spec.controlling_tty && spec.argv.first().is_some_and(|p| p.contains(&b'/')) {
        let fds = [duplicate_above_stdio(spec.stdin)?, duplicate_above_stdio(spec.stdout)?, duplicate_above_stdio(spec.stderr)?];
        let env: Vec<Vec<u8>> = spec.env.iter().filter(|e| e.contains(&b'=')).cloned().collect();
        // HOST(via process_spawn): spawned by the primitive (prim/leaf/process.rs)
        let pid = crate::host::spawn_child(spec.argv, &env, spec.dir, fds.each_ref().map(|fd| fd.as_raw_fd()))?;
        crate::isolate::child_spawned(pid);
        return Ok(pid);
    }
    let os = |b: &[u8]| std::ffi::OsStr::from_bytes(b).to_os_string();
    // HOST(via process_spawn): spawned by the primitive (prim/leaf/process.rs)
    let mut command = crate::host::command(os(&spec.argv[0]))?;
    command.args(spec.argv[1..].iter().map(|a| os(a)));
    command.env_clear();
    for entry in spec.env {
        if let Some(eq) = entry.iter().position(|&b| b == b'=') {
            command.env(os(&entry[..eq]), os(&entry[eq + 1..]));
        }
    }
    command.current_dir(os(spec.dir));
    let stdio = |fd: BorrowedFd<'_>| duplicate_above_stdio(fd).map(std::process::Stdio::from);
    command.stdin(stdio(spec.stdin)?).stdout(stdio(spec.stdout)?).stderr(stdio(spec.stderr)?);
    let tty = spec.controlling_tty;
    // UNSAFE(std runs code between fork and exec only through the unsafe pre_exec)
    // SAFETY: the hook runs in the forked child before exec, and calls only
    // async-signal-safe functions (setsid, ioctl, signal), allocating nothing.
    unsafe {
        command.pre_exec(move || {
            // HOST(escape): in the forked child before exec: a session of its own
            // HOST(via process_spawn): spawned by the primitive (prim/leaf/process.rs)
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if tty {
                // HOST(escape): the forked child's controlling terminal, before exec; the spawn is the acquisition
                // HOST(via process_spawn): spawned by the primitive (prim/leaf/process.rs)
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            }
            for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGPROF] {
                // HOST(escape): in the forked child before exec: the default dispositions it starts with
                // HOST(via process_spawn): spawned by the primitive (prim/leaf/process.rs)
                libc::signal(signal, libc::SIG_DFL);
            }
            Ok(())
        });
    }
    // HOST(acquisition): starts the child; host::command is its world-build guard
    // HOST(via process_spawn): spawned by the primitive (prim/leaf/process.rs)
    let child = command.spawn()?;
    // The Child handle is dropped without waiting: the table reaps the pid.
    let pid = child.id() as i32;
    crate::isolate::child_spawned(pid);
    Ok(pid)
}

/// file_accessible_directory_p: DIR is a directory that can be searched.
pub(crate) fn accessible_directory(dir: &[u8]) -> io::Result<()> {
    let path = std::ffi::CString::new(dir).map_err(|_| io::Error::from_raw_os_error(libc::ENOENT))?;
    use std::os::unix::ffi::OsStrExt;
    if !crate::host::metadata(std::ffi::OsStr::from_bytes(dir))?.file_type().is_dir() {
        return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
    }
    crate::host::access(&path, libc::X_OK, crate::host::Ids::Real)
}

/// child_status_changed: a nonblocking waitpid, or None if unchanged.
pub(crate) fn wait_status(pid: i32, options: rustix::process::WaitOptions) -> Option<i32> {
    let child = child(pid)?;
    loop {
        // HOST(take): reaps a finished child without blocking: its exit is consumed
        match rustix::process::waitpid(Some(child), rustix::process::WaitOptions::NOHANG | options) {
            Ok(Some((_, status))) => {
                if status.exited() || status.signaled() { crate::isolate::child_reaped(pid); }
                return Some(status.as_raw());
            }
            Err(rustix::io::Errno::INTR) => {}
            Ok(None) | Err(_) => return None,
        }
    }
}

/// Whether child PID has ended, left unreaped for the wait that takes its
/// status (waitid's WNOWAIT): true too once it is no child of this host's.
/// A waiter without a pidfd asks it between ticks.
pub(crate) fn exited(pid: i32) -> bool {
    let Some(child) = child(pid) else { return true };
    let options = rustix::process::WaitIdOptions::EXITED | rustix::process::WaitIdOptions::NOHANG | rustix::process::WaitIdOptions::NOWAIT;
    loop {
        // HOST(pure): NOHANG and NOWAIT: looks at the child's state, reaps nothing
        match rustix::process::waitid(rustix::process::WaitId::Pid(child), options) {
            Err(rustix::io::Errno::INTR) => {}
            Ok(found) => return found.is_some(),
            Err(_) => return true,
        }
    }
}

/// wait_for_termination: block until PID ends; its wait status.
pub(crate) fn wait_blocking(pid: i32) -> io::Result<i32> {
    let child = child(pid).ok_or(rustix::io::Errno::CHILD)?;
    loop {
        // HOST(block): waits for the child to end (`call-process`)
        match crate::host::blocking("waitpid", "block", || rustix::process::waitpid(Some(child), rustix::process::WaitOptions::empty())) {
            Ok(Some((_, status))) => {
                crate::isolate::child_reaped(pid);
                return Ok(status.as_raw());
            }
            Err(rustix::io::Errno::INTR) => {}
            Ok(None) => return Err(rustix::io::Errno::CHILD.into()),
            Err(error) => return Err(error.into()),
        }
    }
}

/// Whether child PID has exited, without reaping it: its number stays pinned
/// until a wait takes it.
pub(crate) fn child_exited(pid: i32) -> io::Result<bool> {
    let child = child(pid).ok_or(rustix::io::Errno::CHILD)?;
    let options = rustix::process::WaitIdOptions::EXITED | rustix::process::WaitIdOptions::NOHANG | rustix::process::WaitIdOptions::NOWAIT;
    loop {
        // NOHANG answers None while the child runs.
        // HOST(pure): NOHANG and NOWAIT: looks at the child's state, reaps nothing
        match rustix::process::waitid(rustix::process::WaitId::Pid(child), options) {
            Ok(status) => return Ok(status.is_some()),
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// emacs_read: Ok(0) at end of file.
pub(crate) fn read(fd: BorrowedFd<'_>, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        // HOST(take): a process's output; every caller's descriptor is nonblocking or polled ready
        match rustix::io::read(fd, &mut *buf) {
            Err(rustix::io::Errno::INTR) => {}
            read => return Ok(read?),
        }
    }
}

/// One nonblocking write: bytes written, 0 when it would block.
pub(crate) fn write(fd: BorrowedFd<'_>, buf: &[u8]) -> io::Result<usize> {
    loop {
        match send_or_write(fd, buf) {
            Err(rustix::io::Errno::INTR) => {}
            Err(rustix::io::Errno::WOULDBLOCK) => return Ok(0),
            written => return Ok(written?),
        }
    }
}

/// write(2), except that a socket never raises SIGPIPE.
fn send_or_write(fd: BorrowedFd<'_>, buf: &[u8]) -> rustix::io::Result<usize> {
    // HOST(escape, via process_flush): a process or network send
    #[cfg(target_os = "linux")]
    let flags = rustix::net::SendFlags::NOSIGNAL;
    // macOS has no MSG_NOSIGNAL: SO_NOSIGPIPE on a socket does it; on
    // anything else the call fails with ENOTSOCK, and write(2) below runs.
    #[cfg(not(target_os = "linux"))]
    let flags = match rustix::net::sockopt::set_socket_nosigpipe(fd, true) {
        Err(rustix::io::Errno::NOTSOCK) => return rustix::io::write(fd, buf),
        result => result.map(|()| rustix::net::SendFlags::empty())?,
    };
    match rustix::net::send(fd, buf, flags) {
        // HOST(escape, via process_flush): a process or network send
        Err(rustix::io::Errno::NOTSOCK) => rustix::io::write(fd, buf),
        sent => sent,
    }
}

/// Poll FDS (descriptor, events) for at most TIMEOUT; the revents of each.
/// A thread waiting, for a host's blocking wait, until one of a set of
/// process descriptors (`Vm::process_wait_fds') is ready, which it reports
/// once through READY; dropping it ends the wait.  The descriptors must
/// stay open meanwhile, as they do while the VM runs no Lisp.
pub struct ProcessWatch {
    cancel: std::os::unix::net::UnixStream,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ProcessWatch {
    pub fn start(mut fds: Vec<(RawFd, i16)>, ready: impl FnOnce() + Send + 'static) -> io::Result<Self> {
        // HOST(std::net, pure): in-process: ProcessWatch's cancel pair, a socket pair private to this process
        // that stops its own poll thread; it reaches no host fact
        let (cancel, stop) = std::os::unix::net::UnixStream::pair()?;
        // HOST(pure): starts a thread of this process, no outside resource (rule 5)
        let thread = std::thread::Builder::new().name("process-watch".into()).spawn(move || {
            use std::os::fd::AsRawFd;
            fds.push((stop.as_raw_fd(), libc::POLLIN));
            loop {
                let Ok(revents) = poll(&fds, None) else { return };
                let (watched, stopped) = revents.split_at(revents.len() - 1);
                if stopped[0] != 0 { return; }
                if watched.iter().any(|&r| r != 0) {
                    ready();
                    return;
                }
            }
        })?;
        Ok(Self { cancel, thread: Some(thread) })
    }
}

impl Drop for ProcessWatch {
    fn drop(&mut self) {
        use std::io::Write;
        // HOST(pure): in-process: wakes ProcessWatch's poll thread through its private pair, which no outside party sees
        let _ = (&self.cancel).write_all(&[0]);
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

/// Whether any of FDS has an event now, without waiting: what an
/// embedder's idle work asks between its steps (romacs-vm-gui's live
/// image), as `ProcessWatch` would wake it.
#[must_use]
pub fn ready_now(fds: &[(RawFd, i16)]) -> bool {
    poll_now(fds).is_ok_and(|events| events.iter().any(|&event| event != 0))
}

/// FDS's events now, without waiting: a query, which any caller may make.
///
/// # Errors
/// The poll's, an interrupted one retried.
pub fn poll_now(fds: &[(RawFd, i16)]) -> io::Result<Vec<i16>> {
    loop {
        match poll_millis(fds, 0, raw_poll) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            polled => return polled,
        }
    }
}

/// POLLED, with an interrupted poll a wake with no events on its N
/// descriptors.
fn woken(polled: io::Result<Vec<i16>>, n: usize) -> io::Result<Vec<i16>> {
    match polled {
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(vec![0; n]),
        polled => polled,
    }
}

/// Retry STEP on EINTR with the remaining time until DEADLINE, unless STOP
/// says the wait owner has a cancellation or debug condition to act on.
fn poll_with(
    count: usize,
    timeout: Option<std::time::Duration>,
    mut stop: impl FnMut() -> bool,
    mut step: impl FnMut(i32) -> io::Result<Vec<i16>>,
) -> io::Result<Vec<i16>> {
    let deadline = timeout.map(|d| crate::host::monotonic() + d);
    loop {
        let millis = match deadline {
            None => -1,
            Some(end) => {
                let left = end.saturating_duration_since(crate::host::monotonic());
                // Round up, so a wait never returns before its deadline.
                i32::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
            }
        };
        match step(millis) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                if stop() || deadline.is_some_and(|end| crate::host::monotonic() >= end) {
                    return Ok(vec![0; count]);
                }
            }
            polled => return polled,
        }
    }
}

/// FDS polled for at most TIMEOUT, retrying EINTR with the remaining time
/// until STOP says the wait owner has a cancellation or debug condition.
pub(crate) fn poll_retrying(fds: &[(RawFd, i16)], timeout: Option<std::time::Duration>, stop: impl FnMut() -> bool) -> io::Result<Vec<i16>> {
    poll_with(fds.len(), timeout, stop, |millis| poll_millis(fds, millis, raw_poll))
}

/// FDS polled for at most TIMEOUT: a wait, which its caller runs in
/// `Vm::wait` (or off the mutator). Returns zeroed events on EINTR so callers
/// without a stop predicate can act on pending signals and debug-on-event
/// immediately; wait owners that want EINTR retries call `poll_retrying`.
pub(crate) fn poll(fds: &[(RawFd, i16)], timeout: Option<std::time::Duration>) -> io::Result<Vec<i16>> {
    let millis = match timeout {
        None => -1,
        // Round up, so a wait never returns before its deadline.
        Some(d) => i32::try_from(d.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX),
    };
    woken(poll_millis(fds, millis, raw_poll), fds.len())
}

/// poll(2) of SET for at most MILLIS: its count, or -1 with errno set.
fn raw_poll(set: &mut [libc::pollfd], millis: i32) -> i32 {
    if millis != 0 {
        // HOST(block): the process wait
        // UNSAFE(rustix's poll takes borrowed descriptors; these are numbers polled across threads)
        // SAFETY: poll reads and writes the `set.len()' pollfds `set' owns. A
        // descriptor is only a number to it: one closed meanwhile answers
        // POLLNVAL, and no memory is reached through it.
        unsafe { libc::poll(set.as_mut_ptr(), set.len() as libc::nfds_t, millis) }
    } else {
        // HOST(pure): a poll with no timeout, which never waits: a query
        // UNSAFE(rustix's poll takes borrowed descriptors; these are numbers polled across threads)
        // SAFETY: as the wait's, returning at once.
        unsafe { libc::poll(set.as_mut_ptr(), set.len() as libc::nfds_t, 0) }
    }
}

/// FDS's events, polled by RAW (`raw_poll') for at most MILLIS (-1: no
/// bound, 0: none, a query that never waits).  A wait is metered, its
/// error taken inside the meter: the meter's end can change errno.
fn poll_millis(fds: &[(RawFd, i16)], millis: i32, raw: fn(&mut [libc::pollfd], i32) -> i32) -> io::Result<Vec<i16>> {
    let mut set: Vec<libc::pollfd> = fds.iter().map(|&(fd, events)| libc::pollfd { fd, events, revents: 0 }).collect();
    let polled = |set: &mut [libc::pollfd]| match raw(set, millis) {
        n if n < 0 => Err(last_error()),
        n => Ok(n),
    };
    if millis != 0 {
        crate::host::blocking("poll", "block", || polled(&mut set))?;
    } else {
        polled(&mut set)?;
    }
    Ok(set.iter().map(|p| p.revents).collect())
}

/// A socket address as conv_sockaddr_to_lisp reads it: IPv4 and IPv6 with
/// their port, or a local socket's path (empty for an unnamed socket).
pub(crate) enum Address {
    V4([u8; 4], u16),
    V6([u16; 8], u16),
    Local(Vec<u8>),
}

/// ADDRESS in GNU's families; None for another.
fn decode_sockaddr(address: rustix::net::SocketAddrAny) -> Option<Address> {
    match address.address_family() {
        rustix::net::AddressFamily::INET => {
            let v4 = std::net::SocketAddrV4::try_from(address).ok()?;
            Some(Address::V4(v4.ip().octets(), v4.port()))
        }
        rustix::net::AddressFamily::INET6 => {
            let v6 = std::net::SocketAddrV6::try_from(address).ok()?;
            Some(Address::V6(v6.ip().segments(), v6.port()))
        }
        rustix::net::AddressFamily::UNIX => Some(Address::Local(local_name(&address))),
        _ => None,
    }
}

/// A local socket's name, as the LEN bytes of ADDRESS hold it past the
/// family: a NUL ends a path; a Linux abstract name keeps its leading NUL
/// and may hold NULs; an unnamed socket's is empty. Read from the bytes,
/// not through rustix's `SocketAddrUnix`, which reads an unnamed socket as
/// an empty abstract name and indexes past `sun_path` for a path that
/// fills it.
fn local_name(address: &rustix::net::SocketAddrAny) -> Vec<u8> {
    let offset = std::mem::offset_of!(libc::sockaddr_un, sun_path);
    let len = (address.addr_len() as usize).min(size_of::<libc::sockaddr_un>());
    // UNSAFE(rustix's SocketAddrAny has no safe view of its bytes, and its unix decoding misreads these)
    // SAFETY: the storage is a sockaddr_storage the kernel filled, with
    // its first ADDR_LEN bytes initialised; LEN is at most that and at
    // most a sockaddr_un, which the storage is sized for.
    let bytes = unsafe { std::slice::from_raw_parts(address.as_ptr().cast::<u8>(), len) };
    let path = bytes.get(offset..).unwrap_or_default();
    match path.first() {
        Some(&b) if b != 0 => path.split(|&b| b == 0).next().unwrap_or(path).to_vec(),
        _ => path.to_vec(),
    }
}

/// getsockname (LOCAL) or getpeername of the socket FD.
pub(crate) fn socket_address(fd: BorrowedFd<'_>, local: bool) -> io::Result<Option<Address>> {
    // HOST(pure): a socket's address: a query
    let address = if local { Some(rustix::net::getsockname(fd)?) } else { rustix::net::getpeername(fd)? };
    Ok(address.and_then(decode_sockaddr))
}

/// server_accept_connection's accept: the connection, close-on-exec, with
/// the peer's address.
pub(crate) fn accept(listener: BorrowedFd<'_>) -> io::Result<(OwnedFd, Option<Address>)> {
    // HOST(via process_accept): the connection
    let (fd, address) = crate::host::accept(listener)?;
    Ok((fd, address.and_then(decode_sockaddr)))
}

/// SO_ERROR of the socket FD: how its nonblocking connect ended.
pub(crate) fn socket_error(fd: BorrowedFd<'_>) -> i32 {
    // HOST(take): reads and clears SO_ERROR: a nonblocking connect's outcome, consumed
    match rustix::net::sockopt::socket_error(fd) {
        Ok(Ok(())) => 0,
        Ok(Err(error)) | Err(error) => error.raw_os_error(),
    }
}

/// emacs_get_tty_pgrp: the foreground group of the pty on FD.
pub(crate) fn tty_pgrp(fd: BorrowedFd<'_>) -> Option<i32> {
    // HOST(pure): a terminal's foreground process group: a query
    rustix::termios::tcgetpgrp(fd).ok().map(rustix::process::Pid::as_raw_nonzero).map(std::num::NonZeroI32::get)
}

/// GNU's strsignal text for SIGNAL (glibc's English table).
pub(crate) fn signal_description(signal: i32) -> Option<String> {
    crate::host::signal_text(signal)
}

/// gnulib sig2str's name for SIGNUM on macOS: BSD numbering, and no
/// real-time signals.
#[cfg(target_os = "macos")]
pub(crate) fn signal_name(signum: i32) -> Option<String> {
    const NAMES: [&str; 32] = ["EXIT", "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "EMT", "FPE", "KILL", "BUS", "SEGV",
        "SYS", "PIPE", "ALRM", "TERM", "URG", "STOP", "TSTP", "CONT", "CHLD", "TTIN", "TTOU", "IO", "XCPU", "XFSZ",
        "VTALRM", "PROF", "WINCH", "INFO", "USR1", "USR2"];
    usize::try_from(signum).ok().and_then(|i| NAMES.get(i)).map(|name| (*name).into())
}

/// SIGNUM_BOUND on macOS: NSIG - 1.
#[cfg(target_os = "macos")]
pub(crate) fn signal_bound() -> i32 { 31 }

/// gnulib sig2str's name for SIGNUM on GNU/Linux: the first name its table
/// gives the number, or RTMIN+N / RTMAX-N in the real-time range.
#[cfg(target_os = "linux")]
pub(crate) fn signal_name(signum: i32) -> Option<String> {
    const NAMES: [&str; 32] = ["EXIT", "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "BUS", "FPE", "KILL", "USR1", "SEGV",
        "USR2", "PIPE", "ALRM", "TERM", "STKFLT", "CHLD", "CONT", "STOP", "TSTP", "TTIN", "TTOU", "URG", "XCPU", "XFSZ",
        "VTALRM", "PROF", "WINCH", "POLL", "PWR", "SYS"];
    if let Some(name) = usize::try_from(signum).ok().and_then(|i| NAMES.get(i)) { return Some((*name).into()); }
    let (min, max) = (libc::SIGRTMIN(), libc::SIGRTMAX());
    if !(min..=max).contains(&signum) { return None; }
    Some(if signum <= min + (max - min) / 2 {
        if signum == min { "RTMIN".into() } else { format!("RTMIN+{}", signum - min) }
    } else if signum == max { "RTMAX".into() } else { format!("RTMAX-{}", max - signum) })
}

/// SIGNUM_BOUND: the largest signal number.
#[cfg(target_os = "linux")]
pub(crate) fn signal_bound() -> i32 { libc::SIGRTMAX() }

/// Signal names GNU's `signal-process' accepts (sysdep.c sys_siglist order).
pub(crate) fn signal_number(name: &str) -> Option<i32> {
    let name = name.strip_prefix("SIG").or_else(|| name.strip_prefix("sig")).unwrap_or(name);
    Some(match name.to_ascii_uppercase().as_str() {
        "HUP" => libc::SIGHUP, "INT" => libc::SIGINT, "QUIT" => libc::SIGQUIT, "ILL" => libc::SIGILL,
        "ABRT" | "IOT" => libc::SIGABRT, "TRAP" => libc::SIGTRAP,
        #[cfg(target_os = "linux")]
        "EMT" => return None,
        #[cfg(target_os = "macos")]
        "EMT" => libc::SIGEMT,
        #[cfg(target_os = "macos")]
        "INFO" => libc::SIGINFO,
        "FPE" => libc::SIGFPE, "KILL" => libc::SIGKILL, "BUS" => libc::SIGBUS, "SEGV" => libc::SIGSEGV,
        "SYS" => libc::SIGSYS, "PIPE" => libc::SIGPIPE, "ALRM" => libc::SIGALRM, "TERM" => libc::SIGTERM,
        "URG" => libc::SIGURG, "STOP" => libc::SIGSTOP, "TSTP" => libc::SIGTSTP, "CONT" => libc::SIGCONT,
        "CHLD" | "CLD" => libc::SIGCHLD, "TTIN" => libc::SIGTTIN, "TTOU" => libc::SIGTTOU, "IO" | "POLL" => libc::SIGIO,
        "XCPU" => libc::SIGXCPU, "XFSZ" => libc::SIGXFSZ, "VTALRM" => libc::SIGVTALRM, "PROF" => libc::SIGPROF,
        "WINCH" => libc::SIGWINCH, "USR1" => libc::SIGUSR1, "USR2" => libc::SIGUSR2,
        #[cfg(target_os = "linux")]
        "PWR" => libc::SIGPWR,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An interrupted metered wait is a wake with no events, though the
    /// meter's end changes errno before the wait's caller could read it.
    #[test]
    fn an_interrupted_wait_wakes_whatever_errno_the_meter_leaves() {
        static ENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        fn interrupted(_: &mut [libc::pollfd], _: i32) -> i32 {
            errno::set_errno(errno::Errno(libc::EINTR));
            -1
        }
        fn clobbered() {
            ENDED.store(true, std::sync::atomic::Ordering::Relaxed);
            errno::set_errno(errno::Errno(libc::EAGAIN));
        }
        let woke = crate::host::as_evaluator(Some(clobbered as fn()), || woken(poll_millis(&[(0, libc::POLLIN)], 10, interrupted), 1));
        assert!(ENDED.load(std::sync::atomic::Ordering::Relaxed), "the wait was metered");
        assert_eq!(woke.ok(), Some(vec![0]), "an empty wake");
    }

    /// A bound path, an abstract name with a NUL in it, and an unnamed
    /// socket each read back as GNU's process.c names them.
    #[test]
    fn local_socket_names_keep_their_shape() {
        use std::os::unix::net::{SocketAddr, UnixDatagram};
        use std::os::linux::net::SocketAddrExt;
        use std::os::fd::AsFd;
        let dir = std::env::temp_dir().join(format!("romacs-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s");
        let named = UnixDatagram::bind(&path).unwrap();
        let name = |fd: &UnixDatagram| match socket_address(fd.as_fd(), true).unwrap() {
            Some(Address::Local(name)) => name,
            _ => panic!("not a local address"),
        };
        assert_eq!(name(&named), path.as_os_str().as_encoded_bytes());
        let abstract_name = format!("romacs\0names-{}", std::process::id()).into_bytes();
        let hidden = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(&abstract_name).unwrap()).unwrap();
        assert_eq!(name(&hidden), [&[0], &abstract_name[..]].concat());
        assert_eq!(name(&UnixDatagram::unbound().unwrap()), b"");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The child's /proc state letter, or None once no such process exists.
    fn state(pid: i32) -> Option<char> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(") ").and_then(|(_, rest)| rest.chars().next())
    }

    fn poll_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::yield_now();
        }
    }

    fn refuse(_: Box<dyn FnOnce() + Send>) -> io::Result<()> {
        Err(io::Error::from_raw_os_error(libc::EAGAIN))
    }

    // A refused thread start keeps the orphan registered, once, unreaped;
    // the next handoff starts the thread, which reaps it and unlinks its file.
    #[test]
    fn reaper_keeps_orphans_until_a_later_start() {
        let reaper: &'static Reaper = Box::leak(Box::default());
        let dir = std::env::temp_dir().join(format!("romacs-reaper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("orphan");
        std::fs::write(&file, "").unwrap();
        let pid = std::process::Command::new("true").spawn().unwrap().id() as i32;
        reaper.adopt(vec![Orphan { pid, pidfd: crate::host::pidfd_open(pid), file: None }], refuse);
        reaper.adopt(vec![Orphan { pid, pidfd: crate::host::pidfd_open(pid), file: Some(file.clone()) }], refuse);
        assert!(reaper.lock().wake.is_none());
        assert_eq!(reaper.lock().orphans.iter().map(|o| o.pid).collect::<Vec<_>>(), [pid]);
        poll_until("the orphan to exit", || state(pid) == Some('Z'));
        assert!(file.exists());
        reaper.adopt(Vec::new(), spawn_reaper);
        assert!(reaper.lock().wake.is_some());
        poll_until("the orphan to be reaped", || reaper.lock().orphans.is_empty());
        let pid = rustix::process::Pid::from_raw(pid).unwrap();
        assert_eq!(rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG).err(), Some(rustix::io::Errno::CHILD));
        assert!(!file.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn poll_with_retries_eintr_until_ready_or_stopped() {
        let mut calls = 0;
        let revents = poll_with(1, Some(std::time::Duration::from_millis(200)), || false, |millis| {
            calls += 1;
            assert!(millis > 0, "remaining time must stay positive while retrying");
            if calls < 3 { Err(io::Error::from(io::ErrorKind::Interrupted)) } else { Ok(vec![libc::POLLIN]) }
        }).unwrap();
        assert_eq!(calls, 3);
        assert_eq!(revents, vec![libc::POLLIN]);

        let stopped = std::cell::Cell::new(false);
        let mut stop_calls = 0;
        let revents = poll_with(2, Some(std::time::Duration::from_millis(500)), || stopped.get(), |_| {
            stop_calls += 1;
            stopped.set(true);
            Err(io::Error::from(io::ErrorKind::Interrupted))
        }).unwrap();
        assert_eq!(stop_calls, 1, "must return immediately on EINTR when owner stop fires");
        assert_eq!(revents, vec![0, 0]);
    }
}

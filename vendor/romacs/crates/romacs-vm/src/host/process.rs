//! Process facts, user database, machine identity, child spawning, pipes,
//! ptys, termination signals, sockets, external guards, and the keeper client.
use serde_json::{Value as Json, json};
use std::ffi::{CStr, OsStr};
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::blocking::blocking;
use super::env::LAUNCH_MARKERS;
#[cfg(target_os = "linux")]
use super::fs::read_to_string;
use super::record::{
    Fact, building, capturing, encoded, errno, gate, host_fact, is_baked_system_name, p_read, path_json, pinned_pid, record, sha256,
};
use super::sys::{self, Passwd};
use super::{bytes, os};

// Process facts.

/// Write TAG and VALUE to stderr as one line in one write: `TAG: {...}`,
/// the event lines launchers and harnesses parse (`romacs-world`,
/// `romacs-error`). `eprintln!("{}", value)` hands serde's pieces to
/// unbuffered stderr a write apiece, so another thread's output (a graphics
/// driver's warning) could land inside the line.
// HOST(escape): a line on stderr, which launchers parse: a send
pub fn event_line(tag: &str, value: &Json) {
    let mut line = format!("{tag}: ").into_bytes();
    let _ = serde_json::to_writer(&mut line, value);
    line.push(b'\n');
    let _ = io::Write::write_all(&mut io::stderr().lock(), &line);
}

// HOST(pure): a process, user or system query
pub fn current_dir() -> io::Result<PathBuf> {
    if building() {
        p_read(Fact::CurrentDir, "working directory".into());
    }
    crate::host_calls::counted("cwd", std::env::current_dir)
}

// HOST(pure): a process, user or system query
pub fn current_exe() -> io::Result<PathBuf> {
    let result = crate::host_calls::counted("exe", std::env::current_exe);
    if building() {
        host_fact("exe", match &result { Ok(p) => path_json(p), Err(e) => errno(e) });
    }
    result
}

// HOST(pure): a process, user or system query
pub fn pid() -> u32 {
    if capturing() {
        p_read(Fact::Pid, "pid".into());
        return pinned_pid();
    }
    crate::host_calls::counted("pid", std::process::id)
}

// HOST(pure): a process, user or system query
pub fn uid() -> u32 {
    let uid = rustix::process::getuid().as_raw();
    if building() {
        host_fact("uid", json!(uid));
    }
    uid
}

/// Die with PARENT: SIGTERM when the thread that started this process
/// ends, and exit now if PARENT is gone already. A child of a session
/// thread then never outlives the session.
// HOST(escape): sets the kernel's death signal and may exit: a process attribute the host keeps
pub fn die_with_parent(parent: u32) {
    #[cfg(target_os = "linux")]
    let _ = rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::TERM));
    #[cfg(target_os = "macos")]
    let _ = sys::on_parent_exit(libc::SIGTERM);
    if std::os::unix::process::parent_id() != parent {
        std::process::exit(1);
    }
}

/// How far a background process steps back from the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    /// Work nobody waits for, such as a background compile: the weakest
    /// CPU niceness and the idle I/O class.
    Idle,
    /// A worker isolate: work the session waits for, never ahead of it:
    /// niceness 10 and the lowest best-effort I/O level, so the session's
    /// evaluator and render threads always run first.
    Worker,
}

/// Lower the calling thread to PRIORITY; the threads and processes it
/// starts afterwards inherit it, so a process calls it at the start of
/// main. Best effort.
// HOST(escape): lowers this thread's niceness and I/O class, which its children inherit: no inverse
pub fn lower_priority(priority: Priority) {
    const IOPRIO_CLASS_BE: libc::c_long = 2;
    const IOPRIO_CLASS_IDLE: libc::c_long = 3;
    let (nice, io) = match priority {
        Priority::Idle => (19, IOPRIO_CLASS_IDLE << 13),
        Priority::Worker => (10, (IOPRIO_CLASS_BE << 13) | 7),
    };
    let _ = rustix::process::setpriority_process(None, nice);
    sys::set_io_priority(io);
}

/// Name the calling thread NAME (the kernel keeps 15 bytes). On a
/// process's main thread that is the process's own name, the one `ps` and
/// `pgrep` show.
// HOST(escape): a name `ps` shows: others observe it
pub fn set_thread_name(name: &str) -> io::Result<()> {
    gate(|| "thread-name".into())?;
    let name = std::ffi::CString::new(name).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    #[cfg(target_os = "linux")]
    { rustix::thread::set_name(&name).map_err(os) }
    // macOS names only the calling thread, through pthread_setname_np.
    #[cfg(target_os = "macos")]
    { super::sys::set_thread_name(&name) }
}

// HOST(pure): a process, user or system query
pub fn euid() -> u32 {
    let euid = rustix::process::geteuid().as_raw();
    if building() {
        host_fact("euid", json!(euid));
    }
    euid
}

// HOST(pure): a process, user or system query
pub fn gid() -> u32 {
    let gid = rustix::process::getgid().as_raw();
    if building() {
        host_fact("gid", json!(gid));
    }
    gid
}

// HOST(pure): a process, user or system query
pub fn egid() -> u32 {
    let egid = rustix::process::getegid().as_raw();
    if building() {
        host_fact("egid", json!(egid));
    }
    egid
}

// User database.

// HOST(block): an NSS lookup, which can wait on sssd or LDAP
pub fn user_by_uid(uid: u32, buffer: usize) -> Result<Passwd, i32> {
    let result = blocking("getpwuid", "block", || sys::passwd(Ok(uid), buffer));
    user_db(json!({"uid": uid}), &result);
    result
}

// HOST(block): an NSS lookup, which can wait on sssd or LDAP
pub fn user_by_name(name: &CStr, buffer: usize) -> Result<Passwd, i32> {
    let result = blocking("getpwnam", "block", || sys::passwd(Err(name), buffer));
    user_db(json!({"name": encoded(name.to_bytes())}), &result);
    result
}

/// A user-database answer, recorded as a digest of the fields read.
fn user_db(key: Json, result: &Result<Passwd, i32>) {
    if building() {
        let result = match result {
            Ok(p) => json!(sha256(&[Some(p.uid.to_string().as_bytes()), p.name.as_deref(), Some(&p.gecos), p.dir.as_deref()].map(|f| f.map(<[u8]>::to_vec)).iter()
                .flat_map(|f| f.as_ref().map_or(vec![0xff], |f| [f.as_slice(), &[0]].concat())).collect::<Vec<u8>>())),
            Err(status) => json!({"status": status}),
        };
        record("user-db", json!({"key": key, "result": result}));
    }
}

/// getgrgid_r into a BUFFER-byte buffer: the group's name, or the status, 0
/// when there is none.
// HOST(block): an NSS lookup, which can wait on sssd or LDAP
pub fn group_by_gid(gid: u32, buffer: usize) -> Result<Vec<u8>, i32> {
    let result = blocking("getgrgid", "block", || sys::group(Ok(gid), buffer)).and_then(|(name, _)| name.ok_or(0));
    if building() {
        let observed = match &result { Ok(name) => encoded(name), Err(status) => json!({"status": status}) };
        record("user-db", json!({"key": {"gid": gid}, "result": observed}));
    }
    result
}

/// The group NAME names: its gid.
// HOST(block): an NSS lookup, which can wait on sssd or LDAP
pub fn group_by_name(name: &CStr, buffer: usize) -> Result<u32, i32> {
    let result = blocking("getgrnam", "block", || sys::group(Err(name), buffer)).map(|(_, gid)| gid);
    if building() {
        let observed = match &result { Ok(gid) => json!(gid), Err(status) => json!({"status": status}) };
        record("user-db", json!({"key": {"group": encoded(name.to_bytes())}, "result": observed}));
    }
    result
}

/// The names getpwent (users) or getgrent (groups) walks the whole database
/// for, in its order, then endpwent or endgrent, as dired.c Fsystem_users and
/// Fsystem_groups do (so NSS sources count). The walk's cursor is the C
/// library's, shared by the process, so one walk runs at a time.
// HOST(block): walks the account database through NSS, which can wait on sssd or LDAP
pub fn account_names(groups: bool) -> Vec<Vec<u8>> {
    static WALK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _walk = WALK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let names = blocking("account-names", "block", || sys::account_names(groups));
    if building() {
        record("user-db", json!({"key": if groups { "groups" } else { "users" }, "result": sha256(&names.join(&0))}));
    }
    names
}

// Machine.

/// The kernel nodename, which GNU's gethostname returns, read without an
/// unsafe syscall. HOSTNAME and DNS are not consulted.
// HOST(pure): a process, user or system query
pub fn system_name() -> io::Result<String> {
    #[cfg(target_os = "linux")]
    let result = std::fs::read_to_string("/proc/sys/kernel/hostname");
    // No /proc on macOS: uname(3)'s nodename, with the file's newline.
    #[cfg(not(target_os = "linux"))]
    let result = Ok::<_, io::Error>(format!("{}\n", rustix::system::uname().nodename().to_string_lossy()));
    if building() {
        if is_baked_system_name() && capturing() {
            p_read(Fact::SystemName, "system-name".into());
        } else {
            host_fact("system-name", match &result { Ok(name) => json!(name), Err(e) => errno(e) });
        }
    }
    result
}

/// gnulib nproc's processor sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Processors {
    /// NPROC_CURRENT: those this process may run on.
    Current,
    /// The online processors.
    Online,
    /// NPROC_ALL: the configured processors.
    All,
}

/// A per-process fact (`Fact::Processors`): no world is keyed on it.
// HOST(pure): a process, user or system query
pub fn processors(set: Processors) -> u64 {
    p_read(Fact::Processors, "processors".into());
    crate::host_calls::counted("processors", || count_processors(set))
}

fn count_processors(set: Processors) -> u64 {
    let name = match set {
        Processors::Current => {
            #[cfg(target_os = "linux")]
            let count = rustix::thread::sched_getaffinity(None).map_or(0, |cpus| cpus.count());
            // No affinity masks on macOS: the online processors are the current ones.
            #[cfg(not(target_os = "linux"))]
            let count = 0u32;
            if count > 0 { return u64::from(count); }
            libc::_SC_NPROCESSORS_ONLN
        }
        Processors::Online => libc::_SC_NPROCESSORS_ONLN,
        Processors::All => libc::_SC_NPROCESSORS_CONF,
    };
    u64::try_from(sys::sysconf(name)).ok().filter(|&n| n > 0).unwrap_or(1)
}

/// Close this process's standard stream FD (0, 1 or 2).
// HOST(escape): closes stdin, stdout or stderr: the reader sees its end
pub fn close_standard_stream(fd: i32) -> io::Result<()> {
    gate(|| format!("close standard stream {fd}"))?;
    sys::close(fd)
}

/// F with every signal blocked on this thread, so threads it starts leave
/// signals to the threads that handle them.
// HOST(pure): this thread's own signal mask, which no other party observes (rule 5), restored
// before it returns
pub fn with_signals_blocked<T>(f: impl FnOnce() -> T) -> T {
    sys::with_signals_blocked(f)
}

// Processes. A child, and every descriptor this process holds besides its
// standard streams, comes from a function here: the descriptor and child
// calls elsewhere (read, write, poll, fcntl, ioctl, the termios calls, fsync,
// close, waitpid, shutdown, accept) act only on what these returned.

/// Every child process the VM starts comes from a Command made here: a
/// world build refuses it, as an effect it cannot capture (`child`).
// HOST(acquisition): the world build's guard on a child: the caller's `.spawn(`, `.output(` or
// `.status(` is classed too
pub fn command(program: impl AsRef<OsStr>) -> io::Result<Command> {
    gate(|| format!("run {}", String::from_utf8_lossy(program.as_ref().as_bytes())))?;
    Ok(child(program))
}

/// A Command for PROGRAM that inherits none of this process's launch
/// markers (`LAUNCH_MARKERS`): every child of this program starts from one,
/// through `command` when the VM starts it. A child that is to have a marker
/// sets it.
// HOST(pure): builds a Command in memory; the `.spawn(`, `.output(` or `.status(` at the caller
// starts the child
pub fn child(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    for marker in LAUNCH_MARKERS {
        command.env_remove(marker);
    }
    command
}

/// A child process, as GNU's emacs_spawn starts one (callproc.c): ARGV[0],
/// a file name with a slash, run with ARGV and ENV (each `NAME=VALUE') in
/// DIR, FDS as its standard input, output and error, in a session of its
/// own, with SIGINT, SIGQUIT, SIGPROF and SIGPIPE at their defaults and no
/// signal blocked. posix_spawn: the child shares this process's memory
/// until it execs, where a fork would copy page tables whose size grows
/// with the heap. Each of FDS must be above 2, so no descriptor is
/// replaced before it is copied.
// HOST(acquisition): starts a child process (a spawn)
pub fn spawn_child(argv: &[Vec<u8>], env: &[Vec<u8>], dir: &[u8], fds: [std::os::fd::RawFd; 3]) -> io::Result<i32> {
    use std::ffi::CString;
    gate(|| format!("run {}", String::from_utf8_lossy(argv.first().map_or(&[][..], Vec::as_slice))))?;
    let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
    let strings = |list: &[Vec<u8>]| list.iter().map(|b| CString::new(b.as_slice())).collect::<Result<Vec<_>, _>>().map_err(|_| invalid());
    let (argv, env, dir) = (strings(argv)?, strings(env)?, CString::new(dir).map_err(|_| invalid())?);
    sys::spawn(&argv, &env, &dir, fds)
}

/// kill(2): SIGNAL to PID, a process group when negative. Signal 0 asks
/// only whether PID exists and may be signalled.
// HOST(escape): a signal to a process
pub fn kill(pid: i32, signal: i32) -> io::Result<()> {
    gate(|| format!("signal {signal} to {pid}"))?;
    sys::kill(pid, signal)
}

/// A pidfd for PID, readable once it exits.
// HOST(acquisition): a pidfd: a descriptor made
pub fn pidfd_open(pid: i32) -> Option<OwnedFd> {
    gate(|| format!("pidfd {pid}")).ok()?;
    #[cfg(target_os = "linux")]
    { rustix::process::pidfd_open(rustix::process::Pid::from_raw(pid)?, rustix::process::PidfdFlags::empty()).ok() }
    // No pidfds on macOS: callers fall back to polling waitpid.
    #[cfg(not(target_os = "linux"))]
    { let _ = pid; None }
}

/// The process umask, from /proc/self/status (GNU reads it once at
/// startup, fileio.c realmask).
// HOST(pure): a process, user or system query
#[cfg(not(target_os = "linux"))]
pub fn umask() -> io::Result<u32> {
    // No /proc on macOS: set and restore, as GNU's realmask does. Another
    // thread creating a file in between gets 022.
    let previous = rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
    rustix::process::umask(previous);
    crate::host_calls::counted("umask", || Ok(previous.bits() as u32))
}

#[cfg(target_os = "linux")]
pub fn umask() -> io::Result<u32> {
    let status = read_to_string("/proc/self/status")?;
    let mask = status.lines().find_map(|line| line.strip_prefix("Umask:")).and_then(|mask| u32::from_str_radix(mask.trim(), 8).ok())
        .ok_or_else(|| io::Error::other("no Umask in /proc/self/status"));
    crate::host_calls::counted("umask", || mask)
}

/// umask(2): replace the process's file mode creation mask with MASK.
// HOST(escape): the umask (`set-default-file-modes`)
pub fn set_umask(mask: u32) {
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(mask as _));
}

/// Name this process NAME (the kernel keeps 15 bytes): its thread-group
/// leader's name, the one `ps` and `pgrep` show, from any of its threads.
// HOST(escape): a name `ps` shows: others observe it
pub fn set_process_name(name: &str) -> io::Result<()> {
    gate(|| "process-name".into())?;
    #[cfg(target_os = "linux")]
    { std::fs::write("/proc/self/comm", name) }
    // macOS keeps a process's name from its executable; nothing renames it.
    #[cfg(not(target_os = "linux"))]
    { let _ = name; Err(io::Error::new(io::ErrorKind::Unsupported, "renaming a process (/proc/self/comm) is Linux-only")) }
}

/// `emacs_pipe`: a close-on-exec pipe (read end, write end).
// HOST(acquisition): a pipe, socket pair, eventfd or pty: a descriptor made
pub fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    gate(|| "pipe".into())?;
    super::sys::pipe_cloexec(false)
}

/// The SIGTERM or SIGHUP noted and not yet taken, else 0.
static TERMINATION: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// The write end of the pipe the termination and user-signal handlers wake
/// `catch_termination_signals''s thread with.
static TERMINATION_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Async-signal-safe wake of the termination/user-signal reader thread.
pub(super) fn wake_termination_pipe() {
    let fd = TERMINATION_PIPE.load(std::sync::atomic::Ordering::SeqCst);
    if fd >= 0 { sys::wake(fd); }
}

/// Clear any inherited pending termination signal after a fork.
pub(super) fn clear_termination() {
    TERMINATION.store(0, std::sync::atomic::Ordering::SeqCst);
}

extern "C" fn note_termination(signal: libc::c_int) {
    use std::sync::atomic::Ordering;
    TERMINATION.store(signal, Ordering::SeqCst);
    // Only async-signal-safe calls here: the store and write(2).
    wake_termination_pipe();
}

/// sysdep.c init_signals's SIGTERM and SIGHUP, for an embedder that ends
/// its session as emacs.c terminate_due_to_signal does, with `kill-emacs':
/// the handler notes the signal and a thread of its own calls WAKE, which
/// a handler may not. `termination_signal' takes it.
// HOST(acquisition): a wake pipe, its reader thread and the SIGTERM and SIGHUP handlers
pub fn catch_termination_signals(wake: std::sync::Arc<dyn Fn() + Send + Sync>) -> io::Result<()> {
    use std::os::fd::IntoRawFd;
    let (reader, writer) = pipe()?;
    // The handlers never block: a full pipe already holds a wake. A new
    // pipe's end has no other status flag to keep.
    rustix::fs::fcntl_setfl(&writer, rustix::fs::OFlags::NONBLOCK).map_err(os)?;
    TERMINATION_PIPE.store(writer.into_raw_fd(), std::sync::atomic::Ordering::SeqCst);
    std::thread::Builder::new().name("romacs-signals".into()).spawn(move || {
        let mut byte = [0u8];
        while rustix::io::read(&reader, &mut byte) == Ok(1) {
            wake();
        }
    })?;
    for signal in [libc::SIGTERM, libc::SIGHUP] {
        gate(|| format!("handle signal {signal}"))?;
        sys::catch_signal(signal, note_termination, libc::SA_RESTART)?;
    }
    Ok(())
}

/// The termination signal `catch_termination_signals' noted since the
/// last call, taken; `pending' only looks.
// HOST(take): takes a signal the host delivered: consumed, nonblocking
pub fn termination_signal(pending: bool) -> Option<i32> {
    use std::sync::atomic::Ordering;
    let signal = if pending { TERMINATION.load(Ordering::SeqCst) } else { TERMINATION.swap(0, Ordering::SeqCst) };
    (signal != 0).then_some(signal)
}

static MESSAGES_TO_STDERR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether `message' also writes to stderr while `noninteractive' is nil.
/// GNU's xdisp.c message_to_stderr writes only in batch; a bare VM's tools
/// and test runners report through stderr, so that is the default, and an
/// interactive embedder (the GUI) turns it off: its echo area is no log.
// HOST(pure): a process-wide flag of this process: no host access
pub fn set_messages_to_stderr(on: bool) {
    MESSAGES_TO_STDERR.store(on, std::sync::atomic::Ordering::Relaxed);
}

// HOST(pure): a process, user or system query
pub fn messages_to_stderr() -> bool {
    MESSAGES_TO_STDERR.load(std::sync::atomic::Ordering::Relaxed)
}

/// uname's release (editfns.c init_editfns).
// HOST(pure): a process, user or system query
pub fn os_release() -> String {
    rustix::system::uname().release().to_string_lossy().into_owned()
}

/// sysconf (_SC_ARG_MAX) / 4, GNU's crude bytes to characters (callproc.c:2249).
// HOST(pure): a process, user or system query
pub fn command_line_max() -> i64 {
    match sys::sysconf(libc::_SC_ARG_MAX) { n if n > 0 => n as i64 / 4, _ => 4096 }
}

/// The server this process is, as GNU's `--fg-daemon=NAME' is a daemon
/// (emacs.c daemon_type, `IS_DAEMON'): set once, at the command line,
/// for the whole process.
static DAEMON: std::sync::OnceLock<String> = std::sync::OnceLock::new();

// HOST(pure): a process-wide flag of this process: no host access
pub fn set_daemon(name: &str) {
    let _ = DAEMON.set(name.to_owned());
}

/// The name `daemonp' answers, while this process is a server.
// HOST(pure): a process, user or system query
pub fn daemon() -> Option<&'static str> {
    DAEMON.get().map(String::as_str)
}

/// A close-on-exec, nonblocking eventfd: a wakeup counter no file names.
// HOST(acquisition): a pipe, socket pair, eventfd or pty: a descriptor made
#[cfg(target_os = "linux")]
pub fn eventfd() -> io::Result<OwnedFd> {
    use rustix::event::EventfdFlags;
    gate(|| "eventfd".into())?;
    rustix::event::eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).map_err(os)
}

/// A wakeup channel: (read end, write end), close-on-exec and nonblocking.
/// An eventfd on Linux, both ends one descriptor; a pipe on macOS, which has
/// no eventfd. Writing 8 bytes wakes a poll on the read end; reading drains.
// HOST(acquisition): a pipe, socket pair, eventfd or pty: a descriptor made
pub fn wake_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    #[cfg(target_os = "linux")]
    {
        let fd = eventfd()?;
        Ok((fd.try_clone()?, fd))
    }
    #[cfg(not(target_os = "linux"))]
    {
        gate(|| "wake pipe".into())?;
        super::sys::pipe_cloexec(true)
    }
}

/// allocate_pty with posix_openpt: the master and the slave's name.
// HOST(acquisition): a pipe, socket pair, eventfd or pty: a descriptor made
pub fn allocate_pty() -> io::Result<(OwnedFd, Vec<u8>)> {
    use rustix::pty::OpenptFlags;
    gate(|| "pty".into())?;
    #[cfg(target_os = "linux")]
    let master = rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC).map_err(os)?;
    // posix_openpt takes no O_CLOEXEC on macOS: set it after.
    #[cfg(not(target_os = "linux"))]
    let master = rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).map_err(os).and_then(|fd| super::sys::cloexec(fd))?;
    rustix::pty::grantpt(&master).and_then(|()| rustix::pty::unlockpt(&master)).map_err(os)?;
    let name = rustix::pty::ptsname(&master, Vec::with_capacity(64)).map_err(os)?;
    Ok((master, name.into_bytes()))
}

/// The pty slave NAME, opened without becoming the controlling terminal.
// HOST(acquisition): a pipe, socket pair, eventfd or pty: a descriptor made
pub fn open_tty(name: &[u8]) -> io::Result<OwnedFd> {
    gate(|| format!("terminal {}", String::from_utf8_lossy(name)))?;
    use rustix::fs::OFlags;
    let path = std::ffi::CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    rustix::fs::open(&*path, OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC, rustix::fs::Mode::empty()).map_err(os)
}

/// The C library's text for the error ERRNO (`emacs_strerror`).
// HOST(pure): a process, user or system query
#[must_use]
pub fn error_text(errno: i32) -> String {
    sys::error_text(errno)
}

/// The C library's text for the signal SIGNAL, None if it has none.
// HOST(pure): a process, user or system query
#[must_use]
pub fn signal_text(signal: i32) -> Option<String> {
    sys::signal_text(signal)
}

// Sockets and external guards.

/// HOST:PORT's addresses, from the C library's resolver.
// HOST(block): asks the resolver, which can wait on a DNS server
pub fn resolve(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    gate(|| format!("resolve {host}:{port}"))?;
    use std::net::ToSocketAddrs;
    blocking("resolve", "block", || (host, port).to_socket_addrs().map(Iterator::collect))
}

/// NAME's IP addresses as the C library's resolver gives them, one for each
/// datagram socket address (GNU's `network-lookup-address-info'): FAMILY
/// is `AF_UNSPEC', `AF_INET' or `AF_INET6'; NUMERIC treats NAME as a
/// numeric address (`AI_NUMERICHOST'), with no DNS.  Err is the
/// resolver's reason (`gai_strerror'), or, in build mode, that no build performs it.
// HOST(block): asks the resolver, which can wait on a DNS server
pub fn lookup_addresses(name: &str, family: i32, numeric: bool) -> Result<Vec<std::net::IpAddr>, String> {
    gate(|| format!("resolve {name}")).map_err(|e| e.to_string())?;
    let c_name = std::ffi::CString::new(name).map_err(|_| "Name contains a NUL".to_string())?;
    blocking("getaddrinfo", "block", || sys::lookup_addresses(&c_name, family, numeric))
}

// HOST(acquisition): a socket: a listener or a connection
pub fn listen(addr: SocketAddr) -> io::Result<TcpListener> {
    gate(|| format!("listen {addr}"))?;
    TcpListener::bind(addr)
}

// HOST(acquisition): a socket: a listener or a connection
pub fn connect(addr: SocketAddr) -> io::Result<TcpStream> {
    gate(|| format!("connect {addr}"))?;
    TcpStream::connect(addr)
}

/// `sqlite-open` of NAME is about to open it: the connection is a live
/// resource of this process, which no image holds, and SQLite reads and
/// writes the file itself, past this boundary. In a build the open is an
/// effect, so it is not made: a definition form that opens one is deferred
/// to restore, and any other form leaves its entry to load in the session.
// HOST(acquisition): the world build's guard on `sqlite-open`; its `Connection::open` is classed
// where it runs
pub fn sqlite_open(name: &[u8]) -> io::Result<()> {
    gate(|| format!("open sqlite database {}", String::from_utf8_lossy(name)))
}

/// A foreign call of WHAT is about to run: what it does is past this
/// boundary. In a build it is not made, as `sqlite_open` is not: the form
/// that calls is deferred to restore.
///
/// # Errors
/// Returns an error if the current host policy forbids foreign calls.
// HOST(acquisition): the world build's guard on foreign calls; the call is classed where it runs
pub fn foreign(what: impl FnOnce() -> String) -> io::Result<()> {
    gate(|| format!("foreign {}", what()))
}

// sockaddr_un's sun_path holds the name and its NUL.
pub(crate) const LOCAL_SOCKET_PATH_MAX: usize = 107;

/// A listening local (Unix domain) stream socket bound to PATH.
// HOST(acquisition): a socket: a listener or a connection
pub fn listen_local(path: &Path) -> io::Result<std::os::unix::net::UnixListener> {
    gate(|| format!("listen {}", bytes(path)))?;
    std::os::unix::net::UnixListener::bind(path)
}

// HOST(acquisition): a socket: a listener or a connection
pub fn connect_local(path: &Path) -> io::Result<std::os::unix::net::UnixStream> {
    gate(|| format!("connect {}", bytes(path)))?;
    std::os::unix::net::UnixStream::connect(path)
}

/// connect_network_socket's nonblocking connect to the local socket PATH:
/// a close-on-exec stream socket, connected or (EINPROGRESS) connecting.
// HOST(acquisition): a socket: a listener or a connection
pub fn connect_local_nonblocking(path: &Path) -> io::Result<OwnedFd> {
    gate(|| format!("connect {}", bytes(path)))?;
    if path.as_os_str().len() > LOCAL_SOCKET_PATH_MAX {
        return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    let address = rustix::net::SocketAddrUnix::new(path).map_err(os)?;
    connect_in_progress(rustix::net::AddressFamily::UNIX, &address)
}

/// A close-on-exec, nonblocking stream socket of FAMILY to ADDRESS,
/// connected or (EINPROGRESS, or EINTR, which leaves a nonblocking connect
/// in progress) connecting.
fn connect_in_progress(family: rustix::net::AddressFamily, address: &impl rustix::net::addr::SocketAddrArg) -> io::Result<OwnedFd> {
    use rustix::net::SocketType;
    let socket = super::sys::socket(family, SocketType::STREAM, true)?;
    match rustix::net::connect(&socket, address) {
        Ok(()) | Err(rustix::io::Errno::INPROGRESS | rustix::io::Errno::INTR) => Ok(socket),
        Err(error) => Err(os(error)),
    }
}

/// accept4 on the listening socket LISTENER: the connection, close-on-exec,
/// and the peer's address, if the kernel names one.
///
/// # Errors
/// A refused effect, or what accept4(2) reports.
// HOST(acquisition): a socket: a listener or a connection
pub fn accept(listener: std::os::fd::BorrowedFd<'_>) -> io::Result<(OwnedFd, Option<rustix::net::SocketAddrAny>)> {
    gate(|| format!("accept on {}", std::os::fd::AsRawFd::as_raw_fd(&listener)))?;
    #[cfg(target_os = "linux")]
    { Ok(rustix::net::acceptfrom_with(listener, rustix::net::SocketFlags::CLOEXEC)?) }
    // No accept4 on macOS: accept, then close-on-exec.
    #[cfg(not(target_os = "linux"))]
    { let (fd, address) = rustix::net::acceptfrom(listener)?; Ok((super::sys::cloexec(fd)?, address)) }
}

/// connect_network_socket's nonblocking connect: a close-on-exec stream
/// socket to ADDR, connected or (EINPROGRESS) connecting.
// HOST(acquisition): a socket: a listener or a connection
pub fn connect_nonblocking(addr: SocketAddr) -> io::Result<OwnedFd> {
    gate(|| format!("connect {addr}"))?;
    let family = match addr { SocketAddr::V4(_) => rustix::net::AddressFamily::INET, SocketAddr::V6(_) => rustix::net::AddressFamily::INET6 };
    connect_in_progress(family, &addr)
}

// The keeper (crate romacs-keeper): the process that holds this session's
// kept descriptors and is its kept children's parent (`keeper.rs`).

/// Attach to the keeper listening at PATH, its handshake's waits ended by STOP.
///
/// # Errors
/// An effect a build did not perform, the keeper's own refusal, in words, or STOP.
// HOST(acquisition): a connection to the keeper
pub fn keeper_attach(path: &Path, stop: &mut dyn FnMut() -> bool) -> Result<romacs_keeper::Client, romacs_keeper::client::WaitError> {
    gate(|| format!("keeper {}", bytes(path))).map_err(|e| e.to_string())?;
    romacs_keeper::Client::connect_with(path, vec![romacs_keeper::proto::class()], stop)
}

/// Link CLIENT to its keeper again, one try, after a wait broke the link.
///
/// # Errors
/// An effect a build did not perform, or no keeper of the same epoch there, in words.
// HOST(acquisition): a new connection to the keeper
pub fn keeper_heal(client: &mut romacs_keeper::Client) -> Result<(), String> {
    gate(|| format!("keeper {}", bytes(client.path()))).map_err(|e| e.to_string())?;
    client.heal()
}

/// Find CLIENT's keeper again where it listens, after its exec in place.
///
/// # Errors
/// An effect a build did not perform, or no keeper of the same epoch there, in words.
// HOST(acquisition): a connection to the keeper
pub fn keeper_reconnect(client: &mut romacs_keeper::Client) -> Result<(), String> {
    gate(|| format!("keeper {}", bytes(client.path()))).map_err(|e| e.to_string())?;
    client.reconnect()
}

/// Have CLIENT's keeper exec the binary at PROGRAM in place, and find it
/// again where it listens.
///
/// # Errors
/// An effect a build did not perform, the keeper's refusal of PROGRAM, or no keeper of the
/// same epoch after it, in words.
// HOST(acquisition): has the keeper exec in place, then reconnects to it (rule 1: acquisition first)
pub fn keeper_exec(client: &mut romacs_keeper::Client, program: &Path) -> Result<(), String> {
    gate(|| format!("keeper {} exec {}", bytes(client.path()), bytes(program))).map_err(|e| e.to_string())?;
    client.exec(program)
}

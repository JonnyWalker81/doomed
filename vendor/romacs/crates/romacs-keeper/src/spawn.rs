//! Spawning and reaping, as a library.
//!
//! One spawn mechanism with two hosts: the keeper calls it for children
//! that must outlive a session, and a process that keeps no children
//! (`--batch`, a test, a worker VM) calls the same code itself. A [`Spec`]
//! carries everything the child's start depends on, whole: nothing is
//! inherited from the spawner but what the spec names.
//!
//! Descriptors, the pty, the pidfd, waits and reaping go through rustix.
//! Two things stay direct C library calls, because no crate in the lock
//! file covers them safely: `fork` and everything the child does before
//! its `execve` ([`Plan::child`]), and a signal that rustix's `Signal`
//! cannot name ([`signal`]): realtime signals and 0.

#[cfg(target_os = "linux")]
use std::ffi::CString;
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::{AsFd, AsRawFd, RawFd};
use std::os::fd::OwnedFd;

use romacs_record::{Error, Reader, Writer};
#[cfg(target_os = "linux")]
use rustix::io::Errno;
#[cfg(target_os = "linux")]
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, WaitIdStatus, WaitOptions, WaitStatus};
#[cfg(target_os = "linux")]
use rustix::pty::OpenptFlags;

use crate::proto::count;

/// What a child's descriptor is, and so what the spawner keeps of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// `/dev/null`; nothing is kept.
    Null,
    /// The read end of a pipe; the spawner keeps the write end.
    Reads,
    /// The write end of a pipe; the spawner keeps the read end.
    Writes,
    /// One end of a stream socketpair; the spawner keeps the other.
    Socket,
    /// The spec's one pty, as the child's controlling terminal when the
    /// spec asks for a session. The spawner keeps the master, once, at the
    /// first such slot.
    Pty,
}

/// Everything a child's start depends on.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Spec {
    /// The program (looked up in no path) and its arguments.
    pub argv: Vec<Vec<u8>>,
    /// The whole environment, `NAME=value` each.
    pub env: Vec<Vec<u8>>,
    pub cwd: Vec<u8>,
    pub umask: u32,
    /// `(resource, soft, hard)` for `setrlimit`.
    pub limits: Vec<(u32, u64, u64)>,
    /// The blocked signals: bit N-1 for signal N.
    pub sigmask: u64,
    /// Whether the child leads a new session (and takes the pty as its
    /// controlling terminal).
    pub setsid: bool,
    /// The child's descriptors, by number. Every other one is closed.
    pub fds: Vec<(u32, End)>,
    /// The pty's columns and rows.
    pub pty_size: (u16, u16),
}

impl Spec {
    #[must_use]
    pub fn write(&self, mut w: Writer) -> Writer {
        let list = |mut w: Writer, items: &[Vec<u8>]| {
            w = w.u32(count(items.len()));
            items.iter().fold(w, |w, item| w.bytes(item))
        };
        w = list(w, &self.argv);
        w = list(w, &self.env);
        w = w.bytes(&self.cwd).u32(self.umask).u32(count(self.limits.len()));
        for &(resource, soft, hard) in &self.limits {
            w = w.u32(resource).u64(soft).u64(hard);
        }
        w = w.u64(self.sigmask).u8(u8::from(self.setsid)).u32(count(self.fds.len()));
        for &(fd, end) in &self.fds {
            w = w.u32(fd).u8(end as u8);
        }
        w.u16(self.pty_size.0).u16(self.pty_size.1)
    }

    /// # Errors
    /// [`Error::Truncated`], also for an end this build does not know.
    pub fn read(r: &mut Reader<'_>) -> Result<Self, Error> {
        fn list(r: &mut Reader<'_>) -> Result<Vec<Vec<u8>>, Error> {
            (0..r.u32()?).map(|_| r.bytes().map(<[u8]>::to_vec)).collect()
        }
        let (argv, env) = (list(r)?, list(r)?);
        let (cwd, umask) = (r.bytes()?.to_vec(), r.u32()?);
        let limits = (0..r.u32()?).map(|_| Ok((r.u32()?, r.u64()?, r.u64()?))).collect::<Result<_, Error>>()?;
        let (sigmask, setsid) = (r.u64()?, r.u8()? != 0);
        let fds = (0..r.u32()?).map(|_| {
            let (fd, end) = (r.u32()?, r.u8()?);
            let end = [End::Null, End::Reads, End::Writes, End::Socket, End::Pty].into_iter().find(|e| *e as u8 == end).ok_or(Error::Truncated)?;
            Ok((fd, end))
        }).collect::<Result<_, Error>>()?;
        Ok(Self { argv, env, cwd, umask, limits, sigmask, setsid, fds, pty_size: (r.u16()?, r.u16()?) })
    }
}

/// A spawned child: the spawner is its parent and holds these.
pub struct Child {
    pub pid: i32,
    /// Names the child without its pid: signals and waits go through it.
    pub pidfd: OwnedFd,
    /// The spawner's ends, in the order of the spec's kept slots.
    pub fds: Vec<OwnedFd>,
}

#[cfg(target_os = "linux")]
fn os<T: PartialOrd + Default>(result: T) -> io::Result<T> {
    if result < T::default() { Err(io::Error::last_os_error()) } else { Ok(result) }
}

#[cfg(target_os = "linux")]
/// Retry CALL while a signal interrupts it.
fn restarting<T>(mut call: impl FnMut() -> rustix::io::Result<T>) -> io::Result<T> {
    loop {
        match call() {
            Err(Errno::INTR) => {}
            result => return result.map_err(io::Error::from),
        }
    }
}

#[cfg(target_os = "linux")]
fn pid(raw: i32) -> io::Result<Pid> { Pid::from_raw(raw).ok_or_else(|| io::ErrorKind::InvalidInput.into()) }

#[cfg(target_os = "linux")]
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> { Ok(rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?) }

#[cfg(target_os = "linux")]
fn socketpair() -> io::Result<(OwnedFd, OwnedFd)> {
    use rustix::net::{AddressFamily, SocketFlags, SocketType};
    Ok(rustix::net::socketpair(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC, None)?)
}

#[cfg(target_os = "linux")]
/// A pty's master and slave, sized: what `openpty` does, close-on-exec.
/// The master is opened as the C library's `posix_openpt` opens it, not by
/// rustix's `openpt`, which reports a full pty table (`ENOSPC`) as `EAGAIN`.
/// As `openpty`, a size the slave refuses is no failure.
fn pty(size: (u16, u16)) -> io::Result<(OwnedFd, OwnedFd)> {
    use rustix::fs::{Mode, OFlags};
    let master = rustix::fs::open(c"/dev/ptmx", OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())?;
    rustix::pty::grantpt(&master)?;
    rustix::pty::unlockpt(&master)?;
    let slave = rustix::pty::ioctl_tiocgptpeer(&master, OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
    let _ = rustix::termios::tcsetwinsize(&slave, rustix::termios::Winsize { ws_row: size.1, ws_col: size.0, ws_xpixel: 0, ws_ypixel: 0 });
    Ok((master, slave))
}

#[cfg(target_os = "linux")]
/// The child's ends by descriptor number, and the spawner's.
type Ends = (Vec<(RawFd, OwnedFd)>, Vec<OwnedFd>);

#[cfg(target_os = "linux")]
/// The child's and the spawner's ends for each slot of SPEC.
fn ends(spec: &Spec) -> io::Result<Ends> {
    let (mut theirs, mut ours, mut slave) = (Vec::new(), Vec::new(), None::<OwnedFd>);
    for &(fd, end) in &spec.fds {
        let fd = RawFd::try_from(fd).map_err(|_| io::ErrorKind::InvalidInput)?;
        let (child, parent) = match end {
            End::Null => (std::fs::OpenOptions::new().read(true).write(true).open("/dev/null")?.into(), None),
            End::Reads => { let (read, write) = pipe()?; (read, Some(write)) }
            End::Writes => { let (read, write) = pipe()?; (write, Some(read)) }
            End::Socket => { let (a, b) = socketpair()?; (a, Some(b)) }
            End::Pty => if let Some(slave) = &slave {
                (slave.try_clone()?, None)
            } else {
                let (master, s) = pty(spec.pty_size)?;
                slave = Some(s.try_clone()?);
                (s, Some(master))
            },
        };
        theirs.push((fd, child));
        ours.extend(parent);
    }
    Ok((theirs, ours))
}

#[cfg(target_os = "linux")]
fn c_strings(items: &[Vec<u8>]) -> io::Result<Vec<CString>> {
    items.iter().map(|item| CString::new(item.as_slice()).map_err(|_| io::ErrorKind::InvalidInput.into())).collect()
}

#[cfg(target_os = "linux")]
/// Start the child SPEC describes. The caller becomes its parent.
///
/// # Errors
/// A malformed spec (`InvalidInput`), a refused pipe, pty or fork, or the
/// child's own failure before or at its `execve`, with the system's error.
pub fn spawn(spec: &Spec) -> io::Result<Child> {
    let argv = c_strings(&spec.argv)?;
    let env = c_strings(&spec.env)?;
    let cwd = CString::new(spec.cwd.as_slice()).map_err(|_| io::ErrorKind::InvalidInput)?;
    if argv.is_empty() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let pointers = |items: &[CString]| items.iter().map(|s| s.as_ptr()).chain([std::ptr::null()]).collect::<Vec<_>>();
    let (argv, env) = (pointers(&argv), pointers(&env));
    let (theirs, ours) = ends(spec)?;
    let (report, failure) = pipe()?;
    // The child moves its descriptors above every number it must fill.
    let floor = theirs.iter().map(|(fd, _)| *fd).max().unwrap_or(2).max(2) + 1;
    let pty = spec.fds.iter().zip(&theirs).find(|((_, end), _)| *end == End::Pty).map(|(_, (_, fd))| fd.as_raw_fd());
    let plan = Plan { spec, cwd: &cwd, argv: &argv, env: &env, theirs: &theirs, failure: failure.as_raw_fd(), floor, pty };
    let raw = plan.fork()?;
    drop((failure, theirs));
    let child = pid(raw)?;
    // PID is this process's unreaped child, so the number cannot have been reused.
    let pidfd = rustix::process::pidfd_open(child, rustix::process::PidfdFlags::empty()).map_err(io::Error::from);
    // The pipe closes at the exec: end of file is success, four bytes are
    // the child's errno, and anything else is a failure of the report.
    let mut errno = [0u8; 4];
    let reported = match restarting(|| rustix::io::read(&report, &mut errno)) {
        Ok(0) => Ok(()),
        Ok(4) => Err(io::Error::from_raw_os_error(i32::from_ne_bytes(errno))),
        Ok(_) => Err(io::ErrorKind::UnexpectedEof.into()),
        Err(error) => Err(error),
    };
    match (reported, pidfd) {
        (Ok(()), Ok(pidfd)) => Ok(Child { pid: raw, pidfd, fds: ours }),
        (reported, pidfd) => {
            // Kill and reap this process's own child.
            let _ = rustix::process::kill_process(child, Signal::KILL);
            let _ = restarting(|| rustix::process::waitpid(Some(child), rustix::process::WaitOptions::empty()));
            Err(reported.err().or(pidfd.err()).unwrap_or_else(|| io::ErrorKind::Other.into()))
        }
    }
}

/// Off Linux no child is spawned: a [`Child`] is named by a pidfd, which
/// this system lacks, and only the keeper and the remote daemon, both
/// Linux-only, spawn this way.
///
/// # Errors
/// Always `Unsupported`.
#[cfg(not(target_os = "linux"))]
pub fn spawn(_spec: &Spec) -> io::Result<Child> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "romacs-keeper spawning is Linux-only (it names children by pidfd)"))
}

#[cfg(target_os = "linux")]
/// What the forked child needs, prepared before the fork.
struct Plan<'a> {
    spec: &'a Spec,
    cwd: &'a CString,
    argv: &'a [*const libc::c_char],
    env: &'a [*const libc::c_char],
    theirs: &'a [(RawFd, OwnedFd)],
    failure: RawFd,
    floor: RawFd,
    pty: Option<RawFd>,
}

#[cfg(target_os = "linux")]
impl Plan<'_> {
    /// Fork: the child becomes the program ([`Self::child`]), and the
    /// parent gets its pid.
    #[expect(unsafe_code, reason = "fork: see the SAFETY comment")]
    fn fork(&self) -> io::Result<i32> {
        // SAFETY: fork in a possibly threaded process: the child runs only
        // `Plan::child`, which makes system calls alone (no allocation, no
        // lock, no unwinding) on memory prepared before the fork, and ends
        // in execve or _exit. No crate in the lock file forks safely:
        // rustix's fork is part of its unstable runtime API, and std's
        // spawn cannot hand the child exactly the spec (its descriptors by
        // number, its controlling pty).
        // UNSAFE(rustix's fork is unsafe; std's spawn cannot follow the spec)
        let raw = os(unsafe { libc::fork() })?;
        if raw == 0 { self.child(); }
        Ok(raw)
    }

    /// Become the program, or write the errno of what failed to the report
    /// pipe and exit.
    ///
    /// Between `fork` and `execve` in a process that may have threads, only
    /// async-signal-safe calls are allowed. The session, the directory and
    /// the umask go through rustix, whose calls are plain system calls. The
    /// rest are direct C library calls: the descriptor moves work on raw
    /// numbers this child cannot hold as owned or borrowed descriptors
    /// (dropping one closes it, and the numbers are moved and refilled
    /// here), and rustix's signal disposition, signal mask and `execve`
    /// calls are unsafe runtime functions, its resource limits a closed
    /// enum where the spec carries a number.
    #[expect(unsafe_code, reason = "the child's system calls: see the SAFETY comment")]
    fn child(&self) -> ! {
        let mut report = self.failure;
        macro_rules! fail { ($errno:expr) => {{
            let errno: i32 = $errno;
            libc::write(report, (&raw const errno).cast(), 4);
            libc::_exit(127)
        }}; }
        macro_rules! check { ($call:expr) => { if $call < 0 { fail!(*libc::__errno_location()) } }; }
        macro_rules! safely { ($call:expr) => { if let Err(error) = $call { fail!(error.raw_os_error()) } }; }
        // SAFETY: after fork, in the child: system calls only, on values
        // prepared before the fork and descriptors this process owns. The
        // pointers given to execve are NUL-terminated strings and
        // null-terminated arrays that outlive the call.
        // UNSAFE(raw descriptor moves, signal dispositions and execve: rustix's are unsafe)
        unsafe {
            for signal in 1..=64 {
                libc::signal(signal, libc::SIG_DFL);
            }
            if self.spec.setsid { safely!(rustix::process::setsid()); }
            // Above every target, so no dup2 below overwrites a source.
            let failure = libc::fcntl(self.failure, libc::F_DUPFD_CLOEXEC, self.floor);
            check!(failure);
            report = failure;
            let mut moved = [0; 64];
            if self.theirs.len() > moved.len() { fail!(libc::E2BIG) }
            for (index, (_, fd)) in self.theirs.iter().enumerate() {
                moved[index] = libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, self.floor);
                check!(moved[index]);
            }
            let mut pty = -1;
            for (index, (target, fd)) in self.theirs.iter().enumerate() {
                check!(libc::dup2(moved[index], *target));
                if Some(fd.as_raw_fd()) == self.pty && pty < 0 { pty = *target; }
            }
            if self.spec.setsid && pty >= 0 { check!(libc::ioctl(pty, libc::TIOCSCTTY, 0)); }
            // Close all but the targets (dup2 cleared their close-on-exec)
            // and the report pipe, which closes at the exec.
            let mut low = 0;
            loop {
                let mut next = failure;
                for (target, _) in self.theirs { if *target >= low && *target < next { next = *target; } }
                if next > low { libc::close_range(low.cast_unsigned(), (next - 1).cast_unsigned(), 0); }
                if next == failure { break; }
                low = next + 1;
            }
            libc::close_range((failure + 1).cast_unsigned(), u32::MAX, 0);
            safely!(rustix::process::chdir(self.cwd.as_c_str()));
            rustix::process::umask(rustix::fs::Mode::from_raw_mode(self.spec.umask));
            for &(resource, soft, hard) in &self.spec.limits {
                check!(libc::setrlimit(resource as _, &libc::rlimit { rlim_cur: soft, rlim_max: hard }));
            }
            let mut mask: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut mask);
            for signal in 1..=64 {
                if self.spec.sigmask >> (signal - 1) & 1 == 1 { libc::sigaddset(&raw mut mask, signal); }
            }
            check!(libc::sigprocmask(libc::SIG_SETMASK, &raw const mask, std::ptr::null_mut()));
            libc::execve(self.argv[0], self.argv.as_ptr(), self.env.as_ptr());
            fail!(*libc::__errno_location())
        }
    }
}

/// What a parent last learned of a child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    Exited(i32),
    /// Killed by this signal.
    Signaled(i32),
    /// Stopped by this signal.
    Stopped(i32),
    Continued,
}

impl Status {
    #[cfg(target_os = "linux")]
    fn of_wait(status: WaitStatus) -> Self {
        if let Some(code) = status.exit_status() { return Status::Exited(code); }
        if let Some(signal) = status.terminating_signal() { return Status::Signaled(signal); }
        status.stopping_signal().map_or(Status::Continued, Status::Stopped)
    }

    #[cfg(target_os = "linux")]
    fn of_waitid(status: &WaitIdStatus) -> Self {
        if let Some(code) = status.exit_status() { return Status::Exited(code); }
        if let Some(signal) = status.terminating_signal() { return Status::Signaled(signal); }
        status.stopping_signal().or(status.trapping_signal()).map_or(Status::Continued, Status::Stopped)
    }

    #[must_use]
    pub fn ended(self) -> bool { matches!(self, Status::Exited(_) | Status::Signaled(_)) }

    #[must_use]
    pub fn write(self, w: Writer) -> Writer {
        let (tag, value) = match self {
            Status::Running => (0, 0),
            Status::Exited(code) => (1, code),
            Status::Signaled(signal) => (2, signal),
            Status::Stopped(signal) => (3, signal),
            Status::Continued => (4, 0),
        };
        w.u8(tag).u32(value.cast_unsigned())
    }

    /// # Errors
    /// [`Error::Truncated`].
    pub fn read(r: &mut Reader<'_>) -> Result<Self, Error> {
        let (tag, value) = (r.u8()?, r.u32()?.cast_signed());
        Ok(match tag {
            1 => Status::Exited(value),
            2 => Status::Signaled(value),
            3 => Status::Stopped(value),
            4 => Status::Continued,
            _ => Status::Running,
        })
    }
}

#[cfg(target_os = "linux")]
/// The change of state of the child PIDFD names, if one is pending. Never
/// blocks; an exit reaps the child.
#[must_use]
pub fn wait(pidfd: &OwnedFd) -> Option<Status> {
    let options = WaitIdOptions::NOHANG | WaitIdOptions::EXITED | WaitIdOptions::STOPPED | WaitIdOptions::CONTINUED;
    rustix::process::waitid(WaitId::PidFd(pidfd.as_fd()), options).ok().flatten().map(|status| Status::of_waitid(&status))
}

#[cfg(target_os = "linux")]
/// Any child's change of state, if one is pending: its pid and new status.
/// Never blocks; an exit reaps the child. Only for a process that is the
/// parent of every child it may meet (the keeper): elsewhere it would take
/// a change another part of the process waits for.
#[must_use]
pub fn wait_any() -> Option<(i32, Status)> {
    let options = WaitOptions::NOHANG | WaitOptions::UNTRACED | WaitOptions::CONTINUED;
    rustix::process::wait(options).ok().flatten().map(|(pid, status)| (pid.as_raw_nonzero().get(), Status::of_wait(status)))
}

#[cfg(target_os = "linux")]
/// Send SIGNAL to the process PIDFD names, or to its process group when
/// GROUP names the group's leader pid (the child of a spec with a session).
/// That leader must be the caller's unreaped child, so its pid still names
/// the group.
///
/// # Errors
/// The system's refusal; `ESRCH` once the process is gone.
pub fn signal(pidfd: &OwnedFd, group: Option<i32>, signal: i32) -> io::Result<()> {
    // The pidfd names one process for good; the group call is made by the
    // unreaped leader's parent, so the pid still names that group.
    match (Signal::from_named_raw(signal), group) {
        (Some(named), Some(leader)) => Ok(rustix::process::kill_process_group(pid(leader)?, named)?),
        (Some(named), None) => Ok(rustix::process::pidfd_send_signal(pidfd, named)?),
        (None, group) => signal_by_number(pidfd.as_fd(), group, signal),
    }
}

#[cfg(target_os = "linux")]
/// [`signal`] for a number rustix's safe `Signal` does not name: a
/// realtime signal, or 0, which only asks whether the process is there.
/// rustix makes one only by an unsafe constructor, so the system calls are
/// made directly.
#[expect(unsafe_code, reason = "kill and pidfd_send_signal by number: see the SAFETY comment")]
fn signal_by_number(pidfd: std::os::fd::BorrowedFd<'_>, group: Option<i32>, signal: i32) -> io::Result<()> {
    // A leader is a pid, as for a named signal: never 0, which would name
    // the keeper's own group.
    let group = group.map(pid).transpose()?;
    // SAFETY: both calls take integers and a null siginfo, no memory of
    // this process.
    // UNSAFE(rustix makes a signal it does not name only by an unsafe constructor)
    os(unsafe {
        match group {
            Some(leader) => libc::kill(-leader.as_raw_nonzero().get(), signal),
            None => libc::c_int::from(libc::syscall(libc::SYS_pidfd_send_signal, pidfd.as_raw_fd(), signal, std::ptr::null::<libc::siginfo_t>(), 0) < 0).wrapping_neg(),
        }
    }).map(drop)
}

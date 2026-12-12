//! The C library calls host.rs makes that no crate in Cargo.lock covers
//! safely. Each is a small safe function around one unsafe call, declared
//! with its reason, so this file is the whole of the host boundary's unsafe
//! code. host.rs records, refuses and replays; these only call.
//!
//! rustix, the system-call layer, has no user database (NSS is the C
//! library's), `posix_spawn`, getaddrinfo, sysconf, alarm, getrusage,
//! `ioprio_set`, `perf_event_open`, another thread's CPU clock, or
//! the C library's error and signal texts. Its close is unsafe, its read and
//! write need a borrowed descriptor (and borrowing a raw number is unsafe),
//! its fchmodat refuses NOFOLLOW, and its kill and `pidfd_send_signal` take
//! only named signals and no flags. Its fork, sigaction, sigprocmask and
//! `exit_group` are in its runtime module, a feature left off here: it is for
//! C runtimes that replace the C library rather than run beside it.
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::time::Duration;

/// A C call's 0-or-error result.
fn status(result: libc::c_int) -> io::Result<()> {
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// close(2) of FD, with its error, which dropping an OwnedFd discards.
/// FD is the caller's to give up: an OwnedFd's, or a descriptor no one
/// else will use again.
pub(super) fn close(fd: RawFd) -> io::Result<()> {
    // UNSAFE(rustix's close and try_close are unsafe fns: closing a raw number is unsafe in every crate)
    // SAFETY: close takes only a number; the caller owns FD and never uses
    // it again, so no other owner's descriptor is closed under it.
    status(unsafe { libc::close(fd) })
}

/// close(2) of an owned descriptor, with its error.
pub(super) fn close_owned(fd: OwnedFd) -> io::Result<()> {
    close(fd.into_raw_fd())
}

/// ioprio_set(2) of the calling thread to IO (class << 13 | level); best
/// effort. rustix has no ioprio call.
#[cfg(target_os = "linux")]
pub(super) fn set_io_priority(io: libc::c_long) {
    const IOPRIO_WHO_PROCESS: libc::c_long = 1;
    // UNSAFE(rustix has no ioprio_set: a raw system call)
    // SAFETY: ioprio_set takes three integers and reads no memory.
    unsafe { libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0 as libc::c_long, io) };
}

/// macOS has no I/O classes: an idle-class request (Linux's class 3) puts
/// the thread's disk I/O in the throttled tier, the nearest to Linux's
/// idle class; best effort, as on Linux.
#[cfg(target_os = "macos")]
pub(super) fn set_io_priority(io: libc::c_long) {
    const IOPRIO_CLASS_IDLE: libc::c_long = 3;
    // sys/resource.h; libc does not export setiopolicy_np's constants.
    const IOPOL_TYPE_DISK: libc::c_int = 0;
    const IOPOL_SCOPE_THREAD: libc::c_int = 1;
    const IOPOL_THROTTLE: libc::c_int = 3;
    const IOPOL_UTILITY: libc::c_int = 4;
    unsafe extern "C" {
        fn setiopolicy_np(iotype: libc::c_int, scope: libc::c_int, policy: libc::c_int) -> libc::c_int;
    }
    let policy = if io >> 13 == IOPRIO_CLASS_IDLE { IOPOL_THROTTLE } else { IOPOL_UTILITY };
    // UNSAFE(no crate wraps setiopolicy_np)
    // SAFETY: setiopolicy_np takes three integers and reads no memory.
    unsafe { setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD, policy) };
}

/// sysconf(3) of NAME: the C library's answer, which for the processor
/// counts and ARG_MAX no kernel interface rustix wraps gives.
pub(super) fn sysconf(name: libc::c_int) -> libc::c_long {
    // UNSAFE(rustix has no sysconf: the processor counts and ARG_MAX are the C library's own answers)
    // SAFETY: sysconf takes an integer and reads no memory of ours.
    unsafe { libc::sysconf(name) }
}

// User database: NSS is the C library's, so these go through it.

/// A passwd entry's fields, as the C library's bytes.
pub struct Passwd {
    pub uid: u32,
    /// pw_name, absent when the entry has none.
    pub name: Option<Vec<u8>>,
    pub gecos: Vec<u8>,
    /// pw_dir, absent when the entry has none.
    pub dir: Option<Vec<u8>>,
}

/// The fields of ENTRY, copied out of the buffer its strings point into.
fn passwd_fields(entry: &libc::passwd) -> Passwd {
    let field = |p: *const libc::c_char| {
        // UNSAFE(the C library's entry holds C strings: from_ptr is unsafe)
        // SAFETY: a non-null field of an entry the lookup filled points at
        // a NUL-terminated string in its buffer, which outlives ENTRY's use.
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_bytes().to_vec())
    };
    Passwd { uid: entry.pw_uid, name: field(entry.pw_name), gecos: field(entry.pw_gecos).unwrap_or_default(), dir: field(entry.pw_dir) }
}

/// getpwuid_r (KEY a uid) or getpwnam_r (a name) into a BUFFER-byte
/// buffer, so NSS sources count: the entry, or the status, 0 when there is
/// none.
pub(super) fn passwd(key: Result<u32, &CStr>, buffer: usize) -> Result<Passwd, i32> {
    let mut buffer = vec![0 as libc::c_char; buffer];
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // UNSAFE(rustix has no user database: getpwuid_r and getpwnam_r are the C library's NSS)
    // SAFETY: ENTRY, BUFFER (with its length) and FOUND are live locals the
    // lookup writes; NAME is NUL-terminated. FOUND is ENTRY or null after,
    // and a non-null FOUND is ENTRY filled, its strings in BUFFER.
    unsafe {
        let status = match key {
            Ok(uid) => libc::getpwuid_r(uid, entry.as_mut_ptr(), buffer.as_mut_ptr(), buffer.len(), &mut found),
            Err(name) => libc::getpwnam_r(name.as_ptr(), entry.as_mut_ptr(), buffer.as_mut_ptr(), buffer.len(), &mut found),
        };
        if status != 0 || found.is_null() {
            return Err(status);
        }
        Ok(passwd_fields(entry.assume_init_ref()))
    }
}

/// getgrgid_r (KEY a gid) or getgrnam_r (a name) into a BUFFER-byte
/// buffer: the group's name, if it has one, and gid, or the status, 0 when
/// there is none.
pub(super) fn group(key: Result<u32, &CStr>, buffer: usize) -> Result<(Option<Vec<u8>>, u32), i32> {
    let mut buffer = vec![0 as libc::c_char; buffer];
    let mut entry = std::mem::MaybeUninit::<libc::group>::uninit();
    let mut found: *mut libc::group = std::ptr::null_mut();
    // UNSAFE(rustix has no user database: getgrgid_r and getgrnam_r are the C library's NSS)
    // SAFETY: as in `passwd`: live locals the lookup writes, a
    // NUL-terminated name; a non-null FOUND is the filled ENTRY, whose
    // non-null name points into BUFFER.
    unsafe {
        let status = match key {
            Ok(gid) => libc::getgrgid_r(gid, entry.as_mut_ptr(), buffer.as_mut_ptr(), buffer.len(), &mut found),
            Err(name) => libc::getgrnam_r(name.as_ptr(), entry.as_mut_ptr(), buffer.as_mut_ptr(), buffer.len(), &mut found),
        };
        if status != 0 || found.is_null() {
            return Err(status);
        }
        let name = (*found).gr_name;
        Ok(((!name.is_null()).then(|| CStr::from_ptr(name).to_bytes().to_vec()), (*found).gr_gid))
    }
}

/// The names getpwent (users) or getgrent (groups) walks the whole database
/// for, in its order, between setpwent and endpwent (setgrent, endgrent).
/// The cursor is the C library's, shared by the process: the caller holds
/// one walk at a time.
pub(super) fn account_names(groups: bool) -> Vec<Vec<u8>> {
    let mut names = Vec::new();
    // UNSAFE(rustix has no user database: the getpwent and getgrent walks are the C library's NSS)
    // SAFETY: the walk's calls take no arguments; each entry's name is read
    // before the next call reuses the C library's static entry, and the
    // caller serializes walks.
    unsafe {
        if groups { libc::setgrent() } else { libc::setpwent() }
        loop {
            let name = if groups { libc::getgrent().as_ref().map(|g| g.gr_name) } else { libc::getpwent().as_ref().map(|p| p.pw_name) };
            let Some(name) = name else { break };
            if !name.is_null() { names.push(CStr::from_ptr(name).to_bytes().to_vec()); }
        }
        if groups { libc::endgrent() } else { libc::endpwent() }
    }
    names
}

// Counters and clocks.

/// A pinned counter of the calling thread's user-space instructions
/// (perf_event_open, which rustix lacks); None where the kernel refuses.
#[cfg(target_os = "linux")]
pub(super) fn open_instruction_counter() -> Option<OwnedFd> {
    // perf_event_attr, PERF_ATTR_SIZE_VER0: type HARDWARE (0) and size,
    // config INSTRUCTIONS (1), flags pinned | exclude_kernel | exclude_hv.
    const PERF_FLAG_FD_CLOEXEC: libc::c_ulong = 8;
    let mut attr = [0u64; 8];
    attr[0] = 64 << 32;
    attr[1] = 1;
    attr[5] = 1 << 2 | 1 << 5 | 1 << 6;
    // UNSAFE(rustix has no perf_event_open: a raw system call)
    // SAFETY: ATTR is a PERF_ATTR_SIZE_VER0 struct that outlives the call;
    // a non-negative result is a new descriptor this thread owns.
    unsafe {
        let fd = libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), 0, -1, -1, PERF_FLAG_FD_CLOEXEC);
        (fd >= 0).then(|| OwnedFd::from_raw_fd(fd as RawFd))
    }
}

/// macOS has no perf_event_open: there is no counter, as where Linux refuses.
#[cfg(not(target_os = "linux"))]
pub(super) fn open_instruction_counter() -> Option<OwnedFd> { None }

/// getrusage(RUSAGE_SELF)'s user and system times.
pub(super) fn self_usage() -> io::Result<(Duration, Duration)> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // UNSAFE(rustix has no getrusage; its process CPU clock gives the sum, not user and system apart)
    // SAFETY: getrusage writes the whole struct it is given, which is
    // initialized once it returns 0.
    let usage = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) < 0 {
            return Err(io::Error::last_os_error());
        }
        usage.assume_init()
    };
    let part = |t: libc::timeval| Duration::new(t.tv_sec.max(0) as u64, (t.tv_usec.clamp(0, 999_999) as u32) * 1000);
    Ok((part(usage.ru_utime), part(usage.ru_stime)))
}

/// The calling thread's Mach port, whose scheduler state any thread can
/// read (macOS has no pthread_getcpuclockid).
#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
pub(super) struct MachThread(libc::mach_port_t);

#[cfg(target_os = "macos")]
impl MachThread {
    pub(super) fn this() -> Self {
        // SAFETY: pthread_self is the calling thread; the port names it for as long as it lives.
        Self(unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) })
    }

    /// Whether the thread is on a processor now; None once it is gone.
    pub(super) fn running(self) -> Option<bool> {
        let mut info = std::mem::MaybeUninit::<libc::thread_basic_info>::zeroed();
        let mut count = libc::THREAD_BASIC_INFO_COUNT;
        // UNSAFE(thread_info is Mach's only reader of another thread's state)
        // SAFETY: INFO has room for COUNT integers, the size THREAD_BASIC_INFO fills.
        let status = unsafe {
            libc::thread_info(self.0, libc::THREAD_BASIC_INFO as libc::thread_flavor_t, info.as_mut_ptr().cast(), &mut count)
        };
        // SAFETY: thread_info filled INFO when it returned KERN_SUCCESS.
        (status == libc::KERN_SUCCESS).then(|| unsafe { info.assume_init() }.run_state == libc::TH_STATE_RUNNING)
    }
}

/// The CPU-time clock of the thread that made it, readable from any thread
/// (pthread_getcpuclockid).
#[derive(Clone, Copy)]
pub(super) struct ThreadCpuClock(pub(super) libc::clockid_t);

impl ThreadCpuClock {
    #[cfg(not(target_os = "linux"))]
    pub(super) fn of_this_thread() -> io::Result<Self> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "another thread's CPU clock (pthread_getcpuclockid) is Linux-only"))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn of_this_thread() -> io::Result<Self> {
        let mut clock: libc::clockid_t = 0;
        // UNSAFE(rustix has no pthread_getcpuclockid: a thread's clock id is the C library's encoding)
        // SAFETY: CLOCK is a live local; pthread_self is the calling thread.
        match unsafe { libc::pthread_getcpuclockid(libc::pthread_self(), &mut clock) } {
            0 => Ok(Self(clock)),
            error => Err(io::Error::from_raw_os_error(error)),
        }
    }

    /// Seconds and nanoseconds; None once the thread is gone.
    pub(super) fn now(self) -> Option<(i64, i64)> {
        let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
        // UNSAFE(rustix's clock_gettime_dynamic takes no raw clock id, so reads no other thread's CPU clock)
        // SAFETY: clock_gettime fills TIME when it returns 0.
        unsafe { (libc::clock_gettime(self.0, time.as_mut_ptr()) == 0).then(|| { let t = time.assume_init(); (t.tv_sec, t.tv_nsec) }) }
    }
}

// Files.

/// fchmodat: PATH's mode bits, a symlink's own under NOFOLLOW. The C
/// library emulates NOFOLLOW where the kernel lacks fchmodat2; rustix
/// refuses it.
pub(super) fn chmod(path: &CStr, mode: u32, nofollow: bool) -> io::Result<()> {
    let flags = if nofollow { libc::AT_SYMLINK_NOFOLLOW } else { 0 };
    // UNSAFE(rustix's chmodat refuses NOFOLLOW with OPNOTSUPP; the C library calls fchmodat2 or emulates it)
    // SAFETY: PATH is NUL-terminated and only read.
    status(unsafe { libc::fchmodat(libc::AT_FDCWD, path.as_ptr(), mode as libc::mode_t, flags) })
}

/// mkostemp, as the C library's: a new file named TEMPLATE with its
/// trailing XXXXXX replaced by letters and digits, created exclusively,
/// read-write, mode 0600 and close-on-exec, and that name. EINVAL when
/// TEMPLATE holds a NUL or does not end in XXXXXX.
pub(super) fn temp_file(template: &[u8]) -> io::Result<(Vec<u8>, File)> {
    temp_file_from(template, || {
        let mut bytes = [0u8; 6];
        fill_random(&mut bytes)?;
        Ok(bytes)
    })
}

/// Fill BYTES from the kernel's random source: getrandom(2) on Linux,
/// getentropy(2) (at most 256 bytes a call) on macOS.
pub(crate) fn fill_random(bytes: &mut [u8]) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut filled = 0;
        while filled < bytes.len() {
            filled += rustix::rand::getrandom(&mut bytes[filled..], rustix::rand::GetRandomFlags::empty())?;
        }
    }
    #[cfg(not(target_os = "linux"))]
    for chunk in bytes.chunks_mut(256) {
        // UNSAFE(no crate in the lock file wraps getentropy)
        // SAFETY: CHUNK is a live buffer of at most 256 bytes, getentropy's limit.
        status(unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), chunk.len()) })?;
    }
    Ok(())
}

/// `temp_file` with its random bytes from RANDOM, one draw a name tried:
/// a taken name draws again, as often as the C library tries (62³).
fn temp_file_from(template: &[u8], mut random: impl FnMut() -> io::Result<[u8; 6]>) -> io::Result<(Vec<u8>, File)> {
    const LETTERS: &[u8; 62] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    use rustix::fs::{Mode, OFlags};
    if template.contains(&0) || !template.ends_with(b"XXXXXX") {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let mut name = template.to_vec();
    let stem = name.len() - 6;
    for _ in 0..62u32.pow(3) {
        for (slot, byte) in name[stem..].iter_mut().zip(random()?) {
            *slot = LETTERS[usize::from(byte) % LETTERS.len()];
        }
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        match rustix::fs::open(name.as_slice(), flags, Mode::RUSR | Mode::WUSR) {
            Ok(fd) => return Ok((name, File::from(fd))),
            Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(io::Error::from_raw_os_error(libc::EEXIST))
}

// Processes.

/// GNU's emacs_spawn by posix_spawn, as `host::spawn_child` describes:
/// ARGV run with ENV in DIR, FDS as its standard streams, in a session of
/// its own, with SIGINT, SIGQUIT, SIGPROF and SIGPIPE at their defaults and
/// no signal blocked. Its pid.
pub(super) fn spawn(argv: &[CString], env: &[CString], dir: &CStr, fds: [RawFd; 3]) -> io::Result<i32> {
    let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
    let program = argv.first().ok_or_else(invalid)?;
    let pointers = |list: &[CString]| list.iter().map(|c| c.as_ptr().cast_mut()).chain([std::ptr::null_mut()]).collect::<Vec<_>>();
    let (argp, envp) = (pointers(argv), pointers(env));
    let ok = |r: libc::c_int| if r == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(r)) };
    // UNSAFE(rustix has no posix_spawn, and std's Command reaches a session of its own and these signal defaults only through an unsafe pre_exec)
    // SAFETY: the actions and attributes are initialized before use and
    // destroyed after; every pointer passed outlives the call.
    unsafe {
        let mut actions = std::mem::MaybeUninit::<libc::posix_spawn_file_actions_t>::uninit();
        ok(libc::posix_spawn_file_actions_init(actions.as_mut_ptr()))?;
        let mut attr = std::mem::MaybeUninit::<libc::posix_spawnattr_t>::uninit();
        if let Err(error) = ok(libc::posix_spawnattr_init(attr.as_mut_ptr())) {
            libc::posix_spawn_file_actions_destroy(actions.as_mut_ptr());
            return Err(error);
        }
        let (actions, attr) = (actions.as_mut_ptr(), attr.as_mut_ptr());
        let prepared = (|| -> io::Result<()> {
            for (target, fd) in fds.into_iter().enumerate() {
                ok(libc::posix_spawn_file_actions_adddup2(actions, fd, target as libc::c_int))?;
            }
            ok(libc::posix_spawn_file_actions_addchdir_np(actions, dir.as_ptr()))?;
            let mut defaults: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut defaults);
            for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGPROF, libc::SIGPIPE] {
                libc::sigaddset(&mut defaults, signal);
            }
            ok(libc::posix_spawnattr_setsigdefault(attr, &defaults))?;
            let mut mask: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut mask);
            ok(libc::posix_spawnattr_setsigmask(attr, &mask))?;
            #[cfg(target_os = "linux")]
            let setsid = libc::POSIX_SPAWN_SETSID as libc::c_int;
            // spawn.h, macOS 10.15 and later; the libc crate lacks it.
            #[cfg(target_os = "macos")]
            let setsid: libc::c_int = 0x0400;
            let flags = setsid | libc::POSIX_SPAWN_SETSIGDEF as libc::c_int | libc::POSIX_SPAWN_SETSIGMASK as libc::c_int;
            ok(libc::posix_spawnattr_setflags(attr, flags as libc::c_short))
        })();
        let mut pid: libc::pid_t = 0;
        let spawned = prepared.and_then(|()| ok(libc::posix_spawn(&mut pid, program.as_ptr(), actions, attr, argp.as_ptr(), envp.as_ptr())));
        libc::posix_spawnattr_destroy(attr);
        libc::posix_spawn_file_actions_destroy(actions);
        spawned.map(|()| pid)
    }
}

/// kill(2): SIGNAL, any number (0 only asks), to PID, a group when
/// negative. rustix takes only named signals.
pub(super) fn kill(pid: i32, signal: i32) -> io::Result<()> {
    // UNSAFE(rustix's kill takes only named signals, and Signal::from_raw_unchecked, which makes any number one, is unsafe)
    // SAFETY: kill takes two integers and reads no memory.
    status(unsafe { libc::kill(pid, signal) })
}

/// pidfd_send_signal(2) with FLAGS, which rustix's takes none of.
#[cfg(target_os = "linux")]
pub(super) fn pidfd_send_signal(pidfd: BorrowedFd<'_>, signal: i32, flags: libc::c_uint) -> io::Result<()> {
    // UNSAFE(rustix's pidfd_send_signal takes no flags and only named signals)
    // SAFETY: a null siginfo asks for the kernel's default; the rest are
    // integers.
    status(unsafe { libc::syscall(libc::SYS_pidfd_send_signal, pidfd.as_raw_fd(), signal, std::ptr::null::<libc::siginfo_t>(), flags) } as libc::c_int)
}

/// macOS has no pidfds; none is ever opened there (`pidfd_open`).
#[cfg(not(target_os = "linux"))]
pub(super) fn pidfd_send_signal(_pidfd: BorrowedFd<'_>, _signal: i32, _flags: libc::c_uint) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "pidfd_send_signal is Linux-only"))
}

/// macOS stand-in for prctl(PR_SET_PDEATHSIG): a thread that waits on a
/// kqueue for the parent process's exit (EVFILT_PROC, NOTE_EXIT) and then
/// sends SIGNAL to this process. Linux fires when the parent *thread*
/// exits; this fires when the parent process does.
#[cfg(target_os = "macos")]
pub(super) fn on_parent_exit(signal: i32) -> io::Result<()> {
    let parent = std::os::unix::process::parent_id();
    // UNSAFE(no crate in the lock file wraps kqueue's EVFILT_PROC)
    // SAFETY: kqueue takes nothing; the new descriptor is owned here.
    let queue = unsafe { libc::kqueue() };
    if queue < 0 { return Err(io::Error::last_os_error()); }
    // SAFETY: QUEUE was just made and is owned by this OwnedFd alone.
    let queue = unsafe { OwnedFd::from_raw_fd(queue) };
    let change = libc::kevent { ident: parent as libc::uintptr_t, filter: libc::EVFILT_PROC, flags: libc::EV_ADD | libc::EV_ONESHOT,
                                fflags: libc::NOTE_EXIT, data: 0, udata: std::ptr::null_mut() };
    // SAFETY: CHANGE is one live kevent; no event list is passed.
    if unsafe { libc::kevent(queue.as_raw_fd(), &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
        // ESRCH: the parent is gone already, which the caller checks for.
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ESRCH) { Ok(()) } else { Err(error) };
    }
    std::thread::Builder::new().name("parent-exit".into()).spawn(move || {
        let mut event = std::mem::MaybeUninit::<libc::kevent>::zeroed();
        loop {
            // SAFETY: EVENT has room for the one event asked for.
            let n = unsafe { libc::kevent(queue.as_raw_fd(), std::ptr::null(), 0, event.as_mut_ptr(), 1, std::ptr::null()) };
            if n > 0 { break; }
            if n < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) { return; }
        }
        // SAFETY: kill takes two integers.
        unsafe { libc::kill(libc::getpid(), signal) };
    })?;
    Ok(())
}

/// pathconf(3) of PATH's _PC_CASE_SENSITIVE: whether its volume tells
/// letter cases apart, as GNU's darwin build asks (fileio.c
/// file_name_case_insensitive_err).
#[cfg(target_os = "macos")]
pub(super) fn case_sensitive(path: &CStr) -> io::Result<bool> {
    // UNSAFE(rustix has no pathconf)
    // SAFETY: PATH is NUL-terminated and only read.
    match unsafe { libc::pathconf(path.as_ptr(), libc::_PC_CASE_SENSITIVE) } {
        -1 => Err(io::Error::last_os_error()),
        answer => Ok(answer != 0),
    }
}

/// The peer's uid on a unix socket: getpeereid(3), as macOS has no SO_PEERCRED.
#[cfg(target_os = "macos")]
pub(super) fn peer_uid(socket: BorrowedFd<'_>) -> Option<u32> {
    let (mut uid, mut gid) = (0, 0);
    // UNSAFE(rustix has no getpeereid)
    // SAFETY: UID and GID are live locals getpeereid writes.
    (unsafe { libc::getpeereid(socket.as_raw_fd(), &mut uid, &mut gid) } == 0).then_some(uid)
}

/// A stable id of the calling thread: its Mach port name, unique among
/// the process's live threads, as a Linux tid is.
#[cfg(target_os = "macos")]
pub(super) fn thread_id() -> i32 {
    // SAFETY: pthread_self names the calling thread, which is alive.
    unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) as i32 }
}

/// getloadavg(3): the 1, 5 and 15 minute averages.
#[cfg(target_os = "macos")]
pub(super) fn load_average() -> Option<Vec<f64>> {
    let mut loads = [0f64; 3];
    // SAFETY: LOADS has room for the three averages asked for.
    (unsafe { libc::getloadavg(loads.as_mut_ptr(), 3) } == 3).then(|| loads.to_vec())
}

/// RAM and swap totals and free amounts, in bytes, as sysinfo(2) gives
/// them on Linux: hw.memsize, vm.swapusage and the VM's free page count.
#[cfg(target_os = "macos")]
pub(super) fn memory_info() -> Option<[u64; 4]> {
    fn sysctl<T: Copy>(name: &CStr) -> Option<T> {
        let mut value = std::mem::MaybeUninit::<T>::zeroed();
        let mut len = std::mem::size_of::<T>();
        // SAFETY: VALUE has LEN bytes of room; NAME is NUL-terminated.
        let ok = unsafe { libc::sysctlbyname(name.as_ptr(), value.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) } == 0;
        // SAFETY: sysctlbyname filled VALUE when it returned 0 with its size.
        (ok && len == std::mem::size_of::<T>()).then(|| unsafe { value.assume_init() })
    }
    let total: u64 = sysctl(c"hw.memsize")?;
    let swap: libc::xsw_usage = sysctl(c"vm.swapusage")?;
    let free_pages: u32 = sysctl(c"vm.page_free_count")?;
    let page: u64 = sysctl::<libc::c_int>(c"hw.pagesize").and_then(|p| u64::try_from(p).ok())?;
    Some([total, u64::from(free_pages) * page, swap.xsu_total, swap.xsu_avail])
}

// Descriptors made with flags Linux sets at creation (pipe2, SOCK_CLOEXEC,
// SOCK_NONBLOCK, accept4); macOS sets them with fcntl after, so a fork on
// another thread in between can inherit one.

/// FD, close-on-exec.
pub(super) fn cloexec(fd: OwnedFd) -> io::Result<OwnedFd> {
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
    Ok(fd)
}

/// A close-on-exec pipe (read end, write end), both ends NONBLOCK when asked.
pub(super) fn pipe_cloexec(nonblock: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    #[cfg(target_os = "linux")]
    {
        use rustix::pipe::PipeFlags;
        Ok(rustix::pipe::pipe_with(if nonblock { PipeFlags::CLOEXEC | PipeFlags::NONBLOCK } else { PipeFlags::CLOEXEC })?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (read, write) = rustix::pipe::pipe()?;
        let (read, write) = (cloexec(read)?, cloexec(write)?);
        if nonblock {
            rustix::fs::fcntl_setfl(&read, rustix::fs::OFlags::NONBLOCK)?;
            rustix::fs::fcntl_setfl(&write, rustix::fs::OFlags::NONBLOCK)?;
        }
        Ok((read, write))
    }
}

/// A close-on-exec socket of FAMILY and KIND, NONBLOCK when asked.
pub(super) fn socket(family: rustix::net::AddressFamily, kind: rustix::net::SocketType, nonblock: bool) -> io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    {
        use rustix::net::SocketFlags;
        let flags = if nonblock { SocketFlags::NONBLOCK | SocketFlags::CLOEXEC } else { SocketFlags::CLOEXEC };
        Ok(rustix::net::socket_with(family, kind, flags, None)?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let fd = cloexec(rustix::net::socket(family, kind, None)?)?;
        if nonblock { rustix::fs::fcntl_setfl(&fd, rustix::fs::OFlags::NONBLOCK)?; }
        Ok(fd)
    }
}

/// A close-on-exec pair of unix sockets of KIND, NONBLOCK when asked.
pub(super) fn socketpair(kind: rustix::net::SocketType, nonblock: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    use rustix::net::AddressFamily;
    #[cfg(target_os = "linux")]
    {
        use rustix::net::SocketFlags;
        let flags = if nonblock { SocketFlags::NONBLOCK | SocketFlags::CLOEXEC } else { SocketFlags::CLOEXEC };
        Ok(rustix::net::socketpair(AddressFamily::UNIX, kind, flags, None)?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (a, b) = rustix::net::socketpair(AddressFamily::UNIX, kind, rustix::net::SocketFlags::empty(), None)?;
        let (a, b) = (cloexec(a)?, cloexec(b)?);
        if nonblock {
            rustix::fs::fcntl_setfl(&a, rustix::fs::OFlags::NONBLOCK)?;
            rustix::fs::fcntl_setfl(&b, rustix::fs::OFlags::NONBLOCK)?;
        }
        Ok((a, b))
    }
}

/// pthread_setname_np(3) on the calling thread (macOS takes no thread argument).
#[cfg(target_os = "macos")]
pub(super) fn set_thread_name(name: &CStr) -> io::Result<()> {
    // UNSAFE(rustix names threads only through Linux's prctl)
    // SAFETY: NAME is NUL-terminated and only read.
    match unsafe { libc::pthread_setname_np(name.as_ptr()) } {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}

/// fork(2): 0 in the child, else its pid. The caller states what the
/// child may run, since it has only the calling thread.
pub(super) fn fork() -> io::Result<i32> {
    // UNSAFE(fork is unsafe in every crate: rustix's kernel_fork is an unsafe fn of its runtime module)
    // SAFETY: fork takes no arguments; each caller (`host::fork_isolate`,
    // `host::fork_threaded`) limits its child to what a one-thread copy of
    // the process may do.
    let pid = unsafe { libc::fork() };
    if pid < 0 { Err(io::Error::last_os_error()) } else { Ok(pid) }
}

/// End this process now with CODE: no destructor, atexit handler or
/// buffered output of it runs. `_exit(2)`, async-signal-safe, so a forked
/// child may call it.
pub(super) fn exit_at_once(code: i32) -> ! {
    signal_hook::low_level::exit(code)
}

// Signals.

/// Install HANDLER for SIGNAL with FLAGS (`SA_RESTART` or 0) and an empty
/// mask. HANDLER may make only async-signal-safe calls.
pub(super) fn catch_signal(signal: i32, handler: extern "C" fn(libc::c_int), flags: libc::c_int) -> io::Result<()> {
    // UNSAFE(installing a handler is unsafe in every crate: rustix's runtime sigaction and signal-hook's low_level::register)
    // SAFETY: an all-zero sigaction is valid, its mask is then emptied, and
    // HANDLER is a plain C function, as sa_sigaction expects without
    // SA_SIGINFO.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler as *const () as usize;
        action.sa_flags = flags;
        libc::sigemptyset(&mut action.sa_mask);
        status(libc::sigaction(signal, &action, std::ptr::null_mut()))
    }
}

/// One byte to FD, a nonblocking pipe end a signal handler holds as a raw
/// number; async-signal-safe, and a full pipe already wakes its reader.
pub(super) fn wake(fd: RawFd) {
    // UNSAFE(rustix's write needs a borrowed descriptor, and borrowing the raw number a signal handler holds is unsafe)
    // SAFETY: write reads one byte of a live array; FD stays open for the
    // process's life or until its owner swaps it out first.
    let _ = unsafe { libc::write(fd, [0u8].as_ptr().cast(), 1) };
}

/// Read FD, a nonblocking pipe end held as a raw number, until empty.
pub(super) fn drain(fd: RawFd) {
    let mut bytes = [0u8; 64];
    // UNSAFE(rustix's read needs a borrowed descriptor, and borrowing a raw number is unsafe)
    // SAFETY: read writes at most the length of the live array it is given.
    while unsafe { libc::read(fd, bytes.as_mut_ptr().cast(), bytes.len()) } > 0 {}
}

/// alarm(2), async-signal-safe: SIGALRM in SECONDS, whose default action
/// ends the process.
pub(super) fn alarm(seconds: u32) {
    // UNSAFE(rustix has no alarm or setitimer)
    // SAFETY: alarm takes an integer and reads no memory.
    unsafe { libc::alarm(seconds) };
}

/// This thread's signal mask, as `block_signals` saved it.
pub(super) struct SignalMask(libc::sigset_t);

/// Block every signal on this thread: the mask before, for `restore_signals`.
pub(super) fn block_signals() -> SignalMask {
    SignalMask(set_signal_mask(None))
}

/// Put back MASK, which `block_signals` saved: a signal that arrived while
/// it was blocked is delivered now.
pub(super) fn restore_signals(mask: &SignalMask) {
    set_signal_mask(Some(&mask.0));
}

/// F with every signal blocked on this thread, the mask put back however F
/// ends.
pub(super) fn with_signals_blocked<T>(f: impl FnOnce() -> T) -> T {
    /// The mask before, put back however F ends.
    struct Restore(libc::sigset_t);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_signal_mask(Some(&self.0));
        }
    }
    let _restore = Restore(set_signal_mask(None));
    f()
}

/// `pthread_sigmask(SIG_SETMASK)` of this thread to MASK, or to every signal
/// when None: the mask before.
fn set_signal_mask(mask: Option<&libc::sigset_t>) -> libc::sigset_t {
    // Zeroed: libc's sigset_t is 128 bytes, of which the kernel's mask that
    // pthread_sigmask writes into OLD is only the first 8.
    let mut all = std::mem::MaybeUninit::<libc::sigset_t>::zeroed();
    let mut old = std::mem::MaybeUninit::<libc::sigset_t>::zeroed();
    // UNSAFE(rustix's sigprocmask is in its runtime module, for C runtimes only, and no crate in the lock fills a sigset_t safely)
    // SAFETY: sigfillset and pthread_sigmask write only the locals they are
    // given, and MASK is a set an earlier call returned. OLD is all zero
    // bytes, a valid sigset_t, before pthread_sigmask writes the old mask
    // into it, so it is initialized whatever the call wrote.
    unsafe {
        let mask = if let Some(mask) = mask {
            std::ptr::from_ref(mask)
        } else {
            libc::sigfillset(all.as_mut_ptr());
            all.as_ptr()
        };
        libc::pthread_sigmask(libc::SIG_SETMASK, mask, old.as_mut_ptr());
        old.assume_init()
    }
}

// Sockets.

/// getaddrinfo for NAME, datagram sockets of FAMILY, numeric only with
/// NUMERIC: its IPv4 and IPv6 addresses in its order, or gai_strerror's
/// reason. std's resolver takes no family or flags.
pub(super) fn lookup_addresses(name: &CStr, family: i32, numeric: bool) -> Result<Vec<std::net::IpAddr>, String> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    // UNSAFE(rustix has no getaddrinfo, and std's resolver takes no family or flags)
    // SAFETY: an all-zero addrinfo is the documented "no hints" value;
    // NAME and HINTS outlive the call; each node of the list getaddrinfo
    // returns holds a sockaddr of its family; the list is freed once.
    unsafe {
        let mut hints: libc::addrinfo = std::mem::zeroed();
        hints.ai_family = family;
        hints.ai_socktype = libc::SOCK_DGRAM;
        if numeric {
            hints.ai_flags = libc::AI_NUMERICHOST;
        }
        let mut res: *mut libc::addrinfo = std::ptr::null_mut();
        let ret = libc::getaddrinfo(name.as_ptr(), std::ptr::null(), &hints, &mut res);
        if ret != 0 {
            return Err(CStr::from_ptr(libc::gai_strerror(ret)).to_string_lossy().into_owned());
        }
        let mut addresses = Vec::new();
        let mut entry = res;
        while let Some(ai) = entry.as_ref() {
            match ai.ai_family {
                libc::AF_INET => {
                    let sin = &*(ai.ai_addr as *const libc::sockaddr_in);
                    addresses.push(IpAddr::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr))));
                }
                libc::AF_INET6 => {
                    let sin6 = &*(ai.ai_addr as *const libc::sockaddr_in6);
                    addresses.push(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)));
                }
                _ => {}
            }
            entry = ai.ai_next;
        }
        libc::freeaddrinfo(res);
        Ok(addresses)
    }
}

/// strerror's text for ERRNO (`emacs_strerror`): glibc's English table.
pub(super) fn error_text(errno: i32) -> String {
    // UNSAFE(no crate gives the C library's text for every number: the errno crate's Display writes its own for one strerror_r lacks)
    // SAFETY: strerror accepts any number and returns a NUL-terminated
    // string, never null on glibc, valid until the next call on this
    // thread; a non-null one is copied at once.
    let text = unsafe {
        let text = libc::strerror(errno);
        (!text.is_null()).then(|| CStr::from_ptr(text).to_string_lossy().into_owned())
    };
    text.unwrap_or_else(|| format!("Unknown error {errno}"))
}

/// strsignal's text for SIGNAL: glibc's English table, None if it has none.
pub(super) fn signal_text(signal: i32) -> Option<String> {
    // UNSAFE(no crate gives the C library's signal text: strsignal is a C call)
    // SAFETY: strsignal accepts any number; a non-null text is NUL-terminated
    // and valid until the next call on this thread, and is copied at once.
    unsafe {
        let text = libc::strsignal(signal);
        (!text.is_null()).then(|| CStr::from_ptr(text).to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwd_keeps_absent_fields_absent() {
        let null = std::ptr::null_mut();
        let entry = libc::passwd { pw_name: null, pw_passwd: null, pw_uid: 0, pw_gid: 0, pw_gecos: c"Full Name".as_ptr().cast_mut(), pw_dir: null, pw_shell: null };
        let entry = passwd_fields(&entry);
        assert_eq!((entry.name, entry.gecos, entry.dir), (None, b"Full Name".to_vec(), None));
    }

    #[test]
    fn passwd_finds_root_and_misses_a_stranger() {
        let root = passwd(Ok(0), 16384).expect("uid 0 has an entry");
        assert_eq!((root.uid, root.name.as_deref()), (0, Some(&b"root"[..])));
        assert_eq!(passwd(Err(c"romacs-no-such-user"), 16384).err(), Some(0));
        assert_eq!(group(Ok(0), 16384), Ok((Some(b"root".to_vec()), 0)));
    }

    #[test]
    fn texts_are_the_c_librarys() {
        assert_eq!(error_text(libc::ENOENT), "No such file or directory");
        assert_eq!(error_text(9999), "Unknown error 9999");
        assert_eq!(signal_text(libc::SIGINT).as_deref(), Some("Interrupt"));
    }

    /// This thread's blocked set, as /proc reports it.
    fn blocked() -> u64 {
        let status = std::fs::read_to_string("/proc/thread-self/status").expect("proc status");
        let mask = status.lines().find_map(|line| line.strip_prefix("SigBlk:")).expect("SigBlk line");
        u64::from_str_radix(mask.trim(), 16).expect("hex mask")
    }

    #[test]
    fn signals_blocked_only_inside() {
        let before = blocked();
        let bit = |signal: i32| 1u64 << (signal - 1);
        let inside = with_signals_blocked(blocked);
        assert_eq!(inside & (bit(libc::SIGINT) | bit(libc::SIGTERM) | bit(libc::SIGALRM)), bit(libc::SIGINT) | bit(libc::SIGTERM) | bit(libc::SIGALRM));
        assert_eq!(blocked(), before);
    }

    /// A fresh directory of this test's own under the temporary directory.
    fn scratch(test: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("romacs-sys-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[test]
    fn temp_file_refuses_a_template_without_its_xs() {
        for template in [&b"/tmp/romacs-XXXXX"[..], b"/tmp/romacs-XXXXXX-", b"/tmp/rom\0acs-XXXXXX"] {
            assert_eq!(temp_file(template).err().and_then(|e| e.raw_os_error()), Some(libc::EINVAL));
        }
    }

    #[test]
    fn temp_file_makes_a_private_close_on_exec_file() {
        use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
        let dir = scratch("temp-new");
        let template = [dir.as_os_str().as_bytes(), b"/f-XXXXXX"].concat();
        let (name, file) = temp_file(&template).expect("temp file");
        assert_eq!(name.len(), template.len());
        assert!(name[name.len() - 6..].iter().all(u8::is_ascii_alphanumeric));
        let meta = std::fs::metadata(std::ffi::OsStr::from_bytes(&name)).expect("made");
        assert_eq!(meta.permissions().mode() & 0o777 & !0o600, 0, "no one but the owner");
        assert!(rustix::io::fcntl_getfd(&file).expect("flags").contains(rustix::io::FdFlags::CLOEXEC));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn temp_file_draws_again_past_a_taken_name() {
        use std::os::unix::ffi::OsStrExt;
        let dir = scratch("temp-taken");
        std::fs::write(dir.join("f-aaaaaa"), "taken").unwrap();
        let template = [dir.as_os_str().as_bytes(), b"/f-XXXXXX"].concat();
        let mut draws = [[0u8; 6], [0u8; 6], [1u8; 6]].into_iter();
        let (name, _) = temp_file_from(&template, || Ok(draws.next().expect("a draw"))).expect("temp file");
        assert!(name.ends_with(b"/f-bbbbbb"), "two draws of the taken name, then a free one");
        assert_eq!(std::fs::read(dir.join("f-aaaaaa")).unwrap(), b"taken", "the taken file untouched");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

//! The controlling terminal: raw mode and the alternate screen on entry,
//! and the terminal as it was on every way out (a return, `kill-emacs`,
//! a panic, SIGTERM or SIGHUP). SIGWINCH and the termination signals
//! reach the input loop through a self-pipe.

use std::io::Write;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::OnceLock;

/// What entering the session writes: the alternate screen, keypad and
/// cursor keys as xterm's application mode leaves off, bracketed paste,
/// focus reports, SGR mouse reports, and the kitty keyboard protocol's
/// disambiguated keys where the terminal has it (others ignore it).
const ENTER: &[u8] = b"\x1b[?1049h\x1b[?2004h\x1b[?1004h\x1b[?1000h\x1b[?1006h\x1b[>1u\x1b[2J";
/// Their undoing, the cursor's shape and visibility given back.
const LEAVE: &[u8] = b"\x1b[<u\x1b[?1006l\x1b[?1000l\x1b[?1004l\x1b[?2004l\x1b[0m\x1b[0 q\x1b[?25h\x1b[?1049l";

/// The terminal's settings before raw mode, for every way out.
static SAVED: OnceLock<libc::termios> = OnceLock::new();
/// Whether the terminal is still ours to give back.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The self-pipe's write end: SIGWINCH writes `w', SIGTERM and SIGHUP `t'.
static WAKE: AtomicI32 = AtomicI32::new(-1);
/// stderr as the process got it, while ours goes to a log.
static STDERR: AtomicI32 = AtomicI32::new(-1);
/// Where stderr went meanwhile.
static LOG: OnceLock<std::path::PathBuf> = OnceLock::new();

pub const STDIN: RawFd = 0;
pub const STDOUT: RawFd = 1;

/// The terminal entered: raw mode, the alternate screen. Value: the read
/// end of the wake pipe.
pub fn enter() -> Result<RawFd, String> {
    if unsafe { libc::isatty(STDIN) } != 1 || unsafe { libc::isatty(STDOUT) } != 1 {
        return Err("standard input and output must be a terminal (or use --batch)".into());
    }
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(STDIN, &mut saved) } != 0 {
        return Err(format!("tcgetattr: {}", std::io::Error::last_os_error()));
    }
    let _ = SAVED.set(saved);
    let mut raw = saved;
    unsafe { libc::cfmakeraw(&mut raw) };
    // Output keeps its newline translation off too; reads return at once.
    raw.c_cc[libc::VMIN] = 0;
    raw.c_cc[libc::VTIME] = 0;
    if unsafe { libc::tcsetattr(STDIN, libc::TCSANOW, &raw) } != 0 {
        return Err(format!("tcsetattr: {}", std::io::Error::last_os_error()));
    }
    ACTIVE.store(true, Ordering::SeqCst);
    let wake = wake_pipe()?;
    install_signals();
    install_panic_hook();
    redirect_stderr();
    write_all(ENTER);
    Ok(wake)
}

/// Give the terminal back as it was: safe in a signal handler (write and
/// tcsetattr only), and once only.
pub fn leave() {
    if !ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    write_all(LEAVE);
    if let Some(saved) = SAVED.get() {
        unsafe { libc::tcsetattr(STDIN, libc::TCSAFLUSH, saved) };
    }
    let stderr = STDERR.swap(-1, Ordering::SeqCst);
    if stderr >= 0 {
        unsafe { libc::dup2(stderr, 2) };
    }
}

/// The log stderr went to, removed when nothing was written there, else
/// named on stderr. Not for a signal handler.
pub fn settle_log() {
    let Some(path) = LOG.get() else { return };
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() == 0 => { let _ = std::fs::remove_file(path); }
        Ok(_) => eprintln!("neomacs: the session's stderr is in {}", path.display()),
        Err(_) => {}
    }
}

/// The terminal's size in columns and rows.
pub fn size() -> (u16, u16) {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(STDOUT, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
        (ws.ws_col, ws.ws_row)
    } else {
        (80, 24)
    }
}

/// Write BYTES to the terminal whole, retrying short writes.
pub fn write_all(mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let n = unsafe { libc::write(STDOUT, bytes.as_ptr().cast(), bytes.len()) };
        if n < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted { continue; }
            return;
        }
        bytes = &bytes[n as usize..];
    }
}

fn wake_pipe() -> Result<RawFd, String> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(format!("pipe: {}", std::io::Error::last_os_error()));
    }
    for fd in fds {
        unsafe {
            libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK);
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    WAKE.store(fds[1], Ordering::SeqCst);
    Ok(fds[0])
}

extern "C" fn on_winch(_: libc::c_int) {
    let fd = WAKE.load(Ordering::Relaxed);
    if fd >= 0 { unsafe { libc::write(fd, b"w".as_ptr().cast(), 1) }; }
}

/// SIGTERM or SIGHUP: the terminal given back, then the process ends as
/// the signal would have ended it. (GNU runs `kill-emacs' first.)
extern "C" fn on_termination(signal: libc::c_int) {
    leave();
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

fn install_signals() {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_winch as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGWINCH, &action, std::ptr::null_mut());
        action.sa_sigaction = on_termination as *const () as usize;
        for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        leave();
        previous(info);
    }));
}

/// Our stderr to a log file while the terminal shows the editor: what
/// Lisp or the layout prints there would land on the screen.
fn redirect_stderr() {
    if unsafe { libc::isatty(2) } != 1 {
        return;
    }
    let path = std::env::temp_dir().join(format!("neomacs-{}.log", std::process::id()));
    let Ok(file) = std::fs::File::create(&path) else { return };
    use std::os::fd::IntoRawFd;
    let saved = unsafe { libc::dup(2) };
    if saved < 0 { return; }
    unsafe { libc::fcntl(saved, libc::F_SETFD, libc::FD_CLOEXEC) };
    let fd = file.into_raw_fd();
    unsafe {
        libc::dup2(fd, 2);
        libc::close(fd);
    }
    STDERR.store(saved, Ordering::SeqCst);
    let _ = LOG.set(path);
    let _ = std::io::stderr().flush();
}

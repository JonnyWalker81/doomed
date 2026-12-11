//! The two threads behind each persistent PTY. The reader drains the master
//! into the ring and the subscriber for as long as the PTY lives, attached
//! or not, so the shell never blocks on a full PTY. The reaper only waits
//! for the child and wakes the reader, which then reads what the child wrote
//! last, delivers the exit after it, and lets the master go, even while a
//! background job still holds the slave.
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};
use std::thread;

use romacs_keeper::spawn::{self, Status};
use romacs_remote_proto::msg::RpcError;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;

use super::{ExitStatus, PERSISTENT_ID_BASE, PersistentPty, PtyMap, lock};

/// Chunks read in one drain before the reader looks at its state again.
const DRAIN_CHUNKS: usize = 64;

/// Start the reader and the reaper of `pty`; `wake` is its wake pipe's
/// read end.
pub(super) fn start(pty: &Arc<PersistentPty>, wake: OwnedFd, map: PtyMap) -> Result<(), RpcError> {
    let id = pty.proc_id - PERSISTENT_ID_BASE;
    let reader = Arc::clone(pty);
    thread::Builder::new()
        .name(format!("romacs-pty-rd-{id}"))
        .spawn(move || pump(&reader, &wake, &map))
        .map_err(|e| RpcError::from_io(&e))?;
    let reaper = Arc::clone(pty);
    thread::Builder::new()
        .name(format!("romacs-pty-reap-{id}"))
        .spawn(move || reap(&reaper))
        .map_err(|e| RpcError::from_io(&e))?;
    Ok(())
}

fn pump(pty: &PersistentPty, wake: &OwnedFd, map: &Mutex<HashMap<u64, Arc<PersistentPty>>>) {
    let mut eof = false;
    loop {
        wait_readable(&pty.master, wake, eof);
        drain_wake(wake);
        // Taken before the drain: all the child wrote before it was reaped
        // is in the master by now, so the drain delivers it ahead of the exit.
        let reaped = lock(&pty.state).reaped;
        if !eof {
            eof = drain_master(pty);
        }
        if let Some(status) = reaped {
            if pty.finish(status) {
                lock(map).remove(&pty.proc_id);
            }
            return;
        }
    }
}

fn wait_readable(master: &OwnedFd, wake: &OwnedFd, eof: bool) {
    let mut fds = vec![PollFd::new(wake, PollFlags::IN)];
    if !eof {
        fds.push(PollFd::new(master, PollFlags::IN));
    }
    let _ = poll(&mut fds, None);
}

fn readable_now(fd: &OwnedFd) -> bool {
    let mut fds = [PollFd::new(fd, PollFlags::IN)];
    matches!(poll(&mut fds, Some(&Timespec { tv_sec: 0, tv_nsec: 0 })), Ok(n) if n > 0)
}

/// Publish what the master holds now, up to `DRAIN_CHUNKS` reads; true
/// once it reports EOF (every slave closed) or fails.
fn drain_master(pty: &PersistentPty) -> bool {
    let mut buf = [0u8; 16_384];
    for _ in 0..DRAIN_CHUNKS {
        if !readable_now(&pty.master) {
            return false;
        }
        match rustix::io::read(&pty.master, &mut buf) {
            Ok(0) => return true,
            Ok(n) => {
                pty.throttle();
                pty.publish(&buf[..n]);
            }
            Err(Errno::INTR | Errno::AGAIN) => {}
            Err(_) => return true,
        }
    }
    false
}

/// Wait a moment for room to write to the master.
pub(super) fn wait_writable(master: &OwnedFd) {
    let mut fds = [PollFd::new(master, PollFlags::OUT)];
    let _ = poll(&mut fds, Some(&Timespec { tv_sec: 0, tv_nsec: 50_000_000 }));
}

fn drain_wake(wake: &OwnedFd) {
    let mut buf = [0u8; 64];
    while matches!(rustix::io::read(wake, &mut buf), Ok(n) if n > 0) {}
}

fn reap(pty: &PersistentPty) {
    let status = wait_for_exit(&pty.pidfd);
    lock(&pty.state).reaped = Some(status);
    pty.wake();
}

fn wait_for_exit(pidfd: &OwnedFd) -> ExitStatus {
    loop {
        match spawn::wait(pidfd) {
            Some(Status::Exited(code)) => return (Some(code), None),
            Some(Status::Signaled(sig)) => return (None, Some(sig)),
            _ => {}
        }
        let mut pfds = [PollFd::new(pidfd, PollFlags::IN)];
        let _ = poll(&mut pfds, None);
    }
}

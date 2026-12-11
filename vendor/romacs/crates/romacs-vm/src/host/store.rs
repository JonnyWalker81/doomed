//! World-store and live-image files and directories, advisory locks,
//! descriptor flags, sealed memfds, and the agent-log gate.
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};

use super::blocking::blocking;
use super::os;
use super::process::euid;
use super::record::gate;

/// A file of a world store, opened for reading: the store's own, never a
/// fact of a build.
// HOST(block): a bare open by path, with no O_NONBLOCK: a FIFO there blocks; a regular file is pure
pub fn open_world_file(path: impl AsRef<Path>) -> io::Result<File> {
    blocking("open", "block", || File::open(path))
}

/// How `open_store_file` opens a world store's file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreOpen {
    /// To read it.
    Read,
    /// To write it: made if missing (CREATE, readable and writable by its
    /// owner only), emptied with TRUNCATE.
    Write { create: bool, truncate: bool },
    /// To make it where none is (O_CREAT|O_EXCL), and write it.
    New,
    /// To append to it (O_APPEND), made if missing: concurrent writers'
    /// lines never overwrite each other.
    Append,
}

/// How a lock is taken on a file or directory: flock(2). A `Try` lock does
/// not wait for a holder.
// CELL(Plain)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flock {
    Shared,
    Exclusive,
    TryShared,
    TryExclusive,
}

/// Take HOW on FD, held until its open file closes: false when a `Try`
/// lock is held elsewhere.
///
/// # Errors
/// What flock(2) reports, but a `Try` lock's `EWOULDBLOCK`.
// HOST(acquisition): a flock others see, held until its file closes; a blocking HOW also waits
// (acquisition first)
pub fn lock(fd: impl AsFd, how: Flock) -> io::Result<bool> {
    use rustix::fs::FlockOperation as Op;
    let operation = match how {
        Flock::Shared => Op::LockShared,
        Flock::Exclusive => Op::LockExclusive,
        Flock::TryShared => Op::NonBlockingLockShared,
        Flock::TryExclusive => Op::NonBlockingLockExclusive,
    };
    match rustix::fs::flock(fd, operation) {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::WOULDBLOCK) if matches!(how, Flock::TryShared | Flock::TryExclusive) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Mark FD close-on-exec, so no child inherits it.
///
/// # Errors
/// What fcntl(2) reports.
// HOST(escape): changes a descriptor's flags: no inverse (the closing rule)
pub fn close_on_exec(fd: impl AsFd) -> io::Result<()> {
    rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC).map_err(io::Error::from)
}

/// FD's O_NONBLOCK cleared (BLOCKING) or set, its other status flags kept.
pub(super) fn set_blocking(fd: BorrowedFd<'_>, blocking: bool) -> io::Result<()> {
    use rustix::fs::OFlags;
    let flags = rustix::fs::fcntl_getfl(fd).map_err(os)?;
    let flags = if blocking { flags.difference(OFlags::NONBLOCK) } else { flags.union(OFlags::NONBLOCK) };
    rustix::fs::fcntl_setfl(fd, flags).map_err(os)
}

/// A world store's file at PATH, opened as HOW: never through a symlink,
/// never blocking on what is no file (a FIFO opens at once, and is then
/// refused), and only when it is a regular file; truncated only then. The
/// store's own, never a fact of a build.
// HOST(acquisition): opens a world store file as HOW, which may create it
pub fn open_store_file(path: impl AsRef<Path>, how: StoreOpen) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).mode(0o600);
    match how {
        StoreOpen::Read => { options.read(true); }
        StoreOpen::Write { create, .. } => { options.write(true).create(create); }
        StoreOpen::New => { options.write(true).create_new(true); }
        StoreOpen::Append => { options.append(true).create(true); }
    }
    let file = options.open(path.as_ref())?;
    regular_and_blocking(file, path.as_ref().display(), how)
}

/// Make the world store directory DIR private to its user again (0700),
/// when it is the user's and others may read it: store maintenance, as
/// opening it is, no effect of a build's recipe.
// HOST(escape): changes a file's metadata others see
pub fn make_store_private(dir: &OwnedFd) -> io::Result<()> {
    rustix::fs::fchmod(dir, rustix::fs::Mode::from_raw_mode(0o700)).map_err(os)
}

/// A world store's directory at PATH, or live images', opened, and with
/// CREATE made with every missing directory on the way, each 0700
/// whatever the umask. The walk starts at `/` and opens one component at a
/// time relative to the last (openat, O_DIRECTORY|O_NOFOLLOW), making a
/// missing one there (mkdirat, then fchmod): nothing is resolved again by
/// path, and no symlink is followed, not even as HOME. Each directory from `/` down
/// must be owned by this user or root, and writable by no one else unless
/// sticky, or another user could swap what lies below it.
// HOST(acquisition): makes a file or directory name
pub fn open_store_dir(path: &Path, create: bool) -> io::Result<OwnedFd> {
    use rustix::fs::{Mode, OFlags};
    use std::os::unix::ffi::OsStrExt;
    let fail = |why: String| io::Error::new(io::ErrorKind::PermissionDenied, why);
    if !path.is_absolute() {
        return Err(fail(format!("{} is not absolute", path.display())));
    }
    let root = PathBuf::from("/");
    let flags = OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut dir = rustix::fs::open("/", flags, Mode::empty()).map_err(os)?;
    let unshared = |dir: &OwnedFd, walked: &Path| -> io::Result<()> {
        let stat = rustix::fs::fstat(dir).map_err(os)?;
        if stat.st_uid != euid() && stat.st_uid != 0 {
            return Err(fail(format!("{} is owned by another user", walked.display())));
        }
        if stat.st_mode & (libc::S_IWGRP | libc::S_IWOTH) != 0 && stat.st_mode & libc::S_ISVTX == 0 {
            return Err(fail(format!("{} is writable by others and not sticky", walked.display())));
        }
        Ok(())
    };
    unshared(&dir, &root)?;
    let mut walked = root.clone();
    for component in path.strip_prefix(&root).map_err(io::Error::other)?.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(fail(format!("{} has a component that is no name", path.display())));
        };
        walked.push(name);
        let name = std::ffi::CString::new(name.as_bytes()).map_err(io::Error::other)?;
        let mut made = false;
        let mut next = rustix::fs::openat(&dir, &*name, flags, Mode::empty());
        if create && matches!(next, Err(rustix::io::Errno::NOENT)) {
            gate(|| format!("make directory {}", walked.display()))?;
            made = rustix::fs::mkdirat(&dir, &*name, Mode::from_raw_mode(0o700)).is_ok();
            next = rustix::fs::openat(&dir, &*name, flags, Mode::empty());
        }
        let next = next.map_err(|error| if matches!(error, rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) {
            fail(format!("{} is no directory of its own (a symlink?)", walked.display()))
        } else { os(error) })?;
        if made {
            rustix::fs::fchmod(&next, Mode::from_raw_mode(0o700)).map_err(os)?;
        }
        unshared(&next, &walked)?;
        dir = next;
    }
    Ok(dir)
}

/// Whether the directory DIR holds nothing.
// HOST(pure): reads a world store's regular file or directory, never blocking on what is no file
pub fn store_dir_is_empty(dir: BorrowedFd<'_>) -> io::Result<bool> {
    // A copy shares DIR's offset, as the stream fdopendir made of one did.
    #[cfg(target_os = "linux")]
    {
        let copy = rustix::io::fcntl_dupfd_cloexec(dir, 0).map_err(os)?;
        let mut buffer = Vec::with_capacity(8192);
        let mut entries = rustix::fs::RawDir::new(&copy, buffer.spare_capacity_mut());
        while let Some(Ok(entry)) = entries.next() {
            let name = entry.file_name().to_bytes();
            if name != b"." && name != b".." {
                return Ok(false);
            }
        }
        Ok(true)
    }
    // No getdents64 on macOS: readdir over DIR, reopened from its start.
    #[cfg(not(target_os = "linux"))]
    {
        let entries = rustix::fs::Dir::read_from(dir).map_err(os)?;
        for entry in entries {
            let entry = entry.map_err(os)?;
            let name = entry.file_name().to_bytes();
            if name != b"." && name != b".." {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// `open_store_file` for NAME in the directory DIR: opened relative to it
/// (openat), so nothing above is resolved again.
// HOST(acquisition): opens a world store file as HOW, which may create it
pub fn open_store_file_at(dir: BorrowedFd<'_>, name: &str, how: StoreOpen) -> io::Result<File> {
    use rustix::fs::OFlags;
    let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | match how {
        StoreOpen::Read => OFlags::RDONLY,
        StoreOpen::Write { create: true, .. } => OFlags::WRONLY | OFlags::CREATE,
        StoreOpen::Write { create: false, .. } => OFlags::WRONLY,
        StoreOpen::New => OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
        StoreOpen::Append => OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND,
    };
    let cname = std::ffi::CString::new(name).map_err(io::Error::other)?;
    let file = File::from(rustix::fs::openat(dir, &*cname, flags, rustix::fs::Mode::from_raw_mode(0o600)).map_err(os)?);
    regular_and_blocking(file, name, how)
}

/// FILE, once it is a regular file, with O_NONBLOCK cleared and, for a
/// truncating write, emptied.
fn regular_and_blocking(file: File, name: impl std::fmt::Display, how: StoreOpen) -> io::Result<File> {
    if !file.metadata()?.file_type().is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{name} is not a regular file")));
    }
    set_blocking(file.as_fd(), true)?;
    if let StoreOpen::Write { truncate: true, .. } = how {
        file.set_len(0)?;
    }
    Ok(file)
}

/// A world store's regular file at PATH, read whole (`open_store_file`).
// HOST(pure): reads a world store's regular file or directory, never blocking on what is no file
pub fn read_store_file(path: impl AsRef<Path>) -> io::Result<String> {
    use std::io::Read;
    let mut text = String::new();
    open_store_file(path, StoreOpen::Read)?.read_to_string(&mut text)?;
    Ok(text)
}

/// Write BYTES as the world store's regular file at PATH, made or
/// emptied first (`open_store_file`).
// HOST(acquisition): writes a whole file, creating it when absent (`write-region` to a new file)
pub fn write_store_file(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    use std::io::Write;
    open_store_file(path, StoreOpen::Write { create: true, truncate: true })?.write_all(bytes.as_ref())
}

/// A memfd holding BYTES, sealed against writing, shrinking and growing
/// once written: the backing of a large frozen region (`frozen.rs`), which
/// another process may map or read knowing the bytes cannot change.
/// Private until sent; a build refuses it.
// HOST(acquisition, internal): a private memfd, which leaves the process only through a frame's send
#[cfg(target_os = "linux")]
pub fn sealed_memfd(bytes: &[u8]) -> io::Result<File> {
    use rustix::fs::MemfdFlags;
    use std::io::Write;
    gate(|| "memfd".into())?;
    let mut file = File::from(rustix::fs::memfd_create(c"romacs-frozen", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING).map_err(os)?);
    file.write_all(bytes)?;
    rustix::fs::fcntl_add_seals(&file, SEALS).map_err(os)?;
    Ok(file)
}

/// macOS has no memfd or write seal: frozen regions stay inline there
/// (`frozen::Backing::new`), and a sealed descriptor is never made.
#[cfg(not(target_os = "linux"))]
pub fn sealed_memfd(_bytes: &[u8]) -> io::Result<File> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "sealed memfds are Linux-only"))
}

#[cfg(target_os = "linux")]
const SEALS: rustix::fs::SealFlags = rustix::fs::SealFlags::WRITE.union(rustix::fs::SealFlags::SHRINK).union(rustix::fs::SealFlags::GROW);

/// FILE's bytes, when `sealed_memfd`'s seals are on it; a descriptor another
/// process sent is refused otherwise, since its bytes could change under
/// the reader.
// HOST(pure): reads a world store's regular file or directory, never blocking on what is no file
#[cfg(not(target_os = "linux"))]
pub fn read_sealed(_file: &File) -> io::Result<Vec<u8>> {
    Err(io::Error::new(io::ErrorKind::PermissionDenied, "frozen region descriptor is not sealed: seals are Linux-only"))
}

#[cfg(target_os = "linux")]
pub fn read_sealed(file: &File) -> io::Result<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    if !rustix::fs::fcntl_get_seals(file).is_ok_and(|seals| seals.contains(SEALS)) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "frozen region descriptor is not sealed"));
    }
    let len = usize::try_from(file.metadata()?.len()).map_err(|_| io::Error::other("frozen region too large"))?;
    let mut bytes = vec![0; len];
    file.read_exact_at(&mut bytes, 0)?;
    Ok(bytes)
}

/// Whether harness logs may be read (`prim/leaf/agent_log.rs`):
/// `crate::agent_log` opens and reads them itself, a page at a time,
/// an effect a build does not perform.
///
/// # Errors
///
/// `PermissionDenied` in a world build.
// HOST(acquisition): stands for the crate's opens of harness logs: descriptors made
pub fn agent_log_gate() -> io::Result<()> {
    gate(|| "agent log".into())
}

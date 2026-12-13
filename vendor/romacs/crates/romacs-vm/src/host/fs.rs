//! Filesystem queries, reads (`Input`), directory listings (`ReadDir`),
//! file write effects, and Linux inotify watches.
use serde_json::{Value as Json, json};
use std::ffi::{CStr, OsStr, OsString};
use std::fs::{File, FileType, Metadata, OpenOptions};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::blocking::blocking;
use super::record::{
    Fact, building, capturing, encoded, errno, file_read, gate, keyed_path, p_read, path_json, probed, record, reseed_reads, stat_json, wrote,
};
use super::{bytes, os, sys};

// Reads and probes.

// HOST(block): reads by path: a FIFO, socket or device can block
pub fn read_file(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    read_path(path.as_ref())
}

/// `read_file` past its count: for a host function that counts its own.
pub(super) fn read_path(path: &Path) -> io::Result<Vec<u8>> {
    credential_in_build(path)?;
    let result = crate::host_calls::counted("read-file", || blocking("read-file", "block", || std::fs::read(path)));
    if building() {
        file_read(path, &result);
    }
    result
}

// HOST(block): reads by path: a FIFO, socket or device can block
pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    credential_in_build(path.as_ref())?;
    let result = crate::host_calls::counted("read-file", || blocking("read-file", "block", || std::fs::read_to_string(&path)));
    if building() {
        file_read(path.as_ref(), &result);
    }
    result
}

/// The boolean path probes of `std::path::Path`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    Exists,
    IsFile,
    IsDir,
}

// HOST(pure): a stat, a listing or a path query
pub fn probe(kind: Probe, path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    let observed = crate::host_calls::counted("probe", || match kind {
        Probe::Exists => path.exists(),
        Probe::IsFile => path.is_file(),
        Probe::IsDir => path.is_dir(),
    });
    if building() {
        probed(&format!("{kind:?}"), path, json!(observed));
    }
    observed
}

// HOST(pure): a stat
pub fn metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    let result = crate::host_calls::counted("stat", || std::fs::metadata(&path));
    if building() {
        probed("stat", path.as_ref(), stat_json(&result, false));
    }
    result
}

/// [`metadata`] for a caller that shows Lisp a directory's size and
/// modification time (`file-newer-than-file-p').
// HOST(pure): a stat
pub fn metadata_timed(path: impl AsRef<Path>) -> io::Result<Metadata> {
    let result = crate::host_calls::counted("stat", || std::fs::metadata(&path));
    if building() {
        probed("stat-timed", path.as_ref(), stat_json(&result, true));
    }
    result
}

/// Whether DIR names the directory this process runs in (`.`), by device
/// and inode, as GNU's emacs_wd asks it of PWD. The working directory is a
/// per-process fact, pinned in a world build ([`super::current_dir`]), and so is
/// this answer: every process asks it again (`startup_directory`), and
/// nothing of either stat is recorded, as a copy or restore of the store
/// gives the builder's pinned directory another device and inode.
// HOST(pure): stats DIR and the working directory
pub fn names_working_directory(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let stat = |path: &Path| {
        crate::host_calls::counted("stat", || std::fs::metadata(path))
    };
    matches!((stat(dir), stat(Path::new("."))), (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino())
}

// HOST(pure): a stat
pub fn symlink_metadata(path: impl AsRef<Path>) -> io::Result<Metadata> {
    let result = crate::host_calls::counted("lstat", || std::fs::symlink_metadata(&path));
    if building() {
        probed("lstat", path.as_ref(), stat_json(&result, false));
    }
    result
}

/// [`symlink_metadata`] for a caller that shows Lisp a directory's size
/// and modification time (`file-attributes').
// HOST(pure): a stat
pub fn symlink_metadata_timed(path: impl AsRef<Path>) -> io::Result<Metadata> {
    let result = crate::host_calls::counted("lstat", || std::fs::symlink_metadata(&path));
    if building() {
        probed("lstat-timed", path.as_ref(), stat_json(&result, true));
    }
    result
}

/// fstat on an output file this module opened.
// HOST(pure): an fstat
pub fn file_metadata(file: &File) -> io::Result<Metadata> {
    crate::host_calls::counted("fstat", || file.metadata())
}

/// A file opened for reading. Its reads and queries go through this module,
/// so a recorder sees the bytes a caller consumes and each error; the
/// descriptor never leaves it. In build mode it keeps its path, and opening
/// a regular file reads its whole content from the descriptor once: that is
/// what the trace records and what every later read is served from.
pub struct Input(File, Option<PathBuf>, Option<Captured>);

/// A regular file's content as opening read it, or the errno that read
/// failed with, and the read position.
struct Captured {
    content: Result<Vec<u8>, i32>,
    at: usize,
}

impl Captured {
    /// At most LIMIT bytes from AT, moving AT past them.
    fn take(&mut self, limit: usize) -> io::Result<&[u8]> {
        let content = self.content.as_deref().map_err(|&errno| io::Error::from_raw_os_error(errno))?;
        let from = self.at.min(content.len());
        self.at = from + limit.min(content.len() - from);
        Ok(&content[from..self.at])
    }
}

/// open(2) of PATH for reading, with FLAGS (`O_NONBLOCK`, `O_NOFOLLOW` …).
// HOST(block): opens by path, nonblocking only when FLAGS asks: a FIFO's open can block; a regular
// file is pure
pub fn open_input(path: impl AsRef<Path>, flags: i32) -> io::Result<Input> {
    use std::os::unix::fs::OpenOptionsExt;
    credential_in_build(path.as_ref())?;
    let result = crate::host_calls::counted("open", || blocking("open", "block", || OpenOptions::new().read(true).custom_flags(flags).open(&path)));
    if !building() {
        return result.map(|file| Input(file, None, None));
    }
    let path = path.as_ref();
    match result {
        // Only a regular file's content is a fact; a FIFO's read would block.
        Ok(file) if file.metadata().is_ok_and(|m| !m.is_file()) => {
            probed("open", path, json!("special"));
            Ok(Input(file, Some(path.to_owned()), None))
        }
        Ok(file) => {
            let mut content = Vec::new();
            let read = io::Read::read_to_end(&mut &file, &mut content).map(|_| content);
            file_read(path, &read);
            let content = read.map_err(|e| e.raw_os_error().unwrap_or(libc::EIO));
            Ok(Input(file, Some(path.to_owned()), Some(Captured { content, at: 0 })))
        }
        Err(e) => {
            if reseed_reads("user-file") {
                return Err(e);
            }
            if keyed_path(path, "read") {
                record("file-read", json!({"path": path_json(path), "result": errno(&e)}));
            }
            Err(e)
        }
    }
}

/// Whether PATH names a credential store, read only for its secrets: an
/// authinfo or netrc file (auth-source's defaults and their variants, a
/// `.gpg' one too), a file in a password-store tree, or in a GnuPG home.
fn credential_path(path: &Path) -> bool {
    let name = path.file_name().map_or(&b""[..], OsStr::as_bytes);
    let bare = name.strip_prefix(b".").or_else(|| name.strip_prefix(b"_")).unwrap_or(name);
    let file = [&b"authinfo"[..], b"netrc"].iter()
        .any(|stem| bare.strip_prefix(*stem).is_some_and(|rest| rest.is_empty() || rest[0] == b'.'));
    let tree = path.components().any(|c| matches!(c.as_os_str().as_bytes(), b".password-store" | b"password-store" | b".gnupg"));
    // The GnuPG home a credential read is under: no Lisp value depends on it.
    let gnupg = std::env::var_os("GNUPGHOME").is_some_and(|home| !home.is_empty() && path.starts_with(home));
    file || tree || gnupg
}

/// A build reads no credential file: it fails with EPERM, as an effect
/// does, so no secret reaches a builder's heap, log or manifest. Ok outside
/// a build or for any other file.
fn credential_in_build(path: &Path) -> io::Result<()> {
    if !capturing() || !credential_path(path) {
        return Ok(());
    }
    record("secret-read", json!({"path": path_json(path)}));
    Err(io::Error::from_raw_os_error(libc::EPERM))
}

/// The kernel's random source, `/dev/urandom`.
// HOST(pure): opens /dev/urandom, which never blocks
pub fn random_source() -> io::Result<Input> {
    if building() {
        p_read(Fact::Seed, "random source".into());
    }
    File::open("/dev/urandom").map(|file| Input(file, None, None))
}

impl Input {
    /// fstat.
    // HOST(pure): an fstat
    pub fn stat(&self) -> io::Result<Metadata> {
        let result = crate::host_calls::counted("fstat", || self.0.metadata());
        if let Some(path) = &self.1 {
            probed("fstat", path, stat_json(&result, true));
        }
        result
    }

    /// At most LIMIT bytes from OFFSET: a seek, then reads until LIMIT or the
    /// end. An error from either discards what was read.
    // HOST(block): reads what open_input opened: blocks on a FIFO, socket or device, pure on a regular file
    pub fn read_range(&mut self, offset: u64, limit: u64) -> io::Result<Vec<u8>> {
        let read = blocking("read-range", "block", || self.live_read_range(offset, limit));
        crate::host_calls::count("read-range");
        read
    }

    fn live_read_range(&mut self, offset: u64, limit: u64) -> io::Result<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        if let Some(captured) = &mut self.2 {
            captured.at = usize::try_from(offset).unwrap_or(usize::MAX);
            return captured.take(usize::try_from(limit).unwrap_or(usize::MAX)).map(<[u8]>::to_vec);
        }
        self.0.seek(SeekFrom::Start(offset))?;
        // Sized for the file: growing by doubling copies it and faults its
        // pages in again.
        let size = self.0.metadata().map_or(0, |m| m.len()).saturating_sub(offset).min(limit);
        let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
        (&mut self.0).take(limit).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// At most LIMIT bytes from OFFSET, read directly into CHUNK_BYTES-sized
    /// buffers so the buffer store can take them without copying.
    // HOST(block): reads what open_input opened: blocks on a FIFO, socket or device, pure on a regular file
    pub fn read_range_chunks(&mut self, offset: u64, limit: u64, chunk_bytes: usize) -> io::Result<Vec<Vec<u8>>> {
        let read = blocking("read-range", "block", || self.live_read_range_chunks(offset, limit, chunk_bytes));
        crate::host_calls::count("read-range");
        read
    }

    fn live_read_range_chunks(&mut self, offset: u64, limit: u64, chunk_bytes: usize) -> io::Result<Vec<Vec<u8>>> {
        use std::io::{Seek, SeekFrom};
        let step = chunk_bytes.max(1);
        if let Some(captured) = &mut self.2 {
            captured.at = usize::try_from(offset).unwrap_or(usize::MAX);
            return Ok(captured.take(usize::try_from(limit).unwrap_or(usize::MAX))?.chunks(step).map(<[u8]>::to_vec).collect());
        }
        self.0.seek(SeekFrom::Start(offset))?;
        let size_left = self.0.metadata().map_or(0, |m| m.len()).saturating_sub(offset).min(limit);
        crate::prim::prims::fileio_stream::read_chunks_exact(&mut self.0, size_left, limit, step)
    }

    /// One read into BUFFER: the count, 0 at the end.
    // HOST(block): reads what open_input opened: blocks on a FIFO, socket or device, pure on a regular file
    pub fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = blocking("read", "block", || self.live_read(buffer));
        crate::host_calls::count("read");
        read
    }

    fn live_read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let Some(captured) = &mut self.2 else { return io::Read::read(&mut self.0, buffer) };
        let bytes = captured.take(buffer.len())?;
        buffer[..bytes.len()].copy_from_slice(bytes);
        Ok(bytes.len())
    }

    // HOST(block): reads what open_input opened: blocks on a FIFO, socket or device, pure on a regular file
    pub fn read_exact(&mut self, buffer: &mut [u8]) -> io::Result<()> {
        let read = blocking("read-exact", "block", || self.live_read_exact(buffer));
        crate::host_calls::count("read-exact");
        read
    }

    fn live_read_exact(&mut self, buffer: &mut [u8]) -> io::Result<()> {
        let Some(captured) = &mut self.2 else { return io::Read::read_exact(&mut self.0, buffer) };
        let bytes = captured.take(buffer.len())?;
        if bytes.len() < buffer.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buffer.copy_from_slice(bytes);
        Ok(())
    }

    /// Whether the file carries an extended (POSIX or NFSv4) ACL.
    // HOST(pure): a stat, a listing or a path query
    pub fn has_acl(&self) -> bool {
        crate::host_calls::counted("has-acl", || [c"system.posix_acl_access", c"system.nfs4_acl"].iter().any(|attribute| {
            rustix::fs::fgetxattr(&self.0, *attribute, &mut [0u8; 0][..]).is_ok()
        }))
    }

    /// close(2), with its error.
    // HOST(escape): closes a descriptor, with no inverse (the closing rule); a regular file's read
    // end refines to pure
    pub fn close(self) -> io::Result<()> {
        sys::close_owned(self.0.into())
    }
}

/// A file a child process reads as its standard input: this process reads
/// none of it.
// HOST(acquisition): opens a file a child reads as its standard input: a descriptor made
pub fn open_child_input(path: impl AsRef<Path>) -> io::Result<OwnedFd> {
    gate(|| format!("child input {}", bytes(path.as_ref())))?;
    File::open(path).map(OwnedFd::from)
}

// HOST(pure): a stat, a listing or a path query
pub fn read_link(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let result = crate::host_calls::counted("readlink", || std::fs::read_link(&path));
    if building() {
        let observed = match &result { Ok(target) => path_json(target), Err(e) => errno(e) };
        probed("readlink", path.as_ref(), observed);
    }
    result
}

/// The entries of PATH, as the host yields them. In build mode the listing
/// records the names in enumeration order and how it ended (§6.3 DirList).
// HOST(pure): a stat, a listing or a path query
pub fn read_dir(path: impl AsRef<Path>) -> io::Result<ReadDir> {
    let result = crate::host_calls::counted("opendir", || std::fs::read_dir(&path));
    if !building() {
        return result.map(|entries| ReadDir(entries, None));
    }
    let path = path.as_ref();
    match result {
        Ok(entries) if keyed_path(path, "listing") => Ok(ReadDir(entries, Some(Listing { path: path_json(path), names: Vec::new(), end: None, matching: None }))),
        Ok(entries) => Ok(ReadDir(entries, None)),
        Err(e) => {
            if keyed_path(path, "listing") {
                record("dir-list", json!({"path": path_json(path), "open": errno(&e)}));
            }
            Err(e)
        }
    }
}

/// A directory listing whose entries answer their queries here.
pub struct ReadDir(std::fs::ReadDir, Option<Listing>);

/// A listing as far as it was read: `end` is None while it may continue.
struct Listing {
    path: Json,
    names: Vec<Json>,
    end: Option<Json>,
    /// The regexp its reader kept only the matching names of, and whether
    /// it sorted them (`ReadDir::matching`).
    matching: Option<(Json, bool)>,
}

impl ReadDir {
    /// This listing's reader keeps only the names PATTERN, an Emacs regexp
    /// in internal bytes, matches case-sensitively, sorted when SORTED
    /// (`directory-files' with MATCH): its record says so, and a launch asks
    /// whether those names are the same, not the whole listing
    /// (`record::same_fact`). A pattern the launcher cannot match as the
    /// reader did (not ASCII, or asking a syntax table) leaves the whole
    /// listing keyed.
    pub fn matching(mut self, pattern: &[u8], sorted: bool) -> Self {
        if let Some(listing) = self.1.as_mut() && super::record::listing_pattern(pattern).is_some() {
            listing.matching = Some((encoded(pattern), sorted));
        }
        self
    }
}

impl Iterator for ReadDir {
    type Item = io::Result<DirEntry>;
    // HOST(pure): a stat, a listing or a path query
    fn next(&mut self) -> Option<Self::Item> {
        let next = crate::host_calls::counted("readdir", || self.0.next());
        if let Some(listing) = self.1.as_mut().filter(|l| l.end.is_none()) {
            match &next {
                Some(Ok(entry)) => listing.names.push(encoded(entry.file_name().as_bytes())),
                Some(Err(e)) => listing.end = Some(errno(e)),
                None => listing.end = Some(json!("end")),
            }
        }
        next.map(|entry| entry.map(|entry| DirEntry(entry, self.1.is_some())))
    }
}

impl Drop for ReadDir {
    // HOST(escape): ends a directory stream, which std's own drop closes: no inverse (the closing rule)
    fn drop(&mut self) {
        if let Some(listing) = self.1.take() {
            let terminal = listing.end.unwrap_or_else(|| json!("stopped"));
            let mut fact = json!({"path": listing.path, "open": "ok", "names": listing.names, "terminal": terminal});
            if let Some((pattern, sorted)) = listing.matching {
                fact["match"] = pattern;
                fact["sorted"] = json!(sorted);
            }
            record("dir-list", fact);
        }
    }
}

/// An entry of a listing; it records its type query when its listing does.
pub struct DirEntry(std::fs::DirEntry, bool);

impl DirEntry {
    // HOST(pure): a stat, a listing or a path query
    pub fn file_name(&self) -> OsString {
        self.0.file_name()
    }

    // HOST(pure): a stat, a listing or a path query
    pub fn path(&self) -> PathBuf {
        self.0.path()
    }

    /// The type the listing gave, else an lstat's.
    // HOST(pure): a stat, a listing or a path query
    pub fn file_type(&self) -> io::Result<FileType> {
        let result = crate::host_calls::counted("entry-type", || self.0.file_type());
        if self.1 {
            probed("entry-type", &self.0.path(), entry_type_json(&result));
        }
        result
    }
}

/// The type of the entry PATH names, not following a symlink: an lstat
/// whose record is only the type, so the entry's times and size are not
/// keyed facts.
// HOST(pure): a stat, a listing or a path query
pub fn entry_type(path: &Path) -> io::Result<FileType> {
    let result = crate::host_calls::counted("entry-type", || std::fs::symlink_metadata(path).map(|m| m.file_type()));
    if building() {
        probed("entry-type", path, entry_type_json(&result));
    }
    result
}

fn entry_type_json(result: &io::Result<FileType>) -> Json {
    match result {
        Ok(t) => json!(if t.is_dir() { "dir" } else if t.is_file() { "file" } else if t.is_symlink() { "symlink" } else { "other" }),
        Err(e) => errno(e),
    }
}

// HOST(pure): a stat, a listing or a path query
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let result = crate::host_calls::counted("canonicalize", || std::fs::canonicalize(&path));
    if building() {
        let observed = match &result { Ok(p) => path_json(p), Err(e) => errno(e) };
        if keyed_path(path.as_ref(), "canonicalize") {
            record("canon", json!({"path": path_json(path.as_ref()), "result": observed}));
        }
    }
    result
}

/// PATH made absolute against the working directory, lexically. A relative
/// PATH reads the working directory, a P fact.
// HOST(pure): a stat, a listing or a path query
pub fn absolute(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    if building() && path.as_ref().is_relative() {
        p_read(Fact::CurrentDir, format!("working directory, for {}", bytes(path.as_ref())));
    }
    crate::host_calls::counted("absolute", || std::path::absolute(&path))
}

/// Whose ids an access check uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ids {
    Effective,
    Real,
}

/// faccessat: whether IDS may access PATH in MODE.
// HOST(pure): a stat, a listing or a path query
pub fn access(path: &CStr, mode: i32, ids: Ids) -> io::Result<()> {
    let flags = match ids { Ids::Effective => rustix::fs::AtFlags::EACCESS, Ids::Real => rustix::fs::AtFlags::empty() };
    let access = || rustix::fs::accessat(rustix::fs::CWD, path, rustix::fs::Access::from_bits_retain(mode as _), flags).map_err(os);
    let result = crate::host_calls::counted("access", access);
    if building() {
        let observed = match &result { Ok(()) => json!("ok"), Err(e) => errno(e) };
        probed(&format!("access {mode} {ids:?}"), Path::new(OsStr::from_bytes(path.to_bytes())), observed);
    }
    result
}

/// A filesystem's size and free space (statvfs(3)), in fragments of
/// `fragment` bytes. `available` is the kernel's word as is: GNU reads it
/// signed, so a filesystem reporting a negative count reports one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FsUsage {
    pub block: u64,
    pub fragment: u64,
    pub blocks: u64,
    pub free: u64,
    pub available: u64,
}

// HOST(pure): a stat, a listing or a path query
pub fn statvfs(path: &CStr) -> io::Result<FsUsage> {
    let result = crate::host_calls::counted("statvfs", || {
        rustix::fs::statvfs(path).map_err(os)
            .map(|u| FsUsage { block: u.f_bsize, fragment: u.f_frsize, blocks: u.f_blocks, free: u.f_bfree, available: u.f_bavail })
    });
    if building() {
        let observed = match &result {
            Ok(u) => json!([u.block, u.blocks, u.free, u.available]),
            Err(e) => errno(e),
        };
        probed("statvfs", Path::new(OsStr::from_bytes(path.to_bytes())), observed);
    }
    result
}

/// The type of the filesystem holding PATH: statfs's `f_type`, a magic
/// number of linux/magic.h. A keyed probe.
// HOST(pure): a stat, a listing or a path query
pub fn filesystem_type(path: &Path) -> io::Result<u32> {
    // f_type is a signed word; the magic numbers are 32 bits.
    let result = crate::host_calls::counted("fs-type", || path_c_string(path).and_then(|name| rustix::fs::statfs(&*name).map_err(os).map(|s| s.f_type as u32)));
    if building() {
        probed("fs-type", path, result.as_ref().map_or_else(errno, |t| json!(t)));
    }
    result
}

/// The inode flags of DIRECTORY, opened without following a symlink
/// (FS_IOC_GETFLAGS, linux/fs.h). A keyed probe.
// HOST(pure): a stat, a listing or a path query
pub fn directory_flags(directory: &Path) -> io::Result<u32> {
    let result = crate::host_calls::counted("dir-flags", || read_directory_flags(directory));
    if building() {
        probed("dir-flags", directory, result.as_ref().map_or_else(errno, |f| json!(f)));
    }
    result
}

/// The POSIX access ACL of the file PATH names, following a symlink: its
/// `system.posix_acl_access' attribute, or None when it has none (its
/// mode bits are then its ACL). A keyed probe.
// HOST(pure): a stat, a listing or a path query
pub fn posix_acl(path: &Path) -> io::Result<Option<Vec<u8>>> {
    const NAME: &CStr = c"system.posix_acl_access";
    let result = (|| {
        let name = path_c_string(path)?;
        loop {
            let size = match rustix::fs::getxattr(&*name, NAME, &mut [0u8; 0][..]) {
                Ok(size) => size,
                Err(rustix::io::Errno::NODATA) => return Ok(None),
                Err(error) => return Err(os(error)),
            };
            let mut value = vec![0u8; size];
            match rustix::fs::getxattr(&*name, NAME, &mut value[..]) {
                Ok(read) => { value.truncate(read); return Ok(Some(value)); }
                // The attribute grew between the two calls: ask its size again.
                Err(rustix::io::Errno::RANGE) => {}
                Err(error) => return Err(os(error)),
            }
        }
    })();
    if building() {
        let observed = match &result { Ok(Some(value)) => encoded(value), Ok(None) => json!(null), Err(e) => errno(e) };
        probed("acl", path, observed);
    }
    crate::host_calls::counted("acl", || result)
}

fn read_directory_flags(directory: &Path) -> io::Result<u32> {
    use rustix::fs::OFlags;
    let name = path_c_string(directory)?;
    let fd = rustix::fs::open(&*name, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, rustix::fs::Mode::empty()).map_err(os)?;
    #[cfg(target_os = "linux")]
    { rustix::fs::ioctl_getflags(&fd).map(|flags| flags.bits()).map_err(os) }
    #[cfg(not(target_os = "linux"))]
    { drop(fd); Err(io::Error::new(io::ErrorKind::Unsupported, "inode flags (FS_IOC_GETFLAGS) are Linux-only")) }
}

/// Whether the volume DIRECTORY is on tells letter cases apart
/// (pathconf _PC_CASE_SENSITIVE). A keyed probe.
// HOST(pure): a stat, a listing or a path query
#[cfg(target_os = "macos")]
pub fn case_sensitive(directory: &Path) -> io::Result<bool> {
    let result = crate::host_calls::counted("case-sensitive", || path_c_string(directory).and_then(|name| sys::case_sensitive(&name)));
    if building() {
        probed("case-sensitive", directory, result.as_ref().map_or_else(errno, |f| json!(f)));
    }
    result
}

fn path_c_string(path: &Path) -> io::Result<std::ffi::CString> {
    std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

/// Set the POSIX access ACL of the file PATH names to VALUE, in its
/// `system.posix_acl_access' form.
// HOST(escape): changes a file's metadata others see
pub fn set_posix_acl(path: &Path, value: &[u8]) -> io::Result<()> {
    gate(|| format!("set ACL of {}", bytes(path)))?;
    let name = path_c_string(path)?;
    crate::host_calls::counted("set-acl", || rustix::fs::setxattr(&*name, c"system.posix_acl_access", value, rustix::fs::XattrFlags::empty()).map_err(os))
}

/// sync(2): every pending disk update, the whole system's.
// HOST(escape): forces disk writes (sync, fsync): a host write with no inverse
pub fn sync_all() -> io::Result<()> {
    gate(|| "sync".into())?;
    rustix::fs::sync();
    Ok(())
}

// File write effects.

/// PATH opened with OPTIONS for writing only: reads go through `Input`.
// HOST(acquisition): opens PATH for writing, which may create it
pub fn open_output(path: impl AsRef<Path>, options: &OpenOptions) -> io::Result<File> {
    wrote(path.as_ref());
    gate(|| format!("write {}", bytes(path.as_ref())))?;
    crate::host_calls::counted("open-output", || options.clone().read(false).write(true).open(&path))
}

/// GNU copy-file's fast paths: share SOURCE's extents with DEST, else
/// copy_file_range until it stops. False leaves the rest to read+write.
// HOST(escape): changes an output file's content
pub fn clone_file(dest: &File, source: &Input) -> bool {
    #[cfg(target_os = "linux")]
    {
        if rustix::fs::ioctl_ficlone(dest, &source.0).is_ok() {
            return true;
        }
        const COPY_MAX: usize = (isize::MAX as usize) >> 30 << 30;
        while rustix::fs::copy_file_range(&source.0, None, dest, None, COPY_MAX).is_ok_and(|n| n > 0) {}
    }
    // macOS clones by path (clonefile), not between open descriptors:
    // read+write does the copy.
    #[cfg(not(target_os = "linux"))]
    let _ = (dest, source);
    false
}

// HOST(acquisition): writes a whole file, creating it when absent (`write-region` to a new file)
pub fn write(path: impl AsRef<Path>, data: impl AsRef<[u8]>) -> io::Result<()> {
    wrote(path.as_ref());
    gate(|| format!("write {}", bytes(path.as_ref())))?;
    crate::host_calls::counted("write", || std::fs::write(&path, &data))
}

// HOST(escape): a rename or delete others see
pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    wrote(from.as_ref());
    wrote(to.as_ref());
    gate(|| format!("rename {} {}", bytes(from.as_ref()), bytes(to.as_ref())))?;
    crate::host_calls::counted("rename", || std::fs::rename(&from, &to))
}

/// fsync the directory DIR, so a rename into it survives a host crash.
// HOST(escape): forces disk writes (sync, fsync): a host write with no inverse
pub fn sync_dir(dir: impl AsRef<Path>) -> io::Result<()> {
    gate(|| format!("sync directory {}", bytes(dir.as_ref())))?;
    File::open(dir)?.sync_all()
}

// HOST(escape): a rename or delete others see
pub fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
    wrote(path.as_ref());
    gate(|| format!("delete {}", bytes(path.as_ref())))?;
    crate::host_calls::counted("remove-file", || std::fs::remove_file(&path))
}

// HOST(escape): a rename or delete others see
pub fn remove_dir(path: impl AsRef<Path>) -> io::Result<()> {
    wrote(path.as_ref());
    gate(|| format!("delete directory {}", bytes(path.as_ref())))?;
    crate::host_calls::counted("remove-dir", || std::fs::remove_dir(&path))
}

/// mkdir with MODE before the umask.
// HOST(acquisition): makes a file or directory name
pub fn create_dir(path: impl AsRef<Path>, mode: u32) -> io::Result<()> {
    wrote(path.as_ref());
    gate(|| format!("make directory {}", bytes(path.as_ref())))?;
    use std::os::unix::fs::DirBuilderExt;
    crate::host_calls::counted("mkdir", || std::fs::DirBuilder::new().mode(mode).create(&path))
}

// HOST(acquisition): makes a file or directory name
pub fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    wrote(path.as_ref());
    gate(|| format!("make directory {}", bytes(path.as_ref())))?;
    crate::host_calls::counted("mkdir-all", || std::fs::create_dir_all(&path))
}

// HOST(acquisition): makes a file or directory name
pub fn hard_link(original: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    wrote(link.as_ref());
    gate(|| format!("link {}", bytes(link.as_ref())))?;
    crate::host_calls::counted("link", || std::fs::hard_link(&original, &link))
}

// HOST(acquisition): makes a file or directory name
pub fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    wrote(link.as_ref());
    gate(|| format!("symlink {}", bytes(link.as_ref())))?;
    crate::host_calls::counted("symlink", || std::os::unix::fs::symlink(&target, &link))
}

/// ftruncate FILE to empty: `copy-file`'s replacement of an existing
/// output, through the descriptor its caller checked (not the path).
// HOST(escape): changes an output file's content
pub fn truncate(file: &File) -> io::Result<()> {
    crate::host_calls::counted("ftruncate", || file.set_len(0))
}

// HOST(escape): changes a file's metadata others see
pub fn fchown(file: &File, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
    crate::host_calls::counted("fchown", || std::os::unix::fs::fchown(file, uid, gid))
}

/// fchmodat: PATH's mode bits, a symlink's own under NOFOLLOW.
// HOST(escape): changes a file's metadata others see
pub fn chmod(path: &CStr, mode: u32, nofollow: bool) -> io::Result<()> {
    wrote(Path::new(OsStr::from_bytes(path.to_bytes())));
    gate(|| format!("chmod {}", String::from_utf8_lossy(path.to_bytes())))?;
    crate::host_calls::counted("chmod", || sys::chmod(path, mode, nofollow))
}

/// renameat2 with RENAME_NOREPLACE: EEXIST rather than replace TO.
// HOST(escape): a rename or delete others see
pub fn rename_noreplace(from: &CStr, to: &CStr) -> io::Result<()> {
    wrote(Path::new(OsStr::from_bytes(to.to_bytes())));
    gate(|| format!("rename {}", String::from_utf8_lossy(to.to_bytes())))?;
    crate::host_calls::counted("rename", || rustix::fs::renameat_with(rustix::fs::CWD, from, rustix::fs::CWD, to, rustix::fs::RenameFlags::NOREPLACE).map_err(os))
}

/// utimensat: both of PATH's times set to STAMP, a symlink's own under
/// NOFOLLOW.
fn utimensat(path: &CStr, stamp: rustix::fs::Timespec, nofollow: bool) -> io::Result<()> {
    let flags = if nofollow { rustix::fs::AtFlags::SYMLINK_NOFOLLOW } else { rustix::fs::AtFlags::empty() };
    let times = rustix::fs::Timestamps { last_access: stamp, last_modification: stamp };
    rustix::fs::utimensat(rustix::fs::CWD, path, &times, flags).map_err(os)
}

/// utimensat: both of PATH's times set to TIME (seconds, nanoseconds), or
/// now; a symlink's own under NOFOLLOW.
// HOST(escape): changes a file's metadata others see
pub fn set_times(path: &CStr, time: Option<(i64, i64)>, nofollow: bool) -> io::Result<()> {
    wrote(Path::new(OsStr::from_bytes(path.to_bytes())));
    gate(|| format!("set times {}", String::from_utf8_lossy(path.to_bytes())))?;
    let stamp = match time {
        Some((seconds, nanos)) => rustix::fs::Timespec { tv_sec: seconds, tv_nsec: nanos },
        None => rustix::fs::Timespec { tv_sec: 0, tv_nsec: rustix::fs::UTIME_NOW },
    };
    crate::host_calls::counted("set-times", || utimensat(path, stamp, nofollow))
}

/// mkostemp: a new close-on-exec file named TEMPLATE with its trailing
/// XXXXXX replaced, and that name.
// HOST(acquisition): makes a file or directory name
pub fn temp_file(template: &Path) -> io::Result<(PathBuf, File)> {
    gate(|| format!("temporary file {}", bytes(template)))?;
    use std::os::unix::ffi::OsStringExt;
    let (name, file) = sys::temp_file(template.as_os_str().as_bytes())?;
    Ok((PathBuf::from(OsString::from_vec(name)), file))
}

/// close(2) of FILE, with its error, which dropping it discards.
///
/// # Errors
/// What close(2) reports.
// HOST(escape): closes a descriptor, with no inverse (the closing rule)
pub fn close_file(file: File) -> io::Result<()> {
    sys::close_owned(file.into())
}

// File notification (`prim/leaf/inotify.rs`): GNU inotify.c's one
// instance per Emacs, whose descriptor the keyboard waits poll. Linux
// only: off Linux each call refuses, as GNU has no inotify there.

#[cfg(not(target_os = "linux"))]
fn no_inotify() -> io::Error { io::Error::new(io::ErrorKind::Unsupported, "inotify is Linux-only") }
#[cfg(not(target_os = "linux"))]
pub fn inotify_init() -> io::Result<OwnedFd> { Err(no_inotify()) }
#[cfg(not(target_os = "linux"))]
pub fn inotify_add_watch(_fd: std::os::fd::BorrowedFd<'_>, _path: &CStr, _mask: u32) -> io::Result<i32> { Err(no_inotify()) }
#[cfg(not(target_os = "linux"))]
pub fn inotify_rm_watch(_fd: std::os::fd::BorrowedFd<'_>, _wd: i32) -> io::Result<()> { Err(no_inotify()) }
#[cfg(not(target_os = "linux"))]
pub fn inotify_read(_fd: std::os::fd::BorrowedFd<'_>) -> io::Result<Vec<u8>> { Err(no_inotify()) }

/// inotify_init1(2), close-on-exec and nonblocking.
// HOST(acquisition): a file-notify descriptor or watch
#[cfg(target_os = "linux")]
pub fn inotify_init() -> io::Result<OwnedFd> {
    use rustix::fs::inotify::CreateFlags;
    gate(|| "inotify".into())?;
    rustix::fs::inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).map_err(os)
}

/// inotify_add_watch(2): PATH's watch descriptor on FD with MASK.
// HOST(acquisition): a file-notify descriptor or watch
#[cfg(target_os = "linux")]
pub fn inotify_add_watch(fd: std::os::fd::BorrowedFd<'_>, path: &CStr, mask: u32) -> io::Result<i32> {
    gate(|| format!("inotify watch {}", path.to_string_lossy()))?;
    rustix::fs::inotify::add_watch(fd, path, rustix::fs::inotify::WatchFlags::from_bits_retain(mask)).map_err(os)
}

/// inotify_rm_watch(2).
// HOST(escape): drops a watch: no inverse
#[cfg(target_os = "linux")]
pub fn inotify_rm_watch(fd: std::os::fd::BorrowedFd<'_>, wd: i32) -> io::Result<()> {
    rustix::fs::inotify::remove_watch(fd, wd).map_err(os)
}

/// The `struct inotify_event' records queued on FD, as their bytes; none
/// when nothing is queued (FD is nonblocking).
// HOST(take): the queued file-notify events, nonblocking, consumed
#[cfg(target_os = "linux")]
pub fn inotify_read(fd: std::os::fd::BorrowedFd<'_>) -> io::Result<Vec<u8>> {
    let queued = rustix::io::ioctl_fionread(fd).map_err(os)?;
    // One record at least, whatever FIONREAD said, so a read never fails
    // with EINVAL for a buffer too small for the next record.
    let mut buffer = vec![0u8; (queued as usize).max(std::mem::size_of::<libc::inotify_event>() + 256)];
    match rustix::io::read(fd, &mut buffer[..]) {
        Ok(n) => { buffer.truncate(n); Ok(buffer) }
        Err(rustix::io::Errno::AGAIN) => Ok(Vec::new()),
        Err(e) => Err(os(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;
    use super::super::record::{Pinned, begin_recipe, enter_build, leave_build};

    /// Whether PWD names the working directory is asked of the host, and
    /// a build records nothing of it: the builder's pinned directory is
    /// another file in every copy of its store.
    #[test]
    fn whether_pwd_names_the_working_directory_is_no_input() {
        let here = std::env::current_dir().unwrap();
        enter_build(Pinned { clock: SystemTime::UNIX_EPOCH, pid: 0, seed: [0; 4] });
        begin_recipe();
        let same = names_working_directory(&here);
        let other = names_working_directory(Path::new("/"));
        let trace = leave_build().expect("a build trace");
        assert!(same && (other == (here == Path::new("/"))));
        let probes: Vec<_> = trace["records"].as_array().unwrap().iter().filter(|r| r["kind"] == "probe").collect();
        assert!(probes.is_empty(), "{probes:?}");
    }
}

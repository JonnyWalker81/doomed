//! The world store and the launch protocol (DESIGN-M1 §5, §7, §9, as the
//! addendum revises them). A world is two files in a private store, named
//! by its key: `KEY.rwi`, the arena image, and `KEY.json`, its manifest,
//! with the keyed host records the build consumed and the events the
//! embedder printed while it built.
//!
//! The key binds the executable's content, the libraries it loaded
//! (`libraries_digest`) and the embedder's recipe. The records bind every
//! host fact the build read; a launch asks the host each of them again and
//! boots from source on any difference. The manifest binds the image's
//! content by its digest (`content_digest`), which a launch checks against the file it maps,
//! hashed once and then known by its identity.
//!
//! A launch is one of two processes:
//! - the launcher, with its world valid, maps the image and allocates from
//!   it from then on (`arena::adopt`), and takes the VM
//!   (`Launch::Restored`);
//! - with no valid world, the launcher starts a builder in the pinned
//!   environment, holding the world's lock from its check through the
//!   spawn and handing it on, or waits for the one that runs. A waiting
//!   launch boots from the world it built (`wait`); one that does not wait
//!   boots from source beside it (`Launch::Chain`). The builder runs the
//!   recipe in build mode (`Launch::Build`), then `finish_build` publishes
//!   the world.
//!
//! A build that fails is recorded, and how depends on why. What a build
//! deterministically cannot capture, the tracking's or a capture's (a resource
//! of the builder, a VM not at rest), is a manifest bound to the records the build read: launches
//! boot from source until one of those changes. Any other failure (an I/O
//! error, a full disk, a builder killed or timed out) is transient, and so is
//! counted a builder that ended well with another key than its launcher's:
//! `KEY.failed` counts the attempts, and a launch retries one minute after
//! the first, ten after the second, an hour after the third and a day
//! after any later one. `reset` forgets both.
//!
//! A restored process holds `KEY.use` shared for its life and stamps it
//! with the time: what `prune` keeps beside the current world. One lock
//! orders them all: `store.lock`, never deleted, held shared by whoever
//! opens and locks a world's lock or use file or maps an image, and
//! exclusive by `prune` and `reset` while they unlink.
use super::{arena, image};
use crate::{Vm, host};
use serde_json::{Value as Json, json};
use std::ffi::OsString;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

/// The format written to the manifest.
pub const FORMAT: &str = "romacs-world 3";
/// Set in a builder: the store it publishes to.
const BUILD_ENV: &str = "ROMACS_WORLD_BUILD";
/// Set in a builder: the descriptor of the world's lock, which its
/// launcher took and handed on as the builder's standard input.
const LOCK_ENV: &str = "ROMACS_WORLD_LOCK_FD";
/// A recipe line that starts so builds unpinned, in the directory that
/// follows (`start_builder`).
pub const UNPINNED: &str = "builder unpinned in ";
/// How long a launch waits for a builder before it boots from source and
/// counts the build as failed.
const BUILD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
/// A file's identity, as a publication changes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity { device: u64, inode: u64, modified: (i64, i64) }

/// How long after the Nth transient failure a launch builds again.
const BACKOFF: [u64; 4] = [60, 600, 3600, 86400];

/// Whether worlds are off for this process: ROMACS_WORLD=off.
pub fn disabled() -> bool {
    host::getenv("ROMACS_WORLD").is_some_and(|v| v == "off")
}

/// Whether this process is a world's builder: one `launch` makes
/// `Launch::Build`, before any window.
pub fn building() -> bool {
    host::has_marker(BUILD_ENV)
}

/// One recipe's world in a store.
#[derive(Clone)]
pub struct World {
    pub store: PathBuf,
    pub key: [u8; 32],
    pub recipe: Vec<String>,
}

/// What this process does with its world. T is what the embedder carries
/// beside the VM.
pub enum Launch<T> {
    /// The image is mapped: its VM, to reinitialize, what the builder
    /// carried, and the manifest.
    Restored { vm: Box<Vm>, carry: T, manifest: Json },
    /// This process builds the world: run the recipe in build mode, then
    /// `finish_build`.
    Build,
    /// Boot from source, for the reason given.
    Chain { reason: Json },
}

/// Why the arena could not restore an image, for a launch's reason: a range the
/// process could not map says at which step, with what error, and whether
/// the range was reserved (not under an address-space limit, nor where
/// something was mapped before the process's first allocation).
fn arena_reason(failed: arena::Restore) -> Json {
    match arena::map_failure() {
        Some((step, errno, reserved)) if failed == arena::Restore::Map => {
            let error = (errno != 0).then(|| std::io::Error::from_raw_os_error(errno).to_string());
            json!({"image": "Map", "step": step, "error": error, "reserved": reserved})
        }
        _ => json!({"image": format!("{failed:?}")}),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(data).into()
}

/// Ok when MANIFEST's build captured everything it read, else what it did not.
fn captured(manifest: &Json) -> Result<(), Json> {
    match manifest["uncaptured"].as_array().filter(|r| !r.is_empty()) {
        Some(uncaptured) => Err(json!({"uncaptured": uncaptured})),
        None => Ok(()),
    }
}

/// The content digest of FILE (`content_digest`), cached in STORE by the
/// file's identity and change times: hashing tens or hundreds of megabytes
/// at every launch would cost more than the rest of a restore. A write, a
/// truncation or a change of mode changes the identity. Without REMEMBER
/// the cache is read, never filled: a store this process only reads
/// (`World::restore_read_only`).
fn file_digest(store: &Path, file: &std::fs::File, remember: bool) -> std::io::Result<[u8; 32]> {
    let meta = host::file_metadata(file)?;
    let cached = store.join("ids").join(identity_name(&meta));
    if let Ok(text) = host::read_store_file(&cached)
        && let Some(digest) = (0..32).map(|i| u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()).collect::<Option<Vec<u8>>>()
    {
        return Ok(digest.try_into().expect("32 bytes"));
    }
    let digest = content_digest(file, meta.len())?;
    if remember {
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        let _ = store_subdir(&store.join("ids")).and_then(|()| host::write_store_file(&cached, hex(&digest)));
    }
    Ok(digest)
}

/// How much of a file one digest worker reads at a time.
const DIGEST_CHUNK: u64 = 4 << 20;

/// FILE's first LEN bytes as one digest: SHA-256 over LEN, then each
/// `DIGEST_CHUNK` chunk's length and SHA-256, in order. Chunks are hashed
/// on up to eight threads, each reading its own with `pread`, so a hole
/// hashes as the zeros it reads as. A file that ends before LEN fails. The
/// thread count is fixed, not the host's: the digest never depends on it.
fn content_digest(file: &std::fs::File, len: u64) -> std::io::Result<[u8; 32]> {
    use sha2::Digest;
    use std::os::unix::fs::FileExt;
    let chunks = len.div_ceil(DIGEST_CHUNK) as usize;
    let bounds = |i: usize| (i as u64 * DIGEST_CHUNK, ((i as u64 + 1) * DIGEST_CHUNK).min(len));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let hash_chunks = || -> std::io::Result<Vec<(usize, [u8; 32])>> {
        let (mut buffer, mut hashed) = (vec![0u8; 1 << 20], Vec::new());
        loop {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if i >= chunks {
                return Ok(hashed);
            }
            let (mut at, end) = bounds(i);
            let mut digest = sha2::Sha256::new();
            while at < end {
                let n = (end - at).min(buffer.len() as u64) as usize;
                // HOST(pure): a positional read of the world store's file, to hash it
                file.read_exact_at(&mut buffer[..n], at)?;
                digest.update(&buffer[..n]);
                at += n as u64;
            }
            hashed.push((i, digest.finalize().into()));
        }
    };
    let threads = chunks.min(8);
    let parts: Vec<std::io::Result<Vec<(usize, [u8; 32])>>> = std::thread::scope(|scope| {
        // A worker that cannot start (an address-space limit) leaves its
        // chunks to the others; this thread takes part too.
        let workers: Vec<_> = (1..threads)
            .filter_map(|_| std::thread::Builder::new().stack_size(256 << 10).spawn_scoped(scope, hash_chunks).ok())
            .collect();
        let mine = hash_chunks();
        std::iter::once(mine)
            .chain(workers.into_iter().map(|w| w.join().unwrap_or_else(|_| Err(std::io::Error::other("digest worker panicked")))))
            .collect()
    });
    let mut digests = vec![[0u8; 32]; chunks];
    for part in parts {
        for (i, digest) in part? {
            digests[i] = digest;
        }
    }
    let mut tree = sha2::Sha256::new();
    tree.update(len.to_le_bytes());
    for (i, digest) in digests.iter().enumerate() {
        let (start, end) = bounds(i);
        tree.update((end - start).to_le_bytes());
        tree.update(digest);
    }
    Ok(tree.finalize().into())
}

/// A directory DIR of the store's own, made 0700 if missing: private
/// whatever the umask, as the store is.
pub(super) fn store_subdir(dir: &Path) -> std::io::Result<()> {
    subdir(dir, 0o700)
}

/// `BASE/p` and the pinned table's directories in it, `cwd`, `tmp` and
/// `bin`, empty and read-only: each made, or found made by another process
/// (two builders starting in one fresh store, or a trace runner beside
/// one). `BASE/p`.
///
/// # Errors
///
/// When one cannot be made.
pub fn pinned_dirs(base: &Path) -> std::io::Result<PathBuf> {
    let p = base.join("p");
    store_subdir(&p)?;
    for name in ["cwd", "tmp", "bin"] {
        subdir(&p.join(name), 0o500)?;
    }
    Ok(p)
}

/// DIR made with MODE, or there already as a directory: whoever makes it
/// first, as two processes starting builders in one fresh store may both
/// try. A file or a symlink there is refused.
fn subdir(dir: &Path, mode: u32) -> std::io::Result<()> {
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    match host::create_dir(dir, mode) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if host::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_dir()) { Ok(()) } else { Err(e) }
        }
        other => other,
    }
}

/// How long ago a file must have changed for its stat to vouch for its
/// content (`World::held_read`).
const RACY_SECONDS: u64 = 2;

/// A file's identity and change times, as the digest cache names it.
fn identity_name(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!("{}-{}-{}-{}.{}-{}.{}", meta.dev(), meta.ino(), meta.size(), meta.mtime(), meta.mtime_nsec(),
            meta.ctime(), meta.ctime_nsec())
}

/// xxh3-128 of SEGMENTS, each with its file offset and length, so no two
/// layouts of the same bytes hash alike.
fn segments_hash<'a>(segments: impl Iterator<Item = (u64, &'a [u8])>) -> u128 {
    let mut hash = twox_hash::XxHash3_128::new();
    for (offset, bytes) in segments {
        hash.write(&offset.to_le_bytes());
        hash.write(&(bytes.len() as u64).to_le_bytes());
        hash.write(bytes);
    }
    hash.finish_128()
}

/// What identifies LIBRARY's code and constants, beside its name: its
/// build-id, when it has one, and the hash of its constant segments as
/// mapped (`arena::Library::constant_segments`). A build-id alone does not:
/// a file patched after linking keeps its note. The mapping is hashed at
/// every launch, from memory already resident: no cache could vouch for a
/// file without reading it. A library whose loader patched its read-only
/// segments (text relocations) hashes differently at each address, so a
/// world keyed on it is never found again, and its launches boot from
/// source. An error when a segment cannot be read.
fn library_content(library: &arena::Library) -> Result<(String, String), String> {
    let build_id = library.build_id().map_or("-".to_owned(), hex);
    let segments = library.constant_segments()
        .ok_or_else(|| format!("{}: a constant segment is unreadable", String::from_utf8_lossy(library.name)))?;
    Ok((build_id, format!("{:032x}", segments_hash(segments.into_iter()))))
}

/// The digest of the libraries this process loaded before its first
/// allocation (`libraries_digest_of`), made once per process: those
/// libraries stay mapped as they were, so a second hash of them, as each
/// compile identity asks twice (`World::new`, then `libraries_identity`),
/// could only repeat the first. A process forked after it is made inherits
/// it, mapped as its parent's.
fn libraries_digest() -> Result<[u8; 32], String> {
    static DIGEST: std::sync::OnceLock<Result<[u8; 32], String>> = std::sync::OnceLock::new();
    DIGEST.get_or_init(libraries_digest_of).clone()
}

/// How many times this process made `libraries_digest_of`.
#[cfg(test)]
static LIBRARIES_DIGESTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The digest of the libraries this process loaded before its first
/// allocation, each by its name and `library_content`, in no order, since
/// where each loaded is random. An error when one cannot be identified, or
/// more were loaded than the inventory holds.
#[cfg(target_os = "linux")]
fn libraries_digest_of() -> Result<[u8; 32], String> {
    #[cfg(test)]
    LIBRARIES_DIGESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let libraries = arena::libraries().ok_or("more libraries are loaded than the inventory holds")?;
    let mut entries = libraries.iter()
        .map(|l| library_content(l).map(|(id, hash)| format!("{} {id} {hash}", String::from_utf8_lossy(l.name))))
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort();
    entries.dedup();
    Ok(sha256(entries.join("\n").as_bytes()))
}

/// Off Linux (macOS): the libraries are dyld's, with no ELF build ids or
/// program headers to read (`arena::loaded`), and nearly all of them come
/// from the system's shared cache, which only an OS update changes. They
/// are identified by the OS build and each loaded image's path, in no order.
#[cfg(not(target_os = "linux"))]
#[allow(deprecated)] // libc's dyld calls: the mach2 crate is no dependency
fn libraries_digest_of() -> Result<[u8; 32], String> {
    #[cfg(test)]
    LIBRARIES_DIGESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut build = [0u8; 64];
    let mut len = build.len();
    // UNSAFE(sysctl is a C call)
    // SAFETY: BUILD is LEN bytes, which sysctl writes at most.
    if unsafe { libc::sysctlbyname(c"kern.osversion".as_ptr(), build.as_mut_ptr().cast(), &raw mut len, std::ptr::null_mut(), 0) } != 0 {
        return Err("the OS build (kern.osversion) cannot be read".into());
    }
    let build = std::ffi::CStr::from_bytes_until_nul(&build[..len]).map_or_else(|_| String::from_utf8_lossy(&build[..len]).into_owned(), |c| c.to_string_lossy().into_owned());
    // UNSAFE(dyld's image list is reached only through its C calls)
    // SAFETY: each index below the count names a loaded image, whose name
    // is a NUL-terminated string dyld keeps while it is loaded.
    let mut entries: Vec<String> = (1..unsafe { libc::_dyld_image_count() })
        .filter_map(|i| { let name = unsafe { libc::_dyld_get_image_name(i) }; (!name.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy().into_owned()) })
        .collect();
    entries.sort();
    entries.dedup();
    Ok(sha256(format!("os {build}\n{}", entries.join("\n")).as_bytes()))
}

/// This process's executable, to digest: Linux's link to it, which names
/// the file even when it was replaced since, else its path as the loader
/// found it (`_NSGetExecutablePath` on macOS).
fn own_executable() -> PathBuf {
    if cfg!(target_os = "linux") { return PathBuf::from("/proc/self/exe"); }
    host::current_exe().unwrap_or_default()
}

/// The digest of the Lisp a world's build read, from its MANIFEST: what
/// compiled Lisp made against that world depends on, with the embedder's
/// build and `libraries_identity`: each file-read record's path,
/// relative to the first of ROOTS that holds it, and its recorded result
/// (the content's length and digest, or why it could not be read).
pub fn lisp_digest(manifest: &Json, roots: &[PathBuf]) -> Option<String> {
    let name = |path: &str| roots.iter().enumerate()
        .find_map(|(i, root)| Path::new(path).strip_prefix(root).ok().map(|rest| format!("root{i}/{}", rest.display())))
        .unwrap_or_else(|| path.to_owned());
    let mut files: Vec<String> = manifest["records"].as_array()?.iter()
        .filter(|r| r["kind"] == "file-read")
        .map(|r| Some(format!("{} {}", name(r["path"].as_str()?), r["result"])))
        .collect::<Option<_>>()?;
    files.sort();
    files.dedup();
    Some(hex(&sha256(files.join("\n").as_bytes())))
}

/// `libraries_digest` as hex: the shared libraries this process loaded,
/// by content, not the executable.
///
/// # Errors
///
/// Why a loaded library could not be identified.
pub fn libraries_identity() -> Result<String, String> {
    libraries_digest().map(|digest| hex(&digest))
}

/// The file that makes a directory a world store: Romacs wrote it there,
/// with the store's format. `reset` and `prune` touch no directory without
/// it.
const MARKER: &str = ".romacs-world-store";
/// The store-wide lock (`store_lock`), never deleted.
const STORE_LOCK: &str = "store.lock";
const MARKER_TEXT: &str = "romacs-world-store 1\n";

/// The store directory: made, private and marked, where no directory is
/// or an empty one is; any other is not used unless it holds a valid marker
/// (`marker_error`). It must be owned by this user, private to them (§9.2),
/// and no symlink (`owned_store`); $HOME or `/` is used with a warning.
fn private_store(store: &Path) -> std::io::Result<()> {
    let home = host::getenv("HOME").map(PathBuf::from);
    // Made, with whatever is missing on the way, relative to directories
    // checked on the way down.
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    let dir = host::open_store_dir(store, true)?;
    owned_store(&dir, store, home.as_deref())?;
    // Marked and read under a lock on the directory itself, released as it
    // closes: processes that start at once on a new store all find it
    // empty, and one must make and write the marker before any other reads
    // it, or the others' exclusive creation of it fails (EEXIST).
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    host::lock(&dir, host::Flock::Exclusive)?;
    // Read through the directory opened again under the lock: btrfs lists
    // to a directory's reader only the entries it had when the reader
    // opened it, so a marker made since would not be seen through DIR.
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    let now = host::open_store_dir(store, false)?;
    let identity = |fd: &std::os::fd::OwnedFd| -> std::io::Result<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        // HOST(acquisition): duplicates a store descriptor for its stat, closed at once
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        host::file_metadata(&std::fs::File::from(fd.try_clone()?)).map(|m| (m.dev(), m.ino()))
    };
    if identity(&now)? != identity(&dir)? {
        return Err(std::io::Error::other(format!("world store {}: replaced while it was opened", store.display())));
    }
    if host::store_dir_is_empty(now.as_fd())? {
        return write_marker(&now);
    }
    match marker_error(&now) {
        None => Ok(()),
        Some(why) => Err(std::io::Error::other(format!("{} is no world store: {why}", store.display()))),
    }
}

/// STORE as a world knows it: absolute against this process's directory,
/// with `.` and `..` taken by name, as `expand-file-name` takes them. The
/// walk (`host::open_store_dir`) then meets no `..`, and every later open
/// names the directory it checked.
fn store_path(store: &Path) -> std::io::Result<PathBuf> {
    use std::path::Component;
    let absolute = if store.is_absolute() { store.to_owned() } else { host::current_dir()?.join(store) };
    Ok(absolute.components().fold(PathBuf::new(), |mut path, component| {
        match component {
            Component::ParentDir => { path.pop(); }
            Component::CurDir => {}
            other => path.push(other),
        }
        path
    }))
}

/// Mark the store DIR as a world store: a new marker, made in DIR itself,
/// never through a symlink.
fn write_marker(dir: &std::os::fd::OwnedFd) -> std::io::Result<()> {
    use std::io::Write;
    // HOST(escape): the marker's bytes; the new file is open_store_file_at's acquisition
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    host::open_store_file_at(dir.as_fd(), MARKER, host::StoreOpen::New)?.write_all(MARKER_TEXT.as_bytes())
}

/// Why the store DIR's marker is no valid one, or None when it is: opened
/// in DIR without following a symlink, a regular file this user owns, of
/// this format.
fn marker_error(dir: &std::os::fd::OwnedFd) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    let mut file = match host::open_store_file_at(dir.as_fd(), MARKER, host::StoreOpen::Read) {
        Ok(file) => file,
        Err(e) => return Some(format!("its {MARKER} cannot be opened as a file of its own: {e}")),
    };
    let meta = match host::file_metadata(&file) { Ok(meta) => meta, Err(e) => return Some(e.to_string()) };
    if !meta.file_type().is_file() || meta.uid() != host::euid() {
        return Some(format!("its {MARKER} is not a regular file of this user's"));
    }
    let mut text = String::new();
    if file.by_ref().take(256).read_to_string(&mut text).is_err() || text != MARKER_TEXT {
        return Some(format!("its {MARKER} is not of this format ({})", MARKER_TEXT.trim()));
    }
    None
}

/// Fail on the store DIR, at STORE, unless this user owns it and no one
/// else may enter, and it is neither HOME nor `/`.
fn owned_store(dir: &std::os::fd::OwnedFd, store: &Path, home: Option<&Path>) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let fail = |why: &str| Err(std::io::Error::other(format!("world store {}: {why}", store.display())));
    // HOST(acquisition): duplicates a store descriptor for its stat, closed at once
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    let meta = host::file_metadata(&std::fs::File::from(dir.try_clone()?))?;
    if !meta.file_type().is_dir() {
        return fail("not a directory");
    }
    if meta.uid() != host::euid() {
        return fail("not this user's");
    }
    // The home or the root directory as the store is the user's own doing (a
    // store marks only a directory it found empty, `private_store`): it is
    // used, with a warning, and never made private, which would change who
    // may read them. Reset and prune remove only a world's own files there.
    let same = |other: &Path| host::metadata(other).is_ok_and(|m| (m.dev(), m.ino()) == (meta.dev(), meta.ino()));
    let home_or_root = same(Path::new("/")) || home.is_some_and(same);
    if home_or_root {
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        host::event_line("romacs-world", &json!({"warning": "the world store is the home or root directory", "store": store.display().to_string()}));
    }
    // The user's own store, open to others: made private again, as a world
    // maps its images and its directory holds no one else's.
    if !home_or_root && meta.permissions().mode() & 0o777 != 0o700
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        && host::make_store_private(dir).is_err() {
        return fail("open to others, and not made private (0700)");
    }
    Ok(())
}

/// STORE, checked as `reset` and `prune` need it: reached by
/// `host::open_store_dir` without making anything, owned, private, not
/// HOME or `/` (`owned_store`), and marked as a store.
fn checked_store(store: &Path, home: Option<&Path>) -> std::io::Result<()> {
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    let dir = host::open_store_dir(store, false)?;
    owned_store(&dir, store, home)?;
    match marker_error(&dir) {
        None => Ok(()),
        Some(why) => Err(std::io::Error::other(format!("{} is not touched: {why}", store.display()))),
    }
}

/// Whether PATH is a regular file, its own and not a symlink's target.
fn regular(path: &Path) -> bool {
    host::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

/// Whether PATH is a directory, not a symlink to one.
fn real_dir(path: &Path) -> bool {
    host::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

/// Whether NAME is a digest-cache entry's: `identity_name`'s shape.
fn identity_entry(name: &str) -> bool {
    // A file read's entry (`World::read_entry`) is named alike, prefixed.
    let name = name.strip_prefix("read-").unwrap_or(name);
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let fields: Vec<&str> = name.split('-').collect();
    fields.len() == 5 && fields[..3].iter().all(|f| digits(f))
        && fields[3..].iter().all(|f| f.split_once('.').is_some_and(|(a, b)| digits(a) && digits(b)))
}

/// The key of this executable, the libraries it loaded and RECIPE, the
/// executable's digest through STORE's cache (REMEMBER as `file_digest`).
fn world_key(store: &Path, recipe: &[String], remember: bool) -> std::io::Result<[u8; 32]> {
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    let executable = file_digest(store, &host::open_world_file(own_executable())?, remember)?;
    let libraries = libraries_digest()
        .map_err(|e| std::io::Error::other(format!("the libraries this process loaded cannot all be identified: {e}")))?;
    let mut text = format!("executable {}\nlibraries {}\n", hex(&executable), hex(&libraries));
    for line in recipe {
        text.push_str(line);
        text.push('\n');
    }
    Ok(sha256(text.as_bytes()))
}

impl World {
    /// RECIPE's world in STORE: the key of this executable and RECIPE.
    pub fn new(store: PathBuf, recipe: Vec<String>) -> std::io::Result<World> {
        let store = store_path(&store)?;
        private_store(&store)?;
        let key = world_key(&store, &recipe, true)?;
        Ok(World { store, key, recipe })
    }

    /// Whether RECIPE's world in STORE, a store this process only reads,
    /// is current, writing nothing there: what an installer asks before it
    /// keeps an installation's world, so every record is asked again, as a
    /// build would (a Lisp tree updated in place stales it). A launch only
    /// restores it (`restore_read_only`).
    #[must_use]
    pub fn ready_read_only(store: &Path, recipe: Vec<String>) -> bool {
        World::read_only(store, recipe, true).is_ok()
    }

    /// RECIPE's world in STORE, read only, and its image opened, when it was
    /// published for this executable and RECIPE and the image is the one
    /// bound; with REPLAY, when its records also still hold.
    fn read_only(store: &Path, recipe: Vec<String>, replay: bool) -> Result<(World, std::fs::File), Json> {
        let fail = |e: std::io::Error| json!({"store": e.to_string()});
        let store = store_path(store).map_err(fail)?;
        checked_store(&store, host::getenv("HOME").map(PathBuf::from).as_deref()).map_err(fail)?;
        let key = world_key(&store, &recipe, false).map_err(fail)?;
        let world = World { store, key, recipe };
        let manifest = if replay { world.checked_manifest(false, None) } else { world.published_manifest() }
            .map_err(|reason| world.explained(reason))?;
        let image = world.checked_image(&manifest, false)?;
        Ok((world, image))
    }

    /// RECIPE's world restored from STORE, a store this process only reads:
    /// an installation's (`EXECUTABLE.worlds`), which its installer built
    /// with the executable and the copy of the Lisp tree beside it. Its key
    /// binds the executable, its libraries and RECIPE; what else its build
    /// read is the installation's own, so its records are kept in its
    /// manifest but not asked again. Nothing is
    /// made or written there, no lock taken, no use stamped and the digest
    /// cache, which the installer's build filled, is only read. No launch
    /// prunes such a store or builds in it.
    ///
    /// # Errors
    ///
    /// Why the world is not usable: worlds unavailable to this process, a
    /// store that is no private one of this user's, a missing manifest, or
    /// an image the arena cannot adopt.
    pub fn restore_read_only<T: super::safe::SnapshotSafe + 'static>(store: &Path, recipe: Vec<String>)
        -> Result<(World, Box<Vm>, T), Json> {
        if !arena::active() {
            return Err(json!("no arena"));
        }
        let (world, image) = World::read_only(store, recipe, false)?;
        match arena::adopt(&image) {
            arena::Restore::Mapped => image::restore::<T>(&world.key).map(|(vm, carry)| (world, Box::new(vm), carry))
                .map_err(|reason| json!({"image": reason})),
            failed => Err(arena_reason(failed)),
        }
    }

    fn file(&self, suffix: &str) -> PathBuf {
        self.store.join(format!("{}{suffix}", hex(&self.key)))
    }

    /// The digest of the Lisp this world's build read, from its manifest
    /// once every record holds again, as a launch checks it
    /// (`lisp_digest`). None when no world was published, or a file its
    /// build read has changed since: no process that did not restore this
    /// world keys compiled Lisp by a world that would be built again.
    ///
    /// ENVIRONMENT is the whole environment of the processes that restore
    /// this world, a compile process's for the compile world: its
    /// environment records are asked of it, not of this process's, which
    /// may differ (a session's LOGNAME, which no compile process has). A
    /// world build records no per-process name (the names `pinned_env`
    /// sets are pinned), so ENVIRONMENT answers each as its builder saw it.
    /// No verdict is kept: the digest cache holds file contents by stat,
    /// whatever the environment.
    pub fn lisp_files_digest(&self, roots: &[PathBuf], environment: &[(OsString, OsString)]) -> Option<String> {
        lisp_digest(&self.checked_manifest(true, Some(environment)).ok()?, roots)
    }

    /// Whether a launch would restore this world now: its manifest holds
    /// and its image is the one bound.
    pub fn ready(&self) -> bool {
        self.usable().is_ok()
    }

    /// The manifest as its build published it.
    fn published(&self) -> Result<Json, Json> {
        let text = host::read_store_file(self.file(".json")).map_err(|e| json!({"missing": e.to_string()}))?;
        serde_json::from_str(&text).map_err(|e| json!({"manifest": e.to_string()}))
    }

    /// The manifest, when its build captured everything it read.
    fn published_manifest(&self) -> Result<Json, Json> {
        let manifest = self.published()?;
        captured(&manifest)?;
        Ok(manifest)
    }

    /// The manifest, when its records still hold: every keyed fact the build
    /// read, asked again, gives the same answer. A file read is asked by its
    /// stat first (`held_read`), a path probe directly (`held_probe`), and
    /// a record the build made twice once.
    fn valid_manifest(&self) -> Result<Json, Json> {
        self.checked_manifest(true, None)
    }

    /// `valid_manifest`, the digest cache filled with each file read asked
    /// again when REMEMBER, as a store this process may write is (not an
    /// installation's), and each environment record asked of ENVIRONMENT
    /// when given (`env_record`), else of this process.
    fn checked_manifest(&self, remember: bool, environment: Option<&[(OsString, OsString)]>) -> Result<Json, Json> {
        let manifest = self.published()?;
        // A build asks many facts more than once: each record, its site
        // aside, is asked again once.
        let mut asked = std::collections::HashSet::new();
        let mut unique = Vec::new();
        for record in manifest["records"].as_array().map(Vec::as_slice).unwrap_or_default() {
            let mut expected = record.clone();
            if let Some(fields) = expected.as_object_mut() { fields.remove("site"); }
            if asked.insert(expected.to_string()) {
                unique.push((record, expected));
            }
        }
        // Each is a stat, a read or a replay, independent of the others and
        // of the order (a replay's recorder is its thread's): asked on up
        // to CHECKERS threads, a launch waits for one slice of thousands of
        // system calls, not all of them. The first stale record in the
        // manifest's order is the one said.
        const CHECKERS: usize = 8;
        let slice = unique.len().div_ceil(CHECKERS).max(1);
        let check = |(record, expected): &(&Json, Json)| -> Result<(), Json> {
            if host::unrecorded(|| Self::held_probe(record) || self.held_read(record, remember)) {
                return Ok(());
            }
            let now = match environment {
                Some(environment) if record["kind"] == "env" => Some(Self::env_record(expected, environment)),
                // A fact asked again validates the store, derived: `cache` (`KEPT`).
                _ => host::replay(record),
            };
            match now {
                Some(now) if host::same_fact(expected, &now) => Ok(()),
                now => Err(json!({"stale": expected, "now": now})),
            }
        };
        let stale = std::thread::scope(|scope| {
            let mut slices = unique.chunks(slice);
            let first = slices.next().unwrap_or_default();
            // HOST(thread): the world store's launcher side, which runs before any segment
            let others: Vec<_> = slices.map(|records| scope.spawn(move || records.iter().try_for_each(check))).collect();
            let mut outcomes = vec![first.iter().try_for_each(check)];
            outcomes.extend(others.into_iter().map(|t| t.join().unwrap_or_else(|_| Err(json!("a manifest check panicked")))));
            outcomes.into_iter().find_map(Result::err)
        });
        if let Some(stale) = stale {
            return Err(stale);
        }
        captured(&manifest)?;
        Ok(manifest)
    }

    /// Every record of the published manifest that no longer holds, each
    /// as `{"stale": recorded, "now": answer}`: what `valid_manifest` stops
    /// at the first of, all of them, to say why a world is stale.
    pub fn stale_records(&self) -> Vec<Json> {
        let Ok(manifest) = self.published() else { return Vec::new() };
        let mut asked = std::collections::HashSet::new();
        let mut stale = Vec::new();
        for record in manifest["records"].as_array().map(Vec::as_slice).unwrap_or_default() {
            let mut expected = record.clone();
            if let Some(fields) = expected.as_object_mut() { fields.remove("site"); }
            if !asked.insert(expected.to_string())
                || host::unrecorded(|| Self::held_probe(record) || self.held_read(record, false)) {
                continue;
            }
            match host::replay(record) {
                Some(now) if host::same_fact(&expected, &now) => {}
                now => stale.push(json!({"stale": expected, "now": now})),
            }
        }
        stale
    }

    /// The environment record EXPECTED, its site aside, as a process whose
    /// whole environment is ENVIRONMENT makes it: every form of lookup
    /// records the process's value of the name (`host::lisp_env`).
    fn env_record(expected: &Json, environment: &[(OsString, OsString)]) -> Json {
        let value = environment.iter().find(|(name, _)| host::encoded(name.as_encoded_bytes()) == expected["name"])
            .map(|(_, value)| host::encoded(value.as_encoded_bytes()));
        let mut now = expected.clone();
        now["value"] = value.unwrap_or(Json::Null);
        now
    }

    /// Whether RECORD is a path probe (existence, file or directory) whose
    /// answer is the same now, asked directly: a build's load-path search
    /// asks thousands, mostly of absent files, and the replay a record of
    /// another kind needs costs more than the probe.
    fn held_probe(record: &Json) -> bool {
        let probe = match record["probe"].as_str() {
            Some("Exists") => host::Probe::Exists,
            Some("IsFile") => host::Probe::IsFile,
            Some("IsDir") => host::Probe::IsDir,
            _ => return false,
        };
        record["kind"] == "probe"
            && record["path"].as_str().is_some_and(|path| Some(host::probe(probe, path)) == record["result"].as_bool())
    }

    /// Whether RECORD, a file read naming its content, still holds. By its
    /// stat first: the digest cache's entry for the file's device, inode,
    /// size and change times (`identity_name`) names the content it had
    /// when hashed. Else the file is read and hashed now from one
    /// descriptor, whose stat before and after the read binds the digest to
    /// that file: with REMEMBER, and the same stat both times, unchanged for
    /// `RACY_SECONDS` (the kernel stamps change times from a coarse clock,
    /// so a write in the same tick that keeps the size keeps the stat), the
    /// entry is written. False otherwise: a replay then says why.
    fn held_read(&self, record: &Json, remember: bool) -> bool {
        use std::os::unix::fs::MetadataExt;
        let (Some(path), Some(sha)) = (Self::read_path(record), record["result"]["sha256"].as_str()) else { return false };
        if host::metadata(path).ok().and_then(|meta| host::read_store_file(self.read_entry(&meta)).ok())
            .is_some_and(|cached| cached == sha) {
            return true;
        }
        let Ok(mut input) = host::open_input(path, 0) else { return false };
        let (Ok(before), Ok(bytes)) = (input.stat(), input.read_range(0, u64::MAX)) else { return false };
        if hex(&sha256(&bytes)) != sha {
            return false;
        }
        let stable = input.stat().is_ok_and(|after| identity_name(&after) == identity_name(&before));
        let settled = (before.mtime().max(before.ctime()).max(0) as u64).saturating_add(RACY_SECONDS) < now_seconds();
        if remember && stable && settled {
            // The digest cache is derived: `cache` (`KEPT`).
            let _ = store_subdir(&self.store.join("ids")).and_then(|()| host::write_store_file(self.read_entry(&before), sha));
        }
        true
    }

    /// The path of RECORD when it is a file read named by a plain string.
    fn read_path(record: &Json) -> Option<&str> {
        (record["kind"] == "file-read").then(|| record["path"].as_str()).flatten()
    }

    /// The digest cache's entry for a file read of the file whose stat is META.
    fn read_entry(&self, meta: &std::fs::Metadata) -> PathBuf {
        self.store.join("ids").join(format!("read-{}", identity_name(meta)))
    }

    /// The image MANIFEST names, opened, when its content is the one it
    /// binds; REMEMBER as `file_digest` takes it.
    fn checked_image(&self, manifest: &Json, remember: bool) -> Result<std::fs::File, Json> {
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        let image = host::open_store_file(self.file(".rwi"), host::StoreOpen::Read).map_err(|e| json!({"missing": e.to_string()}))?;
        let digest = file_digest(&self.store, &image, remember).map_err(|e| json!({"image": e.to_string()}))?;
        match manifest["image"].as_str() {
            Some(bound) if bound == hex(&digest) => Ok(image),
            bound => Err(json!({"image": {"bound": bound, "now": hex(&digest)}})),
        }
    }

    /// What this process does: see the module documentation. BUILDER_ARGS
    /// are this process's arguments as a builder, which runs elsewhere, needs
    /// them: every path absolute. With WAIT a missing or stale world is
    /// built first, or the running build waited for, and the launch then
    /// boots from it; ON_WAIT runs once before the launch blocks for that,
    /// with why the world was not usable (`explained`), so its embedder can
    /// say so.
    pub fn launch<T: super::safe::SnapshotSafe + 'static>(&self, builder_args: impl FnOnce() -> Vec<OsString>, wait: bool,
                                                          on_wait: impl FnOnce(&Json)) -> Launch<T> {
        if host::take_marker(BUILD_ENV).is_some() {
            return Launch::Build;
        }
        if disabled() {
            return Launch::Chain { reason: json!("ROMACS_WORLD=off") };
        }
        if !arena::active() {
            return Launch::Chain { reason: json!("no arena") };
        }
        let usable = match self.usable() {
            Ok(usable) => usable,
            Err(reason) => match self.build_for(reason, builder_args, wait, on_wait) {
                Ok(usable) => usable,
                Err(reason) => return Launch::Chain { reason },
            },
        };
        let (image, manifest) = usable;
        // Mapped and marked in use under the store's lock: `prune` then
        // finds this world held, or does not find it at all.
        let _store = self.store_lock(host::Flock::Shared);
        match arena::adopt(&image) {
            arena::Restore::Mapped => match image::restore::<T>(&self.key) {
                Ok((vm, carry)) => {
                    self.mark_use();
                    Launch::Restored { vm: Box::new(vm), carry, manifest }
                }
                Err(reason) => Launch::Chain { reason: json!({"image": reason}) },
            },
            failed => Launch::Chain { reason: arena_reason(failed) },
        }
    }

    /// The world made usable without mapping it: its manifest when it
    /// already holds, else once a build made it so (built here, holding the
    /// lock from the check through the spawn, or waited for); ON_BUILD runs
    /// first, as `launch`'s ON_WAIT does. The reason it could not be,
    /// otherwise, as `launch` would boot from source for.
    pub fn prepare(&self, builder_args: impl FnOnce() -> Vec<OsString>, on_build: impl FnOnce(&Json)) -> Result<Json, Json> {
        if disabled() {
            return Err(json!("ROMACS_WORLD=off"));
        }
        match self.usable() {
            Ok((_, manifest)) => Ok(manifest),
            Err(reason) => self.build_for(reason, builder_args, true, on_build).map(|(_, manifest)| manifest),
        }
    }

    /// A test's costly boot from RECIPE's world in STORE: its VM restored,
    /// reinitialized and past `romacs-world-restart`, so the test takes the
    /// startup steps in its own process (its environment, temporary
    /// directory and user are its own, not the builder's), with what the
    /// builder carried; None to boot from source. Only a process that runs
    /// one test (`host::one_test_process`), whose global allocator is the
    /// arena and which maps no image yet may map one: under libtest's
    /// threads, which run many tests in one process, the mapping would be
    /// raced, and a process maps one image. A missing or stale world is built
    /// first by a builder that runs the same test again (this process's own
    /// arguments); BUILD gives it the VM and the carry, in build mode. The
    /// builder first deletes the worlds of this executable before it was
    /// rebuilt, and exits once it has built, or failed to; the test then
    /// boots from source.
    ///
    /// # Panics
    ///
    /// When the restored VM's `romacs-world-restart` fails: the world is
    /// the test's to answer for.
    #[must_use]
    pub fn for_test<T: super::safe::SnapshotSafe + super::safe::Schema + 'static>(store: PathBuf, recipe: &[String],
                                                            build: impl FnOnce() -> Result<(Vm, T), String>) -> Option<(Vm, T)> {
        // Before the key, which reads this executable.
        if !host::one_test_process() || !arena::serves_heap() || arena::mapped_image().is_some() {
            return None;
        }
        // Its family (`family`) is the whole recipe's and this
        // executable's: the worlds a build prunes are those of this
        // executable before it was rebuilt, never another boot's.
        let exe = host::current_exe().ok()?;
        let world = World::new(store, vec![format!("consumer test: {}", recipe.join("; ")), format!("exe {}", exe.display())]).ok()?;
        match world.launch::<T>(host::own_arguments, true, |_| {}) {
            Launch::Restored { mut vm, carry, .. } => {
                vm.world_reinit();
                if let Err(error) = vm.eval_source("(romacs-world-restart)") {
                    panic!("a restored test world: romacs-world-restart: {error}");
                }
                Some((*vm, carry))
            }
            Launch::Build => {
                // The family's other worlds are of this executable before it
                // was rebuilt, which nothing restores: gone before the build.
                if let Err(error) = world.prune_family_to_current() {
                    // HOST(escape): stdout and stderr are sends another process reads
                    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                    eprintln!("test world: prune failed: {error}");
                }
                let outcome = world.begin_build().map_err(|e| e.to_string())
                    .and_then(|()| world.build(|| build().map(|(vm, carry)| (vm, carry, Json::Null))));
                if let Err(error) = &outcome {
                    // HOST(escape): stdout and stderr are sends another process reads
                    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                    eprintln!("test world: {error}");
                }
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                host::exit_at_once(i32::from(outcome.is_err()))
            }
            Launch::Chain { reason } => {
                // Said, so a test that needs its world can tell why it has none.
                // HOST(escape): stdout and stderr are sends another process reads
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                eprintln!("test world: booting from source: {reason}");
                None
            }
        }
    }

    /// The world restored, when it is usable now, without building: for a
    /// worker isolate, which runs its spawner's exact world or nothing; a
    /// spawner with no world starts its workers from source instead
    /// (lisp/vm/isolate.el `romacs--isolate-boot-arguments').
    pub fn restore_only<T: super::safe::SnapshotSafe + 'static>(&self) -> Result<(Box<Vm>, T), Json> {
        if !arena::active() {
            return Err(json!("no arena"));
        }
        let (image, _manifest) = self.usable()?;
        let _store = self.store_lock(host::Flock::Shared);
        match arena::adopt(&image) {
            arena::Restore::Mapped => match image::restore::<T>(&self.key) {
                Ok((vm, carry)) => {
                    self.mark_use();
                    Ok((Box::new(vm), carry))
                }
                Err(reason) => Err(json!({"image": reason})),
            },
            failed => Err(json!({"image": format!("{failed:?}")})),
        }
    }

    /// The world's image, opened, and its manifest, when both hold: every
    /// record and the image's content.
    fn usable(&self) -> Result<(std::fs::File, Json), Json> {
        let manifest = self.valid_manifest()?;
        Ok((self.checked_image(&manifest, true)?, manifest))
    }

    /// The world's image and manifest once a build made them usable, for a
    /// launch that found them not for REASON: built here, holding the lock from its
    /// check through the spawn; or waited for while another builds. Without
    /// WAIT a builder is started, and the launch boots from source. The
    /// reason to boot from source otherwise: what these inputs left uncaptured, a
    /// transient failure not yet due a retry, or a failed or timed-out
    /// build.
    fn build_for(&self, reason: Json, builder_args: impl FnOnce() -> Vec<OsString>, wait: bool,
                 on_wait: impl FnOnce(&Json)) -> Result<(std::fs::File, Json), Json> {
        let mut reason = self.explained(reason);
        let first = reason.clone();
        let mut on_wait = Some(on_wait);
        let mut announce = || if let Some(f) = on_wait.take() { f(&first) };
        let lock = loop {
            if reason.get("uncaptured").is_some() { return Err(json!({"world": reason})) }
            if let Some(seconds) = self.retry_in() {
                return Err(json!({"world": reason, "retry_in": seconds}));
            }
            match self.try_lock() {
                Ok(Some(lock)) => break lock,
                Ok(None) if wait => {
                    // Another launch's builder runs: wait for it, then look
                    // at what it left.
                    announce();
                    if !self.wait_unlocked(BUILD_TIMEOUT) {
                        return Err(json!({"world": reason, "builder": "another builder still runs"}));
                    }
                    match self.usable() {
                        Ok(usable) => return Ok(usable),
                        Err(now) => reason = now,
                    }
                }
                Ok(None) => return Err(json!({"world": reason, "builder": "a builder runs"})),
                Err(e) => return Err(json!({"world": reason, "builder": e.to_string()})),
            }
        };
        // With the lock held, no builder runs: what one left is final.
        if let Ok(usable) = self.usable() {
            return Ok(usable);
        }
        let attempts = self.failures().map(|f| f.0);
        let published = self.publication();
        if wait {
            announce();
        }
        let child = match self.start_builder(builder_args(), lock) {
            Ok(child) => child,
            Err(e) => return Err(json!({"world": reason, "builder": e.to_string()})),
        };
        if !wait {
            let pid = child.id();
            let world = self.clone();
            // Reap it, whoever outlives whom, and count a failure it could
            // not record itself.
            std::thread::spawn(move || {
                let mut child = child;
                // HOST(block): waits for the child to end
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                let status = child.wait();
                world.note_builder_end(status.map_err(|e| e.to_string()).and_then(builder_status), attempts, published);
            });
            return Err(json!({"world": reason, "builder": pid}));
        }
        let ended = wait_bounded(child, BUILD_TIMEOUT);
        self.note_builder_end(ended.clone(), attempts, published);
        self.usable().map_err(|now| json!({"world": now, "builder": ended.err().unwrap_or_else(|| "built".into())}))
    }

    /// After a builder ended (ENDED, its status or why there is none):
    /// record a failure it could not record itself, unless it recorded one
    /// since ATTEMPTS or published since the manifest was PUBLISHED. A world
    /// it published is no builder failure even when it is stale already, its
    /// inputs changed while it built (a Lisp tree edited meanwhile): a later
    /// launch builds it again as it builds any stale world, with no backoff.
    ///
    /// A builder that succeeded and published nothing here built another
    /// world: it keys its own executable and libraries, and this process's
    /// differ (a wrapper such as valgrind preloads libraries its builder
    /// does not load). That is recorded as `another-key`, with the same
    /// backoff: each retry would find the builder's world and end again.
    fn note_builder_end(&self, ended: Result<String, String>, attempts: Option<u64>, published: Option<FileIdentity>) {
        let recorded = self.failures().map(|f| f.0) != attempts || self.publication() != published
            || self.usable().is_ok() || self.valid_manifest().is_err_and(|r| r.get("uncaptured").is_some());
        if !recorded {
            let _ = match ended {
                Ok(_) => self.record_failure("another-key", "the builder built its own key's world, not this one's: \
                    this process's executable or the libraries it loaded differ from the builder's"),
                Err(e) => self.record_failure("transient", &e),
            };
        }
    }

    /// The world's lock, if no builder holds it.
    fn try_lock(&self) -> std::io::Result<Option<std::fs::File>> {
        let _store = self.store_lock(host::Flock::Shared)?;
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        let file = host::open_store_file(self.file(".lock"), host::StoreOpen::Write { create: true, truncate: false })?;
        pause_for_test();
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        Ok(host::lock(&file, host::Flock::TryExclusive)?.then_some(file))
    }

    /// The store-wide lock, `STORE/store.lock`, taken as KIND and held
    /// while the file lives. Never deleted, so every process locks the same
    /// one. Every process holds it shared while it opens and locks a
    /// world's own lock or use file, or maps an image; `prune` and `reset`
    /// hold it exclusive while they unlink: no process is then between
    /// opening such a file and locking it.
    fn store_lock(&self, how: host::Flock) -> std::io::Result<std::fs::File> {
        lock_store(&self.store, how)
    }

    /// Wait up to TIMEOUT for the builder holding the lock to end: whether
    /// it did.
    fn wait_unlocked(&self, timeout: std::time::Duration) -> bool {
        let deadline = host::monotonic() + timeout;
        loop {
            match self.try_lock() {
                Ok(Some(_)) => return true,
                Ok(None) if host::monotonic() < deadline => std::thread::sleep(std::time::Duration::from_millis(50)),
                _ => return false,
            }
        }
    }

    /// Start a builder with ARGS, handing it LOCK as its standard input: in
    /// the pinned environment under the store, its output in `KEY.log`.
    ///
    /// The builder is spawned, never forked: a launch forks while its GPU
    /// thread may be unloading a Vulkan driver, and fork runs the driver's
    /// atfork handlers, which glibc unregisters only after the driver's
    /// destructors ran (NVIDIA's then lock a mutex that is gone, at NULL).
    /// With no pre_exec the standard library uses posix_spawn, which runs
    /// no handlers (`host::spawn_isolate` does the same).
    fn start_builder(&self, args: Vec<OsString>, lock: std::fs::File) -> std::io::Result<std::process::Child> {
        use std::os::unix::process::CommandExt;
        let pinned = self.pinned_dir()?;
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        let log = host::open_store_file(self.file(".log"), host::StoreOpen::Write { create: true, truncate: true })?;
        // A recipe that names `UNPINNED` builds in the launcher's whole
        // environment, in the directory it names: a session world, whose
        // recipe keys that environment itself (neomacs's init world).
        let unpinned = self.recipe.iter().find_map(|line| line.strip_prefix(UNPINNED)).map(PathBuf::from);
        let mut env = if unpinned.is_some() { host::env_snapshot() } else { pinned_env(&host::env_snapshot(), &pinned) };
        let cwd = unpinned.unwrap_or_else(|| pinned.join("cwd"));
        env.push((BUILD_ENV.into(), self.store.clone().into_os_string()));
        env.push((LOCK_ENV.into(), "0".into()));
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        let mut command = host::command(host::current_exe()?)?;
        // The builder holds the lock this process took, on its descriptor 0;
        // this one's copy closes once the builder runs.
        command.args(args).env_clear().envs(env).current_dir(cwd)
            // HOST(acquisition): duplicates the log descriptor for the child's output
            // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
            .stdin(lock).stdout(log.try_clone()?).stderr(log).process_group(0);
        // HOST(acquisition): starts the world builder's child
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        command.spawn()
    }

    /// The published manifest's identity: a publication renames a new file
    /// into place, so another identity means another publication.
    fn publication(&self) -> Option<FileIdentity> {
        use std::os::unix::fs::MetadataExt;
        let meta = host::metadata(&self.file(".json")).ok()?;
        Some(FileIdentity { device: meta.dev(), inode: meta.ino(), modified: (meta.mtime(), meta.mtime_nsec()) })
    }

    /// The transient failures recorded since the last success: how many,
    /// and when the last one was (seconds since the epoch).
    fn failures(&self) -> Option<(u64, u64)> {
        let text = host::read_store_file(self.file(".failed")).ok()?;
        let record: Json = serde_json::from_str(&text).ok()?;
        Some((record["attempts"].as_u64()?, record["at"].as_u64()?))
    }

    /// How many seconds until a transient failure is due a retry, if one is
    /// recorded and not yet due.
    fn retry_in(&self) -> Option<u64> {
        let (attempts, at) = self.failures()?;
        let wait = BACKOFF[(attempts.max(1) - 1).min(BACKOFF.len() as u64 - 1) as usize];
        (at + wait).checked_sub(now_seconds()).filter(|&left| left > 0)
    }

    /// Count a failure of KIND, ERROR, after those recorded.
    fn record_failure(&self, kind: &str, error: &str) -> std::io::Result<()> {
        let attempts = self.failures().map_or(0, |f| f.0) + 1;
        let record = json!({"kind": kind, "error": error, "attempts": attempts, "at": now_seconds()});
        self.publish(".failed", &serde_json::to_vec(&record).map_err(std::io::Error::other)?)
    }

    /// Hold `KEY.use` shared for this process's life, stamped with the time:
    /// the world is in use, and was just now (`prune`).
    fn mark_use(&self) {
        let Ok(_store) = self.store_lock(host::Flock::Shared) else { return };
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        if let Ok(file) = host::open_store_file(self.file(".use"), host::StoreOpen::Write { create: true, truncate: false }) {
            // HOST(escape): the usage marker's time, which pruning reads: metadata others see
            // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
            let _ = file.set_modified(host::clock());
            // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
            if host::lock(&file, host::Flock::TryShared).unwrap_or(false) {
                std::mem::forget(file);
            }
        }
    }

    /// The pinned table's directories, `STORE/p/{cwd,tmp,bin}`, empty and
    /// read-only (§5 step 1). They persist, so a record naming them holds.
    fn pinned_dir(&self) -> std::io::Result<PathBuf> {
        pinned_dirs(&self.store)
    }

    /// A builder, once it holds the lock: record in build mode. The builder
    /// reads what its user can; the host boundary records each read, and
    /// nothing it cannot capture reaches the image. The lock is held until
    /// the process exits.
    pub fn begin_build(&self) -> std::io::Result<()> {
        use std::os::fd::FromRawFd;
        // The launcher's lock, handed on; taking it again on the same open
        // file only confirms it.
        let handed = host::take_marker(LOCK_ENV).and_then(|fd| fd.to_str()?.parse::<i32>().ok());
        // Without one, the world's lock is opened and locked under the
        // store's, held until the flock is: `prune` cannot unlink it between.
        let mut store = None;
        let lock = match handed {
            // UNSAFE(a descriptor inherited by number has no safe owner: from_raw_fd is unsafe)
            // SAFETY: the launcher handed this process the world's lock at FD,
            // named in LOCK_ENV, which is read once and removed above, so no
            // other owner in this process holds it.
            Some(fd) => unsafe { std::fs::File::from_raw_fd(fd) },
            None => {
                store = Some(self.store_lock(host::Flock::Shared)?);
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                let lock = host::open_store_file(self.file(".lock"), host::StoreOpen::Write { create: true, truncate: false })?;
                pause_for_test();
                lock
            }
        };
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        if !host::lock(&lock, host::Flock::TryExclusive)? {
            return Err(std::io::Error::other("another builder holds the lock"));
        }
        drop(store);
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        host::close_on_exec(&lock)?;
        std::mem::forget(lock);
        self.remove_abandoned()?;
        let seed = self.key[..4].try_into().expect("4 bytes");
        host::enter_build(host::Pinned { clock: host::clock(), pid: 4242, seed });
        Ok(())
    }

    /// A session world's builder, once it holds the lock: as
    /// `begin_build`, but recording as a compile process does
    /// (`host::Mode::Record`): the facts it reads are keyed, its effects
    /// happen, and nothing is pinned or noted. What it captures is the
    /// state its recipe leaves, which the launch re-establishes for its own
    /// process (neomacs's init world).
    pub fn begin_recorded_build(&self) -> std::io::Result<()> {
        self.begin_build()?;
        let _ = host::leave_build();
        host::enter_record();
        Ok(())
    }

    /// A session world builder's end: publish VM with the records its
    /// recipe read (`begin_recorded_build`). A VM not at rest is recorded
    /// as not captured, so launches use no image until a record changes.
    /// KEEP picks the records a launch asks again: a recipe that keys
    /// the environment itself drops the environment's.
    pub fn finish_recorded_build<T: super::safe::SnapshotSafe + super::safe::Schema>(&self, vm: Vm, carry: T, keep: impl Fn(&Json) -> bool)
        -> Result<usize, String> {
        let records: Vec<Json> = host::leave_record().into_iter().filter(|r| keep(r)).collect();
        let trace = json!({"records": records, "uncaptured": []});
        match self.publish_world(vm, carry, &trace, json!({})) {
            Ok(len) => {
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                let _ = host::remove_file(self.file(".failed"));
                Ok(len)
            }
            Err(error) if error.starts_with("no world captured") => {
                let _ = self.record_uncaptured(&trace, json!([{"kind": "capture", "error": error}]));
                Err(error)
            }
            Err(error) => {
                let _ = self.record_failure("transient", &error);
                Err(error)
            }
        }
    }

    /// The manifest of a build that read TRACE, with LIVE_ENTRIES and EVENTS.
    fn manifest(&self, trace: &Json, uncaptured: Json, events: Json) -> Json {
        let records: Vec<&Json> = trace["records"].as_array().map(|r| r.iter().filter(|r| host::keyed(r)).collect()).unwrap_or_default();
        json!({"format": FORMAT, "key": hex(&self.key), "recipe": self.recipe,
               "records": records, "uncaptured": uncaptured, "events": events,
               "built": host::clock().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())})
    }

    /// Publish BYTES as this world's SUFFIX file, read-only.
    fn publish(&self, suffix: &str, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        let (temporary, mut file) = self.temporary(suffix)?;
        // HOST(escape): writes a world store file
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        file.write_all(bytes)?;
        read_only(&temporary)?;
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        host::rename(&temporary, self.file(suffix))
    }

    /// A builder's work once `begin_build` returned: STEPS, in build mode,
    /// give the VM, what the embedder carries beside it and the events to
    /// keep, and `finish_build` publishes them. The one owner of what a
    /// failure leaves: a step's failure is transient, retried after a while
    /// (`retry_in`), and `finish_build` records its own. The image's
    /// length, or the failure to report.
    pub fn build<T: super::safe::SnapshotSafe + super::safe::Schema>(&self, steps: impl FnOnce() -> Result<(Vm, T, Json), String>)
        -> Result<usize, String> {
        match steps() {
            Ok((vm, carry, events)) => self.finish_build(vm, carry, events),
            Err(error) => {
                let _ = host::leave_build();
                let _ = self.record_failure("transient", &error);
                Err(error)
            }
        }
    }

    /// Record what a build on its inputs could not capture, UNCAPTURED, with the records of
    /// TRACE: launches boot from source until a record changes.
    fn record_uncaptured(&self, trace: &Json, uncaptured: Json) -> std::io::Result<()> {
        let manifest = self.manifest(trace, uncaptured, json!({}));
        self.publish(".json", &serde_json::to_vec(&manifest).map_err(std::io::Error::other)?)
    }

    /// A new file for what will be published as SUFFIX: a unique name, so
    /// no file a builder left behind stands in its way.
    fn temporary(&self, suffix: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        host::temp_file(&self.file(&format!("{suffix}.XXXXXX")))
    }

    /// Remove what interrupted builders of this world left unpublished: its
    /// temporaries, read-only once they were written. Only the holder of
    /// the lock runs this, so no builder is still writing one.
    fn remove_abandoned(&self) -> std::io::Result<()> {
        let prefix = format!("{}.", hex(&self.key));
        for entry in host::read_dir(&self.store)? {
            let name = entry?.file_name();
            let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(&prefix)) else { continue };
            let temporary = match rest.split_once('.') {
                Some(("rwi" | "json", tail)) => tail == "new" || (tail.len() == 6 && tail.bytes().all(|b| b.is_ascii_alphanumeric())),
                _ => false,
            };
            if temporary {
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                host::remove_file(self.store.join(&name))?;
            }
        }
        Ok(())
    }

    /// The builder's end: check what startup read, then publish VM, with
    /// CARRY beside it, as this world's image, and EVENTS, what the recipe
    /// printed, in its manifest. A build that could not capture anything publishes its
    /// manifest only, so launches boot from source until its records
    /// change. The image's length.
    fn finish_build<T: super::safe::SnapshotSafe + super::safe::Schema>(&self, mut vm: Vm, carry: T, events: Json) -> Result<usize, String> {
        vm.world_check_inputs();
        // Kept to the end: whatever fails from here on is recorded with it.
        let trace = host::leave_build().ok_or("no world build was recording")?;
        if trace["uncaptured"].as_array().is_some_and(|r| !r.is_empty()) {
            self.record_uncaptured(&trace, trace["uncaptured"].clone()).map_err(|e| e.to_string())?;
            return Err(format!("world not captured: {}", trace["uncaptured"]));
        }
        match self.publish_world(vm, carry, &trace, events) {
            Ok(len) => {
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                let _ = host::remove_file(self.file(".failed"));
                Ok(len)
            }
            // A VM a capture cannot take is the VM's state, which the same inputs
            // make again; anything else (a full disk, an I/O error) may pass.
            Err(error) if error.starts_with("no world captured") => {
                let _ = self.record_uncaptured(&trace, json!([{"kind": "capture", "error": error}]));
                Err(error)
            }
            Err(error) => {
                let _ = self.record_failure("transient", &error);
                Err(error)
            }
        }
    }

    /// Capture VM and CARRY as this world's image and publish it with the
    /// manifest of TRACE and EVENTS: the image's length.
    fn publish_world<T: super::safe::SnapshotSafe + super::safe::Schema>(&self, mut vm: Vm, carry: T, trace: &Json, events: Json) -> Result<usize, String> {
        let mut manifest = self.manifest(trace, trace["uncaptured"].clone(), events);
        vm.world_lift();
        vm.world_normalize();
        // Dense, as `image::capture` requires.
        // REENTRY(collect_compacting, collector): a build's end: no engine runs, and the VM is all the image holds
        vm.collect_compacting();
        let (temporary, file) = self.temporary(".rwi").map_err(|e| e.to_string())?;
        let placed = image::capture(vm, carry, &file, self.key).and_then(|len| {
            // HOST(escape): forces a world store file's writes to disk: no inverse
            // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
            file.sync_all().map_err(|e| e.to_string())?;
            read_only(&temporary).map_err(|e| e.to_string())?;
            // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
            host::rename(&temporary, self.file(".rwi")).map_err(|e| e.to_string()).map(|()| len)
        });
        // An image not placed goes now: what it holds of a full store (in
        // memory, a tmpfs) is not to wait for the next build's sweep.
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        let len = placed.inspect_err(|_| { let _ = host::remove_file(&temporary); })?;
        // Hashed from the file as published, which also caches it.
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        let image = host::open_store_file(self.file(".rwi"), host::StoreOpen::Read).map_err(|e| e.to_string())?;
        let digest = file_digest(&self.store, &image, true).map_err(|e| e.to_string())?;
        manifest["image"] = json!(hex(&digest));
        self.publish(".json", &serde_json::to_vec(&manifest).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        Ok(len)
    }
}

/// A world unused this long is pruned (`prune`).
const UNUSED: u64 = 7 * 86400;
/// The most worlds, and bytes on disk, a store keeps beside those in use.
const MOST_WORLDS: usize = 3;
const MOST_BYTES: u64 = 4 << 30;

/// One world in a store, as `prune` sees it.
#[derive(Clone, Debug, PartialEq)]
struct Stored {
    key: String,
    /// Its family (`family`), which `prune_plan` bounds alone.
    family: String,
    /// When it was last used (seconds since the epoch).
    used: u64,
    /// Its files' size on disk.
    bytes: u64,
    /// A builder or a restored process holds it.
    busy: bool,
    /// It has a manifest and no image: what a build on its inputs could not
    /// capture, which keeps a launch from building it again.
    uncaptured: bool,
}

/// The worlds of WORLDS to delete, family by family (`plan_family`), each
/// keeping at most MOST beside those it must.
fn prune_plan(worlds: &[Stored], current: &str, now: u64, most: usize) -> Vec<String> {
    let mut families: Vec<&str> = worlds.iter().map(|w| w.family.as_str()).collect();
    families.sort_unstable();
    families.dedup();
    families.into_iter()
        .flat_map(|family| plan_family(&worlds.iter().filter(|w| w.family == family).cloned().collect::<Vec<_>>(), current, now, most))
        .collect()
}

/// The worlds of WORLDS, one family's, to delete, CURRENT's kept: those a
/// builder or a restored process holds are kept too, and the others, most
/// recently used first, while they were used within `UNUSED` and the family
/// stays within MOST worlds (`MOST_WORLDS` but for a test's) and
/// `MOST_BYTES` bytes. A manifest of what was not captured is
/// kept while it is within `UNUSED`, outside the bounds: forgotten, the
/// next launch would build its inputs again.
fn plan_family(worlds: &[Stored], current: &str, now: u64, most: usize) -> Vec<String> {
    let kept = |w: &&Stored| w.key == current || w.busy;
    let uncaptured = |w: &&Stored| w.uncaptured && !kept(w) && now.saturating_sub(w.used) <= UNUSED;
    let (mut count, mut bytes) = worlds.iter().filter(kept).fold((0, 0), |(c, b), w| (c + 1, b + w.bytes));
    let mut others: Vec<&Stored> = worlds.iter().filter(|w| !kept(w) && !uncaptured(w)).collect();
    others.sort_by(|a, b| b.used.cmp(&a.used).then_with(|| a.key.cmp(&b.key)));
    let mut delete = vec![];
    for world in others {
        if now.saturating_sub(world.used) <= UNUSED && count < most && bytes + world.bytes <= MOST_BYTES {
            count += 1;
            bytes += world.bytes;
        } else {
            delete.push(world.key.clone());
        }
    }
    delete
}

/// Whether NAME is a world's file in a store: a key, a dot and a suffix.
fn world_file(name: &str) -> Option<(&str, &str)> {
    let (key, suffix) = name.split_at_checked(64)?;
    (key.bytes().all(|b| b.is_ascii_hexdigit()) && suffix.starts_with('.')).then_some((key, &suffix[1..]))
}

/// Forget STORE's failure records: every world's transient failures and
/// manifests of what was not captured, so its next launch builds again. With EVERYTHING,
/// every world, the plans, the digest cache and the pinned table too,
/// leaving the marker and the store lock. Only a marked store is touched
/// (`checked_store`), and in it only regular files and real directories
/// with a store's names: no symlink is followed. How many it removed.
pub fn reset(store: &Path, everything: bool) -> std::io::Result<usize> {
    reset_in(store, everything, host::getenv("HOME").map(PathBuf::from).as_deref())
}

fn reset_in(store: &Path, everything: bool, home: Option<&Path>) -> std::io::Result<usize> {
    let store = &store_path(store)?;
    if host::symlink_metadata(store).is_err() { return Ok(0) }
    checked_store(store, home)?;
    let _store = lock_store(store, host::Flock::Exclusive)?;
    let mut removed = 0;
    for entry in host::read_dir(store)? {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = store.join(name);
        let uncaptured = || host::read_store_file(&path).ok()
            .and_then(|text| serde_json::from_str::<Json>(&text).ok())
            .is_some_and(|m| m["uncaptured"].as_array().is_some_and(|r| !r.is_empty()));
        // A world's lock or use file goes only when no process holds it.
        // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
        let held = |suffix: &str| ["lock", "use"].contains(&suffix) && host::open_store_file(&path, host::StoreOpen::Write { create: false, truncate: false })
            // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
            .is_ok_and(|file| !host::lock(&file, host::Flock::TryExclusive).unwrap_or(false));
        match world_file(name) {
            Some((_, suffix)) if regular(&path) && !held(suffix) && (everything || suffix == "failed" || (suffix == "json" && uncaptured())) => {
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                host::remove_file(&path)?;
                removed += 1;
            }
            _ => {}
        }
    }
    if everything {
        let ids = store.join("ids");
        if real_dir(&ids) {
            for entry in host::read_dir(&ids)? {
                let name = entry?.file_name().to_string_lossy().into_owned();
                if identity_entry(&name) && regular(&ids.join(&name)) {
                    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                    host::remove_file(ids.join(&name))?;
                    removed += 1;
                }
            }
        }
        let p = store.join("p");
        if real_dir(&p) {
            for name in ["cwd", "tmp", "bin"] {
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                if real_dir(&p.join(name)) && host::remove_dir(p.join(name)).is_ok() {
                    removed += 1;
                }
            }
        }
        let plans = store.join("plans");
        if real_dir(&plans) {
            for entry in host::read_dir(&plans)? {
                let name = entry?.file_name().to_string_lossy().into_owned();
                // The plans of the init layers Romacs once kept: a hex
                // digest and `.json`, or `.last.json`.
                let key = name.strip_suffix(".last.json").or_else(|| name.strip_suffix(".json"));
                let plan = key.is_some_and(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()));
                if plan && regular(&plans.join(&name)) {
                    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                    host::remove_file(plans.join(&name))?;
                    removed += 1;
                }
            }
        }
    }
    Ok(removed)
}

impl World {
    /// Bound the store: delete the worlds `prune_plan` gives up, holding
    /// each one's locks while its files go, and the digest cache's entries
    /// for files no kept world or executable is, once they are a week old.
    /// The worlds deleted.
    pub fn prune(&self) -> std::io::Result<Vec<String>> {
        self.prune_in(host::getenv("HOME").map(PathBuf::from).as_deref(), false, MOST_WORLDS)
    }

    /// `prune` within this world's family only: what a batch builder
    /// bounds, so it never deletes a GUI's world, however long unused.
    pub fn prune_family(&self) -> std::io::Result<Vec<String>> {
        self.prune_in(host::getenv("HOME").map(PathBuf::from).as_deref(), true, MOST_WORLDS)
    }

    /// `prune_family` keeping at most MOST worlds, this one among them, and
    /// those in use: a family whose worlds are large (neomacs's init world,
    /// a heap after a whole init file, ~830 MiB) keeps fewer.
    ///
    /// # Errors
    ///
    /// When the store cannot be read or a world's files removed.
    pub fn prune_family_keeping(&self, most: usize) -> std::io::Result<Vec<String>> {
        self.prune_in(host::getenv("HOME").map(PathBuf::from).as_deref(), true, most)
    }

    /// `prune_family` keeping no world beside this one and those in use: a
    /// test executable's (`for_test`), whose others are of the executables
    /// it was before it was rebuilt, which no process can restore.
    ///
    /// # Errors
    ///
    /// When the store cannot be read or a world's files removed.
    pub fn prune_family_to_current(&self) -> std::io::Result<Vec<String>> {
        self.prune_in(host::getenv("HOME").map(PathBuf::from).as_deref(), true, 0)
    }

    fn prune_in(&self, home: Option<&Path>, own_family: bool, most: usize) -> std::io::Result<Vec<String>> {
        use std::os::unix::fs::MetadataExt;
        checked_store(&self.store, home)?;
        // No process is between opening a world's lock or use file and
        // locking it while this is held: each lock below is as it is.
        let _store = self.store_lock(host::Flock::Exclusive)?;
        let mut files: std::collections::BTreeMap<String, Vec<(String, std::fs::Metadata)>> = Default::default();
        for entry in host::read_dir(&self.store)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some((key, _)) = world_file(&name) && let Ok(meta) = host::symlink_metadata(entry.path())
                && meta.file_type().is_file()
            {
                files.entry(key.to_owned()).or_default().push((name, meta));
            }
        }
        let held = |path: PathBuf| -> bool {
            // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
            host::open_store_file(&path, host::StoreOpen::Write { create: false, truncate: false })
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                .is_ok_and(|file| !host::lock(&file, host::Flock::TryExclusive).unwrap_or(false))
        };
        let worlds: Vec<Stored> = files.iter().map(|(key, files)| Stored {
            key: key.clone(),
            family: self.family(key),
            used: files.iter().filter(|(n, _)| [".use", ".json", ".rwi"].iter().any(|s| n.ends_with(s))).map(|(_, m)| m.mtime().max(0) as u64).max().unwrap_or(0),
            bytes: files.iter().map(|(_, m)| m.blocks() * 512).sum(),
            busy: held(self.store.join(format!("{key}.lock"))) || held(self.store.join(format!("{key}.use"))),
            uncaptured: files.iter().any(|(n, _)| n.ends_with(".json")) && !files.iter().any(|(n, _)| n.ends_with(".rwi")),
        }).collect();
        let current = hex(&self.key);
        let mine = self.family(&current);
        let worlds: Vec<Stored> = worlds.into_iter().filter(|w| !own_family || w.family == mine).collect();
        let mut deleted = vec![];
        for key in prune_plan(&worlds, &current, now_seconds(), most) {
            // Taken now, these say no builder or restored process came since.
            let locks: Vec<std::fs::File> = ["lock", "use"].iter()
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                .filter_map(|s| host::open_store_file(self.store.join(format!("{key}.{s}")), host::StoreOpen::Write { create: false, truncate: false }).ok())
                .collect();
            // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
            if locks.iter().any(|f| !host::lock(f, host::Flock::TryExclusive).unwrap_or(false)) { continue }
            for (name, _) in &files[&key] {
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                host::remove_file(self.store.join(name))?;
            }
            deleted.push(key);
        }
        // The digest cache: the executable's entry, and each kept image's.
        let mut referenced: std::collections::HashSet<String> = Default::default();
        referenced.extend(host::metadata(own_executable()).ok().map(|m| identity_name(&m)));
        for key in files.keys().filter(|k| !deleted.contains(k)) {
            referenced.extend(host::metadata(self.store.join(format!("{key}.rwi"))).ok().map(|m| identity_name(&m)));
        }
        if real_dir(&self.store.join("ids")) && let Ok(entries) = host::read_dir(self.store.join("ids")) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let old = host::symlink_metadata(entry.path())
                    .is_ok_and(|m| m.file_type().is_file() && now_seconds().saturating_sub(m.mtime().max(0) as u64) > UNUSED);
                if old && identity_entry(&name) && !referenced.contains(&name) {
                    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                    host::remove_file(entry.path())?;
                }
            }
        }
        Ok(deleted)
    }
}

impl World {
    /// The family of the world KEY names in this store: this world's own,
    /// whose manifest a build may not have published yet, or its manifest
    /// recipe's (none without a manifest). A GUI's worlds and a batch
    /// session's, one per locale or HOME it ran under, are pruned apart, so
    /// neither evicts the other's.
    fn family(&self, key: &str) -> String {
        if key == hex(&self.key) { return family(self.recipe.iter().map(String::as_str)); }
        let Ok(text) = host::read_store_file(self.store.join(format!("{key}.json"))) else { return String::new() };
        let manifest: Json = serde_json::from_str(&text).unwrap_or_default();
        family(manifest["recipe"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Json::as_str))
    }
}

impl World {
    /// REASON, why this world is not usable, with the store's nearest world
    /// when its manifest is missing (`nearest`): a miss says which recipe
    /// line differed.
    fn explained(&self, mut reason: Json) -> Json {
        if reason.get("missing").is_some() && let Some(nearest) = self.nearest() {
            reason["nearest"] = nearest;
        }
        reason
    }

    /// For a world this store lacks: of the `NEAREST_LOOKED` worlds it
    /// published last, the latest of this one's family whose recipe differs
    /// from this one's in the fewest lines, with its key and those lines
    /// (`recipe_differences`); when none differ, the executable or the
    /// libraries it loaded did. None when the store holds no such world.
    fn nearest(&self) -> Option<Json> {
        use std::os::unix::fs::MetadataExt;
        let own = hex(&self.key);
        let mut published: Vec<(i64, String)> = host::read_dir(&self.store).ok()?.flatten().filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let (key, suffix) = world_file(&name)?;
            let meta = host::symlink_metadata(entry.path()).ok().filter(|m| m.file_type().is_file())?;
            (suffix == "json" && key != own).then(|| (meta.mtime(), key.to_owned()))
        }).collect();
        published.sort_unstable_by(|a, b| b.cmp(a));
        let now: Vec<&str> = self.recipe.iter().map(String::as_str).collect();
        let mine = family(now.iter().copied());
        let (lines, key) = published.into_iter().take(NEAREST_LOOKED).filter_map(|(_, key)| {
            let manifest: Json = serde_json::from_str(&host::read_store_file(self.store.join(format!("{key}.json"))).ok()?).ok()?;
            let was: Vec<&str> = manifest["recipe"].as_array()?.iter().filter_map(Json::as_str).collect();
            (family(was.iter().copied()) == mine).then(|| (recipe_differences(&was, &now), key))
        }).min_by_key(|(lines, _)| lines.len())?;
        let differs = if lines.is_empty() { json!("the executable or the libraries it loaded") } else { json!(lines) };
        Some(json!({"key": key, "differs": differs}))
    }
}

/// How many of the worlds a store published last a miss looks at
/// (`World::nearest`): each manifest is read whole.
const NEAREST_LOOKED: usize = 8;

/// The lines in which recipe WAS and recipe NOW differ, each paired with
/// the other's line of its name (its first word) when there is one:
/// `{"was": LINE, "now": LINE}`, null for the side that lacks it.
fn recipe_differences(was: &[&str], now: &[&str]) -> Vec<Json> {
    let name = |line: &str| line.split(' ').next().unwrap_or_default().to_owned();
    let gone: Vec<&str> = was.iter().copied().filter(|line| !now.contains(line)).collect();
    let added: Vec<&str> = now.iter().copied().filter(|line| !was.contains(line)).collect();
    let paired = gone.iter().map(|line| json!({"was": line, "now": added.iter().find(|new| name(new) == name(line))}));
    let alone = added.iter().filter(|new| !gone.iter().any(|line| name(line) == name(new))).map(|new| json!({"was": null, "now": new}));
    paired.chain(alone).collect()
}

/// The lines of RECIPE that say which consumer, launch and executable a
/// world is for: its family.
fn family<'a>(recipe: impl Iterator<Item = &'a str>) -> String {
    // A session world's home (`UNPINNED`) is its own family: one user's or
    // one config's worlds never evict another's.
    recipe.filter(|line| ["consumer ", "launch ", "exe ", UNPINNED].iter().any(|p| line.starts_with(p))).collect::<Vec<_>>().join("\n")
}

/// STORE's store-wide lock (`World::store_lock`), taken as KIND.
fn lock_store(store: &Path, how: host::Flock) -> std::io::Result<std::fs::File> {
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    let file = host::open_store_file(store.join(STORE_LOCK), host::StoreOpen::Write { create: true, truncate: false })?;
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    if !host::lock(&file, how)? {
        return Err(std::io::ErrorKind::WouldBlock.into());
    }
    Ok(file)
}

/// A test's hook between opening a world's lock and locking it: with
/// ROMACS_WORLD_TEST_PAUSE_LOCK=DIR, say so in DIR/paused and wait for
/// DIR/resume. Only under the `test-hooks` feature, which only test
/// targets enable; a shipped binary has no such hook.
#[cfg(not(feature = "test-hooks"))]
fn pause_for_test() {}

#[cfg(feature = "test-hooks")]
fn pause_for_test() {
    let Some(dir) = host::getenv("ROMACS_WORLD_TEST_PAUSE_LOCK").map(PathBuf::from) else { return };
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    let _ = host::write_store_file(dir.join("paused"), b"");
    let deadline = host::monotonic() + std::time::Duration::from_secs(60);
    while !host::probe(host::Probe::Exists, dir.join("resume")) && host::monotonic() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// The clock, in seconds since the epoch.
fn now_seconds() -> u64 {
    host::clock().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Wait for CHILD for up to TIMEOUT: its status, or why there is none, after
/// killing it at the deadline.
fn wait_bounded(mut child: std::process::Child, timeout: std::time::Duration) -> Result<String, String> {
    let deadline = host::monotonic() + timeout;
    loop {
        // HOST(take): reaps a finished child without blocking: its exit is consumed
        match child.try_wait() {
            Ok(Some(status)) => return builder_status(status),
            Ok(None) if host::monotonic() < deadline => std::thread::sleep(std::time::Duration::from_millis(50)),
            Ok(None) => {
                // HOST(escape): kills the child: a signal another process receives
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                let _ = child.kill();
                // HOST(block): waits for the child to end
                // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
                let _ = child.wait();
                return Err(format!("the builder ran past {} s and was killed", timeout.as_secs()));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// A builder's exit STATUS: its text on success, else why it failed.
fn builder_status(status: std::process::ExitStatus) -> Result<String, String> {
    if status.success() { Ok(status.to_string()) } else { Err(format!("the builder ended: {status}")) }
}

/// Make the file at PATH readable by its owner only, as a published world's
/// files are (§9.2).
fn read_only(path: &Path) -> std::io::Result<()> {
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(std::io::Error::other)?;
    // HOST(thread): the world store's launcher side, which runs before any segment (romacs-vm-gui's main.rs, batch.rs)
    host::chmod(&path, 0o400, false)
}

/// The builder's environment: INVOKING without its per-process names, which
/// the pinned table under P supplies (§5 step 1). Keyed names keep their
/// values.
pub fn pinned_env(invoking: &[(OsString, OsString)], p: &Path) -> Vec<(OsString, OsString)> {
    let pinned = [
        ("PWD", p.join("cwd")), ("TMPDIR", p.join("tmp")), ("TMP", p.join("tmp")),
        ("TEMP", p.join("tmp")), ("PATH", p.join("bin")), ("TERM", PathBuf::from("dumb")),
    ];
    invoking.iter()
        .filter(|(name, _)| !host::P_ENV.iter().any(|p| name == p))
        .cloned()
        .chain(pinned.map(|(name, value)| (OsString::from(name), value.into_os_string())))
        .collect()
}

#[cfg(test)]
mod tests {
    /// The Lisp a world read keys compiled Lisp by its content, wherever
    /// the tree lies: a file changed in place, or a read that now fails,
    /// changes the digest, and the same files under another root do not.
    #[test]
    fn a_worlds_lisp_digest_is_its_files_content_relative_to_the_tree() {
        let manifest = |root: &str, result: serde_json::Value| serde_json::json!({"records": [
            {"kind": "file-read", "path": format!("{root}/lisp/subr.el"), "result": result},
            {"kind": "probe", "path": format!("{root}/etc"), "result": "ok"}]});
        let read = |sha: &str| serde_json::json!({"len": 3, "sha256": sha});
        let at = |root: &str| vec![std::path::PathBuf::from(root)];
        let a = super::lisp_digest(&manifest("/a/tree", read("11")), &at("/a/tree")).unwrap();
        assert_eq!(a, super::lisp_digest(&manifest("/b/c/tree", read("11")), &at("/b/c/tree")).unwrap());
        assert_ne!(a, super::lisp_digest(&manifest("/a/tree", read("22")), &at("/a/tree")).unwrap());
        assert_ne!(a, super::lisp_digest(&manifest("/a/tree", serde_json::json!({"errno": 2})), &at("/a/tree")).unwrap());
    }
    use super::*;

    /// A world's file reads are asked by their stat first: a file read once
    /// and holding is not read again while its stat stands (the digest
    /// cache's `read-` entry vouches for it, and an installation's store is
    /// never written), and a changed file is read and found stale.
    #[test]
    fn a_worlds_file_reads_are_asked_by_their_stat_first() {
        let store = marked_store("stat-first");
        let file = store.join("subr.el");
        std::fs::write(&file, "(defmacro m () 1)").unwrap();
        // A file changed within RACY_SECONDS is read again each time, its stat not trusted yet.
        std::thread::sleep(std::time::Duration::from_secs(RACY_SECONDS + 1));
        let record = |sha: String| serde_json::json!({"kind": "file-read", "path": file.to_str().unwrap(),
                                                      "result": {"len": 17, "sha256": sha}});
        let sha = hex(&sha256(b"(defmacro m () 1)"));
        let world = World { store: store.clone(), key: [0x5a; 32], recipe: vec![] };
        std::fs::write(world.file(".json"), serde_json::json!({"records": [record(sha.clone())]}).to_string()).unwrap();
        let entry = || world.read_entry(&std::fs::metadata(&file).unwrap());
        assert!(world.checked_manifest(false, None).is_ok());
        assert!(!entry().exists(), "an installation's store is not written");
        assert!(world.valid_manifest().is_ok());
        assert_eq!(std::fs::read_to_string(entry()).unwrap(), sha);
        assert!(identity_entry(&entry().file_name().unwrap().to_string_lossy()), "prune and reset know the entry");
        // The entry vouches for the file while its stat stands: a manifest
        // naming other content holds, which only a read would contradict.
        std::fs::write(world.file(".json"), serde_json::json!({"records": [record("00".repeat(32))]}).to_string()).unwrap();
        std::fs::write(entry(), "00".repeat(32)).unwrap();
        assert!(world.valid_manifest().is_ok());
        // A changed file changes its stat: it is read, and the world is stale.
        std::fs::write(world.file(".json"), serde_json::json!({"records": [record(sha)]}).to_string()).unwrap();
        std::fs::write(&file, "(defmacro m () 2)").unwrap();
        assert!(world.valid_manifest().is_err_and(|why| why.get("stale").is_some()));
        // A file read and holding, but changed within RACY_SECONDS, is not
        // vouched for: its stat is not trusted yet.
        std::fs::write(world.file(".json"), serde_json::json!({"records": [record(hex(&sha256(b"(defmacro m () 2)")))]}).to_string()).unwrap();
        assert!(world.valid_manifest().is_ok());
        assert!(!entry().exists(), "a file changed within RACY_SECONDS is not vouched for");
        // A probe is asked directly, once however often the build asked it:
        // an absent file made since is a stale world.
        let absent = store.join("absent.el");
        let probe = serde_json::json!({"kind": "probe", "probe": "IsFile", "path": absent.to_str().unwrap(), "result": false});
        let site = |line: u32| { let mut p = probe.clone(); p["site"] = serde_json::json!({"line": line}); p };
        std::fs::write(&file, "(defmacro m () 1)").unwrap();
        std::fs::write(world.file(".json"), serde_json::json!({"records": [site(1), site(2)]}).to_string()).unwrap();
        assert!(world.valid_manifest().is_ok());
        std::fs::write(&absent, "").unwrap();
        assert!(world.valid_manifest().is_err_and(|why| why.get("stale").is_some()));
        let _ = std::fs::remove_dir_all(&store);
    }

    /// A world's digest is its own store's manifest, checked: another
    /// store's stale world under the same key gives none, nor does this
    /// store's manifest published again stale. A process that restored a
    /// world keys by that world's own manifest (`lisp_digest`): after a
    /// preloaded file changed and a valid world was published again, the
    /// restored world's digest is not the new one's, so what it compiles
    /// is never found by a loader of the new world.
    #[test]
    fn a_worlds_digest_is_its_own_checked_manifest_or_the_restored_one() {
        let (a, b) = (marked_store("digest-a"), marked_store("digest-b"));
        let file = b.join("subr.el");
        std::fs::write(&file, "x").unwrap();
        let manifest = |sha: String| serde_json::json!({"records": [{"kind": "file-read", "path": file.to_str().unwrap(),
                                                                    "result": {"len": 1, "sha256": sha}}]});
        let publish = |world: &World, text: String| {
            let staged = world.store.join("staged.json");
            std::fs::write(&staged, text).unwrap();
            std::fs::rename(&staged, world.file(".json")).unwrap();
        };
        let key = [0x6b; 32];
        let (in_a, in_b) = (World { store: a.clone(), key, recipe: vec![] }, World { store: b.clone(), key, recipe: vec![] });
        let restored = manifest(hex(&sha256(b"x")));
        publish(&in_b, restored.to_string());
        publish(&in_a, manifest("00".repeat(32)).to_string());
        let roots = [b.clone()];
        assert_eq!(in_b.lisp_files_digest(&roots, &[]), lisp_digest(&restored, &roots));
        assert!(in_a.lisp_files_digest(&roots, &[]).is_none(), "another store's stale world, same key");
        publish(&in_b, manifest("00".repeat(32)).to_string());
        assert!(in_b.lisp_files_digest(&roots, &[]).is_none(), "the same store's manifest published again, stale");
        // The restored world's preloaded file changes, and a valid world is published again.
        std::fs::write(&file, "y").unwrap();
        publish(&in_b, manifest(hex(&sha256(b"y"))).to_string());
        let published = in_b.lisp_files_digest(&roots, &[]);
        assert!(published.is_some());
        assert_ne!(lisp_digest(&restored, &roots), published, "the restored world keys as the new one");
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    /// The digest asks a world's environment records of the environment of
    /// the processes that restore it, not of the asking process's: a
    /// compile world, built where no LOGNAME is set, holds for a session
    /// that has one. A launch's own check still asks its own environment.
    #[test]
    fn a_worlds_digest_asks_its_environment_records_of_the_given_environment() {
        let store = marked_store("digest-env");
        let file = store.join("subr.el");
        std::fs::write(&file, "x").unwrap();
        // A name no test process has, recorded with a value.
        let name = "ROMACS_TEST_DIGEST_ENV_NAME";
        let world = World { store: store.clone(), key: [0x5e; 32], recipe: vec![] };
        std::fs::write(world.file(".json"), serde_json::json!({"records": [
            {"kind": "file-read", "path": file.to_str().unwrap(), "result": {"len": 1, "sha256": hex(&sha256(b"x"))}},
            {"kind": "env", "form": "initial", "name": name, "value": "compile", "site": "x.el:1"}]}).to_string()).unwrap();
        let roots = [store.clone()];
        let compile = [(OsString::from("LANG"), OsString::from("C.UTF-8")), (OsString::from(name), OsString::from("compile"))];
        assert!(world.lisp_files_digest(&roots, &compile).is_some(), "the compile environment's value holds");
        assert!(world.lisp_files_digest(&roots, &compile[..1]).is_none(), "the name unset there: stale");
        let other = [(OsString::from(name), OsString::from("session"))];
        assert!(world.lisp_files_digest(&roots, &other).is_none(), "another value: stale");
        assert!(world.valid_manifest().is_err_and(|why| why.get("stale").is_some()), "a launch asks its own environment");
        let _ = std::fs::remove_dir_all(&store);
    }

    /// A world built over a tree holds over a copy of it, whose files have
    /// other inodes: a stat record is kept by what the file holds and its
    /// times, not by where it lies. Another mtime is a stale world.
    #[test]
    fn a_world_holds_over_a_copy_of_the_files_it_stat() {
        use std::os::unix::fs::MetadataExt;
        let store = marked_store("copied-stat");
        let file = store.join("subr.el");
        std::fs::write(&file, "x").unwrap();
        let meta = std::fs::metadata(&file).unwrap();
        let stat = |ino: u64, mtime: i64| serde_json::json!({"kind": "probe", "path": file.to_str().unwrap(), "probe": "stat",
            "result": {"mode": meta.mode(), "len": meta.len(), "mtime": [mtime, meta.mtime_nsec()], "dev": meta.dev(), "ino": ino,
                       "nlink": meta.nlink(), "uid": meta.uid(), "gid": meta.gid()}});
        let world = World { store: store.clone(), key: [0x3c; 32], recipe: vec![] };
        let publish = |record: serde_json::Value| std::fs::write(world.file(".json"), serde_json::json!({"records": [record]}).to_string()).unwrap();
        publish(stat(meta.ino() + 1, meta.mtime()));
        assert!(world.valid_manifest().is_ok(), "another inode: the same file, copied");
        publish(stat(meta.ino(), meta.mtime() + 1));
        assert!(world.valid_manifest().is_err_and(|why| why.get("stale").is_some()), "another mtime: stale");
        let _ = std::fs::remove_dir_all(&store);
    }

    /// Two listings of one directory are two facts: one stopped before any
    /// entry (a count of 0) and one complete. An entry made since is a
    /// stale world, though the first still holds.
    #[test]
    fn two_listings_of_a_directory_are_each_asked() {
        let store = marked_store("listings");
        let dir = store.join("lib");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.el"), "").unwrap();
        let listing = |names: Vec<&str>, terminal: &str| serde_json::json!({"kind": "dir-list", "path": dir.to_str().unwrap(),
                                                                          "open": "ok", "names": names, "terminal": terminal});
        let world = World { store: store.clone(), key: [0x7c; 32], recipe: vec![] };
        std::fs::write(world.file(".json"), serde_json::json!({"records": [listing(vec![], "stopped"), listing(vec!["a.el"], "end")]})
                       .to_string()).unwrap();
        assert!(world.valid_manifest().is_ok());
        std::fs::write(dir.join("b.el"), "").unwrap();
        assert!(world.valid_manifest().is_err_and(|why| why.get("stale").is_some()));
        let _ = std::fs::remove_dir_all(&store);
    }

    /// Build a shared library at OUT from SOURCE with ARGS, or None when no
    /// C compiler is here.
    fn build(dir: &Path, name: &str, source: &str, args: &[&str]) -> PathBuf {
        let c = dir.join(format!("{name}.c"));
        std::fs::write(&c, source).unwrap();
        let out = dir.join(format!("{name}.so"));
        let status = std::process::Command::new("cc").args(["-shared", "-fPIC", "-O1", "-o"]).arg(&out).arg(&c).args(args)
            .status().expect("cc runs");
        assert!(status.success());
        out
    }

    /// Load PATH and the library as this process mapped it.
    fn load(path: &Path) -> arena::Library {
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // UNSAFE(loading a library runs its initializers: dlopen has no safe form)
        // SAFETY: the library is one this test just built from a few lines of C
        // with no initializers, and it is never unloaded.
        assert!(!unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) }.is_null(), "{}", path.display());
        // UNSAFE(a library's mapped headers are memory no type owns)
        // SAFETY: nothing dlcloses it, so it stays loaded.
        unsafe { arena::find_library(&name) }.expect("loaded")
    }

    /// The old identity of a library without a build-id: its executable
    /// segments only.
    fn code_only(library: &arena::Library, path: &Path) -> u128 {
        let file = std::fs::read(path).unwrap();
        let headers = |i: usize| {
            let at = |o: usize, n: usize| { let mut b = [0u8; 8]; b[..n].copy_from_slice(&file[o..o + n]); u64::from_le_bytes(b) as usize };
            let h = at(0x20, 8) + i * at(0x36, 2);
            (at(h, 4), at(h + 4, 4), at(h + 8, 8), at(h + 0x20, 8))
        };
        let count = u16::from_le_bytes([file[0x38], file[0x39]]) as usize;
        let _ = library;
        segments_hash((0..count).map(headers).filter(|&(kind, flags, _, _)| kind == 1 && flags & 1 != 0)
            .map(|(_, _, offset, size)| (offset as u64, &file[offset..offset + size])))
    }

    /// A fresh store for test NAME, as `private_store` makes one.
    fn marked_store(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("romacs-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        private_store(&dir).unwrap();
        dir
    }

    #[test]
    fn reset_and_prune_touch_only_a_marked_private_store_and_follow_no_symlink() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let world = |store: &Path| World { store: store.to_owned(), key: [0xaa; 32], recipe: vec![] };
        let key = "b".repeat(64);
        // Without the marker: refused, every file left.
        let plain = std::env::temp_dir().join(format!("romacs-store-{}-plain", std::process::id()));
        let _ = std::fs::remove_dir_all(&plain);
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(plain.join(format!("{key}.failed")), "{}").unwrap();
        assert!(reset_in(&plain, true, None).is_err());
        assert!(world(&plain).prune_in(None, false, MOST_WORLDS).is_err());
        assert!(plain.join(format!("{key}.failed")).exists());
        // Marked and the user's, but open to others: made private, then reset.
        let open = marked_store("open");
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(reset_in(&open, true, None).is_ok());
        assert_eq!(std::fs::metadata(&open).unwrap().permissions().mode() & 0o777, 0o700);
        // The home directory, marked by its user: used, with a warning,
        // and never made private.
        let home = marked_store("home");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(reset_in(&home, true, Some(&home)).is_ok());
        assert!(world(&home).prune_in(Some(&home), false, MOST_WORLDS).is_ok());
        assert_eq!(std::fs::metadata(&home).unwrap().permissions().mode() & 0o777, 0o755);
        // The root, unmarked, is no store.
        assert!(reset_in(Path::new("/"), true, None).is_err());
        // Symlinks: never followed, their targets intact.
        let outside = std::env::temp_dir().join(format!("romacs-store-{}-outside", std::process::id()));
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(outside.join("cwd")).unwrap();
        std::fs::write(outside.join("1-2-3-4.5-6.7"), "00").unwrap();
        std::fs::write(outside.join("precious"), "mine").unwrap();
        let store = marked_store("links");
        symlink(&outside, store.join("ids")).unwrap();
        symlink(&outside, store.join("p")).unwrap();
        symlink(outside.join("precious"), store.join(format!("{key}.rwi"))).unwrap();
        std::fs::write(store.join(format!("{key}.json")), "{}").unwrap();
        assert_eq!(reset_in(&store, true, None).unwrap(), 1, "only the regular world file");
        assert!(outside.join("1-2-3-4.5-6.7").exists() && outside.join("cwd").exists());
        assert_eq!(std::fs::read_to_string(outside.join("precious")).unwrap(), "mine");
        assert!(!store.join(format!("{key}.json")).exists() && store.join(MARKER).exists());
        world(&store).prune_in(None, false, MOST_WORLDS).unwrap();
        assert_eq!(std::fs::read_to_string(outside.join("precious")).unwrap(), "mine");
        for dir in [plain, open, home, outside, store] {
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A store directory is made, or found made as a directory; a file or a
    /// symlink in its place is refused, not taken for one.
    #[test]
    fn a_store_subdirectory_is_made_or_found_but_never_a_file_or_a_link() {
        let root = std::env::temp_dir().join(format!("romacs-store-{}-subdir", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let made = root.join("made");
        subdir(&made, 0o700).unwrap();
        subdir(&made, 0o700).unwrap();
        assert!(made.is_dir());
        std::fs::write(root.join("file"), "").unwrap();
        assert_eq!(subdir(&root.join("file"), 0o700).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        std::os::unix::fs::symlink(&made, root.join("link")).unwrap();
        assert_eq!(subdir(&root.join("link"), 0o700).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        // The pinned directories, as a builder and the GNU trace runner make
        // them: a regular file at `p/cwd` is an error, not a directory.
        let base = root.join("base");
        std::fs::create_dir_all(base.join("p")).unwrap();
        std::fs::write(base.join("p/cwd"), "").unwrap();
        assert_eq!(pinned_dirs(&base).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        std::fs::remove_file(base.join("p/cwd")).unwrap();
        assert_eq!(pinned_dirs(&base).unwrap(), base.join("p"));
        assert!(["cwd", "tmp", "bin"].iter().all(|name| base.join("p").join(name).is_dir()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_store_path_is_absolute_and_takes_dot_and_dot_dot_by_name() {
        let cwd = host::current_dir().unwrap();
        assert_eq!(store_path(Path::new("/a/./b/../c/")).unwrap(), Path::new("/a/c"));
        assert_eq!(store_path(Path::new("/../a")).unwrap(), Path::new("/a"));
        assert_eq!(store_path(Path::new("worlds")).unwrap(), cwd.join("worlds"));
        let up: PathBuf = cwd.components().skip(1).map(|_| "..").collect();
        assert_eq!(store_path(&up.join("x/y")).unwrap(), Path::new("/x/y"));
    }

    #[test]
    fn a_store_is_reached_only_through_directories_no_one_else_may_replace() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = std::env::temp_dir().join(format!("romacs-store-{}-ancestors", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mode = |dir: &Path, mode: u32| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        mode(&root, 0o700);
        // Missing parents are made private, whatever the umask allows.
        let made = root.join("made/a/b/store");
        private_store(&made).unwrap();
        for dir in [root.join("made"), root.join("made/a"), root.join("made/a/b"), made.clone()] {
            assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o7777, 0o700, "{}", dir.display());
        }
        // An ancestor others may write, and not sticky: refused, nothing made.
        let shared = root.join("shared");
        std::fs::create_dir(&shared).unwrap();
        mode(&shared, 0o770);
        let error = private_store(&shared.join("store")).unwrap_err().to_string();
        assert!(error.contains("writable by others"), "{error}");
        assert!(!shared.join("store").exists());
        mode(&shared, 0o702);
        assert!(private_store(&shared.join("store")).is_err());
        assert!(!shared.join("store").exists());
        // A sticky one, as /tmp is: others may not replace what is ours.
        let sticky = root.join("sticky");
        std::fs::create_dir(&sticky).unwrap();
        mode(&sticky, 0o1777);
        private_store(&sticky.join("store")).unwrap();
        assert!(checked_store(&sticky.join("store"), None).is_ok());
        // A symlinked ancestor: refused, and nothing made at its target.
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        mode(&elsewhere, 0o700);
        symlink(&elsewhere, root.join("linked")).unwrap();
        let error = private_store(&root.join("linked/store")).unwrap_err().to_string();
        assert!(error.contains("symlink"), "{error}");
        assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
        // Nor are reset and prune led through one to a real store.
        private_store(&elsewhere.join("store")).unwrap();
        assert!(reset_in(&root.join("linked/store"), true, None).is_err());
        assert!(World { store: root.join("linked/store"), key: [0; 32], recipe: vec![] }.prune_in(None, false, MOST_WORLDS).is_err());
        assert!(elsewhere.join("store").join(MARKER).exists());
        mode(&shared, 0o700);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Launches that start at once on a new store each find it a store:
    /// one marks it, the others read its marker once written. Its failure
    /// on btrfs, whose reader of a directory sees only the entries it had
    /// when opened, was a temporary directory there (the train's).
    #[test]
    fn a_new_store_opened_at_once_by_many_is_marked_once() {
        let store = std::env::temp_dir().join(format!("romacs-store-{}-at-once", std::process::id()));
        let _ = std::fs::remove_dir_all(&store);
        let start = std::sync::Barrier::new(16);
        let opened: Vec<std::io::Result<()>> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..16).map(|_| scope.spawn(|| { start.wait(); private_store(&store) })).collect();
            threads.into_iter().map(|thread| thread.join().unwrap()).collect()
        });
        let marker = std::fs::read_to_string(store.join(MARKER));
        let _ = std::fs::remove_dir_all(&store);
        assert!(opened.iter().all(Result::is_ok), "{}: {opened:?}", store.display());
        assert_eq!(marker.unwrap(), MARKER_TEXT);
    }

    /// A build whose image cannot be written or placed leaves no image
    /// behind in the store: here no image is captured, as this test process's
    /// heap is not a builder's arena.
    #[test]
    fn an_image_not_placed_is_removed() {
        let store = std::env::temp_dir().join(format!("romacs-store-{}-unplaced", std::process::id()));
        let _ = std::fs::remove_dir_all(&store);
        private_store(&store).unwrap();
        let world = World { store: store.clone(), key: [7; 32], recipe: vec![] };
        let error = world.publish_world(Vm::new(), (), &json!({"uncaptured": []}), json!({})).unwrap_err();
        assert!(error.contains("arena"), "{error}");
        let left: Vec<String> = std::fs::read_dir(&store).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".rwi")).collect();
        let _ = std::fs::remove_dir_all(&store);
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_store_is_made_only_where_nothing_is_and_kept_only_with_a_valid_marker() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = |name: &str| {
            let dir = std::env::temp_dir().join(format!("romacs-store-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            dir
        };
        let private = |dir: &Path| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        // Nothing there, or an empty directory: made a store.
        let fresh = dir("fresh");
        private_store(&fresh).unwrap();
        assert_eq!(std::fs::read_to_string(fresh.join(MARKER)).unwrap(), MARKER_TEXT);
        let empty = dir("empty");
        private(&empty);
        private_store(&empty).unwrap();
        assert!(checked_store(&empty, None).is_ok());
        // A directory holding anything without the marker, even only names
        // a store would have: refused, untouched.
        let unmarked = dir("unmarked");
        private(&unmarked);
        std::fs::write(unmarked.join(format!("{}.notes", "a".repeat(64))), "mine").unwrap();
        assert!(private_store(&unmarked).is_err());
        assert!(!unmarked.join(MARKER).exists());
        assert!(reset_in(&unmarked, true, None).is_err());
        // A marker of another format: refused.
        let old = dir("version");
        private(&old);
        std::fs::write(old.join(MARKER), "romacs-world-store 0\n").unwrap();
        assert!(private_store(&old).unwrap_err().to_string().contains("format"));
        assert!(reset_in(&old, true, None).is_err());
        // A marker that is a symlink: refused, and its target never written.
        let linked = dir("symlinked");
        private(&linked);
        let target = dir("marker-target");
        std::fs::write(&target, MARKER_TEXT).unwrap();
        symlink(&target, linked.join(MARKER)).unwrap();
        assert!(private_store(&linked).is_err());
        assert!(reset_in(&linked, true, None).is_err());
        assert!(World { store: linked.clone(), key: [0; 32], recipe: vec![] }.prune_in(None, false, MOST_WORLDS).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), MARKER_TEXT);
        // A dangling one: never created through.
        let dangling = dir("dangling");
        private(&dangling);
        let nowhere = dir("nowhere");
        symlink(&nowhere, dangling.join(MARKER)).unwrap();
        assert!(private_store(&dangling).is_err());
        assert!(!nowhere.exists());
        for d in [fresh, empty, unmarked, old, linked, dangling] {
            let _ = std::fs::remove_dir_all(d);
        }
        let _ = std::fs::remove_file(target);
    }

    fn fifo(path: &Path) {
        use rustix::fs::{FileType, Mode, CWD};
        rustix::fs::mknodat(CWD, path, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    }

    /// Run F on a thread of its own: its result, unless it blocks.
    fn bounded<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || { let _ = send.send(f()); });
        receive.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_else(|_| panic!("{what} blocked"))
    }

    #[test]
    fn a_fifo_in_place_of_a_store_file_is_refused_without_blocking() {
        // As the marker: launch, reset and prune refuse the store at once.
        let marked = marked_store("fifo-marker");
        std::fs::remove_file(marked.join(MARKER)).unwrap();
        fifo(&marked.join(MARKER));
        let store = marked.clone();
        assert!(bounded("validating the store", move || private_store(&store)).is_err());
        let store = marked.clone();
        assert!(bounded("reset", move || reset_in(&store, true, None)).is_err());
        // As a world's files and the store lock: each open refuses it.
        let dir = marked_store("fifo-files");
        let world = World { store: dir.clone(), key: [0xdd; 32], recipe: vec![] };
        for suffix in ["json", "lock", "use", "failed", "rwi", "log"] {
            fifo(&world.file(&format!(".{suffix}")));
        }
        let w = world.clone();
        assert!(bounded("the manifest", move || w.valid_manifest()).is_err());
        let w = world.clone();
        assert!(bounded("the image", move || w.checked_image(&json!({"image": "00"}), true)).is_err());
        // As the digest cache's entry for a real file: not read, and the
        // digest made from the file itself.
        let input = dir.join("input");
        std::fs::write(&input, "bytes").unwrap();
        let meta = std::fs::metadata(&input).unwrap();
        std::fs::create_dir_all(dir.join("ids")).unwrap();
        fifo(&dir.join("ids").join(identity_name(&meta)));
        let store = dir.clone();
        let digest = bounded("the digest cache", move || file_digest(&store, &std::fs::File::open(input).unwrap(), true)).unwrap();
        assert_eq!(digest, tree_digest(b"bytes"));
        let w = world.clone();
        assert!(bounded("the world's lock", move || w.try_lock()).is_err());
        let w = world.clone();
        bounded("the use file", move || w.mark_use());
        let w = world.clone();
        assert!(bounded("the failure record", move || w.failures()).is_none());
        let w = world.clone();
        assert!(bounded("the builder's log", move || w.start_builder(vec![], tempfile_lock(&w))).is_err());
        let w = world.clone();
        bounded("pruning", move || w.prune_in(None, false, MOST_WORLDS)).unwrap();
        let store = dir.clone();
        bounded("reset", move || reset_in(&store, true, None)).unwrap();
        std::fs::remove_file(dir.join(STORE_LOCK)).unwrap();
        fifo(&dir.join(STORE_LOCK));
        let store = dir.clone();
        assert!(bounded("the store lock", move || lock_store(&store, host::Flock::Shared)).is_err());
        let _ = std::fs::remove_dir_all(marked);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `content_digest` of BYTES, made sequentially from its definition.
    fn tree_digest(bytes: &[u8]) -> [u8; 32] {
        let mut tree = (bytes.len() as u64).to_le_bytes().to_vec();
        for chunk in bytes.chunks(DIGEST_CHUNK as usize) {
            tree.extend((chunk.len() as u64).to_le_bytes());
            tree.extend(sha256(chunk));
        }
        sha256(&tree)
    }

    fn digest_of(path: &Path) -> std::io::Result<[u8; 32]> {
        let file = std::fs::File::open(path)?;
        content_digest(&file, file.metadata()?.len())
    }

    #[test]
    fn an_image_digest_binds_every_byte_and_the_length() {
        let dir = std::env::temp_dir().join(format!("romacs-digest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("image");
        let chunk = DIGEST_CHUNK as usize;
        let bytes: Vec<u8> = (0..3 * chunk + 17).map(|i| (i * 31 % 251) as u8).collect();
        for len in [0, 1, chunk - 1, chunk, chunk + 1, bytes.len()] {
            std::fs::write(&path, &bytes[..len]).unwrap();
            assert_eq!(digest_of(&path).unwrap(), tree_digest(&bytes[..len]), "{len} bytes");
        }
        let original = tree_digest(&bytes);
        let changed = |at: usize| {
            let mut bytes = bytes.clone();
            bytes[at] ^= 1;
            std::fs::write(&path, &bytes).unwrap();
            digest_of(&path).unwrap()
        };
        for at in [0, chunk - 1, chunk, 2 * chunk + 5, bytes.len() - 1] {
            assert_ne!(changed(at), original, "a flipped byte at {at}");
        }
        std::fs::write(&path, &bytes).unwrap();
        let file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        file.set_len(bytes.len() as u64 - 1).unwrap();
        assert!(content_digest(&file, bytes.len() as u64).is_err(), "a file shorter than its length");
        let mut extended = bytes.clone();
        extended.extend([0; 4096]);
        std::fs::write(&path, &extended).unwrap();
        assert_ne!(digest_of(&path).unwrap(), original, "a page more of zeros");
        // A sparse file hashes as the zeros its hole reads as, and a write
        // into the hole changes it.
        let sparse = dir.join("sparse");
        let file = std::fs::File::create(&sparse).unwrap();
        file.set_len(2 * DIGEST_CHUNK + 9).unwrap();
        {
            use std::os::unix::fs::FileExt;
            file.write_all_at(b"head", 0).unwrap();
        }
        let mut dense = vec![0; 2 * chunk + 9];
        dense[..4].copy_from_slice(b"head");
        assert_eq!(digest_of(&sparse).unwrap(), tree_digest(&dense));
        {
            use std::os::unix::fs::FileExt;
            file.write_all_at(b"x", DIGEST_CHUNK + 3).unwrap();
        }
        assert_ne!(digest_of(&sparse).unwrap(), tree_digest(&dense), "a write into the hole");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A lock file to hand `start_builder`, which never gets to use it.
    fn tempfile_lock(world: &World) -> std::fs::File {
        std::fs::File::create(world.store.join("handed.lock")).unwrap()
    }

    fn stored(key: &str, days_ago: u64, mib: u64, busy: bool) -> Stored {
        Stored { key: key.repeat(64 / key.len()), family: String::new(), used: 100 * 86400 - days_ago * 86400, bytes: mib << 20, busy, uncaptured: false }
    }

    #[test]
    fn pruning_keeps_the_current_and_the_held_and_bounds_the_rest() {
        let now = 100 * 86400;
        let key = |k: &str| k.repeat(64 / k.len());
        // Unused for over a week: gone. Within it: the most recent kept, up
        // to three worlds in all.
        let worlds = [stored("a", 0, 300, false), stored("b", 1, 300, false), stored("c", 2, 300, false),
                      stored("d", 3, 300, false), stored("e", 8, 300, false)];
        assert_eq!(prune_plan(&worlds, &key("a"), now, MOST_WORLDS), [key("d"), key("e")]);
        // The current world and held ones stay, whatever their age or the
        // cap; they count toward it.
        let worlds = [stored("a", 30, 300, false), stored("b", 20, 300, true), stored("c", 1, 300, false), stored("d", 0, 300, false)];
        assert_eq!(prune_plan(&worlds, &key("a"), now, MOST_WORLDS), [key("c")]);
        // Four GiB at most: the older of two large worlds goes.
        let worlds = [stored("a", 0, 1024, false), stored("b", 1, 2048, false), stored("c", 2, 2048, false)];
        assert_eq!(prune_plan(&worlds, &key("a"), now, MOST_WORLDS), [key("c")]);
        // Each family is bounded alone: three batch worlds beside three of
        // a GUI's, whichever family the current world is of.
        let batch = |k, days| Stored { family: "launch batch".into(), ..stored(k, days, 300, false) };
        let worlds = [stored("a", 0, 300, false), stored("b", 1, 300, false), stored("c", 2, 300, false),
                      batch("d", 0), batch("e", 1), batch("f", 2), batch("g", 3)];
        assert_eq!(prune_plan(&worlds, &key("a"), now, MOST_WORLDS), [key("g")]);
        assert_eq!(prune_plan(&worlds, &key("g"), now, MOST_WORLDS), [key("f")]);
        // What was not captured within a week stays beside three worlds and counts toward
        // nothing; an older one goes.
        let uncaptured = |k, days| Stored { uncaptured: true, ..stored(k, days, 1, false) };
        let worlds = [stored("a", 0, 300, false), stored("b", 1, 300, false), stored("c", 2, 300, false),
                      uncaptured("d", 0), uncaptured("e", 8)];
        assert_eq!(prune_plan(&worlds, &key("a"), now, MOST_WORLDS), [key("e")]);
        // A test's family keeps none beside the current and the held
        // (`prune_family_to_current`), however recent.
        let worlds = [stored("a", 0, 300, false), stored("b", 0, 300, false), stored("c", 0, 300, true), uncaptured("d", 0)];
        assert_eq!(prune_plan(&worlds, &key("a"), now, 0), [key("b")]);
    }

    #[test]
    fn pruning_deletes_an_old_worlds_files_and_spares_one_in_use() {
        let dir = marked_store("prune");
        std::fs::create_dir_all(dir.join("ids")).unwrap();
        let current = World { store: dir.clone(), key: [0xaa; 32], recipe: vec![] };
        let (old, held) = ("b".repeat(64), "c".repeat(64));
        let week_ago = host::clock() - std::time::Duration::from_secs(8 * 86400);
        for key in [hex(&current.key), old.clone(), held.clone()] {
            for suffix in ["rwi", "json", "log", "lock", "use", "failed"] {
                let file = std::fs::File::create(dir.join(format!("{key}.{suffix}"))).unwrap();
                std::io::Write::write_all(&mut &file, &[1; 8192]).unwrap();
                if key != hex(&current.key) { file.set_modified(week_ago).unwrap(); }
            }
        }
        let stale_id = dir.join("ids/1-2-3-4.5-6.7");
        std::fs::write(&stale_id, "00").unwrap();
        std::fs::File::options().write(true).open(&stale_id).unwrap().set_modified(week_ago).unwrap();
        // A restored process maps HELD: it holds its use lock shared.
        let in_use = std::fs::File::open(dir.join(format!("{held}.use"))).unwrap();
        assert!(host::lock(&in_use, host::Flock::Shared).unwrap());
        assert_eq!(current.prune().unwrap(), [old.clone()]);
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert!(!names.iter().any(|n| n.starts_with(&old)), "{names:?}");
        assert_eq!(names.iter().filter(|n| n.starts_with(&held)).count(), 6);
        assert_eq!(names.iter().filter(|n| n.starts_with(&hex(&current.key))).count(), 6);
        assert!(!stale_id.exists(), "an old identity entry no kept file has");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_world_being_built_counts_in_its_familys_bound() {
        let dir = marked_store("prune-family");
        let recipe = |launch: &str, more: &str| vec!["consumer t".to_owned(), format!("launch {launch}"), more.to_owned()];
        // The world a builder builds: its lock and log, no manifest yet.
        let current = World { store: dir.clone(), key: [0xaa; 32], recipe: recipe("batch", "environment C") };
        for suffix in ["lock", "log"] { std::fs::write(dir.join(format!("{}.{suffix}", hex(&current.key))), "").unwrap(); }
        // Three batch worlds of other locales, the oldest first, and a GUI's.
        let now = host::clock();
        let worlds = [("b", "batch", 3), ("c", "batch", 2), ("d", "batch", 1), ("e", "gui", 4), ("f", "gui", 9 * 24)];
        for (key, launch, hours) in worlds {
            let manifest = json!({"recipe": recipe(launch, key)}).to_string();
            for (suffix, text) in [("json", manifest.as_str()), ("rwi", "image")] {
                let file = std::fs::File::create(dir.join(format!("{}.{suffix}", key.repeat(64)))).unwrap();
                std::io::Write::write_all(&mut &file, text.as_bytes()).unwrap();
                file.set_modified(now - std::time::Duration::from_secs(hours * 3600)).unwrap();
            }
        }
        // A batch builder's prune leaves the GUI's family alone, even a
        // world of it unused for over a week, which `prune` deletes.
        assert_eq!(current.prune_family().unwrap(), ["b".repeat(64)]);
        assert_eq!(current.prune().unwrap(), ["f".repeat(64)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A builder that published a world has not failed, even when the world
    /// is stale already because its inputs changed while it built (a Lisp
    /// tree edited meanwhile): no failure is counted, so no backoff holds the
    /// next launch, which builds it again as any stale world. A builder that
    /// published nothing has failed: one that ended well built another key's.
    #[test]
    fn a_world_published_stale_is_no_builder_failure() {
        let dir = marked_store("published-stale");
        let world = World { store: dir.clone(), key: [0xab; 32], recipe: vec!["consumer t".into()] };
        // A record that no longer holds: a variable the build saw set, unset now.
        let manifest = json!({"records": [{"kind": "env", "form": "process", "name": "ROMACS_TEST_PUBLISHED_STALE", "value": "built"}],
                              "uncaptured": []});
        let before = world.publication();
        world.publish(".json", manifest.to_string().as_bytes()).unwrap();
        assert!(world.usable().is_err(), "the world holds");
        world.note_builder_end(Ok("exit status: 0".into()), None, before);
        assert_eq!(world.failures(), None, "a published world counted as a builder failure");
        // Nothing published since the manifest was read: the builder failed,
        // by its exit, or, ending well, by building another key's world.
        let kind = || serde_json::from_str::<Json>(&std::fs::read_to_string(world.file(".failed")).unwrap()).unwrap()["kind"].clone();
        world.note_builder_end(Err("the builder ended: exit status: 1".into()), None, world.publication());
        assert_eq!((world.failures().map(|f| f.0), kind()), (Some(1), json!("transient")));
        world.note_builder_end(Ok("exit status: 0".into()), Some(1), world.publication());
        assert_eq!((world.failures().map(|f| f.0), kind()), (Some(2), json!("another-key")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_miss_names_the_recipe_lines_that_differ_from_the_nearest_world() {
        let dir = marked_store("nearest");
        let recipe = |lines: &[&str]| lines.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>();
        let gui = ["consumer g", "launch live", "geometry 800 600", "font default", "lisp /l"];
        let now = host::clock();
        // Published worlds: the latest a batch world, of another family;
        // the oldest differing in two lines; one between them differing in
        // its geometry alone.
        let worlds: [(&str, Vec<String>, u64); 3] = [
            ("b", recipe(&["consumer g", "launch batch", "geometry 80 25"]), 1),
            ("c", recipe(&["consumer g", "launch live", "geometry 800 600", "font Iosevka", "lisp /other"]), 3),
            ("d", recipe(&["consumer g", "launch live", "geometry 900 700", "font default", "lisp /l"]), 2),
        ];
        for (key, lines, hours) in &worlds {
            let file = std::fs::File::create(dir.join(format!("{}.json", key.repeat(64)))).unwrap();
            std::io::Write::write_all(&mut &file, json!({"recipe": lines}).to_string().as_bytes()).unwrap();
            file.set_modified(now - std::time::Duration::from_secs(hours * 3600)).unwrap();
        }
        let missing = World { store: dir.clone(), key: [0xaa; 32], recipe: recipe(&gui) };
        let reason = missing.explained(json!({"missing": "No such file"}));
        assert_eq!(reason["nearest"], json!({"key": "d".repeat(64), "differs": [{"was": "geometry 900 700", "now": "geometry 800 600"}]}), "{reason}");
        // A line only one side has is named alone; the same recipe means
        // another executable or its libraries.
        assert_eq!(recipe_differences(&["consumer g", "init /i"], &["consumer g", "floor 5"]),
                   [json!({"was": "init /i", "now": null}), json!({"was": null, "now": "floor 5"})]);
        let same = World { recipe: worlds[2].1.clone(), ..missing.clone() };
        assert_eq!(same.explained(json!({"missing": "x"}))["nearest"]["differs"], "the executable or the libraries it loaded");
        // A stale world says which record changed already: nothing is added.
        assert_eq!(missing.explained(json!({"stale": {}})), json!({"stale": {}}));
        let alone = World { recipe: recipe(&["consumer other", "launch live"]), ..missing };
        assert_eq!(alone.explained(json!({"missing": "x"})), json!({"missing": "x"}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_library_the_loader_patched_is_known_by_where_it_loaded() {
        let dir = std::env::temp_dir().join(format!("romacs-library-textrel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A pointer in read-only data: the loader relocates it in place.
        let asm = dir.join("textrel.s");
        std::fs::write(&asm, "\t.section .rodata,\"a\"\n\t.globl romacs_table\n\t.p2align 3\nromacs_table:\n\t.quad romacs_string\nromacs_string:\n\t.asciz \"one\"\n").unwrap();
        let first = dir.join("textrel-one.so");
        let status = std::process::Command::new("cc").args(["-shared", "-fPIC", "-Wl,-z,notext", "-o"]).arg(&first).arg(&asm).status().unwrap();
        assert!(status.success());
        let second = dir.join("textrel-two.so");
        std::fs::copy(&first, &second).unwrap();
        let (a, b) = (load(&first), load(&second));
        assert!(a.text_relocations() && b.text_relocations());
        assert!(!load(&build(&dir, "plain", SOURCE, &["-DCONSTANT=\"PLAIN\""])).text_relocations());
        // The same file, loaded at two addresses, hashes differently: a
        // world keyed on it is not found again, and launches boot from source.
        assert_ne!(library_content(&a).unwrap(), library_content(&b).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_libraries_are_hashed_once_per_process() {
        // A compile identity asks the digest twice (`World::new`, then
        // `libraries_identity`): the second is the first's, not a rehash.
        let dir = std::env::temp_dir().join(format!("romacs-libraries-once-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        World::new(dir.join("worlds"), vec!["consumer test".to_owned()]).unwrap();
        libraries_identity().unwrap();
        assert_eq!(LIBRARIES_DIGESTS.load(std::sync::atomic::Ordering::Relaxed), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    const SOURCE: &str = "const char romacs_constant[] = CONSTANT;\nconst char *romacs_value(void) { return romacs_constant; }\n";

    #[test]
    fn a_library_is_known_by_its_code_and_constants_not_its_build_id_alone() {
        let dir = std::env::temp_dir().join(format!("romacs-library-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // One build, and a copy whose constant was patched after linking:
        // the build-id note is the same.
        let original = build(&dir, "noted", SOURCE, &["-DCONSTANT=\"ORIGINAL_CONSTANT_0123\"", "-Wl,--build-id=sha1"]);
        let mut bytes = std::fs::read(&original).unwrap();
        let at = bytes.windows(22).position(|w| w == b"ORIGINAL_CONSTANT_0123").unwrap();
        bytes[at..at + 22].copy_from_slice(b"PATCHED!_CONSTANT_0123");
        let patched = dir.join("patched.so");
        std::fs::write(&patched, bytes).unwrap();
        let (a, b) = (load(&original), load(&patched));
        assert!(a.build_id().is_some());
        assert_eq!(a.build_id(), b.build_id(), "the note survives the patch");
        let (ca, cb) = (library_content(&a).unwrap(), library_content(&b).unwrap());
        assert_eq!(ca.0, cb.0);
        assert_ne!(ca.1, cb.1, "the constants differ");

        // Two builds with no build-id, the same code and other constants.
        let one = build(&dir, "plain-one", SOURCE, &["-DCONSTANT=\"FIRST_CONSTANT_ABCDEF\"", "-Wl,--build-id=none"]);
        let two = build(&dir, "plain-two", SOURCE, &["-DCONSTANT=\"OTHER_CONSTANT_ABCDEF\"", "-Wl,--build-id=none"]);
        let (p1, p2) = (load(&one), load(&two));
        assert!(p1.build_id().is_none() && p2.build_id().is_none());
        assert_eq!(code_only(&p1, &one), code_only(&p2, &two), "their code is the same");
        assert_ne!(library_content(&p1).unwrap(), library_content(&p2).unwrap());

        // Hashed again, alike: the mapping, not a record of it.
        assert_eq!(library_content(&a).unwrap(), ca);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

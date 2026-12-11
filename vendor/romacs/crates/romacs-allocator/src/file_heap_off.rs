//! The file heap off: this system has no userfaultfd write-protect or
//! `PAGEMAP_SCAN` to read written pages from, so `start` refuses and every
//! path is the plain allocator's, as on Linux with the heap never started.

include!("file_heap_types.rs");

/// Whether the file heap serves this process: never.
#[must_use]
pub fn active() -> bool { false }

/// Whether AT lies in the file heap's range: it has none.
#[must_use]
pub fn owns(_at: usize) -> bool { false }

/// # Errors
/// Always `Refused::System` with `ENOSYS`: the file heap is Linux-only.
pub fn start(_len: usize) -> Result<(), Refused> { Err(Refused::System("file heap (Linux only)", libc::ENOSYS)) }

/// Run FORK as an ordinary fork: with no file heap no fork is lazy.
pub fn lazily<T>(fork: impl FnOnce() -> T) -> T { fork() }

/// Nothing to fold: the heap is off.
#[must_use]
pub fn fold() -> Option<Fold> { None }

#[must_use]
pub fn stats() -> Stats { Stats::default() }

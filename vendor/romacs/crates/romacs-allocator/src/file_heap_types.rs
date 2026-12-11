// The file heap's public types, shared by its Linux implementation
// (file_heap.rs) and the refusal elsewhere (file_heap_off.rs).

/// Why the file heap did not start. Each leaves the process as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It has started already.
    Started,
    /// The length is not whole pages.
    Range,
    /// The fork handlers, the memory file, the page map, userfaultfd or the
    /// range: the step and errno.
    System(&'static str, i32),
    /// jemalloc would not make the arena, or bind the calling thread to it.
    Arena(i32),
}

/// What a fold copied into the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fold {
    pub pages: usize,
    pub runs: usize,
}

/// The heap's counts so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Bytes of the range handed to the arena.
    pub mapped: usize,
    pub folds: u64,
    pub folded_pages: u64,
    /// Bytes purged that left the file, and bytes purged while a reader kept them in it.
    pub punched: u64,
    pub kept: u64,
    /// Forked children, and theirs, that may still read the file;
    /// `usize::MAX` once one was forked that nothing tracks.
    pub readers: usize,
    /// Forks whose child mapped the file, and forks that were the kernel's own.
    pub lazy_forks: u64,
    pub plain_forks: u64,
    /// Scans or watches the kernel refused. After the first, no fold runs and no fork is lazy.
    pub failed_folds: u64,
    /// Bytes handed to the arena from anonymous memory outside the range,
    /// when the range had no room: forks copy their page-table entries as
    /// any memory's, and no fold sees them.
    pub outside: u64,
}

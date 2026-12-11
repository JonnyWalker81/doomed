//! A reader's read-ahead of a string or buffer stream (`parse.rs`).

/// The next characters of a string or buffer stream, read ahead in one leaf
/// call: each one's code and width, and how many the reader has taken. A
/// buffer stream's position is the reader's own (`at`) until the read ends or
/// Lisp runs, when it is left in the buffer's point or the marker
/// (`Reader::commit`); a chunk is dropped whenever Lisp may have run.
#[derive(Default)]
pub(super) struct Chunk {
    pub(super) chars: Vec<(u32, u8)>,
    pub(super) taken: usize,
    /// Characters the next refill reads: doubled at each, up to `CHUNK_MAX`.
    pub(super) want: usize,
    /// A buffer stream's byte position, once the read has asked for it.
    pub(super) at: Option<usize>,
    /// A string stream's characters read one at a time so far: a short read
    /// never pays for a chunk (`DIRECT_FIRST`).
    pub(super) direct: usize,
}

/// The first refill's size and the largest. Small under test, so the suites
/// cross a refill at every character.
pub(super) const CHUNK_FIRST: usize = if cfg!(test) { 1 } else { 32 };
pub(super) const CHUNK_MAX: usize = if cfg!(test) { 3 } else { 8192 };
/// A string stream's first characters, read one at a time as before chunks:
/// most reads from a string are this short. One under test, so the suites
/// cross from one path to the other.
pub(super) const DIRECT_FIRST: usize = if cfg!(test) { 1 } else { 8 };

impl Chunk {
    pub(super) fn next(&mut self) -> Option<(u32, u8)> {
        let c = self.chars.get(self.taken).copied()?;
        self.taken += 1;
        Some(c)
    }
    /// The width of the character taken last, given back; None when the
    /// chunk no longer holds it.
    pub(super) fn back(&mut self) -> Option<u8> {
        self.taken = self.taken.checked_sub(1)?;
        Some(self.chars[self.taken].1)
    }
    /// CHARS read ahead, REQUESTED of them asked for: the next refill
    /// asks for twice as many.
    pub(super) fn refilled(&mut self, chars: Vec<(u32, u8)>, requested: usize) {
        self.want = (requested * 2).clamp(CHUNK_FIRST, CHUNK_MAX);
        self.chars = chars;
        self.taken = 0;
    }
    /// The characters read ahead dropped, and the next refill back to its
    /// first size: what was read ahead went unused.
    pub(super) fn drop_ahead(&mut self) {
        self.chars.clear();
        self.taken = 0;
        self.want = 0;
    }
}

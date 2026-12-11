//! A string's bytes, inline in its own block when they fit (`data.rs`'s
//! `LispString` holds them).

/// The bytes a string holds inline, in its own block: most strings Lisp
/// makes (names, keys, short messages) fit, and take no second allocation.
pub(crate) const INLINE_BYTES: usize = 38;

/// A string's bytes: inline when they fit, else on the heap.
#[derive(Clone, romacs_snapshot::Snapshot)]
pub(crate) enum StrBytes {
    Inline(u8, [u8; INLINE_BYTES]),
    Heap(Vec<u8>),
}
impl StrBytes {
    #[inline]
    pub(crate) fn new() -> Self { Self::Inline(0, [0; INLINE_BYTES]) }
    /// Room for N bytes: inline when they fit.
    #[inline]
    pub(crate) fn with_capacity(n: usize) -> Self {
        if n <= INLINE_BYTES { Self::new() } else { Self::Heap(Vec::with_capacity(n)) }
    }
    #[inline(always)]
    pub(crate) fn from_slice(bytes: &[u8]) -> Self {
        let mut out = Self::with_capacity(bytes.len());
        out.extend_from_slice(bytes);
        out
    }
    /// BYTES, kept where they are unless they fit inline.
    pub(crate) fn from_vec(bytes: Vec<u8>) -> Self {
        if bytes.len() <= INLINE_BYTES { Self::from_slice(&bytes) } else { Self::Heap(bytes) }
    }
    pub(crate) fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Inline(len, buf) => buf[..usize::from(len)].to_vec(),
            Self::Heap(bytes) => bytes,
        }
    }
    pub(crate) fn capacity(&self) -> usize {
        match self { Self::Inline(..) => INLINE_BYTES, Self::Heap(bytes) => bytes.capacity() }
    }
    /// The heap vector, moving inline bytes there first: for an edit
    /// that may grow them.
    fn spill(&mut self) -> &mut Vec<u8> {
        if let Self::Inline(len, buf) = self {
            let mut bytes = Vec::with_capacity(usize::from(*len).max(INLINE_BYTES) * 2);
            bytes.extend_from_slice(&buf[..usize::from(*len)]);
            *self = Self::Heap(bytes);
        }
        let Self::Heap(bytes) = self else { unreachable!("spilled above") };
        bytes
    }
    #[inline]
    pub(crate) fn extend_from_slice(&mut self, more: &[u8]) {
        if let Self::Inline(len, buf) = self {
            let at = usize::from(*len);
            if at + more.len() <= INLINE_BYTES {
                buf[at..at + more.len()].copy_from_slice(more);
                *len += more.len() as u8;
                return;
            }
        }
        self.spill().extend_from_slice(more);
    }
    pub(crate) fn push(&mut self, byte: u8) { self.extend_from_slice(&[byte]); }
    /// Grow to N bytes, each new one BYTE.
    pub(crate) fn resize(&mut self, n: usize, byte: u8) {
        if let Self::Inline(len, buf) = self && n <= INLINE_BYTES {
            let at = usize::from(*len);
            if n > at { buf[at..n].fill(byte); }
            *len = n as u8;
            return;
        }
        self.spill().resize(n, byte);
    }
    pub(crate) fn splice(&mut self, range: std::ops::Range<usize>, with: &[u8]) {
        if with.len() == range.len() {
            self[range].copy_from_slice(with);
        } else {
            self.spill().splice(range, with.iter().copied());
        }
    }
    /// Zero the storage, spare capacity included.
    pub(super) fn wipe(&mut self) {
        match self {
            Self::Inline(_, buf) => zeroize::Zeroize::zeroize(buf),
            Self::Heap(bytes) => zeroize::Zeroize::zeroize(bytes),
        }
    }
}
impl std::ops::Deref for StrBytes {
    type Target = [u8];
    #[inline(always)]
    fn deref(&self) -> &[u8] {
        match self { Self::Inline(len, buf) => &buf[..usize::from(*len)], Self::Heap(bytes) => bytes }
    }
}
impl std::ops::DerefMut for StrBytes {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        match self { Self::Inline(len, buf) => &mut buf[..usize::from(*len)], Self::Heap(bytes) => bytes }
    }
}
impl std::fmt::Write for StrBytes {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.extend_from_slice(text.as_bytes());
        Ok(())
    }
}
impl From<Vec<u8>> for StrBytes {
    fn from(bytes: Vec<u8>) -> Self { Self::from_vec(bytes) }
}
impl Extend<u8> for StrBytes {
    fn extend<I: IntoIterator<Item = u8>>(&mut self, bytes: I) {
        for byte in bytes { self.push(byte); }
    }
}

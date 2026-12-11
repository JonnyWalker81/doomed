//! A buffer's text: a persistent treap of bounded immutable shared chunks.
//!
//! Positions are GNU internal byte offsets (`crate::internal`). In a unibyte
//! buffer every byte has GNU width 1; in a multibyte buffer raw bytes above
//! 127 have GNU width 2 (`#x3FFF00 + b`).

use crate::buffer::Error;
use crate::chunk::{
    CHUNK_BYTES, Chunk, Encoding, ScanMode, Slice, TextSummary, chunks_from_raw_iter,
    chunks_from_string, decode_raw_multibyte, scan_owned_chunks,
};
use crate::internal::{self, Unheld};
use crate::ops::Insert;
use crate::props::PropSet;
use crate::tree::{CumulativeSummary, Item, Iter, Tree};
use std::any::Any;
use std::borrow::Cow;
use std::fmt;
use std::ops::Range;
use std::sync::{Arc, Weak};

/// Work performed by coordinate lookups and cursor moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// Bytes scanned inside chunks.
    pub scanned_bytes: usize,
    /// Tree nodes visited while seeking chunks.
    pub tree_steps: usize,
}

/// Maximum raw byte length stored inline in a [`Piece`] without heap allocation.
const INLINE_MAX: usize = 32;

#[derive(Clone)]
pub(crate) enum PieceData {
    Inline {
        buf: [u8; INLINE_MAX],
        len: u8,
        enc: Encoding,
    },
    Chunks(Arc<[Chunk]>),
}

/// An immutable text payload: small payloads (`<= 32` bytes) live inline with
/// zero heap allocations; larger payloads are a list of bounded shared chunks.
/// Cloning is O(1); every insertion into a [`Text`] builds fresh treap priorities.
#[derive(Clone)]
pub struct Piece {
    pub(crate) data: PieceData,
    pub(crate) summary: TextSummary,
    pub(crate) multibyte: bool,
}

impl Default for Piece {
    fn default() -> Self {
        Self::empty(true)
    }
}

impl fmt::Debug for Piece {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Piece")
            .field("len", &self.len())
            .field("chars", &self.len_chars())
            .field("multibyte", &self.multibyte)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Piece {
    fn eq(&self, other: &Self) -> bool {
        self.multibyte == other.multibyte
            && self.len() == other.len()
            && self.len_chars() == other.len_chars()
            && self.to_internal().as_ref() == other.to_internal().as_ref()
    }
}

impl Eq for Piece {}

impl Piece {
    pub(crate) fn empty(multibyte: bool) -> Self {
        Self {
            data: PieceData::Inline {
                buf: [0; INLINE_MAX],
                len: 0,
                enc: Encoding::Internal { utf8: true },
            },
            summary: TextSummary::default(),
            multibyte,
        }
    }

    fn inline_utf8(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            return Self::empty(true);
        }
        let mut buf = [0u8; INLINE_MAX];
        buf[..bytes.len()].copy_from_slice(bytes);
        let (chars, newlines) = crate::chunk::count_internal_metrics(bytes);
        let non_ascii = chars != bytes.len();
        Self {
            data: PieceData::Inline {
                buf,
                len: bytes.len() as u8,
                enc: Encoding::Internal { utf8: true },
            },
            summary: TextSummary {
                bytes: bytes.len(),
                chars,
                newlines,
                non_ascii,
                has_raw: false,
            },
            multibyte: true,
        }
    }

    pub(crate) fn inline_raw(bytes: &[u8], multibyte: bool) -> Self {
        if bytes.is_empty() {
            return Self::empty(multibyte);
        }
        let mut buf = [0u8; INLINE_MAX];
        buf[..bytes.len()].copy_from_slice(bytes);
        let (high, newlines) = crate::chunk::count_raw_metrics(bytes);
        let (enc, gnu_bytes) = if high == 0 {
            (Encoding::Internal { utf8: true }, bytes.len())
        } else {
            let gnu = if multibyte { bytes.len() + high } else { bytes.len() };
            (Encoding::Raw { multibyte }, gnu)
        };
        Self {
            data: PieceData::Inline {
                buf,
                len: bytes.len() as u8,
                enc,
            },
            summary: TextSummary {
                bytes: gnu_bytes,
                chars: bytes.len(),
                newlines,
                non_ascii: high != 0,
                has_raw: high != 0,
            },
            multibyte,
        }
    }

    pub(crate) fn from_chunks(chunks: Vec<Chunk>, multibyte: bool) -> Self {
        if chunks.is_empty() {
            return Self::empty(multibyte);
        }
        let summary = chunks
            .iter()
            .fold(TextSummary::default(), |acc, c| acc.add(&c.summary()));
        Self {
            data: PieceData::Chunks(Arc::from(chunks)),
            summary,
            multibyte,
        }
    }

    /// Plain Unicode text.
    #[must_use]
    pub fn plain(text: &str) -> Self {
        if text.len() <= INLINE_MAX {
            return Self::inline_utf8(text.as_bytes());
        }
        Self::from_string(text.to_owned())
    }

    /// Owned UTF-8 text (zero copy when `<= 32 KiB`, bounded chunks otherwise).
    #[must_use]
    pub fn from_string(text: String) -> Self {
        Self::from_chunks(chunks_from_string(text), true)
    }

    /// Sequence of chunk-sized raw byte buffers (zero copy for each `<= 32 KiB` buffer).
    #[must_use]
    pub fn from_raw_chunks(chunks: impl IntoIterator<Item = Vec<u8>>, multibyte: bool) -> Self {
        Self::from_chunks(chunks_from_raw_iter(chunks, multibyte), multibyte)
    }

    /// Sequence of chunk-sized GNU internal byte buffers (zero copy for each
    /// `<= 32 KiB` buffer, with a bounded cross-chunk carry).
    ///
    /// # Errors
    /// `Unheld` for a five-byte character or bytes that are not internal form.
    pub fn from_internal_chunks(
        chunks: impl IntoIterator<Item = Vec<u8>>,
    ) -> Result<Self, Unheld> {
        Ok(Self::from_chunks(
            scan_owned_chunks(chunks, ScanMode::Internal)?,
            true,
        ))
    }

    /// Sequence of chunk-sized buffers: UTF-8/raw mixed when `multibyte`,
    /// unibyte raw otherwise (zero copy for each `<= 32 KiB` buffer).
    #[must_use]
    pub fn from_bytes_chunks(chunks: impl IntoIterator<Item = Vec<u8>>, multibyte: bool) -> Self {
        if multibyte {
            let chunks = scan_owned_chunks(chunks, ScanMode::Mixed).unwrap_or_default();
            Self::from_chunks(chunks, true)
        } else {
            Self::from_raw_chunks(chunks, false)
        }
    }

    /// Owned raw bytes (copied once into bounded `<= 32 KiB` chunk buffers when larger).
    #[must_use]
    pub fn from_raw(bytes: Vec<u8>, multibyte: bool) -> Self {
        Self::from_raw_chunks([bytes], multibyte)
    }

    /// Owned bytes: UTF-8/raw mixed when `multibyte`, unibyte raw otherwise.
    #[must_use]
    pub fn from_bytes(bytes: Vec<u8>, multibyte: bool) -> Self {
        Self::from_bytes_chunks([bytes], multibyte)
    }

    /// Owned GNU internal multibyte bytes.
    ///
    /// # Errors
    /// `Unheld` for a five-byte character or bytes that are not internal form.
    pub fn from_internal(bytes: Vec<u8>) -> Result<Self, Unheld> {
        Self::from_internal_chunks([bytes])
    }

    /// GNU internal multibyte bytes.
    ///
    /// # Errors
    /// `Unheld` for text a buffer cannot hold.
    pub fn internal(bytes: &[u8]) -> Result<Self, Unheld> {
        if bytes.len() <= INLINE_MAX && simdutf8::basic::from_utf8(bytes).is_ok() {
            return Ok(Self::inline_utf8(bytes));
        }
        Self::from_internal(bytes.to_vec())
    }

    /// Unibyte octets: every byte has GNU width 1.
    #[must_use]
    pub fn octets(octets: &[u8]) -> Self {
        if octets.len() <= INLINE_MAX {
            return Self::inline_raw(octets, false);
        }
        Self::from_raw(octets.to_vec(), false)
    }

    /// Multibyte raw octets: bytes `>= 0x80` have GNU width 2 (`#x3FFF00 + b`).
    #[must_use]
    pub fn raw_multibyte(octets: &[u8]) -> Self {
        if octets.len() <= INLINE_MAX {
            return Self::inline_raw(octets, true);
        }
        Self::from_raw(octets.to_vec(), true)
    }

    /// GNU byte length of the piece.
    #[must_use]
    pub fn len(&self) -> usize {
        self.summary.bytes
    }

    /// Character count of the piece.
    #[must_use]
    pub fn len_chars(&self) -> usize {
        self.summary.chars
    }

    /// Whether the piece holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.summary.bytes == 0
    }

    /// Whether the piece carries any raw (non-UTF-8) bytes.
    #[must_use]
    pub fn has_raw(&self) -> bool {
        self.summary.has_raw
    }

    /// Weak handles to each chunk's backing allocation, for retention tests.
    #[must_use]
    pub fn weak_backings(&self) -> Vec<Weak<dyn Any + Send + Sync>> {
        match &self.data {
            PieceData::Inline { .. } => Vec::new(),
            PieceData::Chunks(chunks) => chunks
                .iter()
                .map(|c| Arc::downgrade(&c.buf) as Weak<dyn Any + Send + Sync>)
                .collect(),
        }
    }

    /// GNU's internal byte form of the piece.
    #[must_use]
    pub fn to_internal(&self) -> Cow<'_, [u8]> {
        if self.is_empty() {
            return Cow::Borrowed(&[]);
        }
        match &self.data {
            PieceData::Inline { buf, len, enc } => {
                let raw = &buf[..usize::from(*len)];
                if *enc != (Encoding::Raw { multibyte: true }) {
                    return Cow::Borrowed(raw);
                }
                let mut out = Vec::with_capacity(self.len());
                for &b in raw {
                    if b < 0x80 {
                        out.push(b);
                    } else {
                        out.push(0xC0 | ((b >> 6) & 1));
                        out.push(0x80 | (b & 0x3F));
                    }
                }
                Cow::Owned(out)
            }
            PieceData::Chunks(chunks) => {
                if let [only] = chunks.as_ref()
                    && !only.is_expanded_raw()
                {
                    return Cow::Borrowed(only.raw_slice());
                }
                let mut out = Vec::with_capacity(self.len());
                for c in chunks.iter() {
                    c.append_internal(0..c.gnu_len(), &mut out);
                }
                Cow::Owned(out)
            }
        }
    }

    /// The bytes and encoding of a piece small enough to copy into a chunk
    /// of its own, or onto the end of the one before it, rather than share:
    /// a shared chunk is never unique, so nothing could append to it.
    fn small(&self) -> Option<(&[u8], Encoding)> {
        match &self.data {
            PieceData::Inline { buf, len, enc } => Some((&buf[..usize::from(*len)], *enc)),
            PieceData::Chunks(chunks) => match &**chunks {
                [chunk] => chunk.small_bytes().map(|bytes| (bytes, chunk.enc)),
                _ => None,
            },
        }
    }

    pub(crate) fn needs_lower(&self, multibyte: bool) -> bool {
        self.multibyte != multibyte && self.summary.non_ascii
    }

    fn lower_inline(raw: &[u8], enc: Encoding, multibyte: bool) -> Self {
        if multibyte {
            return Self::inline_raw(raw, true);
        }
        let mut lowered = [0u8; INLINE_MAX];
        let (mut out_len, mut pos) = (0usize, 0usize);
        while pos < raw.len() {
            let (code, w) = match enc {
                Encoding::Internal { .. } => {
                    internal::decode(&raw[pos..]).unwrap_or((u32::from(raw[pos]), 1))
                }
                Encoding::Raw { .. } => (u32::from(raw[pos]), 1),
            };
            lowered[out_len] = u8::try_from(code & 0xFF).unwrap_or(0);
            out_len += 1;
            pos += w;
        }
        Self::inline_raw(&lowered[..out_len], false)
    }

    fn lower_chunks(chunks: &[Chunk], len_chars: usize, multibyte: bool) -> Self {
        if multibyte {
            let mapped = chunks.iter().map(|c| c.with_raw_multibyte(true)).collect();
            return Self::from_chunks(mapped, true);
        }
        let mut bufs: Vec<Vec<u8>> = Vec::new();
        let mut cur: Vec<u8> = Vec::with_capacity(len_chars.min(CHUNK_BYTES));
        for c in chunks {
            let bytes = c.raw_slice();
            let mut pos = 0;
            while pos < bytes.len() {
                let (code, w) = match c.enc {
                    Encoding::Internal { .. } => {
                        internal::decode(&bytes[pos..]).unwrap_or((u32::from(bytes[pos]), 1))
                    }
                    Encoding::Raw { .. } => (u32::from(bytes[pos]), 1),
                };
                if cur.len() == CHUNK_BYTES {
                    bufs.push(std::mem::replace(&mut cur, Vec::with_capacity(CHUNK_BYTES)));
                }
                cur.push(u8::try_from(code & 0xFF).unwrap_or(0));
                pos += w;
            }
        }
        if !cur.is_empty() {
            bufs.push(cur);
        }
        Self::from_raw_chunks(bufs, false)
    }

    /// Lower this piece to the destination buffer's multibyte mode, as GNU's
    /// `insert` converts cross-mode strings (unibyte high bytes become 2-byte
    /// raw chars; multibyte chars map to `code & 0xFF` bytes in unibyte).
    pub(crate) fn lower(&self, multibyte: bool) -> Self {
        if !self.needs_lower(multibyte) {
            return Self {
                multibyte,
                ..self.clone()
            };
        }
        match &self.data {
            PieceData::Inline { buf, len, enc } => {
                Self::lower_inline(&buf[..usize::from(*len)], *enc, multibyte)
            }
            PieceData::Chunks(chunks) => Self::lower_chunks(chunks, self.len_chars(), multibyte),
        }
    }

    /// `to_tree`, but a small chunk is copied, at its size, into a chunk of
    /// its own: unshared, so the next small insert can append to it.
    pub(crate) fn to_own_tree(&self) -> Tree<Chunk> {
        match self.small() {
            Some((bytes, enc)) if matches!(self.data, PieceData::Chunks(_)) => {
                Tree::from_items([Chunk::fresh(bytes, enc, self.summary, bytes.len())])
            }
            _ => self.to_tree(),
        }
    }

    /// Build a fresh-priority treap sharing this piece's bounded chunk backings.
    pub(crate) fn to_tree(&self) -> Tree<Chunk> {
        if self.is_empty() {
            return Tree::default();
        }
        match &self.data {
            PieceData::Inline { buf, len, enc } => {
                let chunk = Chunk::from_inline(&buf[..usize::from(*len)], *enc, self.summary);
                Tree::from_items([chunk])
            }
            PieceData::Chunks(chunks) => Tree::from_items(chunks.iter().cloned()),
        }
    }
}

/// Lower an insertion's payload and property-run boundaries once to the
/// destination buffer's mode before apply or logging.
pub(crate) fn lower_piece(piece: &mut Piece, multibyte: bool) {
    if piece.needs_lower(multibyte) {
        *piece = piece.lower(multibyte);
    } else {
        piece.multibyte = multibyte;
    }
}

pub(crate) fn lower_insert<V: Clone>(ins: &mut Insert<V>, multibyte: bool) {
    if !ins.piece.needs_lower(multibyte) {
        ins.piece.multibyte = multibyte;
        return;
    }
    let old_text = Text::from_tree(ins.piece.to_tree(), ins.piece.multibyte);
    let new_piece = ins.piece.lower(multibyte);
    let new_text = Text::from_tree(new_piece.to_tree(), multibyte);
    let old_len = old_text.len_bytes();
    if !ins.props.is_empty()
        && ins.props.iter().map(|(l, _)| l).sum::<usize>() == old_len
    {
        let mut remapped: Vec<(usize, PropSet<V>)> = Vec::with_capacity(ins.props.len());
        let mut src = 0usize;
        let mut dst_prev = 0usize;
        for (len, set) in ins.props.iter() {
            src += *len;
            let dst = new_text.byte_of_char(old_text.char_of_byte(src));
            if dst > dst_prev {
                remapped.push((dst - dst_prev, set.clone()));
                dst_prev = dst;
            }
        }
        ins.props = remapped.into();
    }
    ins.piece = new_piece;
}

/// The characters of a buffer, backed by a persistent treap of chunks.
#[derive(Clone)]
pub struct Text {
    tree: Tree<Chunk>,
    multibyte: bool,
}

mod remove;
mod within;

impl Default for Text {
    fn default() -> Self {
        Self {
            tree: Tree::default(),
            multibyte: true,
        }
    }
}

impl Text {
    /// A text of PIECE, lowered to MULTIBYTE when needed.
    #[must_use]
    pub fn new(piece: &Piece, multibyte: bool) -> Self {
        let tree = if piece.needs_lower(multibyte) {
            piece.lower(multibyte).to_tree()
        } else {
            piece.to_tree()
        };
        Self { tree, multibyte }
    }

    pub(crate) fn from_tree(tree: Tree<Chunk>, multibyte: bool) -> Self {
        Self { tree, multibyte }
    }

    pub(crate) fn tree(&self) -> &Tree<Chunk> {
        &self.tree
    }

    #[must_use]
    #[inline]
    pub fn len_bytes(&self) -> usize {
        self.tree.len()
    }

    #[must_use]
    #[inline]
    pub fn len_chars(&self) -> usize {
        self.tree.summary_ref().map_or(0, |s| s.chars)
    }

    /// Lines: newlines plus one.
    #[must_use]
    pub fn len_lines(&self) -> usize {
        self.tree.summary().newlines + 1
    }

    /// Whether characters above 255 may be held (GNU's
    /// `enable-multibyte-characters`).
    #[must_use]
    pub fn is_multibyte(&self) -> bool {
        self.multibyte
    }

    /// Whether every character is ASCII (`< 0x80`).
    #[must_use]
    #[inline]
    pub fn is_ascii(&self) -> bool {
        !self.tree.summary_ref().is_some_and(|s| s.non_ascii)
    }

    /// Whether any chunk holds raw bytes (`>= 0x80`).
    #[must_use]
    pub fn has_raw(&self) -> bool {
        self.tree.summary().has_raw
    }

    /// Whether byte B starts a character (the end included).
    #[must_use]
    pub fn is_boundary(&self, b: usize) -> bool {
        let len = self.len_bytes();
        if b > len {
            return false;
        }
        if b == len || !self.multibyte || !self.tree.summary().non_ascii {
            return true;
        }
        self.tree
            .seek(b)
            .is_some_and(|(chunk, start)| chunk.is_boundary(b - start))
    }

    fn check_range(&self, range: &Range<usize>) -> Result<(), Error> {
        if range.start <= range.end
            && range.end <= self.len_bytes()
            && self.is_boundary(range.start)
            && self.is_boundary(range.end)
        {
            Ok(())
        } else {
            Err(Error::Range(range.clone()))
        }
    }

    /// The character holding byte B and the work performed.
    #[must_use]
    pub fn char_of_byte_with_work(&self, b: usize) -> (usize, Work) {
        let b = b.min(self.len_bytes());
        if self.one_byte_chars() || b == self.len_bytes() {
            return (b.min(self.len_chars()), Work::default());
        }
        self.tree.seek_by_counted(|s| b < s.bytes).map_or((0, Work::default()), |(c, before, steps)| {
            let (local, scanned) = c.char_of_byte_work(b - before.bytes);
            (before.chars + local, Work { scanned_bytes: scanned, tree_steps: steps })
        })
    }

    /// The byte where character C starts and the work performed.
    #[must_use]
    pub fn byte_of_char_with_work(&self, c: usize) -> (usize, Work) {
        let c = c.min(self.len_chars());
        if self.one_byte_chars() || c == self.len_chars() {
            return (if c == self.len_chars() { self.len_bytes() } else { c }, Work::default());
        }
        self.tree.seek_by_counted(|s| c < s.chars).map_or((0, Work::default()), |(chunk, before, steps)| {
            let (local, scanned) = chunk.byte_of_char_work(c - before.chars);
            (before.bytes + local, Work { scanned_bytes: scanned, tree_steps: steps })
        })
    }

    /// The character holding byte B (the count at the end).
    #[must_use]
    pub fn char_of_byte(&self, b: usize) -> usize {
        self.char_of_byte_with_work(b).0
    }

    /// The byte where character C starts (the length at the end).
    #[must_use]
    pub fn byte_of_char(&self, c: usize) -> usize {
        self.byte_of_char_with_work(c).0
    }

    /// The line holding byte B, from 0.
    #[must_use]
    pub fn line_of_byte(&self, b: usize) -> usize {
        let b = b.min(self.len_bytes());
        if b == self.len_bytes() {
            return self.tree.summary().newlines;
        }
        self.tree.seek_by(|s| b < s.bytes).map_or(0, |(c, before)| {
            before.newlines + c.line_of_byte(b - before.bytes)
        })
    }

    /// Where line LINE starts; past the last line, the end.
    #[must_use]
    pub fn byte_of_line(&self, line: usize) -> usize {
        if line == 0 {
            return 0;
        }
        if line > self.tree.summary().newlines {
            return self.len_bytes();
        }
        let k = line - 1;
        self.tree
            .seek_by(|s| k < s.newlines)
            .map_or(self.len_bytes(), |(c, before)| {
                before.bytes + c.byte_after_newline(k - before.newlines)
            })
    }

    /// GNU's code of the character at B, None at the end or inside a char.
    #[must_use]
    pub fn code_at(&self, b: usize) -> Option<u32> {
        if b >= self.len_bytes() {
            return None;
        }
        let (chunk, start) = self.tree.seek(b)?;
        chunk.char_at(b - start).map(|(code, _)| code)
    }

    fn range_chunks(
        &self,
        start: usize,
        end: usize,
    ) -> impl Iterator<Item = (&Chunk, Range<usize>, usize)> {
        self.tree.iter_from(start).map_while(move |(chunk, at)| {
            let (r, pos) = clip_chunk(chunk, at, start, end)?;
            Some((chunk, r, pos))
        })
    }

    /// The chunks of RANGE, each clipped to it, tagged by kind, with start byte.
    ///
    /// # Errors
    /// `Error::Range` when RANGE is out of bounds, reversed, or off a character boundary.
    pub fn chunks(
        &self,
        range: Range<usize>,
    ) -> Result<impl Iterator<Item = (Slice<'_>, usize)>, Error> {
        self.check_range(&range)?;
        Ok(self
            .range_chunks(range.start, range.end)
            .map(|(c, r, at)| (c.slice_gnu(r), at)))
    }

    /// RANGE as one UTF-8 string when every chunk in RANGE is `Utf8`;
    /// borrowed when one chunk holds it, `Ok(None)` when any chunk is non-UTF-8.
    ///
    /// # Errors
    /// `Error::Range` when RANGE is out of bounds, reversed, or off a character boundary.
    pub fn contiguous(&self, range: Range<usize>) -> Result<Option<Cow<'_, str>>, Error> {
        self.check_range(&range)?;
        let mut parts = Vec::new();
        for (chunk, r, _) in self.range_chunks(range.start, range.end) {
            let Slice::Utf8(s) = chunk.slice_gnu(r) else {
                return Ok(None);
            };
            parts.push(s);
        }
        Ok(match parts.as_slice() {
            [] => Some(Cow::Borrowed("")),
            [only] => Some(Cow::Borrowed(only)),
            _ => {
                let mut out = String::with_capacity(range.end - range.start);
                for s in parts {
                    out.push_str(s);
                }
                Some(Cow::Owned(out))
            }
        })
    }

    /// Arbitrary byte RANGE in GNU's internal bytes (clipped exactly through
    /// expanded raw bytes), borrowed when one non-expanded chunk holds it.
    #[must_use]
    pub fn bytes(&self, range: Range<usize>) -> Cow<'_, [u8]> {
        let end = range.end.min(self.len_bytes());
        let start = range.start.min(end);
        if start == end {
            return Cow::Borrowed(&[]);
        }
        if let Some((chunk, at)) = self.tree.seek(start)
            && at + chunk.gnu_len() >= end
            && !chunk.is_expanded_raw()
        {
            return Cow::Borrowed(&chunk.raw_slice()[start - at..end - at]);
        }
        Cow::Owned(self.internal(start..end))
    }

    /// Arbitrary byte RANGE in GNU's internal form (exact byte clipping).
    #[must_use]
    pub fn internal(&self, range: Range<usize>) -> Vec<u8> {
        let end = range.end.min(self.len_bytes());
        let start = range.start.min(end);
        let mut out = Vec::with_capacity(end - start);
        for (chunk, r, _) in self.range_chunks(start, end) {
            chunk.append_internal(r, &mut out);
        }
        out
    }

    /// Checked RANGE as a shared piece without copying bytes.
    ///
    /// # Errors
    /// `Error::Range` when RANGE is out of bounds, reversed, or off a character boundary.
    pub fn piece(&self, range: Range<usize>) -> Result<Piece, Error> {
        self.check_range(&range)?;
        if range.is_empty() {
            return Ok(Piece::empty(self.multibyte));
        }
        let out = self
            .range_chunks(range.start, range.end)
            .map(|(c, r, _)| c.slice_chunk(r))
            .collect();
        Ok(Piece::from_chunks(out, self.multibyte))
    }

    /// GNU character codes of checked RANGE, decoding `Raw` as the byte value
    /// in unibyte or `0x3FFF00 + byte` above 127 in multibyte.
    ///
    /// # Errors
    /// `Error::Range` when RANGE is out of bounds, reversed, or off a character boundary.
    pub fn chars(&self, range: Range<usize>) -> Result<Chars<'_>, Error> {
        self.check_range(&range)?;
        let (start, end) = (range.start, range.end);
        Ok(Chars {
            iter: self.tree.iter_from(start),
            start,
            end,
            chunk: None,
            pos: 0,
            chunk_end: 0,
        })
    }

    /// The first newline at or after AT and before LIMIT, in O(log n).
    #[must_use]
    pub fn newline_after(&self, at: usize, limit: usize) -> Option<usize> {
        let limit = limit.min(self.len_bytes());
        if at >= limit {
            return None;
        }
        let (chunk, before) = self.tree.seek_by(|s| at < s.bytes)?;
        let start = before.bytes;
        if !chunk.is_expanded_raw() {
            let local_end = (limit - start).min(chunk.gnu_len());
            if let Some(nl) = chunk.newline_after_local(at - start, local_end) {
                return Some(start + nl);
            }
            if start + chunk.gnu_len() >= limit {
                return None;
            }
            let next_line = before.newlines + chunk.summary().newlines;
            if next_line >= self.tree.summary().newlines {
                return None;
            }
            let nl = self.byte_of_line(next_line + 1) - 1;
            return (nl < limit).then_some(nl);
        }
        let line = self.line_of_byte(at);
        if line >= self.tree.summary().newlines {
            return None;
        }
        let nl = self.byte_of_line(line + 1) - 1;
        (nl < limit).then_some(nl)
    }

    /// The last newline before AT and at or after LIMIT, in O(log n).
    #[must_use]
    pub fn newline_before(&self, at: usize, limit: usize) -> Option<usize> {
        if at <= limit || at == 0 {
            return None;
        }
        let prev = at - 1;
        let (chunk, before) = self.tree.seek_by(|s| prev < s.bytes)?;
        let start = before.bytes;
        if !chunk.is_expanded_raw() {
            let lo = limit.saturating_sub(start);
            if let Some(nl) = chunk.newline_before_local(lo, prev - start + 1) {
                return Some(start + nl);
            }
            if start <= limit || before.newlines == 0 {
                return None;
            }
            let nl = self.byte_of_line(before.newlines) - 1;
            return (nl >= limit).then_some(nl);
        }
        if chunk.is_newline_at(prev - start) {
            return Some(prev);
        }
        let line_start = self.byte_of_line(self.line_of_byte(prev));
        (line_start > limit).then(|| line_start - 1)
    }

    /// A reader's cursor over the text: sequential forward and backward reads
    /// are O(1) per character, including inside mixed-width raw chunks.
    #[must_use]
    pub fn cursor(&self) -> Cursor<'_> {
        Cursor { text: self, inner: crate::ReadCursor::default(), cached: None }
    }

    /// Flip the multibyte flag on an all-ASCII text (no positions change).
    pub(crate) fn set_multibyte(&mut self, on: bool) {
        self.multibyte = on;
    }

    /// Insert PIECE at byte AT (a character boundary) with fresh node priorities:
    /// into the chunk ending at or holding AT when it fits there (`within`),
    /// else as chunks of its own, split in between.
    pub(crate) fn insert(&mut self, at: usize, piece: &Piece) {
        if piece.is_empty() || (!piece.needs_lower(self.multibyte) && self.insert_within(at, piece)) {
            return;
        }
        let mid = if piece.needs_lower(self.multibyte) {
            piece.lower(self.multibyte).to_tree()
        } else {
            piece.to_own_tree()
        };
        let rest = self.tree.split_off(at);
        self.tree.append(mid);
        self.tree.append(rest);
    }

    #[cfg(test)]
    pub(crate) fn depth(&self) -> usize {
        self.tree.depth()
    }
}

/// Iterator over GNU character codes (`u32`) in a checked character-boundary range.
pub struct Chars<'a> {
    iter: Iter<'a, Chunk>,
    start: usize,
    end: usize,
    chunk: Option<&'a Chunk>,
    pos: usize,
    chunk_end: usize,
}

impl Iterator for Chars<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        loop {
            if let Some(chunk) = self.chunk
                && self.pos < self.chunk_end
            {
                let bytes = chunk.raw_slice();
                let code = match chunk.enc {
                    Encoding::Raw { multibyte: false } => {
                        let b = bytes[self.pos];
                        self.pos += 1;
                        u32::from(b)
                    }
                    Encoding::Raw { multibyte: true } => {
                        let b = bytes[self.pos];
                        self.pos += 1;
                        decode_raw_multibyte(b).0
                    }
                    Encoding::Internal { .. } => {
                        let (code, w) = internal::decode(&bytes[self.pos..self.chunk_end])?;
                        self.pos += w;
                        code
                    }
                };
                return Some(code);
            }
            if self.start >= self.end {
                return None;
            }
            let (chunk, at) = self.iter.next()?;
            if at >= self.end {
                return None;
            }
            let lo = self.start.saturating_sub(at);
            let hi = chunk.gnu_len().min(self.end - at);
            let (raw_lo, raw_hi) = chunk.raw_range_of_gnu(lo..hi);
            self.chunk = Some(chunk);
            self.pos = raw_lo;
            self.chunk_end = raw_hi;
        }
    }
}

const LOCAL_NEWLINE_SCAN: usize = 4096;

#[inline]
fn clip_chunk(chunk: &Chunk, chunk_start: usize, start: usize, end: usize) -> Option<(Range<usize>, usize)> {
    if start >= end || chunk_start >= end {
        return None;
    }
    let lo = start.saturating_sub(chunk_start);
    let hi = chunk.gnu_len().min(end - chunk_start);
    (lo < hi).then_some((lo..hi, chunk_start + lo))
}

/// Forward iterator of `(Slice, byte_offset)` reusing a cursor's cached chunk and skipping `check_range`.
pub struct ChunksFrom<'c, 'a> {
    text: &'a Text,
    first: Option<(&'a Chunk, usize)>,
    cache: &'c mut Option<(&'a Chunk, usize)>,
    iter: Option<Iter<'a, Chunk>>,
    at: usize,
    end: usize,
}

impl<'a> Iterator for ChunksFrom<'_, 'a> {
    type Item = (Slice<'a>, usize);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.at >= self.end { return None; }
        let (chunk, start) = if let Some(hit) = self.first.take() {
            hit
        } else {
            let pair = self.iter.get_or_insert_with(|| self.text.tree.iter_from(self.at)).next()?;
            *self.cache = Some(pair);
            pair
        };
        let Some((r, pos)) = clip_chunk(chunk, start, self.at, self.end) else {
            self.at = self.end;
            return None;
        };
        self.at = start + r.end;
        Some((chunk.slice_gnu(r), pos))
    }
}

/// Position cursor over a [`Text`]: O(1) sequential char reads, zero-copy chunk
/// streaming, and local newline scans via one cached chunk.
pub struct Cursor<'a> {
    text: &'a Text,
    inner: crate::ReadCursor,
    cached: Option<(&'a Chunk, usize)>,
}

impl<'a> Cursor<'a> {
    #[inline]
    fn ensure_chunk(&mut self, at: usize) -> Option<(&'a Chunk, usize)> {
        if let Some((chunk, start)) = self.cached && at >= start && at < start + chunk.gnu_len() {
            return Some((chunk, start));
        }
        let (chunk, start) = self.text.tree.seek(at)?;
        (at < start + chunk.gnu_len()).then(|| { self.cached = Some((chunk, start)); (chunk, start) })
    }

    /// Borrow the chunk holding byte B as a tagged [`Slice`] with its start offset.
    pub fn slice_at(&mut self, b: usize) -> Option<(Slice<'a>, usize)> {
        self.ensure_chunk(b).map(|(c, start)| (c.as_slice(), start))
    }

    /// Borrow the GNU internal bytes of the chunk holding byte B with its start
    /// offset, without UTF-8 re-validation. Returns `None` at EOF or on an
    /// expanded multibyte raw chunk.
    #[inline]
    pub fn internal_bytes_at(&mut self, b: usize) -> Option<(&'a [u8], usize)> {
        let (c, start) = self.ensure_chunk(b)?;
        Some((c.internal_bytes()?, start))
    }

    /// Stream GNU internal byte slices of `range` in one in-order walk without
    /// UTF-8 re-validation. Returns `Ok(true)` when finished, `Ok(false)` if
    /// `f` stops early, or `Err(pos)` at the first expanded multibyte raw chunk.
    pub fn visit_internal_bytes(&mut self, range: Range<usize>, mut f: impl FnMut(&'a [u8]) -> bool) -> Result<bool, usize> {
        let end = range.end.min(self.text.len_bytes());
        let mut at = range.start.min(end);
        if at >= end { return Ok(true); }
        if let Some((c, s)) = self.cached && at >= s && at < s + c.gnu_len() {
            let raw = c.internal_bytes().ok_or(at)?;
            let hi = (s + raw.len()).min(end);
            if !f(&raw[at - s..hi - s]) { return Ok(false); }
            at = hi;
            if at >= end { return Ok(true); }
        }
        for (c, s) in self.text.tree.iter_from(at) {
            if s >= end { break; }
            self.cached = Some((c, s));
            let raw = c.internal_bytes().ok_or(at)?;
            let (lo, hi) = (at.saturating_sub(s), raw.len().min(end - s));
            if lo < hi && !f(&raw[lo..hi]) { return Ok(false); }
            at = s + hi;
            if at >= end { break; }
        }
        Ok(true)
    }

    /// Forward iterator of `(Slice, byte_offset)` over `range`, skipping `check_range`.
    #[inline]
    pub fn chunks_in(&mut self, range: Range<usize>) -> ChunksFrom<'_, 'a> {
        let end = range.end.min(self.text.len_bytes());
        let at = range.start.min(end);
        let first = self.cached.filter(|&(c, s)| at >= s && at < s + c.gnu_len());
        ChunksFrom { text: self.text, first, cache: &mut self.cached, iter: None, at, end }
    }

    /// First newline byte offset in `at..limit`, scanning the cached chunk up to 4 KiB before tree lookup.
    pub fn newline_after(&mut self, at: usize, limit: usize) -> Option<usize> {
        let limit = limit.min(self.text.len_bytes());
        if at >= limit { return None; }
        let scan_limit = limit.min(at.saturating_add(LOCAL_NEWLINE_SCAN));
        let mut pos = at;
        loop {
            let (chunk, start) = self.ensure_chunk(pos)?;
            if chunk.is_expanded_raw() { return self.text.newline_after(pos, limit); }
            let hi = chunk.gnu_len().min(limit - start);
            if let Some(rel) = chunk.newline_after_local(pos - start, hi) { return Some(start + rel); }
            pos = start + hi;
            if pos >= limit { return None; }
            if pos >= scan_limit { return self.text.newline_after(pos, limit); }
        }
    }

    /// Last newline byte offset in `limit..at`, scanning the cached chunk before tree lookup.
    pub fn newline_before(&mut self, at: usize, limit: usize) -> Option<usize> {
        let at = at.min(self.text.len_bytes());
        if at <= limit || at == 0 { return None; }
        let (chunk, start) = self.ensure_chunk(at - 1)?;
        if chunk.is_expanded_raw() { return self.text.newline_before(at, limit); }
        let lo = limit.saturating_sub(start);
        if let Some(rel) = chunk.newline_before_local(lo, at - start) { return Some(start + rel); }
        (start > limit).then(|| self.text.newline_before(start, limit)).flatten()
    }

    /// GNU's code of the character at B and its width; None at the end or off-boundary.
    pub fn char_at(&mut self, b: usize) -> Option<(u32, usize)> { self.inner.char_at_byte(self.text, b) }

    /// GNU's code of the character before B and its width; None at 0 or off-boundary.
    pub fn char_before(&mut self, b: usize) -> Option<(u32, usize)> { self.inner.char_before_byte(self.text, b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_lines_and_raw_bytes() {
        let mut bytes = b"ab\n".to_vec();
        bytes.extend(internal::encode(0x3F_FF80).expect("raw"));
        bytes.extend("é\nz".as_bytes());
        let text = Text::new(&Piece::internal(&bytes).expect("held"), true);
        assert_eq!(text.len_bytes(), bytes.len());
        assert_eq!(text.len_chars(), 7);
        assert_eq!(text.code_at(3), Some(0x3F_FF80));
        assert_eq!(text.code_at(5), Some(0xE9));
        assert!(text.has_raw());
        assert_eq!(text.internal(0..text.len_bytes()), bytes);
        assert_eq!(text.line_of_byte(4), 1);
        assert_eq!(text.byte_of_line(2), 8);
        assert_eq!(text.newline_after(0, 9), Some(2));
        assert_eq!(text.newline_after(2, 9), Some(2));
        assert_eq!(text.newline_after(3, 9), Some(7));
        assert_eq!(text.newline_before(8, 0), Some(7));
        assert_eq!(text.newline_before(3, 0), Some(2));
        assert_eq!(text.newline_before(2, 0), None);
        let codes: Vec<u32> = text.chars(0..text.len_bytes()).expect("valid").collect();
        assert_eq!(
            codes,
            vec![
                u32::from('a'),
                u32::from('b'),
                u32::from('\n'),
                0x3F_FF80,
                0xE9,
                u32::from('\n'),
                u32::from('z')
            ]
        );
    }

    /// Sequential inserts larger than an inline piece fill a chunk in place
    /// rather than each adding one, and a copy taken midway keeps its text.
    #[test]
    fn small_sequential_inserts_fill_a_chunk() {
        let line = b"int x = f(a, \"b;\"); /* c; */ y = 2;\n";
        let mut text = Text::new(&Piece::from_bytes(line.to_vec(), true), true);
        let mut copy = None;
        for n in 1..10_000 {
            text.insert(text.len_bytes(), &Piece::from_bytes(line.to_vec(), true));
            if n == 5_000 { copy = Some(text.clone()); }
        }
        let whole = line.repeat(10_000);
        assert_eq!(text.bytes(0..text.len_bytes()).as_ref(), whole.as_slice());
        let one = Text::new(&Piece::from_bytes(whole.clone(), true), true);
        let metrics = |t: &Text| (t.tree.summary().bytes, t.tree.summary().chars, t.tree.summary().newlines);
        assert_eq!(metrics(&text), metrics(&one));
        assert!(text.tree.items().count() <= whole.len() / CHUNK_BYTES + 2, "{} chunks", text.tree.items().count());
        let copy = copy.expect("taken");
        assert_eq!(copy.bytes(0..copy.len_bytes()).as_ref(), &whole[..5_001 * line.len()]);
    }

    #[test]
    fn edits_keep_raw_bytes_in_place() {
        let mut text = Text::new(&Piece::plain("hello"), true);
        text.insert(2, &Piece::raw_multibyte(b"\xff"));
        assert_eq!(text.code_at(2), Some(0x3F_FFFF));
        assert_eq!(text.code_at(4), Some(u32::from('l')));
        assert_eq!(text.contiguous(0..text.len_bytes()), Ok(None));
        let gone = text.remove(1..4, true).expect("kept");
        assert!(gone.has_raw());
        assert_eq!(gone.to_internal().as_ref(), b"e\xc1\xbf");
        assert!(!text.has_raw());
        assert_eq!(
            text.contiguous(0..text.len_bytes())
                .expect("valid")
                .as_deref(),
            Some("hllo")
        );
    }

    #[test]
    fn partial_byte_reads_clip_and_checked_reads_refuse_mid_char() {
        let single = Text::new(&Piece::raw_multibyte(&[0xFF]), true);
        assert_eq!(single.piece(0..1), Err(Error::Range(0..1)));
        assert_eq!(single.bytes(0..1).as_ref(), &[0xC1]);
        assert_eq!(single.bytes(1..2).as_ref(), &[0xBF]);
        assert_eq!(single.bytes(1..1).as_ref(), &[]);
        assert_eq!(single.chunks(0..1).err(), Some(Error::Range(0..1)));

        let mixed = Text::new(&Piece::from_bytes(b"\xc3\xa9\xff".to_vec(), true), true);
        assert_eq!(mixed.bytes(2..3).as_ref(), &[0xC1]);
        assert_eq!(mixed.bytes(3..4).as_ref(), &[0xBF]);
        assert_eq!(mixed.internal(1..3), vec![0xA9, 0xC1]);
        assert_eq!(mixed.contiguous(0..1), Err(Error::Range(0..1)));
        assert_eq!(mixed.chunks(2..2).expect("empty boundary").count(), 0);
        assert_eq!(
            mixed.contiguous(2..2).expect("empty boundary").as_deref(),
            Some("")
        );
    }

    #[test]
    fn cursor_walks_forward_and_backward_across_mixed_raw_and_chunk_boundary() {
        let mut a = vec![b'a', 0x80, b'b', 0xFF];
        let mut b = vec![0xFE, b'c', 0x81, b'd'];
        a.resize(CHUNK_BYTES, 0x90);
        b.resize(64, b'z');
        let piece = Piece::from_raw_chunks([a, b], true);
        let text = Text::new(&piece, true);
        let expected: Vec<u32> = text.chars(0..text.len_bytes()).expect("valid").collect();
        let mut cursor = text.cursor();
        let mut forward = Vec::with_capacity(expected.len());
        let mut pos = 0;
        while let Some((code, w)) = cursor.char_at(pos) {
            forward.push(code);
            pos += w;
        }
        assert_eq!(pos, text.len_bytes());
        assert_eq!(forward, expected);

        let mut backward = Vec::with_capacity(expected.len());
        while let Some((code, w)) = cursor.char_before(pos) {
            backward.push(code);
            pos -= w;
        }
        assert_eq!(pos, 0);
        backward.reverse();
        assert_eq!(backward, expected);
    }

    #[test]
    fn newline_after_and_before_cross_chunks_limits_and_raw() {
        let mut c0 = vec![b'a'; CHUNK_BYTES];
        c0[10] = b'\n';
        c0[CHUNK_BYTES - 5] = b'\n';
        let c1 = vec![b'b'; CHUNK_BYTES]; // no newlines
        let mut c2 = vec![b'c'; 64];
        c2[12] = b'\n';
        c2[50] = b'\n';
        let text = Text::new(&Piece::from_bytes_chunks([c0, c1, c2], true), true);
        let nl0 = 10;
        let nl1 = CHUNK_BYTES - 5;
        let nl2 = 2 * CHUNK_BYTES + 12;
        let nl3 = 2 * CHUNK_BYTES + 50;
        let end = text.len_bytes();

        assert_eq!(text.newline_after(0, end), Some(nl0));
        assert_eq!(text.newline_after(nl0, end), Some(nl0));
        assert_eq!(text.newline_after(nl0 + 1, end), Some(nl1));
        assert_eq!(text.newline_after(nl1 + 1, end), Some(nl2));
        assert_eq!(text.newline_after(nl1 + 1, nl2), None);
        assert_eq!(text.newline_after(nl1 + 1, nl2 + 1), Some(nl2));
        assert_eq!(text.newline_after(nl2 + 1, end), Some(nl3));
        assert_eq!(text.newline_after(nl3 + 1, end), None);

        assert_eq!(text.newline_before(end, 0), Some(nl3));
        assert_eq!(text.newline_before(nl3, 0), Some(nl2));
        assert_eq!(text.newline_before(nl2, 0), Some(nl1));
        assert_eq!(text.newline_before(nl2, nl1 + 1), None);
        assert_eq!(text.newline_before(nl2, nl1), Some(nl1));
        assert_eq!(text.newline_before(nl1, 0), Some(nl0));
        assert_eq!(text.newline_before(nl0, 0), None);

        let raw = Text::new(&Piece::from_raw_chunks([vec![0x80, b'\n', 0xFF, b'\n', b'x']], true), true);
        assert_eq!(raw.newline_after(0, raw.len_bytes()), Some(2));
        assert_eq!(raw.newline_after(3, raw.len_bytes()), Some(5));
        assert_eq!(raw.newline_before(raw.len_bytes(), 0), Some(5));
        assert_eq!(raw.newline_before(5, 0), Some(2));
        assert_eq!(raw.newline_before(2, 0), None);
    }

    #[test]
    fn read_cursor_and_block_index_bound_work_on_raw_and_split_chunks() {
        let mut raw = Vec::with_capacity(CHUNK_BYTES * 4);
        let mut s = 0x1234_5678u32;
        for _ in 0..CHUNK_BYTES * 4 {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let b = (s >> 24) as u8;
            raw.push(if b == b'\n' { 0x0b } else { b });
        }
        let mut text = Text::new(&Piece::from_raw(raw.clone(), true), true);
        // Force unaligned split inside chunk 0 so block_base/block_origin are exercised.
        let cut_a = text.byte_of_char(700);
        let cut_b = text.byte_of_char(1_234);
        text.remove(cut_a..cut_b, false);
        text.insert(cut_a, &Piece::from_raw(vec![0x81, b'x', 0xFF], true));
        let expected_codes: Vec<u32> = text.chars(0..text.len_bytes()).expect("chars").collect();

        let mut cur = crate::ReadCursor::default();
        let before = cur.work();
        for (i, &want) in expected_codes.iter().enumerate() {
            assert_eq!(cur.char_at_char(&text, i), Some(want), "forward char {i}");
        }
        let fwd_work = cur.work();
        assert_eq!(fwd_work.scanned_bytes - before.scanned_bytes, 0);
        assert!(fwd_work.tree_steps - before.tree_steps <= 64);

        let before = cur.work();
        for (i, &want) in expected_codes.iter().enumerate().rev() {
            assert_eq!(cur.char_at_char(&text, i), Some(want), "backward char {i}");
        }
        let bwd_work = cur.work();
        assert_eq!(bwd_work.scanned_bytes - before.scanned_bytes, 0);

        // Random misses across the whole 128 KiB raw text must scan <= 512 B each.
        for k in 0..100 {
            let c = (k * 1_297) % expected_codes.len();
            let before = cur.work();
            let b = cur.byte_of_char(&text, c);
            assert!(
                cur.work().scanned_bytes - before.scanned_bytes <= 512,
                "random raw byte_of_char({c}) scanned {}",
                cur.work().scanned_bytes - before.scanned_bytes
            );
            assert_eq!(cur.char_of_byte(&text, b), Some(c));
        }
    }

    #[test]
    fn cursor_chunks_in_and_newlines_match_text() {
        let s: String = (0..3_000).map(|i| format!("line-{i:04}-αβγ-text\n")).collect();
        let text = Text::new(&Piece::plain(&s), true);
        let len = text.len_bytes();
        assert!(text.chunks(0..len).unwrap().count() >= 3);
        let mut cur = text.cursor();
        assert_eq!(cur.chunks_in(100..len).collect::<Vec<_>>(), text.chunks(100..len).unwrap().collect::<Vec<_>>());
        assert!(cur.chunks_in(len..len).next().is_none());
        for at in [0, 5, 100, CHUNK_BYTES - 3, CHUNK_BYTES, CHUNK_BYTES + 17, len - 1, len] {
            let at = if text.is_boundary(at) { at } else { text.byte_of_char(text.char_of_byte(at)) };
            assert_eq!(cur.newline_after(at, len), text.newline_after(at, len));
            assert_eq!(cur.newline_before(at, 0), text.newline_before(at, 0));
            let end = (at + 120).min(len);
            let end = if text.is_boundary(end) { end } else { text.byte_of_char(text.char_of_byte(end)) };
            assert_eq!(cur.chunks_in(at..end).collect::<Vec<_>>(), text.chunks(at..end).unwrap().collect::<Vec<_>>());
        }
        let long = Text::new(&Piece::plain(&format!("{}\n{}", "a".repeat(10_000), "b".repeat(10_000))), true);
        let mut lcur = long.cursor();
        assert_eq!((lcur.newline_after(0, long.len_bytes()), lcur.newline_before(long.len_bytes(), 0)), (Some(10_000), Some(10_000)));
    }

    #[test]
    fn repeated_paste_of_one_piece_stays_balanced() {
        let piece = Piece::plain(&"x".repeat(513));
        let mut text = Text::default();
        for _ in 0..4_096 {
            let at = text.len_bytes();
            text.insert(at, &piece);
        }
        assert_eq!(text.len_bytes(), 513 * 4_096);
        assert!(text.depth() < 60, "depth {}", text.depth());
    }
}

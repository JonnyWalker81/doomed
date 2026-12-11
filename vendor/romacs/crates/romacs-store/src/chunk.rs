//! Immutable shared text chunks, bounded backing allocations, and the shared
//! SIMD-assisted ingest/decode scanner.
//!
//! Every chunk slices an immutable `Arc`-backed allocation of at most
//! [`CHUNK_BYTES`] bytes so one surviving byte pins at most one chunk. Two
//! storage encodings cover all text: GNU internal bytes (`Internal { utf8 }`)
//! and raw octets (`Raw { multibyte }`).

use crate::internal::{self, BYTE8_OFFSET, Unheld};
use crate::tree::{CumulativeSummary, Item, MonoidSummary, Summarized, Summary};
use std::ops::Range;
use std::sync::Arc;

/// Target raw-byte size (and allocation ceiling) per chunk: L1D-sized knee
/// from 4–64 KiB measurements on 150 MiB fixtures.
pub const CHUNK_BYTES: usize = 32 * 1024;

/// Sub-chunk summary stride in raw bytes: every random char↔byte lookup inside
/// a chunk scans at most `BLOCK_BYTES / 2` (256) bytes from the nearer edge.
pub(crate) const BLOCK_BYTES: usize = 512;

/// Immutable shared byte backing, always at most [`CHUNK_BYTES`] bytes.
pub(crate) type SharedBuf = Arc<Vec<u8>>;

/// A borrowed slice of a text's bytes, tagged by its kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slice<'a> {
    /// Valid UTF-8 (equal to GNU's internal bytes).
    Utf8(&'a str),
    /// Raw octets: width 1 (code `b`) in a unibyte buffer; in a multibyte
    /// buffer `< 0x80` has width 1 and `>= 0x80` has width 2 (`0x3FFF00 + b`).
    Raw(&'a [u8]),
    /// Verbatim GNU internal multibyte bytes for non-Unicode characters
    /// (lone surrogates `#xD800..=#xDFFF` or `#x110000..=#x1FFFFF`).
    Verbatim(&'a [u8]),
}

impl<'a> Slice<'a> {
    /// Borrow as `&str` when this slice is `Utf8`.
    #[must_use]
    pub fn as_str(&self) -> Option<&'a str> {
        match self {
            Self::Utf8(s) => Some(s),
            Self::Raw(_) | Self::Verbatim(_) => None,
        }
    }

    /// Underlying raw bytes of the slice.
    #[must_use]
    pub fn as_bytes(&self) -> &'a [u8] {
        match self {
            Self::Utf8(s) => s.as_bytes(),
            Self::Raw(b) | Self::Verbatim(b) => b,
        }
    }

    /// Whether the slice has no bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.as_bytes().is_empty()
    }
}

/// The two storage encodings of a [`Chunk`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Encoding {
    /// GNU internal bytes; `utf8` is true when every char is a Unicode scalar.
    Internal { utf8: bool },
    /// Raw octets containing at least one byte `>= 0x80`.
    Raw { multibyte: bool },
}

/// Monoidal aggregate cached on each treap node of a [`crate::Text`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextSummary {
    pub(crate) bytes: usize,
    pub(crate) chars: usize,
    pub(crate) newlines: usize,
    pub(crate) non_ascii: bool,
    pub(crate) has_raw: bool,
}

impl Summary for TextSummary {
    #[inline]
    fn len(&self) -> usize {
        self.bytes
    }
}

impl MonoidSummary for TextSummary {
    fn add_len(&mut self, delta: isize) {
        self.bytes = self.bytes.wrapping_add_signed(delta);
    }
}

impl CumulativeSummary for TextSummary {
    fn add(&self, other: &Self) -> Self {
        Self {
            bytes: self.bytes + other.bytes,
            chars: self.chars + other.chars,
            newlines: self.newlines + other.newlines,
            non_ascii: self.non_ascii || other.non_ascii,
            has_raw: self.has_raw || other.has_raw,
        }
    }
}

/// One non-empty slice of a bounded shared byte allocation, with cached metrics
/// and an optional 512-byte cumulative block table (lead bytes for non-ASCII
/// `Internal`, high bytes for multibyte `Raw`) shared across splits.
#[derive(Clone)]
pub(crate) struct Chunk {
    pub(crate) buf: SharedBuf,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) enc: Encoding,
    pub(crate) chars: usize,
    pub(crate) newlines: usize,
    pub(crate) high_bytes: usize,
    pub(crate) blocks: Option<Arc<[u16]>>,
    pub(crate) block_origin: usize,
    pub(crate) block_base: u16,
}

#[inline]
fn sum_u8_64(lanes: [u8; 64]) -> usize {
    let mut s = [0u16; 16];
    for i in 0..16 {
        s[i] = u16::from(lanes[i])
            + u16::from(lanes[i + 16])
            + u16::from(lanes[i + 32])
            + u16::from(lanes[i + 48]);
    }
    s.into_iter().map(usize::from).sum()
}

#[inline]
fn count_lanes_64(lanes: &[[u8; 64]], pred: &impl Fn(u8) -> bool) -> (usize, usize) {
    let (mut h, mut n) = ([0u8; 64], [0u8; 64]);
    let (quads, tail) = lanes.as_chunks::<4>();
    for quad in quads {
        for lane in quad {
            for i in 0..64 {
                h[i] += u8::from(pred(lane[i]));
                n[i] += u8::from(lane[i] == b'\n');
            }
        }
    }
    for lane in tail {
        for i in 0..64 {
            h[i] += u8::from(pred(lane[i]));
            n[i] += u8::from(lane[i] == b'\n');
        }
    }
    (sum_u8_64(h), sum_u8_64(n))
}

#[inline]
fn count_with_nl(bytes: &[u8], pred: impl Fn(u8) -> bool) -> (usize, usize) {
    let (mut hit, mut nl) = (0usize, 0usize);
    let (chunks, rem) = bytes.as_chunks::<64>();
    for group in chunks.chunks(252) {
        let (h, n) = count_lanes_64(group, &pred);
        hit += h;
        nl += n;
    }
    for &b in rem {
        hit += usize::from(pred(b));
        nl += usize::from(b == b'\n');
    }
    (hit, nl)
}

#[inline]
fn count_with_nl_blocks(
    bytes: &[u8],
    want_blocks: bool,
    invert: bool,
    pred: impl Fn(u8) -> bool,
) -> (usize, usize, Option<Arc<[u16]>>) {
    if !want_blocks || bytes.len() <= BLOCK_BYTES {
        let (hit, nl) = count_with_nl(bytes, pred);
        let metric = if invert { bytes.len() - hit } else { hit };
        return (metric, nl, None);
    }
    let (mut metric, mut nl) = (0usize, 0usize);
    let mut blocks = Vec::with_capacity(bytes.len() / BLOCK_BYTES + 1);
    blocks.push(0u16);
    let (full, rem) = bytes.as_chunks::<BLOCK_BYTES>();
    for block in full {
        let (lanes, _) = block.as_chunks::<64>();
        let (h, n) = count_lanes_64(lanes, &pred);
        metric += if invert { BLOCK_BYTES - h } else { h };
        nl += n;
        blocks.push(metric as u16);
    }
    let (rh, rn) = count_with_nl(rem, pred);
    metric += if invert { rem.len() - rh } else { rh };
    nl += rn;
    let trivial = if invert { metric == bytes.len() } else { metric == 0 };
    (metric, nl, (!trivial).then(|| Arc::from(blocks)))
}

#[inline]
fn count_pred(bytes: &[u8], pred: impl Fn(u8) -> bool) -> usize {
    bytes.iter().filter(|&&b| pred(b)).count()
}

pub(crate) fn count_raw_metrics(bytes: &[u8]) -> (usize, usize) {
    count_with_nl(bytes, |b| b.cast_signed() < 0)
}

pub(crate) fn count_internal_metrics(bytes: &[u8]) -> (usize, usize) {
    let (cont, nl) = count_with_nl(bytes, |b| b.cast_signed() < -64);
    (bytes.len() - cont, nl)
}

pub(crate) fn decode_raw_multibyte(b: u8) -> (u32, usize) {
    if b < 0x80 {
        (u32::from(b), 1)
    } else {
        (BYTE8_OFFSET + u32::from(b), 2)
    }
}

impl Chunk {
    pub(crate) fn new_internal(buf: SharedBuf, start: usize, end: usize, utf8: bool) -> Self {
        let (chars, newlines, blocks) =
            count_with_nl_blocks(&buf[start..end], true, true, |b| b.cast_signed() < -64);
        Self {
            buf,
            start,
            end,
            enc: Encoding::Internal { utf8 },
            chars,
            newlines,
            high_bytes: 0,
            blocks,
            block_origin: start,
            block_base: 0,
        }
    }

    pub(crate) fn new_raw(buf: SharedBuf, start: usize, end: usize, multibyte: bool) -> Self {
        let (high_bytes, newlines, blocks) =
            count_with_nl_blocks(&buf[start..end], multibyte, false, |b| b.cast_signed() < 0);
        let enc = if high_bytes == 0 {
            Encoding::Internal { utf8: true }
        } else {
            Encoding::Raw { multibyte }
        };
        Self {
            buf,
            start,
            end,
            enc,
            chars: end - start,
            newlines,
            high_bytes,
            blocks,
            block_origin: start,
            block_base: 0,
        }
    }

    /// Build a fresh growable chunk (initial capacity up to 256) from small inline bytes.
    pub(crate) fn from_inline(bytes: &[u8], enc: Encoding, summary: TextSummary) -> Self {
        Self::fresh(bytes, enc, summary, bytes.len().max(256))
    }

    /// Build a fresh chunk of its own holding BYTES, with room for CAPACITY.
    pub(crate) fn fresh(bytes: &[u8], enc: Encoding, summary: TextSummary, capacity: usize) -> Self {
        let mut buf = Vec::with_capacity(capacity);
        buf.extend_from_slice(bytes);
        let high_bytes = match enc {
            Encoding::Raw { .. } => count_raw_metrics(bytes).0,
            Encoding::Internal { .. } => 0,
        };
        Self {
            buf: Arc::new(buf),
            start: 0,
            end: bytes.len(),
            enc,
            chars: summary.chars,
            newlines: summary.newlines,
            high_bytes,
            blocks: None,
            block_origin: 0,
            block_base: 0,
        }
    }

    /// The bytes of a chunk small enough to copy rather than share: at
    /// most a block, with no block table.
    pub(crate) fn small_bytes(&self) -> Option<&[u8]> {
        (self.raw_len() <= BLOCK_BYTES && self.blocks.is_none()).then(|| self.raw_slice())
    }

    pub(crate) fn raw_slice(&self) -> &[u8] {
        &self.buf[self.start..self.end]
    }

    pub(crate) fn raw_len(&self) -> usize {
        self.end - self.start
    }

    pub(crate) fn gnu_len(&self) -> usize {
        match self.enc {
            Encoding::Raw { multibyte: true } => self.raw_len() + self.high_bytes,
            Encoding::Internal { .. } | Encoding::Raw { multibyte: false } => self.raw_len(),
        }
    }

    pub(crate) fn is_ascii(&self) -> bool {
        !self.summary().non_ascii
    }

    pub(crate) fn is_expanded_raw(&self) -> bool {
        self.enc == Encoding::Raw { multibyte: true }
    }

    fn total_metric(&self) -> usize {
        if self.is_expanded_raw() {
            self.high_bytes
        } else {
            self.chars
        }
    }

    /// Strictly interior block-table entries for `self.start..self.end`, plus
    /// the chunk-local raw byte offset of `slice[0]`.
    fn interior_blocks(&self) -> (&[u16], usize) {
        let Some(blocks) = self.blocks.as_deref() else {
            return (&[], 0);
        };
        let rel_start = self.start - self.block_origin;
        let k0 = rel_start / BLOCK_BYTES + 1;
        let k1 = ((self.end - self.block_origin).saturating_sub(1) / BLOCK_BYTES + 1)
            .min(blocks.len());
        if k0 >= k1 {
            (&[], 0)
        } else {
            (&blocks[k0..k1], k0 * BLOCK_BYTES - rel_start)
        }
    }

    /// Bracketing `(lo_raw, lo_metric, hi_raw, hi_metric)` around raw offset `r`.
    fn bracket_raw(&self, r: usize) -> (usize, usize, usize, usize) {
        let (slice, first) = self.interior_blocks();
        let base = usize::from(self.block_base);
        let len = self.raw_len();
        let total = self.total_metric();
        if slice.is_empty() || r < first {
            let (hi_r, hi_m) = slice.first().map_or((len, total), |&v| (first, usize::from(v) - base));
            return (0, 0, hi_r, hi_m);
        }
        let i = (r - first) / BLOCK_BYTES;
        if i >= slice.len() {
            let last = slice.len() - 1;
            let lo_r = first + last * BLOCK_BYTES;
            return (lo_r, usize::from(slice[last]) - base, len, total);
        }
        let lo_r = first + i * BLOCK_BYTES;
        let lo_m = usize::from(slice[i]) - base;
        let (hi_r, hi_m) = slice.get(i + 1).map_or((len, total), |&v| (lo_r + BLOCK_BYTES, usize::from(v) - base));
        (lo_r, lo_m, hi_r, hi_m)
    }

    /// Cumulative chunk metric (lead bytes for `Internal`, high bytes for
    /// expanded `Raw`) before raw offset `r`, scanning at most `BLOCK_BYTES / 2`.
    pub(crate) fn metric_at_raw(&self, r: usize) -> (usize, usize) {
        let r = r.min(self.raw_len());
        if r == 0 {
            return (0, 0);
        }
        if r == self.raw_len() {
            return (self.total_metric(), 0);
        }
        let (lo_r, lo_m, hi_r, hi_m) = self.bracket_raw(r);
        let bytes = self.raw_slice();
        let expanded = self.is_expanded_raw();
        let pred = |b: u8| if expanded { b >= 0x80 } else { (b & 0xC0) != 0x80 };
        if r - lo_r <= hi_r - r {
            let d = r - lo_r;
            (lo_m + count_pred(&bytes[lo_r..r], pred), d)
        } else {
            let d = hi_r - r;
            (hi_m - count_pred(&bytes[r..hi_r], pred), d)
        }
    }

    pub(crate) fn with_raw_multibyte(&self, multibyte: bool) -> Self {
        let enc = match self.enc {
            Encoding::Raw { .. } => Encoding::Raw { multibyte },
            other @ Encoding::Internal { .. } => other,
        };
        if enc == (Encoding::Raw { multibyte: true })
            && self.blocks.is_none()
            && self.raw_len() > BLOCK_BYTES
        {
            return Self::new_raw(self.buf.clone(), self.start, self.end, true);
        }
        Self {
            enc,
            ..self.clone()
        }
    }

    pub(crate) fn to_unibyte(&self) -> Self {
        match self.enc {
            Encoding::Internal { .. } if self.is_ascii() => self.clone(),
            Encoding::Raw { .. } => Self {
                enc: Encoding::Raw { multibyte: false },
                blocks: None,
                block_origin: self.start,
                block_base: 0,
                ..self.clone()
            },
            Encoding::Internal { .. } => Self {
                buf: self.buf.clone(),
                start: self.start,
                end: self.end,
                enc: Encoding::Raw { multibyte: false },
                chars: self.raw_len(),
                newlines: self.newlines,
                high_bytes: count_raw_metrics(self.raw_slice()).0,
                blocks: None,
                block_origin: self.start,
                block_base: 0,
            },
        }
    }

    pub(crate) fn as_slice(&self) -> Slice<'_> {
        self.slice_gnu(0..self.gnu_len())
    }

    /// Borrow GNU internal bytes directly when no multibyte raw-byte expansion
    /// is needed, without re-validating UTF-8.
    #[inline]
    pub(crate) fn internal_bytes(&self) -> Option<&[u8]> {
        (!self.is_expanded_raw()).then(|| &self.buf[self.start..self.end])
    }

    /// Borrow a checked character-boundary GNU-byte subrange as a [`Slice`].
    pub(crate) fn slice_gnu(&self, local: Range<usize>) -> Slice<'_> {
        let (lo, hi) = self.raw_range_of_gnu(local);
        let bytes = &self.buf[self.start + lo..self.start + hi];
        match self.enc {
            Encoding::Internal { utf8: true } => {
                Slice::Utf8(simdutf8::basic::from_utf8(bytes).unwrap_or(""))
            }
            Encoding::Internal { utf8: false } => Slice::Verbatim(bytes),
            Encoding::Raw { .. } => Slice::Raw(bytes),
        }
    }

    pub(crate) fn raw_range_of_gnu(&self, local: Range<usize>) -> (usize, usize) {
        let end = local.end.min(self.gnu_len());
        let start = local.start.min(end);
        if self.is_expanded_raw() {
            (
                self.raw_multibyte_pos(start).0,
                self.raw_multibyte_pos(end).0,
            )
        } else {
            (start, end)
        }
    }

    /// Binary-search strictly interior block anchors by monotonic `val(raw, metric)`,
    /// returning `(lo_raw, lo_val, hi_raw, hi_val)` bracketing `target`.
    fn bracket_by(
        &self,
        target: usize,
        total_val: usize,
        val: impl Fn(usize, usize) -> usize,
    ) -> (usize, usize, usize, usize) {
        let (slice, first) = self.interior_blocks();
        let base = usize::from(self.block_base);
        let at = |i: usize| {
            let r = first + i * BLOCK_BYTES;
            (r, val(r, usize::from(slice[i]) - base))
        };
        let (mut lo, mut hi) = (0usize, slice.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if at(mid).1 <= target { lo = mid + 1; } else { hi = mid; }
        }
        let (lo_r, lo_v) = if lo == 0 { (0, 0) } else { at(lo - 1) };
        let (hi_r, hi_v) = if lo >= slice.len() { (self.raw_len(), total_val) } else { at(lo) };
        (lo_r, lo_v, hi_r, hi_v)
    }

    pub(crate) fn raw_multibyte_pos(&self, local: usize) -> (usize, bool) {
        let (idx, ok, _) = self.raw_multibyte_pos_work(local);
        (idx, ok)
    }

    /// Locate GNU offset `local` inside an expanded raw chunk, scanning from
    /// the nearer block boundary.
    pub(crate) fn raw_multibyte_pos_work(&self, local: usize) -> (usize, bool, usize) {
        if local == 0 {
            return (0, true, 0);
        }
        if local >= self.gnu_len() {
            return (self.raw_len(), local == self.gnu_len(), 0);
        }
        let (lo_r, lo_g, hi_r, hi_g) = self.bracket_by(local, self.gnu_len(), |r, h| r + h);
        let bytes = self.raw_slice();
        if local - lo_g <= hi_g - local {
            let (mut gnu, mut i) = (lo_g, lo_r);
            while gnu < local && i < hi_r {
                let w = 1 + usize::from(bytes[i] >= 0x80);
                if gnu + w > local { return (i, false, i - lo_r + 1); }
                gnu += w;
                i += 1;
            }
            (i, gnu == local, i - lo_r)
        } else {
            let (mut gnu, mut i) = (hi_g, hi_r);
            while gnu > local && i > lo_r {
                i -= 1;
                gnu -= 1 + usize::from(bytes[i] >= 0x80);
                if gnu < local { return (i, false, hi_r - i); }
            }
            (i, gnu == local, hi_r - i)
        }
    }

    pub(crate) fn is_boundary(&self, local: usize) -> bool {
        if local == self.gnu_len() {
            return true;
        }
        if local > self.gnu_len() {
            return false;
        }
        match self.enc {
            Encoding::Internal { .. } => (self.raw_slice()[local] & 0xC0) != 0x80,
            Encoding::Raw { multibyte: false } => true,
            Encoding::Raw { multibyte: true } => self.raw_multibyte_pos(local).1,
        }
    }

    pub(crate) fn is_newline_at(&self, local: usize) -> bool {
        if local >= self.gnu_len() {
            return false;
        }
        if self.is_expanded_raw() {
            let (idx, is_b) = self.raw_multibyte_pos(local);
            is_b && self.raw_slice().get(idx) == Some(&b'\n')
        } else {
            self.raw_slice().get(local) == Some(&b'\n')
        }
    }

    pub(crate) fn char_of_byte_work(&self, local: usize) -> (usize, usize) {
        let local = local.min(self.gnu_len());
        if local == self.gnu_len() {
            return (self.chars, 0);
        }
        match self.enc {
            Encoding::Internal { .. } if self.is_ascii() => (local, 0),
            Encoding::Internal { .. } => {
                let mut idx = local;
                while idx > 0 && (self.raw_slice()[idx] & 0xC0) == 0x80 {
                    idx -= 1;
                }
                self.metric_at_raw(idx)
            }
            Encoding::Raw { multibyte: false } => (local, 0),
            Encoding::Raw { multibyte: true } => {
                let (idx, _, scanned) = self.raw_multibyte_pos_work(local);
                (idx, scanned)
            }
        }
    }

    pub(crate) fn byte_of_char_work(&self, c: usize) -> (usize, usize) {
        if c == 0 {
            return (0, 0);
        }
        if c >= self.chars {
            return (self.gnu_len(), 0);
        }
        match self.enc {
            Encoding::Raw { multibyte: false } => (c, 0),
            Encoding::Raw { multibyte: true } => {
                let (high, scanned) = self.metric_at_raw(c);
                (c + high, scanned)
            }
            Encoding::Internal { .. } if self.is_ascii() => (c, 0),
            Encoding::Internal { .. } => self.internal_byte_of_char_work(c),
        }
    }

    fn internal_byte_of_char_work(&self, c: usize) -> (usize, usize) {
        let (lo_r, lo_c, hi_r, hi_c) = self.bracket_by(c, self.chars, |_, m| m);
        let bytes = self.raw_slice();
        if c - lo_c <= hi_c - c {
            let mut seen = lo_c;
            for (offset, &b) in bytes[lo_r..hi_r].iter().enumerate() {
                if (b & 0xC0) != 0x80 {
                    if seen == c {
                        return (lo_r + offset, offset + 1);
                    }
                    seen += 1;
                }
            }
            (hi_r, hi_r - lo_r)
        } else {
            let mut rem = hi_c - c;
            let mut i = hi_r;
            while i > lo_r {
                i -= 1;
                if (bytes[i] & 0xC0) != 0x80 {
                    rem -= 1;
                    if rem == 0 {
                        return (i, hi_r - i);
                    }
                }
            }
            (lo_r, hi_r - lo_r)
        }
    }

    pub(crate) fn line_of_byte(&self, local: usize) -> usize {
        let local = local.min(self.gnu_len());
        if local == self.gnu_len() {
            return self.newlines;
        }
        let raw_end = if self.is_expanded_raw() {
            self.raw_multibyte_pos(local).0
        } else {
            local
        };
        memchr::memchr_iter(b'\n', &self.raw_slice()[..raw_end]).count()
    }

    pub(crate) fn byte_after_newline(&self, k: usize) -> usize {
        let bytes = self.raw_slice();
        let raw_nl = if k + 1 == self.newlines {
            memchr::memrchr(b'\n', bytes)
        } else {
            memchr::memchr_iter(b'\n', bytes).nth(k)
        };
        let Some(raw_nl) = raw_nl else {
            return self.gnu_len();
        };
        if self.is_expanded_raw() {
            raw_nl + 1 + self.metric_at_raw(raw_nl).0
        } else {
            raw_nl + 1
        }
    }

    pub(crate) fn newline_after_local(&self, from: usize, limit: usize) -> Option<usize> {
        let limit = limit.min(self.gnu_len());
        if from >= limit || self.newlines == 0 || self.is_expanded_raw() {
            return None;
        }
        memchr::memchr(b'\n', &self.raw_slice()[from..limit]).map(|i| from + i)
    }

    pub(crate) fn newline_before_local(&self, lo: usize, hi: usize) -> Option<usize> {
        let hi = hi.min(self.gnu_len());
        if lo >= hi || self.newlines == 0 || self.is_expanded_raw() {
            return None;
        }
        memchr::memrchr(b'\n', &self.raw_slice()[lo..hi]).map(|i| lo + i)
    }

    pub(crate) fn char_at(&self, local: usize) -> Option<(u32, usize)> {
        if local >= self.gnu_len() {
            return None;
        }
        let bytes = self.raw_slice();
        match self.enc {
            Encoding::Internal { .. } if (bytes[local] & 0xC0) != 0x80 => {
                internal::decode(&bytes[local..])
            }
            Encoding::Internal { .. } => None,
            Encoding::Raw { multibyte: false } => Some((u32::from(bytes[local]), 1)),
            Encoding::Raw { multibyte: true } => {
                let (idx, true) = self.raw_multibyte_pos(local) else {
                    return None;
                };
                Some(decode_raw_multibyte(*bytes.get(idx)?))
            }
        }
    }

    /// Append exact GNU internal bytes for arbitrary byte range `local`,
    /// clipping cleanly through expanded 2-byte raw characters.
    pub(crate) fn append_internal(&self, local: Range<usize>, out: &mut Vec<u8>) {
        let end = local.end.min(self.gnu_len());
        let start = local.start.min(end);
        if start == end {
            return;
        }
        if !self.is_expanded_raw() {
            out.extend_from_slice(&self.raw_slice()[start..end]);
            return;
        }
        let (mut idx, start_boundary) = self.raw_multibyte_pos(start);
        let mut gnu = start;
        let bytes = self.raw_slice();
        if !start_boundary {
            out.push(0x80 | (bytes[idx] & 0x3F));
            gnu += 1;
            idx += 1;
        }
        while gnu < end && idx < bytes.len() {
            let b = bytes[idx];
            if b < 0x80 {
                out.push(b);
                gnu += 1;
            } else {
                out.push(0xC0 | ((b >> 6) & 1));
                gnu += 1;
                if gnu < end {
                    out.push(0x80 | (b & 0x3F));
                    gnu += 1;
                }
            }
            idx += 1;
        }
    }

    /// Slice this chunk to a checked non-empty interior character-boundary GNU range.
    pub(crate) fn slice_chunk(&self, local: Range<usize>) -> Self {
        let (lo, hi) = self.raw_range_of_gnu(local);
        if lo == 0 && hi == self.raw_len() {
            return self.clone();
        }
        let mut chunk = self.clone();
        if lo > 0 {
            chunk = chunk.split_at_raw(lo).1;
        }
        let keep = hi - lo;
        if keep < chunk.raw_len() {
            chunk = chunk.split_at_raw(keep).0;
        }
        chunk
    }

    fn split_at_raw(&self, mid: usize) -> (Self, Self) {
        let small_left = mid <= self.raw_len() - mid;
        let small = if small_left {
            &self.raw_slice()[..mid]
        } else {
            &self.raw_slice()[mid..]
        };
        let (l_chars, l_nl, l_high) = match self.enc {
            Encoding::Raw { .. } => {
                let (h, n) = count_raw_metrics(small);
                if small_left { (mid, n, h) } else { (mid, self.newlines - n, self.high_bytes - h) }
            }
            Encoding::Internal { .. } => {
                let (c, n) = count_internal_metrics(small);
                if small_left { (c, n, 0) } else { (self.chars - c, self.newlines - n, 0) }
            }
        };
        let part = |start: usize, end: usize, chars: usize, newlines: usize, high_bytes: usize, base: u16| {
            let enc = match self.enc {
                Encoding::Raw { .. } if high_bytes == 0 => Encoding::Internal { utf8: true },
                other => other,
            };
            let keep = end - start > BLOCK_BYTES
                && !matches!(enc, Encoding::Raw { multibyte: false })
                && !(matches!(enc, Encoding::Internal { utf8: true }) && chars == end - start);
            Self {
                buf: self.buf.clone(),
                start,
                end,
                enc,
                chars,
                newlines,
                high_bytes,
                blocks: if keep { self.blocks.clone() } else { None },
                block_origin: if keep { self.block_origin } else { start },
                block_base: if keep { base } else { 0 },
            }
        };
        let abs_mid = self.start + mid;
        let left_metric = if self.is_expanded_raw() { l_high } else { l_chars };
        (
            part(self.start, abs_mid, l_chars, l_nl, l_high, self.block_base),
            part(
                abs_mid,
                self.end,
                self.chars - l_chars,
                self.newlines - l_nl,
                self.high_bytes - l_high,
                self.block_base.saturating_add(left_metric as u16),
            ),
        )
    }
}

impl Summarized for Chunk {
    type Summary = TextSummary;
    #[inline(always)]
    fn item_len(&self) -> usize {
        self.gnu_len()
    }
}

impl Item for Chunk {
    fn summary(&self) -> TextSummary {
        TextSummary {
            bytes: self.gnu_len(),
            chars: self.chars,
            newlines: self.newlines,
            non_ascii: match self.enc {
                Encoding::Internal { utf8: true } => self.chars != self.raw_len(),
                Encoding::Internal { utf8: false } => true,
                Encoding::Raw { .. } => self.high_bytes > 0,
            },
            has_raw: matches!(self.enc, Encoding::Internal { utf8: false })
                || (matches!(self.enc, Encoding::Raw { .. }) && self.high_bytes > 0),
        }
    }

    fn fix_summary(
        &self,
        dst: &mut TextSummary,
        left: Option<&TextSummary>,
        right: Option<&TextSummary>,
    ) {
        let mut s = self.summary();
        if let Some(l) = left {
            s = l.add(&s);
        }
        if let Some(r) = right {
            s = s.add(r);
        }
        *dst = s;
    }

    fn split(&self, at: usize) -> (Self, Self) {
        let mid = if self.is_expanded_raw() {
            self.raw_multibyte_pos(at).0
        } else {
            at
        };
        self.split_at_raw(mid.clamp(1, self.raw_len() - 1))
    }
}

/// Position mapper passed into [`scan_sources`] during `Recode::Decode`.
pub(crate) struct Mapper<'a> {
    wanted: &'a [usize],
    out: Vec<usize>,
    old: usize,
    new: usize,
}

impl<'a> Mapper<'a> {
    pub(crate) fn new(wanted: &'a [usize]) -> Self {
        Self {
            wanted,
            out: Vec::with_capacity(wanted.len()),
            old: 0,
            new: 0,
        }
    }

    pub(crate) fn unit(&mut self, old: usize, new: usize) {
        let end = self.old + old;
        while let Some(&p) = self.wanted.get(self.out.len())
            && p < end
        {
            self.out.push(if p <= self.old {
                self.new
            } else {
                self.new + new
            });
        }
        (self.old, self.new) = (end, self.new + new);
    }

    pub(crate) fn skip(&mut self, len: usize) {
        let end = self.old + len;
        while let Some(&p) = self.wanted.get(self.out.len())
            && p < end
        {
            self.out.push(self.new + (p - self.old));
        }
        (self.old, self.new) = (end, self.new + len);
    }

    fn has_none_inside(&self, len: usize) -> bool {
        self.wanted
            .get(self.out.len())
            .is_none_or(|&p| p >= self.old + len)
    }

    pub(crate) fn finish(mut self) -> Vec<usize> {
        let (old, new) = (self.old, self.new);
        let rest = self.wanted[self.out.len()..]
            .iter()
            .map(|p| new + (p - old));
        self.out.extend(rest);
        self.out
    }
}

/// Scanning rule for the shared bounded-carry ingest/decode pipeline.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanMode {
    Internal,
    Mixed,
    Decode,
}

/// Cut an owned `String` into bounded `<= CHUNK_BYTES` `Internal { utf8: true }` chunks.
pub(crate) fn chunks_from_string(s: String) -> Vec<Chunk> {
    if s.is_empty() {
        return Vec::new();
    }
    if s.len() <= CHUNK_BYTES {
        let len = s.len();
        return vec![Chunk::new_internal(Arc::new(s.into_bytes()), 0, len, true)];
    }
    let mut out = Vec::with_capacity(s.len().div_ceil(CHUNK_BYTES));
    let mut at = 0;
    while at < s.len() {
        let mut cut = (at + CHUNK_BYTES).min(s.len());
        while cut > at && !s.is_char_boundary(cut) {
            cut -= 1;
        }
        let part = s.as_bytes()[at..cut].to_vec();
        let len = part.len();
        out.push(Chunk::new_internal(Arc::new(part), 0, len, true));
        at = cut;
    }
    out
}

/// Cut raw `Vec<u8>` chunks into bounded `Raw`/`Internal(utf8)` chunks, zero-copy for `<= CHUNK_BYTES`.
pub(crate) fn chunks_from_raw_iter(
    chunks: impl IntoIterator<Item = Vec<u8>>,
    multibyte: bool,
) -> Vec<Chunk> {
    let mut out = Vec::new();
    for v in chunks {
        if v.is_empty() {
            continue;
        }
        if v.len() <= CHUNK_BYTES {
            let len = v.len();
            out.push(Chunk::new_raw(Arc::new(v), 0, len, multibyte));
        } else {
            for part in v.chunks(CHUNK_BYTES) {
                let len = part.len();
                out.push(Chunk::new_raw(Arc::new(part.to_vec()), 0, len, multibyte));
            }
        }
    }
    out
}

/// Ingest owned `Vec<u8>` chunks with a bounded (`<= 4` B) cross-chunk carry.
pub(crate) fn scan_owned_chunks(
    chunks: impl IntoIterator<Item = Vec<u8>>,
    mode: ScanMode,
) -> Result<Vec<Chunk>, Unheld> {
    let mut scanner = Scanner::new(mode, None);
    for v in chunks {
        if v.is_empty() {
            continue;
        }
        if v.len() <= CHUNK_BYTES {
            let len = v.len();
            scanner.feed(&Arc::new(v), 0, len)?;
        } else {
            for part in v.chunks(CHUNK_BYTES) {
                let len = part.len();
                scanner.feed(&Arc::new(part.to_vec()), 0, len)?;
            }
        }
    }
    scanner.finish()
}

/// Shared bounded-carry scanner over `(SharedBuf, start, end)` slices (each `<= CHUNK_BYTES`).
pub(crate) fn scan_sources(
    sources: impl IntoIterator<Item = (SharedBuf, usize, usize)>,
    mode: ScanMode,
    map: Option<&mut Mapper<'_>>,
) -> Result<Vec<Chunk>, Unheld> {
    let mut scanner = Scanner::new(mode, map);
    for (buf, start, end) in sources {
        if start < end {
            scanner.feed(&buf, start, end)?;
        }
    }
    scanner.finish()
}

struct Scanner<'a, 'm> {
    mode: ScanMode,
    carry: Vec<u8>,
    chars: usize,
    map: Option<&'a mut Mapper<'m>>,
    out: Vec<Chunk>,
}

impl<'a, 'm> Scanner<'a, 'm> {
    fn new(mode: ScanMode, map: Option<&'a mut Mapper<'m>>) -> Self {
        Self {
            mode,
            carry: Vec::new(),
            chars: 0,
            map,
            out: Vec::new(),
        }
    }

    fn feed(&mut self, buf: &SharedBuf, mut start: usize, end: usize) -> Result<(), Unheld> {
        if !self.carry.is_empty() {
            while start < end && self.carry.len() < 5 && (buf[start] & 0xC0) == 0x80 {
                self.carry.push(buf[start]);
                start += 1;
            }
            if start == end && trailing_incomplete(&self.carry) == self.carry.len() {
                return Ok(());
            }
            let cbuf = Arc::new(std::mem::take(&mut self.carry));
            let clen = cbuf.len();
            self.scan_slice(&cbuf, 0, clen)?;
        }
        if start < end {
            let tail = trailing_incomplete(&buf[start..end]);
            let body_end = end - tail;
            if tail > 0 {
                self.carry.extend_from_slice(&buf[body_end..end]);
            }
            if start < body_end {
                self.scan_slice(buf, start, body_end)?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<Chunk>, Unheld> {
        if !self.carry.is_empty() {
            let cbuf = Arc::new(std::mem::take(&mut self.carry));
            let len = cbuf.len();
            self.scan_slice(&cbuf, 0, len)?;
        }
        Ok(self.out)
    }

    fn scan_slice(&mut self, buf: &SharedBuf, start: usize, end: usize) -> Result<(), Unheld> {
        let slice = &buf[start..end];
        let can_fast = self
            .map
            .as_deref()
            .is_none_or(|m| m.has_none_inside(slice.len()));
        if can_fast && simdutf8::basic::from_utf8(slice).is_ok() {
            let chunk = Chunk::new_internal(buf.clone(), start, end, true);
            self.chars += chunk.chars;
            if let Some(m) = self.map.as_deref_mut() {
                m.skip(slice.len());
            }
            self.out.push(chunk);
            return Ok(());
        }
        scan_slow(
            buf,
            start,
            end,
            self.mode,
            &mut self.chars,
            self.map.as_deref_mut(),
            &mut self.out,
        )
    }
}

/// Trailing bytes (`0..=4`) at the end of `bytes` that form an incomplete sequence.
fn trailing_incomplete(bytes: &[u8]) -> usize {
    let len = bytes.len();
    if len == 0 || bytes[len - 1] < 0x80 {
        return 0;
    }
    let lo = len.saturating_sub(4);
    let mut pos = len - 1;
    while pos > lo && (bytes[pos] & 0xC0) == 0x80 {
        pos -= 1;
    }
    let expected = match bytes[pos] {
        0xC0..0xE0 => 2,
        0xE0..0xF0 => 3,
        0xF0..0xF8 => 4,
        0xF8 => 5,
        _ => 1,
    };
    let rem = len - pos;
    if rem < expected && bytes[pos + 1..].iter().all(|&b| (b & 0xC0) == 0x80) {
        rem
    } else {
        0
    }
}

fn flush_run(
    buf: &SharedBuf,
    enc: Encoding,
    start: usize,
    end: usize,
    raw_bytes: &mut Vec<u8>,
    out: &mut Vec<Chunk>,
) {
    if !raw_bytes.is_empty() {
        let raw = std::mem::take(raw_bytes);
        let len = raw.len();
        out.push(Chunk::new_raw(Arc::new(raw), 0, len, true));
    } else if start < end {
        out.push(match enc {
            Encoding::Internal { utf8 } => Chunk::new_internal(buf.clone(), start, end, utf8),
            Encoding::Raw { multibyte } => Chunk::new_raw(buf.clone(), start, end, multibyte),
        });
    }
}

fn classify_step(
    rest: &[u8],
    mode: ScanMode,
    chars: usize,
) -> Result<(Encoding, usize, usize, Option<u8>), Unheld> {
    match mode {
        ScanMode::Internal => {
            let (code, w) = internal::decode(rest).ok_or(Unheld::Malformed)?;
            if char::from_u32(code).is_some() {
                simdutf8::basic::from_utf8(&rest[..w]).map_err(|_| Unheld::Malformed)?;
                Ok((Encoding::Internal { utf8: true }, w, w, None))
            } else if w == 2 && code > 0x3F_FF7F {
                let raw = u8::try_from(code - BYTE8_OFFSET).map_err(|_| Unheld::Malformed)?;
                Ok((Encoding::Raw { multibyte: true }, w, w, Some(raw)))
            } else if (w == 3 && (0xD800..=0xDFFF).contains(&code))
                || (w == 4 && (0x11_0000..=0x1F_FFFF).contains(&code))
            {
                Ok((Encoding::Internal { utf8: false }, w, w, None))
            } else if w == 5 && (0x20_0000..=0x3F_FF7F).contains(&code) {
                Err(Unheld::FiveByte { code, chars })
            } else {
                Err(Unheld::Malformed)
            }
        }
        ScanMode::Mixed => {
            let w = internal::sequence_len(rest);
            if w >= 1 && simdutf8::basic::from_utf8(&rest[..w]).is_ok() {
                Ok((Encoding::Internal { utf8: true }, w, w, None))
            } else {
                Ok((Encoding::Raw { multibyte: true }, 1, 2, None))
            }
        }
        ScanMode::Decode => {
            let w = internal::sequence_len(rest);
            if w == 5 {
                let code = internal::decode(rest).map_or(0, |(c, _)| c);
                return Err(Unheld::FiveByte { code, chars });
            }
            if w >= 1 {
                let utf8 = w == 1
                    || internal::decode(rest).is_some_and(|(c, _)| char::from_u32(c).is_some());
                Ok((Encoding::Internal { utf8 }, w, w, None))
            } else {
                Ok((Encoding::Raw { multibyte: true }, 1, 2, None))
            }
        }
    }
}

fn scan_slow(
    buf: &SharedBuf,
    start: usize,
    end: usize,
    mode: ScanMode,
    chars: &mut usize,
    mut map: Option<&mut Mapper<'_>>,
    out: &mut Vec<Chunk>,
) -> Result<(), Unheld> {
    let slice = &buf[start..end];
    let (mut at, mut run_enc, mut run_start) = (0usize, None, 0usize);
    let mut raw_buf: Vec<u8> = Vec::new();
    while at < slice.len() {
        let (enc, old_w, new_w, decoded_raw) = classify_step(&slice[at..], mode, *chars)?;
        if run_enc != Some(enc) {
            if let Some(e) = run_enc {
                flush_run(buf, e, start + run_start, start + at, &mut raw_buf, out);
            }
            (run_enc, run_start) = (Some(enc), at);
        }
        if let Some(b) = decoded_raw {
            raw_buf.push(b);
        }
        if let Some(m) = map.as_deref_mut() {
            m.unit(old_w, new_w);
        }
        at += old_w;
        *chars += 1;
    }
    if let Some(e) = run_enc {
        flush_run(buf, e, start + run_start, end, &mut raw_buf, out);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_inside_raw_multibyte_chunk_at_gnu_positions() {
        let c = Chunk::new_raw(Arc::new(b"a\x80\n\xffz".to_vec()), 0, 5, true);
        assert_eq!((c.gnu_len(), c.chars), (7, 5));
        assert!(c.is_boundary(0) && c.is_boundary(1) && !c.is_boundary(2) && c.is_boundary(3));
        assert!(c.is_boundary(4) && !c.is_boundary(5) && c.is_boundary(6) && c.is_boundary(7));
        assert_eq!(c.char_at(1), Some((0x3F_FF80, 2)));
        assert_eq!(c.char_at(2), None);
        assert_eq!(
            crate::Text::new(&crate::Piece::raw_multibyte(b"a\x80\n\xffz"), true)
                .cursor()
                .char_before(3),
            Some((0x3F_FF80, 2))
        );
        assert_eq!(c.byte_after_newline(0), 4);

        let (left, right) = c.split(4);
        assert_eq!((left.gnu_len(), left.chars, left.raw_slice()), (4, 3, &b"a\x80\n"[..]));
        assert_eq!((right.gnu_len(), right.chars, right.raw_slice()), (3, 2, &b"\xffz"[..]));
        assert_eq!(right.char_at(0), Some((0x3F_FFFF, 2)));
        assert_eq!(right.char_at(2), Some((u32::from('z'), 1)));

        let (r_left, r_right) = right.split(2);
        assert_eq!(
            (r_left.enc, r_right.enc),
            (
                Encoding::Raw { multibyte: true },
                Encoding::Internal { utf8: true }
            )
        );
    }

    #[test]
    fn mixed_input_splits_into_utf8_and_raw_chunks() {
        let chunks = scan_owned_chunks([b"hello \xc3\xa9 \xff\xfe world".to_vec()], ScanMode::Mixed)
            .expect("mixed");
        let slices: Vec<_> = chunks.iter().map(Chunk::as_slice).collect();
        assert_eq!(
            slices,
            vec![
                Slice::Utf8("hello é "),
                Slice::Raw(b"\xff\xfe"),
                Slice::Utf8(" world"),
            ]
        );
    }

    #[test]
    fn cross_chunk_carry_joins_split_multibyte_sequences() {
        let chunks = scan_owned_chunks([b"hi \xc3".to_vec(), b"\xa9!".to_vec()], ScanMode::Internal)
            .expect("internal");
        let joined: String = chunks
            .iter()
            .map(|c| c.as_slice().as_str().expect("utf8"))
            .collect();
        assert_eq!(joined, "hi é!");
    }
}

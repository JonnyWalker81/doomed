//! Zero-copy chunk access and conversion helpers on [`Piece`] and [`Text`] for
//! streaming file I/O.

use crate::chunk::{Chunk, Encoding, ScanMode, scan_sources};
use crate::text::{Piece, PieceData, Text};
use std::ops::{ControlFlow, Range};
use std::sync::Arc;

fn slice_has_extended_raw(bytes: &[u8], enc: Encoding) -> bool {
    match enc {
        Encoding::Internal { utf8: true } => false,
        Encoding::Raw { .. } => bytes.iter().any(|&b| (0xF4..=0xFB).contains(&b)),
        Encoding::Internal { utf8: false } => bytes
            .windows(2)
            .any(|w| w[0] == 0xC1 && (0xB4..=0xBB).contains(&w[1])),
    }
}

impl Piece {
    /// Whether this piece contains any `\n` byte, in O(1).
    #[must_use]
    pub fn has_newlines(&self) -> bool {
        self.summary.newlines > 0
    }

    /// Whether every byte in this piece is 7-bit ASCII, in O(1).
    #[must_use]
    pub fn is_ascii(&self) -> bool {
        !self.summary.non_ascii
    }

    /// Backing storage bytes owned by this piece, for heap accounting.
    #[must_use]
    pub fn storage_bytes(&self, capacity: bool) -> usize {
        match &self.data {
            PieceData::Inline { .. } => 0,
            PieceData::Chunks(chunks) => chunks
                .iter()
                .map(|c| if capacity { c.buf.capacity() } else { c.end - c.start })
                .sum(),
        }
    }

    /// Visit raw backing slices of this piece in order without copying.
    pub fn for_each_raw_slice<B>(
        &self,
        mut f: impl FnMut(&[u8]) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        match &self.data {
            PieceData::Inline { buf, len, .. } => {
                let s = &buf[..usize::from(*len)];
                if !s.is_empty() {
                    f(s)?;
                }
            }
            PieceData::Chunks(chunks) => {
                for c in chunks.iter() {
                    let s = c.raw_slice();
                    if !s.is_empty() {
                        f(s)?;
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// Copy raw byte range `range` out of a unibyte piece into `out`.
    pub fn copy_raw_range(&self, range: Range<usize>, out: &mut Vec<u8>) {
        if range.is_empty() {
            return;
        }
        let mut off = 0usize;
        let _ = self.for_each_raw_slice(|slice| {
            let end = off + slice.len();
            if end > range.start && off < range.end {
                let lo = range.start.saturating_sub(off);
                let hi = range.end.min(end) - off;
                out.extend_from_slice(&slice[lo..hi]);
            }
            off = end;
            if off >= range.end {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
    }

    /// Re-tag a raw/unibyte piece as `multibyte` (zero-copy over shared chunks).
    #[must_use]
    pub fn retag_raw(self, multibyte: bool) -> Self {
        if self.multibyte == multibyte || !self.summary.has_raw {
            return Self { multibyte, ..self };
        }
        match &self.data {
            PieceData::Inline { buf, len, .. } => {
                Self::inline_raw(&buf[..usize::from(*len)], multibyte)
            }
            PieceData::Chunks(chunks) => {
                let mapped: Vec<Chunk> = chunks
                    .iter()
                    .map(|c| c.with_raw_multibyte(multibyte))
                    .collect();
                Self::from_chunks(mapped, multibyte)
            }
        }
    }

    /// Decode a unibyte piece as UTF-8/raw mixed text without copying valid chunks.
    #[must_use]
    pub fn decode_utf8_mixed(self, multibyte: bool) -> Self {
        if !multibyte || !self.summary.has_raw {
            return self.retag_raw(multibyte);
        }
        match &self.data {
            PieceData::Inline { buf, len, .. } => {
                let slice = &buf[..usize::from(*len)];
                Self::from_bytes_chunks([slice.to_vec()], true)
            }
            PieceData::Chunks(chunks) => {
                let sources = chunks.iter().map(|c| (Arc::clone(&c.buf), c.start, c.end));
                let decoded = scan_sources(sources, ScanMode::Mixed, None).unwrap_or_default();
                Self::from_chunks(decoded, true)
            }
        }
    }

    /// Whether a multibyte mixed piece contains raw octets in `0xF4..=0xFB`
    /// that could form Emacs-extended UTF-8 (`> U+10FFFF`) or five-byte forms.
    #[must_use]
    pub fn has_extended_utf8_raw(&self) -> bool {
        if !self.summary.has_raw {
            return false;
        }
        match &self.data {
            PieceData::Inline { buf, len, enc } => {
                slice_has_extended_raw(&buf[..usize::from(*len)], *enc)
            }
            PieceData::Chunks(chunks) => chunks
                .iter()
                .any(|c| slice_has_extended_raw(c.raw_slice(), c.enc)),
        }
    }

    /// Flatten a unibyte piece's raw bytes into a contiguous `Vec<u8>`.
    #[must_use]
    pub fn to_raw_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len());
        let _ = self.for_each_raw_slice::<()>(|slice| {
            out.extend_from_slice(slice);
            ControlFlow::Continue(())
        });
        out
    }
}

impl Text {
    /// Extract the entire text as a [`Piece`] sharing every backing chunk (zero copy).
    #[must_use]
    pub fn to_piece(&self) -> Piece {
        if self.len_bytes() == 0 {
            return Piece::empty(self.is_multibyte());
        }
        let chunks: Vec<Chunk> = self.tree().items().cloned().collect();
        Piece::from_chunks(chunks, self.is_multibyte())
    }
}

//! An insert that fits the chunk holding its position goes into that chunk:
//! one path update, where a split and two merges walk the tree three times
//! and leave a node per insert behind (undo's reinsertions, one per line a
//! filter deleted, cost about 40K instructions each that way).
use super::{Piece, PieceData, Text};
use crate::chunk::{BLOCK_BYTES, CHUNK_BYTES, Chunk, Encoding, TextSummary, count_raw_metrics};
use std::sync::Arc;

impl Text {
    /// Insert PIECE at byte AT into the chunk that ends at or holds AT,
    /// when its bytes fit there; false, changing no text, when they do not
    /// (the path to it may have been copied from a snapshot's).
    pub(super) fn insert_within(&mut self, at: usize, piece: &Piece) -> bool {
        let Some((bytes, enc)) = piece.flat() else { return false };
        let probe = at.saturating_sub(1);
        // One walk down: the chunk holding the byte before AT takes the
        // bytes, and each node on the path adds their summary.
        self.tree.grow_at(probe, &piece.summary, |chunk, local| {
            let fits = chunk.takes(bytes, enc, piece.summary.non_ascii);
            if fits { chunk.insert_bytes(local + (at - probe), bytes, piece.summary); }
            fits
        })
    }

    /// Whether every character is one byte: then a character count is a
    /// byte count.
    pub(super) fn one_byte_chars(&self) -> bool {
        self.tree.summary_ref().is_none_or(|s| s.chars == s.bytes)
    }
}

impl Piece {
    /// The piece's bytes when they lie in one place with no block table.
    fn flat(&self) -> Option<(&[u8], Encoding)> {
        match &self.data {
            PieceData::Inline { buf, len, enc } => Some((&buf[..usize::from(*len)], *enc)),
            PieceData::Chunks(chunks) => match &**chunks {
                [chunk] if chunk.blocks.is_none() => Some((chunk.raw_slice(), chunk.enc)),
                _ => None,
            },
        }
    }
}

/// The most a shared chunk is copied to take an insert. A larger one is
/// split instead, its new piece a small chunk of its own: a snapshot held
/// between keys then costs each key a small copy, not a chunk's.
const COPY_BYTES: usize = 4096;

impl Chunk {
    /// Whether BYTES of ENC fit in this chunk with no block table, as an
    /// append to it asked, and it owns its buffer or is small to copy.
    fn takes(&self, bytes: &[u8], enc: Encoding, non_ascii: bool) -> bool {
        let len = self.raw_len() + bytes.len();
        self.enc == enc
            && self.blocks.is_none()
            && len <= CHUNK_BYTES
            && ((self.is_ascii() && !non_ascii) || len <= BLOCK_BYTES)
            && (self.owns_buf() || self.raw_len() <= COPY_BYTES)
    }

    /// Whether the chunk is its whole buffer and the only holder of it.
    fn owns_buf(&self) -> bool {
        self.start == 0 && self.end == self.buf.len() && Arc::strong_count(&self.buf) == 1 && Arc::weak_count(&self.buf) == 0
    }

    /// Insert BYTES, whose metrics are SUMMARY, at GNU offset LOCAL: in
    /// place when the chunk owns its whole buffer, else into a copy.
    fn insert_bytes(&mut self, local: usize, bytes: &[u8], summary: TextSummary) {
        let mid = if self.is_expanded_raw() { self.raw_multibyte_pos(local).0 } else { local };
        let whole = self.owns_buf();
        if let Some(buf) = Arc::get_mut(&mut self.buf).filter(|_| whole) {
            buf.splice(mid..mid, bytes.iter().copied());
        } else {
            let old = &self.buf[self.start..self.end];
            let mut buf = Vec::with_capacity(old.len() + bytes.len());
            buf.extend_from_slice(&old[..mid]);
            buf.extend_from_slice(bytes);
            buf.extend_from_slice(&old[mid..]);
            (self.buf, self.start, self.block_origin) = (Arc::new(buf), 0, 0);
        }
        self.end = self.buf.len();
        self.chars += summary.chars;
        self.newlines += summary.newlines;
        if matches!(self.enc, Encoding::Raw { .. }) {
            self.high_bytes += count_raw_metrics(bytes).0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(n: usize) -> Vec<u8> {
        (0..n).flat_map(|i| format!("line {i} {}\n", "x".repeat(i % 37)).into_bytes()).collect()
    }

    /// A filter's deletions forward, then undo's reinsertions backward,
    /// with a snapshot held across each: the text comes back, the
    /// snapshots never change, and the tree stays shallow.
    #[test]
    fn undo_reinsertions_land_in_their_chunks() {
        let whole = lines(20_000);
        let mut text = Text::new(&Piece::from_bytes(whole.clone(), true), true);
        let mut gone = Vec::new();
        let mut at = 0;
        while let Some(nl) = whole[at..].iter().position(|&b| b == b'\n') {
            let end = at + nl + 1;
            if (at / 7) % 5 == 0 {
                let cut = at - gone.iter().map(|(_, p): &(usize, Piece)| p.len()).sum::<usize>();
                gone.push((cut, text.remove(cut..cut + (end - at), true).expect("kept")));
            }
            at = end;
        }
        for (cut, piece) in gone.iter().rev() {
            let before = text.clone();
            let seen = before.bytes(0..before.len_bytes()).into_owned();
            text.insert(*cut, piece);
            assert_eq!(before.bytes(0..before.len_bytes()), seen.as_slice());
        }
        assert_eq!(text.bytes(0..text.len_bytes()), whole.as_slice());
        assert_eq!((text.len_chars(), text.tree.summary().newlines), (whole.len(), 20_000));
        assert!(text.depth() < 48, "depth {}: the heap order broke", text.depth());
    }

    /// Keys typed into a full chunk with a snapshot held before each: the
    /// first splits it, the rest go into the small chunk it left, and no
    /// snapshot changes.
    #[test]
    fn keys_under_held_snapshots_copy_a_small_chunk() {
        let mut text = Text::new(&Piece::from_bytes(vec![b'a'; CHUNK_BYTES], true), true);
        let mut held = Vec::new();
        for i in 0..100 {
            held.push(text.clone());
            text.insert(100 + i, &Piece::internal(b"k").expect("held"));
        }
        assert_eq!(text.tree.count(), 3, "one split, then the keys' own chunk");
        assert_eq!(&text.bytes(98..202)[..], [&b"aa"[..], &[b'k'; 100], b"aa"].concat().as_slice());
        assert!(held.iter().enumerate().all(|(i, t)| t.len_bytes() == CHUNK_BYTES + i));
    }

    #[test]
    fn multibyte_and_raw_inserts_keep_their_metrics() {
        let mut text = Text::new(&Piece::internal("aé\nb".as_bytes()).expect("held"), true);
        text.insert(1, &Piece::internal("ü\n".as_bytes()).expect("held"));
        assert_eq!(text.bytes(0..text.len_bytes()), "aü\né\nb".as_bytes());
        assert_eq!((text.len_chars(), text.tree.summary().newlines), (6, 2));
        assert_eq!((text.char_of_byte(3), text.byte_of_char(4)), (2, 6));
        let mut raw = Text::new(&Piece::raw_multibyte(b"ab\xff"), true);
        raw.insert(1, &Piece::raw_multibyte(b"\xfe"));
        assert_eq!((raw.len_chars(), raw.len_bytes()), (4, 6));
        assert_eq!(raw.code_at(1), Text::new(&Piece::raw_multibyte(b"\xfe"), true).code_at(0));
    }
}

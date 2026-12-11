//! Removing text: one range, or many in one pass. A pass over many spans
//! cuts only the chunks they meet into views of what each keeps, as a
//! range at a time leaves them, and shares every other chunk: one walk
//! over the spans' cover, where a range at a time splits and merges the
//! tree twice for each.
use super::{Piece, Text};
use crate::chunk::Chunk;
use crate::tree::Tree;
use std::ops::Range;

impl Text {
    /// Remove RANGE (on checked character boundaries), returning it when KEEP.
    pub(crate) fn remove(&mut self, range: Range<usize>, keep: bool) -> Option<Piece> {
        let mut mid = self.tree.split_off(range.start);
        let rest = mid.split_off(range.end - range.start);
        self.tree.append(rest);
        keep.then(|| Piece::from_chunks(mid.items().cloned().collect(), self.multibyte))
    }

    /// Remove SPANS, ascending, disjoint and non-empty ranges on checked
    /// character boundaries of the text as it is: what removing each in
    /// turn, from the last, leaves.
    pub(crate) fn remove_spans(&mut self, spans: &[Range<usize>]) {
        let (Some(first), Some(last)) = (spans.first(), spans.last()) else { return };
        let mut cover = self.tree.split_off(first.start);
        let rest = cover.split_off(last.end - first.start);
        let (mut gaps, mut kept, mut at) = (Gaps { spans, next: 0 }, Vec::new(), first.start);
        for chunk in cover.items() {
            let end = at + chunk.gnu_len();
            match gaps.kept(at..end) {
                None => kept.push(chunk.clone()),
                Some(ranges) => views(chunk, ranges.iter().map(|range| range.start - at..range.end - at), &mut kept),
            }
            at = end;
        }
        self.tree.append(Tree::from_items(kept));
        self.tree.append(rest);
    }
}

/// Views of CHUNK for LOCAL, ascending ranges of it, onto OUT: cut from
/// the left, so each cut counts no more than what it passes.
fn views(chunk: &Chunk, local: impl Iterator<Item = Range<usize>>, out: &mut Vec<Chunk>) {
    let (mut rest, mut from) = (chunk.clone(), 0);
    for range in local {
        let len = rest.gnu_len();
        out.push(rest.slice_chunk(range.start - from..range.end - from));
        if range.end - from < len {
            rest = rest.slice_chunk(range.end - from..len);
        }
        from = range.end;
    }
}

/// The spans a pass has still to meet, in order.
struct Gaps<'a> {
    spans: &'a [Range<usize>],
    next: usize,
}

impl Gaps<'_> {
    /// What CHUNK, a chunk's range, keeps of itself, or None when no span
    /// meets it.
    fn kept(&mut self, chunk: Range<usize>) -> Option<Vec<Range<usize>>> {
        while self.spans.get(self.next).is_some_and(|span| span.end <= chunk.start) {
            self.next += 1;
        }
        if self.spans.get(self.next).is_none_or(|span| span.start >= chunk.end) {
            return None;
        }
        let (mut kept, mut from) = (Vec::new(), chunk.start);
        while let Some(span) = self.spans.get(self.next).filter(|span| span.start < chunk.end) {
            if span.start > from { kept.push(from..span.start); }
            from = from.max(span.end);
            if span.end > chunk.end { break; }
            self.next += 1;
        }
        if from < chunk.end { kept.push(from..chunk.end); }
        Some(kept)
    }
}

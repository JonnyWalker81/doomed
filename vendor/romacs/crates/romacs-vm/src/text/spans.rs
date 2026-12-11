//! Many deletions of a text in one store pass (`Buffer::delete_spans`):
//! what `replace_piece_checked` of each span by nothing in turn leaves,
//! point, the narrowing, the derived indexes, the edit entry and the
//! modification ticks moved span by span. Not for a text tree-sitter
//! parses, whose parsers read the text each change leaves.

use super::{Text, TextBody};
use crate::Result;
use crate::coordinates::ByteOffset;
use romacs_store::overlays::OverlayId;
use std::ops::Range;

/// A deletion: its bytes and characters (0-based offsets), in the text as
/// the deletions before it leave it.
pub(crate) struct Span {
    pub(crate) bytes: Range<usize>,
    pub(crate) chars: Range<usize>,
}

impl Text {
    /// Delete SPANS in turn, ascending and non-empty: the overlays they
    /// left zero-sized, or an error, nothing deleted.
    pub(crate) fn delete_spans(&mut self, spans: &[Span]) -> Result<Vec<OverlayId>> {
        if !self.body.treesit.is_empty() {
            return Err("tree-sitter reads every deletion".into());
        }
        let emptied = self.body.delete_spans_body(spans)?;
        for span in spans {
            let (start, end) = (span.bytes.start, span.bytes.end);
            let shift = |p: ByteOffset| ByteOffset(if p.0 <= start { p.0 } else if p.0 <= end { start } else { p.0 - (end - start) });
            self.point = shift(self.point);
            self.restriction = shift(self.restriction.start)..shift(self.restriction.end);
            self.state.record_text_change(span.chars.len());
        }
        Ok(emptied)
    }
}

impl TextBody {
    fn delete_spans_body(&mut self, spans: &[Span]) -> Result<Vec<OverlayId>> {
        self.sync_syntax_properties();
        let bytes: Vec<Range<usize>> = spans.iter().map(|span| span.bytes.clone()).collect();
        let mut place = romacs_store::Place::whole(self.len_bytes());
        let deleted = self.store.delete_spans(&bytes, &mut place).map_err(|_| "index out of range")?;
        self.cursor.get_mut().reset();
        self.bump_syntax_gen();
        let mut len = self.len_bytes() + bytes.iter().map(ExactSizeIterator::len).sum::<usize>();
        for span in spans {
            self.edit_derived(span.chars.start, span.chars.end, 0);
            len -= span.bytes.len();
            self.edits.record(span.bytes.start, 0, len);
            self.unshown.charge(span.bytes.len());
        }
        Ok(deleted.emptied)
    }
}

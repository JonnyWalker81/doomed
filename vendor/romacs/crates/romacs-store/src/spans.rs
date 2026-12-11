//! Many deletions in one pass: what applying an `Op::Delete` for each of a
//! list of spans leaves, with the text, properties and markers each walked
//! once over the spans' cover rather than split and merged for every span.
//! The log still holds each deletion as its own op, so readers that follow
//! the text by its ops (`since`, transactions) see the deletions one by one.

use crate::apply::shift_out;
use crate::buffer::{Buffer, Error, Place};
use crate::ops::Op;
use crate::overlays::OverlayId;
use crate::props::{PropSet, Value};
use crate::runs::Runs;
use std::ops::Range;
use std::sync::Arc;

/// What a pass of deletions did to overlays, as `Delta` reports it for one.
#[derive(Debug, Default)]
pub struct Deleted {
    /// Overlays the deletions emptied that evaporated.
    pub evaporated: Vec<OverlayId>,
    /// Zero-sized overlays left at a deletion whose `evaporate` flag is false.
    pub emptied: Vec<OverlayId>,
}

impl<V: Value> Buffer<V> {
    /// Delete SPANS in turn, each a non-empty byte range of the text as the
    /// deletions before it leave it and none starting before the start of
    /// the one before: what `apply` of an `Op::Delete` without its removed
    /// text for each does, PLACE shifted alike, in one pass. A span outside
    /// the text, the narrowing or a character boundary refuses the pass,
    /// which then changes nothing.
    ///
    /// # Errors
    ///
    /// `Error::Range` for the first span out of place, or the error the
    /// text gives for one off a character boundary.
    pub fn delete_spans(&mut self, spans: &[Range<usize>], place: &mut Place) -> Result<Deleted, Error> {
        if spans.is_empty() {
            return Ok(Deleted::default());
        }
        let original = self.original_spans(spans, place)?;
        self.text.remove_spans(&original);
        self.remove_prop_spans(&original);
        if !self.markers.is_empty() {
            Arc::make_mut(&mut self.markers).delete_spans(&original);
        }
        let mut deleted = Deleted::default();
        for span in spans {
            if !self.overlays.is_empty() {
                let (evaporated, emptied) = Arc::make_mut(&mut self.overlays).delete_text_report(span.start, span.end);
                deleted.evaporated.extend(evaporated);
                deleted.emptied.extend(emptied);
            }
            place.begv = shift_out(place.begv, span);
            place.zv = shift_out(place.zv, span);
            place.point = shift_out(place.point, span);
            self.modiff += 1;
            self.log_op(Op::Delete { range: span.clone(), keep: false });
        }
        self.chars_modiff = self.modiff;
        Ok(deleted)
    }

    /// SPANS, each as the deletions before it leave the text, as ranges of
    /// the text before any: refused unless each is non-empty, starts no
    /// earlier than the one before, and lies on character boundaries in
    /// the text and within PLACE's narrowing as it then is.
    fn original_spans(&self, spans: &[Range<usize>], place: &Place) -> Result<Vec<Range<usize>>, Error> {
        let (mut begv, mut zv, mut gone, mut start) = (place.begv, place.zv, 0, 0);
        let mut original = Vec::with_capacity(spans.len());
        for span in spans {
            if span.is_empty() || span.start < start || span.start < begv || span.end > zv {
                return Err(Error::Range(span.clone()));
            }
            let moved = span.start + gone..span.end + gone;
            self.check_range(&moved)?;
            (begv, zv, gone, start) = (shift_out(begv, span), shift_out(zv, span), gone + span.len(), span.start);
            original.push(moved);
        }
        Ok(original)
    }

    /// The property runs without SPANS, ascending ranges of the text as it
    /// is: the runs the cover keeps, merged and spliced back in its place.
    fn remove_prop_spans(&mut self, spans: &[Range<usize>]) {
        let (Some(first), Some(last)) = (spans.first(), spans.last()) else { return };
        let cover = first.start..last.end;
        let (mut next, mut kept) = (0, Vec::<(usize, PropSet<V>)>::new());
        for (run, set) in self.props.iter(cover.clone()) {
            let mut from = run.start;
            while from < run.end {
                while spans.get(next).is_some_and(|span| span.end <= from) { next += 1; }
                let (upto, resume) = match spans.get(next) {
                    Some(span) if span.start < run.end => (span.start.max(from), span.end.min(run.end)),
                    _ => (run.end, run.end),
                };
                if upto > from { kept.push((upto - from, set.clone())); }
                from = resume;
            }
        }
        self.props.splice(cover, Runs::from_runs(kept));
    }
}

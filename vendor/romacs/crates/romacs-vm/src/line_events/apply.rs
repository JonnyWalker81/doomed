//! A plan's deletions after its first, made natively: what replace.el's
//! `replace--delete-line-spans` loop does, `goto-char` and `delete-region`
//! span by span, when no Lisp would run between them. What is left out is
//! the per-deletion bracket that would find nothing to run, decided once
//! for the spans' cover. A run of deletions no marker lies at goes to the
//! store in one pass (`Text::delete_spans`), each one's undo record made
//! first as the kernel makes it, which a marker would add to; a span with
//! a marker goes through the kernel `delete-region` uses
//! (`Vm::delete_change`), as does a call's first span, whose undo record
//! may note the buffer's first change.
use crate::coordinates::ByteOffset;
use crate::data::Object;
use crate::prim::Fault;
use crate::text::spans::Span;
use crate::Value;

type Faulty<T> = std::result::Result<T, Fault>;

/// Whether SPANS from index FROM lie, one after another as each deletion
/// leaves the text, within the accessible BEGV..ZV with their points, and
/// each deletes something: the cover of what they delete, else None.
fn spans_cover(spans: &[usize], from: usize, begv: usize, zv: usize) -> Option<(usize, usize)> {
    let mut end = zv;
    for span in spans.chunks_exact(3).skip(from) {
        let (start, stop, point) = (span[0], span[1], span[2]);
        if start < begv || start >= stop || stop > end || point < begv || point > end { return None; }
        end -= stop - start;
    }
    let mut placed = super::placed_spans(spans, from);
    let first = placed.next()?;
    Some(placed.fold(first, |(a, b), (start, end)| (a.min(start), b.max(end))))
}

/// The bytes a run covers before it ends, so that a quit is polled for
/// after no more work than a megabyte's text, undo strings and derived edits.
const RUN_BYTES: usize = 1 << 20;

/// Where position AT is once START..END is deleted.
fn shifted(at: usize, deleted: std::ops::Range<usize>) -> usize {
    if at <= deleted.start { at } else if at <= deleted.end { deleted.start } else { at - deleted.len() }
}

impl crate::Vm {
    /// Whether SPANS from index FROM may be deleted with no Lisp run between
    /// them: they lie in the accessible text, and a change of their cover
    /// would run no hook, no undo notice, no lock and no region save, no
    /// `deactivate-mark` watcher, nor combine, defer or drain an
    /// after-change call. Claims the buffer for writing and deactivates the
    /// mark as a change does; else nothing done.
    pub(crate) fn line_spans_quiet(&mut self, spans: &[usize], from: usize) -> Faulty<bool> {
        let (_, begv, zv) = self.point_extent()?;
        let natural = |n: i64| usize::try_from(n).unwrap_or(0);
        let Some((start, end)) = spans_cover(spans, from, natural(begv), natural(zv)) else { return Ok(false) };
        let (start, end) = (i64::try_from(start).unwrap_or(i64::MAX), i64::try_from(end).unwrap_or(i64::MAX));
        let prepared = self.prepare_change(start, end)?;
        if prepared.before || prepared.after {
            return Ok(false);
        }
        if !prepared.inhibited {
            if self.after_changes_combined()? || self.after_changes_pending()? || self.mark_deactivation_heard() { return Ok(false); }
            self.mark_deactivated()?;
        }
        Ok(true)
    }

    /// `combine-after-change-calls` is on: whether each deletion's
    /// after-change call is deferred turns on the overlays the ones before
    /// left, an evaporating one among them.
    fn after_changes_combined(&mut self) -> Faulty<bool> {
        let slot = self.known_slot(crate::known::Known::CombineAfterChangeCalls);
        Ok(self.change_value(slot)? != Value::NIL)
    }

    /// A watcher hears `deactivate-mark` set, or a native write waits for
    /// one: each deletion's setting is then an event of its own.
    fn mark_deactivation_heard(&mut self) -> bool {
        let slot = self.known_slot(crate::known::Known::DeactivateMark);
        self.variable_trapped(self.indirect_variable(slot)) || !self.mutator.deferred_writes.is_empty()
    }

    /// `(goto-char POINT)` and `(delete-region START END)` for SPAN, its
    /// start, end and point, by the deletion kernel alone.
    pub(crate) fn line_span_delete(&mut self, span: &[usize]) -> Faulty<()> {
        let index = self.buffer_index().map_err(Fault::Error)?;
        let position = |n: usize| i64::try_from(n).map_err(|error| Fault::Error(error.to_string()));
        let point = self.line_byte(index, position(span[2])?)?;
        self.text_at_mut(index).map_err(Fault::Error)?.set_point(ByteOffset(point));
        self.delete_change(position(span[0])?, position(span[1])?, false)?;
        Ok(())
    }

    /// Delete SPANS from index AT, at most LIMIT of them: a run no marker
    /// lies at in one store pass, else the span at AT by the kernel. The
    /// index after the last deleted.
    pub(crate) fn line_spans_some(&mut self, spans: &[usize], at: usize, limit: usize) -> Faulty<usize> {
        let index = self.buffer_index().map_err(Fault::Error)?;
        let run = if self.line_spans_batchable(index) { self.line_spans_run(index, spans, at, limit)? } else { 0 };
        if run > 0 {
            return Ok(at + run);
        }
        self.line_span_delete(&spans[3 * at..3 * at + 3])?;
        Ok(at + 1)
    }

    /// Whether buffer INDEX's text may take deletions in one store pass: a
    /// live multibyte buffer of its own that tree-sitter does not parse,
    /// with no properties when undo records: a run takes its undo strings
    /// before any deletion, and a deletion that joins two equal property
    /// runs would give the next string the plist of the run before.
    fn line_spans_batchable(&mut self, index: usize) -> bool {
        let recording = self.undo_list_of(index) != Value::TRUE;
        let Some(Object::Buffer(b)) = self.objects.get(index) else { return false };
        b.state.live && b.base == Value::NIL && b.indirect.is_empty() && b.text.treesit.is_empty() && !(recording && b.has_intervals())
    }

    /// Delete the longest run of SPANS from index AT, at most LIMIT and
    /// covering at most `RUN_BYTES`, none starting before the one before and
    /// none with a marker in, at the edge of, or between them, in one store
    /// pass, recording each deletion's undo first: the spans deleted, none
    /// when AT's has a marker.
    fn line_spans_run(&mut self, index: usize, spans: &[usize], at: usize, limit: usize) -> Faulty<usize> {
        let recording = self.undo_list_of(index) != Value::TRUE;
        let (mut run, mut gone) = (Vec::new(), (0, 0));
        let mut cover: Option<(usize, usize)> = None;
        for span in spans.chunks_exact(3).skip(at).take(limit) {
            let [start, end, point] = [span[0], span[1], span[2]].map(|n| i64::try_from(n).unwrap_or(i64::MAX));
            if gone.0 >= RUN_BYTES || run.last().is_some_and(|last: &Span| span[0] - 1 < last.chars.start) {
                break;
            }
            let (a, z) = (self.line_byte(index, start + gone.1)?, self.line_byte(index, end + gone.1)?);
            let cover_start = cover.map_or(a, |(first_a, _)| first_a);
            if z.saturating_sub(cover_start) > RUN_BYTES {
                break;
            }
            let marker_from = cover.map_or(a, |(_, prev_z)| prev_z);
            if matches!(&self.objects[index], Object::Buffer(b) if b.text.store().markers().any_between(marker_from, z)) {
                break;
            }
            if recording {
                let object = self.text_substring_object(index, ByteOffset(a)..ByteOffset(z), true).map_err(Fault::Error)?;
                let text = self.allocate_object(object);
                self.record_unmarked_delete(index, start, text, point == end).map_err(Fault::Error)?;
            }
            run.push(Span { bytes: a - gone.0..z - gone.0, chars: span[0] - 1..span[1] - 1 });
            cover = Some((cover_start, z));
            gone = (gone.0 + (z - a), gone.1 + (end - start));
        }
        if run.is_empty() {
            return Ok(0);
        }
        let last = &spans[3 * (at + run.len() - 1)..][..3];
        self.line_spans_store(index, &run, shifted(last[2], last[0]..last[1]))?;
        Ok(run.len())
    }

    /// Delete RUN from buffer INDEX's text in one store pass, leaving point
    /// at position POINT, as the kernel does each deletion.
    fn line_spans_store(&mut self, index: usize, run: &[Span], point: usize) -> Faulty<()> {
        let crate::text_access::TextMut::Multibyte(b) = self.text_at_mut(index).map_err(Fault::Error)? else { unreachable!("a batchable buffer") };
        let mut emptied = b.text.delete_spans(run).map_err(Fault::Error)?;
        self.display_state.version += 1;
        let point = self.line_byte(index, i64::try_from(point).unwrap_or(i64::MAX))?;
        self.text_at_mut(index).map_err(Fault::Error)?.set_point(ByteOffset(point));
        emptied.sort_unstable();
        emptied.dedup();
        self.evaporate_overlays(Value::reference(index + 1, 0), emptied).map_err(Fault::Error)
    }
}

#[cfg(test)]
mod tests {
    use super::{spans_cover, RUN_BYTES};
    use crate::Vm;

    #[test]
    fn a_cover_spans_the_text_before_its_first_deletion() {
        // Two lines deleted at 3: the second lies at 5..7 before the first goes.
        assert_eq!(spans_cover(&[3, 5, 5, 3, 5, 5], 0, 1, 20), Some((3, 7)));
        assert_eq!(spans_cover(&[9, 10, 10, 3, 5, 5], 1, 1, 20), Some((3, 5)));
    }

    #[test]
    fn a_span_outside_the_shrinking_text_is_refused() {
        assert_eq!(spans_cover(&[3, 5, 5, 3, 20, 20], 0, 1, 20), None);
        assert_eq!(spans_cover(&[3, 3, 3], 0, 1, 20), None);
        assert_eq!(spans_cover(&[3, 5, 0], 0, 1, 20), None);
        assert_eq!(spans_cover(&[], 0, 1, 20), None);
    }

    #[test]
    fn a_run_breaks_before_wide_or_marked_gaps() {
        let run_spans = |gap_len: usize, mark_gap: bool| -> (usize, usize) {
            let mut vm = Vm::new();
            let text = format!("x\n\n{}\n\n", "a".repeat(gap_len));
            let mark = if mark_gap { format!("(defvar test-gap-m (copy-marker {}))", 4 + gap_len / 2) } else { String::new() };
            vm.eval_source(&format!("(progn (insert {text:?}) {mark})")).unwrap();
            let index = vm.buffer_index().unwrap();
            // First blank line is 3..4; after deleting it, the second blank line is at (4 + gap_len)..(5 + gap_len).
            let second = 4 + gap_len;
            let spans = [3, 4, 4, second, second + 1, second + 1];
            let first = vm.line_spans_run(index, &spans, 0, 10).ok().expect("first run");
            let rest = if first < 2 { vm.line_spans_run(index, &spans, first, 10).ok().expect("second run") } else { 0 };
            (first, rest)
        };
        assert_eq!(run_spans(100, false), (2, 0), "small unmarked gap batches both spans");
        assert_eq!(run_spans(100, true), (1, 1), "marked gap breaks before rewriting gap anchors");
        assert_eq!(run_spans(RUN_BYTES + 64, false), (1, 1), "wide gap exceeding RUN_BYTES breaks the run");

        // An oversized first span declines the batch pass so `line_spans_some` takes the single-deletion kernel.
        let mut vm = Vm::new();
        let big = format!("x\n{}\ny\n", "a".repeat(RUN_BYTES + 64));
        vm.eval_source(&format!("(insert {big:?})")).unwrap();
        let index = vm.buffer_index().unwrap();
        let end = 3 + RUN_BYTES + 64 + 1;
        let spans = [3, end, end];
        assert_eq!(vm.line_spans_run(index, &spans, 0, 10).ok(), Some(0), "oversized first span declines batching");
        assert_eq!(vm.line_spans_some(&spans, 0, 10).ok(), Some(1), "oversized first span falls back to single delete");
        assert_eq!(vm.eval_source("(buffer-string)").and_then(crate::Local::display).unwrap(), "\"x\\ny\\n\"");
    }
}

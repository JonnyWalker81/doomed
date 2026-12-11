//! A text's spelling state across its edits: the misspelled words found,
//! the parts already checked, and the job out on the checking thread.
//! Positions are character offsets into the text. An edit drops the marks
//! and the checked status it touches, shifts what follows, and drops any
//! span of the job out that it touches, so a landing never paints a word
//! the job did not see.

use std::ops::Range;

/// Ascending, disjoint, non-empty ranges, merged where they touch.
#[derive(Clone, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct RangeSet(Vec<Range<usize>>);

impl RangeSet {
    /// Add R, merging it with the ranges it touches.
    pub fn insert(&mut self, r: Range<usize>) {
        if r.is_empty() { return; }
        let first = self.0.partition_point(|x| x.end < r.start);
        let last = self.0.partition_point(|x| x.start <= r.end);
        let merged = self.0[first..last].iter().fold(r, |m, x| m.start.min(x.start)..m.end.max(x.end));
        self.0.splice(first..last, [merged]);
    }

    /// Remove R.
    pub fn remove(&mut self, r: Range<usize>) {
        if r.is_empty() { return; }
        let first = self.0.partition_point(|x| x.end <= r.start);
        let last = self.0.partition_point(|x| x.start < r.end);
        let kept: Vec<Range<usize>> = self.0[first..last].iter()
            .flat_map(|x| [x.start..r.start.max(x.start).min(x.end), r.end.min(x.end).max(x.start)..x.end])
            .filter(|x| !x.is_empty())
            .collect();
        self.0.splice(first..last, kept);
    }

    /// The parts of R not in the set.
    #[must_use]
    pub fn gaps(&self, r: Range<usize>) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        let mut at = r.start;
        let first = self.0.partition_point(|x| x.end <= r.start);
        for x in self.0[first..].iter().take_while(|x| x.start < r.end) {
            if x.start > at { out.push(at..x.start); }
            at = at.max(x.end);
        }
        if at < r.end { out.push(at..r.end); }
        out
    }

    /// START..END was replaced by INSERTED characters: drop what it covered
    /// and shift what follows.
    fn edit(&mut self, start: usize, end: usize, inserted: usize) {
        if start == end && inserted == 0 { return; }
        self.remove(start..end);
        let delta = |p: usize| p + inserted - (end - start);
        let after = self.0.partition_point(|x| x.end <= start);
        let rest: Vec<Range<usize>> = self.0.drain(after..).collect();
        // A range around an insertion keeps both sides of it, not the
        // inserted text; one after the edit moves.
        let moved = rest.into_iter().flat_map(|x| {
            if x.start >= end { [delta(x.start)..delta(x.end), 0..0] } else { [x.start..start, delta(end)..delta(x.end)] }
        });
        moved.filter(|x| !x.is_empty()).collect::<Vec<_>>().into_iter().for_each(|x| self.insert(x));
    }
}

/// The job out on the thread: its spans as edits since have moved them,
/// none for a span an edit touched.
#[derive(Clone, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
struct Pending {
    id: u64,
    spans: Vec<Option<Range<usize>>>,
}

/// One text's marks.
#[derive(Clone, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct Marks {
    errors: Vec<Range<usize>>,
    checked: RangeSet,
    pending: Option<Pending>,
    jobs: u64,
}

/// Whether edit START..END touches R, adjacency included: a word grown at
/// either end is a different word.
fn touches(r: &Range<usize>, start: usize, end: usize) -> bool {
    r.start <= end && start <= r.end
}

impl Marks {
    /// START..END of the text was replaced by INSERTED characters.
    pub fn edit(&mut self, start: usize, end: usize, inserted: usize) {
        let shift = |r: &Range<usize>| r.start + inserted - (end - start)..r.end + inserted - (end - start);
        // Errors are sorted and disjoint: those touching the edit are a run.
        let first = self.errors.partition_point(|r| r.end < start);
        let last = first + self.errors[first..].partition_point(|r| r.start <= end);
        self.errors.drain(first..last);
        for r in &mut self.errors[first..] { *r = shift(r); }
        self.checked.edit(start, end, inserted);
        // The words either side of the edit are other words now.
        self.checked.remove(start.saturating_sub(1)..start + inserted + 1);
        if let Some(p) = &mut self.pending {
            for span in &mut p.spans {
                *span = span.take().filter(|r| !touches(r, start, end)).map(|r| if r.start > end { shift(&r) } else { r });
            }
        }
    }

    /// The parts of R not yet checked.
    #[must_use]
    pub fn unchecked(&self, r: Range<usize>) -> Vec<Range<usize>> {
        self.checked.gaps(r)
    }

    /// A job checking SPANS goes out: its id.
    pub fn begin(&mut self, spans: &[Range<usize>]) -> u64 {
        self.jobs += 1;
        self.pending = Some(Pending { id: self.jobs, spans: spans.iter().cloned().map(Some).collect() });
        self.jobs
    }

    /// Job ID landed with ERRORS, for each of its spans the misspelled
    /// ranges relative to the span's start. A span an edit touched since
    /// stays unchecked; a job that is not the one out is ignored. Returns
    /// whether anything changed.
    pub fn land(&mut self, id: u64, errors: &[Vec<Range<usize>>]) -> bool {
        let Some(p) = self.pending.take_if(|p| p.id == id) else { return false };
        let mut changed = false;
        for (span, found) in p.spans.iter().zip(errors) {
            let Some(span) = span else { continue };
            self.checked.insert(span.clone());
            let first = self.errors.partition_point(|r| r.end <= span.start);
            let last = self.errors.partition_point(|r| r.start < span.end);
            let new = found.iter().map(|r| span.start + r.start..span.start + r.end);
            let old: Vec<Range<usize>> = self.errors.splice(first..last, new).collect();
            changed |= old.as_slice() != &self.errors[first..first + found.len()];
        }
        changed
    }

    /// The misspelled ranges overlapping R.
    #[must_use]
    pub fn errors_in(&self, r: Range<usize>) -> &[Range<usize>] {
        let first = self.errors.partition_point(|x| x.end <= r.start);
        let last = self.errors.partition_point(|x| x.start < r.end);
        &self.errors[first..last.max(first)]
    }

    /// Forget everything, and ignore the job out (the dictionaries changed).
    pub fn reset(&mut self) {
        *self = Marks { jobs: self.jobs, ..Marks::default() };
    }
}

#[cfg(test)]
#[expect(clippy::single_range_in_vec_init, reason = "one span or one error is a case")]
mod tests {
    use super::*;

    fn set(rs: &[Range<usize>]) -> RangeSet {
        let mut s = RangeSet::default();
        rs.iter().cloned().for_each(|r| s.insert(r));
        s
    }

    #[test]
    fn range_set_merges_removes_and_finds_gaps() {
        let mut s = set(&[0..3, 5..8, 3..4]);
        assert_eq!(s.0, [0..4, 5..8]);
        s.remove(2..6);
        assert_eq!(s.0, [0..2, 6..8]);
        assert_eq!(s.gaps(1..10), [2..6, 8..10]);
        assert_eq!(set(&[]).gaps(0..4), [0..4]);
    }

    #[test]
    fn range_set_edit_drops_the_edit_and_shifts_the_rest() {
        let mut s = set(&[0..10, 20..30]);
        s.edit(5, 7, 0);
        assert_eq!(s.0, [0..8, 18..28]);
        s.edit(2, 2, 3);
        assert_eq!(s.0, [0..2, 5..11, 21..31]);
    }

    fn landed(spans: &[Range<usize>], errors: &[Vec<Range<usize>>]) -> Marks {
        let mut m = Marks::default();
        let id = m.begin(spans);
        assert!(m.land(id, errors));
        m
    }

    #[test]
    fn land_marks_errors_and_checked_spans() {
        let m = landed(&[10..30], &[vec![2..5, 8..9]]);
        assert_eq!(m.errors_in(0..100), [12..15, 18..19]);
        assert_eq!(m.unchecked(0..40), [0..10, 30..40]);
        assert!(m.pending.is_none());
    }

    #[test]
    fn edits_drop_touched_errors_and_shift_later_ones() {
        let mut m = landed(&[0..40], &[vec![2..5, 10..14, 20..24]]);
        // Typing right after the second error changes that word.
        m.edit(14, 14, 2);
        assert_eq!(m.errors_in(0..100), [2..5, 22..26]);
        assert_eq!(m.unchecked(0..42), [13..17]);
        m.edit(0, 1, 0);
        assert_eq!(m.errors_in(0..100), [1..4, 21..25]);
    }

    #[test]
    fn a_span_edited_while_out_stays_unchecked() {
        let mut m = Marks::default();
        let id = m.begin(&[0..10, 20..30]);
        m.edit(5, 5, 1);
        m.edit(0, 0, 2);
        m.land(id, &[vec![1..3], vec![0..4]]);
        assert_eq!(m.errors_in(0..100), [23..27]);
        assert_eq!(m.unchecked(0..33), [0..23]);
    }

    #[test]
    fn stale_jobs_are_ignored_after_reset() {
        let mut m = Marks::default();
        let id = m.begin(&[0..10]);
        m.reset();
        assert!(!m.land(id, &[vec![0..2]]));
        let again = m.begin(&[0..10]);
        assert_ne!(id, again);
    }

    #[test]
    fn rechecking_a_span_replaces_its_errors() {
        let mut m = landed(&[0..20], &[vec![0..3, 10..13]]);
        let id = m.begin(&[0..20]);
        assert!(m.land(id, &[vec![10..13]]));
        assert_eq!(m.errors_in(0..20), [10..13]);
        let id = m.begin(&[0..20]);
        assert!(!m.land(id, &[vec![10..13]]));
    }
}

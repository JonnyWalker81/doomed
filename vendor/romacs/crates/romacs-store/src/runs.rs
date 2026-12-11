//! A run-length map from byte ranges to values, on the persistent treap.
//!
//! Adjacent runs always hold different values (`==`), so a run boundary is a
//! change: `next_change` is GNU's `next-property-change` over these runs.

#[cfg(test)]
use crate::live::Seen;
use crate::tree::{Item, MonoidSummary, SubtreeDecision, Summarized, Summary, Tree};
use std::ops::Range;

/// Direction for range and single-key property searches on [`Runs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Forward,
    Backward,
}

/// 64-bit presence mask and fast representation-identity checks for [`Runs`].
pub trait Masked {
    fn mask(&self) -> u64 {
        0
    }

    /// True only when two values share the exact same underlying representation
    /// (O(1) pointer check), allowing `map_changed` / `fix_summary` to skip writes.
    fn same_repr(&self, other: &Self) -> bool
    where
        Self: PartialEq,
    {
        self == other
    }

    /// True when two equal values have identical enumeration order (e.g. plist
    /// key order), allowing right-edge run extension without altering order.
    fn same_order(&self, other: &Self) -> bool
    where
        Self: PartialEq,
    {
        self == other
    }
}

/// Monoidal seam-difference mask between two values of [`Runs`].
///
/// Any key bit where `self` and `other` differ must be set in `diff_mask`.
pub trait DiffMasked: Masked + Clone {
    fn diff_mask(&self, other: &Self) -> u64;

    /// Same as `diff_mask`, skipping any bits already set in `already`.
    #[inline]
    fn diff_mask_excluding(&self, other: &Self, already: u64) -> u64 {
        self.diff_mask(other) & !already
    }
}

impl Masked for char {}

impl DiffMasked for char {
    fn diff_mask(&self, other: &Self) -> u64 {
        u64::from(self != other)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RunSummary<V> {
    pub(crate) len: usize,
    pub(crate) mask: u64,
    pub(crate) changed_mask: u64,
    pub(crate) first: V,
    pub(crate) last: V,
}

impl<V> Summary for RunSummary<V> {
    #[inline(always)]
    fn len(&self) -> usize {
        self.len
    }
}

impl<V: DiffMasked + Default> MonoidSummary for RunSummary<V> {
    #[inline(always)]
    fn add_len(&mut self, delta: isize) {
        self.len = self.len.wrapping_add_signed(delta);
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Run<V> {
    len: usize,
    value: V,
}

impl<V> Summarized for Run<V> {
    type Summary = RunSummary<V>;
    #[inline(always)]
    fn item_len(&self) -> usize {
        self.len
    }
}

impl<V: DiffMasked + PartialEq + Default> Item for Run<V> {
    #[inline]
    fn summary(&self) -> RunSummary<V> {
        RunSummary {
            len: self.len,
            mask: self.value.mask(),
            changed_mask: 0,
            first: self.value.clone(),
            last: self.value.clone(),
        }
    }

    #[inline]
    fn fix_summary(
        &self,
        dst: &mut RunSummary<V>,
        left: Option<&RunSummary<V>>,
        right: Option<&RunSummary<V>>,
    ) {
        let mut len = self.len;
        let mut mask = self.value.mask();
        let mut changed = left.map_or(0, |l| l.changed_mask) | right.map_or(0, |r| r.changed_mask);
        let first = match left {
            Some(l) => {
                len += l.len;
                mask |= l.mask;
                changed |= l.last.diff_mask_excluding(&self.value, changed);
                &l.first
            }
            None => &self.value,
        };
        let last = match right {
            Some(r) => {
                len += r.len;
                mask |= r.mask;
                changed |= self.value.diff_mask_excluding(&r.first, changed);
                &r.last
            }
            None => &self.value,
        };
        dst.len = len;
        dst.mask = mask;
        dst.changed_mask = changed;
        if !dst.first.same_repr(first) {
            dst.first = first.clone();
        }
        if !dst.last.same_repr(last) {
            dst.last = last.clone();
        }
    }

    fn split(&self, at: usize) -> (Self, Self) {
        (
            Run {
                len: at,
                value: self.value.clone(),
            },
            Run {
                len: self.len - at,
                value: self.value.clone(),
            },
        )
    }
}

/// Values over a length of text, in maximal runs.
#[derive(Clone)]
pub struct Runs<V> {
    tree: Tree<Run<V>>,
}

impl<V> Default for Runs<V> {
    fn default() -> Self {
        Self { tree: Tree::default() }
    }
}

impl<V: PartialEq + DiffMasked + Default> Runs<V> {
    /// LEN bytes of VALUE (none when LEN is 0).
    pub fn new(len: usize, value: V) -> Self {
        let mut tree = Tree::default();
        if len > 0 {
            tree.push(Run { len, value });
        }
        Self { tree }
    }

    /// Runs from (length, value) pairs, merging equal neighbours in O(k).
    pub fn from_runs(runs: impl IntoIterator<Item = (usize, V)>) -> Self {
        let mut merged: Vec<Run<V>> = Vec::new();
        for (len, value) in runs {
            if len == 0 {
                continue;
            }
            if let Some(last) = merged.last_mut()
                && last.value == value
            {
                last.len += len;
            } else {
                merged.push(Run { len, value });
            }
        }
        Self { tree: Tree::from_items(merged) }
    }

    /// Union of every run's mask in O(1).
    #[must_use]
    #[inline]
    pub fn summary_mask(&self) -> u64 {
        self.tree.summary_ref().map_or(0, |s| s.mask)
    }

    /// Union of every internal seam's difference mask in O(1).
    #[must_use]
    #[inline]
    pub fn summary_changed_mask(&self) -> u64 {
        self.tree.summary_ref().map_or(0, |s| s.changed_mask)
    }

    /// Borrow the root summary without cloning.
    #[inline]
    pub(crate) fn root_summary(&self) -> Option<&RunSummary<V>> {
        self.tree.summary_ref()
    }

    /// The length covered.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        self.tree.len()
    }

    /// Calls F on the values of the runs SEEN has not met.
    #[cfg(test)]
    pub(crate) fn walk_new(&self, seen: &mut Seen, f: &mut impl FnMut(&V)) {
        self.tree.walk_new(seen, &mut |run| f(&run.value));
    }

    /// Whether nothing is covered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tree.len() == 0
    }

    /// How many runs there are.
    #[must_use]
    pub fn count(&self) -> usize {
        self.tree.count()
    }

    /// The value at byte AT, its run, and the next run if any — in one descent.
    #[must_use]
    #[inline]
    pub fn at_with_next(&self, at: usize) -> Option<((&V, Range<usize>), Option<(&V, Range<usize>)>)> {
        let ((r0, s0), next) = self.tree.seek_pair(at)?;
        if at >= s0 + r0.len {
            return None;
        }
        let next = next.map(|(r1, s1)| (&r1.value, s1..s1 + r1.len));
        Some(((&r0.value, s0..s0 + r0.len), next))
    }

    /// The value at byte AT and its run, or None past the end.
    #[must_use]
    pub fn at(&self, at: usize) -> Option<(&V, Range<usize>)> {
        let (run, start) = self.tree.seek(at)?;
        (at < start + run.len).then(|| (&run.value, start..start + run.len))
    }

    /// Insert LEN bytes of VALUE at AT. They join the run before AT when it
    /// holds VALUE, else the run after.
    pub fn insert(&mut self, at: usize, len: usize, value: V) {
        if len == 0 {
            return;
        }
        if at > 0 && self.at(at - 1).is_some_and(|(v, _)| *v == value) {
            self.adjust_len(at - 1, len as isize);
        } else if self.at(at).is_some_and(|(v, _)| *v == value && v.same_order(&value)) {
            self.adjust_len(at, len as isize);
        } else {
            self.splice(at..at, Runs::new(len, value));
        }
    }

    fn adjust_len(&mut self, at: usize, delta: isize) {
        let apply = |r: &mut Run<V>| r.len = r.len.wrapping_add_signed(delta);
        if self.tree.path_unique(at) {
            self.tree.update_len_unique(at, delta, apply);
        } else {
            self.tree.update_at(at, apply);
        }
    }

    /// Slice RANGE into a new `Runs`. Single-run and short slices build fresh
    /// nodes (sharing `V` only) so extracting substrings never pins the
    /// buffer's treap nodes onto COW paths.
    #[must_use]
    pub fn slice(&self, range: Range<usize>) -> Self {
        if range.is_empty() { return Self::default(); }
        if self.summary_mask() == 0 { return Self::new(range.len(), V::default()); }
        if let Some((val, run)) = self.at(range.start) && run.end >= range.end {
            return Self::new(range.len(), val.clone());
        }
        if range.len() <= 4096 {
            return Self::from_runs(self.iter(range).map(|(r, v)| (r.len(), v.clone())));
        }
        let mut copy = self.tree.clone();
        let mut mid = copy.split_off(range.start);
        let _ = mid.split_off(range.len());
        Self { tree: mid }
    }

    /// Insert RUNS at AT.
    pub fn insert_runs(&mut self, at: usize, runs: Runs<V>) {
        self.splice(at..at, runs);
    }

    /// Remove RANGE and give back its runs.
    #[must_use]
    pub fn remove(&mut self, range: Range<usize>) -> Runs<V> {
        let mut mid = self.tree.split_off(range.start);
        let rest = mid.split_off(range.end - range.start);
        self.join(Runs { tree: rest });
        Runs { tree: mid }
    }

    /// Replace RANGE with RUNS (any length).
    pub fn splice(&mut self, range: Range<usize>, runs: Runs<V>) {
        let mut mid = self.tree.split_off(range.start);
        let rest = mid.split_off(range.end - range.start);
        self.join(runs);
        self.join(Runs { tree: rest });
    }

    /// Map the values over RANGE through F, given each run's range clipped
    /// to RANGE, merging runs that become equal. Returns whether any run changed.
    pub fn map_changed(&mut self, range: Range<usize>, mut f: impl FnMut(Range<usize>, &V) -> V) -> bool {
        if range.is_empty() {
            return false;
        }
        if let Some((cur, run)) = self.at(range.start)
            && run.end >= range.end
        {
            let now = f(range.clone(), cur);
            if now.same_repr(cur) {
                return false;
            }
            let changed = now != *cur;
            let diff_bits = if changed && range.start > run.start && range.end < run.end {
                cur.diff_mask(&now)
            } else {
                0
            };
            return self.edit_single_run(range, run, now, changed, diff_bits);
        }
        let mut mid = self.tree.split_off(range.start);
        let rest = mid.split_off(range.end - range.start);
        let mut at = range.start;
        let mut changed = false;
        let mapped = Runs::from_runs(mid.items().map(|run| {
            let start = at;
            at += run.len;
            let now = f(start..at, &run.value);
            if now != run.value {
                changed = true;
            }
            (run.len, now)
        }));
        self.join(mapped);
        self.join(Runs { tree: rest });
        changed
    }

    /// One bounded single-run edit with shared splice fallback and uniform
    /// left-precedence plist-order seam rules at both edges (S3B-04 / S3B-06).
    fn edit_single_run(
        &mut self,
        range: Range<usize>,
        run: Range<usize>,
        now: V,
        changed: bool,
        diff_bits: u64,
    ) -> bool {
        let (len, delta) = (range.len(), range.len() as isize);
        let (at_start, at_end) = (range.start == run.start, range.end == run.end);
        let left_eq = at_start && run.start > 0 && self.at(run.start - 1).is_some_and(|(v, _)| *v == now);
        let right = at_end.then(|| self.at(run.end)).flatten().map(|(v, _)| (*v == now, v.same_order(&now)));
        let (right_eq, right_same_order) = right.unwrap_or((false, false));

        if !left_eq && !right_eq {
            if at_start && at_end {
                let mut slot = Some(now);
                if self.tree.try_update_unique(range.start, |r| slot.take().is_some_and(|v| { r.value = v; true })) {
                    return changed;
                }
                if let Some(val) = slot {
                    self.splice(range, Runs::new(len, val));
                }
                return changed;
            }
            if changed && !at_start && !at_end {
                let add_mask = now.mask();
                self.tree.insert_interior(range.start, len, Run { len, value: now }, |r| r.len -= len, |s| {
                    s.mask |= add_mask;
                    s.changed_mask |= diff_bits;
                });
                return true;
            }
            if changed && self.tree.path_unique(run.start) {
                self.tree.update_len_unique(run.start, -delta, |r| r.len -= len);
                let mut rest = self.tree.split_off(range.start);
                rest.push_front(Run { len, value: now });
                self.tree.append(rest);
                return true;
            }
        } else if at_start && !at_end && left_eq
            && self.tree.path_unique(run.start - 1)
            && self.tree.path_unique(run.start)
        {
            self.tree.update_len_unique(run.start - 1, delta, |r| r.len += len);
            self.tree.update_len_unique(range.end, -delta, |r| r.len -= len);
            return changed;
        } else if !at_start && at_end && right_eq && right_same_order
            && self.tree.path_unique(run.start)
            && self.tree.path_unique(run.end)
        {
            self.tree.update_len_unique(run.start, -delta, |r| r.len -= len);
            self.tree.update_len_unique(range.start, delta, |r| r.len += len);
            return changed;
        }
        self.splice(range, Runs::new(len, now));
        changed
    }

    /// Directional monoid byte search over RANGE, returning `(edge_byte, node_visits)`.
    pub(crate) fn find_byte_counted(
        &self,
        dir: Dir,
        range: Range<usize>,
        classify: impl Fn(&RunSummary<V>) -> SubtreeDecision,
        item_ok: impl Fn(&V) -> bool,
    ) -> (Option<usize>, usize) {
        let (hit, visits) = self.tree.find_in(dir == Dir::Forward, range.start, range.end, classify, |r| item_ok(&r.value));
        (hit.map(|(b, _)| b), visits)
    }

    /// The first run overlapping RANGE whose mask intersects MASK and satisfies PRED,
    /// clipped to RANGE. Skips entire subtrees whose summary mask misses MASK.
    pub fn find_first_in(
        &self,
        range: Range<usize>,
        mask: u64,
        pred: impl Fn(&V) -> bool,
    ) -> Option<(Range<usize>, &V)> {
        let (hit, _) = self.tree.find_in(
            true,
            range.start,
            range.end,
            |s| if (s.mask & mask) != 0 { SubtreeDecision::Descend } else { SubtreeDecision::Skip },
            |r| (r.value.mask() & mask) != 0 && pred(&r.value),
        );
        let (run, start) = hit?.1?;
        Some((start.max(range.start)..(start + run.len).min(range.end), &run.value))
    }

    /// The last run overlapping RANGE whose mask intersects MASK and satisfies
    /// PRED, clipped to RANGE: `find_first_in` searched from RANGE's end.
    pub fn find_last_in(
        &self,
        range: Range<usize>,
        mask: u64,
        pred: impl Fn(&V) -> bool,
    ) -> Option<(Range<usize>, &V)> {
        let (hit, _) = self.tree.find_in(
            false,
            range.start,
            range.end,
            |s| if (s.mask & mask) != 0 { SubtreeDecision::Descend } else { SubtreeDecision::Skip },
            |r| (r.value.mask() & mask) != 0 && pred(&r.value),
        );
        let (run, start) = hit?.1?;
        Some((start.max(range.start)..(start + run.len).min(range.end), &run.value))
    }

    /// Map the values over RANGE through F, given each run's range clipped
    /// to RANGE, merging runs that become equal.
    pub fn map(&mut self, range: Range<usize>, f: impl FnMut(Range<usize>, &V) -> V) {
        let _ = self.map_changed(range, f);
    }

    /// Append OTHER, merging the runs that meet when they are equal.
    pub fn join(&mut self, mut other: Runs<V>) {
        let merge_info = self
            .tree
            .last()
            .zip(other.tree.first())
            .and_then(|((a, a_start), (b, b_len))| {
                (a.value == b.value).then(|| (a_start, a.len + b_len, b_len, a.value.clone()))
            });
        if let Some((start, merged_len, first_end, a)) = merge_info {
            let _ = self.tree.split_off(start);
            let tail = other.tree.split_off(first_end);
            self.tree.push(Run {
                len: merged_len,
                value: a,
            });
            self.tree.append(tail);
            return;
        }
        self.tree.append(other.tree);
    }

    /// The runs meeting RANGE, clipped to it, each with its range.
    pub fn iter(&self, range: Range<usize>) -> impl Iterator<Item = (Range<usize>, &V)> {
        self.tree
            .iter_from(range.start)
            .take_while(move |(_, start)| *start < range.end)
            .map(move |(run, start)| {
                (
                    start.max(range.start)..(start + run.len).min(range.end),
                    &run.value,
                )
            })
    }

    /// Every run as (length, value).
    pub fn runs(&self) -> impl Iterator<Item = (usize, &V)> {
        self.tree.items().map(|run| (run.len, &run.value))
    }

    /// The first run boundary after AT and before LIMIT, else LIMIT.
    #[must_use]
    pub fn next_change(&self, at: usize, limit: usize) -> usize {
        self.at(at).map_or(limit, |(_, run)| run.end.min(limit))
    }

    /// The last run boundary before AT and after LIMIT, else LIMIT.
    #[must_use]
    pub fn previous_change(&self, at: usize, limit: usize) -> usize {
        if at == 0 {
            return limit;
        }
        self.at(at - 1)
            .map_or(limit, |(_, run)| run.start.max(limit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(r: &Runs<char>) -> Vec<(usize, char)> {
        r.runs().map(|(l, v)| (l, *v)).collect()
    }

    #[test]
    fn insert_joins_an_equal_neighbour() {
        let mut r = Runs::from_runs([(3, 'a'), (3, 'b')]);
        r.insert(3, 2, 'a');
        assert_eq!(flat(&r), vec![(5, 'a'), (3, 'b')]);
        r.insert(5, 1, 'b');
        assert_eq!(flat(&r), vec![(5, 'a'), (4, 'b')]);
        r.insert(2, 1, 'c');
        assert_eq!(flat(&r), vec![(2, 'a'), (1, 'c'), (3, 'a'), (4, 'b')]);
    }

    #[test]
    fn remove_and_map_merge_what_becomes_equal() {
        let mut r = Runs::from_runs([(2, 'a'), (2, 'b'), (2, 'a')]);
        let gone = r.remove(2..4);
        assert_eq!(flat(&gone), vec![(2, 'b')]);
        assert_eq!(flat(&r), vec![(4, 'a')]);
        r.map(1..3, |_, _| 'z');
        assert_eq!(flat(&r), vec![(1, 'a'), (2, 'z'), (1, 'a')]);
        r.map(0..4, |_, _| 'q');
        assert_eq!(flat(&r), vec![(4, 'q')]);
    }

    #[test]
    fn changes_and_clipped_iteration() {
        let r = Runs::from_runs([(2, 'a'), (3, 'b'), (4, 'c')]);
        assert_eq!(r.next_change(0, 9), 2);
        assert_eq!(r.next_change(3, 4), 4);
        assert_eq!(r.previous_change(6, 0), 5);
        assert_eq!(r.previous_change(5, 0), 2);
        let got: Vec<_> = r.iter(1..6).map(|(range, v)| (range, *v)).collect();
        assert_eq!(got, vec![(1..2, 'a'), (2..5, 'b'), (5..6, 'c')]);
    }

    #[test]
    fn appending_alternating_runs_keeps_the_tree_shallow() {
        // Agent rows: one run per row, faces alternating. With a seed per
        // tree each fresh run had the same priority and the runs formed a
        // spine, so appends went quadratic (review S1).
        let mut r = Runs::new(0, 'a');
        let n = 100_000;
        for i in 0..n {
            let at = r.len();
            r.insert_runs(at, Runs::new(1, if i % 2 == 0 { 'a' } else { 'b' }));
        }
        assert_eq!((r.len(), r.count()), (n, n));
        assert!(r.tree.depth() < 80, "depth {}", r.tree.depth());
    }
}

//! What layout reads of a snapshot (`rr/store/READ-API.md`): face and
//! invisible runs, range mapping, and what changed since a version. Callers
//! read text chunks, lines and bytes directly from [`Shown::text`].

use crate::buffer::{Buffer, Place};
use crate::ops::{Change, Op, OverlayEdit};
use crate::props::{DisplayKey, FaceKey, InvisibleKey, Value};
use crate::text::Text;
use rustc_hash::FxHashMap;
use std::ops::Range;
use std::sync::Arc;

/// `buffer-invisibility-spec` lowered: t, or which `invisible` values hide
/// text and whether with an ellipsis.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InvisibilitySpec {
    pub all: bool,
    pub keys: Arc<FxHashMap<InvisibleKey, bool>>,
}

impl InvisibilitySpec {
    /// Whether text whose `invisible` value is KEY is hidden, and if so
    /// whether with an ellipsis (GNU's `TEXT_PROP_MEANS_INVISIBLE`).
    #[must_use]
    pub fn hides(&self, key: InvisibleKey) -> Option<bool> {
        if self.all {
            Some(false)
        } else {
            self.keys.get(&key).copied()
        }
    }
}

/// Whether an invisible span shows an ellipsis.
pub type Ellipsis = bool;

impl<V: Value> Buffer<V> {
    fn hidden_at(&self, owner: u32, at: usize, spec: &InvisibilitySpec) -> Option<Ellipsis> {
        let from_overlay = self
            .overlays()
            .overlays_at(owner, at)
            .into_iter()
            .find_map(|id| self.overlays().get(id)?.invisible);
        let key = from_overlay.or_else(|| self.props_at(at).invisible())?;
        spec.hides(key)
    }

    fn visibility_breaks(&self, owner: u32, range: &Range<usize>) -> Vec<usize> {
        let mut breaks: Vec<usize> = self
            .prop_runs(range.clone())
            .map(|(r, _)| r.start)
            .collect();
        breaks.extend(self.overlays().ends_in(owner, range.clone()));
        breaks.push(range.start);
        breaks.sort_unstable();
        breaks.dedup();
        breaks
    }

    fn op_meets(&self, op: &Op<V>, r: &Range<usize>) -> bool {
        let meets = |o: &Range<usize>| o.start <= r.end && o.end >= r.start;
        match op {
            Op::Props { range, .. }
            | Op::Overlay {
                edit: OverlayEdit::Make { range, .. } | OverlayEdit::Move { range },
                ..
            } => meets(range),
            Op::Overlay {
                edit: OverlayEdit::ClearOwner(_),
                ..
            } => true,
            Op::Overlay { id, .. } => self.overlays().range(*id).is_none_or(|o| meets(&o)),
            _ => false,
        }
    }
}

fn forward(r: Range<usize>, change: Change) -> Option<Range<usize>> {
    match change {
        Change::Ins { at, .. } if at > r.start && at < r.end => None,
        Change::Ins { at, len, .. } if at <= r.start => Some(r.start + len..r.end + len),
        Change::Del { at, len } if at < r.end && at + len > r.start => None,
        Change::Del { at, len } if at + len <= r.start => Some(r.start - len..r.end - len),
        Change::Overwrite { at, len } if at < r.end && at + len > r.start => None,
        Change::Recode => None,
        Change::Ins { .. } | Change::Del { .. } | Change::Overwrite { .. } => Some(r),
    }
}

fn backward(r: Range<usize>, change: Change) -> Option<Range<usize>> {
    match change {
        Change::Ins { at, len, .. } if at < r.end && at + len > r.start => None,
        Change::Ins { at, len, .. } if at + len <= r.start => Some(r.start - len..r.end - len),
        Change::Del { at, .. } if at >= r.start && at <= r.end => None,
        Change::Del { at, len } if at < r.start => Some(r.start + len..r.end + len),
        Change::Overwrite { at, len } if at < r.end && at + len > r.start => None,
        Change::Recode => None,
        Change::Ins { .. } | Change::Del { .. } | Change::Overwrite { .. } => Some(r),
    }
}

/// A text as one buffer shows it: the text's version, the buffer's place
/// (its narrowing bounds what layout reads), and the buffer as overlays
/// name their owner.
#[derive(Clone, Copy)]
pub struct Shown<'a, V> {
    pub text: &'a Buffer<V>,
    pub place: Place,
    pub owner: u32,
}

impl<V: Value> Shown<'_, V> {
    /// The version read; a layout keyed by it holds until it changes.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.text.version()
    }

    /// The accessible part (narrowing), bytes.
    #[must_use]
    pub fn bounds(&self) -> Range<usize> {
        self.place.accessible()
    }

    /// The underlying text for chunk, byte, character and line reads.
    #[must_use]
    pub fn content(&self) -> &Text {
        self.text.text()
    }

    /// The runs of RANGE whose text properties name a face.
    pub fn face_runs(&self, range: Range<usize>) -> impl Iterator<Item = (Range<usize>, FaceKey)> {
        self.text
            .prop_runs(range)
            .filter_map(|(r, set)| set.face().map(|f| (r, f)))
    }

    /// The runs of RANGE whose text properties hold a `display` value.
    pub fn display_runs(
        &self,
        range: Range<usize>,
    ) -> impl Iterator<Item = (Range<usize>, DisplayKey)> {
        self.text
            .prop_runs(range)
            .filter_map(|(r, set)| set.display().map(|d| (r, d)))
    }

    /// Overlays of this owner meeting RANGE that carry a lowered `face`,
    /// ordered by start then creation.
    #[must_use]
    pub fn overlay_faces(&self, range: Range<usize>) -> Vec<(Range<usize>, FaceKey)> {
        let z = self.text.text().len_bytes();
        let mut hits = Vec::new();
        self.text.overlays().visit_range_typed(self.owner, range, z, &mut |_, r, ov| {
            if let Some(face) = ov.face {
                hits.push((r.start, ov.inserted, r, face));
            }
        });
        hits.sort_unstable_by_key(|&(start, inserted, ..)| (start, inserted));
        hits.into_iter().map(|(.., r, face)| (r, face)).collect()
    }

    /// Overlays of this owner meeting RANGE that carry a lowered `display`,
    /// ordered by start then creation.
    #[must_use]
    pub fn overlay_displays(&self, range: Range<usize>) -> Vec<(Range<usize>, DisplayKey)> {
        let z = self.text.text().len_bytes();
        let mut hits = Vec::new();
        self.text.overlays().visit_range_typed(self.owner, range, z, &mut |_, r, ov| {
            if let Some(display) = ov.display {
                hits.push((r.start, ov.inserted, r, display));
            }
        });
        hits.sort_unstable_by_key(|&(start, inserted, ..)| (start, inserted));
        hits.into_iter().map(|(.., r, display)| (r, display)).collect()
    }

    /// The invisible spans of RANGE under SPEC, text properties and overlays merged.
    #[must_use]
    pub fn invisible_spans(
        &self,
        range: Range<usize>,
        spec: &InvisibilitySpec,
    ) -> Vec<(Range<usize>, Ellipsis)> {
        let breaks = self.text.visibility_breaks(self.owner, &range);
        let mut out: Vec<(Range<usize>, Ellipsis)> = Vec::new();
        for (i, &start) in breaks.iter().enumerate() {
            let end = breaks.get(i + 1).copied().unwrap_or(range.end);
            let Some(ellipsis) = self.text.hidden_at(self.owner, start, spec) else {
                continue;
            };
            match out.last_mut() {
                Some((last, e)) if last.end == start && *e == ellipsis => last.end = end,
                _ => out.push((start..end, ellipsis)),
            }
        }
        out
    }

    /// The whole invisible span holding AT.
    #[must_use]
    pub fn invisible_run_at(
        &self,
        at: usize,
        spec: &InvisibilitySpec,
    ) -> Option<(Range<usize>, Ellipsis)> {
        let ellipsis = self.text.hidden_at(self.owner, at, spec)?;
        let mut start = at;
        while start > 0 && self.text.hidden_at(self.owner, start - 1, spec) == Some(ellipsis) {
            start = self
                .text
                .props()
                .previous_change(start, 0)
                .max(self.text.overlays().previous_change(self.owner, start, 0));
        }
        let len = self.text.text().len_bytes();
        let mut end = at;
        while end < len && self.text.hidden_at(self.owner, end, spec) == Some(ellipsis) {
            end = self
                .text
                .props()
                .next_change(end, len)
                .min(self.text.overlays().next_change(self.owner, end, len));
        }
        Some((start..end, ellipsis))
    }

    /// RANGE at version V, now; None when text inside it changed.
    #[must_use]
    pub fn map_range(&self, v: u64, range: Range<usize>) -> Option<Range<usize>> {
        self.text
            .changes_since(v)?
            .into_iter()
            .try_fold(range, forward)
    }

    /// Whether RANGE (now) changed since V: text, text properties or overlays.
    #[must_use]
    pub fn changed_since(&self, v: u64, range: Range<usize>) -> bool {
        let Some(ops) = self.text.since(v) else {
            return true;
        };
        let mut r = range;
        for op in ops.into_iter().rev() {
            match op.change() {
                Some(change) => match backward(r, change) {
                    Some(back) => r = back,
                    None => return true,
                },
                None if self.text.op_meets(op, &r) => return true,
                None => {}
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{Insert, PropEdit};
    use crate::props::tests::V;
    use crate::props::{InvisibleKey, Key, Typed};
    use crate::text::Piece;
    use std::sync::Arc;

    fn insert(at: usize, s: &str) -> Op<V> {
        Op::Insert(Insert {
            at,
            piece: Piece::plain(s),
            props: Arc::from([]),
            before_markers: false,
            moves_point: true,
        })
    }

    #[test]
    fn ranges_map_forward_and_changes_show() {
        let mut b: Buffer<V> = Buffer::new(&Piece::plain("one\ntwo\nthree\n"), true);
        let mut p = b.whole();
        let v = b.version();
        assert!(b.apply(insert(0, "zero\n"), &mut p).is_ok());
        let shown = Shown {
            text: &b,
            place: p,
            owner: 0,
        };
        assert_eq!(shown.map_range(v, 4..8), Some(9..13));
        assert!(!shown.changed_since(v, 9..13));
        assert!(b.apply(insert(11, "X"), &mut p).is_ok());
        let shown = Shown {
            text: &b,
            place: p,
            owner: 0,
        };
        assert_eq!(shown.map_range(v, 4..8), None);
        assert!(shown.changed_since(v, 9..14));
        assert!(!shown.changed_since(v, 14..20));
    }

    #[test]
    fn invisible_spans_merge_and_hold_a_position() {
        let mut b: Buffer<V> = Buffer::new(&Piece::plain("abcdefghij"), true);
        let mut p = b.whole();
        let hide = |r: Range<usize>| Op::Props {
            range: r,
            edit: PropEdit::Put {
                key: Key(7),
                value: V::N(1),
                typed: Typed::Invisible(InvisibleKey(1)),
            },
        };
        assert!(b.apply(hide(2..4), &mut p).is_ok());
        assert!(b.apply(hide(4..6), &mut p).is_ok());
        let b = Shown {
            text: &b,
            place: p,
            owner: 0,
        };
        let spec = InvisibilitySpec {
            all: false,
            keys: Arc::new([(InvisibleKey(1), true)].into_iter().collect()),
        };
        assert_eq!(b.invisible_spans(0..10, &spec), vec![(2..6, true)]);
        assert_eq!(b.invisible_run_at(5, &spec), Some((2..6, true)));
        assert_eq!(b.invisible_run_at(7, &spec), None);
        assert!(
            b.invisible_spans(0..10, &InvisibilitySpec::default())
                .is_empty()
        );
    }
}

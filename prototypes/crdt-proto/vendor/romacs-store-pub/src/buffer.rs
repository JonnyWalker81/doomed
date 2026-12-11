//! A text: one version of what every buffer sharing it sees (an indirect
//! buffer shares its base's). A clone is a snapshot (O(1)); edits are
//! [`Op`]s applied through [`Buffer::apply`],
//! which logs the op under the next version: `(text, version)` names it.

use crate::anchors::{AnchorId, Anchors, Bias};
use crate::apply::Delta;
use crate::internal::Unheld;
use crate::oplog::{Chunk, OpLog};
use crate::ops::{Change, Insert, Op};
use crate::overlays::{OverlayId, Overlays};
use crate::props::{self, Inherit, Key, PropSet, Value};
use crate::runs::Runs;
use crate::text::{Piece, Text};
use std::ops::Range;
use std::sync::Arc;

/// How many ops a buffer's log keeps for `since` at least: it trims a
/// whole chunk of 64 at a time, so it holds at most `LOG_KEEP` + 64.
pub const LOG_KEEP: usize = 4096;
const _: () = assert!(LOG_KEEP.is_multiple_of(crate::oplog::CHUNK));

/// The longest text, in bytes: the anchor and overlay trees hold positions
/// as `u32`, and keep `u32::MAX` for none. An edit past it is refused
/// (`Error::TooLong`); widening waits for a real file that needs it.
pub const MAX_LEN: usize = u32::MAX as usize - 1;

#[cfg(test)]
thread_local! {
    /// A lower limit a test sets, so no test builds a 4 GiB text.
    pub(crate) static TEST_MAX_LEN: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_LEN) };
}

/// The longest text an edit may leave.
fn max_len() -> usize {
    #[cfg(test)]
    return TEST_MAX_LEN.with(std::cell::Cell::get);
    #[cfg(not(test))]
    MAX_LEN
}

/// Why an op was refused. Nothing changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// A byte position outside the text or inside a character.
    Position(usize),
    /// A range outside the text, reversed, or off character boundaries.
    Range(Range<usize>),
    /// A marker or overlay the buffer does not hold.
    Unknown(AnchorId),
    /// Text the buffer cannot hold (a five-byte character).
    Unheld(Unheld),
    /// `set-buffer-multibyte` in a narrowed buffer (GNU signals an error).
    Narrowed,
    /// An edit that would make the text this long, past `MAX_LEN`.
    TooLong(usize),
}

/// One Lisp buffer's place in a text: point and narrowing, plain byte
/// offsets the VM keeps and reads in place. An edit shifts the place it is
/// given; the places of the other buffers sharing the text are parked as
/// anchors ([`Buffer::park`]), as GNU keeps `pt_marker`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub point: usize,
    pub begv: usize,
    pub zv: usize,
}

impl Place {
    /// The whole of a text LEN bytes long, point at its start.
    #[must_use]
    pub fn whole(len: usize) -> Self {
        Self {
            point: 0,
            begv: 0,
            zv: len,
        }
    }

    /// The accessible part (narrowing), bytes.
    #[must_use]
    pub fn accessible(&self) -> Range<usize> {
        self.begv..self.zv
    }
}

/// The anchor maker that parked places use, apart from markers'.
const PARKED: u32 = u32::MAX;

/// One version of a text, shared by the buffers that show it.
#[derive(Clone)]
pub struct Buffer<V> {
    pub(crate) text: Text,
    pub(crate) props: Runs<PropSet<V>>,
    pub(crate) markers: Arc<Anchors>,
    pub(crate) overlays: Arc<Overlays>,
    pub(crate) log: OpLog<(u64, Op<V>)>,
    /// What the trimmed ops touched, as steps (version, low), oldest first,
    /// `low` rising: no trimmed op after the version before a step touched
    /// a position below its `low`. Steps whose lows share a power of two
    /// are merged (keeping the lower), so there are at most 65.
    pub(crate) dropped: Arc<Vec<(u64, usize)>>,
    /// The newest version trimmed from the log.
    pub(crate) dropped_upto: u64,
    pub(crate) version: u64,
    pub(crate) modiff: u64,
    pub(crate) chars_modiff: u64,
    pub(crate) save_modiff: u64,
}

impl<V: Value> Buffer<V> {
    /// A text holding PIECE, unmodified. PIECE is at most `MAX_LEN` bytes:
    /// the VM refuses a longer file before it makes one.
    #[must_use]
    pub fn new(piece: &Piece, multibyte: bool) -> Self {
        let text = Text::new(piece, multibyte);
        let len = text.len_bytes();
        Self {
            text,
            props: Runs::new(len, PropSet::default()),
            markers: Arc::default(),
            overlays: Arc::default(),
            log: OpLog::default(),
            dropped: Arc::new(Vec::new()),
            dropped_upto: 0,
            version: 0,
            modiff: 0,
            chars_modiff: 0,
            save_modiff: 0,
        }
    }

    #[must_use]
    #[inline]
    pub fn text(&self) -> &Text {
        &self.text
    }

    /// The underlying property runs.
    #[must_use]
    #[inline]
    pub fn props(&self) -> &Runs<PropSet<V>> {
        &self.props
    }

    /// Whether no byte in the buffer has any text property, in O(1).
    #[must_use]
    #[inline]
    pub fn props_is_empty(&self) -> bool {
        self.props.summary_mask() == 0
    }

    /// Borrow the property set at byte AT and its enclosing run, without cloning.
    #[must_use]
    #[inline]
    pub fn props_ref_at(&self, at: usize) -> Option<(&PropSet<V>, Range<usize>)> {
        self.props.at(at)
    }

    /// Whether any byte in the buffer carries KEY.
    #[must_use]
    #[inline]
    pub fn has_prop_key(&self, key: Key) -> bool {
        self.props.has_prop_key(key)
    }

    /// Put all PAIRS over RANGE in one pass without op-log retention; returns whether anything changed.
    pub fn put_props(&mut self, range: Range<usize>, pairs: &[(Key, V, props::Typed)]) -> bool {
        let changed = self.props.put_props(range, pairs);
        if changed { self.modiff += 1; }
        changed
    }

    /// Remove KEYS over RANGE without op-log retention; returns whether anything changed.
    pub fn remove_props(&mut self, range: Range<usize>, keys: &[Key]) -> bool {
        let changed = self.props.remove_props(range, keys);
        if changed { self.modiff += 1; }
        changed
    }

    /// Replace RANGE with a uniform property SET without op-log retention.
    pub fn set_prop_set(&mut self, range: Range<usize>, set: PropSet<V>) -> bool {
        let changed = self.props.set_prop_set(range, set);
        if changed { self.modiff += 1; }
        changed
    }

    /// Splice pre-built RUNS (whose length must equal `range.len()`) over RANGE without op-log retention.
    pub fn splice_props(&mut self, range: Range<usize>, runs: Runs<PropSet<V>>) {
        debug_assert_eq!(runs.len(), range.len());
        if range.is_empty() { return; }
        self.props.splice(range, runs);
        self.modiff += 1;
    }

    /// Clear every property in the buffer in O(1) without op-log retention.
    pub fn reset_props(&mut self) {
        if self.props_is_empty() { return; }
        self.props = Runs::new(self.text.len_bytes(), PropSet::default());
        self.modiff += 1;
    }

    /// Map each property run over RANGE without op-log retention; returns whether anything changed.
    pub fn map_props_direct(&mut self, range: Range<usize>, f: impl FnMut(Range<usize>, &PropSet<V>) -> PropSet<V>) -> bool {
        let changed = self.props.map_changed(range, f);
        if changed { self.modiff += 1; }
        changed
    }

    /// The properties of the character at byte AT (empty past the end).
    #[must_use]
    pub fn props_at(&self, at: usize) -> PropSet<V> {
        self.props.at(at).map(|(p, _)| p.clone()).unwrap_or_default()
    }

    /// The property runs meeting RANGE.
    pub fn prop_runs(&self, range: Range<usize>) -> impl Iterator<Item = (Range<usize>, &PropSet<V>)> {
        self.props.iter(range)
    }

    #[must_use]
    pub fn markers(&self) -> &Anchors {
        &self.markers
    }

    #[must_use]
    pub fn overlays(&self) -> &Overlays {
        &self.overlays
    }

    /// GNU's `overlays-in` for OWNER over RANGE: an empty overlay at its
    /// end counts only at the text's end, wherever the narrowing is.
    #[must_use]
    pub fn overlays_in(&self, owner: u32, range: Range<usize>) -> Vec<OverlayId> {
        let z = self.text.len_bytes();
        self.overlays.overlays_in(owner, range.start, range.end, z)
    }

    /// The whole text as a place: point at its start, not narrowed.
    #[must_use]
    pub fn whole(&self) -> Place {
        Place::whole(self.text.len_bytes())
    }

    /// Narrow PLACE to RANGE (`narrow-to-region`; the whole text widens),
    /// keeping point inside it.
    ///
    /// # Errors
    /// A range outside the text or off character boundaries.
    pub fn narrow(&self, place: &mut Place, range: Range<usize>) -> Result<(), Error> {
        self.check_range(&range)?;
        place.point = place.point.clamp(range.start, range.end);
        (place.begv, place.zv) = (range.start, range.end);
        Ok(())
    }

    /// Move PLACE's point to AT, kept inside its narrowing (`goto-char`).
    ///
    /// # Errors
    /// A position outside the text or inside a character.
    pub fn goto(&self, place: &mut Place, at: usize) -> Result<(), Error> {
        self.check_pos(at)?;
        place.point = at.clamp(place.begv, place.zv);
        Ok(())
    }

    /// Detach a marker directly without logging to the op log, returning its
    /// last byte position when it was present.
    pub fn remove_marker(&mut self, id: AnchorId) -> Option<usize> {
        Arc::make_mut(&mut self.markers).remove_with_pos(id)
    }

    /// Place, move, or detach a marker directly without logging to the op log.
    ///
    /// # Errors
    /// `Error::Position` when POS is out of bounds or off a character boundary.
    pub fn set_marker(
        &mut self,
        id: AnchorId,
        at: Option<(usize, Bias)>,
    ) -> Result<(), Error> {
        match at {
            Some((pos, bias)) => {
                self.check_pos(pos)?;
                Arc::make_mut(&mut self.markers).create(id, pos, bias);
            }
            None => {
                Arc::make_mut(&mut self.markers).remove(id);
            }
        }
        Ok(())
    }

    /// Park PLACE under KEY while its buffer is not current and other
    /// buffers edit the text: point, BEGV and ZV become anchors (left, left,
    /// right) that edits move. Only a text with more than one buffer parks.
    pub fn park(&mut self, key: u32, place: &Place) {
        let markers = Arc::make_mut(&mut self.markers);
        for (k, (pos, bias)) in parked(place).into_iter().enumerate() {
            markers.create(parked_id(key, k), pos, bias);
        }
    }

    /// The place parked under KEY, unparked; None when none is.
    pub fn unpark(&mut self, key: u32) -> Option<Place> {
        let markers = Arc::make_mut(&mut self.markers);
        let ids = [0, 1, 2].map(|k| parked_id(key, k));
        let [point, begv, zv] = ids.map(|id| markers.resolve(id));
        for id in ids {
            markers.remove(id);
        }
        Some(Place {
            point: point?,
            begv: begv?,
            zv: zv?,
        })
    }

    /// This version's number: one per applied op.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Whether the buffer changed since it was last marked saved.
    #[must_use]
    pub fn modified(&self) -> bool {
        self.modiff > self.save_modiff
    }

    /// Text and property changes so far (GNU's `buffer-modified-tick`).
    /// A tick, not a version: the VM may set it (`restore-buffer-modified-p`).
    #[must_use]
    pub fn modiff(&self) -> u64 {
        self.modiff
    }

    /// The tick of the last text change (`buffer-chars-modified-tick`).
    #[must_use]
    pub fn chars_modiff(&self) -> u64 {
        self.chars_modiff
    }

    /// The ops applied after version V, oldest first; None when the log no
    /// longer reaches back to V.
    #[must_use]
    pub fn since(&self, v: u64) -> Option<Vec<&Op<V>>> {
        if v > self.version {
            return None;
        }
        let wanted = usize::try_from(self.version - v).ok()?;
        let ops: Vec<&Op<V>> = self.log.iter().take(wanted).map(|(_, op)| op).collect();
        (ops.len() == wanted).then(|| ops.into_iter().rev().collect())
    }

    /// The text changes after version V, oldest first.
    pub fn changes_since(&self, v: u64) -> Option<Vec<Change>> {
        Some(self.since(v)?.into_iter().filter_map(Op::change).collect())
    }

    /// When the log no longer holds every op after version V: no position
    /// below the first returned moved in the trimmed ops after V, and the
    /// log holds every op after the second. A bound, never an overestimate.
    #[must_use]
    pub fn dropped_since(&self, v: u64) -> Option<(usize, u64)> {
        if v >= self.dropped_upto {
            return None;
        }
        let low = self
            .dropped
            .iter()
            .find(|&&(upto, _)| upto > v)
            .map_or(usize::MAX, |&(_, low)| low);
        Some((low, self.dropped_upto))
    }

    /// The ops of GONE, the chunk the log let go, folded into the steps:
    /// O(`CHUNK` + steps), whatever the log holds, without heap allocation.
    fn fold_dropped(&mut self, gone: &Chunk<(u64, Op<V>)>) {
        let mut touched = [(0u64, 0usize); crate::oplog::CHUNK];
        let mut len = 0usize;
        let mut last_v = None;
        for (v, op) in gone.items() {
            last_v = Some(*v);
            let at = match op.change() {
                Some(Change::Ins { at, .. } | Change::Del { at, .. } | Change::Overwrite { at, .. }) => at,
                Some(Change::Recode) => 0,
                None => continue,
            };
            touched[len] = (*v, at);
            len += 1;
        }
        if let Some(v) = last_v {
            self.dropped_upto = v;
        }
        fold_steps_into(Arc::make_mut(&mut self.dropped), &touched[..len]);
    }

    /// Mark the buffer saved (`set-buffer-modified-p` nil).
    pub fn mark_saved(&mut self) {
        self.save_modiff = self.modiff;
    }

    /// An insertion of PIECE at PLACE's point, as GNU's `insert` makes it: the
    /// text's own runs PROPS (none: no properties), or, given INHERIT
    /// (`insert-and-inherit`), the sticky properties around point merged
    /// under them.
    #[must_use]
    pub fn insert_op(
        &self,
        piece: Piece,
        props: Option<Vec<(usize, PropSet<V>)>>,
        inherit: Option<&Inherit<V>>,
        place: &Place,
    ) -> Op<V> {
        let at = place.point;
        let own = props.unwrap_or_else(|| vec![(piece.len(), PropSet::default())]);
        let props = match inherit {
            Some(how) => self.inherited(at, own, how),
            None => own,
        };
        let mut op = Op::Insert(Insert {
            at,
            piece,
            props: props.into(),
            before_markers: false,
            moves_point: true,
        });
        self.lower_op(&mut op);
        op
    }

    /// Lower an insertion op's payload and property boundaries once to this
    /// buffer's multibyte mode before applying or logging it.
    pub(crate) fn lower_op(&self, op: &mut Op<V>) {
        match op {
            Op::Insert(ins) => crate::text::lower_insert(ins, self.text.is_multibyte()),
            Op::Overwrite { piece, .. } => crate::text::lower_piece(piece, self.text.is_multibyte()),
            _ => {}
        }
    }

    fn inherited(
        &self,
        at: usize,
        own: Vec<(usize, PropSet<V>)>,
        how: &Inherit<V>,
    ) -> Vec<(usize, PropSet<V>)> {
        // The neighbours in the whole text: GNU inherits from text hidden by
        // the narrowing too (review S8).
        let left = if at > 0 {
            self.props_at(at - 1)
        } else {
            PropSet::default()
        };
        let right = self.props_at(at);
        // Inside a run GNU extends the interval: the text takes its set
        // whole, stickiness properties included.
        let sticky = if at > 0 && left == right {
            left
        } else {
            props::inherit(&left, &right, how)
        };
        own.into_iter()
            .map(|(len, set)| {
                let merged = set
                    .props()
                    .iter()
                    .rev()
                    .fold(sticky.clone(), |acc, p| acc.put(p.key, &p.value, &p.typed));
                (len, merged)
            })
            .collect()
    }

    /// A text LEN bytes long may be held.
    pub(crate) fn check_len(len: usize) -> Result<(), Error> {
        if len <= max_len() {
            Ok(())
        } else {
            Err(Error::TooLong(len))
        }
    }

    pub(crate) fn check_pos(&self, at: usize) -> Result<(), Error> {
        if at <= self.text.len_bytes() && self.text.is_boundary(at) {
            Ok(())
        } else {
            Err(Error::Position(at))
        }
    }

    /// AT is a boundary inside PLACE's accessible part, ends included
    /// (GNU's insertion signals `args-out-of-range` outside it).
    pub(crate) fn check_visible_pos(&self, at: usize, place: &Place) -> Result<(), Error> {
        self.check_pos(at)?;
        if (place.begv..=place.zv).contains(&at) {
            Ok(())
        } else {
            Err(Error::Position(at))
        }
    }

    /// RANGE lies on boundaries inside PLACE's accessible part (GNU's
    /// `validate_region` for deletions and `put-text-property`).
    pub(crate) fn check_visible_range(
        &self,
        range: &Range<usize>,
        place: &Place,
    ) -> Result<(), Error> {
        self.check_range(range)?;
        if place.begv <= range.start && range.end <= place.zv {
            Ok(())
        } else {
            Err(Error::Range(range.clone()))
        }
    }

    pub(crate) fn check_range(&self, range: &Range<usize>) -> Result<(), Error> {
        let ok = range.start <= range.end
            && range.end <= self.text.len_bytes()
            && self.text.is_boundary(range.start)
            && self.text.is_boundary(range.end);
        if ok {
            Ok(())
        } else {
            Err(Error::Range(range.clone()))
        }
    }

    /// Apply OP through PLACE, the current buffer's (it is shifted, and
    /// bounds the edit): change this version into the next one, whose number
    /// names the op, and give what it changed. No transaction is involved.
    ///
    /// # Errors
    /// An op naming positions or ids the text does not hold, or an edit
    /// outside PLACE's narrowing; nothing changes then.
    pub fn apply(&mut self, mut op: Op<V>, place: &mut Place) -> Result<Delta<V>, Error> {
        if let Op::SetMultibyte(how) = &op
            && how.multibyte() == self.text.is_multibyte()
        {
            return Ok(Delta::none());
        }
        self.lower_op(&mut op);
        let delta = self.apply_op(&op, place)?;
        self.log_op(op);
        Ok(delta)
    }

    /// OP, applied, as the next version.
    pub(crate) fn log_op(&mut self, op: Op<V>) {
        self.version += 1;
        if let Some(gone) = self.log.push((self.version, op), LOG_KEEP) {
            self.fold_dropped(&gone);
            self.log.recycle(gone);
        }
    }
}

/// A parked place's anchors: point and BEGV stay before an insertion there,
/// ZV goes after it.
fn parked(place: &Place) -> [(usize, Bias); 3] {
    [
        (place.point, Bias::Left),
        (place.begv, Bias::Left),
        (place.zv, Bias::Right),
    ]
}

/// The anchor of the Kth position of the place parked under KEY.
fn parked_id(key: u32, k: usize) -> AnchorId {
    let k = u32::try_from(k).unwrap_or(0);
    AnchorId {
        origin: PARKED,
        serial: key.wrapping_mul(3).wrapping_add(k),
    }
}

/// Fold TOUCHED `(version, position)` oldest-first into STEPS in place,
/// keeping at most 65 entries without heap allocation once STEPS has capacity.
fn fold_steps_into(steps: &mut Vec<(u64, usize)>, touched: &[(u64, usize)]) {
    let band = |low: usize| low.checked_add(1).map_or(usize::BITS, usize::ilog2);
    let mut out = [(0u64, 0usize); 65 + crate::oplog::CHUNK];
    let mut out_len = steps.len().min(65);
    out[..out_len].copy_from_slice(&steps[..out_len]);
    for &(v, at) in touched {
        while out_len > 0 && out[out_len - 1].1 >= at {
            out_len -= 1;
        }
        out[out_len] = (v, at);
        out_len += 1;
    }
    steps.clear();
    if steps.capacity() < 65 {
        steps.reserve_exact(65 - steps.capacity());
    }
    for &(v, low) in &out[..out_len] {
        match steps.last_mut() {
            Some(last) if band(last.1) == band(low) => last.0 = v,
            _ => steps.push((v, low)),
        }
    }
}

#[cfg(test)]
fn fold_steps(steps: &[(u64, usize)], touched: Vec<(u64, usize)>) -> Vec<(u64, usize)> {
    let mut out = steps.to_vec();
    fold_steps_into(&mut out, &touched);
    out
}

#[cfg(test)]
mod tests {
    use super::fold_steps;

    #[test]
    fn steps_never_claim_more_than_the_lowest_touch_since() {
        let mut seed = 7_u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            usize::try_from(seed >> 40).unwrap_or(0) % n
        };
        let (mut steps, mut all, mut v) = (Vec::new(), Vec::new(), 0_u64);
        for _ in 0..50 {
            let batch: Vec<(u64, usize)> = (0..200)
                .map(|_| {
                    v += 1 + next(3) as u64;
                    (
                        v,
                        if next(5) == 0 {
                            next(50)
                        } else {
                            1_000 + next(1 << 20)
                        },
                    )
                })
                .collect();
            all.extend(batch.iter().copied());
            steps = fold_steps(&steps, batch);
            assert!(steps.len() <= 65);
            let mut truth = vec![usize::MAX; all.len() + 1];
            for i in (0..all.len()).rev() {
                truth[i] = truth[i + 1].min(all[i].1);
            }
            for since in 0..v {
                let first = all.partition_point(|&(u, _)| u <= since);
                let bound = steps
                    .iter()
                    .find(|(u, _)| *u > since)
                    .map_or(usize::MAX, |&(_, low)| low);
                assert!(
                    bound <= truth[first],
                    "since {since}: {bound} > {}",
                    truth[first]
                );
            }
        }
    }

    #[test]
    fn key_mask_skips_unrelated_runs_and_direct_edits_track_changes() {
        use super::{Buffer, Piece};
        use crate::props::{Key, PropSet, Typed, tests::V};
        let mut buf: Buffer<V> = Buffer::new(&Piece::plain(&"a".repeat(20_000)), true);
        assert!(buf.props_is_empty());
        let face = Key(2);
        let syntax = Key(4);
        let custom = Key(100);
        for i in (0..20_000).step_by(2) {
            assert!(buf.put_props(i..i + 1, &[(face, V::N(i as u32), Typed::None)]));
        }
        assert!(!buf.props_is_empty());
        assert!(buf.has_prop_key(face));
        assert!(!buf.has_prop_key(syntax));
        assert!(!buf.has_prop_key(custom));
        use crate::runs::Dir::{Backward, Forward};
        let unlike = |b: &Buffer<V>, r, k, v: Option<&V>| b.props().prop_unlike_by(Forward, r, k, |p| p.map(|x| &x.value) == v);
        assert_eq!(buf.props().single_prop_change(Forward, 0, 20_000, syntax).0, 20_000);
        assert_eq!(buf.props().single_prop_change(Backward, 20_000, 0, syntax).0, 0);
        assert_eq!(unlike(&buf, 0..20_000, syntax, None), None);

        assert!(buf.put_props(12_345..12_350, &[(syntax, V::N(7), Typed::None)]));
        assert!(buf.put_props(18_000..18_010, &[(custom, V::N(9), Typed::None)]));
        assert!(buf.has_prop_key(syntax));
        assert!(buf.has_prop_key(custom));
        assert_eq!(buf.props().single_prop_change(Forward, 0, 20_000, syntax).0, 12_345);
        assert_eq!(buf.props().single_prop_change(Forward, 12_345, 20_000, syntax).0, 12_350);
        assert_eq!(buf.props().single_prop_change(Backward, 20_000, 0, syntax).0, 12_350);
        assert_eq!(buf.props().single_prop_change(Backward, 12_350, 0, syntax).0, 12_345);
        assert_eq!(unlike(&buf, 0..20_000, custom, None), Some(18_000));
        assert_eq!(unlike(&buf, 12_345..12_350, syntax, Some(&V::N(7))), None);
        assert_eq!(unlike(&buf, 12_345..12_351, syntax, Some(&V::N(7))), Some(12_350));

        assert!(!buf.remove_props(0..20_000, &[Key(999)]));
        assert!(buf.remove_props(0..20_000, &[syntax, custom]));
        assert!(!buf.has_prop_key(syntax));
        assert!(!buf.has_prop_key(custom));
        assert!(buf.set_prop_set(10..20, PropSet::from_pairs(&[(syntax, V::N(1), Typed::None)])));
        assert!(!buf.set_prop_set(10..20, PropSet::from_pairs(&[(syntax, V::N(1), Typed::None)])));
        buf.reset_props();
        assert!(buf.props_is_empty());
    }

    #[test]
    fn monoid_summary_keeps_constant_and_sparse_key_visits_logarithmic() {
        use super::{Buffer, Piece};
        use crate::props::{Key, Typed, tests::V};
        let face = Key(2);
        let fontified = Key(6);
        let t = V::N(1);

        // Hold deciding fontified runs fixed (1 constant run, then 3 runs) while
        // unrelated face runs grow across three orders of magnitude.
        for &n_faces in &[100usize, 1_000, 10_000, 40_000] {
            let len = n_faces * 2;
            let mut buf: Buffer<V> = Buffer::new(&Piece::plain(&"a".repeat(len)), true);
            assert!(buf.put_props(0..len, &[(fontified, t.clone(), Typed::None)]));
            for i in 0..n_faces {
                assert!(buf.put_props(i * 2..i * 2 + 1, &[(face, V::N((i % 7) as u32), Typed::None)]));
            }
            assert!(buf.props().count() >= n_faces);

            use crate::runs::Dir::{Backward, Forward};
            // Constant fontified=t across every run: 0 tree node visits.
            assert_eq!(buf.props().single_prop_change(Forward, 0, len, fontified), (len, 0));
            assert_eq!(buf.props().single_prop_change(Backward, len, 0, fontified), (0, 0));
            assert_eq!(
                buf.props().prop_unlike_by_counted(Forward, 0..len, fontified, |p| p.map(|x| &x.value) == Some(&t)),
                (None, 0),
            );

            // Now clear one middle gap (3 deciding fontified runs: t, absent, t).
            let gap = (len / 2)..(len / 2 + 10);
            assert!(buf.remove_props(gap.clone(), &[fontified]));
            let (next_pos, next_visits) = buf.props().single_prop_change(Forward, 0, len, fontified);
            assert_eq!(next_pos, gap.start);
            let (prev_pos, prev_visits) = buf.props().single_prop_change(Backward, len, 0, fontified);
            assert_eq!(prev_pos, gap.end);
            let (unlike_pos, unlike_visits) =
                buf.props().prop_unlike_by_counted(Forward, 0..len, fontified, |p| p.map(|x| &x.value) == Some(&t));
            assert_eq!(unlike_pos, Some(gap.start));

            let budget = 6 * (len.ilog2() as usize + 4);
            assert!(
                next_visits <= budget && prev_visits <= budget && unlike_visits <= budget,
                "n_faces={n_faces}: visits next={next_visits} prev={prev_visits} unlike={unlike_visits} > budget={budget}"
            );
        }
    }

    #[test]
    fn monoid_summary_handles_hashed_key_collisions_and_snapshot_isolation() {
        use super::{Buffer, Piece};
        use crate::props::{self, Key, Typed, tests::V};
        // Find two keys >= 32 that collide on the same upper hash bit.
        let k1 = Key(100);
        let bit = props::key_bit(k1);
        let k2 = (101u32..10_000)
            .map(Key)
            .find(|&k| props::key_bit(k) == bit)
            .expect("colliding upper key");

        let mut buf: Buffer<V> = Buffer::new(&Piece::plain(&"x".repeat(200)), true);
        assert!(buf.put_props(0..200, &[(k1, V::N(1), Typed::None)]));
        assert!(buf.put_props(50..100, &[(k2, V::N(2), Typed::None)]));
        assert!(buf.put_props(120..140, &[(k1, V::N(3), Typed::None)]));

        use crate::runs::Dir::{Backward, Forward};
        let unlike = |r, k, v: Option<&V>| buf.props().prop_unlike_by(Forward, r, k, |p| p.map(|x| &x.value) == v);
        assert_eq!(buf.props().single_prop_change(Forward, 0, 200, k1).0, 120);
        assert_eq!(buf.props().single_prop_change(Forward, 120, 200, k1).0, 140);
        assert_eq!(buf.props().single_prop_change(Backward, 200, 0, k1).0, 140);
        assert_eq!(buf.props().single_prop_change(Backward, 140, 0, k1).0, 120);
        assert_eq!(buf.props().single_prop_change(Forward, 0, 200, k2).0, 50);
        assert_eq!(buf.props().single_prop_change(Forward, 50, 200, k2).0, 100);
        assert_eq!(unlike(0..200, k1, Some(&V::N(1))), Some(120));
        assert_eq!(unlike(0..200, k2, None), Some(50));

        // Verify in-place unique fast paths preserve cloned snapshots untouched.
        let snap = buf.clone();
        assert!(buf.put_props(50..100, &[(k2, V::N(99), Typed::None)]));
        assert!(buf.put_props(45..50, &[(k2, V::N(99), Typed::None)]));
        assert!(buf.put_props(100..105, &[(k2, V::N(99), Typed::None)]));
        assert_eq!(snap.props_at(60).get(k2).map(|p| &p.value), Some(&V::N(2)));
        assert!(snap.props_at(47).get(k2).is_none());
        assert!(snap.props_at(102).get(k2).is_none());
        assert_eq!(buf.props_at(47).get(k2).map(|p| &p.value), Some(&V::N(99)));
        assert_eq!(buf.props_at(102).get(k2).map(|p| &p.value), Some(&V::N(99)));
    }

    #[test]
    fn interior_split_preserves_monoid_summary_and_snapshots() {
        use super::{Buffer, Piece};
        use crate::props::{Key, Typed, tests::V};
        let face = Key(2);
        let fontified = Key(6);
        let len = 4_000usize;
        let mut buf: Buffer<V> = Buffer::new(&Piece::plain(&"a".repeat(len)), true);
        assert!(buf.put_props(0..len, &[(fontified, V::N(1), Typed::None)]));
        let mut snap_at_half = None;
        for i in 0..500 {
            let start = i * 7 + 2;
            let end = start + 3;
            assert!(buf.put_props(start..end, &[(face, V::N((i % 11) as u32), Typed::None)]));
            if i == 250 {
                snap_at_half = Some(buf.clone());
            }
        }
        use crate::runs::Dir::{Backward, Forward};
        assert_eq!(buf.props().single_prop_change(Forward, 0, len, fontified), (len, 0));
        assert_eq!(buf.props().single_prop_change(Forward, 0, len, face).0, 2);
        assert_eq!(buf.props().single_prop_change(Forward, 2, len, face).0, 5);
        assert_eq!(buf.props().single_prop_change(Forward, 5, len, face).0, 9);
        assert_eq!(buf.props().single_prop_change(Backward, len, 0, face).0, 499 * 7 + 5);

        let snap = snap_at_half.expect("snapshot taken");
        assert!(snap.props_at(300 * 7 + 3).get(face).is_none());
        assert_eq!(buf.props_at(300 * 7 + 3).get(face).map(|p| &p.value), Some(&V::N(300 % 11)));
        assert_eq!(snap.props().single_prop_change(Forward, 0, len, fontified), (len, 0));
    }

    #[test]
    fn right_edge_merge_keeps_left_plist_order_s3b04() {
        use super::{Buffer, Piece};
        use crate::props::{Key, PropSet, Typed, tests::V};
        let (p, q) = (Key(10), Key(11));
        let mut buf: Buffer<V> = Buffer::new(&Piece::plain("abcd"), true);
        let left = PropSet::from_pairs(&[(p, V::N(1), Typed::None), (q, V::N(2), Typed::None)]);
        let right = PropSet::from_pairs(&[(q, V::N(2), Typed::None), (p, V::N(3), Typed::None)]);
        assert!(buf.set_prop_set(0..2, left));
        assert!(buf.set_prop_set(2..4, right));
        assert!(buf.put_props(1..2, &[(p, V::N(3), Typed::None)]));
        let keys: Vec<Key> = buf.props_at(1).props().iter().map(|e| e.key).collect();
        assert_eq!(keys, vec![p, q]);
        assert_eq!(buf.props().count(), 2);
    }
}

//! Rows of a log read tail-first, by one writer, for readers on any thread.
//!
//! A row is a line with its property runs; a hole is one short line that
//! stands for a part of the log not read yet, carrying a `Typed::Hole`
//! with the adapter's opaque token. The writer appends rows at the tail,
//! replaces a hole with a page (which may hold smaller holes) when the
//! adapter has read it, and rewrites or grows a row it named with a token;
//! readers `load` the latest published text and never wait. A named item's
//! ends are left-biased anchors: nothing but the item's own edits inserts
//! at them.

use crate::anchors::{AnchorId, Bias};
use crate::buffer::{Buffer, Error, Place};
use crate::ops::{Change, Insert, Op};
use crate::props::{Key, PropSet, Typed, Value};
use crate::text::Piece;
use arc_swap::ArcSwap;
use rustc_hash::{FxHashMap, FxHashSet};
use std::ops::Range;
use std::sync::Arc;

/// One line: its text (a newline is added) and its property runs, as
/// (length, set) from its start; text past the runs is plain. A token lets
/// the writer `replace` or `extend` it later.
#[derive(Clone, Debug)]
pub struct Row<V> {
    pub text: String,
    pub runs: Vec<(usize, PropSet<V>)>,
    pub token: Option<u64>,
}

/// What a page holds, in order.
#[derive(Clone, Debug)]
pub enum Item<V> {
    Row(Row<V>),
    /// A part not read yet, named by the adapter's token (a fixnum to Lisp).
    Hole(u64),
}

/// Why an edit did not land. Nothing past the refused op changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowError {
    /// No live item has that token.
    NoToken(u64),
    /// `extend` named a hole.
    NotARow(u64),
    /// A page names a token live elsewhere, or one twice.
    LiveToken(u64),
    /// The text refused an op: the writer is not its only one.
    Refused(Error),
}

impl From<Error> for RowError {
    fn from(e: Error) -> Self {
        RowError::Refused(e)
    }
}

/// A named item's extent, its newline included, and whether it is a hole.
#[derive(Clone, Copy)]
struct Named {
    start: AnchorId,
    end: AnchorId,
    hole: bool,
}

/// A page as one insertion: its text, its runs, and each named item's
/// token, extent in it, and whether it is a hole.
struct Page<V> {
    text: String,
    props: Vec<(usize, PropSet<V>)>,
    named: Vec<(u64, Range<usize>, bool)>,
}

/// Where the writer publishes, and readers load from.
pub type Slot<V> = Arc<ArcSwap<Buffer<V>>>;

/// The latest published text: a load, never a lock.
#[must_use]
pub fn load<V>(slot: &Slot<V>) -> Arc<Buffer<V>> {
    slot.load_full()
}

/// The token of the hole at POS in TEXT, if POS is in one: a search or a
/// motion that reaches it reports the token instead of waiting.
#[must_use]
pub fn hole_at<V: Value>(text: &Buffer<V>, pos: usize) -> Option<u64> {
    text.props_at(pos)
        .props()
        .iter()
        .find_map(|p| match p.typed {
            Typed::Hole(token) => Some(token),
            _ => None,
        })
}

/// POS in TEXT as it was at version FROM, followed through the edits
/// since: text inserted at POS goes after it (a marker of insertion type
/// nil), and POS inside deleted text goes to the deletion's start. How a
/// reader keeps point and window-start as plain offsets in a text it does
/// not write.
///
/// It reads whatever history the log still holds (the last `LOG_KEEP` ops
/// at least, at most 64 more), with no cutoff by age. Ops
/// trimmed from it are folded into the lowest position each touched, so a
/// reader the log no longer reaches keeps POS when no dropped op since
/// FROM touched text before it (a chat scrolled up while its agent
/// streams). None when one may have moved it, or when
/// `set-buffer-multibyte` read the text again (POS 0 excepted).
#[must_use]
pub fn follow<V: Value>(text: &Buffer<V>, from: u64, pos: usize) -> Option<usize> {
    let from = match text.dropped_since(from) {
        Some((low, upto)) if pos <= low => upto,
        Some(_) => return None,
        None => from,
    };
    let changes = text.changes_since(from)?;
    changes
        .into_iter()
        .try_fold(pos, |pos, change| match change {
            Change::Ins { at, len } if at < pos => Some(pos + len),
            Change::Del { at, len } if at < pos => Some(at.max(pos.saturating_sub(len))),
            Change::Recode => (pos == 0).then_some(0),
            _ => Some(pos),
        })
}

/// A hole's line.
const HOLE: &str = "\u{22ef}\n";

/// The anchor maker named items use, apart from markers' and parked places'.
const ROWS: u32 = u32::MAX - 1;

/// TEXT's RUNS, clipped to it, then the rest plain and EXTRA plain bytes.
fn runs_over<V>(text: &str, runs: &[(usize, PropSet<V>)], extra: usize) -> Vec<(usize, PropSet<V>)>
where
    V: Clone,
{
    let mut out = Vec::with_capacity(runs.len() + 1);
    let mut covered = 0;
    for (len, set) in runs {
        let len = (*len).min(text.len() - covered);
        if len > 0 {
            out.push((len, set.clone()));
        }
        covered += len;
    }
    let rest = text.len() - covered + extra;
    if rest > 0 {
        out.push((rest, PropSet::default()));
    }
    out
}

/// The single writer of a text of rows and holes.
pub struct Rows<V> {
    head: Buffer<V>,
    place: Place,
    slot: Slot<V>,
    /// The version the slot holds.
    published: u64,
    hole_key: Key,
    named: FxHashMap<u64, Named>,
    serial: u32,
}

impl<V: Value> Rows<V> {
    /// A text of ITEMS (usually a hole, then the tail's rows), published.
    /// `hole_key` is the property a hole's token goes under.
    ///
    /// # Errors
    ///
    /// `LiveToken` when ITEMS name a token twice, `Refused` when the text
    /// refuses the first page.
    pub fn open(hole_key: Key, items: &[Item<V>]) -> Result<Self, RowError> {
        let head = Buffer::new(&Piece::plain(""), true);
        let slot = Arc::new(ArcSwap::from_pointee(head.clone()));
        let mut rows = Self {
            place: head.whole(),
            published: head.version(),
            head,
            slot,
            hole_key,
            named: FxHashMap::default(),
            serial: 0,
        };
        rows.insert(0, items)?;
        rows.publish();
        Ok(rows)
    }

    /// Where readers load from.
    #[must_use]
    pub fn slot(&self) -> Slot<V> {
        Arc::clone(&self.slot)
    }

    /// The writer's text, ahead of what is published.
    #[must_use]
    pub fn head(&self) -> &Buffer<V> {
        &self.head
    }

    /// ITEMS at the tail.
    ///
    /// # Errors
    ///
    /// `LiveToken` when ITEMS name a live token or one twice, `Refused` when
    /// the text refuses the insertion.
    pub fn append(&mut self, items: &[Item<V>]) -> Result<(), RowError> {
        self.insert(self.head.text().len_bytes(), items).map(|_| ())
    }

    /// The hole or row named TOKEN replaced by ITEMS: a page read into a
    /// hole (which may leave a smaller hole, TOKEN again), or a row
    /// rewritten (a tool row from started to ended).
    ///
    /// # Errors
    ///
    /// `NoToken` when no live item has TOKEN, `LiveToken` when ITEMS name
    /// another live token, `Refused` when the text refuses an edit.
    pub fn replace(&mut self, token: u64, items: &[Item<V>]) -> Result<(), RowError> {
        let named = *self.named.get(&token).ok_or(RowError::NoToken(token))?;
        let at = self.resolve(named.start, token)?;
        // ITEMS may name TOKEN again.
        self.named.remove(&token);
        // The page goes in before the item goes out, so a reader's offset
        // at the item's start stays on the page's first row, and one after
        // the item stays on its text.
        let len = self.insert(at, items).inspect_err(|_| {
            self.named.insert(token, named);
        })?;
        let end = self.resolve(named.end, token)?;
        self.apply(Op::Delete {
            range: at + len..end,
            keep: false,
        })?;
        self.apply(Op::Marker {
            id: named.start,
            at: None,
        })?;
        self.apply(Op::Marker {
            id: named.end,
            at: None,
        })?;
        Ok(())
    }

    /// TEXT with its RUNS (as a row's) added to the end of the row named
    /// TOKEN, before its newline: a streaming message's delta.
    ///
    /// # Errors
    ///
    /// `NoToken` when no live item has TOKEN, `NotARow` when it is a hole,
    /// `Refused` when the text refuses the insertion.
    pub fn extend(
        &mut self,
        token: u64,
        text: &str,
        runs: &[(usize, PropSet<V>)],
    ) -> Result<(), RowError> {
        let named = *self.named.get(&token).ok_or(RowError::NoToken(token))?;
        if named.hole {
            return Err(RowError::NotARow(token));
        }
        if text.is_empty() {
            return Ok(());
        }
        let end = self.resolve(named.end, token)?;
        let newline = end.checked_sub(1).ok_or(RowError::NotARow(token))?;
        self.apply(Op::Insert(Insert {
            at: newline,
            piece: Piece::plain(text),
            props: runs_over(text, runs, 0).into(),
            before_markers: false,
            moves_point: false,
        }))?;
        Ok(())
    }

    /// Makes the writer's text the one readers load; nothing when it has
    /// not changed since the last publish. Publishing at most once a frame
    /// (the agents thread does at its frame tick) is the caller's to keep:
    /// each publish is a snapshot readers may see.
    pub fn publish(&mut self) {
        if self.head.version() != self.published {
            self.published = self.head.version();
            self.slot.store(Arc::new(self.head.clone()));
        }
    }

    fn resolve(&self, id: AnchorId, token: u64) -> Result<usize, RowError> {
        self.head
            .markers()
            .resolve(id)
            .ok_or(RowError::NoToken(token))
    }

    /// ITEMS inserted at AT; how many bytes they took.
    fn insert(&mut self, at: usize, items: &[Item<V>]) -> Result<usize, RowError> {
        let page = self.page(items);
        let mut tokens = FxHashSet::default();
        if let Some(&(token, ..)) = page
            .named
            .iter()
            .find(|(t, ..)| self.named.contains_key(t) || !tokens.insert(*t))
        {
            return Err(RowError::LiveToken(token));
        }
        let len = page.text.len();
        if len == 0 {
            return Ok(0);
        }
        self.apply(Op::Insert(Insert {
            at,
            piece: Piece::plain(&page.text),
            props: page.props.into(),
            before_markers: false,
            moves_point: false,
        }))?;
        for (token, range, hole) in page.named {
            let start = self.anchor(at + range.start)?;
            let end = self.anchor(at + range.end)?;
            self.named.insert(token, Named { start, end, hole });
        }
        Ok(len)
    }

    fn anchor(&mut self, pos: usize) -> Result<AnchorId, Error> {
        let id = AnchorId {
            origin: ROWS,
            serial: self.serial,
        };
        self.serial = self.serial.wrapping_add(1);
        self.apply(Op::Marker {
            id,
            at: Some((pos, Bias::Left)),
        })?;
        Ok(id)
    }

    fn page(&self, items: &[Item<V>]) -> Page<V> {
        let mut page = Page {
            text: String::new(),
            props: Vec::new(),
            named: Vec::new(),
        };
        for item in items {
            let start = page.text.len();
            let token = match item {
                Item::Row(row) => {
                    page.props.extend(runs_over(&row.text, &row.runs, 1));
                    page.text.push_str(&row.text);
                    page.text.push('\n');
                    row.token.map(|t| (t, false))
                }
                Item::Hole(token) => {
                    let typed = Typed::Hole(*token);
                    let set = PropSet::default().put(self.hole_key, &V::fixnum(*token), &typed);
                    page.props.push((HOLE.len(), set));
                    page.text.push_str(HOLE);
                    Some((*token, true))
                }
            };
            if let Some((token, hole)) = token {
                page.named.push((token, start..page.text.len(), hole));
            }
        }
        page
    }

    fn apply(&mut self, op: Op<V>) -> Result<(), Error> {
        self.head.apply(op, &mut self.place).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::props::tests::V;
    use crate::props::{FaceKey, Typed};

    const HOLE_KEY: Key = Key(30);
    const FACE: Key = Key(1);

    fn row(text: &str) -> Item<V> {
        let face = PropSet::default().put(FACE, &V::N(1), &Typed::Face(FaceKey(1)));
        Item::Row(Row {
            text: text.to_owned(),
            runs: vec![(1, face)],
            token: None,
        })
    }

    fn text(b: &Buffer<V>) -> String {
        b.text()
            .contiguous(0..b.text().len_bytes())
            .expect("valid range")
            .expect("utf8")
            .into_owned()
    }

    #[test]
    fn a_page_replaces_its_hole_and_may_leave_a_smaller_one() {
        let mut rows = Rows::open(HOLE_KEY, &[Item::Hole(1), row("b"), row("c")]).expect("opens");
        assert_eq!(text(rows.head()), "\u{22ef}\nb\nc\n");
        assert_eq!(
            (hole_at(rows.head(), 0), hole_at(rows.head(), 4)),
            (Some(1), None)
        );
        assert_eq!(rows.head().props_at(4).face(), Some(FaceKey(1)));
        rows.replace(1, &[row("a"), Item::Hole(2)]).expect("hole 1");
        assert_eq!(text(rows.head()), "a\n\u{22ef}\nb\nc\n");
        assert_eq!(hole_at(rows.head(), 2), Some(2));
        assert_eq!(rows.replace(1, &[]), Err(RowError::NoToken(1)));
        rows.replace(2, &[row("a2")]).expect("hole 2");
        assert_eq!(text(rows.head()), "a\na2\nb\nc\n");
        assert_eq!(rows.head().markers().len(), 0);
    }

    #[test]
    fn readers_see_only_what_is_published() {
        let mut rows = Rows::open(HOLE_KEY, &[row("a")]).expect("opens");
        let slot = rows.slot();
        let before = load(&slot);
        rows.append(&[row("b")]).expect("appends");
        assert_eq!(text(&load(&slot)), "a\n");
        rows.publish();
        assert_eq!(
            (text(&before), text(&load(&slot))),
            ("a\n".to_owned(), "a\nb\n".to_owned())
        );
    }

    #[test]
    fn a_page_above_the_view_leaves_the_view_on_its_text() {
        let mut rows =
            Rows::open(HOLE_KEY, &[Item::Hole(1), Item::Hole(2), row("tail")]).expect("opens");
        let seen = rows.head().clone();
        let top = seen.text().len_bytes() - "tail\n".len();
        rows.replace(2, &[row("two"), row("more")]).expect("hole 2");
        rows.replace(1, &[row("one")]).expect("hole 1");
        let now = rows.head();
        let moved = follow(now, seen.version(), top).expect("in the log");
        assert_eq!(&text(now)[moved..], "tail\n");
        assert_eq!(follow(now, seen.version(), 0), Some(0));
    }

    #[test]
    fn a_page_may_keep_its_token_but_not_take_a_live_one() {
        let mut rows = Rows::open(HOLE_KEY, &[Item::Hole(1), Item::Hole(2)]).expect("opens");
        rows.replace(1, &[row("a"), Item::Hole(1)])
            .expect("reuses its own");
        assert_eq!(hole_at(rows.head(), 2), Some(1));
        rows.replace(1, &[row("b")]).expect("the smaller hole 1");
        assert_eq!(text(rows.head()), "a\nb\n\u{22ef}\n");
        assert_eq!(
            rows.replace(2, &[Item::Hole(3), Item::Hole(3)]),
            Err(RowError::LiveToken(3))
        );
        assert_eq!(rows.append(&[Item::Hole(2)]), Err(RowError::LiveToken(2)));
        rows.replace(2, &[]).expect("hole 2 is still there");
        assert_eq!(text(rows.head()), "a\nb\n");
    }

    #[test]
    fn an_offset_inside_a_removed_hole_follows_to_its_start() {
        let mut rows = Rows::open(HOLE_KEY, &[Item::Hole(1), row("x")]).expect("opens");
        let seen = rows.head().version();
        rows.replace(1, &[]).expect("hole 1");
        assert_eq!(follow(rows.head(), seen, 3), Some(0));
    }

    fn named(text: &str, token: u64) -> Item<V> {
        Item::Row(Row {
            text: text.to_owned(),
            runs: vec![],
            token: Some(token),
        })
    }

    #[test]
    fn a_named_row_is_rewritten_and_grown_in_place() {
        let mut rows =
            Rows::open(HOLE_KEY, &[Item::Hole(1), named("", 7), row("next")]).expect("opens");
        let seen = rows.head().version();
        let below = text(rows.head()).find("next").expect("there");
        rows.extend(7, "Hel", &[]).expect("row 7");
        rows.extend(7, "lo", &[]).expect("row 7");
        assert_eq!(text(rows.head()), "\u{22ef}\nHello\nnext\n");
        rows.replace(7, &[named("tool: ended", 7)]).expect("row 7");
        rows.extend(7, "!", &[]).expect("still named");
        assert_eq!(text(rows.head()), "\u{22ef}\ntool: ended!\nnext\n");
        let now = follow(rows.head(), seen, below).expect("in the log");
        assert_eq!(&text(rows.head())[now..], "next\n");
        assert_eq!(rows.extend(1, "x", &[]), Err(RowError::NotARow(1)));
        assert_eq!(rows.extend(8, "x", &[]), Err(RowError::NoToken(8)));
        rows.replace(1, &[named("old", 8)]).expect("hole 1");
        rows.extend(8, " turn", &[]).expect("row 8");
        assert_eq!(text(rows.head()), "old turn\ntool: ended!\nnext\n");
    }

    #[test]
    fn a_reader_the_log_left_behind_keeps_its_place_unless_it_moved() {
        let mut rows = Rows::open(HOLE_KEY, &[named("first", 9), row("tail")]).expect("opens");
        let seen = rows.head().version();
        let tail = text(rows.head()).find("tail").expect("there");
        for i in 0..10_000 {
            rows.append(&[row(&format!("row {i}"))]).expect("appends");
        }
        assert!(
            rows.head().changes_since(seen).is_none(),
            "the log was trimmed"
        );
        assert_eq!(follow(rows.head(), seen, 2), Some(2));
        assert_eq!(follow(rows.head(), seen, tail), Some(tail));
        let later = rows.head().version();
        rows.extend(9, "!", &[]).expect("row 9");
        for i in 0..10_000 {
            rows.append(&[row(&format!("more {i}"))]).expect("appends");
        }
        assert_eq!(follow(rows.head(), later, 2), Some(2));
        assert_eq!(follow(rows.head(), later, tail), None);
    }

    /// Sol's probe (S1): one named row and one publish a frame. A flat
    /// directory copied a pointer per 64 anchors a frame, so doubling the
    /// frames quadrupled the copies; the trie copies its top level and 32
    /// pointers a node on the paths a frame writes (O(log n) nodes), so
    /// doubling them about doubles the copies (2.0x at these sizes). Below
    /// 32 chunks the top level is the whole directory, which is why the
    /// probe runs past 4,096 anchors.
    #[test]
    fn frame_writes_do_not_copy_the_whole_anchor_directory() {
        use crate::persist::tests::take_copied_refs;
        fn copies(frames: usize) -> usize {
            let mut rows = Rows::<V>::open(HOLE_KEY, &[]).expect("opens");
            let _ = take_copied_refs();
            for token in 0..frames as u64 {
                rows.append(&[named("tool", token)]).expect("appends");
                rows.publish();
            }
            take_copied_refs()
        }
        let (small, large) = (copies(16_384), copies(32_768));
        assert!(
            large <= 3 * small,
            "{small} for 16,384 frames, {large} for 32,768"
        );
    }

    /// Sol's S2, at a limit a test can reach: an edit past it is refused
    /// before text, version or tokens change, and a hole at the limit can
    /// still be read in.
    #[test]
    fn an_edit_past_the_limit_is_refused_and_changes_nothing() {
        use crate::buffer::TEST_MAX_LEN;
        TEST_MAX_LEN.with(|l| l.set(64));
        let mut rows = Rows::open(HOLE_KEY, &[named("ab", 1)]).expect("opens");
        while rows.head().text().len_bytes() + 8 <= 64 - HOLE.len() {
            rows.append(&[row("1234567")]).expect("fits");
        }
        let at = rows.head().text().len_bytes();
        rows.append(&[Item::Hole(2)]).expect("a hole fits");
        let (before, version) = (text(rows.head()), rows.head().version());
        let too_long = |r: Result<(), RowError>| matches!(r, Err(RowError::Refused(Error::TooLong(n))) if n > 64);
        assert!(too_long(rows.append(&[row(&"x".repeat(64))])));
        assert!(too_long(rows.extend(1, &"y".repeat(64), &[])));
        assert!(too_long(rows.replace(2, &[row(&"z".repeat(64))])));
        assert_eq!(
            (text(rows.head()), rows.head().version()),
            (before, version)
        );
        assert_eq!(hole_at(rows.head(), at), Some(2));
        rows.replace(2, &[]).expect("hole 2 is still named");
        assert_eq!(hole_at(rows.head(), at), None);
        rows.extend(1, "c", &[]).expect("row 1 is still named");
        assert!(text(rows.head()).starts_with("abc\n"));
        TEST_MAX_LEN.with(|l| l.set(crate::buffer::MAX_LEN));
    }

    /// Sol's probe (S3), corrected to the contract: `follow` answers from
    /// whatever history the log keeps, with no cutoff by age, and past a
    /// trim from the lowest position the dropped ops touched.
    #[test]
    fn follow_reads_the_kept_history_then_the_folded_steps() {
        let mut rows = Rows::<V>::open(HOLE_KEY, &[named("a", 1)]).expect("opens");
        let old = load(&rows.slot());
        rows.extend(1, "b", &[]).expect("row 1");
        let item = row("x");
        for _ in 0..4_097 {
            rows.append(std::slice::from_ref(&item)).expect("appends");
        }
        rows.publish();
        let latest = load(&rows.slot());
        assert_eq!(follow(&latest, old.version() + 1, 0), Some(0));
        assert_eq!(follow(&latest, old.version(), 0), Some(0));
        assert_eq!(follow(&latest, old.version(), 2), Some(3), "4,098 ops back");
        for _ in 0..5_000 {
            rows.append(std::slice::from_ref(&item)).expect("appends");
        }
        rows.publish();
        let trimmed = load(&rows.slot());
        assert!(
            trimmed.since(old.version()).is_none(),
            "the log was trimmed"
        );
        assert_eq!(follow(&trimmed, old.version(), 1), Some(1));
        assert_eq!(
            follow(&trimmed, old.version(), 2),
            None,
            "the extend moved it"
        );
    }

    /// S4: a publish with nothing new keeps the slot as it was.
    #[test]
    fn a_publish_with_nothing_new_changes_nothing() {
        let mut rows = Rows::<V>::open(HOLE_KEY, &[row("a")]).expect("opens");
        let slot = rows.slot();
        let first = load(&slot);
        rows.publish();
        assert!(Arc::ptr_eq(&first, &load(&slot)));
        rows.append(&[row("b")]).expect("appends");
        rows.publish();
        let second = load(&slot);
        assert!(second.version() > first.version());
        rows.publish();
        assert!(Arc::ptr_eq(&second, &load(&slot)));
    }

    /// The log holds at least `LOG_KEEP` ops and at most 64 more; for every
    /// version it keeps, `follow` gives what replaying the whole history
    /// gives, and for one it no longer keeps, that or None.
    #[test]
    fn follow_matches_a_replay_for_every_kept_version() {
        let mut b = Buffer::<V>::new(&Piece::plain(&"x".repeat(300)), true);
        let mut place = b.whole();
        let mut seed = 5_u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            usize::try_from(seed >> 33).unwrap_or(0) % n
        };
        let mut history = Vec::new();
        for _ in 0..10_000 {
            let len = b.text().len_bytes();
            let at = next(len);
            let op = if next(2) == 0 && len > 100 {
                Op::Delete {
                    range: at..(at + 1 + next(3)).min(len),
                    keep: false,
                }
            } else {
                Op::Insert(Insert {
                    at,
                    piece: Piece::plain("yy"),
                    props: Arc::from([]),
                    before_markers: false,
                    moves_point: false,
                })
            };
            assert!(b.apply(op, &mut place).is_ok());
            history.extend(b.changes_since(b.version() - 1).expect("kept"));
            let (held, keep) = (b.log.len(), crate::buffer::LOG_KEEP);
            let all = usize::try_from(b.version()).unwrap_or(usize::MAX);
            assert!(held >= keep.min(all) && held <= keep + 64, "{held} held");
        }
        let replay = |from: u64, pos: usize| {
            let skip = usize::try_from(from).unwrap_or(usize::MAX);
            history[skip..]
                .iter()
                .fold(pos, |pos, change| match *change {
                    Change::Ins { at, len } if at < pos => pos + len,
                    Change::Del { at, len } if at < pos => at.max(pos.saturating_sub(len)),
                    _ => pos,
                })
        };
        let (mut kept, mut older) = (0, 0);
        let oldest = (0..=b.version())
            .find(|&v| b.since(v).is_some())
            .unwrap_or(0);
        let versions = (0..oldest).step_by(37).chain(oldest..=b.version());
        for v in versions {
            for pos in [1, 150, 299] {
                let got = follow(&b, v, pos);
                if b.since(v).is_some() {
                    kept += 1;
                    assert_eq!(got, Some(replay(v, pos)), "version {v}, {pos}");
                } else {
                    older += 1;
                    assert!(
                        got.is_none_or(|p| p == replay(v, pos)),
                        "version {v}, {pos}"
                    );
                }
            }
        }
        assert!(
            kept >= 3 * crate::buffer::LOG_KEEP && older > 0,
            "{kept} kept, {older} older"
        );
    }
}

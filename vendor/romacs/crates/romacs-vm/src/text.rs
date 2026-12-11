//! Buffer text and properties backed by `romacs_store::Buffer<StoreVal>`;
//! restrictions remain byte-canonical.
#[cfg(test)]
use crate::properties::Key;
use crate::store_val::{StoreVal, store_key};
use crate::{Result, Value, coordinates::*, indirect::Shared};
use romacs_store::{Buffer as StoreBuffer, Insert, Op, Piece, Place, PropSet, Runs, Slice, Typed};
use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;
pub(crate) mod spans;

/// The store buffer type backing both multibyte and unibyte VM buffers.
pub(crate) type StoreBuf = StoreBuffer<StoreVal>;

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// Bytes this thread's texts copied whole or moved: search views built
    /// and their gap moves (the scaling probes).
    static COPIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// Count N bytes copied (test builds and the `test-hooks` feature only).
pub(crate) fn count_copied(n: usize) {
    #[cfg(any(test, feature = "test-hooks"))]
    COPIED.with(|c| c.set(c.get() + n));
    #[cfg(not(any(test, feature = "test-hooks")))]
    let _ = n;
}
/// The bytes this thread's texts have copied so far. Only under the
/// `test-hooks` feature, which only test targets enable.
#[cfg(any(test, feature = "test-hooks"))]
pub fn copied_bytes() -> usize {
    COPIED.with(|c| c.get())
}
#[cfg(test)]
thread_local! {
    /// Byte positions this thread's texts converted to characters.
    static CHAR_CONVERSIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// The byte positions this thread's texts have converted so far.
#[cfg(test)]
pub(crate) fn char_conversions() -> usize {
    CHAR_CONVERSIONS.with(std::cell::Cell::get)
}

/// What redisplay owes a text (`Vm::defer_parse`): the bytes inserted
/// and deleted, or an overwrite's that differ, since a frame last
/// fontified a window of it, and that count when a frame last showed it
/// before its parse or fontification.
#[derive(Clone, Default, romacs_snapshot::Snapshot)]
pub(crate) struct Unshown {
    // CELL(Plain)
    edited: std::cell::Cell<usize>,
    // CELL(Plain)
    kept: std::cell::Cell<usize>,
}
impl Unshown {
    fn charge(&self, bytes: usize) {
        self.edited.set(self.edited.get().saturating_add(bytes));
    }
    /// The bytes edited since a frame last fontified a window of the text.
    pub(crate) fn edited(&self) -> usize {
        self.edited.get()
    }
    /// Whether the edits since a frame last fontified the text are LIMIT
    /// bytes at most, some of them since a frame last kept it.
    pub(crate) fn small(&self, limit: i64) -> bool {
        let edited = self.edited.get();
        usize::try_from(limit).is_ok_and(|limit| (1..=limit).contains(&edited)) && edited != self.kept.get()
    }
    /// A frame showed the text before its parse or fontification.
    pub(crate) fn kept(&self) {
        self.kept.set(self.edited.get());
    }
    /// A frame fontifies a window of the text: the next edit counts from here.
    pub(crate) fn fontified(&self) {
        self.edited.set(0);
        self.kept.set(0);
    }
}

/// The text of a buffer and its indirect buffers (GNU's `struct
/// buffer_text`): the characters, their properties and the caches that
/// read them. Each buffer's view of it is a [`Text`].
#[derive(Clone, romacs_snapshot::Snapshot)]
pub struct TextBody {
    store: StoreBuf,
    /// The open edit entry: the revision and the unchanged bounds of the
    /// writes since a command step last took it (typing.rs).
    edits: crate::typing::EditEntry,
    /// Reusable store cursor caching one bounded chunk (`<= 32 KiB`) and a
    /// char/byte/raw position for O(1) sequential scans and bounded random misses.
    #[snapshot(fresh)]
    // CELL(Plain)
    cursor: std::cell::RefCell<romacs_store::ReadCursor>,
    /// GNU keeps a buffer's interval tree once it ever held a property.
    pub(crate) had_intervals: bool,
    /// Whether an uninterned/private-obarray symbol has been stored as a property key.
    pub(crate) has_uninterned_key: bool,
    /// Where `syntax-table` changed since `syntax` last synced.
    syntax_changes: Option<Box<crate::properties::SyntaxChanges>>,
    /// Generation bumped on every text edit or `syntax-table` property change.
    syntax_prop_gen: u64,
    /// Cached `syntax-table`-absent byte span `(gen, start, end)` across syntax scans.
    #[snapshot(fresh)]
    // CELL(Plain)
    syntax_unset_cache: std::cell::Cell<(u64, usize, usize)>,
    /// The tree-sitter parsers of this text (GNU's base buffer
    /// `ts_parser_list'), whose trees every change edits.
    pub(crate) treesit: crate::treesit::Registry,
    /// What redisplay owes this text (`Vm::defer_parse`).
    pub(crate) unshown: Unshown,
    /// The parse-state summaries of this text, which every change edits.
    // CELL(Plain): Parse-state summaries: positions and syntax codes, no Value.
    pub(crate) syntax: std::cell::RefCell<crate::syntax_index::SyntaxIndex>,
    /// The Markdown block index of this text, empty until Markdown is asked
    /// of it (`crate::markdown::Index`), which every change edits.
    // CELL(Plain)
    pub(crate) markdown: std::cell::RefCell<crate::markdown::Index>,
    /// The spell checking of this text (`crate::spell`), off until a
    /// language is set, which every change edits. A copy keeps the
    /// languages and checks anew (`SpellText::copied`).
    // CELL(Plain)
    pub(crate) spell: std::cell::RefCell<crate::spell::SpellText>,
}

impl TextBody {
    fn from_store(store: StoreBuf) -> Self {
        let had_intervals = !store.props_is_empty();
        Self {
            store,
            edits: Default::default(),
            cursor: std::cell::RefCell::new(romacs_store::ReadCursor::default()),
            had_intervals,
            has_uninterned_key: false,
            syntax_changes: None,
            syntax_prop_gen: 1,
            syntax_unset_cache: std::cell::Cell::new((0, 0, 0)),
            treesit: Default::default(),
            unshown: Default::default(),
            syntax: Default::default(),
            markdown: std::cell::RefCell::new(crate::markdown::Index::default()),
            spell: std::cell::RefCell::default(),
        }
    }
    fn empty() -> Self {
        Self::from_store(StoreBuf::new(&Piece::default(), true))
    }
    /// The underlying store text.
    #[inline]
    pub(crate) fn store_text(&self) -> &romacs_store::Text {
        self.store.text()
    }
    /// The underlying store buffer.
    #[inline]
    pub(crate) fn store(&self) -> &StoreBuf {
        &self.store
    }
    /// Mutable access to the underlying store buffer.
    #[inline]
    pub(crate) fn store_mut(&mut self) -> &mut StoreBuf {
        &mut self.store
    }
    /// Whether this buffer ever had a text property interval.
    #[inline]
    pub(crate) fn has_intervals(&self) -> bool {
        self.had_intervals || !self.store.props_is_empty()
    }
    /// Whether any `syntax-table` property changed since `sync_syntax_properties`.
    #[inline]
    pub(crate) fn has_syntax_changes(&self) -> bool {
        self.syntax_changes.is_some()
    }
    #[cfg(test)]
    pub(crate) fn take_syntax_changes(&mut self) -> crate::properties::SyntaxChanges {
        self.syntax_changes.take().map(|c| *c).unwrap_or_default()
    }
    /// Current `syntax-table` generation and shared absent-span cache.
    #[inline]
    pub(crate) fn syntax_unset_cache(&self) -> (&std::cell::Cell<(u64, usize, usize)>, u64) {
        (&self.syntax_unset_cache, self.syntax_prop_gen)
    }
    #[inline]
    fn bump_syntax_gen(&mut self) {
        self.syntax_prop_gen = self.syntax_prop_gen.wrapping_add(1).max(1);
    }
    /// Note byte sub-runs of RANGE whose `syntax-table` value satisfies CHANGED.
    fn note_syntax_runs(&mut self, range: Range<usize>, changed: impl Fn(Option<&StoreVal>) -> bool) {
        self.bump_syntax_gen();
        let syn_k = store_key(crate::properties::Key::SYNTAX_TABLE);
        if !self.store.has_prop_key(syn_k) {
            if changed(None) && !range.is_empty() {
                crate::properties::SyntaxChanges::note(&mut self.syntax_changes, range);
            }
            return;
        }
        for (r, set) in self.store.prop_runs(range) {
            if changed(set.get(syn_k).map(|p| &p.value)) {
                crate::properties::SyntaxChanges::note(&mut self.syntax_changes, r);
            }
        }
    }
    /// Put PAIRS over RANGE, tracking `had_intervals`, `has_uninterned_key`, and `syntax_changes`.
    pub(crate) fn prop_put(
        &mut self,
        range: Range<usize>,
        pairs: &[(romacs_store::Key, StoreVal, Typed)],
        uninterned: bool,
    ) -> bool {
        if range.is_empty() || pairs.is_empty() {
            return false;
        }
        self.had_intervals = true;
        self.has_uninterned_key |= uninterned;
        let syn_k = store_key(crate::properties::Key::SYNTAX_TABLE);
        if let Some((_, val, _)) = pairs.iter().rev().find(|(k, _, _)| *k == syn_k) {
            self.note_syntax_runs(range.clone(), |had| had != Some(val));
        }
        self.store.put_props(range, pairs)
    }
    /// Remove store KEYS over RANGE.
    pub(crate) fn prop_remove(&mut self, range: Range<usize>, keys: &[romacs_store::Key]) -> bool {
        if range.is_empty() || keys.is_empty() {
            return false;
        }
        if keys.contains(&store_key(crate::properties::Key::SYNTAX_TABLE)) {
            self.note_syntax_runs(range.clone(), |had| had.is_some());
        }
        self.store.remove_props(range, keys)
    }
    /// Replace RANGE with a uniform property SET.
    pub(crate) fn prop_set(&mut self, range: Range<usize>, set: PropSet<StoreVal>, uninterned: bool) -> bool {
        if range.is_empty() {
            return false;
        }
        self.had_intervals = true;
        self.has_uninterned_key |= uninterned;
        let syn_k = store_key(crate::properties::Key::SYNTAX_TABLE);
        let new_syn = set.get(syn_k).map(|p| &p.value);
        if new_syn.is_some() || self.store.has_prop_key(syn_k) {
            self.note_syntax_runs(range.clone(), |had| had != new_syn);
        }
        self.store.set_prop_set(range, set)
    }
    /// Splice pre-built property RUNS onto RANGE.
    pub(crate) fn prop_splice(&mut self, range: Range<usize>, runs: Runs<PropSet<StoreVal>>, uninterned: bool) {
        if range.is_empty() {
            return;
        }
        let syn_k = store_key(crate::properties::Key::SYNTAX_TABLE);
        let has_new = (runs.summary_mask() & romacs_store::props::key_bit(syn_k)) != 0;
        let has_old = self.store.has_prop_key(syn_k);
        if has_new || has_old {
            self.bump_syntax_gen();
            crate::properties::SyntaxChanges::note(&mut self.syntax_changes, range.clone());
        }
        self.had_intervals |= runs.summary_mask() != 0;
        self.has_uninterned_key |= uninterned;
        self.store.splice_props(range, runs);
    }
    /// Clear all properties on the buffer.
    pub(crate) fn prop_reset(&mut self) {
        let syn_k = store_key(crate::properties::Key::SYNTAX_TABLE);
        if self.store.has_prop_key(syn_k) {
            self.bump_syntax_gen();
            self.syntax_changes = Some(Box::new(crate::properties::SyntaxChanges {
                all: true,
                ..crate::properties::SyntaxChanges::default()
            }));
        }
        self.store.reset_props();
    }
    /// Merge inherited sticky pairs under any own properties already on RANGE.
    pub(crate) fn prop_inherit(&mut self, range: Range<usize>, inherited: &[(crate::properties::Key, StoreVal)], uninterned: bool) {
        if range.is_empty() || inherited.is_empty() { return; }
        self.prop_merge(range, inherited, uninterned, false);
    }
    /// Apply category default pairs on RANGE without overriding own keys already present.
    pub(crate) fn prop_merge_defaults(&mut self, range: Range<usize>, defaults: &[(crate::properties::Key, StoreVal)], uninterned: bool) -> bool {
        if range.is_empty() || defaults.is_empty() { return false; }
        self.prop_merge(range, defaults, uninterned, true)
    }
    fn prop_merge(&mut self, range: Range<usize>, pairs: &[(crate::properties::Key, StoreVal)], uninterned: bool, own_wins: bool) -> bool {
        self.had_intervals = true;
        self.has_uninterned_key |= uninterned;
        if pairs.iter().any(|(k, _)| *k == crate::properties::Key::SYNTAX_TABLE) {
            self.bump_syntax_gen();
            crate::properties::SyntaxChanges::note(&mut self.syntax_changes, range.clone());
        }
        crate::store_val::merge_sticky_props(&mut self.store, range, pairs, own_wins)
    }
    /// Borrow the reusable store cursor (for tight sequential scans like skip-chars).
    #[inline]
    pub(crate) fn cursor_mut(&self) -> std::cell::RefMut<'_, romacs_store::ReadCursor> {
        self.cursor.borrow_mut()
    }
    fn apply_store_replace(
        &mut self,
        r: Range<usize>,
        piece: Piece,
        before_markers: bool,
    ) -> Result<Vec<romacs_store::overlays::OverlayId>> {
        let emptied = apply_store_replace(&mut self.store, r, piece, before_markers)?;
        self.cursor.get_mut().reset();
        self.bump_syntax_gen();
        Ok(emptied)
    }
    fn apply_store_rewrite(&mut self, r: Range<usize>, piece: Piece) -> Result<()> {
        apply_store_rewrite(&mut self.store, r, piece, true)?;
        self.cursor.get_mut().reset();
        self.bump_syntax_gen();
        Ok(())
    }
    fn apply_store_overwrite(&mut self, r: Range<usize>, piece: Piece) -> Result<()> {
        apply_store_overwrite(&mut self.store, r, piece)?;
        self.cursor.get_mut().reset();
        self.bump_syntax_gen();
        Ok(())
    }
}

fn empty_props() -> Arc<[(usize, PropSet<StoreVal>)]> {
    static EMPTY: std::sync::OnceLock<Arc<[(usize, PropSet<StoreVal>)]>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

/// Apply a delete+insert edit to any store buffer (shared by multibyte and unibyte buffers).
pub(crate) fn apply_store_replace(
    store: &mut StoreBuf,
    r: Range<usize>,
    piece: Piece,
    before_markers: bool,
) -> Result<Vec<romacs_store::overlays::OverlayId>> {
    let len = store.text().len_bytes();
    let after = len
        .checked_sub(r.len())
        .and_then(|n| n.checked_add(piece.len()))
        .ok_or("buffer too large")?;
    if after > romacs_store::buffer::MAX_LEN {
        return Err("buffer too large".into());
    }
    let mut place = Place::whole(len);
    let mut emptied = Vec::new();
    if !r.is_empty() {
        let delta = store
            .apply(Op::Delete { range: r.clone(), keep: false }, &mut place)
            .map_err(|_| "index out of range")?;
        emptied = delta.emptied;
    }
    if !piece.is_empty() {
        store
            .apply(
                Op::Insert(Insert {
                    at: r.start,
                    piece,
                    props: empty_props(),
                    before_markers,
                    moves_point: false,
                }),
                &mut place,
            )
            .map_err(|e| match e {
                romacs_store::Error::TooLong(_) => "buffer too large".to_owned(),
                _ => "index out of range".to_owned(),
            })?;
    }
    Ok(emptied)
}

/// Coordinate-only rewrite (GNU `replace_range_2` for casing / byte-width
/// changes): insert PIECE at `r.end` before all markers, then delete `r` so
/// markers at `r.start` stay and markers at `r.end` follow PIECE. With
/// STRETCH_PROPS, stretches `r.start`'s properties over PIECE. Never reports
/// overlay evaporation candidates.
pub(crate) fn apply_store_rewrite(
    store: &mut StoreBuf,
    r: Range<usize>,
    piece: Piece,
    stretch_props: bool,
) -> Result<()> {
    let len = store.text().len_bytes();
    let piece_len = piece.len();
    let after = len
        .checked_sub(r.len())
        .and_then(|n| n.checked_add(piece_len))
        .ok_or("buffer too large")?;
    if after > romacs_store::buffer::MAX_LEN {
        return Err("buffer too large".into());
    }
    let kept = if stretch_props && !r.is_empty() && piece_len > 0 {
        store.props_at(r.start)
    } else {
        PropSet::default()
    };
    let mut place = Place::whole(len);
    if piece_len > 0 {
        store
            .apply(
                Op::Insert(Insert {
                    at: r.end,
                    piece,
                    props: empty_props(),
                    before_markers: true,
                    moves_point: false,
                }),
                &mut place,
            )
            .map_err(|e| match e {
                romacs_store::Error::TooLong(_) => "buffer too large".to_owned(),
                _ => "index out of range".to_owned(),
            })?;
    }
    let start = r.start;
    if !r.is_empty() {
        let _ = store
            .apply(Op::Delete { range: r, keep: false }, &mut place)
            .map_err(|_| "index out of range")?;
    }
    if !kept.is_empty() {
        store.set_prop_set(start..start + piece_len, kept);
    }
    Ok(())
}

/// Overwrite R in place with a same-byte-length PIECE without moving markers or overlays.
pub(crate) fn apply_store_overwrite(store: &mut StoreBuf, r: Range<usize>, piece: Piece) -> Result<()> {
    let mut place = Place::whole(store.text().len_bytes());
    store
        .apply(Op::Overwrite { range: r, piece }, &mut place)
        .map_err(|_| "index out of range".to_owned())?;
    Ok(())
}

/// Place or detach a marker in STORE directly (unlogged, like `park`/`unpark`).
pub(crate) fn apply_store_marker(
    store: &mut StoreBuf,
    id: romacs_store::AnchorId,
    at: Option<(usize, romacs_store::Bias)>,
) -> Result<()> {
    store
        .set_marker(id, at)
        .map_err(|_| "position out of range".to_owned())
}

/// Apply an overlay edit to STORE; returns any overlay IDs evaporated by it.
pub(crate) fn apply_store_overlay(
    store: &mut StoreBuf,
    id: romacs_store::overlays::OverlayId,
    edit: romacs_store::OverlayEdit,
) -> Result<Vec<romacs_store::overlays::OverlayId>> {
    let mut place = Place::whole(store.text().len_bytes());
    let delta = store
        .apply(Op::Overlay { id, edit }, &mut place)
        .map_err(|_| "position out of range".to_owned())?;
    Ok(delta.evaporated)
}

/// The lead byte of the placeholder for a non-Unicode internal character
/// (raw byte `C0/C1` -> `C2/C3`, lone surrogate `ED` -> `EE`, `>U+10FFFF` `F4..F7` -> `F0..F3`).
#[inline]
fn placeholder_lead(lead: u8) -> u8 {
    match lead {
        0xc0 | 0xc1 => lead + 2,
        0xed => 0xee,
        _ => lead - 4,
    }
}

/// Stand-ins of a placeholder's width (2, 3 or 4 bytes) for a reader that
/// takes text as Unicode: letters, strong left-to-right as GNU's bidi
/// classes count what placeholders stand for, never punctuation or space.
pub(crate) const LETTER_STAND_INS: [&str; 3] = ["\u{aa}", "\u{3042}", "\u{10000}"];
/// Stand-ins of a placeholder's width whose columns are the character's:
/// a raw byte's `\NNN', four like a C1 control; one for the others.
pub(crate) const COLUMN_STAND_INS: [&str; 3] = ["\u{80}", "\u{20ac}", "\u{10000}"];

/// Format a `romacs_store::internal::Unheld` error at 1-based Lisp position AT.
pub(crate) fn unheld_message(unheld: romacs_store::internal::Unheld, at: usize) -> String {
    match unheld {
        romacs_store::internal::Unheld::FiveByte { code, chars } => format!(
            "Cannot insert character #x{code:x} at position {}: buffers do not hold five-byte characters yet",
            at + chars
        ),
        romacs_store::internal::Unheld::Malformed => "invalid Unicode text".into(),
    }
}

/// The error a write of GNU-internal BYTES at Lisp position AT signals,
/// found before anything is written or recorded.
pub(crate) fn check_held(bytes: &[u8], at: usize) -> Result<()> {
    Piece::internal(bytes)
        .map(drop)
        .map_err(|unheld| unheld_message(unheld, at))
}

/// Convert GNU-internal bytes into a same-length valid UTF-8 placeholder
/// string plus the sorted byte offsets of every non-Unicode character.
fn internal_to_placeholders(bytes: &[u8]) -> (String, Vec<u32>) {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return (s.to_owned(), Vec::new());
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut raw = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let Some((code, width)) = crate::lstring::decode_char(rest) else {
            break;
        };
        if char::from_u32(code).is_some() {
            out.extend_from_slice(&rest[..width]);
        } else {
            raw.push(out.len() as u32);
            out.push(placeholder_lead(rest[0]));
            out.extend_from_slice(&rest[1..width]);
        }
        rest = &rest[width..];
    }
    let text = String::from_utf8(out).unwrap_or_default();
    (text, raw)
}

/// Convert GNU-internal bytes into valid UTF-8, substituting non-Unicode
/// characters with same-width stand-ins from STAND_INS.
fn internal_with_stand_ins(bytes: &[u8], stand_ins: &[&str; 3]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        let Some((code, width)) = crate::lstring::decode_char(rest) else {
            break;
        };
        if let Some(ch) = char::from_u32(code) {
            out.push(ch);
        } else {
            out.push_str(stand_ins[width - 2]);
        }
        rest = &rest[width..];
    }
    out
}

/// Newline scans of text read where it lies, a slice or a buffer's store:
/// a newline byte is never part of another character.
pub(crate) trait Newlines {
    /// The first newline in FROM..TO.
    fn next_newline(&self, from: usize, to: usize) -> Option<usize>;
    /// The last newline in TO..FROM.
    fn previous_newline(&self, from: usize, to: usize) -> Option<usize>;
    /// Up to COUNT newlines of FROM..TO, from FROM on (GNU `find_newline`).
    fn newlines_after(&self, from: usize, to: usize, count: usize) -> Found;
    /// Up to COUNT newlines of TO..FROM, from FROM back.
    fn newlines_before(&self, from: usize, to: usize, count: usize) -> Found;
}

/// A search for newlines: how many it found and where the last of them is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) count: usize,
    pub(crate) last: Option<usize>,
}

/// N lines of motion, either way, as the newlines to find.
pub(crate) fn newline_count(n: i64) -> usize {
    usize::try_from(n.unsigned_abs()).unwrap_or(usize::MAX)
}

impl Found {
    /// How many it found, as lines.
    pub(crate) fn lines(self) -> i64 {
        i64::try_from(self.count).unwrap_or(i64::MAX)
    }
    fn forward(self, bytes: &[u8], base: usize, count: usize) -> Self {
        let (mut found, mut at) = (self, base);
        for block in bytes.chunks(NEWLINE_BLOCK) {
            let wanted = count - found.count;
            if wanted == 0 { break; }
            let (here, last) = if wanted <= FEW_NEWLINES {
                match few(memchr::memchr_iter(b'\n', block), wanted) {
                    Ok(i) => return Found { count, last: Some(at + i) },
                    Err(seen) => seen,
                }
            } else {
                (newlines_in(block), None)
            };
            if here >= wanted {
                let i = memchr::memchr_iter(b'\n', block).nth(wanted - 1).unwrap_or(0);
                return Found { count, last: Some(at + i) };
            }
            if here > 0 {
                found = Found {
                    count: found.count + here,
                    last: last.or_else(|| memchr::memrchr(b'\n', block)).map(|i| at + i),
                };
            }
            at += block.len();
        }
        found
    }
    fn backward(self, bytes: &[u8], base: usize, count: usize) -> Self {
        let (mut found, mut end) = (self, base + bytes.len());
        for block in bytes.rchunks(NEWLINE_BLOCK) {
            let wanted = count - found.count;
            if wanted == 0 { break; }
            let at = end - block.len();
            let (here, last) = if wanted <= FEW_NEWLINES {
                match few(memchr::memrchr_iter(b'\n', block), wanted) {
                    Ok(i) => return Found { count, last: Some(at + i) },
                    Err(seen) => seen,
                }
            } else {
                (newlines_in(block), None)
            };
            if here >= wanted {
                let i = memchr::memrchr_iter(b'\n', block).nth(wanted - 1).unwrap_or(0);
                return Found { count, last: Some(at + i) };
            }
            if here > 0 {
                found = Found {
                    count: found.count + here,
                    last: last.or_else(|| memchr::memchr(b'\n', block)).map(|i| at + i),
                };
            }
            end = at;
        }
        found
    }
}

const NEWLINE_BLOCK: usize = 1024;
const FEW_NEWLINES: usize = 8;

fn few(newlines: impl Iterator<Item = usize>, wanted: usize) -> std::result::Result<usize, (usize, Option<usize>)> {
    let (mut seen, mut last) = (0, None);
    for i in newlines {
        seen += 1;
        if seen == wanted { return Ok(i); }
        last = Some(i);
    }
    Err((seen, last))
}

fn newlines_in(bytes: &[u8]) -> usize {
    memchr::memchr_iter(b'\n', bytes).count()
}

impl Newlines for [u8] {
    fn next_newline(&self, from: usize, to: usize) -> Option<usize> {
        memchr::memchr(b'\n', &self[from..to]).map(|i| from + i)
    }
    fn previous_newline(&self, from: usize, to: usize) -> Option<usize> {
        memchr::memrchr(b'\n', &self[to..from]).map(|i| to + i)
    }
    fn newlines_after(&self, from: usize, to: usize, count: usize) -> Found {
        Found::default().forward(&self[from..to], from, count)
    }
    fn newlines_before(&self, from: usize, to: usize, count: usize) -> Found {
        Found::default().backward(&self[to..from], to, count)
    }
}
impl Newlines for Vec<u8> {
    fn next_newline(&self, from: usize, to: usize) -> Option<usize> {
        self.as_slice().next_newline(from, to)
    }
    fn previous_newline(&self, from: usize, to: usize) -> Option<usize> {
        self.as_slice().previous_newline(from, to)
    }
    fn newlines_after(&self, from: usize, to: usize, count: usize) -> Found {
        self.as_slice().newlines_after(from, to, count)
    }
    fn newlines_before(&self, from: usize, to: usize, count: usize) -> Found {
        self.as_slice().newlines_before(from, to, count)
    }
}
impl Newlines for romacs_store::Text {
    fn next_newline(&self, from: usize, to: usize) -> Option<usize> {
        self.newline_after(from, to)
    }
    fn previous_newline(&self, from: usize, to: usize) -> Option<usize> {
        self.newline_before(from, to)
    }
    fn newlines_after(&self, from: usize, to: usize, count: usize) -> Found {
        let len = self.len_bytes();
        let to = to.min(len);
        if count == 0 || from >= to {
            return Found::default();
        }
        if count <= 4 {
            return scan_newlines_forward_small(self, from, to, count);
        }
        let l0 = self.line_of_byte(from);
        let l1 = self.line_of_byte(to);
        let taken = (l1 - l0).min(count);
        if taken == 0 {
            return Found::default();
        }
        Found {
            count: taken,
            last: Some(self.byte_of_line(l0 + taken) - 1),
        }
    }
    fn newlines_before(&self, from: usize, to: usize, count: usize) -> Found {
        let from = from.min(self.len_bytes());
        if count == 0 || from <= to {
            return Found::default();
        }
        if count <= 4 {
            return scan_newlines_backward_small(self, from, to, count);
        }
        let l0 = self.line_of_byte(to);
        let l1 = self.line_of_byte(from);
        let taken = (l1 - l0).min(count);
        if taken == 0 {
            return Found::default();
        }
        Found {
            count: taken,
            last: Some(self.byte_of_line(l1 - taken + 1) - 1),
        }
    }
}

fn scan_newlines_forward_small(
    text: &romacs_store::Text,
    mut pos: usize,
    to: usize,
    count: usize,
) -> Found {
    let mut found = Found::default();
    while found.count < count {
        let Some(nl) = text.newline_after(pos, to) else {
            break;
        };
        found.count += 1;
        found.last = Some(nl);
        pos = nl + 1;
    }
    found
}

fn scan_newlines_backward_small(
    text: &romacs_store::Text,
    mut pos: usize,
    to: usize,
    count: usize,
) -> Found {
    let mut found = Found::default();
    while found.count < count {
        let Some(nl) = text.newline_before(pos, to) else {
            break;
        };
        found.count += 1;
        found.last = Some(nl);
        pos = nl;
    }
    found
}
impl Newlines for TextBody {
    fn next_newline(&self, from: usize, to: usize) -> Option<usize> {
        self.store.text().next_newline(from, to)
    }
    fn previous_newline(&self, from: usize, to: usize) -> Option<usize> {
        self.store.text().previous_newline(from, to)
    }
    fn newlines_after(&self, from: usize, to: usize, count: usize) -> Found {
        self.store.text().newlines_after(from, to, count)
    }
    fn newlines_before(&self, from: usize, to: usize, count: usize) -> Found {
        self.store.text().newlines_before(from, to, count)
    }
}

/// The byte where the character before END starts, for BYTES that lie at
/// BASE, begin on a character and hold the byte before END.
#[inline]
pub(crate) fn char_start_in(bytes: &[u8], base: usize, end: usize) -> usize {
    let mut i = end - 1 - base;
    while i > 0 && bytes[i] & 0xc0 == 0x80 {
        i -= 1;
    }
    base + i
}

/// Borrow the contiguous GNU-internal bytes from AT to the end of its chunk;
/// for a multibyte raw chunk, returns the leading ASCII prefix (empty on a raw byte).
pub(crate) fn store_chunk_from(text: &romacs_store::Text, at: usize) -> &[u8] {
    if at >= text.len_bytes() { return &[]; }
    let mut cur = text.cursor();
    if let Some((b, start)) = cur.internal_bytes_at(at) { return b.get(at - start..).unwrap_or(&[]); }
    let Some((Slice::Raw(b), _)) = cur.chunks_in(at..text.len_bytes()).next() else { return &[]; };
    &b[..b.iter().take_while(|&&c| c < 0x80).count()]
}

/// Borrow the contiguous GNU-internal bytes of the chunk holding the byte
/// before END, up to END, and its GNU start byte.
pub(crate) fn store_chunk_before(text: &romacs_store::Text, end: usize) -> (&[u8], usize) {
    if end == 0 || end > text.len_bytes() { return (&[], end); }
    let mut cur = text.cursor();
    if let Some((b, start)) = cur.internal_bytes_at(end - 1) { return (&b[..end - start], start); }
    let Some((_, start)) = cur.slice_at(end - 1) else { return (&[], end); };
    let Some((Slice::Raw(b), _)) = cur.chunks_in(start..end).next() else { return (&[], end); };
    let ascii = b.iter().rev().take_while(|&&c| c < 0x80).count();
    (&b[b.len() - ascii..], end - ascii)
}

/// A text as it stood, for a thread of its own: O(1) persistent store snapshot.
#[derive(Clone)]
pub(crate) struct FrozenText(romacs_store::Text);

impl FrozenText {
    /// Underlying store text.
    pub(crate) fn store_text(&self) -> &romacs_store::Text {
        &self.0
    }
}

impl crate::treesit::Chunks for FrozenText {
    fn store_text(&self) -> &romacs_store::Text {
        &self.0
    }
}
impl crate::treesit::Chunks for TextBody {
    fn store_text(&self) -> &romacs_store::Text {
        self.store.text()
    }
}

/// copy_text from unibyte to multibyte (insert_from_string, raw-text
/// decoding): every byte above 127 becomes a raw-byte character.
pub(crate) fn octets_to_multibyte(octets: &[u8]) -> Vec<u8> {
    if octets.is_ascii() { return octets.to_vec(); }
    let mut out = Vec::with_capacity(octets.len());
    append_multibyte_octets(&mut out, octets);
    out
}

/// Append unibyte octets in GNU multibyte storage. The two forms of a
/// raw byte have lead bytes C0 and C1, and its low six bits follow.
pub(crate) fn append_multibyte_octets(out: &mut Vec<u8>, octets: &[u8]) {
    let start = out.len();
    out.resize(start + octets.len() * 2, 0);
    let mut pos = start;
    for &byte in octets {
        if byte < 128 {
            out[pos] = byte;
            pos += 1;
        } else {
            out[pos] = 0xc0 | ((byte >> 6) & 1);
            out[pos + 1] = 0x80 | (byte & 0x3f);
            pos += 2;
        }
    }
    out.truncate(pos);
}

/// Unibyte OCTETS as multibyte text: valid UTF-8 sequences of scalars
/// stay, any other byte above 127 becomes a raw-byte character (a file
/// name's bytes, as utf-8 decodes them). Returns the internal bytes and
/// the octet indices that grew a byte.
pub(crate) fn octets_as_multibyte(octets: &[u8]) -> (Vec<u8>, Vec<usize>) {
    as_multibyte(octets, |code| char::from_u32(code).is_some())
}

/// GNU str_as_multibyte over unibyte OCTETS (string-as-multibyte,
/// set-buffer-multibyte): the internal form of a character a buffer holds
/// stays, a lone surrogate's and a code's below #x200000 too; any other
/// byte above 127 becomes a raw-byte character.
pub(crate) fn internal_as_multibyte(octets: &[u8]) -> (Vec<u8>, Vec<usize>) {
    as_multibyte(octets, |code| code <= 0x1f_ffff)
}

fn as_multibyte(octets: &[u8], kept: impl Fn(u32) -> bool) -> (Vec<u8>, Vec<usize>) {
    let mut out = Vec::with_capacity(octets.len());
    let mut grown = Vec::new();
    let mut at = 0;
    while at < octets.len() {
        let tail = &octets[at..];
        match crate::lstring::decode_char(tail) {
            Some((code, width)) if tail[0] < 0x80 || (tail[0] >= 0xc2 && kept(code)) => {
                out.extend_from_slice(&tail[..width]);
                at += width;
            }
            _ => {
                if tail[0] >= 0x80 {
                    grown.push(at);
                    let mut encoded = [0; 5];
                    let n = crate::lstring::char_string(crate::lstring::BYTE8_OFFSET + u32::from(tail[0]), &mut encoded);
                    out.extend_from_slice(&encoded[..n]);
                } else {
                    out.push(tail[0]);
                }
                at += 1;
            }
        }
    }
    (out, grown)
}

/// Collect multibyte store text as unibyte octets plus the GNU offsets of
/// every raw-byte character shrunk from 2 bytes to 1.
fn collect_unibyte_bytes(text: &romacs_store::Text) -> (Vec<u8>, Vec<usize>) {
    let len = text.len_bytes();
    let mut bytes = Vec::with_capacity(len);
    let mut raw_bytes = Vec::new();
    if let Ok(chunks) = text.chunks(0..len) {
        for (slice, base) in chunks {
            match slice {
                Slice::Utf8(s) => bytes.extend_from_slice(s.as_bytes()),
                Slice::Raw(b) => {
                    let mut gnu = base;
                    for &byte in b {
                        bytes.push(byte);
                        if byte >= 0x80 {
                            raw_bytes.push(gnu);
                            gnu += 2;
                        } else {
                            gnu += 1;
                        }
                    }
                }
                Slice::Verbatim(b) => {
                    let mut off = 0;
                    while off < b.len() {
                        let lead = b[off];
                        if matches!(lead, 0xc0 | 0xc1) && off + 1 < b.len() {
                            bytes.push(0x80 | ((lead & 1) << 6) | (b[off + 1] & 0x3f));
                            raw_bytes.push(base + off);
                            off += 2;
                        } else {
                            bytes.push(lead);
                            off += 1;
                        }
                    }
                }
            }
        }
    }
    (bytes, raw_bytes)
}

/// One buffer's view of its text: the shared [`TextBody`], and this
/// buffer's own point, narrowing, syntax and category tables and identity.
#[derive(Clone, romacs_snapshot::Snapshot)]
pub struct Text {
    // CELL(Held): Text shared by indirect buffers (`treesit` holds Lisp Values; properties live in `StorePool`).
    // methods.
    pub(crate) body: Shared<TextBody>,
    restriction: Range<ByteOffset>,
    pub(crate) state: crate::bytes::BufferState,
    pub(crate) point: ByteOffset,
    pub(crate) syntax_table: Value,
    /// The buffer's category table; nil means the standard one (category.c).
    pub(crate) category_table: Value,
    /// GNU's `ts_linecol_begv/point/zv' caches; tracking once BEGV's is
    /// set (treesit.c).
    pub(crate) ts_linecols: [crate::treesit::Linecol; 3],
}
impl std::ops::Deref for Text {
    type Target = TextBody;
    #[inline]
    fn deref(&self) -> &TextBody {
        &self.body
    }
}
impl Text {
    /// Mutable fast path for `point_reads::move_multibyte`.
    #[inline]
    pub(crate) fn step_chars_mut(&mut self, from: ByteOffset, n: i64) -> Option<ByteOffset> {
        self.body.step_chars_mut(from, n)
    }
}
impl std::ops::DerefMut for Text {
    #[inline]
    fn deref_mut(&mut self) -> &mut TextBody {
        &mut self.body
    }
}

impl Text {
    pub fn new(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() { return Ok(Self::empty()); }
        let piece = Piece::internal(bytes).map_err(|unheld| unheld_message(unheld, 1))?;
        Ok(Self::from_piece(piece))
    }
    /// A new multibyte text from a store PIECE.
    pub(crate) fn from_piece(piece: Piece) -> Self {
        Self::of(TextBody::from_store(StoreBuffer::new(&piece, true)))
    }
    /// An empty text, a new buffer's.
    pub(crate) fn empty() -> Self {
        Self::of(TextBody::empty())
    }
    fn of(body: TextBody) -> Self {
        let len = body.len_bytes();
        Self {
            body: Shared::new(body),
            restriction: ByteOffset(0)..ByteOffset(len),
            state: Default::default(),
            point: ByteOffset(0),
            syntax_table: Value::NIL,
            category_table: Value::NIL,
            ts_linecols: [crate::treesit::EMPTY_LINECOL; 3],
        }
    }
    /// This view emptied, as a killed buffer's is: its text and all that
    /// reads it dropped, in place when no other buffer shares the body
    /// (an indirect relative keeps the shared one); STATE kept.
    pub(crate) fn clear(&mut self) {
        if self.body.is_unique() { *self.body = TextBody::empty(); } else { self.body = Shared::new(TextBody::empty()); }
        self.restriction = ByteOffset(0)..ByteOffset(0);
        self.point = ByteOffset(0);
        self.syntax_table = Value::NIL;
        self.category_table = Value::NIL;
        self.ts_linecols = [crate::treesit::EMPTY_LINECOL; 3];
    }
    /// A view of this text for a new indirect buffer: the same body and
    /// modification counts, with this view's point and narrowing and its own identity.
    pub(crate) fn share(&self) -> Self {
        let mut state = crate::bytes::BufferState::default();
        state.modification = self.state.modification.share();
        Self {
            body: self.body.share(),
            restriction: self.restriction.clone(),
            state,
            point: self.point,
            syntax_table: Value::NIL,
            category_table: Value::NIL,
            ts_linecols: [crate::treesit::EMPTY_LINECOL; 3],
        }
    }
    /// Whether byte AT is a newline.
    pub(crate) fn newline_at(&self, at: usize) -> bool {
        self.body().newline_at(at)
    }
    pub(crate) fn body(&self) -> &TextBody {
        &self.body
    }
    /// The body's open edit entry, which a command step takes (typing.rs).
    pub(crate) fn edit_entry(&mut self) -> &mut crate::typing::EditEntry {
        &mut self.body.edits
    }
    /// Whether THIS and OTHER are views of one body.
    #[cfg(test)]
    pub(crate) fn shares_body(&self, other: &Self) -> bool {
        self.body.same(&other.body)
    }
    /// The unibyte storage of this text (set-buffer-multibyte nil): each
    /// raw-byte character becomes its byte, so positions after one move
    /// back (`raw_byte_offsets`); the caller moves the anchors.
    pub(crate) fn binary(&self) -> crate::bytes::ByteBuffer {
        let (bytes, raw_bytes) = collect_unibyte_bytes(self.store.text());
        let map = |at: ByteOffset| ByteOffset(at.0 - raw_bytes.partition_point(|&p| p < at.0));
        let mut out = crate::bytes::ByteBuffer::from_bytes(
            self.state.clone(),
            Default::default(),
            &bytes,
        );
        if !self.store.props_is_empty() {
            let mut runs: Vec<(usize, PropSet<StoreVal>)> = Vec::new();
            let mut cursor = 0usize;
            for (r, set) in self.store.prop_runs(0..self.len_bytes()) {
                if set.is_empty() {
                    continue;
                }
                let mut at = r.start;
                while at < r.end {
                    let width = self.char_width_at(at);
                    let dst = map(ByteOffset(at)).0;
                    if dst > cursor {
                        runs.push((dst - cursor, PropSet::default()));
                    }
                    runs.push((1, set.clone()));
                    cursor = dst + 1;
                    at += width;
                }
            }
            if cursor < bytes.len() {
                runs.push((bytes.len() - cursor, PropSet::default()));
            }
            out.store_mut().splice_props(0..bytes.len(), Runs::from_runs(runs));
        }
        out.syntax_table = self.syntax_table;
        out.category_table = self.category_table;
        out.point = map(self.point);
        out.restriction = map(self.restriction.start)..map(self.restriction.end);
        out.had_intervals = self.has_intervals();
        out.has_uninterned_key = self.has_uninterned_key;
        out
    }
    /// The multibyte text of unibyte B (set-buffer-multibyte t): valid
    /// UTF-8 stays, other bytes become raw-byte characters, two bytes
    /// each, so positions after one move forward. Returns the text and
    /// the octet indices that grew, for the caller's anchors.
    pub(crate) fn decode_binary(b: &crate::bytes::ByteBuffer) -> Result<(Self, Vec<usize>)> {
        let octets = b.all_bytes();
        let (internal, grown) = internal_as_multibyte(&octets);
        let map = |at: ByteOffset| ByteOffset(at.0 + grown.partition_point(|&g| g < at.0));
        let mut text = Self::new(&internal)?;
        let len = text.len_bytes();
        // Point and the narrowing inside a character move past it, as
        // GNU's advance_to_char_boundary does.
        let past = |at: ByteOffset| {
            ByteOffset((map(at).0..=len).find(|&i| text.store_text().is_boundary(i)).unwrap_or(len))
        };
        let (point, restriction) = (past(b.point), past(b.restriction.start)..past(b.restriction.end));
        if !b.store().props_is_empty() {
            let mut runs: Vec<(usize, PropSet<StoreVal>)> = Vec::new();
            let mut cursor = 0usize;
            for (r, set) in b.store().prop_runs(0..b.len_bytes()) {
                if set.is_empty() {
                    continue;
                }
                for p in r {
                    let dst = map(ByteOffset(p));
                    text.boundary(dst)?;
                    if dst.0 < len {
                        let width = text.char_width_at(dst.0);
                        if dst.0 > cursor {
                            runs.push((dst.0 - cursor, PropSet::default()));
                        }
                        runs.push((width, set.clone()));
                        cursor = dst.0 + width;
                    }
                }
            }
            if cursor < len {
                runs.push((len - cursor, PropSet::default()));
            }
            text.store_mut().splice_props(0..len, Runs::from_runs(runs));
        }
        text.point = point;
        text.state = b.state.clone();
        text.syntax_table = b.syntax_table;
        text.category_table = b.category_table;
        text.restriction = restriction;
        text.had_intervals = b.had_intervals || !b.store().props_is_empty();
        text.has_uninterned_key = b.has_uninterned_key;
        Ok((text, grown))
    }
    /// The byte offsets of raw-byte characters, which `binary` shrinks by one byte each.
    pub(crate) fn raw_byte_offsets(&self) -> Vec<u32> {
        if !self.store.text().has_raw() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let len = self.len_bytes();
        if let Ok(chunks) = self.store.text().chunks(0..len) {
            for (slice, base) in chunks {
                match slice {
                    Slice::Utf8(_) => {}
                    Slice::Raw(b) => {
                        let mut gnu = base;
                        for &byte in b {
                            if byte >= 0x80 {
                                out.push(gnu as u32);
                                gnu += 2;
                            } else {
                                gnu += 1;
                            }
                        }
                    }
                    Slice::Verbatim(b) => {
                        let mut off = 0;
                        while off < b.len() {
                            if matches!(b[off], 0xc0 | 0xc1) && off + 1 < b.len() {
                                out.push((base + off) as u32);
                                off += 2;
                            } else {
                                off += 1;
                            }
                        }
                    }
                }
            }
        }
        out
    }
    pub fn accessible(&self) -> Range<ByteOffset> {
        self.restriction.clone()
    }
    pub fn narrow(&mut self, r: Range<ByteOffset>) -> Result<()> {
        self.validate_range(&r)?;
        self.point = self.point.clamp(r.start, r.end);
        self.restriction = r;
        Ok(())
    }
    pub fn widen(&mut self) {
        self.restriction = ByteOffset(0)..ByteOffset(self.len_bytes());
    }
    /// Set this view's narrowing and point, where another view's edit of
    /// the shared body moved them (`Vm::family_fetch`).
    pub(crate) fn set_view(&mut self, restriction: Range<ByteOffset>, point: ByteOffset) {
        debug_assert!(restriction.start <= point && point <= restriction.end && restriction.end.0 <= self.len_bytes());
        self.restriction = restriction;
        self.point = point;
    }
    #[cfg(test)]
    pub(crate) fn append_utf8(&mut self, s: &str) -> bool {
        self.append_utf8_with_bias(s, false)
    }
    #[inline(never)]
    pub(crate) fn append_utf8_with_bias(&mut self, s: &str, before_markers: bool) -> bool {
        if s.len() > 512 || self.point.0 != self.len_bytes() {
            return false;
        }
        let chars = s.chars().count();
        if chars > 128 {
            return false;
        }
        if s.is_empty() {
            return true;
        }
        let at = self.point.0;
        let linecols = self.ts_linecols_before(at..at);
        if self.body.append_body(s, chars, before_markers).is_err() {
            return false;
        }
        self.point.0 += s.len();
        self.restriction.end.0 += s.len();
        self.state.record_text_change(chars);
        self.ts_record(at..at, s.len(), linecols, s.len());
        true
    }
    pub fn replace(&mut self, r: Range<ByteOffset>, inserted: &[u8]) -> Result<()> {
        self.replace_with_bias(r, inserted, false)
    }
    pub(crate) fn replace_with_bias(&mut self, r: Range<ByteOffset>, inserted: &[u8], before_markers: bool) -> Result<()> {
        self.replace_with_bias_emptied(r, inserted, before_markers).map(drop)
    }
    /// Replace R with INSERTED, returning overlays left zero-sized by any deletion.
    pub(crate) fn replace_with_bias_emptied(
        &mut self,
        r: Range<ByteOffset>,
        inserted: &[u8],
        before_markers: bool,
    ) -> Result<Vec<romacs_store::overlays::OverlayId>> {
        self.validate_range(&r)?;
        let piece = Piece::internal(inserted).map_err(|unheld| self.body.unheld(r.start, unheld))?;
        self.replace_piece_checked(r, piece, before_markers)
    }
    #[cfg(test)]
    pub(crate) fn replace_piece(&mut self, r: Range<ByteOffset>, piece: Piece) -> Result<()> {
        self.replace_piece_with_bias(r, piece, false)
    }
    /// Replace character-boundary range R with a pre-built store PIECE and explicit marker bias.
    pub(crate) fn replace_piece_with_bias(&mut self, r: Range<ByteOffset>, piece: Piece, before_markers: bool) -> Result<()> {
        self.validate_range(&r)?;
        let _ = self.replace_piece_checked(r, piece, before_markers)?;
        Ok(())
    }
    fn replace_piece_checked(
        &mut self,
        r: Range<ByteOffset>,
        piece: Piece,
        before_markers: bool,
    ) -> Result<Vec<romacs_store::overlays::OverlayId>> {
        if r.is_empty() && piece.is_empty() {
            return Ok(Vec::new());
        }
        let ins_len = piece.len();
        let shift = |p: ByteOffset| {
            ByteOffset(if p < r.start {
                p.0
            } else if p <= r.end {
                r.start.0 + ins_len
            } else {
                p.0 - (r.end.0 - r.start.0) + ins_len
            })
        };
        let linecols = self.ts_linecols_before(r.start.0..r.end.0);
        let (changed, emptied) = self.body.replace_body(&r, piece, before_markers)?;
        self.ts_record(r.start.0..r.end.0, ins_len, linecols, r.end.0 - r.start.0 + ins_len);
        self.point = shift(self.point);
        let old = self.restriction.clone();
        self.restriction = (if old.start <= r.start {
            old.start
        } else {
            shift(old.start)
        })..shift(old.end);
        self.state.record_text_change(changed);
        Ok(emptied)
    }
    /// Rewrite the one character of R as REPLACEMENT, of another byte
    /// length, its properties stretched over the new text and point and
    /// the restriction kept at their characters.
    pub(crate) fn rewrite_unanchored(&mut self, r: Range<ByteOffset>, replacement: &[u8]) -> Result<()> {
        self.validate_range(&r)?;
        let piece = Piece::internal(replacement).map_err(|unheld| self.body.unheld(r.start, unheld))?;
        let ins_len = piece.len();
        let (start, old) = (r.start.0, r.end.0);
        let shift = |p: ByteOffset| if p.0 < old { p } else { ByteOffset(p.0 - (old - start) + ins_len) };
        let linecols = self.ts_linecols_before(start..old);
        self.body.rewrite_body(r, piece)?;
        self.point = shift(self.point);
        self.restriction = shift(self.restriction.start)..shift(self.restriction.end);
        self.ts_record(start..old, ins_len, linecols, old - start + ins_len);
        Ok(())
    }
    /// `TextBody::overwrite' of R by REPLACEMENT, character for character
    /// (casing, subst-char-in-region, translate-region), recorded for
    /// tree-sitter.
    pub(crate) fn overwrite(&mut self, r: Range<ByteOffset>, replacement: &[u8]) -> Result<()> {
        let charge = if self.body.treesit.is_empty() { 0 } else { self.body.changed_characters_width(r.clone(), replacement)? };
        self.overwrite_charged(r, replacement, charge)
    }
    /// `overwrite' of R where characters move (transpose-regions): the
    /// budget is charged the whole span, old and new.
    pub(crate) fn overwrite_moving(&mut self, r: Range<ByteOffset>, replacement: &[u8]) -> Result<()> {
        let charge = 2 * (r.end.0 - r.start.0);
        self.overwrite_charged(r, replacement, charge)
    }
    fn overwrite_charged(&mut self, r: Range<ByteOffset>, replacement: &[u8], charge: usize) -> Result<()> {
        let linecols = self.ts_linecols_before(r.start.0..r.end.0);
        self.body.overwrite(r.clone(), replacement)?;
        self.ts_record(r.start.0..r.end.0, r.end.0 - r.start.0, linecols, charge);
        Ok(())
    }
    fn ts_linecols_before(&self, r: Range<usize>) -> Option<(crate::treesit::Linecol, crate::treesit::Linecol)> {
        if self.body.treesit.is_empty() || self.ts_linecols[0].bytepos == 0 {
            return None;
        }
        let start = crate::treesit::linecol_of_pos(&self.body, r.start as i64 + 1, self.ts_linecols[1]);
        Some((start, crate::treesit::linecol_of_pos(&self.body, r.end as i64 + 1, start)))
    }
    fn ts_record(&mut self, old: Range<usize>, inserted: usize, linecols: Option<(crate::treesit::Linecol, crate::treesit::Linecol)>, charge: usize) {
        let len = self.len_bytes();
        self.body.edits.record(old.start, inserted, len);
        self.body.unshown.charge(charge);
        if self.body.treesit.is_empty() {
            return;
        }
        let (start, old_end, new_end) = (old.start as i64 + 1, old.end as i64 + 1, (old.start + inserted) as i64 + 1);
        let linecols = linecols.map(|(s, o)| (s, o, crate::treesit::linecol_of_pos(&self.body, new_end, s)));
        self.body.treesit.record(crate::treesit::Change { start, old_end, new_end, linecols }, &self.body);
        if let Some(change) = linecols {
            let (begv, zv) = (self.restriction.start.0 as i64 + 1, self.restriction.end.0 as i64 + 1);
            let body = &*self.body;
            self.ts_linecols = [
                crate::treesit::linecol_by_change(body, self.ts_linecols[0], change, begv),
                change.2,
                crate::treesit::linecol_by_change(body, self.ts_linecols[2], change, zv),
            ];
        }
    }
    /// This view's own values; the body's are its owner's to visit.
    pub(crate) fn visit_view_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        visit(&mut self.syntax_table);
        visit(&mut self.category_table);
    }
}

impl TextBody {
    /// The revision of this text (typing.rs `EditEntry`).
    pub(crate) fn edits_revision(&self) -> u64 {
        self.edits.revision()
    }
    fn edit_derived(&mut self, start: usize, end: usize, inserted: usize) {
        self.syntax.get_mut().edit(start, end, inserted);
        self.markdown.get_mut().edit(start, end, inserted);
        self.spell.get_mut().edit(start, end, inserted);
    }
    fn append_body(&mut self, s: &str, chars: usize, before_markers: bool) -> Result<()> {
        self.sync_syntax_properties();
        let end = self.len_bytes();
        let end_chars = self.len_chars();
        let piece = Piece::plain(s);
        let _ = self.apply_store_replace(end..end, piece, before_markers)?;
        self.edit_derived(end_chars, end_chars, chars);
        Ok(())
    }
    fn replace_body(
        &mut self,
        r: &Range<ByteOffset>,
        piece: Piece,
        before_markers: bool,
    ) -> Result<(usize, Vec<romacs_store::overlays::OverlayId>)> {
        self.sync_syntax_properties();
        let start = self.store.text().char_of_byte(r.start.0);
        let end = self.store.text().char_of_byte(r.end.0);
        let inserted = piece.len_chars();
        let emptied = self.apply_store_replace(r.start.0..r.end.0, piece, before_markers)?;
        self.edit_derived(start, end, inserted);
        Ok((end - start + inserted, emptied))
    }
    fn rewrite_body(&mut self, r: Range<ByteOffset>, piece: Piece) -> Result<()> {
        self.sync_syntax_properties();
        let start = self.store.text().char_of_byte(r.start.0);
        let end = self.store.text().char_of_byte(r.end.0);
        let inserted = piece.len_chars();
        self.apply_store_rewrite(r.start.0..r.end.0, piece)?;
        self.edit_derived(start, end, inserted);
        Ok(())
    }
    /// Give the parse-state summaries the `syntax-table' property changes
    /// made since they last read them, while the byte ranges still mean
    /// what they did.
    pub(crate) fn sync_syntax_properties(&mut self) {
        let changes = self.syntax_changes.take().map(|c| *c).unwrap_or_default();
        if changes.all {
            self.syntax.get_mut().forget();
        }
        self.syntax.get_mut().stats.log_overflows += u64::from(changes.hull);
        let len = self.len_bytes();
        let chars_len = self.len_chars();
        for range in changes.ranges {
            let char_of = |byte: usize| self.char_of_byte(ByteOffset(byte.min(len))).map_or(chars_len, |c| c.0);
            let (start, end) = (char_of(range.start), char_of(range.end));
            self.syntax.get_mut().touch(start, end);
        }
    }
    pub(crate) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        self.treesit.visit_values(visit);
    }
    /// The contiguous bytes from AT to the end of its chunk (or leading ASCII
    /// run of a multibyte raw chunk); empty at the end or on an expanded raw byte.
    #[inline]
    pub(crate) fn chunk_from(&self, at: usize) -> &[u8] {
        store_chunk_from(self.store.text(), at)
    }
    /// The bytes of the chunk holding the byte before END, up to END, and
    /// where that chunk starts.
    pub(crate) fn chunk_before(&self, end: usize) -> (&[u8], usize) {
        store_chunk_before(self.store.text(), end)
    }
    /// What a parse on another thread reads of this text (O(1) snapshot).
    pub(crate) fn frozen(&self) -> FrozenText {
        FrozenText(self.store.text().clone())
    }
    /// Whether byte AT holds a newline (`\n`).
    #[inline]
    pub(crate) fn newline_at(&self, at: usize) -> bool {
        self.chunk_from(at).first() == Some(&b'\n')
    }
    /// The first newline in FROM..LIMIT (0-based bytes).
    pub(crate) fn newline_after(&self, from: usize, limit: usize) -> Option<usize> {
        self.store.text().newline_after(from, limit)
    }
    /// The last newline in LIMIT..FROM (0-based bytes).
    pub(crate) fn newline_before(&self, from: usize, limit: usize) -> Option<usize> {
        self.store.text().newline_before(from, limit)
    }
    /// The byte where the character before byte AT starts; 0 at the start.
    /// When AT lies inside a character, returns that character's start.
    pub(crate) fn char_start_before(&self, at: usize) -> usize {
        if at == 0 {
            return 0;
        }
        let text = self.store.text();
        let at = at.min(text.len_bytes());
        let mut cursor = self.cursor.borrow_mut();
        if !cursor.is_boundary(text, at) {
            let mut b = at - 1;
            while b > 0 && !cursor.is_boundary(text, b) {
                b -= 1;
            }
            return b;
        }
        cursor.char_before_byte(text, at).map_or(0, |(_, w)| at - w)
    }
    /// GNU byte width of the character starting at AT; 0 at/past EOF.
    #[inline]
    pub(crate) fn char_width_at(&self, at: usize) -> usize {
        self.cursor
            .borrow_mut()
            .char_at_byte(self.store.text(), at)
            .map_or(0, |(_, w)| w)
    }
    /// End byte of the character at AT (AT itself at/past EOF).
    #[inline]
    pub(crate) fn char_end_at(&self, at: usize) -> usize {
        at + self.char_width_at(at)
    }
    /// R of the text in GNU's internal form; borrowed when one non-expanded chunk holds it.
    pub fn internal(&self, r: Range<ByteOffset>) -> Result<Cow<'_, [u8]>> {
        self.validate_range(&r)?;
        Ok(self.store.text().bytes(r.start.0..r.end.0))
    }
    /// The old and new widths, in internal form, of each character of R
    /// that REPLACEMENT changes; when they do not pair up, both whole.
    pub(crate) fn changed_characters_width(&self, r: Range<ByteOffset>, replacement: &[u8]) -> Result<usize> {
        let width = |s: &[u8]| match s[0] { 0..=0x7f => 1, 0xc0..=0xdf => 2, 0xe0..=0xef => 3, 0xf0..=0xf7 => 4, 0xf8 => 5, _ => 0 };
        let old = self.internal(r)?;
        let (mut a, mut b, mut changed) = (&old[..], replacement, 0);
        // NOPOLL: the overwrite's span, walked once beside the overwrite's own copy of it, only in a buffer
        // with parsers, inside an edit whose hooks ran and which a quit must not cut (a3 REPORT C8, row 1 parsed).
        while !a.is_empty() && !b.is_empty() {
            let (m, n) = (width(a), width(b));
            if m == 0 || n == 0 || m > a.len() || n > b.len() { break; }
            if a[..m] != b[..n] { changed += m + n; }
            (a, b) = (&a[m..], &b[n..]);
        }
        Ok(if a.is_empty() && b.is_empty() { changed } else { old.len() + replacement.len() })
    }
    /// R of the text as a multibyte Lisp string with its properties, raw bytes kept.
    pub(crate) fn lisp_string(&self, r: Range<ByteOffset>) -> Result<crate::data::LispString> {
        use crate::data::{LispString, StringProperties};
        self.validate_range(&r)?;
        let bytes = self.store.text().bytes(r.start.0..r.end.0);
        let mut s = if self.is_ascii() {
            LispString::from_ascii(crate::data::StrBytes::from_slice(&bytes), true)
        } else {
            LispString::from_bytes(crate::data::StrBytes::from_slice(&bytes), true)
        };
        if !self.store.props_is_empty() {
            s.properties = StringProperties::from_runs(self.store.props().slice(r.start.0..r.end.0), self.has_uninterned_key);
        }
        Ok(s)
    }
    /// R of the text as valid UTF-8 (substituting placeholders for any
    /// non-Unicode characters, preserving GNU byte offsets).
    pub fn slice(&self, r: Range<ByteOffset>) -> Result<Cow<'_, str>> {
        self.validate_range(&r)?;
        if let Some(s) = self.store.text().contiguous(r.start.0..r.end.0).map_err(|_| "index out of range")? {
            return Ok(s);
        }
        let bytes = self.store.text().bytes(r.start.0..r.end.0);
        Ok(Cow::Owned(internal_to_placeholders(&bytes).0))
    }
    /// R of the text as valid UTF-8 with same-width placeholders, plus the
    /// sorted offsets (from R's start) of every non-Unicode character.
    pub(crate) fn shown_slice(&self, r: Range<ByteOffset>) -> Result<(Cow<'_, str>, Vec<u32>)> {
        self.validate_range(&r)?;
        if let Some(s) = self.store.text().contiguous(r.start.0..r.end.0).map_err(|_| "index out of range")? {
            return Ok((s, Vec::new()));
        }
        let bytes = self.store.text().bytes(r.start.0..r.end.0);
        let (text, raw) = internal_to_placeholders(&bytes);
        Ok((Cow::Owned(text), raw))
    }
    /// R of the text with each non-Unicode character replaced by the stand-in
    /// of its width from STAND_INS.
    pub(crate) fn slice_standing_in(&self, r: Range<ByteOffset>, stand_ins: &[&str; 3]) -> Result<Cow<'_, str>> {
        self.validate_range(&r)?;
        if let Some(s) = self.store.text().contiguous(r.start.0..r.end.0).map_err(|_| "index out of range")? {
            return Ok(s);
        }
        let bytes = self.store.text().bytes(r.start.0..r.end.0);
        Ok(Cow::Owned(internal_with_stand_ins(&bytes, stand_ins)))
    }
    /// Fold GNU display columns across byte range R using RULE, polling STOP
    /// between chunks (None when STOP fires).
    pub(crate) fn column_range(
        &self,
        r: Range<usize>,
        rule: &crate::width_rule::WidthRule,
        stop: Option<&crate::quit::NativeStop>,
    ) -> Result<Option<usize>> {
        let chunks = self.store.text().chunks(r.clone()).map_err(|_| "index out of range")?;
        let mut column = 0;
        let mut end = r.start;
        for (slice, _) in chunks {
            match slice {
                Slice::Utf8(s) => {
                    for c in s.chars() {
                        column += rule.columns(u32::from(c), column);
                    }
                    end += s.len();
                }
                Slice::Raw(b) => {
                    for &byte in b {
                        let code = if byte < 0x80 { u32::from(byte) } else { 0x80 };
                        column += rule.columns(code, column);
                        end += if byte < 0x80 { 1 } else { 2 };
                    }
                }
                Slice::Verbatim(b) => {
                    let mut rest = b;
                    while let Some((code, width)) = crate::lstring::decode_char(rest) {
                        let col_code = if code > crate::lstring::MAX_5_BYTE_CHAR { 0x80 } else { code };
                        column += rule.columns(col_code, column);
                        rest = &rest[width..];
                    }
                    end += b.len();
                }
            }
            if end < r.end && stop.is_some_and(crate::quit::NativeStop::due) {
                return Ok(None);
            }
        }
        Ok(Some(column))
    }
    fn unheld(&self, at: ByteOffset, unheld: romacs_store::internal::Unheld) -> String {
        unheld_message(unheld, self.char_of_byte(at).map_or(0, |c| c.0) + 1)
    }
    /// Whether any non-Unicode character is in the text.
    #[inline]
    pub fn has_raw(&self) -> bool {
        self.store.text().has_raw()
    }
    /// Whether any non-Unicode character lies in byte range R.
    pub(crate) fn has_non_utf8_in(&self, r: Range<usize>) -> bool {
        if !self.store.text().has_raw() || r.is_empty() {
            return false;
        }
        self.store
            .text()
            .chunks(r)
            .is_ok_and(|mut it| it.any(|(s, _)| !matches!(s, Slice::Utf8(_))))
    }
    /// Whether the character starting at byte B is non-Unicode (raw byte,
    /// lone surrogate, or code above U+10FFFF).
    #[inline]
    pub fn is_raw_at(&self, b: usize) -> bool {
        self.store.text().has_raw()
            && self.store.text().code_at(b).is_some_and(|code| char::from_u32(code).is_none())
    }
    #[inline]
    pub fn len_chars(&self) -> usize {
        self.store.text().len_chars()
    }
    #[inline]
    pub fn len_bytes(&self) -> usize {
        self.store.text().len_bytes()
    }
    #[inline]
    pub fn is_ascii(&self) -> bool {
        self.store.text().is_ascii()
    }
    #[inline]
    pub fn byte_of_char(&self, c: CharOffset) -> Result<ByteOffset> {
        let chars_len = self.len_chars();
        if c.0 > chars_len {
            return Err("index out of range".into());
        }
        if self.is_ascii() || c.0 == 0 {
            return Ok(ByteOffset(c.0));
        }
        if c.0 == chars_len {
            return Ok(ByteOffset(self.len_bytes()));
        }
        Ok(ByteOffset(self.cursor.borrow_mut().byte_of_char(self.store.text(), c.0)))
    }
    /// The byte N characters from byte FROM when `|N|` is small; None falls
    /// back to `char_of_byte`/`byte_of_char`.
    #[inline]
    pub fn step_chars(&self, from: ByteOffset, n: i64) -> Option<ByteOffset> {
        if n.unsigned_abs() > 16 || self.is_ascii() {
            return None;
        }
        self.cursor
            .borrow_mut()
            .step_chars(self.store.text(), from.0, n)
            .map(ByteOffset)
    }
    /// Faster mutable variant for `point_reads::move_multibyte` (caller already checked `!is_ascii()`).
    #[inline]
    pub(crate) fn step_chars_mut(&mut self, from: ByteOffset, n: i64) -> Option<ByteOffset> {
        if n.unsigned_abs() > 16 {
            return None;
        }
        self.cursor
            .get_mut()
            .step_chars(self.store.text(), from.0, n)
            .map(ByteOffset)
    }
    pub fn char_of_byte(&self, b: ByteOffset) -> Result<CharOffset> {
        #[cfg(test)]
        CHAR_CONVERSIONS.with(|c| c.set(c.get() + 1));
        let bytes_len = self.len_bytes();
        if b.0 > bytes_len {
            return Err("index out of range".into());
        }
        if self.is_ascii() || b.0 == 0 {
            return Ok(CharOffset(b.0));
        }
        if b.0 == bytes_len {
            return Ok(CharOffset(self.len_chars()));
        }
        self.cursor
            .borrow_mut()
            .char_of_byte(self.store.text(), b.0)
            .map(CharOffset)
            .ok_or_else(|| "index out of range".into())
    }
    pub(crate) fn boundary(&self, b: ByteOffset) -> Result<()> {
        if self.cursor.borrow_mut().is_boundary(self.store.text(), b.0) {
            Ok(())
        } else {
            Err("index out of range".into())
        }
    }
    /// GNU internal byte AT of the text, None at or past its end.
    #[inline]
    pub(crate) fn byte_at(&self, at: usize) -> Option<u8> {
        if at >= self.len_bytes() {
            return None;
        }
        if let Some(&b) = self.chunk_from(at).first() {
            return Some(b);
        }
        self.store.text().bytes(at..at + 1).first().copied()
    }
    #[inline]
    pub fn character_at(&self, b: ByteOffset) -> Result<Option<i64>> {
        if b.0 > self.len_bytes() {
            return Err("index out of range".into());
        }
        if b.0 == self.len_bytes() {
            return Ok(None);
        }
        let (code, _) = self
            .cursor
            .borrow_mut()
            .char_at_byte(self.store.text(), b.0)
            .ok_or_else(|| "index out of range".to_owned())?;
        Ok(Some(i64::from(code)))
    }
    /// The character code at 0-based character offset C.
    #[inline]
    pub(crate) fn character_of_char(&self, c: CharOffset) -> Result<Option<u32>> {
        let chars_len = self.len_chars();
        if c.0 > chars_len {
            return Err("index out of range".into());
        }
        if c.0 == chars_len {
            return Ok(None);
        }
        let code = self
            .cursor
            .borrow_mut()
            .char_at_char(self.store.text(), c.0)
            .ok_or_else(|| "index out of range".to_owned())?;
        Ok(Some(code))
    }
    fn validate_range(&self, r: &Range<ByteOffset>) -> Result<()> {
        if r.start > r.end {
            return Err("index out of range".into());
        }
        self.boundary(r.start)?;
        self.boundary(r.end)
    }
    /// LF-based 0-based line index of byte B; CR is ordinary text.
    pub fn line_of_byte(&self, b: ByteOffset) -> Result<usize> {
        self.boundary(b)?;
        Ok(self.store.text().line_of_byte(b.0))
    }
    /// Byte offset where 0-based line LINE starts; error when past the last line.
    pub fn byte_of_line(&self, line: usize) -> Result<ByteOffset> {
        if line >= self.store.text().len_lines() {
            return Err("index out of range".into());
        }
        Ok(ByteOffset(self.store.text().byte_of_line(line)))
    }
    /// Overwrite the characters of R with characters of the same total byte
    /// length, keeping text properties, point and markers.
    pub(crate) fn overwrite(&mut self, r: Range<ByteOffset>, replacement: &[u8]) -> Result<()> {
        self.validate_range(&r)?;
        let piece = Piece::internal(replacement).map_err(|unheld| self.unheld(r.start, unheld))?;
        if piece.len() != r.end.0 - r.start.0 {
            return Err("overwrite length differs".into());
        }
        self.sync_syntax_properties();
        let start = self.store.text().char_of_byte(r.start.0);
        let end = self.store.text().char_of_byte(r.end.0);
        let inserted = piece.len_chars();
        self.apply_store_overwrite(r.start.0..r.end.0, piece)?;
        self.edit_derived(start, end, inserted);
        Ok(())
    }
    /// Cursor movement is grapheme based, independently of Lisp scalar indexing.
    pub fn next_grapheme(&self, at: ByteOffset) -> Result<ByteOffset> {
        self.boundary(at)?;
        let text = self.slice(ByteOffset(0)..ByteOffset(self.len_bytes()))?;
        Ok(text
            .grapheme_indices(true)
            .map(|(b, g)| b + g.len())
            .find(|&b| b > at.0)
            .map(ByteOffset)
            .unwrap_or_else(|| ByteOffset(self.len_bytes())))
    }
    pub fn previous_grapheme(&self, at: ByteOffset) -> Result<ByteOffset> {
        self.boundary(at)?;
        let text = self.slice(ByteOffset(0)..ByteOffset(self.len_bytes()))?;
        Ok(ByteOffset(
            text.grapheme_indices(true)
                .map(|(b, _)| b)
                .take_while(|&b| b < at.0)
                .last()
                .unwrap_or(0),
        ))
    }
    pub fn grapheme_offset(&self, at: ByteOffset) -> Result<GraphemeOffset> {
        self.boundary(at)?;
        let text = self.slice(ByteOffset(0)..ByteOffset(self.len_bytes()))?;
        if at.0 != self.len_bytes() && !text.grapheme_indices(true).any(|(b, _)| b == at.0) {
            return Err("not a grapheme boundary".into());
        }
        Ok(GraphemeOffset(text[..at.0].graphemes(true).count()))
    }
    pub(crate) fn storage_bytes(&self, _capacity: bool) -> usize {
        self.store.props().count() * 64 + self.len_bytes()
    }

    /// Raw stored annotations, including explicit nil; no visual defaults.
    #[cfg(test)]
    pub(crate) fn property(&self, at: ByteOffset, key: &str) -> Result<Option<Value>> {
        self.boundary(at)?;
        let sk = store_key(Key::test(key));
        Ok(self.store.props_ref_at(at.0).and_then(|(s, _)| s.get(sk)).map(|p| match &p.value {
            StoreVal::Nil => Value::NIL,
            StoreVal::Int(n) => Value::fixnum(*n).unwrap(),
            _ => unreachable!("Text::property test helper only stores immediates"),
        }))
    }
    #[cfg(test)]
    pub(crate) fn put_property(
        &mut self,
        range: Range<ByteOffset>,
        key: &str,
        value: Value,
    ) -> Result<()> {
        self.validate_range(&range)?;
        let sv = if value == Value::NIL {
            StoreVal::Nil
        } else {
            StoreVal::Int(value.integer_value().expect("Text::put_property test helper only stores immediates"))
        };
        self.prop_put(range.start.0..range.end.0, &[(store_key(Key::test(key)), sv, Typed::None)], false);
        Ok(())
    }
    pub fn next_property_change(&self, at: ByteOffset, limit: ByteOffset) -> Result<ByteOffset> {
        self.validate_range(&(at..limit))?;
        Ok(ByteOffset(self.store.props().next_change(at.0, limit.0)))
    }
    #[cfg(test)]
    pub(crate) fn find_character(
        &self,
        ch: u32,
        from: ByteOffset,
        to: ByteOffset,
    ) -> Option<ByteOffset> {
        let mut cursor = self.store.text().cursor();
        let mut at = from.0;
        while at < to.0 {
            let (code, width) = cursor.char_at(at)?;
            if code == ch {
                return Some(ByteOffset(at));
            }
            at += width;
        }
        None
    }
}

#[cfg(test)]
#[path = "text_contract_tests.rs"]
mod contract;

#[cfg(test)]
mod tests {
    use super::contract::{self, *};
    use super::*;

    fn bytes_of(t: &crate::text::Text) -> Vec<u8> {
        t.internal(ByteOffset(0)..ByteOffset(t.len_bytes()))
            .unwrap()
            .into_owned()
    }
    fn str_of(t: &crate::text::Text) -> String {
        t.slice(ByteOffset(0)..ByteOffset(t.len_bytes()))
            .unwrap()
            .into_owned()
    }

    #[test]
    fn modification_tracks_edits_noops_failures_and_representation_changes() {
        let mut text = crate::text::Text::new(b"").unwrap();
        let initial = *text.state.modification;
        assert!(text.append_utf8(""));
        text.replace(ByteOffset(0)..ByteOffset(0), b"").unwrap();
        assert_eq!(*text.state.modification, initial);
        assert!(text.replace(ByteOffset(0)..ByteOffset(0), &[0xff]).is_err());
        assert_eq!(*text.state.modification, initial);
        assert!(text.append_utf8("λ"));
        assert_eq!(text.state.modification.modiff, 2);
        assert_eq!(text.state.modification.chars_modiff, 2);
        text.replace(ByteOffset(0)..ByteOffset(2), "λ".as_bytes()).unwrap();
        assert_eq!(text.state.modification.modiff, 4);
        let before = *text.state.modification;
        assert!(text.replace(ByteOffset(1)..ByteOffset(2), b"").is_err());
        assert_eq!(*text.state.modification, before);
        let mut binary = text.binary();
        assert_eq!(*binary.state.modification, before);
        binary.replace(ByteOffset(0)..ByteOffset(0), b"").unwrap();
        assert_eq!(*binary.state.modification, before);
        binary.replace(ByteOffset(0)..ByteOffset(2), b"abcd").unwrap();
        assert_eq!(binary.state.modification.modiff, 7);
        assert_eq!(binary.state.modification.chars_modiff, 7);
        binary.state.modification.set_modified(false);
        binary.state.modification.autosave_modiff = 8;
        let (decoded, _) = crate::text::Text::decode_binary(&binary).unwrap();
        assert_eq!(*decoded.state.modification, *binary.state.modification);
        let wrapped: crate::annotations::AnnotatedBuffer = decoded.into();
        assert_eq!(*wrapped.state.modification, *binary.state.modification);
        assert_eq!(*wrapped.clone().state.modification, *binary.state.modification);
    }

    struct Text(crate::text::Text);
    impl std::ops::Deref for Text {
        type Target = crate::text::Text;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }
    impl std::ops::DerefMut for Text {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }
    impl Text {
        fn new(bytes: &[u8]) -> Result<Self> {
            crate::text::Text::new(bytes).map(Self)
        }
        fn len_bytes(&self) -> usize {
            self.0.len_bytes()
        }
        fn len_chars(&self) -> usize {
            self.0.len_chars()
        }
        fn widen(&mut self) {
            self.0.widen()
        }
        fn byte_of_char(&self, c: usize) -> Result<usize> {
            self.0.byte_of_char(CharOffset(c)).map(|b| b.0)
        }
        fn char_of_byte(&self, b: usize) -> Result<usize> {
            self.0.char_of_byte(ByteOffset(b)).map(|c| c.0)
        }
        fn character_at(&self, c: usize) -> Result<Option<i64>> {
            self.0.character_at(self.0.byte_of_char(CharOffset(c))?)
        }
        fn slice(&self, r: Range<usize>) -> Result<Vec<u8>> {
            self.0
                .slice(
                    self.0.byte_of_char(CharOffset(r.start))?
                        ..self.0.byte_of_char(CharOffset(r.end))?,
                )
                .map(|s| s.as_bytes().to_vec())
        }
        fn replace(&mut self, r: Range<usize>, b: &[u8]) -> Result<()> {
            self.0.replace(ByteOffset(r.start)..ByteOffset(r.end), b)
        }
        fn narrow(&mut self, r: Range<usize>) -> Result<()> {
            let a = self.0.byte_of_char(CharOffset(r.start))?;
            let b = self.0.byte_of_char(CharOffset(r.end))?;
            self.0.narrow(a..b)
        }
        fn accessible(&self) -> Range<usize> {
            let r = self.0.accessible();
            self.char_of_byte(r.start.0).unwrap()..self.char_of_byte(r.end.0).unwrap()
        }
        fn append_chars(&mut self, chars: &[char]) -> bool {
            self.0.append_utf8(&chars.iter().collect::<String>())
        }
    }

    fn bad<T>(r: Result<T>) -> std::result::Result<T, InvalidPosition> {
        r.map_err(|_| InvalidPosition)
    }
    impl Coordinates for Text {
        fn len_bytes(&self) -> usize {
            Text::len_bytes(self)
        }
        fn len_chars(&self) -> usize {
            Text::len_chars(self)
        }
        fn byte_of_char(&self, c: usize) -> std::result::Result<usize, InvalidPosition> {
            bad(Text::byte_of_char(self, c))
        }
        fn char_of_byte(&self, b: usize) -> std::result::Result<usize, InvalidPosition> {
            bad(Text::char_of_byte(self, b))
        }
        fn replace(&mut self, r: Range<usize>, b: &[u8]) -> std::result::Result<(), InvalidPosition> {
            bad(Text::replace(self, r, b))
        }
    }
    impl RestrictedCoordinates for Text {
        fn narrow(&mut self, r: Range<usize>) -> std::result::Result<(), InvalidPosition> {
            bad(Text::narrow(self, r))
        }
        fn widen(&mut self) {
            Text::widen(self)
        }
        fn accessible_chars(&self) -> Range<usize> {
            self.accessible()
        }
    }
    impl EditorCoordinates for Text {
        fn mode(&self) -> Mode {
            Mode::Multibyte
        }
        fn character_at(&self, c: usize) -> std::result::Result<Option<i64>, InvalidPosition> {
            bad(Text::character_at(self, c))
        }
        fn slice_chars(&self, r: Range<usize>) -> std::result::Result<Vec<u8>, InvalidPosition> {
            bad(self.slice(r))
        }
        fn put_property(&mut self, r: Range<usize>, k: &str, v: i64) -> std::result::Result<(), InvalidPosition> {
            bad(self.slice(r.clone()))?;
            for p in r {
                let b = ByteOffset(self.byte_of_char(p).unwrap());
                let end = ByteOffset(self.byte_of_char(p + 1).unwrap());
                self.prop_put(b.0..end.0, &[(store_key(Key::test(k)), StoreVal::Int(v), Typed::None)], false);
            }
            Ok(())
        }
        fn property_at(&self, p: usize, k: &str) -> std::result::Result<Option<i64>, InvalidPosition> {
            bad(Text::character_at(self, p))?;
            let byte = self.byte_of_char(p).unwrap();
            let sk = store_key(Key::test(k));
            Ok(self.store().props_ref_at(byte).and_then(|(s, _)| s.get(sk)).map(|prop| match &prop.value {
                StoreVal::Int(n) => *n,
                _ => panic!("expected int"),
            }))
        }
    }
    impl MeasuredCoordinates for Text {
        fn coordinate_work(&self) -> CoordinateWork {
            let w = self.body.cursor.borrow().work();
            CoordinateWork {
                scanned_bytes: w.scanned_bytes,
                tree_steps: w.tree_steps,
            }
        }
    }
    fn make(b: &[u8], _m: Mode) -> Text {
        Text::new(b).unwrap()
    }

    #[test]
    fn bounded_chunk_cursor_is_invalidated_by_mutation_and_copy_is_independent() {
        let source = "aλЖ🙂z\n".repeat(4096);
        let mut text = crate::text::Text::new(source.as_bytes()).unwrap();
        for (c, (b, ch)) in source.char_indices().enumerate() {
            assert_eq!(text.byte_of_char(CharOffset(c)), Ok(ByteOffset(b)));
            assert_eq!(text.character_at(ByteOffset(b)), Ok(Some(ch as i64)));
        }
        assert!(
            text.body.cursor.borrow().chunk_len() <= romacs_store::CHUNK_BYTES,
            "read cursor grew beyond one store chunk"
        );
        let copy = text.clone();
        text.replace(ByteOffset(0)..ByteOffset(1), "🙂".as_bytes()).unwrap();
        assert!(text.body.cursor.borrow().is_empty());
        assert_eq!(str_of(&copy), source);
        assert_eq!(text.character_at(ByteOffset(0)), Ok(Some('🙂' as i64)));
        assert_eq!(text.byte_of_char(CharOffset(1)), Ok(ByteOffset(4)));
        assert_eq!(copy.byte_of_char(CharOffset(1)), Ok(ByteOffset(1)));
    }

    #[test]
    fn bounded_raw_conversion_and_motion_work() {
        let mut raw = Vec::with_capacity(romacs_store::CHUNK_BYTES * 4);
        let mut s = 0x5eed_1234u32;
        for _ in 0..romacs_store::CHUNK_BYTES * 4 {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let b = (s >> 24) as u8;
            raw.push(if b == b'\n' { 0x0b } else { b });
        }
        let mut text = crate::text::Text::new(&[]).unwrap();
        text.replace_piece(ByteOffset(0)..ByteOffset(0), Piece::from_raw(raw.clone(), true))
            .unwrap();
        let before = text.body.cursor.borrow().work();
        for (i, &b) in raw.iter().enumerate() {
            let want = if b < 0x80 { u32::from(b) } else { 0x3FFF00 + u32::from(b) };
            assert_eq!(text.character_of_char(CharOffset(i)), Ok(Some(want)));
        }
        let after_scan = text.body.cursor.borrow().work();
        assert_eq!(after_scan.scanned_bytes - before.scanned_bytes, 0);
        assert!(after_scan.tree_steps - before.tree_steps <= 64);

        let before = text.body.cursor.borrow().work();
        let mut at = ByteOffset(0);
        for _ in 0..32_768 {
            at = text.step_chars(at, 1).expect("step forward");
        }
        assert_eq!(text.char_of_byte(at), Ok(CharOffset(32_768)));
        let after_step = text.body.cursor.borrow().work();
        assert_eq!(after_step.scanned_bytes - before.scanned_bytes, 0);

        for k in 1..65 {
            let c = (k * 1_997) % raw.len();
            let before = text.body.cursor.borrow().work();
            let byte = text.byte_of_char(CharOffset(c)).unwrap();
            assert!(
                text.body.cursor.borrow().work().scanned_bytes - before.scanned_bytes <= 512,
                "random raw byte_of_char exceeded 512 B"
            );
            assert_eq!(text.char_of_byte(byte), Ok(CharOffset(c)));
        }
    }

    #[test]
    fn near_and_far_conversions_agree_with_a_scan() {
        let source = "mostly ascii é text Ж with 🙂 and \u{f0080}, ".repeat(600);
        let text = crate::text::Text::new(source.as_bytes()).unwrap();
        let bytes: Vec<usize> = source.char_indices().map(|(b, _)| b).chain([source.len()]).collect();
        let mut seed = 0x853c_49e6_748f_ea9bu64;
        let mut c = 1000usize;
        for _ in 0..20_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            c = match seed % 4 {
                0 => (seed >> 8) as usize % bytes.len(),
                _ => (c as i64 + (seed >> 8) as i64 % 41 - 20).clamp(0, bytes.len() as i64 - 1) as usize,
            };
            assert_eq!(text.byte_of_char(CharOffset(c)), Ok(ByteOffset(bytes[c])), "char {c}");
            let b = bytes[(c + (seed >> 20) as usize % 9).min(bytes.len() - 1)];
            assert_eq!(text.char_of_byte(ByteOffset(b)).unwrap().0, bytes.binary_search(&b).unwrap(), "byte {b}");
            let n = (seed >> 32) as i64 % 33 - 16;
            if let Some(at) = text.step_chars(ByteOffset(bytes[c]), n) {
                assert_eq!(at.0, bytes[(c as i64 + n) as usize], "step {n} from char {c}");
            }
        }
    }

    #[test]
    fn sparse_property_insertion_does_not_rewrite_the_suffix() {
        let mut text = crate::text::Text::new(&vec![b'a'; 8192]).unwrap();
        let mut pool = crate::store_val::StorePool::default();
        let val = pool.intern(Value::TRUE);
        for at in (0..8192).step_by(8) {
            text.prop_put(at..at + 1, &[(store_key(Key::test("x")), val.clone(), Typed::None)], false);
        }
        text.replace(ByteOffset(0)..ByteOffset(0), b"prefix").unwrap();
        let sk = store_key(Key::test("x"));
        for at in (0..8192).step_by(8) {
            let got = text.store().props_ref_at(at + 6).and_then(|(s, _)| s.get(sk)).map(|p| pool.resolve(&p.value));
            assert_eq!(got, Some(Value::TRUE));
        }
    }

    #[test]
    fn line_summaries_use_lf_and_survive_width_changing_edits() {
        let mut text = crate::text::Text::new("a\rλ\nЖ🙂\r\nlast\n".as_bytes()).unwrap();
        for inserted in ["", "🙂\nλ", "x\r\ny"] {
            text.replace(ByteOffset(0)..ByteOffset(0), inserted.as_bytes()).unwrap();
            let expected = str_of(&text);
            for (b, _) in expected.char_indices().chain(std::iter::once((expected.len(), '\0'))) {
                let prefix = &expected[..b];
                let line = prefix.bytes().filter(|&x| x == b'\n').count();
                assert_eq!(text.line_of_byte(ByteOffset(b)), Ok(line));
                let start = prefix.rfind('\n').map_or(0, |i| i + 1);
                assert_eq!(text.byte_of_line(line), Ok(ByteOffset(start)));
            }
            assert!(text.line_of_byte(ByteOffset(text.len_bytes() + 1)).is_err());
        }
    }

    #[test]
    fn text_storage_does_not_duplicate_a_dense_scalar_directory() {
        let input = "aλЖ🙂z\n".repeat(100_000);
        let text = crate::text::Text::new(input.as_bytes()).unwrap();
        assert!(
            text.storage_bytes(true) < input.len() * 5,
            "text storage capacity exceeds five times UTF-8 input"
        );
    }

    #[test]
    fn large_index_edits_preserve_summaries_and_relative_offsets() {
        let mut t = Text::new("aλЖ🙂z".repeat(4096).as_bytes()).unwrap();
        let mut chars: Vec<char> = "aλЖ🙂z".repeat(4096).chars().collect();
        let mut seed = 1u64;
        let long = "λЖ".repeat(100);
        for i in 0..1000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let at = seed as usize % (chars.len() + 1);
            let end = (at + ((seed >> 16) as usize % 200)).min(chars.len());
            let added = ["", "a", "ΩΩ🙂", "ascii", long.as_str()][(seed >> 32) as usize % 5];
            let a = t.byte_of_char(at).unwrap();
            let b = t.byte_of_char(end).unwrap();
            t.replace(a..b, added.as_bytes()).unwrap();
            chars.splice(at..end, added.chars());
            assert_eq!(t.len_chars(), chars.len());
            if i % 25 == 0 {
                let text: String = chars.iter().collect();
                assert_eq!(bytes_of(&t.0), text.as_bytes());
                for (c, (b, _)) in text.char_indices().enumerate() {
                    assert_eq!(t.byte_of_char(c), Ok(b));
                    assert_eq!(t.char_of_byte(b), Ok(c));
                }
            }
        }
    }

    #[test]
    fn random_edits_match_character_oracle_and_invalid_bytes_are_atomic() {
        let mut t = Text::new(b"").unwrap();
        let mut expected = String::new();
        let mut state = 1u64;
        for _ in 0..1000 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let len = expected.chars().count();
            let at = state as usize % (len + 1);
            let end = (at + ((state >> 16) as usize % 4)).min(len);
            let s = ["", "a", "λЖ", "🙂", "abcdef"][(state >> 32) as usize % 5];
            let mut offsets: Vec<_> = expected.char_indices().map(|(b, _)| b).collect();
            offsets.push(expected.len());
            let range = offsets[at]..offsets[end];
            t.replace(range.clone(), s.as_bytes()).unwrap();
            expected.replace_range(range, s);
            assert_eq!(bytes_of(&t.0), expected.as_bytes());
            contract::assert_coordinates(&t, expected.as_bytes(), Mode::Multibyte);
        }
        let before = bytes_of(&t.0);
        for bad in [
            &[0x80][..],
            &[0xc2],
            &[0xe0, 0x80, 0x80],
            &[0xff],
            &[0xf8, 0xbf, 0xbf, 0xbf, 0xbf],
        ] {
            assert!(t.replace(0..0, bad).is_err());
            assert_eq!(bytes_of(&t.0), before);
            assert!(Text::new(bad).is_err());
        }
        assert!(Text::new(&[0xff]).is_err());
        let raw = crate::text::Text::new(&[0xc0, 0x80, 0xc1, 0xbf]).unwrap();
        assert_eq!(raw.len_chars(), 2);
        assert_eq!(bytes_of(&raw), &[0xc0, 0x80, 0xc1, 0xbf]);
    }

    #[test]
    fn raw_bytes_keep_gnu_positions_and_round_trip() {
        let internal: &[u8] = &[b'a', 0xc1, 0xa9, 0xc3, 0xa9, b'b'];
        let mut t = crate::text::Text::new(internal).unwrap();
        assert_eq!(str_of(&t), "aééb");
        assert_eq!(bytes_of(&t), internal);
        assert_eq!(t.len_chars(), 4);
        assert!(t.has_raw() && t.is_raw_at(1) && !t.is_raw_at(3));
        assert_eq!(t.character_at(ByteOffset(1)), Ok(Some(0x3fffe9)));
        assert_eq!(t.character_at(ByteOffset(3)), Ok(Some(0xe9)));
        assert_eq!(t.character_of_char(CharOffset(1)), Ok(Some(0x3fffe9)));
        assert_eq!(t.character_of_char(CharOffset(2)), Ok(Some(0xe9)));
        assert_eq!(t.byte_of_char(CharOffset(3)), Ok(ByteOffset(5)));
        assert_eq!(&*t.internal(ByteOffset(1)..ByteOffset(3)).unwrap(), &[0xc1, 0xa9]);
        assert_eq!(&*t.internal(ByteOffset(3)..ByteOffset(5)).unwrap(), &[0xc3, 0xa9]);
        assert_eq!(t.find_character(0x3fffe9, ByteOffset(0), ByteOffset(6)), Some(ByteOffset(1)));
        assert_eq!(t.find_character(0xe9, ByteOffset(0), ByteOffset(6)), Some(ByteOffset(3)));
        assert_eq!(t.find_character(0xe9, ByteOffset(0), ByteOffset(3)), None);
        t.replace(ByteOffset(0)..ByteOffset(0), "xyz".as_bytes()).unwrap();
        assert!(t.is_raw_at(4) && !t.is_raw_at(1));
        assert_eq!(bytes_of(&t), &[b'x', b'y', b'z', b'a', 0xc1, 0xa9, 0xc3, 0xa9, b'b']);
        t.replace(ByteOffset(4)..ByteOffset(6), &[0xc0, 0x80]).unwrap();
        assert_eq!(t.character_at(ByteOffset(4)), Ok(Some(0x3fff80)));
        t.replace(ByteOffset(3)..ByteOffset(6), b"").unwrap();
        assert!(!t.has_raw());
        assert_eq!(str_of(&t), "xyzéb");
        t.overwrite(ByteOffset(3)..ByteOffset(5), &[0xc1, 0xa9]).unwrap();
        assert_eq!(t.character_at(ByteOffset(3)), Ok(Some(0x3fffe9)));
        t.overwrite(ByteOffset(3)..ByteOffset(5), "é".as_bytes()).unwrap();
        assert!(!t.has_raw());
        let mut big = crate::text::Text::new("a".repeat(5000).as_bytes()).unwrap();
        big.replace(ByteOffset(2500)..ByteOffset(2500), &[0xc1, 0xbf]).unwrap();
        big.point = ByteOffset(big.len_bytes());
        assert!(big.append_utf8("tail"));
        assert_eq!(big.character_at(ByteOffset(2500)), Ok(Some(0x3fffff)));
        assert_eq!(&bytes_of(&big)[2500..2502], &[0xc1, 0xbf]);
        assert_eq!(big.len_chars(), 5005);
    }

    #[test]
    fn raw_bytes_convert_with_unibyte_storage() {
        let mut t = crate::text::Text::new(&[b'A', 0xc1, 0xa9, b'B']).unwrap();
        t.point = ByteOffset(3);
        t.narrow(ByteOffset(1)..ByteOffset(4)).unwrap();
        t.put_property(ByteOffset(3)..ByteOffset(4), "p", Value::integer(1).unwrap()).unwrap();
        let binary = t.binary();
        assert_eq!(binary.all_bytes().as_ref(), [b'A', 0xe9, b'B']);
        assert_eq!(binary.point, ByteOffset(2));
        assert_eq!(binary.restriction, ByteOffset(1)..ByteOffset(3));
        let non_empty: Vec<_> = binary.store().prop_runs(0..binary.len_bytes()).filter(|(_, s)| !s.is_empty()).map(|(r, _)| r).collect();
        assert_eq!(non_empty, [2..3]);
        let (back, grown) = crate::text::Text::decode_binary(&binary).unwrap();
        assert_eq!(grown, [1]);
        assert_eq!(bytes_of(&back), &[b'A', 0xc1, 0xa9, b'B']);
        assert_eq!(back.point, ByteOffset(3));
        assert_eq!(back.accessible(), ByteOffset(1)..ByteOffset(4));
        assert_eq!(back.property(ByteOffset(3), "p"), Ok(Some(Value::integer(1).unwrap())));
        let (out, grown) = octets_as_multibyte(&[0xe9, b'x', 0xc3, 0xa9, 0xff]);
        assert_eq!(out, [0xc1, 0xa9, b'x', 0xc3, 0xa9, 0xc1, 0xbf]);
        assert_eq!(grown, [0, 4]);
    }

    #[test]
    fn placeholders_read_as_what_they_stand_for() {
        let internal = [b"a\xc1\xa9\xed\xa0\x80\xf4\x9f\x98\x80".as_slice(), "é\u{e800}\u{1f600}".as_bytes()].concat();
        let t = Text::new(&internal).unwrap();
        let (_, raw) = t.shown_slice(ByteOffset(0)..ByteOffset(t.len_bytes())).unwrap();
        assert_eq!(raw, [1, 3, 6]);
        let codes: Vec<i64> = (0..7)
            .map(|c| TextBody::character_at(&t, TextBody::byte_of_char(&t, CharOffset(c)).unwrap()).unwrap().unwrap())
            .collect();
        assert_eq!(codes, [0x61, 0x3f_ffe9, 0xd800, 0x11_f600, 0xe9, 0xe800, 0x1_f600]);
        assert_eq!(t.internal(ByteOffset(0)..ByteOffset(t.len_bytes())).unwrap(), internal.as_slice());
        let whole = ByteOffset(0)..ByteOffset(t.len_bytes());
        assert_eq!(t.slice_standing_in(whole.clone(), &LETTER_STAND_INS).unwrap(), "a\u{aa}\u{3042}\u{10000}é\u{e800}\u{1f600}");
        assert_eq!(t.slice_standing_in(whole, &COLUMN_STAND_INS).unwrap(), "a\u{80}\u{20ac}\u{10000}é\u{e800}\u{1f600}");
        assert_eq!(
            t.binary().all_bytes().as_ref(),
            internal
                .iter()
                .copied()
                .enumerate()
                .filter(|&(i, _)| i != 2)
                .map(|(i, b)| if i == 1 { 0xe9 } else { b })
                .collect::<Vec<_>>()
        );
        let mut t = Text::new(b"ab").unwrap();
        let err = t.replace(2..2, b"c\xf8\x88\x80\x80\x80").unwrap_err();
        assert!(err.starts_with("Cannot insert character #x200000 at position 4"), "{err}");
        assert_eq!(str_of(&t.0), "ab");
    }

    #[test]
    fn append_fast_path_updates_all_directory_boundaries() {
        let mut t = Text::new(b"").unwrap();
        let mut expected = String::new();
        for i in 0..3000 {
            let block = if i % 3 == 0 { "abcdefghij\n" } else { "aλ中🙂é\n" };
            assert!(t.append_chars(&block.chars().collect::<Vec<_>>()));
            expected.push_str(block);
        }
        for (c, (b, _)) in expected.char_indices().enumerate() {
            assert_eq!(t.byte_of_char(c), Ok(b));
            assert_eq!(t.char_of_byte(b), Ok(c));
        }
        assert_eq!(bytes_of(&t.0), expected.as_bytes());
        assert_eq!(t.point, ByteOffset(t.len_bytes()));
        assert_eq!(t.accessible(), 0..t.len_chars());
    }

    #[test]
    fn width_changing_replace_updates_every_coordinate() {
        let mut t = Text::new("aλβЖ🙂z".as_bytes()).unwrap();
        assert_eq!(t.byte_of_char(2), Ok(3));
        t.replace(0..1, "🙂".as_bytes()).unwrap();
        assert_eq!(t.byte_of_char(2), Ok(6));
    }

    #[test]
    fn boundaries() { contract::unicode_boundaries(make) }
    #[test]
    fn edits() { contract::edits(make) }
    #[test]
    fn invalidation() { contract::edit_invalidation(make) }
    #[test]
    #[should_panic(expected = "char-to-byte at 3")]
    fn the_contract_catches_a_stale_coordinate() {
        contract::edits(|bytes, mode| contract::Stale::new(make(bytes, mode)))
    }
    #[test]
    fn rejected() { contract::rejected_edits(make) }
    #[test]
    fn modes() {
        for bytes in [&[0xff][..], &[0xf8, 0x88, 0x80, 0x80, 0x80]] {
            assert!(Text::new(bytes).is_err(), "non-scalar encoding accepted");
        }
    }
    #[test]
    fn narrowing() { contract::narrowing(make) }
    #[test]
    fn semantics() { contract::unicode_editor_semantics(make) }
    #[test]
    fn bounded_work() { contract::bounded_unicode_conversion_work(make) }
}

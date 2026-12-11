//! Binary edge storage is not text and never validates or decodes UTF-8.
use crate::{Result, Value, coordinates::ByteOffset, text::StoreBuf};
use romacs_store::Piece;
use std::{borrow::Cow, ops::Range};
/// Non-Lisp buffer identity and modification state; contains no moving Values.
#[derive(Clone, Debug, romacs_snapshot::Snapshot)]
pub(crate) struct BufferState {
    pub(crate) name: Option<String>,
    /// The slot registering it under NAME (`#:vm2-buffer:NAME`), while live.
    pub(crate) name_slot: Option<usize>,
    /// Session-local identity in the host's window snapshots, assigned on use.
    #[snapshot(fresh)]
    pub(crate) display_id: u64,
    pub(crate) live: bool,
    pub(crate) inhibit_buffer_hooks: bool,
    /// A window has named this buffer: shown it, held it in its previous or
    /// next buffers, or in a `quit-restore` parameter (`Vm::note_window_named`).
    /// Deliberately sticky: never cleared, so a buffer once named takes the
    /// full `replace-buffer-in-windows` at its kill, a conservative choice.
    /// A kill that skips that walk for an unnamed buffer is safe only while no
    /// other Rust path makes a window name a buffer.
    pub(crate) window_named: bool,
    /// Its node in the buffer list's order (`Vm::buffer_order`), while it is
    /// in that list.
    pub(crate) order_node: Option<u32>,
    /// Shared with the buffer's indirect buffers, as GNU's MODIFF and
    /// SAVE_MODIFF are in their shared text.
    // CELL(Plain)
    pub(crate) modification: crate::indirect::Shared<crate::modification::Modification>,
    /// syntax.c's find_start_* cache, tagged with `Vm::defun_start_epoch`
    /// when this buffer wrote it: GNU keeps one cache for the last buffer.
    pub(crate) defun_start: Option<(u64, crate::syntax_scan::DefunStart)>,
    /// The terminal session this buffer shows, where it shows one.
    pub(crate) terminal: Option<u64>,
    /// GNU's `bset_update_mode_line`: advanced by `force-mode-line-update`
    /// without ALL and `set-buffer-modified-p` in this buffer, so only the
    /// headers of the windows showing it are expanded again.
    pub(crate) mode_line_tick: u64,
}
impl Default for BufferState {
    fn default() -> Self {
        Self { name: None, name_slot: None, display_id: 0, live: true, inhibit_buffer_hooks: false, window_named: false, order_node: None, modification: Default::default(), defun_start: None, terminal: None, mode_line_tick: 0 }
    }
}
impl BufferState {
    pub(crate) fn modified(&self) -> bool { self.modiff > self.save_modiff }
    pub(crate) fn record_change(&mut self, chars: bool) {
        self.modification.changed(1, chars);
    }
    pub(crate) fn record_text_change(&mut self, len: usize) {
        if len == 0 { return; }
        self.modification.changed(len, true);
    }
    pub(crate) fn kill(&mut self) { self.live = false; self.name = None; self.name_slot = None; }
    pub(crate) fn storage_bytes(&self, capacity: bool) -> usize {
        self.name.as_ref().map_or(0, |n| if capacity { n.capacity() } else { n.len() })
    }
}
impl std::ops::Deref for BufferState {
    type Target = crate::modification::Modification;
    fn deref(&self) -> &Self::Target { &*self.modification }
}
impl std::ops::DerefMut for BufferState {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut *self.modification }
}
#[derive(Clone, romacs_snapshot::Snapshot)]
// GC_PUBLIC: buffer accessors
pub(crate) struct ByteBuffer {
    pub(crate) state: BufferState,
    store: StoreBuf,
    pub syntax_table: Value,
    /// The buffer's category table; nil means the standard one (category.c).
    pub category_table: Value,
    pub(crate) case_tables: [Value; 4],
    /// The buffer's local keymap (`use-local-map'), as a text buffer's.
    pub local_keymap: Value,
    pub point: ByteOffset,
    pub restriction: Range<ByteOffset>,
    /// GNU keeps a buffer's interval tree once it had a property.
    pub had_intervals: bool,
    /// Whether an uninterned/private-obarray symbol has been stored as a property key.
    pub(crate) has_uninterned_key: bool,
    /// GNU's per-buffer variable slots (`struct buffer`, forwarded.rs).
    pub per_buffer: crate::forwarded::PerBuffer,
    /// The empty multibyte buffer, with its markers and overlays, while
    /// insert-file-contents holds it unibyte to decide the coding
    /// (fileio.c decide_coding_unwind); its anchors all stay at BEG.
    pub(crate) held: Option<Box<crate::annotations::AnnotatedBuffer>>,
    /// What a window shows of these bytes (`shown'), once one has.
    pub(crate) mirror: Option<Box<Mirror>>,
}

/// The text of a unibyte buffer as display reads it: each byte one
/// character, so its positions are the buffer's, a byte above 127 the
/// raw-byte character GNU shows as an escape. Every edit of the bytes edits
/// it, and it holds the buffer's overlays.
#[derive(Clone, romacs_snapshot::Snapshot)]
pub(crate) struct Mirror {
    text: crate::annotations::AnnotatedBuffer,
}
impl Mirror {
    /// The byte range of the mirror's text that R, of the buffer's bytes, is.
    fn range(&self, r: &Range<ByteOffset>) -> Result<Range<ByteOffset>> {
        let byte = |at: ByteOffset| self.text.byte_of_char(crate::coordinates::CharOffset(at.0));
        Ok(byte(r.start)?..byte(r.end)?)
    }
    /// As the bytes' `replace_with_bias': a replacement inserts before the
    /// markers at its end and then deletes (adjust_markers_for_replace),
    /// returning overlays left zero-sized by the deletion.
    fn replace(
        &mut self,
        r: &Range<ByteOffset>,
        inserted: &[u8],
        before_markers: bool,
    ) -> Result<Vec<romacs_store::overlays::OverlayId>> {
        let range = self.range(r)?;
        let text = crate::text::octets_to_multibyte(inserted);
        if range.is_empty() {
            self.text.replace_with_bias(range, &text, before_markers)?;
            return Ok(Vec::new());
        }
        self.text.replace_with_bias(range.end..range.end, &text, true)?;
        self.text.replace_with_bias_emptied(range, b"", false)
    }
}
/// Borrow the raw bytes of a unibyte slice.
impl ByteBuffer {
    /// Underlying store text.
    pub(crate) fn store_text(&self) -> &romacs_store::Text {
        self.store.text()
    }
    /// Underlying store buffer.
    pub(crate) fn store(&self) -> &StoreBuf {
        &self.store
    }
    /// Mutable access to the underlying store buffer.
    pub(crate) fn store_mut(&mut self) -> &mut StoreBuf {
        &mut self.store
    }
    /// Whether this buffer ever had a text property interval.
    #[inline]
    pub(crate) fn has_intervals(&self) -> bool {
        self.had_intervals || !self.store.props_is_empty()
    }
    /// Number of raw bytes stored.
    pub(crate) fn len_bytes(&self) -> usize {
        self.store.text().len_bytes()
    }
    /// Whether no bytes are stored.
    pub(crate) fn is_empty(&self) -> bool {
        self.len_bytes() == 0
    }
    /// The byte at offset AT, or None at/past EOF.
    pub(crate) fn byte_at(&self, at: usize) -> Option<u8> {
        let (bytes, start) = self.store.text().cursor().internal_bytes_at(at)?;
        bytes.get(at - start).copied()
    }
    /// Checked byte slice R.
    pub(crate) fn slice_bytes(&self, r: Range<usize>) -> Result<Cow<'_, [u8]>> {
        if r.start > r.end || r.end > self.len_bytes() {
            return Err("index out of range".into());
        }
        Ok(self.store.text().bytes(r))
    }
    /// All bytes of the buffer.
    pub(crate) fn all_bytes(&self) -> Cow<'_, [u8]> {
        self.store.text().bytes(0..self.len_bytes())
    }
    /// Contiguous bytes from AT to the end of its chunk; empty at EOF.
    pub(crate) fn chunk_from(&self, at: usize) -> &[u8] {
        crate::text::store_chunk_from(self.store.text(), at)
    }
    /// Contiguous bytes of the chunk holding the byte before END, up to END,
    /// and its start offset.
    pub(crate) fn chunk_before(&self, end: usize) -> (&[u8], usize) {
        crate::text::store_chunk_before(self.store.text(), end)
    }
    /// Apply a delete+insert edit to the underlying store.
    fn apply_store_replace(&mut self, r: Range<usize>, piece: Piece, before_markers: bool) -> Result<()> {
        let _ = crate::text::apply_store_replace(&mut self.store, r, piece, before_markers)?;
        Ok(())
    }
    /// Merge inherited sticky pairs under any own properties already on RANGE.
    pub(crate) fn prop_inherit(
        &mut self,
        range: Range<usize>,
        inherited: &[(crate::properties::Key, crate::store_val::StoreVal)],
        uninterned: bool,
    ) {
        if range.is_empty() || inherited.is_empty() {
            return;
        }
        self.had_intervals = true;
        self.has_uninterned_key |= uninterned;
        crate::store_val::merge_sticky_props(&mut self.store, range, inherited, false);
    }
    /// Put PAIRS over RANGE.
    pub(crate) fn prop_put(
        &mut self,
        range: Range<usize>,
        pairs: &[(romacs_store::Key, crate::store_val::StoreVal, romacs_store::Typed)],
        uninterned: bool,
    ) {
        if range.is_empty() || pairs.is_empty() {
            return;
        }
        self.had_intervals = true;
        self.has_uninterned_key |= uninterned;
        self.store.put_props(range, pairs);
    }
    /// Remove store KEYS over RANGE.
    pub(crate) fn prop_remove(&mut self, range: Range<usize>, keys: &[romacs_store::Key]) {
        if range.is_empty() || keys.is_empty() {
            return;
        }
        self.store.remove_props(range, keys);
    }
    /// Replace RANGE with a uniform property SET.
    pub(crate) fn prop_set(
        &mut self,
        range: Range<usize>,
        set: romacs_store::PropSet<crate::store_val::StoreVal>,
        uninterned: bool,
    ) {
        if range.is_empty() { return; }
        self.had_intervals = true;
        self.has_uninterned_key |= uninterned;
        self.store.set_prop_set(range, set);
    }
    /// Bring the mirror to the bytes, narrowing and point now.
    pub(crate) fn mirror_now(&mut self) -> Result<()> {
        if self.mirror.is_none() {
            let all = self.all_bytes();
            let text = crate::text::Text::new(&crate::text::octets_to_multibyte(&all))?;
            self.mirror = Some(Box::new(Mirror { text: text.into() }));
        }
        let (restriction, point, state) = (self.restriction.clone(), self.point, self.state.clone());
        let Some(mirror) = &mut self.mirror else { unreachable!("just built") };
        mirror.text.state = state;
        let byte = |text: &crate::annotations::AnnotatedBuffer, at: ByteOffset| text.byte_of_char(crate::coordinates::CharOffset(at.0));
        // Point may stand past ZV, where redisplay's restore leaves it as
        // GNU's does; the display copy shows it at the nearest edge.
        let point = point.clamp(restriction.start, restriction.end);
        let view = (byte(&mirror.text, restriction.start)?..byte(&mirror.text, restriction.end)?, byte(&mirror.text, point)?);
        mirror.text.set_view(view.0, view.1);
        Ok(())
    }
    /// The mirror, once a window has shown these bytes.
    pub(crate) fn shown(&self) -> Option<&crate::annotations::AnnotatedBuffer> {
        self.mirror.as_ref().map(|m| &m.text)
    }
    pub(crate) fn shown_mut(&mut self) -> Option<&mut crate::annotations::AnnotatedBuffer> {
        self.mirror.as_mut().map(|m| &mut m.text)
    }
    /// The byte at AT is now BYTE: no marker moves.
    pub(crate) fn set_byte(&mut self, at: usize, byte: u8) -> Result<()> {
        if at >= self.len_bytes() {
            return Err("index out of range".into());
        }
        let one = [byte];
        crate::text::apply_store_overwrite(&mut self.store, at..at + 1, Piece::octets(&one))?;
        self.edited(at..at + 1, 1);
        let Some(mirror) = &mut self.mirror else { return Ok(()) };
        let range = mirror.range(&(ByteOffset(at)..ByteOffset(at + 1)))?;
        mirror.text.rewrite_character(range, &crate::text::octets_to_multibyte(&one))
    }
    /// Overwrite R in place with REPLACEMENT of the same byte length: no marker moves.
    pub(crate) fn overwrite(&mut self, r: Range<ByteOffset>, replacement: &[u8]) -> Result<()> {
        if r.start > r.end || r.end.0 > self.len_bytes() {
            return Err("index out of range".into());
        }
        if replacement.len() != r.end.0 - r.start.0 {
            return Err("overwrite length differs".into());
        }
        if replacement.is_empty() {
            return Ok(());
        }
        if self.mirror.is_none() {
            crate::text::apply_store_overwrite(&mut self.store, r.start.0..r.end.0, Piece::octets(replacement))?;
            self.edited(r.start.0..r.end.0, replacement.len());
            return Ok(());
        }
        for (i, &byte) in replacement.iter().enumerate() {
            self.set_byte(r.start.0 + i, byte)?;
        }
        Ok(())
    }
    /// PIECE becomes the empty buffer's text, every marker staying at BEG.
    pub(crate) fn fill_piece(&mut self, piece: Piece) -> Result<()> {
        debug_assert!(self.is_empty());
        let len = piece.len();
        let pinned_right: Vec<romacs_store::AnchorId> = if self.store.markers().is_empty() {
            Vec::new()
        } else {
            self.store
                .markers()
                .between(0, 0)
                .into_iter()
                .filter_map(|(id, _, bias)| (bias == romacs_store::Bias::Right).then_some(id))
                .collect()
        };
        self.apply_store_replace(0..0, piece, false)?;
        for id in pinned_right {
            crate::text::apply_store_marker(&mut self.store, id, Some((0, romacs_store::Bias::Right)))?;
        }
        self.edited(0..0, len);
        self.point = ByteOffset(0);
        self.restriction = ByteOffset(0)..ByteOffset(len);
        if self.mirror.is_some() {
            let bytes = self.all_bytes().into_owned();
            if let Some(mirror) = &mut self.mirror {
                mirror.replace(&(ByteOffset(0)..ByteOffset(0)), &bytes, false)?;
            }
        }
        Ok(())
    }
    /// Empty this unibyte buffer without recording a modification and return
    /// its text as a zero-copy [`Piece`] (dropping op-log retention).
    pub(crate) fn take_piece_unmodified(&mut self) -> Result<Piece> {
        let len = self.len_bytes();
        let piece = self.store.text().to_piece();
        let markers: Vec<_> = if self.store.markers().is_empty() {
            Vec::new()
        } else {
            self.store.markers().between(0, len).into_iter().map(|(id, _, bias)| (id, bias)).collect()
        };
        self.store = StoreBuf::new(&Piece::octets(&[]), false);
        for (id, bias) in markers {
            crate::text::apply_store_marker(&mut self.store, id, Some((0, bias)))?;
        }
        self.point = ByteOffset(0);
        self.restriction = ByteOffset(0)..ByteOffset(0);
        self.had_intervals = false;
        self.has_uninterned_key = false;
        if let Some(mirror) = &mut self.mirror {
            let mlen = mirror.text.len_bytes();
            let _ = mirror.replace(&(ByteOffset(0)..ByteOffset(mlen)), &[], false);
        }
        Ok(piece)
    }
    /// BYTES become the empty buffer's text, every marker staying at BEG.
    #[cfg(test)]
    pub(crate) fn fill(&mut self, bytes: &[u8]) -> Result<()> {
        self.fill_piece(Piece::octets(bytes))
    }
    /// make_buffer_string_both with properties for R: its bytes, as a
    /// unibyte string holding R's text properties when it has any.
    pub(crate) fn text_object(&self, r: Range<ByteOffset>) -> crate::data::Object {
        let bytes = self.store.text().bytes(r.start.0..r.end.0).into_owned();
        if self.store.props_is_empty() {
            return crate::data::unibyte_object(bytes);
        }
        let props = crate::data::StringProperties::from_runs(self.store.props().slice(r.start.0..r.end.0), self.has_uninterned_key);
        if props.is_empty() {
            return crate::data::unibyte_object(bytes);
        }
        let mut string = crate::data::LispString::from_bytes(bytes, false);
        string.properties = props;
        crate::data::string_object(string)
    }
    /// A unibyte buffer holding BYTES, with STATE and PER_BUFFER.
    pub(crate) fn from_bytes(state: BufferState, per_buffer: crate::forwarded::PerBuffer, bytes: &[u8]) -> Self {
        let len = bytes.len();
        ByteBuffer {
            state,
            store: StoreBuf::new(&Piece::octets(bytes), false),
            syntax_table: Value::NIL,
            category_table: Value::NIL,
            case_tables: [Value::NIL; 4],
            local_keymap: Value::NIL,
            point: ByteOffset(0),
            restriction: ByteOffset(0)..ByteOffset(len),
            had_intervals: false,
            has_uninterned_key: false,
            per_buffer,
            held: None,
            mirror: None,
        }
    }
    /// An empty buffer's storage, with STATE.
    pub(crate) fn empty(state: BufferState, per_buffer: crate::forwarded::PerBuffer) -> Self {
        Self::from_bytes(state, per_buffer, &[])
    }
    pub fn replace(&mut self, r: Range<ByteOffset>, inserted: &[u8]) -> Result<()> {
        self.replace_with_bias(r, inserted, false)
    }
    /// Replace R with INSERTED, returning mirror overlays left zero-sized by a deletion.
    pub(crate) fn replace_emptied(
        &mut self,
        r: Range<ByteOffset>,
        inserted: &[u8],
    ) -> Result<Vec<romacs_store::overlays::OverlayId>> {
        self.replace_with_bias_emptied(r, inserted, false)
    }
    /// Replace R with INSERTED; with BEFORE_MARKERS an insertion leaves
    /// every marker at it after the new bytes, as insert-before-markers does.
    pub(crate) fn replace_with_bias(&mut self, r: Range<ByteOffset>, inserted: &[u8], before_markers: bool) -> Result<()> {
        let _ = self.replace_with_bias_emptied(r, inserted, before_markers)?;
        Ok(())
    }
    /// Replace R with INSERTED and explicit bias, returning mirror overlays left zero-sized.
    pub(crate) fn replace_with_bias_emptied(
        &mut self,
        r: Range<ByteOffset>,
        inserted: &[u8],
        before_markers: bool,
    ) -> Result<Vec<romacs_store::overlays::OverlayId>> {
        if r.start > r.end || r.end.0 > self.len_bytes() {
            return Err("index out of range".into());
        }
        if r.is_empty() && inserted.is_empty() {
            return Ok(Vec::new());
        }
        self.replace_piece_emptied(r, Piece::octets(inserted), before_markers)
    }
    /// Replace R with PIECE (unibyte); with BEFORE_MARKERS an insertion leaves
    /// every marker at it after the new bytes.
    pub(crate) fn replace_piece(&mut self, r: Range<ByteOffset>, piece: Piece, before_markers: bool) -> Result<()> {
        let _ = self.replace_piece_emptied(r, piece, before_markers)?;
        Ok(())
    }
    fn replace_piece_emptied(
        &mut self,
        r: Range<ByteOffset>,
        piece: Piece,
        before_markers: bool,
    ) -> Result<Vec<romacs_store::overlays::OverlayId>> {
        let inserted_len = piece.len();
        if r.start > r.end || r.end.0 > self.len_bytes() {
            return Err("index out of range".into());
        }
        if r.is_empty() && inserted_len == 0 {
            return Ok(Vec::new());
        }
        let changed_bytes = (r.end.0 - r.start.0).checked_add(inserted_len).ok_or("buffer too large")?;
        if r.is_empty() {
            self.apply_store_replace(r.start.0..r.end.0, piece, before_markers)?;
        } else {
            crate::text::apply_store_rewrite(&mut self.store, r.start.0..r.end.0, piece, false)?;
        }
        let shift = |p: ByteOffset| ByteOffset(if p < r.start { p.0 } else if p <= r.end { r.start.0 + inserted_len } else { p.0 - (r.end.0 - r.start.0) + inserted_len });
        self.point = shift(self.point);
        let old = self.restriction.clone();
        self.restriction = (if old.start <= r.start { old.start } else { shift(old.start) })..shift(old.end);
        self.edited(r.start.0..r.end.0, inserted_len);
        let mut emptied = Vec::new();
        if self.mirror.is_some() {
            let bytes = self.store.text().bytes(r.start.0..r.start.0 + inserted_len).into_owned();
            if let Some(mirror) = &mut self.mirror {
                emptied = mirror.replace(&r, &bytes, before_markers)?;
            }
        }
        self.state.record_text_change(changed_bytes);
        Ok(emptied)
    }
    /// The one report of every edit of the bytes, made by each editor
    /// (`replace_with_bias`, `set_byte`, `fill`) as soon as the bytes
    /// change: the bytes that were at OLD are now the INSERTED bytes from
    /// its start, as `Text::ts_record` reports a multibyte edit. It is where
    /// crash-recovery capture of unibyte text goes, as `ts_record` is for
    /// multibyte text.
    fn edited(&self, old: Range<usize>, inserted: usize) {
        debug_assert!(old.start + inserted <= self.len_bytes(), "an edit past the end: {old:?}+{inserted}");
        #[cfg(test)]
        {
            let bytes = self.store.text().bytes(old.start..old.start + inserted);
            tests::report(old, &bytes);
        }
    }
    /// insert_before_markers: INSERTED at point, after every marker there
    /// (adjust_markers_for_insert with BEFORE_MARKERS).
    #[cfg(test)]
    pub fn insert_before_markers(&mut self, inserted: &[u8]) -> Result<()> {
        let at = self.point;
        self.replace_with_bias(at..at, inserted, true)
    }
    pub(crate) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        self.visit_values_but(None, visit);
    }
    /// A live buffer's undo list is weak (`Vm::undo_round`).
    pub(crate) fn owns_undo_list(&self) -> bool {
        self.state.live
    }
    /// `visit_values`, passing over per-buffer slot SKIP.
    pub(crate) fn visit_values_but(&mut self, skip: Option<u16>, visit: &mut impl FnMut(&mut Value)) {
        visit(&mut self.syntax_table);
        visit(&mut self.category_table);
        for root in &mut self.case_tables { visit(root); }
        visit(&mut self.local_keymap);
        self.per_buffer.visit_values_but(skip, visit);
        if let Some(held) = &mut self.held { held.visit_values(visit); }
        if let Some(mirror) = &mut self.mirror { mirror.text.visit_values(visit); }
    }
    pub fn storage_bytes(&self, capacity: bool) -> usize {
        self.state.storage_bytes(capacity)
            + self.per_buffer.locals_storage_bytes(capacity)
            + self.len_bytes()
            + self.store.props().count() * 64
    }
}

#[cfg(test)]
mod tests {
    use super::{BufferState, ByteBuffer};
    use crate::{coordinates::ByteOffset, forwarded::PerBuffer};
    use std::{cell::RefCell, ops::Range};

    thread_local! {
        /// What `ByteBuffer::edited` reported on this thread.
        static REPORTS: RefCell<Vec<(Range<usize>, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn report(old: Range<usize>, inserted: &[u8]) {
        REPORTS.with(|r| r.borrow_mut().push((old, inserted.to_vec())));
    }

    /// Replaying what the editors reported onto the bytes as they were
    /// gives the bytes as they are: no editor changes them unreported.
    fn replayed(before: &[u8]) -> Vec<u8> {
        let mut bytes = before.to_vec();
        for (old, inserted) in REPORTS.with(|r| std::mem::take(&mut *r.borrow_mut())) {
            bytes.splice(old, inserted);
        }
        bytes
    }

    #[test]
    fn every_edit_of_the_bytes_is_reported() {
        type Editor = fn(&mut ByteBuffer);
        /// What an editor must report: (OLD, INSERTED).
        type Report = (Range<usize>, &'static [u8]);
        let edits: [(Editor, Report); 5] = [
            (|b| b.fill(b"abc\xffdef").unwrap(), (0..0, b"abc\xffdef")),
            (|b| b.set_byte(1, 0x80).unwrap(), (1..2, b"\x80")),
            (|b| b.replace(ByteOffset(2)..ByteOffset(5), b"\x00\x01").unwrap(), (2..5, b"\x00\x01")),
            (|b| b.replace(ByteOffset(0)..ByteOffset(1), b"").unwrap(), (0..1, b"")),
            (|b| { b.point = ByteOffset(2); b.insert_before_markers(b"zz").unwrap(); }, (2..2, b"zz")),
        ];
        for mirrored in [false, true] {
            let mut b = ByteBuffer::empty(BufferState::default(), PerBuffer::default());
            if mirrored { b.mirror_now().unwrap(); }
            REPORTS.with(|r| r.borrow_mut().clear());
            for (edit, (old, inserted)) in &edits {
                let before = b.all_bytes().into_owned();
                edit(&mut b);
                let reports = REPORTS.with(|r| r.borrow().clone());
                assert_eq!(reports, [(old.clone(), inserted.to_vec())], "mirrored: {mirrored}");
                assert_eq!(replayed(&before), b.all_bytes().as_ref(), "mirrored: {mirrored}");
            }
            assert_eq!(b.all_bytes().as_ref(), b"\x80\x00zz\x01ef");
        }
    }
}

//! The one way into a buffer's text: `Vm::text` reads it, `Vm::text_mut`
//! changes it. A multibyte buffer (`AnnotatedBuffer`) and a unibyte one
//! (`ByteBuffer`, whose bytes are its characters) answer the same questions
//! here, so a caller never matches on the two kinds. This path is where the
//! buffer store (`romacs-store`) will go in: callers that go through it do not
//! change when the storage underneath does.
use crate::{
    Result, Value, Vm,
    annotations::AnnotatedBuffer,
    bytes::{BufferState, ByteBuffer},
    coordinates::{ByteOffset, CharOffset},
    data::{self, Object},
    text::{Found, Newlines},
};
use std::borrow::Cow;
use std::ops::Range;

/// Text extracted from a buffer during `decide_coding_unwind`.
pub(crate) enum TakenBufferText {
    Unibyte(romacs_store::Piece),
    Multibyte(Vec<u8>),
}

/// A buffer's text, read.
#[derive(Clone, Copy)]
pub(crate) enum TextRef<'a> {
    Multibyte(&'a AnnotatedBuffer),
    Unibyte(&'a ByteBuffer),
}

/// A buffer's text, to change.
pub(crate) enum TextMut<'a> {
    Multibyte(&'a mut AnnotatedBuffer),
    Unibyte(&'a mut ByteBuffer),
}

impl<'a> TextRef<'a> {
    /// OBJECT's text, when it is a buffer.
    pub(crate) fn of(object: &'a Object) -> Result<Self> {
        match object {
            Object::Buffer(b) => Ok(Self::Multibyte(b)),
            Object::ByteBuffer(b) => Ok(Self::Unibyte(b)),
            _ => Err("buffer required".into()),
        }
    }
    /// Underlying store text.
    pub(crate) fn store_text(self) -> &'a romacs_store::Text {
        match self {
            Self::Multibyte(b) => b.store_text(),
            Self::Unibyte(b) => b.store_text(),
        }
    }
    /// The buffer's store markers.
    pub(crate) fn markers(self) -> &'a romacs_store::anchors::Anchors {
        match self {
            Self::Multibyte(b) => b.store().markers(),
            Self::Unibyte(b) => b.store().markers(),
        }
    }
    /// Whether the buffer holds multibyte text.
    pub(crate) fn multibyte(self) -> bool {
        matches!(self, Self::Multibyte(_))
    }
    /// Point, as a byte offset.
    pub(crate) fn point(self) -> ByteOffset {
        match self {
            Self::Multibyte(b) => b.point,
            Self::Unibyte(b) => b.point,
        }
    }
    /// The accessible text (BEGV..ZV), as byte offsets.
    pub(crate) fn accessible(self) -> Range<ByteOffset> {
        match self {
            Self::Multibyte(b) => b.accessible(),
            Self::Unibyte(b) => b.restriction.clone(),
        }
    }
    /// The text's length in bytes (`Z_BYTE` - 1).
    pub(crate) fn len_bytes(self) -> usize {
        self.store_text().len_bytes()
    }
    /// The text's length in characters (Z - 1).
    pub(crate) fn len_chars(self) -> usize {
        self.store_text().len_chars()
    }
    /// The character offset of byte offset AT.
    pub(crate) fn char_of_byte(self, at: ByteOffset) -> Result<CharOffset> {
        match self {
            Self::Multibyte(b) => b.char_of_byte(at),
            Self::Unibyte(_) => Ok(CharOffset(at.0)),
        }
    }
    /// The byte offset of character offset AT.
    pub(crate) fn byte_of_char(self, at: CharOffset) -> Result<ByteOffset> {
        match self {
            Self::Multibyte(b) => b.byte_of_char(at),
            Self::Unibyte(_) => Ok(ByteOffset(at.0)),
        }
    }
    /// The Lisp position (a character position from 1) of byte offset AT.
    pub(crate) fn position(self, at: ByteOffset) -> Result<i64> {
        i64::try_from(self.char_of_byte(at)?.0)
            .map(|c| c + 1)
            .map_err(|_| "buffer too large".into())
    }
    /// PT: point as a Lisp position.
    pub(crate) fn pt(self) -> Result<i64> {
        self.position(self.point())
    }
    /// BEGV and ZV: the accessible text's bounds as Lisp positions.
    pub(crate) fn bounds(self) -> Result<(i64, i64)> {
        let r = self.accessible();
        Ok((self.position(r.start)?, self.position(r.end)?))
    }
    /// Z: the end of the whole text as a Lisp position.
    pub(crate) fn z(self) -> Result<i64> {
        i64::try_from(self.len_chars())
            .map(|n| n + 1)
            .map_err(|_| "buffer too large".into())
    }

    /// The buffer's identity and modification counts.
    pub(crate) fn state(self) -> &'a BufferState {
        match self {
            Self::Multibyte(b) => &b.state,
            Self::Unibyte(b) => &b.state,
        }
    }

    /// Whether byte offset AT starts a character (the end included).
    pub(crate) fn is_boundary(self, at: ByteOffset) -> bool {
        match self {
            Self::Multibyte(b) => b.boundary(at).is_ok(),
            Self::Unibyte(b) => at.0 <= b.len_bytes(),
        }
    }

    /// Character code at byte offset AT, or None at the end.
    pub(crate) fn char_at(self, at: ByteOffset) -> Result<Option<i64>> {
        match self {
            Self::Multibyte(b) => b.character_at(at),
            Self::Unibyte(b) => Ok(b.byte_at(at.0).map(i64::from)),
        }
    }

    /// Character code at 0-based character offset AT, or None past the end.
    pub(crate) fn char_of_char(self, at: CharOffset) -> Result<Option<u32>> {
        match self {
            Self::Multibyte(b) => b.character_of_char(at),
            Self::Unibyte(b) => Ok(b.byte_at(at.0).map(u32::from)),
        }
    }

    /// Byte offset where the character ending at byte AT starts; 0 at 0.
    pub(crate) fn char_start_before(self, at: usize) -> usize {
        match self {
            Self::Multibyte(b) => b.char_start_before(at),
            Self::Unibyte(_) => at.saturating_sub(1),
        }
    }

    /// Character code immediately before byte offset AT, or None at 0.
    pub(crate) fn char_before(self, at: ByteOffset) -> Result<Option<i64>> {
        if at.0 == 0 {
            return Ok(None);
        }
        self.char_at(ByteOffset(self.char_start_before(at.0)))
    }

    /// Whether byte offset AT holds a newline byte (`\n`).
    pub(crate) fn newline_at(self, at: usize) -> bool {
        match self {
            Self::Multibyte(b) => b.newline_at(at),
            Self::Unibyte(b) => b.byte_at(at) == Some(b'\n'),
        }
    }

    /// Lower decoded file BYTES (internal multibyte when MULTIBYTE, else octets)
    /// into a store Piece compatible with this buffer's mode.
    pub(crate) fn piece_from_bytes(self, bytes: &[u8], multibyte: bool) -> Result<romacs_store::Piece> {
        if !self.multibyte() {
            if multibyte {
                return Err("multibyte text for a unibyte buffer".into());
            }
            return Ok(romacs_store::Piece::octets(bytes));
        }
        if !multibyte {
            return Ok(romacs_store::Piece::raw_multibyte(bytes));
        }
        romacs_store::Piece::internal(bytes).map_err(|unheld| {
            let pos = self.char_of_byte(self.point()).map_or(0, |c| c.0) + 1;
            crate::text::unheld_message(unheld, pos)
        })
    }

    /// Number of newlines before byte AT (0-based line index).
    pub(crate) fn line_of_byte(self, at: ByteOffset) -> Result<usize> {
        if !self.is_boundary(at) {
            return Err("index out of range".into());
        }
        Ok(self.store_text().line_of_byte(at.0))
    }

    /// Byte offset where 0-based line LINE starts; error past the last line (multibyte) or end (unibyte).
    pub(crate) fn byte_of_line(self, line: usize) -> Result<ByteOffset> {
        if self.multibyte() && line >= self.store_text().len_lines() {
            return Err("index out of range".into());
        }
        Ok(ByteOffset(self.store_text().byte_of_line(line)))
    }

    /// GNU internal bytes of checked character-boundary byte range R.
    pub(crate) fn internal_bytes(self, r: Range<ByteOffset>) -> Result<Cow<'a, [u8]>> {
        match self {
            Self::Multibyte(b) => b.internal(r),
            Self::Unibyte(b) => b.slice_bytes(r.start.0..r.end.0),
        }
    }

    /// Whole buffer in GNU internal bytes without populating a flat cache.
    pub(crate) fn all_internal_bytes(self) -> Cow<'a, [u8]> {
        self.internal_bytes(ByteOffset(0)..ByteOffset(self.len_bytes()))
            .unwrap_or(Cow::Borrowed(&[]))
    }

    /// Visit chunks of byte range R in GNU internal bytes; stops early if VISIT returns false.
    pub(crate) fn for_each_chunk<E>(
        self,
        r: Range<usize>,
        mut visit: impl FnMut(&[u8], usize) -> std::result::Result<bool, E>,
    ) -> std::result::Result<bool, E> {
        let end = r.end.min(self.len_bytes());
        let start = r.start.min(end);
        if start == end {
            return Ok(true);
        }
        let text = self.store_text();
        let Ok(chunks) = text.chunks(start..end) else {
            return visit(&text.bytes(start..end), start);
        };
        let multi = self.multibyte();
        for (slice, at) in chunks {
            let keep = match slice {
                romacs_store::Slice::Utf8(s) => visit(s.as_bytes(), at)?,
                romacs_store::Slice::Verbatim(b) => visit(b, at)?,
                romacs_store::Slice::Raw(raw) if !multi => visit(raw, at)?,
                romacs_store::Slice::Raw(raw) => visit(&crate::text::octets_to_multibyte(raw), at)?,
            };
            if !keep {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Character codes of checked byte range R, promoting unibyte bytes >= 128
    /// to raw-byte characters (`make_char_multibyte`).
    pub(crate) fn char_codes(self, r: Range<ByteOffset>) -> Result<Vec<u32>> {
        match self {
            Self::Multibyte(b) => {
                let chars = b.char_of_byte(r.end)?.0 - b.char_of_byte(r.start)?.0;
                let bytes = b.internal(r)?;
                Ok(crate::lstring::StrView { bytes: &bytes, chars, multibyte: true }.chars().collect())
            }
            Self::Unibyte(b) => Ok(b
                .slice_bytes(r.start.0..r.end.0)?
                .iter()
                .map(|&c| if c < 0x80 { u32::from(c) } else { u32::from(c) + crate::lstring::BYTE8_OFFSET })
                .collect()),
        }
    }

    /// Borrow a single chunk starting at byte AT (up to the chunk's end); empty at EOF.
    pub(crate) fn chunk_from(self, at: usize) -> &'a [u8] {
        crate::text::store_chunk_from(self.store_text(), at)
    }
}

impl Newlines for TextRef<'_> {
    fn next_newline(&self, from: usize, to: usize) -> Option<usize> {
        self.store_text().next_newline(from, to)
    }
    fn previous_newline(&self, from: usize, to: usize) -> Option<usize> {
        self.store_text().previous_newline(from, to)
    }
    fn newlines_after(&self, from: usize, to: usize, count: usize) -> Found {
        self.store_text().newlines_after(from, to, count)
    }
    fn newlines_before(&self, from: usize, to: usize, count: usize) -> Found {
        self.store_text().newlines_before(from, to, count)
    }
}

impl<'a> TextMut<'a> {
    /// OBJECT's text, to change, when it is a buffer.
    pub(crate) fn of(object: &'a mut Object) -> Result<Self> {
        match object {
            Object::Buffer(b) => Ok(Self::Multibyte(b)),
            Object::ByteBuffer(b) => Ok(Self::Unibyte(b)),
            _ => Err("buffer required".into()),
        }
    }
    /// The same text, read.
    pub(crate) fn read(&self) -> TextRef<'_> {
        match self {
            Self::Multibyte(b) => TextRef::Multibyte(b),
            Self::Unibyte(b) => TextRef::Unibyte(b),
        }
    }
    /// Put point at byte offset AT, which the caller has checked.
    pub(crate) fn set_point(&mut self, at: ByteOffset) {
        match self {
            Self::Multibyte(b) => b.point = at,
            Self::Unibyte(b) => b.point = at,
        }
    }
    /// Put point at AT, clipped to the accessible text, as `goto-char` does.
    pub(crate) fn set_point_clipped(&mut self, at: ByteOffset) {
        let r = self.read().accessible();
        self.set_point(at.clamp(r.start, r.end));
    }
    /// Narrow to R, byte offsets within the text, clipping point to it.
    pub(crate) fn narrow(&mut self, r: Range<ByteOffset>) -> Result<()> {
        match self {
            Self::Multibyte(b) => b.narrow(r),
            Self::Unibyte(b) if r.start > r.end || r.end.0 > b.len_bytes() => Err("index out of range".into()),
            Self::Unibyte(b) => {
                b.point = b.point.clamp(r.start, r.end);
                b.restriction = r;
                Ok(())
            }
        }
    }
    /// Remove the narrowing: the whole text is accessible.
    pub(crate) fn widen(&mut self) {
        match self {
            Self::Multibyte(b) => b.widen(),
            Self::Unibyte(b) => b.restriction = ByteOffset(0)..ByteOffset(b.len_bytes()),
        }
    }
    /// The buffer's mutable identity and modification counts.
    pub(crate) fn state_mut(&mut self) -> &mut BufferState {
        match self {
            Self::Multibyte(b) => &mut b.state,
            Self::Unibyte(b) => &mut b.state,
        }
    }
    /// Place or move marker ID at byte POS with BIAS in this buffer's store.
    pub(crate) fn set_marker(&mut self, id: romacs_store::AnchorId, pos: usize, bias: romacs_store::Bias) -> Result<()> {
        match self {
            Self::Multibyte(b) => crate::text::apply_store_marker(b.store_mut(), id, Some((pos, bias))),
            Self::Unibyte(b) => crate::text::apply_store_marker(b.store_mut(), id, Some((pos, bias))),
        }
    }
    /// Detach marker ID from this buffer's store, returning its last byte offset.
    pub(crate) fn remove_marker(&mut self, id: romacs_store::AnchorId) -> Option<usize> {
        match self {
            Self::Multibyte(b) => b.store_mut().remove_marker(id),
            Self::Unibyte(b) => b.store_mut().remove_marker(id),
        }
    }
    /// Replace byte range R with INSERTED (GNU internal bytes for multibyte,
    /// raw octets for unibyte).
    pub(crate) fn replace(&mut self, r: Range<ByteOffset>, inserted: &[u8]) -> Result<()> {
        match self {
            Self::Multibyte(b) => b.replace(r, inserted),
            Self::Unibyte(b) => b.replace(r, inserted),
        }
    }
    /// Replace byte range R with INSERTED, returning overlays left zero-sized by any deletion.
    pub(crate) fn replace_emptied(
        &mut self,
        r: Range<ByteOffset>,
        inserted: &[u8],
    ) -> Result<Vec<romacs_store::overlays::OverlayId>> {
        match self {
            Self::Multibyte(b) => b.replace_emptied(r, inserted),
            Self::Unibyte(b) => b.replace_emptied(r, inserted),
        }
    }
    /// Replace byte range R with a pre-built store PIECE.
    pub(crate) fn replace_piece(&mut self, r: Range<ByteOffset>, piece: romacs_store::Piece) -> Result<()> {
        match self {
            Self::Multibyte(b) => b.replace_piece_with_bias(r, piece, false),
            Self::Unibyte(b) => b.replace_piece(r, piece, false),
        }
    }
    /// Replace R with INSERTED; with BEFORE_MARKERS an insertion leaves
    /// every marker at it after the new bytes.
    pub(crate) fn replace_with_bias(
        &mut self,
        r: Range<ByteOffset>,
        inserted: &[u8],
        before_markers: bool,
    ) -> Result<()> {
        match self {
            Self::Multibyte(b) => b.replace_with_bias(r, inserted, before_markers),
            Self::Unibyte(b) => b.replace_with_bias(r, inserted, before_markers),
        }
    }
    /// Replace R with INSERTED and explicit bias, returning overlays left zero-sized by any deletion.
    pub(crate) fn replace_with_bias_emptied(
        &mut self,
        r: Range<ByteOffset>,
        inserted: &[u8],
        before_markers: bool,
    ) -> Result<Vec<romacs_store::overlays::OverlayId>> {
        match self {
            Self::Multibyte(b) => b.replace_with_bias_emptied(r, inserted, before_markers),
            Self::Unibyte(b) => b.replace_with_bias_emptied(r, inserted, before_markers),
        }
    }
    /// Overwrite byte range R in place with REPLACEMENT of the same byte length:
    /// point, markers and text properties stay put.
    pub(crate) fn overwrite(&mut self, r: Range<ByteOffset>, replacement: &[u8]) -> Result<()> {
        match self {
            Self::Multibyte(b) => b.overwrite(r, replacement),
            Self::Unibyte(b) => b.overwrite(r, replacement),
        }
    }
    /// Overwrite byte range R in place where characters move (e.g. transpose-regions).
    pub(crate) fn overwrite_moving(&mut self, r: Range<ByteOffset>, replacement: &[u8]) -> Result<()> {
        match self {
            Self::Multibyte(b) => b.overwrite_moving(r, replacement),
            Self::Unibyte(b) => b.overwrite(r, replacement),
        }
    }
    /// Rewrite one character at byte range R with REPLACEMENT, keeping its properties.
    pub(crate) fn rewrite_character(&mut self, r: Range<ByteOffset>, replacement: &[u8]) -> Result<()> {
        match self {
            Self::Multibyte(b) => b.rewrite_character(r, replacement),
            Self::Unibyte(b) if r.end.0 - r.start.0 == 1 && replacement.len() == 1 => {
                b.set_byte(r.start.0, replacement[0])
            }
            Self::Unibyte(b) => b.replace(r, replacement),
        }
    }
    /// Fast plain UTF-8 insertion at point when no properties/overlays apply;
    /// returns false to fall back to the general path.
    pub(crate) fn insert_utf8_at_point(&mut self, s: &str, before_markers: bool) -> bool {
        match self {
            Self::Multibyte(b) => b.insert_utf8_at_point(s, before_markers),
            Self::Unibyte(_) => false,
        }
    }
    /// Fast quiet UTF-8 append for `threaded::quiet_append`; returns false to fall back.
    pub(crate) fn quiet_insert_utf8(&mut self, s: &str, before_markers: bool) -> bool {
        match self {
            Self::Multibyte(b) => b.quiet_insert_utf8(s, before_markers),
            Self::Unibyte(_) => false,
        }
    }
    /// Fill an empty unibyte buffer with raw BYTES, leaving point and markers at BEG.
    pub(crate) fn fill_raw(&mut self, bytes: &[u8]) -> Result<()> {
        self.fill_raw_piece(romacs_store::Piece::octets(bytes))
    }
    /// Fill an empty unibyte buffer with a unibyte store PIECE, leaving point
    /// and markers at BEG.
    pub(crate) fn fill_raw_piece(&mut self, piece: romacs_store::Piece) -> Result<()> {
        let Self::Unibyte(b) = self else {
            return Err("unibyte buffer required".into());
        };
        b.fill_piece(piece)
    }
    /// Widen and empty the buffer without recording a modification or flattening text.
    pub(crate) fn clear_unmodified(&mut self) -> Result<()> {
        let len = self.read().len_bytes();
        match self {
            Self::Unibyte(b) => {
                let state = b.state.clone();
                b.restriction = ByteOffset(0)..ByteOffset(len);
                b.replace(ByteOffset(0)..ByteOffset(len), &[])?;
                b.state = state;
            }
            Self::Multibyte(t) => {
                let modification = *t.state.modification;
                t.widen();
                let edited = t.replace(ByteOffset(0)..ByteOffset(len), &[]);
                *t.state.modification = modification;
                edited?;
            }
        }
        Ok(())
    }
    /// Empty the buffer without recording a modification and return either a
    /// zero-copy unibyte `Piece` or owned multibyte internal bytes.
    pub(crate) fn take_piece_or_internal(&mut self) -> Result<TakenBufferText> {
        match self {
            Self::Unibyte(b) => Ok(TakenBufferText::Unibyte(b.take_piece_unmodified()?)),
            Self::Multibyte(_) => {
                let len = self.read().len_bytes();
                let bytes = self.read().internal_bytes(ByteOffset(0)..ByteOffset(len))?.into_owned();
                self.clear_unmodified()?;
                Ok(TakenBufferText::Multibyte(bytes))
            }
        }
    }
}

impl Vm {
    /// BUFFER's text, read.
    pub(crate) fn text(&self, buffer: Value) -> Result<TextRef<'_>> {
        TextRef::of(self.object(buffer)?)
    }
    /// BUFFER's text, to change.
    pub(crate) fn text_mut(&mut self, buffer: Value) -> Result<TextMut<'_>> {
        TextMut::of(self.object_mut(buffer)?)
    }
    /// The text of the buffer at INDEX in the object table.
    pub(crate) fn text_at(&self, index: usize) -> Result<TextRef<'_>> {
        TextRef::of(&self.objects[index])
    }
    /// The text of the buffer at INDEX in the object table, to change.
    pub(crate) fn text_at_mut(&mut self, index: usize) -> Result<TextMut<'_>> {
        TextMut::of(self.objects.entry_mut(index))
    }
    /// The current buffer's text, read.
    pub(crate) fn current_text(&mut self) -> Result<TextRef<'_>> {
        let index = self.buffer_index()?;
        self.text_at(index)
    }
    /// The current buffer's text, to change.
    pub(crate) fn current_text_mut(&mut self) -> Result<TextMut<'_>> {
        let index = self.buffer_index()?;
        self.text_at_mut(index)
    }
    /// Byte range R of buffer INDEX as a Lisp string object, keeping text
    /// properties when WITH_PROPERTIES is true.
    pub(crate) fn text_substring_object(
        &mut self,
        index: usize,
        r: Range<ByteOffset>,
        with_properties: bool,
    ) -> Result<Object> {
        enum Made {
            Boxed(data::LispString),
            Direct(Object),
        }
        let made = match self.text_at(index)? {
            TextRef::Multibyte(t) if with_properties => Made::Boxed(t.lisp_string(r)?),
            TextRef::Multibyte(t) => Made::Boxed(data::LispString::from_bytes(
                t.internal(r)?.into_owned(),
                true,
            )),
            TextRef::Unibyte(b) => {
                if r.start > r.end || r.end.0 > b.len_bytes() {
                    return Err("index out of range".into());
                }
                if with_properties {
                    Made::Direct(b.text_object(r))
                } else {
                    Made::Direct(data::unibyte_object(b.slice_bytes(r.start.0..r.end.0)?.into_owned()))
                }
            }
        };
        Ok(match made {
            Made::Boxed(s) => self.string_object(s),
            Made::Direct(o) => o,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::Vm;

    fn eval(form: &str) -> String {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let value = vm.eval_source_raw(form).unwrap();
        vm.display(value).unwrap()
    }

    /// `set-window-buffer` takes the buffer's point, and `widen` restores
    /// the whole text, the same in a multibyte and a unibyte buffer.
    #[test]
    fn window_point_and_widen_agree_across_kinds() {
        let form = "(mapcar (lambda (multi)
          (with-temp-buffer
            (set-buffer-multibyte multi)
            (insert (if multi \"aéλz\" (unibyte-string 97 233 255 122)))
            (narrow-to-region 2 4)
            (goto-char 3)
            (set-window-buffer (selected-window) (current-buffer))
            (let ((p (window-point)))
              (widen)
              (list enable-multibyte-characters p (point) (point-min) (point-max)))))
        '(t nil))";
        assert_eq!(eval(form), "((t 3 3 1 5) (nil 3 3 1 5))");
    }

    /// Narrowing, point clipping, the motion edges, `save-restriction`,
    /// skipping and searching move point the same in both kinds.
    #[test]
    fn narrowing_and_motion_agree_across_kinds() {
        let form = "(mapcar (lambda (multi)
          (with-temp-buffer
            (set-buffer-multibyte multi)
            (insert (if multi \"aéλz\" (unibyte-string 97 233 255 122)))
            (list enable-multibyte-characters
                  (progn (narrow-to-region 4 2) (list (point) (point-min) (point-max)))
                  (progn (goto-char 1) (point))
                  (condition-case e (forward-char 5) (error (car e))) (point)
                  (save-restriction (widen) (list (point-min) (point-max)))
                  (list (point-min) (point-max))
                  (progn (goto-char 2) (skip-chars-forward \"^z\") (point))
                  (progn (widen) (goto-char 1) (re-search-forward \"z\" nil t) (point)))))
        '(t nil))";
        assert_eq!(eval(form), "((t (4 2 4) 2 end-of-buffer 4 (1 5) (2 4) 4 5) (nil (4 2 4) 2 end-of-buffer 4 (1 5) (2 4) 4 5))");
    }

    /// Point, markers and narrowing through `save-excursion`, the motion
    /// edges and `widen`, in a multibyte buffer.
    #[test]
    fn point_and_narrowing_round_trip() {
        let form = "(with-temp-buffer
          (insert \"aéλz\")
          (goto-char 2)
          (let ((m (copy-marker 4)))
            (save-excursion (goto-char 1) (insert \"Q\") (narrow-to-region 4 6))
            (list (point) (marker-position m)
                  (condition-case e (backward-char) (error (car e))) (point)
                  (condition-case e (forward-char 3) (error (car e))) (point)
                  (progn (widen) (list (point-min) (point-max))))))";
        assert_eq!(eval(form), "(4 5 beginning-of-buffer 4 end-of-buffer 6 (1 6))");
    }

    /// Reads and edits through `TextRef`/`TextMut` agree across multibyte and
    /// unibyte buffers, including raw bytes, markers, overwrites and transposes.
    #[test]
    fn reads_and_edits_agree_across_kinds() {
        let form = "(mapcar (lambda (multi)
          (with-temp-buffer
            (set-buffer-multibyte multi)
            (insert (if multi \"ab\\ncd\\n\" (unibyte-string 97 98 10 99 100 10)))
            (goto-char 3)
            (let ((m (copy-marker 3)))
              (insert-before-markers \"!\")
              (subst-char-in-region 1 (point-max) ?b ?B)
              (upcase-region 5 7)
              (transpose-regions 1 3 5 7)
              (delete-region 3 4)
              (list enable-multibyte-characters
                    (buffer-string)
                    (point)
                    (marker-position m)
                    (char-after 1)
                    (char-before 5)
                    (line-number-at-pos (point-max))))))
        '(t nil))";
        assert_eq!(
            eval(form),
            "((t \"CD\\naB\\n\" 3 3 67 97 3) (nil \"CD\\naB\\n\" 3 3 67 97 3))"
        );
    }
}

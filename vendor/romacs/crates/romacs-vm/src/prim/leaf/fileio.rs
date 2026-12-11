//! The current buffer's text, for `prims/fileio.rs` (`insert-file-contents',
//! `write-region'). A child of `prim::leaf`, so it may read `Leaf`'s private
//! `vm`; nothing here can reach a collection point.
//!
//! Every accessor copies data out (owned bytes, plain integers), so no borrowed
//! heap reference crosses an allocation. Buffer TEXT is not a Lisp object: the
//! inserted characters live in the buffer's rope, which the collector does not
//! move. The only Lisp objects the file primitives keep are the strings they
//! store in per-buffer variables (`buffer-file-name`), which the buffer's own
//! `visit_values` traces (forwarded.rs COLLECTOR CONTRACT).
use super::*;
use crate::coordinates::ByteOffset;
use crate::properties::Key;
mod stream;

/// Extract `VisitedModtime` from OS file metadata.
pub(crate) fn metadata_modtime(meta: &std::fs::Metadata) -> crate::forwarded::VisitedModtime {
    use std::os::unix::fs::MetadataExt;
    crate::forwarded::VisitedModtime::Known {
        seconds: meta.mtime(),
        nanos: meta.mtime_nsec(),
        size: Some(meta.len()),
    }
}

/// Stat PATH and classify its current `VisitedModtime`.
pub(crate) fn stat_modtime(path: &std::path::Path) -> crate::forwarded::VisitedModtime {
    match crate::host::metadata(path) {
        Ok(meta) => metadata_modtime(&meta),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => {
            crate::forwarded::VisitedModtime::Missing
        }
        Err(_) => crate::forwarded::VisitedModtime::Unknown,
    }
}

/// Compare a buffer's recorded `VisitedModtime` against PATH on disk, matching
/// GNU `verify-visited-file-modtime` (fileio.c:6121).
pub(crate) fn visited_modtime_matches(state: crate::forwarded::VisitedModtime, path: &std::path::Path) -> bool {
    let actual = stat_modtime(path);
    match (state, actual) {
        (
            crate::forwarded::VisitedModtime::Known { seconds: s, nanos: n, size },
            crate::forwarded::VisitedModtime::Known { seconds, nanos, size: actual_size },
        ) => s == seconds && n == nanos && (size.is_none() || size == actual_size),
        _ => state == actual,
    }
}

/// What GNU's insert/write code reads about `current_buffer` before it acts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferShape {
    /// Unibyte (`enable-multibyte-characters` nil): a VM2 `ByteBuffer`.
    pub unibyte: bool,
    /// `BEG == Z`: the whole buffer, ignoring narrowing, is empty.
    pub empty: bool,
    /// BEGV and ZV as 1-based character positions.
    pub begv: i64,
    pub zv: i64,
    /// Z, 1-based: one past the last character of the widened buffer.
    pub z: i64,
}

/// Move all byte-0 markers between empty buffers when toggling multibyte mode.
fn move_empty_markers(
    from: &mut crate::text::StoreBuf,
    to: &mut crate::text::StoreBuf,
    remove: bool,
) -> std::result::Result<(), Fault> {
    let markers: Vec<_> = from.markers().in_range(0, 0).into_iter()
        .filter_map(|id| Some((id, from.markers().bias(id)?)))
        .collect();
    for (id, bias) in markers {
        if remove {
            let _ = crate::text::apply_store_marker(from, id, None);
        }
        crate::text::apply_store_marker(to, id, Some((0, bias))).map_err(Fault::Error)?;
    }
    Ok(())
}

impl Leaf<'_> {
    /// Whether the regexp cache already establishes a file name pattern's validity.
    #[inline]
    pub fn file_name_pattern_cached(&self, pattern: Value) -> bool {
        self.vm.file_name_pattern_cached(pattern)
    }

    /// A non-evaluating regexp search: GNU file-name handler selection must
    /// neither fold case nor overwrite the caller's match data.
    pub fn file_name_match(&mut self, pattern: Value, string: Value) -> std::result::Result<Option<usize>, Fault> {
        self.vm.file_name_match(pattern, string)
    }

    /// Case-sensitive regexp search without touching match data, on the
    /// ordinary regexp cache (for `directory-files` filters, so they do not
    /// evict `file-name-handler-alist` patterns from `FileNamePatterns`).
    pub fn string_match_case_sensitive_no_data(&mut self, pattern: Value, string: Value) -> std::result::Result<Option<usize>, Fault> {
        self.vm.string_match_no_data(pattern, string, crate::regexp::Translation::None, None)
    }

    /// BUFFER's visited modtime state and its `buffer-file-name' string.
    pub fn fileio_modtime(&mut self, buffer: Value) -> std::result::Result<(crate::forwarded::VisitedModtime, Option<Value>), Fault> {
        let current = self.current_buffer()?;
        let target = if buffer == Value::NIL { current } else { buffer };
        let index = target.index(0).ok().and_then(|i| i.checked_sub(1))
            .filter(|&i| matches!(self.vm.objects.get(i), Some(data::Object::Buffer(_) | data::Object::ByteBuffer(_))))
            .ok_or_else(|| Fault::Wrong("bufferp", target))?;
        let state = match &self.vm.objects[index] {
            data::Object::Buffer(b) => b.per_buffer.1,
            data::Object::ByteBuffer(b) => b.per_buffer.1,
            _ => unreachable!(),
        };
        // T1 leaf: no callbacks or collection. Restore even on variable errors.
        self.vm.set_buffer_cell(target);
        let symbol = self.intern("buffer-file-name");
        let filename = self.variable_value(symbol).map(|v| v.filter(|&v| matches!(self.kind(v), Kind::String | Kind::Bytes)));
        self.vm.set_buffer_cell(current);
        Ok((state, filename?))
    }

    pub fn fileio_set_modtime(&mut self, state: crate::forwarded::VisitedModtime) -> std::result::Result<(), Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        match self.vm.objects.entry_mut(index) {
            data::Object::Buffer(b) => b.per_buffer.1 = state,
            data::Object::ByteBuffer(b) => b.per_buffer.1 = state,
            _ => unreachable!(),
        }
        Ok(())
    }

    pub fn file_visits(&self) -> Vec<(Value, Vec<u8>, Option<(u64, u64)>, Option<Vec<u8>>)> {
        self.vm.file_visits()
    }
    pub fn visit_truename(&self, buffer: Value) -> Option<Vec<u8>> {
        self.vm.visit_truename(buffer)
    }
    pub fn visit_with_truename(&self, truename: &std::path::Path) -> Option<Value> {
        self.vm.visit_with_truename(truename)
    }

    /// FILE's writes forced to disk.
    pub fn fileio_sync_output(&mut self, file: &std::fs::File) -> std::io::Result<()> {
        // HOST(escape): forces a file's writes to disk: no inverse
        file.sync_all()
    }

    /// FILE closed.
    pub fn fileio_close_output(&mut self, file: std::fs::File) -> std::io::Result<()> {
        crate::host::close_file(file)
    }

    /// GNU `Fcurrent_buffer`, creating VM2's lazy `*scratch*` like every
    /// buffer primitive does.
    pub fn current_buffer(&mut self) -> std::result::Result<Value, Fault> {
        self.vm.buffer_index().map_err(Fault::Error)?;
        Ok(self.vm.buffer_cell())
    }

    pub fn buffer_shape(&mut self) -> std::result::Result<BufferShape, Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let shape = |text: crate::text_access::TextRef<'_>| -> crate::Result<BufferShape> {
            let (begv, zv) = text.bounds()?;
            Ok(BufferShape {
                unibyte: !text.multibyte(),
                empty: text.len_bytes() == 0,
                begv,
                zv,
                z: text.z()?,
            })
        };
        self.vm.text_at(index).and_then(shape).map_err(Fault::Error)
    }

    /// GNU textget: direct property, category fallback, then defaults. Values
    /// are copied out of the rope before interning can grow VM storage.
    fn fileio_text_property(&mut self, at: ByteOffset, key: Key) -> std::result::Result<Value, Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let data::Object::Buffer(t) = &self.vm.objects[index] else { return Ok(Value::NIL) };
        let props_at = t.store().props_ref_at(at.0).map(|(s, _)| s);
        let direct = props_at.and_then(|s| s.get(crate::store_val::store_key(key))).map(|p| self.vm.store_pool.resolve(&p.value));
        let category = props_at
            .and_then(|s| s.get(crate::store_val::store_key(Key::CATEGORY)))
            .map_or(Value::NIL, |p| self.vm.store_pool.resolve(&p.value));
        if let Some(value) = direct { return Ok(value) }
        let symbol = key.symbol();
        if self.kind(category) == Kind::Symbol {
            let value = self.vm.symbol_property(category, symbol).map_err(Fault::Error)?;
            if value != Value::NIL { return Ok(value) }
        }
        let aliases = self.intern("char-property-alias-alist");
        let aliases = self.variable_value(aliases)?.unwrap_or(Value::NIL);
        let mut entries = aliases;
        let mut seen_entries = Vec::new();
        while self.kind(entries) == Kind::Cons {
            if seen_entries.contains(&entries) { break }
            seen_entries.push(entries);
            let (entry, tail) = self.vm.cons_pair(entries).map_err(Fault::Error)?;
            entries = tail;
            if self.kind(entry) != Kind::Cons { continue }
            let (property, mut alternatives) = self.vm.cons_pair(entry).map_err(Fault::Error)?;
            if property != symbol { continue }
            let mut seen_alternatives = Vec::new();
            while self.kind(alternatives) == Kind::Cons {
                if seen_alternatives.contains(&alternatives) { break }
                seen_alternatives.push(alternatives);
                let (alias, tail) = self.vm.cons_pair(alternatives).map_err(Fault::Error)?;
                alternatives = tail;
                let Some(alias) = Key::of(alias) else { continue };
                let index = self.vm.buffer_index().map_err(Fault::Error)?;
                if let data::Object::Buffer(t) = &self.vm.objects[index]
                    && let Some(p) = t.store().props_ref_at(at.0).and_then(|(s, _)| s.get(crate::store_val::store_key(alias)))
                {
                    let value = self.vm.store_pool.resolve(&p.value);
                    if value != Value::NIL { return Ok(value) }
                }
            }
            break;
        }
        let defaults = self.intern("default-text-properties");
        let defaults = self.variable_value(defaults)?.unwrap_or(Value::NIL);
        Ok(self.vm.plist_lookup(defaults, symbol))
    }

    pub fn fileio_property_at_point(&mut self, key: Key) -> std::result::Result<Value, Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let data::Object::Buffer(t) = &self.vm.objects[index] else { return Ok(Value::NIL) };
        let at = t.point;
        self.fileio_text_property(at, key)
    }

    fn fileio_memq(&self, value: Value, list: Value) -> std::result::Result<bool, Fault> {
        Ok(self.vm.list_values(list).map_err(Fault::Error)?.contains(&value))
    }

    /// GNU verify_interval_modification's insertion boundary checks, including
    /// read-only supplied by a category and selective inhibit-read-only lists.
    pub fn fileio_check_insertion(&mut self, inhibit: Value) -> std::result::Result<(), Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let data::Object::Buffer(t) = &self.vm.objects[index] else { return Ok(()) };
        let at = t.point;
        self.check_insertion_read_only(at, inhibit)
    }

    /// verify_interval_modification for an insertion at AT: a `read-only'
    /// character on either side whose property would stick to the new text.
    pub fn check_insertion_read_only(&mut self, at: ByteOffset, inhibit: Value) -> std::result::Result<(), Fault> {
        if inhibit != Value::NIL && self.kind(inhibit) != Kind::Cons { return Ok(()) }
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let data::Object::Buffer(t) = &self.vm.objects[index] else { return Ok(()) };
        let left = (at > t.accessible().start).then(|| ByteOffset(at.0 - 1));
        let right = (at < t.accessible().end).then_some(at);
        let ro = self.intern("read-only");
        let cat = self.intern("category");
        for (pos, front) in [(left, false), (right, true)] {
            let Some(pos) = pos else { continue };
            let value = self.fileio_text_property(pos, Key::READ_ONLY)?;
            if value == Value::NIL || self.fileio_memq(value, inhibit)? { continue }
            let sticky = self.fileio_text_property(pos, if front { Key::FRONT_STICKY } else { Key::REAR_NONSTICKY })?;
            let member = |this: &Self, key| -> std::result::Result<bool, Fault> {
                if sticky == Value::NIL { Ok(false) }
                else if this.kind(sticky) != Kind::Cons { Ok(true) }
                else { this.fileio_memq(key, sticky) }
            };
            let index = self.vm.buffer_index().map_err(Fault::Error)?;
            let data::Object::Buffer(t) = &self.vm.objects[index] else { unreachable!() };
            let direct = t
                .store()
                .props_ref_at(pos.0)
                .and_then(|(s, _)| s.get(crate::store_val::store_key(Key::READ_ONLY)))
                .map_or(Value::NIL, |p| self.vm.store_pool.resolve(&p.value));
            let sticks = member(self, ro)? || (direct == Value::NIL && member(self, cat)?);
            if front == sticks {
                let condition = self.intern("text-read-only");
                let data = if matches!(self.kind(value), Kind::String | Kind::Bytes) { self.cons(value, Value::NIL) } else { Value::NIL };
                return Err(Fault::Signal(condition, data));
            }
        }
        Ok(())
    }

    /// Insert decoded text at point of the current buffer and leave point
    /// BEFORE it, as `insert-file-contents' does (it inserts into the gap at
    /// PT and never moves PT). BYTES are internal multibyte text when
    /// MULTIBYTE, else octets. Returns the number of characters inserted.
    pub fn insert_before_point(&mut self, bytes: &[u8], multibyte: bool) -> std::result::Result<usize, Fault> {
        let piece = self
            .vm
            .current_text()
            .and_then(|t| t.piece_from_bytes(bytes, multibyte))
            .map_err(Fault::Error)?;
        self.insert_piece_before_point(piece)
    }

    /// Insert a pre-built store PIECE before point (never moving PT), owning
    /// family-marker tracking, display version bump and undo. Returns characters inserted.
    pub fn insert_piece_before_point(&mut self, piece: romacs_store::Piece) -> std::result::Result<usize, Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let unmodified = !self.vm.buffer_state(Value::reference(index + 1, 0)).map_err(Fault::Error)?.modified();
        let marks = self.vm.family_record(index);
        let inserted = self.insert_raw_piece_before_point(index, piece);
        self.vm.family_fetch(marks);
        let (inserted, at) = inserted?;
        if inserted > 0 {
            self.vm.display_state.version += 1;
            self.vm.record_insert(index, at, inserted as i64, unmodified).map_err(Fault::Error)?;
        }
        Ok(inserted)
    }

    fn insert_raw_piece_before_point(&mut self, index: usize, piece: romacs_store::Piece) -> std::result::Result<(usize, i64), Fault> {
        let mut target = self.vm.text_at_mut(index).map_err(Fault::Error)?;
        let at = target.read().point();
        let before = target.read().len_chars();
        target.replace_piece(at..at, piece).map_err(Fault::Error)?;
        target.set_point(at);
        let inserted = target.read().len_chars() - before;
        let pos = target.read().position(at).map_err(Fault::Error)?;
        Ok((inserted, pos))
    }

    /// Allocate a GC-managed `FileChunks` holder for streamed file reads.
    pub fn make_file_chunks(&mut self, piece: romacs_store::Piece) -> Value {
        self.vm.allocate_object(data::Object::FileChunks(Box::new(piece)))
    }

    /// Whether VALUE is a `FileChunks` holder.
    pub fn is_file_chunks(&self, value: Value) -> bool {
        matches!(self.vm.object_if(value), Some(data::Object::FileChunks(_)))
    }

    /// O(1) `(is_ascii, has_newlines)` summary of a `FileChunks` value.
    pub fn file_piece_summary(&self, value: Value) -> Option<(bool, bool)> {
        let Some(data::Object::FileChunks(piece)) = self.vm.object_if(value) else {
            return None;
        };
        Some((piece.is_ascii(), piece.has_newlines()))
    }

    /// Total byte length of a `FileChunks` or string VALUE.
    pub fn file_bytes_len(&self, value: Value) -> std::result::Result<usize, Fault> {
        if let Some(data::Object::FileChunks(piece)) = self.vm.object_if(value) {
            return Ok(piece.len());
        }
        Ok(self.string_view(value)?.bytes().len())
    }

    /// Take the owned `Piece` out of a `FileChunks` value without copying.
    pub fn take_file_chunks(&mut self, value: Value) -> Option<romacs_store::Piece> {
        let index = value.index_if(0)?.checked_sub(1)?;
        if !matches!(self.vm.objects.get(index), Some(data::Object::FileChunks(_))) {
            return None;
        }
        let data::Object::FileChunks(piece) = self.vm.objects.entry_mut(index) else {
            return None;
        };
        Some(std::mem::replace(&mut **piece, romacs_store::Piece::octets(&[])))
    }

    /// Copy the 1 KiB head and optional 15 KiB tail sample from a `FileChunks`
    /// (or unibyte string) value for `set-auto-coding-function`.
    pub fn file_chunks_sample(&self, value: Value, tail: Option<usize>) -> std::result::Result<Vec<u8>, Fault> {
        let Some(data::Object::FileChunks(piece)) = self.vm.object_if(value) else {
            let view = self.string_view(value)?;
            let bytes = view.bytes();
            return Ok(match tail {
                Some(t) => [&bytes[..bytes.len().min(1024)], &bytes[t.min(bytes.len())..bytes.len().min(t.saturating_add(15 * 1024))]].concat(),
                None => bytes.to_vec(),
            });
        };
        let total = piece.len();
        if total == 0 { return Ok(Vec::new()); }
        let Some(tail_start) = tail else {
            return Ok(piece.to_raw_vec());
        };
        let tail_end = total.min(tail_start.saturating_add(15 * 1024));
        let mut out = Vec::with_capacity(1024 + tail_end.saturating_sub(tail_start));
        piece.copy_raw_range(0..total.min(1024), &mut out);
        piece.copy_raw_range(tail_start..tail_end, &mut out);
        Ok(out)
    }

    /// Flatten a `FileChunks` value into a unibyte Lisp string for fallback decoding.
    pub fn file_chunks_into_string(&mut self, value: Value) -> std::result::Result<Value, Fault> {
        let Some(piece) = self.take_file_chunks(value) else {
            return Ok(value);
        };
        Ok(self.make_string(piece.to_raw_vec(), false))
    }

    /// The text properties of decoded STRING (the `charset' runs of a
    /// charset decoder, coding.c produce_charset) onto the text just
    /// inserted at point of the current multibyte buffer, byte for byte.
    pub fn fileio_copy_string_properties(&mut self, string: Value) -> std::result::Result<(), Fault> {
        let Some(data::Object::String(s) | data::Object::RawString(s)) = self.vm.object_if(string) else { return Ok(()) };
        if s.properties.is_empty() { return Ok(()) }
        let len = s.bytes().len();
        let (runs, uninterned) = s.properties.clone().into_runs_of_len(len);
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let data::Object::Buffer(t) = self.vm.objects.entry_mut(index) else { return Ok(()) };
        let at = t.point.0;
        t.prop_splice(at..at + len, runs, uninterned);
        Ok(())
    }

    /// GNU `bset_enable_multibyte_characters' on the current buffer while it
    /// holds no text: only the representation changes. A unibyte buffer holds
    /// no markers, so the empty multibyte buffer, whose markers and overlays
    /// all stay at BEG, is held aside until the toggle back.
    pub fn fileio_set_multibyte_flag(&mut self, multibyte: bool) -> std::result::Result<(), Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let replacement = match &self.vm.objects[index] {
            data::Object::Buffer(t) if !multibyte => {
                // DIVERGENCES.md VM2-INDIRECT1.
                if t.base != Value::NIL || !t.indirect.is_empty() {
                    return Err(fileio_refusal("insert-file-contents unibyte toggle of a buffer sharing its text"));
                }
                if t.len_bytes() != 0 {
                    return Err(fileio_refusal("insert-file-contents unibyte toggle of a buffer with text"));
                }
                let mut b = t.binary();
                b.state = t.state.clone();
                b.case_tables = t.case_tables;
                b.local_keymap = t.local_keymap;
                // Its markers, all at its start, live in the unibyte buffer
                // meanwhile; the held buffer keeps its overlays. Its
                // per-buffer values and Lisp locals live only in the unibyte
                // buffer, which the toggle back takes them from: a copy held
                // aside would keep alive what a local then dropped.
                let mut held = t.clone();
                b.per_buffer = std::mem::take(&mut held.per_buffer);
                move_empty_markers(held.store_mut(), b.store_mut(), true)?;
                b.held = Some(held);
                data::Object::ByteBuffer(Box::new(b))
            }
            data::Object::ByteBuffer(b) if multibyte => {
                if !b.is_empty() {
                    return Err(fileio_refusal("insert-file-contents multibyte toggle of a buffer with text"));
                }
                let mut a: crate::annotations::AnnotatedBuffer = match &b.held {
                    Some(held) => (**held).clone(),
                    // The buffer is empty: nothing grows.
                    None => crate::text::Text::decode_binary(b).map_err(Fault::Error)?.0.into(),
                };
                let mut from = b.store().clone();
                move_empty_markers(&mut from, a.store_mut(), false)?;
                a.state = b.state.clone();
                a.per_buffer = b.per_buffer.clone();
                a.case_tables = b.case_tables;
                a.local_keymap = b.local_keymap;
                a.syntax_table = b.syntax_table;
                a.category_table = b.category_table;
                data::Object::Buffer(Box::new(a))
            }
            _ => return Ok(()),
        };
        *self.vm.objects.entry_mut(index) = replacement;
        Ok(())
    }

    /// GNU insert_from_gap_1 into the empty current unibyte buffer from a store PIECE.
    pub fn fileio_fill_piece(&mut self, piece: romacs_store::Piece) -> std::result::Result<(), Fault> {
        self.vm.current_text_mut().and_then(|mut t| t.fill_raw_piece(piece)).map_err(Fault::Error)
    }

    /// decide_coding_unwind's zero-copy text extraction: returns either a
    /// unibyte `Piece` or multibyte internal bytes.
    pub fn fileio_take_piece(&mut self) -> std::result::Result<crate::text_access::TakenBufferText, Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let marks = self.vm.family_record(index);
        let taken = self.vm.text_at_mut(index).and_then(|mut t| t.take_piece_or_internal());
        self.vm.family_fetch(marks);
        taken.map_err(Fault::Error)
    }

    /// GNU insert_from_gap_1 into the empty current unibyte buffer: BYTES
    /// become its text with point at BEG, recording neither a modification
    /// nor undo (decide_coding_unwind takes them back).
    pub fn fileio_fill_raw(&mut self, bytes: &[u8]) -> std::result::Result<(), Fault> {
        self.vm.current_text_mut().and_then(|mut t| t.fill_raw(bytes)).map_err(Fault::Error)
    }

    /// Widen and empty the current buffer (markers and point return to BEG,
    /// properties go) without recording a modification or flattening text.
    pub fn fileio_clear(&mut self) -> std::result::Result<(), Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let marks = self.vm.family_record(index);
        let cleared = self.vm.text_at_mut(index).and_then(|mut t| t.clear_unmodified());
        self.vm.family_fetch(marks);
        cleared.map_err(Fault::Error)
    }

    /// Convert a primitive [`Fault`] into its Lisp `(condition, data)` signal pair.
    pub fn fault_to_signal(&mut self, fault: Fault) -> (Value, Value) {
        self.vm.fault(fault)
    }

    /// GNU `Ffboundp`: the function cell is not void.
    pub fn fboundp(&self, symbol: Value) -> bool {
        self.symbol_function(symbol).is_ok_and(|f| f != Value::NIL)
    }

    /// GNU `bset_<field> (current_buffer, VALUE)` for a per-buffer C variable.
    pub fn bset(&mut self, name: &str, value: Value) -> std::result::Result<(), Fault> {
        self.vm.bset_current(name, value)
    }
}

fn fileio_refusal(what: &str) -> Fault {
    Fault::Error(format!("VM2 {what} is unsupported"))
}


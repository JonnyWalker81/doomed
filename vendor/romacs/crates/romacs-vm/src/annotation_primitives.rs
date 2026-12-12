//! Lisp marker/overlay identity and buffer-coordinate adapters.
#[cfg(test)]
#[path = "annotation_tests.rs"]
mod tests;
#[path = "annotation_keys.rs"]
mod keys;
use crate::{
    annotations::{Marker, Overlay},
    coordinates::{ByteOffset, CharOffset},
    data::Object,
    overlay_order::SortItem,
    *,
};
use romacs_store::Bias;

/// Store origin tag for overlay IDs (0 = markers, 1 = match pins, 2 = change holds).
pub(crate) const OVERLAY_ORIGIN: u32 = 4;
/// What a walk of the runs that decide a property found.
enum RunWalk<T> {
    /// The object's properties are not kept by key, or the property is no
    /// symbol: read by position.
    ByPosition,
    /// What the walk's function answered, or None when no run made it
    /// answer.
    Walked(Option<T>),
}
impl Vm {
    /// The highest-priority overlay among OVERLAYS with a non-nil PROPERTY:
    /// (VALUE, OVERLAY), or (nil, nil) when none has it.
    fn ordered_overlay_hit(&self, overlays: Vec<Value>, property: Value) -> Result<(Value, Value)> {
        let mut having = vec![];
        for overlay in overlays {
            let value = self.overlay_get(overlay, property)?;
            if value != Value::NIL { having.push((self.overlay_sort_item(overlay)?, value)); }
        }
        Ok(crate::overlay_order::highest_overlay(having, |h| h.0).map_or((Value::NIL, Value::NIL), |(item, value)| (value, item.overlay)))
    }

    /// buffer.c make_sortvec_item for a live OVERLAY: its range and its
    /// `priority' as `overlay-get' reads it.
    pub(crate) fn overlay_sort_item(&self, overlay: Value) -> Result<SortItem> {
        let (start, end) = self.overlay_range(overlay)?.ok_or("live overlay required")?;
        let priority = match self.names.get("priority") {
            Some(&slot) => self.overlay_get(overlay, Value::reference(slot + 1, 7))?,
            None => Value::NIL,
        };
        let (priority, secondary) = self.sort_priority(priority);
        Ok(SortItem { overlay, start, end, priority, secondary, inserted: self.overlay(overlay)?.inserted })
    }
    /// An overlay's `priority' PRIORITY as it sorts: (PRIMARY . SECONDARY),
    /// or a number with no secondary.
    pub(crate) fn sort_priority(&self, priority: Value) -> (i64, i64) {
        let fixnum = |v: Value| v.integer_value().unwrap_or(0);
        match self.cons_pair(priority) {
            Ok((primary, secondary)) => (fixnum(primary), fixnum(secondary)),
            Err(_) => (fixnum(priority), 0),
        }
    }

    /// buffer.c sort_overlays: OVERLAYS in increasing precedence, without
    /// those whose `window' is a window other than SORTED when SORTED is a
    /// window.
    fn sort_overlays_for(&self, mut overlays: Vec<Value>, sorted: Value) -> Result<Vec<Value>> {
        if matches!(self.object_if(sorted), Some(Object::Window(_))) {
            overlays.retain(|&overlay| self.overlay_applies_to(overlay, sorted));
        }
        self.sort_overlays(overlays)
    }

    /// buffer.c sort_overlays without a window: OVERLAYS in increasing
    /// precedence.
    pub(crate) fn sort_overlays(&self, overlays: Vec<Value>) -> Result<Vec<Value>> {
        let items = overlays.into_iter().map(|o| self.overlay_sort_item(o)).collect::<Result<Vec<_>>>()?;
        Ok(crate::overlay_order::sort_overlays(items, |&i| i).into_iter().map(|i| i.overlay).collect())
    }

    /// Visit covering overlays without allocating a result list or Lisp conses.
    /// Positions and emitted ranges are zero-based UTF-8 byte boundaries.
    /// Identities must be rooted/re-written across collection like other Values.
    pub(crate) fn visit_overlays_at(
        &self,
        buffer: Value,
        position: ByteOffset,
        visitor: impl FnMut(Value, std::ops::Range<ByteOffset>),
    ) -> Result<()> {
        self.visit_overlay_bytes(buffer, position..position, true, visitor)
    }
    /// Visit intersecting overlays, including empty overlays in the half-open range.
    /// Empty overlays at buffer end are included when the query ends there.
    /// An empty query excludes non-empty overlays starting at that boundary.
    /// Traversal order is unspecified; the visitor cannot mutate or collect this VM.
    pub(crate) fn visit_overlays_in(
        &self,
        buffer: Value,
        range: std::ops::Range<ByteOffset>,
        visitor: impl FnMut(Value, std::ops::Range<ByteOffset>),
    ) -> Result<()> {
        self.visit_overlay_bytes(buffer, range, false, visitor)
    }
    fn visit_overlay_bytes(
        &self,
        buffer: Value,
        range: std::ops::Range<ByteOffset>,
        point: bool,
        mut visitor: impl FnMut(Value, std::ops::Range<ByteOffset>),
    ) -> Result<()> {
        let b = self.annotated(buffer)?;
        if range.start > range.end {
            return Err("invalid range".into());
        }
        b.char_of_byte(range.start)?;
        b.char_of_byte(range.end)?;
        b.store().overlays().visit_in(
            b.overlay_owner,
            range.start.0,
            range.end.0,
            point,
            range.end.0 == b.len_bytes(),
            &mut |id, start, end| {
                if let Some(&value) = b.overlay_values.get(&id) {
                    visitor(value, ByteOffset(start)..ByteOffset(end));
                }
            },
        );
        Ok(())
    }
    /// Next overlay endpoint strictly after a checked UTF-8 byte boundary, or buffer end.
    /// This uses start- and end-ordered indexes, not an overlapping-identity scan.
    pub(crate) fn next_overlay_change_byte(
        &self,
        buffer: Value,
        position: ByteOffset,
    ) -> Result<ByteOffset> {
        if self.overlay_store(buffer).is_none() && matches!(self.object_if(buffer), Some(Object::ByteBuffer(_))) {
            return Ok(ByteOffset(usize::MAX));
        }
        let b = self.annotated(buffer)?;
        b.char_of_byte(position)?;
        Ok(ByteOffset(
            b.store().overlays().next_change(b.overlay_owner, position.0, b.len_bytes()),
        ))
    }
    /// `next_overlay_change_byte' in OBJECT's own bytes.
    fn next_overlay_change_own(&self, object: Value, at: ByteOffset) -> Result<ByteOffset> {
        let Some(Object::ByteBuffer(_)) = self.object_if(object) else { return self.next_overlay_change_byte(object, at) };
        let Some(text) = self.overlay_store(object) else { return Ok(ByteOffset(usize::MAX)) };
        let next = self.next_overlay_change_byte(object, text.byte_of_char(CharOffset(at.0))?)?;
        Ok(ByteOffset(text.char_of_byte(next)?.0))
    }
    /// Read one overlay property by symbol name without Lisp evaluation or interning.
    /// An absent property returns nil; the returned Value follows normal GC rooting rules.
    pub(crate) fn overlay_property_named(&self, overlay: Value, key: &str) -> Result<Value> {
        let o = self.overlay(overlay)?;
        let Some(&slot) = self.names.get(key) else {
            return Ok(Value::NIL);
        };
        let key = Value::reference(slot + 1, 7);
        Ok(o.properties
            .iter()
            .find(|(k, _)| *k == key)
            .map_or(Value::NIL, |(_, v)| *v))
    }
    fn annotated(&self, buffer: Value) -> Result<&annotations::AnnotatedBuffer> {
        self.shown_text(buffer).map_err(|_| "text buffer required".into())
    }
    /// What holds BUFFER's overlays: a text buffer, or a unibyte buffer's
    /// mirror once it has one (before that it has no overlays).
    pub(crate) fn overlay_store(&self, buffer: Value) -> Option<&annotations::AnnotatedBuffer> {
        match self.object_if(buffer)? {
            Object::Buffer(b) => Some(b),
            Object::ByteBuffer(b) => b.shown(),
            _ => None,
        }
    }
    pub(crate) fn overlay_store_mut(&mut self, buffer: Value) -> Result<&mut annotations::AnnotatedBuffer> {
        let i = buffer.index(0)?.checked_sub(1).ok_or("buffer required")?;
        match self.objects.get_entry_mut(i) {
            Some(Object::Buffer(b)) => Ok(b),
            Some(Object::ByteBuffer(b)) => b.shown_mut().ok_or_else(|| "unibyte buffer not mirrored".into()),
            _ => Err("text buffer required".into()),
        }
    }
    /// `buffer_position' in the coordinates of BUFFER's overlay store.
    fn overlay_position(&self, buffer: Value, v: Value, clip: bool) -> Result<u32> {
        if clip && let Some(Object::Bignum(n)) = self.object_if(v) {
            return if n.sign() == num_bigint::Sign::Minus {
                Ok(0)
            } else {
                u32::try_from(self.annotated(buffer)?.len_bytes()).map_err(|_| "buffer too large".into())
            };
        }
        let at = self.buffer_position(buffer, v, clip)?;
        let Object::ByteBuffer(b) = self.object(buffer)? else { return Ok(at) };
        let text = b.shown().ok_or("unibyte buffer not mirrored")?;
        u32::try_from(text.byte_of_char(CharOffset(at as usize))?.0).map_err(|_| "buffer too large".into())
    }
    /// Every overlay of BUFFER with its ends in BUFFER's own text: bytes,
    /// which for a unibyte buffer are its characters.
    pub(crate) fn overlay_ends(&self, buffer: Value) -> Result<Vec<(Value, usize, usize)>> {
        let Some(t) = self.overlay_store(buffer) else { return Ok(vec![]) };
        let unibyte = matches!(self.object(buffer)?, Object::ByteBuffer(_));
        let own = |at: usize| if unibyte { t.char_of_byte(ByteOffset(at)).map(|c| c.0) } else { Ok(at) };
        let mut out = Vec::with_capacity(t.overlay_values.len());
        for (&id, &v) in &t.overlay_values {
            let r = t.store().overlays().range(id).ok_or("overlay without a buffer")?;
            out.push((v, own(r.start)?, own(r.end)?));
        }
        Ok(out)
    }
    /// OVERLAYS, as `overlay_ends' gave them, into BUFFER's store: the text
    /// that held them was replaced.
    pub(crate) fn adopt_overlays(&mut self, buffer: Value, overlays: Vec<(Value, usize, usize)>) -> Result<()> {
        if overlays.is_empty() { return Ok(()); }
        self.mirror_shown(buffer)?;
        let unibyte = matches!(self.object(buffer)?, Object::ByteBuffer(_));
        for (v, start, end) in overlays {
            let (front, rear) = {
                let o = self.overlay(v)?;
                (o.front == Bias::Right, o.rear == Bias::Right)
            };
            let id = self.alloc_anchor_id(OVERLAY_ORIGIN);
            let target = self.overlay_store_mut(buffer)?;
            let store_at = |t: &annotations::AnnotatedBuffer, at: usize| -> Result<usize> {
                if unibyte { Ok(t.byte_of_char(CharOffset(at))?.0) } else { Ok(at) }
            };
            let (start, end) = (store_at(target, start)?, store_at(target, end)?);
            let owner = target.overlay_owner;
            crate::text::apply_store_overlay(
                target.store_mut(),
                id,
                romacs_store::OverlayEdit::Make {
                    range: start..end,
                    front_advance: front,
                    rear_advance: rear,
                    owner,
                },
            )?;
            target.overlay_values.insert(id, v);
            let Object::Overlay(o) = self.object_mut(v)? else { unreachable!() };
            o.id = Some(id);
            self.overlay_changed(v)?;
        }
        Ok(())
    }
    pub(super) fn annotated_mut(&mut self, buffer: Value) -> Result<&mut annotations::AnnotatedBuffer> {
        let i = buffer.index(0)?.checked_sub(1).ok_or("buffer required")?;
        match self.objects.get_entry_mut(i) {
            Some(Object::Buffer(b)) => Ok(b),
            _ => Err("text buffer required".into()),
        }
    }
    /// Allocate a fresh store `AnchorId` under ORIGIN (`0` markers, `1` pins, `2` holds).
    pub(crate) fn alloc_anchor_id(&mut self, origin: u32) -> romacs_store::AnchorId {
        let serial = self.next_anchor_serial;
        self.next_anchor_serial = serial.wrapping_add(1).max(1);
        romacs_store::AnchorId { origin, serial }
    }
    /// The store anchors markers in BUFFER live in.
    pub(crate) fn marker_anchors(&self, buffer: Value) -> Result<&romacs_store::anchors::Anchors> {
        Ok(self.text(buffer)?.markers())
    }
    /// Place or move marker ID at byte POS with BIAS in BUFFER.
    pub(crate) fn set_buffer_marker(
        &mut self,
        buffer: Value,
        id: romacs_store::AnchorId,
        pos: usize,
        bias: romacs_store::Bias,
    ) -> Result<()> {
        self.text_mut(buffer)?.set_marker(id, pos, bias)
    }
    /// Allocate a fresh marker anchor at byte POS with BIAS in BUFFER.
    pub(crate) fn create_buffer_marker(
        &mut self,
        buffer: Value,
        origin: u32,
        pos: usize,
        bias: romacs_store::Bias,
    ) -> Result<romacs_store::AnchorId> {
        let id = self.alloc_anchor_id(origin);
        self.set_buffer_marker(buffer, id, pos, bias)?;
        Ok(id)
    }
    /// Detach marker ID from BUFFER and return its last character position (1-based).
    fn remove_buffer_marker_position(&mut self, buffer: Value, id: romacs_store::AnchorId) -> Result<Option<i64>> {
        let Some(pos) = self.text_mut(buffer)?.remove_marker(id) else {
            return Ok(None);
        };
        match self.object(buffer)? {
            Object::Buffer(b) => Ok(Some((b.char_of_byte(ByteOffset(pos))?.0 + 1) as i64)),
            _ => Ok(Some(pos as i64 + 1)),
        }
    }
    /// The byte offset MARKER points at in its buffer, or None if it points nowhere.
    pub(crate) fn marker_byte(&self, marker: &Marker) -> Result<Option<usize>> {
        let Some(anchor) = marker.anchor else { return Ok(None) };
        Ok(Some(
            self.marker_anchors(marker.buffer)?
                .resolve(anchor)
                .ok_or("invalid marker anchor")?,
        ))
    }
    pub(super) fn marker(&self, v: Value) -> Result<&Marker> {
        match self.object(v)? {
            Object::Marker(m) => Ok(m),
            _ => Err("marker required".into()),
        }
    }
    pub(crate) fn overlay(&self, v: Value) -> Result<&Overlay> {
        match self.object(v)? {
            Object::Overlay(o) => Ok(o),
            _ => Err("overlay required".into()),
        }
    }
    fn current_annotation_buffer(&mut self) -> Result<Value> {
        self.buffer_index()?;
        let v = self.buffer_cell();
        self.mirror_shown(v)?;
        self.annotated(v)?;
        Ok(v)
    }
    /// The current buffer, where a marker given no buffer goes.
    fn current_marker_buffer(&mut self) -> Result<Value> {
        self.buffer_index()?;
        Ok(self.buffer_cell())
    }
    /// MARKER's insertion type: Right advances it on insertion at its position.
    pub(super) fn set_marker_bias(&mut self, x: Value, b: Bias) -> Result<()> {
        let m = self.marker(x)?.clone();
        if let Some(a) = m.anchor {
            let pos = self
                .marker_anchors(m.buffer)?
                .resolve(a)
                .ok_or("invalid marker anchor")?;
            self.set_buffer_marker(m.buffer, a, pos, b)?;
        }
        let Object::Marker(m) = self.object_mut(x)? else {
            unreachable!()
        };
        m.bias = b;
        Ok(())
    }
    pub(super) fn marker_position_value(&self, v: Value) -> Result<Value> {
        let m = self.marker(v)?;
        match self.marker_byte(m)? {
            Some(pos) => match self.object(m.buffer)? {
                Object::Buffer(b) => Value::integer((b.char_of_byte(ByteOffset(pos))?.0 + 1) as i64),
                _ => Value::integer(pos as i64 + 1),
            },
            None => Ok(Value::NIL),
        }
    }
    /// buffer.c `Foverlays_in` asks its overlay tree with BEG and END as
    /// given, so positions outside BUFFER find what the walk from BEG finds:
    /// nothing from past Z or up to before BEG, everything to Z from past Z,
    /// and from before BEG what BEG finds but an empty overlay there when END
    /// is at it. The positions to ask within the buffer, or None for nothing.
    fn overlays_in_bounds(&self, buffer: Value, beg: Value, end: Value) -> Result<Option<(Value, Value)>> {
        let (s, e) = (self.scalar_position(beg)?, self.scalar_position(end)?);
        let z = i64::try_from(self.annotated(buffer)?.len_chars()).map_err(|_| "buffer too large")? + 1;
        if s > e || (s >= 1 && e <= z) { return Ok(Some((beg, end))); }
        if s > z || e < 1 || (e == 1 && z > 1) { return Ok(None); }
        Ok(Some((Value::integer(s.max(1))?, Value::integer(e.min(z))?)))
    }
    pub(super) fn scalar_position(&self, v: Value) -> Result<i64> {
        if let Ok(n) = v.as_integer() {
            return Ok(n);
        }
        self.marker_position_value(v)?.as_integer()
    }
    fn buffer_position(&self, buffer: Value, v: Value, clip: bool) -> Result<u32> {
        self.require_live_buffer(buffer)?;
        let n = self.scalar_position(v)?;
        if let Object::ByteBuffer(b) = self.object(buffer)? {
            let max = b.len_bytes() as i64 + 1;
            if !clip && (n < 1 || n > max) {
                return Err("index out of range".into());
            }
            return u32::try_from(n.clamp(1, max) - 1).map_err(|_| "buffer too large".into());
        }
        let b = self.annotated(buffer)?;
        let max = b.len_chars() as i64 + 1;
        let n = if clip {
            n.clamp(1, max)
        } else {
            if n < 1 || n > max {
                return Err("index out of range".into());
            }
            n
        };
        u32::try_from(b.byte_of_char(CharOffset((n - 1) as usize))?.0)
            .map_err(|_| "buffer too large".into())
    }
    pub(super) fn set_marker_object(
        &mut self,
        v: Value,
        pos: Value,
        buffer: Value,
    ) -> Result<Value> {
        let m = self.marker(v)?.clone();
        // GNU set_marker_internal detaches on a dead destination before
        // inspecting POSITION; match-data can still refer to that buffer.
        let pos = if self.buffer_state(buffer).is_ok_and(|state| !state.live) {
            Value::NIL
        } else if pos != Value::NIL && pos.as_integer().is_err() {
            self.marker_position_value(pos)?
        } else {
            pos
        };
        let destination = if pos == Value::NIL {
            None
        } else {
            Some(self.buffer_position(buffer, pos, true)?)
        };
        if let (Some(a), Some(p)) = (m.anchor, destination)
            && m.buffer == buffer
        {
            self.set_buffer_marker(buffer, a, p as usize, m.bias)?;
            return Ok(v);
        }
        let last_position = match m.anchor {
            Some(a) => self.remove_buffer_marker_position(m.buffer, a)?,
            None => None,
        };
        let anchor = match destination {
            Some(p) => Some(self.create_buffer_marker(buffer, 0, p as usize, m.bias)?),
            None => None,
        };
        let Object::Marker(target) = self.object_mut(v)? else {
            unreachable!()
        };
        target.buffer = if anchor.is_some() { buffer } else { Value::NIL };
        target.anchor = anchor;
        if let Some(position) = last_position { target.last_position = position; }
        if anchor.is_some() { self.note_referrer(buffer, v.index(0)? - 1); }
        Ok(v)
    }
    /// OVERLAY changed what the windows on its buffer may show (GNU's
    /// `modify_overlay`, buffer.c): that buffer's overlay revision takes a
    /// value no buffer's has had. An overlay in no buffer shows nothing.
    /// One with no property counts as GNU's does not: it still ranks the
    /// others where it overlaps them, and the ranking is not transitive
    /// (`overlay_order::compare_overlays`), so making, moving or deleting
    /// it can change which face shows.
    pub(crate) fn overlay_changed(&mut self, overlay: Value) -> Result<()> {
        self.overlay_changed_from(overlay, None)
    }
    /// OVERLAY changed (`overlay_changed`), from bytes OLD when it moved.
    fn overlay_changed_from(&mut self, overlay: Value, old: Option<(u32, u32)>) -> Result<()> {
        let o = self.overlay(overlay)?;
        if o.buffer == Value::NIL { return Ok(()); }
        let buffer = o.buffer;
        // An overlay shows its strings at its ends: both are touched.
        let bytes = match (self.overlay_range(overlay).ok().flatten(), old) {
            (Some((s, e)), Some((os, oe))) => Some((s.min(os) as usize, e.max(oe) as usize)),
            (Some((s, e)), None) => Some((s as usize, e as usize)),
            _ => None,
        };
        self.overlay_buffer_changed_in(buffer, bytes);
        Ok(())
    }
    pub(crate) fn overlay_buffer_changed(&mut self, buffer: Value) {
        self.overlay_buffer_changed_in(buffer, None);
    }
    /// BUFFER's overlays changed over BYTES (every byte when None).
    fn overlay_buffer_changed_in(&mut self, buffer: Value, bytes: Option<(usize, usize)>) {
        self.display_state.overlays += 1;
        let revision = self.display_state.overlays;
        // A buffer with no store yet (unibyte, never shown) shows nothing.
        let Ok(store) = self.overlay_store_mut(buffer) else { return };
        let before = store.overlay_revision;
        store.overlay_revision = revision;
        self.log_overlay_change(before, revision, bytes);
    }
    pub(crate) fn overlay_range(&self, v: Value) -> Result<Option<(u32, u32)>> {
        let o = self.overlay(v)?;
        let Some(id) = o.id else {
            return Ok(None);
        };
        let r = self
            .annotated(o.buffer)?
            .store()
            .overlays()
            .range(id)
            .ok_or("invalid overlay anchor")?;
        Ok(Some((r.start as u32, r.end as u32)))
    }
    pub(crate) fn delete_overlay_object(&mut self, v: Value) -> Result<()> {
        self.overlay_changed(v)?;
        let o = self.overlay(v)?;
        let (buffer, id) = (o.buffer, o.id);
        if buffer != Value::NIL {
            let b = self.overlay_store_mut(buffer)?;
            if let Some(id) = id {
                b.overlay_values.remove(&id);
                let _ = crate::text::apply_store_overlay(
                    b.store_mut(),
                    id,
                    romacs_store::OverlayEdit::Delete,
                );
            }
        }
        self.detach_overlay_handle(v)
    }
    fn detach_overlay_handle(&mut self, v: Value) -> Result<()> {
        let Object::Overlay(o) = self.object_mut(v)? else {
            unreachable!()
        };
        o.buffer = Value::NIL;
        o.id = None;
        Ok(())
    }
    pub(crate) fn clear_overlay_index(&mut self, buffer: Value) -> Result<()> {
        if self.overlay_store(buffer).is_none_or(|b| b.overlay_values.is_empty()) {
            return Ok(());
        }
        let target = self.overlay_store_mut(buffer)?;
        let owner = target.overlay_owner;
        let values = std::mem::take(&mut target.overlay_values);
        let _ = crate::text::apply_store_overlay(
            target.store_mut(),
            romacs_store::AnchorId { origin: OVERLAY_ORIGIN, serial: 0 },
            romacs_store::OverlayEdit::ClearOwner(owner),
        );
        self.overlay_buffer_changed(buffer);
        // The detached overlay objects keep their Lisp properties.
        for v in values.into_values() {
            self.detach_overlay_handle(v)?;
        }
        Ok(())
    }
    fn remove_covers_index(&self, buffer: Value, start: u32, end: u32, key: Value, value: Value) -> Result<bool> {
        let target = self.annotated(buffer)?;
        if start != 0 || end as usize != target.len_bytes() {
            return Ok(false);
        }
        for &overlay in target.overlay_values.values() {
            if self.overlay_get(overlay, key)? != value {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn move_overlay_object(
        &mut self,
        v: Value,
        a: Value,
        b: Value,
        buffer: Value,
    ) -> Result<Value> {
        let source = self.overlay(v)?;
        let same_buffer = source.buffer == buffer;
        let decorated = !source.properties.is_empty();
        self.require_live_buffer(buffer)?;
        for bound in [a, b] {
            if matches!(self.object_if(bound), Some(Object::Marker(m)) if m.buffer != buffer) {
                return Err("Marker points into wrong buffer".into());
            }
        }
        self.mirror_shown(buffer)?;
        let mut start = self.overlay_position(buffer, a, true)?;
        let mut end = self.overlay_position(buffer, b, true)?;
        if start > end {
            std::mem::swap(&mut start, &mut end);
        }
        let old = if same_buffer { self.overlay_range(v)? } else { None };
        if old == Some((start, end)) {
            if decorated { self.overlay_changed(v)?; }
        } else {
            if same_buffer {
                self.relocate_overlay(v, buffer, start, end)?;
            } else {
                self.attach_overlay(v, buffer, start, end)?;
            }
            // GNU reinserts a node when its start moves.
            if old.is_none_or(|(old_start, _)| old_start != start) {
                self.note_overlay_insertion(buffer, v)?;
            }
            self.overlay_changed_from(v, old)?;
        }
        if decorated && start == end {
            let evaporate = self.intern("evaporate");
            if self.overlay_get(v, evaporate)? != Value::NIL {
                self.delete_overlay_object(v)?;
            }
        }
        Ok(v)
    }

    fn relocate_overlay(&mut self, v: Value, buffer: Value, start: u32, end: u32) -> Result<()> {
        let id = self.overlay(v)?.id.ok_or("invalid overlay anchor")?;
        let target = self.overlay_store_mut(buffer)?;
        crate::text::apply_store_overlay(
            target.store_mut(),
            id,
            romacs_store::OverlayEdit::Move { range: start as usize..end as usize },
        )?;
        Ok(())
    }

    pub(crate) fn attach_overlay(&mut self, v: Value, buffer: Value, start: u32, end: u32) -> Result<()> {
        let (front, rear) = {
            let o = self.overlay(v)?;
            (o.front == Bias::Right, o.rear == Bias::Right)
        };
        self.delete_overlay_object(v)?;
        let id = self.alloc_anchor_id(OVERLAY_ORIGIN);
        let target = self.overlay_store_mut(buffer)?;
        let owner = target.overlay_owner;
        crate::text::apply_store_overlay(
            target.store_mut(),
            id,
            romacs_store::OverlayEdit::Make {
                range: start as usize..end as usize,
                front_advance: front,
                rear_advance: rear,
                owner,
            },
        )?;
        target.overlay_values.insert(id, v);
        let Object::Overlay(o) = self.object_mut(v)? else {
            unreachable!()
        };
        o.buffer = buffer;
        o.id = Some(id);
        self.note_referrer(buffer, v.index(0)? - 1);
        Ok(())
    }
    /// Count OVERLAY as BUFFER's latest insertion into its overlay tree.
    pub(crate) fn note_overlay_insertion(&mut self, buffer: Value, overlay: Value) -> Result<()> {
        let target = self.overlay_store_mut(buffer)?;
        target.overlay_insertions += 1;
        let count = target.overlay_insertions;
        let Object::Overlay(o) = self.object_mut(overlay)? else { return Err("overlay required".into()) };
        o.inserted = count;
        Ok(())
    }
    /// Check overlays left zero-sized by a deletion on BUFFER's text (including
    /// indirect buffers sharing it) and delete those whose effective `evaporate`
    /// property (direct or via `category`) is non-nil, matching GNU buffer.c
    /// `adjust_overlays_for_delete_in_buffer`.
    pub(crate) fn evaporate_overlays(
        &mut self,
        buffer: Value,
        ids: Vec<romacs_store::overlays::OverlayId>,
    ) -> Result<()> {
        if ids.is_empty() { return Ok(()); }
        let (one, shared) = ([buffer.object_index()?], self.text_family(buffer.object_index()?));
        let family: &[usize] = if shared.is_empty() { &one } else { &shared };
        let mut candidates = Vec::with_capacity(ids.len());
        for &member in family {
            let member_val = Value::reference(member + 1, 0);
            let Some(b) = self.overlay_store(member_val) else { continue };
            for &id in &ids {
                if let Some(&v) = b.overlay_values.get(&id) {
                    candidates.push(v);
                }
            }
        }
        if candidates.is_empty() { return Ok(()); }
        let evaporate = self.intern("evaporate");
        for v in candidates {
            if self.overlay_get(v, evaporate)? != Value::NIL {
                self.delete_overlay_object(v)?;
            }
        }
        Ok(())
    }
    /// buffer.c Foverlay_get: intervals.c lookup_char_property on OVERLAY's
    /// plist with TEXTPROP false. PROP's own entry, else the last `category'
    /// symbol's PROP, else the first non-nil `char-property-alias-alist'
    /// alternative; never `default-text-properties'.
    pub(crate) fn overlay_get(&self, overlay: Value, prop: Value) -> Result<Value> {
        let properties = &self.overlay(overlay)?.properties;
        if properties.is_empty() { return Ok(Value::NIL); }
        let category = self.names.get("category").map(|&slot| Value::reference(slot + 1, 7));
        let mut fallback = Value::NIL;
        for &(key, value) in properties {
            if key == prop { return Ok(value); }
            if Some(key) == category && (value == Value::NIL || value == Value::TRUE || value.index(7).is_ok()) {
                fallback = self.symbol_property(value, prop)?;
            }
        }
        if fallback != Value::NIL { return Ok(fallback); }
        for entry in self.list_values(self.annotation_variable("char-property-alias-alist"))? {
            let Ok((key, aliases)) = self.cons_pair(entry) else { continue };
            if key != prop { continue; }
            for alias in self.list_values(aliases)? {
                if let Some(&(_, value)) = properties.iter().find(|(k, _)| *k == alias)
                    && value != Value::NIL { return Ok(value); }
            }
            break;
        }
        Ok(Value::NIL)
    }
    pub(crate) fn overlay_property(&self, v: Value, key: Value) -> Result<Value> {
        Ok(self
            .overlay(v)?
            .properties
            .iter()
            .find(|(k, _)| *k == key)
            .map_or(Value::NIL, |(_, v)| *v))
    }
    pub(crate) fn get_char_property_values(
        &mut self,
        position: Value,
        property: Value,
        object: Value,
    ) -> Result<Value> {
        Ok(self.get_char_property_and_overlay_values(position, property, object)?.0)
    }

    /// textprop.c get_char_property_and_overlay: POSITION's PROPERTY in
    /// OBJECT and the overlay that supplied it, nil for a text property.
    pub(crate) fn get_char_property_and_overlay_values(
        &mut self,
        position: Value,
        property: Value,
        object: Value,
    ) -> Result<(Value, Value)> {
        // A window means its buffer, seeing only overlays whose `window'
        // property is nil or that window.
        let (object, window) = match self.object_if(object) {
            _ if object == Value::NIL => {
                self.buffer_index()?;
                (self.buffer_cell(), None)
            }
            Some(Object::Window(w)) => (w.buffer, Some(object)),
            _ => (object, None),
        };
        if self.overlay_store(object).is_some() {
            let byte = self.overlay_position(object, position, false)?;
            return self.char_property_at_byte(object, byte as usize, property, window);
        }
        let at = usize::try_from(position.as_integer()?).map_err(|_| "index out of range")?;
        let raw = self.annotation_raw(object, at)?;
        Ok((self.annotation_resolve(&raw, property)?, Value::NIL))
    }

    /// Fget_text_property (POSITION, PROPERTY, OBJECT) for a buffer of
    /// either kind or a string: args-out-of-range outside its text.
    pub(crate) fn text_property_at(&self, object: Value, position: i64, property: Value) -> std::result::Result<Value, crate::prim::Fault> {
        use crate::prim::Fault;
        let place = match usize::try_from(position).ok().map(|at| self.annotation_place(object, at)) {
            Some(Ok(place)) => place,
            Some(Err(e)) if e != "index out of range" => return Err(Fault::Error(e)),
            _ => {
                let at = Value::integer(position).map_err(Fault::Error)?;
                return Err(Fault::Range(at, at));
            }
        };
        self.annotation_resolve(&place, property).map_err(Fault::Error)
    }

    /// textprop.c get_char_property_and_overlay at BYTE of BUFFER's overlay
    /// store, as the display iterator and the field checks ask: PROPERTY
    /// of the character there from the highest overlay that applies to
    /// WINDOW (any overlay when None; one whose `window` property is
    /// another window does not), read as `overlay-get` reads it, else from
    /// the text, together with that overlay or nil. A multibyte buffer is
    /// read at BYTE, with no position converted.
    pub(crate) fn char_property_at_byte(&self, buffer: Value, byte: usize, property: Value, window: Option<Value>) -> Result<(Value, Value)> {
        let object = self.object(buffer)?;
        let text = match object {
            Object::Buffer(b) => b,
            Object::ByteBuffer(b) => b.shown().ok_or("unibyte buffer not mirrored")?,
            _ => return Err("buffer required".into()),
        };
        let mut found = Vec::new();
        text.store().overlays().visit_in(
            text.overlay_owner,
            byte,
            byte,
            true,
            byte == text.len_bytes(),
            &mut |id, _, _| {
                if let Some(&overlay) = text.overlay_values.get(&id)
                    && window.is_none_or(|w| self.overlay_applies_to(overlay, w))
                {
                    found.push(overlay);
                }
            },
        );
        let hit = self.ordered_overlay_hit(found, property)?;
        if hit.0 != Value::NIL { return Ok(hit); }
        let place = match object {
            Object::Buffer(b) => Self::annotation_place_at_byte(b, &self.store_pool, ByteOffset(byte))?,
            // A unibyte buffer keeps its properties by its own positions,
            // not its mirror's bytes.
            _ => self.annotation_place(buffer, text.char_of_byte(ByteOffset(byte))?.0 + 1)?,
        };
        Ok((self.annotation_resolve(&place, property)?, Value::NIL))
    }
    /// Whether PROPERTY reads nil at every byte in BYTES of BUFFER, a
    /// multibyte buffer, as known without reading any one: no overlay
    /// there has it, no text there has a key that decides it (its own,
    /// `category`, its aliases), and it has no default. False where that
    /// is not known, or where reading the variables would signal (a reader
    /// then signals as it would have).
    pub(crate) fn char_property_absent(&self, buffer: Value, property: Value, bytes: std::ops::Range<usize>) -> bool {
        let Ok(Object::Buffer(b)) = self.object(buffer) else { return false };
        if !b.overlay_values.is_empty() {
            let mut present = false;
            b.store().overlays().visit_in(
                b.overlay_owner,
                bytes.start,
                bytes.end,
                false,
                true,
                &mut |id, _, _| {
                    if !present
                        && let Some(&overlay) = b.overlay_values.get(&id)
                        && !self.overlay_get(overlay, property).is_ok_and(|v| v == Value::NIL)
                    {
                        present = true;
                    }
                },
            );
            if present {
                return false;
            }
        }
        let (aliases, defaults) = self.textget_variables();
        if defaults != Value::NIL && !matches!(self.annotation_plist(defaults, property), Ok(None | Some(Value::NIL))) {
            return false;
        }
        let range = bytes.start..bytes.end;
        let unset = |key: crate::properties::Key| {
            b.store().props().prop_unlike_by(romacs_store::Dir::Forward, range.clone(), crate::store_val::store_key(key), |p| p.is_none()).is_none()
        };
        if aliases == Value::NIL {
            return crate::properties::Key::of(property).is_none_or(unset) && unset(crate::properties::Key::CATEGORY);
        }
        self.deciding_keys(property).is_ok_and(|keys| keys.into_iter().all(unset))
    }
    /// The text properties whose runs decide PROPERTY's char-property
    /// value: its own, `category`, and its `char-property-alias-alist`
    /// aliases. A PROPERTY that is no symbol has no runs of its own.
    pub(crate) fn deciding_keys(&self, property: Value) -> Result<Vec<crate::properties::Key>> {
        let mut keys: Vec<_> = crate::properties::Key::of(property).into_iter().collect();
        for key in std::iter::once(crate::properties::Key::CATEGORY).chain(self.annotation_alias_keys(property)?) {
            if !keys.contains(&key) { keys.push(key); }
        }
        Ok(keys)
    }
    /// The display ignores an overlay whose `window' property names
    /// another window (xdisp.c load_overlay_strings).
    pub(crate) fn overlay_applies_to(&self, overlay: Value, window: Value) -> bool {
        let named = self.names.get("window")
            .map_or(Ok(Value::NIL), |&slot| self.overlay_get(overlay, Value::reference(slot + 1, 7)))
            .unwrap_or(Value::NIL);
        !matches!(self.object_if(named), Some(Object::Window(_))) || named == window
    }
    /// An overlay's start and end as character positions, if it is live.
    pub(crate) fn overlay_positions(&self, overlay: Value) -> Result<Option<(i64, i64)>> {
        let Some((start, end)) = self.overlay_range(overlay)? else { return Ok(None) };
        let text = self.annotated(self.overlay(overlay)?.buffer)?;
        let position = |byte: u32| text.char_of_byte(ByteOffset(byte as usize)).map(|c| c.0 as i64 + 1);
        Ok(Some((position(start)?, position(end)?)))
    }

    /// editfns.c Fget_pos_property: the PROPERTY a character inserted at
    /// POSITION would get, from the highest overlay that would cover it,
    /// else from the text property it would inherit (textprop.c
    /// text_property_stickiness).
    pub(crate) fn get_pos_property_values(
        &mut self,
        position: Value,
        property: Value,
        object: Value,
    ) -> std::result::Result<Value, crate::prim::Fault> {
        use crate::prim::Fault;
        let pos = self.scalar_position(position).map_err(Fault::Error)?;
        let object = match self.object_if(object) {
            _ if object == Value::NIL => self.current_annotation_buffer().map_err(Fault::Error)?,
            Some(Object::Window(w)) => w.buffer,
            _ => object,
        };
        // Fget_text_property: (args-out-of-range AT AT) outside the text.
        let raw_at = |vm: &mut Self, at: i64| -> std::result::Result<Vec<(crate::properties::Key, Value)>, Fault> {
            match usize::try_from(at).ok().map(|at| vm.annotation_raw(object, at)) {
                Some(Ok(raw)) => Ok(raw),
                Some(Err(e)) if e != "index out of range" => Err(Fault::Error(e)),
                _ => {
                    let at = Value::integer(at).map_err(Fault::Error)?;
                    let condition = vm.intern("args-out-of-range");
                    let data = vm.list_value(&[at, at]);
                    Err(Fault::Signal(condition, data))
                }
            }
        };
        let text_property = |vm: &mut Self, at: i64, key: Value| -> std::result::Result<Value, Fault> {
            let raw = raw_at(vm, at)?;
            vm.annotation_resolve(&raw, key).map_err(Fault::Error)
        };
        // A unibyte buffer's overlays and its narrowing are its mirror's.
        if matches!(self.object_if(object), Some(Object::ByteBuffer(_))) {
            self.mirror_shown(object).map_err(Fault::Error)?;
        }
        if self.overlay_store(object).is_none() {
            return text_property(self, pos, property);
        }
        let b = self.annotated(object).map_err(Fault::Error)?;
        let begv = b.char_of_byte(b.accessible().start).map_err(Fault::Error)?.0 as i64 + 1;
        let max = b.len_chars() as i64 + 1;
        let byte = |n: i64| b.byte_of_char(CharOffset((n.clamp(1, max) - 1) as usize)).map(|b| b.0 as u32);
        let (at, low, high) = (byte(pos), byte(pos - 1), byte(pos + 1));
        let (at, low, high) = (at.map_err(Fault::Error)?, low.map_err(Fault::Error)?, high.map_err(Fault::Error)?);
        let mut candidates = Vec::new();
        // ITREE_FOREACH (posn - 1, posn + 1): every overlay meeting that span.
        self.visit_overlay_bytes(object, ByteOffset(low as usize)..ByteOffset(high as usize), false, |overlay, _| candidates.push(overlay))
            .map_err(Fault::Error)?;
        let mut having: Vec<(SortItem, Value)> = vec![];
        for overlay in candidates {
            let value = self.overlay_property(overlay, property).map_err(Fault::Error)?;
            let Some((start, end)) = self.overlay_range(overlay).map_err(Fault::Error)? else { continue };
            let o = self.overlay(overlay).map_err(Fault::Error)?;
            let covers = start <= at && at <= end
                && !(start == at && o.front == Bias::Right)
                && !(end == at && o.rear != Bias::Right);
            if value == Value::NIL || !covers { continue; }
            having.push((self.overlay_sort_item(overlay).map_err(Fault::Error)?, value));
        }
        if let Some((_, value)) = crate::overlay_order::highest_overlay(having, |h| h.0) { return Ok(value); }
        // text_property_stickiness: rear-sticky by default, unless
        // text-property-default-nonsticky or rear-nonsticky says otherwise;
        // front-sticky inherits from after; a conflict prefers the side
        // whose value is non-nil, rear first.
        let nonsticky = self.slot("text-property-default-nonsticky");
        let defaults = self.variable_value(nonsticky).map_err(Fault::Error)?;
        let mut default = Value::NIL;
        let mut tail = defaults;
        while let Ok((entry, rest)) = self.cons_pair(tail) {
            if self.cons_pair(entry).is_ok_and(|(key, _)| key == property) { default = entry; break; }
            tail = rest;
        }
        let ignore_previous = pos <= begv;
        let member = |vm: &Self, mut list: Value| -> bool {
            while let Ok((item, rest)) = vm.cons_pair(list) {
                if item == property { return true; }
                list = rest;
            }
            false
        };
        let rear_sticky = !(ignore_previous || self.cons_pair(default).is_ok_and(|(_, tail)| tail != Value::NIL)) && {
            let key = self.intern("rear-nonsticky");
            let rear = text_property(self, pos - 1, key)?;
            !(if self.cons_pair(rear).is_ok() { member(self, rear) } else { rear != Value::NIL })
        };
        let key = self.intern("front-sticky");
        let front = text_property(self, pos, key)?;
        let front_sticky = front == Value::TRUE || (self.cons_pair(front).is_ok() && member(self, front));
        let stickiness = match (rear_sticky, front_sticky) {
            (true, false) => -1,
            (false, true) => 1,
            (false, false) => 0,
            (true, true) => if ignore_previous || text_property(self, pos - 1, property)? == Value::NIL { 1 } else { -1 },
        };
        match stickiness {
            1 => text_property(self, pos, property),
            -1 if pos > begv => text_property(self, pos - 1, property),
            _ => Ok(Value::NIL),
        }
    }

    pub(super) fn annotation_primitive(&mut self, p: Primitive, start: usize, n: usize) -> Result<Value> {
        use Primitive::*;
        if p == GetCharProperty {
            if !(2..=3).contains(&n) { return Err("wrong primitive arity".into()); }
            let object = if n == 3 { self.mutator.stack[start + 2] } else { Value::NIL };
            return self.get_char_property_values(self.mutator.stack[start], self.mutator.stack[start + 1], object);
        }
        if (p as usize) < MakeMarker as usize {
            return self.text_annotation_primitive(p, start, n);
        }
        if !annotation_arity(p, n) { return Err("wrong primitive arity".into()); }
        let mut fixed = [Value::NIL; 5];
        let variable = if n > 5 {
            Some(self.mutator.stack[start..start + n].to_vec())
        } else {
            fixed[..n].copy_from_slice(&self.mutator.stack[start..start + n]);
            None
        };
        let args = variable.as_deref().unwrap_or(&fixed[..n.min(5)]);
        let x = args.first().copied().unwrap_or(Value::NIL);
        match p {
            InsertBeforeMarkers => self.insert_before_markers_primitive(args),
            MakeOverlay => self.make_overlay_primitive(args),
            MoveOverlay => self.move_overlay_primitive(x, args),
            DeleteOverlay => self.delete_overlay_object(x).map(|()| Value::NIL),
            OverlayStart | OverlayEnd => self.overlay_position_value(p, x),
            OverlayGet => self.overlay_get(x, args[1]),
            OverlayPut => self.overlay_put_primitive(x, args),
            RemoveOverlays => self.remove_overlays_primitive(args),
            OverlaysAt | OverlaysIn | NextOverlayChange => self.query_overlays_primitive(p, args),
            _ => self.marker_primitive(p, x, args),
        }
    }

    fn marker_primitive(&mut self, p: Primitive, x: Value, args: &[Value]) -> Result<Value> {
        use Primitive::*;
        let n = args.len();
        match p {
            MakeMarker => Ok(self.allocate_object(Object::Marker(Box::new(Marker {
                buffer: Value::NIL,
                anchor: None,
                bias: Bias::Left, last_position: 0
            })))),
            SetMarker => {
                let buffer = if n == 3 && args[2] != Value::NIL {
                    args[2]
                } else {
                    self.current_marker_buffer()?
                };
                self.set_marker_object(x, args[1], buffer)
            }
            CopyMarker => self.copy_marker_primitive(x, args),
            MarkerPosition => self.marker_position_value(x),
            MarkerBuffer => Ok(self.marker(x)?.buffer),
            MarkerInsertionType => Ok(if self.marker(x)?.bias == Bias::Right {
                Value::TRUE
            } else {
                Value::NIL
            }),
            SetMarkerInsertionType => {
                self.set_marker_bias(x, annotation_bias(args[1]))?;
                Ok(args[1])
            }
            _ => Err("annotation primitive required".into()),
        }
    }

    fn copy_marker_primitive(&mut self, x: Value, args: &[Value]) -> Result<Value> {
        let n = args.len();
        // Fcopy_marker: no MARKER makes a marker pointing nowhere.
        if x == Value::NIL {
            let bias = if n == 2 { annotation_bias(args[1]) } else { Bias::Left };
            return Ok(self.allocate_object(Object::Marker(Box::new(Marker { buffer: Value::NIL, anchor: None, bias, last_position: 0 }))));
        }
        let pos = if x.as_integer().is_ok() {
            x
        } else {
            self.marker_position_value(x)?
        };
        let buffer = if x.as_integer().is_ok() {
            self.current_marker_buffer()?
        } else {
            self.marker(x)?.buffer
        };
        let m = self.allocate_object(Object::Marker(Box::new(Marker {
            buffer: Value::NIL,
            anchor: None,
            bias: if n == 2 { annotation_bias(args[1]) } else { Bias::Left },
            last_position: 0,
        })));
        self.set_marker_object(m, pos, buffer)
    }

    fn insert_before_markers_primitive(&mut self, args: &[Value]) -> Result<Value> {
        let index = self.buffer_index()?;
        if !self.text_at(index)?.multibyte() {
            let (bytes, properties) = self.unibyte_insertion(args)?;
            let at = self.text_at(index)?.point();
            self.text_at_mut(index)?.replace_with_bias(at..at, &bytes, true)?;
            if !properties.is_empty() {
                let (runs, uninterned) = properties.into_runs_of_len(bytes.len());
                if let Object::ByteBuffer(b) = self.objects.entry_mut(index) {
                    b.had_intervals = true;
                    b.has_uninterned_key |= uninterned;
                    b.store_mut().splice_props(at.0..at.0 + bytes.len(), runs);
                }
            }
            self.display_state.version += 1;
            return Ok(Value::NIL);
        }
        let buffer = self.current_annotation_buffer()?;
        let mut properties = data::StringProperties::default();
        let bytes = self.insertion_text(args, &mut properties)?;
        let marks = self.family_record(index);
        let at = self.text(buffer)?.point();
        let edited = self.text_mut(buffer)?.replace_with_bias(at..at, &bytes, true);
        if edited.is_ok() && !properties.is_empty() {
            let (runs, uninterned) = properties.into_runs_of_len(bytes.len());
            self.annotated_mut(buffer)?.prop_splice(at.0..at.0 + bytes.len(), runs, uninterned);
        }
        self.family_fetch(marks);
        edited?;
        // An insertion empties no overlay; GNU's evaporates nothing.
        Ok(Value::NIL)
    }

    fn make_overlay_primitive(&mut self, args: &[Value]) -> Result<Value> {
        let n = args.len();
        let buffer = if n > 2 && args[2] != Value::NIL {
            args[2]
        } else {
            self.current_annotation_buffer()?
        };
        // Validate before creating identity.
        self.require_live_buffer(buffer)?;
        self.mirror_shown(buffer)?;
        self.overlay_position(buffer, args[0], true)?;
        self.overlay_position(buffer, args[1], true)?;
        let o = self.allocate_object(Object::Overlay(Box::new(Overlay {
            buffer: Value::NIL,
            id: None,
            front: if n > 3 { annotation_bias(args[3]) } else { Bias::Left },
            rear: if n > 4 { annotation_bias(args[4]) } else { Bias::Left },
            properties: Vec::new(),
            inserted: 0,
        })));
        self.move_overlay_object(o, args[0], args[1], buffer)
    }

    fn move_overlay_primitive(&mut self, x: Value, args: &[Value]) -> Result<Value> {
        let n = args.len();
        let buffer = if n == 4 && args[3] != Value::NIL {
            args[3]
        } else {
            let b = self.overlay(x)?.buffer;
            if b == Value::NIL {
                self.current_annotation_buffer()?
            } else {
                b
            }
        };
        self.move_overlay_object(x, args[1], args[2], buffer)
    }

    fn overlay_position_value(&self, p: Primitive, x: Value) -> Result<Value> {
        if let Some((a, b)) = self.overlay_range(x)? {
            let buffer = self.annotated(self.overlay(x)?.buffer)?;
            Value::integer(
                (buffer
                    .char_of_byte(ByteOffset(
                        if p == Primitive::OverlayStart { a } else { b } as usize
                    ))?
                    .0
                    + 1) as i64,
            )
        } else {
            Ok(Value::NIL)
        }
    }

    fn overlay_put_primitive(&mut self, x: Value, args: &[Value]) -> Result<Value> {
        // Foverlay_put: nothing a window shows changes while the
        // value is `eq' both to the overlay's own, which display
        // reads for some properties, and to the one the overlay
        // gave, through its category when it had none of its own.
        let own = self.overlay(x)?.properties.iter().find(|(k, _)| *k == args[1]).map_or(Value::NIL, |&(_, v)| v);
        let changed = own != args[2] || self.overlay_get(x, args[1]).map_or(true, |old| old != args[2]);
        let Object::Overlay(o) = self.object_mut(x)? else {
            unreachable!()
        };
        if let Some((_, v)) = o.properties.iter_mut().find(|(k, _)| *k == args[1]) {
            *v = args[2];
        } else {
            o.properties.push((args[1], args[2]));
        }
        if changed { self.overlay_changed(x)?; }
        if self.overlay(x)?.buffer != Value::NIL
            && args[2] != Value::NIL
            && args[1]
                .index(7)
                .ok()
                .and_then(|i| i.checked_sub(1))
                .is_some_and(|i| self.names.get("evaporate") == Some(&i))
            && self.overlay_range(x)?.is_some_and(|(a, b)| a == b)
        {
            self.delete_overlay_object(x)?;
        }
        Ok(args[2])
    }

    fn query_overlays_primitive(&mut self, p: Primitive, args: &[Value]) -> Result<Value> {
        use Primitive::*;
        let buffer = self.current_annotation_buffer()?;
        let (a, b) = if p == OverlaysIn {
            let Some((beg, end)) = self.overlays_in_bounds(buffer, args[0], args[1])? else { return Ok(Value::NIL); };
            let a = self.overlay_position(buffer, beg, false)?;
            let b = self.overlay_position(buffer, end, false)?;
            (a.min(b), a.max(b))
        } else {
            let a = match self.overlay_position(buffer, args[0], false) {
                // No overlay contains a position outside the buffer.
                Err(e) if p == OverlaysAt && e == "index out of range" => return Ok(Value::NIL),
                a => a?,
            };
            (a, a)
        };
        let target = self.annotated(buffer)?;
        if p == NextOverlayChange {
            let next = target.store().overlays().next_change(
                target.overlay_owner,
                a as usize,
                target.accessible().end.0,
            );
            return Value::integer((target.char_of_byte(ByteOffset(next))?.0 + 1) as i64);
        }
        let mut found = Vec::new();
        target.store().overlays().visit_in(
            target.overlay_owner,
            a as usize,
            b as usize,
            p == OverlaysAt,
            b as usize == target.len_bytes(),
            &mut |id, _, _| {
                if let Some(&v) = target.overlay_values.get(&id) {
                    found.push(v);
                }
            },
        );
        let sorted = args.get(1).copied().unwrap_or(Value::NIL);
        if p == OverlaysAt && sorted != Value::NIL {
            let found = self.sort_overlays_for(found, sorted)?;
            return Ok(self.list_value(&found.into_iter().rev().collect::<Vec<_>>()));
        }
        Ok(self.list_value(&found))
    }

    fn remove_overlays_primitive(&mut self, args: &[Value]) -> Result<Value> {
        let buffer = self.current_annotation_buffer()?;
        let target = self.annotated(buffer)?;
        let bound = |i: usize, default: ByteOffset| {
            let value = args.get(i).copied().unwrap_or(Value::NIL);
            if value == Value::NIL { Ok(default.0 as u32) } else { self.overlay_position(buffer, value, false) }
        };
        let a = bound(0, target.accessible().start)?;
        let b = bound(1, target.accessible().end)?;
        let (a, b) = (a.min(b), a.max(b));
        let key = args.get(2).copied().unwrap_or(Value::NIL);
        let value = args.get(3).copied().unwrap_or(Value::NIL);
        if self.remove_covers_index(buffer, a, b, key, value)? {
            self.clear_overlay_index(buffer)?;
            return Ok(Value::NIL);
        }
        let mut found = Vec::new();
        target.store().overlays().visit_in(
            target.overlay_owner,
            a as usize,
            b as usize,
            false,
            b as usize == target.len_bytes(),
            &mut |id, _, _| {
                if let Some(&v) = target.overlay_values.get(&id) {
                    found.push(v);
                }
            },
        );
        for overlay in found {
            if self.overlay_get(overlay, key)? == value {
                self.exclude_overlay_span(buffer, overlay, a, b)?;
            }
        }
        Ok(Value::NIL)
    }

    fn exclude_overlay_span(&mut self, buffer: Value, overlay: Value, a: u32, b: u32) -> Result<()> {
        let Some((s, e)) = self.overlay_range(overlay)? else { return Ok(()) };
        let position = |vm: &Self, at| {
            Value::integer((vm.annotated(buffer)?.char_of_byte(ByteOffset(at as usize))?.0 + 1) as i64)
        };
        if s < a && e > b {
            let mut left = self.overlay(overlay)?.clone();
            left.buffer = Value::NIL;
            left.id = None;
            left.front = Bias::Left;
            left.rear = Bias::Left;
            let copy = self.allocate_object(Object::Overlay(Box::new(left)));
            self.move_overlay_object(copy, position(self, s)?, position(self, a)?, buffer)?;
            self.move_overlay_object(overlay, position(self, b)?, position(self, e)?, buffer)?;
        } else if s < a {
            self.move_overlay_object(overlay, position(self, s)?, position(self, a)?, buffer)?;
        } else if e > b {
            self.move_overlay_object(overlay, position(self, b)?, position(self, e)?, buffer)?;
        } else {
            self.delete_overlay_object(overlay)?;
        }
        Ok(())
    }
}

fn annotation_arity(p: Primitive, n: usize) -> bool {
    use Primitive::*;
    match p {
        MakeMarker => n == 0,
        SetMarker => (2..=3).contains(&n),
        MoveOverlay => (3..=4).contains(&n),
        CopyMarker => n <= 2,
        MarkerPosition | MarkerBuffer | MarkerInsertionType | DeleteOverlay | OverlayStart
        | OverlayEnd | NextOverlayChange => n == 1,
        OverlaysAt => (1..=2).contains(&n),
        SetMarkerInsertionType | OverlayGet | OverlaysIn => n == 2,
        OverlayPut => n == 3,
        MakeOverlay => (2..=5).contains(&n),
        RemoveOverlays => n <= 4,
        InsertBeforeMarkers => true,
        _ => false,
    }
}

fn annotation_bias(value: Value) -> Bias {
    if value == Value::NIL { Bias::Left } else { Bias::Right }
}

impl Vm {
    pub(crate) fn next_property_change_values(
        &mut self,
        position: Value,
        object: Value,
        limit: Value,
    ) -> crate::prim::Out {
        use crate::prim::Fault;
        if limit == Value::TRUE {
            return Err(Fault::Error(
                "raw text-property interval boundaries (LIMIT t) are not implemented".into(),
            ));
        }
        let limit = if limit == Value::NIL {
            None
        } else {
            Some(self.text_property_position(limit)?)
        };
        let object = self.property_query_object(object)?;
        let (_, bytes, _) = self.property_query_cursor(object, position, false)?;
        let next = self.property_next_text_boundary(object, bytes.start, bytes.end);
        let next = self.property_query_scalar(object, next)?;
        let end = self.property_query_scalar(object, bytes.end)?;
        if next < end && limit.is_none_or(|limit| next < limit) {
            return Value::integer(next).map_err(Fault::Error);
        }
        limit.map_or(Ok(Value::NIL), |n| Value::integer(n).map_err(Fault::Error))
    }

    /// textprop.c Ftext_property_not_all: the first position in START..END
    /// whose PROPERTY (as `get-text-property' reads it) is not eq to VALUE.
    /// A property is constant within an interval, so a per-position scan
    /// returns GNU's interval start.
    pub(crate) fn text_property_not_all_values(
        &mut self,
        start: Value,
        end: Value,
        property: Value,
        value: Value,
        object: Value,
    ) -> crate::prim::Out {
        self.text_property_scan(start, end, property, value, object, false)
    }

    /// textprop.c Ftext_property_any.
    pub(crate) fn text_property_any_values(
        &mut self,
        start: Value,
        end: Value,
        property: Value,
        value: Value,
        object: Value,
    ) -> crate::prim::Out {
        self.text_property_scan(start, end, property, value, object, true)
    }

    /// The first position from START to END whose PROPERTY is (EQUAL) or is
    /// not (otherwise) `eq' to VALUE.
    fn text_property_scan(
        &mut self,
        start: Value,
        end: Value,
        property: Value,
        value: Value,
        object: Value,
        equal: bool,
    ) -> crate::prim::Out {
        use crate::prim::Fault;
        let object = self.property_query_object(object)?;
        // CHECK_STRING_OR_BUFFER comes first in validate_interval_range.
        if self.str_view(object).is_none() && !matches!(self.object_if(object), Some(Object::Buffer(_) | Object::ByteBuffer(_))) {
            return Err(Fault::Wrong("buffer-or-string-p", object));
        }
        let (mut from, mut to) = (self.text_property_position(start)?, self.text_property_position(end)?);
        // validate_interval_range answers an empty range before checking it.
        if from == to { return Ok(Value::NIL); }
        if from > to { std::mem::swap(&mut from, &mut to); }
        // validate_interval_range: BEGV..ZV of a buffer, 0..length of a string.
        let (low, high) = if let Some(string) = self.str_view(object) { (0, string.len() as i64) } else {
            let text = self.object_if(object).and_then(|o| crate::text_access::TextRef::of(o).ok());
            let text = text.ok_or_else(|| Fault::Wrong("buffer-or-string-p", object))?;
            text.bounds().map_err(Fault::Error)?
        };
        if from < low || to > high { return Err(Fault::Range(start, end)); }
        // No text or no property intervals: GNU consults no plist at all,
        // not even default-text-properties.
        let intervals = self.object_prop_runs(object).is_some_and(|r| !r.props_is_empty());
        // Every position's PROPERTY is then nil.
        if low == high || !intervals {
            return Ok(if (value == Value::NIL) != equal { Value::NIL } else { Value::integer(from).map_err(Fault::Error)? });
        }
        if let Some(bytes) = self.property_run_bytes(object, from, to)
            && let Some(runs) = self.object_prop_runs(object)
        {
            if let Some(sk) = self.direct_prop_key(runs, property)? {
                let pool = &self.store_pool;
                let hit = runs.prop_unlike_by(romacs_store::Dir::Forward, bytes.start.0..bytes.end.0, sk, |p| {
                    (p.map_or(Value::NIL, |x| pool.resolve(&x.value)) == value) != equal
                });
                return match hit {
                    Some(byte) => Value::integer(self.property_query_scalar(object, ByteOffset(byte))?).map_err(Fault::Error),
                    None => Ok(Value::NIL),
                };
            }
            let found = self.property_value_runs(
                romacs_store::Dir::Forward,
                runs,
                property,
                bytes,
                |run, here| ((here == value) == equal).then_some(run.start),
            )?;
            if let RunWalk::Walked(found) = found {
                let Some(byte) = found else { return Ok(Value::NIL) };
                return Value::integer(self.property_query_scalar(object, byte)?).map_err(Fault::Error);
            }
        }
        for at in from..to {
            let raw = self.annotation_raw(object, at as usize).map_err(Fault::Error)?;
            if (self.annotation_resolve(&raw, property).map_err(Fault::Error)? == value) == equal {
                return Value::integer(at).map_err(Fault::Error);
            }
        }
        Ok(Value::NIL)
    }

    /// The bytes of OBJECT's characters FROM to TO, validated positions of
    /// a string or buffer; None for another object.
    fn property_run_bytes(&self, object: Value, from: i64, to: i64) -> Option<std::ops::Range<ByteOffset>> {
        let byte = |at: i64| match self.object_if(object)? {
            Object::String(s) | Object::RawString(s) => s.byte_offset(CharOffset(usize::try_from(at).ok()?)).map(ByteOffset),
            Object::Buffer(b) => b.byte_of_char(CharOffset(usize::try_from(at - 1).ok()?)).ok(),
            Object::ByteBuffer(_) => Some(ByteOffset(usize::try_from(at - 1).ok()?)),
            _ => None,
        };
        Some(byte(from)?..byte(to)?)
    }

    /// When PROP's textget in RUNS depends only on PROP itself (no `category`
    /// in RUNS, no active alias of PROP in RUNS, and no non-nil default),
    /// return its store key for O(1)/O(log n) monoid queries.
    fn direct_prop_key(
        &self,
        runs: &romacs_store::Runs<romacs_store::PropSet<crate::store_val::StoreVal>>,
        prop: Value,
    ) -> std::result::Result<Option<romacs_store::props::Key>, crate::prim::Fault> {
        use crate::prim::Fault;
        let Some(name) = crate::properties::Key::of(prop) else {
            return Ok(None);
        };
        if runs.has_prop_key(crate::store_val::store_key(crate::properties::Key::CATEGORY)) {
            return Ok(None);
        }
        let (alist, defaults) = self.textget_variables();
        if defaults != Value::NIL
            && self.annotation_plist(defaults, prop).map_err(Fault::Error)?.is_some_and(|v| v != Value::NIL)
        {
            return Ok(None);
        }
        if alist != Value::NIL {
            let mut tail = self.annotation_alias_tail(alist, prop).map_err(Fault::Error)?;
            for _ in 0..self.annotation_list_length(tail).map_err(Fault::Error)? {
                let (alias, rest) = self.cons_pair(tail).map_err(Fault::Error)?;
                if crate::properties::Key::of(alias)
                    .is_none_or(|k| runs.has_prop_key(crate::store_val::store_key(k)))
                {
                    return Ok(None);
                }
                tail = rest;
            }
        }
        Ok(Some(crate::store_val::store_key(name)))
    }

    /// One directional single-property change query over any buffer or string's RUNS.
    fn single_property_change_in_runs(
        &self,
        dir: romacs_store::Dir,
        runs: &romacs_store::Runs<romacs_store::PropSet<crate::store_val::StoreVal>>,
        bytes: std::ops::Range<ByteOffset>,
        prop: Value,
    ) -> std::result::Result<RunWalk<ByteOffset>, crate::prim::Fault> {
        if let Some(sk) = self.direct_prop_key(runs, prop)? {
            let pool = &self.store_pool;
            let (at, limit) = match dir {
                romacs_store::Dir::Forward => (bytes.start.0, bytes.end.0),
                romacs_store::Dir::Backward => (bytes.end.0, bytes.start.0),
            };
            let (hit, _) = runs.single_prop_change_by_counted(dir, at, limit, sk, |a, b| {
                let v = |p: Option<&romacs_store::props::Prop<crate::store_val::StoreVal>>| p.map_or(Value::NIL, |x| pool.resolve(&x.value));
                v(a) == v(b)
            });
            return Ok(RunWalk::Walked((hit != limit).then_some(ByteOffset(hit))));
        }
        let mut here = None;
        self.property_value_runs(dir, runs, prop, bytes, |run, value| {
            let edge = match dir {
                romacs_store::Dir::Forward => run.start,
                romacs_store::Dir::Backward => run.end,
            };
            (*here.get_or_insert(value) != value).then_some(edge)
        })
    }

    fn resolve_run_value(
        &self,
        values: &[(crate::properties::Key, Value)],
        prop: Value,
        unset: &mut Option<Value>,
    ) -> std::result::Result<Value, crate::prim::Fault> {
        if let (true, Some(value)) = (values.is_empty(), *unset) {
            return Ok(value);
        }
        let value = self.annotation_resolve(values, prop).map_err(crate::prim::Fault::Error)?;
        if values.is_empty() {
            *unset = Some(value);
        }
        Ok(value)
    }

    fn step_key_run(
        &self,
        runs: &romacs_store::Runs<romacs_store::PropSet<crate::store_val::StoreVal>>,
        dir: romacs_store::Dir,
        at: usize,
        limit: usize,
        active: &[(crate::properties::Key, romacs_store::Key)],
    ) -> (std::ops::Range<usize>, Vec<(crate::properties::Key, Value)>) {
        if active.is_empty() {
            return match dir {
                romacs_store::Dir::Forward => (at..limit, Vec::new()),
                romacs_store::Dir::Backward => (limit..at, Vec::new()),
            };
        }
        let sample = match dir {
            romacs_store::Dir::Forward => at,
            romacs_store::Dir::Backward => at - 1,
        };
        let values = runs.at(sample).map_or_else(Vec::new, |(set, _)| {
            active.iter().filter_map(|&(k, sk)| set.get(sk).map(|p| (k, self.store_pool.resolve(&p.value)))).collect()
        });
        let next = active.iter().fold(limit, |lim, &(_, sk)| match dir {
            romacs_store::Dir::Forward => lim.min(runs.single_prop_change(dir, at, lim, sk).0),
            romacs_store::Dir::Backward => lim.max(runs.single_prop_change(dir, at, lim, sk).0),
        });
        match dir {
            romacs_store::Dir::Forward => (at..next, values),
            romacs_store::Dir::Backward => (next..at, values),
        }
    }

    /// RUNS in BYTES as stretches over which textget of PROP is one value,
    /// in DIR (`Forward` or `Backward`), until F answers one.
    fn property_value_runs<T>(
        &self,
        dir: romacs_store::Dir,
        runs: &romacs_store::Runs<romacs_store::PropSet<crate::store_val::StoreVal>>,
        prop: Value,
        bytes: std::ops::Range<ByteOffset>,
        mut f: impl FnMut(std::ops::Range<ByteOffset>, Value) -> Option<T>,
    ) -> std::result::Result<RunWalk<T>, crate::prim::Fault> {
        let Some(name) = crate::properties::Key::of(prop) else { return Ok(RunWalk::ByPosition) };
        let mut keys = vec![name, crate::properties::Key::CATEGORY];
        let mut looked_up = false;
        let (mut cur, limit) = match dir {
            romacs_store::Dir::Forward => (bytes.start.0, bytes.end.0),
            romacs_store::Dir::Backward => (bytes.end.0, bytes.start.0),
        };
        let mut unset = None;
        'walk: loop {
            let active: Vec<_> = keys.iter().filter_map(|&k| {
                let sk = crate::store_val::store_key(k);
                runs.has_prop_key(sk).then_some((k, sk))
            }).collect();
            while match dir { romacs_store::Dir::Forward => cur < limit, romacs_store::Dir::Backward => cur > limit } {
                let (span, values) = self.step_key_run(runs, dir, cur, limit, &active);
                if !looked_up && !values.iter().any(|(k, _)| *k == name) {
                    looked_up = true;
                    let Ok(aliases) = self.annotation_alias_keys(prop) else { return Ok(RunWalk::ByPosition) };
                    if !aliases.is_empty() {
                        keys.extend(aliases);
                        continue 'walk;
                    }
                }
                let here = self.resolve_run_value(&values, prop, &mut unset)?;
                if let Some(answer) = f(ByteOffset(span.start)..ByteOffset(span.end), here) {
                    return Ok(RunWalk::Walked(Some(answer)));
                }
                cur = match dir { romacs_store::Dir::Forward => span.end, romacs_store::Dir::Backward => span.start };
            }
            return Ok(RunWalk::Walked(None));
        }
    }

    pub(crate) fn next_single_char_property_change_values(
        &mut self,
        position: Value,
        property: Value,
        object: Value,
        limit: Value,
    ) -> crate::prim::Out {
        use crate::prim::Fault;
        let object = self.property_query_object(object)?;
        let string = self.str_view(object).is_some();
        if !string
            && !matches!(
                self.object_if(object),
                Some(Object::Buffer(_) | Object::ByteBuffer(_))
            )
        {
            return Err(Fault::Wrong("bufferp", object));
        }
        if string {
            return self.property_single_change(position, property, object, limit, true);
        }
        self.require_live_buffer(object).map_err(Fault::Error)?;
        let current = self.buffer_cell();
        self.set_buffer_cell(object);
        let result = self.property_single_change(position, property, object, limit, false);
        self.set_buffer_cell(current);
        result
    }

    /// textprop.c Fprevious_single_char_property_change: walking back from
    /// POSITION over text-property and overlay boundaries, the first where
    /// PROPERTY's char-property value before it differs from the value
    /// before POSITION; else LIMIT (default BEGV).
    pub(crate) fn previous_single_char_property_change_values(
        &mut self,
        position: Value,
        property: Value,
        object: Value,
        limit: Value,
    ) -> crate::prim::Out {
        use crate::prim::Fault;
        if self.str_view(object).is_some() {
            let found = self.previous_property_change_values(position, Some(property), object, limit)?;
            return match () {
                _ if found != Value::NIL => Ok(found),
                _ if limit == Value::NIL => Ok(Value::integer(0).unwrap()),
                _ if limit.integer_value().is_some() => Ok(limit),
                _ => Err(Fault::Wrong("fixnump", limit)),
            };
        }
        let object = self.property_query_object(object)?;
        if !matches!(self.object_if(object), Some(Object::Buffer(_) | Object::ByteBuffer(_))) {
            return Err(Fault::Wrong("bufferp", object));
        }
        self.require_live_buffer(object).map_err(Fault::Error)?;
        let current = self.buffer_cell();
        self.set_buffer_cell(object);
        let result = self.previous_single_char_property_change_here(position, property, limit);
        self.set_buffer_cell(current);
        result
    }

    fn previous_single_char_property_change_here(&mut self, position: Value, property: Value, limit: Value) -> crate::prim::Out {
        use crate::prim::Fault;
        let integer = |n: i64| Value::integer(n).map_err(Fault::Error);
        let object = self.buffer_cell();
        let position = self.text_property_position(position)?;
        let begv = self.property_text_start(object)?.1;
        let limit = if limit == Value::NIL { begv } else { self.text_property_position(limit)? };
        if position <= limit {
            return integer(limit.max(begv));
        }
        let initial = self.char_property_accessible(position - i64::from(position >= 0), property)?;
        if let Some(Object::Buffer(_)) = self.object_if(object) {
            if let Some(at) = self.previous_value_change(object, property, initial, (position, limit.max(begv))).map_err(Fault::Error)? {
                return integer(at);
            }
            // As the walk below: BEGV is its last step.
            if begv > limit && self.char_property_accessible(begv - 1, property)? != initial {
                return integer(begv);
            }
            return integer(limit);
        }
        // Fprevious_char_property_change's steps: each is the nearest
        // overlay endpoint or text-property boundary before the last, never
        // below BEGV, so BEGV ends the walk.
        let boundaries = self.char_property_boundaries_before(object, position, limit.max(begv))?;
        for at in boundaries.into_iter().chain([begv]) {
            if at <= limit { break; }
            if self.char_property_accessible(at - 1, property)? != initial {
                return integer(at);
            }
        }
        integer(limit)
    }

    /// Fprevious_single_char_property_change's walk in OBJECT, a multibyte
    /// buffer and the current one: from POSITION back to FLOOR, the nearest
    /// position whose character before reads PROPERTY other than INITIAL,
    /// if any is above FLOOR. It steps from one boundary to the nearest
    /// before it, as GNU's does, over the runs of the keys that decide
    /// PROPERTY and the overlays' ends, which hold every place its value
    /// can change: a walk costs the boundaries it passes, not the buffer's.
    fn previous_value_change(&self, object: Value, property: Value, initial: Value, (position, floor): (i64, i64)) -> Result<Option<i64>> {
        let Object::Buffer(b) = self.object(object)? else { return Err("multibyte buffer required".into()) };
        let byte = |n: i64| b.byte_of_char(CharOffset((n.clamp(1, b.len_chars() as i64 + 1) - 1) as usize));
        let (floor, mut at) = (byte(floor)?, byte(position)?.min(b.accessible().end));
        // A malformed alias list leaves every key deciding.
        let keys = self.deciding_keys(property).ok();
        loop {
            let text = match &keys {
                Some(keys) => keys.iter().fold(floor, |p, key| {
                    p.max(ByteOffset(b.store().props().single_prop_change(romacs_store::Dir::Backward, at.0, p.0, crate::store_val::store_key(*key)).0))
                }),
                None => ByteOffset(b.store().props().previous_change(at.0, floor.0)),
            };
            let overlay = ByteOffset(b.store().overlays().previous_change(b.overlay_owner, at.0, floor.0));
            let previous = text.max(overlay);
            if previous <= floor {
                return Ok(None);
            }
            if self.char_property_at_byte(object, b.body().char_start_before(previous.0), property, None)?.0 != initial {
                return Ok(Some(b.char_of_byte(previous)?.0 as i64 + 1));
            }
            at = previous;
        }
    }

    /// Fget_char_property in the current buffer: POSITION's PROPERTY from
    /// overlays and text properties, args-out-of-range outside BEGV..ZV.
    pub(crate) fn char_property_accessible(&mut self, position: i64, property: Value) -> crate::prim::Out {
        use crate::prim::Fault;
        let object = self.buffer_cell();
        let at = Value::integer(position).map_err(Fault::Error)?;
        match self.object(object).map_err(Fault::Error)? {
            // Bounded in bytes, so neither edge of the restriction is converted.
            Object::Buffer(b) => {
                let r = b.accessible();
                let byte = usize::try_from(position - 1).ok().and_then(|c| b.byte_of_char(CharOffset(c)).ok());
                let byte = byte.filter(|byte| r.start <= *byte && *byte <= r.end).ok_or_else(|| Fault::Range1(at))?;
                return self.char_property_at_byte(object, byte.0, property, None).map(|hit| hit.0).map_err(Fault::Error);
            }
            Object::ByteBuffer(b) => {
                let (begv, zv) = (b.restriction.start.0 as i64 + 1, b.restriction.end.0 as i64 + 1);
                if position < begv || position > zv {
                    return Err(Fault::Range1(at));
                }
            }
            _ => return Err(Fault::Error("buffer required".into())),
        }
        self.get_char_property_values(at, property, object).map_err(Fault::Error)
    }

    /// The positions above LOW and below POSITION in a unibyte buffer where
    /// a text property run or an overlay starts or ends, nearest first.
    fn char_property_boundaries_before(&self, object: Value, position: i64, low: i64) -> std::result::Result<Vec<i64>, crate::prim::Fault> {
        use crate::prim::Fault;
        let Some(Object::ByteBuffer(b)) = self.object_if(object) else { return Err(Fault::Error("unibyte buffer required".into())) };
        let (low, mut at, mut positions) = (ByteOffset((low - 1).max(0) as usize), ByteOffset((position - 1).max(0) as usize), vec![]);
        while at > low {
            at = ByteOffset(b.store().props().previous_change(at.0, low.0));
            if at > low { positions.push(at.0 as i64 + 1); }
        }
        if let Some(text) = b.shown() {
            let byte = |n: i64| text.byte_of_char(CharOffset((n - 1).clamp(0, b.len_bytes() as i64) as usize)).map(|at| at.0 as u32).map_err(Fault::Error);
            let (from, to) = (byte(low.0 as i64 + 1)?, byte(position)?);
            let mut ends = Vec::new();
            text.store().overlays().visit_in(
                text.overlay_owner,
                from as usize,
                to as usize,
                false,
                to as usize == text.len_bytes(),
                &mut |_, start, end| {
                    ends.extend([start, end].into_iter().filter(|&e| e > from as usize && e < to as usize));
                },
            );
            for end in ends {
                positions.push(text.char_of_byte(ByteOffset(end)).map_err(Fault::Error)?.0 as i64 + 1);
            }
            positions.sort_unstable_by(|a, b| b.cmp(a));
            positions.dedup();
        }
        Ok(positions)
    }

    fn property_single_change(
        &mut self,
        position: Value,
        property: Value,
        object: Value,
        limit: Value,
        string: bool,
    ) -> crate::prim::Out {
        use crate::prim::Fault;
        let mut bound = if string && limit != Value::NIL {
            Some(self.text_property_position(limit)?)
        } else {
            None
        };
        let (position, bytes, end) = self.property_query_cursor(object, position, true)?;
        let initial = self
            .get_char_property_values(
                Value::integer(position).map_err(Fault::Error)?,
                property,
                object,
            )
            .map_err(Fault::Error)?;
        if !string && limit != Value::NIL {
            bound = Some(self.text_property_position(limit)?);
        }
        let bound = if string {
            bound.unwrap_or(end)
        } else {
            bound.unwrap_or(end).min(end)
        };
        if bound <= position {
            return Value::integer(bound).map_err(Fault::Error);
        }
        // In a multibyte buffer only the runs of the text properties that
        // decide PROPERTY can change it: step by those, not by every run
        // (`field-end' over a fontified buffer). A malformed alias list
        // leaves every run deciding.
        let keys = match self.object_if(object) {
            Some(Object::Buffer(_)) if !string => self.deciding_keys(property).ok(),
            _ => None,
        };
        let (mut at, mut steps) = (bytes.start, 0u32);
        while at < bytes.end {
            // A constant property can span millions of other runs.
            steps = steps.wrapping_add(1);
            if steps.is_multiple_of(1024) { self.native_poll()?; }
            let mut next = match (&keys, self.object_if(object)) {
                (Some(keys), Some(Object::Buffer(b))) => keys.iter().fold(bytes.end, |next, key| {
                    next.min(ByteOffset(b.store().props().single_prop_change(romacs_store::Dir::Forward, at.0, next.0, crate::store_val::store_key(*key)).0))
                }),
                _ => self.property_next_text_boundary(object, at, bytes.end),
            };
            if !string {
                next = next.min(
                    self.next_overlay_change_own(object, at)
                        .map_err(Fault::Error)?,
                );
            }
            let scalar = self.property_query_scalar(object, next)?;
            if next >= bytes.end || scalar >= bound {
                break;
            }
            let value = self
                .get_char_property_values(
                    Value::integer(scalar).map_err(Fault::Error)?,
                    property,
                    object,
                )
                .map_err(Fault::Error)?;
            if value != initial {
                return Value::integer(scalar).map_err(Fault::Error);
            }
            at = next;
        }
        Value::integer(bound).map_err(Fault::Error)
    }

    /// The positions in OBJECT's accessible text, from its start, where its
    /// text properties change: the starts of its property runs (GNU's
    /// intervals, merged where their plists are equal).
    pub(crate) fn property_run_starts(&self, object: Value) -> std::result::Result<Vec<i64>, crate::prim::Fault> {
        use crate::prim::Fault;
        let (bytes, start) = match self.object_if(object) {
            Some(Object::Buffer(b)) => {
                let r = b.accessible();
                (r.clone(), b.char_of_byte(r.start).map_err(Fault::Error)?.0 as i64 + 1)
            }
            _ => {
                let len = self.str_view(object).map_or(0, |s| s.bytes().len());
                (ByteOffset(0)..ByteOffset(len), 0)
            }
        };
        let mut starts = vec![start];
        let mut at = bytes.start;
        while at < bytes.end {
            let next = self.property_next_text_boundary(object, at, bytes.end);
            if next >= bytes.end { break; }
            starts.push(self.property_query_scalar(object, next)?);
            at = next;
        }
        Ok(starts)
    }

    /// textget: OBJECT's text property PROP at character POSITION (no
    /// overlays), with category, aliases and default text properties.
    pub(crate) fn property_textget(&self, object: Value, position: i64, prop: Value) -> std::result::Result<Value, crate::prim::Fault> {
        let raw = self.annotation_raw(object, position as usize).map_err(crate::prim::Fault::Error)?;
        self.annotation_resolve(&raw, prop).map_err(crate::prim::Fault::Error)
    }

    /// fix_position of a non-nil LIMIT.
    fn property_limit(&self, limit: Value) -> std::result::Result<Option<i64>, crate::prim::Fault> {
        if limit == Value::NIL { Ok(None) } else { Ok(Some(self.text_property_position(limit)?)) }
    }

    /// textprop.c Fnext_single_property_change: the next position after
    /// POSITION where PROP's text-property value changes, before LIMIT and
    /// the end of OBJECT; else LIMIT.
    pub(crate) fn next_single_property_change_values(&mut self, position: Value, prop: Value, object: Value, limit: Value) -> crate::prim::Out {
        use crate::prim::Fault;
        let object = self.property_query_object(object)?;
        let limit = self.property_limit(limit)?;
        let (pos, bytes, end) = self.property_query_cursor(object, position, false)?;
        let none = || limit.map_or(Ok(Value::NIL), |n| Value::integer(n).map_err(Fault::Error));
        if pos >= end { return none(); }
        // The runs of the properties that decide PROP, from POSITION to
        // LIMIT: the first whose value is not POSITION's starts the change.
        let stop = limit.map_or(end, |l| l.clamp(pos, end));
        if let Some(run_bytes) = self.property_run_bytes(object, pos, stop)
            && let Some(runs) = self.object_prop_runs(object)
            && let RunWalk::Walked(found) = self.single_property_change_in_runs(romacs_store::Dir::Forward, runs, run_bytes, prop)?
        {
            let Some(byte) = found else { return none() };
            return Value::integer(self.property_query_scalar(object, byte)?).map_err(Fault::Error);
        }
        let here = self.property_textget(object, pos, prop)?;
        // The runs after POSITION, one at a time, as GNU walks intervals:
        // the cost is the runs passed, not the object's.
        let mut at = bytes.start;
        loop {
            let next = self.property_next_text_boundary(object, at, bytes.end);
            if next >= bytes.end { return none(); }
            let b = self.property_query_scalar(object, next)?;
            if limit.is_some_and(|l| b >= l) { return none(); }
            if self.property_textget(object, b, prop)? != here { return Value::integer(b).map_err(Fault::Error); }
            at = next;
        }
    }

    /// textprop.c Fprevious_single_property_change (PROP given) and
    /// Fprevious_property_change (PROP None, any property): the previous
    /// position before POSITION where the value changes, after LIMIT and the
    /// start of OBJECT; else LIMIT.
    pub(crate) fn previous_property_change_values(&mut self, position: Value, prop: Option<Value>, object: Value, limit: Value) -> crate::prim::Out {
        use crate::prim::Fault;
        let object = self.property_query_object(object)?;
        let limit = self.property_limit(limit)?;
        let (pos, bytes, _) = self.property_query_cursor(object, position, false)?;
        let none = || limit.map_or(Ok(Value::NIL), |n| Value::integer(n).map_err(Fault::Error));
        let (low, start) = self.property_text_start(object)?;
        let lower = limit.unwrap_or(start);
        if pos <= start { return none(); }
        if let Some(prop) = prop
            && let Some(runs) = self.object_prop_runs(object)
        {
            if limit.is_some_and(|l| l >= pos) {
                return none();
            }
            let lower_pos = limit.map_or(start, |l| l.max(start));
            if let Some(run_bytes) = self.property_run_bytes(object, lower_pos, pos)
                && let RunWalk::Walked(found) = self.single_property_change_in_runs(romacs_store::Dir::Backward, runs, run_bytes, prop)?
            {
                let Some(byte) = found else { return none() };
                return Value::integer(self.property_query_scalar(object, byte)?).map_err(Fault::Error);
            }
        }
        // The run holding the character before POSITION, walked back over
        // runs with the same value of PROP, one run at a time.
        let run = |vm: &Self, at: ByteOffset| -> std::result::Result<(ByteOffset, i64), Fault> {
            let previous = vm.property_previous_text_boundary(object, at, low);
            Ok((previous, vm.property_query_scalar(object, previous)?))
        };
        let (mut at, mut b) = run(self, bytes.start)?;
        if let Some(prop) = prop {
            let here = self.property_textget(object, pos - 1, prop)?;
            while b > start && limit.is_none_or(|l| b > l) && self.property_textget(object, b - 1, prop)? == here {
                (at, b) = run(self, at)?;
            }
        }
        if b <= start || b <= lower { none() } else { Value::integer(b).map_err(Fault::Error) }
    }

    fn property_query_object(
        &mut self,
        object: Value,
    ) -> std::result::Result<Value, crate::prim::Fault> {
        if object != Value::NIL {
            return Ok(object);
        }
        self.buffer_index().map_err(crate::prim::Fault::Error)?;
        Ok(self.buffer_cell())
    }

    fn property_query_cursor(
        &self,
        object: Value,
        position: Value,
        single: bool,
    ) -> std::result::Result<(i64, std::ops::Range<ByteOffset>, i64), crate::prim::Fault> {
        use crate::prim::Fault;
        let string = self.str_view(object);
        if string.is_none()
            && !matches!(
                self.object_if(object),
                Some(Object::Buffer(_) | Object::ByteBuffer(_))
            )
        {
            return Err(Fault::Wrong("buffer-or-string-p", object));
        }
        let number = self.text_property_position(position)?;
        let error = || {
            if single && string.is_none() {
                Fault::Range1(Value::integer(number).expect("fix_position yields a fixnum"))
            } else {
                Fault::Range(position, position)
            }
        };
        if let Some(string) = string {
            if number < 0 || number as u64 > string.len() as u64 {
                return Err(error());
            }
            let byte = match self.object_if(object) {
                Some(Object::String(s) | Object::RawString(s)) => {
                    s.byte_offset(CharOffset(number as usize)).unwrap()
                }
                Some(Object::Bytes(_)) => number as usize,
                _ => string
                    .chars()
                    .take(number as usize)
                    .map(|code| crate::lstring::char_string(code, &mut [0; 5]))
                    .sum(),
            };
            return Ok((
                number,
                ByteOffset(byte)..ByteOffset(string.bytes().len()),
                string.len() as i64,
            ));
        }
        let text = self.text(object).map_err(Fault::Error)?;
        let (min, max) = text.bounds().map_err(Fault::Error)?;
        if number < min || number > max {
            return Err(error());
        }
        let byte = text.byte_of_char(CharOffset(number as usize - 1)).map_err(Fault::Error)?;
        Ok((number, byte..text.accessible().end, max))
    }

    /// The first byte after AT, at most END, where OBJECT's text properties
    /// or, in a buffer, its overlays may change: compute_stop_pos's bound.
    pub(crate) fn next_property_boundary(&self, object: Value, at: ByteOffset, end: ByteOffset) -> Result<ByteOffset> {
        // AT and END are the mirror's; a unibyte buffer's properties are by its own bytes.
        if let Some(Object::ByteBuffer(b)) = self.object_if(object) && let Some(shown) = b.shown() {
            let end = end.min(ByteOffset(shown.len_bytes()));
            let own = |at: ByteOffset| shown.char_of_byte(at).map(|c| ByteOffset(c.0));
            let text = self.property_next_text_boundary(object, own(at)?, own(end)?);
            let text = shown.byte_of_char(CharOffset(text.0))?;
            return Ok(text.min(self.next_overlay_change_byte(object, at)?).min(end));
        }
        let text = self.property_next_text_boundary(object, at, end);
        if !matches!(self.object_if(object), Some(Object::Buffer(_))) { return Ok(text); }
        Ok(text.min(self.next_overlay_change_byte(object, at)?).min(end))
    }
    /// OBJECT's accessible start, as a byte and a position.
    fn property_text_start(&self, object: Value) -> std::result::Result<(ByteOffset, i64), crate::prim::Fault> {
        let Some(Ok(text)) = self.object_if(object).map(crate::text_access::TextRef::of) else {
            return Ok((ByteOffset(0), 0));
        };
        let start = text.accessible().start;
        Ok((start, text.position(start).map_err(crate::prim::Fault::Error)?))
    }
    /// The last byte before AT, at least START, where OBJECT's text
    /// properties change.
    fn property_previous_text_boundary(&self, object: Value, at: ByteOffset, start: ByteOffset) -> ByteOffset {
        self.object_prop_runs(object).map_or(start, |r| ByteOffset(r.previous_change(at.0, start.0)))
    }
    fn property_next_text_boundary(
        &self,
        object: Value,
        at: ByteOffset,
        end: ByteOffset,
    ) -> ByteOffset {
        self.object_prop_runs(object).map_or(end, |r| ByteOffset(r.next_change(at.0, end.0)))
    }

    fn property_query_scalar(
        &self,
        object: Value,
        byte: ByteOffset,
    ) -> std::result::Result<i64, crate::prim::Fault> {
        use crate::prim::Fault;
        if let Some(string) = self.str_view(object) {
            if !string.is_multibyte() {
                return Ok(byte.0 as i64);
            }
            let mut prefix = string
                .bytes()
                .get(..byte.0)
                .ok_or_else(|| Fault::Error("invalid property boundary".into()))?;
            let mut count = 0;
            while !prefix.is_empty() {
                let (_, width) = crate::lstring::decode_char(prefix).ok_or_else(|| {
                    Fault::Error("property boundary is not a character boundary".into())
                })?;
                prefix = &prefix[width..];
                count += 1;
            }
            return Ok(count);
        }
        match self.object(object).map_err(Fault::Error)? {
            Object::Buffer(buffer) => Ok(buffer.char_of_byte(byte).map_err(Fault::Error)?.0 as i64 + 1),
            Object::ByteBuffer(_) => Ok(byte.0 as i64 + 1),
            _ => unreachable!(),
        }
    }
}

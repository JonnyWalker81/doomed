//! Element face resolution and host measurement adapters.
use super::{FaceOverlay, FaceTable, Graph, WindowFaces, face_of_attrs, overlay_layers};
use crate::{Result, Value, Vm, coordinates::ByteOffset, data::Object, overlay_order::SortItem, properties::Key};
use romacs_face::{Attribute, BoundedDatum, Slot as FaceSlot, Value as FaceValue};
use romacs_layout_input::{Face, FaceHandle, FaceRun, TextSlice};

/// What a window's display elements read for their faces: its buffer,
/// the overlays there with a `face' that apply to it, in increasing
/// priority, and the buffer face's layers and realized face from byte
/// RUN.0 to RUN.1; with the faces realized for them.
pub(super) struct ElementFaces {
    buffer: Value,
    face: Value,
    /// The face overlays over the span, each with its sort item and range.
    overlays: Vec<FaceOverlay>,
    /// The text whose property runs bound RUN.
    end: usize,
    /// The misspelled words over the span (`crate::spell_frames`).
    spell: Option<crate::spell_frames::SpellPaint>,
    pub(super) run: (usize, usize, FaceHandle, Vec<Value>),
    /// No `char-property-alias-alist' entry or `default-text-properties'
    /// can give text a face.
    plain: bool,
    /// The last element's position and byte.
    cursor: (i64, usize),
    pub(super) merged: std::collections::HashMap<u64, FaceHandle>,
    pub(super) layered: std::collections::HashMap<Vec<u64>, FaceHandle>,
    /// The end-of-line faces of layer lists (`Vm::extend_face').
    extended: std::collections::HashMap<Vec<u64>, Option<FaceHandle>>,
}

impl ElementFaces {
    /// The region over RANGE in FACE, as simple.el's region overlay
    /// (`redisplay--update-region-highlight'): priority (nil . 100), so it
    /// is merged among the overlays as GNU sorts them.
    pub(super) fn add_region(&mut self, range: std::ops::Range<usize>, face: Value) {
        let item = SortItem { overlay: Value::NIL, start: range.start as u32, end: range.end as u32, priority: 0, secondary: 100, inserted: u64::MAX };
        self.overlays.push((item, range.start, range.end, face));
    }

    /// The layers covering AT, ordered by priority, and the first byte
    /// at which an overlay can join or leave that set.
    fn layers_at(&self, at: usize) -> (Vec<Value>, usize) { overlay_layers(&self.overlays, self.end, at) }

    /// For WINDOW's BUFFER over the bytes SPAN.
    pub(super) fn new(vm: &mut Vm, window: Value, buffer: Value, span: std::ops::Range<usize>) -> Result<Self> {
        let face = vm.known_symbol(crate::known::Known::Face);
        let end = span.end;
        let mut covering = vec![];
        if span.start < span.end {
            vm.visit_overlays_in(buffer, ByteOffset(span.start)..ByteOffset(span.end), |overlay, range| covering.push((overlay, range)))?;
        }
        let mut overlays = vec![];
        for (overlay, range) in covering {
            // A face-less overlay still ranks the others (the comparator is
            // not transitive); merging skips its nil face.
            let value = vm.overlay_get(overlay, face)?;
            if range.start < range.end && vm.overlay_applies_to(overlay, window) {
                overlays.push((vm.overlay_sort_item(overlay)?, range.start.0, range.end.0, value));
            }
        }
        let aliases = vm.list_values(vm.annotation_variable("char-property-alias-alist"))?;
        let plain = vm.annotation_variable("default-text-properties") == Value::NIL
            && !aliases.into_iter().any(|entry| vm.cons_pair(entry).is_ok_and(|(key, _)| key == face));
        let spell = vm.spell_paint(buffer, span);
        Ok(ElementFaces { buffer, face, overlays, end, spell,
            run: (0, 0, FaceHandle(0), vec![]), plain, cursor: (0, 0), merged: Default::default(), layered: Default::default(), extended: Default::default() })
    }
}

/// The byte AHEAD characters past byte BYTE of TEXT, read where it lies;
/// its end when fewer follow.
fn byte_ahead(text: &crate::text::TextBody, byte: usize, ahead: usize) -> usize {
    let Ok(start) = text.char_of_byte(ByteOffset(byte)) else {
        return text.len_bytes();
    };
    let target = start.0.saturating_add(ahead).min(text.len_chars());
    text.byte_of_char(crate::coordinates::CharOffset(target))
        .map_or(text.len_bytes(), |b| b.0)
}

impl Vm {
    /// The host geometry of display elements of WINDOW's buffer, current:
    /// each element's character in the face a snapshot paints it with
    /// (VM2-WTPS1).
    pub(crate) fn host_measure_elements(&mut self, window: Value, shown: &[(char, crate::prim::FaceKey)]) -> Result<romacs_layout_input::Measured> {
        let table = self.current_faces(Some(window))?;
        let buffer = self.buffer_cell();
        let span = match self.shown_text(buffer) {
            Ok(b) => {
                let byte = |pos: i64| b.byte_of_char(crate::coordinates::CharOffset((pos - 1).max(0) as usize)).map(|b| b.0);
                let charpos = |key: &crate::prim::FaceKey| match *key { crate::prim::FaceKey::Buffer(p) | crate::prim::FaceKey::String { charpos: p, .. } | crate::prim::FaceKey::Glyph { charpos: p, .. } => p };
                let (low, high) = shown.iter().map(|(_, key)| charpos(key)).fold((i64::MAX, 0), |(l, h), p| (l.min(p), h.max(p)));
                byte(low.min(high))?..byte(high + 1).unwrap_or(b.accessible().end.0).min(b.accessible().end.0)
            }
            _ => return Err("Unicode display buffer required".into()),
        };
        let mut sources = ElementFaces::new(self, window, buffer, span)?;
        let ft = self.face_table(&table);
        let faces = WindowFaces::new(ft);
        let escape = self.named(ft, "escape-glyph");
        let mut text = String::with_capacity(shown.len());
        let mut face_runs: Vec<FaceRun> = vec![];
        for &(c, key) in shown {
            let mut face = self.element_face(ft, &mut sources, key, None)?;
            // As painting does, a control character shows as its escape.
            if c.is_control() && c != '\n' && c != '\t' && let Some(escape) = escape { face = escape; }
            let start = text.len();
            text.push(c);
            match face_runs.last_mut() {
                Some(last) if last.face == face => last.bytes.end = text.len(),
                _ => face_runs.push(FaceRun { bytes: start..text.len(), face }),
            }
        }
        let published = faces.published(ft);
        let input = romacs_layout_input::MeasureInput {
            font_selection: self.display_state.font_selection_order,
            font_alternatives: self.font_alternative_state()?,
            fontsets: self.fontset_state(),
            no_font: self.no_font_display(),
            faces: published,
            text: TextSlice { extends: vec![], utf8: text, face_runs, raw: vec![] },
        };
        self.host_layout(&input)
    }
    /// The face a display element shows in: KEY's, or at buffer byte AT
    /// when given (GNU face_at_buffer_position: the text's `face' under
    /// the faces of the overlays there, the higher priority first; and
    /// face_at_string_position: a string's `face' over that, or for an
    /// overlay's string over the text's alone, face_for_overlay_string).
    pub(super) fn element_face(&self, table: &FaceTable, sources: &mut ElementFaces,
                               key: crate::prim::FaceKey, at: Option<usize>) -> Result<FaceHandle> {
        let (string, charpos, glyph) = match key {
            crate::prim::FaceKey::Buffer(charpos) => (None, charpos, Value::NIL),
            crate::prim::FaceKey::String { string, strpos, charpos, overlay, glyph } => (Some((string, strpos, overlay)), charpos, glyph),
            crate::prim::FaceKey::Glyph { face, charpos } => (None, charpos, face),
        };
        let at = match at {
            Some(at) => at,
            None => match self.shown_text(sources.buffer) {
                Ok(b) => {
                    // Elements come in order: step from the last one's byte.
                    let (pos, byte) = sources.cursor;
                    let at = if pos > 0 && (pos..pos + 64).contains(&charpos) { byte_ahead(b, byte, (charpos - pos) as usize) } else {
                        b.byte_of_char(crate::coordinates::CharOffset((charpos - 1).max(0) as usize))?.0
                    };
                    sources.cursor = (charpos, at);
                    at
                }
                _ => return Err("Unicode display buffer required".into()),
            },
        };
        if !(sources.run.0..sources.run.1).contains(&at) {
            // face_at_buffer_position sorts the overlays covering AT.
            let (mut layers, mut next) = sources.layers_at(at);
            let (text_face, text_next) = self.text_face_at(sources, at, next)?;
            next = text_next;
            // A misspelling shows over its text's face, under the overlays.
            if let Some(spell) = &sources.spell {
                let (shown, edge) = spell.at(at, &self.face_symbols(text_face));
                next = next.min(edge);
                layers.extend(shown);
            }
            layers.push(text_face);
            let handle = self.layered_face(table, sources, &layers);
            sources.run = (at, next, handle, layers);
        }
        let Some((string, strpos, overlay)) = string else {
            if glyph == Value::NIL { return Ok(sources.run.2); }
            let layers: Vec<Value> = std::iter::once(glyph).chain(sources.run.3.iter().copied()).collect();
            return Ok(self.layered_face(table, sources, &layers));
        };
        let own = self.property_textget(string, strpos as i64, sources.face).map_err(crate::forwarded::fault_text)?;
        let base = if overlay { &sources.run.3[sources.run.3.len() - 1..] } else { &sources.run.3[..] };
        if own == Value::NIL && !overlay && glyph == Value::NIL { return Ok(sources.run.2); }
        // A string's glyph shows in its own face over the string's.
        let layers: Vec<Value> = (glyph != Value::NIL).then_some(glyph).into_iter().chain(std::iter::once(own)).chain(base.iter().copied()).collect();
        Ok(self.layered_face(table, sources, &layers))
    }
    /// The text's `face` at byte AT of the shown buffer, with the byte its
    /// run ends at, no later than NEXT; nil past the text's end. Only keys
    /// consulted for this face can end its run.
    fn text_face_at(&self, sources: &ElementFaces, at: usize, next: usize) -> Result<(Value, usize)> {
        use crate::properties::Plist;
        use crate::store_val::StoreRunAt;
        if at >= sources.end { return Ok((Value::NIL, next)); }
        let b = self.shown_text(sources.buffer)?;
        let raw = StoreRunAt::new(b.store(), &self.store_pool, at, next);
        let face = if sources.plain && raw.property(Key::CATEGORY).is_none() {
            raw.property(Key::FACE).unwrap_or(Value::NIL)
        } else { self.annotation_resolve(&raw, sources.face)? };
        let mut next = raw.end();
        // The unibyte buffer owns its property runs in its original byte coordinates.
        if matches!(self.object_if(sources.buffer), Some(Object::ByteBuffer(_))) {
            next = self.next_property_boundary(sources.buffer, ByteOffset(at), ByteOffset(next))?.0.max(at + 1);
        }
        Ok((face, next))
    }
    /// The face of the face references LAYERS, the first taking precedence.
    fn layered_face(&self, table: &FaceTable, sources: &mut ElementFaces, layers: &[Value]) -> FaceHandle {
        let layers: Vec<Value> = layers.iter().copied().filter(|&v| v != Value::NIL).collect();
        match layers.as_slice() {
            [] => return FaceHandle(0),
            [one] => return self.face_handle(table, &mut sources.merged, *one),
            _ => {}
        }
        let key: Vec<u64> = layers.iter().map(|v| v.0).collect();
        if let Some(&handle) = sources.layered.get(&key) { return handle; }
        let handle = self.layers_face(table, &layers);
        sources.layered.insert(key, handle);
        handle
    }
    /// xdisp.c extend_face_to_end_of_line's face for a row that ends at a
    /// newline shown in LAYERS (overlay faces first, the text's last), its
    /// face not the default: `face_at_pos' with the `:extend' filter, the
    /// merge of only those faces whose own realised `:extend' is non-nil
    /// (a list of faces filtered face by face), or none.
    pub(super) fn extend_face(&self, table: &FaceTable, sources: &mut ElementFaces, layers: &[Value]) -> Option<FaceHandle> {
        let key: Vec<u64> = layers.iter().map(|v| v.0).collect();
        if let Some(&handle) = sources.extended.get(&key) { return handle; }
        let graph = Graph(self);
        let extends = |datum: &romacs_face::Datum| -> bool {
            BoundedDatum::new(datum).ok().and_then(|d| romacs_face::remap::parse_face_ref(&d).ok())
                // The face's own `:extend', through its inheritance, never the
                // default face's (merge_face_ref's attribute filter).
                .is_some_and(|face_ref| {
                    let mut view = table.view.borrow_mut();
                    self.define_faces(&mut view, face_ref.names());
                    matches!(view.effective_ref(&face_ref).get(Attribute::Extend), FaceSlot::Set(FaceValue::Bool(true)))
                })
        };
        let mut kept = vec![];
        for layer in layers.iter().filter(|&&v| v != Value::NIL) {
            let Ok(datum) = BoundedDatum::from_graph(&graph, layer.0) else { continue };
            // A list of faces, not one face's plist, is filtered face by face.
            match &*datum {
                romacs_face::Datum::List(items) if !matches!(items.first(), Some(romacs_face::Datum::Symbol(s)) if s.starts_with(':')) =>
                    kept.extend(items.iter().filter(|item| extends(item)).cloned()),
                one => if extends(one) { kept.push(one.clone()) },
            }
        }
        let handle = (!kept.is_empty()).then(|| romacs_face::Datum::List(kept))
            .and_then(|list| BoundedDatum::new(&list).ok())
            .and_then(|datum| romacs_face::remap::parse_face_ref(&datum).ok())
            .and_then(|face_ref| face_of_attrs(&self.realized_ref(table, &face_ref), "extended face").ok())
            .map(|face| table.add(face));
        sources.extended.insert(key, handle);
        handle
    }
    /// The host advance of C in the default face, and that face's row height.
    pub(crate) fn host_default_advance(&mut self, c: char) -> Result<(u32, u32)> {
        self.host_face_advance_in(None, "default", c)
    }
    /// The host advance of C in the face NAME as the current buffer shows it
    /// in WINDOW (else the selected window), remapped, and its row height.
    pub(crate) fn host_face_advance_in(&mut self, window: Option<Value>, name: &str, c: char) -> Result<(u32, u32)> {
        let table = self.current_faces(window)?;
        let ft = self.face_table(&table);
        let face = self.named(ft, name).map(|h| ft.face(h)).ok_or("unknown face")?;
        let input = romacs_layout_input::MeasureInput {
            font_selection: self.display_state.font_selection_order,
            font_alternatives: self.font_alternative_state()?,
            fontsets: self.fontset_state(),
            no_font: self.no_font_display(),
            faces: vec![face],
            text: TextSlice { extends: vec![], utf8: c.to_string(), face_runs: vec![], raw: vec![] },
        };
        let measured = self.host_layout(&input)?;
        Ok((measured.glyphs[0].0, measured.face_heights[0]))
    }
    /// The height the host gives WINDOW's mode line, or with HEADER its
    /// header line: GNU's CURRENT_MODE_LINE_HEIGHT and
    /// CURRENT_HEADER_LINE_HEIGHT (dispextern.h), the last displayed band's,
    /// else an estimate from the band's face.
    pub(crate) fn host_band_height(&mut self, window: Value, header: bool) -> Result<u32> {
        let id = self.window(window)?.id;
        let shown = self.display_state.previous.get(&id).and_then(|snapshot| {
            let (band, face) = if header { (&snapshot.header_line, snapshot.header_line_face) } else { (&snapshot.mode_line, snapshot.mode_line_face) };
            band.as_ref().map(|band| (snapshot, band, face))
        });
        let (faces, runs) = match shown {
            Some((snapshot, band, face)) => (snapshot.faces.clone(), std::iter::once(face.0 as usize)
                .chain(band.face_runs.iter().map(|run| run.face.0 as usize)).collect::<Vec<_>>()),
            None => {
                let table = self.window_faces(window)?;
                let band = if header { self.header_line_face_name(window)? } else { self.mode_line_face_name(window)? };
                let ft = self.face_table(&table);
                let index = self.named(ft, &band).ok_or("band face required")?.0 as usize;
                (ft.faces.borrow().clone(), vec![index])
            }
        };
        self.face_row_height(faces, runs)
    }
    /// The height of a row in FACES whose characters are in the faces RUNS
    /// index: a space in each face asks the host for that face's row height.
    pub(crate) fn face_row_height(&mut self, faces: Vec<Face>, mut runs: Vec<usize>) -> Result<u32> {
        runs.sort_unstable();
        runs.dedup();
        let face_runs = runs.iter().enumerate().map(|(at, &face)| FaceRun { bytes: at..at + 1, face: FaceHandle(face as u32) }).collect();
        let input = romacs_layout_input::MeasureInput {
            font_selection: self.display_state.font_selection_order,
            font_alternatives: self.font_alternative_state()?,
            fontsets: self.fontset_state(),
            no_font: self.no_font_display(),
            faces,
            text: TextSlice { extends: vec![], utf8: " ".repeat(runs.len()), face_runs, raw: vec![] },
        };
        let heights = self.host_layout(&input)?.face_heights;
        Ok(runs.into_iter().map(|i| heights[i]).max().unwrap_or(0))
    }
}

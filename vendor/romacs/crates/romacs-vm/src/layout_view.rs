//! VM adapters (`BufferView`) and `WindowCtx` construction for pure layout
//! queries (`LayoutHost::query`). Plain buffers borrow `&TextBody` and
//! `FaceTable::faces_borrow()` directly, reading the text's `face' and the
//! overlays' faces as the query asks for them (`ViewFaces`); buffers with
//! display specs, invisible text, overlays that show more than a face, line
//! numbers, or mini-window splicing use `ShownText`.
use crate::annotations::AnnotatedBuffer;
use crate::data::Object;
use crate::display::{FaceTable, ShownText, TableRef};
use crate::known::Known;
use crate::properties::Key;
use crate::text::{Text, TextBody};
use crate::{Result, Value, Vm};
use romacs_layout_input::{Face, FaceHandle, FaceRun, Query, Reply, Slice, SliceView, TextView, WindowCtx, WindowSnapshot};
use std::cell::RefCell;
use std::ops::Range;

fn to_layout_slice(slice: romacs_store::Slice<'_>) -> Slice<'_> {
    match slice {
        romacs_store::Slice::Utf8(s) => Slice::Utf8(s),
        romacs_store::Slice::Raw(b) => Slice::Raw(b),
        romacs_store::Slice::Verbatim(b) => Slice::Verbatim(b),
    }
}

/// Zero-copy `TextView` over a plain buffer's `TextBody`, reusing one store
/// cursor so row walks scan in O(chunk) without per-line tree seeks.
pub(crate) struct BufferView<'a> {
    body: &'a TextBody,
    bounds: Range<usize>,
    // CELL(Plain)
    cursor: RefCell<romacs_store::Cursor<'a>>,
    faces: Option<ViewFaces<'a>>,
}

impl<'a> BufferView<'a> {
    pub(crate) fn new(text: &'a Text) -> Self {
        let (r, body) = (text.accessible(), text.body());
        Self {
            body,
            bounds: r.start.0..r.end.0,
            cursor: RefCell::new(body.store_text().cursor()),
            faces: None,
        }
    }
}

/// What a `BufferView` reads for its faces as a query asks (L3-3): the
/// handles WINDOW's face table holds for the text's `face' under the faces
/// of the overlays there, as ShownText merges them (`Vm::element_face`).
/// The query borrows the table's rows, so it cannot make a face: one the
/// table lacks is noted in MISSING, and `Vm::query_plain` makes it and
/// asks again.
struct ViewFaces<'a> {
    vm: &'a Vm,
    // CELL(Plain)
    props: RefCell<Option<PropCursor<'a>>>,
    text: &'a AnnotatedBuffer,
    table: &'a FaceTable,
    window: Value,
    /// The symbols `face', `window' and `priority'.
    keys: [Value; 3],
    /// Whether the buffer has overlays to read, and those read last.
    overlaid: bool,
    // CELL(Plain)
    overlays: RefCell<(Range<usize>, Vec<crate::display::FaceOverlay>)>,
    // CELL(Plain)
    missing: RefCell<Vec<Vec<Value>>>,
    /// The handles found so far, by the layers' hash (`layers_hash`), then
    /// the layers: a view over many distinct faces finds each in one step.
    // CELL(Plain)
    seen: RefCell<Seen>,
}

/// Face handles by layers, bucketed by the layers' hash.
type Seen = rustc_hash::FxHashMap<u64, Vec<(Vec<Value>, FaceHandle)>>;

/// LAYERS' hash, by the values themselves (`ViewFaces::seen`'s key).
fn layers_hash(layers: &[Value]) -> u64 {
    use std::hash::Hasher;
    let mut hasher = rustc_hash::FxHasher::default();
    for layer in layers { hasher.write_u64(layer.0); }
    hasher.finish()
}

type PropSet = romacs_store::PropSet<crate::store_val::StoreVal>;
/// The property runs after a `PropCursor`'s run, in order.
type PropRuns<'a> = Box<dyn Iterator<Item = (Range<usize>, &'a PropSet)> + 'a>;

/// Where a `ViewFaces` last read the text's properties: the run there and
/// the runs after it, so a walk down the rows reads each run once.
struct PropCursor<'a> {
    run: Range<usize>,
    set: Option<&'a PropSet>,
    rest: Option<PropRuns<'a>>,
}

impl<'a> ViewFaces<'a> {
    fn runs(&self, range: Range<usize>, out: &mut Vec<FaceRun>) {
        let overlays = self.overlays_over(&range);
        let key = crate::store_val::store_key(Key::FACE);
        let mut at = range.start;
        while at < range.end {
            let (run_end, set) = self.props_at(at);
            let end = run_end.min(range.end);
            let text = set.and_then(|set| set.get(key)).map(|p| self.vm.store_pool.resolve(&p.value)).filter(|&face| face != Value::NIL);
            while at < end {
                let (face, next) = if overlays.is_empty() {
                    (text.map_or(FaceHandle(0), |face| self.handle(&[face])), end)
                } else {
                    let (mut layers, next) = crate::display::overlay_layers(&overlays, end, at);
                    layers.extend(text);
                    (self.handle(&layers), next)
                };
                match out.last_mut() {
                    _ if face.0 == 0 => {}
                    Some(last) if last.face == face && last.bytes.end == at => last.bytes.end = next,
                    _ => out.push(FaceRun { bytes: at..next, face }),
                }
                at = next;
            }
        }
    }

    /// The overlays `overlays_in` finds over a span holding RANGE: those
    /// read for the last span when it holds RANGE, else those of a span
    /// of RANGE and a couple of kilobytes either side, so the rows of a
    /// query read them once.
    fn overlays_over(&self, range: &Range<usize>) -> std::cell::Ref<'_, Vec<crate::display::FaceOverlay>> {
        const AROUND: usize = 512;
        if self.overlaid {
            let mut read = self.overlays.borrow_mut();
            if !(read.0.start <= range.start && range.end <= read.0.end) {
                let span = range.start.saturating_sub(AROUND)..range.end.saturating_add(AROUND).min(self.text.len_bytes());
                *read = (span.clone(), self.overlays_in(span));
            }
        }
        std::cell::Ref::map(self.overlays.borrow(), |(_, overlays)| overlays)
    }

    /// The overlays over RANGE that apply to the window, with their faces,
    /// as `Vm::face_overlays` finds them: read from their own properties,
    /// since a plain view's overlays have no `category' and no
    /// `char-property-alias-alist' renames one (`Vm::is_plain_for_query`).
    fn overlays_in(&self, range: Range<usize>) -> Vec<crate::display::FaceOverlay> {
        let (text, mut out) = (self.text, vec![]);
        let [face, window, priority] = self.keys;
        text.store().overlays().visit_in(text.overlay_owner, range.start, range.end, false, range.end == text.len_bytes(), &mut |id, start, end| {
            let Some(o) = text.overlay_values.get(&id).and_then(|&overlay| Some((overlay, self.vm.overlay(overlay).ok()?))) else { return };
            let (overlay, o) = o;
            let get = |key: Value| o.properties.iter().find(|(k, _)| *k == key).map_or(Value::NIL, |&(_, v)| v);
            let shown_in = get(window);
            if start >= end || matches!(self.vm.object_if(shown_in), Some(Object::Window(_))) && shown_in != self.window { return; }
            let (priority, secondary) = self.vm.sort_priority(get(priority));
            let item = crate::overlay_order::SortItem { overlay, start: start as u32, end: end as u32, priority, secondary, inserted: o.inserted };
            out.push((item, start, end, get(face)));
        });
        out
    }

    /// The end of the property run at AT and its properties: from the
    /// runs after the last one read when AT is past it, else from a seek.
    fn props_at(&self, at: usize) -> (usize, Option<&'a PropSet>) {
        let mut cursor = self.props.borrow_mut();
        // A run far ahead is sought, not walked to.
        if let Some(c) = cursor.as_mut() && at >= c.run.start && at < c.run.end.saturating_add(4096) {
            if at < c.run.end { return (c.run.end, c.set); }
            let rest = c.rest.get_or_insert_with(|| Box::new(self.text.store().prop_runs(c.run.end..self.text.len_bytes())));
            while at >= c.run.end {
                let Some((run, set)) = rest.next() else { break };
                (c.run, c.set) = (run, Some(set));
            }
            if at < c.run.end { return (c.run.end, c.set); }
        }
        let (run, set) = self.text.store().props_ref_at(at).map_or((at..usize::MAX, None), |(set, run)| (run, Some(set)));
        *cursor = Some(PropCursor { run: run.clone(), set, rest: None });
        (run.end, set)
    }

    /// The handle of the face LAYERS make; the default's, noting LAYERS,
    /// where the table has none yet.
    fn handle(&self, layers: &[Value]) -> FaceHandle {
        if layers.is_empty() { return FaceHandle(0); }
        let key = layers_hash(layers);
        let known = self.seen.borrow().get(&key).and_then(|bucket| bucket.iter().find(|(seen, _)| seen.as_slice() == layers).map(|&(_, face)| face));
        if let Some(face) = known { return face; }
        match self.vm.known_face(self.table, layers) {
            Some(face) => { self.seen.borrow_mut().entry(key).or_default().push((layers.to_vec(), face)); face }
            None => { self.missing.borrow_mut().push(layers.to_vec()); FaceHandle(0) }
        }
    }
}

impl TextView for BufferView<'_> {
    fn bounds(&self) -> Range<usize> { self.bounds.clone() }

    fn slices<'a>(&'a self, range: Range<usize>, out: &mut Vec<Slice<'a>>) {
        let end = range.end.min(self.bounds.end);
        let start = range.start.max(self.bounds.start).min(end);
        if start < end {
            out.extend(self.cursor.borrow_mut().chunks_in(start..end).map(|(s, _)| to_layout_slice(s)));
        }
    }

    fn newline_after(&self, at: usize, limit: usize) -> Option<usize> {
        let (at, limit) = (at.max(self.bounds.start), limit.min(self.bounds.end));
        (at < limit).then(|| self.cursor.borrow_mut().newline_after(at, limit)).flatten()
    }

    fn newline_before(&self, at: usize, limit: usize) -> Option<usize> {
        let (at, limit) = (at.min(self.bounds.end), limit.max(self.bounds.start));
        (at > limit).then(|| self.cursor.borrow_mut().newline_before(at, limit)).flatten()
    }

    fn face_runs(&self, range: Range<usize>, out: &mut Vec<FaceRun>) {
        let Some(faces) = &self.faces else { return };
        let (start, end) = (range.start.max(self.bounds.start), range.end.min(self.bounds.end));
        if start < end { faces.runs(start..end, out); }
    }

    fn floor_char_boundary(&self, at: usize) -> usize {
        if at >= self.bounds.end { return self.bounds.end; }
        if at <= self.bounds.start { return self.bounds.start; }
        if self.body.is_ascii() || !self.body.store_text().is_multibyte() { return at; }
        self.body.char_start_before(at + 1).max(self.bounds.start)
    }
}

/// Optional per-query overrides for `WindowCtx`.
#[derive(Clone, Copy, Default)]
pub(crate) struct QueryOpts {
    pub(crate) width: Option<u32>,
    pub(crate) body_height: Option<f32>,
    pub(crate) vscroll_px: Option<u32>,
    pub(crate) point_byte: Option<usize>,
}

#[expect(clippy::cast_precision_loss, reason = "window pixel dimensions fit in f32")]
pub(crate) fn px_f32(v: u32) -> f32 { v as f32 }

impl Vm {
    /// O(1) check whether WINDOW showing BUFFER can use zero-copy `BufferView`.
    pub(crate) fn is_plain_for_query(&mut self, window: Value, buffer: Value) -> Result<bool> {
        let w = self.window(window)?;
        if w.mini || w.display_table != Value::NIL { return Ok(false); }
        let Ok(b) = self.shown_text(buffer) else { return Ok(false) };
        let (is_ascii, has_raw, props_empty) = (b.is_ascii(), b.has_raw(), b.store().props_is_empty());
        if !props_empty {
            // A unibyte buffer's properties run in its own bytes.
            if matches!(self.object_if(buffer), Some(Object::ByteBuffer(_))) { return Ok(false); }
            let syms = [Known::Display, Known::Invisible, Known::Category].map(|k| self.known_symbol(k));
            let prefixes = self.prefix_symbols();
            let b = self.shown_text(buffer)?;
            if syms.into_iter().chain(prefixes).filter_map(Key::of).any(|k| b.store().has_prop_key(crate::store_val::store_key(k))) { return Ok(false); }
        }
        if self.line_prefix_variable(buffer) { return Ok(false); }
        if !self.overlays_only_face(buffer) { return Ok(false); }
        if let Some(tb) = self.terminal_binding_for_buffer(buffer) {
            let has_overlays = self.overlay_store(buffer).is_some_and(|s| !s.overlay_values.is_empty());
            if tb.styles.has_layout_change() || (!tb.styles.is_empty() && (!props_empty || has_overlays)) {
                return Ok(false);
            }
        }
        let (aliases, defaults) = self.textget_variables();
        if aliases != Value::NIL || defaults != Value::NIL { return Ok(false); }
        for k in [Known::DisplayLineNumbers, Known::SelectiveDisplay, Known::BufferDisplayTable, Known::StandardDisplayTable] {
            if !matches!(self.buffer_known(buffer, k)?, Value::NIL | Value::UNBOUND) { return Ok(false); }
        }
        if !matches!(self.buffer_known(buffer, Known::MarkActive)?, Value::NIL | Value::UNBOUND)
            && !self.region_matches_default_layout(window)?
        { return Ok(false); }
        if self.buffer_known(buffer, Known::CtlArrow)? == Value::NIL { return Ok(false); }
        if !is_ascii {
            if has_raw || !matches!(self.buffer_variable(buffer, "nobreak-char-display")?, Value::NIL | Value::UNBOUND) { return Ok(false); }
            let gcd = self.buffer_known(buffer, Known::GlyphlessCharDisplay)?;
            if let Some(Object::CharTable(t)) = self.object_if(gcd) && !t.all_nil() { return Ok(false); }
        }
        Ok(true)
    }

    /// The symbols `line-prefix' and `wrap-prefix', where interned: the
    /// properties that start a row with a string of their own.
    pub(crate) fn prefix_symbols(&self) -> Vec<Value> {
        ["line-prefix", "wrap-prefix"].into_iter().filter_map(|name| self.names.get(name))
            .map(|&slot| Value::reference(slot + 1, 7)).collect()
    }

    /// Whether the variable `line-prefix' gives BUFFER's lines a prefix.
    pub(crate) fn line_prefix_variable(&mut self, buffer: Value) -> bool {
        self.buffer_variable(buffer, "line-prefix").is_ok_and(|v| !matches!(v, Value::NIL | Value::UNBOUND))
    }

    /// Whether BUFFER's overlays at most give its text faces: none has a
    /// non-nil property that shows something else (`display', `invisible', a
    /// string, a prefix, a line height) or a `category' that could. Read
    /// once per overlay revision.
    fn overlays_only_face(&mut self, buffer: Value) -> bool {
        let Some(store) = self.overlay_store(buffer) else { return true };
        if store.overlay_values.is_empty() { return true; }
        let revision = store.overlay_revision;
        if let Some((known, only)) = self.display_state.only_face && known == revision && revision != 0 { return only; }
        let mut shows: Vec<Value> = [Known::Display, Known::Invisible, Known::Category, Known::BeforeString, Known::AfterString]
            .map(|k| self.known_symbol(k)).into();
        shows.extend(self.prefix_symbols());
        shows.extend(["line-height", "line-spacing"].into_iter()
            .filter_map(|name| self.names.get(name)).map(|&slot| Value::reference(slot + 1, 7)));
        let only = self.overlay_store(buffer).is_none_or(|store| store.overlay_values.values()
            .all(|&overlay| self.overlay(overlay).is_ok_and(|o| !o.properties.iter().any(|(key, value)| *value != Value::NIL && shows.contains(key)))));
        self.display_state.only_face = Some((revision, only));
        only
    }

    fn region_matches_default_layout(&mut self, window: Value) -> Result<bool> {
        let table = self.window_faces(window)?;
        let Some(region) = self.named(self.face_table(&table), "region") else { return Ok(true) };
        let faces = self.face_table(&table).faces_borrow();
        Ok(faces[region.0 as usize].lays_out_as(&faces[0]))
    }

    /// QUERY's reply over WINDOW, and the faces a plain view, reading
    /// TABLE's faces, lacked for it; SHOWN's own faces when given.
    fn query_window(&mut self, window: Value, buffer: Value, shown: Option<&ShownText>, table: Option<&TableRef>, opts: QueryOpts, q: Query) -> Result<(Option<Reply>, Vec<Vec<Value>>)> {
        if !self.has_layout_host() { return Ok((None, vec![])); }
        // What a plain view's faces read: none in text without properties
        // or overlays.
        let faced = shown.is_none() && (self.shown_text(buffer).is_ok_and(|text| !text.store().props_is_empty())
            || self.overlay_store(buffer).is_some_and(|store| !store.overlay_values.is_empty()));
        let keys = if faced { [self.known_symbol(Known::Face), self.intern("window"), self.intern("priority")] } else { [Value::NIL; 3] };
        let (columns, (width, height)) = (self.buffer_width_rule(buffer)?, self.window_body_size(window)?);
        let (window_id, vscroll) = { let w = self.window(window)?; (w.id, w.vscroll_px) };
        let [left_fringe, right_fringe] = self.window_fringe_widths(window)?;
        let line_glyphs = if shown.is_some() && (left_fringe == 0 || right_fringe == 0) { self.line_glyphs(buffer)? } else { [None; 2] };
        let (tab_width, wrap, hscroll) = (self.buffer_tab_width(buffer)?, self.window_line_wrap(window, buffer)?, self.window_hscroll_px(window, buffer)?);
        if self.font_alternatives_moved() { self.font_alternative_state()?; }
        let (fontsets, no_font) = (self.fontset_state(), self.no_font_display());
        let borrowed_faces = table.map(|t| self.face_table(t).faces_borrow());
        let owned_faces = shown.map(|s| s.published_faces(self));
        let faces: &[Face] = match (&owned_faces, &borrowed_faces) {
            (Some(f), _) => f,
            (None, Some(f)) => f,
            _ => unreachable!(),
        };
        let ctx = WindowCtx {
            window_id, width: opts.width.unwrap_or(width), body_height: opts.body_height.unwrap_or(px_f32(height)),
            vscroll_px: opts.vscroll_px.unwrap_or(vscroll), hscroll, wrap, tab_width, left_fringe, right_fringe,
            line_glyphs, line_numbers: shown.and_then(ShownText::line_numbers), wrap_prefixes: shown.map_or(&[], |s| s.wrap_prefixes.as_slice()), faces, point_byte: opts.point_byte,
            font_selection: self.display_state.font_selection_order,
            font_alternatives: &self.display_state.font_alternatives, fontsets: &fontsets, no_font: &no_font,
        };
        match shown {
            Some(s) => {
                // A query over copied text, and its bytes: copies per query.
                crate::host_calls::count("layout.shown-query");
                crate::host_calls::add("layout.shown-bytes", s.text.utf8.len() as u64);
                Ok((self.ui_layout(|host| host.query(&s.view(), &ctx, &columns, q)).transpose()?, vec![]))
            }
            None => {
                let Ok(text) = self.shown_text(buffer) else { return Ok((None, vec![])) };
                let mut view = BufferView::new(text);
                let overlaid = !text.overlay_values.is_empty();
                if faced && let Some(table) = table {
                    view.faces = Some(ViewFaces { vm: self, props: RefCell::default(), text, table: self.face_table(table), window, keys, overlaid, overlays: RefCell::default(), missing: RefCell::default(), seen: RefCell::default() });
                }
                let reply = self.ui_layout(|host| host.query(&view, &ctx, &columns, q)).transpose()?;
                Ok((reply, view.faces.map(|f| f.missing.into_inner()).unwrap_or_default()))
            }
        }
    }

    /// Run QUERY over a plain buffer's `TextBody` with zero text/face copies,
    /// again after making the faces it met that WINDOW's table lacked.
    pub(crate) fn query_plain(&mut self, window: Value, buffer: Value, opts: QueryOpts, q: Query) -> Result<Option<Reply>> {
        // One table for every round, as `convert_rows' holds one: taken
        // again, a table past its limit would start empty. Each round makes
        // the faces the last lacked, which the table then knows, so a round
        // lacks only faces no round met before: the rounds end. A face a
        // round could not make answers None, never a reply in a wrong face.
        let table = self.window_faces(window)?;
        loop {
            let (reply, missing) = self.query_window(window, buffer, None, Some(&table), opts, q)?;
            if missing.is_empty() { return Ok(reply); }
            crate::host_calls::count("layout.face-miss");
            let faces = self.face_table(&table);
            for layers in &missing { self.realize_face(faces, layers); }
            if missing.iter().any(|layers| self.known_face(faces, layers).is_none()) { return Ok(None); }
        }
    }

    /// Run QUERY over a materialized `ShownText`.
    pub(crate) fn query_shown(&mut self, window: Value, buffer: Value, shown: &ShownText, opts: QueryOpts, q: Query) -> Result<Option<Reply>> {
        Ok(self.query_window(window, buffer, Some(shown), None, opts, q)?.0)
    }

    /// Run QUERY directly over an already-published `WindowSnapshot`.
    pub(crate) fn query_snapshot(&mut self, snapshot: &WindowSnapshot, buffer: Value, q: Query) -> Result<Option<Reply>> {
        if !self.has_layout_host() { return Ok(None); }
        let columns = self.buffer_width_rule(buffer)?;
        if self.font_alternatives_moved() { self.font_alternative_state()?; }
        let (fontsets, no_font) = (self.fontset_state(), self.no_font_display());
        let view = SliceView::with_elements(&snapshot.text, &snapshot.stretches, &snapshot.images, &snapshot.wrap_flips);
        let ctx = WindowCtx {
            window_id: snapshot.id, width: snapshot.width, body_height: px_f32(snapshot.height),
            vscroll_px: snapshot.vscroll_px, hscroll: snapshot.hscroll, wrap: snapshot.wrap,
            tab_width: snapshot.tab_width, left_fringe: snapshot.chrome.left_fringe,
            right_fringe: snapshot.chrome.right_fringe, line_glyphs: snapshot.chrome.line_glyphs,
            line_numbers: snapshot.line_numbers.as_ref(), wrap_prefixes: &snapshot.wrap_prefixes, faces: &snapshot.faces,
            point_byte: Some(snapshot.point_byte), font_selection: self.display_state.font_selection_order,
            font_alternatives: &self.display_state.font_alternatives, fontsets: &fontsets, no_font: &no_font,
        };
        self.ui_layout(|host| host.query(&view, &ctx, &columns, q)).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_view_finds_newlines_across_4096_byte_multibyte_boundary() {
        // 1 ASCII byte at each end around 2500 2-byte 'é' chars -> both +4096 and -4096 land mid-char.
        let line = format!("a{}b", "é".repeat(2500));
        let full = format!("first\n{line}\nthird");
        let text = Text::new(full.as_bytes()).unwrap();
        let view = BufferView::new(&text);
        let line_start = 6;
        let line_nl = line_start + line.len();
        assert!(!full.is_char_boundary(line_start + 4096));
        assert!(!full.is_char_boundary(line_nl - 4096));
        assert_eq!(view.newline_after(line_start, full.len()), Some(line_nl));
        assert_eq!(view.newline_before(line_nl, 0), Some(5));
    }

    #[test]
    fn buffer_view_streams_multi_chunk_lines_backward_narrow_and_raw() {
        use crate::coordinates::ByteOffset;
        let mut text = Text::empty();
        for p in ["line0\n", "line1\n", "sp", "lit-", "line2\n", "m3a\nm3b\n"] { assert!(text.append_utf8(p)); }
        for _ in 0..100 { assert!(text.append_utf8("0123456789abcdef0123456789abcdef0123456789abcdef")); }
        assert!(text.append_utf8("\ntail\n"));
        let full = text.store_text().contiguous(0..text.len_bytes()).unwrap().unwrap().into_owned();
        let view = BufferView::new(&text);
        let read_str = |v: &BufferView<'_>, r: Range<usize>| -> String {
            let mut out = Vec::new();
            v.slices(r, &mut out);
            out.into_iter().map(|s| match s { Slice::Utf8(x) => x, _ => panic!("utf8") }).collect()
        };
        let (mut pos, mut lines) = (0, Vec::new());
        while let Some(nl) = view.newline_after(pos, full.len()) {
            lines.push(read_str(&view, pos..nl));
            pos = nl + 1;
        }
        assert_eq!(lines, full.lines().collect::<Vec<_>>());
        assert_eq!((read_str(&view, 6..11), read_str(&view, full.len() - 5..full.len() - 1)), ("line1".into(), "tail".into()));
        drop(view);
        text.narrow(ByteOffset(6)..ByteOffset(26)).unwrap();
        let narrow = BufferView::new(&text);
        assert_eq!((narrow.bounds(), narrow.newline_before(11, 0), narrow.newline_after(24, full.len())), (6..26, None, None));
        assert_eq!(read_str(&narrow, 0..full.len()), &full[6..26]);
        let raw_text = Text::from_piece(romacs_store::Piece::from_raw(vec![0x80, b'\n', 0xFF, b'x'], true));
        let raw_view = BufferView::new(&raw_text);
        assert_eq!((raw_view.newline_after(0, raw_text.len_bytes()), raw_view.newline_before(raw_text.len_bytes(), 0)), (Some(2), Some(2)));
        let mut raw_out = Vec::new();
        raw_view.slices(3..raw_text.len_bytes(), &mut raw_out);
        assert_eq!(raw_out, vec![Slice::Raw(&[0xFF, b'x'])]);
    }

    #[test]
    fn color_only_terminal_with_overlay_falls_back_from_plain_view() {
        use crate::terminal::binding::TerminalBinding;
        use crate::terminal::{TerminalColor, TerminalStyle, TerminalStyleRun};
        let mut vm = Vm::new();
        vm.set_frame_geometry(800, 600, 20, 10).unwrap();
        vm.eval_source("(insert \"hello world\")").unwrap();
        let win = vm.selected_window_value().unwrap();
        let buf = vm.window(win).unwrap().buffer;
        let mut binding = TerminalBinding::new(buf, 1, 80, 24);
        binding.styles.replace(
            0..0,
            vec![TerminalStyleRun {
                bytes: 0..5,
                style: TerminalStyle { foreground: TerminalColor::Ansi(1), ..Default::default() },
            }],
        );
        vm.terminal_bindings.push(binding);
        vm.buffer_state_mut(buf).unwrap().terminal = Some(1);
        assert!(vm.is_plain_for_query(win, buf).unwrap(), "plain color terminal stays zero-copy");
        vm.eval_source("(let ((ov (make-overlay 1 6))) (overlay-put ov 'face 'bold))").unwrap();
        assert!(!vm.is_plain_for_query(win, buf).unwrap(), "overlay over colored terminal falls back");
    }
}

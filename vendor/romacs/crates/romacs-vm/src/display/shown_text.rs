//! Window text preparation, shown-text byte mapping, mini-window splicing,
//! and display-element detection.
use super::{FaceTable, TableRef, WindowFaces, buffer_of, decorated, mini_window, shown_rows};
use crate::{Result, Value, Vm, coordinates::ByteOffset};
use romacs_layout_input::{Face, FaceHandle, FaceRun, TextSlice};

/// What laying a window out from its start established, in its buffer's
/// bytes: where its last displayed row ends, where its fully visible rows
/// end (MAX: through the end of its text), and its text area's height.
#[derive(Clone, Copy, Debug, PartialEq, romacs_snapshot::Snapshot)]
pub(crate) struct Laid {
    pub end: usize,
    pub visible_end: usize,
    pub body_height: f32,
}

/// A window's text as a snapshot publishes it (`Vm::window_text`): byte
/// offsets are into TEXT, which starts at buffer byte BASE.
pub(crate) struct ShownText {
    pub(crate) text: TextSlice,
    pub(super) start_byte: usize,
    pub(crate) point_byte: usize,
    pub(super) faces: WindowFaces,
    pub(crate) base: usize,
    /// Buffer byte range published into TEXT (including leading/trailing invisible text).
    pub(crate) range: std::ops::Range<usize>,
    /// TEXT reaches the end of the accessible text, not only the last row
    /// the window can show.
    pub(crate) at_zv: bool,
    pub(super) table: TableRef,
    /// The merged face rows FACES gained, by `face' value.
    pub(super) merged: std::collections::HashMap<u64, FaceHandle>,
    /// Where TEXT is the display elements of the buffer (`display'
    /// strings and spaces, overlay strings, invisible text left out), not
    /// its characters: which buffer bytes its bytes show, and its stretches.
    /// BASE is then 0 and the segments hold buffer bytes.
    pub(super) segments: Option<Vec<mini_window::Segment>>,
    pub(super) stretches: Vec<romacs_layout_input::Stretch>,
    /// The characters shown as images, in byte order.
    pub(super) images: Vec<romacs_layout_input::InlineImage>,
    pub(super) wrap_flips: Vec<u32>,
    pub(super) line_numbers: Option<romacs_layout_input::LineNumbers>,
    /// `WindowSnapshot::wrap_prefixes'.
    pub(crate) wrap_prefixes: Vec<(usize, u16)>,
    /// Which of its kept walk's marks TEXT's elements are, when one is kept
    /// (`shown_rows::Walk::published`).
    pub(super) marks: Option<shown_rows::Published>,
}

impl ShownText {
    /// The buffer byte TEXT's byte DISPLAY shows.
    pub(crate) fn buffer_byte(&self, display: usize) -> usize {
        self.segments.as_deref().map_or(self.base + display, |s| shown_byte(s, display))
    }
    /// If display byte DISPLAY lies inside a string segment at BUFFER whose
    /// rendered text is TEXT, its character offset within that string.
    pub(crate) fn string_offset(&self, display: usize, buffer: usize, text: &str) -> Option<usize> {
        let seg = self.segments.as_deref()?.iter()
            .find(|s| s.string && s.buffer == buffer && display >= s.display && display < s.display + s.len)?;
        (self.text.utf8.get(seg.display..seg.display + seg.len)? == text)
            .then(|| self.text.utf8[seg.display..display].chars().count())
    }
    /// Borrow this `ShownText` as a `SliceView`.
    pub(crate) fn view(&self) -> romacs_layout_input::SliceView<'_> {
        romacs_layout_input::SliceView::with_elements(&self.text, &self.stretches, &self.images, &self.wrap_flips)
    }
    pub(crate) fn start_byte(&self) -> usize { self.start_byte }
    /// The display byte where buffer byte `buffer` begins in this `ShownText`.
    pub(crate) fn display_byte(&self, buffer: usize) -> usize {
        let len = self.text.utf8.len();
        let Some(segs) = self.segments.as_deref() else {
            return buffer.saturating_sub(self.base).min(len);
        };
        for s in segs {
            if s.string {
                if s.buffer >= buffer { return s.display; }
            } else if buffer < s.buffer {
                return s.display;
            } else if buffer < s.buffer + s.len {
                return s.display + (buffer - s.buffer);
            }
        }
        len
    }
    pub(crate) fn line_numbers(&self) -> Option<&romacs_layout_input::LineNumbers> { self.line_numbers.as_ref() }
    pub(crate) fn published_faces(&self, vm: &Vm) -> Vec<Face> { self.faces.published(vm.face_table(&self.table)) }
    pub(crate) fn has_segments(&self) -> bool { self.segments.is_some() }
}

/// The labels LABELS gives the lines starting at STARTS, (display byte,
/// buffer byte) in TEXT, whose accessible part starts at BEGV; none for
/// the empty line at the end of a text of LEN bytes reaching ZV.
pub(super) fn line_numbers(
    vm: &Vm,
    table: &FaceTable,
    text: &crate::text::TextBody,
    begv: usize,
    labels: &crate::prim::LineLabels,
    starts: Vec<(usize, usize)>,
    len: usize,
    at_zv: bool,
) -> romacs_layout_input::LineNumbers {
    let face = vm.named(table, "line-number").unwrap_or(FaceHandle(0));
    let current = vm.named(table, "line-number-current-line").unwrap_or(face);
    let line_of = |byte| text.line_of_byte(crate::coordinates::ByteOffset(byte)).unwrap_or(0) as i64;
    let first = line_of(begv);
    let mut out = vec![];
    for (display, buffer) in starts {
        if display == len && at_zv { break; }
        let line = line_of(buffer) - first;
        out.push((display, labels.label(line), line == labels.point_line));
    }
    romacs_layout_input::LineNumbers { columns: (labels.width + 2) as u32, face, current, labels: out }
}

/// Whether every byte of CHUNK shows as itself: printable ASCII, a
/// newline or a TAB. Branch-free, so that it vectorizes.
#[expect(clippy::needless_bitwise_bool, reason = "a lazy `||` branches per byte and keeps the scan from vectorizing")]
fn plain_bytes(chunk: &[u8]) -> bool {
    !chunk.iter().fold(false, |odd, &c| odd | ((c < 0x20) & (c != b'\n') & (c != b'\t')) | (c >= 0x7f))
}

/// The buffer byte a display's byte DISPLAY shows (SEGMENTS'), past them
/// the end of their text.
pub(super) fn shown_byte(segments: &[mini_window::Segment], display: usize) -> usize {
    let end = segments.last().map_or(0, |s| if s.string { s.buffer } else { s.buffer + s.len });
    buffer_of(segments, display, end)
}

/// The record of END, a layout of LEN display bytes ending at the buffer
/// byte given.
pub(super) fn laid(
    end: &romacs_layout_input::WindowEnd,
    byte_end: usize,
    base: usize,
    len: usize,
    at_zv: bool,
    segments: Option<&[mini_window::Segment]>,
) -> Laid {
    let byte = |display: usize| segments.map_or(base + display, |s| shown_byte(s, display));
    let visible_end = match end.visible_end > len { true if at_zv => usize::MAX, true => byte(len), false => byte(end.visible_end) };
    Laid { end: byte_end, visible_end, body_height: end.body_height }
}

impl Vm {
    /// The mini-window's text with its overlay strings spliced in: SHOWN's
    /// text, start and point become what the window shows, and the answer
    /// is how that text maps to the buffer's. None, SHOWN as it was, where
    /// no overlay has a string to show.
    pub(super) fn splice_mini_window(&mut self, window: Value, buffer: Value, shown: &mut ShownText) -> Result<Option<Vec<mini_window::Segment>>> {
        let spliced = self.splice_overlay_strings(window, buffer, &shown.text.utf8)?;
        if !spliced.has_strings() { return Ok(None); }
        self.note_string(None);
        let TextSlice { utf8, face_runs, raw, extends } = &shown.text;
        let mut strings = vec![];
        let ft = self.display_state.table(&shown.table);
        for (bytes, value) in &spliced.string_faces {
            strings.push(FaceRun { bytes: bytes.clone(), face: self.face_handle(ft, &mut shown.merged, *value) });
        }
        let runs = mini_window::display_face_runs(face_runs, &spliced.segments, strings);
        // Each buffer segment's raw bytes, where the splice put it.
        let raw = spliced.segments.iter().filter(|s| !s.string).flat_map(|s| {
            let (display, from, len) = (s.display, s.buffer, s.len);
            raw.iter().filter(move |&&p| (from..from + len).contains(&(p as usize))).map(move |&p| p - from as u32 + display as u32)
        }).collect();
        // Each buffer newline's end-of-line face where the splice put
        // it, the end's at the new end, and a string's newlines in
        // the string's face (extend_face_to_end_of_line's `it->s').
        let end = utf8.len() as u32;
        let mut moved: Vec<romacs_layout_input::Extend> = vec![];
        for s in &spliced.segments {
            if s.string {
                for (offset, c) in spliced.text.get(s.display..s.display + s.len).unwrap_or("").char_indices() {
                    let byte = s.display + offset;
                    let face = runs.iter().find(|run| run.bytes.contains(&byte)).map_or(FaceHandle(0), |run| run.face);
                    if c == '\n' && (face != FaceHandle(0) || decorated(&shown.faces.default)) {
                        moved.push(romacs_layout_input::Extend { byte: byte as u32, face });
                    }
                }
            } else {
                let (from, len, display) = (s.buffer as u32, s.len as u32, s.display as u32);
                moved.extend(extends.iter().filter(|e| e.byte != end && (from..from + len).contains(&e.byte))
                    .map(|e| romacs_layout_input::Extend { byte: e.byte - from + display, face: e.face }));
            }
        }
        moved.extend(extends.iter().filter(|e| e.byte == end).map(|e| romacs_layout_input::Extend { byte: spliced.text.len() as u32, face: e.face }));
        moved.sort_by_key(|e| e.byte);
        moved.dedup_by_key(|e| e.byte);
        let (start, point) = (spliced.before_strings(shown.start_byte), spliced.cursor(shown.point_byte));
        shown.text = TextSlice { utf8: spliced.text, face_runs: runs, raw, extends: moved };
        (shown.start_byte, shown.point_byte) = (start, point);
        Ok(Some(spliced.segments))
    }
    /// The text WINDOW shows from its start, as a snapshot publishes it:
    /// for any window but the mini-window, only the bytes the rows of a
    /// window HEIGHT pixels tall can show, so that a frame costs what its
    /// windows show rather than what their buffers hold. Runs no Lisp.
    /// SPAN, buffer bytes, overrides the start and the rows: the text from
    /// SPAN's start through its end.
    pub(super) fn window_text(&mut self, window: Value, height: u32, span: Option<std::ops::Range<usize>>) -> Result<ShownText> {
        self.window_text_kept(window, height, span, true, None)
    }
    /// What WINDOW's text asked for HEIGHT and SPAN (`window_text`) is: its
    /// bytes, where it starts and point is, its line labels; and the rows
    /// it has unless a span, the region it highlights and whether it is
    /// the mini-window.
    fn question(&mut self, window: Value, height: u32, span: Option<std::ops::Range<usize>>, at: Option<usize>)
        -> Result<(shown_rows::Question, Option<usize>, Option<std::ops::Range<usize>>, bool)> {
        let w = self.window(window)?;
        let (buffer, start, mini, vscroll) = (w.buffer, w.start, w.mini, w.vscroll_px);
        let start = self
            .marker_position_value(start)?
            .integer_value()
            .unwrap_or(1);
        self.mirror_shown(buffer)?;
        let point = self.window_point_value(window)?.as_integer()?;
        let region = self.snapshot_region(window, buffer, point)?;
        let table = self.display_faces_for(window, buffer)?;
        let floor = self.row_floor_of(&table);
        let (shown, start_byte, start, point_byte, point, at_zv, rows) = {
            let Ok(b) = self.shown_text(buffer) else {
                return Err("Unicode display buffer required".into());
            };
            let (point_byte, point) = match at {
                Some(at) => (at, b.char_of_byte(ByteOffset(at))?.0 as i64 + 1),
                None => (b.byte_of_char(crate::coordinates::CharOffset((point - 1) as usize))?.0, point),
            };
            let start_byte = match &span { Some(span) => span.start, None => b
                .byte_of_char(crate::coordinates::CharOffset((start - 1) as usize))?
                .0 };
            // The mini-window splices overlay strings into its whole buffer.
            // Any other window publishes only the bytes its rows can show, so a
            // frame costs what the window shows, not what its buffer holds.
            let accessible = b.accessible();
            let rows = (span.is_none() && !mini).then(|| height.saturating_add(vscroll).div_ceil(floor) as usize);
            let shown = if let Some(span) = span { span.start.max(accessible.start.0)..span.end.min(accessible.end.0) } else if mini { 0..b.len_bytes() } else {
                crate::window::shown_bytes(b, accessible.start.0..accessible.end.0, start_byte, rows.unwrap_or(0))
            };
            let at_zv = shown.end >= accessible.end.0;
            // The display starts at START_BYTE, SPAN's start when given.
            let start = b.char_of_byte(ByteOffset(start_byte.clamp(accessible.start.0, accessible.end.0)))?.0 as i64 + 1;
            (shown, start_byte, start, point_byte, point, at_zv, rows)
        };
        // Labelled as from START, a span's too: GNU's iterator sizes them
        // from the line it starts on, not from the window's start.
        let labels = crate::prim::window_line_numbers(self, window, start).ok().flatten();
        Ok((shown_rows::Question { shown, start_byte, start, point_byte, point, at_zv, labels }, rows, region, mini))
    }
    /// `window_text`, its rows read from the walk the window keeps when
    /// KEPT (`shown_rows`), else converted afresh; its cursor at buffer
    /// byte AT when given, else at point.
    pub(crate) fn window_text_kept(&mut self, window: Value, height: u32, span: Option<std::ops::Range<usize>>, kept: bool, at: Option<usize>) -> Result<ShownText> {
        let asked = span.clone();
        let (mut question, rows, region, mini) = self.question(window, height, span, at)?;
        let buffer = self.window(window)?.buffer;
        // Where the window shows more than its buffer's characters, it
        // publishes the elements GNU's iterator delivers; where the iterator
        // refuses them, the characters. Line numbers are no part of a
        // walk: each question labels the rows it reads (`shown_from`). A
        // walk is kept only while its window is converted (`keep_walk`):
        // a question outside that keys none.
        let elements = !mini && self.shows_elements(window, buffer, question.shown.clone())?;
        let converting = self.display_state.converting == Some(self.window(window)?.id);
        let keyed = kept && converting && !mini;
        let walk = if elements { self.element_walk(window, &mut question, rows, region.as_ref(), keyed)? } else { None };
        let walk = match walk {
            Some(walk) => walk,
            None => {
                let key = keyed.then(|| self.walk_key(window, region.as_ref(), false)).transpose()?;
                self.walk_over(window, question.shown.clone(), false, region.as_ref(), key)?.ok_or("window text unconverted")?
            }
        };
        let shown = self.shown_from(window, &walk, question)?;
        if asked.is_none() { self.note_shown(self.window(window)?.id, &shown); }
        self.keep_walk(window, walk)?;
        if keyed && self.display_check() { self.check_rows(window, height, asked, &shown)?; }
        Ok(shown)
    }
    /// The element walk QUESTION's rows need, for a window of ROWS rows
    /// unless a span: hidden and replaced newlines end no row, so its text
    /// grows until as many newlines show as the window has rows. None
    /// where GNU's iterator refuses them. Kept by the window when KEYED.
    fn element_walk(&mut self, window: Value, question: &mut shown_rows::Question, rows: Option<usize>, region: Option<&std::ops::Range<usize>>, keyed: bool)
        -> Result<Option<shown_rows::Walk>> {
        let buffer = self.window(window)?.buffer;
        let key = keyed.then(|| self.walk_key(window, region, true)).transpose()?;
        let mut lines = rows.unwrap_or(0);
        loop {
            let Some(walk) = self.walk_over(window, question.shown.clone(), true, region, key.clone())? else { return Ok(None) };
            let Ok(b) = self.shown_text(buffer) else { return Err("Unicode display buffer required".into()) };
            let accessible = b.accessible();
            let to = b.char_of_byte(ByteOffset(question.shown.end))?.0 as i64 + 1;
            let shown = walk.newlines(question, to, question.shown.end >= accessible.end.0);
            let Some(rows) = rows.filter(|&rows| !question.at_zv && shown < rows) else { return Ok(Some(walk)) };
            lines *= 2;
            question.shown = crate::window::shown_bytes(b, accessible.start.0..accessible.end.0, question.start_byte, rows + lines);
            question.at_zv = question.shown.end >= accessible.end.0;
            self.keep_walk(window, walk)?;
        }
    }
    /// produce_stretch_glyph: each RELATIVE space FACTOR times the pixel
    /// width of its glyph C in FACES, among STRETCHES by byte.
    pub(super) fn relative_stretches(&mut self, relative: Vec<(usize, FaceHandle, char, f64)>, mut faces: Vec<Face>,
                                     stretches: &mut Vec<romacs_layout_input::Stretch>) -> Result<()> {
        for (byte, face, c, factor) in relative {
            let input = romacs_layout_input::MeasureInput {
                font_selection: self.display_state.font_selection_order,
                font_alternatives: self.font_alternative_state()?,
                fontsets: self.fontset_state(),
                no_font: self.no_font_display(),
                faces,
                text: TextSlice { extends: vec![], utf8: c.to_string(), face_runs: vec![FaceRun { bytes: 0..c.len_utf8(), face }], raw: vec![] },
            };
            let advance = if self.has_layout_host() { self.host_layout(&input)?.glyphs[0].0 } else { self.window_state.column };
            faces = input.faces;
            let width = romacs_layout_input::StretchWidth::Width { width: (factor * f64::from(advance)) as i64, zero_ok: false };
            let at = stretches.partition_point(|s: &romacs_layout_input::Stretch| s.byte < byte);
            stretches.insert(at, romacs_layout_input::Stretch { byte, width, tree: None, rule: None });
        }
        Ok(())
    }
    /// Whether WINDOW shows BUFFER's bytes SHOWN as more than its
    /// characters: text there has a `display' or `invisible' property, maybe
    /// through a category or an alias, or an overlay there has one, or a
    /// string to show.
    fn shows_elements(&mut self, window: Value, buffer: Value, shown: std::ops::Range<usize>) -> Result<bool> {
        use crate::known::Known;
        let display = [Known::Display, Known::Invisible].map(|k| self.known_symbol(k));
        let keys = [Known::Display, Known::Invisible, Known::BeforeString, Known::AfterString].map(|k| self.known_symbol(k));
        let prefixes = self.prefix_symbols();
        if self.line_prefix_variable(buffer) { return Ok(true); }
        let names: Vec<Value> = [Known::Display, Known::Invisible, Known::Category].map(|k| self.known_symbol(k)).into_iter().chain(prefixes.clone()).collect();
        let keys: Vec<Value> = keys.into_iter().chain(prefixes).collect();
        let Ok(b) = self.shown_text(buffer) else { return Ok(false) };
        let (at, end) = (ByteOffset(shown.start), ByteOffset(shown.end));
        // An overlay ending at the start shows its after-string there, one
        // starting at the end its before-string: the characters around.
        let low = b.char_start_before(shown.start);
        let high = b.char_end_at(shown.end);
        let around = ByteOffset(low)..ByteOffset(high);
        for name in names {
            if b.store().props_is_empty() { break; }
            let Some(key) = crate::properties::Key::of(name) else { continue };
            let sk = crate::store_val::store_key(key);
            if b.store().props_ref_at(at.0).is_some_and(|(s, _)| s.get(sk).is_some())
                || b.store().props().single_prop_change(romacs_store::Dir::Forward, at.0, end.0, sk).0 < end.0
            {
                return Ok(true);
            }
        }
        let (aliases, defaults) = self.textget_variables();
        for entry in self.list_values(aliases)? {
            if self.cons_pair(entry).is_ok_and(|(key, _)| display.contains(&key)) { return Ok(true); }
        }
        if defaults != Value::NIL { return Ok(true); }
        let mut found = false;
        let mut overlays = vec![];
        self.visit_overlays_in(buffer, around, |overlay, _| overlays.push(overlay))?;
        for overlay in overlays {
            if !self.overlay_applies_to(overlay, window) { continue; }
            for &key in &keys { found |= self.overlay_get(overlay, key)? != Value::NIL; }
        }
        // A character GNU shows as an escape, a control sequence, a box or a
        // display table's glyphs: the elements carry them, each glyph in
        // its own face, for the host to paint and measure as GNU shows them.
        if !found {
            // Printable ASCII, newlines and TABs show as themselves: only
            // other bytes, or a display table, need the iterator's look.
            let Ok(b) = self.shown_text(buffer) else { return Ok(false) };
            let plain = b.store_text().chunks(shown.clone()).is_ok_and(|mut it| {
                it.all(|(slice, _)| plain_bytes(slice.as_bytes()))
            });
            let tables = [Known::BufferDisplayTable, Known::StandardDisplayTable].into_iter()
                .map(|k| { let slot = self.known_slot(k); self.value_in_buffer(slot, buffer) })
                .any(|v| v.is_ok_and(|v| v != Value::NIL && v != Value::UNBOUND));
            if !plain || tables { found = crate::prim::window_text_shows_glyphs(self, window, shown.start, shown.end).unwrap_or(false); }
        }
        Ok(found)
    }
}

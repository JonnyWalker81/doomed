//! Lisp-facing display primitives, window options, and layout queries.
use super::{Graph, Laid, ShownText, TableRef, laid, shown_byte, shown_end};
use crate::{Primitive, Result, Value, Vm, data::Object};
use romacs_face::{LispGraph, NodeView};
use romacs_layout_input::{BandStretches, FaceHandle, TextSlice, WindowSnapshot};

impl Vm {
    /// BUFFER's text as display reads it, a unibyte buffer's through its
    /// mirror (`mirror_shown' brings that up to date).
    pub(crate) fn shown_text(&self, buffer: Value) -> Result<&crate::annotations::AnnotatedBuffer> {
        match self.object(buffer)? {
            Object::Buffer(b) => Ok(b),
            Object::ByteBuffer(b) => b.shown().ok_or_else(|| "unibyte buffer not mirrored".into()),
            _ => Err("buffer required".into()),
        }
    }
    /// What must run before display reads BUFFER's text.
    pub(crate) fn mirror_shown(&mut self, buffer: Value) -> Result<()> {
        match self.object_mut(buffer)? {
            Object::ByteBuffer(b) => b.mirror_now(),
            _ => Ok(()),
        }
    }
    pub(crate) fn display_symbol(&mut self, name: &str) -> Value {
        Value::reference(self.slot(name) + 1, 7)
    }
    pub(crate) fn display_buffer(&mut self, v: Value) -> Result<Value> {
        let v = if let Some(view) = self.str_view(v) {
            let name = view.as_str().ok_or("not-unicode-string")?.to_owned();
            let slot = self.slot(&format!("#:vm2-buffer:{name}"));
            self.var(slot)
        } else {
            v
        };
        match self.object_if(v) {
            Some(Object::Buffer(b)) if b.state.live => Ok(v),
            Some(Object::ByteBuffer(b)) if b.state.live => Ok(v),
            _ => Err("live buffer required".into()),
        }
    }
    pub(crate) fn display_primitive(
        &mut self,
        p: Primitive,
        start: usize,
        n: usize,
    ) -> Result<Value> {
        use Primitive::*;
        if matches!(p, SelectedWindow | WindowBuffer | WindowPoint | WindowStart)
            || (p as usize >= DeleteWindowInternal as usize && p as usize <= WindowTotalWidth as usize)
        {
            return self.window_primitive(p, start, n);
        }
        let valid = match p {
            DisplayDefineFace => n == 2,
            SelectedFrame => n == 0,
            WindowVscroll => n <= 2,
            SetWindowVscroll => (2..=4).contains(&n),
            DisplayError => n >= 1,
            _ => n <= 1,
        };
        if !valid { return Err("wrong primitive arity".into()); }
        if p == DisplayError {
            let message = self.format_string(start, n)?;
            return Err(self.source_string(message)?.to_owned());
        }
        if p == DisplayDefineFace { return self.display_define_face(start); }
        let frame = matches!(p, SelectedFrame | FramePixelWidth | FramePixelHeight);
        let identity = if frame { self.selected_frame_value()? } else { self.selected_window_value()? };
        let argument = if n > 0 && self.mutator.stack[start] != Value::NIL { self.mutator.stack[start] } else { identity };
        if frame && !self.frame(argument).is_ok_and(|f| f.live) {
            return Err("unknown frame/window".into());
        }
        match p {
            SelectedFrame => Ok(identity),
            // window.c Fwindow_vscroll: pixels, else canonical lines, a float when not whole.
            WindowVscroll => {
                let window = self.decode_window(if n > 0 { self.mutator.stack[start] } else { Value::NIL }, true, false)?;
                let pixels = n > 1 && self.mutator.stack[start + 1] != Value::NIL;
                self.window_vscroll(window, pixels)
            }
            SetWindowVscroll => self.set_window_vscroll_primitive(start, n),
            // The top-level frame's is the size it was last displayed at; a child frame's its own.
            FramePixelWidth | FramePixelHeight if self.frame(argument)?.parent == Value::NIL => Value::integer(i64::from(
                if p == FramePixelWidth { self.display_state.width } else { self.display_state.height })),
            FramePixelWidth => Value::integer(i64::from(self.frame_native(argument)?.0)),
            FramePixelHeight => Value::integer(i64::from(self.frame_native(argument)?.1)),
            _ => Err("unknown display primitive".into()),
        }
    }
    fn display_define_face(&mut self, start: usize) -> Result<Value> {
        let name = self.mutator.stack[start];
        if !matches!(Graph(self).view(name.0), NodeView::Symbol(_)) {
            return Err("face symbol required".into());
        }
        let spec = self.mutator.stack[start + 1];
        self.declare_face(name, spec)?;
        self.display_state.version += 1;
        // A new face can name text whose face no snapshot resolved yet.
        self.display_state.shown.clear();
        Ok(name)
    }
    // Fset_window_vscroll: VSCROLL lines of the frame's height, or
    // pixels, truncated, never negative; the value is the vscroll.
    fn set_window_vscroll_primitive(&mut self, start: usize, n: usize) -> Result<Value> {
        let value = self.mutator.stack[start + 1];
        let amount = match (value.integer_value(), self.object_if(value)) {
            (Some(i), _) => i as f64,
            (None, Some(Object::Float(f))) => *f,
            _ => {
                let predicate = self.intern("numberp");
                return Err(self.signal_error("wrong-type-argument", &[predicate, value], "Wrong type argument: numberp".into()));
            }
        };
        let pixels = n > 2 && self.mutator.stack[start + 2] != Value::NIL;
        let line = f64::from(self.window_state.line.max(1));
        let next = (if pixels { amount } else { line * amount }).trunc().clamp(0.0, f64::from(u32::MAX)) as u32;
        let window = self.decode_window(self.mutator.stack[start], true, false)?;
        let building_band = self.display_state.building_band;
        let (deferred, changed) = {
            let w = self.window_mut(window)?;
            if building_band {
                let mut deferred = false;
                if next != w.vscroll_px || w.pending_vscroll.is_some() {
                    deferred = w.pending_vscroll.is_none();
                    w.pending_vscroll = Some(next);
                }
                (deferred, false)
            } else {
                let changed = w.vscroll_px != next;
                w.vscroll_px = next;
                (false, changed)
            }
        };
        if deferred {
            self.display_state.diagnostics.get_mut().push(
                ":eval: deferred set-window-vscroll until after paint (D-ML1)".into(),
            );
        }
        if changed {
            self.display_state.version += 1;
        }
        self.window_vscroll_of(next, pixels)
    }
    /// WINDOW's vertical scroll, as `window-vscroll' answers it.
    fn window_vscroll(&mut self, window: Value, pixels: bool) -> Result<Value> {
        // The committed scroll: one set while a band is built applies after.
        let px = self.window(window)?.vscroll_px;
        self.window_vscroll_of(px, pixels)
    }
    /// PX pixels of vertical scroll, or with PIXELS nil in canonical lines
    /// (FRAME_CANON_Y_FROM_PIXEL_Y: a float unless whole).
    fn window_vscroll_of(&mut self, px: u32, pixels: bool) -> Result<Value> {
        let line = self.window_state.line.max(1);
        if pixels || px % line == 0 { return Value::integer(i64::from(if pixels { px } else { px / line })); }
        Ok(self.allocate_object(crate::data::Object::Float(f64::from(px) / f64::from(line))))
    }
    /// Copy the selected window into Seam L. No heap handle or borrowed storage escapes.
    /// `buffer_version` is a conservative VM display revision (also changes on face,
    /// point and window mutations); hosts may compare it to request a redraw.
    /// Read-only: how many windows hold a published snapshot. The publication
    /// map is Rust-side state, not a Lisp heap object, so no heap-object or
    /// live-byte count can observe a leak in it; a test has to ask directly.
    pub fn published_window_count(&self) -> usize {
        self.display_state.previous.len()
    }
    /// Read-only: the buffer byte window ID's last published text starts at;
    /// the snapshot's byte offsets count from it.
    pub fn published_base(&self, id: u64) -> usize {
        self.display_state.base(id)
    }
    /// Read-only: the buffer byte window ID's last published text shows at
    /// its byte DISPLAY.
    pub fn published_buffer_byte(&self, id: u64, display: usize) -> usize {
        self.display_state.segments(id).map_or(self.display_state.base(id) + display, |s| shown_byte(s, display))
    }
    /// The revision of BUFFER's text: what a publication of it shows.
    pub(super) fn text_revision(&self, buffer: Value) -> Option<u64> {
        match self.object_if(buffer)? {
            Object::Buffer(buffer) => Some(buffer.body().edits_revision()),
            _ => None,
        }
    }
    /// Window ID's publication in FRAME, the one this paint lays out: how
    /// its display bytes map to its buffer, and what it showed of it.
    pub(crate) fn display_picture(&self, frame: &romacs_layout_input::FrameSnapshot, id: u64) -> Option<crate::TypingPicture> {
        let snapshot = frame.windows.iter().chain(frame.children.iter().flat_map(|child| &child.windows))
            .map(|placed| &placed.snapshot).find(|snapshot| snapshot.id == id)?;
        if self.display_state.previous.get(&id)?.buffer_version != snapshot.buffer_version { return None; }
        let shown = self.display_state.shown.get(&id)?;
        let clips = snapshot.wrap == romacs_layout_input::LineWrap::Truncate || snapshot.hscroll != romacs_layout_input::Hscroll::default();
        let mapping = (self.published_base(id), self.display_state.segments(id).unwrap_or_default().to_vec());
        let point = (snapshot.point_byte, self.published_buffer_byte(id, snapshot.point_byte));
        Some(crate::TypingPicture::new((id, shown.view_generation, shown.text_revision?), mapping, point, clips))
    }
    /// How many times a mode-line expansion entered the evaluator: its
    /// `:eval' elements and the `%@' and `%s' specs, since the VM started.
    pub fn mode_line_evals(&self) -> u64 {
        self.display_state.mode_line_evals
    }
    /// Read-only: the display version a renderer uses to decide whether to repaint.
    pub fn display_version(&self) -> u64 {
        self.display_state.version
    }
    /// The selected window's id, on whichever frame it is.
    pub fn selected_window_id(&mut self) -> Result<u64> {
        let window = self.selected_window_value()?;
        Ok(self.window(window)?.id)
    }
    pub fn display_snapshot(&mut self, width: u32, height: u32) -> Result<WindowSnapshot> {
        let window = self.selected_window_value()?;
        self.snapshot_window(window, width, height)
    }
    pub(crate) fn snapshot_window(
        &mut self,
        window: Value,
        width: u32,
        height: u32,
    ) -> Result<WindowSnapshot> {
        let root = self.slot("#:vm2-snapshot-window");
        let slot = self.slot("#:vm2-window-buffer");
        self.set_var(root, window);
        self.set_var(slot, self.window(window)?.buffer);
        let outcome = self.snapshot_window_inner(root, slot, width, height);
        self.set_var(root, Value::UNBOUND);
        self.set_var(slot, Value::UNBOUND);
        outcome
    }
    /// init_iterator's line wrap in the current buffer, for a window
    /// COLUMNS wide that is or is not as wide as its frame.
    pub(crate) fn line_wrap(&mut self, full_width: bool, columns: i64) -> Result<romacs_layout_input::LineWrap> {
        use romacs_layout_input::LineWrap;
        use crate::known::Known;
        let mut var = |k: Known| { let slot = self.known_slot(k); self.variable_value(slot) };
        let partial = var(Known::TruncatePartialWidthWindows)?;
        let continued = (full_width || partial == Value::NIL || partial.integer_value().is_some_and(|n| n <= columns))
            && var(Known::TruncateLines)? == Value::NIL;
        Ok(if !continued { LineWrap::Truncate } else if var(Known::WordWrap)? == Value::NIL { LineWrap::Window } else { LineWrap::Word })
    }
    /// WINDOW's line wrap for BUFFER: a horizontally scrolled window
    /// truncates its lines (`init_iterator`).
    pub(crate) fn window_line_wrap(&mut self, window: Value, buffer: Value) -> Result<romacs_layout_input::LineWrap> {
        if self.window(window)?.hscroll != 0 { return Ok(romacs_layout_input::LineWrap::Truncate); }
        self.window_options_wrap(window, buffer)
    }
    /// How BUFFER's options wrap lines in WINDOW, before a horizontal
    /// scroll truncates them: `truncate-lines`, `truncate-partial-width-windows`
    /// and `word-wrap`.
    pub(crate) fn window_options_wrap(&mut self, window: Value, buffer: Value) -> Result<romacs_layout_input::LineWrap> {
        let w = self.window(window)?;
        let (x, width) = (w.x, w.width);
        let root = self.root_of(window)?;
        let full_width = self.window(root).is_ok_and(|r| r.x == x && r.width == width);
        let columns = i64::from(width / self.window_state.column.max(1));
        let saved = self.buffer_cell();
        self.set_buffer_cell(buffer);
        let wrap = self.line_wrap(full_width, columns);
        self.set_buffer_cell(saved);
        wrap
    }
    /// BUFFER's `tab-width' as GNU's SANE_TAB_WIDTH: 1 to 1000, else 8.
    pub(crate) fn buffer_tab_width(&mut self, buffer: Value) -> Result<u32> {
        let width = self.buffer_known(buffer, crate::known::Known::TabWidth)?;
        Ok(width.integer_value().filter(|w| (1..=1000).contains(w)).unwrap_or(8) as u32)
    }
    /// Where BUFFER's underlines go (xterm.c x_draw_glyph_string): GNU's C
    /// variables `underline-minimum-offset' (1), `x-underline-at-descent-line'
    /// (nil) and `x-use-underline-position-properties' (t), their buffer's
    /// values, each its C default while unbound.
    pub(super) fn buffer_underline_rules(&mut self, buffer: Value) -> romacs_layout_input::UnderlineRules {
        let mut value = |name: &str| self.buffer_variable(buffer, name).ok().filter(|v| *v != Value::UNBOUND);
        let minimum = value("underline-minimum-offset");
        let at_descent = value("x-underline-at-descent-line");
        let position = value("x-use-underline-position-properties");
        romacs_layout_input::UnderlineRules {
            minimum_offset: minimum.and_then(|v| v.integer_value()).map_or(1, |v| v.clamp(0, i64::from(u32::MAX)) as u32),
            at_descent_line: at_descent.is_some_and(|v| v != Value::NIL),
            use_position: position.is_none_or(|v| v != Value::NIL),
        }
    }
    /// The value of variable K in BUFFER, its slot not looked up by name.
    pub(crate) fn buffer_known(&mut self, buffer: Value, k: crate::known::Known) -> Result<Value> {
        let saved = self.buffer_cell();
        self.set_buffer_cell(buffer);
        let slot = self.known_slot(k);
        let value = self.variable_value(slot);
        self.set_buffer_cell(saved);
        value
    }
    /// The value of variable NAME in BUFFER (`buffer-local-value').
    pub(crate) fn buffer_variable(&mut self, buffer: Value, name: &str) -> Result<Value> {
        let saved = self.buffer_cell();
        self.set_buffer_cell(buffer);
        let slot = self.slot(name);
        let value = self.variable_value(slot);
        self.set_buffer_cell(saved);
        value
    }
    /// WINDOW's horizontal scroll in pixels for its BUFFER's rows: its
    /// columns times the frame's column width, limited as
    /// window_hscroll_limited limits them; under `auto-hscroll-mode'
    /// `current-line' rows but point's keep `min_hscroll' (init_iterator).
    pub(crate) fn window_hscroll_px(&mut self, window: Value, buffer: Value) -> Result<romacs_layout_input::Hscroll> {
        let w = self.window(window)?;
        let (hscroll, min) = (w.hscroll, w.min_hscroll);
        if hscroll == 0 && min == 0 { return Ok(Default::default()); }
        let column = i64::from(self.window_state.column.max(1));
        let px = |n: i64| u32::try_from(n.saturating_mul(column).clamp(0, i64::from(i32::MAX) / 2)).unwrap_or(0);
        let rows = if self.hscrolls_current_line(window, buffer)? { min } else { hscroll };
        Ok(romacs_layout_input::Hscroll { rows: px(rows), point_row: px(hscroll) })
    }
    /// GNU's hscrolling_current_line_p: WINDOW's BUFFER has
    /// `auto-hscroll-mode' `current-line' and no explicit scroll holds it.
    pub(crate) fn hscrolls_current_line(&mut self, window: Value, buffer: Value) -> Result<bool> {
        if self.window(window)?.suspend_auto_hscroll { return Ok(false); }
        let mode = self.buffer_known(buffer, crate::known::Known::AutoHscrollMode)?;
        Ok(mode == self.known_symbol(crate::known::Known::CurrentLine))
    }
    /// Whether `redisplay-highlight-region-function' leaves WINDOW's region
    /// to the native highlight: it is `romacs--native-region' itself, which
    /// runs no Lisp (`pre_redisplay_has_work'), or the window's last answer,
    /// kept as its `internal-region-overlay', was `romacs--native-region''s,
    /// or no highlight Lisp has answered for the window (a session that
    /// runs none). A wrapper that answered otherwise (rect.el's rectangle,
    /// nil while it shows none) drew the region itself.
    pub(super) fn native_region_asked(&mut self, window: Value) -> Result<bool> {
        let highlight = self.slot("redisplay-highlight-region-function");
        if self.variable_value(highlight)? == self.display_symbol("romacs--native-region") { return Ok(true); }
        let (key, token) = (self.display_symbol("internal-region-overlay"), self.display_symbol("romacs-native-region"));
        Ok(self.window(window)?.parameters.iter().find(|&&(k, _)| k == key).is_none_or(|&(_, v)| v == token))
    }
    pub(super) fn snapshot_region(&mut self, window: Value, buffer: Value, point: i64) -> Result<Option<std::ops::Range<usize>>> {
        if window != self.selected_window_value()? { return Ok(None); }
        let saved = self.buffer_cell();
        self.set_buffer_cell(buffer);
        let active = (|| -> Result<bool> {
            let mark = self.known_slot(crate::known::Known::MarkActive);
            let transient = self.known_slot(crate::known::Known::TransientMarkMode);
            Ok(self.variable_value(mark)? != Value::NIL && self.variable_value(transient)? != Value::NIL)
        })();
        self.set_buffer_cell(saved);
        if !active? || !self.native_region_asked(window)? { return Ok(None); }
        let Some(marker) = self.buffer_mark_value(buffer) else { return Ok(None); };
        let Some(Object::Marker(mark)) = self.object_if(marker) else { return Ok(None); };
        if mark.buffer != buffer { return Ok(None); }
        let Some(mark) = self.marker_position_value(marker)?.integer_value() else { return Ok(None); };
        let Ok(b) = self.shown_text(buffer) else { return Ok(None); };
        let accessible = b.accessible();
        let mark = b.byte_of_char(crate::coordinates::CharOffset((mark - 1).max(0) as usize))?.0
            .clamp(accessible.start.0, accessible.end.0);
        let point = b.byte_of_char(crate::coordinates::CharOffset((point - 1).max(0) as usize))?.0
            .clamp(accessible.start.0, accessible.end.0);
        Ok(Some(mark.min(point)..mark.max(point)))
    }
    /// WINDOW laid out from its start as painting will, with the bands it
    /// paints now (`painted_band`): from its record while what it read
    /// (`ShownKey`) is unchanged, else laid out now and recorded under the
    /// key now, painted or not. None as `lay_out_window`. Runs no Lisp.
    pub(crate) fn window_layout(&mut self, window: Value) -> Result<Option<Laid>> {
        let (width, height) = self.window_body_size(window)?;
        let key = self.shown_key(window, width, height)?;
        let id = self.window(window)?.id;
        if let Some((known, laid)) = self.display_state.laid.get(&id) && *known == key { return Ok(Some(*laid)); }
        let Some((end, shown)) = self.lay_out_window(window)? else { return Ok(None) };
        let byte = shown.base + end.end;
        let b = self.shown_text(self.window(window)?.buffer)?;
        let byte = shown.segments.as_ref().map_or(byte, |segments| shown_end(segments, end.end, b.len_bytes(), |at| b.newline_at(at)));
        let laid = laid(&end, byte, shown.base, shown.text.utf8.len(), shown.at_zv, shown.segments.as_deref());
        self.display_state.laid.insert(id, (key, laid));
        Ok(Some(laid))
    }
    /// The height of WINDOW's text area as painting lays it out now: its
    /// recorded layout's while its key holds, else its size less its bands.
    /// None as `lay_out_window`.
    pub(crate) fn window_text_area_height(&mut self, window: Value) -> Result<Option<f32>> {
        let (width, height) = self.window_body_size(window)?;
        let key = self.shown_key(window, width, height)?;
        let id = self.window(window)?.id;
        if let Some((known, laid)) = self.display_state.laid.get(&id) && *known == key { return Ok(Some(laid.body_height)); }
        if !self.may_lay_out(window)? { return Ok(None); }
        let header = if self.painted_band(window, true)?.0.is_some() { self.host_band_height(window, true)? } else { 0 };
        let mode = if self.painted_band(window, false)?.0.is_some() { self.host_band_height(window, false)? } else { 0 };
        Ok(Some((height as f32 - header as f32 - mode as f32).max(0.0)))
    }
    /// Whether the end recorded for WINDOW still holds (GNU's Fwindow_end
    /// asks `window_end_valid', `clip_changed' and `window_outdated'):
    /// nothing it showed has changed since, and no `force-window-update'
    /// waits. Point may have moved.
    pub(crate) fn window_end_current(&mut self, window: Value) -> Result<bool> {
        let (width, height) = self.window_body_size(window)?;
        let key = self.shown_key(window, width, height)?;
        let w = self.window(window)?;
        Ok(w.end_valid && self.display_state.previous.contains_key(&w.id)
            && self.display_state.shown.get(&w.id).is_some_and(|shown| shown.ended.as_ref().unwrap_or(&shown.key).same_display(&key)))
    }
    /// Redisplay recorded WINDOW's end from `window_layout' before any
    /// paint: it holds for what the window shows now.
    pub(crate) fn record_end_laid(&mut self, window: Value) -> Result<()> {
        let (width, height) = self.window_body_size(window)?;
        let key = self.shown_key(window, width, height)?;
        let id = self.window(window)?.id;
        if let Some(shown) = self.display_state.shown.get_mut(&id) { shown.ended = Some(key); }
        self.window_mut(window)?.end_valid = true;
        Ok(())
    }
    /// Lay out WINDOW as it paints itself (with its bands and vertical scroll),
    /// returning its `WindowEnd` and `ShownText`. None without a layout host
    /// or until a host lays frames out (paint's path).
    pub(crate) fn lay_out_window(&mut self, window: Value) -> Result<Option<(romacs_layout_input::WindowEnd, ShownText)>> {
        if !self.may_lay_out(window)? { return Ok(None); }
        let (width, height) = self.window_body_size(window)?;
        let mut shown = self.window_text_kept(window, height, None, true, None)?;
        let w = self.window(window)?;
        let (id, buffer, vscroll_px) = (w.id, w.buffer, w.vscroll_px);
        let (mode_line, mode_line_face, mode_stretches) = self.painted_band(window, false)?;
        let (header_line, header_line_face, header_stretches) = self.painted_band(window, true)?;
        let (tab_width, wrap) = (self.buffer_tab_width(buffer)?, self.window_line_wrap(window, buffer)?);
        let table = self.window_faces(window)?;
        let chrome = self.window_chrome(window, &table, false)?;
        let header_line_rule = self.header_line_rule(window, &table, header_line.is_some())?;
        let faces = shown.faces.published(self.face_table(&shown.table));
        let empty = TextSlice { extends: vec![], utf8: String::new(), face_runs: vec![], raw: vec![] };
        let snapshot = WindowSnapshot {
            underline_rules: Default::default(),
            band_stretches: BandStretches { header_line: header_stretches, mode_line: mode_stretches }, header_line_rule,
            id, width, height, start_byte: shown.start_byte, point_byte: shown.point_byte, buffer_version: 0,
            text: std::mem::replace(&mut shown.text, empty), mode_line, mode_line_face, header_line, header_line_face,
            vscroll_px, hscroll: self.window_hscroll_px(window, buffer)?, faces, tab_width, wrap,
            cursor_off: false, cursor: Default::default(),
            stretches: std::mem::take(&mut shown.stretches), images: std::mem::take(&mut shown.images),
            wrap_flips: std::mem::take(&mut shown.wrap_flips), line_numbers: shown.line_numbers.clone(),
            wrap_prefixes: std::mem::take(&mut shown.wrap_prefixes), chrome,
        };
        if self.font_alternatives_moved() { self.font_alternative_state()?; }
        let frame = romacs_layout_input::FrameSnapshot {
            font_selection: self.display_state.font_selection_order,
            font_alternatives: self.display_state.font_alternatives.clone(),
            fontsets: self.fontset_state(), width, height, background_alpha: 1.0,
            children: vec![], tab_bar: None, chrome: Default::default(), pane_headers: None,
            windows: vec![romacs_layout_input::PlacedWindowSnapshot { buffer_id: None, x: 0, y: 0, snapshot }],
            no_font: self.no_font_display(),
        };
        let end = self.host_lay_out(&frame, buffer)?;
        let snap = frame.windows.into_iter().next().ok_or("layout host laid out no window")?.snapshot;
        (shown.text, shown.stretches, shown.images, shown.wrap_flips) = (snap.text, snap.stretches, snap.images, snap.wrap_flips);
        Ok(Some((end, shown)))
    }
    /// Whether `lay_out_window` lays WINDOW out.
    pub(crate) fn may_lay_out(&mut self, window: Value) -> Result<bool> {
        let w = self.window(window)?;
        let (id, mini) = (w.id, w.mini);
        let painted = || self.display_state.previous.contains_key(&id)
            && self.display_state.shown.get(&id).is_some_and(|shown| shown.key.faces == self.display_state.face_revision);
        Ok(self.display_state.hosted && self.has_layout_host() && (!mini || painted()))
    }
    /// GNU's Fwindow_line_height (window.c:2048) for live WINDOW over the
    /// rows painting lays out from its start: LINE nil is point's row,
    /// `header-line' and `mode-line' the bands, an integer the row counted
    /// from the top (from the bottom when negative): (HEIGHT VPOS YPOS
    /// OFFBOT). Nil in batch, before a layout, or with no such row, which
    /// GNU's callers read as "use pos-visible-in-window-p".
    pub(crate) fn window_line_height(&mut self, line: Value, window: Value) -> Result<Value> {
        let noninteractive = self.slot("noninteractive");
        if self.variable_value(noninteractive)? != Value::NIL || !self.display_state.hosted { return Ok(Value::NIL); }
        // Only a window displayed as it now is answers (GNU: its current
        // matrix up to date, its cursor where point is).
        let (width, height) = self.window_body_size(window)?;
        let key = self.shown_key(window, width, height)?;
        let point = self.window_point_value(window)?.as_integer()?;
        let id = self.window(window)?.id;
        if !self.display_state.shown.get(&id).is_some_and(|shown| shown.key.same_display(&key) && shown.point == point) { return Ok(Value::NIL); }
        let Some((end, shown)) = self.lay_out_window(window)? else { return Ok(Value::NIL) };
        let list = |vm: &mut Self, items: [i64; 4]| -> Result<Value> {
            let items = items.map(Value::integer).into_iter().collect::<Result<Vec<_>>>()?;
            Ok(vm.list_value(&items))
        };
        let body = end.body_height;
        // The bands the window last showed.
        let id = self.window(window)?.id;
        let bands = self.display_state.previous.get(&id).map_or((false, false), |s| (s.header_line.is_some(), s.mode_line.is_some()));
        let header = if bands.0 { self.host_band_height(window, true)? } else { 0 };
        if line == self.intern("header-line") {
            return if header > 0 { list(self, [i64::from(header), 0, 0, 0]) } else { Ok(Value::NIL) };
        }
        if line == self.intern("mode-line") {
            if !bands.1 { return Ok(Value::NIL); }
            let height = self.host_band_height(window, false)?;
            return list(self, [i64::from(height), 0, i64::from(header) + body as i64, 0]);
        }
        // Rows past the text's end are empty rows of the default face's
        // height, down to the text area's bottom, as GNU's matrix has them.
        let mut rows: Vec<_> = end.rows.iter().filter(|r| r.y < body).copied().collect();
        // Point's row is a text row, never the filler below the text.
        let cursor = rows.iter().rposition(|r| r.start <= shown.point_byte);
        if shown.at_zv && end.end >= shown.text.utf8.len() {
            // The default face's own height, remapped (text-scale), not the floor.
            let table = self.window_faces(window)?;
            let line = self.face_row_height(vec![self.face_table(&table).face(FaceHandle(0))], vec![0]).unwrap_or_else(|_| self.min_row_height()) as f32;
            let mut y = rows.last().map_or(0.0, |r| r.y + r.height);
            while y < body { rows.push(romacs_layout_input::Row { start: shown.text.utf8.len(), y, height: line }); y += line; }
        }
        let at = if line == Value::NIL {
            match cursor { Some(at) => at, None => return Ok(Value::NIL) }
        } else {
            let Some(n) = line.integer_value() else { return Ok(Value::NIL) };
            let mut i = 0usize;
            while (n < 0 || (i as i64) < n) && i < rows.len() && rows[i].y + rows[i].height < body { i += 1; }
            if i >= rows.len() { return Ok(Value::NIL); }
            match i64::try_from(i).unwrap_or(i64::MAX).checked_add(n + 1) {
                _ if n + 1 >= 0 => i,
                Some(back) if back >= 0 => back as usize,
                _ => return Ok(Value::NIL),
            }
        };
        let row = rows[at];
        let crop = (row.y + row.height - body).max(0.0);
        list(self, [(row.height + row.y.min(0.0) - crop) as i64, at as i64, row.y as i64, crop as i64])
    }
    /// Effective `scroll-margin` in rows for WINDOW, whose text area is BODY
    /// pixels tall: capped at a quarter of the window (and less than half).
    pub(crate) fn scroll_margin_rows(&mut self, window: Value, body: u32) -> Result<i64> {
        let buffer = self.window(window)?.buffer;
        let margin = self.buffer_known(buffer, crate::known::Known::ScrollMargin)?.integer_value().unwrap_or(0);
        if margin <= 0 { return Ok(0); }
        let lines = i64::from(body / self.window_state.line.max(1));
        let most = ((lines - 1) / 2).min(lines / 4).max(0);
        Ok(margin.min(most))
    }
    /// Where point shows on its line in WINDOW via `Query::XOf`.
    /// None without a layout host.
    pub(crate) fn point_place(&mut self, window: Value, point_byte: usize) -> Result<Option<romacs_layout_input::PointPlace>> {
        if !self.has_layout_host() { return Ok(None); }
        let buffer = self.window(window)?.buffer;
        let opts = crate::layout_view::QueryOpts { vscroll_px: Some(0), point_byte: Some(point_byte), ..Default::default() };
        if self.is_plain_for_query(window, buffer)? {
            let Some(romacs_layout_input::Reply::XOf(place)) = self.query_plain(window, buffer, opts, romacs_layout_input::Query::XOf { pos: point_byte })? else { return Ok(None) };
            return Ok(Some(place));
        }
        let Ok(b) = self.shown_text(buffer) else { return Ok(None) };
        let zv = b.accessible().end.0;
        let to = if point_byte < zv { b.newline_after(point_byte, zv).map_or(zv, |nl| nl + 1) } else { zv };
        // Point's visible line: hidden newlines join lines, as paint shows them.
        let line = self.visible_line_start(window, buffer, point_byte)?;
        let to = self.visible_line_end(window, buffer, to, zv)?;
        let shown = self.window_text_kept(window, 0, Some(line..to), true, Some(point_byte))?;
        let opts = crate::layout_view::QueryOpts { point_byte: Some(shown.point_byte), ..opts };
        let Some(romacs_layout_input::Reply::XOf(place)) = self.query_shown(window, buffer, &shown, opts, romacs_layout_input::Query::XOf { pos: shown.point_byte })? else { return Ok(None) };
        Ok(Some(place))
    }
    /// The least height a painted row can have: the default face's row
    /// height as the host realizes it, which every row reaches (the frame's
    /// line, set only at a resize, can be taller after the default face
    /// shrinks), else the frame's line. Kept per face revision.
    pub(crate) fn min_row_height(&mut self) -> u32 {
        match self.display_faces() {
            Ok(table) => self.row_floor_of(&table),
            Err(_) => self.window_state.line.max(1),
        }
    }
    /// The least height a row in TABLE's faces can have: its default face's
    /// row height, as `min_row_height'.  Kept per table and face revision.
    pub(crate) fn row_floor_of(&mut self, table: &TableRef) -> u32 {
        let line = self.window_state.line.max(1);
        if !self.has_layout_host() { return line; }
        let revision = self.display_state.face_revision;
        if let Some((known, height)) = self.face_table(table).floor.get() && known == revision { return height; }
        let default = self.face_table(table).face(FaceHandle(0));
        let height = self.face_row_height(vec![default], vec![0]).map_or(line, |height| height.clamp(1, line));
        self.face_table(table).floor.set(Some((revision, height)));
        height
    }
    /// WINDOW's chrome for its text from buffer byte BASE, which reaches
    /// the accessible end when AT_ZV: the boundary indicators' marks.
    pub(super) fn text_chrome(&mut self, window: Value, table: &TableRef, base: usize, at_zv: bool) -> Result<romacs_layout_input::WindowChrome> {
        let mut chrome = self.window_chrome(window, table, true)?;
        let begv = match self.shown_text(self.window(window)?.buffer) { Ok(b) => b.accessible().start.0, _ => 0 };
        (chrome.indicators.bob, chrome.indicators.eob) = (base <= begv, at_zv);
        Ok(chrome)
    }
    /// WINDOW's text width less its margins, fringes and right divider,
    /// and its height less its bottom divider, as a frame's snapshot gives
    /// them (`snapshot_leaves').
    pub(crate) fn window_text_width(&mut self, window: Value) -> Result<u32> {
        Ok(self.window_body_size(window)?.0)
    }
    pub(crate) fn window_body_size(&mut self, window: Value) -> Result<(u32, u32)> {
        let [left, right] = self.window_text_insets(window)?;
        let [_, below] = self.window_dividers(window)?;
        let tab = self.window_tab_line_height(window)?;
        let w = self.window(window)?;
        Ok((w.width.saturating_sub(left + right), w.height.saturating_sub(below + tab)))
    }
}

//! Point visibility (one rule) and horizontal scrolling.
//!
//! After a command, if point's row is not fully shown inside `scroll-margin`:
//! within a window's height of the screen (or with `scroll-conservatively`
//! above 100), scroll just enough; farther, centre it. A row taller than the
//! window counts as shown. A forced start stands and moves offscreen point to
//! the nearest shown row inside `scroll-margin`, via `romacs-layout`'s pure
//! `just_visible` query.
//!
//! The rows a window shows are what its redisplay fontifies
//! ([`Vm::displayed_range`]), counted the same way.
use crate::{coordinates::{ByteOffset, CharOffset}, data::Object, known::Known, text::{Newlines, TextBody}, *};

/// The byte where the `rows` logical lines from `from` end: after their last
/// newline, or `zv`. The text's line index gives it: in a folded buffer the
/// lines run through hidden text, which this never reads.
fn rows_end(text: &TextBody, from: usize, rows: usize, zv: usize) -> usize {
    if rows == 0 { return from; }
    let end = text.line_of_byte(ByteOffset(from)).and_then(|line| text.byte_of_line(line.saturating_add(rows)));
    end.map_or(zv, |end| end.0.min(zv))
}

/// The start of the line holding byte AT of TEXT, not before BEGV.
pub(crate) fn line_start(text: &TextBody, begv: usize, at: usize) -> usize {
    text.previous_newline(at, begv).map_or(begv, |newline| newline + 1)
}

/// How many newlines TEXT holds in FROM..TO, LIMIT at most.
pub(crate) fn newlines(text: &TextBody, from: usize, to: usize, limit: usize) -> usize {
    if from >= to { return 0; }
    text.newlines_after(from, to, limit).count
}

/// The bytes of TEXT a window starting at START can show in ROWS rows,
/// within ACCESSIBLE: from the start of START's line through the end of
/// the ROWS-th line from START. Every row is at least one frame line tall
/// and every line takes at least one row, so no shown byte lies outside.
pub(crate) fn shown_bytes(text: &TextBody, accessible: std::ops::Range<usize>, start: usize, rows: usize) -> std::ops::Range<usize> {
    let start = start.clamp(accessible.start, accessible.end);
    line_start(text, accessible.start, start)..rows_end(text, start, rows, accessible.end)
}

impl Vm {
    /// Redisplay's one point-visibility step for live WINDOW, whose text
    /// area is TEXT_HEIGHT pixels: its start shows point on a whole row
    /// (`redisplay_point_visibility'), then its hscroll keeps point's
    /// cursor inside the text area (`hscroll_window'). A changed hscroll
    /// can change how lines wrap, so the start is checked again.
    /// Returns true when `window-start` changed.
    pub(crate) fn keep_point_visible(&mut self, window: Value, text_height: u32) -> Result<bool> {
        let mut moved = self.redisplay_point_visibility(window, text_height)?;
        if self.hscroll_window(window, None)? {
            moved |= self.redisplay_point_visibility(window, text_height)?;
        }
        Ok(moved)
    }

    /// GNU's hscroll_window_tree (xdisp.c:16625) for live WINDOW: with
    /// `auto-hscroll-mode' and no explicit scroll holding it, scroll so
    /// that point's cursor is in the text area outside `hscroll-margin'
    /// columns of either edge, by `hscroll-step' or, when that is 0, to put
    /// point mid-window (near the right edge at a line's end); never below
    /// the window's `min_hscroll'. Remembers point as the window's old
    /// point. True when the hscroll changed. PUBLISHED, the window's last
    /// published snapshot with point at that byte of its text, places
    /// point from its line (`point_line_snapshot') without building the
    /// window's text and faces again.
    pub(crate) fn hscroll_window(&mut self, window: Value, published: Option<(&romacs_layout_input::WindowSnapshot, usize)>) -> Result<bool> {
        let w = self.window(window)?;
        if w.mini || !w.live() { return Ok(false); }
        let (buffer, hscroll, min, old) = (w.buffer, w.hscroll, w.min_hscroll, w.old_point);
        let point = self.window_point_value(window)?.as_integer()?;
        // Moving point ends an explicit scroll's hold.
        let old = if old == Value::NIL { None } else { self.marker_position_value(old)?.integer_value() };
        if self.window(window)?.suspend_auto_hscroll && old != Some(point) { self.window_mut(window)?.suspend_auto_hscroll = false; }
        self.set_window_old_point(window, Value::integer(point)?, buffer)?;
        if self.window(window)?.suspend_auto_hscroll || self.buffer_variable(buffer, "auto-hscroll-mode")? == Value::NIL { return Ok(false); }
        // Only a truncated row needs scrolling: a window that continues its
        // lines and is not scrolled has none.
        if hscroll == 0 && self.window_line_wrap(window, buffer)? != romacs_layout_input::LineWrap::Truncate { return Ok(false); }
        let Ok(b) = self.shown_text(buffer) else { return Ok(false) };
        let accessible = b.accessible();
        let point_byte = b.byte_of_char(CharOffset((point.max(1) - 1) as usize))?.0.clamp(accessible.start.0, accessible.end.0);
        let place = match published {
            Some((snapshot, at)) if self.has_layout_host() => match self.query_snapshot(snapshot, buffer, romacs_layout_input::Query::XOf { pos: at })? {
                Some(romacs_layout_input::Reply::XOf(place)) => Some(place),
                _ => None,
            },
            // Point's line alone is laid out.
            _ => self.point_place(window, point_byte)?,
        };
        let Some(place) = place else { return Ok(false) };
        let current_line = self.hscrolls_current_line(window, buffer)?;
        let column = i64::from(self.window_state.column.max(1));
        let width = i64::from(self.window_text_width(window)?);
        let margin = self.buffer_variable(buffer, "hscroll-margin")?.integer_value().unwrap_or(0).clamp(0, 1_000_000) * column;
        let step = self.buffer_variable(buffer, "hscroll-step")?;
        let step = Step::of(step.integer_value(), match self.object(step) { Ok(Object::Float(f)) => Some(*f), _ => None });
        let (x, offset, line_x) = (place.x.round() as i64, place.gutter.round() as i64, place.line_x.round() as i64);
        let scroll = (hscroll != 0 && x <= margin + offset)
            || (place.truncated_right && x >= width - margin)
            || (current_line && hscroll != min && !place.truncated_left);
        if !scroll { return Ok(false); }
        let wanted = match step {
            Step::Columns(0) => if place.at_eol { width - 4 * column } else { width / 2 },
            _ if x >= width - margin => match step {
                Step::Fraction(f) => (width as f64 * (1.0 - f)) as i64 - margin,
                Step::Columns(n) => width - n * column - margin,
            },
            Step::Fraction(f) => (width as f64 * f) as i64 + margin + offset,
            Step::Columns(n) => n * column + margin + offset,
        };
        let new = ((line_x - wanted).max(0) / column).max(min);
        // Point's row in `current-line' mode can need the same amount
        // re-applied on another line: the snapshot places it by point.
        if new == hscroll { return Ok(false); }
        self.window_mut(window)?.hscroll = new;
        self.display_state.version += 1;
        Ok(true)
    }

    /// Text-area rows of the window with `text_height` pixels: (fully
    /// visible, displayed including a partial last row).
    pub(crate) fn window_rows(&self, text_height: u32) -> (usize, usize) {
        let line = self.window_state.line.max(1);
        ((text_height / line) as usize, text_height.div_ceil(line) as usize)
    }

    fn byte_at(&self, buffer: Value, pos: i64) -> Result<usize> {
        let b = self.shown_text(buffer)?;
        let r = b.accessible();
        Ok(b.byte_of_char(CharOffset(usize::try_from(pos - 1).unwrap_or(0)))?.0.clamp(r.start.0, r.end.0))
    }

    fn pos_at(&self, buffer: Value, byte: usize) -> Result<Value> {
        let b = self.shown_text(buffer)?;
        let r = b.accessible();
        Value::integer(i64::try_from(b.char_of_byte(ByteOffset(byte.clamp(r.start.0, r.end.0)))?.0).unwrap_or(i64::MAX) + 1)
    }

    /// Keep point visible in live, non-minibuffer `window`, whose text area is
    /// `text_height` pixels, via the single point-visibility rule.
    /// Returns true when `window-start` moved.
    #[expect(clippy::cast_precision_loss, reason = "scroll margin pixels fit in f32")]
    pub(crate) fn redisplay_point_visibility(&mut self, window: Value, text_height: u32) -> Result<bool> {
        let w = self.window(window)?;
        if w.mini || !w.live() || text_height == 0 { return Ok(false); }
        let (buffer, start_marker, forced) = (w.buffer, w.start, w.force_start);
        self.window_mut(window)?.force_start = false;
        self.mirror_shown(buffer)?;
        if self.shown_text(buffer).is_err() { return Ok(false); }
        let old_point = self.window_point_value(window)?.as_integer()?;
        let old_start = self.marker_position_value(start_marker)?.integer_value().unwrap_or(1);
        let (start_byte, point_byte) = (self.byte_at(buffer, old_start)?, self.byte_at(buffer, old_point)?);
        let never_centre = self.buffer_known(buffer, Known::ScrollConservatively)?.integer_value().unwrap_or(0) > 100;
        let margin_rows = self.scroll_margin_rows(window, text_height)?;
        let margin_px = (margin_rows * i64::from(self.window_state.line.max(1))) as f32;
        let Some(vis) = self.window_just_visible(window, start_byte, point_byte, text_height, margin_px, forced, never_centre)? else {
            return Ok(false);
        };
        let (new_start, new_point) = (self.pos_at(buffer, vis.start)?, self.pos_at(buffer, vis.point)?);
        let moved = new_start.integer_value() != Some(old_start);
        if moved {
            self.set_marker_object(start_marker, new_start, buffer)?;
            self.window_mut(window)?.end_valid = false;
        }
        if vis.clear_vscroll { self.set_window_vscroll_px(window, 0)?; }
        if new_point.integer_value() != Some(old_point) { self.set_window_point_position(window, new_point)?; }
        Ok(moved)
    }

    /// The character positions `window`, showing the current buffer, spans
    /// with a `text_height`-pixel text area: from its start through the end
    /// of its last displayed row, counting the rows layout paints from
    /// -vscroll. Over a host's layout the rows are screen lines, as the
    /// display iterator continues and truncates them; where it refuses the
    /// text, logical lines, which never show less. None when it shows no
    /// text.
    pub(crate) fn displayed_range(&mut self, window: Value, text_height: u32) -> Result<Option<(usize, usize)>> {
        self.mirror_shown(self.buffer_cell())?;
        let w = self.window(window)?;
        let (rows, start) = (self.window_rows(text_height.saturating_add(w.vscroll_px)).1, w.start);
        let start = self.marker_position_value(start)?.integer_value().unwrap_or(1).max(1) as usize;
        let painted = if self.display_state.hosted { self.window_layout(window)? } else { None };
        let Ok(b) = self.shown_text(self.buffer_cell()) else {
            return Ok(None);
        };
        let accessible = b.accessible();
        let from = b.byte_of_char(CharOffset(start - 1))?.0.clamp(accessible.start.0, accessible.end.0);
        let hosted = if painted.is_none() && self.display_state.hosted { self.rows_end(window, from, rows)? } else { None };
        let Ok(b) = self.shown_text(self.buffer_cell()) else {
            return Ok(None);
        };
        let accessible = b.accessible();
        let start = b.char_of_byte(ByteOffset(from))?.0 + 1;
        let end = match (painted, hosted) {
            (Some(laid), _) => b.char_of_byte(ByteOffset(laid.end.min(accessible.end.0)))?.0 + 1,
            (None, Some(end)) => b.char_of_byte(ByteOffset(end.min(accessible.end.0)))?.0 + 1,
            (None, None) => b.char_of_byte(ByteOffset(rows_end(b, from, rows, accessible.end.0)))?.0 + 1,
        };
        Ok((start < end).then_some((start, end)))
    }

    /// O(1) reuse-path check: POINT_BYTE is on a fully visible row of WINDOW
    /// from START_BYTE when there is no vertical scroll or scroll margin.
    pub(crate) fn point_on_visible_rows(&mut self, window: Value, start_byte: usize, point_byte: usize) -> Result<bool> {
        let w = self.window(window)?;
        if w.vscroll_px != 0 { return Ok(false); }
        let buffer = w.buffer;
        if self.buffer_known(buffer, Known::ScrollMargin)?.integer_value().is_some_and(|m| m > 0) {
            return Ok(false);
        }
        Ok(point_byte >= start_byte && self.window_layout(window)?.is_some_and(|laid| point_byte < laid.visible_end))
    }

    /// GNU `Frecenter`: place point on TARGET row (from top when >= 0, from
    /// bottom when < 0, middle when None) of the selected window, respecting
    /// `scroll-margin`, via `window_centre`.
    pub(crate) fn recenter_window(&mut self, target: Option<i64>, redraw: bool) -> std::result::Result<(), crate::prim::Fault> {
        let window = self.selected_window_value().map_err(crate::prim::Fault::Error)?;
        let buffer = self.window(window).map_err(crate::prim::Fault::Error)?.buffer;
        if buffer != self.buffer_cell() {
            return Err(crate::prim::Fault::Error("\u{2018}recenter\u{2019}ing a window that does not display current-buffer".into()));
        }
        if redraw {
            let opt = self.buffer_known(buffer, Known::RecenterRedisplay).map_err(crate::prim::Fault::Error)?;
            if opt != Value::NIL && opt != self.known_symbol(Known::Tty) {
                crate::window::Windows::new(self).redraw_display()?;
            }
        }
        self.recenter_window_in(window, buffer, target).map_err(crate::prim::Fault::Error)
    }

    #[expect(clippy::cast_precision_loss, reason = "scroll margin pixels fit in f32")]
    fn recenter_window_in(&mut self, window: Value, buffer: Value, target: Option<i64>) -> Result<()> {
        self.mirror_shown(buffer)?;
        let body_px = self.window_text_body_height(window)?;
        let line_h = self.window_state.line.max(1);
        let margin_rows = self.scroll_margin_rows(window, body_px)?;
        let point_byte = { let b = self.shown_text(buffer)?; let r = b.accessible(); b.point.0.clamp(r.start.0, r.end.0) };
        if let Some(byte) = self.window_centre(window, point_byte, target, body_px, (margin_rows * i64::from(line_h)) as f32)? {
            let pos = self.pos_at(buffer, byte)?;
            self.set_window_start(window, pos, true)?;
            self.set_window_vscroll_px(window, 0)?;
        }
        Ok(())
    }

    /// GNU `scroll_command` (`scroll-up`/`scroll-down`): scroll the selected
    /// window by N lines (or N screen-fulls less `next-screen-context-lines`
    /// when WHOLE) via `window_start_for_rows` / `window_centre` / `window_just_visible`.
    pub(crate) fn scroll_window(&mut self, whole: bool, n: i64) -> std::result::Result<(), crate::prim::Fault> {
        let window = self.selected_window_value().map_err(crate::prim::Fault::Error)?;
        let buffer = self.window(window).map_err(crate::prim::Fault::Error)?.buffer;
        let follow = crate::window::Windows::new(self).old_point_is_point(window)?;
        let saved = self.replace_buffer_cell(buffer);
        let res = self.scroll_window_in(window, buffer, whole, n);
        self.set_buffer_cell(saved);
        if let Some(sig) = res.map_err(crate::prim::Fault::Error)? {
            return Err(crate::prim::Fault::Signal(self.known_symbol(sig), Value::NIL));
        }
        if follow { crate::window::Windows::new(self).old_point_to_point(window)?; }
        Ok(())
    }

    fn scroll_window_in(&mut self, window: Value, buffer: Value, whole: bool, n: i64) -> Result<Option<Known>> {
        self.mirror_shown(buffer)?;
        let body_px = self.window_text_body_height(window)?;
        let body_rows = i64::from(body_px / self.window_state.line.max(1)).max(1);
        let context = self.buffer_known(buffer, Known::NextScreenContextLines)?.integer_value().unwrap_or(2).max(0);
        let margin = self.scroll_margin_rows(window, body_px)?;
        let preserve = self.buffer_known(buffer, Known::ScrollPreserveScreenPosition)?;
        let (start_marker, vscroll) = { let w = self.window(window)?; (w.start, w.vscroll_px) };
        let start_char = self.marker_position_value(start_marker)?.integer_value().unwrap_or(1);
        let point_char = self.window_point_value(window)?.as_integer()?;
        let (begv, zv) = { let r = self.shown_text(buffer)?.accessible(); (r.start.0, r.end.0) };
        let (mut start_byte, point_byte) = (self.byte_at(buffer, start_char)?, self.byte_at(buffer, point_char)?);
        let saved_pos = (preserve != Value::NIL).then(|| self.scroll_preserve_pos(window, buffer, start_byte, point_byte, body_px)).transpose()?;
        let visible = (point_byte == start_byte && vscroll == 0)
            || self.point_on_visible_rows(window, start_byte, point_byte)?
            || (point_byte >= start_byte && self.window_just_visible(window, start_byte, point_byte, body_px, 0.0, false, true)?.is_some_and(|v| !v.clear_vscroll));
        if !visible && let Some(b) = self.window_centre(window, point_byte, None, body_px, 0.0)? { start_byte = b; }
        let step = if whole { n * (body_rows - context).max(1) } else { n };
        if step < 0 && start_byte <= begv { return Ok(Some(Known::BeginningOfBuffer)); }
        let (new_start, moved) = if step < 0 {
            self.rows_vertical_motion(window, start_byte, step, None)?.ok_or("no layout host")?
        } else {
            (self.window_start_for_rows(window, start_byte, step)?.ok_or("no layout host")?, step)
        };
        if new_start >= zv { return Ok(Some(Known::EndOfBuffer)); }
        let new_start_pos = self.pos_at(buffer, new_start)?;
        self.set_window_start(window, new_start_pos, false)?;
        self.set_window_vscroll_px(window, 0)?;
        let new_point = self.scroll_place_point(window, (start_byte, new_start, point_byte), (step, (-moved).max(0), whole, body_rows, margin), (preserve, saved_pos))?;
        if new_point != point_byte {
            let pos = self.pos_at(buffer, new_point)?;
            self.set_window_point_position(window, pos)?;
        }
        Ok(None)
    }

    fn scroll_place_point(
        &mut self, window: Value, (old_start, new_start, point_byte): (usize, usize, usize),
        (step, moved_up, whole, body_rows, margin): (i64, i64, bool, i64, i64),
        (preserve, saved_pos): (Value, Option<(i64, f32)>),
    ) -> Result<usize> {
        if let Some((vpos, gx)) = saved_pos && margin == 0 && (whole || preserve != Value::TRUE) {
            return self.scroll_to_preserved(window, new_start, vpos, gx, body_rows, 0);
        }
        if step > 0 {
            let top = if margin > 0 { self.window_start_for_rows(window, new_start, margin)?.unwrap_or(new_start) } else { new_start };
            if top <= point_byte { return Ok(point_byte); }
            if let Some((vpos, gx)) = saved_pos { return self.scroll_to_preserved(window, new_start, vpos, gx, body_rows, margin); }
            return Ok(top);
        }
        if step < 0 {
            let last_idx = (body_rows - margin - 1).max(0);
            let (base, delta) = if moved_up <= last_idx { (old_start, last_idx - moved_up) } else { (new_start, last_idx) };
            let (last, moved, next) = self.rows_vertical_motion_next(window, base, delta, None)?.ok_or("no layout host")?;
            if moved < delta || point_byte < last || next.is_none_or(|end| point_byte < end) { return Ok(point_byte); }
            if let Some((vpos, gx)) = saved_pos { return self.scroll_to_preserved(window, new_start, vpos, gx, body_rows, margin); }
            return Ok(last);
        }
        Ok(point_byte)
    }

    fn scroll_to_preserved(&mut self, window: Value, new_start: usize, vpos: i64, gx: f32, body_rows: i64, margin: i64) -> Result<usize> {
        let row = vpos.clamp(margin, (body_rows - margin - 1).max(margin));
        Ok(self.rows_vertical_motion(window, new_start, row, Some(gx))?.map_or(new_start, |(pos, _)| pos))
    }

    #[expect(clippy::cast_possible_truncation, reason = "screen x pixels fit in i64")]
    fn scroll_preserve_pos(&mut self, window: Value, buffer: Value, start: usize, point: usize, body_px: u32) -> Result<(i64, f32)> {
        let last_slot = self.known_slot(Known::LastCommand);
        let last = self.variable_value(last_slot).unwrap_or(Value::NIL);
        let prop = self.known_symbol(Known::ScrollCommand);
        let chained = self.symbol_plist(last).is_ok_and(|p| self.plist_lookup(p, prop) != Value::NIL);
        let slot = self.slot("romacs--scroll-preserve");
        if chained && let Some(Object::Vector(v)) = self.object_if(self.var(slot))
            && let [a, b] = v.as_slice()
            && let (Some(v), Some(x)) = (a.integer_value(), b.integer_value())
            && v > 0
        {
            return Ok((v, x as f32));
        }
        let (vpos, gx) = if let Some(p) = self.scroll_visible_place(window, buffer, start, point, body_px)? {
            (i64::try_from(p.vpos).unwrap_or(0), p.text_x)
        } else {
            let b = self.shown_text(buffer)?;
            let begv = b.accessible().start.0;
            let v = if point >= start { newlines(b, start, point, usize::MAX) as i64 } else { 0 };
            let col = point.saturating_sub(line_start(b, begv, point)) as f32 * self.window_state.column.max(1) as f32;
            (v, col)
        };
        let pair = self.allocate_object(Object::Vector(vec![Value::integer(vpos)?, Value::integer(gx.round() as i64)?]));
        self.set_var(slot, pair);
        Ok((vpos, gx))
    }

    pub(crate) fn scroll_visible_place(&mut self, window: Value, buffer: Value, start: usize, point: usize, body_px: u32) -> Result<Option<romacs_layout_input::PlacedPos>> {
        if !self.has_layout_host() || point < start { return Ok(None); }
        let vscroll = self.window(window)?.vscroll_px;
        let opts = crate::layout_view::QueryOpts { body_height: Some(crate::layout_view::px_f32(body_px)), vscroll_px: Some(vscroll), point_byte: Some(point), width: None };
        let q = romacs_layout_input::Query::Visible { start, pos: Some(point) };
        if self.is_plain_for_query(window, buffer)? {
            return Ok(match self.query_plain(window, buffer, opts, q)? { Some(romacs_layout_input::Reply::Visible(p)) => p, _ => None });
        }
        let screen_rows = self.rows_held(window, body_px.saturating_add(vscroll))?.saturating_add(2);
        let (_, to, shown) = self.shown_span_around(window, buffer, start, point, 0, screen_rows)?;
        if point >= shown.range.end && to < self.shown_text(buffer)?.accessible().end.0 { return Ok(None); }
        let sq = romacs_layout_input::Query::Visible { start: shown.display_byte(start), pos: Some(shown.point_byte) };
        Ok(match self.query_shown(window, buffer, &shown, crate::layout_view::QueryOpts { point_byte: Some(shown.point_byte), ..opts }, sq)? {
            Some(romacs_layout_input::Reply::Visible(p)) => p,
            _ => None,
        })
    }

    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "window text area height is non-negative pixels")]
    pub(crate) fn window_text_body_height(&mut self, window: Value) -> Result<u32> {
        if let Some(h) = self.window_text_area_height(window)? { return Ok(h.max(0.0).round() as u32); }
        let px = crate::window::Windows::new(self).text_area_pixels(window, false, true).map_err(crate::forwarded::fault_text)?;
        Ok(u32::try_from(px.max(0)).unwrap_or(0))
    }

    /// GNU `Fmove_to_window_line`: move point to visual row TARGET of the
    /// selected window (from bottom when negative, middle when None); returns
    /// the visual row reached.
    pub(crate) fn move_to_window_line(&mut self, target: Option<i64>) -> Result<i64> {
        let window = self.selected_window_value()?;
        let buffer = self.window(window)?.buffer;
        if buffer != self.buffer_cell() { return Err("move-to-window-line called from unrelated buffer".into()); }
        self.mirror_shown(buffer)?;
        let body_px = self.window_text_body_height(window)?;
        let (start_marker, vscroll) = { let w = self.window(window)?; (w.start, w.vscroll_px) };
        let start_char = self.marker_position_value(start_marker)?.integer_value().unwrap_or(1);
        let (begv_pos, zv_pos, point_byte) = {
            let b = self.shown_text(buffer)?;
            let r = b.accessible();
            (b.char_of_byte(r.start)?.0 as i64 + 1, b.char_of_byte(r.end)?.0 as i64 + 1, b.point.0.clamp(r.start.0, r.end.0))
        };
        let start_byte = if start_char < begv_pos || start_char > zv_pos {
            let centered = self.window_centre(window, point_byte, None, body_px, 0.0)?.ok_or("no layout host")?;
            let pos = self.pos_at(buffer, centered)?;
            self.set_window_start(window, pos, false)?;
            centered
        } else {
            self.byte_at(buffer, start_char)?
        };
        let mut line = match target {
            Some(n) if n >= 0 => n,
            _ => {
                let displayed = self.displayed_window_lines(window, start_byte, body_px)?;
                match target { None => displayed / 2, Some(n) => n + displayed }
            }
        };
        if vscroll != 0 { line += 1; }
        let (byte, moved) = self.rows_vertical_motion(window, start_byte, line, None)?.ok_or("no layout host")?;
        let pos = self.pos_at(buffer, byte)?;
        self.set_window_point_position(window, pos)?;
        Ok(moved)
    }

    fn displayed_window_lines(&mut self, window: Value, start: usize, body_px: u32) -> Result<i64> {
        let (unit, height) = (i64::from(self.window_state.line.max(1)), i64::from(body_px));
        let rows = height / unit;
        let moved = self.rows_vertical_motion(window, start, rows, None)?.ok_or("no layout host")?.1;
        if moved >= rows { return Ok(rows); }
        let bottom = (moved + 1) * unit;
        Ok(match bottom.cmp(&height) {
            std::cmp::Ordering::Less => moved + (height - bottom + unit - 1) / unit,
            std::cmp::Ordering::Equal => moved + 1,
            std::cmp::Ordering::Greater => moved,
        })
    }

    /// WINDOW's vertical scroll to PX pixels, outside band building.
    pub(crate) fn set_window_vscroll_px(&mut self, window: Value, px: u32) -> Result<()> {
        if self.window(window)?.vscroll_px != px {
            self.window_mut(window)?.vscroll_px = px;
            self.display_state.version += 1;
        }
        Ok(())
    }

    fn set_window_point_position(&mut self, window: Value, position: Value) -> Result<()> {
        if window == self.selected_window_value()? {
            self.set_buffer_point_for_window(window, position)
        } else {
            let (marker, buffer) = (self.window(window)?.point, self.window(window)?.buffer);
            self.set_marker_object(marker, position, buffer).map(drop)
        }
    }
}

/// `hscroll-step' as hscroll_window_tree reads it: a non-negative float is
/// a fraction of the text area, a non-negative fixnum columns, anything
/// else 0.
#[derive(Clone, Copy)]
enum Step { Columns(i64), Fraction(f64) }

impl Step {
    fn of(integer: Option<i64>, float: Option<f64>) -> Self {
        match (integer, float) {
            (Some(n), _) => Step::Columns(n.clamp(0, i64::from(i32::MAX))),
            (_, Some(f)) if f >= 0.0 => Step::Fraction(f),
            _ => Step::Columns(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::rows_end;
    use crate::coordinates::ByteOffset;

    /// The byte after the ROWS-th newline from FROM, or ZV, one byte at a time.
    fn by_bytes(text: &str, from: usize, rows: usize, zv: usize) -> usize {
        let Some(last) = rows.checked_sub(1) else { return from };
        text.as_bytes()[from..zv].iter().enumerate().filter(|(_, c)| **c == b'\n').nth(last).map_or(zv, |(i, _)| from + i + 1)
    }

    #[test]
    fn rows_end_finds_the_rows_th_newline_or_zv() {
        let text = "ab\ncd\n\nefg\nhi";
        let zv = text.len();
        for (from, rows, end, want) in [
            (0, 0, zv, 0),   // no rows: the start
            (3, 0, zv, 3),
            (0, 1, zv, 3),   // one line
            (0, 4, zv, 11),  // four lines, the fourth ending in a newline
            (0, 5, zv, zv),  // more rows than lines, the last without a newline: ZV
            (0, 9, zv, zv),
            (6, 2, zv, 11),  // from a newline: the empty line counts
            (zv, 3, zv, zv), // from ZV
            (0, 4, 8, 8),    // ZV before the rows end
        ] {
            let body = crate::text::Text::new(text.as_bytes()).unwrap();
            assert_eq!(rows_end(&body, from, rows, end), want, "from {from} rows {rows} zv {end}");
            assert_eq!(rows_end(&body, from, rows, end), by_bytes(text, from, rows, end));
        }
        let long: String = (0..5000).map(|i| if i % 7 == 6 { '\n' } else { 'x' }).collect();
        let body = crate::text::Text::new(long.as_bytes()).unwrap();
        for rows in [0, 1, 300, 714, 715, 2000] {
            assert_eq!(rows_end(&body, 11, rows, long.len()), by_bytes(&long, 11, rows, long.len()), "rows {rows}");
        }
        // Multibyte text just edited, narrowed and not.
        let mut text: String = (0..9000).map(|i| if i % 11 == 10 { '\n' } else if i % 5 == 0 { '\u{e9}' } else { 'y' }).collect();
        let mut body = crate::text::Text::new(text.as_bytes()).unwrap();
        for typed in ["typed\n", "more\nof it\n", "end"] {
            let end = text.len();
            body.set_view(ByteOffset(0)..ByteOffset(end), ByteOffset(end));
            assert!(body.append_utf8(typed));
            text.push_str(typed);
            for (from, zv) in [(0, text.len()), (text.len() / 2 - 1, text.len()), (end, text.len()), (13, end)] {
                let (from, zv) = (text.floor_char_boundary(from), text.floor_char_boundary(zv));
                for rows in [1, 2, 40, 410, 411, 820, 3000] {
                    assert_eq!(rows_end(&body, from, rows, zv), by_bytes(&text, from, rows, zv), "from {from} rows {rows} zv {zv}");
                }
            }
        }
    }
}

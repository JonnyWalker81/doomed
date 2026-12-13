//! Lisp's row questions answered by pure layout queries (`LayoutHost::query`;
//! ledger/divergences VM2-VMOTION1): plain buffers borrow `&TextBody` directly
//! via `BufferView` with zero snapshot or text copying; buffers with display
//! specs, invisibility, overlays, or face properties fall back to `ShownText`.
use crate::coordinates::{ByteOffset, CharOffset};
use crate::display::ShownText;
use crate::known::Known;
use crate::layout_view::{QueryOpts, px_f32};
use crate::text::Newlines;
use crate::{Result, Value, Vm};
use romacs_layout_input::{Goal, LineWrap, MotionRows, Query, Reply, Visibility};

/// The rows a motion goes between quit polls, at most.
const MOTION_STEP: i64 = 1024;
const ZERO_VSCROLL: QueryOpts = QueryOpts { width: None, body_height: None, vscroll_px: Some(0), point_byte: None };

impl Vm {
    /// GNU's vertical-motion over paint's rows, stepping in [`MOTION_STEP`]
    /// chunks with quit polls. None with no layout host.
    pub(crate) fn rows_vertical_motion(&mut self, window: Value, pt: usize, lines: i64, goal_x: Option<f32>) -> Result<Option<(usize, i64)>> {
        Ok(self.rows_vertical_motion_next(window, pt, lines, goal_x)?.map(|(p, m, _)| (p, m)))
    }

    pub(crate) fn rows_vertical_motion_next(&mut self, window: Value, pt: usize, lines: i64, goal_x: Option<f32>) -> Result<Option<(usize, i64, Option<usize>)>> {
        if !self.has_layout_host() { return Ok(None); }
        self.with_window_buffer(window, |vm, buffer| vm.vertical_motion_in(window, buffer, pt, lines, goal_x, false))
    }

    fn vertical_motion_in(&mut self, window: Value, buffer: Value, pt: usize, lines: i64, goal_x: Option<f32>, from_row: bool) -> Result<Option<(usize, i64, Option<usize>)>> {
        if self.is_plain_for_query(window, buffer)? {
            return self.plain_vertical_motion(window, buffer, pt, lines, goal_x, from_row);
        }
        self.shown_vertical_motion(window, buffer, pt, lines, goal_x, from_row)
    }

    fn plain_vertical_motion(&mut self, window: Value, buffer: Value, pt: usize, lines: i64, goal_x: Option<f32>, from_row: bool) -> Result<Option<(usize, i64, Option<usize>)>> {
        let (begv, start) = self.motion_bounds(window, buffer)?;
        let (mut at, moved, next) = if !from_row && self.window_line_wrap(window, buffer)? == LineWrap::Truncate {
            let b = self.shown_text(buffer)?;
            let (zv, line) = (b.accessible().end.0, crate::window::line_start(b, begv, pt));
            let anchor = if line < start && start <= pt { start } else { line };
            let (p, m) = if lines == 0 { (anchor, 0) } else { self.line_motion(buffer, if lines > 0 { anchor } else { pt }, lines)? };
            let next = (lines >= 0).then(|| self.shown_text(buffer).ok().and_then(|b| b.newline_after(p, zv).map(|nl| nl + 1))).flatten();
            (p, m, next)
        } else {
            let (mut at, mut moved) = (pt, 0i64);
            let mut next;
            loop {
                let step = (lines - moved).clamp(-MOTION_STEP, MOTION_STEP);
                let q = Query::Rows { from: at, n: step, anchor: (moved == 0).then_some(start), row_start: from_row || moved != 0 };
                let Some(Reply::Rows(r)) = self.query_plain(window, buffer, ZERO_VSCROLL, q)? else { return Ok(None) };
                (at, moved, next) = (r.pos, moved + r.moved, r.next);
                if moved == lines || r.moved != step || r.moved == 0 { break; }
                self.native_poll_text()?;
            }
            (at, moved, next)
        };
        if let Some(gx) = goal_x {
            let Some(Reply::PositionAt(byte)) = self.query_plain(window, buffer, ZERO_VSCROLL, Query::PositionAt { row_start: at, goal: Goal::Text(gx) })? else { return Ok(None) };
            at = byte;
        }
        Ok(Some((at, moved, next)))
    }

    fn shown_vertical_motion(&mut self, window: Value, buffer: Value, pt: usize, lines: i64, goal_x: Option<f32>, from_row: bool) -> Result<Option<(usize, i64, Option<usize>)>> {
        let (begv, start) = self.motion_bounds(window, buffer)?;
        if !from_row {
            let line = self.visible_line_start(window, buffer, pt)?;
            let anchor = if line < start && start <= pt { start } else { line };
            let (fast_at, fast_moved) = if lines == 0 { (anchor, 0) } else { self.line_motion(buffer, if lines > 0 { anchor } else { pt }, lines)? };
            if self.rows_are_lines(window, buffer, fast_at.min(anchor)..fast_at.max(pt))? {
                let zv = self.shown_text(buffer)?.accessible().end.0;
                let next = (lines >= 0).then(|| self.shown_text(buffer).ok().and_then(|b| b.newline_after(fast_at, zv).map(|nl| nl + 1))).flatten();
                let at = match goal_x { Some(gx) => match self.shown_row_goal(window, buffer, fast_at, gx)? { Some(b) => b, None => return Ok(None) }, None => fast_at };
                return Ok(Some((at, fast_moved, next)));
            }
        }
        let (mut at, mut moved) = (pt, 0i64);
        let (mut shows, mut next);
        loop {
            let step = (lines - moved).clamp(-MOTION_STEP, MOTION_STEP);
            let Some(((reached, first), taken, next_row, more)) = self.shown_motion_step(window, buffer, at, step, from_row || moved != 0, begv, start)? else { return Ok(None) };
            (at, moved, shows, next) = (reached, moved + taken, first, next_row);
            if !more || taken == 0 || moved == lines { break; }
            self.native_poll_text()?;
        }
        if let Some(gx) = goal_x {
            let Some(byte) = self.shown_row_goal(window, buffer, shows, gx)? else { return Ok(None) };
            at = byte;
        }
        Ok(Some((at, moved, next)))
    }

    #[expect(clippy::too_many_arguments, reason = "internal step helper for ShownText motion fallback")]
    fn shown_motion_step(&mut self, window: Value, buffer: Value, pt: usize, lines: i64, row_start: bool, begv: usize, win_start: usize) -> Result<Option<((usize, usize), i64, Option<usize>, bool)>> {
        let zv = self.shown_text(buffer)?.accessible().end.0;
        let line = if row_start { pt } else { self.visible_line_start(window, buffer, pt)? };
        let anchor = if !row_start && line < win_start && win_start <= pt { win_start } else { line };
        let mut span = usize::try_from(lines.unsigned_abs()).unwrap_or(usize::MAX).saturating_add(usize::from(lines >= 0));
        loop {
            let (from, to) = {
                let b = self.shown_text(buffer)?;
                if lines >= 0 {
                    let found = b.newlines_after(pt, zv, span);
                    (anchor, found.last.filter(|_| found.count == span).map_or(zv, |nl| nl + 1))
                } else {
                    let found = b.newlines_before(line, begv, span.saturating_add(1));
                    let from = if found.count <= span { begv } else { found.last.map_or(begv, |n| n + 1) };
                    (from, b.newline_after(pt, zv).map_or(zv, |nl| nl + 1))
                }
            };
            let from = if lines < 0 { self.visible_line_start(window, buffer, from)? } else { from };
            let to = self.visible_line_end(window, buffer, to, zv)?;
            let shown = self.window_text_kept(window, 0, Some(from..to), true, Some(pt))?;
            let q = Query::Rows { from: shown.point_byte, n: lines, anchor: None, row_start };
            let Some(Reply::Rows(r)) = self.query_shown(window, buffer, &shown, ZERO_VSCROLL, q)? else { return Ok(None) };
            let hit_edge = if lines >= 0 { to >= zv } else { from <= begv };
            if hit_edge || (r.moved == lines && (lines < 0 || r.pos < shown.text.utf8.len())) {
                let b = self.shown_text(buffer)?;
                let first = if lines < 0 && from <= begv && r.pos == 0 && shown.buffer_byte(0) >= zv { (zv, zv) }
                    else { (shown_row_start(&shown, b, from, r.pos), shown.buffer_byte(r.pos)) };
                let next_row = r.next.map(|o| if o < shown.text.utf8.len() { shown_row_start(&shown, b, from, o) } else { to });
                return Ok(Some((first, r.moved, next_row, !hit_edge && r.moved == lines)));
            }
            self.native_poll_text()?;
            span = span.saturating_mul(2);
        }
    }

    pub(crate) fn visible_line_end(&mut self, window: Value, buffer: Value, mut to: usize, zv: usize) -> Result<usize> {
        while to < zv && to > 0 && self.hides_newline(window, buffer, to - 1)? {
            to = self.shown_text(buffer)?.newline_after(to, zv).map_or(zv, |nl| nl + 1);
            self.native_poll_text()?;
        }
        Ok(to)
    }

    /// The byte GOAL_X is at in the row of WINDOW starting at FROM. A row
    /// that continues a line is published from the line's start, so that
    /// the layout counts its wrap prefix.
    fn shown_row_goal(&mut self, window: Value, buffer: Value, from: usize, goal_x: f32) -> Result<Option<usize>> {
        let zv = self.shown_text(buffer)?.accessible().end.0;
        let to = self.shown_text(buffer)?.newline_after(from, zv).map_or(zv, |nl| nl + 1);
        let to = self.visible_line_end(window, buffer, to, zv)?;
        let line = self.visible_line_start(window, buffer, from)?.min(from);
        let shown = self.window_text_kept(window, 0, Some(line..to), true, None)?;
        let row_start = shown.display_byte(from);
        let Some(Reply::PositionAt(byte)) = self.query_shown(window, buffer, &shown, ZERO_VSCROLL, Query::PositionAt { row_start, goal: Goal::Text(goal_x) })? else { return Ok(None) };
        Ok(Some(shown.buffer_byte(byte)))
    }

    fn motion_bounds(&mut self, window: Value, buffer: Value) -> Result<(usize, usize)> {
        let start = self.window(window)?.start;
        let start_pos = if self.marker(start)?.buffer != buffer { 1 }
            else { usize::try_from(self.marker_position_value(start)?.integer_value().unwrap_or(1)).unwrap_or(1).max(1) };
        let b = self.shown_text(buffer)?;
        Ok((b.accessible().start.0, b.byte_of_char(CharOffset(start_pos - 1))?.0))
    }

    /// RUN with WINDOW showing BUFFER (wset_buffer) for a question.
    pub(crate) fn showing<T>(&mut self, window: Value, buffer: Value, run: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let own = self.window(window)?.buffer;
        if own == buffer { return run(self); }
        self.window_mut(window)?.buffer = buffer;
        let out = run(self);
        self.window_mut(window)?.buffer = own;
        out
    }

    fn with_window_buffer<T>(&mut self, window: Value, run: impl FnOnce(&mut Self, Value) -> Result<T>) -> Result<T> {
        let buffer = self.window(window)?.buffer;
        let saved = self.replace_buffer_cell(buffer);
        let out = run(self, buffer);
        self.set_buffer_cell(saved);
        out
    }

    /// Where ROWS rows of WINDOW's buffer from byte START end, or ZV.
    pub(crate) fn rows_end(&mut self, window: Value, start: usize, rows: usize) -> Result<Option<usize>> {
        if !self.has_layout_host() { return Ok(None); }
        let n = i64::try_from(rows).unwrap_or(i64::MAX);
        self.with_window_buffer(window, |vm, buffer| Ok(vm.vertical_motion_in(window, buffer, start, n, None, true)?.map(|(pos, _, _)| pos)))
    }

    /// `window-end` with UPDATE over paint's rows: first byte at or below BODY pixels, or ZV.
    pub(crate) fn rows_window_end(&mut self, window: Value, top: usize, body: u32) -> Result<Option<usize>> {
        if !self.has_layout_host() { return Ok(None); }
        self.with_window_buffer(window, |vm, buffer| {
            let zv = vm.shown_text(buffer)?.accessible().end.0;
            let limit = px_f32(body);
            let opts = QueryOpts { body_height: Some(limit), ..ZERO_VSCROLL };
            if vm.is_plain_for_query(window, buffer)? {
                let q = Query::RowsBetween { from: top, to: zv, y_limit: Some(limit) };
                return Ok(match vm.query_plain(window, buffer, opts, q)? { Some(Reply::RowsBetween(s)) => Some(s.end), _ => None });
            }
            let mut lines = vm.rows_held(window, body)?.saturating_add(1);
            loop {
                let to = { let b = vm.shown_text(buffer)?; let f = b.newlines_after(top, zv, lines); f.last.filter(|_| f.count == lines).map_or(zv, |nl| nl + 1) };
                let shown = vm.window_text_kept(window, 0, Some(top..to), true, None)?;
                let q = Query::RowsBetween { from: 0, to: shown.text.utf8.len(), y_limit: Some(limit) };
                let Some(Reply::RowsBetween(span)) = vm.query_shown(window, buffer, &shown, opts, q)? else { return Ok(None) };
                if to >= zv || span.height >= limit {
                    return Ok(Some(if span.end >= shown.text.utf8.len() && to >= zv { zv } else { shown_row_start(&shown, vm.shown_text(buffer)?, top, span.end) }));
                }
                vm.native_poll_text()?;
                lines = lines.saturating_mul(2);
            }
        })
    }

    pub(crate) fn rows_held(&mut self, window: Value, body: u32) -> Result<usize> {
        let faces = self.window_faces(window)?;
        Ok(usize::try_from(body / self.row_floor_of(&faces).max(1)).unwrap_or(usize::MAX))
    }

    /// Pure `start_for_rows`: window start `n` screen rows below (`n > 0`) or
    /// above (`n < 0`) byte `from`. None without a layout host.
    pub(crate) fn window_start_for_rows(&mut self, window: Value, from: usize, n: i64) -> Result<Option<usize>> {
        if !self.has_layout_host() { return Ok(None); }
        self.with_window_buffer(window, |vm, buffer| {
            if vm.is_plain_for_query(window, buffer)? {
                return Ok(match vm.query_plain(window, buffer, ZERO_VSCROLL, Query::StartForRows { from, n })? {
                    Some(Reply::Start(b)) => Some(b),
                    _ => None,
                });
            }
            Ok(vm.shown_vertical_motion(window, buffer, from, n, None, false)?.map(|(b, _, _)| b))
        })
    }
    /// Pure `centre`: window start putting `pos` on visual `row` (or middle
    /// when `None`), respecting `margin` px. None when keeping start or unhosted.
    pub(crate) fn window_centre(&mut self, window: Value, pos: usize, row: Option<i64>, body: u32, margin: f32) -> Result<Option<usize>> {
        if !self.has_layout_host() { return Ok(None); }
        self.with_window_buffer(window, |vm, buffer| {
            let opts = QueryOpts { body_height: Some(px_f32(body)), ..ZERO_VSCROLL };
            if vm.is_plain_for_query(window, buffer)? {
                return Ok(match vm.query_plain(window, buffer, opts, Query::Centre { pos, row, margin })? {
                    Some(Reply::Centre(opt)) => opt,
                    _ => None,
                });
            }
            vm.shown_centre(window, buffer, pos, row, body, margin)
        })
    }

    /// Pure `just_visible` (point visibility rule) for `window` with text area
    /// `body` px tall. None without a layout host.
    #[expect(clippy::too_many_arguments, reason = "forwards Query::JustVisible fields")]
    pub(crate) fn window_just_visible(
        &mut self, window: Value, start: usize, pos: usize, body: u32,
        margin: f32, force_start: bool, never_centre: bool,
    ) -> Result<Option<Visibility>> {
        if !self.has_layout_host() { return Ok(None); }
        self.with_window_buffer(window, |vm, buffer| {
            let vscroll = vm.window(window)?.vscroll_px;
            let opts = QueryOpts { body_height: Some(px_f32(body)), vscroll_px: Some(vscroll), point_byte: Some(pos), width: None };
            if vm.is_plain_for_query(window, buffer)? {
                let q = Query::JustVisible { start, pos, margin, force_start, never_centre };
                return Ok(match vm.query_plain(window, buffer, opts, q)? {
                    Some(Reply::JustVisible(v)) => Some(v),
                    _ => None,
                });
            }
            vm.shown_just_visible(window, buffer, start, pos, body, vscroll, margin, force_start, never_centre)
        })
    }

    pub(crate) fn shown_span_around(
        &mut self, window: Value, buffer: Value, anchor: usize, pos: usize, up_need: usize, down_need: usize,
    ) -> Result<(usize, usize, ShownText)> {
        let (begv, zv) = { let r = self.shown_text(buffer)?.accessible(); (r.start.0, r.end.0) };
        let (mut up, mut down) = (up_need, down_need);
        loop {
            let (from, to) = {
                let b = self.shown_text(buffer)?;
                let from = if up == 0 {
                    if anchor == pos { crate::window::line_start(b, begv, anchor) } else { anchor }
                } else {
                    let line = crate::window::line_start(b, begv, anchor);
                    let f = b.newlines_before(line, begv, up.saturating_add(1));
                    if f.count <= up { begv } else { f.last.map_or(begv, |n| n + 1) }
                };
                let to = if down == 0 { b.newline_after(anchor, zv).map_or(zv, |nl| nl + 1) } else {
                    let f = b.newlines_after(anchor, zv, down);
                    f.last.filter(|_| f.count == down).map_or(zv, |nl| nl + 1)
                };
                (from, to)
            };
            let from = if up > 0 || anchor == pos { self.visible_line_start(window, buffer, from)? } else { from };
            let to = self.visible_line_end(window, buffer, to, zv)?;
            let shown = self.window_text_kept(window, 0, Some(from..to), true, Some(pos))?;
            let anchor_off = shown.display_byte(anchor);
            let up_vis = shown.text.utf8[..anchor_off].bytes().filter(|&b| b == b'\n').count();
            let down_vis = shown.text.utf8[anchor_off..].bytes().filter(|&b| b == b'\n').count();
            let need_up = from > begv && up_need > 0 && up_vis < up_need;
            let need_down = to < zv && down_need > 0 && down_vis < down_need;
            if !need_up && !need_down { return Ok((from, to, shown)); }
            if need_up { up = up.saturating_mul(2); }
            if need_down { down = down.saturating_mul(2); }
            self.native_poll_text()?;
        }
    }

    fn shown_centre(&mut self, window: Value, buffer: Value, pos: usize, row: Option<i64>, body: u32, margin: f32) -> Result<Option<usize>> {
        let up_need = match row { Some(k) if k >= 0 => usize::try_from(k).unwrap_or(0) + 2, _ => self.rows_held(window, body)? + 2 };
        let down_need = match row { Some(k) if k < 0 => usize::try_from(k.saturating_neg()).unwrap_or(0) + 2, _ => 0 };
        let (from, _, shown) = self.shown_span_around(window, buffer, pos, pos, up_need, down_need)?;
        let opts = QueryOpts { body_height: Some(px_f32(body)), ..ZERO_VSCROLL };
        let Some(Reply::Centre(opt)) = self.query_shown(window, buffer, &shown, opts, Query::Centre { pos: shown.point_byte, row, margin })? else { return Ok(None) };
        let b = self.shown_text(buffer)?;
        Ok(opt.map(|off| shown_row_start(&shown, b, from, off)))
    }

    #[expect(clippy::too_many_arguments, reason = "ShownText fallback for window_just_visible")]
    fn shown_just_visible(
        &mut self, window: Value, buffer: Value, start: usize, pos: usize,
        body: u32, vscroll: u32, margin: f32, force_start: bool, never_centre: bool,
    ) -> Result<Option<Visibility>> {
        let (begv, zv) = { let r = self.shown_text(buffer)?.accessible(); (r.start.0, r.end.0) };
        let body_rows = self.rows_held(window, body)?.saturating_add(2);
        let screen_rows = self.rows_held(window, body.saturating_add(vscroll))?.saturating_add(2);
        let margin_rows = if margin > 0.0 { self.rows_held(window, margin.ceil() as u32)?.saturating_add(2) } else { 0 };
        if !force_start && pos < start {
            return self.shown_just_visible_up(window, buffer, start, pos, body, body_rows, margin, margin_rows, never_centre);
        }
        let base_opts = QueryOpts { body_height: Some(px_f32(body)), vscroll_px: Some(0), point_byte: None, width: None };
        let up_need = if margin > 0.0 && start > begv { margin_rows } else { 0 };
        let (from, to, shown) = self.shown_span_around(window, buffer, start, pos, up_need, screen_rows)?;
        let start_off = shown.display_byte(start);
        let in_span = pos >= shown.range.start && (pos < shown.range.end || to >= zv);
        let q_pos = if in_span { shown.point_byte } else { shown.text.utf8.len() };
        let opts = QueryOpts { vscroll_px: Some(vscroll), point_byte: in_span.then_some(shown.point_byte), ..base_opts };
        let q = Query::JustVisible { start: start_off, pos: q_pos, margin, force_start, never_centre };
        let Some(Reply::JustVisible(vis)) = self.query_shown(window, buffer, &shown, opts, q)? else { return Ok(None) };
        if force_start && vis.start == start_off {
            let pt = if vis.point == q_pos && in_span { pos } else { shown_row_start(&shown, self.shown_text(buffer)?, from, vis.point) };
            return Ok(Some(Visibility { start, point: pt, clear_vscroll: false }));
        }
        if in_span {
            let start = if vis.clear_vscroll { shown_row_start(&shown, self.shown_text(buffer)?, from, vis.start) } else { start };
            return Ok(Some(Visibility { start, point: pos, clear_vscroll: vis.clear_vscroll }));
        }
        let (from2, to2, shown2) = if never_centre { self.shown_span_around(window, buffer, pos, pos, body_rows, 0)? }
            else { self.shown_span_around(window, buffer, start, pos, 0, screen_rows.saturating_add(body_rows))? };
        if !never_centre && !(pos >= shown2.range.start && (pos < shown2.range.end || to2 >= zv)) {
            let new_start = self.shown_centre(window, buffer, pos, None, body, 0.0)?.unwrap_or(pos);
            return Ok(Some(Visibility { start: new_start, point: pos, clear_vscroll: true }));
        }
        let opts2 = QueryOpts { vscroll_px: Some(if never_centre { 0 } else { vscroll }), point_byte: Some(shown2.point_byte), ..base_opts };
        let q2 = Query::JustVisible { start: if never_centre { 0 } else { shown2.start_byte() }, pos: shown2.point_byte, margin, force_start: false, never_centre };
        let Some(Reply::JustVisible(v2)) = self.query_shown(window, buffer, &shown2, opts2, q2)? else { return Ok(None) };
        Ok(Some(Visibility { start: shown_row_start(&shown2, self.shown_text(buffer)?, from2, v2.start), point: pos, clear_vscroll: true }))
    }

    #[expect(clippy::too_many_arguments, reason = "ShownText upward-jump helper for shown_just_visible")]
    fn shown_just_visible_up(
        &mut self, window: Value, buffer: Value, start: usize, pos: usize,
        body: u32, body_rows: usize, margin: f32, margin_rows: usize, never_centre: bool,
    ) -> Result<Option<Visibility>> {
        let zv = self.shown_text(buffer)?.accessible().end.0;
        let (up, down) = if never_centre { (margin_rows, 0) } else { (body_rows, body_rows) };
        let (from, to, shown) = self.shown_span_around(window, buffer, pos, pos, up, down)?;
        let opts = QueryOpts { body_height: Some(px_f32(body)), vscroll_px: Some(0), point_byte: Some(shown.point_byte), width: None };
        let start_off = shown.display_byte(start);
        let q = if !never_centre && start > to && to < zv { Query::Centre { pos: shown.point_byte, row: None, margin: 0.0 } }
            else if never_centre || start_off <= shown.point_byte { Query::Centre { pos: shown.point_byte, row: Some(0), margin } }
            else { Query::JustVisible { start: start_off, pos: shown.point_byte, margin, force_start: false, never_centre: false } };
        let off = match self.query_shown(window, buffer, &shown, opts, q)? {
            Some(Reply::Centre(Some(o))) => o,
            Some(Reply::JustVisible(v)) => v.start,
            _ => return Ok(None),
        };
        Ok(Some(Visibility { start: shown_row_start(&shown, self.shown_text(buffer)?, from, off), point: pos, clear_vscroll: true }))
    }

    /// Motion by LINES buffer lines from byte PT of BUFFER's accessible text.
    pub(crate) fn line_motion(&self, buffer: Value, pt: usize, lines: i64) -> Result<(usize, i64)> {
        // Only the newlines it crosses are read, never a count to ZV.
        let b = self.shown_text(buffer)?;
        let (begv, zv) = (b.accessible().start.0, b.accessible().end.0);
        let pt = pt.clamp(begv, zv);
        if lines > 0 {
            let wanted = crate::text::newline_count(lines);
            let found = b.newlines_after(pt, zv, wanted);
            return Ok(found.last.filter(|_| found.count == wanted).map_or((zv, found.lines()), |nl| (nl + 1, lines)));
        }
        let wanted = crate::text::newline_count(lines).saturating_add(1);
        let found = b.newlines_before(pt, begv, wanted);
        Ok(found.last.filter(|_| found.count == wanted).map_or((begv, -found.lines()), |nl| (nl + 1, lines)))
    }

    /// LINES buffer lines from byte PT of BUFFER as `line-move' counts
    /// them: with HIDE, a newline WINDOW hides ends no line
    /// (`line-move-ignore-invisible'). Where it stopped, a line start
    /// unless it ran out of lines going down, and the lines moved.
    pub(crate) fn visible_line_motion(&mut self, window: Value, buffer: Value, pt: usize, lines: i64, hide: bool) -> Result<(usize, i64)> {
        let (at, moved) = self.line_motion(buffer, pt, lines)?;
        let invisible = self.known_symbol(Known::Invisible);
        if !hide || self.char_property_absent(buffer, invisible, pt.min(at).saturating_sub(1)..pt.max(at)) { return Ok((at, moved)); }
        let (begv, zv) = { let r = self.shown_text(buffer)?.accessible(); (r.start.0, r.end.0) };
        let (mut at, mut moved) = (pt, 0);
        while moved != lines {
            if lines > 0 {
                let Some(next) = self.next_visible_line(window, buffer, at, zv)? else { at = zv; break };
                (at, moved) = (next, moved + 1);
            } else {
                at = self.visible_line_start(window, buffer, at)?;
                if at <= begv { break; }
                (at, moved) = (self.visible_line_start(window, buffer, at - 1)?, moved - 1);
            }
            self.native_poll_text()?;
        }
        Ok((at, moved))
    }

    /// The start of the line after the first newline past AT that WINDOW
    /// shows; none when every newline to ZV is hidden.
    fn next_visible_line(&mut self, window: Value, buffer: Value, mut at: usize, zv: usize) -> Result<Option<usize>> {
        while let Some(newline) = self.shown_text(buffer)?.newline_after(at, zv) {
            if !self.hides_newline(window, buffer, newline)? { return Ok(Some(newline + 1)); }
            at = newline + 1;
            self.native_poll_text()?;
        }
        Ok(None)
    }

    pub(crate) fn visible_line_start(&mut self, window: Value, buffer: Value, at: usize) -> Result<usize> {
        let line_start = |vm: &Self, at: usize| -> Result<(usize, usize)> {
            let b = vm.shown_text(buffer)?;
            let begv = b.accessible().start.0;
            Ok((begv, crate::window::line_start(b, begv, at)))
        };
        let (begv, mut start) = line_start(self, at)?;
        while start > begv && self.hides_newline(window, buffer, start - 1)? {
            let run = self.hidden_run_start(buffer, start - 1)?;
            start = line_start(self, run)?.1;
            self.native_poll_text()?;
        }
        Ok(start)
    }

    fn hides_newline(&mut self, window: Value, buffer: Value, at: usize) -> Result<bool> {
        let invisible = self.known_symbol(Known::Invisible);
        if self.char_property_absent(buffer, invisible, at..at + 1) { return Ok(false); }
        let property = self.char_property_at_byte(buffer, at, invisible, Some(window))?.0;
        Ok(crate::prim::Leaf::new(self).invisible_kind(property).map_err(crate::watchers::fault_text)? != 0)
    }

    fn hidden_run_start(&mut self, buffer: Value, at: usize) -> Result<usize> {
        let (after, begv) = {
            let b = self.shown_text(buffer)?;
            let pos = |byte: usize| Value::integer(i64::try_from(b.char_of_byte(ByteOffset(byte))?.0).unwrap_or(i64::MAX).saturating_add(1));
            (pos(at + 1)?, pos(b.accessible().start.0)?)
        };
        let invisible = self.known_symbol(Known::Invisible);
        let found = self.previous_single_char_property_change_values(after, invisible, buffer, begv).map_err(crate::watchers::fault_text)?;
        let found = usize::try_from(found.integer_value().unwrap_or(1).saturating_sub(1)).unwrap_or(0);
        Ok(self.shown_text(buffer)?.byte_of_char(CharOffset(found))?.0)
    }

    fn rows_are_lines(&mut self, window: Value, buffer: Value, at: std::ops::Range<usize>) -> Result<bool> {
        if self.window_line_wrap(window, buffer)? != LineWrap::Truncate || self.window(window)?.display_table != Value::NIL { return Ok(false); }
        for k in [Known::SelectiveDisplay, Known::BufferDisplayTable, Known::StandardDisplayTable] {
            if !matches!(self.buffer_known(buffer, k)?, Value::NIL | Value::UNBOUND) { return Ok(false); }
        }
        let around = {
            let b = self.shown_text(buffer)?;
            let r = b.accessible();
            let high = b.char_end_at(at.end);
            b.char_start_before(at.start).max(r.start.0)..high.min(r.end.0)
        };
        if self.line_prefix_variable(buffer) { return Ok(false); }
        let mut keys: Vec<Value> = [Known::Display, Known::Invisible, Known::BeforeString, Known::AfterString].into_iter().map(|k| self.known_symbol(k)).collect();
        keys.extend(self.prefix_symbols());
        Ok(keys.into_iter().all(|key| self.char_property_absent(buffer, key, around.clone())))
    }

    /// GNU's line-pixel-height: height of the row holding point in WINDOW.
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a row is whole pixels tall")]
    pub(crate) fn rows_line_height(&mut self, window: Value) -> Result<Option<u32>> {
        Ok(self.row_at_point(window)?.map(|r| r.height.round() as u32))
    }

    /// The row holding point in WINDOW's buffer as paint lays it out, from
    /// point's visible line start, or from the window's start where that
    /// lies in the line before point. None with no layout host.
    fn row_at_point(&mut self, window: Value) -> Result<Option<MotionRows>> {
        if !self.has_layout_host() { return Ok(None); }
        self.with_window_buffer(window, |vm, buffer| {
            let Ok(pt) = vm.shown_text(buffer).map(|b| b.point.0) else { return Ok(None) };
            let start = vm.motion_bounds(window, buffer)?.1;
            let reply = if vm.is_plain_for_query(window, buffer)? {
                vm.query_plain(window, buffer, ZERO_VSCROLL, Query::Rows { from: pt, n: 0, anchor: Some(start), row_start: false })?
            } else {
                let line = vm.visible_line_start(window, buffer, pt)?;
                let from = if line < start && start <= pt { start } else { line };
                let zv = vm.shown_text(buffer)?.accessible().end.0;
                let to = vm.shown_text(buffer)?.newline_after(pt, zv).map_or(zv, |nl| nl + 1);
                let to = vm.visible_line_end(window, buffer, to, zv)?;
                let shown = vm.window_text_kept(window, 0, Some(from..to), true, Some(pt))?;
                vm.query_shown(window, buffer, &shown, ZERO_VSCROLL, Query::Rows { from: shown.point_byte, n: 0, anchor: None, row_start: false })?
            };
            Ok(match reply { Some(Reply::Rows(r)) => Some(r), _ => None })
        })
    }
}

/// Map display byte AT in SHOWN back to its buffer row start.
pub(crate) fn shown_row_start(shown: &ShownText, b: &crate::text::Text, from: usize, at: usize) -> usize {
    let bytes = shown.text.utf8.as_bytes();
    let own = |newline: usize| !shown.has_segments() || b.newline_at(newline);
    match at.checked_sub(1).filter(|&i| bytes.get(i) == Some(&b'\n')).map(|i| shown.buffer_byte(i)) {
        Some(newline) if own(newline) => newline + 1,
        None if at == 0 => from,
        _ => shown.buffer_byte(at),
    }
}

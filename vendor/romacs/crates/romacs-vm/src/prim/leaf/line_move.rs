//! `simple.el`'s `line-move` (C-n and C-p) over paint's rows:
//! by screen rows to a goal x under `line-move-visual`, else by buffer
//! lines to a goal column; a row taller than the window steps vscroll.
//! The goal lives in `temporary-goal-column`, in GNU's shapes, as
//! packages read and set it.
use super::{Fault, Leaf, Value};
use crate::known::Known;

/// Where `line-move-finish` puts point on its line: a column
/// (`most-positive-fixnum` for a line's end), or a row's x in canonical
/// columns, as `vertical-motion` reads it.
#[derive(Clone, Copy)]
enum Place { Column(i64), Row(f64) }

/// The variables one `line-move` reads, once.
#[expect(clippy::struct_excessive_bools, reason = "one flag per option `line-move` reads")]
struct Options {
    visual: bool,
    goal_column: Option<f64>,
    temporary: Value,
    track_eol: bool,
    hide_invisible: bool,
    last: Value,
    this: Value,
    vscroll: bool,
    interactive: bool,
}

impl Leaf<'_> {
    /// `line-move` ARG lines in the selected window, TRY-VSCROLL as
    /// `next-line` passes it, without its signal: true when it moved ARG
    /// lines or stepped through a tall row by vscroll.
    pub(crate) fn line_move(&mut self, arg: i64, try_vscroll: bool) -> std::result::Result<bool, Fault> {
        let buffer = self.current_buffer_value()?;
        self.vm.mirror_shown(buffer).map_err(Fault::Error)?;
        let o = self.line_move_options()?;
        let window = self.vm.selected_window_value().map_err(Fault::Error)?;
        if o.interactive && o.vscroll && try_vscroll && matches!(arg, 1 | -1) && self.vscroll_step(window, arg)? { return Ok(true); }
        self.vm.set_window_vscroll_px(window, 0).map_err(Fault::Error)?;
        let hscrolled = self.vm.window(window).map_err(Fault::Error)?.hscroll > 0;
        if o.visual && o.goal_column.is_none() && !hscrolled && o.interactive { self.visual_lines(window, &o, arg) }
        else { self.logical_lines(window, &o, arg) }
    }

    fn line_move_options(&mut self) -> std::result::Result<Options, Fault> {
        let mut get = |k| self.known_value(k).map(|v| v.unwrap_or(Value::NIL));
        let on = |v: Value| v != Value::NIL;
        let (visual, goal, temporary, track_eol, hide) = (get(Known::LineMoveVisual)?, get(Known::GoalColumn)?,
            get(Known::TemporaryGoalColumn)?, get(Known::TrackEol)?, get(Known::LineMoveIgnoreInvisible)?);
        let (last, this, auto, defining, executing, batch) = (get(Known::LastCommand)?, get(Known::ThisCommand)?,
            get(Known::AutoWindowVscroll)?, get(Known::DefiningKbdMacro)?, get(Known::ExecutingKbdMacro)?, get(Known::Noninteractive)?);
        Ok(Options {
            visual: on(visual), goal_column: self.number(goal), temporary, track_eol: on(track_eol), hide_invisible: on(hide),
            last, this, vscroll: on(auto) && !on(defining) && !on(executing), interactive: !on(batch),
        })
    }

    #[expect(clippy::cast_precision_loss, reason = "a column is far below 2^52")]
    fn number(&self, v: Value) -> Option<f64> {
        v.integer_value().map(|n| n as f64).or_else(|| self.float_value(v).ok())
    }

    /// GNU's `line-move-visual`: ARG screen rows to the goal x a run of
    /// line motion keeps, point's painted x when the run starts.
    fn visual_lines(&mut self, window: Value, o: &Options, arg: i64) -> std::result::Result<bool, Fault> {
        let lines = [Known::NextLine, Known::PreviousLine].map(|k| self.known_symbol(k));
        let cols = match self.pair(o.temporary) {
            Some((cols, _)) if lines.contains(&o.last) || o.last == o.this => cols,
            _ => {
                let cols = self.point_columns(window)?;
                let goal = self.cons(cols, Value::integer(0).map_err(Fault::Error)?);
                self.assign_unwatched(Known::TemporaryGoalColumn, goal)?;
                cols
            }
        };
        let motion = self.cons(cols, Value::integer(arg).map_err(Fault::Error)?);
        let moved = self.vertical_motion(motion, Value::NIL, Value::NIL)?.integer_value().unwrap_or(0);
        if arg < 0 { self.enter_tall_row(window)?; }
        Ok(if arg >= 0 { moved >= arg } else { moved <= arg })
    }

    /// Point's x on its row as paint draws it, in canonical columns (GNU:
    /// `posn-at-point` less the line numbers, over `frame-char-width`);
    /// with no layout host, its column.
    #[expect(clippy::cast_precision_loss, reason = "a column and its width are far below 2^24")]
    fn point_columns(&mut self, window: Value) -> std::result::Result<Value, Fault> {
        let (buffer, point) = (self.current_buffer_value()?, self.point()?);
        let byte = self.byte_of(buffer, point)?;
        let column = self.windows().text_area(window, "line-move")?.column.max(1) as f32;
        let place = self.vm.showing(window, buffer, |vm| vm.point_place(window, byte)).map_err(|e| self.rows_fault(e))?;
        let cols = match place {
            Some(p) => f64::from(if p.truncated_right { p.line_x } else { p.x - p.gutter } / column),
            None => self.native_current_column()?.integer_value().unwrap_or(0) as f64,
        };
        Ok(self.float(cols))
    }

    /// GNU's `line-move-1` and `line-move-finish`: ARG buffer lines to the
    /// goal column, in the goal's field.
    #[expect(clippy::cast_possible_truncation, reason = "a goal column clamped at 0 is a column")]
    fn logical_lines(&mut self, window: Value, o: &Options, arg: i64) -> std::result::Result<bool, Fault> {
        let mut goal = o.temporary;
        if let Some((col, hscroll)) = self.pair(goal) {
            goal = self.float(self.number(col).unwrap_or(0.0) + self.number(hscroll).unwrap_or(0.0));
        }
        let lines = [Known::NextLine, Known::PreviousLine].map(|k| self.known_symbol(k));
        let (buffer, opoint) = (self.current_buffer_value()?, self.point()?);
        let byte = self.byte_of(buffer, opoint)?;
        let ends = self.known_value(Known::MostPositiveFixnum)?.unwrap_or(Value::NIL);
        if !lines.contains(&o.last) {
            let (eol, bol) = self.line_edges(buffer, byte)?;
            goal = if o.track_eol && eol && (!bol || o.last == self.known_symbol(Known::MoveEndOfLine)) { ends }
                else { self.native_current_column()? };
        }
        self.assign_unwatched(Known::TemporaryGoalColumn, goal)?;
        let (at, moved) = self.vm.visible_line_motion(window, buffer, byte, arg, o.hide_invisible).map_err(|e| self.rows_fault(e))?;
        self.goto_char_position(self.position_of(buffer, at)?)?;
        if moved != arg {
            if arg > 0 {
                let end = self.line_field_position(Value::NIL, true)?.integer_value().unwrap_or(opoint);
                self.goto_char_position(end)?;
            }
            return Ok(false);
        }
        let column = o.goal_column.or_else(|| self.number(goal)).unwrap_or(0.0);
        let to_eol = o.goal_column.is_none() && goal == ends;
        let rows = o.visual && o.interactive && self.vm.window_options_wrap(window, buffer).map_err(Fault::Error)? != romacs_layout_input::LineWrap::Truncate;
        let place = if to_eol { Place::Column(Value::MAX_FIXNUM) } else if rows { Place::Row(column) } else { Place::Column(column.max(0.0) as i64) };
        self.line_move_finish((buffer, opoint, arg > 0), place, o.hide_invisible)?;
        Ok(true)
    }

    /// GNU's `line-move-finish` from OPOINT (moving FORWARD or back) in
    /// BUFFER: point to PLACE on its line and kept in OPOINT's field, then
    /// all again from there while that left the line, as a replacement
    /// or a field may: its start is `line-beginning-position`, its end
    /// past newlines that are hidden. Past that end, point first goes
    /// back a character, else to the end.
    fn line_move_finish(&mut self, (buffer, opoint, forward): (Value, i64, bool), place: Place, ignore: bool) -> std::result::Result<(), Fault> {
        loop {
            self.native_poll()?;
            let old = self.point()?;
            let start = self.line_field_position(Value::NIL, false)?.integer_value().unwrap_or(old);
            let end = self.shown_line_end(old)?;
            match place {
                Place::Column(goal) => self.line_move_to_column(goal, ignore)?,
                Place::Row(column) => {
                    let (column, zero) = (self.float(column), Value::integer(0).map_err(Fault::Error)?);
                    let motion = self.cons(column, zero);
                    self.vertical_motion(motion, Value::NIL, Value::NIL)?;
                }
            }
            let mut new = if forward { self.point()?.max(old) } else { self.point()? };
            if new > end { new = if (forward && start < new - 1) || (!forward && new - 1 <= end) { new - 1 } else { end }; }
            self.goto_char_position(new)?;
            self.keep_field(buffer, opoint)?;
            let at = self.point()?;
            if start <= at && at <= end { return Ok(()); }
        }
    }

    /// `line-move-finish`'s LINE-END for the line at FROM: its first
    /// newline that is not hidden (`invisible-p`), else the accessible
    /// end; fields aside.
    fn shown_line_end(&mut self, from: i64) -> std::result::Result<i64, Fault> {
        let zv = self.buffer_shape()?.zv;
        let mut at = self.newline_from(from)?;
        while at < zv && self.invisible_at(at)? != 0 {
            self.native_poll()?;
            let past = self.hidden_change(at, zv)?;
            at = self.newline_from(past)?;
        }
        Ok(at)
    }

    /// The position of the first newline at or after AT, else of the
    /// accessible end.
    fn newline_from(&mut self, at: i64) -> std::result::Result<i64, Fault> {
        use crate::text::Newlines as _;
        let buffer = self.current_buffer_value()?;
        let byte = self.byte_of(buffer, at)?;
        let b = self.vm.shown_text(buffer).map_err(Fault::Error)?;
        let end = b.accessible().end.0;
        let newline = b.body().next_newline(byte, end).unwrap_or(end);
        self.position_of(buffer, newline)
    }

    /// simple.el `line-move-to-column`: point to column GOAL of its line
    /// (for 0, its start in its field). Where that leaves it after hidden text
    /// and IGNORE (`line-move-ignore-invisible`) is on, hidden text after
    /// it is passed when that reaches a later column, toward GOAL again;
    /// else point goes back before the hidden text, as far as the line's
    /// start.
    fn line_move_to_column(&mut self, mut goal: i64, ignore: bool) -> std::result::Result<(), Fault> {
        loop {
            self.native_poll()?;
            if goal == 0 { self.beginning_of_line()?; } else { self.scan_to_column(usize::try_from(goal).unwrap_or(0))?; }
            let (normal, start) = (self.point()?, self.line_start()?);
            if !ignore || normal == start || self.invisible_at(normal - 1)? == 0 { return Ok(()); }
            let column = self.column_number()?;
            let zv = self.buffer_shape()?.zv;
            let past = self.hidden_change(normal, zv)?;
            self.goto_char_position(past)?;
            let reached = self.column_number()?;
            if reached > column { goal = self.next_goal(goal, reached - column)?; continue; }
            let before = self.hidden_change(normal, start)?;
            return self.goto_char_position(before);
        }
    }

    /// GOAL + MORE, the column `line-move-to-column` tries next; past a
    /// fixnum (GOAL `most-positive-fixnum` under `track-eol`), the
    /// argument `move-to-column` refuses.
    fn next_goal(&mut self, goal: i64, more: i64) -> std::result::Result<i64, Fault> {
        match goal.checked_add(more).filter(|&n| n <= Value::MAX_FIXNUM) {
            Some(next) => Ok(next),
            None => Err(Fault::Wrong("wholenump", self.bigint(num_bigint::BigInt::from(goal) + more))),
        }
    }

    /// From AT toward LIMIT (either way), the first position where hidden
    /// text stops: forward, one not hidden; back, one not after hidden.
    /// It steps over the runs that decide `invisible` and the overlays'
    /// ends, each step polled.
    fn hidden_change(&mut self, mut at: i64, limit: i64) -> std::result::Result<i64, Fault> {
        let (keys, buffer) = (self.shown_keys(Known::Invisible)?, self.vm.buffer_cell());
        let forward = limit > at;
        while at != limit && self.invisible_at(if forward { at } else { at - 1 })? != 0 {
            self.native_poll()?;
            let next = if forward { self.vm.next_keys_change(buffer, (at, limit), &keys) }
                else { self.vm.previous_keys_change(buffer, (at, limit), &keys) };
            at = next.map_err(Fault::Error)?;
        }
        Ok(at)
    }

    /// The position of point's line's start, newlines alone deciding.
    fn line_start(&mut self) -> std::result::Result<i64, Fault> {
        Ok(self.line_boundary_position(Value::NIL, false)?.integer_value().unwrap_or(0))
    }
    /// `beginning-of-line`: point to its line's start in its field.
    fn beginning_of_line(&mut self) -> std::result::Result<(), Fault> {
        let at = self.line_field_position(Value::NIL, false)?.integer_value().unwrap_or(0);
        self.goto_char_position(at)
    }
    /// Point's `current-column`.
    fn column_number(&mut self) -> std::result::Result<i64, Fault> {
        Ok(self.native_current_column()?.integer_value().unwrap_or(0))
    }

    /// Whether byte AT of BUFFER is at a line's end and at its start.
    fn line_edges(&self, buffer: Value, at: usize) -> std::result::Result<(bool, bool), Fault> {
        let b = self.vm.shown_text(buffer).map_err(Fault::Error)?;
        let r = b.accessible();
        let eol = at >= r.end.0 || b.newline_at(at);
        let bol = at <= r.start.0 || b.newline_at(at - 1);
        Ok((eol, bol))
    }

    /// Point pulled back into OPOINT's field when its `field` differs,
    /// as `line-move-finish` does (`constrain-to-field`, which
    /// `inhibit-field-text-motion` turns off).
    fn keep_field(&mut self, buffer: Value, opoint: i64) -> std::result::Result<(), Fault> {
        let (field, new) = (self.known_symbol(Known::Field), self.point()?);
        let (a, b) = (self.byte_of(buffer, opoint)?, self.byte_of(buffer, new)?);
        let span = a.min(b)..a.max(b).saturating_add(1);
        if self.vm.char_property_absent(buffer, field, span) { return Ok(()); }
        let at = |cx: &Self, byte| cx.vm.char_property_at_byte(buffer, byte, field, None).map(|p| p.0).map_err(Fault::Error);
        if at(self, a)? == at(self, b)? { return Ok(()); }
        let capture = self.known_symbol(Known::InhibitLineMoveFieldCapture);
        let (new, old) = (Value::integer(new).map_err(Fault::Error)?, Value::integer(opoint).map_err(Fault::Error)?);
        let kept = self.constrain_to_field(new, old, Value::TRUE, Value::TRUE, capture)?;
        self.goto_char_position(kept.integer_value().unwrap_or(opoint))
    }

    /// GNU's `line-move-partial`: a single-line move over a row taller
    /// than WINDOW's text area scrolls it by one row height instead,
    /// down while its bottom is hidden (first bringing it to the top), up
    /// while more than a row of it is scrolled away. True when it did.
    #[expect(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "pixel heights, the hidden part positive")]
    fn vscroll_step(&mut self, window: Value, arg: i64) -> std::result::Result<bool, Fault> {
        let (buffer, vscroll, step) = { let w = self.vm.window(window).map_err(Fault::Error)?; (w.buffer, w.vscroll_px, self.vm.min_row_height()) };
        if buffer != self.current_buffer_value()? { return Ok(false); }
        if arg < 0 {
            if vscroll <= step { return Ok(false); }
            self.vm.set_window_vscroll_px(window, vscroll - step).map_err(Fault::Error)?;
            return Ok(true);
        }
        let body = self.vm.window_text_body_height(window).map_err(Fault::Error)?;
        if self.vm.rows_line_height(window).map_err(|e| self.rows_fault(e))?.is_none_or(|h| h <= body) { return Ok(false); }
        let (begv, zv) = self.accessible_positions(buffer)?;
        let start = self.window_start_position(window)?.clamp(begv, zv);
        let point = self.point()?;
        let (start, point) = (self.byte_of(buffer, start)?, self.byte_of(buffer, point)?);
        let Some(p) = self.vm.scroll_visible_place(window, buffer, start, point, body).map_err(|e| self.rows_fault(e))? else { return Ok(false) };
        let hidden = p.row_y + p.row_height - body as f32;
        if hidden <= 0.0 { return Ok(false); }
        if p.vpos > 0 {
            self.start_at_point_row(window)?;
        } else {
            self.vm.set_window_vscroll_px(window, vscroll + step.min(hidden.ceil() as u32)).map_err(Fault::Error)?;
        }
        Ok(true)
    }

    /// Moved up above WINDOW's start onto a row taller than its text area:
    /// that row starts the window, scrolled to show its last row height.
    fn enter_tall_row(&mut self, window: Value) -> std::result::Result<(), Fault> {
        let buffer = self.current_buffer_value()?;
        if self.vm.window(window).map_err(Fault::Error)?.buffer != buffer { return Ok(()); }
        if self.point()? >= self.window_start_position(window)? { return Ok(()); }
        let body = self.vm.window_text_body_height(window).map_err(Fault::Error)?;
        let Some(height) = self.vm.rows_line_height(window).map_err(|e| self.rows_fault(e))?.filter(|&h| h > body) else { return Ok(()) };
        self.start_at_point_row(window)?;
        let step = self.vm.min_row_height();
        self.vm.set_window_vscroll_px(window, height.saturating_sub(step)).map_err(Fault::Error)
    }

    /// WINDOW's start to the row holding point, with no vscroll, as
    /// redisplay may still move it.
    fn start_at_point_row(&mut self, window: Value) -> std::result::Result<(), Fault> {
        let here = self.point()?;
        self.vertical_motion(Value::integer(0).map_err(Fault::Error)?, Value::NIL, Value::NIL)?;
        let row = Value::integer(self.point()?).map_err(Fault::Error)?;
        self.goto_char_position(here)?;
        self.vm.set_window_start(window, row, true).map_err(Fault::Error)?;
        self.vm.set_window_vscroll_px(window, 0).map_err(Fault::Error)
    }

    fn window_start_position(&mut self, window: Value) -> std::result::Result<i64, Fault> {
        let start = self.vm.window(window).map_err(Fault::Error)?.start;
        Ok(self.vm.marker_position_value(start).map_err(Fault::Error)?.integer_value().unwrap_or(1))
    }
}

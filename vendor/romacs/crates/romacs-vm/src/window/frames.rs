//! Frame and terminal queries/mutators on the `Windows` surface.
use super::{Out, Windows, internal};
use crate::{Value, data::Object, prim::Fault};

impl Windows<'_> {
    /// frame.c:4358/4376: VM2 reports backend `LINE_HEIGHT` / `COLUMN_WIDTH`,
    /// even though `frame-live-p` returns t (ledger/divergences VM2-WIN5).
    pub(crate) fn frame_char_size(&mut self, frame: Value, horizontal: bool) -> Out {
        self.any_frame(frame)?;
        let unit = if horizontal { self.vm.window_state.column } else { self.vm.window_state.line };
        Self::int(i64::from(unit))
    }

    /// frame.c:4531/4538: FRAME's right (SIDE 0) or bottom divider width.
    pub(crate) fn frame_divider_width(&mut self, frame: Value, side: usize) -> Out {
        self.any_frame(frame)?;
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        Self::int(i64::from(self.vm.frame(frame).map_err(internal)?.dividers[side]))
    }

    /// frame.c:4524: the top-level frame's internal border. A child frame's
    /// windows are placed inside its border already (VM2-CHILD-FRAME).
    pub(crate) fn frame_internal_border_width(&mut self, frame: Value) -> Out {
        self.any_frame(frame)?;
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        Self::int(i64::from(if self.is_child_frame(frame)? { 0 } else { self.vm.frame(frame).map_err(internal)?.border }))
    }

    /// The pixels from FRAME's edge to where its windows' pixels count from:
    /// its internal border.
    pub(super) fn frame_border(&mut self, frame: Value) -> std::result::Result<i64, Fault> {
        Ok(self.frame_internal_border_width(frame)?.integer_value().unwrap_or(0))
    }

    /// `gui_set_right_divider_width` / `gui_set_bottom_divider_width`
    /// (frame.c:5862).
    pub(crate) fn set_frame_divider(&mut self, frame: Value, side: usize, width: u32) -> std::result::Result<(), Fault> {
        let frame = self.decode_live_frame(frame)?;
        let f = self.vm.frame_mut(frame).map_err(internal)?;
        if f.dividers[side] == width { return Ok(()); }
        f.dividers[side] = width;
        self.vm.frame_changed(frame).map_err(internal)
    }

    /// `x_set_internal_border_width` (xfns.c:1997) on the top-level frame.
    pub(crate) fn set_frame_internal_border(&mut self, frame: Value, border: u32) -> std::result::Result<(), Fault> {
        let frame = self.decode_live_frame(frame)?;
        if self.is_child_frame(frame)? { return Ok(()); }
        let old = std::mem::replace(&mut self.vm.frame_mut(frame).map_err(internal)?.border, border);
        if old == border { return Ok(()); }
        // A border its windows cannot fit inside is refused, the old one and
        // a grown mini-window's lines kept.
        let mini_lines = self.vm.top_geometry(frame).map_err(internal)?.mini_lines;
        self.vm.frame_changed(frame).or_else(|error| {
            self.vm.frame_mut(frame).map_err(internal)?.border = old;
            self.vm.top_geometry_mut(frame).map_err(internal)?.mini_lines = mini_lines;
            self.vm.frame_changed(frame).map_err(internal)?;
            Err(internal(error))
        })
    }

    /// `decode_live_frame`: the selected frame for nil, else FRAME if live.
    pub(crate) fn decode_live_frame(&mut self, frame: Value) -> std::result::Result<Value, Fault> {
        self.live_frame(frame)?;
        Ok(if frame == Value::NIL { self.frame() } else { frame })
    }

    /// GNU frame.c:2103 `select-frame` through `do_switch_frame`.
    pub(crate) fn select_frame(&mut self, frame: Value, norecord: Value) -> Out {
        if self.frame_live_p(frame) == Value::NIL {
            return Err(Fault::Wrong("frame-live-p", frame));
        }
        if frame != self.frame() {
            self.vm.select_frame_value(frame, norecord == Value::NIL).map_err(internal)?;
            self.vm.display_state.version += 1;
        }
        Ok(frame)
    }

    /// Child FRAME, just hidden, keeps no selection (frame.c `delete_frame`'s
    /// handoff; GNU's for a text terminal's child frame): one on it or a
    /// descendant passes to its nearest shown ancestor, else its top-level
    /// frame. An idle selection then leaves the minibuffer window if the
    /// frame hosting it is now hidden, FRAME or a descendant of it
    /// (`leave_hidden_minibuffer`).
    pub(crate) fn leave_hidden_frame(&mut self, frame: Value) -> std::result::Result<(), Fault> {
        let hides = |vm: &crate::Vm, f: Value| f == frame || vm.frame_ancestors(f).contains(&frame);
        let root = self.vm.top_frame(frame);
        let host = self.vm.minibuffer_host(root).is_some_and(|h| hides(self.vm, h));
        if hides(self.vm, self.vm.frame_value_peek()) {
            let target = self.vm.frame_ancestors(frame).into_iter().find(|&a| self.vm.frame_shown(a));
            let target = target.unwrap_or_else(|| self.vm.top_frame(frame));
            self.vm.select_frame_value(target, false).map_err(internal)?;
            self.vm.display_state.invalidate();
            return self.leave_hidden_minibuffer(root);
        }
        if host { self.leave_hidden_minibuffer(root) } else { Ok(()) }
    }

    /// With no minibuffer active, the selection leaves top-level frame
    /// ROOT's minibuffer window while the child frame hosting it is hidden,
    /// for ROOT's most recently used window. Inside a minibuffer it stays:
    /// `minibuffer-exit-hook` still sees it, and the read's unwind
    /// reselects its caller (lisp/vm/minibuf.el).
    fn leave_hidden_minibuffer(&mut self, root: Value) -> std::result::Result<(), Fault> {
        let f = self.vm.frame(root).map_err(internal)?;
        let (mini, windows) = (f.minibuffer, f.root);
        let hidden = self.vm.minibuffer_host(root).is_some_and(|host| !self.vm.frame_shown(host));
        if !hidden || self.vm.selected_window_peek() != mini || self.minibuf_level() > 0 { return Ok(()); }
        let mut leaves = vec![];
        self.vm.window_leaves(windows, &mut leaves).map_err(internal)?;
        let Some(window) = leaves.into_iter().max_by_key(|&w| self.vm.window(w).map_or(0, |w| w.use_time)) else { return Ok(()) };
        self.vm.select_window_value(window, false).map_err(internal)?;
        self.vm.display_state.invalidate();
        Ok(())
    }

    /// Top-level FRAME, just hidden or iconified, passes a selection on it
    /// or its descendants to the most recently used other visible
    /// top-level frame, if there is one.
    pub(crate) fn leave_hidden_top_frame(&mut self, frame: Value) -> std::result::Result<(), Fault> {
        if self.vm.selected_top_frame() != frame { return Ok(()); }
        let vm = &*self.vm;
        let next = vm.top_frames().into_iter().filter(|&f| f != frame && vm.frame(f).is_ok_and(|x| x.visible))
            .max_by_key(|&f| vm.frame_use_time(f));
        let Some(next) = next else { return Ok(()) };
        self.vm.select_frame_value(next, false).map_err(internal)?;
        self.vm.display_state.invalidate();
        Ok(())
    }

    /// frame.c:326: a live frame's type (`framep`), else nil.
    pub(crate) fn frame_live_p(&mut self, object: Value) -> Value {
        if matches!(self.vm.object_if(object), Some(Object::Frame(f)) if f.live) { self.vm.frame_type() } else { Value::NIL }
    }

    /// The frame's parameter alist entries, most recently added first.
    pub(crate) fn frame_parameter_entries(&mut self, frame: Value) -> std::result::Result<Vec<(Value, Value)>, Fault> {
        self.any_frame(frame)?;
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        Ok(self.vm.frame(frame).map_err(internal)?.parameters.clone())
    }

    pub(crate) fn check_live_frame(&mut self, frame: Value) -> std::result::Result<(), Fault> {
        self.live_frame(frame)
    }

    /// frame.c:4381 `Fframe_native_width` and :4401 `Fframe_native_height`.
    pub(crate) fn frame_native_size(&mut self, frame: Value, horizontal: bool) -> Out {
        self.any_frame(frame)?;
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        let (width, height) = self.vm.frame_native(frame).map_err(internal)?;
        Self::int(i64::from(if horizontal { width } else { height }))
    }

    /// FRAME's text area in pixels: its native size inside its border.
    pub(crate) fn frame_text_pixels(&mut self, frame: Value) -> std::result::Result<(u32, u32), Fault> {
        let frame = self.decode_live_frame(frame)?;
        let (width, height) = self.vm.frame_native(frame).map_err(internal)?;
        let border = self.vm.frame(frame).map_err(internal)?.border;
        Ok((width - 2 * border, height - 2 * border))
    }

    /// `FRAME_TEXT_WIDTH` and `FRAME_TEXT_HEIGHT`.
    pub(crate) fn frame_text_area(&mut self, frame: Value) -> std::result::Result<(u32, u32), Fault> {
        let frame = self.decode_live_frame(frame)?;
        let (width, height) = self.frame_text_pixels(frame)?;
        let height = if self.is_child_frame(frame)? { height } else { height.saturating_sub(self.vm.tab_bar_lines(frame) * self.vm.window_state.line) };
        let ([left, right], _) = self.frame_chrome(frame)?;
        Ok((if self.vm.fringes_shown() { width.saturating_sub(left + right) } else { width }, height))
    }

    /// `FRAME_COLS` and `FRAME_LINES` of FRAME's text area.
    pub(crate) fn frame_text_size(&mut self, frame: Value) -> std::result::Result<(i64, i64), Fault> {
        let (width, height) = self.frame_text_area(frame)?;
        let state = &self.vm.window_state;
        Ok((i64::from(width / state.column.max(1)), i64::from(height / state.line.max(1))))
    }

    /// frame.c `store_frame_param`: replace an existing entry's value, else
    /// push a new entry onto the front.
    pub(crate) fn store_frame_parameter(&mut self, frame: Value, key: Value, value: Value) -> std::result::Result<(), Fault> {
        self.live_frame(frame)?;
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        self.vm.display_state.frame_revision += 1;
        let parameters = &mut self.vm.frame_mut(frame).map_err(internal)?.parameters;
        match parameters.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => *v = value,
            None => parameters.insert(0, (key, value)),
        }
        Ok(())
    }

    /// FRAME's stored parameter KEY (nil when unset), without copying its
    /// parameter list.
    pub(crate) fn stored_frame_parameter(&mut self, frame: Value, key: Value) -> Out {
        self.live_frame(frame)?;
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        let parameters = &self.vm.frame(frame).map_err(internal)?.parameters;
        Ok(parameters.iter().find(|(k, _)| *k == key).map_or(Value::NIL, |(_, v)| *v))
    }

    /// `gui_set_left_fringe` / `gui_set_right_fringe` (frame.c:5800).
    pub(crate) fn set_frame_fringe(&mut self, frame: Value, side: usize, width: u32) -> std::result::Result<(), Fault> {
        let frame = self.decode_live_frame(frame)?;
        if self.vm.frame(frame).map_err(internal)?.fringes[side] == width { return Ok(()); }
        let child = self.is_child_frame(frame)?.then(|| self.vm.child_geometry(frame)).transpose().map_err(internal)?;
        self.vm.frame_mut(frame).map_err(internal)?.fringes[side] = width;
        match child {
            Some(geometry) => self.vm.set_child_geometry(frame, geometry).map_err(internal),
            None => self.vm.frame_changed(frame).map_err(internal),
        }
    }

    /// `pgtk_set_tab_bar_lines` (pgtkfns.c:444).
    pub(crate) fn set_frame_tab_bar_lines(&mut self, frame: Value, lines: u32) -> std::result::Result<(), Fault> {
        let frame = self.decode_live_frame(frame)?;
        if self.is_child_frame(frame)? { return Ok(()); }
        let f = self.vm.frame_mut(frame).map_err(internal)?;
        if f.tab_bar_lines == lines { return Ok(()); }
        f.tab_bar_lines = lines;
        self.vm.frame_changed(frame).map_err(internal)
    }

    /// The top-level frame's pane header parameter KEY, `romacs-pane-header`
    /// or `romacs-pane-header-header-line`, takes VALUE (`PaneHeaderParams::with`).
    pub(crate) fn set_frame_pane_header(&mut self, frame: Value, key: Value, value: Value) -> std::result::Result<(), Fault> {
        let frame = self.decode_live_frame(frame)?;
        if self.is_child_frame(frame)? { return Ok(()); }
        let (key, value) = (self.vm.symbol_name_of(key).unwrap_or_default(), self.vm.symbol_name_of(value));
        let f = self.vm.frame_mut(frame).map_err(internal)?;
        let Some(params) = f.pane_header.with(&key, value.as_deref()) else { return Ok(()) };
        if f.pane_header == params { return Ok(()); }
        f.pane_header = params;
        self.vm.frame_changed(frame).map_err(internal)
    }

    /// Top-level frame FRAME's tab bar lines as the display shows them.
    pub(crate) fn tab_bar_lines(&mut self, frame: Value) -> u32 {
        self.vm.tab_bar_lines(frame)
    }

    /// FRAME's fringe widths and tab bar lines.
    pub(crate) fn frame_chrome(&mut self, frame: Value) -> std::result::Result<([u32; 2], u32), Fault> {
        let frame = self.decode_live_frame(frame)?;
        let f = self.vm.frame(frame).map_err(internal)?;
        Ok((f.fringes, f.tab_bar_lines))
    }

    /// FRAME's background opacity becomes ALPHA.
    pub(crate) fn set_frame_background_alpha(&mut self, frame: Value, alpha: f32) -> std::result::Result<(), Fault> {
        self.live_frame(frame)?;
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        self.vm.frame_mut(frame).map_err(internal)?.alpha_background = alpha;
        Ok(())
    }

    /// The window system's frame alpha hook (frame.c:6088) for FRAME.
    pub(crate) fn set_frame_alpha(&mut self, frame: Value, alpha: [f32; 2], limit: f32) -> std::result::Result<(), Fault> {
        self.live_frame(frame)?;
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        let id = self.vm.frame(frame).map_err(internal)?.id;
        self.vm.with_window_system_host(|host| host.set_frame_alpha(id, alpha, limit));
        Ok(())
    }

    /// frame.c:286: the frame's type.
    pub(crate) fn frame_p(&mut self, object: Value) -> Value {
        if matches!(self.vm.object_if(object), Some(Object::Frame(_))) { self.vm.frame_type() } else { Value::NIL }
    }

    /// frame.c:415 `Fwindow_system`: the live frame's window system, nil on
    /// the initial terminal.
    pub(crate) fn window_system(&mut self, frame: Value) -> Out {
        self.live_frame(frame)?;
        let kind = self.vm.frame_type();
        Ok(if kind == Value::TRUE { Value::NIL } else { kind })
    }

    /// frame.c:2161: the live frames, newest first.
    pub(crate) fn frame_list(&mut self) -> Out {
        self.frame();
        let frames = self.vm.frames();
        Ok(self.vm.list_value(&frames))
    }

    pub(crate) fn last_nonminibuffer_frame(&mut self) -> Out {
        self.vm.ensure_windows().map_err(internal)?;
        let i = self.vm.slot("#:vm2-last-nonminibuffer-frame");
        Ok(self.vm.var(i))
    }

    pub(crate) fn frame_terminal(&mut self, frame: Value) -> Out {
        self.live_frame(frame)?;
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        Ok(self.vm.frame(frame).map_err(internal)?.terminal)
    }

    /// GNU `decode_terminal`: OBJECT's live terminal, OBJECT a terminal or a
    /// frame (nil the selected one).
    fn terminal(&mut self, object: Value) -> Option<Value> {
        let object = if object == Value::NIL { self.frame() } else { object };
        let terminal = match self.vm.object_if(object) {
            Some(Object::Frame(f)) if f.live => f.terminal,
            Some(Object::Terminal(_)) => object,
            _ => return None,
        };
        matches!(self.vm.object_if(terminal), Some(Object::Terminal(t)) if t.live).then_some(terminal)
    }

    /// `decode_live_terminal`, then the `(terminal, keyboard)` coding names.
    pub(crate) fn terminal_codings(&mut self, object: Value) -> std::result::Result<(Value, Value, Value), Fault> {
        self.vm.ensure_windows().map_err(internal)?;
        let terminal = self.terminal(object).ok_or_else(|| Fault::Wrong("terminal-live-p", object))?;
        match self.vm.object_if(terminal) {
            Some(Object::Terminal(t)) => Ok((terminal, t.terminal_coding, t.keyboard_coding)),
            _ => Err(Fault::Wrong("terminal-live-p", object)),
        }
    }

    /// `decode_live_terminal`, then its parameter alist.
    pub(crate) fn terminal_params(&mut self, object: Value) -> std::result::Result<(Value, Value), Fault> {
        self.vm.ensure_windows().map_err(internal)?;
        let terminal = self.terminal(object).ok_or_else(|| Fault::Wrong("terminal-live-p", object))?;
        match self.vm.object_if(terminal) {
            Some(Object::Terminal(t)) => Ok((terminal, t.params)),
            _ => Err(Fault::Wrong("terminal-live-p", object)),
        }
    }

    pub(crate) fn set_terminal_params(&mut self, terminal: Value, params: Value) -> std::result::Result<(), Fault> {
        if let Some(Object::Terminal(t)) = terminal.object_index_if().and_then(|index| self.vm.objects.get_entry_mut(index)) { t.params = params; }
        Ok(())
    }

    pub(crate) fn set_terminal_coding(&mut self, terminal: Value, keyboard: bool, coding: Value) -> std::result::Result<(), Fault> {
        if let Some(Object::Terminal(t)) = terminal.object_index_if().and_then(|index| self.vm.objects.get_entry_mut(index)) {
            if keyboard { t.keyboard_coding = coding; } else { t.terminal_coding = coding; }
        }
        Ok(())
    }

    /// terminal.c `Fframe_initial_p`.
    pub(crate) fn frame_initial_p(&mut self, frame: Value) -> Out {
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        let host = self.vm.slot(crate::prim::ECHO_AREA_HOST);
        let initial = self.vm.frame_type() == Value::TRUE
            && matches!(self.vm.var(host), Value::NIL | Value::UNBOUND);
        if let Some(Object::Frame(f)) = self.vm.object_if(frame) {
            return Ok(if f.live && initial { Value::TRUE } else { Value::NIL });
        }
        Ok(if self.terminal(frame).is_some() && initial { Value::TRUE } else { Value::NIL })
    }

    /// `decode_live_terminal`, then the terminal's name and whether it is still
    /// GNU's `output_initial` kind.
    pub(crate) fn terminal_name(&mut self, object: Value) -> std::result::Result<(String, bool), Fault> {
        self.vm.ensure_windows().map_err(internal)?;
        self.terminal(object).ok_or_else(|| Fault::Wrong("terminal-live-p", object))?;
        Ok(self.vm.with_window_system_host(|host| (host.display_name(), false)).unwrap_or_else(|| ("initial_terminal".into(), true)))
    }

    /// terminal.c:443: a live terminal's type, as `framep`'s.
    pub(crate) fn terminal_live_p(&mut self, object: Value) -> Value {
        if self.terminal(object).is_some() { self.vm.frame_type() } else { Value::NIL }
    }

    pub(crate) fn terminal_list(&mut self) -> Out {
        let terminal = self.frame_terminal(Value::NIL)?;
        Ok(self.vm.list_value(&[terminal]))
    }

    pub(crate) fn tty_top_frame(&mut self, terminal: Value) -> Out {
        self.terminal(terminal).ok_or_else(|| Fault::Wrong("terminal-live-p", terminal))?;
        Ok(Value::NIL)
    }
}

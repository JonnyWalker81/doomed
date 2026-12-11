//! Window buffer assignment, selection, buffer history, horizontal scroll,
//! minibuffer lookup, and window-list / cycling queries.
use super::{MINI, Out, SELECTED, Window, Windows, internal};
use crate::{Result, Value, Vm, data::Object, known::Known, prim::Fault};

impl Vm {
    /// GNU `window_discard_buffer_from_window` (ALL false): BUFFER leaves
    /// WINDOW's previous-buffers alist and next-buffers list, spliced out
    /// destructively as GNU does.
    pub(crate) fn discard_buffer_from_window(&mut self, buffer: Value, window: Value) -> Result<()> {
        let (prev, next) = (self.window(window)?.prev_buffers, self.window(window)?.next_buffers);
        let prev = self.discard_buffer_from_list(buffer, prev, true)?;
        let next = self.discard_buffer_from_list(buffer, next, false)?;
        let w = self.window_mut(window)?;
        w.prev_buffers = prev;
        w.next_buffers = next;
        Ok(())
    }

    /// LIST without the elements that are BUFFER (or, with ALIST, whose car is).
    fn discard_buffer_from_list(&mut self, buffer: Value, list: Value, alist: bool) -> Result<Value> {
        let (mut head, mut previous, mut tail) = (list, None::<Value>, list);
        while let Ok((element, rest)) = self.cons_pair(tail) {
            let key = if alist { self.cons_pair(element).map_or(Value::NIL, |(k, _)| k) } else { element };
            if key == buffer {
                match previous {
                    None => head = rest,
                    Some(cell) => {
                        let at = self.writable_cons(cell)?;
                        self.conses.set_cdr(at, rest);
                    }
                }
            } else {
                previous = Some(tail);
            }
            tail = rest;
        }
        Ok(head)
    }

    /// `set_window_buffer`: show live BUFFER in live window V (src/window.c).
    pub(crate) fn set_window_buffer_value(&mut self, v: Value, b: Value, keep: bool) -> Result<()> {
        let buffer = self.display_buffer(b)?;
        // GNU computes `samebuf` BEFORE assigning, then skips the marker/scroll
        // reset when KEEP-MARGINS is set and the buffer is unchanged (window.c:4367).
        let samebuf = self.window(v)?.buffer == buffer;
        if !(keep && samebuf) {
            let (point, st) = (self.window(v)?.point, self.window(v)?.start);
            let pos = Value::integer(self.buffer_point_position(buffer)?)?;
            self.set_marker_object(point, pos, buffer)?;
            // VM2 keeps no per-buffer last window start (ledger/divergences VM2-WB1).
            self.set_marker_object(st, Value::integer(1)?, buffer)?;
            self.set_window_old_point(v, pos, buffer)?;
            let w = self.window_mut(v)?;
            (w.hscroll, w.min_hscroll, w.suspend_auto_hscroll) = (0, 0, false);
        }
        // window.c:4395, whatever KEEP-MARGINS kept: the old point inserts
        // as the buffer's window points do.
        let old = self.window(v)?.old_point;
        if old != Value::NIL {
            let bias = self.window_point_bias(buffer)?;
            self.set_marker_bias(old, bias)?;
        }
        self.discard_buffer_from_window(buffer, v)?;
        self.show_in_window(v, buffer)?;
        let w = self.window_mut(v)?;
        w.end_distance = 0;
        w.end_valid = false;
        self.display_state.version += 1;
        if !keep {
            self.apply_buffer_window_decorations(v, buffer)?;
        }
        Ok(())
    }

    fn apply_buffer_window_decorations(&mut self, v: Value, buffer: Value) -> Result<()> {
        let width = |vm: &mut Self, name: Known| -> Result<u32> {
            let slot = vm.known_slot(name);
            let value = vm.value_in_buffer(slot, buffer)?;
            Ok(value.integer_value().and_then(|n| u32::try_from(n).ok()).unwrap_or(0))
        };
        let (left, right) = (width(self, Known::LeftMarginWidth)?, width(self, Known::RightMarginWidth)?);
        let w = self.window_mut(v)?;
        w.left_margin = left;
        w.right_margin = right;
        if !self.window(v)?.fringes_persistent {
            let value = |vm: &mut Self, name: Known| -> Result<Value> {
                let slot = vm.known_slot(name);
                vm.value_in_buffer(slot, buffer)
            };
            let widths = [value(self, Known::LeftFringeWidth)?, value(self, Known::RightFringeWidth)?];
            let outside = value(self, Known::FringesOutsideMargins)?;
            self.set_window_fringes(v, widths, outside != Value::NIL && outside != Value::UNBOUND, None)?;
        }
        Ok(())
    }

    /// GNU `select_window` (window.c:536): NORECORD nil bumps the use time
    /// even when V is already selected (`record_and_return`).
    pub(crate) fn select_window_value(&mut self, v: Value, record: bool) -> Result<Value> {
        if record {
            self.window_state.select_count += 1;
            let count = self.window_state.select_count;
            self.window_mut(v)?.use_time = count;
        }
        let old = self.window_root_peek(SELECTED);
        if old != v {
            let old_point = self.window_point_value(old)?;
            let old_buffer = self.window(old)?.buffer;
            self.set_marker_object(self.window(old)?.point, old_point, old_buffer)?;
            let new_point = self.marker_position_value(self.window(v)?.point)?;
            self.set_buffer_point_for_window(v, new_point)?;
            // Selecting a window selects its frame (window.c select_window).
            let frame = self.window(v)?.frame;
            let slot = self.known_slot(crate::known::Known::SelectedFrame);
            self.set_var(slot, frame);
            self.set_frame_window_selection(frame, v)?;
        }
        let buffer = self.window(v)?.buffer;
        self.set_buffer_cell(buffer);
        // window.c select_window's record_and_return: record_buffer moves
        // the buffer to the front of `buffer-list` (buffer.c:2120).
        if record { self.record_buffer_model(buffer); }
        Ok(v)
    }
}

impl Windows<'_> {
    /// `Fset_window_buffer`'s checks: WINDOW live and BUFFER-OR-NAME a live
    /// buffer. Returns the window, the buffer, and whether the window shows
    /// another buffer now.
    pub(crate) fn set_window_buffer_check(&mut self, window: Value, buffer_or_name: Value) -> std::result::Result<(Value, Value, bool), Fault> {
        let v = self.live(window)?;
        let buffer = if matches!(self.vm.object_if(buffer_or_name), Some(Object::Buffer(_) | Object::ByteBuffer(_))) {
            buffer_or_name
        } else {
            let name = self.vm.buffer_name_text(buffer_or_name).ok_or_else(|| Fault::Wrong("stringp", buffer_or_name))?;
            self.vm.named_buffer(&name).unwrap_or(Value::NIL)
        };
        if buffer == Value::NIL {
            return Err(Fault::Wrong("bufferp", Value::NIL));
        }
        if !self.vm.buffer_state(buffer).is_ok_and(|s| s.live) {
            return Err(Fault::Error("Attempt to display deleted buffer".into()));
        }
        Ok((v, buffer, self.get(v)?.buffer != buffer))
    }

    /// The name of the buffer WINDOW is strongly dedicated to, if it is.
    pub(crate) fn strongly_dedicated(&mut self, window: Value) -> std::result::Result<Option<String>, Fault> {
        let w = self.get(window)?;
        if w.dedicated != Value::TRUE { return Ok(None); }
        let buffer = w.buffer;
        Ok(Some(self.vm.buffer_state(buffer).ok().and_then(|s| s.name.clone()).unwrap_or_default()))
    }

    /// `set_window_buffer`, after `Fset_window_buffer`'s checks.
    pub(crate) fn set_window_buffer(&mut self, window: Value, buffer: Value, keep_margins: Value) -> Out {
        self.vm.set_window_buffer_value(window, buffer, keep_margins != Value::NIL).map_err(internal)?;
        Ok(Value::NIL)
    }

    /// window.c `select_window`: WINDOW, live, becomes the selected window and
    /// its buffer current.
    pub(crate) fn select_window(&mut self, window: Value, norecord: bool) -> std::result::Result<(Value, Value), Fault> {
        let v = self.live(window)?;
        let v = self.vm.select_window_value(v, !norecord).map_err(internal)?;
        self.vm.display_state.version += 1;
        Ok((v, self.get(v)?.buffer))
    }

    /// GNU `window-prev-buffers` (NEXT false) / `window-next-buffers`.
    pub(crate) fn window_buffers(&mut self, window: Value, next: bool) -> Out {
        let v = self.live(window)?;
        let w = self.get(v)?;
        Ok(if next { w.next_buffers } else { w.prev_buffers })
    }

    /// window.c `window_discard_buffer_from_window`.
    pub(crate) fn discard_buffer(&mut self, buffer: Value, window: Value, all: bool) -> Out {
        if !self.vm.buffer_state(buffer).is_ok_and(|s| s.live) { return Err(Fault::Error("Not a live buffer".into())); }
        let v = match self.vm.object_if(window) {
            Some(Object::Window(x)) if x.live() => window,
            _ => return Err(Fault::Error("Not a live window".into())),
        };
        let keep = |vm: &mut Vm, list: Value, alist: bool| -> std::result::Result<Value, Fault> {
            let items = vm.list_values(list).map_err(internal)?;
            let kept: Vec<Value> = items.into_iter()
                .filter(|&item| (if alist { vm.cons_pair(item).map(|(car, _)| car).unwrap_or(item) } else { item }) != buffer)
                .collect();
            Ok(vm.list_value(&kept))
        };
        let (prev, next) = { let w = self.get(v)?; (w.prev_buffers, w.next_buffers) };
        let prev = keep(self.vm, prev, true)?;
        let next = keep(self.vm, next, false)?;
        { let w = self.get_mut(v)?; w.prev_buffers = prev; w.next_buffers = next; }
        if !all { return Ok(Value::NIL); }
        self.discard_quit_restore_buffer(v, buffer)?;
        Ok(Value::NIL)
    }

    fn discard_quit_restore_buffer(&mut self, v: Value, buffer: Value) -> std::result::Result<(), Fault> {
        let names = [self.vm.intern("quit-restore"), self.vm.intern("quit-restore-prev")];
        let mentions = |vm: &Vm, value: Value| -> bool {
            let items = vm.list_values(value).unwrap_or_default();
            items.get(3) == Some(&buffer)
                || items.get(1).and_then(|&quint| vm.cons_pair(quint).ok()).is_some_and(|(car, _)| car == buffer)
        };
        let parameter = |w: &Window, key: Value| w.parameters.iter().find(|(k, _)| *k == key).map_or(Value::NIL, |(_, v)| *v);
        let (restore, restore_prev) = { let w = self.get(v)?; (parameter(w, names[0]), parameter(w, names[1])) };
        let set = |w: &mut Window, key: Value, value: Value| {
            if let Some((_, slot)) = w.parameters.iter_mut().find(|(k, _)| *k == key) { *slot = value; }
            else { w.parameters.insert(0, (key, value)); }
        };
        if mentions(self.vm, restore_prev) { set(self.get_mut(v)?, names[1], Value::NIL); }
        let restore_prev = { let w = self.get(v)?; parameter(w, names[1]) };
        if mentions(self.vm, restore) {
            let w = self.get_mut(v)?;
            set(w, names[0], restore_prev);
            set(w, names[1], Value::NIL);
        }
        Ok(())
    }

    /// GNU `set-window-prev-buffers` (NEXT false) / `set-window-next-buffers`.
    pub(crate) fn set_window_buffers(&mut self, window: Value, buffers: Value, next: bool) -> Out {
        let v = self.live(window)?;
        self.vm.note_window_history(buffers);
        let w = self.get_mut(v)?;
        if next { w.next_buffers = buffers } else { w.prev_buffers = buffers }
        Ok(buffers)
    }

    /// window.c `Fframe_first_window`: the top-left live window of
    /// `frame_or_window`'s frame.
    pub(crate) fn frame_first_window(&mut self, frame_or_window: Value) -> Out {
        self.vm.ensure_windows().map_err(internal)?;
        let frame = if frame_or_window == Value::NIL {
            self.frame()
        } else if self.window_valid_p(frame_or_window) != Value::NIL {
            self.get(frame_or_window)?.frame
        } else {
            self.live_frame(frame_or_window)?;
            frame_or_window
        };
        let mut window = self.vm.frame(frame).map_err(internal)?.root;
        while let Some(&child) = self.get(window)?.children.first() {
            window = child;
        }
        Ok(window)
    }

    pub(crate) fn window_list(&mut self, frame: Value, minibuf: Value, window: Value) -> Out {
        self.vm.ensure_windows().map_err(internal)?;
        let window = if window == Value::NIL {
            if self.is_frame(frame) { self.vm.frame(frame).map_err(internal)?.selected }
            else { self.vm.window_root_peek(SELECTED) }
        } else { window };
        if !matches!(self.vm.object_if(window), Some(Object::Window(_))) {
            return Err(Fault::Wrong("windowp", window));
        }
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        if self.get(window)?.frame != frame {
            return Err(Fault::Error("Window is on a different frame".into()));
        }
        self.window_list_1(window, minibuf, frame)
    }

    pub(crate) fn get_buffer_window(&mut self, buffer: Value, all_frames: Value) -> Out {
        self.vm.ensure_windows().map_err(internal)?;
        let buffer = if buffer == Value::NIL {
            let index = self.vm.buffer_index().map_err(internal)?;
            Value::reference(index + 1, 0)
        } else if matches!(self.vm.object_if(buffer), Some(Object::Buffer(_) | Object::ByteBuffer(_))) {
            buffer
        } else {
            let name = self.vm.buffer_name_text(buffer).ok_or_else(|| Fault::Wrong("stringp", buffer))?;
            let Some(buffer) = self.vm.named_buffer(&name) else { return Ok(Value::NIL); };
            buffer
        };
        let visible = self.vm.intern("visible");
        let (selected, all_frames) = if all_frames == Value::NIL || self.is_frame(all_frames) {
            let frame = if all_frames == Value::NIL { self.frame() } else { all_frames };
            (self.vm.frame(frame).map_err(internal)?.selected, self.vm.intern("lambda"))
        } else if all_frames == visible || all_frames.as_integer() == Ok(0) {
            (self.vm.window_root_peek(SELECTED), all_frames)
        } else {
            (self.vm.window_root_peek(SELECTED), Value::TRUE)
        };
        let (_, mut windows) = self.candidates(selected, Value::TRUE, all_frames)?;
        if let Some(at) = windows.iter().position(|&w| w == selected) {
            windows.rotate_left(at);
        }
        let active = self.minibuffer_active();
        Ok(windows.into_iter().find(|&w| self.counted_buffer(w, active) == Some(buffer)).unwrap_or(Value::NIL))
    }

    /// The buffers `get-buffer-window` finds a window for with `all_frames`
    /// `visible`, in one walk, for `other-buffer`.
    pub(crate) fn visible_buffers(&mut self) -> std::result::Result<Vec<Value>, Fault> {
        self.vm.ensure_windows().map_err(internal)?;
        let mut windows = vec![];
        for frame in self.vm.frames() {
            if self.vm.frame(frame).map_err(internal)?.visible { self.frame_windows(frame, &mut windows)?; }
        }
        let active = self.minibuffer_active();
        Ok(windows.into_iter().filter_map(|w| self.counted_buffer(w, active)).collect())
    }

    fn minibuffer_active(&self) -> bool {
        self.vm.names.get("romacs--minibuf-level").is_some_and(|&i| self.vm.var(i).integer_value().is_some_and(|depth| depth > 0))
    }

    fn counted_buffer(&self, w: Value, active: bool) -> Option<Value> {
        self.get(w).ok().filter(|w| w.live() && (!w.mini || active)).map(|w| w.buffer)
    }

    /// GNU window.c:1278.
    pub(crate) fn window_hscroll(&mut self, window: Value) -> Out {
        let window = self.live(window)?;
        Self::int(self.get(window)?.hscroll)
    }

    /// GNU window.c:1313.
    pub(crate) fn set_window_hscroll(&mut self, window: Value, ncol: Value) -> Out {
        let n = ncol.integer_value().ok_or_else(|| Fault::Wrong("fixnump", ncol))?;
        let window = self.live(window)?;
        self.scroll_to(window, n)
    }

    fn scroll_to(&mut self, window: Value, n: i64) -> Out {
        let n = n.clamp(0, Value::MAX_FIXNUM);
        let w = self.get_mut(window)?;
        if w.hscroll != n { w.end_valid = false; }
        (w.hscroll, w.suspend_auto_hscroll) = (n, true);
        self.vm.display_state.version += 1;
        Self::int(n)
    }

    /// GNU `scroll-left` (LEFT) and `scroll-right` (window.c:7101).
    pub(crate) fn scroll_horizontally(&mut self, columns: Option<i64>, set_minimum: Value, left: bool) -> Out {
        let window = self.vm.selected_window_value().map_err(Fault::Error)?;
        let columns = match columns {
            Some(n) => n,
            None => self.window_body_size(window, Value::NIL, true)?.integer_value().unwrap_or(0) - 2,
        };
        let hscroll = self.get(window)?.hscroll;
        let result = self.scroll_to(window, if left { hscroll.saturating_add(columns) } else { hscroll.saturating_sub(columns) })?;
        let w = self.get_mut(window)?;
        if set_minimum != Value::NIL { w.min_hscroll = w.hscroll; }
        Ok(result)
    }

    pub(super) fn minibuf_level(&mut self) -> i64 {
        let slot = self.vm.slot("romacs--minibuf-level");
        self.vm.variable_value(slot).ok().and_then(|v| v.integer_value()).unwrap_or(0)
    }

    /// minibuf.c:215: find the window showing the innermost prompt's buffer.
    pub(crate) fn active_minibuffer_window(&mut self) -> Out {
        self.vm.ensure_windows().map_err(internal)?;
        let depth = self.minibuf_level();
        if depth <= 0 {
            return Ok(Value::NIL);
        }
        let slot = self.vm.slot("romacs--minibuffer-list");
        let list = self.vm.variable_value(slot).unwrap_or(Value::NIL);
        let Ok((buffer, _)) = (0..depth)
            .try_fold(list, |tail, _| self.vm.cons_pair(tail).map(|(_, rest)| rest))
            .and_then(|entry| self.vm.cons_pair(entry))
        else {
            return Ok(Value::NIL);
        };
        Ok(self.vm.frames().into_iter()
            .filter_map(|frame| self.vm.frame(frame).ok().map(|frame| frame.minibuffer))
            .find(|&mini| self.vm.window(mini).is_ok_and(|w| w.live() && w.buffer == buffer))
            .unwrap_or(Value::NIL))
    }

    /// GNU `window_list`: every frame's windows, frames in `frame-list` order.
    fn all_windows(&self) -> std::result::Result<Vec<Value>, Fault> {
        let mut out = vec![];
        for frame in self.vm.frames() { self.frame_windows(frame, &mut out)?; }
        Ok(out)
    }

    /// FRAME's leaf windows, then its own mini-window, onto OUT.
    pub(super) fn frame_windows(&self, frame: Value, out: &mut Vec<Value>) -> std::result::Result<(), Fault> {
        let f = self.vm.frame(frame).map_err(internal)?;
        let (root, mini) = (f.root, f.minibuffer);
        self.leaves(root, out)?;
        if self.get(mini)?.frame == frame { out.push(mini); }
        Ok(())
    }

    fn leaves(&self, v: Value, out: &mut Vec<Value>) -> std::result::Result<(), Fault> {
        let w = self.get(v)?;
        if w.children.is_empty() {
            out.push(v);
        } else {
            for &c in &w.children {
                self.leaves(c, out)?;
            }
        }
        Ok(())
    }

    /// GNU `decode_next_window_args` then `candidate_window_p` (window.c).
    pub(super) fn candidates(&mut self, window: Value, minibuf: Value, all_frames: Value)
        -> std::result::Result<(Value, Vec<Value>), Fault>
    {
        let window = self.live(window)?;
        let mini = self.vm.window_root_peek(MINI);
        let level = self.minibuf_level();
        let lambda = self.vm.intern("lambda");
        let minibuf = if minibuf == Value::NIL {
            if level > 0 { mini } else { lambda }
        } else if minibuf != Value::TRUE {
            lambda
        } else {
            minibuf
        };
        let visible = self.vm.intern("visible");
        let all_frames = if all_frames == Value::NIL {
            if minibuf != lambda { mini } else { Value::NIL }
        } else if all_frames == Value::TRUE
            || all_frames == visible
            || all_frames.as_integer() == Ok(0)
            || self.is_frame(all_frames)
        {
            all_frames
        } else {
            Value::NIL
        };
        let mini_buffer = self.get(mini)?.buffer;
        let filter_window = matches!(self.vm.object_if(all_frames), Some(Object::Window(_)));
        let own = self.get(window)?.frame;
        let mut out = vec![];
        for w in self.all_windows()? {
            let (live, frame) = { let x = self.get(w)?; (x.live(), x.frame) };
            if !live || !self.frame_admits(frame, own, all_frames, mini)? {
                continue;
            }
            let x = self.get(w)?;
            if x.mini && (minibuf == lambda || (minibuf != Value::TRUE && minibuf != w)) {
                continue;
            }
            if filter_window && minibuf != Value::TRUE {
                let shown = self.get(all_frames)?.buffer;
                if shown == mini_buffer && level == 0 {
                    continue;
                }
            }
            out.push(w);
        }
        Ok((window, out))
    }

    fn frame_admits(&mut self, frame: Value, own: Value, all_frames: Value, mini: Value) -> std::result::Result<bool, Fault> {
        let visible = self.vm.intern("visible");
        let is_frame = self.is_frame(all_frames);
        let f = self.vm.frame(frame).map_err(internal)?;
        Ok(if all_frames == Value::TRUE { true }
           else if all_frames == visible || all_frames.as_integer() == Ok(0) { f.visible }
           else if is_frame { frame == all_frames }
           // A frame sharing the active minibuffer window counts while its
           // focus is redirected to that window's frame (Bug#24500).
           else if all_frames == mini {
               let mini_frame = self.get(mini)?.frame;
               frame == mini_frame || (f.minibuffer == mini && f.focus == mini_frame)
           }
           else { frame == own })
    }

    /// window.c:2941/2980 `next_window`.
    pub(crate) fn next_window(&mut self, window: Value, minibuf: Value, all_frames: Value, next: bool) -> Out {
        let (window, candidates) = self.candidates(window, minibuf, all_frames)?;
        let all = self.all_windows()?;
        let is = |w: &Value| candidates.contains(w);
        let at = all.iter().position(|w| *w == window);
        if next {
            if let Some(at) = at
                && let Some(&w) = all[at + 1..].iter().find(|w| is(w))
            {
                return Ok(w);
            }
            let stop = at.unwrap_or(all.len());
            Ok(all[..stop].iter().copied().find(|w| is(w)).unwrap_or(window))
        } else {
            let mut candidate = None;
            for &w in &all {
                if w == window {
                    if candidate.is_some() {
                        break;
                    }
                } else if is(&w) {
                    candidate = Some(w);
                }
            }
            Ok(candidate.unwrap_or(window))
        }
    }

    /// window.c:3079 `window_list_1`: the candidates rotated to start at WINDOW.
    pub(crate) fn window_list_1(&mut self, window: Value, minibuf: Value, all_frames: Value) -> Out {
        let (window, mut list) = self.candidates(window, minibuf, all_frames)?;
        if let Some(at) = list.iter().position(|w| *w == window) {
            list.rotate_left(at);
        }
        Ok(self.vm.list_value(&list))
    }

    /// window.c:456.
    pub(crate) fn set_frame_selected_window(&mut self, frame: Value, window: Value, norecord: Value) -> Out {
        self.live_frame(frame)?;
        let frame = if frame == Value::NIL { self.frame() } else { frame };
        let w = match self.vm.object_if(window) {
            Some(Object::Window(x)) if x.live() => window,
            _ => return Err(Fault::Wrong("window-live-p", window)),
        };
        if self.get(w)?.frame != frame {
            return Err(Fault::Error("In `set-frame-selected-window', WINDOW is not on FRAME".into()));
        }
        if frame != self.frame() {
            self.vm.frame_mut(frame).map_err(internal)?.selected = w;
            return Ok(w);
        }
        self.vm.select_window_value(w, norecord == Value::NIL).map_err(internal)?;
        self.vm.display_state.version += 1;
        Ok(w)
    }
}

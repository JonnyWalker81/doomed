//! Terminal window geometry reconciliation, follower tracking, and saved views.

use crate::coordinates::{ByteOffset, CharOffset};
use crate::data::Object;
use crate::{Value, Vm};
use super::binding::SavedView;

/// The first byte of the row that shows CURSOR on the last of ROWS rows
/// when the grid from SCREEN is taller than ROWS, else SCREEN.
fn viewport_start(text: &str, screen: usize, cursor: usize, rows: usize) -> usize {
    let breaks: Vec<usize> = text[screen..cursor].match_indices('\n').map(|(i, _)| screen + i + 1).collect();
    if breaks.len() < rows { screen } else { breaks[breaks.len() - rows] }
}

impl Vm {
    pub(crate) fn terminal_windows(&self, buffer: Value) -> Result<Vec<Value>, String> {
        let mut windows = Vec::new();
        for frame in self.frames() {
            if let Ok(frame) = self.frame(frame)
                && frame.live
            {
                self.window_leaves(frame.root, &mut windows)?;
            }
        }
        windows.retain(|&w| self.window(w).is_ok_and(|win| win.buffer == buffer));
        Ok(windows)
    }

    pub(crate) fn terminal_family_windows(&self, primary: Value) -> Result<Vec<Value>, String> {
        let indirect = match self.object(primary)? {
            Object::Buffer(b) => b.indirect.clone(),
            _ => Vec::new(),
        };
        let mut windows = Vec::new();
        for frame in self.frames() {
            if let Ok(frame) = self.frame(frame)
                && frame.live
            {
                self.window_leaves(frame.root, &mut windows)?;
            }
        }
        windows.retain(|&w| {
            self.window(w)
                .is_ok_and(|win| win.buffer == primary || indirect.contains(&win.buffer))
        });
        Ok(windows)
    }

    pub(crate) fn save_terminal_views(&mut self, windows: &[Value], selected: Value) -> Result<Vec<SavedView>, String> {
        let mut saved = Vec::with_capacity(windows.len());
        for &window in windows {
            let buffer = self.window(window)?.buffer;
            let Some((point, start)) = self.window_place(window, buffer, window == selected)? else { continue };
            let Object::Buffer(text) = self.object(buffer)? else { return Err("Missing terminal buffer".into()) };
            let position = |at| Value::integer(text.char_of_byte(ByteOffset(at))?.0 as i64 + 1);
            let (point, start) = (position(point)?, position(start)?);
            let state = self.window(window)?;
            let (hscroll, min_hscroll, suspend_auto_hscroll, old_point) =
                (state.hscroll, state.min_hscroll, state.suspend_auto_hscroll, state.old_point);
            let old_point = if suspend_auto_hscroll && old_point != Value::NIL {
                let marker = self.terminal_anchor(buffer, self.marker_position_value(old_point)?)?;
                let bias = self.window_point_bias(buffer)?;
                self.set_marker_bias(marker, bias)?;
                marker
            } else {
                Value::NIL
            };
            saved.push(SavedView {
                window,
                buffer,
                point: self.terminal_anchor(buffer, point)?,
                start: self.terminal_anchor(buffer, start)?,
                old_point,
                hscroll,
                min_hscroll,
                suspend_auto_hscroll,
            });
        }
        Ok(saved)
    }

    pub(crate) fn detach_saved_view(&mut self, view: &SavedView) -> Result<(), String> {
        for marker in [view.point, view.start, view.old_point] {
            if marker != Value::NIL {
                self.set_marker_object(marker, Value::NIL, Value::NIL)?;
            }
        }
        Ok(())
    }

    fn terminal_anchor(&mut self, buffer: Value, position: Value) -> Result<Value, String> {
        let marker = self.allocate_object(Object::Marker(Box::new(crate::annotations::Marker {
            buffer: Value::NIL,
            anchor: None,
            bias: romacs_store::Bias::Left,
            last_position: 0,
        })));
        self.set_marker_object(marker, position, buffer)
    }

    pub(crate) fn restore_terminal_view(&mut self, buffer: Value, view: &SavedView, selected: Value) -> Result<(), String> {
        let window = self.window(view.window)?;
        let (point_marker, start_marker) = (window.point, window.start);
        let point = self.marker_position_value(view.point)?;
        let start = self.marker_position_value(view.start)?;
        self.set_marker_object(point_marker, point, buffer)?;
        self.set_marker_object(start_marker, start, buffer)?;
        if view.old_point != Value::NIL {
            self.set_window_old_point(view.window, self.marker_position_value(view.old_point)?, buffer)?;
        }
        let window = self.window_mut(view.window)?;
        (window.hscroll, window.min_hscroll, window.suspend_auto_hscroll) =
            (view.hscroll, view.min_hscroll, view.suspend_auto_hscroll);
        if view.window == selected {
            let Object::Buffer(text) = self.object_mut(buffer)? else { return Err("Missing terminal buffer".into()) };
            let byte = text.byte_of_char(CharOffset((point.as_integer()? - 1) as usize))?;
            let accessible = text.accessible();
            text.point = ByteOffset(byte.0.clamp(accessible.start.0, accessible.end.0));
        }
        Ok(())
    }

    pub(crate) fn move_terminal_followers(&mut self, buffer: Value, cursor: usize, screen: usize, following: &[Value]) -> Result<(), String> {
        if following.is_empty() {
            return Ok(());
        }
        let Object::Buffer(text) = self.object(buffer)? else { unreachable!("terminal buffer") };
        let position = |byte| Value::integer(text.char_of_byte(ByteOffset(byte))?.0 as i64 + 1);
        let (point, start) = (position(cursor)?, position(screen)?);
        for &window in following {
            let window = self.window(window)?;
            let (point_marker, start_marker) = (window.point, window.start);
            self.set_marker_object(point_marker, point, buffer)?;
            self.set_marker_object(start_marker, start, buffer)?;
        }
        Ok(())
    }

    /// The window whose size BUFFER's PTY follows.
    pub(crate) fn controlling_window(&mut self, buffer: Value, showing: &[Value]) -> Result<Option<Value>, String> {
        let mut selected = self.selected_window_value()?;
        if self.window(selected)?.mini {
            let slot = self.slot("romacs--minibuf-selected-window");
            let outer = self.variable_value(slot)?;
            if matches!(self.object_if(outer), Some(Object::Window(w)) if w.live()) {
                selected = outer;
            }
        }
        if self.window(selected)?.buffer == buffer && showing.contains(&selected) {
            return Ok(Some(selected));
        }
        Ok(showing.first().copied())
    }

    pub(crate) fn following_windows(&mut self, index: usize) -> Result<Vec<Value>, String> {
        let buffer = self.terminal_bindings.bindings[index].buffer;
        let mut out = Vec::new();
        for w in self.terminal_windows(buffer)? {
            if !self.terminal_bindings.bindings[index].away.contains(&w) {
                out.push(w);
            }
        }
        Ok(out)
    }

    pub(crate) fn prune_away(&mut self, index: usize) -> Result<(), String> {
        let buffer = self.terminal_bindings.bindings[index].buffer;
        let mut away = std::mem::take(&mut self.terminal_bindings.bindings[index].away);
        let mut kept = Vec::with_capacity(away.len());
        for w in away.drain(..) {
            let live = matches!(self.object_if(w), Some(Object::Window(window)) if window.live());
            if live && self.window(w)?.buffer == buffer {
                kept.push(w);
            }
        }
        self.terminal_bindings.bindings[index].away = kept;
        Ok(())
    }

    /// Reconcile every visible terminal's PTY size against its controlling window's
    /// stable body and keep following viewports pinned to the cursor row.
    pub(crate) fn reconcile_terminal_geometry(&mut self) -> Result<(), String> {
        if self.terminal_bindings.is_empty() {
            return Ok(());
        }
        let leaves = self.leaf_windows()?;
        let selected = self.selected_window_value()?;
        for index in 0..self.terminal_bindings.len() {
            let buffer = self.terminal_bindings.bindings[index].buffer;
            let mut showing = Vec::new();
            for &w in &leaves {
                if self.window(w)?.buffer == buffer {
                    showing.push(w);
                }
            }
            let Some(control) = self.controlling_window(buffer, &showing)? else { continue };
            if let Some((columns, rows)) = self.stable_window_body(control)? {
                let b = &self.terminal_bindings.bindings[index];
                if (b.columns, b.rows) != (columns, rows) {
                    let session = b.session;
                    self.terminal_resize(session, columns, rows)?;
                    let b = &mut self.terminal_bindings.bindings[index];
                    (b.columns, b.rows) = (columns, rows);
                }
            }
            if self.terminal_bindings.bindings[index].revision.is_some() {
                self.prune_away(index)?;
                for &w in &showing {
                    if !self.terminal_bindings.bindings[index].away.contains(&w) {
                        self.terminal_viewport(index, w, w == selected)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn terminal_viewport(&mut self, index: usize, window: Value, selected: bool) -> Result<(), String> {
        let b = &self.terminal_bindings.bindings[index];
        let (buffer, cursor, screen) = (b.buffer, b.cursor_byte, b.screen_start_byte);
        let w = self.window(window)?;
        let rows = (w.height / self.window_state.line.max(1)).saturating_sub(1).max(1) as usize;
        let (start_marker, point_marker) = (w.start, w.point);
        let start = self.marker_byte(self.marker(start_marker)?)?;
        let point = self.marker_byte(self.marker(point_marker)?)?;
        let Object::Buffer(text) = self.object(buffer)? else { return Ok(()) };
        let Ok(grid) = text.slice(ByteOffset(screen)..ByteOffset(cursor)) else { return Ok(()) };
        let wanted = screen + viewport_start(&grid, 0, grid.len(), rows);
        let position = |byte| -> Result<Value, String> { Value::integer(text.char_of_byte(ByteOffset(byte))?.0 as i64 + 1) };
        let (wanted_start, wanted_point) = (position(wanted)?, position(cursor)?);
        if start != Some(wanted) {
            self.set_marker_object(start_marker, wanted_start, buffer)?;
        }
        if !selected && point != Some(cursor) {
            self.set_marker_object(point_marker, wanted_point, buffer)?;
        }
        Ok(())
    }

    pub(crate) fn window_place(&mut self, window: Value, buffer: Value, selected: bool) -> Result<Option<(usize, usize)>, String> {
        let w = self.window(window)?;
        let (start_marker, point_marker) = (w.start, w.point);
        let start = self.marker_byte(self.marker(start_marker)?)?;
        let point = if selected {
            match self.object(buffer)? {
                Object::Buffer(text) => Some(text.point.0),
                _ => None,
            }
        } else {
            self.marker_byte(self.marker(point_marker)?)?
        };
        Ok(start.zip(point).map(|(start, point)| (point, start)))
    }

    /// Mark away any window showing a normal-screen terminal whose point left
    /// the cursor or whose start left the grid.
    pub(crate) fn terminal_track(&mut self) -> Result<(), String> {
        if self.terminal_bindings.is_empty() {
            return Ok(());
        }
        let selected = self.selected_window_value()?;
        for index in 0..self.terminal_bindings.len() {
            let b = &self.terminal_bindings.bindings[index];
            if b.revision.is_none() || b.alternate {
                continue;
            }
            let (buffer, cursor, screen) = (b.buffer, b.cursor_byte, b.screen_start_byte);
            let line = match self.object(buffer)? {
                Object::Buffer(text) if screen <= cursor && cursor <= text.len_bytes() => {
                    text.newline_before(cursor, screen).map_or(screen, |i| i + 1)
                }
                _ => continue,
            };
            for w in self.terminal_windows(buffer)? {
                if self.terminal_bindings.bindings[index].away.contains(&w) {
                    continue;
                }
                let Some((point, start)) = self.window_place(w, buffer, w == selected)? else { continue };
                if point != cursor || start < screen || start > line.max(screen) {
                    self.terminal_bindings.bindings[index].away.push(w);
                }
            }
        }
        Ok(())
    }

    /// Make WINDOW follow binding INDEX again at once.
    pub(crate) fn terminal_snap(&mut self, index: usize, window: Value) -> Result<(), String> {
        self.terminal_bindings.bindings[index].away.retain(|&w| w != window);
        let b = &self.terminal_bindings.bindings[index];
        if b.revision.is_none() || self.window(window)?.buffer != b.buffer {
            return Ok(());
        }
        let (buffer, cursor) = (b.buffer, b.cursor_byte);
        let selected = window == self.selected_window_value()?;
        self.terminal_viewport(index, window, selected)?;
        if selected {
            let Object::Buffer(text) = self.object_mut(buffer)? else { return Ok(()) };
            let accessible = text.accessible();
            if text.char_of_byte(ByteOffset(cursor)).is_ok() {
                text.point = ByteOffset(cursor.clamp(accessible.start.0, accessible.end.0));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::viewport_start;

    #[test]
    fn viewport_keeps_the_cursor_row_on_the_last_line() {
        let text = "old\nr0\nr1\nr2\nr3";
        let (screen, cursor) = (4, text.len());
        assert_eq!(viewport_start(text, screen, cursor, 5), screen);
        assert_eq!(viewport_start(text, screen, cursor, 4), screen);
        assert_eq!(&text[viewport_start(text, screen, cursor, 2)..], "r2\nr3");
        assert_eq!(&text[viewport_start(text, screen, cursor, 1)..], "r3");
    }
}

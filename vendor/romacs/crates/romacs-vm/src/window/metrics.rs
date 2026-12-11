//! Window display metrics, body/text size queries, fringes/bands/scroll-bars,
//! visibility checks, and pixel hit-testing on the `Windows` surface.
use romacs_core::window_geometry::{self, BodyWidthSpec, Part, Rect, WindowPartMetrics};

use super::{Out, SELECTED, Windows, internal};
use crate::{Value, data::Object, prim::Fault};

/// A live window as the display iterator sees it, in columns but for
/// the mode line's pixels and the frame's character size.
#[derive(Clone)]
pub(crate) struct TextArea {
    pub window: Value,
    pub buffer: Value,
    pub columns: i64,
    pub left_margin: i64,
    pub right_margin: i64,
    /// The columns `init_iterator` hides at each line's left
    /// (`first_visible_x`): `min_hscroll` under `auto-hscroll-mode`
    /// `current-line`, else the hscroll.
    pub first_visible: i64,
    pub mode_line: i64,
    /// Its pane header's pixels, GNU's tab line, above the header line.
    pub tab_line: i64,
    pub header_line: i64,
    pub column: i64,
    pub line: i64,
    /// A host has laid the frame out and measures for it (VM2-WTPS1):
    /// then `mode_line` is the host's band, and these are the text area's
    /// pixel width and height and its vertical scroll.
    pub hosted: bool,
    pub body_width: i64,
    /// The right fringe's pixels, where a window-system frame shows the
    /// continuation and truncation indicators instead of glyphs.
    pub right_fringe: i64,
    pub body_height: i64,
    pub vscroll: i64,
}

/// A pixel of a frame in one of its windows: the window, the part there,
/// and X, Y from its top left.
pub(crate) struct Place {
    pub window: Value,
    pub part: Part,
    pub x: i64,
    pub y: i64,
}

impl Windows<'_> {
    /// GNU window.c:4492 `force-window-update`.
    pub(crate) fn force_window_update(&mut self, object: Value) -> Out {
        self.vm.ensure_windows().map_err(internal)?;
        if object == Value::NIL {
            self.vm.display_state.free_realized_faces();
            return Ok(Value::TRUE);
        }
        if let Some(Object::Window(w)) = self.vm.object_if(object) && w.live() {
            let id = w.id;
            self.vm.display_state.repaint_window(id);
            return Ok(Value::TRUE);
        }
        let buffer = match self.vm.buffer_name_text(object) {
            Some(name) => self.vm.named_buffer(&name).unwrap_or(Value::NIL),
            None => object,
        };
        if !matches!(self.vm.object_if(buffer), Some(Object::Buffer(b)) if b.state.live) { return Ok(Value::NIL); }
        let selected = self.vm.window_root_peek(SELECTED);
        let (_, windows) = self.candidates(selected, Value::TRUE, Value::TRUE)?;
        let ids: Vec<u64> = windows.into_iter().filter_map(|w| self.get(w).ok().filter(|w| w.live() && w.buffer == buffer).map(|w| w.id)).collect();
        for &id in &ids { self.vm.display_state.repaint_window(id); }
        Ok(if ids.is_empty() { Value::NIL } else { Value::TRUE })
    }

    /// GNU dispnew.c:3252 `redraw-display`: clear and redisplay every frame.
    pub(crate) fn redraw_display(&mut self) -> Out {
        self.vm.display_state.free_realized_faces();
        Ok(Value::NIL)
    }

    /// Decorations VM2 does not draw: scroll bars are 0 pixels.
    pub(crate) fn live_zero(&mut self, window: Value) -> Out {
        self.live(window)?;
        Self::int(0)
    }

    /// window.c:1242/1251: a live WINDOW's right (SIDE 0) or bottom divider.
    pub(crate) fn window_divider_width(&mut self, window: Value, side: usize) -> Out {
        let w = self.live(window)?;
        Self::int(i64::from(self.vm.window_dividers(w).map_err(internal)?[side]))
    }

    /// window.c:1215 `WINDOW_MODE_LINE_HEIGHT`.
    pub(crate) fn window_mode_line_height(&mut self, window: Value) -> Out {
        let w = self.live(window)?;
        let wants = self.vm.window_wants_mode_line(w).map_err(internal)?;
        Self::int(if wants { i64::from(self.vm.window_state.line) } else { 0 })
    }

    /// window.c:1233 `WINDOW_TAB_LINE_HEIGHT`: a pane header's pixels.
    pub(crate) fn window_tab_line_height(&mut self, window: Value) -> Out {
        let w = self.live(window)?;
        Self::int(i64::from(self.vm.window_tab_line_height(w).map_err(internal)?))
    }

    /// The header line `window_wants_header_line` (window.c:6067) gives W.
    pub(crate) fn header_line_format(&mut self, w: Value) -> std::result::Result<Value, Fault> {
        let w = self.live(w)?;
        let mode_line = self.vm.window_wants_mode_line(w).map_err(internal)?;
        self.header_line_format_beside(w, mode_line)
    }

    /// `header_line_format` for W, whose mode line `mode_line` says it
    /// wants: none while its pane header shows the header line on its
    /// right (`HeaderPlacement::EmbedHeaderLine`), which the band's room
    /// goes back to the body for, nor in a full-bleed floating pane
    /// (`HeaderPlacement::FloatUnfocused`).
    pub(crate) fn header_line_format_beside(&mut self, w: Value, mode_line: bool) -> std::result::Result<Value, Fault> {
        use crate::window::HeaderPlacement;
        let format = self.vm.raw_header_line_format(w).map_err(internal)?;
        let tab = self.vm.window_tab_line_height(w).map_err(internal)?;
        match self.vm.window_header_placement(w).map_err(internal)? {
            HeaderPlacement::FloatUnfocused => return Ok(Value::NIL),
            HeaderPlacement::EmbedHeaderLine if tab > 0 => return Ok(Value::NIL),
            _ => {}
        }
        let line = self.vm.window_state.line;
        let tall = self.get(w)?.height > tab + if mode_line { 2 * line } else { line };
        Ok(if tall { format } else { Value::NIL })
    }

    /// `WINDOW_HEADER_LINE_HEIGHT` (window.h).
    pub(crate) fn window_header_line_height(&mut self, window: Value) -> Out {
        let w = self.live(window)?;
        let mode_line = self.vm.window_wants_mode_line(w).map_err(internal)?;
        Self::int(self.header_line_pixels(w, mode_line)?)
    }

    fn header_line_pixels(&mut self, w: Value, mode_line: bool) -> std::result::Result<i64, Fault> {
        if self.header_line_format_beside(w, mode_line)? == Value::NIL { return Ok(0); }
        Ok(i64::from(if self.vm.display_state.hosted && self.vm.has_layout_host() {
            self.vm.host_band_height(w, true).map_err(internal)?
        } else {
            self.vm.window_state.line
        }))
    }

    /// The refusal for a question about what a host has laid out, when no
    /// host layout is attached to answer it (VM2-POSVIS1).
    pub(crate) fn displayed_window(caller: &str) -> Fault {
        internal(format!("VM2 {caller} in a displayed window is unsupported"))
    }

    /// `Fpos_visible_in_window_p`'s checks before `pos_visible_p`.
    pub(crate) fn pos_visible(&mut self, pos: Value, window: Value, caller: &str) -> std::result::Result<Option<(Value, i64, i64)>, Fault> {
        let w = self.live(window)?;
        let posint = self.decode_visible_pos(pos, w)?;
        let (start, buffer) = { let x = self.get(w)?; (x.start, x.buffer) };
        let top = self.vm.marker_position_value(start).map_err(internal)?.as_integer().map_err(internal)?;
        let (begv, zv) = self
            .vm
            .text(buffer)
            .and_then(crate::text_access::TextRef::bounds)
            .map_err(internal)?;
        if posint.is_some_and(|p| p < top || p > zv) || top < begv || top > zv || !self.vm.display_state.hosted {
            return Ok(None);
        }
        if !self.vm.has_layout_host() { return Err(Self::displayed_window(caller)); }
        Ok(Some((w, posint.unwrap_or(-1), top)))
    }

    fn decode_visible_pos(&mut self, pos: Value, w: Value) -> std::result::Result<Option<i64>, Fault> {
        if pos == Value::TRUE {
            Ok(None)
        } else if pos == Value::NIL && w == self.vm.window_root_peek(SELECTED) {
            let index = self.vm.buffer_index().map_err(internal)?;
            Ok(Some(self.vm.text_at(index).and_then(crate::text_access::TextRef::pt).map_err(internal)?))
        } else if pos == Value::NIL {
            let point = self.get(w)?.point;
            Ok(Some(self.vm.marker_position_value(point).map_err(internal)?.as_integer().map_err(internal)?))
        } else {
            Ok(Some(match self.vm.object_if(pos) {
                Some(Object::Marker(_)) => {
                    let at = self.vm.marker_position_value(pos).map_err(internal)?;
                    at.as_integer().map_err(|_| internal("Marker does not point anywhere".into()))?
                }
                Some(Object::Bignum(n)) => if n.sign() == num_bigint::Sign::Minus { i64::MIN } else { i64::MAX },
                _ => pos.as_integer().map_err(|_| Fault::Wrong("integer-or-marker-p", pos))?,
            }))
        }
    }

    /// `Fwindow_end` (window.c:1782) for WINDOW.
    pub(crate) fn window_end(&mut self, window: Value) -> std::result::Result<(Value, i64, i64), Fault> {
        let w = self.live(window)?;
        let (start, buffer, distance) = { let x = self.get(w)?; (x.start, x.buffer, x.end_distance as i64) };
        let top = self.vm.marker_position_value(start).map_err(internal)?.as_integer().map_err(internal)?;
        self.vm.mirror_shown(buffer).map_err(internal)?;
        let b = self.vm.shown_text(buffer).map_err(internal)?;
        let accessible = b.accessible();
        let char_at = |byte| b.char_of_byte(byte).map(|c| c.0 as i64 + 1).map_err(internal);
        let (begv, zv) = (char_at(accessible.start)?, char_at(accessible.end)?);
        Ok((w, b.len_chars() as i64 + 1 - distance, top.clamp(begv, zv)))
    }

    /// `decode_live_window` and what xdisp.c `init_iterator` reads of the window.
    pub(crate) fn text_area(&mut self, window: Value, caller: &str) -> std::result::Result<TextArea, Fault> {
        let w = self.live(window)?;
        let hosted = self.vm.display_state.hosted;
        if hosted && !self.vm.has_layout_host() { return Err(Self::displayed_window(caller)); }
        let buffer = self.get(w)?.buffer;
        self.vm.mirror_shown(buffer).map_err(internal)?;
        let wants_mode_line = self.vm.window_wants_mode_line(w).map_err(internal)?;
        let mut mode_line = if wants_mode_line { i64::from(self.vm.window_state.line) } else { 0 };
        if hosted && mode_line != 0 {
            mode_line = i64::from(self.vm.host_band_height(w, false).map_err(internal)?);
        }
        let header_line = self.header_line_pixels(w, wants_mode_line)?;
        let tab_line = i64::from(self.vm.window_tab_line_height(w).map_err(internal)?);
        let (column, line) = (i64::from(self.vm.window_state.column), i64::from(self.vm.window_state.line));
        let fringes = self.vm.window_fringe_widths(w).map_err(internal)?;
        let [right_divider, bottom_divider] = self.vm.window_dividers(w).map_err(internal)?.map(i64::from);
        let buffer = self.get(w)?.buffer;
        let current_line = self.vm.hscrolls_current_line(w, buffer).map_err(internal)?;
        let x = self.get(w)?;
        let first_visible = if current_line { x.min_hscroll } else { x.hscroll };
        let width = i64::from(x.width);
        let body_width = (width - i64::from(x.left_margin + x.right_margin) * column - i64::from(fringes[0] + fringes[1]) - right_divider).max(0);
        let body_height = (i64::from(x.height) - mode_line - tab_line - header_line - bottom_divider).max(0);
        Ok(TextArea {
            window: w,
            buffer: x.buffer,
            columns: width / column,
            left_margin: i64::from(x.left_margin),
            right_margin: i64::from(x.right_margin),
            first_visible,
            mode_line,
            tab_line,
            header_line,
            column,
            line,
            hosted,
            body_width,
            body_height,
            right_fringe: i64::from(fringes[1]),
            vscroll: i64::from(x.vscroll_px),
        })
    }

    /// window.c:1017/1029: WINDOW's left column or top line.
    pub(crate) fn window_char_edge(&mut self, window: Value, top: bool) -> Out {
        let w = self.valid(window)?;
        let x = self.get(w)?;
        let (column, line) = (self.vm.window_state.column.max(1), self.vm.window_state.line.max(1));
        Value::integer(i64::from(if top { x.y / line } else { x.x / column })).map_err(internal)
    }

    /// window.c `Fwindow_scroll_bars`: `(nil 0 t nil 0 t nil)`.
    pub(crate) fn window_scroll_bars(&mut self, window: Value) -> Out {
        self.live(window)?;
        let zero = Value::integer(0).map_err(internal)?;
        Ok(self.vm.list_value(&[Value::NIL, zero, Value::TRUE, Value::NIL, zero, Value::TRUE, Value::NIL]))
    }

    pub(crate) fn window_pixel_edge(&mut self, window: Value, top: bool) -> Out {
        let w = self.valid(window)?;
        let x = self.get(w)?;
        Value::integer(i64::from(if top { x.y } else { x.x })).map_err(internal)
    }

    pub(crate) fn window_body_size(&mut self, window: Value, pixelwise: Value, width: bool) -> Out {
        let w = self.live(window)?;
        let (column, line) = (i64::from(self.vm.window_state.column), i64::from(self.vm.window_state.line));
        let remap = pixelwise == self.vm.intern("remap");
        if remap {
            let slot = self.vm.slot("face-remapping-alist");
            let alist = self.vm.variable_value(slot).map_err(internal)?;
            if alist != Value::NIL && alist != Value::UNBOUND {
                return Err(Fault::Error("VM2 window body sizes in remapped face characters are unsupported".into()));
            }
        }
        let px = self.text_area_pixels(w, width, true)?;
        let chars = pixelwise == Value::NIL || remap;
        Self::int((if chars { px / if width { column } else { line } } else { px }).max(0))
    }

    /// `Fwindow_text_width` and `Fwindow_text_height` (window.c:7459, 7481).
    pub(crate) fn window_text_size(&mut self, window: Value, pixelwise: Value, width: bool) -> Out {
        let w = self.live(window)?;
        let unit = i64::from(if width { self.vm.window_state.column } else { self.vm.window_state.line }).max(1);
        let px = self.text_area_pixels(w, width, false)?;
        Self::int((if pixelwise == Value::NIL { px / unit } else { px }).max(0))
    }

    /// W's text area in pixels.
    pub(crate) fn text_area_pixels(&mut self, w: Value, width: bool, border: bool) -> std::result::Result<i64, Fault> {
        if width {
            let (win_rect, margins) = {
                let x = self.get(w)?;
                (Rect::new(x.x, x.y, x.width, x.height), [x.left_margin, x.right_margin])
            };
            let root = self.vm.root_of(w).map_err(internal)?;
            let root_rect = self.vm.window(root).ok().map(|r| Rect::new(r.x, r.y, r.width, r.height));
            let fringes = self.vm.window_fringe_widths(w).map_err(internal)?;
            let [right_divider, _] = self.vm.window_dividers(w).map_err(internal)?;
            Ok(window_geometry::body_width_pixels(BodyWidthSpec {
                window: win_rect,
                root: root_rect,
                margins,
                fringes,
                right_divider,
                column: self.vm.window_state.column,
                count_border: border,
                window_system: self.vm.window_system_open(),
            }))
        } else {
            let wants_mode_line = self.vm.window_wants_mode_line(w).map_err(internal)?;
            let mode_line = if wants_mode_line { i64::from(self.vm.window_state.line) } else { 0 };
            let header_line = self.header_line_pixels(w, wants_mode_line)?;
            let tab_line = i64::from(self.vm.window_tab_line_height(w).map_err(internal)?);
            let [_, bottom_divider] = self.vm.window_dividers(w).map_err(internal)?;
            Ok(window_geometry::body_height_pixels(self.get(w)?.height, mode_line, tab_line, header_line, bottom_divider))
        }
    }

    /// window.c:8639: `(LEFT RIGHT OUTSIDE-MARGINS PERSISTENT)`.
    pub(crate) fn window_fringes(&mut self, window: Value) -> Out {
        let w = self.live(window)?;
        let [left, right] = self.vm.window_fringe_widths(w).map_err(internal)?;
        let x = self.get(w)?;
        let flag = |b: bool| if b { Value::TRUE } else { Value::NIL };
        let (outside, persistent) = (flag(x.fringes_outside_margins), flag(x.fringes_persistent));
        let (l, r) = (Self::int(i64::from(left))?, Self::int(i64::from(right))?);
        Ok(self.vm.list_value(&[l, r, outside, persistent]))
    }

    /// `set_window_fringes` (window.c:8544) on a live WINDOW.
    pub(crate) fn set_window_fringes(&mut self, window: Value, left: Value, right: Value, outside: Value, persistent: Value) -> Out {
        let w = self.live(window)?;
        Ok(if self.vm.set_window_fringes(w, [left, right], outside != Value::NIL, Some(persistent != Value::NIL)).map_err(internal)? { Value::TRUE } else { Value::NIL })
    }

    /// GNU window.c:2048 (`Vm::window_line_height`).
    pub(crate) fn window_line_height(&mut self, line: Value, window: Value) -> Out {
        let window = self.live(window)?;
        let bands = ["tab-line", "header-line", "mode-line"].map(|name| self.vm.intern(name));
        if line != Value::NIL && line.integer_value().is_none() && !bands.contains(&line) { return Err(Fault::Wrong("fixnump", line)); }
        // A pane header is GNU's tab line: its height, at the window's top.
        if line == bands[0] {
            let height = self.vm.window_tab_line_height(window).map_err(internal)?;
            if height == 0 { return Ok(Value::NIL); }
            let (h, zero) = (Self::int(i64::from(height))?, Self::int(0)?);
            return Ok(self.vm.list_value(&[h, zero, zero, zero]));
        }
        self.vm.window_line_height(line, window).map_err(Fault::Error)
    }

    /// `read_minibuf_unwind`'s `resize_mini_window` (minibuf.c:1197).
    pub(crate) fn resize_mini_window_now(&mut self) -> Out {
        self.vm.ensure_windows().map_err(internal)?;
        let changed = self.vm.resize_mini_window_now().map_err(internal)?;
        if changed { self.vm.display_state.version += 1; }
        Ok(if changed { Value::TRUE } else { Value::NIL })
    }

    /// window.c `Fresize_mini_window_internal`.
    pub(crate) fn resize_mini_window_internal(&mut self, window: Value) -> Out {
        self.vm.ensure_windows().map_err(internal)?;
        self.vm.resize_mini_window_internal(window).map_err(Fault::Error)?;
        self.vm.display_state.version += 1;
        Ok(Value::TRUE)
    }

    /// The frame of `frame_or_window` and pixel `(x, y)` there (`Fposn_at_x_y`).
    pub(crate) fn pixel_of(&mut self, frame_or_window: Value, x: i64, y: i64, text: bool) -> std::result::Result<(Value, i64, i64), Fault> {
        if frame_or_window != Value::NIL && !matches!(self.vm.object_if(frame_or_window), Some(Object::Window(_))) {
            self.live_frame(frame_or_window)?;
            return Ok((frame_or_window, x, y));
        }
        let window = self.live(frame_or_window)?;
        let [left_fringe, _] = self.vm.window_fringe_widths(window).map_err(internal)?.map(i64::from);
        let column = i64::from(self.vm.window_state.column);
        let w = self.get(window)?;
        let left = if text { left_fringe + i64::from(w.left_margin) * column } else { 0 };
        let (frame, at) = (w.frame, (x + i64::from(w.x) + left, y + i64::from(w.y)));
        let border = self.frame_border(frame)?;
        Ok((frame, at.0 + border, at.1 + border))
    }

    /// Where WINDOW's fringe, then its margin, start on its left and on its
    /// right, in pixels from its left edge.
    pub(crate) fn side_edges(&mut self, window: Value, area: &TextArea) -> std::result::Result<[[i64; 2]; 2], Fault> {
        let fringes = self.vm.window_fringe_widths(window).map_err(internal)?.map(i64::from);
        let outside = self.get(window)?.fringes_outside_margins;
        let margins = [area.left_margin * area.column, area.right_margin * area.column];
        Ok(window_geometry::side_edges(fringes, margins, area.body_width, outside))
    }

    /// `window_from_coordinates` (window.c): the window of live FRAME holding
    /// pixel `(x, y)`, and the part of it there; none between or past them.
    pub(crate) fn at_pixel(&mut self, frame: Value, x: i64, y: i64, caller: &str) -> std::result::Result<Option<Place>, Fault> {
        let border = self.frame_border(frame)?;
        let (x, y) = (x - border, y - border);
        let mut leaves = vec![];
        self.frame_windows(frame, &mut leaves)?;
        for window in leaves {
            let w = self.get(window)?;
            let (left, top, width, height) = (i64::from(w.x), i64::from(w.y), i64::from(w.width), i64::from(w.height));
            let outside = w.fringes_outside_margins;
            if !(left..left + width).contains(&x) || !(top..top + height).contains(&y) { continue; }
            let area = self.text_area(window, caller)?;
            let fringes = self.vm.window_fringe_widths(window).map_err(internal)?.map(i64::from);
            let dividers = self.vm.window_dividers(window).map_err(internal)?.map(i64::from);
            let (x, y) = (x - left, y - top);
            // An unfocused `float` pane's corner pill is its tab line.
            if let Some((x, y)) = self.vm.float_pill_at(window, x, y).map_err(internal)? { return Ok(Some(Place { window, part: Part::TabLine, x, y })); }
            let part = window_geometry::part_at(
                WindowPartMetrics {
                    width,
                    height,
                    body_width: area.body_width,
                    mode_line: area.mode_line,
                    tab_line: area.tab_line,
                    header_line: area.header_line,
                    margins_px: [area.left_margin * area.column, area.right_margin * area.column],
                    fringes,
                    dividers,
                    fringes_outside_margins: outside,
                },
                x,
                y,
            );
            return Ok(Some(Place { window, part, x, y }));
        }
        Ok(None)
    }
}

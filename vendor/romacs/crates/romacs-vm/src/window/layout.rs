//! Window layout publication, frame geometry planning, mini-window resizing,
//! and VM-level fringe/divider/mode-line/pane-header queries.
use romacs_core::window_geometry::{self, CellSize, PlanNode, Rect, SplitAxis, TopFrameChrome};

use super::{HeaderPlacement, ROOT, placement::{self, PaneWant}};
use crate::{Result, Value, Vm, coordinates, data::Object, known::Known};

struct TopFrameLayout {
    bands: window_geometry::TopFrameBands,
    geometry: Vec<(Value, u32, u32, u32, u32)>,
}

impl Vm {
    /// `read_minibuf_unwind` (minibuf.c:1197): leaving the outermost
    /// minibuffer gives the mini-window back the height its display takes
    /// now, before the command goes on. True when the height changed and
    /// the frame was laid out again.
    pub(crate) fn resize_mini_window_now(&mut self) -> Result<bool> {
        let root = self.selected_top_frame();
        let mini = self.frame(root)?.minibuffer;
        if !self.resize_mini_window(root, mini)? { return Ok(false); }
        let geometry = self.top_geometry(root)?;
        self.refit_mini_window(root, geometry.width, geometry.height)?;
        Ok(true)
    }

    /// window.c `Fresize_mini_window_internal`: give mini-window WINDOW the
    /// height `window--resize-mini-window` prepared (its new pixel size)
    /// while it and the root window's prepared size still fill their height.
    pub(crate) fn resize_mini_window_internal(&mut self, window: Value) -> Result<()> {
        let w = self.decode_window(window, true, false)?;
        let frame = self.window(w)?.frame;
        let (minibuffer, root) = { let f = self.frame(frame)?; (f.minibuffer, f.root) };
        if minibuffer != w { return Err("Not a valid minibuffer window".into()); }
        if root == w { return Err("Cannot resize a minibuffer-only frame".into()); }
        let (r, m) = (self.window(root)?, self.window(w)?);
        let Some(lines) = window_geometry::resize_mini_window_lines(
            r.height,
            m.height,
            r.new_pixel,
            m.new_pixel,
            self.window_state.line,
        ) else {
            return Err("Cannot resize mini window".into());
        };
        if !self.prepared_check(root, false, Value::NIL)? {
            return Err("Cannot resize mini window".into());
        }
        let top = self.top_frame(frame);
        self.top_geometry_mut(top)?.mini_lines = lines;
        let geometry = self.top_geometry(top)?;
        self.refit_mini_window(top, geometry.width, geometry.height)
    }

    /// Lay out again after top-level frame ROOT's mini-window's height
    /// changed: a hosted mini-window's hosting frame takes its new height,
    /// else ROOT's windows, WIDTH by HEIGHT, make room for it.
    fn refit_mini_window(&mut self, root: Value, width: u32, height: u32) -> Result<()> {
        match self.minibuffer_host(root) {
            Some(frame) => self.refit_minibuffer_host(frame),
            None => self.set_top_frame_geometry(root, width, height, self.window_state.line, self.window_state.column),
        }
    }

    /// Freeze the leaf publications of the top-level frame whose id is
    /// FRAME, laid out WIDTH by HEIGHT, using stable scalar IDs across
    /// collecting mode-line eval (the frame too is named by its id).
    pub(crate) fn frame_window_snapshots(
        &mut self,
        frame: u64,
        width: u32,
        height: u32,
    ) -> Result<Vec<romacs_layout_input::PlacedWindowSnapshot>> {
        // REENTRY(resize_root_window, clean): its size is plain; the root window is read again from the frame after it
        self.resize_root_window(frame, width, height)?;
        let root = self.frame_of_id(frame)?;
        self.set_top_frame_geometry(root, width, height, self.window_state.line, self.window_state.column)?;
        let mut ids = vec![];
        self.frame_window_ids(root, &mut ids)?;
        let mini = self.frame(root)?.minibuffer;
        let own = self.owns_minibuffer(root)?;
        // Redisplay sizes the mini-window to its display before laying out.
        if own && self.resize_mini_window(root, mini)? { self.refit_mini_window(root, width, height)?; }
        self.reconcile_terminal_geometry()?;
        // Painted inside the internal border (frame.h:1796).
        let border = self.host_border(self.frame_of_id(frame)?);
        let outcome = self.snapshot_leaves(ids, self.owner_turns.publish_busy).map(|mut leaves| {
            for placed in &mut leaves { placed.x += border; placed.y += border; }
            leaves
        });
        self.display_state.width = width;
        self.display_state.height = height;
        outcome
    }

    /// GNU `WINDOW_LEFT_FRINGE_WIDTH` and `WINDOW_RIGHT_FRINGE_WIDTH`
    /// (window.h): V's own widths, else its frame's; none on a frame
    /// without a window system (`fringes_shown`).
    pub(crate) fn window_fringe_widths(&self, v: Value) -> Result<[u32; 2]> {
        if !self.fringes_shown() { return Ok([0, 0]); }
        let w = self.window(v)?;
        let shown_in = match self.minibuffer_host(self.top_frame(w.frame)) { Some(host) if w.mini => host, _ => w.frame };
        let frame = self.frame(shown_in).map_or([0, 0], |f| f.fringes);
        Ok([w.fringes[0].unwrap_or(frame[0]), w.fringes[1].unwrap_or(frame[1])])
    }

    /// `set_window_fringes` (window.c:8544): WIDTHS take effect when the text
    /// area keeps `MIN_SAFE_WINDOW_PIXEL_WIDTH`; OUTSIDE always does; and
    /// PERSISTENT, when given, unless the widths failed.
    pub(crate) fn set_window_fringes(&mut self, v: Value, widths: [Value; 2], outside: bool, persistent: Option<bool>) -> Result<bool> {
        if !self.fringes_shown() { return Ok(false); }
        let new = widths.map(|width| width.integer_value().and_then(|n| u32::try_from(n).ok()));
        let frame = { let w = self.window(v)?; self.frame(w.frame).map_or([0, 0], |f| f.fringes) };
        let column = self.window_state.column;
        let w = self.window_mut(v)?;
        let update = window_geometry::evaluate_fringe_update(
            w.width,
            [w.left_margin, w.right_margin],
            w.fringes,
            new,
            frame,
            column,
        );
        let mut changed = false;
        if update.fits {
            w.fringes = new;
            changed = update.widths_changed;
            if let Some(persistent) = persistent { w.fringes_persistent = persistent; }
        }
        if outside != w.fringes_outside_margins {
            w.fringes_outside_margins = outside;
            changed = true;
        }
        if changed { w.end_valid = false; }
        Ok(changed)
    }

    /// The pixels of V left and right of its text area: its margins and
    /// fringes, and its right divider.
    pub(crate) fn window_text_insets(&self, v: Value) -> Result<[u32; 2]> {
        let fringes = self.window_fringe_widths(v)?;
        let [divider, _] = self.window_dividers(v)?;
        let w = self.window(v)?;
        Ok(window_geometry::text_insets(
            [w.left_margin, w.right_margin],
            fringes,
            divider,
            self.window_state.column,
        ))
    }

    /// GNU `WINDOW_RIGHT_DIVIDER_WIDTH` and `WINDOW_BOTTOM_DIVIDER_WIDTH`
    /// (window.h:707-718) of V.
    pub(crate) fn window_dividers(&self, v: Value) -> Result<[u32; 2]> {
        let w = self.window(v)?;
        let Ok(f) = self.frame(w.frame) else { return Ok([0, 0]) };
        let root = self.window(f.root)?;
        Ok(window_geometry::window_dividers(
            Rect::new(w.x, w.y, w.width, w.height),
            Rect::new(root.x, root.y, root.width, root.height),
            w.mini,
            f.parent != Value::NIL,
            f.dividers,
        ))
    }

    /// Top-level frame ROOT's internal border (`internal-border-width`),
    /// between its native edges and its text area (frame.h:1796-1814).
    pub(crate) fn host_border(&self, root: Value) -> u32 {
        self.frame(root).map_or(0, |f| f.border)
    }

    /// Top-level frame ROOT's text area for a native WIDTH by HEIGHT, its
    /// tab bar included: what GNU's window coordinates span.
    fn host_inner(&self, root: Value, width: u32, height: u32) -> Option<(u32, u32)> {
        window_geometry::frame_inner_size(width, height, self.host_border(root))
    }

    /// The live windows IDS name, frozen and placed in their frame. Lisp
    /// run by one window's redisplay may delete a later one, or its own.
    pub(crate) fn snapshot_leaves(&mut self, ids: Vec<u64>, busy_badge: bool) -> Result<Vec<romacs_layout_input::PlacedWindowSnapshot>> {
        let mut snapshots = vec![];
        for id in ids {
            let Some((v, (x, y, width, height))) = self.shown_leaf(id)? else { continue };
            let buffer_id = if busy_badge {
                let window = self.window(v)?;
                let (buffer, mini) = (window.buffer, window.mini);
                if mini { None } else { self.busy_buffer_id(buffer) }
            } else {
                None
            };
            match self.snapshot_window(v, width, height) {
                Ok(snapshot) => snapshots.push(romacs_layout_input::PlacedWindowSnapshot { x, y, snapshot, buffer_id }),
                Err(_) if self.live_window(id).is_none() => {}
                Err(error) => return Err(error),
            }
        }
        Ok(snapshots)
    }

    /// The live window whose id is ID: the kept window list, not a heap
    /// walk (`live_window_index`).
    pub(crate) fn live_window(&mut self, id: u64) -> Option<Value> {
        self.live_window_index(id).map(|i| Value::reference(i + 1, 0))
    }

    /// The live window ID as a frame snapshot shows it, with its text
    /// area's box `(x, y, width, height)`; None when it is gone or has no
    /// lines.
    pub(crate) fn shown_leaf(&mut self, id: u64) -> Result<Option<(Value, (u32, u32, u32, u32))>> {
        let Some(v) = self.live_window(id) else { return Ok(None) };
        if self.window(v)?.height == 0 { return Ok(None); }
        let insets = self.window_text_insets(v)?;
        let [_, below] = self.window_dividers(v)?;
        // Its pane header is painted over the top of its box, apart.
        let tab = self.window_tab_line_height(v)?;
        let w = self.window(v)?;
        let rect = window_geometry::text_area_rect(Rect::new(w.x, w.y, w.width, w.height), insets, below);
        Ok(Some((v, (rect.x, rect.y + tab, rect.width, rect.height.saturating_sub(tab)))))
    }

    /// The ids of the windows top-level frame ROOT's snapshot shows of its
    /// own, in its order: its leaves, then its mini-window unless a child
    /// frame hosts it or another frame's is borrowed.
    pub(crate) fn frame_window_ids(&mut self, root: Value, ids: &mut Vec<u64>) -> Result<()> {
        ids.clear();
        self.window_leaf_ids(self.frame(root)?.root, ids)?;
        if self.minibuffer_host(root).is_none() && self.owns_minibuffer(root)? {
            ids.push(self.window(self.frame(root)?.minibuffer)?.id);
        }
        Ok(())
    }

    /// The leaf ids of window V's subtree, in tree order.
    pub(crate) fn leaf_ids(&self, v: Value) -> Result<Vec<u64>> {
        let mut ids = vec![];
        self.window_leaf_ids(v, &mut ids)?;
        Ok(ids)
    }

    /// The index in `objects` of the live window whose id is ID.
    fn live_window_index(&mut self, id: u64) -> Option<usize> {
        self.referrers();
        let objects = &self.objects;
        self.referrers.as_ref().map_or(&[][..], |r| &r.windows).iter().copied()
            .find(|&i| matches!(&objects[i], Object::Window(w) if w.id == id && w.live()))
    }

    /// The selected frame's top-level frame's live windows in tree order,
    /// as `window-list` from its first window lists them.
    pub(crate) fn leaf_windows(&self) -> Result<Vec<Value>> {
        let mut out = vec![];
        self.window_leaves(self.window_root_peek(ROOT), &mut out)?;
        Ok(out)
    }

    /// The live windows under window V, in tree order, onto OUT.
    pub(crate) fn window_leaves(&self, v: Value, out: &mut Vec<Value>) -> Result<()> {
        let w = self.window(v)?;
        if w.live() { out.push(v); }
        for &c in &w.children { self.window_leaves(c, out)?; }
        Ok(())
    }

    /// WINDOW's text body in `(columns, rows)` with a one-line mini-window,
    /// or none while a child frame hosts it: the size it has whenever the
    /// mini-window is not grown, planned without changing any window.
    pub(crate) fn stable_window_body(&mut self, window: Value) -> Result<Option<(u16, u16)>> {
        let cell = CellSize { line: self.window_state.line, column: self.window_state.column };
        let frame = self.top_frame(self.window(window)?.frame);
        let native = self.top_geometry(frame)?;
        let Some((frame_width, frame_height)) = self.host_inner(frame, native.width, native.height) else { return Ok(None) };
        if cell.line == 0 || cell.column == 0 || frame_height < 2 * cell.line { return Ok(None); }
        let bands = window_geometry::plan_top_frame_bands(TopFrameChrome {
            inner_width: frame_width,
            inner_height: frame_height,
            cell,
            prev_line: self.window_state.line,
            mini_lines: 1,
            mini_reserved: native.mini_reserved,
            hosted_mini: self.minibuffer_host(frame).is_some(),
            tab_bar_lines: self.tab_bar_lines(frame),
        });
        let mut geometry = vec![];
        let root = self.frame(frame)?.root;
        let r = bands.root_rect;
        if self.plan_window_geometry(root, r.x, r.y, r.width, r.height, (bands.growth.0, 0), cell.line, cell.column, &mut geometry).is_err() {
            return Ok(None);
        }
        let Some(&(_, _, _, width, height)) = geometry.iter().find(|g| g.0 == window) else { return Ok(None) };
        let insets = self.window_text_insets(window)?;
        let [_, below] = self.window_dividers(window)?;
        let height = height.saturating_sub(self.window_tab_line_height(window)?);
        Ok(Some(window_geometry::stable_body_cells(width, height, insets, below, !self.headers_own_mode_line(window), cell)))
    }

    /// GNU `window-normal-size` of V along an axis, when it is a number.
    fn normal_size(&self, v: Value, horizontal: bool) -> Result<Option<f64>> {
        let w = self.window(v)?;
        let normal = if horizontal { w.normal_cols } else { w.normal_lines };
        Ok(match self.object_if(normal) {
            Some(Object::Float(f)) => Some(*f),
            _ => normal.as_integer().ok().map(|n| n as f64),
        })
    }

    /// The leaf ids of window V's subtree, in tree order, onto OUT.
    pub(crate) fn window_leaf_ids(&self, v: Value, out: &mut Vec<u64>) -> Result<()> {
        let w = self.window(v)?;
        if w.live() {
            out.push(w.id);
        } else {
            for &c in &w.children {
                self.window_leaf_ids(c, out)?;
            }
        }
        Ok(())
    }

    /// After a change to FRAME's fringes, dividers, border or bars: every
    /// window of its top-level frame has a stale layout, and that frame's
    /// windows are placed again at once.
    pub(crate) fn frame_changed(&mut self, frame: Value) -> Result<()> {
        let root = self.top_frame(frame);
        let mut leaves = vec![];
        self.window_leaves(self.frame(root)?.root, &mut leaves)?;
        for v in leaves {
            self.window_mut(v)?.end_valid = false;
        }
        self.display_state.version += 1;
        let height = self.top_geometry(root)?.height;
        if self.window_state.line > 0 && self.window_state.column > 0 && height > 0 {
            self.relayout_top_frame(root)?;
        }
        Ok(())
    }

    /// Top-level frame ROOT's tab bar lines, none on a frame without a
    /// window system; each is the frame's line tall.
    pub(crate) fn tab_bar_lines(&self, root: Value) -> u32 {
        if !self.window_system_open() { return 0; }
        self.frame(root).map_or(0, |f| f.tab_bar_lines)
    }

    /// Whether the pane headers own WINDOW's mode line (VM2-PANE-HEADER):
    /// a root-frame window draws none of its own while its frame shows pane
    /// headers, even where a header line takes its header's place.
    pub(crate) fn headers_own_mode_line(&self, window: Value) -> bool {
        let Ok(w) = self.window(window) else { return false };
        !w.mini && self.frame(w.frame).is_ok_and(|f| f.parent == Value::NIL && f.pane_header.style != crate::frame::PaneHeaderStyle::None)
    }

    /// Where WINDOW's pane header and header line go
    /// (`placement::pane_header_placement`): `Legacy` for a mini-window, a
    /// dead window and a child frame's, else as its frame's pane header
    /// parameters and its buffer's `romacs-pane-header` say.
    pub(crate) fn window_header_placement(&mut self, window: Value) -> Result<HeaderPlacement> {
        let Ok(w) = self.window(window) else { return Ok(HeaderPlacement::Legacy) };
        let (frame, buffer, mini, live) = (w.frame, w.buffer, w.mini, w.live());
        let params = match self.frame(frame) {
            Ok(f) if f.parent == Value::NIL && !mini && live => f.pane_header,
            _ => return Ok(HeaderPlacement::Legacy),
        };
        let window_system = self.window_system_open();
        if !window_system || params.style == crate::frame::PaneHeaderStyle::None { return Ok(HeaderPlacement::Legacy); }
        let header_line = self.raw_header_line_format(window)? != Value::NIL;
        let want = self.buffer_pane_want(buffer);
        Ok(placement::pane_header_placement(window_system, params, want, header_line))
    }

    /// What BUFFER's `romacs-pane-header` asks for (`PaneWant`): its own
    /// choice where it made one; under `auto`, what Romacs derived for it
    /// (`romacs-pane-header--derived`: `float` for a mode of
    /// `romacs-pane-header-float-modes`, `embed` for one whose header line
    /// it shows), which never overrides a choice.
    fn buffer_pane_want(&mut self, buffer: Value) -> PaneWant {
        let want_of = |vm: &mut Self, name: &str| {
            let slot = vm.slot(name);
            match vm.value_in_buffer(slot, buffer).unwrap_or(Value::UNBOUND) {
                Value::NIL => PaneWant::Never,
                Value::TRUE => PaneWant::Below,
                v => PaneWant::named(v.index_if(7).and_then(|i| i.checked_sub(1)).and_then(|s| vm.symbol_names.get(s)).map(String::as_str)),
            }
        };
        match want_of(self, "romacs-pane-header") {
            PaneWant::Auto => match want_of(self, "romacs-pane-header--derived") {
                derived @ (PaneWant::Float | PaneWant::Embed) => derived,
                _ => PaneWant::Auto,
            },
            want => want,
        }
    }

    /// The height of WINDOW's pane header, GNU's tab line (window.c
    /// `window_wants_tab_line`): where its placement shows one
    /// (`window_header_placement`), while it keeps a body line under it
    /// and, stacked below it, its header line's.
    pub(crate) fn window_tab_line_height(&mut self, window: Value) -> Result<u32> {
        let placement = self.window_header_placement(window)?;
        if !placement.has_tab() { return Ok(0); }
        let (frame, height) = { let w = self.window(window)?; (w.frame, w.height) };
        let stacked = placement == HeaderPlacement::StackBelow && self.raw_header_line_format(window)? != Value::NIL;
        let (tab, line, [_, below]) = (self.pane_header_height(frame)?, self.window_state.line, self.window_dividers(window)?);
        Ok(if height >= tab + line * (1 + u32::from(stacked)) + below { tab } else { 0 })
    }

    /// The height of every pane header of FRAME's top-level frame: the row
    /// the host measured, a canonical line before it did, and its room
    /// above and below (`HeaderShape::room`).
    pub(crate) fn pane_header_height(&self, frame: Value) -> Result<u32> {
        let top = self.top_frame(frame);
        let measured = self.top_geometry(top)?.header_height;
        Ok(if measured == 0 { self.window_state.line + self.frame(top)?.pane_header.style.shape().room() } else { measured })
    }

    /// The header line format WINDOW's parameter or its buffer gives it,
    /// before `window_wants_header_line`'s height check: nil for the
    /// mini-window and a `none` parameter.
    pub(crate) fn raw_header_line_format(&mut self, window: Value) -> Result<Value> {
        let slot = self.known_slot(Known::HeaderLineFormat);
        let (key, none) = (Value::reference(slot + 1, 7), self.known_symbol(Known::None));
        let w = self.window(window)?;
        let (mini, buffer) = (w.mini, w.buffer);
        let parameter = w.parameters.iter().find(|(k, _)| *k == key).map_or(Value::NIL, |(_, v)| *v);
        if mini || parameter == none { return Ok(Value::NIL); }
        let format = if parameter != Value::NIL { parameter } else { self.value_in_buffer(slot, buffer)? };
        Ok(if format == Value::UNBOUND { Value::NIL } else { format })
    }

    /// GNU `window_wants_mode_line` (window.c:6037).
    pub(crate) fn window_wants_mode_line(&mut self, window: Value) -> Result<bool> {
        if self.headers_own_mode_line(window) { return Ok(false); }
        Ok(self.window_mode_line_format(window)?.is_some_and(|_| self.window(window).is_ok_and(|w| w.height > self.window_state.line)))
    }

    /// The mode-line format WINDOW shows (xdisp.c:28149).
    pub(crate) fn window_mode_line_format(&mut self, window: Value) -> Result<Option<Value>> {
        let slot = self.known_slot(Known::ModeLineFormat);
        let (key, none) = (Value::reference(slot + 1, 7), self.known_symbol(Known::None));
        let w = self.window(window)?;
        if w.mini || !w.live() { return Ok(None); }
        let parameter = w.parameters.iter().find(|(k, _)| *k == key).map_or(Value::NIL, |(_, v)| *v);
        if parameter == none { return Ok(None); }
        if parameter != Value::NIL { return Ok(Some(parameter)); }
        let format = self.value_in_buffer(slot, w.buffer)?;
        Ok((format != Value::NIL && format != Value::UNBOUND).then_some(format))
    }

    /// The display's device scale is SCALE (a HiDPI output's 2): images
    /// realize anew at it. Whether it changed.
    pub fn set_device_scale(&mut self, scale: f32) -> bool {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        if scale == self.window_state.device_scale { return false; }
        self.window_state.device_scale = scale;
        // Every window publishes again, its images decoded at the new scale.
        self.display_state.free_realized_faces();
        true
    }

    /// Lay the selected frame's top-level frame out WIDTH by HEIGHT native
    /// pixels, with canonical characters `line_height` by `column_width`.
    pub fn set_frame_geometry(
        &mut self,
        width: u32,
        height: u32,
        line_height: u32,
        column_width: u32,
    ) -> Result<()> {
        self.ensure_windows()?;
        self.set_top_frame_geometry(self.selected_top_frame(), width, height, line_height, column_width)
    }

    /// The canonical character cell: its height (the frame's line) and
    /// width (its column), in pixels.
    pub fn canonical_cell(&self) -> (u32, u32) {
        (self.window_state.line, self.window_state.column)
    }

    /// Lay top-level frame ROOT out again at its own native size and the
    /// canonical characters.
    pub(crate) fn relayout_top_frame(&mut self, root: Value) -> Result<()> {
        let native = self.top_geometry(root)?;
        let (line, column) = (self.window_state.line, self.window_state.column);
        self.set_top_frame_geometry(root, native.width, native.height, line, column)
    }

    /// Lay top-level frame `root_frame` out WIDTH by HEIGHT native pixels, with
    /// canonical characters `line_height` by `column_width`. Runs no Lisp.
    pub(crate) fn set_top_frame_geometry(
        &mut self,
        root_frame: Value,
        width: u32,
        height: u32,
        line_height: u32,
        column_width: u32,
    ) -> Result<()> {
        let cell = CellSize { line: line_height, column: column_width };
        let (native_width, native_height) = (width, height);
        let (width, height) = self.host_inner(root_frame, width, height).unwrap_or((0, 0));
        if !cell.is_safe_frame(width, height) {
            return Err("frame geometry is below safe window minimum".into());
        }
        let chrome = self.top_frame_chrome(root_frame, width, height, cell)?;
        let planned = self.plan_top_frame_layout(root_frame, chrome)?;
        self.apply_top_frame_layout(root_frame, (native_width, native_height), (width, height), cell, planned)
    }

    fn top_frame_chrome(&self, root_frame: Value, width: u32, height: u32, cell: CellSize) -> Result<TopFrameChrome> {
        let native = self.top_geometry(root_frame)?;
        Ok(TopFrameChrome {
            inner_width: width,
            inner_height: height,
            cell,
            prev_line: self.window_state.line,
            mini_lines: native.mini_lines,
            mini_reserved: native.mini_reserved,
            hosted_mini: self.minibuffer_host(root_frame).is_some() || !self.owns_minibuffer(root_frame)?,
            tab_bar_lines: self.tab_bar_lines(root_frame),
        })
    }

    fn plan_top_frame_layout(&mut self, root_frame: Value, chrome: TopFrameChrome) -> Result<TopFrameLayout> {
        let root = self.frame(root_frame)?.root;
        let mut bands = window_geometry::plan_top_frame_bands(chrome);
        let mut geometry = vec![];
        let r = bands.root_rect;
        let planned = self.plan_window_geometry(root, r.x, r.y, r.width, r.height, bands.growth, chrome.cell.line, chrome.cell.column, &mut geometry);
        if planned.is_err() && bands.mini_height > chrome.cell.line {
            // A mini-window the root windows cannot make room for keeps one
            // line (window.c grow_mini_window, bug#69140).
            self.top_geometry_mut(root_frame)?.mini_lines = 1;
            let fallback_height = chrome.inner_height - chrome.cell.line - bands.tab_bar_height;
            geometry.clear();
            self.plan_window_geometry(root, 0, bands.root_rect.y, chrome.inner_width, fallback_height, (bands.growth.0, 0), chrome.cell.line, chrome.cell.column, &mut geometry)?;
            bands.mini_height = chrome.cell.line;
            bands.mini_rect = (!chrome.hosted_mini).then(|| Rect::new(0, chrome.inner_height - chrome.cell.line, chrome.inner_width, chrome.cell.line));
        } else {
            planned?;
        }
        if let Some(mini_rect) = bands.mini_rect {
            let mini = self.frame(root_frame)?.minibuffer;
            geometry.push((mini, mini_rect.x, mini_rect.y, mini_rect.width, mini_rect.height));
        }
        Ok(TopFrameLayout { bands, geometry })
    }

    fn apply_top_frame_layout(
        &mut self,
        root_frame: Value,
        (native_width, native_height): (u32, u32),
        (width, height): (u32, u32),
        cell: CellSize,
        layout: TopFrameLayout,
    ) -> Result<()> {
        {
            let native = self.top_geometry_mut(root_frame)?;
            native.mini_reserved = layout.bands.mini_height;
        }
        for (v, x, y, w, h) in layout.geometry {
            let window = self.window_mut(v)?;
            if (window.x, window.y, window.width, window.height) != (x, y, w, h) {
                window.end_valid = false;
            }
            window.x = x;
            window.y = y;
            window.width = w;
            window.height = h;
        }
        {
            let native = self.top_geometry_mut(root_frame)?;
            (native.width, native.height) = (native_width, native_height);
            native.text_area = [width, height];
        }
        self.window_state.line = cell.line;
        self.window_state.column = cell.column;
        self.display_state.width = native_width;
        self.display_state.height = native_height;
        Ok(())
    }

    /// GNU `resize_frame_windows` (window.c:5046) where window.el is loaded,
    /// before the top-level frame is laid out WIDTH by HEIGHT native pixels.
    pub(crate) fn resize_root_window(&mut self, frame: u64, width: u32, height: u32) -> Result<()> {
        self.ensure_windows()?;
        let root = self.frame_of_id(frame)?;
        let Some((width, height)) = self.host_inner(root, width, height) else { return Ok(()) };
        let [old_width, old_height] = self.top_geometry(root)?.text_area;
        self.resize_root_along(frame, i64::from(width) - i64::from(old_width), true)?;
        self.resize_root_along(frame, i64::from(height) - i64::from(old_height), false)
    }

    /// The root window of the top-level frame whose id is FRAME.
    fn root_window_of_id(&self, frame: u64) -> Result<Value> {
        Ok(self.frame(self.frame_of_id(frame)?)?.root)
    }

    fn resize_root_along(&mut self, frame: u64, delta: i64, horizontal: bool) -> Result<()> {
        let w = self.window(self.root_window_of_id(frame)?)?;
        let size = i64::from(if horizontal { w.width } else { w.height }) + delta;
        let edge = if horizontal { w.x } else { w.y };
        let (Ok(size), false, false) = (u32::try_from(size), delta == 0, w.live()) else { return Ok(()) };
        const RESIZE: &str = "(lambda (root delta horizontal ignore) (and (fboundp 'window--resize-root-window) (progn (window--resize-root-window root delta horizontal ignore t) t)))";
        let axis = if horizontal { Value::TRUE } else { Value::NIL };
        for ignore in [Value::NIL, Value::TRUE] {
            let root = self.root_window_of_id(frame)?;
            // REENTRY(call_prepared_source_raw, clean): its arguments are rooted by the call; the root window is read again from the host frame after it
            match self.call_prepared_source_raw(RESIZE, &[root, Value::integer(delta)?, axis, ignore]) {
                Ok(called) if called != Value::NIL => {}
                _ => return Ok(()),
            }
            let root = self.root_window_of_id(frame)?;
            if self.apply_prepared_size(root, horizontal, size, edge)? {
                break;
            }
        }
        Ok(())
    }

    fn build_plan_node(&self, v: Value, values: &mut Vec<Value>) -> Result<PlanNode> {
        let index = values.len();
        values.push(v);
        let w = self.window(v)?;
        let normal_lines = self.normal_size(v, false)?;
        let mut children = Vec::with_capacity(w.children.len());
        for &c in &w.children {
            children.push(self.build_plan_node(c, values)?);
        }
        Ok(PlanNode {
            index,
            width: w.width,
            height: w.height,
            axis: SplitAxis::from_horizontal(w.horizontal),
            normal_lines,
            children,
        })
    }

    /// Plan V's subtree in the rect, delegating pure geometry math to
    /// `romacs_core::window_geometry::plan_subtree_geometry`.
    #[expect(clippy::too_many_arguments, reason = "matches existing frame.rs/window callers for subtree planning")]
    pub(crate) fn plan_window_geometry(
        &self,
        v: Value,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        growth: (i64, i64),
        line: u32,
        column: u32,
        out: &mut Vec<(Value, u32, u32, u32, u32)>,
    ) -> Result<()> {
        let mut values = Vec::new();
        let tree = self.build_plan_node(v, &mut values)?;
        let mut placed = Vec::with_capacity(values.len());
        window_geometry::plan_subtree_geometry(
            &tree,
            Rect::new(x, y, width, height),
            growth,
            CellSize { line, column },
            &mut placed,
        )
        .map_err(|_| "frame resize would violate safe window minimum".to_string())?;
        for item in placed {
            let r = item.rect;
            out.push((values[item.index], r.x, r.y, r.width, r.height));
        }
        Ok(())
    }

    pub fn display_apply_layout(&mut self, ends: &[crate::WindowEnd]) -> Result<()> {
        // Validate the complete journal before publishing any per-window end.
        let (mut changes, mut bytes) = (vec![], vec![]);
        for &crate::WindowEnd { id, end, .. } in ends {
            let index = self.live_window_index(id).ok_or("layout journal names an unknown live window")?;
            let Object::Window(w) = &self.objects[index] else { unreachable!("live window") };
            let b = self.shown_text(w.buffer)?;
            let end = end + self.display_state.base(id);
            let end = self.display_state.segments(id)
                .map_or(end, |segments| crate::display::shown_end(segments, end, b.len_bytes(), |at| b.newline_at(at)));
            let end_char = b.char_of_byte(coordinates::ByteOffset(end))?.0;
            changes.push((index, b.len_chars() - end_char));
            bytes.push(end);
        }
        self.display_state.hosted = true;
        for (end, &byte) in ends.iter().zip(&bytes) { self.display_state.painted_rows(end, byte); }
        for (index, distance) in changes {
            let Object::Window(w) = self.objects.entry_mut(index) else {
                unreachable!()
            };
            w.end_distance = distance;
            w.end_valid = true;
        }
        Ok(())
    }
}

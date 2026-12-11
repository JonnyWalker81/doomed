//! Frame and child-frame snapshots, text animations, pane chrome, cursor/style
//! extraction, font selection/alternative/fontset state, and diagnostics.
#[cfg(test)]
use super::BUSY_COLOR_RESOLUTIONS;
use crate::{Result, Value, Vm, coordinates, data::Object, prim};
use romacs_layout_input::{Face, FaceHandle};

impl Vm {
    /// The text animations the display draws over the frame being frozen
    /// (romacs_display_protocol::text_animation): `romacs-animate--elements',
    /// which lisp/ui/romacs-animate.el keeps, a list of (KEY WINDOW BUFFER
    /// START COLS ROWS FPS MOVING KIND), each while WINDOW is live and shows
    /// BUFFER, keyed by KEY and WINDOW.  START is the buffer position (or
    /// marker) where the block's first row begins.  MOVING is t, nil (held
    /// where it is) or `still' (motion is off: its still frame).  KIND is
    /// (logo CELL-ASPECT EPOCH), (working WORK EPOCH FACE BEATS), or one a
    /// GPU draws over the block from START's character on
    /// (`text_overlay_kind').
    /// They travel with the frame, so each frame the display shows says
    /// which animations it has: none once the buffer is no longer shown.
    /// The block's row in WINDOW is counted here, from the window start
    /// this frame's redisplay chose: a command that scrolls (M->, C-v,
    /// recenter) moves the start after Lisp's hooks have run, so no Lisp
    /// can know it.  A block out of the window's rows holds its motion.
    pub fn text_animations(&mut self) -> Result<Vec<(u64, romacs_display_protocol::text_animation::TextAnimation)>> {
        use romacs_display_protocol::text_animation::{TextAnimation, TextAnimationKind};
        let slot = self.slot("romacs-animate--elements");
        let list = self.variable_value(slot).unwrap_or(Value::NIL);
        if list == Value::NIL || list == Value::UNBOUND { return Ok(vec![]); }
        let natural = |v: Value| v.integer_value().and_then(|n| u64::try_from(n).ok()).ok_or("natural number required");
        let still = self.intern("still");
        let mut animations = vec![];
        for entry in self.list_values(list)? {
            let fields = self.list_values(entry)?;
            let [key, window, buffer, start, cols, rows, fps, moving, kind] = fields[..] else { return Err("bad text animation entry".into()) };
            let shown = match self.object_if(window) {
                Some(Object::Window(w)) => w.buffer == buffer,
                _ => false,
            };
            if !shown { continue; }
            let rows = natural(rows)? as u32;
            // A marker of the caller's, read as this frame freezes: one
            // detached or in another buffer places nothing.
            let start = match start.integer_value() {
                Some(n) => n,
                None => {
                    if self.marker(start)?.buffer != buffer { continue; }
                    match self.marker_position_value(start)?.integer_value() { Some(n) => n, None => continue }
                }
            };
            let (top, in_view) = self.text_animation_row(window, start, rows)?;
            let kind = self.text_animation_kind(kind)?;
            // Keyed by animation and window: each window showing one has its
            // own motion.
            let window = self.window(window)?.id;
            // A working thread, or a kind drawn over the text, is placed by
            // the host where its layout lays START: a byte of the text it published.
            let anchor = match kind {
                TextAnimationKind::Working { .. } | TextAnimationKind::Mark { .. } | TextAnimationKind::RuleSweep { .. }
                | TextAnimationKind::Flash { .. } | TextAnimationKind::Beacon { .. } => {
                    let byte = self.shown_text(buffer).ok().and_then(|b| {
                        let pos = (start.max(1) as usize - 1).min(b.len_chars());
                        b.byte_of_char(coordinates::CharOffset(pos)).ok().map(|o| o.0)
                    });
                    match byte.and_then(|byte| self.display_state.published_byte(window, byte)) { Some(a) => Some(a), None => continue }
                }
                _ => None,
            };
            animations.push(((natural(key)? << 32) | (window & 0xffff_ffff), TextAnimation {
                window, top, cols: natural(cols)? as u32, rows, anchor, rise: None, row_byte: None,
                fps: natural(fps)? as u32, moving: (anchor.is_some() || in_view) && moving != Value::NIL && moving != still,
                still: moving == still, kind,
            }));
        }
        Ok(animations)
    }
    /// The kind of a text animation entry, KIND: (logo CELL-ASPECT EPOCH) or
    /// (working WORK EPOCH FACE BEATS), its faces read as this frame
    /// freezes, so a theme switch recolours it.
    fn text_animation_kind(&mut self, kind: Value) -> Result<romacs_display_protocol::text_animation::TextAnimationKind> {
        use romacs_display_protocol::text_animation::TextAnimationKind;
        let natural = |v: Value| v.integer_value().and_then(|n| u64::try_from(n).ok()).ok_or("natural number required");
        let logo = self.intern("logo");
        let working = self.intern("working");
        Ok(match self.list_values(kind)?[..] {
            [head, cell_aspect, epoch] if head == logo => {
                let cell_aspect = match (cell_aspect.integer_value(), self.object_if(cell_aspect)) {
                    (Some(n), _) => n as f64,
                    (None, Some(Object::Float(f))) => *f,
                    _ => return Err("number required".into()),
                };
                // Its colours are faces, so the landing follows the theme.
                let colours = romacs_display_protocol::text_animation::LogoColours {
                    mark: self.display_face("romacs-landing-mark")?.foreground,
                    word: self.display_face("romacs-landing-word")?.foreground,
                };
                TextAnimationKind::Logo { cell_aspect, epoch: natural(epoch)?, colours }
            }
            // (working WORK EPOCH FACE BEATS): lisp/ui/romacs-working.el's
            // thread, in FACE's foreground.
            [head, work, epoch, face, beats] if head == working => {
                use romacs_logo::working::Work;
                let work = match self.symbol_name_of(work).as_deref() {
                    Some("running") => Work::Running,
                    Some("waiting") => Work::Waiting,
                    Some("failed") => Work::Failed,
                    _ => Work::Idle,
                };
                let face = self.symbol_name_of(face).ok_or("face symbol required")?;
                TextAnimationKind::Working { work, beats: natural(beats)?, epoch: natural(epoch)?,
                                             colour: self.display_face(&face)?.foreground,
                                             bead: self.display_face("default")?.foreground }
            }
            ref items => self.text_overlay_kind(items)?.ok_or("bad text animation kind")?,
        })
    }
    /// The kind ITEMS (a kind's head and arguments) name among those a GPU
    /// draws over the block (`TextAnimationKind::overlaid'), their faces'
    /// foregrounds read as this frame freezes: (mark STYLE EPOCH FACE
    /// ACCENT-FACE), STYLE `glitch', `fade' or `spin'; (rule-sweep EPOCH
    /// FACE ACCENT-FACE LOOPING); (flash EPOCH FACE DURATION-MS), 240 ms
    /// when DURATION-MS is nil; (beacon EPOCH FACE).  None for another.
    fn text_overlay_kind(&mut self, items: &[Value]) -> Result<Option<romacs_display_protocol::text_animation::TextAnimationKind>> {
        use romacs_display_protocol::text_animation::{MarkStyle, TextAnimationKind};
        let natural = |v: Value| v.integer_value().and_then(|n| u64::try_from(n).ok()).ok_or("natural number required");
        let Some((&head, args)) = items.split_first() else { return Ok(None) };
        let head = self.symbol_name_of(head).unwrap_or_default();
        Ok(Some(match (head.as_str(), args) {
            ("mark", &[style, epoch, face, accent]) => {
                let style = match self.symbol_name_of(style).as_deref() {
                    Some("fade") => MarkStyle::Fade,
                    Some("spin") => MarkStyle::Spin,
                    _ => MarkStyle::Glitch,
                };
                TextAnimationKind::Mark { style, epoch: natural(epoch)?, colour: self.face_colour(face)?, accent: self.face_colour(accent)? }
            }
            ("rule-sweep", &[epoch, face, accent, looping]) => TextAnimationKind::RuleSweep {
                epoch: natural(epoch)?, colour: self.face_colour(face)?, accent: self.face_colour(accent)?, looping: looping != Value::NIL,
            },
            ("flash", &[epoch, face, duration]) => TextAnimationKind::Flash {
                epoch: natural(epoch)?, colour: self.face_colour(face)?,
                duration_ms: if duration == Value::NIL { 240 } else { u32::try_from(natural(duration)?).unwrap_or(u32::MAX) },
            },
            ("beacon", &[epoch, face]) => TextAnimationKind::Beacon { epoch: natural(epoch)?, colour: self.face_colour(face)? },
            _ => return Ok(None),
        }))
    }
    /// FACE's foreground as this frame freezes, FACE a face symbol.
    fn face_colour(&mut self, face: Value) -> Result<[u8; 3]> {
        let face = self.symbol_name_of(face).ok_or("face symbol required")?;
        Ok(self.display_face(&face)?.foreground)
    }
    /// The visual row of WINDOW where a block of ROWS lines starting at
    /// buffer position START begins, counted in lines from the window's
    /// start (negative above it), and whether any of its rows is in the
    /// window.  Counts at most the lines that decide that.
    fn text_animation_row(&mut self, window: Value, start: i64, rows: u32) -> Result<(i32, bool)> {
        let w = self.window(window)?;
        let (buffer, marker) = (w.buffer, w.start);
        let window_rows = w.height / self.window_state.line.max(1);
        let window_start = self.marker_position_value(marker)?.integer_value().unwrap_or(1);
        let Ok(b) = self.shown_text(buffer) else { return Err("buffer required".into()) };
        let byte = |pos: i64| -> Result<usize> {
            let pos = (pos.max(1) as usize - 1).min(b.len_chars());
            Ok(b.byte_of_char(coordinates::CharOffset(pos))?.0)
        };
        let (from, to) = (byte(start.min(window_start))?, byte(start.max(window_start))?);
        let limit = rows.max(window_rows) as usize;
        let lines = crate::window::newlines(b, from, to, limit) as i32;
        let top = if start <= window_start { -lines } else { lines };
        Ok((top, -top < rows as i32 && top < window_rows as i32))
    }
    /// The selected top-level frame at the start of a host redisplay.
    pub(crate) fn freeze_host_frame(&mut self) -> (std::time::Instant, Result<romacs_layout_input::FrameSnapshot>) {
        let native = self.ensure_windows().and_then(|()| self.top_geometry(self.selected_top_frame()));
        let (width, height) = native.map_or((0, 0), |native| (native.width, native.height));
        let started = crate::host::monotonic();
        self.redisplay_begin();
        // REENTRY(frame_snapshot, clean): the dimensions and snapshot are plain data.
        (started, self.frame_snapshot(width, height))
    }
    /// Freeze every live leaf and the inactive minibuffer of the selected
    /// frame's top-level frame, WIDTH by HEIGHT; no heap handles escape.
    pub fn frame_snapshot(&mut self, width: u32, height: u32) -> Result<romacs_layout_input::FrameSnapshot> {
        self.ensure_windows()?;
        let frame = self.frame(self.selected_top_frame())?.id;
        self.frame_snapshot_of(frame, width, height)
    }
    /// Freeze every live leaf and the inactive minibuffer of the top-level
    /// frame whose id is FRAME, WIDTH by HEIGHT. The frame is named by its
    /// id, and found again after each step that runs Lisp.
    pub(crate) fn frame_snapshot_of(&mut self, frame: u64, width: u32, height: u32) -> Result<romacs_layout_input::FrameSnapshot> {
        self.prepare_redisplay()?;
        let font_alternatives = self.font_alternative_state()?;
        let mut windows = self.frame_window_snapshots(frame, width, height)?;
        // The windows are laid out once more when the pane headers' row
        // took another height than the last.
        let mut pane_headers = self.pane_headers_snapshot(frame, &windows)?;
        if self.refit_pane_headers(self.frame_of_id(frame)?, pane_headers.as_ref())? {
            windows = self.frame_window_snapshots(frame, width, height)?;
            pane_headers = self.pane_headers_snapshot(frame, &windows)?;
        }
        let mut echo_plate = None;
        let children = self.child_frame_snapshots(frame, &mut echo_plate);
        // Child windows measured with their own sizes; the frame's stand.
        self.display_state.width = width;
        self.display_state.height = height;
        let background_alpha = self.frame_background_alpha(self.frame_of_id(frame)?)?;
        let tab_bar = self.tab_bar_snapshot(frame)?;
        let mut chrome = self.pane_chrome(self.frame_of_id(frame)?)?;
        let [caption, glass] = self.busy_badge_colors()?;
        chrome.busy_caption = Some(caption);
        chrome.busy_plate = echo_plate.or(Some((glass, chrome.style.layer_radius)));
        let no_font = self.no_font_display();
        Ok(romacs_layout_input::FrameSnapshot { font_selection: self.display_state.font_selection_order, font_alternatives, fontsets: self.fontset_state(), width, height, windows, background_alpha, children: children?, tab_bar, chrome, pane_headers, no_font })
    }
    /// The Lisp a redisplay runs before it reads the windows, in
    /// redisplay_internal's order: prepare_menu_bars, then the window
    /// change functions. Each runs only when it has something to do.
    pub(crate) fn prepare_redisplay(&mut self) -> Result<()> {
        if std::mem::take(&mut self.owner_turns.redisplay_hosted) { return Ok(()); }
        if self.redisplay_inhibited()? { return Ok(()); }
        if self.treesit_redisplay.deferred.is_none() {
            self.run_pre_redisplay()?;
            self.display_state.hooked = None;
        }
        self.run_window_change_functions()
    }
    /// Top-level frame FRAME's pane chrome, from its `romacs-pane-radius',
    /// `romacs-pane-dim' and `romacs-pane-chrome' parameters
    /// (lisp/ui/romacs-chrome.el) and the `romacs-pane-focus' and
    /// `romacs-pane-border' faces' foregrounds: the window with the focus edge
    /// is the active pane's (`active_pane_window'), whether or not the frame
    /// shows pane headers (VM2-PANE-CHROME), while the frame's panes hold
    /// the input focus (`panes_focused'); otherwise none has it (0, no
    /// window's id), and the focus colour stays for the headers and the logo.
    pub(crate) fn pane_chrome(&mut self, frame: Value) -> Result<romacs_layout_input::FrameChrome> {
        let radius = self.frame_parameter_of(frame, "romacs-pane-radius")?
            .and_then(|v| v.integer_value()).and_then(|r| u32::try_from(r).ok()).unwrap_or(0);
        let dim = match self.frame_parameter_of(frame, "romacs-pane-dim")? {
            Some(v) => match self.object_if(v) { Some(Object::Float(f)) => *f as f32, _ => v.integer_value().unwrap_or(0) as f32 },
            None => 0.0,
        }.clamp(0.0, 1.0);
        // The edge and hairline are faces, so they follow every theme and
        // face change; only a frame that asks for pane chrome draws them.
        let drawn = self.frame_parameter_of(frame, "romacs-pane-chrome")?.is_some_and(|v| v != Value::NIL);
        let (focus, border) = if drawn {
            (Some(self.display_face("romacs-pane-focus")?.foreground), Some(self.display_face("romacs-pane-border")?.foreground))
        } else { (None, None) };
        let cursor = self.frame_colour_parameter(frame, "cursor-color")?;
        let style = self.frame_style(frame)?;
        let selected = match self.panes_focused(frame)? {
            Some(owner) => self.window(owner)?.id,
            None => 0,
        };
        let minibuffer = self.window(self.frame(frame)?.minibuffer)?.id;
        Ok(romacs_layout_input::FrameChrome { internal_border: self.host_border(frame), radius, dim, focus, border, cursor, selected, minibuffer, style, ..Default::default() })
    }
    /// The window of top-level frame FRAME holding the input focus, None when
    /// the focus is elsewhere: in another frame, a child frame (an agent
    /// composer) or the minibuffer a child frame hosts. A passive layer (a
    /// toast) leaves it on the active pane's window.
    pub(super) fn panes_focused(&mut self, frame: Value) -> Result<Option<Value>> {
        let (owner, focused) = self.active_pane_window(frame)?;
        let selected = self.selected_window_value()?;
        let hosted = self.window(selected)?.mini && self.minibuffer_host(frame).is_some_and(|host| self.frame_shown(host));
        Ok((focused && !hosted).then_some(owner))
    }
    /// FRAME's parameter NAME, if it has one.
    pub(crate) fn frame_parameter_of(&mut self, frame: Value, name: &str) -> Result<Option<Value>> {
        let key = self.intern(name);
        Ok(self.frame(frame)?.parameters.iter().find(|(k, _)| *k == key).map(|&(_, v)| v))
    }
    /// `frame_parameter_of` the parameter K.
    pub(crate) fn frame_parameter_known(&mut self, frame: Value, k: crate::known::Known) -> Result<Option<Value>> {
        let key = self.known_symbol(k);
        Ok(self.frame(frame)?.parameters.iter().find(|(k, _)| *k == key).map(|&(_, v)| v))
    }
    /// WINDOW's cursor in BUFFER, selected and not (xdisp.c
    /// get_window_cursor_type): the buffer's `cursor-type', `t' meaning
    /// the frame's `cursor-type' parameter (a box without one), and for an
    /// unselected window `cursor-in-non-selected-windows', `t' meaning the
    /// selected kind modified.  A nil `cursor-type' shows none either way.
    pub(super) fn window_cursor_kinds(&mut self, window: Value, buffer: Value) -> Result<romacs_layout_input::CursorKinds> {
        use romacs_layout_input::{CursorKind, CursorKinds};
        let own = self.buffer_variable(buffer, "cursor-type")?;
        if own == Value::NIL {
            return Ok(CursorKinds { selected: CursorKind::None, unselected: CursorKind::None });
        }
        let selected = if own == Value::TRUE {
            if let Some(binding) = self.terminal_binding_for_buffer(buffer)
                && binding.revision.is_some()
                && !binding.away.contains(&window)
            {
                binding.cursor_shape.to_layout_kind()
            } else {
                let frame = self.window(window)?.frame;
                match self.frame_parameter_of(frame, "cursor-type")? {
                    Some(value) => self.specified_cursor(value),
                    None => CursorKind::Box,
                }
            }
        } else {
            self.specified_cursor(own)
        };
        let other = self.buffer_variable(buffer, "cursor-in-non-selected-windows")?;
        Ok(if other == Value::TRUE {
            CursorKinds::modified(selected)
        } else {
            CursorKinds { selected, unselected: self.specified_cursor(other) }
        })
    }
    /// The cursor kind VALUE, a `cursor-type' setting, names.
    fn specified_cursor(&mut self, value: Value) -> romacs_layout_input::CursorKind {
        use romacs_layout_input::CursorKind;
        let name = |vm: &mut Self, v: Value| {
            ["nil", "box", "hollow", "bar", "hbar"].into_iter().find(|name| vm.intern(name) == v)
        };
        match self.cons_pair(value) {
            Ok((car, cdr)) => match cdr.as_integer().ok().and_then(|n| u32::try_from(n).ok()) {
                Some(size) => CursorKind::specified(name(self, car), Some(size)),
                None => CursorKind::Hollow,
            },
            Err(_) => CursorKind::specified(name(self, value), None),
        }
    }
    /// FRAME's material (`romacs-style'), a vector of its numbers
    /// (`romacs-style--wire'), else the `flat' style.
    fn frame_style(&mut self, frame: Value) -> Result<romacs_layout_input::Style> {
        let value = self.frame_parameter_of(frame, "romacs-style")?;
        let Some(Object::Vector(slots)) = value.and_then(|v| self.object_if(v)) else { return Ok(Default::default()) };
        let &[layer, band, reach, drop, opacity, glow_reach, glow_opacity] = &slots[..] else { return Ok(Default::default()) };
        let number = |v: Value| match self.object_if(v) {
            Some(Object::Float(f)) => Some(*f as f32),
            _ => v.integer_value().map(|n| n as f32),
        };
        let numbers = [layer, band, reach, drop, opacity, glow_reach, glow_opacity].map(number);
        let [Some(layer_radius), Some(band_radius), Some(reach), Some(drop), Some(opacity), Some(glow_reach), Some(glow_opacity)] = numbers
        else { return Ok(Default::default()) };
        Ok(romacs_layout_input::Style { layer_radius, band_radius, shadow: [reach, drop, opacity], glow: [glow_reach, glow_opacity] })
    }
    /// FRAME's parameter NAME when it names a colour.
    fn frame_colour_parameter(&mut self, frame: Value, name: &str) -> Result<Option<[u8; 3]>> {
        let value = self.frame_parameter_of(frame, name)?;
        let Some(text) = value.and_then(|v| self.source_string_if(v)) else { return Ok(None) };
        Ok(romacs_display_protocol::x11_colors::x11_color_value(&text).map(|(r, g, b)| [r, g, b]))
    }
    /// FRAME's parameter NAME when it is a `#RRGGBB' colour.
    fn frame_hex_parameter(&mut self, frame: Value, name: &str) -> Result<Option<[u8; 3]>> {
        let value = self.frame_parameter_of(frame, name)?;
        let Some(text) = value.and_then(|v| self.source_string_if(v)) else { return Ok(None) };
        let hex = text.strip_prefix('#').filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        Ok(hex.map(|h| std::array::from_fn(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap())))
    }
    /// Every shown descendant of the top-level frame whose id is TOP,
    /// lowest first: a visible frame whose ancestors are visible, placed in
    /// TOP. Frames are named by their ids: a window's redisplay runs Lisp,
    /// which may collect and move them, or delete one.
    fn child_frame_snapshots(&mut self, top: u64, echo_plate: &mut Option<([u8; 3], f32)>) -> Result<Vec<romacs_layout_input::ChildFrameSnapshot>> {
        let root = self.frame_of_id(top)?;
        let style = self.frame_style(root)?;
        let ids: Vec<u64> = self.child_frames_bottom_up(root).into_iter().filter_map(|f| self.frame(f).ok().map(|f| f.id)).collect();
        let mut children = vec![];
        for id in ids {
            if let Some(child) = self.child_frame_snapshot(id, &style, echo_plate)? {
                children.push(child);
            }
        }
        Ok(children)
    }
    /// Background and glow colours for child frame FRAME with corner RADIUS.
    /// A glass layer (RADIUS > 0) takes its colours from faces; an unrounded
    /// child frame falls back to its `background-color' parameter or default.
    fn child_frame_layer_colors(&mut self, frame: Value, radius: u32, default_bg: [u8; 3]) -> Result<([u8; 3], Option<[u8; 3]>)> {
        if radius == 0 {
            return Ok((self.frame_hex_parameter(frame, "background-color")?.unwrap_or(default_bg), None));
        }
        let named = |vm: &mut Self, parameter: &str, default: &str| -> Result<String> {
            Ok(match vm.frame_parameter_of(frame, parameter)? {
                Some(v) => vm.symbol_name_of(v).filter(|name| name != "nil").unwrap_or_else(|| default.into()),
                None => default.into(),
            })
        };
        let face = named(self, "romacs-layer-face", "romacs-layer-glass")?;
        let glow = named(self, "romacs-layer-glow-face", "romacs-layer-glow")?;
        Ok((self.display_face(&face)?.background, Some(self.display_face(&glow)?.foreground)))
    }
    /// Freeze one shown child frame by ID under its top-level STYLE.
    fn child_frame_snapshot(
        &mut self,
        id: u64,
        style: &romacs_layout_input::Style,
        echo_plate: &mut Option<([u8; 3], f32)>,
    ) -> Result<Option<romacs_layout_input::ChildFrameSnapshot>> {
        let Some(frame) = self.frames().into_iter().find(|&f| self.frame(f).is_ok_and(|f| f.id == id)) else { return Ok(None) };
        if !self.frame_shown(frame) { return Ok(None); }
        let (x, y) = self.frame_origin(frame)?;
        let f = self.frame(frame)?;
        let (width, height, border, root, hosts, background_alpha) =
            (f.width, f.height, f.border, f.root, f.hosts_minibuffer, f.alpha_background);
        let default = self.display_face("default")?;
        let edge = self.display_face("child-frame-border")?;
        // An unspecified border face draws in the default foreground.
        let border_color = if edge.background == default.background { default.foreground } else { edge.background };
        // A number is the layer's own; `t' is the style's, whichever is in force now.
        let radius = match self.frame_parameter_of(frame, "romacs-layer-radius")? {
            Some(Value::TRUE) => style.layer_radius as u32,
            value => value.and_then(|v| v.integer_value()).and_then(|r| u32::try_from(r).ok()).unwrap_or(0),
        };
        let (background, glow) = self.child_frame_layer_colors(frame, radius, default.background)?;
        // All FRAME's reads come before its windows' redisplay, which runs
        // Lisp that may collect and move it.
        let selection = self.frame_parameter_of(frame, "romacs-layer-selection")?
            .and_then(|v| v.integer_value()).and_then(|row| u32::try_from(row).ok());
        let shadow = self.frame_parameter_of(frame, "romacs-layer-shadow")?.is_some_and(|v| v != Value::NIL);
        let outline = match self.frame_parameter_of(frame, "romacs-layer-outline-face")?.and_then(|v| self.symbol_name_of(v)) {
            Some(face) if face != "nil" => Some(self.display_face(&face)?.foreground),
            _ => None,
        };
        let cursor_color = self.frame_colour_parameter(frame, "cursor-color")?;
        let mut windows = self.snapshot_leaves(self.leaf_ids(root)?, false)?;
        // The hosted mini-window is placed in the top-level frame; drawn in this one.
        if hosts {
            *echo_plate = Some((background, radius as f32));
            let mini = self.window(self.mini_window())?.id;
            let local = |n: u32, origin: i32| u32::try_from(i64::from(n) - i64::from(origin)).unwrap_or(0);
            windows.extend(self.snapshot_leaves(vec![mini], false)?.into_iter().map(|placed|
                romacs_layout_input::PlacedWindowSnapshot { x: local(placed.x, x), y: local(placed.y, y), ..placed }));
        }
        // The frame's `background-color' is its default face's background
        // (frame.c gui_set_background_color): text whose faces leave the
        // background unspecified shows it.
        if background != default.background {
            for face in windows.iter_mut().flat_map(|w| w.snapshot.faces.iter_mut()) {
                if face.background == default.background { face.background = background; }
            }
        }
        Ok(Some(romacs_layout_input::ChildFrameSnapshot {
            id, x, y, width, height, border, border_color,
            background, background_alpha, windows,
            selection, radius, glow, shadow, outline, cursor_color,
        }))
    }
    /// The exact list returned by the family setter, held in a lazy traced slot.
    pub fn font_alternative_family_root(&self) -> crate::handle::Local<'_> {
        crate::handle::Local::new(self, self.font_alternative_family_value())
    }
    fn font_alternative_family_value(&self) -> Value {
        self.names.get(prim::FONT_ALTERNATIVE_FAMILIES)
            .map(|&slot| self.var(slot))
            .filter(|&value| value != Value::UNBOUND)
            .unwrap_or(Value::NIL)
    }
    /// Freeze live Lisp state, not a stale copy from the setter. Malformed later
    /// user mutation is an error rather than silently missing fallback rows.
    /// `char-script-table''s `symbol' ranges.
    fn symbol_script_ranges(&mut self) -> Vec<(u32, u32)> {
        let (table, symbol) = (self.slot("char-script-table"), self.slot("symbol"));
        let symbol = Value::reference(symbol + 1, 7);
        let Ok(table) = self.variable_value(table) else { return Vec::new() };
        self.char_table_runs(table).map_or_else(|_| Vec::new(), |runs| runs.into_iter().filter(|&(_, _, value)| value == symbol).map(|(from, to, _)| (from, to)).collect())
    }
    /// The fontsets painting reads; a change goes to the display host too,
    /// so its own answers retire before a query asks for one.
    pub fn fontset_state(&mut self) -> std::sync::Arc<romacs_layout_input::FontsetState> {
        self.ensure_charsets();
        let option = self.known_slot(crate::known::Known::UseDefaultFontForSymbols);
        let wanted = !matches!(self.variable_value(option), Ok(Value::NIL | Value::UNBOUND) | Err(_));
        if wanted == self.display_state.fontsets.symbols_empty() {
            let symbols = if wanted { self.symbol_script_ranges() } else { Vec::new() };
            // A table without the script stays empty, and costs this walk.
            if !symbols.is_empty() || !wanted { self.display_state.fontsets.set_symbols(symbols); }
        }
        let (tick, charsets) = (self.charsets.ordered_tick, &self.charsets);
        let (state, changed) = self.display_state.fontsets.state(tick, || {
            let rank: std::collections::HashMap<u32, u32> = charsets.ordered.iter().take_while(|&&id| Some(id) != charsets.non_preferred_head)
                .enumerate().map(|(rank, &id)| (id as u32, rank as u32)).collect();
            let preferred = rank.len() as u32;
            (rank, preferred)
        });
        if changed { self.with_window_system_host(|host| host.set_fontsets(std::sync::Arc::clone(&state))); }
        state
    }
    pub fn font_alternative_state(&mut self) -> Result<romacs_layout_input::FontAlternativeState> {
        fn spine(vm: &Vm, original: Value) -> Result<Vec<Value>> {
            let mut seen = std::collections::HashSet::new();
            let mut tail = original;
            let mut values = Vec::new();
            while tail != Value::NIL {
                if !seen.insert(tail.0) {
                    return Err("circular-list in alternative font family state".into());
                }
                let (car, cdr) = vm.cons_pair(tail)
                    .map_err(|_| "listp required in alternative font family state")?;
                values.push(car);
                tail = cdr;
            }
            Ok(values)
        }
        let mut rows = Vec::new();
        for row in spine(self, self.font_alternative_family_value())? {
            let mut names = Vec::new();
            for symbol in spine(self, row)? {
                let name = self.alternative_name(symbol).ok_or("symbolp required in alternative font family state")?;
                names.push(name.to_owned());
            }
            rows.push(names);
        }
        if rows != self.display_state.font_alternatives.family_alist() {
            // Direct setcar/setcdr bypasses the setter. Invalidate when its
            // changed effective state is first observed, before publication.
            self.display_state.set_font_alternative_families(rows);
        }
        Ok(self.display_state.font_alternatives.clone())
    }
    /// An alternative family's name: a symbol's, nil's or t's.
    fn alternative_name(&self, symbol: Value) -> Option<&str> {
        if symbol == Value::NIL { return Some("nil"); }
        if symbol == Value::TRUE { return Some("t"); }
        symbol.index_if(7).and_then(|index| index.checked_sub(1)).and_then(|slot| self.symbol_names.get(slot)).map(String::as_str)
    }
    /// Whether the alternative families' alist Lisp holds now names other
    /// families than the state last observed (`font_alternative_state').
    /// The live alist is walked from the variable's value: while each of
    /// its conses is, by its bits, the one kept when its names last
    /// matched, with the car and cdr it held then, it names the same
    /// symbols; else its names are compared, and the conses kept again. No
    /// kept bits are read through. An in-place `aset' of a family's name
    /// string slips past: its symbol stays.
    pub(crate) fn font_alternatives_moved(&mut self) -> bool {
        let root = self.font_alternative_family_value();
        if self.alternative_cells_hold(root) { return false; }
        let renamed = self.font_alternatives_renamed();
        self.display_state.alternative_cells = (!renamed).then(|| (root.0, self.alternative_cells(root)));
        renamed
    }
    /// Whether ROOT, the alist's value now, walked along the rows
    /// FONT_ALTERNATIVES names, meets the conses `alternative_cells' kept, in
    /// order, holding what they held, and ends where they ended.
    fn alternative_cells_hold(&self, root: Value) -> bool {
        let Some((seen, cells)) = &self.display_state.alternative_cells else { return false };
        if *seen != root.0 { return false; }
        let mut kept = cells.iter();
        let mut rows = root;
        for names in self.display_state.font_alternatives.family_alist() {
            let Ok((row, rest)) = self.cons_pair(rows) else { return false };
            if kept.next() != Some(&(rows.0, row.0, rest.0)) { return false; }
            let mut tail = row;
            for _ in names {
                let Ok((symbol, next)) = self.cons_pair(tail) else { return false };
                if kept.next() != Some(&(tail.0, symbol.0, next.0)) { return false; }
                tail = next;
            }
            if tail != Value::NIL { return false; }
            rows = rest;
        }
        rows == Value::NIL && kept.next().is_none()
    }
    /// The conses of ROWS, the alternative families' alist, as
    /// `alternative_cells' keeps them, along the rows FONT_ALTERNATIVES
    /// names.
    fn alternative_cells(&self, mut rows: Value) -> Vec<(u64, u64, u64)> {
        let mut cells = vec![];
        for names in self.display_state.font_alternatives.family_alist() {
            let Ok((row, rest)) = self.cons_pair(rows) else { break };
            cells.push((rows.0, row.0, rest.0));
            let mut tail = row;
            for _ in names {
                let Ok((symbol, next)) = self.cons_pair(tail) else { break };
                cells.push((tail.0, symbol.0, next.0));
                tail = next;
            }
            rows = rest;
        }
        cells
    }
    /// Whether the alternative families' alist names other families than
    /// the state last observed, read without allocating. A malformed or
    /// circular one reads as renamed, for `font_alternative_state' to
    /// report.
    fn font_alternatives_renamed(&self) -> bool {
        let mut rows = self.font_alternative_family_value();
        for names in self.display_state.font_alternatives.family_alist() {
            let Ok((row, rest)) = self.cons_pair(rows) else { return true };
            let mut tail = row;
            for name in names {
                let Ok((symbol, next)) = self.cons_pair(tail) else { return true };
                if self.alternative_name(symbol) != Some(name.as_str()) { return true; }
                tail = next;
            }
            if tail != Value::NIL { return true; }
            rows = rest;
        }
        rows != Value::NIL
    }
    pub fn font_selection_order(&self) -> [romacs_layout_input::FontSelectionAttribute; 4] {
        self.display_state.font_selection_order.order()
    }
    pub fn font_selection_state(&self) -> romacs_layout_input::FontSelectionState {
        self.display_state.font_selection_order
    }
    pub fn display_default_face(&self) -> Result<Face> {
        self.snapshot_face("default")
    }
    /// The terminal's sixteen base colours: the `ansi-color-*' faces'
    /// foregrounds, Alacritty's where the theme holds no such face.
    /// Cached per `face_revision` on `DisplayState`.
    pub(super) fn terminal_ansi(&self) -> [[u8; 3]; 16] {
        const NAMES: [&str; 8] = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"];
        if let Some(cached) = self.display_state.terminal_ansi_colors {
            return cached;
        }
        std::array::from_fn(|i| {
            let name = format!("ansi-color-{}{}", if i < 8 { "" } else { "bright-" }, NAMES[i % 8]);
            self.snapshot_face(&name).map_or(crate::terminal::DEFAULT_ANSI[i], |face| face.foreground)
        })
    }

    pub(super) fn warm_terminal_ansi(&mut self) {
        if self.display_state.terminal_ansi_colors.is_none() {
            self.display_state.terminal_ansi_colors = Some(self.terminal_ansi());
        }
    }
    /// The face NAME as painting realizes it: one that is no face paints
    /// in the default face (`painted_face').
    pub(crate) fn display_face(&self, name: &str) -> Result<Face> {
        let fresh;
        let table = match &self.display_state.face_table {
            Some(table) => self.display_state.table(table),
            None => { fresh = self.face_table_for(0, &romacs_face::Remap::empty(), false)?; &fresh }
        };
        Ok(table.face(self.named(table, name).unwrap_or(FaceHandle(0))))
    }
    /// Once per face change, realize the badge's colours apart from the
    /// window face table, so text snapshots need not carry its faces.
    fn busy_badge_colors(&mut self) -> Result<[[u8; 3]; 2]> {
        if let Some(colors) = self.display_state.busy_badge_colors { return Ok(colors); }
        #[cfg(test)]
        BUSY_COLOR_RESOLUTIONS.with(|count| count.set(count.get() + 1));
        let table = self.face_table_for(0, &romacs_face::Remap::empty(), false)?;
        let face = |name| table.face(self.named(&table, name).unwrap_or(FaceHandle(0)));
        let colors = [face("font-lock-comment-face").foreground, face("romacs-layer-glass").background];
        self.display_state.busy_badge_colors = Some(colors);
        Ok(colors)
    }
    /// Commit scalar display mutations only after the frozen frame has painted.
    pub fn display_apply_journal(&mut self) -> bool {
        let mut changed = false;
        self.referrers();
        let (windows, objects) = (self.referrers.as_ref().map_or(&[][..], |r| &r.windows), &mut self.objects);
        for &i in windows {
            if let Object::Window(w) = objects.entry_mut(i)
                && let Some(next) = w.pending_vscroll.take()
                && next != w.vscroll_px
            {
                w.vscroll_px = next;
                changed = true;
            }
        }
        if changed {
            self.display_state.version += 1;
        }
        changed
    }
    /// Record a display diagnostic the host reports after the paint.
    pub(crate) fn display_diagnostic(&mut self, text: String) {
        self.display_state.diagnostics.get_mut().push(text);
    }
    pub fn take_display_diagnostics(&mut self) -> Vec<String> {
        std::mem::take(self.display_state.diagnostics.get_mut())
    }
    /// How a window-system frame shows a character no font has a glyph for:
    /// `glyphless-char-display''s `no-font' extra slot, as
    /// lookup_glyphless_char_display reads it for C -1, the graphical half
    /// of a cons, nil or any other method being `empty-box'.
    pub(crate) fn no_font_display(&mut self) -> romacs_layout_input::NoFont {
        use romacs_layout_input::NoFont;
        let slot = self.known_slot(crate::known::Known::GlyphlessCharDisplay);
        let table = self.variable_value(slot).unwrap_or(Value::NIL);
        let method = match self.object_if(table) { Some(Object::CharTable(t)) => t.extras().first().copied().unwrap_or(Value::NIL), _ => Value::NIL };
        let method = self.cons_pair_if(method).map_or(method, |(graphical, _)| graphical);
        if method == self.known_symbol(crate::known::Known::HexCode) { NoFont::HexCode }
        else if method == self.known_symbol(crate::known::Known::ThinSpace) { NoFont::ThinSpace }
        else if let Some(text) = self.str_view(method).and_then(|view| view.as_str().map(str::to_owned)) { NoFont::Acronym(text) }
        else { NoFont::EmptyBox }
    }
}

//! Redisplay hooks, point visibility, window scroll hooks, fontification,
//! and tree-sitter deferred/ahead parse scheduling.
use super::{Bands, mode_line};
use crate::{Form, Result, Value, Vm, coordinates::ByteOffset, data::Object, window};

/// What a window does about tree-sitter faces this frame
/// (`Vm::treesit_parse_pending`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Plain {
    /// It fontifies.
    No,
    /// It keeps the faces it has: its parse is on a thread, or a small
    /// edit shows before its parse.
    Kept,
    /// Its buffer's first parse has not landed: it takes stopgap faces.
    First,
}

/// Which part of a window's redisplay `Vm::redisplay_and_build_mode_line`
/// does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Pass {
    /// Point kept visible and the text fontified.
    Layout,
    /// The mode and header lines expanded.
    Bands,
}

/// What fontifying a window's text ahead of its layout did
/// (`Vm::fontify_ahead`).
#[derive(Clone, Copy)]
enum Ahead {
    /// Nothing: the window fontifies after its layout.
    Not,
    /// The window's text from START to END is fontified, the window
    /// reading STATE after (`Vm::window_text_state`).
    Done { start: usize, end: usize, state: (u64, u64, Value) },
    /// Its Lisp deleted the window.
    Gone,
}

impl Vm {
    /// prepare_menu_bars's WINDOWS: nil while only the selected window
    /// needs redisplay; else, once a buffer or the selection changed, those
    /// that do (needs_no_redisplay): every window showing that buffer, the
    /// windows selection left and reached, one whose point moved, or all, the
    /// mini-window too, when a window's size did; t for a window not shown
    /// yet, as GNU for a change to the frame.
    pub(crate) fn pre_redisplay_windows(&mut self) -> Result<Value> {
        let (selected, leaves, windows) = (self.selected_window_value()?, self.leaf_windows()?, self.displayed_windows());
        let (mut buffers, mut picked, mut moved, mut all) = (vec![], vec![], vec![], false);
        for &window in &windows {
            let (width, height) = self.window_body_size(window)?;
            let key = self.shown_key(window, width, height)?;
            let point = self.window_point_value(window)?.integer_value();
            let id = self.window(window)?.id;
            let hooked = self.display_state.hooked.as_ref();
            match hooked.unwrap_or(&self.display_state.shown).get(&id) {
                // A collection may have moved what a saved key names.
                Some(shown) if hooked.is_some() && shown.key.collections != key.collections => all = true,
                Some(shown) if !shown.key.same_size(&key) => all = true,
                Some(shown) if shown.key.same_display(&key) => {
                    // Selection flags the window it left and the one it reached.
                    if shown.key.selected_id != key.selected_id && [shown.key.selected_id, key.selected_id].contains(&id) { picked.push(window); }
                    else if point != Some(shown.point) { moved.push(window); }
                }
                Some(_) => buffers.push(key.buffer),
                // A mini-window or child frame's window keeps no record.
                None if !leaves.contains(&window) => {}
                None => return Ok(Value::TRUE),
            }
        }
        // Point alone asks for nothing beyond the selected window.
        if buffers.is_empty() && picked.is_empty() && !all { return Ok(Value::NIL); }
        let list: Vec<Value> = windows.into_iter().filter(|&v| all || picked.contains(&v) || moved.contains(&v)
            || self.window(v).is_ok_and(|w| buffers.contains(&w.buffer))).collect();
        if list.iter().all(|&w| w == selected) { return Ok(Value::NIL); }
        Ok(self.list_value(&list))
    }
    /// Fredisplay's part VM2 does inside a command (VM2-REDISPLAY1): each
    /// live window's point visibility (`keep_point_visible'), its buffer
    /// current and at the text height the next layout gives it, so
    /// `window-start' and `window-end' answer what the screen will show
    /// once the command ends: isearch's lazy highlighting, after `sit-for',
    /// highlights the window the match scrolled into view. Only once a host
    /// lays the frame out; nothing is painted.
    pub(crate) fn redisplay_point_visibility_now(&mut self) -> Result<Vec<Value>> {
        if !self.redisplays() { return Ok(Vec::new()); }
        let root = self.slot("#:vm2-redisplay-window");
        let saved = self.slot("#:vm2-redisplay-saved-buffer");
        self.set_var(saved, self.buffer_cell());
        let outcome = self.redisplay_point_visibility_windows(root);
        if self.buffer_state(self.var(saved)).is_ok_and(|b| b.live) {
            self.set_buffer_cell(self.var(saved));
        }
        self.set_var(saved, Value::UNBOUND);
        self.set_var(root, Value::UNBOUND);
        outcome
    }
    fn redisplay_point_visibility_windows(&mut self, root: usize) -> Result<Vec<Value>> {
        let mut scrolled = Vec::new();
        for v in self.leaf_windows()? {
            let w = self.window(v)?;
            if !w.live() || w.mini || w.height == 0 { continue; }
            let [_, below] = self.window_dividers(v)?;
            let height = self.window(v)?.height.saturating_sub(below + self.window_tab_line_height(v)?);
            // As redisplay_window_inner: less the mode and header lines.
            let format = self.window_band_format(v)?;
            let header = crate::window::Windows::new(self).header_line_format(v).map_err(crate::forwarded::fault_text)?;
            let bands = self.window_state.line * (u32::from(format.is_some()) + u32::from(header != Value::NIL));
            self.set_var(root, v);
            self.set_buffer_cell(self.window(v)?.buffer);
            let moved = self.keep_point_visible(self.var(root), height.saturating_sub(bands))?;
            if self.window_scroll_changed(self.var(root), moved)? {
                scrolled.push(self.var(root));
            }
        }
        Ok(scrolled)
    }
    /// Check and record a distinct `window-start` change for WINDOW in
    /// `DisplayState::shown`; returns whether `window-scroll-functions` should fire.
    fn window_scroll_changed(&mut self, window: Value, moved: bool) -> Result<bool> {
        let Ok(w) = self.window(window) else { return Ok(false) };
        if !w.live() { return Ok(false); }
        let (id, buffer, start_marker) = (w.id, w.buffer, w.start);
        let cur = self.marker_position_value(start_marker)?.integer_value().unwrap_or(1);
        let changed = match self.display_state.shown.get_mut(&id) {
            Some(shown) if shown.reported_start != cur => { shown.reported_start = cur; true }
            Some(_) => false,
            None => moved,
        };
        if !changed { return Ok(false); }
        let rha = self.slot("run-hook-with-args");
        Ok(self.buffer_known(buffer, crate::known::Known::WindowScrollFunctions)? != Value::NIL
            && !matches!(self.slots[rha].function, Value::UNBOUND | Value::NIL))
    }
    /// Run `window-scroll-functions` for the window rooted at ROOT (host/paint path).
    fn run_window_scroll_functions_for(&mut self, root: usize) {
        let window = self.var(root);
        // REENTRY(call_prepared_source_propagating, clean): window is rooted in ROOT; callers re-read it from ROOT after
        let _ = self.call_prepared_source_propagating("(lambda (w) (romacs--redisplay-scroll-functions w))", &[window]);
    }
    /// GNU `redisplay_window` order for one window: make its buffer current,
    /// keep point visible and lay its text out, then `display_mode_line`
    /// (`src/xdisp.c:28200`) with that window's own -- possibly
    /// buffer-local -- `mode-line-format`. PASS says which part: the
    /// window in ROOT's point visibility and fontification (its start and
    /// text may change), or its bands, which a full redisplay expands once
    /// its text is converted, as GNU displays the mode lines last.
    pub(super) fn redisplay_and_build_mode_line(&mut self, root: usize, buffer_slot: usize, height: u32, pass: Pass) -> Result<Bands> {
        let saved = self.slot("#:vm2-band-saved-current-buffer");
        self.set_var(saved, self.buffer_cell());
        self.set_buffer_cell(self.var(buffer_slot));
        let outcome = self.redisplay_window_inner(root, buffer_slot, height, pass);
        if self.buffer_state(self.var(saved)).is_ok_and(|b| b.live) {
            self.set_buffer_cell(self.var(saved));
        }
        self.set_var(saved, Value::UNBOUND);
        outcome
    }
    fn redisplay_window_inner(&mut self, root: usize, buffer_slot: usize, height: u32, pass: Pass) -> Result<Bands> {
        let layout = pass == Pass::Layout;
        if self.window(self.var(root))?.mini {
            if !layout { return Ok(Bands::default()); }
            let plan = self.fontify_plan(root, buffer_slot)?;
            return self.redisplay_window_fontify(root, buffer_slot, height, plan, Ahead::Not).map(|_| Bands::default());
        }
        // Convert before entering Lisp: neither traversal tails nor environments
        // are retained as untraced heap Values across a collecting :eval. An
        // object with no source spelling displays as GNU's *invalid* where it
        // is itself an element (`mode_line_form`).
        let window = self.var(root);
        let format = self.window_band_format(window)?;
        // The header line window_wants_header_line gives the window, its
        // parameter's or its buffer's format.
        let header = crate::window::Windows::new(self).header_line_format(window).map_err(crate::forwarded::fault_text)?;
        let header = (header != Value::NIL).then(|| self.mode_line_form(header));
        let band_height = self.window_state.line * (u32::from(format.is_some()) + u32::from(header.is_some()));
        let text_height = height.saturating_sub(band_height);
        if layout {
            // What the window showed from its start is fontified before it
            // is laid out again, as GNU's iterator fontifies what it lays
            // out: one layout then serves point's visibility and the range
            // shown.
            let plan = self.fontify_plan(root, buffer_slot)?;
            let ahead = match plan { Some(Plain::No) => crate::display_stats::timed(crate::display_stats::Phase::Fontify, || self.fontify_ahead(root, buffer_slot))?, _ => Ahead::Not };
            if matches!(ahead, Ahead::Gone) { return Ok(Bands::default()); }
            let moved = crate::display_stats::timed(crate::display_stats::Phase::Visibility, || self.keep_point_visible(self.var(root), text_height))?;
            if self.window_scroll_changed(self.var(root), moved)? {
                self.run_window_scroll_functions_for(root);
                if !self.window(self.var(root)).is_ok_and(window::Window::live) { return Ok(Bands::default()); }
                let buf = self.window(self.var(root))?.buffer;
                self.set_var(buffer_slot, buf);
                self.set_buffer_cell(buf);
            }
            crate::display_stats::timed(crate::display_stats::Phase::Fontify, || self.redisplay_window_fontify(root, buffer_slot, text_height, plan, ahead))?;
            return Ok(Bands::default());
        }
        if format.is_none() && header.is_none() { return Ok(Bands::default()); }
        self.display_state.building_band = true;
        let outcome = (|| {
            let state = self.mode_line_state(root, buffer_slot, text_height)?;
            let [header_line, mode_line] = crate::display_stats::timed(crate::display_stats::Phase::Bands, || self.expand_bands(root, buffer_slot, &state, [header.as_ref(), format.as_ref()]))?;
            Ok(Bands { header_line, mode_line })
        })();
        self.display_state.building_band = false;
        outcome
    }
    /// The mode-line FORMS (header line, mode line) of the window in ROOT
    /// showing the buffer in BUFFER_SLOT, the current one, expanded over
    /// STATE as GNU's display_mode_lines expands them: with the window's
    /// point in its buffer and the window selected.
    fn expand_bands(&mut self, root: usize, buffer_slot: usize, state: &mode_line::SpecState,
                    forms: [Option<&Form>; 2]) -> Result<[Option<mode_line::Band>; 2]> {
        // GNU redisplay_window installs a non-selected window's point before
        // display_mode_lines (xdisp.c:20620-20641), then restores buffer point
        // (21626-21645). Do this after visibility has finalized window-point:
        // that pass can move the window marker for a forced window-start.
        let buffer = self.var(buffer_slot);
        self.mirror_shown(buffer)?;
        let Ok(b) = self.shown_text(buffer) else {
            return Err("Unicode display buffer required".into());
        };
        let begv = b.char_of_byte(b.accessible().start)?.0 + 1;
        let zv = b.char_of_byte(b.accessible().end)?.0 + 1;
        // The buffer's own point, as GNU saves PT: a unibyte buffer's display
        // mirror shows a point past ZV clipped, which must not come back.
        let text = self.text(buffer)?;
        let saved_point = text.char_of_byte(text.point())?;
        let real_selected = self.selected_window_value()?;
        if self.var(root) != real_selected {
            let point = self.window_point_value(self.var(root))?.as_integer()?;
            let point = Value::integer(point.clamp(begv as i64, zv as i64))?;
            self.set_buffer_point_for_window(self.var(root), point)?;
        }
        // GNU display_mode_lines (xdisp.c:28114-28156) selects W only
        // while evaluating its band, without select-window's point effects.
        // The saved selection is a slot root; the temporary selection belongs
        // to the Frame, so both edges move with a collecting :eval.
        let saved = self.slot("#:vm2-band-saved-selected-window");
        self.set_var(saved, real_selected);
        self.frame_mut(self.frame_value_peek())?.selected = self.var(root);
        // display_mode_lines builds the header line before the mode line.
        self.display_state.formatting_band += 1;
        let outcome = (|| Ok([
            forms[0].map(|form| self.mode_line_expand(form, state, mode_line::Target::Display)).transpose()?,
            forms[1].map(|form| self.mode_line_expand(form, state, mode_line::Target::Display)).transpose()?,
        ]))();
        self.display_state.formatting_band -= 1;
        self.frame_mut(self.frame_value_peek())?.selected = self.var(saved);
        self.set_var(saved, Value::UNBOUND);
        // Resolve the traced buffer again after collecting :eval, restoring
        // by character position if Lisp changed its text. As GNU's restore
        // (xdisp.c redisplay_window) does in either kind of buffer, a saved
        // point before BEGV goes to BEGV and one beyond ZV to the true end, Z.
        let buffer = self.var(buffer_slot);
        let mut text = self.text_mut(buffer)?;
        let read = text.read();
        let accessible = read.accessible();
        let point = if saved_point < read.char_of_byte(accessible.start)? {
            accessible.start
        } else if saved_point > read.char_of_byte(accessible.end)? {
            ByteOffset(read.len_bytes())
        } else {
            read.byte_of_char(saved_point)?
        };
        text.set_point(point);
        // snapshot_window_inner chooses the band face after restoration,
        // using the real selection, not the temporary evaluation context.
        outcome
    }
    /// GNU `handle_fontified_prop` (`xdisp.c:4667`) from START to END of
    /// the current buffer, which WINDOW shows (`fontify_walk`): a signal
    /// from a function is logged and never ends redisplay, and any other
    /// failure becomes a display diagnostic. False when
    /// `fontification-functions` is nil or the walk finds nowhere to call
    /// it (`fontify_next`), so no Lisp ran.
    fn fontify_range(&mut self, window: Value, start: usize, end: usize) -> Result<bool> {
        let functions = self.slot("fontification-functions");
        if self.variable_value(functions)? == Value::NIL {
            return Ok(false);
        }
        let at = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        let first = match crate::prim::fontify_next(self, window, at(start), at(end), false) {
            Ok(Some(first)) => first,
            // Nothing to call at: no Lisp runs.
            Ok(None) => return Ok(false),
            Err(_) => {
                self.display_state.diagnostics.get_mut().push("fontification: the walk could not start".into());
                return Ok(false);
            }
        };
        if let Err(error) = self.fontify_walk(window, first, at(end)) {
            self.display_state.diagnostics.get_mut().push(format!("fontification: {error}"));
        }
        // Lisp ran: no row converted before it stands, whatever it touched.
        self.display_state.walks.clear();
        Ok(true)
    }
    /// Fontify the rows the window shows, then re-derive what that Lisp may
    /// have changed: the window's buffer, which becomes current again as GNU
    /// restores it after `fontification-functions`. Text or a window start
    /// the Lisp changed can bring other rows into view, so the whole range
    /// is fontified again, a bounded number of times as GNU's redisplay
    /// retries. Faces alone it changed can show text past the end walked (a
    /// smaller face): that text is fontified as GNU's iterator fontifies
    /// what it reaches, while the end keeps growing, which point-max bounds.
    /// False if Lisp deleted the window.
    /// PLAN is the window's `fontify_plan`; AHEAD, what `fontify_ahead`
    /// walked, its first pass: what follows walks only what the layout shows
    /// past it.
    fn redisplay_window_fontify(&mut self, root: usize, buffer_slot: usize, text_height: u32, plan: Option<Plain>, ahead: Ahead) -> Result<bool> {
        match plan {
            None | Some(Plain::Kept) => return Ok(true),
            Some(Plain::First) => {
                let Some(view) = self.treesit_view_tree(root, buffer_slot, text_height)? else {
                    self.treesit_stopgap(root, text_height)?;
                    return Ok(true);
                };
                let shown = self.redisplay_window_fontify_range(root, buffer_slot, text_height, Ahead::Not);
                Vm::treesit_view_end(view);
                return shown;
            }
            Some(Plain::No) => {}
        }
        self.redisplay_window_fontify_range(root, buffer_slot, text_height, ahead)
    }
    /// Fontify the rows the window in ROOT shows, the walk
    /// `redisplay_window_fontify' describes.
    fn redisplay_window_fontify_range(&mut self, root: usize, buffer_slot: usize, text_height: u32, ahead: Ahead) -> Result<bool> {
        let mut range = self.displayed_range(self.var(root), text_height)?;
        if let (Ahead::Done { start, end, state }, Some((from, to))) = (ahead, range)
            && from == start && self.window_text_state(root)? == state {
            range = (to > end).then_some((end, to));
        }
        let mut tries = 1;
        while let Some((start, end)) = range {
            let shown = self.window_text_state(root)?;
            let ran = self.fontify_range(self.var(root), start, end)?;
            let w = self.window(self.var(root))?;
            if !w.live() {
                return Ok(false);
            }
            let buffer = w.buffer;
            self.set_var(buffer_slot, buffer);
            self.set_buffer_cell(buffer);
            let now = self.window_text_state(root)?;
            if !ran || now == shown {
                break;
            }
            let next = self.displayed_range(self.var(root), text_height)?;
            range = if (now.1, now.2) == (shown.1, shown.2) {
                // Only properties changed: the text now in view past END.
                next.filter(|&(_, later)| later > end).map(|(_, later)| (end, later))
            } else if tries < 3 {
                tries += 1;
                next
            } else {
                None
            };
        }
        Ok(true)
    }
    /// How the window in ROOT fontifies this frame, decided once a frame
    /// (`treesit_parse_pending` keeps count): None when
    /// `fontification-functions` is nil, the text then shown as it is.
    fn fontify_plan(&mut self, root: usize, buffer_slot: usize) -> Result<Option<Plain>> {
        let functions = self.slot("fontification-functions");
        if self.variable_value(functions)? == Value::NIL {
            if let Some(text) = self.treesit_text_of(self.var(buffer_slot))? { text.unshown.fontified(); }
            return Ok(None);
        }
        self.treesit_parse_pending(root, buffer_slot).map(Some)
    }
    /// Fontify ahead of its layout the text the window in ROOT showed when
    /// last laid out (its record, `Laid`) from the same start of the same
    /// buffer in the same size, through that layout's end, where a layout
    /// will answer (`may_lay_out`) and the start stands: forced, or point
    /// within that text. The layout that follows reads the faces it paints
    /// with, so one serves point's visibility and the range shown alike;
    /// with no such record the window fontifies after its layout.
    fn fontify_ahead(&mut self, root: usize, buffer_slot: usize) -> Result<Ahead> {
        let window = self.var(root);
        if !self.may_lay_out(window)? { return Ok(Ahead::Not); }
        let (width, height) = self.window_body_size(window)?;
        let key = self.shown_key(window, width, height)?;
        let w = self.window(window)?;
        let (id, buffer, forced) = (w.id, w.buffer, w.force_start);
        let Some(end) = self.display_state.laid.get(&id).filter(|(known, _)| known.same_view(&key)).map(|(_, laid)| laid.end) else {
            return Ok(Ahead::Not);
        };
        let Ok(b) = self.shown_text(buffer) else { return Ok(Ahead::Not) };
        let start = usize::try_from(key.start).unwrap_or(1).max(1);
        // A byte of the text the record laid out: an edit since can leave
        // it inside a character.
        let mut byte = end.min(b.accessible().end.0);
        if byte < b.len_bytes() && b.boundary(ByteOffset(byte)).is_err() { byte = b.char_start_before(byte); }
        let end = b.char_of_byte(ByteOffset(byte))?.0 + 1;
        let point = usize::try_from(self.window_point_value(window)?.as_integer()?).unwrap_or(0);
        if start >= end || !(forced || (start..=end).contains(&point)) { return Ok(Ahead::Not); }
        let before = self.window_text_state(root)?;
        self.fontify_range(window, start, end)?;
        // Its Lisp may have collected and moved the window and its buffer:
        // only ROOT's and BUFFER_SLOT's traced copies are current.
        let w = self.window(self.var(root))?;
        if !w.live() { return Ok(Ahead::Gone); }
        let (shown, switched) = (w.buffer, w.buffer != self.var(buffer_slot));
        self.set_var(buffer_slot, shown);
        self.set_buffer_cell(shown);
        let after = self.window_text_state(root)?;
        // A walk whose Lisp showed another buffer, or changed the text or
        // the start, is no first pass: the range shown is walked afresh.
        if switched || (after.1, after.2) != (before.1, before.2) { return Ok(Ahead::Not); }
        Ok(Ahead::Done { start, end, state: after })
    }
    /// The view tree the window in ROOT fontifies from while its buffer's
    /// first whole parse runs (`treesit::view`): none when the rows it
    /// shows are fontified already, or its parsers can take none.
    fn treesit_view_tree(&mut self, root: usize, buffer_slot: usize, text_height: u32) -> Result<Option<crate::treesit::view::View>> {
        let window = self.var(root);
        let Some((start, end)) = self.displayed_range(window, text_height)? else { return Ok(None) };
        let at = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        if !matches!(crate::prim::fontify_next(self, window, at(start), at(end), false), Ok(Some(_))) {
            return Ok(None);
        }
        let buffer = self.var(buffer_slot);
        let Ok(b) = self.shown_text(buffer) else { return Ok(None) };
        let (from, to) = (b.byte_of_char(crate::coordinates::CharOffset(start - 1))?.0, b.byte_of_char(crate::coordinates::CharOffset(end - 1))?.0);
        self.treesit_view_begin(buffer, from, to)
    }
    /// The window in ROOT, waiting for its first parse, takes the stopgap
    /// faces of the rows it shows (`romacs-treesit--stopgap`,
    /// `lisp/romacs-treesit.el`): lexical faces from the syntax table
    /// and the mode's keywords, which the landing's fontification replaces.
    fn treesit_stopgap(&mut self, root: usize, text_height: u32) -> Result<()> {
        let window = self.var(root);
        let Some((start, end)) = self.displayed_range(window, text_height)? else { return Ok(()) };
        let position = |n: usize| Value::integer(i64::try_from(n).unwrap_or(i64::MAX));
        let args = [window, position(start)?, position(end)?];
        let call = "(lambda (window start end) (when (fboundp 'romacs-treesit--stopgap) (romacs-treesit--stopgap window start end)))";
        // REENTRY(call_prepared_source_raw, clean): the arguments are fixnums and the window, which slots[root] holds and nothing reads back after the call
        if let Err(error) = self.call_prepared_source_raw(call, &args) {
            self.display_state.diagnostics.get_mut().push(format!("fontification: {error}"));
        }
        Ok(())
    }
    /// Whether the window in ROOT fontifies now, keeps the faces it has
    /// for the frame a landing parse wakes (`land_treesit`), or waits for
    /// the first parse of the buffer in BUFFER_SLOT: fontifying would wait
    /// for the parse.
    fn treesit_parse_pending(&mut self, root: usize, buffer_slot: usize) -> Result<Plain> {
        let id = self.window(self.var(root))?.id;
        let buffer = self.var(buffer_slot);
        // A first parse on its thread: the window takes stopgap faces until
        // it lands, as for a visit's early parse.
        if self.treesit_first_running(buffer)? {
            if !self.treesit_redisplay.plain.contains(&id) {
                self.treesit_redisplay.plain.push(id);
            }
            return Ok(Plain::First);
        }
        // A reparse on its thread: the window keeps the faces it has, and
        // the landing wakes the frame that fontifies it (`land_treesit').
        if self.treesit_redisplay.deferred.is_some() && self.treesit_ahead_running(buffer)? {
            if !self.treesit_redisplay.plain.contains(&id) {
                self.treesit_redisplay.plain.push(id);
            }
            return Ok(Plain::Kept);
        }
        // Its small edit shows before its parse (`defer_parse').
        if self.treesit_redisplay.deferred.as_ref().is_some_and(|kept| kept.contains(&id)) {
            return Ok(Plain::Kept);
        }
        // A frame that skips `pre-redisplay-functions' fontifies no buffer
        // still to reparse, its reparse landed or not: fontifying would
        // take the reparse without `treesit--pre-redisplay', and lose the
        // ranges it changed. The window keeps its faces for the next frame:
        // the one a running parse's landing wakes, which defers no more, or
        // with none running the one owed at once (`deferred_parse_done').
        if self.treesit_redisplay.deferred.is_some() && self.treesit_reparse_pending(buffer)? {
            if !self.treesit_redisplay.running {
                self.treesit_redisplay.deferred.iter_mut().for_each(|kept| kept.push(id));
            } else if !self.treesit_redisplay.plain.contains(&id) {
                self.treesit_redisplay.plain.push(id);
            }
            return Ok(Plain::Kept);
        }
        let Some(text) = self.treesit_text_of(buffer)? else { return Ok(Plain::No) };
        text.unshown.fontified();
        if self.process_jobs.wake().is_none() {
            self.treesit_view_landed(buffer)?;
            return Ok(Plain::No);
        }
        let pending = self.treesit_early_pending(buffer)?;
        if pending && !self.treesit_redisplay.plain.contains(&id) {
            self.treesit_redisplay.plain.push(id);
        }
        if !pending {
            self.treesit_view_landed(buffer)?;
        }
        Ok(if pending { Plain::First } else { Plain::No })
    }
    /// BUFFER's text, its base's for an indirect one; none for a killed buffer.
    pub(crate) fn treesit_text_of(&mut self, buffer: Value) -> Result<Option<&mut crate::annotations::AnnotatedBuffer>> {
        let base = match self.object(buffer)? {
            Object::Buffer(b) if b.base != Value::NIL => b.base,
            Object::Buffer(_) => buffer,
            _ => return Ok(None),
        };
        match self.object_mut(base)? {
            Object::Buffer(text) => Ok(Some(text)),
            _ => Ok(None),
        }
    }
    /// `romacs-treesit-show-before-parse': the largest edit a frame shows
    /// before parsing it, in bytes; nothing is shown so when it is not a
    /// positive number.
    pub(crate) fn treesit_show_limit(&mut self) -> i64 {
        let slot = self.slot("romacs-treesit-show-before-parse");
        self.variable_value(slot).ok().and_then(|limit| limit.integer_value()).unwrap_or(0)
    }
    /// Whether BUFFER's small edit is still due its parse this frame
    /// (`Unshown::small`, `Registry::reparse_due`) once the parse before
    /// the frame (`treesit_parse_now`) had its try. LIMIT holds
    /// `romacs-treesit-show-before-parse' for the frame, read only for a
    /// text edited since a frame last fontified it.
    fn treesit_small_edit_left(&mut self, buffer: Value, limit: &mut Option<i64>) -> Result<bool> {
        if self.treesit_text_of(buffer)?.is_none_or(|text| text.unshown.edited() == 0) {
            return Ok(false);
        }
        let limit = *limit.get_or_insert_with(|| self.treesit_show_limit());
        let shared = self.treesit_shared(buffer)?;
        if !self.treesit_text_of(buffer)?.is_some_and(|text| text.unshown.small(limit) && text.treesit.reparse_due(shared)) {
            return Ok(false);
        }
        let budget = self.treesit_parse_budget();
        Ok(!(budget > 0 && self.treesit_parse_now(buffer, budget)?))
    }
    /// Whether BUFFER, whose text has no parser, shows its small edit before
    /// fontifying it: a buffer that asks so (`romacs-fontify-after-frame',
    /// classic C's) and has fontification functions, its text edited since
    /// a frame last fontified it by LIMIT bytes at most (`Unshown::small`),
    /// by typing: the last command `self-insert-command', whose character
    /// inherits the face it is drawn with. A yank's text has none.
    fn fontify_after_frame(&mut self, buffer: Value, limit: &mut Option<i64>) -> Result<bool> {
        if self.treesit_text_of(buffer)?.is_none_or(|text| text.unshown.edited() == 0) {
            return Ok(false);
        }
        let set = |value: Result<Value>| value.is_ok_and(|value| value != Value::NIL && value != Value::UNBOUND);
        let (asks, functions) = (self.slot("romacs-fontify-after-frame"), self.slot("fontification-functions"));
        if !set(self.value_in_buffer(asks, buffer)) || !set(self.value_in_buffer(functions, buffer)) {
            return Ok(false);
        }
        let (last, typed) = (self.slot("real-last-command"), self.intern("self-insert-command"));
        if self.variable_value(last)? != typed {
            return Ok(false);
        }
        let limit = *limit.get_or_insert_with(|| self.treesit_show_limit());
        Ok(self.treesit_text_of(buffer)?.is_some_and(|text| text.unshown.small(limit)))
    }
    /// `romacs-treesit-parse-budget': the parser's progress checks (a
    /// hundred parser operations each) a frame may spend parsing a small
    /// edit before it shows it; none when it is not a positive number, the
    /// most a parse can count when it is larger.
    fn treesit_parse_budget(&mut self) -> u32 {
        let slot = self.slot("romacs-treesit-parse-budget");
        let budget = self.variable_value(slot).ok().and_then(|budget| budget.integer_value()).unwrap_or(0);
        u32::try_from(budget.max(0)).unwrap_or(u32::MAX)
    }
    /// Parse a small edit due in a shown buffer before the next frame, if
    /// its parse fits `romacs-treesit-parse-budget' (`treesit_parse_now'):
    /// the frame shows it with its final faces. Past the budget, build the
    /// frame without that parse: a typed character reaches the screen while
    /// the parser is still to run, as a first parse's text does
    /// (`land_treesit'). It carries the faces it inherited;
    /// `pre-redisplay-functions', which ask for the parse, and
    /// fontification wait for a later frame: the next, unless keys come
    /// first, whose frames are built so too until their edits pass the
    /// limit. A frame with no edit since parses, so the faces cannot
    /// starve, and tells the hooks every change since the last frame that
    /// ran them.
    ///
    /// Where the session can be woken, the parse of such an edit starts on
    /// a thread here (`treesit::ahead`), and frames keep being built this
    /// way until it lands: the parse then costs the evaluator nothing, and
    /// no key waits for it.
    pub fn defer_parse(&mut self) -> Result<()> {
        use crate::treesit::ahead::State;
        let (mut running, mut kept, mut limit) = (false, Vec::new(), None);
        for window in self.displayed_windows() {
            let buffer = self.window(window)?.buffer;
            // A text with no parser has nothing to parse: it shows first
            // only what its buffer fontifies after the frame.
            if self.treesit_text_of(buffer)?.is_none_or(|text| text.treesit.is_empty()) {
                if self.fontify_after_frame(buffer, &mut limit)? { kept.push(window); }
                continue;
            }
            let due = self.treesit_small_edit_left(buffer, &mut limit)?;
            let treeless = !self.treesit_has_tree(buffer)?;
            match self.treesit_run_ahead(buffer, due)? {
                State::Running => {
                    running = true;
                    // Its landing wakes the frame that runs the hooks this one defers.
                    if treeless {
                        let id = self.window(window)?.id;
                        if !self.treesit_redisplay.plain.contains(&id) {
                            self.treesit_redisplay.plain.push(id);
                        }
                    }
                }
                // The trees are there: this frame's parsers take them.
                State::Landed => {}
                State::None if due => kept.push(window),
                State::None => {}
            }
        }
        if !running && kept.is_empty() {
            return Ok(());
        }
        let mut ids = Vec::with_capacity(kept.len());
        for window in kept {
            let buffer = self.window(window)?.buffer;
            if let Some(text) = self.treesit_text_of(buffer)? { text.unshown.kept(); }
            ids.push(self.window(window)?.id);
        }
        self.treesit_redisplay.deferred = Some(ids);
        self.treesit_redisplay.running = running;
        let shown = self.display_state.shown.clone();
        self.display_state.hooked.get_or_insert(shown);
        Ok(())
    }
    /// `redisplay' ran the hooks: they have been told what changed so far.
    pub(crate) fn pre_redisplay_ran(&mut self) {
        self.display_state.hooked = None;
    }
    /// The frame `defer_parse' started is out: whether it left a window
    /// unparsed that no running parse's landing wakes, which the next frame
    /// parses unless a key comes first.
    pub fn deferred_parse_done(&mut self) -> bool {
        let Some(windows) = self.treesit_redisplay.deferred.take() else { return false };
        // Windows waiting for a thread's parse are woken by its landing.
        if windows.is_empty() {
            return false;
        }
        for id in windows {
            self.display_state.repaint_window(id);
        }
        true
    }
    /// Whether a parse landed with windows left plain: they are laid out
    /// again, as an unchanged window is not, and fontify if theirs was it.
    pub fn land_treesit(&mut self) -> bool {
        let landed = !self.treesit_redisplay.plain.is_empty() && crate::treesit::take_early_landed();
        if landed {
            for id in std::mem::take(&mut self.treesit_redisplay.plain) {
                self.display_state.repaint_window(id);
            }
        }
        landed
    }
    /// What decides the rows a live window shows: its buffer's edits
    /// (MODIFF, which property changes advance), its character edits
    /// (CHARS_MODIFF) and its start.
    fn window_text_state(&self, root: usize) -> Result<(u64, u64, Value)> {
        let w = self.window(self.var(root))?;
        let start = self.marker_position_value(w.start)?;
        let state = self.buffer_state(w.buffer)?;
        Ok((state.modiff, state.chars_modiff, start))
    }
}

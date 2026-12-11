//! Terminal session bindings, O(1) registry, single-buffer alternate screen
//! switching, and incremental delta publication.

use std::sync::Arc;

use crate::coordinates::ByteOffset;
use crate::data::Object;
use crate::{HashMap, Value, Vm};
use super::edits::{TerminalBatch, TerminalDelta, TerminalEdit, TerminalPublication};
use super::passthrough::PassthroughConfig;
use super::sideband::SidebandState;
use super::style::{TerminalCursorShape, TerminalPalette, TerminalStyles};

#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct SavedView {
    pub(crate) window: Value,
    pub(crate) buffer: Value,
    pub(crate) point: Value,
    pub(crate) start: Value,
    pub(crate) old_point: Value,
    pub(crate) hscroll: i64,
    pub(crate) min_hscroll: i64,
    pub(crate) suspend_auto_hscroll: bool,
}

#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct SavedIndirect {
    pub(crate) buffer: Value,
    pub(crate) point_marker: Value,
    pub(crate) begv_marker: Value,
    pub(crate) zv_marker: Value,
    pub(crate) overlay_values: HashMap<romacs_store::overlays::OverlayId, Value>,
    pub(crate) markers: Vec<Value>,
    pub(crate) overlays: Vec<Value>,
}

#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct DormantScreen {
    pub(crate) buffer: Value,
    pub(crate) away: Vec<Value>,
    pub(crate) views: Vec<SavedView>,
    pub(crate) indirects: Vec<SavedIndirect>,
    pub(crate) styles: TerminalStyles,
    pub(crate) text_revision: Option<u64>,
    pub(crate) cursor_byte: usize,
    pub(crate) screen_start_byte: usize,
}

/// Pending host-originated metadata notifications drained by Lisp.
#[expect(clippy::struct_excessive_bools, reason = "distinct pending terminal event flags")]
#[derive(Default, romacs_snapshot::Snapshot)]
pub(crate) struct PendingEvents {
    pub(crate) title_changed: bool,
    pub(crate) cwd_changed: bool,
    pub(crate) bell_rang: bool,
    pub(crate) exited: bool,
    pub(crate) clipboard: Option<String>,
    pub(crate) attach_failed: Option<String>,
}

impl PendingEvents {
    pub(crate) fn any(&self) -> bool {
        self.title_changed
            || self.cwd_changed
            || self.bell_rang
            || self.exited
            || self.clipboard.is_some()
            || self.attach_failed.is_some()
    }
}

#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct TerminalBinding {
    pub(crate) buffer: Value,
    pub(crate) session: u64,
    pub(crate) revision: Option<u64>,
    pub(crate) text_revision: Option<u64>,
    pub(crate) dormant: Option<DormantScreen>,
    /// Windows showing the buffer that do not follow the terminal cursor.
    pub(crate) away: Vec<Value>,
    pub(crate) columns: u16,
    pub(crate) rows: u16,
    pub(crate) styles: TerminalStyles,
    pub(crate) default_colors: [Option<[u8; 3]>; 2],
    pub(crate) palette: TerminalPalette,
    pub(crate) cursor_byte: usize,
    pub(crate) screen_start_byte: usize,
    pub(crate) cursor_shape: TerminalCursorShape,
    pub(crate) alternate: bool,
    pub(crate) screen_gen: u64,
    pub(crate) title: Option<String>,
    pub(crate) cwd: Option<String>,
    pub(crate) bell: u64,
    pub(crate) was_running: bool,
    pub(crate) attach_notified: bool,
    pub(crate) events: PendingEvents,
    pub(crate) sideband: SidebandState,
    /// Cached keymap generation confirming `send_command` is not remapped.
    pub(crate) unremapped: Option<(u64, bool)>,
    pub(crate) unremapped_maps: Vec<Value>,
}

impl TerminalBinding {
    pub(crate) fn new(buffer: Value, session: u64, columns: u16, rows: u16) -> Self {
        Self {
            buffer,
            session,
            revision: None,
            text_revision: None,
            dormant: None,
            away: Vec::new(),
            columns,
            rows,
            styles: TerminalStyles::default(),
            default_colors: [None; 2],
            palette: Arc::from([]),
            cursor_byte: 0,
            screen_start_byte: 0,
            cursor_shape: TerminalCursorShape::Block,
            alternate: false,
            screen_gen: 0,
            title: None,
            cwd: None,
            bell: 0,
            was_running: true,
            attach_notified: false,
            events: PendingEvents::default(),
            sideband: SidebandState::default(),
            unremapped: None,
            unremapped_maps: Vec::new(),
        }
    }

    /// Whether Lisp has metadata or sideband changes to drain here.
    pub(crate) fn has_events(&self) -> bool {
        self.events.any() || self.sideband.events.any()
    }

    pub(crate) fn visit_values(&mut self) -> impl Iterator<Item = &mut Value> {
        std::iter::once(&mut self.buffer)
            .chain(&mut self.away)
            .chain(&mut self.unremapped_maps)
            .chain(self.dormant.iter_mut().flat_map(|screen| {
                std::iter::once(&mut screen.buffer)
                    .chain(&mut screen.away)
                    .chain(screen.views.iter_mut().flat_map(|v| {
                        [&mut v.window, &mut v.buffer, &mut v.point, &mut v.start, &mut v.old_point]
                    }))
                    .chain(screen.indirects.iter_mut().flat_map(|ind| {
                        [&mut ind.buffer, &mut ind.point_marker, &mut ind.begv_marker, &mut ind.zv_marker]
                            .into_iter()
                            .chain(ind.overlay_values.values_mut())
                            .chain(&mut ind.markers)
                            .chain(&mut ind.overlays)
                    }))
            }))
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = Value> + '_ {
        std::iter::once(self.buffer)
            .chain(self.away.iter().copied())
            .chain(self.unremapped_maps.iter().copied())
            .chain(self.dormant.iter().flat_map(|screen| {
                std::iter::once(screen.buffer)
                    .chain(screen.away.iter().copied())
                    .chain(screen.views.iter().flat_map(|v| [v.window, v.buffer, v.point, v.start, v.old_point]))
                    .chain(screen.indirects.iter().flat_map(|ind| {
                        [ind.buffer, ind.point_marker, ind.begv_marker, ind.zv_marker]
                            .into_iter()
                            .chain(ind.overlay_values.values().copied())
                            .chain(ind.markers.iter().copied())
                            .chain(ind.overlays.iter().copied())
                    }))
            }))
    }
}

/// Indexed collection of active terminal bindings and Lisp passthrough config.
#[derive(Default, romacs_snapshot::Snapshot)]
pub(crate) struct TerminalRegistry {
    pub(crate) bindings: Vec<TerminalBinding>,
    by_session: HashMap<u64, usize>,
    pub(crate) passthrough: Option<PassthroughConfig>,
}

impl TerminalRegistry {
    pub(crate) fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.bindings.len()
    }

    pub(crate) fn push(&mut self, binding: TerminalBinding) {
        let index = self.bindings.len();
        self.by_session.insert(binding.session, index);
        self.bindings.push(binding);
    }

    pub(crate) fn index_of_session(&self, session: u64) -> Option<usize> {
        self.by_session.get(&session).copied()
    }

    pub(crate) fn get_by_session(&self, session: u64) -> Option<&TerminalBinding> {
        self.index_of_session(session).map(|i| &self.bindings[i])
    }

    pub(crate) fn remove_at(&mut self, index: usize) -> TerminalBinding {
        let removed = self.bindings.remove(index);
        self.by_session.clear();
        for (i, binding) in self.bindings.iter().enumerate() {
            self.by_session.insert(binding.session, i);
        }
        removed
    }

    pub(crate) fn has_pending_events(&self) -> bool {
        self.bindings.iter().any(TerminalBinding::has_events)
    }

    /// Resolve a marker's logical user buffer when its backing buffer is a
    /// terminal's private dormant screen buffer (returns `Some(user_buf)`).
    pub(crate) fn logical_buffer_for_marker(&self, marker: Value, marker_buffer: Value) -> Option<Value> {
        for b in &self.bindings {
            let Some(screen) = &b.dormant else { continue };
            if screen.buffer != marker_buffer {
                continue;
            }
            for ind in &screen.indirects {
                if ind.markers.contains(&marker) {
                    return Some(ind.buffer);
                }
            }
            return Some(b.buffer);
        }
        None
    }

    /// Find the saved dormant indirect markers (`point`, `begv`, `zv`) owning
    /// `marker` in `marker_buffer`.
    pub(crate) fn dormant_indirect_markers(&self, marker: Value, marker_buffer: Value) -> Option<(Value, Value, Value)> {
        for b in &self.bindings {
            let Some(screen) = &b.dormant else { continue };
            if screen.buffer != marker_buffer {
                continue;
            }
            for ind in &screen.indirects {
                if ind.markers.contains(&marker) {
                    return Some((ind.point_marker, ind.begv_marker, ind.zv_marker));
                }
            }
        }
        None
    }

    pub(crate) fn visit_values(&mut self) -> impl Iterator<Item = &mut Value> {
        let config = self.passthrough.iter_mut().flat_map(PassthroughConfig::visit_values);
        let bindings = self.bindings.iter_mut().flat_map(TerminalBinding::visit_values);
        config.chain(bindings)
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = Value> + '_ {
        let config = self.passthrough.iter().flat_map(PassthroughConfig::values);
        let bindings = self.bindings.iter().flat_map(TerminalBinding::values);
        config.chain(bindings)
    }
}

fn edited_point(point: usize, edit: &TerminalEdit) -> usize {
    if point <= edit.bytes.start {
        point
    } else if point >= edit.bytes.end {
        edit.bytes.start + edit.text.len() + point - edit.bytes.end
    } else {
        edit.bytes.start + (point - edit.bytes.start).min(edit.text.len())
    }
}

impl Vm {
    /// Attach the terminal service before creating terminal buffers.
    ///
    /// # Errors
    /// Returns an error if terminal sessions are still open or error declarations fail.
    pub fn set_terminal_host(&mut self, host: Option<Box<dyn super::TerminalHost>>) -> Result<(), String> {
        if !self.terminal_bindings.is_empty() {
            return Err("Terminal sessions must be closed before replacing their host".into());
        }
        if host.is_some() {
            self.declare_terminal_errors()?;
        }
        let host = host.map(|h| Box::new(crate::host_calls::Counted(h)) as Box<dyn super::TerminalHost>);
        self.ui_set(host, |ui| &mut ui.terminal_host);
        Ok(())
    }

    /// Declare `romacs-terminal-not-running` error condition.
    ///
    /// # Errors
    /// Returns an error if evaluating the condition declaration fails.
    pub fn declare_terminal_errors(&mut self) -> Result<(), String> {
        // REENTRY(eval_source_raw, boundary): world build or host setup declaring a constant error: no caller Values
        self.eval_source_raw(
            "(put 'romacs-terminal-not-running 'error-conditions '(romacs-terminal-not-running error)) \
             (put 'romacs-terminal-not-running 'error-message \"Terminal is not running\")",
        )?;
        Ok(())
    }

    /// O(1) lookup of a buffer's terminal binding via `BufferState::terminal`.
    pub(crate) fn terminal_binding_for_buffer(&self, buffer: Value) -> Option<&TerminalBinding> {
        let session = self.buffer_state(buffer).ok()?.terminal?;
        self.terminal_bindings.get_by_session(session).filter(|b| b.buffer == buffer)
    }

    /// Query input flags without materializing terminal history.
    ///
    /// # Errors
    /// Returns an error if no host is attached or SESSION is unknown.
    pub fn terminal_input_state(&mut self, session: u64) -> Result<super::TerminalInputState, String> {
        self.with_terminal_host(|host| host.input_state(session))?
    }

    /// Send explicit input to a live terminal session.
    ///
    /// # Errors
    /// Returns an error if no host is attached or writing fails.
    pub fn terminal_send(&mut self, session: u64, bytes: &[u8]) -> Result<(), String> {
        self.with_terminal_host(|host| host.send(session, bytes))?
    }

    pub(crate) fn terminal_send_on_screen(&mut self, session: u64, alternate: bool, screen_gen: u64, bytes: &[u8]) -> Result<bool, String> {
        self.with_terminal_host(|host| host.send_on_screen(session, alternate, screen_gen, bytes))?
    }

    /// Resize the terminal grid and PTY as one native operation.
    ///
    /// # Errors
    /// Returns an error if dimensions are zero or the host rejects the resize.
    pub fn terminal_resize(&mut self, session: u64, columns: u16, rows: u16) -> Result<(), String> {
        if columns == 0 || rows == 0 {
            return Err("Invalid terminal geometry".into());
        }
        self.with_terminal_host(|host| host.resize(session, columns, rows))?
    }

    /// Whether idle/background service work is needed, including hidden terminals.
    pub fn has_terminals(&self) -> bool {
        !self.terminal_bindings.is_empty()
    }

    /// Whether any terminal has undrained metadata events (title, cwd, bell, clipboard).
    pub fn has_terminal_events(&self) -> bool {
        self.terminal_bindings.has_pending_events()
    }

    /// Apply publications to their buffers; return whether a displayed buffer changed.
    ///
    /// # Errors
    /// Returns an error if applying a publication to its buffer fails.
    pub fn poll_terminal_output(&mut self) -> Result<bool, String> {
        let Ok(ready) = self.with_terminal_host(super::TerminalHost::changed_sessions) else {
            return Ok(false);
        };
        if self.terminal_bindings.is_empty() {
            return Ok(false);
        }
        self.ensure_windows()?;
        let mut changed = false;
        let mut index = 0;
        while index < self.terminal_bindings.len() {
            let (buffer, session, revision) = {
                let b = &self.terminal_bindings.bindings[index];
                (b.buffer, b.session, b.revision)
            };
            if !self.live_buffer_value(buffer) {
                self.close_terminal_binding(session)?;
                changed |= self.buffer_text_is_displayed(buffer)?;
                continue;
            }
            if revision.is_none() || ready.contains(&session) {
                let update = self.with_terminal_host(|host| host.publication(session))??;
                if self.apply_terminal_output(index, update)? {
                    changed |= self.buffer_text_is_displayed(buffer)?;
                }
            }
            if self.note_terminal_exit(index, session) {
                changed |= self.buffer_text_is_displayed(buffer)?;
            }
            index += 1;
        }
        Ok(changed)
    }

    fn note_terminal_exit(&mut self, index: usize, session: u64) -> bool {
        if !self.terminal_bindings.bindings[index].was_running {
            return false;
        }
        if self.terminal_input_state(session).is_ok_and(|state| state.running) {
            return false;
        }
        let binding = &mut self.terminal_bindings.bindings[index];
        binding.was_running = false;
        binding.events.exited = true;
        true
    }

    pub(crate) fn close_terminal_binding(&mut self, session: u64) -> Result<(), String> {
        let Some(index) = self.terminal_bindings.index_of_session(session) else {
            return Ok(());
        };
        self.with_terminal_host(|host| host.close(session))??;
        let leave_alt = {
            let b = &self.terminal_bindings.bindings[index];
            b.alternate
                && self.live_buffer_value(b.buffer)
                && b.dormant.as_ref().is_some_and(|s| self.live_buffer_value(s.buffer))
        };
        if leave_alt {
            self.switch_terminal_screen(index)?;
        }
        let binding = self.terminal_bindings.remove_at(index);
        self.terminal_ended(session, binding.buffer);
        if let Some(screen) = binding.dormant
            && self.live_buffer_value(screen.buffer)
        {
            self.kill_buffer_model(screen.buffer)?;
        }
        Ok(())
    }

    fn apply_terminal_output(&mut self, index: usize, update: TerminalPublication) -> Result<bool, String> {
        match update {
            TerminalPublication::Pending => Ok(false),
            TerminalPublication::Disconnected => {
                let (session, notified) = {
                    let b = &self.terminal_bindings.bindings[index];
                    (b.session, b.attach_notified)
                };
                if !notified
                    && let Ok(Some(err)) = self.with_terminal_host(|host| host.attach_error(session))
                {
                    let b = &mut self.terminal_bindings.bindings[index];
                    b.attach_notified = true;
                    b.events.attach_failed = Some(err);
                }
                Ok(true)
            }
            TerminalPublication::Delta(batch) => {
                let session = self.terminal_bindings.bindings[index].session;
                let revision = batch.revision;
                let result = self.apply_terminal_batch(index, *batch);
                let applied = matches!(result, Ok(true));
                let ack = self.with_terminal_host(|host| host.published(session, revision, applied));
                result.and_then(|ok| ack?.map(|()| ok))
            }
        }
    }

    fn apply_terminal_batch(&mut self, index: usize, mut batch: TerminalBatch) -> Result<bool, String> {
        if batch.base != 0 && self.terminal_bindings.bindings[index].revision != Some(batch.base) {
            return Ok(false);
        }
        let needs_dormant = self.terminal_bindings.bindings[index].dormant.is_none()
            && (batch.alternate_screen || batch.grids.iter().any(|g| g.alternate_screen));
        if needs_dormant {
            self.create_dormant_buffer(index)?;
        }
        for grid in &mut batch.grids {
            if !self.validate_terminal_grid(index, batch.base, grid)? {
                return Ok(false);
            }
        }
        if batch.alternate_screen != self.terminal_bindings.bindings[index].alternate {
            self.switch_terminal_screen(index)?;
        }
        let grids = std::mem::take(&mut batch.grids);
        let updated_inactive = grids.iter().any(|g| g.alternate_screen != batch.alternate_screen);
        let mut output = false;
        for mut grid in grids {
            let links = std::mem::take(&mut grid.links);
            let from = grid.keep_styles.len();
            let buffer = if grid.alternate_screen == batch.alternate_screen {
                output |= grid.edits.iter().any(|edit| !edit.bytes.is_empty() || !edit.text.is_empty());
                self.update_terminal_buffer(index, &grid.edits, grid.cursor_byte, grid.screen_start_byte)?;
                self.terminal_bindings.bindings[index].styles.replace(grid.keep_styles, grid.styles);
                self.terminal_bindings.bindings[index].buffer
            } else {
                self.update_dormant_grid(index, grid)?
            };
            self.link_terminal_text(index, buffer, from, links)?;
        }
        self.note_terminal_output(index, output)?;
        self.apply_batch_metadata(index, batch, updated_inactive);
        Ok(true)
    }

    /// Queue `romacs-term-output-hook` for binding INDEX when its shown text
    /// changed and the hook has functions in its buffer.
    fn note_terminal_output(&mut self, index: usize, output: bool) -> Result<(), String> {
        let buffer = self.terminal_bindings.bindings[index].buffer;
        if output && !self.terminal_bindings.bindings[index].sideband.events.output {
            let slot = self.slot("romacs-term-output-hook");
            let hook = self.value_in_buffer(slot, buffer)?;
            self.terminal_bindings.bindings[index].sideband.events.output = hook != Value::NIL && hook != Value::UNBOUND;
        }
        Ok(())
    }

    fn apply_batch_metadata(&mut self, index: usize, batch: TerminalBatch, updated_inactive: bool) {
        let binding = &mut self.terminal_bindings.bindings[index];
        if batch.base == 0
            && !updated_inactive
            && let Some(screen) = &mut binding.dormant
        {
            screen.text_revision = None;
        }
        binding.default_colors = batch.default_colors;
        binding.palette = batch.palette;
        binding.cursor_shape = batch.cursor_shape;
        binding.screen_gen = batch.screen_gen;
        binding.revision = Some(batch.revision);
        if batch.title != binding.title {
            binding.title = batch.title;
            binding.events.title_changed = true;
        }
        let host_changed = binding.sideband.apply(batch.sideband);
        if batch.cwd.is_some() && (host_changed || batch.cwd != binding.cwd) {
            binding.cwd = batch.cwd;
            binding.events.cwd_changed = true;
        }
        if batch.bell > binding.bell {
            binding.bell = batch.bell;
            binding.events.bell_rang = true;
        }
        if let Some(clip) = batch.clipboard {
            binding.events.clipboard = Some(clip);
        }
    }

    fn validate_terminal_grid(&self, index: usize, base: u64, delta: &mut TerminalDelta) -> Result<bool, String> {
        let binding = &self.terminal_bindings.bindings[index];
        let (buffer, revision) = if delta.alternate_screen == binding.alternate {
            (binding.buffer, binding.text_revision)
        } else {
            let Some(screen) = &binding.dormant else { return Ok(false) };
            (screen.buffer, screen.text_revision)
        };
        let Object::Buffer(text) = self.object(buffer)? else { return Ok(false) };
        if base == 0 || revision.is_none() {
            let [edit] = delta.edits.as_mut_slice() else { return Ok(false) };
            if edit.bytes != (0..0) {
                return Ok(false);
            }
            delta.keep_styles = 0..0;
            if !narrow_full_replace(text, edit) {
                delta.edits.clear();
            }
        } else if revision != Some(text.edits_revision()) {
            return Ok(false);
        }
        Ok(delta.validate(text).is_ok())
    }

    fn update_dormant_grid(&mut self, index: usize, delta: TerminalDelta) -> Result<Value, String> {
        let buffer = self.terminal_bindings.bindings[index]
            .dormant
            .as_ref()
            .ok_or("Missing terminal screen")?
            .buffer;
        let Object::Buffer(text) = self.object(buffer)? else { return Err("Missing terminal buffer".into()) };
        let point = delta.edits.iter().rev().fold(text.point.0, edited_point);
        self.apply_terminal_edits(buffer, &delta.edits)?;
        let revision = self.finish_terminal_text(buffer, point)?;
        let inactive = self.terminal_bindings.bindings[index]
            .dormant
            .as_mut()
            .ok_or("Missing terminal screen")?;
        inactive.styles.replace(delta.keep_styles, delta.styles);
        inactive.cursor_byte = delta.cursor_byte;
        inactive.screen_start_byte = delta.screen_start_byte;
        inactive.text_revision = Some(revision);
        Ok(buffer)
    }

    fn create_dormant_buffer(&mut self, index: usize) -> Result<(), String> {
        let main = self.terminal_bindings.bindings[index].buffer;
        let Object::Buffer(text) = self.object(main)? else { return Err("Missing terminal buffer".into()) };
        let name = format!(" {} backing", text.state.name.as_deref().unwrap_or("terminal"));
        let buffer = self.create_named_buffer(&name, true)?;
        self.terminal_bindings.bindings[index].dormant = Some(DormantScreen {
            buffer,
            away: Vec::new(),
            views: Vec::new(),
            indirects: Vec::new(),
            styles: TerminalStyles::default(),
            text_revision: None,
            cursor_byte: 0,
            screen_start_byte: 0,
        });
        Ok(())
    }

    fn switch_terminal_screen(&mut self, index: usize) -> Result<(), String> {
        let primary = self.terminal_bindings.bindings[index].buffer;
        let dormant_buffer = self.terminal_bindings.bindings[index]
            .dormant
            .as_ref()
            .ok_or("Missing terminal screen")?
            .buffer;
        let selected = self.selected_window_value()?;
        let windows = self.terminal_family_windows(primary)?;
        let leaving_alternate = self.terminal_bindings.bindings[index].alternate;
        let saved = if leaving_alternate {
            Vec::new()
        } else {
            self.save_terminal_views(&windows, selected)?
        };
        let incoming_indirects = {
            let screen = self.terminal_bindings.bindings[index]
                .dormant
                .as_mut()
                .ok_or("Missing terminal screen")?;
            std::mem::take(&mut screen.indirects)
        };
        let outgoing_indirects = self.swap_terminal_text(primary, dormant_buffer, incoming_indirects)?;
        let binding = &mut self.terminal_bindings.bindings[index];
        let other = binding.dormant.as_mut().ok_or("Missing terminal screen")?;
        other.indirects = outgoing_indirects;
        std::mem::swap(&mut binding.styles, &mut other.styles);
        std::mem::swap(&mut binding.away, &mut other.away);
        std::mem::swap(&mut binding.text_revision, &mut other.text_revision);
        std::mem::swap(&mut binding.cursor_byte, &mut other.cursor_byte);
        std::mem::swap(&mut binding.screen_start_byte, &mut other.screen_start_byte);
        if leaving_alternate {
            other.away.clear();
        }
        binding.alternate = !binding.alternate;
        let restore = std::mem::replace(&mut other.views, saved);
        self.apply_screen_window_views(leaving_alternate, &windows, &restore, selected)
    }

    fn apply_screen_window_views(
        &mut self,
        leaving_alternate: bool,
        windows: &[Value],
        restore: &[SavedView],
        selected: Value,
    ) -> Result<(), String> {
        if leaving_alternate {
            for view in restore {
                if self.live_buffer_value(view.buffer)
                    && self.window(view.window).is_ok_and(|w| w.live() && w.buffer == view.buffer)
                {
                    self.restore_terminal_view(view.buffer, view, selected)?;
                }
                self.detach_saved_view(view)?;
            }
        } else {
            for &window in windows {
                let w = self.window_mut(window)?;
                (w.hscroll, w.min_hscroll, w.suspend_auto_hscroll) = (0, 0, false);
            }
        }
        Ok(())
    }

    fn update_terminal_buffer(&mut self, index: usize, edits: &[TerminalEdit], cursor: usize, screen: usize) -> Result<(), String> {
        let buffer = self.terminal_bindings.bindings[index].buffer;
        self.prune_away(index)?;
        let selected = self.selected_window_value()?;
        let follow = self.window(selected)?.buffer != buffer
            || !self.terminal_bindings.bindings[index].away.contains(&selected);
        let following = self.following_windows(index)?;
        let Object::Buffer(text) = self.object(buffer)? else { return Err("Terminal requires a Unicode buffer".into()) };
        let point = if follow { cursor } else { edits.iter().rev().fold(text.point.0, edited_point) };
        self.apply_terminal_edits(buffer, edits)?;
        let revision = self.finish_terminal_text(buffer, point)?;
        self.move_terminal_followers(buffer, cursor, screen, &following)?;
        let binding = &mut self.terminal_bindings.bindings[index];
        binding.cursor_byte = cursor;
        binding.screen_start_byte = screen;
        binding.text_revision = Some(revision);
        Ok(())
    }

    fn finish_terminal_text(&mut self, buffer: Value, point: usize) -> Result<u64, String> {
        let Object::Buffer(text) = self.object_mut(buffer)? else { return Err("Terminal requires a Unicode buffer".into()) };
        let accessible = text.accessible();
        let mut point = point.clamp(accessible.start.0, accessible.end.0);
        while text.char_of_byte(ByteOffset(point)).is_err() {
            point -= 1;
        }
        text.point = ByteOffset(point);
        // HOST(pure): the buffer's modified flag, not a file's
        text.state.set_modified(false);
        Ok(text.edits_revision())
    }

    fn apply_terminal_edits(&mut self, buffer: Value, edits: &[TerminalEdit]) -> Result<(), String> {
        if edits.is_empty() {
            return Ok(());
        }
        let index = buffer.index(0)? - 1;
        let marks = self.family_record(index);
        let Object::Buffer(text) = self.objects.entry_mut(index) else { unreachable!("terminal buffer") };
        let mut emptied = Vec::new();
        let applied = edits.iter().rev().try_for_each(|edit| {
            emptied.extend(text.replace_emptied(
                ByteOffset(edit.bytes.start)..ByteOffset(edit.bytes.end),
                edit.text.as_bytes(),
            )?);
            Ok::<(), String>(())
        });
        self.family_fetch(marks);
        applied?;
        self.evaporate_overlays(buffer, emptied)?;
        Ok(())
    }
}

fn narrow_full_replace(text: &crate::annotations::AnnotatedBuffer, edit: &mut TerminalEdit) -> bool {
    let old_len = text.len_bytes();
    let new = edit.text.as_bytes();
    let Some(mut prefix) = common_prefix_len(text, old_len, new) else {
        edit.bytes = 0..old_len;
        return true;
    };
    while prefix > 0 && !edit.text.is_char_boundary(prefix) {
        prefix -= 1;
    }
    if prefix == old_len && prefix == new.len() {
        return false;
    }
    let mut suffix = common_suffix_len(text, prefix, old_len, new);
    while suffix > 0 && !edit.text.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    edit.bytes = prefix..(old_len - suffix);
    edit.text = edit.text[prefix..(new.len() - suffix)].to_owned();
    true
}

fn common_prefix_len(text: &crate::annotations::AnnotatedBuffer, old_len: usize, new: &[u8]) -> Option<usize> {
    let chunks = text.store_text().chunks(0..old_len).ok()?;
    let mut prefix = 0usize;
    for (slice, _) in chunks {
        let bytes = match slice {
            romacs_store::Slice::Utf8(s) => s.as_bytes(),
            romacs_store::Slice::Verbatim(b) => b,
            romacs_store::Slice::Raw(_) => break,
        };
        let matched = bytes.iter().zip(&new[prefix..]).take_while(|(a, b)| a == b).count();
        prefix += matched;
        if matched < bytes.len() {
            break;
        }
    }
    Some(prefix)
}

fn common_suffix_len(text: &crate::annotations::AnnotatedBuffer, prefix: usize, old_len: usize, new: &[u8]) -> usize {
    let max_suffix = (old_len - prefix).min(new.len() - prefix);
    if max_suffix == 0 {
        return 0;
    }
    let Ok(tail) = text.store_text().chunks(prefix..old_len) else { return 0 };
    let slices: Vec<&[u8]> = tail
        .filter_map(|(s, _)| match s {
            romacs_store::Slice::Utf8(u) => Some(u.as_bytes()),
            romacs_store::Slice::Verbatim(b) => Some(b),
            romacs_store::Slice::Raw(_) => None,
        })
        .collect();
    if slices.iter().map(|s| s.len()).sum::<usize>() != old_len - prefix {
        return 0;
    }
    let mut suffix = 0usize;
    for bytes in slices.into_iter().rev() {
        let matched = bytes
            .iter()
            .rev()
            .zip(new[..new.len() - suffix].iter().rev())
            .take(max_suffix - suffix)
            .take_while(|(a, b)| a == b)
            .count();
        suffix += matched;
        if matched < bytes.len() || suffix == max_suffix {
            break;
        }
    }
    suffix
}

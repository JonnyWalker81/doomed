use super::*;
use crate::prim::Out;
use crate::terminal::binding::TerminalBinding;
use crate::terminal::keys::{TerminalKeyMode, character_event, encode, encode_mouse, symbol_event};
use crate::terminal::passthrough::PassthroughConfig;
use crate::terminal::style::TerminalCursorShape;
use crate::terminal::TerminalAttachStatus;

mod sideband;

fn attach_status_name(status: TerminalAttachStatus) -> &'static str {
    match status {
        TerminalAttachStatus::Connected => "connected",
        TerminalAttachStatus::Pending => "pending",
        TerminalAttachStatus::Failed => "failed",
    }
}

fn cursor_shape_name(shape: TerminalCursorShape) -> &'static str {
    match shape {
        TerminalCursorShape::Block => "block",
        TerminalCursorShape::Underline => "underline",
        TerminalCursorShape::Beam => "beam",
        TerminalCursorShape::Hollow => "hollow",
        TerminalCursorShape::Hidden => "hidden",
    }
}

impl Leaf<'_> {
    fn terminal_start_size(&mut self, buffer: Value, columns: Value, rows: Value) -> std::result::Result<(u16, u16), Fault> {
        if columns == Value::NIL && rows == Value::NIL {
            self.vm.ensure_windows().map_err(Fault::Error)?;
            let mut showing = Vec::new();
            for w in self.vm.leaf_windows().map_err(Fault::Error)? {
                if self.vm.window(w).map_err(Fault::Error)?.buffer == buffer {
                    showing.push(w);
                }
            }
            let control = self
                .vm
                .controlling_window(buffer, &showing)
                .map_err(Fault::Error)?
                .ok_or_else(|| Fault::Error("Terminal buffer is not shown in a window".into()))?;
            self.vm
                .stable_window_body(control)
                .map_err(Fault::Error)?
                .ok_or_else(|| Fault::Error("Window too small for a terminal".into()))
        } else {
            let size = |v: Value, what: &str| {
                v.as_integer()
                    .ok()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(|| Fault::Error(format!("Invalid terminal {what}")))
            };
            Ok((size(columns, "columns")?, size(rows, "rows")?))
        }
    }

    fn terminal_bind(
        &mut self,
        columns: Value,
        rows: Value,
        start: impl FnOnce(&mut dyn crate::TerminalHost, u16, u16) -> std::result::Result<u64, String>,
    ) -> Out {
        let buffer = self.current_buffer()?;
        let (columns, rows) = self.terminal_start_size(buffer, columns, rows)?;
        if self.vm.terminal_binding_for_buffer(buffer).is_some() {
            return Err(Fault::Error("Buffer already owns a terminal".into()));
        }
        let (session, value) = self
            .vm
            .with_terminal_host(|host| {
                let session = start(host, columns, rows)?;
                match i64::try_from(session).ok().and_then(|id| Value::integer(id).ok()) {
                    Some(value) => Ok((session, value)),
                    None => {
                        let _ = host.close(session);
                        Err("Terminal session identity exhausted".to_owned())
                    }
                }
            })
            .and_then(|started| started)
            .map_err(Fault::Error)?;
        self.vm.terminal_bindings.push(TerminalBinding::new(buffer, session, columns, rows));
        self.vm.buffer_state_mut(buffer).map_err(Fault::Error)?.terminal = Some(session);
        Ok(value)
    }

    pub(crate) fn terminal_create(&mut self, shell: Value, directory: Value, columns: Value, rows: Value) -> Out {
        let shell = self.string_text(shell)?;
        let directory = self.string_text(directory)?;
        self.terminal_bind(columns, rows, |host, columns, rows| host.create(&shell, &directory, columns, rows))
    }

    pub(crate) fn terminal_adopt(&mut self, handle: i64, columns: Value, rows: Value) -> Out {
        let handle = u64::try_from(handle).map_err(|_| Fault::Error("Invalid keeper handle".into()))?;
        let fds = self
            .vm
            .keeper
            .as_ref()
            .ok_or_else(|| "This session has no keeper attached".to_owned())
            .and_then(|keeper| Ok((keeper.duplicate(handle, 0)?, keeper.duplicate(handle, 1).ok())));
        self.terminal_bind(columns, rows, |host, columns, rows| {
            let (control, pty) = fds?;
            host.adopt(control, pty, columns, rows)
        })
    }

    pub(crate) fn terminal_helper_version(&mut self, session: i64) -> Out {
        let id = u64::try_from(session).map_err(|_| Fault::Error("Invalid terminal session".into()))?;
        let version = self.vm.with_terminal_host(|host| host.helper_version(id)).map_err(Fault::Error)?;
        match version {
            Some(v) => Value::integer(i64::from(v)).map_err(Fault::Error),
            None => Ok(Value::NIL),
        }
    }

    pub(crate) fn terminal_transport_counts(&mut self, session: i64) -> Out {
        let id = u64::try_from(session).map_err(|_| Fault::Error("Invalid terminal session".into()))?;
        let counts = self.vm.with_terminal_host(|host| host.transport_counts(id)).map_err(Fault::Error)?;
        Ok(match counts {
            Some((fulls, deltas)) => {
                let count = |n: u64| Value::integer(i64::try_from(n).unwrap_or(i64::MAX)).map_err(Fault::Error);
                let (fulls, deltas) = (count(fulls)?, count(deltas)?);
                self.cons(fulls, deltas)
            }
            None => Value::NIL,
        })
    }

    pub(crate) fn terminal_send(&mut self, session: i64, bytes: Value) -> Out {
        let bytes = self.string_view(bytes)?.bytes;
        let id = u64::try_from(session).map_err(|_| Fault::Error("Invalid terminal session".into()))?;
        let state = self.vm.terminal_input_state(id).map_err(Fault::Error)?;
        if !state.running {
            return Err(self.terminal_not_running(session));
        }
        self.vm.terminal_send(id, &bytes).map_err(Fault::Error)?;
        Ok(Value::NIL)
    }

    fn terminal_not_running(&mut self, session: i64) -> Fault {
        let condition = self.intern("romacs-terminal-not-running");
        let id = Value::integer(session).unwrap_or(Value::NIL);
        Fault::Signal(condition, self.cons(id, Value::NIL))
    }

    fn send_terminal_view(&mut self, id: u64, state: crate::TerminalInputState, bytes: &[u8]) -> Out {
        if !state.running {
            return Err(self.terminal_not_running(i64::try_from(id).unwrap_or(0)));
        }
        let window = self.vm.selected_window_value().map_err(Fault::Error)?;
        let shown = self.vm.window(window).map_err(Fault::Error)?.buffer;
        let ready = self
            .vm
            .terminal_bindings
            .get_by_session(id)
            .filter(|b| b.buffer == shown && b.alternate == state.alternate_screen && b.screen_gen == state.screen_gen)
            .map(|b| b.screen_gen);
        if let Some(screen_gen) = ready
            && self.vm.terminal_send_on_screen(id, state.alternate_screen, screen_gen, bytes).map_err(Fault::Error)?
        {
            return Ok(Value::NIL);
        }
        let condition = self.intern("user-error");
        let message = self.string("Wait for the active terminal screen");
        Err(Fault::Signal(condition, self.cons(message, Value::NIL)))
    }

    pub(crate) fn terminal_follow(&mut self, session: i64, follow: Value, window: Value) -> Out {
        let window = if window == Value::NIL {
            self.vm.selected_window_value().map_err(Fault::Error)?
        } else {
            window
        };
        self.vm.window(window).map_err(Fault::Error)?;
        let id = u64::try_from(session).map_err(|_| Fault::Error("Unknown terminal session".into()))?;
        let index = self
            .vm
            .terminal_bindings
            .index_of_session(id)
            .ok_or_else(|| Fault::Error("Unknown terminal session".into()))?;
        if follow == Value::NIL {
            let away = &mut self.vm.terminal_bindings.bindings[index].away;
            if !away.contains(&window) {
                away.push(window);
            }
        } else {
            self.vm.terminal_snap(index, window).map_err(Fault::Error)?;
        }
        Ok(follow)
    }

    pub(crate) fn terminal_track(&mut self) -> Out {
        self.vm.terminal_track().map_err(Fault::Error)?;
        Ok(Value::NIL)
    }

    pub(crate) fn terminal_paste(&mut self, session: i64, text: Value) -> Out {
        let text = self.string_text(text)?;
        let id = u64::try_from(session).map_err(|_| Fault::Error("Invalid terminal session".into()))?;
        let state = self.vm.terminal_input_state(id).map_err(Fault::Error)?;
        let bytes = if state.bracketed_paste {
            let mut bytes = b"\x1b[200~".to_vec();
            bytes.extend(text.bytes().filter(|&b| b != 0x1b && b != 0x03));
            bytes.extend_from_slice(b"\x1b[201~");
            bytes
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
        };
        self.send_terminal_view(id, state, &bytes)
    }

    pub(crate) fn terminal_close(&mut self, session: i64) -> Out {
        let id = u64::try_from(session).map_err(|_| Fault::Error("Invalid terminal session".into()))?;
        self.vm.close_terminal_binding(id).map_err(Fault::Error)?;
        Ok(Value::NIL)
    }

    pub(crate) fn terminal_encode_event(&mut self, event: Value, application_cursor: bool, kitty_flags: Value) -> Out {
        let kitty = if kitty_flags == Value::NIL {
            0
        } else {
            u8::try_from(kitty_flags.as_integer().map_err(Fault::Error)?).unwrap_or(0)
        };
        let bytes = self.event_bytes(event, TerminalKeyMode { application_cursor, kitty_flags: kitty })?;
        Ok(self.vm.make_lisp_string(bytes, false))
    }

    fn event_bytes(&mut self, event: Value, mode: TerminalKeyMode) -> std::result::Result<Vec<u8>, Fault> {
        let key = if let Ok(code) = event.as_integer() {
            character_event(code).ok_or_else(|| Fault::Error("Invalid character event".into()))?
        } else if event.tag() == 7 || event == Value::NIL || event == Value::TRUE {
            let name = self.symbol_name(event)?;
            return encode(symbol_event(&name), mode).map_err(Fault::Error);
        } else {
            return Ok(Vec::new());
        };
        encode(key, mode).map_err(Fault::Error)
    }

    pub(crate) fn terminal_send_event(&mut self, session: i64, event: Value) -> Out {
        let id = u64::try_from(session).map_err(|_| Fault::Error("Invalid terminal session".into()))?;
        let state = self.vm.terminal_input_state(id).map_err(Fault::Error)?;
        let bytes = self.event_bytes(event, state.key_mode())?;
        if bytes.is_empty() {
            return Ok(Value::NIL);
        }
        self.send_terminal_view(id, state, &bytes)
    }

    pub(crate) fn terminal_send_mouse(&mut self, session: i64, button: i64, col: i64, row: i64, pressed: bool) -> Out {
        let id = u64::try_from(session).map_err(|_| Fault::Error("Invalid terminal session".into()))?;
        let state = self.vm.terminal_input_state(id).map_err(Fault::Error)?;
        let button = u8::try_from(button).map_err(|_| Fault::Error("Invalid mouse button".into()))?;
        let col = u16::try_from(col).map_err(|_| Fault::Error("Invalid mouse column".into()))?;
        let row = u16::try_from(row).map_err(|_| Fault::Error("Invalid mouse row".into()))?;
        let Some(bytes) = encode_mouse(state.mouse_mode, button, col, row, pressed) else {
            return Ok(Value::NIL);
        };
        self.send_terminal_view(id, state, &bytes)
    }

    pub(crate) fn terminal_configure_passthrough(
        &mut self,
        mode_map_sym: Value,
        passthrough_map_sym: Value,
        alternate_map_sym: Value,
        send_command: Value,
        track_hook: Value,
    ) -> Value {
        self.vm.terminal_bindings.passthrough = Some(PassthroughConfig {
            mode_map_sym,
            passthrough_map_sym,
            alternate_map_sym,
            send_command,
            track_hook,
        });
        Value::NIL
    }

    pub(crate) fn terminal_drain_events(&mut self) -> Value {
        let mut drained = Vec::new();
        for binding in &mut self.vm.terminal_bindings.bindings {
            if !binding.has_events() {
                continue;
            }
            let ev = std::mem::take(&mut binding.events);
            drained.push((
                binding.buffer,
                (ev.title_changed, ev.title_changed.then(|| binding.title.clone()).flatten()),
                ev.cwd_changed.then(|| (binding.cwd.clone(), binding.sideband.cwd_host.clone())),
                (ev.bell_rang, ev.exited, ev.clipboard, ev.attach_failed),
                binding.sideband.drain(),
            ));
        }
        let mut list = Value::NIL;
        for (buffer, title, cwd, flags, sideband) in drained.into_iter().rev() {
            let mut items = vec![buffer];
            self.metadata_event_items(&mut items, title, cwd, flags);
            self.sideband_items(&mut items, sideband);
            let entry = self.vm.list_value(&items);
            list = self.cons(entry, list);
        }
        list
    }

    fn metadata_event_items(
        &mut self,
        items: &mut Vec<Value>,
        (title_changed, title): (bool, Option<String>),
        cwd: Option<(Option<String>, Option<String>)>,
        (bell, exited, clipboard, attach_failed): (bool, bool, Option<String>, Option<String>),
    ) {
        if title_changed {
            items.extend([self.intern(":title"), title.as_deref().map_or(Value::NIL, |s| self.string(s))]);
        }
        if let Some((cwd, host)) = cwd {
            items.extend([
                self.intern(":cwd"),
                cwd.as_deref().map_or(Value::NIL, |s| self.string(s)),
                self.intern(":cwd-host"),
                host.as_deref().map_or(Value::NIL, |s| self.string(s)),
            ]);
        }
        if bell {
            items.extend([self.intern(":bell"), Value::TRUE]);
        }
        if exited {
            items.extend([self.intern(":exited"), Value::TRUE]);
        }
        if let Some(text) = clipboard {
            items.extend([self.intern(":clipboard"), self.string(&text)]);
        }
        if let Some(error) = attach_failed {
            items.extend([self.intern(":attach-failed"), self.string(&error)]);
        }
    }

    pub(crate) fn terminal_state(&mut self, session: i64) -> Out {
        let id = u64::try_from(session).map_err(|_| Fault::Error("Invalid terminal session".into()))?;
        let state = self.vm.terminal_input_state(id).map_err(Fault::Error)?;
        let attach_error = self.vm.with_terminal_host(|host| host.attach_error(id)).ok().flatten();
        let selected = self.vm.selected_window_value().map_err(Fault::Error)?;
        let binding = self
            .vm
            .terminal_bindings
            .get_by_session(id)
            .ok_or_else(|| Fault::Error("Unknown terminal session".into()))?;
        let (buffer, published, cursor, screen, screen_pending, following, shape, bell, screen_gen) = (
            binding.buffer,
            binding.revision.is_some(),
            binding.cursor_byte,
            binding.screen_start_byte,
            binding.alternate != state.alternate_screen || binding.screen_gen != state.screen_gen,
            !binding.away.contains(&selected),
            binding.cursor_shape,
            binding.bell,
            binding.screen_gen,
        );
        let (title, cwd, hidden) = (
            binding.title.clone(),
            binding.cwd.clone(),
            if published { binding.styles.hidden_ranges(screen) } else { Vec::new() },
        );
        let mut items = self.terminal_state_flags(buffer, (screen_pending, following), state, shape, (bell, screen_gen))?;
        if let Some(error) = attach_error {
            items.extend([self.intern(":attach-error"), self.string(&error)]);
        }
        if let Some(title) = title {
            items.extend([self.intern(":title"), self.string(&title)]);
        }
        if let Some(cwd) = cwd {
            items.extend([self.intern(":cwd"), self.string(&cwd)]);
        }
        if published {
            self.push_terminal_positions(buffer, cursor, screen, &hidden, &mut items)?;
        }
        Ok(self.vm.list_value(&items))
    }

    fn push_terminal_positions(
        &mut self,
        buffer: Value,
        cursor: usize,
        screen: usize,
        hidden: &[std::ops::Range<usize>],
        items: &mut Vec<Value>,
    ) -> std::result::Result<(), Fault> {
        let (c, s, char_ranges) = {
            let crate::data::Object::Buffer(text) = self.vm.object(buffer).map_err(Fault::Error)? else {
                return Ok(());
            };
            let pos = |byte| text.char_of_byte(crate::coordinates::ByteOffset(byte)).map(|c| c.0 as i64 + 1);
            let c = pos(cursor).map_err(Fault::Error)?;
            let s = pos(screen).map_err(Fault::Error)?;
            let ranges: Vec<(i64, i64)> = hidden
                .iter()
                .filter_map(|r| Some((pos(r.start).ok()?, pos(r.end).ok()?)))
                .filter(|(a, b)| a < b)
                .collect();
            (c, s, ranges)
        };
        items.extend([
            self.intern(":cursor"),
            Value::integer(c).map_err(Fault::Error)?,
            self.intern(":screen-start"),
            Value::integer(s).map_err(Fault::Error)?,
        ]);
        if !char_ranges.is_empty() {
            let mut spans = Value::NIL;
            for (start, end) in char_ranges.into_iter().rev() {
                let pair = self.cons(
                    Value::integer(start).map_err(Fault::Error)?,
                    Value::integer(end).map_err(Fault::Error)?,
                );
                spans = self.cons(pair, spans);
            }
            items.extend([self.intern(":hidden-ranges"), spans]);
        }
        Ok(())
    }

    fn terminal_state_flags(
        &mut self,
        buffer: Value,
        (screen_pending, following): (bool, bool),
        state: crate::TerminalInputState,
        shape: TerminalCursorShape,
        (bell, screen_gen): (u64, u64),
    ) -> std::result::Result<Vec<Value>, Fault> {
        let flag = |on: bool| if on { Value::TRUE } else { Value::NIL };
        let mut items = vec![self.intern(":buffer"), buffer];
        if screen_pending {
            items.extend([self.intern(":screen-pending"), Value::TRUE]);
        }
        for (key, on) in [
            (":running", state.running),
            (":alternate", state.alternate_screen),
            (":bracketed-paste", state.bracketed_paste),
            (":application-cursor", state.application_cursor),
            (":following", following),
            (":shell-foreground", state.shell_foreground),
            (":focus-events", state.focus_events),
        ] {
            items.extend([self.intern(key), flag(on)]);
        }
        items.extend([
            self.intern(":screen-gen"),
            Value::integer(i64::try_from(screen_gen).unwrap_or(i64::MAX)).map_err(Fault::Error)?,
            self.intern(":attach-state"),
            self.intern(attach_status_name(state.attach_state)),
            self.intern(":mouse-mode"),
            Value::integer(i64::from(state.mouse_mode)).map_err(Fault::Error)?,
            self.intern(":kitty-flags"),
            Value::integer(i64::from(state.kitty_flags)).map_err(Fault::Error)?,
            self.intern(":cursor-shape"),
            self.intern(cursor_shape_name(shape)),
            self.intern(":bell"),
            Value::integer(i64::try_from(bell).unwrap_or(i64::MAX)).map_err(Fault::Error)?,
        ]);
        Ok(items)
    }

    pub(crate) fn terminal_running(&mut self, session: i64) -> Out {
        let id = u64::try_from(session).map_err(|_| Fault::Error("Invalid terminal session".into()))?;
        let running = self.vm.terminal_input_state(id).map_err(Fault::Error)?.running;
        Ok(if running { Value::TRUE } else { Value::NIL })
    }
}

//! Fast-path key passthrough to a following terminal without running the
//! Lisp command loop when GNU's keymap precedence resolves purely to sending
//! the key to the PTY.

use crate::coordinates::ByteOffset;
use crate::data::Object;
use crate::{CommandEvent, Value, Vm};
use super::keys::{character_event, encode, symbol_event};

/// Lisp symbols registered by `romacs-term` for fast-path key passthrough.
#[derive(Clone, Copy, Debug, romacs_snapshot::Snapshot)]
pub(crate) struct PassthroughConfig {
    pub(crate) mode_map_sym: Value,
    pub(crate) passthrough_map_sym: Value,
    pub(crate) alternate_map_sym: Value,
    pub(crate) send_command: Value,
    pub(crate) track_hook: Value,
}

impl PassthroughConfig {
    pub(crate) fn visit_values(&mut self) -> impl Iterator<Item = &mut Value> {
        [
            &mut self.mode_map_sym,
            &mut self.passthrough_map_sym,
            &mut self.alternate_map_sym,
            &mut self.send_command,
            &mut self.track_hook,
        ]
        .into_iter()
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = Value> {
        [self.mode_map_sym, self.passthrough_map_sym, self.alternate_map_sym, self.send_command, self.track_hook]
            .into_iter()
    }
}

impl Vm {
    fn buf_var(&mut self, buffer: Value, name: &str) -> Result<Value, String> {
        let slot = self.slot(name);
        let value = self.value_in_buffer(slot, buffer)?;
        Ok(if value == Value::UNBOUND { Value::NIL } else { value })
    }

    fn sym_var(&mut self, buffer: Value, sym: Value) -> Result<Value, String> {
        if sym.tag() != 7 {
            return Ok(Value::NIL);
        }
        let value = self.value_in_buffer(sym.index(7)? - 1, buffer)?;
        Ok(if value == Value::UNBOUND { Value::NIL } else { value })
    }

    fn passthrough_blocked_by_state(&mut self, buffer: Value, key: Value) -> Result<bool, String> {
        for level in ["romacs--minibuf-level", "romacs--command-loop-level"] {
            let slot = self.slot(level);
            if self.variable_value(slot)?.integer_value().is_some_and(|n| n > 0) {
                return Ok(true);
            }
        }
        for name in [
            "defining-kbd-macro",
            "executing-kbd-macro",
            "overriding-terminal-local-map",
            "overriding-local-map",
            "keyboard-translate-table",
        ] {
            if self.buf_var(buffer, name)? != Value::NIL {
                return Ok(true);
            }
        }
        for name in ["input-decode-map", "key-translation-map"] {
            let map = self.buf_var(buffer, name)?;
            if let Some(map) = self.resolve_keymap(map)
                && self.lookup_one_event(map, key, false, true) != Ok(Value::NIL)
            {
                return Ok(true);
            }
        }
        let method = self.buf_var(buffer, "input-method-function")?;
        Ok(method != Value::NIL && method != self.intern("list"))
    }

    fn passthrough_blocked_by_hooks(&mut self, buffer: Value, track_hook: Value) -> Result<bool, String> {
        for hook in ["pre-command-hook", "post-command-hook"] {
            let slot = self.slot(hook);
            let local = self.buf_var(buffer, hook)?;
            if local == self.var(slot) {
                continue;
            }
            let mut tail = local;
            for _ in 0..64 {
                let Ok((head, rest)) = self.cons_pair(tail) else { break };
                if head != track_hook && head != Value::TRUE {
                    return Ok(true);
                }
                tail = rest;
            }
            if tail != Value::NIL && self.cons_pair(tail).is_err() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn passthrough_blocked_by_properties(&mut self, buffer: Value) -> Result<bool, String> {
        let point = match self.object(buffer)? {
            Object::Buffer(text) if text.accessible() == (ByteOffset(0)..ByteOffset(text.len_bytes())) => {
                text.char_of_byte(text.point)?.0 as i64 + 1
            }
            _ => return Ok(true),
        };
        let at = Value::integer(point)?;
        for property in ["keymap", "local-map"] {
            let prop = self.intern(property);
            if self.get_char_property_values(at, prop, buffer)? != Value::NIL {
                return Ok(true);
            }
            if self.get_pos_property_values(at, prop, buffer).map_err(|_| "keymap property")? != Value::NIL {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn passthrough_blocked_by_minor_maps(
        &mut self,
        buffer: Value,
        key: Value,
        send: Value,
        remapped: Option<Value>,
    ) -> Result<bool, String> {
        let mut alists = Vec::new();
        let mut tail = self.buf_var(buffer, "emulation-mode-map-alists")?;
        for _ in 0..64 {
            let Ok((head, rest)) = self.cons_pair(tail) else { break };
            let resolved = if head.tag() == 7 { self.sym_var(buffer, head)? } else { head };
            alists.push(resolved);
            tail = rest;
        }
        alists.push(self.buf_var(buffer, "minor-mode-overriding-map-alist")?);
        alists.push(self.buf_var(buffer, "minor-mode-map-alist")?);
        for alist in alists {
            let mut tail = alist;
            for _ in 0..4096 {
                let Ok((entry, rest)) = self.cons_pair(tail) else { break };
                tail = rest;
                let Ok((variable, map)) = self.cons_pair(entry) else { continue };
                if variable.tag() != 7 || self.sym_var(buffer, variable)? == Value::NIL {
                    continue;
                }
                let Some(map) = self.resolve_keymap(map) else { continue };
                for (target, remap) in [(Some(key), false), (Some(send), true), (remapped, true)] {
                    if let Some(target) = target
                        && self.lookup_one_event(map, target, remap, !remap).ok() != Some(Value::NIL)
                    {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}

enum PassthroughRoute {
    Direct,
    Remapped(Value),
}

impl Vm {
    fn passthrough_route_check(
        &mut self,
        index: usize,
        buffer: Value,
        alternate: bool,
        key: Value,
        config: PassthroughConfig,
    ) -> Result<Option<PassthroughRoute>, String> {
        let mode_map = self.sym_var(buffer, config.mode_map_sym)?;
        let buf_index = buffer.index(0)? - 1;
        if *self.local_keymap(buf_index) != mode_map || mode_map == Value::NIL {
            return Ok(None);
        }
        let route_sym = if alternate { config.alternate_map_sym } else { config.passthrough_map_sym };
        let route = self.sym_var(buffer, route_sym)?;
        let global = self.var(self.names["#:vm2-global-keymap"]);
        let send = config.send_command;
        let Ok(direct) = self.lookup_one_event(route, key, false, true) else { return Ok(None) };
        let matched = if direct == send {
            PassthroughRoute::Direct
        } else if direct != Value::NIL {
            return Ok(None);
        } else {
            let Ok(command) = self.lookup_one_event(global, key, false, true) else { return Ok(None) };
            if command.tag() != 7 || self.lookup_one_event(route, command, true, false).ok() != Some(send) {
                return Ok(None);
            }
            PassthroughRoute::Remapped(command)
        };
        let generation = (self.keymap_generation(), alternate);
        let b = &self.terminal_bindings.bindings[index];
        if b.unremapped != Some(generation) || b.unremapped_maps != [route, global] {
            for map in [route, global] {
                if self.lookup_one_event(map, send, true, false).ok() != Some(Value::NIL) {
                    return Ok(None);
                }
            }
            let b = &mut self.terminal_bindings.bindings[index];
            b.unremapped = Some(generation);
            b.unremapped_maps = vec![route, global];
        }
        Ok(Some(matched))
    }

    fn encode_passthrough_key(&self, key: Value, mode: super::keys::TerminalKeyMode) -> Result<Option<Vec<u8>>, String> {
        let encoded = if let Some(code) = key.integer_value() {
            let Some(k) = character_event(code) else { return Ok(None) };
            encode(k, mode)
        } else {
            let name = &self.symbol_names[key.index(7)? - 1];
            encode(symbol_event(name), mode)
        };
        Ok(encoded.ok().filter(|bytes| !bytes.is_empty()))
    }

    /// Send EVENT directly to the selected terminal when the command loop would
    /// only have sent it; returns true if handled (or dropped on screen race).
    ///
    /// # Errors
    /// Returns an error if key lookup or writing to the terminal host fails.
    pub fn terminal_passthrough_key(&mut self, event: &CommandEvent) -> Result<bool, String> {
        let Some(config) = self.terminal_bindings.passthrough else { return Ok(false) };
        if self.terminal_bindings.is_empty() { return Ok(false); }
        let window = self.selected_window_value()?;
        let w = self.window(window)?;
        if w.mini { return Ok(false); }
        let buffer = w.buffer;
        let Some(session) = self.buffer_state(buffer).ok().and_then(|s| s.terminal) else { return Ok(false) };
        let Some(index) = self.terminal_bindings.index_of_session(session) else { return Ok(false) };
        let b = &self.terminal_bindings.bindings[index];
        if b.buffer != buffer || b.revision.is_none() || b.away.contains(&window) { return Ok(false); }
        let (alternate, screen_gen) = (b.alternate, b.screen_gen);
        let Some(key) = event.key_value(self).transpose()? else { return Ok(false) };
        if self.passthrough_blocked_by_state(buffer, key)?
            || self.passthrough_blocked_by_hooks(buffer, config.track_hook)?
            || self.passthrough_blocked_by_properties(buffer)?
        {
            return Ok(false);
        }
        let Some(route) = self.passthrough_route_check(index, buffer, alternate, key, config)? else { return Ok(false) };
        let remapped = match route { PassthroughRoute::Direct => None, PassthroughRoute::Remapped(cmd) => Some(cmd) };
        if self.passthrough_blocked_by_minor_maps(buffer, key, config.send_command, remapped)? { return Ok(false); }
        let state = self.terminal_input_state(session)?;
        if !state.running { return Ok(false); }
        let Some(bytes) = self.encode_passthrough_key(key, state.key_mode())? else { return Ok(false) };
        if state.alternate_screen == alternate && state.screen_gen == screen_gen {
            self.terminal_send_on_screen(session, alternate, screen_gen, &bytes)?;
        }
        Ok(true)
    }
}

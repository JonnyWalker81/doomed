use super::*;
use crate::prim::Out;
use crate::data::Object;

impl Vm {
    pub(crate) fn live_buffer_value(&self, value: Value) -> bool {
        match self.object_if(value) {
            Some(Object::Buffer(b)) => b.state.live,
            Some(Object::ByteBuffer(b)) => b.state.live,
            _ => false,
        }
    }
}

impl Leaf<'_> {
    /// Fset_buffer: BUFFER-OR-NAME, a live buffer or the name of one, made
    /// current. `*scratch*' is made when it is named and missing, as every
    /// buffer primitive makes it.
    pub fn select_buffer(&mut self, buffer_or_name: Value) -> Out {
        let buffer = match self.vm.buffer_name_text(buffer_or_name) {
            Some(name) if name == "*scratch*" => self.vm.create_named_buffer(&name, false).map_err(Fault::Error)?,
            Some(name) => self.vm.named_buffer(&name).ok_or_else(|| Fault::Error(format!("no buffer named {name}")))?,
            None => buffer_or_name,
        };
        self.vm.require_live_buffer(buffer).map_err(Fault::Error)?;
        self.vm.set_buffer_cell(buffer);
        Ok(buffer)
    }
    pub fn minibuffer_predicate(&mut self, buffer: Value, live: Value) -> Out {
        let buffer = if buffer == Value::NIL { self.current_buffer()? }
            else if self.lifecycle_buffer_p(buffer) { buffer }
            else if self.is_readable_string(buffer) { self.lifecycle_get(buffer)? }
            else { return Err(Fault::Wrong("bufferp", buffer)); };
        self.vm.ensure_windows().map_err(Fault::Error)?;
        // minibuf.c: one of `Vminibuffer_list' (lisp/vm/minibuf.el),
        // or with LIVE an active one, of depth 1 to the current level.
        // Before the first read made the list, *Minibuf-0* is the buffer
        // the mini-window shows.
        let variable = |vm: &Vm, name: &str| vm.names.get(name).map_or(Value::NIL, |&slot| vm.var(slot));
        let level = variable(self.vm, "romacs--minibuf-level").integer_value().unwrap_or(0);
        let mut depth = None;
        let list = variable(self.vm, "romacs--minibuffer-list");
        let (mut tail, mut at) = (list, 0);
        while let Some((made, rest)) = self.pair(tail) {
            if made == buffer { depth = Some(at); break; }
            (tail, at) = (rest, at + 1);
        }
        let made = depth.is_some() || (list == Value::NIL && self.vm.minibuffer_window_buffer() == Some(buffer));
        let active = depth.is_some_and(|d| d >= 1 && d <= level);
        Ok(if (live == Value::NIL && made) || (live != Value::NIL && active) { Value::TRUE } else { Value::NIL })
    }

    /// buffer-swap-text (buffer.c:2573) with BUFFER.
    pub fn swap_buffer_text(&mut self, buffer: Value) -> Out {
        self.vm.buffer_swap_text(buffer)?;
        Ok(Value::NIL)
    }
    pub fn lifecycle_buffer_p(&self, value: Value) -> bool {
        matches!(
            self.vm.object_if(value),
            Some(Object::Buffer(_) | Object::ByteBuffer(_))
        )
    }
    pub fn lifecycle_live_p(&self, value: Value) -> bool {
        self.vm.live_buffer_value(value)
    }
    /// F of BUFFER's whole text in GNU's internal form and whether it is
    /// multibyte (a session image's blob, prims/session_image.rs).
    pub fn with_buffer_text<T>(&self, buffer: Value, f: impl FnOnce(&[u8], bool) -> T) -> std::result::Result<T, Fault> {
        let text = self
            .vm
            .text(buffer)
            .map_err(|_| Fault::Wrong("bufferp", buffer))?;
        let bytes = text.all_internal_bytes();
        Ok(f(&bytes, text.multibyte()))
    }
    /// VISIT each chunk of BUFFER's whole text, narrowing aside, in GNU's
    /// internal form and in order, until it returns false; whether every
    /// chunk was visited.
    pub fn for_each_buffer_chunk(&self, buffer: Value, mut visit: impl FnMut(&[u8]) -> bool) -> std::result::Result<bool, Fault> {
        let text = self.vm.text(buffer).map_err(|_| Fault::Wrong("bufferp", buffer))?;
        let all = 0..text.len_bytes();
        Ok(text.for_each_chunk::<std::convert::Infallible>(all, |chunk, _| Ok(visit(chunk))).unwrap_or(true))
    }
    /// F of BUFFER's whole text in GNU's internal form, as its gap holds it.
    pub fn with_buffer_internal_bytes<T>(&self, buffer: Value, f: impl FnOnce(&[u8]) -> T) -> std::result::Result<T, Fault> {
        let text = self
            .vm
            .text(buffer)
            .map_err(|_| Fault::Wrong("bufferp", buffer))?;
        let bytes = text.all_internal_bytes();
        Ok(f(&bytes))
    }
    pub fn lifecycle_get(&mut self, value: Value) -> Out {
        if self.lifecycle_buffer_p(value) {
            return Ok(value);
        }
        let name = self.buffer_name_text(value)?;
        Ok(self
            .vm
            .buffer_name_slot(&name)
            .map(|slot| self.vm.var(slot))
            .filter(|v| *v != Value::UNBOUND)
            .unwrap_or(Value::NIL))
    }
    /// Whether a kill of BUFFER calls `replace-buffer-in-windows`
    /// (buffer.c:2044): it is defined, and a window has named BUFFER
    /// (`BufferState::window_named`) or the function cell holds anything but
    /// the definition window.el made. Advice or a redefinition expects every kill, as
    /// GNU calls it at each; window.el's own does nothing for a buffer no
    /// window names but walk the windows.
    pub fn windows_may_name(&mut self, buffer: Value) -> bool {
        let symbol = self.known_symbol(Known::ReplaceBufferInWindows);
        let function = self.symbol_function(symbol).unwrap_or(Value::NIL);
        if function == Value::NIL { return false; }
        let slot = self.vm.known_slot(crate::known::Known::WindowReplacer);
        function != self.vm.var(slot)
            || self.vm.buffer_state(buffer).is_ok_and(|s| s.window_named)
    }
    /// DEFINITION, window.el's own `replace-buffer-in-windows`, recorded as
    /// window.el makes it: the function a kill may skip while the cell holds
    /// exactly it, not advice around it.
    pub fn note_window_replacer(&mut self, definition: Value) {
        let slot = self.vm.known_slot(crate::known::Known::WindowReplacer);
        self.vm.set_var(slot, definition);
    }
    /// buffer.c candidate_buffer: B can be `other-buffer''s choice against
    /// BUFFER, being a live buffer other than BUFFER whose name does not
    /// start with a space.
    pub fn other_buffer_candidate(&self, b: Value, buffer: Value) -> bool {
        b != buffer && self.vm.buffer_state(b).is_ok_and(|s| s.live && !s.name.as_deref().is_some_and(|n| n.starts_with(' ')))
    }
    /// `other-buffer''s choice against BUFFER with no frame predicate
    /// (buffer.c Fother_buffer): the first candidate no visible window shows,
    /// unless VISIBLE-OK, else the first candidate. None when there is no
    /// candidate, where `other-buffer' falls back to `*scratch*'. No Lisp
    /// runs, so one walk of the windows finds the visible buffers.
    pub fn other_buffer_unpredicated(&mut self, buffer: Value, visible_ok: bool) -> std::result::Result<Option<Value>, Fault> {
        let visible = if visible_ok { Vec::new() } else { self.windows().visible_buffers()? };
        let mut notsogood = None;
        for b in self.vm.buffer_order.iter() {
            if !self.other_buffer_candidate(b, buffer) { continue; }
            if !visible.contains(&b) { return Ok(Some(b)); }
            notsogood.get_or_insert(b);
        }
        Ok(notsogood)
    }
    /// `kill-buffer' without its Lisp half (`kill_is_plain'): the buffer to be
    /// current after BUFFER's kill when that half would do nothing for
    /// BUFFER but make it current, else None. These conditions make it plain:
    /// 1. the windows exist, and BUFFER, live, is not the minibuffer window's
    ///    buffer, nor is the current buffer, where the half asks
    ///    `other-buffer' again. Before the windows exist the half's
    ///    `(minibuffer-window)' makes them, giving the mini-window its buffer,
    ///    which may be BUFFER;
    /// 2. its hooks are inhibited, so no query, kill or buffer-list hook runs;
    /// 3. it names no file, so there is nothing to save or unlock;
    /// 4. no indirect buffer was made on it;
    /// 5. no process has it;
    /// 6. `replace-buffer-in-windows' needn't run (`windows_may_name');
    /// 7. when it is current, the selected frame has no `buffer-predicate' and
    ///    `other-buffer''s scan finds a candidate; with none, the half's
    ///    `*scratch*' fallback decides.
    pub fn plain_kill(&mut self, buffer: Value) -> std::result::Result<Option<Value>, Fault> {
        let current = self.current_buffer()?;
        let Some(mini) = self.vm.minibuffer_window_buffer() else { return Ok(None) };
        let Ok(state) = self.vm.buffer_state(buffer) else { return Ok(None) };
        if !state.live || !state.inhibit_buffer_hooks || mini == buffer || mini == current
            || self.vm.buffer_names_a_file(buffer)
            || matches!(self.vm.object_if(buffer), Some(Object::Buffer(b)) if !b.indirect.is_empty())
            || self.buffer_process(buffer) != Value::NIL
            || self.windows_may_name(buffer) {
            return Ok(None);
        }
        if buffer != current { return Ok(Some(current)); }
        let frame = self.windows().decode_live_frame(Value::NIL)?;
        let key = self.known_symbol(Known::BufferPredicate);
        if self.windows().stored_frame_parameter(frame, key)? != Value::NIL { return Ok(None); }
        self.other_buffer_unpredicated(buffer, false)
    }
    /// Whether a kill of BUFFER asks `kill-buffer--possibly-save' (buffer.c
    /// Fkill_buffer): an interactive session, no keyboard macro running,
    /// BUFFER visiting a file and modified since its last save.
    pub(crate) fn kill_asks_to_save(&mut self, buffer: Value) -> std::result::Result<bool, Fault> {
        if !self.vm.buffer_names_a_file(buffer) || !self.vm.buffer_state(buffer).is_ok_and(|s| s.modified()) {
            return Ok(false);
        }
        let quiet = |cx: &mut Self, name: &str| -> std::result::Result<bool, Fault> {
            let symbol = cx.intern(name);
            Ok(cx.variable_value(symbol)?.unwrap_or(Value::NIL) == Value::NIL)
        };
        Ok(quiet(self, "executing-kbd-macro")? && quiet(self, "noninteractive")?)
    }
    /// The minibuffer window's buffer, the windows made first if need be,
    /// as `(window-buffer (minibuffer-window))'.
    pub(crate) fn minibuffer_buffer(&mut self) -> std::result::Result<Option<Value>, Fault> {
        self.vm.ensure_windows().map_err(Fault::Error)?;
        Ok(self.vm.minibuffer_window_buffer())
    }
    /// BUFFER's file truename when a kill unlocks it (unlock_buffer): it is
    /// modified and has one.
    pub(crate) fn kill_unlocks(&mut self, buffer: Value) -> std::result::Result<Option<Value>, Fault> {
        if !self.vm.buffer_state(buffer).is_ok_and(|s| s.modified()) { return Ok(None); }
        let symbol = self.known_symbol(Known::BufferFileTruename);
        let truename = self.buffer_local_read(symbol, buffer)?;
        Ok(self.is_readable_string(truename).then_some(truename))
    }
    /// BUFFER, live, is current: `set-buffer' with no name to look up.
    pub fn make_current(&mut self, buffer: Value) {
        self.vm.set_buffer_cell(buffer);
    }
    /// buffer-list: the live buffers in the buffer list's order.
    pub fn lifecycle_list(&mut self) -> Value {
        let order: Vec<Value> = self.vm.buffer_order().into_iter()
            .filter(|&b| self.vm.buffer_state(b).is_ok_and(|s| s.live)).collect();
        order.into_iter().rev().fold(Value::NIL, |tail, b| self.cons(b, tail))
    }
    pub(crate) fn buffer_order_walk(&self) -> crate::buffer_order::BufferOrderWalk {
        self.vm.buffer_order.walk()
    }
    pub(crate) fn buffer_order_next(&self, walk: &mut crate::buffer_order::BufferOrderWalk) -> Option<Value> {
        self.vm.buffer_order.advance(walk)
    }
    /// The name of a live BUFFER, still in the buffer model.
    pub(crate) fn live_buffer_name(&self, buffer: Value) -> Option<&str> {
        self.buffer_state(buffer).filter(|state| state.live)?.name.as_deref()
    }
    /// Materialize BUFFER's name after it has passed the completion filters.
    pub(crate) fn buffer_completion_name(&mut self, buffer: Value) -> Option<Value> {
        let name = crate::buffer::buffer_name_object(self.live_buffer_name(buffer)?);
        Some(self.vm.allocate_object(name))
    }
    /// EXCEPT in the model's name encoding, when it can equal a buffer name.
    pub(crate) fn buffer_completion_exclusion(&self, except: Value) -> Option<String> {
        let view = self.vm.str_view(except)?;
        let name = crate::buffer::buffer_name_from_view(&view);
        (name.chars().count() == view.chars && crate::buffer::buffer_name_bytes(&name).as_ref() == view.bytes)
            .then_some(name)
    }
    pub(crate) fn rename_buffer_model(&mut self, buffer: Value, name: &str, string: Value) -> std::result::Result<(), Fault> {
        self.vm.rename_buffer_model(buffer, name, string).map_err(Fault::Error)
    }
    /// `buffer-name` of BUFFER (`Vm::buffer_name_of`).
    pub(crate) fn buffer_name_of(&mut self, buffer: Value) -> Out {
        self.vm.buffer_name_of(buffer).map_err(Fault::Error)
    }
    pub(crate) fn bury_buffer_model(&mut self, buffer: Value) { self.vm.bury_buffer_model(buffer); }
    /// The buffer list with LEAD first, in that order, then every other
    /// buffer in its present order: a whole order in one rebuild.
    pub(crate) fn lead_buffer_order(&mut self, lead: &[Value]) {
        self.vm.lead_buffer_order(lead);
    }
    /// Whether a use of the random state is not captured in this world build.
    pub(crate) fn random_tracked(&self) -> bool {
        self.vm.random_tracked()
    }
    /// get_random: 62 random bits from the VM's generator.
    pub(crate) fn random_bits(&mut self) -> u64 {
        self.vm.track_random();
        self.vm.random.bits()
    }
    /// Fmake_indirect_buffer (buffer.c:807) up to its Lisp: NAME's
    /// checks, BASE-BUFFER's, the buffer and, with CLONE, BASE's state.
    /// Returns the buffer and the base whose text it shares.
    pub(crate) fn indirect_buffer(&mut self, base: Value, name: Value, clone: bool, inhibit: bool) -> std::result::Result<(Value, Value), Fault> {
        let text = self.string_text(name).map_err(|_| Fault::Wrong("stringp", name))?;
        if self.vm.named_buffer(&text).is_some() || (text == "*scratch*" && self.vm.scratch_unmade()) {
            return Err(Fault::Error(format!("Buffer name ‘{text}’ is in use")));
        }
        let found = self.lifecycle_get(base)?;
        if found == Value::NIL {
            return Err(Fault::Error(format!("No such buffer: ‘{}’", self.string_text(base)?)));
        }
        if !self.lifecycle_live_p(found) {
            return Err(Fault::Error("Base buffer has been killed".into()));
        }
        if text.is_empty() {
            return Err(Fault::Error("Empty string for buffer name is not allowed".into()));
        }
        let buffer = self.vm.make_indirect_buffer(found, &text, inhibit).map_err(Fault::Error)?;
        let base = self.buffer_base(buffer);
        if clone {
            self.vm.clone_indirect_state(buffer, base).map_err(Fault::Error)?;
        }
        Ok((buffer, base))
    }
    /// Fbuffer_base_buffer: BUFFER's base buffer, or nil.
    pub(crate) fn buffer_base(&self, buffer: Value) -> Value {
        match self.vm.object_if(buffer) {
            Some(Object::Buffer(b)) => b.base,
            _ => Value::NIL,
        }
    }
    /// BUFFER's live indirect buffers in `buffer-list' order: Fkill_buffer's
    /// FOR_EACH_LIVE_BUFFER walk for those whose base is BUFFER, from the
    /// base's own record, so a buffer with none (most) costs no list walk.
    pub(crate) fn indirect_buffers(&mut self, buffer: Value) -> Value {
        if !matches!(self.vm.object_if(buffer), Some(Object::Buffer(b)) if !b.indirect.is_empty()) {
            return Value::NIL;
        }
        let order: Vec<Value> = self.vm.buffer_order().into_iter()
            .filter(|&b| self.buffer_base(b) == buffer && self.vm.buffer_state(b).is_ok_and(|s| s.live)).collect();
        order.into_iter().rev().fold(Value::NIL, |tail, b| self.cons(b, tail))
    }
    pub fn lifecycle_killable(&self, buffer: Value) -> bool {
        self.lifecycle_live_p(buffer) && self.vm.minibuffer_window_buffer() != Some(buffer)
            && !self.vm.buffer_current_in_parked_turn(buffer)
    }
}

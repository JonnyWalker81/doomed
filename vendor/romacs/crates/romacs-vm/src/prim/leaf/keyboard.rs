//! The host keyboard's state for prims/keyboard.rs.
use super::*;

impl Leaf<'_> {
    /// The value of the variable K names, None while void.
    pub(crate) fn known_value(&mut self, k: crate::known::Known) -> std::result::Result<Option<Value>, Fault> {
        let slot = self.vm.known_slot(k);
        let value = self.vm.variable_value(slot).map_err(Fault::Error)?;
        Ok((value != Value::UNBOUND).then_some(value))
    }
    /// The native twin the command loop calls for COMMAND in place of its
    /// Lisp now (`command_loop::native_command'), or nil.
    pub(crate) fn native_command(&mut self, command: Value) -> Value {
        crate::command_loop::native_command(self.vm, command).unwrap_or(Value::NIL)
    }
    /// Whether this is its process's own mutator, which takes the
    /// process's OS signals (`Mutator::process_signals`).
    pub(crate) fn process_signals(&self) -> bool {
        self.vm.mutator.process_signals
    }
    /// Whether `debug-on-event' names the user signal EVENT (quit.rs).
    pub(crate) fn debugs_on_event(&mut self, event: &str) -> bool {
        self.vm.debugs_on(event)
    }
    /// handle_user_signal's debugger entry for `debug-on-event' (quit.rs).
    pub(crate) fn debug_event(&mut self) {
        self.vm.debug_event()
    }
    /// keyboard.c get_input_pending over the host keyboard: a pending quit
    /// (`quit-flag', or a `C-g' the host counted) is input, since read_char
    /// returns the quit character for it; then whether an attached host
    /// holds input not yet read. No Lisp runs.
    pub(crate) fn host_input_pending(&mut self) -> bool {
        self.vm.quit_input_pending() || self.vm.host_input_pending()
    }

    /// Drop queued host input (keyboard.c `Fdiscard_input`).
    pub(crate) fn discard_host_input(&mut self) {
        self.vm.discard_host_input();
    }

    /// `romacs--take-key-repeats`: (REPEATS AFTER-PRESS LONGEST-HOLD-MS)
    /// from the attached host's display, else nil.
    pub(crate) fn take_key_repeats(&mut self) -> crate::prim::Out {
        let Some(counts) = self.vm.with_host_input(|host| host.take_key_repeats()).flatten() else { return Ok(Value::NIL) };
        let int = |n: u64| Value::integer(i64::try_from(n).unwrap_or(i64::MAX)).map_err(Fault::Error);
        let after_press = counts.after_press.iter().map(|&n| int(n)).collect::<std::result::Result<Vec<_>, _>>()?;
        let after_press = self.vector_from(after_press);
        let items = [int(counts.repeats)?, after_press, int(counts.longest_hold_ms)?];
        Ok(items.iter().rev().fold(Value::NIL, |tail, &v| self.cons(v, tail)))
    }
}

impl Leaf<'_> {
    /// `romacs--take-deferred-escape`: raise the escape deferred under ID
    /// if it still waits (`Vm::take_deferred_escape`), else nil. With ID
    /// nil, drop every one that waits: a worker's job has ended.
    pub(crate) fn take_deferred_escape(&mut self, id: Value) -> crate::prim::Out {
        if id == Value::NIL {
            self.vm.drop_deferred_escapes();
            return Ok(Value::NIL);
        }
        let id = id.integer_value().ok_or_else(|| crate::prim::Fault::Wrong("integerp", id))?;
        match self.vm.take_deferred_escape(id) {
            None => Ok(Value::NIL),
            Some((false, condition, data)) => Err(crate::prim::Fault::Signal(condition, data)),
            Some((true, tag, value)) => {
                self.vm.mutator.propagated_escape = Some(crate::threaded::Escape::Throw(tag, value));
                Err(crate::prim::Fault::Escape)
            }
        }
    }

    /// `romacs--call-deadline': arm GENERATION's deadline MILLISECONDS from
    /// now, or with GENERATION nil disarm the current one (quit.rs
    /// `deadline').
    pub(crate) fn call_deadline(&mut self, generation: Value, milliseconds: Value) -> crate::prim::Out {
        // The process has one deadline slot, its own mutator's to arm and
        // disarm: a second mutator's call has none.
        if !self.vm.mutator.process_signals { return Ok(Value::NIL); }
        if generation == Value::NIL {
            crate::host::call_deadline::disarm(&self.vm.mutator.quit);
            return Ok(Value::NIL);
        }
        let generation = generation.integer_value().filter(|&g| g > 0)
            .ok_or_else(|| crate::prim::Fault::Wrong("natnump", generation))?;
        let milliseconds = milliseconds.integer_value().filter(|&m| m >= 0)
            .ok_or_else(|| crate::prim::Fault::Wrong("natnump", milliseconds))?;
        crate::host::call_deadline::arm(self.vm.mutator.quit.clone(), generation as u64,
                                   std::time::Duration::from_millis(milliseconds as u64));
        Ok(Value::TRUE)
    }
}

impl Leaf<'_> {
    /// keyboard.c parse_modifiers' cache of SYMBOL's elements (keymap.rs).
    pub(crate) fn cache_event_symbol_elements(&mut self, symbol: Value) -> std::result::Result<(), Fault> {
        self.vm.cache_event_symbol_elements(symbol).map_err(Fault::Error)
    }
    /// keyboard.c Fevent_convert_list over keymap.rs's port of it.
    pub(crate) fn event_convert_list(&mut self, event_desc: Value) -> crate::prim::Out {
        self.vm.key_event_from_list(event_desc).map_err(Fault::Error)
    }
}

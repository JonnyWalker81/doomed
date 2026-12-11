//! window.c's run_window_change_functions, its diff half: what changed in
//! each frame's windows since `window_change_record` last ran, as the calls
//! that are due, and the record itself. The calls run in Lisp
//! (lisp/vm/window-change.el `romacs--window-change-run`), which is
//! entered only when something changed.
use super::{internal, Out, Windows};
use crate::known::Known;
use crate::prim::Fault;
use crate::Value;

/// A window as the record keeps it: the window, its buffer, its pixel
/// width and height, and its body's pixel width and height.
type State = [Value; 6];

fn flag(on: bool) -> Value {
    if on { Value::TRUE } else { Value::NIL }
}

impl Windows<'_> {
    /// The calls window.c's run would make now, in its order: for a window,
    /// (local SYMBOL BUFFER WINDOW CHECK-LIVE), its buffer's SYMBOL
    /// functions with WINDOW, which CHECK-LIVE says need WINDOW still live;
    /// for a frame that changed, (frame FRAME BUFFER SIZE SELECTION
    /// DELETED), what changed in it. Nil when no frame changed.
    pub(crate) fn window_change_plan(&mut self) -> Out {
        let record = self.change_global(Known::ChangeRecord);
        let (old_frame, old_window) = (self.change_global(Known::OldSelectedFrame), self.change_global(Known::OldSelectedWindow));
        let selected_frame = self.frame();
        let selected_window = self.vm.frame(selected_frame).map_err(internal)?.selected;
        let selected_frame_change = selected_frame != old_frame;
        let [local, frame_call, buffer_functions, size_functions, selection_functions, state_functions, tooltip] =
            [Known::Local, Known::Frame, Known::BufferChangeFunctions, Known::SizeChangeFunctions,
             Known::SelectionChangeFunctions, Known::StateChangeFunctions, Known::Tooltip]
                .map(|name| self.vm.known_symbol(name));
        let mut plan = vec![];
        for frame in self.vm.frames() {
            if self.vm.frame(frame).map_err(internal)?.parameters.iter().any(|&(key, value)| key == tooltip && value != Value::NIL) {
                continue;
            }
            let recorded = self.change_assq(frame, record);
            let (old_selected, old_states) = match recorded {
                Some(entry) => (self.change_nth(entry, 1), self.change_nth(entry, 2)),
                None => (Value::NIL, Value::NIL),
            };
            let states = self.change_states(frame)?;
            let window_change = recorded.is_none() || !self.change_same(&states, old_states);
            let frame_selected_change = selected_frame_change && (frame == old_frame || frame == selected_frame);
            let frame_selected = self.vm.frame(frame).map_err(internal)?.selected;
            let selected_window_change = old_selected != frame_selected;
            if !(window_change || frame_selected_change || selected_window_change) {
                continue;
            }
            let (mut buffer_change, mut size_change) = (false, false);
            for state in &states {
                let [window, buffer, ..] = *state;
                let old = self.change_assq(window, old_states);
                let window_buffer_change = window_change && old.is_none_or(|old| self.change_nth(old, 1) != buffer);
                let window_size_change = window_change && (window_buffer_change || old.is_some_and(|old| !self.change_same_sizes(state, old)));
                let selection = (frame_selected_change && (window == old_window || window == selected_window))
                    || (selected_window_change && (window == old_selected || window == frame_selected));
                buffer_change |= window_buffer_change;
                size_change |= window_size_change;
                let mut call = |vm: &mut crate::Vm, symbol: Value, buffer: Value, check: bool| {
                    plan.push(vm.list_value(&[local, symbol, buffer, window, flag(check)]));
                };
                if window_buffer_change {
                    if let Some(old) = old {
                        let old_buffer = self.change_nth(old, 1);
                        call(self.vm, buffer_functions, old_buffer, false);
                    }
                    call(self.vm, buffer_functions, buffer, false);
                }
                if window_size_change { call(self.vm, size_functions, buffer, true); }
                if selection { call(self.vm, selection_functions, buffer, true); }
                if window_buffer_change || window_size_change || selection { call(self.vm, state_functions, buffer, true); }
            }
            let deleted = states.len() < self.change_length(old_states);
            let flags = [buffer_change, size_change, frame_selected_change || selected_window_change, deleted].map(flag);
            plan.push(self.vm.list_value(&[frame_call, frame, flags[0], flags[1], flags[2], flags[3]]));
        }
        Ok(self.vm.list_value(&plan))
    }

    /// window.c window_change_record: each live frame's selected window and
    /// its windows' states, then the selected window and frame.
    pub(crate) fn window_change_record(&mut self) -> Out {
        let selected_frame = self.frame();
        let mut entries = vec![];
        for frame in self.vm.frames() {
            let selected = self.vm.frame(frame).map_err(internal)?.selected;
            let states = self.change_states(frame)?;
            let states: Vec<Value> = states.iter().map(|state| self.vm.list_value(state)).collect();
            let states = self.vm.list_value(&states);
            entries.push(self.vm.list_value(&[frame, selected, states]));
        }
        let record = self.vm.list_value(&entries);
        let selected_window = self.vm.frame(selected_frame).map_err(internal)?.selected;
        for (name, value) in [(Known::ChangeRecord, record), (Known::OldSelectedWindow, selected_window), (Known::OldSelectedFrame, selected_frame)] {
            let slot = self.vm.known_slot(name);
            self.vm.set_var(slot, value);
        }
        Ok(Value::NIL)
    }

    /// FRAME's live windows' states, in `window-list FRAME t' order from its
    /// first window: its live leaves, then its mini-window when it is its
    /// own and live.
    fn change_states(&mut self, frame: Value) -> std::result::Result<Vec<State>, Fault> {
        let mut windows = vec![];
        self.frame_windows(frame, &mut windows)?;
        windows.retain(|&window| self.get(window).is_ok_and(|w| w.live()));
        windows.into_iter().map(|window| {
            let (buffer, width, height) = { let w = self.get(window)?; (w.buffer, w.width, w.height) };
            let body_width = self.window_body_size(window, Value::TRUE, true)?;
            let body_height = self.window_body_size(window, Value::TRUE, false)?;
            Ok([window, buffer, Self::int(i64::from(width))?, Self::int(i64::from(height))?, body_width, body_height])
        }).collect()
    }

    /// NAME's global value, nil while it is unbound.
    fn change_global(&mut self, name: Known) -> Value {
        let slot = self.vm.known_slot(name);
        match self.vm.var(slot) { Value::UNBOUND => Value::NIL, value => value }
    }

    /// `assq': the element of LIST whose car is KEY.
    fn change_assq(&self, key: Value, mut list: Value) -> Option<Value> {
        while let Some((element, rest)) = self.vm.cons_pair_if(list) {
            if self.vm.cons_pair_if(element).is_some_and(|(car, _)| car == key) {
                return Some(element);
            }
            list = rest;
        }
        None
    }

    /// `nth' N of LIST, nil past its end.
    fn change_nth(&self, mut list: Value, n: usize) -> Value {
        for _ in 0..n {
            list = self.vm.cons_pair_if(list).map_or(Value::NIL, |(_, rest)| rest);
        }
        self.vm.cons_pair_if(list).map_or(Value::NIL, |(car, _)| car)
    }

    fn change_length(&self, mut list: Value) -> usize {
        let mut n = 0;
        while let Some((_, rest)) = self.vm.cons_pair_if(list) {
            n += 1;
            list = rest;
        }
        n
    }

    /// Whether STATES are the recorded OLD, state by state (`equal' of
    /// windows, buffers and fixnums is `eq').
    fn change_same(&self, states: &[State], mut old: Value) -> bool {
        for state in states {
            let Some((recorded, rest)) = self.vm.cons_pair_if(old) else { return false };
            if !self.change_same_from(state, recorded, 0) { return false; }
            old = rest;
        }
        old == Value::NIL
    }

    /// Whether STATE's sizes are the recorded OLD's.
    fn change_same_sizes(&self, state: &State, old: Value) -> bool {
        self.change_same_from(state, old, 2)
    }

    /// Whether STATE from FIRST on is the recorded list OLD from FIRST on.
    fn change_same_from(&self, state: &State, old: Value, first: usize) -> bool {
        let mut tail = old;
        for (i, &value) in state.iter().enumerate() {
            let Some((recorded, rest)) = self.vm.cons_pair_if(tail) else { return false };
            if i >= first && recorded != value { return false; }
            tail = rest;
        }
        tail == Value::NIL
    }
}

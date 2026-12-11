//! GNU editfns.c:776-840: an excursion is a left-biased point marker,
//! not a numeric position or a binding of the current-buffer slot.
use crate::{Builder, Form, Op, Primitive, Result, Value, Vm, annotations::Marker, coordinates::ByteOffset, data::Object};
use romacs_store::Bias;

impl Vm {
    // Use immutable native callable constants: rebinding Lisp function cells
    // inside BODY must not intercept a special form's save/restore machinery.
    fn excursion_call(b: &mut Builder, primitive: Primitive, args: &[usize]) -> usize {
        Self::native_call(b, Value::reference(primitive as usize, 6), args)
    }
    pub(super) fn native_call(b: &mut Builder, callable: Value, args: &[usize]) -> usize {
        let target = b.reg();
        b.emit(Op::Const(target, callable));
        let start = b.next;
        for &arg in args {
            let r = b.reg();
            b.emit(Op::Move(r, arg));
        }
        let dest = b.reg();
        b.emit(Op::Call(dest, target, start, args.len()));
        dest
    }

    pub(super) fn save_excursion(&mut self, b: &mut Builder, body: &[crate::node::Node<'_>]) -> Result<usize> {
        use Primitive::*;
        let subr = |name| crate::prim::subr_named(name).expect("save-excursion subr");
        let marker = Self::native_call(b, subr("romacs--save-excursion"), &[]);
        let window = Self::excursion_call(b, SelectedWindow, &[]);
        let shown = Self::excursion_call(b, WindowBuffer, &[window]);
        let original = Self::native_call(b, subr("current-buffer"), &[]);
        let was_shown = Self::excursion_call(b, Eq, &[shown, original]);
        let dest = b.reg();
        let protect = b.emit(Op::Protect(dest, 0, 0));
        let result = self.progn_nodes(b, body)?;
        b.emit(Op::LeaveProtect(result));
        let cleanup = b.code.len();
        let buffer = Self::native_call(b, subr("romacs--restore-excursion"), &[marker]);
        let dead = b.emit(Op::Unless(buffer, 0));
        let not_shown = b.emit(Op::Unless(was_shown, 0));
        let live = Self::excursion_call(b, WindowLiveP, &[window]);
        let dead_window = b.emit(Op::Unless(live, 0));
        let selected = Self::excursion_call(b, SelectedWindow, &[]);
        let same = Self::excursion_call(b, Eq, &[window, selected]);
        let different = b.emit(Op::Unless(same, 0));
        let same_window = b.emit(Op::Jump(0));
        b.code[different] = Op::Unless(same, b.code.len());
        let shown_now = Self::excursion_call(b, WindowBuffer, &[window]);
        let still_shown = Self::excursion_call(b, Eq, &[shown_now, buffer]);
        let changed = b.emit(Op::Unless(still_shown, 0));
        let restored = Self::native_call(b, subr("point"), &[]);
        Self::excursion_call(b, SetWindowPoint, &[window, restored]);
        let end = b.code.len();
        for (branch, reg) in [(dead, buffer), (not_shown, was_shown), (dead_window, live), (changed, still_shown)] {
            b.code[branch] = Op::Unless(reg, end);
        }
        b.code[same_window] = Op::Jump(end);
        b.emit(Op::ResumeExit);
        b.code[protect] = Op::Protect(dest, cleanup, b.code.len());
        Ok(dest)
    }
}

impl Vm {
    /// F's body, when F is a `save-match-data` form the compiler makes
    /// itself (`match_save.rs`): its macro's expander is still subr.el's,
    /// which subr.el marks as its own (`romacs-native-form`). The macro stays for
    /// `macroexpand` and its callers, and one redefined is expanded.
    pub(super) fn native_save_match_data<'f>(&mut self, f: &'f Form) -> Option<&'f [Form]> {
        let Form::List(items) = f else { return None };
        let (Form::Sym(head), body) = items.split_first()? else { return None };
        if head != "save-match-data" { return None; }
        let slot = *self.names.get(head)?;
        let function = self.slots[slot].function;
        let key = self.intern("romacs-native-form");
        let mark = self.symbol_property(Value::reference(slot + 1, 7), key).ok()?;
        (self.is_macro(slot) && mark == function).then_some(body)
    }

    /// subr.el `save-match-data`: save the match data, run BODY, and restore
    /// it on every exit. The match buffer stays in a register of its own,
    /// rooted while BODY runs, for the restore.
    pub(super) fn save_match_data(&mut self, b: &mut Builder, body: &[Form]) -> Result<usize> {
        let subr = |name| crate::prim::subr_named(name).ok_or("save-match-data subr");
        let buffer = b.reg();
        b.emit(Op::Global(buffer, self.names["#:vm2-match-buffer"]));
        let saved = Self::native_call(b, subr("romacs--save-match-data")?, &[buffer]);
        let dest = b.reg();
        let protect = b.emit(Op::Protect(dest, 0, 0));
        let result = self.progn(b, body)?;
        b.emit(Op::LeaveProtect(result));
        let cleanup = b.code.len();
        Self::native_call(b, subr("romacs--restore-match-data")?, &[saved, buffer]);
        b.emit(Op::ResumeExit);
        b.code[protect] = Op::Protect(dest, cleanup, b.code.len());
        Ok(dest)
    }

    /// editfns.c save_excursion_save: a left-biased marker at point.
    pub(crate) fn save_excursion_data(&mut self) -> Result<Value> {
        let index = self.buffer_index()?;
        let buffer = self.buffer_cell();
        let serial = self.next_anchor_serial;
        self.next_anchor_serial = serial.wrapping_add(1).max(1);
        let mut text = self.text_at_mut(index)?;
        let point = text.read().point();
        let anchor = romacs_store::AnchorId { origin: 0, serial };
        text.set_marker(anchor, point.0, Bias::Left)?;
        Ok(self.allocate_object(Object::Marker(Box::new(Marker { buffer, anchor: Some(anchor), bias: Bias::Left , last_position: 0 }))))
    }

    /// editfns.c save_excursion_restore's buffer and point half: unless the
    /// buffer was killed, make it current and move point to the saved
    /// position (clipped to the accessible portion, as goto-char does), then
    /// detach the marker. Returns the buffer, or nil when it was killed.
    pub(crate) fn restore_excursion_data(&mut self, data: Value) -> Result<Value> {
        let m = self.marker(data)?;
        let (marker_buf, anchor) = (m.buffer, m.anchor);
        if marker_buf == Value::NIL { return Ok(Value::NIL); }
        let logical_buf = self
            .terminal_bindings
            .logical_buffer_for_marker(data, marker_buf)
            .unwrap_or(marker_buf);
        if !self.live_buffer_value(logical_buf) {
            if let Object::Marker(target) = self.object_mut(data)? {
                target.buffer = Value::NIL;
                target.anchor = None;
            }
            return Ok(Value::NIL);
        }
        self.require_live_buffer(logical_buf)?;
        self.set_buffer_cell(logical_buf);
        let anchor = anchor.ok_or("invalid marker anchor")?;
        if self.live_buffer_value(marker_buf) {
            let mut text = self.text_mut(marker_buf)?;
            let pos = text.remove_marker(anchor).ok_or("invalid marker anchor")?;
            if marker_buf == logical_buf {
                text.set_point_clipped(ByteOffset(pos));
            } else if let Some((pt_m, begv_m, zv_m)) =
                self.terminal_bindings.dormant_indirect_markers(data, marker_buf)
            {
                let begv = self.marker_byte(self.marker(begv_m)?)?.unwrap_or(0);
                let zv = self.marker_byte(self.marker(zv_m)?)?.unwrap_or(pos);
                let clamped = pos.clamp(begv, zv);
                if let Some(pt_anchor) = self.marker(pt_m)?.anchor {
                    self.set_buffer_marker(marker_buf, pt_anchor, clamped, Bias::Left)?;
                }
            } else {
                let mut text = self.text_mut(marker_buf)?;
                text.set_point_clipped(ByteOffset(pos));
            }
        }
        if let Object::Marker(target) = self.object_mut(data)? {
            target.buffer = Value::NIL;
            target.anchor = None;
        }
        self.display_state.version += 1;
        Ok(logical_buf)
    }

    /// GNU editfns.c Fsave_restriction: save the restriction, run BODY, and
    /// restore it on every exit. Cleanup does not change the current buffer.
    pub(super) fn save_restriction(&mut self, b: &mut Builder, body: &[crate::node::Node<'_>]) -> Result<usize> {
        let subr = |name| crate::prim::subr_named(name).expect("save-restriction subr");
        let saved = Self::native_call(b, subr("romacs--save-restriction"), &[]);
        let dest = b.reg();
        let protect = b.emit(Op::Protect(dest, 0, 0));
        let result = self.progn_nodes(b, body)?;
        b.emit(Op::LeaveProtect(result));
        let cleanup = b.code.len();
        Self::native_call(b, subr("romacs--restore-restriction"), &[saved]);
        b.emit(Op::ResumeExit);
        b.code[protect] = Op::Protect(dest, cleanup, b.code.len());
        Ok(dest)
    }

    /// editfns.c `save_restriction_save`: `save_restriction_save_1`'s current
    /// buffer when it is not narrowed, else (BEG . END), a left-biased
    /// marker at BEGV and a right-biased one at ZV; then the buffer and its
    /// labeled restrictions (`prim/leaf/labeled_restrictions.rs`), as
    /// (DATA BUFFER . LABELS), unless it is neither narrowed nor labeled,
    /// when it is the buffer alone. The buffer is kept apart from the
    /// markers, which `buffer-swap-text` moves to the other buffer.
    pub(crate) fn save_restriction_data(&mut self) -> Result<Value> {
        let index = self.buffer_index()?;
        let restriction = self.saved_restriction(index)?;
        let labeled = self.labeled_restrictions(index);
        let buffer = self.buffer_cell();
        if restriction == buffer && labeled == Value::NIL { return Ok(buffer); }
        let labels = self.alloc_cons(buffer, labeled);
        Ok(self.alloc_cons(restriction, labels))
    }

    /// `save_restriction_save_1`.
    fn saved_restriction(&mut self, index: usize) -> Result<Value> {
        let buffer = self.buffer_cell();
        let text = self.text_at(index)?;
        let bounds = text.accessible();
        if bounds == (ByteOffset(0)..ByteOffset(text.len_bytes())) {
            return Ok(buffer);
        }
        let beg = self.create_buffer_marker(buffer, 0, bounds.start.0, Bias::Left)?;
        let end = self.create_buffer_marker(buffer, 0, bounds.end.0, Bias::Right)?;
        let [beg, end] = [(beg, Bias::Left), (end, Bias::Right)].map(|(anchor, bias)| {
            self.allocate_object(Object::Marker(Box::new(Marker { buffer, anchor: Some(anchor), bias, last_position: 0 })))
        });
        Ok(self.alloc_cons(beg, end))
    }

    /// editfns.c `save_restriction_restore`: the buffer's labeled
    /// restrictions as they were saved, then `save_restriction_restore_1`:
    /// widen a buffer saved unnarrowed, or restore a saved restriction and
    /// detach its markers, unless the buffer was killed. Point is clipped
    /// into the restored bounds.
    pub(crate) fn restore_restriction_data(&mut self, saved: Value) -> Result<()> {
        let (data, buffer, labeled) = match self.cons_pair(saved) {
            Ok((data, rest)) => {
                let (buffer, labeled) = self.cons_pair(rest)?;
                (data, buffer, labeled)
            }
            Err(_) => (saved, saved, Value::NIL),
        };
        if buffer != Value::NIL && self.buffer_state(buffer)?.live {
            self.set_labeled_restrictions(buffer.index(0)? - 1, labeled);
        }
        let Ok((car, cdr)) = self.cons_pair(data) else {
            if self.buffer_state(data)?.live {
                self.text_mut(data)?.widen();
                self.display_state.version += 1;
            }
            return Ok(());
        };
        let buffer = self.marker(car)?.buffer;
        if let (Some(beg), Some(end)) = (self.marker_byte(self.marker(car)?)?, self.marker_byte(self.marker(cdr)?)?) {
            let bounds = ByteOffset(beg.min(end))..ByteOffset(beg.max(end));
            self.text_mut(buffer)?.narrow(bounds)?;
            self.display_state.version += 1;
        }
        for marker in [car, cdr] { self.set_marker_object(marker, Value::NIL, Value::NIL)?; }
        Ok(())
    }
}

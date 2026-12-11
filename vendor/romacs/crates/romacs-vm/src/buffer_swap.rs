//! buffer.c Fbuffer_swap_text: two buffers exchange their text.
//!
//! A buffer object is its text (with point, narrowing, markers, overlays,
//! properties and modification counts) and its identity (name, liveness,
//! per-buffer variables, tables and keymap). Unibyteness is the object's
//! kind, so it travels with the text, as GNU swaps
//! `enable_multibyte_characters`: the two objects trade places in the
//! arena and their identities go back.
use super::*;
use crate::coordinates::ByteOffset;
use crate::data::Object;

/// What stays with a buffer when its text leaves.
struct Identity {
    name: Option<String>,
    name_slot: Option<usize>,
    display_id: u64,
    live: bool,
    inhibit_buffer_hooks: bool,
    window_named: bool,
    order_node: Option<u32>,
    terminal: Option<u64>,
    per_buffer: crate::forwarded::PerBuffer,
    case_tables: [Value; 4],
    local_keymap: Value,
    syntax_table: Value,
    category_table: Value,
}

fn take_identity(object: &mut Object) -> Identity {
    macro_rules! take {
        ($b:expr) => {{
            let state = &mut $b.state;
            state.defun_start = None;
            Identity {
                name: state.name.take(),
                name_slot: state.name_slot.take(),
                display_id: state.display_id,
                live: state.live,
                inhibit_buffer_hooks: state.inhibit_buffer_hooks,
                window_named: state.window_named,
                order_node: state.order_node,
                terminal: state.terminal,
                per_buffer: std::mem::take(&mut $b.per_buffer),
                case_tables: $b.case_tables,
                local_keymap: $b.local_keymap,
                syntax_table: $b.syntax_table,
                category_table: $b.category_table,
            }
        }};
    }
    match object {
        Object::Buffer(b) => take!(b),
        Object::ByteBuffer(b) => take!(b),
        _ => unreachable!("a buffer"),
    }
}

fn put_identity(object: &mut Object, id: Identity) {
    macro_rules! put {
        ($b:expr) => {{
            $b.state.name = id.name;
            $b.state.name_slot = id.name_slot;
            $b.state.display_id = id.display_id;
            $b.state.live = id.live;
            $b.state.inhibit_buffer_hooks = id.inhibit_buffer_hooks;
            $b.state.window_named = id.window_named;
            $b.state.order_node = id.order_node;
            $b.state.terminal = id.terminal;
            $b.per_buffer = id.per_buffer;
            $b.case_tables = id.case_tables;
            $b.local_keymap = id.local_keymap;
            $b.syntax_table = id.syntax_table;
            $b.category_table = id.category_table;
        }};
    }
    match object {
        Object::Buffer(b) => put!(b),
        Object::ByteBuffer(b) => put!(b),
        _ => unreachable!("a buffer"),
    }
}

fn per_buffer(object: &mut Object) -> &mut crate::forwarded::PerBuffer {
    match object {
        Object::Buffer(b) => &mut b.per_buffer,
        Object::ByteBuffer(b) => &mut b.per_buffer,
        _ => unreachable!("a buffer"),
    }
}

fn state(object: &mut Object) -> &mut bytes::BufferState {
    match object {
        Object::Buffer(b) => &mut b.state,
        Object::ByteBuffer(b) => &mut b.state,
        _ => unreachable!("a buffer"),
    }
}

/// The per-buffer variables GNU swaps with the text.
const TEXT_VARIABLES: &[&str] = &[
    "buffer-undo-list", "mark-active", "bidi-display-reordering",
    "bidi-paragraph-direction", "bidi-paragraph-separate-re", "bidi-paragraph-start-re",
];

impl Vm {
    /// Swap the current buffer's text with OTHER's (Fbuffer_swap_text).
    pub(crate) fn buffer_swap_text(&mut self, other: Value) -> std::result::Result<(), prim::Fault> {
        use prim::Fault;
        // The current buffer resolved as everywhere else: nil makes
        // `*scratch*` current, so no index is taken from nil.
        let ia = self.buffer_index().map_err(Fault::Error)?;
        let current = self.buffer_cell();
        if !matches!(self.object_if(other), Some(Object::Buffer(_) | Object::ByteBuffer(_))) {
            return Err(Fault::Wrong("bufferp", other));
        }
        if !self.live_buffer_value(other) { return Err(Fault::Error("Cannot swap a dead buffer’s text".into())); }
        for buffer in [other, current] {
            match self.object_if(buffer) {
                Some(Object::Buffer(b)) if b.base != Value::NIL => return Err(Fault::Error("Cannot swap indirect buffers’s text".into())),
                Some(Object::Buffer(b)) if !b.indirect.is_empty() => return Err(Fault::Error("One of the buffers to swap has indirect buffers".into())),
                // VM2-IFC-HELD1: insert-file-contents holds its text buffer.
                Some(Object::ByteBuffer(b)) if b.held.is_some() =>
                    return Err(Fault::Error("VM2 cannot swap text while insert-file-contents decides its coding".into())),
                _ => {}
            }
        }
        // OTHER is a live buffer (checked above), so its index is at least 1.
        let ib = other.index(0).map_err(Fault::Error)? - 1;
        let mut members = self.buffer_referrers(ia);
        members.extend(self.buffer_referrers(ib));
        members.sort_unstable();
        members.dedup();
        if ia != ib {
            self.objects.swap(ia, ib);
            let (a, b) = (take_identity(self.objects.entry_mut(ia)), take_identity(self.objects.entry_mut(ib)));
            put_identity(self.objects.entry_mut(ia), b);
            put_identity(self.objects.entry_mut(ib), a);
            // The identities came back; the text's variables go with it.
            let slots: Vec<u16> = TEXT_VARIABLES.iter().filter_map(|name| match crate::forwarded::Forwarded::lookup(name) {
                Some(crate::forwarded::Fwd::Buffer(i)) => Some(i),
                _ => None,
            }).collect();
            let mut b_vars = std::mem::take(per_buffer(self.objects.entry_mut(ib)));
            per_buffer(self.objects.entry_mut(ia)).swap_text_slots(&mut b_vars, &slots);
            *per_buffer(self.objects.entry_mut(ib)) = b_vars;
            // The markers and overlays of each text now belong to the other.
            let swapped = |b: Value| if b == current { Some(other) } else if b == other { Some(current) } else { None };
            for i in members {
                let to = match self.objects.entry_mut(i) {
                    Object::Marker(m) => swapped(m.buffer).inspect(|&to| m.buffer = to),
                    Object::Overlay(o) => swapped(o.buffer).inspect(|&to| o.buffer = to),
                    _ => None,
                };
                if let Some(to) = to { self.note_referrer(to, i); }
            }
        }
        for index in [ia, ib] { state(self.objects.entry_mut(index)).record_change(true); }
        // A window's markers stay in its own buffer: point at BEGV and the
        // start at 1, as set-window-buffer starts (VM2-WB1).
        let windows: Vec<Value> = self.referrers().windows.clone().into_iter().filter_map(|i| match &self.objects[i] {
            Object::Window(w) if !w.dead && (w.buffer == current || w.buffer == other) => Some(Value::reference(i + 1, 0)),
            _ => None,
        }).collect();
        for window in windows {
            let (buffer, point, start, id) = { let w = self.window(window).map_err(Fault::Error)?; (w.buffer, w.point, w.start, w.id) };
            // Its text changed with no edit its snapshot's key could see.
            self.display_state.forget_window(id);
            let begv = Value::integer(self.buffer_begv(buffer).map_err(Fault::Error)?).map_err(Fault::Error)?;
            self.set_marker_object(point, begv, buffer).map_err(Fault::Error)?;
            self.set_marker_object(start, Value::integer(1).map_err(Fault::Error)?, buffer).map_err(Fault::Error)?;
        }
        self.display_state.version += 1;
        Ok(())
    }

    /// BUFFER's accessible start as a character position.
    fn buffer_begv(&self, buffer: Value) -> Result<i64> {
        let text = self.text(buffer)?;
        text.position(text.accessible().start)
    }

    /// Exchange the text (and markers/overlays/text-variables) between a
    /// terminal's primary buffer and its private dormant backing buffer while
    /// keeping the primary buffer's identity, windows, locals, and indirects.
    pub(crate) fn swap_terminal_text(
        &mut self,
        primary: Value,
        dormant: Value,
        mut incoming_indirects: Vec<crate::terminal::binding::SavedIndirect>,
    ) -> Result<Vec<crate::terminal::binding::SavedIndirect>> {
        let (ia, ib) = (primary.index(0)? - 1, dormant.index(0)? - 1);
        if ia == ib {
            return Ok(incoming_indirects);
        }
        let indirect = match self.objects.get(ia) {
            Some(Object::Buffer(b)) => b.indirect.clone(),
            _ => return Err("Missing terminal buffer".into()),
        };
        let mut members = self.buffer_referrers(ia);
        members.extend(self.buffer_referrers(ib));
        for &ind in &indirect {
            if let Ok(idx) = ind.index(0) {
                members.extend(self.buffer_referrers(idx - 1));
            }
        }
        members.sort_unstable();
        members.dedup();
        let snapshots = self.snapshot_indirects(&indirect)?;
        self.swap_buffer_storage(ia, ib, &indirect);
        let mut outgoing = self.anchor_outgoing_indirects(dormant, snapshots)?;
        self.retarget_terminal_referrers(&members, primary, dormant, &mut outgoing, &incoming_indirects);
        self.rebind_indirect_buffers(ia, &indirect, &mut incoming_indirects)?;
        for index in [ia, ib] {
            state(self.objects.entry_mut(index)).record_change(true);
        }
        self.reset_swapped_windows(primary, &indirect)?;
        self.display_state.version += 1;
        Ok(outgoing)
    }

    fn snapshot_indirects(&mut self, indirect: &[Value]) -> Result<Vec<IndirectSnapshot>> {
        let mut out = Vec::with_capacity(indirect.len());
        for &ind in indirect {
            let idx = ind.index(0)? - 1;
            if let Some(Object::Buffer(b)) = self.objects.get_entry_mut(idx) {
                let r = b.accessible();
                out.push(IndirectSnapshot {
                    buffer: ind,
                    point: b.point.0,
                    begv: r.start.0,
                    zv: r.end.0,
                    overlay_values: std::mem::take(&mut b.overlay_values),
                });
            }
        }
        Ok(out)
    }

    fn anchor_outgoing_indirects(
        &mut self,
        dormant: Value,
        snapshots: Vec<IndirectSnapshot>,
    ) -> Result<Vec<crate::terminal::binding::SavedIndirect>> {
        let mut out = Vec::with_capacity(snapshots.len());
        for snap in snapshots {
            let point_marker = self.allocate_byte_marker(dormant, snap.point, romacs_store::Bias::Left)?;
            let begv_marker = self.allocate_byte_marker(dormant, snap.begv, romacs_store::Bias::Left)?;
            let zv_marker = self.allocate_byte_marker(dormant, snap.zv, romacs_store::Bias::Right)?;
            out.push(crate::terminal::binding::SavedIndirect {
                buffer: snap.buffer,
                point_marker,
                begv_marker,
                zv_marker,
                overlay_values: snap.overlay_values,
                markers: Vec::new(),
                overlays: Vec::new(),
            });
        }
        Ok(out)
    }

    fn allocate_byte_marker(&mut self, buffer: Value, byte: usize, bias: romacs_store::Bias) -> Result<Value> {
        let anchor = self.create_buffer_marker(buffer, 0, byte, bias)?;
        let marker = self.allocate_object(Object::Marker(Box::new(crate::annotations::Marker {
            buffer,
            anchor: Some(anchor),
            bias,
            last_position: 0,
        })));
        self.note_referrer(buffer, marker.index(0)? - 1);
        Ok(marker)
    }

    /// Detach any dormant-screen annotations owned by an indirect buffer killed
    /// while its terminal base is showing the alternate screen.
    pub(crate) fn detach_killed_terminal_indirect(&mut self, buffer: Value) -> Result<()> {
        let mut found = Vec::new();
        for b in &mut self.terminal_bindings.bindings {
            let Some(screen) = &mut b.dormant else { continue };
            while let Some(pos) = screen.indirects.iter().position(|ind| ind.buffer == buffer) {
                found.push((screen.buffer, screen.indirects.remove(pos)));
            }
        }
        for (dormant, saved) in found {
            let _ = self.take_byte_marker(saved.begv_marker);
            let _ = self.take_byte_marker(saved.zv_marker);
            let _ = self.take_byte_marker(saved.point_marker);
            for m in saved.markers {
                self.detach_killed_dormant_marker(m, dormant)?;
            }
            for o in saved.overlays {
                if self.overlay(o)?.buffer == dormant {
                    self.delete_overlay_object(o)?;
                }
            }
        }
        Ok(())
    }

    fn detach_killed_dormant_marker(&mut self, marker: Value, dormant: Value) -> Result<()> {
        let (buf, anchor) = {
            let m = self.marker(marker)?;
            (m.buffer, m.anchor)
        };
        if buf != dormant {
            return Ok(());
        }
        let last_pos = self.marker_position_value(marker).ok().and_then(|v| v.integer_value());
        if let Some(a) = anchor
            && self.live_buffer_value(dormant)
        {
            let _ = self.text_mut(dormant)?.remove_marker(a);
        }
        if let Object::Marker(m) = self.object_mut(marker)? {
            m.buffer = Value::NIL;
            m.anchor = None;
            if let Some(pos) = last_pos {
                m.last_position = pos;
            }
        }
        Ok(())
    }

    fn take_byte_marker(&mut self, marker: Value) -> Result<Option<usize>> {
        let (buf, anchor) = {
            let m = self.marker(marker)?;
            (m.buffer, m.anchor)
        };
        let pos = match anchor {
            Some(a) if self.live_buffer_value(buf) => self.text_mut(buf)?.remove_marker(a),
            _ => None,
        };
        if let Object::Marker(m) = self.object_mut(marker)? {
            m.buffer = Value::NIL;
            m.anchor = None;
        }
        Ok(pos)
    }

    fn retarget_terminal_referrers(
        &mut self,
        members: &[usize],
        primary: Value,
        dormant: Value,
        outgoing: &mut [crate::terminal::binding::SavedIndirect],
        incoming: &[crate::terminal::binding::SavedIndirect],
    ) {
        let mut restore_marker = crate::HashMap::default();
        let mut restore_overlay = crate::HashMap::default();
        for saved in incoming {
            if !self.live_buffer_value(saved.buffer) {
                continue;
            }
            for &m in &saved.markers { restore_marker.insert(m.0, saved.buffer); }
            for &o in &saved.overlays { restore_overlay.insert(o.0, saved.buffer); }
        }
        for &i in members {
            let val = Value::reference(i + 1, 0);
            let to = match self.objects.entry_mut(i) {
                Object::Marker(m) => retarget_buf(&mut m.buffer, val, primary, dormant, &restore_marker, outgoing, true),
                Object::Overlay(o) => retarget_buf(&mut o.buffer, val, primary, dormant, &restore_overlay, outgoing, false),
                _ => None,
            };
            if let Some(to) = to {
                self.note_referrer(to, i);
            }
        }
    }

    fn swap_buffer_storage(&mut self, ia: usize, ib: usize, indirect: &[Value]) {
        self.objects.swap(ia, ib);
        let (a, b) = (take_identity(self.objects.entry_mut(ia)), take_identity(self.objects.entry_mut(ib)));
        put_identity(self.objects.entry_mut(ia), b);
        put_identity(self.objects.entry_mut(ib), a);
        if let Object::Buffer(buf) = self.objects.entry_mut(ia) {
            buf.indirect = indirect.to_vec();
        }
        if let Object::Buffer(buf) = self.objects.entry_mut(ib) {
            buf.indirect.clear();
        }
        let slots: Vec<u16> = TEXT_VARIABLES
            .iter()
            .filter_map(|name| match crate::forwarded::Forwarded::lookup(name) {
                Some(crate::forwarded::Fwd::Buffer(i)) => Some(i),
                _ => None,
            })
            .collect();
        let mut b_vars = std::mem::take(per_buffer(self.objects.entry_mut(ib)));
        per_buffer(self.objects.entry_mut(ia)).swap_text_slots(&mut b_vars, &slots);
        *per_buffer(self.objects.entry_mut(ib)) = b_vars;
    }

    fn rebind_indirect_buffers(
        &mut self,
        base_index: usize,
        indirect: &[Value],
        incoming: &mut Vec<crate::terminal::binding::SavedIndirect>,
    ) -> Result<()> {
        let donor = match self.objects.get(base_index) {
            Some(Object::Buffer(b)) => b.text.share(),
            _ => return Ok(()),
        };
        let total = donor.len_bytes();
        for &ind in indirect {
            let idx = ind.index(0)? - 1;
            let saved = incoming.iter().position(|s| s.buffer == ind).map(|p| incoming.swap_remove(p));
            let restored = match saved {
                Some(s) => {
                    let begv = self.take_byte_marker(s.begv_marker)?.unwrap_or(0);
                    let zv = self.take_byte_marker(s.zv_marker)?.unwrap_or(total);
                    let pt = self.take_byte_marker(s.point_marker)?.unwrap_or(begv);
                    Some((begv, zv, pt, s.overlay_values))
                }
                None => None,
            };
            if let Some(Object::Buffer(b)) = self.objects.get_entry_mut(idx) {
                b.text.body = donor.body.share();
                b.text.state.modification = donor.state.modification.share();
                b.text.ts_linecols = [crate::treesit::EMPTY_LINECOL; 3];
                if let Some((begv, zv, pt, overlay_values)) = restored {
                    let start = clamp_char_boundary(&b.text, begv.min(total));
                    let end = clamp_char_boundary(&b.text, zv.clamp(start, total));
                    let pt = clamp_char_boundary(&b.text, pt.clamp(start, end));
                    b.set_view(ByteOffset(start)..ByteOffset(end), ByteOffset(pt));
                    b.overlay_values = overlay_values;
                } else {
                    b.set_view(ByteOffset(0)..ByteOffset(total), ByteOffset(0));
                    b.overlay_values.clear();
                }
                b.state.record_change(true);
            }
        }
        for stale in incoming.drain(..) {
            let _ = self.take_byte_marker(stale.begv_marker);
            let _ = self.take_byte_marker(stale.zv_marker);
            let _ = self.take_byte_marker(stale.point_marker);
        }
        Ok(())
    }

    fn reset_swapped_windows(&mut self, primary: Value, indirect: &[Value]) -> Result<()> {
        let windows: Vec<(Value, Value)> = self
            .referrers()
            .windows
            .clone()
            .into_iter()
            .filter_map(|i| match &self.objects[i] {
                Object::Window(w) if !w.dead && (w.buffer == primary || indirect.contains(&w.buffer)) => {
                    Some((Value::reference(i + 1, 0), w.buffer))
                }
                _ => None,
            })
            .collect();
        for (window, buffer) in windows {
            let (point, start, id) = {
                let w = self.window(window)?;
                (w.point, w.start, w.id)
            };
            self.display_state.forget_window(id);
            let begv = self.buffer_begv(buffer)?;
            let target_pt = if buffer == primary {
                begv
            } else {
                let text = self.text(buffer)?;
                text.position(text.point())?
            };
            let target_start = if buffer == primary { 1 } else { begv };
            self.set_marker_object(point, Value::integer(target_pt)?, buffer)?;
            self.set_marker_object(start, Value::integer(target_start)?, buffer)?;
        }
        Ok(())
    }
}

struct IndirectSnapshot {
    buffer: Value,
    point: usize,
    begv: usize,
    zv: usize,
    overlay_values: crate::HashMap<romacs_store::overlays::OverlayId, Value>,
}

fn retarget_buf(
    buf: &mut Value,
    val: Value,
    primary: Value,
    dormant: Value,
    restore: &crate::HashMap<u64, Value>,
    outgoing: &mut [crate::terminal::binding::SavedIndirect],
    is_marker: bool,
) -> Option<Value> {
    if *buf == primary {
        *buf = dormant;
        Some(dormant)
    } else if *buf == dormant {
        let dest = restore.get(&val.0).copied().unwrap_or(primary);
        *buf = dest;
        Some(dest)
    } else if let Some(slot) = outgoing.iter_mut().find(|s| s.buffer == *buf) {
        if is_marker { slot.markers.push(val); } else { slot.overlays.push(val); }
        *buf = dormant;
        Some(dormant)
    } else {
        None
    }
}

fn clamp_char_boundary(text: &crate::text::Text, mut byte: usize) -> usize {
    byte = byte.min(text.len_bytes());
    while byte > 0 && text.char_of_byte(ByteOffset(byte)).is_err() {
        byte -= 1;
    }
    byte
}

#[cfg(test)]
mod tests {
    use crate::Vm;

    /// The first form of a fresh VM finds its `*scratch*' not yet made, the
    /// current buffer nil: `buffer-swap-text' swaps with the `*scratch*' nil
    /// resolves to, and takes no index from nil.
    #[test]
    fn swapping_text_as_the_first_form_swaps_with_scratch() {
        let mut vm = Vm::new();
        let swapped = vm.eval_source_raw("(let ((b (get-buffer-create \"swap-target\" t))) (buffer-swap-text b) (insert \"here\") \
            (list (buffer-name) (buffer-string) (buffer-size b)))").unwrap();
        assert_eq!(vm.display(swapped).unwrap(), "(\"*scratch*\" \"here\" 0)");
    }
    /// A window reset reads BEGV alone: one byte-to-character conversion, not
    /// one for ZV as well.
    #[test]
    fn begv_converts_only_the_start() {
        let mut vm = Vm::new();
        let buffer = vm.eval_source_raw("(progn (insert \"aéλz\") (narrow-to-region 2 4) (current-buffer))").unwrap();
        let before = crate::text::char_conversions();
        assert_eq!(vm.buffer_begv(buffer).unwrap(), 2);
        assert_eq!(crate::text::char_conversions() - before, 1);
    }
}

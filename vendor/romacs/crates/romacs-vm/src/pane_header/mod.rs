//! The root frame's pane headers (VM2-PANE-HEADER): a band atop each pane,
//! GNU's per-window tab line, drawn natively in Rust from
//! `romacs-pane-header-segments' (`spec.rs', `render.rs', `cut.rs'), kept per window
//! (`headers.rs'), clicked through `romacs--pane-header-string-at'
//! (`click.rs'), floated over an unfocused `float` pane's body
//! (`float.rs`). The same segments expand inline where a mode line names
//! `romacs--pane-header-text' (`romacs-pane-header-style' `none', and
//! `format-mode-line').
use super::mode_line;
use crate::{data::Object, *};
use romacs_layout_input::Face;

#[path = "spec.rs"]
mod spec;
#[path = "render.rs"]
mod render;
#[path = "click.rs"]
mod click;
#[path = "headers.rs"]
mod headers;
#[path = "embed.rs"]
mod embed;
#[path = "cut.rs"]
mod cut;
#[path = "float.rs"]
mod float;
pub(crate) use headers::HeaderRecord;

pub(super) fn name_hash(name: Option<&str>) -> u64 {
    let Some(s) = name else { return 0 };
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

impl Vm {
    /// The selected window, or while it is the mini-window of an active
    /// minibuffer, the live window that minibuffer was entered from.
    pub(crate) fn real_selected_window(&mut self) -> Result<Value> {
        let selected = self.selected_window_value()?;
        if !self.window(selected)?.mini { return Ok(selected); }
        let level = self.known_slot(Known::RomacsMinibufLevel);
        if !self.variable_value(level)?.integer_value().is_some_and(|n| n > 0) { return Ok(selected); }
        let origin = self.known_slot(Known::RomacsMinibufSelectedWindow);
        let origin = self.variable_value(origin)?;
        Ok(match self.object_if(origin) {
            Some(Object::Window(w)) if w.live() => origin,
            _ => selected,
        })
    }

    /// The window of top-level frame ROOT whose pane is the active one, and
    /// whether it holds the input focus: the real selected window while it
    /// is one of ROOT's ordinary windows; else ROOT's own selected window,
    /// or, when that is its mini-window, its ordinary window used last.
    pub(crate) fn active_pane_window(&mut self, root: Value) -> Result<(Value, bool)> {
        let real = self.real_selected_window()?;
        let w = self.window(real)?;
        if w.frame == root && !w.mini { return Ok((real, true)); }
        let selected = self.frame(root)?.selected;
        if self.window(selected).is_ok_and(|w| w.live() && !w.mini) { return Ok((selected, false)); }
        let mut leaves = vec![];
        self.window_leaves(self.frame(root)?.root, &mut leaves)?;
        let last = leaves.into_iter().max_by_key(|&v| self.window(v).map_or(0, |w| w.use_time));
        Ok((last.unwrap_or(selected), false))
    }

    /// Structural hash of VALUE, a format (up to BUDGET nodes), invariant
    /// across garbage collections, which move objects: neither the title
    /// nor a pane header is recomputed for a collection alone.
    fn hash_form(&self, value: Value, budget: &mut usize, hasher: &mut impl std::hash::Hasher) -> bool {
        use std::hash::Hash;
        if *budget == 0 { return false; }
        *budget -= 1;
        if value == Value::NIL || value == Value::UNBOUND { (0u8, value == Value::UNBOUND).hash(hasher); return true; }
        if value == Value::TRUE { 1u8.hash(hasher); return true; }
        if let Some(n) = value.integer_value() { (2u8, n).hash(hasher); return true; }
        if let Some(slot) = value.index_if(7).and_then(|i| i.checked_sub(1)) {
            (3u8, slot, self.symbol_names.get(slot)).hash(hasher);
            return true;
        }
        if let Some(view) = self.str_view(value) {
            (4u8, view.is_multibyte(), view.bytes()).hash(hasher);
            return true;
        }
        if let Ok((car, cdr)) = self.cons_pair(value) {
            5u8.hash(hasher);
            return self.hash_form(car, budget, hasher)
                && self.hash_form(cdr, budget, hasher);
        }
        false
    }
    /// The window title's format hash (when structural), and what a format of
    /// `%b' depends on (`romacs--title-format-static-p'): the selected
    /// window's buffer name, `frame-title-format''s content, `multiple-frames',
    /// and what moves mode lines.  Not point or `gc_stats.collections', so
    /// neither cursor motion nor GC recomputes the title.
    pub fn frame_title_key(&mut self) -> Result<(Option<u64>, u64)> {
        use std::hash::{Hash, Hasher};
        let window = self.selected_window_value()?;
        let buffer = self.window(window)?.buffer;
        let state = match self.object(buffer)? {
            Object::Buffer(b) => &b.state,
            Object::ByteBuffer(b) => &b.state,
            _ => return Err("buffer required".into()),
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        state.name.hash(&mut hasher);
        let format_slot = self.slot("frame-title-format");
        let format_val = self.variable_value(format_slot)?;
        let multi_slot = self.slot("multiple-frames");
        let multi = self.variable_value(multi_slot)? != Value::NIL;
        let mut fmt_hasher = std::collections::hash_map::DefaultHasher::new();
        let mut budget = 64;
        let format = self.hash_form(format_val, &mut budget, &mut fmt_hasher)
            .then(|| fmt_hasher.finish());
        (format, multi, self.mode_line_stamp(buffer)).hash(&mut hasher);
        Ok((format, hasher.finish()))
    }

    /// VALUE's content as a key a moving collection leaves alone: its
    /// structural hash (`hash_form`), or, past 256 nodes or for an object
    /// with no structure to read, its identity and the collection count.
    pub(super) fn content_key(&self, value: Value) -> (u64, u64) {
        use std::hash::Hasher;
        let (mut hasher, mut budget) = (std::collections::hash_map::DefaultHasher::new(), 256);
        if self.hash_form(value, &mut budget, &mut hasher) { (0, hasher.finish()) } else { (self.gc.stats.collections.wrapping_add(1), value.0) }
    }

    /// BUF's process as a header shows it: its serial, its output tick and
    /// its status (`content_key`); zeros for none.
    pub(super) fn buffer_process_key(&mut self, buf: Value) -> (u64, u64, (u64, u64)) {
        let slot = self.known_slot(Known::ProcessAlist);
        let mut tail = match self.var(slot) { Value::UNBOUND => Value::NIL, v => v };
        while let Ok((pair, rest)) = self.cons_pair(tail) {
            if let Ok((_, p)) = self.cons_pair(pair)
                && let Some(Object::Process(proc)) = self.object_if(p)
                && proc.get(crate::subprocess::Slot::Buffer) == buf
            {
                let (serial, tick, raw, status) = (proc.serial, proc.tick, proc.raw_status, proc.get(crate::subprocess::Slot::Status));
                let st = raw.map_or_else(|| self.content_key(status), |r| (1, r as u64));
                return (serial, tick, st);
            }
            tail = rest;
        }
        (0, 0, (0, 0))
    }

    /// The selected window's pane header segments as one line of text, for
    /// the current buffer: what a mode line naming `romacs--pane-header-text'
    /// shows outside a band's expansion, `%' doubled as a format's literal.
    fn pane_header_text(&mut self) -> Result<String> {
        let window = self.selected_window_value()?;
        let buffer = self.buffer_cell();
        let columns = (self.window(window)?.width / self.window_state.column.max(1)).max(1) as usize;
        Ok(self.render_native_bar_text(window, buffer, columns)?.replace('%', "%%"))
    }

    /// The advance of each character of TEXT, in FACES on FACE's
    /// background, as the host paints a band of it (`host_band_advances`:
    /// each character on its own, as the painter's `band_chars`); with no
    /// host, as many columns as each character's width. What a click on a
    /// band places by: no box's side adds to an advance, as the band's
    /// painter adds none.
    pub(super) fn band_advances(&mut self, faces: &[Face], face: romacs_layout_input::FaceHandle, text: &romacs_layout_input::TextSlice) -> Result<Vec<f32>> {
        if !(self.display_state.hosted && self.has_layout_host()) {
            let (rule, column) = (self.width_rule()?, crate::layout_view::px_f32(self.window_state.column.max(1)));
            return Ok(text.utf8.chars().map(|c| rule.width(c as u32) as f32 * column).collect());
        }
        let background = faces.get(face.0 as usize).ok_or("invalid band face")?.background;
        let input = romacs_layout_input::MeasureInput {
            font_selection: self.display_state.font_selection_order,
            font_alternatives: self.font_alternative_state()?,
            fontsets: self.fontset_state(),
            no_font: self.no_font_display(),
            faces: faces.iter().map(|f| Face { background, decor: romacs_layout_input::Decor { boxed: None, ..f.decor }, ..f.clone() }).collect(),
            text: text.clone(),
        };
        self.host_band_advances(&input)
    }

    fn set_buffer_point_clamped(&mut self, buffer: Value, pos: i64) -> Result<()> {
        let pos = pos.max(1) as usize;
        match self.object_mut(buffer)? {
            Object::Buffer(b) => {
                let acc = b.accessible();
                let (begv, zv) = (b.char_of_byte(acc.start)?.0 + 1, b.char_of_byte(acc.end)?.0 + 1);
                b.point = b.byte_of_char(crate::coordinates::CharOffset(pos.clamp(begv, zv) - 1))?;
            }
            Object::ByteBuffer(b) => b.point = crate::coordinates::ByteOffset((pos - 1).clamp(b.restriction.start.0, b.restriction.end.0)),
            _ => return Err("buffer required".into()),
        }
        Ok(())
    }

    /// Run F with WINDOW selected, WINDOW's point installed in BUFFER, and BUFFER current,
    /// keeping roots on a GC-traced stack so nested expansions never clobber outer state.
    pub(super) fn window_line<T>(&mut self, window: Value, buffer: Value, columns: usize,
                                 f: impl FnOnce(&mut Vm, &mode_line::SpecState) -> Result<T>) -> Result<T> {
        let stack = self.slot("#:vm2-pane-header-stack");
        let saved_buf = self.buffer_cell();
        let saved_sel = self.frame(self.frame_value_peek())?.selected;
        let swap_pt = window != saved_sel && self.window(window)?.buffer == buffer;
        let target_pt = swap_pt.then(|| self.window_point_value(window)?.as_integer()).transpose()?;
        let saved_pt = swap_pt.then(|| self.buffer_point_position(buffer)).transpose()?;
        let entry = self.list_value(&[window, buffer, saved_buf, saved_sel]);
        let prev = match self.var(stack) { Value::UNBOUND => Value::NIL, v => v };
        let pushed = self.alloc_cons(entry, prev);
        self.set_var(stack, pushed);
        let prev_building = self.display_state.building_band;
        self.display_state.building_band = true;
        self.display_state.formatting_band += 1;
        let outcome = (|| {
            let (win, r1) = self.cons_pair(self.cons_pair(self.var(stack))?.0)?;
            let (buf, _) = self.cons_pair(r1)?;
            let [_, below] = self.window_dividers(win)?;
            let text_height = self.window(win)?.height.saturating_sub(below);
            if let Some(pt) = target_pt { self.set_buffer_point_clamped(buf, pt)?; }
            self.set_buffer_cell(buf);
            self.frame_mut(self.frame_value_peek())?.selected = win;
            let mut state = self.mode_line_state_values(win, buf, text_height)?;
            state.clip = Some(columns);
            f(self, &state)
        })();
        self.display_state.formatting_band -= 1;
        self.display_state.building_band = prev_building;
        if let Ok((top, rest)) = self.cons_pair(self.var(stack)) {
            self.set_var(stack, if rest == Value::NIL { Value::UNBOUND } else { rest });
            if let Ok((_, r1)) = self.cons_pair(top) && let Ok((buf_v, r2)) = self.cons_pair(r1)
                && let Ok((old_buf, r3)) = self.cons_pair(r2) && let Ok((old_sel, _)) = self.cons_pair(r3)
            {
                if let Some(pt) = saved_pt && self.buffer_state(buf_v).is_ok_and(|b| b.live) { let _ = self.set_buffer_point_clamped(buf_v, pt); }
                if self.window(old_sel).is_ok_and(|w| w.live()) { self.frame_mut(self.frame_value_peek())?.selected = old_sel; }
                if self.buffer_state(old_buf).is_ok_and(|b| b.live) { self.set_buffer_cell(old_buf); }
            }
        }
        outcome
    }

}

/// The pane headers' surface for Lisp (prims/bars.rs).
impl crate::window::Windows<'_> {
    /// `romacs--pane-header-string-at` for WINDOW (nil: the selected one) at
    /// X pixels from its header's left (`Vm::pane_header_string_at`).
    pub(crate) fn pane_header_string_at(&mut self, window: Value, x: Value) -> std::result::Result<Value, crate::prim::Fault> {
        self.vm.ensure_windows().map_err(crate::prim::Fault::Error)?;
        let window = if window == Value::NIL { self.vm.selected_window_value().map_err(crate::prim::Fault::Error)? } else { window };
        if !self.vm.window(window).is_ok_and(crate::window::Window::live) { return Err(crate::prim::Fault::Wrong("window-live-p", window)); }
        // An integer past any header's width finds nothing, as i32::MAX does.
        let x = match self.vm.object_if(x) {
            Some(Object::Float(f)) => *f,
            _ => f64::from(i32::try_from(x.integer_value().ok_or_else(|| crate::prim::Fault::Wrong("numberp", x))?).unwrap_or(i32::MAX)),
        };
        self.vm.pane_header_string_at(window, x).map_err(crate::prim::Fault::Error)
    }

    /// `romacs--pane-header-text`: the segments of the selected window's
    /// pane header as one line of text (`Vm::pane_header_text`).
    pub(crate) fn pane_header_text(&mut self) -> std::result::Result<Value, crate::prim::Fault> {
        self.vm.ensure_windows().map_err(crate::prim::Fault::Error)?;
        let text = self.vm.pane_header_text().map_err(crate::prim::Fault::Error)?;
        Ok(self.vm.make_lisp_string(text.into_bytes(), true))
    }
}

#[cfg(test)]
mod frame_title_tests {
    use crate::Vm;

    #[test]
    fn frame_title_key_survives_gc_and_detects_format_mutations() {
        let mut vm = Vm::new();
        vm.eval_source(r#"(setq frame-title-format (list "%b" " - Romacs"))"#).unwrap();
        let k1 = vm.frame_title_key().unwrap();
        assert!(k1.0.is_some());
        vm.eval_source("(garbage-collect)").unwrap();
        let k2 = vm.frame_title_key().unwrap();
        assert_eq!(k1, k2, "GC must not invalidate frame_title_key");

        vm.eval_source(r#"(setcar frame-title-format "%b!")"#).unwrap();
        let k3 = vm.frame_title_key().unwrap();
        assert_ne!(k2, k3, "in-place format edit must move frame_title_key");

        vm.eval_source(r#"(setq frame-title-format "custom %b")"#).unwrap();
        let k4 = vm.frame_title_key().unwrap();
        assert_ne!(k3, k4, "setq format must move frame_title_key");

        vm.eval_source(r#"(rename-buffer "renamed")"#).unwrap();
        let k5 = vm.frame_title_key().unwrap();
        assert_ne!(k4.1, k5.1, "buffer rename must move frame_title_key");
    }

    #[test]
    fn local_as_str_reads_utf8_and_rejects_raw_bytes() {
        let mut vm = Vm::new();
        assert_eq!(vm.eval_source(r#""plain ascii""#).unwrap().as_str(), Some("plain ascii"));
        assert_eq!(vm.eval_source(r#"(propertize "title → ok" 'face 'bold)"#).unwrap().as_str(), Some("title → ok"));
        assert_eq!(vm.eval_source(r#"(unibyte-string ?a 255)"#).unwrap().as_str(), None);
        assert_eq!(vm.eval_source(r#"(string-to-multibyte (unibyte-string ?a 255))"#).unwrap().as_str(), None);
        assert_eq!(vm.eval_source("42").unwrap().as_str(), None);
    }
}

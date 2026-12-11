//! Mode-line and header-line band formatting, `format-mode-line`, band slice
//! conversion, stretch resolution, and band face selection.
use super::{FaceTable, TableRef, mode_line};
use crate::{Form, Result, Value, Vm, coordinates::ByteOffset, data::{self, Object}, properties::Key};
use romacs_layout_input::{BandStretches, FaceHandle, FaceRun, Stretch, StretchWidth, TextSlice};

/// The bands redisplay built for a window, before their faces.
#[derive(Default)]
pub(super) struct Bands {
    pub(super) mode_line: Option<mode_line::Band>,
    pub(super) header_line: Option<mode_line::Band>,
}

/// A mode-line band as a text slice whose faces index TABLE, and the
/// stretches its runs of SPACES make (`Vm::band_spaces').
pub(super) fn band_slice(vm: &Vm, table: &FaceTable, band: mode_line::Band, base: &str, spaces: &[(std::ops::Range<usize>, StretchWidth)]) -> (TextSlice, Vec<Stretch>) {
    let (utf8, runs, stretches) = shown_band(&band.text, band.runs, spaces);
    (TextSlice { extends: vec![],
        face_runs: runs.into_iter()
            .filter_map(|(bytes, face)| Some(FaceRun { bytes, face: vm.band_face(table, &face, base)? }))
            .collect(),
        utf8,
        raw: vec![],
    }, stretches)
}

/// A band's text as the display shows it, with its face runs moved to
/// match: a C0 control character or DEL as `^X` (`ctl-arrow'), a C1 one as
/// its octal escape, as GNU's display of a mode or header line shows them;
/// each run of SPACES, the characters a `(space ...)' display replaces, as
/// one placeholder space, the stretch at its byte. `format-mode-line'
/// keeps them; a subject with a control character in a header line is
/// drawn, never refused.
pub(super) fn shown_band<T>(text: &str, runs: Vec<(std::ops::Range<usize>, T)>, spaces: &[(std::ops::Range<usize>, StretchWidth)])
                 -> (String, Vec<(std::ops::Range<usize>, T)>, Vec<Stretch>) {
    if spaces.is_empty() && !text.chars().any(char::is_control) {
        return (text.to_owned(), runs, vec![]);
    }
    // (old byte, new byte) at each character, then the end.
    let mut map = Vec::with_capacity(text.len() + 1);
    let mut shown = String::with_capacity(text.len() + 8);
    let mut stretches = vec![];
    let mut spaces = spaces.iter().peekable();
    for (at, c) in text.char_indices() {
        map.push((at, shown.len()));
        while spaces.peek().is_some_and(|(bytes, _)| bytes.end <= at) { spaces.next(); }
        if let Some((bytes, width)) = spaces.peek().filter(|(bytes, _)| bytes.contains(&at)) {
            if at == bytes.start {
                stretches.push(Stretch { byte: shown.len(), width: *width, tree: None, rule: None });
                shown.push(' ');
            }
            continue;
        }
        match c {
            '\u{0}'..='\u{1f}' | '\u{7f}' => { shown.push('^'); shown.push(char::from((c as u8) ^ 0x40)); }
            c if c.is_control() => shown.push_str(&format!("\\{:o}", c as u32)),
            c => shown.push(c),
        }
    }
    map.push((text.len(), shown.len()));
    let moved = |byte: usize| map[map.partition_point(|&(old, _)| old < byte)].1;
    let runs = runs.into_iter().map(|(bytes, face)| (moved(bytes.start)..moved(bytes.end), face)).collect();
    (shown, runs, stretches)
}

impl Vm {
    /// The format WINDOW's mode-line band expands, converted: GNU's
    /// (`window_mode_line_format') for a window that wants one.
    pub(super) fn window_band_format(&mut self, window: Value) -> Result<Option<Form>> {
        if !self.window_wants_mode_line(window)? { return Ok(None); }
        let value = self.window_mode_line_format(window)?.unwrap_or(Value::NIL);
        Ok(Some(self.mode_line_form(value)))
    }
    /// The mode line, or with HEADER the header line, WINDOW paints now
    /// and its face: the last painted band while it still has one, else one
    /// row of the band's face, else none (CURRENT_MODE_LINE_HEIGHT,
    /// CURRENT_HEADER_LINE_HEIGHT).
    pub(crate) fn painted_band(&mut self, window: Value, header: bool) -> Result<(Option<TextSlice>, FaceHandle, Vec<Stretch>)> {
        let w = self.window(window)?;
        let id = w.id;
        let wants = if header {
            crate::window::Windows::new(self).header_line_format(window).map_err(crate::forwarded::fault_text)? != Value::NIL
        } else {
            self.window_wants_mode_line(window)?
        };
        // Its handles index the table it was published with.
        let table = self.window_faces(window)?;
        let current = self.display_state.shown.get(&id).is_some_and(|shown| shown.table == table.id());
        let shown = self.display_state.previous.get(&id).filter(|_| current)
            .map(|p| if header { (p.header_line.clone(), p.header_line_face, p.band_stretches.header_line.clone()) }
                     else { (p.mode_line.clone(), p.mode_line_face, p.band_stretches.mode_line.clone()) });
        Ok(match (wants, shown) {
            (false, shown) => (None, shown.map_or(FaceHandle(0), |(_, face, _)| face), vec![]),
            (true, Some((Some(band), face, stretches))) => (Some(band), face, stretches),
            (true, _) => {
                let name = if header { self.header_line_face_name(window)? } else { self.mode_line_face_name(window)? };
                let face = self.named(self.face_table(&table), &name).ok_or("band face required")?;
                (Some(TextSlice { extends: vec![], utf8: " ".into(), face_runs: vec![], raw: vec![] }), face, vec![])
            }
        })
    }
    // A format can call format-mode-line again from :eval. Each call roots
    // its window, buffer and saved selection in slots of its own depth.
    #[inline(always)]
    fn format_mode_line_roots(&mut self, window: Value, buffer: Value, face: Value) -> Result<[usize; 5]> {
        let depth = (0..).find(|d| { let slot = self.slot(&format!("#:vm2-format-mode-line-{d}")); self.var(slot) == Value::UNBOUND }).unwrap();
        let slots = ["", "-buffer", "-face", "-selected", "-current"]
            .map(|suffix| self.slot(&format!("#:vm2-format-mode-line-{depth}{suffix}")));
        let [root, buffer_slot, face_slot, saved_window, saved_buffer] = slots;
        self.set_var(root, window);
        self.set_var(buffer_slot, buffer);
        self.set_var(face_slot, face);
        let selected = self.selected_window_value()?;
        self.set_var(saved_window, selected);
        self.set_var(saved_buffer, self.buffer_cell());
        Ok(slots)
    }
    /// Validate and default `format-mode-line` arguments into
    /// `(format, face, window, buffer)`.
    fn resolve_format_mode_line_args(&mut self, args: &[Value]) -> Result<(Value, Value, Value, Value)> {
        if args.is_empty() || args.len() > 4 {
            return Err("wrong primitive arity".into());
        }
        let arg = |i: usize| args.get(i).copied().unwrap_or(Value::NIL);
        let (format, face, window, buffer) = (arg(0), arg(1), arg(2), arg(3));
        self.ensure_windows()?;
        let window = if window == Value::NIL { self.selected_window_value()? } else { window };
        if !matches!(self.object_if(window), Some(Object::Window(_))) {
            let predicate = self.intern("windowp");
            return Err(self.signal_error("wrong-type-argument", &[predicate, window], "Wrong type argument: windowp".into()));
        }
        // GNU's `w->contents': an internal window's first child.
        let buffer = if buffer != Value::NIL { buffer } else {
            let w = self.window(window)?;
            w.children.first().copied().unwrap_or(w.buffer)
        };
        if !matches!(self.object_if(buffer), Some(Object::Buffer(_) | Object::ByteBuffer(_))) {
            let predicate = self.intern("bufferp");
            return Err(self.signal_error("wrong-type-argument", &[predicate, buffer], "Wrong type argument: bufferp".into()));
        }
        if !self.buffer_state(buffer)?.live {
            return Err("Attempt to format a mode line for a dead buffer".into());
        }
        Ok((format, face, window, buffer))
    }
    /// GNU `Fformat_mode_line` (`src/xdisp.c:29058`): FORMAT expanded as
    /// WINDOW's band (the selected window by default) for BUFFER (WINDOW's
    /// by default), with WINDOW selected and BUFFER current meanwhile, by
    /// the engine that builds the band. FACE nil gives the characters only
    /// the faces their `:propertize' gives; t, the window's mode-line face;
    /// another face, that face where they have none and appended where they
    /// have one; an integer, no properties. Batch formats nothing.
    pub(crate) fn format_mode_line(&mut self, args: &[Value]) -> Result<Value> {
        let (format, face, window, buffer) = self.resolve_format_mode_line_args(args)?;
        let noninteractive = self.slot("noninteractive");
        let target = if face.integer_value().is_some() || matches!(self.object_if(face), Some(Object::Bignum(_))) {
            mode_line::Target::NoProp
        } else {
            mode_line::Target::String
        };
        if format == Value::NIL || self.variable_value(noninteractive)? != Value::NIL {
            return Ok(self.allocate_object(Object::String(Box::new(data::LispString::from_bytes(vec![], false)))));
        }
        let face = if target == mode_line::Target::NoProp || face == Value::NIL || face == self.intern("default") {
            Value::NIL
        } else if face == Value::TRUE {
            let selected = window == self.selected_window_value()?;
            self.intern(if selected { "mode-line-active" } else { "mode-line-inactive" })
        } else {
            face
        };
        let [root, buffer_slot, face_slot, saved_window, saved_buffer] =
            self.format_mode_line_roots(window, buffer, face)?;
        let format = self.mode_line_form(format);
        self.display_state.formatting_band += 1;
        let outcome = (|| {
            let [_, below] = self.window_dividers(window)?;
            let height = self.window(window)?.height.saturating_sub(self.window_state.line + below);
            // Fselect_window (WINDOW, t): its point becomes its buffer's.
            self.select_window_value(window, false)?;
            self.set_buffer_cell(buffer);
            let state = self.mode_line_state(root, buffer_slot, height)?;
            self.mode_line_expand(&format, &state, target)
        })();
        self.display_state.formatting_band -= 1;
        // unwind_format_mode_line: the old selection, if it lives, then the old current buffer.
        let old = self.var(saved_window);
        if self.window(old).is_ok_and(|w| w.live()) { self.select_window_value(old, false)?; }
        if self.buffer_state(self.var(saved_buffer)).is_ok_and(|b| b.live) {
            self.set_buffer_cell(self.var(saved_buffer));
        }
        let face = self.var(face_slot);
        for slot in [root, buffer_slot, face_slot, saved_window, saved_buffer] { self.set_var(slot, Value::UNBOUND); }
        let band = outcome?;
        self.mode_line_string(&band, face)
    }
    /// The colour of the 1 px rule under WINDOW's header line
    /// (`WindowSnapshot::header_line_rule`), where it shows one (`header_line`)
    /// stacked under its pane header: `romacs-pane-header-rule`'s
    /// foreground in TABLE, else `romacs-pane-border`'s, else the default's.
    pub(super) fn header_line_rule(&mut self, window: Value, table: &TableRef, header_line: bool) -> Result<Option<[u8; 3]>> {
        if !header_line || self.window_tab_line_height(window)? == 0 { return Ok(None); }
        let ft = self.face_table(table);
        let face = ["romacs-pane-header-rule", "romacs-pane-border"].iter().find_map(|n| self.band_face(ft, n, "default")).unwrap_or(FaceHandle(0));
        Ok(Some(ft.face(face).foreground))
    }
    /// BANDS as the window paints them (`band_slice'), each band's text
    /// with the stretches its `(space ...)' displays make, resolved with
    /// the window ROOT holds.
    pub(super) fn band_slices(&mut self, root: usize, table: &TableRef, bands: Bands, mode_face: &str, header_face: &str) -> Result<(Option<TextSlice>, Option<TextSlice>, BandStretches)> {
        let slice = |vm: &mut Vm, band: Option<mode_line::Band>, base: &str| -> Result<(Option<TextSlice>, Vec<Stretch>)> {
            let Some(band) = band else { return Ok((None, vec![])) };
            let spaces = vm.band_spaces(root, &band)?;
            let (text, stretches) = band_slice(vm, vm.face_table(table), band, base, &spaces);
            Ok((Some(text), stretches))
        };
        let (mode_line, mode) = slice(self, bands.mode_line, mode_face)?;
        let (header_line, header) = slice(self, bands.header_line, header_face)?;
        Ok((mode_line, header_line, BandStretches { header_line: header, mode_line: mode }))
    }
    /// The runs of BAND a `display' property shows as a stretch, each run
    /// of pieces sharing one value once (a display replaces all the text it
    /// covers), its width as GNU's display of the band of the window ROOT
    /// holds computes it (`Leaf::band_stretch'). Another display shows the
    /// text.
    fn band_spaces(&mut self, root: usize, band: &mode_line::Band) -> Result<Vec<(std::ops::Range<usize>, StretchWidth)>> {
        let mut props: Vec<&(std::ops::Range<usize>, mode_line::Projected)> = band.props.iter()
            .filter(|(_, projected)| projected.iter().any(|(name, _)| *name == "display")).collect();
        if props.is_empty() { return Ok(vec![]); }
        props.sort_by_key(|(range, _)| range.start);
        // A run is the adjacent pieces whose value is one object: a string's
        // own property is the object it carries (split at every face or
        // help boundary), a `:propertize''s the datum all its pieces share.
        let identity = |vm: &mut Vm, form: &std::sync::Arc<Form>| -> Result<std::result::Result<Value, *const Form>> {
            Ok(match &**form { Form::Object(object) => Ok(object.value(vm)?), _ => Err(std::sync::Arc::as_ptr(form)) })
        };
        let mut runs: Vec<(std::ops::Range<usize>, &std::sync::Arc<Form>, std::result::Result<Value, *const Form>)> = vec![];
        for (range, projected) in props {
            let Some((_, form)) = projected.iter().find(|(name, _)| *name == "display") else { continue };
            let id = identity(self, form)?;
            match runs.last_mut() {
                // One rendering of one string: never across another element's.
                Some((last, _, last_id)) if last.end == range.start && *last_id == id
                    && band.element_starts.binary_search(&range.start).is_err() => last.end = range.end,
                _ => runs.push((range.clone(), form, id)),
            }
        }
        // Every run's value, in one list rooted while the window's display
        // resolves them all with its geometry read once.
        let slot = self.slot("#:vm2-band-spaces");
        self.set_var(slot, Value::NIL);
        for (_, form, _) in runs.iter().rev() {
            let value = self.ml_prop_value(form)?;
            let cell = self.list_value(&[value]);
            let cell_at = self.writable_cons(cell)?;
            self.conses.set_cdr(cell_at, self.var(slot));
            self.set_var(slot, cell);
        }
        let (window, specs) = (self.var(root), self.var(slot));
        let widths = crate::prim::band_stretches(self, window, specs).unwrap_or_default();
        self.set_var(slot, Value::UNBOUND);
        Ok(runs.into_iter().zip(widths).filter_map(|((range, _, _), width)| Some((range, width?))).collect())
    }
    pub(super) fn mode_line_string(&mut self, band: &mode_line::Band, face: Value) -> Result<Value> {
        let text = &band.text;
        let mut string = data::LispString::from_bytes(text.as_bytes().to_vec(), !text.is_ascii());
        let mut bounds: Vec<usize> = band.runs.iter().flat_map(|(r, _)| [r.start, r.end]).chain([0, text.len()]).collect();
        bounds.sort_unstable();
        bounds.dedup();
        let mut runs: Vec<&(std::ops::Range<usize>, String)> = band.runs.iter().collect();
        runs.sort_by_key(|(r, _)| r.start);
        for span in bounds.windows(2) {
            let range = span[0]..span[1];
            let k = runs.partition_point(|(r, _)| r.start <= span[0]);
            let own = (k > 0 && runs[k - 1].0.contains(&span[0])).then(|| self.intern(&runs[k - 1].1));
            let added = match own {
                Some(own) if face != Value::NIL => Some(self.list_value(&[own, face])),
                Some(own) => Some(own),
                None => (face != Value::NIL).then_some(face),
            };
            if let Some(face) = added { string.properties.put_value(text.len(), range, Key::FACE, face, false, &mut self.store_pool); }
        }
        let string = self.allocate_object(Object::String(Box::new(string)));
        if band.props.is_empty() { return Ok(string); }
        // The projected properties (VM2-G1B). A value may be made by Lisp
        // that collects, so the string is rooted while each is put.
        let slot = self.slot("#:vm2-mode-line-string");
        self.set_var(slot, string);
        let outcome = (|| {
            // A value shared by several pieces (one `:propertize') is made
            // once, so every piece carries the same object, as GNU's do.
            let mut made: std::collections::HashMap<(*const Form, &'static str), Value> = std::collections::HashMap::new();
            for (range, projected) in &band.props {
                for (name, form) in projected.iter() {
                    let property = self.intern_property_key(name);
                    let key = (std::sync::Arc::as_ptr(form), *name);
                    let value = match made.get(&key) {
                        Some(&value) => value,
                        None => { let value = self.ml_prop_value(form)?; made.insert(key, value); value }
                    };
                    self.put_mode_line_prop(self.var(slot), range.start..range.end, property, value)?;
                }
            }
            Ok(())
        })();
        let string = self.var(slot);
        self.set_var(slot, Value::UNBOUND);
        outcome.map(|()| string)
    }
    fn put_mode_line_prop(&mut self, slot_val: Value, range: std::ops::Range<usize>, property: Key, value: Value) -> Result<()> {
        let (sv, uninterned) = (self.intern_store_val(value), self.is_uninterned_key(property));
        let Object::String(s) = self.object_mut(slot_val)? else { return Err("mode-line string required".into()) };
        s.properties.put_pairs(s.bytes().len(), range, &[(crate::store_val::store_key(property), sv, romacs_store::Typed::None)], uninterned);
        Ok(())
    }
    /// A projected property's value from its form: the object a string
    /// carried, or a `:propertize' plist's datum.
    /// FORM, a projected property's value, as the data it spells, built
    /// without running Lisp: what `(quote FORM)' gives (`Vm::literal'), so a
    /// click's primitive can build a pane header's string
    /// (`romacs--pane-header-string-at').
    pub(super) fn ml_prop_value(&mut self, form: &Form) -> Result<Value> {
        match form {
            Form::Object(object) => object.value(self),
            Form::Sym(name) => Ok(self.intern(name)),
            Form::Int(n) => Value::integer(*n),
            Form::String(text) => Ok(self.make_lisp_string(text.clone().into_bytes(), !text.is_ascii())),
            datum => self.literal(datum),
        }
    }
    /// The window and buffer facts `decode_mode_spec` reads, after scrolling.
    pub(super) fn mode_line_state(&mut self, root: usize, buffer_slot: usize, text_height: u32) -> Result<mode_line::SpecState> {
        let (window, buffer) = (self.var(root), self.var(buffer_slot));
        self.mode_line_state_values(window, buffer, text_height)
    }
    pub(super) fn mode_line_state_values(&mut self, window: Value, buffer: Value, text_height: u32) -> Result<mode_line::SpecState> {
        self.mirror_shown(buffer)?;
        // `buffer-name', not a search of every symbol for its registry slot.
        let buffer_name = self.buffer_state(buffer)?.name.clone().unwrap_or_default();
        let start = self.marker_position_value(self.window(window)?.start)?.integer_value().unwrap_or(1) as usize;
        // A buffer the window does not show (`format-mode-line' BUFFER)
        // stands at its own point.
        let point = if self.window(window)?.buffer == buffer {
            self.window_point_value(window)?.as_integer()? as usize
        } else {
            self.buffer_point_position(buffer)? as usize
        };
        let rule = self.width_rule()?;
        let (_, displayed) = self.window_rows(text_height);
        let frame_width = self.top_geometry(self.top_frame(self.window(window)?.frame))?.width;
        let frame_cols = (frame_width / self.window_state.column.max(1)).max(1) as usize;
        // keyboard.el's Frecursive_edit keeps it.
        let command_loop_level = self.names.get("romacs--command-loop-level")
            .and_then(|&slot| self.var(slot).integer_value())
            .map_or(0, |level| level.max(0) as usize);
        let Ok(b) = self.shown_text(buffer) else {
            return Err("Unicode display buffer required".into());
        };
        let accessible = b.accessible();
        let (begv_byte, zv_byte) = (accessible.start.0, accessible.end.0);
        let char_at = |byte: usize| b.char_of_byte(ByteOffset(byte)).map(|c| c.0 + 1);
        // Another buffer than the window's (format-mode-line's BUFFER) may be shorter.
        let byte_at = |pos: usize| b.byte_of_char(crate::coordinates::CharOffset(pos.clamp(1, b.len_chars() + 1) - 1)).map(|o| o.0.clamp(begv_byte, zv_byte));
        let (start_byte, point_byte) = (byte_at(start)?, byte_at(point)?);
        // Window end: after the last displayed row, as GNU's window_end_pos.
        let found = crate::text::Newlines::newlines_after(b.body(), start_byte, zv_byte, displayed);
        let end_byte = match found.last { Some(last) if found.count == displayed => last + 1, _ if displayed == 0 => start_byte, _ => zv_byte };
        let line_start = crate::window::line_start(b, begv_byte, point_byte);
        // GNU current_column, by the width rule (width_rule.rs).
        let column = b.column_range(line_start..point_byte, &rule, None)?.unwrap_or(0);
        Ok(mode_line::SpecState {
            buffer_name,
            start: char_at(start_byte)?,
            end: char_at(end_byte)?,
            begv: char_at(begv_byte)?,
            zv: char_at(zv_byte)?,
            z: b.len_chars() + 1,
            line: b.line_of_byte(ByteOffset(point_byte))? - b.line_of_byte(accessible.start)? + 1,
            column,
            modified: b.state.modified(),
            frame_cols,
            command_loop_level,
            clip: None,
        })
    }
    /// GNU's `CURRENT_MODE_LINE_ACTIVE_FACE_ID`: the selected window
    /// (`real_selected_window`) draws `mode-line-active`, others `mode-line-inactive` while
    /// `mode-line-in-non-selected-windows` is non-nil (its C default). Without
    /// faces.el's definitions a missing face falls back to `mode-line`.
    pub(super) fn mode_line_face_name(&mut self, window: Value) -> Result<String> {
        let selected = window == self.real_selected_window()?;
        let slot = self.slot("mode-line-in-non-selected-windows");
        let distinguish = self.variable_value(slot)? != Value::NIL;
        let wanted = if selected || !distinguish { "mode-line-active" } else { "mode-line-inactive" };
        let table = self.display_faces()?;
        let defined = self.named(self.face_table(&table), wanted).is_some();
        Ok(if defined { wanted } else { "mode-line" }.to_owned())
    }
    /// `CURRENT_HEADER_LINE_ACTIVE_FACE_ID` (dispextern.h): for a header line
    /// stacked under a pane header, `romacs-pane-header-sub` or
    /// `-inactive` where defined; else `header-line-active` or `-inactive`
    /// as the mode line chooses, else the `header-line` they inherit, else
    /// the mode line's face.
    pub(super) fn header_line_face_name(&mut self, window: Value) -> Result<String> {
        let selected = window == self.real_selected_window()?;
        let slot = self.slot("mode-line-in-non-selected-windows");
        let distinguish = self.variable_value(slot)? != Value::NIL;
        let active = selected || !distinguish;
        let stacked = self.window_header_placement(window)? == crate::window::HeaderPlacement::StackBelow
            && self.window_tab_line_height(window)? > 0;
        let table = self.display_faces()?;
        let ft = self.face_table(&table);
        if stacked {
            let sub = if active { "romacs-pane-header-sub" } else { "romacs-pane-header-sub-inactive" };
            if self.named(ft, sub).is_some() { return Ok(sub.to_owned()); }
        }
        let wanted = if active { "header-line-active" } else { "header-line-inactive" };
        if self.named(ft, wanted).is_some() { return Ok(wanted.to_owned()); }
        if self.named(ft, "header-line").is_some() { return Ok("header-line".to_owned()); }
        self.mode_line_face_name(window)
    }
}

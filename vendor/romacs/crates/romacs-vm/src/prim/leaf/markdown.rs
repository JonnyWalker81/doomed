//! Markdown in buffers: a region parsed as one document, or a buffer by the
//! blocks its index (`crate::markdown::Index`) says hold a region; the runs
//! written as `face` properties, blocks, links and code returned as Lisp
//! values. Positions here are the buffer's; the module's are byte offsets
//! into the region's text.
#[path = "markdown_links.rs"]
mod markdown_links;

use markdown_links::{clipped_ranges, min_opt};
use super::{Fault, Leaf};
use crate::buffer::PropertyEdit;
use crate::data;
use crate::markdown::{self, BlockKind, Kind};
use crate::Value;
use std::collections::HashMap;

pub(super) type R<T> = std::result::Result<T, Fault>;

/// A run of text, from one byte to another, and the kinds over it.
type KindRun<'a> = (usize, usize, &'a [Kind]);

impl Leaf<'_> {
    /// The current buffer's text from character position BEG to END.
    pub(super) fn markdown_text(&mut self, beg: i64, end: i64) -> R<String> {
        let buffer = self.current_buffer()?;
        let char_offset = |p: i64| usize::try_from(p - 1).map(crate::coordinates::CharOffset).map_err(|_| Fault::Error("position out of range".into()));
        match self.vm.object_if(buffer) {
            Some(data::Object::Buffer(text)) => {
                let a = text.byte_of_char(char_offset(beg)?).map_err(Fault::Error)?;
                let b = text.byte_of_char(char_offset(end)?).map_err(Fault::Error)?;
                // A placeholder reads as a letter of its width, never as the
                // character it borrows (a space or a symbol to the parser).
                Ok(text.slice_standing_in(a..b, &crate::text::LETTER_STAND_INS).map_err(Fault::Error)?.into_owned())
            }
            _ => Err(Fault::Error("romacs-markdown: not a multibyte buffer".into())),
        }
    }

    /// Fontify BEG..END of the current buffer, one Markdown document: its
    /// `face` properties become its runs' faces, each kind's from FACES (an
    /// alist of kind symbols to faces; a kind absent or nil gets none).
    /// With FROM, the text before it is unchanged since the last call, and
    /// only the blocks from the one before FROM's are written again. When
    /// HIDE_LINKS is non-nil, also sync `invisible' `romacs-markdown-link'
    /// on parser-owned labelled link syntax. The writes record no undo and
    /// run no hooks: the caller binds them off (`with-silent-modifications`),
    /// else this signals. Returns (START CHANGED . CODES).
    pub(crate) fn markdown_fontify(&mut self, beg: Value, end: Value, faces: Value, from: Value, hide_links: Value) -> R<Value> {
        let (beg, end) = self.validate_region(beg, end)?;
        let buffer = self.markdown_silent_buffer()?;
        let text = self.markdown_text(beg, end)?;
        let parsed = markdown::spans(&text);
        let kept = match from.integer_value() {
            Some(position) if position > beg => Some(byte_of_char(&text, usize::try_from(position.min(end) - beg).unwrap_or(0))),
            _ => None,
        };
        let restart = if parsed.body_start.is_none() { 0 } else { markdown::restart(&text, &parsed.tops, kept.unwrap_or(0)) };
        let write = Write { range: restart..text.len(), kept, mark_links: hide_links != Value::NIL };
        let Written { start, changed, codes } = self.markdown_write_runs(&text, &parsed, write, beg, faces, buffer)?;
        let tail = self.cons(changed, codes);
        Ok(self.cons(start, tail))
    }

    /// Fontify the blocks of the current buffer, a Markdown document, that
    /// hold BEG..END, as `markdown_fontify` does a region: the buffer's
    /// block index (`crate::markdown::Index`) says which, and resyncs what
    /// changed since; the text it found changed outside those blocks loses
    /// its `fontified`, so redisplay asks for it again. Returns (START END
    /// . CODES): from where the faces may have changed (BEG when none before
    /// it did, as JIT Lock redraws what lies before BEG only when START is
    /// earlier) to the end of the blocks written, and their code blocks.
    pub(crate) fn markdown_fontify_buffer(&mut self, beg: Value, end: Value, faces: Value) -> R<Value> {
        let (beg, end) = self.validate_region(beg, end)?;
        let buffer = self.markdown_silent_buffer()?;
        let shape = self.buffer_shape()?;
        let to_offset = |p: i64| usize::try_from(p - 1).unwrap_or(0);
        let (blocks, text, parsed) = self.markdown_synced(buffer, |index, read| {
            let blocks = index.blocks(to_offset(beg), to_offset(end));
            let text = read(blocks.clone());
            let parsed = markdown::spans_with(&text, blocks.start == 0, &|label| index.defines(label));
            let written = blocks.start.max(to_offset(shape.begv))..blocks.end.min(to_offset(shape.zv));
            ((blocks, text, parsed), written)
        })?;
        let lo = i64::try_from(blocks.start).map_err(|_| Fault::Error("position out of range".into()))? + 1;
        let hi = lo + i64::try_from(text.chars().count()).map_err(|_| Fault::Error("position out of range".into()))?;
        // Narrowed, only the accessible text is written.
        let write_from = byte_of_char(&text, usize::try_from((shape.begv - lo).max(0)).unwrap_or(0));
        let write_to = byte_of_char(&text, usize::try_from((shape.zv.min(hi) - lo).max(0)).unwrap_or(0));
        let write = Write { range: write_from..write_to.max(write_from), kept: None, mark_links: true };
        let recoloured = recoloured_before(&parsed, &write, byte_of_char(&text, usize::try_from(beg - lo).unwrap_or(0)));
        let Written { start, changed, codes } = self.markdown_write_runs(&text, &parsed, write, lo, faces, buffer)?;
        let start = bounds_start(beg, start, changed, recoloured)?;
        let end_value = Value::integer(hi.min(shape.zv)).map_err(Fault::Error)?;
        let tail = self.cons(end_value, codes);
        Ok(self.cons(start, tail))
    }

    /// Sync the block index, then invalidate the damaged text except what F
    /// is already fontifying. A navigation query can discover damage too.
    fn markdown_synced<T>(&mut self, buffer: Value, f: impl FnOnce(&markdown::Index, &dyn Fn(std::ops::Range<usize>) -> String)
        -> (T, std::ops::Range<usize>)) -> R<T> {
        let Some(data::Object::Buffer(body)) = self.vm.object_if(buffer) else {
            return Err(Fault::Error("romacs-markdown: not a multibyte buffer".into()));
        };
        let read = |r: std::ops::Range<usize>| -> String {
            let a = body.byte_of_char(crate::coordinates::CharOffset(r.start));
            let b = body.byte_of_char(crate::coordinates::CharOffset(r.end));
            match (a, b) {
                (Ok(a), Ok(b)) => body.slice_standing_in(a..b, &crate::text::LETTER_STAND_INS).map(std::borrow::Cow::into_owned).unwrap_or_default(),
                _ => String::new(),
            }
        };
        let mut index = body.markdown.borrow_mut();
        let was_built = index.built();
        let changed = index.sync(body.len_chars(), &mut |r| read(r)).filter(|_| was_built);
        let (result, written) = f(&index, &read);
        drop(index);
        if let Some(d) = changed {
            self.markdown_unfontify(buffer, d.start..d.end.min(written.start))?;
            self.markdown_unfontify(buffer, d.start.max(written.end)..d.end)?;
        }
        Ok(result)
    }

    /// Drop JIT Lock's derived mark, including outside a narrowed view.
    /// This is cache invalidation; it runs no edit hooks and records no undo.
    fn markdown_unfontify(&mut self, buffer: Value, range: std::ops::Range<usize>) -> R<()> {
        if range.is_empty() { return Ok(()); }
        let Some(key) = self.vm.property_key("fontified") else { return Ok(()) };
        let data::Object::Buffer(body) = self.object_mut(buffer)? else { unreachable!() };
        let begin = body.byte_of_char(crate::coordinates::CharOffset(range.start)).map_err(Fault::Error)?;
        let end = body.byte_of_char(crate::coordinates::CharOffset(range.end)).map_err(Fault::Error)?;
        if body.prop_remove(begin.0..end.0, &[crate::store_val::store_key(key)]) {
            // All windows sharing this text must reconsider its cached rows.
            body.state.record_change(false);
            body.state.modification.keep_unmodified();
            self.vm.display_state.version += 1;
        }
        Ok(())
    }

    /// The top-level block of the current buffer, a Markdown document,
    /// holding POS, as (START . END).
    pub(crate) fn markdown_block_at(&mut self, pos: Value) -> R<Value> {
        let pos = pos.integer_value().ok_or_else(|| Fault::Wrong("integer-or-marker-p", pos))?;
        let buffer = self.current_buffer()?;
        let offset = usize::try_from(pos - 1).unwrap_or(0);
        let blocks = self.markdown_synced(buffer, |index, _| (index.blocks(offset, offset), 0..0))?;
        let (a, b) = (at(1, blocks.start)?, at(1, blocks.end)?);
        Ok(self.cons(a, b))
    }

    /// The links of BEG..END of the current buffer, a Markdown document,
    /// references to labels it defines anywhere included: each (START END .
    /// DESTINATION), DESTINATION empty for a reference defined outside
    /// BEG..END.
    pub(crate) fn markdown_links(&mut self, beg: Value, end: Value) -> R<Value> {
        let (beg, end) = self.validate_region(beg, end)?;
        let buffer = self.current_buffer()?;
        let range = usize::try_from(beg - 1).unwrap_or(0)..usize::try_from(end - 1).unwrap_or(0);
        let (text, parsed, start) = self.markdown_synced(buffer, |index, read| {
            let start = range.start.max(index.body_start()).min(range.end);
            let text = read(start..range.end);
            let parsed = markdown::spans_with(&text, false, &|label| index.defines(label));
            ((text, parsed, start), 0..0)
        })?;
        let base = i64::try_from(start + 1).map_err(|_| Fault::Error("position out of range".into()))?;
        let positions = Positions::new(&text, parsed.links.iter().flat_map(|(r, _)| [r.start, r.end]).collect(), base);
        let mut list = Value::NIL;
        for (range, dest) in parsed.links.iter().rev() {
            let dest = self.make_string(dest.clone().into_bytes(), true);
            let tail = self.cons(positions.at(range.end)?, dest);
            let entry = self.cons(positions.at(range.start)?, tail);
            list = self.cons(entry, list);
        }
        Ok(list)
    }

    /// SOURCE, a pipe table, with its columns aligned, characters as wide
    /// as `string-width` counts them; nil when SOURCE holds no table.
    pub(crate) fn markdown_table_align(&mut self, source: Value) -> R<Value> {
        let view = self.string_view(source).map_err(|_| Fault::Wrong("stringp", source))?;
        let text: String = view.chars().filter_map(char::from_u32).collect();
        let rule = self.vm.width_rule().map_err(Fault::Error)?;
        Ok(match markdown::align(&text, &|c| rule.width(u32::from(c))) {
            Some(aligned) => self.make_string(aligned.into_bytes(), true),
            None => Value::NIL,
        })
    }

    /// The current buffer, once faces may be written to it silently: its
    /// modification hooks inhibited and its undo off, else an error.
    pub(super) fn markdown_silent_buffer(&mut self) -> R<Value> {
        let buffer = self.current_buffer()?;
        let inhibit = self.intern("inhibit-modification-hooks");
        if self.variable_value(inhibit)?.is_none_or(|v| v == Value::NIL) || self.vm.keeps_undo(buffer)? {
            return Err(Fault::Error("romacs-markdown writes faces silently: call it inside `with-silent-modifications'".into()));
        }
        Ok(buffer)
    }

    /// Write PARSED's faces, TEXT beginning at position BASE, over WRITE's
    /// bytes, where the `face` there differs, but in the part of a fence's
    /// body that is as it was (`markdown_grown`).
    fn markdown_write_runs(&mut self, text: &str, parsed: &markdown::Parsed, write: Write, base: i64, faces: Value, buffer: Value) -> R<Written> {
        let Write { range: write, kept, mark_links } = write;
        let runs = markdown::runs(&parsed.spans);
        let runs: Vec<KindRun<'_>> = runs
            .iter()
            .filter(|r| r.end > write.start && r.start < write.end)
            .map(|r| (r.start.max(write.start), r.end.min(write.end), r.kinds.as_slice()))
            .collect();
        // A code block's text as far as it is written (narrowing may cut it).
        let codes: Vec<markdown::Code> = parsed
            .codes
            .iter()
            .filter(|c| c.body.end > write.start && c.body.start < write.end)
            .map(|c| markdown::Code { body: c.body.start.max(write.start)..c.body.end.min(write.end), ..c.clone() })
            .collect();
        let link_hide = if mark_links { clipped_ranges(&parsed.link_hide, &write) } else { Vec::new() };
        let mut offsets: Vec<usize> = vec![write.start, write.end];
        offsets.extend(runs.iter().flat_map(|r| [r.0, r.1]));
        offsets.extend(codes.iter().flat_map(|c| [c.body.start, c.body.end]));
        offsets.extend(link_hide.iter().flat_map(|r| [r.start, r.end]));
        // The line the text changed from, and whether within it.
        let line = kept.map(|from| {
            let line = text[..from].rfind('\n').map_or(0, |newline| newline + 1);
            (line, from > line)
        });
        offsets.extend(line.map(|(line, _)| line));
        let positions = Positions::new(text, offsets, base);
        let table = self.markdown_face_table(faces);
        let start = positions.at(write.start)?;
        let code_block = table[Kind::CodeBlock.index()];
        let mut grown = Vec::with_capacity(codes.len());
        for code in &codes {
            grown.push(match line {
                Some(line) => self.markdown_grown(code, line, &runs, &positions, code_block, buffer)?,
                None => None,
            });
        }
        // What stays as it is, ascending and disjoint, as code bodies are.
        let held: Vec<std::ops::Range<usize>> = codes.iter().zip(&grown)
            .filter_map(|(code, grown)| grown.map(|at| code.body.start..at)).collect();
        let face_changed = self.markdown_put_runs(&runs, write.clone(), &held, &table, &positions, buffer)?;
        let link_changed = if mark_links {
            self.markdown_put_link_invisibility(&link_hide, write, &positions, buffer)?
        } else {
            None
        };
        let changed = min_opt(face_changed, link_changed).map_or(Ok(Value::NIL), Value::integer).map_err(Fault::Error)?;
        Ok(Written { start, changed, codes: self.markdown_code_list(&codes, &grown, &positions)? })
    }

    /// Give WRITE but for HELD RUNS' faces, from TABLE, and none between
    /// them, writing only what has another. Returns the first position that
    /// had, code under its language's colours not counted.
    fn markdown_put_runs(&mut self, runs: &[KindRun<'_>], write: std::ops::Range<usize>, held: &[std::ops::Range<usize>], table: &[Value], positions: &Positions, buffer: Value) -> R<Option<i64>> {
        let code_block = table[Kind::CodeBlock.index()];
        let mut values: HashMap<Vec<Kind>, Value> = HashMap::new();
        let mut first = None;
        for (range, kinds) in covering(runs, write) {
            let mut wanted = match values.get(kinds) {
                Some(&value) => value,
                None => self.markdown_face_value(table, kinds),
            };
            for part in outside(held, range) {
                let (start, end) = (positions.number(part.start)?, positions.number(part.end)?);
                // One write over all that differs: a body under its colours
                // is many stretches of one value.
                if let Some(Unlike { span, counted }) = self.markdown_unlike(&mut wanted, start..end, code_block, buffer)? {
                    first = first.or(counted);
                    self.markdown_write_face(wanted, span, buffer)?;
                }
            }
            values.insert(kinds.to_vec(), wanted);
        }
        Ok(first)
    }

    /// What of SPAN, positions in BUFFER, has a `face` other than WANTED
    /// (nil: none), if any has. WANTED becomes the last value there that
    /// is it, so that what is put beside it is one run.
    fn markdown_unlike(&self, wanted: &mut Value, span: std::ops::Range<i64>, code_block: Value, buffer: Value) -> R<Option<Unlike>> {
        let Some(data::Object::Buffer(body)) = self.vm.object_if(buffer) else {
            return Err(Fault::Error("romacs-markdown: not a multibyte buffer".into()));
        };
        let Some(key) = self.vm.property_key("face") else { return Ok(None) };
        let sk = crate::store_val::store_key(key);
        let bytes = self.vm.byte_position(buffer, span.start)?..self.vm.byte_position(buffer, span.end)?;
        let (mut unlike, mut counted) = (None, None);
        let mut at = bytes.start.0;
        while at < bytes.end.0 {
            let next = body.store().props().single_prop_change(romacs_store::Dir::Forward, at, bytes.end.0, sk).0;
            let had = body.store().props_ref_at(at).and_then(|(s, _)| s.get(sk)).map(|p| self.vm.store_pool.resolve(&p.value));
            let run = crate::coordinates::ByteOffset(at)..crate::coordinates::ByteOffset(next);
            let same = match had {
                Some(value) => *wanted != Value::NIL && self.markdown_same_face(value, *wanted),
                None => *wanted == Value::NIL,
            };
            if same {
                *wanted = had.unwrap_or(Value::NIL);
                at = next;
                continue;
            }
            if counted.is_none() && !(*wanted == code_block && had.is_some_and(|had| self.markdown_coloured(had, code_block))) {
                counted = Some(run.start);
            }
            let from = unlike.map_or(run.start, |(from, _)| from);
            unlike = Some((from, run.end));
            at = next;
        }
        let Some((from, to)) = unlike else { return Ok(None) };
        let position = |at| self.vm.char_position(buffer, at);
        Ok(Some(Unlike { span: position(from)?..position(to)?, counted: counted.map(position).transpose()? }))
    }

    /// Whether `face' values A and B are the same faces in the same order.
    fn markdown_same_face(&self, mut a: Value, mut b: Value) -> bool {
        while a != b {
            match (self.pair(a), self.pair(b)) {
                (Some((x, rest_a)), Some((y, rest_b))) if x == y => (a, b) = (rest_a, rest_b),
                _ => return false,
            }
        }
        true
    }

    /// Whether FACE is colours in front of CODE-BLOCK.
    fn markdown_coloured(&self, mut face: Value, code_block: Value) -> bool {
        while let Some((head, rest)) = self.pair(face) {
            face = if rest == Value::NIL { head } else { rest };
        }
        face == code_block
    }

    /// Make the `face` of SPAN VALUE (nil: none).
    fn markdown_write_face(&mut self, value: Value, span: std::ops::Range<i64>, buffer: Value) -> R<()> {
        let face = self.intern("face");
        let edit = if value == Value::NIL { PropertyEdit::Remove(vec![face]) } else { PropertyEdit::Put(face, value) };
        let (start, end) = (Value::integer(span.start).map_err(Fault::Error)?, Value::integer(span.end).map_err(Fault::Error)?);
        self.markdown_write(&edit, start, end, buffer)
    }

    /// CODES as a Lisp list, each (LANGUAGE BODY-START BODY-END GROWN-FROM).
    fn markdown_code_list(&mut self, codes: &[markdown::Code], grown: &[Option<usize>], positions: &Positions) -> R<Value> {
        let mut list = Value::NIL;
        for (code, grown) in codes.iter().zip(grown).rev() {
            let language = match &code.language {
                Some(name) => self.make_string(name.clone().into_bytes(), true),
                None => Value::NIL,
            };
            let grown = match grown {
                Some(at) => positions.at(*at)?,
                None => Value::NIL,
            };
            let entry = [language, positions.at(code.body.start)?, positions.at(code.body.end)?, grown];
            let entry = entry.iter().rev().fold(Value::NIL, |l, &v| self.cons(v, l));
            list = self.cons(entry, list);
        }
        Ok(list)
    }

    /// Where CODE's body has changed from, when its text before LINE (a
    /// line's start, and whether text before its end changed) has not since
    /// it was last written: LINE, or its end when it ended before. None when all of it is to be written: a block
    /// no fence opens, one that began at LINE or after, one with any face
    /// but CODE-BLOCK's own (a container's marks), or a part not faced so
    /// yet, with whatever its language's colours put in front.
    fn markdown_grown(&mut self, code: &markdown::Code, (line, changed): (usize, bool), runs: &[KindRun<'_>], positions: &Positions, code_block: Value, buffer: Value) -> R<Option<usize>> {
        let grown = line.min(code.body.end);
        // A closer that began on the line that grew took the end of what was
        // the body: its colours are not those of the body left.
        let shrank = changed && code.body.end == line;
        if !code.fenced || shrank || grown <= code.body.start || code_block == Value::NIL {
            return Ok(None);
        }
        let mut covered = code.body.start;
        for &(start, end, kinds) in runs.iter().filter(|r| r.1 > code.body.start && r.0 < grown) {
            if start > covered || kinds != [Kind::CodeBlock] {
                return Ok(None);
            }
            covered = end;
        }
        if covered < grown {
            return Ok(None);
        }
        let face = self.intern("face");
        let first = positions.at(code.body.start)?.integer_value().unwrap_or(0);
        let last = positions.at(grown)?.integer_value().unwrap_or(0) - 1;
        for position in [first, last] {
            let value = self.text_property_at(buffer, position, face)?;
            if !self.markdown_coloured(value, code_block) {
                return Ok(None);
            }
        }
        Ok(Some(grown))
    }

    /// One property write that must run no Lisp: the caller inhibited it.
    pub(super) fn markdown_write(&mut self, edit: &PropertyEdit, start: Value, end: Value, buffer: Value) -> R<()> {
        match self.property_begin(edit, start, end, buffer)? {
            super::text_properties::PropertyBegin::Done(_) => Ok(()),
            super::text_properties::PropertyBegin::Hooks { .. } => {
                Err(Fault::Error("romacs-markdown--fontify: a face write would run hooks".into()))
            }
        }
    }

    /// Each kind's face, by [`Kind::index`], from FACES, an alist.
    fn markdown_face_table(&mut self, faces: Value) -> Vec<Value> {
        let names: Vec<Value> = Kind::ALL.iter().map(|k| self.intern(k.name())).collect();
        let mut table = vec![Value::NIL; Kind::ALL.len()];
        let mut tail = faces;
        while let Some((entry, rest)) = self.pair(tail) {
            if let Some((key, face)) = self.pair(entry)
                && let Some(i) = names.iter().position(|&n| n == key)
                && table[i] == Value::NIL
            {
                table[i] = face;
            }
            tail = rest;
        }
        table
    }

    /// The `face` value for KINDS: their faces innermost first, one face
    /// alone, nil for none.
    fn markdown_face_value(&mut self, table: &[Value], kinds: &[Kind]) -> Value {
        let faces: Vec<Value> = kinds.iter().map(|k| table[k.index()]).filter(|&f| f != Value::NIL).collect();
        match faces.as_slice() {
            [] => Value::NIL,
            [face] => *face,
            _ => faces.iter().rev().fold(Value::NIL, |list, &face| self.cons(face, list)),
        }
    }

    /// SOURCE, a pipe table, as a grid at most WIDTH columns wide, its
    /// kinds' faces from FACES as `markdown_fontify` takes them, and
    /// characters as wide as `string-width` counts them; nil when SOURCE
    /// holds no table. When LITERAL is nil, labelled links render as their
    /// label alone. LABELS is a list of normalized reference labels defined
    /// outside SOURCE. Return the grid with its natural width.
    pub(crate) fn markdown_table_grid(&mut self, source: Value, width: Value, faces: Value, literal: Value, labels: Value) -> R<Value> {
        let view = self.string_view(source).map_err(|_| Fault::Wrong("stringp", source))?;
        let text: String = view.chars().filter_map(char::from_u32).collect();
        let width = width.integer_value().ok_or_else(|| Fault::Wrong("fixnump", width))?;
        let label_set = self.markdown_label_set(labels)?;
        let rule = self.vm.width_rule().map_err(Fault::Error)?;
        let columns = |c: char| rule.width(u32::from(c));
        let descriptive_links = literal == Value::NIL;
        let known = |label: &str| label_set.contains(label);
        let Some(grid) = markdown::grid(&text, usize::try_from(width).unwrap_or(0), descriptive_links, &known, &columns) else {
            return Ok(Value::NIL);
        };
        let offsets: Vec<usize> = grid.runs.iter().flat_map(|r| [r.start, r.end]).collect();
        let chars = char_offsets(&grid.text, &offsets);
        let string = self.make_string(grid.text.into_bytes(), true);
        let table = self.markdown_face_table(faces);
        let face = self.intern("face");
        let mut values: HashMap<Vec<Kind>, Value> = HashMap::new();
        for (i, run) in grid.runs.iter().enumerate() {
            let value = if let Some(&value) = values.get(&run.kinds) {
                value
            } else {
                let value = self.markdown_face_value(&table, &run.kinds);
                values.insert(run.kinds.clone(), value);
                value
            };
            if value != Value::NIL {
                let (start, end) = (at(0, chars[2 * i])?, at(0, chars[2 * i + 1])?);
                self.vm.property_edit_now(&PropertyEdit::Put(face, value), start, end, string)?;
            }
        }
        Ok(self.cons(string, at(0, grid.natural_width)?))
    }

    /// The blocks of BEG..END of the current buffer, one Markdown document:
    /// each (KIND START END . PLIST), in document order. KIND is
    /// `heading', `code', `table', `item', `quote', `rule' or `html'; PLIST
    /// has `:depth' (nesting in lists and quotes), and `:level' for a
    /// heading, `:language', `:body' (START . END) and `:lines' (list of
    /// (START . END) per line of code content) for code, `:ordered' for an
    /// item.
    pub(crate) fn markdown_blocks(&mut self, beg: Value, end: Value) -> R<Value> {
        let (beg, end) = self.validate_region(beg, end)?;
        let text = self.markdown_text(beg, end)?;
        let blocks = markdown::blocks(&text);
        let mut offsets = Vec::with_capacity(blocks.len() * 4);
        for b in &blocks {
            offsets.extend([b.range.start, b.range.end]);
            if let BlockKind::Code { body, lines, .. } = &b.kind {
                offsets.extend([body.start, body.end]);
                offsets.extend(lines.iter().flat_map(|r| [r.start, r.end]));
            }
        }
        let positions = Positions::new(&text, offsets, beg);
        let mut out = Vec::with_capacity(blocks.len());
        for block in &blocks {
            let (kind, plist) = self.markdown_block_entry(block, &positions)?;
            let tail = plist.iter().rev().fold(Value::NIL, |list, &v| self.cons(v, list));
            let tail = self.cons(positions.at(block.range.end)?, tail);
            let tail = self.cons(positions.at(block.range.start)?, tail);
            let kind = self.intern(kind);
            out.push(self.cons(kind, tail));
        }
        Ok(out.iter().rev().fold(Value::NIL, |list, &v| self.cons(v, list)))
    }

    /// The kind name and plist entries of BLOCK, using POSITIONS for offsets.
    fn markdown_block_entry(&mut self, block: &markdown::Block, positions: &Positions) -> R<(&'static str, Vec<Value>)> {
        let depth = Value::integer(i64::from(block.depth)).map_err(Fault::Error)?;
        let mut plist = vec![self.intern(":depth"), depth];
        let kind = match &block.kind {
            BlockKind::Heading(level) => {
                plist.extend([self.intern(":level"), Value::integer(i64::from(*level)).map_err(Fault::Error)?]);
                "heading"
            }
            BlockKind::Code { language, body, lines } => {
                let language = match language {
                    Some(name) => self.make_string(name.clone().into_bytes(), true),
                    None => Value::NIL,
                };
                let body = self.cons(positions.at(body.start)?, positions.at(body.end)?);
                let mut line_list = Value::NIL;
                for line in lines.iter().rev() {
                    let pair = self.cons(positions.at(line.start)?, positions.at(line.end)?);
                    line_list = self.cons(pair, line_list);
                }
                plist.extend([
                    self.intern(":language"), language,
                    self.intern(":body"), body,
                    self.intern(":lines"), line_list,
                ]);
                "code"
            }
            BlockKind::Table => "table",
            BlockKind::Item { ordered } => {
                plist.extend([self.intern(":ordered"), if *ordered { Value::TRUE } else { Value::NIL }]);
                "item"
            }
            BlockKind::Quote => "quote",
            BlockKind::Rule => "rule",
            BlockKind::Html => "html",
        };
        Ok((kind, plist))
    }
}

/// The bytes of a text `markdown_write_runs' writes, and up to where the
/// text is as it was when last written, if it says.
struct Write {
    range: std::ops::Range<usize>,
    kept: Option<usize>,
    mark_links: bool,
}

/// What `markdown_write_runs' wrote: the position it starts at, the first
/// whose face it changed, or nil, and the code blocks whose text ends
/// there, as Lisp lists (LANGUAGE BODY-START BODY-END GROWN-FROM).
struct Written {
    start: Value,
    changed: Value,
    codes: Value,
}

/// Whether Lisp colours a code body of PARSED written in WRITE from before
/// byte BEFORE: it recolours every body written whole, and may change faces
/// there that `markdown_put_runs' does not see.
fn recoloured_before(parsed: &markdown::Parsed, write: &Write, before: usize) -> bool {
    parsed.codes.iter().any(|c| c.body.start < before && c.body.end > write.range.start && c.body.start < write.range.end)
}

/// Where the faces of blocks written from START may have changed, for a
/// region asked from BEG: BEG unless a face before it changed (CHANGED, the
/// first changed, or nil) or Lisp recolours code there (RECOLOURED).
fn bounds_start(beg: i64, start: Value, changed: Value, recoloured: bool) -> R<Value> {
    let earlier = recoloured || changed.integer_value().is_some_and(|at| at < beg);
    if earlier || start.integer_value().is_none_or(|at| at >= beg) { return Ok(start); }
    Value::integer(beg).map_err(Fault::Error)
}

/// Positions from the first to the last whose face is not the one wanted,
/// and the first of them that is a change: not a fence's own face under its
/// language's colours.
struct Unlike {
    span: std::ops::Range<i64>,
    counted: Option<i64>,
}

/// RUNS, ascending inside RANGE, and the gaps between them, of no kinds.
fn covering<'a>(runs: &[KindRun<'a>], range: std::ops::Range<usize>) -> Vec<(std::ops::Range<usize>, &'a [Kind])> {
    let none: &[Kind] = &[];
    let mut parts = Vec::with_capacity(2 * runs.len() + 1);
    let mut at = range.start;
    for &(start, end, kinds) in runs {
        if start > at {
            parts.push((at..start, none));
        }
        parts.push((start..end, kinds));
        at = end;
    }
    if at < range.end {
        parts.push((at..range.end, none));
    }
    parts
}

/// The parts of RANGE outside HELD, ascending disjoint ranges.
fn outside(held: &[std::ops::Range<usize>], range: std::ops::Range<usize>) -> Vec<std::ops::Range<usize>> {
    let mut parts = Vec::new();
    let mut at = range.start;
    for hold in held.iter().filter(|h| h.end > range.start && h.start < range.end) {
        if hold.start > at {
            parts.push(at..hold.start);
        }
        at = at.max(hold.end);
    }
    if at < range.end {
        parts.push(at..range.end);
    }
    parts
}

/// Byte offsets of a text, each as the position it is at: the text begins
/// at BASE.
pub(super) struct Positions {
    offsets: Vec<usize>,
    chars: Vec<usize>,
    base: i64,
}

impl Positions {
    pub(super) fn new(text: &str, mut offsets: Vec<usize>, base: i64) -> Positions {
        offsets.sort_unstable();
        offsets.dedup();
        let chars = char_offsets(text, &offsets);
        Positions { offsets, chars, base }
    }

    pub(super) fn number(&self, offset: usize) -> R<i64> {
        self.at(offset)?.integer_value().ok_or_else(|| Fault::Error("romacs-markdown: lost offset".into()))
    }

    fn at(&self, offset: usize) -> R<Value> {
        let i = self.offsets.binary_search(&offset).map_err(|_| Fault::Error("romacs-markdown: lost offset".into()))?;
        at(self.base, self.chars[i])
    }
}

/// The position CHARS characters after BEG.
fn at(beg: i64, chars: usize) -> R<Value> {
    let chars = i64::try_from(chars).map_err(|_| Fault::Error("position out of range".into()))?;
    Value::integer(beg + chars).map_err(Fault::Error)
}

/// The byte offset of character CHARS in TEXT.
fn byte_of_char(text: &str, chars: usize) -> usize {
    text.char_indices().nth(chars).map_or(text.len(), |(i, _)| i)
}

/// The character offset of each of OFFSETS (bytes, ascending) in TEXT.
fn char_offsets(text: &str, offsets: &[usize]) -> Vec<usize> {
    if text.is_ascii() {
        return offsets.to_vec();
    }
    let (mut byte, mut chars) = (0, 0);
    offsets.iter().map(|&offset| {
        chars += text[byte..offset].chars().count();
        byte = offset;
        chars
    }).collect()
}

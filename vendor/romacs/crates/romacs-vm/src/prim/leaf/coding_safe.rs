//! coding.c's safe-coding search: which coding systems can encode a text,
//! as `select-safe-coding-system' asks before writing or hashing.
use super::*;
use crate::coordinates::CharOffset;

/// Text a primitive scans: internal bytes, their character count, and
/// whether they are multibyte.
pub(crate) struct TextSpan { pub bytes: Vec<u8>, pub chars: usize, pub multibyte: bool }

impl TextSpan {
    /// Only ASCII: what needs no encoding and has only the ascii charset.
    pub(crate) fn ascii(&self) -> bool { if self.multibyte { self.chars == self.bytes.len() } else { self.bytes.is_ascii() } }
    pub(crate) fn view(&self) -> crate::lstring::StrView<'_> {
        crate::lstring::StrView { bytes: &self.bytes, chars: self.chars, multibyte: self.multibyte }
    }
}

impl Leaf<'_> {
    /// get_translation_table (ATTRS, true) as translate_char applies it: its
    /// char-tables in order, none when translation is off. A nil own table
    /// leaves the standard value as it is; otherwise the own table (a symbol
    /// read through its `translation-table' property, or a list whose symbol
    /// elements are) comes first, then the standard one if a char-table.
    pub(crate) fn coding_encode_translation(&mut self, attrs: Value) -> std::result::Result<Vec<Value>, Fault> {
        let enabled = self.intern("enable-character-translation");
        if self.variable_value(enabled)?.unwrap_or(Value::NIL) == Value::NIL { return Ok(Vec::new()); }
        let standard = self.intern("standard-translation-table-for-encode");
        let standard = self.variable_value(standard)?.unwrap_or(Value::NIL);
        let own = self.vector_get(attrs, Value::integer(7).expect("index"))?;
        let property = self.intern("translation-table");
        let table_of = |leaf: &mut Self, v: Value| -> std::result::Result<Value, Fault> {
            if leaf.kind(v) == Kind::Symbol && v != Value::NIL { leaf.vm.symbol_property(v, property).map_err(Fault::Error) } else { Ok(v) }
        };
        let mut tables = Vec::new();
        if own == Value::NIL {
            tables.push(standard);
        } else {
            if self.pair(own).is_some() {
                for v in self.coding_items(own)? { tables.push(table_of(self, v)?); }
            } else {
                tables.push(table_of(self, own)?);
            }
            if self.kind(standard) == Kind::CharTable { tables.push(standard); }
        }
        let mut out = Vec::new();
        let mut seen = HashSet::default();
        for table in tables { self.translation_char_tables(table, &mut seen, &mut out)?; }
        Ok(out)
    }
    /// translate_char's walk: a char-table, or the tables of each element
    /// of a list; anything else translates nothing.
    pub(crate) fn translation_char_tables(&self, table: Value, seen: &mut HashSet<u64>, out: &mut Vec<Value>) -> std::result::Result<(), Fault> {
        if self.kind(table) == Kind::CharTable { out.push(table); return Ok(()); }
        let mut tail = table;
        while let Some((car, cdr)) = self.pair(tail) {
            if !seen.insert(tail.0) { return Err(Fault::Circular(table)); }
            self.translation_char_tables(car, seen, out)?;
            tail = cdr;
        }
        Ok(())
    }
    /// char_encodable_p: some charset of the coding system encodes C after
    /// translation (CHAR_CHARSET_P is encodability).
    fn coding_encodable(&mut self, charsets: &[usize], tables: &[Value], c: u32) -> std::result::Result<bool, Fault> {
        let mut c = c;
        for &table in tables {
            let to = self.vm.char_table_get(table, c as usize).map_err(Fault::Error)?;
            if let Some(to) = to.integer_value().filter(|to| (0..=i64::from(crate::lstring::MAX_CHAR)).contains(to)) { c = to as u32; }
        }
        for &id in charsets {
            let record = self.vm.charsets.ids[id];
            if self.charset_encode(record, c)?.is_some() { return Ok(true); }
        }
        Ok(false)
    }
    /// A string START's text, or the current buffer's from START to END, as
    /// internal bytes; END before START is out of range unless SWAP
    /// (validate_region's order).
    pub(crate) fn text_span(&mut self, start: Value, end: Value, swap: bool) -> std::result::Result<TextSpan, Fault> {
        if let Some(view) = self.vm.str_view(start) {
            return Ok(TextSpan { bytes: view.bytes().to_vec(), chars: view.chars, multibyte: view.multibyte });
        }
        let (s, e) = (self.vm.text_property_position(start)?, self.vm.text_property_position(end)?);
        let (s, e) = if swap { (s.min(e), s.max(e)) } else { (s, e) };
        // validate_region's error names the buffer; the coding search's
        // args_out_of_range only the positions.
        let buffer = if swap { Some(self.current_buffer()?) } else { None };
        let out_of_range = || buffer.map_or_else(|| Fault::Range(start, end), |b| Fault::Range3(b, start, end));
        if s > e { return Err(out_of_range()); }
        let text = self.vm.current_text().map_err(Fault::Error)?;
        if !(1 <= s && e <= text.len_chars() as i64 + 1) { return Err(out_of_range()); }
        let from = text.byte_of_char(CharOffset(s as usize - 1)).map_err(Fault::Error)?;
        let to = text.byte_of_char(CharOffset(e as usize - 1)).map_err(Fault::Error)?;
        Ok(TextSpan {
            bytes: text.internal_bytes(from..to).map_err(Fault::Error)?.into_owned(),
            chars: (e - s) as usize,
            multibyte: text.multibyte(),
        })
    }
    /// One side of compare-buffer-substrings (editfns.c:1752): BUFFER (nil,
    /// a buffer or its name) from START to END, each nil for that end of its
    /// accessible text and in either order, as character codes; a unibyte
    /// buffer's bytes above 127 are raw-byte characters (make_char_multibyte).
    pub(crate) fn buffer_substring_codes(&mut self, buffer: Value, start: Value, end: Value) -> std::result::Result<Vec<u32>, Fault> {
        let buffer = if buffer == Value::NIL { self.current_buffer()? } else {
            let found = self.lifecycle_get(buffer)?;
            if found == Value::NIL {
                return Err(Fault::Error(match self.vm.str_view(buffer) {
                    Some(_) => format!("No buffer named {}", self.string_text(buffer)?),
                    None => "Invalid buffer argument".into(),
                }));
            }
            if !self.lifecycle_live_p(found) { return Err(Fault::Error("Selecting deleted buffer".into())); }
            found
        };
        let position = |leaf: &Self, v: Value, default: i64| if v == Value::NIL { Ok(default) } else { leaf.fix_position(v) };
        let text = self.vm.text(buffer).map_err(Fault::Error)?;
        let (begv, zv) = text.bounds().map_err(Fault::Error)?;
        let (s, e) = (position(self, start, begv)?, position(self, end, zv)?);
        let (s, e) = (s.min(e), s.max(e));
        if !(begv <= s && e <= zv) { return Err(Fault::Range(start, end)); }
        let from = text.byte_of_char(CharOffset(s as usize - 1)).map_err(Fault::Error)?;
        let to = text.byte_of_char(CharOffset(e as usize - 1)).map_err(Fault::Error)?;
        text.char_codes(from..to).map_err(Fault::Error)
    }
    /// Validate buffer positions START..END and return `(from_byte, to_byte, from_char_1based, multibyte, is_ascii)`
    /// without copying buffer bytes.
    fn buffer_byte_range(&mut self, start: Value, end: Value, swap: bool) -> std::result::Result<(usize, usize, i64, bool, bool), Fault> {
        let (s, e) = (self.vm.text_property_position(start)?, self.vm.text_property_position(end)?);
        let (s, e) = if swap { (s.min(e), s.max(e)) } else { (s, e) };
        let buffer = if swap { Some(self.current_buffer()?) } else { None };
        let out_of_range = || buffer.map_or_else(|| Fault::Range(start, end), |b| Fault::Range3(b, start, end));
        if s > e { return Err(out_of_range()); }
        let text = self.vm.current_text().map_err(Fault::Error)?;
        if !(1 <= s && e <= text.len_chars() as i64 + 1) { return Err(out_of_range()); }
        let from = text.byte_of_char(CharOffset(s as usize - 1)).map_err(Fault::Error)?.0;
        let to = text.byte_of_char(CharOffset(e as usize - 1)).map_err(Fault::Error)?.0;
        let multibyte = text.multibyte();
        let is_ascii = !multibyte || (to - from) == (e - s) as usize;
        Ok((from, to, s, multibyte, is_ascii))
    }

    /// Collect distinct non-ASCII character codes in buffer byte range `from..to`
    /// without copying the whole buffer.
    fn collect_buffer_non_ascii(&mut self, from: usize, to: usize) -> std::result::Result<Vec<u32>, Fault> {
        let mut seen = std::collections::HashSet::new();
        let mut distinct = Vec::new();
        let mut at = from;
        while at < to {
            let mut next_at = to;
            {
                let text = self.vm.current_text().map_err(Fault::Error)?;
                let chunks = text.store_text().chunks(at..to).map_err(|e| Fault::Error(format!("{e:?}")))?;
                for (i, (slice, pos)) in chunks.enumerate() {
                    if i >= 16 { break; }
                    match slice {
                        romacs_store::Slice::Utf8(s) => {
                            if !s.is_ascii() {
                                for c in s.chars() {
                                    let u = c as u32;
                                    if u >= 0x80 && seen.insert(u) { distinct.push(u); }
                                }
                            }
                            next_at = pos + s.len();
                        }
                        romacs_store::Slice::Raw(b) => {
                            let mut gnu = 0usize;
                            for &x in b {
                                if x >= 0x80 {
                                    let u = crate::lstring::BYTE8_OFFSET + u32::from(x);
                                    if seen.insert(u) { distinct.push(u); }
                                    gnu += 2;
                                } else {
                                    gnu += 1;
                                }
                            }
                            next_at = pos + gnu;
                        }
                        romacs_store::Slice::Verbatim(b) => {
                            for u in (crate::lstring::StrView { bytes: b, chars: 0, multibyte: true }).chars() {
                                if u >= 0x80 && seen.insert(u) { distinct.push(u); }
                            }
                            next_at = pos + b.len();
                        }
                    }
                }
            }
            if next_at <= at { break; }
            at = next_at;
            self.native_poll()?;
        }
        Ok(distinct)
    }

    /// Scan buffer byte range `from..to` chunk-by-chunk for up to `wanted` unencodable
    /// character positions (`None` means all), without copying the whole buffer.
    fn unencodable_in_buffer(
        &mut self, from: usize, to: usize, mut char_pos: i64, check: EncodeCheck<'_>, mut wanted: Option<usize>,
    ) -> std::result::Result<Vec<Value>, Fault> {
        let mut positions = Vec::new();
        let mut at = from;
        while at < to && wanted != Some(0) {
            let (next_at, chunk_chars) = {
                let text = self.vm.current_text().map_err(Fault::Error)?;
                let mut chunks = text.store_text().chunks(at..to).map_err(|e| Fault::Error(format!("{e:?}")))?;
                let Some((slice, pos)) = chunks.next() else { break };
                slice_chars(slice, pos, check.ascii_compatible)
            };
            let Some(chunk_chars) = chunk_chars else {
                char_pos += (next_at - at) as i64;
                at = next_at;
                continue;
            };
            for c in chunk_chars {
                if !((c < 0x80 && check.ascii_compatible) || self.coding_encodable(check.charsets, check.tables, c)?) {
                    positions.push(Value::integer(char_pos).map_err(Fault::Error)?);
                    if take_one(&mut wanted) { break; }
                }
                char_pos += 1;
            }
            if next_at <= at { break; }
            at = next_at;
            self.native_poll()?;
        }
        Ok(positions)
    }

    /// Scan `string` character range `start..end` for up to `count` unencodable positions.
    fn unencodable_in_string(
        &mut self, string: Value, start: Value, end: Value, count: Value, check: EncodeCheck<'_>,
    ) -> std::result::Result<Vec<Value>, Fault> {
        let (size, multibyte) = self.string_shape(string)?;
        let size = size as i64;
        let (f, t) = (string_index(start, 0, size)?, string_index(end, size, size)?);
        if !(0 <= f && f <= t && t <= size) { return Err(Fault::Range3(string, start, end)); }
        if !multibyte { return Ok(Vec::new()); }
        let codes: Vec<u32> = self.string_view_from(string, f as usize)?.chars().take((t - f) as usize).collect();
        if check.ascii_compatible && codes.iter().all(|&c| c < 0x80) { return Ok(Vec::new()); }
        let mut left = unencodable_count(count)?;
        let mut out = Vec::new();
        for (i, &c) in codes.iter().enumerate() {
            if (c < 0x80 && check.ascii_compatible) || self.coding_encodable(check.charsets, check.tables, c)? { continue; }
            out.push(Value::integer(f + i as i64).map_err(Fault::Error)?);
            if take_one(&mut left) { break; }
        }
        Ok(out)
    }

    /// Funencodable_char_position (coding.c:9209) once CODING is defined:
    /// the positions of the first COUNT characters (one when COUNT is nil,
    /// then the position alone) of the current buffer's START..END, or of
    /// STRING's START..END as `substring' takes them, that CODING cannot
    /// encode; nil for raw-text, unibyte text, or ASCII text in an
    /// ASCII-compatible coding.
    pub(crate) fn unencodable_char_position(&mut self, start: Value, end: Value, coding: Value, count: Value, string: Value) -> super::super::Out {
        self.coding_check(coding)?;
        let coding = if coding == Value::NIL { self.intern("undecided") } else { coding };
        let spec = self.coding_spec(coding)?;
        let field = |leaf: &mut Self, v: Value, i: i64| leaf.vector_get(v, Value::integer(i).expect("index"));
        let attrs = field(self, spec, 0)?;
        if field(self, attrs, 3)? == self.intern("raw-text") { return Ok(Value::NIL); }
        let ascii_compatible = field(self, attrs, 5)? != Value::NIL;
        let charsets = field(self, attrs, 4)?;
        let charsets: Vec<usize> = self.coding_items(charsets)?.iter().filter_map(|id| id.integer_value()).map(|id| id as usize).collect();
        let tables = self.coding_encode_translation(attrs)?;
        let check = EncodeCheck { ascii_compatible, charsets: &charsets, tables: &tables };
        let positions = if string == Value::NIL {
            let (from, to, char_pos, multibyte, is_ascii) = self.buffer_byte_range(start, end, true)?;
            if !multibyte || (ascii_compatible && is_ascii) { return Ok(Value::NIL); }
            let wanted = unencodable_count(count)?;
            self.unencodable_in_buffer(from, to, char_pos, check, wanted)?
        } else {
            self.unencodable_in_string(string, start, end, count, check)?
        };
        Ok(if count == Value::NIL { positions.first().copied().unwrap_or(Value::NIL) } else { self.coding_list(&positions) })
    }
    /// Ffind_coding_systems_region_internal: t when the text needs no
    /// encoding (unibyte or ASCII), else the base coding systems of
    /// `coding-system-list', less EXCLUDE, that encode every character,
    /// then `raw-text' and `no-conversion'.
    pub(crate) fn find_coding_systems_region(&mut self, start: Value, end: Value, exclude: Value) -> super::super::Out {
        let distinct = if let Some(view) = self.vm.str_view(start) {
            if !view.multibyte || view.chars == view.bytes.len() { return Ok(Value::TRUE); }
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            for c in view.chars() {
                if c >= 0x80 && seen.insert(c) { out.push(c); }
            }
            out
        } else {
            let (from, to, _, multibyte, is_ascii) = self.buffer_byte_range(start, end, false)?;
            if !multibyte || is_ascii { return Ok(Value::TRUE); }
            self.collect_buffer_non_ascii(from, to)?
        };
        if distinct.is_empty() { return Ok(Value::TRUE); }
        let list = self.intern("coding-system-list");
        let names = self.variable_value(list)?.unwrap_or(Value::NIL);
        let excluded = if exclude == Value::NIL { Vec::new() } else { self.coding_items(exclude)? };
        let mut candidates = Vec::new();
        for name in self.coding_items(names)? {
            if excluded.contains(&name) { continue; }
            let spec = self.coding_spec(name)?;
            if spec == Value::NIL { continue; }
            let attrs = self.vector_get(spec, Value::integer(0).expect("index"))?;
            if self.vector_get(attrs, Value::integer(0).expect("index"))? != name { continue; }
            let charsets = self.vector_get(attrs, Value::integer(4).expect("index"))?;
            let charsets = self.coding_items(charsets)?.iter().filter_map(|id| id.integer_value()).map(|id| id as usize).collect::<Vec<_>>();
            let tables = self.coding_encode_translation(attrs)?;
            candidates.push((name, charsets, tables));
        }
        for c in distinct {
            let mut kept = Vec::with_capacity(candidates.len());
            for candidate in std::mem::take(&mut candidates) {
                if self.coding_encodable(&candidate.1, &candidate.2, c)? { kept.push(candidate); }
            }
            candidates = kept;
            self.native_poll()?;
        }
        let mut result = vec![];
        result.extend(candidates.iter().map(|(name, _, _)| *name));
        result.push(self.intern("raw-text"));
        result.push(self.intern("no-conversion"));
        Ok(self.coding_list(&result))
    }
    /// Ffind_operation_coding_system up to calling a function entry: the
    /// answer, or Err with the function to call with the argument list.
    pub(crate) fn find_operation_coding(&mut self, args: &[Value]) -> std::result::Result<std::result::Result<Value, Value>, Fault> {
        self.coding_init()?;
        if args.len() < 2 { return Err(Fault::Error("Too few arguments".into())); }
        let operation = args[0];
        let target_idx = self.intern("target-idx");
        let index = if self.kind(operation) == Kind::Symbol {
            self.vm.symbol_property(operation, target_idx).map_err(Fault::Error)?.integer_value().filter(|&n| n >= 0)
        } else { None };
        let Some(index) = index.map(|n| n as usize) else { return Err(Fault::Error("Invalid first argument".into())) };
        let name = self.symbol_name(operation)?;
        if args.len() <= 1 + index {
            return Err(Fault::Error(format!("Too few arguments for operation ‘{name}’")));
        }
        let (insert, network) = (self.intern("insert-file-contents"), self.intern("open-network-stream"));
        let mut target = args[index + 1];
        let string = |leaf: &Self, v: Value| leaf.vm.str_view(v).is_some();
        let valid = string(self, target)
            || (operation == insert && self.pair(target).is_some_and(|(file, buffer)| string(self, file) && matches!(self.kind(buffer), Kind::Buffer | Kind::ByteBuffer)))
            || (operation == network && (target.integer_value().is_some() || target == Value::TRUE));
        if !valid { return Err(Fault::Error(format!("Invalid argument {} of operation ‘{name}’", index + 1))); }
        if let Some((file, _)) = self.pair(target) { target = file; }
        let alist = if operation == insert || operation == self.intern("write-region") { "file-coding-system-alist" }
            else if operation == network { "network-coding-system-alist" } else { "process-coding-system-alist" };
        let alist = self.intern(alist);
        let mut chain = self.variable_value(alist)?.unwrap_or(Value::NIL);
        while let Some((element, rest)) = self.pair(chain) {
            chain = rest;
            let Some((key, val)) = self.pair(element) else { continue };
            // fast_string_match: no match data, no case folding.
            let hit = if string(self, target) {
                string(self, key) && self.vm.string_match_no_data(key, target, crate::regexp::Translation::None, None)?.is_some()
            } else {
                target.integer_value().is_some() && key == target
            };
            if !hit { continue; }
            if self.pair(val).is_some() { return Ok(Ok(val)); }
            if self.kind(val) != Kind::Symbol { return Ok(Ok(Value::NIL)); }
            if self.coding_p(val)? != Value::NIL { return Ok(Ok(self.cons(val, val))); }
            if val != Value::NIL && self.fboundp(val) { return Ok(Err(val)); }
            return Ok(Ok(Value::NIL));
        }
        Ok(Ok(Value::NIL))
    }
    /// What a file-coding-system-alist function's VAL means: a pair, a
    /// coding system as (VAL . VAL), else nil.
    pub(crate) fn operation_coding_pair(&mut self, val: Value) -> super::super::Out {
        if self.pair(val).is_some() { return Ok(val); }
        if self.kind(val) == Kind::Symbol && self.coding_p(val)? != Value::NIL { return Ok(self.cons(val, val)); }
        Ok(Value::NIL)
    }
    /// Streaming process-output decode carrying incomplete trailing bytes and
    /// UTF-16 decoder state across reads.
    pub(super) fn coding_decode_bytes_stream(
        &mut self,
        bytes: &[u8],
        coding: Value,
        state: crate::subprocess::StreamDecodeState,
        last: bool,
    ) -> std::result::Result<(Value, StreamPass), Fault> {
        self.coding_symbol(coding)?;
        let system = self.string_coding(coding, Value::NIL)?;
        let sp = StreamPass { state, last, carryover: 0 };
        if self.coding_ascii_copy(system, bytes, false)? {
            let last_var = self.intern("last-coding-system-used");
            self.store_variable(last_var, coding)?;
            return Ok((self.make_string(bytes.to_vec(), true), sp));
        }
        let source = crate::lstring::StrView { bytes, chars: bytes.len(), multibyte: false };
        self.coding_converted_stream(system, source, sp)
    }
}

/// Streaming state threaded through `coding::Pass` during process output decoding.
#[derive(Clone, Copy)]
pub(super) struct StreamPass {
    pub(super) state: crate::subprocess::StreamDecodeState,
    pub(super) last: bool,
    pub(super) carryover: usize,
}

/// Whether C starts a 2-byte Shift-JIS or Big5 character.
pub(super) fn is_double_lead(c: u8, sjis: bool, has_kanji2: bool) -> bool {
    if sjis {
        matches!(c, 0x81..=0x9F | 0xE0..=0xEF) || (has_kanji2 && (0xF0..=0xFC).contains(&c))
    } else {
        (0xA1..=0xFE).contains(&c)
    }
}

/// The length of an incomplete UTF-8 sequence ending BYTES.
pub(super) fn incomplete_utf8_tail(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(4) {
        let byte = bytes[bytes.len() - back];
        if byte & 0xc0 == 0x80 { continue; }
        let need = if byte >= 0xf0 { 4 } else if byte >= 0xe0 { 3 } else if byte >= 0xc0 { 2 } else { 1 };
        return if need > back { back } else { 0 };
    }
    0
}

/// Decode UTF-16 byte tokens, persisting BOM and surrogate state when STREAM is Some.
pub(super) fn decode_utf16_tokens(
    tokens: &[coding::CodingToken],
    big: bool,
    bom: bool,
    stream: &mut Option<StreamPass>,
) -> Vec<coding::CodingToken> {
    let unit = |a: u8, b: u8| if big { u32::from(a) << 8 | u32::from(b) } else { u32::from(b) << 8 | u32::from(a) };
    let char_token = |c: u32| if c < 128 { coding::CodingToken::Byte(c as u8) } else { coding::CodingToken::Character(c) };
    let mut at = 0;
    let check_bom = bom && stream.as_ref().is_none_or(|s| !s.state.utf16_bom_checked);
    if check_bom {
        if let Some(s) = stream.as_mut() {
            if !s.last && tokens.len() < 2 { s.carryover = tokens.len(); return Vec::new(); }
            s.state.utf16_bom_checked = true;
        }
        if let [coding::CodingToken::Byte(a), coding::CodingToken::Byte(b), ..] = tokens && unit(*a, *b) == 0xFEFF { at = 2; }
    }
    let mut surrogate = stream.as_ref().map_or(0, |s| s.state.utf16_surrogate);
    let mut out = Vec::with_capacity(tokens.len() / 2);
    while at < tokens.len() {
        let coding::CodingToken::Byte(c1) = tokens[at] else { out.push(tokens[at]); at += 1; continue; };
        let Some(&second) = tokens.get(at + 1) else {
            if let Some(s) = stream.as_mut().filter(|s| !s.last) { s.carryover = 1; } else { out.push(coding::CodingToken::Byte(c1)); }
            break;
        };
        at += 2;
        let coding::CodingToken::Byte(c2) = second else { out.extend([coding::CodingToken::Byte(c1), second]); continue; };
        let c = unit(c1, c2);
        if surrogate != 0 {
            if (0xDC00..=0xDFFF).contains(&c) {
                out.push(coding::CodingToken::Character(0x10000 + (((surrogate - 0xD800) << 10) | (c - 0xDC00))));
                surrogate = 0;
            } else {
                let (a, b) = if big { (surrogate >> 8, surrogate & 0xff) } else { (surrogate & 0xff, surrogate >> 8) };
                out.extend([char_token(a), char_token(b)]);
                if (0xD800..=0xDBFF).contains(&c) { surrogate = c; } else { out.push(char_token(c)); }
            }
        } else if (0xD800..=0xDBFF).contains(&c) { surrogate = c; } else { out.push(char_token(c)); }
    }
    if let Some(s) = stream.as_mut() { s.state.utf16_surrogate = if s.last { 0 } else { surrogate }; }
    out
}

/// Encoding rules shared by buffer and string `unencodable-char-position` scans.
#[derive(Clone, Copy)]
struct EncodeCheck<'a> {
    ascii_compatible: bool,
    charsets: &'a [usize],
    tables: &'a [Value],
}

/// Parse `unencodable-char-position` COUNT: nil -> Some(1), 0 -> None (all), n > 0 -> Some(n).
fn unencodable_count(count: Value) -> std::result::Result<Option<usize>, Fault> {
    if count == Value::NIL { return Ok(Some(1)); }
    match count.integer_value().filter(|&n| n >= 0) {
        Some(0) => Ok(None),
        Some(n) => Ok(usize::try_from(n).ok()),
        None => Err(Fault::Wrong("wholenump", count)),
    }
}

/// Decrement a bounded count; returns true when the limit has been reached.
fn take_one(wanted: &mut Option<usize>) -> bool {
    if let Some(left) = wanted { *left -= 1; *left == 0 } else { false }
}

/// Resolve a `substring`-style optional index V against string length SIZE.
fn string_index(v: Value, default: i64, size: i64) -> std::result::Result<i64, Fault> {
    if v == Value::NIL { return Ok(default); }
    let n = v.integer_value().ok_or_else(|| Fault::Wrong("integerp", v))?;
    Ok(if n < 0 { n + size } else { n })
}

/// Decode one store slice into `(next_byte_pos, Some(chars))`, or `None` when skipped as pure ASCII.
fn slice_chars(slice: romacs_store::Slice<'_>, pos: usize, ascii_compatible: bool) -> (usize, Option<Vec<u32>>) {
    match slice {
        romacs_store::Slice::Utf8(s) => {
            if ascii_compatible && s.is_ascii() { (pos + s.len(), None) }
            else { (pos + s.len(), Some(s.chars().map(u32::from).collect())) }
        }
        romacs_store::Slice::Raw(b) => {
            let (mut gnu, mut v) = (0usize, Vec::with_capacity(b.len()));
            for &x in b {
                if x < 0x80 { v.push(u32::from(x)); gnu += 1; }
                else { v.push(crate::lstring::BYTE8_OFFSET + u32::from(x)); gnu += 2; }
            }
            (pos + gnu, Some(v))
        }
        romacs_store::Slice::Verbatim(b) => {
            let chars = (crate::lstring::StrView { bytes: b, chars: 0, multibyte: true }).chars().collect();
            (pos + b.len(), Some(chars))
        }
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use crate::prim::leaf::coding::CodingToken;

    fn bytes(raw: &[u8]) -> Vec<CodingToken> {
        raw.iter().copied().map(CodingToken::Byte).collect()
    }

    #[test]
    fn utf16_stream_preserves_bom_surrogates_and_odd_bytes() {
        // Split BOM (FF | FE), mid-stream literal U+FEFF, split surrogate pair (U+1F600 = D83D DE00) on odd byte.
        let mut st = crate::subprocess::StreamDecodeState::default();
        let mut sp = Some(StreamPass { state: st, last: false, carryover: 0 });
        let out1 = decode_utf16_tokens(&bytes(&[0xFF]), false, true, &mut sp);
        assert!(out1.is_empty() && sp.unwrap().carryover == 1);
        st = sp.unwrap().state;

        sp = Some(StreamPass { state: st, last: false, carryover: 0 });
        let out2 = decode_utf16_tokens(&bytes(&[0xFF, 0xFE, 0xFF, 0xFE, 0x3D, 0xD8, 0x00]), false, true, &mut sp);
        assert_eq!(out2.len(), 1);
        assert!(matches!(out2[0], CodingToken::Character(0xFEFF)));
        assert_eq!(sp.unwrap().carryover, 1);
        st = sp.unwrap().state;

        sp = Some(StreamPass { state: st, last: true, carryover: 0 });
        let out3 = decode_utf16_tokens(&bytes(&[0x00, 0xDE]), false, true, &mut sp);
        assert_eq!(out3.len(), 1);
        assert!(matches!(out3[0], CodingToken::Character(0x1F600)));
        assert_eq!(sp.unwrap().state.utf16_surrogate, 0);
    }

    #[test]
    fn double_lead_identifies_sjis_and_big5_boundaries() {
        assert!(is_double_lead(0x81, true, false));
        assert!(!is_double_lead(0xA1, true, false));
        assert!(!is_double_lead(0xF0, true, false));
        assert!(is_double_lead(0xF0, true, true));
        assert!(is_double_lead(0xA4, false, false));
        assert!(!is_double_lead(0x41, false, false));
    }
}

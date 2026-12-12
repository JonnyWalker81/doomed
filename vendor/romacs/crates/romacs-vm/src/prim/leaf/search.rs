//! GNU search.c:2344 replace-match: the string replacement, and the buffer
//! replacement up to replace_range (prims/search.rs).
use super::*;

const INVALID_BACKSLASH: &str = "Invalid use of `\\' in replacement text";

impl Leaf<'_> {
    /// `save-match-data` begins (`match_save.rs`): its save's id.
    pub(crate) fn match_data_save(&mut self, buffer: Value) -> std::result::Result<Value, Fault> {
        self.vm.match_data_save(buffer).map_err(Fault::Error)
    }
    /// `save-match-data` ends: the match data its save SAVED held, back.
    pub(crate) fn match_data_restore(&mut self, saved: Value, buffer: Value) -> std::result::Result<(), Fault> {
        self.vm.match_data_restore(saved, buffer).map_err(Fault::Error)
    }
    /// `romacs--looking-at-scan' (prims/search.rs): thingatpt's loop, in
    /// rounds (`Vm::regexp_looking_at_scan`).
    pub(crate) fn looking_at_scan(&mut self, pattern: Value, bound: Value, old: Value, budget: Value) -> std::result::Result<Value, Fault> {
        self.vm.regexp_looking_at_scan(pattern, bound, old, budget)
    }
    /// error (): MESSAGE through `format-message', as `text-quoting-style'
    /// renders its quotes.
    fn formatted_error(&mut self, message: &str) -> Fault {
        let template = self.string(message);
        match self.format_message(template, &[]) {
            Ok(text) => {
                let data = self.cons(text, Value::NIL);
                Fault::Signal(self.intern("error"), data)
            }
            Err(fault) => fault,
        }
    }


    /// Freplace_match's checks before either replacement: NEWTEXT and
    /// STRING are strings, a search succeeded and SUBEXP names one of its
    /// registers. Returns SUB and its matched START..END, or signals when
    /// that subexpression did not match.
    fn replace_match_group(&mut self, newtext: Value, string: Value, subexp: Value) -> std::result::Result<(usize, usize, usize), Fault> {
        self.string_shape(newtext)?;
        if string != Value::NIL { self.string_shape(string)?; }
        let register_count = self.vm.mutator.regexp.groups.len();
        if !self.vm.mutator.regexp.succeeded || register_count == 0 {
            return Err(self.formatted_error("`replace-match' called before any match found"));
        }
        let sub = if subexp == Value::NIL { 0 } else {
            let n = self.bigint_value(subexp).ok_or_else(|| Fault::Wrong("integerp", subexp))?;
            let last = Value::integer(register_count as i64 - 1).map_err(Fault::Error)?;
            usize::try_from(n).ok().filter(|&n| n < register_count)
                .ok_or_else(|| Fault::Range3(subexp, Value::integer(0).unwrap(), last))?
        };
        match self.vm.mutator.regexp.groups.get(sub).copied().flatten() {
            Some((start, end)) => Ok((sub, start, end)),
            None => {
                let condition = self.intern("error");
                let message = self.string("replace-match subexpression does not exist");
                let tail = self.cons(subexp, Value::NIL);
                let data = self.cons(message, tail);
                Err(Fault::Signal(condition, data))
            }
        }
    }

    /// The case_action Freplace_match infers from the replaced text
    /// MATCHED (unibyte when not MULTIBYTE): 0 to leave NEWTEXT as it is,
    /// 1 to upcase it, 2 to upcase its initials.
    fn replace_case_action(&mut self, matched: &[u32], multibyte: bool) -> std::result::Result<u8, Fault> {
        // The word flags of a newline (the word before the match, as GNU
        // starts it) and then of each matched character, in one reading.
        let codes: Vec<u32> = std::iter::once(u32::from(b'\n')).chain(matched.iter().copied()).collect();
        let defaults: Vec<u8> = codes.iter().map(|&c| {
            match romacs_regex::standard_syntax_class_for_code(c) {
                romacs_regex::SyntaxClass::Word => 1,
                romacs_regex::SyntaxClass::Symbol => 2,
                _ => 0,
            }
        }).collect();
        let words = self.casing_word_flags(&codes, &defaults)?;
        // A unibyte buffer's bytes from 128 up map as raw-byte characters.
        let codes: Vec<u32> = matched.iter().map(|&code| {
            if !multibyte && code >= 128 { code + crate::lstring::BYTE8_OFFSET } else { code }
        }).collect();
        let codes = codes.as_slice();
        let (ups, downs) = (self.case_mapping_characters(codes, true)?, self.case_mapping_characters(codes, false)?);
        let (mut lowercase, mut uppercase, mut multiletter, mut nonuppercase_initial) = (false, false, false, false);
        for (i, &code) in codes.iter().enumerate() {
            let previous_word = words[i];
            let upper = ups[i] != code;
            if !upper && downs[i] != code {
                lowercase = true;
                if previous_word { multiletter = true; } else { nonuppercase_initial = true; }
            } else if upper {
                uppercase = true;
                if previous_word { multiletter = true; }
            } else if !previous_word {
                nonuppercase_initial = true;
            }
        }
        Ok(if !lowercase && multiletter { 1 }
            else if !nonuppercase_initial && multiletter { 2 }
            else if !nonuppercase_initial && uppercase { 1 }
            else { 0 })
    }

    /// The characters of FROM..TO of the current buffer: a unibyte
    /// buffer's bytes.
    fn buffer_codes(&mut self, from: usize, to: usize) -> std::result::Result<(Vec<u32>, bool), Fault> {
        let text = self.region_text(from as i64, to as i64)?;
        let view = self.string_view(text)?;
        Ok((view.chars().collect(), view.multibyte))
    }

    /// Freplace_match on the current buffer up to replace_range: the
    /// checks, the case_action, and NEWTEXT with its `\' substitutions
    /// made as GNU makes them for a buffer (`\?' signals there). Returns
    /// SUB, its START..END, the case_action and the text to insert.
    pub fn buffer_replacement(&mut self, newtext: Value, fixedcase: Value, literal: Value, subexp: Value) -> std::result::Result<(usize, usize, usize, u8, Value), Fault> {
        let (sub, start, end) = self.replace_match_group(newtext, Value::NIL, subexp)?;
        let (_, begv, zv) = self.point_extent()?;
        if (start as i64) < begv || end as i64 > zv {
            return Err(Fault::Range(Value::integer(start as i64).map_err(Fault::Error)?, Value::integer(end as i64).map_err(Fault::Error)?));
        }
        let replacement = self.string_view(newtext)?;
        let case = if fixedcase == Value::NIL && replacement.chars != 0 {
            let (matched, multibyte) = self.buffer_codes(start, end)?;
            self.replace_case_action(&matched, multibyte)?
        } else { 0 };
        if literal != Value::NIL || !replacement.bytes.contains(&b'\\') {
            return Ok((sub, start, end, case, newtext));
        }
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let multibyte = matches!(self.vm.objects[index], data::Object::Buffer(_));
        // Each character of NEWTEXT as the buffer holds it (copy_text's
        // conversion): a unibyte buffer holds bytes.
        let as_buffer = |c: u32| if multibyte { if !replacement.multibyte && c >= 128 { c + crate::lstring::BYTE8_OFFSET } else { c } }
            else if c >= crate::lstring::BYTE8_OFFSET { c - crate::lstring::BYTE8_OFFSET } else { c & 0xff };
        let chars: Vec<u32> = replacement.chars().map(as_buffer).collect();
        let groups = self.vm.mutator.regexp.groups.clone();
        let mut out = Vec::with_capacity(chars.len());
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            i += 1;
            if c != u32::from(b'\\') { out.push(c); continue; }
            let c = chars.get(i).copied();
            i += 1;
            // A register past the match's signals; one that did not match,
            // or whose start is below 1 (a string's match), inserts nothing.
            let (a, b) = match c.and_then(char::from_u32) {
                Some('&') => (start, end),
                Some(n @ '1'..='9') if (n as usize - '0' as usize) < groups.len() => match groups[n as usize - '0' as usize] {
                    Some(range) if range.0 >= 1 => range,
                    _ => continue,
                },
                Some('\\') => { out.push(u32::from(b'\\')); continue; }
                _ => return Err(self.formatted_error(INVALID_BACKSLASH)),
            };
            out.extend(self.buffer_codes(a, b)?.0);
        }
        let bytes = if multibyte {
            let mut bytes = Vec::with_capacity(out.len());
            for c in out {
                let mut encoded = [0; 5];
                let n = crate::lstring::char_string(c, &mut encoded);
                bytes.extend_from_slice(&encoded[..n]);
            }
            bytes
        } else { out.into_iter().map(|c| c as u8).collect() };
        Ok((sub, start, end, case, self.make_string(bytes, multibyte)))
    }

    /// Freplace_match on STRING: the string of the pieces around the match
    /// and of NEWTEXT, read in place and copied once.
    pub fn replace_match(&mut self, newtext: Value, fixedcase: Value, literal: Value, string: Value, subexp: Value) -> std::result::Result<Value, Fault> {
        let (_, start, end) = self.replace_match_group(newtext, string, subexp)?;
        let (source_chars, source_multibyte) = self.string_shape(string)?;
        if start > end || end > source_chars {
            return Err(Fault::Range(Value::integer(start as i64).map_err(Fault::Error)?, Value::integer(end as i64).map_err(Fault::Error)?));
        }
        let (new_chars, new_multibyte) = self.string_shape(newtext)?;
        let case_action = if fixedcase == Value::NIL && new_chars != 0 {
            let matched: Vec<u32> = self.string_view_from(string, start)?.chars().take(end - start).collect();
            self.replace_case_action(&matched, source_multibyte)?
        } else { 0 };
        let literal = literal != Value::NIL || !self.string_view_from(newtext, 0)?.bytes.contains(&b'\\');
        if literal && case_action == 0 {
            let pieces = [(string, 0, start), (newtext, 0, new_chars), (string, end, source_chars)];
            return self.join_replacement_parts(&pieces, source_multibyte || new_multibyte);
        }
        let mut pieces = vec![(string, 0, start)];
        if literal {
            pieces.push((newtext, 0, new_chars));
        } else {
            let chars: Vec<u32> = self.string_view_from(newtext, 0)?.chars().collect();
            let groups = self.vm.mutator.regexp.groups.clone();
            let mut i = 0;
            let mut last = 0;
            while i < chars.len() {
                if chars[i] != b'\\' as u32 { i += 1; continue; }
                let escape = i;
                i += 1;
                let Some(&c) = chars.get(i) else { return Err(self.formatted_error(INVALID_BACKSLASH)) };
                i += 1;
                let group = if c == b'&' as u32 { Some(Some((start, end))) }
                    else if (b'1' as u32..=b'9' as u32).contains(&c) { Some(groups.get((c - b'0' as u32) as usize).copied().flatten()) }
                    else { None };
                if let Some(group) = group {
                    pieces.push((newtext, last, escape));
                    if let Some((a, b)) = group { pieces.push((string, a, b)); }
                    last = i;
                } else if c == b'\\' as u32 {
                    pieces.push((newtext, last, i - 1)); last = i;
                } else if c != b'?' as u32 {
                    return Err(self.formatted_error(INVALID_BACKSLASH));
                }
            }
            pieces.push((newtext, last, chars.len()));
        }
        let multibyte = source_multibyte || (new_multibyte && (literal || pieces.iter().any(|&(v, a, b)| v == newtext && a < b)));
        if case_action != 0 {
            let mut middle_multibyte = false;
            for &(value, a, b) in &pieces[1..] {
                middle_multibyte |= a < b && self.string_shape(value)?.1;
            }
            let middle = self.join_replacement_parts(&pieces[1..], middle_multibyte)?;
            let middle = if case_action == 1 { self.case_convert(middle, false)? }
                else { crate::prim::prims::capitalize::capitalized(self, middle, true)? };
            pieces.truncate(1);
            pieces.push((middle, 0, self.string_shape(middle)?.0));
        }
        pieces.push((string, end, source_chars));
        self.join_replacement_parts(&pieces, multibyte)
    }

    /// The string of PIECES, each a string's characters A..B, with their
    /// text properties: read in place, one allocation.
    fn join_replacement_parts(&mut self, pieces: &[(Value, usize, usize)], multibyte: bool) -> std::result::Result<Value, Fault> {
        let mut output = data::LispString::from_bytes(Vec::new(), multibyte);
        let vm = &*self.vm;
        // Room for each piece's whole string: no regrowth as they join.
        let room = pieces.iter().map(|&(value, _, _)| vm.str_view(value).map_or(0, |view| view.bytes.len())).sum();
        let mut assembled = data::StrBytes::with_capacity(room);
        for &(value, a, b) in pieces {
            let view = vm.str_view(value).ok_or_else(|| Fault::Wrong("stringp", value))?;
            if a > b || b > view.chars {
                return Err(Fault::Range(Value::integer(a as i64).map_err(Fault::Error)?, Value::integer(b as i64).map_err(Fault::Error)?));
            }
            // Bytes and characters agree in a unibyte or an ASCII string.
            let byte = |count: usize| {
                if !view.multibyte || view.bytes.len() == view.chars { return count; }
                let mut at = 0;
                for _ in 0..count { at += crate::lstring::string_char(&view.bytes[at..]).1; }
                at
            };
            let range = byte(a)..byte(b);
            let bytes = &view.bytes[range.clone()];
            if multibyte && !view.multibyte && !bytes.is_ascii() {
                return Err(Fault::Error("replace-match: mixed unibyte non-ASCII replacement is not implemented".into()));
            }
            if let Some(data::Object::String(s) | data::Object::RawString(s)) = vm.object_if(value)
                && !s.properties.is_empty() {
                output.properties.append_at(assembled.len(), &s.properties.slice(range.clone()));
            }
            assembled.extend_from_slice(bytes);
        }
        let properties = output.properties;
        let mut output = data::LispString::from_bytes(assembled, multibyte);
        let len = output.bytes().len();
        output.properties = properties.into_for_len(len);
        let object = self.vm.string_object(output);
        Ok(self.vm.allocate_object(object))
    }
}

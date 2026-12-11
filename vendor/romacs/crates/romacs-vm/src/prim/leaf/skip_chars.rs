//! Non-collecting character-set motion in current-buffer character coordinates.
use super::*;
use super::casing::CaseReader;

/// Characters between two looks at the quit probe.
const POLL: usize = super::quit_poll::POLL_STEPS as usize;
use crate::coordinates::CharOffset;

struct CharacterSet {
    negate: bool,
    ranges: Vec<(u32, u32)>,
    /// The ISO C `[:NAME:]` classes, as the regex engine's class bits,
    /// but for [:upper:] and [:lower:], which read the case tables.
    classes: u32,
    upper: bool,
    lower: bool,
    multibyte: bool,
    /// The ASCII characters in the set, bit C for character C, when ranges
    /// alone decide it: no class and no case table.
    ascii: Option<u128>,
}

/// re_wctype_parse at CHARS: the class bits of a `[:NAME:]` there and the
/// characters it spans, or None when no `:]' closes a `[:'.
fn iso_class(chars: &[u32]) -> Option<std::result::Result<(u32, usize), Fault>> {
    if chars.len() < 4 || chars[..2] != [b'[' as u32, b':' as u32] { return None; }
    let end = 2 + chars[2..].windows(2).position(|w| w == [b':' as u32, b']' as u32])?;
    let name: String = chars[2..end].iter().filter_map(|&c| char::from_u32(c)).collect();
    Some(romacs_regex::char_class_bit(&name)
        .map(|bit| (bit, end + 2))
        .ok_or_else(|| Fault::Error("Invalid ISO C character class".into())))
}

impl CharacterSet {
    fn parse(string: crate::lstring::StrView<'_>) -> std::result::Result<Self, Fault> {
        let mut chars = Vec::with_capacity(string.len());
        chars.extend(string.chars());
        let negate = chars.first() == Some(&(b'^' as u32));
        let mut at = usize::from(negate);
        let mut ranges = Vec::with_capacity(chars.len());
        let (mut classes, mut upper, mut lower) = (0, false, false);
        while at < chars.len() {
            if let Some(class) = iso_class(&chars[at..]) {
                let (bit, used) = class?;
                if Some(bit) == romacs_regex::char_class_bit("upper") { upper = true; }
                else if Some(bit) == romacs_regex::char_class_bit("lower") { lower = true; }
                else { classes |= bit; }
                at += used;
                continue;
            }
            let mut start = chars[at];
            at += 1;
            if start == b'\\' as u32 {
                if at == chars.len() { break; }
                start = chars[at];
                at += 1;
            }
            let mut end = start;
            if at + 1 < chars.len() && chars[at] == b'-' as u32 {
                end = chars[at + 1];
                at += 2;
                if end == b'\\' as u32 && at < chars.len() {
                    end = chars[at];
                    at += 1;
                }
            }
            if start <= end { ranges.push((start, end)); }
        }
        let ascii = (classes == 0 && !upper && !lower).then(|| {
            // Bits A..=B of each range under 128, as a mask: bits below B+1
            // minus bits below A.
            let below = |n: u32| if n >= 128 { u128::MAX } else { (1u128 << n) - 1 };
            let bits = ranges.iter().filter(|&&(a, _)| a < 128)
                .fold(0u128, |bits, &(a, b)| bits | (below(b.saturating_add(1)) & !below(a)));
            if negate { !bits } else { bits }
        });
        Ok(Self { negate, ranges, classes, upper, lower, multibyte: string.is_multibyte(), ascii })
    }

    /// SYNTAX is the buffer's table, present when the set has classes; CASE
    /// holds the downcase and upcase readers when the set has [:upper:] or [:lower:].
    fn contains(&self, code: u32, buffer_multibyte: bool, syntax: Option<&dyn romacs_regex::SyntaxLookup>,
                case: Option<&[CaseReader<'_>; 2]>) -> std::result::Result<bool, Fault> {
        if let Some(syntax) = syntax && romacs_regex::char_in_classes(code, self.classes, syntax) {
            return Ok(!self.negate);
        }
        if let Some([downcase, upcase]) = case {
            let upper = downcase.of(code)? != code;
            if (self.upper && upper) || (self.lower && !upper && upcase.of(code)? != code) {
                return Ok(!self.negate);
            }
        }
        let comparable = if self.multibyte == buffer_multibyte || code < 128 {
            Some(code)
        } else if buffer_multibyte {
            code.checked_sub(crate::lstring::BYTE8_OFFSET).filter(|&c| (128..=255).contains(&c))
        } else {
            Some(code + crate::lstring::BYTE8_OFFSET)
        };
        Ok(comparable.is_some_and(|c| self.ranges.iter().any(|&(a, b)| a <= c && c <= b)) != self.negate)
    }
}

/// Advance AT across unibyte BUFFER up to LIMIT while bytes match SET; returns
/// true when a non-matching byte or EOF stopped the scan.
fn skip_unibyte(
    buffer: &crate::bytes::ByteBuffer,
    set: &CharacterSet,
    syntax: Option<&dyn romacs_regex::SyntaxLookup>,
    tables: Option<&[CaseReader<'_>; 2]>,
    at: &mut usize,
    limit: usize,
    forward: bool,
) -> std::result::Result<bool, Fault> {
    while *at != limit {
        let chunk = if forward {
            let c = buffer.chunk_from(*at);
            &c[..c.len().min(limit - *at)]
        } else {
            let (c, _) = buffer.chunk_before(*at);
            &c[c.len().saturating_sub(*at - limit)..]
        };
        if chunk.is_empty() { return Ok(true); }
        if forward {
            for &byte in chunk {
                if !set.contains(u32::from(byte), false, syntax, tables)? { return Ok(true); }
                *at += 1;
            }
        } else {
            for &byte in chunk.iter().rev() {
                if !set.contains(u32::from(byte), false, syntax, tables)? { return Ok(true); }
                *at -= 1;
            }
        }
    }
    Ok(false)
}

impl Leaf<'_> {
    pub fn skip_characters(&mut self, string: Value, limit: Value, forward: bool) -> super::super::Out {
        let set = CharacterSet::parse(self.vm.str_view(string).ok_or_else(|| Fault::Wrong("stringp", string))?)?;
        let limit = if limit == Value::NIL { None } else if let Some(n) = self.bigint_value(limit) {
            Some(i64::try_from(&n).unwrap_or(if n.sign() == num_bigint::Sign::Minus { i64::MIN } else { i64::MAX }))
        } else {
            Some(match self.marker_position(limit) {
                Some(Some(n)) => n,
                Some(None) => return Err(Fault::Error("Marker does not point anywhere".into())),
                None => return Err(Fault::Wrong("integer-or-marker-p", limit)),
            })
        };
        let source = if set.classes != 0 { Some(self.vm.word_motion_syntax()?) } else { None };
        let tables = if set.upper || set.lower { Some([self.case_table(true)?, self.case_table(false)?]) } else { None };
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let (point, low, high) = self.point_extent()?;
        let start = (point - 1) as usize;
        let bound = (limit.unwrap_or(if forward { high } else { low }).clamp(low, high) - 1) as usize;
        // A quit stops the scan before point moves; a poll that does not
        // quit goes on from where the scan stopped.
        let mut at = start;
        loop {
            let syntax = source.clone().map(|source| crate::regexp::VmSyntax::new(self.vm, source));
            let syntax = syntax.as_ref().map(|s| s as &dyn romacs_regex::SyntaxLookup);
            let tables = tables.map(|tables| tables.map(|table| table.reader(self.vm)));
            // A chunk at a time, the probe asked between chunks: the scan of
            // a chunk checks nothing more than the unpolled scan did.
            let past = |at: usize| if forward { at >= bound } else { at <= bound };
            let mut ended = past(at);
            while !ended {
                let limit = if forward { bound.min(at + POLL) } else { bound.max(at.saturating_sub(POLL)) };
                match &self.vm.objects[index] {
                    data::Object::Buffer(buffer) => {
                        // A run of ASCII is a byte a character: read where it
                        // lies, chunk by chunk, up to the first byte the
                        // set refuses or that starts a wider character.
                        if let Some(ascii) = set.ascii {
                            let taken = |b: &u8| *b < 0x80 && ascii >> b & 1 == 1;
                            let mut byte = buffer.byte_of_char(CharOffset(at)).map_err(Fault::Error)?.0;
                            while at != limit {
                                let (run, whole) = if forward {
                                    let chunk = buffer.chunk_from(byte);
                                    let chunk = &chunk[..chunk.len().min(limit - at)];
                                    (chunk.iter().take_while(|b| taken(b)).count(), chunk.len())
                                } else {
                                    let (chunk, _) = buffer.chunk_before(byte);
                                    let chunk = &chunk[chunk.len().saturating_sub(at - limit)..];
                                    (chunk.iter().rev().take_while(|b| taken(b)).count(), chunk.len())
                                };
                                if forward { at += run; byte += run; } else { at -= run; byte -= run; }
                                if run < whole || whole == 0 { break; }
                            }
                        }
                        let store = buffer.store_text();
                        let mut cursor = buffer.body().cursor_mut();
                        while at != limit {
                            let character = if forward { at } else { at - 1 };
                            let Some(code) = cursor.char_at_char(store, character) else { ended = true; break; };
                            if !set.contains(code, true, syntax, tables.as_ref())? { ended = true; break; }
                            if forward { at += 1; } else { at -= 1; }
                        }
                    }
                    data::Object::ByteBuffer(buffer) => {
                        ended = skip_unibyte(buffer, &set, syntax, tables.as_ref(), &mut at, limit, forward)?;
                    }
                    _ => unreachable!("checked above"),
                }
                ended |= past(at);
                if !ended && self.vm.native_stop_due() { break; }
            }
            if ended { break; }
            self.native_poll()?;
        }
        let point = self.vm.text_at(index).map_err(Fault::Error)?.byte_of_char(CharOffset(at)).map_err(Fault::Error)?;
        self.vm.put_point(index, point)?;
        Value::integer(at as i64 - start as i64).map_err(Fault::Error)
    }
}

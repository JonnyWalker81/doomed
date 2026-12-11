//! Rust-side symbol keys for names that are not Unicode text.
//!
//! A symbol's name is a Lisp string. GNU's multibyte encoding also holds
//! raw-byte characters and characters beyond Unicode.
//! VM2 keys its symbol table, its read forms and its printer output by
//! Rust `String`s, so such a name is carried in them through an injective
//! escape: every Unicode scalar stands for itself except the noncharacter
//! U+FDD0, which is doubled; any other character is U+FDD0 followed by two
//! Plane 15 private-use characters holding its 22-bit code. Plain Unicode
//! names are therefore their own keys. A non-ASCII unibyte name has an
//! extra escape before the key of its bytes as raw-byte characters.
//! This keeps it distinct from a multibyte name with those characters.
//! Every place a name becomes Lisp
//! text again (`symbol-name', the printer's output) decodes the key, so
//! Lisp never sees the escape.

/// The escape: a noncharacter, reserved for internal use.
pub(crate) const ESC: char = '\u{fdd0}';
const PLANE15: u32 = 0xF_0000;
const UNIBYTE_MARKER: char = '\u{f0800}';
const UNIBYTE_PREFIX: &str = "\u{fdd0}\u{f0800}";

/// Distinguish a unibyte name from the multibyte spelling of its raw bytes.
pub(crate) fn unibyte_key(raw: &str) -> String {
    [UNIBYTE_PREFIX, raw].concat()
}

pub(crate) fn is_unibyte_key(key: &str) -> bool {
    key.starts_with(UNIBYTE_PREFIX)
}

/// The compiler's key text for a symbol named by a Lisp string.
pub(crate) fn from_name(name: crate::lstring::StrView<'_>) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if !name.multibyte && !name.bytes.is_ascii() {
        let mut key = String::from(UNIBYTE_PREFIX);
        for &byte in name.bytes {
            let code = u32::from(byte);
            push_char(&mut key, if byte.is_ascii() { code } else { crate::lstring::BYTE8_OFFSET + code });
        }
        return Cow::Owned(key);
    }
    if let Ok(text) = std::str::from_utf8(name.bytes) && !text.contains(ESC) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(from_internal(name.bytes))
}

/// Append internal character CODE to KEY.
pub(crate) fn push_char(key: &mut String, code: u32) {
    key_chars(code, |c| key.push(c));
}

/// Append internal character CODE to KEY, key text held as its UTF-8 bytes
/// (the reader's token): ASCII is one byte pushed.
#[inline]
pub(crate) fn push_char_bytes(key: &mut Vec<u8>, code: u32) {
    if code < 0x80 {
        key.push(code as u8);
    } else {
        key_chars(code, |c| key.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()));
    }
}

/// The key characters that stand for internal character CODE, given to PUT.
fn key_chars(code: u32, mut put: impl FnMut(char)) {
    match char::from_u32(code) {
        Some(ESC) => { put(ESC); put(ESC); }
        Some(c) => put(c),
        None => {
            put(ESC);
            put(char::from_u32(PLANE15 + (code >> 11)).unwrap());
            put(char::from_u32(PLANE15 + (code & 0x7ff)).unwrap());
        }
    }
}

/// TEXT made safe to join printer output, which is decoded as keys: a
/// genuine U+FDD0 doubled, everything else as it is.
pub(crate) fn escape_text(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains(ESC) { text.replace(ESC, "\u{fdd0}\u{fdd0}").into() } else { text.into() }
}

/// The key of a name given as internal multibyte BYTES.
pub(crate) fn from_internal(bytes: &[u8]) -> String {
    let mut key = String::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let (code, width) = crate::lstring::string_char(&bytes[at..]);
        push_char(&mut key, code);
        at += width;
    }
    key
}

/// The internal multibyte bytes KEY stands for, or None when KEY is plain
/// Unicode text (its own bytes).
pub(crate) fn to_internal(key: &str) -> Option<Vec<u8>> {
    if !key.contains(ESC) { return None; }
    let mut out = Vec::with_capacity(key.len());
    let mut chars = key.chars().peekable();
    let mut buf = [0u8; 5];
    while let Some(c) = chars.next() {
        let code = if c != ESC { u32::from(c) } else {
            match chars.peek().copied() {
                Some(ESC) => { chars.next(); u32::from(ESC) }
                // Printing a unibyte name emits its bytes as raw-byte characters.
                Some(UNIBYTE_MARKER) => { chars.next(); continue; }
                Some(hi) if (PLANE15..PLANE15 + 0x800).contains(&u32::from(hi)) => {
                    chars.next();
                    let lo = chars.next().map_or(0, u32::from).wrapping_sub(PLANE15) & 0x7ff;
                    ((u32::from(hi) - PLANE15) << 11) | lo
                }
                // A lone escape is a genuine U+FDD0 from text no key wrote.
                _ => u32::from(ESC),
            }
        };
        let n = crate::lstring::char_string(code.min(crate::lstring::MAX_CHAR), &mut buf);
        out.extend_from_slice(&buf[..n]);
    }
    Some(out)
}

/// F of the name KEY stands for: KEY itself,
/// where it lies, when it holds no escape (any ASCII key, one character a
/// byte, and nearly every other), else the name decoded into a copy.
pub(crate) fn with_name<R>(key: &str, f: impl FnOnce(crate::lstring::StrView<'_>) -> R) -> R {
    use crate::lstring::StrView;
    if key.is_ascii() {
        return f(StrView { bytes: key.as_bytes(), chars: key.len(), multibyte: true });
    }
    match to_internal(key) {
        None => f(StrView { bytes: key.as_bytes(), chars: key.chars().count(), multibyte: true }),
        Some(bytes) => {
            let view = StrView { bytes: &bytes, chars: 0, multibyte: true };
            let view = StrView { chars: view.chars().count(), ..view };
            if is_unibyte_key(key) {
                let bytes = crate::lstring::unibyte_octets(view, || false).expect("no poll stops the conversion");
                f(StrView { bytes: &bytes, chars: bytes.len(), multibyte: false })
            } else {
                f(view)
            }
        }
    }
}

impl crate::Vm {
    /// Printer output TEXT as a Lisp string: the characters escaped symbol
    /// names carried decoded, otherwise the text as the printer's callers
    /// always made it.
    pub(crate) fn printed_value(&mut self, text: &str) -> crate::Value {
        match to_internal(text) {
            Some(internal) => self.make_lisp_string(internal, true),
            None => self.allocate_object(crate::data::Object::String(Box::new(crate::data::LispString::new(text)))),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn keys_round_trip_every_kind_of_character() {
        for codes in [vec![114, 97, 119, 0x3f_ffff], vec![0xfdd0, 0xf0800, 0x41], vec![0x11_4019, 0xd800], vec![0xfdd0, 0xfdd0]] {
            let mut internal = Vec::new();
            let mut key = String::new();
            for &c in &codes {
                let mut b = [0; 5];
                let n = crate::lstring::char_string(c, &mut b);
                internal.extend_from_slice(&b[..n]);
                super::push_char(&mut key, c);
            }
            assert_eq!(super::from_internal(&internal), key);
            assert_eq!(super::to_internal(&key).unwrap_or_else(|| key.as_bytes().to_vec()), internal, "{codes:x?}");
        }
        assert_eq!(super::from_internal("abc".as_bytes()), "abc");
        assert_eq!(super::to_internal("abc"), None);
    }
}

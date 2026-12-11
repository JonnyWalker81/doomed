//! Pull events for one JSON value. The state never borrows the input.

use std::fmt;

/// How to handle an escaped surrogate without its matching half.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Surrogates {
    #[default]
    Strict,
    /// Mark the string for a consumer that will replace lone escapes.
    Repair,
}

/// Properties of a quoted key or string value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StringFlags {
    pub escaped: bool,
    pub repair: bool,
}

/// Number token syntax. The consumer decides what its values can hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberKind {
    Integer,
    Float,
}

/// A container delimiter, member name or scalar value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    ObjectStart,
    ObjectEnd,
    ArrayStart,
    ArrayEnd,
    Key(StringFlags),
    String(StringFlags),
    Number(NumberKind),
    True,
    False,
    Null,
}

/// One token, with a byte range into the original input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: EventKind,
    pub start: usize,
    pub end: usize,
}

/// JSON scan or consumer refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Eof,
    Syntax,
    Trailing,
    Utf8,
    Escape,
    Surrogate,
    Depth,
    /// A consumer cannot represent the number. The scanner permits it.
    NumberRange,
}

/// Error and byte cursor after the bytes consumed, as in GNU json.c.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub position: usize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JSON {:?} at byte {}", self.kind, self.position)
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy)]
enum Container {
    Array,
    Object,
}

impl Container {
    fn close(self) -> u8 {
        match self {
            Self::Array => b']',
            Self::Object => b'}',
        }
    }

    fn end(self) -> EventKind {
        match self {
            Self::Array => EventKind::ArrayEnd,
            Self::Object => EventKind::ObjectEnd,
        }
    }

    fn item(self) -> Phase {
        match self {
            Self::Array => Phase::Value,
            Self::Object => Phase::Key,
        }
    }
}

const INLINE_DEPTH: usize = 16;

/// One byte per level, with the first 16 levels stored in the scanner.
struct Stack {
    inline: [Container; INLINE_DEPTH],
    overflow: Vec<Container>,
    len: usize,
}

impl Stack {
    fn push(&mut self, container: Container) {
        if let Some(slot) = self.inline.get_mut(self.len) {
            *slot = container;
        } else {
            self.overflow.push(container);
        }
        self.len += 1;
    }

    fn top(&self) -> Option<Container> {
        self.overflow
            .last()
            .copied()
            .or_else(|| self.len.checked_sub(1).map(|i| self.inline[i]))
    }

    fn pop(&mut self) {
        if self.len > INLINE_DEPTH {
            self.overflow.pop();
        }
        self.len -= 1;
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Value,
    Key,
    Colon,
    AfterValue,
    EmptyEnd(Container),
    Done,
    Failed(ErrorKind),
}

/// Position and nesting for a single JSON value.
///
/// Each call can borrow the same bytes from a different address. An empty
/// array or object costs no nesting budget. Up to 16 open nonempty
/// containers fit inline, so ordinary lines require no heap allocation.
pub struct Scanner {
    at: usize,
    depth: usize,
    stack: Stack,
    phase: Phase,
    surrogates: Surrogates,
}

impl Scanner {
    /// Start at byte zero with strict surrogate handling.
    pub fn new(depth: usize) -> Self {
        Self::with_surrogates(depth, Surrogates::Strict)
    }

    /// Start with the given limit on nested nonempty containers.
    pub(crate) fn with_surrogates(depth: usize, surrogates: Surrogates) -> Self {
        Self {
            at: 0,
            depth,
            stack: Stack {
                inline: [Container::Array; INLINE_DEPTH],
                overflow: Vec::new(),
                len: 0,
            },
            phase: Phase::Value,
            surrogates,
        }
    }

    /// The consumed byte count. After the last event this is the prefix end.
    pub fn position(&self) -> usize {
        self.at
    }

    /// Read one token, or finish the prefix without consuming its suffix.
    pub fn next(&mut self, input: &[u8]) -> Result<Option<Event>, Error> {
        let mut cursor = Cursor { input, at: self.at };
        let event = self.event(&mut cursor);
        self.at = cursor.at;
        event.map_err(|kind| self.fail(kind))
    }

    /// Require exactly one value followed by JSON whitespace.
    pub fn finish(&mut self, input: &[u8]) -> Result<(), Error> {
        while self.next(input)?.is_some() {}
        let mut cursor = Cursor { input, at: self.at };
        cursor.skip_space();
        if cursor.byte().is_some() {
            self.at = cursor.at;
            return Err(self.fail(ErrorKind::Trailing));
        }
        self.at = cursor.at;
        Ok(())
    }

    fn fail(&mut self, kind: ErrorKind) -> Error {
        self.phase = Phase::Failed(kind);
        Error {
            kind,
            position: self.at,
        }
    }

    fn event(&mut self, cursor: &mut Cursor<'_>) -> Result<Option<Event>, ErrorKind> {
        loop {
            match self.phase {
                Phase::Done => return Ok(None),
                Phase::Failed(kind) => return Err(kind),
                Phase::Value => return self.value(cursor).map(Some),
                Phase::Key => return self.key(cursor).map(Some),
                Phase::Colon => {
                    cursor.skip_space();
                    cursor.require(b':')?;
                    self.phase = Phase::Value;
                }
                Phase::AfterValue => {
                    if let Some(event) = self.follow(cursor)? {
                        return Ok(Some(event));
                    }
                }
                Phase::EmptyEnd(container) => {
                    let start = cursor.at;
                    cursor.require(container.close())?;
                    self.value_done();
                    return Ok(Some(Event {
                        kind: container.end(),
                        start,
                        end: cursor.at,
                    }));
                }
            }
        }
    }

    fn value(&mut self, cursor: &mut Cursor<'_>) -> Result<Event, ErrorKind> {
        cursor.skip_space();
        let start = cursor.at;
        let kind = match cursor.take()? {
            b'{' => return self.open(cursor, start, Container::Object, EventKind::ObjectStart),
            b'[' => return self.open(cursor, start, Container::Array, EventKind::ArrayStart),
            b'"' => EventKind::String(cursor.string(self.surrogates)?),
            b'n' => cursor.literal(b"ull", EventKind::Null)?,
            b't' => cursor.literal(b"rue", EventKind::True)?,
            b'f' => cursor.literal(b"alse", EventKind::False)?,
            digit @ (b'-' | b'0'..=b'9') => EventKind::Number(cursor.number(digit)?),
            _ => return Err(ErrorKind::Syntax),
        };
        self.value_done();
        Ok(Event {
            kind,
            start,
            end: cursor.at,
        })
    }

    fn open(
        &mut self,
        cursor: &mut Cursor<'_>,
        start: usize,
        container: Container,
        kind: EventKind,
    ) -> Result<Event, ErrorKind> {
        cursor.skip_space();
        let next = cursor.peek().ok_or(ErrorKind::Eof)?;
        if next == container.close() {
            self.phase = Phase::EmptyEnd(container);
        } else {
            if self.stack.len == self.depth {
                cursor.at += 1;
                return Err(ErrorKind::Depth);
            }
            self.stack.push(container);
            self.phase = container.item();
        }
        Ok(Event {
            kind,
            start,
            end: start + 1,
        })
    }

    fn key(&mut self, cursor: &mut Cursor<'_>) -> Result<Event, ErrorKind> {
        cursor.skip_space();
        let start = cursor.at;
        cursor.require(b'"')?;
        let flags = cursor.string(self.surrogates)?;
        self.phase = Phase::Colon;
        Ok(Event {
            kind: EventKind::Key(flags),
            start,
            end: cursor.at,
        })
    }

    fn follow(&mut self, cursor: &mut Cursor<'_>) -> Result<Option<Event>, ErrorKind> {
        let Some(container) = self.stack.top() else {
            return Err(ErrorKind::Syntax);
        };
        cursor.skip_space();
        let start = cursor.at;
        let next = cursor.take()?;
        if next == container.close() {
            self.stack.pop();
            self.value_done();
            Ok(Some(Event {
                kind: container.end(),
                start,
                end: cursor.at,
            }))
        } else if next == b',' {
            self.phase = container.item();
            Ok(None)
        } else {
            Err(ErrorKind::Syntax)
        }
    }

    fn value_done(&mut self) {
        self.phase = if self.stack.len == 0 {
            Phase::Done
        } else {
            Phase::AfterValue
        };
    }
}

/// A cursor exists only for the duration of a borrow.
pub(crate) struct Cursor<'a> {
    pub(crate) input: &'a [u8],
    pub(crate) at: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.input.get(self.at).copied()
    }

    fn byte(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.at += 1;
        Some(byte)
    }

    fn take(&mut self) -> Result<u8, ErrorKind> {
        self.byte().ok_or(ErrorKind::Eof)
    }

    fn require(&mut self, expected: u8) -> Result<(), ErrorKind> {
        if self.take()? == expected {
            Ok(())
        } else {
            Err(ErrorKind::Syntax)
        }
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\t' | b'\r')) {
            self.at += 1;
        }
    }

    fn literal(&mut self, rest: &[u8], kind: EventKind) -> Result<EventKind, ErrorKind> {
        for &expected in rest {
            if self.byte() != Some(expected) {
                return Err(ErrorKind::Syntax);
            }
        }
        if self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            self.at += 1;
            return Err(ErrorKind::Syntax);
        }
        Ok(kind)
    }

    fn digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.at += 1;
        }
    }

    fn digit(&mut self) -> Result<u8, ErrorKind> {
        let digit = self.take()?;
        if digit.is_ascii_digit() {
            Ok(digit)
        } else {
            Err(ErrorKind::Syntax)
        }
    }

    fn number(&mut self, first: u8) -> Result<NumberKind, ErrorKind> {
        let digit = if first == b'-' { self.digit()? } else { first };
        if digit != b'0' {
            self.digits();
        }
        let fraction = self.peek() == Some(b'.');
        if fraction {
            self.at += 1;
            self.digit()?;
            self.digits();
        }
        let exponent = matches!(self.peek(), Some(b'e' | b'E'));
        if exponent {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            self.digit()?;
            self.digits();
        }
        Ok(if fraction || exponent {
            NumberKind::Float
        } else {
            NumberKind::Integer
        })
    }

    fn string(&mut self, policy: Surrogates) -> Result<StringFlags, ErrorKind> {
        let mut flags = StringFlags::default();
        loop {
            self.at += plain_len(&self.input[self.at..]);
            match self.take()? {
                b'"' => return Ok(flags),
                b'\\' => {
                    flags.escaped = true;
                    let (_, repair) = self.escape(policy)?;
                    flags.repair |= repair;
                }
                c @ 0x80..=0xff => self.utf8(c)?,
                _ => return Err(ErrorKind::Syntax),
            }
        }
    }

    fn utf8(&mut self, first: u8) -> Result<(), ErrorKind> {
        let second = self.take()?;
        if !continuation(second) || first < 0xc2 {
            return Err(ErrorKind::Utf8);
        }
        let valid = match first {
            0xc2..=0xdf => true,
            0xe0..=0xef => {
                continuation(self.take()?)
                    && match first {
                        0xe0 => second >= 0xa0,
                        0xed => second < 0xa0,
                        _ => true,
                    }
            }
            0xf0..=0xf7 => {
                // GNU reads both bytes before deciding whether either is valid.
                let third = self.take()?;
                let fourth = self.take()?;
                continuation(third)
                    && continuation(fourth)
                    && match first {
                        0xf0 => second >= 0x90,
                        0xf4 => second < 0x90,
                        n => n < 0xf4,
                    }
            }
            _ => false,
        };
        if valid { Ok(()) } else { Err(ErrorKind::Utf8) }
    }

    /// Read after a backslash. The result includes a literal replacement
    /// character only when this escape was a lone surrogate.
    pub(crate) fn escape(&mut self, policy: Surrogates) -> Result<(char, bool), ErrorKind> {
        let value = match self.take()? {
            b @ (b'"' | b'\\' | b'/') => b,
            b'b' => 8,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'u' => return self.unicode_escape(policy),
            _ => return Err(ErrorKind::Escape),
        };
        Ok((char::from(value), false))
    }

    fn unicode(&mut self) -> Result<u32, ErrorKind> {
        let mut value = 0;
        for _ in 0..4 {
            let digit = char::from(self.take()?)
                .to_digit(16)
                .ok_or(ErrorKind::Escape)?;
            value = value << 4 | digit;
        }
        Ok(value)
    }

    fn unicode_escape(&mut self, policy: Surrogates) -> Result<(char, bool), ErrorKind> {
        let mut value = self.unicode()?;
        if (0xd800..0xdc00).contains(&value)
            && let Some(low) = self.low_surrogate(policy)?
        {
            value = 0x10000 + ((value - 0xd800) << 10) + low - 0xdc00;
        }
        if let Some(scalar) = char::from_u32(value) {
            return Ok((scalar, false));
        }
        match policy {
            Surrogates::Strict => Err(ErrorKind::Surrogate),
            Surrogates::Repair => Ok((char::REPLACEMENT_CHARACTER, true)),
        }
    }

    fn low_surrogate(&mut self, policy: Surrogates) -> Result<Option<u32>, ErrorKind> {
        let after_high = self.at;
        if policy == Surrogates::Strict {
            if self.take()? != b'\\' || self.take()? != b'u' {
                return Err(ErrorKind::Surrogate);
            }
        } else if self.input[self.at..].starts_with(b"\\u") {
            self.at += 2;
        } else {
            return Ok(None);
        }

        let low = self.unicode()?;
        if (0xdc00..0xe000).contains(&low) {
            Ok(Some(low))
        } else if policy == Surrogates::Repair {
            self.at = after_high;
            Ok(None)
        } else {
            Err(ErrorKind::Surrogate)
        }
    }
}

fn continuation(byte: u8) -> bool {
    byte & 0xc0 == 0x80
}

fn plain_len(bytes: &[u8]) -> usize {
    let (words, tail) = bytes.as_chunks::<8>();
    for (index, &word) in words.iter().enumerate() {
        if has_special(u64::from_ne_bytes(word)) {
            return index * 8 + plain_bytes(&word);
        }
    }
    words.len() * 8 + plain_bytes(tail)
}

fn plain_bytes(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|&c| !(0x20..=0x7f).contains(&c) || matches!(c, b'"' | b'\\'))
        .unwrap_or(bytes.len())
}

/// Detect a non-ASCII byte, an ASCII control, a quote or a backslash.
fn has_special(word: u64) -> bool {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    const ONES: u64 = 0x0101_0101_0101_0101;
    let control = word.wrapping_sub(0x2020_2020_2020_2020) & !word;
    let quote = word ^ 0x2222_2222_2222_2222;
    let slash = word ^ 0x5c5c_5c5c_5c5c_5c5c;
    ((word | control | (quote.wrapping_sub(ONES) & !quote) | (slash.wrapping_sub(ONES) & !slash))
        & HIGH)
        != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_mode_marks_only_the_lone_surrogates() {
        let input = br#"{"\ud800": ["a\ud800x", "\udc00", "\uD83D\uDE00", "plain"]}"#;
        let mut scanner = Scanner::with_surrogates(2, Surrogates::Repair);
        let mut flags = Vec::new();
        while let Some(event) = scanner.next(input).unwrap() {
            if let EventKind::Key(info) | EventKind::String(info) = event.kind {
                flags.push((info.escaped, info.repair));
            }
        }
        assert_eq!(flags, [(true, true), (true, true), (true, true), (true, false), (false, false)]);
        let invalid = br#""\uD800\u00G0""#;
        let mut scanner = Scanner::with_surrogates(0, Surrogates::Repair);
        assert_eq!(scanner.next(invalid), Err(Error { kind: ErrorKind::Escape, position: 12 }));
    }
}

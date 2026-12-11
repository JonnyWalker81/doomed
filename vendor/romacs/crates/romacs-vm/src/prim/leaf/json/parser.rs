//! Build Lisp values from the shared scanner without holding a heap borrow
//! across allocation. A leaf cannot collect or enter Lisp, so its temporary
//! values remain valid until it returns, including across native quit polls.
use super::{ArrayType, Config, Fault, Leaf, ObjectType, Parsed};
use crate::{Value, Vm, data};
use romacs_json::scanner::{Error, ErrorKind, Event, EventKind, NumberKind, Scanner};
use std::hash::BuildHasher;
use std::ops::Range;

/// A string or the accessible suffix of a buffer.
pub(super) enum Input {
    String(Value),
    Buffer(Vec<u8>),
}

impl Input {
    fn bytes<'a>(&'a self, vm: &'a Vm) -> Option<&'a [u8]> {
        match self {
            Self::String(value) => match vm.object_if(*value) {
                Some(data::Object::String(text) | data::Object::RawString(text)) => {
                    Some(text.bytes())
                }
                Some(data::Object::Bytes(bytes)) => Some(bytes),
                _ => None,
            },
            Self::Buffer(bytes) => Some(bytes),
        }
    }

    fn slice<'a>(&'a self, vm: &'a Vm, span: Range<usize>) -> Option<&'a [u8]> {
        self.bytes(vm)?.get(span)
    }
}

type Scanned<T> = std::result::Result<T, Error>;

fn syntax(position: usize) -> Error {
    Error {
        kind: ErrorKind::Syntax,
        position,
    }
}

fn count_value(cx: &mut Leaf<'_>, count: usize) -> Value {
    i64::try_from(count)
        .ok()
        .and_then(Value::fixnum)
        .unwrap_or_else(|| cx.bigint(num_bigint::BigInt::from(count)))
}

fn quoted_span(event: Event) -> Range<usize> {
    event.start.saturating_add(1)..event.end.saturating_sub(1)
}

/// Only symbols can be shared this way. Hash table keys are independently
/// allocated mutable Lisp strings. Memoize the raw spelling by span, with a
/// byte comparison on every hit; alternate spellings intern the same symbol.
#[derive(Default)]
struct Keys {
    seed: foldhash::fast::RandomState,
    symbols: crate::HashMap<u64, (Range<usize>, Value)>,
    name: Vec<u8>,
}

struct Parser<'l, 'a> {
    cx: &'l mut Leaf<'a>,
    input: Input,
    multibyte: bool,
    conf: Config,
    scanner: Scanner,
    values: Vec<Value>,
    containers: Vec<usize>,
    keys: Keys,
}

impl Parser<'_, '_> {
    /// json_signal_error: (ERROR LINE nil POSITION) at the cursor the
    /// scanner reached. A multibyte caller's position counts characters.
    fn fail(&mut self, Error { kind, position }: Error) -> Fault {
        let name = match kind {
            ErrorKind::Eof => "json-end-of-file",
            ErrorKind::Syntax => "json-parse-error",
            ErrorKind::Trailing => "json-trailing-content",
            ErrorKind::Utf8 => "json-utf8-decode-error",
            ErrorKind::Escape => "json-escape-sequence-error",
            ErrorKind::Surrogate => "json-invalid-surrogate-error",
            ErrorKind::Depth => "json-object-too-deep",
            ErrorKind::NumberRange => "json-number-out-of-range-error",
        };
        let before = self
            .input
            .bytes(self.cx.vm)
            .map_or(&[][..], |bytes| &bytes[..position.min(bytes.len())]);
        let line = before.iter().filter(|&&c| c == b'\n').count() + 1;
        let position = if self.multibyte {
            before.iter().filter(|&&c| c & 0xc0 != 0x80).count()
        } else {
            before.len()
        };
        let condition = self.cx.intern(name);
        let line = count_value(self.cx, line);
        let position = count_value(self.cx, position);
        let data = self.cx.cons(position, Value::NIL);
        let data = self.cx.cons(Value::NIL, data);
        Fault::Signal(condition, self.cx.cons(line, data))
    }

    fn string(&mut self, event: Event, escaped: bool) -> Scanned<Value> {
        let span = quoted_span(event);
        let start = span.start;
        let inside = self
            .input
            .slice(self.cx.vm, span)
            .ok_or_else(|| syntax(event.end))?;
        let mut bytes = Vec::with_capacity(inside.len());
        copy_string(inside, escaped, start, &mut bytes)?;
        Ok(self.cx.make_string(bytes, true))
    }

    fn key(&mut self, event: Event, escaped: bool) -> Scanned<Value> {
        if self.conf.object == ObjectType::HashTable {
            return self.string(event, escaped);
        }
        let span = quoted_span(event);
        let input = self
            .input
            .bytes(self.cx.vm)
            .ok_or_else(|| syntax(event.end))?;
        let raw = input.get(span.clone()).ok_or_else(|| syntax(event.end))?;
        let hash = self.keys.seed.hash_one(raw);
        if let Some((old, symbol)) = self.keys.symbols.get(&hash)
            && input.get(old.clone()) == Some(raw)
        {
            return Ok(*symbol);
        }
        self.keys.name.clear();
        if self.conf.object == ObjectType::Plist {
            self.keys.name.push(b':');
        }
        copy_string(raw, escaped, span.start, &mut self.keys.name)?;
        let name = std::str::from_utf8(&self.keys.name).map_err(|_| syntax(event.end))?;
        let symbol = self.cx.intern(name);
        self.keys.symbols.insert(hash, (span, symbol));
        Ok(symbol)
    }

    fn number(&mut self, event: Event, kind: NumberKind) -> Scanned<Value> {
        let bytes = self
            .input
            .slice(self.cx.vm, event.start..event.end)
            .ok_or_else(|| syntax(event.end))?;
        if kind == NumberKind::Integer {
            if let Some(value) = fixnum(bytes) {
                return Ok(value);
            }
            let integer =
                num_bigint::BigInt::parse_bytes(bytes, 10).ok_or_else(|| syntax(event.end))?;
            return Ok(self.cx.bigint(integer));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| syntax(event.end))?;
        let value: f64 = text.parse().map_err(|_| syntax(event.end))?;
        if !value.is_finite() {
            return Err(Error {
                kind: ErrorKind::NumberRange,
                position: event.end,
            });
        }
        Ok(self.cx.float(value))
    }

    fn array(&mut self, start: usize) -> Value {
        match self.conf.array {
            ArrayType::Array if start == self.values.len() => self.cx.json_empty_vector(),
            ArrayType::Array => self.cx.vector(&self.values[start..]),
            ArrayType::List => self.values[start..]
                .iter()
                .rev()
                .fold(Value::NIL, |tail, &item| self.cx.cons(item, tail)),
        }
    }

    fn object(&mut self, start: usize, position: usize) -> Scanned<Value> {
        let (members, rest) = self.values[start..].as_chunks::<2>();
        if !rest.is_empty() {
            return Err(syntax(position));
        }
        Ok(match self.conf.object {
            ObjectType::HashTable => {
                let table = self
                    .cx
                    .vm
                    .table_from_json(members)
                    .map_err(|_| syntax(position))?;
                self.cx
                    .vm
                    .allocate_object(data::Object::HashTable(Box::new(table)))
            }
            ObjectType::Alist => members
                .iter()
                .rev()
                .fold(Value::NIL, |tail, &[key, value]| {
                    let pair = self.cx.cons(key, value);
                    self.cx.cons(pair, tail)
                }),
            ObjectType::Plist => members
                .iter()
                .rev()
                .fold(Value::NIL, |tail, &[key, value]| {
                    let tail = self.cx.cons(value, tail);
                    self.cx.cons(key, tail)
                }),
        })
    }

    fn add(&mut self, event: Event) -> Scanned<()> {
        let value = match event.kind {
            EventKind::ArrayStart | EventKind::ObjectStart => {
                self.containers.push(self.values.len());
                return Ok(());
            }
            EventKind::ArrayEnd | EventKind::ObjectEnd => {
                let start = self
                    .containers
                    .pop()
                    .filter(|&start| start <= self.values.len())
                    .ok_or_else(|| syntax(event.end))?;
                let result = if event.kind == EventKind::ArrayEnd {
                    self.array(start)
                } else {
                    self.object(start, event.end)?
                };
                self.values.truncate(start);
                result
            }
            EventKind::Key(flags) => self.key(event, flags.escaped)?,
            EventKind::String(flags) => self.string(event, flags.escaped)?,
            EventKind::Number(kind) => self.number(event, kind)?,
            EventKind::True => Value::TRUE,
            EventKind::False => self.conf.false_,
            EventKind::Null => self.conf.null,
        };
        self.values.push(value);
        Ok(())
    }

    fn advance(&mut self) -> Scanned<bool> {
        let input = self
            .input
            .bytes(self.cx.vm)
            .ok_or_else(|| syntax(self.scanner.position()))?;
        let Some(event) = self.scanner.next(input)? else {
            return Ok(false);
        };
        self.add(event)?;
        Ok(true)
    }

    fn finish(&mut self, whole: bool) -> Scanned<(Value, usize)> {
        if whole {
            let input = self
                .input
                .bytes(self.cx.vm)
                .ok_or_else(|| syntax(self.scanner.position()))?;
            self.scanner.finish(input)?;
        }
        let position = self.scanner.position();
        match self.values.as_slice() {
            [value] if self.containers.is_empty() => Ok((*value, position)),
            _ => Err(syntax(position)),
        }
    }

    fn parse(&mut self, whole: bool) -> Parsed<(Value, usize)> {
        let mut steps = super::super::quit_poll::Steps::default();
        loop {
            if steps.tick() {
                self.cx.native_poll()?;
            }
            if !self.advance().map_err(|error| self.fail(error))? {
                return self.finish(whole).map_err(|error| self.fail(error));
            }
        }
    }
}

fn copy_string(inside: &[u8], escaped: bool, start: usize, output: &mut Vec<u8>) -> Scanned<()> {
    if escaped {
        romacs_json::strings::decode_string(inside, output)
            .map_err(|error| syntax(start.saturating_add(error.position)))?;
    } else {
        output.extend_from_slice(inside);
    }
    Ok(())
}

fn fixnum(bytes: &[u8]) -> Option<Value> {
    let (negative, digits) = bytes
        .strip_prefix(b"-")
        .map_or((false, bytes), |digits| (true, digits));
    if digits.is_empty() {
        return None;
    }
    let mut n: i64 = 0;
    for &digit in digits {
        let digit = digit.wrapping_sub(b'0');
        if digit > 9 {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(i64::from(digit))?;
    }
    Value::fixnum(if negative { -n } else { n })
}

pub(super) fn parse(
    cx: &mut Leaf<'_>,
    input: Input,
    multibyte: bool,
    conf: Config,
    whole: bool,
) -> Parsed<(Value, usize)> {
    Parser {
        cx,
        input,
        multibyte,
        conf,
        scanner: Scanner::new(10_000),
        values: Vec::with_capacity(16),
        containers: Vec::new(),
        keys: Keys::default(),
    }
    .parse(whole)
}

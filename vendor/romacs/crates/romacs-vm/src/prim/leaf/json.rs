//! json.c: JSON serialization to UTF-8 and strict parsing from GNU's internal
//! encoding. The parser keeps nesting on an explicit stack, so its 10000-level
//! limit cannot exhaust the native one.
use super::*;
mod parser;
use parser::Input;

#[derive(Clone, Copy, PartialEq)]
enum ObjectType { HashTable, Alist, Plist }

#[derive(Clone, Copy, PartialEq)]
enum ArrayType { Array, List }

/// struct json_configuration.
#[derive(Clone, Copy)]
struct Config { object: ObjectType, array: ArrayType, null: Value, false_: Value }

/// json.c json_plain_char: printable ASCII and DEL, except `"` and `\`.
fn plain(c: u8) -> bool {
    (0x20..=0x7f).contains(&c) && c != b'"' && c != b'\\'
}

fn plain_len(bytes: &[u8]) -> usize {
    bytes.iter().position(|&c| !plain(c)).unwrap_or(bytes.len())
}

/// json_out_string: STRING's internal BYTES from SKIP, quoted and escaped;
/// None when they are not Unicode text.
fn out_string(out: &mut Vec<u8>, bytes: &[u8], multibyte: bool, skip: usize) -> Option<()> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push(b'"');
    let mut p = skip;
    while p < bytes.len() {
        let end = p + plain_len(&bytes[p..]);
        out.extend_from_slice(&bytes[p..end]);
        p = end;
        if p == bytes.len() { break; }
        let c = bytes[p];
        if c > 0x7f {
            if !multibyte || c <= 0xc1 { return None; }
            let n = match c {
                ..=0xdf => 2,
                ..=0xef => {
                    let v = (u32::from(c & 0x0f) << 12) | (u32::from(bytes[p + 1] & 0x3f) << 6) | u32::from(bytes[p + 2] & 0x3f);
                    if (0xd800..=0xdfff).contains(&v) { return None; }
                    3
                }
                ..=0xf7 => {
                    let v = (u32::from(c & 0x07) << 18) | (u32::from(bytes[p + 1] & 0x3f) << 12)
                        | (u32::from(bytes[p + 2] & 0x3f) << 6) | u32::from(bytes[p + 3] & 0x3f);
                    if v > 0x10ffff { return None; }
                    4
                }
                _ => return None,
            };
            out.extend_from_slice(&bytes[p..p + n]);
            p += n;
            continue;
        }
        out.push(b'\\');
        match c {
            b'"' | b'\\' => out.push(c),
            0x08 => out.push(b'b'),
            b'\t' => out.push(b't'),
            b'\n' => out.push(b'n'),
            0x0c => out.push(b'f'),
            b'\r' => out.push(b'r'),
            _ => out.extend_from_slice(&[b'u', b'0', b'0', HEX[usize::from(c >> 4)], HEX[usize::from(c & 0xf)]]),
        }
        p += 1;
    }
    out.push(b'"');
    Some(())
}

fn out_fixnum(out: &mut Vec<u8>, n: i64) {
    let mut digits = [0; 20];
    let mut at = digits.len();
    let mut magnitude = n.unsigned_abs();
    loop {
        at -= 1;
        digits[at] = b'0' + (magnitude % 10) as u8;
        magnitude /= 10;
        if magnitude == 0 { break; }
    }
    if n < 0 {
        at -= 1;
        digits[at] = b'-';
    }
    out.extend_from_slice(&digits[at..]);
}

/// The serializer's nesting budget left, and its values written, for the
/// quit poll.
struct Nest { depth: i32, steps: super::quit_poll::Steps }

/// Most JSON objects have a handful of fields. Keep their seen keys on the
/// stack, with a hash set for wider objects so duplicate detection stays linear.
#[derive(Default)]
struct SeenKeys {
    small: [u64; 8],
    used: usize,
    wide: Option<crate::HashSet<u64>>,
}

impl SeenKeys {
    fn insert(&mut self, key: Value) -> bool {
        if let Some(wide) = &mut self.wide {
            return wide.insert(key.0);
        }
        if self.small[..self.used].contains(&key.0) {
            return false;
        }
        if let Some(slot) = self.small.get_mut(self.used) {
            *slot = key.0;
            self.used += 1;
        } else {
            let mut wide: crate::HashSet<_> = self.small.into_iter().collect();
            wide.insert(key.0);
            self.wide = Some(wide);
        }
        true
    }
}

type Parsed<T> = std::result::Result<T, Fault>;

impl Leaf<'_> {
    /// json_parse_args: keyword/value pairs, the first occurrence winning.
    fn json_config(&mut self, args: &[Value], object_types: bool) -> std::result::Result<Config, Fault> {
        let (null, false_) = (self.vm.known_symbol(Known::KeyNull), self.vm.known_symbol(Known::KeyFalse));
        let mut conf = Config { object: ObjectType::HashTable, array: ArrayType::Array, null, false_ };
        if args.len() % 2 != 0 {
            let list = args.iter().rev().fold(Value::NIL, |tail, &v| self.cons(v, tail));
            return Err(Fault::Wrong("plistp", list));
        }
        let choice = |cx: &mut Self, message: &str, value: Value| {
            let error = cx.intern("error");
            let message = cx.string(message);
            let data = cx.cons(value, Value::NIL);
            Fault::Signal(error, cx.cons(message, data))
        };
        for pair in args.chunks(2).rev() {
            let (key, value) = (pair[0], pair[1]);
            if object_types && key == self.intern(":object-type") {
                conf.object = if value == self.intern("hash-table") { ObjectType::HashTable }
                    else if value == self.intern("alist") { ObjectType::Alist }
                    else if value == self.intern("plist") { ObjectType::Plist }
                    else { return Err(choice(self, "One of hash-table, alist or plist should be specified", value)) };
            } else if object_types && key == self.intern(":array-type") {
                conf.array = if value == self.intern("array") { ArrayType::Array }
                    else if value == self.intern("list") { ArrayType::List }
                    else { return Err(choice(self, "One of array or list should be specified", value)) };
            } else if key == self.intern(":null-object") {
                conf.null = value;
            } else if key == self.intern(":false-object") {
                conf.false_ = value;
            } else if object_types {
                return Err(choice(self, "One of :object-type, :array-type, :null-object or :false-object should be specified", value));
            } else {
                return Err(choice(self, "One of :null-object or :false-object should be specified", value));
            }
        }
        Ok(conf)
    }

    /// json_out_nest: at most 50 open containers.
    fn json_nest(Nest { depth, .. }: &mut Nest) -> std::result::Result<(), Fault> {
        *depth -= 1;
        if *depth < 0 { return Err(Fault::Error("Maximum JSON serialization depth exceeded".into())); }
        Ok(())
    }

    fn json_out_string(&self, out: &mut Vec<u8>, string: Value, skip: usize) -> std::result::Result<(), Fault> {
        let view = self.vm.str_view(string).ok_or_else(|| Fault::Wrong("stringp", string))?;
        out_string(out, view.bytes(), view.is_multibyte(), skip).ok_or_else(|| Fault::Wrong("json-value-p", string))
    }

    /// json_out_something.
    fn json_out(&mut self, out: &mut Vec<u8>, depth: &mut Nest, conf: &Config, v: Value) -> std::result::Result<(), Fault> {
        // A quit drops the bytes written so far: nothing else holds them.
        if depth.steps.tick() { self.native_poll()?; }
        if v == conf.null { out.extend_from_slice(b"null"); return Ok(()); }
        if v == conf.false_ { out.extend_from_slice(b"false"); return Ok(()); }
        if v == Value::TRUE { out.extend_from_slice(b"true"); return Ok(()); }
        if v == Value::NIL { out.extend_from_slice(b"{}"); return Ok(()); }
        if let Some(n) = v.integer_value() {
            out_fixnum(out, n);
            return Ok(());
        }
        match self.kind(v) {
            Kind::Bignum => {
                let Some(data::Object::Bignum(n)) = self.vm.object_if(v) else { unreachable!("bignum") };
                out.extend_from_slice(n.to_string().as_bytes());
            }
            Kind::String | Kind::Bytes => self.json_out_string(out, v, 0)?,
            Kind::Cons => self.json_out_cons(out, depth, conf, v)?,
            Kind::Float => {
                let Some(data::Object::Float(x)) = self.vm.object_if(v) else { unreachable!("float") };
                let x = *x;
                if !x.is_finite() {
                    let error = self.intern("error");
                    let message = self.string("JSON does not allow Inf or NaN");
                    let data = self.cons(v, Value::NIL);
                    return Err(Fault::Signal(error, self.cons(message, data)));
                }
                out.extend_from_slice(crate::numbers::print_float(x).as_bytes());
            }
            Kind::HashTable => self.json_out_table(out, depth, conf, v)?,
            Kind::Vector => self.json_out_vector(out, depth, conf, v)?,
            _ => return Err(Fault::Wrong("json-value-p", v)),
        }
        Ok(())
    }

    fn json_out_table(&mut self, out: &mut Vec<u8>, depth: &mut Nest, conf: &Config, object: Value) -> Parsed<()> {
        Self::json_nest(depth)?;
        out.push(b'{');
        let mut next = 0;
        loop {
            let Some(data::Object::HashTable(table)) = self.vm.object_if(object) else { unreachable!("hash table") };
            let Some(index) = table.next_used(next) else { break };
            let Some((key, value)) = table.entry(index) else { unreachable!("occupied hash slot") };
            if next > 0 { out.push(b','); }
            self.json_out_string(out, key, 0)?;
            out.push(b':');
            self.json_out(out, depth, conf, value)?;
            next = index + 1;
        }
        out.push(b'}');
        depth.depth += 1;
        Ok(())
    }

    fn json_out_vector(&mut self, out: &mut Vec<u8>, depth: &mut Nest, conf: &Config, object: Value) -> Parsed<()> {
        Self::json_nest(depth)?;
        out.push(b'[');
        for i in 0..self.vector_len(object)? {
            let Some(data::Object::Vector(items)) = self.vm.object_if(object) else { unreachable!("vector") };
            let item = items[i];
            if i > 0 { out.push(b','); }
            self.json_out(out, depth, conf, item)?;
        }
        out.push(b']');
        depth.depth += 1;
        Ok(())
    }

    /// json_out_object_cons: an alist or plist with symbol keys; for a
    /// repeated key the first value counts.
    fn json_out_cons(&mut self, out: &mut Vec<u8>, depth: &mut Nest, conf: &Config, object: Value) -> std::result::Result<(), Fault> {
        Self::json_nest(depth)?;
        out.push(b'{');
        let alist = self.pair(object).is_some_and(|(car, _)| self.pair(car).is_some());
        let mut seen = SeenKeys::default();
        let mut first = true;
        let mut walk = crate::annotations::TailWalk::new(object);
        let mut tail = object;
        while let Some((car, cdr)) = self.pair(tail) {
            let (key, value, next) = if alist {
                let (key, value) = self.pair(car).ok_or_else(|| Fault::Wrong("consp", car))?;
                (key, value, cdr)
            } else {
                let (value, next) = self.pair(cdr).ok_or_else(|| Fault::Wrong("consp", cdr))?;
                (car, value, next)
            };
            if seen.insert(key) {
                let name = self.symbol_name_ref(key)?.as_bytes();
                if !first { out.push(b','); }
                first = false;
                // GNU elides the colon if the byte after it is nonzero.
                let skip = usize::from(!alist && name.first() == Some(&b':')
                    && name.get(1).is_some_and(|&byte| byte != 0));
                out_string(out, name, true, skip).ok_or_else(|| Fault::Wrong("json-value-p", key))?;
                out.push(b':');
                self.json_out(out, depth, conf, value)?;
            }
            tail = next;
            if walk.cycle(tail) { return Err(Fault::Circular(tail)); }
        }
        if tail != Value::NIL { return Err(Fault::Wrong("listp", object)); }
        out.push(b'}');
        depth.depth += 1;
        Ok(())
    }

    /// json_serialize: OBJECT as UTF-8 bytes.
    pub fn json_serialize_bytes(&mut self, object: Value, args: &[Value]) -> std::result::Result<Vec<u8>, Fault> {
        let conf = self.json_config(args, false)?;
        let mut out = Vec::new();
        self.json_out(&mut out, &mut Nest { depth: 50, steps: super::quit_poll::Steps::default() }, &conf, object)?;
        Ok(out)
    }

    /// Parse INPUT, GNU internal bytes; the value and the bytes it used.
    fn json_parse(&mut self, input: Input, multibyte: bool, args: &[Value], whole: bool) -> std::result::Result<(Value, usize), Fault> {
        let conf = self.json_config(args, true)?;
        parser::parse(self, input, multibyte, conf, whole)
    }

    pub fn json_parse_string(&mut self, string: Value, args: &[Value]) -> super::super::Out {
        let view = self.vm.str_view(string).ok_or_else(|| Fault::Wrong("stringp", string))?;
        Ok(self.json_parse(Input::String(string), view.is_multibyte(), args, true)?.0)
    }

    /// Fjson_parse_buffer: from point to the end of the accessible region;
    /// point moves past the value only on success.
    pub fn json_parse_buffer(&mut self, args: &[Value]) -> super::super::Out {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let text = self.vm.text_at(index).map_err(Fault::Error)?;
        let (point, end, multibyte) = (text.point(), text.accessible().end, text.multibyte());
        let bytes = text.internal_bytes(point..end).map_err(Fault::Error)?.into_owned();
        let (value, used) = self.json_parse(Input::Buffer(bytes), multibyte, args, false)?;
        self.set_point_byte(point.0 + used)?;
        Ok(value)
    }
}

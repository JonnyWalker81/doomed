//! Foreign functions' Lisp side: types and values read from Lisp, results
//! made into Lisp (`crate::foreign`).
use super::{Fault, Leaf, Value};
use crate::foreign::native::{self, Signature};
use crate::foreign::{Datum, Type, encode};
use num_bigint::BigInt;

type Out = super::super::Out;
type Result<T> = std::result::Result<T, Fault>;

fn error(message: impl Into<String>) -> Fault {
    Fault::Error(message.into())
}

impl Leaf<'_> {
    /// `foreign-symbol`: where FUNCTION is. An integer is the address;
    /// (LIBRARY . NAME) is NAME in LIBRARY, a file name, a list of them, the
    /// first that opens, or nil for the process.
    pub(crate) fn foreign_address(&mut self, function: Value) -> Result<usize> {
        if function.integer_value().is_some() || self.bigint_value(function).is_some() { return self.foreign_pointer(function); }
        let (library, name) = self.pair(function).ok_or_else(|| Fault::Wrong("consp", function))?;
        let libraries = match (library, self.is_string(library)) {
            (Value::NIL, _) => vec![],
            (one, true) => vec![self.string_bytes(one)?],
            (list, false) => self.foreign_items(list)?.into_iter().map(|name| self.string_bytes(name)).collect::<Result<_>>()?,
        };
        let name = self.string_bytes(name)?;
        self.foreign_effect(&name, || native::symbol(&libraries, &name))
    }

    pub(crate) fn foreign_integer(&mut self, n: usize) -> Value {
        self.foreign_value(Datum::Integer(n as i128))
    }

    /// `foreign-call`: FUNCTION called as RETURN (TYPES...) with ARGUMENTS,
    /// and the errno it left.
    pub(crate) fn foreign_call(&mut self, function: Value, result: Value, types: Value, arguments: &[Value]) -> Result<(Value, Value)> {
        let signature = self.foreign_signature(result, types)?;
        let arguments = arguments.iter().map(|&v| self.foreign_datum(v)).collect::<Result<Vec<_>>>()?;
        let address = self.foreign_address(function)?;
        let (value, errno) = self.foreign_effect(b"call", || native::call(address, &signature, &arguments))?;
        Ok((self.foreign_value(value), Value::integer(i64::from(errno)).unwrap_or(Value::NIL)))
    }

    pub(crate) fn foreign_read(&mut self, address: Value, ty: Value, offset: Value) -> Out {
        let (ty, at) = (self.foreign_type(ty)?, self.foreign_place(address, offset)?);
        let value = self.foreign_effect(b"read", || Ok(native::read(at, &ty)))?;
        Ok(self.foreign_value(value))
    }

    pub(crate) fn foreign_write(&mut self, address: Value, ty: Value, value: Value, offset: Value) -> Out {
        let (ty, at) = (self.foreign_type(ty)?, self.foreign_place(address, offset)?);
        if matches!(ty, Type::Text | Type::Bytes) { return Err(error("A string lives only for a call: write its address as :pointer")); }
        let bytes = encode(&ty, &self.foreign_datum(value)?, &mut vec![]).map_err(error)?;
        self.foreign_effect(b"write", || { native::write_bytes(at, &bytes); Ok(()) })?;
        Ok(value)
    }

    pub(crate) fn foreign_read_bytes(&mut self, address: Value, length: Value) -> Out {
        let at = self.foreign_pointer(address)?;
        let length = length.integer_value().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| Fault::Wrong("natnump", length))?;
        let bytes = self.foreign_effect(b"read", || Ok(native::read_bytes(at, length)))?;
        Ok(self.make_string(bytes, false))
    }

    pub(crate) fn foreign_write_bytes(&mut self, address: Value, string: Value) -> Out {
        let (at, bytes) = (self.foreign_pointer(address)?, self.string_bytes(string)?);
        self.foreign_effect(b"write", || { native::write_bytes(at, &bytes); Ok(()) })?;
        Ok(Value::NIL)
    }

    pub(crate) fn foreign_size(&mut self, ty: Value) -> Out {
        let size = self.foreign_type(ty)?.size();
        Ok(self.foreign_integer(size))
    }

    /// F, a foreign effect WHAT, unless a world is being built.
    fn foreign_effect<T>(&mut self, what: &[u8], f: impl FnOnce() -> std::result::Result<T, String>) -> Result<T> {
        crate::host::foreign(|| String::from_utf8_lossy(what).into_owned()).map_err(|e| error(e.to_string()))?;
        f().map_err(error)
    }

    fn foreign_pointer(&mut self, value: Value) -> Result<usize> {
        match self.foreign_datum(value)? {
            Datum::Nil => Err(error("A null foreign address")),
            Datum::Integer(n) => usize::try_from(n).map_err(|_| Fault::Wrong("natnump", value)),
            _ => Err(Fault::Wrong("natnump", value)),
        }
    }

    fn foreign_place(&mut self, address: Value, offset: Value) -> Result<usize> {
        let at = self.foreign_pointer(address)?;
        if offset == Value::NIL { return Ok(at); }
        let offset = offset.integer_value().and_then(|n| isize::try_from(n).ok()).ok_or_else(|| Fault::Wrong("integerp", offset))?;
        at.checked_add_signed(offset).ok_or_else(|| error("A foreign address out of range"))
    }

    fn foreign_items(&mut self, list: Value) -> Result<Vec<Value>> {
        if self.is_vector(list) { return self.vector_values(list); }
        let (mut items, mut rest) = (vec![], list);
        while let Some((item, next)) = self.pair(rest) {
            if items.len() > self.list_limit() { return Err(Fault::Wrong("proper-list-p", list)); }
            items.push(item);
            rest = next;
        }
        if rest == Value::NIL { Ok(items) } else { Err(Fault::Wrong("proper-list-p", list)) }
    }

    /// A type: a keyword, or (:struct TYPE...).
    fn foreign_type(&mut self, ty: Value) -> Result<Type> {
        if let Some((head, fields)) = self.pair(ty) {
            if self.symbol_name(head)? != ":struct" { return Err(error("A compound C type is (:struct TYPE...)")); }
            let fields = self.foreign_items(fields)?;
            return fields.into_iter().map(|field| self.foreign_type(field)).collect::<Result<Vec<_>>>().map(Type::Struct);
        }
        let name = self.symbol_name(ty)?;
        Type::named(&name).ok_or_else(|| error(format!("Unknown C type {name}")))
    }

    fn foreign_signature(&mut self, result: Value, types: Value) -> Result<Signature> {
        let rest = self.intern("&rest");
        let items = self.foreign_items(types)?;
        let fixed = items.iter().position(|&item| item == rest);
        let arguments = items.into_iter().filter(|&item| item != rest)
            .map(|item| self.foreign_type(item)).collect::<Result<Vec<_>>>()?;
        Ok(Signature { result: self.foreign_type(result)?, arguments, fixed })
    }

    fn foreign_datum(&mut self, value: Value) -> Result<Datum> {
        if value == Value::NIL { return Ok(Datum::Nil); }
        if value == Value::TRUE { return Ok(Datum::Integer(1)); }
        if let Some(n) = value.integer_value() { return Ok(Datum::Integer(i128::from(n))); }
        if let Some(n) = self.bigint_value(value) {
            return i128::try_from(n).map(Datum::Integer).map_err(|_| error("An integer too large for C"));
        }
        if self.is_float(value) { return self.float_value(value).map(Datum::Real); }
        if self.is_string(value) { return self.string_bytes(value).map(Datum::Bytes); }
        self.foreign_items(value)?.into_iter().map(|item| self.foreign_datum(item)).collect::<Result<Vec<_>>>().map(Datum::List)
    }

    fn foreign_value(&mut self, datum: Datum) -> Value {
        match datum {
            Datum::Nil => Value::NIL,
            Datum::Integer(n) => i64::try_from(n).ok().and_then(|n| Value::integer(n).ok()).unwrap_or_else(|| self.bigint(BigInt::from(n))),
            Datum::Real(x) => self.float(x),
            Datum::Bytes(bytes) => { let text = !bytes.is_ascii() && std::str::from_utf8(&bytes).is_ok(); self.make_string(bytes, text) }
            Datum::List(items) => items.into_iter().rev().fold(Value::NIL, |tail, item| { let item = self.foreign_value(item); self.cons(item, tail) }),
        }
    }
}

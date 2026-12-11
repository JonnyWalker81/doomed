//! Foreign functions: C types, and Lisp data in C's layout and back. This
//! file is pure; `native.rs` is the one place that loads a library, calls
//! a C function or touches an address Lisp names. `prim/leaf/foreign.rs`
//! turns Lisp values into `Datum`s, `prims/foreign.rs` declares the
//! primitives, and `lisp/romacs-foreign.el` is what Lisp programs use.
//!
//! A binding names any library, function and address. Nothing here judges
//! one: a wrong signature or address can end the process, as in C.
pub(crate) mod native;

/// A C type, by its natural layout on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Type {
    Void,
    Integer { bytes: usize, signed: bool },
    Float,
    Double,
    Pointer,
    /// A `char *`: an argument is copied NUL-terminated for the call, a
    /// result read to its NUL.
    Text,
    /// A pointer to a copy of a string's bytes, which lives for the call.
    Bytes,
    Struct(Vec<Type>),
}

/// What a C value is to Lisp.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Datum {
    Nil,
    Integer(i128),
    Real(f64),
    Bytes(Vec<u8>),
    List(Vec<Datum>),
}

/// The bytes a call's arguments point to, kept until it returns.
pub(crate) type Kept = Vec<Box<[u8]>>;

const POINTER: usize = size_of::<usize>();

const fn integer<T>(signed: bool) -> Type {
    Type::Integer { bytes: size_of::<T>(), signed }
}

impl Type {
    /// The type Lisp's keyword NAME names.
    pub(crate) fn named(name: &str) -> Option<Self> {
        use std::ffi::{c_int, c_long, c_short};
        Some(match name {
            ":void" => Self::Void,
            ":int8" | ":char" => integer::<i8>(true),
            ":uint8" | ":uchar" | ":bool" => integer::<u8>(false),
            ":int16" => integer::<i16>(true),
            ":uint16" => integer::<u16>(false),
            ":int32" => integer::<i32>(true),
            ":uint32" => integer::<u32>(false),
            ":int64" => integer::<i64>(true),
            ":uint64" => integer::<u64>(false),
            ":short" => integer::<c_short>(true),
            ":ushort" => integer::<c_short>(false),
            ":int" => integer::<c_int>(true),
            ":uint" => integer::<c_int>(false),
            ":long" => integer::<c_long>(true),
            ":ulong" => integer::<c_long>(false),
            ":ssize" => integer::<isize>(true),
            ":size" => integer::<usize>(false),
            ":float" => Self::Float,
            ":double" => Self::Double,
            ":pointer" => Self::Pointer,
            ":string" => Self::Text,
            ":bytes" => Self::Bytes,
            _ => return None,
        })
    }

    pub(crate) fn size(&self) -> usize {
        match self {
            Self::Void => 0,
            Self::Integer { bytes, .. } => *bytes,
            Self::Float => size_of::<f32>(),
            Self::Double => size_of::<f64>(),
            Self::Pointer | Self::Text | Self::Bytes => POINTER,
            Self::Struct(fields) => layout(fields).1,
        }
    }

    pub(crate) fn align(&self) -> usize {
        match self {
            Self::Struct(fields) => fields.iter().map(Self::align).max().unwrap_or(1),
            scalar => scalar.size().max(1),
        }
    }
}

/// FIELDS' offsets in their struct, and its size.
pub(crate) fn layout(fields: &[Type]) -> (Vec<usize>, usize) {
    let align = fields.iter().map(Type::align).max().unwrap_or(1);
    let (offsets, end) = fields.iter().fold((vec![], 0usize), |(mut offsets, at), field| {
        let start = at.next_multiple_of(field.align());
        offsets.push(start);
        (offsets, start + field.size())
    });
    (offsets, end.next_multiple_of(align))
}

/// DATUM as a value of TYPE, in its layout; what it points to is added to
/// KEPT.
pub(crate) fn encode(ty: &Type, datum: &Datum, kept: &mut Kept) -> Result<Vec<u8>, String> {
    let misfit = || format!("{datum:?} is not a C value of type {ty:?}");
    match (ty, datum) {
        (Type::Integer { bytes, .. }, Datum::Nil) => Ok(vec![0; *bytes]),
        (Type::Pointer | Type::Text | Type::Bytes, Datum::Nil) => Ok(vec![0; POINTER]),
        (Type::Integer { bytes, .. }, Datum::Integer(n)) => fitted(*n, *bytes).ok_or_else(misfit),
        (Type::Pointer | Type::Text | Type::Bytes, Datum::Integer(n)) => fitted(*n, POINTER).ok_or_else(misfit),
        (Type::Float, Datum::Real(x)) => Ok(single(*x).to_ne_bytes().to_vec()),
        (Type::Double, Datum::Real(x)) => Ok(x.to_ne_bytes().to_vec()),
        (Type::Float | Type::Double, Datum::Integer(n)) => encode(ty, &Datum::Real(real(*n)), kept),
        (Type::Text, Datum::Bytes(text)) if text.contains(&0) => Err("A NUL in a C string".into()),
        (Type::Text, Datum::Bytes(text)) => Ok(keep([text.as_slice(), &[0]].concat(), kept)),
        (Type::Bytes, Datum::Bytes(bytes)) => Ok(keep(bytes.clone(), kept)),
        (Type::Struct(fields), Datum::List(values)) if fields.len() == values.len() => encode_struct(fields, values, kept),
        _ => Err(misfit()),
    }
}

fn encode_struct(fields: &[Type], values: &[Datum], kept: &mut Kept) -> Result<Vec<u8>, String> {
    let (offsets, size) = layout(fields);
    let mut out = vec![0; size];
    for ((field, value), at) in fields.iter().zip(values).zip(offsets) {
        let bytes = encode(field, value, kept)?;
        out[at..at + bytes.len()].copy_from_slice(&bytes);
    }
    Ok(out)
}

/// BYTES, a value of TYPE in its layout; a `char *` stays an address.
pub(crate) fn decode(ty: &Type, bytes: &[u8]) -> Datum {
    match ty {
        Type::Void => Datum::Nil,
        Type::Integer { signed, .. } => Datum::Integer(widened(bytes, *signed)),
        Type::Float => Datum::Real(f64::from(f32::from_ne_bytes(array(bytes)))),
        Type::Double => Datum::Real(f64::from_ne_bytes(array(bytes))),
        Type::Pointer | Type::Text | Type::Bytes => match widened(bytes, false) {
            0 => Datum::Nil,
            address => Datum::Integer(address),
        },
        Type::Struct(fields) => Datum::List(layout(fields).0.into_iter().zip(fields)
            .map(|(at, field)| decode(field, &bytes[at..at + field.size()])).collect()),
    }
}

/// N in BYTES bytes, when a signed or an unsigned integer of that size
/// holds it.
fn fitted(n: i128, bytes: usize) -> Option<Vec<u8>> {
    let bits = 8 * bytes;
    (n >= -(1i128 << (bits - 1)) && n < 1i128 << bits).then(|| {
        let whole = n.to_le_bytes();
        let mut out = whole[..bytes].to_vec();
        if cfg!(target_endian = "big") { out.reverse(); }
        out
    })
}

fn widened(bytes: &[u8], signed: bool) -> i128 {
    let mut little = bytes.to_vec();
    if cfg!(target_endian = "big") { little.reverse(); }
    let fill = if signed && little.last().is_some_and(|b| b & 0x80 != 0) { 0xff } else { 0 };
    little.resize(size_of::<i128>(), fill);
    i128::from_le_bytes(array(&little))
}

/// BYTES as N of them, zeros past their end.
fn array<const N: usize>(bytes: &[u8]) -> [u8; N] {
    std::array::from_fn(|i| bytes.get(i).copied().unwrap_or(0))
}

fn keep(bytes: Vec<u8>, kept: &mut Kept) -> Vec<u8> {
    let bytes = bytes.into_boxed_slice();
    let address = bytes.as_ptr().expose_provenance();
    kept.push(bytes);
    address.to_ne_bytes().to_vec()
}

#[expect(clippy::cast_possible_truncation, reason = "a C float takes a double's nearest value")]
fn single(x: f64) -> f32 {
    x as f32
}

#[expect(clippy::cast_precision_loss, reason = "an integer past 2^53 rounds, as GNU's float does")]
fn real(n: i128) -> f64 {
    n as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int() -> Type { Type::named(":int").unwrap() }

    #[test]
    fn a_struct_has_c_layout() {
        let fields = [Type::named(":char").unwrap(), Type::Double, int()];
        assert_eq!(layout(&fields), (vec![0, 8, 16], 24));
    }

    #[test]
    fn values_round_trip() {
        let ty = Type::Struct(vec![Type::named(":int8").unwrap(), Type::Struct(vec![int(), Type::Float]), Type::Pointer]);
        let value = Datum::List(vec![Datum::Integer(-3), Datum::List(vec![Datum::Integer(70_000), Datum::Real(1.5)]), Datum::Nil]);
        let bytes = encode(&ty, &value, &mut vec![]).unwrap();
        assert_eq!(decode(&ty, &bytes), value);
    }

    #[test]
    fn an_integer_out_of_range_is_refused() {
        let byte = Type::named(":uint8").unwrap();
        assert!(encode(&byte, &Datum::Integer(256), &mut vec![]).is_err());
        assert_eq!(encode(&byte, &Datum::Integer(255), &mut vec![]).unwrap(), [255]);
        assert_eq!(encode(&byte, &Datum::Integer(-1), &mut vec![]).unwrap(), [255]);
    }

    #[test]
    fn text_is_kept_for_the_call() {
        let mut kept = vec![];
        encode(&Type::Text, &Datum::Bytes(b"abc".to_vec()), &mut kept).unwrap();
        assert_eq!(&*kept[0], b"abc\0");
        assert!(encode(&Type::Text, &Datum::Bytes(b"a\0c".to_vec()), &mut kept).is_err());
    }
}

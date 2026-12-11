//! The unsafe half of foreign functions: libraries, calls and memory.
//!
//! These are safe to call from the rest of the VM because the contract is
//! the Lisp program's: it names the signature and the addresses, as a C
//! caller does, and Romacs promises nothing about a wrong one.
use super::{Datum, Kept, Type, decode, encode};
use libffi::middle::{Arg, Cif, CodePtr, Ret, Type as CType};
use libloading::os::unix::{Library, RTLD_GLOBAL, RTLD_LAZY};
use std::collections::HashMap;
use std::ffi::{CStr, OsStr, c_char, c_void};
use std::os::unix::ffi::OsStrExt;
use std::sync::{Mutex, OnceLock, PoisonError};

type OpenLibraries = HashMap<Option<Vec<u8>>, &'static Library>;

/// The process's open libraries by the name they were asked for, None the
/// process itself. None is ever closed, so every address found in one stays
/// good. They are the process's, not the heap's: an image holds none, and a
/// binding opens its library again where it next runs.
fn libraries() -> &'static Mutex<OpenLibraries> {
    static OPEN: OnceLock<Mutex<OpenLibraries>> = OnceLock::new();
    OPEN.get_or_init(Mutex::default)
}

fn library(name: Option<&[u8]>) -> Result<&'static Library, String> {
    let mut open = libraries().lock().unwrap_or_else(PoisonError::into_inner);
    let key = name.map(<[u8]>::to_vec);
    if let Some(library) = open.get(&key) { return Ok(library); }
    // UNSAFE(libloading's open is an unsafe fn: a library's initializers run)
    // SAFETY: the Lisp program asked for this library's code to be loaded.
    let opened = unsafe { Library::open(name.map(OsStr::from_bytes), RTLD_LAZY | RTLD_GLOBAL) };
    let library: &'static Library = Box::leak(Box::new(opened.map_err(|e| e.to_string())?));
    open.insert(key, library);
    Ok(library)
}

/// The first of NAMES that opens, or every one's error.
fn first_library(names: &[Vec<u8>]) -> Result<&'static Library, String> {
    let mut errors = vec![];
    for name in names {
        match library(Some(name)) {
            Ok(opened) => return Ok(opened),
            Err(error) => errors.push(error),
        }
    }
    Err(errors.join("; "))
}

/// The address of SYMBOL in the first of NAMES that opens; in the process
/// itself when there are none.
pub(crate) fn symbol(names: &[Vec<u8>], symbol: &[u8]) -> Result<usize, String> {
    let library = if names.is_empty() { library(None)? } else { first_library(names)? };
    // UNSAFE(libloading's symbol lookup is an unsafe fn)
    // SAFETY: the symbol is read as an address only.
    let found = unsafe { library.get::<*mut c_void>(symbol) }.map_err(|e| e.to_string())?;
    Ok(found.as_raw_ptr().expose_provenance())
}

fn c_type(ty: &Type) -> CType {
    match ty {
        Type::Void => CType::void(),
        Type::Integer { bytes: 1, signed: true } => CType::i8(),
        Type::Integer { bytes: 1, signed: false } => CType::u8(),
        Type::Integer { bytes: 2, signed: true } => CType::i16(),
        Type::Integer { bytes: 2, signed: false } => CType::u16(),
        Type::Integer { bytes: 4, signed: true } => CType::i32(),
        Type::Integer { bytes: 4, signed: false } => CType::u32(),
        Type::Integer { signed: true, .. } => CType::i64(),
        Type::Integer { signed: false, .. } => CType::u64(),
        Type::Float => CType::f32(),
        Type::Double => CType::f64(),
        Type::Pointer | Type::Text | Type::Bytes => CType::pointer(),
        Type::Struct(fields) => CType::structure(fields.iter().map(c_type)),
    }
}

/// A C function's type: the result's, the arguments', and how many of them
/// come before its `...`, if it has one.
pub(crate) struct Signature {
    pub result: Type,
    pub arguments: Vec<Type>,
    pub fixed: Option<usize>,
}

/// BYTES in storage aligned for any C type of a signature.
fn aligned(bytes: &[u8]) -> Vec<u128> {
    let mut words = vec![0u128; bytes.len().div_ceil(size_of::<u128>()).max(1)];
    bytemuck::cast_slice_mut(&mut words)[..bytes.len()].copy_from_slice(bytes);
    words
}

/// What calling ADDRESS as SIGNATURE with ARGUMENTS gives, and the errno it
/// left.
pub(crate) fn call(address: usize, signature: &Signature, arguments: &[Datum]) -> Result<(Datum, i32), String> {
    if address == 0 { return Err("A foreign call to a null address".into()); }
    if arguments.len() != signature.arguments.len() { return Err(format!("{} arguments for {} types", arguments.len(), signature.arguments.len())); }
    let mut kept = Kept::new();
    let encoded = signature.arguments.iter().zip(arguments)
        .map(|(ty, datum)| encode(ty, datum, &mut kept).map(|bytes| aligned(&bytes)))
        .collect::<Result<Vec<_>, _>>()?;
    let types = signature.arguments.iter().map(c_type);
    let result = c_type(&signature.result);
    let cif = match signature.fixed {
        Some(fixed) => Cif::try_new_variadic(types, fixed, result),
        None => Cif::try_new(types, result),
    }.map_err(|e| format!("A signature C cannot call: {e:?}"))?;
    let pointers: Vec<Arg> = encoded.iter().map(|words| Arg::new(words.as_slice())).collect();
    let mut out = aligned(&vec![0; signature.result.size()]);
    let code = CodePtr::from_ptr(std::ptr::with_exposed_provenance(address));
    // UNSAFE(a call through a C signature known only at run time: no crate can check it)
    // SAFETY: the arguments and the result have the signature's layout and
    // outlive the call; that ADDRESS is a function of SIGNATURE is the Lisp
    // program's contract.
    unsafe { cif.call_return_into(code, &pointers, Ret::new(out.as_mut_slice())) };
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    drop(kept);
    Ok((texts(&signature.result, decode(&signature.result, &bytemuck::cast_slice(&out)[..signature.result.size()])), errno))
}

/// DATUM of type TY with each `char *`'s address replaced by its text.
fn texts(ty: &Type, datum: Datum) -> Datum {
    match (ty, datum) {
        (Type::Text, Datum::Integer(address)) => usize::try_from(address).map_or(Datum::Nil, |at| Datum::Bytes(text(at))),
        (Type::Struct(fields), Datum::List(values)) => Datum::List(fields.iter().zip(values).map(|(field, value)| texts(field, value)).collect()),
        (_, datum) => datum,
    }
}

fn text(address: usize) -> Vec<u8> {
    // UNSAFE(a C string at an address Lisp names)
    // SAFETY: the Lisp program's contract: a NUL-terminated string is there.
    unsafe { CStr::from_ptr(std::ptr::with_exposed_provenance::<c_char>(address)) }.to_bytes().to_vec()
}

/// LENGTH bytes at ADDRESS.
pub(crate) fn read_bytes(address: usize, length: usize) -> Vec<u8> {
    if length == 0 { return vec![]; }
    let mut out = vec![0u8; length];
    // UNSAFE(memory at an address Lisp names)
    // SAFETY: the Lisp program's contract: LENGTH bytes can be read there;
    // OUT is fresh storage of that length.
    unsafe { std::ptr::copy(std::ptr::with_exposed_provenance::<u8>(address), out.as_mut_ptr(), length) };
    out
}

/// BYTES written at ADDRESS.
pub(crate) fn write_bytes(address: usize, bytes: &[u8]) {
    // UNSAFE(memory at an address Lisp names)
    // SAFETY: the Lisp program's contract: BYTES' length can be written there.
    unsafe { std::ptr::copy(bytes.as_ptr(), std::ptr::with_exposed_provenance_mut::<u8>(address), bytes.len()) };
}

/// The value of TYPE at ADDRESS.
pub(crate) fn read(address: usize, ty: &Type) -> Datum {
    texts(ty, decode(ty, &read_bytes(address, ty.size())))
}

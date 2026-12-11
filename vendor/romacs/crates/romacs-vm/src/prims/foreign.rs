//! Foreign functions (Romacs only): C libraries called from Lisp, over
//! `prim/leaf/foreign.rs`. `lisp/romacs-foreign.el` wraps them.
use super::Value;

// Call the C function FUNCTION: an address, or (LIBRARY . NAME), LIBRARY a
// file name, a list of them of which the first that opens is used, or nil
// for Romacs itself.  It returns RESULT and takes TYPES, a list or vector
// of types, one for each of ARGUMENTS; `&rest' among them is C's `...'.
// The value is (VALUE . ERRNO).  A type is :void, :int8 to :uint64,
// :char, :uchar, :bool, :short, :ushort, :int, :uint, :long, :ulong,
// :size, :ssize, :float, :double, :pointer (an address, nil the null one),
// :string (a C string), :bytes (a string's bytes, for the call alone) or
// (:struct TYPE...), a list.  A wrong signature can end Romacs.
defsubr! { name = "foreign-call", gnu = "romacs:foreign", effect = Global,
fn foreign_call(cx, function: Value, result: Value, types: Value; rest arguments) {
    let (value, errno) = cx.foreign_call(function, result, types, arguments)?;
    Ok(cx.cons(value, errno))
}}

// The address of the C function or variable FUNCTION, named as
// `foreign-call' does.
defsubr! { name = "foreign-symbol", gnu = "romacs:foreign", effect = Global,
fn foreign_symbol(cx, function: Value) {
    let address = cx.foreign_address(function)?;
    Ok(cx.foreign_integer(address))
}}

// The C value of TYPE at ADDRESS, OFFSET bytes on.  TYPE is one of
// `foreign-call''s.
defsubr! { name = "foreign-read", gnu = "romacs:foreign", effect = Global,
fn foreign_read(cx, address: Value, kind: Value; optional offset: Value) { cx.foreign_read(address, kind, offset) }}

// Make the C value of TYPE at ADDRESS, OFFSET bytes on, VALUE.
defsubr! { name = "foreign-write", gnu = "romacs:foreign", effect = Global,
fn foreign_write(cx, address: Value, kind: Value, value: Value; optional offset: Value) { cx.foreign_write(address, kind, value, offset) }}

// The LENGTH bytes at ADDRESS, a unibyte string.
defsubr! { name = "foreign-read-bytes", gnu = "romacs:foreign", effect = Global,
fn foreign_read_bytes(cx, address: Value, length: Value) { cx.foreign_read_bytes(address, length) }}

// Write STRING's bytes at ADDRESS.
defsubr! { name = "foreign-write-bytes", gnu = "romacs:foreign", effect = Global,
fn foreign_write_bytes(cx, address: Value, string: Value) { cx.foreign_write_bytes(address, string) }}

// The size in bytes of a C value of TYPE.
defsubr! { name = "foreign-size", gnu = "romacs:foreign", effect = Pure,
fn foreign_size(cx, kind: Value) { cx.foreign_size(kind) }}

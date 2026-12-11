//! `ignore` and `always`, Lisp in GNU (subr.el:498, natively compiled
//! there): subrs here, so a call is a primitive call, with no frame and no
//! `&rest` entry. GNU's DOC has no record of them, so each docstring is the
//! comment above it (subr.el's text). `ignore` is a command (callint.rs
//! `subr_intspec`); subr.el keeps their declarations.
use super::*;

// Ignore ARGUMENTS, do nothing, and return nil.
// This function accepts any number of arguments in ARGUMENTS.
// Also see `always'.
//
// (fn &rest ARGUMENTS)
defsubr! { name = "ignore", gnu = "romacs:ignore.rs", effect = Pure,
fn ignore(_cx; rest _arguments) {
    Ok(Value::NIL)
}}

// Ignore ARGUMENTS, do nothing, and return t.
// This function accepts any number of arguments in ARGUMENTS.
// Also see `ignore'.
//
// (fn &rest ARGUMENTS)
defsubr! { name = "always", gnu = "romacs:ignore.rs", effect = Pure,
fn always(_cx; rest _arguments) {
    Ok(Value::TRUE)
}}

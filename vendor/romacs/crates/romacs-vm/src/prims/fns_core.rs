//! Core sequence primitives moved off the legacy enum path, following GNU
//! src/fns.c. `nreverse` cannot live here: see the header of `src/tails.rs`.
use super::*;

defsubr! { name = "substring", gnu = "fns.c:1579", effect = Pure,
fn substring(cx, string: Value; optional from: Value, to: Value) {
    cx.substring(string, from, to)
}}

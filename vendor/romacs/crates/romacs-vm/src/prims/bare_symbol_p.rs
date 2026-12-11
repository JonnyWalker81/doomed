//! GNU data.c:352: a symbol, and not one with position (`symbols/with_pos.rs`),
//! whatever `symbols-with-pos-enabled` says.
use super::*;
use crate::prim::leaf::Kind;

defsubr! { name = "bare-symbol-p", gnu = "data.c:352", effect = Pure,
fn bare_symbol_p(cx, object: Value) {
    Ok(if matches!(cx.kind(object), Kind::Symbol) { Value::TRUE } else { Value::NIL })
}}

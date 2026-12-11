//! paren.el's paren near point, native: `show-paren-function' asks after
//! every key that pauses, and nearly always the answer is none. The reads
//! are `crate::syntax_scan::near_paren`'s; matching the paren found stays
//! with `scan-sexps'.
use super::*;
use crate::Known;
use crate::prim::NearParen;

defsubr! { name = "show-paren--unescaped-p", gnu = "paren.el:197", effect = Reads,
fn show_paren_unescaped_p(cx, pos: Value) { cx.near_paren(NearParen::Unescaped(pos)) }}

defsubr! { name = "show-paren--categorize-paren", gnu = "paren.el:203", effect = Reads,
fn show_paren_categorize_paren(cx, pos: Value) { cx.near_paren(NearParen::Categorize(pos)) }}

defsubr! { name = "show-paren--locate-near-paren", gnu = "paren.el:217", effect = Reads,
fn show_paren_locate_near_paren(cx) {
    let set = |value: Option<Value>| value.is_some_and(|value| value != Value::NIL);
    let inside = set(cx.known_value(Known::ShowParenWhenPointInsideParen)?);
    let periphery = set(cx.known_value(Known::ShowParenWhenPointInPeriphery)?);
    cx.near_paren(NearParen::Locate { inside, periphery })
}}

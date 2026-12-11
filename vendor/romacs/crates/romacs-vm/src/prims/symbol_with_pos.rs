//! GNU data.c's symbols with position (`symbols/with_pos.rs`): the
//! predicate, accessors and constructor, which all ignore
//! `symbols-with-pos-enabled`.
#![expect(clippy::unnecessary_wraps, reason = "a leaf primitive's body returns Out; `remove-pos-from-symbol` cannot fail")]
use super::{Fault, Leaf, Out, Value};
use crate::prim::leaf::Kind;

defsubr! { name = "symbol-with-pos-p", gnu = "data.c:362", effect = Pure,
fn symbol_with_pos_p(cx, object: Value) {
    Ok(if cx.symbol_with_pos(object).is_some() { Value::TRUE } else { Value::NIL })
}}

defsubr! { name = "bare-symbol", gnu = "data.c:840", effect = Pure,
fn bare_symbol(cx, sym: Value) {
    bare(cx, sym)
}}

defsubr! { name = "symbol-with-pos-pos", gnu = "data.c:854", effect = Pure,
fn symbol_with_pos_pos(cx, sympos: Value) {
    cx.symbol_with_pos(sympos).map(|(_, pos)| pos).ok_or_else(|| Fault::Wrong("symbol-with-pos-p", sympos))
}}

defsubr! { name = "remove-pos-from-symbol", gnu = "data.c:862", effect = Pure,
fn remove_pos_from_symbol(cx, arg: Value) {
    Ok(cx.symbol_with_pos(arg).map_or(arg, |(symbol, _)| symbol))
}}

defsubr! { name = "position-symbol", gnu = "data.c:876", effect = Pure,
fn position_symbol(cx, sym: Value, pos: Value) {
    let symbol = bare(cx, sym)?;
    let position = if pos.integer_value().is_some() {
        pos
    } else {
        cx.symbol_with_pos(pos).map(|(_, at)| at).ok_or_else(|| Fault::Wrong("fixnum-or-symbol-with-pos-p", pos))?
    };
    Ok(cx.make_symbol_with_pos(symbol, position))
}}

/// Fbare_symbol: SYM itself when a bare symbol, its symbol when one with
/// position, else `(wrong-type-argument (symbolp symbol-with-pos-p) SYM)`.
fn bare(cx: &mut Leaf<'_>, sym: Value) -> Out {
    if let Some((symbol, _)) = cx.symbol_with_pos(sym) {
        return Ok(symbol);
    }
    if cx.kind(sym) == Kind::Symbol {
        return Ok(sym);
    }
    let (symbolp, positioned) = (cx.intern("symbolp"), cx.intern("symbol-with-pos-p"));
    let predicates = cx.cons(positioned, Value::NIL);
    let predicates = cx.cons(symbolp, predicates);
    let tail = cx.cons(sym, Value::NIL);
    let data = cx.cons(predicates, tail);
    Err(Fault::Signal(cx.intern("wrong-type-argument"), data))
}

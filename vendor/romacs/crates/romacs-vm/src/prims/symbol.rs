//! Symbol property lists from GNU `src/data.c`.
//!
//! A plist belongs to the symbol OBJECT (`struct Lisp_Symbol` `u.s.plist`,
//! lisp.h), so an uninterned symbol from `make-symbol` carries its own and
//! two symbols sharing a name never share one. The plist is a moving heap
//! Value held by the symbol's slot; the collector marks and forwards it with
//! the slot (gc.rs), never through a name.
use super::*;
use crate::prim::leaf::Kind;

defsubr! { name = "symbol-plist", gnu = "data.c:818", effect = Reads,
fn symbol_plist(cx, symbol: Value) {
    cx.observed_symbol_plist(symbol)
}}

// Return non-nil if SYMBOL's slot was written since image restore.
defsubr! { name = "romacs--written-p", gnu = "romacs:symbol", effect = Reads,
fn symbol_written_p(cx, symbol: Value) {
    cx.symbol_written_p(symbol)
}}

defsubr! { name = "setplist", gnu = "data.c:1029", effect = Global,
fn setplist(cx, symbol: Value, newplist: Value) {
    cx.set_symbol_plist(symbol, newplist)
}}

// GNU SUBRP tests PVEC_SUBR, including native-compiled Lisp. VM2 compiled
// Lisp closures retain Kind::Closure; they are not native-comp subrs.
defsubr! { name = "subrp", gnu = "data.c:510", effect = Pure,
fn subrp(cx, object: Value) {
    Ok(if cx.kind(object) == Kind::Subr { Value::TRUE } else { Value::NIL })
}}

// Rust primitives and register-code closures carry no GNU native-compilation
// unit. A GNU native-comp object producer would need a distinct representation.
defsubr! { name = "native-comp-function-p", gnu = "data.c:1067", effect = Pure,
fn native_comp_function_p(_cx, _object: Value) {
    Ok(Value::NIL)
}}

// Romacs loads no native modules (ledger/defun-gaps/module-load), so nothing
// is a module function; help.el and packages asking about a function's kind
// get GNU's answer for every other object.
defsubr! { name = "module-function-p", gnu = "data.c:551", effect = Pure,
fn module_function_p(_cx, _object: Value) {
    Ok(Value::NIL)
}}

// GNU requires a closure whose CLOSURE_CODE is a string (data.c:536).
// VM2 closures contain its own register-code representation, not GNU bytecode;
// neither the GNU #[...] reader nor make-byte-code is implemented. Thus no
// representable object satisfies this predicate. See VM2-BYTECODE1; adding a
// GNU bytecode producer requires replacing this negative-only implementation.
defsubr! { name = "byte-code-function-p", gnu = "data.c:531", effect = Pure,
fn byte_code_function_p(_cx, _object: Value) {
    Ok(Value::NIL)
}}

// comp.c without HAVE_NATIVE_COMP: Romacs has no native compiler, so
// support is not built in and `native-compile' callers take their fallback.
defsubr! { name = "native-comp-available-p", gnu = "comp.c:5580", effect = Pure,
fn native_comp_available_p(_cx) {
    Ok(Value::NIL)
}}

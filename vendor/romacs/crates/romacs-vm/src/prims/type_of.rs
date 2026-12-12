//! GNU data.c Ftype_of preserves `integer` for both integer representations.
use super::*;
use crate::known::Known;

defsubr! { name = "type-of", gnu = "data.c:187", effect = Pure,
fn type_of(cx, object: Value) {
    classify(cx, object, false)
}}

defsubr! { name = "cl-type-of", gnu = "data.c:202", effect = Pure,
fn cl_type_of(cx, object: Value) {
    classify(cx, object, true)
}}

fn classify(cx: &mut Leaf<'_>, object: Value, precise: bool) -> Out {
    use crate::prim::leaf::Kind;
    let name = match cx.kind(object) {
        Kind::Integer if precise => Known::Fixnum,
        Kind::Bignum if precise => Known::Bignum,
        Kind::Integer | Kind::Bignum => Known::Integer,
        Kind::Symbol if precise && object == Value::NIL => Known::Null,
        Kind::Symbol if precise && object == Value::TRUE => Known::Boolean,
        Kind::Record => return Ok(cx.record_type(object)),
        Kind::Closure if cx.is_module_function(object) => Known::ModuleFunction,
        // data.c Ftype_of tests SYMBOLP first, which the flag widens.
        Kind::SymbolWithPos if !precise && cx.symbols_with_pos_enabled() => Known::Symbol,
        Kind::Subr if precise => if crate::prim::name(object).and_then(super::special_forms::special_form_min).is_some() { Known::SpecialForm } else { Known::PrimitiveFunction },
        kind => kind.type_name().ok_or_else(|| Fault::Error("type-of: invalid Lisp object".into()))?,
    };
    Ok(cx.known_symbol(name))
}

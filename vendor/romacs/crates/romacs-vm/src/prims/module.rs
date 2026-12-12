//! emacs-module.c's primitives over `crate::module`: loading a module, and
//! the call every module function's closure makes.
use super::*;

// Load the dynamic module FILE: open it, check that it is GPL compatible,
// and run its `emacs_module_init'.
defsubr! { name = "module-load", gnu = "emacs-module.c:1170", effect = Global,
fn module_load(cx, file: Value) {
    if !cx.is_string(file) { return Err(Fault::Wrong("stringp", file)); }
    crate::module::load(cx.vm_mut(), file)
}}

// Call the module function whose native half is HANDLE on the list ARGS:
// the body of every module function's closure.
defsubr! { name = "internal--module-call", gnu = "emacs-module.c:1253", effect = Global,
fn internal_module_call(cx, handle: Value, args: Value) {
    crate::module::call(cx.vm_mut(), handle, args)
}}

// The arity of the module function FUNCTION, as `func-arity' gives it.
defsubr! { name = "internal--module-arity", gnu = "emacs-module.c:1295", effect = Reads,
fn internal_module_arity(cx, function: Value) {
    let Some((min, max)) = cx.module_function_arity(function) else { return Err(Fault::Wrong("module-function-p", function)) };
    let min = Value::fixnum(min as i64).expect("an arity");
    let max = if max < 0 { cx.intern("many") } else { Value::fixnum(max as i64).expect("an arity") };
    Ok(cx.cons(min, max))
}}

defsubr! { name = "user-ptrp", gnu = "emacs-module.c:1310", effect = Pure,
fn user_ptrp(cx, object: Value) {
    Ok(if cx.kind(object) == crate::prim::leaf::Kind::UserPtr { Value::TRUE } else { Value::NIL })
}}

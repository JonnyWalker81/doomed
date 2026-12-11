//! `Step::Again` misused, test-only (cfg(test), as call_test.rs): a
//! namespaced primitive whose body asks for `Again`, which only a
//! continuation may. It adds a romacs-namespaced function and changes no GNU
//! function.
use super::*;

// (romacs--t2-again-in-body F): ask, from the body, to call F again.
defsubr! { name = "romacs--t2-again-in-body", gnu = "eval.c:3007", effect = Global,
fn romacs_t2_again_in_body(_cx, f: Value) -> Step {
    Ok(Step::Again { f, register: 0, value: Value::NIL })
}}

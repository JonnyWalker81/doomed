//! `Step::Protected` example, test-only (cfg(test), as call_test.rs): a
//! namespaced primitive that walks a list of functions as a safe hook walk
//! does, each member called under a condition case. It adds a
//! romacs-namespaced function and changes no GNU function.
use super::*;

// (romacs--t2-protected CONDITIONS FUNCTIONS): call each of FUNCTIONS with
// no arguments under CONDITIONS, t or anything else for `(error)'
// (keyboard.c safe_run_hook_funcall's internal_condition_case_n), and return what each returned, or
// `(caught CONDITION . DATA)` for one that signalled, in order. A member
// that returns `signal-in-then' makes the continuation itself signal,
// outside the protection.
defsubr! { name = "romacs--t2-protected", gnu = "keyboard.c:1925", effect = Global,
fn romacs_t2_protected(cx, conditions: Value, functions: Value) -> Step {
    call_next(cx, conditions, functions, Value::NIL)
}}

/// Call the first of TAIL, or return RESULTS, newest first, in order.
fn call_next(cx: &mut Leaf<'_>, conditions: Value, tail: Value, results: Value) -> Next {
    let Some((f, rest)) = cx.pair(tail) else { return Ok(Step::Done(reversed(cx, results))) };
    let saved = cx.step_vec(&[conditions, rest, results]);
    let protect = if conditions == Value::TRUE { &EVERYTHING } else { &ERRORS };
    Ok(Step::Protected { f, args: Vec::new(), protect, saved })
}
const EVERYTHING: Protect = Protect { guard: guard(Catches::Everything), then: returned, caught, thrown: returned, unwound: None, free_level: false };
const ERRORS: Protect = Protect { guard: guard(Catches::Errors), then: returned, caught, thrown: returned, unwound: None, free_level: false };
const fn guard(catches: Catches) -> Guard {
    Guard { catches, tag: None, bind: None }
}

fn returned(cx: &mut Leaf<'_>, value: Value, saved: &[Value]) -> Next {
    let &[conditions, rest, results] = saved else { unreachable!("three saved registers") };
    if value == cx.intern("signal-in-then") { return Err(Fault::Error("in then".into())); }
    let results = cx.cons(value, results);
    call_next(cx, conditions, rest, results)
}

fn caught(cx: &mut Leaf<'_>, object: Value, saved: &[Value]) -> Next {
    let &[conditions, rest, results] = saved else { unreachable!("three saved registers") };
    let tag = cx.intern("caught");
    let entry = cx.cons(tag, object);
    let results = cx.cons(entry, results);
    call_next(cx, conditions, rest, results)
}

fn reversed(cx: &mut Leaf<'_>, mut list: Value) -> Value {
    let mut out = Value::NIL;
    while let Some((car, cdr)) = cx.pair(list) {
        out = cx.cons(car, out);
        list = cdr;
    }
    out
}

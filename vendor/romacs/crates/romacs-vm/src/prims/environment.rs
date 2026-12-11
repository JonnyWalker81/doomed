use super::*;

defsubr! { name = "getenv-internal", gnu = "callproc.c:1765", effect = Reads,
fn getenv_internal(cx, variable: Value; optional env: Value) {
    let variable = cx.string_view(variable)?.bytes().to_vec();
    let explicit = cx.pair(env).is_some();
    let environment = if explicit { env } else { environment_value(cx, "process-environment")? };
    crate::host::lisp_env(if explicit { crate::host::EnvList::Explicit } else { crate::host::EnvList::Process }, &variable);
    if let Some(value) = lookup(cx, &variable, environment)? {
        return Ok(match value {
            Some(bytes) => environment_string(cx, bytes),
            None if explicit => Value::TRUE,
            None => Value::NIL,
        });
    }
    if !explicit && variable.split(|&byte| byte == 0).next() == Some(b"DISPLAY") {
        let initial = environment_value(cx, "initial-environment")?;
        crate::host::lisp_env(crate::host::EnvList::Initial, &variable);
        if let Some(Some(bytes)) = lookup(cx, &variable, initial)? {
            return Ok(environment_string(cx, bytes));
        }
    }
    Ok(Value::NIL)
}}

fn environment_string(cx: &mut Leaf<'_>, bytes: Vec<u8>) -> Value {
    let multibyte = crate::environment::multibyte(&bytes);
    cx.make_string(bytes, multibyte)
}

/// GNU egetenv: VARIABLE's value in `process-environment', None when unset.
pub(crate) fn egetenv(cx: &mut Leaf<'_>, variable: &str) -> std::result::Result<Option<Vec<u8>>, Fault> {
    let environment = environment_value(cx, "process-environment")?;
    crate::host::lisp_env(crate::host::EnvList::Process, variable.as_bytes());
    Ok(lookup(cx, variable.as_bytes(), environment)?.flatten())
}

fn environment_value(cx: &mut Leaf<'_>, name: &str) -> Out {
    cx.environment_list(name)
}

fn lookup(cx: &Leaf<'_>, name: &[u8], mut tail: Value) -> std::result::Result<Option<Option<Vec<u8>>>, Fault> {
    // FOR_EACH_TAIL_SAFE as fns_equal's `for_each_tail_step`, stepping
    // with the rest already in hand, and each entry read in place, as
    // GNU's SDATA: a copy of each cost ~80K a call over ~200 entries.
    let (mut tortoise, mut steps) = (tail, 0u64);
    while let Some((entry, rest)) = cx.pair(tail) {
        if let Some(entry) = cx.string_ref(entry) {
            if let Some(value) = entry_value(entry.bytes, name) {
                return Ok(Some(value.map(<[u8]>::to_vec)));
            }
        }
        tail = rest;
        if tail == tortoise { return Err(Fault::Circular(tail)); }
        steps += 1;
        if steps & 4095 == 0 && steps.is_power_of_two() { tortoise = tail; }
    }
    Ok(None)
}

// The entry of ENV that names VARIABLE, as env.el's `setenv-internal'
// matches \`VARIABLE\(=\|\'\) case-sensitively, scanning while the
// entries are strings: nil, or (PREV . CELL), CELL the matching cons and
// PREV the one before it, nil when CELL is ENV itself.  One pass in place:
// the Lisp loop's `string-match-p' per entry cost ~3K each.
defsubr! { name = "romacs--env-find", gnu = "env.el:106", effect = Pure,
fn env_find(cx, env: Value, variable: Value) {
    if cx.string_ref(variable).is_none() { return Err(Fault::Wrong("stringp", variable)); }
    let (mut tail, mut prev, mut tortoise, mut steps) = (env, Value::NIL, env, 0u64);
    while let Some((entry, rest)) = cx.pair(tail) {
        let Some(entry) = cx.string_ref(entry) else { break };
        let name = cx.string_ref(variable).expect("checked above");
        if names(&entry, &name) { return Ok(cx.cons(prev, tail)); }
        (prev, tail) = (tail, rest);
        if tail == tortoise { return Err(Fault::Circular(tail)); }
        steps += 1;
        if steps & 4095 == 0 && steps.is_power_of_two() { tortoise = tail; }
    }
    // The Lisp loop's `(car scan)' on a dotted tail.
    if tail != Value::NIL && cx.pair(tail).is_none() { return Err(Fault::Wrong("listp", tail)); }
    Ok(Value::NIL)
}}

/// What entry BYTES gives NAME: `Some(None)` for a bare NAME (unset),
/// `Some(Some(VALUE))` for NAME=VALUE, None for another variable.  The
/// byte after NAME is tested before the compare, as GNU's `getenv_internal_1`.
#[inline]
fn entry_value<'a>(bytes: &'a [u8], name: &[u8]) -> Option<Option<&'a [u8]>> {
    let n = name.len();
    match bytes.get(n) {
        None if bytes == name => Some(None),
        Some(b'=') if &bytes[..n] == name => Some(Some(&bytes[n + 1..])),
        _ => None,
    }
}

/// Whether ENTRY is NAME or starts NAME=, compared as characters, as the
/// regexp engine does: a unibyte string's byte from 128 is the raw-byte
/// character against multibyte text.  The same representation, or an
/// ASCII name, compares bytes.
fn names(entry: &crate::lstring::StrView<'_>, name: &crate::lstring::StrView<'_>) -> bool {
    if entry.multibyte == name.multibyte || name.bytes.is_ascii() {
        return entry_value(entry.bytes, name.bytes).is_some();
    }
    let raw = |multibyte: bool| move |c: u32| if !multibyte && c >= 0x80 { 0x3f_ff00 + c } else { c };
    let mut chars = entry.chars().map(raw(entry.multibyte));
    name.chars().map(raw(name.multibyte)).all(|c| chars.next() == Some(c)) && matches!(chars.next(), None | Some(0x3d))
}

// The names of the launch protocol's environment variables, a list of
// strings (`host::LAUNCH_MARKERS`): this process acts on each once, and
// neither its environment lists nor its children hold one.  A unit
// systemd-run starts takes the user manager's environment too, so its
// starter unsets these there.
defsubr! { name = "romacs--launch-markers", gnu = "romacs:process", effect = Pure,
fn launch_markers(cx) {
    let names: Vec<Value> = crate::host::LAUNCH_MARKERS.iter().map(|name| cx.string(name)).collect();
    Ok(names.into_iter().rev().fold(Value::NIL, |tail, name| cx.cons(name, tail)))
}}

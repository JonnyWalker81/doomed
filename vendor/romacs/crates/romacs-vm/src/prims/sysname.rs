//! GNU editfns.c's host-name value and callable accessor.
use super::*;

pub(crate) fn initial_value(vm: &mut Vm) -> Value {
    let host = crate::host::system_name().unwrap_or_else(|_| "unknown".into());
    let host = host.strip_suffix('\n').unwrap_or(&host).replace([' ', '\t'], "-");
    vm.allocate_object(data::Object::String(Box::new(
        data::LispString::from_bytes(host.into_bytes(), false))))
}

defsubr! { name = "system-name", gnu = "editfns.c:1283", effect = Reads,
fn system_name(cx) {
    let symbol = cx.intern("system-name");
    // GNU returns overrides verbatim, including nil and non-string objects.
    // Host-cache refresh is not implemented yet; see VM2-SYSNAME1.
    Ok(cx.variable_value(symbol)?.unwrap_or(Value::NIL))
}}

defsubr! { name = "emacs-pid", gnu = "editfns.c:1292", effect = Reads,
fn emacs_pid(_cx) {
    Ok(Value::integer(i64::from(crate::host::pid())).expect("pid is a fixnum"))
}}

// Fsleep_for: GNU waits in wait_reading_process_output, which also runs
// timers and reads subprocess output (prims/process_wait.rs).
defsubr! { name = "sleep-for", gnu = "dispnew.c:6894", effect = Global,
fn sleep_for(cx, seconds: Value; optional milliseconds: Value) -> Step {
    // extract_float: any integer or float.
    let mut duration = if let Some(n) = seconds.integer_value() { n as f64 }
        else if let Some(n) = cx.bigint_value(seconds) { if n.sign() == num_bigint::Sign::Minus { f64::NEG_INFINITY } else { f64::INFINITY } }
        else { cx.float_value(seconds).map_err(|_| Fault::Wrong("numberp", seconds))? };
    if milliseconds != Value::NIL {
        duration += milliseconds.integer_value().ok_or_else(|| Fault::Wrong("fixnump", milliseconds))? as f64 / 1000.0;
    }
    if duration > 0.0 {
        let wait = cx.intern("romacs--wait-reading-process-output");
        let end = cx.float(now() + duration.min(1e9));
        return slept(cx, Value::NIL, &[wait, end]);
    }
    Ok(Step::Done(Value::NIL))
}}

/// The wait returns as soon as it reads output, so wait again until the
/// end time saved after the wait function, as Fsleep_for loops.
fn slept(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let (wait, end) = (saved[0], saved[1]);
    let remaining = cx.float_value(end)? - now();
    if remaining <= 0.0 {
        return Ok(Step::Done(Value::NIL));
    }
    let limit = cx.float(remaining);
    let zero = Value::integer(0).expect("fixnum");
    Ok(Step::Call { f: wait, args: vec![limit, Value::NIL, zero], then: slept, saved: saved.to_vec() })
}

/// current_timespec, as `float-time' reads it.
fn now() -> f64 {
    crate::host::clock().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// emacs.c:658-666's Fcopy_sequence of the variable: a fresh string (or nil).
fn copied_variable(cx: &mut Leaf<'_>, name: &str) -> Out {
    let symbol = cx.intern(name);
    let value = cx.variable_value(symbol)?.unwrap_or(Value::NIL);
    if value == Value::NIL { return Ok(value); }
    let view = cx.string_view(value)?;
    let (bytes, multibyte) = (view.bytes().to_vec(), view.is_multibyte());
    Ok(cx.make_string(bytes, multibyte))
}

defsubr! { name = "invocation-name", gnu = "emacs.c:658", effect = Reads,
fn invocation_name(cx) { copied_variable(cx, "invocation-name") }}

defsubr! { name = "invocation-directory", gnu = "emacs.c:666", effect = Reads,
fn invocation_directory(cx) { copied_variable(cx, "invocation-directory") }}

// (romacs-runtime-epoch): the generation of the runtime tree this executable was built for.
defsubr! { name = "romacs-runtime-epoch", gnu = "romacs:runtime-epoch", effect = Reads,
fn romacs_runtime_epoch(cx) {
    Ok(cx.string(crate::host::RUNTIME_EPOCH))
}}

// (romacs-version): the Romacs release this executable was built as, the
// workspace's version (build.rs); `emacs-version' stays GNU's, for packages.
defsubr! { name = "romacs-version", gnu = "romacs:version", effect = Reads,
#[expect(clippy::unnecessary_wraps, reason = "a leaf primitive's body returns Out; a constant cannot fail")]
fn romacs_version(cx) {
    Ok(cx.string(env!("ROMACS_VERSION")))
}}

defsubr! { name = "byteorder", gnu = "data.c:3695", effect = Pure,
fn byteorder(_cx) { Ok(Value::integer(if cfg!(target_endian = "little") { 108 } else { 66 }).unwrap()) }}

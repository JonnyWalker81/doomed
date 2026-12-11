//! GNU process.c read_process_output, native: one read of a process's
//! channel, its text given to the filter. Output for
//! `internal-default-process-filter' that goes in quietly runs no Lisp, so
//! nothing need be kept around it: no match data, no current buffer, no
//! condition case (prims/process_filter.rs `insert_quietly'). Anything else
//! goes to the Lisp `romacs--handle-process-output'.
use super::*;
use crate::Known;
use crate::subprocess::Slot;

type Faulty<T> = std::result::Result<T, Fault>;

defsubr! { name = "romacs--read-process-output", gnu = "process.c:6259", effect = Global,
fn read_process_output(cx, proc: Value; optional from_wait: Value) -> Step {
    // Read PROC's channel once and give the text to its filter; answer the
    // byte count, negative after a failed read. FROM-WAIT applies the wait
    // loop's end-of-file and error handling.
    let result = cx.process_read(proc)?;
    let (nread, text) = cx.pair(result).unwrap_or((Value::integer(-1).map_err(Fault::Error)?, Value::NIL));
    if let Some(n) = nread.integer_value() && quiet_filter(cx, proc, n, text)? {
        if from_wait != Value::NIL { cx.process_read_done(proc, n, 0)?; }
        return Ok(Step::Done(nread));
    }
    let args = cx.step_vec(&[proc, nread, text, from_wait]);
    Ok(Step::Call { f: cx.known_symbol(Known::RomacsHandleProcessOutput), args, then: super::returned, saved: Vec::new() })
}}

/// Whether TEXT, N bytes read, went to PROC's default filter with no Lisp
/// run, as `romacs--handle-process-output' would leave it: one more of
/// `romacs--process-dispatches' spent, `deactivate-mark' as it was. Only
/// with `fast-read-process-output', as GNU's read_and_insert_process_output.
/// `disposed_quietly`, as a filter's write: one that claims nothing for
/// the running turn (`Vm::filtering`).
fn quiet_filter(cx: &mut Leaf<'_>, proc: Value, n: i64, text: Value) -> Faulty<bool> {
    cx.vm_mut().set_quiet_filter(true);
    let quiet = disposed_quietly(cx, proc, n, text);
    cx.vm_mut().set_quiet_filter(false);
    quiet
}

fn disposed_quietly(cx: &mut Leaf<'_>, proc: Value, n: i64, text: Value) -> Faulty<bool> {
    if n < 0 || !matches!(cx.kind(text), Kind::String | Kind::Bytes) { return Ok(false); }
    if cx.process_slot(proc, Slot::Filter)? != cx.known_symbol(Known::InternalDefaultProcessFilter) { return Ok(false); }
    if cx.known_value(Known::FastReadProcessOutput)?.is_none_or(|fast| fast == Value::NIL) { return Ok(false); }
    let Some(spent) = dispatch_spent(cx)? else { return Ok(false) };
    let Some(deactivate) = cx.known_value(Known::DeactivateMark)? else { return Ok(false) };
    // No text, no filter call.
    if cx.empty_text(text) { return Ok(true); }
    if !super::process_filter::insert_quietly(cx, proc, text)? { return Ok(false); }
    if let Some(left) = spent { cx.assign_unwatched(Known::RomacsProcessDispatches, left)?; }
    // Changed only by the quiet insertion, which found it unwatched.
    if cx.known_value(Known::DeactivateMark)? != Some(deactivate) {
        cx.assign_unwatched(Known::DeactivateMark, deactivate)?;
    }
    Ok(true)
}

/// `romacs--process-dispatches' after this call counts: Some(None) with no
/// bound, Some(Some(left)) with one, None where the count is not ours to
/// make (watched, or not a number).
fn dispatch_spent(cx: &mut Leaf<'_>) -> Faulty<Option<Option<Value>>> {
    let Some(bound) = cx.known_value(Known::RomacsProcessDispatches)? else { return Ok(None) };
    if bound == Value::NIL { return Ok(Some(None)); }
    let Some(n) = bound.integer_value() else { return Ok(None) };
    if !cx.known_unwatched(Known::RomacsProcessDispatches) { return Ok(None); }
    Ok(Some(Some(Value::integer(n - 1).map_err(Fault::Error)?)))
}

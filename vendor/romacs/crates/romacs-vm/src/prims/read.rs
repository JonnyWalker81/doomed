//! GNU reader entry point; delegates to the VM reader, not an evaluator shim.
use super::*;

defsubr! { name = "read-from-string", gnu = "lread.c:2511", effect = Global,
fn read_from_string(call, string: Value; optional start: Value, end: Value) -> Reader {
    from_string(call)
}}

defsubr! { name = "read", gnu = "lread.c:2457", effect = Global,
fn read(call; optional stream: Value) -> Reader {
    from_stream(call, false)
}}

defsubr! { name = "read-positioning-symbols", gnu = "lread.c:2484", effect = Global,
fn read_positioning_symbols(call; optional stream: Value) -> Reader {
    from_stream(call, true)
}}

use crate::prim::{Leaf, ReadCall, land};

/// `read-from-string': STRING's characters START to END read under the
/// engine's permission, as (OBJECT . POSITION).
fn from_string(call: ReadCall<'_, '_, '_, '_>) -> bool {
    let ReadCall { m, gc, start, argc, out } = call;
    let Some(spec) = m.leaf((start, argc, out), |vm, (start, argc, out)| {
        let arg = |i: usize| if i < argc { vm.mutator.stack[start + i] } else { Value::NIL };
        let (string, from, to) = (arg(0), arg(1), arg(2));
        match Leaf::new(vm).read_range(string, from, to) {
            Ok((a, b)) => {
                vm.mutator.external_roots.push(string);
                Some((vm.mutator.external_roots.len() - 1, a, b))
            }
            Err(fault) => {
                land(vm, out, Err(fault));
                None
            }
        }
    }) else { return true };
    crate::reader::read_string(m, Some(gc), spec, (out, spec.0, spec.1), |vm, (out, root, a), read| {
        let outcome = Leaf::new(vm).string_read(read, a);
        vm.mutator.external_roots.truncate(root);
        land(vm, out, outcome)
    })
}

/// `read': the next object of STREAM (`standard-input''s value for nil), read
/// under the engine's permission; with LOCATE, its symbols with position.
fn from_stream(call: ReadCall<'_, '_, '_, '_>, locate: bool) -> bool {
    let ReadCall { m, gc, start, argc, out } = call;
    if let Some((rest, at)) = m.leaf((start, argc), |vm, (start, argc)| {
        let stream = if argc > 0 { vm.mutator.stack[start] } else { Value::NIL };
        (stream == Value::NIL && Leaf::new(vm).read_stream(stream).is_err()).then(|| vm.loader.load_stream()).flatten()
    }) {
        return from_load(m, gc, &rest, at, out);
    }
    let Some(root) = m.leaf((start, argc, out), |vm, (start, argc, out)| {
        let stream = if argc > 0 { vm.mutator.stack[start] } else { Value::NIL };
        match Leaf::new(vm).read_stream(stream) {
            Ok(stream) => {
                vm.mutator.external_roots.push(stream);
                Some(vm.mutator.external_roots.len() - 1)
            }
            Err(fault) => {
                land(vm, out, Err(fault));
                None
            }
        }
    }) else { return true };
    crate::reader::read_stream(m, gc, (root, locate), (out, root), |vm, (out, root), read| {
        let stream = vm.mutator.external_roots[root];
        vm.mutator.external_roots.truncate(root);
        let outcome = Leaf::new(vm).stream_read(read, stream);
        land(vm, out, outcome)
    })
}

/// `read' of nil in a source load, where GNU's `standard-input' is the file
/// (lread.c readevalloop): the form at byte AT of the file, whose unread
/// bytes are REST; the load goes on after it.
fn from_load<'b>(m: &mut crate::brand::Mx<'_, 'b, crate::Vm>, gc: crate::brand::Gc<'_, 'b>, rest: &[u8], at: usize, out: &crate::gc::RootFrame) -> bool {
    crate::reader::read_next(m, gc, rest, (out, at), |vm, (out, at), read| {
        let outcome = match read {
            Ok(Some((value, _, used))) => {
                vm.loader.load_stream_read_to(at + used);
                Ok(value)
            }
            Ok(None) => Err(crate::prim::Fault::EndOfFile),
            Err((message, _)) => Err(crate::prim::Fault::ReadSyntax(message)),
        };
        land(vm, out, outcome)
    })
}

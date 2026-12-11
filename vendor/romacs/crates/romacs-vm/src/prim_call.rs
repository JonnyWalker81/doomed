//! How the engine calls each legacy primitive, decided once per primitive
//! instead of on every call: its kernel, the adapter its faults go through,
//! and whether a call site may run it with no activation.
//!
//! A call site caches its primitive's descriptor (`threaded::EntryCache`) and
//! stamps it with `Vm::world_version`, which every function-cell write
//! advances (`Vm::define_function`): a cached site calls the kernel without
//! resolving the symbol again, and any `fset`, `defalias`, advice or
//! `fmakunbound` anywhere makes it resolve once more. Other per-slot caches
//! (A3a's `t2_dispatch`) take the same two things: `legacy_call` and the
//! world-version contract.
use crate::{Primitive, Result, Value, Vm};
use std::sync::OnceLock;

/// A legacy primitive's kernel: the VM, the primitive, the first argument's
/// stack index and the argument count.
pub(crate) type Kernel = fn(&mut Vm, Primitive, usize, usize) -> Result<Value>;

/// The channel a primitive's faults take to become Lisp signals.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Adapter {
    /// The kernel's `Err` text, classified by `Vm::primitive_condition`.
    Plain,
    /// `error`: a typed condition built from its format arguments.
    DisplayError,
    /// `define-error`, `error-message-string`, `get`, `put`.
    Condition,
    /// The hash table primitives: `Vm::hash_call`'s signal.
    Hash,
    /// The search primitives: `Vm::regexp_call`'s signal.
    Regexp,
}

/// No activation on the happy path: the primitive runs no Lisp, reads no
/// stack frame and cannot collect, so nothing can see a missing frame; one
/// is recorded only when it fails (`threaded::cached_primitive`).
pub(crate) const NO_ACTIVATION: u8 = 1;

/// A legacy primitive as the engine calls it.
#[derive(Clone, Copy)]
pub(crate) struct CallDesc {
    pub(crate) kernel: Kernel,
    pub(crate) adapter: Adapter,
    pub(crate) flags: u8,
}

/// P's descriptor.
pub(crate) fn legacy_call(p: Primitive) -> &'static CallDesc {
    static TABLE: OnceLock<Vec<CallDesc>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = vec![describe(Primitive::Car); crate::legacy_primitive_count()];
        for p in crate::legacy_primitives() {
            table[p as usize] = describe(p);
        }
        table
    });
    &table[p as usize]
}

fn describe(p: Primitive) -> CallDesc {
    CallDesc { kernel: crate::threaded::primitive_target(p), adapter: adapter(p), flags: flags(p) }
}

fn adapter(p: Primitive) -> Adapter {
    use Primitive::*;
    match p {
        DisplayError => Adapter::DisplayError,
        DefineError | ErrorMessage | Get | Put => Adapter::Condition,
        p if crate::hash::is_hash_primitive(p) => Adapter::Hash,
        p if crate::regexp::is_regexp_primitive(p) => Adapter::Regexp,
        _ => Adapter::Plain,
    }
}

/// Audited: these run no Lisp (a table's test is native: Romacs has no Lisp
/// test functions), read no frame and do not collect.
fn flags(p: Primitive) -> u8 {
    use Primitive::*;
    match p {
        Gethash | Puthash | Remhash | HashTableCount | SymbolValue | Aref | Assq | Get
        | BufferSubstring | MatchString => NO_ACTIVATION,
        _ => 0,
    }
}

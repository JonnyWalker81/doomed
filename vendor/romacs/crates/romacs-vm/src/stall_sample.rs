//! Which native primitive or runtime phase the evaluator is running right now,
//! published in one static atomic (`ACTIVE_NATIVE`) so the stall watchdog can
//! read it directly from its own thread with no signal, no `Vm` field, and no
//! `unsafe`.
//!
//! Pure Lisp loops poll every 10,000 engine steps (`threaded::poll_resume`) and
//! answer cooperative inspections (`host::inspect_*`) with a full backtrace.
//! Non-polling native stretches do not poll; storing the active tag-6 primitive
//! `Value` (or a runtime phase sentinel such as `<gc>`) in `ACTIVE_NATIVE` lets
//! the watchdog name the stuck primitive immediately via the `'static` table
//! `prim::name`, while `/proc/self/task/TID/stat` and `wchan` separate running
//! compute from blocked waits.
use crate::Value;
use std::sync::atomic::{AtomicU64, Ordering};

/// Sentinel in `ACTIVE_NATIVE` while a garbage collection runs.
/// Cannot collide with a tag-6 primitive `Value` (whose low 3 bits are 6).
pub(crate) const GC: u64 = 1;

/// The active native primitive's tag-6 `Value` bits (or a runtime sentinel),
/// or `0` when the evaluator is running Lisp or idle.
static ACTIVE_NATIVE: AtomicU64 = AtomicU64::new(0);

/// Publish ID on entry to a hot leaf primitive (where `ACTIVE_NATIVE` is 0).
#[inline]
pub(crate) fn set_leaf(id: u64) {
    ACTIVE_NATIVE.store(id, Ordering::Relaxed);
}

/// Clear `ACTIVE_NATIVE` on return from a hot leaf primitive.
#[inline]
pub(crate) fn clear_leaf() {
    ACTIVE_NATIVE.store(0, Ordering::Relaxed);
}

/// Scoped update of `ACTIVE_NATIVE` for nested, re-entrant, or unwinding paths
/// (`execute_args`, generated/reader primitives, GC), restoring the prior value
/// on drop.
pub(crate) struct NativeGuard(u64);
impl NativeGuard {
    #[inline]
    pub(crate) fn enter(id: u64) -> Self {
        let prev = ACTIVE_NATIVE.load(Ordering::Relaxed);
        ACTIVE_NATIVE.store(id, Ordering::Relaxed);
        Self(prev)
    }
}
impl Drop for NativeGuard {
    #[inline]
    fn drop(&mut self) {
        ACTIVE_NATIVE.store(self.0, Ordering::Relaxed);
    }
}

/// Reset `ACTIVE_NATIVE` to `0` (session teardown or after a fork).
pub fn clear() {
    ACTIVE_NATIVE.store(0, Ordering::Relaxed);
}

/// The name of the native primitive or runtime phase currently executing on
/// the evaluator thread, or `None` when running Lisp or idle. Safe to call
/// from any thread at any time: reads only the static atomic and `'static`
/// primitive metadata.
#[must_use]
pub fn current_native() -> Option<&'static str> {
    match ACTIVE_NATIVE.load(Ordering::Relaxed) {
        0 => None,
        GC => Some("<gc>"),
        bits => crate::prim::name(Value(bits)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_guard_nests_and_restores() {
        if !crate::alone_tests::in_child() { return; }
        let _turn = crate::inspect::tests::inspection();
        clear();
        assert_eq!(current_native(), None);
        {
            let _gc = NativeGuard::enter(GC);
            assert_eq!(current_native(), Some("<gc>"));
            {
                let _lisp = NativeGuard::enter(0);
                assert_eq!(current_native(), None);
            }
            assert_eq!(current_native(), Some("<gc>"));
        }
        assert_eq!(current_native(), None);
    }
}

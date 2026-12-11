//! A primitive's side of the native quit poll (`Vm::native_poll`): which
//! primitives' loops may quit, and the poll their loops call.
use crate::prim::{Fault, Leaf};

impl Leaf<'_> {

    /// BODY, a primitive's work Lisp called, whose native loops stop
    /// consistently at their polls: a C-g there quits, leaving what the loop
    /// did standing, as GNU's `maybe_quit` in a C loop does. The same loops
    /// reached from redisplay, outside this scope, answer inspections only.
    /// GNU's display iterator quits nowhere; `vertical-motion` over a long
    /// buffer should.
    #[expect(clippy::inline_always, reason = "vconcat's entry grants it every call: out of line its short call measured +1.4 % instructions:u over the code before the poll, inlined -0.7 %")]
    #[inline(always)]
    pub(crate) fn quittable<T>(&mut self, body: impl FnOnce(&mut Self) -> std::result::Result<T, Fault>) -> std::result::Result<T, Fault> {
        let outer = std::mem::replace(&mut self.vm.mutator.native_quit, true);
        let result = body(self);
        self.vm.mutator.native_quit = outer;
        result
    }

    /// `Vm::native_poll`.
    pub(crate) fn native_poll(&mut self) -> std::result::Result<(), Fault> {
        self.vm.native_poll()
    }

    /// `Vm::block` from a leaf: a wait no other turn can run beside.
    pub(crate) fn block(&mut self, wait: &crate::quit::WaitRecord) -> std::io::Result<Vec<i16>> {
        self.vm.block(wait)
    }

    /// `Vm::native_stop`.
    pub(crate) fn native_stop(&self) -> crate::quit::NativeStop {
        self.vm.native_stop()
    }
}

pub(crate) use crate::quit::{POLL_STEPS, Steps};

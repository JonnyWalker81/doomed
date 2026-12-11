//! A lowered instruction, split by how often it is read. Dispatch reads
//! `Inst`, 32 bytes and two to a cache line: the handler and the operands
//! its typed handler takes. `Cold` keeps the rest, one per instruction
//! beside the code (`threaded_code.rs`): the checked operation, a kernel's
//! other cases, a primitive call's target and a direct kernel's cell
//! version. A slow path finds an instruction's `Cold` by the index it
//! carries (`Engine::cold`); validation alone writes an `Inst`
//! (`code::validate`), from the operation it checked.
use super::{audited, sealed, Engine, Handler, Op, Vm, K_FUNCTION, K_RES};
use crate::Value;

/// How an instruction calls, as `call_window` and `trace_call` read the
/// callee and its arguments without its `Cold`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum CallKind {
    /// No call.
    None,
    /// `Op::Direct`: the symbol at slot `b`, arguments `c..c+d`.
    Direct,
    /// `Op::Sealed`: the same, a byte-op primitive.
    Sealed,
    /// `Op::Call`: the callee in register `b`, arguments `c..c+d`.
    Call,
    /// `Op::MapCall`: the callee in register `b`, one argument at `c`.
    Map,
}

const KIND_SHIFT: u32 = 29;
/// The bits of `Inst::tag` below its `CallKind`, which hold its index.
const AT_MASK: u32 = (1 << KIND_SHIFT) - 1;
/// `K_CODE`'s site: no entry cache's index.
pub(super) const K_SITE: usize = u32::MAX as usize;
/// The most instructions one function's code may have: `at` fills the bits
/// below its `CallKind`.
pub(super) const MAX_LEN: usize = AT_MASK as usize + 1;

/// The hot half of an instruction (`inst_is_32_bytes`). Its operands are
/// registers, slots, ids and counts in 32 bits, named by role:
/// `a` a destination or the register an op tests or returns; `b` a second
/// register, a callee register, a symbol slot or a function id; `c` a window
/// start, a map cursor, a variable slot or a capture site; `d` an argument
/// count or a branch distance. A `Const` keeps its Value where `c` and `d`
/// would be. Aligned so that no instruction straddles a cache line.
#[derive(Clone, Copy)]
#[repr(C, align(32))]
pub(super) struct Inst {
    pub(super) handler: Handler,
    /// Its index in its code, below `MAX_LEN`, and its `CallKind` above.
    tag: u32,
    /// Its entry cache (`Program::entries`); `K_SITE` in `K_CODE`.
    pub(super) site: u32,
    pub(super) a: u32,
    pub(super) b: u32,
    /// `c` in the low half and `d` in the high, or a `Const`'s Value.
    w: u64,
}

impl Inst {
    /// Instruction AT, of KIND, at SITE: no operand yet, and the
    /// terminator's handler until validation installs one.
    #[expect(clippy::cast_possible_truncation, reason = "AT is below MAX_LEN: validation refuses longer code")]
    pub(super) const fn new(at: usize, kind: CallKind, site: u32) -> Inst {
        Inst { handler: audited::terminator, tag: at as u32 | (kind as u32) << KIND_SHIFT, site, a: 0, b: 0, w: 0 }
    }
    /// `K_CODE`'s instruction AT, running HANDLER on the continuation's result register.
    #[expect(clippy::cast_possible_truncation, reason = "K_RES is a register of the continuation's small frame")]
    pub(super) const fn k(handler: Handler, at: usize) -> Inst {
        let mut inst = Inst::new(at, CallKind::None, u32::MAX);
        inst.handler = handler;
        inst.a = K_RES as u32;
        inst
    }
    /// Its index in its code.
    #[inline]
    pub(super) fn at(&self) -> usize {
        (self.tag & AT_MASK) as usize
    }
    #[inline]
    pub(super) fn call_kind(&self) -> CallKind {
        match self.tag >> KIND_SHIFT {
            1 => CallKind::Direct,
            2 => CallKind::Sealed,
            3 => CallKind::Call,
            4 => CallKind::Map,
            _ => CallKind::None,
        }
    }
    #[inline]
    #[expect(clippy::cast_possible_truncation, reason = "c is the low half of w")]
    pub(super) fn c(&self) -> u32 {
        self.w as u32
    }
    #[inline]
    pub(super) fn d(&self) -> u32 {
        (self.w >> 32) as u32
    }
    /// A branch's distance to its target, in instructions.
    #[inline]
    pub(super) fn branch(&self) -> i32 {
        self.d().cast_signed()
    }
    /// A `Const`'s Value.
    #[inline]
    pub(super) fn value(&self) -> Value {
        Value(self.w)
    }
    pub(super) fn set_c(&mut self, c: u32) {
        self.w = (self.w & !u64::from(u32::MAX)) | u64::from(c);
    }
    pub(super) fn set_d(&mut self, d: u32) {
        self.w = (self.w & u64::from(u32::MAX)) | u64::from(d) << 32;
    }
    pub(super) fn set_value(&mut self, value: Value) {
        self.w = value.0;
    }
    /// The first argument and the count of the call it makes, if it makes one.
    pub(super) fn call_window(&self) -> Option<(usize, usize)> {
        match self.call_kind() {
            CallKind::None => None,
            CallKind::Map => Some((self.c() as usize, 1)),
            _ => Some((self.c() as usize, self.d() as usize)),
        }
    }
}

/// The cold half of an instruction, read off dispatch's path.
#[derive(Clone, Copy)]
pub(super) struct Cold {
    /// The operation validation checked.
    pub(super) op: Op,
    /// A typed handler's other cases, or a direct call's kernel
    /// (`audited::legacy`, `audited::invoke_direct`).
    pub(super) kernel: Handler,
    /// A sealed call's primitive, or the primitive a direct call's kernel is of.
    pub(super) target: Value,
    /// The function-cell version a direct call's kernel was chosen under.
    pub(super) version: u64,
}

impl Cold {
    const fn of(op: Op) -> Cold {
        Cold { op, kernel: audited::terminator, target: Value::NIL, version: 0 }
    }
    /// Every Value it holds, in place.
    pub(super) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        visit(&mut self.target);
        self.op.visit_values(visit);
    }
}

/// `K_CODE`'s cold halves: no instruction there reads one but by its op.
pub(super) static K_COLD: [Cold; 6] = [const { Cold::of(Op::Return(K_RES)) }; 6];

/// An operation lowered for validation: its entry-cache site and its cold half.
#[derive(Clone, Copy)]
pub(super) struct Lowered {
    pub(super) site: usize,
    pub(super) cold: Cold,
}

/// OP lowered, with the primitive a sealed call makes and the kernel a
/// direct call's symbol holds now; its site is the caller's to give.
pub(super) fn lower(vm: &Vm, op: Op) -> Lowered {
    let mut cold = Cold::of(op);
    match op {
        Op::Sealed(_, b, _, e) => {
            cold.target = sealed::target(&vm.symbol_names[b], e).expect("sealed call of a byte-op primitive");
        }
        // Validation specializes it (`audited::t_direct_kernel`) while
        // slot B holds a non-macro primitive with a kernel.
        Op::Direct(_, b, _, e) => {
            let slot = &vm.slots[b];
            if !slot.is_macro && super::code::kernel(slot.function, e).is_some() {
                cold.target = slot.function;
                cold.version = slot.version;
            }
        }
        _ => {}
    }
    Lowered { site: 0, cold }
}

impl Engine<'_> {
    /// The cold half of instruction AT of the running function's code,
    /// which PC is.
    #[inline]
    pub(super) fn cold(&self, at: usize, pc: *const Inst) -> &Cold {
        if self.function == K_FUNCTION {
            return &K_COLD[at];
        }
        let code = &self.code[self.function];
        debug_assert!(code.at(at).is_some_and(|i| std::ptr::eq(i, pc)), "a cold read of another function's instruction");
        code.cold(at)
    }
}

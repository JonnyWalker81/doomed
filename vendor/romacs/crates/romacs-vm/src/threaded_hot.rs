//! The hot handlers, about 85% of the ops a Lisp benchmark runs, as safe
//! Rust over the audited core's capabilities (`threaded_audited.rs`,
//! lisp-speed.md §13.6). A window is a `[Value; 257]` indexed by byte
//! operands, or one past a byte for a kernel's second argument, so no bounds
//! check is emitted; a frame whose operands do not
//! fit a byte takes the `_wide` handler, through the validated slot
//! (`Regs::slot`). Each handler ends in one dispatch in tail position, with
//! no `Drop` or address-taken local across it, so it compiles to a jump
//! (`tools/check_threading.py` checks).
#![forbid(unsafe_code)]
use super::audited::{
    cold_lend, direct_call, direct_miss, go, invoke, invoke_call, invoke_direct, invoke_prim,
    legacy, mapped_half, not_fixnums, poll, return_fast, return_slow, sealed, slow, stop, Branch,
    Bytes, Call, Closure, Cold, Direct, FloatOp, Hot, Kernel, Map, Pc, PointOp, Prim, Regs, Step,
    ThroughOp, TraversalOp, TypePred, Vars, Wides,
};
use super::Value;
use crate::symbols::with_pos::{heap_object, may_be_positioned};

macro_rules! truth {
    ($c:expr) => {
        if $c { Value::TRUE } else { Value::NIL }
    };
}

#[inline]
pub(super) fn t_mov<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Bytes>) -> Value {
    let regs = r.window(&mut e);
    regs[pc.a()] = regs[pc.b()];
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_mov_wide<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Wides>) -> Value {
    let value = *r.slot(&mut e, pc.wide_b());
    *r.slot(&mut e, pc.wide_a()) = value;
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_constant<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Bytes>) -> Value {
    r.window(&mut e)[pc.a()] = pc.value();
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_constant_wide<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Wides>) -> Value {
    *r.slot(&mut e, pc.wide_a()) = pc.value();
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_unless<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Bytes>) -> Value {
    let to = if r.window(&mut e)[pc.a()] == Value::NIL { pc.branch() } else { pc.next() };
    go(e, r, to)
}
#[inline]
pub(super) fn t_unless_wide<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Wides>) -> Value {
    let to = if *r.slot(&mut e, pc.wide_a()) == Value::NIL { pc.branch() } else { pc.next() };
    go(e, r, to)
}
/// A backward jump spends the engine's budget, and polls when it is gone.
#[inline]
pub(super) fn t_jump<'f>(mut e: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Branch>) -> Value {
    let to = pc.branch();
    if pc.is_back(&to) && e.spend() {
        return poll(e, r, to);
    }
    go(e, r, to)
}

/// `romacs--map-list`'s turn: while the count is a positive fixnum and the
/// tail a cons, the function on the tail's car, as `mapcar1` calls it;
/// else out of the loop. The tail moves on only after the call
/// (`t_map_next`), as GNU's does, so a callee that changes the cell it was
/// given changes what the loop visits next.
#[inline]
pub(super) fn t_map_call<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Map>) -> Value {
    let count = *r.slot(&mut e, pc.count());
    let tail = *r.slot(&mut e, pc.tail());
    // A fixnum is tagged 1 in its low two bits; a positive one is above 1.
    if count.0 & 3 == 1 && count.0.cast_signed() > 1
        && let Some((car, _)) = e.cons(tail)
    {
        *r.slot(&mut e, pc.argument()) = car;
        let target = *r.slot(&mut e, pc.callee());
        return invoke(e, r, pc, target);
    }
    go(e, r, pc.branch())
}
/// `romacs--map-list`'s back edge: the tail to its cdr (a cons, as the turn
/// checked) and the count one less, then the jump back, which spends the
/// budget as any loop's does. A count that is not a fixnum (code no
/// `MapCall` checked) ends the walk rather than becoming another type.
#[inline]
pub(super) fn t_map_next<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Map>) -> Value {
    let tail = *r.slot(&mut e, pc.tail());
    *r.slot(&mut e, pc.tail()) = e.cons(tail).map_or(Value::NIL, |(_, cdr)| cdr);
    let count = r.slot(&mut e, pc.count());
    *count = if count.0 & 3 == 1 { Value(count.0.wrapping_sub(4)) } else { Value(1) };
    let to = pc.branch();
    if e.spend() {
        return poll(e, r, to);
    }
    go(e, r, to)
}

/// `car' or `cdr' of a private cons or nil; the kernel takes the rest.
macro_rules! half {
    ($name:ident, $field:tt) => {
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Kernel>) -> Value {
            let x = r.window(&mut e)[pc.d()];
            if x.0 & 7 == 3 {
                if let Some(pair) = e.pair((x.0 >> 3) as usize) {
                    let value = pair.$field;
                    r.window(&mut e)[pc.a()] = value;
                    return go(e, r, pc.next());
                }
            } else if x == Value::NIL {
                r.window(&mut e)[pc.a()] = Value::NIL;
                return go(e, r, pc.next());
            }
            legacy(e, r, pc)
        }
    };
}
half!(t_car, 0);
half!(t_cdr, 1);

/// A kernel's fixnum case: X at D, Y at D+1 (or 1 for the unary ones);
/// anything else, an overflow included, is the kernel's.
macro_rules! fixnums {
    ($name:ident, $y:expr, |$x:ident, $yv:ident| $body:expr) => {
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Kernel>) -> Value {
            let regs = r.window(&mut e);
            let $x = regs[pc.d()];
            let $yv: Value = $y(regs, pc);
            // Both tags at once: a fixnum less one has clear low bits.
            if ($x.0.wrapping_sub(1) | $yv.0.wrapping_sub(1)) & 3 != 0 {
                return legacy(e, r, pc);
            }
            let result: Option<Value> = $body;
            match result {
                Some(v) => {
                    regs[pc.a()] = v;
                    go(e, r, pc.next())
                }
                None => legacy(e, r, pc),
            }
        }
    };
}
#[inline]
fn second(regs: &[Value; 257], pc: Pc<'_, Kernel>) -> Value {
    regs[pc.d() + 1]
}
#[inline]
fn one(_: &[Value; 257], _: Pc<'_, Kernel>) -> Value {
    Value(5)
}
fixnums!(t_add, second, |x, y| x.0.cast_signed().checked_add((y.0 - 1).cast_signed()).map(|n| Value(n.cast_unsigned())));
fixnums!(t_sub, second, |x, y| x.0.cast_signed().checked_sub((y.0 - 1).cast_signed()).map(|n| Value(n.cast_unsigned())));
fixnums!(t_mul, second, |x, y| (x.0.cast_signed() >> 2).checked_mul(y.0.cast_signed() >> 2).and_then(Value::fixnum));
fixnums!(t_inc, one, |x, _y| x.0.cast_signed().checked_add(4).map(|n| Value(n.cast_unsigned())));
fixnums!(t_dec, one, |x, _y| x.0.cast_signed().checked_sub(4).map(|n| Value(n.cast_unsigned())));
fixnums!(t_less, second, |x, y| Some(truth!(x.0.cast_signed() < y.0.cast_signed())));
fixnums!(t_greater, second, |x, y| Some(truth!(x.0.cast_signed() > y.0.cast_signed())));
fixnums!(t_less_equal, second, |x, y| Some(truth!(x.0.cast_signed() <= y.0.cast_signed())));
fixnums!(t_greater_equal, second, |x, y| Some(truth!(x.0.cast_signed() >= y.0.cast_signed())));
fixnums!(t_equal, second, |x, y| Some(truth!(x == y)));
fixnums!(t_divide, second, |x, y| (x.0.cast_signed() >> 2).checked_div(y.0.cast_signed() >> 2).and_then(Value::fixnum));

#[inline]
pub(super) fn t_null<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Kernel>) -> Value {
    let regs = r.window(&mut e);
    regs[pc.a()] = truth!(regs[pc.d()] == Value::NIL);
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_consp<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Kernel>) -> Value {
    let regs = r.window(&mut e);
    regs[pc.a()] = truth!(regs[pc.d()].0 & 7 == 3);
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_eq<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Kernel>) -> Value {
    let regs = r.window(&mut e);
    let (x, y) = (regs[pc.d()], regs[pc.d() + 1]);
    let holds = x == y || (may_be_positioned(x, y) && e.sympos_eq(x, y));
    r.window(&mut e)[pc.a()] = truth!(holds);
    go(e, r, pc.next())
}

/// A capture cell's index, if V names one.
#[inline]
fn cell(v: Value) -> Option<usize> {
    v.tag_is(5).then(|| v.payload() as usize)
}
/// A late binding's value, V its register's: its cell's, or V itself where
/// the binding was unboxed (no closure shares it).
#[inline]
fn late_get(e: &Hot<'_, '_, '_>, v: Value) -> Value {
    cell(v).map_or(v, |i| e.capture_cell(i))
}
/// `late_get` without a call: V itself or an unpaired cell's value; None
/// for a paired cell, whose read is the general path's.
#[inline]
fn late_read(e: &Hot<'_, '_, '_>, v: Value) -> Option<Value> {
    match cell(v) {
        Some(i) => e.unpaired_cell(i),
        None => Some(v),
    }
}

// Late bindings (`Op::BindLate`): the common case, a binding made lexically,
// stays here; a dynamic one, or a paired cell, takes the general path.
#[inline]
pub(super) fn t_bind_late<'f>(e: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    if e.special(pc.slot()) {
        return slow(e, r, pc);
    }
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_unbind_late<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    let v = *r.slot(&mut e, pc.wide_a());
    if !late_read(&e, v).is_some_and(|v| v != Value::UNBOUND) {
        return slow(e, r, pc);
    }
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_read_late<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    let v = *r.slot(&mut e, pc.wide_b());
    match late_read(&e, v) {
        Some(v) if v != Value::UNBOUND => *r.slot(&mut e, pc.wide_a()) = v,
        _ => return slow(e, r, pc),
    }
    go(e, r, pc.next())
}
/// Whether a late binding is dynamic now: its register's value unbound.
#[inline]
pub(super) fn t_late_forwarded<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    let v = *r.slot(&mut e, pc.wide_b());
    let forwarded = truth!(late_get(&e, v) == Value::UNBOUND);
    *r.slot(&mut e, pc.wide_a()) = forwarded;
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_write_late<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    let binding = *r.slot(&mut e, pc.wide_a());
    if late_get(&e, binding) == Value::UNBOUND {
        return slow(e, r, pc);
    }
    let value = *r.slot(&mut e, pc.wide_b());
    match cell(binding) {
        Some(i) => e.set_capture_cell(i, value),
        None => *r.slot(&mut e, pc.wide_a()) = value,
    }
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_read_cell<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    let Some(i) = cell(*r.slot(&mut e, pc.wide_b())) else {
        return e.fail("cell required");
    };
    let value = e.capture_cell(i);
    *r.slot(&mut e, pc.wide_a()) = value;
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_write_cell<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    let Some(i) = cell(*r.slot(&mut e, pc.wide_a())) else {
        return e.fail("cell required");
    };
    let value = *r.slot(&mut e, pc.wide_b());
    e.set_capture_cell(i, value);
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_cell<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    let value = *r.slot(&mut e, pc.wide_a());
    let index = e.alloc_cell(value);
    *r.slot(&mut e, pc.wide_a()) = Value::reference(index, 5);
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_assign_global<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    let value = *r.slot(&mut e, pc.wide_a());
    if e.set_global_now(pc.slot(), value) {
        return go(e, r, pc.next());
    }
    slow(e, r, pc)
}
#[inline]
pub(super) fn t_bind<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    let value = *r.slot(&mut e, pc.wide_a());
    match e.bind_step(pc.slot(), value) {
        Step::Done => go(e, r, pc.next()),
        Step::Slow => slow(e, r, pc),
        Step::Stop(s) => stop(e, s),
    }
}
#[inline]
pub(super) fn t_unbind<'f>(mut e: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    match e.unbind_step(pc.slot()) {
        Step::Done => go(e, r, pc.next()),
        Step::Slow => slow(e, r, pc),
        Step::Stop(s) => stop(e, s),
    }
}
#[inline]
pub(super) fn t_global<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Vars>) -> Value {
    let value = e.global_now(pc.slot());
    if value == Value::UNBOUND {
        return slow(e, r, pc);
    }
    *r.slot(&mut e, pc.wide_a()) = value;
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_return<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Wides>) -> Value {
    if e.ret_needs_slow() {
        return return_slow(e, pc);
    }
    let value = *r.slot(&mut e, pc.wide_a());
    return_fast(e, value)
}
#[inline]
pub(super) fn t_call<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Call>) -> Value {
    let target = *r.slot(&mut e, pc.callee());
    invoke_call(e, r, pc, target)
}
#[inline]
pub(super) fn t_sealed_call<'f>(e: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    invoke_prim(e, r, pc)
}
#[inline]
pub(super) fn t_cold<'f>(mut e: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Cold>) -> Value {
    match e.cold_step(pc) {
        Step::Done => go(e, r, pc.next()),
        Step::Slow => cold_lend(e, pc),
        Step::Stop(s) => stop(e, s),
    }
}
#[inline]
pub(super) fn t_closure<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Closure>) -> Value {
    let value = e.make_closure(&r, pc.function(), pc.site());
    *r.slot(&mut e, pc.dest()) = value;
    go(e, r, pc.next())
}
/// A named call without a specialized kernel, dispatched via its site cache.
#[inline]
pub(super) fn t_direct<'f>(e: Hot<'f, '_, '_>, _r: Regs<'f>, pc: Pc<'f, Direct>) -> Value {
    direct_call(e, pc)
}
/// A named call specialized to a kernel while its symbol slot's version holds.
#[inline]
pub(super) fn t_direct_kernel<'f>(e: Hot<'f, '_, '_>, r: Regs<'f>, pc: Pc<'f, Direct>) -> Value {
    if e.slot_version_matches(pc.slot(), pc.version(&e)) {
        invoke_direct(e, r, pc)
    } else {
        direct_miss(e, r, pc)
    }
}

/// A numeric kernel's non-fixnum fallback: `Vm::float_kernel`, else `sealed`.
macro_rules! not_fixnums_handlers {
    ($($name:ident => $op:ident),* $(,)?) => {$(
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let Some(d0) = pc.arg(0) else { return sealed(e, r, pc); };
            let x = *r.slot(&mut e, d0);
            let y = pc.arg(1).map_or(Value(5), |d1| *r.slot(&mut e, d1));
            let value = e.float_kernel(FloatOp::$op, x, y);
            if value == Value::UNBOUND {
                return sealed(e, r, pc);
            }
            *r.slot(&mut e, pc.dest()) = value;
            go(e, r, pc.next())
        }
    )*};
}
not_fixnums_handlers!(
    t_not_fixnums_add => Add,
    t_not_fixnums_sub => Sub,
    t_not_fixnums_mul => Mul,
    t_not_fixnums_div => Div,
    t_not_fixnums_less => Less,
    t_not_fixnums_greater => Greater,
    t_not_fixnums_less_equal => LessEqual,
    t_not_fixnums_greater_equal => GreaterEqual,
    t_not_fixnums_equal => Equal,
);

/// Wide/direct numeric kernels (`Prim`): fast fixnum path, float fallback out of line.
macro_rules! fixnums_wide {
    ($name:ident, $op:ident, unary, |$x:ident, $yv:ident| $body:expr) => {
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let Some(d0) = pc.arg(0) else { return sealed(e, r, pc); };
            let $x = *r.slot(&mut e, d0);
            let $yv = Value(5);
            if $x.0.wrapping_sub(1) & 3 != 0 {
                return not_fixnums(e, r, pc, FloatOp::$op);
            }
            match $body {
                Some(v) => {
                    *r.slot(&mut e, pc.dest()) = v;
                    go(e, r, pc.next())
                }
                None => sealed(e, r, pc),
            }
        }
    };
    ($name:ident, $op:ident, binary, |$x:ident, $yv:ident| $body:expr) => {
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let (Some(d0), Some(d1)) = (pc.arg(0), pc.arg(1)) else { return sealed(e, r, pc); };
            let $x = *r.slot(&mut e, d0);
            let $yv = *r.slot(&mut e, d1);
            if ($x.0.wrapping_sub(1) | $yv.0.wrapping_sub(1)) & 3 != 0 {
                return not_fixnums(e, r, pc, FloatOp::$op);
            }
            match $body {
                Some(v) => {
                    *r.slot(&mut e, pc.dest()) = v;
                    go(e, r, pc.next())
                }
                None => sealed(e, r, pc),
            }
        }
    };
}
fixnums_wide!(t_add_wide, Add, binary, |x, y| x.0.cast_signed().checked_add((y.0 - 1).cast_signed()).map(|n| Value(n.cast_unsigned())));
fixnums_wide!(t_sub_wide, Sub, binary, |x, y| x.0.cast_signed().checked_sub((y.0 - 1).cast_signed()).map(|n| Value(n.cast_unsigned())));
fixnums_wide!(t_mul_wide, Mul, binary, |x, y| (x.0.cast_signed() >> 2).checked_mul(y.0.cast_signed() >> 2).and_then(Value::fixnum));
fixnums_wide!(t_inc_wide, Add, unary, |x, _y| x.0.cast_signed().checked_add(4).map(|n| Value(n.cast_unsigned())));
fixnums_wide!(t_dec_wide, Sub, unary, |x, _y| x.0.cast_signed().checked_sub(4).map(|n| Value(n.cast_unsigned())));
fixnums_wide!(t_less_wide, Less, binary, |x, y| Some(truth!(x.0.cast_signed() < y.0.cast_signed())));
fixnums_wide!(t_greater_wide, Greater, binary, |x, y| Some(truth!(x.0.cast_signed() > y.0.cast_signed())));
fixnums_wide!(t_less_equal_wide, LessEqual, binary, |x, y| Some(truth!(x.0.cast_signed() <= y.0.cast_signed())));
fixnums_wide!(t_greater_equal_wide, GreaterEqual, binary, |x, y| Some(truth!(x.0.cast_signed() >= y.0.cast_signed())));
fixnums_wide!(t_equal_wide, Equal, binary, |x, y| Some(truth!(x == y)));
fixnums_wide!(t_divide_wide, Div, binary, |x, y| (x.0.cast_signed() >> 2).checked_div(y.0.cast_signed() >> 2).and_then(Value::fixnum));

/// Pure VM read kernels; UNBOUND hands the call to `sealed`.
macro_rules! through_handlers {
    (unary $($name:ident => $op:ident),* $(,)?) => {$(
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let Some(d0) = pc.arg(0) else { return sealed(e, r, pc); };
            let x = *r.slot(&mut e, d0);
            let value = e.through(ThroughOp::$op, x, Value::NIL);
            if value == Value::UNBOUND {
                return sealed(e, r, pc);
            }
            *r.slot(&mut e, pc.dest()) = value;
            go(e, r, pc.next())
        }
    )*};
    (binary $($name:ident => $op:ident),* $(,)?) => {$(
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let (Some(d0), Some(d1)) = (pc.arg(0), pc.arg(1)) else { return sealed(e, r, pc); };
            let x = *r.slot(&mut e, d0);
            let y = *r.slot(&mut e, d1);
            let value = e.through(ThroughOp::$op, x, y);
            if value == Value::UNBOUND {
                return sealed(e, r, pc);
            }
            *r.slot(&mut e, pc.dest()) = value;
            go(e, r, pc.next())
        }
    )*};
}
through_handlers!(binary
    t_deep_equal => DeepEqual,
    t_member => Member,
    t_get => Get,
    t_nthcdr => Nthcdr,
);
through_handlers!(unary
    t_symbol_function => SymbolFunction,
    t_symbol_value => SymbolValue,
    t_match_beginning => MatchBeginning,
    t_match_end => MatchEnd,
);

#[inline]
pub(super) fn t_max<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let (Some(d0), Some(d1)) = (pc.arg(0), pc.arg(1)) else { return sealed(e, r, pc); };
    let (x, y) = (*r.slot(&mut e, d0), *r.slot(&mut e, d1));
    if (x.0.wrapping_sub(1) | y.0.wrapping_sub(1)) & 3 != 0 {
        return sealed(e, r, pc);
    }
    *r.slot(&mut e, pc.dest()) = if y.0.cast_signed() > x.0.cast_signed() { y } else { x };
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_min<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let (Some(d0), Some(d1)) = (pc.arg(0), pc.arg(1)) else { return sealed(e, r, pc); };
    let (x, y) = (*r.slot(&mut e, d0), *r.slot(&mut e, d1));
    if (x.0.wrapping_sub(1) | y.0.wrapping_sub(1)) & 3 != 0 {
        return sealed(e, r, pc);
    }
    *r.slot(&mut e, pc.dest()) = if y.0.cast_signed() < x.0.cast_signed() { y } else { x };
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_aset<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let (Some(d0), Some(d1), Some(d2)) = (pc.arg(0), pc.arg(1), pc.arg(2)) else {
        return sealed(e, r, pc);
    };
    let (array, index, value) = (*r.slot(&mut e, d0), *r.slot(&mut e, d1), *r.slot(&mut e, d2));
    if !e.aset(array, index, value) {
        return sealed(e, r, pc);
    }
    *r.slot(&mut e, pc.dest()) = value;
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_length<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let Some(d0) = pc.arg(0) else { return sealed(e, r, pc); };
    let x = *r.slot(&mut e, d0);
    let value = if x != Value::NIL && x.0 & 7 != 3 {
        e.sequence_read(x, Value::NIL, 1)
    } else {
        e.list_length(x)
    };
    if value == Value::UNBOUND {
        return sealed(e, r, pc);
    }
    *r.slot(&mut e, pc.dest()) = value;
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_list<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let mut tail = Value::NIL;
    for at in (0..pc.argc()).rev() {
        if let Some(arg) = pc.arg(at) {
            let item = *r.slot(&mut e, arg);
            tail = e.alloc_cons(item, tail);
        }
    }
    *r.slot(&mut e, pc.dest()) = tail;
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_insert_string<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let Some(d0) = pc.arg(0) else { return sealed(e, r, pc); };
    let s = *r.slot(&mut e, d0);
    match e.quiet_insert(s) {
        None => sealed(e, r, pc),
        Some(false) => e.fail("an insertion's undo record or deactivate-mark failed"),
        Some(true) => {
            *r.slot(&mut e, pc.dest()) = Value::NIL;
            go(e, r, pc.next())
        }
    }
}
#[inline]
pub(super) fn t_remainder<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let (Some(d0), Some(d1)) = (pc.arg(0), pc.arg(1)) else { return sealed(e, r, pc); };
    let (x, y) = (*r.slot(&mut e, d0), *r.slot(&mut e, d1));
    let divisor = y.0.cast_signed() >> 2;
    if !x.tag_is(1) || !y.tag_is(1) || divisor == 0 {
        return sealed(e, r, pc);
    }
    let Some(rem) = Value::fixnum((x.0.cast_signed() >> 2) % divisor) else {
        return sealed(e, r, pc);
    };
    *r.slot(&mut e, pc.dest()) = rem;
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_sequence_read<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let Some(d0) = pc.arg(0) else { return sealed(e, r, pc); };
    let x = *r.slot(&mut e, d0);
    let y = pc.arg(1).map_or(Value::NIL, |d1| *r.slot(&mut e, d1));
    let value = e.sequence_read(x, y, pc.argc());
    if value == Value::UNBOUND {
        return sealed(e, r, pc);
    }
    *r.slot(&mut e, pc.dest()) = value;
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_nconc2<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let (Some(d0), Some(d1)) = (pc.arg(0), pc.arg(1)) else { return sealed(e, r, pc); };
    let (list, tail) = (*r.slot(&mut e, d0), *r.slot(&mut e, d1));
    if list == Value::NIL {
        *r.slot(&mut e, pc.dest()) = tail;
        return go(e, r, pc.next());
    }
    let value = e.nconc2(list, tail);
    if value == Value::UNBOUND {
        return sealed(e, r, pc);
    }
    *r.slot(&mut e, pc.dest()) = value;
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_cons<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let (Some(d0), Some(d1)) = (pc.arg(0), pc.arg(1)) else { return sealed(e, r, pc); };
    let (car, cdr) = (*r.slot(&mut e, d0), *r.slot(&mut e, d1));
    let pair = e.alloc_cons_unflagged(car, cdr);
    *r.slot(&mut e, pc.dest()) = pair;
    go(e, r, pc.next())
}

/// In-place point/buffer read and motion kernels (`point_reads`).
macro_rules! point_handlers {
    ($($name:ident => $op:ident),* $(,)?) => {$(
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let x = pc.arg(0).map_or(Value::NIL, |d0| *r.slot(&mut e, d0));
            let Some(value) = e.point_read(PointOp::$op, x) else {
                return sealed(e, r, pc);
            };
            *r.slot(&mut e, pc.dest()) = value;
            go(e, r, pc.next())
        }
    )*};
}
point_handlers!(
    t_current_buffer => CurrentBuffer, t_point => Point, t_point_min => PointMin,
    t_point_max => PointMax, t_buffer_size => BufferSize, t_goto_char => GotoChar,
    t_char_after => CharAfter, t_char_before => CharBefore, t_following_char => FollowingChar,
    t_preceding_char => PrecedingChar, t_bobp => Bobp, t_eobp => Eobp,
    t_bolp => Bolp, t_eolp => Eolp, t_forward_char => ForwardChar, t_backward_char => BackwardChar,
);

/// Type predicate kernels (`Prim`): no fallback.
macro_rules! predicate_handlers {
    ($($name:ident => |$hot:ident, $x:ident| $body:expr),* $(,)?) => {$(
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let Some(d0) = pc.arg(0) else { return sealed(e, r, pc); };
            let $x = *r.slot(&mut e, d0);
            let $hot = &e;
            let holds = $body;
            *r.slot(&mut e, pc.dest()) = truth!(holds);
            go(e, r, pc.next())
        }
    )*};
}
predicate_handlers!(
    t_consp_wide => |_e, x| x.0 & 7 == 3,
    t_listp => |_e, x| x == Value::NIL || x.0 & 7 == 3,
    t_symbolp => |e, x| x == Value::NIL || x == Value::TRUE || (x.0 & 7 == 7 && x != Value::UNBOUND) || (heap_object(x) && e.positioned_symbolp(x)),
    t_integerp => |e, x| x.0 & 3 == 1 || e.type_pred(TypePred::Integer, x),
    t_numberp => |e, x| x.0 & 3 == 1 || e.type_pred(TypePred::Number, x),
    t_stringp => |e, x| e.type_pred(TypePred::String, x),
);

macro_rules! safe_half_handlers {
    ($($name:ident => $cdr:expr),* $(,)?) => {$(
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let Some(d0) = pc.arg(0) else { return sealed(e, r, pc); };
            let x = *r.slot(&mut e, d0);
            let Some(value) = e.safe_half(x, $cdr) else {
                return sealed(e, r, pc);
            };
            *r.slot(&mut e, pc.dest()) = value;
            go(e, r, pc.next())
        }
    )*};
}
safe_half_handlers!(t_car_safe => false, t_cdr_safe => true);

/// Wide/direct `car` and `cdr`: private cons or nil inline, else `mapped_half`.
macro_rules! half_wide {
    ($name:ident, $field:tt, $cdr:expr) => {
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let Some(d0) = pc.arg(0) else { return sealed(e, r, pc); };
            let x = *r.slot(&mut e, d0);
            if x.0 & 7 == 3 {
                if let Some(pair) = e.pair((x.0 >> 3) as usize) {
                    *r.slot(&mut e, pc.dest()) = pair.$field;
                    return go(e, r, pc.next());
                }
            } else if x == Value::NIL {
                *r.slot(&mut e, pc.dest()) = Value::NIL;
                return go(e, r, pc.next());
            }
            mapped_half(e, r, pc, $cdr)
        }
    };
}
half_wide!(t_car_wide, 0, false);
half_wide!(t_cdr_wide, 1, true);

#[inline]
pub(super) fn t_null_wide<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let Some(d0) = pc.arg(0) else { return sealed(e, r, pc); };
    let holds = *r.slot(&mut e, d0) == Value::NIL;
    *r.slot(&mut e, pc.dest()) = truth!(holds);
    go(e, r, pc.next())
}
#[inline]
pub(super) fn t_eq_wide<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
    let (Some(d0), Some(d1)) = (pc.arg(0), pc.arg(1)) else { return sealed(e, r, pc); };
    let x = *r.slot(&mut e, d0);
    let y = *r.slot(&mut e, d1);
    *r.slot(&mut e, pc.dest()) = truth!(x == y || (may_be_positioned(x, y) && e.sympos_eq(x, y)));
    go(e, r, pc.next())
}

macro_rules! traversal_handlers {
    (unary $($name:ident => $op:ident),* $(,)?) => {$(
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let Some(d0) = pc.arg(0) else { return sealed(e, r, pc); };
            let x = *r.slot(&mut e, d0);
            let value = e.traversal(TraversalOp::$op, x, Value::NIL);
            if value == Value::UNBOUND {
                return sealed(e, r, pc);
            }
            *r.slot(&mut e, pc.dest()) = value;
            go(e, r, pc.next())
        }
    )*};
    (binary $($name:ident => $op:ident),* $(,)?) => {$(
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let (Some(d0), Some(d1)) = (pc.arg(0), pc.arg(1)) else { return sealed(e, r, pc); };
            let (x, y) = (*r.slot(&mut e, d0), *r.slot(&mut e, d1));
            let value = e.traversal(TraversalOp::$op, x, y);
            if value == Value::UNBOUND {
                return sealed(e, r, pc);
            }
            *r.slot(&mut e, pc.dest()) = value;
            go(e, r, pc.next())
        }
    )*};
}
traversal_handlers!(unary t_mapped_car => Car, t_mapped_cdr => Cdr);
traversal_handlers!(binary t_memq => Memq, t_assq => Assq, t_nth => Nth, t_plist_get => PlistGet);

macro_rules! store_half_handlers {
    ($($name:ident => $field:literal),* $(,)?) => {$(
        #[inline]
        pub(super) fn $name<'f>(mut e: Hot<'f, '_, '_>, mut r: Regs<'f>, pc: Pc<'f, Prim>) -> Value {
            let (Some(d0), Some(d1)) = (pc.arg(0), pc.arg(1)) else { return sealed(e, r, pc); };
            let (x, y) = (*r.slot(&mut e, d0), *r.slot(&mut e, d1));
            if !e.set_half(x, $field, y) {
                return sealed(e, r, pc);
            }
            *r.slot(&mut e, pc.dest()) = y;
            go(e, r, pc.next())
        }
    )*};
}
store_half_handlers!(t_setcar => 0, t_setcdr => 1);

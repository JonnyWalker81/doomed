// The threaded engine's audited core and hot handlers, compiled as they are
// in the crate (`src/threaded_audited.rs`, `src/threaded_hot.rs`) over a
// stand-in engine with the same shape: what the core's types allow a body
// does not depend on the engine behind them. Each `fail/` program includes
// this and adds one body, `misuse::body`, under `forbid(unsafe_code)` as the
// hot handlers are.
#[path = "../../src/threaded_audited.rs"]
mod audited;
#[path = "../../src/threaded_hot.rs"]
mod hot;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Value(u64);
impl Value {
    const NIL: Value = Value(2);
    const TRUE: Value = Value(10);
    const UNBOUND: Value = Value(18);
    fn tag_is(self, tag: u64) -> bool {
        self.0 & 7 == tag
    }
    fn payload(self) -> u64 {
        self.0 >> 3
    }
    fn fixnum(n: i64) -> Option<Self> {
        Some(Self(((n.cast_unsigned()) << 2) | 1))
    }
    const fn reference(index: usize, tag: u64) -> Self {
        if tag == 5 {
            Self((((index as u64) + 1) << 3) | 2)
        } else {
            Self(((index as u64) << 3) | tag)
        }
    }
}
type Handler = unsafe fn(Eng<'_, '_>, *mut Value, *const Inst) -> Value;
mod lend {
    use super::Inst;
    #[derive(Clone, Copy)]
    pub(super) struct LendPc<'x>(*const Inst, std::marker::PhantomData<&'x Inst>);
    fn pc_stub<'x>(pc: *const Inst) -> LendPc<'x> {
        LendPc(pc, std::marker::PhantomData)
    }
    impl<'x> LendPc<'x> {
        #[allow(non_upper_case_globals, reason = "named as the engine's constructor is")]
        pub(super) const new: unsafe fn(*const Inst) -> LendPc<'x> = pc_stub;
    }
}
#[derive(Clone, Copy)]
struct Inst {
    a: u32,
    b: u32,
    w: u64,
}
impl Inst {
    fn at(&self) -> usize {
        0
    }
    fn c(&self) -> u32 {
        self.w as u32
    }
    fn d(&self) -> u32 {
        (self.w >> 32) as u32
    }
    fn branch(&self) -> i32 {
        self.d().cast_signed()
    }
    fn value(&self) -> Value {
        Value(self.w)
    }
}
// An instruction's cold half, which the core reads off dispatch's path.
mod inst {
    pub(super) struct Cold {
        pub(super) kernel: super::Handler,
        pub(super) target: super::Value,
        pub(super) version: u64,
    }
}
struct Vm {
    stack: Vec<Value>,
    conses: Vec<(Value, Value)>,
}
// The VM's reads and writes `Hot` offers beyond conses.
impl Vm {
    fn slot_is_special(&self, slot: usize) -> bool {
        slot < self.stack.len()
    }
    fn read_capture_cell(&self, i: usize) -> Value {
        self.stack[i]
    }
    fn unpaired_cell(&self, i: usize) -> Option<Value> {
        self.stack.get(i).copied()
    }
    fn write_capture_cell(&mut self, i: usize, value: Value) {
        self.stack[i] = value;
    }
    fn alloc_cons(&mut self, car: Value, cdr: Value) -> Value {
        self.conses.push((car, cdr));
        Value::reference(self.conses.len() - 1, 3)
    }
    fn alloc_cons_unflagged(&mut self, car: Value, cdr: Value) -> Value {
        self.alloc_cons(car, cdr)
    }
    fn alloc_cell_unflagged(&mut self, value: Value) -> usize {
        self.stack.push(value);
        self.stack.len() - 1
    }
    fn aset_kernel(&mut self, _: Value, _: Value, _: Value) -> bool {
        false
    }
    fn list_length_kernel(&self, _: Value) -> Value {
        Value::UNBOUND
    }
    fn sympos_eq(&self, _: Value, _: Value) -> bool {
        false
    }
    fn positioned_symbolp(&self, _: Value) -> bool {
        false
    }
}
struct Engine<'a> {
    vm: &'a mut Vm,
    budget: i64,
    regs: *mut Value,
    cold: inst::Cold,
}
impl Engine<'_> {
    fn cold(&self, _: usize, _: *const Inst) -> &inst::Cold {
        &self.cold
    }
}
struct Eng<'x, 'a>(&'x mut Engine<'a>);
impl<'a> std::ops::Deref for Eng<'_, 'a> {
    type Target = Engine<'a>;
    fn deref(&self) -> &Engine<'a> {
        self.0
    }
}
impl std::ops::DerefMut for Eng<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
    }
}
// The engine's raw entries the core calls, as `Handler`s; never run here.
fn stub(_: Eng<'_, '_>, _: *mut Value, _: *const Inst) -> Value {
    Value::NIL
}
#[allow(non_upper_case_globals, reason = "named as the engine's functions are")]
const next: Handler = stub;
fn poll_resume(_: Eng<'_, '_>, _: lend::LendPc<'_>) -> Value {
    Value::NIL
}
fn direct(_: Eng<'_, '_>, _: lend::LendPc<'_>) -> Value {
    Value::NIL
}
fn direct_generic(_: Eng<'_, '_>, _: lend::LendPc<'_>) -> Value {
    Value::NIL
}
fn cold_dispatch_step(_: &mut Engine<'_>, _: lend::LendPc<'_>) -> Option<bool> {
    None
}
fn cold_lent(_: Eng<'_, '_>, _: lend::LendPc<'_>) -> Value {
    Value::NIL
}
fn global_now(_: &Vm, _: usize) -> Value {
    Value::UNBOUND
}
fn ret_needs_slow(_: &Engine<'_>) -> bool {
    false
}
fn pop_fast_frame(_: &mut Engine<'_>, _: Value) -> *const Inst {
    std::ptr::null()
}
fn pop_slow_frame(_: &mut Engine<'_>, _: Value) -> *const Inst {
    std::ptr::null()
}
fn ret_slow(_: Eng<'_, '_>, _: lend::LendPc<'_>) -> Value {
    Value::NIL
}
fn invoke(_: Eng<'_, '_>, _: lend::LendPc<'_>, _: Value, _: usize, _: usize) -> Value {
    Value::NIL
}
fn fail(_: &mut Engine<'_>, _: &str) -> Value {
    Value::NIL
}
fn make_closure_at(_: &mut Engine<'_>, _: usize, _: usize, _: usize) -> Value {
    Value::NIL
}
fn set_global_now(_: &mut Engine<'_>, _: usize, _: Value) -> bool {
    false
}
fn bind_step(_: &mut Engine<'_>, _: usize, _: Value) -> Option<bool> {
    None
}
fn unbind_step(_: &mut Engine<'_>, _: usize) -> Option<bool> {
    None
}
fn slot_version_matches(_: &Vm, _: usize, _: u64) -> bool {
    false
}
fn float_op(_: &mut Vm, _: audited::FloatOp, _: Value, _: Value) -> Value {
    Value::UNBOUND
}
fn through_op(_: &Engine<'_>, _: audited::ThroughOp, _: Value, _: Value) -> Value {
    Value::UNBOUND
}
fn point_op(_: &mut Vm, _: audited::PointOp, _: Value) -> Option<Value> {
    None
}
fn type_pred(_: &Vm, _: audited::TypePred, _: Value) -> bool {
    false
}
fn sequence_read_value(_: &Vm, _: Value, _: Value, _: usize) -> Value {
    Value::UNBOUND
}
fn quiet_insert(_: &mut Vm, _: Value) -> Option<bool> {
    None
}
fn safe_half(_: &Vm, _: Value, _: bool) -> Option<Value> {
    None
}
fn nconc2_value(_: &mut Vm, _: Value, _: Value) -> Value {
    Value::UNBOUND
}
// Symbols with position's bit tests, which `eq` and `symbolp` read.
mod symbols {
    pub(crate) mod with_pos {
        pub(crate) fn heap_object(v: crate::Value) -> bool {
            v.0 & 7 == 0 && v != crate::Value::NIL
        }
        pub(crate) fn may_be_positioned(x: crate::Value, y: crate::Value) -> bool {
            heap_object(x) || heap_object(y)
        }
    }
}
// The engine's traversal helpers, which `Hot` calls.
mod traversal {
    pub(super) fn pair(vm: &super::Vm, _: super::Value) -> Option<(super::Value, super::Value)> {
        vm.conses.first().copied()
    }
    pub(super) fn op(_: &mut super::Vm, _: super::audited::TraversalOp, _: super::Value, _: super::Value) -> super::Value {
        super::Value::UNBOUND
    }
    pub(super) fn store_half(_: &mut super::Vm, _: super::Value, _: usize, _: super::Value) -> bool {
        false
    }
}

/// A body as the core's entries take one: generic over its call's brand,
/// its `Pc` of one kind.
fn check<K, F>(_: F)
where
    F: for<'f, 'x, 'a> FnOnce(audited::Hot<'f, 'x, 'a>, audited::Regs<'f>, audited::Pc<'f, K>) -> Value,
{
}

fn main() {
    use audited::*;
    let _: &[Handler] = &[
        t_mov, t_mov_wide, t_constant, t_constant_wide, t_unless, t_unless_wide, t_jump, t_map_call, t_map_next,
        t_car, t_cdr, t_add, t_sub, t_mul, t_inc, t_dec, t_less, t_greater, t_less_equal, t_greater_equal,
        t_equal, t_divide, t_null, t_consp, t_eq,
        t_bind_late, t_unbind_late, t_read_late, t_late_forwarded, t_write_late, t_read_cell, t_write_cell,
        t_cell, t_assign_global, t_bind, t_unbind, t_global, t_return, t_call, t_sealed_call, t_cold,
        t_closure, t_direct_kernel,
        t_not_fixnums_add, t_not_fixnums_sub, t_not_fixnums_mul, t_not_fixnums_div,
        t_not_fixnums_less, t_not_fixnums_greater, t_not_fixnums_less_equal, t_not_fixnums_greater_equal,
        t_not_fixnums_equal,
        t_add_wide, t_sub_wide, t_mul_wide, t_inc_wide, t_dec_wide, t_less_wide, t_greater_wide,
        t_less_equal_wide, t_greater_equal_wide, t_equal_wide, t_divide_wide,
        t_deep_equal, t_member, t_get, t_nthcdr, t_symbol_function, t_symbol_value, t_match_beginning, t_match_end,
        t_max, t_min, t_aset, t_length, t_list, t_insert_string, t_remainder, t_sequence_read, t_nconc2, t_cons,
        t_current_buffer, t_point, t_point_min, t_point_max, t_buffer_size, t_goto_char, t_char_after, t_char_before,
        t_following_char, t_preceding_char, t_bobp, t_eobp, t_bolp, t_eolp, t_forward_char, t_backward_char,
        t_consp_wide, t_listp, t_symbolp, t_integerp, t_numberp, t_stringp, t_car_safe, t_cdr_safe,
        t_car_wide, t_cdr_wide, t_mapped_car, t_mapped_cdr, t_null_wide, t_eq_wide, t_memq, t_assq, t_nth,
        t_plist_get, t_setcar, t_setcdr, terminator,
    ];
    check(misuse::body);
    let _: fn(Eng<'_, '_>, Value) -> Value = return_popped;
    let _ = is_typed(stub);
    // The engine's file, which only `file_read_under_window` reads.
    let vm = Vm { stack: Vec::new(), conses: Vec::new() };
    let _ = vm.stack.len() + vm.conses.len();
}

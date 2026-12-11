//! Lowered code, validated once (lisp-speed.md §13.6 I3). A `Code` is made
//! only by `validate`: every register operand lies in its function's frame,
//! every argument window ends inside it, every closure site and landing
//! exists, every branch distance (`Inst::branch`, on a branch alone) lands
//! inside the code, and the code ends with the core's terminator. The
//! handlers' raw reads rest on the first checks, the core's `Pc` steps on
//! the last two. Instructions are read through `Deref`, their cold halves
//! through `cold`, and changed only through the methods here, which touch
//! no operand.
//!
//! Validation alone writes an instruction's hot half (`threaded_inst.rs`)
//! and installs its handler (`threaded_audited.rs` I3): it writes the
//! operands the handler reads from the operation it checked, and refuses a
//! lowering that chose a typed kernel. It also notes whether any
//! instruction touches the `&rest` register (`Code::reads_rest`).
use super::audited;
use super::inst::{CallKind, Cold, Inst, Lowered, MAX_LEN};
use super::{prim, Function, Handler, Op, Primitive, Value};
use std::fmt;
use std::ops::Deref;

/// A function's lowered instructions and the terminator after them, and
/// their cold halves; none at all before its first lowering. A `Vec`, not a
/// box: dispatch keeps raw pointers into it (`entry`) while the collector
/// writes its Values in place through a borrow, and a `Vec`'s base pointer,
/// unlike a box's, outlives such a borrow and the moves of the `Vec` itself
/// (`Vec::as_ptr`).
pub(super) struct Code {
    insts: Vec<Inst>,
    cold: Vec<Cold>,
    reads_rest: bool,
}

/// Why lowered code was refused: AT is the instruction's index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    /// A register operand past the frame's WIDTH.
    Register { at: usize, register: usize, width: usize },
    /// An argument window ending past the frame's WIDTH.
    Window { at: usize, end: usize, width: usize },
    /// A closure site the function does not have.
    Site { at: usize, site: usize, sites: usize },
    /// A branch or landing to TO, outside the LEN instructions.
    Target { at: usize, to: usize, len: usize },
    /// A typed kernel that lowering chose, which validation alone installs.
    Typed { at: usize },
    /// More instructions than an instruction's index holds (`inst::MAX_LEN`).
    Length { len: usize },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Refusal::Register { at, register, width } => write!(f, "instruction {at}: register {register} outside a frame of {width}"),
            Refusal::Window { at, end, width } => write!(f, "instruction {at}: argument window ending at {end} outside a frame of {width}"),
            Refusal::Site { at, site, sites } => write!(f, "instruction {at}: closure site {site} of {sites}"),
            Refusal::Target { at, to, len } => write!(f, "instruction {at}: target {to} outside {len} instructions"),
            Refusal::Typed { at } => write!(f, "instruction {at}: a typed handler lowering chose"),
            Refusal::Length { len } => write!(f, "{len} instructions, past {MAX_LEN}"),
        }
    }
}

/// FUNCTION's lowered BODY as `Code`, its branch distances filled in and
/// the terminator after them, or why not.
pub(super) fn validate(function: &Function, body: Vec<Lowered>) -> Result<Code, Refusal> {
    // A typed handler's window is 257 slots from its frame's base, which
    // `frame_room` holds in the file for a frame one register wide or more.
    if function.regs == 0 {
        return Err(Refusal::Register { at: 0, register: 0, width: 0 });
    }
    seal(body, |at, op| operands(function, at, op), |op| observes(function, op))
}

/// BODY with its hot halves written, its branch distances filled in and
/// the terminator after it, or the first refusal of CHECK or of a target
/// outside it.
fn seal(
    body: Vec<Lowered>,
    check: impl Fn(usize, &Op) -> Result<(), Refusal>,
    observes: impl Fn(&Op) -> bool,
) -> Result<Code, Refusal> {
    let len = body.len();
    if len >= MAX_LEN {
        return Err(Refusal::Length { len });
    }
    let mut insts = Vec::with_capacity(len + 1);
    let mut cold = Vec::with_capacity(len);
    let mut reads_rest = false;
    for (at, Lowered { site, cold: mut c }) in body.into_iter().enumerate() {
        check(at, &c.op)?;
        // Validation alone installs a typed kernel.
        if audited::is_typed(c.kernel) {
            return Err(Refusal::Typed { at });
        }
        let mut inst = Inst::new(at, call_kind(&c.op), narrow(site));
        install_typed(&mut inst, &mut c);
        reads_rest |= observes(&c.op);
        if let Some(distance) = branch(at, len, &c.op)? {
            inst.set_d(distance.cast_unsigned());
        }
        insts.push(inst);
        cold.push(c);
    }
    insts.push(Inst::new(len, CallKind::None, u32::MAX));
    Ok(Code { insts, cold, reads_rest })
}

/// The distance from AT to the target of OP, a branch in code of LEN
/// instructions; None for an op that does not branch; or why not.
fn branch(at: usize, len: usize, op: &Op) -> Result<Option<i32>, Refusal> {
    let target = |to: usize| if to < len { Ok(to) } else { Err(Refusal::Target { at, to, len }) };
    match *op {
        Op::Jump(to) | Op::Unless(_, to) | Op::MapCall(_, _, _, to) | Op::MapNext(_, to) => {
            let to = target(to)?;
            let distance = if to >= at { i32::try_from(to - at) } else { i32::try_from(at - to).map(|d| -d) };
            distance.map(Some).map_err(|_| Refusal::Target { at, to, len })
        }
        Op::Catch(_, _, to) | Op::Condition(_, _, to) | Op::Protect(_, to, _) => target(to).map(|_| None),
        _ => Ok(None),
    }
}

/// How OP calls (`CallKind`).
fn call_kind(op: &Op) -> CallKind {
    match op {
        Op::Direct(..) => CallKind::Direct,
        Op::Sealed(..) => CallKind::Sealed,
        Op::Call(..) => CallKind::Call,
        Op::MapCall(..) => CallKind::Map,
        _ => CallKind::None,
    }
}
/// Whether OP, instruction AT of FUNCTION, names only registers and sites
/// FUNCTION has.
fn operands(function: &Function, at: usize, op: &Op) -> Result<(), Refusal> {
    let width = function.regs;
    let window = |start: usize, count: usize| match start.checked_add(count) {
        Some(end) if end <= width => Ok(()),
        _ => Err(Refusal::Window { at, end: start.saturating_add(count), width }),
    };
    if let Some((start, count)) = op.window() {
        window(start, count)?;
    }
    if let Op::Closure(_, _, site) = *op {
        let Some(captured) = function.sites.get(site) else {
            return Err(Refusal::Site { at, site, sites: function.sites.len() });
        };
        for &register in captured {
            window(register, 1)?;
        }
    }
    let mut highest = None;
    op.each_register(&mut |register| highest = highest.max(Some(register)));
    match highest {
        Some(register) if register >= width => Err(Refusal::Register { at, register, width }),
        _ => Ok(()),
    }
}

/// An operand `Inst` keeps in 32 bits: a register, a slot, a count or a site.
pub(super) fn narrow(operand: usize) -> u32 {
    u32::try_from(operand).expect("an operand fits 32 bits")
}
/// Whether OP, an instruction of FUNCTION, reads or writes its `&rest`
/// register: a function none does gets nil there, not a list.
fn observes(function: &Function, op: &Op) -> bool {
    if !function.rest {
        return false;
    }
    let rest = function.captures + function.arity;
    let mut observes = false;
    op.each_register(&mut |register| observes |= register == rest);
    if let Some((start, count)) = op.window() {
        observes |= (start..start + count).contains(&rest);
    }
    if let Op::Closure(_, _, site) = *op {
        observes |= function.sites.get(site).is_some_and(|captured| captured.contains(&rest));
    }
    observes
}
/// INST's typed handler, installed with every operand its kind offers
/// (`audited::Pc`) taken from COLD's checked operation, and COLD's kernel
/// where the handler has one.
fn install_typed(inst: &mut Inst, cold: &mut Cold) {
    let n = narrow;
    match cold.op {
        Op::Const(a, value) => {
            (inst.a, inst.b) = (n(a), n(a));
            inst.set_value(value);
            bytes(inst, audited::t_constant, audited::t_constant_wide);
        }
        Op::Move(a, b) => {
            (inst.a, inst.b) = (n(a), n(b));
            bytes(inst, audited::t_mov, audited::t_mov_wide);
        }
        Op::Unless(a, _) => {
            (inst.a, inst.b) = (n(a), n(a));
            bytes(inst, audited::t_unless, audited::t_unless_wide);
        }
        Op::Jump(_) => inst.handler = audited::t_jump,
        // The cursor's window, which `operands` held inside the frame; a
        // turn's call is `Op::Call`'s, of one argument at START.
        Op::MapCall(a, b, start, _) => {
            (inst.a, inst.b) = (n(a), n(b));
            inst.set_c(n(start));
            inst.handler = audited::t_map_call;
        }
        Op::MapNext(start, _) => {
            inst.set_c(n(start));
            inst.handler = audited::t_map_next;
        }
        Op::Return(a) => {
            (inst.a, inst.b) = (n(a), n(a));
            inst.handler = audited::t_return;
        }
        Op::Call(a, b, c, d) => {
            window(inst, (a, b, c, d));
            inst.handler = audited::t_call;
        }
        Op::Closure(dest, function, site) => {
            (inst.a, inst.b) = (n(dest), n(function));
            inst.set_c(n(site));
            inst.handler = audited::t_closure;
        }
        Op::Catch(..) | Op::Condition(..) | Op::Protect(..) | Op::LeaveProtect(..)
        | Op::ResumeExit | Op::PopHandlers(..) | Op::Define(..) | Op::DefineMacro(..) => {
            inst.handler = audited::t_cold;
        }
        Op::Direct(..) | Op::Sealed(..) => install_call(inst, cold),
        _ => install_vars(inst, cold.op),
    }
}
/// A call's destination A, callee or symbol slot B, and window of D
/// arguments from C.
fn window(i: &mut Inst, (a, b, c, d): (usize, usize, usize, usize)) {
    (i.a, i.b) = (narrow(a), narrow(b));
    i.set_c(narrow(c));
    i.set_d(narrow(d));
}
/// Install a `Vars` typed handler for binding, global-write, and cell ops.
fn install_vars(inst: &mut Inst, op: Op) {
    match op {
        Op::BindLate(slot, cell) => vars(inst, audited::t_bind_late, (cell, cell, slot)),
        Op::UnbindLate(cell) => vars(inst, audited::t_unbind_late, (cell, cell, 0)),
        Op::ReadLate(a, cell, slot) => vars(inst, audited::t_read_late, (a, cell, slot)),
        Op::LateForwarded(a, cell) => vars(inst, audited::t_late_forwarded, (a, cell, 0)),
        Op::WriteLate(cell, b, slot) => vars(inst, audited::t_write_late, (cell, b, slot)),
        Op::ReadCell(a, cell) => vars(inst, audited::t_read_cell, (a, cell, 0)),
        Op::WriteCell(cell, b) => vars(inst, audited::t_write_cell, (cell, b, 0)),
        Op::Cell(a) => vars(inst, audited::t_cell, (a, a, 0)),
        Op::SetGlobal(slot, reg) => vars(inst, audited::t_assign_global, (reg, reg, slot)),
        Op::Bind(slot, reg) => vars(inst, audited::t_bind, (reg, reg, slot)),
        Op::Unbind(n) => vars(inst, audited::t_unbind, (0, 0, n)),
        Op::Global(a, slot) => vars(inst, audited::t_global, (a, a, slot)),
        _ => unreachable!("every op has a handler"),
    }
}
/// Install a typed kernel handler for `Op::Sealed` or specialized `Op::Direct`.
fn install_call(inst: &mut Inst, cold: &mut Cold) {
    match cold.op {
        Op::Sealed(a, b, d, argc) => {
            window(inst, (a, b, d, argc));
            if let Some(typed) = typed_kernel(cold.target, argc) && kernel_bytes(inst, cold, typed) {
                return;
            }
            inst.handler = kernel(cold.target, argc).unwrap_or(audited::t_sealed_call);
        }
        Op::Direct(a, b, d, argc) => {
            window(inst, (a, b, d, argc));
            if let Some(k) = kernel(cold.target, argc) {
                cold.kernel = k;
                inst.handler = audited::t_direct_kernel;
            } else {
                inst.handler = audited::t_direct;
            }
        }
        _ => unreachable!("a call"),
    }
}
/// OP's handler on a frame whose operands A and B fit a byte, that is
/// TYPED, else WIDE.
fn bytes(i: &mut Inst, typed: Handler, wide: Handler) {
    i.handler = if i.a <= 0xff && i.b <= 0xff { typed } else { wide };
}
/// A `Vars` op's HANDLER, with its registers A and B and the slot C.
fn vars(i: &mut Inst, handler: Handler, (a, b, slot): (usize, usize, usize)) {
    (i.a, i.b) = (narrow(a), narrow(b));
    i.set_c(narrow(slot));
    i.handler = handler;
}
/// The specialized wide/direct typed handler (`Prim`) for calling primitive
/// TARGET with ARGC arguments, if one exists.
pub(super) fn kernel(target: Value, argc: usize) -> Option<Handler> {
    if let Some(d) = prim::generated(target) {
        return generated_kernel(d.name, argc);
    }
    legacy_kernel(prim::legacy(target)?, argc)
}
/// Wide/direct typed handler for a generated primitive NAME and ARGC.
fn generated_kernel(name: &str, argc: usize) -> Option<Handler> {
    Some(match (name, argc) {
        ("insert", 1) => audited::t_insert_string,
        ("listp", 1) => audited::t_listp,
        ("numberp", 1) => audited::t_numberp,
        ("%", 2) => audited::t_remainder,
        ("cdr-safe", 1) => audited::t_cdr_safe,
        ("nconc", 2) => audited::t_nconc2,
        ("plist-get", 2) => audited::t_plist_get,
        ("symbol-function", 1) => audited::t_symbol_function,
        (">", 2) => audited::t_greater_wide,
        ("<=", 2) => audited::t_less_equal_wide,
        (">=", 2) => audited::t_greater_equal_wide,
        ("nthcdr", 2) => audited::t_nthcdr,
        ("current-buffer", 0) => audited::t_current_buffer,
        ("point", 0) => audited::t_point,
        ("point-min", 0) => audited::t_point_min,
        ("point-max", 0) => audited::t_point_max,
        ("buffer-size", 0 | 1) => audited::t_buffer_size,
        ("goto-char", 1) => audited::t_goto_char,
        ("char-after", 0 | 1) => audited::t_char_after,
        ("char-before", 0 | 1) => audited::t_char_before,
        ("following-char", 0) => audited::t_following_char,
        ("preceding-char", 0) => audited::t_preceding_char,
        ("bobp", 0) => audited::t_bobp,
        ("eobp", 0) => audited::t_eobp,
        ("bolp", 0) => audited::t_bolp,
        ("eolp", 0) => audited::t_eolp,
        ("forward-char", 0 | 1) => audited::t_forward_char,
        ("backward-char", 0 | 1) => audited::t_backward_char,
        _ => return None,
    })
}
/// Wide/direct typed handler for a legacy `Primitive` P and ARGC.
fn legacy_kernel(p: Primitive, argc: usize) -> Option<Handler> {
    Some(match (p, argc) {
        (Primitive::Car, 1) => audited::t_car_wide,
        (Primitive::Cdr, 1) => audited::t_cdr_wide,
        (Primitive::Null, 1) => audited::t_null_wide,
        (Primitive::Eq, 2) => audited::t_eq_wide,
        (Primitive::Memq, 2) => audited::t_memq,
        (Primitive::Assq, 2) => audited::t_assq,
        (Primitive::Nth, 2) => audited::t_nth,
        (Primitive::Setcar, 2) => audited::t_setcar,
        (Primitive::Setcdr, 2) => audited::t_setcdr,
        (Primitive::Add, 2) => audited::t_add_wide,
        (Primitive::Sub, 2) => audited::t_sub_wide,
        (Primitive::Mul, 2) => audited::t_mul_wide,
        (Primitive::Inc, 1) => audited::t_inc_wide,
        (Primitive::Dec, 1) => audited::t_dec_wide,
        (Primitive::Less, 2) => audited::t_less_wide,
        (Primitive::Equal, 2) => audited::t_equal_wide,
        (Primitive::Cons, 2) => audited::t_cons,
        (Primitive::Div, 2) => audited::t_divide_wide,
        (Primitive::Max, 2) => audited::t_max,
        (Primitive::Min, 2) => audited::t_min,
        (Primitive::Aset, 3) => audited::t_aset,
        (Primitive::DeepEqual, 2) => audited::t_deep_equal,
        (Primitive::Member, 2) => audited::t_member,
        (Primitive::Get, 2) => audited::t_get,
        (Primitive::List, _) => audited::t_list,
        (Primitive::Consp, 1) => audited::t_consp_wide,
        (Primitive::Symbolp, 1) => audited::t_symbolp,
        (Primitive::Stringp, 1) => audited::t_stringp,
        (Primitive::Integerp, 1) => audited::t_integerp,
        (Primitive::CarSafe, 1) => audited::t_car_safe,
        (Primitive::SymbolValue, 1) => audited::t_symbol_value,
        (Primitive::Aref, 2) => audited::t_sequence_read,
        (Primitive::Length, 1) => audited::t_length,
        (Primitive::MatchBeginning, 1) => audited::t_match_beginning,
        (Primitive::MatchEnd, 1) => audited::t_match_end,
        _ => return None,
    })
}
/// The byte-window typed fast path (`Kernel`) of `kernel(TARGET, ARGC)`, if it
/// has one, X at D and Y at D+1 in a window, and the handler of its other
/// cases: the general path the kernel would reach after its own fast test,
/// so a case the typed handler leaves is not tested twice.
pub(super) fn typed_kernel(target: Value, argc: usize) -> Option<(Handler, Handler)> {
    if let Some(d) = prim::generated(target) {
        return Some(match (d.name, argc) {
            (">", 2) => (audited::t_greater, audited::t_not_fixnums_greater),
            ("<=", 2) => (audited::t_less_equal, audited::t_not_fixnums_less_equal),
            (">=", 2) => (audited::t_greater_equal, audited::t_not_fixnums_greater_equal),
            _ => return None,
        });
    }
    Some(match (prim::legacy(target)?, argc) {
        (Primitive::Car, 1) => (audited::t_car, audited::t_mapped_car),
        (Primitive::Cdr, 1) => (audited::t_cdr, audited::t_mapped_cdr),
        (Primitive::Null, 1) => (audited::t_null, audited::t_null_wide),
        (Primitive::Eq, 2) => (audited::t_eq, audited::t_eq_wide),
        (Primitive::Add, 2) => (audited::t_add, audited::t_not_fixnums_add),
        (Primitive::Sub, 2) => (audited::t_sub, audited::t_not_fixnums_sub),
        (Primitive::Mul, 2) => (audited::t_mul, audited::t_not_fixnums_mul),
        (Primitive::Inc, 1) => (audited::t_inc, audited::t_not_fixnums_add),
        (Primitive::Dec, 1) => (audited::t_dec, audited::t_not_fixnums_sub),
        (Primitive::Less, 2) => (audited::t_less, audited::t_not_fixnums_less),
        (Primitive::Equal, 2) => (audited::t_equal, audited::t_not_fixnums_equal),
        (Primitive::Div, 2) => (audited::t_divide, audited::t_not_fixnums_div),
        (Primitive::Consp, 1) => (audited::t_consp, audited::t_consp_wide),
        _ => return None,
    })
}
/// A sealed kernel call takes TYPED when its destination and first
/// argument fit a byte, OTHER its other cases (`Cold::kernel`), and says so.
fn kernel_bytes(i: &mut Inst, cold: &mut Cold, (typed, other): (Handler, Handler)) -> bool {
    if i.a > 0xff || i.c() > 0xff {
        return false;
    }
    cold.kernel = other;
    i.handler = typed;
    true
}

impl Code {
    /// A test's hand-made BODY, its operands unchecked: there is no function.
    #[cfg(test)]
    pub(super) fn for_test(body: Vec<Lowered>) -> Code {
        seal(body, |_, _| Ok(()), |_| false).expect("a test's branches land in its code")
    }
    /// No code: its function was not lowered yet, or was released.
    pub(super) fn none() -> Code {
        Code { insts: Vec::new(), cold: Vec::new(), reads_rest: false }
    }
    /// Whether an instruction touches the `&rest` register: else a call
    /// leaves it nil and conses nothing (`enter_closure`).
    #[inline]
    pub(super) fn reads_rest(&self) -> bool {
        self.reads_rest
    }
    /// Whether this is `none`.
    pub(super) fn is_none(&self) -> bool {
        self.insts.is_empty()
    }
    /// The first instruction, the terminator's if the body is empty: the
    /// `Vec`'s own base pointer, which materializes no reference.
    #[inline]
    pub(super) fn entry(&self) -> *const Inst {
        Vec::as_ptr(&self.insts)
    }
    /// Instruction AT of the body, from the `Vec`'s own base as `entry`.
    #[inline]
    pub(super) fn at(&self, at: usize) -> Option<*const Inst> {
        (at < self.len()).then(|| Vec::as_ptr(&self.insts).wrapping_add(at))
    }
    /// The cold half of instruction AT of the body.
    #[inline]
    pub(super) fn cold(&self, at: usize) -> &Cold {
        &self.cold[at]
    }
    /// Each instruction of the body with its cold half.
    pub(super) fn each(&self) -> impl Iterator<Item = (&Inst, &Cold)> {
        self.iter().zip(&self.cold)
    }
    /// Every Value the instructions hold, in place, for the collector: a
    /// `Const`'s hot copy follows its op's.
    pub(super) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        for (inst, cold) in self.insts.iter_mut().zip(&mut self.cold) {
            cold.visit_values(visit);
            if let Op::Const(_, value) = cold.op {
                inst.set_value(value);
            }
        }
    }
    /// Every instruction's entry-cache site, in place, to renumber them.
    pub(super) fn sites_mut(&mut self) -> impl Iterator<Item = &mut u32> {
        let body = self.insts.len().saturating_sub(1);
        self.insts[..body].iter_mut().map(|inst| &mut inst.site)
    }
}

impl Deref for Code {
    type Target = [Inst];
    /// The instructions, the terminator left out.
    fn deref(&self) -> &[Inst] {
        &self.insts[..self.insts.len().saturating_sub(1)]
    }
}

#[cfg(test)]
mod tests {
    use super::super::{lower, Vm};
    use super::*;

    /// The function `defun` gave NAME, lowered as `lower_function` lowers it.
    fn function(vm: &mut Vm, source: &str, name: &str) -> (Function, Vec<Lowered>) {
        vm.eval_source_raw(source).unwrap();
        let closure = vm.slots[vm.names[name]].function;
        let id = vm.closures[usize::try_from(closure.payload()).unwrap()].function;
        vm.materialize_pending_function(id).unwrap();
        let function = Function::clone(&vm.functions[id]);
        let body = function.code.iter().map(|&op| lower(vm, op)).collect();
        (function, body)
    }

    #[test]
    fn validated_code_holds_its_branches_and_ends_in_the_terminator() {
        let mut vm = Vm::new();
        let (f, body) = function(&mut vm, "(defun st-loop (x) (while x (setq x (cdr x))) 7)", "st-loop");
        let code = validate(&f, body).unwrap();
        assert_eq!(code.len(), f.code.len());
        let mut branches = 0;
        for (at, (inst, cold)) in code.each().enumerate() {
            assert_eq!(inst.at(), at);
            if let Op::Jump(to) | Op::Unless(_, to) | Op::MapCall(_, _, _, to) | Op::MapNext(_, to) = cold.op {
                branches += 1;
                assert_eq!(at.checked_add_signed(inst.branch() as isize), Some(to));
            }
        }
        assert!(branches >= 2, "the loop branches back and out");
        let terminator: Handler = audited::terminator;
        assert!(std::ptr::fn_addr_eq(code.insts[code.len()].handler, terminator));
    }

    /// Sol's S3 probe: lowering hands validation no hot operand to forge,
    /// only an operation; validation writes each from it, and refuses a
    /// typed kernel lowering chose.
    #[test]
    fn a_typed_handler_runs_only_the_operands_validation_checked() {
        let mut vm = Vm::new();
        let (f, body) = function(&mut vm, "(defun st-plain (x y) (if x (cons x y) y))", "st-plain");
        let mut constant = body.clone();
        constant[0] = lower(&vm, Op::Const(0, Value::NIL));
        let code = validate(&f, constant).unwrap();
        let t_constant: Handler = audited::t_constant;
        assert!(std::ptr::fn_addr_eq(code[0].handler, t_constant), "validation chose the handler");
        assert_eq!((code[0].a, code[0].value()), (0, Value::NIL), "and the operands it reads");
        // A typed kernel lowering chose is refused, on any op.
        for op in [Op::Const(0, Value::NIL), Op::Return(0), Op::Direct(0, 0, 0, 0)] {
            let mut stray_kernel = body.clone();
            stray_kernel[0] = lower(&vm, op);
            stray_kernel[0].cold.kernel = audited::t_cons;
            assert_eq!(validate(&f, stray_kernel).err(), Some(Refusal::Typed { at: 0 }));
        }
    }

    /// The same for a late binding's or a capture cell's op: its handler and
    /// registers are what validation took from the op, and a symbol slot is
    /// never a register operand.
    #[test]
    fn a_vars_handler_runs_only_the_operands_validation_checked() {
        let mut vm = Vm::new();
        let (f, body) = function(&mut vm, "(defun st-plain (x y) (if x (cons x y) y))", "st-plain");
        let typed = |op: Op| {
            let mut changed = body.clone();
            changed[0] = lower(&vm, op);
            let code = validate(&f, changed).unwrap();
            (code[0].handler, code[0].a, code[0].b, code[0].c())
        };
        let read_cell: Handler = audited::t_read_cell;
        let (handler, a, b, c) = typed(Op::ReadCell(0, 1));
        assert!(std::ptr::fn_addr_eq(handler, read_cell), "validation chose the handler");
        assert_eq!((a, b, c), (0, 1, 0));
        let bind_late: Handler = audited::t_bind_late;
        let (handler, a, b, c) = typed(Op::BindLate(9_999, 1));
        assert!(std::ptr::fn_addr_eq(handler, bind_late));
        assert_eq!((a, b, c), (1, 1, 9_999), "the slot is no register");
        let width = f.regs;
        let mut outside = body.clone();
        outside[0] = lower(&vm, Op::WriteLate(width, 0, 0));
        assert_eq!(validate(&f, outside).err(), Some(Refusal::Register { at: 0, register: width, width }));
    }

    #[test]
    fn code_naming_what_its_function_lacks_is_refused() {
        let mut vm = Vm::new();
        let (f, body) = function(&mut vm, "(defun st-plain (x y) (if x (cons x y) y))", "st-plain");
        let width = f.regs;
        let len = body.len();
        let refusal = |op: Op| {
            let mut changed = body.clone();
            changed[0] = lower(&vm, op);
            validate(&f, changed).err()
        };
        assert_eq!(refusal(Op::Move(0, width)), Some(Refusal::Register { at: 0, register: width, width }));
        assert_eq!(refusal(Op::Return(width + 3)), Some(Refusal::Register { at: 0, register: width + 3, width }));
        assert_eq!(refusal(Op::Call(0, 0, width - 1, 2)), Some(Refusal::Window { at: 0, end: width + 1, width }));
        assert_eq!(refusal(Op::Closure(0, 0, f.sites.len())), Some(Refusal::Site { at: 0, site: f.sites.len(), sites: f.sites.len() }));
        assert_eq!(refusal(Op::Jump(len)), Some(Refusal::Target { at: 0, to: len, len }));
        assert_eq!(refusal(Op::Unless(0, len + 9)), Some(Refusal::Target { at: 0, to: len + 9, len }));
        assert_eq!(refusal(Op::Catch(0, 0, len)), Some(Refusal::Target { at: 0, to: len, len }));
        assert_eq!(refusal(Op::Call(0, 0, width, 0)), None, "an empty window may start at the frame's end");
    }

    /// `each_register` and `window` read what `map_registers` rewrites.
    #[test]
    fn the_register_visitors_agree() {
        let mut vm = Vm::new();
        let (f, _) = function(&mut vm, "(defun st-all (x &rest r) (let ((y (car x))) (catch 'k (lambda () (list y r (setq x 2))))))", "st-all");
        for op in &f.code {
            let mut rewritten = Vec::new();
            let mut copy = *op;
            copy.map_registers(&mut |r| {
                rewritten.push(r);
                r
            });
            let mut read = Vec::new();
            op.each_register(&mut |r| read.push(r));
            if let Some((start, _)) = op.window() {
                read.push(start);
            }
            rewritten.sort_unstable();
            read.sort_unstable();
            assert_eq!(read, rewritten, "{op:?}");
        }
    }

    #[test]
    fn running_off_the_end_signals() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun st-cut (x) (setq x (car x)) x)").unwrap();
        let closure = vm.slots[vm.names["st-cut"]].function;
        let id = vm.closures[usize::try_from(closure.payload()).unwrap()].function;
        vm.materialize_pending_function(id).unwrap();
        assert!(matches!(std::sync::Arc::make_mut(vm.functions.change(id)).code.pop(), Some(Op::Return(_))));
        let error = vm.eval_source_raw("(st-cut '(1))").unwrap_err();
        assert!(error.contains("ran past the end of lowered code"), "{error}");
    }

    /// A frame wider than a byte runs the checked `_wide` handlers for the
    /// operands past 255, and the typed ones below it, to the same result.
    #[test]
    fn a_frame_wider_than_a_byte_runs_its_checked_handlers() {
        let mut vm = Vm::new();
        let bindings: Vec<String> = (0..300).map(|i| format!("(v{i} {i})")).collect();
        vm.eval_source_raw(&format!(
            "(defun st-wide (flag) (let* ({}) (setq v299 (if flag v298 nil)) (if v299 (list v0 v299) (list v1 'none))))",
            bindings.join(" ")
        ))
        .unwrap();
        for (call, expected) in [("(st-wide t)", "(0 298)"), ("(st-wide nil)", "(1 none)")] {
            let value = vm.eval_source_raw(call).unwrap();
            assert_eq!(vm.display(value).unwrap(), expected);
        }
        let closure = vm.slots[vm.names["st-wide"]].function;
        let id = vm.closures[usize::try_from(closure.payload()).unwrap()].function;
        let code = &vm.mutator_rest.execution.code[id];
        let has = |handler: Handler| code.iter().any(|i| std::ptr::fn_addr_eq(i.handler, handler));
        for (name, handler) in [
            ("constant", audited::t_constant as Handler), ("constant_wide", audited::t_constant_wide),
            ("mov_wide", audited::t_mov_wide), ("unless_wide", audited::t_unless_wide),
        ] {
            assert!(has(handler), "no {name} in a 300-register frame");
        }
    }
}

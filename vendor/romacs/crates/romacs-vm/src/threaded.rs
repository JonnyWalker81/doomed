//! Private execution lowering. The public readable IR stays unchanged.
//!
//! Safety boundary: only the Rust compiler constructs Op; lowering preserves its
//! register/branch bounds. Register storage grows at activation boundaries;
//! every live register pointer is rebased before dispatch resumes. Code arrays
//! and functions keep address-stable buffers; GC forwards their Value operands
//! only at wait points. No pointer escapes the VM's retained Program lifetime.
//! The hot handlers hold no `unsafe`: they run over the audited core's
//! capabilities (`threaded_audited.rs`, `threaded_hot.rs`), on code made only
//! by `code::validate` (`threaded_code.rs`), in files `Registers` owns.
use super::*;
#[path = "threaded_signal.rs"]
mod signal_handlers;
pub(super) use signal_handlers::SignalHandler;
pub(crate) use signal_handlers::{Guarded, member as conditions_member};
use signal_handlers::{prepare_signal, release_control, speculative, DEBUGGER_HELPER};
#[path = "threaded_lend.rs"]
mod lend;
pub(crate) use lend::{bind_from, block, call_frame, call_frame_guarded, call_frame_keeping_escape, call_source, compile_rooted, eval_text, expand_toplevel, redisplay, resize, run_function, toplevel, unbind_to, unwind_replacing_to, unwind_to, write_from};
#[cfg(test)]
pub(crate) use lend::test_requests::collect_now;
use crate::brand::{orchestrate, Gc, Plain};
use crate::gc::RootFrame;
#[cfg(test)]
use crate::registers::FILE_START;
use lend::{Nested, Orch, Pc, Write};
#[cfg(test)]
#[path = "error_signal_tests.rs"]
mod error_signal_tests;
#[cfg(test)]
#[path = "inline_tests.rs"]
mod inline_tests;
#[path = "traversal.rs"]
mod traversal;
#[path = "threaded_audited.rs"]
mod audited;
#[path = "threaded_hot.rs"]
mod hot;
#[path = "threaded_code.rs"]
mod code;
use code::Code;
#[path = "threaded_inst.rs"]
mod inst;
use inst::{lower, CallKind, Inst};
#[cfg(test)]
#[path = "global_read_tests.rs"]
mod global_read_tests;
#[cfg(test)]
#[path = "world_epoch_tests.rs"]
mod world_epoch_tests;
#[cfg(test)]
#[path = "general_entry_tests.rs"]
mod general_entry_tests;
#[cfg(test)]
#[path = "generated_entry_tests.rs"]
mod generated_entry_tests;
#[cfg(test)]
#[path = "k_entry_tests.rs"]
mod k_entry_tests;
#[cfg(test)]
#[path = "apply_site_tests.rs"]
mod apply_site_tests;
// The reading of machine code knows x86-64 alone.
#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
#[path = "threaded_dispatch_tests.rs"]
mod dispatch_tests;
#[cfg(test)]
mod control_tests {
    use super::*;

    #[test]
    fn frame_is_40_bytes_without_drop() {
        assert_eq!(std::mem::size_of::<Frame>(), 40);
        assert!(!std::mem::needs_drop::<Frame>());
    }

    #[test]
    fn entry_cache_is_40_bytes_without_drop() {
        assert_eq!(std::mem::size_of::<EntryCache>(), 40);
        assert!(!std::mem::needs_drop::<EntryCache>());
    }

    #[test]
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn hot_handlers_are_fetch_aligned() {
        use audited::*;
        let typed: [Handler; 44] = [
            t_mov, t_mov_wide, t_constant, t_constant_wide, t_unless, t_unless_wide, t_jump, t_map_call, t_map_next,
            t_car, t_cdr, t_add, t_sub, t_mul, t_inc, t_dec, t_less, t_greater, t_less_equal, t_greater_equal,
            t_equal, t_divide, t_null, t_consp, t_eq,
            t_bind_late, t_unbind_late, t_read_late, t_late_forwarded, t_write_late, t_read_cell, t_write_cell,
            t_cell, t_assign_global, t_bind, t_unbind, t_global, t_return, t_call, t_sealed_call, t_cold,
            t_closure, t_direct, t_direct_kernel,
        ];
        for handler in typed {
            assert_eq!((handler as usize) % 64, 0);
        }
    }

    /// Two instructions to a 64-byte line, none across one: what dispatch
    /// reads is the handler and its operands, the rest is `inst::Cold`'s.
    #[test]
    fn inst_is_32_bytes() {
        assert_eq!(std::mem::size_of::<Inst>(), 32);
        assert_eq!(std::mem::align_of::<Inst>(), 32);
    }

    /// Rows left to the primitive, on purpose: each does its work in the
    /// buffer, in text or by allocating, so a kernel saves little of a call.
    /// A new row needs a kernel or a place here.
    const GENERIC_BYTE_OPS: &[&str] = &[
        "current-column", "widen", "end-of-line", "forward-line", "set-buffer",
        "forward-word", "char-syntax", "nreverse", "skip-chars-forward", "skip-chars-backward", "set",
        "fset", "substring", "move-marker", "set-marker", "upcase",
        "downcase", "string=", "string<", "string-equal", "string-lessp", "elt", "rplaca", "rplacd",
        "buffer-substring", "delete-region", "narrow-to-region", "concat", "indent-to-column",
        "indent-to", "cdr-safe", "not",
    ];

    #[test]
    fn every_sealed_row_has_a_kernel_or_is_named_generic() {
        for (name, min, max) in crate::sealed::rows() {
            if GENERIC_BYTE_OPS.contains(&name) {
                continue;
            }
            let covered = (min..=max.min(3)).any(|argc| {
                code::kernel(crate::sealed::target(name, argc).expect("a row's own count"), argc).is_some()
            });
            assert!(covered, "{name} has no kernel and is not named generic");
        }
    }

    #[test]
    fn inline_side_table_tracks_release_and_compaction() {
        let vm = Vm::new();
        let mut program = Program::default();
        let entry = EntryCache {
            world_version: 1,
            target: Value::UNBOUND,
            simple_arity: 0,
            cached: EntryTarget::None,
        };
        let mut instructions = Vec::new();
        for site in 0..3 {
            let mut inst = lower(&vm, Op::Return(0));
            inst.site = site;
            instructions.push(inst);
            program.entries.push(entry);
            program.inline_bodies.push(Some(InlineBody {
                primitive: None,
                left: InlineOperand::Integer(10 + site as i64),
                right: InlineOperand::Nil,
            }));
        }
        program.code.push(Code::for_test(instructions[..2].to_vec()));
        program.code.push(Code::for_test(instructions[2..].to_vec()));
        program.retire_code(&[false, true]);
        assert!(program.inline_bodies[..2].iter().all(Option::is_none));
        assert_eq!(program.free_entries, [0, 1]);
        assert_eq!(program.entries.len(), 3, "retiring keeps the sites where they are");
        assert_eq!(program.code[1][0].site, 2);
        program.close_sites();
        assert_eq!(program.entries.len(), 1);
        assert_eq!(program.inline_bodies.len(), 1);
        assert_eq!(program.code[1][0].site, 0);
        assert!(program.free_entries.is_empty());
        // Immediate-only descriptor evaluation never dereferences the argument pointer.
        assert_eq!(
            program.inline_bodies[0].unwrap().evaluate(&[], false),
            Some(Value::integer(12).unwrap())
        );
        // Past half free, retiring closes the tables and keeps no free list.
        let dead = 3 * SPARE_SITES;
        let mut body = vec![instructions[0]; dead];
        for (site, inst) in body.iter_mut().enumerate() {
            inst.site = site + 1;
        }
        program.code.insert(0, Code::for_test(body));
        program.entries.resize(dead + 1, entry);
        program.inline_bodies.resize(dead + 1, None);
        program.retire_code(&[false, true, true]);
        assert_eq!(program.entries.len(), 1);
        assert_eq!(program.free_entries.capacity(), 0);
    }

    #[test]
    fn forgotten_code_keeps_no_room_from_its_peak() {
        let mut program = Program::default();
        program.entries.reserve(SPARE_SITES * 64);
        program.inline_bodies.reserve(SPARE_SITES * 64);
        program.free_entries.reserve(SPARE_SITES * 64);
        program.forget_code();
        assert!(program.entries.capacity() <= SPARE_SITES && program.inline_bodies.capacity() <= SPARE_SITES
            && program.free_entries.capacity() <= SPARE_SITES);
    }

    fn empty_engine(vm: &mut Vm) -> Engine<'_> {
        Engine {
            vm,
            code: vec![],
            frames_base: 0,
            native_mark: None,
            apply_function: None,
            apply_mark: None,
            stack_used: 0,
            used_limit: 0,
            spread_end: 0,
            call_flags: 0,
            depth_base: 0,
            free_levels: 0,
            depth_offset: 1,
            regs: std::ptr::null_mut(),
            function: 0,
            dynamic: 0,
            error: None,
            fatal_image_failure: false,
            escape: None,
            escape_hooked: false,
            failed_eval_depth: None,
            leaf_fault: None,
        native_floor: 0,
            propagate: false,
            controls: vec![],
            controls_base: 0,
            budget: 0,
            entries: vec![],
            inline_bodies: vec![],
            free_entries: vec![],
            symbol_entries: [SymbolEntry::default(); SYMBOL_ENTRIES],
            park: None,
            #[cfg(debug_assertions)]
            resume: None,
        }
    }

    #[test]
    fn malformed_callee_region_ops_cannot_consume_caller_controls() {
        for (op, kind, diagnostic) in [
            (
                Op::PopHandlers(1),
                ControlKind::Catch(Value::TRUE),
                "invalid image handler depth",
            ),
            (
                Op::LeaveProtect(0),
                ControlKind::Protect { end: 0 },
                "invalid image protect depth",
            ),
            (
                Op::ResumeExit,
                ControlKind::Resume {
                    exit: Escape::Normal(Value::TRUE),
                    diagnostic: None,
                },
                "invalid image resume depth",
            ),
        ] {
            let mut vm = Vm::new();
            vm.mutator.stack.grow(1);
            let mut e = empty_engine(&mut vm);
            e.regs = e.vm.mutator.stack.as_mut_ptr();
            e.controls.push(Control {
                kind,
                dest: 0,
                target: 0,
                dynamic: 0,
                registry: None,
            });
            e.controls_base = 1;
            assert_eq!(cold_exit_control(&mut e, op).err().as_deref(), Some(diagnostic));
            assert_eq!(e.controls.len(), 1, "callee consumed caller control");
        }
    }

    #[test]
    fn normal_escape_cannot_cross_activation_floor() {
        let mut vm = Vm::new();
        let code = vec![lower(&vm, Op::Return(0))];
        let mut regs = [Value::NIL];
        let mut e = empty_engine(&mut vm);
        e.code.push(Code::for_test(code));
        e.regs = regs.as_mut_ptr();
        e.controls.push(Control {
            kind: ControlKind::Protect { end: 0 },
            dest: 0,
            target: 0,
            dynamic: 0,
            registry: None,
        });
        e.controls_base = 1;
        e.escape = Some(Escape::Normal(Value::TRUE));
        // A test's routing keeps no Value across it.
        assert!(orchestrate(Eng::lend(&mut e, lend::test_gc()), (), route_escape, routed).is_none());
        assert_eq!(e.error.as_deref(), Some("invalid image protect depth"));
        assert_eq!(e.controls.len(), 1);
    }

    #[test]
    fn suspended_caller_regions_are_exclusive_forwarded_roots() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        for _ in 0..20 {
            vm.conses.push((Value::NIL, Value::NIL));
        }
        let tag = vm.list_value(&[Value::integer(17).unwrap()]);
        let payload = vm.list_value(&[Value::integer(42).unwrap()]);
        let conditions = vm.list_value(&[Value::integer(73).unwrap()]);
        let mut e = Engine {
            vm: &mut vm,
            code: vec![],
            frames_base: 0,
            native_mark: None,
            apply_function: None,
            apply_mark: None,
            stack_used: 0,
            used_limit: 0,
            spread_end: 0,
            call_flags: 0,
            depth_base: 0,
            free_levels: 0,
            depth_offset: 1,
            regs: std::ptr::null_mut(),
            function: 0,
            dynamic: 0,
            error: None,
            fatal_image_failure: false,
            escape: None,
            escape_hooked: false,
            failed_eval_depth: None,
            leaf_fault: None,
        native_floor: 0,
            propagate: false,
            controls: vec![Control {
                kind: ControlKind::Resume {
                    exit: Escape::Throw(tag, payload),
                    diagnostic: None,
                },
                dest: 0,
                target: 0,
                dynamic: 0,
                registry: None,
            }],
            controls_base: 4,
            budget: 0,
            entries: vec![],
            inline_bodies: vec![],
            free_entries: vec![],
            symbol_entries: [SymbolEntry::default(); SYMBOL_ENTRIES],
            park: None,
            #[cfg(debug_assertions)]
            resume: None,
        };
        e.controls.extend([
            Control {
                kind: ControlKind::Catch(tag),
                dest: 0,
                target: 0,
                dynamic: 0,
                registry: None,
            },
            Control {
                kind: ControlKind::Condition(conditions),
                dest: 0,
                target: 0,
                dynamic: 0,
                registry: None,
            },
            Control {
                kind: ControlKind::Resume {
                    exit: Escape::Normal(payload),
                    diagnostic: None,
                },
                dest: 0,
                target: 0,
                dynamic: 0,
                registry: None,
            },
        ]);
        e.controls.push(Control {
            kind: ControlKind::Resume {
                exit: Escape::Signal(conditions, payload),
                diagnostic: None,
            },
            dest: 0,
            target: 0,
            dynamic: 0,
            registry: None,
        });
        let mut roots = vec![];
        e.visit_values(&mut |v| roots.push(*v));
        assert_eq!(
            roots.len(),
            7,
            "each live handler Value must be traced once"
        );
        e.vm.collect(&mut roots);
        let mut forwarded = roots.into_iter();
        e.visit_values(&mut |v| *v = forwarded.next().unwrap());
        let ControlKind::Resume {
            exit: Escape::Throw(new_tag, new_payload),
            ..
        } = &e.controls[0].kind
        else {
            panic!("lost suspended exit")
        };
        assert_ne!(*new_tag, tag);
        assert_ne!(*new_payload, payload);
        assert_eq!(e.vm.display(*new_tag).unwrap(), "(17)");
        assert_eq!(e.vm.display(*new_payload).unwrap(), "(42)");
        assert_eq!(e.vm.heap_stats().collections, 1);
        assert_eq!(e.vm.heap_stats().reclaimed, 20);
        let mut after = Vec::new();
        e.visit_values(&mut |v| after.push(*v));
        assert_eq!(after.len(), 7);
        for (value, expected) in after
            .iter()
            .zip(["(17)", "(42)", "(17)", "(73)", "(42)", "(73)", "(42)"])
        {
            assert_eq!(e.vm.display(*value).unwrap(), expected);
        }
        for value in after {
            assert!(
                ![tag, payload, conditions].contains(&value),
                "handler Value did not move"
            );
        }
    }
}

/// A raw handler's engine: moved into its dispatch (`crate::brand`).
pub(super) type Eng<'x, 'a> = crate::brand::Eng<'x, Engine<'a>>;
type Handler = unsafe fn(Eng<'_, '_>, *mut Value, *const Inst) -> Value;
type PrimitiveCall = fn(&mut Vm, Primitive, usize, usize) -> Result<Value>;
#[derive(Clone, Copy)]
enum EntryTarget {
    None,
    /// A lowered closure function id.
    Lowered(usize),
    /// A site-eligible generated primitive leaf body.
    Leaf(prim::LeafBody),
    /// A legacy primitive's descriptor, at a site that calls one.
    Primitive(&'static crate::prim_call::CallDesc),
}
#[derive(Clone, Copy)]
struct EntryCache {
    // Nonzero only for a direct call of a closure its symbol's cell holds
    // (exact-arity and capture-free, or `GENERAL_ENTRY`), a
    // closure a generic call reaches through its symbol, TARGET
    // (`remember_symbol`), or a direct call's primitive whose symbol's cell
    // holds it (`direct_site_version`).
    world_version: u64,
    target: Value,
    simple_arity: usize,
    cached: EntryTarget,
}

// A deliberately narrow expression language, not copied IR. Operands contain
// only argument indices or immediate scalars, never an untraced heap Value.
#[derive(Clone, Copy)]
enum InlineOperand {
    Argument(usize),
    Integer(i64),
    Nil,
    True,
}
#[derive(Clone, Copy)]
struct InlineBody {
    primitive: Option<Primitive>,
    left: InlineOperand,
    right: InlineOperand,
}

// Recognize at most three setup/primitive ops and a return. One pure primitive
// is enough for the call-floor workload. Reject all other effects/regions and
// all intermediate results; this keeps bailout completely side-effect free.
#[cold]
#[inline(never)]
fn inline_body(vm: &Vm, function: usize) -> Option<InlineBody> {
    let f = &vm.functions[function];
    if f.pending.is_some() || f.captures != 0 || f.rest || f.required != f.arity || f.code.len() > 8 {
        return None;
    }
    let mut operands = vec![None; f.regs];
    for (n, operand) in operands.iter_mut().take(f.arity).enumerate() {
        *operand = Some(InlineOperand::Argument(n));
    }
    let mut body = None;
    let mut result_reg = None;
    for (index, op) in f.code.iter().enumerate() {
        match *op {
            Op::Const(dst, value) => {
                operands[dst] = Some(if let Some(n) = value.integer_value() {
                    InlineOperand::Integer(n)
                } else if value == Value::NIL {
                    InlineOperand::Nil
                } else if value == Value::TRUE {
                    InlineOperand::True
                } else {
                    return None;
                });
                if result_reg == Some(dst) {
                    return None;
                }
            }
            Op::Move(dst, src) => {
                if result_reg == Some(src) {
                    result_reg = Some(dst);
                } else {
                    operands[dst] = operands[src];
                    if result_reg == Some(dst) {
                        return None;
                    }
                }
            }
            Op::Direct(dst, slot, start, argc)
            | Op::Sealed(dst, slot, start, argc) if body.is_none() => {
                let sealed = matches!(*op, Op::Sealed(..));
                let target = if sealed { sealed::target(&vm.symbol_names[slot], argc)? } else { vm.slots[slot].function };
                let primitive = prim::legacy(target)?;
                let arity = match primitive {
                    Primitive::Inc | Primitive::Dec | Primitive::Null => 1,
                    Primitive::Add
                    | Primitive::Sub
                    | Primitive::Mul
                    | Primitive::Less
                    | Primitive::Equal
                    | Primitive::Eq => 2,
                    _ => return None,
                };
                if argc != arity || !sealed && vm.is_macro(slot) {
                    return None;
                }
                body = Some(InlineBody {
                    primitive: Some(primitive),
                    left: operands[start]?,
                    right: if argc == 2 {
                        operands[start + 1]?
                    } else {
                        InlineOperand::Nil
                    },
                });
                result_reg = Some(dst);
                operands[dst] = None;
            }
            Op::Return(src) if index + 1 == f.code.len() => {
                return if let Some(body) = body {
                    (result_reg == Some(src)).then_some(body)
                } else {
                    Some(InlineBody {
                        primitive: None,
                        left: operands[src]?,
                        right: InlineOperand::Nil,
                    })
                };
            }
            _ => return None,
        }
    }
    None
}

impl InlineBody {
    // No allocation, collection, Lisp call or caller-register write here. Type
    // and overflow misses restart the unchanged generic activation instead of
    // inventing a second numeric/error implementation.
    // Keep numeric fallbacks and their temporary error values outside the
    // dispatch handler, so LLVM can emit a sibling call to the next opcode.
    #[inline(never)]
    /// The body on the call's ARGS, POSITIONED the flag `eq` widens; None,
    /// the generic call, for an argument it does not have.
    fn evaluate(&self, args: &[Value], positioned: bool) -> Option<Value> {
        let read = |operand| match operand {
            InlineOperand::Argument(n) => args.get(n).copied(),
            InlineOperand::Integer(n) => Value::integer(n).ok(),
            InlineOperand::Nil => Some(Value::NIL),
            InlineOperand::True => Some(Value::TRUE),
        };
        let x = read(self.left)?;
        let Some(p) = self.primitive else {
            return Some(x);
        };
        let y = read(self.right)?;
        if p == Primitive::Null {
            return Some(if x == Value::NIL {
                Value::TRUE
            } else {
                Value::NIL
            });
        }
        if p == Primitive::Eq {
            return (x == y || !(positioned && crate::symbols::with_pos::may_be_positioned(x, y))).then_some(if x == y { Value::TRUE } else { Value::NIL });
        }
        let a = x.integer_value()?;
        let b = if matches!(p, Primitive::Inc | Primitive::Dec) {
            1
        } else {
            y.integer_value()?
        };
        match p {
            Primitive::Inc | Primitive::Add => {
                a.checked_add(b).and_then(|n| Value::integer(n).ok())
            }
            Primitive::Dec | Primitive::Sub => {
                a.checked_sub(b).and_then(|n| Value::integer(n).ok())
            }
            Primitive::Mul => a.checked_mul(b).and_then(|n| Value::integer(n).ok()),
            Primitive::Less => Some(if a < b { Value::TRUE } else { Value::NIL }),
            Primitive::Equal => Some(if a == b { Value::TRUE } else { Value::NIL }),
            _ => unreachable!("inline recognizer primitive whitelist"),
        }
    }
}
/// Drop function ID's lowering from CODE, its call sites free for reuse.
fn drop_lowering(code: &mut [Code], entries: &mut [EntryCache], inline_bodies: &mut [Option<InlineBody>], free_entries: &mut Vec<usize>, id: usize) {
    if let Some(code) = code.get_mut(id) {
        for inst in std::mem::replace(code, Code::none()).iter() {
            let site = inst.site as usize;
            inline_bodies[site] = None;
            entries[site].world_version = 0;
            entries[site].target = Value::UNBOUND;
            entries[site].cached = EntryTarget::None;
            free_entries.push(site);
        }
    }
}
/// The request entries a continuation of E released (`prims/eval.rs`),
/// freed now: E ran them, and its lowering of each goes first, before an id
/// is free for the next request to reuse.
#[cold]
fn release_requests(e: &mut Engine<'_>) {
    while let Some(id) = e.vm.request_code.released.pop() {
        drop_lowering(&mut e.code, &mut e.entries, &mut e.inline_bodies, &mut e.free_entries, id);
        e.vm.release_request_entry(id);
    }
}
/// Private lowering is appended once and GC-forwarded in place. Retain it across externally
/// submitted forms instead of relowering the complete retained world per eval.
/// The call sites a forgotten program keeps room for (`forget_code`).
const SPARE_SITES: usize = 1 << 14;
#[derive(Default)]
pub(super) struct Program {
    code: Vec<Code>,
    entries: Vec<EntryCache>,
    inline_bodies: Vec<Option<InlineBody>>,
    free_entries: Vec<usize>,
    // Idle storage is not part of the GC root set: NIL above `dirty`, and
    // all NIL after a collection (`clear_registers`).
    registers: Vec<Value>,
    /// How many of `registers`' first slots may still hold what the last run
    /// wrote; NIL above. Untraced, so cleared before every collection
    /// (`clear_registers`): what they hold is valid until then.
    dirty: usize,
}
impl Program {
    /// Whether it holds no lowered code: no instruction, whose handlers are
    /// function pointers, and no entry cache, which points into the code.
    pub(super) fn holds_nothing(&self) -> bool {
        self.code.is_empty() && self.entries.is_empty()
    }
    #[cfg(test)]
    pub(super) fn code_is_empty(&self) -> bool {
        self.code.iter().all(Code::is_none) && self.entries.len() == self.free_entries.len()
    }
    /// NIL above `dirty`, as idle registers always are; below it, what the
    /// last run left, until the next collection.
    #[cfg(test)]
    pub(super) fn at_rest(&self) -> bool {
        self.registers[self.dirty.min(self.registers.len())..].iter().all(|&v| v == Value::NIL)
    }
    /// All NIL, as a collection leaves idle registers (`clear_registers`).
    #[cfg(test)]
    pub(super) fn cleared(&self) -> bool {
        self.dirty == 0 && self.registers.iter().all(|&v| v == Value::NIL)
    }
    /// NIL over the slots the last run left (`dirty`): before a collection,
    /// which does not trace an idle program's registers and may move what
    /// they hold. WHOLE checks all of the file above `dirty`, not a window.
    pub(super) fn clear_registers(&mut self, whole: bool) {
        let end = self.dirty.min(self.registers.len());
        // Above `dirty` the file holds NIL: a write its run did not count
        // would survive the collection here, stale. Checked over a window
        // in every build (collections are cold), the whole file under verify.
        let to = if whole { self.registers.len() } else { (end + WINDOW).min(self.registers.len()) };
        assert!(self.registers[end..to].iter().all(|&v| v == Value::NIL), "an idle register file holds a value above its run's extent");
        self.registers[..end].fill(Value::NIL);
        self.dirty = 0;
    }
    /// Drop the lowered code an idle program caches; it is lowered again on
    /// first use. The per-site tables keep room for SPARE_SITES at most, so a
    /// peak (a nested load's millions of call sites) leaves no capacity
    /// behind, while an ordinary nested run reuses its room; `code` is
    /// bounded by the function count and keeps its own. Nothing points into
    /// it: no engine runs this program.
    pub(super) fn forget_code(&mut self) {
        self.code.clear();
        self.entries.clear();
        self.entries.shrink_to(SPARE_SITES);
        self.inline_bodies.clear();
        self.inline_bodies.shrink_to(SPARE_SITES);
        self.free_entries.clear();
        self.free_entries.shrink_to(SPARE_SITES);
    }
    pub(super) fn code_len(&self) -> usize {
        self.code.iter().map(|code| code.len()).sum()
    }
    #[cfg(test)]
    pub(super) fn sites(&self) -> usize {
        self.entries.len()
    }
    /// Make the entry cache of function ID's first instruction name TARGET,
    /// which no call does when TARGET is a heap entry: whether ID has
    /// lowered code here.
    #[cfg(test)]
    pub(super) fn plant_entry(&mut self, id: usize, target: Value) -> bool {
        let Some(site) = self.code.get(id).and_then(|code| code.first()).map(|inst| inst.site as usize) else { return false };
        self.entries[site].target = target;
        true
    }
    /// What function ID's lowered code holds, each instruction read on a copy,
    /// and the functions its entry caches enter: for verify's reference
    /// marker (gc_check.rs), apart from `trace_function'.
    pub(super) fn lowered_values(&self, id: usize, value: &mut impl FnMut(Value), function: &mut impl FnMut(usize)) {
        for (inst, cold) in self.code.get(id).into_iter().flat_map(Code::each) {
            let mut copy = *cold;
            copy.visit_values(&mut |v| value(*v));
            let entry = self.entries[inst.site as usize];
            value(entry.target);
            if let EntryTarget::Lowered(callee) = entry.cached {
                function(callee);
            }
        }
    }
    pub(super) fn trace_function(
        &self,
        id: usize,
        values: &mut Vec<Value>,
        functions: &mut Vec<usize>,
    ) {
        let Some(code) = self.code.get(id) else {
            return;
        };
        for (inst, cold) in code.each() {
            let mut copy = *cold;
            copy.visit_values(&mut |v| values.push(*v));
            let entry = self.entries[inst.site as usize];
            values.push(entry.target);
            if let EntryTarget::Lowered(callee) = entry.cached {
                functions.push(callee);
            }
        }
    }
    pub(super) fn release_entry(&mut self, id: usize) {
        drop_lowering(&mut self.code, &mut self.entries, &mut self.inline_bodies, &mut self.free_entries, id);
    }
    /// Drop the code of every function MARKS leaves out, its sites free for
    /// reuse: the work follows what died, not what lives. Past half free
    /// the site tables close up, so a peak is not kept and the cost of
    /// closing them amortises over the sites freed.
    pub(super) fn retire_code(&mut self, marks: &[bool]) {
        for (id, &live) in marks[..self.code.len()].iter().enumerate() {
            // Writing an empty slot would dirty a forked worker's pages.
            if !live && !self.code[id].is_none() {
                self.release_entry(id);
            }
        }
        if self.free_entries.len() > (self.entries.len() - self.free_entries.len()).max(SPARE_SITES) {
            self.close_sites();
        }
    }
    /// Renumber the live sites densely, leaving none free.
    fn close_sites(&mut self) {
        let old = std::mem::take(&mut self.entries);
        let old_inline = std::mem::take(&mut self.inline_bodies);
        self.free_entries = Vec::new();
        for site in self.code.iter_mut().flat_map(Code::sites_mut) {
            let entry = old[*site as usize];
            self.inline_bodies.push(old_inline[*site as usize]);
            *site = code::narrow(self.entries.len());
            self.entries.push(entry);
        }
    }
    pub(super) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        visit_code(&mut self.code, visit);
        for entry in &mut self.entries {
            visit(&mut entry.target);
        }
    }
}
/// A suspended engine's own state, moved here while a nested call or a
/// collection runs (`MutatorRest::suspended`) and moved back as it resumes. The Vm owns
/// it for that long, so the collector reads and rewrites it in place, with no
/// pointer into the engine's frame and no copy. The instruction and entry
/// buffers themselves do not move, so the addresses a suspended handler holds
/// stay good; its registers stay where they are in `Mutator::stack` (`Registers`).
/// It holds no address: the engine keeps its frames, and its registers are a
/// slot, so the record is `Send`.
pub(super) struct Suspended {
    code: Vec<Code>,
    entries: Vec<EntryCache>,
    apply_function: Option<Value>,
    controls: Vec<Control>,
    escape: Option<Escape>,
    /// Where its registers are: file FILE of `Mutator::stack` (`Registers::file`),
    /// the current one until something sets them aside.
    file: usize,
    /// The running activation's function, or `K_FUNCTION` in a continuation.
    function: usize,
    /// The running activation's first register, a slot of file FILE.
    regs: usize,
    /// The highest slot of its file written since the last collection: what
    /// `Vm::clear_dead_tails` clears down to the top.
    stack_used: usize,
    spread_end: usize,
}
// The record holds no address (a step toward a `Send` Vm).
const _: fn() = || { fn send<T: Send>() {} send::<Suspended>(); };
impl Suspended {
    /// The end of the registers this engine still uses in FILE: its running
    /// activation's window, and a pending spread's. A continuation's width is
    /// its layout's, from its header; anything unreadable is the whole file,
    /// so a fault costs retention, never a root.
    fn top(&self, file: &[Value], functions: &[Arc<Function>]) -> usize {
        let start = self.regs;
        let width = if self.function == K_FUNCTION {
            let count = |at: usize| file.get(start + at).and_then(|v| v.integer_value()).and_then(|n| usize::try_from(n).ok());
            count(K_SAVED_N).zip(count(K_ARGS_N)).map(|(saved, args)| K_SAVED + saved + args)
        } else {
            functions.get(self.function).map(|f| f.regs)
        };
        debug_assert!(width.is_some(), "a suspended activation's width is readable");
        match width {
            Some(width) if start <= file.len() => start.saturating_add(width).max(self.spread_end).min(file.len()),
            _ => file.len(),
        }
    }
    pub(super) fn code_len(&self) -> usize {
        self.code.iter().map(|code| code.len()).sum()
    }
    /// The Values its code and entry caches hold, each instruction read on a
    /// copy: what a mark's threads may do while they work.
    pub(super) fn code_values(&self, value: &mut impl FnMut(Value)) {
        for (_, cold) in self.code.iter().flat_map(Code::each) {
            let mut copy = *cold;
            copy.visit_values(&mut |v| value(*v));
        }
        for entry in &self.entries {
            value(entry.target);
        }
    }
    /// What a minor collection reads of its lowered code: that of the
    /// functions CHANGED since the last collection, the rest naming only
    /// what a collection promoted. An entry cache names no heap entry: a
    /// call fills one with a primitive, or with nothing for a closure
    /// (`resolve_entry`), or with a symbol no collection reclaims
    /// (`remember_symbol`), so a minor reads none. Verify's reference walk
    /// reads them all, and reports one that names what a minor freed.
    pub(super) fn minor_values(&self, changed: &[usize], value: &mut impl FnMut(Value)) {
        for (_, cold) in changed.iter().filter_map(|&id| self.code.get(id)).flat_map(Code::each) {
            let mut copy = *cold;
            copy.visit_values(&mut |v| value(*v));
        }
    }
    /// Whether a cleanup of this engine is running: an escape's or a normal
    /// exit's, its record not yet popped (`Op::ResumeExit`).
    pub(super) fn in_cleanup(&self) -> bool {
        self.controls.iter().any(Control::is_cleanup)
    }
    /// Every Value but its code's and entry caches'.
    pub(super) fn visit_state_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        if let Some(function) = &mut self.apply_function { visit(function); }
        for control in &mut self.controls {
            control.visit_values(visit);
        }
        if let Some(exit) = &mut self.escape {
            exit.visit_values(visit);
        }
    }
    /// Every Value it holds, for a compaction's rewrite.
    pub(super) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        visit_code(&mut self.code, visit);
        for entry in &mut self.entries {
            visit(&mut entry.target);
        }
        self.visit_state_values(visit);
    }
}
impl Vm {
    /// Drop the frames from BASE up with the debug-on-exit flags they hold:
    /// an engine's at its end, all of them after a caught panic.
    pub(crate) fn drop_frames(&mut self, base: usize) {
        let rest = &mut self.mutator_rest;
        if rest.flagged_frames != 0 {
            rest.flagged_frames -= rest.frames.get(base..).unwrap_or(&[]).iter().filter(|frame| frame.exit_flag()).count();
            self.debug_hooks_changed();
        }
        self.mutator_rest.frames.truncate(base);
    }
    /// Each register file's traced end, in file order (`Registers::files`):
    /// its engine's top, or the whole file for one no engine owns (a
    /// kernel's, or the stack outside any engine). Read while every engine is
    /// suspended, as in a collection (`may_collect(0)`).
    pub(crate) fn register_tops(&self) -> Vec<usize> {
        register_tops(&self.mutator, &self.mutator_rest, &self.functions)
    }
    /// All active and parked register roots, through each engine's live top.
    pub(crate) fn register_roots(&self) -> Vec<&[Value]> {
        std::iter::once((&self.mutator, &self.mutator_rest))
            .chain(self.owner_turns.all().map(|turn| (&turn.mutator, &turn.rest)))
            .flat_map(|(m, rest)| m.stack.files().zip(register_tops(m, rest, &self.functions)).map(|(f, t)| &f[..t]))
            .collect()
    }
    /// Before marking: NIL over every slot an engine wrote above its top since
    /// the last collection, and its `stack_used` down to the top, and over
    /// what idle programs' last runs left in their registers, so no stale
    /// register keeps an object alive and none is traced later as a root.
    pub(crate) fn clear_dead_tails(&mut self) {
        let whole = self.gc.stress.verify || cfg!(debug_assertions);
        clear_registers(&mut self.mutator, &mut self.mutator_rest, &self.functions, whole);
        for turn in self.owner_turns.all_mut() {
            clear_registers(&mut turn.mutator, &mut turn.rest, &self.functions, whole);
        }
        // Idle programs' registers are not traced: what their last runs left
        // goes before anything moves (`Program::dirty`). Every idle program
        // must be reached here (`programs_mut`): one held anywhere else
        // across a collection would keep stale references.
        for program in self.programs_mut() {
            program.clear_registers(whole);
        }
    }
    /// Every suspended engine's running activation, oldest engine first, as
    /// Lisp data: ((ENGINE running FUNCTION FILE START)...). FUNCTION is nil in
    /// a continuation (`K_CODE`), which runs no function's code. FILE and START
    /// say where its registers are. The frames an engine saved below its
    /// running activation are not listed: they are `MutatorRest::frames`,
    /// whose calls the backtrace names.
    pub(crate) fn suspended_activations(&mut self) -> Value {
        let number = |n: usize| Value::integer(i64::try_from(n).expect("an index fits i64")).expect("an index fits a fixnum");
        let running = self.intern("running");
        let rows: Vec<[Value; 5]> = self.mutator_rest.suspended.iter().enumerate().map(|(engine, record)| {
            let function = if record.function == K_FUNCTION { Value::NIL } else { number(record.function) };
            [number(engine), running, function, number(record.file), number(record.regs)]
        }).collect();
        let rows: Vec<Value> = rows.iter().map(|row| self.list_value(row)).collect();
        self.list_value(&rows)
    }
}
pub(super) fn register_tops(m: &mutator::Mutator, rest: &mutator::MutatorRest, functions: &[Arc<Function>]) -> Vec<usize> {
    let mut tops = vec![None; m.stack.depth() + 1];
    for record in &rest.suspended {
        debug_assert!(tops[record.file].is_none(), "one engine to a register file");
        tops[record.file] = Some(record.top(m.stack.file(record.file), functions));
    }
    tops.into_iter().enumerate().map(|(i, top)| top.unwrap_or(m.stack.file(i).len())).collect()
}

fn clear_registers(m: &mut mutator::Mutator, rest: &mut mutator::MutatorRest, functions: &[Arc<Function>], whole: bool) {
    #[cfg(test)]
    let mut cleared = 0;
    for record in &mut rest.suspended {
        let file = m.stack.file_mut(record.file);
        let top = record.top(file, functions);
        let end = record.stack_used.clamp(top, file.len());
        file[top..end].fill(Value::NIL);
        #[cfg(test)]
        { cleared += end - top; }
        record.stack_used = top;
        // Above `stack_used` a file holds NIL already: a missed raise of
        // it fails here, over a window in every build (a stale slot there
        // would outlive this collection's moves), the whole file under verify.
        let above = &file[end..(end + WINDOW).min(file.len())];
        assert!(above.iter().all(|&v| v == Value::NIL), "a register file holds a value above its engine's extent");
        if whole {
            assert!(file[top..].iter().all(|&v| v == Value::NIL), "a register file holds a value above its engine's top");
        }
    }
    #[cfg(test)]
    CLEARED.with(|log| log.borrow_mut().push(cleared));
}

fn visit_code(code: &mut [Code], visit: &mut impl FnMut(&mut Value)) {
    for code in code {
        code.visit_values(visit);
    }
}
/// One record per call: the suspended caller's resume state, and the
/// backtrace entry the entered activation gives back when it leaves. Five
/// words (`frame_is_40_bytes_without_drop`): register and function ids,
/// binding and control depths and the mark are narrow. Kept in `MutatorRest::frames`, each engine owning the frames from
/// its `frames_base`. The caller's instruction and registers are addresses
/// (`Send`, as `MutatorRest::site_leaf`): a register file never moves under
/// a frame but by `grow_registers`, which rebases them.
// Not `Copy`: a frame's addresses are good only while it is in
// `MutatorRest::frames` (`Frame::call`).
pub(crate) struct Frame {
    pc: usize,
    regs: usize,
    dest: u32,
    function: u32,
    /// The caller's binding base.
    dynamic: u32,
    /// The callee's binding base at entry: its backtrace entry's depth.
    entry_dynamic: u32,
    // Suspended caller's floor; the callee's floor is the shared stack length at entry.
    controls_base: u32,
    /// The activation's backtrace entry, or NO_MARK. A physical activation
    /// can own several real calls (an apply chain); a continuation
    /// activation (K_CODE) owns its primitive's.
    mark: u32,
}
/// A frame's mark (`Frame::mark`): the index of the native activation its
/// call recorded, below `DERIVED`; `NO_MARK` for a continuation's frame,
/// which lists nothing; or, for a call that recorded none, `DERIVED` with
/// the count of native activations below it, its entry read from the frame
/// (`Frame::call`). `EXIT_FLAG` is such a call's debug-on-exit flag.
/// Putting `NO_MARK` at `EXIT_FLAG - 1` keeps both plain derived marks and
/// `NO_MARK` at or above `DERIVED` as signed `i32`, so `ret` tests for any
/// `leave_return` work (`< DERIVED` native mark or `EXIT_FLAG` bit 31) in
/// one signed compare.
const NO_MARK: usize = (EXIT_FLAG - 1) as usize;
const DERIVED: u32 = 1 << 30;
const EXIT_FLAG: u32 = 1 << 31;
impl Frame {
    /// The natives made before this frame's call (its own, above which no derived frame below was entered,
    /// if it recorded one), and whether it recorded none, its entry read by `call`; None for a continuation's.
    #[inline]
    pub(crate) fn floor(&self) -> Option<(usize, bool)> {
        (self.mark != NO_MARK as u32).then_some(((self.mark & !(DERIVED | EXIT_FLAG)) as usize, self.mark & DERIVED != 0))
    }
    /// The callee's binding base when it was entered.
    pub(crate) fn entry_dynamic(&self) -> usize {
        self.entry_dynamic as usize
    }
    /// A derived call's debug-on-exit flag.
    pub(crate) fn exit_flag(&self) -> bool {
        self.mark & EXIT_FLAG != 0
    }
    /// Set a derived call's debug-on-exit flag to ON: whether it changed.
    pub(crate) fn set_exit_flag(&mut self, on: bool) -> bool {
        let was = self.exit_flag();
        self.mark = if on { self.mark | EXIT_FLAG } else { self.mark & !EXIT_FLAG };
        was != on
    }
    /// The call that entered this frame's callee (`call_window`). Only a
    /// frame in `MutatorRest::frames` is asked: nothing outside this module
    /// can hold one popped, as a frame is not `Copy` and `pop_frame` is the
    /// engine's.
    pub(crate) fn call(&self) -> Option<(Value, &[Value])> {
        call_window::<false>(self.pc, self.regs)
    }
    /// Whether the backtrace lists this derived frame: every call but an `eval' request's
    /// (`call_window`), whose closure Lisp must not hold past its entry's release.
    #[inline]
    pub(crate) fn listed(&self) -> bool {
        call_window::<true>(self.pc, self.regs).is_some()
    }
}
/// The call made by the instruction before AFTER, read from REGS: function and
/// arguments slice (for `&K_CODE[1]`, `K_F` and args after saved regs). None
/// for non-calls and `eval' requests (`Frame::listed`). When `LISTED_ONLY`,
/// skips callee/slice loads. Safe only with addresses a live frame or site keeps.
#[inline]
fn call_window<'a, const LISTED_ONLY: bool>(after: usize, regs: usize) -> Option<(Value, &'a [Value])> {
    let r = regs as *const Value;
    // SAFETY: as the function's contract: AFTER is one past a call
    // instruction of live lowered code (or `&K_CODE[1]`) and REGS its
    // caller's registers, rebased whenever its file grows; nothing writes
    // them while the callee runs, and a call's operands lie in that
    // frame, as lowering checked.
    // UNSAFE(a frame's saved instruction and register addresses, the threaded calling convention)
    unsafe {
        let (function, start, argc) = if after == &K_CODE[1] as *const Inst as usize {
            let count = |at: usize| (*r.add(at)).integer_value().and_then(|n| usize::try_from(n).ok());
            if free_level_packed(count(K_THEN)?) { return None; }
            let (saved, argc) = (count(K_SAVED_N)?, count(K_ARGS_N)?);
            if LISTED_ONLY { return Some((Value::NIL, &[])); }
            (*r.add(K_F), K_SAVED + saved, argc)
        } else {
            let inst = &*(after as *const Inst).sub(1);
            if LISTED_ONLY { return (inst.call_kind() != CallKind::None).then_some((Value::NIL, &[])); }
            let (start, argc) = inst.call_window()?;
            let callee = inst.b as usize;
            let function = if matches!(inst.call_kind(), CallKind::Direct | CallKind::Sealed) { Value::reference(callee + 1, 7) } else { *r.add(callee) };
            (function, start, argc)
        };
        Some((function, std::slice::from_raw_parts(r.add(start), argc)))
    }
}
#[derive(romacs_snapshot::Snapshot)]
pub(super) enum Escape {
    Normal(Value),
    Throw(Value, Value),
    Signal(Value, Value),
    Error { condition: Value, object: Value, conditions: Value, target: Option<usize> },
}
impl Vm {
    /// EXIT as `romacs-turn-end` takes an outcome: `(throw TAG VALUE)`,
    /// `(quit)`, or `(error (CONDITION . DATA))`, a throw with no catch
    /// being its `no-catch` error.
    pub(crate) fn exit_outcome(&mut self, exit: &Escape) -> Value {
        let quit = self.known_symbol(crate::known::Known::Quit);
        let error = match *exit {
            Escape::Throw(tag, value) => {
                let head = self.known_symbol(crate::known::Known::Throw);
                return self.list_value(&[head, tag, value]);
            }
            Escape::Signal(condition, _) | Escape::Error { condition, .. } if condition == quit => return self.list_value(&[quit]),
            Escape::Signal(condition, data) => self.alloc_cons(condition, data),
            Escape::Error { object, .. } => object,
            Escape::Normal(_) => Value::NIL,
        };
        let head = self.known_symbol(crate::known::Known::Error);
        self.list_value(&[head, error])
    }
}
impl Escape {
    pub(super) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        match self {
            Self::Normal(v) => visit(v),
            Self::Throw(a, b) | Self::Signal(a, b) => { visit(a); visit(b); }
            Self::Error { condition, object, conditions, .. } => {
                visit(condition); visit(object); visit(conditions);
            }
        }
    }
}
enum ControlKind {
    HandlerBind { mark: usize },
    Catch(Value),
    Condition(Value),
    Protect {
        end: usize,
    },
    Resume {
        exit: Escape,
        diagnostic: Option<String>,
    },
}
impl Control {
    fn is_cleanup(&self) -> bool {
        matches!(self.kind, ControlKind::Resume { .. })
    }
}
struct Control {
    kind: ControlKind,
    dest: usize,
    target: usize,
    dynamic: usize,
    registry: Option<usize>,
}
impl Control {
    fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        match &mut self.kind {
            ControlKind::Catch(v) | ControlKind::Condition(v) => visit(v),
            ControlKind::Resume { exit, .. } => exit.visit_values(visit),
            ControlKind::Protect { .. } | ControlKind::HandlerBind { .. } => {}
        }
    }
}
/// Unbind N bindings when no variable is trapped: no watcher runs, so no
/// Lisp, and nothing can collect. The first restore that signals is consumed
/// and its escape returned, like unbind_to's pop. None, with nothing done,
/// when a trapped variable makes the unbinding a lend (`unbind_lent`).
fn unbind_now(e: &mut Engine<'_>, n: usize) -> Option<Option<Escape>> {
    if n > 0 && !e.vm.trapped.is_empty() {
        return None;
    }
    for _ in 0..n {
        // REENTRY(unbind_one, clean): only with no watchers at all: it runs no Lisp
        if e.vm.unbind_one().is_err() {
            return Some(e.vm.mutator.propagated_escape.take());
        }
    }
    Some(None)
}
/// `unbind_now`'s lend: the unlet watchers may collect. True when a restore
/// signalled; its escape is then the pending one.
fn unbind_lent<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, n: usize) -> bool {
    // REENTRY(unbind, suspended): `lend::unbind', which takes the permission
    lend::unbind(m, gc, n, (), |e, (), signal| signal.map(|signal| e.escape = Some(signal)).is_some())
}
/// Unbind N from orchestration: in a leaf when nothing is trapped, else lent.
/// True when a restore signalled; its escape is then the pending one.
#[inline]
fn unbind_from<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, n: usize) -> bool {
    let done = m.leaf(n, |e, n| unbind_now(e, n).map(|signal| signal.map(|signal| e.escape = Some(signal)).is_some()));
    match done {
        Some(signalled) => signalled,
        None => unbind_lent(m, gc, n),
    }
}
/// GNU signal_or_quit: call the edebug hook before unwinding, borrowing at
/// most twenty levels from the reserve, on the pending signal's CONDITION
/// and DATA. Whether its escape replaced the pending one.
#[cold]
#[inline(never)]
fn signal_hook<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, failed_depth: Option<usize>) -> bool {
    let form = m.leaf((), |e, ()| {
        let Some(&Escape::Signal(condition, data)) = e.escape.as_ref() else { return None };
        let slot = e.vm.slot("signal-hook-function");
        let hook = e.vm.variable_value(slot).ok()?;
        if hook == Value::NIL || hook == Value::UNBOUND || speculative(e, condition) { return None; }
        Some(Form::List(vec![Form::Sym("funcall".into()), quoted(e.vm, hook), quoted(e.vm, condition), quoted(e.vm, data)]))
    });
    form.is_some_and(|form| run_in_signal(m, gc, &form, 20, failed_depth).is_err())
}

/// GNU maybe_call_debugger and call_debugger past the tests
/// `debugger_wanted' makes, on the pending error's CONDITIONS and OBJECT:
/// the Lisp half tests them, then `debugger' runs under call_debugger's
/// bindings, borrowing two hundred levels. The form is the signal path's
/// own, so the debugger's frame sits on the signalling one, as GNU's C
/// leaves it. Whether its escape replaced the pending one.
#[cold]
#[inline(never)]
pub(super) fn call_debugger<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, failed_depth: Option<usize>) -> bool {
    let (test, call) = m.leaf((), |e, ()| {
        let Some(&Escape::Error { conditions, object, .. }) = e.escape.as_ref() else { unreachable!("a pending error") };
        let sym = |name: &str| Form::Sym(name.into());
        let bind = |name: &str, value: &str| Form::List(vec![sym(name), sym(value)]);
        let test = Form::List(vec![sym(DEBUGGER_HELPER), quoted(e.vm, conditions), quoted(e.vm, object)]);
        let call = Form::List(vec![sym("funcall"), sym("debugger"), Form::List(vec![sym("quote"), sym("error")]), quoted(e.vm, object)]);
        let bindings = Form::List(vec![bind("debugger-may-continue", "t"), bind("inhibit-redisplay", "nil"),
                                       bind("inhibit-debugger", "t"), bind("inhibit-changing-match-data", "nil")]);
        // GNU tests eligibility in C: the helper's calls are no stops for a
        // `debug-on-next-call' (debug-on-event's). The debugger runs after the
        // hold, so it may arm the variable again (`d').
        e.vm.profiler.held += 1;
        (test, Form::List(vec![sym("let"), bindings, call]))
    });
    let wanted = run_in_signal(m, gc.by_ref(), &test, 200, failed_depth);
    m.leaf((), |e, ()| e.vm.profiler.held -= 1);
    match wanted {
        Err(()) => true,
        Ok(false) => false,
        Ok(true) => run_in_signal(m, gc, &call, 200, failed_depth).is_err(),
    }
}

/// VALUE as a quoted, rooted form object.
fn quoted(vm: &Vm, value: Value) -> Form {
    Form::List(vec![Form::Sym("quote".into()), Form::Object(handle::FormObject::new(vm, value))])
}

/// Run FORM on the signal path, before unwinding, borrowing ROOM levels; the
/// escape it leaves replaces the pending one (Err). Its objects are rooted
/// handles, and the pending escape is engine state the suspension traces.
/// Ok(whether its value is non-nil), read at once.
fn run_in_signal<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, form: &Form, room: i64, failed_depth: Option<usize>) -> std::result::Result<bool, ()> {
    let around = m.leaf((room, failed_depth), |e, (room, failed_depth)| {
        let saved_depth = e.vm.mutator.eval_depth;
        // A refused activation has already incremented GNU's depth, even though
        // no register frame was installed for it.
        e.vm.mutator.eval_depth = failed_depth.unwrap_or(e.depth());
        let token = e.vm.max_ensure_room(room);
        e.vm.mutator.propagated_escape = None;
        e.vm.mutator.propagated_eval_depth = None;
        e.vm.mutator.propagated_escape_hooked = false;
        (saved_depth, token)
    });
    lend::nested(m, gc, Nested::Form(form), around, |e, (saved_depth, token), result| {
        let replacement = e.vm.mutator.propagated_escape.take();
        if let Some(old) = token { e.vm.restore_stack_limits(old); }
        e.vm.mutator.eval_depth = saved_depth;
        match (result, replacement) {
            (_, Some(escape)) => {
                e.escape = Some(escape);
                Err(())
            }
            (Err(error), None) => {
                let message = e.vm.make_lisp_string(error.into_bytes(), true);
                let data = e.vm.list_value(&[message]);
                e.escape = Some(Escape::Signal(e.vm.intern("error"), data));
                Err(())
            }
            (Ok(value), None) => Ok(value != Value::NIL),
        }
    })
}
/// The escape an engine error leaves, when no escape is pending: its
/// message's condition, with the message as data for a plain `error'.
fn unrouted(e: &mut Engine<'_>, original: Option<&str>) -> Escape {
        let text = original.unwrap_or("error");
        let condition = if text.contains("unbound variable") {
            "void-variable"
        } else if text.contains("file missing") {
            "file-missing"
        } else if text.contains("file error") {
            "file-error"
        } else if text.contains("invalid function") {
            "invalid-function"
        } else if text.contains("non-function") {
            "void-function"
        } else if text.contains("arity") || text.contains("number of arguments") {
            "wrong-number-of-arguments"
        } else if text.contains("index out of range") {
            "args-out-of-range"
        } else if text.contains("overflow") || text.contains("arithmetic error") {
            "arith-error"
        } else if text.contains("circular") {
            "circular-list"
        } else if text.contains("required") || text.contains("value type") {
            "wrong-type-argument"
        } else {
            "error"
        };
        let slot = e.vm.slot(condition);
        // A plain error keeps its message as data, as GNU's `error' does.
        let data = match original {
            Some(message) if condition == "error" => {
                let message = e.vm.make_lisp_string(message.as_bytes().to_vec(), true);
                e.vm.list_value(&[message])
            }
            _ => Value::NIL,
        };
        Escape::Signal(Value::reference(slot + 1, 7), data)
}
/// Pop the innermost control and land the pending escape there if it takes
/// it, Some(the target in this activation's code): a protect region's
/// cleanup keeps the exit (with ORIGINAL, the diagnostic) in its resume
/// record; a catch or condition case takes the payload into its register,
/// and its handler's first tick polls (lisp-speed 13.4).
#[inline]
fn land(e: &mut Engine<'_>, original: &Option<String>) -> Option<usize> {
    let control = e.controls.pop().unwrap();
    let matches = match (&control.kind, e.escape.as_ref().expect("a routed escape")) {
        (ControlKind::Protect { .. }, _) => true,
        (ControlKind::Catch(tag), Escape::Throw(wanted, _)) => {
            *tag != Value::NIL && tag == wanted
        }
        (ControlKind::Condition(_), Escape::Error { target, .. }) => {
            control.registry.is_some() && control.registry == *target
        }
        _ => false,
    };
    release_control(e, &control);
    if !matches { return None; }
    let escape = e.escape.take().unwrap();
    match control.kind {
        ControlKind::Protect { end } => {
            // Its cleanup runs until `Op::ResumeExit' pops the record.
            e.controls.push(Control {
                kind: ControlKind::Resume {
                    exit: escape,
                    diagnostic: original.clone(),
                },
                dest: control.dest,
                target: end,
                dynamic: control.dynamic,
                registry: None,
            });
        }
        ControlKind::Catch(_) | ControlKind::Condition(_) => {
            // Caught: a quit from C-g unwinding to here ends here,
            // and a throw's no-catch caught here retires its mark.
            e.vm.mutator.quit_unwinding = false;
            if let Escape::Error { object, .. } = &escape {
                e.vm.retire_thrown_no_catch(*object);
            }
            if matches!(control.kind, ControlKind::Condition(_)) {
                while e.controls.len() > e.controls_base
                    && e.controls.last().is_some_and(|previous| {
                        previous.dest == control.dest
                            && matches!(previous.kind, ControlKind::Condition(_))
                    })
                {
                    let sibling = e.controls.pop().unwrap();
                    release_control(e, &sibling);
                }
            }
            let payload = match escape {
                Escape::Throw(_, value) => value,
                Escape::Error { object, .. } => object,
                Escape::Signal(_, _) => unreachable!("signal search normalizes errors"),
                Escape::Normal(_) => unreachable!(),
            };
            e.set_reg(control.dest, payload);
            // What a poll here would take (a due collection, aftermath, a
            // pending quit) the handler's first tick takes, a back-jump or a
            // Lisp entry; a handler of primitives only leaves them to its
            // engine's next tick, the next engine entry or the request's end.
            // A cleanup's entry takes nothing: its resume record is on top
            // (gc-smooth 4.12, invariant 5).
            e.budget = 0;
        }
        ControlKind::Resume { .. } | ControlKind::HandlerBind { .. } => unreachable!(),
    }
    Some(control.target)
}
/// Leave this activation for its caller's (true), or end the engine with the
/// escape as its error, or as the escape it propagates to an `eval' caller.
fn leave_frame(e: &mut Engine<'_>, original: &Option<String>) -> bool {
    if let Some(frame) = e.pop_frame() {
        leave_call(e, frame.mark as usize);
        e.regs = frame.regs as *mut Value;
        e.function = frame.function as usize;
        e.dynamic = frame.dynamic as usize;
        e.controls_base = frame.controls_base as usize;
        return true;
    }
    let escape = e.escape.take().expect("a routed escape");
    let mut original = original.clone();
    if let Escape::Error { condition, object, .. } = &escape {
        let (_, data) = e.vm.cons_pair(*object).unwrap();
        let name = e.vm.display(*condition).unwrap_or_default();
        if name == "excessive-lisp-nesting" {
            original = Some(format!("Lisp nesting exceeds `max-lisp-eval-depth': {}", e.vm.display(data).unwrap_or_default()));
        }
        // GNU's printed error, (CONDITION . DATA), whenever no
        // message was recorded: a condition re-raised across a
        // nested load (`require') keeps its data. void-* always do.
        if matches!(name.as_str(), "void-function" | "void-variable") || original.is_none() {
            let values = e.vm.display(data).unwrap_or_default();
            original = Some(format!("({name}{})", values.strip_prefix('(').and_then(|s| s.strip_suffix(')')).filter(|s| !s.is_empty()).map(|s| format!(" {s}")).unwrap_or_default()));
        }
    }
    if e.propagate {
        e.error = Some(original.unwrap_or_else(|| "escape propagated to the eval caller".into()));
        e.vm.mutator.propagated_escape = Some(escape);
        e.vm.mutator.propagated_escape_hooked = true;
        e.vm.mutator.propagated_eval_depth = None;
        return false;
    }
    e.error = Some(original.unwrap_or_else(|| match escape {
        Escape::Throw(_, _) => "no-catch".into(),
        Escape::Signal(condition, _) | Escape::Error { condition, .. } => format!("unhandled signal {}",
            e.vm.display(condition).unwrap_or_else(|_| "invalid condition".into())),
        Escape::Normal(_) => unreachable!(),
    }));
    false
}
/// A throw no catch takes becomes GNU's `no-catch' signal (true). A
/// top-level request's engine hands it to its Rust caller as a throw
/// instead, unless a condition case or `handler-bind` in reach could see
/// the signal: a primitive's chain (`prim::Step`) running Lisp in that
/// engine, as the command loop's step does, sees it as GNU's would.
#[inline]
fn no_catch(e: &mut Engine<'_>) -> bool {
    let Some(Escape::Throw(tag, value)) = e.escape else { return false };
    let mut reach = e.vm.mutator.signal_handlers.iter().rev().take_while(|h| !matches!(h, SignalHandler::Boundary));
    if reach.clone().any(|h| matches!(h, SignalHandler::Catch(wanted) if *wanted != Value::NIL && *wanted == tag))
        || (e.propagate && e.depth_base <= 1
            && !reach.any(|h| matches!(h, SignalHandler::Condition { .. } | SignalHandler::Bind { .. })))
    {
        return false;
    }
    let slot = e.vm.slot("no-catch");
    let data = e.vm.list_value(&[tag, value]);
    e.escape = Some(Escape::Signal(Value::reference(slot + 1, 7), data));
    true
}
/// Regions belong to register activations. Unwinding consumes those same frames;
/// no record copies a frame pointer, register pointer, or function identity.
/// The instruction in this activation's code that the escape lands at, or
/// None as the engine ends. The escape stays the pending one,
/// traced, across every restore and handler that runs Lisp on the way.
#[inline(never)]
fn route_escape<'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, (): ()) -> Option<usize> {
    // What the native call that escaped queued came before its escape.
    drain_writes(&mut m, gc.by_ref());
    let (mut original, failed_depth, hooked) = m.leaf((), |e, ()| {
        let original = e.error.take();
        if e.escape.is_none() {
            e.escape = Some(unrouted(e, original.as_deref()));
        }
        (original, e.failed_eval_depth.take(), std::mem::take(&mut e.escape_hooked))
    });
    if prepare_signal(&mut m, gc.by_ref(), hooked, failed_depth) { original = None; }
    // Marked a throw only if no handler-bind or debugger replaced it.
    if m.leaf((), |e, ()| no_catch(e)) && !prepare_signal(&mut m, gc.by_ref(), false, None) {
        m.leaf((), |e, ()| if let Some(Escape::Error { object, .. }) = e.escape { e.vm.mutator.thrown_no_catch.push(object) });
    }
    // From here routing holds aftermath (`Vm::unwinding`; the driver
    // gives it back): the watchers its restores run, and the hooks and
    // handlers it calls while unwinding, start none. The signal-time calls
    // above come before any control is popped, so an escape from them only
    // replaces the signal, and a debugger they enter holds nothing back.
    m.leaf((), |e, ()| {
        e.vm.mutator.unwinding += 1;
        leave_native(e);
        e.apply_function = None;
        if let Some(mark) = e.apply_mark.take() { e.vm.trace_leave(mark); }
        e.call_flags = 0;
    });
    loop {
        // Unwind while each intervening handler is still live: restoring
        // a saved integer forwarding can replace the pending escape.
        while let Some(n) = m.leaf((), |e, ()| (e.controls.len() > e.controls_base).then(|| e.vm.mutator.dynamic.len() - e.controls.last().unwrap().dynamic)) {
            if unbind_from(&mut m, gc.by_ref(), n) {
                prepare_signal(&mut m, gc.by_ref(), false, None);
                original = None;
                continue;
            }
            if let Some(landing) = m.leaf(&original, |e, original| land(e, original)) {
                return Some(landing);
            }
        }
        // A normal region completion must never cross a call boundary.
        let normal = m.leaf((), |e, ()| {
            let normal = matches!(e.escape, Some(Escape::Normal(_)));
            if normal {
                e.escape = None;
                e.error = Some("invalid image protect depth".into());
            }
            normal
        });
        if normal {
            return None;
        }
        let n = m.leaf((), |e, ()| e.vm.mutator.dynamic.len() - e.dynamic);
        if unbind_from(&mut m, gc.by_ref(), n) {
            prepare_signal(&mut m, gc.by_ref(), false, None);
            original = None;
            continue;
        }
        if !m.leaf(&original, |e, original| leave_frame(e, original)) {
            return None;
        }
    }
}
/// The driver's continuation of `route_escape`: the registers and
/// instruction to resume at.
fn routed(e: Eng<'_, '_>, landing: Option<usize>) -> Option<(*mut Value, *const Inst)> {
    let target = landing?;
    // A protected call's landing is its continuation activation's
    // (`K_CAUGHT`), which runs no function's code.
    let at = if e.function == K_FUNCTION { K_CODE.get(target).map(|inst| inst as *const Inst) } else { e.code[e.function].at(target) };
    let at = at.expect("a landing inside its activation's code");
    Some((e.regs, at))
}
pub(super) struct Engine<'a> {
    pub(super) vm: &'a mut Vm,
    code: Vec<Code>,
    /// The highest slot of the file written since the last collection, or
    /// since the engine began: frame entry, a continuation's layout and
    /// `apply`'s spread raise it, and a collection lowers it to the engine's
    /// top after clearing above (`Vm::clear_dead_tails`).
    stack_used: usize,
    /// The furthest byte address covered by both the register file's room
    /// (`file_limit`) and `stack_used`, kept with both (`sync_used_limit`).
    used_limit: usize,
    /// The end of `apply`'s spread while it is pending, else 0: the top a
    /// collection traces covers it (`Suspended::top`).
    spread_end: usize,
    /// Nonzero while any engine-local rare call state is armed (`native_mark`,
    /// `apply_function`, `apply_mark`, `spread_end`), tested with `Vm::call_flags`.
    call_flags: u8,
    /// The first of `MutatorRest::frames` this engine owns: those below
    /// are suspended outer engines'.
    frames_base: usize,
    native_mark: Option<usize>,
    apply_function: Option<Value>,
    // Until entry, a spreader's calls have no physical callee to unwind them.
    apply_mark: Option<usize>,
    depth_base: usize,
    /// Frames of this engine GNU counts no eval level for: one per live
    /// `eval' request (`discount_level`).
    free_levels: usize,
    /// `depth_base - free_levels - frames_base + 1` modulo `usize`: adding
    /// `frames.len()` gives the next call's attempted eval depth in one
    /// instruction.
    depth_offset: usize,
    regs: *mut Value,
    function: usize,
    dynamic: usize,
    error: Option<String>,
    fatal_image_failure: bool,
    pub(super) escape: Option<Escape>,
    escape_hooked: bool,
    failed_eval_depth: Option<usize>,
    /// A site leaf's fault, on its way to `leaf_failed'.
    leaf_fault: Option<prim::Fault>,
    /// Lowest native stack address at which an activation may start (R193).
    native_floor: usize,
    /// This engine runs an `eval` form: an escape reaching its outermost frame
    /// is handed to the calling engine instead of becoming an error string.
    propagate: bool,
    // One side stack for all activations. Only [controls_base..] belongs to this one.
    controls: Vec<Control>,
    controls_base: usize,
    budget: i64,
    entries: Vec<EntryCache>,
    inline_bodies: Vec<Option<InlineBody>>,
    free_entries: Vec<usize>,
    /// Symbols' resolutions, remembered (`SymbolEntry`).
    symbol_entries: [SymbolEntry; SYMBOL_ENTRIES],
    /// A `Step::Park`'s wait, from its layout (`take_step`) until the engine
    /// parks or blocks on it (`park_or_block`).
    park: Option<crate::quit::WaitRecord>,
    #[cfg(debug_assertions)]
    resume: Option<(*mut Value, *const Inst)>,
}
/// `Engine::call_flags` bits mirroring the four engine-local rare call fields.
const CF_NATIVE: u8 = 1 << 0;
const CF_APPLY_FN: u8 = 1 << 1;
const CF_APPLY_MARK: u8 = 1 << 2;
const CF_SPREAD: u8 = 1 << 3;

impl Engine<'_> {
    /// Recompute `call_flags` from the four engine-local rare call fields.
    #[inline(always)]
    fn sync_call_flags(&mut self) {
        self.call_flags = (u8::from(self.native_mark.is_some()) * CF_NATIVE)
            | (u8::from(self.apply_function.is_some()) * CF_APPLY_FN)
            | (u8::from(self.apply_mark.is_some()) * CF_APPLY_MARK)
            | (u8::from(self.spread_end != 0) * CF_SPREAD);
    }
    /// Recompute `used_limit` after `stack_used` or the register file changes.
    #[inline]
    fn sync_used_limit(&mut self) {
        let file = &self.vm.mutator.stack;
        let high = (file.as_ptr() as usize)
            .saturating_add(self.stack_used.saturating_mul(std::mem::size_of::<Value>()));
        self.used_limit = file_limit(file).min(high);
    }
    /// Raise `stack_used` to cover END slots and refresh `used_limit`.
    #[inline]
    fn raise_stack_used(&mut self, end: usize) {
        if end > self.stack_used {
            self.stack_used = end;
            self.sync_used_limit();
        }
    }
    #[inline(always)]
    fn debug_check_call_state(&self) {
        debug_assert_eq!(
            self.call_flags,
            (u8::from(self.native_mark.is_some()) * CF_NATIVE)
                | (u8::from(self.apply_function.is_some()) * CF_APPLY_FN)
                | (u8::from(self.apply_mark.is_some()) * CF_APPLY_MARK)
                | (u8::from(self.spread_end != 0) * CF_SPREAD),
            "Engine::call_flags out of sync"
        );
        debug_assert_eq!(
            self.vm.call_flags,
            (u8::from(self.vm.profiler.active) * crate::CALL_PROFILER)
                | (u8::from(self.vm.mutator.backtrace.observing()) * crate::CALL_OBSERVING),
            "Vm::call_flags out of sync"
        );
    }
    /// Set GNU's eval depth to this engine's, giving the old one back.
    fn swap_eval_depth(&mut self) -> usize {
        let depth = self.depth();
        std::mem::replace(&mut self.vm.mutator.eval_depth, depth)
    }
    /// GNU's eval depth here: the levels below this engine and its frames'.
    fn depth(&self) -> usize {
        self.depth_base + self.frame_count() - self.free_levels
    }
    /// How many frames this engine owns (`frames_base`).
    #[inline(always)]
    fn frame_count(&self) -> usize {
        self.vm.mutator_rest.frames.len() - self.frames_base
    }
    /// This engine's innermost frame, if it has one.
    #[inline(always)]
    fn top_frame(&self) -> Option<&Frame> {
        if self.frame_count() == 0 { None } else { self.vm.mutator_rest.frames.last() }
    }
    /// Pop this engine's innermost frame, never an outer engine's.
    #[inline(always)]
    fn pop_frame(&mut self) -> Option<Frame> {
        if self.frame_count() == 0 { None } else { self.vm.mutator_rest.frames.pop() }
    }
    fn in_cleanup(&self) -> bool {
        self.controls.iter().any(Control::is_cleanup)
    }
    /// `Vm::safe_runner` from this running engine, its own cleanups included.
    fn safe_runner(&mut self) -> Option<Value> {
        if self.in_cleanup() { None } else { self.vm.safe_runner(1) }
    }
    #[cfg(test)]
    fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        visit_code(&mut self.code, visit);
        for entry in &mut self.entries {
            visit(&mut entry.target);
        }
        if let Some(function) = &mut self.apply_function { visit(function); }
        for control in &mut self.controls {
            control.visit_values(visit);
        }
        if let Some(exit) = &mut self.escape {
            exit.visit_values(visit);
        }
    }
}
/// Arguments a native call into Lisp passes in registers; more go to
/// `apply' as one list (`Vm::reader_trampoline`).
const TRAMPOLINE_ARITY: usize = 8;

impl Vm {
    /// Call FUNCTION with ARGS from native code, the caller's register stack
    /// set aside (traced, its allocation unmoved for suspended engines' raw
    /// pointers). FUNCTION and ARGS are rooted in the trampoline's registers;
    /// the caller keeps nothing else across the call unless it is rooted.
    pub(crate) fn reader_call(&mut self, function: Value, args: &[Value]) -> Result<Value> {
        // Compiling a trampoline allocates nothing that can collect.
        let trampoline = self.reader_trampoline(args.len())?;
        // On the stack: the entry copies them into its registers before
        // anything can collect, as it would a heap copy.
        let mut array = [Value::NIL; TRAMPOLINE_ARITY + 1];
        let spread;
        let registers: &[Value] = if args.len() <= TRAMPOLINE_ARITY {
            array[0] = function;
            array[1..=args.len()].copy_from_slice(args);
            &array[..=args.len()]
        } else {
            spread = [function, self.list_value(args)];
            &spread
        };
        // A leaf's Lisp comes here, by pending variables, `safe_call' and
        // watchers: it sees the leaf's frame, whichever way it came.
        // REENTRY(leaf_lisp, rooted): FUNCTION and ARGS, on the native stack, become the trampoline's registers at its entry, before anything can collect
        self.leaf_lisp(|vm| {
            vm.mutator.propagate_next = true;
            // REENTRY(execute_args_once, suspended): the caller set its engine aside; ARGS become the callee's registers before it can collect
            let result = execute_args_once(vm, trampoline, registers);
            vm.mutator.propagate_next = false;
            result
        })
    }
    /// RUN, which runs Lisp for the leaf a site is running: the caller's
    /// register stack set aside meanwhile (traced, its allocation unmoved),
    /// with no escape pending from before, so what RUN's Lisp signals is
    /// the one `propagated_escape` holds after it. RUN sees the leaf's frame.
    pub(crate) fn leaf_lisp<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
        self.with_site_leaf(|vm| {
            vm.suspend_stack();
            vm.mutator.propagated_escape = None;
            vm.mutator.propagated_escape_hooked = false;
            vm.mutator.propagated_eval_depth = None;
            let out = run(vm);
            vm.resume_stack();
            vm.end_nested_execution();
            out
        })
    }
    /// BODY, with the activation recorded of any leaf a site is running with
    /// none: what BODY runs or publishes sees that frame.
    pub(crate) fn with_site_leaf<T>(&mut self, body: impl FnOnce(&mut Self) -> T) -> T {
        let site = std::mem::take(&mut self.mutator_rest.site_leaf);
        let mark = self.record_site_leaf(site);
        let result = body(self);
        if let Some(mark) = mark {
            self.trace_leave(mark);
        }
        self.mutator_rest.site_leaf = site;
        result
    }
    /// The activation `trace_call' would have made for the leaf at SITE.
    fn record_site_leaf(&mut self, site: (usize, usize)) -> Option<usize> {
        if site.0 == 0 {
            return None;
        }
        // `leaf_call' set SITE and is still running: the instruction and its
        // registers are live, and nothing has widened them.
        let (function, args) = call_window::<false>(site.0 + std::mem::size_of::<Inst>(), site.1)?;
        let slot = std::mem::size_of::<Value>();
        let offset = (args.as_ptr() as usize - self.mutator.stack.as_ptr() as usize) / slot;
        let args = backtrace::Arguments::Registers { stack: self.mutator.stack.depth(), offset, count: args.len() };
        Some(self.mutator.backtrace.enter(function, args, self.mutator.dynamic.len()))
    }
    /// The permanent function a native call of N arguments enters:
    /// `(lambda (f a1 .. aN) (funcall f a1 .. aN))`, or for more than
    /// TRAMPOLINE_ARITY `(lambda (f args) (apply f args))`. Its own `Call`
    /// does what any Lisp call does (captures, arity, `&rest`, autoload,
    /// escapes), so no native call compiles a request form. Lexical and
    /// eager whatever is being compiled or evaluated now, its parameters
    /// uninterned: the callee sees no binding of its own.
    fn reader_trampoline(&mut self, n: usize) -> Result<usize> {
        let index = n.min(TRAMPOLINE_ARITY + 1);
        if let Some(&Some(id)) = self.reader_trampolines.get(index) {
            return Ok(id);
        }
        let spread = index > TRAMPOLINE_ARITY;
        let parameter = || Form::Generated(crate::expand::generated_id());
        let params: Vec<Form> = (0..if spread { 2 } else { index + 1 }).map(|_| parameter()).collect();
        let head = if spread { "apply" } else { "funcall" };
        let body = Form::List(std::iter::once(Form::Sym(head.into())).chain(params.iter().cloned()).collect());
        let scope = std::mem::replace(&mut self.mutator.dynamic_scope, false);
        let regime = std::mem::replace(&mut self.mutator.lazy_regime, false);
        let compiled = self.compile_permanent(|vm| vm.function(&params, &[crate::node::Node::F(&body)], &NameMap::default(), &crate::LocalSpecials::default()));
        self.mutator.lazy_regime = regime;
        self.mutator.dynamic_scope = scope;
        let (id, _) = compiled?;
        if self.reader_trampolines.len() <= index {
            self.reader_trampolines.resize(index + 1, None);
        }
        self.reader_trampolines[index] = Some(id);
        Ok(id)
    }

    /// After a nested engine run, whose program the suspended engine does not
    /// own: keep it, its registers as the run left them and lowered code intact, for the
    /// next nested run instead of reallocating, refilling and relowering.
    pub(super) fn end_nested_execution(&mut self) {
        // A run that ends its nesting at once gave its spare back itself
        // (`execute_args_once`): nothing is here.
        if self.mutator_rest.execution.registers.is_empty() && self.mutator_rest.execution.holds_nothing() {
            return;
        }
        let program = std::mem::take(&mut self.mutator_rest.execution);
        if !program.registers.is_empty() {
            self.mutator_rest.spare_programs.push(program);
        }
    }
    /// Every retained program: the current one and the nested spares.
    pub(super) fn programs(&self) -> impl Iterator<Item = &Program> {
        std::iter::once(&self.mutator_rest)
            .chain(self.owner_turns.all().map(|turn| &turn.rest))
            .chain(&self.owner_turns.spare)
            .flat_map(|rest| std::iter::once(&rest.execution).chain(&rest.spare_programs))
    }

    pub(super) fn programs_mut(&mut self) -> impl Iterator<Item = &mut Program> {
        std::iter::once(&mut self.mutator_rest)
            .chain(self.owner_turns.waiting.values_mut().map(|turn| &mut turn.rest))
            .chain(&mut self.owner_turns.spare)
            .flat_map(|rest| std::iter::once(&mut rest.execution).chain(&mut rest.spare_programs))
    }

    pub(crate) fn pending_eval_escape(&self) -> Option<(Value, Value)> {
        match self.mutator.propagated_escape.as_ref() {
            Some(Escape::Signal(condition, data)) => Some((*condition, *data)),
            Some(Escape::Error { condition, object, .. }) => self.cons_pair(*object).ok().map(|(_, data)| (*condition, data)),
            _ => None,
        }
    }
}

pub(super) fn execute(vm: &mut Vm, function: usize) -> Result<Value> {
    // REENTRY(execute_args, clean): a tail call
    execute_args(vm, function, &[])
}
pub(super) fn execute_args(vm: &mut Vm, function: usize, args: &[Value]) -> Result<Value> {
    execute_args_as(vm, function, args, false)
}
/// `execute_args` for a run its caller ends the nesting of at once
/// (`Vm::reader_call`, whose `end_nested_execution` follows): a spare it runs
/// on goes straight back to the spares. Any other run on a spare leaves it
/// the current program, as the next run of a nesting (a load's next form)
/// takes it, and a collection keeps its code.
pub(super) fn execute_args_once(vm: &mut Vm, function: usize, args: &[Value]) -> Result<Value> {
    execute_args_as(vm, function, args, true)
}
fn execute_args_as(vm: &mut Vm, function: usize, args: &[Value], once: bool) -> Result<Value> {
    execute_entry(vm, Entry::Call(function, args), once)
}
/// Resume PARKED on what woke its wait (`park.rs`): `Value::UNBOUND` when
/// it parked again (`MutatorRest::parked_engine`).
pub(crate) fn resume_parked(vm: &mut Vm, parked: Box<ParkedEngine>, woke: std::result::Result<Vec<i16>, i32>) -> Result<Value> {
    execute_entry(vm, Entry::Resume(parked, woke), false)
}
fn execute_entry(vm: &mut Vm, entry: Entry<'_>, once: bool) -> Result<Value> {
    // Native reentry (eval/load/macro expansion) shares the Lisp budget, but
    // receives another native stack segment before Rust can exhaust it: as
    // `stacker::maybe_grow`, with the room read once, the engine's native
    // floor taken from it. On a new segment the engine reads its own.
    match stacker::remaining_stack() {
        Some(room) if room >= 256 * 1024 => execute_args_on(vm, entry, eval_depth::native_stack_floor_from(room), once),
        _ => stacker::grow(2 * 1024 * 1024, || execute_args_on(vm, entry, eval_depth::native_stack_floor(), once)),
    }
}
/// `execute_args` on a native stack segment with room: an engine there
/// refuses to run below FLOOR (`Engine::native_floor`).
fn execute_args_on(vm: &mut Vm, entry: Entry<'_>, floor: usize, once: bool) -> Result<Value> {
    let saved = vm.mutator.eval_depth;
    vm.mutator.eval_depth = saved.saturating_add(1);
    let result = if vm.check_eval_depth().is_err() {
        let condition = vm.intern("excessive-lisp-nesting");
        let data = vm.list_value(&[Value::integer(vm.mutator.eval_depth as i64).expect("representable eval depth")]);
        vm.mutator.propagated_escape = Some(Escape::Signal(condition, data));
        vm.mutator.propagated_escape_hooked = false;
        vm.mutator.propagated_eval_depth = Some(vm.mutator.eval_depth);
        Err("Lisp nesting exceeds `max-lisp-eval-depth'".into())
    } else {
        // An entry runs: no world is captured (`world_quiescent`). A caught
        // panic's count is `Vm::catching`'s to put back, as `eval_depth` is.
        vm.mutator.entries += 1;
        let _lisp = crate::stall_sample::NativeGuard::enter(0);
        let result = vm.outside_quit_scope(|vm| execute_args_inner(vm, entry, floor, once));
        vm.mutator.entries -= 1;
        result
    };
    vm.mutator.eval_depth = saved;
    result
}
/// Obtain the register file and lowered code for this entry: the VM's
/// current program, or, in a run nested in one (whose registers are set
/// aside), a spare (true), which a single-entry run gives straight back
/// (`execute_args_once`).
/// A failed lowering returns the program to the VM for its next entry.
fn lower_entry_program(vm: &mut Vm, function: usize) -> Result<(Program, bool)> {
    let rest = &mut vm.mutator_rest;
    let (mut program, spare) = if rest.execution.registers.is_empty() && let Some(spare) = rest.spare_programs.pop() {
        // An idle program left here (a failed lowering's) goes, as one
        // taken over it did.
        if !rest.execution.holds_nothing() {
            rest.execution = Program::default();
        }
        (spare, true)
    } else {
        (std::mem::take(&mut rest.execution), false)
    };
    program.code.resize_with(vm.functions.len(), Code::none);
    if let Err(error) = lower_function(
        vm,
        &mut program.code,
        &mut program.entries,
        &mut program.inline_bodies,
        &mut program.free_entries,
        function,
    ) {
        vm.mutator.execution_fatal = true;
        vm.mutator_rest.execution = program;
        return Err(error);
    }
    Ok((program, spare))
}

/// What an engine run starts from: FUNCTION called on ARGS, or an engine
/// parked at a `Step::Park` resumed on what woke its wait (`park.rs`).
pub(super) enum Entry<'x> {
    Call(usize, &'x [Value]),
    Resume(Box<ParkedEngine>, std::result::Result<Vec<i16>, i32>),
}
/// What the driver marks at an engine's entry and gives back as it ends.
#[derive(Clone, Copy)]
struct Marks {
    dynamic: usize,
    handlers: usize,
    backtrace: usize,
    frames_base: usize,
    /// Whether its program is a spare, given straight back when ONCE.
    spare: bool,
    once: bool,
    rooted_write: bool,
}
/// An engine that left its driver at a `Step::Park` without unwinding
/// (`lend::park_engine`): its code and its registers' place are the
/// suspended record on top of `MutatorRest::suspended`, and its frames,
/// bindings and registers stay in its turn's mutator pair, which moves as a
/// whole (`Vm::take_turn`). The rest is here, all plain.
pub(crate) struct ParkedEngine {
    marks: Marks,
    pub(crate) wait: crate::quit::WaitRecord,
    inline_bodies: Vec<Option<InlineBody>>,
    free_entries: Vec<usize>,
    native_mark: Option<usize>,
    apply_mark: Option<usize>,
    depth_base: usize,
    free_levels: usize,
    dynamic: usize,
    controls_base: usize,
    budget: i64,
    propagate: bool,
}
// Out of line in every profile: the engine's driver, named in the dispatch
// lint (`dispatch_tests::DRIVER`), and called from both stack paths.
#[inline(never)]
fn execute_args_inner(vm: &mut Vm, entry: Entry<'_>, native_floor: usize, once: bool) -> Result<Value> {
    // SAFETY: an unconverted caller's entry: its file's census rows say what
    // it keeps across the run.
    let mut gc: crate::brand::Gc<'_, '_> = unsafe { crate::brand::Gc::unchecked() };
    vm.mutator.execution_fatal = false;
    let (mut engine, marks, mut next_frame, mut value) = match entry {
        Entry::Call(function, args) => {
            vm.require_live_function(function)?;
            if vm.functions[function].lazy.is_some() {
                // Nested macro calls get their own engines and must not consume this
                // execution's propagation request. The open builder holds collection.
                let propagate = std::mem::take(&mut vm.mutator.propagate_next);
                // REENTRY(force_lazy, held): an open compiler builder holds collection; ARGS are kept across it and copied to the registers after
                let forced = vm.force_lazy(function);
                vm.mutator.propagate_next = propagate;
                forced?;
            }
            if let Err(error) = vm.materialize_pending_function(function) {
                vm.mutator.execution_fatal = true;
                return Err(error);
            }
            let (mut program, spare) = lower_entry_program(vm, function)?;
            let width = vm.functions[function].regs;
            debug_assert!(args.len() <= width.max(1), "an entry passes at most its function's registers");
            let size = width.max(args.len()).checked_add(WINDOW).ok_or("register storage overflow")?.next_power_of_two();
            vm.mutator.stack.enter(std::mem::take(&mut program.registers), size, args, width.max(args.len()).min(program.dirty));
            let regs = vm.mutator.stack.as_mut_ptr();
            let stack_used = width.max(args.len()).max(program.dirty);
            let used_limit = file_limit(&vm.mutator.stack)
                .min((regs as usize).saturating_add(stack_used.saturating_mul(std::mem::size_of::<Value>())));
            let marks = Marks {
                dynamic: vm.mutator.dynamic.len(),
                handlers: vm.mutator.signal_handlers.len(),
                backtrace: vm.mutator.backtrace.frames.len(),
                frames_base: vm.mutator_rest.frames.len(),
                spare,
                once,
                // This engine holds collection until it suspends; a writer's rooted
                // watcher notification does not extend into it.
                rooted_write: std::mem::take(&mut vm.mutator.rooted_write),
            };
            let depth_base = vm.mutator.eval_depth;
            let vm_propagate = std::mem::take(&mut vm.mutator.propagate_next);
            let mut engine = Engine {
                stack_used,
                used_limit,
                spread_end: 0,
                call_flags: 0,
                depth_base,
                free_levels: 0,
                depth_offset: depth_base.wrapping_sub(marks.frames_base).wrapping_add(1),
                vm,
                code: program.code,
                frames_base: marks.frames_base,
                native_mark: None,
                apply_function: None,
                apply_mark: None,
                regs,
                function,
                dynamic: marks.dynamic,
                error: None,
                fatal_image_failure: false,
                escape: None,
                escape_hooked: false,
                failed_eval_depth: None,
                leaf_fault: None,
                native_floor,
                propagate: vm_propagate,
                controls: Vec::new(),
                controls_base: 0,
                budget: 10_000,
                entries: program.entries,
                inline_bodies: program.inline_bodies,
                free_entries: program.free_entries,
                symbol_entries: [SymbolEntry::default(); SYMBOL_ENTRIES],
                park: None,
                #[cfg(debug_assertions)]
                resume: None,
            };
            engine.vm.mutator.running_engines += 1;
            if engine.vm.stress_due() && engine.vm.may_collect(1) {
                orchestrate(Eng::lend(&mut engine, gc.by_ref()), (), entry_collect, done);
            }
            // A poll allocation asked for (`Vm::poll_requested`) outlives the engine
            // that asked: an entry collects if one is due, so forms run an engine
            // each (a loaded file's) collect between them, as GNU's eval_sub does,
            // and the first tick takes the rest (aftermath, a quit). With nothing
            // due it settles here, as a poll would, so engines that never tick do
            // not each look again; an engine that may not collect leaves the request
            // to one that may, as `leave_native` does.
            if engine.vm.poll_requested() && engine.vm.may_collect(1) {
                if engine.vm.collection_due() {
                    orchestrate(Eng::lend(&mut engine, gc.by_ref()), (), entry_collect, done);
                } else if !engine.vm.aftermath_pending() {
                    engine.vm.settle_poll();
                }
                engine.budget = 0;
            }
            // GNU's eval_sub and funcall run maybe_quit before the body: a quit
            // already due ends the entry before its first instruction.
            crate::gap_probe::safepoint(Some(engine.vm));
            let quit = if engine.vm.process_safepoint_pending() || engine.vm.quit_due() {
                engine.budget = 0;
                interrupt_quit(&mut engine)
            } else {
                None
            };
            let entry = engine.code[engine.function].entry();
            let next_frame = quit.is_none().then_some((regs, entry));
            (engine, marks, next_frame, quit.unwrap_or(Value::NIL))
        }
        Entry::Resume(parked, woke) => {
            let parked = *parked;
            let mut engine = Engine {
                stack_used: 0,
                used_limit: 0,
                spread_end: 0,
                call_flags: 0,
                depth_base: parked.depth_base,
                free_levels: parked.free_levels,
                depth_offset: parked.depth_base.wrapping_sub(parked.free_levels)
                    .wrapping_sub(parked.marks.frames_base).wrapping_add(1),
                vm,
                code: Vec::new(),
                frames_base: parked.marks.frames_base,
                native_mark: parked.native_mark,
                apply_function: None,
                apply_mark: parked.apply_mark,
                regs: std::ptr::null_mut(),
                function: K_FUNCTION,
                dynamic: parked.dynamic,
                error: None,
                fatal_image_failure: false,
                escape: None,
                escape_hooked: false,
                failed_eval_depth: None,
                leaf_fault: None,
                native_floor,
                propagate: parked.propagate,
                controls: Vec::new(),
                controls_base: parked.controls_base,
                budget: parked.budget,
                entries: Vec::new(),
                inline_bodies: parked.inline_bodies,
                free_entries: parked.free_entries,
                symbol_entries: [SymbolEntry::default(); SYMBOL_ENTRIES],
                park: None,
                #[cfg(debug_assertions)]
                resume: None,
            };
            lend::restore_parked(&mut engine);
            let rooted_write = std::mem::take(&mut engine.vm.mutator.rooted_write);
            engine.vm.mutator.running_engines += 1;
            // Its continuation runs on what woke it, as after a wait in place
            // (`block_parked`).
            let woke = crate::park::woke_value(engine.vm, woke);
            engine.set_reg(K_RES, woke);
            let next_frame = Some((engine.regs, Pc::k_resume(&engine).get()));
            (engine, Marks { rooted_write, ..parked.marks }, next_frame, Value::NIL)
        }
    };
    // Unoptimized Rust does not perform sibling-call elimination. Drive the
    // exact same handlers one at a time in dev builds, keeping debug safe.
    loop {
        while let Some((regs, pc)) = next_frame.take() {
            // SAFETY: at entry, REGS is the new engine's first frame and PC
            // its function's first instruction; at a resume, REGS is the
            // parked continuation activation and PC its `K_CODE[1]`; in debug
            // builds `engine.resume` holds the frame and instruction a handler
            // left (`next`); after an escape, routing returned the landing
            // frame and instruction.
            value = unsafe { ((*pc).handler)(Eng::lend(&mut engine, gc.by_ref()), regs, pc) };
            #[cfg(debug_assertions)]
            { next_frame = engine.resume.take(); }
        }
        // A park leaves with nothing unwound: its turn waits (`park.rs`).
        if engine.park.is_some() { break; }
        if engine.fatal_image_failure || (engine.error.is_none() && engine.escape.is_none()) { break; }
        // Routing holds aftermath once it starts unwinding (`route_escape'
        // takes the hold, this gives it back).
        let routed = orchestrate(Eng::lend(&mut engine, gc.by_ref()), (), route_escape, routed);
        engine.vm.mutator.unwinding -= 1;
        let Some(landing) = routed else { break };
        // A landing resumes as any instruction does: a handler's first tick
        // polls (`land` zeroed the budget), and a cleanup runs as it is.
        next_frame = Some(landing);
    }
    if let Some(wait) = engine.park.take() {
        debug_assert!(engine.error.is_none() && engine.escape.is_none(), "a park leaves with no escape");
        let parked = ParkedEngine {
            marks,
            wait,
            inline_bodies: std::mem::take(&mut engine.inline_bodies),
            free_entries: std::mem::take(&mut engine.free_entries),
            native_mark: engine.native_mark,
            apply_mark: engine.apply_mark,
            depth_base: engine.depth_base,
            free_levels: engine.free_levels,
            dynamic: engine.dynamic,
            controls_base: engine.controls_base,
            budget: engine.budget,
            propagate: engine.propagate,
        };
        lend::park_engine(&mut engine);
        engine.vm.mutator.rooted_write = marks.rooted_write;
        engine.vm.mutator.running_engines -= 1;
        engine.vm.mutator_rest.parked_engine = Some(Box::new(parked));
        return Ok(Value::UNBOUND);
    }
    // A normal return has already unbound through return_unbind. With a
    // variable trapped, the restores' watchers may collect: VALUE is rooted.
    let n = engine.vm.mutator.dynamic.len() - marks.dynamic;
    if n > 0 && !engine.vm.trapped.is_empty() {
        let frame = engine.vm.root_frame(&[value]);
        orchestrate(Eng::lend(&mut engine, gc.by_ref()), n, unwind_lent, done);
        [value] = engine.vm.release_frame(frame);
    } else {
        // REENTRY(unwind, clean): taken only with nothing to pop or no watchers at all, so it runs no Lisp; the other branch roots VALUE
        engine.vm.unwind(n);
    }
    engine.vm.mutator.signal_handlers.truncate(marks.handlers);
    engine.vm.trace_leave(marks.backtrace);
    // A fatal image failure ends the engine with frames left; they point
    // into the file it gives back.
    debug_assert!(engine.fatal_image_failure || engine.frame_count() == 0, "an engine ends with its frames popped");
    debug_assert!(engine.fatal_image_failure || engine.free_levels == 0, "an engine ends with its eval levels counted again");
    engine.vm.drop_frames(marks.frames_base);
    put_back_program(&mut engine, marks.spare && marks.once);
    engine.vm.mutator.execution_fatal = engine.fatal_image_failure;
    engine.vm.mutator.rooted_write = marks.rooted_write;
    // Aftermath it left pending is polled for soon by the engine it returns to.
    if engine.vm.aftermath_pending() { engine.vm.request_poll(); }
    engine.vm.mutator.running_engines -= 1;
    match engine.error {
        Some(error) => Err(error),
        None => Ok(value),
    }
}
/// The program a finished engine ran, its file given back with how far its
/// run wrote (`Program::dirty`, cleared by the next collection): back among
/// the spares when it ends its nesting at once (`give_back`,
/// `execute_args_once`), else the VM's current program.
fn put_back_program(engine: &mut Engine<'_>, give_back: bool) {
    // Every write raises `stack_used` (frames, continuation layouts, apply's
    // spreads): the file goes back with that extent (`Registers::leave`).
    let (registers, dirty) = engine.vm.mutator.stack.leave(engine.stack_used);
    let program = Program {
        code: std::mem::take(&mut engine.code),
        entries: std::mem::take(&mut engine.entries),
        inline_bodies: std::mem::take(&mut engine.inline_bodies),
        free_entries: std::mem::take(&mut engine.free_entries),
        registers,
        dirty,
    };
    if give_back {
        engine.vm.mutator_rest.spare_programs.push(program);
    } else {
        engine.vm.mutator_rest.execution = program;
    }
}
/// A collection at an engine's entry: a stress one, or one allocation asked
/// for and found due.
#[inline(never)]
fn entry_collect<'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, (): ()) {
    lend::collect(&mut m, gc.by_ref(), false);
}
/// The driver's continuation of a lend that leaves nothing to do.
fn done(_: Eng<'_, '_>, (): ()) {}
/// The engine's exit unwinding, its unlet watchers free to collect.
#[inline(never)]
fn unwind_lent<'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, n: usize) {
    // REENTRY(unwind, suspended): `lend::unwind', which takes the permission
    lend::unwind(&mut m, gc.by_ref(), n);
}
fn lower_function(
    vm: &mut Vm,
    code: &mut Vec<Code>,
    entries: &mut Vec<EntryCache>,
    inline_bodies: &mut Vec<Option<InlineBody>>,
    free_entries: &mut Vec<usize>,
    id: usize,
) -> Result<()> {
    // A variable watcher can compile functions while this engine is
    // suspended at a write, with no resize after it.
    if id >= code.len() { code.resize_with(vm.functions.len().max(id + 1), Code::none); }
    if code[id].is_none() {
        vm.materialize_pending_function(id)?;
        let ops = &vm.functions[id].code;
        // One more for the terminator: building the code moves nothing.
        let mut body = Vec::with_capacity(ops.len() + 1);
        body.extend(ops.iter().map(|&op| {
                // Validation installs the typed handlers and wraps a `&rest`
                // reader (`code::validate`).
                let mut inst = lower(vm, op);
                let entry = EntryCache {
                    world_version: 0,
                    target: Value::UNBOUND,
                    simple_arity: usize::MAX,
                    cached: EntryTarget::None,
                };
                if let Some(site) = free_entries.pop() {
                    entries[site] = entry;
                    inline_bodies[site] = None;
                    inst.site = site;
                } else {
                    inst.site = entries.len();
                    entries.push(entry);
                    inline_bodies.push(None);
                }
                inst
            }));
        code[id] = code::validate(&vm.functions[id], body)
            .map_err(|refusal| format!("invalid lowered code in function {id}: {refusal}"))?;
    }
    Ok(())
}
#[inline(always)]
/// # Safety
/// R is the running engine's current frame (`Engine::regs`) and PC an
/// instruction of the function running in it: the registers and constants
/// its operands name lie in that frame and code, as lowering checked.
unsafe fn next(e: Eng<'_, '_>, r: *mut Value, pc: *const Inst) -> Value {
    // A tail call, or in a debug build a return to the driver's trampoline
    // (`Engine::resume`), since there the frames would pile up.
    #[cfg(debug_assertions)]
    {
        let mut e = e;
        e.resume = Some((r, pc));
        Value::UNBOUND
    }
    #[cfg(not(debug_assertions))]
    // SAFETY: R and PC as the function's contract (`# Safety`).
    unsafe {
        // No per-instruction stack probe: it tripled straight-line dispatch
        // cost. Native stack grows per Lisp activation (T2 callbacks, cold
        // non-tail handlers), so `depth_room` checks remaining bytes there.
        ((*pc).handler)(e, r, pc)
    }
}
#[cold]
#[inline(never)]
fn native_stack_failure(e: &mut Engine<'_>, message: &str) -> Value {
    let value = e.vm.make_lisp_string(message.as_bytes().to_vec(), true);
    e.error = Some(message.to_owned());
    raise(e, "error", &[value])
}
#[cold]
#[inline(always)]
/// The symbol a call of SLOT names: nil and t themselves for the interned
/// slots of those names, else the slot's own symbol (an uninterned one too).
fn called_symbol(e: &Engine<'_>, slot: usize) -> Value {
    match e.vm.names.get(e.vm.symbol_names[slot].as_str()) {
        Some(&interned) if interned == slot && e.vm.symbol_names[slot] == "nil" => Value::NIL,
        Some(&interned) if interned == slot && e.vm.symbol_names[slot] == "t" => Value::TRUE,
        _ => Value::reference(slot + 1, 7),
    }
}
/// Whether SLOT names a macro not being expanded, a cached call's refusal:
/// out of line, as `expanding.contains` takes its key by address.
#[cold]
#[inline(never)]
fn macro_changed(vm: &Vm, slot: usize) -> bool {
    vm.is_macro(slot) && !vm.mutator.expanding.contains(&slot)
}
/// Signal CONDITION with the called symbol of SLOT as its data: out of line,
/// so no handler's frame holds the data's array, whose address would keep
/// the handler's dispatch from being a tail call.
#[cold]
#[inline(never)]
fn raise_called(e: &mut Engine<'_>, condition: &str, slot: usize) -> Value {
    let symbol = called_symbol(e, slot);
    raise(e, condition, &[symbol])
}
fn raise(e: &mut Engine<'_>, condition: &str, values: &[Value]) -> Value {
    let slot = e.vm.slot(condition);
    let data = e.vm.list_value(values);
    e.escape = Some(Escape::Signal(Value::reference(slot + 1, 7), data));
    Value::UNBOUND
}
#[cold]
#[inline(always)]
fn wrong_type(e: &mut Engine<'_>, predicate: &str, value: Value) -> Value {
    data::type_error(e, predicate, value)
}
/// GNU bytecode.c:538-541: a compiled function called with the wrong count
/// signals `(wrong-number-of-arguments (MANDATORY . NONREST) COUNT)`; NONREST
/// counts required and optional parameters even when there is a &rest.
/// Allocates only after every argument is read.
#[cold]
#[inline(never)]
fn closure_arity_error(e: &mut Engine<'_>, function: usize, argc: usize) -> Value {
    let f = &e.vm.functions[function];
    let min = Value::integer(f.required as i64).unwrap();
    let max = Value::integer(f.arity as i64).unwrap();
    let arity = e.vm.alloc_cons(min, max);
    raise(e, "wrong-number-of-arguments", &[arity, Value::integer(argc as i64).unwrap()])
}
/// GNU eval.c funcall_general: a function cell that resolves to nothing is
/// `void-function'; any other non-function object (a string, a number, a
/// vector, a cons that is not a lambda list) is `invalid-function'.
#[cold]
fn uncallable_condition(_e: &mut Engine<'_>, target: Value) -> &'static str {
    if target == Value::UNBOUND || target == Value::NIL || target == Value::TRUE {
        return "void-function";
    }
    "invalid-function"
}
#[cold]
fn fail(e: &mut Engine<'_>, message: &str) -> Value {
    e.error = Some(message.into());
    std::hint::black_box(Value::UNBOUND)
}
#[cold]
#[inline(never)]
fn poll_resume(mut e: Eng<'_, '_>, pc: Pc<'_>) -> Value {
    e.budget = 10_000;
    #[cfg(test)]
    POLLS.with(|polls| polls.set(polls.get() + 1));
    #[cfg(test)]
    POLL_LOW.with(|low| low.set(low.get().min(eval_depth::stack_pointer())));
    // R193: the dispatch below must be a sibling call or every poll keeps a
    // frame: gdb on the gate-built (non-LTO) romacs-gnu-ert adapter showed
    // 74,600 poll_resume frames and SIGABRT under `(while t)` when the
    // collection's Vec lived in this frame. Collection is therefore out of
    // line (`polled`, its every local plain), and the engine's native floor
    // still refuses recoverably should a build keep the frame anyway.
    if eval_depth::stack_pointer() < e.native_floor {
        return native_stack_failure(&mut e, "native stack exhausted during Lisp evaluation");
    }
    // Before the debugger and collection: an inspection changes nothing and
    // answers from any engine, nested or not.
    if crate::host::inspect_pending() { e.vm.inspect_capture(); }
    if e.vm.profiler.debug_call {
        return debug_on_call(e, pc);
    }
    // Due but held (a nested engine): the request stays for the engine
    // that may collect.
    let collect = if e.vm.collection_due() { e.vm.may_collect(1) } else {
        e.vm.settle_poll();
        false
    };
    orchestrate(e, (pc, collect), polled, continue_at)
}
/// `poll_resume`'s collection, a collection's aftermath and
/// the quit test, then the instruction it resumes.
#[inline(never)]
fn polled<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, (pc, collect): (Pc<'x>, bool)) -> Continue<'x> {
    // A step that polls next; and a native return that forgot is not lost.
    if !drain_writes(&mut m, gc.by_ref()) {
        return Continue::Stop;
    }
    if collect {
        lend::collect(&mut m, gc.by_ref(), false);
    }
    // GNU's garbage_collect ends with its finalizers and `post-gc-hook':
    // here, whatever collection left them, where the gate allows. The cheap
    // test first: most polls find neither, and a handler landing is one.
    let runner = m.leaf((), |e, ()| {
        if !e.vm.aftermath_flagged() { return None; }
        let runner = e.safe_runner();
        plain_runner(e.vm, runner)
    });
    if let Some(runner) = runner && !aftermath(&mut m, gc.by_ref(), runner) {
        return Continue::Stop;
    }
    let word = m.leaf((), |e, ()| e.vm.mutator.quit.poll_word());
    if m.leaf(word, poll_quit) { return Continue::Stop; }
    Continue::At(pc)
}

#[inline]
fn poll_quit(e: &mut Engine<'_>, word: u32) -> bool {
    // GNU's maybe_quit: a host's C-g (quit.rs), a debug event, or an
    // isolate's interrupt (SIGUSR1, `isolate.rs`) is `quit` at this
    // safepoint unless `inhibit-quit' is bound.
    crate::gap_probe::safepoint(Some(e.vm));
    if word & crate::quit::TURN_EXIT != 0 && !e.in_cleanup() && !e.vm.aftermath_held() {
        if word & crate::quit::TURN_CLOSED != 0 { e.vm.note_owner_terminal_closed(); }
        e.vm.mutator.quit_unwinding = true;
        raise(e, "quit", &[]);
        return true;
    }
    (e.vm.process_safepoint_pending() || e.vm.quit_poll_with(word)) && interrupt_quit(e).is_some()
}
/// GNU maybe_quit at a safepoint: an isolate's pending interrupt as a
/// `quit` signal, else the host's C-g or `quit-flag' (`Vm::maybe_quit').
/// Either is held while `inhibit-quit' is non-nil, for a later safepoint.
#[cold]
#[inline(never)]
fn interrupt_quit(e: &mut Engine<'_>) -> Option<Value> {
    if e.vm.process_interrupt_pending() && e.vm.isolate_quit_taken() {
        // A signal, not an engine failure: `condition-case' catches it.
        e.vm.mutator.quit_unwinding = true;
        return Some(raise(e, "quit", &[]));
    }
    let escape = e.vm.maybe_quit()?;
    e.escape = Some(escape);
    Some(Value::UNBOUND)
}
// Like GNU bytecode.c:638-646, a plain, bound symbol takes the slot read,
// and a global object or Boolean built-in its storage
// (`Forwarded::read_now`) or a stream cell its current stream's: GNU's
// `SYMBOL_FORWARDED` read, `do_symval_forwarding`, is as direct. An
// integer built-in (a fallible fixnum conversion), a per-buffer one (the
// buffer to resolve), a localized or tracked one, an alias and a lazily
// made initial value go cold, by the one cold call a dispatch keeps a jump
// with. Inspect the live set-only redirect on every entry: localization need
// not publish a function-world epoch, and can happen inside a cached callee.
// No Value or slot pointer is retained across a safepoint or allocation.
#[inline]
fn global_now(vm: &Vm, slot: usize) -> Value {
    match vm.variable_redirects.get(slot) {
        Some(Some(VariableRedirect::PlainWritable)) => vm.var(slot),
        Some(Some(VariableRedirect::Plain))
            if slot != vm.known_captured(crate::known::Known::EnableMultibyteCharacters)
                && !vm.lazy_automatic_slot(slot) => vm.var(slot),
        Some(Some(VariableRedirect::Forwarded(crate::forwarded::Fwd::Stream(cell)))) => {
            vm.streams().cell(vm.stream(), *cell)
        }
        Some(Some(VariableRedirect::Forwarded(fwd))) => vm.forwarded.read_now(*fwd),
        _ => Value::UNBOUND,
    }
}
/// Whether `Op::Return` must take `ret_slow` (dynamic bindings, control
/// regions, profiler hooks, or a non-derived / exit-flagged caller mark).
#[inline]
fn ret_needs_slow(en: &Engine<'_>) -> bool {
    if en.vm.mutator.dynamic.len() != en.dynamic
        || en.controls.len() != en.controls_base
        || en.vm.profiler.active
    {
        return true;
    }
    let frames = &en.vm.mutator_rest.frames;
    let len = frames.len();
    len > en.frames_base && (frames[len - 1].mark as i32) < DERIVED as i32
}
/// Restore FRAME's engine state, store VALUE in its destination register, and
/// return its continuation PC.
#[inline]
fn restore_caller_frame(en: &mut Engine<'_>, frame: &Frame, value: Value) -> *const Inst {
    let regs = frame.regs as *mut Value;
    en.function = frame.function as usize;
    en.dynamic = frame.dynamic as usize;
    en.controls_base = frame.controls_base as usize;
    en.regs = regs;
    en.set_reg(frame.dest as usize, value);
    frame.pc as *const Inst
}
/// Pop a derived caller frame for `t_return` (null when returning out of the
/// engine's top activation).
#[inline]
fn pop_fast_frame(en: &mut Engine<'_>, value: Value) -> *const Inst {
    let frames = &mut en.vm.mutator_rest.frames;
    if frames.len() <= en.frames_base { return std::ptr::null(); }
    let Some(frame) = frames.pop() else { return std::ptr::null(); };
    restore_caller_frame(en, &frame, value)
}
/// Pop a caller frame on `ret_slow`, leaving its native activation and
/// storing VALUE into the caller's destination register.
#[inline(never)]
fn pop_slow_frame(en: &mut Engine<'_>, value: Value) -> *const Inst {
    let Some(frame) = en.pop_frame() else { return std::ptr::null(); };
    leave_return(en, frame.mark as usize);
    restore_caller_frame(en, &frame, value)
}
#[cold]
#[inline(never)]
fn ret_slow(mut e: Eng<'_, '_>, pc: Pc<'_>) -> Value {
    let en: &mut Engine<'_> = &mut e;
    if en.vm.mutator.dynamic.len() != en.dynamic {
        let n = en.vm.mutator.dynamic.len() - en.dynamic;
        match return_unbind_now(en, n) {
            Some(true) => return Value::UNBOUND,
            Some(false) => return continue_at(e, Continue::Return(pc)),
            None => return orchestrate(e, (pc, n), return_lent, continue_at),
        }
    }
    if en.controls.len() != en.controls_base {
        return fail(en, "invalid image return through control region");
    }
    // The return's one hook test, in place of `trace_leave`'s.
    if en.vm.profiler.active
        && let Some(frame) = en.top_frame()
        && frame.mark as usize != NO_MARK
    {
        let mark = frame.mark as usize;
        if mark >= DERIVED as usize {
            // A derived call: its own flag, and no native activation to leave.
            if mark & EXIT_FLAG as usize != 0 {
                return debug_on_exit(e, pc, mark);
            }
            en.vm.profile_boundary();
        } else {
            if en.vm.profiler.exit_flags && en.vm.mutator.backtrace.exit_flagged_from(mark) {
                return debug_on_exit(e, pc, mark);
            }
            en.vm.hooked_leave(mark);
        }
    }
    let value = en.reg(pc.a());
    audited::return_popped(e, value)
}
/// `unbind_now` for a return, its signal made the pending escape: whether
/// one signalled, or None for a lend. Out of line, and a register's worth:
/// the escape returned through the frame kept `return_unbind`'s `ret` a call.
#[inline(never)]
fn return_unbind_now(e: &mut Engine<'_>, n: usize) -> Option<bool> {
    unbind_now(e, n).map(|signal| signal.map(|signal| e.escape = Some(signal)).is_some())
}
/// A return's unbinding with unlet watchers, which may collect; the return
/// value is read from its register after.
#[inline(never)]
fn return_lent<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, (pc, n): (Pc<'x>, usize)) -> Continue<'x> {
    if unbind_lent(&mut m, gc.by_ref(), n) { Continue::Stop } else { Continue::Return(pc) }
}
/// Whether SLOT's function-cell version still matches VERSION (`t_direct_kernel`).
#[inline(always)]
fn slot_version_matches(vm: &Vm, slot: usize, version: u64) -> bool {
    vm.slots.get(slot).is_some_and(|s| s.version == version)
}
/// Check the prospective activation, independently of register storage.
/// The common case (limit >= 100, depth and native stack within bounds) is
/// two compares; everything else, including GNU's clamp, takes the cold path.
#[inline(always)]
fn depth_room(e: &mut Engine<'_>) -> bool {
    let attempted = e.vm.mutator_rest.frames.len().wrapping_add(e.depth_offset);
    if attempted as u64 <= e.vm.forwarded.eval_limit_fast && eval_depth::stack_pointer() >= e.native_floor {
        return true;
    }
    depth_room_cold(e, attempted)
}
#[cold]
#[inline(never)]
fn depth_room_cold(e: &mut Engine<'_>, attempted: usize) -> bool {
    // R193: refuse on remaining native BYTES, independently of the Lisp
    // counter, while there is still room to build and unwind a Lisp error.
    if eval_depth::stack_pointer() < e.native_floor {
        native_stack_failure(e, "native stack exhausted during Lisp evaluation");
        return false;
    }
    let saved = e.vm.mutator.eval_depth;
    e.vm.mutator.eval_depth = attempted;
    let fits = e.vm.check_eval_depth().is_ok();
    e.vm.mutator.eval_depth = saved;
    if !fits {
        e.failed_eval_depth = Some(attempted);
        raise(e, "excessive-lisp-nesting", &[Value::integer(attempted as i64).expect("depth")]);
    }
    fits
}
/// Slots kept free above every window: a callee's arguments, a spread or a
/// continuation's layout is written in the file before anything covers it,
/// and a 256-register view of a window never leaves it.
pub(crate) const WINDOW: usize = 256;
/// The address `WINDOW` slots before FILE's end: the furthest a window may end.
fn file_limit(file: &[Value]) -> usize {
    (file.as_ptr() as usize + std::mem::size_of_val(file)).saturating_sub(WINDOW * std::mem::size_of::<Value>())
}
/// Make room for a window ending END slots past R, the running engine's
/// current frame, and `WINDOW` more: grow the file on a cold boundary,
/// rebasing every activation pointer. Returns R, rebased if the file moved.
fn frame_room(e: &mut Engine<'_>, r: *mut Value, end: usize) -> Option<*mut Value> {
    let slot = std::mem::size_of::<Value>();
    // A window's width fits in 32 bits, so this cannot wrap.
    if (r as usize).wrapping_add(end * slot) <= file_limit(&e.vm.mutator.stack) {
        Some(r)
    } else {
        let at = (r as usize).wrapping_sub(e.vm.mutator.stack.as_ptr() as usize) / slot;
        grow_registers(e, r, at.checked_add(end)?.checked_add(WINDOW)?)
    }
}
// Keep metadata allocation and cleanup out of threaded callers so optimized
// non-LTO builds can tail-dispatch after the operation completes.
#[inline(never)]
fn leave_native(e: &mut Engine<'_>) {
    if let Some(mark) = e.native_mark.take() { e.vm.trace_leave(mark); }
    // A native target of `apply` has read its spread.
    e.spread_end = 0;
    e.call_flags &= !(CF_NATIVE | CF_SPREAD);
    // Native code allocated another step, or a poll was asked for: poll, and
    // collect if due, at the next tick. The request stays until a poll
    // settles it; an engine that may not collect (nested, or held) leaves it
    // to the one it returns to, polling at its own pace meanwhile.
    if e.vm.poll_requested() && e.vm.may_collect(1) { e.budget = 0; }
}
#[inline(never)]
fn leave_call(e: &mut Engine<'_>, mark: usize) {
    if mark < DERIVED as usize {
        e.vm.trace_leave(mark);
    } else if mark != NO_MARK && (e.vm.profiler.active || mark & EXIT_FLAG as usize != 0) {
        leave_derived(e, mark);
    }
}
/// A derived call's leave with a hook armed: the profilers sample, and its
/// debug-on-exit flag drops with it.
#[cold]
#[inline(never)]
fn leave_derived(e: &mut Engine<'_>, mark: usize) {
    if e.vm.profiler.active { e.vm.profile_boundary(); }
    if mark & EXIT_FLAG as usize != 0 {
        e.vm.mutator_rest.flagged_frames -= 1;
        e.vm.debug_hooks_changed();
    }
}
/// A normal return's leave: `ret' has run the hooks.
#[inline(never)]
fn leave_return(e: &mut Engine<'_>, mark: usize) {
    if mark < DERIVED as usize {
        e.vm.mutator.backtrace.leave(mark);
    } else if mark & EXIT_FLAG as usize != 0 {
        // A flagged derived call returning with the hooks off (another
        // owner's turn reset them): its flag leaves with it.
        leave_derived(e, mark);
    }
}
/// A call's backtrace entry, the common case: its arguments in the caller's
/// registers, no hook armed, room in the activations. It makes no call, so
/// it saves no registers; any other case jumps to `trace_call_slow`.
#[inline(never)]
fn trace_call<const LISP: bool>(e: &mut Engine<'_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) -> usize {
    // The callee the entry names: the symbol of a named call, the value
    // a `funcall` was given, else TARGET.
    let function = if pc.is_k(0) {
        e.reg(K_F)
    } else {
        match pc.call_kind() {
            CallKind::Direct | CallKind::Sealed => Value::reference(pc.b() + 1, 7),
            CallKind::Call | CallKind::Map => e.reg(pc.b()),
            CallKind::None => target,
        }
    };
    if e.apply_function.is_some() || e.vm.profiler.active || !e.vm.mutator.backtrace.has_room() {
        let base = e.frame_base() + start;
        return trace_call_slow::<LISP>(e, function, base, argc);
    }
    let offset = e.frame_base() + start;
    let arguments = backtrace::Arguments::Registers { stack: e.vm.mutator.stack.depth(), offset, count: argc };
    e.vm.mutator.backtrace.enter_within(function, arguments, e.vm.mutator.dynamic.len())
}
/// `trace_call`'s other cases: a spread's callee, a hook armed, or no room
/// in the activations. Arguments sit at `OFFSET..OFFSET+ARGC` in the running file.
#[inline(never)]
fn trace_call_slow<const LISP: bool>(e: &mut Engine<'_>, function: Value, offset: usize, argc: usize) -> usize {
    // The spreader carries the final original function through nested
    // apply calls. Reading the outer call's first argument loses aliases
    // and can mislabel a real failing callee as apply itself.
    let spread = e.apply_function.take();
    e.call_flags &= !CF_APPLY_FN;
    let function = spread.unwrap_or(function);
    // GNU records a pointer to the caller's pushed arguments; so does this,
    // as an offset into the register stack. `apply`'s spread is the
    // exception: the callee's frame overwrites it, so those are copied.
    let arguments = if spread.is_some() {
        let m = &mut e.vm.mutator;
        m.backtrace.copied(&m.stack[offset..offset + argc])
    } else {
        backtrace::Arguments::Registers { stack: e.vm.mutator.stack.depth(), offset, count: argc }
    };
    // One test for every call boundary hook; the hooked path is cold.
    if e.vm.profiler.active {
        return hooked_call::<LISP>(e, function, arguments);
    }
    e.vm.mutator.backtrace.enter(function, arguments, e.vm.mutator.dynamic.len())
}
/// A call's backtrace entry while a hook is armed: the profilers sample the
/// stack it is entered from, and a Lisp call may stop for
/// `debug-on-next-call'.
#[cold]
#[inline(never)]
fn hooked_call<const LISP: bool>(e: &mut Engine<'_>, function: Value, args: backtrace::Arguments) -> usize {
    e.vm.profile_boundary();
    let mark = e.vm.mutator.backtrace.enter(function, args, e.vm.mutator.dynamic.len());
    if LISP { arm_debug_on_call(e, mark); }
    mark
}
/// GNU do_debug_on_call for the Lisp call MARK enters, when
/// `debug-on-next-call' is set: clear it, flag the call debug-on-exit, and
/// stop at the call's first poll, its frame in place (`debug_on_call').
/// Primitives are no stops (DIVERGENCES DBG-NEXT-CALL); the variable stays
/// set through them.
#[cold]
#[inline(never)]
fn arm_debug_on_call(e: &mut Engine<'_>, mark: usize) {
    if !e.vm.profiler.next_call || e.vm.profiler.held != 0 { return; }
    e.vm.forwarded.clear_debug_on_next_call();
    let token = e.vm.mutator.backtrace.frames[mark].token;
    e.vm.mutator.backtrace.set_debug_on_exit(token, true);
    e.vm.debug_hooks_changed();
    e.vm.profiler.debug_call = true;
    e.budget = 0;
}
/// GNU call_debugger's form: `debugger' on ARGS under its bindings. Run as
/// the engine's own code, it adds no frame under the debugger's.
fn debugger_form(vm: &Vm, args: &[Value]) -> Form {
    let sym = |name: &str| Form::Sym(name.into());
    let bind = |name: &str, value: &str| Form::List(vec![sym(name), sym(value)]);
    let mut call = vec![sym("funcall"), sym("debugger")];
    call.extend(args.iter().map(|&arg| quoted(vm, arg)));
    let bindings = Form::List(vec![bind("debugger-may-continue", "t"), bind("inhibit-redisplay", "nil"),
                                   bind("inhibit-debugger", "t"), bind("inhibit-changing-match-data", "nil")]);
    let note = Form::List(vec![sym("setq"), sym("debug-on-next-call"), sym("nil"),
                               sym("internal-when-entered-debugger"), sym("num-nonmacro-input-events")]);
    Form::List(vec![sym("progn"), note, Form::List(vec![sym("let"), bindings, Form::List(call)])])
}
/// `nested_then', with two hundred levels borrowed. The reserve is taken at
/// the engine's depth, which `eval_depth' learns only at a nested boundary.
fn nested_with_room<'a, 'b, B: Plain>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, call: Nested<'_>, b: B,
    then: impl FnOnce(&mut Engine<'a>, B, Value) + Copy + 'static) -> bool {
    let token = m.leaf((), |e, ()| {
        let saved_depth = e.swap_eval_depth();
        let token = e.vm.max_ensure_room(200);
        e.vm.mutator.eval_depth = saved_depth;
        token
    });
    let out = nested_then(m, gc, call, b, then);
    m.leaf(token, |e, token| if let Some(old) = token { e.vm.restore_stack_limits(old) });
    out
}
/// Run the debugger's FORM (`debugger_form`) with this activation
/// suspended, borrowing two hundred levels; its value goes to the
/// destination register of the instruction at DEST, when given. False with
/// its escape pending.
fn debugger_lent<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, form: &Form, dest: Option<Pc<'_>>) -> bool {
    nested_with_room(m, gc, Nested::Form(form), dest.map(|pc| pc.a()), |e, dest, value| {
        if let Some(dest) = dest { e.set_reg(dest, value); }
    })
}
/// `debug-on-next-call`'s stop, at the first poll of the call it armed.
#[cold]
#[inline(never)]
fn debug_on_call(mut e: Eng<'_, '_>, pc: Pc<'_>) -> Value {
    let form = entry_form(&mut e);
    orchestrate(e, (pc, form), debugged_call, continue_at)
}
/// An entry stop's work before its lend: `debug-on-next-call` disarmed,
/// and the debugger's form, `(lambda)`. Out of line, with every address it
/// takes, so the stop's frame takes none and its continuation is a jump: a
/// stop can repeat in a loop.
#[inline(never)]
#[expect(clippy::unnecessary_box_returns, reason = "a Form returned by value would come back through the stop's frame, whose continuation must stay a jump")]
fn entry_form(e: &mut Engine<'_>) -> Box<Form> {
    e.vm.profiler.debug_call = false;
    let code = e.vm.intern("lambda");
    Box::new(debugger_form(e.vm, &[code]))
}
/// An exit stop's work before its lend, as `entry_form`: the activation's
/// exit flags from MARK dropped, and the debugger's form, `(exit VALUE)`.
#[inline(never)]
#[expect(clippy::unnecessary_box_returns, reason = "a Form returned by value would come back through the stop's frame, whose continuation must stay a jump")]
fn exit_form(e: &mut Engine<'_>, mark: usize, value: Value) -> Box<Form> {
    if mark >= DERIVED as usize {
        // The returning frame is the innermost.
        if e.vm.mutator_rest.frames.last_mut().is_some_and(|frame| frame.set_exit_flag(false)) {
            e.vm.mutator_rest.flagged_frames -= 1;
        }
    } else {
        e.vm.mutator.backtrace.drop_exit_flags_from(mark);
    }
    e.vm.debug_hooks_changed();
    let exit = e.vm.intern("exit");
    Box::new(debugger_form(e.vm, &[exit, value]))
}
#[inline(never)]
fn debugged_call<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, (pc, form): (Pc<'x>, Box<Form>)) -> Continue<'x> {
    if debugger_lent(&mut m, gc.by_ref(), &form, None) { Continue::Poll(pc) } else { Continue::Stop }
}
/// GNU funcall's debug-on-exit: the debugger gets `(exit VALUE)` as a
/// flagged activation returns normally, and its value is returned instead.
#[cold]
#[inline(never)]
fn debug_on_exit(mut e: Eng<'_, '_>, pc: Pc<'_>, mark: usize) -> Value {
    let value = e.reg(pc.a());
    let form = exit_form(&mut e, mark, value);
    orchestrate(e, (pc, form), debugged_exit, continue_at)
}
#[inline(never)]
fn debugged_exit<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, (pc, form): (Pc<'x>, Box<Form>)) -> Continue<'x> {
    if debugger_lent(&mut m, gc.by_ref(), &form, Some(pc)) { Continue::Return(pc) } else { Continue::Stop }
}
/// The backtrace mark of a native entry of TARGET: the native activation's,
/// or, APPLY, the one its spread's callee keeps (`apply_mark`).
#[inline(never)]
fn enter_native<const APPLY: bool>(e: &mut Engine<'_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) {
    let mark = if let Some(mark) = e.native_mark.take() {
        mark
    } else {
        trace_call::<false>(e, pc, target, start, argc)
    };
    if APPLY {
        // A callee's physical activation owns its whole native apply chain.
        // This keeps genuine apply operations visible until the final callee
        // leaves.
        e.apply_mark.get_or_insert(mark);
        e.call_flags = (e.call_flags & !CF_NATIVE) | CF_APPLY_MARK;
    } else {
        e.native_mark = Some(e.apply_mark.take().unwrap_or(mark));
        e.call_flags = (e.call_flags & !CF_APPLY_MARK) | CF_NATIVE;
    }
}
#[inline]
#[cfg_attr(not(test), expect(unused_mut, reason = "test counters write e.vm.test_stats on direct hits and misses"))]
fn direct(mut e: Eng<'_, '_>, pc: Pc<'_>) -> Value {
    let entry = e.entries[pc.site()];
    // Every entry this site remembers is good while no function cell has
    // been written since it was filled (`direct_site_version`).
    if entry.world_version != 0 && entry.world_version == e.vm.world_version {
        let argc = pc.d();
        match entry.cached {
            EntryTarget::Lowered(function) if entry.simple_arity == argc => {
                return enter_speculated(e, pc, entry.target, function);
            }
            EntryTarget::Leaf(leaf) if entry.simple_arity == LEAF_ENTRY + argc => {
                crate::stall_sample::set_leaf(entry.target.0);
                return leaf_call(e, pc, leaf, pc.c(), argc);
            }
            EntryTarget::Primitive(desc) if entry.simple_arity == PRIMITIVE_ENTRY => {
                return cached_primitive(e, pc, entry.target, desc, pc.c(), argc);
            }
            EntryTarget::None if entry.simple_arity == GENERATED_ENTRY => {
                #[cfg(test)]
                { e.vm.test_stats.generated_hits += 1; }
                return enter_generated(e, pc, entry.target, pc.c(), argc);
            }
            EntryTarget::Lowered(function) if entry.simple_arity == GENERAL_ENTRY => {
                #[cfg(test)]
                { e.vm.test_stats.general_hits += 1; }
                // The live cell, traced, never a Value kept in the entry.
                let target = e.vm.slots[pc.b()].function;
                let width = e.vm.functions[e.function].regs.max(1);
                return enter_closure(e, pc, target, function, GENERAL_ENTRY, width, pc.c(), argc);
            }
            _ => {}
        }
    }
    #[cfg(test)]
    if entry.world_version != 0 && entry.world_version != e.vm.world_version {
        e.vm.test_stats.speculative_misses += 1;
    }
    // `apply` has no entry of its own: its site's entry caches the
    // spread's callee. Its symbol's live cell says it is still `apply`.
    if e.vm.slots[pc.b()].function == Value::reference(Primitive::Apply as usize, 6) {
        #[cfg(test)]
        { e.vm.test_stats.apply_hits += 1; }
        // The entry holds the spread's callee: a leaf may run with no activation.
        if entry.simple_arity.wrapping_sub(LEAF_ENTRY) <= prim::LEAF_ARGUMENTS {
            return apply_remembered(e, pc, pc.c(), pc.d());
        }
        return apply(e, pc, pc.c(), pc.d());
    }
    // Jump-only deopt: no registers, frames, or control regions changed.
    direct_generic(e, pc)
}
/// A direct site's capture-free, exact-arity closure, whose entry is
/// current: its inline body if it has one, else a frame of the arguments
/// alone. A call-site safe point: every argument and the caller continuation
/// still have the generic layout. Check at EVERY speculative body entry; no
/// purity analysis discharges a check across arbitrary Lisp calls. Nothing
/// may allocate, collect, or invoke Lisp between here and entry.
#[inline(always)]
fn enter_speculated(mut e: Eng<'_, '_>, pc: Pc<'_>, target: Value, function: usize) -> Value {
    #[cfg(test)]
    { e.vm.test_stats.speculative_hits += 1; }
    let (start, argc) = (pc.c(), pc.d());
    if let Some(body) = e.inline_bodies[pc.site()].as_ref()
        && let Some(value) = body.evaluate(e.regs_slice(start, argc), e.vm.symbols_with_pos_enabled())
    {
        if !depth_room(&mut e) { return Value::UNBOUND; }
        // Poll with the original argument layout, never a copied Value
        // across collection. Resume rechecks the epoch at this same pc.
        e.budget -= 1;
        if e.budget < 0 {
            return dispatch_hot(e, Hot::Poll(pc));
        }
        #[cfg(test)]
        { e.vm.test_stats.inline_hits += 1; }
        e.set_reg(pc.a(), value);
        return dispatch_hot(e, Hot::After(pc));
    }
    let width = e.vm.functions[e.function].regs.max(1);
    enter_closure(e, pc, target, function, argc, width, start, argc)
}
fn direct_generic(mut e: Eng<'_, '_>, pc: Pc<'_>) -> Value {
    let en: &mut Engine<'_> = &mut e;
    let (slot_idx, start, argc, site) = (pc.b(), pc.c(), pc.d(), pc.site());
    // Function-cell equality is an authoritative guard, including redefinition
    // back to the original primitive; never assume a sealed symbol table.
    if macro_changed(en.vm, slot_idx) {
        return raise_called(en, "invalid-function", slot_idx);
    }
    let Some(slot) = en.vm.slots.get(slot_idx) else {
        return fail(en, "invalid symbol");
    };
    let target = en.vm.sympos_bare(slot.function);
    if target == Value::UNBOUND || target == Value::NIL {
        return raise_called(en, "void-function", slot_idx);
    }
    // An autoload cell is resolved from its symbol, which it must name.
    if target.tag_is(7) || target.tag_is(3) && (autoload(en, target) || lambda_list(en, target)) {
        return invoke_full(e, pc, Value::reference(slot_idx + 1, 7), start, argc);
    }
    // GNU eval.c:3158-3160 names the called SYMBOL, not its cell's value.
    if !(target.tag_is(4) || target.tag_is(6)) {
        let condition = uncallable_condition(en, target);
        return raise_called(en, condition, slot_idx);
    }
    // Refresh an invalidated speculation lazily; ineligible closures retain
    // the existing function-id cache instead of resolving on every call.
    if target.tag_is(4) && en.entries[site].world_version != 0 {
        return resolve_entry(e, pc, target, start, argc);
    }
    invoke_out(e, pc, target, start, argc)
}
#[inline(always)]
fn invoke(mut e: Eng<'_, '_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) -> Value {
    let en: &mut Engine<'_> = &mut e;
    let entry = en.entries[pc.site()];
    let (callee, function, simple_arity) = 'enter: {
        if !target.tag_is(4) {
            if entry.target == target {
                if entry.world_version == en.vm.world_version {
                    match entry.cached {
                        EntryTarget::Lowered(function) if entry.simple_arity == argc => {
                            break 'enter (Value::UNBOUND, function, argc);
                        }
                        EntryTarget::Leaf(leaf) if entry.simple_arity == SYMBOL_LEAF_ENTRY + argc => {
                            crate::stall_sample::set_leaf(en.vm.slots[target.payload() as usize - 1].function.0);
                            return leaf_call(e, pc, leaf, start, argc);
                        }
                        EntryTarget::Lowered(_) => {
                            let callee = en.vm.slots[target.payload() as usize - 1].function;
                            return enter_closure_slow(e, pc, callee, start, argc);
                        }
                        _ => {}
                    }
                }
                match entry.cached {
                    EntryTarget::Primitive(desc) => return cached_primitive(e, pc, target, desc, start, argc),
                    EntryTarget::Leaf(leaf) if entry.simple_arity == LEAF_ENTRY + argc => {
                        crate::stall_sample::set_leaf(target.0);
                        return leaf_call(e, pc, leaf, start, argc);
                    }
                    EntryTarget::None if entry.simple_arity == GENERATED_ENTRY => {
                        #[cfg(test)]
                        { en.vm.test_stats.generated_hits += 1; }
                        return enter_generated(e, pc, target, start, argc);
                    }
                    _ => {}
                }
            }
            return resolve_entry(e, pc, target, start, argc);
        }
        let Some(closure) = en.vm.closures.get(target.payload() as usize) else {
            return fail(en, "invalid closure reference");
        };
        let function = closure.function;
        if !matches!(entry.cached, EntryTarget::Lowered(cached) if cached == function) {
            return resolve_entry(e, pc, target, start, argc);
        }
        (target, function, entry.simple_arity)
    };
    let width = en.vm.functions[en.function].regs.max(1);
    enter_closure(e, pc, callee, function, simple_arity, width, start, argc)
}
/// Whether a frame ending END slots past R fits in depth, `used_limit`, and
/// `frames` capacity with no rare call flags armed.
#[inline(always)]
fn is_plain_frame(en: &Engine<'_>, r: *mut Value, end: usize) -> bool {
    let frames_len = en.vm.mutator_rest.frames.len();
    (en.call_flags | en.vm.call_flags) == 0
        && frames_len.wrapping_add(en.depth_offset) as u64 <= en.vm.forwarded.eval_limit_fast
        && eval_depth::stack_pointer() >= en.native_floor
        && (r as usize).wrapping_add(end * std::mem::size_of::<Value>()) <= en.used_limit
        && frames_len < en.vm.mutator_rest.frames.capacity()
}
/// Enter closure TARGET, whose FUNCTION is lowered, with the ARGC arguments
/// from register START, its frame WIDTH registers above `e.regs`: by copying
/// them alone when SIMPLE_ARITY is ARGC, else by the general path (arity
/// check, captures, optionals, `&rest').
#[inline(always)]
#[expect(clippy::too_many_arguments, reason = "inlined closure entry: every operand stays in a register")]
fn enter_closure(
    mut e: Eng<'_, '_>,
    pc: Pc<'_>,
    target: Value,
    function: usize,
    simple_arity: usize,
    width: usize,
    start: usize,
    argc: usize,
) -> Value {
    let en: &mut Engine<'_> = &mut e;
    en.debug_check_call_state();
    if simple_arity != argc || argc > 3 {
        return enter_closure_slow(e, pc, target, start, argc);
    }
    let end = width + en.vm.functions[function].regs;
    if !is_plain_frame(en, en.regs, end) {
        return enter_closure_slow(e, pc, target, start, argc);
    }
    let base = en.frame_base();
    let (src, dst) = (base + start, base + width);
    let stack = &mut en.vm.mutator.stack;
    match argc {
        0 => {}
        1 => stack[dst] = stack[src],
        2 => { let (a, b) = (stack[src], stack[src + 1]); (stack[dst], stack[dst + 1]) = (a, b); }
        _ => { let (a, b, c) = (stack[src], stack[src + 1], stack[src + 2]); (stack[dst], stack[dst + 1], stack[dst + 2]) = (a, b, c); }
    }
    let new = stack.as_mut_ptr().wrapping_add(dst);
    en.vm.mutator.backtrace.bump_derived_token();
    let mark = en.vm.mutator.backtrace.frames.len() as u32 | DERIVED;
    en.vm.mutator_rest.frames.push(Frame {
        pc: pc.get().wrapping_add(1) as usize,
        regs: en.regs as usize,
        dest: pc.a() as u32,
        function: en.function as u32,
        dynamic: en.dynamic as u32,
        entry_dynamic: en.vm.mutator.dynamic.len() as u32,
        controls_base: en.controls_base as u32,
        mark,
    });
    finish_fast_frame(en, new, function);
    dispatch_hot(e, Hot::Enter)
}
/// Update engine state after a fast frame push and spend one budget tick.
#[inline(always)]
fn finish_fast_frame(en: &mut Engine<'_>, new: *mut Value, function: usize) {
    debug_assert!(en.vm.mutator_rest.frames.last().is_some_and(|frame| !frame.floor().is_some_and(|(_, derived)| derived) || frame.call().is_some()
        || frame.pc == &K_CODE[1] as *const Inst as usize),
        "a derived frame's call instruction decodes (`Frame::call`), or is an `eval' request's");
    en.controls_base = en.controls.len();
    en.regs = new;
    en.function = function;
    en.dynamic = en.vm.mutator.dynamic.len();
    en.budget -= 1;
}
/// The slow call path's mark when it does not need `trace_call`.
fn slow_derived_mark(en: &mut Engine<'_>) -> Option<usize> {
    if let Some(mark) = en.native_mark.take() {
        en.call_flags &= !CF_NATIVE;
        if en.vm.profiler.active { arm_debug_on_call(en, mark); }
        Some(mark)
    } else if en.apply_function.is_none() && !en.vm.profiler.active {
        en.vm.mutator.backtrace.derive_call().map(|mark| mark | DERIVED as usize)
    } else {
        None
    }
}
/// Copy arguments, captures, optionals, and `&rest` into the callee frame
/// starting WIDTH slots above `en.frame_base()`, returning the new frame pointer
/// and end slot.
fn populate_closure_frame(
    en: &mut Engine<'_>,
    target: Value,
    function: usize,
    simple: bool,
    width: usize,
    start: usize,
    argc: usize,
) -> (*mut Value, usize) {
    let base = en.frame_base();
    let (src, new_base) = (base + start, base + width);
    if simple {
        en.vm.mutator.stack.copy_within(src..src + argc, new_base);
    } else {
        let f = &en.vm.functions[function];
        let (arity, captures, has_rest) = (f.arity, f.captures, f.rest);
        let (dst, positional) = (new_base + captures, argc.min(arity));
        let rest = if has_rest && argc > positional && en.code[function].reads_rest() {
            rest_list_from_stack(en.vm, src + positional, argc - positional)
        } else {
            Value::NIL
        };
        en.vm.mutator.stack.copy_within(src..src + positional, dst);
        if captures != 0 {
            let c = &en.vm.closures[target.payload() as usize].captures;
            en.vm.mutator.stack[new_base..new_base + c.len()].copy_from_slice(c);
        }
        en.vm.mutator.stack[dst + positional..dst + arity].fill(Value::NIL);
        if has_rest { en.vm.mutator.stack[dst + arity] = rest; }
    }
    let callee_regs = en.vm.functions[function].regs;
    (en.vm.mutator.stack.as_mut_ptr().wrapping_add(new_base), new_base + callee_regs)
}
/// General and slow path of `enter_closure`: captures, optionals, `&rest`,
/// `argc > 3`, rare call flags, and depth/stack-used/frame-capacity growth.
/// Five register arguments so `enter_closure` tail-jumps here with zero
/// non-tail calls on its fast path.
#[inline(never)]
fn enter_closure_slow(mut e: Eng<'_, '_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) -> Value {
    let en: &mut Engine<'_> = &mut e;
    let function = if target.tag_is(4) {
        en.vm.closures[target.payload() as usize].function
    } else if let EntryTarget::Lowered(function) = en.entries[pc.site()].cached {
        function
    } else {
        unreachable!("enter_closure_slow without a closure or lowered site")
    };
    let width = if en.function == K_FUNCTION {
        k_width(en.reg(K_SAVED_N), en.reg(K_ARGS_N))
    } else {
        en.vm.functions[en.function].regs.max(1)
    };
    let callee_regs = en.vm.functions[function].regs;
    let plain = is_plain_frame(en, en.regs, width + callee_regs);
    if !plain {
        if !depth_room(en) { return Value::UNBOUND; }
        if frame_room(en, en.regs, width + callee_regs).is_none() {
            return fail(en, "register storage overflow");
        }
    }
    let f = &en.vm.functions[function];
    let simple = simple_arity(f) == argc;
    if !simple && (argc < f.required || (!f.rest && argc > f.arity)) {
        enter_native::<false>(en, pc, target, start, argc);
        return closure_arity_error(en, function, argc);
    }
    let mark = if plain {
        en.vm.mutator.backtrace.bump_derived_token();
        en.vm.mutator.backtrace.frames.len() | DERIVED as usize
    } else {
        match slow_derived_mark(en) { Some(m) => m, None => trace_call::<true>(en, pc, target, start, argc) }
    };
    let (new, end_slot) = populate_closure_frame(en, target, function, simple, width, start, argc);
    push_frame_slow(en, plain, en.regs as usize, pc.get().wrapping_add(1) as usize, pc.a() as u32, new, function, mark, if plain { 0 } else { end_slot });
    dispatch_hot(e, Hot::Enter)
}
/// Finish a general or slow-path frame push: when `!plain`, raise
/// `stack_used`/`used_limit` and clear pending spread/apply marks; then push
/// `Frame`, update engine state, and spend one budget tick.
#[expect(clippy::too_many_arguments, reason = "keeps `enter_closure_slow` short and safe")]
fn push_frame_slow(
    en: &mut Engine<'_>,
    plain: bool,
    regs: usize,
    return_pc: usize,
    dest: u32,
    new: *mut Value,
    function: usize,
    mark: usize,
    end_slot: usize,
) {
    let frame_mark = if plain {
        mark as u32
    } else {
        debug_assert!(end_slot + WINDOW <= en.vm.mutator.stack.len(), "a window entered without room (`frame_room`)");
        en.raise_stack_used(end_slot);
        en.spread_end = 0;
        let frame_mark = en.apply_mark.take().unwrap_or(mark) as u32;
        en.call_flags &= !(CF_SPREAD | CF_APPLY_MARK);
        frame_mark
    };
    en.vm.mutator_rest.frames.push(Frame {
        pc: return_pc,
        regs,
        dest,
        function: en.function as u32,
        dynamic: en.dynamic as u32,
        entry_dynamic: en.vm.mutator.dynamic.len() as u32,
        controls_base: en.controls_base as u32,
        mark: frame_mark,
    });
    finish_fast_frame(en, new, function);
}
/// The arity at which a call of F only copies its arguments
/// (`enter_closure`): F's, when it has no captures, optionals or `&rest`.
fn simple_arity(f: &Function) -> usize {
    if f.captures == 0 && !f.rest && f.required == f.arity { f.arity } else { GENERAL_ENTRY }
}
/// The list of stack slots `FROM..FROM+LEN`, a `&rest` binding. Out of line,
/// as a dispatching handler keeps no allocation inline. Allocation does not
/// collect, so the caller's registers stand.
#[inline(never)]
fn rest_list_from_stack(vm: &mut Vm, from: usize, len: usize) -> Value {
    let mut tail = Value::NIL;
    for i in (from..from + len).rev() {
        let arg = vm.mutator.stack[i];
        tail = vm.alloc_cons(arg, tail);
    }
    tail
}
#[inline(never)]
fn resolve_entry(mut e: Eng<'_, '_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) -> Value {
    let en: &mut Engine<'_> = &mut e;
    let site = pc.site();
    if target.tag_is(4) {
        let Some(closure) = en.vm.closures.get(target.payload() as usize) else {
            return fail(en, "invalid closure reference");
        };
        let function = closure.function;
        if en.vm.functions[function].lazy.is_some() {
            // No collection runs in it (`force_lazy`), and it runs on a
            // file of its own, so `target`, the arguments and `r` stand.
            // REENTRY(force_lazy, held): `lend::deferred`'s hold, a safe call of the facade
            if !force_lazy(en, function) {
                return Value::UNBOUND;
            }
        }
        let simple_arity = simple_arity(&en.vm.functions[function]);
        let world_version = direct_site_version(en.vm, pc.call_kind() == CallKind::Direct, pc.b(), target);
        if let Err(error) = lower_function(
            en.vm,
            &mut en.code,
            &mut en.entries,
            &mut en.inline_bodies,
            &mut en.free_entries,
            function,
        ) {
            en.fatal_image_failure = true;
            en.error = Some(error);
            return Value::UNBOUND;
        }
        en.inline_bodies[site] = if world_version != 0 && simple_arity != GENERAL_ENTRY {
            #[cfg(test)]
            if en.vm.test_stats.disable_inline {
                None
            } else {
                inline_body(en.vm, function)
            }
            #[cfg(not(test))]
            inline_body(en.vm, function)
        } else {
            None
        };
        en.entries[site] = EntryCache {
            world_version,
            // A function id is stable through moving GC. Never retain one
            // particular environment as the cache key or copy its captures.
            target: Value::UNBOUND,
            simple_arity,
            cached: EntryTarget::Lowered(function),
        };
        return invoke_out(e, pc, target, start, argc);
    }
    if let Some(d) = prim::generated(target) {
        let leaf = prim::site_leaf(d, argc);
        en.inline_bodies[site] = None;
        en.entries[site] = EntryCache {
            world_version: direct_site_version(en.vm, pc.call_kind() == CallKind::Direct, pc.b(), target),
            target,
            simple_arity: if leaf.is_some() { LEAF_ENTRY + argc } else { GENERATED_ENTRY },
            cached: leaf.map_or(EntryTarget::None, EntryTarget::Leaf),
        };
        if let Some(leaf) = leaf {
            crate::stall_sample::set_leaf(target.0);
            return leaf_call(e, pc, leaf, start, argc);
        }
        return enter_generated(e, pc, target, start, argc);
    }
    if target.tag_is(6) {
        let Some(p) = prim::legacy(target) else {
            return fail(en, "invalid primitive reference");
        };
        // These own control transfer or stack rebasing, not ordinary values.
        if !matches!(
            p,
            Primitive::Apply
                | Primitive::Throw
                | Primitive::Signal
                | Primitive::Load
                | Primitive::Require
                | Primitive::Eval
                | Primitive::Macroexpand
                | Primitive::AutoloadDoLoad
                | Primitive::ReadHostEvent
                | Primitive::FormatModeLine
                | Primitive::MakeInterpretedClosure
                | Primitive::EvalToplevel
        ) {
            let desc = crate::prim_call::legacy_call(p);
            en.inline_bodies[site] = None;
            en.entries[site] = EntryCache {
                world_version: direct_site_version(en.vm, pc.call_kind() == CallKind::Direct, pc.b(), target),
                target,
                simple_arity: PRIMITIVE_ENTRY,
                cached: EntryTarget::Primitive(desc),
            };
            return cached_primitive(e, pc, target, desc, start, argc);
        }
    }
    invoke_full(e, pc, target, start, argc)
}
// Out of line: its slow paths hand frame addresses to calls (a root frame,
// a lambda list's walk), which would keep a caller's dispatch from being a
// tail call; it ends in `invoke_out`, whose own frame takes none.
/// `invoke` out of line, for the slow paths that end in it: they hand frame
/// addresses to calls, which would keep an inlined `invoke`'s dispatch
/// from being a tail call.
#[inline(never)]
fn invoke_out(e: Eng<'_, '_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) -> Value {
    invoke(e, pc, target, start, argc)
}
#[inline(never)]
fn invoke_full(mut e: Eng<'_, '_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) -> Value {
    let function = e.vm.sympos_bare(target);
    // A remembered symbol's cell, else the alias walk out of line: its
    // address-taken scratch would stop every tail dispatch below, so a
    // funcall or apply in a loop grew the native stack.
    let Some(target) = resolve_function(&mut e, function) else {
        return Value::UNBOUND;
    };
    if symbol_entry(function) && matches!(pc.call_kind(), CallKind::Call | CallKind::Map) {
        if target.tag_is(4) {
            remember_symbol(&mut e, pc.site(), function, target);
        } else if let Some(leaf) = remember_leaf(&mut e, pc.site(), function, target, argc) {
            crate::stall_sample::set_leaf(target.0);
            return leaf_call(e, pc, leaf, start, argc);
        }
    }
    if target == Value::reference(Primitive::Apply as usize, 6) {
        return apply(e, pc, start, argc);
    }
    if target == Value::reference(Primitive::Throw as usize, 6)
        || target == Value::reference(Primitive::Signal as usize, 6)
    {
        return invoke_slow(e, pc, function, start, argc);
    }
    if target.tag_is(6) {
        if target == Value::reference(Primitive::Load as usize, 6)
            || target == Value::reference(Primitive::Require as usize, 6)
            || target == Value::reference(Primitive::Eval as usize, 6)
            || target == Value::reference(Primitive::MakeInterpretedClosure as usize, 6)
            || target == Value::reference(Primitive::Macroexpand as usize, 6)
            || target == Value::reference(Primitive::AutoloadDoLoad as usize, 6)
            || target == Value::reference(Primitive::ReadHostEvent as usize, 6)
            || target == Value::reference(Primitive::FormatModeLine as usize, 6)
            || target == Value::reference(Primitive::EvalToplevel as usize, 6)
        {
            return primitive(e, pc, target, start, argc);
        }
        return invoke_out(e, pc, target, start, argc);
    }
    if target.tag_is(4) {
        return invoke_out(e, pc, target, start, argc);
    }
    invoke_slow(e, pc, function, start, argc)
}
/// `invoke_full`'s slow targets: `throw` and `signal`, an autoload, a
/// lambda list, or no function at all. Out of line, so `invoke_full`'s own
/// frame takes no addresses; and what takes them here (a pair read, a root
/// frame, a lambda list's walk) is `slow_target`'s, so this frame's
/// continuation after a lend is a jump: a call there kept a native frame
/// per call of a lambda list in a loop.
#[cold]
#[inline(never)]
fn invoke_slow(mut e: Eng<'_, '_>, pc: Pc<'_>, function: Value, start: usize, argc: usize) -> Value {
    match slow_target(&mut e, pc, function, start, argc) {
        Slow::Autoload(retry) => orchestrate(e, retry, autoload_call, continue_at),
        Slow::Lambda(retry) => orchestrate(e, retry, lambda_call, continue_at),
        Slow::Raise(raised) => orchestrate(e, raised, lambda_list_raise, continue_at),
        Slow::Done => Value::UNBOUND,
    }
}
/// What a slow target needs next, in two words.
enum Slow<'x> {
    /// Load the autoload, then retry the call (`autoload_call`).
    Autoload(Box<(Pc<'x>, RootFrame, (usize, usize), bool)>),
    /// Call the lambda list (`lambda_call`).
    Lambda(Box<(Pc<'x>, RootFrame, (usize, usize), bool)>),
    /// Raise the lambda list's failure (`lambda_list_raise`).
    Raise(Box<(RootFrame, usize, usize, &'static str)>),
    /// Nothing: the call's escape or error is recorded.
    Done,
}
/// `invoke_slow`'s work up to its lend, out of line with the addresses it
/// takes.
#[inline(never)]
fn slow_target<'x>(e: &mut Engine<'_>, pc: Pc<'x>, function: Value, start: usize, argc: usize) -> Slow<'x> {
    let Some(target) = t2_resolve(e, function) else {
        return Slow::Done;
    };
    if target == Value::reference(Primitive::Throw as usize, 6)
        || target == Value::reference(Primitive::Signal as usize, 6)
    {
        enter_native::<false>(e, pc, target, start, argc);
        let signal = target == Value::reference(Primitive::Signal as usize, 6);
        if !(argc == 2 || (signal && argc == 1)) {
            fail(e, "wrong primitive arity");
            return Slow::Done;
        }
        if signal {
            // eval.c Fsignal/signal_or_quit: an error object with DATA
            // omitted re-signals itself; nil with non-list DATA is `error`.
            let data = if argc == 2 { e.reg(start + 1) } else { Value::NIL };
            let mut condition = e.reg(start);
            if condition.tag_is(3) && data == Value::NIL {
                let Ok((condition, data)) = e.vm.cons_pair(condition) else {
                    fail(e, "invalid error object");
                    return Slow::Done;
                };
                e.escape = Some(Escape::Signal(condition, data));
                return Slow::Done;
            }
            if condition == Value::NIL && !data.tag_is(3) {
                condition = e.vm.intern("error");
            }
            e.escape = Some(Escape::Signal(condition, data));
            if condition != Value::NIL
                && condition != Value::TRUE
                && (!condition.tag_is(7) || condition == Value::UNBOUND)
            {
                e.escape = None;
                wrong_type(e, "symbolp", condition);
                return Slow::Done;
            }
            return Slow::Done;
        }
        e.escape = Some(Escape::Throw(e.reg(start), e.reg(start + 1)));
        return Slow::Done;
    }
    let lend = lend_target(e, pc, (function, target), (start, argc), false);
    if !matches!(lend, Slow::Done) {
        return lend;
    }
    // A closure went to `invoke_out` from `invoke_full`, and the cell has
    // not changed since: what is left cannot be called.
    debug_assert!(!target.tag_is(4), "invoke_full calls a closure itself");
    raise_uncallable(e, function, target);
    Slow::Done
}

/// The lend a call of TARGET (FUNCTION's value) needs when it is an
/// autoload or a lambda list, its root frame and box made here, out of line:
/// they take addresses that would keep the caller's dispatch a call. Done
/// when TARGET is neither. T2: the call is a continuation's (`retry_call`).
#[inline(never)]
fn lend_target<'x>(e: &mut Engine<'_>, pc: Pc<'x>, (function, target): (Value, Value), (start, argc): (usize, usize), t2: bool) -> Slow<'x> {
    // eval.c:2760/3176/3530: an autoload loads its file, then the call is
    // retried from the original function (`goto retry`).
    if target.tag_is(3) && autoload(e, target) {
        enter_native::<false>(e, pc, target, start, argc);
        // The function first: the call is retried from it (`retry_call`).
        let retry = Box::new((pc, e.vm.root_frame(&[function, target]), (start, argc), t2));
        return Slow::Autoload(retry);
    }
    if lambda_list(e, target) {
        enter_native::<false>(e, pc, target, start, argc);
        let values = e.regs_slice(start, argc).to_vec();
        if let Some(failure) = lambda_list_failure(e.vm, target, values) {
            return Slow::Raise(lambda_list_frame(e.vm, failure));
        }
        let retry = Box::new((pc, e.vm.root_frame(&[target]), (start, argc), t2));
        return Slow::Lambda(retry);
    }
    Slow::Done
}
/// Raise TARGET, FUNCTION's value, as not callable; out of line, as its
/// data's list takes an address.
#[cold]
#[inline(never)]
fn raise_uncallable(e: &mut Engine<'_>, function: Value, target: Value) -> Value {
    let condition = uncallable_condition(e, target);
    raise(e, condition, &[function])
}
/// The apply adapter, a direct site's own (`direct`) or a resolved call's.
/// The spread goes at this caller's end, where the callee's window starts,
/// so the callee takes it as its arguments; nothing keeps a pointer into it
/// past the call.
fn apply(mut e: Eng<'_, '_>, pc: Pc<'_>, start: usize, argc: usize) -> Value {
    enter_native::<true>(&mut e, pc, Value::reference(Primitive::Apply as usize, 6), start, argc);
    let base = e.frame_base();
    let at = base + e.vm.functions[e.function].regs.max(1);
    // Out of line: the Result's error drop would stop the tail dispatch.
    let regs = e.regs;
    let (r, offset) = t2_prepare_apply(&mut e, regs, base + start, argc, at);
    if r.is_null() {
        return Value::UNBOUND;
    }
    let (target, count) = (e.apply_function.expect("the spread's function"), e.spread_end - offset);
    invoke_full(e, pc, target, offset - base, count)
}
/// `apply` at a direct site whose entry holds its spread's callee as a leaf
/// (`direct`, which tests the entry it has loaded, so any other apply pays
/// nothing): the leaf with no activation (`apply_leaf`) while it is still
/// the one applied (`remembered_leaf`), else `apply`.
fn apply_remembered(e: Eng<'_, '_>, pc: Pc<'_>, start: usize, argc: usize) -> Value {
    if argc > 1
        && let Some(leaf) = remembered_leaf(&e, pc.site(), e.reg(start), e.reg(start + argc - 1), argc - 2)
    {
        return apply_leaf(e, pc, start, argc, leaf);
    }
    apply(e, pc, start, argc)
}
/// The leaf body SITE's entry remembers as its spread's callee, when it is
/// still the leaf this call applies, nothing watches calls, and FIXED
/// arguments and LIST, a proper list short enough that its spread neither
/// polls nor grows the file, give the count it remembers. A direct site's
/// entry names the primitive (`resolve_entry`): TARGET, or the function of
/// TARGET's symbol, must still be it, the symbol no macro and unadvised.
/// A generic site's names the symbol (`remember_leaf`), and holds while no
/// function cell has been written since.
#[inline(never)]
fn remembered_leaf(e: &Engine<'_>, site: usize, target: Value, list: Value, fixed: usize) -> Option<prim::LeafBody> {
    let entry = e.entries.get(site)?;
    let EntryTarget::Leaf(leaf) = entry.cached else {
        return None;
    };
    let count = if let Some(count) = entry.simple_arity.checked_sub(LEAF_ENTRY) {
        let slot = target.index_if(7).and_then(|i| i.checked_sub(1));
        let (function, unsure) = match slot {
            Some(slot) => {
                let cell = e.vm.slots.get(slot)?;
                (cell.function, cell.is_macro || cell.home.reclaimable())
            }
            None => (target, false),
        };
        if function != entry.target || unsure {
            return None;
        }
        count
    } else {
        if entry.world_version != e.vm.world_version || entry.target != target {
            return None;
        }
        entry.simple_arity - SYMBOL_LEAF_ENTRY
    };
    (!watched(e) && !e.vm.profiler.next_call && spread_count(e, list, fixed) == Some(count)).then_some(leaf)
}
/// FIXED arguments and those of LIST, a proper list, while they stay within
/// a leaf's (`prim::LEAF_ARGUMENTS`); None past that or for an improper list.
fn spread_count(e: &Engine<'_>, list: Value, fixed: usize) -> Option<usize> {
    let mut count = fixed;
    let mut rest = list;
    while rest != Value::NIL {
        rest = e.vm.cons_pair_if(rest)?.1;
        count += 1;
        if count > prim::LEAF_ARGUMENTS {
            return None;
        }
    }
    Some(count)
}
/// `apply`'s activation, made late (`apply_leaf`): its arguments where the
/// call at PC left them in the current frame, START..START+ARGC, the
/// spread's function set aside meanwhile, since it names the callee's.
#[cold]
#[inline(never)]
fn record_apply(e: &mut Engine<'_>, pc: Pc<'_>, start: usize, argc: usize) {
    let spread = e.apply_function.take();
    e.sync_call_flags();
    enter_native::<true>(e, pc, Value::reference(Primitive::Apply as usize, 6), start, argc);
    e.apply_function = spread;
    e.sync_call_flags();
}
/// An applied leaf's fault, before the leaf's own activation is recorded
/// (`leaf_failed`): `apply`'s activation, the call at PC, its arguments
/// START..START+ARGC, and the spread's function TARGET, which names the
/// leaf's.
#[cold]
#[inline(never)]
fn apply_leaf_fault(e: &mut Engine<'_>, pc: Pc<'_>, start: usize, argc: usize, target: Value) {
    record_apply(e, pc, start, argc);
    e.apply_function = Some(target);
    e.sync_call_flags();
}
/// `apply` of a leaf LEAF (`remembered_leaf`), its arguments START..START+ARGC:
/// the spread, then the leaf, with no activation, `apply`'s or the leaf's,
/// unless it faults, when both are recorded before its fault is reported,
/// as `leaf_failed` records one.
#[inline(never)]
fn apply_leaf(mut e: Eng<'_, '_>, pc: Pc<'_>, start: usize, argc: usize, leaf: prim::LeafBody) -> Value {
    let en: &mut Engine<'_> = &mut e;
    let base = en.frame_base();
    let at = base + en.vm.functions[en.function].regs.max(1);
    let regs = en.regs;
    let (r, offset) = t2_prepare_apply(en, regs, base + start, argc, at);
    if r.is_null() {
        // Only the file's growth can fail here: raised once this returns.
        record_apply(en, pc, start, argc);
        return Value::UNBOUND;
    }
    let (target, count) = (en.apply_function.take().expect("the spread's function"), en.spread_end - offset);
    en.spread_end = 0;
    en.call_flags &= !(CF_APPLY_FN | CF_SPREAD);
    crate::stall_sample::set_leaf(target.0);
    let value = invoke_leaf_body(en, pc, leaf, offset - base, count);
    if value == Value::UNBOUND && en.leaf_fault.is_some() {
        let Some((apply_start, apply_argc)) = pc.call_window() else { unreachable!("apply at a call site") };
        apply_leaf_fault(en, pc, apply_start, apply_argc, target);
        return leaf_failed(e, pc, target, offset - base, count);
    }
    if en.vm.poll_requested() && en.vm.may_collect(1) {
        en.budget = 0;
    }
    en.set_reg(pc.a(), value);
    if e.vm.mutator.deferred_writes.is_empty() { dispatch_hot(e, Hot::After(pc)) } else { drain_after(e, pc) }
}
// T2 call requests (PRIMITIVE-DOCTRINE section 3). A T2 primitive returns
// `Step::Call` instead of calling Lisp. The engine then pushes a CONTINUATION
// activation: an ordinary Frame whose registers begin where
// a callee's would, laid out as
//   [K_RES, K_THEN, K_F, K_SAVED_N, K_ARGS_N, K_PRIM, saved.., args..].
// It runs the fixed instructions of K_CODE: call F on the arguments
// (`t2_call`), hand the value and the saved registers to the continuation
// (`t2_resume`), and return K_RES to the primitive's caller (the ordinary
// `ret`); a protected call's caught signal lands on the fourth and a throw
// to its tag on the fifth (`t2_resume` there), which hand the continuation
// the condition, or the value thrown, instead. Saved Values are therefore registers of a live frame: `Vm::collect`
// traces and forwards them, the layout's width being the engine's top while it
// runs (`Suspended::top`), and an escape pops the activation like any other
// frame. The continuation is a `fn` pointer, named by
// a fixnum register through `MutatorRest::continuations`, so it captures nothing.
//
// While the activation runs, `e.function` is `K_FUNCTION`; the caller's is in
// its frame. No K_CODE instruction reads it; a callee's base is the
// activation's own width.
/// `Engine::function` in a continuation (`K_CODE`) activation, which runs no
/// function's code: the record's top then reads the layout's own width. No
/// `K_CODE` instruction reads `e.function`; `ret` and unwinding restore the
/// caller's from its frame.
pub(super) const K_FUNCTION: usize = u32::MAX as usize;
const K_RES: usize = 0;
const K_THEN: usize = 1;
const K_F: usize = 2;
const K_SAVED_N: usize = 3;
const K_ARGS_N: usize = 4;
const K_PRIM: usize = 5;
const K_SAVED: usize = 6;
// Never an entry-cache index: K_CODE calls do not use the site caches.
static K_CODE: [Inst; 6] = [Inst::k(t2_call, 0), Inst::k(t2_resume, 1), Inst::k(audited::t_return, 2), Inst::k(t2_resume, 3), Inst::k(t2_resume, 4), Inst::k(t2_resume, 5)];
/// GNU counts one level for `eval' and one for its form's `eval_sub',
/// whose function call adds none; here `eval''s continuation activation and
/// its request closure each hold a frame, and the callee a third. So while a
/// `Protect::free_level` activation is live its engine counts one level
/// fewer: COUNTS false as it is pushed, true as its last continuation is done.
fn count_level(e: &mut Engine<'_>, counts: bool) {
    if counts {
        e.free_levels -= 1;
        e.depth_offset = e.depth_offset.wrapping_add(1);
    } else {
        e.free_levels += 1;
        e.depth_offset = e.depth_offset.wrapping_sub(1);
    }
}
/// Whether a continuation activation's `K_THEN` register PACKED names a
/// protect counting no level (`Protect::free_level`).
fn levelless(packed: Value) -> bool {
    free_level_packed(k_count(packed))
}
/// Whether `K_THEN`'s PACKED names a protect (`K_PROTECT_SHIFT`) with its
/// `K_FREE_LEVEL` bit: a plain continuation's index uses the low bits.
const fn free_level_packed(packed: usize) -> bool {
    packed >> K_PROTECT_SHIFT != 0 && packed & K_FREE_LEVEL != 0
}
/// Where a protected call's caught signal lands (`Step::Protected`).
const K_CAUGHT: usize = 3;
/// Where a throw to a protected call's tag lands.
const K_THROWN: usize = 4;
/// Where an escape its guard left lands at a protected call's cleanup
/// (`Protect::unwound`), the escape kept in its resume record.
const K_UNWOUND: usize = 5;
/// `K_THEN` holds a call's continuation index, or a protected call's
/// `Protect` index plus one above this bit (`Continuations::protect`).
const K_PROTECT_SHIFT: u32 = 32;
/// In `K_THEN` below the shift, a `Protect::free_level` protect's bit: its
/// level (`count_level`) and its callee's frame (`call_window`) uncounted.
const K_FREE_LEVEL: usize = 1;
/// Where a continuation activation's call came back: which of its
/// `Protect`'s continuations runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Landing {
    Returned,
    Caught,
    Thrown,
    Unwound,
}
fn k_count(v: Value) -> usize {
    v.integer_value().expect("continuation count register") as usize
}
/// Registers used by a continuation activation with these count registers.
fn k_width(saved_n: Value, args_n: Value) -> usize {
    K_SAVED + k_count(saved_n) + k_count(args_n)
}
/// Where a handler continues after a Step, as plain data in two words, the
/// registers the current frame's: a step's argument vectors are owned and
/// dropped inside the non-inlined helpers below, never live across `next`
/// (which would retain a native frame per callback), and an orchestration
/// returns one (`orchestrate`, `continue_at` its continuation).
enum Continue<'x> {
    At(Pc<'x>),
    Poll(Pc<'x>),
    /// Poll at the instruction after this one.
    PollAfter(Pc<'x>),
    /// The instruction after this one.
    After(Pc<'x>),
    /// A normal return at the instruction (`t_return`).
    Return(Pc<'x>),
    Stop,
    /// `garbage-collect` at the instruction (`collect_explicit`).
    Collect(Pc<'x>),
    /// `romacs--collect-idle` at the instruction (`collect_idle`).
    CollectIdle(Pc<'x>),
    /// A reading generated primitive (`read_body`): at the instruction, the
    /// primitive on the ARGC arguments at register offset START.
    Read(Box<(Pc<'x>, Imm, usize, usize)>),
    /// A call retried at the instruction (`retry`): the function rooted at
    /// the frame's first index, the START and ARGC arguments, and whether
    /// the call came from a continuation's activation.
    Retry(Box<(Pc<'x>, RootFrame, (usize, usize), bool)>),
    /// The instruction, after a native call's queued writes (`watchers.rs`),
    /// its outcome published (`drained`). The other continuations drain for
    /// themselves: `polled`, `collect_explicit`, `collect_idle`, `route_escape`.
    Drain(Pc<'x>),
    /// The instruction after this one, once queued writes drain (`drained_after`).
    DrainAfter(Pc<'x>),
    /// A `Step::Park` laid out as the current continuation activation, its
    /// wait in `Engine::park` (`park_or_block`).
    Park,
}
// SAFETY: instruction addresses (`Pc`), immediates, a root frame and indices.
unsafe impl Plain for Continue<'_> {}
/// Dispatch TO in the current frame.
#[inline(always)]
fn continue_at(e: Eng<'_, '_>, to: Continue<'_>) -> Value {
    // The plain dispatches first, as a copy: `to` (whose boxed variants have
    // drop glue) is gone before the call, which then can be a sibling call.
    let hot = match to.hot() {
        Ok(hot) => hot,
        Err(to) => return continue_lent(e, to),
    };
    dispatch_hot(e, hot)
}
/// Dispatch a plain continuation target in the current frame.
#[inline(always)]
fn dispatch_hot(mut e: Eng<'_, '_>, hot: Hot<'_>) -> Value {
    let r = e.regs;
    // UNSAFE(dispatching a validated Pc or lowered entry in the current frame, the threaded calling convention)
    // SAFETY: a `Pc` names an instruction of this engine's code (`Pc::new`),
    // `Hot::Enter` reads the validated entry of `e.function`, and `e.regs` is the frame it runs in.
    unsafe {
        match hot {
            Hot::At(pc) => next(e, r, pc.get()),
            Hot::Poll(pc) => poll_resume(e, pc),
            Hot::PollAfter(pc) => poll_resume(e, Pc::new(pc.get().add(1))),
            Hot::After(pc) => next(e, r, pc.get().add(1)),
            Hot::Return(pc) => audited::t_return(e, r, pc.get()),
            Hot::Enter => {
                let Some(code) = e.code.get(e.function).filter(|c| !c.is_none()) else {
                    return fail(&mut e, "unlowered function entry");
                };
                let pc = code.entry();
                if e.budget < 0 { poll_resume(e, Pc::new(pc)) } else { next(e, r, pc) }
            }
            Hot::Stop => Value::UNBOUND,
        }
    }
}
/// The continuations `continue_at` dispatches in place.
#[derive(Clone, Copy)]
enum Hot<'x> {
    At(Pc<'x>),
    Poll(Pc<'x>),
    PollAfter(Pc<'x>),
    After(Pc<'x>),
    Return(Pc<'x>),
    Enter,
    Stop,
}
impl<'x> Continue<'x> {
    /// The dispatch made in place, or the lend this is.
    #[inline(always)]
    fn hot(self) -> std::result::Result<Hot<'x>, Self> {
        Ok(match self {
            Continue::At(pc) => Hot::At(pc),
            Continue::Poll(pc) => Hot::Poll(pc),
            Continue::PollAfter(pc) => Hot::PollAfter(pc),
            Continue::After(pc) => Hot::After(pc),
            Continue::Return(pc) => Hot::Return(pc),
            Continue::Stop => Hot::Stop,
            to => return Err(to),
        })
    }
}
/// The continuations that are lends: collections, a reader body, and a call
/// retried after a load or a lambda list's compile.
#[cold]
#[inline(never)]
fn continue_lent(e: Eng<'_, '_>, to: Continue<'_>) -> Value {
    match to {
        Continue::Collect(pc) => orchestrate(e, pc, collect_explicit, continue_at),
        Continue::CollectIdle(pc) => orchestrate(e, pc, collect_idle, continue_at),
        Continue::Read(read) => orchestrate(e, read, read_body, continue_at),
        Continue::Retry(retry) => retry_call(e, retry),
        Continue::Drain(pc) => orchestrate(e, pc, drained, continue_at),
        Continue::DrainAfter(pc) => orchestrate(e, pc, drained_after, continue_at),
        Continue::Park => park_or_block(e),
        to => continue_at(e, to),
    }
}
/// Record a park site when the engine may park; false means the run stops now
/// (kept out of line so `WaitRecord`'s stack temporary does not inhibit
/// `park_or_block`'s tail dispatch).
#[inline(never)]
fn should_block_parked(e: &mut Engine<'_>) -> bool {
    if e.vm.may_park() {
        let Some(site) = e.vm.turn_blocks_at() else { return false };
        e.park = e.park.take().map(|wait| wait.at(site));
    }
    true
}
/// A `Step::Park`: the engine stops for its turn to wait off the native
/// stack where it may (`Vm::may_park`, `park_exit`), else it waits here and
/// its continuation runs on what woke it.
#[cold]
#[inline(never)]
fn park_or_block(mut e: Eng<'_, '_>) -> Value {
    if !should_block_parked(&mut e) {
        return Value::UNBOUND;
    }
    orchestrate(e, (), block_parked, continue_at)
}
/// The wait a parked step blocks on in place, its continuation (`K_CODE[1]`)
/// then run on what woke it. As around a reading primitive's body
/// (`read_body`): an escape the wait left is this engine's.
#[inline(never)]
fn block_parked<'b>(mut m: Orch<'_, 'b, '_>, mut gc: Gc<'_, 'b>, (): ()) -> Continue<'static> {
    let saved_depth = m.leaf((), |e, ()| {
        e.vm.mutator.propagated_escape = None;
        e.vm.mutator.propagated_escape_hooked = false;
        e.vm.mutator.propagated_eval_depth = None;
        e.swap_eval_depth()
    });
    let woke = lend::block_engine(&mut m, gc.by_ref());
    m.leaf((woke, saved_depth), |e, (woke, saved_depth)| {
        e.vm.mutator.eval_depth = saved_depth;
        e.fatal_image_failure |= e.vm.mutator.execution_fatal;
        e.code.resize_with(e.vm.functions.len(), Code::none);
        if let Some(escape) = e.vm.mutator.propagated_escape.take() {
            e.escape = Some(escape);
            e.escape_hooked = std::mem::take(&mut e.vm.mutator.propagated_escape_hooked);
            e.failed_eval_depth = e.vm.mutator.propagated_eval_depth.take();
            return Continue::Stop;
        }
        let value = crate::park::woke_value(e.vm, woke);
        e.set_reg(K_RES, value);
        step_at(e, Pc::k_resume(e))
    })
}
/// A native call's queued writes, then the instruction.
#[inline(never)]
fn drained<'x, 'b>(mut m: Orch<'_, 'b, '_>, mut gc: Gc<'_, 'b>, pc: Pc<'x>) -> Continue<'x> {
    if drain_writes(&mut m, gc.by_ref()) { Continue::At(pc) } else { Continue::Stop }
}
/// A native call's queued writes, then the instruction after PC.
#[inline(never)]
fn drained_after<'x, 'b>(mut m: Orch<'_, 'b, '_>, mut gc: Gc<'_, 'b>, pc: Pc<'x>) -> Continue<'x> {
    if drain_writes(&mut m, gc.by_ref()) { Continue::After(pc) } else { Continue::Stop }
}
/// The writes the native call that just returned queued, in order, each a lend
/// (`watchers.rs`). The call's outcome is already in registers, handler storage
/// or `e.escape`. Whether all were made: a watcher's escape replaces any pending
/// one and drops the rest, as it would have ended the call first.
#[inline]
fn drain_writes<'b>(m: &mut Orch<'_, 'b, '_>, gc: Gc<'_, 'b>) -> bool {
    m.leaf((), |e, ()| e.vm.mutator.deferred_writes.is_empty()) || make_queued_writes(m, gc)
}
#[cold]
#[inline(never)]
fn make_queued_writes<'b>(m: &mut Orch<'_, 'b, '_>, mut gc: Gc<'_, 'b>) -> bool {
    let Some((frame, writes)) = m.leaf((), |e, ()| e.vm.take_deferred()) else { return true };
    let made = (0..writes).all(|i| lend::deferred_write(m, gc.by_ref(), (&frame, i), (), write_made));
    m.leaf(frame, |e, frame| e.vm.drop_frame(frame));
    made
}
fn write_made(e: &mut Engine<'_>, (): (), outcome: std::result::Result<(), prim::Fault>) -> bool {
    let Err(fault) = outcome else { return true };
    if let Some(escape) = e.vm.mutator.propagated_escape.take() {
        e.escape = Some(escape);
        e.escape_hooked = std::mem::take(&mut e.vm.mutator.propagated_escape_hooked);
        e.failed_eval_depth = e.vm.mutator.propagated_eval_depth.take();
    } else {
        let (condition, data) = e.vm.fault(fault);
        e.escape = Some(Escape::Signal(condition, data));
    }
    false
}
/// The instruction after PC, once queued writes drain (`watchers.rs`).
#[cold]
#[inline(never)]
fn drain_after(e: Eng<'_, '_>, pc: Pc<'_>) -> Value {
    continue_lent(e, Continue::DrainAfter(pc))
}
/// Call FUNCTION (the frame's first value) again from the instruction, as the
/// call site or the continuation would have.
#[inline(never)]
fn retry_call(mut e: Eng<'_, '_>, retry: Box<(Pc<'_>, RootFrame, (usize, usize), bool)>) -> Value {
    let (pc, function, (start, argc), t2) = retry_target(&mut e, retry);
    if t2 { t2_dispatch(e, pc, function, start, argc) } else { invoke_full(e, pc, function, start, argc) }
}
/// RETRY's call, its frame released: out of line, so the box and the frame
/// are gone before `retry_call`'s dispatch.
#[inline(never)]
#[expect(clippy::boxed_local, reason = "a one-word handoff keeps `retry_call`'s frame free for its sibling call")]
fn retry_target<'x>(e: &mut Engine<'_>, retry: Box<(Pc<'x>, RootFrame, (usize, usize), bool)>) -> (Pc<'x>, Value, (usize, usize), bool) {
    let (pc, frame, call, t2) = *retry;
    let function = e.vm.rooted(&frame, 0);
    e.vm.drop_frame(frame);
    (pc, function, call, t2)
}
/// Enter a generated primitive from a call site (a caller's instruction or
/// `K_CODE[0]`, when the callback is itself a generated primitive).
#[cold]
#[inline(never)]
fn enter_generated(mut e: Eng<'_, '_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) -> Value {
    let to = generated_step(&mut e, pc, target, start, argc);
    continue_at(e, to)
}
#[inline(never)]
fn generated_step<'x>(e: &mut Engine<'_>, pc: Pc<'x>, target: Value, start: usize, argc: usize) -> Continue<'x> {
    enter_native::<false>(e, pc, target, start, argc);
    let base = e.frame_base();
    // A reading primitive runs Lisp: a lend, which the dispatch makes.
    if matches!(prim::generated(target), Some(prim::PrimDesc { body: prim::Body::Reader(_), .. })) {
        return Continue::Read(Box::new((pc, Imm::new(e.vm, target).expect("a primitive"), base + start, argc)));
    }
    // A leaf that runs Lisp (`Vm::leaf_lisp`: `eval`'s expansion, a
    // watcher) nests at this engine's depth, as a lend does: published
    // for the call, the old one back after it.
    let saved_depth = e.swap_eval_depth();
    let step = {
        let _native = crate::stall_sample::NativeGuard::enter(target.0);
        e.vm.call_generated(target, base + start, argc)
    };
    e.vm.mutator.eval_depth = saved_depth;
    // A poll the call asked for (`Vm::poll_requested`) is `leave_native`'s,
    // which every way out of the step reaches: its value, a collection, an
    // escape (`route_escape`), or a call step's last continuation.
    take_step(e, pc, target, step)
}
/// A reading generated primitive (`read`, `read-from-string`): its body
/// runs with this engine's code suspended and its registers in place, as
/// the reader may call Lisp; its step then continues the call.
#[inline(never)]
#[expect(clippy::boxed_local, reason = "an orchestration's input fits two words (`orchestrate`), so its caller keeps its sibling calls")]
fn read_body<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, read: Box<(Pc<'x>, Imm, usize, usize)>) -> Continue<'x> {
    let (pc, target, start, argc) = *read;
    let saved_depth = m.leaf((), |e, ()| {
        e.vm.mutator.propagated_escape = None;
        e.vm.mutator.propagated_escape_hooked = false;
        e.vm.mutator.propagated_eval_depth = None;
        e.swap_eval_depth()
    });
    lend::read(&mut m, gc.by_ref(), (target, start, argc), (pc, target, saved_depth), |e, (pc, target, saved_depth), step| {
        e.vm.mutator.eval_depth = saved_depth;
        e.fatal_image_failure |= e.vm.mutator.execution_fatal;
        e.code.resize_with(e.vm.functions.len(), Code::none);
        if let Some(escape) = e.vm.mutator.propagated_escape.take() {
            e.escape = Some(escape);
            e.escape_hooked = std::mem::take(&mut e.vm.mutator.propagated_escape_hooked);
            e.failed_eval_depth = e.vm.mutator.propagated_eval_depth.take();
            return Continue::Stop;
        }
        take_step(e, pc, target.get(), step)
    })
}
/// Act on a Step produced at `pc`: a call site, or `K_CODE[1]` when a
/// continuation ran in its own activation (which a further Call then reuses).
#[inline(never)]
fn take_step<'x>(
    e: &mut Engine<'_>,
    pc: Pc<'x>,
    target: Value,
    step: std::result::Result<prim::Step, Option<(Value, Value)>>,
) -> Continue<'x> {
    if !e.vm.request_code.released.is_empty() { release_requests(e); }
    // BOUND: what the step's body bound for the activation its call
    // opens (`Vm::bind_for_step`); a continuation's are in its own already.
    let (mut handlers, bound) = (None, std::mem::take(&mut e.vm.mutator.step_bound));
    let mut protected = None;
    let mut parking = None;
    let (f, args, then, saved) = match step {
        Err(Some((condition, data))) => {
            e.escape = Some(Escape::Signal(condition, data));
            return Continue::Stop;
        }
        // A watcher's escape, its handler search already done.
        Err(None) => {
            e.escape = e.vm.mutator.propagated_escape.take();
            e.escape_hooked = std::mem::take(&mut e.vm.mutator.propagated_escape_hooked);
            e.failed_eval_depth = e.vm.mutator.propagated_eval_depth.take();
            return Continue::Stop;
        }
        // Collections are lends, which the dispatch makes (`continue_at`).
        Ok(prim::Step::Collect) => {
            leave_native(e);
            return Continue::Collect(pc);
        }
        Ok(prim::Step::CollectIdle) => {
            leave_native(e);
            return Continue::CollectIdle(pc);
        }
        Ok(prim::Step::Safepoint) => {
            leave_native(e);
            e.set_reg(pc.a(), Value::NIL);
            return Continue::PollAfter(pc);
        }
        Ok(prim::Step::Done(value)) => {
            leave_native(e);
            if pc.is_k(1) && levelless(e.reg(K_THEN)) {
                count_level(e, true);
            }
            if pc.is_k(1) && e.controls.len() > e.controls_base
                && e.controls.last().is_some_and(|c| matches!(c.kind, ControlKind::HandlerBind { .. })) {
                let control = e.controls.pop().unwrap();
                release_control(e, &control);
            }
            // An unwound cleanup's end (`Protect::unwound`): its escape
            // goes on, as `Op::ResumeExit` resumes a protect region's.
            if pc.is_k(1) && e.controls.len() > e.controls_base
                && e.controls.last().is_some_and(Control::is_cleanup) {
                let Some(Control { kind: ControlKind::Resume { exit, diagnostic }, .. }) = e.controls.pop() else {
                    unreachable!("a cleanup's record resumes");
                };
                e.escape = Some(exit);
                e.escape_hooked = true;
                e.error = diagnostic;
                return Continue::Stop;
            }
            e.set_reg(pc.a(), value);
            return step_after(e, pc);
        }
        Ok(prim::Step::Call { f, args, then, saved }) => (f, args, then, saved),
        Ok(prim::Step::Protected { f, args, protect, saved }) => {
            protected = Some(protect);
            (f, args, protect.then, saved)
        }
        // Only a continuation may ask again (`resume_step`).
        Ok(prim::Step::Again { .. }) => {
            fail(e, "Step::Again outside a continuation");
            return Continue::Stop;
        }
        Ok(prim::Step::Handle { body, handlers: bindings }) => {
            handlers = Some(bindings);
            (body, Vec::new(), handler_bind_return as prim::Then, Vec::new())
        }
        // Laid out as a call of nothing: its continuation runs on what
        // woke it, written to `K_RES`.
        Ok(prim::Step::Park { wait, then, saved }) => {
            parking = Some(wait);
            (Value::NIL, Vec::new(), then, saved)
        }
    };
    let resuming = pc.is_k(1);
    debug_assert!(!(resuming && protected.is_some_and(|protect| protect.free_level)),
        "a free-level protect opens its own activation (`count_level`)");
    let base = e.frame_base();
    let offset = if resuming {
        base
    } else {
        if !depth_room(e) { return Continue::Stop; }
        let width = if pc.is_k(0) {
            // Current frame is a continuation activation, so its count registers hold fixnums.
            k_width(e.reg(K_SAVED_N), e.reg(K_ARGS_N))
        } else {
            e.vm.functions[e.function].regs.max(1)
        };
        base + width
    };
    // The layout goes at OFFSET, with `WINDOW` slots above it, as any window.
    let width = K_SAVED + saved.len() + args.len();
    let Some(need) = offset.checked_add(width).and_then(|end| end.checked_add(WINDOW)) else {
        fail(e, "register storage exhausted");
        return Continue::Stop;
    };
    if need > e.vm.mutator.stack.len() && grow_registers(e, e.regs, need).is_none() {
        fail(e, "register storage exhausted");
        return Continue::Stop;
    }
    if !resuming {
        e.vm.mutator_rest.frames.push(Frame {
            pc: pc.get().wrapping_add(1) as usize,
            regs: e.regs as usize,
            dest: pc.a() as u32,
            function: e.function as u32,
            dynamic: e.dynamic as u32,
            entry_dynamic: (e.vm.mutator.dynamic.len() - bound) as u32,
            controls_base: e.controls_base as u32,
            mark: e.native_mark.take().unwrap_or(NO_MARK) as u32,
        });
        e.call_flags &= !CF_NATIVE;
        e.controls_base = e.controls.len();
        e.regs = e.vm.mutator.stack.as_mut_ptr().wrapping_add(offset);
        e.function = K_FUNCTION;
        e.dynamic = e.vm.mutator.dynamic.len() - bound;
        if protected.is_some_and(|protect| protect.free_level) {
            count_level(e, false);
        }
    }
    let index = match protected {
        Some(protect) => ((e.vm.mutator_rest.continuations.protect_index(protect) + 1) << K_PROTECT_SHIFT)
            | (usize::from(protect.free_level) * K_FREE_LEVEL),
        None => e.vm.mutator_rest.continuations.index(then),
    };
    let count = |n: usize| Value::integer(n as i64).expect("register count");
    let header = [Value::NIL, count(index), f, count(saved.len()), count(args.len()), target];
    e.vm.mutator.stack[offset..offset + K_SAVED].copy_from_slice(&header);
    e.vm.mutator.stack[offset + K_SAVED..offset + K_SAVED + saved.len()].copy_from_slice(&saved);
    e.vm.mutator.stack[offset + K_SAVED + saved.len()..offset + width].copy_from_slice(&args);
    e.vm.mutator_rest.step_vecs.give(saved);
    e.vm.mutator_rest.step_vecs.give(args);
    e.raise_stack_used(offset + width);
    e.spread_end = 0;
    e.call_flags &= !CF_SPREAD;
    if let Some(handlers) = handlers {
        let mark = e.vm.mutator.signal_handlers.len();
        for (conditions, function) in handlers.into_iter().rev() {
            e.vm.mutator.signal_handlers.push(SignalHandler::Bind { conditions, function, group: mark });
        }
        e.controls.push(Control { kind: ControlKind::HandlerBind { mark },
            dest: 0, target: 0, dynamic: e.vm.mutator.dynamic.len(), registry: None });
    }
    if let Some(protect) = protected { protect_call(e, protect); }
    // Every Value of the request now lives in registers or traced handler storage.
    if let Some(wait) = parking {
        e.park = Some(*wait);
        return Continue::Park;
    }
    e.budget -= 1;
    if e.budget < 0 {
        Continue::Poll(Pc::k_call())
    } else {
        step_at(e, Pc::k_call())
    }
}
/// Where a step continues once its Values are in registers or handler storage:
/// PC, after any writes it queued.
#[inline]
fn step_at<'x>(e: &Engine<'_>, pc: Pc<'x>) -> Continue<'x> {
    if e.vm.mutator.deferred_writes.is_empty() { Continue::At(pc) } else { Continue::Drain(pc) }
}
/// Where a finished step continues: the instruction after PC, once queued writes drain.
#[inline]
fn step_after<'x>(e: &Engine<'_>, pc: Pc<'x>) -> Continue<'x> {
    if e.vm.mutator.deferred_writes.is_empty() { Continue::After(pc) } else { Continue::DrainAfter(pc) }
}
fn handler_bind_return(_: &mut prim::Leaf<'_>, value: Value, _: &[Value]) -> prim::Next {
    Ok(prim::Step::Done(value))
}

/// Run the continuation of the current activation on K_RES and its saved
/// registers, copied for the duration of a leaf call that cannot collect.
#[inline(never)]
fn resume_step(e: &mut Engine<'_>, landing: Landing) -> Continue<'static> {
    let mut result = e.reg(K_RES);
    let packed = k_count(e.reg(K_THEN));
    let then = match packed >> K_PROTECT_SHIFT {
        0 => e.vm.mutator_rest.continuations.get(packed),
        index => {
            // Every landing leaves the guard first: the continuation
            // runs outside it. An unwound one's guard went as its
            // escape passed, the escape now in the resume record.
            let protect = e.vm.mutator_rest.continuations.protect(index - 1);
            if let Landing::Unwound = landing {
                result = unwound_outcome(e);
                protect.unwound.expect("an unwound landing's cleanup")
            } else {
                unprotect(e);
                match landing {
                    Landing::Returned => protect.then,
                    Landing::Caught => protect.caught,
                    Landing::Thrown | Landing::Unwound => protect.thrown,
                }
            }
        }
    };
    let n = k_count(e.reg(K_SAVED_N));
    // Copied off the register stack, which the continuation may widen; on
    // the native stack for the common counts, as a primitive's arguments
    // are (`Vm::call_generated`).
    let mut small = [Value::NIL; 16];
    let heap;
    let saved: &[Value] = if n <= small.len() {
        small[..n].copy_from_slice(e.regs_slice(K_SAVED, n));
        &small[..n]
    } else {
        heap = e.regs_slice(K_SAVED, n).to_vec();
        &heap
    };
    let prim = e.reg(K_PRIM);
    let step = {
        let _native = crate::stall_sample::NativeGuard::enter(prim.0);
        e.vm.resume_generated(then, result, saved)
    };
    match step {
        // The same call again, one saved register changed: the argument
        // registers, which no callee frame overlaps, stand as they are.
        // Not from a protected activation, whose condition case its
        // return took away.
        Ok(prim::Step::Again { f, register, value }) => {
            if packed >> K_PROTECT_SHIFT != 0 || register >= n {
                fail(e, "Step::Again from a protected activation or past its registers");
                return Continue::Stop;
            }
            e.set_reg(K_SAVED + register, value);
            e.set_reg(K_F, f);
            e.set_reg(K_RES, Value::NIL);
            // Then call K_F again, as a `Call` continues (`take_step`).
            e.spread_end = 0;
            e.call_flags &= !CF_SPREAD;
            e.budget -= 1;
            if e.budget < 0 { Continue::Poll(Pc::k_call()) } else { step_at(e, Pc::k_call()) }
        }
        step => take_step(e, Pc::k_resume(e), prim, step),
    }
}
/// Put the continuation activation now current under PROTECT's guard: a
/// signal its condition case catches lands at `K_CAUGHT` with `(condition
/// . data)` in `K_RES`, a throw to its tag at `K_THROWN` with the value
/// (`land`); any escape they leave at `K_UNWOUND` when it has a cleanup,
/// a protect region outside them.
#[inline(never)]
fn protect_call(e: &mut Engine<'_>, protect: &prim::Protect) {
    let dynamic = e.vm.mutator.dynamic.len();
    if protect.unwound.is_some() {
        e.controls.push(Control { kind: ControlKind::Protect { end: 0 }, dest: K_RES, target: K_UNWOUND, dynamic, registry: None });
    }
    let pushed = e.vm.push_guard(protect.guard);
    if let Some((registry, tag)) = pushed.catch {
        e.controls.push(Control { kind: ControlKind::Catch(tag), dest: K_RES, target: K_THROWN, dynamic, registry: Some(registry) });
    }
    if let Some((registry, choices)) = pushed.condition {
        e.controls.push(Control { kind: ControlKind::Condition(choices), dest: K_RES, target: K_CAUGHT, dynamic, registry: Some(registry) });
    }
    if let Some(mark) = pushed.bind {
        e.controls.push(Control { kind: ControlKind::HandlerBind { mark }, dest: 0, target: 0, dynamic, registry: None });
    }
}
/// Take what is left of the current continuation activation's guard away
/// (`protect_call`): all of it after a return, the catch after a caught
/// signal, nothing after a throw to the tag. A cleanup's resume record,
/// beneath a call its cleanup protected, stays for the cleanup's end.
fn unprotect(e: &mut Engine<'_>) {
    while e.controls.len() > e.controls_base && !e.controls.last().is_some_and(Control::is_cleanup) {
        let control = e.controls.pop().expect("a guard's control");
        release_control(e, &control);
    }
}
/// The outcome of the escape an unwound cleanup runs for, from the resume
/// record its landing pushed (`Protect::unwound`).
fn unwound_outcome(e: &mut Engine<'_>) -> Value {
    let Some(Control { kind: ControlKind::Resume { exit, .. }, .. }) = e.controls.last() else {
        unreachable!("an unwound landing keeps its escape");
    };
    e.vm.exit_outcome(exit)
}
/// `K_CODE[0]`: call K_F on the argument registers.
#[cfg_attr(not(test), expect(unused_mut, reason = "test counter writes e.vm.test_stats.k_entry_hits"))]
fn t2_call(mut e: Eng<'_, '_>, _r: *mut Value, raw_pc: *const Inst) -> Value {
    let pc = Pc::k_call();
    debug_assert!(std::ptr::eq(raw_pc, pc.get()), "t2_call runs only at K_CODE[0]");
    let _ = raw_pc;
    let saved = k_count(e.reg(K_SAVED_N));
    let argc = k_count(e.reg(K_ARGS_N));
    let target = e.reg(K_F);
    if let Some((slot, entry)) = remembered_slot(&e, target) {
        match entry.target {
            SymbolTarget::Leaf(leaf) if entry.simple_arity == SYMBOL_LEAF_ENTRY + argc => {
                crate::stall_sample::set_leaf(e.vm.slots[slot].function.0);
                return leaf_call(e, pc, leaf, K_SAVED + saved, argc);
            }
            SymbolTarget::Closure(function) => {
                #[cfg(test)]
                { e.vm.test_stats.k_entry_hits += 1; }
                let closure = e.vm.slots[slot].function;
                let width = K_SAVED + saved + argc;
                return enter_closure(e, pc, closure, function, entry.simple_arity, width, K_SAVED + saved, argc);
            }
            _ => {}
        }
    }
    t2_dispatch(e, pc, target, K_SAVED + saved, argc)
}
/// What a `SymbolEntry` remembers for a symbol's cell, without keeping a `Value`.
#[derive(Clone, Copy, Default)]
enum SymbolTarget {
    #[default]
    None,
    Closure(usize),
    Leaf(prim::LeafBody),
}
/// A symbol's resolution, remembered so the next call through it is one
/// step: SLOT's own cell, no alias, macro or private obarray's symbol
/// (`remember_symbol`'s terms), held what it resolved to at WORLD_VERSION;
/// every function cell write advances the version, and a hit reads the
/// cell again. Plain data alone, so it holds no Value across a lend.
#[derive(Clone, Copy, Default)]
struct SymbolEntry {
    slot: usize,
    world_version: u64,
    simple_arity: usize,
    target: SymbolTarget,
}
/// The `SymbolEntry`s an engine keeps: two for the symbols whose slot is
/// the same modulo `SYMBOL_ENTRIES / 2`, so two that meet there both stay,
/// as a hook's two members or an apply and the function it applies do.
const SYMBOL_ENTRIES: usize = 16;
/// The slot of the symbol TARGET and its `SymbolEntry` when its resolution
/// is remembered.
#[inline(always)]
fn remembered_slot(e: &Engine<'_>, target: Value) -> Option<(usize, SymbolEntry)> {
    let slot = target.index_if(7)?.checked_sub(1)?;
    let set = slot % (SYMBOL_ENTRIES / 2) * 2;
    let current = |entry: &SymbolEntry| entry.slot == slot && entry.world_version == e.vm.world_version;
    e.symbol_entries[set..set + 2].iter().find(|entry| current(entry)).map(|&entry| (slot, entry))
}
/// Remember a continuation call's generated leaf in `SymbolEntry` and return
/// its `LeafBody`. Out of line to keep `t2_dispatch` free of escaping locals.
#[inline(never)]
fn t2_remember_leaf(e: &mut Engine<'_>, function: Value, target: Value, argc: usize) -> Option<prim::LeafBody> {
    let leaf = prim::generated(target).and_then(|d| prim::site_leaf(d, argc))?;
    if symbol_entry(function) && !e.vm.profiler.next_call {
        remember_symbol_entry(e, function, target, SymbolTarget::Leaf(leaf), SYMBOL_LEAF_ENTRY + argc);
    }
    Some(leaf)
}
/// TARGET with its symbol function indirections followed: a remembered
/// symbol's cell, else `t2_resolve`'s walk, remembered for the next call.
/// `None` after recording the fault.
#[inline(always)]
fn resolve_function(e: &mut Engine<'_>, target: Value) -> Option<Value> {
    if !symbol_entry(target) {
        return Some(target);
    }
    let Some((slot, _)) = remembered_slot(e, target) else {
        return resolve_and_remember(e, target);
    };
    #[cfg(test)]
    {
        e.vm.test_stats.symbol_entry_hits += 1;
    }
    e.vm.slots.get(slot).map(|cell| cell.function)
}
/// `t2_resolve`, its answer remembered (`SymbolEntry`).
#[inline(never)]
fn resolve_and_remember(e: &mut Engine<'_>, target: Value) -> Option<Value> {
    let resolved = t2_resolve(e, target)?;
    remember_symbol_entry(e, target, resolved, SymbolTarget::None, 0);
    Some(resolved)
}
/// Remember that SYMBOL's own cell holds RESOLVED with TARGET and SIMPLE_ARITY
/// (`SymbolEntry`). Out of line, so its caller's dispatch stays a tail call.
#[inline(never)]
fn remember_symbol_entry(e: &mut Engine<'_>, symbol: Value, resolved: Value, target: SymbolTarget, simple_arity: usize) {
    let Some(slot) = symbol.index_if(7).and_then(|i| i.checked_sub(1)) else { return };
    if e.vm.slots.get(slot).is_none_or(|cell| cell.function != resolved || cell.is_macro || cell.home.reclaimable()) {
        return;
    }
    // The set's newer entry, unless it is SLOT's own, becomes its older.
    let set = slot % (SYMBOL_ENTRIES / 2) * 2;
    if e.symbol_entries[set].slot != slot {
        e.symbol_entries[set + 1] = e.symbol_entries[set];
    }
    e.symbol_entries[set] = SymbolEntry { slot, world_version: e.vm.world_version, simple_arity, target };
}
/// `K_CODE[1]`: run the continuation on `K_RES` and the saved registers;
/// `K_CODE[3]` (`K_CAUGHT`): run a protected call's `caught` continuation
/// on the caught `(condition . data)` in `K_RES`, where its signal landed;
/// `K_CODE[4]` (`K_THROWN`): its `thrown` on the value thrown to its tag;
/// `K_CODE[5]` (`K_UNWOUND`): its `unwound` on the escape's outcome.
fn t2_resume(mut e: Eng<'_, '_>, _r: *mut Value, pc: *const Inst) -> Value {
    let at = |index: usize| std::ptr::eq(pc, std::ptr::from_ref(&K_CODE[index]));
    let landing = if at(K_CAUGHT) {
        Landing::Caught
    } else if at(K_THROWN) {
        Landing::Thrown
    } else if at(K_UNWOUND) {
        Landing::Unwound
    } else {
        Landing::Returned
    };
    let to = resume_step(&mut e, landing);
    continue_at(e, to)
}
/// Ordinary call semantics from the continuation activation. It mirrors
/// `invoke_full` but never touches the site caches, and places a callee frame
/// after the activation's own registers rather than the caller function's.
#[cold]
#[inline(never)]
fn t2_dispatch(mut e: Eng<'_, '_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) -> Value {
    let function = e.vm.sympos_bare(target);
    let Some(target) = resolve_function(&mut e, function) else { return Value::UNBOUND; };
    // A closure is neither an autoload nor a lambda list, `lend_target`'s
    // two cases, both conses.
    if target.tag_is(4) { return t2_enter_closure(e, pc, target, start, argc); }
    if target.tag_is(3) {
        match lend_target(&mut e, pc, (function, target), (start, argc), true) {
            Slow::Autoload(retry) => return orchestrate(e, retry, autoload_call, continue_at),
            Slow::Lambda(retry) => return orchestrate(e, retry, lambda_call, continue_at),
            Slow::Raise(raised) => return orchestrate(e, raised, lambda_list_raise, continue_at),
            Slow::Done => {}
        }
    }
    if prim::generated(target).is_some() {
        // Only ordinary continuation calls (callee in `K_F`, args in the `K_F`
        // window, nothing watching) may enter `leaf_call`; watched or spread
        // calls (`apply` via `run-hook-wrapped`) go straight to `enter_generated`.
        if (e.call_flags | e.vm.call_flags) == 0 && e.vm.tracking.is_none() {
            debug_assert_eq!(function, e.reg(K_F));
            if let Some(leaf) = t2_remember_leaf(&mut e, function, target, argc) {
                crate::stall_sample::set_leaf(target.0);
                return leaf_call(e, pc, leaf, start, argc);
            }
        }
        return enter_generated(e, pc, target, start, argc);
    }
    if !target.tag_is(6) { return raise_uncallable(&mut e, function, target); }
    let Some(p) = prim::legacy(target) else { return fail(&mut e, "invalid primitive reference"); };
    let base = e.frame_base();
    match p {
        Primitive::Apply => {
            enter_native::<true>(&mut e, pc, Value::reference(Primitive::Apply as usize, 6), start, argc);
            // A continuation's callee starts after its own layout.
            let at = base + k_width(e.reg(K_SAVED_N), e.reg(K_ARGS_N));
            let regs = e.regs;
            let (r, offset) = t2_prepare_apply(&mut e, regs, base + start, argc, at);
            if r.is_null() { return Value::UNBOUND; }
            let (target, count) = (e.apply_function.expect("the spread's function"), e.spread_end - offset);
            t2_dispatch(e, pc, target, offset - base, count)
        }
        // These use neither the site caches nor the caller's width.
        Primitive::Throw | Primitive::Signal | Primitive::Load | Primitive::Require | Primitive::Eval | Primitive::Macroexpand | Primitive::AutoloadDoLoad | Primitive::ReadHostEvent | Primitive::FormatModeLine | Primitive::MakeInterpretedClosure | Primitive::EvalToplevel => {
            invoke_full(e, pc, target, start, argc)
        }
        _ => {
            enter_native::<false>(&mut e, pc, target, start, argc);
            let Some(value) = measured_primitive_value(&mut e, p, base + start, argc, crate::prim_call::legacy_call(p)) else { return Value::UNBOUND; };
            leave_native(&mut e);
            e.set_reg(pc.a(), value);
            if e.vm.mutator.deferred_writes.is_empty() { continue_at(e, Continue::After(pc)) } else { drain_after(e, pc) }
        }
    }
}
// t2_dispatch must stay free of address-taken locals: one escaping alloca stops
// LLVM marking any of its calls `tail`, so every callback through it would keep
// a native frame. Without LTO, as under the gate profile, `HashSet::contains`
// is not inlined and takes `&slot`. The helpers below keep that scratch, and
// the prepare_apply Result with its error drop, out of the dispatching frame.
/// Whether TARGET is a symbol a call site may remember (`remember_symbol`).
#[inline]
fn symbol_entry(target: Value) -> bool {
    target.tag_is(7) && target != Value::UNBOUND
}
/// Remember at the generic call SITE (`Op::Call`) that SYMBOL's function is
/// CLOSURE, so `invoke` enters it without resolving SYMBOL again for as long
/// as no function cell is written: every write advances `world_version`
/// (`Vm::define_function`), and the site's entry then misses. Only where the
/// site already enters CLOSURE's function, and SYMBOL's own cell holds
/// CLOSURE: an alias, a macro and an autoload are resolved on every call. A
/// symbol of a private obarray is not remembered: the entry is traced, and
/// would keep a symbol alive that the collector may reclaim. The call still
/// names SYMBOL in the backtrace, read from its register (`trace_call`).
#[inline(never)]
fn remember_symbol(e: &mut Engine<'_>, site: usize, symbol: Value, closure: Value) {
    let Some(function) = closure.index_if(4).and_then(|i| e.vm.closures.get(i)).map(|closure| closure.function) else { return };
    let Some(&entry) = e.entries.get(site) else { return };
    if !matches!(entry.cached, EntryTarget::Lowered(cached) if cached == function) {
        return;
    }
    let Some(slot) = symbol.index_if(7).and_then(|i| i.checked_sub(1)) else { return };
    if e.vm.slots.get(slot).is_none_or(|cell| cell.function != closure || cell.is_macro || cell.home.reclaimable()) {
        return;
    }
    e.entries[site].target = symbol;
    e.entries[site].world_version = e.vm.world_version;
}
/// Remember at the generic call SITE that SYMBOL's function is the leaf
/// TARGET, which the site may run with ARGC arguments (`prim::site_leaf`), as
/// `remember_symbol` remembers a closure and on the same terms: a `funcall`
/// or `mapcar` of a primitive's symbol then calls its leaf without resolving
/// the symbol again. Returns the leaf body when remembered.
#[inline(never)]
fn remember_leaf(e: &mut Engine<'_>, site: usize, symbol: Value, target: Value, argc: usize) -> Option<prim::LeafBody> {
    let leaf = prim::generated(target).and_then(|d| prim::site_leaf(d, argc))?;
    let slot = symbol.index_if(7).and_then(|i| i.checked_sub(1))?;
    if e.vm.profiler.next_call
        || e.vm.slots.get(slot).is_none_or(|cell| cell.function != target || cell.is_macro || cell.home.reclaimable())
        || site >= e.entries.len()
    {
        return None;
    }
    e.inline_bodies[site] = None;
    e.entries[site] = EntryCache {
        world_version: e.vm.world_version,
        target: symbol,
        simple_arity: SYMBOL_LEAF_ENTRY + argc,
        cached: EntryTarget::Leaf(leaf),
    };
    Some(leaf)
}
/// Follow symbol function indirections; `None` after recording the fault.
#[inline(never)]
fn t2_resolve(e: &mut Engine<'_>, target: Value) -> Option<Value> {
    let mut target = target;
    let mut aliases = 0;
    while target.tag_is(7) && target != Value::UNBOUND {
        let slot = target.payload() as usize - 1;
        let Some(entry) = e.vm.slots.get(slot) else {
            fail(e, "invalid symbol");
            return None;
        };
        if entry.is_macro && !e.vm.mutator.expanding.contains(&slot) {
            fail(e, &format!("invalid function: macro {} is not callable", e.vm.symbol_names[slot]));
            return None;
        }
        target = e.vm.sympos_bare(entry.function);
        aliases += 1;
        if aliases > e.vm.slots.len() {
            fail(e, "cyclic function indirection");
            return None;
        }
    }
    Some(target)
}
/// Spread `apply`'s arguments at AT, the caller's end, where the callee's
/// window will start; `None` after recording the error. A spread the file
/// cannot hold grows it first, rebasing every activation (offsets are
/// unchanged), so the caller's registers move.
#[cold]
#[inline(never)]
/// R is the running engine's current frame (`Engine::regs`), holding the
/// registers the caller names.
fn t2_prepare_apply(
    e: &mut Engine<'_>,
    r: *mut Value,
    start: usize,
    argc: usize,
    at: usize,
) -> (*mut Value, usize) {
    // Two words, in registers: a wider result would come back through a
    // pointer into the caller's frame, which keeps `apply`'s dispatch from
    // being a tail call. The target goes to `apply_function`, the count is
    // `spread_end` less the offset; a null frame is a failure, set.
    let mut r = r;
    loop {
        match e.vm.prepare_apply(start, argc, at) {
            Ok(Ok((target, offset, count))) => {
                debug_assert!(offset + count > 0);
                e.raise_stack_used(offset + count);
                e.spread_end = offset + count;
                e.apply_function = Some(target);
                e.call_flags |= CF_SPREAD | CF_APPLY_FN;
                return (r, offset);
            }
            Ok(Err(need)) => {
                let Some(rebased) = grow_registers(e, r, need) else {
                    fail(e, "register storage overflow");
                    return (std::ptr::null_mut(), 0);
                };
                r = rebased;
            }
            Err(error) => {
                // A poll's escape behind the spread's text, raised as
                // `primitive_value` raises it.
                if error == crate::quit::ESCAPED && let Some(escape) = e.vm.mutator.propagated_escape.take() {
                    e.escape = Some(escape);
                    e.escape_hooked = std::mem::take(&mut e.vm.mutator.propagated_escape_hooked);
                    e.failed_eval_depth = e.vm.mutator.propagated_eval_depth.take();
                }
                e.error = Some(error);
                return (std::ptr::null_mut(), 0);
            }
        }
    }
}
/// A continuation's closure call: TARGET forced and lowered if need be, then
/// entered as `invoke` enters one, its frame after the activation; the
/// symbol the activation calls, `K_F`, remembered for the next (`SymbolEntry`)
/// when its cell holds TARGET.
#[inline(never)]
fn t2_enter_closure(mut e: Eng<'_, '_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) -> Value {
    let en: &mut Engine<'_> = &mut e;
    let Some(closure) = en.vm.closures.get(target.payload() as usize) else {
        return fail(en, "invalid closure reference");
    };
    let function = closure.function;
    // A lazy function's width is a placeholder until it is forced, so the
    // room is made after, once forcing and lowering have fixed it.
    // REENTRY(force_lazy, held): `lend::deferred`'s hold, a safe call of the facade
    if en.vm.functions[function].lazy.is_some() && !force_lazy(en, function) {
        return Value::UNBOUND;
    }
    if en.code.get(function).is_none_or(Code::is_none)
        && let Err(error) = lower_function(
            en.vm,
            &mut en.code,
            &mut en.entries,
            &mut en.inline_bodies,
            &mut en.free_entries,
            function,
        )
    {
        en.fatal_image_failure = true;
        en.error = Some(error);
        return Value::UNBOUND;
    }
    let simple_arity = simple_arity(&en.vm.functions[function]);
    let k_f = en.reg(K_F);
    remember_symbol_entry(en, k_f, target, SymbolTarget::Closure(function), simple_arity);
    let width = k_width(en.reg(K_SAVED_N), en.reg(K_ARGS_N));
    enter_closure(e, pc, target, function, simple_arity, width, start, argc)
}
// Resolve the ordinary primitive family once per call site. Each cached call
// enters its Rust kernel directly instead of walking Vm::primitive's chain.
pub(crate) fn primitive_target(p: Primitive) -> PrimitiveCall {
    use Primitive::*;
    match p {
        ClosureMetadata | ClosureDocument | MakeInterpretedClosure => Vm::interpreted_closure_primitive,
        // Their own entry, which raises a poll's escape (`primitive_value`).
        DeepEqual => |vm, p, start, n| vm.inside_quit_scope(|vm| vm.eval_data_primitive(p, start, n)),
        // Granting their quit scope at their first chunk boundary
        // (`Vm::kernel_poll`), as Nreverse below.
        Append => |vm, _, start, n| vm.append_values::<true>(start, n),
        Min => |vm, _, start, n| vm.min_max::<true>(start, n, std::cmp::Ordering::Less),
        Max => |vm, _, start, n| vm.min_max::<true>(start, n, std::cmp::Ordering::Greater),
        TempBuffer | GetBuffer | SwitchToBuffer | EmacsLispMode | MenuBarMode
        | ForceModeLineUpdate | LocateLibrary | Daemonp | DaemonInitialized => {
            Vm::eval_buffer_primitive
        }
        p if (p as usize) >= SymbolValue as usize => Vm::variable_primitive,
        MakeObsolete | MakeObsoleteVariable | SetAdvertisedCallingConvention => {
            Vm::metadata_primitive
        }
        Fset => Vm::bootstrap_primitive,
        Consp | CarSafe | Symbolp | Integerp | Fixnump | Bignump => Vm::surface_primitive,
        // Never invoked: `primitive_value` routes these through their signal adapter.
        p if hash::is_hash_primitive(p) => Vm::hash_primitive_result,
        p if regexp::is_regexp_primitive(p) => Vm::regexp_primitive_result,
        p if (p as usize) >= DefineKey as usize => Vm::keymap_primitive,
        p if (p as usize) >= DisplayDefineFace as usize => Vm::display_primitive,
        Add => Vm::add_primitive,
        Sub | Mul | Div | Abs | Less | Equal | Inc | Dec => Vm::numeric_primitive,
        Vector | Aref | Aset => Vm::data_primitive,
        // A list's copy grants its quit scope at its first chunk boundary
        // (`Vm::kernel_poll`), as Nreverse below; nothing else here polls.
        CopySequence => |vm, p, start, n| if n == 1 && vm.mutator.stack[start].tag() == 3 { vm.copy_list::<true>(vm.mutator.stack[start]) } else { vm.data_primitive(p, start, n) },
        // Its own entry, granting its quit scope at its first chunk
        // boundary (`Vm::kernel_poll`): a shorter call never enters one.
        Nreverse => |vm, _, start, n| if n == 1 { vm.core_nreverse::<true>(vm.mutator.stack[start]) } else { Err("wrong primitive arity".into()) },
        EncodeUtf8 => |vm, _, start, n| if n == 1 { vm.string_as_unibyte::<true>(vm.mutator.stack[start]) } else { Err("wrong primitive arity".into()) },
        CacheStats | CacheClear | CacheEntries => |vm, p, _, n| vm.cache_primitive(p, n),
        ProcessLines => |vm, _, start, n| vm.process_lines(start, n),
        Format => |vm, _, start, n| vm.inside_quit_scope(|vm| vm.format_polled(start, n)),
        // Traversal and Message retain their ordinary arity/error adapter.
        Car | Cdr | Null | Eq | Memq | Assq | Nth | Setcar | Setcdr => {
            Vm::traversal_primitive
        }
        Message => Vm::primitive,
        // The other loader primitives never come here: the engine lends them
        // (`loader_body`). These two run no Lisp.
        Provide | Featurep => feature_call,
        Load | Require | Eval | Macroexpand | AutoloadDoLoad | ReadHostEvent | FormatModeLine | EvalToplevel => |_, _, _, _| {
            Err("a loader primitive is lent from its engine (`loader_body`), never called here".into())
        },
        Get | Put | RawPropertiesAt | GetCharProperty | BufferSubstring
        | InsertInherit | KillNew | CurrentKill | YankPart | YankFinalize | YankPropertyRun
        | YankFontLockFace | YankCategory | GetProperty => Vm::annotation_primitive,
        p if (List as usize..=Memq as usize).contains(&(p as usize)) => Vm::bootstrap_primitive,
        p if (p as usize) >= Insert as usize => Vm::buffer_primitive,
        _ => Vm::primitive,
    }
}
fn feature_call(vm: &mut Vm, p: Primitive, start: usize, argc: usize) -> Result<Value> {
    let args = vm.mutator.stack[start..start + argc].to_vec();
    vm.feature_primitive(p, &args)
}

/// Attribute the whole legacy primitive call on both dispatch paths,
/// including an error return.
#[inline]
fn measured_primitive_value(e: &mut Engine<'_>, p: Primitive, start: usize, argc: usize, desc: &crate::prim_call::CallDesc) -> Option<Value> {
    let _native = crate::stall_sample::NativeGuard::enter(Value::reference(p as usize, 6).0);
    crate::gap_probe::enter(e.vm, move || crate::legacy_primitive_name(p));
    let value = primitive_value(e, p, start, argc, desc);
    crate::gap_probe::exit(e.vm);
    value
}

// The Result out-pointer and diagnostic allocations stay in this non-threaded
// helper, so no escaped native stack address prevents the next tail dispatch.
#[inline(never)]
fn primitive_value(
    e: &mut Engine<'_>,
    p: Primitive,
    start: usize,
    argc: usize,
    desc: &crate::prim_call::CallDesc,
) -> Option<Value> {
    use crate::prim_call::Adapter;
    // `error` signals a typed condition. It must not travel the internal string
    // channel: `route_escape`'s text fallback classifies VM-raised faults by
    // their wording, so a user's message chose the condition -- `(error "x
    // required")` was caught as `wrong-type-argument` -- and the data was lost
    // because that fallback signals NIL. GNU `src/eval.c` `Ferror` signals
    // `Qerror` with the formatted message in the data list.
    //
    // Both dispatchers funnel through this adapter, so intercepting here covers
    // the threaded path and `Vm::primitive`. No collection can occur between the
    // allocations below: `list_value` only pushes, and collection is request
    // driven, the same sequencing `condition_call` and `hash_call` rely on.
    e.vm.bare_symbol_argument(p, start, argc);
    if desc.adapter == Adapter::DisplayError {
        if argc < 1 {
            e.error = Some("wrong primitive arity".into());
            return None;
        }
        let message = match e.vm.format_string(start, argc) {
            Ok(message) => message,
            Err(fault) => {
                e.error = Some(fault);
                return None;
            }
        };
        // Taken before the data list is built, for the unhandled-signal
        // diagnostic, which still reports the author's text.
        e.error = e.vm.source_string(message).ok().map(|s| s.to_owned());
        let condition = e.vm.intern("error");
        let data = e.vm.list_value(&[message]);
        e.escape = Some(Escape::Signal(condition, data));
        return None;
    }
    if matches!(desc.adapter, Adapter::Condition | Adapter::Hash | Adapter::Regexp) {
        let mut signal = None;
        let result = match desc.adapter {
            Adapter::Regexp => e.vm.regexp_call(p, start, argc, &mut e.error, &mut signal),
            Adapter::Hash => e.vm.hash_call(p, start, argc, &mut e.error, &mut signal),
            _ => e.vm.condition_call(p, start, argc, &mut e.error, &mut signal),
        };
        if let Some((condition, data)) = signal {
            e.escape = Some(Escape::Signal(condition, data));
        }
        return result;
    }
    match (desc.kernel)(e.vm, p, start, argc) {
        Ok(value) => Some(value),
        Err(error) => {
            // A `defvar` watcher's own signal travels behind the write's text,
            // as GNU's read-only error does with its object behind a frozen
            // write's (`frozen.rs`). A `set`, `makunbound` or
            // `defalias-fset-function` escape comes through the queue's drain
            // instead: this engine runs, so those writes wait for its
            // completion (`Vm::write_from_native`).
            if (p == Primitive::DefvarSetDefault || error == crate::frozen::READ_ONLY || error == crate::quit::ESCAPED)
                && let Some(escape) = e.vm.mutator.propagated_escape.take() {
                e.escape = Some(escape);
                e.escape_hooked = std::mem::take(&mut e.vm.mutator.propagated_escape_hooked);
                e.failed_eval_depth = e.vm.mutator.propagated_eval_depth.take();
            } else if let Some((condition, data)) = e.vm.primitive_condition(p, start, argc, &error) {
                e.escape = Some(Escape::Signal(condition, data));
            }
            e.error = Some(error);
            None
        }
    }
}
/// `EntryCache::simple_arity' of a leaf site, plus its argument count; the
/// leaf's body is in `function' (`prim::site_leaf').
const LEAF_ENTRY: usize = usize::MAX / 2;
/// `EntryCache::simple_arity' of a generic site that remembered its symbol's
/// leaf (`remember_leaf'), plus its argument count.
const SYMBOL_LEAF_ENTRY: usize = usize::MAX / 4;
/// `EntryCache::simple_arity' of a legacy primitive's site.
const PRIMITIVE_ENTRY: usize = usize::MAX - 1;
/// `EntryCache::simple_arity' of a generated primitive's site with no site
/// leaf (a T2 one, as `run-hook-with-args'): entered by `enter_generated'.
const GENERATED_ENTRY: usize = usize::MAX - 2;
/// `EntryCache::simple_arity' of a closure with captures, optionals or
/// `&rest': at a direct site whose entry is current, `direct' enters the
/// closure its symbol's cell holds by `enter_closure''s general path.
const GENERAL_ENTRY: usize = usize::MAX;
/// The world version a primitive site's entry is good for: the current one
/// where `direct' may trust it (a direct call of a symbol whose own cell holds
/// TARGET, no macro, no `debug-on-next-call'), else 0, when every call
/// resolves the symbol again. Any later function-cell write advances the
/// version (`Vm::define_function'), aliases' and advice's included.
/// DIRECT is whether the site is an `Op::Direct' of SLOT's symbol.
// Kept out of line on `resolve_entry`'s cold fill path.
#[inline(never)]
fn direct_site_version(vm: &Vm, direct: bool, slot: usize, target: Value) -> u64 {
    // SLOT, the instruction's `b`, names a slot only at an `Op::Direct`.
    let current = direct && { let cell = &vm.slots[slot]; cell.function == target && !cell.is_macro };
    if current && !vm.profiler.next_call {
        vm.world_version
    } else {
        0
    }
}
/// Resolve the primitive `Value` a `leaf_call` runs for cold paths
/// (`watched`, `gap_probe`, `leaf_failed`): `K_F` for `K_CODE[0]` (`inst::K_SITE`),
/// else `entries[site].target`, following any symbol cells.
#[cold]
#[inline(never)]
fn leaf_target(vm: &Vm, entries: &[EntryCache], site: usize, k_f: Value) -> Value {
    let mut v = if site == inst::K_SITE { k_f } else { entries[site].target };
    while v.tag_is(7) && v != Value::UNBOUND {
        v = vm.slots[v.payload() as usize - 1].function;
    }
    v
}
/// Run a site leaf on up to `LEAF_ARGUMENTS` values copied from the current
/// frame, keeping stack addresses out of dispatching callers.
#[inline(never)]
fn invoke_leaf_body(en: &mut Engine<'_>, pc: Pc<'_>, leaf: prim::LeafBody, start: usize, argc: usize) -> Value {
    let mut args = [Value::NIL; prim::LEAF_ARGUMENTS];
    args[..argc].copy_from_slice(en.regs_slice(start, argc));
    en.vm.mutator_rest.site_leaf = (pc.get() as usize, en.regs as usize);
    #[cfg(feature = "safepoint-gap-probe")]
    {
        let site = pc.site();
        let k_f = if site == inst::K_SITE { en.reg(K_F) } else { Value::NIL };
        let target = leaf_target(en.vm, &en.entries, site, k_f);
        crate::gap_probe::enter(en.vm, move || prim::generated(target).map_or("(site leaf)", |d| d.name));
    }
    let value = en.vm.leaf_value(leaf, &args[..argc], &mut en.leaf_fault);
    crate::gap_probe::exit(en.vm);
    crate::stall_sample::clear_leaf();
    en.vm.mutator_rest.site_leaf = (0, 0);
    value
}
/// A leaf through its site or continuation (`K_CODE[0]`): no activation unless
/// it fails, as nothing can see one while it runs. Whatever watches calls keeps
/// the full path. Five register arguments, for the reason `cached_primitive` gives.
fn leaf_call(mut e: Eng<'_, '_>, pc: Pc<'_>, leaf: prim::LeafBody, start: usize, argc: usize) -> Value {
    let en: &mut Engine<'_> = &mut e;
    if watched(en) {
        crate::stall_sample::clear_leaf();
        let site = pc.site();
        let k_f = if site == inst::K_SITE { en.reg(K_F) } else { Value::NIL };
        let target = leaf_target(en.vm, &en.entries, site, k_f);
        return enter_generated(e, pc, target, start, argc);
    }
    let value = invoke_leaf_body(en, pc, leaf, start, argc);
    if value == Value::UNBOUND && en.leaf_fault.is_some() {
        let site = pc.site();
        let k_f = if site == inst::K_SITE { en.reg(K_F) } else { Value::NIL };
        let target = leaf_target(en.vm, &en.entries, site, k_f);
        return leaf_failed(e, pc, target, start, argc);
    }
    if en.vm.poll_requested() && en.vm.may_collect(1) {
        en.budget = 0;
    }
    en.set_reg(pc.a(), value);
    if e.vm.mutator.deferred_writes.is_empty() { dispatch_hot(e, Hot::After(pc)) } else { drain_after(e, pc) }
}
/// The call a failed leaf made, recorded now: its arguments are where they
/// were, and the fault is reported once, as if the activation had been there.
#[cold]
#[inline(never)]
fn leaf_failed_step<'x>(e: &mut Engine<'_>, pc: Pc<'x>, target: Value, start: usize, argc: usize) -> Continue<'x> {
    enter_native::<false>(e, pc, target, start, argc);
    let fault = e.leaf_fault.take().expect("a failed leaf's fault");
    // The leaf read its arguments in place, where they still are.
    let args = e.regs_slice(start, argc).to_vec();
    let step = e.vm.leaf_step(fault, target, &args);
    take_step(e, pc, target, step)
}
fn leaf_failed(mut e: Eng<'_, '_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) -> Value {
    let to = leaf_failed_step(&mut e, pc, target, start, argc);
    continue_at(e, to)
}
/// Whether something watches calls: a pending `apply' or native frame, a
/// profiler, a startup observer or tracking. A call it watches records its
/// activation: `leaf_call' and a `NO_ACTIVATION' primitive take the full path.
#[inline(always)]
fn watched(e: &Engine<'_>) -> bool {
    ((e.call_flags & (CF_NATIVE | CF_APPLY_MARK)) | e.vm.call_flags) != 0 || e.vm.tracking.is_some()
}
/// A primitive through the site's entry cache, which holds its call. Six
/// register arguments: a seventh on the stack would stop every caller from
/// tail-calling it, so each funcall or apply of a primitive kept a frame.
fn cached_primitive(
    mut e: Eng<'_, '_>,
    pc: Pc<'_>,
    target: Value,
    desc: &'static crate::prim_call::CallDesc,
    start: usize,
    argc: usize,
) -> Value {
    let p = prim::legacy(target).expect("legacy primitive");
    let base = e.frame_base();
    // A `NO_ACTIVATION' primitive runs as `leaf_call' runs a leaf: no
    // frame unless it fails, when it is recorded before its fault is
    // raised, as if it had been there all along.
    if desc.flags & crate::prim_call::NO_ACTIVATION != 0 && !watched(&e) {
        e.vm.mutator_rest.site_leaf = (pc.get() as usize, e.regs as usize);
        let value = measured_primitive_value(&mut e, p, base + start, argc, desc);
        e.vm.mutator_rest.site_leaf = (0, 0);
        let Some(value) = value else {
            enter_native::<false>(&mut e, pc, target, start, argc);
            return Value::UNBOUND;
        };
        if e.vm.poll_requested() && e.vm.may_collect(1) {
            e.budget = 0;
        }
        e.set_reg(pc.a(), value);
        if e.vm.mutator.deferred_writes.is_empty() {
            return dispatch_hot(e, Hot::After(pc));
        }
        return drain_after(e, pc);
    }
    enter_native::<false>(&mut e, pc, target, start, argc);
    let Some(value) = measured_primitive_value(&mut e, p, base + start, argc, desc) else {
        return Value::UNBOUND;
    };
    leave_native(&mut e);
    e.set_reg(pc.a(), value);
    if e.vm.mutator.deferred_writes.is_empty() { dispatch_hot(e, Hot::After(pc)) } else { drain_after(e, pc) }
}
/// A call of a primitive that runs Lisp (`load`, `eval`, ...), as a lend;
/// the call resumes after it (`loader_body`).
#[cold]
fn primitive(mut e: Eng<'_, '_>, pc: Pc<'_>, target: Value, start: usize, argc: usize) -> Value {
    let en: &mut Engine<'_> = &mut e;
    enter_native::<false>(en, pc, target, start, argc);
    let base = en.frame_base();
    let p = prim::legacy(target).expect("legacy primitive");
    debug_assert!(
        matches!(p, Primitive::Load | Primitive::Require | Primitive::Eval | Primitive::Macroexpand | Primitive::AutoloadDoLoad | Primitive::ReadHostEvent | Primitive::FormatModeLine | Primitive::MakeInterpretedClosure | Primitive::EvalToplevel),
        "invoke_full sends only the primitives that run Lisp here"
    );
    // Fautoload_do_load returns FUNDEF itself unless it is an autoload:
    // `macroexpand-1` asks it of every head it expands, and none of
    // them needs the lend.
    if p == Primitive::AutoloadDoLoad && (1..=3).contains(&argc) {
        let fundef = en.vm.mutator.stack[base + start];
        if !en.vm.autoload_object(fundef) {
            leave_native(en);
            en.set_reg(pc.a(), fundef);
            if en.vm.mutator.deferred_writes.is_empty() {
                return continue_at(e, Continue::After(pc));
            }
            return drain_after(e, pc);
        }
    }
    orchestrate(e, (pc, Box::new((p, base + start, argc))), loader_body, continue_at)
}
/// Grow the engine's register file to at least NEED slots, doubling, and
/// rebase every frame pointer and `e.regs`, by their offsets in the file.
/// Nothing runs Lisp or allocates Lisp objects here, so no collection can
/// observe the move. Returns R rebased, or None when the size overflows. R
/// and every frame pointer are offsets into the file, so the rebase needs no
/// dereference.
#[cold]
#[inline(never)]
fn grow_registers(e: &mut Engine<'_>, r: *mut Value, need: usize) -> Option<*mut Value> {
    let size = need.max(e.vm.mutator.stack.len().checked_mul(2)?).checked_next_power_of_two()?;
    let old_base = e.vm.mutator.stack.as_ptr() as usize;
    let offset = |p: *mut Value| (p as usize).wrapping_sub(old_base) / std::mem::size_of::<Value>();
    let current = offset(r);
    let regs = offset(e.regs);
    let slot = |p: usize| p.wrapping_sub(old_base) / std::mem::size_of::<Value>();
    e.vm.mutator.stack.grow(size);
    e.sync_used_limit();
    let base = e.vm.mutator.stack.as_mut_ptr();
    // Only this engine's frames: those below `frames_base` are suspended
    // outer engines', in files growth does not move.
    let frames_base = e.frames_base;
    for frame in &mut e.vm.mutator_rest.frames[frames_base..] {
        frame.regs = base.wrapping_add(slot(frame.regs)) as usize;
    }
    e.regs = base.wrapping_add(regs);
    Some(base.wrapping_add(current))
}
/// R215: expand and compile a lazily held body before its first frame entry.
/// Macro expansion runs Lisp, so this engine is suspended, its collections
/// deferred (`lend::deferred`): callers may keep the callee and argument
/// indices across this. It runs on a file of its own, so the caller's
/// registers stay where they are. Returns false with the expansion's own
/// condition pending (GNU signals it when the call reaches the body).
#[cold]
#[inline(never)]
fn force_lazy(e: &mut Engine<'_>, function: usize) -> bool {
    {
        e.vm.mutator.execution_fatal = false;
        e.vm.mutator.propagated_escape = None;
        e.vm.mutator.propagated_eval_depth = None;
        let saved_depth = e.vm.mutator.eval_depth;
        e.vm.mutator.eval_depth = e.depth();
        let result = lend::deferred(e, function);
        e.vm.mutator.eval_depth = saved_depth;
        e.fatal_image_failure |= e.vm.mutator.execution_fatal;
        match result {
            Ok(()) => true,
            Err(error) => {
                if let Some(escape) = e.vm.mutator.propagated_escape.take() {
                    e.escape = Some(escape);
                    e.escape_hooked = std::mem::take(&mut e.vm.mutator.propagated_escape_hooked);
                    e.failed_eval_depth = e.vm.mutator.propagated_eval_depth.take();
                } else {
                    let message = e.vm.literal(&Form::String(error));
                    match message {
                        Ok(message) => {
                            raise(e, "error", &[message]);
                        }
                        Err(error) => e.error = Some(error),
                    }
                }
                false
            }
        }
    }
}
/// eval.c `Fautoload_do_load (FUNDEF, FUNCTION, Qnil)` for a call site, then
/// the call retried from FUNCTION (`goto retry'): FUNCTION and FUNDEF rooted
/// in the frame across the load.
#[inline(never)]
fn autoload_call<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, retry: Box<(Pc<'x>, RootFrame, (usize, usize), bool)>) -> Continue<'x> {
    let loaded = nested_then(&mut m, gc.by_ref(), Nested::Autoload(&retry.1), (), |_, (), _| {});
    retried(&mut m, loaded, retry)
}
/// The call RETRY names, when the run before it succeeded; else its frame
/// released and the run's escape pending.
fn retried<'x, 'a, 'b>(m: &mut Orch<'_, 'b, 'a>, ok: bool, retry: Box<(Pc<'x>, RootFrame, (usize, usize), bool)>) -> Continue<'x> {
    if ok {
        return Continue::Retry(retry);
    }
    let (_, frame, _, _) = *retry;
    m.leaf(frame, |e, frame| e.vm.drop_frame(frame));
    Continue::Stop
}
/// eval.c funcall_lambda of a `(lambda ARGS . BODY)' list: GNU interprets
/// it with dynamic binding (lexenv nil). VM2 evaluates the list in that
/// dialect, as `(function LIST)', and calls the closure, compiled once
/// while the list is unchanged (`Vm::lambda_list_closure'); the list itself
/// stays the function. The list is rooted in the frame, then its closure.
#[inline(never)]
fn lambda_call<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, retry: Box<(Pc<'x>, RootFrame, (usize, usize), bool)>) -> Continue<'x> {
    // Compiling the list is Romacs's own work, which GNU's interpreter does
    // not do: `debug-on-next-call' waits for the lambda's activation.
    m.leaf((), |e, ()| e.vm.profiler.held += 1);
    let compiled = nested_then(&mut m, gc.by_ref(), Nested::LambdaList(&retry.1), &retry.1, |e, frame, closure| e.vm.set_rooted(frame, 0, closure));
    m.leaf((), |e, ()| e.vm.profiler.held -= 1);
    retried(&mut m, compiled, retry)
}
/// specbind of SLOT to VALUE from compiled code or a call site: a protected
/// variable (most-positive-fixnum, enable-multibyte-characters, ...) is
/// setting-constant, else the binding is made; on failure a watcher's own
/// signal or a forwarded store fault is left pending. A trapped variable's
/// watchers may collect (`watched_write`), so VALUE is rooted across them
/// for the fault's data.
/// The value of SLOT's variable, void signalling as GNU's eval_sub does.
fn global_value(e: &mut Engine<'_>, slot: usize) -> Result<Value> {
    let v = e.vm.variable_value(slot)?;
    if v == Value::UNBOUND {
        raise(e, "void-variable", &[Value::reference(slot + 1, 7)]);
        return Err("unbound variable".into());
    }
    Ok(v)
}

/// Store directly when SLOT holds a writable plain variable. A plain
/// `let` saves the old value and leaves the current one in the slot.
#[inline(always)]
fn set_global_now(e: &mut Engine<'_>, slot: usize, value: Value) -> bool {
    if !matches!(e.vm.variable_redirects.get(slot), Some(Some(VariableRedirect::PlainWritable))) {
        return false;
    }
    e.vm.try_set_var(slot, value)
}

/// None leaves a watched write for `set_global_lent`.
#[cold]
fn set_global_checked(e: &mut Engine<'_>, slot: usize, reg: usize) -> Option<Result<()>> {
    if e.vm.protected_variable_slot(slot) {
        raise(e, "setting-constant", &[Value::reference(slot + 1, 7)]);
        return Some(Err("setting constant".into()));
    }
    if e.vm.variable_trapped(e.vm.indirect_variable(slot)) {
        return None;
    }
    let value = e.reg(reg);
    // REENTRY(set_variable_value, clean): only a variable no watcher hears gets here: it runs no Lisp
    let outcome = e.vm.set_variable_value(slot, value);
    let value = e.reg(reg);
    Some(write_failed(e, outcome, value))
}
/// A watched set of SLOT to register REG of the current frame, read again
/// after the watchers.
fn set_global_lent<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, slot: usize, reg: usize) -> Result<()> {
    lend::watched(m, gc, Write::Set(slot, reg), reg, |e, reg, outcome| {
        let value = e.reg(reg);
        write_failed(e, outcome, value)
    })
}
/// A variable write's failure: a variable watcher's own signal, else a
/// forwarded store fault on VALUE, pending.
fn write_failed(e: &mut Engine<'_>, outcome: Result<()>, value: Value) -> Result<()> {
    outcome.inspect_err(|error| {
        if let Some(escape) = e.vm.mutator.propagated_escape.take() {
            e.escape = Some(escape);
        } else if let Some((condition, data)) = e.vm.forwarded_condition(error, value) {
            e.escape = Some(Escape::Signal(condition, data));
        }
    })
}

/// A late binding's value, V its register's: its cell's, or V itself where
/// the binding was unboxed (no closure shares it).
#[inline(always)]
fn late_get(e: &Engine<'_>, v: Value) -> Value {
    if v.tag_is(5) { e.vm.read_capture_cell(v.payload() as usize) } else { v }
}
/// `late_get` in the current frame, bounds-checked: for orchestration.
fn late_value(e: &Engine<'_>, reg: usize) -> Value {
    let v = e.reg(reg);
    if v.tag_is(5) { e.vm.read_capture_cell(v.payload() as usize) } else { v }
}
/// `late_set` in the current frame, bounds-checked: for orchestration.
fn late_store(e: &mut Engine<'_>, reg: usize, value: Value) {
    let v = e.reg(reg);
    if v.tag_is(5) { e.vm.write_capture_cell(v.payload() as usize, value) } else { e.set_reg(reg, value) }
}
/// Set a late binding to VALUE, V its register's: its cell, or else the
/// register itself, which the caller writes when this answers false.
#[inline(always)]
fn late_set_cell(e: &mut Engine<'_>, v: Value, value: Value) -> bool {
    if v.tag_is(5) { e.vm.write_capture_cell(v.payload() as usize, value); true } else { false }
}

/// specbind of SLOT to VALUE from compiled code or a call site when no
/// watcher can run: a protected variable (most-positive-fixnum,
/// enable-multibyte-characters, ...) is setting-constant, else the binding
/// is made; on failure a forwarded store fault is left pending. None, with
/// nothing done, when the variable is watched (`bind_special`).
fn bind_special_now(e: &mut Engine<'_>, slot: usize, value: Value) -> Option<Result<()>> {
    if e.vm.protected_variable_slot(slot) {
        raise(e, "setting-constant", &[Value::reference(slot + 1, 7)]);
        return Some(Err("setting constant".into()));
    }
    if e.vm.variable_trapped(e.vm.indirect_variable(slot)) {
        return None;
    }
    // REENTRY(bind_variable, clean): only a variable no watcher hears gets here: it runs no Lisp
    let outcome = e.vm.bind_variable(slot, value);
    Some(write_failed(e, outcome, value))
}
/// specbind of SLOT to the value rooted in FRAME at I, from orchestration:
/// a watched variable's watchers may collect, and the value is read back
/// for a fault's data.
fn bind_special<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, slot: usize, frame: &RootFrame, i: usize) -> Result<()> {
    let now = m.leaf((slot, frame, i), |e, (slot, frame, i)| {
        let value = e.vm.rooted(frame, i);
        bind_special_now(e, slot, value)
    });
    now.unwrap_or_else(|| lend::watched(m, gc, Write::Bind(slot, frame, i), (frame, i), |e, (frame, i), outcome| {
        let value = e.vm.rooted(frame, i);
        write_failed(e, outcome, value)
    }))
}
/// A lambda list's failed walk: the bindings made before it failed,
/// then the condition and its data.
type LambdaListFailure = (Vec<(Value, Value)>, &'static str, Vec<Value>);
/// eval.c funcall_lambda's argument walk for a `(lambda ARGS . BODY)'
/// list called with ARGS. One parameter at a time it is checked, takes its
/// argument and is bound (dynamically: a list function has no lexenv). A
/// parameter that is not a symbol or a misplaced &optional or &rest is
/// invalid-function, binding nil, t or a keyword is setting-constant, and
/// a missing or excess argument is wrong-number-of-arguments, with the list
/// itself as the function datum. Returns the walk's failure, if any.
fn lambda_list_failure(vm: &mut Vm, list: Value, args: Vec<Value>) -> Option<LambdaListFailure> {
    let symbol = |vm: &mut Vm, name: &str| Value::reference(vm.slot(name) + 1, 7);
    let (and_rest, and_optional) = (symbol(vm, "&rest"), symbol(vm, "&optional"));
    let constant = |vm: &Vm, param: Value| param == Value::NIL || param == Value::TRUE || {
        let slot = param.index_if(7).map(|i| i - 1);
        slot.is_some_and(|slot| vm.symbol_names[slot].starts_with(':') && vm.names.get(&vm.symbol_names[slot]) == Some(&slot))
    };
    let (_, tail) = vm.cons_pair(list).ok()?;
    let (mut params, _) = vm.cons_pair(tail).ok()?;
    let argc = args.len();
    let invalid = Some(("invalid-function", vec![list]));
    let arity = Some(("wrong-number-of-arguments", vec![list, Value::integer(argc as i64).unwrap()]));
    let (mut bindings, mut optional, mut rest, mut previous_rest, mut i) = (vec![], false, false, false, 0);
    let failure = loop {
        let Ok((next, more)) = vm.cons_pair(params) else {
            break if params != Value::NIL || previous_rest { invalid } else if i < argc { arity } else { None };
        };
        if !next.tag_is(7) && next != Value::NIL && next != Value::TRUE { break invalid }
        if next == and_rest {
            if rest || previous_rest { break invalid }
            (rest, previous_rest) = (true, true);
        } else if next == and_optional {
            if optional || rest || previous_rest { break invalid }
            optional = true;
        } else {
            let arg = if rest { let all = vm.list_value(&args[i..]); i = argc; all }
                else if i < argc { i += 1; args[i - 1] }
                else if !optional { break arity }
                else { Value::NIL };
            if constant(vm, next) { break Some(("setting-constant", vec![next])) }
            bindings.push((next, arg));
            previous_rest = false;
        }
        params = more;
    };
    let (condition, data) = failure?;
    Some((bindings, condition, data))
}
/// Make a failed walk's bindings, with the caller's own argument objects,
/// then signal its condition; the handler's unwinding undoes the bindings,
/// so their variable watchers see the let and the unlet. The frame roots the
/// condition's DATA values, then each parameter and argument, read back
/// per binding while watchers run Lisp.
#[inline(never)]
#[expect(clippy::boxed_local, reason = "an orchestration's input fits two words (`orchestrate`), so its caller keeps its sibling calls")]
fn lambda_list_raise<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, failure: Box<(RootFrame, usize, usize, &'static str)>) -> Continue<'x> {
    let (frame, data, bindings, condition) = *failure;
    for k in 0..bindings {
        let at = data + 2 * k;
        let slot = m.leaf((&frame, at), |e, (frame, at)| e.vm.rooted(frame, at).index_if(7).map_or(0, |i| i - 1));
        if let Err(error) = bind_special(&mut m, gc.by_ref(), slot, &frame, at + 1) {
            m.leaf((frame, error), |e, (frame, error)| {
                e.vm.drop_frame(frame);
                if e.escape.is_none() { e.error = Some(error) }
            });
            return Continue::Stop;
        }
    }
    m.leaf((frame, data, condition), |e, (frame, data, condition)| {
        let values = e.vm.rooted_values(&frame)[..data].to_vec();
        e.vm.drop_frame(frame);
        raise(e, condition, &values);
    });
    Continue::Stop
}
/// A failed lambda list walk's values, rooted for `lambda_list_raise`.
fn lambda_list_frame(vm: &mut Vm, (bindings, condition, data): LambdaListFailure) -> Box<(RootFrame, usize, usize, &'static str)> {
    let values: Vec<Value> = data.iter().copied().chain(bindings.iter().flat_map(|&(param, arg)| [param, arg])).collect();
    Box::new((vm.root_frame(&values), data.len(), bindings.len(), condition))
}
/// Whether TARGET is an autoload object (`Vm::autoload_object`).
// Out of line: its pair read returns through a pointer into the frame.
#[inline(never)]
fn autoload(e: &Engine<'_>, target: Value) -> bool {
    e.vm.autoload_object(target)
}
/// GNU `(lambda ...)' list functions: a list headed by `lambda' whose cdr
/// is a cons (funcall_lambda signals `invalid-function' otherwise).
// Out of line, as `autoload`.
#[inline(never)]
fn lambda_list(e: &mut Engine<'_>, target: Value) -> bool {
    target.tag_is(3) && {
        let lambda = Value::reference(e.vm.slot("lambda") + 1, 7);
        e.vm.cons_pair(target).is_ok_and(|(head, tail)| head == lambda && tail.tag_is(3))
    }
}
/// Run CALL, which may load and compile Lisp, from a call site with this
/// engine suspended: its depth and propagation set around it, its escape
/// carried back. THEN gets its value. False with its condition pending, or
/// with the registers out of room.
fn nested_then<'a, 'b, B: Plain>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, call: Nested<'_>, b: B,
    then: impl FnOnce(&mut Engine<'a>, B, Value) + Copy + 'static) -> bool {
    let saved_depth = m.leaf((), |e, ()| {
        e.vm.mutator.execution_fatal = false;
        e.vm.mutator.propagated_escape = None;
        e.vm.mutator.propagated_eval_depth = None;
        e.vm.loader.propagate += 1;
        e.swap_eval_depth()
    });
    lend::nested(m, gc, call, (b, saved_depth), move |e, (b, saved_depth), result| {
        e.vm.loader.propagate -= 1;
        e.vm.mutator.eval_depth = saved_depth;
        e.fatal_image_failure |= e.vm.mutator.execution_fatal;
        match result {
            Ok(value) => {
                then(e, b, value);
                true
            }
            Err(error) => {
                carry_escape(e, error);
                false
            }
        }
    })
}
/// A nested run's failure, as the call site's: its own escape crosses back
/// unchanged; else its message is this engine's error.
fn carry_escape(e: &mut Engine<'_>, error: String) {
    if let Some(escape) = e.vm.mutator.propagated_escape.take() {
        e.escape = Some(escape);
        e.escape_hooked = std::mem::take(&mut e.vm.mutator.propagated_escape_hooked);
        e.failed_eval_depth = e.vm.mutator.propagated_eval_depth.take();
    } else {
        e.error = Some(error);
    }
}
/// GNU garbage_collect's end in this engine: RUNNER
/// (`romacs--run-finalizers') runs the doomed finalizers and
/// `post-gc-hook' (`Vm::run_aftermath'), borrowing room near the depth
/// limit, as GNU's handlers have. False with an escape pending.
fn aftermath<'a, 'b>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, runner: Imm) -> bool {
    nested_with_room(m, gc, Nested::Aftermath(runner), (), |_, (), _| {})
}
/// An aftermath runner as plain data: it is a symbol of the initial obarray.
fn plain_runner(vm: &Vm, runner: Option<Value>) -> Option<Imm> {
    runner.map(|runner| Imm::new(vm, runner).expect("the aftermath runner is an interned symbol"))
}
/// `garbage-collect' (`Step::Collect'): collect now; its statistics, or nil
/// when collection is held (GNU's garbage_collection_inhibited), in the
/// call's register; then the aftermath, at once (`Vm::finalizer_runner').
#[inline(never)]
fn collect_explicit<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, pc: Pc<'x>) -> Continue<'x> {
    if !drain_writes(&mut m, gc.by_ref()) {
        return Continue::Stop;
    }
    let explicit = m.leaf((), |e, ()| std::mem::replace(&mut e.vm.gc.collection_log.explicit, true));
    let collected = lend::collect(&mut m, gc.by_ref(), false);
    let runner = m.leaf((pc.a(), collected, explicit), |e, (dest, collected, explicit)| {
        if !collected {
            e.vm.gc.collection_log.explicit = explicit;
            e.set_reg(dest, Value::NIL);
            return None;
        }
        let statistics = e.vm.garbage_collect_statistics();
        e.set_reg(dest, statistics);
        let runner = e.vm.finalizer_runner();
        plain_runner(e.vm, runner)
    });
    collected_then(&mut m, gc, pc, runner)
}
/// `romacs--collect-idle' (`Step::CollectIdle'): collect unless a key press
/// comes first; whether it did, in the call's register; then the aftermath
/// through the gate (a wait for input).
#[inline(never)]
fn collect_idle<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, pc: Pc<'x>) -> Continue<'x> {
    if !drain_writes(&mut m, gc.by_ref()) {
        return Continue::Stop;
    }
    let collected = lend::collect(&mut m, gc.by_ref(), true);
    let runner = m.leaf((pc.a(), collected), |e, (dest, collected)| {
        e.set_reg(dest, if collected { Value::TRUE } else { Value::NIL });
        let runner = if collected { e.safe_runner() } else { None };
        plain_runner(e.vm, runner)
    });
    collected_then(&mut m, gc, pc, runner)
}
/// After a collection a call asked for: RUNNER's aftermath, then the
/// instruction after PC.
fn collected_then<'x, 'a, 'b>(m: &mut Orch<'_, 'b, 'a>, gc: Gc<'_, 'b>, pc: Pc<'x>, runner: Option<Imm>) -> Continue<'x> {
    after_if(runner.is_none_or(|runner| aftermath(m, gc, runner)), pc)
}
/// The instruction after PC when OK, else the pending escape's way out.
fn after_if(ok: bool, pc: Pc<'_>) -> Continue<'_> {
    if ok { Continue::After(pc) } else { Continue::Stop }
}
impl Vm {
    /// One run of a collection's aftermath: RUNNER (`romacs--run-finalizers`)
    /// through the trampoline, holding aftermath until it returns, so that an
    /// automatic collection inside it defers to its loop or a later safe
    /// point, never nesting. With
    /// PROPAGATE its escape is the caller's.
    pub(super) fn run_aftermath(&mut self, runner: Value, propagate: bool) -> Result<Value> {
        let trampoline = self.reader_trampoline(0)?;
        self.mutator.aftermath_runs += 1;
        self.mutator.propagate_next = propagate;
        // REENTRY(execute_args, clean): the runner is an interned symbol and nothing else is held
        let outcome = execute_args(self, trampoline, &[runner]);
        self.mutator.propagate_next = false;
        self.mutator.aftermath_runs -= 1;
        outcome
    }
}
// eval, load, require, macroexpand, autoload-do-load and the host read run
// Lisp with this frame suspended (`call_suspended`). The work, and the copy of
// ARGS it owns, live in `reentrant_step`, so this handler keeps its sibling-call
// dispatch: a frame kept here per call grew the native stack with every `eval`
// a Lisp loop made (eval-buffer's readevalloop, one per top-level form).
/// eval, load, require, macroexpand, autoload-do-load, the host read and the
/// mode line format run Lisp with this frame suspended. The arguments are
/// rooted copies (FRAME), the value goes to the call's register.
#[inline(never)]
fn loader_body<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, (pc, call): (Pc<'x>, Box<(Primitive, usize, usize)>)) -> Continue<'x> {
    let (p, start, argc) = *call;
    let (frame, saved_depth) = m.leaf((start, argc), |e, (start, argc)| {
        let args = e.vm.mutator.stack[start..start + argc].to_vec();
        let frame = e.vm.root_frame(&args);
        e.vm.mutator.execution_fatal = false;
        // Only an escape produced by THIS operation may be re-raised below.
        e.vm.mutator.propagated_escape = None;
        e.vm.mutator.propagated_eval_depth = None;
        e.vm.loader.propagate += 1;
        (frame, e.swap_eval_depth())
    });
    let _native = crate::stall_sample::NativeGuard::enter(Value::reference(p as usize, 6).0);
    let ok = lend::nested(&mut m, gc.by_ref(), Nested::Loader(p, &frame), (pc.a(), p, (start, argc), saved_depth),
        |e, (dest, p, (start, argc), saved_depth), result| {
        e.vm.loader.propagate -= 1;
        e.vm.mutator.eval_depth = saved_depth;
        e.fatal_image_failure |= e.vm.mutator.execution_fatal;
        match result {
            Ok(value) => {
                leave_native(e);
                e.set_reg(dest, value);
                true
            }
            Err(error) => {
                // An `eval` form's own signal or throw crosses back unchanged;
                // nothing has allocated since its engine stored it.
                if let Some(escape) = e.vm.mutator.propagated_escape.take() {
                    e.escape = Some(escape);
                    e.escape_hooked = std::mem::take(&mut e.vm.mutator.propagated_escape_hooked);
                    e.failed_eval_depth = e.vm.mutator.propagated_eval_depth.take();
                    return false;
                }
                if error == "native stack exhausted while compiling Lisp" {
                    native_stack_failure(e, &error);
                    return false;
                }
                if let Some((condition, data)) = e.vm.primitive_condition(p, start, argc, &error) {
                    e.escape = Some(Escape::Signal(condition, data));
                }
                e.error = Some(error);
                false
            }
        }
    });
    m.leaf(frame, |e, frame| e.vm.drop_frame(frame));
    after_if(ok, pc)
}

/// Float arithmetic or comparison for `threaded_hot`'s non-fixnum fallback.
#[inline(always)]
fn float_op(vm: &mut Vm, op: audited::FloatOp, x: Value, y: Value) -> Value {
    let code = match op {
        audited::FloatOp::Add => numbers::op::ADD,
        audited::FloatOp::Sub => numbers::op::SUB,
        audited::FloatOp::Mul => numbers::op::MUL,
        audited::FloatOp::Div => numbers::op::DIV,
        audited::FloatOp::Less => numbers::op::LESS,
        audited::FloatOp::Greater => numbers::op::GREATER,
        audited::FloatOp::LessEqual => numbers::op::LESS_EQUAL,
        audited::FloatOp::GreaterEqual => numbers::op::GREATER_EQUAL,
        audited::FloatOp::Equal => numbers::op::EQUAL,
    };
    vm.float_kernel(code, x, y)
}
/// Pure VM read kernel for `threaded_hot`: UNBOUND falls back to `sealed_call`.
#[inline(always)]
fn through_op(e: &Engine<'_>, op: audited::ThroughOp, x: Value, y: Value) -> Value {
    use audited::ThroughOp::*;
    match op {
        DeepEqual => e.vm.equal_site_kernel(x, y),
        Member => e.vm.member_kernel(x, y),
        Get => e.vm.get_kernel(x, y),
        Nthcdr => e.vm.nthcdr_kernel(x, y),
        SymbolFunction => function_cell(e.vm, x).unwrap_or(Value::UNBOUND),
        SymbolValue => if watched(e) { Value::UNBOUND } else { e.vm.plain_symbol_value(x) },
        MatchBeginning => e.vm.match_limit_kernel(x, false),
        MatchEnd => e.vm.match_limit_kernel(x, true),
    }
}
/// In-place point/buffer read or motion for `threaded_hot`.
#[inline(always)]
fn point_op(vm: &mut Vm, op: audited::PointOp, x: Value) -> Option<Value> {
    use audited::PointOp::*;
    use crate::point_reads;
    match op {
        CurrentBuffer => point_reads::current_buffer(vm, x),
        Point => point_reads::point(vm, x),
        PointMin => point_reads::point_min(vm, x),
        PointMax => point_reads::point_max(vm, x),
        BufferSize => point_reads::buffer_size(vm, x),
        GotoChar => point_reads::goto_char(vm, x),
        CharAfter => point_reads::char_after(vm, x),
        CharBefore => point_reads::char_before(vm, x),
        FollowingChar => point_reads::following_char(vm, x),
        PrecedingChar => point_reads::preceding_char(vm, x),
        Bobp => point_reads::bobp(vm, x),
        Eobp => point_reads::eobp(vm, x),
        Bolp => point_reads::bolp(vm, x),
        Eolp => point_reads::eolp(vm, x),
        ForwardChar => point_reads::forward_char(vm, x),
        BackwardChar => point_reads::backward_char(vm, x),
    }
}
/// Heap-object type predicate for `threaded_hot` (out-of-line so no frame
/// address leaks into the handler).
#[inline(always)]
fn type_pred(vm: &Vm, pred: audited::TypePred, x: Value) -> bool {
    match pred {
        audited::TypePred::Integer => is_bignum(vm, x),
        audited::TypePred::Number => is_bignum_or_float(vm, x),
        audited::TypePred::String => is_string(vm, x),
    }
}
#[inline(never)]
fn is_bignum(vm: &Vm, x: Value) -> bool {
    matches!(vm.object_if(x), Some(data::Object::Bignum(_)))
}
#[inline(never)]
fn is_bignum_or_float(vm: &Vm, x: Value) -> bool {
    matches!(vm.object_if(x), Some(data::Object::Bignum(_) | data::Object::Float(_)))
}
/// `insert_string`'s insertion of string S at point in the current
/// buffer when it runs no Lisp: None for the general call, Some(false) if
/// its undo record or mark deactivation failed. Kept out of line, as
/// the point reads are (`crate::point_reads'), so the handler's dispatch stays a tail call.
#[inline(never)]
fn quiet_insert(vm: &mut Vm, s: Value) -> Option<bool> {
    let t = vm.buffer_cell();
    if s == Value::NIL || !s.tag_is(0) || t == Value::NIL || !t.tag_is(0) || s == t {
        return None;
    }
    let a = s.payload() as usize - 1;
    let b = t.payload() as usize - 1;
    if a.max(b) >= vm.objects.len() {
        return None;
    }
    // Only an insertion that runs no Lisp skips the general bracket; its
    // text is checked first, as the protocol's twins run when it is admitted.
    match &vm.objects[a] {
        data::Object::String(chars) if chars.is_utf8() && chars.properties.is_empty() => {
            // insert_from_string returns at once for an empty string.
            if chars.len() == 0 { return Some(true); }
        }
        _ => return None,
    }
    let quiet = vm.quiet_insertion()?;
    let length = quiet_append(vm, a, b)?;
    if vm.quiet_inserted(quiet, length).is_err() {
        return Some(false);
    }
    vm.display_state.version += 1;
    Some(true)
}
/// Sequence length (`argc == 1`) or element read (`argc == 2`) for `t_length`
/// and `t_sequence_read`; UNBOUND falls back to `sealed_call`.
#[inline(never)]
fn sequence_read_value(vm: &Vm, x: Value, y: Value, argc: usize) -> Value {
    if x == Value::NIL || !x.tag_is(0) {
        return Value::UNBOUND;
    }
    let Some(object) = vm.objects.get(x.payload() as usize - 1) else {
        return Value::UNBOUND;
    };
    let result = if argc == 1 {
        match object {
            data::Object::String(s) | data::Object::RawString(s) => Value::fixnum(s.len() as i64),
            data::Object::Vector(s) | data::Object::Record(s) => Value::fixnum(s.len() as i64),
            _ => None,
        }
    } else {
        if !y.tag_is(1) {
            return Value::UNBOUND;
        }
        let at = (y.0.cast_signed() >> 2) as usize;
        match object {
            data::Object::String(s) | data::Object::RawString(s) => s
                .char_code(coordinates::CharOffset(at))
                .and_then(|c| Value::fixnum(c as i64)),
            data::Object::Vector(s) | data::Object::Record(s) => s.get(at).copied(),
            // A char table's own value when it is an immediate: nil
            // reads the parent, and a uniprop table's compressed block
            // is a string (`Vm::char_table_get` takes both).
            data::Object::CharTable(t) => char_table_immediate(t, at),
            _ => None,
        }
    };
    result.unwrap_or(Value::UNBOUND)
}
/// A char table's own value at AT when it is an immediate, for
/// `sequence_read_value`.
#[inline(never)]
fn char_table_immediate(t: &crate::char_table::CharTable, at: usize) -> Option<Value> {
    t.get(at).ok().filter(|v| *v != Value::NIL && !v.tag_is(0))
}
/// `quiet_insert`'s append of string A to buffer B, a buffer of no family:
/// the characters appended, or None for the general path.
#[inline(always)]
fn quiet_append(vm: &mut Vm, a: usize, b: usize) -> Option<usize> {
    let (target, source) = vm.objects.entry_mut_with(b, a);
    // An edit of shared text moves the other buffers' positions: the
    // general path does that.
    let data::Object::String(chars) = source else {
        return None;
    };
    if let data::Object::Buffer(text) = &*target
        && (text.base != Value::NIL || !text.indirect.is_empty())
    {
        return None;
    }
    let mut text = crate::text_access::TextMut::of(target).ok()?;
    let length = chars.len();
    if !chars.is_utf8() || !chars.properties.is_empty() || !text.quiet_insert_utf8(chars.as_str(), false) {
        return None;
    }
    Some(length)
}
/// Out of line, returning a register-sized value: a wide or address-taken
/// result in the handler keeps a native frame across its dispatch (the
/// bounded-stack regression: `tests/traversal.rs`).
#[inline(never)]
fn is_string(vm: &Vm, x: Value) -> bool {
    vm.str_view(x).is_some()
}
/// `car-safe'/`cdr-safe' of X: the half of a cons, nil for anything else;
/// None when the cons cannot be read here.
#[inline(never)]
fn safe_half(vm: &Vm, x: Value, cdr: bool) -> Option<Value> {
    if !x.tag_is(3) {
        return Some(Value::NIL);
    }
    traversal::pair(vm, x).map(|(a, d)| if cdr { d } else { a })
}
/// The function cell of symbol X (nil when void), as `symbol-function'
/// answers; None for anything else, or a macro, whose answer it conses.
#[inline(never)]
fn function_cell(vm: &Vm, x: Value) -> Option<Value> {
    if x == Value::UNBOUND {
        return None;
    }
    let slot = x.index_if(7)?.checked_sub(1)?;
    let cell = vm.slots.get(slot)?;
    if cell.is_macro {
        return None;
    }
    Some(if cell.function == Value::UNBOUND { Value::NIL } else { cell.function })
}
/// `(nconc LIST TAIL)` on a non-nil private list that ends within the list
/// limit: TAIL on its last cons, or UNBOUND for the general primitive.
#[inline(never)]
fn nconc2_value(vm: &mut Vm, list: Value, tail: Value) -> Value {
    let limit = vm.list_limit();
    let mut last = list;
    let mut steps = 0;
    loop {
        if !last.tag_is(3) || Vm::image_value(last) || steps > limit {
            return Value::UNBOUND;
        }
        let Some(&(_, next)) = vm.conses.inline_get(last.payload() as usize) else {
            return Value::UNBOUND;
        };
        if !next.tag_is(3) {
            break;
        }
        last = next;
        steps += 1;
    }
    vm.conses.set_cdr(last.payload() as usize, tail);
    list
}
/// Run the non-lending step of a cold or slow-path instruction (`t_cold`).
/// Takes `pc: Pc` (one register) rather than `Op` by value so `t_cold` and
/// `audited::slow` keep zero stack-address locals and tail-dispatch.
#[inline(never)]
fn cold_dispatch_step(e: &mut Engine<'_>, pc: Pc<'_>) -> Option<bool> {
    match e.op(pc) {
        Op::SetGlobal(slot, reg) => assign_global_step(e, slot, reg),
        Op::Bind(slot, reg) => bind_step(e, slot, e.reg(reg)),
        Op::Unbind(n) => unbind_step(e, n),
        _ => cold_step(e, pc),
    }
}
/// Run a cold or slow-path instruction's watched lend through orchestration.
#[cold]
#[inline(never)]
fn cold_lent(e: Eng<'_, '_>, pc: Pc<'_>) -> Value {
    let lent = match e.op(pc) {
        Op::BindLate(..) => bind_late_lent,
        Op::UnbindLate(..) => unbind_late_lent,
        Op::SetGlobal(..) => assign_lent,
        Op::Bind(..) => bind_lent,
        Op::Unbind(..) => unbind_lent_at,
        _ => write_late_lent,
    };
    orchestrate(e, pc, lent, continue_at)
}
/// Allocate a closure capturing from frame address REGS_ADDR at SITE.
#[inline(never)]
fn make_closure_at(e: &mut Engine<'_>, regs_addr: usize, function: usize, site: usize) -> Value {
    let base = regs_addr.wrapping_sub(e.vm.mutator.stack.as_ptr() as usize) / std::mem::size_of::<Value>();
    let captures = e.vm.functions[e.function].sites[site].iter().map(|&reg| e.vm.mutator.stack[base + reg]).collect();
    e.vm.alloc_closure(Closure { function, captures, metadata: vec![], document: Value::NIL })
}
/// A step's outcome as dispatch wants it: an error or an escape stops.
fn stepped(e: &mut Engine<'_>, outcome: Result<()>) -> bool {
    match outcome {
        Ok(()) => e.escape.is_none(),
        Err(error) => {
            e.error = Some(error);
            false
        }
    }
}
/// A `bind` of SLOT to VALUE when no watcher hears it (`bind_special_now`).
#[inline(never)]
fn bind_step(e: &mut Engine<'_>, slot: usize, value: Value) -> Option<bool> {
    bind_special_now(e, slot, value).map(|outcome| stepped(e, outcome))
}
/// An `unbind` of N bindings when no watcher hears it (`unbind_now`).
#[inline(never)]
fn unbind_step(e: &mut Engine<'_>, n: usize) -> Option<bool> {
    if n > e.vm.mutator.dynamic.len() - e.dynamic {
        return Some(stepped(e, Err("invalid image dynamic binding depth".into())));
    }
    let signal = unbind_now(e, n)?;
    if let Some(signal) = signal {
        e.escape = Some(signal);
    }
    Some(e.escape.is_none())
}
/// Keep the checked write's `Result` return slot off the dispatcher's stack.
#[cold]
#[inline(never)]
fn assign_global_step(e: &mut Engine<'_>, slot: usize, reg: usize) -> Option<bool> {
    set_global_checked(e, slot, reg).map(|outcome| stepped(e, outcome))
}
#[inline(never)]
fn assign_lent<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, pc: Pc<'x>) -> Continue<'x> {
    let (slot, reg) = pc.set_global();
    let outcome = set_global_lent(&mut m, gc.by_ref(), slot, reg);
    after_if(m.leaf(outcome, |e, outcome| stepped(e, outcome)), pc)
}
#[inline(never)]
fn bind_lent<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, pc: Pc<'x>) -> Continue<'x> {
    let (slot, reg) = pc.bind();
    let frame = m.leaf(reg, |e, reg| { let value = e.reg(reg); e.vm.root_frame(&[value]) });
    let outcome = bind_special(&mut m, gc.by_ref(), slot, &frame, 0);
    after_if(m.leaf((frame, outcome), |e, (frame, outcome)| {
        e.vm.drop_frame(frame);
        stepped(e, outcome)
    }), pc)
}
#[inline(never)]
fn unbind_lent_at<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, pc: Pc<'x>) -> Continue<'x> {
    unbind_lent(&mut m, gc.by_ref(), pc.unbind_count());
    after_if(m.leaf((), |e, ()| e.escape.is_none()), pc)
}
/// Push a `catch`, `condition-case`, or `unwind-protect` control region.
fn cold_push_control(e: &mut Engine<'_>, op: Op) {
    match op {
        Op::Catch(dest, tag, target) => {
            let tag_value = e.reg(tag);
            let registry = e.vm.mutator.signal_handlers.len();
            e.vm.mutator.signal_handlers.push(SignalHandler::Catch(tag_value));
            e.controls.push(Control {
                kind: ControlKind::Catch(tag_value), dest, target,
                dynamic: e.vm.mutator.dynamic.len(), registry: Some(registry),
            });
        }
        Op::Condition(dest, conditions, target) => {
            let registry = e.vm.mutator.signal_handlers.len();
            e.vm.mutator.signal_handlers.push(SignalHandler::Condition { choices: conditions, debug: false });
            e.controls.push(Control {
                kind: ControlKind::Condition(conditions), dest, target,
                dynamic: e.vm.mutator.dynamic.len(), registry: Some(registry),
            });
        }
        Op::Protect(dest, target, end) => e.controls.push(Control {
            kind: ControlKind::Protect { end }, dest, target,
            dynamic: e.vm.mutator.dynamic.len(), registry: None,
        }),
        _ => unreachable!("non-push control op"),
    }
}
/// Leave or pop a control region (`LeaveProtect`, `ResumeExit`, `PopHandlers`).
fn cold_exit_control(e: &mut Engine<'_>, op: Op) -> Result<()> {
    match op {
        Op::LeaveProtect(reg) => {
            if e.controls.len() == e.controls_base
                || !matches!(e.controls.last().map(|c| &c.kind), Some(ControlKind::Protect { .. }))
            {
                return Err("invalid image protect depth".into());
            }
            e.escape = Some(Escape::Normal(e.reg(reg)));
        }
        Op::ResumeExit => {
            if e.controls.len() == e.controls_base {
                return Err("invalid image resume depth".into());
            }
            let Some(control) = e.controls.pop() else {
                return Err("invalid image resume depth".into());
            };
            let ControlKind::Resume { exit, diagnostic } = control.kind else {
                return Err("invalid image resume region".into());
            };
            match exit {
                Escape::Normal(value) => {
                    e.set_reg(control.dest, value);
                    if e.vm.aftermath_pending() && !e.in_cleanup() && !e.vm.aftermath_held() { e.budget = 0; }
                }
                exit => {
                    e.escape = Some(exit);
                    e.escape_hooked = true;
                    e.error = diagnostic;
                }
            }
        }
        Op::PopHandlers(n) => {
            let keep = e.controls.len().checked_sub(n).filter(|&keep| keep >= e.controls_base)
                .ok_or("invalid image handler depth")?;
            if e.controls[keep..].iter().any(|c| !matches!(c.kind, ControlKind::Catch(_) | ControlKind::Condition(_))) {
                return Err("invalid image handler region".into());
            }
            while e.controls.len() > keep {
                let control = e.controls.pop().unwrap();
                release_control(e, &control);
            }
        }
        _ => unreachable!("non-exit control op"),
    }
    Ok(())
}
// Owned result/error/control payloads must be dropped before tail dispatch.
// Keeping them in `cold_step` avoids retaining one native frame per cold
// instruction even when the Lisp program's activation depth stays constant.
#[cold]
#[inline(never)]
fn cold_step(e: &mut Engine<'_>, pc: Pc<'_>) -> Option<bool> {
    let op = e.op(pc);
    // A late binding's write to a watched variable: a lend (`cold_lent`).
    let mut lent = false;
    let outcome = (|| -> Result<()> {
        match op {
            Op::Global(reg, slot) => {
                let value = global_value(e, slot)?;
                e.set_reg(reg, value);
            }
            // A late binding (Op::BindLate): dynamic when its symbol is
            // special now, its cell then forwarding to the dynamic value.
            Op::BindLate(slot, cell) => {
                if e.vm.slot_is_special(slot) {
                    let bound = late_get(e, e.reg(cell));
                    let Some(outcome) = bind_special_now(e, slot, bound) else {
                        lent = true;
                        return Ok(());
                    };
                    outcome?;
                    if !late_set_cell(e, e.reg(cell), Value::UNBOUND) {
                        e.set_reg(cell, Value::UNBOUND);
                    }
                }
            }
            Op::UnbindLate(cell) => {
                if late_get(e, e.reg(cell)) == Value::UNBOUND {
                    if e.vm.mutator.dynamic.len() <= e.dynamic {
                        return Err("invalid late dynamic binding depth".into());
                    }
                    let Some(signal) = unbind_now(e, 1) else {
                        lent = true;
                        return Ok(());
                    };
                    if let Some(signal) = signal {
                        e.escape = Some(signal);
                        return Ok(());
                    }
                }
            }
            Op::ReadLate(reg, cell, slot) => {
                let v = late_get(e, e.reg(cell));
                let value = if v == Value::UNBOUND { global_value(e, slot)? } else { v };
                e.set_reg(reg, value);
            }
            Op::WriteLate(cell, reg, slot) => {
                let value = e.reg(reg);
                if late_get(e, e.reg(cell)) == Value::UNBOUND {
                    if !set_global_now(e, slot, value) {
                        let Some(outcome) = set_global_checked(e, slot, reg) else {
                            lent = true;
                            return Ok(());
                        };
                        outcome?;
                    }
                } else if !late_set_cell(e, e.reg(cell), value) {
                    e.set_reg(cell, value);
                }
            }
            Op::Catch(..) | Op::Condition(..) | Op::Protect(..) => cold_push_control(e, op),
            Op::LeaveProtect(..) | Op::ResumeExit | Op::PopHandlers(..) => cold_exit_control(e, op)?,
            Op::Define(slot, reg) | Op::DefineMacro(slot, reg) => {
                // A native `defun` is GNU's defalias (autoload queue record).
                e.vm.autoload_note_defalias(slot);
                let value = e.reg(reg);
                e.vm.define_function(slot, value, matches!(op, Op::DefineMacro(..)))?;
            }
            Op::Const(..) | Op::Move(..) | Op::Cell(..) | Op::SetGlobal(..) | Op::Bind(..)
            | Op::Unbind(..) | Op::Closure(..) | Op::ReadCell(..) | Op::WriteCell(..)
            | Op::LateForwarded(..) | Op::Jump(..) | Op::Unless(..) | Op::Return(..)
            | Op::Call(..) | Op::MapCall(..) | Op::MapNext(..) | Op::Direct(..)
            | Op::Sealed(..) => unreachable!("lowering assigns hot handlers"),
        }
        Ok(())
    })();
    if lent {
        return None;
    }
    Some(stepped(e, outcome))
}
/// Op::BindLate's watched binding: the slot bound to the late binding's
/// cell value, then the cell forwarding to the dynamic value.
#[inline(never)]
fn bind_late_lent<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, pc: Pc<'x>) -> Continue<'x> {
    let (slot, cell) = pc.late_bind();
    let frame = m.leaf(cell, |e, cell| { let value = late_value(e, cell); e.vm.root_frame(&[value]) });
    let outcome = bind_special(&mut m, gc.by_ref(), slot, &frame, 0);
    after_if(m.leaf((frame, outcome, cell), |e, (frame, outcome, cell)| {
        e.vm.drop_frame(frame);
        if outcome.is_ok() {
            late_store(e, cell, Value::UNBOUND);
        }
        stepped(e, outcome)
    }), pc)
}
/// Op::UnbindLate's watched unbinding.
#[inline(never)]
fn unbind_late_lent<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, pc: Pc<'x>) -> Continue<'x> {
    unbind_lent(&mut m, gc.by_ref(), 1);
    after_if(m.leaf((), |e, ()| e.escape.is_none()), pc)
}
/// Op::WriteLate's watched set of its slot.
#[inline(never)]
fn write_late_lent<'x, 'a, 'b>(mut m: Orch<'_, 'b, 'a>, mut gc: Gc<'_, 'b>, pc: Pc<'x>) -> Continue<'x> {
    let (slot, reg) = pc.late_write();
    let outcome = set_global_lent(&mut m, gc.by_ref(), slot, reg);
    after_if(m.leaf(outcome, |e, outcome| stepped(e, outcome)), pc)
}

#[cfg(test)]
thread_local! {
    /// The engine's polls (`poll_resume') on this thread, for tests.
    pub(crate) static POLLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The lowest native stack pointer a poll ran at on this thread: how deep
    /// handlers dispatch.
    pub(crate) static POLL_LOW: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    /// The slots each collection on this thread cleared above its engines' tops.
    pub(crate) static CLEARED: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}
#[cfg(test)]
#[path = "threaded_reader_gc_tests.rs"]
mod reader_gc_tests;
#[cfg(test)]
#[path = "threaded_request_tests.rs"]
mod request_tests;

#[cfg(test)]
mod register_tests {
    use super::*;

    #[test]
    fn traversal_calls_have_specialized_handlers() {
        for name in [
            "car",
            "cdr",
            "null",
            "not",
            "assq",
            "plist-get",
            "nth",
            "setcar",
        ] {
            let mut vm = Vm::new();
            let slot = vm.slot(name);
            let argc = if matches!(name, "car" | "cdr" | "null" | "not") {
                1
            } else {
                2
            };
            let direct = code::Code::for_test(vec![lower(&vm, Op::Direct(0, slot, 1, argc))]);
            let (direct, direct_cold) = direct.each().next().unwrap();
            assert!(
                std::ptr::fn_addr_eq(direct.handler, audited::t_direct_kernel as Handler),
                "{name} still uses generic dispatch"
            );
            if name == "plist-get" {
                continue;
            }
            // A sealed call of a typed op takes the typed handler, its other
            // cases the kernel's general path, once validated (`kernel_bytes`).
            let sealed = code::Code::for_test(vec![lower(&vm, Op::Sealed(0, slot, 1, argc))]);
            let (sealed, sealed_cold) = sealed.each().next().unwrap();
            if let Some((typed, other)) = code::typed_kernel(sealed_cold.target, argc) {
                assert!(std::ptr::fn_addr_eq(sealed.handler, typed), "{name} takes its typed handler");
                assert!(std::ptr::fn_addr_eq(sealed_cold.kernel, other), "{name}'s other cases");
            } else {
                assert!(!matches!(name, "car" | "cdr" | "null"), "{name} has a typed handler");
                assert!(std::ptr::fn_addr_eq(direct_cold.kernel, sealed.handler), "HEAD_ORDER_SPECIALIZATION_LOST: {name}");
            }
        }
    }

    #[test]
    fn entry_cache_accepts_optional_and_captured_functions_by_function_id() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun mk (x) (lambda (a b c &optional d) (+ x a))) (defvar f (mk 7)) (funcall f 1 2 3)").unwrap();
        let target = vm.var(vm.names["f"]);
        let function = vm.closures[target.payload() as usize].function;
        assert!(
            vm.mutator_rest.execution
                .entries
                .iter()
                .any(|entry| matches!(entry.cached, EntryTarget::Lowered(id) if id == function)
                    && entry.target == Value::UNBOUND),
            "captured/optional function must be cached without retaining a closure identity"
        );
    }

    #[test]
    fn cached_primitive_redefinition_and_restoration_use_authoritative_cells() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun caller () (+ 1 2 3)) (defun replacement (a b c) 42)")
            .unwrap();
        let function = vm.compile_source("(caller)").unwrap();
        assert_eq!(vm.execute_raw(function).unwrap().as_integer().unwrap(), 6);
        let plus = vm.names["+"];
        let primitive = vm.slots[plus].function;
        vm.define_function(plus, vm.slots[vm.names["replacement"]].function, false)
            .unwrap();
        assert_eq!(vm.execute_raw(function).unwrap().as_integer().unwrap(), 42);
        vm.define_function(plus, primitive, false).unwrap();
        assert_eq!(vm.execute_raw(function).unwrap().as_integer().unwrap(), 6);
    }

    #[test]
    fn primitive_calls_populate_the_entry_cache() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defvar f (lambda () 1)) (+ 1 2 3) (funcall '+ 1 2 3)")
            .unwrap();
        let target = Value::reference(Primitive::Add as usize, 6);
        assert!(
            vm.mutator_rest.execution
                .entries
                .iter()
                .any(|entry| entry.target == target),
            "ordinary primitives must populate call-site entries"
        );
    }

    /// SOURCE's value, and how far below this thread's start its polls ran, on
    /// a stack deep enough that compiling it is never the limit.
    fn poll_depth(source: String) -> (i64, usize) {
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(move || {
                let top = eval_depth::stack_pointer();
                let mut vm = Vm::new();
                let value = vm.eval_source(&source).unwrap().as_integer().unwrap();
                assert!(POLLS.with(std::cell::Cell::get) > 1, "the loop polled");
                (value, top - POLL_LOW.with(std::cell::Cell::get))
            })
            .unwrap()
            .join()
            .unwrap()
    }

    /// Tail dispatch keeps the native stack flat however long a loop runs:
    /// its polls sit as deep after 200,000 iterations as after 20,000, at any
    /// opt level, by sibling calls in optimized builds and the trampoline in
    /// debug ones. A dispatch that stopped being a tail call would deepen with
    /// every instruction it ran.
    #[test]
    fn funcall_and_apply_tail_dispatch_has_bounded_native_stack() {
        let run = |n: i64| {
            let (value, depth) = poll_depth(format!(
                "(let ((f #'abs) (g (lambda (&rest xs) (car xs))) (n 0) (i 0))
                   (while (< i {n})
                     (setq n (+ (funcall f i) (apply #'+ (list i 1)) (apply g i nil)
                                (length (apply #'concat (list \"a\" \"b\"))))
                           i (1+ i)))
                   n)"
            ));
            assert_eq!(value, 3 * (n - 1) + 1 + 2);
            depth
        };
        let (short, long) = (run(20_000), run(200_000));
        assert!(
            long.abs_diff(short) <= 4096,
            "native stack at the polls: {short} bytes after 20,000 iterations, {long} after 200,000"
        );
    }

    /// The named calls a loop makes most, each in a loop of its own: a
    /// generated primitive's site leaf (`symbol-name`), an ordinary
    /// primitive through its cached entry (`format`), `apply` and `funcall`
    /// of closures and primitives, a `&rest` closure, T2 continuations'
    /// callbacks (`romacs--t2-assoc`), calls through aliases, lambda lists,
    /// `eval` and debugger stops. Each keeps its polls at one depth however
    /// long it runs, so no dispatch on its way is a call.
    #[test]
    fn named_calls_dispatch_in_constant_native_stack() {
        let bodies = [
            ("leaf", "(symbol-name 'x)"),
            ("primitive", "(format \"%d\" i)"),
            ("apply", "(apply #'+ (list i 1))"),
            ("funcall", "(funcall (lambda (x) (+ x 1)) i)"),
            ("rest", "(apply (lambda (&rest xs) (car xs)) i nil)"),
            ("T2 closure callback", "(romacs--t2-assoc 2 '((1 . a) (2 . b)) (lambda (x k) (= x k)))"),
            // A call through an alias resolves its target in `invoke_full`:
            // elisp-benchmarks' eieio member (`slot-value' is an alias of
            // `eieio-oref') overflowed the native stack there.
            ("alias of a primitive", "(nd-car nil)"),
            ("alias of a function", "(nd-id i)"),
            // The hot paths of functions ALLOWED a break on their lend paths
            // (`threaded_dispatch_tests.rs`): `apply' of a closure, and a
            // site whose closure changes every call (`resolve_entry`).
            ("apply of a closure", "(apply #'nd-identity i nil)"),
            ("alternating closures", "(funcall (if (= (% i 2) 0) #'nd-identity (lambda (x) x)) i)"),
            // A T2 continuation's primitive callback (`t2_dispatch`), and a
            // return through a dynamic binding (`return_unbind`).
            ("T2 primitive callback", "(romacs--t2-assoc 2 '((1 . a) (2 . b)) #'eql)"),
            ("dynamic binding", "(nd-bind i)"),
            // Paths that resume a run after a lend: `eval' (`primitive`), a
            // `(lambda ...)' list called by name (`invoke_slow`) and as a T2
            // callback (`t2_dispatch`). Beta's gate build overflowed on both
            // lambda-list loops.
            ("eval", "(eval '(+ 1 2))"),
            ("lambda list by name", "(nd-list i)"),
            ("funcall of a lambda list", "(funcall '(lambda (x) x) i)"),
            ("T2 lambda-list callback", "(romacs--t2-assoc 2 '((1 . a) (2 . b)) '(lambda (x k) (= x k)))"),
            // A debugger stop resumes the run after its lend, and Lisp can
            // repeat one: `debug-on-next-call' on entry, `backtrace-debug'
            // on exit, under a debugger that returns.
            ("debugger entry stop", "(progn (setq debug-on-next-call t) (nd-identity i))"),
            ("debugger exit stop", "(nd-exit i)"),
        ];
        let aliases = "(defalias 'nd-car #'car) (defun nd-identity (x) x) (defalias 'nd-id #'nd-identity) \
                       (defvar nd-dynamic nil) (defun nd-bind (x) (let ((nd-dynamic x)) nd-dynamic)) \
                       (fset 'nd-list '(lambda (x) x)) \
                       (setq debugger (lambda (&rest args) (car (cdr args)))) (defun nd-exit (x) (backtrace-debug 0 t) x)";
        for (what, body) in bodies {
            let run = |n: i64| {
                let (value, depth) =
                    poll_depth(format!("(progn {aliases} (let ((i 0)) (while (< i {n}) {body} (setq i (1+ i))) i))"));
                assert_eq!(value, n);
                depth
            };
            let (short, long) = (run(20_000), run(200_000));
            assert!(
                long.abs_diff(short) <= 4096,
                "{what}: native stack at the polls: {short} bytes after 20,000 iterations, {long} after 200,000"
            );
        }
    }

    /// The control: nesting that does take native stack, a macro expansion
    /// inside a macro expansion (`eval` runs in its caller's engine), with a
    /// polling loop at the bottom, shows deeper polls the deeper it goes.
    #[test]
    fn poll_depth_sees_native_nesting() {
        let run = |n: i64| {
            let (value, depth) = poll_depth(format!(
                "(progn (defmacro pd-nest (n)
                          (if (> n 0) (macroexpand (list 'pd-nest (1- n)))
                            (let ((i 0)) (while (< i 200000) (setq i (1+ i))) i)))
                        (macroexpand '(pd-nest {n})))"
            ));
            assert_eq!(value, 200_000);
            depth
        };
        let (shallow, deep) = (run(4), run(40));
        assert!(deep > shallow + 4096, "36 more `eval' levels: {shallow} bytes, then {deep}");
    }

    /// A continuation's callee whose width is known only once forced: `sort`
    /// calls a lazy predicate wider than a new file through `t2_enter_closure`,
    /// which must make its room after forcing, not before.
    #[test]
    fn a_continuation_grows_the_file_for_a_lazy_callee() {
        let mut vm = Vm::new();
        let bindings: String = (0..5000).map(|i| format!("(v{i} {i})")).collect::<Vec<_>>().join(" ");
        let source = format!("(sort (list 3 1 2) (eval '(lambda (a b) (let* ({bindings}) (< a b)))))");
        let value = vm.eval_source(&source).unwrap().display().unwrap();
        assert_eq!(value, "(1 2 3)");
        let grown = vm.mutator_rest.execution.registers.len();
        assert!(grown > FILE_START, "the predicate's frame grew the file: {grown}");
        assert!(vm.mutator_rest.execution.at_rest());
        vm.collect(&mut []);
        assert!(vm.mutator_rest.execution.cleared());
    }

    /// What a returned call left in its registers is not a root: they lie
    /// above the top, and the collection clears them.
    #[test]
    fn registers_above_the_top_are_not_roots() {
        let mut vm = Vm::new();
        vm.set_gc_verify(true);
        let value = vm.eval_source("(progn
            (defun rt-fill (h n) (if (> n 0) (rt-fill h (1- n)) (puthash (list 'k) t h) nil))
            (let ((h (make-hash-table :weakness 'key))) (rt-fill h 40) (garbage-collect) (hash-table-count h)))")
            .unwrap();
        assert_eq!(value.as_integer().unwrap(), 0, "the key only a returned frame held was freed");
    }

    /// A continuation runs no function's code, so its top is its layout's: a
    /// moving collection inside its callee keeps and rewrites what it saved.
    #[test]
    fn a_continuation_keeps_its_layout_across_a_moving_collection() {
        let mut vm = Vm::new();
        vm.set_gc_verify(true);
        vm.set_gc_moving(true);
        let value = vm
            .eval_source("(let ((xs (list 5 3 4 1 2))) (sort xs (lambda (a b) (garbage-collect) (< a b))))")
            .unwrap()
            .display()
            .unwrap();
        assert_eq!(value, "(1 2 3 4 5)");
    }

    /// `apply` of an autoload: the load runs, and collects, moving everything,
    /// while the spread is pending, and the retried call reads its arguments
    /// from the spread afterwards.
    #[test]
    fn an_autoloaded_apply_keeps_its_spread_across_a_moving_collection() {
        let path = std::env::temp_dir().join(format!("romacs-spread-autoload-{}.el", std::process::id()));
        std::fs::write(&path, "(garbage-collect)\n(defun sp-f (x y) (list x y))\n").unwrap();
        let mut vm = Vm::new();
        vm.set_gc_verify(true);
        vm.set_gc_moving(true);
        let source = format!(
            "(progn (fset 'sp-f '(autoload \"{}\" nil nil nil)) (apply #'sp-f (list (list 'a) (list 'b))))",
            path.display()
        );
        let value = vm.eval_source(&source).map(|v| v.display().unwrap());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(value.unwrap(), "((a) (b))");
    }

    /// A deep excursion's registers are cleared by the first collection after
    /// it, and by no later one: a resumed engine does not bring back the high
    /// slot it had before the collection.
    #[test]
    fn a_dead_tail_is_cleared_once() {
        let mut vm = Vm::new();
        CLEARED.with(|log| log.borrow_mut().clear());
        vm.eval_source("(progn (defun dt-deep (n) (if (> n 0) (dt-deep (1- n)) 0))
                          (dt-deep 500) (garbage-collect) (garbage-collect) (garbage-collect))")
            .unwrap();
        let log = CLEARED.with(|log| log.borrow().clone());
        let last = &log[log.len().saturating_sub(3)..];
        assert!(last.len() == 3 && last[0] >= 500 && last[1] == 0 && last[2] == 0, "slots cleared per collection: {log:?}");
    }

    /// A file grown past the cap is cut back when its engine ends.
    #[test]
    fn a_spare_file_past_the_cap_is_cut_back() {
        let mut vm = Vm::new();
        let bindings: String = (0..600).map(|i| format!("(v{i} {i})")).collect::<Vec<_>>().join(" ");
        vm.eval_source_raw(&format!("(defun cap-probe (n) (let* ({bindings}) (if (> n 0) (cap-probe (1- n)) v599)))"))
            .unwrap();
        assert_eq!(vm.eval_source("(cap-probe 300)").unwrap().as_integer().unwrap(), 599);
        assert_eq!(vm.mutator_rest.execution.registers.len(), FILE_START, "a 180,000-slot file was kept");
        assert!(vm.mutator_rest.execution.at_rest());
        vm.collect(&mut []);
        assert!(vm.mutator_rest.execution.cleared());
    }

    #[test]
    fn registers_stay_grown_and_nil_across_runs() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun register-probe (n) (let ((a 1) (b 2) (c 3) (d 4) (e 5) (f 6))
                              (if (> n 0) (1+ (register-probe (1- n))) (+ a b c d e f))))")
            .unwrap();
        vm.eval_source_raw("(register-probe 800)").unwrap();
        let widened = vm.mutator_rest.execution.registers.len();
        assert!(widened > FILE_START, "the recursion grew the file: {widened}");
        assert!(vm.mutator_rest.execution.at_rest());
        vm.collect(&mut []);
        assert!(vm.mutator_rest.execution.cleared());
        vm.eval_source_raw("(register-probe 1)").unwrap();
        assert_eq!(vm.mutator_rest.execution.registers.len(), widened);
        assert!(vm.mutator_rest.execution.at_rest());
        vm.collect(&mut []);
        assert!(vm.mutator_rest.execution.cleared());
    }

    #[test]
    fn reader_call_preserves_identity_roots_and_suspended_registers() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun reader-probe (x) (garbage-collect) (setcar x 42) x)")
            .unwrap();
        let function = vm.intern("reader-probe");
        let value = vm.list_value(&[Value::NIL]);
        vm.mutator.external_roots.push(value);
        *vm.mutator.stack.test_vec() = vec![value, function];
        let registers = vm.mutator.stack.as_ptr();
        let collections = vm.gc.stats.collections;
        let result = vm.reader_call(function, &[value]).unwrap();
        assert_eq!(vm.cons_pair(result).unwrap().0.as_integer().unwrap(), 42);
        assert_eq!(vm.mutator.external_roots, vec![result]);
        assert_eq!(*vm.mutator.stack, [result, function]);
        assert_eq!(vm.mutator.stack.as_ptr(), registers);
        assert!(vm.gc.stats.collections > collections);
    }

    #[test]
    fn reader_call_preserves_exact_signal_and_throw() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun reader-signal (x) (signal 'arith-error x)) (defun reader-throw (x) (throw 'reader-tag x))")
            .unwrap();
        let data = vm.list_value(&[Value::TRUE]);
        let signal = vm.intern("reader-signal");
        assert!(vm.reader_call(signal, &[data]).is_err());
        let (condition, actual) = vm.pending_eval_escape().unwrap();
        assert_eq!(condition, vm.intern("arith-error"));
        assert_eq!(actual, data);
        let throw = vm.intern("reader-throw");
        assert!(vm.reader_call(throw, &[data]).is_err());
        let Some(Escape::Throw(tag, actual)) = vm.mutator.propagated_escape.as_ref() else {
            panic!("callback throw was flattened");
        };
        let (tag, actual) = (*tag, *actual);
        assert_eq!(tag, vm.intern("reader-tag"));
        assert_eq!(actual, data);
    }

    #[test]
    fn retained_registers_are_zeroed_on_success_error_and_apply() {
        let mut vm = Vm::new();
        vm.set_collection_floor(1);
        for (index, source) in [
            "(let ((x (cons 1 2))) (funcall (lambda (a) (cons a x)) 3))",
            "(apply (lambda (a b c) (cons a (cons b c))) '(1 2 3))",
            "(funcall (lambda (x) (car 1)) (cons 1 2))",
            "(condition-case nil (apply (lambda (&rest x) (car 1)) '(1 2 3)) (error 42))",
        ]
        .into_iter()
        .enumerate()
        {
            let f = vm.compile_source(source).unwrap();
            let result = vm.execute_raw(f);
            assert_eq!(result.is_err(), index == 2, "{source}: {result:?}");
            assert!(vm.mutator.stack.is_empty(), "idle storage must not be a root set");
            assert!(!vm.mutator_rest.execution.registers.is_empty());
            // Stale references may stay below the extent the run reports,
            // never past the next collection, which clears them first.
            assert!(vm.mutator_rest.execution.at_rest(), "retained storage holds a value past its run's extent: {source}");
            vm.collect(&mut []);
            assert!(vm.mutator_rest.execution.cleared(), "retained storage must not hold stale moving references: {source}");
        }
        let f = vm.compile_source("42").unwrap();
        vm.execute_raw(f).unwrap();
        let allocation = vm.mutator_rest.execution.registers.as_ptr();
        let capacity = vm.mutator_rest.execution.registers.capacity();
        for _ in 0..8 {
            assert_eq!(vm.execute_raw(f).unwrap().as_integer().unwrap(), 42);
            assert_eq!(vm.mutator_rest.execution.registers.as_ptr(), allocation);
            assert_eq!(vm.mutator_rest.execution.registers.capacity(), capacity);
        }
    }

    /// Redefining a warm named call (both a closure site and a primitive
    /// `direct_kernel` site) to a compiled macro — including wrapping the same
    /// primitive in a macro cons — signals GNU's `(invalid-function SYMBOL)`
    /// without running the expander, and restoring the function resumes calls.
    #[test]
    fn redefining_warm_direct_and_kernel_sites_to_macros_signals_invalid_function() {
        let mut vm = Vm::new();
        let out = vm
            .eval_source_raw(
                "(progn
                   (setq a1-effects 0)
                   (defun a1-fn (x) (+ x 10))
                   (defun a1-call-fn (x) (a1-fn x))
                   (fset 'a1-kern (symbol-function 'car))
                   (defun a1-call-kern (x) (a1-kern x))
                   (let* ((warm-fn (a1-call-fn 5))
                          (warm-kern (a1-call-kern '(7 . 8)))
                          (saved-fn (symbol-function 'a1-fn))
                          (saved-kern (symbol-function 'a1-kern)))
                     (fset 'a1-fn (cons 'macro (lambda (x) (setq a1-effects (1+ a1-effects)) (list '+ x 99))))
                     (let ((err-fn (condition-case e (a1-call-fn 5) (invalid-function e))))
                       (fset 'a1-kern (cons 'macro (lambda (x) (setq a1-effects (1+ a1-effects)) x)))
                       (let ((err-kern-closure (condition-case e (a1-call-kern '(7 . 8)) (invalid-function e))))
                         (fset 'a1-kern (cons 'macro saved-kern))
                         (let ((err-kern-prim (condition-case e (a1-call-kern '(7 . 8)) (invalid-function e))))
                           (fset 'a1-fn saved-fn)
                           (fset 'a1-kern saved-kern)
                           (list warm-fn warm-kern err-fn err-kern-closure err-kern-prim a1-effects (a1-call-fn 6) (a1-call-kern '(9 . 10))))))))",
            )
            .unwrap();
        assert_eq!(
            vm.display(out).unwrap(),
            "(15 7 (invalid-function a1-fn) (invalid-function a1-kern) (invalid-function a1-kern) 0 16 9)"
        );
    }
}

//! Register VM intermediate representation (`Op`, `Function`, `Builder`),
//! lambda-list validation, IR dump, capture pruning, and peephole optimizer.
use crate::{
    CaptureLayout, Form, GeneratedName, HashSet, LocalSpecials, NameMap, NameSet, Result, Value,
    Vm, macro_record,
};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, romacs_snapshot::Snapshot)]
pub(crate) enum Op {
    Const(usize, Value),
    Move(usize, usize),
    Cell(usize),
    ReadCell(usize, usize),
    WriteCell(usize, usize),
    Global(usize, usize),
    SetGlobal(usize, usize),
    Bind(usize, usize),
    Unbind(usize),
    /// A `let' binding `eval' compiled before its symbol was special
    /// (VM2-LATE-SPECIAL1): (slot, cell).  Bound dynamically when the
    /// symbol is special as the binding is made, its cell then holding
    /// `Value::UNBOUND', which the late reads and writes forward to the
    /// symbol's dynamic value; else the cell keeps the lexical value.
    BindLate(usize, usize),
    /// Ends a late binding: unbinds it when it was made dynamically. (cell)
    UnbindLate(usize),
    /// (destination, cell, slot): a late binding's value.
    ReadLate(usize, usize, usize),
    /// (cell, source, slot): sets a late binding.
    WriteLate(usize, usize, usize),
    /// (destination, cell): t when the late binding was made dynamically.
    LateForwarded(usize, usize),
    Jump(usize),
    Unless(usize, usize),
    Closure(usize, usize, usize),
    Define(usize, usize),
    DefineMacro(usize, usize),
    Call(usize, usize, usize, usize),
    Direct(usize, usize, usize, usize),
    /// A call GNU compiles to a byte code (sealed.rs): the primitive itself,
    /// never the function cell. (destination, symbol slot, first argument, count)
    Sealed(usize, usize, usize, usize),
    /// `romacs--map-list`'s turn: while the count at START+2 is a positive
    /// fixnum and the tail at START+1 a cons, call the function at FUNCTION
    /// with the tail's car, put at START, as `Call(dest, function, start, 1)`;
    /// else go to DONE. (destination, function, start, done)
    MapCall(usize, usize, usize, usize),
    /// `romacs--map-list`'s back edge: the tail at START+1 to its cdr, the
    /// count at START+2 one less, then a jump to LOOP. (start, loop)
    MapNext(usize, usize),
    Return(usize),
    Catch(usize, usize, usize),
    Condition(usize, Value, usize),
    PopHandlers(usize),
    Protect(usize, usize, usize),
    LeaveProtect(usize),
    ResumeExit,
}

impl Op {
    // Register operands only: slots, function ids, branch targets, and arities
    // are different coordinate spaces. Argument windows stay contiguous because
    // capture pruning removes only unused registers from the frame prefix.
    /// Every register operand, read where `map_registers` would rewrite: a
    /// call's argument window aside, which `window` gives whole.
    pub(crate) fn each_register(&self, visit: &mut impl FnMut(usize)) {
        match *self {
            Self::Const(d, _) | Self::Global(d, _) | Self::Closure(d, _, _) | Self::Condition(d, _, _)
            | Self::Protect(d, _, _) | Self::Direct(d, ..) | Self::Sealed(d, ..) => visit(d),
            Self::Move(d, s) | Self::ReadCell(d, s) | Self::WriteCell(d, s) | Self::ReadLate(d, s, _)
            | Self::WriteLate(d, s, _) | Self::LateForwarded(d, s) | Self::Call(d, s, _, _) | Self::MapCall(d, s, _, _)
            | Self::Catch(d, s, _) => {
                visit(d);
                visit(s);
            }
            Self::BindLate(_, r) | Self::UnbindLate(r) | Self::Cell(r) | Self::SetGlobal(_, r) | Self::Bind(_, r)
            | Self::Define(_, r) | Self::DefineMacro(_, r) | Self::Return(r) | Self::LeaveProtect(r)
            | Self::Unless(r, _) => visit(r),
            Self::Unbind(_) | Self::Jump(_) | Self::MapNext(..) | Self::PopHandlers(_) | Self::ResumeExit => {}
        }
    }
    /// A call's argument window: its first register and its count.
    pub(crate) fn window(&self) -> Option<(usize, usize)> {
        match *self {
            Self::Call(_, _, start, count) | Self::Direct(_, _, start, count) | Self::Sealed(_, _, start, count) => {
                Some((start, count))
            }
            // The argument, the tail and the count.
            Self::MapCall(_, _, start, _) | Self::MapNext(start, _) => Some((start, 3)),
            _ => None,
        }
    }
    pub(crate) fn map_registers(&mut self, map: &mut impl FnMut(usize) -> usize) {
        match self {
            Self::Const(d, _)
            | Self::Global(d, _)
            | Self::Closure(d, _, _)
            | Self::Condition(d, _, _)
            | Self::Protect(d, _, _) => *d = map(*d),
            Self::Move(d, s) | Self::ReadCell(d, s) | Self::WriteCell(d, s)
            | Self::ReadLate(d, s, _) | Self::WriteLate(d, s, _) | Self::LateForwarded(d, s) => {
                *d = map(*d);
                *s = map(*s);
            }
            Self::BindLate(_, r) | Self::UnbindLate(r) => *r = map(*r),
            Self::Cell(r)
            | Self::SetGlobal(_, r)
            | Self::Bind(_, r)
            | Self::Define(_, r)
            | Self::DefineMacro(_, r)
            | Self::Return(r)
            | Self::LeaveProtect(r)
            | Self::Unless(r, _) => *r = map(*r),
            Self::Call(d, target, start, _) | Self::MapCall(d, target, start, _) => {
                *d = map(*d);
                *target = map(*target);
                *start = map(*start);
            }
            Self::MapNext(start, _) => *start = map(*start),
            Self::Direct(d, _, start, _) | Self::Sealed(d, _, start, _) => {
                *d = map(*d);
                *start = map(*start);
            }
            Self::Catch(d, tag, _) => {
                *d = map(*d);
                *tag = map(*tag);
            }
            Self::Unbind(_)
            | Self::Jump(_)
            | Self::PopHandlers(_)
            | Self::ResumeExit => {}
        }
    }
    pub(crate) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        match self {
            Self::Const(_, v) | Self::Condition(_, v, _) => visit(v),
            _ => {}
        }
    }
}

#[derive(Clone, Debug, romacs_snapshot::Snapshot)]
pub(crate) struct Function {
    // Compiler-only derived metadata for newly compiled closure trees.
    pub(crate) capture_mutations: Vec<bool>,
    pub(crate) code: Vec<Op>,
    pub(crate) regs: usize,
    pub(crate) captures: usize,
    pub(crate) arity: usize,
    pub(crate) required: usize,
    pub(crate) rest: bool,
    pub(crate) sites: Vec<Vec<usize>>,
    /// R215: a body held UNEXPANDED until its first call, as GNU's evaluator
    /// holds an interpreted closure's body before macroexp.el is loaded.
    /// `code` is empty while this is present; every frame entry forces it.
    pub(crate) lazy: Option<Arc<LazyBody>>,
    /// The binding dialect for interpreting an empty capture environment.
    pub(crate) dynamic: Option<bool>,
    /// Slot 2 metadata in capture-register order, with the local special
    /// declarations. Code images do not record this layout.
    pub(crate) environment: Option<CaptureLayout>,
    /// A compiled-Lisp body not yet decoded (`compiled_lisp`), decoded at
    /// its first call (`decode_pending`). `code` is empty while it is here.
    pub(crate) pending: Option<Box<PendingBody>>,
    /// The lambda list as written, GNU's interpreted-closure slot 0
    /// (`(aref CLOSURE 0)', which `help-function-arglist' reads). Code
    /// images and source-cache entries holding a generated symbol do not
    /// record it.
    pub(crate) params: Option<Vec<Form>>,
    /// Its structural key (`closure_key`): closures of two lambdas with the
    /// same key and `equal` captures are `equal`, as GNU's are. None where
    /// the source has no canonical spelling; such closures compare by
    /// identity.
    pub(crate) key: Option<u128>,
    /// The function cells its compile expanded through, sorted
    /// (`macro_record`): empty for code no compile here made (images,
    /// compiled Lisp) and for a lazy body until it is forced.
    pub(crate) macros: Box<[macro_record::MacroUse]>,
}

/// A function body a compiled load left in its artifact's bytes
/// (`Vm::decode_pending`), with what the body names: a collection keeps
/// its VALUES (moving them with the heap) and CHILDREN alive, as it would
/// through decoded code.
#[derive(Clone, Debug, romacs_snapshot::Snapshot)]
pub(crate) struct PendingBody {
    pub(crate) bytes: Arc<Vec<u8>>,
    pub(crate) body: std::ops::Range<usize>,
    pub(crate) values: Vec<Value>,
    pub(crate) children: Vec<usize>,
    /// The artifact's names, as slots.
    pub(crate) names: Arc<Vec<usize>>,
}

/// The unexpanded body of a function defined in GNU's non-eager load regime
/// (src/lread.c:2183: `internal-macroexpand-for-load' not yet fbound).
///
/// `body` is ordinary heap Lisp data: the collector marks it through the
/// owning function's code mark and forwards it with every other code Value
/// (gc.rs). It is dropped, and so becomes garbage, when the body is compiled.
/// Everything else is compiler-owned Rust data and needs no tracing. The
/// captured lexical environment is NOT here: it is the closure's ordinary
/// capture vector, one register per visible lexical binding in `names` order.
#[derive(Clone, Debug, romacs_snapshot::Snapshot)]
pub(crate) struct LazyBody {
    pub(crate) body: Value,
    pub(crate) args: Vec<Form>,
    pub(crate) names: Vec<Name>,
    pub(crate) cells: Vec<bool>,
    /// Which of the captures are late bindings (`Binding::late'), and the
    /// binding each hides (`Binding::shadow').
    pub(crate) lates: Vec<bool>,
    pub(crate) shadows: Vec<Option<GeneratedName>>,
    pub(crate) local_specials: LocalSpecials,
    pub(crate) pending_specials: NameSet<String>,
    pub(crate) dynamic_scope: bool,
    /// A form whose expansion failed and was deferred to its reach (GNU
    /// expands each form when evaluation reaches it). Its own root is
    /// compiled strictly, so a failure signals instead of deferring again.
    pub(crate) deferred: bool,
    /// Compiled for `eval' (`evaluating'): its quoted objects are the very
    /// structure `eval' was handed, as GNU's interpreter evaluates it.
    pub(crate) evaluated: bool,
    /// A deferred form of a loading file's own (`Builder::file_level`).
    pub(crate) file_level: bool,
    /// Made while interpreting a source file (`Mutator::interpreting_source`).
    pub(crate) interpreting: bool,
}

impl LazyBody {
    /// The lexical environment the body compiles in: one binding per
    /// capture register, as the closure was made.
    pub(crate) fn outer(&self) -> NameMap<Name, Binding> {
        self.names
            .iter()
            .zip(&self.cells)
            .enumerate()
            .zip(self.lates.iter().zip(&self.shadows))
            .map(|((reg, (name, &cell)), (&late, &shadow))| (name.clone(), Binding { reg, cell, late, shadow }))
            .collect()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Binding {
    pub(crate) reg: usize,
    pub(crate) cell: bool,
    /// A late binding: its cell is read and written through the late ops
    /// (`Op::BindLate').
    pub(crate) late: bool,
    /// A late binding's view of the lexical binding of its name it hides,
    /// kept in the environment under this compiler name: while the late
    /// binding is dynamic, GNU's lexical lookups still find that one.
    pub(crate) shadow: Option<GeneratedName>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, romacs_snapshot::Snapshot)]
pub(crate) enum Name {
    Source(String),
    Generated(GeneratedName),
}

impl Name {
    pub(crate) fn source(&self) -> Option<&str> {
        match self {
            Self::Source(s) => Some(s),
            Self::Generated(_) => None,
        }
    }
}

pub(crate) struct Builder {
    pub(crate) code: Vec<Op>,
    pub(crate) next: usize,
    pub(crate) env: NameMap<Name, Binding>,
    pub(crate) sites: Vec<Vec<usize>>,
    pub(crate) local_specials: LocalSpecials,
    /// GNU's loader order for an unbound head (its loader is its
    /// interpreter): a top-level request (`compile`) or a form deferred to
    /// its reach, never a lambda body nested in one.
    pub(crate) loader_order: bool,
    /// A loading file's form itself (`compile` seeded with the file's
    /// specials), whose value-less defvars declare for the file's rest.
    pub(crate) file_level: bool,
}

impl Builder {
    pub(crate) fn reg(&mut self) -> usize {
        let r = self.next;
        self.next += 1;
        r
    }
    pub(crate) fn emit(&mut self, op: Op) -> usize {
        let i = self.code.len();
        self.code.push(op);
        i
    }
}

/// Validate a lambda list as `Vm::function` does and return
/// (positional parameters, required parameters, &rest present).
pub(crate) fn lambda_arity(args: &[Form]) -> Result<(usize, usize, bool)> {
    let mut positional = 0;
    let mut required = 0;
    let mut optional = false;
    let mut rest = false;
    for (i, arg) in args.iter().enumerate() {
        let name = arg.name()?;
        if name.source() == Some("&optional") && !optional && !rest {
            optional = true;
            continue;
        }
        if name.source() == Some("&rest") && !rest && i + 2 == args.len() {
            rest = true;
            continue;
        }
        // GNU binds a repeated name again; the last binding wins. Any other
        // `&' name is an ordinary parameter to it (funcall_lambda).
        if matches!(name.source(), Some("&optional" | "&rest")) {
            return Err("invalid lambda argument list".into());
        }
        if matches!(name.source(), Some("nil" | "t")) {
            return Err("cannot bind a constant".into());
        }
        if !optional && !rest {
            required += 1;
        }
        positional += 1;
    }
    if rest && positional == 0 {
        return Err("missing rest parameter".into());
    }
    Ok((positional - usize::from(rest), required, rest))
}

impl Vm {
    /// Read compiled data only: never enters Lisp, executes code, or warms caches.
    pub fn dump_ir(&self, entry: usize) -> Result<String> {
        use std::fmt::Write;
        self.require_live_function(entry)?;
        let mut out = format!("entry f{entry}\n");
        let mut symbols: Vec<usize> = self.names.slots().collect();
        symbols.sort_unstable();
        for slot in symbols {
            let _ = writeln!(&mut out, "symbol s{slot} = {}", self.symbol_names[slot]);
        }
        for (id, f) in self.functions.iter().enumerate() {
            let decoded;
            let f = if f.pending.is_some() {
                decoded = self.decode_pending(id)?;
                &decoded
            } else {
                f
            };
            let _ = writeln!(
                &mut out,
                "fn f{id} args={} required={} rest={} captures={} registers={}",
                f.arity, f.required, f.rest, f.captures, f.regs
            );
            for (pc, &op) in f.code.iter().enumerate() {
                let line = self.format_op(f, op)?;
                let _ = writeln!(&mut out, "  {pc:04} {line}");
            }
        }
        Ok(out)
    }

    fn format_op(&self, f: &Function, op: Op) -> Result<String> {
        Ok(match op {
            Op::Const(d, v) => format!("r{d} = const {}", self.display(v)?),
            Op::Move(d, s) => format!("r{d} = r{s}"),
            Op::Cell(r) => format!("r{r} = new-cell r{r}"),
            Op::ReadCell(d, s) => format!("r{d} = cell-value r{s}"),
            Op::WriteCell(d, s) => format!("cell-value r{d} = r{s}"),
            Op::Global(d, s) => format!("r{d} = value s{s}"),
            Op::Sealed(d, s, a, n) => format!("r{d} = sealed s{s} r{a}..+{n}"),
            Op::SetGlobal(s, r) => format!("value s{s} = r{r}"),
            Op::Bind(s, r) => format!("bind-special s{s} r{r}"),
            Op::Unbind(n) => format!("unbind {n}"),
            Op::BindLate(s, r) => format!("bind-late s{s} cell r{r}"),
            Op::UnbindLate(r) => format!("unbind-late cell r{r}"),
            Op::ReadLate(d, c, s) => format!("r{d} = late-value cell r{c} s{s}"),
            Op::WriteLate(c, v, s) => format!("late-value cell r{c} s{s} = r{v}"),
            Op::LateForwarded(d, c) => format!("r{d} = late-dynamic cell r{c}"),
            Op::Jump(to) => format!("jump {to:04}"),
            Op::Unless(r, to) => format!("unless r{r} jump {to:04}"),
            Op::Closure(d, function, site) => format!("r{d} = closure f{function} captures {:?}", f.sites[site]),
            Op::Define(s, r) => format!("function s{s} = r{r}"),
            Op::DefineMacro(s, r) => format!("macro s{s} = r{r}"),
            Op::Call(d, t, start, n) => format!("r{d} = funcall r{t} args r{start} count {n}"),
            Op::Direct(d, s, start, n) => format!("r{d} = call s{s} args r{start} count {n}"),
            Op::MapCall(d, t, start, done) => format!("r{d} = map-call r{t} cursor r{start} done {done:04}"),
            Op::MapNext(start, to) => format!("map-next cursor r{start} jump {to:04}"),
            Op::Return(r) => format!("return r{r}"),
            Op::Catch(d, tag, to) => format!("catch r{tag} -> r{d} resume {to:04}"),
            Op::Condition(d, conditions, to) => format!("condition {} -> r{d} resume {to:04}", self.display(conditions)?),
            Op::PopHandlers(n) => format!("pop-handlers {n}"),
            Op::Protect(d, cleanup, end) => format!("protect r{d} cleanup {cleanup:04} resume {end:04}"),
            Op::LeaveProtect(r) => format!("leave-protect r{r}"),
            Op::ResumeExit => "resume-exit".into(),
        })
    }
}

struct OpUses {
    reads: Vec<usize>,
    writes: Vec<usize>,
    targets: HashSet<usize>,
}

fn count_op_uses(code: &[Op], sites: &[Vec<usize>], regs: usize) -> OpUses {
    let mut u = OpUses { reads: vec![0; regs], writes: vec![0; regs], targets: HashSet::default() };
    for &op in code {
        match op {
            Op::Const(d, _) | Op::Global(d, _) => u.writes[d] += 1,
            Op::Move(d, s) | Op::ReadCell(d, s) | Op::ReadLate(d, s, _) | Op::LateForwarded(d, s) => {
                u.reads[s] += 1;
                u.writes[d] += 1;
            }
            Op::Cell(r) => { u.reads[r] += 1; u.writes[r] += 1; }
            Op::WriteCell(d, s) | Op::WriteLate(d, s, _) => { u.reads[d] += 1; u.reads[s] += 1; }
            Op::BindLate(_, r) | Op::UnbindLate(r) | Op::SetGlobal(_, r) | Op::Bind(_, r)
            | Op::Define(_, r) | Op::DefineMacro(_, r) | Op::Return(r) | Op::LeaveProtect(r) => u.reads[r] += 1,
            Op::Unless(r, target) => { u.reads[r] += 1; u.targets.insert(target); }
            Op::Jump(target) => { u.targets.insert(target); }
            Op::Closure(d, _, site) => {
                for &r in &sites[site] { u.reads[r] += 1; }
                u.writes[d] += 1;
            }
            Op::Call(d, t, start, n) => {
                u.reads[t] += 1;
                for r in start..start + n { u.reads[r] += 1; }
                u.writes[d] += 1;
            }
            // The cursor's three registers are read and written in turn.
            Op::MapCall(d, t, start, done) => {
                u.reads[t] += 1;
                for r in start..start + 3 { u.reads[r] += 1; u.writes[r] += 1; }
                u.writes[d] += 1;
                u.targets.insert(done);
            }
            Op::MapNext(start, to) => {
                for r in start..start + 3 { u.reads[r] += 1; u.writes[r] += 1; }
                u.targets.insert(to);
            }
            Op::Direct(d, _, start, n) | Op::Sealed(d, _, start, n) => {
                for r in start..start + n { u.reads[r] += 1; }
                u.writes[d] += 1;
            }
            Op::Catch(d, tag, target) => { u.writes[d] += 1; u.reads[tag] += 1; u.targets.insert(target); }
            Op::Condition(d, _, target) => { u.writes[d] += 1; u.targets.insert(target); }
            Op::Protect(d, cleanup, end) => { u.writes[d] += 1; u.targets.insert(cleanup); u.targets.insert(end); }
            Op::Unbind(_) | Op::PopHandlers(_) | Op::ResumeExit => {}
        }
    }
    u
}

fn forward_moves(code: &[Op], uses: &OpUses) -> Option<Vec<Option<Op>>> {
    let mut live: Vec<Option<Op>> = code.iter().copied().map(Some).collect();
    let mut changed = false;
    for (i, &op) in code.iter().enumerate() {
        if matches!(op, Op::Const(d, _) | Op::Move(d, _) if uses.reads[d] == 0)
            || matches!(op, Op::Move(d, s) if d == s)
        {
            live[i] = None;
            changed = true;
            continue;
        }
        if i == 0 || uses.targets.contains(&i) {
            continue;
        }
        if let Op::Move(d, s) = op {
            if uses.reads[s] != 1 || uses.writes[s] != 1 || d == s {
                continue;
            }
            let replacement = match live[i - 1] {
                Some(Op::Const(out, v)) if out == s => Some(Op::Const(d, v)),
                Some(Op::Move(out, r)) if out == s => Some(Op::Move(d, r)),
                Some(Op::ReadCell(out, r)) if out == s => Some(Op::ReadCell(d, r)),
                Some(Op::Global(out, slot)) if out == s => Some(Op::Global(d, slot)),
                Some(Op::Closure(out, f, site)) if out == s => Some(Op::Closure(d, f, site)),
                Some(Op::Call(out, t, a, n)) if out == s => Some(Op::Call(d, t, a, n)),
                Some(Op::MapCall(out, t, a, done)) if out == s => Some(Op::MapCall(d, t, a, done)),
                Some(Op::Direct(out, slot, a, n)) if out == s => Some(Op::Direct(d, slot, a, n)),
                Some(Op::Sealed(out, slot, a, n)) if out == s => Some(Op::Sealed(d, slot, a, n)),
                _ => None,
            };
            if let Some(replacement) = replacement {
                live[i - 1] = Some(replacement);
                live[i] = None;
                changed = true;
            }
        }
    }
    changed.then_some(live)
}

fn compact_ops(live: Vec<Option<Op>>, len: usize) -> Vec<Op> {
    let mut remap = vec![0; len + 1];
    let mut next = 0;
    for (i, op) in live.iter().enumerate() {
        remap[i] = next;
        next += usize::from(op.is_some());
    }
    remap[len] = next;
    live.into_iter()
        .flatten()
        .map(|op| match op {
            Op::Jump(t) => Op::Jump(remap[t]),
            Op::Unless(r, t) => Op::Unless(r, remap[t]),
            Op::MapCall(d, f, start, t) => Op::MapCall(d, f, start, remap[t]),
            Op::MapNext(start, t) => Op::MapNext(start, remap[t]),
            Op::Catch(d, tag, t) => Op::Catch(d, tag, remap[t]),
            Op::Condition(d, conditions, t) => Op::Condition(d, conditions, remap[t]),
            Op::Protect(d, cleanup, end) => Op::Protect(d, remap[cleanup], remap[end]),
            other => other,
        })
        .collect()
}

/// Local destination forwarding, with whole-function use counts and branch barriers.
/// Only dead pure stores disappear; calls/loads retain their errors and effects.
pub(crate) fn optimize(mut code: Vec<Op>, sites: &[Vec<usize>], regs: usize) -> Vec<Op> {
    loop {
        let uses = count_op_uses(&code, sites, regs);
        let Some(live) = forward_moves(&code, &uses) else {
            return code;
        };
        let len = code.len();
        code = compact_ops(live, len);
    }
}

/// Which of the first CAPTURES registers B's code and closure sites read:
/// a body's free variables after expansion and shadowing; all when KEEP.
pub(crate) fn used_captures(b: &mut Builder, captures: usize, keep: bool) -> Vec<bool> {
    let mut used = vec![keep; captures];
    for op in &mut b.code {
        op.map_registers(&mut |r| {
            if r < captures {
                used[r] = true;
            }
            r
        });
    }
    for &r in b.sites.iter().flatten() {
        if r < captures {
            used[r] = true;
        }
    }
    used
}

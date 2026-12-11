//! Source-addressed IR. Function IDs are stable; their constants remain GC roots.
use super::*;
use sha2::{Digest, Sha256};
mod prepared;
#[cfg(test)]
mod cache_tests;
pub use prepared::PreparedHandle;
const COMPILER: &str = concat!("vm2-source-ir-3:", env!("VM2_COMPILER_ID"));
#[derive(Clone, Copy, Default, Debug, romacs_snapshot::Snapshot)]
pub struct SourceCacheStats {
    pub hits: u64,
    pub compilations: u64,
    pub invalidations: u64,
    pub disk_hits: u64,
    /// `(lambda ...)' lists called as functions compiled (`lambda_list_closure').
    pub lambda_compiles: u64,
}
#[derive(Clone, romacs_snapshot::Snapshot)]
struct Entry {
    function: usize,
    macros: Vec<(usize, u64, String)>,
    specials: Vec<(String, SpecialKind)>,
    calls: Vec<(usize, bool)>,
}
/// A `(lambda ...)' list's compiled closure (`Vm::lambda_list_closure'):
/// the list as it was compiled (`lambda_snapshot'), and the world epoch it
/// was compiled in.
#[derive(romacs_snapshot::Snapshot)]
pub(super) struct LambdaList {
    snapshot: Vec<LambdaNode>,
    closure: Value,
    world: u64,
}
/// One mutable object of a lambda list, in the walk's order, as it was:
/// a cons with its car and cdr, a string with its text, a vector with its
/// elements. Children are held by identity, so replacing one, even with an
/// `equal' copy, is a change, as it is for GNU's interpreter, which
/// evaluates `(quote X)' to that X.
#[derive(romacs_snapshot::Snapshot)]
enum LambdaNode {
    Cons(Value, Value, Value),
    Text(Value, Vec<u8>, bool),
    Vector(Value, Vec<Value>),
}
impl LambdaList {
    /// Each Value the entry holds, to VISIT: its closure and every object
    /// and child its snapshot names. The collector traces them while the
    /// list lives, so none is freed and reused under the bits
    /// `lambda_unchanged` compares, and rewrites them when they move.
    pub(super) fn visit_values(&mut self, visit: &mut impl FnMut(&mut Value)) {
        visit(&mut self.closure);
        for node in &mut self.snapshot {
            match node {
                LambdaNode::Cons(node, car, cdr) => [node, car, cdr].into_iter().for_each(&mut *visit),
                LambdaNode::Text(node, ..) => visit(node),
                LambdaNode::Vector(node, items) => std::iter::once(node).chain(items).for_each(&mut *visit),
            }
        }
    }
}
/// Conses, strings and vectors a lambda list's snapshot holds at most; a
/// larger (or circular) list is compiled at each call.
const LAMBDA_WALK_LIMIT: usize = 4096;
#[derive(Default, romacs_snapshot::Snapshot)]
pub(super) struct SourceCache {
    entries: NameMap<String, Entry>,
    stats: SourceCacheStats,
    prepared: Vec<prepared::Prepared>,
    last_guard: Option<Entry>,
}
fn key(source: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(COMPILER.as_bytes());
    hash.update([0]);
    hash.update(source.as_bytes());
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in hash.finalize() {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 15) as usize] as char);
    }
    out
}
impl Vm {
    pub(super) fn cache_primitive(&mut self, p: Primitive, n: usize) -> Result<Value> {
        if n != 0 {
            return Err("wrong primitive arity".into());
        }
        match p {
            Primitive::CacheClear => {
                self.clear_source_cache();
                Ok(Value::NIL)
            }
            Primitive::CacheStats => {
                let s = self.source_cache.stats;
                let values = [
                    s.hits,
                    s.compilations,
                    s.invalidations,
                    s.disk_hits,
                    self.source_cache.entries.len() as u64,
                ];
                let values = values
                    .into_iter()
                    .map(|v| Value::integer(v as i64))
                    .collect::<Result<Vec<_>>>()?;
                Ok(self.allocate_object(data::Object::Vector(values)))
            }
            Primitive::CacheEntries => {
                let mut keys: Vec<_> = self.source_cache.entries.keys().cloned().collect();
                keys.sort();
                let values = keys
                    .into_iter()
                    .map(|s| self.literal(&Form::String(s)))
                    .collect::<Result<Vec<_>>>()?;
                Ok(self.allocate_object(data::Object::Vector(values)))
            }
            _ => unreachable!(),
        }
    }
    pub fn source_cache_stats(&self) -> SourceCacheStats {
        self.source_cache.stats
    }
    pub fn clear_source_cache(&mut self) {
        self.source_cache.entries.clear();
        self.source_cache.last_guard = None;
    }
    // This cache already exists; bound its roots rather than letting distinct
    // request texts keep the entire session alive. Prepared handles stay pinned.
    fn trim_source_cache(&mut self) {
        if self.source_cache.entries.len() >= 256 {
            self.source_cache.entries.clear();
        }
    }
    pub(super) fn source_code_roots(&self, roots: &mut Vec<usize>) {
        roots.extend(self.source_cache.entries.values().map(|e| e.function));
        roots.extend(self.source_cache.prepared.iter().map(|p| p.function));
    }
    fn cache_valid(&self, e: &Entry) -> bool {
        e.macros.iter().all(|(s, v, stamp)| {
            self.is_macro(*s)
                && self.slots[*s].version == *v
                && self.macro_stamp(*s).as_ref() == Some(stamp)
        }) && e
            .specials
            .iter()
            .all(|(s, v)| self.special_kind(s) == *v)
            && e.calls.iter().all(|(s, v)| self.call_is_macro(*s) == *v)
    }
    pub(super) fn cached_submission(&mut self, source: &str) -> Option<usize> {
        if self.source_cache.entries.is_empty() {
            return None;
        }
        let k = key(source);
        let e = self.source_cache.entries.get(&k)?;
        if self.cache_valid(e) {
            self.source_cache.stats.hits += 1;
            Some(e.function)
        } else {
            self.source_cache.entries.remove(&k);
            self.source_cache.stats.invalidations += 1;
            None
        }
    }
    /// Compile FORM as request code with the guard that says when a cached
    /// copy of it is stale: the macros it expanded, the special-ness of the
    /// symbols it names, and which of its calls are macro calls.
    fn compile_guarded(&mut self, form: &Form) -> Result<(usize, Vec<usize>, Entry)> {
        self.macro_record.expansions = 0;
        // Only a guarded compile collects what its expansions name: a load
        // or `eval` keeps no guard, so it pays no walk.
        let outer = self.mutator.expanded_symbols.replace(NameSet::default());
        // REENTRY(compile_request, held): an open compiler builder holds collection
        let compiled = self.compile_request(form);
        let expanded = std::mem::replace(&mut self.mutator.expanded_symbols, outer).unwrap_or_default();
        // An enclosing guarded compile depends on these expansions too.
        if let Some(outer) = &mut self.mutator.expanded_symbols {
            outer.extend(expanded.iter().cloned());
        }
        let (function, compiled) = compiled?;
        self.source_cache.stats.compilations += 1;
        let mut names = NameSet::default();
        collect_symbols(form, &mut names);
        names.extend(expanded);
        for f in compiled.iter().map(|&id| &self.functions[id]) {
            for op in &f.code {
                if let Op::Global(_, s) | Op::Bind(s, _) | Op::SetGlobal(s, _)
                    | Op::BindLate(s, _) | Op::ReadLate(_, _, s) | Op::WriteLate(_, _, s) = *op {
                    names.insert(self.symbol_names[s].clone());
                }
            }
        }
        let mut specials: Vec<_> = names
            .into_iter()
            .map(|s| {
                let v = self.special_kind(&s);
                (s, v)
            })
            .collect();
        specials.sort();
        let mut calls: Vec<_> = specials
            .iter()
            .map(|(name, _)| {
                let slot = self.slot(name);
                (slot, self.call_is_macro(slot))
            })
            .collect();
        calls.extend(
            compiled
                .iter()
                .map(|&id| &self.functions[id])
                .flat_map(|f| &f.code)
                .filter_map(|op| {
                    if let Op::Direct(_, s, _, _) = *op {
                        Some((s, self.call_is_macro(s)))
                    } else {
                        None
                    }
                }),
        );
        calls.sort_unstable();
        calls.dedup();
        let record = std::mem::take(&mut self.macro_record.request);
        let macros = self.macro_guard(record);
        let e = Entry {
            function,
            macros,
            specials,
            calls,
        };
        Ok((function, compiled, e))
    }
    /// eval.c funcall_lambda's reading of a `(lambda ARGS . BODY)' list
    /// called as a function: the closure evaluating LIST makes in GNU's
    /// dynamic dialect (`eval_primitive'). It is reused while LIST is still
    /// the text it was compiled from (`lambda_unchanged') and no function cell
    /// has changed since (`world_version', which every `defun', `defmacro',
    /// `defalias' and `fset' advances): its macros, its inner lambdas' too,
    /// expand once per definition, as GNU expands a closure's, not on every
    /// call as GNU's interpreter does with a list (ledger/divergences
    /// VM2-LAMBDA-LIST-EXPAND). In that dialect every binding is dynamic,
    /// so special declarations change nothing it compiled.
    pub(super) fn lambda_list_closure(&mut self, list: Value) -> Result<Value> {
        if let Some(entry) = self.lambda_lists.get(&list.0)
            && entry.world == self.world_version
            && self.lambda_unchanged(list, &entry.snapshot)
        {
            return Ok(entry.closure);
        }
        // Compiling runs macro expanders, which may collect: LIST is the key
        // and the snapshot's source after it.
        let frame = self.root_frame(&[list]);
        // REENTRY(eval_primitive, rooted): LIST is in a RootFrame across the compile and read back; the closure is its result
        let result = self.eval_primitive(&[list, Value::NIL]);
        let [list] = self.release_frame(frame);
        let closure = result?;
        self.source_cache.stats.lambda_compiles += 1;
        // After the compile: a definition an expander made is part of what
        // this code was compiled against, not a later change.
        let world = self.world_version;
        // The entry lives while LIST does (`Vm::weak_round`), and a moving
        // collection rewrites it.
        if let Some(snapshot) = self.lambda_snapshot(list) {
            self.lambda_lists.insert(list.0, LambdaList { snapshot, closure, world });
        }
        Ok(closure)
    }
    /// Whether LIST is still as SNAPSHOT (`lambda_snapshot') recorded it:
    /// the same walk, compared object by object as it goes.
    fn lambda_unchanged(&self, list: Value, snapshot: &[LambdaNode]) -> bool {
        let mut recorded = snapshot.iter();
        let mut pending = vec![list];
        while let Some(value) = pending.pop() {
            if value == Value::NIL || value == Value::TRUE {
                continue;
            }
            let same = match value.tag() {
                3 => match (self.cons_pair(value), recorded.next()) {
                    (Ok((car, cdr)), Some(LambdaNode::Cons(node, was_car, was_cdr))) => {
                        pending.push(cdr);
                        pending.push(car);
                        (*node, *was_car, *was_cdr) == (value, car, cdr)
                    }
                    _ => false,
                },
                0 => match self.object_if(value) {
                    Some(data::Object::String(text) | data::Object::RawString(text)) => matches!(recorded.next(),
                        Some(LambdaNode::Text(node, bytes, multibyte))
                            if *node == value && bytes.as_slice() == text.bytes() && *multibyte == text.is_multibyte()),
                    Some(data::Object::Vector(items)) => match recorded.next() {
                        Some(LambdaNode::Vector(node, was)) if *node == value && was == items => {
                            pending.extend(items.iter().rev().copied());
                            true
                        }
                        _ => false,
                    },
                    _ => true,
                },
                _ => true,
            };
            if !same {
                return false;
            }
        }
        recorded.next().is_none()
    }
    /// LIST's mutable objects as they are now, depth first: what a later
    /// call compares to decide the list is unchanged. None past
    /// `LAMBDA_WALK_LIMIT' objects, which a circular list reaches.
    fn lambda_snapshot(&self, list: Value) -> Option<Vec<LambdaNode>> {
        let mut nodes = Vec::new();
        let mut pending = vec![list];
        while let Some(value) = pending.pop() {
            if nodes.len() == LAMBDA_WALK_LIMIT {
                return None;
            }
            if value == Value::NIL || value == Value::TRUE {
                continue;
            }
            match value.tag() {
                3 => {
                    let (car, cdr) = self.cons_pair(value).ok()?;
                    nodes.push(LambdaNode::Cons(value, car, cdr));
                    pending.push(cdr);
                    pending.push(car);
                }
                0 => match self.object_if(value) {
                    Some(data::Object::String(text) | data::Object::RawString(text)) => {
                        nodes.push(LambdaNode::Text(value, text.bytes().to_vec(), text.is_multibyte()));
                    }
                    Some(data::Object::Vector(items)) => {
                        nodes.push(LambdaNode::Vector(value, items.clone()));
                        pending.extend(items.iter().rev().copied());
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        Some(nodes)
    }
    /// Code for FORM, a datum evaluated again and again (a mode-line
    /// `:eval' form): compiled once and cached by its structure while its
    /// guard holds. GNU evaluates the same object each time, so its
    /// constants are shared across evaluations as GNU's are. A datum
    /// holding an uninterned symbol or an object with no spelling has no
    /// structural key (the stamp writes neither): None.
    pub(super) fn cached_datum(&mut self, form: &Form) -> Result<Option<usize>> {
        if contains_identity(form) {
            return Ok(None);
        }
        // NUL never starts source text, so datum keys stay apart from it.
        let source = format!("\0datum\0{}", form_stamp(std::slice::from_ref(form)));
        if let Some(f) = self.cached_submission(&source) {
            return Ok(Some(f));
        }
        // REENTRY(compile_guarded, held): an open compiler builder holds collection
        let (function, _, e) = self.compile_guarded(form)?;
        self.trim_source_cache();
        self.source_cache.entries.insert(key(&source), e);
        Ok(Some(function))
    }
    pub(super) fn cached_source_form(&mut self, source: &str, form: &Form) -> Result<usize> {
        // A loading file's form declares its value-less defvars for the
        // file's rest (`Builder::file_level'); the same text evaluated
        // elsewhere does not: they compile apart, under keys apart.
        let file_level = self.mutator.file_level_request;
        let namespaced;
        let source = if file_level {
            namespaced = format!("\0file\0{source}");
            namespaced.as_str()
        } else {
            source
        };
        if let Some(f) = self.cached_submission(source) {
            self.mutator.file_level_request = false;
            return Ok(f);
        }
        let k = key(source);
        // REENTRY(compile_guarded, held): an open compiler builder holds collection
        let (function, compiled, e) = self.compile_guarded(form)?;
        self.source_cache.last_guard = Some(e.clone());
        // Arbitrary macro code can read mutable state: only constant expansions
        // are reusable until a complete expansion-effect tracker exists.
        // A lazily held body (R215) is mutable state: never reuse or persist it.
        let immutable = compiled.iter().all(|&id| self.functions[id].lazy.is_none())
            && compiled
            .iter()
            .map(|&id| &self.functions[id])
            .flat_map(|f| &f.code)
            .all(|op| {
                let Op::Const(_, v) = *op else { return true };
                matches!(v.tag(), 1 | 2 | 7)
                    || v == Value::NIL
                    || matches!(self.object_if(v), Some(data::Object::Float(_)))
            });
        if immutable
            && e.macros
                .iter()
                .all(|(s, _, stamp)| !stamp.is_empty() && self.constant_macro(*s))
        {
            self.trim_source_cache();
            self.source_cache.entries.insert(k, e);
        }
        Ok(function)
    }
    /// The cache's guard over a request's record (`MacroRecord::request`):
    /// the cells its root function and the eager lambdas in it expanded
    /// through, a nested request's apart, each with its version and the
    /// stamp of the constant macro it held. `cache_valid` holds every cell to
    /// both, so a cell with no stamp (an alias link, a compiler-macro
    /// handler, a macro whose expander computes) leaves the entry never
    /// valid: such a request compiles again each time, as one through an
    /// alias always has.
    fn macro_guard(&self, record: Vec<crate::macro_record::MacroUse>) -> Vec<(usize, u64, String)> {
        record.into_iter().map(|(s, v)| (s, v, self.macro_stamp(s).unwrap_or_default())).collect()
    }
    fn macro_stamp(&self, slot: usize) -> Option<String> {
        if !self.constant_macro(slot) {
            return None;
        }
        let i = self.slots[slot].function.index_if(4)?;
        let f = &self.functions[self.closures[i].function];
        let forms = f
            .code
            .iter()
            .filter_map(|op| {
                if let Op::Const(_, v) = *op {
                    Some(self.source_form(v, 0))
                } else {
                    None
                }
            })
            .collect::<Result<Vec<_>>>()
            .ok()?;
        Some(form_stamp(&forms))
    }
    fn constant_macro(&self, slot: usize) -> bool {
        if !self.generated_slots.is_empty() {
            return false;
        }
        let Some(i) = self.slots[slot].function.index_if(4) else {
            return false;
        };
        let Some(c) = self.closures.get(i) else {
            return false;
        };
        c.captures.is_empty()
            && self.functions[c.function].lazy.is_none()
            && self.functions[c.function]
                .code
                .iter()
                .all(|op| matches!(op, Op::Const(..) | Op::Move(..) | Op::Return(..)))
    }
    pub(super) fn expand_macro(&mut self, form: &Form) -> Result<Option<Form>> {
        let Form::List(items) = form else {
            return Ok(None);
        };
        let Some(head) = items.first().and_then(|head| self.head_slot(head)) else {
            return Ok(None);
        };
        // REENTRY(call_macro, clean): ITEMS are forms; the macro is looked up again after the load
        let Some((slot, function)) = self.call_macro(head)? else {
            return Ok(None);
        };
        // The standard backquote needs no call: a malformed template goes
        // on to signal from it (VM2-BACKQUOTE). Only by its reader spelling,
        // which `datum_form' keeps as a template; a `backquote' in an `eval'
        // datum may have had its quotations taken whole.
        if let [Form::Sym(head), template] = items.as_slice()
            && head == "`"
            && self.standard_backquote(function)
            && let Ok(part) = expand::Walk::standard().template(template, 0)
        {
            if let Some(names) = &mut self.mutator.expanded_symbols {
                collect_symbols(&part.form, names);
            }
            return Ok(Some(part.form));
        }
        // Inside a compilation, the open builder holds collection while it
        // keeps unrooted constants. ITEMS are forms, whose objects are
        // rooted, and the expander roots FUNCTION and the arguments.
        let arguments = items[1..].iter().map(|form| self.literal(form)).collect::<Result<Vec<_>>>()?;
        // REENTRY(run_expander, clean): FUNCTION and the literal arguments are the call's own, rooted by it
        let value = self.run_expander(slot, function, &arguments)?;
        // Converting the expansion runs no Lisp; its objects are rooted.
        let form = self.expansion_form(value, 0)?;
        if let Some(names) = &mut self.mutator.expanded_symbols {
            collect_symbols(&form, names);
        }
        Ok(Some(form))
    }
    /// `expand_macro` for a top-level form, a Lisp value: the form rooted at
    /// FRAME's slot I is replaced by its expansion there; false when it has
    /// none. Nothing holds collection at a form's top level, so the form is
    /// read from its root again after anything that may run Lisp, and its
    /// arguments go to the expander as the reader made them, as GNU's
    /// `macroexpand' passes them. SOURCE when the form is the reader's datum
    /// as read: only the backquote's template needs its spelling.
    pub(super) fn expand_rooted(&mut self, frame: &crate::gc::RootFrame, i: usize, source: bool) -> Result<bool> {
        let Ok((head, _)) = self.cons_pair(self.rooted(frame, i)) else {
            return Ok(false);
        };
        let Some(head) = head.index_if(7).and_then(|slot| slot.checked_sub(1)) else {
            return Ok(false);
        };
        // REENTRY(call_macro, rooted): the form is FRAME's, read again below
        let Some((slot, function)) = self.call_macro(head)? else {
            return Ok(false);
        };
        let form = self.rooted(frame, i);
        if head == self.known_slot(Known::Backquote) && self.standard_backquote(function) {
            let datum = if source { self.source_form(form, 0) } else { self.expansion_form(form, 0) };
            if let Ok(Form::List(items)) = datum
                && let [_, template] = items.as_slice()
                && let Ok(part) = expand::Walk::standard().template(template, 0)
            {
                let value = self.literal(&part.form)?;
                self.set_rooted(frame, i, value);
                return Ok(true);
            }
        }
        // The argument list, walked without allocating: no collection can
        // move it before the expander roots it. An improper or circular one
        // is no macro call here, as a dotted form is none; converting the
        // form reports it.
        let Some(arguments) = self.proper_list(self.cons_pair(form)?.1) else {
            return Ok(false);
        };
        // REENTRY(run_expander, rooted): the arguments were read from FRAME's form just before; the call roots them
        let value = self.run_expander(slot, function, &arguments)?;
        self.collect_expanded(value)?;
        self.set_rooted(frame, i, value);
        Ok(true)
    }
    /// What a guarded compile records of an expansion compiled as a datum:
    /// the names it spells (`compile_guarded`).
    pub(crate) fn collect_expanded(&mut self, expansion: Value) -> Result<()> {
        if self.mutator.expanded_symbols.is_some() {
            let form = self.expansion_form(expansion, 0)?;
            if let Some(names) = &mut self.mutator.expanded_symbols {
                collect_symbols(&form, names);
            }
        }
        Ok(())
    }
    /// LIST's elements, or None when it is improper or circular.
    pub(crate) fn proper_list(&self, list: Value) -> Option<Vec<Value>> {
        let mut items = vec![];
        let (mut tail, mut tortoise) = (list, list);
        while let Some((item, next)) = self.cons_pair_if(tail) {
            items.push(item);
            tail = next;
            if items.len() % 2 == 0 {
                tortoise = self.cons_pair_if(tortoise)?.1;
                if tail == tortoise {
                    return None;
                }
            }
        }
        (tail == Value::NIL).then_some(items)
    }
    /// The macro a call headed by the symbol at HEAD expands through now,
    /// its macro autoload loaded first, and the expansion counted and
    /// recorded; None when the call is no macro call.
    pub(crate) fn call_macro(&mut self, head: usize) -> Result<Option<(usize, Value)>> {
        // GNU Fmacroexpand (eval.c:1290-1305) follows symbol aliases to the
        // last symbol whose cell is not a symbol, then (eval.c:1326)
        // `autoload_do_load (def, sym, Qmacro)' loads that symbol's file if
        // its cell is a macro autoload; a function's autoload is left alone
        // and the form compiles as a call.
        if self.macros_inhibited {
            return Ok(None);
        }
        let slot = self.macro_alias_end(head);
        if !self.is_macro(slot) && self.autoload_macro(self.slots[slot].function) {
            let fundef = self.slots[slot].function;
            let symbol = Value::reference(slot + 1, 7);
            let macro_only = self.intern("macro");
            // The load's forms hand back what leaves them, as a nested
            // load's do (`nested_then`): a quit taken inside one included.
            self.mutator.propagated_escape = None;
            self.loader.propagate += 1;
            // REENTRY(autoload_do_load, clean): the caller's form is a form or rooted; the macro is looked up again after the load
            let loaded = self.autoload_do_load(fundef, symbol, macro_only);
            self.loader.propagate -= 1;
            if let Err(error) = loaded {
                // A quit from C-g still unwinds: its escape stays, as an
                // expander's does (`run_expander`), for the expansion's
                // caller to defer to the form's reach (`expansion_failed`)
                // or carry on, not to be dropped for a retry that loads the
                // file again behind it.
                if self.mutator.quit_unwinding {
                    return Err(error);
                }
                // Any other: compilation fails here with the load's condition as text;
                // its structured escape belongs to no engine and must not
                // outlive this request (it would replace a later signal).
                return Err(match self.mutator.propagated_escape.take() {
                    Some(threaded::Escape::Signal(condition, data)) => self.condition_text(condition, data),
                    Some(threaded::Escape::Error { object, .. }) => {
                        self.retire_thrown_no_catch(object);
                        error
                    }
                    _ => error,
                });
            }
        }
        // The load may have made the symbol an alias (eval.c:1326-1332 uses
        // the definition autoload_do_load returns, the end of that chain).
        let slot = self.macro_alias_end(head);
        if !self.is_macro(slot) {
            return Ok(None);
        }
        // An alias head counts as an expansion of its own (VM2's former
        // limit counted it before testing, then the macro).
        self.macro_record.expansions += 1 + usize::from(slot != head);
        if self.mutator.expanding.len() >= 128 || self.macro_record.expansions > 4096 {
            return Err("macro expansion limit exceeded".into());
        }
        self.record_alias_chain(head, slot);
        Ok(Some((slot, self.slots[slot].function)))
    }
    /// Call the expander FUNCTION of the macro at SLOT on ARGUMENTS.
    pub(crate) fn run_expander(&mut self, slot: usize, function: Value, arguments: &[Value]) -> Result<Value> {
        self.mutator.expanding.push(slot);
        // R215: in GNU's non-eager regime an expansion runs when the form
        // is reached, so the macro's own condition is what the caller
        // sees. Keep it structured instead of flattening it to text.
        // Eager expansion can also run inside `eval`: its Lisp condition
        // must cross back to the calling engine, not become plain text.
        self.mutator.propagate_next = true;
        // REENTRY(call_macro_expander, clean): FUNCTION and the arguments are the call's own, rooted by it
        let value = self.call_macro_expander(function, arguments);
        self.mutator.propagate_next = false;
        self.mutator.expanding.pop();
        value.map_err(|error| match &self.mutator.propagated_escape {
            Some(threaded::Escape::Signal(condition, data)) => {
                let (condition, data) = (*condition, *data);
                self.condition_text(condition, data)
            }
            _ => error,
        })
    }
    /// A signal's condition and data as compilation reports it: `(NAME DATA...)'.
    fn condition_text(&self, condition: Value, data: Value) -> String {
        let name = self.display(condition).unwrap_or_default();
        let data = self.display(data).unwrap_or_default();
        format!("({name}{})", data.strip_prefix('(').and_then(|d| d.strip_suffix(')')).filter(|d| !d.is_empty()).map(|d| format!(" {d}")).unwrap_or_default())
    }
}
impl Vm {
    /// Whether FUNCTION is the `backquote' the bootstrap left, over the
    /// native `backquote-process' and the standard marker symbols: a
    /// redefinition, advice or other marker goes through the macro.
    pub(crate) fn standard_backquote(&self, function: Value) -> bool {
        let cell = |name: &str| self.names.get(name).map(|&slot| self.slots[slot].function);
        let symbol = |name: &str| self.names.get(name).map(|&slot| Value::reference(slot + 1, 7));
        let marks = |variable: &str, mark: &str| {
            self.names.get(variable).map(|&slot| self.var(slot)) == symbol(mark)
        };
        let (Some(process), Some(native)) = (cell("backquote-process"), cell("romacs--backquote-process")) else { return false };
        let (Some(backquote), Some(property)) = (symbol("backquote"), symbol("romacs--standard-macro")) else { return false };
        process == native && self.symbol_property(backquote, property).is_ok_and(|standard| standard == function)
            && marks("backquote-unquote-symbol", ",") && marks("backquote-splice-symbol", ",@")
            && marks("backquote-backquote-symbol", "`")
    }
    /// Whether a call headed by SLOT expands as a macro now: the end of its
    /// alias chain is a macro or a macro autoload. A cached compilation is
    /// valid only while this is unchanged for every symbol it mentions, so a
    /// call through an alias is recompiled when the alias target, or any
    /// alias in between, becomes a macro.
    fn call_is_macro(&self, slot: usize) -> bool {
        let end = self.macro_alias_end(slot);
        self.is_macro(end) || (!self.macros_inhibited && self.autoload_macro(self.slots[end].function))
    }
    /// The last symbol of SLOT's alias chain: GNU Fmacroexpand's `sym' after
    /// its `while (SYMBOLP (def))' walk. A cycle stops where it closes.
    pub(super) fn macro_alias_end(&self, slot: usize) -> usize {
        let mut slot = slot;
        for _ in 0..self.slots.len() {
            let Some(next) = self.alias_step(slot) else { break };
            slot = next;
        }
        slot
    }
    /// The symbol SLOT's cell aliases, None where its chain ends: at a
    /// macro, or a cell that holds no symbol.
    fn alias_step(&self, slot: usize) -> Option<usize> {
        let f = self.slots[slot].function;
        let ends = f.tag() != 7 || f == Value::NIL || f == Value::UNBOUND || self.is_macro(slot);
        (!ends).then(|| f.payload() as usize - 1)
    }
    /// Record an expansion through HEAD's cell, just resolved to END: every
    /// link of its alias chain and the macro at its end, as they are now.
    pub(super) fn record_alias_chain(&mut self, head: usize, end: usize) {
        if head == end {
            self.record_macro_use(head);
        } else {
            let cells = self.alias_cells(head);
            self.record_macro_uses(&cells);
        }
    }
    /// SLOT's cell and each alias link after it to the end of its chain, as
    /// `macro_alias_end` walks it, with their versions now.
    pub(super) fn alias_cells(&self, slot: usize) -> Vec<crate::macro_record::MacroUse> {
        let mut cells = vec![(slot, self.slots[slot].version)];
        let mut at = slot;
        for _ in 0..self.slots.len() {
            let Some(next) = self.alias_step(at) else { break };
            at = next;
            cells.push((at, self.slots[at].version));
        }
        cells
    }
}
/// Whether FORM names something by identity rather than by spelling: an
/// uninterned symbol or an object with no source spelling.
fn contains_identity(form: &Form) -> bool {
    match form {
        Form::Object(_) | Form::Generated(_) => true,
        Form::List(items) | Form::Vector(items) => items.iter().any(contains_identity),
        Form::Dotted(items, tail) => items.iter().any(contains_identity) || contains_identity(tail),
        _ => false,
    }
}
fn form_stamp(forms: &[Form]) -> String {
    serde_json::Value::Array(forms.iter().map(form_json).collect()).to_string()
}
fn form_json(f: &Form) -> serde_json::Value {
    use serde_json::{Value as J, json};
    match f {
        Form::Generated(_) | Form::Object(_) => J::Null,
        Form::Int(n) => json!(["i", n]),
        Form::Float(n) => json!(["f", n.to_bits()]),
        Form::Sym(s) => json!(["s", s]),
        Form::String(s) => json!(["t", s]),
        Form::Bytes(bytes) => json!(["b", bytes]),
        Form::List(a) => json!(["l", a.iter().map(form_json).collect::<Vec<_>>()]),
        Form::Vector(a) => json!(["v", a.iter().map(form_json).collect::<Vec<_>>()]),
        Form::Dotted(a, t) => json!(["d", a.iter().map(form_json).collect::<Vec<_>>(), form_json(t)]),
    }
}
fn collect_symbols(f: &Form, out: &mut NameSet<String>) {
    match f {
        Form::Sym(s) => {
            out.insert(s.clone());
        }
        Form::List(a) | Form::Vector(a) => {
            for f in a {
                collect_symbols(f, out);
            }
        }
        Form::Dotted(a, t) => {
            for f in a {
                collect_symbols(f, out);
            }
            collect_symbols(t, out);
        }
        _ => {}
    }
}

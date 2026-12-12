//! Verify mode's reference marker (design note gc-smooth.md 4.7): a second,
//! plain account of what a collection must keep, sharing no tracing code with
//! the marker (gc.rs, gc_mark.rs). Its roots are read again from the VM's
//! fields, and its walk is one worklist over strong edges: an object's children
//! come from its own `visit_values', the visitor a moving collection rewrites
//! through, which moving stress proves apart from either marker.
//!
//! It does not follow a weak table's entries or those of `lambda_lists`
//! (ephemerons too), the finalizers a collection dooms, symbols only their
//! own obarray holds unless reached, nor the symbols code names: what it
//! reaches is a floor of what must live, and the mark must have reached all
//! of it. A miss is a reachable entry the sweep would free.
//! An undo list it walks as the collection has left it (`Vm::undo_round'),
//! whole: all that is still on the list is what the mark had to keep.
//!
//! What it cannot see: an omission in what it shares with the marker, each
//! kind's `visit_values' and the accessors of root sources
//! (`source_code_roots', `Charsets::trace', `Forwarded::visit_values',
//! `Op::visit_values'), whose own guard is moving stress, which rewrites
//! through them; and a field that holds Values but is in no root list at all,
//! this one, the marker's or a compaction's.
use super::*;

/// What the reference walk reached, by table, function, region and the
/// symbols of obarrays of their own.
struct Reached {
    tables: [Vec<bool>; 4],
    functions: Vec<bool>,
    regions: Vec<bool>,
    symbols: HashSet<usize>,
}

const TABLES: [&str; 4] = ["conses", "closures", "cells", "objects"];

impl Vm {
    /// Panic unless the mark reached everything the reference walk does from
    /// ROOTS: every entry is marked, and every function, region and obarray
    /// symbol is in CODE, REGIONS and SYMBOLS, the mark's own.
    pub(super) fn check_reachable(&mut self, roots: &[Value], code: &[bool], regions: &[bool], symbols: &HashSet<usize>) {
        self.check_order_live();
        let reached = self.reference_walk(roots);
        let marked = [self.conses.marks().collect::<Vec<_>>(), self.closures.marks().collect(), self.cells.marks().collect(), self.objects.marks().collect()];
        for (t, (reached, marked)) in reached.tables.iter().zip(&marked).enumerate() {
            if let Some(i) = reached.iter().zip(marked).position(|(&r, &m)| r && !m) {
                panic!("the reference marker reached {} entry {i}, which the mark did not", TABLES[t]);
            }
        }
        if let Some(id) = reached.functions.iter().enumerate().position(|(id, &r)| r && !code.get(id).copied().unwrap_or(true)) {
            panic!("the reference marker reached function {id}, which the mark did not");
        }
        if let Some(id) = reached.regions.iter().enumerate().position(|(id, &r)| r && !regions.get(id).copied().unwrap_or(true)) {
            panic!("the reference marker reached region {id}, which the mark did not");
        }
        if let Some(slot) = reached.symbols.iter().find(|slot| !symbols.contains(slot)) {
            panic!("the reference marker reached obarray symbol {slot}, which the mark did not");
        }
    }

    /// Each linked buffer is live and knows its node. A kill takes its
    /// buffer out of the order before it dies.
    fn check_order_live(&self) {
        for (node, buffer) in self.buffer_order.linked() {
            assert!(self.buffer_state(buffer).is_ok_and(|s| s.live), "the buffer order holds {buffer:?}, which is not a live buffer");
            assert_eq!(self.order_node(buffer), Some(node), "buffer {buffer:?} does not know its node in the order");
        }
    }

    /// The minor oracle. Panic unless a minor's mark holds every young entry
    /// the reference walk reaches from ROOTS: each is marked, or old (a minor
    /// that gave up promoted them all, and none is young). What it reaches
    /// is what a full mark would keep, so a miss is a young entry the minor's
    /// sweep would free under something that still names it. The panic names
    /// the entry and one holder, an old one if there is one: the entry whose
    /// store the minor did not learn of.
    pub(super) fn check_minor(&mut self, roots: &[Value], regions: &[bool]) {
        let reached = self.reference_walk(roots);
        // A young region the minor did not reach is freed: none may be reachable.
        if let Some(&id) = self.regions.young().iter().find(|&&id| reached.regions[id] && !regions[id]) {
            panic!("the minor missed young region {id}, which the reference walk reached");
        }
        let missed = [self.conses.young_unmarked().collect::<Vec<_>>(), self.closures.young_unmarked().collect(), self.cells.young_unmarked().collect(), self.objects.young_unmarked().collect()];
        for (t, (reached_here, missed)) in reached.tables.iter().zip(&missed).enumerate() {
            if let Some(i) = reached_here.iter().zip(missed).position(|(&r, &m)| r && m) {
                let holder = self.holder(&reached, Self::entry_value(t, i));
                panic!("the minor missed a young {} entry, {holder}: young entry {i}", TABLES[t]);
            }
        }
    }


    /// The value that names entry I of table T.
    fn entry_value(t: usize, i: usize) -> Value {
        match t {
            0 => Value::reference(i, 3),
            1 => Value::reference(i, 4),
            2 => Value::reference(i, 5),
            _ => Value::reference(i + 1, 0),
        }
    }

    /// Whether entry I of table T is old, and stored into since it became so.
    fn generation(&self, t: usize, i: usize) -> (bool, bool) {
        match t {
            0 => (self.conses.old(i), self.conses.stored_into(i)),
            1 => (self.closures.old(i), self.closures.stored_into(i)),
            2 => (self.cells.old(i), self.cells.stored_into(i)),
            _ => (self.objects.old(i), self.objects.stored_into(i)),
        }
    }

    /// One reached entry that holds MISSED, told for a panic: an old one
    /// before a young one, with its generation, index and which of its values
    /// it is. No entry holds what only a root, code or a symbol names.
    fn holder(&mut self, reached: &Reached, missed: Value) -> String {
        let tables = [vec![false; self.conses.len()], vec![false; self.closures.len()], vec![false; self.cells.len()], vec![false; self.objects.len()]];
        let mut scratch = Reached { tables, functions: Vec::new(), regions: vec![true; self.regions.len()], symbols: HashSet::default() };
        let mut young = None;
        for (t, table) in reached.tables.iter().enumerate() {
            for i in (0..table.len()).filter(|&i| table[i]) {
                // Its children, as the walk read them: the walk's own first
                // visit, on a set that has seen nothing.
                let (mut values, mut code) = (Vec::new(), Vec::new());
                self.reference_value(Self::entry_value(t, i), &mut scratch, &mut values, &mut code, &mut HashSet::default());
                scratch.tables[t][i] = false;
                let Some(slot) = values.iter().position(|&v| v == missed) else { continue };
                let (old, dirty) = self.generation(t, i);
                let told = format!("held by {} {} entry (entry {i}, value {slot})", match (old, dirty) { (true, true) => "an old and dirty", (true, false) => "an old and clean", (false, _) => "a young" }, TABLES[t]);
                if old { return told; }
                young.get_or_insert(told);
            }
        }
        young.unwrap_or_else(|| "held by no entry: a root, code or a symbol names it".to_string())
    }

    /// The Values Rust state holds for the reference walk: the escape in
    /// flight, signal handlers, the backtrace and the profiler, the
    /// runtime tables, the case tables, the command point and the charsets.
    fn reference_rust_roots(&mut self, values: &mut Vec<Value>) {
        if let Some(escape) = &mut self.mutator.propagated_escape { escape.visit_values(&mut |v| values.push(*v)); }
        for handler in &mut self.mutator.signal_handlers { handler.visit_values(&mut |v| values.push(*v)); }
        self.mutator.backtrace.visit_values(&mut |v| values.push(*v));
        self.profiler.visit_values(&mut |v| values.push(*v));
        self.visit_runtime_tables(&mut |v| values.push(*v));
        values.extend_from_slice(&self.standard_case_tables);
        values.push(self.mutator.command_point.1);
        self.charsets.trace(values);
        self.mark_external_store_roots(values);
    }
    /// The reference walk, from ROOTS and the VM's own roots.
    fn reference_walk(&mut self, roots: &[Value]) -> Reached {
        let mut r = Reached {
            tables: [vec![false; self.conses.len()], vec![false; self.closures.len()], vec![false; self.cells.len()], vec![false; self.objects.len()]],
            functions: vec![false; self.functions.len()],
            regions: vec![false; self.regions.len()],
            symbols: HashSet::default(),
        };
        let (mut values, mut code) = (roots.to_vec(), Vec::new());
        values.extend(self.register_roots().into_iter().flatten().copied());
        values.extend_from_slice(&self.mutator.external_roots);
        values.extend(self.doomed_finalizers.iter().copied());
        values.extend(self.constant_names);
        self.reference_buffer_roots(&mut values);
        self.reference_rust_roots(&mut values);
        // HOST(dynamic:saved): verify's reference marker: the saved values are roots it reads again
        for &(slot, old, buffer, _) in &self.mutator.dynamic {
            values.extend([old, self.var(slot), buffer, Value::reference(slot + 1, 7)]);
        }
        self.map_cursors.collector_visit_values(&mut Default::default(), 0, &mut |v| values.push(*v));
        // Every symbol but those of an obarray of their own is a root; a
        // buffer-local value is its buffer's (`PerBuffer`).
        for (slot, s) in self.slots.iter().enumerate() {
            if s.home.reclaimable() { continue; }
            values.extend([s.function, s.plist, s.raw_value(), self.slots.names()[slot]]);
            if let Some(Some(VariableRedirect::Alias(target))) = self.variable_redirects.get(slot) {
                values.push(Value::reference(target + 1, 7));
            }
        }
        let active = !self.mutator.stack.at_rest() || !self.owner_turns.none_parked();
        code.extend((0..self.request_code.live.len()).filter(|&id| self.request_code.live[id] && (active || self.request_code.permanent[id])));
        self.source_code_roots(&mut code);
        for engine in self.mutator_rest.suspended.iter_mut().chain(self.owner_turns.all_mut().flat_map(|turn| &mut turn.rest.suspended)) {
            engine.visit_values(&mut |v| values.push(*v));
        }
        self.visit_turn_roots(&mut |v| values.push(*v));
        let mut native = HashSet::default();
        loop {
            if let Some(id) = code.pop() {
                self.reference_function(id, &mut r, &mut values, &mut code);
            } else if let Some(v) = values.pop() {
                self.reference_value(v, &mut r, &mut values, &mut code, &mut native);
            } else {
                return r;
            }
        }
    }

    fn reference_buffer_roots(&self, values: &mut Vec<Value>) {
        values.extend(self.terminal_bindings.values());
        values.extend(self.buffer_order.iter());
    }

    /// V's children onto VALUES and CODE, the first time the walk meets it.
    fn reference_value(&mut self, v: Value, r: &mut Reached, values: &mut Vec<Value>, code: &mut Vec<usize>, native: &mut HashSet<usize>) {
        if Self::image_value(v) {
            let id = crate::frozen::region_of(v.payload() as usize);
            if id != 0 && !std::mem::replace(&mut r.regions[id], true) {
                values.extend_from_slice(self.region_symbols(id));
            }
            return;
        }
        let first = |seen: &mut Vec<bool>, i: usize| i < seen.len() && !std::mem::replace(&mut seen[i], true);
        match v.tag() {
            3 => {
                let i = v.payload() as usize;
                if first(&mut r.tables[0], i) { values.extend([self.conses[i].0, self.conses[i].1]); }
            }
            4 => {
                let i = v.payload() as usize;
                if first(&mut r.tables[1], i) {
                    let closure = &self.closures[i];
                    values.extend_from_slice(&closure.captures);
                    values.extend_from_slice(&closure.metadata);
                    values.push(closure.document);
                    code.push(closure.function);
                }
            }
            5 => {
                let i = v.payload() as usize;
                if first(&mut r.tables[2], i) { values.push(self.cell_pairs.get(i).unwrap_or(self.cells[i])); }
            }
            7 if v.payload() >= 1 => {
                let slot = v.payload() as usize - 1;
                if self.reclaimable(slot) && r.symbols.insert(slot) {
                    let s = &self.slots[slot];
                    values.extend([self.slots.names()[slot], s.raw_value(), s.function, s.plist]);
                    if let Some(Some(VariableRedirect::Alias(target))) = self.variable_redirects.get(slot) {
                        values.push(Value::reference(target + 1, 7));
                    }
                }
            }
            0 if v != Value::NIL => {
                let i = v.payload() as usize - 1;
                if !first(&mut r.tables[3], i) { return; }
                let mut push = |v: &mut Value| values.push(*v);
                use data::Object::*;
                match &mut self.objects.collector_entries_mut()[i] {
                    Vector(slots) | Record(slots) => slots.iter_mut().for_each(&mut push),
                    Finalizer(function) | SymbolWithPos(function, _) => push(function),
                    Module(native) => native.visit_values(&mut push),
                    String(s) | RawString(s) => self.store_pool.trace_runs_props(s.properties.runs(), s.properties.has_uninterned_key(), |v| values.push(v)),
                    HashTable(t) if t.weakness == hash::Weakness::None => t.visit_values(&mut push),
                    HashTable(_) => {}
                    CharTable(t) => t.collector_visit_values(native, 0, &mut push),
                    SubCharTable(node) => char_table::collector_visit_node(node, native, 0, &mut push),
                    Window(w) => w.visit_values(&mut push),
                    Frame(f) => f.visit_values(&mut push),
                    Terminal(t) => t.visit_values(&mut push),
                    WindowConfiguration(c) => c.visit_values(&mut push),
                    Treesit(t) => t.visit_values(&mut push),
                    Process(p) => p.visit_values(&mut push),
                    Buffer(b) => { b.visit_values(&mut push); if b.base == Value::NIL { self.store_pool.trace_runs_props(b.store().props(), b.has_uninterned_key, |v| values.push(v)); } }
                    ByteBuffer(b) => { b.visit_values(&mut push); self.store_pool.trace_byte_buffer_props(b, |v| values.push(v)); }
                    Marker(m) => m.visit_values(&mut push),
                    Overlay(o) => o.visit_values(&mut push),
                    Obarray(t) => t.visit_values(&mut push),
                    Float(_) | Bignum(_) | BoolVector(_) | Bytes(..) | FileChunks(_) | SyntaxTable(_) | Sqlite(_) | Backing(_) | Free => {}
                }
            }
            _ => {}
        }
    }

    /// Function ID's values and the functions it makes, the first time.
    fn reference_function(&self, id: usize, r: &mut Reached, values: &mut Vec<Value>, code: &mut Vec<usize>) {
        if id >= r.functions.len() || std::mem::replace(&mut r.functions[id], true) { return; }
        reference_body(&self.functions[id], values, code);
        for program in self.programs() {
            program.lowered_values(id, &mut |v| values.push(v), &mut |f| code.push(f));
        }
    }
}

/// FUNCTION's own values and the functions its code names, for the
/// reference walk: a table function's (`reference_function`) and a heap
/// part's image.
fn reference_body(function: &Function, values: &mut Vec<Value>, code: &mut Vec<usize>) {
    for op in &function.code {
        let mut op = *op;
        op.visit_values(&mut |v| values.push(*v));
        if let Op::Closure(_, child, _) = op { code.push(child); }
    }
    if let Some(lazy) = &function.lazy { values.push(lazy.body); }
    if let Some(body) = &function.pending {
        values.extend_from_slice(&body.values);
        code.extend_from_slice(&body.children);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A VM whose old list was given a young cons, and that cons's index: the
    /// store a minor has to learn of.
    fn stored() -> (Vm, usize) {
        let mut vm = Vm::new();
        vm.eval_source_raw("(setq oracle-list (list 1 2 3))").unwrap();
        vm.collect(&mut []);
        let young = vm.eval_source_raw("(setcar oracle-list (list 4))").unwrap();
        (vm, usize::try_from(young.payload()).expect("an index"))
    }

    /// A stand-in for a minor's mark: every entry in use but conses entry
    /// SKIP is marked.
    fn mark_all_but(vm: &mut Vm, skip: Option<usize>) {
        for i in (0..vm.conses.len()).filter(|&i| Some(i) != skip) { if !vm.conses.is_free(i) { vm.conses.mark(i); } }
        for i in 0..vm.closures.len() { if !vm.closures.is_free(i) { vm.closures.mark(i); } }
        for i in 0..vm.cells.len() { if !vm.cells.is_free(i) { vm.cells.mark(i); } }
        for i in 0..vm.objects.len() { if !vm.objects.is_free(i) { vm.objects.mark(i); } }
    }

    #[test]
    fn the_oracle_passes_a_mark_that_holds_every_young_entry() {
        let (mut vm, young) = stored();
        assert!(!vm.conses.old(young), "the cons stored is young");
        mark_all_but(&mut vm, None);
        vm.check_minor(&[], &vec![true; vm.regions.len()]);
        vm.clear_marks();
    }

    #[test]
    #[should_panic(expected = "the minor missed a young conses entry, held by an old and dirty conses entry")]
    fn the_oracle_names_a_young_entry_the_mark_missed_and_its_old_holder() {
        let (mut vm, young) = stored();
        mark_all_but(&mut vm, Some(young));
        vm.check_minor(&[], &vec![true; vm.regions.len()]);
    }

    #[test]
    fn the_oracle_passes_a_minor_that_promoted_everything() {
        let (mut vm, young) = stored();
        vm.settle_generations();
        assert!(vm.conses.old(young));
        vm.check_minor(&[], &vec![true; vm.regions.len()]);
    }
}

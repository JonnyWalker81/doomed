//! GNU `eval` (src/eval.c Feval): evaluate a Lisp datum as a form.
//!
//! The datum is converted to source, compiled and executed by a reentrant
//! engine. LEXICAL nil makes every
//! binding the form introduces dynamic, as GNU's interpreter does with
//! `internal-interpreter-environment' nil; t or an alist selects lexical
//! binding, an alist's `(SYMBOL . VALUE)' entries becoming the initial lexical
//! bindings. A lexical pair already backed by a capture cell shares that
//! cell with the evaluation. A signal or throw is handed back to the caller's
//! engine unchanged, so `condition-case' and `catch' around `eval' see GNU's
//! condition, data and tag (`threaded::reentrant_load').
//!
//! As in `eval_sub', bare symbols read their lexical binding or their
//! current value cell. They, other atoms and quoted data need no compilation.
//!
//! Recorded limits (ledger/divergences VM2-EVAL2): other forms are converted to
//! compiler source. Objects with no source spelling (closures, buffers, ...)
//! are carried as themselves (`Form::Object`), so they evaluate and stay
//! `eq'; list, string and vector structure is copied, so nested quoted
//! structure is not `eq' to the original. A bare symbol in the alist is
//! locally special, as in GNU: the form's `let' bindings of it, and those of
//! the closures it makes, are dynamic, while an alist binding of the same
//! name stays lexical.
use super::*;
use std::ops::ControlFlow;

#[derive(Default)]
struct EvalEnvironment {
    pairs: NameMap<Name, (Value, Value)>,
    specials: NameSet<String>,
}


/// What `eval' of a datum comes to before any of it runs: its value, or
/// the request entry compiled for it with the capture cells it closes over.
pub(crate) enum Evaluation {
    Value(Value),
    Request(usize, Vec<Value>),
}

impl Vm {
    /// `eval' in place, for Rust callers; Lisp's runs its request as a call
    /// of its own engine (prims/eval.rs).
    pub(super) fn eval_primitive(&mut self, args: &[Value]) -> Result<Value> {
        // REENTRY(eval_prepare, clean): ARGS are read before its Lisp runs and not after; only what it returns is used
        let (function, captures) = match self.eval_prepare(args)? {
            Evaluation::Value(value) => return Ok(value),
            Evaluation::Request(function, captures) => (function, captures),
        };
        self.mutator.propagate_next = true;
        // REENTRY(execute_args, clean): the captures are the call's arguments, cells made before it; only its result is used after
        let result = threaded::execute_args(self, function, &captures);
        self.mutator.propagate_next = false;
        self.release_request_entry(function);
        result
    }

    /// `eval' of ARGS up to running it: atoms, quoted data and symbols
    /// answered, any other form compiled as request code, whose entry the
    /// caller releases after its call (the closures it made are retired
    /// once unreachable).
    pub(crate) fn eval_prepare(&mut self, args: &[Value]) -> Result<Evaluation> {
        if args.is_empty() || args.len() > 2 {
            return Err("wrong primitive arity".into());
        }
        // eval.c eval_sub's SYMBOLP: a symbol with position is its symbol under the flag.
        let datum = self.sympos_bare(args[0]);
        let lexical = args.get(1).copied().unwrap_or(Value::NIL);
        let symbol = datum == Value::NIL || datum == Value::TRUE || datum.tag() == 7;
        if !symbol && datum.tag() != 3 {
            return Ok(Evaluation::Value(datum));
        }
        if !symbol && let Ok((head, tail)) = self.cons_pair(datum) {
            if head == self.intern("quote")
                && let Ok((quoted, Value::NIL)) = self.cons_pair(tail)
            {
                return Ok(Evaluation::Value(quoted));
            }
            // eval_sub checks the argument list, then a non-symbol head,
            // before looking at the rest of the form (which may be circular).
            let lambda = self.cons_pair(head).is_ok_and(|(car, _)| car == self.intern("lambda"));
            let failure = if tail != Value::NIL && tail.tag() != 3 {
                Some(("wrong-type-argument", vec![self.intern("listp"), tail]))
            } else if !(head == Value::NIL || head == Value::TRUE || matches!(self.sympos_bare(head).tag(), 4 | 6 | 7) || lambda) {
                Some(("invalid-function", vec![head]))
            } else {
                None
            };
            if let Some((name, data)) = failure {
                let condition = self.intern(name);
                let data = self.list_value(&data);
                self.mutator.propagated_escape = Some(threaded::Escape::Signal(condition, data));
                return Err(format!("{name} in eval form"));
            }
        }
        match self.eval_environment(lexical, symbol.then_some(datum))? {
            ControlFlow::Break(value) => Ok(Evaluation::Value(value)),
            ControlFlow::Continue(_) if symbol => {
                if matches!(datum, Value::NIL | Value::TRUE) { return Ok(Evaluation::Value(datum)); }
                let slot = datum.index(7)?.checked_sub(1).ok_or("symbol required")?;
                let value = self.variable_value(slot)?;
                if value != Value::UNBOUND { return Ok(Evaluation::Value(value)); }
                // The compiler can make an interned keyword a constant without binding its cell.
                if self.interned_keyword_slot(slot) { return Ok(Evaluation::Value(datum)); }
                let condition = self.intern("void-variable");
                let data = self.list_value(&[datum]);
                self.mutator.propagated_escape = Some(threaded::Escape::Signal(condition, data));
                Err("unbound variable".into())
            }
            ControlFlow::Continue(environment) => {
                let form = self.eval_datum_form(datum)?;
                self.compile_eval(&form, lexical == Value::NIL, environment)
            }
        }
    }

    fn eval_environment(&mut self, lexical: Value, symbol: Option<Value>)
        -> Result<ControlFlow<Value, EvalEnvironment>>
    {
        let mut env = EvalEnvironment::default();
        if lexical.tag() != 3 {
            return Ok(ControlFlow::Continue(env));
        }
        let mut tail = lexical;
        let mut steps = 0;
        let limit = self.list_limit();
        while let Ok((entry, next)) = self.cons_pair(tail) {
            steps += 1;
            if steps > limit {
                return if symbol.is_some() {
                    Err(self.eval_environment_error("circular-list", lexical))
                } else {
                    env.pairs.clear();
                    Ok(ControlFlow::Continue(env))
                };
            }
            if let Ok((name, value)) = self.cons_pair(entry) {
                if symbol == Some(name) {
                    return Ok(ControlFlow::Break(value));
                }
                if name.tag() == 7 && name != Value::UNBOUND {
                    let name = self.expansion_form(name, 0)?.name()?;
                    env.pairs.entry(name).or_insert((entry, value));
                }
            } else if entry.tag() == 7 && entry != Value::TRUE && entry != Value::UNBOUND
                && let Some(name) = self.expansion_form(entry, 0)?.name()?.source()
            {
                env.specials.insert(name.to_owned());
            }
            tail = next;
        }
        if symbol.is_some() && tail != Value::NIL {
            return Err(self.eval_environment_error("wrong-type-argument", lexical));
        }
        Ok(ControlFlow::Continue(env))
    }

    fn eval_environment_error(&mut self, name: &str, lexical: Value) -> String {
        let condition = self.intern(name);
        let data = if name == "circular-list" {
            self.list_value(&[lexical])
        } else {
            let predicate = self.intern("listp");
            self.list_value(&[predicate, lexical])
        };
        self.mutator.propagated_escape = Some(threaded::Escape::Signal(condition, data));
        format!("{name} in eval lexical environment")
    }

    /// FORM compiled as request code: its entry and the capture cells of
    /// the environment's pairs, in the order the entry closes over them.
    fn compile_eval(&mut self, form: &Form, dynamic: bool, environment: EvalEnvironment) -> Result<Evaluation> {
        let (outer, cells) = self.eval_capture_cells(environment.pairs);
        // Request code: the entry is released after its call and the
        // closures the form made are retired once unreachable, as for any
        // request. Code compiled per call and never retired grew every
        // collection's walk.
        let saved = std::mem::replace(&mut self.mutator.dynamic_scope, dynamic);
        // GNU's `eval' interprets, expanding each macro call at its reach:
        // an expansion that escapes defers there, and a definition's body
        // compiles at its first call.
        let saved_evaluating = std::mem::replace(&mut self.mutator.evaluating, true);
        let saved_defer = std::mem::replace(&mut self.mutator.defer_expansion_errors, true);
        let compiled = self.compile_eval_request(form, &outer, environment.specials.into());
        self.mutator.defer_expansion_errors = saved_defer;
        self.mutator.evaluating = saved_evaluating;
        self.mutator.dynamic_scope = saved;
        let (function, names) = compiled?;
        Ok(Evaluation::Request(function, names.iter().map(|name| cells[name]).collect()))
    }

    /// The closure that runs request ENTRY over CAPTURES, as the `closure`
    /// instruction makes one: what Lisp's `eval' calls.
    pub(crate) fn request_closure(&mut self, entry: usize, captures: Vec<Value>) -> Value {
        self.alloc_closure(Closure { function: entry, captures, metadata: vec![], document: Value::NIL })
    }

    fn eval_capture_cells(&mut self, pairs: NameMap<Name, (Value, Value)>)
        -> (NameMap<Name, Binding>, NameMap<Name, Value>)
    {
        let mut outer = NameMap::default();
        let mut cells = NameMap::default();
        for (name, (pair, value)) in pairs {
            // Ordinary alists supply initial values. A published pair
            // already names a location, which nested evals must share.
            let cell = self.cell_pairs.cell_of(pair).unwrap_or_else(|| self.alloc_cell(value));
            outer.insert(name.clone(), Binding { reg: outer.len(), cell: true, late: false, shadow: None });
            cells.insert(name, Value::reference(cell, 5));
        }
        (outer, cells)
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each `eval' compiles its form; that code must die with its last
    /// reference, or every collection walks all code ever evaluated.
    #[test]
    fn evaluated_code_is_retired_once_unreachable() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun eval-probe (n) (eval (list '+ n 2)))").unwrap();
        vm.eval_source_raw("(setq keeper (eval '(let ((x 40)) (lambda () (+ x 2))) t))").unwrap();
        // The source cache roots each request text's own code.
        vm.clear_source_cache();
        vm.collect(&mut []);
        let live = |vm: &Vm| vm.request_code.live.iter().filter(|&&live| live).count();
        let before = live(&vm);
        vm.eval_source_raw("(dotimes (i 5000) (eval-probe i) (eval `(lambda () ,i) t))").unwrap();
        vm.clear_source_cache();
        vm.collect(&mut []);
        assert!(live(&vm) <= before, "evaluated code retained: {} live functions, {before} before", live(&vm));
        assert_eq!(vm.eval_source_raw("(funcall keeper)").unwrap().as_integer().unwrap(), 42);
        assert_eq!(vm.eval_source_raw("(eval-probe 40)").unwrap().as_integer().unwrap(), 42);
    }

    /// Lisp's `eval' releases its request entry on every exit: an error or
    /// a throw out of evaluated code retains none of it.
    #[test]
    fn an_escaping_eval_releases_its_code() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun eval-escape (n) (catch 'out (condition-case nil (eval (list 'if (list '= 0 (list '% n 2)) '(error \"even\") '(throw 'out 'odd))) (error 'even))))").unwrap();
        vm.clear_source_cache();
        vm.collect(&mut []);
        let live = |vm: &Vm| vm.request_code.live.iter().filter(|&&live| live).count();
        let before = live(&vm);
        let shown = |vm: &mut Vm, source: &str| vm.eval_source_raw(source).and_then(|v| vm.display(v)).unwrap();
        assert_eq!(shown(&mut vm, "(list (eval-escape 2) (eval-escape 3))"), "(even odd)");
        vm.eval_source_raw("(dotimes (i 2000) (eval-escape i))").unwrap();
        vm.clear_source_cache();
        vm.collect(&mut []);
        assert!(live(&vm) <= before, "escaped evaluations retained code: {} live functions, {before} before", live(&vm));
    }

    /// GNU's eval_sub lists no frame of its own: the backtrace under
    /// `eval' names `eval' and then the form's calls, never the request
    /// closure, which Lisp must not hold past its entry's release.
    #[test]
    fn an_evaluated_form_s_backtrace_names_no_request() {
        let mut vm = Vm::new();
        let src = "(progn (setq seen nil) (eval '(let ((i 0)) (while (< i 4) (backtrace-frame--internal (lambda (_e fun _a _f) (setq seen (cons fun seen))) i nil) (setq i (1+ i)))) t) (nreverse seen))";
        let shown = vm.eval_source_raw(src).and_then(|v| vm.display(v)).unwrap();
        assert_eq!(shown, "(backtrace-frame--internal eval)");
    }

    /// An alist environment's pairs are the evaluated form's lexical
    /// bindings, its call's capture cells.
    #[test]
    fn an_alist_environment_binds_and_shares_its_cells() {
        let mut vm = Vm::new();
        let mut shown = |source: &str| vm.eval_source_raw(source).and_then(|v| vm.display(v)).unwrap();
        assert_eq!(shown("(eval '(+ x 1) '((x . 1)))"), "2");
        assert_eq!(shown("(eval '(progn (setq x (* x 10)) x) '((x . 4)))"), "40");
    }

    // The escape an `eval` engine hands to its caller holds heap Values. It is
    // a collector root while present: garbage allocated before it is reclaimed,
    // its payload moves, and the stored handles must follow the move.
    // A throw's no-catch is marked by its error object while it escapes
    // (`Vm::thrown_no_catch'); caught, the mark retires. Marks are weak: one
    // whose error is gone leaves at the next collection.
    #[test]
    fn a_caught_thrown_no_catch_retires_its_mark() {
        let mut vm = Vm::new();
        vm.set_gc_moving(true);
        vm.install_lisp_prelude().unwrap();
        let value = vm.eval_source("(condition-case nil (eval '(throw 'missing (make-vector 3 nil)) t) (no-catch 'caught))").unwrap();
        assert_eq!(value.display().unwrap(), "caught");
        assert!(vm.mutator.thrown_no_catch.is_empty());
        // An error a Rust caller dropped: its mark goes with it.
        let object = vm.list_value(&[Value::NIL]);
        vm.mutator.thrown_no_catch.push(object);
        vm.collect_at_wait(&mut [], false);
        assert!(vm.mutator.thrown_no_catch.is_empty());
        // Garbage first, so the kept error moves when the cons space compacts.
        for i in 0..64 {
            vm.list_value(&[Value::integer(i).unwrap()]);
        }
        let mut kept = [vm.list_value(&[Value::NIL])];
        let before = kept[0];
        vm.mutator.thrown_no_catch.push(kept[0]);
        vm.collect_at_wait(&mut kept, false);
        assert_ne!(kept[0], before, "the kept error moved");
        assert_eq!(vm.mutator.thrown_no_catch, kept.to_vec(), "a live error keeps its mark, moved with it");
    }

    #[test]
    fn propagated_escape_is_traced_across_a_moving_collection() {
        let mut vm = Vm::new();
        // Unreachable strings AND conses precede the payload, so both the
        // object and the cons spaces compact and every escape handle moves.
        for i in 0..64 {
            vm.make_lisp_string(format!("garbage {i}").into_bytes(), true);
            vm.list_value(&[Value::integer(i).unwrap(), Value::NIL]);
        }
        let payload = vm.make_lisp_string(b"payload bytes".to_vec(), true);
        let pair = vm.list_value(&[Value::integer(1).unwrap(), payload]);
        let data = vm.list_value(&[payload, pair]);
        let condition = vm.intern("arith-error");
        vm.mutator.propagated_escape = Some(threaded::Escape::Signal(condition, data));
        let before = vm.heap_objects();
        vm.collect(&mut []);
        assert!(vm.heap_objects() < before, "the collection must reclaim garbage and move survivors");
        let Some(threaded::Escape::Signal(condition, data)) = vm.mutator.propagated_escape.take() else {
            panic!("escape lost")
        };
        assert_eq!(vm.display(condition).unwrap(), "arith-error");
        let forwarded = vm.cons_pair(data);
        assert!(forwarded.is_ok(), "the escape's data handle must follow the move: {forwarded:?}");
        let (first, rest) = forwarded.unwrap();
        assert_eq!(vm.source_string(first).unwrap(), "payload bytes");
        let (pair, _) = vm.cons_pair(rest).unwrap();
        let (_, tail) = vm.cons_pair(pair).unwrap();
        let (second, _) = vm.cons_pair(tail).unwrap();
        assert_eq!(second, first, "both handles to the payload must forward to one object");
        assert_eq!(vm.display(data).unwrap(), "(\"payload bytes\" (1 \"payload bytes\"))");
    }
}

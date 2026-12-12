//! Register-VM Lisp compiler: forms and nodes to `Op` sequences, lazy bodies,
//! deferred escapes, condition-case, and lexical/dynamic binding emission.
use crate::ir::{optimize, used_captures};
use crate::{
    Binding, Builder, Form, Function, Known, LazyBody, LocalSpecials, Name, NameMap, Node, Op,
    Result, Value, Vm, closure_key, eval_depth, expand, lambda_arity, macro_record, node, prim,
    threaded,
};
use std::sync::Arc;

/// The primitive a reach takes its deferred escape with (`Vm::defer_escape`).
const TAKE_DEFERRED_ESCAPE: &str = "romacs--take-deferred-escape";

fn take_deferred_escape_form(id: i64) -> Form {
    Form::List(vec![Form::Sym(TAKE_DEFERRED_ESCAPE.into()), Form::Int(id)])
}

/// Parse a lambda parameter list into (parameters, required count, &rest present).
fn parse_lambda_params(args: &[Form]) -> Result<(Vec<&Form>, usize, bool)> {
    let mut parameters = Vec::new();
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
        if matches!(name.source(), Some("&optional" | "&rest")) {
            return Err("invalid lambda argument list".into());
        }
        if !optional && !rest {
            required += 1;
        }
        parameters.push(arg);
    }
    if rest && parameters.is_empty() {
        return Err("missing rest parameter".into());
    }
    Ok((parameters, required, rest))
}

/// Remove unused capture registers from the frame prefix and remap operands.
fn prune_unused_captures(b: &mut Builder, names: Vec<Name>, used: &[bool]) -> Vec<Name> {
    let retained = used.iter().filter(|&&keep| keep).count();
    let removed = names.len() - retained;
    if removed == 0 {
        return names;
    }
    let mut remap = vec![0; names.len()];
    let mut next = 0;
    for (i, &keep) in used.iter().enumerate() {
        remap[i] = next;
        next += usize::from(keep);
    }
    let mut map = |r: usize| {
        if r < remap.len() {
            remap[r]
        } else {
            r - removed
        }
    };
    for op in &mut b.code {
        op.map_registers(&mut map);
    }
    for r in b.sites.iter_mut().flatten() {
        *r = map(*r);
    }
    b.next -= removed;
    names
        .into_iter()
        .zip(used.iter().copied())
        .filter_map(|(name, keep)| keep.then_some(name))
        .collect()
}

struct FinishFn<'a> {
    args: &'a [Form],
    names: Vec<Name>,
    outer: &'a NameMap<Name, Binding>,
    local_specials: &'a LocalSpecials,
    source: Option<closure_key::Source>,
    keep_captures: bool,
    arity: usize,
    required: usize,
    rest: bool,
}

impl Vm {
    pub fn compile(&mut self, form: &Form) -> Result<usize> {
        // REENTRY(compile_node, held): an open compiler builder holds collection
        self.compile_node(Node::F(form))
    }

    pub(crate) fn compile_node(&mut self, node: Node<'_>) -> Result<usize> {
        self.compile_entry(node, &NameMap::default(), LocalSpecials::default()).map(|(id, _)| id)
    }

    pub(crate) fn compile_entry(
        &mut self, node: Node<'_>, outer: &NameMap<Name, Binding>, mut specials: LocalSpecials,
    ) -> Result<(usize, Vec<Name>)> {
        if self.mutator.compile_depth == 0 {
            self.mutator.pending_specials.clear();
            self.macro_record.expansions = 0;
            if let Some(names) = &mut self.mutator.expanded_symbols {
                names.clear();
            }
        }
        self.mutator.compile_depth += 1;
        if std::mem::take(&mut self.mutator.seed_file_specials) {
            specials.union(&self.mutator.file_specials);
        }
        self.mutator.loader_order_request = true;
        let scope = self.open_request_scope();
        let result = self.function(&[], &[node], outer, &specials);
        self.close_scope(scope);
        self.mutator.compile_depth -= 1;
        if self.mutator.compile_depth == 0 {
            self.mutator.pending_specials.clear();
        }
        result
    }

    /// Compile one function. Its builder keeps constants in untraced Rust
    /// storage while macro expansion runs Lisp, so it holds collection.
    pub(crate) fn function(
        &mut self,
        args: &[Form],
        body: &[Node<'_>],
        outer: &NameMap<Name, Binding>,
        local_specials: &LocalSpecials,
    ) -> Result<(usize, Vec<Name>)> {
        self.mutator.gc_holds += 1;
        let scope = self.open_function_scope();
        let result = self.build_function(args, body, outer, local_specials);
        self.close_scope(scope);
        self.mutator.gc_holds -= 1;
        result
    }

    fn bind_lambda_params(&mut self, b: &mut Builder, parameters: &[&Form]) -> Result<usize> {
        let mut dynamic = 0;
        for arg in parameters {
            let name = arg.name()?;
            if matches!(name.source(), Some("nil" | "t")) {
                return Err("cannot bind a constant".into());
            }
            let reg = b.reg();
            // Deliberately does NOT consult `b.local_specials`, unlike `let`.
            // GNU's `funcall_lambda` (`src/eval.c:3433`) binds arguments by
            // consing onto `lexenv` whenever `lexenv` is non-nil and never
            // checks a local-special marker, while `Flet`/`FletX` do check
            // `declared_special` and the interpreter environment. So a
            // one-argument `(defvar x)` reaches a later `let` but never a
            // lambda parameter. Verified on live GNU 32.0.50 interpreted with
            // `lexical-binding: t`: the parameter form signals `void-variable`
            // while the `let` form answers 18.
            if self.binds_dynamically(b, &name, false) {
                let slot = self.name_slot(&name);
                b.emit(Op::Bind(slot, reg));
                dynamic += 1;
            } else {
                let cell = true;
                b.env.insert(name, Binding { reg, cell, late: false, shadow: None });
                if cell {
                    b.emit(Op::Cell(reg));
                }
            }
        }
        Ok(dynamic)
    }

    fn finish_function(&mut self, mut b: Builder, meta: FinishFn<'_>) -> (usize, Vec<Name>) {
        let FinishFn { args, names, outer, local_specials, source, keep_captures, arity, required, rest } = meta;
        let mutations = self.classify_bindings(&mut b);
        // Discover actual free variables from compiled operands, after macro
        // expansion and lexical shadowing. Nested lambdas have already pruned
        // their sites, so transitive free variables are included precisely.
        let used = used_captures(&mut b, names.len(), keep_captures);
        let capture_mutations = mutations[..names.len()]
            .iter()
            .zip(&used)
            .filter_map(|(&mutated, &keep)| keep.then_some(mutated || keep_captures))
            .collect();
        let names = prune_unused_captures(&mut b, names, &used);
        let macros = self.function_record();
        let environment = self.capture_layout(&names, outer, local_specials, Some(&b.code));
        let kept = self.kept_specials(local_specials);
        let key = source.map(|source| {
            closure_key::of_source(self, &closure_key::Context { dynamic: self.mutator.dynamic_scope, names: &names, specials: &kept }, &source)
        });
        let id = self.install_code(Function {
            capture_mutations, environment: Some(environment),
            code: optimize(b.code, &b.sites, b.next), regs: b.next,
            captures: names.len(), arity, required, rest, sites: b.sites,
            lazy: None, pending: None, dynamic: Some(self.mutator.dynamic_scope),
            params: Some(args.to_vec()), key, macros,
        });
        (id, names)
    }

    fn build_function(
        &mut self,
        args: &[Form],
        body: &[Node<'_>],
        outer: &NameMap<Name, Binding>,
        local_specials: &LocalSpecials,
    ) -> Result<(usize, Vec<Name>)> {
        let keep_captures = std::mem::take(&mut self.mutator.keep_captures);
        let key_extra = std::mem::take(&mut self.mutator.closure_key_extra);
        // Before the body compiles: its macros may edit the datum in place.
        let source = closure_key::Source::of(self, args, body, &key_extra);
        let mut b = Builder {
            code: vec![], next: 0, env: NameMap::default(), sites: vec![],
            local_specials: local_specials.clone(),
            loader_order: std::mem::take(&mut self.mutator.loader_order_request),
            file_level: std::mem::take(&mut self.mutator.file_level_request),
        };
        // Stable order is essential: HashMap iteration order is not a closure ABI.
        let mut names: Vec<_> = outer.keys().cloned().collect();
        names.sort();
        for name in &names {
            let reg = b.reg();
            b.env.insert(name.clone(), Binding { reg, ..outer[name] });
        }
        let (parameters, required, rest) = parse_lambda_params(args)?;
        let dynamic = self.bind_lambda_params(&mut b, &parameters)?;
        // BODY holds the executable forms, its metadata already parsed
        // (`closure'). Leading `declare' forms run nothing: do not invoke a
        // user-defined `declare' macro for them.
        let mut code = body;
        while code.first().is_some_and(|&node| self.node_list_head_is(node, "declare")) {
            code = &code[1..];
        }
        let deferred = self.deferred_escapes;
        let r = self.progn_nodes(&mut b, code)?;
        // An escape deferred while this body compiled belongs to the
        // evaluation that compiled it. A reach it passed over has not taken
        // it, so the body's end does, inside that same evaluation; every
        // later run finds it gone (`expansion_failed`).
        for id in deferred + 1..=self.deferred_escapes {
            self.expr_now(&mut b, &take_deferred_escape_form(id))?;
        }
        if dynamic != 0 { b.emit(Op::Unbind(dynamic)); }
        b.emit(Op::Return(r));
        let meta = FinishFn {
            args, names, outer, local_specials, source, keep_captures,
            arity: parameters.len() - usize::from(rest), required, rest,
        };
        Ok(self.finish_function(b, meta))
    }

    pub(crate) fn progn(&mut self, b: &mut Builder, forms: &[Form]) -> Result<usize> {
        let mut out = b.reg();
        b.emit(Op::Const(out, Value::NIL));
        for f in forms {
            out = self.expr(b, f)?;
        }
        Ok(out)
    }

    pub(crate) fn lookup(&mut self, b: &mut Builder, name: &str) -> usize {
        let r = b.reg();
        if let Some(&v) = b.env.get(&Name::Source(name.to_owned())) {
            self.read_binding(b, &Name::Source(name.to_owned()), v, r);
        } else {
            let s = self.slot(name);
            b.emit(Op::Global(r, s));
        }
        r
    }

    pub(crate) fn lambda(&mut self, b: &mut Builder, args: &[Form], body: &[Node<'_>]) -> Result<usize> {
        // A lambda inside another's body that sees no lexical binding, as
        // `with-eval-after-load' wraps a `defun', compiles at its first
        // call: GNU's interpreter decides whether each `let' binds
        // dynamically when it runs, after the files loaded since have
        // declared their variables special (VM2-LATE-SPECIAL1).
        if self.mutator.lazy_regime || ((self.mutator.lambda_depth > 0 || self.mutator.evaluating) && b.env.is_empty()) {
            return self.lazy_lambda(b, args, body, false);
        }
        // Eager compilation keeps the lambda list and capture names, but
        // only a lazily held body keeps its source forms.
        self.mutator.lambda_depth += 1;
        let compiled = self.function(args, body, &b.env, &b.local_specials);
        self.mutator.lambda_depth -= 1;
        let (id, names) = match compiled {
            Ok(function) => function,
            // Loading a function must not execute its body. Keep the owner's
            // constant-binding rejection at call time, without aborting all
            // later declarations in an otherwise valid GNU source file.
            Err(error) if self.source_load_active() && error.contains("constant") => {
                return self.lazy_lambda(b, args, body, true);
            }
            Err(error) => return Err(error),
        };
        let regs = names.iter().map(|n| b.env[n].reg).collect();
        let site = b.sites.len();
        b.sites.push(regs);
        let r = b.reg();
        b.emit(Op::Closure(r, id, site));
        Ok(r)
    }

    /// A `defmacro' BODY's executable forms: byte-run.el's `defmacro' keeps
    /// its docstring out of the body, as `function' would.
    pub(crate) fn macro_body<'a>(&self, body: &'a [Form]) -> &'a [Form] {
        if body.len() > 1 && self.form_is_string(&body[0]) { &body[1..] } else { body }
    }

    /// R215: a closure over an UNEXPANDED body, compiled at its first call.
    /// It captures every visible lexical binding, since free variables are unknown
    /// until expansion. Each capture is reported as mutated, so no binding
    /// it can see is ever unboxed out from under the later compilation.
    pub(crate) fn lazy_lambda(&mut self, b: &mut Builder, args: &[Form], body: &[Node<'_>], deferred: bool) -> Result<usize> {
        let key_extra = std::mem::take(&mut self.mutator.closure_key_extra);
        let (arity, required, rest) = lambda_arity(args)?;
        let mut names: Vec<Name> = b.env.keys().cloned().collect();
        names.sort();
        let cells = names.iter().map(|n| b.env[n].cell).collect();
        let lates = names.iter().map(|n| b.env[n].late).collect();
        let shadows = names.iter().map(|n| b.env[n].shadow).collect();
        let body_value = self.node_list_literal(body)?;
        let lazy = LazyBody {
            body: body_value, args: args.to_vec(), names: names.clone(), cells, lates, shadows,
            local_specials: b.local_specials.clone(),
            pending_specials: self.mutator.pending_specials.clone(),
            dynamic_scope: self.mutator.dynamic_scope, deferred,
            evaluated: self.mutator.evaluating,
            file_level: deferred && b.file_level,
            interpreting: self.mutator.interpreting_source,
        };
        let macros = self.lazy_record();
        let environment = self.capture_layout(&names, &b.env, &b.local_specials, None);
        let kept = self.kept_specials(&b.local_specials);
        let key = closure_key::of_nodes(self, &closure_key::Context { dynamic: self.mutator.dynamic_scope, names: &names, specials: &kept }, args, body, &key_extra);
        let id = self.install_code(Function {
            capture_mutations: vec![true; names.len()],
            code: vec![],
            regs: names.len() + arity + usize::from(rest),
            captures: names.len(),
            arity, required, rest,
            sites: vec![],
            dynamic: Some(self.mutator.dynamic_scope),
            environment: Some(environment),
            lazy: Some(Arc::new(lazy)),
            pending: None,
            params: Some(args.to_vec()),
            key, macros,
        });
        let regs = names.iter().map(|n| b.env[n].reg).collect();
        let site = b.sites.len();
        b.sites.push(regs);
        let r = b.reg();
        b.emit(Op::Closure(r, id, site));
        Ok(r)
    }

    /// Expand and compile a lazily held body in place, keeping its function
    /// ID and capture layout so every closure already made from it, and every
    /// cache naming it, now runs the compiled code. Its Lisp (macro
    /// expansion) runs inside the builder, which holds collection. On failure the
    /// body stays lazy, so the next call expands again, as GNU does.
    pub(crate) fn force_lazy(&mut self, id: usize) -> Result<()> {
        let Some(lazy) = self.functions.get(id).and_then(|f| f.lazy.clone()) else {
            return Ok(());
        };
        // A body `eval' compiles keeps each quoted object itself, as GNU's
        // interpreter evaluates the very structure it was handed.
        let body = if lazy.evaluated { self.eval_datum_form(lazy.body)? } else { self.expansion_form(lazy.body, 0)? };
        let body = match body {
            Form::List(forms) => forms,
            Form::Sym(nil) if nil == "nil" => vec![],
            _ => return Err("invalid lazy body".into()),
        };
        let outer = lazy.outer();
        let saved_regime = std::mem::replace(&mut self.mutator.lazy_regime, true);
        let saved_defer = std::mem::replace(&mut self.mutator.defer_expansion_errors, true);
        let saved_strict = std::mem::replace(&mut self.mutator.strict_root, lazy.deferred);
        let saved_scope = std::mem::replace(&mut self.mutator.dynamic_scope, lazy.dynamic_scope);
        let saved_pending = std::mem::replace(&mut self.mutator.pending_specials, lazy.pending_specials.clone());
        let saved_evaluating = std::mem::replace(&mut self.mutator.evaluating, lazy.evaluated);
        let saved_interpreting = std::mem::replace(&mut self.mutator.interpreting_source, lazy.interpreting);
        if self.mutator.compile_depth == 0 {
            self.macro_record.expansions = 0;
            if let Some(names) = &mut self.mutator.expanded_symbols {
                names.clear();
            }
        }
        self.mutator.compile_depth += 1;
        self.mutator.keep_captures = true;
        let scope = self.open_detached_scope();
        // A deferred form is evaluated at its reach, as GNU's interpreter
        // evaluates it: an unbound head is named before the arguments run.
        self.mutator.loader_order_request = lazy.deferred;
        self.mutator.file_level_request = lazy.file_level;
        // REENTRY(compile_lazy_request, held): an open compiler builder holds collection
        let result = self.compile_lazy_request(&lazy.args, &crate::node::form_nodes(&body), &outer, &lazy.local_specials);
        self.close_scope(scope);
        self.mutator.keep_captures = false;
        self.mutator.compile_depth -= 1;
        self.mutator.lazy_regime = saved_regime;
        self.mutator.defer_expansion_errors = saved_defer;
        self.mutator.strict_root = saved_strict;
        self.mutator.dynamic_scope = saved_scope;
        self.mutator.pending_specials = saved_pending;
        self.mutator.interpreting_source = saved_interpreting;
        self.mutator.evaluating = saved_evaluating;
        let (compiled, names) = result?;
        if names != lazy.names {
            return Err("lazy body changed its capture layout".into());
        }
        let mut function = self.take_compiled_function(compiled);
        function.capture_mutations = vec![true; names.len()];
        // The closure stays the one its key named before its first call.
        function.key = self.functions[id].key;
        function.macros = macro_record::union(&self.functions[id].macros, &function.macros);
        self.functions.set(id, Arc::new(function));
        Ok(())
    }

    pub(crate) fn expr(&mut self, b: &mut Builder, f: &Form) -> Result<usize> {
        // GNU macro output can be much deeper than the reader's source
        // nesting. Protect recursive Rust compilation independently of the
        // Lisp evaluation budget (syntax traversal is not a Lisp call).
        if !eval_depth::native_stack_room() {
            return Err("native stack exhausted while compiling Lisp".into());
        }
        self.expr_inner(b, f)
    }

    fn expr_inner(&mut self, b: &mut Builder, f: &Form) -> Result<usize> {
        // A deferred call reached: its expansion signals here, at its reach.
        // With no function yet, it compiles as a call that signals
        // void-function before any argument runs (`reached_head'); the calls
        // in its arguments defer as ever.
        if std::mem::take(&mut self.mutator.strict_root) {
            if let Form::List(items) = f {
                match items.first() {
                    Some(Form::Sym(head)) => self.mutator.reached_head = Some(head.clone()),
                    Some(Form::Generated(id)) => self.mutator.reached_generated = Some(*id),
                    _ => {}
                }
            }
            let result = self.expr_now(b, f);
            self.mutator.reached_head = None;
            self.mutator.reached_generated = None;
            return result;
        }
        if self.mutator.evaluating && self.mutator.defer_expansion_errors {
            return self.expr_evaluated(b, f);
        }
        if !self.mutator.defer_expansion_errors || !matches!(f, Form::List(a) if !a.is_empty()) {
            return self.expr_now(b, f);
        }
        let (code, next, sites) = (b.code.len(), b.next, b.sites.len());
        let (env, local_specials) = (b.env.clone(), b.local_specials.clone());
        let (result, quit) = self.quit_watched(|vm| vm.expr_now(b, f));
        match result {
            Ok(r) => Ok(r),
            // A throw to a catch around the compilation is no failure of
            // this form: it leaves now, as GNU's eager expansion's would.
            Err(error) if matches!(self.mutator.propagated_escape, Some(threaded::Escape::Throw(..))) => Err(error),
            Err(_) => {
                // GNU expands this form only when evaluation reaches it, and
                // signals then (eval.c eval_sub). Discard the partial code and
                // compile the escape, or a reach-time expansion, instead.
                b.code.truncate(code);
                b.next = next;
                b.sites.truncate(sites);
                b.env = env;
                b.local_specials = local_specials;
                self.expansion_failed(b, f, quit)
            }
        }
    }

    /// F compiled for `eval', which GNU interprets. A macro call expands
    /// now, before anything is emitted for it, and compiles its expansion;
    /// an expansion that escapes defers the call to its reach, which runs
    /// the macro again there. The expansion runs alone (`expanding_alone'),
    /// as nothing of the form around it has run yet. A call whose function
    /// is not yet defined defers too: a form evaluated before it may define
    /// it, even as a macro. Every other form compiles as it is, its own
    /// forms in turn.
    fn expr_evaluated(&mut self, b: &mut Builder, f: &Form) -> Result<usize> {
        let Form::List(items) = f else { return self.expr_now(b, f) };
        let Some(head) = items.first() else { return self.expr_now(b, f) };
        if !matches!(head, Form::Sym(name) if !name.starts_with("#:")) && !matches!(head, Form::Generated(_)) {
            return self.expr_now(b, f);
        }
        if let Some(body) = self.native_save_match_data(f) {
            return self.save_match_data(b, body);
        }
        if let Some(call) = self.eager_eval_after_load(f) {
            return self.expr(b, &call);
        }
        if self.head_slot(head).is_none_or(|slot| self.function_void(slot)) {
            return self.reach_thunk(b, f);
        }
        // REENTRY(expand_macro, held): an open compiler builder holds collection
        let (expanded, quit) = self.quit_watched(|vm| vm.expanding_alone(|vm| vm.expand_macro(f)));
        match expanded {
            Ok(Some(expansion)) => self.expr(b, &expansion),
            Ok(None) => self.expr_unexpanded(b, f),
            Err(_) => self.expansion_failed(b, f, quit),
        }
    }

    /// RUN with a `Boundary' innermost on the handler stack: no handler or
    /// catch around the compilation sees what it signals or throws.
    pub(crate) fn expanding_alone<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
        let mark = self.mutator.signal_handlers.len();
        self.mutator.signal_handlers.push(threaded::SignalHandler::Boundary);
        let result = run(self);
        self.mutator.signal_handlers.truncate(mark);
        result
    }

    /// RUN's result, and whether it failed with a quit from C-g still
    /// unwinding out of it (`quit_unwinding'), which then still unwinds.
    pub(crate) fn quit_watched<T>(&mut self, run: impl FnOnce(&mut Self) -> Result<T>) -> (Result<T>, bool) {
        let saved = std::mem::replace(&mut self.mutator.quit_unwinding, false);
        let result = run(self);
        let quit = result.is_err() && self.mutator.quit_unwinding;
        self.mutator.quit_unwinding = saved || quit;
        (result, quit)
    }

    /// F, whose expansion just escaped: F expands again at its reach. When
    /// a quit from C-g left the expansion (QUIT), what left it belongs to
    /// the evaluation it interrupted, not to the code compiled for it. So it
    /// is held, deferred (`defer_escape`), and F's reach first takes it:
    /// raised there, as it left and without running the macro again, the
    /// form's own handlers see it, as GNU's see a quit in an expansion at
    /// the reach. Should that evaluation pass the reach over, the end of the
    /// body being compiled takes it (`function`). One neither took, because
    /// the evaluation left some other way, ends with the request or the
    /// worker's job (`drop_deferred_escapes`): nothing later raises it.
    pub(crate) fn expansion_failed(&mut self, b: &mut Builder, f: &Form, quit: bool) -> Result<usize> {
        let escape = self.mutator.propagated_escape.take();
        let ended = match &escape {
            Some(threaded::Escape::Error { object, .. }) => Some(*object),
            _ => None,
        };
        let deferred = escape.filter(|_| quit).and_then(|escape| self.defer_escape(escape));
        // The escape ends here, so its throw's mark retires.
        if let Some(object) = ended {
            self.retire_thrown_no_catch(object);
        }
        if let Some(id) = deferred {
            self.expr_now(b, &take_deferred_escape_form(id))?;
        }
        self.reach_thunk(b, f)
    }

    /// Hold ESCAPE for the reach that takes it by the id returned: a signal's
    /// condition and data, or a throw's tag and value (one the expansion's
    /// `Boundary` made a `no-catch` is that throw again). They wait in
    /// `romacs--deferred-escapes`, a variable, so they are traced like any
    /// value and can be seen from Lisp.
    pub(crate) fn defer_escape(&mut self, escape: threaded::Escape) -> Option<i64> {
        let (throw, a, b) = match escape {
            threaded::Escape::Signal(condition, data) => (false, condition, data),
            threaded::Escape::Error { object, .. } => {
                let (condition, data) = self.cons_pair(object).ok()?;
                match (self.mutator.thrown_no_catch.contains(&object), self.cons_pair(data)) {
                    (true, Ok((tag, rest))) => match self.cons_pair(rest) {
                        Ok((value, Value::NIL)) => (true, tag, value),
                        _ => (false, condition, data),
                    },
                    _ => (false, condition, data),
                }
            }
            threaded::Escape::Throw(tag, value) => (true, tag, value),
            threaded::Escape::Normal(_) => return None,
        };
        self.deferred_escapes += 1;
        let id = self.deferred_escapes;
        let kind = if throw { Value::TRUE } else { Value::NIL };
        let entry = self.list_value(&[Value::integer(id).ok()?, kind, a, b]);
        let mut pending = self.deferred_escape_list();
        pending.push(entry);
        self.set_deferred_escape_list(&pending);
        Some(id)
    }

    /// The entries of `romacs--deferred-escapes`: each (ID THROW A B).
    fn deferred_escape_list(&mut self) -> Vec<Value> {
        // Only `defer_escape` makes the symbol: a VM no C-g interrupted in
        // an expansion never has it.
        let Some(slot) = self.deferred_escapes_slot() else { return vec![] };
        match self.var(slot) {
            Value::UNBOUND => vec![],
            list => self.list_values(list).unwrap_or_default(),
        }
    }

    /// The slot itself, not an assignment: this is no user variable, and no
    /// watcher, alias or buffer-local value may hide or reorder an entry.
    fn set_deferred_escape_list(&mut self, entries: &[Value]) {
        let slot = self.known_slot(Known::DeferredEscapes);
        let cell_value = self.list_value(entries);
        self.set_var(slot, cell_value);
    }

    /// Take the escape deferred under ID, if it still waits: whether it is
    /// a throw, and its condition and data or tag and value.
    pub(crate) fn take_deferred_escape(&mut self, id: i64) -> Option<(bool, Value, Value)> {
        let mut pending = self.deferred_escape_list();
        let at = pending.iter().position(|&entry| self.list_values(entry).is_ok_and(|e| e.first().and_then(|v| v.integer_value()) == Some(id)))?;
        let entry = self.list_values(pending.remove(at)).ok()?;
        self.set_deferred_escape_list(&pending);
        // What is raised is the quit C-g began, still unwinding, as when
        // `maybe_quit` raised it: an expansion it leaves defers it again.
        self.mutator.quit_unwinding = true;
        Some((entry[1] != Value::NIL, entry[2], entry[3]))
    }

    /// A request or a worker's job ends: an escape still deferred was left
    /// by an evaluation that ended some other way, and ends with it.
    pub(crate) fn drop_deferred_escapes(&mut self) {
        let Some(slot) = self.deferred_escapes_slot() else { return };
        if !matches!(self.var(slot), Value::UNBOUND | Value::NIL) {
            self.set_var(slot, Value::NIL);
        }
    }

    /// The slot of `romacs--deferred-escapes`, once an escape was ever
    /// deferred: none before, with no name looked up.
    pub(crate) fn deferred_escapes_slot(&self) -> Option<usize> {
        if self.deferred_escapes == 0 { return None; }
        self.known_slot_peek(Known::DeferredEscapes)
    }

    /// OBJECT's error has ended: no throw's mark is kept for it.
    pub(crate) fn retire_thrown_no_catch(&mut self, object: Value) {
        self.mutator.thrown_no_catch.retain(|&marked| marked != object);
    }

    /// A call of a closure, made here, whose body is F, compiled when the
    /// call is reached (GNU expands F then, eval.c eval_sub).
    pub(crate) fn reach_thunk(&mut self, b: &mut Builder, f: &Form) -> Result<usize> {
        let thunk = self.lazy_lambda(b, &[], &[Node::F(f)], true)?;
        let r = b.reg();
        b.emit(Op::Call(r, thunk, b.next, 0));
        Ok(r)
    }

    /// The special form HEAD's function names through a chain of symbol
    /// aliases (GNU indirect_function), if it ends at one.
    pub(crate) fn special_form_alias(&self, head: &str) -> Option<String> {
        self.special_form_alias_at(*self.names.get(head)?)
    }

    pub(crate) fn special_form_alias_at(&self, mut slot: usize) -> Option<String> {
        for _ in 0..self.slots.len() {
            let function = self.slots[slot].function;
            if let Some(name) = prim::name(function) {
                return prim::prims::special_forms::special_form_min(name).map(|_| name.to_owned());
            }
            slot = function.index_if(7)?.checked_sub(1)?;
            // By identity: a symbol of another obarray may share the spelling.
            let name = &self.symbol_names[slot];
            if self.names.get(name) == Some(&slot) && prim::prims::special_forms::special_form_min(name).is_some() {
                return Some(name.clone());
            }
        }
        None
    }

    /// Whether SLOT has no function: its cell was never set, or
    /// `fmakunbound' or `(fset F nil)' emptied it (GNU's void cell is nil).
    pub(crate) fn function_void(&self, slot: usize) -> bool {
        matches!(self.slots[slot].function, Value::UNBOUND | Value::NIL)
    }

    /// Whether a call of SLOT's function compiled now must read its cell
    /// again when reached: a void cell, or an autoload of a function, whose
    /// file may define a macro instead (Doom's `use-package! :commands' of
    /// evil-easymotion's `evilem-create').  GNU's eval_sub reads the cell at
    /// each evaluation of the call.
    pub(crate) fn function_late(&self, slot: usize) -> bool {
        let cell = self.slots[slot].function;
        self.function_void(slot) || (self.autoload_object(cell) && !self.autoload_macro(cell))
    }

    /// SLOT's cell read when reached: a void one takes the call at once, with
    /// no arguments, so its (void-function HEAD) comes before any argument
    /// runs. The caller compiles the call and points the jump returned past it.
    pub(crate) fn void_cell_guard(&mut self, b: &mut Builder, slot: usize) -> usize {
        let symbol = b.reg();
        b.emit(Op::Const(symbol, Value::reference(slot + 1, 7)));
        let cell = b.reg();
        let reader = self.slot("symbol-function");
        b.emit(Op::Sealed(cell, reader, symbol, 1));
        let void = b.emit(Op::Unless(cell, 0));
        let bound = b.emit(Op::Jump(0));
        b.code[void] = Op::Unless(cell, b.code.len());
        let r = b.reg();
        b.emit(Op::Direct(r, slot, b.next, 0));
        let after = b.emit(Op::Jump(0));
        b.code[bound] = Op::Jump(b.code.len());
        after
    }

    /// A call F whose head SLOT had no function when compiled: GNU's
    /// interpreter reads the cell when it reaches the call, and a head
    /// that became a macro by then (an autoload the body itself installed,
    /// a `defmacro' run after the defun) expands there (eval.c eval_sub).
    /// Emits that reach-time check: a cell that is now `(macro . F)' takes
    /// F's reach thunk, which compiles F as it stands then; an autoload is
    /// loaded first.
    /// Returns the register for F's value and the jump into the plain call,
    /// which the caller points past by `late_macro_join'.
    pub(crate) fn late_macro_guard(&mut self, b: &mut Builder, slot: usize, f: &Form) -> Result<(usize, usize)> {
        let out = b.reg();
        let symbol = b.reg();
        b.emit(Op::Const(symbol, Value::reference(slot + 1, 7)));
        let cell = b.reg();
        b.emit(Op::Sealed(cell, self.slot("symbol-function"), symbol, 1));
        let tag = b.reg();
        b.emit(Op::Sealed(tag, self.slot("car-safe"), cell, 1));
        let eq = self.slot("eq");
        let mut is = |vm: &mut Self, b: &mut Builder, name: &str| {
            let start = b.next;
            b.next += 2;
            b.emit(Op::Move(start, tag));
            b.emit(Op::Const(start + 1, vm.intern(name)));
            let r = b.reg();
            b.emit(Op::Sealed(r, eq, start, 2));
            r
        };
        let is_macro = is(self, b, "macro");
        let not_macro = b.emit(Op::Unless(is_macro, 0));
        let to_thunk = b.emit(Op::Jump(0));
        b.code[not_macro] = Op::Unless(is_macro, b.code.len());
        let is_autoload = is(self, b, "autoload");
        let plain = b.emit(Op::Unless(is_autoload, 0));
        // eval_sub loads an autoload, then dispatches on what it defined.
        self.call_registers(b, "autoload-do-load", &[cell, symbol]);
        b.code[to_thunk] = Op::Jump(b.code.len());
        let value = self.reach_thunk(b, f)?;
        b.emit(Op::Move(out, value));
        let done = b.emit(Op::Jump(0));
        b.code[plain] = Op::Unless(is_autoload, b.code.len());
        Ok((out, done))
    }

    /// The plain call's value R joins the guard's OUT; DONE jumps past it.
    pub(crate) fn late_macro_join(b: &mut Builder, (out, done): (usize, usize), r: usize) -> usize {
        b.emit(Op::Move(out, r));
        b.code[done] = Op::Jump(b.code.len());
        out
    }

    /// GNU's eager expansion of a file it loads (macroexp.el
    /// `internal-macroexpand-for-load', `macroexp--expand-all') applies
    /// compiler macros, and `eval-after-load''s (subr.el) quotes a quoted
    /// FORM with a lambda "so the compiler can look inside": FORM's macros
    /// expand as the file loads, in the context the load binds (Doom's
    /// `modulep!' reads its module's), not when the library named loads.
    /// The VM's eager compilation applies no compiler macro; this is that
    /// one's rewrite, while the symbol keeps a compiler macro.
    fn eager_eval_after_load(&self, f: &Form) -> Option<Form> {
        if self.mutator.lazy_regime || !self.source_load_active() {
            return None;
        }
        let Form::List(items) = f else { return None };
        let [Form::Sym(head), file, Form::List(quoted)] = items.as_slice() else { return None };
        let [Form::Sym(quote), body] = quoted.as_slice() else { return None };
        if head != "eval-after-load" || quote != "quote" {
            return None;
        }
        let symbol = Value::reference(*self.names.get(head)? + 1, 7);
        let key = Value::reference(*self.names.get("compiler-macro")? + 1, 7);
        if self.symbol_property(symbol, key).ok()? == Value::NIL {
            return None;
        }
        let lambda = Form::List(vec![Form::Sym("lambda".into()), Form::Sym("nil".into()), body.clone()]);
        Some(Form::List(vec![Form::Sym(head.clone()), file.clone(), Form::List(vec![Form::Sym("function".into()), lambda])]))
    }

    /// The slot of a call's head: by name, or for a symbol no name reaches
    /// (uninterned, or of another obarray) by its identity.
    pub(crate) fn head_slot(&self, head: &Form) -> Option<usize> {
        match head {
            Form::Sym(name) => self.names.get(name).copied(),
            Form::Generated(id) => self.generated_symbols.get(id).copied(),
            _ => None,
        }
    }

    pub(crate) fn expr_now(&mut self, b: &mut Builder, f: &Form) -> Result<usize> {
        if let Some(body) = self.native_save_match_data(f) {
            return self.save_match_data(b, body);
        }
        if let Some(call) = self.eager_eval_after_load(f) {
            return self.expr(b, &call);
        }
        // REENTRY(expand_macro, held): an open compiler builder holds collection
        if let Some(expanded) = self.expand_macro(f)? {
            return self.expr(b, &expanded);
        }
        self.expr_unexpanded(b, f)
    }

    /// GNU `eval_sub` checks the argument list before the head, so a
    /// one-element dotted form is (wrong-type-argument listp TAIL); with
    /// more elements a non-symbol head is invalid, and a function call
    /// signals on the final atom when it walks its arguments.
    fn compile_dotted(&mut self, b: &mut Builder, items: &[Form], tail: &Form) -> Result<usize> {
        let quote = |f: Form| Form::List(vec![Form::Sym("quote".into()), f]);
        // A function object (closure, subr) is a function head too.
        let lambda = matches!(&items[0], Form::List(l) if matches!(l.first(), Some(Form::Sym(s)) if s == "lambda"))
            || matches!(&items[0], Form::Object(object) if object.value(self).is_ok_and(|v| matches!(v.tag(), 4 | 6)));
        let (condition, data) = if items.len() == 1 || matches!(items[0], Form::Sym(_) | Form::Generated(_)) || lambda {
            ("wrong-type-argument", vec![Form::Sym("listp".into()), tail.clone()])
        } else {
            ("invalid-function", vec![items[0].clone()])
        };
        let signal = Form::List(vec![
            Form::Sym("signal".into()),
            quote(Form::Sym(condition.into())),
            quote(Form::List(data)),
        ]);
        self.expr(b, &signal)
    }

    /// GNU `eval_sub` (src/eval.c) passes a non-symbol head through `function`:
    /// a lambda becomes a closure applied to the evaluated arguments; a
    /// function object applies directly; any other head signals
    /// `(invalid-function HEAD)` before an argument is evaluated.
    fn compile_non_symbol_head(&mut self, b: &mut Builder, a: &[Form]) -> Result<usize> {
        match &a[0] {
            Form::List(l) if matches!(l.first(), Some(Form::Sym(s)) if s == "lambda") => {
                let function = Form::List(vec![Form::Sym("function".into()), a[0].clone()]);
                let mut call = vec![Form::Sym("funcall".into()), function];
                call.extend(a[1..].iter().cloned());
                self.expr(b, &Form::List(call))
            }
            Form::Object(object) if object.value(self).is_ok_and(|v| matches!(v.tag(), 4 | 6)) => {
                let mut call = vec![Form::Sym("funcall".into()), a[0].clone()];
                call.extend(a[1..].iter().cloned());
                self.expr(b, &Form::List(call))
            }
            head => {
                let quote = |f: Form| Form::List(vec![Form::Sym("quote".into()), f]);
                let signal = Form::List(vec![
                    Form::Sym("signal".into()),
                    quote(Form::Sym("invalid-function".into())),
                    quote(Form::List(vec![head.clone()])),
                ]);
                self.expr(b, &signal)
            }
        }
    }

    /// F, no call of a Lisp macro, compiled.
    pub(crate) fn expr_unexpanded(&mut self, b: &mut Builder, f: &Form) -> Result<usize> {
        if let Some(expanded) = expand::expand(f)? {
            return self.expr(b, &expanded);
        }
        let emit_const = |b: &mut Builder, value: Value| {
            let r = b.reg();
            b.emit(Op::Const(r, value));
            Ok(r)
        };
        match f {
            Form::Dotted(items, tail) => self.compile_dotted(b, items, tail),
            Form::Float(_) | Form::String(_) | Form::Bytes(_) | Form::Vector(_) => {
                let value = self.literal(f)?;
                emit_const(b, value)
            }
            Form::Int(n) => emit_const(b, Value::integer(*n)?),
            // GNU eval_sub: an object that is neither a symbol nor a cons
            // evaluates to itself; one with position asks the flag as it runs.
            Form::Object(object) => {
                let value = object.value(self)?;
                if let Some(form) = self.positioned_form(value)? { return self.expr(b, &form); }
                emit_const(b, value)
            }
            Form::Sym(s) if s == "nil" || s == "t" => emit_const(b, if s == "nil" { Value::NIL } else { Value::TRUE }),
            Form::Sym(s) if s.starts_with(':') => {
                let value = self.intern(s);
                emit_const(b, value)
            }
            Form::Sym(s) => Ok(self.lookup(b, s)),
            Form::Generated(id) => {
                let r = b.reg();
                if let Some(binding) = b.env.get(&Name::Generated(*id)) {
                    b.emit(if binding.cell { Op::ReadCell(r, binding.reg) } else { Op::Move(r, binding.reg) });
                } else {
                    let symbol = self.generated_symbol(*id);
                    b.emit(Op::Global(r, symbol.index(7)? - 1));
                }
                Ok(r)
            }
            Form::List(a) if a.is_empty() => emit_const(b, Value::NIL),
            Form::List(a) => {
                if !matches!(&a[0], Form::Sym(_) | Form::Generated(_)) {
                    return self.compile_non_symbol_head(b, a);
                }
                let items: Vec<node::Node<'_>> = a.iter().map(node::Node::F).collect();
                self.expr_call(b, node::Node::F(f), &items)
            }
        }
    }

    pub(crate) fn condition_case(&mut self, b: &mut Builder, rest: &[Form]) -> Result<usize> {
        // Macro-generated handler variables carry identity, not an interned name.
        let variable = rest[0].name()?;
        if variable.source() == Some("t") {
            return Err("cannot bind a constant".into());
        }
        let mut clauses = Vec::new();
        let mut success = None;
        for clause in &rest[2..] {
            let clause = clause.list()?;
            // internal_lisp_condition_case ignores a nil handler.
            if clause.is_empty() {
                continue;
            }
            if matches!(&clause[0], Form::Sym(name) if name == ":success") {
                success.get_or_insert(clause);
            } else {
                let conditions = self.literal(&clause[0])?;
                clauses.push((clause, conditions));
            }
        }
        let dest = b.reg();
        let payload = b.reg();
        let mut handlers = Vec::new();
        for (_, conditions) in clauses.iter().rev() {
            handlers.push(b.emit(Op::Condition(payload, *conditions, 0)));
        }
        let value = self.expr(b, &rest[1])?;
        b.emit(Op::Move(dest, value));
        b.emit(Op::PopHandlers(clauses.len()));
        if let Some(clause) = success {
            b.emit(Op::Move(payload, value));
            self.condition_arm(b, &variable, payload, &clause[1..], dest)?;
        }
        let mut ends = vec![b.emit(Op::Jump(0))];
        for ((clause, conditions), handler) in clauses.into_iter().zip(handlers.into_iter().rev()) {
            b.code[handler] = Op::Condition(payload, conditions, b.code.len());
            // All clauses belong to one dynamic scope; the unwinder removes its
            // siblings before entering this arm, not just the matching clause.
            self.condition_arm(b, &variable, payload, &clause[1..], dest)?;
            ends.push(b.emit(Op::Jump(0)));
        }
        let end = b.code.len();
        for jump in ends {
            b.code[jump] = Op::Jump(end);
        }
        Ok(dest)
    }

    fn condition_arm(
        &mut self,
        b: &mut Builder,
        variable: &Name,
        payload: usize,
        body: &[Form],
        dest: usize,
    ) -> Result<()> {
        let saved = b.env.clone();
        let dynamic = if variable.source() == Some("nil") {
            0
        } else {
            let reg = b.reg();
            b.emit(Op::Move(reg, payload));
            let cell = !self.binds_dynamically(b, variable, false);
            if cell {
                b.emit(Op::Cell(reg));
            }
            self.bind(
                b,
                &(variable.clone(), Binding { reg, cell, late: false, shadow: None }),
            )
        };
        let result = self.progn(b, body)?;
        b.emit(Op::Move(dest, result));
        if dynamic != 0 {
            b.emit(Op::Unbind(dynamic));
        }
        b.env = saved;
        Ok(())
    }

    /// Whether a binding of NAME is dynamic: every binding of a symbol
    /// under dynamic scope, an uninterned one's too, as GNU's specbind binds
    /// the symbol object; otherwise a special variable's, B's local specials
    /// counting when LOCAL. A compiler temporary is no Lisp symbol, so it
    /// stays a local and never takes a symbol slot.
    pub(crate) fn binds_dynamically(&self, b: &Builder, name: &Name, local: bool) -> bool {
        match name {
            Name::Generated(id) => self.mutator.dynamic_scope && self.generated_symbols.contains_key(id),
            Name::Source(n) => self.mutator.dynamic_scope || self.special_name(n) || self.mutator.pending_specials.contains(n.as_str())
                || (local && b.local_specials.contains(n.as_str())),
        }
    }

    /// The symbol slot of NAME.
    pub(crate) fn name_slot(&mut self, name: &Name) -> usize {
        match name {
            Name::Source(source) => self.slot(source),
            Name::Generated(id) => self.generated_symbol(*id).index(7).expect("a generated symbol") - 1,
        }
    }

    /// Bind NAME as BINDING says, in B's environment: 1 when the binding
    /// is a static dynamic one (`Op::Bind'), else 0.  A late binding stays
    /// late whatever the forms compiled since declared (its cleanup is
    /// `Op::UnbindLate'), and keeps the lexical binding of NAME it hides.
    pub(crate) fn bind(&mut self, b: &mut Builder, (name, binding): &(Name, Binding)) -> usize {
        if binding.late {
            let slot = self.name_slot(name);
            b.emit(Op::BindLate(slot, binding.reg));
            let shadow = b.env.get(name).copied().map(|outer| {
                let id = expand::generated_id();
                b.env.insert(Name::Generated(id), outer);
                id
            });
            b.env.insert(name.clone(), Binding { shadow, ..*binding });
            0
        } else if self.binds_dynamically(b, name, true) {
            let slot = self.name_slot(name);
            b.emit(Op::Bind(slot, binding.reg));
            1
        } else {
            b.env.insert(name.clone(), *binding);
            0
        }
    }

    /// Read binding V of the variable NAME into R.  A late one that hides
    /// another (`Binding::shadow') reads that while it is dynamic.
    pub(crate) fn read_binding(&mut self, b: &mut Builder, name: &Name, v: Binding, r: usize) {
        if !v.late {
            b.emit(if v.cell { Op::ReadCell(r, v.reg) } else { Op::Move(r, v.reg) });
            return;
        }
        let slot = self.name_slot(name);
        if let Some(outer) = v.shadow.and_then(|id| b.env.get(&Name::Generated(id)).copied()) {
            let flag = b.reg();
            b.emit(Op::LateForwarded(flag, v.reg));
            let lexical = b.emit(Op::Unless(flag, 0));
            self.read_binding(b, name, outer, r);
            let end = b.emit(Op::Jump(0));
            b.code[lexical] = Op::Unless(flag, b.code.len());
            b.emit(Op::ReadLate(r, v.reg, slot));
            b.code[end] = Op::Jump(b.code.len());
        } else {
            b.emit(Op::ReadLate(r, v.reg, slot));
        }
    }

    /// Set binding V of the variable NAME to register VALUE, as
    /// `read_binding' reads it.
    pub(crate) fn write_binding(&mut self, b: &mut Builder, name: &Name, v: Binding, value: usize) {
        if !v.late {
            b.emit(if v.cell { Op::WriteCell(v.reg, value) } else { Op::Move(v.reg, value) });
            return;
        }
        let slot = self.name_slot(name);
        if let Some(outer) = v.shadow.and_then(|id| b.env.get(&Name::Generated(id)).copied()) {
            let flag = b.reg();
            b.emit(Op::LateForwarded(flag, v.reg));
            let lexical = b.emit(Op::Unless(flag, 0));
            self.write_binding(b, name, outer, value);
            let end = b.emit(Op::Jump(0));
            b.code[lexical] = Op::Unless(flag, b.code.len());
            b.emit(Op::WriteLate(v.reg, value, slot));
            b.code[end] = Op::Jump(b.code.len());
        } else {
            b.emit(Op::WriteLate(v.reg, value, slot));
        }
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;
    #[test]
    fn sibling_closures_share_one_mutable_cell_through_compaction() {
        let mut vm = Vm::new();
        let pair = vm
            .eval_source_raw("(let ((x 7)) (cons (lambda () (setq x (1+ x))) (lambda () x)))")
            .unwrap();
        let mut roots = [pair];
        vm.collect(&mut roots);
        let (writer, reader) = vm.cons_pair(roots[0]).unwrap();
        let w = &vm.closures[writer.index(4).unwrap()].captures;
        let r = &vm.closures[reader.index(4).unwrap()].captures;
        assert_eq!(w, r);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].tag(), 5);
        assert_eq!(vm.cells.len(), 1);
        vm.declare_special_raw("survivor", reader);
        vm.collect(&mut []);
        assert_eq!(
            vm.cells.len(),
            1,
            "reader keeps the shared binding alive after writer dies"
        );
        let value = vm.eval_source_raw("(funcall survivor)").unwrap();
        assert_eq!(value.as_integer().unwrap(), 7);
    }

    #[test]
    fn immutable_captures_are_inline_values_not_shared_cells() {
        let mut vm = Vm::new();
        let value = vm.eval_source_raw("(let ((a 7)) (lambda () a))").unwrap();
        let captures = &vm.closures[value.index(4).unwrap()].captures;
        assert_eq!(
            captures,
            &[Value::integer(7).unwrap()],
            "immutable binding should not be boxed"
        );
        assert!(vm.cells.is_empty());
    }

    #[test]
    fn macro_expanded_mutation_shares_the_binder_not_a_snapshot() {
        let mut vm = Vm::new();
        let value = vm.eval_source_raw("(defmacro bump () '(setq a (1+ a))) (let ((a 0)) (let ((writer (lambda () (bump))) (reader (lambda () (bump)))) (funcall writer) (funcall reader)))").unwrap();
        assert_eq!(
            value.as_integer().unwrap(),
            2,
            "macro-introduced writes need a shared lexical cell"
        );
    }

    #[test]
    fn unused_lexicals_are_not_retained_by_a_closure() {
        let mut vm = Vm::new();
        let baseline = vm.conses.live();
        let value = vm
            .eval_source_raw("(let ((a (cons 1 nil)) (unused (cons 2 nil))) (lambda () a))")
            .unwrap();
        let mut roots = [value];
        vm.collect(&mut roots);
        assert_eq!(
            vm.conses.live(),
            baseline + 1,
            "closure must not retain the unused cons"
        );
        assert_eq!(vm.closures[roots[0].index(4).unwrap()].captures.len(), 1);
    }

    #[test]
    fn captures_only_compiled_free_variables() {
        let mut vm = Vm::new();
        for (source, count) in [
            ("(let ((a 1) (b 2) (c 3) (d 4)) (lambda (x) (+ a x)))", 1),
            ("(let ((a 1) (b 2)) (lambda (a) a))", 0),
            ("(let ((a 1) (b 2)) (lambda () 'a))", 0),
            ("(let ((a 1) (b 2)) (lambda () (lambda () b)))", 1),
            (
                "(defmacro read-a () 'a) (let ((a 1) (b 2)) (lambda () (read-a)))",
                1,
            ),
        ] {
            let value = vm.eval_source_raw(source).unwrap();
            let closure = &vm.closures[value.index(4).unwrap()];
            assert_eq!(closure.captures.len(), count, "{source}");
            assert_eq!(vm.functions[closure.function].captures, count);
        }
    }
}

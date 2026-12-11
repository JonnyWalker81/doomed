//! Request-owned code uses stable slots. Explicit compile handles remain pinned.
use super::*;

#[derive(Default, romacs_snapshot::Snapshot)]
pub(super) struct RequestCode {
    pub(super) permanent: Vec<bool>,
    pub(super) live: Vec<bool>,
    free: Vec<usize>,
    compiling: bool,
    compiled: Vec<usize>,
    /// Request functions that may have become garbage since the last
    /// collection, which only a collection can retire (`counted').
    pub(super) since_collection: usize,
    /// By function, whether it counts in `since_collection'. An install
    /// counts until its entry is released as its request returns
    /// (`release_request_entry') or it becomes a definition (with the
    /// closures its code makes), which its symbol keeps live; a lazily held
    /// body never counts, being live with its function. A definition
    /// another one replaces counts again (`charge_definition').
    counted: Vec<bool>,
    /// Request entries released by a continuation of the engine that ran
    /// them (Lisp's `eval'), freed by that engine at its next step
    /// (`threaded::release_requests`), which drops its own lowering first.
    pub(super) released: Vec<usize>,
}

impl RequestCode {
    /// Whether function ID is free for an install to reuse, for tests.
    #[cfg(test)]
    pub(super) fn is_free(&self, id: usize) -> bool {
        self.free.contains(&id)
    }
    /// The function ids free for a request to take.
    pub(super) fn free_ids(&self) -> &[usize] {
        &self.free
    }
}

impl Vm {
    pub(super) fn require_live_function(&self, function: usize) -> Result<()> {
        if self.request_code.live.get(function) == Some(&true) {
            Ok(())
        } else {
            Err("invalid function".into())
        }
    }
    pub(crate) fn install_code(&mut self, function: Function) -> usize {
        self.install_slot(function, self.request_code.compiling)
    }
    /// Install FUNCTION, request-owned when REQUEST.
    fn install_slot(&mut self, function: Function, request: bool) -> usize {
        #[cfg(test)]
        INSTALLS.set(INSTALLS.get() + 1);
        let code = &mut self.request_code;
        let id = if request
            && let Some(id) = code.free.pop()
        {
            self.functions.set(id, Arc::new(function));
            code.live[id] = true;
            id
        } else {
            let id = self.functions.len();
            self.functions.push(Arc::new(function));
            code.permanent.push(!request);
            code.live.push(true);
            code.counted.push(false);
            id
        };
        if request {
            // Only an enclosing compile_request collects what it compiled.
            if code.compiling {
                code.compiled.push(id);
            }
            self.count_code(id);
        }
        id
    }
    /// Request function ID may be garbage at the next collection: it counts
    /// toward the one `finish_request' makes for code.
    fn count_code(&mut self, id: usize) {
        let code = &mut self.request_code;
        if code.live[id] && !code.permanent[id] && !std::mem::replace(&mut code.counted[id], true) {
            code.since_collection += 1;
        }
    }
    /// Request function ID is live by construction, or gone: it no longer
    /// counts toward a collection.
    fn uncount_code(&mut self, id: usize) {
        let code = &mut self.request_code;
        if std::mem::replace(&mut code.counted[id], false) {
            code.since_collection -= 1;
        }
    }
    /// A collection with no request running retired the code that was
    /// garbage: what is left counts toward no collection.
    pub(super) fn reset_code_count(&mut self) {
        let code = &mut self.request_code;
        code.counted.fill(false);
        code.since_collection = 0;
    }
    /// FUNCTION and the functions its code makes closures of, transitively:
    /// a definition's code, live while its closure is.
    fn code_tree(&self, function: usize) -> Vec<usize> {
        let mut tree = vec![function];
        let mut seen = HashSet::default();
        seen.insert(function);
        let mut next = 0;
        while let Some(&id) = tree.get(next) {
            next += 1;
            let f = &self.functions[id];
            let children = f.code.iter().filter_map(|op| match *op {
                Op::Closure(_, child, _) => Some(child),
                _ => None,
            });
            let pending = f.pending.iter().flat_map(|body| body.children.iter().copied());
            for child in children.chain(pending).collect::<Vec<_>>() {
                if child < self.functions.len() && seen.insert(child) {
                    tree.push(child);
                }
            }
        }
        tree
    }
    /// A function cell went from OLD to NEW (`define_function'). NEW's
    /// request code is a definition now, which the symbol keeps live, so it
    /// counts toward no collection; OLD's, superseded, may be garbage and
    /// counts again: redefining a function again and again (an
    /// `eval-buffer' of an init, a test rerun) still brings a collection,
    /// which object pacing, counting heap objects only, would not.
    pub(super) fn charge_definition(&mut self, old: Value, new: Value) {
        let (old, new) = (self.cell_code(old), self.cell_code(new));
        if old == new {
            return;
        }
        if let Some(function) = new {
            for id in self.code_tree(function) {
                self.uncount_code(id);
            }
        }
        if let Some(function) = old {
            for id in self.code_tree(function) {
                self.count_code(id);
            }
        }
    }
    /// The request function a function cell's VALUE runs: a private closure's,
    /// also as a macro's `(macro . CLOSURE)'.
    fn cell_code(&self, value: Value) -> Option<usize> {
        let value = match self.cons_pair_if(value) {
            Some((head, tail)) if head == Value::reference(self.names.get("macro").copied()? + 1, 7) => tail,
            _ => value,
        };
        if Self::image_value(value) {
            return None;
        }
        let closure = value.index_if(4)?;
        let function = self.closures.get(closure)?.function;
        (!self.request_code.permanent.get(function).copied().unwrap_or(true)).then_some(function)
    }

    /// Run BUILD outside any request's compilation: what it installs is
    /// permanent, owned by no request.
    pub(super) fn compile_permanent<T>(&mut self, build: impl FnOnce(&mut Self) -> T) -> T {
        let compiling = std::mem::replace(&mut self.request_code.compiling, false);
        let result = build(self);
        self.request_code.compiling = compiling;
        result
    }

    pub(super) fn compile_request<'n>(&mut self, node: impl Into<Node<'n>>) -> Result<(usize, Vec<usize>)> {
        // REENTRY(compile_node, held): an open compiler builder holds collection
        self.request_compilation(|vm| vm.compile_node(node.into()))
    }

    pub(super) fn compile_eval_request(
        &mut self, form: &Form, outer: &NameMap<Name, Binding>, specials: LocalSpecials,
    ) -> Result<(usize, Vec<Name>)> {
        self.request_compilation(|vm| vm.compile_entry(Node::F(form), outer, specials)).map(|(entry, _)| entry)
    }

    fn request_compilation<T>(&mut self, compile: impl FnOnce(&mut Self) -> Result<T>) -> Result<(T, Vec<usize>)> {
        let previous = self.request_code.compiling;
        let start = self.request_code.compiled.len();
        self.request_code.compiling = true;
        // REENTRY(compile, held): an open compiler builder holds collection
        let result = compile(self);
        if result.is_err() {
            self.request_code.since_collection += 1;
        }
        self.request_code.compiling = previous;
        let compiled = self.request_code.compiled[start..].to_vec();
        if !previous {
            self.request_code.compiled.clear();
        }
        result.map(|id| (id, compiled))
    }

    /// Compile a lazily held body (R215) as request-owned code, so its nested
    /// closures are retired by the collector like any other request's.
    pub(super) fn compile_lazy_request(
        &mut self,
        args: &[Form],
        body: &[crate::node::Node<'_>],
        outer: &NameMap<Name, Binding>,
        local_specials: &LocalSpecials,
    ) -> Result<(usize, Vec<Name>)> {
        let previous = self.request_code.compiling;
        let start = self.request_code.compiled.len();
        self.request_code.compiling = true;
        let result = self.function(args, body, outer, local_specials);
        if result.is_err() {
            self.request_code.since_collection += 1;
        }
        // The body is live with the function that held it.
        for id in self.request_code.compiled[start..].to_vec() {
            self.uncount_code(id);
        }
        self.request_code.compiling = previous;
        if !previous {
            self.request_code.compiled.clear();
        }
        result
    }

    /// Move a freshly installed function out of its slot and free the slot.
    /// The moved code keeps its child function IDs and cache ordinals.
    pub(super) fn take_compiled_function(&mut self, id: usize) -> Function {
        let function = std::mem::replace(
            Arc::get_mut(self.functions.change(id)).expect("fresh code is private"),
            Function {
                capture_mutations: Vec::new(),
                code: Vec::new(),
                regs: 0,
                captures: 0,
                arity: 0,
                required: 0,
                rest: false,
                sites: Vec::new(),
                lazy: None,
                pending: None,
                dynamic: None,
                environment: None,
                params: None,
                key: None,
                macros: Box::default(),
            },
        );
        if self.request_code.live[id] && !self.request_code.permanent[id] {
            self.uncount_code(id);
            self.request_code.live[id] = false;
            self.request_code.free.push(id);
        }
        function
    }

    pub(super) fn reserve_request_artifact(
        &mut self,
        functions: impl IntoIterator<Item = Function>,
    ) -> Vec<usize> {
        // Request-owned placeholders holding no code: an unwinding failure
        // leaves only unreachable placeholders, which a collection reclaims.
        functions
            .into_iter()
            .map(|f| self.install_slot(f, true))
            .collect()
    }

    /// Evaluate a single-use form. Unlike `compile`, this does not create a
    /// permanent executable handle.
    ///
    /// This call may mark/compact even after a short request, including on error.
    /// Only the returned `Value` is rewritten. Inside the crate, any other raw
    /// heap `Value` must be passed to `execute_rooted`/`collect` as a root or not
    /// reused; embedders hold `Local`/`Rooted` (handle.rs) and cannot get one.
    pub(crate) fn eval_form_raw(&mut self, form: &Form) -> Result<Value> {
        // REENTRY(compile_request, held): an open compiler builder holds collection
        let outcome = self.compile_request(form).and_then(|(id, _)| {
            // REENTRY(execute_raw, clean): FORM's objects are rooted
            let outcome = self.execute_raw(id);
            // A top-level request entry is never wrapped in a Closure. Its
            // children may escape, but the entry itself has a single owner.
            self.release_request_entry(id);
            outcome
        });
        // REENTRY(finish_request, collector): the request's result is its root
        self.finish_request(outcome)
    }

    /// Evaluate FORM, a datum evaluated again and again (a mode-line
    /// `:eval'), through its cached code (`cached_datum'). One with no
    /// structural key is compiled for this use alone, as `eval_form_raw'.
    pub(crate) fn eval_datum_raw(&mut self, form: &Form) -> Result<Value> {
        // REENTRY(cached_datum, held): an open compiler builder holds collection
        match self.cached_datum(form) {
            Ok(Some(function)) => {
                // REENTRY(execute_raw, clean): the cached code roots its constants
                let outcome = self.execute_raw(function);
                // REENTRY(finish_request, collector): the request's result is its root
                self.finish_request(outcome)
            }
            // REENTRY(eval_form_raw, clean): FORM's objects are rooted
            Ok(None) => self.eval_form_raw(form),
            // REENTRY(finish_request, collector): the request's result is its root
            Err(error) => self.finish_request(Err(error)),
        }
    }

    pub(super) fn release_request_entry(&mut self, id: usize) {
        // A compiled-Lisp entry whose run failed before its first call still
        // holds its body pending.
        self.uncount_code(id);
        self.drop_request_function(id);
        for program in self.programs_mut() {
            program.release_entry(id);
        }
    }

    pub(super) fn finish_request(&mut self, mut outcome: Result<Value>) -> Result<Value> {
        if self.mutator.eval_depth == 0 {
            self.mutator.propagated_escape = None;
            self.mutator.propagated_escape_hooked = false;
            self.mutator.propagated_eval_depth = None;
            self.drop_deferred_escapes();
        }
        // A request boundary: no engine's registers are live here, and any
        // suspended frame or caller below holds its Values in traced storage
        // unless it holds collection (`Vm::may_collect`). Only an outermost
        // request retires request code, so only one collects for its count.
        let outermost = self.mutator.stack.depth() == 0;
        if self.may_collect(0)
            && self.mutator.stack.is_empty()
            && (self.collection_due()
                || (outermost && self.request_code.since_collection >= self.code_collection_threshold()))
        {
            match &mut outcome {
                Ok(value) => self.collect(std::slice::from_mut(value)),
                // REENTRY(collect, collector): at a request boundary, when may_collect(0)
                Err(_) => self.collect(&mut []),
            }
            // A nested request's caller polls soon for what this left.
            if self.mutator.eval_depth > 0 && self.aftermath_pending() { self.request_poll(); }
        }
        // An embedder's request ends here: a safe point for what collections
        // left pending, its result rooted (VM2-GC-FINALIZER). The run's
        // failures are its own (its finalizers' are logged).
        debug_assert!(self.mutator.eval_depth > 0 || !self.aftermath_held(), "no engine runs at a request's end");
        if self.mutator.eval_depth == 0 && let Some(runner) = self.safe_runner(0) {
            let frame = self.root_frame(&[*outcome.as_ref().unwrap_or(&Value::NIL)]);
            // REENTRY(run_aftermath, rooted): the outcome's value is a RootFrame across the run, read back
            let _ = self.run_aftermath(runner, false);
            let [value] = self.release_frame(frame);
            if let Ok(kept) = &mut outcome { *kept = value; }
        }
        outcome
    }

    /// How much request code a request boundary lets accumulate before it
    /// collects: 1024 functions, or a quarter of the code installed, so that,
    /// as with objects (`gc_threshold`), the collections a load pays grow
    /// with what it adds rather than with what the heap already holds.
    /// The request-owned functions alive: what placed code adds while it is
    /// held and gives back once a collection finds it dropped.
    pub(crate) fn request_code_counts(&self) -> usize {
        let code = &self.request_code;
        (0..self.functions.len())
            .filter(|&id| code.live[id] && !code.permanent[id])
            .count()
    }
    pub(super) fn code_collection_threshold(&self) -> usize {
        ((self.functions.len() - self.request_code.free.len()) / 4).max(1024)
    }

    pub(super) fn retire_code(&mut self, marks: &[bool]) {
        for program in self.programs_mut() {
            program.retire_code(marks);
        }
        // The work follows what died, not what lives.
        for id in 0..marks.len() {
            if !marks[id] && self.request_code.live[id] {
                self.drop_request_function(id);
            }
        }
    }
    /// Free request function ID and what only it owns: its code and any lazy
    /// or pending body.
    fn drop_request_function(&mut self, id: usize) {
        // Retirement is the collector's: the table's `Arc` stays its own.
        let f = Arc::get_mut(self.functions.collector_change(id)).expect("request code is private at a wait point");
        f.code = Vec::new();
        f.sites = Vec::new();
        f.capture_mutations = Vec::new();
        f.lazy = None;
        f.pending = None;
        f.macros = Box::default();
        self.request_code.live[id] = false;
        self.request_code.free.push(id);
    }
}

#[cfg(test)]
thread_local! {
    /// Functions installed on this thread, request-owned or not.
    pub(super) static INSTALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    fn form(text: &str) -> Form {
        Form::from_json(serde_json::from_str(text).unwrap()).unwrap()
    }
    #[test]
    fn retired_function_ids_are_rejected() {
        let name = "request_code::tests::retired_function_ids_are_rejected";
        if std::env::var("VM2_GC_PROBE_CHILD").as_deref() != Ok(name) {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env("VM2_GC_PROBE_CHILD", name)
                .status()
                .unwrap();
            assert!(status.success(), "retired-ID probe failed: {status}");
            return;
        }
        let mut vm = Vm::new();
        vm.eval_form_raw(&form(r#"["+",1,2]"#)).unwrap();
        let id = vm.request_code.live.iter().position(|live| !live).unwrap();
        assert_eq!(vm.execute_raw(id).unwrap_err().to_string(), "invalid function");
        assert_eq!(
            vm.execute_rooted(id, &mut []).unwrap_err().to_string(),
            "invalid function"
        );
        assert_eq!(
            threaded::execute_args(&mut vm, id, &[])
                .unwrap_err()
                .to_string(),
            "invalid function"
        );
        assert_eq!(vm.dump_ir(id).unwrap_err().to_string(), "invalid function");
        assert_eq!(
            vm.execute_raw(usize::MAX).unwrap_err().to_string(),
            "invalid function"
        );
        let live = vm.compile(&form(r#"["+",20,22]"#)).unwrap();
        assert_eq!(vm.execute_raw(live).unwrap().as_integer().unwrap(), 42);
    }
    /// A mode-line `:eval' form compiles once, not at every redisplay, and
    /// again only when a macro it expanded is redefined.
    #[test]
    fn repeated_mode_line_eval_forms_compile_once() {
        let mut vm = Vm::new();
        // Counts collections, so no forced ones (`ROMACS_GC_STRESS`).
        vm.set_gc_stress(0);
        vm.set_frame_geometry(80, 25, 1, 1).unwrap();
        vm.eval_source_raw("(defmacro ml-probe () \"one\") (setq ml-format '(:eval (concat (ml-probe) \"!\")))").unwrap();
        let shown = |vm: &mut Vm| {
            let value = vm.eval_source_raw("(format-mode-line ml-format)").unwrap();
            vm.display(value).unwrap()
        };
        assert_eq!(shown(&mut vm), "\"one!\"");
        let compiled = (vm.request_code.since_collection, vm.heap_stats().collections);
        for _ in 0..50 {
            assert_eq!(shown(&mut vm), "\"one!\"");
        }
        let now = (vm.request_code.since_collection, vm.heap_stats().collections);
        assert_eq!(now, compiled, "a redisplay compiled the :eval form again");
        vm.eval_source_raw("(defmacro ml-probe () \"two\")").unwrap();
        assert_eq!(shown(&mut vm), "\"two!\"");
    }
    /// A native caller's prepared call is made once and reused.
    #[test]
    fn prepared_source_calls_are_made_once() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun prepared-probe (a b) (+ a b))").unwrap();
        let call = "(lambda (a b) (prepared-probe a b))";
        let args = |n| [Value::integer(n).unwrap(), Value::integer(2).unwrap()];
        assert_eq!(vm.call_prepared_source_raw(call, &args(0)).unwrap().as_integer().unwrap(), 2);
        let (functions, requests) = (vm.functions.len(), vm.request_code.since_collection);
        for n in 1..100 {
            assert_eq!(vm.call_prepared_source_raw(call, &args(n)).unwrap().as_integer().unwrap(), n + 2);
        }
        assert_eq!((vm.functions.len(), vm.request_code.since_collection), (functions, requests), "a call compiled code");
    }
    /// The first call prepares its lambda, which runs Lisp; a moving
    /// collection there must not leave the caller's arguments stale.
    #[test]
    fn a_first_prepared_call_keeps_its_arguments_across_collection() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun prepared-pair (a b) (list (car a) (aref b 0)))").unwrap();
        // Garbage below the arguments, so a collection moves them.
        vm.eval_source_raw("(dotimes (_ 100) (list 1 2) (make-vector 2 0))").unwrap();
        let pair = vm.eval_source_raw("(cons (list 'first (make-string 3 ?a)) (vector 'second))").unwrap();
        let (a, b) = vm.cons_pair(pair).unwrap();
        vm.set_gc_stress(1);
        let before = vm.heap_stats().collections;
        let value = vm.call_prepared_source_raw("(lambda (a b) (prepared-pair a b))", &[a, b]).unwrap();
        assert!(vm.heap_stats().collections > before, "the preparation collected");
        assert_eq!(vm.display(value).unwrap(), "(first second)");
    }
    /// Entries released as their requests return need no collection: they
    /// do not count toward the one the 1024th retirable function forces.
    #[test]
    fn released_request_entries_do_not_force_collections() {
        let mut vm = Vm::new();
        // Counts collections, so no forced ones (`ROMACS_GC_STRESS`).
        vm.set_gc_stress(0);
        vm.eval_source_raw("(defun released-probe (n) (eval (list '+ n 1)))").unwrap();
        let before = vm.heap_stats().collections;
        vm.eval_source_raw("(dotimes (i 5000) (released-probe i))").unwrap();
        assert_eq!(vm.heap_stats().collections, before, "5000 released eval entries forced a collection");
        assert!(vm.request_code.since_collection < 16, "{} retirable functions counted", vm.request_code.since_collection);
    }
    /// A loaded file's top-level entries go as they return and its
    /// definitions are live: the load leaves no code a collection must
    /// retire, and its function slots grow by the definitions only.
    #[test]
    fn a_load_counts_no_code_toward_a_collection() {
        let path = std::env::temp_dir().join(format!("romacs-load-count-{}.el", std::process::id()));
        let mut text = String::new();
        for i in 0..400 {
            text.push_str(&format!("(defvar load-count-v{i} (list {i}))\n(put 'load-count-v{i} 'probe (list {i} {i}))\n"));
            text.push_str(&format!("(defun load-count-f{i} (x) (funcall (lambda (y) (+ x y {i})) x))\n"));
        }
        std::fs::write(&path, text).unwrap();
        let mut vm = Vm::new();
        // Counts collections, so no forced ones (`ROMACS_GC_STRESS`).
        vm.set_gc_stress(0);
        let live = |vm: &Vm| vm.request_code.live.iter().filter(|&&live| live).count();
        let (before, collections) = (live(&vm), vm.heap_stats().collections);
        vm.load_file(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(vm.request_code.since_collection, 0, "the load left code counted toward a collection");
        assert_eq!(vm.heap_stats().collections, collections);
        let grown = live(&vm) - before;
        assert!(grown <= 800, "{grown} functions live after loading 400 definitions");
        let value = vm.eval_source_raw("(load-count-f399 1)").unwrap();
        assert_eq!(value.as_integer().unwrap(), 401);
    }
    /// A definition another replaces may be garbage: redefining a function
    /// again and again brings code collections, so the old bodies do not
    /// pile up, and a closure still holding an old body runs it.
    #[test]
    fn superseded_definitions_count_toward_a_collection() {
        let mut vm = Vm::new();
        // Counts collections, so no forced ones (`ROMACS_GC_STRESS`).
        vm.set_gc_stress(0);
        let define = |n: i64| form(&format!(r#"["defalias",["quote","redef-probe"],["function",["lambda",[],{n}]]]"#));
        vm.eval_form_raw(&define(0)).unwrap();
        vm.eval_form_raw(&form(r#"["setq","redef-keeper",["symbol-function",["quote","redef-probe"]]]"#)).unwrap();
        let collections = vm.heap_stats().collections;
        for n in 1..5000 {
            vm.eval_form_raw(&define(n)).unwrap();
        }
        assert!(vm.heap_stats().collections > collections, "5000 redefinitions brought no collection");
        assert!(vm.functions.len() < 2500, "{} function slots after 5000 redefinitions", vm.functions.len());
        assert_eq!(vm.eval_form_raw(&form(r#"["funcall","redef-keeper"]"#)).unwrap().as_integer().unwrap(), 0);
        assert_eq!(vm.eval_form_raw(&form(r#"["redef-probe"]"#)).unwrap().as_integer().unwrap(), 4999);
    }
    /// Retiring code frees its sites where they are: rounds of dropped
    /// definitions take them back, the tables stay flat, and a function
    /// that lives through it keeps its code and its warm call.
    #[test]
    fn retired_code_gives_its_sites_back() {
        let mut vm = Vm::new();
        vm.set_gc_stress(0);
        vm.eval_source_raw("(defun retire-callee (x) (1+ x)) (defun retire-keeper (x) (retire-callee x))").unwrap();
        let mut sizes = vec![];
        for round in 0..6 {
            for i in 0..200 {
                let value = 1000 * round + i;
                vm.eval_source_raw(&format!("(defun retire-probe (x) (retire-callee (+ x {value}))) (retire-probe 0)")).unwrap();
            }
            assert_eq!(vm.eval_source_raw("(retire-keeper 1)").unwrap().as_integer().unwrap(), 2);
            vm.collect(&mut []);
            sizes.push(vm.mutator_rest.execution.sites());
        }
        // Natural collections land anywhere in a round; kept code would grow sites every round.
        assert!(sizes[5] < sizes[1] * 2, "sites grew across rounds: {sizes:?}");
        assert_eq!(vm.eval_source_raw("(retire-keeper 2)").unwrap().as_integer().unwrap(), 3);
        vm.gc.stress.verify = true;
        vm.collect(&mut []);
    }
    /// A native call into Lisp (a macro expander, a reader hook, a watcher)
    /// enters a permanent trampoline: no call installs a function, and a
    /// macro call's expansion installs only its own request's code.
    #[test]
    fn native_calls_into_lisp_install_no_function() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun native-probe (&rest args) (length args)) (defmacro native-twice (x) (list 'progn x x))").unwrap();
        let probe = vm.intern("native-probe");
        for n in [0, 3, 8, 9, 12] {
            let args: Vec<Value> = (0..n).map(|i| Value::integer(i).unwrap()).collect();
            vm.reader_call(probe, &args).unwrap();
            let installs = INSTALLS.get();
            for _ in 0..50 {
                assert_eq!(vm.reader_call(probe, &args).unwrap().as_integer().unwrap(), n);
            }
            assert_eq!(INSTALLS.get(), installs, "a native call with {n} arguments installed a function");
        }
        vm.eval_form_raw(&form(r#"["native-twice",1]"#)).unwrap();
        let installs = INSTALLS.get();
        for n in 0..20 {
            let value = vm.eval_form_raw(&form(&format!(r#"["native-twice",{n}]"#))).unwrap();
            assert_eq!(value.as_integer().unwrap(), n);
        }
        assert_eq!(INSTALLS.get(), installs + 20, "an expansion installed more than its request's entry");
    }
    #[test]
    fn short_distinct_requests_reuse_code_slots_without_collecting() {
        let mut vm = Vm::new();
        // Counts collections, so no forced ones (`ROMACS_GC_STRESS`).
        vm.set_gc_stress(0);
        for n in 0..100_000 {
            let form = Form::List(vec![Form::Sym("+".into()), Form::Int(n), Form::Int(2)]);
            assert_eq!(vm.eval_form_raw(&form).unwrap().as_integer().unwrap(), n + 2);
        }
        // Each entry is released as its request returns: its slot is reused
        // at once, with nothing left for a collection to retire.
        assert_eq!(vm.heap_stats().collections, 0);
        assert!(vm.functions.len() <= 1024, "function high-water slots grow");
        vm.collect(&mut []);
        assert!(vm.request_code.live.iter().all(|live| !live));
        assert!(vm.mutator_rest.execution.code_is_empty());
    }
    #[test]
    fn request_roots_preserve_definitions_closures_literals_and_warm_calls() {
        let mut vm = Vm::new();
        vm.set_collection_floor(64);
        vm.eval_source_raw("(defun target () '(41)) (defun caller () (car (target))) (setq keeper (let ((x '(42))) (lambda () (car x))))").unwrap();
        let pinned = vm.compile(&form(r#"["caller"]"#)).unwrap();
        assert_eq!(vm.execute_raw(pinned).unwrap().as_integer().unwrap(), 41);
        let garbage = form(r#"["progn",["cons",0,"nil"],0]"#);
        for _ in 0..100_000 {
            assert_eq!(vm.eval_form_raw(&garbage).unwrap().as_integer().unwrap(), 0);
        }
        vm.clear_source_cache();
        vm.collect(&mut []);
        assert_eq!(vm.execute_raw(pinned).unwrap().as_integer().unwrap(), 41);
        assert_eq!(
            vm.eval_source_raw("(funcall keeper)")
                .unwrap()
                .as_integer()
                .unwrap(),
            42
        );
        vm.eval_source_raw("(defun target () '(99))").unwrap();
        vm.collect(&mut []);
        assert_eq!(vm.execute_raw(pinned).unwrap().as_integer().unwrap(), 99);
        assert_eq!(
            vm.eval_source_raw("(catch 'tag (throw 'tag 17))")
                .unwrap()
                .as_integer()
                .unwrap(),
            17
        );
        assert_eq!(
            vm.eval_source_raw("(condition-case e (car 1) (error 23))")
                .unwrap()
                .as_integer()
                .unwrap(),
            23
        );
        vm.eval_source_raw("(setq timer-list (cons keeper nil))")
            .unwrap();
        vm.clear_source_cache();
        vm.collect(&mut []);
        assert_eq!(
            vm.eval_source_raw("(funcall (car timer-list))")
                .unwrap()
                .as_integer()
                .unwrap(),
            42
        );
        vm.eval_source_raw("(setq timer-list (cdr timer-list))")
            .unwrap();
        vm.clear_source_cache();
        vm.collect(&mut []);
        assert_eq!(vm.eval_source_raw("timer-list").unwrap(), Value::NIL);
        assert!(vm.heap_stats().collections > 1000);
        assert!(vm.functions.len() < 100, "dead request code retained");
    }
    #[test]
    fn distinct_source_requests_bound_existing_cache_roots() {
        let mut vm = Vm::new();
        for n in 0..10_000 {
            assert_eq!(
                vm.eval_source_raw(&format!("(let ((x {n})) (+ x 1))"))
                    .unwrap()
                    .as_integer()
                    .unwrap(),
                n + 1
            );
        }
        let mut roots = Vec::new();
        vm.source_code_roots(&mut roots);
        assert!(roots.len() <= 256);
        assert!(vm.functions.len() <= 1280);
        assert!(vm.heap_stats().collections > 0);
    }
}

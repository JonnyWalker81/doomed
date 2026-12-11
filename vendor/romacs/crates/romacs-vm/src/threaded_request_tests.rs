//! A call from Rust into Lisp (`Vm::reader_call`, which every request,
//! watcher, `safe_call` and hook run from Rust reaches) against the same call
//! from Lisp: what it costs, and that a call through a symbol always runs the
//! symbol's current definition. Costs are this thread's instructions; a
//! machine without the counter fails, never passes unmeasured.
use super::*;

const N: u32 = 20_000;

/// This thread's instructions for RUN, which does something N times, per time.
#[expect(clippy::cast_precision_loss, reason = "a count far below 2^52")]
fn per_time(run: impl FnOnce()) -> f64 {
    let before = crate::host::thread_instructions().expect("an instruction counter");
    run();
    let total = crate::host::thread_instructions().expect("an instruction counter") - before;
    total as f64 / f64::from(N)
}

/// Instructions per iteration of `(while (< n N) BODY (setq n (1+ n)))`, BINDINGS
/// bound around it, warmed once.
fn per_iteration(vm: &mut Vm, bindings: &str, body: &str) -> f64 {
    let source = format!("(let ((n 0) {bindings}) (while (< n {N}) {body} (setq n (1+ n))))");
    let function = vm.compile_source(&source).unwrap();
    vm.execute_raw(function).unwrap();
    per_time(|| {
        vm.execute_raw(function).unwrap();
    })
}

fn vm_with(source: &str) -> Vm {
    let mut vm = Vm::new();
    // A direct call of a body this small would be evaluated in place.
    vm.test_stats.disable_inline = true;
    vm.eval_source_raw(source).unwrap();
    vm
}

/// A regression guard on R1 (`command-loop` lane): a call from Rust costs at
/// most 6 direct calls from Lisp of the same function, each entering its
/// frame (inlining is off). It cost 6.4 before R1 (2,885 instructions
/// against 452) and 4.39 after (1,986 against 452), both counted on
/// non-incremental gate builds, where this test runs
/// (`tools/lib/nonincremental_tests.txt`). R1's target was a cut of 38%; it
/// measured 35% (the request floor of an orchestration request, 3,658 to
/// 2,371), and the bar sat just above what it reached, at 4.5.
///
/// The call-cost cuts (eager `&rest`, no backtrace resolution) made both
/// cheaper, the direct call more: 2,072 against 473 (4.38) before, 1,812
/// against 351 (5.16) after. The bar moved to 5.5 with the denominator; a
/// call from Rust cost fewer instructions than before. The backtrace
/// entry's fast path (`trace_call`) did so again: 1,871 against 341 (5.49)
/// before, 1,846 against 320 (5.77) after; the bar moved to 6. A Lisp
/// call that records no activation, its frame being its backtrace entry,
/// did so once more: 1,632 against 223 (7.3), an incremental gate build;
/// the bar moved to 7.5. Later direct-call cuts (32-byte hot instructions,
/// `Frame::listed` skipping callee loads) brought `direct` down to 194
/// while `request` sat at ~1,746 (overhead ~1,552). Bound by the overhead
/// difference rather than a ratio, as the test below does, so faster
/// direct calls do not trip the guard.
///
/// The gate runs it with glibc's defaults. An engine's frames are the
/// mutator's (`MutatorRest::frames`), so an entry takes no buffer from the
/// allocator.
#[test]
#[cfg_attr(debug_assertions, ignore = "counts instructions of an optimized, non-incremental build")]
fn a_call_from_rust_costs_bounded_instructions_over_a_direct_call() {
    let mut vm = vm_with("(defun rq-f0 () nil)");
    let direct = per_iteration(&mut vm, "", "(rq-f0)") - per_iteration(&mut vm, "", "nil");
    let f = vm.intern("rq-f0");
    for _ in 0..10 {
        vm.reader_call(f, &[]).unwrap();
    }
    let request = per_time(|| {
        for _ in 0..N {
            vm.reader_call(f, &[]).unwrap();
        }
    });
    let overhead = request - direct;
    eprintln!("a call from Rust: {request:.0} instructions, +{overhead:.0} over direct ({direct:.0})");
    assert!(overhead <= 1_650.0, "a call from Rust costs {request:.0} instructions, +{overhead:.0} over direct ({direct:.0})");
}

/// A `funcall` of a symbol resolves it once per definition, not per call: it
/// costs what a `funcall` of the function itself does, and the remembered
/// entry's check, its cell read and `world_version` compared, about 40
/// instructions. Bounded by that difference, not a ratio: a ratio of 1.1
/// broke when the call itself got cheaper (460 against 420 before the
/// backtrace entry's fast path, 435 against 395 after).
#[test]
#[cfg_attr(debug_assertions, ignore = "counts instructions of an optimized build")]
fn a_funcall_of_a_symbol_costs_what_one_of_its_function_does() {
    let mut vm = vm_with("(defun rq-f0 () nil)");
    let symbol = per_iteration(&mut vm, "(f 'rq-f0)", "(funcall f)");
    let function = per_iteration(&mut vm, "(f (symbol-function 'rq-f0))", "(funcall f)");
    assert!(symbol <= function + 60.0, "a funcall of a symbol costs {symbol:.0}, of its function {function:.0}");
}

/// One call site, warmed on a closure the symbol's cell holds (three calls:
/// its function cached, the symbol remembered, the remembered entry taken),
/// then reached after each change of the cell, runs what the cell holds then.
/// (`#'f` is the symbol: each closure is taken with `symbol-function`.)
#[test]
fn a_funcall_of_a_symbol_follows_its_function_cell() {
    let mut vm = vm_with(
        "(defun rq-a () 'a) (defun rq-b () 'b) (defun rq-call (f) (funcall f))
         (defun rq-safe () (condition-case err (rq-call 'rq-x) (error (car err))))
         (defun rq-warm () (fset 'rq-x (symbol-function 'rq-a)) (list (rq-safe) (rq-safe) (rq-safe)))
         (defun rq-run ()
           (list (rq-warm)
                 (progn (fset 'rq-x (symbol-function 'rq-b)) (rq-safe)) (rq-warm)
                 (progn (fset 'rq-x 'rq-b) (rq-safe)) (rq-warm)
                 (progn (fset 'rq-x (let ((k 'captured)) (lambda () k))) (rq-safe)) (rq-warm)
                 (progn (fset 'rq-x (lambda (&rest r) (cons 'rest r))) (rq-safe)) (rq-warm)
                 (progn (fset 'rq-x (symbol-function 'point-min)) (rq-safe)) (rq-warm)
                 (progn (fmakunbound 'rq-x) (rq-safe)) (rq-warm)
                 (progn (fset 'rq-x (cons 'macro (symbol-function 'rq-b))) (rq-safe)) (rq-warm)))",
    );
    let function = vm.compile_source("(rq-run)").unwrap();
    let value = vm.execute_raw(function).unwrap();
    assert_eq!(
        vm.display(value).unwrap(),
        "((a a a) b (a a a) b (a a a) captured (a a a) (rest) (a a a) 1 (a a a) void-function (a a a) invalid-function (a a a))"
    );
}

/// The same for a symbol whose cell holds a leaf, which the site remembers
/// (`remember_leaf`): each change of the cell is seen at the next call.
#[test]
fn a_funcall_of_a_symbol_follows_its_leaf_cell() {
    let mut vm = vm_with(
        "(defun rq-a () 'a) (defun rq-call (f) (funcall f))
         (defun rq-safe () (condition-case err (rq-call 'rq-y) (error (car err))))
         (defun rq-warm () (fset 'rq-y (symbol-function 'point-min)) (list (rq-safe) (rq-safe) (rq-safe)))
         (defun rq-run ()
           (list (rq-warm)
                 (progn (fset 'rq-y (symbol-function 'buffer-size)) (rq-safe)) (rq-warm)
                 (progn (fset 'rq-y (symbol-function 'rq-a)) (rq-safe)) (rq-warm)
                 (progn (fset 'rq-y 'rq-a) (rq-safe)) (rq-warm)
                 (progn (fmakunbound 'rq-y) (rq-safe)) (rq-warm)
                 (progn (fset 'rq-y (cons 'macro (symbol-function 'rq-a))) (rq-safe)) (rq-warm)))",
    );
    let function = vm.compile_source("(rq-run)").unwrap();
    let value = vm.execute_raw(function).unwrap();
    assert_eq!(
        vm.display(value).unwrap(),
        "((1 1 1) 0 (1 1 1) a (1 1 1) a (1 1 1) void-function (1 1 1) invalid-function (1 1 1))"
    );
}

/// Inside a call from Rust, and inside a `funcall` of a symbol from Lisp, the
/// backtrace names the called symbol.
#[test]
fn a_call_through_a_symbol_is_named_in_the_backtrace() {
    let mut vm = vm_with(
        "(defun rq-bt () (let (names) (mapbacktrace (lambda (_e fun _a _f) (push fun names))) names))
         (defun rq-call (f) (funcall f))",
    );
    let f = vm.intern("rq-bt");
    for _ in 0..3 {
        let from_rust = vm.reader_call(f, &[]).unwrap();
        let names = vm.display(from_rust).unwrap();
        assert!(names.contains("rq-bt"), "a call from Rust is named in the backtrace: {names}");
    }
    for _ in 0..3 {
        let function = vm.compile_source("(rq-call 'rq-bt)").unwrap();
        let from_lisp = vm.execute_raw(function).unwrap();
        let names = vm.display(from_lisp).unwrap();
        assert!(names.contains("rq-bt") && names.contains("rq-call"), "a funcall of a symbol is named in the backtrace: {names}");
    }
}

/// A call site that called a symbol of a private obarray does not keep it
/// alive: the collector reclaims it once nothing else holds it.
#[test]
fn a_call_site_does_not_keep_a_private_symbol_alive() {
    let mut vm = vm_with("(defun rq-call (f) (funcall f))");
    let function = vm.compile_source(
        "(let ((s (intern \"rq-private\" (obarray-make))))
           (fset s (lambda () 'private))
           (list (rq-call s) (rq-call s) (rq-call s)))",
    )
    .unwrap();
    let value = vm.execute_raw(function).unwrap();
    assert_eq!(vm.display(value).unwrap(), "(private private private)");
    vm.collect(&mut []);
    assert!(vm.own_symbols().is_empty(), "a call site keeps a dead private symbol alive");
}

/// A call from Rust at top level ends its nesting at once and leaves no
/// current program; a top-level run after it takes a spare and keeps it as
/// the current program, as before, where a collection keeps its code.
#[test]
fn a_top_level_run_after_a_call_from_rust_keeps_its_program() {
    let mut vm = vm_with("(defun rq-f0 () nil)");
    let f = vm.intern("rq-f0");
    vm.reader_call(f, &[]).unwrap();
    let function = vm.compile_source("(rq-f0)").unwrap();
    vm.execute_raw(function).unwrap();
    assert!(!vm.mutator_rest.execution.holds_nothing(), "a top-level run left its program among the spares");
}

const DEEP: &str = "(defun rq-deep (n) (if (> n 0) (let ((a (cons n nil))) (+ (car a) (rq-deep (1- n)))) 0))";
/// As DEEP, allocating nothing: no collection lands in a measured loop, whose
/// cost would then hang on how often the harness collects.
const DEEP_PLAIN: &str = "(defun rq-deep (n) (if (> n 0) (let ((a n)) (+ a (rq-deep (1- n)))) 0))";

/// A call from Rust's exit costs the same however deep its callee went: it
/// does not clear what the callee left in its registers, which a Lisp
/// call's return does not either (a self-insert command run by the command
/// loop goes deep). The bar, depth 400 at most depth 100 + 3,500 over Lisp,
/// catches that exit fill: before R2 the difference was 10,934 (6,032
/// against 16,966). After R2 it measures 2,200-2,444, all of it the
/// engine's frames buffer regrowing from 16 records: with a 512-record
/// start it is 26-179, but that start costs every call from Rust about 190
/// (4.79 direct calls). The bar comes back down once frames are stored as
/// offsets and the buffer stays with its program. Counted on
/// non-incremental gate builds (`tools/lib/nonincremental_tests.txt`).
#[test]
#[cfg_attr(debug_assertions, ignore = "counts instructions of an optimized, non-incremental build")]
fn a_deep_call_from_rust_costs_no_more_over_lisp_than_a_shallow_one() {
    let mut vm = vm_with(DEEP_PLAIN);
    vm.set_gc_stress(0);
    vm.set_collection_floor(usize::MAX / 4);
    let deep = vm.intern("rq-deep");
    let mut over_lisp = |depth: i64| {
        let lisp = per_iteration(&mut vm, "", &format!("(rq-deep {depth})"));
        let arg = [Value::integer(depth).unwrap()];
        for _ in 0..10 {
            vm.reader_call(deep, &arg).unwrap();
        }
        let request = per_time(|| {
            for _ in 0..N {
                vm.reader_call(deep, &arg).unwrap();
            }
        });
        request - lisp
    };
    let (shallow, deep) = (over_lisp(100), over_lisp(400));
    eprintln!("over Lisp: depth 100 {shallow:.0}, depth 400 {deep:.0}");
    assert!(deep <= shallow + 3_500.0, "a call from Rust costs {deep:.0} over Lisp at depth 400, {shallow:.0} at depth 100");
}

const KEEP: &str = "(defvar rq-weak (make-hash-table :test 'eq :weakness 'key))
  (defun rq-fill (n) (if (> n 0) (let ((a (cons n nil))) (puthash a t rq-weak) (+ (car a) (rq-fill (1- n)))) 0))
  (defun rq-collect () (garbage-collect) (hash-table-count rq-weak))";

/// The most any idle program's registers may hold of what its last run left.
fn idle_extent(vm: &Vm) -> usize {
    std::iter::once(&vm.mutator_rest.execution).chain(&vm.mutator_rest.spare_programs).map(|p| p.dirty).max().unwrap_or(0)
}

/// What a deep call from Rust left in its registers is not kept alive by
/// the next call on them. The next, shallow call takes the file the deep
/// one wrote, its weak keys still in it (no collection between). A
/// collection inside it keeps at most what sits in its own live frame's
/// slots it has not written (`Registers`' retention bound) and clears the
/// rest of the deep extent, so its exit gives the file back with its own
/// small extent, NIL above; a collection after it keeps nothing.
#[test]
fn a_collection_frees_what_an_earlier_call_from_rust_left() {
    let mut vm = vm_with(KEEP);
    vm.set_gc_moving(true);
    vm.set_gc_verify(true);
    vm.set_gc_stress(0);
    vm.set_collection_floor(usize::MAX / 4);
    let (fill, collect) = (vm.intern("rq-fill"), vm.intern("rq-collect"));
    assert_eq!(vm.reader_call(fill, &[Value::integer(200).unwrap()]).unwrap().as_integer().unwrap(), 20_100);
    let deep = idle_extent(&vm);
    assert!(deep >= 200, "the deep call's file went back with extent {deep}");
    CLEARED.with(|log| log.borrow_mut().clear());
    let during = vm.reader_call(collect, &[]).unwrap().as_integer().unwrap();
    // The collection cleared the deep tail from the running shallow call's
    // file, not from an idle one.
    let cleared: usize = CLEARED.with(|log| log.borrow().iter().sum());
    assert!(cleared + 64 >= deep, "the collection inside the next call cleared {cleared} slots of its running file, the deep extent {deep}");
    let shallow = idle_extent(&vm);
    assert!(shallow < 64, "the collection inside the next call left the deep extent: {shallow} of {deep}");
    let idle = std::iter::once(&vm.mutator_rest.execution).chain(&vm.mutator_rest.spare_programs);
    assert!(idle.into_iter().all(Program::at_rest), "an idle file holds a value above its extent");
    assert!(during <= 4, "a collection in the next call kept {during} of 200 conses the deep call left");
    vm.collect(&mut []);
    let after = vm.eval_source_raw("(hash-table-count rq-weak)").unwrap().as_integer().unwrap();
    assert_eq!(after, 0, "a collection after the next call kept what the deep call left");
}

/// What a call from Rust left in its registers is gone after the next
/// collection, which moves objects: no idle file holds a Value across one.
#[test]
fn a_collection_clears_what_a_call_from_rust_left() {
    let mut vm = vm_with(DEEP);
    vm.set_gc_moving(true);
    vm.set_gc_verify(true);
    let deep = vm.intern("rq-deep");
    let arg = Value::integer(200).unwrap();
    for _ in 0..3 {
        assert_eq!(vm.reader_call(deep, &[arg]).unwrap().as_integer().unwrap(), 20_100);
        vm.collect(&mut []);
        let idle = std::iter::once(&vm.mutator_rest.execution).chain(vm.mutator_rest.spare_programs.iter());
        for program in idle {
            assert_eq!(program.dirty, 0, "an idle program's registers kept what its run left");
            assert!(program.registers.iter().all(|&v| v == Value::NIL), "an idle register file holds a Value after a collection");
        }
    }
}

/// A continuation (`run-hooks`, `run-hook-with-args`, `run-hook-with-args-until-success`)
/// that remembers a generated leaf in `SymbolEntry` honours arity changes,
/// aliases, direct subr values, faults, and redefinition to a closure or void.
#[test]
fn a_hook_member_leaf_follows_arity_and_redefinition() {
    let mut vm = vm_with(
        "(defvar rq-hk nil)
         (defvar rq-seen nil)
         (defalias 'rq-leaf-alias 'always)
         (defun rq-run-hk ()
           (let ((res nil))
             (fset 'rq-m (symbol-function 'always))
             (setq rq-hk '(rq-m))
             ;; Warm leaf at arity 0, then call at arity 1 and 2, then with direct subr and alias.
             (push (run-hook-with-args-until-success 'rq-hk) res)
             (push (run-hook-with-args-until-success 'rq-hk) res)
             (push (run-hook-with-args-until-success 'rq-hk 1) res)
             (push (run-hook-with-args-until-success 'rq-hk 1 2) res)
             (setq rq-hk (list (symbol-function 'always) 'rq-leaf-alias))
             (push (run-hook-with-args-until-success 'rq-hk) res)
             ;; Faulting leaf through a hook still signals with proper error:
             ;; both arity mismatch (`identity` at 0 args) and a site-leaf fault (`car` on 1).
             (setq rq-hk '(identity))
             (push (condition-case e (run-hooks 'rq-hk) (error (car e))) res)
             (setq rq-hk '(car))
             (push (condition-case e (run-hook-with-args 'rq-hk 1) (error (car e))) res)
             ;; Redefine remembered leaf symbol to a closure, then back to ignore, then void.
             (setq rq-hk '(rq-m))
             (fset 'rq-m (lambda () (setq rq-seen (cons 'c rq-seen)) 'from-closure))
             (push (run-hook-with-args-until-success 'rq-hk) res)
             (fset 'rq-m (symbol-function 'ignore))
             (push (run-hook-with-args-until-success 'rq-hk) res)
             (fmakunbound 'rq-m)
             (push (condition-case e (run-hooks 'rq-hk) (error (car e))) res)
             ;; Watched/spread continuation calls (`run-hook-wrapped` with `apply`)
             ;; must not take `leaf_call` (which reads `K_F`, holding `apply`).
             (defvar review-hook '(identity))
             (push (run-hook-wrapped 'review-hook #'apply '(7)) res)
             (setq review-hook (list (symbol-function 'identity)))
             (push (run-hook-wrapped 'review-hook #'apply '(8)) res)
             (setq review-hook '(car))
             (push (condition-case e (run-hook-wrapped 'review-hook #'apply '(1)) (error (car e))) res)
             (list (nreverse res) rq-seen)))",
    );
    let function = vm.compile_source("(rq-run-hk)").unwrap();
    let value = vm.execute_raw(function).unwrap();
    assert_eq!(
        vm.display(value).unwrap(),
        "((t t t t t wrong-number-of-arguments wrong-type-argument from-closure nil void-function 7 8 wrong-type-argument) (c))"
    );
}

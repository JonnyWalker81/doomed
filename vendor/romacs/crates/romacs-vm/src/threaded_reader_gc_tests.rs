use super::*;

#[test]
fn entry_barrier_threaded_buffer_reads_stay_clean() {
    use crate::point_reads as pr;
    let mut vm = Vm::new();
    vm.eval_source_raw("(insert \"aéz\") (goto-char 2)")
        .unwrap();
    vm.check_buffer_entry_store(false, |vm, _| {
        let reads: [(pr::InPlace, Value, i64); 6] = [
            (pr::point, Value::NIL, 2),
            (pr::point_min, Value::NIL, 1),
            (pr::point_max, Value::NIL, 4),
            (pr::buffer_size, Value::NIL, 3),
            (pr::char_after, Value::NIL, i64::from(u32::from('é'))),
            (pr::char_after, Value::integer(3).unwrap(), i64::from(b'z')),
        ];
        for (read, arg, expected) in reads {
            assert_eq!(read(vm, arg), Some(Value::integer(expected).unwrap()));
        }
        assert_eq!(pr::goto_char(vm, Value::NIL), None);
        assert_eq!(vm.point_char().ok(), Some(2));
    });
}

#[test]
fn entry_barrier_threaded_goto_char_in_a_unibyte_buffer_falls_back_clean() {
    let mut vm = Vm::new();
    vm.eval_source_raw("(set-buffer-multibyte nil) (insert \"abc\") (goto-char 2)")
        .unwrap();
    vm.check_buffer_entry_store(false, |vm, index| {
        assert!(matches!(vm.objects[index], data::Object::ByteBuffer(_)));
        assert_eq!(crate::point_reads::goto_char(vm, Value::integer(3).unwrap()), None);
        assert_eq!(vm.point_char().ok(), Some(2));
    });
}

#[test]
fn entry_barrier_threaded_goto_char_dirties_the_buffer() {
    let mut vm = Vm::new();
    vm.eval_source_raw("(insert \"aéz\") (goto-char 2)")
        .unwrap();
    vm.check_buffer_entry_store(true, |vm, _| {
        let destination = Value::integer(3).unwrap();
        assert_eq!(crate::point_reads::goto_char(vm, destination), Some(destination));
        assert_eq!(vm.point_char().ok(), Some(3));
    });
}

#[test]
fn callback_collects_and_forwards_suspended_stack_in_place() {
    let mut vm = Vm::new();
    vm.set_gc_moving(true);
    vm.eval_source_raw("(defun collecting-reader (x) (garbage-collect) (setcar x 42) x)")
        .unwrap();
    for _ in 0..32 {
        vm.list_value(&[Value::NIL]);
    }
    let function = vm.intern("collecting-reader");
    let value = vm.list_value(&[Value::NIL]);
    vm.mutator.external_roots.push(value);
    *vm.mutator.stack.test_vec() = vec![value, function];
    let ptr = vm.mutator.stack.as_ptr();
    let capacity = vm.mutator.stack.test_vec().capacity();
    let before = vm.heap_stats().collections;
    let result = vm.reader_call(function, &[value]).unwrap();
    assert!(
        vm.heap_stats().collections > before,
        "callback collection was inhibited"
    );
    assert_ne!(result, value, "fixture must force forwarding");
    assert_eq!(vm.mutator.external_roots, vec![result]);
    assert_eq!(*vm.mutator.stack, [result, function]);
    assert_eq!(vm.mutator.stack.as_ptr(), ptr);
    assert_eq!(vm.mutator.stack.test_vec().capacity(), capacity);
    assert_eq!(vm.cons_pair(result).unwrap().0.as_integer().unwrap(), 42);
}

#[test]
fn ordinary_read_callback_collects_with_outer_cons_and_closure_arguments() {
    let mut vm = Vm::new();
    let code = vm.compile_source("(let ((chars '(55 32))) (funcall (lambda (x f) (read (lambda (&optional unread) (garbage-collect) (if unread (progn (setq chars (cons unread chars)) nil) (prog1 (car chars) (setq chars (cdr chars)))))) (+ (car x) (funcall f))) (cons 40 nil) (let ((payload (cons 2 nil))) (lambda () (car payload)))))").unwrap();
    let before = vm.heap_stats().collections;
    let value = vm.execute_raw(code).unwrap();
    assert_eq!(value.as_integer().unwrap(), 42);
    assert!(
        vm.heap_stats().collections > before,
        "read callback collection was inhibited"
    );
}

#[test]
fn callback_wrappers_reuse_request_slots_without_retaining_dead_callbacks() {
    let mut vm = Vm::new();
    vm.eval_source_raw("(defun read-constant () 32)").unwrap();
    let callback = vm.intern("read-constant");
    let functions = vm.functions.len();
    for _ in 0..128 {
        assert_eq!(
            vm.reader_call(callback, &[]).unwrap().as_integer().unwrap(),
            32
        );
    }
    assert!(
        vm.functions.len() <= functions + 1,
        "per-character wrapper slots leaked"
    );
    let maker = vm
        .compile_source("(let ((payload (cons 1 2))) (lambda () payload))")
        .unwrap();
    vm.collect(&mut []);
    let conses = vm.conses.live();
    let closures = vm.closures.live();
    for _ in 0..128 {
        let callback = vm.execute_raw(maker).unwrap();
        let result = vm.reader_call(callback, &[]).unwrap();
        assert_eq!(vm.display(result).unwrap(), "(1 . 2)");
    }
    vm.collect(&mut []);
    assert_eq!(vm.conses.live(), conses, "callback captures were retained");
    assert_eq!(vm.closures.live(), closures, "callbacks were retained");
}

#[test]
fn collecting_read_callback_propagates_throw_and_signal() {
    let mut vm = Vm::new();
    for source in [
        "(catch 'reader-tag (read (lambda (&optional unread) (garbage-collect) (throw 'reader-tag (cons 42 nil)))))",
        "(let ((tag (cons 1 nil))) (catch tag (read (lambda (&optional unread) (garbage-collect) (throw tag (cons 42 nil))))))",
        "(condition-case err (read (lambda (&optional unread) (garbage-collect) (signal 'arith-error (cons 42 nil)))) (arith-error (cdr err)))",
    ] {
        let code = vm.compile_source(source).unwrap();
        let before = vm.heap_stats().collections;
        let value = vm.execute_raw(code).unwrap();
        assert_eq!(vm.display(value).unwrap(), "(42)");
        assert!(vm.heap_stats().collections > before);
    }
}

/// A native call into Lisp calls as `funcall' does: optional and rest
/// parameters, a captured closure, primitives, more arguments than the
/// trampolines pass in registers, an arity error and an autoload, with a
/// moving collection at every Lisp entry.
#[test]
fn native_calls_keep_funcall_semantics_under_stress() {
    let dir = std::env::temp_dir().join(format!("romacs-native-call-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("nc-auto.el"), "(defun nc-auto (x) (list 'loaded (* x 2)))\n").unwrap();
    let mut vm = Vm::new();
    vm.set_load_path(std::slice::from_ref(&dir)).unwrap();
    vm.eval_source_raw("(defun nc-opt (a &optional b) (list a b)) (defun nc-rest (a &rest r) (cons a r)) \
                        (setq nc-cap (let ((x (list 40))) (lambda (y) (+ (car x) y)))) (autoload 'nc-auto \"nc-auto\")").unwrap();
    vm.set_gc_stress(1);
    let ints = |ns: std::ops::Range<i64>| ns.map(|n| Value::integer(n).unwrap()).collect::<Vec<_>>();
    let call = |vm: &mut Vm, function: &str, args: Vec<Value>| {
        let function = if function == "nc-cap" { vm.eval_source_raw("nc-cap").unwrap() } else { vm.intern(function) };
        vm.reader_call(function, &args).map(|value| vm.display(value).unwrap())
    };
    assert_eq!(call(&mut vm, "nc-opt", ints(1..2)).unwrap(), "(1 nil)");
    assert_eq!(call(&mut vm, "nc-opt", ints(1..3)).unwrap(), "(1 2)");
    assert!(call(&mut vm, "nc-opt", ints(1..4)).is_err(), "three arguments to a two-parameter function");
    assert_eq!(call(&mut vm, "nc-rest", ints(1..13)).unwrap(), "(1 2 3 4 5 6 7 8 9 10 11 12)");
    assert_eq!(call(&mut vm, "nc-cap", ints(2..3)).unwrap(), "42");
    assert_eq!(call(&mut vm, "+", ints(0..10)).unwrap(), "45");
    assert_eq!(call(&mut vm, "list", vec![]).unwrap(), "nil");
    let strings: Vec<Value> = (0..10).map(|n| vm.make_lisp_string(format!("s{n}").into_bytes(), true)).collect();
    let concat = vm.intern("concat");
    let joined = vm.reader_call(concat, &strings).unwrap();
    assert_eq!(vm.bytes_value(joined).unwrap(), b"s0s1s2s3s4s5s6s7s8s9");
    assert_eq!(call(&mut vm, "nc-auto", ints(21..22)).unwrap(), "(loaded 42)");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn callback_preserves_an_open_builders_collection_hold() {
    let mut vm = Vm::new();
    vm.eval_source_raw("(defun inhibited-reader () (garbage-collect))")
        .unwrap();
    let callback = vm.intern("inhibited-reader");
    // A compiler builder expanding a macro holds collection (`Vm::function').
    vm.mutator.gc_holds += 1;
    let before = vm.heap_stats().collections;
    let result = vm.reader_call(callback, &[]).unwrap();
    assert_eq!(result, Value::NIL, "garbage-collect returns nil while inhibited");
    assert_eq!(vm.heap_stats().collections, before);
    assert_eq!(vm.mutator.gc_holds, 1);
}

/// Big payloads under a collection hold leave their request pending
/// without making every native return poll; once the hold ends, the next
/// native return polls and collects.
#[test]
fn a_held_collection_keeps_its_request_without_polling_at_every_return() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    // GNU's threshold, which the 4 MB string passes (VM2-GC-PACING).
    vm.eval_source("(progn (setq gc-cons-threshold 800000) (defvar held-big nil))").unwrap();
    vm.mutator.gc_holds += 1;
    POLLS.with(|polls| polls.set(0));
    vm.eval_source("(progn (setq held-big (make-string 4000000 ?x)) (dotimes (_ 5000) (make-string 4 ?y)))").unwrap();
    let polls = POLLS.with(|polls| polls.get());
    assert!(vm.poll_requested(), "the request waits for the hold");
    assert!(polls < 50, "{polls} polls over 5000 native returns under a hold");
    vm.mutator.gc_holds -= 1;
    let before = vm.heap_stats().collections;
    vm.eval_source("(dotimes (_ 3) (make-string 4 ?y))").unwrap();
    assert!(vm.heap_stats().collections > before, "collected once the hold ended");
    assert!(!vm.poll_requested());
}

#[test]
fn a_collection_drops_idle_programs_code_and_nested_runs_relower_it() {
    let mut vm = Vm::new();
    vm.eval_source_raw("(defun spare-callee (x) (list x (cons x 'tail)))").unwrap();
    let callee = vm.intern("spare-callee");
    let first = vm.reader_call(callee, &[Value::integer(1).unwrap()]).unwrap();
    assert_eq!(vm.display(first).unwrap(), "(1 (1 . tail))");
    assert!(vm.mutator_rest.spare_programs.iter().any(|p| p.code_len() > 0), "a nested run leaves its program idle");
    vm.collect(&mut []);
    assert!(vm.mutator_rest.spare_programs.iter().all(|p| p.code_len() == 0), "a collection drops idle lowered code");
    let again = vm.reader_call(callee, &[Value::integer(2).unwrap()]).unwrap();
    assert_eq!(vm.display(again).unwrap(), "(2 (2 . tail))");
}

struct PanickingHost;
impl crate::HostInput for PanickingHost {
    fn input_pending(&mut self) -> bool { false }
    fn redisplay(&mut self, _: crate::HostFrame) -> std::result::Result<Vec<crate::WindowEnd>, String> { Ok(vec![]) }
    fn next_event(&mut self, _: Option<std::time::Duration>) -> std::result::Result<crate::HostEvent, String> {
        panic!("host failure while Lisp waits")
    }
}

struct PanickingPoll;
impl crate::HostInput for PanickingPoll {
    fn input_pending(&mut self) -> bool { panic!("host failure while a leaf polls") }
    fn redisplay(&mut self, _: crate::HostFrame) -> std::result::Result<Vec<crate::WindowEnd>, String> { Ok(vec![]) }
    fn next_event(&mut self, _: Option<std::time::Duration>) -> std::result::Result<crate::HostEvent, String> {
        Err("no events".into())
    }
}

/// A panic out of a leaf a site runs leaves no address of that site behind,
/// for the next call into Lisp to read as a live leaf.
#[test]
fn a_panic_out_of_a_site_leaf_forgets_the_site() {
    let mut vm = Vm::new();
    vm.eval_source_raw("(defun spare-poll () (romacs--input-pending-p))").unwrap();
    vm.set_host_input(Some(Box::new(PanickingPoll)));
    let caught = vm.catching(|vm| vm.eval_source_raw("(spare-poll)"));
    assert!(caught.is_err(), "the host panic propagates");
    assert_eq!(vm.mutator_rest.site_leaf, (0, 0));
    vm.set_host_input(None);
    let poll = vm.intern("spare-poll");
    assert_eq!(vm.reader_call(poll, &[]).unwrap(), Value::NIL);
}

/// Jobs do not nest, and a world holds no job claim: a record whose marker
/// is gone is refused at rest until normalizing forgets it.
#[test]
fn a_job_claim_is_one_at_a_time_and_never_in_a_world() {
    let mut vm = Vm::new();
    let refused = vm.eval_source_raw("(condition-case e (progn (romacs--isolate-claim 1) (romacs--isolate-claim 2)) (error (error-message-string e)))").unwrap();
    assert_eq!(vm.display(refused).unwrap(), "\"Job 1 already runs here\"");
    assert!(vm.mutator.signal_handlers.is_empty(), "the request's end took the marker");
    assert_eq!(vm.isolate_claim(), None, "and with it the claim");
    vm.world_normalize();
    assert_eq!(vm.world_quiescent(), Ok(()), "normalizing forgot the stale record");
    vm.isolate_claim_job(3).unwrap();
    vm.mutator.signal_handlers.clear();
    assert!(vm.world_quiescent().unwrap_err().contains("isolates"), "a stale record is refused");
}

/// A world cannot hold the address of a leaf in flight.
#[test]
fn a_world_refuses_a_site_leaf_in_flight() {
    let mut vm = Vm::new();
    vm.world_normalize();
    assert_eq!(vm.world_quiescent(), Ok(()));
    vm.mutator_rest.site_leaf = (1, 1);
    assert!(vm.world_quiescent().unwrap_err().contains("site_leaf"));
    vm.mutator_rest.site_leaf = (0, 0);
}

/// A panic out of a host wait, with engines suspended by `eval' and the
/// prompt, leaves no suspension state behind once caught: a collection
/// then traces only live engines, and Lisp runs and collects again.
#[test]
fn a_panic_inside_suspended_calls_unwinds_the_suspension_state() {
    let mut vm = Vm::new();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    let probe = vm.eval_source_raw("(condition-case e (read-string \"\") (error (car e)))").unwrap();
    assert_eq!(vm.display(probe).unwrap(), "end-of-file");
    vm.set_host_input(Some(Box::new(PanickingHost)));
    let caught = vm.catching(|vm| vm.eval_source_raw("(let ((keep (list 1 2))) (eval '(read-from-minibuffer \"P: \")) keep)"));
    assert!(caught.is_err(), "the host panic propagates");
    assert!(vm.mutator_rest.suspended.is_empty(), "no suspended engine outlives the panic");
    assert!(vm.mutator.stack.at_rest());
    assert!(vm.mutator.external_roots.is_empty());
    assert_eq!((vm.mutator.running_engines, vm.mutator.gc_holds, vm.mutator.rooted_write), (0, 0, false));
    assert!(vm.mutator.signal_handlers.is_empty());
    assert!(!vm.has_host_input() && vm.ui_key.is_none(), "the panicked wait held the last host: the UI goes with it");
    vm.set_host_input(None);
    vm.collect(&mut []);
    vm.set_gc_stress(1);
    let before = vm.heap_stats().collections;
    let value = vm.eval_source_raw("(let ((x (list (quote after) (copy-sequence \"aa\")))) (garbage-collect) x)").unwrap();
    assert_eq!(vm.display(value).unwrap(), "(after \"aa\")");
    assert!(vm.heap_stats().collections > before);
}

/// The same with a cleanup running and with a run of finalizers in progress
/// as the host panics: the hold on aftermath (`Vm::unwinding`, `Vm::aftermath_runs`) comes
/// back to zero once caught, and a collection's aftermath runs again, at the
/// next request's end.
#[test]
fn a_panic_inside_a_cleanup_or_a_run_leaves_aftermath_idle() {
    let reading = "(lambda () (read-from-minibuffer \"P: \"))";
    let cases = [
        ("a cleanup", String::new(), format!("(unwind-protect nil (eval '(funcall {reading})))")),
        ("a run", format!("(progn (setq pr-kept (make-finalizer {reading})) nil)"), "(progn (setq pr-kept nil) (garbage-collect))".into()),
    ];
    for (name, setup, form) in cases {
        let mut vm = Vm::new();
        vm.install_lisp_prelude_raw().unwrap();
        vm.set_frame_geometry(800, 600, 20, 10).unwrap();
        vm.eval_source_raw("(progn (defvar pr-kept nil) (defvar pr-ran nil) (defvar pr-hooked 0) t)").unwrap();
        if !setup.is_empty() { vm.eval_source_raw(&setup).unwrap(); }
        vm.set_host_input(Some(Box::new(PanickingHost)));
        let caught = vm.catching(|vm| vm.eval_source_raw(&form));
        assert!(caught.is_err(), "{name}: the host panic propagates");
        assert!(!vm.aftermath_held(), "{name}: idle again");
        assert_eq!((vm.mutator.running_engines, vm.mutator.gc_holds), (0, 0), "{name}");
        vm.set_host_input(None);
        assert_finalizers_run(&mut vm, name);
    }
}

/// After a caught panic the gate is open and what it relies on is back: no
/// binding made since the mark outlives the panic (`romacs--post-gc-owned',
/// which a run binds to own the hook, and `inhibit-quit'), a finalizer a
/// collection with no engine dooms runs at the next request's end, and that
/// collection's `post-gc-hook' runs exactly once.
fn assert_finalizers_run(vm: &mut Vm, name: &str) {
    let shown = |vm: &mut Vm, source: &str| { let value = vm.eval_source_raw(source).unwrap(); vm.display(value).unwrap() };
    assert_eq!(shown(vm, "(list inhibit-quit romacs--post-gc-owned)"), "(nil nil)", "{name}: no binding outlives the panic");
    vm.eval_source_raw("(progn (setq pr-ran nil pr-hooked 0 pr-kept (make-finalizer (lambda () (setq pr-ran t)))) \
        (setq post-gc-hook (list (lambda () (setq pr-hooked (1+ pr-hooked))))) nil)").unwrap();
    vm.eval_source_raw("(setq pr-kept nil)").unwrap();
    vm.collect(&mut []);
    vm.eval_source_raw("nil").unwrap();
    assert_eq!(shown(vm, "(prog1 (list pr-ran pr-hooked) (setq post-gc-hook nil))"), "(t 1)", "{name}: the gate opens, the hook runs once");
}

/// A panic in a run with no engine below it, a request's end or public
/// `Vm::execute''s, gives back that run's hold and the result's root frame,
/// which no engine's mark covers there: a later finalizer runs.
#[test]
fn a_panic_in_a_run_at_a_request_end_leaves_aftermath_idle() {
    for name in ["a request's end", "an execution's end"] {
        let mut vm = Vm::new();
        vm.install_lisp_prelude_raw().unwrap();
        vm.set_frame_geometry(800, 600, 20, 10).unwrap();
        vm.eval_source_raw("(progn (defvar pr-kept nil) (defvar pr-ran nil) (defvar pr-hooked 0) t)").unwrap();
        vm.eval_source_raw("(progn (setq pr-kept (make-finalizer (lambda () (read-from-minibuffer \"P: \")))) nil)").unwrap();
        vm.eval_source_raw("(setq pr-kept nil)").unwrap();
        let nil = vm.compile_source("nil").unwrap();
        // The embedder's collection dooms it and leaves it pending.
        vm.collect(&mut []);
        let roots = vm.mutator.external_roots.len();
        vm.set_host_input(Some(Box::new(PanickingHost)));
        let caught = vm.catching(|vm| match name {
            "a request's end" => vm.eval_source_raw("nil").map(|_| ()),
            _ => vm.execute(nil).map(|_| ()),
        });
        assert!(caught.is_err(), "{name}: the host panic propagates");
        assert!(!vm.aftermath_held(), "{name}: idle again");
        assert_eq!(vm.mutator.external_roots.len(), roots, "{name}: no root frame left behind");
        assert_eq!((vm.mutator.running_engines, vm.mutator.gc_holds), (0, 0), "{name}");
        vm.set_host_input(None);
        assert_finalizers_run(&mut vm, name);
    }
}

/// A watcher is untrapped only while it runs: one that panics leaves its
/// variable watched once the panic is caught, and the watcher fires again.
#[test]
fn a_panicking_watcher_leaves_its_variable_watched() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude_raw().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.eval_source_raw("(progn (defvar pw-var 0) (defvar pw-calls 0) (defvar pw-panic t) \
        (add-variable-watcher 'pw-var (lambda (&rest _) (setq pw-calls (1+ pw-calls)) \
                                        (when pw-panic (read-from-minibuffer \"P: \")))) t)").unwrap();
    vm.set_host_input(Some(Box::new(PanickingHost)));
    let caught = vm.catching(|vm| vm.eval_source_raw("(setq pw-var 1)"));
    assert!(caught.is_err(), "the watcher's host panic propagates");
    vm.set_host_input(None);
    vm.eval_source_raw("(setq pw-panic nil pw-var 2)").unwrap();
    let calls = vm.eval_source_raw("pw-calls").unwrap();
    assert_eq!(vm.display(calls).unwrap(), "2", "the watcher fires again");
}

/// The hold on aftermath is exact across engines: escapes through nested
/// engines' cleanups, caught or ending the request, leave it at zero.
#[test]
fn escapes_through_nested_engines_leave_no_unwinding() {
    let mut vm = Vm::new();
    for source in [
        "(catch 'x (eval '(unwind-protect (eval '(throw 'x 1)) (setq ne-a 1))))",
        "(condition-case nil (eval '(unwind-protect (signal 'error nil) (eval '(unwind-protect (throw 'ne-none 2) nil)))) (error 'caught))",
        "(eval '(unwind-protect (error \"out\") (eval '(unwind-protect nil (error \"cleanup\")))))",
        "(catch 'z (unwind-protect nil (catch 'w (unwind-protect (throw 'w 1) (eval '(throw 'z 2))))))",
        "(progn (defvar ne-i 0) (while (< ne-i 100) (condition-case nil (eval '(unwind-protect (signal 'error nil) (setq ne-i (1+ ne-i)))) (error nil))) ne-i)",
    ] {
        let _ = vm.eval_source_raw(source);
        assert!(!vm.aftermath_held(), "{source}");
    }
}

/// A hook at a safepoint can compile and call a function wider than any
/// before: its nested run gets a file of its own, sized for it, and the frame
/// that polled comes back to its own Values.
#[test]
fn a_hook_at_a_safepoint_can_run_a_function_wider_than_any_before() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_collection_floor(1);
    let wide: String = (0..600).map(|i| format!("(v{i} {i})")).collect::<Vec<_>>().join(" ");
    let sum: String = (0..600).map(|i| format!("v{i}")).collect::<Vec<_>>().join(" ");
    let source = format!("(progn
      (defvar fw-sum nil)
      (fset 'fw-hook (lambda () (unless fw-sum (setq fw-sum (funcall (eval '(lambda () (let* ({wide}) (+ {sum}))) t))))))
      (setq post-gc-hook '(fw-hook))
      (let ((kept (list 1 2 3)) (i 0))
        (while (and (< i 10000000) (not fw-sum)) (cons i nil) (setq i (1+ i)))
        (setq post-gc-hook nil)
        (list fw-sum (car kept) (car (cdr kept)) (car (cdr (cdr kept))) (> i 0))))");
    let value = vm.eval_source(&source).unwrap().display().unwrap();
    assert_eq!(value, "(179700 1 2 3 t)");
}

/// A reader function that collects, moving everything, at each character: the
/// engine that called `read` is suspended for each call, and the records of
/// its state grow and shrink under the reader.
#[test]
fn a_reader_function_collects_under_a_suspended_engine() {
    let mut vm = Vm::new();
    vm.set_gc_stress(0);
    vm.set_gc_moving(true);
    let source = "(let ((chars (append \"(a \\\"b\\\" (c))\" nil)) (kept (list 1 2)) pushed)
                    (list (read (lambda (&optional c)
                                  (garbage-collect)
                                  (if c (setq pushed c)
                                    (if pushed (prog1 pushed (setq pushed nil))
                                      (prog1 (car chars) (setq chars (cdr chars)))))))
                          kept))";
    assert_eq!(vm.eval_source(source).unwrap().display().unwrap(), "((a \"b\" (c)) (1 2))");
    assert!(vm.mutator_rest.suspended.is_empty(), "every engine took its state back");
}

/// A backtrace read while engines are suspended finds each frame's arguments
/// in that engine's register file, as a collection left them.
#[test]
fn a_backtrace_reads_suspended_engines_through_a_moving_collection() {
    let mut vm = Vm::new();
    vm.set_gc_stress(0);
    vm.set_gc_moving(true);
    vm.eval_source_raw("(defun bt-args-of (name)
                          (let (found)
                            (mapbacktrace (lambda (_evald function args _flags)
                                            (when (eq function name) (setq found args))))
                            found))").unwrap();
    vm.eval_source_raw("(defun bt-outer (arg) (eval '(progn (garbage-collect) (bt-args-of 'bt-outer)) t))").unwrap();
    let out = vm.eval_source("(bt-outer (concat \"ke\" \"pt\"))").unwrap().display().unwrap();
    assert_eq!(out, "(\"kept\")");
}

#[test]
fn a_parked_continuation_resumes_where_it_was() {
    // `apply` of `funcall` runs its lambda in a continuation (`K_CODE`); the
    // `eval` inside suspends the engine with that frame saved, after a moving
    // collection, and the string the frames hold is read after it resumes.
    let mut vm = Vm::new();
    vm.set_gc_moving(true);
    vm.eval_source_raw("(defun pc-rec (d s)
                          (if (= d 0)
                              (apply #'funcall (list (lambda () (garbage-collect) (cons s (eval '(+ 1 2) t)))))
                            (cons d (pc-rec (1- d) s))))").unwrap();
    let out = vm.eval_source("(pc-rec 3 (concat \"ke\" \"pt\"))").unwrap().display().unwrap();
    assert_eq!(out, "(3 2 1 \"kept\" . 3)");
    assert!(vm.mutator_rest.suspended.is_empty());
}
/// What a suspended engine runs is readable while it waits: which engine and
/// function holds which registers, in the files the engines own.
#[test]
fn suspended_activations_name_each_engine_and_its_registers() {
    let mut vm = Vm::new();
    vm.set_gc_stress(0);
    assert_eq!(vm.eval_source("(romacs--suspended-activations)").unwrap().display().unwrap(), "nil");
    vm.eval_source_raw("(defun sa-inner () (romacs--suspended-activations))").unwrap();
    // Macro expansions nest engines; `eval' runs in its caller's.
    vm.eval_source_raw("(defmacro sa-middle () (list 'quote (sa-inner)))").unwrap();
    vm.eval_source_raw("(defmacro sa-outer-m () (macroexpand '(sa-middle)))").unwrap();
    vm.eval_source_raw("(defun sa-outer () (car (cdr (macroexpand '(sa-outer-m)))))").unwrap();
    // Two engines wait, each in its own file, oldest first; each row is the
    // activation it was running, a called function's, above its file's start.
    // FILE: the first engine's is 0, each later one's above the one before.
    let out = vm.eval_source("(let ((rows (sa-outer)) (shape nil) (file nil))
                                (while rows
                                  (let ((row (car rows)))
                                    (setq shape (cons (list (car row) (car (cdr row)) (integerp (nth 2 row))
                                                            (if file (> (nth 3 row) file) (nth 3 row))
                                                            (> (nth 4 row) 0))
                                                      shape))
                                    (setq file (nth 3 row)))
                                  (setq rows (cdr rows)))
                                shape)")
        .unwrap().display().unwrap();
    assert_eq!(out, "((1 running t t t) (0 running t 0 t))");
    assert!(vm.mutator_rest.suspended.is_empty());
}

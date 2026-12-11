//! Count only allocations on this test thread, after lowering and storage warmup.
use romacs_vm::Vm;
#[path = "support/counting_alloc.rs"]
mod counting_alloc;
use counting_alloc::{Counting, measure};
#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The counter sees what this thread allocates, so a bound below holds of
/// counts. Other tests may run beside this one, so the process-wide
/// figures are held only to grow (`anchors_alloc` holds them exactly).
#[test]
fn the_counter_counts_this_threads_allocations() {
    let (kept, thread, process, _) = measure(|| std::hint::black_box(vec![7u8; 4096]));
    assert!(thread >= 1 && process >= thread, "{thread} on this thread, {process} in all");
    drop(kept);
}

fn count(vm: &mut Vm, source: &str) -> usize {
    let f = vm.compile_source(source).unwrap();
    vm.execute(f).unwrap();
    let (result, allocs, _, _) = measure(|| std::hint::black_box(vm.execute(f)));
    assert_eq!(result.unwrap().as_integer().unwrap(), 1000);
    allocs
}
#[test]
fn successful_accesses_do_not_allocate_errors() {
    let mut vm = Vm::new();
    vm.set_collection_floor(usize::MAX / 4);
    vm.eval_source("(defvar CELL (cons 1 2)) (defvar VEC (vector 1 2))")
        .unwrap();
    for body in ["(car CELL)", "(aref VEC 0)"] {
        let source = format!("(let ((i 0)) (while (< i 1000) {body} (setq i (1+ i))) i)");
        let allocations = count(&mut vm, &source);
        // The execution frame allocation is retained; accesses need none.
        assert!(
            allocations <= 2,
            "{body}: {allocations} allocations for 1000 successful accesses"
        );
    }
}
#[test]
fn hash_hits_do_not_allocate_per_call() {
    let mut vm = Vm::new();
    vm.set_collection_floor(usize::MAX / 4);
    vm.eval_source("(defvar H (make-hash-table)) (puthash 1 2 H)")
        .unwrap();
    for body in ["(gethash 1 H)", "(puthash 1 i H)"] {
        let source = format!(
            "(let ((i 0) result) (while (< i 1000) (setq result {body}) (setq i (1+ i))) (if result i 0))"
        );
        let allocations = count(&mut vm, &source);
        assert!(allocations <= 2, "{body}: {allocations} allocations for 1000 calls");
    }
}

/// `string=' and `string-lessp' read their arguments in place: a string
/// or a symbol's name is compared where it lies, never copied first.
#[test]
fn string_comparisons_copy_neither_argument() {
    let mut vm = Vm::new();
    vm.set_collection_floor(usize::MAX / 4);
    vm.eval_source("(defvar A (copy-sequence \"sym-name-1\")) (defvar B (copy-sequence \"sym-name-1\")) (defvar M (copy-sequence \"h\u{e9}llo\")) (defvar S 'sym-name-1)")
        .unwrap();
    for body in ["(string= A B)", "(string= A \"zzq\")", "(string= M M)", "(string= S A)", "(string-lessp A B)", "(string-lessp S M)"] {
        let source = format!("(let ((i 0)) (while (< i 1000) {body} (setq i (1+ i))) i)");
        let allocations = count(&mut vm, &source);
        assert!(allocations <= 2, "{body}: {allocations} allocations for 1000 comparisons");
    }
}
#[test]
fn closures_use_one_environment_allocation_not_one_per_capture() {
    let mut vm = Vm::new();
    vm.set_collection_floor(usize::MAX / 4);
    vm.eval_source("(defvar G nil)").unwrap();
    let allocations = count(
        &mut vm,
        "(let ((i 0) (a 1) (b 2) (c 3)) (while (< i 1000) (setq G (lambda () (+ i a b c))) (setq i (1+ i))) i)",
    );
    // One contiguous capture allocation per closure, plus bounded arena/frame
    // growth. No intermediate capture Vec followed by a second heap object.
    assert!(
        allocations <= 1005,
        "{allocations} allocations for 1000 closures"
    );
}

#[test]
fn numeric_type_tests_do_not_allocate_errors() {
    let mut vm = Vm::new();
    vm.set_collection_floor(usize::MAX / 4);
    let allocations = count(
        &mut vm,
        "(let ((i 0)) (while (< i 1000) (+ i i i) (setq i (1+ i))) i)",
    );
    // Cached fixnum addition must neither allocate argument vectors nor format
    // errors while inspecting the argument tags.
    assert!(
        allocations <= 2,
        "{allocations} allocations for 1000 n-ary additions"
    );
}

/// A property write costs the runs it touches: it copies no run of its
/// range into a list and compares no key by name.  Buffer properties live
/// on persistent COW `romacs_store::Runs<PropSet<StoreVal>>`, so 1000
/// writes allocate a bounded number of run nodes and property sets
/// (measured: small=2822, large=2821, many-keys=2821 after single-alloc
/// `PropSet::put`) — and the count stays flat whether the text has a
/// thousand runs or 64 thousand, five other properties or 640.  Each round
/// of writes changes what the last one left: a run's value, nothing, a
/// second property, and a part of a run.
#[test]
fn property_writes_allocate_for_the_runs_they_touch_not_for_the_text() {
    let mut vm = Vm::new();
    vm.set_collection_floor(usize::MAX / 4);
    vm.eval_source("(defvar ROUND 0)").unwrap();
    let mut counts = Vec::new();
    for (name, runs, others) in [("small", 1_000, 5), ("large", 64_000, 5), ("many-keys", 64_000, 640)] {
        vm.eval_source(&format!(
            "(with-current-buffer (get-buffer-create {name:?}) (setq buffer-undo-list t) (insert (make-string {} ?x)) \
               (dotimes (i {runs}) \
                 (put-text-property (+ 1 (* i 10)) (+ 6 (* i 10)) 'face (if (= 0 (% i 2)) 'bold 'italic)) \
                 (when (= 0 (% i 50)) \
                   (put-text-property (+ 3 (* i 10)) (+ 9 (* i 10)) (intern (format \"other-%d\" (% i {others}))) i))) \
               nil)",
            runs * 10
        ))
        .unwrap();
        let source = format!(
            "(with-current-buffer {name:?} \
               (let ((inhibit-modification-hooks t) (i 0) (even (= 0 (% ROUND 2)))) \
                 (while (< i 1000) \
                   (let ((p (+ 1 (* 10 (% (* i 7919) {runs})))) (k (% i 4))) \
                     (cond ((= k 0) (put-text-property p (+ p 5) 'face (if even 'underline 'shadow))) \
                           ((= k 1) (put-text-property p (+ p 5) 'face (get-text-property p 'face))) \
                           ((= k 2) (put-text-property p (+ p 7) 'written ROUND)) \
                           (t (put-text-property (+ p 1) (+ p 3) 'face (if even 'bold 'italic))))) \
                   (setq i (1+ i))) \
                 (setq ROUND (1+ ROUND)) \
                 i))"
        );
        counts.push((name, count(&mut vm, &source)));
    }
    let small = counts[0].1;
    for (name, allocations) in &counts {
        assert!(*allocations <= 2_950, "{name}: {allocations} allocations for 1000 property writes: {counts:?}");
        assert!(*allocations <= small + 50, "{name}: {allocations} grew past small ({small}): {counts:?}");
    }
}

/// The allocations of a thousand evaluations of BODY, which the loop's
/// last value must show to be EXPECTED.
fn count_calls(vm: &mut Vm, body: &str, expected: &str) -> usize {
    let source = format!("(let ((i 0) (r nil)) (while (< i 1000) (setq r {body}) (setq i (1+ i))) r)");
    let f = vm.compile_source(&source).unwrap();
    vm.execute(f).unwrap();
    let (result, allocs, _, _) = measure(|| std::hint::black_box(vm.execute(f)).and_then(romacs_vm::Local::display));
    assert_eq!(result.as_deref(), Ok(expected), "{body}");
    allocs
}

/// A search or a syntax scan that calls no Lisp allocates nothing, as
/// GNU's works in its C frame and one global set of registers: in a
/// multibyte buffer with its own syntax table, `syntax-table` properties
/// honoured and propertized to the end.
#[test]
fn searches_and_scans_allocate_nothing_per_call() {
    let mut vm = Vm::new();
    vm.set_collection_floor(usize::MAX / 4);
    vm.eval_source(
        r#"(progn
             (set-buffer (get-buffer-create "entry"))
             (let ((i 0)) (while (< i 50) (insert "  (defun exämple (arg)) ;; comment here\n") (setq i (1+ i))))
             (let ((table (make-char-table 'syntax-table)))
               (set-char-table-parent table (standard-syntax-table))
               (modify-syntax-entry ?\; "<" table) (modify-syntax-entry ?\n ">" table)
               (set-syntax-table table))
             (make-local-variable 'parse-sexp-ignore-comments) (setq parse-sexp-ignore-comments t)
             (make-local-variable 'parse-sexp-lookup-properties) (setq parse-sexp-lookup-properties t)
             (put-text-property 3 4 'syntax-table '(4 . 41))
             (setq syntax-propertize--done most-positive-fixnum)
             (goto-char 10))"#,
    )
    .unwrap();
    for (body, expected) in [
        (r#"(progn (goto-char 3) (looking-at "(def\\(un\\)"))"#, "t"),
        (r#"(progn (goto-char 10) (re-search-forward "ex\\(ä\\)mple" nil t))"#, "17"),
        (r#"(progn (goto-char 30) (re-search-backward "ex\\(ä\\)mple" 5 t))"#, "10"),
        (r#"(progn (goto-char 10) (search-forward "mple" nil t))"#, "17"),
        (r#"(string-match "b+\\(ä\\)" "aäbbäcc")"#, "2"),
        (r#"(progn (goto-char 24) (skip-syntax-forward "^w") (point))"#, "28"),
        (r#"(progn (goto-char 24) (skip-syntax-backward "w_") (point))"#, "24"),
        ("(progn (goto-char 24) (forward-comment 1) (point))", "41"),
        // Past no character beyond ASCII: a table allocates to give those.
        ("(scan-sexps 18 1)", "23"),
        ("(scan-lists 18 1 0)", "23"),
        ("(progn (goto-char 12) (backward-prefix-chars) (point))", "12"),
    ] {
        let allocations = count_calls(&mut vm, body, expected);
        // The execution frame may be allocated once; a call allocates nothing.
        assert!(allocations <= 8, "{body}: {allocations} allocations for 1000 calls");
    }
}

/// The first character cannot be printed. A longer unread suffix must not
/// allocate a larger decoded copy before the writer reports that error.
#[test]
fn printing_an_unrepresentable_character_does_not_copy_its_suffix() {
    let mut vm = Vm::new();
    vm.set_collection_floor(usize::MAX / 4);
    let print = vm.compile_source("(prin1-to-string print-input)").unwrap();
    let mut counts = Vec::new();
    for size in [16, 1 << 20] {
        vm.eval_source(&format!("(setq print-input (concat (string #x110000) (make-string {size} ?a)))")).unwrap();
        for _ in 0..2 {
            assert!(vm.execute(print).is_err());
        }
        let (error, allocations, _, _) = measure(|| vm.execute(print));
        assert!(error.err().unwrap().contains("printer extended character"));
        counts.push(allocations);
    }
    assert_eq!(counts[1], counts[0], "printing copied the unread suffix: {counts:?}");
}

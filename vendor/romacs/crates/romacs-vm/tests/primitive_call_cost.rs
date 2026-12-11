//! What a call from compiled Lisp into a primitive costs, by the evaluating
//! thread's instruction count (`romacs-instructions`): a loop making the
//! call, less the same loop without it, at two lengths. A machine without
//! the counter fails these tests: they never pass unmeasured.
//!
//! Each test runs alone (`alone`), in an executable of its own
//! (`all/standalone.txt`): a syntax table's flat view keys on the
//! char-table writes of the whole process, so another test's write renews
//! it in the middle of a measurement.
use romacs_vm::Vm;

#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;

/// Held for a whole test, so no other test of this file writes a char table
/// while it measures.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ALONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn eval(vm: &mut Vm, source: &str) -> String {
    vm.eval_source(source).and_then(romacs_vm::Local::display).unwrap_or_else(|e| panic!("{source}: {e}"))
}

/// Instructions one evaluation of BODY costs over one of `i`, in a loop
/// binding `i` (the counter) and `s` (the last value).
fn per_call(vm: &mut Vm, body: &str) -> f64 {
    per_call_in(vm, "progn", body)
}

/// `per_call` with the loop inside the form WRAP opens, as
/// `with-temp-buffer (insert ...)`.
fn per_call_in(vm: &mut Vm, wrap: &str, body: &str) -> f64 {
    let mut run = |body: &str, n: usize| -> f64 {
        let form = format!(
            "({wrap} (let ((f (lambda (n) (let ((i 0) (s 0)) (while (< i n) (setq s {body}) (setq i (1+ i))) s)))) \
               (funcall f 10) (let ((a (romacs-instructions))) (funcall f {n}) (and a (- (romacs-instructions) a)))))"
        );
        let text = eval(vm, &form);
        text.parse().unwrap_or_else(|_| panic!("no instruction counter (romacs-instructions gave {text})"))
    };
    let with = (run(body, 3000) - run(body, 1000)) / 2000.0;
    let without = (run("i", 3000) - run("i", 1000)) / 2000.0;
    with - without
}

/// An ordinary symbol's value requires one redirect and one cell read.
#[test]
fn symbol_value_reads_a_plain_cell_in_place() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    eval(&mut vm, "(defvar call-cost-value 17)");
    let cost = per_call(&mut vm, "(symbol-value 'call-cost-value)");
    assert!(cost < 110.0, "symbol-value costs {cost:.0} instructions a call");
}

/// The bitwise primitives fold fixnums in machine words, as GNU's
/// `arith_driver` does; a bignum per operand cost several hundred
/// instructions a call.
#[test]
fn bitwise_on_fixnums_stays_in_machine_words() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    for body in ["(logand i 1023)", "(logior i 1 2)", "(logxor i 5)", "(lognot i)", "(ash i 2)", "(ash i -1)", "(logcount i)"] {
        let cost = per_call(&mut vm, body);
        // 290-350 with the fold; 770-990 through bignums.
        assert!(cost < 450.0, "{body} costs {cost:.0} instructions a call");
    }
    assert_eq!(
        eval(&mut vm, "(list (logand 12 10) (logand) (logior 12 3) (logxor 12 10) (lognot 5) (ash 5 2) (ash -5 -1) (ash 1 70) (logcount -1) (logand most-negative-fixnum -1))"),
        "(8 -1 15 6 -6 20 -3 1180591620717411303424 0 -2305843009213693952)"
    );
    // The edges of the fold: the first bignum, a shift past the word, the
    // widest left shift of a fixnum, a marker, and the complement's end.
    assert_eq!(
        eval(&mut vm, "(list (ash 1 61) (ash -1 -64) (ash most-negative-fixnum 1) (with-temp-buffer (logand (point-marker))) (lognot most-negative-fixnum))"),
        "(2305843009213693952 -1 -4611686018427387904 1 2305843009213693951)"
    );
}

/// `float-time` rounds its exact ratio in machine words; building the ratio
/// as bignums cost more than the rest of the call.
#[test]
fn float_time_rounds_in_machine_words() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let cost = per_call(&mut vm, "(float-time)");
    eprintln!("(float-time): {cost:.0} instructions, (current-time): {:.0}", per_call(&mut vm, "(current-time)"));
    // Pinned GNU's compiled call: 1,332.
    assert!(cost < 1_300.0, "(float-time) costs {cost:.0} instructions a call");
    // Pinned GNU's answers to the same forms: every argument form, the ties,
    // a quotient past 128 bits, and the refusals.
    for (form, answer) in [
        ("(float-time 1764422400)", "1764422400.0"), ("(float-time 1764422400.5)", "1764422400.5"), ("(float-time '(1 2))", "65538.0"),
        ("(float-time '(1 2 . 3))", "65538.000003"), ("(float-time '(1 2 3))", "65538.000003"),
        ("(float-time '(27012 34567 123456 789000))", "1770292999.1234567"), ("(float-time '(-1 65535 999999 999999))", "-1e-12"),
        ("(float-time '(1764422400123456789 . 1000000000))", "1764422400.1234567"), ("(float-time '(-1764422400123456789 . 1000000000))", "-1764422400.1234567"),
        ("(float-time '(1 . 3))", "0.3333333333333333"), ("(float-time '(2 . 3))", "0.6666666666666666"),
        ("(float-time '(1 . 10000000000))", "1e-10"), ("(float-time '(1000000004025 . 1000000000000))", "1.000000004025"),
        ("(float-time (expt 2 70))", "1.1805916207174113e+21"), ("(float-time (- (expt 2 70)))", "-1.1805916207174113e+21"),
        ("(float-time (cons (expt 2 70) 3))", "3.935305402391371e+20"), ("(float-time (cons 1 (expt 2 100)))", "7.888609052210118e-31"),
        ("(float-time (list (expt 2 60) 5 6 7))", "7.555786372591432e+22"),
        ("(float-time (cons (1+ (expt 2 53)) 1))", "9007199254740992.0"), ("(float-time (cons (+ 3 (expt 2 53)) 1))", "9007199254740996.0"),
        ("(float-time (cons 9007199254740993 9007199254740992))", "1.0"), ("(float-time (cons (1- (expt 2 63)) 1000000000))", "9223372036.854776"),
        ("(float-time '(0 . 5))", "0.0"),
    ] {
        assert_eq!(eval(&mut vm, form), answer, "{form}");
    }
    for form in ["(float-time t)", "(float-time '(5 . 0))", "(float-time '(5 . -1))", "(float-time '(5 . 1.5))", "(float-time '(a b))", "(float-time \"x\")",
                 "(float-time '(1 2 x))", "(float-time '(1 2 3 x))", "(float-time '(1.5 2))"] {
        assert_eq!(eval(&mut vm, &format!("(condition-case e {form} (error (list 'sig e)))")), "(sig (error \"Invalid time specification\"))", "{form}");
    }
    assert_eq!(eval(&mut vm, "(let ((a (float-time (current-time))) (n (float-time nil)) (m (float-time)) (b (float-time (current-time)))) (<= a n m b))"), "t");
}

/// A search whose pattern is already compiled finds it by the pattern
/// string's own bytes, builds no case translation, and reads its variables
/// by slot. Each of those was paid on every call.
#[test]
fn a_cached_pattern_costs_no_copy_and_no_translation_table() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let buffer = "with-temp-buffer (dotimes (_ 200) (insert \"  (defun example (arg) ;; comment here\\n\")) (goto-char 400)";
    // 3,124 and 4,063 with variables read where they were found and
    // positions kept in bytes; 4,056 and 4,545 with the syntax memo; 4,525
    // and 5,004 before it; 5,299 and 6,066 before either.
    for (body, bound) in [("(looking-at \"[ \\t]*(def\")", 3500.0), ("(string-match \"b+\" \"aabbcc\")", 4400.0)] {
        let cost = per_call_in(&mut vm, buffer, body);
        assert!(cost < bound, "{body} costs {cost:.0} instructions a call");
    }
    assert_eq!(
        eval(&mut vm, "(with-temp-buffer (insert \"  (Defun x)\") (goto-char 1) (list (looking-at \"[ \\t]*(def\") (let ((case-fold-search nil)) (looking-at \"[ \\t]*(def\")) (string-match \"B+\" \"aabbcc\") (let ((case-fold-search nil)) (string-match \"B+\" \"aabbcc\")) (condition-case e (string-match 1 \"a\") (error e)) (search-forward \"(D\" nil t)))"),
        "(t nil 2 nil (wrong-type-argument stringp 1) 5)"
    );
}

/// What a search learns of its syntax table lasts between searches: that
/// the table is one whose parents do not loop, and its entries for ASCII.
/// Every way the table can change must still be seen by the next search:
/// `modify-syntax-entry`, a plain `aset`, a change to the entry cons
/// itself, a parent's entry, another parent, a collection, and another
/// table for the buffer.
#[test]
fn the_syntax_memo_follows_every_change_to_a_table() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let buffer = "with-temp-buffer (dotimes (_ 200) (insert \"  (defun example (arg) ;; comment here\\n\")) (goto-char 5)";
    // 2,179 walking bytes from point; 2,898 with the memo; 3,720 before.
    let cost = per_call_in(&mut vm, buffer, "(progn (goto-char 5) (skip-syntax-forward \"^w\"))");
    assert!(cost < 2500.0, "skip-syntax-forward costs {cost:.0} instructions a call");
    // Pinned GNU's answers to the same form.
    assert_eq!(
        eval(&mut vm, "(with-temp-buffer (insert \"a-b c\") (let* ((r nil) (note (lambda () (setq r (cons (list (progn (goto-char 1) (skip-syntax-forward \"w\") (point)) (progn (goto-char 1) (and (looking-at \"\\\\sw+\") (match-end 0)))) r)))) (table (lambda (parent) (let ((tb (make-char-table 'syntax-table nil))) (set-char-table-parent tb parent) tb))) (parent (funcall table (standard-syntax-table))) (child (funcall table parent)) (other (funcall table (standard-syntax-table))) (old (syntax-table))) (set-syntax-table child) (funcall note) (modify-syntax-entry ?- \"w\" child) (funcall note) (aset child ?- (cons 2 nil)) (funcall note) (setcar (aref child ?-) 1) (funcall note) (aset child ?- nil) (modify-syntax-entry ?- \"w\" parent) (funcall note) (set-char-table-parent child other) (funcall note) (garbage-collect) (funcall note) (set-syntax-table parent) (funcall note) (set-syntax-table old) (funcall note) (nreverse r)))"),
        "((2 2) (4 4) (4 4) (2 2) (4 4) (2 2) (2 2) (4 4) (2 2))"
    );
}

/// A syntax scan that calls no Lisp reads its variables where they were
/// found, keeps its registers on the stack and records nothing for a
/// rerun: what each call paid besides the scan.
#[test]
fn a_scan_pays_little_besides_its_text() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let buffer = "with-temp-buffer (dotimes (_ 200) (insert \"  (defun example (arg) ;; comment here\\n\")) (goto-char 5)";
    // 3,914 and 4,034 here; in the full binary 11,487 and 11,730 a call
    // before, 4,342 and 4,461 after (pinned GNU 633 and 642).
    // A short list scan, one that ends inside its leaf, pays nothing for
    // the summaries: 3,626 and 4,672 on beta, 3,672 and 4,753 with its
    // entry probe and handover; 3,822 and 4,903 while every call made a
    // view it read no position with.
    for (body, bound) in [("(progn (goto-char 24) (forward-comment 1))", 4600.0), ("(scan-sexps 16 1)", 3750.0),
                          ("(scan-lists 19 1 1)", 4850.0)] {
        let cost = per_call_in(&mut vm, buffer, body);
        assert!(cost < bound, "{body} costs {cost:.0} instructions a call");
    }
}

/// An edit in a text whose syntax index is cut and warm recounts the
/// path to its leaf in place: rebuilding each node's child list on that
/// path cost more than the rest of the edit.
#[test]
fn an_edit_pays_little_for_a_warm_syntax_index() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let buffer = "with-temp-buffer (dotimes (_ 2000) (insert \"  (defun example (arg) (list arg)) ; c\\n\")) \
                  (scan-sexps 1 (point-max)) (scan-lists 3 1 0) (parse-partial-sexp 1 (point-max)) (goto-char 40003)";
    // 42,800 an insertion and a deletion on beta; 23,500 in place.
    let cost = per_call_in(&mut vm, buffer, "(progn (insert \"a\") (delete-char -1))");
    assert!(cost < 30_000.0, "an insertion and a deletion cost {cost:.0} instructions");
}


/// A search reads the variable itself, not whatever its name is interned
/// as now: uninterning `case-fold-search` and setting a new symbol of
/// that name leaves searches folding case, as in GNU, where the search
/// reads a C variable. Looking the name up on every search followed the
/// new symbol, and panicked while there was none.
#[test]
fn a_search_reads_its_variables_not_their_names() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    assert_eq!(eval(&mut vm, "(string-match \"A\" \"a\")"), "0");
    // Pinned GNU's answers to the same forms.
    assert_eq!(
        eval(&mut vm, "(progn (unintern \"case-fold-search\" obarray) (list (string-match \"A\" \"a\") (progn (set (intern \"case-fold-search\") nil) (string-match \"A\" \"a\"))))"),
        "(0 0)"
    );
}

/// `proper-list-p` walks a list reading each cons once, with the cycle
/// check `safe-length` has: the guard a mapping loop in place pays per
/// element (lisp/emacs-lisp/romacs-compile.el).
#[test]
fn proper_list_p_reads_each_cons_once() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let mut cost = |n: usize| -> f64 {
        let form = format!("(let ((l (make-list {n} 1))) (proper-list-p l) \
            (let ((a (romacs-instructions))) (dotimes (_ 20) (proper-list-p l)) (and a (- (romacs-instructions) a))))");
        let text = eval(&mut vm, &form);
        text.parse().unwrap_or_else(|_| panic!("no instruction counter (romacs-instructions gave {text})"))
    };
    let per_element = (cost(20_000) - cost(2_000)) / (20.0 * 18_000.0);
    // 38 when written; 198 when each cons was read twice through calls the walk
    // could not inline. Pinned GNU's is 14.
    assert!(per_element < 50.0, "proper-list-p costs {per_element:.1} instructions an element");
    assert_eq!(eval(&mut vm, "(list (proper-list-p nil) (proper-list-p '(1 2 3)) (proper-list-p '(1 . 2)) (proper-list-p 5) \
        (let ((c (list 1 2 3))) (setcdr (cdr (cdr c)) c) (proper-list-p c)) \
        (let ((c (list 1 2 3))) (setcdr (cdr (cdr c)) (cdr c)) (proper-list-p c)) \
        (safe-length '(1 2 . 3)) (let ((c (list 1 2))) (setcdr (cdr c) c) (safe-length c)))"),
        "(0 3 nil nil nil nil 2 2)");
    // Where the tortoise moves shows in the counts on a cycle: GNU's for a
    // self-cycle after one cons, and for a ring just past the first move.
    assert_eq!(eval(&mut vm, "(list (let ((c (list 0 1))) (setcdr (cdr c) (cdr c)) (safe-length c)) \
        (let ((c (make-list 4097 1))) (setcdr (nthcdr 4096 c) c) (safe-length c)))"),
        "(4097 12289)");
}

/// What a cold forward list scan costs through the syntax index, over what
/// the plain scanner costs in a fresh buffer of the same text: the index
/// records a leaf's summaries from the read that crosses it, so a first
/// scan costs the plain scan and its bookkeeping. The shapes: cc-mode's
/// statement block, a COUNT 1 match 800,000 characters on, and c-ts' scan
/// with a count past the end over 600 functions.
///
/// A ratchet on the cold premium, not the 1% the plan set (S1C.md). On beta
/// 4988631a0, about 4 points of it were the plain scanner's own cost with a
/// frontier set that it never reaches (each leaf's read stops at the leaf's
/// end through it), about 2 the boundary bookkeeping, some 6,000
/// instructions a leaf. The ratio moves with code layout, and with the plain
/// scan's own cost: 6.87% on a fresh non-incremental gate build of 4988631a0
/// (247,007,679 indexed, 231,120,878 plain); 9.73% on one of beta 8a690b822
/// with the syntax reader's backward stretch (117,899,999 indexed, 107,445,417
/// plain), its premium a third smaller but the plain scan's cost halved;
/// 9.16% on an incremental gate build of that code. The bound is the
/// non-incremental reading plus that 0.57-point spread between build modes,
/// rounded up: 10.3%.
#[test]
fn a_cold_list_scan_costs_what_the_plain_scan_does() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let table = "(let ((st (make-char-table 'syntax-table))) (set-char-table-parent st (standard-syntax-table)) \
                 (modify-syntax-entry ?/ \". 124b\" st) (modify-syntax-entry ?* \". 23\" st) (modify-syntax-entry ?\\n \"> b\" st) \
                 (set-syntax-table st) (setq parse-sexp-ignore-comments t))";
    let block = "(insert \"int f() {\\n\") (dotimes (i 24000) (insert (format \"  if (a_%d) { b(\\\"x\\\"); } /* c */\\n\" i))) (insert \"}\\n\")";
    let functions = "(dotimes (i 600) (insert (format \"static int f%d (int a)\\n{\\n\" i)) \
                     (dotimes (j 40) (insert (format \"  if (a_%d) { b(\\\"x\\\"); } /* c */\\n\" j))) (insert \"}\\n\\n\"))";
    for (text, scan) in [(block, "(scan-lists 9 1 0)"), (functions, "(scan-sexps 1 (point-max))")] {
        let cost = |vm: &mut Vm, inhibited: &str| -> f64 {
            let form = format!("(with-temp-buffer {table} {text} (setq romacs-inhibit-syntax-summaries {inhibited}) \
                                (let ((a (romacs-instructions))) {scan} (- (romacs-instructions) a)))");
            eval(vm, &form).parse().unwrap_or_else(|_| panic!("no instruction counter"))
        };
        let plain = cost(&mut vm, "t");
        let indexed = cost(&mut vm, "nil");
        assert!(indexed <= plain * 1.103, "{scan}: {indexed:.0} instructions indexed, {plain:.0} plain ({:.2}%)", 100.0 * (indexed / plain - 1.0));
    }
}

/// Past the text's last `syntax-table` run, a scan reads each character's
/// property from the stretch it remembers, as it does inside a run: looking
/// the position up in the runs again at every character and every `pass`
/// made the tail of a propertized buffer cost with the runs before it.
/// Each scan's cost per character over a tail, at two lengths, after 8,000
/// runs and, as the reference, with none (which looks nothing up).
///
/// Over the reference, 385 for the parse, 1,080 for the list scan and 379
/// for the search when each position was looked up; -1, -6 and 17 from the
/// remembered stretch. The bound is over three times the largest of these
/// and under a sixth of the smallest of those, so a deeper or shallower
/// tree or another code layout crosses neither.
#[test]
fn a_scan_past_the_last_syntax_run_looks_no_position_up() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let cost = |vm: &mut Vm, runs: usize, lines: usize, scan: &str| -> f64 {
        let form = format!(
            "(with-temp-buffer (insert (make-string 16000 ?x)) \
               (dotimes (_ {lines}) (insert \"(defun f (a) (list a 'b c) d)\\n\")) \
               (dotimes (i {runs}) (put-text-property (+ 1 (* 2 i)) (+ 2 (* 2 i)) 'syntax-table '(2))) \
               (setq parse-sexp-lookup-properties t syntax-propertize--done most-positive-fixnum romacs-inhibit-syntax-summaries t) \
               (goto-char 16001) {scan} (goto-char 16001) \
               (let ((a (romacs-instructions))) {scan} (and a (- (romacs-instructions) a))))"
        );
        let text = eval(vm, &form);
        text.parse().unwrap_or_else(|_| panic!("no instruction counter (romacs-instructions gave {text})"))
    };
    let characters = 30.0;
    let mut dear = Vec::new();
    for scan in ["(parse-partial-sexp 16001 (point-max))", "(scan-sexps (point-max) (- 1000000))", "(re-search-forward \"\\\\s!\" nil t)"] {
        let mut per_character = |runs: usize| (cost(&mut vm, runs, 3000, scan) - cost(&mut vm, runs, 1000, scan)) / (2000.0 * characters);
        let (none, after) = (per_character(0), per_character(8000));
        let report = format!("{scan}: {none:.1} instructions a character with no run, {after:.1} after 8,000");
        println!("{report}");
        if after > none + 60.0 {
            dear.push(report);
        }
    }
    assert!(dear.is_empty(), "{}", dear.join("\n"));
}

#[test]
fn bare_symbol_eval_stays_close_to_quoted_eval() {
    let _alone = alone();
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    assert_eq!(
        eval(&mut vm, "(setq eval-cost-value 42) (list (eval 'eval-cost-value t) (eval 'eval-cost-value nil))"),
        "(42 42)"
    );
    let costs = ["(eval 'eval-cost-value t)", "(eval 'eval-cost-value nil)"]
        .map(|body| per_call(&mut vm, body));
    // The batch probe measured 15,874 instructions for symbol eval and
    // about 1,626 for quoted eval, over the same echo control.
    assert!(costs.into_iter().all(|cost| (0.0..3000.0).contains(&cost)),
        "bare-symbol eval costs {costs:.0?} instructions a call (t, nil)");
}

/// A read of a process's output costs what it reads, not its limit
/// (`read-process-output-max'), and makes one string: the text. The buffer
/// it read into was zeroed to the limit, and the text decoded from a string
/// made only for that.
#[test]
fn a_process_read_costs_its_bytes_and_makes_one_string() {
    let _alone = alone();
    let mut vm = gnu_lisp::gnu_lisp(&["lisp/vm/process.el"]);
    // Instructions and strings a read of 256 bytes, over 200 reads past the
    // first 20.
    let mut read = |limit: usize, coding: &str| -> (f64, f64) {
        let text = eval(&mut vm, &format!(
            r#"(let* ((read-process-output-max {limit}) (process-connection-type nil)
                      (p (make-process :name "read-cost" :command '("/bin/cat") :noquery t :coding '{coding}))
                      (text (concat (make-string 255 ?x) "\n")) (i 0) (cost 0) (strings 0) a s)
                 (unwind-protect
                     (while (< i 220)
                       (process-send-string p text)
                       (while (not (eq (romacs--proc-select p t 5 nil) p)))
                       (setq s (nth 6 (memory-use-counts)) a (romacs-instructions))
                       (let ((got (romacs--proc-read p)) (b (romacs-instructions)))
                         (setq s (- (nth 6 (memory-use-counts)) s))
                         (unless (equal (cdr got) text) (error "Read %S" got))
                         (if (>= i 20) (setq cost (+ cost (- b a)) strings (+ strings s))))
                       (setq i (1+ i)))
                   (delete-process p))
                 (format "%s %s" (/ cost 200.0) (/ strings 200.0)))"#));
        let mut parts = text.trim_matches('"').split(' ').map(|n| n.parse().unwrap_or_else(|_| panic!("no counter: {text}")));
        (parts.next().unwrap(), parts.next().unwrap())
    };
    for coding in ["utf-8-unix", "utf-8", "undecided", "binary"] {
        let ((small, _), (large, strings)) = (read(512, coding), read(65536, coding));
        println!("proc-read {coding}: {small:.0} at 512, {large:.0} at 65536, {strings} strings");
        assert!(large < small + 400.0, "{coding}: a read costs {large:.0} instructions at a limit of 65536, {small:.0} at 512");
        assert!(strings < 1.01, "{coding}: a read makes {strings} strings");
    }
}

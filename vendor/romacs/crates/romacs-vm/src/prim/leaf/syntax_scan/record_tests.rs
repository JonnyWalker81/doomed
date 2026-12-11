//! A forward list scan records a leaf's summaries from its own plain read
//! of the leaf (`crate::syntax_index::forward`): nothing is read to make
//! a summary, and nothing twice.
use crate::Vm;

/// Whether this process is the one the test NAME (its path under
/// `prim::leaf::syntax_scan`) runs its body in, running it alone in a
/// child otherwise: a test of what a later call reuses reads a context the
/// char-table writes of any other test in the process would invalidate.
pub(super) fn own_process(name: &str) -> bool {
    const CHILD: &str = "ROMACS_SYNTAX_RECORD_CHILD";
    let own = format!("prim::leaf::syntax_scan::{name}");
    if std::env::var(CHILD).is_ok_and(|child| child == own) {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &own, "--nocapture"]).env(CHILD, &own).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
    false
}

/// The syntax reads and the value of SCAN in a fresh buffer TEXT inserts,
/// with the summaries inhibited or not, and the leaves the indexed one
/// summarized.
fn reads(text: &str, scan: &str, inhibited: bool) -> (usize, String, i64) {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source_raw(&format!("(progn (set-buffer (get-buffer-create \"reads\")) {text} (setq romacs-inhibit-syntax-summaries {}))",
                                if inhibited { "t" } else { "nil" })).unwrap();
    let before = super::READS.with(std::cell::Cell::get);
    let value = vm.eval_source_raw(&format!("(condition-case err {scan} (error err))")).unwrap();
    let reads = super::READS.with(std::cell::Cell::get) - before;
    let value = vm.display(value).unwrap();
    let scans = vm.eval_source_raw("(plist-get (romacs-syntax-summaries-stats) :leaf-scans)").unwrap().integer_value().unwrap_or(0);
    (reads, value, scans)
}

/// fontify-el chunk 137's shape: a COUNT 1 `scan-sexps' from an opener
/// whose match lies past the first leaf boundary after the scan's handover
/// to the index, 827 characters into its leaf, and a variant with the
/// match on the leaf's last byte. The indexed scan reads what the plain one
/// reads, but for the checks of a few cuts: the leaf the match ends in is
/// read once and recorded by no one, so the leaves recorded are at most the
/// whole ones before it.
#[test]
fn a_match_inside_a_leaf_is_read_once() {
    for closer in [5 * 1024 + 827, 6 * 1024 - 1] {
        // Words of one letter, so the scan takes a step a character or two.
        let pairs = (closer - 1) / 2;
        let pad = closer - 1 - 2 * pairs;
        let text = format!("(insert \"(\" (apply #'concat (make-list {pairs} \"a \")) (make-string {pad} ?a) \")\" (make-string 20000 ?b))");
        let scan = "(scan-sexps 1 1)";
        let (plain, value, _) = reads(&text, scan, true);
        let (indexed, served, scans) = reads(&text, scan, false);
        assert_eq!(served, value, "the closer at offset {closer}");
        assert_eq!(value, (closer + 2).to_string(), "the match");
        assert!(indexed <= plain + 80, "the closer at offset {closer}: {indexed} syntax reads indexed, {plain} plain");
        let before = i64::try_from(closer / crate::syntax_index::LEAF).unwrap();
        assert!(scans <= before, "the closer at offset {closer}: {scans} leaves recorded, of {before} whole ones before its leaf");
    }
}

/// A floor assignment of `last_good' that stores the value it had: one
/// opener, then 6,000 word characters. `(scan-lists 1 10000 0)' reads the
/// opener at the floor, setting `last_good' to 1, which it was already;
/// `(scan-lists 0 10000 0)' starts with `last_good' 0 at the same key. Both
/// signal the same error as the plain scanner, the second folding the
/// first leaf on what the first recorded (Sol's S1c B1).
#[test]
fn a_floor_assignment_is_recorded_even_where_it_keeps_the_value() {
    if !own_process("record_tests::a_floor_assignment_is_recorded_even_where_it_keeps_the_value") {
        return;
    }
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let shown = |vm: &mut Vm, source: &str| {
        let value = vm.eval_source_raw(source).unwrap();
        vm.display(value).unwrap()
    };
    shown(&mut vm, "(progn (set-buffer (get-buffer-create \"floor\")) (insert \"(\" (make-string 6000 ?a)))");
    let error = "(scan-error \"Unbalanced parentheses\" 1 6002)";
    assert_eq!(shown(&mut vm, "(condition-case err (scan-lists 1 10000 0) (scan-error err))"), error);
    let skipped = shown(&mut vm, "(plist-get (romacs-syntax-summaries-stats) :skipped)");
    assert_eq!(shown(&mut vm, "(condition-case err (scan-lists 0 10000 0) (scan-error err))"), error);
    let folded = shown(&mut vm, "(plist-get (romacs-syntax-summaries-stats) :skipped)");
    assert!(folded.parse::<i64>().unwrap() - skipped.parse::<i64>().unwrap() >= 1024, "the second call folded the first leaf: {skipped} then {folded}");
}

/// SCENARIO's value in a fresh Romacs with the summaries inhibited and
/// with them on: a scan through the index gives what the plain scanner
/// gives, its warm repeats included, whatever it recorded in between.
fn parity(scenario: &str) -> (String, String) {
    let run = |inhibited: &str| {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let source = format!("(progn (set-default 'romacs-inhibit-syntax-summaries {inhibited}) {scenario})");
        let value = vm.eval_source_raw(&source).unwrap_or_else(|e| panic!("{e:?}"));
        vm.display(value).unwrap()
    };
    (run("t"), run("nil"))
}

/// A long list in a buffer whose `syntax-table' properties are honoured,
/// with `internal--syntax-propertize' moving the frontier STEP characters
/// at a time, fewer than a leaf: the scan's read of every leaf is cut by
/// stops for Lisp. CALLBACK runs in the propertizer first.
fn sub_leaf(step: usize, callback: &str) -> String {
    format!(r#"(with-temp-buffer
      (insert "(") (dotimes (_ 3000) (insert "(a b) ")) (insert ")")
      (set (make-local-variable 'parse-sexp-lookup-properties) t)
      (set (make-local-variable 'syntax-propertize--done) 1)
      (set (make-local-variable 'syntax-propertize-function) nil)
      (fset 'internal--syntax-propertize
            (lambda (pos) {callback} (setq syntax-propertize--done (min (1+ (buffer-size)) (+ pos {step})))))
      (let* ((cold (condition-case err (scan-sexps 1 1) (error err))) (stats (romacs-syntax-summaries-stats))
             (warm (condition-case err (scan-sexps 1 1) (error err))))
        (widen)
        (list cold warm (plist-get stats :leaf-scans) (plist-get (romacs-syntax-summaries-stats) :skipped) (plist-get stats :joins))))"#)
}

/// What SHOWN, a `sub_leaf' value, says.
struct SubLeaf {
    /// The cold and warm scans' values.
    values: String,
    /// Leaves the cold scan recorded, reads it joined across a stop, and
    /// characters the warm scan folded.
    recorded: i64,
    joins: i64,
    folded: i64,
}

fn sub_leaf_counts(shown: &str) -> SubLeaf {
    let mut fields = shown.strip_suffix(')').unwrap_or(shown).rsplitn(4, ' ');
    let mut count = || fields.next().unwrap().parse().unwrap_or(-1);
    let (joins, folded, recorded) = (count(), count(), count());
    SubLeaf { values: fields.next().unwrap_or("").to_owned(), recorded, joins, folded }
}

/// A propertizer moving the frontier 300 characters at a time stops every
/// leaf's read at least three times: the read is joined across each stop
/// (a fresh suspension each time, the same leaf entry), the whole leaves
/// are recorded, and the warm scan folds them. So too when the callback
/// narrows the buffer, which the rerun's saved bounds ignore.
#[test]
fn a_leaf_read_across_stops_for_lisp_is_recorded() {
    if !own_process("record_tests::a_leaf_read_across_stops_for_lisp_is_recorded") {
        return;
    }
    for callback in ["", "(unless (get 'sub-leaf 'narrowed) (put 'sub-leaf 'narrowed t) (narrow-to-region 1 (- (point-max) 50)))"] {
        let (plain, served) = parity(&sub_leaf(300, callback));
        let SubLeaf { values, recorded, folded, .. } = sub_leaf_counts(&served);
        assert_eq!(values, sub_leaf_counts(&plain).values, "callback {callback:?}");
        assert!(recorded >= 15, "callback {callback:?}: {recorded} leaves recorded across stops ({served})");
        assert!(folded >= 15 * 1024, "callback {callback:?}: the warm scan folded {folded} characters ({served})");
    }
}

/// Callbacks that change what a pending leaf read means: a touch over the
/// text the second leaf's read has read (the first is read before the scan
/// hands over to the index), a `modify-syntax-entry' on the same table,
/// and a quit. The scans, cold and warm, give what the plain scanner gives; the
/// touch and the write refuse joins that a callback changing nothing
/// makes.
#[test]
fn a_callback_that_changes_a_pending_read_is_seen() {
    if !own_process("record_tests::a_callback_that_changes_a_pending_read_is_seen") {
        return;
    }
    let touch_prefix = "(when (< 1100 pos 2048) (put-text-property 1050 1051 'syntax-table (string-to-syntax \"(\")))";
    let write_table = "(when (< pos 1500) (modify-syntax-entry ?a \"(\"))";
    let quit = "(when (and (< pos 1500) (not (boundp 'quitted))) (setq quitted t) (throw 'out nil))";
    let caught = |callback: &str| sub_leaf(300, callback)
        .replace("(condition-case err (scan-sexps 1 1) (error err))", "(catch 'out (condition-case err (scan-sexps 1 1) (error err)))");
    let unchanged = sub_leaf_counts(&parity(&caught("")).1).joins;
    for callback in [touch_prefix, write_table, quit] {
        let (plain, served) = parity(&caught(callback));
        let counts = sub_leaf_counts(&served);
        assert_eq!(counts.values, sub_leaf_counts(&plain).values, "callback {callback}");
        if callback != quit {
            assert!(counts.joins < unchanged, "callback {callback}: {} joins, {unchanged} with a callback that changes nothing", counts.joins);
        }
    }
}

/// A suffix touch that makes a pending read's leaf cut unsafe: a slash at
/// the cut after 3072, given first-half comment-start syntax before the
/// second-half star at the next leaf's start, by the first callback inside
/// that leaf (the stop at 2101, which the read has not reached past). The
/// leaf's read is joined across none of its four stops and the cold scan
/// does not record it, where with a callback that changes nothing it is
/// joined across all four; the scans give what the plain scanner gives.
#[test]
fn a_suffix_touch_at_a_pending_reads_cut_refuses_it() {
    if !own_process("record_tests::a_suffix_touch_at_a_pending_reads_cut_refuses_it") {
        return;
    }
    let scenario = |touch: &str| format!(r#"(with-temp-buffer
      (let ((st (let ((st (make-char-table 'syntax-table))) (set-char-table-parent st (standard-syntax-table)) st))) (modify-syntax-entry ?* ". 23" st) (modify-syntax-entry ?/ "." st) (set-syntax-table st))
      (set (make-local-variable 'parse-sexp-ignore-comments) t)
      (insert "(") (while (< (point) 3072) (insert "a ")) (insert "/* (c) */") (dotimes (_ 800) (insert "(a b) ")) (insert ")")
      (set (make-local-variable 'parse-sexp-lookup-properties) t)
      (set (make-local-variable 'syntax-propertize--done) 1)
      (fset 'internal--syntax-propertize
            (lambda (pos) (when (and {touch} (< 2049 pos 3072)) (put-text-property 3072 3073 'syntax-table (string-to-syntax ". 1")))
              (setq syntax-propertize--done (min (point-max) (+ pos 300)))))
      (let* ((cold (condition-case err (scan-sexps 1 1) (error err)))
             (stats (romacs-syntax-summaries-stats))
             (warm (mapcar (lambda (f) (condition-case err (funcall f) (error err)))
                           (list (lambda () (scan-sexps 1 1)) (lambda () (scan-lists 3073 1 1)) (lambda () (scan-sexps 1 1))))))
        (list (cons cold warm) (plist-get stats :joins) (plist-get stats :leaf-scans))))"#);
    let counts = |shown: &str| -> (String, i64, i64) {
        let mut fields = shown.strip_suffix(')').unwrap().rsplitn(3, ' ');
        let scans = fields.next().unwrap().parse().unwrap_or(-1);
        let joins = fields.next().unwrap().parse().unwrap_or(-1);
        (fields.next().unwrap().to_owned(), joins, scans)
    };
    let (plain, served) = parity(&scenario("t"));
    let (values, joins, scans) = counts(&served);
    assert_eq!(values, counts(&plain).0, "a suffix touch at the cut");
    let (_, unchanged_joins, unchanged_scans) = counts(&parity(&scenario("nil")).1);
    assert_eq!(unchanged_joins - joins, 4, "the touched leaf's stops joined: {joins} joins, untouched {unchanged_joins}");
    assert!(scans < unchanged_scans, "the touched leaf is not recorded: {scans} leaves recorded, untouched {unchanged_scans}");
}

/// Sol's reentrant witness: a scan with comments visible stops for the
/// propertizer, whose callback runs a scan of the same text ignoring them,
/// which stops at the same place with the same suspended fields and fails
/// to make progress. The outer scan goes on; a later binding scan must not
/// fold past its closer at 2056 on a summary the inner run left. And the
/// same with the inner scan in another buffer, which the callback leaves
/// current, so the outer scan goes on there.
#[test]
fn a_reentrant_suspension_is_not_joined() {
    if !own_process("record_tests::a_reentrant_suspension_is_not_joined") {
        return;
    }
    let text = r#"(insert (make-string 2048 ? ) "; ) (\n) (x" (make-string 5000 ?x))
      (modify-syntax-entry ?\; "<" table) (modify-syntax-entry ?\n ">" table) (set-syntax-table table)
      (set (make-local-variable 'parse-sexp-lookup-properties) t) (set (make-local-variable 'syntax-propertize--done) 2059)"#;
    let callback = |inner: &str| format!(r#"(fset 'internal--syntax-propertize
        (lambda (_)
          (if inside nil
            (let ((inside t)) (condition-case nil {inner} (error nil)))
            (setq syntax-propertize--done (point-max)))))"#);
    let same = format!(r#"(let ((table (let ((st (make-char-table 'syntax-table))) (set-char-table-parent st (standard-syntax-table)) st)) (inside nil))
      (with-temp-buffer {text}
        {}
        (let ((outer (condition-case err (scan-lists 1 10001 1) (error err))))
          (list outer (scan-lists 1 2 1) (scan-lists 1 2 1) (plist-get (romacs-syntax-summaries-stats) :joins)))))"#,
        callback("(let ((parse-sexp-ignore-comments t)) (scan-lists 1 10000 1))"));
    // The values, and the reads joined across a stop: the outer run's read
    // is not joined; with no inner scan, it is.
    let split = |shown: &str| shown.strip_suffix(')').unwrap().rsplit_once(' ').map(|(values, joins)| (values.to_owned(), joins.to_owned())).unwrap();
    let (plain, served) = parity(&same);
    assert_eq!(split(&served).0, split(&plain).0, "one buffer");
    assert!(plain.contains("2056"), "{plain}");
    assert_eq!(split(&served).1, "0", "one buffer: {served}");
    let quiet = same.replace("(let ((parse-sexp-ignore-comments t)) (scan-lists 1 10000 1))", "nil");
    assert_eq!(split(&parity(&quiet).1).1, "1", "no inner scan");
    let two = format!(r#"(let ((table (let ((st (make-char-table 'syntax-table))) (set-char-table-parent st (standard-syntax-table)) st)) (inside nil) (b (get-buffer-create "b")))
      (with-current-buffer b {text})
      (with-temp-buffer {text}
        {}
        (let ((outer (condition-case err (scan-lists 1 10001 1) (error err))))
          (with-current-buffer b (list outer (scan-lists 1 2 1) (scan-lists 1 2 1) (plist-get (romacs-syntax-summaries-stats) :joins))))))"#,
        callback("(progn (set-buffer b) (let ((parse-sexp-ignore-comments t)) (scan-lists 1 10000 1)))"));
    let (plain, served) = parity(&two);
    assert_eq!(split(&served).0, split(&plain).0, "two buffers");
    assert_eq!(split(&served).1, "0", "two buffers: {served}");
}

/// Sol's S1c review B1: a scan under `romacs-syntax-summaries-check' that
/// keeps a leaf read at a stop for Lisp, then stops on the check's
/// mismatch, must still use up the read's id. Buffer A: 4,499 spaces, a
/// closer, 500 spaces, and a descriptor at 1500 changed in place to a
/// closer (the ledger's divergence, which the check sees) with the
/// frontier at 2400; restored, A means what it did. Buffer B: A's text
/// with an opener at 2300, its frontier at 2400, and a callback that
/// switches to A and moves A's frontier to the end, so B's rerun goes on
/// in A. Each buffer's text is made by one insert, so the rerun's check
/// that the callback left the text alone, made in A, passes. A's read
/// must not be joined to that rerun under a reissued id: a fresh
/// `(scan-lists 1 1 1)' in A is 4501.
#[test]
fn a_diagnostic_stop_uses_up_its_reads_id() {
    if !own_process("record_tests::a_diagnostic_stop_uses_up_its_reads_id") {
        return;
    }
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let value = vm.eval_source_raw(r#"(let ((a (get-buffer-create "a")) (b (get-buffer-create "b"))
          (descriptor (cons 1 nil)) (switched nil))
      (mapc (lambda (buffer)
        (with-current-buffer buffer
          (insert (concat (make-string 2299 ? ) (if (eq buffer b) "(" " ") (make-string 2199 ? ) ")" (make-string 500 ? )))
          (set (make-local-variable 'parse-sexp-lookup-properties) t)
          (set (make-local-variable 'syntax-propertize--done) (point-max))))
        (list a b))
      (set-buffer a)
      (put-text-property 1500 1501 'syntax-table descriptor)
      (narrow-to-region 1 2500)
      (condition-case nil (scan-lists 1 10000 1) (scan-error nil))
      (widen)
      (setcar descriptor 5)
      (setq syntax-propertize--done 2400)
      (fset 'internal--syntax-propertize (lambda (_) (setq syntax-propertize--done (point-max))))
      (set-default 'romacs-syntax-summaries-check t)
      (let ((diagnostic (condition-case err (scan-lists 1 1 1)
                          (error (eq 0 (string-match "romacs-syntax-summaries-check" (car (cdr err))))))))
        (set-default 'romacs-syntax-summaries-check nil)
        (setcar descriptor 1)
        (set-buffer b)
        (setq syntax-propertize--done 2400)
        (fset 'internal--syntax-propertize
              (lambda (_) (set-buffer a) (setq switched t) (setq syntax-propertize--done (point-max))))
        (condition-case nil (scan-lists 1 10000 1) (error nil))
        (set-buffer a)
        (list diagnostic switched (condition-case err (scan-lists 1 1 1) (error err)))))"#).unwrap();
    assert_eq!(vm.display(value).unwrap(), "(t t 4501)", "the diagnostic stop, the callback's switch, A's fresh scan");
}

/// Sol's A3 witness: 4,499 spaces, a closer, 500 spaces, the frontier at
/// DONE, and a callback that gives 2300..2301 opener syntax and moves the
/// frontier to the end. A stop at 2200 leaves the touch after the text read
/// in its leaf, which is then recorded across the stop; a stop at 2400
/// leaves it inside the text read, and the leaf is recorded by no one. The
/// scan and a warm `(scan-lists 1 1 1)' after it give the plain scanner's
/// values (pinned GNU's: tests/syntax_lists.rs covers those shapes).
#[test]
fn a_touch_is_inside_a_pending_read_only_below_where_it_read_to() {
    if !own_process("record_tests::a_touch_is_inside_a_pending_read_only_below_where_it_read_to") {
        return;
    }
    let mut recorded = Vec::new();
    for done in [2200, 2400] {
        let scenario = format!(r#"(with-temp-buffer
          (insert (make-string 4499 ? ) ")" (make-string 500 ? ))
          (set (make-local-variable 'parse-sexp-lookup-properties) t)
          (set (make-local-variable 'syntax-propertize--done) {done})
          (fset 'internal--syntax-propertize
                (lambda (_) (put-text-property 2300 2301 'syntax-table (string-to-syntax "("))
                  (setq syntax-propertize--done (point-max))))
          (let* ((cold (condition-case err (scan-lists 1 1 1) (error err)))
                 (scans (plist-get (romacs-syntax-summaries-stats) :leaf-scans)))
            (list cold (condition-case err (scan-lists 1 1 1) (error err)) scans)))"#);
        let (plain, served) = parity(&scenario);
        let values = |shown: &str| shown.rsplit_once(' ').map(|(values, _)| values.to_owned()).unwrap();
        assert_eq!(values(&served), values(&plain), "frontier {done}");
        let scans: i64 = served.trim_end_matches(')').rsplit(' ').next().unwrap().parse().unwrap();
        recorded.push(scans);
    }
    // The third leaf, 2049..3072, holds both stops: recorded across the
    // one at 2200, not across the one at 2400. The leaves around it fare
    // alike in both.
    assert_eq!(recorded[0], recorded[1] + 1, "leaves recorded with the stop at 2200 and at 2400: {recorded:?}");
}

/// A read kept for a rerun that never comes (the callback quit) is dropped
/// when the VM is brought to rest for an image (`Vm::forget_kept_reads`):
/// no image holds one.
#[test]
fn a_kept_read_is_dropped_at_rest() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source_raw(r#"(progn (set-buffer (get-buffer-create "kept"))
      (insert "(") (dotimes (_ 3000) (insert "(a b) ")) (insert ")")
      (set (make-local-variable 'parse-sexp-lookup-properties) t)
      (set (make-local-variable 'syntax-propertize--done) 3500)
      (fset 'internal--syntax-propertize (lambda (_) (throw 'out nil)))
      (catch 'out (scan-sexps 1 1)))"#).unwrap();
    assert_eq!(vm.forget_kept_reads(), 1, "the quit left a kept read");
    assert_eq!(vm.forget_kept_reads(), 0, "dropped");
}

/// What `syntax_lists.rs`'s fixed cases once bounded by "at most one leaf
/// summarized": a warm call reads no more than the plain scanner does. A
/// cold scan under sub-leaf frontier steps, with a callback that leaves
/// the text alone, touches the text already read, or writes the table;
/// then the same scan warm. The warm scan's syntax reads, indexed, are at
/// most the inhibited scan's, but for a few cut checks, whatever leaves it
/// records on the way.
#[test]
fn a_warm_call_reads_no_more_than_the_plain_scanner() {
    if !own_process("record_tests::a_warm_call_reads_no_more_than_the_plain_scanner") {
        return;
    }
    let touch = "(when (< pos 1500) (put-text-property 10 11 'syntax-table (string-to-syntax \"(\")))";
    let write = "(when (< pos 1500) (modify-syntax-entry ?b \"_\"))";
    for callback in ["", touch, write] {
        let warm_reads = |inhibited: &str| {
            let mut vm = Vm::new();
            vm.install_lisp_prelude().unwrap();
            vm.eval_source_raw(&format!(r#"(progn (set-buffer (get-buffer-create "warm reads"))
              (set-default 'romacs-inhibit-syntax-summaries {inhibited})
              (set-syntax-table (let ((st (make-char-table 'syntax-table))) (set-char-table-parent st (standard-syntax-table)) st))
              (insert "(") (dotimes (_ 3000) (insert "(a b) ")) (insert ")")
              (set (make-local-variable 'parse-sexp-lookup-properties) t)
              (set (make-local-variable 'syntax-propertize--done) 1)
              (fset 'internal--syntax-propertize
                    (lambda (pos) {callback} (setq syntax-propertize--done (min (1+ (buffer-size)) (+ pos 300)))))
              (condition-case err (scan-sexps 1 1) (error err)))"#)).unwrap();
            let before = super::READS.with(std::cell::Cell::get);
            let value = vm.eval_source_raw("(condition-case err (scan-sexps 1 1) (error err))").unwrap();
            let reads = super::READS.with(std::cell::Cell::get) - before;
            (vm.display(value).unwrap(), reads)
        };
        let (plain, plain_reads) = warm_reads("t");
        let (served, served_reads) = warm_reads("nil");
        assert_eq!(served, plain, "callback {callback:?}");
        assert!(served_reads <= plain_reads + 80, "callback {callback:?}: the warm call made {served_reads} syntax reads indexed, {plain_reads} plain");
    }
}

//! The native line plans (`romacs--line-events`,
//! `romacs--duplicate-line-events`) and their protection check, on the
//! cases where GNU's loops feed on their own deletions. A plan is
//! `[SPANS COUNT FIRST FINAL LATE]`: the deletions in the order and the
//! coordinates `delete-region` applies them, with point where GNU's loop
//! has it, the command's count, the match data in force at the first
//! deletion and at the end, and whether the last search came after the
//! last deletion.
use romacs_vm::{QuitSignal, Vm};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// FORM's printed value in a fresh VM whose buffer holds TEXT, with
/// `case-fold-search' as GNU's default.
fn run(text: &str, form: &str) -> String {
    let mut vm = Vm::new();
    let source = format!("(progn (setq case-fold-search t) (insert {text:?}) {form})");
    vm.eval_source(&source).and_then(|v| v.display()).unwrap_or_else(|e| format!("error: {e}"))
}

fn flush(text: &str, pattern: &str) -> String {
    run(text, &format!("(romacs--line-events {pattern:?} 'flush 1 nil (point-max))"))
}

fn keep(text: &str, pattern: &str) -> String {
    run(text, &format!("(romacs--line-events {pattern:?} 'keep 1 1 (point-max))"))
}

#[test]
fn flush_searches_after_its_own_deletions() {
    // Pinned GNU flushes `\`a' from a\na\nz\n twice: the second line
    // starts the accessible text once the first is gone.
    assert_eq!(flush("a\na\nz\n", "\\`a"), "[[1 3 3 1 3 3] 2 (1 2) (1 2) nil]");
    assert_eq!(flush("a\n\n \t\nb\n\n", "^[ \t]*$"), "[[3 4 4 3 6 6 5 6 6] 3 (3 3) (5 5) nil]");
}

#[test]
fn flush_counts_an_empty_hit_at_the_end() {
    // GNU's delete-region of an empty span runs nothing, but counts.
    assert_eq!(flush("x\n", "\\'"), "[[] 1 nil (3 3) t]");
}

#[test]
fn keep_resumes_at_the_match_end() {
    assert_eq!(keep("a\nx\nb\nx\nc\n", "x"), "[[1 3 4 3 5 6 5 7 7] 0 (3 4) (5 6) nil]");
    // Folded `[a-z]': each kept line's later matches are skipped, the
    // match data still that of GNU's last search.
    assert_eq!(keep("ab\n\nCD\n!\nx", "[a-z]"), "[[4 5 6 7 9 10] 0 (5 6) (9 10) nil]");
}

#[test]
fn keep_steps_past_empty_matches() {
    assert_eq!(keep("ab\n\ncd", "^"), "[[] 0 nil (5 5) t]");
    assert_eq!(keep("ab\n", "[a-z]"), "[[] 0 nil (2 3) t]");
}

#[test]
fn searches_read_past_a_window() {
    // A search reads 64 KiB at a time, so that a quit reaches it.
    let text = format!("{}x\nab\n", "ab\n".repeat(30000));
    assert_eq!(keep(&text, "x"), "[[1 90001 90002 3 6 6] 0 (90001 90002) (90001 90002) nil]");
    assert_eq!(flush(&text, "x"), "[[90001 90003 90003] 1 (90001 90002) (90001 90002) nil]");
    assert_eq!(flush(&text, "\\'"), "[[] 1 nil (90006 90006) t]");
}

#[test]
fn uncertified_patterns_decline() {
    for pattern in ["x\n", "[^x]*", "\\<x", "\\_<x", "x\\=", "\\(x\\)\\1", "[[:space:]]", "\\sw"] {
        assert_eq!(flush("x\nx\n", pattern), "nil", "flush {pattern:?}");
        assert_eq!(keep("x\nx\n", pattern), "nil", "keep {pattern:?}");
    }
}

#[test]
fn modification_hooks_decline() {
    let hooked = "(put-text-property 1 2 'modification-hooks '(ignore))";
    assert_eq!(run("x\nx\n", &format!("{hooked} (romacs--line-events \"x\" 'flush 1 nil (point-max))")), "nil");
}

#[test]
fn duplicate_lines_forward_and_backward() {
    assert_eq!(run("a\na\nb\nb\n", "(romacs--duplicate-line-events 1 (point-max) nil nil nil)"),
               "[[3 5 5 5 7 7] 2 nil nil nil]");
    assert_eq!(run("c\nd\nc\n", "(romacs--duplicate-line-events 1 (point-max) t nil nil)"),
               "[[1 3 3] 1 nil nil nil]");
}

#[test]
fn protection_check_reads_each_span_where_it_will_lie() {
    let text = "a\na\nb\nb\n";
    assert_eq!(run(text, "(romacs--line-events-check [3 5 5 5 7 7] 0 nil)"), "(3 . 9)");
    assert_eq!(run(text, "(romacs--line-events-check [3 5 5 5 7 7] 1 nil)"), "(5 . 7)");
    let protected = "(put-text-property 7 8 'read-only t)";
    assert_eq!(run(text, &format!("{protected} (romacs--line-events-check [3 5 5 5 7 7] 0 nil)")), "protected");
    assert!(run(text, &format!("{protected} (romacs--line-events-check [3 5 5 5 7 7] 0 t)")).contains("text-read-only"));
}

/// The spans and count of FORM's plan over TEXT.
fn spans(text: &str, form: &str) -> String {
    run(text, &format!("(let ((p {form})) (and p (list (aref p 0) (aref p 1))))"))
}

/// A line as long as a poll's budget, one byte either side of it, or far
/// longer, ends in one step: each scan goes on past it.
#[test]
fn a_line_longer_than_a_budget_ends() {
    for long in [65_534, 65_535, 65_536, 65_537, 10_000_000] {
        let before = format!("{}\nx\nx\n", "a".repeat(long));
        let after = format!("x\nx\n{}\n", "a".repeat(long));
        let (x1, x2, end) = (long + 2, long + 4, long + 6);
        let dedup = |reverse: &str| format!("(romacs--duplicate-line-events 1 (point-max) {reverse} nil nil)");
        assert_eq!(spans(&before, &dedup("nil")), format!("([{x2} {end} {end}] 1)"), "forward, {long} first");
        assert_eq!(spans(&after, &dedup("nil")), "([3 5 5] 1)", "forward, {long} last");
        assert_eq!(spans(&before, &dedup("t")), format!("([{x1} {x2} {x2}] 1)"), "backward, {long} first");
        assert_eq!(spans(&after, &dedup("t")), "([1 3 3] 1)", "backward, {long} last");
        assert_eq!(spans(&before, "(romacs--line-events \"x\" 'flush 1 nil (point-max))"),
                   format!("([{x1} {x2} {x2} {x1} {x2} {x2}] 2)"), "flush, {long} first");
        assert_eq!(spans(&after, "(romacs--line-events \"x\" 'flush 1 nil (point-max))"),
                   "([1 3 3 1 3 3] 2)", "flush, {long} last");
        assert_eq!(spans(&before, "(romacs--line-events \"x\" 'keep 1 1 (point-max))"),
                   format!("([1 {x1} {}] 0)", x1 + 1), "keep, {long} first");
        assert_eq!(spans(&after, "(romacs--line-events \"x\" 'keep 1 1 (point-max))"),
                   format!("([5 {0} {0}] 0)", long + 6), "keep, {long} last");
    }
}

/// Instructions FORM retires over TEXT.
fn cost(text: &str, form: &str) -> f64 {
    let out = run(text, &format!("(let ((a (romacs-instructions))) {form} (and a (- (romacs-instructions) a)))"));
    out.parse().unwrap_or_else(|_| panic!("no instruction counter (romacs-instructions gave {out})"))
}

/// Keep and flush over a line of N matching characters, first, in the
/// middle and last, cost about N: no match scans the line again.
#[test]
fn a_line_full_of_matches_costs_its_length() {
    for (name, before, after) in [("only", "", ""), ("only, ended", "", "\n"), ("first", "", "\nb\nb\n"),
                                  ("middle", "b\n", "\nb\n"), ("last", "b\nb\n", ""), ("last, ended", "b\nb\n", "\n")] {
        for form in ["(romacs--line-events \"a\" 'keep 1 1 (point-max))", "(romacs--line-events \"a\" 'flush 1 nil (point-max))"] {
            let at = |n: usize| cost(&format!("{before}{}{after}", "a".repeat(n)), form);
            let (small, large) = (at(100_000), at(1_000_000));
            assert!(large <= 15.0 * small, "{name}, {form}: {small} at 100 KB, {large} at 1 MB");
        }
    }
}

/// Short matching lines before a long one: the window that reaches into
/// the long line is found once, not for each of them, so the long line
/// adds about its own length.
#[test]
fn short_lines_before_a_long_one_do_not_scan_it() {
    for form in ["(romacs--line-events \"a\" 'keep 1 1 (point-max))", "(romacs--line-events \"a\" 'flush 1 nil (point-max))"] {
        let at = |n: usize| cost(&format!("{}{}\n", "a\n".repeat(30_000), "b".repeat(n)), form);
        let added = at(10_000_000) - at(1);
        assert!(added <= 3.0 * 10_000_000.0, "{form}: a 10 MB line after 30,000 short ones adds {added}");
    }
}

/// What replace.el's loop does with a plan's spans from the second:
/// `goto-char' to each one's point, then `delete-region'.
const LOOP: &str = "(let ((i 3)) (while (< i (length spans)) (goto-char (aref spans (+ i 2))) \
                    (delete-region (aref spans i) (aref spans (1+ i))) (setq i (+ i 3))) t)";

/// The buffer, point, both ticks and the undo list after FORM deletes
/// SPANS' later spans from a buffer of TEXT with a marker of each insertion
/// type at every position, and where the markers then are.
fn after_spans(text: &str, spans: &str, form: &str) -> String {
    let every = "(let (l) (dotimes (i (point-max)) (push (copy-marker (1+ i)) l) (push (copy-marker (1+ i) t) l)) l)";
    after(text, every, spans, form)
}

/// `after_spans` with the markers and overlays SETUP makes, after which
/// SPANS is read and the buffer's undo starts over.
fn after(text: &str, setup: &str, spans: &str, form: &str) -> String {
    run(text, &format!(
        "(let* ((anchors {setup}) (spans {spans})) (buffer-enable-undo) (setq buffer-undo-list nil) \
         (list {form} (buffer-string) (point) (point-min) (point-max) (buffer-modified-tick) \
         (buffer-chars-modified-tick) buffer-undo-list (let (l) (while anchors (push (if (overlayp (car anchors)) \
         (list (overlay-start (car anchors)) (overlay-end (car anchors))) (marker-position (car anchors))) l) \
         (setq anchors (cdr anchors))) l)))"))
}

/// The native deletion and the Lisp loop of FROM-1 (\"0\" or \"1\") after
/// SETUP over TEXT, for flush-lines of blank lines: both, the first checked
/// done natively.
fn both(text: &str, setup: &str, from: &str) -> (String, String) {
    both_after(text, setup, "", from)
}

/// `both` with PRE evaluated first in each.
fn both_after(text: &str, setup: &str, pre: &str, from: &str) -> (String, String) {
    let spans = "(aref (romacs--line-events \"^[ \\t]*$\" 'flush (point-min) nil (point-max)) 0)";
    let native = after(text, setup, spans, &format!("(progn {pre} (romacs--line-events-delete spans {from}))"));
    assert!(native.starts_with("(t "), "the deletions were declined: {native}");
    (native, after(text, setup, spans, &format!("(progn {pre} {})", LOOP.replace("(i 3)", &format!("(i (* 3 {from}))")))))
}

const BLANKS: &str = "\u{e9}\n\n\n\u{6f22}\u{5b57}\n \t\n\nb\n\n\n\nc \u{e9}\n  \n\nd\n\n";

#[test]
fn a_run_with_no_marker_is_the_loops() {
    let setup = "(let ((e (make-overlay 4 5)) (k (make-overlay 14 15)) (w (make-overlay 2 25))) \
                 (overlay-put e 'evaporate t) (list e k w))";
    let (native, ours) = both(BLANKS, setup, "1");
    assert_eq!(native, ours);
}

#[test]
fn a_run_over_properties_without_undo_is_the_loops() {
    let setup = "(progn (put-text-property 2 9 'face 'bold) (put-text-property 12 20 'x 1) nil)";
    let (native, ours) = both_after(BLANKS, setup, "(setq buffer-undo-list t)", "1");
    assert_eq!(native, ours);
}

#[test]
fn undo_of_runs_joined_by_a_deletion_is_the_loops() {
    // Deleting Y joins two runs with equal properties in other orders; the
    // loop then takes b's text, and its plist, from the joined run.
    let setup = "(progn (set-text-properties 1 3 '(p 1 q 2)) (set-text-properties 5 7 '(q 2 p 1)) nil)";
    let spans = "[1 2 2 3 4 4 3 4 4 3 4 4]";
    let plists = |form: &str| {
        after("a\nZYb\n", setup, spans, &format!("(progn {form} (let ((l buffer-undo-list) (out nil)) (while l \
               (if (stringp (car-safe (car l))) (push (text-properties-at 0 (car (car l))) out)) (setq l (cdr l))) out))"))
    };
    let native = plists("(romacs--line-events-delete spans 1)");
    assert!(native.contains("(q 2 p 1)") || native.contains("(p 1 q 2)"), "no properties recorded: {native}");
    assert_eq!(native, plists(LOOP));
}

#[test]
fn a_watched_deactivate_mark_declines() {
    let setup = "(progn (add-variable-watcher 'deactivate-mark #'ignore) nil)";
    let spans = "(aref (romacs--line-events \"^[ \\t]*$\" 'flush (point-min) nil (point-max)) 0)";
    let declined = after(BLANKS, setup, spans, "(romacs--line-events-delete spans 1)");
    assert!(declined.starts_with(&format!("(nil {BLANKS:?}")), "{declined}");
}

#[test]
fn combined_after_change_calls_decline() {
    let setup = "(let ((e (make-overlay 4 5))) (overlay-put e 'evaporate t) (setq combine-after-change-calls t) (list e))";
    let spans = "(aref (romacs--line-events \"^[ \\t]*$\" 'flush (point-min) nil (point-max)) 0)";
    let declined = after(BLANKS, setup, spans, "(romacs--line-events-delete spans 1)");
    assert!(declined.starts_with(&format!("(nil {BLANKS:?}")), "{declined}");
}

#[test]
fn a_quit_is_heard_after_one_deletion() {
    // quit-flag stands for a C-g pressed while the deletions run: each run,
    // and each deletion at a marker, is followed by a poll.
    let text = "x\n\n\n".repeat(50);
    let spans = "(aref (romacs--line-events \"^[ \\t]*$\" 'flush (point-min) nil (point-max)) 0)";
    for markers in ["nil", "(list (copy-marker 3) (copy-marker 4 t) (copy-marker 9))"] {
        let form = format!("(let ((spans {spans}) (m {markers})) (condition-case nil (progn (setq quit-flag t) \
                            (romacs--line-events-delete spans 1)) (quit (list 'quit (buffer-size)))))");
        assert_eq!(run(&text, &form), format!("(quit {})", text.len() - 1), "{markers}");
    }
}

#[test]
fn a_quit_stops_between_runs_after_batching_starts() {
    // 80-byte blank lines keep the span vector compact (~0.5ms to unpack) while
    // spanning multiple RUN_BYTES batches (~6 MiB deleted with undo strings).
    let blank = format!("x\n{}\n", " ".repeat(80));
    let count = 75_000;
    let text = blank.repeat(count);
    let total = text.len();
    for with_gap_markers in [false, true] {
        let mut vm = Vm::new();
        let signal = Arc::new(QuitSignal::new());
        vm.share_quit_signal(signal.clone());
        vm.enter_busy();
        vm.eval_source(&format!("(progn (setq case-fold-search t) (insert {text:?}) (buffer-enable-undo) \
                                 (setq buffer-undo-list nil) \
                                 (defvar test-spans (aref (romacs--line-events \"^[ \\t]*$\" 'flush (point-min) nil (point-max)) 0)))"))
            .unwrap();
        if with_gap_markers {
            vm.eval_source("(defvar test-gap-markers (let (l (p 1)) (while (< p (point-max)) (push (copy-marker p) l) (setq p (+ p 83000))) l))")
                .unwrap();
        }
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            assert!(signal.interrupt(), "busy evaluator must accept interrupt");
            Instant::now()
        });
        let out = vm.eval_source("(condition-case nil (progn (romacs--line-events-delete test-spans 1) 'done) \
                                  (quit (list 'quit (buffer-size))))")
            .and_then(romacs_vm::Local::display)
            .unwrap();
        let ended = Instant::now();
        let sent_at = worker.join().unwrap();
        let latency = ended.saturating_duration_since(sent_at);
        assert!(out.starts_with("(quit "), "expected quit mid-batch (gap_markers={with_gap_markers}), got {out}");
        let remaining: usize = out.trim_start_matches("(quit ").trim_end_matches(')').parse().unwrap();
        let deleted = total - remaining;
        assert!(deleted > 81 && deleted < count * 81, "expected quit after a batch run started, deleted {deleted} bytes (gap_markers={with_gap_markers})");
        assert!(latency < Duration::from_millis(250), "quit took {latency:?} (gap_markers={with_gap_markers})");
    }
}


#[test]
fn markers_at_and_between_spans_are_the_loops() {
    // In kept text, at a span's start and end, and between adjacent spans.
    let setup = "(list (copy-marker 1) (copy-marker 3 t) (copy-marker 4) (copy-marker 4 t) (copy-marker 9 t) \
                 (copy-marker 13) (copy-marker 16 t) (copy-marker 17))";
    let (native, ours) = both(BLANKS, setup, "1");
    assert_eq!(native, ours);
}

#[test]
fn a_narrowed_unmodified_buffer_from_its_first_span_is_the_loops() {
    let setup = "(progn (narrow-to-region 3 24) (goto-char 3) (set-buffer-modified-p nil) nil)";
    let (native, ours) = both(BLANKS, setup, "0");
    assert!(ours.contains("(t . "), "no first change recorded: {ours}");
    assert_eq!(native, ours);
}

#[test]
fn spans_going_back_are_the_loops() {
    // delete-duplicate-lines in reverse deletes from the end back.
    let spans = "[11 13 13 9 11 11 5 7 7 6 7 7 1 3 3]";
    let native = after("a\nb\nc\nd\ne\nf\n", "nil", spans, "(romacs--line-events-delete spans 1)");
    assert!(native.starts_with("(t "), "the deletions were declined: {native}");
    assert_eq!(native, after("a\nb\nc\nd\ne\nf\n", "nil", spans, LOOP));
}

#[test]
fn spans_past_a_run_are_the_loops() {
    let text = "x\n\n\n".repeat(3000);
    let (native, ours) = both(&text, "(list (copy-marker 3000) (copy-marker 7000 t))", "1");
    assert_eq!(native, ours);
}

#[test]
fn a_native_deletion_of_spans_is_the_loops() {
    // Blank lines flushed: runs of adjacent spans collapse markers that the
    // next deletion records again.
    let (text, spans) = ("a\n\n\nb\n \n\nc\n", "[3 4 4 3 4 4 5 7 7 5 6 6]");
    let native = after_spans(text, spans, "(romacs--line-events-delete spans 1)");
    assert!(native.starts_with("(t "), "the deletions were declined: {native}");
    assert_eq!(native, after_spans(text, spans, LOOP));
}

#[test]
fn a_native_deletion_declines_when_a_hook_would_run() {
    let (text, spans) = ("a\n\n\nb\n", "[3 4 4 3 4 4]");
    for hook in ["before-change-functions", "after-change-functions"] {
        let form = format!("(progn (setq {hook} '(ignore)) (romacs--line-events-delete spans 1))");
        let declined = after_spans(text, spans, &form);
        assert!(declined.starts_with(&format!("(nil {text:?}")), "{hook}: {declined}");
    }
}

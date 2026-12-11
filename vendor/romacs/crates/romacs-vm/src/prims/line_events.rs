//! Native plans for the line commands, which replace.el
//! and sort.el apply (`replace--apply-line-plan`). Not in GNU: GNU runs
//! these loops in Lisp, deletion by deletion.
use super::*;

// (romacs--line-events REGEXP KIND POINT START END): GNU's `keep-lines'
// (KIND `keep') or `flush-lines' (`flush') loop for REGEXP from POINT to
// END, keep's first unkept position START, as a plan
// [SPANS COUNT FIRST FINAL LATE] (tests/line_events.rs), or nil
// for what it does not plan: a pattern that can match a newline or reads
// syntax or point, a unibyte buffer, positions outside the accessible
// text, `inhibit-changing-match-data', `search-spaces-regexp', or a
// deletion that would run a modification hook.
defsubr! { name = "romacs--line-events", gnu = "romacs:line-events", effect = Reads,
fn romacs_line_events(cx, regexp: Value, kind: Value, point: Integer, start: Value, end: Integer) {
    let kind = if kind == cx.intern("keep") { crate::regexp::LineKind::Keep } else { crate::regexp::LineKind::Flush };
    let start = start.integer_value().unwrap_or(point.0);
    cx.quittable(|cx| cx.line_events(regexp, kind, point.0, start, end.0))
}}

// (romacs--duplicate-line-events BEG END REVERSE ADJACENT KEEP-BLANKS):
// GNU's `delete-duplicate-lines' loop from BEG to END as a plan, or nil.
defsubr! { name = "romacs--duplicate-line-events", gnu = "romacs:line-events", effect = Reads,
fn romacs_duplicate_line_events(cx, beg: Integer, end: Integer, reverse: Value, adjacent: Value, keep_blanks: Value) {
    let dedup = crate::line_events::Dedup {
        reverse: reverse != Value::NIL, adjacent: adjacent != Value::NIL, keep_blanks: keep_blanks != Value::NIL,
    };
    cx.quittable(|cx| cx.duplicate_line_events(beg.0, end.0, dedup))
}}

// (romacs--line-events-check SPANS FROM SIGNAL): whether a plan's
// deletions from index FROM may be made in the current text: the
// (START . END) they cover, nil for none, `hooked' when one would run a
// modification hook, and `protected' when one is read-only, or with
// SIGNAL the error its `delete-region' would signal.
defsubr! { name = "romacs--line-events-check", gnu = "romacs:line-events", effect = Reads,
fn romacs_line_events_check(cx, spans: Value, from: Integer, signal: Value) {
    cx.line_events_check(spans, usize::try_from(from.0).unwrap_or(0), signal != Value::NIL)
}}

// (romacs--line-events-delete SPANS FROM): replace.el's loop over a plan's
// deletions from index FROM, `goto-char' to each one's point then
// `delete-region', made natively when no Lisp would run between them:
// t, else nil having done nothing, for the Lisp loop to make them.
defsubr! { name = "romacs--line-events-delete", gnu = "romacs:line-events", effect = Global,
fn romacs_line_events_delete(cx, spans: Value, from: Integer) {
    cx.quittable(|cx| cx.line_events_delete(spans, usize::try_from(from.0).unwrap_or(0)))
}}

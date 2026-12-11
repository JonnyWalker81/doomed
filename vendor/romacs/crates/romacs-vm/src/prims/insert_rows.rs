//! `romacs-insert-rows': a table's rows inserted as one change, their
//! properties as runs made with the text (Properties::graft);
//! `romacs-match-rows': those a filter keeps.
use super::insdel::{fixnum, found_overlays, half_missing, install_half};
use super::*;

// Registers across the change's Lisp:
//   [ROWS, COLUMNS, PROPERTIES, START, COUNT, ELLIPSIS, BEFORE, OPOINT, INHIBITED, OVERLAYS]
const BEFORE: usize = 6;
const OPOINT: usize = 7;

fn flag(b: bool) -> Value { if b { Value::TRUE } else { Value::NIL } }

// Insert ROWS, a sequence of rows, each a vector or a list, at point as
// lines, as one change.
// COLUMNS is a vector of columns [CELL WIDTH ALIGN PLIST OPTIONS]: CELL the
// index in a row of the column's cell, a string, an integer or nil; WIDTH the
// columns it fills, at most 10000, a longer cell cut to end in ELLIPSIS (its
// last dots, and a `?' or `!' after one, dropped first), or nil for as many as
// it takes; ALIGN `right' or nil; PLIST the properties its text gets.
// OPTIONS, a plist, may be omitted, each of its keys off when absent:
//   :gap N        N spaces after the column, not the last (1).
//   :cut nil      a longer cell is not cut, a shorter one still padded.
//   :elide display  a cut cell keeps its whole text, the tail it cuts shown
//                 as ELLIPSIS by a `display' property; it is not padded.
//   :borrow t     a cell wider than WIDTH takes Lisp.
//   :ltr t        a cell with a strong right-to-left character takes Lisp.
//   :under PLIST  properties of the cell's text and ellipsis where the cell
//                 has not the property of its own.
//   :pad PLIST    properties of the spaces after the cell.
//   :whole PLIST  properties of everything the column spans: its padding,
//                 its cell and the spaces after it.
// A run's properties are the cell's own, its hidden tail's `display', the
// :under ones, PLIST's, :pad's, then :whole's, each put as
// `add-text-properties' puts them, then the row's.
// PROPERTIES gives the whole line of a row its own: each (PROPERTY . SOURCE),
// SOURCE an index in the row, t for the row, or a list of the value; a column
// may not give one of them.  Only the COUNT rows from index START are
// inserted, after the markers at point, as `insert', or BEFORE them.  Return
// how many were: fewer when a row takes Lisp to print (a cell of another
// type, of text that is not plain, or that an option gives to Lisp), none in
// a buffer where the change must be seen in pieces.  A text button's
// `category' is plain where its symbol gives no `display', `invisible' or
// `composition'.  A bad option is an error: a negative :gap is
// `wrong-type-argument'.
defsubr! { name = "romacs-insert-rows", gnu = "romacs:list", effect = Global,
fn romacs_insert_rows(cx, rows: Value, columns: Value; optional properties: Value, start: Value, count: Value, ellipsis: Value, before: Value) -> Step {
    let natural = |v: Value, other: i64| match v.integer_value() {
        Some(n) if n >= 0 => Ok(fixnum(n)),
        None if v == Value::NIL => Ok(fixnum(other)),
        _ => Err(Fault::Wrong("natnump", v)),
    };
    let saved = vec![rows, columns, properties, natural(start, 0)?, natural(count, Value::MAX_FIXNUM)?, ellipsis, before, Value::NIL, Value::NIL, Value::NIL];
    if !cx.takes_prepared()? { return Ok(Step::Done(fixnum(0))); }
    insert_rows(cx, saved)
}}

/// The rows as the registers ask for them, printed, or None where they can't be.
fn printed(cx: &mut Leaf<'_>, saved: &[Value]) -> std::result::Result<Option<crate::prim::leaf::PrintedRows>, Fault> {
    let Some(spec) = cx.row_spec(saved[1], saved[2], saved[5])? else { return Ok(None) };
    let number = |v: Value| v.integer_value().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| Fault::Wrong("natnump", v));
    cx.print_rows(spec, saved[0], number(saved[3])?, number(saved[4])?).map(Some)
}

fn insert_rows(cx: &mut Leaf<'_>, mut saved: Vec<Value>) -> Next {
    let none = Ok(Step::Done(fixnum(0)));
    let Some(rows) = printed(cx, &saved)?.filter(|rows| rows.rows() > 0) else { return none };
    let point = cx.point_char()?;
    let prepared = cx.prepare_change(point, point)?;
    if prepared.behind != Value::NIL || prepared.in_front != Value::NIL || prepared.overlays { return none; }
    if (prepared.before || cx.after_change_runs(false, false)?) && half_missing(cx)? {
        return install_half(cx, installed, saved);
    }
    saved[OPOINT] = fixnum(point);
    saved[OPOINT + 1] = flag(prepared.inhibited);
    if !prepared.before { return edit(cx, saved, rows); }
    // Its Lisp may change the rows: what was printed is dropped.
    let buffer = cx.current_buffer()?;
    let args = vec![buffer, fixnum(point), fixnum(point), Value::NIL, flag(prepared.undoable)];
    Ok(Step::Call { f: cx.intern("romacs--before-change"), args, then: hooked, saved })
}

fn installed(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    insert_rows(cx, saved.to_vec())
}

// A hook that made the rows unprintable here leaves nothing inserted: a caller
// that then inserts them itself runs the before hooks again.
fn hooked(cx: &mut Leaf<'_>, before: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    saved[OPOINT + 2] = found_overlays(cx, before);
    match printed(cx, &saved)?.filter(|rows| rows.rows() > 0) {
        Some(rows) if cx.takes_prepared()? => edit(cx, saved, rows),
        _ => Ok(Step::Done(fixnum(0))),
    }
}

/// The insertion of ROWS, then its after hooks when any run.
fn edit(cx: &mut Leaf<'_>, saved: Vec<Value>, rows: crate::prim::leaf::PrintedRows) -> Next {
    cx.change_deactivates_mark(saved[OPOINT + 1] != Value::NIL)?;
    let count = fixnum(rows.rows() as i64);
    cx.insert_printed(rows, saved[BEFORE] != Value::NIL)?;
    let overlays = saved[OPOINT + 2];
    if !cx.after_change_runs(overlays != Value::NIL, false)? { return Ok(Step::Done(count)); }
    let (buffer, point) = (cx.current_buffer()?, cx.point_char()?);
    let args = vec![buffer, saved[OPOINT], fixnum(point), fixnum(0), Value::NIL, Value::NIL, overlays];
    Ok(Step::Call { f: cx.intern("romacs--after-change"), args, then: done, saved: vec![count] })
}

fn done(_: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    Ok(Step::Done(saved[0]))
}

// The rows of ROWS, as `romacs-insert-rows' takes them, that the filter QUERY
// matches, in order.  QUERY is words, all of which a row must have, in fzf's
// extended syntax as its exact mode reads it: 'word matches fuzzily, ^word
// and word$ at the line's ends, !word not at all, a | b either.  A word with
// an upper-case letter respects case.  A row's line is its CELLS, a list of
// indices, with spaces between; a cell neither string nor integer is empty.
// Only COUNT rows from START are looked at.
defsubr! { name = "romacs-match-rows", gnu = "romacs:list", effect = Reads,
fn romacs_match_rows(cx, rows: Value, query: Value, cells: Value; optional start: Value, count: Value) {
    let natural = |v: Value, other: usize| match v.integer_value() {
        Some(n) => usize::try_from(n).map_err(|_| Fault::Wrong("natnump", v)),
        None if v == Value::NIL => Ok(other),
        None => Err(Fault::Wrong("natnump", v)),
    };
    let kept = cx.match_rows(rows, query, cells, natural(start, 0)?, natural(count, usize::MAX)?)?;
    Ok(super::orderless::list(cx, &kept))
}}

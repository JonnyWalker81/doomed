//! The native twin of syntax.el's `syntax-ppss-flush-cache' as a
//! before-change member (`hook_walk::twin'): the same state, written the
//! same way, decided before anything is written. It declines, for the Lisp,
//! on any value that Lisp would signal on or compare as other than fixnums,
//! and while `syntax-propertize--done' has a watcher.
use super::*;
use crate::known::Known;

type Answer<T> = std::result::Result<T, Fault>;

fn value_of(cx: &mut Leaf<'_>, name: Known) -> Answer<Option<Value>> {
    let symbol = cx.known_symbol(name);
    cx.variable_value(symbol)
}

/// What the flush will do: decided, with nothing written.
struct Planned { beg: i64, done: i64, cells: [(Value, Option<Flush>); 2] }

fn planned(cx: &mut Leaf<'_>, args: &[Value]) -> Answer<Option<Planned>> {
    let Some(beg) = args.first().and_then(|v| v.integer_value()) else { return Ok(None) };
    let Some(done) = value_of(cx, Known::SyntaxPropertizeDone)?.and_then(|v| v.integer_value()) else { return Ok(None) };
    let (Some(wide), Some(narrow)) = (value_of(cx, Known::SyntaxPpssWide)?, value_of(cx, Known::SyntaxPpssNarrow)?) else {
        return Ok(None);
    };
    if !cx.typing_variable_plain(Known::SyntaxPropertizeDone) { return Ok(None); }
    let (Some(wide_plan), Some(narrow_plan)) = (plan(cx, wide, beg), plan(cx, narrow, beg)) else { return Ok(None) };
    Ok(Some(Planned { beg, done, cells: [(wide, wide_plan), (narrow, narrow_plan)] }))
}

/// Whether the flush with ARGS runs here, decided with nothing written.
pub(super) fn ready(cx: &mut Leaf<'_>, args: &[Value]) -> Answer<bool> {
    Ok(planned(cx, args)?.is_some())
}

/// `(syntax-ppss-flush-cache BEG)': `syntax-propertize--done' down to BEG
/// unless `syntax-propertize' is running, then each cache's entries past
/// BEG dropped and its last answer forgotten when BEG precedes it.
pub(super) fn flush(cx: &mut Leaf<'_>, args: &[Value]) -> Answer<bool> {
    let Some(Planned { beg, done, cells }) = planned(cx, args)? else { return Ok(false) };
    // `syntax-propertize--in-process-p'. A `setq' of the value the
    // buffer's own binding has, which no watcher hears, changes nothing.
    let symbol = cx.known_symbol(Known::SyntaxPropertizeDone);
    if done != Value::MAX_FIXNUM && (beg < done || { let buffer = cx.current_buffer()?; !cx.has_buffer_local(symbol, buffer)? }) {
        cx.variable_set(symbol, insdel::fixnum(done.min(beg)))?;
    }
    for (cell, plan) in cells {
        let Some(Flush { last, cache, forget }) = plan else { continue };
        if forget { cx.setcar(last, Value::NIL)?; }
        cx.setcar(cell, last)?;
        cx.setcdr(cell, cache)?;
    }
    Ok(true)
}

/// What the flush does to one cache cell, (LAST . CACHE).
struct Flush {
    /// The cell's new LAST.
    last: Value,
    /// The cell's new CACHE: the entries at or before BEG.
    cache: Value,
    /// LAST's position is forgotten (its car set to nil) and LAST kept.
    forget: bool,
}

/// The flush of CELL as its `pcase' arm would make it: Some(None) for a
/// cell that is not a cons, which the arm skips; None when the Lisp would
/// signal or compare other than fixnums.
fn plan(cx: &Leaf<'_>, cell: Value, beg: i64) -> Option<Option<Flush>> {
    let Some((last, mut cache)) = cx.pair(cell) else { return Some(None) };
    let mut walked = 0;
    while let Some((entry, rest)) = list_pair(cx, cache)? {
        let (position, _) = list_pair(cx, entry)?.unwrap_or((Value::NIL, Value::NIL));
        if position.integer_value()? <= beg { break; }
        cache = rest;
        walked += 1;
        if walked > 1 << 20 { return None; }
    }
    let (head, ppss) = list_pair(cx, last)?.unwrap_or((Value::NIL, Value::NIL));
    if beg >= or_zero(head)? { return Some(Some(Flush { last, cache, forget: false })); }
    // `(syntax-ppss-toplevel-pos (cdr last))', then `(nth 3 last)'.
    let outer = match nth(cx, 9, ppss)? { Some(v) => list_pair(cx, v)?.map_or(Value::NIL, |(car, _)| car), None => Value::NIL };
    let toplevel = if outer != Value::NIL { outer } else { nth(cx, 8, ppss)?.unwrap_or(Value::NIL) };
    let bound = if toplevel != Value::NIL { toplevel } else { nth(cx, 3, last)?.unwrap_or(Value::NIL) };
    Some(Some(if beg <= or_zero(bound)? {
        Flush { last: Value::NIL, cache, forget: false }
    } else {
        Flush { last, cache, forget: true }
    }))
}

/// `(car LIST)' and `(cdr LIST)' of a list: Some(None) for nil, None for
/// what `car' signals on.
fn list_pair(cx: &Leaf<'_>, list: Value) -> Option<Option<(Value, Value)>> {
    if list == Value::NIL { return Some(None); }
    cx.pair(list).map(Some)
}

/// `(nth N LIST)': None for what `nth' signals on.
fn nth(cx: &Leaf<'_>, n: usize, mut list: Value) -> Option<Option<Value>> {
    for _ in 0..n {
        match list_pair(cx, list)? { Some((_, rest)) => list = rest, None => return Some(None) }
    }
    Some(list_pair(cx, list)?.map(|(item, _)| item))
}

/// `(or V 0)' as a fixnum: None for anything else.
fn or_zero(v: Value) -> Option<i64> {
    if v == Value::NIL { Some(0) } else { v.integer_value() }
}

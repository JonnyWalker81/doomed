//! A hook run natively, in GNU run_hook_with_args's order (eval.c:2829):
//! each member of the hook's value in turn, the default value's members at
//! a `t'. A built-in member whose definition, and its Lisp helpers', are
//! still the world's own (`romacs--written-p' nil) runs here when its
//! native twin can answer for it; a twin declines whenever the Lisp would
//! do anything at all, and every other member is called in Lisp in its
//! place. Lisp chooses (the hook's members), Rust carries out.
use super::*;
use crate::known::Known;

// A walk's registers, kept in its caller's saved registers between the
// Lisp members it calls:
//   [HOOK, TAIL, RESUME, STATE]
// TAIL is what is left of the list being walked; in the default value's
// list after a `t' (STATE `IN_DEFAULT'), RESUME is the rest of the hook's
// own list to go on with after it. A value that is one function, not a
// list of them, is TAIL with STATE whole until it is called.
pub(crate) const WIDTH: usize = 4;
const HOOK: usize = 0;
const TAIL: usize = 1;
const RESUME: usize = 2;
const STATE: usize = 3;
const OWN: Value = Value::NIL;
const IN_DEFAULT: Value = Value::TRUE;
/// STATE of a whole function not yet called.
fn whole() -> Value { super::insdel::fixnum(1) }

/// The walk of HOOK's value (run_hook_with_args), None when it is void or
/// nil.
pub(crate) fn start(cx: &mut Leaf<'_>, hook: Value) -> std::result::Result<Option<[Value; WIDTH]>, Fault> {
    let value = cx.variable_value(hook)?.unwrap_or(Value::NIL);
    if value == Value::NIL { return Ok(None); }
    // A function as the whole value: it is called as one.
    let state = if member_list(cx, value) { OWN } else { whole() };
    Ok(Some([hook, value, Value::NIL, state]))
}

/// The walk's next member to call in Lisp with ARGS, each built-in member
/// before it run by its native twin; None at the walk's end. The walk is
/// left at the member, for `past` once the call returns: as GNU's walk,
/// the next one is that cons's cdr then.
pub(crate) fn next(cx: &mut Leaf<'_>, w: &mut [Value], args: &[Value]) -> std::result::Result<Option<Value>, Fault> {
    if w[STATE] == whole() { return Ok(Some(w[TAIL])); }
    loop {
        let Some((member, rest)) = cx.pair(w[TAIL]) else {
            if w[STATE] == IN_DEFAULT {
                (w[TAIL], w[RESUME], w[STATE]) = (w[RESUME], Value::NIL, OWN);
                continue;
            }
            return Ok(None);
        };
        if member == Value::TRUE {
            // A `t' in the default list itself is skipped.
            if w[STATE] == IN_DEFAULT { w[TAIL] = rest; continue; }
            let Some(global) = super::vars::default_value(cx, w[HOOK])? else {
                return Err(Fault::VoidVariable(w[HOOK]));
            };
            if member_list(cx, global) {
                (w[RESUME], w[TAIL], w[STATE]) = (rest, global, IN_DEFAULT);
                continue;
            }
            if global != Value::NIL { return Ok(Some(global)); }
            w[TAIL] = rest;
            continue;
        }
        if !twin(cx, member, args)? { return Ok(Some(member)); }
        w[TAIL] = rest;
    }
}

/// Past the member `next` gave, once its call has returned.
pub(crate) fn past(cx: &Leaf<'_>, w: &mut [Value]) {
    if w[STATE] == whole() {
        (w[TAIL], w[STATE]) = (Value::NIL, OWN);
        return;
    }
    w[TAIL] = cx.pair(w[TAIL]).map_or(Value::NIL, |(_, rest)| rest);
}

/// Run HOOK's members with no arguments, as `run-hooks' does.
pub(crate) fn run_hook(cx: &mut Leaf<'_>, hook: Value) -> Next {
    match start(cx, hook)? {
        Some(w) => walk(cx, w.to_vec()),
        None => Ok(Step::Done(Value::NIL)),
    }
}

/// Whether VALUE is a list of members, not a lambda form called as one.
fn member_list(cx: &mut Leaf<'_>, value: Value) -> bool {
    let Some((head, _)) = cx.pair(value) else { return false };
    head != cx.known_symbol(Known::Lambda) && head != cx.known_symbol(Known::Closure)
}

fn walk(cx: &mut Leaf<'_>, mut saved: Vec<Value>) -> Next {
    match next(cx, &mut saved, &[])? {
        Some(f) => Ok(Step::Call { f, args: vec![], then: walked, saved }),
        None => Ok(Step::Done(Value::NIL)),
    }
}

fn walked(cx: &mut Leaf<'_>, _: Value, saved: &[Value]) -> Next {
    let mut saved = saved.to_vec();
    past(cx, &mut saved);
    walk(cx, saved)
}

/// A twin: run it (true when it answered for its member) and whether it
/// would answer, decided with nothing written.
type Twin = fn(&mut Leaf<'_>, &[Value]) -> std::result::Result<bool, Fault>;

/// MEMBER's native twin while it and its Lisp helpers are the world's own:
/// its run and its readiness.
fn twin_of(cx: &mut Leaf<'_>, member: Value) -> Option<(Twin, Twin)> {
    if cx.kind(member) != Kind::Symbol { return None; }
    let twins: [(Known, &[Known], Twin, Twin); 5] = [
        (Known::ElectricIndentPostSelfInsertFunction, &[Known::ElectricAfterCharPos], electric_indent_idle, electric_indent_idle),
        (Known::BlinkParenPostSelfInsertFunction, &[], blink_paren_idle, blink_paren_idle),
        (Known::ElectricPairPostSelfInsertFunction,
         &[Known::ElectricPairPsif1, Known::ElectricPairSyntaxInfo, Known::ElectricAfterCharPos, Known::UseRegionP],
         electric_pair_idle, electric_pair_idle),
        (Known::ElectricPairOpenNewlineBetweenPairsPsif, &[], open_newline_idle, open_newline_idle),
        (Known::SyntaxPpssFlushCache, &[Known::SyntaxPropertizeInProcessP, Known::SyntaxPpssToplevelPos],
         super::ppss_flush::flush, super::ppss_flush::ready),
    ];
    let (name, helpers, run, ready) = twins.into_iter().find(|&(name, ..)| member == cx.known_symbol(name))?;
    std::iter::once(&name).chain(helpers.iter()).all(|&symbol| cx.typing_function_own(symbol)).then_some((run, ready))
}

/// Whether MEMBER's native twin answered for it: true when the member, as
/// its Lisp would, does nothing now, or did what its Lisp does.
fn twin(cx: &mut Leaf<'_>, member: Value, args: &[Value]) -> std::result::Result<bool, Fault> {
    match twin_of(cx, member) {
        Some((run, _)) => run(cx, args),
        None => Ok(false),
    }
}

/// The twins of a hook's members, in order, when every member has one.
pub(crate) struct Twins { runs: [Option<(Twin, Twin)>; 4], count: usize }

/// The twins that run HOOK's members, VALUE its value, when every member
/// has one (at most four): None when some member is Lisp's.
pub(crate) fn twins_of(cx: &mut Leaf<'_>, hook: Value, value: Value) -> std::result::Result<Option<Twins>, Fault> {
    let mut twins = Twins { runs: [None; 4], count: 0 };
    if value == Value::NIL { return Ok(Some(twins)); }
    if !member_list(cx, value) { return Ok(None); }
    let (mut tail, mut resume, mut in_default) = (value, Value::NIL, false);
    for _ in 0..64 {
        let Some((member, rest)) = cx.pair(tail) else {
            if !in_default { return Ok((tail == Value::NIL).then_some(twins)); }
            (tail, in_default) = (resume, false);
            continue;
        };
        tail = rest;
        if member == Value::TRUE {
            if in_default { continue; }
            let Some(global) = super::vars::default_value(cx, hook)? else { return Ok(None) };
            if member_list(cx, global) {
                (resume, tail, in_default) = (rest, global, true);
            } else if global != Value::NIL {
                return Ok(None);
            }
            continue;
        }
        let (Some(twin), true) = (twin_of(cx, member), twins.count < twins.runs.len()) else { return Ok(None) };
        twins.runs[twins.count] = Some(twin);
        twins.count += 1;
    }
    Ok(None)
}

impl Twins {
    /// Run each twin with ARGS, once each was ready, decided with nothing
    /// written (a single twin decides as it runs): false, with nothing
    /// done, when one would leave its member to Lisp.
    pub(crate) fn run(&self, cx: &mut Leaf<'_>, args: &[Value]) -> std::result::Result<bool, Fault> {
        let runs = &self.runs[..self.count];
        if runs.len() > 1 {
            for &(_, ready) in runs.iter().flatten() {
                if !ready(cx, args)? { return Ok(false); }
            }
        }
        for &(run, _) in runs.iter().flatten() {
            if !run(cx, args)? { return Ok(false); }
        }
        Ok(true)
    }
}

fn value_of(cx: &mut Leaf<'_>, name: Known) -> std::result::Result<Option<Value>, Fault> {
    let symbol = cx.known_symbol(name);
    cx.variable_value(symbol)
}

/// `memq' of ITEM in LIST: None for a list too long or not proper.
fn memq(cx: &Leaf<'_>, item: Value, mut list: Value) -> Option<bool> {
    for _ in 0..4096 {
        if list == Value::NIL { return Some(false); }
        let (head, rest) = cx.pair(list)?;
        if head == item { return Some(true); }
        list = rest;
    }
    None
}

/// electric.el `electric-indent-post-self-insert-function' indents only
/// with the mode on and an indenting answer: from
/// `electric-indent-functions' (none here) or the character's membership
/// of `electric-indent-chars'.
fn electric_indent_idle(cx: &mut Leaf<'_>, _: &[Value]) -> std::result::Result<bool, Fault> {
    let Some(mode) = value_of(cx, Known::ElectricIndentMode)? else { return Ok(false) };
    if mode == Value::NIL { return Ok(true); }
    let (Some(functions), Some(event), Some(chars)) = (
        value_of(cx, Known::ElectricIndentFunctions)?,
        value_of(cx, Known::LastCommandEvent)?,
        value_of(cx, Known::ElectricIndentChars)?,
    ) else { return Ok(false) };
    if functions != Value::NIL { return Ok(false); }
    Ok(memq(cx, event, chars) == Some(false))
}

/// simple.el `blink-paren-post-self-insert-function' blinks only after a
/// character of close or paired-delimiter syntax.
fn blink_paren_idle(cx: &mut Leaf<'_>, _: &[Value]) -> std::result::Result<bool, Fault> {
    let Some(event) = value_of(cx, Known::LastCommandEvent)? else { return Ok(false) };
    if !is_character(event) { return Ok(false); }
    let syntax = cx.char_syntax(event)?.integer_value();
    Ok(!matches!(syntax, Some(c) if c == ')' as i64 || c == '$' as i64))
}

/// elec-pair.el `electric-pair-post-self-insert-function' pairs, skips or
/// wraps only where `electric-pair-syntax-info' answers: never for a
/// character of no delimiter syntax in either table, in no pair of
/// `electric-pair-pairs' or `electric-pair-text-pairs'.
fn electric_pair_idle(cx: &mut Leaf<'_>, _: &[Value]) -> std::result::Result<bool, Fault> {
    let Some(event) = value_of(cx, Known::LastCommandEvent)? else { return Ok(false) };
    if !is_character(event) { return Ok(false); }
    let delimiter = |c: Option<i64>| matches!(c, Some(c) if [b'"', b'(', b')', b'$'].iter().any(|&d| c == d as i64));
    if delimiter(cx.char_syntax(event)?.integer_value()) { return Ok(false); }
    let Some(text_table) = value_of(cx, Known::ElectricPairTextSyntaxTable)? else { return Ok(false) };
    if !matches!(cx.kind(text_table), Kind::CharTable | Kind::SyntaxTable)
        || cx.char_table_subtype(text_table)? != cx.known_symbol(Known::SyntaxTable) {
        return Ok(false);
    }
    if delimiter(cx.char_syntax_with(text_table, event)?.integer_value()) { return Ok(false); }
    for name in [Known::ElectricPairPairs, Known::ElectricPairTextPairs] {
        let Some(mut pairs) = value_of(cx, name)? else { return Ok(false) };
        let mut proper = false;
        for _ in 0..4096 {
            if pairs == Value::NIL { proper = true; break; }
            let Some((pair, rest)) = cx.pair(pairs) else { break };
            let Some((open, close)) = cx.pair(pair) else { return Ok(false) };
            if open == event || close == event || matches!(cx.kind(open), Kind::String | Kind::Bytes) { return Ok(false); }
            pairs = rest;
        }
        if !proper { return Ok(false); }
    }
    Ok(true)
}

/// elec-pair.el `electric-pair-open-newline-between-pairs-psif' acts only
/// on a newline, with the option on (t or nil here; a function is Lisp's).
fn open_newline_idle(cx: &mut Leaf<'_>, _: &[Value]) -> std::result::Result<bool, Fault> {
    let Some(option) = value_of(cx, Known::ElectricPairOpenNewlineBetweenPairs)? else { return Ok(false) };
    if option == Value::NIL { return Ok(true); }
    if option != Value::TRUE { return Ok(false); }
    let Some(event) = value_of(cx, Known::LastCommandEvent)? else { return Ok(false) };
    Ok(event.integer_value() != Some('\n' as i64))
}

fn is_character(v: Value) -> bool {
    v.integer_value().is_some_and(|c| (0..=crate::lstring::MAX_CHAR as i64).contains(&c))
}

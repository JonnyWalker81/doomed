//! The host turns' buffer claims and fallback blocks seen from Lisp
//! (`crate::turn_claims`, `crate::owner_turn`). Not in GNU.
use crate::Value;

// An alist of (SITE . N), SITE interned, in site order.
fn site_counts(cx: &mut crate::prim::Leaf<'_>, counts: Vec<(&'static str, u64)>) -> std::result::Result<Value, crate::prim::Fault> {
    let mut list = Value::NIL;
    for (site, n) in counts.into_iter().rev() {
        let site = cx.intern(site);
        let n = Value::integer(i64::try_from(n).unwrap_or(i64::MAX)).map_err(crate::prim::Fault::Error)?;
        let pair = cx.cons(site, n);
        list = cx.cons(pair, list);
    }
    Ok(list)
}

// (romacs-turn-blocks): the waits a host turn blocked on in place, where it
// could not park, as an alist of (SITE . N): `read' and `read-timed' (a
// prompt, a prefix key, `sit-for'), `call-process', `process', `browser',
// `minibuffer' and `window-excursion' (`Vm::turn_blocks_at'). With TAKE,
// the running turn's since it last took them, which it takes (a usage log
// charges them to the command ending).
defsubr! { name = "romacs-turn-blocks", gnu = "romacs:turns", effect = Global,
fn turn_blocks(cx; optional take: Value) {
    let counts = if take == Value::NIL { cx.vm_mut().turn_blocks() } else { cx.vm_mut().take_turn_blocks() };
    site_counts(cx, counts)
}}

// (romacs-turn-buried): the waiting turns a fallback block kept from
// resuming after their wait ended, as (COUNT TOTAL LONGEST), the times in
// seconds from ready to resumed.
defsubr! { name = "romacs-turn-buried", gnu = "romacs:turns", effect = Reads,
fn turn_buried(cx) {
    let (count, total, longest) = cx.vm_mut().turns_buried();
    let count = Value::integer(i64::try_from(count).unwrap_or(i64::MAX)).map_err(crate::prim::Fault::Error)?;
    let total = cx.float(total.as_secs_f64());
    let longest = cx.float(longest.as_secs_f64());
    Ok(cx.vm_mut().list_value(&[count, total, longest]))
}}

// (romacs-turn-claim-throughs): the writes into a buffer another turn
// held that went through rather than waiting, as an alist of (SITE . N),
// SITE a symbol: `text' or `point'.
defsubr! { name = "romacs-turn-claim-throughs", gnu = "romacs:turns", effect = Reads,
fn turn_claim_throughs(cx) {
    let counts = cx.vm_mut().claim_throughs();
    site_counts(cx, counts)
}}

// (romacs--release-claim BUFFER): the running turn's claim on BUFFER ends
// here, handed to the turn queued first for it. A minibuffer's, as its read
// exits (lisp/vm/minibuf.el): the next read reuses that buffer, and a turn
// parked after its prompt would otherwise hold every later prompt.
defsubr! { name = "romacs--release-claim", gnu = "romacs:turns", effect = Global,
fn release_claim(cx, buffer: Value) {
    if let Some(index) = buffer.index(0).ok().and_then(|index| index.checked_sub(1)) {
        cx.vm_mut().claims_release_buffer(index);
    }
    Ok(Value::NIL)
}}

// (romacs-turn-waits): the turns the host has parked, as an alist of
// (ID . WAIT), WAIT the buffer whose claim the turn waits for, else `poll'.
defsubr! { name = "romacs-turn-waits", gnu = "romacs:turns", effect = Reads,
fn turn_waits(cx) {
    let waits = cx.vm_mut().turn_waits();
    let mut list = Value::NIL;
    for (id, buffer) in waits.into_iter().rev() {
        let id = Value::integer(i64::try_from(id).unwrap_or(i64::MAX)).map_err(crate::prim::Fault::Error)?;
        let wait = match buffer { Some(buffer) => buffer, None => cx.intern("poll") };
        let pair = cx.cons(id, wait);
        list = cx.cons(pair, list);
    }
    Ok(list)
}}

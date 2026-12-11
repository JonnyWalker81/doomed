//! Explicit collection is an engine request, never a collecting leaf.
use super::*;

defsubr! { name = "garbage-collect", gnu = "alloc.c:6030", effect = Global,
fn garbage_collect(_cx) -> Step {
    Ok(Step::Collect)
}}

// The command loop's idle collection in a wait inside Lisp (a prompt's,
// lisp/vm/keyboard.el): as `garbage-collect', without its statistics, and
// abandoned with nothing collected if a key press arrives while it is still
// marking. t when it collected.
defsubr! { name = "romacs--collect-idle", gnu = "keyboard.c:2880", effect = Global,
fn collect_idle(_cx) -> Step {
    Ok(Step::CollectIdle)
}}

// A safe point for a collection's work (VM2-GC-FINALIZER): what an engine's
// poll does, now: collect if due (where a job past its memory budget ends),
// the aftermath collections left pending (finalizers, `post-gc-hook') where
// the gate allows, a quit. Waits for input and a job's end call it.
defsubr! { name = "romacs--safepoint", gnu = "alloc.c:5806", effect = Global,
fn safepoint(_cx) -> Step {
    Ok(Step::Safepoint)
}}

defsubr! { name = "garbage-collect-maybe", gnu = "alloc.c:6110", effect = Global,
fn garbage_collect_maybe(cx, factor: Value) -> Step {
    let factor = factor.integer_value().filter(|n| *n >= 0).ok_or_else(|| Fault::Wrong("wholenump", factor))?;
    let (allocated, budget) = cx.collection_budget();
    if factor >= 1 && allocated > budget / factor as f64 {
        // The collector itself, as GNU calls it: no advice or redefinition.
        let collect = crate::prim::subr_named("garbage-collect").expect("garbage-collect subr");
        return Ok(Step::Call { f: collect, args: vec![], then: collected, saved: vec![] });
    }
    Ok(Step::Done(Value::NIL))
}}

// How far the next automatic collection is along, 1 being due
// (`Vm::collection_share'): for the command loop's idle collection, which
// the host makes at a request boundary, where request code retires. With
// OBJECTS, how far the objects allocated are alone: all a collection made
// inside Lisp (a prompt's wait) can reclaim, request code retiring only
// outside it.
defsubr! { name = "romacs--collection-share", gnu = "alloc.c:6110", effect = Global,
fn collection_share(cx; optional objects: Value) {
    let share = if objects == Value::NIL {
        cx.collection_share()
    } else {
        let (allocated, budget) = cx.collection_budget();
        allocated / budget
    };
    Ok(cx.float(share))
}}

/// `garbage-collect-maybe' after the collection it asked for.
fn collected(_: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next {
    Ok(Step::Done(Value::TRUE))
}

// The collections since the last call, for the usage log: (DROPPED RECORD...),
// each RECORD (KIND MS MET COMMAND T OBJECTS BYTES LATE) (`Vm::take_collections`).
defsubr! { name = "romacs--take-collections", gnu = "alloc.c:6004", effect = Global,
fn take_collections(cx) {
    Ok(cx.take_collections())
}}

// Where the last completed collection's time went: ((PHASE . SECONDS)...), the
// phases in order, then (marked CONSES CLOSURES CELLS OBJECTS) and (entries
// ...), what it kept of what it found, then (image ...), the restored world
// image's entries, and (remembered ...), those of them the last full read
// (`Vm::gc_phases'). `gc-elapsed' holds the total.
defsubr! { name = "romacs--gc-phases", gnu = "alloc.c:6004", effect = Global,
fn gc_phases(cx) {
    Ok(cx.gc_phases())
}}

// Every suspended engine's running activation, oldest first: ((ENGINE running
// FUNCTION FILE START)...), FUNCTION its code's number (nil in a continuation,
// which runs no function's code), FILE and START where its registers are. The
// engine that calls this is not suspended, so it sees those beneath it. The
// frames each engine saved below its running activation are not listed: they
// are the mutator's frame stack (`backtrace-frames` names their calls).
defsubr! { name = "romacs--suspended-activations", gnu = "romacs:gc", effect = Global,
fn suspended_activations(cx) {
    Ok(cx.suspended_activations())
}}

defsubr! { name = "make-finalizer", gnu = "alloc.c:3978", effect = Global,
fn make_finalizer(cx, function: Value) {
    if !super::vars::function_p(cx, function)? { return Err(Fault::Wrong("functionp", function)); }
    Ok(cx.make_finalizer(function))
}}

// The function of the oldest finalizer a collection found unreachable, or
// nil, for `romacs--run-finalizers' (lisp/vm/prelude.el).
defsubr! { name = "romacs--take-doomed-finalizer", gnu = "alloc.c:3960", effect = Global,
fn take_doomed_finalizer(cx) {
    Ok(cx.take_doomed_finalizer())
}}

// Whether a collection ended since the last ask, for
// `romacs--run-finalizers', which then owns its `post-gc-hook'; asking
// takes it.
defsubr! { name = "romacs--take-post-gc", gnu = "alloc.c:6022", effect = Global,
fn take_post_gc(cx) {
    Ok(if cx.take_post_gc() { Value::TRUE } else { Value::NIL })
}}

/// A plist of ROWS, each key the keyword of its name.
fn plist(cx: &mut Leaf<'_>, rows: &[(&str, Value)]) -> Value {
    rows.iter().rev().fold(Value::NIL, |tail, &(key, value)| {
        let key = cx.intern(&format!(":{key}"));
        let tail = cx.cons(value, tail);
        cx.cons(key, tail)
    })
}

// Where the process's heap bytes are: a plist of the production
// allocator's :platform-allocated and :platform-resident bytes
// (`romacs_allocator::stats`, 0 where it keeps none), the arenas' :used,
// :small-free, :slab-rest, :runs-kept, :runs-released and :above-top bytes
// (`world::arena::census`) and :classes, an alist of block size to free
// bytes; nil when the heap is the system allocator's. A process that asked
// for the file heap (`ROMACS_HEAP_FILE`) has :heap-file too: its counts
// (`romacs_allocator::file_heap::Stats`; :readers is t once a forked child
// went untracked; :outside is the bytes taken outside its range once that
// had no room), or a string saying why it was refused.
defsubr! { name = "romacs--arena-census", gnu = "alloc.c:7154", effect = Global,
fn arena_census(cx) {
    let Some(c) = crate::world::arena::census() else { return Ok(Value::NIL) };
    let int = |n: usize| Value::integer(n as i64).expect("byte count fits fixnum");
    let classes = c.classes.iter().rev().fold(Value::NIL, |tail, &(size, free)| {
        let row = cx.cons(int(size), int(free));
        cx.cons(row, tail)
    });
    let (allocated, resident) = romacs_allocator::stats().unwrap_or((0, 0));
    let rows = [("platform-allocated", int(allocated)), ("platform-resident", int(resident)), ("used", int(c.used)),
        ("small-free", int(c.small_free)), ("slab-rest", int(c.slab_rest)), ("runs-kept", int(c.runs_kept)),
        ("runs-released", int(c.runs_released)), ("above-top", int(c.above_top)), ("classes", classes)];
    let heap_file = match crate::world::arena::heap_file() {
        None => return Ok(plist(cx, &rows)),
        Some(Err(refused)) => cx.string(&format!("{refused:?}")),
        Some(Ok(s)) => {
            let count = |n: u64| int(usize::try_from(n).unwrap_or(usize::MAX));
            let readers = if s.readers == usize::MAX { Value::TRUE } else { int(s.readers) };
            plist(cx, &[("mapped", int(s.mapped)), ("folds", count(s.folds)), ("folded-pages", count(s.folded_pages)),
                ("punched", count(s.punched)), ("kept", count(s.kept)), ("readers", readers), ("lazy-forks", count(s.lazy_forks)),
                ("plain-forks", count(s.plain_forks)), ("failed-folds", count(s.failed_folds)), ("outside", count(s.outside))])
        }
    };
    let mut all = rows.to_vec();
    all.push(("heap-file", heap_file));
    Ok(plist(cx, &all))
}}

// Copy the pages written since the last fold into the heap file
// (`romacs_allocator::file_heap::fold`), so that the next fork by this
// thread copies almost nothing: for an idle moment. (PAGES . RUNS) folded,
// or nil when nothing was (no file heap, or a forked child still reads the file).
defsubr! { name = "romacs--heap-file-fold", gnu = "alloc.c:7154", effect = Global,
fn heap_file_fold(cx) {
    Ok(match romacs_allocator::file_heap::fold() {
        Some(fold) => {
            let int = |n: usize| Value::integer(i64::try_from(n).unwrap_or(i64::MAX)).expect("a page count fits a fixnum");
            cx.cons(int(fold.pages), int(fold.runs))
        }
        None => Value::NIL,
    })
}}

// The GNU/Linux sysinfo branch, in KiB; a handler for `default-directory'
// answers for a remote host.
defsubr! { name = "memory-info", gnu = "alloc.c:7154", effect = Global,
fn memory_info(cx) -> Step {
    let directory = super::fileio::var(cx, "default-directory")?;
    if let Some(call) = super::fileio::handler(cx, directory, "memory-info", vec![])? { return call; }
    let Some(info) = crate::host::memory_info() else { return Ok(Step::Done(Value::NIL)) };
    let list = info.iter().rev().fold(Value::NIL, |list, bytes| {
        let kib = cx.bigint((bytes / 1024).into());
        cx.cons(kib, list)
    });
    Ok(Step::Done(list))
}}

// Each counter wraps past the largest fixnum, as GNU's doc says, and
// collection never lowers one.
defsubr! { name = "memory-use-counts", gnu = "alloc.c:7212", effect = Reads,
fn memory_use_counts(cx) {
    let counters = cx.consed().map(|n| Value::fixnum((n & Value::MAX_FIXNUM as u64) as i64).unwrap());
    Ok(counters.iter().rev().fold(Value::NIL, |list, &n| cx.cons(n, list)))
}}

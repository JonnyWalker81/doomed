//! The evaluator's blocking host calls, metered: each call a HOST(block)
//! site makes through [`blocking`] on the evaluator's thread (the one that
//! answers inspections, `inspect_watch`) is counted and timed, and the one
//! in progress is kept where the stall watchdog's thread can read it.  So
//! a span of main-VM work that waited says on what, and for how long: a
//! process wait, a file read, a name lookup.  A call on any other thread
//! (a worker VM, a reaper) runs unmetered, as does one inside another.
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// A blocking host call in progress on the evaluator's thread: its API and
/// class as its HOST comment names them, when it began, and the span of
/// work it began in ([`set_span`]'s stamp; 0, none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blocking {
    pub api: &'static str,
    pub class: &'static str,
    pub since: Instant,
    pub span: u64,
}

/// The evaluator's blocking calls that ended, and the nanoseconds they took.
static CALLS: AtomicU64 = AtomicU64::new(0);
static NANOS: AtomicU64 = AtomicU64::new(0);
/// The call in progress, while one is.
static NOW: Mutex<Option<Blocking>> = Mutex::new(None);
/// The evaluator's span of work now, as its watchdog stamps it (0: none).
static SPAN: AtomicU64 = AtomicU64::new(0);

/// The evaluator's span of work is now STAMP (0: it waits, in none): a
/// call it begins says so, and a stall names only its own span's calls.
// HOST(pure): updates this process's blocking-call span meter: no host access
pub fn set_span(stamp: u64) {
    SPAN.store(stamp, Relaxed);
}

/// The evaluator's current span stamp (`0` between spans).
#[must_use]
pub(super) fn current_span() -> u64 {
    SPAN.load(Relaxed)
}

/// The evaluator's ended calls of one API and class: how many, and the
/// nanoseconds they took together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tally {
    pub api: &'static str,
    pub class: &'static str,
    pub calls: u64,
    pub nanos: u64,
}

/// What a tally of the evaluator's calls by API and class counts from: the
/// start of its span of work, or the last take of the usage log's records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Since {
    Span,
    Take,
}

/// The tallies by API and class, since the span began and since the take.
static BY: Mutex<[Vec<Tally>; 2]> = Mutex::new([Vec::new(), Vec::new()]);

fn by_slot() -> std::sync::MutexGuard<'static, [Vec<Tally>; 2]> {
    BY.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// API and CLASS's call of NANOS added to TALLIES.
fn add(tallies: &mut Vec<Tally>, api: &'static str, class: &'static str, nanos: u64) {
    match tallies.iter_mut().find(|t| t.api == api && t.class == class) {
        Some(tally) => {
            tally.calls += 1;
            tally.nanos = tally.nanos.saturating_add(nanos);
        }
        None => tallies.push(Tally { api, class, calls: 1, nanos }),
    }
}

/// The evaluator's ended calls by API and class since SINCE, emptied: the
/// next count starts now.  A meter, read on any thread.
// HOST(pure): drains this process's blocking-call tallies: no host access
#[must_use]
pub fn take_blocked_by(since: Since) -> Vec<Tally> {
    std::mem::take(&mut by_slot()[since as usize])
}

fn now_slot() -> std::sync::MutexGuard<'static, Option<Blocking>> {
    NOW.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether the calling thread is the evaluator the stall watchdog watches
/// (`inspect_watch`): the one inspections are answered on.  Never in a
/// forked child, where the watchdog's thread is not (and a lock it held at
/// the fork stays held).
pub(super) fn evaluator_here() -> bool {
    #[cfg(test)]
    if tests::EVALUATOR.get() { return true; }
    super::inspect::is_watched_evaluator()
}

/// CALL, a host call of API that may block (CLASS, as its HOST comment
/// says), counted and timed when the evaluator's thread makes it.
// HOST(pure): meters CALL on the evaluator thread; CALL itself carries its own class
pub fn blocking<T>(api: &'static str, class: &'static str, call: impl FnOnce() -> T) -> T {
    metered(evaluator_here(), api, class, call)
}

/// CALL, metered as API and CLASS when EVALUATOR (`blocking`).
fn metered<T>(evaluator: bool, api: &'static str, class: &'static str, call: impl FnOnce() -> T) -> T {
    if !evaluator {
        return call();
    }
    let since = Instant::now();
    {
        let mut slot = now_slot();
        if slot.is_some() {
            drop(slot);
            return call();
        }
        *slot = Some(Blocking { api, class, since, span: SPAN.load(Relaxed) });
    }
    let _ended = Ended { api, class, since };
    call()
}

/// A metered call's end, however it ends (a panic too): its slot emptied,
/// it counted and timed, in all and under its API and class.
struct Ended {
    api: &'static str,
    class: &'static str,
    since: Instant,
}

impl Drop for Ended {
    // HOST(pure): closes a metered blocking-call span in process memory: no host access
    fn drop(&mut self) {
        #[cfg(test)]
        if let Some(teardown) = tests::TEARDOWN.get() { teardown(); }
        *now_slot() = None;
        let nanos = u64::try_from(self.since.elapsed().as_nanos()).unwrap_or(u64::MAX);
        CALLS.fetch_add(1, Relaxed);
        NANOS.fetch_add(nanos, Relaxed);
        for tallies in by_slot().iter_mut() { add(tallies, self.api, self.class, nanos); }
    }
}

/// The evaluator's blocking calls so far, ended ones: how many, and how
/// long they took together.  A meter, read on any thread.
// HOST(pure): reads this process's blocking-call counters: no host access
#[must_use]
pub fn blocked() -> (u64, Duration) {
    (CALLS.load(Relaxed), Duration::from_nanos(NANOS.load(Relaxed)))
}

/// The evaluator's blocking call in progress, if any.
// HOST(pure): reads this process's active blocking-call slot: no host access
#[must_use]
pub fn blocking_now() -> Option<Blocking> {
    *now_slot()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// This test thread is the evaluator, metered (`as_evaluator`).
        pub(super) static EVALUATOR: Cell<bool> = const { Cell::new(false) };
        /// What a metered call's end runs first on this test thread.
        pub(super) static TEARDOWN: Cell<Option<fn()>> = const { Cell::new(None) };
    }

    /// BODY run as the evaluator, its metered calls ending in TEARDOWN
    /// first: this thread alone, no other test's, the slot its own.
    pub(crate) fn as_evaluator<T>(teardown: Option<fn()>, body: impl FnOnce() -> T) -> T {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        EVALUATOR.set(true);
        TEARDOWN.set(teardown);
        let result = body();
        EVALUATOR.set(false);
        TEARDOWN.set(None);
        result
    }

    /// One test at a time: the slot is the process's.  An evaluator in
    /// another test can add to the counts, or fill the slot between ours.
    static TURN: Mutex<()> = Mutex::new(());

    #[test]
    fn the_evaluators_call_is_seen_while_it_runs_and_counted_after() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (calls, time) = blocked();
        let seen = metered(true, "waitpid", "block", || {
            std::thread::sleep(Duration::from_millis(20));
            std::thread::spawn(blocking_now).join().unwrap()
        });
        let seen = seen.expect("the call in progress is seen from another thread");
        assert_eq!((seen.api, seen.class), ("waitpid", "block"));
        assert!(blocking_now().is_none_or(|now| now.since != seen.since), "not in progress once it returned");
        let (after, spent) = blocked();
        assert!(after > calls, "counted");
        assert!(spent - time >= Duration::from_millis(20), "timed: {:?}", spent - time);
    }

    #[test]
    fn calls_are_tallied_by_api_and_class_until_taken() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Both counts begin empty, whatever another test left in them.
        let _ = (take_blocked_by(Since::Span), take_blocked_by(Since::Take));
        metered(true, "test-waitpid", "block", || std::thread::sleep(Duration::from_millis(5)));
        metered(true, "test-waitpid", "block", || ());
        metered(true, "test-read", "block", || ());
        let mine = |since| take_blocked_by(since).into_iter().filter(|t| t.api.starts_with("test-")).collect::<Vec<_>>();
        let span = mine(Since::Span);
        assert_eq!(span.iter().map(|t| (t.api, t.calls)).collect::<Vec<_>>(), [("test-waitpid", 2), ("test-read", 1)]);
        assert!(span[0].nanos >= 5_000_000, "timed: {}", span[0].nanos);
        assert!(mine(Since::Span).is_empty(), "taken: the next count starts empty");
        assert_eq!(mine(Since::Take).len(), 2, "the other count is its own");
    }

    #[test]
    fn a_call_inside_one_and_another_threads_are_not_metered() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = metered(true, "read-file", "block", || metered(true, "open", "block", blocking_now));
        assert_eq!(inner.map(|b| b.api), Some("read-file"), "the outer call stays the one in progress");
        assert!(metered(false, "poll", "block", blocking_now).is_none_or(|now| now.api != "poll"), "a worker's call is not metered");
    }

    #[test]
    fn a_call_says_the_span_it_began_in() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set_span(41);
        let seen = metered(true, "test-span", "block", || {
            set_span(0);
            blocking_now()
        });
        assert_eq!(seen.map(|b| b.span), Some(41), "the span it began in, not the one now");
        assert_eq!(metered(true, "test-span", "block", blocking_now).map(|b| b.span), Some(0), "begun in none");
    }

    #[test]
    fn a_call_that_panics_still_ends() {
        let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let ended = std::panic::catch_unwind(|| metered(true, "test-panics", "block", || panic!("a failed call")));
        assert!(ended.is_err());
        assert!(blocking_now().is_none_or(|now| now.api != "test-panics"), "its slot emptied");
    }
}

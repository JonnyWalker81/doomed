//! Per-thread host hooks the matcher polls.
//!
//! GNU's matcher polls `maybe_quit` at its backtrack sites (regex-emacs.c,
//! `re_match_2_internal`'s `fail:` label) so `C-g` aborts a pathological
//! match.  The quit flag belongs to the host's evaluator, not to any text the
//! engine reads, so it is a hook rather than a trait method: each thread that
//! runs host code installs its probe once (romacs-core does so whenever it
//! activates an evaluator's thread locals), and a thread with no probe never
//! quits.
//!
//! The probe is a plain `fn` reading the host's own thread-local flag; it must
//! not run Lisp or touch any heap, since it is called mid-match.

use std::cell::Cell;

thread_local! {
    static QUIT_PROBE: Cell<Option<fn() -> bool>> = const { Cell::new(None) };
    /// Polls left before the next reads the probe (`quit_pending`), or
    /// `QUIT_SEEN` once it answered.
    static QUIT_SKIP: Cell<u32> = const { Cell::new(0) };
}

/// The probe answered a quit: every later poll of the search answers it,
/// so each candidate fails, as GNU's maybe_quit leaves the whole search.
const QUIT_SEEN: u32 = u32::MAX;

/// One poll in this many reads the probe: a backtracking match polls at
/// every failure, where GNU's maybe_quit tests a flag, and the host's probe
/// costs more than that. A `C-g` still stops a match within as many
/// failures.
const QUIT_POLL_INTERVAL: u32 = 32;

/// Install `probe` as this thread's quit poll, returning the one it replaces.
pub fn set_quit_probe(probe: Option<fn() -> bool>) -> Option<fn() -> bool> {
    QUIT_PROBE.with(|slot| slot.replace(probe))
}

/// Whether the host has a quit pending on this thread.  `false` when no probe
/// is installed.
#[inline]
pub fn quit_pending() -> bool {
    let skip = QUIT_SKIP.with(Cell::get);
    if skip == QUIT_SEEN {
        return true;
    }
    if skip != 0 {
        QUIT_SKIP.with(|left| left.set(skip - 1));
        return false;
    }
    let quit = QUIT_PROBE.with(Cell::get).is_some_and(|probe| probe());
    QUIT_SKIP.with(|left| left.set(if quit { QUIT_SEEN } else { QUIT_POLL_INTERVAL - 1 }));
    quit
}

/// A search begins: its first poll reads the probe, and no quit is seen.
#[inline]
pub(crate) fn rearm_quit_poll() {
    QUIT_SKIP.with(|left| left.set(0));
}

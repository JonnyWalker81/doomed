//! What redisplay did, counted (`romacs--display-stats`): the cycles the
//! evaluator ran, the instructions and conses spent inside them, the
//! windows a snapshot reused or rebuilt, the bands it expanded, what this
//! evaluator asked of the layout host besides a paint's own layout, and
//! the frames it submitted, and what the layout engine on its thread did
//! (display lines laid out and served from its cache, rows wrapped, rows
//! of an earlier version of a line kept). Plain counters, always on: a cycle pays two
//! reads of the thread's instruction counter for them, which the first
//! cycle opens (a pinned event: the thread has one hardware counter fewer
//! for a profiler); the reads are no host calls of the session's
//! (`host::instruction_count`), and what `romacs--display-stats` hands to
//! Lisp of them is one.
//!
//! A cycle is what the host brackets with `Vm::redisplay_begin` and
//! `Vm::redisplay_done`: the frame's freeze, its comparison with the frame
//! on screen, and the layout, submission and layout application of a frame
//! that changed. Only the cycles, their instructions and their conses are
//! the bracket's; every other count is taken where the work is done, in a
//! cycle or outside one (a snapshot a test takes, a layout
//! `window-text-pixel-size` asks). A cycle that fails keeps its bracket
//! open, and the next begin starts over. A cycle begun inside another
//! (Lisp a redisplay runs reading input) takes the bracket: it is counted,
//! and the outer one is not.
use crate::{Result, Value, Vm};

/// The counts `romacs--display-stats` reports, in order: the VM's own,
/// then from HOST on the host calls its thread keeps.
const NAMES: [&str; COUNTS] = ["cycles", "instructions", "conses", "windows-visited", "windows-reused", "windows-rebuilt",
    "band-expansions", "band-evals", "check-mismatches", "window-texts", "window-text-bytes",
    "trigger-checks", "trigger-stale", "trigger-instructions", "trigger-empty-instructions", "trigger-misses",
    "band-pieces-reused", "pane-headers-built",
    "layouts", "measures", "frames-submitted",
    "lines-laid", "lines-served", "rows-wrapped", "rows-reused"];
const COUNTS: usize = 25;
const INSTRUCTIONS: usize = 1;
/// The trigger's instruction counts: host results, as INSTRUCTIONS is.
const TRIGGER_INSTRUCTIONS: [usize; 2] = [13, 14];
const HOST: usize = 18;
const HOST_CALLS: [&str; COUNTS - HOST] = ["layout.query", "layout.measure", "sender.submit_scene",
    "layout.lines-laid", "layout.lines-served", "layout.rows-wrapped", "layout.rows-reused"];

thread_local! {
    /// The thread's HOST_CALLS at the last reset. It is kept with the
    /// thread, as the counts are: a session image restored into another
    /// process meets counts that started over, and a base to match.
    static HOST_BASE: std::cell::Cell<[u64; COUNTS - HOST]> = const { std::cell::Cell::new([0; COUNTS - HOST]) };
}

/// The parts of a window's redisplay whose time `phase_times` reports
/// (not in GNU): a host's per-paint budget.
#[derive(Clone, Copy)]
pub enum Phase {
    /// Keeping point visible, from the window's old start.
    Visibility,
    /// Fontifying what the window shows, the Lisp it calls included.
    Fontify,
    /// Expanding the mode and header lines.
    Bands,
    /// Converting the window's text for its publication.
    Text,
    /// Answering a window from its last publication (`reuse_shown`).
    Reuse,
}
const PHASES: usize = 5;
/// Each phase's name, in `Phase` order.
pub const PHASE_NAMES: [&str; PHASES] = ["visibility", "fontify", "bands", "text", "reuse"];

thread_local! {
    static PHASE_TIME: std::cell::Cell<[std::time::Duration; PHASES]> = const { std::cell::Cell::new([std::time::Duration::ZERO; PHASES]) };
    static PHASE_DEPTH: std::cell::Cell<[u32; PHASES]> = const { std::cell::Cell::new([0; PHASES]) };
}

/// Time F under PHASE; a phase inside itself counts once.
pub(crate) fn timed<T>(phase: Phase, f: impl FnOnce() -> T) -> T {
    let i = phase as usize;
    let mut depth = PHASE_DEPTH.get();
    depth[i] += 1;
    PHASE_DEPTH.set(depth);
    let start = std::time::Instant::now();
    let out = f();
    let mut depth = PHASE_DEPTH.get();
    depth[i] -= 1;
    PHASE_DEPTH.set(depth);
    if depth[i] == 0 {
        let mut time = PHASE_TIME.get();
        time[i] += start.elapsed();
        PHASE_TIME.set(time);
    }
    out
}

/// The time this thread spent in each `Phase`, by `PHASE_NAMES`.
pub fn phase_times() -> [(&'static str, std::time::Duration); PHASES] {
    let time = PHASE_TIME.get();
    std::array::from_fn(|i| (PHASE_NAMES[i], time[i]))
}

/// What `tallies` counts on this thread: windows reused and rebuilt,
/// conversions begun afresh, bands expanded.
#[derive(Clone, Copy)]
pub(crate) enum Tally { Reused, Rebuilt, Texts, Bands, Carried, Dropped }
const TALLIES: usize = 6;
const TALLY_NAMES: [&str; TALLIES] = ["reused", "rebuilt", "texts", "bands", "carried", "dropped"];
thread_local! {
    static TALLY: std::cell::Cell<[u64; TALLIES]> = const { std::cell::Cell::new([0; TALLIES]) };
}
pub(crate) fn tally(which: Tally) {
    let mut t = TALLY.get();
    t[which as usize] += 1;
    TALLY.set(t);
}
/// This thread's tallies, by name.
pub fn tallies() -> [(&'static str, u64); TALLIES] {
    let t = TALLY.get();
    std::array::from_fn(|i| (TALLY_NAMES[i], t[i]))
}

/// Redisplay's own counts since the VM started, the cycle under way, and
/// the VM's counts as the last reset read them.
#[derive(Clone, Copy, Debug, Default, romacs_snapshot::Snapshot)]
pub(crate) struct DisplayStats {
    cycles: u64,
    instructions: u64,
    conses: u64,
    /// Windows a snapshot answered from the last one (`Vm::reuse_shown`).
    pub(crate) reused: u64,
    /// Windows a snapshot set out to build in full: one whose build fails
    /// counts.
    pub(crate) rebuilt: u64,
    /// Mode lines and header lines expanded
    /// (`Vm::mode_line_band`): twice for a window whose reuse the bands'
    /// own Lisp undid, since its full build expands them again.
    pub(crate) bands: u64,
    /// Reused windows the reuse check found different (`Vm::check_reuse`).
    pub(crate) mismatches: u64,
    /// Conversions of a window's text begun afresh (`Vm::window_text`): one
    /// a later question of its redisplay extends is not another. And the
    /// buffer bytes every conversion asked for, the extending ones' and
    /// those of spans the display iterator refused included.
    pub(crate) texts: u64,
    pub(crate) text_bytes: u64,
    /// The redisplay trigger's checks (`Vm::display_stale`), and how many
    /// found the published frame stale.
    trigger_checks: u64,
    trigger_stale: u64,
    /// The instructions the checks took, and what an empty bracket of the
    /// same two counter reads took beside each: the counting's own cost.
    /// Zero where the thread has no instruction counter.
    trigger_instructions: u64,
    trigger_empty: u64,
    /// Checks found current whose frame, built anyway under
    /// `romacs-display-check`, still changed (`Vm::trigger_missed`).
    pub(crate) trigger_misses: u64,
    /// Pane header segments whose mode-line construct was reused unexpanded
    /// (`Vm::cached_band').
    pub(crate) pieces_reused: u64,
    /// Pane headers expanded (`Vm::pane_headers_snapshot`): a header whose
    /// window's key held is not.
    pub(crate) headers_built: u64,
    /// The thread's instruction counter and the conses made, at the begin
    /// of the cycle under way.
    open: Option<(Option<u64>, u64)>,
    base: [u64; HOST],
}

impl DisplayStats {
    fn begin(&mut self, conses: u64) {
        self.open = Some((crate::host::instruction_count(), conses));
    }
    /// The cycle under way is over (`Vm::redisplay_done`); nothing without one.
    pub(crate) fn end(&mut self, conses: u64) {
        let Some((counter, made)) = self.open.take() else { return };
        self.cycles += 1;
        self.conses += conses.saturating_sub(made);
        if let (Some(from), Some(to)) = (counter, crate::host::instruction_count()) {
            self.instructions += to.saturating_sub(from);
        }
    }
}

/// The instruction counter at a trigger decision's start, with the cost
/// of an empty bracket read just before it (`Vm::trigger_close`).
pub struct TriggerBracket { start: Option<u64>, empty: Option<u64> }

impl TriggerBracket {
    /// An empty bracket, then the decision's opening read.
    fn open() -> Self {
        let first = crate::host::instruction_count();
        let start = crate::host::instruction_count();
        Self { start, empty: first.zip(start).map(|(a, b)| b.saturating_sub(a)) }
    }
}

impl DisplayStats {
    /// A trigger check opened by BRACKET ended, finding the frame STALE.
    pub(crate) fn trigger_end(&mut self, bracket: TriggerBracket, stale: bool) {
        self.trigger_checks += 1;
        self.trigger_stale += u64::from(stale);
        if let (Some(from), Some(to), Some(empty)) = (bracket.start, crate::host::instruction_count(), bracket.empty) {
            self.trigger_instructions += to.saturating_sub(from);
            self.trigger_empty += empty;
        }
    }
}

impl Vm {
    /// The host begins a redisplay trigger decision: the check
    /// (`Vm::display_stale`) and what the host does around it, counted in
    /// `romacs--display-stats` once `trigger_close` ends it.
    pub fn trigger_open(&mut self) -> TriggerBracket {
        TriggerBracket::open()
    }
    /// The decision BRACKET began ended, finding the frame STALE or not.
    pub fn trigger_close(&mut self, bracket: TriggerBracket, stale: bool) {
        self.display_state.stats.trigger_end(bracket, stale);
    }
    /// A redisplay cycle begins on the evaluator; `redisplay_done` ends it.
    pub fn redisplay_begin(&mut self) {
        let conses = self.allocation.consed.conses;
        self.display_state.stats.begin(conses);
    }
    /// Every count since the VM started, in NAMES' order. The layout host's
    /// answers and the frames submitted are this thread's host calls
    /// (`crate::host_calls`), whoever made them: a paint lays its frame out
    /// with the engine itself, so `layout.query` counts what redisplay's
    /// questions and Lisp's (`window-text-pixel-size`) asked besides.
    fn display_counts(&self) -> [u64; COUNTS] {
        let stats = &self.display_state.stats;
        let own: [u64; HOST] = [stats.cycles, stats.instructions, stats.conses, stats.reused + stats.rebuilt, stats.reused, stats.rebuilt,
                                stats.bands, self.display_state.mode_line_evals, stats.mismatches, stats.texts, stats.text_bytes,
                                stats.trigger_checks, stats.trigger_stale, stats.trigger_instructions, stats.trigger_empty, stats.trigger_misses,
                                stats.pieces_reused, stats.headers_built];
        std::array::from_fn(|i| if i < HOST { own[i] } else { romacs_display_protocol::call_count::of(HOST_CALLS[i - HOST]) })
    }
    /// `romacs--display-stats`: ((NAME . COUNT)...) since the last reset,
    /// and with RESET a reset. `instructions` is nil where the thread has
    /// no instruction counter.
    pub(crate) fn display_stats(&mut self, reset: bool) -> Result<Value> {
        let now = self.display_counts();
        let (own, host) = (self.display_state.stats.base, HOST_BASE.get());
        if reset {
            self.display_state.stats.base.copy_from_slice(&now[..HOST]);
            HOST_BASE.set(std::array::from_fn(|i| now[HOST + i]));
        }
        let spent = now[INSTRUCTIONS].saturating_sub(own[INSTRUCTIONS]);
        let spent = crate::host_calls::counted("display-instructions", || crate::host::instruction_count().map(|_| spent));
        let trigger = crate::host_calls::counted("display-trigger-instructions", || TRIGGER_INSTRUCTIONS.map(|i| now[i].saturating_sub(own[i])));
        let mut list = Value::NIL;
        for i in (0..COUNTS).rev() {
            let base = if i < HOST { own[i] } else { host[i - HOST] };
            let count = match TRIGGER_INSTRUCTIONS.iter().position(|&at| at == i) {
                _ if i == INSTRUCTIONS => spent,
                Some(at) => Some(trigger[at]),
                None => Some(now[i].saturating_sub(base)),
            };
            let count = match count {
                Some(count) => Value::integer(i64::try_from(count).map_err(|e| e.to_string())?)?,
                None => Value::NIL,
            };
            let name = self.intern(NAMES[i]);
            let row = self.alloc_cons(name, count);
            list = self.alloc_cons(row, list);
        }
        Ok(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(vm: &mut Vm, name: &str) -> String {
        vm.eval_source(&format!("(cdr (assq '{name} (romacs--display-stats)))")).unwrap().display().unwrap()
    }

    #[test]
    fn a_bracketed_cycle_counts_what_ran_inside_it_and_a_reset_starts_over() {
        let mut vm = Vm::new();
        assert_eq!(count(&mut vm, "cycles"), "0");
        let reads = romacs_display_protocol::call_count::of("instructions");
        vm.redisplay_begin();
        vm.eval_source("(cons 1 (cons 2 nil))").unwrap();
        vm.redisplay_done(std::time::Duration::ZERO);
        assert_eq!(romacs_display_protocol::call_count::of("instructions"), reads, "the bracket's reads are no host calls");
        // Outside a cycle nothing is counted.
        vm.eval_source("(make-list 100 nil)").unwrap();
        assert_eq!(count(&mut vm, "cycles"), "1");
        let conses: u64 = count(&mut vm, "conses").parse().unwrap();
        assert!((2..100).contains(&conses), "the cycle's conses, not the session's: {conses}");
        if crate::host::instruction_count().is_some() {
            let instructions: u64 = count(&mut vm, "instructions").parse().unwrap();
            assert!(instructions > 0, "the cycle's instructions");
        } else {
            assert_eq!(count(&mut vm, "instructions"), "nil");
        }
        // An end with no begin is no cycle.
        vm.redisplay_done(std::time::Duration::ZERO);
        assert_eq!(count(&mut vm, "cycles"), "1");
        assert_eq!(vm.eval_source("(cdr (assq 'cycles (romacs--display-stats t)))").unwrap().display().unwrap(), "1");
        assert_eq!((count(&mut vm, "cycles"), count(&mut vm, "conses")), ("0".into(), "0".into()));
    }

    /// What the counters cost a cycle: the two reads of the instruction
    /// counter, of which the part between them is counted as the cycle's.
    #[test]
    fn an_empty_cycle_costs_two_counter_reads() {
        let mut vm = Vm::new();
        let Some(before) = crate::host::instruction_count() else { return };
        vm.redisplay_begin();
        vm.redisplay_done(std::time::Duration::ZERO);
        let whole = crate::host::instruction_count().unwrap() - before;
        let counted: u64 = count(&mut vm, "instructions").parse().unwrap();
        // WHOLE holds a third read, this test's own.
        assert!(counted < whole && whole < 5_000, "{counted} counted of {whole}");
    }

    #[test]
    fn a_snapshot_counts_its_windows_and_bands() {
        let mut vm = Vm::new();
        vm.set_frame_geometry(800, 280, 20, 10).unwrap();
        vm.eval_source("(setq mode-line-format \"band\")").unwrap();
        vm.frame_snapshot(800, 280).unwrap();
        let rebuilt: u64 = count(&mut vm, "windows-rebuilt").parse().unwrap();
        assert!(rebuilt >= 1, "the first snapshot builds its windows");
        vm.eval_source("(romacs--display-stats t)").unwrap();
        vm.frame_snapshot(800, 280).unwrap();
        let read = |vm: &mut Vm, name| count(vm, name).parse::<u64>().unwrap();
        let (visited, reused, rebuilt) = (read(&mut vm, "windows-visited"), read(&mut vm, "windows-reused"), read(&mut vm, "windows-rebuilt"));
        assert_eq!((visited, rebuilt), (reused, 0), "nothing changed: every window is reused");
        assert!(reused >= 1 && read(&mut vm, "band-expansions") >= 1, "a reused window expands its band again");
    }
}

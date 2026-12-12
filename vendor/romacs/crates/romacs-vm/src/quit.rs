//! Quitting: GNU's asynchronous `C-g' (keyboard.c handle_interrupt) and the
//! evaluator's `maybe_quit' (eval.c) at its safepoints.
//!
//! GNU reads a typed `C-g' out of band: kbd_buffer_store_event never queues
//! the quit character, it sets `quit-flag' (handle_interrupt), and the
//! evaluator acts on it at its next `maybe_quit': a backward branch, a
//! function call, a long primitive's own poll. A host here reads input on
//! another thread, so the `C-g' arrives as a press counted in one atomic
//! word ([`QuitSignal`]) that the host's input thread shares with the
//! evaluator. The word also says whether the evaluator is busy (running a
//! command) rather than waiting for input: only a busy evaluator takes a
//! press out of band, so a `C-g' typed while it waits is an ordinary key,
//! read as GNU's read_char returns the quit character. The busy bit and the
//! press count change together, so each press goes exactly one way.
//!
//! The evaluator turns presses into `quit-flag' at a safepoint (GNU reads
//! its input there too, from process_pending_signals), then runs
//! `maybe_quit': nothing while `inhibit-quit' is non-nil, else `quit-flag'
//! is cleared and `quit' signalled, or, when it is `throw-on-input''s tag,
//! thrown to. A third press while one is still pending clears
//! `inhibit-quit' first, GNU's forced quit for a graphical frame.
use crate::{Known, Value, Vm, threaded::Escape};

/// `quit-flag', `inhibit-quit' and `throw-on-input', the variables the
/// evaluator's quit polls read, resolved as the VM starts.
pub(crate) const QUIT_NAMES: [Known; 3] = [Known::QuitFlag, Known::InhibitQuit, Known::ThrowOnInput];
use romacs_display_protocol::frame_time::EventTime;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

/// The evaluator's half of the host's `C-g': whether it is busy and how
/// many presses it has not taken, in one word, and when its busy span
/// began.
#[derive(Debug, romacs_snapshot::Snapshot)]
pub struct QuitSignal {
    word: AtomicU32,
    /// When the evaluator last became busy, in nanoseconds of [`clock`]:
    /// written before the word says busy, so a reader that sees it busy
    /// reads this span's start or a later one's. Only the process that
    /// wrote it reads it: a host shares its own signal
    /// (`Vm::share_quit_signal`) before it runs a command.
    since: AtomicU64,
    /// Commands that have parked at a wait (`park.rs`), by turn.
    // CELL(Plain)
    #[snapshot(fresh)]
    waiting_owners: std::sync::Mutex<std::collections::BTreeMap<u64, Waiting>>,
}

/// A command that has parked at a wait: the buffer it owns (a busy buffer
/// id), and when it first parked, in nanoseconds of [`clock`].
#[derive(Clone, Copy, Debug, romacs_snapshot::Snapshot)]
struct Waiting {
    owner: u64,
    since: u64,
}

/// How long a quittable wait blocks between looks at the press count.
pub(crate) const QUIT_SLICE: std::time::Duration = std::time::Duration::from_millis(40);

/// What ends a wait early besides its descriptors and deadline: nothing,
/// a host's C-g press, or a press or the call's deadline passing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Quit {
    Never,
    Pressed,
    Due,
}

/// A wait of a turn, as data ([`Vm::block`]): owned and borrowing nothing,
/// so a scheduler can keep a parked turn's record while other turns run.
#[derive(Clone, Debug)]
pub(crate) struct WaitRecord {
    /// The descriptors waited on, each with its poll events.
    pub(crate) fds: Vec<(std::os::fd::RawFd, i16)>,
    /// None waits for ever; one already passed is a zero poll.
    pub(crate) deadline: Option<std::time::Instant>,
    pub(crate) quit: Quit,
    /// A `debug-on-event' signal ends the wait too.
    pub(crate) debug_events: bool,
    /// A claim's wait: until the buffer is handed to the turn
    /// (`turn_claims.rs`), with no descriptors.
    pub(crate) buffer: Option<romacs_core::BufferId>,
    /// The descriptor only this wait reads while its turn is parked: the
    /// output of the process it waits for, which no other wait reads
    /// meanwhile (`Vm::held_by_parked_turn`), as GNU's `waiting_thread`.
    pub(crate) held: Option<std::os::fd::RawFd>,
    /// What waits, for the count of waits a host turn blocked on in place
    /// (`Vm::turn_blocks`).
    pub(crate) site: &'static str,
}

/// The deadline TIMEOUT from now: None waits for ever, and a zero one is a
/// moment already passed, read off no clock.
pub(crate) fn deadline_after(timeout: Option<Duration>) -> Option<std::time::Instant> {
    timeout.map(|t| if t.is_zero() { past() } else { crate::host::monotonic() + t })
}

/// A moment already passed: the first this asked for. Any deadline at or
/// before it has passed too, so a zero wait's is known without a clock.
pub(crate) fn past() -> std::time::Instant {
    static PAST: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *PAST.get_or_init(crate::host::monotonic)
}

impl WaitRecord {
    /// FDS for at most TIMEOUT, ended by a press or a debug event:
    /// a process wait's (`romacs--proc-select').
    pub(crate) fn input(fds: Vec<(std::os::fd::RawFd, i16)>, timeout: Option<Duration>) -> Self {
        Self { fds, deadline: deadline_after(timeout), quit: Quit::Pressed, debug_events: true, buffer: None, held: None, site: "process" }
    }
    /// A child's wait for FDS, at most TIMEOUT (`call-process`'s): QUIT
    /// ends it, and a debug event too when DEBUG_EVENTS.
    pub(crate) fn child(fds: Vec<(std::os::fd::RawFd, i16)>, timeout: Option<Duration>, quit: Quit, debug_events: bool) -> Self {
        Self { fds, deadline: deadline_after(timeout), quit, debug_events, buffer: None, held: None, site: "call-process" }
    }
    /// Until BUFFER is claimed for the waiting turn, or a C-g quits it.
    pub(crate) fn claim(buffer: romacs_core::BufferId) -> Self {
        Self { fds: Vec::new(), deadline: None, quit: Quit::Pressed, debug_events: false, buffer: Some(buffer), held: None, site: "claim" }
    }
    /// The same wait, holding HELD while its turn is parked.
    pub(crate) fn holding(self, held: Option<std::os::fd::RawFd>) -> Self {
        Self { held, ..self }
    }
    /// The same wait, counted as SITE's.
    pub(crate) fn at(self, site: &'static str) -> Self {
        Self { site, ..self }
    }
    /// The time left until its deadline (None, for ever).
    pub(super) fn left(&self) -> Option<Duration> {
        self.deadline.map(|end| if end <= past() { Duration::ZERO } else { end.saturating_duration_since(crate::host::monotonic()) })
    }
}

const BUSY: u32 = 1 << 31;
/// A call's deadline passed (`arm_deadline'): taken, like a press, at the
/// evaluator's next safepoint while it is busy, and only for that call.
const DEADLINE: u32 = 1 << 30;
pub(super) const TURN_EXIT: u32 = 1 << 28;
pub(super) const TURN_CLOSED: u32 = 1 << 26;
/// Non-command work (timers, process filters, background callbacks): the first
/// `C-g' queues as an ordinary key; clearing this bit arms the second `C-g'
/// to force-quit even through `inhibit-quit'.
const DEFER_FIRST_QUIT: u32 = 1 << 25;
/// Busy running non-command work rather than an interactive command.
const NON_COMMAND: u32 = 1 << 24;
/// A second `C-g' arrived during the same non-command span: clear
/// `inhibit-quit' and quit at the next safepoint.
const FORCE_QUIT: u32 = 1 << 23;
const BUSY_MODE_BITS: u32 = BUSY | DEFER_FIRST_QUIT | NON_COMMAND;
const BUSY_BITS: u32 = BUSY_MODE_BITS | FORCE_QUIT;
const PRESSES: u32 = 0xffff;

/// Whether the evaluator is waiting for input, running a command (quits on
/// the first `C-g'), or running non-command work such as timers or hooks
/// (`defer_first: true` queues the first `C-g` as key 7; `false` arms the
/// next `C-g` to force-quit).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BusyState {
    Idle,
    Command,
    NonCommand { defer_first: bool },
}

impl BusyState {
    pub(crate) const fn as_u8(self) -> u8 {
        match self {
            Self::Idle => 0,
            Self::Command => 1,
            Self::NonCommand { defer_first: true } => 2,
            Self::NonCommand { defer_first: false } => 3,
        }
    }

    pub(crate) const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Command,
            2 => Self::NonCommand { defer_first: true },
            3 => Self::NonCommand { defer_first: false },
            _ => Self::Idle,
        }
    }

    const fn to_bits(self) -> u32 {
        match self {
            Self::Idle => 0,
            Self::Command => BUSY,
            Self::NonCommand { defer_first: true } => BUSY | NON_COMMAND | DEFER_FIRST_QUIT,
            Self::NonCommand { defer_first: false } => BUSY | NON_COMMAND,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Interrupt {
    Taken,
    Queued,
}

/// Nanoseconds of the host's monotonic clock since this process first
/// asked: a busy span's start, kept as one atomic word.
pub(super) fn clock() -> u64 {
    clock_at(EventTime::from_observed_instant(crate::host::monotonic()))
}

fn clock_at(now: EventTime) -> u64 {
    static EPOCH: std::sync::OnceLock<EventTime> = std::sync::OnceLock::new();
    u64::try_from(now.saturating_since(*EPOCH.get_or_init(|| now)).as_nanos()).unwrap_or(u64::MAX)
}

impl QuitSignal {
    pub(super) fn note_turn_exit(&self) { self.word.fetch_or(TURN_EXIT, Ordering::Relaxed); }
    pub(super) fn clear_turn_exit(&self) { self.word.fetch_and(!(TURN_EXIT | TURN_CLOSED), Ordering::Release); }

    #[inline(always)]
    pub(super) fn poll_word(&self) -> u32 {
        self.word.load(Ordering::Acquire)
    }

    /// A signal for an evaluator that is busy: in batch every evaluation may
    /// quit; a host with a keyboard marks its waits idle.
    pub fn new() -> Self {
        Self { word: AtomicU32::new(BUSY), since: AtomicU64::new(0), waiting_owners: Default::default() }
    }

    /// Command TURN, parked at a wait, owns buffer OWNER (a busy buffer id)
    /// until it ends (`end_waiting`), since it first parked, however often
    /// it runs on and parks again.
    pub(super) fn set_waiting_owner(&self, turn: u64, owner: u64) {
        if let Ok(mut owners) = self.waiting_owners.lock() {
            owners.entry(turn).or_insert(Waiting { owner, since: clock() }).owner = owner;
        }
    }

    /// Command TURN has ended: it waits no more.
    pub(super) fn end_waiting(&self, turn: u64) {
        if let Ok(mut owners) = self.waiting_owners.lock() { owners.remove(&turn); }
    }

    /// The commands that have parked at a wait and not ended.
    fn parked(&self) -> Vec<Waiting> {
        self.waiting_owners.lock().map(|waiting| waiting.values().copied().collect()).unwrap_or_default()
    }

    /// Buffers with a command that has parked at a wait and not ended, as
    /// stable opaque IDs.
    pub fn busy_owners(&self) -> Vec<u64> {
        let mut owners: Vec<u64> = self.parked().into_iter().map(|waiting| waiting.owner).collect();
        // Several turns wait in one buffer: a key's and the command it waits for.
        owners.sort_unstable();
        owners.dedup();
        owners
    }

    /// The input thread's `C-g': counted, and true, when the evaluator is
    /// busy; false when it waits for input (or on the first press of a
    /// non-command span), which then reads the key itself.
    pub fn interrupt(&self) -> bool {
        self.try_interrupt() == Interrupt::Taken
    }

    /// The terminal stops the running turn, including child cleanup.
    pub fn close_terminal(&self) {
        self.word.fetch_or(TURN_EXIT | TURN_CLOSED, Ordering::Release);
    }

    pub(super) fn terminal_closed(&self) -> bool { self.poll_word() & TURN_CLOSED != 0 }

    fn try_interrupt(&self) -> Interrupt {
        let mut outcome = Interrupt::Queued;
        let _ = self.word.fetch_update(Ordering::AcqRel, Ordering::Acquire, |word| {
            if word & BUSY == 0 {
                outcome = Interrupt::Queued;
                return None;
            }
            if word & DEFER_FIRST_QUIT != 0 {
                outcome = Interrupt::Queued;
                return Some(word & !DEFER_FIRST_QUIT);
            }
            outcome = Interrupt::Taken;
            let next = if word & PRESSES == PRESSES { word } else { word + 1 };
            Some(if word & NON_COMMAND != 0 { next | FORCE_QUIT } else { next })
        });
        outcome
    }

    /// Mark the evaluator busy (it runs Lisp that may quit) or waiting for
    /// input. Leaving busy takes the presses not yet taken: the wait reads
    /// them as keys. Returns them. Only the evaluator calls this, so the
    /// busy bit does not change between the look and the update.
    pub fn set_busy(&self, busy: bool) -> u32 {
        self.set_busy_state_inner(if busy { BusyState::Command } else { BusyState::Idle }, false)
    }

    pub(crate) fn set_busy_state(&self, state: BusyState) -> u32 {
        self.set_busy_state_inner(state, false)
    }

    /// Temporarily mark the evaluator idle, keeping a forced quit's presses.
    pub(crate) fn pause_busy(&self) -> u32 {
        self.set_busy_state_inner(BusyState::Idle, true)
    }

    fn set_busy_state_inner(&self, state: BusyState, keep_input: bool) -> u32 {
        let current = self.word.load(Ordering::Relaxed);
        let busy = state != BusyState::Idle;
        if !busy {
            let clear = if keep_input {
                if current & FORCE_QUIT != 0 { BUSY_MODE_BITS } else { BUSY_MODE_BITS | PRESSES }
            } else {
                BUSY_BITS | PRESSES
            };
            if current & clear == 0 {
                return 0;
            }
        } else {
            let bits = state.to_bits();
            if current & BUSY_MODE_BITS == bits {
                return 0;
            }
            if current & BUSY == 0 {
                self.since.store(clock(), Ordering::Relaxed);
            }
        }
        // Pair the idle publication with the host's completion-watch load.
        let order = if busy { Ordering::AcqRel } else { Ordering::SeqCst };
        let bits = state.to_bits();
        let previous = self.word.fetch_update(order, Ordering::Acquire, |word| {
            Some(if busy {
                (word & !BUSY_MODE_BITS) | bits
            } else if keep_input {
                let keep = DEADLINE | TURN_EXIT | TURN_CLOSED
                    | if word & FORCE_QUIT != 0 { FORCE_QUIT | PRESSES } else { 0 };
                word & keep
            } else {
                word & (DEADLINE | TURN_EXIT | TURN_CLOSED)
            })
        }).expect("the update always answers");
        if busy || (keep_input && previous & FORCE_QUIT != 0) { 0 } else { previous & PRESSES }
    }

    #[inline(always)]
    pub(crate) fn busy_state(&self) -> BusyState {
        let word = self.word.load(Ordering::Relaxed);
        if word & BUSY == 0 {
            BusyState::Idle
        } else if word & NON_COMMAND != 0 {
            BusyState::NonCommand { defer_first: word & DEFER_FIRST_QUIT != 0 }
        } else {
            BusyState::Command
        }
    }

    #[inline(always)]
    pub(crate) fn non_command(&self) -> bool {
        self.word.load(Ordering::Relaxed) & NON_COMMAND != 0
    }

    #[inline(always)]
    pub(crate) fn forced(&self) -> bool {
        self.word.load(Ordering::Relaxed) & FORCE_QUIT != 0
    }

    pub(crate) fn take_force_quit(&self) -> bool {
        self.word.fetch_and(!FORCE_QUIT, Ordering::AcqRel) & FORCE_QUIT != 0
    }

    /// How long the evaluator has been busy, while it is: since it last
    /// left a wait for input. A host's busy indicator shows when one
    /// command has run long, not when many short ones follow each other.
    pub fn busy_for(&self) -> Option<Duration> {
        self.busy_age(clock())
    }

    /// Busy age at the host's already observed event-loop time.
    pub fn busy_for_at(&self, now: EventTime) -> Option<Duration> {
        self.busy_age(clock_at(now))
    }

    /// How long the busy mark's work has run at the host's event-loop time
    /// NOW: the evaluator's busy span or a command parked at a wait since
    /// it first parked, whichever is older. A parked command leaves the
    /// evaluator idle, but its buffer is busy until it ends.
    pub fn busy_mark_for_at(&self, now: EventTime) -> Option<Duration> {
        let now = clock_at(now);
        let parked = self.parked().into_iter().map(|waiting| Duration::from_nanos(now.saturating_sub(waiting.since))).max();
        self.busy_age(now).max(parked)
    }

    fn busy_age(&self, now: u64) -> Option<Duration> {
        if self.word.load(Ordering::SeqCst) & BUSY == 0 {
            return None;
        }
        Some(Duration::from_nanos(now.saturating_sub(self.since.load(Ordering::Relaxed))))
    }

    #[inline(always)]
    pub(crate) fn busy(&self) -> bool {
        self.word.load(Ordering::Relaxed) & BUSY != 0
    }

    /// Whether a press waits, and whether the evaluator is busy: one load.
    #[inline(always)]
    pub(crate) fn state(&self) -> (bool, bool) {
        let word = self.word.load(Ordering::Relaxed);
        (word & (PRESSES | DEADLINE) != 0, word & BUSY != 0)
    }

    #[inline(always)]
    pub(crate) fn pressed(&self) -> bool {
        self.word.load(Ordering::Relaxed) & PRESSES != 0
    }

    /// A press, or a call's deadline passed: what a safepoint polls for.
    #[inline(always)]
    pub(crate) fn due(&self) -> bool {
        self.word.load(Ordering::Relaxed) & (PRESSES | DEADLINE) != 0
    }

    /// Whether a passed deadline waits that is the current call's, without
    /// taking it.
    pub(crate) fn deadline_current(&self) -> bool {
        self.word.load(Ordering::Relaxed) & DEADLINE != 0 && crate::host::call_deadline::expired_is_current()
    }

    /// Take a passed deadline: whether it was the current call's.
    pub(crate) fn take_deadline(&self) -> bool {
        self.word.fetch_and(!DEADLINE, Ordering::AcqRel) & DEADLINE != 0 && crate::host::call_deadline::expired_is_current()
    }

    /// A call's deadline passed (host.rs `call_deadline'), or with false
    /// one no longer counts.
    pub(crate) fn set_deadline(&self, passed: bool) {
        if passed { self.word.fetch_or(DEADLINE, Ordering::AcqRel); } else { self.word.fetch_and(!DEADLINE, Ordering::AcqRel); }
    }

    /// A synchronous child uses one press to interrupt and the next to kill.
    pub(crate) fn take_one(&self) -> u32 {
        u32::from(self.word.fetch_update(Ordering::AcqRel, Ordering::Acquire, |word|
            (word & PRESSES != 0).then(|| word - 1)).is_ok())
    }

    /// Take the presses counted so far.
    pub(crate) fn take(&self) -> u32 {
        self.word.fetch_and(!PRESSES, Ordering::AcqRel) & PRESSES
    }
}

impl Default for QuitSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    /// The current values of `quit-flag', `inhibit-quit' and
    /// `throw-on-input': a `let' binds a plain variable in its value cell,
    /// so this is the dynamic value. Unbound reads as nil.
    #[inline(always)]
    pub(crate) fn quit_variables(&self) -> [Value; 3] {
        QUIT_NAMES.map(|k| match self.var(self.known_captured(k)) { v if v == Value::UNBOUND => Value::NIL, v => v })
    }

    /// The quit signal the host's input thread shares with this evaluator.
    pub fn quit_signal(&self) -> std::sync::Arc<QuitSignal> {
        self.mutator.quit.clone()
    }

    /// Whether an engine entering Lisp should poll at once: a press is
    /// waiting, or `quit-flag' is set while evaluation may quit. Two loads
    /// and a compare: every engine entry asks.
    #[inline(always)]
    pub(crate) fn quit_due(&self) -> bool {
        let (pressed, busy) = self.mutator.quit.state();
        pressed || (busy && self.var(self.known_captured(Known::QuitFlag)) != Value::NIL && self.var(self.known_captured(Known::QuitFlag)) != Value::UNBOUND)
    }

    /// Whether a native loop's entry should stop before it starts, as
    /// GNU's maybe_quit: `quit_due`, or a user signal still queued that
    /// `debug-on-event' may name, then the full [`Self::native_stop_due`].
    /// The queue, not the arrival flag: a safepoint that looked while
    /// `debug-on-event' named another event cleared the flag and left the
    /// signal counted. A few loads where nothing is pending: every short
    /// scan asks.
    #[inline(always)]
    pub(crate) fn entry_stop_due(&self) -> bool {
        (self.quit_due() || crate::host::user_signal_waiting(u8::MAX)) && self.native_stop_due()
    }

    /// The engine's periodic safepoint also polls inside `while-no-input',
    /// whose input arrives as ordinary events (keyboard.c
    /// kbd_buffer_store_event sets `quit-flag' to `throw-on-input').
    pub(crate) fn quit_poll_due(&self) -> bool {
        self.quit_poll_with(self.mutator.quit.poll_word())
    }

    #[inline]
    pub(super) fn quit_poll_with(&self, word: u32) -> bool {
        let [flag, _, throw_on_input] = self.quit_variables();
        word & (PRESSES | DEADLINE) != 0
            || (word & BUSY != 0 && (flag != Value::NIL || throw_on_input != Value::NIL))
    }

    /// The one poll of a long native loop, between steps it can stop at,
    /// as GNU's C loops call `maybe_quit`: an inspect request is answered
    /// and the loop goes on; a quit, inside a primitive Lisp called that
    /// declared its loop's stops consistent (`Leaf::quittable`), is
    /// `maybe_quit`'s, so what the loop did stays done. A C-g counts only
    /// while `inhibit-quit` is nil, a debug event whatever it is, as
    /// `handle_user_signal` clears it. A loop that cannot hold the VM between
    /// its steps (a comparator, a C library's callback) asks
    /// [`Self::native_stop`] instead, stops at a consistent point, and polls
    /// here.
    // Out of line: a loop reaches it once a chunk, never on its short path.
    #[cold]
    pub(crate) fn native_poll(&mut self) -> std::result::Result<(), crate::prim::Fault> {
        if crate::host::inspect_pending() { self.with_site_leaf(|vm| vm.inspect_capture()); }
        if !self.mutator.native_quit || !self.native_quit_reached() { return Ok(()); }
        crate::gap_probe::safepoint(Some(self));
        if !self.native_quit_wanted() { return Ok(()); }
        self.quit_fault()
    }

    /// Whether a native poll quits now: a press, or `quit-flag` already set
    /// (a C-g an `inhibit-quit` held, then released), while `inhibit-quit`
    /// is nil (under it either stays pending), or a debug event whatever it
    /// is. GNU's `maybe_quit` reads `Vquit_flag` the same way.
    fn native_quit_wanted(&self) -> bool {
        let [flag, inhibit, _] = self.quit_variables();
        let press = self.mutator.quit.forced() || ((self.mutator.quit.due() || flag != Value::NIL) && inhibit == Value::NIL);
        press || crate::host::user_signal_waiting(self.debug_event_mask())
    }

    /// [`Self::native_poll`] for a loop whose failures are text (the
    /// reader, a primitive the engine runs as a kernel): inside a scope its
    /// own entry granted ([`Self::inside_quit_scope`]), where the caller
    /// raises the escape it leaves in `propagated_escape`, as
    /// [`Self::poll_quit`] leaves it; the failure is [`ESCAPED`]. Reached
    /// without one (a native caller's kernel, as process output's),
    /// it only answers inspections.
    // Out of line, as `native_poll`.
    #[cold]
    pub(crate) fn native_poll_text(&mut self) -> crate::Result<()> {
        if crate::host::inspect_pending() { self.with_site_leaf(|vm| vm.inspect_capture()); }
        if !self.mutator.native_quit || !self.native_quit_reached() { return Ok(()); }
        crate::gap_probe::safepoint(Some(self));
        if !self.native_quit_wanted() { return Ok(()); }
        self.escape_pending().map_err(|_| ESCAPED.into())
    }

    /// A gated kernel's poll at one of its chunk boundaries, which a call
    /// shorter than a chunk never reaches. SCOPED when the engine's own
    /// call target called the kernel, which raises the poll's escape as it
    /// raises a scope's (`primitive_value`): the scope is granted here, at
    /// the first poll, rather than around every call, since no poll comes
    /// earlier. Otherwise the poll is `native_poll_text`'s in whatever scope
    /// the caller holds.
    #[cold]
    #[inline(never)]
    pub(crate) fn kernel_poll<const SCOPED: bool>(&mut self) -> crate::Result<()> {
        if SCOPED { self.inside_quit_scope(Self::native_poll_text) } else { self.native_poll_text() }
    }

    /// [`Self::native_stop_due`] for a gated kernel ([`Self::kernel_poll`]):
    /// SCOPED, its own entry is the scope, whatever the flag says.
    pub(crate) fn kernel_stop_due<const SCOPED: bool>(&self) -> bool {
        (SCOPED || self.mutator.native_quit) && self.own_stop_due()
    }

    /// BODY outside any quit scope, the caller's restored after. A scope is
    /// granted only at a primitive's own entry (`Leaf::quittable`) and ends
    /// at any entry below it: Lisp its native code runs (`execute_args`, the
    /// one way native code enters Lisp) and a primitive it enters natively
    /// (a subr watcher). A primitive Lisp calls so starts outside one, and a
    /// predicate's `puthash` never quits inside the caller's scope. Lisp a
    /// primitive calls by `Step::Call` runs after the scope has closed.
    #[inline]
    pub(crate) fn outside_quit_scope<T>(&mut self, body: impl FnOnce(&mut Self) -> T) -> T {
        let outer = std::mem::replace(&mut self.mutator.native_quit, false);
        let result = body(self);
        self.mutator.native_quit = outer;
        result
    }

    /// BODY inside a quit scope, granted at a primitive's own entry where
    /// its caller raises the escape a poll leaves (`Leaf::quittable` for a
    /// leaf, the engine's call target for a kernel, the reader's entry).
    #[expect(clippy::inline_always, reason = "format's and equal's call targets grant it every call: out of line, its closure shim showed in the short calls' instruction profiles")]
    #[inline(always)]
    pub(crate) fn inside_quit_scope<T>(&mut self, body: impl FnOnce(&mut Self) -> T) -> T {
        let outer = std::mem::replace(&mut self.mutator.native_quit, true);
        let result = body(self);
        self.mutator.native_quit = outer;
        result
    }

    /// `maybe_quit` inside a primitive: its escape as the primitive's
    /// fault, a `throw-on-input` throw left in `propagated_escape`.
    pub(crate) fn quit_fault(&mut self) -> std::result::Result<(), crate::prim::Fault> {
        match self.maybe_quit() {
            Some(escape) => Err(self.quit_as_fault(escape)),
            None => Ok(()),
        }
    }

    fn quit_as_fault(&mut self, escape: Escape) -> crate::prim::Fault {
        match escape {
            Escape::Signal(condition, data) => crate::prim::Fault::Signal(condition, data),
            other => {
                self.mutator.propagated_escape = Some(other);
                crate::prim::Fault::Escape
            }
        }
    }

    /// At a child's wait, take one physical press. A second still belongs
    /// to the stop. Report a spent call budget so its owner bounds cleanup.
    pub(crate) fn native_poll_child(&mut self) -> (Option<crate::prim::Fault>, bool) {
        if crate::host::inspect_pending() { self.with_site_leaf(|vm| vm.inspect_capture()); }
        if self.session_stopping_at_wait() {
            if self.terminal_stopping() { self.note_owner_terminal_closed(); }
            self.mutator.quit_unwinding = true;
            return (Some(crate::prim::Fault::Signal(self.intern("quit"), Value::NIL)), true);
        }
        if !self.mutator.native_quit || !self.native_quit_reached() { return (None, false); }
        crate::gap_probe::safepoint(Some(self));
        if !self.quit_poll_due() && !crate::host::user_signal_waiting(self.debug_event_mask()) {
            return (None, false);
        }
        let (escape, expired) = self.maybe_quit_taking(QuitSignal::take_one);
        (escape.map(|e| self.quit_as_fault(e)), expired)
    }

    /// [`NativeStop::due`] for a loop that holds the VM borrowed: the same
    /// answer, with nothing taken from the VM to ask it.
    pub(crate) fn native_stop_due(&self) -> bool {
        self.mutator.native_quit && self.own_stop_due()
    }

    /// [`Self::native_stop_due`] for a walk its own primitive asked to poll
    /// (`equal`'s, `Walk::polled`): that primitive's entry is the scope,
    /// whatever the flag says, and every other caller of the walk asks
    /// nothing.
    pub(crate) fn own_stop_due(&self) -> bool {
        if !self.native_quit_reached() { return false; }
        crate::gap_probe::safepoint(None);
        let [flag, inhibit, _] = self.quit_variables();
        self.mutator.quit.forced()
            || (inhibit == Value::NIL && (self.mutator.quit.pressed() || self.mutator.quit.deadline_current() || flag != Value::NIL))
            || crate::host::user_signal_waiting(self.debug_event_mask())
    }

    /// What [`Self::native_poll`] would quit for, as a probe a loop can ask
    /// without the VM: armed only where the poll would act, so a stop it
    /// asks for always ends in `quit`.
    pub(crate) fn native_stop(&self) -> NativeStop {
        let [flag, inhibit, _] = self.quit_variables();
        let armed = self.mutator.quit.busy() && self.mutator.native_quit;
        let inhibited = inhibit != Value::NIL;
        NativeStop {
            quit: (armed && (!inhibited || self.mutator.quit.non_command())).then(|| self.mutator.quit.clone()),
            inhibited,
            latched: armed && !inhibited && flag != Value::NIL,
            debug_events: if armed { self.debug_event_mask() } else { 0 },
        }
    }
    /// Whether a quit raised in a native loop would be acted on: the
    /// evaluator is busy. A form compiling runs Lisp only in its macros'
    /// expansions, whose quit, a safepoint's or a native poll's, the
    /// compiler already defers to the form's reach (`expansion_failed').
    pub(crate) fn native_quit_reached(&self) -> bool {
        self.mutator.quit.busy()
    }

    /// GNU maybe_quit at a safepoint, with handle_interrupt for each press
    /// the host counted: the escape to raise, or None to go on. A macro
    /// expanding while a form compiles quits too: the expansion runs where
    /// GNU's would, inside the handlers around the form's reach or around
    /// the load, and its escape propagates to them.
    pub(crate) fn maybe_quit(&mut self) -> Option<Escape> {
        self.maybe_quit_taking(QuitSignal::take).0
    }

    fn maybe_quit_taking(&mut self, take: fn(&QuitSignal) -> u32) -> (Option<Escape>, bool) {
        if !self.mutator.quit.busy() {
            return (None, false);
        }
        self.take_debug_event();
        if self.mutator.quit.take_force_quit() {
            self.set_quit_variable("inhibit-quit", Value::NIL);
        }
        for _ in 0..take(&self.mutator.quit) {
            self.handle_interrupt();
        }
        // A resumed turn whose window went signals, `inhibit-quit' or not:
        // it must not run on in the user's (`turn_selection.rs`).
        if let Some(escape) = self.take_window_lost() {
            self.set_quit_variable("quit-flag", Value::NIL);
            return (Some(escape), false);
        }
        // A call's budget spent is its C-g (`romacs--call-deadline').
        let expired = self.mutator.quit.take_deadline();
        if expired {
            self.set_quit_variable("quit-flag", Value::TRUE);
        }
        // A C-g queued under `throw-on-input' is the interrupt GNU's
        // terminal makes of it: `quit-flag' t, so `while-no-input' quits
        // (and returns nil) rather than throwing as for other input.
        if self.quit_variables()[2] != Value::NIL && self.with_host_input(|host| host.take_quit_char()).unwrap_or(false) {
            self.handle_interrupt();
        }
        let [flag, inhibit, throw_on_input] = self.quit_variables();
        if flag == Value::NIL && throw_on_input != Value::NIL && self.host_input_pending() {
            self.set_quit_variable("quit-flag", throw_on_input);
            let (escape, next_expired) = self.maybe_quit_taking(take);
            return (escape, expired || next_expired);
        }
        if flag == Value::NIL || inhibit != Value::NIL {
            return (None, expired);
        }
        // process_quit_flag.
        self.set_quit_variable("quit-flag", Value::NIL);
        self.mutator.quit_unwinding = true;
        if flag == throw_on_input {
            return (Some(Escape::Throw(flag, Value::TRUE)), expired);
        }
        let quit = self.intern("quit");
        (Some(Escape::Signal(quit, Value::NIL)), expired)
    }

    /// `maybe_quit' for Rust that runs between Lisp evaluations (the
    /// loader between forms): the escape left for the caller to propagate.
    pub(crate) fn poll_quit(&mut self) -> crate::Result<()> {
        crate::gap_probe::safepoint(Some(self));
        if !self.quit_poll_due() {
            return Ok(());
        }
        self.escape_pending()
    }

    /// `maybe_quit`'s escape, if any, left in `propagated_escape`.
    fn escape_pending(&mut self) -> crate::Result<()> {
        match self.maybe_quit() {
            None => Ok(()),
            Some(escape) => {
                self.mutator.propagated_escape = Some(escape);
                self.mutator.propagated_escape_hooked = false;
                Err("Quit".into())
            }
        }
    }

    /// An isolate's interrupt or termination is pending
    /// (`host::interrupt_pending`), for its process's own mutator only
    /// (`Mutator::process_signals`): a second mutator never takes it.
    pub(crate) fn process_interrupt_pending(&self) -> bool {
        self.mutator.process_signals && crate::host::interrupt_pending()
    }
    /// `host::safepoint_pending`, for its process's own mutator only.
    pub(crate) fn process_safepoint_pending(&self) -> bool {
        self.mutator.process_signals && crate::host::safepoint_pending()
    }

    /// keyboard.c handle_user_signal for a signal that arrived since the
    /// last look, from a busy evaluator's safepoint, a read's wait or a
    /// host's idle loop: one whose event `debug-on-event' names is taken
    /// and quits into the debugger ([`Self::debug_event`]); any other stays
    /// an input event for the next read. Whether one was taken.
    pub fn take_debug_event(&mut self) -> bool {
        // A second mutator leaves the process's signals to its own one.
        if !self.mutator.process_signals { return false; }
        crate::host::clear_user_signal_arrival();
        let taken = crate::host::take_user_signals(self.debug_event_mask());
        if taken {
            self.debug_event();
        }
        taken
    }

    /// The user signals `debug-on-event' names, as a mask of
    /// host::USER_SIGNAL_NAMES: what a native probe stops for. None for a
    /// mutator that is not its process's own (`Mutator::process_signals`).
    pub(crate) fn debug_event_mask(&self) -> u8 {
        if !self.mutator.process_signals { return 0; }
        use crate::known::Known;
        let [variable, events @ ..] = [Known::DebugOnEvent, Known::Sigusr2, Known::Sigusr1].map(|k| self.known_captured(k));
        let value = self.var(variable);
        events.iter().enumerate().fold(0, |mask, (i, &slot)| if value == Value::reference(slot + 1, 7) { mask | 1 << i } else { mask })
    }

    /// Whether `debug-on-event' names EVENT.
    pub(crate) fn debugs_on(&self, event: &str) -> bool {
        crate::host::USER_SIGNAL_NAMES.iter().position(|&name| name == event)
            .is_some_and(|i| self.debug_event_mask() & 1 << i != 0)
    }

    /// keyboard.c handle_user_signal's "enter the debugger in many ways":
    /// `debug-on-next-call' and `debug-on-quit' on, `inhibit-quit' off and
    /// `quit-flag' set, so the next safepoint quits into the debugger.
    pub(crate) fn debug_event(&mut self) {
        self.set_quit_variable("debug-on-next-call", Value::TRUE);
        self.set_quit_variable("debug-on-quit", Value::TRUE);
        self.set_quit_variable("inhibit-quit", Value::NIL);
        self.set_quit_variable("quit-flag", Value::TRUE);
    }

    /// keyboard.c handle_interrupt for a graphical frame: `quit-flag' set,
    /// and the third `C-g' in a row that found it set clears `inhibit-quit'.
    pub(crate) fn handle_interrupt(&mut self) {
        let pending = self.quit_variables()[0] != Value::NIL;
        self.mutator.force_quit_count = if pending { self.mutator.force_quit_count.saturating_add(1) } else { 1 };
        if self.mutator.force_quit_count == 3 {
            self.set_quit_variable("inhibit-quit", Value::NIL);
        }
        self.set_quit_variable("quit-flag", Value::TRUE);
    }

    /// keyboard.c read_char, for a host keyboard read: whether a `C-g'
    /// already arrived, as a press the host counted or as `quit-flag', so
    /// the read returns the quit character at once (GNU's
    /// quit_throw_to_read_char). `quit-flag' is cleared: the reader acts on
    /// the key as read_char's caller does on its quit (lisp/vm/keyboard.el).
    /// When `quit-flag' is `throw-on-input''s tag the read returns nothing
    /// and leaves it for the next safepoint, which throws.
    pub(crate) fn take_read_quit(&mut self) -> ReadQuit {
        if self.mutator.quit.forced() {
            return ReadQuit::None;
        }
        for _ in 0..self.mutator.quit.take() {
            self.handle_interrupt();
        }
        let [flag, _, throw_on_input] = self.quit_variables();
        if flag == Value::NIL {
            return ReadQuit::None;
        }
        if flag == throw_on_input {
            return ReadQuit::Thrown;
        }
        self.set_quit_variable("quit-flag", Value::NIL);
        ReadQuit::Key
    }

    /// Whether this VM's mutator is its process's own, which takes the
    /// process's OS signals: an isolate's interrupt and termination,
    /// `sigusr1' and `sigusr2', the call deadline (`Mutator::process_signals`).
    /// Every VM is made so; an embedder running a second mutator in the same
    /// process makes it without them, and presses it through its own word
    /// (`Vm::quit_signal`).
    pub fn set_process_signals(&mut self, own: bool) {
        self.mutator.process_signals = own;
    }

    /// Share SIGNAL with the host's input thread, the evaluator waiting for
    /// input until the host says it runs a command (`enter_busy').
    pub fn share_quit_signal(&mut self, signal: std::sync::Arc<QuitSignal>) {
        signal.set_busy(false);
        self.mutator.quit = signal;
        self.owner_turns.publish_busy = true;
    }

    /// The host runs a command: a C-g typed from now on quits it.
    pub fn enter_busy(&mut self) {
        self.mutator.quit.set_busy(true);
    }

    /// The host runs non-command work (timers, process filters, background
    /// callbacks): the first C-g queues as a key, and a second while the same
    /// work is still running force-quits it.
    pub fn enter_non_command_busy(&mut self) {
        self.mutator.quit.set_busy_state(BusyState::NonCommand { defer_first: true });
    }

    /// Enter a fresh non-command callback scope, returning the outer
    /// [`BusyState`] (including its `defer_first` flag) to restore on exit.
    pub(crate) fn enter_non_command_scope(&mut self) -> BusyState {
        let prev = self.mutator.quit.busy_state();
        self.mutator.quit.set_busy_state(BusyState::NonCommand { defer_first: true });
        prev
    }

    /// Restore a saved [`BusyState`] from an inner scope or read, keeping
    /// `INPUT_PENDING` intact when restoring to `Idle`.
    pub(crate) fn restore_busy_state(&mut self, state: BusyState) {
        let presses = if state == BusyState::Idle {
            self.mutator.quit.pause_busy()
        } else {
            self.mutator.quit.set_busy_state(state)
        };
        for _ in 0..presses {
            self.handle_interrupt();
        }
    }

    /// Mark idle across a key-sequence read without clearing `INPUT_PENDING`.
    pub(crate) fn pause_busy(&mut self) {
        for _ in 0..self.mutator.quit.pause_busy() {
            self.handle_interrupt();
        }
    }

    /// The host's command ended: a C-g it did not take sets `quit-flag', as
    /// GNU's handle_interrupt does, for the next read (`take_quit_key').
    pub fn leave_busy(&mut self) {
        for _ in 0..self.mutator.quit.set_busy(false) {
            self.handle_interrupt();
        }
    }

    /// Evaluate SOURCE as Lisp a host runs while it waits for a key (GNU's
    /// `read_char` wait: timers, process output, the idle auto-save). A quit
    /// from C-g that ends it, pending as it began or raised inside it, is the
    /// read's quit character (keyboard.c `quit_throw_to_read_char`): it stays
    /// in `quit-flag` for the next read (`take_quit_key`), and the value is
    /// None.
    ///
    /// # Errors
    ///
    /// Any other error SOURCE's evaluation ends with.
    pub fn eval_as_wait(&mut self, source: &str) -> crate::Result<Option<crate::Local<'_>>> {
        // REENTRY(eval_source_raw, boundary): embedder API: the result is a Local borrowing the VM, or none for a quit, whose flag is a constant
        let value = self.as_wait(|vm| vm.eval_source_raw(source))?;
        Ok(value.map(|value| crate::Local::new(self, value)))
    }

    /// RUN as `eval_as_wait` runs its source: a quit that ends it is the
    /// next read's quit character, and the value None.
    pub(crate) fn as_wait<T>(&mut self, run: impl FnOnce(&mut Self) -> crate::Result<T>) -> crate::Result<Option<T>> {
        let (result, quit) = self.quit_watched(run);
        match result {
            Ok(value) => Ok(Some(value)),
            Err(_) if quit => {
                // The quit ends here: nothing further unwinds from it.
                self.mutator.quit_unwinding = false;
                self.set_quit_variable("quit-flag", Value::TRUE);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// keyboard.c read_char between commands: whether a quit is pending, so
    /// that the next key is the quit character, ahead of any queued input.
    /// `quit-flag' is cleared, as read_key_sequence clears it once read
    /// (`inhibit-quit' held the C-g to the end of the command, or it came
    /// after the command's last safepoint, or a timer set it).
    pub fn take_quit_key(&mut self) -> bool {
        if !self.quit_input_pending() {
            return false;
        }
        for _ in 0..self.mutator.quit.take() {
            self.handle_interrupt();
        }
        self.set_quit_variable("quit-flag", Value::NIL);
        true
    }

    /// kbd_buffer_store_event's last step for an input event read while
    /// `throw-on-input' is non-nil.
    pub(crate) fn note_input_for_throw(&mut self) {
        let throw_on_input = self.quit_variables()[2];
        if throw_on_input != Value::NIL {
            self.set_quit_variable("quit-flag", throw_on_input);
        }
    }

    /// Store NAME, a quit or debugger variable, as GNU's C does: no
    /// watcher runs.
    fn set_quit_variable(&mut self, name: &str, value: Value) {
        let slot = self.slot(name);
        // A forwarded object variable always takes a store.
        let _ = self.assign_variable(slot, value);
    }

    /// A C-g a timer, filter or sentinel took into `quit-flag' under its
    /// `inhibit-quit', now free to quit at GNU's next `maybe_quit'.
    pub(crate) fn quit_held(&self) -> bool {
        let [flag, inhibit, _] = self.quit_variables();
        self.mutator.quit.busy() && flag != Value::NIL && inhibit == Value::NIL
    }

    /// subprocess::poll of FDS for at most TIMEOUT, ended by a press or a
    /// debug event (`WaitRecord::input').
    pub(crate) fn poll_quittable(&mut self, fds: &[(std::os::fd::RawFd, i16)], timeout: Option<std::time::Duration>)
                                 -> std::io::Result<Vec<i16>> {
        self.block(&WaitRecord::input(fds.to_vec(), timeout))
    }

    /// Every blocking wait of a turn: WAIT's descriptors and the worker wake
    /// pipe polled until one is ready or its deadline passes, a C-g or debug
    /// event its quit names ending it early, as keyboard input or a signal
    /// wakes GNU's select. While a host shares the signal or a debug event
    /// is armed it goes in slices of [`QUIT_SLICE`]. A worker's wake returns
    /// at once with the events as they are, for the caller to quit
    /// (`worker_quit') or dispatch them; a press or debug event returns no
    /// events, for the caller's next look at the quit. It never signals.
    /// Under a host that parks turns a wait that can block is a fallback,
    /// counted by its site (`Vm::turn_blocks`).
    pub(crate) fn block(&mut self, wait: &WaitRecord) -> std::io::Result<Vec<i16>> {
        if self.session_stopping_at_wait() { return Ok(vec![0; wait.fds.len()]); }
        let left = wait.left();
        if left.is_none_or(|left| !left.is_zero()) { self.count_turn_block(wait.site); }
        let fds = &wait.fds;
        let debug = if wait.debug_events { self.debug_event_mask() } else { 0 };
        // A debug event ends it too, without a host (handle_user_signal
        // interrupts GNU's select).
        let signal = &self.mutator.quit;
        let shared = wait.quit != Quit::Never
            && (std::sync::Arc::strong_count(signal) > 1 || std::sync::Arc::weak_count(signal) != 0);
        let quit = self.mutator.quit.clone();
        let pending = || match wait.quit {
            Quit::Never => false,
            Quit::Pressed => quit.pressed() || quit.terminal_closed(),
            Quit::Due => quit.due() || quit.terminal_closed(),
        };
        let wake = self.worker_wake_fd();
        let set: Vec<_> = fds.iter().copied().chain(wake.map(|fd| (fd, libc::POLLIN))).collect();
        let turn_quit = self.mutator.quit.clone();
        let may_stop = !self.mutator.quit_unwinding && !self.aftermath_held();
        let mut stop = || pending() || (may_stop && turn_quit.terminal_closed())
            || crate::host::user_signal_waiting(debug) || crate::host::interrupt_pending();
        // FDS's events and whether the wake pipe woke it (drained, so an
        // interrupt `inhibit-quit' holds does not wake the next wait).
        let mut poll = |_vm: &mut Self, timeout| -> std::io::Result<(Vec<i16>, bool)> {
            let mut revents = crate::subprocess::poll_retrying(&set, timeout, &mut stop)?;
            let woken = wake.is_some() && revents.pop().is_some_and(|r| r != 0);
            if woken { crate::host::drain_isolate_wake(); }
            Ok((revents, woken))
        };
        if !shared && debug == 0 && (wait.quit == Quit::Pressed || !pending()) {
            return Ok(poll(self, left)?.0);
        }
        loop {
            crate::gap_probe::safepoint(Some(self));
            if pending() || crate::host::user_signal_waiting(debug) {
                return Ok(vec![0; fds.len()]);
            }
            let left = wait.left();
            let (revents, woken) = poll(self, Some(left.map_or(QUIT_SLICE, |left| left.min(QUIT_SLICE))))?;
            if woken || revents.iter().any(|&r| r != 0) || left.is_some_and(|left| left <= QUIT_SLICE) {
                return Ok(revents);
            }
        }
    }

    /// A quit read_char would return as the quit character.
    pub(crate) fn quit_input_pending(&self) -> bool {
        self.mutator.quit.pressed() || self.quit_variables()[0] != Value::NIL
    }

    pub(crate) fn host_input_pending(&mut self) -> bool {
        // A key a `switch-frame' went before is input not yet read.
        self.deferred_event.is_some() || self.with_host_input(|host| host.input_pending()).unwrap_or(false)
    }
}

/// The failure of a primitive whose failures are text when a native poll's
/// escape waits in `propagated_escape` ([`Vm::native_poll_text`]): the
/// engine raises that escape, a quit or `throw-on-input`'s throw.
pub(crate) const ESCAPED: &str = "a native poll's escape is pending";

/// Elements a kernel the engine runs for a primitive (`append`, `min`,
/// `max`, `copy-sequence`, `nreverse`) takes between its polls.
pub(crate) const KERNEL_CHUNK: usize = 1 << 14;

/// Steps between two polls of a long loop: GNU's `rarely_quit` polls
/// every 2^16 steps of a cheap loop, `invisible.rs` every 1024.
pub(crate) const POLL_STEPS: u32 = 1024;

/// A step counter for a loop: true every [`POLL_STEPS`] steps.
#[derive(Default)]
pub(crate) struct Steps(u32);

impl Steps {
    #[inline]
    pub(crate) fn tick(&mut self) -> bool {
        self.0 = self.0.wrapping_add(1);
        self.0.is_multiple_of(POLL_STEPS)
    }
}

/// A loop its quit probe stopped ([`NativeStop`]): it made nothing, and
/// polls (`Vm::native_poll`).
#[derive(Debug)]
pub(crate) struct Stopped;

#[cfg(test)]
#[path = "quit/query_polls_tests.rs"]
pub(crate) mod query_polls;

/// A loop's quit probe, taken from the VM before the loop
/// ([`Vm::native_stop`]): whether a press or a debug event waits that
/// `native_poll` would quit for. It reads one atomic word.
#[derive(Clone)]
pub(crate) struct NativeStop {
    quit: Option<std::sync::Arc<QuitSignal>>,
    /// `inhibit-quit' was non-nil when the probe was made: only a forced quit
    /// (second `C-g' in non-command work) stops the loop.
    inhibited: bool,
    /// `quit-flag` was already set when the probe was made, with
    /// `inhibit-quit` nil: the first ask stops.
    latched: bool,
    debug_events: u8,
}

impl NativeStop {
    /// A probe that never stops: for a loop no quit may reach.
    pub(crate) fn never() -> Self {
        Self { quit: None, inhibited: false, latched: false, debug_events: 0 }
    }

    #[cfg(test)]
    pub(crate) fn with_test_signal(quit: std::sync::Arc<QuitSignal>) -> Self {
        Self { quit: Some(quit), inhibited: false, latched: false, debug_events: 0 }
    }

    /// Whether it may ever say to stop: a probe that cannot needs no
    /// callback installed.
    pub(crate) fn armed(&self) -> bool {
        self.quit.is_some() || self.debug_events != 0
    }

    /// Whether to stop and poll: a press, the current call's deadline or
    /// a debug event, each of which `native_poll` quits for, so a loop
    /// that stops ends in the quit. Where it is armed, a safepoint.
    #[inline]
    pub(crate) fn due(&self) -> bool {
        #[cfg(test)]
        if let Some(due) = query_polls::record() { return due; }
        if self.quit.is_some() { crate::gap_probe::safepoint(None); }
        self.latched
            || self.quit.as_ref().is_some_and(|quit| quit.forced() || (!self.inhibited && (quit.pressed() || quit.deadline_current())))
            || crate::host::user_signal_waiting(self.debug_events)
    }
}

/// What a host keyboard read does about a `C-g' that already arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadQuit {
    None,
    /// Return the quit character.
    Key,
    /// Return nothing: `quit-flag' holds `throw-on-input''s tag.
    Thrown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_age_uses_the_supplied_event_time() {
        let signal = QuitSignal::new();
        let sample = EventTime::from_observed_instant(crate::host::monotonic());
        let started = clock_at(sample);
        signal.since.store(started, Ordering::Relaxed);
        assert_eq!(signal.busy_for_at(sample), Some(Duration::ZERO));
        assert_eq!(signal.busy_for_at(sample.plus(Duration::from_secs(3))), Some(Duration::from_secs(3)));
        signal.set_busy(false);
        assert_eq!(signal.busy_for_at(sample), None);
    }

    #[test]
    fn a_parked_command_keeps_the_mark_from_its_first_park_until_it_ends() {
        let signal = QuitSignal::new();
        signal.set_busy(false);
        let sample = EventTime::from_observed_instant(crate::host::monotonic());
        assert_eq!(signal.busy_mark_for_at(sample), None, "idle, nothing parked");
        signal.set_waiting_owner(7, 31);
        let first = signal.waiting_owners.lock().unwrap()[&7].since;
        let later = sample.plus(Duration::from_secs(2));
        assert!(signal.busy_mark_for_at(later).is_some_and(|age| age >= Duration::from_secs(1)), "parked: marked");
        assert_eq!(signal.busy_owners(), vec![31]);
        signal.set_busy(true);
        signal.set_waiting_owner(7, 31);
        signal.set_busy(false);
        assert_eq!(signal.waiting_owners.lock().unwrap()[&7].since, first, "run on and parked again: since its first park");
        assert_eq!(signal.busy_owners(), vec![31]);
        signal.end_waiting(7);
        assert_eq!((signal.busy_owners(), signal.busy_mark_for_at(later)), (vec![], None), "ended: unmarked");
        assert_eq!(signal.busy_for_at(later), None, "the evaluator's own age ignores parked commands");
    }

    #[test]
    fn a_press_goes_to_a_busy_evaluator_and_a_waiting_one_reads_it() {
        let signal = QuitSignal::new();
        assert!(signal.interrupt() && signal.interrupt());
        assert_eq!(signal.set_busy(false), 2, "presses not taken go to the wait");
        assert!(!signal.interrupt(), "a waiting evaluator reads the key itself");
        assert_eq!(signal.busy_for(), None);
        signal.set_busy(true);
        assert!(signal.interrupt());
        assert_eq!(signal.take(), 1);
        assert_eq!(signal.take(), 0);
    }

    #[test]
    fn a_busy_span_starts_when_the_evaluator_leaves_its_wait() {
        let signal = QuitSignal::new();
        signal.set_busy(false);
        let before = clock();
        signal.set_busy(true);
        let started = signal.since.load(Ordering::Relaxed);
        assert!((before..=clock()).contains(&started), "stamped as it became busy");
        signal.set_busy(true);
        assert_eq!(signal.since.load(Ordering::Relaxed), started, "already busy: the same span");
        assert!(signal.busy_for().is_some());
        signal.set_busy(false);
        assert_eq!(signal.busy_for(), None, "waiting: not busy at all");
        let resumed = clock();
        signal.set_busy(true);
        assert!(signal.since.load(Ordering::Relaxed) >= resumed, "the next span starts anew");
    }

    /// Racing presses against the evaluator leaving busy: each press is
    /// either counted and returned by the transition, or refused (and so
    /// queued as a key by the host), never lost or doubled.
    #[test]
    fn presses_racing_the_wait_are_never_lost() {
        let signal = std::sync::Arc::new(QuitSignal::new());
        let presser = {
            let signal = signal.clone();
            std::thread::spawn(move || (0..20_000).filter(|_| !signal.interrupt()).count() as u32)
        };
        let mut taken = 0;
        for i in 0..20_000 {
            taken += if i % 2 == 0 { signal.set_busy(false) } else { signal.set_busy(true); signal.take() };
        }
        taken += signal.set_busy(false);
        let refused = presser.join().unwrap();
        assert_eq!(taken + refused, 20_000);
    }

    #[test]
    fn non_command_defers_first_quit_and_forces_second() {
        let signal = QuitSignal::new();
        signal.set_busy_state(BusyState::NonCommand { defer_first: true });
        assert_eq!(signal.busy_state(), BusyState::NonCommand { defer_first: true });
        assert!(!signal.interrupt(), "first C-g queues during non-command work");
        assert_eq!(signal.busy_state(), BusyState::NonCommand { defer_first: false });
        assert!(!signal.pressed() && !signal.forced());
        // Saving and restoring across a nested read preserves `defer_first: false`.
        let saved = signal.busy_state();
        assert_eq!(signal.pause_busy(), 0);
        assert_eq!(signal.busy_state(), BusyState::Idle);
        signal.set_busy_state(saved);
        assert_eq!(signal.busy_state(), BusyState::NonCommand { defer_first: false });
        assert!(signal.interrupt(), "second C-g while still running takes and force-quits");
        assert!(signal.pressed() && signal.forced());
        assert_eq!(signal.set_busy(false), 1);
        assert!(!signal.busy() && !signal.forced());

        signal.set_busy_state(BusyState::NonCommand { defer_first: true });
        assert!(!signal.interrupt(), "fresh non-command span defers first C-g again");
        assert!(signal.interrupt(), "second C-g force-quits");
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;
    use std::time::Duration;

    fn wait_due(signal: &QuitSignal) -> bool {
        (0..100).any(|_| { std::thread::sleep(Duration::from_millis(5)); signal.due() })
    }

    /// One test, as the deadline is one per process: the current call's
    /// passed deadline is taken once; a call that ended first leaves none;
    /// one that passed while not taken is retired at the call's end.
    #[test]
    fn a_deadline_reaches_only_its_own_call() {
        let signal = std::sync::Arc::new(QuitSignal::new());
        crate::host::call_deadline::arm(signal.clone(), 1, Duration::from_millis(10));
        assert!(wait_due(&signal), "the deadline passed");
        assert!(!signal.pressed(), "a deadline is no key press");
        assert!(signal.take_deadline(), "taken by its call");
        assert!(!signal.due(), "taken once");
        crate::host::call_deadline::disarm(&signal);

        crate::host::call_deadline::arm(signal.clone(), 2, Duration::from_millis(30));
        crate::host::call_deadline::disarm(&signal);
        assert!(!wait_due(&signal), "an ended call's deadline never fires");

        crate::host::call_deadline::arm(signal.clone(), 3, Duration::from_millis(5));
        assert!(wait_due(&signal));
        crate::host::call_deadline::disarm(&signal);
        assert!(!signal.due(), "retired with its call");
        crate::host::call_deadline::arm(signal.clone(), 4, Duration::from_secs(60));
        assert!(!signal.take_deadline(), "a later call takes nothing of an earlier one's");
        crate::host::call_deadline::disarm(&signal);
    }

    #[test]
    fn leaving_busy_keeps_a_passed_deadline_for_the_call() {
        let signal = QuitSignal::new();
        signal.set_deadline(true);
        signal.set_busy(false);
        assert!(signal.due(), "a wait inside the call keeps it");
        signal.set_busy(true);
        assert!(signal.due(), "and the call has it when it runs again");
    }
}

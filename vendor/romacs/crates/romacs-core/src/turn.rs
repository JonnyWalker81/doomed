//! Turn and wait types the VM's command loop parks and resumes turns with.
//!
//! A turn is a command, and later hooks, timers and process callbacks. It
//! claims the buffers it writes (`claims`), and may park at a [`Wait`]
//! holding them until it is woken.

use std::os::fd::RawFd;
use std::time::Instant;

/// A turn the core started: a command, and later hooks, timers and process
/// callbacks. The core allocates it before the turn runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TurnId(pub u64);

/// A buffer, by the serial it got when it was made. An indirect buffer is
/// named by its base's, since the family shares one text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BufferId(pub u64);

/// What a turn waits on when it gives the core back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Until one of FDS has its poll events, or DEADLINE passes; no fds and
    /// a deadline is a sleep. The client keeps the fds and reads them.
    Poll {
        fds: Vec<(RawFd, i16)>,
        deadline: Option<Instant>,
    },
    /// Until the buffer's claim is handed to this turn.
    Buffer(BufferId),
}

/// Why a parked turn resumes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Woke {
    /// Its poll returned: each fd's events, all zero when the deadline passed.
    Polled(Vec<i16>),
    /// The buffer it waited on is now claimed for it.
    Claimed(BufferId),
    /// C-g in its buffer: it quits at this wait.
    Quit,
}

/// How far a turn got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// It ended; the core releases its claims.
    Done,
    /// It is parked, holding its claims, until the wait ends.
    Waiting(Wait),
}

/// A claim refused: another turn writes the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Busy {
    pub holder: TurnId,
}

//! What a terminal's program reports beside its grid: shell command marks
//! (OSC 133), hyperlinks (OSC 8), program status (OSC 7501), progress
//! (OSC 9;4), notifications (OSC 9 and 99) and a resume command (OSC 7577).
//! A publication carries it; the binding keeps the level state and queues
//! what changed for Lisp to drain.

use std::ops::Range;
use std::sync::Arc;

/// What a program says it is doing (OSC 7501 `state=`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub enum TerminalProgramState {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
}

impl TerminalProgramState {
    const ALL: [Self; 5] = [Self::Idle, Self::Working, Self::Blocked, Self::Done, Self::Error];

    /// The state's name, as OSC 7501 and Lisp spell it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Error => "error",
        }
    }

    /// The state NAME spells, if any.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.name() == name)
    }

    /// The state's wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The state wire CODE names, if any.
    #[must_use]
    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.code() == code)
    }
}

/// A program's reported status (OSC 7501).
#[derive(Clone, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct TerminalProgramStatus {
    pub state: TerminalProgramState,
    pub message: Option<String>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub id: Option<String>,
}

/// How a progress bar shows (OSC 9;4 states 1 to 4; 0 clears it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub enum TerminalProgressState {
    Normal,
    Error,
    Indeterminate,
    Paused,
}

impl TerminalProgressState {
    /// The state's name, as Lisp spells it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Error => "error",
            Self::Indeterminate => "indeterminate",
            Self::Paused => "paused",
        }
    }

    /// The OSC 9;4 state number, 1 to 4.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8 + 1
    }

    /// The state OSC 9;4 CODE names; 0 (clear) and unknown codes name none.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Normal),
            2 => Some(Self::Error),
            3 => Some(Self::Indeterminate),
            4 => Some(Self::Paused),
            _ => None,
        }
    }
}

/// A progress bar (OSC 9;4): its state and percent, 0 to 100.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct TerminalProgress {
    pub state: TerminalProgressState,
    pub percent: Option<u8>,
}

/// A desktop notification a program asked for (OSC 9 or 99).
#[derive(Clone, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct TerminalNotification {
    pub title: String,
    pub body: Option<String>,
}

/// How to start the program again (OSC 7577), as a command line or argv.
#[derive(Clone, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct TerminalResume {
    pub command: Option<String>,
    pub argv: Vec<String>,
    pub directory: Option<String>,
}

/// One shell command's marks (OSC 133), as byte offsets into the primary
/// screen's transcript: where its prompt starts (A), where its input starts
/// (B), where its output starts (C) and where it finished (D).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct TerminalCommand {
    pub prompt: Option<usize>,
    pub input: Option<usize>,
    pub output: Option<usize>,
    pub done: Option<usize>,
    pub exit: Option<i32>,
}

/// A hyperlink (OSC 8) over BYTES of a delta's new text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalLinkRun {
    pub bytes: Range<usize>,
    pub uri: Arc<str>,
}

/// What a publication reports beside its grids.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalSideband {
    /// The OSC 7 host of `cwd`, when it is not this machine.
    pub cwd_host: Option<String>,
    pub status: Option<TerminalProgramStatus>,
    pub progress: Option<TerminalProgress>,
    pub resume: Option<TerminalResume>,
    /// The exits of the commands finished (OSC 133;D after output started)
    /// since the last publication, in order.
    pub completions: Vec<Option<i32>>,
    /// Notifications since the last publication.
    pub notifications: Vec<TerminalNotification>,
    /// The commands whose marks are still on the primary screen, oldest first.
    pub commands: Vec<TerminalCommand>,
}

/// A binding's sideband level state and the changes Lisp has not drained.
#[derive(Default, romacs_snapshot::Snapshot)]
pub(crate) struct SidebandState {
    pub(crate) cwd_host: Option<String>,
    pub(crate) status: Option<TerminalProgramStatus>,
    pub(crate) progress: Option<TerminalProgress>,
    pub(crate) resume: Option<TerminalResume>,
    pub(crate) commands: Vec<TerminalCommand>,
    /// Whether a publication was applied: the first one's resume command
    /// is news even when none, replacing one a desktop restored.
    pub(crate) published: bool,
    /// Whether a hyperlink was ever published to the binding's buffers.
    pub(crate) linked: bool,
    pub(crate) events: SidebandEvents,
}

/// Sideband changes waiting for Lisp.
#[derive(Default, romacs_snapshot::Snapshot)]
#[expect(clippy::struct_excessive_bools, reason = "independent pending-change flags Lisp drains together")]
pub(crate) struct SidebandEvents {
    pub(crate) status: bool,
    pub(crate) progress: bool,
    pub(crate) resume: bool,
    pub(crate) output: bool,
    /// The exits of the finished commands, in order, at most [`MAX_COMPLETIONS`].
    pub(crate) completions: Vec<Option<i32>>,
    pub(crate) notifications: Vec<TerminalNotification>,
}

/// The most command completions kept for Lisp; older ones are dropped.
pub(crate) const MAX_COMPLETIONS: usize = 64;

impl SidebandEvents {
    pub(crate) fn any(&self) -> bool {
        self.status || self.progress || self.resume || self.output || !self.completions.is_empty() || !self.notifications.is_empty()
    }
}

impl SidebandState {
    /// Take publication SIDEBAND's level state, queueing what changed; returns
    /// whether the OSC 7 host changed.
    pub(crate) fn apply(&mut self, sideband: TerminalSideband) -> bool {
        let events = &mut self.events;
        events.status |= replace_if_changed(&mut self.status, sideband.status);
        events.progress |= replace_if_changed(&mut self.progress, sideband.progress);
        let first = !std::mem::replace(&mut self.published, true);
        events.resume |= replace_if_changed(&mut self.resume, sideband.resume) || first;
        events.completions.extend(sideband.completions);
        let excess = events.completions.len().saturating_sub(MAX_COMPLETIONS);
        events.completions.drain(..excess);
        events.notifications.extend(sideband.notifications);
        self.commands = sideband.commands;
        replace_if_changed(&mut self.cwd_host, sideband.cwd_host)
    }
}

/// Sideband changes taken for Lisp: which kinds changed, with the level
/// state each changed kind now reports.
pub(crate) struct SidebandDrain {
    pub(crate) events: SidebandEvents,
    pub(crate) status: Option<TerminalProgramStatus>,
    pub(crate) progress: Option<TerminalProgress>,
    pub(crate) resume: Option<TerminalResume>,
}

impl SidebandState {
    /// Take the queued changes with the level state they report.
    pub(crate) fn drain(&mut self) -> SidebandDrain {
        SidebandDrain {
            events: std::mem::take(&mut self.events),
            status: self.status.clone(),
            progress: self.progress,
            resume: self.resume.clone(),
        }
    }
}

fn replace_if_changed<T: PartialEq>(slot: &mut T, value: T) -> bool {
    if *slot == value {
        return false;
    }
    *slot = value;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_round_trip_their_names_and_codes() {
        for state in TerminalProgramState::ALL {
            assert_eq!(TerminalProgramState::parse(state.name()), Some(state));
            assert_eq!(TerminalProgramState::from_code(state.code()), Some(state));
        }
        assert_eq!(TerminalProgressState::from_code(0), None);
        assert_eq!(TerminalProgressState::from_code(TerminalProgressState::Paused.code()), Some(TerminalProgressState::Paused));
    }

    #[test]
    fn apply_queues_only_what_changed_and_each_finished_command_once() {
        let mut state = SidebandState::default();
        let status = TerminalProgramStatus {
            state: TerminalProgramState::Working, message: None, progress: Some(5), app: None, id: None,
        };
        let sideband = TerminalSideband { status: Some(status), completions: vec![Some(1), Some(2)], ..TerminalSideband::default() };
        state.apply(sideband.clone());
        assert!(state.events.status && state.events.resume && !state.events.progress, "the first resume is news even when none");
        assert_eq!(state.events.completions, [Some(1), Some(2)]);
        state.events = SidebandEvents::default();
        state.apply(TerminalSideband { completions: Vec::new(), ..sideband });
        assert!(!state.events.any());
        for _ in 0..40 {
            state.apply(TerminalSideband { completions: vec![None, Some(7)], ..TerminalSideband::default() });
        }
        assert_eq!((state.events.completions.len(), state.events.completions.last()), (MAX_COMPLETIONS, Some(&Some(7))));
    }
}

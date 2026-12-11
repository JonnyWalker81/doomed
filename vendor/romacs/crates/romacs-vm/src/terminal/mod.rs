//! Native terminal host seam, bindings, viewport tracking, and key passthrough.

pub(crate) mod binding;
pub(crate) mod edits;
pub(crate) mod keys;
pub(crate) mod links;
pub(crate) mod passthrough;
pub(crate) mod sideband;
pub(crate) mod style;
pub(crate) mod viewport;

pub use edits::{TerminalBatch, TerminalDelta, TerminalEdit, TerminalPublication};
pub use sideband::{
    TerminalCommand, TerminalLinkRun, TerminalNotification, TerminalProgramState, TerminalProgramStatus, TerminalProgress,
    TerminalProgressState, TerminalResume, TerminalSideband,
};
pub use keys::{
    KITTY_DISAMBIGUATE, KITTY_REPORT_ALL_KEYS, KITTY_REPORT_ALTERNATE, KITTY_REPORT_EVENTS, KITTY_REPORT_TEXT,
    MOUSE_DRAG, MOUSE_MOTION, MOUSE_REPORT_CLICK, MOUSE_SGR, TerminalKeyMode,
};
pub use style::{DEFAULT_ANSI, TerminalColor, TerminalCursorShape, TerminalFallback, TerminalPalette, TerminalStyle, TerminalStyleRun, TerminalUnderline, dim};

/// Helper attachment progress for a terminal session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalAttachStatus {
    #[default]
    Connected,
    Pending,
    Failed,
}

/// Small protocol state for input routing; independent of transcript materialization.
#[expect(clippy::struct_excessive_bools, reason = "flat terminal wire state flags")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalInputState {
    pub running: bool,
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    pub alternate_screen: bool,
    /// Monotonic generation incremented on every alternate-screen transition.
    pub screen_gen: u64,
    /// Whether the shell's own process group is the PTY's foreground one.
    pub shell_foreground: bool,
    pub focus_events: bool,
    pub mouse_mode: u8,
    pub kitty_flags: u8,
    pub cursor_shape: TerminalCursorShape,
    pub attach_state: TerminalAttachStatus,
}

impl TerminalInputState {
    #[must_use]
    pub const fn key_mode(self) -> TerminalKeyMode {
        TerminalKeyMode { application_cursor: self.application_cursor, kitty_flags: self.kitty_flags }
    }
}

/// Per-evaluator native terminal service. Calls must not evaluate Lisp.
pub trait TerminalHost {
    /// Start a terminal running SHELL in DIRECTORY with COLUMNS by ROWS.
    ///
    /// # Errors
    /// Returns an error if dimensions are invalid or spawning the helper fails.
    fn create(&mut self, shell: &str, directory: &str, columns: u16, rows: u16) -> Result<u64, String>;

    /// Adopt a terminal running behind its helper's control socket (and optional PTY master).
    ///
    /// # Errors
    /// Returns an error if the host does not support adoption or attaching fails.
    fn adopt(
        &mut self,
        _control: std::os::fd::OwnedFd,
        _pty: Option<std::os::fd::OwnedFd>,
        _columns: u16,
        _rows: u16,
    ) -> Result<u64, String> {
        Err("This terminal host adopts no helper process".into())
    }

    /// Write raw BYTES to SESSION's PTY.
    ///
    /// # Errors
    /// Returns an error if SESSION is unknown or closed.
    fn send(&mut self, session: u64, bytes: &[u8]) -> Result<(), String>;

    /// Send input from a displayed screen; returns false if the host already switched screens.
    ///
    /// # Errors
    /// Returns an error if SESSION is unknown or closed.
    fn send_on_screen(&mut self, session: u64, alternate: bool, screen_gen: u64, bytes: &[u8]) -> Result<bool, String> {
        let state = self.input_state(session)?;
        if state.alternate_screen != alternate || state.screen_gen != screen_gen {
            return Ok(false);
        }
        self.send(session, bytes)?;
        Ok(true)
    }

    /// Resize SESSION's PTY to COLUMNS by ROWS.
    ///
    /// # Errors
    /// Returns an error if SESSION is unknown or dimensions are invalid.
    fn resize(&mut self, session: u64, columns: u16, rows: u16) -> Result<(), String>;

    /// Snapshot SESSION's lightweight input state.
    ///
    /// # Errors
    /// Returns an error if SESSION is unknown.
    fn input_state(&mut self, session: u64) -> Result<TerminalInputState, String>;

    /// Drain session identities whose native state changed since the last pass.
    fn changed_sessions(&mut self) -> Vec<u64>;

    /// Read SESSION's next publication, if any.
    ///
    /// # Errors
    /// Returns an error if SESSION is unknown.
    fn publication(&mut self, session: u64) -> Result<TerminalPublication, String>;

    /// Acknowledge or reject a publication REVISION.
    ///
    /// # Errors
    /// Returns an error if SESSION is unknown or writing the acknowledgement fails.
    fn published(&mut self, _session: u64, _revision: u64, _applied: bool) -> Result<(), String> {
        Ok(())
    }

    /// Close SESSION and release its native resources.
    ///
    /// # Errors
    /// Returns an error if SESSION is unknown.
    fn close(&mut self, session: u64) -> Result<(), String>;

    /// `(fulls, deltas)` for transport diagnostics, if supported.
    fn transport_counts(&mut self, _session: u64) -> Option<(u64, u64)> {
        None
    }

    /// Protocol version spoken by SESSION's helper process, if applicable.
    fn helper_version(&mut self, _session: u64) -> Option<u16> {
        None
    }

    /// Last handshake error for SESSION if attachment failed.
    fn attach_error(&mut self, _session: u64) -> Option<String> {
        None
    }
}

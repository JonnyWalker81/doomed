//! The session's web pages, behind a host: the VM's side of the browser
//! helper (`romacs-browser`), which the embedder runs (romacs-vm-gui's
//! `browser_service.rs`). The VM names pages by id and never sees the
//! helper's records: these types are its own, and the host converts.
//!
//! No call here evaluates Lisp. A synchronous call to a page (a `DevTools`
//! method, a wait for its load) is a request whose answer arrives on a
//! descriptor the VM waits on with its turn parked
//! (`prim/leaf/browser_wait.rs`); page events queue in the host, which sets
//! a shared flag, so the idle round asks one atomic load before it calls
//! `romacs--browser-dispatch` (`command_loop/idle.rs`).
use crate::Vm;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A page's state as the host's mirror last saw it.
#[derive(Clone, Debug, Default, PartialEq)]
#[expect(clippy::struct_excessive_bools, reason = "independent page flags, as the helper reports them")]
pub struct BrowserPageState {
    pub url: String,
    pub title: String,
    pub loading: bool,
    /// 0.0 to 1.0.
    pub progress: f32,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    /// The focused element takes text.
    pub editable_focus: bool,
    /// Its helper is gone, or it crashed: nothing more will change.
    pub dead: bool,
}

/// What happened to a page: a change of state (one per drain, the latest),
/// or an edge in its life.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BrowserEventKind {
    #[default]
    State,
    LoadFinished,
    LoadFailed,
    Crashed,
    /// The helper ended under the page.
    Dead,
    /// No helper could start for the page; the event's message says why.
    StartFailed,
    Closed,
    /// The page asks the user something and waits for the answer
    /// (`BrowserHost::answer`); the event's fields say what.
    Prompt,
    /// The page no longer waits on a prompt: it closed, moved on, crashed.
    PromptGone,
    /// A download of the page changed (one per drain, the latest).
    Download,
    /// The page opened a page of its own (a popup, a link to a new tab):
    /// the fields name it (`:popup-page`), its URL and where it wants
    /// to be shown (`:disposition`).
    Popup,
}

impl BrowserEventKind {
    /// The event's type as Lisp reads it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            BrowserEventKind::State => "state",
            BrowserEventKind::LoadFinished => "load-finished",
            BrowserEventKind::LoadFailed => "load-failed",
            BrowserEventKind::Crashed => "crashed",
            BrowserEventKind::Dead => "dead",
            BrowserEventKind::StartFailed => "start-failed",
            BrowserEventKind::Closed => "closed",
            BrowserEventKind::Prompt => "prompt",
            BrowserEventKind::PromptGone => "prompt-gone",
            BrowserEventKind::Download => "download",
            BrowserEventKind::Popup => "popup",
        }
    }
}

/// One event of PAGE: a `State` carries the page's state, an edge its
/// STATUS (an HTTP status, an error code, a termination status, or 0), and
/// a failed start the MESSAGE the user should read. A prompt, a download
/// or a popup carries its FIELDS instead, each a keyword's name and its value: the VM
/// passes them to Lisp as they are, and only Lisp reads their kinds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrowserEvent {
    pub page: u64,
    pub kind: BrowserEventKind,
    pub status: i64,
    pub state: Option<BrowserPageState>,
    pub message: Option<String>,
    pub fields: Vec<(&'static str, BrowserField)>,
}

/// A value in a prompt's or a download's fields, as Lisp reads it.
#[derive(Clone, Debug, PartialEq)]
pub enum BrowserField {
    Int(i64),
    Text(String),
    Texts(Vec<String>),
    /// A symbol: a prompt's type, a download's status.
    Symbol(&'static str),
    Flag(bool),
}

/// What to do to a running download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserDownloadAction {
    Cancel,
    Pause,
    Resume,
}

/// How a page moves through its history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserGo {
    Back,
    Forward,
    Reload,
    Stop,
}

/// A page to open, and where its helper comes from when none runs yet.
#[derive(Clone, Debug, PartialEq)]
pub struct BrowserOpen {
    pub url: String,
    /// Device pixels, and the scale of the window showing it.
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub hidden: bool,
    /// The directories to look for a CEF runtime in, in order.
    pub cef_path: Vec<PathBuf>,
    /// The persistent profile; None for a temporary one.
    pub profile: Option<PathBuf>,
    /// The helper program; None for `romacs-browser` beside the executable.
    pub helper: Option<PathBuf>,
}

/// The helper as the session knows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserStatus {
    pub running: bool,
    /// A helper is being started.
    pub starting: bool,
    /// The pages the session holds, live or dead and not yet closed.
    pub pages: usize,
    /// The CEF directory the helper runs from, and its version.
    pub cef_dir: Option<String>,
    pub cef_version: Option<String>,
    /// Something the user should know of a running helper: a temporary
    /// profile in place of a locked one.
    pub note: Option<String>,
    /// Why a window's helper runs headless, its pages painting nothing
    /// the window shows; None when it paints for the window, and in a
    /// session with no display.
    pub headless: Option<String>,
    /// The paints copied and delivered into bound page surfaces, and those
    /// dropped (unbound, no GPU, stale binding, or import error), since the
    /// session started.
    pub paints: u64,
    pub paints_dropped: u64,
    /// Why the last start failed, as plain text.
    pub error: Option<String>,
}

/// A request in flight: its id, and a descriptor that becomes readable
/// once its answer (or the helper's death) is in.
#[derive(Debug)]
pub struct BrowserTicket {
    pub id: u64,
    pub ready: OwnedFd,
}

/// One press of a key on a page: its Windows key code (Chromium's
/// `VKEY_*`, 0 for a key with none), its modifiers (Emacs's Meta is Alt),
/// the text it types (empty for none), and any Chromium editing commands
/// the press runs (empty for a plain key).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserKey {
    pub code: u16,
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub text: String,
    pub commands: Vec<String>,
}

/// A mouse button: Emacs's 1, 2 and 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserButton {
    Left,
    Middle,
    Right,
}

/// What the pointer did on a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserPointer {
    Move,
    /// BUTTON went down, the CLICKS-th time in a row.
    Down { button: BrowserButton, clicks: u8 },
    Up { button: BrowserButton, clicks: u8 },
    /// The wheel turned DX, DY CSS pixels, positive DY scrolling up.
    Wheel { dx: i32, dy: i32 },
    Leave,
}

/// The pointer's ACTION at (X, Y) of a page's view, in CSS pixels, with
/// its modifiers (Emacs's Meta is Alt).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrowserMouse {
    pub action: BrowserPointer,
    pub x: i32,
    pub y: i32,
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
}

/// The embedder's browser. Its pages are its own; the VM holds ids.
/// Each failing call's error is the message Lisp signals.
#[expect(clippy::missing_errors_doc, reason = "every error is the message Lisp signals, said once above")]
pub trait BrowserHost {
    /// Open a page, and start a helper for it if none runs: its id, at
    /// once. Its requests wait for the helper; a helper that cannot start
    /// ends the page with a `StartFailed` event.
    fn open(&mut self, open: &BrowserOpen) -> Result<u64, String>;
    fn navigate(&mut self, page: u64, url: &str) -> Result<(), String>;
    fn go(&mut self, page: u64, go: BrowserGo) -> Result<(), String>;
    fn resize(&mut self, page: u64, width: u32, height: u32, scale: f32) -> Result<(), String>;
    fn set_hidden(&mut self, page: u64, hidden: bool) -> Result<(), String>;
    fn focus(&mut self, page: u64, focused: bool) -> Result<(), String>;
    /// Press KEY on PAGE: down, its text, up.
    fn key(&mut self, page: u64, key: &BrowserKey) -> Result<(), String>;
    /// Type TEXT into PAGE's focused element at once.
    fn text(&mut self, page: u64, text: &str) -> Result<(), String>;
    /// Do the pointer's MOUSE on PAGE.
    fn mouse(&mut self, page: u64, mouse: &BrowserMouse) -> Result<(), String>;
    /// Close PAGE: a `Closed` event follows, and the page leaves. A dead
    /// page stays, with its last state, until it is closed.
    fn close(&mut self, page: u64) -> Result<(), String>;
    /// PAGE's state from the mirror; never waits.
    fn page_state(&mut self, page: u64) -> Result<BrowserPageState, String>;
    /// Whether PAGE's last load (from its open, a navigation, a move in its
    /// history) has ended: finished, failed, or the page is dead.
    fn settled(&mut self, page: u64) -> Result<bool, String>;
    /// Call the `DevTools` METHOD with PARAMS (a JSON object) on PAGE.
    fn call(&mut self, page: u64, method: &str, params: &str) -> Result<BrowserTicket, String>;
    /// The answer to request ID once it is in: the result's JSON, or the
    /// error's message. Taking it retires the request.
    fn take_reply(&mut self, id: u64) -> Option<Result<String, String>>;
    /// Give up request ID: its late answer is dropped.
    fn cancel(&mut self, id: u64);
    /// Answer prompt PROMPT (a `Prompt` event's `:prompt`): OK with VALUES
    /// (a script prompt's text, the files chosen, a user and password, a
    /// download's path), or not (cancel, deny). A prompt the page no
    /// longer waits on is an error.
    fn answer(&mut self, prompt: u64, ok: bool, values: &[String]) -> Result<(), String>;
    /// Do ACTION to DOWNLOAD (a `Download` event's `:download`).
    fn download(&mut self, download: u64, action: BrowserDownloadAction) -> Result<(), String>;
    /// A ticket readable at PAGE's next change of state or event.
    fn watch(&mut self, page: u64) -> Result<BrowserTicket, String>;
    fn unwatch(&mut self, id: u64);
    /// The queued events, drained: a page's changes of state as one.
    fn take_events(&mut self) -> Vec<BrowserEvent>;
    fn status(&mut self) -> BrowserStatus;
    /// The directory holding the first CEF runtime among DIRS, found as a
    /// start finds it; no helper starts.
    fn cef_runtime(&mut self, dirs: &[std::path::PathBuf]) -> Option<std::path::PathBuf>;
    /// End the helper: every page is dead, and the next open starts another.
    fn shutdown(&mut self);
    /// The flag the host sets while events are queued, read without it.
    fn pending_flag(&mut self) -> Arc<AtomicBool>;
}

/// The attached browser: its host, and its flag read without the host.
pub(crate) struct Browser {
    pub(crate) host: Box<dyn BrowserHost>,
    pub(crate) pending: Arc<AtomicBool>,
}

impl Vm {
    /// Attach the browser service (None detaches it).
    pub fn set_browser_host(&mut self, host: Option<Box<dyn BrowserHost>>) {
        let browser = host.map(|host| {
            let mut host = Box::new(crate::host_calls::Counted(host)) as Box<dyn BrowserHost>;
            Browser { pending: host.pending_flag(), host }
        });
        self.ui_set(browser, |ui| &mut ui.browser);
    }

    /// Whether page events wait for `romacs--browser-dispatch`: one load.
    pub fn browser_events_pending(&self) -> bool {
        self.ui_ref(|ui| ui.browser.as_ref().is_some_and(|browser| browser.pending.load(Ordering::Acquire))).unwrap_or(false)
    }

    /// F on the browser service, or the error a browser call gives without one.
    pub(crate) fn with_browser_host<R>(&mut self, f: impl FnOnce(&mut (dyn BrowserHost + 'static)) -> R) -> Result<R, String> {
        self.ui(|ui| ui.browser.as_mut().map(|browser| f(browser.host.as_mut()))).flatten()
            .ok_or_else(|| "No browser service in this session".into())
    }
}

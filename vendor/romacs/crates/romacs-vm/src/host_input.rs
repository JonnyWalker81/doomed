//! Keyboard input read in the middle of an evaluation: the wait in GNU's
//! keyboard.c `read_char' (redisplay, then `wait_reading_process_output').
//!
//! GNU prompts by recursion: `read_minibuf' runs a recursive edit whose
//! `read_char' redisplays and blocks for a key while every outer C frame stays
//! suspended on the native stack. VM2 has the same shape. The Lisp half of
//! `read-from-minibuffer' (prims/minibuf.el) calls `romacs--read-host-event'
//! for each key; that primitive is lent from its engine as `load' is
//! (threaded.rs `loader_body'): the waiting engines are suspended, their
//! registers and code traced, so a redisplay that runs Lisp (a mode-line
//! `:eval') executes in its own engine and may collect. The wait is
//! orchestration (`crate::brand`, `wait_for_event'): it holds no `Value', its
//! Lisp runs in requests, and the host sees only plain frame data and answers
//! with plain events.
//!
//! A VM with no host attached keeps batch GNU's behaviour: the primitive
//! returns nil (end of input) and `read-from-minibuffer' still signals
//! `(end-of-file "Error reading from stdin")' outside a keyboard macro.
use crate::brand::{Gc, Mx};
use crate::gc::RootFrame;
use crate::loader::Out;
use crate::{CommandEvent, Result, Value, Vm, quit, threaded};

/// keyboard.c quit_char: C-g. `set-quit-char' changes it only for a text
/// terminal, which Romacs has none of.
pub const QUIT_CHAR: i64 = 7;

/// One redisplay request: the frozen frame, the selected window's id, and
/// how long freezing the frame took (for latency traces).
pub struct HostFrame<'a> {
    pub frame: romacs_layout_input::FrameSnapshot,
    pub selected: u64,
    /// The minibuffer window's id: its snapshot is the frame's last
    /// window, or a child frame's when one hosts it.
    pub minibuffer: u64,
    pub snapshot: std::time::Duration,
    /// The pending command step's window in this frame (`Vm::typing_picture`),
    /// for the host to say what it painted of it.
    pub typing: Option<crate::TypingPicture>,
    /// The frame is the first to show a native key's effect
    /// (`Vm::typing_awaits_frame`): the host submits it as such.
    pub input: bool,
    /// The host's receipt for the scene it submitted, left None when it
    /// submitted none: either settles the pending step (typing.rs).
    pub submission: &'a mut Option<romacs_display_protocol::submission::SubmissionReceipt>,
    /// The text animations drawn over this frame (`Vm::text_animations').
    pub text_animations: Vec<(u64, romacs_display_protocol::text_animation::TextAnimation)>,
    /// The selected window's buffer's width rule, which a host painting in
    /// character cells (a terminal) counts a character's columns by, as
    /// the VM's own motion and measuring do. Read it within `redisplay`:
    /// it names the VM's tables.
    pub columns: crate::WidthRule,
}

/// What the host answers a read with.
#[derive(Clone, Debug, PartialEq)]
pub enum HostEvent {
    /// A complete input event, GNU's encoding (an integer or a symbol name).
    Key(CommandEvent),
    /// A key from the platform, with the instant it was delivered
    /// (`InputDelivery::ingress`): the command step reading it claims it.
    NativeKey(CommandEvent, romacs_display_protocol::frame_time::EventTime),
    /// The frame was resized; the read redisplays and keeps waiting.
    Resize { width: u32, height: u32 },
    /// The frame is gone: the read signals `quit' so every level unwinds.
    Closed,
    /// Native background state changed.
    Background,
    /// A descriptor `HostInput::watch_processes' named is ready: the read
    /// ends as a timeout does, for Lisp to read it.
    Process,
    /// The read's time limit passed first.
    Timeout,
    /// The frame gained (true) or lost focus: keyboard.c's FOCUS_IN_EVENT
    /// and FOCUS_OUT_EVENT, read as GNU's special events.
    Focus(bool),
    /// The renderer's event about native model ID, read as the special
    /// event `(romacs-model ID TYPE PLIST)` (`display_host/models.rs`).
    Model { id: u32, event: romacs_display_protocol::model::ModelEvent },
    /// The renderer's event about document view ID, read as the special
    /// event `(romacs-document ID TYPE PLIST)` (`display_host/documents.rs`).
    Document { id: u32, event: romacs_display_protocol::document::DocumentEvent },
}

/// The embedder's keyboard, screen, and optional native clipboard.
pub trait HostInput {
    /// True when an event is already queued. GNU's `read_char' does not
    /// redisplay while input is pending (keyboard.c, `detect_input_pending').
    fn input_pending(&mut self) -> bool;
    /// True when a key press is queued: what ends an idle collection while
    /// it is still marking (`Vm::collect_garbage_until_key'). A host that
    /// cannot tell keys from other events answers whether any is queued.
    fn key_pending(&mut self) -> bool {
        self.input_pending()
    }
    /// Take a queued quit character (C-g) out of the input, if one is
    /// queued: GNU's terminal delivers it as an interrupt (the tty's VINTR,
    /// keyboard.c handle_interrupt), never as input `throw-on-input'
    /// throws for. A host that queues no keys answers false.
    fn take_quit_char(&mut self) -> bool {
        false
    }
    /// Paint `frame`; return the layout's window ends to commit
    /// (`Vm::display_apply_layout').
    fn redisplay(&mut self, frame: HostFrame<'_>) -> std::result::Result<Vec<crate::WindowEnd>, String>;
    /// Block until the next event, or until TIMEOUT passes (`Timeout').
    fn next_event(&mut self, timeout: Option<std::time::Duration>) -> std::result::Result<HostEvent, String>;
    /// The native keys the evaluator settled (typing.rs), handed over as a
    /// read settles them, so a host records a prompt's keys while it runs.
    /// Value: those the host did not take, which `Vm::take_typing_outcomes`
    /// gives later; by default, all.
    fn typing_settled(&mut self, outcomes: Vec<crate::KeyOutcome>) -> Vec<crate::KeyOutcome> {
        outcomes
    }

    /// The process descriptors the next `next_event' also waits on, as
    /// wait_reading_process_output selects on them with the keyboard:
    /// one ready ends it with `Process'.  A host that cannot wait on them
    /// ignores them, and process output waits for Lisp's own waits.
    fn watch_processes(&mut self, _fds: &[(std::os::fd::RawFd, i16)]) {}
    /// Whether the last paint left images to send and was drawn: paint
    /// again before waiting for input.
    fn images_behind(&mut self) -> bool { false }

    /// Read CLIPBOARD text with a bounded wait and without running Lisp.
    /// No text (`None`) is distinct from an unavailable host or backend error.
    fn clipboard_text(&mut self) -> std::result::Result<Option<String>, String> {
        Err("native clipboard is unavailable".into())
    }

    /// Publish CLIPBOARD text with a bounded wait and without running Lisp.
    fn set_clipboard_text(&mut self, _text: &str) -> std::result::Result<(), String> {
        Err("native clipboard is unavailable".into())
    }

    /// Whether the display shows frame-by-frame animation
    /// (`romacs--display-animates'): None until it knows its adapter.  A
    /// host with no window, every test's, shows none.
    fn display_animates(&mut self) -> Option<bool> {
        Some(false)
    }

    /// Ask about or change the host frame's native window
    /// (`romacs--native-window'): whether one shows after the request is
    /// taken, None when the host has no native windows. A server session
    /// hides and shows it; a session that is its window only reports it.
    fn native_window(&mut self, _action: NativeWindow) -> Option<bool> {
        None
    }

    /// Where the pointer is over the host frame, in pixels: GNU's
    /// `mouse_position_hook'.  None with no pointer there, or no display.
    fn pointer(&mut self) -> Option<(i32, i32)> {
        None
    }

    /// Whether the host shows top-level frames beyond the first, each in
    /// a window of its own that it shows, hides and iconifies as the frame
    /// is: what lets `make-frame' make one, and a top-level frame hide. A
    /// host without, every batch run's, keeps one frame, always visible.
    fn top_level_frames(&mut self) -> bool { false }
    /// The id of the top-level frame whose window the event `next_event'
    /// last returned came from (keyboard.c's event `frame_or_window'),
    /// None for one from no frame, or a host without frames.
    fn event_frame(&mut self) -> Option<u64> { None }
    /// Ask the host to give the window of the top-level frame whose id is
    /// FRAME the input focus (`x-focus-frame'); the compositor may refuse.
    fn focus_frame(&mut self, _frame: u64) {}
    /// What the host's display saw of native key repeat since the last
    /// take (`romacs--take-key-repeats`), None with no display.
    fn take_key_repeats(&mut self) -> Option<romacs_display_protocol::key_repeat_log::KeyRepeatCounts> {
        None
    }
    /// Drop queued user input (keyboard.c `Fdiscard_input`), keeping window,
    /// focus, resize and renderer notifications intact.
    fn discard_input(&mut self) {}
}

/// What `romacs--native-window' asks of the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeWindow {
    /// Whether the window shows.
    Query,
    /// Show it, made anew when it was closed, and ask for the focus.
    Show,
    /// Close it and keep the session.
    Hide,
}

/// The Lisp variable that tells the minibuffer a host keyboard exists.
pub(crate) const HOST_INPUT_VARIABLE: &str = "romacs--host-input";

impl Vm {

    /// Attach (Some) or detach (None) the host keyboard. While attached,
    /// `read-from-minibuffer' outside a keyboard macro reads its keys here.
    pub fn set_host_input(&mut self, host: Option<Box<dyn HostInput>>) {
        let attached = if host.is_some() { Value::TRUE } else { Value::NIL };
        self.ui_set(host.map(|host| Box::new(crate::host_calls::Counted(host)) as Box<dyn HostInput>), |ui| &mut ui.host_input);
        self.declare_special_raw(HOST_INPUT_VARIABLE, attached);
    }

    /// Drop queued host input (keyboard.c `Fdiscard_input`), leaving window
    /// and renderer notifications queued on the host.
    pub(crate) fn discard_host_input(&mut self) {
        self.deferred_event = None;
        if self.with_host_input(HostInput::discard_input).is_none() {
            self.ui(|ui| {
                if let Some(wait) = ui.host_wait.as_mut() { wait.host.discard_input(); }
            });
        }
    }

    /// redisplay_internal's run_window_change_functions, which every
    /// redisplay's frame snapshot runs first (display.rs). The diff is
    /// native (window_change.rs); Lisp (lisp/vm/window-change.el, once it
    /// is installed) runs only the calls a change made due, then the
    /// record is taken however they end. The signature gate skips even the
    /// diff while nothing it covers changed.
    pub(crate) fn run_window_change_functions(&mut self) -> Result<()> {
        if self.window_change_unchanged()? { return Ok(()); }
        self.window_change_calls()?;
        self.window_change_seen_now()
    }
    /// The calls a window change made due, and their record.
    fn window_change_calls(&mut self) -> Result<()> {
        let plan = crate::window::Windows::new(self).window_change_plan().map_err(crate::watchers::fault_text)?;
        if plan != Value::NIL {
            let run = "(lambda (plan) (and (fboundp 'romacs--window-change-run)
                         (unwind-protect
                             (condition-case err (romacs--window-change-run plan)
                               (error (message \"Error in window change functions: %S\" err)))
                           (romacs--window-change-record))))";
            // REENTRY(call_prepared_source_propagating, clean): PLAN is only the call's argument; its value is discarded
            self.call_prepared_source_propagating(run, &[plan])?;
        }
        Ok(())
    }
    /// The signature the window change functions saw: the next run's gate.
    pub(crate) fn window_change_seen_now(&mut self) -> Result<()> {
        let (numbers, objects) = self.window_change_signature()?;
        let objects = self.allocate_object(crate::data::Object::Vector(objects));
        let slot = self.known_slot(crate::known::Known::ChangeSeen);
        self.set_var(slot, objects);
        self.window_change_seen = numbers;
        Ok(())
    }
    /// Whether the signature is the one the last run left: its numbers
    /// equal, and its objects `eq' the ones kept in a slot, which the
    /// collector updates as it moves them.
    pub(crate) fn window_change_unchanged(&mut self) -> Result<bool> {
        let (numbers, objects) = self.window_change_signature()?;
        if numbers != self.window_change_seen { return Ok(false); }
        let slot = self.known_slot(crate::known::Known::ChangeSeen);
        Ok(matches!(self.object_if(self.var(slot)), Some(crate::data::Object::Vector(seen)) if *seen == objects))
    }
    /// prepare_menu_bars's call of `pre-redisplay-function', with the windows
    /// to redisplay. Lisp runs only when it would do something: never for
    /// nil or `ignore', nor for `simple.el''s default while no window's
    /// buffer has work on `pre-redisplay-functions'. Whether Lisp ran.
    pub(crate) fn run_pre_redisplay(&mut self) -> Result<bool> {
        let Some(windows) = self.pre_redisplay_call()? else { return Ok(false) };
        // REENTRY(call_prepared_source_propagating, clean): WINDOWS is only the call's argument; its value is discarded, and frame_snapshot holds no Value across it
        self.call_prepared_source_propagating("(lambda (windows) (and (fboundp 'romacs--pre-redisplay) (romacs--pre-redisplay windows)))", &[windows])?;
        Ok(true)
    }
    /// The windows argument `romacs--pre-redisplay' takes now, when it has
    /// anything to do.
    pub(crate) fn pre_redisplay_call(&mut self) -> Result<Option<Value>> {
        let slot = self.slot("pre-redisplay-function");
        let function = self.variable_value(slot)?;
        if matches!(function, Value::NIL | Value::UNBOUND) || function == self.display_symbol("ignore") { return Ok(None); }
        if function == self.display_symbol("redisplay--pre-redisplay-functions") && !self.pre_redisplay_has_work()? { return Ok(None); }
        self.pre_redisplay_windows().map(Some)
    }
    /// Whether `pre-redisplay-functions', in any shown buffer, holds more
    /// than GNU's region overlay, which `romacs--native-region' leaves to
    /// the native highlight unless a package wraps it (rect.el). A window
    /// whose region a wrapper drew keeps its highlight, overlays to remove
    /// once the mark goes; the native one's answer is no overlay.
    fn pre_redisplay_has_work(&mut self) -> Result<bool> {
        let (hook, mark) = (self.slot("pre-redisplay-functions"), self.slot("mark-active"));
        let (region, global) = (self.display_symbol("redisplay--update-region-highlight"), self.default_value(hook)?);
        let highlight = self.slot("redisplay-highlight-region-function");
        let native = self.variable_value(highlight)? == self.display_symbol("romacs--native-region");
        let (overlay, token) = (self.display_symbol("internal-region-overlay"), self.display_symbol("romacs-native-region"));
        let saved = self.buffer_cell();
        let mut work = false;
        for window in self.displayed_windows() {
            let w = self.window(window)?;
            let (buffer, shown) = (w.buffer, w.parameters.iter().any(|&(k, v)| k == overlay && v != Value::NIL && v != token));
            self.set_buffer_cell(buffer);
            let (value, marked) = (self.variable_value(hook), self.variable_value(mark));
            self.set_buffer_cell(saved);
            let (value, marked) = (value?, marked? != Value::NIL);
            let functions = |vm: &Self, list: Value| vm.list_values(list).unwrap_or_else(|_| vec![list]);
            let mut members = functions(self, value);
            if members.contains(&Value::TRUE) { members.extend(functions(self, global)); }
            work |= members.iter().any(|&f| match f {
                Value::NIL | Value::TRUE | Value::UNBOUND => false,
                f if f == region => !native && (marked || shown),
                _ => true,
            });
        }
        Ok(work)
    }
    /// Every leaf window of every frame shown, the mini-windows too: what
    /// any redisplay may show. A hidden frame (a child frame kept for a
    /// layer, a toast or a chip between uses) is not redisplayed, as GNU
    /// redisplays only visible frames, so its windows run no
    /// `pre-redisplay-functions`.
    pub(crate) fn displayed_windows(&self) -> Vec<Value> {
        let mut out = vec![];
        for frame in self.frames().into_iter().filter(|&frame| self.frame_shown(frame)) {
            let Ok(f) = self.frame(frame) else { continue };
            let mut pending = vec![f.root, f.minibuffer];
            while let Some(window) = pending.pop() {
                let Ok(w) = self.window(window) else { continue };
                if w.children.is_empty() { if !out.contains(&window) { out.push(window); } } else { pending.extend(w.children.iter().copied()); }
            }
        }
        out
    }
    /// What window_change_record keeps, for the run's gate: the selected
    /// frame, and each frame with its selected window and its windows'
    /// buffers, pixel boxes and what their body sizes also depend on (their
    /// parameters and fringes, whether their buffers show a mode or header
    /// line and where its pane header puts it, the frame's divider widths and
    /// pane header style, whether a window system is open, the faces' revision
    /// and the frame's line and column). The numbers, then the objects,
    /// compared by `eq': a collection that moves them leaves it as it was.
    fn window_change_signature(&mut self) -> Result<(Vec<u64>, Vec<Value>)> {
        let mut numbers = vec![self.display_state.face_revision, u64::from(self.window_state.line), u64::from(self.window_state.column),
                               u64::from(self.window_system_open())];
        let mut objects = vec![self.frame_value_peek()];
        let lines = [self.known_slot(crate::known::Known::ModeLineFormat), self.known_slot(crate::known::Known::HeaderLineFormat)];
        for frame in self.frames() {
            let Ok(f) = self.frame(frame) else { continue };
            numbers.extend([u64::from(f.dividers[0]), u64::from(f.dividers[1]), f.pane_header.style as u64, f.pane_header.header_line as u64]);
            objects.extend([frame, f.selected]);
            let mut pending = vec![f.root, f.minibuffer];
            while let Some(window) = pending.pop() {
                let (placement, Ok(w)) = (self.window_header_placement(window)? as u64, self.window(window)) else { continue };
                let buffer = w.buffer;
                numbers.extend([u64::from(w.x), u64::from(w.y), u64::from(w.width), u64::from(w.height),
                                u64::from(w.left_margin), u64::from(w.right_margin), w.parameters.len() as u64, placement]);
                numbers.extend(self.window_fringe_widths(window).unwrap_or_default().map(u64::from));
                objects.extend([window, buffer]);
                objects.extend(w.parameters.iter().flat_map(|&(k, v)| [k, v]));
                pending.extend(w.children.iter().copied());
                if buffer != Value::NIL {
                    for slot in lines {
                        let format = self.value_in_buffer(slot, buffer)?;
                        numbers.push(if format == Value::TRUE { 2 } else { u64::from(format != Value::NIL && format != Value::UNBOUND) });
                    }
                }
            }
        }
        Ok((numbers, objects))
    }

    /// A redisplay took TOOK: the first after `romacs--redisplay-since-mark's
    /// mark is what the command that marked it cost the display. Ends the
    /// cycle `redisplay_begin' began (`romacs--display-stats').
    pub fn redisplay_done(&mut self, took: std::time::Duration) {
        let conses = self.allocation.consed.conses;
        self.display_state.stats.end(conses);
        self.redisplay_settled(took);
    }
    /// The redisplay trigger found the frame on screen current
    /// (`Vm::display_stale`) in TOOK: a redisplay that had nothing to do,
    /// as GNU's leaves early when nothing changed. It settles a
    /// `romacs--redisplay-since-mark' mark as a cycle does.
    pub fn redisplay_found_current(&mut self, took: std::time::Duration) {
        self.redisplay_settled(took);
    }
    fn redisplay_settled(&mut self, took: std::time::Duration) {
        if self.redisplay_since_mark == Some(None) {
            self.redisplay_since_mark = Some(Some(u64::try_from(took.as_micros()).unwrap_or(u64::MAX)));
        }
    }

    /// keyboard.c timer_stop_idle: the host read a key for a command.
    pub fn timer_stop_idle(&mut self) {
        self.idle_since = None;
        crate::compiled_lisp::note_idle(None);
    }

    /// How long until the next `timer.el` timer is due, from the lists as
    /// they are now: zero when one is ripe, None when none is valid. Idle
    /// timers count only while Emacs is idle (`romacs--timer-start-idle`).
    /// What `romacs--timer-delay` answers, for a wait to block until.
    ///
    /// # Errors
    ///
    /// When a timer list's variable cannot be read.
    pub fn next_timer_deadline(&mut self) -> Result<Option<std::time::Duration>> {
        let mut cx = crate::prim::Leaf::new(self);
        let nanos = crate::prim::prims::timer::next_deadline(&mut cx).map_err(crate::watchers::fault_text)?;
        Ok(nanos.map(|nanos| std::time::Duration::from_nanos(u64::try_from(nanos.max(0)).unwrap_or(u64::MAX))))
    }

    pub(crate) fn redisplay_inhibited(&mut self) -> Result<bool> {
        let slot = self.slot("inhibit-redisplay");
        Ok(self.variable_value(slot)? != Value::NIL)
    }

    pub(crate) fn current_message(&mut self) -> Result<Value> {
        let noninteractive = self.slot("noninteractive");
        let message = self.slot(crate::prim::ECHO_AREA_MESSAGE);
        self.current_message_at(noninteractive, message)
    }

    /// `current_message`, the slots of `noninteractive` and the echo area's
    /// message already resolved.
    pub(crate) fn current_message_at(&mut self, noninteractive: usize, message: usize) -> Result<Value> {
        // In batch, message writes to stderr and the echo area stays empty.
        if !matches!(self.variable_value(noninteractive)?, Value::NIL | Value::UNBOUND) {
            return Ok(Value::NIL);
        }
        Ok(match self.variable_value(message)? {
            Value::UNBOUND => Value::NIL,
            value => value,
        })
    }

    /// Whether the stock echo sync has nothing to show.
    ///
    /// Rule: advice on public functions must still dispatch. The answer is
    /// "current" only while the `current-message' and `minibuffer-depth'
    /// symbols the echo Lisp calls hold their own primitives and are still
    /// the ones their names read as; otherwise the wait takes its full path,
    /// which calls them. That covers changes made after the built-in echo
    /// Lisp is installed (advice, `fset', `unintern', aliasing); altering the
    /// reader (including `read-symbol-shorthands'), the evaluator or core
    /// macros before that install is outside this contract, as GC timing is.
    /// A pending read may skip the private
    /// `romacs--echo-sync' and `romacs--wait-state', advice included, and a
    /// collection or `post-gc-hook' those calls would have caused may move.
    pub(crate) fn echo_current(&mut self) -> bool {
        if !self.echo_functions_original() {
            return false;
        }
        if self.names.get("romacs--echo-sync").is_none_or(|&slot| self.function_void(slot)) {
            return true;
        }
        let shown = self.slot("romacs--echo-shown");
        let Ok(shown) = self.variable_value(shown) else { return false };
        if shown == Value::UNBOUND {
            return false;
        }
        let Ok(message) = self.current_message() else { return false };
        let level = self.slot("romacs--minibuf-level");
        message == shown || self.variable_value(level).ok()
            .and_then(Value::integer_value).is_some_and(|depth| depth > 0)
    }

    fn echo_functions_original(&self) -> bool {
        // Compiled Lisp calls the symbol it was read with, so the check reads
        // the symbols captured at startup, not whatever the names read as now:
        // an uninterned original may be advised while a namesake holds the
        // primitive. A name that no longer reads as its captured symbol means
        // Lisp read since may call another one, so that answers no as well.
        // A subr Value indexes its unique descriptor, whichever symbol holds it.
        [crate::known::Known::CurrentMessage, crate::known::Known::MinibufferDepth].into_iter().all(|k| {
            let (name, slot) = (k.name(), self.known_captured(k));
            self.names.get(name) == Some(&slot) && crate::prim::name(self.slots[slot].function) == Some(name)
        })
    }

    /// The event a keyboard read returns at once for a quit already
    /// pending (`Vm::take_read_quit'), if any.
    fn read_quit_event(&mut self) -> Option<HostEvent> {
        match self.take_read_quit() {
            quit::ReadQuit::Key => Some(HostEvent::Key(CommandEvent::Character(QUIT_CHAR))),
            quit::ReadQuit::Thrown => Some(HostEvent::Timeout),
            quit::ReadQuit::None => None,
        }
    }

}

/// A host wait in progress (`wait_for_event`): the host, moved out of
/// `host_input` so a nested read and the collector see none, as before; the
/// read's time limit; and, once it came, the event that ends the wait.
pub(crate) struct HostWait {
    host: Box<dyn HostInput>,
    deadline: Option<std::time::Instant>,
    /// The event, and the id of the top-level frame it came from.
    event: Option<(HostEvent, Option<u64>)>,
}

/// F on the waiting host (`HostWait`).
fn with_waiting<R>(vm: &mut Vm, f: impl FnOnce(&mut HostWait) -> R) -> R {
    vm.ui(|ui| ui.host_wait.as_mut().map(f)).flatten().expect("a host wait in progress")
}

/// What a host wait's deadline depends on besides the clock, as
/// `romacs--wait-state` (`lisp/vm/keyboard.el`) prints it: empty before the
/// Lisp half is installed.
const WAIT_STATE: &str = "(lambda () (and (fboundp 'romacs--wait-state) (romacs--wait-state)))";
/// The echo area brought up to date (`romacs--echo-sync`): whether it changed.
const ECHO_SYNC: &str = "(lambda () (and (fboundp 'romacs--echo-sync) (romacs--echo-sync)))";

/// `romacs--read-host-event` &optional SECONDS NODISPLAY, lent from its
/// engine as `load` is (`Nested::Loader`): redisplay unless NODISPLAY or
/// input is pending, then wait for one event, or nil once SECONDS pass; its
/// value goes to OUT. Lisp runs timers between reads (`lisp/vm/keyboard.el`).
/// Orchestration: the Lisp the wait runs (the wait-state probe, echo-sync,
/// image errors' log lines, redisplay, a resize) is requests, the rest leaves.
pub(crate) fn wait_for_event<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, args: &RootFrame, out: Out<'_>) -> Result<()> {
    let Some(display) = m.leaf(args, take_host)? else { return Ok(()) };
    let waited = wait(m, gc.by_ref(), display);
    m.leaf((waited, out), finish)
}

/// The read's arguments; with a host attached, the host moved to the wait
/// (`HostWait`) and whether to redisplay, else None and the read is nil.
/// Moved, not borrowed: a read cannot re-enter itself, because no Lisp runs
/// inside the wait but its own (a redisplay's), which sees no host and so
/// end of input, nil.
fn take_host(vm: &mut Vm, args: &RootFrame) -> Result<Option<bool>> {
    let args = vm.rooted_values(args).to_vec();
    if args.len() > 2 {
        return Err("wrong primitive arity".into());
    }
    let display = args.get(1).is_none_or(|&v| v == Value::NIL);
    let deadline = match args.first() {
        None => None,
        Some(&v) if v == Value::NIL => None,
        Some(&v) => {
            let seconds = match (v.integer_value(), vm.object_if(v)) {
                (Some(n), _) => n as f64,
                (None, Some(crate::data::Object::Float(n))) => *n,
                _ => return Err("romacs--read-host-event: SECONDS is not a number".into()),
            };
            let wait = std::time::Duration::try_from_secs_f64(seconds.clamp(0.0, 1e9)).unwrap_or_default();
            Some(crate::host::monotonic() + wait)
        }
    };
    let waiting = vm.ui(|ui| {
        let host = ui.host_input.take()?;
        ui.host_wait = Some(HostWait { host, deadline, event: None });
        Some(())
    }).flatten();
    Ok(waiting.map(|()| display))
}

/// The wait (GNU `read_char`'s redisplay, then `wait_reading_process_output`),
/// done once `HostWait::event` holds what ends it.
fn wait<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>, display: bool) -> Result<()> {
    // A C-g that came before the read is the quit character at once, as
    // read_char returns it.
    if m.leaf((), |vm, ()| vm.read_quit_event().is_some_and(|event| ended(vm, event))) {
        return Ok(());
    }
    let mut redraw = display;
    loop {
        redraw |= m.leaf((), |vm, ()| vm.poll_terminal_output())?;
        // An image decoded off the VM landed: the frame shows it.
        redraw |= land_images(m, gc.by_ref())?;
        // So did the parse a redisplay left a window plain for.
        redraw |= m.leaf((), |vm, ()| vm.land_treesit());
        // GNU redisplay_internal does nothing while `inhibit-redisplay'
        // is non-nil, as it is around Lisp that redisplay itself calls,
        // and waits for pending input; but GNU's `message' displays the
        // echo area at once, input pending or not (xdisp.c
        // message3_nolog, echo_area_display): a message left during
        // this wait (a timer's) is shown, and painted, before the input
        // that may clear it is read. With input pending and the echo
        // current there is nothing to show, so the block is skipped, as
        // read_char skips redisplay (`Vm::echo_current').
        if redraw && m.leaf((), |vm, ()| {
            Ok::<_, String>(!vm.redisplay_inhibited()? && !(vm.echo_current() && skips_redisplay(vm)))
        })? {
            match crate::command_loop::non_command_scope(m, gc.by_ref(), show_before_read)? {
                BeforeRead::Painted => redraw = false,
                BeforeRead::NotPainted => (),
                BeforeRead::Ended => return Ok(()),
            }
        }
        // The paint sent a bounded share of new images: paint the rest
        // before waiting, while no input waits and redisplay may run.
        if m.leaf((), |vm, ()| {
            let behind = with_waiting(vm, |wait| wait.host.images_behind() && !wait.host.input_pending());
            Ok::<_, String>(behind && !vm.redisplay_inhibited()?)
        })? {
            redraw = true;
            continue;
        }
        // A user signal `debug-on-event' names, which woke this wait:
        // the command reading quits into the debugger now, as GNU's
        // enters it at once, not at the read's next key.
        m.leaf((), |vm, ()| if vm.take_debug_event() { vm.poll_quit() } else { Ok(()) })?;
        let (resize, done) = m.leaf((), next_event)?;
        if let Some((frame, width, height)) = resize {
            crate::command_loop::non_command_scope(m, gc.by_ref(), |m, gc| threaded::resize(m, gc, (frame, width, height)))?;
            redraw = true;
        }
        if done {
            return Ok(());
        }
    }
}

enum BeforeRead { Painted, NotPainted, Ended }

fn show_before_read<'b>(m: &mut Mx<'_, 'b, Vm>, mut gc: Gc<'_, 'b>) -> Result<BeforeRead> {
    // Echo and redisplay hooks can change the timers or unread queues the
    // deadline depends on. Let Lisp compute the deadline again when they do.
    let before = wait_state(m, gc.by_ref())?;
    let echoed = synchronize_echo(m, gc.by_ref())?;
    let paint_needed = echoed || !m.leaf((), |vm, ()| skips_redisplay(vm));
    if paint_needed {
        // read_char's loop: `input_was_pending = input_pending', then redisplay.
        m.leaf((), |vm, ()| {
            let pending = with_waiting(vm, |wait| wait.host.input_pending());
            vm.ui(|ui| ui.input_was_pending = pending);
        });
        threaded::redisplay(m, gc.by_ref(), (), |vm, (), (started, frame)| paint(vm, started, frame))?;
    }
    if wait_state(m, gc.by_ref())? != before {
        m.leaf((), |vm, ()| ended(vm, HostEvent::Timeout));
        return Ok(BeforeRead::Ended);
    }
    Ok(if paint_needed { BeforeRead::Painted } else { BeforeRead::NotPainted })
}

/// keyboard.c `read_char': redisplay is skipped only while input is
/// pending and was pending already when the last read took its event, so
/// a command that ran long enough for the next key to arrive still shows
/// what it did before that key runs; only when keys queue up faster than
/// they run does the screen wait for them.
fn skips_redisplay(vm: &mut Vm) -> bool {
    with_waiting(vm, |wait| wait.host.input_pending()) && vm.ui(|ui| ui.input_was_pending).unwrap_or(false)
}

fn synchronize_echo<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>) -> Result<bool> {
    threaded::call_source(m, gc, ECHO_SYNC, None, (), |_, (), echoed| echoed.map(|value| value != Value::NIL))
}

/// The wait-state probe's printed value (`WAIT_STATE`).
fn wait_state<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>) -> Result<String> {
    threaded::call_source(m, gc, WAIT_STATE, None, (), |vm, (), state| state.and_then(|v| vm.display(v)))
}

/// `Vm::land_images` within the wait: the decodes that finished landed, and
/// each loader's error logged to *Messages* unshown, its Lisp a request.
/// Whether any decode finished.
fn land_images<'b>(m: &mut Mx<'_, 'b, Vm>, gc: Gc<'_, 'b>) -> Result<bool> {
    let (messages, landed) = m.leaf((), |vm, ()| vm.image_completions());
    if !messages.is_empty() {
        crate::command_loop::non_command_scope(m, gc, |m, mut gc| {
            for message in messages {
                let frame = m.leaf(message.as_str(), |vm, message| {
                    let text = vm.allocate_object(crate::data::Object::String(Box::new(crate::data::LispString::new(message))));
                    vm.root_frame(&[text])
                });
                let logged = threaded::call_source(m, gc.by_ref(), crate::prim::IMAGE_ERROR_LOG, Some(&frame), (), |_, (), logged| logged.map(|_| ()));
                m.leaf(frame, Vm::drop_frame);
                logged?;
            }
            Ok::<_, String>(())
        })?;
    }
    Ok(landed)
}

/// The frame frozen at START (`threaded::redisplay`), handed to the host to
/// paint, and the layout it reports applied.
fn paint(vm: &mut Vm, started: std::time::Instant, frame: Result<romacs_layout_input::FrameSnapshot>) -> Result<()> {
    paint_with(vm, started, frame, |vm, frame| with_waiting(vm, |wait| wait.host.redisplay(frame)))
}

fn paint_with(vm: &mut Vm, started: std::time::Instant, frame: Result<romacs_layout_input::FrameSnapshot>,
              submit: impl FnOnce(&mut Vm, HostFrame<'_>) -> Result<Vec<crate::WindowEnd>>) -> Result<()> {
    let frame = frame?;
    let snapshot = crate::host::monotonic().saturating_duration_since(started);
    let selected = vm.selected_window_value()?;
    let selected = vm.window(selected)?.id;
    let minibuffer = vm.window(vm.mini_window())?.id;
    let text_animations = vm.text_animations()?;
    let typing = vm.typing_picture(&frame);
    let input = vm.typing_awaits_frame();
    let mut submission = None;
    let columns = vm.selected_width_rule()?;
    let painted = HostFrame { frame, selected, minibuffer, snapshot, text_animations, typing, input, submission: &mut submission, columns };
    let ends = submit(vm, painted)?;
    match &submission { Some(receipt) => vm.typing_submitted(receipt), None => vm.typing_unchanged() }
    hand_typing(vm);
    vm.display_apply_layout(&ends)?;
    vm.redisplay_done(crate::host::monotonic().saturating_duration_since(started));
    Ok(())
}

/// The keys settled so far, to the host (`HostInput::typing_settled`).
fn hand_typing(vm: &mut Vm) {
    let mut outcomes = vm.take_typing_outcomes();
    if outcomes.is_empty() {
        return;
    }
    // In the wait, or given back by `finish'.
    vm.ui(|ui| {
        let host = match ui.host_wait.as_mut() { Some(wait) => Some(wait.host.as_mut()), None => ui.host_input.as_deref_mut() };
        if let Some(host) = host {
            outcomes = host.typing_settled(std::mem::take(&mut outcomes));
        }
    });
    vm.keep_typing_outcomes(outcomes);
}

/// The host's next event, waited for with the evaluator idle: a C-g typed now
/// is this read's key, not a quit (quit.rs), while the Lisp around the wait
/// (the redisplay's) stays quittable, as GNU's is. A resize to apply, and
/// whether the wait is over, its event in `HostWait::event`.
fn next_event(vm: &mut Vm, (): ()) -> Result<(Option<(Option<u64>, u32, u32)>, bool)> {
    let deadline = with_waiting(vm, |wait| wait.deadline);
    let mut timeout = deadline.map(|end| end.saturating_duration_since(crate::host::monotonic()));
    let mut fds = vm.process_wait_fds();
    let own = fds.len();
    // A waiting turn's wait ending meanwhile is stamped (`Vm::see_buried_ready`)
    // and the read goes on.
    let (buried, buried_deadline) = vm.watch_buried();
    let watching = !buried.is_empty() || buried_deadline.is_some();
    fds.extend(buried);
    if let Some(end) = buried_deadline {
        let left = end.saturating_duration_since(crate::host::monotonic());
        timeout = Some(timeout.map_or(left, |timeout| timeout.min(left)));
    }
    with_waiting(vm, |wait| wait.host.watch_processes(&fds));
    let busy = vm.mutator.quit.busy_state();
    if busy != crate::quit::BusyState::Idle {
        vm.pause_busy();
    }
    if vm.mutator.quit.forced() {
        if busy != crate::quit::BusyState::Idle { vm.mutator.quit.set_busy_state(busy); }
        return Ok((None, ended(vm, HostEvent::Timeout)));
    }
    // A key a `switch-frame' event went before is read next.
    let (event, frame) = match (vm.read_quit_event(), vm.deferred_event.take()) {
        (Some(event), deferred) => { vm.deferred_event = deferred; (Ok(event), None) }
        (None, Some((event, frame))) => (Ok(event), frame),
        (None, None) => with_waiting(vm, |wait| { let event = wait.host.next_event(timeout); (event, wait.host.event_frame()) }),
    };
    if busy != crate::quit::BusyState::Idle {
        vm.mutator.quit.set_busy_state(busy);
    }
    let event = event?;
    if watching {
        vm.see_buried_ready();
        let own_ready = crate::subprocess::poll_now(&fds[..own]).is_ok_and(|events| events.iter().any(|&event| event != 0));
        let own_due = deadline.is_some_and(|end| end <= crate::host::monotonic());
        if matches!(event, HostEvent::Process) && !own_ready || matches!(event, HostEvent::Timeout) && !own_due {
            return Ok((None, false));
        }
    }
    Ok(match event {
        HostEvent::Resize { width, height } => (Some((frame, width, height)), false),
        // A completed background command ends the wait as a timeout does:
        // Lisp may run its callback between commands
        // (command_loop/idle.rs).
        // Page events too (browser_host.rs).
        HostEvent::Background if vm.background_processes_ready() || vm.browser_events_pending() => (None, ended(vm, HostEvent::Timeout)),
        HostEvent::Background => (None, false),
        // Lisp reads it (command_loop/idle.rs).
        HostEvent::Process => (None, ended(vm, HostEvent::Timeout)),
        event => {
            // kbd_buffer_get_event's `input_pending = readable_events (0)'
            // once it took the event, which read_char's exit keeps as
            // `input_was_pending'.
            if matches!(event, HostEvent::Key(_) | HostEvent::NativeKey(..)) {
                let more = with_waiting(vm, |wait| wait.host.input_pending());
                vm.ui(|ui| ui.input_was_pending = more);
            }
            (None, ended_from(vm, event, frame))
        }
    })
}

/// The top-level frame whose id is FRAME, when its window closed while
/// another visible top-level frame without a `delete-before' parameter
/// remains: when frame.el's `handle-delete-frame' deletes it rather than
/// ending the session, which closing the last window does as before.
fn closed_among_others(vm: &mut Vm, frame: Option<u64>) -> Result<Option<Value>> {
    let Some(closing) = frame.and_then(|id| vm.frame_of_id(id).ok()) else { return Ok(None) };
    let delete_before = vm.intern("delete-before");
    let others = vm.top_frames().into_iter().any(|f| f != closing && vm.frame(f).is_ok_and(|x| {
        x.visible && !x.parameters.iter().any(|&(k, v)| k == delete_before && v != Value::NIL)
    }));
    Ok(others.then_some(closing))
}

/// EVENT ends the wait.
fn ended(vm: &mut Vm, event: HostEvent) -> bool {
    ended_from(vm, event, None)
}

/// EVENT, from the top-level frame whose id is FRAME, ends the wait.
fn ended_from(vm: &mut Vm, event: HostEvent, frame: Option<u64>) -> bool {
    with_waiting(vm, |wait| wait.event = Some((event, frame)));
    true
}

/// EVENT as a key read now, and a pointer's age: from its native arrival
/// to now, for its click count. A native key is its command step's from
/// here (typing.rs).
fn from_native(vm: &mut Vm, event: HostEvent) -> (HostEvent, std::time::Duration) {
    match event {
        HostEvent::NativeKey(key @ CommandEvent::Pointer(_), ingress) => {
            let age = romacs_display_protocol::frame_time::observe_platform_now().saturating_since(ingress);
            (HostEvent::Key(key), age)
        }
        HostEvent::NativeKey(key, ingress) => {
            vm.typing_read(ingress);
            hand_typing(vm);
            (HostEvent::Key(key), std::time::Duration::ZERO)
        }
        event => (event, std::time::Duration::ZERO),
    }
}

/// The wait's end, whatever ended it: the host back in `host_input`, then
/// the event as the read's value in OUT.
fn finish(vm: &mut Vm, (waited, out): (Result<()>, Out<'_>)) -> Result<()> {
    let event = vm.ui(|ui| {
        let HostWait { host, event, .. } = ui.host_wait.take()?;
        ui.host_input = Some(host);
        Some(event)
    }).flatten().expect("a host wait in progress");
    waited?;
    let (event, frame) = event.expect("a wait ends with its event");
    // kbd_buffer_get_event: a key from a frame neither the last event's
    // nor selected is read after the `switch-frame' event it brings.
    if let (HostEvent::Key(_) | HostEvent::NativeKey(..), Some(id)) = (&event, frame)
        && let Some(switch) = vm.note_event_frame(id)
    {
        vm.deferred_event = Some((event, frame));
        vm.set_rooted(out.0, out.1, switch);
        return Ok(());
    }
    let (event, age) = from_native(vm, event);
    // kbd_buffer_store_event: input inside `while-no-input' sets
    // `quit-flag' to `throw-on-input', for the next safepoint to throw.
    if let HostEvent::Key(_) = event {
        vm.note_input_for_throw();
    }
    let value = match event {
        HostEvent::Key(CommandEvent::Character(c)) => Value::integer(c)?,
        HostEvent::Key(CommandEvent::Named(name)) => vm.intern(&name),
        HostEvent::Key(CommandEvent::Pointer(event)) => event.value(vm, age)?,
        HostEvent::Timeout => Value::NIL,
        HostEvent::NativeKey(..) => unreachable!("a native key is a key above"),
        // make_lispy_focus_in / make_lispy_focus_out: (focus-in FRAME),
        // the frame whose window it is, else the selected one.
        HostEvent::Focus(focused) => {
            let kind = vm.intern(if focused { "focus-in" } else { "focus-out" });
            let frame = frame.and_then(|id| vm.frame_of_id(id).ok()).unwrap_or_else(|| vm.frame_value_peek());
            vm.list_value(&[kind, frame])
        }
        // A native model's event: the special event `(romacs-model ID TYPE PLIST)`.
        HostEvent::Model { id, event } => vm.model_event_value(id, &event),
        HostEvent::Document { id, event } => vm.document_event_value(id, &event),
        HostEvent::Resize { .. } | HostEvent::Background | HostEvent::Process => unreachable!("background events are consumed by the wait"),
        // A window of one of several visible top-level frames closed:
        // GNU's `(delete-frame (FRAME))' special event, which
        // `handle-delete-frame' answers by deleting it.
        HostEvent::Closed if closed_among_others(vm, frame)?.is_some() => {
            let closing = closed_among_others(vm, frame)?.expect("checked");
            let head = vm.intern("delete-frame");
            let inner = vm.list_value(&[closing]);
            vm.list_value(&[head, inner])
        }
        HostEvent::Closed => {
            vm.note_owner_terminal_closed();
            // Its data tells it from a C-g's (`command_loop::idle`'s `event`).
            let (quit, closed) = (vm.intern("quit"), vm.intern("frame-closed"));
            vm.mutator.propagated_escape = Some(threaded::Escape::Signal(quit, closed));
            return Err("quit: frame closed while reading input".into());
        }
    };
    vm.set_rooted(out.0, out.1, value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Keys(Vec<i64>);
    impl HostInput for Keys {
        fn input_pending(&mut self) -> bool { true }
        fn redisplay(&mut self, _: HostFrame) -> std::result::Result<Vec<crate::WindowEnd>, String> { Ok(Vec::new()) }
        fn next_event(&mut self, _: Option<std::time::Duration>) -> std::result::Result<HostEvent, String> {
            Ok(HostEvent::Key(CommandEvent::Character(self.0.remove(0))))
        }
    }

    /// Keys whose every redisplay takes the next of its durations.
    struct SlowPaint(Vec<i64>, Vec<u64>);
    impl HostInput for SlowPaint {
        fn input_pending(&mut self) -> bool { false }
        fn redisplay(&mut self, _: HostFrame) -> std::result::Result<Vec<crate::WindowEnd>, String> {
            std::thread::sleep(std::time::Duration::from_millis(self.1.remove(0)));
            Ok(Vec::new())
        }
        fn next_event(&mut self, _: Option<std::time::Duration>) -> std::result::Result<HostEvent, String> {
            Ok(HostEvent::Key(CommandEvent::Character(self.0.remove(0))))
        }
    }

    /// `romacs--redisplay-since-mark' answers the first redisplay after its
    /// mark, not a later one, and nil after a new mark until one runs.
    #[test]
    fn the_first_redisplay_after_a_mark_is_timed() {
        let mut vm = Vm::new();
        vm.set_frame_geometry(800, 600, 20, 10).unwrap();
        vm.set_host_input(Some(Box::new(SlowPaint(vec![120, 121], vec![5, 40]))));
        let got = vm
            .eval_source("(list (romacs--redisplay-since-mark t) (romacs--redisplay-since-mark)
                                (progn (romacs--read-host-event) (romacs--read-host-event) (romacs--redisplay-since-mark t))
                                (romacs--redisplay-since-mark))")
            .map(|v| v.display().unwrap())
            .unwrap_or_else(|e| format!("VM-ERROR {e}"));
        let words: Vec<&str> = got.trim_matches(|c| c == '(' || c == ')').split(' ').collect();
        assert_eq!((words[0], words[1], words[3]), ("nil", "nil", "nil"), "{got}");
        let first: u64 = words[2].parse().expect(&got);
        assert!((5_000..40_000).contains(&first), "{got}");
    }

    /// A read that waits for input redisplays inside the bracket
    /// `romacs--display-stats` counts: a cycle a read, each visiting the
    /// frame's windows.
    #[test]
    fn a_reads_redisplay_is_a_counted_cycle() {
        let mut vm = Vm::new();
        vm.set_frame_geometry(800, 600, 20, 10).unwrap();
        vm.set_host_input(Some(Box::new(SlowPaint(vec![120, 121], vec![0, 0]))));
        let got = vm
            .eval_source("(progn (romacs--read-host-event) (romacs--read-host-event)
                                 (let ((stats (romacs--display-stats)))
                                   (list (cdr (assq 'cycles stats)) (> (cdr (assq 'windows-visited stats)) 1))))")
            .unwrap();
        assert_eq!(got.display().unwrap(), "(2 t)");
    }

    /// A collection in a prompt's redisplay runs with the host taken for the
    /// read, so no key can be seen: its record says so rather than nothing.
    #[test]
    fn a_collection_in_a_prompts_redisplay_is_recorded_as_met() {
        let mut vm = Vm::new();
        vm.set_gc_stress(0);
        vm.set_frame_geometry(800, 600, 20, 10).unwrap();
        vm.set_host_input(Some(Box::new(SlowPaint(vec![120], vec![0]))));
        vm.eval_source("(setq mode-line-format '(:eval (progn (garbage-collect) \"m\")))").unwrap();
        vm.take_collections();
        vm.idle_since = Some(crate::host::monotonic());
        vm.eval_source("(romacs--read-host-event)").unwrap();
        let taken = vm.take_collections();
        let got = vm.display(taken).unwrap();
        assert!(got.contains(" redisplay "), "{got}");
    }

    /// The T2 continuation path (`t2_dispatch`) also routes the read to engine
    /// control: a T2 primitive's callback `apply`s it with no arguments.
    #[test]
    fn t2_continuation_reaches_the_read_as_engine_control() {
        let mut vm = Vm::new();
        vm.set_frame_geometry(800, 600, 20, 10).unwrap();
        vm.set_collection_floor(1);
        vm.set_host_input(Some(Box::new(Keys(vec![120]))));
        let got = vm
            .eval_source("(let ((keep (list 5 6))) (list (romacs--t2-assoc nil '((romacs--read-host-event)) #'apply) keep))")
            .map(|v| v.display().unwrap())
            .unwrap_or_else(|e| format!("VM-ERROR {e}"));
        assert_eq!(got, "((romacs--read-host-event) (5 6))");
    }

    /// A host that answers with EVENTS in turn, no input ever pending, so
    /// every read redisplays first.
    struct Events(std::collections::VecDeque<HostEvent>);
    impl HostInput for Events {
        fn input_pending(&mut self) -> bool { false }
        fn redisplay(&mut self, _: HostFrame) -> std::result::Result<Vec<crate::WindowEnd>, String> { Ok(Vec::new()) }
        fn next_event(&mut self, _: Option<std::time::Duration>) -> std::result::Result<HostEvent, String> {
            self.0.pop_front().ok_or_else(|| "host script exhausted".into())
        }
    }
    fn waiting(events: Vec<HostEvent>) -> Vm {
        let mut vm = Vm::new();
        vm.set_frame_geometry(800, 600, 20, 10).unwrap();
        vm.set_host_input(Some(Box::new(Events(events.into()))));
        vm
    }
    fn shown(vm: &mut Vm, source: &str) -> String {
        vm.eval_source(source).map_or_else(|e| format!("VM-ERROR {e}"), |v| v.display().unwrap())
    }

    #[test]
    fn pending_input_with_current_echo_skips_the_display_calls() {
        let mut vm = Vm::new();
        vm.set_host_input(Some(Box::new(Keys(vec![120]))));
        assert_eq!(shown(&mut vm, "(progn
            (setq romacs--echo-shown (current-message) echo-calls 0 state-calls 0)
            (defun romacs--wait-state () (setq state-calls (1+ state-calls)) nil)
            (defun romacs--echo-sync () (setq echo-calls (1+ echo-calls)) nil)
            (list (romacs--read-host-event) echo-calls state-calls))"), "(120 0 0)");
    }

    /// The stand-in exposes only the quit. The native events in HELD stay
    /// outside both the readiness and event operations.
    struct HeldKeys(
        Vec<HostEvent>,
        // CELL(Plain)
        std::rc::Rc<std::cell::Cell<usize>>,
    );

    impl HostInput for HeldKeys {
        fn input_pending(&mut self) -> bool { false }
        fn redisplay(&mut self, _: HostFrame<'_>) -> std::result::Result<Vec<crate::WindowEnd>, String> {
            self.1.set(self.1.get() + 1);
            Ok(Vec::new())
        }
        fn next_event(&mut self, _: Option<std::time::Duration>) -> std::result::Result<HostEvent, String> {
            assert_eq!(self.0.len(), 2);
            assert_eq!(self.1.get(), 1, "paint before taking C-g");
            Ok(HostEvent::Key(CommandEvent::Character(QUIT_CHAR)))
        }
    }

    #[test]
    fn hidden_keys_do_not_prevent_a_paint_before_quit() {
        use romacs_display_protocol::frame_time::observe_platform_now;
        let mut vm = Vm::new();
        vm.set_frame_geometry(800, 600, 20, 10).unwrap();
        let keys = [97, 98].map(|key| HostEvent::NativeKey(CommandEvent::Character(key), observe_platform_now()));
        let paints = std::rc::Rc::new(std::cell::Cell::new(0));
        vm.set_host_input(Some(Box::new(HeldKeys(keys.into(), paints.clone()))));
        assert_eq!(shown(&mut vm, "(romacs--read-host-event)"), "7");
        assert_eq!(paints.get(), 1);
        assert!(vm.take_typing_outcomes().is_empty());
    }

    /// The wait's own Lisp (the wait-state probe, echo-sync) and a
    /// redisplay's run as requests and may collect: the read still answers.
    #[test]
    fn the_waits_lisp_may_collect() {
        let mut vm = waiting(vec![HostEvent::Key(CommandEvent::Character(120))]);
        shown(&mut vm, "(progn (defun romacs--wait-state () (garbage-collect) (format \"%S\" (list 1 2)))
                               (defun romacs--echo-sync () (garbage-collect) nil)
                               (setq mode-line-format '(:eval (progn (garbage-collect) \"m\"))))");
        vm.set_gc_stress(0);
        let before = vm.heap_stats().collections;
        assert_eq!(shown(&mut vm, "(list (romacs--read-host-event) (make-string 2 ?k))"), "(120 \"kk\")");
        assert!(vm.heap_stats().collections > before, "the wait's Lisp collected");
        assert!(vm.has_host_input(), "the host is back after the read");
    }

    /// A resize while waiting resizes the root window (Lisp, a request) and
    /// the frame, then redisplays and goes on waiting.
    #[test]
    fn a_resize_during_the_wait_resizes_and_waits_on() {
        let mut vm = waiting(vec![HostEvent::Resize { width: 1000, height: 700 }, HostEvent::Key(CommandEvent::Character(120))]);
        vm.set_gc_stress(0);
        assert_eq!(shown(&mut vm, "(romacs--read-host-event)"), "120");
        let native = vm.top_geometry(vm.selected_top_frame()).unwrap();
        assert_eq!((native.width, native.height), (1000, 700));
    }

    /// A closed frame ends the wait with `quit`, its data telling it from a
    /// C-g's, and the host is back afterwards.
    #[test]
    fn a_closed_frame_quits_the_wait() {
        let mut vm = waiting(vec![HostEvent::Closed]);
        assert_eq!(shown(&mut vm, "(condition-case e (romacs--read-host-event) (quit e))"), "(quit . frame-closed)");
        assert!(vm.has_host_input(), "the host is back after the quit");
    }

    /// A read from a redisplay's Lisp, inside a wait, sees no host and reads
    /// nil; the outer read still gets its key.
    #[test]
    fn a_nested_read_sees_no_host() {
        let mut vm = waiting(vec![HostEvent::Key(CommandEvent::Character(120))]);
        shown(&mut vm, "(setq nested 'unread mode-line-format '(:eval (progn (setq nested (list (romacs--read-host-event))) \"m\")))");
        assert_eq!(shown(&mut vm, "(list (romacs--read-host-event) nested)"), "(120 (nil))");
        assert!(vm.has_host_input(), "the host is back after the read");
    }

    /// A wait holds the UI's last host: a detach of the keyboard then keeps
    /// the key, and dropping the wait (as a panic in it does) is the detach
    /// that removes it.
    #[test]
    fn a_wait_keeps_the_ui_through_a_detach() {
        let mut vm = Vm::new();
        vm.set_host_input(Some(Box::new(Keys(vec![]))));
        vm.ui(|ui| {
            let host = ui.host_input.take().expect("attached");
            ui.host_wait = Some(HostWait { host, deadline: None, event: None });
        });
        vm.set_host_input(None);
        assert!(vm.ui_key.is_some() && !vm.has_host_input(), "the waiting host keeps the UI");
        vm.ui_set(None, |ui| &mut ui.host_wait);
        assert!(vm.ui_key.is_none(), "the wait held the last host");
    }
}

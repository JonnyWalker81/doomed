//! Typing receipts (src/typing.rs) through real commands: every native key
//! the command loop reads (`romacs--command-loop-step', command_loop/step.rs) is
//! settled exactly once, and charged a frame only when the frame shows the
//! very state its step left, the bytes the step edited among those painted.
use romacs_display_protocol::frame_time::{EventTime, observe_platform_now};
use romacs_display_protocol::submission::SubmissionReceipt;
use romacs_layout_input::{FrameSnapshot, PointPlace, Row, WindowSnapshot};
use romacs_vm::{CommandEvent, HostEvent, HostFrame, HostInput, KeyOutcome, Outcome, Vm, WindowEnd};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;

/// What the screen does with a redisplay.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Paint {
    /// Submits a scene showing every window whole, its cursor drawn.
    Whole,
    /// Submits a scene showing only the first N bytes of each window.
    Head(usize),
    /// Submits a scene that does not show the step's window.
    Elsewhere,
    /// Submits nothing: the frame is as last painted.
    Nothing,
}

/// A scripted event: what the platform delivers, the top-level frame it
/// comes from, and whether it was typed while the key before it ran (so a
/// read finds it pending and does not redisplay first).
type Scripted = (HostEvent, Option<u64>, bool);

/// The host's keyboard and screen, driven by the test.
struct Screen {
    events: Rc<RefCell<VecDeque<Scripted>>>,
    paint: Rc<Cell<Paint>>,
    last: Option<u64>,
    presented: Rc<Cell<u64>>,
    /// The frame on screen and how it was painted: a redisplay that would
    /// paint it again submits nothing, as the GUI's does.
    shown: Option<(FrameSnapshot, u64, Paint)>,
    /// The outcomes handed over as reads settled them, and how many had
    /// been handed when each event was read.
    handed: Rc<RefCell<Vec<KeyOutcome>>>,
    handed_at_reads: Rc<RefCell<Vec<usize>>>,
}

/// SNAPSHOT laid out on one row, showing its bytes from its start up to
/// `visible_end`.
/// Whether frames A and B paint alike (the GUI's `frames_alike`, in short).
fn alike(a: &FrameSnapshot, b: &FrameSnapshot) -> bool {
    a.lays_out_like(b) && a.children == b.children
}

fn laid(snapshot: &WindowSnapshot, paint: Paint) -> WindowEnd {
    let len = snapshot.text.utf8.len();
    let visible_end = match paint { Paint::Head(n) => (snapshot.start_byte + n).min(len + 1), _ => len + 1 };
    WindowEnd { id: snapshot.id, end: len, visible_end, body_height: snapshot.height as f32,
        rows: vec![Row { start: snapshot.start_byte, y: 0.0, height: 20.0 }], origin_y: 0.0, point: Some(PointPlace::default()) }
}

impl HostInput for Screen {
    fn input_pending(&mut self) -> bool { self.events.borrow().front().is_some_and(|event| event.2) }
    fn redisplay(&mut self, frame: HostFrame<'_>) -> Result<Vec<WindowEnd>, String> {
        let paint = self.paint.get();
        let ends: Vec<_> = frame.frame.windows.iter().map(|placed| laid(&placed.snapshot, paint)).collect();
        let again = self.shown.as_ref().is_some_and(|(shown, selected, painted)| (*selected, *painted) == (frame.selected, paint) && alike(shown, &frame.frame));
        if paint != Paint::Nothing && !again {
            self.shown = Some((frame.frame.clone(), frame.selected, paint));
            self.presented.set(self.presented.get() + 1);
            let picture = frame.typing.as_ref().filter(|_| paint != Paint::Elsewhere);
            let window = picture.and_then(|picture| ends.iter().find_map(|end| picture.painted(end, true)));
            *frame.submission = Some(SubmissionReceipt { presentation: self.presented.get(), submitted_at: observe_platform_now(), window });
        }
        Ok(ends)
    }
    fn next_event(&mut self, _: Option<std::time::Duration>) -> Result<HostEvent, String> {
        self.handed_at_reads.borrow_mut().push(self.handed.borrow().len());
        let (event, frame, _) = self.events.borrow_mut().pop_front().ok_or("host script exhausted")?;
        self.last = frame;
        Ok(event)
    }
    fn event_frame(&mut self) -> Option<u64> { self.last }
    fn top_level_frames(&mut self) -> bool { true }
    fn typing_settled(&mut self, outcomes: Vec<KeyOutcome>) -> Vec<KeyOutcome> {
        self.handed.borrow_mut().extend(outcomes);
        Vec::new()
    }
}

/// A GNU session typing into the buffer "typed", whose screen the test drives.
struct Session {
    vm: Vm,
    events: Rc<RefCell<VecDeque<Scripted>>>,
    paint: Rc<Cell<Paint>>,
    presented: Rc<Cell<u64>>,
    handed: Rc<RefCell<Vec<KeyOutcome>>>,
    handed_at_reads: Rc<RefCell<Vec<usize>>>,
    keys: Vec<EventTime>,
}

const COMMANDS: &str = r#"(progn
  (switch-to-buffer (get-buffer-create "typed"))
  (insert "hello\nworld\n")
  (goto-char 3)
  (defun typed-tail () (save-excursion (goto-char (point-max)) (insert "tail")))
  (defun typed-hint (key) (when (eq key 24) (with-current-buffer "typed" (save-excursion (goto-char (point-max)) (insert "C-x-")))))
  (global-set-key [f5] (lambda () (interactive) (push (read-event) unread-command-events)))
  (global-set-key [f6] (lambda () (interactive) (execute-kbd-macro "xy")))
  (global-set-key [f7] (lambda () (interactive) (insert (read-string "? "))))
  (global-set-key [f8] (lambda () (interactive) (recursive-edit)))
  (global-set-key [f10] (lambda () (interactive) (buffer-swap-text (get-buffer-create "other"))))
  (global-set-key [f11] (lambda () (interactive) (with-current-buffer (get-buffer-create "other") (insert "o")) (insert "m"))))"#;

impl Session {
    fn new() -> Self {
        let mut vm = gnu_lisp::gnu_lisp(&[]);
        vm.set_frame_geometry(800, 600, 20, 10).unwrap();
        vm.eval_source(COMMANDS).unwrap();
        let s = Self { vm, events: Rc::default(), paint: Rc::new(Cell::new(Paint::Whole)), presented: Rc::default(),
                       handed: Rc::default(), handed_at_reads: Rc::default(), keys: Vec::new() };
        let screen = Screen { events: Rc::clone(&s.events), paint: Rc::clone(&s.paint), last: None, presented: Rc::clone(&s.presented), shown: None,
                              handed: Rc::clone(&s.handed), handed_at_reads: Rc::clone(&s.handed_at_reads) };
        let mut s = s;
        s.vm.set_host_input(Some(Box::new(screen)));
        s.vm.take_typing_outcomes();
        s
    }

    /// The platform delivers KEY from FRAME; BURST when typed while the key
    /// before it still runs.
    fn deliver(&mut self, key: CommandEvent, frame: Option<u64>, burst: bool) {
        let at = observe_platform_now();
        self.keys.push(at);
        self.events.borrow_mut().push_back((HostEvent::NativeKey(key, at), frame, burst));
    }

    fn press(&mut self, key: CommandEvent) {
        self.deliver(key, None, false);
    }

    /// KEY typed while the key before it still runs: its read does not
    /// redisplay first.
    fn press_at_once(&mut self, key: CommandEvent) {
        self.deliver(key, None, true);
    }

    fn eval(&mut self, source: &str) -> String {
        self.vm.eval_source(source).and_then(|v| v.display()).unwrap_or_else(|e| format!("VM-ERROR {e}"))
    }

    /// One command, as the GUI loop runs it.
    fn command(&mut self) {
        let ran = self.eval("(romacs--run-host-command)");
        assert!(!ran.starts_with("VM-ERROR"), "command: {ran}");
    }

    /// The redisplay the loop does once input is read: a read that times out.
    fn redisplay(&mut self) {
        self.events.borrow_mut().push_back((HostEvent::Timeout, None, false));
        assert_eq!(self.eval("(romacs--read-host-event 0)"), "nil");
    }

    /// The keys settled since the last call, those handed over first: each
    /// by its index among the keys pressed, what became of it, and the
    /// presentation it was charged.
    fn outcomes(&mut self) -> Vec<(usize, &'static str, Option<u64>)> {
        let mut settled: Vec<KeyOutcome> = self.handed.borrow_mut().drain(..).collect();
        settled.extend(self.vm.take_typing_outcomes());
        settled.into_iter().map(|key| {
            let index = self.keys.iter().position(|&at| at == key.ingress).expect("a pressed key");
            match key.outcome {
                Outcome::Rendered(frame) => (index, "rendered", Some(frame.presentation)),
                Outcome::Opened(frame) => (index, "opened", Some(frame.presentation)),
                Outcome::Unchanged => (index, "unchanged", None),
                Outcome::Unattributed(why) => (index, why.name(), None),
            }
        }).collect()
    }

    /// The keys settled since the last look, each once, as OUTCOMES says.
    fn expect(&mut self, outcomes: &[(usize, &str)]) {
        let settled = self.outcomes();
        let names: Vec<(usize, &str)> = settled.iter().map(|(i, o, _)| (*i, *o)).collect();
        assert_eq!(names, outcomes, "settled: {settled:?}");
    }
}

fn character(c: char) -> CommandEvent { CommandEvent::Character(c as i64) }
fn named(name: &str) -> CommandEvent { CommandEvent::Named(name.into()) }

/// A key whose step's state the next submitted frame shows is rendered;
/// one a later step replaced first is superseded; one followed by no
/// submission is unchanged; one whose window the frame left out is not
/// shown; one whose edit the frame did not paint is offscreen.
#[test]
fn each_native_key_settles_once() {
    let mut s = Session::new();
    s.press(character('a'));
    s.command();
    s.redisplay();
    s.expect(&[(0, "rendered")]);
    // Typed faster than the screen: no redisplay between the two.
    s.press(character('b'));
    s.press_at_once(character('c'));
    s.command();
    s.command();
    s.redisplay();
    s.expect(&[(1, "superseded"), (2, "rendered")]);
    s.paint.set(Paint::Nothing);
    s.press(character('d'));
    s.command();
    s.redisplay();
    s.expect(&[(3, "unchanged")]);
    s.paint.set(Paint::Elsewhere);
    s.press(character('e'));
    s.command();
    s.redisplay();
    s.expect(&[(4, "not-shown")]);
    s.paint.set(Paint::Head(2));
    s.press(character('f'));
    s.command();
    s.redisplay();
    s.expect(&[(5, "offscreen")]);
}

/// The span a step is charged by is the bounding box of every write since
/// it began, `post-command-hook`'s too; what happens after it ends is not
/// its own: a timer's edit before the frame supersedes it, a collection
/// changes nothing, a swapped text is an unknown edit.
#[test]
fn a_steps_edit_is_every_write_it_made() {
    let mut s = Session::new();
    s.paint.set(Paint::Head(2));
    s.eval("(add-hook 'post-command-hook #'typed-tail)");
    s.press(CommandEvent::Character(6));
    s.command();
    s.eval("(remove-hook 'post-command-hook #'typed-tail)");
    s.redisplay();
    s.expect(&[(0, "offscreen")]);
    s.paint.set(Paint::Whole);
    s.press(named("f11"));
    s.command();
    s.redisplay();
    s.expect(&[(1, "rendered")]);
    s.press(character('g'));
    s.command();
    s.eval("(insert \"z\")");
    s.redisplay();
    s.expect(&[(2, "superseded")]);
    s.press(character('h'));
    s.command();
    s.eval("(garbage-collect)");
    s.redisplay();
    s.expect(&[(3, "rendered")]);
    s.press(named("f10"));
    s.command();
    s.redisplay();
    s.expect(&[(4, "edit-unknown")]);
}

/// A key's latency ends at the first frame it caused; time waiting for the
/// user is never latency. A key its step holds when it reads the next
/// native key settles then: C-q and a bare prefix C-x with no frame since
/// awaited input. The key read next is charged its own frame. A key
/// pushed back and read again is charged once, and named for it; a
/// keyboard macro's events are no keys; a key read with no command running
/// is settled at once.
#[test]
fn keys_a_command_reads_are_its_own() {
    let mut s = Session::new();
    s.press(CommandEvent::Character(17));
    s.press_at_once(character('x'));
    s.command();
    s.redisplay();
    // x is charged the frame its step's redisplay submitted, the newest.
    assert_eq!(s.outcomes(), [(0, "awaited-input", None), (1, "rendered", Some(s.presented.get()))]);
    s.press(CommandEvent::Character(24));
    s.press_at_once(character('h'));
    s.command();
    s.redisplay();
    s.expect(&[(2, "awaited-input"), (3, "rendered")]);
    // f5 reads z after a redisplay that finds nothing to paint, so f5
    // waited for input; it pushes z back for the next step.
    s.press(named("f5"));
    s.press(character('z'));
    s.command();
    s.command();
    s.redisplay();
    s.expect(&[(4, "awaited-input"), (5, "unread")]);
    s.press(named("f6"));
    s.command();
    s.redisplay();
    s.expect(&[(6, "rendered")]);
    s.press(character('q'));
    assert_eq!(s.eval("(read-event)"), "113");
    s.expect(&[(7, "outside-command")]);
}

/// An embedder's event (`Vm::command_event`) runs a command step as any
/// command does: holding no native key, it names the key the step before
/// it held, which the next frame no longer shows alone.
#[test]
fn a_command_event_is_a_step() {
    let mut s = Session::new();
    s.press(character('a'));
    s.command();
    s.vm.command_event(character('b')).unwrap();
    s.redisplay();
    s.expect(&[(0, "unread")]);
}

/// The key that opens a prompt is charged the prompt's first frame
/// (`opened`), not the prompt: M-x's minibuffer, C-x C-f's after a prefix
/// with no echo. A prefix typed with a pause, whose read's redisplay finds
/// the frame as painted, waited for input; one whose read changed the
/// screen is charged that frame.
#[test]
fn an_opener_is_charged_its_prompts_first_frame() {
    let mut s = Session::new();
    let before = s.presented.get();
    s.press(CommandEvent::Character((1 << 27) | 'x' as i64));
    for c in "ignore".chars() { s.press(character(c)); }
    s.press(character('\n'));
    s.command();
    s.redisplay();
    let settled = s.outcomes();
    // A redisplay before the M-x read, then the minibuffer's first frame.
    assert_eq!(settled[0], (0, "opened", Some(before + 2)), "settled: {settled:?}");
    assert_eq!(settled.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), (0..8).collect::<Vec<_>>(), "settled: {settled:?}");
    assert!(settled[1..].iter().all(|(_, o, _)| *o == "rendered"), "settled: {settled:?}");
    let before = s.presented.get();
    s.press(CommandEvent::Character(24));
    s.press_at_once(CommandEvent::Character(6));
    s.press(character('z'));
    s.press(CommandEvent::Character(7));
    s.command();
    s.redisplay();
    let settled = s.outcomes();
    // The redisplay before the C-x read finds the frame as painted.
    assert_eq!(&settled[..3], &[(8, "awaited-input", None), (9, "opened", Some(before + 1)), (10, "rendered", Some(before + 2))], "settled: {settled:?}");
    assert_eq!(settled.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), (8..12).collect::<Vec<_>>(), "settled: {settled:?}");
    // C-f typed a while after C-x, the screen settled first: the read of
    // C-f redisplays, finds the frame as painted and submits nothing, so
    // C-x waited for input; C-f is charged the prompt's first frame.
    s.eval("(message nil)");
    s.redisplay();
    let before = s.presented.get();
    s.press(CommandEvent::Character(24));
    s.press(CommandEvent::Character(6));
    s.press(character('z'));
    s.press(CommandEvent::Character(7));
    s.command();
    s.redisplay();
    let settled = s.outcomes();
    assert_eq!(&settled[..3], &[(12, "awaited-input", None), (13, "opened", Some(before + 1)), (14, "rendered", Some(before + 2))], "settled: {settled:?}");
    assert_eq!(settled.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), (12..16).collect::<Vec<_>>(), "settled: {settled:?}");
    // A prefix whose read changed the screen is charged that frame: a key
    // hint, shown from `romacs--key-read-functions' as C-x is read (here
    // written into the shown buffer), is its echo.
    s.eval("(add-hook 'romacs--key-read-functions #'typed-hint)");
    let before = s.presented.get();
    s.press(CommandEvent::Character(24));
    s.press(CommandEvent::Character(6));
    s.press(character('z'));
    s.press(CommandEvent::Character(7));
    s.command();
    s.redisplay();
    let settled = s.outcomes();
    assert_eq!(&settled[..3], &[(16, "opened", Some(before + 1)), (17, "opened", Some(before + 2)), (18, "rendered", Some(before + 3))], "settled: {settled:?}");
    s.eval("(remove-hook 'romacs--key-read-functions #'typed-hint)");
    assert_eq!(settled.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), (16..20).collect::<Vec<_>>(), "settled: {settled:?}");
}

/// A step inside another (the minibuffer's, a recursive edit's) settles
/// its own keys at the prompt's redisplay, and hands them over then, while
/// the prompt still reads; the key that throws out of it belongs to the
/// step around it.
#[test]
fn nested_command_loops_settle_their_keys() {
    let mut s = Session::new();
    s.press(named("f7"));
    s.press(character('x'));
    s.press(character('\n'));
    s.command();
    s.redisplay();
    assert_eq!(s.eval("(buffer-substring (line-beginning-position) (line-end-position))"), "\"hexllo\"");
    // Reading C-j, the third read: f7 and x were handed over already.
    assert!(s.handed_at_reads.borrow()[2] >= 2, "handed at reads: {:?}", s.handed_at_reads.borrow());
    s.expect(&[(0, "opened"), (1, "rendered"), (2, "rendered")]);
    s.press(named("f8"));
    s.press(character('a'));
    s.press(CommandEvent::Character((1 << 27) | 3));
    s.command();
    s.redisplay();
    s.expect(&[(3, "opened"), (4, "rendered"), (5, "rendered")]);
}

/// A key from another frame is read after its `switch-frame', which is no
/// key: the step that reads it claims it, once, and the frame that shows
/// that frame's window charges it.
#[test]
fn a_deferred_key_is_claimed_once() {
    for burst in [false, true] {
        let mut s = Session::new();
        let other = s.eval("(frame-id (romacs--create-frame '((name . \"two\"))))").parse().expect("a frame id");
        s.deliver(character('k'), Some(other), burst);
        s.command();
        assert_eq!(s.eval("(frame-id (selected-frame))"), other.to_string());
        assert!(s.outcomes().is_empty());
        s.command();
        s.redisplay();
        s.expect(&[(0, "rendered")]);
    }
}

/// A C-g that quits a key sequence throws out of its step: the sequence's
/// keys still settle, each once.
#[test]
fn a_quit_sequence_settles_its_keys() {
    for burst in [false, true] {
        let mut s = Session::new();
        s.deliver(CommandEvent::Character(24), None, burst);
        s.deliver(CommandEvent::Character(7), None, burst);
        s.command();
        s.redisplay();
        let settled = s.outcomes();
        assert_eq!(settled.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), vec![0, 1], "settled: {settled:?}");
    }
}

#[test]
fn timer_unread_input_runs_before_a_pending_native_key() {
    let mut s = Session::new();
    s.press_at_once(character('a'));
    s.eval("(run-with-timer 0 nil (lambda () (push '(t . ?z) unread-command-events)))");
    s.command();
    assert_eq!(s.eval("(buffer-string)"), "\"hezllo\\nworld\\n\"");
    assert!(s.outcomes().is_empty());
    s.command();
    s.redisplay();
    assert_eq!(s.eval("(buffer-string)"), "\"hezallo\\nworld\\n\"");
    s.expect(&[(0, "rendered")]);
}

#[test]
fn pending_prefix_applies_input_decode_and_command_remapping() {
    let mut s = Session::new();
    assert!(!s.eval("(progn
        (define-key input-decode-map [f9] [6])
        (defun typed-remap () (interactive) (insert \"mapped\"))
        (global-set-key [remap find-file] #'typed-remap))").starts_with("VM-ERROR"));
    s.press_at_once(CommandEvent::Character(24));
    s.press_at_once(named("f9"));
    s.command();
    s.redisplay();
    assert_eq!(s.eval("(buffer-string)"), "\"hemappedllo\\nworld\\n\"");
    s.expect(&[(0, "awaited-input"), (1, "rendered")]);
}

#[test]
fn a_burst_records_and_replays_a_keyboard_macro() {
    let mut s = Session::new();
    for key in [24, 40, 97, 98, 24, 41, 24, 101] {
        s.press_at_once(CommandEvent::Character(key));
    }
    for _ in 0..5 {
        s.command();
    }
    s.redisplay();
    assert_eq!(s.eval("(buffer-string)"), "\"heababllo\\nworld\\n\"");
    let mut outcomes = s.outcomes();
    outcomes.sort_by_key(|(i, _, _)| *i);
    assert_eq!(outcomes.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), (0..8).collect::<Vec<_>>());
}

#[test]
fn quit_is_read_after_burst_input_at_top_level_and_in_the_minibuffer() {
    for prompt in [false, true] {
        let mut s = Session::new();
        assert_eq!(s.eval("(setq noninteractive nil)"), "nil");
        if prompt { s.press_at_once(named("f7")); }
        for key in [97, 98, 7] {
            s.press_at_once(CommandEvent::Character(key));
        }
        for _ in 0..if prompt { 1 } else { 3 } {
            s.command();
        }
        s.redisplay();
        assert_eq!(s.eval("(minibuffer-depth)"), "0");
        let expected = if prompt { "\"hello\\nworld\\n\"" } else { "\"heabllo\\nworld\\n\"" };
        assert_eq!(s.eval("(buffer-string)"), expected);
        let outcomes = s.outcomes();
        assert_eq!(outcomes.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), (0..s.keys.len()).collect::<Vec<_>>());
    }
}

/// A window deleted before the frame: the frame cannot show its step.
#[test]
fn a_window_deleted_before_the_frame_is_not_shown() {
    let mut s = Session::new();
    s.eval("(select-window (split-window))");
    s.press(character('w'));
    s.command();
    s.eval("(delete-window)");
    s.redisplay();
    s.expect(&[(0, "not-shown")]);
}

/// The step is Rust's (`romacs--command-loop-step`, `command_loop/step.rs`):
/// no Lisp wrapper or bracket primitive is left to call, once a command has
/// installed the command loop's Lisp half.
#[test]
fn the_command_step_is_the_engines() {
    let mut s = Session::new();
    s.press(character('a'));
    s.command();
    assert_eq!(s.eval("(mapcar #'fboundp '(romacs--typing-step romacs--typing-begin romacs--typing-end))"), "(nil nil nil)");
    assert_eq!(s.eval("(subrp (symbol-function 'romacs--command-loop-step))"), "t");
}

/// Keys thrown out of a step belong to the step around it, as the escape
/// passes it, and each settles once: an error a recursive edit's loop
/// catches, a user `catch' around a recursive edit, a signal out of a
/// keyboard macro's step. Each step ends once: the key after each case is
/// charged its own frame.
#[test]
fn escapes_hand_keys_to_the_enclosing_step() {
    let mut s = Session::new();
    s.eval(r#"(progn
  (setq typed-errors nil command-error-function (lambda (data _ _) (push (car data) typed-errors)))
  (global-set-key [f9] (lambda () (interactive) (error "Boom")))
  (global-set-key [f2] (lambda () (interactive) (throw 'typed-out nil)))
  (global-set-key [f12] (lambda () (interactive) (catch 'typed-out (recursive-edit)) (insert "c")))
  (global-set-key [f3] (lambda () (interactive) (execute-kbd-macro [f9]))))"#);
    // An error inside a recursive edit, caught by its loop.
    s.press(named("f8"));
    s.press(named("f9"));
    s.press(character('a'));
    s.press(CommandEvent::Character((1 << 27) | 3));
    s.command();
    s.redisplay();
    s.expect(&[(0, "opened"), (1, "awaited-input"), (2, "rendered"), (3, "rendered")]);
    s.press(character('b'));
    s.command();
    s.redisplay();
    s.expect(&[(4, "rendered")]);
    // A throw out of a recursive edit to a catch in the command around it.
    s.press(named("f12"));
    s.press(character('d'));
    s.press(named("f2"));
    s.command();
    s.redisplay();
    s.expect(&[(5, "opened"), (6, "rendered"), (7, "rendered")]);
    s.press(character('e'));
    s.command();
    s.redisplay();
    s.expect(&[(8, "rendered")]);
    // A signal out of a keyboard macro's step, out of `execute-kbd-macro'.
    s.press(named("f3"));
    s.command();
    s.redisplay();
    s.expect(&[(9, "unchanged")]);
    s.press(character('f'));
    s.command();
    s.redisplay();
    s.expect(&[(10, "rendered")]);
    assert_eq!(s.eval("typed-errors"), "(error error)");
}

/// A command that signals to the top level forms its candidate as the
/// signal passes, before `cmd-error' and the resume: the first redisplay
/// settles it. A quit `post-command-hook' signals, which the hook's runner
/// catches inside the step, leaves it to end once.
#[test]
fn top_level_escapes_settle_at_the_first_redisplay() {
    let mut s = Session::new();
    s.eval(r#"(progn
  (setq typed-errors nil command-error-function (lambda (data _ _) (push (car data) typed-errors)))
  (global-set-key [f9] (lambda () (interactive) (insert "e") (error "Boom")))
  (defun typed-quit () (remove-hook 'post-command-hook #'typed-quit) (signal 'quit nil)))"#);
    s.press(named("f9"));
    s.command();
    s.redisplay();
    s.expect(&[(0, "rendered")]);
    s.eval("(add-hook 'post-command-hook #'typed-quit)");
    s.press(character('q'));
    s.command();
    s.redisplay();
    s.expect(&[(1, "rendered")]);
    s.press(character('b'));
    s.command();
    s.redisplay();
    s.expect(&[(2, "rendered")]);
    assert_eq!(s.eval("typed-errors"), "(error)");
}

/// A command's `unwind-protect' cleanup runs before its step ends, so the
/// step is charged the cleanup's edit (here past the painted head).
#[test]
fn a_cleanup_runs_inside_its_step() {
    let mut s = Session::new();
    s.eval(r#"(progn
  (setq typed-errors nil command-error-function (lambda (data _ _) (push (car data) typed-errors)))
  (global-set-key [f4] (lambda () (interactive) (unwind-protect (error "Boom") (typed-tail)))))"#);
    s.paint.set(Paint::Head(2));
    s.press(named("f4"));
    s.command();
    s.redisplay();
    s.expect(&[(0, "offscreen")]);
}

/// A collection while a step runs, at the top level and in a recursive
/// edit's step, moves nothing the step holds (moving mode: every
/// collection compacts).
#[test]
fn a_collection_inside_a_step() {
    let mut s = Session::new();
    s.vm.set_gc_moving(true);
    s.eval(r#"(global-set-key [f2] (lambda () (interactive) (garbage-collect) (insert "g") (garbage-collect)))"#);
    s.press(named("f2"));
    s.command();
    s.redisplay();
    s.expect(&[(0, "rendered")]);
    s.press(named("f8"));
    s.press(named("f2"));
    s.press(CommandEvent::Character((1 << 27) | 3));
    s.command();
    s.redisplay();
    s.expect(&[(1, "opened"), (2, "rendered"), (3, "rendered")]);
    s.press(character('b'));
    s.command();
    s.redisplay();
    s.expect(&[(4, "rendered")]);
}

/// A step inside a read: an input method that opens a minibuffer while the
/// outer step reads its key. The minibuffer's steps begin and end inside
/// the outer one, each key settles once, and the outer step ends after
/// them: the key after it is charged its own frame.
#[test]
fn a_step_inside_a_read_ends_inside_it() {
    let mut s = Session::new();
    s.eval(r#"(progn
  (defun typed-im (key) (if (eq key ?a) (append (read-string "im: ") nil) (list key)))
  (setq input-method-function #'typed-im))"#);
    s.press(character('a'));
    s.press(character('x'));
    s.press(character('\n'));
    s.command();
    s.eval("(setq input-method-function nil)");
    s.redisplay();
    assert_eq!(s.eval("(buffer-substring (line-beginning-position) (line-end-position))"), "\"hexllo\"");
    let settled = s.outcomes();
    let mut keys: Vec<usize> = settled.iter().map(|(i, _, _)| *i).collect();
    keys.sort_unstable();
    assert_eq!(keys, vec![0, 1, 2], "each key once: {settled:?}");
    s.press(character('b'));
    s.command();
    s.redisplay();
    s.expect(&[(3, "rendered")]);
}

/// A command that returns normally inside a recursive edit, whose turn's
/// end hook alone throws out to a catch in the command around the edit:
/// its key belongs to the step around it, once, and the key after is
/// charged its own frame.
#[test]
fn an_end_hooks_escape_hands_keys_to_the_enclosing_step() {
    let mut s = Session::new();
    s.eval(r#"(progn
  (defvar typed-thrown nil)
  (defun typed-quiet () (interactive))
  (defun typed-end (_kind outcome)
    (when (and (eq this-command 'typed-quiet) (not typed-thrown)) (setq typed-thrown t) (throw 'typed-out outcome)))
  (global-set-key [f2] 'typed-quiet)
  (global-set-key [f12] (lambda () (interactive) (catch 'typed-out (recursive-edit)) (insert "c"))))"#);
    s.press(named("f12"));
    s.press(character('d'));
    s.press(named("f2"));
    s.eval("(fset 'romacs-turn-end #'typed-end)");
    s.command();
    s.eval("(fset 'romacs-turn-end #'ignore)");
    s.redisplay();
    s.expect(&[(0, "opened"), (1, "rendered"), (2, "rendered")]);
    s.press(character('e'));
    s.command();
    s.redisplay();
    s.expect(&[(3, "rendered")]);
}

//! `read-from-minibuffer' reading a host keyboard in the middle of an
//! evaluation (host_input.rs): GNU keyboard.c `read_char' redisplays, then
//! waits, while the command that prompted stays suspended.
//!
//! Expected minibuffer contents come from live GNU 32.0.50, not from VM2:
//! `ert-simulate-keys' with a `post-command-hook' recording `buffer-string'
//! in the minibuffer (evidence: crates/romacs-vm-gui/evidence/prompt/
//! gnu-prompt.el and gnu-prompt.out). GNU printed, for keys "a b c RET" at
//! "Name: ": RESULT "abc", contents "Name: " "Name: a" "Name: ab" "Name: abc";
//! for "a C-g" at "P: ": (quit (minibuffer-quit)).
use romacs_vm::{CommandEvent, HostEvent, HostFrame, HostInput, Vm};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

#[derive(Default)]
struct Seen {
    /// Minibuffer-window text at each redisplay.
    mini: Vec<String>,
    /// Was the minibuffer window the selected one at that redisplay?
    mini_selected: Vec<bool>,
    /// Mode line of the first window at each redisplay.
    mode_lines: Vec<String>,
    /// Frame width at each redisplay.
    widths: Vec<u32>,
    reads: usize,
}

struct Script {
    events: VecDeque<HostEvent>,
    pending: bool,
    seen: Rc<RefCell<Seen>>,
    /// Layout end (a byte) reported for the first window, as a painter would.
    first_end: Option<usize>,
}

impl HostInput for Script {
    fn input_pending(&mut self) -> bool { self.pending }
    fn redisplay(&mut self, frame: HostFrame) -> Result<Vec<romacs_vm::WindowEnd>, String> {
        let mut seen = self.seen.borrow_mut();
        let mini = frame.frame.windows.last().ok_or("frame without minibuffer")?;
        seen.mini.push(mini.snapshot.text.utf8.clone());
        seen.mini_selected.push(mini.snapshot.id == frame.selected);
        seen.mode_lines.push(
            frame.frame.windows[0].snapshot.mode_line.as_ref().map(|m| m.utf8.clone()).unwrap_or_default(),
        );
        seen.widths.push(frame.frame.width);
        Ok(self.first_end.map(|end| vec![romacs_vm::WindowEnd { id: frame.frame.windows[0].snapshot.id, end, visible_end: 0, body_height: 0.0, rows: vec![], origin_y: 0.0, point: None }]).unwrap_or_default())
    }
    fn next_event(&mut self, _: Option<std::time::Duration>) -> Result<HostEvent, String> {
        self.seen.borrow_mut().reads += 1;
        // An exhausted script fails the request instead of hanging the test.
        self.events.pop_front().ok_or_else(|| "host script exhausted".to_string())
    }
}

fn key(c: char) -> HostEvent { HostEvent::Key(CommandEvent::Character(c as i64)) }
const RET: HostEvent = HostEvent::Key(CommandEvent::Character(13));
const CG: HostEvent = HostEvent::Key(CommandEvent::Character(7));

fn vm_with(events: Vec<HostEvent>, pending: bool) -> (Vm, Rc<RefCell<Seen>>) {
    let mut vm = Vm::new();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    // Install the Lisp half before the host is attached. MNB DEFECT, not this
    // lane's: on a fresh VM the FIRST prompt, called outside any
    // condition-case, fails with "S0 call depth exceeded" (host or not);
    // wrapped calls and every later call work. Batch, this reaches the gate.
    assert_eq!(
        eval(&mut vm, "(condition-case e (read-string \"\") (error e))"),
        "(end-of-file \"Error reading from stdin\")"
    );
    let seen = Rc::new(RefCell::new(Seen::default()));
    vm.set_host_input(Some(Box::new(Script { events: events.into(), pending, seen: seen.clone(), first_end: None })));
    (vm, seen)
}

fn eval(vm: &mut Vm, source: &str) -> String {
    match vm.eval_source(source) {
        Ok(value) => value.display().unwrap(),
        Err(e) => format!("VM-ERROR {e}"),
    }
}

/// The prompt is displayed in the selected minibuffer window before every
/// key, each key echoes into it, and RET returns the text to the waiting Lisp.
#[test]
fn host_keys_reach_a_real_prompt_and_ret_returns_the_string() {
    let (mut vm, seen) = vm_with(vec![key('a'), key('b'), key('c'), RET], false);
    assert_eq!(eval(&mut vm, "(read-from-minibuffer \"Name: \")"), "\"abc\"");
    let seen = seen.borrow();
    assert_eq!(seen.mini, ["Name: ", "Name: a", "Name: ab", "Name: abc"], "GNU's minibuffer contents per key");
    assert_eq!(seen.mini_selected, [true; 4], "the prompt's window is selected while it waits");
    assert_eq!(seen.reads, 4);
    // read_minibuf_unwind gives the minibuffer window back its idle buffer.
    assert_eq!(eval(&mut vm, "(eq (selected-window) (minibuffer-window))"), "nil");
}

/// C-g at the prompt SIGNALS `minibuffer-quit' (GNU: (quit (minibuffer-quit)));
/// it does not return.
#[test]
fn c_g_signals_minibuffer_quit() {
    let (mut vm, seen) = vm_with(vec![key('a'), CG], false);
    assert_eq!(
        eval(&mut vm, "(condition-case q (list 'returned (read-from-minibuffer \"P: \")) (error (list 'error q)) (quit (list 'quit q)))"),
        "(quit (minibuffer-quit))"
    );
    assert_eq!(seen.borrow().mini, ["P: ", "P: a"]);
    // A later prompt still works: the level was restored by the unwind.
    vm.set_host_input(Some(Box::new(Script { events: vec![key('z'), RET].into(), pending: false, seen: seen.clone(), first_end: None })));
    assert_eq!(eval(&mut vm, "(read-string \"Q: \")"), "\"z\"");
}

/// Without a host keyboard VM2 stays batch GNU (minibuf.c:659).
#[test]
fn detached_host_is_batch_end_of_file() {
    let (mut vm, seen) = vm_with(vec![key('a'), RET], false);
    vm.set_host_input(None);
    assert_eq!(
        eval(&mut vm, "(condition-case e (read-from-minibuffer \"P: \") (error e))"),
        "(end-of-file \"Error reading from stdin\")"
    );
    assert_eq!(seen.borrow().reads, 0);
    assert_eq!(eval(&mut vm, "(romacs--read-host-event)"), "nil", "no host: end of input");
}

/// A keyboard macro still wins over the host keyboard (GNU reads the macro).
#[test]
fn keyboard_macro_input_is_not_taken_from_the_host() {
    let (mut vm, seen) = vm_with(vec![key('h'), RET], false);
    assert_eq!(
        eval(&mut vm, "(let ((unread-command-events (append \"mac\\r\" nil)) (executing-kbd-macro t)) (read-from-minibuffer \"P: \"))"),
        "\"mac\""
    );
    assert_eq!(seen.borrow().reads, 0);
}

/// Values the prompting form holds wait in its suspended registers. A command
/// typed at the prompt collects with those registers live (poll_resume), after
/// each host wait has handed the stack back; identity and bytes survive.
#[test]
fn values_held_across_host_waits_survive_forced_collections() {
    let churn = HostEvent::Key(CommandEvent::Character(1)); // C-a, bound below
    let (mut vm, _) = vm_with(vec![key('x'), churn.clone(), key('y'), churn, RET], false);
    vm.eval_source(
        "(defun host-input-churn () (interactive) (let ((n 0)) (while (< n 20000) (setq n (1+ n)) (cons n (make-string 3 ?q))))) \
         (define-key minibuffer-local-map \"\\C-a\" 'host-input-churn)",
    )
    .unwrap();
    vm.set_collection_floor(1);
    let before = vm.heap_stats().collections;
    let result = eval(
        &mut vm,
        "(let* ((s (concat \"held-\" (make-string 3 ?é) \"-bytes\")) (v (vector s 'sym 42)) (c (list v s))) \
           (let ((answer (read-from-minibuffer \"P: \"))) \
             (list answer (eq (car c) v) (eq (aref v 0) s) s (string-bytes s) (aref v 2))))",
    );
    let during = vm.heap_stats().collections - before;
    assert_eq!(result, "(\"xy\" t t \"held-ééé-bytes\" 17 42)");
    assert!(during >= 2, "the churn commands must collect mid-prompt ({during} collections)");
}

/// Redisplay inside the wait runs Lisp (a mode-line `:eval') in a nested
/// engine while the prompting frame is suspended, then the outer frame goes on.
#[test]
fn redisplay_lisp_runs_nested_inside_the_wait() {
    let (mut vm, seen) = vm_with(vec![key('k'), RET], false);
    vm.set_collection_floor(1);
    vm.eval_source("(defvar mode-line-format nil)").unwrap();
    vm.eval_source("(setq mode-line-format '((:eval (format \"ml-%d\" (length (list 1 2 3 4 5 6 7))))))").unwrap();
    assert_eq!(eval(&mut vm, "(let ((keep (list 1 2 3))) (list (read-from-minibuffer \"P: \") keep))"), "(\"k\" (1 2 3))");
    let seen = seen.borrow();
    assert_eq!(seen.mini, ["P: ", "P: k"]);
    assert!(seen.mode_lines.iter().all(|m| m.contains("ml-7")), "{:?} {:?}", seen.mode_lines, vm.take_display_diagnostics());
}

/// Pending input skips redisplay (keyboard.c detect_input_pending); a resize
/// redisplays at the new geometry and keeps waiting; a closed frame signals
/// `quit' through every level.
#[test]
fn pending_input_resize_and_close() {
    let (mut vm, seen) = vm_with(vec![key('p'), RET], true);
    assert_eq!(eval(&mut vm, "(read-string \"P: \")"), "\"p\"");
    assert!(seen.borrow().mini.is_empty(), "no redisplay while input is pending");

    let (mut vm, seen) = vm_with(vec![HostEvent::Resize { width: 640, height: 480 }, key('r'), RET], false);
    assert_eq!(eval(&mut vm, "(read-string \"P: \")"), "\"r\"");
    assert_eq!(seen.borrow().widths, [800, 640, 640]);

    let (mut vm, _) = vm_with(vec![key('c'), HostEvent::Closed], false);
    assert_eq!(
        eval(&mut vm, "(condition-case q (read-string \"P: \") (error (list 'error q)) (quit (list 'quit q)))"),
        "(quit (quit))"
    );
}


/// The painter's window ends are committed as GNU's redisplay does, so Lisp
/// after the prompt sees the `window-end' of the frame that was shown.
#[test]
fn layout_ends_from_the_wait_are_committed() {
    let (mut vm, seen) = vm_with(vec![], false);
    vm.eval_source("(insert \"hello world\")").unwrap();
    let before = eval(&mut vm, "(window-end)");
    vm.set_host_input(Some(Box::new(Script { events: vec![RET].into(), pending: false, seen: seen.clone(), first_end: Some(5) })));
    assert_eq!(eval(&mut vm, "(progn (read-string \"P: \") (window-end))"), "6", "window-end before the prompt was {before}");
}

/// Every call path reaches the same engine-control read: direct, `funcall'
/// and `apply' (threaded.rs routes all three through `reentrant_load').
/// A wrong arity signals instead of waiting.
#[test]
fn every_call_path_reads_through_the_reentrant_primitive() {
    let (mut vm, seen) = vm_with(vec![key('d'), key('f'), key('a')], false);
    vm.set_collection_floor(1);
    assert_eq!(
        eval(&mut vm, "(let ((keep (list 7 8))) (list (romacs--read-host-event) (funcall 'romacs--read-host-event) (apply #'romacs--read-host-event nil) keep))"),
        "(100 102 97 (7 8))"
    );
    assert_eq!(seen.borrow().reads, 3);
    assert_eq!(
        eval(&mut vm, "(condition-case e (romacs--read-host-event 1 nil 3) (error (car e)))"),
        "wrong-number-of-arguments"
    );
}

/// keyboard.c read_char: a host character goes through
/// `keyboard-translate-table' (a char-table, or a string or vector it is
/// shorter than), a nil entry meaning no translation; macro and unread
/// events do not.
#[test]
fn host_characters_go_through_keyboard_translate_table() {
    let (mut vm, _) = vm_with(vec![key('x'), key('q'), RET], false);
    assert_eq!(eval(&mut vm, "(let ((keyboard-translate-table (make-char-table 'keyboard-translate-table))) (aset keyboard-translate-table ?x ?y) (read-string \"T: \"))"), "\"yq\"");
    let (mut vm, _) = vm_with(vec![key('a'), RET], false);
    assert_eq!(eval(&mut vm, "(let ((keyboard-translate-table (make-char-table 'keyboard-translate-table))) (aset keyboard-translate-table ?a ?b) (setq unread-command-events (list ?a)) (read-string \"T: \"))"), "\"ab\"");
    let (mut vm, _) = vm_with(vec![key('x'), RET], false);
    assert_eq!(eval(&mut vm, "(let ((keyboard-translate-table \"\\0z\")) (read-string \"T: \"))"), "\"x\"");
}

/// keyboard.c read_char: a focus change arriving while Lisp reads (M-x, any
/// minibuffer prompt) runs its `special-event-map' binding at once, with the
/// event as `last-input-event', and is never returned as input; the read
/// goes on to the next key.
#[test]
fn focus_events_during_a_read_run_their_binding_and_are_not_input() {
    let (mut vm, _) = vm_with(vec![HostEvent::Focus(false), HostEvent::Focus(true), key('a'), RET], false);
    eval(&mut vm, "(progn (setq focus-log nil)
                     (defun handle-focus-in (event) (interactive \"e\")
                       (setq focus-log (cons (list (car event) (framep (car (cdr event))) (eq last-input-event event)) focus-log)))
                     (defun handle-focus-out (event) (interactive \"e\")
                       (setq focus-log (cons (list (car event) (framep (car (cdr event)))) focus-log))))");
    assert_eq!(eval(&mut vm, "(read-string \"P: \")"), "\"a\"");
    assert_eq!(eval(&mut vm, "(reverse focus-log)"), "((focus-out t) (focus-in t t))");
}

/// What a special event's binding changes is painted before the read blocks
/// again: focus-out stops the blink timers and shows the cursor, and that
/// state must reach the screen while Emacs waits for the next key.
#[test]
fn a_special_events_binding_is_redisplayed_before_the_next_wait() {
    let (mut vm, seen) = vm_with(vec![HostEvent::Focus(false), key('a'), RET], false);
    // `mode-line-format' is per-buffer and the binding runs in the
    // minibuffer, so both set the default every window's buffer shows.
    eval(&mut vm, "(progn (set-default (quote mode-line-format) \"before\")
                     (defun handle-focus-out (event) (interactive \"e\") (set-default (quote mode-line-format) \"after\")))");
    assert_eq!(eval(&mut vm, "(read-string \"P: \")"), "\"a\"");
    let seen = seen.borrow();
    assert_eq!(seen.mini, ["P: ", "P: ", "P: a"], "one redisplay after the focus binding, before the key");
    assert_eq!(seen.mode_lines[..2], ["before", "after"]);
}

/// An event a special event's binding (as a timer or a filter would) queues
/// while the host waits outside read_char's auto-save `sit_for' (a
/// `read-event', not a command's keys) is the wait's input, read as the
/// keyboard's (kbd_buffer_get_event, keyboard.c:4169): counted, and wiping
/// the echo area (keyboard.c:3231), so `read-event''s prompt goes once it
/// comes. That prompt is shown, never logged (message_with_string).
#[test]
fn an_event_queued_during_the_wait_is_read_as_keyboard_input() {
    let (mut vm, _) = vm_with(vec![HostEvent::Focus(true)], false);
    assert_eq!(
        eval(&mut vm, "(progn (message \"before\")
           (define-key special-event-map [focus-in] (lambda () (interactive) (setq unread-command-events (list ?z))))
           (let* ((count num-nonmacro-input-events) (got (read-event \"Pick: \")))
             (list got (current-message) (- num-nonmacro-input-events count)
                   (with-current-buffer \"*Messages*\" (and (string-search \"Pick\" (buffer-string)) t)))))"),
        "(122 nil 1 nil)"
    );
}

/// A display whose pointer stands at one place.
struct Pointing(Option<(i32, i32)>);

impl HostInput for Pointing {
    fn input_pending(&mut self) -> bool { false }
    fn redisplay(&mut self, _: HostFrame) -> Result<Vec<romacs_vm::WindowEnd>, String> { Ok(vec![]) }
    fn next_event(&mut self, _: Option<std::time::Duration>) -> Result<HostEvent, String> { Err("no events".into()) }
    fn pointer(&mut self) -> Option<(i32, i32)> { self.0 }
}

/// `mouse-pixel-position' is the host's answer; `mouse-position' is that in
/// characters (pixel_to_glyph_coords, rounding down at the frame's edge);
/// a pointer elsewhere is nil.
#[test]
fn mouse_position_reads_the_host_pointer() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    let form = "(list (cdr (mouse-pixel-position)) (cdr (mouse-position)) (mouse-position-in-root-frame))";
    vm.set_host_input(Some(Box::new(Pointing(Some((45, 61))))));
    assert_eq!(vm.eval_source(form).unwrap().display().unwrap(), "((45 . 61) (4 . 3) (4 . 3))");
    vm.set_host_input(Some(Box::new(Pointing(Some((-1, -1))))));
    assert_eq!(vm.eval_source("(cdr (mouse-position))").unwrap().display().unwrap(), "(-1 . -1)");
    vm.set_host_input(Some(Box::new(Pointing(None))));
    assert_eq!(vm.eval_source("(cdr (mouse-position))").unwrap().display().unwrap(), "(nil)");
}

/// Host keyboard mock that records each timeout passed to `next_event` and
/// returns scripted events, sleeping briefly on `HostEvent::Timeout`.
struct TimedScript {
    events: VecDeque<HostEvent>,
    timeouts: Rc<RefCell<Vec<Option<std::time::Duration>>>>,
}

impl HostInput for TimedScript {
    fn input_pending(&mut self) -> bool { false }
    fn redisplay(&mut self, _: HostFrame) -> Result<Vec<romacs_vm::WindowEnd>, String> { Ok(vec![]) }
    fn next_event(&mut self, timeout: Option<std::time::Duration>) -> Result<HostEvent, String> {
        self.timeouts.borrow_mut().push(timeout);
        let event = self.events.pop_front().ok_or_else(|| "host script exhausted".to_string())?;
        if matches!(event, HostEvent::Timeout) {
            let sleep = timeout.unwrap_or(std::time::Duration::from_millis(15)).min(std::time::Duration::from_millis(25));
            std::thread::sleep(sleep + std::time::Duration::from_millis(2));
        }
        Ok(event)
    }
}

/// With host parking enabled, `Vm::idle_round` still defers ripe timers to
/// `Vm::run_timer_turn`, while `read_char`'s wait (`host_char`) runs both
/// ordinary and idle timers directly instead of busy-polling at 0.0s.
#[test]
fn ripe_timer_runs_during_host_read_with_host_parking_enabled() {
    use std::time::Duration;
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.set_host_parking(true);
    eval(&mut vm, "(progn
        (defvar timer-list nil)
        (defvar timer-idle-list nil)
        (defvar t-ran nil)
        (defvar t-idle-ran nil)
        (defun timer-event-handler (timer) (apply (aref timer 5) (aref timer 6)))
        (defun t-ripe (fn)
          (let* ((s (1- (float-time))) (whole (floor s)))
            (vector nil (/ whole 65536) (% whole 65536) 0 nil fn nil nil 0 nil)))
        (setq timer-list (list (t-ripe (lambda () (setq t-ran 'ran))))))");

    // Outer idle round still defers ripe timers when host parking is enabled.
    let round = vm.idle_round(false).unwrap().expect("idle round");
    assert!(!round.ran, "outer idle_round defers timers under host parking");
    assert_eq!(round.delay, Some(Duration::ZERO));
    assert_eq!(eval(&mut vm, "t-ran"), "nil");

    // Inside a host read, the ripe ordinary timer runs instead of hot-spinning.
    let timeouts = Rc::new(RefCell::new(Vec::new()));
    vm.set_host_input(Some(Box::new(TimedScript {
        events: VecDeque::from([key('x')]),
        timeouts: timeouts.clone(),
    })));
    assert_eq!(eval(&mut vm, "(read-event nil nil 0.2)"), "120");
    assert_eq!(eval(&mut vm, "t-ran"), "ran");
    assert_eq!(timeouts.borrow().len(), 1);
    assert!(timeouts.borrow()[0].is_some_and(|d| d > Duration::from_millis(50)), "must not hot-poll at 0s: {:?}", *timeouts.borrow());

    // Inside a prefix read (e.g. C-x waiting for the next key), an idle timer
    // becomes ripe and runs, then the read waits with no zero-delay spin.
    timeouts.borrow_mut().clear();
    eval(&mut vm, "(progn
        (use-local-map (make-sparse-keymap))
        (define-key (current-local-map) [24 97] 'done)
        (setq timer-list nil
              timer-idle-list (list (vector nil 0 0 10000 nil (lambda () (setq t-idle-ran 'idle-ran)) nil t 0 nil))))");
    vm.set_host_input(Some(Box::new(TimedScript {
        events: VecDeque::from([HostEvent::Timeout, key('a')]),
        timeouts: timeouts.clone(),
    })));
    assert_eq!(eval(&mut vm, "(let ((unread-command-events (list 24))) (read-key-sequence-vector nil))"), "[24 97]");
    assert_eq!(eval(&mut vm, "t-idle-ran"), "idle-ran");
    let seen = timeouts.borrow();
    assert_eq!(seen.len(), 2, "one wait until idle timer, one blocking wait after it ran: {seen:?}");
    assert!(seen[0].is_some_and(|d| d <= Duration::from_millis(50)), "first wait bounded by idle timer: {seen:?}");
    assert_eq!(seen[1], None, "second wait blocks cleanly instead of spinning at 0s: {seen:?}");
}

/// Non-cons values in `unread-command-events` (or the other unread queues) and
/// the non-cons tail left after popping a dotted list do not count as pending
/// unread events and do not spin `read-char`.
#[test]
fn malformed_unread_queues_do_not_report_pending_or_spin_read_char() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    let timeouts = Rc::new(RefCell::new(Vec::new()));
    vm.set_host_input(Some(Box::new(TimedScript {
        events: VecDeque::from([HostEvent::Timeout, HostEvent::Timeout, HostEvent::Timeout]),
        timeouts: timeouts.clone(),
    })));

    // Non-nil atoms in any unread queue are not cons pairs, so not pending.
    for (var, val) in [
        ("unread-command-events", "42"),
        ("unread-command-events", "'foo"),
        ("unread-post-input-method-events", "42"),
        ("unread-input-method-events", "'bar"),
    ] {
        eval(&mut vm, &format!("(setq unread-command-events nil unread-post-input-method-events nil unread-input-method-events nil {var} {val})"));
        assert!(!vm.unread_pending(), "{var} = {val} must not be pending");
    }

    // Timed `read-char` with a non-cons atom times out cleanly instead of spinning.
    eval(&mut vm, "(setq unread-command-events 42 unread-post-input-method-events nil unread-input-method-events nil)");
    let start = std::time::Instant::now();
    assert_eq!(eval(&mut vm, "(read-char nil nil 0.02)"), "nil");
    assert!(start.elapsed() < std::time::Duration::from_millis(500));
    assert!(!timeouts.borrow().is_empty(), "must poll host instead of spinning in read_char");

    // Dotted list `(?a . 42)`: pending before popping `?a`, not pending after.
    timeouts.borrow_mut().clear();
    eval(&mut vm, "(setq unread-command-events (cons ?a 42))");
    assert!(vm.unread_pending(), "cons cell head is pending");
    assert_eq!(eval(&mut vm, "(read-char nil nil 0.05)"), "97");
    assert!(!vm.unread_pending(), "dotted non-cons tail 42 must not be pending");
    assert_eq!(eval(&mut vm, "unread-command-events"), "42");
    assert_eq!(eval(&mut vm, "(read-char nil nil 0.02)"), "nil");
    assert!(!timeouts.borrow().is_empty(), "must poll host once only dotted tail remains");
}

/// Host keyboard mock that keeps delivering a rejected non-character event
/// every `interval` until the requested timeout is shorter (or always, when
/// `respect_timeout` is false), recording every timeout requested.
struct RejectedStream {
    interval: std::time::Duration,
    respect_timeout: bool,
    timeouts: Rc<RefCell<Vec<Option<std::time::Duration>>>>,
}

impl HostInput for RejectedStream {
    fn input_pending(&mut self) -> bool { false }
    fn redisplay(&mut self, _: HostFrame) -> Result<Vec<romacs_vm::WindowEnd>, String> { Ok(vec![]) }
    fn next_event(&mut self, timeout: Option<std::time::Duration>) -> Result<HostEvent, String> {
        self.timeouts.borrow_mut().push(timeout);
        if self.respect_timeout
            && let Some(limit) = timeout
            && limit <= self.interval
        {
            std::thread::sleep(limit);
            return Ok(HostEvent::Timeout);
        }
        std::thread::sleep(self.interval);
        Ok(HostEvent::Key(CommandEvent::Named("f5".into())))
    }
}

/// Repeated non-character events rejected by `read-char-exclusive` must not
/// reset its timeout deadline.
#[test]
fn read_char_exclusive_timeout_is_not_extended_by_rejected_events() {
    use std::time::{Duration, Instant};
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();

    // Case 1: rejected events arrive faster than the 60ms timeout; remaining
    // timeout passed to the host shrinks until it expires.
    let timeouts = Rc::new(RefCell::new(Vec::new()));
    vm.set_host_input(Some(Box::new(RejectedStream {
        interval: Duration::from_millis(15),
        respect_timeout: true,
        timeouts: timeouts.clone(),
    })));
    let start = Instant::now();
    assert_eq!(eval(&mut vm, "(read-char-exclusive nil nil 0.06)"), "nil");
    let elapsed = start.elapsed();
    assert!(elapsed < Duration::from_millis(300), "timeout must not extend indefinitely: {elapsed:?}");
    let seen = timeouts.borrow();
    assert!(seen.len() >= 2, "expected multiple polls before deadline: {seen:?}");
    let first = seen[0].expect("first poll timed");
    let last = seen.last().copied().flatten().expect("last poll timed");
    assert!(last < first, "remaining timeout must shrink across retries: {seen:?}");
    drop(seen);

    // Case 2: even if a rejected event arrives right at/after the deadline,
    // `filter_events` returns nil immediately without another read.
    timeouts.borrow_mut().clear();
    vm.set_host_input(Some(Box::new(RejectedStream {
        interval: Duration::from_millis(10),
        respect_timeout: false,
        timeouts: timeouts.clone(),
    })));
    let start = Instant::now();
    assert_eq!(eval(&mut vm, "(read-char-exclusive nil nil 0.03)"), "nil");
    let elapsed = start.elapsed();
    assert!(elapsed < Duration::from_millis(200), "expired deadline must return nil immediately: {elapsed:?}");
}


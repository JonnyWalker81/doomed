//! Turns parked at a wait off the native stack (`park.rs`): resumed in any
//! order, a collection between each step, quit and error at a resume, and a
//! wait in a nested engine still made in place.
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;
#[path = "support/own_test.rs"]
mod own_test;

use romacs_core::{Step, TurnId, Wait, Woke};
use romacs_vm::Vm;
use std::time::Instant;

fn text(vm: &mut Vm, form: &str) -> String {
    vm.eval_source(form).and_then(romacs_vm::Local::display).unwrap()
}

fn bootstrap(moving: bool, verify: bool, stress: u32) -> Vm {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    vm.set_gc_threads(1);
    vm.set_gc_moving(moving);
    vm.set_gc_verify(verify);
    vm.set_gc_stress(stress);
    text(&mut vm, "(progn (defvar s1-special 'outer) (defvar t-unwound nil))");
    vm
}

/// The host's side of a parked turn's wait: these sleeps watch no
/// descriptor that becomes ready, so it waits out the deadline.
fn host_wait(step: &Step) -> Woke {
    let Step::Waiting(Wait::Poll { fds, deadline }) = step else { panic!("a turn waits on a poll: {step:?}") };
    let end = deadline.expect("a sleep has a deadline");
    std::thread::sleep(end.saturating_duration_since(Instant::now()));
    Woke::Polled(vec![0; fds.len()])
}

/// Resume ID until it ends, a collection before each resume.
fn finish(vm: &mut Vm, id: TurnId, mut step: Step) {
    while step != Step::Done {
        text(vm, "(garbage-collect)");
        step = vm.resume_turn(id, host_wait(&step)).unwrap();
    }
}

#[test]
fn turns_park_at_their_waits_and_resume_in_any_order() {
    for (moving, verify, stress) in [(false, false, 0), (true, true, 0), (true, true, 3), (true, true, 1)] {
        let mut vm = bootstrap(moving, verify, stress);
        let (a, b) = (TurnId(1), TurnId(2));
        let parked_a = vm.run_turn(a, r#"(setq t-a (let ((s1-special 'a) (cell (list 'kept)))
                                                    (sleep-for 0.02)
                                                    (garbage-collect)
                                                    (sleep-for 0.02)
                                                    (list s1-special cell)))"#).unwrap();
        assert!(matches!(parked_a, Step::Waiting(_)), "{parked_a:?}");
        assert_eq!(text(&mut vm, "(progn (garbage-collect) s1-special)"), "outer", "A's binding left with it");
        let parked_b = vm.run_turn(b, "(setq t-b (let ((s1-special 'b)) (sleep-for 0.01) s1-special))").unwrap();
        assert!(matches!(parked_b, Step::Waiting(_)), "{parked_b:?}");
        text(&mut vm, "(garbage-collect)");
        // A first: a lend's stack would have to finish B before A.
        let parked_a = vm.resume_turn(a, host_wait(&parked_a)).unwrap();
        finish(&mut vm, b, parked_b);
        finish(&mut vm, a, parked_a);
        assert_eq!(text(&mut vm, "(list t-a t-b s1-special)"), "((a (kept)) b outer)", "{moving} {verify} {stress}");
        let ended = vm.resume_turn(a, Woke::Polled(Vec::new())).unwrap_err();
        assert!(ended.to_string().contains("no turn waits"), "{ended}");
    }
}

#[test]
fn a_turn_woken_early_parks_again_from_its_continuation() {
    let mut vm = bootstrap(true, true, 0);
    let id = TurnId(5);
    let mut step = vm.run_turn(id, "(setq t-e (progn (sleep-for 2) 'slept))").unwrap();
    // Woken with nothing ready long before its deadline: the wait's next
    // round parks again from the continuation's own activation.
    for _ in 0..3 {
        text(&mut vm, "(garbage-collect)");
        let Step::Waiting(Wait::Poll { fds, .. }) = &step else { panic!("{step:?}") };
        step = vm.resume_turn(id, Woke::Polled(vec![0; fds.len()])).unwrap();
        assert!(matches!(step, Step::Waiting(_)), "{step:?}");
    }
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "t-e"), "slept");
}

#[test]
fn a_turn_parks_through_the_calls_commands_wait_under() {
    let mut vm = bootstrap(true, true, 3);
    text(&mut vm, "(progn (defvar t-hook nil) (add-hook 't-hook (lambda () (sleep-for 0.01))))");
    let id = TurnId(6);
    let step = vm.run_turn(id, r#"(setq t-w (with-timeout (5 'timed-out)
                                  (run-hooks 't-hook)
                                  (mapc (lambda (s) (apply #'sleep-for (list s))) '(0.01 0.01))
                                  (funcall (lambda () (accept-process-output nil 0.01)))
                                  'done))"#).unwrap();
    assert!(matches!(step, Step::Waiting(_)), "{step:?}");
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "t-w"), "done");
}

#[test]
fn a_quit_at_a_parked_wait_unwinds_the_turn() {
    let mut vm = bootstrap(true, true, 0);
    let id = TurnId(7);
    let parked = vm.run_turn(id, r#"(setq t-q (condition-case nil
                                               (unwind-protect (sleep-for 30) (setq t-unwound t))
                                             (quit 'quit)))"#).unwrap();
    assert!(matches!(parked, Step::Waiting(_)), "{parked:?}");
    assert_eq!(vm.resume_turn(id, Woke::Quit).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(list t-q t-unwound quit-flag)"), "(quit t nil)");
}

#[test]
fn an_error_after_a_resume_ends_the_turn_with_it() {
    let mut vm = bootstrap(false, false, 0);
    let id = TurnId(3);
    let parked = vm.run_turn(id, r#"(let ((s1-special 'e)) (sleep-for 0.01) (error "After the wait"))"#).unwrap();
    let mut step = parked;
    let error = loop {
        match vm.resume_turn(id, host_wait(&step)) {
            Ok(next) => step = next,
            Err(error) => break error,
        }
    };
    assert!(error.to_string().contains("After the wait"), "{error}");
    assert!(vm.resume_turn(id, Woke::Claimed(romacs_core::BufferId(1))).is_err(), "no claims yet");
    assert_eq!(text(&mut vm, "s1-special"), "outer");
    assert!(matches!(vm.run_turn(id, "(sleep-for 0.01)").unwrap(), Step::Waiting(_)), "its id is free again");
}

/// A wait under a nested engine (here a macro's expansion) blocks in place.
#[test]
fn a_wait_in_a_nested_engine_is_made_in_place() {
    let mut vm = bootstrap(false, false, 0);
    text(&mut vm, "(defmacro t-slow-macro () (sleep-for 0.01) ''expanded)");
    let step = vm.run_turn(TurnId(4), "(setq t-n (list (macroexpand '(t-slow-macro)) 'waited))").unwrap();
    assert_eq!(step, Step::Done);
    assert_eq!(text(&mut vm, "t-n"), "((quote expanded) waited)");
}

/// `eval' runs its form as a call of the turn's engine, so a wait in
/// evaluated code parks the turn, its lexical environment and dynamic
/// bindings kept across.
#[test]
fn a_wait_under_eval_parks_the_turn() {
    let mut vm = bootstrap(true, false, 0);
    let id = TurnId(6);
    let step = vm.run_turn(id, "(setq t-v (let ((s1-special 'evaluated)) (eval '(progn (sleep-for 0.01) (list x s1-special)) '((x . 7)))))").unwrap();
    assert!(matches!(step, Step::Waiting(_)), "the wait under eval parked: {step:?}");
    assert_eq!(text(&mut vm, "s1-special"), "outer");
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "t-v"), "(7 evaluated)");
}

/// A turn parked under nested `eval's resumes with their levels as they
/// were: the depth a recursion reaches after the wait is the one it reaches
/// with no wait before it.
#[test]
fn a_resumed_eval_keeps_its_eval_levels() {
    let mut vm = bootstrap(true, false, 0);
    text(&mut vm, "(progn (defun t-deeper (n) (setq t-n n) (t-deeper (1+ n)))
                     (defun t-reach (wait) (when wait (sleep-for 0.01))
                       (let ((max-lisp-eval-depth 200)) (condition-case nil (t-deeper 0) (excessive-lisp-nesting t-n)))))");
    let unparked = text(&mut vm, "(eval '(eval '(t-reach nil) t) t)");
    let id = TurnId(7);
    let step = vm.run_turn(id, "(setq t-r (eval '(eval '(t-reach t) t) t))").unwrap();
    assert!(matches!(step, Step::Waiting(_)), "the wait under eval parked: {step:?}");
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "t-r"), unparked);
}

/// A command's wait parks the command loop's step with it: the step, the
/// command's turn and its hooks are continuations, so the turn resumes into
/// the command and closes after it, `post-command-hook` and all.
#[test]
fn a_command_wait_parks_the_command_loop_step() {
    let mut vm = bootstrap(true, false, 0);
    text(&mut vm, "(progn (defun t-wait () (interactive) (sleep-for 0.01) (setq t-ran 'ran))
                     (global-set-key [f12] 't-wait)
                     (add-hook 'post-command-hook (lambda () (setq t-post this-command)))
                     (setq t-ran nil t-post nil unread-command-events (list 'f12)))");
    let id = TurnId(5);
    let step = vm.run_turn(id, "(setq t-k (romacs--command-loop-step))").unwrap();
    assert!(matches!(step, Step::Waiting(_)), "the command's wait parked the step: {step:?}");
    assert_eq!(text(&mut vm, "(list t-ran t-post)"), "(nil nil)");
    finish(&mut vm, id, step);
    assert_eq!(text(&mut vm, "(list t-ran t-post t-k)"), "(ran t-wait [f12])");
}

/// A host keyboard the test types on between turns.
#[derive(Clone, Default)]
struct Keys(std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<romacs_vm::CommandEvent>>>);

impl Keys {
    fn press(&self, key: romacs_vm::CommandEvent) {
        self.0.lock().unwrap().push_back(key);
    }
}

impl romacs_vm::HostInput for Keys {
    fn input_pending(&mut self) -> bool { !self.0.lock().unwrap().is_empty() }

    fn redisplay(&mut self, _: romacs_vm::HostFrame<'_>) -> Result<Vec<romacs_vm::WindowEnd>, String> { Ok(Vec::new()) }

    fn next_event(&mut self, _: Option<std::time::Duration>) -> Result<romacs_vm::HostEvent, String> {
        Ok(self.0.lock().unwrap().pop_front().map_or(romacs_vm::HostEvent::Timeout, romacs_vm::HostEvent::Key))
    }
}

/// A host command turn (`Vm::run_command_turn`) parks at its wait with its
/// buffer published busy; a command in another buffer runs meanwhile; C-g
/// in the waiting buffer runs no command and asks the host to quit that
/// turn, which then ends in a quit, its buffer no longer busy.
#[test]
fn a_waiting_command_s_buffer_is_busy_and_its_c_g_quits_it() {
    use romacs_vm::{CommandEvent, CommandStep};
    let mut vm = bootstrap(true, false, 0);
    let signal = std::sync::Arc::new(romacs_vm::QuitSignal::new());
    vm.share_quit_signal(signal.clone());
    vm.set_host_parking(true);

    let keys = Keys::default();
    vm.set_host_input(Some(Box::new(keys.clone())));
    text(&mut vm, "(progn (defun t-wait () (interactive) (sleep-for 30) (setq t-ran 'ran))
                     (defun t-other () (interactive) (setq t-other (buffer-name)))
                     (global-set-key [f12] 't-wait) (global-set-key [f11] 't-other)
                     (setq t-ran nil t-other nil)
                     ;; Reported, not the batch exit (cmd_error_internal).
                     (setq command-error-function #'ignore)
                     (switch-to-buffer (get-buffer-create \"t-A\")))");
    let a = TurnId(1);
    keys.press(CommandEvent::Named("f12".into()));
    assert!(matches!(vm.run_command_turn(a).unwrap(), CommandStep::Waiting(_)), "the command's wait parked it");
    assert_eq!(signal.busy_owners().len(), 1, "its buffer is busy");
    assert_eq!(text(&mut vm, "(condition-case nil (kill-buffer \"t-A\") (error 'refused))"), "nil",
        "a buffer a waiting turn is in is not killed");
    text(&mut vm, "(switch-to-buffer (get-buffer-create \"t-B\"))");
    keys.press(CommandEvent::Named("f11".into()));
    assert!(matches!(vm.run_command_turn(TurnId(2)).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "t-other"), "\"t-B\"");
    text(&mut vm, "(switch-to-buffer \"t-A\")");
    keys.press(CommandEvent::Character(romacs_vm::QUIT_CHAR));
    assert!(matches!(vm.run_command_turn(TurnId(3)).unwrap(), CommandStep::Ended(_)));
    assert_eq!(vm.take_turn_quits(), vec![a]);
    let CommandStep::Ended(outcome) = vm.resume_command_turn(a, Woke::Quit).unwrap() else { panic!("a quit ends it") };
    assert_eq!(outcome.signal.map(|signal| signal.condition).as_deref(), Some("quit"));
    assert_eq!(text(&mut vm, "t-ran"), "nil");
    assert!(signal.busy_owners().is_empty(), "its buffer is free again");
}

/// A host whose command turn waits in buffer A, holding A's claim.
fn waiting_in_a(wait: &str) -> (Vm, Keys, std::sync::Arc<romacs_vm::QuitSignal>) {
    let (mut vm, keys, signal) = host_in_a(wait);
    wait_in_a(&mut vm, &keys);
    (vm, keys, signal)
}

/// F12 in A as turn 1: its command's wait parks it.
fn wait_in_a(vm: &mut Vm, keys: &Keys) {
    use romacs_vm::{CommandEvent, CommandStep};
    keys.press(CommandEvent::Named("f12".into()));
    assert!(matches!(vm.run_command_turn(TurnId(1)).unwrap(), CommandStep::Waiting(Wait::Poll { .. })),
        "the command's wait parked it");
}

/// A host that parks command turns, in buffer A, F12 bound to a command
/// that runs WAIT then inserts "!".
fn host_in_a(wait: &str) -> (Vm, Keys, std::sync::Arc<romacs_vm::QuitSignal>) {
    let mut vm = bootstrap(true, false, 0);
    let signal = std::sync::Arc::new(romacs_vm::QuitSignal::new());
    vm.share_quit_signal(signal.clone());
    vm.set_host_parking(true);
    let keys = Keys::default();
    vm.set_host_input(Some(Box::new(keys.clone())));
    text(&mut vm, &format!("(progn (defun t-wait () (interactive) {wait} (insert \"!\"))
                     (defun t-other () (interactive) (setq t-other (buffer-name)))
                     (global-set-key [f12] 't-wait) (global-set-key [f11] 't-other)
                     (setq t-other nil command-error-function #'ignore)
                     (switch-to-buffer (get-buffer-create \"t-A\"))
                     (insert \"xyz\") (goto-char (point-min)))"));
    (vm, keys, signal)
}

/// Run the next key as turn ID: the claim it waits for, if it parked on one.
fn key_turn(vm: &mut Vm, keys: &Keys, id: u64, key: romacs_vm::CommandEvent) -> Option<romacs_core::BufferId> {
    keys.press(key);
    match vm.run_command_turn(TurnId(id)).unwrap() {
        romacs_vm::CommandStep::Waiting(Wait::Buffer(buffer)) => Some(buffer),
        romacs_vm::CommandStep::Waiting(wait) => panic!("turn {id} waits on {wait:?}"),
        romacs_vm::CommandStep::Ended(_) => None,
    }
}

/// Letters typed in a waiting command's buffer wait for its claim, queued
/// in the order typed, and land after the command, in that order; a
/// collection between a claim's park and its retry keeps the retried call.
/// A command there that moves point waits too, one that writes nothing of
/// the buffer runs at once.
#[test]
fn keys_in_a_waiting_command_s_buffer_wait_for_its_claim_in_order() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, signal) = waiting_in_a("(sleep-for 0.2)");
    let a = key_turn(&mut vm, &keys, 2, CommandEvent::Character(i64::from(b'a'))).expect("the letter waits for A");
    assert_eq!(key_turn(&mut vm, &keys, 3, CommandEvent::Character(i64::from(b'b'))), Some(a));
    assert_eq!(key_turn(&mut vm, &keys, 4, CommandEvent::Character(6)), Some(a), "C-f moves A's point: it waits");
    assert_eq!(key_turn(&mut vm, &keys, 5, CommandEvent::Named("f11".into())), None, "a command writing nothing runs");
    assert_eq!(text(&mut vm, "(list t-other (buffer-string) (point))"), "(\"t-A\" \"xyz\" 1)", "nothing landed yet");
    assert_eq!(signal.busy_owners().len(), 1, "A is busy while its turns wait");
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    for next in [2, 3, 4] {
        assert_eq!(vm.take_handed_turns(), vec![(TurnId(next), a)], "the claim goes to the next key in order");
        text(&mut vm, "(garbage-collect)");
        assert!(matches!(vm.resume_command_turn(TurnId(next), Woke::Claimed(a)).unwrap(), CommandStep::Ended(_)));
    }
    assert!(vm.take_handed_turns().is_empty());
    assert_eq!(text(&mut vm, "(list (buffer-string) (point))"), "(\"!abxyz\" 5)");
    assert!(signal.busy_owners().is_empty(), "A is free again");
    assert_eq!(text(&mut vm, "(romacs-turn-claim-throughs)"), "nil", "every write waited");
}

/// KEYS as the characters a host reads.
fn typed(keys: &str) -> Vec<romacs_vm::CommandEvent> {
    keys.bytes().map(|b| romacs_vm::CommandEvent::Character(i64::from(b))).collect()
}

/// Run the queued EVENTS as turn ID: whether it ended (else it parked).
fn events_turn(vm: &mut Vm, keys: &Keys, id: u64, events: Vec<romacs_vm::CommandEvent>) -> bool {
    for event in events { keys.press(event); }
    matches!(vm.run_command_turn(TurnId(id)).unwrap(), romacs_vm::CommandStep::Ended(_))
}

/// In A (left as `waiting_in_a' leaves it, its wait over): M-! RET of a
/// child's wait parks after its read exited, the caller's window selected
/// again and the minibuffer no longer its claim.
fn shell_command_parked_in_a() -> (Vm, Keys, String) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = waiting_in_a("(sleep-for 0.01)");
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    let window = text(&mut vm, "(selected-window)");
    let mut m_bang = vec![CommandEvent::Character((1 << 27) | i64::from(b'!'))];
    m_bang.extend(typed("sleep 2\r"));
    assert!(!events_turn(&mut vm, &keys, 10, m_bang), "the shell command parks at its child's wait");
    (vm, keys, window)
}

/// M-! parks after its prompt as the user left the frame: the caller's
/// window selected, no minibuffer active, and the minibuffer buffer its read
/// used not held (a write there goes through uncounted).
#[test]
fn a_shell_command_parks_after_its_read_with_the_caller_s_window_selected() {
    let (mut vm, _keys, window) = shell_command_parked_in_a();
    assert_eq!(text(&mut vm, "(list (selected-window) (minibuffer-depth) (buffer-name))"), format!("({window} 0 \"t-A\")"));
    text(&mut vm, "(with-current-buffer \" *Minibuf-1*\" (insert \"q\"))");
    assert_eq!(text(&mut vm, "(romacs-turn-claim-throughs)"), "nil", "the minibuffer is free again");
}

/// Prompts beside a parked shell command run to their end: M-: and C-x b
/// read in the minibuffer its read left, and the frame keeps the window
/// selected that the user sees.
#[test]
fn prompts_beside_a_parked_shell_command_run_and_leave_the_window_selected() {
    use romacs_vm::CommandEvent;
    let (mut vm, keys, window) = shell_command_parked_in_a();
    let mut m_colon = vec![CommandEvent::Character((1 << 27) | i64::from(b':'))];
    m_colon.extend(typed("(setq t-other 'evaluated)\r"));
    assert!(events_turn(&mut vm, &keys, 11, m_colon), "M-: ends");
    let mut c_x_b = vec![CommandEvent::Character(24)];
    c_x_b.extend(typed("bt-B\r"));
    assert!(events_turn(&mut vm, &keys, 12, c_x_b), "C-x b ends");
    assert_eq!(text(&mut vm, "(list t-other (buffer-name) (minibuffer-depth) (selected-window))"),
        format!("(evaluated \"t-B\" 0 {window})"));
    assert_eq!(text(&mut vm, "(assq 'minibuffer (romacs-turn-blocks))"), "nil", "nothing waited in a minibuffer");
}

/// A wait inside an active minibuffer does not park its turn: it blocks in
/// place, counted at `minibuffer', and the prompt still reads its answer.
#[test]
fn a_wait_inside_an_active_minibuffer_blocks_in_place() {
    use romacs_vm::CommandEvent;
    let (mut vm, keys, _) = waiting_in_a("(sleep-for 0.01)");
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), romacs_vm::CommandStep::Ended(_)));
    let window = text(&mut vm, "(selected-window)");
    text(&mut vm, "(add-hook 'minibuffer-setup-hook (lambda () (sleep-for 0.05)))");
    let mut m_colon = vec![CommandEvent::Character((1 << 27) | i64::from(b':'))];
    m_colon.extend(typed("(setq t-other 'read)\r"));
    assert!(events_turn(&mut vm, &keys, 2, m_colon), "the prompt's turn ends without parking");
    assert_eq!(text(&mut vm, "(list t-other (selected-window) (assq 'minibuffer (romacs-turn-blocks)))"),
        format!("(read {window} (minibuffer . 1))"));
}

/// A wait under `save-window-excursion' does not park its turn (Sol's
/// R2-02 probe): it blocks in place, counted at `window-excursion', so its
/// restore never undoes the windows a later command makes.
#[test]
fn a_wait_under_save_window_excursion_blocks_in_place() {
    excursion_blocks_in_place("(save-window-excursion (split-window) (sleep-for 0.05))");
}

/// The same for bundled Lisp that waits under one: `format-encode-run-method'
/// running a shell filter (Sol's format probe).
#[test]
fn a_formatter_s_shell_filter_under_its_excursion_blocks_in_place() {
    excursion_blocks_in_place("(let ((b (current-buffer))) (with-temp-buffer (insert \"q\") (format-encode-run-method \"sleep 0.05; cat\" (point-min) (point-max) b)))");
}

fn excursion_blocks_in_place(wait: &str) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = host_in_a(wait);
    text(&mut vm, "(setq t-b-window (split-window))");
    keys.press(CommandEvent::Named("f12".into()));
    let step = vm.run_command_turn(TurnId(1)).unwrap();
    // The user's next command splits B and goes to the new window.
    text(&mut vm, "(progn (setq t-c-window (split-window t-b-window)) (select-window t-c-window))");
    let parked = matches!(step, CommandStep::Waiting(_));
    assert!(matches!(polled_until(&mut vm, 1, step, |_| false), CommandStep::Ended(_)), "the command ends");
    assert_eq!(text(&mut vm, "(list (window-live-p t-c-window) (eq (selected-window) t-c-window) (numberp (cdr (assq 'window-excursion (romacs-turn-blocks)))))"),
        "(t t t)", "parked: {parked}");
}

/// A turn takes its own fallback blocks once (`(romacs-turn-blocks t)`),
/// which a usage log charges to the command ending; every turn's stay.
#[test]
fn a_turn_takes_its_own_blocks_once() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = host_in_a("(save-window-excursion (sleep-for 0.01)) (setq t-taken (list (romacs-turn-blocks t) (romacs-turn-blocks t)))");
    keys.press(CommandEvent::Named("f12".into()));
    assert!(matches!(vm.run_command_turn(TurnId(1)).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(list t-taken (assq 'window-excursion (romacs-turn-blocks)))"),
        "((((window-excursion . 1)) nil) (window-excursion . 1))");
}

/// The selection another turn makes while one is parked is the user's: the
/// parked turn resumes under it and parks again at its next wait.
#[test]
fn a_turn_resumed_under_another_turn_s_selection_parks_again() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = waiting_in_a("(sleep-for 0.05) (sleep-for 0.05)");
    text(&mut vm, "(progn (split-window) (global-set-key [f10] 'other-window))");
    assert!(events_turn(&mut vm, &keys, 2, vec![CommandEvent::Named("f10".into())]), "C-x o's turn ends");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Waiting(Wait::Poll { .. })),
        "the second sleep parks");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(assq 'minibuffer (romacs-turn-blocks))"), "nil");
}

/// A work buffer a parked turn handed back to the pool is the next user's:
/// another turn's `with-work-buffer' runs at once.
#[test]
fn a_work_buffer_a_parked_turn_released_is_free() {
    use romacs_vm::CommandEvent;
    let (mut vm, keys, _) = waiting_in_a("(require 'subr-x) (with-work-buffer (insert \"x\")) (sleep-for 0.3)");
    text(&mut vm, "(global-set-key [f9] (lambda () (interactive) (with-work-buffer (insert \"y\")) (setq t-other 'worked)))");
    assert!(events_turn(&mut vm, &keys, 2, vec![CommandEvent::Named("f9".into())]), "the second user does not wait");
    assert_eq!(text(&mut vm, "t-other"), "worked");
}

/// A shell child printing a line once a turn waits for it, then staying
/// alive, writing into BUFFER by FILTER (none: the default insertion), as
/// `t-proc'.
fn echo_process(vm: &mut Vm, buffer: &str, filter: &str) {
    text(vm, &format!("(progn (setq t-proc (start-process \"s\" (get-buffer-create {buffer:?}) \"sh\" \"-c\" \"sleep 0.3; echo x; exec sleep 30\")) {filter})"));
}

/// A Lisp filter inserting at the end of its process's buffer.
const LISP_FILTER: &str = "(set-process-filter t-proc (lambda (p s) (with-current-buffer (process-buffer p) (goto-char (point-max)) (insert s))))";

/// Run turn ID on from STEP, its polls answered as the host would, until
/// DONE holds after a step or the turn no longer waits on a poll.
fn polled_until(vm: &mut Vm, id: u64, mut step: romacs_vm::CommandStep, mut done: impl FnMut(&mut Vm) -> bool) -> romacs_vm::CommandStep {
    for _ in 0..100 {
        let romacs_vm::CommandStep::Waiting(Wait::Poll { fds, .. }) = &step else { return step };
        if done(vm) { return step; }
        std::thread::sleep(std::time::Duration::from_millis(20));
        let polled = romacs_vm::poll_now(fds).unwrap();
        step = vm.resume_command_turn(TurnId(id), Woke::Polled(polled)).unwrap();
    }
    step
}

/// A turn that took a process's output into its buffer, by FILTER, then
/// parked: the filter's write claimed nothing for it (D3), so a key typed
/// in that buffer runs.
fn output_received_then_parked(filter: &str) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = waiting_in_a("(sleep-for 0.01)");
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    echo_process(&mut vm, "t-C", filter);
    text(&mut vm, "(global-set-key [f8] (lambda () (interactive) (while (not (accept-process-output t-proc 0.1))) (sleep-for 30)))");
    keys.press(CommandEvent::Named("f8".into()));
    let step = vm.run_command_turn(TurnId(10)).unwrap();
    let step = polled_until(&mut vm, 10, step, |vm| text(vm, "(with-current-buffer \"t-C\" (buffer-size))") != "0");
    assert!(matches!(step, CommandStep::Waiting(Wait::Poll { .. })), "the turn parked after its output: {step:?}");
    assert_eq!(text(&mut vm, "(with-current-buffer \"t-C\" (buffer-string))"), "\"x\\n\"");
    text(&mut vm, "(switch-to-buffer \"t-C\")");
    assert!(events_turn(&mut vm, &keys, 11, typed("z")), "the key in t-C does not wait");
    assert!(text(&mut vm, "(buffer-string)").contains('z'), "the key landed");
    assert_eq!(text(&mut vm, "(romacs-turn-waits)"), "((10 . poll))", "only the parked turn waits, on its poll");
    text(&mut vm, "(delete-process t-proc)");
}

#[test]
fn a_buffer_a_turn_s_process_output_went_into_stays_free() {
    output_received_then_parked("");
}

#[test]
fn a_buffer_a_turn_s_lisp_filter_wrote_stays_free() {
    output_received_then_parked(LISP_FILTER);
}

/// A turn whose process ended, its sentinel writing the process buffer,
/// then parked: the sentinel's write claimed nothing for it (D3), so a key
/// typed in that buffer runs.
#[test]
fn a_buffer_a_turn_s_sentinel_wrote_stays_free() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = waiting_in_a("(sleep-for 0.01)");
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    text(&mut vm, "(progn (setq t-proc (start-process \"s\" (get-buffer-create \"t-C\") \"sh\" \"-c\" \"sleep 0.3; exit 0\"))
                         (set-process-filter t-proc #'ignore)
                         (global-set-key [f8] (lambda () (interactive)
                                                (while (process-live-p t-proc) (accept-process-output t-proc 0.05))
                                                (accept-process-output nil 0.05) (sleep-for 30))))");
    keys.press(CommandEvent::Named("f8".into()));
    let step = vm.run_command_turn(TurnId(10)).unwrap();
    let step = polled_until(&mut vm, 10, step, |vm| text(vm, "(with-current-buffer \"t-C\" (buffer-size))") != "0");
    assert!(matches!(step, CommandStep::Waiting(Wait::Poll { .. })), "the turn parked after its sentinel: {step:?}");
    assert!(text(&mut vm, "(with-current-buffer \"t-C\" (buffer-string))").contains("finished"), "the sentinel wrote t-C");
    text(&mut vm, "(switch-to-buffer \"t-C\")");
    assert!(events_turn(&mut vm, &keys, 11, typed("z")), "the key in t-C does not wait");
    assert!(text(&mut vm, "(buffer-string)").contains('z'), "the key landed");
    assert_eq!(text(&mut vm, "(romacs-turn-waits)"), "((10 . poll))", "only the parked turn waits, on its poll");
}

/// A filter running in one turn writes a buffer a parked turn holds: the
/// write goes through, counted (D3), and the turn runs on to its end.
fn filter_writes_a_held_buffer(filter: &str) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _signal) = waiting_in_a("(sleep-for 30)");
    echo_process(&mut vm, "t-A", filter);
    text(&mut vm, "(global-set-key [f8] (lambda () (interactive) (while (not (accept-process-output t-proc 0.1))) (setq t-other 'read)))");
    keys.press(CommandEvent::Named("f8".into()));
    let step = vm.run_command_turn(TurnId(2)).unwrap();
    let step = polled_until(&mut vm, 2, step, |_| false);
    let state = text(&mut vm, "(list t-other (with-current-buffer \"t-A\" (buffer-string)) (romacs-turn-claim-throughs) (romacs-turn-waits) (process-status t-proc) (romacs-turn-blocks))");
    assert!(matches!(step, CommandStep::Ended(_)), "the reading turn does not wait on A: {step:?} {state}");
    assert_eq!(text(&mut vm, "(list t-other (with-current-buffer \"t-A\" (buffer-string)))"), "(read \"xyzx\\n\")");
    let throughs = text(&mut vm, "(romacs-turn-claim-throughs)");
    assert!(throughs.contains("(text . 1)"), "the filter's write counted: {throughs}");
    text(&mut vm, "(delete-process t-proc)");
}

#[test]
fn process_output_into_a_held_buffer_goes_through_counted() {
    filter_writes_a_held_buffer("");
}

#[test]
fn a_lisp_filter_writing_a_held_buffer_goes_through_counted() {
    filter_writes_a_held_buffer(LISP_FILTER);
}

/// A command that parks, runs on and parks again keeps its buffer busy, and
/// the mark's age, from its first park until it ends.
#[test]
fn a_command_parked_again_stays_marked_from_its_first_park() {
    use romacs_vm::CommandStep;
    let (mut vm, _keys, signal) = waiting_in_a("(dotimes (_ 3) (sleep-for 0.05))");
    let first = romacs_display_protocol::frame_time::EventTime::from_observed_instant(Instant::now());
    let mut parks = 1;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(60));
        let now = romacs_display_protocol::frame_time::EventTime::from_observed_instant(Instant::now());
        let age = signal.busy_mark_for_at(now).expect("marked while parked");
        assert!(age >= now.saturating_since(first), "parked {parks} times: aged from the first park, {age:?}");
        assert_eq!(signal.busy_owners().len(), 1);
        match vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap() {
            CommandStep::Waiting(_) => parks += 1,
            CommandStep::Ended(_) => break,
        }
    }
    assert!(parks >= 3, "it parked again: {parks}");
    assert!(signal.busy_owners().is_empty() && signal.busy_mark_for_at(romacs_display_protocol::frame_time::EventTime::from_observed_instant(Instant::now())).is_none(), "ended: unmarked");
}

/// Run KEY as turn ID: what it waits on, or its end's signal (None, none).
fn key_step(vm: &mut Vm, keys: &Keys, id: u64, key: &str) -> Result<Wait, Option<String>> {
    keys.press(romacs_vm::CommandEvent::Named(key.into()));
    step_of(vm.run_command_turn(TurnId(id)).unwrap())
}

fn step_of(step: romacs_vm::CommandStep) -> Result<Wait, Option<String>> {
    match step {
        romacs_vm::CommandStep::Waiting(wait) => Ok(wait),
        romacs_vm::CommandStep::Ended(outcome) => Err(outcome.signal.map(|signal| signal.condition)),
    }
}

/// Turn ID resumed past its poll's deadline: what it waits on next, or its
/// end's signal.
fn polled(vm: &mut Vm, id: u64) -> Result<Wait, Option<String>> {
    std::thread::sleep(std::time::Duration::from_millis(120));
    step_of(vm.resume_command_turn(TurnId(id), Woke::Polled(Vec::new())).unwrap())
}

/// Turn ID woken with the buffer it was handed.
fn handed(vm: &mut Vm, id: u64) -> Result<Wait, Option<String>> {
    let [(turn, buffer)] = vm.take_handed_turns()[..] else { panic!("one turn handed a buffer") };
    assert_eq!(turn, TurnId(id), "the handed turn");
    step_of(vm.resume_command_turn(turn, Woke::Claimed(buffer)).unwrap())
}

/// Keys F1..F3 bound to commands, each writing its first buffer, waiting
/// 0.1 s if it naps, then writing its second, and noting its end in
/// `t-ends'.
fn crossing_writers(vm: &mut Vm, writers: &[(&str, &str, &str, bool)]) {
    text(vm, "(progn (setq t-ends nil) (dolist (b '(\"t-P\" \"t-Q\" \"t-R\")) (get-buffer-create b)))");
    for (key, first, second, naps) in writers {
        let nap = if *naps { "(sleep-for 0.1)" } else { "" };
        text(vm, &format!("(global-set-key [{key}] (lambda () (interactive)
                             (with-current-buffer {first:?} (insert {key:?}))
                             {nap}
                             (with-current-buffer {second:?} (insert {key:?}))
                             (push '{key} t-ends)))"));
    }
}

/// Two commands each writing the buffer the other holds (Sol's probe): the
/// younger signals `buffer-lock-cycle', its claims go as it unwinds, and
/// the older finishes.
#[test]
fn turns_waiting_on_each_other_s_buffers_end_the_younger_with_a_cycle() {
    let (mut vm, keys, _signal) = host_in_a("(sleep-for 0)");
    crossing_writers(&mut vm, &[("f1", "t-P", "t-Q", true), ("f2", "t-Q", "t-P", false)]);
    assert!(matches!(key_step(&mut vm, &keys, 1, "f1"), Ok(Wait::Poll { .. })), "the older holds P and sleeps");
    let p = match key_step(&mut vm, &keys, 2, "f2") { Ok(Wait::Buffer(p)) => p, other => panic!("{other:?}") };
    let q = match polled(&mut vm, 1) { Ok(Wait::Buffer(q)) => q, other => panic!("the older waits for Q: {other:?}") };
    assert_ne!(p, q);
    assert_eq!(handed(&mut vm, 2), Err(Some("buffer-lock-cycle".into())), "the younger is woken to signal");
    assert_eq!(handed(&mut vm, 1), Err(None), "the older gets Q and finishes");
    assert!(vm.take_handed_turns().is_empty());
    assert_eq!(text(&mut vm, "(list t-ends (with-current-buffer \"t-P\" (buffer-string)) (with-current-buffer \"t-Q\" (buffer-string)))"),
        "((f1) \"f1\" \"f2f1\")");
}

/// Three commands in a ring, the youngest closing it: it signals in place,
/// and the others finish in turn.
#[test]
fn the_youngest_closing_a_three_turn_cycle_signals_in_place() {
    let (mut vm, keys, _signal) = host_in_a("(sleep-for 0)");
    crossing_writers(&mut vm, &[("f1", "t-P", "t-Q", true), ("f2", "t-Q", "t-R", true), ("f3", "t-R", "t-P", true)]);
    for (id, key) in [(1, "f1"), (2, "f2"), (3, "f3")] {
        assert!(matches!(key_step(&mut vm, &keys, id, key), Ok(Wait::Poll { .. })), "{key} holds its first buffer");
    }
    assert!(matches!(polled(&mut vm, 1), Ok(Wait::Buffer(_))), "1 waits for Q, held by 2");
    assert!(matches!(polled(&mut vm, 2), Ok(Wait::Buffer(_))), "2 waits for R, held by 3");
    assert_eq!(polled(&mut vm, 3), Err(Some("buffer-lock-cycle".into())), "3 would wait for P: it closes the ring");
    assert_eq!(handed(&mut vm, 2), Err(None));
    assert_eq!(handed(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "t-ends"), "(f1 f2)");
}

/// A host in A with a second window, on B: `t-a-window' and `t-b-window'.
fn two_windows(wait: &str) -> (Vm, Keys) {
    let (mut vm, keys, _signal) = host_in_a(wait);
    text(&mut vm, "(progn (setq t-a-window (selected-window) t-b-window (split-window))
                         (set-window-buffer t-b-window (get-buffer-create \"t-B\")))");
    wait_in_a(&mut vm, &keys);
    // The user goes to B while A's command waits.
    text(&mut vm, "(select-window t-b-window)");
    (vm, keys)
}

/// A command resumed after the user went to another window runs in its
/// own (Sol's probe): its `delete-window' deletes A's pane, not B's.
#[test]
fn a_resumed_command_runs_in_its_own_window() {
    let (mut vm, _keys) = two_windows("(sleep-for 0.05) (setq t-sel (list (buffer-name) (eq (selected-window) t-a-window))) (delete-window (selected-window))");
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "(list t-sel (window-live-p t-a-window) (window-live-p t-b-window) (eq (selected-window) t-b-window))"),
        "((\"t-A\" t) nil t t)");
}

/// A resumed command that ends without selecting another window leaves the
/// user's window selected, and `buffer-list' as it was.
#[test]
fn the_user_s_window_stays_selected_after_a_resumed_command() {
    let (mut vm, _keys) = two_windows("(sleep-for 0.05)");
    let buffers = text(&mut vm, "(mapcar #'buffer-name (buffer-list))");
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "(list (eq (selected-window) t-b-window) (with-current-buffer \"t-A\" (buffer-string)))"), "(t \"!xyz\")");
    assert_eq!(text(&mut vm, "(mapcar #'buffer-name (buffer-list))"), buffers);
}

/// A resumed command that selects a window itself (`pop-to-buffer') leaves
/// it selected: its result wins, as GNU's command's does.
#[test]
fn a_resumed_command_s_own_selection_stands() {
    let (mut vm, _keys) = two_windows("(sleep-for 0.05) (pop-to-buffer \"t-C\")");
    // Meanwhile the user shows C in a third window, which `pop-to-buffer' reuses.
    text(&mut vm, "(progn (setq t-c-window (split-window t-b-window)) (set-window-buffer t-c-window (get-buffer-create \"t-C\")))");
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "(list (eq (selected-window) t-c-window) (buffer-name (window-buffer (selected-window))))"),
        "(t \"t-C\")", "the window it selected, not the user's");
}

/// A command whose window was deleted while it waited, none other showing
/// its buffer (Sol's R2-01 probe), signals before it runs on: its
/// `delete-window' never reaches the user's pane, and it unwinds.
#[test]
fn a_resumed_command_whose_window_went_signals_and_spares_the_user_s() {
    window_went_signals("(sleep-for 0.05)");
}

/// The same for each kind of wait: process output, a child, and a wait
/// under `inhibit-quit'.
#[test]
fn a_command_whose_window_went_signals_from_any_wait() {
    window_went_signals("(accept-process-output (start-process \"t-p\" nil \"sh\" \"-c\" \"sleep 0.3\") 0.05)");
    window_went_signals("(call-process \"sh\" nil nil nil \"-c\" \"sleep 0.05\")");
    window_went_signals("(let ((inhibit-quit t)) (sleep-for 0.05))");
}

fn window_went_signals(wait: &str) {
    let (mut vm, _keys) = two_windows(&format!("(unwind-protect (progn {wait} (delete-window (selected-window))) (setq t-unwound t))"));
    text(&mut vm, "(progn (setq t-c-window (split-window t-b-window)) (delete-window t-a-window))");
    let step = vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(120));
    assert_eq!(step_of(polled_until(&mut vm, 1, step, |_| false)), Err(Some("error".into())), "{wait}");
    assert_eq!(text(&mut vm, "(list (window-live-p t-b-window) (window-live-p t-c-window) (eq (selected-window) t-b-window) t-unwound (with-current-buffer \"t-A\" (buffer-string)))"),
        "(t t t t \"xyz\")");
}

/// A command whose window went runs in another showing its buffer.
#[test]
fn a_resumed_command_whose_window_went_runs_where_its_buffer_shows() {
    let (mut vm, _keys) = two_windows("(sleep-for 0.05) (setq t-sel (eq (selected-window) t-c-window))");
    text(&mut vm, "(progn (setq t-c-window (split-window t-b-window)) (set-window-buffer t-c-window \"t-A\") (delete-window t-a-window))");
    assert_eq!(polled(&mut vm, 1), Err(None));
    assert_eq!(text(&mut vm, "(list t-sel (eq (selected-window) t-b-window))"), "(t t)");
}

/// The user's own window never stands in for a command's deleted one, even
/// showing the command's buffer.
#[test]
fn the_user_s_window_never_stands_in_for_a_command_s() {
    let (mut vm, _keys) = two_windows("(sleep-for 0.05) (delete-window (selected-window))");
    text(&mut vm, "(progn (setq t-c-window (split-window t-b-window)) (set-window-buffer t-b-window \"t-A\") (delete-window t-a-window))");
    assert_eq!(polled(&mut vm, 1), Err(Some("error".into())));
    assert_eq!(text(&mut vm, "(list (window-live-p t-b-window) (window-live-p t-c-window) (eq (selected-window) t-b-window))"), "(t t t)");
}

/// A command whose frame was deleted while it waited (Sol's frame probe)
/// signals: its `delete-other-windows' never reaches the user's frame.
#[test]
fn a_resumed_command_whose_frame_went_signals() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _signal) = host_in_a("(sleep-for 0.05) (delete-other-windows)");
    text(&mut vm, "(progn (setq t-b-window (selected-window)) (set-window-buffer t-b-window (get-buffer-create \"t-B\"))
                         (setq t-c-window (split-window t-b-window))
                         (setq t-frame (romacs--create-frame `((parent-frame . ,(selected-frame)) (width . 30) (height . 8)))) (select-frame t-frame) (switch-to-buffer \"t-A\"))");
    keys.press(CommandEvent::Named("f12".into()));
    assert!(matches!(vm.run_command_turn(TurnId(1)).unwrap(), CommandStep::Waiting(Wait::Poll { .. })));
    text(&mut vm, "(progn (select-window t-b-window) (delete-frame t-frame))");
    assert_eq!(polled(&mut vm, 1), Err(Some("error".into())));
    assert_eq!(text(&mut vm, "(list (window-live-p t-b-window) (window-live-p t-c-window) (eq (selected-window) t-b-window))"), "(t t t)");
}

/// A write queued on a buffer whose `kill-buffer' waits in its query
/// function (Sol's R2-03 probe): the kill, its hooks done, sees the writer
/// waiting there and declines, and the write lands in that buffer, never
/// the one current after it.
#[test]
fn a_kill_whose_query_waited_spares_a_buffer_a_writer_waits_in() {
    let (mut vm, keys, _) = host_in_a("(add-hook 'kill-buffer-query-functions (lambda () (sleep-for 0.05) t) nil t)
                                       (setq t-killed (kill-buffer (current-buffer)))");
    text(&mut vm, "(progn (setq t-b-window (split-window)) (set-window-buffer t-b-window (get-buffer-create \"t-B\"))
                         (setq t-killed 'unset)
                         (global-set-key [f10] (lambda () (interactive) (with-current-buffer \"t-A\" (insert \"W\")))))");
    wait_in_a(&mut vm, &keys);
    text(&mut vm, "(select-window t-b-window)");
    assert!(matches!(key_step(&mut vm, &keys, 2, "f10"), Ok(Wait::Buffer(_))), "the write waits for the kill's turn");
    assert_eq!(polled(&mut vm, 1), Err(None), "the kill ends");
    assert_eq!(handed(&mut vm, 2), Err(None), "the write ends");
    assert_eq!(text(&mut vm, "(list t-killed (buffer-live-p (get-buffer \"t-A\")) (with-current-buffer \"t-A\" (buffer-string)) (with-current-buffer \"t-B\" (buffer-string)))"),
        "(nil t \"!Wxyz\" \"\")");
}

/// The same when the kill waits later, in its indirect buffer's query
/// function: a writer queued on the base meanwhile keeps it alive, and its
/// write lands there or nowhere, never in the buffer current after.
#[test]
fn a_kill_waiting_in_an_indirect_query_spares_a_base_a_writer_waits_in() {
    let (mut vm, keys, _) = host_in_a("(setq t-killed (kill-buffer (current-buffer)))");
    text(&mut vm, "(progn (with-current-buffer (make-indirect-buffer \"t-A\" \"t-I\")
                           (add-hook 'kill-buffer-query-functions (lambda () (sleep-for 0.05) t) nil t))
                         (setq t-b-window (split-window)) (set-window-buffer t-b-window (get-buffer-create \"t-B\"))
                         (setq t-killed 'unset)
                         (global-set-key [f10] (lambda () (interactive) (with-current-buffer \"t-A\" (insert \"W\")))))");
    wait_in_a(&mut vm, &keys);
    text(&mut vm, "(select-window t-b-window)");
    let queued = key_step(&mut vm, &keys, 2, "f10");
    assert!(matches!(queued, Ok(Wait::Buffer(_))), "the write waits for the kill's turn: {queued:?}");
    assert_eq!(polled(&mut vm, 1), Err(None), "the kill ends");
    assert_eq!(handed(&mut vm, 2), Err(None), "the write ends");
    assert_eq!(text(&mut vm, "(list t-killed (buffer-live-p (get-buffer \"t-A\")) (and (string-search \"W\" (with-current-buffer \"t-A\" (buffer-string))) t) (with-current-buffer \"t-B\" (buffer-string)))"),
        "(nil t t \"\")");
}

/// C-g in the buffer quits the command holding it, not the keys queued
/// behind it, which then run (GNU's `cmd_error' keeps type-ahead); a
/// queued key quit leaves the queue.
#[test]
fn a_quit_ends_the_holder_and_a_quit_queued_key_leaves_the_queue() {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _signal) = waiting_in_a("(sleep-for 30)");
    let a = key_turn(&mut vm, &keys, 2, CommandEvent::Character(i64::from(b'a'))).unwrap();
    assert_eq!(key_turn(&mut vm, &keys, 3, CommandEvent::Character(i64::from(b'b'))), Some(a));
    let CommandStep::Ended(outcome) = vm.resume_command_turn(TurnId(2), Woke::Quit).unwrap() else { panic!("a quit ends it") };
    assert_eq!(outcome.signal.map(|signal| signal.condition).as_deref(), Some("quit"));
    assert_eq!(key_turn(&mut vm, &keys, 4, CommandEvent::Character(romacs_vm::QUIT_CHAR)), None);
    assert_eq!(vm.take_turn_quits(), vec![TurnId(1)], "C-g goes to the command holding A");
    let CommandStep::Ended(outcome) = vm.resume_command_turn(TurnId(1), Woke::Quit).unwrap() else { panic!("a quit ends it") };
    assert_eq!(outcome.signal.map(|signal| signal.condition).as_deref(), Some("quit"));
    assert_eq!(vm.take_handed_turns(), vec![(TurnId(3), a)], "the quit key left the queue");
    assert!(matches!(vm.resume_command_turn(TurnId(3), Woke::Claimed(a)).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(buffer-string)"), "\"bxyz\"");
}

/// A write into a held buffer from outside any host turn cannot wait: it
/// goes through, counted by its site.
#[test]
fn a_write_outside_the_turns_goes_through_and_is_counted() {
    let (mut vm, _keys, _signal) = waiting_in_a("(sleep-for 30)");
    text(&mut vm, "(with-current-buffer \"t-A\" (insert \"n\") (goto-char (point-max)))");
    assert_eq!(text(&mut vm, "(romacs-turn-claim-throughs)"), "((point . 1) (text . 1))");
    assert_eq!(text(&mut vm, "(with-current-buffer \"t-A\" (buffer-string))"), "\"nxyz\"");
}

/// Each ripe timer runs as a host turn of its own: one that writes a buffer
/// a waiting command holds waits for it, and the next ripe timer runs
/// meanwhile; none ripe, none runs.
#[test]
fn a_timer_turn_writing_a_held_buffer_waits_for_it() {
    use romacs_vm::CommandStep;
    let (mut vm, _keys, _signal) = waiting_in_a("(sleep-for 0.2)");
    text(&mut vm, "(progn (setq t-timer nil)
                     (run-at-time 0 nil (lambda () (with-current-buffer \"t-A\" (insert \"T\"))))
                     (run-at-time 0 nil (lambda () (setq t-timer 'ran))))");
    let Some(Step::Waiting(Wait::Buffer(a))) = vm.run_timer_turn(TurnId(10)).unwrap() else { panic!("the write waits for A") };
    assert_eq!(vm.run_timer_turn(TurnId(11)).unwrap(), Some(Step::Done), "the next timer runs meanwhile");
    assert_eq!(vm.run_timer_turn(TurnId(12)).unwrap(), None, "none is ripe");
    assert_eq!(text(&mut vm, "(list t-timer (with-current-buffer \"t-A\" (buffer-string)))"), "(ran \"xyz\")");
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    assert_eq!(vm.take_handed_turns(), vec![(TurnId(10), a)]);
    assert_eq!(vm.resume_turn(TurnId(10), Woke::Claimed(a)).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(with-current-buffer \"t-A\" (buffer-string))"), "\"!Txyz\"");
}

/// A redisplay's window change functions run as a host turn: a hook that
/// writes a buffer a waiting command holds waits for it, and runs once.
#[test]
fn a_window_change_hook_writing_a_held_buffer_waits_for_it() {
    use romacs_vm::CommandStep;
    let (mut vm, _keys, _signal) = waiting_in_a("(sleep-for 0.2)");
    assert!(vm.run_redisplay_turn(TurnId(9)).unwrap().is_none(), "nothing due waits");
    text(&mut vm, "(progn (add-hook 'window-configuration-change-hook
                            (lambda () (with-current-buffer \"t-A\" (insert \"W\"))))
                          (split-window))");
    let Some(Wait::Buffer(a)) = vm.run_redisplay_turn(TurnId(10)).unwrap() else { panic!("the hook's write waits for A") };
    assert!(vm.run_redisplay_turn(TurnId(11)).unwrap().is_none(), "the change is seen: the hook runs once");
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    assert_eq!(vm.take_handed_turns(), vec![(TurnId(10), a)]);
    assert_eq!(vm.resume_turn(TurnId(10), Woke::Claimed(a)).unwrap(), Step::Done);
    assert_eq!(text(&mut vm, "(with-current-buffer \"t-A\" (buffer-string))"), "\"!Wxyz\"");
}

/// notmuch-hello's shape: a command erases a buffer and redraws it around a
/// wait; a redraw of the same buffer typed during the wait waits
/// for the command's claim, so the buffer holds one copy.
#[test]
fn a_redraw_during_a_parked_wait_leaves_one_copy() {
    use romacs_vm::{CommandEvent, CommandStep};
    let mut vm = bootstrap(true, false, 0);
    vm.share_quit_signal(std::sync::Arc::new(romacs_vm::QuitSignal::new()));
    vm.set_host_parking(true);
    let keys = Keys::default();
    vm.set_host_input(Some(Box::new(keys.clone())));
    text(&mut vm, r#"(progn
      (setq t-events nil command-error-function #'ignore)
      (global-set-key [f8] (lambda () (interactive)
        (with-current-buffer (get-buffer-create "t-hello")
          (erase-buffer)
          (insert "Welcome. You have ")
          (insert (progn (sleep-for 0.2) "7 messages.\n"))
          (insert "searches\n"))
        (push 'waiter t-events)))
      (global-set-key [f10] (lambda () (interactive)
        (with-current-buffer (get-buffer-create "t-hello")
          (erase-buffer)
          (insert "Welcome. You have 7 messages.\nsearches\n"))
        (push 'redraw t-events))))"#);
    keys.press(CommandEvent::Named("f8".into()));
    let mut step = vm.run_command_turn(TurnId(1)).unwrap();
    assert!(matches!(step, CommandStep::Waiting(Wait::Poll { .. })), "the command's wait parked it");
    let hello = key_turn(&mut vm, &keys, 2, CommandEvent::Named("f10".into())).expect("the redraw waits for the buffer");
    while let CommandStep::Waiting(wait) = &step {
        let woke = host_wait(&Step::Waiting(wait.clone()));
        step = vm.resume_command_turn(TurnId(1), woke).unwrap();
    }
    assert!(matches!(step, CommandStep::Ended(_)));
    assert_eq!(vm.take_handed_turns(), vec![(TurnId(2), hello)]);
    assert!(matches!(vm.resume_command_turn(TurnId(2), Woke::Claimed(hello)).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, r#"(list t-events (with-current-buffer "t-hello" (buffer-string)))"#),
        r#"((redraw waiter) "Welcome. You have 7 messages.\nsearches\n")"#);
}

/// A host whose reads wait out their timeout when no key is queued, as a
/// real keyboard does.
#[derive(Clone, Default)]
struct Patient(std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<romacs_vm::CommandEvent>>>);

impl romacs_vm::HostInput for Patient {
    fn input_pending(&mut self) -> bool { !self.0.lock().unwrap().is_empty() }

    fn redisplay(&mut self, _: romacs_vm::HostFrame<'_>) -> Result<Vec<romacs_vm::WindowEnd>, String> { Ok(Vec::new()) }

    fn next_event(&mut self, timeout: Option<std::time::Duration>) -> Result<romacs_vm::HostEvent, String> {
        if let Some(key) = self.0.lock().unwrap().pop_front() { return Ok(romacs_vm::HostEvent::Key(key)); }
        std::thread::sleep(timeout.unwrap_or(std::time::Duration::from_millis(50)));
        Ok(romacs_vm::HostEvent::Timeout)
    }
}

/// A read inside a command turn cannot park: it blocks in place, counted by
/// site (a timed read, as `sit-for' makes), and a waiting turn whose wait ends under
/// it stays buried until the host resumes it, the time counted; a turn the
/// host resumes as its wait ends was buried for none of it.
#[test]
fn a_turn_ready_under_a_blocked_read_counts_its_burial() {
    use romacs_vm::{CommandEvent, CommandStep};
    let mut vm = bootstrap(true, false, 0);
    vm.share_quit_signal(std::sync::Arc::new(romacs_vm::QuitSignal::new()));
    vm.set_host_parking(true);
    let keys = Patient::default();
    vm.set_host_input(Some(Box::new(keys.clone())));
    text(&mut vm, "(progn (setq command-error-function #'ignore)
                     (global-set-key [f12] (lambda () (interactive) (sleep-for 0.1)))
                     (global-set-key [f11] (lambda () (interactive) (read-event nil nil 0.4))))");
    let press = |vm: &mut Vm, id, key: &str| {
        keys.0.lock().unwrap().push_back(CommandEvent::Named(key.into()));
        vm.run_command_turn(TurnId(id)).unwrap()
    };
    let CommandStep::Waiting(Wait::Poll { deadline: Some(end), .. }) = press(&mut vm, 1, "f12") else { panic!("the sleep parks") };
    std::thread::sleep(end.saturating_duration_since(Instant::now()));
    assert!(matches!(vm.resume_command_turn(TurnId(1), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(car (romacs-turn-buried))"), "0", "resumed as its wait ended: not buried");

    assert!(matches!(press(&mut vm, 2, "f12"), CommandStep::Waiting(_)));
    assert!(matches!(press(&mut vm, 3, "f11"), CommandStep::Ended(_)), "the timed read blocked in place");
    assert!(matches!(vm.resume_command_turn(TurnId(2), Woke::Polled(Vec::new())).unwrap(), CommandStep::Ended(_)));
    assert_eq!(text(&mut vm, "(assq 'read-timed (romacs-turn-blocks))"), "(read-timed . 1)");
    assert_eq!(text(&mut vm, "(let ((b (romacs-turn-buried))) (list (car b) (< 0.2 (nth 1 b) 0.6)))"), "(1 t)",
        "ready at 0.1 s, resumed after the 0.4 s read");
}

/// Turn ID's command, parked at WAIT on `t-cat' with cat's answer ready:
/// the host's idle round (`romacs--process-idle') leaves that answer to the
/// turn, which its resume reads, while it still reads another process's
/// output. Before, the idle round took it and the turn waited on.
fn a_parked_turn_reads_its_own_process(wait: &str) {
    use romacs_vm::{CommandEvent, CommandStep};
    let (mut vm, keys, _) = host_in_a("nil");
    text(&mut vm, &format!("(progn (setq t-got nil t-echoed nil)
        (setq t-cat (make-process :name \"cat\" :command '(\"cat\") :noquery t :connection-type 'pipe
                                  :filter (lambda (_ s) (setq t-got (concat t-got s)))))
        (setq t-echo (make-process :name \"echo\" :command '(\"sh\" \"-c\" \"read l; echo $l; exec sleep 30\")
                                   :noquery t :connection-type 'pipe :filter (lambda (_ s) (setq t-echoed s))))
        (global-set-key [f8] (lambda () (interactive)
                               (process-send-string t-cat \"hello\\n\")
                               (while (not t-got) {wait})
                               (setq t-other 'answered))))"));
    keys.press(CommandEvent::Named("f8".into()));
    let CommandStep::Waiting(Wait::Poll { fds, .. }) = vm.run_command_turn(TurnId(2)).unwrap() else { panic!("the command parks at its wait") };
    let ready = |fds: &[(i32, i16)]| romacs_vm::poll_now(fds).unwrap().iter().any(|&events| events != 0);
    for _ in 0..250 {
        if ready(&fds) { break; }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    text(&mut vm, "(process-send-string t-echo \"other\\n\")");
    for _ in 0..250 {
        if text(&mut vm, "(progn (while (romacs--process-idle)) t-echoed)") != "nil" { break; }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(text(&mut vm, "(list t-got t-echoed)"), "(nil \"other\\n\")", "the idle round read only the other process");
    assert!(ready(&fds), "cat's answer still wakes the turn: {fds:?}");
    let polled = romacs_vm::poll_now(&fds).unwrap();
    let step = vm.resume_command_turn(TurnId(2), Woke::Polled(polled)).unwrap();
    assert!(matches!(step, CommandStep::Ended(_)), "the resumed turn read its answer: {step:?}");
    assert_eq!(text(&mut vm, "(list t-got t-other)"), "(\"hello\\n\" answered)");
    text(&mut vm, "(progn (delete-process t-cat) (delete-process t-echo))");
}

#[test]
fn a_parked_wait_on_just_its_process_keeps_its_output() {
    a_parked_turn_reads_its_own_process("(accept-process-output t-cat nil nil t)");
}

#[test]
fn a_parked_wait_naming_its_process_keeps_its_output() {
    a_parked_turn_reads_its_own_process("(accept-process-output t-cat 30)");
}

//! A host that does not park turns (`Vm::set_host_parking` off): a command's
//! wait blocks where it is, and the keys typed meanwhile run after it, each
//! a command of its own, as GNU's do.
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;
#[path = "support/own_test.rs"]
mod own_test;

use romacs_vm::{CommandEvent, HostEvent, HostFrame, HostInput, Vm, WindowEnd};
use std::time::Duration;

fn text(vm: &mut Vm, form: &str) -> String {
    vm.eval_source(form).and_then(romacs_vm::Local::display).unwrap()
}

fn bootstrap() -> Vm {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    vm.set_gc_threads(1);
    vm.set_frame_geometry(1000, 700, 20, 10).unwrap();
    text(&mut vm, r#"(progn
      (defvar s1-events nil)
      (get-buffer-create "turn-A")
      (switch-to-buffer "turn-A")
      (set-window-buffer (split-window-right) (get-buffer-create "turn-B"))
      (global-set-key [f9] 'other-window))"#);
    vm
}

struct Keyboard(std::collections::VecDeque<CommandEvent>);

impl Keyboard {
    fn new(keys: impl IntoIterator<Item = CommandEvent>) -> Self {
        Self(keys.into_iter().collect())
    }
}

impl HostInput for Keyboard {
    fn input_pending(&mut self) -> bool { !self.0.is_empty() }

    fn redisplay(&mut self, _: HostFrame<'_>) -> Result<Vec<WindowEnd>, String> { Ok(Vec::new()) }

    fn next_event(&mut self, _: Option<Duration>) -> Result<HostEvent, String> {
        Ok(self.0.pop_front().map_or(HostEvent::Timeout, HostEvent::Key))
    }
}

/// notmuch-hello's shape: a command erases a buffer and redraws it around a
/// process wait; a redraw of the same buffer typed meanwhile runs after it.
#[test]
fn a_waiting_command_finishes_before_the_next_key() {
    let mut vm = bootstrap();
    text(&mut vm, r#"(progn
      (global-set-key [f8] (lambda () (interactive)
        (with-current-buffer (get-buffer-create "s1-hello")
          (erase-buffer)
          (insert "Welcome. You have ")
          (insert (progn (call-process "sleep" nil nil nil "0.2") "7 messages.\n"))
          (insert "searches\n"))
        (push 'waiter s1-events)))
      (global-set-key [f10] (lambda () (interactive)
        (with-current-buffer (get-buffer-create "s1-hello")
          (erase-buffer)
          (insert "Welcome. You have 7 messages.\nsearches\n"))
        (push 'redraw s1-events))))"#);
    vm.set_host_input(Some(Box::new(Keyboard::new([
        CommandEvent::Named("f8".into()), CommandEvent::Named("f9".into()), CommandEvent::Named("f10".into()),
    ]))));
    for _ in 0..3 { vm.host_command().unwrap(); }
    assert_eq!(text(&mut vm, r#"(list s1-events (with-current-buffer "s1-hello" (buffer-string)))"#),
        r#"((redraw waiter) "Welcome. You have 7 messages.\nsearches\n")"#);
}

#[test]
fn control_g_quits_a_blocking_wait() {
    let mut vm = bootstrap();
    let signal = vm.quit_signal();
    vm.share_quit_signal(signal.clone());
    let seed = std::process::id();
    let [ready, ran] = ["ready", "ran"].map(|part| std::env::temp_dir().join(format!("romacs-blocking-quit-{seed}-{part}")));
    let press = std::thread::spawn({
        let ready = ready.clone();
        move || {
            let end = std::time::Instant::now() + Duration::from_secs(5);
            while !ready.exists() && std::time::Instant::now() < end { std::thread::sleep(Duration::from_millis(5)); }
            ready.exists() && signal.interrupt()
        }
    });
    text(&mut vm, &format!(r#"(global-set-key [f8] (lambda () (interactive)
      (push (condition-case nil
                (progn (call-process "sh" nil nil nil "-c" "printf go > \"$1\"; sleep 3; printf ran > \"$2\""
                                     "romacs-test" {:?} {:?})
                       'completed)
              (quit 'quit))
            s1-events)))"#, ready.to_string_lossy(), ran.to_string_lossy()));
    vm.set_host_input(Some(Box::new(Keyboard::new([CommandEvent::Named("f8".into())]))));
    // As the GUI's loop does before each command (romacs-vm-gui main.rs).
    vm.enter_busy();
    let outcome = vm.host_command();
    let pressed = press.join().unwrap();
    let child_finished = ran.exists();
    for path in [ready, ran] {
        if path.exists() { std::fs::remove_file(path).unwrap(); }
    }
    assert!(pressed, "the busy command did not take the host's C-g: {outcome:?}");
    assert!(!child_finished, "the wait ran to its end");
    assert_eq!(text(&mut vm, "s1-events"), "(quit)");
}

#[test]
fn a_failing_command_reporter_leaves_the_physical_input_in_order() {
    let mut vm = bootstrap();
    text(&mut vm, r#"(progn
      (global-set-key [f8] (lambda () (interactive)
                              (call-process "sleep" nil nil nil "0.12")
                              (error "command failed")))
      (setq command-error-function (lambda (&rest _) (error "reporter failed"))))"#);
    vm.set_host_input(Some(Box::new(Keyboard::new([
        CommandEvent::Named("f8".into()), CommandEvent::Character(120),
        CommandEvent::Named("f9".into()), CommandEvent::Character(98),
    ]))));
    let error = vm.host_command().unwrap_err();
    assert!(error.contains("reporter failed"), "{error}");
    for _ in 0..3 { vm.host_command().unwrap(); }
    assert_eq!(text(&mut vm, r#"(list (with-current-buffer "turn-A" (buffer-string))
                                     (with-current-buffer "turn-B" (buffer-string)))"#), r#"("x" "b")"#);
}

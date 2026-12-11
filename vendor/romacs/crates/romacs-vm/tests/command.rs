use romacs_vm::{CommandEvent, Vm};
fn text(vm: &mut Vm, source: &str) -> String {
    let v = vm.eval_source(source).unwrap();
    v.display().unwrap()
}
#[test]
fn command_primitives_unicode_counts_bounds_and_lines() {
    let mut vm = Vm::new();
    for (cmd, want, buffer) in [
        ("(forward-char 2)", "3", "αβ\\nγδ"),
        ("(backward-char -2)", "3", "αβ\\nγδ"),
        ("(end-of-line)", "3", "αβ\\nγδ"),
        ("(beginning-of-line 2)", "4", "αβ\\nγδ"),
        ("(delete-char 1)", "1", "β\\nγδ"),
        (
            "(progn (goto-char 2) (delete-backward-char 1))",
            "1",
            "β\\nγδ",
        ),
        ("(self-insert-command 2 955)", "3", "λλαβ\\nγδ"),
    ] {
        vm.eval_source("(erase-buffer) (insert \"αβ\\nγδ\") (goto-char 1)")
            .unwrap();
        assert_eq!(
            text(
                &mut vm,
                &format!("(condition-case e (progn {cmd} (point)) (error 'missing))")
            ),
            want,
            "{cmd}"
        );
        assert_eq!(
            text(&mut vm, "(buffer-string)"),
            format!("\"{buffer}\""),
            "{cmd} changes text"
        );
    }
    assert_eq!(
        text(
            &mut vm,
            "(goto-char (point-max)) (condition-case e (forward-char) (end-of-buffer (car e)))"
        ),
        "end-of-buffer"
    );
    assert_eq!(
        text(
            &mut vm,
            "(goto-char 1) (condition-case e (delete-char 100) (end-of-buffer (list (point) (buffer-string))))"
        ),
        "(1 \"λλαβ\\nγδ\")"
    );
}
#[test]
fn interactive_declarations_supply_arguments() {
    let mut vm = Vm::new();
    assert_eq!(
        text(
            &mut vm,
            "(condition-case e (progn (defun sample (n raw ignored) (interactive \"p\\nP\\ni\") (list n raw ignored)) (setq current-prefix-arg '(3)) (call-interactively 'sample)) (error 'missing))"
        ),
        "(3 (3) nil)"
    );
    assert_eq!(
        text(
            &mut vm,
            "(defun empty () (interactive) 71) (call-interactively 'empty)"
        ),
        "71"
    );
}
#[test]
fn owned_events_keymaps_unbound_signal_and_recovery() {
    let mut vm = Vm::new();
    let out = vm
        .command_event(CommandEvent::Character('λ' as i64))
        .unwrap();
    assert_eq!(out.command.as_deref(), Some("self-insert-command"));
    assert!(out.redisplay);
    assert_eq!(vm.display_snapshot(640, 480).unwrap().text.utf8, "λ");
    let out = vm
        .command_event(CommandEvent::Named("right".into()))
        .unwrap();
    assert_eq!(out.signal.unwrap().condition, "end-of-buffer");
    assert!(out.redisplay);
    let out = vm
        .command_event(CommandEvent::Named("unbound-test".into()))
        .unwrap();
    // `undefined` runs for it, as in pinned GNU: no signal, its echo
    // `<unbound-test> is undefined`.
    assert_eq!(out.command, None);
    assert!(out.signal.is_none());
    assert!(!out.bell);
    assert_eq!(out.message, None);
    assert_eq!(text(&mut vm, "(current-message)"), "\"<unbound-test> is undefined\"");
    assert!(out.redisplay);
    vm.eval_source("(global-set-key [left] 'beginning-of-line)")
        .unwrap();
    vm.command_event(CommandEvent::Named("left".into()))
        .unwrap();
    vm.command_event(CommandEvent::Character('Ω' as i64))
        .unwrap();
    assert_eq!(vm.display_snapshot(640, 480).unwrap().text.utf8, "Ωλ");
    // Between commands, at the loop's top: no command running and no keys,
    // as pinned GNU's `(this-command-keys)` reads "" there.
    assert_eq!(
        text(
            &mut vm,
            "(list last-command-event this-command last-command (this-command-keys))"
        ),
        "(937 nil self-insert-command \"\")"
    );
}
#[test]
fn explicit_nil_unbinds_default_character_range() {
    let mut vm = Vm::new();
    vm.eval_source("(global-set-key [955] nil)").unwrap();
    let out = vm.command_event(CommandEvent::Character(955)).unwrap();
    assert!(
        out.command.is_none(),
        "explicit nil must beat default range"
    );
    // `undefined` runs, as in pinned GNU: its echo `λ is undefined`.
    assert!(!out.bell);
    assert_eq!(text(&mut vm, "(current-message)"), "\"λ is undefined\"");
    assert_eq!(vm.display_snapshot(640, 480).unwrap().text.utf8, "");
}
#[test]
fn unicode_default_lookup_and_event_diversity_do_not_retain_a_binding_per_event() {
    let mut stats = Vec::new();
    for n in [100, 200, 400] {
        let mut vm = Vm::new();
        vm.set_collection_floor(1);
        vm.eval_source("(make-sparse-keymap)").unwrap();
        // Each typed character is undoable, and GNU keeps its undo entries
        // too: this measures only what the key lookup retains.
        vm.eval_source("(setq buffer-undo-list t)").unwrap();
        assert_eq!(text(&mut vm, "(key-binding [955])"), "self-insert-command");
        for c in 1000..1000 + n {
            vm.command_event(CommandEvent::Character(c)).unwrap();
            vm.eval_source("(erase-buffer)").unwrap();
            vm.collect_garbage();
        }
        vm.collect_garbage();
        let s = vm.heap_stats();
        println!(
            "event-diversity n={n} collections={} objects={} bytes={}",
            s.collections, s.live_objects, s.live_bytes
        );
        assert!(s.collections >= n as u64);
        stats.push((s.live_objects, s.live_bytes));
    }
    assert_eq!(stats[0], stats[1]);
    assert_eq!(stats[1], stats[2]);
}
#[test]
fn command_gc_reclaims_objects_and_bytes_at_three_sizes() {
    let mut stats = Vec::new();
    for n in [100, 200, 400] {
        let mut vm = Vm::new();
        vm.set_collection_floor(1);
        vm.eval_source("(let ((payload (copy-sequence \"captured payload\"))) (defun allocating () (interactive) (setq seen (aref (vector payload) 0)))) (global-set-key [allocating] 'allocating)").unwrap();
        for _ in 0..n {
            let out = vm
                .command_event(CommandEvent::Named("allocating".into()))
                .unwrap();
            assert!(out.redisplay);
            assert!(out.signal.is_none(), "{out:?}");
            vm.collect_garbage();
        }
        assert_eq!(text(&mut vm, "seen"), "\"captured payload\"");
        vm.collect_garbage();
        let s = vm.heap_stats();
        println!(
            "captured-command n={n} collections={} objects={} bytes={}",
            s.collections, s.live_objects, s.live_bytes
        );
        assert!(s.collections >= n, "counted collections");
        stats.push((s.live_objects, s.live_bytes));
    }
    assert_eq!(
        stats[0], stats[1],
        "no proportional retained objects or container bytes"
    );
    assert_eq!(stats[1], stats[2]);
}

#[test]
fn fresh_interactive_prefix_is_nil_and_dynamically_special_before_keymaps() {
    let mut dynamic = Vm::new();
    assert_eq!(text(&mut dynamic, "(defun first-args (n raw ignored) (interactive \"p\\nP\\ni\") (list n raw ignored)) (let ((current-prefix-arg '(3))) (equal (call-interactively 'first-args) '(3 (3) nil)))"), "t");
    for earlier in ["", "(ignore current-prefix-arg)", "(setq current-prefix-arg '(8))"] {
        let mut vm = Vm::new();
        // Referencing an unbound variable is deliberate: it interns the slot before
        // the compiler reaches a command caller, without bootstrapping a keymap.
        if !earlier.is_empty() { let _ = vm.eval_source(earlier); }
        let expected = if earlier.contains("setq") { "(8 (8) nil)" } else { "(1 nil nil)" };
        assert_eq!(text(&mut vm, &format!(
            "(defun fresh-args (n raw ignored) (interactive \"p\\nP\\ni\") (list n raw ignored)) (equal (call-interactively 'fresh-args) '{expected})")),
            "t", "earlier={earlier}");
        assert_eq!(text(&mut vm,
            "(let ((current-prefix-arg '(3))) (equal (call-interactively 'fresh-args) '(3 (3) nil)))"), "t", "dynamic earlier={earlier}");
    }
}
#[test]
fn recent_keys_record_events_and_their_commands() {
    let mut vm = Vm::new();
    assert_eq!(text(&mut vm, "(list (recent-keys) (recent-keys t))"), "([] [])");
    vm.command_event(CommandEvent::Character('a' as i64)).unwrap();
    vm.command_event(CommandEvent::Named("unbound-test".into())).unwrap();
    vm.command_event(CommandEvent::Named("right".into())).unwrap();
    assert_eq!(
        text(&mut vm, "(list (recent-keys) (recent-keys t))"),
        "([97 unbound-test right] [97 (nil . self-insert-command) unbound-test (nil) right (nil . forward-char)])"
    );
    // keyboard.c keeps lossage_limit (300) entries, oldest dropped first.
    for _ in 0..200 {
        vm.command_event(CommandEvent::Character('b' as i64)).unwrap();
    }
    assert_eq!(text(&mut vm, "(list (length (recent-keys)) (length (recent-keys t)) (aref (recent-keys t) 0))"), "(150 300 98)");
}

/// keyboard.c Flossage_size against pinned GNU (`emacs -Q --batch`): the
/// limit, its bounds as `user-error's, and a smaller limit dropping the
/// oldest keys. help.el calls it at load, which completing M-x reaches.
#[test]
fn lossage_size_reads_and_sets_the_recent_keys_limit_as_gnu() {
    let mut vm = Vm::new();
    assert_eq!(text(&mut vm, "(list (lossage-size) (condition-case e (lossage-size 50) (error e)) \
        (condition-case e (lossage-size -1) (error e)) (condition-case e (lossage-size 'a) (error e)) \
        (condition-case e (lossage-size 40000000) (error e)) (interactive-form 'lossage-size))"),
        "(300 (user-error \"Value must be >= 100\") (user-error \"Value must be a positive integer\") \
(user-error \"Value must be a positive integer\") (user-error \"Value must be <= 33554431\") \
(interactive (list (read-number \"Set maximum keystrokes to: \" (lossage-size)))))");
    for _ in 0..200 {
        vm.command_event(CommandEvent::Character('b' as i64)).unwrap();
    }
    assert_eq!(text(&mut vm, "(list (lossage-size 120) (lossage-size) (length (recent-keys t)))"), "(120 120 120)");
}

/// keyboard.c command_loop_1 runs whatever the key is bound to: a closure
/// (keymap-popup binds them) runs and becomes `this-command' and then
/// `last-command' itself, as in pinned GNU.
#[test]
fn a_closure_binding_runs_as_the_command() {
    let mut vm = Vm::new();
    vm.eval_source("(progn (defvar closure-ran nil)
                           (define-key (current-global-map) [closure-key]
                             (lambda () (interactive) (setq closure-ran (list this-command real-this-command)))))").unwrap();
    let outcome = vm.command_event(CommandEvent::Named("closure-key".into())).unwrap();
    assert!(outcome.signal.is_none(), "{:?}", outcome.signal);
    assert_eq!(text(&mut vm, "(list (functionp (car closure-ran)) (eq (car closure-ran) (car (cdr closure-ran)))
                                    (eq last-command (car closure-ran)) (eq real-last-command last-command))"),
               "(t t t t)");
}
/// An embedder's command has its event as its keys. `last-command-event`
/// is an input-stream cell, which takes no buffer-local value (divergence
/// D007).
#[test]
fn a_command_event_is_its_own_key() {
    let mut vm = Vm::new();
    vm.eval_source("(progn (set-default 'last-command-event 'default) \
                    (defvar probe nil) (global-set-key [f7] (lambda () (interactive) (setq probe (this-command-keys-vector)))))")
        .unwrap();
    vm.command_event(CommandEvent::Named("f7".into())).unwrap();
    assert_eq!(text(&mut vm, "probe"), "[f7]");
}

/// keyboard.c `command_loop_1` runs `pre-command-hook` before each command
/// and `post-command-hook` after it, an undefined key's too. Pinned GNU,
/// the same events unread as (t . E) into `recursive-edit`:
/// `(pre self-insert-command) (post self-insert-command nil [97]) (pre nil)
/// (post nil … [unbound-test])`.
#[test]
fn a_command_event_runs_the_command_hooks() {
    let mut vm = Vm::new();
    vm.eval_source("(progn (defvar hook-log nil)
        (setq pre-command-hook (list (lambda () (setq hook-log (cons (list 'pre this-command) hook-log)))))
        (setq post-command-hook (list (lambda () (setq hook-log (cons (list 'post this-command last-command (this-command-keys-vector)) hook-log))))))")
        .unwrap();
    vm.command_event(CommandEvent::Character('a' as i64)).unwrap();
    vm.command_event(CommandEvent::Named("unbound-test".into())).unwrap();
    assert_eq!(text(&mut vm, "(reverse hook-log)"),
        "((pre self-insert-command) (post self-insert-command nil [97]) (pre nil) (post nil self-insert-command [unbound-test]))");
}

/// keyboard.c `command_loop_1` calls `undefined` for a key bound to nothing,
/// an explicit nil included. Pinned GNU: `([955] [unbound-test])`.
#[test]
fn an_unbound_command_event_runs_undefined() {
    let mut vm = Vm::new();
    vm.eval_source("(progn (defvar undefined-keys nil) (global-set-key [955] nil)
        (defun undefined () (interactive) (setq undefined-keys (cons (this-single-command-keys) undefined-keys))))")
        .unwrap();
    vm.command_event(CommandEvent::Named("unbound-test".into())).unwrap();
    vm.command_event(CommandEvent::Character(955)).unwrap();
    assert_eq!(text(&mut vm, "undefined-keys"), "([955] [unbound-test])");
}

/// `command_event` takes one complete key sequence: a lone prefix reads on
/// past the queue, which with no host keyboard ends as a batch read does,
/// and the next event runs as its own command.
#[test]
fn a_lone_prefix_command_event_ends_at_the_end_of_input() {
    let mut vm = Vm::new();
    let out = vm.command_event(CommandEvent::Character(24)).unwrap();
    assert_eq!(out.command, None);
    let signal = out.signal.expect("end of input");
    assert_eq!((signal.condition.as_str(), signal.data.as_str()), ("end-of-file", "(\"Error reading from stdin\")"));
    let out = vm.command_event(CommandEvent::Character('a' as i64)).unwrap();
    assert_eq!(out.command.as_deref(), Some("self-insert-command"));
    assert!(out.signal.is_none(), "{out:?}");
    assert_eq!(text(&mut vm, "(list (buffer-string) unread-command-events)"), "(\"a\" nil)");
}

/// A command whose error reporter signals again: that signal leaves the
/// host shell, and `command_event` returns it as its error. Its request is
/// finished there, as `eval_source` finishes one, so no escape is left
/// pending (a world capture would refuse it) before any other Lisp runs.
#[test]
fn a_reporter_signal_leaves_no_escape_pending() {
    let mut vm = Vm::new();
    vm.eval_source("(progn (defun boom () (interactive) (error \"boom\")) (global-set-key [f8] 'boom)
        (setq command-error-function (lambda (_data _context _signal) (error \"reporter\"))))")
        .unwrap();
    let out = vm.command_event(CommandEvent::Named("f8".into()));
    assert!(out.is_err(), "the reporter's signal is the event's error: {out:?}");
    let quiescent = vm.world_quiescent();
    assert!(!format!("{quiescent:?}").contains("propagated_escape"), "{quiescent:?}");
}

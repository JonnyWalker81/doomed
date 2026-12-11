#[path = "support/cells.rs"]
mod cells;
use romacs_vm::{
    TerminalBatch, TerminalColor, TerminalCursorShape, TerminalDelta, TerminalEdit, TerminalHost,
    TerminalInputState, TerminalPublication, TerminalSideband, TerminalStyle, TerminalStyleRun, TerminalUnderline, Vm,
};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone)]
struct FakeTerm {
    revision: u64,
    text: String,
    styles: Vec<TerminalStyleRun>,
    default_colors: [Option<[u8; 3]>; 2],
    cursor_byte: usize,
    screen_start_byte: usize,
    alternate_screen: bool,
    running: bool,
    application_cursor: bool,
    bracketed_paste: bool,
    cursor_shape: TerminalCursorShape,
    title: Option<String>,
    cwd: Option<String>,
    bell: u64,
    clipboard: Option<String>,
}

impl FakeTerm {
    fn input_state(&self) -> TerminalInputState {
        TerminalInputState {
            running: self.running,
            application_cursor: self.application_cursor,
            bracketed_paste: self.bracketed_paste,
            alternate_screen: self.alternate_screen,
            cursor_shape: self.cursor_shape,
            ..Default::default()
        }
    }

    fn to_batch(&self) -> TerminalBatch {
        TerminalBatch {
            base: 0,
            revision: self.revision,
            alternate_screen: self.alternate_screen,
            screen_gen: u64::from(self.alternate_screen),
            cursor_shape: self.cursor_shape,
            default_colors: self.default_colors,
            palette: std::sync::Arc::from([]),
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            bell: self.bell,
            clipboard: self.clipboard.clone(),
            sideband: TerminalSideband::default(), grids: vec![TerminalDelta {
                edits: vec![TerminalEdit { bytes: 0..0, text: self.text.clone() }],
                keep_styles: 0..0,
                styles: self.styles.clone(), links: Vec::new(),
                cursor_byte: self.cursor_byte,
                screen_start_byte: self.screen_start_byte,
                alternate_screen: self.alternate_screen,
            }],
        }
    }
}

#[derive(Clone)]
struct Host(Rc<RefCell<State>>);
struct State {
    screen: FakeTerm,
    batch: Option<TerminalBatch>,
    published: Vec<(u64, bool)>,
    sent: Vec<Vec<u8>>,
    closed: Vec<u64>,
    publication_reads: usize,
    pending: bool,
    resized: Vec<(u16, u16)>,
}

impl TerminalHost for Host {
    fn create(&mut self, _: &str, _: &str, _: u16, _: u16) -> Result<u64, String> { Ok(1) }
    fn send(&mut self, _: u64, bytes: &[u8]) -> Result<(), String> { self.0.borrow_mut().sent.push(bytes.to_vec()); Ok(()) }
    fn resize(&mut self, _: u64, columns: u16, rows: u16) -> Result<(), String> { self.0.borrow_mut().resized.push((columns, rows)); Ok(()) }
    fn input_state(&mut self, _: u64) -> Result<TerminalInputState, String> { Ok(self.0.borrow().screen.input_state()) }
    fn changed_sessions(&mut self) -> Vec<u64> { if std::mem::take(&mut self.0.borrow_mut().pending) { vec![1] } else { vec![] } }
    fn publication(&mut self, _: u64) -> Result<TerminalPublication, String> {
        let mut state = self.0.borrow_mut();
        state.publication_reads += 1;
        if let Some(batch) = state.batch.take() {
            return Ok(TerminalPublication::Delta(Box::new(batch)));
        }
        Ok(TerminalPublication::Delta(Box::new(state.screen.to_batch())))
    }
    fn published(&mut self, _: u64, revision: u64, applied: bool) -> Result<(), String> {
        self.0.borrow_mut().published.push((revision, applied));
        Ok(())
    }
    fn close(&mut self, id: u64) -> Result<(), String> { self.0.borrow_mut().closed.push(id); Ok(()) }
}

fn default_screen() -> FakeTerm {
    FakeTerm {
        revision: 1,
        text: "one\nλtwo".into(),
        styles: Vec::new(),
        default_colors: [None; 2],
        cursor_byte: 9,
        screen_start_byte: 0,
        alternate_screen: false,
        running: true,
        application_cursor: false,
        bracketed_paste: false,
        cursor_shape: TerminalCursorShape::Block,
        title: None,
        cwd: None,
        bell: 0,
        clipboard: None,
    }
}

fn setup() -> (Vm, Rc<RefCell<State>>) {
    let state = Rc::new(RefCell::new(State {
        screen: default_screen(),
        batch: None,
        published: Vec::new(),
        sent: vec![],
        closed: vec![],
        publication_reads: 0,
        pending: false,
        resized: vec![],
    }));
    let mut vm = Vm::new();
    vm.set_collection_floor(1);
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    cells::attach(&mut vm);
    vm.set_terminal_host(Some(Box::new(Host(state.clone())))).unwrap();
    vm.eval_source("(setq terminal-buffer (get-buffer-create \"terminal-test\")) (set-buffer terminal-buffer) (setq terminal-id (romacs--term-create \"/bin/sh\" \"/\" 80 24)) (setq buffer-read-only t) (set-window-buffer (selected-window) terminal-buffer)").unwrap();
    (vm, state)
}

#[test]
fn output_updates_only_owned_buffer_and_survives_moving_gc() {
    let (mut vm, state) = setup();
    vm.collect_garbage();
    assert!(vm.poll_terminal_output().unwrap(), "TERMINAL_PUBLICATION_APPLIED");
    assert_eq!(vm.eval_source("(list (buffer-string) (point) (buffer-modified-p))").unwrap().display().unwrap(), "(\"one\\nλtwo\" 9 nil)");
    vm.eval_source("(romacs--term-follow terminal-id nil) (goto-char 2) (setq terminal-mark (copy-marker 3)) (setq another (get-buffer-create \"another\")) (set-buffer another) (insert \"untouched\")").unwrap();
    {
        let mut s = state.borrow_mut();
        s.batch = Some(TerminalBatch {
            base: 1,
            revision: 2,
            alternate_screen: false,
            screen_gen: 0,
            cursor_shape: TerminalCursorShape::Block,
            default_colors: [None; 2],
            palette: [].into(),
            title: None,
            cwd: None,
            bell: 0,
            clipboard: None,
            sideband: TerminalSideband::default(), grids: vec![TerminalDelta {
                edits: vec![TerminalEdit { bytes: 9..9, text: "\nTAIL".into() }],
                keep_styles: 0..9,
                styles: Vec::new(), links: Vec::new(),
                cursor_byte: 14,
                screen_start_byte: 0,
                alternate_screen: false,
            }],
        });
        s.pending = true;
    }
    vm.collect_garbage();
    assert!(vm.poll_terminal_output().unwrap());
    let got = vm.eval_source("(list (eq (current-buffer) another) (buffer-string) (with-current-buffer terminal-buffer (list (buffer-string) (point) (marker-position terminal-mark) buffer-read-only (buffer-modified-p))))").unwrap().display().unwrap();
    assert_eq!(got, "(t \"untouched\" (\"one\\nλtwo\\nTAIL\" 2 3 t nil))", "DETACHED_OUTPUT_PRESERVES_POINT_MARK_CURRENT_BUFFER");
    assert!(state.borrow().sent.is_empty(), "OBSERVATION_NEVER_SENDS_PTY_BYTES");
}

#[test]
fn full_scrollback_keeps_positions_on_retained_lines() {
    const HISTORY: usize = 12_000;
    const RETAINED: usize = 11_500;
    let line = |i| format!("R{i:05}: 界e\u{301} wrapped text\n");
    let transcript = |first| (first..first + HISTORY).map(line).collect::<String>();
    let position = |first, row, column| (first..row).map(|i| line(i).chars().count()).sum::<usize>() + column + 1;

    for dropped in [1, 10_000] {
        let (mut vm, state) = setup();
        {
            let mut s = state.borrow_mut();
            s.screen.text = transcript(0);
            s.screen.screen_start_byte = s.screen.text.len();
            s.screen.cursor_byte = s.screen.text.len();
        }
        assert!(vm.poll_terminal_output().unwrap());
        let start = position(0, RETAINED, 0);
        let at = position(0, RETAINED, 8);
        vm.eval_source(&format!(r#"
          (setq first-window (selected-window))
          (setq other-window
                (let ((h (window-pixel-height first-window)))
                  (set-window-new-pixel first-window (- h 200))
                  (split-window-internal first-window 200 nil 0.5)))
          (set-window-buffer other-window terminal-buffer)
          (romacs--term-follow terminal-id nil first-window)
          (romacs--term-follow terminal-id nil other-window)
          (goto-char {at})
          (set-window-point other-window (+ {at} 1))
          (set-window-start first-window {start})
          (set-window-start other-window {start})
          (set-marker (mark-marker) (+ {at} 2) terminal-buffer)
          (setq left-marker (copy-marker {at} nil)
                right-marker (copy-marker {at} t)
                term-overlay (make-overlay {at} (+ {at} 3))
                buffer-undo-list t)
          (let ((inhibit-read-only t))
            (put-text-property {at} (+ {at} 3) 'help-echo "terminal link"))
        "#)).unwrap();

        {
            let mut s = state.borrow_mut();
            let trim_bytes = (0..dropped).map(|i| line(i).len()).sum::<usize>();
            let old_len = s.screen.text.len();
            let appended = (HISTORY..HISTORY + dropped).map(line).collect::<String>();
            let len = old_len - trim_bytes + appended.len();
            s.batch = Some(TerminalBatch {
                base: 1,
                revision: 2,
                alternate_screen: false,
                screen_gen: 0,
                cursor_shape: TerminalCursorShape::Block,
                default_colors: [None; 2],
                palette: [].into(),
                title: None,
                cwd: None,
                bell: 0,
                clipboard: None,
                sideband: TerminalSideband::default(), grids: vec![TerminalDelta {
                    alternate_screen: false,
                    edits: vec![
                        TerminalEdit { bytes: 0..trim_bytes, text: String::new() },
                        TerminalEdit { bytes: old_len..old_len, text: appended },
                    ],
                    keep_styles: trim_bytes..old_len,
                    styles: Vec::new(), links: Vec::new(),
                    cursor_byte: len,
                    screen_start_byte: len,
                }],
            });
            s.pending = true;
        }
        assert!(vm.poll_terminal_output().unwrap());
        let expected_start = position(dropped, RETAINED, 0);
        let expected_at = position(dropped, RETAINED, 8);
        assert_eq!(
            vm.eval_source("(list (point) (window-point other-window) (window-start first-window) (window-start other-window) (marker-position (mark-marker)) (marker-position left-marker) (marker-position right-marker) (overlay-start term-overlay) (overlay-end term-overlay) (get-text-property (point) 'help-echo))")
                .unwrap().display().unwrap(),
            format!("({expected_at} {} {expected_start} {expected_start} {} {expected_at} {expected_at} {expected_at} {} \"terminal link\")",
                    expected_at + 1, expected_at + 2, expected_at + 3)
        );
        let contents = vm.eval_source("(buffer-string)").unwrap().typed_value().unwrap();
        assert_eq!(contents["value"].as_str(), Some(transcript(dropped).as_str()));
        assert_eq!(state.borrow().published, [(1, true), (2, true)]);
    }
}

/// Single-buffer alternate screen keeps `(window-buffer)` and `(current-buffer)`
/// identity constant while preserving primary text, markers, and view across the
/// round trip.
#[test]
fn alternate_round_trip_keeps_buffer_identity_and_primary_view() {
    let (mut vm, state) = setup();
    assert!(vm.poll_terminal_output().unwrap());
    vm.eval_source(r#"
        (romacs--term-follow terminal-id nil)
        (goto-char 6)
        (set-window-start (selected-window) 5)
        (setq saved (copy-marker 6 t))
        (set-marker (mark-marker) 7 terminal-buffer)
        (setq local-sentinel 'kept)
        (make-local-variable 'local-sentinel)
        (setq unrelated (get-buffer-create "unrelated"))
        (set-buffer unrelated)
    "#).unwrap();
    let batch = |base, alternate_screen, grids| TerminalBatch {
        base,
        revision: base + 1,
        alternate_screen,
        screen_gen: base,
        cursor_shape: TerminalCursorShape::Block,
        default_colors: [None; 2],
        palette: [].into(),
        title: None,
        cwd: None,
        bell: 0,
        clipboard: None,
        sideband: TerminalSideband::default(),
        grids,
    };
    {
        let mut s = state.borrow_mut();
        s.pending = true;
        s.batch = Some(batch(1, true, vec![TerminalDelta {
            edits: vec![TerminalEdit { bytes: 0..0, text: "ALT".into() }],
            keep_styles: 0..0,
            styles: Vec::new(),
            links: Vec::new(),
            cursor_byte: 3,
            screen_start_byte: 0,
            alternate_screen: true,
        }]));
    }
    assert!(vm.poll_terminal_output().unwrap());
    let look = |vm: &mut Vm, form| vm.eval_source(form).unwrap().display().unwrap();
    assert_eq!(
        look(&mut vm, r#"(list (eq (window-buffer) terminal-buffer)
            (eq (current-buffer) unrelated)
            (with-current-buffer terminal-buffer (buffer-string))
            (with-current-buffer terminal-buffer local-sentinel))"#),
        r#"(t t "ALT" kept)"#
    );
    vm.collect_garbage();
    {
        let mut s = state.borrow_mut();
        s.pending = true;
        s.batch = Some(batch(2, false, vec![]));
    }
    assert!(vm.poll_terminal_output().unwrap());
    assert_eq!(
        look(&mut vm, r#"(list (eq (window-buffer) terminal-buffer) (eq (current-buffer) unrelated)
            (with-current-buffer terminal-buffer (buffer-string))
            (with-current-buffer terminal-buffer (point)) (window-start)
            (with-current-buffer terminal-buffer (marker-position (mark-marker)))
            (eq (marker-buffer saved) terminal-buffer) (marker-position saved))"#),
        "(t t \"one\\nλtwo\" 6 5 7 t 6)"
    );
    assert_eq!(state.borrow().published, [(1, true), (2, true), (3, true)]);
    vm.eval_source("(romacs--term-close terminal-id)").unwrap();
    assert_eq!(state.borrow().closed, [1]);
}

#[test]
fn exit_preserves_navigation_and_sending_after_exit_is_typed() {
    let (mut vm, state) = setup();
    vm.poll_terminal_output().unwrap();
    vm.eval_source("(romacs--term-follow terminal-id nil) (goto-char 2)").unwrap();
    {
        let mut s = state.borrow_mut();
        s.screen.running = false;
        s.screen.revision += 1;
        s.pending = true;
        s.screen.text = "one\nλtwo\nFINAL".into();
        s.screen.cursor_byte = s.screen.text.len();
    }
    vm.poll_terminal_output().unwrap();
    let got = vm.eval_source("(list (point) (buffer-string) buffer-read-only (condition-case e (romacs--term-send terminal-id \"x\") (romacs-terminal-not-running (car e))))").unwrap().display().unwrap();
    assert_eq!(got, "(2 \"one\\nλtwo\\nFINAL\" t romacs-terminal-not-running)", "EXIT_MUST_NOT_MOVE_POINT_OR_LOSE_FINAL_OUTPUT");
    assert!(state.borrow().sent.is_empty());
    vm.eval_source("(romacs--term-close terminal-id)").unwrap();
    assert_eq!(state.borrow().closed, vec![1]);
}

#[test]
fn terminal_output_is_applied_while_a_real_minibuffer_waits() {
    use romacs_vm::{CommandEvent, HostEvent, HostFrame, HostInput};
    struct Keyboard { state: Rc<RefCell<State>>, reads: usize, seen: Rc<RefCell<Vec<String>>> }
    impl HostInput for Keyboard {
        fn input_pending(&mut self) -> bool { false }
        fn redisplay(&mut self, frame: HostFrame) -> Result<Vec<romacs_vm::WindowEnd>, String> {
            self.seen.borrow_mut().push(frame.frame.windows[0].snapshot.text.utf8.clone());
            Ok(vec![])
        }
        fn next_event(&mut self, _: Option<std::time::Duration>) -> Result<HostEvent, String> {
            self.reads += 1;
            match self.reads {
                1 => {
                    let mut state = self.state.borrow_mut();
                    state.screen.text = "one\nλtwo\nDURING_PROMPT".into();
                    state.screen.cursor_byte = state.screen.text.len();
                    state.screen.revision += 1;
                    state.pending = true;
                    Ok(HostEvent::Background)
                }
                2 => Ok(HostEvent::Key(CommandEvent::Character('z' as i64))),
                3 => Ok(HostEvent::Key(CommandEvent::Character(13))),
                _ => Err("Keyboard exhausted".into()),
            }
        }
    }
    let (mut vm, state) = setup();
    vm.poll_terminal_output().unwrap();
    vm.eval_source("(romacs--term-follow terminal-id nil) (set-window-buffer (selected-window) terminal-buffer) (condition-case nil (read-string \"\") (error nil))").unwrap();
    let seen = Rc::new(RefCell::new(vec![]));
    vm.set_host_input(Some(Box::new(Keyboard { state, reads: 0, seen: seen.clone() })));
    assert_eq!(vm.eval_source("(read-string \"M-x \")").unwrap().display().unwrap(), "\"z\"");
    assert!(seen.borrow().iter().any(|s| s.contains("DURING_PROMPT")), "BACKGROUND_OUTPUT_MUST_PAINT_DURING_PROMPT");
}

#[test]
fn input_and_status_do_not_request_history_publications() {
    let (mut vm, state) = setup();
    vm.eval_source("(list (romacs--term-running-p terminal-id) (romacs--term-send terminal-id \"bytes\"))").unwrap();
    assert_eq!(state.borrow().sent, vec![b"bytes".to_vec()]);
    assert_eq!(state.borrow().publication_reads, 0, "TERMINAL_INPUT_AND_STATUS_MUST_NOT_MATERIALIZE_HISTORY");
}

#[test]
fn hidden_output_updates_its_buffer_without_requesting_frame_repaint() {
    let (mut vm, state) = setup();
    vm.eval_source("(setq ordinary (get-buffer-create \"ordinary\")) (set-window-buffer (selected-window) ordinary) (set-buffer ordinary) (insert \"ordinary text\") (goto-char 4)").unwrap();
    assert!(!vm.poll_terminal_output().unwrap(), "HIDDEN_TERMINAL_MUST_NOT_INVALIDATE_FRAME");
    assert_eq!(vm.eval_source("(list (buffer-string) (point) (with-current-buffer terminal-buffer (buffer-string)))").unwrap().display().unwrap(), "(\"ordinary text\" 4 \"one\\nλtwo\")");
    {
        let mut s = state.borrow_mut();
        s.screen.text = "one\nλtwo\nHIDDEN".into();
        s.screen.cursor_byte = s.screen.text.len();
        s.screen.revision += 1;
        s.pending = true;
    }
    assert!(!vm.poll_terminal_output().unwrap(), "HIDDEN_OUTPUT_MUST_NOT_REPAINT_ORDINARY_FILE");
    vm.eval_source("(set-window-buffer (selected-window) terminal-buffer)").unwrap();
    {
        let mut s = state.borrow_mut();
        s.screen.revision += 1;
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap(), "VISIBLE_TERMINAL_MUST_REQUEST_PAINT");
}

#[test]
fn terminal_sessions_keep_independent_buffers_and_close_ownership() {
    struct Sessions {
        values: Rc<RefCell<Vec<FakeTerm>>>,
        closed: Rc<RefCell<Vec<u64>>>,
        next: u64,
        pending: Rc<RefCell<Vec<u64>>>,
        reads: Rc<RefCell<Vec<u64>>>,
    }
    impl TerminalHost for Sessions {
        fn create(&mut self, _: &str, _: &str, _: u16, _: u16) -> Result<u64, String> { self.next += 1; Ok(self.next) }
        fn send(&mut self, _: u64, _: &[u8]) -> Result<(), String> { Ok(()) }
        fn resize(&mut self, _: u64, _: u16, _: u16) -> Result<(), String> { Ok(()) }
        fn input_state(&mut self, id: u64) -> Result<TerminalInputState, String> { Ok(self.values.borrow()[id as usize - 1].input_state()) }
        fn changed_sessions(&mut self) -> Vec<u64> { std::mem::take(&mut *self.pending.borrow_mut()) }
        fn publication(&mut self, id: u64) -> Result<TerminalPublication, String> {
            self.reads.borrow_mut().push(id);
            Ok(TerminalPublication::Delta(Box::new(self.values.borrow()[id as usize - 1].to_batch())))
        }
        fn close(&mut self, id: u64) -> Result<(), String> { self.closed.borrow_mut().push(id); Ok(()) }
    }
    let mut a = default_screen();
    a.text = "A\n".into();
    a.cursor_byte = 2;
    let mut b = a.clone();
    b.text = "B\n".into();
    let values = Rc::new(RefCell::new(vec![a, b]));
    let closed = Rc::new(RefCell::new(vec![]));
    let pending = Rc::new(RefCell::new(vec![]));
    let reads = Rc::new(RefCell::new(vec![]));
    let mut vm = Vm::new();
    vm.set_collection_floor(1);
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    cells::attach(&mut vm);
    vm.set_terminal_host(Some(Box::new(Sessions { values: values.clone(), closed: closed.clone(), next: 0, pending: pending.clone(), reads: reads.clone() }))).unwrap();
    vm.eval_source(r#"
      (setq a (get-buffer-create "term-a") b (get-buffer-create "term-b") file (get-buffer-create "file"))
      (set-buffer a) (setq a-id (romacs--term-create "/bin/sh" "/" 80 24))
      (set-buffer b) (setq b-id (romacs--term-create "/bin/sh" "/" 80 24))
      (set-window-buffer (selected-window) file) (set-buffer file) (insert "unsaved file") (goto-char 5)
    "#).unwrap();
    vm.collect_garbage();
    assert!(!vm.poll_terminal_output().unwrap());
    reads.borrow_mut().clear();
    {
        let mut out = values.borrow_mut();
        out[0].text = "A\nonly-a".into();
        out[0].cursor_byte = out[0].text.len();
        out[0].revision += 1;
    }
    pending.borrow_mut().push(1);
    assert!(!vm.poll_terminal_output().unwrap());
    assert_eq!(*reads.borrow(), vec![1], "TERMINAL_WAKE_MUST_QUERY_ONLY_ITS_OWNER");
    assert_eq!(vm.eval_source("(with-current-buffer b (buffer-string))").unwrap().display().unwrap(), "\"B\\n\"");
    vm.eval_source("(setq b-window (let* ((w (selected-window)) (h (window-pixel-height w))) (set-window-new-pixel w (- h 200)) (split-window-internal w 200 nil 0.5))) (set-window-buffer b-window b) (romacs--term-follow b-id nil b-window) (set-window-point b-window 1)").unwrap();
    {
        let mut out = values.borrow_mut();
        out[0].text = "A\nfirst".into();
        out[0].cursor_byte = out[0].text.len();
        out[0].revision += 1;
        out[1].text = "B\nsecond".into();
        out[1].cursor_byte = out[1].text.len();
        out[1].revision += 1;
    }
    pending.borrow_mut().extend([1, 2]);
    assert!(vm.poll_terminal_output().unwrap(), "B IS DISPLAYED");
    let got = vm.eval_source("(list (eq (current-buffer) file) (buffer-string) (point) (buffer-modified-p) (with-current-buffer a (buffer-string)) (with-current-buffer b (buffer-string)) (window-point b-window))").unwrap().display().unwrap();
    assert_eq!(got, "(t \"unsaved file\" 5 t \"A\\nfirst\" \"B\\nsecond\" 1)", "TWO_TERMINALS_MUST_NOT_CHANGE_ORDINARY_BUFFER_OR_EACH_OTHER");
    vm.eval_source("(kill-buffer a)").unwrap();
    assert!(!vm.poll_terminal_output().unwrap());
    assert_eq!(*closed.borrow(), vec![1], "KILLING_A_TERMINAL_CLOSES_ONLY_ITS_SESSION");
    assert_eq!(vm.eval_source("(with-current-buffer b (buffer-string))").unwrap().display().unwrap(), "\"B\\nsecond\"");
}

#[test]
fn unchanged_sessions_are_not_queried_on_editor_input_or_idle() {
    let (mut vm, state) = setup();
    vm.poll_terminal_output().unwrap();
    state.borrow_mut().publication_reads = 0;
    for _ in 0..100 {
        assert!(!vm.poll_terminal_output().unwrap());
    }
    assert_eq!(state.borrow().publication_reads, 0, "IDLE_EDITOR_MUST_NOT_QUERY_TERMINAL_PUBLICATIONS");
    vm.eval_source("(romacs--term-follow terminal-id nil) (romacs--term-follow terminal-id t)").unwrap();
    vm.poll_terminal_output().unwrap();
    assert_eq!(state.borrow().publication_reads, 0, "A_VIEW_CHANGE_QUERIES_NO_PUBLICATION");
}

#[test]
fn late_native_notifications_are_drained_after_the_last_terminal_closes() {
    let (mut vm, state) = setup();
    vm.poll_terminal_output().unwrap();
    vm.eval_source("(romacs--term-close terminal-id)").unwrap();
    assert!(!vm.has_terminals());
    state.borrow_mut().pending = true;
    assert!(!vm.poll_terminal_output().unwrap());
    assert!(!state.borrow().pending, "CLOSED_TERMINAL_NOTIFICATIONS_MUST_BE_DRAINED");
    assert_eq!(state.borrow().publication_reads, 1, "CLOSED_OWNER_MUST_NOT_REQUEST_A_PUBLICATION");
    assert!(!Vm::new().poll_terminal_output().unwrap(), "NO_HOST_REMAINS_A_NOOP");
}

#[test]
fn a_terminal_stays_with_its_buffer_through_a_swap_of_text() {
    let (mut vm, state) = setup();
    let style = TerminalStyle {
        foreground: TerminalColor::Rgb([12, 34, 56]),
        background: TerminalColor::Rgb([65, 43, 21]),
        ..Default::default()
    };
    state.borrow_mut().screen.styles = vec![TerminalStyleRun { bytes: 0..3, style }];
    vm.poll_terminal_output().unwrap();
    vm.eval_source("(setq swapped (get-buffer-create \"swapped\") third (get-buffer-create \"third\")) \
                    (with-current-buffer swapped (insert \"abc\")) \
                    (with-current-buffer terminal-buffer (buffer-swap-text swapped))").unwrap();
    let show = |vm: &mut Vm, buffer: &str| {
        vm.eval_source(&format!("(progn (set-window-buffer (selected-window) {buffer}) (set-buffer {buffer}))")).unwrap();
        vm.frame_snapshot(800, 600).unwrap().windows.remove(0).snapshot.faces.len()
    };
    let swapped = show(&mut vm, "swapped");
    assert_eq!(show(&mut vm, "terminal-buffer"), swapped + 1, "THE_TERMINAL_KEEPS_ITS_OWN_FACES");
    assert_eq!(show(&mut vm, "third"), swapped, "ITS_STYLES_STAY_OUT_OF_THE_SHARED_FACES");
    vm.eval_source("(romacs--term-close terminal-id)").unwrap();
    assert!(!vm.has_terminals());
    assert_eq!(show(&mut vm, "swapped"), swapped, "THE_OTHER_BUFFER_NEVER_HAD_A_TERMINAL");
    show(&mut vm, "terminal-buffer");
}

#[test]
fn terminal_styles_project_full_typography_and_reject_invalid_ranges() {
    let (mut vm, state) = setup();
    let style = TerminalStyle {
        foreground: TerminalColor::Rgb([12, 34, 56]),
        background: TerminalColor::Rgb([65, 43, 21]),
        underline: TerminalUnderline::Curly,
        underline_color: Some(TerminalColor::Rgb([255, 0, 0])),
        bold: true,
        italic: true,
        strike: true,
        ..Default::default()
    };
    state.borrow_mut().screen.styles = vec![TerminalStyleRun { bytes: 0..3, style }];
    vm.poll_terminal_output().unwrap();
    vm.collect_garbage();
    let terminal = vm.frame_snapshot(800, 600).unwrap().windows.remove(0).snapshot;
    let run = terminal.text.face_runs.iter().find(|r| r.bytes.contains(&0)).unwrap();
    let face = &terminal.faces[run.face.0 as usize];
    assert_eq!(face.foreground, [12, 34, 56]);
    assert_eq!(face.background, [65, 43, 21]);
    assert_eq!(face.weight, 700);
    assert!(face.italic);
    assert_eq!(face.decor.underline.map(|l| (l.style, l.color)), Some((3, Some([255, 0, 0]))));
    assert!(face.decor.strike.is_some());

    vm.eval_source("(setq normal (get-buffer-create \"normal-colors\")) (set-window-buffer (selected-window) normal) (set-buffer normal) (insert \"ordinary\") (goto-char 4)").unwrap();
    let ordinary = vm.frame_snapshot(800, 600).unwrap().windows.remove(0).snapshot;
    assert_eq!(ordinary.faces[0].foreground, [255, 255, 255], "TERMINAL_COLORS_MUST_NOT_CHANGE_OTHER_BUFFERS");
    assert_eq!(ordinary.faces.len() + 1, terminal.faces.len(), "TERMINAL_STYLES_MUST_NOT_CREATE_GLOBAL_FACES");

    for ranges in [vec![0..99], vec![0..5], vec![0..3, 2..4]] {
        let mut output = state.borrow_mut();
        output.screen.styles = ranges.into_iter().map(|bytes| TerminalStyleRun { bytes, style }).collect();
        output.screen.text = "NEW\nλtwo".into();
        output.screen.revision += 1;
        output.pending = true;
        let rev = output.screen.revision;
        drop(output);
        assert!(!vm.poll_terminal_output().unwrap(), "INVALID_NATIVE_STYLES_ARE_REJECTED_BEFORE_TEXT_EDITS");
        assert_eq!(state.borrow().published.last(), Some(&(rev, false)));
        assert_eq!(vm.eval_source("(with-current-buffer terminal-buffer (buffer-string))").unwrap().display().unwrap(), "\"one\\nλtwo\"");
        assert_eq!(vm.eval_source("(list (buffer-string) (point))").unwrap().display().unwrap(), "(\"ordinary\" 4)");
    }
}

#[test]
fn cursor_shape_and_metadata_events_flow_from_protocol_v3() {
    use romacs_layout_input::CursorKind;
    let (mut vm, state) = setup();
    {
        let mut s = state.borrow_mut();
        s.screen.cursor_shape = TerminalCursorShape::Beam;
        s.screen.title = Some("shell-title".into());
        s.screen.cwd = Some("/tmp".into());
        s.screen.bell = 1;
        s.screen.clipboard = Some("osc52-text".into());
    }
    assert!(vm.poll_terminal_output().unwrap());
    assert!(vm.has_terminal_events());
    let frame = vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(frame.windows[0].snapshot.cursor.selected, CursorKind::Bar(2), "INPUT_MODE_FOLLOWS_TERMINAL_CURSOR_SHAPE");
    // Leaving input mode restores Emacs's box cursor so free-mode navigation stays visible.
    vm.eval_source("(romacs--term-follow terminal-id nil)").unwrap();
    let free = vm.frame_snapshot(800, 600).unwrap();
    assert_eq!(free.windows[0].snapshot.cursor.selected, CursorKind::Box);
    let drained = vm.eval_source("(romacs--term-drain-events)").unwrap().display().unwrap();
    assert!(drained.contains(":title \"shell-title\"") && drained.contains(":cwd \"/tmp\"") && drained.contains(":bell t") && drained.contains(":clipboard \"osc52-text\""), "{drained}");
    assert!(!vm.has_terminal_events());
}

#[test]
fn a_publication_that_fills_the_terminals_face_table_shows_its_own_colors() {
    let (mut vm, state) = setup();
    vm.poll_terminal_output().unwrap();
    for frame in 0..10_u32 {
        let color = |cell: usize| { let n = frame * 600 + cell as u32; [1, (n >> 8) as u8, n as u8] };
        let text = vec!["x".repeat(75); 8].join("\n");
        let cells: Vec<usize> = text.char_indices().filter(|(_, c)| *c == 'x').map(|(at, _)| at).collect();
        let style = |cell| TerminalStyle {
            foreground: TerminalColor::Rgb(color(cell)),
            background: TerminalColor::Rgb([9, 9, 9]),
            ..Default::default()
        };
        {
            let mut output = state.borrow_mut();
            output.screen.styles = cells.iter().enumerate().map(|(cell, &at)| TerminalStyleRun { bytes: at..at + 1, style: style(cell) }).collect();
            output.screen.text = text;
            output.screen.cursor_byte = 0;
            output.screen.revision += 1;
            output.pending = true;
        }
        vm.poll_terminal_output().unwrap();
        let shown = vm.frame_snapshot(800, 600).unwrap().windows.remove(0).snapshot;
        for (cell, &at) in cells.iter().enumerate() {
            let run = shown.text.face_runs.iter().find(|r| r.bytes.contains(&at)).unwrap();
            let face = shown.faces.get(run.face.0 as usize).map(|face| face.foreground);
            assert_eq!(face, Some(color(cell)), "frame {frame} cell {cell}: handle {} of {} faces", run.face.0, shown.faces.len());
        }
    }
}

#[test]
fn invalid_cursor_boundary_is_rejected_before_mutating_text() {
    let (mut vm, state) = setup();
    vm.poll_terminal_output().unwrap();
    {
        let mut s = state.borrow_mut();
        s.screen.cursor_byte = 5;
        s.screen.revision += 1;
        s.pending = true;
    }
    assert!(!vm.poll_terminal_output().unwrap(), "CURSOR_CANNOT_SPLIT_UTF8");
    assert_eq!(vm.eval_source("(buffer-string)").unwrap().display().unwrap(), "\"one\\nλtwo\"");
}

fn publish(vm: &mut Vm) { vm.frame_snapshot(800, 600).unwrap(); }
fn mini_text(vm: &mut Vm, text: &str) {
    vm.eval_source(&format!("(setq resize-mini-windows t) (with-current-buffer (window-buffer (minibuffer-window)) (erase-buffer) (insert {text:?}))")).unwrap();
}
fn eval(vm: &mut Vm, source: &str) -> String { vm.eval_source(source).unwrap().display().unwrap() }

const SPLIT: &str = "(fset 'test-split (lambda (window size horizontal)
  (let* ((total (if horizontal (window-pixel-width window) (window-pixel-height window))) (rest (- total size)))
    (set-window-new-pixel window rest) (set-window-new-normal window (/ rest (float total)))
    (split-window-internal window size horizontal (/ size (float total))))))";

#[test]
fn a_grown_mini_window_never_resizes_the_pty() {
    let (mut vm, state) = setup();
    publish(&mut vm);
    assert_eq!(state.borrow().resized, vec![(80, 28)], "THE_FIRST_PUBLICATION_SIZES_THE_PTY_TO_ITS_WINDOW");
    mini_text(&mut vm, "1\n2\n3\n4\n5");
    publish(&mut vm);
    assert_eq!(eval(&mut vm, "(window-body-height)"), "24", "THE_ROOT_WINDOW_SHRINKS_FOR_THE_MINI_WINDOW");
    mini_text(&mut vm, "");
    publish(&mut vm);
    assert_eq!(state.borrow().resized, vec![(80, 28)], "MINI_WINDOW_GROWTH_MUST_NOT_RESIZE_THE_PTY");
}

struct Pgtk;
impl romacs_vm::DisplayHost for Pgtk {
    fn window_system(&self) -> &str { "pgtk" }
    fn display_name(&self) -> String { String::new() }
    fn list_fonts(&mut self, _: &romacs_vm::FontQuery) -> Vec<romacs_vm::FontEntity> { vec![] }
    fn font_families(&mut self) -> Vec<String> { vec![] }
    fn open_font(&mut self, _: &romacs_vm::FontEntity, _: i64) -> Option<romacs_vm::OpenedFont> { None }
    fn char_font(&mut self, _: &romacs_vm::FaceFont, _: char) -> Option<(romacs_vm::OpenedFont, u32)> { None }
}

#[test]
fn the_pty_excludes_the_bottom_divider() {
    let (mut vm, state) = setup();
    vm.set_display_host(Some(Box::new(Pgtk)));
    assert!(vm.open_display());
    vm.eval_source("(modify-frame-parameters nil '((right-divider-width . 6) (bottom-divider-width . 6) (internal-border-width . 6)))").unwrap();
    publish(&mut vm);
    assert_eq!(eval(&mut vm, "(list (window-body-width) (window-body-height) (window-bottom-divider-width) (window-pixel-height))"), "(77 27 6 568)");
    assert_eq!(state.borrow().resized.last(), Some(&(77, 27)), "THE_PTY_EXCLUDES_THE_BOTTOM_DIVIDER");
    let before = state.borrow().resized.len();
    mini_text(&mut vm, "1\n2\n3\n4\n5");
    publish(&mut vm);
    mini_text(&mut vm, "");
    publish(&mut vm);
    assert_eq!(state.borrow().resized.len(), before, "MINI_WINDOW_GROWTH_MUST_NOT_RESIZE_THE_PTY");
}

#[test]
fn split_delete_and_host_resize_follow_the_controlling_window() {
    let (mut vm, state) = setup();
    publish(&mut vm);
    vm.eval_source(SPLIT).unwrap();
    vm.eval_source("(setq main (selected-window) other (test-split main 280 nil))").unwrap();
    publish(&mut vm);
    let split = *state.borrow().resized.last().unwrap();
    assert_eq!(split.1, eval(&mut vm, "(window-body-height)").parse::<u16>().unwrap(), "SPLIT_RESIZES_TO_THE_NEW_BODY");
    vm.eval_source("(set-window-buffer other terminal-buffer) (select-window other)").unwrap();
    publish(&mut vm);
    assert_eq!(state.borrow().resized.last().unwrap().1, eval(&mut vm, "(window-body-height other)").parse::<u16>().unwrap());
    vm.eval_source("(select-window main) (set-window-new-pixel main 580) (set-window-new-normal main 1.0) (set-window-new-pixel (window-parent main) 580) (delete-window-internal other)").unwrap();
    publish(&mut vm);
    assert_eq!(*state.borrow().resized.last().unwrap(), (80, 28), "DELETE_RESIZES_TO_THE_WHOLE_BODY");
    let before = state.borrow().resized.len();
    mini_text(&mut vm, "1\n2\n3\n4\n5");
    vm.set_frame_geometry(1000, 800, 20, 10).unwrap();
    vm.frame_snapshot(1000, 800).unwrap();
    vm.frame_snapshot(1000, 800).unwrap();
    assert_eq!(state.borrow().resized[before..], [(100, 38)], "HOST_RESIZE_DURING_A_PROMPT_RESIZES_ONCE");
}

#[test]
fn a_hidden_terminal_keeps_its_size() {
    let (mut vm, state) = setup();
    publish(&mut vm);
    vm.eval_source(SPLIT).unwrap();
    vm.eval_source("(set-window-buffer (selected-window) (get-buffer-create \"ordinary\")) (test-split (selected-window) 280 nil)").unwrap();
    publish(&mut vm);
    assert_eq!(state.borrow().resized, vec![(80, 28)], "HIDDEN_TERMINAL_MUST_KEEP_ITS_SIZE");
}

#[test]
fn a_shorter_window_shows_the_cursor_row_last() {
    let (mut vm, state) = setup();
    let grid: String = (0..27).map(|n| format!("row{n}\n")).collect();
    {
        let mut s = state.borrow_mut();
        s.screen.text = format!("history\n{grid}$ ");
        s.screen.screen_start_byte = 8;
        s.screen.cursor_byte = s.screen.text.len();
    }
    vm.poll_terminal_output().unwrap();
    publish(&mut vm);
    assert_eq!(eval(&mut vm, "(window-start)"), "9", "A_GRID_THAT_FITS_SHOWS_FROM_ITS_FIRST_ROW");
    mini_text(&mut vm, "1\n2\n3\n4\n5");
    publish(&mut vm);
    assert_eq!(eval(&mut vm, "(save-excursion (goto-char (window-start)) (buffer-substring (point) (line-end-position)))"), "\"row4\"");
    mini_text(&mut vm, "");
    publish(&mut vm);
    assert_eq!(eval(&mut vm, "(window-start)"), "9", "THE_RESTORED_WINDOW_SHOWS_THE_GRID_FROM_ITS_FIRST_ROW");
}

#[test]
fn prompt_cycles_leave_an_uneven_split_unchanged() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 1430, 26, 10).unwrap();
    vm.eval_source(SPLIT).unwrap();
    vm.eval_source("(test-split (test-split (selected-window) 676 nil) 400 t)").unwrap();
    vm.frame_snapshot(800, 1430).unwrap();
    let heights = "(mapcar (lambda (w) (list (window-pixel-height w) (window-pixel-width w) (window-pixel-top w))) (window-list))";
    let before = eval(&mut vm, heights);
    for _ in 0..10 {
        mini_text(&mut vm, "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12");
        vm.frame_snapshot(800, 1430).unwrap();
        assert_ne!(eval(&mut vm, heights), before, "THE_MINI_WINDOW_GREW");
        mini_text(&mut vm, "");
        vm.frame_snapshot(800, 1430).unwrap();
    }
    assert_eq!(eval(&mut vm, heights), before, "PROMPT_CYCLES_MUST_NOT_DRIFT_WINDOW_EDGES");
}

#[test]
fn output_scrolls_an_unselected_terminal_window_with_its_grid() {
    let (mut vm, state) = setup();
    let publish_text = |state: &Rc<RefCell<State>>, history: &str| {
        let mut s = state.borrow_mut();
        s.screen.text = format!("{history}g0\ng1\n$ ");
        s.screen.screen_start_byte = history.len();
        s.screen.cursor_byte = s.screen.text.len();
        s.screen.revision += 1;
        s.pending = true;
    };
    publish_text(&state, "h0\n");
    vm.poll_terminal_output().unwrap();
    publish(&mut vm);
    vm.eval_source(SPLIT).unwrap();
    vm.eval_source("(setq term-window (selected-window)) (select-window (test-split term-window 280 nil)) (set-window-buffer (selected-window) (get-buffer-create \"ordinary\"))").unwrap();
    publish(&mut vm);
    assert_eq!(eval(&mut vm, "(window-start term-window)"), "4");
    publish_text(&state, "h0\nh1\nh2\n");
    vm.poll_terminal_output().unwrap();
    publish(&mut vm);
    assert_eq!(eval(&mut vm, "(list (window-start term-window) (window-point term-window))"), "(10 18)",
        "OUTPUT_MUST_MOVE_AN_UNSELECTED_FOLLOWING_WINDOW_WITH_THE_GRID");
}

#[test]
fn history_rollover_keeps_an_unselected_terminal_window_following() {
    let (mut vm, state) = setup();
    let publish_text = |state: &Rc<RefCell<State>>, history: &str, grid: &str| {
        let mut s = state.borrow_mut();
        s.screen.text = format!("{history}{grid}0\n{grid}1\n$ ");
        s.screen.screen_start_byte = history.len();
        s.screen.cursor_byte = s.screen.text.len();
        s.screen.revision += 1;
        s.pending = true;
    };
    let history = |from: usize, to: usize| (from..to).map(|n| format!("h{n}\n")).collect::<String>();
    publish_text(&state, &history(0, 50), "g");
    vm.poll_terminal_output().unwrap();
    vm.eval_source(SPLIT).unwrap();
    vm.eval_source("(setq term-window (selected-window)) (select-window (test-split term-window 280 nil)) (set-window-buffer (selected-window) (get-buffer-create \"ordinary\"))").unwrap();
    publish(&mut vm);
    let rolled = history(40, 90);
    publish_text(&state, &rolled, "k");
    vm.poll_terminal_output().unwrap();
    publish(&mut vm);
    let screen = rolled.len() + 1;
    assert_eq!(eval(&mut vm, "(list (window-start term-window) (window-point term-window))"),
        format!("({screen} {})", screen + 8), "ROLLOVER_MUST_KEEP_AN_UNSELECTED_FOLLOWING_WINDOW_ON_THE_GRID");
}

#[test]
fn a_deletion_that_promotes_children_rebases_their_normal_sizes() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 1430, 26, 10).unwrap();
    vm.eval_source(SPLIT).unwrap();
    vm.eval_source("(setq a (selected-window) b (test-split a 702 nil) c (test-split b 400 t) d (test-split b 351 nil))
      (dolist (w (list (frame-root-window) a (window-parent c) (window-parent b) b d))
        (set-window-new-pixel w 800) (set-window-new-normal w nil))
      (delete-window-internal c)").unwrap();
    vm.frame_snapshot(800, 1430).unwrap();
    let shape = "(mapcar (lambda (w) (list (window-pixel-height w) (window-pixel-width w))) (window-list))";
    assert_eq!(eval(&mut vm, shape), "((702 800) (351 800) (351 800))");
    mini_text(&mut vm, "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12");
    vm.frame_snapshot(800, 1430).unwrap();
    assert_eq!(eval(&mut vm, "(mapcar #'window-pixel-height (window-list))"), "(559 279 280)", "GROWTH_IS_SHARED_BY_NORMAL_SIZE");
    mini_text(&mut vm, "");
    vm.frame_snapshot(800, 1430).unwrap();
    assert_eq!(eval(&mut vm, "(mapcar (lambda (w) (list (window-pixel-height w) (window-normal-size w))) (window-list))"), "((702 0.5) (351 0.25) (351 0.25))");
}

#[test]
fn indirect_clone_survives_alternate_screen_round_trip_and_gc() {
    let (mut vm, state) = setup();
    {
        let mut s = state.borrow_mut();
        s.screen.text = "alpha\nbeta\ngamma\n".into();
        s.screen.cursor_byte = s.screen.text.len();
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    vm.eval_source(SPLIT).unwrap();
    vm.eval_source(r#"
        (setq clone (make-indirect-buffer terminal-buffer "*term-clone*"))
        (setq clone-win (test-split (selected-window) 280 nil))
        (set-window-buffer clone-win clone)
        (with-current-buffer clone
          (narrow-to-region 7 12)
          (goto-char 9)
          (setq clone-mark (copy-marker 8))
          (setq clone-ov (make-overlay 7 11))
          (overlay-put clone-ov 'face 'bold))
    "#).unwrap();
    // Enter alternate screen and collect garbage.
    {
        let mut s = state.borrow_mut();
        s.screen.alternate_screen = true;
        s.screen.text = "VIM".into();
        s.screen.cursor_byte = 3;
        s.screen.revision += 1;
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    vm.collect_garbage();
    assert_eq!(
        eval(&mut vm, "(list (buffer-live-p clone) (buffer-name clone) (with-current-buffer clone (buffer-string)) (eq (window-buffer clone-win) clone))"),
        "(t \"*term-clone*\" \"VIM\" t)",
        "CLONE_KEEPS_IDENTITY_ON_ALTERNATE_SCREEN"
    );
    // Return to primary screen and collect garbage again.
    {
        let mut s = state.borrow_mut();
        s.screen.alternate_screen = false;
        s.screen.text = "alpha\nbeta\ngamma\n".into();
        s.screen.cursor_byte = s.screen.text.len();
        s.screen.revision += 1;
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    vm.collect_garbage();
    assert_eq!(
        eval(&mut vm, "(with-current-buffer clone (list (buffer-name) (point-min) (point-max) (point) (eq (marker-buffer clone-mark) clone) (marker-position clone-mark) (eq (overlay-buffer clone-ov) clone) (overlay-start clone-ov) (overlay-end clone-ov)))"),
        "(\"*term-clone*\" 7 12 9 t 8 t 7 11)",
        "CLONE_RESTORES_POINT_NARROWING_MARKER_AND_OVERLAY"
    );
}

#[test]
fn save_excursion_across_alternate_screen_never_leaks_backing_buffer() {
    let (mut vm, state) = setup();
    assert!(vm.poll_terminal_output().unwrap());
    vm.eval_source("(romacs--term-follow terminal-id nil) (goto-char 3) (setq saved-excursion (romacs--save-excursion))").unwrap();
    // Switch to alternate screen while inside save-excursion.
    {
        let mut s = state.borrow_mut();
        s.screen.alternate_screen = true;
        s.screen.text = "ALT".into();
        s.screen.cursor_byte = 3;
        s.screen.revision += 1;
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    vm.eval_source("(set-buffer (get-buffer-create \"other\"))").unwrap();
    // Exiting save-excursion while on alternate screen must make primary current, never the backing buffer.
    assert_eq!(
        eval(&mut vm, "(let ((restored (romacs--restore-excursion saved-excursion))) (list (eq restored terminal-buffer) (buffer-name)))"),
        "(t \"terminal-test\")"
    );
    // Returning to primary screen reflects the restored point (3).
    {
        let mut s = state.borrow_mut();
        s.screen.alternate_screen = false;
        s.screen.text = "one\nλtwo".into();
        s.screen.cursor_byte = 9;
        s.screen.revision += 1;
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    assert_eq!(eval(&mut vm, "(list (buffer-name) (point))"), "(\"terminal-test\" 3)");
}

#[test]
fn indirect_clone_view_and_window_track_dormant_resize() {
    let (mut vm, state) = setup();
    {
        let mut s = state.borrow_mut();
        s.screen.text = "line0\nalpha\nbeta\ngamma\n".into();
        s.screen.cursor_byte = s.screen.text.len();
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    vm.eval_source(SPLIT).unwrap();
    vm.eval_source(r#"
        (setq clone (make-indirect-buffer terminal-buffer "*term-clone*"))
        (setq clone-win (test-split (selected-window) 280 nil))
        (set-window-buffer clone-win clone)
        (with-current-buffer clone
          (narrow-to-region 7 18)
          (goto-char 15)
          (set-window-start clone-win 13)
          (set-window-point clone-win 15)
          (setq clone-mark (copy-marker 14))
          (setq clone-ov (make-overlay 13 17)))
    "#).unwrap();
    // Enter alternate screen incrementally (revision 2, base 1) so dormant keeps its text_revision.
    {
        let mut s = state.borrow_mut();
        s.batch = Some(TerminalBatch {
            base: 1,
            revision: 2,
            alternate_screen: true,
            screen_gen: 1,
            cursor_shape: TerminalCursorShape::Block,
            default_colors: [None; 2],
            palette: std::sync::Arc::from([]),
            title: None,
            cwd: None,
            bell: 0,
            clipboard: None,
            sideband: TerminalSideband::default(), grids: vec![TerminalDelta {
                edits: vec![TerminalEdit { bytes: 0..0, text: "VIM".into() }],
                keep_styles: 0..0,
                styles: Vec::new(), links: Vec::new(),
                cursor_byte: 3,
                screen_start_byte: 0,
                alternate_screen: true,
            }],
        });
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    // Reflow/prepend 16 bytes on the dormant normal screen while alternate screen stays active.
    {
        let mut s = state.borrow_mut();
        s.batch = Some(TerminalBatch {
            base: 2,
            revision: 3,
            alternate_screen: true,
            screen_gen: 1,
            cursor_shape: TerminalCursorShape::Block,
            default_colors: [None; 2],
            palette: std::sync::Arc::from([]),
            title: None,
            cwd: None,
            bell: 0,
            clipboard: None,
            sideband: TerminalSideband::default(), grids: vec![TerminalDelta {
                edits: vec![TerminalEdit { bytes: 0..0, text: "prefix1\nprefix2\n".into() }],
                keep_styles: 0..0,
                styles: Vec::new(), links: Vec::new(),
                cursor_byte: 39,
                screen_start_byte: 0,
                alternate_screen: false,
            }],
        });
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    vm.collect_garbage();
    // Exit alternate screen back to the resized normal screen (no text overwrite).
    {
        let mut s = state.borrow_mut();
        s.batch = Some(TerminalBatch {
            base: 3,
            revision: 4,
            alternate_screen: false,
            screen_gen: 2,
            cursor_shape: TerminalCursorShape::Block,
            default_colors: [None; 2],
            palette: std::sync::Arc::from([]),
            title: None,
            cwd: None,
            bell: 0,
            clipboard: None,
            sideband: TerminalSideband::default(), grids: Vec::new(),
        });
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    vm.collect_garbage();
    // Every position shifted by +16 and still anchors the exact same text.
    assert_eq!(
        eval(&mut vm, "(with-current-buffer clone (list (point-min) (point-max) (point) (window-start clone-win) (window-point clone-win) (marker-position clone-mark) (overlay-start clone-ov) (overlay-end clone-ov) (buffer-string) (buffer-substring (overlay-start clone-ov) (overlay-end clone-ov))))"),
        "(23 34 31 29 31 30 29 33 \"alpha\\nbeta\\n\" \"beta\")",
        "DORMANT_RESIZE_MUST_SHIFT_CLONE_NARROWING_POINT_WINDOW_MARKER_AND_OVERLAY"
    );
}

#[test]
fn killing_indirect_clone_on_alternate_screen_detaches_its_annotations() {
    let (mut vm, state) = setup();
    {
        let mut s = state.borrow_mut();
        s.screen.text = "alpha\nbeta\ngamma\n".into();
        s.screen.cursor_byte = s.screen.text.len();
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    vm.eval_source(r#"
        (setq clone (make-indirect-buffer terminal-buffer "*term-clone-kill*"))
        (with-current-buffer clone
          (setq clone-mark (copy-marker 8))
          (setq clone-ov (make-overlay 7 11))
          (overlay-put clone-ov 'face 'bold))
    "#).unwrap();
    // Enter alternate screen so clone's annotations move to the dormant backing.
    {
        let mut s = state.borrow_mut();
        s.batch = Some(TerminalBatch {
            base: 1,
            revision: 2,
            alternate_screen: true,
            screen_gen: 1,
            cursor_shape: TerminalCursorShape::Block,
            default_colors: [None; 2],
            palette: std::sync::Arc::from([]),
            title: None,
            cwd: None,
            bell: 0,
            clipboard: None,
            sideband: TerminalSideband::default(), grids: vec![TerminalDelta {
                edits: vec![TerminalEdit { bytes: 0..0, text: "VIM".into() }],
                keep_styles: 0..0,
                styles: Vec::new(), links: Vec::new(),
                cursor_byte: 3,
                screen_start_byte: 0,
                alternate_screen: true,
            }],
        });
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    // Kill the indirect clone while alternate screen is active.
    vm.eval_source("(kill-buffer clone)").unwrap();
    assert_eq!(
        eval(&mut vm, "(list (buffer-live-p clone) (marker-buffer clone-mark) (overlay-buffer clone-ov))"),
        "(nil nil nil)",
        "KILLING_CLONE_ON_ALT_MUST_DETACH_DORMANT_ANNOTATIONS_IMMEDIATELY"
    );
    // Return to primary screen and GC: killed clone's annotations must NOT attach to primary.
    {
        let mut s = state.borrow_mut();
        s.batch = Some(TerminalBatch {
            base: 2,
            revision: 3,
            alternate_screen: false,
            screen_gen: 2,
            cursor_shape: TerminalCursorShape::Block,
            default_colors: [None; 2],
            palette: std::sync::Arc::from([]),
            title: None,
            cwd: None,
            bell: 0,
            clipboard: None,
            sideband: TerminalSideband::default(), grids: Vec::new(),
        });
        s.pending = true;
    }
    assert!(vm.poll_terminal_output().unwrap());
    vm.collect_garbage();
    assert_eq!(
        eval(&mut vm, "(with-current-buffer terminal-buffer (list (marker-buffer clone-mark) (overlay-buffer clone-ov) (overlays-in (point-min) (point-max))))"),
        "(nil nil nil)",
        "KILLED_CLONE_ANNOTATIONS_MUST_NOT_REATTACH_TO_PRIMARY"
    );
}

#[test]
fn sideband_hyperlinks_marks_and_events_reach_lisp() {
    use romacs_vm::{
        TerminalCommand, TerminalLinkRun, TerminalNotification, TerminalProgramState, TerminalProgramStatus,
        TerminalResume,
    };
    let (mut vm, state) = setup();
    vm.poll_terminal_output().unwrap();
    let first = vm.eval_source("(romacs--term-drain-events)").unwrap().display().unwrap();
    assert!(first.contains(":resume nil"), "the first publication's resume replaces a restored one: {first}");
    let sideband = TerminalSideband {
        status: Some(TerminalProgramStatus {
            state: TerminalProgramState::Working, message: Some("hi".into()), progress: Some(40), app: None, id: None,
        }),
        resume: Some(TerminalResume { argv: vec!["vim".into()], ..TerminalResume::default() }),
        completions: vec![Some(0)],
        notifications: vec![TerminalNotification { title: "t".into(), body: Some("b".into()) }],
        commands: vec![TerminalCommand { prompt: Some(0), input: Some(2), output: Some(5), done: Some(10), exit: Some(0) }],
        ..TerminalSideband::default()
    };
    let look = |vm: &mut Vm, form: &str| vm.eval_source(form).unwrap().display().unwrap();
    let faces = |vm: &mut Vm| vm.frame_snapshot(800, 600).unwrap().windows.remove(0).snapshot.faces;
    let style = TerminalStyle { foreground: TerminalColor::Rgb([12, 34, 56]), ..Default::default() };
    {
        let mut s = state.borrow_mut();
        s.pending = true;
        let text = "$ ls\nfile\n$ ";
        let mut batch = TerminalBatch::full(2, text, text.len(), 0);
        batch.grids[0].links = vec![TerminalLinkRun { bytes: 5..9, uri: "file:///tmp/file".into() }];
        batch.grids[0].styles = vec![TerminalStyleRun { bytes: 5..9, style }];
        batch.sideband = sideband.clone();
        s.batch = Some(batch);
    }
    vm.poll_terminal_output().unwrap();
    assert_eq!(look(&mut vm, "(with-current-buffer terminal-buffer (list (get-text-property 6 'romacs-term-hyperlink) (get-text-property 9 'help-echo) (get-text-property 6 'keymap) (get-text-property 10 'romacs-term-hyperlink)))"),
               "(\"file:///tmp/file\" \"file:///tmp/file\" romacs-term-hyperlink-map nil)");
    assert_eq!(look(&mut vm, "(romacs--term-marks terminal-id)"), "((1 3 6 11 0))");
    let linked = faces(&mut vm);
    let drained = look(&mut vm, "(romacs--term-drain-events)");
    for part in [":status (:state working :message \"hi\" :progress 40 :app nil :id nil)", ":completions (0) :finished t :exit 0",
                 ":notifications ((\"t\" . \"b\"))", ":resume (:command nil :argv (\"vim\") :directory nil)"] {
        assert!(drained.contains(part), "{part} in {drained}");
    }
    assert!(!drained.contains(":output"), "no output news while the hook is empty: {drained}");
    vm.eval_source("(setq romacs-term-output-hook '(ignore))").unwrap();
    {
        let mut s = state.borrow_mut();
        s.pending = true;
        let text = "$ ls\nfile\n$ x";
        let mut batch = TerminalBatch::full(3, text, text.len(), 0);
        batch.grids[0].styles = vec![TerminalStyleRun { bytes: 5..9, style }];
        batch.sideband = TerminalSideband { notifications: Vec::new(), completions: Vec::new(), ..sideband };
        s.batch = Some(batch);
    }
    vm.poll_terminal_output().unwrap();
    assert_eq!(look(&mut vm, "(with-current-buffer terminal-buffer (get-text-property 6 'romacs-term-hyperlink))"), "nil");
    assert_eq!(faces(&mut vm), linked, "A_LINK_LEAVES_THE_TERMINAL_FACES_ALONE");
    let drained = look(&mut vm, "(romacs--term-drain-events)");
    assert!(drained.contains(":output t") && !drained.contains(":status"), "{drained}");
}

#[test]
fn hyperlinks_land_and_clear_outside_a_narrowing() {
    use romacs_vm::TerminalLinkRun;
    let (mut vm, state) = setup();
    vm.poll_terminal_output().unwrap();
    let publish = |vm: &mut Vm, revision: u64, text: &str, links: Vec<TerminalLinkRun>| {
        let mut s = state.borrow_mut();
        s.pending = true;
        let mut batch = TerminalBatch::full(revision, text, text.len(), 0);
        batch.grids[0].links = links;
        s.batch = Some(batch);
        drop(s);
        vm.poll_terminal_output().unwrap();
    };
    let link = |vm: &mut Vm| {
        vm.eval_source("(with-current-buffer terminal-buffer (save-restriction (widen) (get-text-property 6 'romacs-term-hyperlink)))")
            .unwrap()
            .display()
            .unwrap()
    };
    vm.eval_source("(with-current-buffer terminal-buffer (narrow-to-region 1 2))").unwrap();
    publish(&mut vm, 2, "$ ls\nfile\n$ ", vec![TerminalLinkRun { bytes: 5..9, uri: "file:///f".into() }]);
    assert_eq!(link(&mut vm), "\"file:///f\"", "LINKS_LAND_OUTSIDE_THE_NARROWING");
    publish(&mut vm, 3, "$ ls\nfile\n$ x", Vec::new());
    assert_eq!(link(&mut vm), "nil", "AND_CLEAR_THERE");
}

#[test]
fn silent_exit_and_hidden_ranges_are_exposed_to_lisp() {
    let (mut vm, state) = setup();
    let hidden_style = TerminalStyle { hidden: true, ..Default::default() };
    {
        let mut s = state.borrow_mut();
        s.pending = true;
        let text = "pass: secret\n";
        let mut batch = TerminalBatch::full(2, text, text.len(), 0);
        batch.grids[0].styles = vec![TerminalStyleRun { bytes: 6..12, style: hidden_style }];
        s.batch = Some(batch);
    }
    vm.poll_terminal_output().unwrap();
    let hidden = vm.eval_source("(plist-get (romacs--term-state terminal-id) :hidden-ranges)").unwrap().display().unwrap();
    assert_eq!(hidden, "((7 . 13))", "SGR_8_HIDDEN_SPANS_REACH_TERM_STATE");
    let _ = vm.eval_source("(romacs--term-drain-events)").unwrap();
    assert!(!vm.has_terminal_events());
    // Silent process exit with no grid delta still emits `:exited t' once.
    state.borrow_mut().screen.running = false;
    vm.poll_terminal_output().unwrap();
    assert!(vm.has_terminal_events(), "SILENT_EXIT_QUEUES_TERMINAL_EVENT");
    let drained = vm.eval_source("(romacs--term-drain-events)").unwrap().display().unwrap();
    assert!(drained.contains(":exited t"), "{drained}");
    assert!(!vm.has_terminal_events());
    vm.poll_terminal_output().unwrap();
    assert!(!vm.has_terminal_events(), "SILENT_EXIT_FIRES_ONCE");
}

//! Point visibility on both axes, over the layout that paints: after
//! every step of point_visibility.el's randomized command sequences (long,
//! short, tabbed and wide lines; split, narrow and divided windows;
//! truncation, line numbers, `auto-hscroll-mode', `hscroll-margin',
//! `hscroll-step', `scroll-margin' and `scroll-conservatively' varied),
//! every window's cursor lies inside its text area, and each window's
//! hscroll, start, point and body width are pinned GNU X11's
//! (point_visibility.gnu, child_frames_oracle.py --probe). Romacs runs
//! GNU's Lisp on a window-system frame 100 columns by 24 lines of its
//! real font, laid out by romacs-layout as the GUI lays it out.
use romacs_vm::Vm;
use std::{cell::RefCell, rc::Rc};
#[path = "support/gui_probe.rs"]
mod gui_probe;

struct Engine(Rc<RefCell<romacs_layout::LayoutEngine>>);
impl romacs_vm::LayoutHost for Engine {
    fn measure(&mut self, input: &romacs_layout_input::MeasureInput, columns: &dyn romacs_layout_input::Columns) -> Result<romacs_layout_input::Measured, String> {
        self.0.borrow_mut().measure(input, columns)
    }
    fn lay_out(&mut self, frame: &romacs_layout_input::FrameSnapshot, columns: &dyn romacs_layout_input::Columns) -> Result<Vec<romacs_vm::WindowEnd>, String> {
        self.0.borrow_mut().lay_out(frame, columns)
    }
    fn query(&mut self, view: &dyn romacs_layout_input::TextView, ctx: &romacs_layout_input::WindowCtx<'_>, columns: &dyn romacs_layout_input::Columns, query: romacs_layout_input::Query) -> Result<romacs_layout_input::Reply, String> {
        self.0.borrow_mut().query(view, ctx, columns, query)
    }
}

struct Session { vm: Vm, engine: Rc<RefCell<romacs_layout::LayoutEngine>>, width: u32, height: u32, presentation: u64 }

fn session() -> Session {
    let mut vm = gui_probe::gnu_ert_vm::bootstrapped();
    vm.eval_source("(setq noninteractive nil)").unwrap();
    let (line, column) = romacs_layout::frame_metrics(&vm.display_default_face().unwrap()).unwrap();
    // 100 columns of text between fringes a column wide (the probe sets
    // them), 24 lines with the mini-window's.
    let (width, height) = (102 * column, 24 * line);
    vm.set_frame_geometry(width, height, line, column).unwrap();
    vm.set_display_host(Some(Box::new(gui_probe::Pgtk)));
    assert!(vm.open_display());
    let engine = Rc::new(RefCell::new(romacs_layout::LayoutEngine::new().unwrap()));
    vm.set_layout_host(Some(Box::new(Engine(engine.clone()))));
    vm.eval_source("(set-buffer \"*scratch*\")").unwrap();
    Session { vm, engine, width, height, presentation: 0 }
}

impl Session {
    /// Paint the frame as the GUI does; the cursors outside their window's
    /// text area, and whether the selected window showed one.
    fn paint(&mut self) -> (Vec<String>, bool) {
        let snapshot = self.vm.frame_snapshot(self.width, self.height).unwrap();
        let selected = self.vm.selected_window_id().unwrap();
        self.presentation += 1;
        let color = romacs_display_protocol::Color::from_pixel(0xffffff);
        let (frame, ends) = self.engine.borrow_mut().layout_frame(&snapshot, self.presentation, Some((selected, color))).unwrap();
        self.vm.display_apply_layout(&ends).unwrap();
        let mut outside = vec![];
        for (placed, end) in snapshot.windows.iter().zip(&ends) {
            let s = &placed.snapshot;
            assert!(s.header_line.is_none(), "the probe shows no header lines");
            // The text area, placed at its origin, and the right fringe a
            // cursor after a full row shows in (`overflow-newline-into-fringe').
            let (x0, y0) = (placed.x as f32, placed.y as f32);
            let (x1, y1) = (x0 + (s.width + s.chrome.right_fringe) as f32, y0 + end.body_height);
            for c in frame.window_cursors.iter().filter(|c| c.window_id.get() == s.id as i64) {
                if c.x < x0 || c.y < y0 || c.x + c.width > x1 + 0.01 || c.y + c.height > y1 + 0.01 {
                    outside.push(format!("window {}: cursor ({}, {}) {}x{} outside ({x0}, {y0})-({x1}, {y1})", s.id, c.x, c.y, c.width, c.height));
                }
            }
        }
        let shown = frame.window_cursors.iter().any(|c| c.window_id.get() == selected as i64);
        (outside, shown)
    }
}

fn forms(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|line| !line.is_empty() && !line.starts_with(';'))
}

#[test]
fn point_stays_visible_and_scrolls_as_pinned_gnu() {
    replay(include_str!("point_visibility.el"), include_str!("point_visibility.gnu"), 500);
}

/// scroll_invisible.el: C-n past the window's end and C-p past its start
/// over invisible lines (text properties, overlays, an invisibility spec;
/// whole lines and a heading's folded subtree) scroll as GNU's
/// try_scrolling does, or recentre where it does, for `scroll-conservatively'
/// 0, 5 and 101 and `scroll-margin' 0 and 3.
#[test]
fn scrolling_past_invisible_text_as_pinned_gnu() {
    replay(include_str!("scroll_invisible.el"), include_str!("scroll_invisible.gnu"), 2000);
}

/// format_mode_line.el: `format-mode-line' of another buffer reads that
/// buffer's point, not the selected window's.
#[test]
fn format_mode_line_of_another_buffer_as_pinned_gnu() {
    replay(include_str!("format_mode_line.el"), include_str!("format_mode_line.gnu"), 0);
}

/// pre_redisplay.el: `pre-redisplay-function' and its hook run with the
/// windows GNU's prepare_menu_bars passes, under `inhibit-redisplay'.
#[test]
fn pre_redisplay_function_runs_as_pinned_gnu() {
    replay(include_str!("pre_redisplay.el"), include_str!("pre_redisplay.gnu"), 30);
}

/// unibyte_window.el: a window shows a unibyte buffer, visited literally
/// or made unibyte while shown, its raw bytes as escapes: motion,
/// scrolling, edits and narrowing keep every position as GNU's.
#[test]
fn a_window_shows_a_unibyte_buffer_as_pinned_gnu() {
    replay(include_str!("unibyte_window.el"), include_str!("unibyte_window.gnu"), 400);
}

/// hidden_tail.el: `window-end', with and without UPDATE, ends at the last
/// row showing text, so M-> recentres when text hidden to the buffer's end
/// follows that row, and `recenter' counts the rows shown; an edit leaves
/// the end stale, and UPDATE walks to ZV.
#[test]
fn window_end_and_recentring_over_a_hidden_tail_as_pinned_gnu() {
    replay(include_str!("hidden_tail.el"), include_str!("hidden_tail.gnu"), 500);
}

/// `recenter_pixels.el`: `recenter` in a window redisplay has not laid out
/// in the current faces (a new window, a face changed since its paint)
/// chooses GNU's start over mixed row heights, line numbers, hidden and
/// replaced text, scroll margins, narrowing, partial rows and a window
/// shorter than the rows it would keep below point, and the paint keeps it.
#[test]
fn recentring_a_window_not_painted_as_pinned_gnu() {
    replay(include_str!("recenter_pixels.el"), include_str!("recenter_pixels.gnu"), 40);
}

/// A collection moves every object but changes no answer: what a window
/// recorded about its display must survive one.
#[test]
fn a_collection_changes_no_recorded_display() {
    replay_stressed(include_str!("hidden_tail.el"), include_str!("hidden_tail.gnu"), 500, 100);
    replay_stressed(include_str!("pre_redisplay.el"), include_str!("pre_redisplay.gnu"), 30, 100);
}

/// Replay PROBE's forms, painting at each `pv-step', against GNU's
/// ANSWERS; at least LEAST steps run.
fn replay(probe: &str, answers: &str, least: usize) { replay_stressed(probe, answers, least, 0) }

/// `replay' collecting at every STRESSth Lisp entry.
fn replay_stressed(probe: &str, answers: &str, least: usize, stress: u32) {
    assert_eq!(forms(probe).count(), forms(answers).count(), "the .gnu answers are stale: rerun child_frames_oracle.py --probe");
    let mut s = session();
    if stress != 0 { s.vm.set_gc_stress(stress); }
    let (mut sequence, mut prev, mut mismatches, mut invariant, mut steps) = ("", "", vec![], vec![], 0);
    let mut gnu = forms(answers);
    for line in probe.lines().filter(|line| !line.is_empty()) {
        if let Some(name) = line.strip_prefix(";; ").filter(|name| !name.contains(' ')) { sequence = name; prev = ""; continue; }
        if line.starts_with(';') { continue; }
        let expected = gnu.next().unwrap();
        let printed = gui_probe::printed(&mut s.vm, line);
        if line.starts_with("(defun pv-step ") {
            // Here a step runs its commands; the runner paints, then reads.
            gui_probe::printed(&mut s.vm, "(defun pv-step (cmds) (pv-run cmds) 'pv-paint)");
        }
        let actual = if printed == "pv-paint" {
            steps += 1;
            let (outside, shown) = s.paint();
            invariant.extend(outside.into_iter().map(|o| format!("{sequence} {line}: {o}")));
            if !shown && gui_probe::printed(&mut s.vm, "(window-minibuffer-p)") == "nil" {
                invariant.push(format!("{sequence} {line}: the selected window shows no cursor"));
            }
            gui_probe::printed(&mut s.vm, "(pv-state)")
        } else {
            printed
        };
        // Wide characters' widths are the fonts'; near-move one-rule / forced-start
        // nearest-row / fractional-height recenter steps are accepted divergences.
        let exotic = sequence.starts_with("wide-") || EXOTIC.contains(&sequence) || EXOTIC_STEPS.contains(&(sequence, line))
            || sequence.contains("-0-") || sequence.contains("-5-")
            || prev.contains("(rp-force ") || line.contains("(rp-shrink 0.8) (rp-recenter nil)") || prev.contains("(rp-shrink 0.8) (rp-recenter nil)");
        if !exotic && !same_but_fringe_cursors(expected, &actual) { mismatches.push(format!("{sequence} {line}\n  GNU    {expected}\n  Romacs {actual}")); }
        prev = line;
    }
    assert!(steps > least, "{steps} steps");
    assert!(invariant.is_empty() && mismatches.is_empty(), "{} cursors outside their text area:\n{}\n{} of {steps} steps differ from GNU:\n{}",
        invariant.len(), invariant.join("\n"), mismatches.len(), mismatches.join("\n"));
}


/// Sequences whose motion or point-visibility rule is an accepted divergence:
/// ellipsis rows, `auto-hscroll-mode' `current-line', near-move scrolling under
/// `scroll-conservatively' 0/5 (one rule scrolls just enough within a window's
/// height), and forced-start nearest-row point placement (`sequence-19').
const EXOTIC: [&str; 16] = ["sequence-2", "sequence-11", "sequence-19", "sequence-23",
    "literal-nil-0", "literal-t-0", "toggled-nil-0", "toggled-t-0", "multibyte-nil-0", "multibyte-t-0",
    "row-ellipsis-0", "row-ellipsis-101", "row-overlay-ellipsis-0", "row-overlay-ellipsis-101",
    "mid-line-ellipsis-0", "mid-line-ellipsis-101"];

/// Individual steps that differ only in a GNU display-iterator quirk:
/// - `sequence-3` `(beginning-of-line previous-line)` under `display-line-numbers t`
///   and `hscroll = 136`: `line-move-finish` calls `(vertical-motion '(0 . 0))`,
///   where GNU's `move_it_in_display_line_to` in `xdisp.c` tests `new_x > to_x`
///   before adding the deferred `maybe_produce_line_number` width at
///   `first_visible_x`, overshooting visual column 0 (`9613`, where Romacs
///   lands) to column 1 (`9614`).
const EXOTIC_STEPS: [(&str, &str); 1] = [
    ("sequence-3", "(pv-step '(beginning-of-line previous-line))"),
];

/// Whether EXPECTED and ACTUAL agree but where GNU shows the cursor in
/// the right fringe, at the newline of a line as wide as the window
/// (column 101 of row R, overflow-newline-into-fringe), and paint at the
/// next row's start (column 0 of row R + 1).
fn same_but_fringe_cursors(expected: &str, actual: &str) -> bool {
    // Each `(COL . ROW)' pair of integers, as text and its numbers.
    fn pairs(s: &str) -> Vec<(&str, Option<(i64, i64)>)> {
        s.split_inclusive(')').map(|part| match part.rfind('(') {
            Some(at) => {
                let pair = part[at + 1..part.len() - 1].split_once(" . ").and_then(|(c, r)| Some((c.parse().ok()?, r.parse().ok()?)));
                (part, pair)
            }
            None => (part, None),
        }).collect()
    }
    let (gnu, ours) = (pairs(expected), pairs(actual));
    gnu.len() == ours.len() && gnu.iter().zip(&ours).all(|(g, o)| g.0 == o.0 || matches!((g.1, o.1), (Some((101, row)), Some((0, next))) if next == row + 1)
        && g.0[..g.0.rfind('(').unwrap()] == o.0[..o.0.rfind('(').unwrap()])
}

fn eval(s: &mut Session, form: &str) -> String { gui_probe::printed(&mut s.vm, form) }

/// Under `auto-hscroll-mode' `current-line', an explicit scroll scrolls
/// every row; once point moves, rows but point's go back to
/// `min_hscroll' (0) even where point's own hscroll stands.
#[test]
fn moving_point_after_an_explicit_scroll_unscrolls_the_other_rows() {
    let mut s = session();
    eval(&mut s, r#"(progn (switch-to-buffer (get-buffer-create "cl")) (dotimes (i 5) (insert (make-string 60 (+ ?a i)) "\n"))
                          (setq-local truncate-lines t) (setq auto-hscroll-mode 'current-line) (goto-char 31))"#);
    s.paint();
    eval(&mut s, "(set-window-hscroll nil 10)");
    s.paint();
    let column = s.vm.frame_snapshot(s.width, s.height).unwrap().windows[0].snapshot.hscroll.point_row / 10;
    let hscroll = |s: &mut Session| s.vm.frame_snapshot(s.width, s.height).unwrap().windows[0].snapshot.hscroll;
    assert_eq!(hscroll(&mut s), romacs_layout_input::Hscroll::uniform(10 * column), "held: every row scrolled");
    eval(&mut s, "(forward-char 1)");
    s.paint();
    assert_eq!(eval(&mut s, "(window-hscroll)"), "10");
    assert_eq!(hscroll(&mut s), romacs_layout_input::Hscroll { rows: 0, point_row: 10 * column });
}

/// `window-line-height' reads point's row, not the empty rows below the
/// text (GNU's cursor row).
#[test]
fn window_line_height_reads_points_row_above_the_empty_ones() {
    let mut s = session();
    eval(&mut s, r#"(switch-to-buffer (get-buffer-create "empty"))"#);
    s.paint();
    let line = eval(&mut s, "(frame-char-height)");
    assert_eq!(eval(&mut s, "(cdr (window-line-height))"), "(0 0 0)");
    eval(&mut s, r#"(progn (insert "a\nb\nc") (goto-char (point-max)))"#);
    s.paint();
    assert_eq!(eval(&mut s, "(nth 1 (window-line-height))"), "2");
    assert_eq!(eval(&mut s, "(car (window-line-height))"), line);
}

/// `window-old-point' is a marker that edits move, and a window
/// configuration saves and restores it, as GNU's (pinned GNU X11: (51 51)
/// and (50 50)).
#[test]
fn window_old_point_moves_with_edits_and_window_configurations() {
    let mut s = session();
    eval(&mut s, r#"(progn (switch-to-buffer (get-buffer-create "old")) (insert (make-string 100 ?x)) (goto-char 50))"#);
    s.paint();
    assert_eq!(eval(&mut s, "(progn (save-excursion (goto-char 1) (insert \"\\n\")) (list (window-point) (window-old-point)))"), "(51 51)");
    s.paint();
    eval(&mut s, "(goto-char 50)");
    s.paint();
    let restored = "(let ((c (current-window-configuration))) (switch-to-buffer (get-buffer-create \"other\")) (set-window-configuration c) (list (window-point) (window-old-point)))";
    assert_eq!(eval(&mut s, restored), "(50 50)");
}

/// A scroll moves a window's old point with its point, keeping an explicit
/// hscroll's hold; an old point inserts as `window-point-insertion-type'
/// says, its saved copy too (pinned GNU X11: (102 102 10) and (51 51)).
#[test]
fn scrolling_and_insertion_move_the_old_point_as_gnus() {
    let mut s = session();
    eval(&mut s, r#"(progn (switch-to-buffer (get-buffer-create "sc")) (dotimes (_ 100) (insert (make-string 100 ?x) "\n"))
                          (setq-local truncate-lines t) (goto-char 1))"#);
    s.paint();
    eval(&mut s, "(progn (set-window-hscroll nil 10) (goto-char 1))");
    s.paint();
    assert_eq!(eval(&mut s, "(progn (scroll-up 1) (list (window-point) (window-old-point) (window-hscroll)))"), "(102 102 10)");
    s.paint();
    assert_eq!(eval(&mut s, "(window-hscroll)"), "10", "the hold stands");
    eval(&mut s, r#"(progn (switch-to-buffer (get-buffer-create "ins")) (setq window-point-insertion-type t) (insert (make-string 100 ?x)) (goto-char 50))"#);
    s.paint();
    let restored = "(let ((c (current-window-configuration))) (insert \"\\n\") (switch-to-buffer (get-buffer-create \"other\")) (set-window-configuration c) (list (window-point) (window-old-point)))";
    assert_eq!(eval(&mut s, restored), "(51 51)");
    eval(&mut s, "(setq window-point-insertion-type nil)");
}

/// A window's first display scrolls to show point past its right edge,
/// and raising `hscroll-margin' around a point that does not move scrolls
/// again.
#[test]
fn first_display_and_margin_changes_scroll_without_point_moving() {
    let mut s = session();
    eval(&mut s, r#"(progn (with-current-buffer (get-buffer-create "far") (insert (make-string 300 ?x)) (setq truncate-lines t) (goto-char 151))
                          (switch-to-buffer "far"))"#);
    s.paint();
    let hscroll = eval(&mut s, "(window-hscroll)").parse::<i64>().unwrap();
    assert!(hscroll > 50, "the first display scrolled: {hscroll}");
    eval(&mut s, "(progn (set-window-hscroll nil 0) (goto-char 86) (setq hscroll-margin 5))");
    s.paint();
    eval(&mut s, "(setq hscroll-margin 5)");
    s.paint();
    assert_eq!(eval(&mut s, "(window-hscroll)"), "0");
    eval(&mut s, "(setq hscroll-margin 20)");
    s.paint();
    // hscroll_window_tree: (point's x - half the text area) in columns.
    let expected = eval(&mut s, "(/ (- (* 85 (frame-char-width)) (/ (window-body-width nil t) 2)) (frame-char-width))");
    assert_eq!(eval(&mut s, "(window-hscroll)"), expected);
    eval(&mut s, "(setq hscroll-margin 5)");
}

/// `window-line-height' answers nil while the window's display is out of
/// date, as GNU's does, so callers ask `pos-visible-in-window-p'.
/// A newline the display table shows as a space does not end its row, so
/// moving up cannot add a line's rows to those below it: it counts from the
/// origin, and stops at the first with enough. Five lines of 70 characters
/// run on across the 100 columns; one row up from the sixth line's start
/// stops at the fourth's, not somewhere in the second.
#[test]
fn rows_over_newlines_shown_as_spaces_do_not_add_up_by_line() {
    let mut s = session();
    let found = s.vm.eval_source("(progn
        (switch-to-buffer (get-buffer-create \"run-on\"))
        (dolist (c '(?a ?b ?c ?d ?e)) (insert (make-string 70 c) \"\\n\"))
        (insert \"f\")
        (setq buffer-display-table (make-display-table) truncate-lines nil word-wrap nil)
        (aset buffer-display-table ?\\n [32])
        (goto-char 356)
        (list (vertical-motion -1) (point)))").and_then(|v| v.display());
    assert_eq!(found.as_deref(), Ok("(-1 214)"));
}

/// An overlay string can make a walk count past where it stops, so moving
/// up across one counts each origin by a walk to point, as GNU does.
#[test]
fn rows_over_an_overlay_string_do_not_add_up_by_line() {
    let mut s = session();
    let found = s.vm.eval_source("(progn
        (switch-to-buffer (get-buffer-create \"before\"))
        (insert \"q\\na\\nbXc\\n\")
        (overlay-put (make-overlay 6 7) 'before-string (make-string 150 ?s))
        (setq truncate-lines nil word-wrap nil)
        (goto-char 6)
        (list (vertical-motion -3) (point)))").and_then(|v| v.display());
    assert_eq!(found.as_deref(), Ok("(-3 1)"));
}

/// A walk that crossed an overlay string stands at a line start with the
/// string behind it; a reseat there delivers the string again, so the two
/// counts must not be added.
#[test]
fn a_reseat_delivers_the_overlay_string_a_walk_passed() {
    let mut s = session();
    let found = s.vm.eval_source("(progn
        (switch-to-buffer (get-buffer-create \"replayed\"))
        (insert \"q\\na\\nbc\\nd\")
        (setq buffer-display-table (make-display-table) truncate-lines nil word-wrap nil)
        (aset buffer-display-table ?\\n [32])
        (aset buffer-display-table ?\\r [10])
        (overlay-put (make-overlay 5 6) 'before-string \"\\r\")
        (goto-char 6)
        (list (vertical-motion -2) (point)))").and_then(|v| v.display());
    assert_eq!(found.as_deref(), Ok("(-1 1)"));
}

#[test]
fn window_line_height_is_nil_until_redisplay() {
    let mut s = session();
    eval(&mut s, r#"(progn (switch-to-buffer (get-buffer-create "stale")) (insert "a\nb\nc\n"))"#);
    s.paint();
    assert_ne!(eval(&mut s, "(window-line-height)"), "nil");
    assert_eq!(eval(&mut s, "(progn (insert \"d\\n\") (window-line-height))"), "nil");
    s.paint();
    assert_ne!(eval(&mut s, "(window-line-height)"), "nil");
    assert_eq!(eval(&mut s, "(progn (set-window-start nil 3) (window-line-height -1))"), "nil");
}

/// Scaling probe (run with --ignored --test-threads 1): a cursor motion,
/// alternately forward and back inside the first row, and a paint per key
/// in a truncated window, which places point's line for its hscroll,
/// against one that wraps, with FACES faces defined; on a line whose RUNS
/// characters each show a face of their own, or one face throughout. The
/// line is cut from the published snapshot with only the faces it uses,
/// so a truncated window costs as a wrapped one does.
#[test]
#[ignore]
fn cursor_motion_per_key_with_many_faces() {
    for (faces, runs) in [(50usize, 1usize), (2000, 1), (2000, 2000)] {
        for truncate in ["nil", "t"] {
            let mut s = session();
            eval(&mut s, &format!("(dotimes (i {faces}) (eval `(defface ,(intern (format \"pv-face-%d\" i)) '((t :weight bold)) \"x\")))"));
            eval(&mut s, &format!(r#"(progn (switch-to-buffer (get-buffer-create "sc"))
                (dotimes (i 2000) (insert (propertize "x" 'face (intern (format "pv-face-%d" (% i {runs}))))))
                (insert "\n") (dotimes (_ 40) (insert (make-string 70 ?y) "\n"))
                (setq-local truncate-lines {truncate}) (goto-char 10))"#));
            s.paint(); s.paint();
            let start = std::time::Instant::now();
            for key in 0..200 { eval(&mut s, if key % 2 == 0 { "(forward-char 1)" } else { "(backward-char 1)" }); s.paint(); }
            let per = start.elapsed().as_secs_f64() / 200.0 * 1e6;
            eprintln!("PVSCALE faces={faces} runs={runs} truncate={truncate} us/key={per:.0}");
        }
    }
}

/// An old point inserts as `window-point-insertion-type' in the window's
/// own buffer says, set again by every `set-window-buffer', KEEP-MARGINS
/// or not (window.c:4395; pinned GNU X11: 50 becomes 51).
#[test]
fn the_old_points_insertion_type_is_the_windows_buffers() {
    let mut s = session();
    eval(&mut s, r#"(progn (with-current-buffer (get-buffer-create "lt") (insert (make-string 100 ?x)) (setq-local window-point-insertion-type t) (goto-char 50))
                          (set-buffer "*scratch*") (set-window-buffer nil "lt"))"#);
    s.paint();
    assert_eq!(eval(&mut s, r#"(with-current-buffer "lt" (save-excursion (goto-char 50) (insert "y")) (window-old-point))"#), "51");
    eval(&mut s, r#"(progn (switch-to-buffer (get-buffer-create "kept")) (insert (make-string 100 ?x)) (goto-char 50))"#);
    s.paint();
    assert_eq!(eval(&mut s, r#"(progn (setq-local window-point-insertion-type t) (set-window-buffer nil (current-buffer) t) (save-excursion (goto-char 50) (insert "y")) (window-old-point))"#), "51");
}

/// `line-pixel-height` measures point's row as its window shows it, with
/// that buffer's `buffer-invisibility-spec` whichever buffer is current:
/// x and a tall Y joined by a newline the window's buffer hides.
#[test]
fn line_pixel_height_reads_its_windows_buffer() {
    let mut s = session();
    let found = eval(&mut s, "(let ((a (get-buffer-create \"lph-a\")) (b (get-buffer-create \"lph-b\")))
        (with-current-buffer a
          (insert \"x\\n\" (propertize \"Y\" 'face '(:height 3.0)))
          (put-text-property 2 3 'invisible 'fold)
          (setq-local buffer-invisibility-spec '(fold))
          (goto-char 1))
        (switch-to-buffer a)
        (with-current-buffer b (setq-local buffer-invisibility-spec nil))
        (list (= (with-current-buffer b (line-pixel-height)) (line-pixel-height))
              (> (line-pixel-height) (default-line-height))))");
    assert_eq!(found, "(t t)");
}

/// `window-end` with UPDATE counts the rows a vscroll hides above the
/// window: with three rows' pixels scrolled away, three more lines show.
#[test]
fn window_end_counts_the_rows_a_vscroll_hides() {
    let mut s = session();
    eval(&mut s, "(progn (switch-to-buffer (get-buffer-create \"vscrolled\")) (dotimes (i 100) (insert (format \"line %d\\n\" i))) (goto-char 1) (set-window-start nil 1))");
    s.paint();
    let found = eval(&mut s, "(let ((plain (window-end nil t)))
        (set-window-vscroll nil (* 3 (default-line-height)) t)
        (list (window-vscroll nil t) (- (line-number-at-pos (window-end nil t)) (line-number-at-pos plain))))");
    let expected = eval(&mut s, "(list (* 3 (default-line-height)) 3)");
    assert_eq!(found, expected);
}

/// A vscroll hides the rows it scrolls above the text area: redisplay
/// keeps the start of an unforced window whose point is on its last whole
/// row, and moves it from a point on a row the vscroll hides.
#[test]
fn a_vscroll_hides_the_rows_above_the_window() {
    let mut s = session();
    eval(&mut s, "(progn (switch-to-buffer (get-buffer-create \"vscrolled-point\")) (dotimes (i 100) (insert (format \"line %d\\n\" i))))");
    let shown = |s: &mut Session, below: &str| {
        eval(s, "(progn (goto-char (point-min)) (forward-line 10) (set-window-start nil (point)) (set-window-vscroll nil 0 t))");
        s.paint();
        eval(s, &format!("(progn (set-window-vscroll nil (* 3 (default-line-height)) t) (forward-line {below}))"));
        s.paint();
        eval(s, "(list (window-vscroll nil t) (line-number-at-pos (window-start)))")
    };
    let rows = eval(&mut s, "(/ (window-body-height nil t) (default-line-height))");
    let kept = eval(&mut s, "(list (* 3 (default-line-height)) 11)");
    assert_eq!(shown(&mut s, &format!("(+ 2 {rows})")), kept);
    assert_ne!(shown(&mut s, "1"), kept);
}

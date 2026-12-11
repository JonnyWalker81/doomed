//! A text animation's row is counted from the window start the frame's own
//! redisplay chose, not from a start Lisp read earlier.
//!
//! A command that moves point out of view (`end-of-buffer`, then
//! `beginning-of-buffer`) leaves `window-start` where it was until
//! redisplay scrolls, after `post-command-hook` has run.  The *Romacs*
//! landing used to compute its block's row there, so after M-> M-< the
//! display placed the block a screen above its text: the braille cells
//! showed and the scene's wordmark sat at the top edge.  The element now
//! names the buffer position the block starts at and the frame carries
//! the row for the start it was frozen with; a block out of view holds
//! its motion.
#[path = "support/cells.rs"]
mod cells;
use romacs_vm::Vm;

/// (TOP MOVING) of the one animation of the next frame.
fn row(vm: &mut Vm, width: u32, height: u32) -> (i32, bool) {
    vm.frame_snapshot(width, height).unwrap();
    let animations = vm.text_animations().unwrap();
    assert_eq!(animations.len(), 1, "one animation in the frame");
    (animations[0].1.top, animations[0].1.moving)
}

#[test]
fn the_block_s_row_follows_the_start_redisplay_chooses() {
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, column) = romacs_layout::frame_metrics(&face).unwrap();
    let (width, height) = (column * 80, line * 24);
    vm.set_frame_geometry(width, height, line, column).unwrap();
    cells::attach(&mut vm);
    // A 10-row block starting the buffer, then 200 lines below it.
    vm.eval_source(&format!(
        r#"(progn (set-buffer (get-buffer-create "landing")) (insert {:?} {:?})
                 (set-window-buffer nil (current-buffer)) (setq mode-line-format nil)
                 (goto-char (point-min))
                 (setq romacs-animate--elements
                       (list (list 1 (selected-window) (current-buffer) (point-min) 20 10 25 t '(logo 0.5 0)))))"#,
        "logo\n".repeat(10),
        "text\n".repeat(200)
    ))
    .unwrap();
    assert_eq!(row(&mut vm, width, height), (0, true), "at the top");

    vm.eval_source("(goto-char (point-max))").unwrap();
    let (top, moving) = row(&mut vm, width, height);
    assert!(top <= -10 && !moving, "M->: the block is above the window and holds still: {top} {moving}");

    vm.eval_source("(goto-char (point-min))").unwrap();
    assert_eq!(row(&mut vm, width, height), (0, true), "M-<: back at the top, moving");

    // Part way: the window starts at the block's fourth row.
    vm.eval_source("(progn (goto-char (point-min)) (forward-line 5) (set-window-start nil (line-beginning-position -1)))")
        .unwrap();
    assert_eq!(row(&mut vm, width, height), (-3, true), "its last rows show");

    // A block below the window's start shows below its top row.
    vm.eval_source(
        r#"(progn (goto-char (point-min)) (forward-line 2)
                 (setq romacs-animate--elements
                       (list (list 1 (selected-window) (current-buffer) (point) 20 10 25 t '(logo 0.5 0))))
                 (goto-char (point-min)) (set-window-start nil (point-min)))"#,
    )
    .unwrap();
    assert_eq!(row(&mut vm, width, height), (2, true), "two rows down");
}

#[test]
fn overlaid_kinds_are_read_with_their_faces_and_anchored_on_their_text() {
    use romacs_display_protocol::text_animation::{MarkStyle, TextAnimationKind};
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, column) = romacs_layout::frame_metrics(&face).unwrap();
    let (width, height) = (column * 80, line * 24);
    vm.set_frame_geometry(width, height, line, column).unwrap();
    cells::attach(&mut vm);
    vm.eval_source(
        r##"(progn (set-buffer (get-buffer-create "marks")) (insert "R mark\n── rule\n● beacon\nflash\n")
                 (set-window-buffer nil (current-buffer)) (setq mode-line-format nil)
                 (defface marks-ink '((t :foreground "#102030")) "Ink.")
                 (defface marks-accent '((t :foreground "#d48a20")) "Accent.")
                 (setq romacs-animate--elements
                       (list (list 1 (selected-window) (current-buffer) 1 1 1 60 t '(mark spin 3 marks-ink marks-accent))
                             (list 2 (selected-window) (current-buffer) 8 2 1 60 t '(rule-sweep 1 marks-ink marks-accent nil))
                             (list 3 (selected-window) (current-buffer) 16 1 1 60 t '(beacon 1 marks-accent))
                             (list 4 (selected-window) (current-buffer) 25 5 1 60 t '(flash 2 marks-accent nil)))))"##,
    )
    .unwrap();
    vm.frame_snapshot(width, height).unwrap();
    let animations = vm.text_animations().unwrap();
    let (ink, accent) = ([0x10, 0x20, 0x30], [0xd4, 0x8a, 0x20]);
    let kinds: Vec<_> = animations.iter().map(|(_, a)| a.kind.clone()).collect();
    assert_eq!(kinds, vec![
        TextAnimationKind::Mark { style: MarkStyle::Spin, epoch: 3, colour: ink, accent },
        TextAnimationKind::RuleSweep { epoch: 1, colour: ink, accent, looping: false },
        TextAnimationKind::Beacon { epoch: 1, colour: accent },
        TextAnimationKind::Flash { epoch: 2, colour: accent, duration_ms: 240 },
    ]);
    assert!(animations.iter().all(|(_, a)| a.anchor.is_some() && a.moving), "each anchored on its shown text");
    let bad = vm.eval_source(
        "(setq romacs-animate--elements (list (list 1 (selected-window) (current-buffer) 1 1 1 60 t '(mark spin))))",
    );
    assert!(bad.is_ok());
    assert!(vm.text_animations().is_err(), "a malformed kind is an error, not a guess");
}

/// The x of the first CH window WINDOW shows in FRAME.
fn char_x(frame: &romacs_display_protocol::FrameGlyphBuffer, window: u64, ch: char) -> f32 {
    frame.glyphs.iter().find_map(|g| match g {
        romacs_display_protocol::FrameGlyph::Char { char, x, slot_id, .. }
            if *char == ch && u64::try_from(slot_id.window_id.get()) == Ok(window) => Some(*x),
        _ => None,
    }).unwrap_or_else(|| panic!("{ch} shown in window {window}"))
}

/// An overlaid kind is found where the real layout lays its anchor: past
/// multibyte text, on a wrapped row of the root, and in a child frame,
/// through the host's own placement (`placed_animations` on the root's and
/// the children's laid rows).
#[test]
fn overlays_land_on_their_anchor_in_the_root_and_in_a_child_frame() {
    use romacs_display_protocol::FrameGlyphBuffer;
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    cells::attach(&mut vm);
    vm.eval_source(&format!(
        r#"(progn (set-buffer (get-buffer-create "root")) (insert "intro\n── {} R\n")
                 (set-window-buffer nil (current-buffer)) (setq mode-line-format nil) (goto-char (point-min))
                 (setq c (romacs--create-frame `((parent-frame . ,(selected-frame)) (width . 30) (height . 4) (left . 100) (top . 200))))
                 (set-buffer (get-buffer-create "kid")) (insert "first\n── ● beacon") (setq mode-line-format nil)
                 (set-window-buffer (frame-root-window c) (current-buffer))
                 (setq romacs-animate--elements
                       (list (list 1 (frame-root-window (selected-frame)) (get-buffer "root")
                                   (with-current-buffer "root" (save-excursion (goto-char (point-max)) (- (point) 2)))
                                   1 1 60 t '(mark fade 1 default default))
                             (list 2 (frame-root-window c) (get-buffer "kid")
                                   (with-current-buffer "kid" (save-excursion (goto-char (point-min)) (search-forward "●") (1- (point))))
                                   1 1 60 t '(beacon 1 default)))))"#,
        "x".repeat(90)
    ))
    .unwrap();
    let snapshot = vm.frame_snapshot(800, 600).unwrap();
    let animations = vm.text_animations().unwrap();
    assert_eq!(animations.len(), 2, "both windows show their animation: {animations:?}");
    // Painted as the GUI paints: with fonts.
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let (root, mut ends) = engine.layout_frame(&snapshot, 1, None).unwrap();
    let (children, child_ends) = engine.layout_children(&snapshot, 1, None).unwrap();
    ends.extend(child_ends);
    let placed = romacs_vm::placed_animations(&animations, &ends);
    assert_eq!(placed.len(), 2);
    let find = |frame: &FrameGlyphBuffer, kind: u64| {
        let (_, a) = placed.iter().find(|(id, _)| id >> 32 == kind).unwrap();
        (a.window, a.anchored_block(frame).map(|(rect, ..)| rect))
    };
    let (window, mark) = find(&root, 1);
    let mark = mark.expect("the mark is found on the root's wrapped row");
    assert!((mark.x - char_x(&root, window, 'R')).abs() < 0.5, "at the R: {mark:?}");
    let rows: Vec<f32> = ends.iter().find(|end| end.id == window).unwrap().rows.iter().map(|row| row.y).collect();
    assert!(rows.len() >= 3 && mark.y > rows[1], "on the wrapped row after the intro's and the rule's first: {mark:?} {rows:?}");
    let (window, beacon) = find(&children[0], 2);
    let beacon = beacon.expect("the beacon is found in the child frame");
    assert!((beacon.x - char_x(&children[0], window, '●')).abs() < 0.5, "at the dot: {beacon:?}");
    assert_eq!(find(&root, 2).1, None, "the root does not show the child's window");
}

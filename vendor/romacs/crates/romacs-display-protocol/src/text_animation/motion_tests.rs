use super::*;
use crate::BoxVerticalEdges;
use crate::frame_glyphs::GlyphRowRole;
use crate::types::DisplayWindowId;

const INK: [u8; 3] = [200, 200, 200];
const ACCENT: [u8; 3] = [212, 138, 32];

fn animation(kind: TextAnimationKind, cols: u32, rows: u32) -> TextAnimation {
    TextAnimation { window: 1, top: 0, cols, rows, anchor: Some(10), rise: None, row_byte: None, fps: 60, moving: true, still: false, kind }
}

fn mark(style: MarkStyle, epoch: u64) -> TextAnimationKind {
    TextAnimationKind::Mark { style, epoch, colour: INK, accent: ACCENT }
}

fn sweep(looping: bool) -> TextAnimationKind {
    TextAnimationKind::RuleSweep { epoch: 1, colour: INK, accent: ACCENT, looping }
}

fn flash(duration_ms: u32) -> TextAnimationKind {
    TextAnimationKind::Flash { epoch: 1, colour: ACCENT, duration_ms }
}

/// Window 1's text "ab R cd" on a row at Y 100, eight pixels a cell,
/// each character's byte from its row's start.
fn frame() -> FrameGlyphBuffer {
    let mut frame = FrameGlyphBuffer::new();
    frame.char_width = 8.0;
    frame.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, Some(Rect::new(0.0, 0.0, 400.0, 300.0)));
    for (c, ch) in (0u16..).zip("ab R cd".chars()) {
        frame.add_char_on_row(ch, (f32::from(c) * 8.0, 100.0, 3), (8.0, 16.0, 12.0), FaceId::new(0), BoxVerticalEdges::Both);
        if let Some(FrameGlyph::Char { byte, .. }) = frame.glyphs.last_mut() { *byte = Some(u32::from(c)); }
    }
    frame
}

#[test]
fn one_shot_kinds_settle_and_ask_for_no_more_frames() {
    let once = sweep(false);
    assert!(once.next_frame(0.0, 60).is_some());
    assert!(once.next_frame(SWEEP - 0.01, 60).is_some());
    assert_eq!(once.next_frame(SWEEP, 60), None);
    assert_eq!(sweep_head(SWEEP + 0.1, false), None, "settled: a still rule");
    assert!(sweep(true).next_frame(100.0, 60).is_some(), "a looping sweep goes on");
    let wash = flash(240);
    assert_eq!(wash.next_frame(0.24, 60), None);
    assert!((flash_alpha(0.0, 240) - FLASH_ALPHA).abs() < 1e-6);
    assert!(flash_alpha(0.24, 240) <= 0.0);
    let mut last = f32::MAX;
    for step in 0..=24 {
        let alpha = flash_alpha(f64::from(step) * 0.01, 240);
        assert!(alpha <= last, "fades monotonically");
        last = alpha;
    }
    let beacon = TextAnimationKind::Beacon { epoch: 1, colour: ACCENT };
    assert!(beacon.next_frame(1000.0, 30).is_some());
    assert!(!beacon.covers() || beacon.overlaid());
    assert!(!flash(240).covers() && flash(240).overlaid() && mark(MarkStyle::Spin, 1).covers());
}

#[test]
fn a_sweep_crosses_the_rule_left_to_right_and_loops_without_rest() {
    let heads: Vec<f32> = (0..13).filter_map(|k| sweep_head(f64::from(k) * 0.05, false)).collect();
    assert!(heads.len() >= 12);
    assert!(heads.windows(2).all(|w| w[1] >= w[0]), "left to right: {heads:?}");
    assert!(heads[0] < 0.0 && *heads.last().unwrap() > 0.9);
    // A loop never rests: its light is always on the track, at one pace,
    // and enters again as it leaves.
    let step = |t: f64| sweep_head(t + 0.05, true).unwrap() - sweep_head(t, true).unwrap();
    for k in 0..24 {
        let t = f64::from(k) * 0.05;
        assert!(sweep_head(t, true).is_some(), "lit at {t}");
        if t + 0.05 < LOOP_CYCLE { assert!((step(t) - step(0.0)).abs() < 1e-4, "steady at {t}"); }
    }
    assert!((sweep_head(LOOP_CYCLE - 1e-6, true).unwrap() - 1.2).abs() < 1e-3);
    assert!((sweep_head(LOOP_CYCLE, true).unwrap() + 0.2).abs() < 1e-6);
}

#[test]
fn the_mark_glitches_breathes_and_spins_within_its_bounds() {
    // The glitch holds still, then bursts, as the busy mark does.
    assert_eq!(MarkSample::at(MarkStyle::Glitch, 0.5).glitch, None);
    let burst = (0..400).map(|k| 1.6 + f64::from(k) * 0.001).find(|&t| MarkSample::at(MarkStyle::Glitch, t).glitch.is_some());
    assert!(burst.is_some(), "a burst after the opening hold");
    // Between bursts it sleeps, not frame by frame.
    let hold = mark(MarkStyle::Glitch, 1).next_frame(0.5, 60).unwrap();
    assert!(hold > 0.5, "{hold}");
    for k in 0..240 {
        let t = f64::from(k) * 0.01;
        let fade = MarkSample::at(MarkStyle::Fade, t);
        assert!((0.55 - 1e-4..=1.0 + 1e-4).contains(&fade.alpha) && (0.0..=0.35 + 1e-4).contains(&fade.tint));
        let spin = MarkSample::at(MarkStyle::Spin, t);
        assert!(spin.width >= SPIN_FLOOR && spin.width <= 1.0, "never vanishes");
        assert!((0.0..=0.6 + 1e-4).contains(&spin.glint));
    }
    assert!((MarkSample::at(MarkStyle::Spin, 0.0).width - 1.0).abs() < 1e-6, "face on at its start");
    let edge_on = MarkSample::at(MarkStyle::Spin, MARK_PERIOD / 4.0);
    assert!((edge_on.width - SPIN_FLOOR).abs() < 1e-6 && SPIN_FLOOR >= 0.3, "edge on a quarter turn later, never a sliver");
    assert!(edge_on.alpha < 1.0 && edge_on.glint > 0.0, "a shimmer as it passes edge on");
}

#[test]
fn a_new_epoch_restarts_and_the_same_epoch_continues() {
    let a = animation(mark(MarkStyle::Fade, 1), 2, 1);
    assert!(a.continues(&animation(mark(MarkStyle::Fade, 1), 4, 2)));
    assert!(!a.continues(&animation(mark(MarkStyle::Fade, 2), 2, 1)));
    assert!(!a.continues(&animation(flash(240), 2, 1)));
    let s = animation(sweep(false), 20, 1);
    assert!(s.continues(&animation(sweep(false), 30, 1)));
}

#[test]
fn an_overlay_starts_at_its_anchors_column_on_its_placed_row() {
    let frame = frame();
    // The anchor is byte 13 of the text, on the row starting at byte 10:
    // its fourth character, the R.
    let placed = animation(mark(MarkStyle::Glitch, 1), 2, 1).placed(&[(0, 0.0, 16.0), (10, 16.0, 16.0)], 40, 84.0).unwrap();
    assert_eq!((placed.rise, placed.row_byte), (Some((100.0, 16.0)), Some(0)));
    let mut anchored = placed.clone();
    anchored.row_byte = Some(3);
    let (rect, clip, row_height) = anchored.anchored_block(&frame).unwrap();
    assert_eq!(rect, Rect::new(24.0, 100.0, 16.0, 16.0));
    assert_eq!((clip, row_height), (Some(Rect::new(0.0, 0.0, 400.0, 300.0)), 16.0));
    let overlay = anchored.overlay(&frame, 0.25, false).unwrap();
    assert_eq!((overlay.rect, overlay.moved, overlay.still), (rect, 0.25, false));
    // Another window's frame, a row elsewhere, or a kind drawn as cells: none.
    assert_eq!(TextAnimation { window: 2, ..anchored.clone() }.anchored_block(&frame), None);
    assert_eq!(TextAnimation { rise: Some((140.0, 16.0)), ..anchored.clone() }.anchored_block(&frame), None);
    let working = TextAnimationKind::Working { work: romacs_logo::working::Work::Running, beats: 0, epoch: 0, colour: INK, bead: INK };
    assert_eq!(TextAnimation { kind: working, ..anchored }.overlay(&frame, 0.0, false), None);
}

/// A window whose buffer is text-scaled lays its columns wider than the
/// frame's first window: its block spans its own laid cells.
#[test]
fn a_block_is_as_wide_as_its_own_windows_cells() {
    let mut frame = frame();
    frame.set_draw_context(DisplayWindowId::new(2), GlyphRowRole::Text, None);
    for (c, ch) in (0u16..).zip("xyR z".chars()) {
        frame.add_char_on_row(ch, (200.0 + f32::from(c) * 12.0, 100.0, 3), (12.0, 16.0, 12.0), FaceId::new(0), BoxVerticalEdges::Both);
        if let Some(FrameGlyph::Char { byte, .. }) = frame.glyphs.last_mut() { *byte = Some(u32::from(c)); }
    }
    let at = |window: u64, cols: u32, byte: u32| TextAnimation { window, rise: Some((100.0, 16.0)), row_byte: Some(byte), ..animation(flash(240), cols, 1) };
    assert_eq!(at(1, 2, 3).anchored_block(&frame).map(|b| b.0), Some(Rect::new(24.0, 100.0, 16.0, 16.0)), "window 1: 8 px cells");
    assert_eq!(at(2, 2, 2).anchored_block(&frame).map(|b| b.0), Some(Rect::new(224.0, 100.0, 24.0, 16.0)), "window 2: 12 px cells");
    // Past its row's last glyph, a column is one of its anchor's cells.
    assert_eq!(at(2, 4, 3).anchored_block(&frame).map(|b| b.0.width), Some(48.0));
}

/// A flash over `a\tbcdefgh`: Lisp counts the tab as the columns it
/// spans (to column 8), the row lays it as one stretch, and the block ends
/// at `h`'s right edge, not 6 cells past it.
#[test]
fn a_block_over_a_tab_ends_where_its_last_character_does() {
    let mut frame = FrameGlyphBuffer::new();
    frame.char_width = 8.0;
    frame.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    frame.add_char_on_row('a', (0.0, 100.0, 3), (8.0, 16.0, 12.0), FaceId::new(0), BoxVerticalEdges::Both);
    if let Some(FrameGlyph::Char { byte, .. }) = frame.glyphs.last_mut() { *byte = Some(0); }
    frame.add_stretch(8.0, 100.0, 56.0, 16.0, crate::Color::new(0.0, 0.0, 0.0, 1.0), FaceId::new(0), false);
    for (c, ch) in (0u16..).zip("bcdefgh".chars()) {
        frame.add_char_on_row(ch, (64.0 + f32::from(c) * 8.0, 100.0, 3), (8.0, 16.0, 12.0), FaceId::new(0), BoxVerticalEdges::Both);
    }
    let at = |cols: u32| TextAnimation { rise: Some((100.0, 16.0)), row_byte: Some(0), ..animation(flash(240), cols, 1) };
    // `a', the tab's 7 columns, `bcdefgh': 15 columns, 120 px.
    assert_eq!(at(15).anchored_block(&frame).map(|b| b.0), Some(Rect::new(0.0, 100.0, 120.0, 16.0)));
    // A block ending inside the tab ends inside its stretch.
    assert_eq!(at(4).anchored_block(&frame).map(|b| b.0.width), Some(32.0));
    // Past the row's end, a column is a cell more.
    assert_eq!(at(17).anchored_block(&frame).map(|b| b.0.width), Some(136.0));
}

#[test]
fn an_overlay_takes_out_the_text_it_covers_alone() {
    let text = |frame: &FrameGlyphBuffer| -> String {
        frame.glyphs.iter().filter_map(|g| match g { FrameGlyph::Char { char, .. } => Some(*char), _ => None }).collect()
    };
    let block = Rect::new(24.0, 100.0, 16.0, 16.0);
    // A face it does not know may paint: its cells are blanked, not taken out.
    let mut unknown = frame();
    clear_within(&mut unknown, 1, block);
    assert_eq!(text(&unknown), "ab   cd");
    // The plain-faced R and the space after it go; the rest stay.
    let mut plain = frame();
    let mut face = crate::face::Face::new(FaceId::new(0));
    face.background = plain.background;
    plain.faces.insert(FaceId::new(0), face);
    clear_within(&mut plain, 1, block);
    assert_eq!(text(&plain), "ab cd");
}

//! A horizontally scrolled window (GNU's first_visible_x): its rows show
//! from the scrolled x, truncated on both sides with the `$' glyph or the
//! fringes' arrows, and point's cursor stays inside the text area, on the
//! truncation glyph past a row's last position (set_cursor_from_row).
use romacs_display_protocol::{FrameGlyph, frame_glyphs::{FringeSide, GlyphRowRole}};
use romacs_layout_input::{BitmapAlign, Face, FaceHandle, FrameSnapshot, FringeBitmap, Hscroll, Indicators, LineWrap,
    PlacedWindowSnapshot, TextSlice, WindowChrome, WindowEnd, WindowSnapshot};

fn face() -> Face {
    Face { decor: Default::default(), foreground: [255; 3], background: [0; 3], family: "Liberation Mono".into(), pixel_size: 16.0, weight: 400, italic: false, width: 5 }
}

fn cell() -> f32 { romacs_layout::frame_metrics(&face()).unwrap().1 as f32 }

/// A window ten cells wide showing TEXT with point at byte POINT, scrolled
/// HSCROLL cells (on point's row POINT_ROW cells), with 8-pixel fringes
/// showing the truncation arrows (bitmaps 3 and 4) or none.
fn window(text: &str, point: usize, (hscroll, point_row): (u32, u32), fringes: bool) -> WindowSnapshot {
    let bitmap = |number| FringeBitmap { number, bits: vec![0x1800; 8], width: 8, align: BitmapAlign::Center, period: 0, face: FaceHandle(0) };
    let indicators = Indicators { truncation: [Some(bitmap(3)), Some(bitmap(4))], ..Indicators::default() };
    let px = |cells: u32| cells * cell() as u32;
    WindowSnapshot { wrap_prefixes: vec![], underline_rules: Default::default(), band_stretches: Default::default(), header_line_rule: None,
        id: 1, width: px(10), height: 200, start_byte: 0, point_byte: point, buffer_version: 1,
        text: TextSlice { extends: vec![], utf8: text.into(), face_runs: vec![], raw: vec![] },
        mode_line: None, mode_line_face: FaceHandle(0), header_line: None, header_line_face: FaceHandle(0),
        vscroll_px: 0, hscroll: Hscroll { rows: px(hscroll), point_row: px(point_row) }, tab_width: 8, wrap: LineWrap::Truncate,
        cursor_off: false, cursor: Default::default(), stretches: vec![], images: vec![], wrap_flips: vec![], line_numbers: None, faces: vec![face()],
        chrome: if fringes { WindowChrome { left_fringe: 8, right_fringe: 8, indicators, ..WindowChrome::default() } } else { WindowChrome::default() },
    }
}

/// SNAPSHOT laid out at the frame's origin with its cursor: the text
/// rows' characters by row, the cursor's rectangle, the fringe bitmaps and
/// what the layout reported.
/// Rows' text, the cursor, the fringe bitmaps and the window end.
type LaidOut = (Vec<String>, Option<(f32, f32)>, Vec<(u16, FringeSide)>, WindowEnd);

/// SNAPSHOT placed in a frame right of its left fringe.
fn frame_of(snapshot: WindowSnapshot) -> FrameSnapshot {
    let width = snapshot.width + snapshot.chrome.left_fringe + snapshot.chrome.right_fringe;
    let x = snapshot.chrome.left_fringe;
    FrameSnapshot { font_selection: Default::default(), font_alternatives: Default::default(), fontsets: Default::default(), no_font: Default::default(), width, height: 200,
        windows: vec![PlacedWindowSnapshot { buffer_id: None, x, y: 0, snapshot }], background_alpha: 1.0, children: vec![], tab_bar: None, chrome: Default::default(), pane_headers: None }
}

fn lay_out(snapshot: WindowSnapshot) -> LaidOut {
    let x = snapshot.chrome.left_fringe;
    let frame = frame_of(snapshot);
    let color = romacs_display_protocol::Color::from_pixel(0xffffff);
    let (painted, mut ends) = romacs_layout::LayoutEngine::new().unwrap().layout_frame(&frame, 1, Some((1, color))).unwrap();
    let mut rows: Vec<(i64, Vec<(i64, char)>)> = vec![];
    for g in &painted.glyphs {
        if let FrameGlyph::Char { char, x, y, row_role: GlyphRowRole::Text, .. } = g {
            match rows.iter_mut().find(|(at, _)| *at == *y as i64) {
                Some((_, row)) => row.push((*x as i64, *char)),
                None => rows.push((*y as i64, vec![(*x as i64, *char)])),
            }
        }
    }
    let rows = rows.into_iter().map(|(_, mut row)| { row.sort(); row.into_iter().map(|(_, c)| c).collect() }).collect();
    let cursor = painted.window_cursors.first().map(|c| (c.x - x as f32, c.width));
    let marks = painted.glyphs.iter().filter_map(|g| match g {
        FrameGlyph::FringeBitmap { bitmap_index, side, .. } => Some((*bitmap_index, *side)),
        _ => None,
    }).collect();
    (rows, cursor, marks, ends.remove(0))
}

#[test]
fn scrolled_rows_show_from_the_scrolled_column_with_both_truncations() {
    // No fringes: `$' at both edges of a row cut on both sides.
    let (rows, ..) = lay_out(window("abcdefghijklmnopqrstuvwxyz\nshort\n", 0, (4, 4), false));
    assert_eq!(rows, vec!["$fghijklm$", "$"]);
    // With fringes the arrows show instead, every scrolled row's left one.
    let (rows, _, marks, _) = lay_out(window("abcdefghijklmnopqrstuvwxyz\nshort\n", 0, (4, 4), true));
    assert_eq!(rows, vec!["efghijklmn", "t"]);
    assert_eq!(marks, vec![(3, FringeSide::Left), (4, FringeSide::Right), (3, FringeSide::Left)]);
}

#[test]
fn the_cursor_stays_inside_the_text_area_and_reports_where_point_is() {
    let text = "abcdefghijklmnopqrstuvwxyz\n";
    let c = cell();
    // Point past the right edge: on the row's end, as GNU's glyph_after.
    let (_, cursor, _, end) = lay_out(window(text, 26, (0, 0), true));
    assert_eq!(cursor.map(|c| c.0), Some(10.0 * c), "in the right fringe after a full row");
    let place = end.point.unwrap();
    assert_eq!((place.x, place.line_x, place.truncated_right, place.at_eol), (10.0 * c, 26.0 * c, true, true));
    // Without a right fringe the cursor is on the `$'.
    let (_, cursor, _, _) = lay_out(window(text, 20, (0, 0), false));
    assert_eq!(cursor.map(|c| c.0), Some(9.0 * c));
    // Scrolled, point shows where its column now is.
    let (_, cursor, _, end) = lay_out(window(text, 20, (14, 14), true));
    assert_eq!(cursor.map(|c| c.0), Some(6.0 * c));
    assert!(end.point.unwrap().truncated_left);
    // Scrolled out on the left: on the row's first glyph, which its box
    // inverts; without fringes, the left truncation glyph.
    let (_, cursor, _, end) = lay_out(window(text, 2, (14, 14), true));
    assert_eq!(cursor.map(|c| c.0), Some(0.0));
    assert_eq!(end.point.unwrap().line_x, 2.0 * c);
    assert_eq!(inverted(window(text, 2, (14, 14), true)), vec!['o']);
    assert_eq!(inverted(window(text, 2, (14, 14), false)), vec!['$']);
}

/// The characters SNAPSHOT's cursor, laid out whole, draws inverse.
fn inverted(snapshot: WindowSnapshot) -> Vec<char> {
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&frame_of(snapshot), 1, 1, romacs_display_protocol::Color::WHITE).unwrap();
    covered(&frame)
}

/// The characters FRAME's active cursor draws inverse.
fn covered(frame: &romacs_display_protocol::FrameGlyphBuffer) -> Vec<char> {
    let cursor = frame.active_cursor().unwrap();
    frame.glyphs.iter().filter(|g| cursor.covers(g)).filter_map(|g| match g {
        FrameGlyph::Char { char, .. } => Some(*char),
        _ => None,
    }).collect()
}

#[test]
fn only_points_row_scrolls_beyond_the_rows_minimum() {
    // `auto-hscroll-mode' `current-line': other rows keep min_hscroll (0).
    let (rows, ..) = lay_out(window("abcdefghijklmn\nabcdefghijklmn\n", 20, (0, 3), true));
    assert_eq!(rows, vec!["abcdefghij", "defghijklm"]);
}

/// A scrolled row's left truncation glyph is that row's own: the row
/// below, settled on a taller baseline, leaves it where it is.
#[test]
fn a_left_truncation_glyph_stays_on_its_own_row() {
    use romacs_layout_input::{BoxLine, Decor, FaceRun};
    let mut snapshot = window("abcdefghij\nklmnopqrst", 0, (2, 2), false);
    snapshot.faces.push(Face { decor: Decor { boxed: Some(BoxLine { vertical: 1, horizontal: 6, color: None, style: 1 }), ..Default::default() }, ..face() });
    snapshot.text.face_runs = vec![FaceRun { bytes: 13..20, face: FaceHandle(1) }];
    let frame = romacs_layout::layout(&snapshot, 1).unwrap();
    let marks: Vec<f32> = frame.glyphs.iter().filter_map(|g| match g {
        FrameGlyph::Char { char: '$', x, y, .. } if *x == 0.0 => Some(*y),
        _ => None,
    }).collect();
    let line = romacs_layout::frame_metrics(&face()).unwrap().0 as f32;
    assert_eq!(marks.first(), Some(&0.0), "the first row's mark is at its row's top");
    assert!(marks.len() == 2 && marks[1] >= line, "the second row's mark is on the second row: {marks:?}");
}

/// Point on a character partly scrolled out on the left, with a fringe and
/// no line numbers: the cursor clamps to the text area's edge, but shows
/// on that character, which its box draws inverse, never on the one after
/// it that starts under the box; a point-only move to it, the cursor alone
/// placed on the last layout, publishes the same cursor.
#[test]
fn a_cursor_clamped_off_a_partly_scrolled_character_shows_on_it() {
    let c = cell();
    // 15 px: one cell and a half, near enough, of any font that shows `b'
    // partly (asserted below).
    let half = |mut snapshot: WindowSnapshot| {
        snapshot.hscroll = Hscroll { rows: 15, point_row: 15 };
        snapshot
    };
    let color = romacs_display_protocol::Color::WHITE;
    let on_b = frame_of(half(window("abcdefghijklmnopqrstuvwxyz\n", 1, (0, 0), true)));
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&on_b, 1, 1, color).unwrap();
    let char_x = |want: char| frame.glyphs.iter().find_map(|g| match g {
        FrameGlyph::Char { char, x, row_role: GlyphRowRole::Text, .. } if *char == want => Some(*x),
        _ => None,
    });
    let (b, edge) = (char_x('b').expect("b partly shows"), 8.0);
    assert!(b < edge && b + c > edge, "b starts left of the text area ({b}) and shows its rest");
    let cursor = frame.active_cursor().unwrap();
    assert_eq!(cursor.x, edge, "the cursor clamps to the text area");
    assert_eq!(cursor.char_cell, Some(romacs_display_protocol::CharCell { x: b, width: c, byte: Some(1) }), "on b, unclipped");
    assert_eq!(covered(&frame), vec!['b'], "not c, under the box at {}", char_x('c').unwrap());
    // From point on e, a move to b places only the cursor anew.
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let on_e = frame_of(half(window("abcdefghijklmnopqrstuvwxyz\n", 4, (0, 0), true)));
    let (first, _) = engine.layout_frame(&on_e, 1, Some((1, color))).unwrap();
    let (moved, _) = engine.layout_frame(&on_b, 2, Some((1, color))).unwrap();
    assert_eq!(moved.layout_identity, first.layout_identity, "the cursor alone was placed");
    assert_eq!(moved.window_cursors, frame.window_cursors, "as a whole layout places it");
    // On a, wholly scrolled out, the cursor shows on b, the first in view.
    let on_a = frame_of(half(window("abcdefghijklmnopqrstuvwxyz\n", 0, (0, 0), true)));
    let (moved, _) = engine.layout_frame(&on_a, 3, Some((1, color))).unwrap();
    let (whole, _) = romacs_layout::layout_frame_with_cursors(&on_a, 3, 1, color).unwrap();
    assert_eq!(moved.layout_identity, first.layout_identity, "the cursor alone was placed");
    assert_eq!((covered(&moved), moved.window_cursors.clone()), (vec!['b'], whole.window_cursors));
}

/// A VM's window showing what INSERT (Lisp) inserts, truncated, 400 by
/// 200 with FRINGE-pixel fringes, scrolled SCROLL pixels, point at byte
/// POINT.
fn vm_window(insert: &str, fringe: u32, scroll: u32, point: usize) -> WindowSnapshot {
    let mut vm = romacs_vm::Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, col) = romacs_layout::frame_metrics(&face).unwrap();
    vm.set_frame_geometry(800, 600, line, col).unwrap();
    vm.eval_source(&format!("(set-buffer (get-buffer-create \"scrolled\")) (insert {insert}) (set-window-buffer nil (current-buffer))")).unwrap();
    let mut snapshot = vm.frame_snapshot(800, 600).unwrap().windows.remove(0).snapshot;
    (snapshot.hscroll, snapshot.wrap, snapshot.point_byte) = (Hscroll { rows: scroll, point_row: scroll }, LineWrap::Truncate, point);
    snapshot.chrome = WindowChrome { left_fringe: fringe, right_fringe: fringe, ..snapshot.chrome };
    (snapshot.width, snapshot.height) = (400, 200);
    snapshot
}

/// What the cursor of the window AT gives, point at byte POINT, draws
/// inverse laid out whole and, from point at byte FROM, with only the
/// cursor placed anew; the two cursors alike.
fn inverted_both_ways(at: impl Fn(usize) -> WindowSnapshot, from: usize, point: usize) -> Vec<char> {
    let color = romacs_display_protocol::Color::WHITE;
    let id = at(point).id;
    let (whole, _) = romacs_layout::layout_frame_with_cursors(&frame_of(at(point)), 1, id, color).unwrap();
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let (first, _) = engine.layout_frame(&frame_of(at(from)), 1, Some((id, color))).unwrap();
    let (moved, _) = engine.layout_frame(&frame_of(at(point)), 2, Some((id, color))).unwrap();
    assert_eq!(moved.layout_identity, first.layout_identity, "the cursor alone was placed");
    assert_eq!(moved.window_cursors, whole.window_cursors, "as a whole layout places it");
    covered(&whole)
}

/// The whole pixels in X, X in 0 to 65535.
fn whole_px(x: f32) -> u32 {
    (0..=u32::from(u16::MAX)).take_while(|&px| f64::from(px) <= f64::from(x)).last().unwrap()
}

/// Point on `a`, wholly scrolled out, shows on `b`, the first glyph in
/// view: a short glyph (`:height 0.7`) that a boxed `c` beside it settles
/// down its row, and the cursor settles with it, not as `a` would.
#[test]
fn point_scrolled_out_settles_on_the_short_glyph_first_in_view() {
    let insert = r#""a" (propertize "b" 'face '(:height 0.7)) (propertize "c" 'face '(:box (:line-width 9))) "def\n""#;
    let probe = vm_window(insert, 8, 0, 0);
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&frame_of(probe.clone()), 1, probe.id, romacs_display_protocol::Color::WHITE).unwrap();
    let at = |want: char| frame.glyphs.iter().find_map(|g| match g {
        FrameGlyph::Char { char, x, y, row_role: GlyphRowRole::Text, .. } if *char == want => Some((*x, *y)),
        _ => None,
    }).unwrap();
    let ((a, a_y), (b, b_y)) = (at('a'), at('b'));
    assert!(b_y > a_y, "b settles below a ({b_y} > {a_y})");
    // Scrolled just past a.
    let scroll = whole_px(b - a);
    assert_eq!(inverted_both_ways(|point| vm_window(insert, 8, scroll, point), 4, 0), vec!['b']);
}

/// Point on the variation selector of `❤︎`, a composed sequence wholly
/// scrolled out, shows on the first glyph in view.
#[test]
fn point_inside_a_composition_scrolled_out_shows_on_the_first_glyph_in_view() {
    let insert = r#""❤︎bcdef\n""#;
    let probe = vm_window(insert, 8, 0, 0);
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&frame_of(probe.clone()), 1, probe.id, romacs_display_protocol::Color::WHITE).unwrap();
    let b = frame.glyphs.iter().find_map(|g| match g {
        FrameGlyph::Char { char: 'b', x, .. } => Some(*x),
        _ => None,
    }).unwrap();
    assert!(frame.glyphs.iter().any(|g| matches!(g, FrameGlyph::Char { composed: Some(text), .. } if &**text == "\u{2764}\u{fe0e}")), "one composed glyph");
    let scroll = whole_px(b - 8.0);
    assert_eq!(inverted_both_ways(|point| vm_window(insert, 8, scroll, point), 7, 3), vec!['b']);
}

/// With `a` scrolled out, a control character first in view shows as
/// `^A`, two glyphs of one byte: point on `a` inverts the first alone, as
/// point on the control character does.
#[test]
fn point_scrolled_out_inverts_the_first_glyph_of_a_control_character() {
    let at = |point| window("a\u{1}bcd\n", point, (1, 1), true);
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&frame_of(at(1)), 1, 1, romacs_display_protocol::Color::WHITE).unwrap();
    let bytes: Vec<(char, Option<u32>)> = frame.glyphs.iter().filter_map(|g| match g {
        FrameGlyph::Char { char, byte, row_role: GlyphRowRole::Text, .. } => Some((*char, *byte)),
        _ => None,
    }).take(2).collect();
    assert_eq!(bytes, [('^', Some(1)), ('A', Some(1))], "C-a shows as two glyphs of its byte");
    assert_eq!(inverted_both_ways(at, 3, 1), vec!['^'], "point on C-a");
    assert_eq!(inverted_both_ways(at, 3, 0), vec!['^'], "point on a, scrolled out");
}

/// Without fringes, point on `a`, wholly scrolled out, shows on the left
/// `$`, which sits at the top of a row a tall boxed `c` settles down: the
/// cursor sits there too, not on the row's baseline.
#[test]
fn point_scrolled_out_onto_the_left_mark_sits_where_the_mark_does() {
    let insert = r#""ab" (propertize "c" 'face '(:height 2.5 :box (:line-width 9))) "def\n""#;
    let probe = vm_window(insert, 0, 0, 0);
    let color = romacs_display_protocol::Color::WHITE;
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&frame_of(probe.clone()), 1, probe.id, color).unwrap();
    let at = |frame: &romacs_display_protocol::FrameGlyphBuffer, want: char| frame.glyphs.iter().find_map(|g| match g {
        FrameGlyph::Char { char, x, y, row_role: GlyphRowRole::Text, .. } if *char == want => Some((*x, *y)),
        _ => None,
    }).unwrap();
    let ((a, _), (b, _)) = (at(&frame, 'a'), at(&frame, 'b'));
    let scroll = whole_px(b - a);
    let window = |point| vm_window(insert, 0, scroll, point);
    let (whole, _) = romacs_layout::layout_frame_with_cursors(&frame_of(window(0)), 1, probe.id, color).unwrap();
    assert_eq!(whole.active_cursor().unwrap().y, at(&whole, '$').1, "the cursor sits where `$` does");
    assert_eq!(inverted_both_ways(window, 3, 0), vec!['$']);
}

/// Without fringes, scrolled a column, point on `b` after a tall `a`
/// shows on the left `$` over it: the cursor is that glyph's box, not
/// `b`'s.
#[test]
fn point_under_the_left_mark_takes_the_marks_box() {
    let insert = r#"(propertize "a" 'face '(:height 1.4)) "bcdef\n""#;
    let probe = vm_window(insert, 0, 0, 1);
    let color = romacs_display_protocol::Color::WHITE;
    let box_of = |frame: &romacs_display_protocol::FrameGlyphBuffer, want: char| frame.glyphs.iter().find_map(|g| match g {
        FrameGlyph::Char { char, x, y, width, height, row_role: GlyphRowRole::Text, .. } if *char == want => Some((*x, *y, *width, *height)),
        _ => None,
    }).unwrap();
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&frame_of(probe.clone()), 1, probe.id, color).unwrap();
    let scroll = whole_px(box_of(&frame, 'b').2);
    let window = |point| vm_window(insert, 0, scroll, point);
    let (whole, _) = romacs_layout::layout_frame_with_cursors(&frame_of(window(1)), 1, probe.id, color).unwrap();
    let cursor = whole.active_cursor().unwrap();
    assert_eq!((cursor.x, cursor.y, cursor.width, cursor.height), box_of(&whole, '$'), "the cursor is the box of `$`");
    assert_eq!(inverted_both_ways(window, 3, 1), vec!['$']);
}

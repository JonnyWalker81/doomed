//! A row's glyph ink reaches past its text area into the room beside it
//! the window has to itself, its fringes and a glass layer's padding, all
//! but the outermost pixel; never past a row's cut, a divider, or the layer.
use romacs_display_protocol::{FrameGlyph, FrameGlyphBuffer, Rect, frame_glyphs::GlyphRowRole};
use romacs_layout_input::{BandStretches, BoxLine, FaceRun, Stretch, StretchWidth, ChildFrameSnapshot, CursorKinds, Decor, Face, FaceHandle, FontAlternativeState, FontSelectionState, FrameChrome, FrameSnapshot, Hscroll,
    LineWrap, NoFont, PlacedWindowSnapshot, TextSlice, UnderlineRules, WindowChrome, WindowSnapshot};

fn face() -> Face {
    Face { decor: Decor::default(), foreground: [255; 3], background: [0; 3], family: "DejaVu Sans Mono".into(), pixel_size: 16.0, weight: 400, italic: false, width: 5 }
}

/// Window ID showing TEXT 100 pixels wide, with FRINGES on both sides.
fn window(id: u64, text: &str, fringes: u32) -> WindowSnapshot {
    WindowSnapshot { wrap_prefixes: vec![], underline_rules: UnderlineRules::default(), band_stretches: BandStretches::default(), header_line_rule: None,
        id, width: 100, height: 60, start_byte: 0, point_byte: 0, buffer_version: 1,
        text: TextSlice { extends: vec![], utf8: text.into(), face_runs: vec![], raw: vec![] },
        mode_line: None, mode_line_face: FaceHandle(0), header_line: None, header_line_face: FaceHandle(0),
        vscroll_px: 0, hscroll: Hscroll::default(), tab_width: 8, wrap: LineWrap::Truncate, cursor_off: false, cursor: CursorKinds::default(),
        stretches: vec![], images: vec![], wrap_flips: vec![], line_numbers: None, faces: vec![face()],
        chrome: WindowChrome { left_fringe: fringes, right_fringe: fringes, ..WindowChrome::default() },
    }
}

fn root(width: u32, windows: Vec<PlacedWindowSnapshot>, children: Vec<ChildFrameSnapshot>) -> FrameSnapshot {
    FrameSnapshot {
        font_selection: FontSelectionState::default(), font_alternatives: FontAlternativeState::default(), fontsets: std::sync::Arc::default(), no_font: NoFont::default(),
        width, height: 60, windows, background_alpha: 1.0, children, tab_bar: None, chrome: FrameChrome::default(), pane_headers: None,
    }
}

fn placed(x: u32, snapshot: WindowSnapshot) -> PlacedWindowSnapshot {
    PlacedWindowSnapshot { buffer_id: None, x, y: 0, snapshot }
}

/// The clip each text character of window ID in FRAME inks under.
fn clips(frame: &FrameGlyphBuffer, id: i64) -> Vec<(char, Rect)> {
    frame.glyphs.iter().filter_map(|g| match g {
        FrameGlyph::Char { char, window_id, row_role: GlyphRowRole::Text, .. } if window_id.get() == id => Some((*char, g.ink_clip()?)),
        _ => None,
    }).collect()
}

fn clip_of(frame: &FrameGlyphBuffer, id: i64, ch: char) -> Rect {
    clips(frame, id).into_iter().find_map(|(c, clip)| (c == ch).then_some(clip)).unwrap_or_else(|| panic!("no {ch:?}"))
}

/// A glass layer of WINDOW at 30, 5, its windows inside a padding of
/// BORDER, rounded RADIUS.
fn layer(window: WindowSnapshot, border: u32, radius: u32) -> ChildFrameSnapshot {
    let (left, right) = window.chrome.insets();
    ChildFrameSnapshot { id: 2, x: 30, y: 5, width: window.width + left + right + 2 * border, height: window.height + 2 * border, border, border_color: [0; 3],
        background: [20; 3], background_alpha: 1.0, windows: vec![PlacedWindowSnapshot { buffer_id: None, x: border + left, y: border, snapshot: window }],
        selection: None, radius, glow: None, shadow: false, outline: None, cursor_color: None }
}

#[test]
fn a_breathing_mark_at_column_zero_reaches_into_the_left_fringe() {
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let frame = engine.layout_frame(&root(116, vec![placed(8, window(1, "\u{1F1D}λλη\nab", 8))], vec![]), 1, None).unwrap().0;
    // The text area is 8..108; the fringes 0..8 and 108..116 are the window's.
    let clip = clip_of(&frame, 1, '\u{1F1D}');
    assert_eq!((clip.x, clip.x + clip.width), (1.0, 115.0), "{clip:?}");
    // Every position stays the text area's.
    let x = frame.glyphs.iter().find_map(|g| match g { FrameGlyph::Char { char: '\u{1F1D}', x, .. } => Some(*x), _ => None });
    assert_eq!(x, Some(8.0));
}

#[test]
fn a_scrolled_row_clips_at_the_text_area() {
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let mut scrolled = window(1, "\u{1F1D}λλη and more text past the edge\nab", 8);
    scrolled.hscroll = Hscroll { rows: 0, point_row: 20 };
    let frame = engine.layout_frame(&root(116, vec![placed(8, scrolled)], vec![]), 1, None).unwrap().0;
    // Point's row is scrolled and truncated: cut on both sides.
    let cut = clip_of(&frame, 1, 'm');
    assert_eq!((cut.x, cut.x + cut.width), (8.0, 108.0), "{cut:?}");
    // The row below is neither.
    let whole = clip_of(&frame, 1, 'b');
    assert_eq!((whole.x, whole.x + whole.width), (1.0, 115.0), "{whole:?}");
}

#[test]
fn a_column_zero_icon_reaches_into_a_glass_layers_padding() {
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let frame = root(300, vec![placed(0, window(1, "root", 0))], vec![layer(window(3, "\u{f07b} dir\nfile", 0), 10, 8)]);
    let (children, _) = engine.layout_children(&frame, 1, None).unwrap();
    let child = &children[0];
    // The child's own coordinates: its text area 10..110 in a 120-wide card.
    let clip = clip_of(child, 3, '\u{f07b}');
    assert_eq!((clip.x, clip.x + clip.width), (1.0, 119.0), "{clip:?}");
    assert!(clip.x > 0.0 && clip.x + clip.width < child.width, "the ink stays inside the card: {clip:?}");
    assert_eq!(child.glyphs.iter().find_map(|g| match g { FrameGlyph::Char { char: '\u{f07b}', x, .. } => Some(*x), _ => None }), Some(10.0));
}

#[test]
fn a_painted_border_keeps_its_ink_out() {
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let frame = root(300, vec![placed(0, window(1, "root", 0))], vec![layer(window(3, "\u{f07b} dir", 0), 10, 0)]);
    let (children, _) = engine.layout_children(&frame, 1, None).unwrap();
    let clip = clip_of(&children[0], 3, '\u{f07b}');
    assert_eq!((clip.x, clip.x + clip.width), (10.0, 110.0), "{clip:?}");
}

#[test]
fn side_by_side_windows_keep_their_ink_apart() {
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    // Left window's box 0..116 and its divider 116..117; the right's box
    // 117..233, its border on the first pixel of its left fringe.
    let mut left = window(1, "\u{1F1D}ab", 8);
    left.chrome.right_divider = 1;
    let mut right = window(2, "\u{1F1D}cd", 8);
    right.chrome.border = Some(FaceHandle(0));
    let frame = engine.layout_frame(&root(233, vec![placed(8, left), placed(125, right)], vec![]), 1, None).unwrap().0;
    for (_, clip) in clips(&frame, 1) { assert_eq!((clip.x, clip.x + clip.width), (1.0, 115.0), "{clip:?}"); }
    for (_, clip) in clips(&frame, 2) { assert_eq!((clip.x, clip.x + clip.width), (118.0, 232.0), "{clip:?}"); }
}

#[test]
fn face_paint_keeps_the_text_area() {
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    // A pixel-wide stretch at column 0 boxed 8 pixels in, then a Greek capital.
    let mut boxed = window(1, " \u{1F1D}", 8);
    let mut face = face();
    face.decor = Decor { boxed: Some(BoxLine { vertical: -8, horizontal: -1, color: None, style: 1 }), ..Decor::default() };
    boxed.faces.push(face);
    boxed.text.face_runs = vec![FaceRun { bytes: 0..1, face: FaceHandle(1) }];
    boxed.stretches = vec![Stretch { byte: 0, width: StretchWidth::Width { width: 1, zero_ok: false }, tree: None, rule: None }];
    let frame = engine.layout_frame(&root(116, vec![placed(8, boxed)], vec![]), 1, None).unwrap().0;
    let area = Some(Rect::new(8.0, 0.0, 100.0, 60.0));
    let text: Vec<_> = frame.glyphs.iter().filter(|g| g.row_role() == Some(GlyphRowRole::Text) && g.window_id().is_some_and(|w| w.get() == 1)
        && !matches!(g, FrameGlyph::FringeBitmap { .. } | FrameGlyph::Border { .. })).collect();
    assert!(text.iter().any(|g| matches!(g, FrameGlyph::Stretch { .. })), "{text:?}");
    for glyph in &text { assert_eq!(glyph.clip_rect(), area, "{glyph:?}"); }
    let ink = clip_of(&frame, 1, '\u{1F1D}');
    assert_eq!((ink.x, ink.x + ink.width), (1.0, 115.0), "{ink:?}");
}

#[test]
fn child_frame_cursor_color_overrides_root_and_falls_back() {
    use romacs_display_protocol::Color;
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let root_color = Color::from_pixel(0xdc8a78);
    let child_rgb = [0x88, 0x39, 0xef];
    let child_color = Color::from_pixel(0x8839ef);
    let mut child = layer(window(3, "hello", 0), 10, 8);
    child.cursor_color = Some(child_rgb);
    let snap = root(240, vec![placed(0, window(1, "root", 0))], vec![child]);
    let (children, _) = engine.layout_children(&snap, 1, Some((3, root_color))).unwrap();
    let active = children[0].window_cursors.iter().find(|c| c.active).expect("active child cursor");
    assert_eq!(active.color, child_color);

    let mut fallback = layer(window(3, "hello", 0), 10, 8);
    fallback.cursor_color = None;
    let snap_fb = root(240, vec![placed(0, window(1, "root", 0))], vec![fallback]);
    let (children_fb, _) = engine.layout_children(&snap_fb, 2, Some((3, root_color))).unwrap();
    let active_fb = children_fb[0].window_cursors.iter().find(|c| c.active).expect("fallback child cursor");
    assert_eq!(active_fb.color, root_color);
}

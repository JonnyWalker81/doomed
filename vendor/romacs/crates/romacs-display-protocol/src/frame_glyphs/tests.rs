use super::*;
use crate::face::{FaceAttributes, UnderlineStyle};
use crate::types::{DisplayFrameId, ImageId, Px};

// -----------------------------------------------------------------------
// Helper: assert a Color matches expected RGBA (with tolerance for floats)
// -----------------------------------------------------------------------
fn assert_color_eq(actual: &Color, expected: &Color) {
    assert!(
        (actual.r - expected.r).abs() < 1e-5
            && (actual.g - expected.g).abs() < 1e-5
            && (actual.b - expected.b).abs() < 1e-5
            && (actual.a - expected.a).abs() < 1e-5,
        "Colors differ: actual {:?} vs expected {:?}",
        actual,
        expected,
    );
}

// =======================================================================
// new() - initial state
// =======================================================================

#[test]
fn new_creates_empty_buffer() {
    let buf = FrameGlyphBuffer::new();
    assert!(buf.glyphs.is_empty());
    assert!(buf.faces.is_empty());
    assert!(buf.active_cursor().is_none());
}

#[test]
fn new_has_correct_defaults() {
    let buf = FrameGlyphBuffer::new();
    assert_eq!(buf.width, 0.0);
    assert_eq!(buf.height, 0.0);
    assert_eq!(buf.char_width, 8.0);
    assert_eq!(buf.char_height, 16.0);
    assert_eq!(buf.font_pixel_size, 14.0);
    assert_color_eq(&buf.background, &Color::BLACK);
    assert_eq!(buf.frame_placement.frame().get(), 0);
    assert_eq!(buf.frame_placement.parent(), None);
    assert_eq!(buf.background_alpha, 1.0);
    assert!(!buf.no_accept_focus);
}

#[test]
fn new_is_empty_and_len_zero() {
    let buf = FrameGlyphBuffer::new();
    assert!(buf.is_empty());
    assert_eq!(buf.len(), 0);
}

// =======================================================================
// with_size()
// =======================================================================

#[test]
fn with_size_sets_dimensions() {
    let buf = FrameGlyphBuffer::with_size(1920.0, 1080.0);
    assert_eq!(buf.width, 1920.0);
    assert_eq!(buf.height, 1080.0);
    // Everything else should match new()
    assert!(buf.glyphs.is_empty());
    assert_eq!(buf.char_width, 8.0);
}

#[test]
fn set_face_with_font_registers_baseline_render_face() {
    let mut buf = FrameGlyphBuffer::new();
    let fg = Color::rgb(0.8, 0.7, 0.6);
    let bg = Color::rgb(0.1, 0.2, 0.3);
    let ul = Color::rgb(0.9, 0.1, 0.2);

    buf.set_face_with_font(
        FaceId::new(42),
        fg,
        Some(bg),
        "DejaVu Sans",
        700,
        true,
        18.0,
        3,
        Some(ul),
        1,
        None,
        0,
        None,
        false,
    );

    let face = buf
        .faces
        .get(&FaceId::new(42))
        .expect("face entry should exist");
    assert_eq!(face.id, FaceId::new(42));
    assert_eq!(face.font_family, "DejaVu Sans");
    assert_eq!(face.font_size, 18.0);
    assert_eq!(face.font_weight, 700);
    assert!(face.attributes.contains(FaceAttributes::BOLD));
    assert!(face.attributes.contains(FaceAttributes::ITALIC));
    assert!(face.attributes.contains(FaceAttributes::UNDERLINE));
    assert!(face.attributes.contains(FaceAttributes::STRIKE_THROUGH));
    assert_eq!(face.underline_style, UnderlineStyle::Wave);
    assert_eq!(face.underline_color, Some(ul));
    assert_color_eq(&face.foreground, &fg);
    assert_color_eq(&face.background, &bg);
}

#[test]
fn set_face_uses_current_font_context_for_face_entry() {
    let mut buf = FrameGlyphBuffer::new();
    let fg = Color::rgb(0.4, 0.5, 0.6);

    buf.set_face_with_font(
        FaceId::new(1),
        fg,
        None,
        "Iosevka",
        400,
        false,
        15.0,
        0,
        None,
        0,
        None,
        0,
        None,
        false,
    );
    buf.set_face(
        FaceId::new(2),
        fg,
        None,
        600,
        true,
        0,
        None,
        0,
        None,
        1,
        None,
    );

    let face = buf
        .faces
        .get(&FaceId::new(2))
        .expect("face entry should exist");
    assert_eq!(face.font_family, "Iosevka");
    assert_eq!(face.font_size, 15.0);
    assert_eq!(face.font_weight, 600);
    assert!(face.attributes.contains(FaceAttributes::ITALIC));
    assert!(face.attributes.contains(FaceAttributes::OVERLINE));
}

// =======================================================================
// add_char()
// =======================================================================

#[test]
fn add_char_appends_char_glyph() {
    let mut buf = FrameGlyphBuffer::new();
    buf.add_char('H', 10.0, 20.0, 8.0, 16.0, 12.0, false);

    assert_eq!(buf.len(), 1);
    match &buf.glyphs[0] {
        FrameGlyph::Char {
            char: ch,
            x,
            y,
            width,
            height,
            ascent,
            composed,
            ..
        } => {
            assert_eq!(*ch, 'H');
            assert_eq!(*x, 10.0);
            assert_eq!(*y, 20.0);
            assert_eq!(*width, 8.0);
            assert_eq!(*height, 16.0);
            assert_eq!(*ascent, 12.0);
            assert!(!buf.glyphs[0].row_role().unwrap().is_chrome());
            assert!(composed.is_none());
        }
        other => panic!("Expected Char glyph, got {:?}", other),
    }
}

#[test]
fn cell_rect_returns_glyph_cell_and_none_for_non_cells() {
    let mut buf = FrameGlyphBuffer::new();
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    buf.add_char('A', 30.0, 40.0, 18.0, 33.0, 26.0, false);
    assert_eq!(buf.glyphs[0].cell_rect(), Some((30.0, 40.0, 18.0, 33.0)));

    // A border occupies no cursor cell.
    buf.add_border(0.0, 0.0, 100.0, 100.0, Color::BLACK);
    let border = buf.glyphs.last().expect("border glyph");
    assert_eq!(border.cell_rect(), None);
}

#[test]
fn frame_reports_the_distinct_image_assets_its_presentation_keeps_alive() {
    let mut frame = FrameGlyphBuffer::new();
    frame.add_image(ImageId::new(9), 0.0, 0.0, 16.0, 16.0);
    frame.add_image(ImageId::new(7), 16.0, 0.0, 16.0, 16.0);
    frame.add_image(ImageId::new(9), 32.0, 0.0, 16.0, 16.0);

    let retained = frame
        .referenced_images()
        .collect::<crate::RetainedImageSet>();
    let mut images = retained.iter().collect::<Vec<_>>();
    images.sort_unstable();

    assert_eq!(images, [ImageId::new(7), ImageId::new(9)]);
}

#[test]
fn add_char_uses_current_face_attributes() {
    let mut buf = FrameGlyphBuffer::new();
    let fg = Color::rgb(1.0, 0.0, 0.0);
    let bg = Color::rgb(0.0, 0.0, 1.0);
    buf.set_face(
        FaceId::new(42),
        fg,
        Some(bg),
        700,
        true,
        1,
        Some(Color::GREEN), // underline
        1,
        Some(Color::RED), // strike-through
        1,
        Some(Color::BLUE), // overline
    );
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::ModeLine, None);
    buf.add_char('X', 0.0, 0.0, 8.0, 16.0, 12.0, true);

    match &buf.glyphs[0] {
        FrameGlyph::Char { face_id, .. } => {
            assert_eq!(*face_id, FaceId::new(42));
            // The face-derived attributes are resolved from the face table.
            let rf = buf.resolved_face(*face_id);
            assert_color_eq(&rf.fg, &fg);
            assert_eq!(rf.bg, bg);
            assert_eq!(rf.font_weight, 700);
            assert!(rf.italic);
            assert_eq!(rf.underline, UnderlineStyle::Line);
            assert_eq!(rf.underline_color, Some(Color::GREEN));
            assert!(rf.strike_through);
            assert_eq!(rf.strike_through_color, Some(Color::RED));
            assert!(rf.overline);
            assert_eq!(rf.overline_color, Some(Color::BLUE));
            assert!(buf.glyphs[0].row_role().unwrap().is_chrome());
        }
        other => panic!("Expected Char glyph, got {:?}", other),
    }
}

#[test]
fn add_char_multiple_appends_in_order() {
    let mut buf = FrameGlyphBuffer::new();
    buf.add_char('A', 0.0, 0.0, 8.0, 16.0, 12.0, false);
    buf.add_char('B', 8.0, 0.0, 8.0, 16.0, 12.0, false);
    buf.add_char('C', 16.0, 0.0, 8.0, 16.0, 12.0, false);

    assert_eq!(buf.len(), 3);
    let chars: Vec<char> = buf
        .glyphs
        .iter()
        .map(|g| match g {
            FrameGlyph::Char { char: ch, .. } => *ch,
            _ => panic!("Expected Char"),
        })
        .collect();
    assert_eq!(chars, vec!['A', 'B', 'C']);
}

#[test]
fn add_char_overlay_flag() {
    let mut buf = FrameGlyphBuffer::new();
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::ModeLine, None);
    buf.add_char('M', 0.0, 0.0, 8.0, 16.0, 12.0, true);
    assert!(buf.glyphs[0].row_role().unwrap().is_chrome());

    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    buf.add_char('N', 0.0, 0.0, 8.0, 16.0, 12.0, false);
    assert!(!buf.glyphs[1].row_role().unwrap().is_chrome());
}

// =======================================================================
// add_composed_char()
// =======================================================================

#[test]
fn add_composed_char_stores_text_and_base() {
    let mut buf = FrameGlyphBuffer::new();
    // Emoji ZWJ sequence: family emoji
    let composed_text = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    buf.add_composed_char(
        composed_text,
        '\u{1F468}',
        0.0,
        0.0,
        24.0,
        16.0,
        12.0,
        false,
    );

    assert_eq!(buf.len(), 1);
    match &buf.glyphs[0] {
        FrameGlyph::Char {
            char: ch,
            composed,
            width,
            ..
        } => {
            assert_eq!(*ch, '\u{1F468}');
            assert!(composed.is_some());
            assert_eq!(&**composed.as_ref().unwrap(), composed_text);
            assert_eq!(*width, 24.0);
        }
        other => panic!("Expected Char glyph, got {:?}", other),
    }
}

#[test]
fn add_composed_char_uses_current_face() {
    let mut buf = FrameGlyphBuffer::new();
    let fg = Color::rgb(0.5, 0.5, 0.5);
    buf.set_face(
        FaceId::new(10),
        fg,
        None,
        400,
        false,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    buf.add_composed_char("e\u{0301}", 'e', 0.0, 0.0, 8.0, 16.0, 12.0, false);

    match &buf.glyphs[0] {
        FrameGlyph::Char { face_id, .. } => {
            assert_eq!(*face_id, FaceId::new(10));
            // Colors resolve from the face; a `None` background synthesizes a
            // transparent face background.
            let rf = buf.resolved_face(*face_id);
            assert_color_eq(&rf.fg, &fg);
            assert_eq!(rf.bg, Color::TRANSPARENT);
        }
        other => panic!("Expected Char glyph, got {:?}", other),
    }
}

// =======================================================================
// add_cursor()
// =======================================================================

#[test]
fn add_cursor_appends_window_cursor_visual() {
    let mut buf = FrameGlyphBuffer::new();
    let cursor_color = Color::rgb(0.0, 1.0, 0.0);
    buf.add_cursor(
        DisplayWindowId::new(42),
        100.0,
        200.0,
        2.0,
        16.0,
        CursorStyle::Bar(2.0),
        cursor_color,
    );

    assert!(buf.glyphs.is_empty());
    assert_eq!(buf.window_cursors.len(), 1);
    let cursor = &buf.window_cursors[0];
    assert_eq!(cursor.window_id.get(), 42);
    assert_eq!(cursor.x, 100.0);
    assert_eq!(cursor.y, 200.0);
    assert_eq!(cursor.width, 2.0);
    assert_eq!(cursor.height, 16.0);
    assert_eq!(cursor.style, CursorStyle::Bar(2.0));
    assert_color_eq(&cursor.color, &cursor_color);
}

#[test]
fn add_cursor_all_styles() {
    let mut buf = FrameGlyphBuffer::new();
    let c = Color::WHITE;
    buf.add_cursor(
        DisplayWindowId::new(1),
        0.0,
        0.0,
        8.0,
        16.0,
        CursorStyle::FilledBox,
        c,
    );
    buf.add_cursor(
        DisplayWindowId::new(1),
        0.0,
        0.0,
        8.0,
        16.0,
        CursorStyle::Bar(2.0),
        c,
    );
    buf.add_cursor(
        DisplayWindowId::new(1),
        0.0,
        0.0,
        8.0,
        16.0,
        CursorStyle::Hbar(2.0),
        c,
    );
    buf.add_cursor(
        DisplayWindowId::new(1),
        0.0,
        0.0,
        8.0,
        16.0,
        CursorStyle::Hollow,
        c,
    );

    assert!(buf.glyphs.is_empty());
    assert_eq!(buf.window_cursors.len(), 4);
    let expected = [
        CursorStyle::FilledBox,
        CursorStyle::Bar(2.0),
        CursorStyle::Hbar(2.0),
        CursorStyle::Hollow,
    ];
    for (i, expected_style) in expected.iter().enumerate() {
        assert_eq!(
            buf.window_cursors[i].style, *expected_style,
            "Cursor {} has wrong style",
            i
        );
    }
}

#[test]
fn cursor_visual_is_not_counted_as_overlay_glyph() {
    let mut buf = FrameGlyphBuffer::new();
    buf.add_cursor(
        DisplayWindowId::new(1),
        0.0,
        0.0,
        8.0,
        16.0,
        CursorStyle::FilledBox,
        Color::WHITE,
    );
    assert!(buf.glyphs.is_empty());
    assert_eq!(buf.window_cursors.len(), 1);
}

// =======================================================================
// add_stretch()
// =======================================================================

#[test]
fn add_stretch_appends_stretch_glyph() {
    let mut buf = FrameGlyphBuffer::new();
    let bg = Color::rgb(0.2, 0.2, 0.2);
    buf.add_stretch(0.0, 100.0, 800.0, 16.0, bg, FaceId::new(5), false);

    assert_eq!(buf.len(), 1);
    match &buf.glyphs[0] {
        FrameGlyph::Stretch {
            x,
            y,
            width,
            height,
            bg: stretch_bg,
            face_id,
            ..
        } => {
            assert_eq!(*x, 0.0);
            assert_eq!(*y, 100.0);
            assert_eq!(*width, 800.0);
            assert_eq!(*height, 16.0);
            assert_color_eq(stretch_bg, &bg);
            assert_eq!(*face_id, FaceId::new(5));
            assert!(!buf.glyphs[0].row_role().unwrap().is_chrome());
        }
        other => panic!("Expected Stretch glyph, got {:?}", other),
    }
}

#[test]
fn add_stretch_overlay() {
    let mut buf = FrameGlyphBuffer::new();
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::ModeLine, None);
    buf.add_stretch(0.0, 0.0, 800.0, 20.0, Color::BLUE, FaceId::new(0), true);
    assert!(buf.glyphs[0].row_role().unwrap().is_chrome());
}

// =======================================================================
// set_face() / set_face_with_font()
// =======================================================================

#[test]
fn set_face_affects_subsequent_chars() {
    let mut buf = FrameGlyphBuffer::new();

    // Default face
    buf.add_char('A', 0.0, 0.0, 8.0, 16.0, 12.0, false);

    // Change face
    let red = Color::rgb(1.0, 0.0, 0.0);
    buf.set_face(
        FaceId::new(5),
        red,
        None,
        700,
        true,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    buf.add_char('B', 8.0, 0.0, 8.0, 16.0, 12.0, false);

    // First char uses default face
    match &buf.glyphs[0] {
        FrameGlyph::Char { face_id, .. } => {
            assert_eq!(*face_id, FaceId::new(0));
            let rf = buf.resolved_face(*face_id);
            assert_eq!(rf.font_weight, 400);
            assert!(!rf.italic);
        }
        _ => panic!("Expected Char"),
    }

    // Second char uses newly set face
    match &buf.glyphs[1] {
        FrameGlyph::Char { face_id, .. } => {
            assert_eq!(*face_id, FaceId::new(5));
            let rf = buf.resolved_face(*face_id);
            assert_eq!(rf.font_weight, 700);
            assert!(rf.italic);
            assert_color_eq(&rf.fg, &red);
        }
        _ => panic!("Expected Char"),
    }
}

#[test]
fn set_face_with_font_stores_font_family() {
    let mut buf = FrameGlyphBuffer::new();
    let fg = Color::WHITE;
    buf.set_face_with_font(
        FaceId::new(7),
        fg,
        None,
        "Fira Code",
        400,
        false,
        14.0,
        0,
        None,
        0,
        None,
        0,
        None,
        false,
    );

    // set_face_with_font keeps the face table coherent.
    assert_eq!(buf.faces.get(&FaceId::new(7)).unwrap().font_family, "Fira Code");
}

#[test]
fn set_face_with_font_updates_font_size() {
    let mut buf = FrameGlyphBuffer::new();
    buf.set_face_with_font(
        FaceId::new(1),
        Color::WHITE,
        None,
        "monospace",
        400,
        false,
        24.0,
        0,
        None,
        0,
        None,
        0,
        None,
        false,
    );
    buf.add_char('A', 0.0, 0.0, 12.0, 24.0, 18.0, false);

    match &buf.glyphs[0] {
        FrameGlyph::Char { face_id, .. } => {
            assert_eq!(buf.resolved_face(*face_id).font_size, 24.0);
        }
        _ => panic!("Expected Char"),
    }
}

#[test]
fn set_face_with_font_decoration_attributes() {
    let mut buf = FrameGlyphBuffer::new();
    let ul_color = Color::rgb(1.0, 1.0, 0.0);
    let st_color = Color::rgb(1.0, 0.0, 1.0);
    let ol_color = Color::rgb(0.0, 1.0, 1.0);
    buf.set_face_with_font(
        FaceId::new(3),
        Color::WHITE,
        None,
        "monospace",
        400,
        false,
        14.0,
        3,
        Some(ul_color), // wave underline
        1,
        Some(st_color), // strike-through
        1,
        Some(ol_color), // overline
        false,
    );
    buf.add_char('D', 0.0, 0.0, 8.0, 16.0, 12.0, false);

    match &buf.glyphs[0] {
        FrameGlyph::Char { face_id, .. } => {
            let rf = buf.resolved_face(*face_id);
            assert_eq!(rf.underline, UnderlineStyle::Wave);
            assert_eq!(rf.underline_color, Some(ul_color));
            assert!(rf.strike_through);
            assert_eq!(rf.strike_through_color, Some(st_color));
            assert!(rf.overline);
            assert_eq!(rf.overline_color, Some(ol_color));
        }
        _ => panic!("Expected Char"),
    }
}

// =======================================================================
// set_frame_identity()
// =======================================================================

#[test]
fn set_frame_identity_stores_all_fields() {
    let mut buf = FrameGlyphBuffer::new();
    let border_color = Color::rgb(0.5, 0.5, 0.5);
    buf.set_frame_identity(
        DisplayFrameId::new(0x100),
        DisplayFrameId::new(0x200),
        50.0,
        75.0,
        5,
        true,
        2.0,
        border_color,
        true,
        0.85,
    );

    assert_eq!(buf.frame_placement.frame().get(), 0x100);
    assert_eq!(buf.frame_placement.parent().unwrap().get(), 0x200);
    assert_eq!(buf.frame_placement.outer_in_parent().x(), 50.0);
    assert_eq!(buf.frame_placement.outer_in_parent().y(), 75.0);
    assert_eq!(buf.frame_placement.z_order(), 5);
    assert!(buf.undecorated);
    assert_eq!(buf.border_width, 2.0);
    assert_color_eq(&buf.border_color, &border_color);
    assert!(buf.no_accept_focus);
    assert_eq!(buf.background_alpha, 0.85);
}

#[test]
fn set_frame_identity_root_frame() {
    let mut buf = FrameGlyphBuffer::new();
    buf.set_frame_identity(
        DisplayFrameId::new(0x100),
        DisplayFrameId::new(0), // parent_id 0 = root frame
        0.0,
        0.0,
        0,
        false,
        0.0,
        Color::BLACK,
        false,
        1.0,
    );

    assert_eq!(buf.frame_placement.frame().get(), 0x100);
    assert_eq!(buf.frame_placement.parent(), None);
    assert!(!buf.undecorated);
    assert!(!buf.no_accept_focus);
    assert_eq!(buf.background_alpha, 1.0);
}

// =======================================================================
// WindowCursor::covers()
// =======================================================================

/// A box cursor of window 1 at RECT.
fn box_cursor((x, y, width, height): (f32, f32, f32, f32)) -> WindowCursor {
    WindowCursor {
        window_id: DisplayWindowId::new(1),
        x,
        y,
        width,
        height,
        style: CursorStyle::FilledBox,
        color: Color::WHITE,
        cursor_fg: Color::BLACK,
        active: true,
        char_cell: Some(CharCell { x, width, byte: None }),
    }
}

#[test]
fn covers_the_short_ascent_icon_under_a_tall_header_line() {
    // The mail search buffer: a `:height 1.1' header line 29 px tall,
    // text from y=35 in 26 px rows, and a column-0 icon whose short ascent
    // settles it 4 px down. The cursor's y, 39, is 1.5 rows of 26: the
    // grid row it rounds to holds the next row's glyph, not the icon.
    let mut buf = FrameGlyphBuffer::with_size(400.0, 200.0);
    buf.char_height = 26.0;
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::HeaderLine, None);
    buf.add_char('H', 0.0, 0.0, 10.0, 29.0, 23.0, false);
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    buf.add_char('\u{f0e0}', 0.0, 39.0, 14.0, 22.0, 16.0, false);
    buf.add_char('a', 14.0, 35.0, 10.0, 26.0, 20.0, false);
    buf.add_char('b', 0.0, 61.0, 10.0, 26.0, 20.0, false);
    let cursor = box_cursor((0.0, 39.0, 14.0, 22.0));
    let covered: Vec<char> = buf
        .glyphs
        .iter()
        .filter(|g| cursor.covers(g))
        .filter_map(|g| match g {
            FrameGlyph::Char { char, .. } => Some(*char),
            _ => None,
        })
        .collect();
    assert_eq!(covered, vec!['\u{f0e0}'], "only the icon the box sits on");
}

#[test]
fn covers_no_neighbour_sharing_an_edge_or_another_window() {
    let mut buf = FrameGlyphBuffer::with_size(400.0, 200.0);
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    buf.add_char('a', 10.0, 20.0, 8.0, 16.0, 12.0, false);
    buf.add_char('b', 18.0, 20.0, 8.0, 16.0, 12.0, false);
    buf.add_char('c', 18.0, 36.0, 8.0, 16.0, 12.0, false);
    buf.set_draw_context(DisplayWindowId::new(2), GlyphRowRole::Text, None);
    buf.add_char('d', 18.0, 20.0, 8.0, 16.0, 12.0, false);
    // Float rounding puts the box a hair off its glyph's origin.
    let cursor = box_cursor((18.000_002, 19.999_998, 8.0, 16.0));
    let covered: Vec<bool> = buf.glyphs.iter().map(|g| cursor.covers(g)).collect();
    assert_eq!(covered, vec![false, true, false, false]);
}

/// Which of BUF's characters CURSOR draws inverse.
fn covered(buf: &FrameGlyphBuffer, cursor: &WindowCursor) -> Vec<char> {
    buf.glyphs
        .iter()
        .filter(|g| cursor.covers(g))
        .filter_map(|g| match g {
            FrameGlyph::Char { char, .. } => Some(*char),
            _ => None,
        })
        .collect()
}

#[test]
fn covers_the_partly_scrolled_out_character_its_clamped_box_shows_on() {
    // A left fringe 8 wide and a row scrolled so its first character
    // starts at 5: the cursor clamps to the text's edge, 8, but shows on
    // that character, not the one after it at 15.
    let mut buf = FrameGlyphBuffer::with_size(400.0, 200.0);
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    buf.add_char('a', 5.0, 0.0, 10.0, 16.0, 12.0, false);
    buf.add_char('b', 15.0, 0.0, 10.0, 16.0, 12.0, false);
    let cursor = WindowCursor { char_cell: Some(CharCell { x: 5.0, width: 10.0, byte: None }), ..box_cursor((8.0, 0.0, 10.0, 16.0)) };
    assert_eq!(covered(&buf, &cursor), vec!['a']);
}

#[test]
fn covers_no_line_number_band_character_or_cell_less_point() {
    // An oversized current line number's digit, and a header line's
    // character settled down across the text's top, both at the body
    // character's place.
    let mut buf = FrameGlyphBuffer::with_size(400.0, 200.0);
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::LineNumber, None);
    buf.add_char('7', 20.0, 20.0, 12.0, 16.0, 12.0, false);
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::HeaderLine, None);
    buf.add_char('H', 20.0, 18.0, 8.0, 16.0, 12.0, false);
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    buf.add_char('a', 20.0, 20.0, 8.0, 16.0, 12.0, false);
    let cursor = box_cursor((20.0, 20.0, 8.0, 16.0));
    assert_eq!(covered(&buf, &cursor), vec!['a'], "only the body character");
    let at_eol = WindowCursor { char_cell: None, ..cursor };
    assert!(covered(&buf, &at_eol).is_empty(), "a line's end shows on no character");
}

#[test]
fn covers_one_of_a_zero_width_mark_and_the_character_at_its_place() {
    // `a' U+0301 `B': the mark, zero wide, and B both at 20.
    let mut buf = FrameGlyphBuffer::with_size(400.0, 200.0);
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::Text, None);
    for (at, (ch, x, width)) in [(0_u32, ('a', 10.0, 10.0)), (1, ('\u{301}', 20.0, 0.0)), (3, ('B', 20.0, 10.0))] {
        buf.add_char(ch, x, 0.0, width, 16.0, 12.0, false);
        buf.set_char_bytes(buf.glyphs.len() - 1, Some(at));
    }
    let on = |x: f32, width: f32, byte: u32| WindowCursor { char_cell: Some(CharCell { x, width, byte: Some(byte) }), ..box_cursor((x, 0.0, width.max(1.0), 16.0)) };
    assert_eq!(covered(&buf, &on(20.0, 0.0, 1)), vec!['\u{301}']);
    assert_eq!(covered(&buf, &on(20.0, 10.0, 3)), vec!['B']);
}

#[test]
fn add_cursor_keeps_layout_rect_at_least_a_pixel() {
    let mut buf = FrameGlyphBuffer::new();
    buf.add_cursor(DisplayWindowId::new(1), 3.25, 39.0, 0.0, 22.0, CursorStyle::FilledBox, Color::WHITE);
    assert_eq!(buf.window_cursors[0].rect(), (3.25, 39.0, 1.0, 22.0));
}

// =======================================================================
// add_background()
// =======================================================================

#[test]
fn add_background_adds_glyph() {
    let mut buf = FrameGlyphBuffer::new();
    let bg = Color::rgb(0.15, 0.15, 0.15);
    buf.add_background(10.0, 20.0, 780.0, 560.0, bg);

    assert_eq!(buf.len(), 1);

    match &buf.glyphs[0] {
        FrameGlyph::Background { bounds, color } => {
            assert_eq!(*bounds, Rect::new(10.0, 20.0, 780.0, 560.0));
            assert_color_eq(color, &bg);
        }
        other => panic!("Expected Background glyph, got {:?}", other),
    }
}

// =======================================================================
// add_border()
// =======================================================================

#[test]
fn add_border_appends_border_glyph() {
    let mut buf = FrameGlyphBuffer::new();
    let border_color = Color::rgb(0.3, 0.3, 0.3);
    buf.add_border(400.0, 0.0, 1.0, 600.0, border_color);

    assert_eq!(buf.len(), 1);
    match &buf.glyphs[0] {
        FrameGlyph::Border {
            x,
            y,
            width,
            height,
            color,
            ..
        } => {
            assert_eq!(*x, 400.0);
            assert_eq!(*y, 0.0);
            assert_eq!(*width, 1.0);
            assert_eq!(*height, 600.0);
            assert_color_eq(color, &border_color);
        }
        other => panic!("Expected Border glyph, got {:?}", other),
    }
}

#[test]
fn border_glyph_is_not_overlay() {
    let mut buf = FrameGlyphBuffer::new();
    buf.add_border(0.0, 0.0, 1.0, 100.0, Color::WHITE);
    assert!(!buf.glyphs[0].row_role().unwrap().is_chrome());
}

// =======================================================================
// add_image()
// =======================================================================

#[test]
fn add_image_appends_image_glyph() {
    let mut buf = FrameGlyphBuffer::new();
    buf.add_image(ImageId::new(42), 100.0, 200.0, 320.0, 240.0);

    assert_eq!(buf.len(), 1);
    match &buf.glyphs[0] {
        FrameGlyph::Image {
            slot_id,
            image_id,
            x,
            y,
            width,
            height,
            ..
        } => {
            assert_eq!(
                *slot_id,
                Some(DisplaySlotId::from_pixels(
                    DisplayWindowId::new(0),
                    Px(100.0),
                    Px(200.0),
                    Px(buf.char_width),
                    Px(buf.char_height)
                ))
            );
            assert_eq!(image_id.get(), 42);
            assert_eq!(*x, 100.0);
            assert_eq!(*y, 200.0);
            assert_eq!(*width, 320.0);
            assert_eq!(*height, 240.0);
        }
        other => panic!("Expected Image glyph, got {:?}", other),
    }
}


// =======================================================================
// add_scroll_bar()
// =======================================================================

#[test]
fn add_scroll_bar_appends_scrollbar_glyph() {
    let mut buf = FrameGlyphBuffer::new();
    let track = Color::rgb(0.1, 0.1, 0.1);
    let thumb = Color::rgb(0.5, 0.5, 0.5);
    buf.add_scroll_bar(
        false, 790.0, 0.0, 10.0, 600.0, 5, 20, 100, 50.0, 100.0, track, thumb,
    );

    assert_eq!(buf.len(), 1);
    match &buf.glyphs[0] {
        FrameGlyph::ScrollBar {
            window_id,
            row_role,
            clip_rect,
            horizontal,
            x,
            y,
            width,
            height,
            position,
            portion,
            whole,
            thumb_start,
            thumb_size,
            track_color,
            thumb_color,
        } => {
            assert_eq!(window_id.get(), 0);
            assert_eq!(*row_role, GlyphRowRole::Text);
            assert_eq!(*clip_rect, None);
            assert!(!*horizontal);
            assert_eq!(*x, 790.0);
            assert_eq!(*y, 0.0);
            assert_eq!(*width, 10.0);
            assert_eq!(*height, 600.0);
            assert_eq!(*position, 5);
            assert_eq!(*portion, 20);
            assert_eq!(*whole, 100);
            assert_eq!(*thumb_start, 50.0);
            assert_eq!(*thumb_size, 100.0);
            assert_color_eq(track_color, &track);
            assert_color_eq(thumb_color, &thumb);
        }
        other => panic!("Expected ScrollBar glyph, got {:?}", other),
    }
}

// =======================================================================
// Full frame simulation: realistic multi-window frame
// =======================================================================

#[test]
fn full_frame_simulation() {
    let frame_bg = Color::rgb(0.12, 0.12, 0.12);
    let mut buf = FrameGlyphBuffer::with_size(1920.0, 1080.0);
    buf.background = frame_bg;
    buf.set_frame_identity(
        DisplayFrameId::new(0x1),
        DisplayFrameId::new(0),
        0.0,
        0.0,
        0,
        false,
        0.0,
        Color::BLACK,
        false,
        1.0,
    );

    // Window 1: left pane background
    let win_bg = Color::rgb(0.13, 0.13, 0.13);
    buf.add_background(0.0, 0.0, 960.0, 1060.0, win_bg);

    // Window 1: some text
    let text_fg = Color::rgb(0.87, 0.87, 0.87);
    buf.set_face_with_font(
        FaceId::new(0),
        text_fg,
        None,
        "Iosevka",
        400,
        false,
        14.0,
        0,
        None,
        0,
        None,
        0,
        None,
        false,
    );
    for (i, ch) in "Hello, Romacs!".chars().enumerate() {
        buf.add_char(ch, i as f32 * 8.0, 0.0, 8.0, 16.0, 12.0, false);
    }

    // Window 1: cursor
    buf.add_cursor(
        DisplayWindowId::new(1),
        15.0 * 8.0,
        0.0,
        2.0,
        16.0,
        CursorStyle::Bar(2.0),
        Color::WHITE,
    );
    buf.window_cursors.push(WindowCursor {
        window_id: DisplayWindowId::new(1),
        x: 15.0 * 8.0,
        y: 0.0,
        width: 2.0,
        height: 16.0,
        style: CursorStyle::Bar(2.0),
        color: Color::WHITE,
        cursor_fg: Color::BLACK,
        active: true,
        char_cell: None,
    });

    // Vertical border
    buf.add_border(960.0, 0.0, 1.0, 1060.0, Color::rgb(0.3, 0.3, 0.3));

    // Window 2: right pane background
    buf.add_background(961.0, 0.0, 959.0, 1060.0, win_bg);

    // Mode-line (overlay)
    let ml_bg = Color::rgb(0.2, 0.2, 0.3);
    buf.set_face(
        FaceId::new(10),
        Color::WHITE,
        Some(ml_bg),
        700,
        false,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    buf.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::ModeLine, None);
    buf.add_stretch(0.0, 1060.0, 1920.0, 20.0, ml_bg, FaceId::new(10), true);

    assert_eq!(
        buf.glyphs
            .iter()
            .filter(|glyph| matches!(glyph, FrameGlyph::Char { .. }))
            .count(),
        14
    );
    assert_eq!(buf.len(), 18);
    // One decorative cursor from add_cursor plus the active cursor from
    // an active one (both window 1) live in the same unified list.
    assert_eq!(buf.window_cursors.len(), 2);
    assert!(buf.active_cursor().is_some());
    assert_eq!(buf.frame_placement.frame().get(), 0x1);
    assert_eq!(buf.width, 1920.0);
    assert_eq!(buf.height, 1080.0);

    // Verify chrome row count
    let chrome_count = buf
        .glyphs
        .iter()
        .filter(|g| g.row_role().is_some_and(GlyphRowRole::is_chrome))
        .count();
    assert_eq!(chrome_count, 1); // just the mode-line stretch
}

// --- StipplePattern: built-in bitmaps + XBM parsing --------------------

#[test]
fn stipple_builtin_named_bitmaps_match_x11() {
    // Values verified against X11 /usr/include/X11/bitmaps and GNU src/bitmaps.
    assert_eq!(
        StipplePattern::builtin("gray3"),
        Some(StipplePattern {
            width: 4,
            height: 4,
            bits: vec![0x01, 0x00, 0x04, 0x00]
        })
    );
    assert_eq!(
        StipplePattern::builtin("gray1"),
        Some(StipplePattern {
            width: 2,
            height: 2,
            bits: vec![0x01, 0x02]
        })
    );
    assert_eq!(
        StipplePattern::builtin("light_gray").map(|p| (p.width, p.height)),
        Some((4, 2))
    );
    assert_eq!(StipplePattern::builtin("not-a-bitmap"), None);
}


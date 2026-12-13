//! U+2026 where its font paints it wider than the one column `string-width`
//! counts: shown in Romacs Icons' one-column ellipsis, alike in a window,
//! its measure and a band. Under `cfg(test)` every window is also laid out
//! whole and the two must agree (`Store::check`).
use crate::LayoutEngine;
use romacs_display_protocol::{FrameGlyph, FrameGlyphBuffer, frame_glyphs::GlyphRowRole};
use romacs_layout_input::{BandMarks, BandStretches, CursorKinds, Decor, Face, FaceHandle, FontAlternativeState, FontDef, FontSelectionState,
    Fontset, FontsetMode, FontsetState, FontsetTarget, FrameChrome, FrameSnapshot, Hscroll, LineWrap, MeasureInput, NoFont, OneColumn,
    PaneHeaderSnapshot, PaneHeaders, PlacedWindowSnapshot, TextSlice, UnderlineRules, WindowChrome, WindowSnapshot};
use std::sync::Arc;

fn register_icons() {
    // The GUI host registers Romacs Icons at startup (vm-gui fonts.rs).
    let file = romacs_icon_font::file_in(&std::env::temp_dir().join("romacs-layout-icons")).unwrap();
    assert!(romacs_font::register_font_file(&file));
}

fn face(family: &str) -> Face {
    Face { decor: Decor::default(), foreground: [220; 3], background: [10; 3], family: family.into(), pixel_size: 16.0, weight: 400, italic: false, width: 5 }
}

fn text(utf8: &str) -> TextSlice {
    TextSlice { extends: vec![], utf8: utf8.into(), face_runs: vec![], raw: vec![] }
}

/// `(set-fontset-font t #x2026 FAMILY)`: the ellipsis from `family` whatever
/// the face's font, in a frame whose own fontset is GNU's `fontset_from_font`.
fn ellipsis_from(family: &str) -> Arc<FontsetState> {
    let mut rules = Fontset::new("default");
    rules.add(FontsetTarget::Range(0x2026, 0x2026), Some(Arc::new(FontDef::family(family))), FontsetMode::Prepend);
    let mut frame = Fontset::new("startup");
    let any = FontDef { registry: Some("iso10646-1".into()), ..FontDef::default() };
    frame.add(FontsetTarget::Fallback, Some(Arc::new(any)), FontsetMode::Overwrite);
    Arc::new(FontsetState::new(rules.into(), frame.into(), Arc::default(), 0, 1))
}

fn frame(utf8: &str, family: &str, fontsets: Arc<FontsetState>) -> FrameSnapshot {
    let snapshot = WindowSnapshot { wrap_prefixes: vec![], underline_rules: UnderlineRules::default(), band_stretches: BandStretches::default(), header_line_rule: None,
        id: 1, width: 300, height: 100, start_byte: 0, point_byte: 0, buffer_version: 1, text: text(utf8),
        mode_line: None, mode_line_face: FaceHandle(0), header_line: None, header_line_face: FaceHandle(0),
        vscroll_px: 0, hscroll: Hscroll::default(), tab_width: 8, wrap: LineWrap::default(), cursor_off: false, cursor: CursorKinds::default(),
        stretches: vec![], images: vec![], wrap_flips: vec![], line_numbers: None, chrome: WindowChrome::default(), faces: vec![face(family)] };
    let header = PaneHeaderSnapshot { window: 1, x: 0, y: 100, width: 300, height: 20, text: text(utf8), face: FaceHandle(0),
        marks: BandMarks::default(), shape: romacs_layout_input::HeaderShape::Pill, rule: None, accent: None };
    FrameSnapshot { font_selection: FontSelectionState::default(), font_alternatives: FontAlternativeState::default(), fontsets, no_font: NoFont::default(),
        width: 300, height: 120, windows: vec![PlacedWindowSnapshot { buffer_id: None, x: 0, y: 0, snapshot }],
        background_alpha: 1.0, children: vec![], tab_bar: None, pane_headers: Some(PaneHeaders { faces: vec![face(family)], headers: vec![header] }), chrome: FrameChrome::default() }
}

/// Each character ROLE's row draws, with its x and advance.
fn drawn(frame: &FrameGlyphBuffer, role: GlyphRowRole) -> Vec<(char, f32, f32)> {
    frame.glyphs.iter().filter_map(|glyph| match glyph {
        FrameGlyph::Char { row_role, char, x, width, .. } if *row_role == role => Some((*char, *x, *width)),
        _ => None,
    }).collect()
}

/// The family of the font the ellipsis is bound to in the text's face.
fn ellipsis_family(frame: &FrameGlyphBuffer) -> String {
    let glyph = frame.char_fonts.values().find_map(|chars| chars.get(&'\u{2026}')).expect("the ellipsis is bound");
    frame.fonts[&glyph.resolved_font_id].family.clone()
}

/// The text's advances and heights as `string-pixel-width` measures them.
fn measure(engine: &mut LayoutEngine, snapshot: &FrameSnapshot) -> Vec<(u32, u32)> {
    let window = &snapshot.windows[0].snapshot;
    let input = MeasureInput { font_selection: FontSelectionState::default(), font_alternatives: FontAlternativeState::default(),
        fontsets: snapshot.fontsets.clone(), no_font: NoFont::default(), faces: window.faces.clone(), text: window.text.clone() };
    engine.measure(&input, &OneColumn).unwrap().glyphs
}

#[test]
fn an_ellipsis_painted_wider_than_its_column_takes_one() {
    register_icons();
    // Liberation Sans's ellipsis is an em wide, Liberation Mono's column 0.6.
    let snapshot = frame("a\u{2026}b", "Liberation Mono", ellipsis_from("Liberation Sans"));
    let mut engine = LayoutEngine::new().unwrap();
    let (painted, _) = engine.layout_frame(&snapshot, 1, None).unwrap();
    assert_eq!(ellipsis_family(&painted), romacs_icon_font::FAMILY);
    for role in [GlyphRowRole::Text, GlyphRowRole::TabLine] {
        let row = drawn(&painted, role);
        assert_eq!(row.iter().map(|c| c.0).collect::<String>(), "a\u{2026}b", "{role:?}");
        assert!((row[1].2 - row[0].2).abs() < 1e-3, "{role:?}: one column {row:?}");
        assert!((row[2].1 - (row[0].1 + 2.0 * row[0].2)).abs() < 1e-3, "{role:?}: b in the third column {row:?}");
    }
    let measured = measure(&mut engine, &snapshot);
    let row = drawn(&painted, GlyphRowRole::Text);
    assert!(measured.iter().zip(&row).all(|(m, c)| (f64::from(m.0) - f64::from(c.2.round())).abs() < 1e-3), "{measured:?} vs {row:?}");
    assert!(measured[1].1 <= measured[0].1, "no taller row: {measured:?}");
}

#[test]
fn an_ellipsis_its_font_paints_in_a_column_or_in_proportional_text_is_its_own() {
    register_icons();
    let mut engine = LayoutEngine::new().unwrap();
    let (mono, _) = engine.layout_frame(&frame("a\u{2026}b", "Liberation Mono", Arc::default()), 1, None).unwrap();
    assert_eq!(ellipsis_family(&mono), "Liberation Mono");
    let (sans, _) = engine.layout_frame(&frame("a\u{2026}b", "Liberation Sans", Arc::default()), 2, None).unwrap();
    assert_eq!(ellipsis_family(&sans), "Liberation Sans");
    let row = drawn(&sans, GlyphRowRole::Text);
    assert!(row[1].2 > 1.1 * row[0].2, "its own em: {row:?}");
}

/// Iosevka, where the trouble was seen: its ellipsis two columns, a column
/// 0.5 em, here 11 pixels. Romacs bundles it, as the GUI host registers it.
#[test]
fn iosevka_s_ellipsis_takes_one_column_and_no_taller_row() {
    register_icons();
    assert!(romacs_font::register_font_file(&std::path::Path::new(env!("CARGO_WORKSPACE_DIR")).join("assets/fonts/Iosevka-Regular.ttf")));
    let iosevka = |utf8: &str| {
        let mut snapshot = frame(utf8, "Iosevka", Arc::default());
        snapshot.windows[0].snapshot.faces[0].pixel_size = 22.0;
        snapshot
    };
    let mut engine = LayoutEngine::new().unwrap();
    let (painted, _) = engine.layout_frame(&iosevka("a\u{2026}b"), 1, None).unwrap();
    assert_eq!(ellipsis_family(&painted), romacs_icon_font::FAMILY);
    let row = drawn(&painted, GlyphRowRole::Text);
    assert!((row[1].2 - row[0].2).abs() < 1e-3, "one column: {row:?}");
    assert!((row[2].1 - (row[0].1 + 2.0 * row[0].2)).abs() < 1e-3, "b in the third column: {row:?}");
    let measured = measure(&mut engine, &iosevka("a\u{2026}b"));
    assert!((f64::from(measured[1].0) - f64::from(row[0].2.round())).abs() < 1e-3);
    assert!(measured[1].1 <= measured[0].1, "no taller than the face: {measured:?}");
    // The row is as tall, and its baseline where, as without the ellipsis,
    // and the ellipsis cell itself fills the full face height (no highlight notch).
    let (plain, _) = LayoutEngine::new().unwrap().layout_frame(&iosevka("ab"), 1, None).unwrap();
    let glyph_box = |frame: &FrameGlyphBuffer, target: char| frame.glyphs.iter().find_map(|glyph| match glyph {
        FrameGlyph::Char { row_role: GlyphRowRole::Text, char: ch, y, height, ascent, .. } if *ch == target => Some((*y, *height, *ascent)),
        _ => None,
    });
    assert_eq!(glyph_box(&painted, 'a'), glyph_box(&plain, 'a'));
    assert_eq!(glyph_box(&painted, '\u{2026}'), glyph_box(&painted, 'a'));
}

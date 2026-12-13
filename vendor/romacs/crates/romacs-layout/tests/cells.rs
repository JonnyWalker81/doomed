//! A batch session's layout (`LayoutEngine::cells`): rows of a cell's
//! height, each character as many cells wide as the width rule it is given
//! says, the continuation glyph taking the last column of a window without
//! fringes, and lines laid out under another rule laid out again.
use romacs_layout_input::{BandStretches, Columns, CursorKinds, Decor, Face, FaceHandle, FontAlternativeState, FontSelectionState, FontsetState,
    FrameChrome, FrameSnapshot, Hscroll, LineWrap, MeasureInput, NoFont, PlacedWindowSnapshot, TextSlice, UnderlineRules, WindowChrome, WindowSnapshot};

/// CJK characters WIDE columns, the rest one, under rule KEY.
struct Rule { wide: u32, key: u64 }
impl Columns for Rule {
    fn key(&self) -> u64 { self.key }
    fn columns(&self, ch: char) -> u32 { if ('\u{4e00}'..='\u{9fff}').contains(&ch) { self.wide } else { 1 } }
}

/// TEXT in a window ten cells wide, its rows' starts.
fn rows(engine: &mut romacs_layout::LayoutEngine, text: &str, rule: &Rule) -> Vec<(usize, f32, f32)> {
    let face = Face { decor: Decor::default(), foreground: [255; 3], background: [0; 3], family: "no such family".into(), pixel_size: 16.0, weight: 400, italic: false, width: 5 };
    let snapshot = WindowSnapshot { wrap_prefixes: vec![], underline_rules: UnderlineRules::default(), band_stretches: BandStretches::default(), header_line_rule: None,
        id: 1, width: 10, height: 100, start_byte: 0, point_byte: 0, buffer_version: 1,
        text: TextSlice { extends: vec![], utf8: text.into(), face_runs: vec![], raw: vec![] },
        mode_line: None, mode_line_face: FaceHandle(0), header_line: None, header_line_face: FaceHandle(0),
        vscroll_px: 0, hscroll: Hscroll::default(), tab_width: 8, wrap: LineWrap::default(),
        cursor_off: false, cursor: CursorKinds::default(), stretches: vec![], images: vec![], wrap_flips: vec![], line_numbers: None, faces: vec![face],
        chrome: WindowChrome::default() };
    let frame = FrameSnapshot { font_selection: FontSelectionState::default(), font_alternatives: FontAlternativeState::default(), fontsets: std::sync::Arc::new(FontsetState::default()), no_font: NoFont::default(),
        width: 10, height: 100, windows: vec![PlacedWindowSnapshot { buffer_id: None, x: 0, y: 0, snapshot }], background_alpha: 1.0, children: vec![], tab_bar: None,
        chrome: FrameChrome::default(), pane_headers: None };
    let ends = engine.lay_out(&frame, rule).unwrap();
    ends[0].rows.iter().map(|row| (row.start, row.y, row.height)).collect()
}

#[test]
fn cells_wrap_at_the_last_column_by_the_rule_given() {
    let mut engine = romacs_layout::LayoutEngine::cells(1, 1);
    let text = "0123456789abc\n中中中中中x";
    // Nine characters and the continuation glyph; four wide characters,
    // as the fifth would reach the glyph's column.
    let wide = rows(&mut engine, text, &Rule { wide: 2, key: 1 });
    assert_eq!(wide, vec![(0, 0.0, 1.0), (9, 1.0, 1.0), (14, 2.0, 1.0), (26, 3.0, 1.0)]);
    // Another rule: the line is laid out again, not served as it was.
    let narrow = rows(&mut engine, text, &Rule { wide: 1, key: 2 });
    assert_eq!(narrow, vec![(0, 0.0, 1.0), (9, 1.0, 1.0), (14, 2.0, 1.0)]);
    assert!(engine.font_inputs().is_empty(), "a layout in cells opens no font");
}

#[test]
fn cells_measure_each_character_by_the_rule() {
    let mut engine = romacs_layout::LayoutEngine::cells(20, 10);
    let face = Face { decor: Decor::default(), foreground: [255; 3], background: [0; 3], family: String::new(), pixel_size: 16.0, weight: 400, italic: false, width: 5 };
    let input = MeasureInput { font_selection: FontSelectionState::default(), font_alternatives: FontAlternativeState::default(),
        fontsets: std::sync::Arc::new(FontsetState::default()), no_font: NoFont::default(), faces: vec![face], text: TextSlice { extends: vec![], utf8: "a中\n".into(), face_runs: vec![], raw: vec![] } };
    let measured = engine.measure(&input, &Rule { wide: 2, key: 1 }).unwrap();
    assert_eq!(measured.glyphs, vec![(10, 20), (20, 20), (0, 20)]);
    assert_eq!(measured.face_heights, vec![20]);
}

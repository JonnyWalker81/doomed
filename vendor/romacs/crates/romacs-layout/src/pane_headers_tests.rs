//! Pane headers painted in their windows' tab-line slots. Under
//! `cfg(test)` a frame laid out from the last one is also laid out whole
//! and the two must agree (`Store::check`).
use crate::LayoutEngine;
use romacs_display_protocol::frame_glyphs::{GlyphRowRole, RuleStyle};
use romacs_display_protocol::{DisplayWindowId, FrameGlyph, FrameGlyphBuffer};
use romacs_layout_input::{BandMarks, BandStretches, CursorKinds, Decor, Face, FaceHandle, FontAlternativeState, FontSelectionState, FontsetState,
    FrameChrome, FrameSnapshot, HeaderShape, Hscroll, LineWrap, NoFont, PaneHeaderSnapshot, PaneHeaders, Pill, PlacedWindowSnapshot, BAND_PAD, Segment,
    TextSlice, UnderlineRules, WindowChrome, WindowSnapshot};

const ACTIVE: [u8; 3] = [10; 3];
const INACTIVE: [u8; 3] = [40; 3];

fn face(background: [u8; 3], foreground: [u8; 3]) -> Face {
    Face { decor: Decor::default(), foreground, background, family: "Liberation Mono".into(), pixel_size: 16.0, weight: 400, italic: false, width: 5 }
}

fn text(utf8: &str) -> TextSlice {
    TextSlice { extends: vec![], utf8: utf8.into(), face_runs: vec![], raw: vec![] }
}

fn window(id: u64, x: u32) -> PlacedWindowSnapshot {
    let snapshot = WindowSnapshot { wrap_prefixes: vec![], underline_rules: UnderlineRules::default(), band_stretches: BandStretches::default(), header_line_rule: None,
        id, width: 300, height: 100, start_byte: 0, point_byte: 0, buffer_version: 1, text: text("hello"),
        mode_line: None, mode_line_face: FaceHandle(0), header_line: None, header_line_face: FaceHandle(0),
        vscroll_px: 0, hscroll: Hscroll::default(), tab_width: 8, wrap: LineWrap::default(), cursor_off: false, cursor: CursorKinds::default(),
        stretches: vec![], images: vec![], wrap_flips: vec![], line_numbers: None, chrome: WindowChrome::default(), faces: vec![face(ACTIVE, [220; 3])] };
    PlacedWindowSnapshot { buffer_id: None, x, y: 20, snapshot }
}

/// WINDOW's header at X: a pilled name, the right-align marker and a
/// right zone, in face FACE (0 active, 1 inactive) with the rule face 2.
fn header(window: u64, x: u32, face: u32, name: &str) -> PaneHeaderSnapshot {
    let utf8 = format!("{name} vc");
    let n = name.len();
    let pill = Pill { background: [90, 60, 30], radius: 4, foreground: None, border: None };
    let segments = vec![
        Segment { bytes: 0..n, name: "tab".into(), pill: Some(pill) },
        Segment { bytes: n..n + 1, name: "right-align".into(), pill: None },
        Segment { bytes: n + 1..n + 3, name: "vc".into(), pill: None },
    ];
    PaneHeaderSnapshot { window, x, y: 0, width: 300, height: 20, text: text(&utf8), face: FaceHandle(face),
        marks: BandMarks { segments, icons: vec![] }, shape: HeaderShape::Pill, rule: Some(FaceHandle(2)), accent: None }
}

fn frame(headers: Vec<PaneHeaderSnapshot>) -> FrameSnapshot {
    let windows = vec![window(1, 0), window(2, 300)];
    let chrome = FrameChrome { border: Some([80; 3]), selected: 1, ..FrameChrome::default() };
    let pane_headers = PaneHeaders { faces: vec![face(ACTIVE, [220; 3]), face(INACTIVE, [180; 3]), face(ACTIVE, [128; 3])], headers };
    FrameSnapshot { font_selection: FontSelectionState::default(), font_alternatives: FontAlternativeState::default(),
        fontsets: std::sync::Arc::new(FontsetState::default()), no_font: NoFont::default(), width: 600, height: 120, windows,
        background_alpha: 1.0, children: vec![], tab_bar: None, pane_headers: Some(pane_headers), chrome }
}

fn two_panes() -> FrameSnapshot { frame(vec![header(1, 0, 0, "main.rs"), header(2, 300, 1, "lib.rs")]) }

fn paint(snapshot: &FrameSnapshot) -> FrameGlyphBuffer {
    LayoutEngine::new().unwrap().layout_frame(snapshot, 1, None).unwrap().0
}

/// The characters WINDOW's tab line draws.
fn tab_line(frame: &FrameGlyphBuffer, window: i64) -> String {
    frame.glyphs.iter().filter_map(|glyph| match glyph {
        FrameGlyph::Char { row_role: GlyphRowRole::TabLine, window_id, char, .. } if *window_id == DisplayWindowId::new(window) => Some(*char),
        _ => None,
    }).collect()
}

fn hairlines(frame: &FrameGlyphBuffer) -> Vec<(DisplayWindowId, f32, f32)> {
    frame.glyphs.iter().filter_map(|glyph| match glyph {
        FrameGlyph::Stretch { row_role: GlyphRowRole::TabLine, rule: Some(RuleStyle::Hairline), window_id, x, width, .. } => Some((*window_id, *x, *width)),
        _ => None,
    }).collect()
}

#[test]
fn each_window_paints_its_header_as_its_tab_line() {
    let painted = paint(&two_panes());
    assert_eq!(tab_line(&painted, 1), "main.rsvc");
    assert_eq!(tab_line(&painted, 2), "lib.rsvc");
}

#[test]
fn headers_on_one_background_publish_its_palette_once() {
    let one = frame(vec![header(1, 0, 1, "main.rs")]);
    let both = frame(vec![header(1, 0, 1, "main.rs"), header(2, 300, 1, "lib.rs")]);
    assert_eq!(paint(&one).faces.len(), paint(&both).faces.len());
    // Another background is another copy of the palette.
    assert_eq!(paint(&two_panes()).faces.len(), paint(&both).faces.len() + 3);
}

#[test]
fn a_hairline_spans_the_right_align_room_short_of_either_end() {
    let painted = paint(&two_panes());
    let lines = hairlines(&painted);
    assert_eq!(lines.iter().map(|l| l.0).collect::<Vec<_>>(), [DisplayWindowId::new(1), DisplayWindowId::new(2)]);
    let (_, x, width) = lines[0];
    let column = tab_line_advance(&painted);
    assert!((x - (BAND_PAD + 7.0 * column + 8.0)).abs() < 0.01, "{x}");
    assert!((x + width - (300.0 - BAND_PAD - 2.0 * column - 8.0)).abs() < 0.01, "{width}");
    // A room leaving a line under 56 pixels has none: no stray dash.
    let fit = std::iter::successors(Some(column), |w| Some(w + column)).take_while(|w| *w <= 300.0 - 2.0 * BAND_PAD).count();
    let full = frame(vec![header(1, 0, 0, &"m".repeat(fit - 2))]);
    assert!(hairlines(&paint(&full)).is_empty());
    let inner = 300.0 - 2.0 * BAND_PAD;
    let speck = (1..u16::try_from(fit).unwrap()).find(|&n| { let line = inner - f32::from(n + 2) * column - 2.0 * 8.0; line > 0.0 && line < 56.0 }).expect("a name leaving a dash");
    assert!(hairlines(&paint(&frame(vec![header(1, 0, 0, &"m".repeat(usize::from(speck)))]))).is_empty(), "{speck}");
    assert!(hairlines(&paint(&two_panes())).iter().all(|&(_, _, width)| width >= 56.0));
}

fn tab_line_advance(frame: &FrameGlyphBuffer) -> f32 {
    frame.glyphs.iter().find_map(|glyph| match glyph { FrameGlyph::Char { row_role: GlyphRowRole::TabLine, width, .. } => Some(*width), _ => None }).unwrap()
}

#[test]
fn a_pill_is_inset_from_the_header_top_and_bottom() {
    let painted = paint(&two_panes());
    let pill = painted.rounded_fills.iter().find(|fill| fill.bounds.x < 300.0).unwrap();
    assert_eq!((pill.bounds.y, pill.bounds.height), (4.0, 10.0));
}

/// Each header of SNAPSHOT its row's height and its shape's room tall, as
/// the VM makes it, and that row's height.
fn fitted(mut snapshot: FrameSnapshot) -> (FrameSnapshot, f32) {
    let line = tab_line_glyph(&paint(&snapshot)).1;
    for header in &mut snapshot.pane_headers.as_mut().unwrap().headers { header.height = (line + header.shape.room() as f32).round() as u32; }
    (snapshot, line)
}

/// A pill clears the pane's edge above by 4 px and the body below by 6,
/// holds its whole row with its text centred in it, and the hairline runs
/// along its midline.
#[test]
fn a_headers_text_is_centred_in_its_pill_and_the_pill_sits_high() {
    let (snapshot, line) = fitted(two_panes());
    let height = (line + HeaderShape::Pill.room() as f32).round();
    let painted = paint(&snapshot);
    let (y, glyph) = tab_line_glyph(&painted);
    let pill = painted.rounded_fills.iter().find(|fill| fill.bounds.x < 300.0).unwrap().bounds;
    assert_eq!((pill.y, height - (pill.y + pill.height)), (4.0, 6.0), "{pill:?} in {height}");
    assert!(((y - pill.y) - (pill.y + pill.height - (y + glyph))).abs() <= 1.0, "centred in {pill:?}: {y}+{glyph}");
    assert!(pill.y <= y && y + glyph <= pill.y + pill.height, "the pill holds the row: {pill:?}, {y}+{glyph}");
    let rule = painted.glyphs.iter().find_map(|glyph| match glyph {
        FrameGlyph::Stretch { row_role: GlyphRowRole::TabLine, rule: Some(RuleStyle::Hairline), y, height, .. } => Some(y + height / 2.0), _ => None,
    }).unwrap();
    assert!((rule - (pill.y + pill.height / 2.0)).abs() < 0.01, "the hairline on the pill's midline: {rule}");
}

/// A strip's text is centred in it, and a 1 px line in its rule's colour
/// runs along its bottom edge, the pane's width; no hairline crosses it.
#[test]
fn a_strip_is_ruled_off_the_body_below_it() {
    let mut snapshot = two_panes();
    for header in &mut snapshot.pane_headers.as_mut().unwrap().headers { header.shape = HeaderShape::Strip; }
    let (snapshot, _) = fitted(snapshot);
    let painted = paint(&snapshot);
    let height = snapshot.pane_headers.as_ref().unwrap().headers[0].height as f32;
    let (y, glyph) = tab_line_glyph(&painted);
    assert!((y - (height - (y + glyph))).abs() <= 1.0, "centred: {y}+{glyph} in {height}");
    assert!(hairlines(&painted).is_empty());
    let edges: Vec<_> = painted.glyphs.iter().filter_map(|glyph| match glyph {
        FrameGlyph::Background { bounds, color } if (bounds.height - 1.0).abs() < 0.01 && (bounds.y - (height - 1.0)).abs() < 0.01 => Some((bounds.x, bounds.width, *color)),
        _ => None,
    }).collect();
    let rule = crate::color([128; 3]);
    assert_eq!(edges, [(0.0, 300.0, rule), (300.0, 300.0, rule)]);
}

/// The first tab-line character's top and height.
fn tab_line_glyph(frame: &FrameGlyphBuffer) -> (f32, f32) {
    frame.glyphs.iter().find_map(|glyph| match glyph { FrameGlyph::Char { row_role: GlyphRowRole::TabLine, y, height, .. } => Some((*y, *height)), _ => None }).unwrap()
}

#[test]
fn a_panes_box_holds_its_header() {
    let painted = paint(&two_panes());
    let boxes: Vec<_> = painted.panes.iter().map(|pane| (pane.bounds.x, pane.bounds.y, pane.bounds.height)).collect();
    assert_eq!(boxes, [(0.0, 0.0, 120.0), (300.0, 0.0, 120.0)]);
}

#[test]
fn a_moved_point_and_a_new_header_paint_as_a_whole_frame_does() {
    for shape in [HeaderShape::Pill, HeaderShape::Strip] { moved_point_and_new_header(shape); }
}

/// SNAPSHOT's headers all of SHAPE.
fn shaped(mut snapshot: FrameSnapshot, shape: HeaderShape) -> FrameSnapshot {
    for header in &mut snapshot.pane_headers.as_mut().unwrap().headers { header.shape = shape; }
    snapshot
}

fn moved_point_and_new_header(shape: HeaderShape) {
    let mut engine = LayoutEngine::new().unwrap();
    engine.layout_frame(&shaped(two_panes(), shape), 1, None).unwrap();
    let mut next = shaped(frame(vec![header(1, 0, 1, "main.rs"), header(2, 300, 0, "lib.rs*")]), shape);
    next.windows[0].snapshot.point_byte = 2;
    // Store::check lays NEXT out whole too and panics where they differ.
    let (mut moved, _) = engine.layout_frame(&next, 2, None).unwrap();
    // Laid out from the last frame: the one kept is still the first's.
    assert_eq!(engine.last.as_ref().unwrap().frame.presentation_id.get(), 1);
    let (whole, _) = LayoutEngine::new().unwrap().layout_frame(&next, 2, None).unwrap();
    moved.layout_identity = whole.layout_identity;
    assert_eq!(tab_line(&moved, 2), "lib.rs*vc");
    assert_eq!(moved.glyphs.bars(), whole.glyphs.bars());
    let edges = |glyphs: &[FrameGlyph]| glyphs.iter().filter(|g| matches!(g, FrameGlyph::Background { bounds, .. } if (bounds.height - 1.0).abs() < 0.01)).count();
    assert_eq!(edges(moved.glyphs.bars()), if shape == HeaderShape::Strip { 2 } else { 0 }, "{shape:?}: the strips' edges, laid out again");
}

/// A column header line stacked under a pane header is ruled off the body:
/// a 1 px line in its rule's colour along its bottom edge, the window's
/// width; a header line with no rule has none.
#[test]
fn a_column_header_line_is_ruled_off_the_body() {
    let mut snapshot = two_panes();
    let colour = [0xab, 0xcd, 0xef];
    snapshot.windows[0].snapshot.header_line = Some(text("PID  Command"));
    snapshot.windows[0].snapshot.header_line_rule = Some(colour);
    snapshot.windows[1].snapshot.header_line = Some(text("Name"));
    let painted = paint(&snapshot);
    let rules: Vec<_> = painted.glyphs.iter().filter_map(|glyph| match glyph {
        FrameGlyph::Background { bounds, color } if (bounds.height - 1.0).abs() < 0.01 && *color == crate::color(colour) => Some((bounds.x, bounds.y, bounds.width)),
        _ => None,
    }).collect();
    assert_eq!(rules.len(), 1, "{rules:?}");
    let (x, y, width) = rules[0];
    assert_eq!((x, width), (0.0, 300.0));
    let row = painted.glyphs.iter().find_map(|glyph| match glyph {
        FrameGlyph::Char { row_role: GlyphRowRole::HeaderLine, y, height, window_id, .. } if *window_id == DisplayWindowId::new(1) => Some(y + height),
        _ => None,
    }).unwrap();
    assert!(y >= row - 1.0 && y < 20.0 + 40.0, "the rule at the header line's bottom: {y}, its text ends at {row}");
}

/// An unfocused pane's floating header at X, Y: a lone tab pill outlined in
/// BORDER, inset in its pane's corner over the body.
fn floating(window: u64, x: u32, y: u32, border: [u8; 3]) -> PaneHeaderSnapshot {
    let pill = Pill { background: [90, 60, 30], radius: 6, foreground: None, border: Some(border) };
    let segments = vec![Segment { bytes: 0..8, name: "tab".into(), pill: Some(pill) }];
    PaneHeaderSnapshot { window, x, y, width: 284, height: 20, text: text(" lib.rs "), face: FaceHandle(1),
        marks: BandMarks { segments, icons: vec![] }, shape: HeaderShape::Float, rule: None, accent: None }
}

/// A floating header paints its outlined pill alone, flush with its box's
/// left (no `BAND_PAD`), no ground, hairline or edge across the pane, and
/// its pane's box stays the window's own: nothing reflows.
#[test]
fn a_floating_header_is_a_lone_outlined_pill_over_the_body() {
    let border = [200, 210, 220];
    let painted = paint(&frame(vec![header(1, 0, 0, "main.rs"), floating(2, 308, 28, border)]));
    assert_eq!(tab_line(&painted, 2), " lib.rs ");
    let grounds = painted.glyphs.iter().filter(|g| matches!(g, FrameGlyph::Background { bounds, .. } if bounds.x >= 300.0)).count();
    assert_eq!(grounds, 0, "no ground nor edge across the pane");
    assert!(hairlines(&painted).iter().all(|(window, ..)| *window != DisplayWindowId::new(2)));
    let pill = painted.rounded_fills.iter().find(|fill| fill.bounds.x >= 300.0).unwrap();
    assert_eq!((pill.bounds.x, pill.bounds.y, pill.bounds.height), (308.0, 28.0, 20.0));
    assert_eq!(pill.border, Some(crate::color(border)));
    assert!(painted.rounded_fills.iter().filter(|fill| fill.bounds.x < 300.0).all(|fill| fill.border.is_none()));
    let boxes: Vec<_> = painted.panes.iter().map(|pane| (pane.bounds.x, pane.bounds.y, pane.bounds.height)).collect();
    assert_eq!(boxes, [(0.0, 0.0, 120.0), (300.0, 20.0, 100.0)]);
}

/// A floating header whose face draws a box paints no box band across its
/// pane: no stretch past its pill, its outline its pill's border alone; and
/// its pill is opaque over a translucent frame, an ordinary header's not.
#[test]
fn a_boxed_floating_header_paints_no_band_past_its_pill() {
    let mut snapshot = frame(vec![header(1, 0, 0, "main.rs"), floating(2, 308, 28, [200, 210, 220])]);
    let boxed = romacs_layout_input::BoxLine { vertical: 1, horizontal: 1, color: Some([255, 0, 0]), style: 0 };
    snapshot.pane_headers.as_mut().unwrap().faces[1].decor.boxed = Some(boxed);
    let painted = paint(&snapshot);
    let window = DisplayWindowId::new(2);
    let stretches = painted.glyphs.iter().filter(|g| matches!(g, FrameGlyph::Stretch { row_role: GlyphRowRole::TabLine, window_id, .. } if *window_id == window)).count();
    assert_eq!(stretches, 0, "no box band across the pane");
    assert_eq!(tab_line(&painted, 2), " lib.rs ");
    let pills: Vec<_> = painted.rounded_fills.iter().map(|fill| (fill.bounds.x >= 300.0, fill.opaque)).collect();
    assert!(pills.contains(&(true, true)) && pills.contains(&(false, false)), "{pills:?}");
}

/// A floating pill's width is the sum of its characters' advances as a
/// band measures them (`LayoutEngine::measure_band`), each character on its
/// own as the painter lays it, never a cluster composed as a window's text
/// measures one: a flag (two regional indicators) included.
#[test]
#[expect(clippy::cast_precision_loss, clippy::float_cmp, reason = "whole-pixel advances, summed exactly, far under 2^24 px")]
fn a_floating_pills_width_is_its_band_measure() {
    let name = " \u{1F1FA}\u{1F1F8} News ";
    let mut pill = floating(2, 308, 28, [200, 210, 220]);
    pill.text = text(name);
    pill.marks.segments[0].bytes = 0..name.len();
    let snapshot = frame(vec![header(1, 0, 0, "main.rs"), pill]);
    let mut engine = LayoutEngine::new().unwrap();
    let painted = engine.layout_frame(&snapshot, 1, None).unwrap().0;
    let pill = painted.rounded_fills.iter().find(|fill| fill.bounds.x >= 300.0).unwrap();
    let input = romacs_layout_input::MeasureInput { font_selection: FontSelectionState::default(), font_alternatives: FontAlternativeState::default(),
        fontsets: snapshot.fontsets.clone(), no_font: NoFont::default(), faces: vec![snapshot.pane_headers.as_ref().unwrap().faces[1].clone()], text: text(name) };
    let band: f32 = engine.measure_band(&input, &romacs_layout_input::OneColumn).unwrap().iter().sum();
    assert_eq!(pill.bounds.width, band, "the painter's pill, the band's measure");
    let composed: f32 = engine.measure(&input, &romacs_layout_input::OneColumn).unwrap().glyphs.iter().map(|g| g.0 as f32).sum();
    assert_ne!(composed, band, "a window's text composes the flag: its measure is not the band's");
}

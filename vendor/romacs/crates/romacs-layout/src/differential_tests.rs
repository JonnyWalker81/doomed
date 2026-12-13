//! The layout by display line against the layout of a window whole.
//!
//! Under `cfg(test)` every window the engine lays out is also laid out
//! whole, and the two must give the same frame and the same rows
//! (`Store::window`), so these tests only make inputs: snapshots from a
//! seeded generator, and sequences of edits laid out by one engine, whose
//! cache then holds what the edits before left.
use crate::LayoutEngine;
use romacs_display_protocol::Color;
use romacs_layout_input::{BandStretches, BoxLine, CursorKinds, Decor, Extend, Face, FaceHandle, FaceRun, FontAlternativeState, FontSelectionState,
    FrameChrome, FrameSnapshot, Hscroll, InlineImage, LineNumbers, LineWrap, NoFont, PlacedWindowSnapshot, Stretch, StretchWidth, TextSlice,
    TreeConnector, TreeNodeKind, UnderlineRules, WindowChrome, WindowSnapshot};

/// N, a test's small count or byte, as `u32`.
fn small(n: usize) -> u32 { u32::try_from(n).expect("a test's numbers are small") }

/// SEED, a test's small seed, as `usize`.
fn small_seed(seed: u64) -> usize { usize::try_from(seed).expect("a test's seeds are small") }

/// xorshift64*: enough randomness for inputs, the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize { usize::try_from(self.next() % u64::try_from(n.max(1)).unwrap_or(1)).unwrap_or(0) }
    fn chance(&mut self, percent: usize) -> bool { self.below(100) < percent }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T { &items[self.below(items.len())] }
}

fn face(family: &str, size: f32) -> Face {
    Face { decor: Decor::default(), foreground: [220; 3], background: [10; 3], family: family.into(), pixel_size: size, weight: 400, italic: false, width: 5 }
}

/// A face table: the default face, then faces of other sizes, families,
/// weights, boxes and colours.
fn faces(rng: &mut Rng) -> Vec<Face> {
    let mut faces = vec![face(rng.pick(&["Liberation Mono", "DejaVu Sans Mono"]), *rng.pick(&[14.0, 16.0, 20.0]))];
    for i in 0..rng.below(5) + 2 {
        let mut face = face(rng.pick(&["Liberation Mono", "Liberation Sans", "Liberation Serif", "monospace"]), *rng.pick(&[11.0, 14.0, 16.0, 20.0, 28.0]));
        let shade = u8::try_from(i * 20).unwrap_or(u8::MAX);
        face.foreground = [2 * shade, 200, 90];
        face.background = [10, shade, 30];
        face.weight = *rng.pick(&[400, 400, 700]);
        face.italic = rng.chance(20);
        if rng.chance(30) {
            face.decor = Decor { boxed: Some(BoxLine { vertical: *rng.pick(&[-1, 1, 2, 3]), horizontal: *rng.pick(&[-1, 1, 2]), color: None, style: 1 }), ..Decor::default() };
        }
        faces.push(face);
    }
    faces
}

/// A word of text: plain, or with TABs, controls, wide characters, a
/// character no font has, an emoji sequence or a placeholder space.
fn word(rng: &mut Rng) -> String {
    let plain = ["display", "row", "a", "of", "monoid", "wraps", "x", "the", "streamed", "line"];
    match rng.below(40) {
        0 => "\t".into(),
        1 => "\u{c}".into(),
        2 => "漢字かな".into(),
        3 => "\u{e000}".into(),
        4 => "\u{1F468}\u{200D}\u{1F469}".into(),
        5 => "\u{2764}\u{FE0F}".into(),
        6 => "é".into(),
        7 => "\u{3000}".into(),
        8 => "αβγ".into(),
        _ => rng.pick(&plain).to_string(),
    }
}

/// A word as `word` gives it, but none that composes: a line of these
/// can be resumed.
fn simple_word(rng: &mut Rng) -> String {
    let word = word(rng);
    if word.chars().any(|c| romacs_layout_input::cluster::is_composition_joiner(c) || c == '\u{1F468}') { "x".into() } else { word }
}

/// Text of LINES lines, each of up to WIDTH words, some long.
fn text(rng: &mut Rng, lines: usize, width: usize) -> String {
    let mut text = String::new();
    for i in 0..lines {
        if i > 0 { text.push('\n'); }
        let words = if rng.chance(15) { rng.below(width * 8) } else { rng.below(width) };
        for w in 0..words {
            if w > 0 { text.push(*rng.pick(&[' ', ' ', ' ', '\t'])); }
            text.push_str(&word(rng));
        }
    }
    if rng.chance(30) { text.push('\n'); }
    text
}

/// Runs of FACES over TEXT, ordered and disjoint, on character bounds.
fn runs(rng: &mut Rng, text: &str, faces: usize) -> Vec<FaceRun> {
    let bounds: Vec<usize> = text.char_indices().map(|(at, _)| at).chain(std::iter::once(text.len())).collect();
    let mut runs = vec![];
    let mut at = 0;
    while at + 1 < bounds.len() {
        let start = at + rng.below(12);
        let end = (start + 1 + rng.below(30)).min(bounds.len() - 1);
        if start >= end { break; }
        runs.push(FaceRun { bytes: bounds[start]..bounds[end], face: FaceHandle(1 + small(rng.below(faces - 1))) });
        at = end;
    }
    runs
}

/// A window snapshot of generated text and the rest of its inputs.
/// A reply tree's row, its path now and then lit.
fn tree(rng: &mut Rng) -> TreeConnector {
    let lane = 1 + u16::try_from(rng.below(4)).unwrap_or(0);
    TreeConnector { step_px: *rng.pick(&[6, 12]), lane, parent: rng.chance(80).then(|| lane - u16::from(rng.chance(50))), cont: rng.chance(50),
        child: rng.chance(50), rails: rng.next() & 0b1, active_rails: rng.next() & 0b11, active_branch: rng.chance(30),
        node: *rng.pick(&[TreeNodeKind::None, TreeNodeKind::Filled, TreeNodeKind::Ring, TreeNodeKind::Match]),
        rail_color: [90; 3], active_color: [20, 90, 200], node_color: [200, 40, 40] }
}

fn snapshot(rng: &mut Rng, id: u64) -> WindowSnapshot {
    let faces = faces(rng);
    let lines = rng.below(30) + 1;
    let utf8 = text(rng, lines, 14);
    let face_runs = runs(rng, &utf8, faces.len());
    let chars: Vec<(usize, char)> = utf8.char_indices().collect();
    let pick_char = |rng: &mut Rng| chars.get(rng.below(chars.len())).map_or(0, |c| c.0);
    // Placeholder spaces become stretches or images.
    let spaces: Vec<usize> = chars.iter().filter(|c| c.1 == ' ').map(|c| c.0).collect();
    let (mut stretches, mut images) = (vec![], vec![]);
    for &byte in &spaces {
        match rng.below(12) {
            0 => stretches.push(Stretch { byte, width: *rng.pick(&[StretchWidth::Width { width: 30, zero_ok: false }, StretchWidth::Width { width: 0, zero_ok: true },
                StretchWidth::AlignTo(200), StretchWidth::AlignTo(10), StretchWidth::Width { width: 900, zero_ok: true }]), tree: rng.chance(50).then(|| tree(rng)), rule: None }),
            1 => images.push(InlineImage { byte, image: 1 + small(rng.below(2)), surface: 0, width: 40, ascent: *rng.pick(&[10, 30, 50]), descent: 4, body_x: 1, body_y: 1,
                source: (0, 0, 38, 30), full: (38, 30), relief: *rng.pick(&[0, 0, 2, -1]), relief_background: None }),
            _ => {}
        }
    }
    let mut wrap_flips: Vec<u32> = (0..rng.below(6)).map(|_| small(pick_char(rng))).collect();
    wrap_flips.sort_unstable();
    wrap_flips.dedup();
    let raw: Vec<u32> = chars.iter().filter(|c| c.1 == 'é').filter(|_| rng.chance(50)).map(|c| small(c.0)).collect();
    let newlines: Vec<usize> = chars.iter().filter(|c| c.1 == '\n').map(|c| c.0).collect();
    let mut extends: Vec<Extend> = newlines.iter().filter(|_| rng.chance(25)).map(|&byte| Extend { byte: small(byte), face: FaceHandle(1) }).collect();
    if rng.chance(20) { extends.push(Extend { byte: small(utf8.len()), face: FaceHandle(2) }); }
    let starts: Vec<usize> = std::iter::once(0).chain(newlines.iter().map(|&n| n + 1)).collect();
    let line_numbers = rng.chance(25).then(|| LineNumbers { columns: 4, face: FaceHandle(0), current: FaceHandle(1),
        labels: {
            // Some labels inside a line: a buffer line a hidden newline
            // joined to the one before, its label wider.
            let mut labels: Vec<(usize, String, bool)> = starts.iter().enumerate().map(|(i, &byte)| (byte, format!("{:>3} ", i + 1), i == 2)).collect();
            for _ in 0..rng.below(4) { let byte = pick_char(rng); if byte > 0 { labels.push((byte, format!("{:>4} ", 1000 + byte), false)); } }
            labels.sort_by_key(|label| label.0);
            labels.dedup_by_key(|label| label.0);
            labels
        } });
    let start_byte = match rng.below(4) { 0 => pick_char(rng), 1 => *rng.pick(&starts), _ => 0 };
    let point_byte = if rng.chance(10) { utf8.len() } else { pick_char(rng) };
    let wrap = *rng.pick(&[LineWrap::Window, LineWrap::Window, LineWrap::Word, LineWrap::Truncate]);
    let hscroll = if rng.chance(15) { Hscroll { rows: 24, point_row: *rng.pick(&[24, 48]) } } else { Hscroll::default() };
    let chrome = if rng.chance(40) { WindowChrome { left_fringe: 8, right_fringe: 8, ..WindowChrome::default() } } else { WindowChrome::default() };
    let band = |rng: &mut Rng| rng.chance(30).then(|| TextSlice { utf8: "-:--  band  (Mode)".into(), face_runs: vec![], raw: vec![], extends: vec![] });
    let (mode_line, header_line) = (band(rng), band(rng));
    WindowSnapshot { wrap_prefixes: vec![], id, width: *rng.pick(&[120, 333, 600, 1000]), height: *rng.pick(&[60, 300, 700]), start_byte, point_byte, buffer_version: 1,
        text: TextSlice { utf8, face_runs, raw, extends }, mode_line, mode_line_face: FaceHandle(0), header_line, header_line_face: FaceHandle(1),
        vscroll_px: if rng.chance(10) { *rng.pick(&[5, 30]) } else { 0 }, hscroll, faces, tab_width: *rng.pick(&[8, 4]), wrap, cursor_off: false,
        cursor: CursorKinds::default(), stretches, images, wrap_flips, line_numbers, chrome, underline_rules: UnderlineRules::default(), band_stretches: BandStretches::default(), header_line_rule: None }
}

fn frame(windows: Vec<WindowSnapshot>) -> FrameSnapshot {
    let width = windows.iter().map(|w| w.width + w.chrome.left_fringe + w.chrome.right_fringe).max().unwrap_or(1);
    let mut y = 0;
    let windows = windows.into_iter().map(|snapshot| {
        let placed = PlacedWindowSnapshot { buffer_id: None, x: snapshot.chrome.left_fringe, y, snapshot };
        y += placed.snapshot.height;
        placed
    }).collect::<Vec<_>>();
    FrameSnapshot { font_selection: FontSelectionState::default(), font_alternatives: FontAlternativeState::default(), fontsets: std::sync::Arc::default(), width, height: y.max(1),
        windows, background_alpha: 1.0, children: vec![], tab_bar: None, chrome: FrameChrome::default(), pane_headers: None, no_font: NoFont::default() }
}

/// Lay FRAME out with ENGINE, asked and painted: the engine checks each
/// window against its layout whole.
fn both(engine: &mut LayoutEngine, frame: &FrameSnapshot, presentation: u64) {
    let selected = frame.windows[0].snapshot.id;
    engine.lay_out(frame, &romacs_layout_input::OneColumn).unwrap();
    engine.layout_frame(frame, presentation, Some((selected, Color::from_pixel(0x00ff_ffff)))).unwrap();
}

/// Generated windows in a glass layer, whose padding their ink may reach.
#[test]
fn generated_windows_in_a_glass_layer_lay_out_as_whole() {
    let mut engine = LayoutEngine::new().unwrap();
    for seed in 1..60u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let window = snapshot(&mut rng, 2);
        let (left, right) = window.chrome.insets();
        let (width, height) = (window.width + left + right + 20, window.height + 20);
        let layer = romacs_layout_input::ChildFrameSnapshot { id: 3, x: 0, y: 0, width, height, border: 10, border_color: [0; 3], background: [20; 3],
            background_alpha: 1.0, windows: vec![PlacedWindowSnapshot { buffer_id: None, x: 10 + left, y: 10, snapshot: window }],
            selection: None, radius: 8, glow: None, shadow: false, outline: None, cursor_color: None };
        let mut root = frame(vec![snapshot(&mut rng, 1)]);
        root.children = vec![layer];
        engine.layout_children(&root, seed, None).unwrap();
    }
}

#[test]
fn generated_windows_lay_out_as_whole() {
    let mut engine = LayoutEngine::new().unwrap();
    for seed in 1..400u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let count = rng.below(2) + 1;
        let windows = (1..=count as u64).map(|id| snapshot(&mut rng, id)).collect();
        both(&mut engine, &frame(windows), seed);
    }
}

/// Every start and point in a few windows: the window starts on each
/// character, inside rows and lines, and point is on each.
#[test]
fn every_start_and_point_lays_out_as_whole() {
    let mut engine = LayoutEngine::new().unwrap();
    for seed in 1..12u64 {
        let mut rng = Rng(seed.wrapping_mul(0x2545_f491) | 1);
        let base = snapshot(&mut rng, 1);
        let bounds: Vec<usize> = base.text.utf8.char_indices().map(|(at, _)| at).chain(std::iter::once(base.text.utf8.len())).collect();
        for (n, &start) in bounds.iter().enumerate().step_by(3) {
            let mut window = base.clone();
            window.start_byte = start;
            window.point_byte = bounds[(n * 7 + small_seed(seed)) % bounds.len()];
            both(&mut engine, &frame(vec![window]), seed * 1000 + u64::from(small(n)));
        }
    }
}

/// A long line edited in place, step by step, by one engine: each step
/// resumes the line's rows from its last version.
#[test]
fn edits_to_a_long_line_lay_out_as_whole() {
    for (seed, wrap, simple) in [(3u64, LineWrap::Word, true), (5, LineWrap::Window, true), (7, LineWrap::Word, true), (11, LineWrap::Truncate, true),
                                 (13, LineWrap::Window, true), (19, LineWrap::Word, true), (23, LineWrap::Word, false)] {
        let word = |rng: &mut Rng| if simple { simple_word(rng) } else { word(rng) };
        let mut rng = Rng(seed);
        let mut engine = LayoutEngine::new().unwrap();
        let mut window = snapshot(&mut rng, 1);
        (window.wrap, window.hscroll, window.height, window.start_byte, window.vscroll_px) = (wrap, Hscroll::default(), 700, 0, 0);
        let long = (0..300).map(|i| word(&mut Rng(i + seed))).collect::<Vec<_>>().join(if seed % 3 == 1 { " \t" } else { " " });
        window.text = TextSlice { utf8: format!("head\n{long}\ntail"), face_runs: vec![], raw: vec![], extends: vec![] };
        window.text.face_runs = runs(&mut rng, &window.text.utf8, window.faces.len());
        (window.stretches, window.images, window.wrap_flips, window.line_numbers) = (vec![], vec![], vec![], None);
        for step in 0..60 {
            let text = &mut window.text.utf8;
            let line_end = text.rfind('\n').unwrap();
            let bounds: Vec<usize> = text[..line_end].char_indices().map(|(at, _)| at).filter(|&at| at > 5).collect();
            let at = match step % 4 { 0 | 1 => line_end, _ => *rng.pick(&bounds) };
            if step % 5 == 4 {
                let Some(ch) = text[at..].chars().next().filter(|&c| c != '\n') else { continue };
                let gone = ch.len_utf8();
                text.replace_range(at..at + gone, "");
                for run in &mut window.text.face_runs {
                    let shift = |b: usize| if b > at { b.saturating_sub(gone).max(at) } else { b };
                    run.bytes = shift(run.bytes.start)..shift(run.bytes.end);
                }
                window.text.face_runs.retain(|run| run.bytes.start < run.bytes.end);
            } else {
                let insert = word(&mut rng) + " ";
                text.insert_str(at, &insert);
                for run in &mut window.text.face_runs {
                    if run.bytes.start >= at { run.bytes.start += insert.len(); }
                    if run.bytes.end > at { run.bytes.end += insert.len(); }
                }
            }
            window.point_byte = at.min(window.text.utf8.len());
            while !window.text.utf8.is_char_boundary(window.point_byte) { window.point_byte -= 1; }
            window.start_byte = if step % 3 == 0 { 5 } else { 0 };
            both(&mut engine, &frame(vec![window.clone()]), step + 1);
        }
        let counts = engine.counts().0;
        eprintln!("{wrap:?}: {counts:?}");
        // A truncated line is one row, read to its cut: laid out whole.
        assert_eq!(counts.lines_resumed > 20, simple && wrap != LineWrap::Truncate, "{counts:?}");
        // Some edits leave later rows where they were, in the same state.
        if simple && wrap == LineWrap::Word { assert!(counts.resyncs > 0, "{counts:?}"); }
    }
}

/// An append to a long line wraps its last rows only.
#[test]
fn an_append_wraps_its_last_rows() {
    let mut engine = LayoutEngine::new().unwrap();
    let mut rng = Rng(17);
    let mut window = snapshot(&mut rng, 1);
    let long: String = (0..2000).map(|i| ["reply", "streams", "a", "row"][i % 4]).collect::<Vec<_>>().join(" ");
    (window.wrap, window.hscroll, window.height, window.width, window.vscroll_px) = (LineWrap::Word, Hscroll::default(), 700, 600, 0);
    (window.stretches, window.images, window.wrap_flips, window.line_numbers, window.mode_line, window.header_line) = (vec![], vec![], vec![], None, None, None);
    window.faces.truncate(1);
    window.text = TextSlice { utf8: format!("{long}\n"), face_runs: vec![], raw: vec![], extends: vec![] };
    window.start_byte = 0;
    window.point_byte = window.text.utf8.len() - 1;
    both(&mut engine, &frame(vec![window.clone()]), 1);
    for step in 0..10 {
        let before = engine.counts().0;
        let end = window.text.utf8.len() - 1;
        window.text.utf8.insert_str(end, " and twenty more ch");
        window.point_byte = window.text.utf8.len() - 1;
        both(&mut engine, &frame(vec![window.clone()]), step + 2);
        let after = engine.counts().0;
        assert!(after.rows_reused > before.rows_reused, "step {step}: the rows before the append are kept: {before:?} -> {after:?}");
    }
}

/// Point moving through generated windows, nothing else changing: each
/// frame after the first places cursors in the last frame's glyphs, and
/// must equal a whole layout.
#[test]
fn point_moves_lay_out_as_whole() {
    let mut engine = LayoutEngine::new().unwrap();
    for seed in 1..40u64 {
        let mut rng = Rng(seed.wrapping_mul(0x5851_f42d_4c95_7f2d) | 1);
        let mut window = snapshot(&mut rng, 1);
        let bounds: Vec<usize> = window.text.utf8.char_indices().map(|(at, _)| at).chain(std::iter::once(window.text.utf8.len())).collect();
        let bar = seed % 2 == 0;
        for step in 0..20 {
            window.point_byte = bounds[rng.below(bounds.len())];
            let mut frame = frame(vec![window.clone()]);
            // A pane header that shows where point is.
            if bar {
                let text = TextSlice { utf8: format!("{}:0   *scratch*", window.point_byte), face_runs: vec![], raw: vec![], extends: vec![] };
                with_header(&mut frame, text, vec![face("Liberation Sans", 16.0)], romacs_layout_input::BandMarks::default());
            }
            both(&mut engine, &frame, seed * 100 + step);
        }
    }
}

/// Under window wrap, a deletion a TAB absorbs leaves every later row
/// starting a byte earlier in the same state: the rows after it are the
/// earlier version's, taken again, and nothing overflows finding them.
#[test]
fn a_deletion_a_tab_absorbs_takes_the_rows_after_it_again() {
    let mut engine = LayoutEngine::new().unwrap();
    let mut rng = Rng(29);
    let mut window = snapshot(&mut rng, 1);
    (window.wrap, window.hscroll, window.height, window.width, window.start_byte, window.vscroll_px) = (LineWrap::Window, Hscroll::default(), 700, 600, 0, 0);
    (window.stretches, window.images, window.wrap_flips, window.line_numbers, window.mode_line, window.header_line) = (vec![], vec![], vec![], None, None, None);
    window.faces.truncate(1);
    window.point_byte = 0;
    let long: String = (0..400).map(|i| ["cdefgh", "ijk", "lmnopq"][i % 3]).collect::<Vec<_>>().join(" ");
    window.text = TextSlice { utf8: format!("head\nab\t{long}\ntail"), face_runs: vec![], raw: vec![], extends: vec![] };
    both(&mut engine, &frame(vec![window.clone()]), 1);
    window.text.utf8.remove(5);
    both(&mut engine, &frame(vec![window.clone()]), 2);
    let counts = engine.counts().0;
    assert!(counts.resyncs > 0 && counts.rows_reused > 0, "{counts:?}");
}

/// Faces of ever new colours, frame after frame (a fade): the faces kept
/// stay bounded, and each frame still lays out as whole.
#[test]
fn faces_of_new_colours_stay_bounded() {
    let mut engine = LayoutEngine::new().unwrap();
    let mut rng = Rng(31);
    let mut window = snapshot(&mut rng, 1);
    window.text = TextSlice { utf8: "a fading line\nand another".into(), face_runs: vec![FaceRun { bytes: 2..8, face: FaceHandle(1) }], raw: vec![], extends: vec![] };
    (window.start_byte, window.point_byte) = (0, 0);
    (window.stretches, window.images, window.wrap_flips, window.line_numbers) = (vec![], vec![], vec![], None);
    for step in 0..(crate::MAX_FACES as u32 + 50) {
        let [r, g, b] = step.to_le_bytes()[..3].try_into().unwrap();
        window.faces[1].foreground = [r, g, b];
        engine.lay_out(&frame(vec![window.clone()]), &romacs_layout_input::OneColumn).unwrap();
    }
    assert!(engine.store.faces.len() <= crate::MAX_FACES + 1, "{}", engine.store.faces.len());
}

/// Edits to a long line holding a line number's label (a buffer line a
/// hidden newline joined to it) whose width changes from one version to
/// the next: rows after the label take its gutter, which a resumed line
/// must not take from the earlier version.
#[test]
fn edits_under_a_label_inside_a_line_lay_out_as_whole() {
    let mut engine = LayoutEngine::new().unwrap();
    let mut rng = Rng(37);
    let mut window = snapshot(&mut rng, 1);
    (window.wrap, window.hscroll, window.height, window.width, window.start_byte, window.vscroll_px) = (LineWrap::Word, Hscroll::default(), 700, 600, 0, 0);
    (window.stretches, window.images, window.wrap_flips, window.mode_line, window.header_line) = (vec![], vec![], vec![], None, None);
    window.faces.truncate(1);
    let long = (0..300).map(|i| ["tab\tstop", "words", "of", "a reply"][i % 4]).collect::<Vec<_>>().join(" ");
    window.text = TextSlice { utf8: format!("head\n{long}\ntail"), face_runs: vec![], raw: vec![], extends: vec![] };
    for step in 0..30usize {
        let text = &mut window.text.utf8;
        let at = 5 + (step * 37) % 400;
        let at = (at..=text.len()).find(|&at| text.is_char_boundary(at)).unwrap_or(text.len());
        if step % 2 == 0 { text.insert_str(at, "more "); } else { text.replace_range(at..=at, ""); }
        let inside = (900..=window.text.utf8.len()).find(|&at| window.text.utf8.is_char_boundary(at)).unwrap();
        let tail = window.text.utf8.rfind('\n').unwrap() + 1;
        let width = 3 + step % 3;
        window.line_numbers = Some(LineNumbers { columns: 4, face: FaceHandle(0), current: FaceHandle(0),
            labels: vec![(0, "  1 ".into(), false), (5, "  2 ".into(), true), (inside, format!("{:>width$} ", 7), false), (tail, "  9 ".into(), false)] });
        window.point_byte = at;
        both(&mut engine, &frame(vec![window.clone()]), step as u64 + 1);
    }
}

/// Point moves while the face table grows (another window shows a new
/// face): the bands' faces, numbered after the table's, move, so the
/// frame is laid out again rather than its windows' glyphs kept.
#[test]
fn point_moves_while_the_face_table_grows_lay_out_as_whole() {
    let mut engine = LayoutEngine::new().unwrap();
    let mut rng = Rng(41);
    let mut window = snapshot(&mut rng, 1);
    window.mode_line = Some(TextSlice { utf8: "-:--  band".into(), face_runs: vec![], raw: vec![], extends: vec![] });
    window.point_byte = 0;
    both(&mut engine, &frame(vec![window.clone()]), 1);
    window.faces.push(face("Liberation Serif", 18.0));
    window.point_byte = window.text.utf8.char_indices().nth(1).map_or(0, |c| c.0);
    both(&mut engine, &frame(vec![window]), 2);
}

/// The frame the engine sends shares its glyphs with the frame it keeps:
/// sending copies none. When the next frame only moves point, or only
/// blinks a cursor off, the engine edits what it keeps; each frame it sent
/// before keeps the glyphs it was sent with, and each new one still equals
/// a whole layout (`both`).
#[test]
fn sent_frames_share_glyphs_and_keep_them_through_cursor_edits() {
    let mut engine = LayoutEngine::new().unwrap();
    let mut rng = Rng(77);
    let mut window = snapshot(&mut rng, 1);
    window.mode_line = Some(TextSlice { utf8: "-:--  band".into(), face_runs: vec![], raw: vec![], extends: vec![] });
    let bounds: Vec<usize> = window.text.utf8.char_indices().map(|(at, _)| at).collect();
    let cursor = Some((1, Color::from_pixel(0x00ff_ffff)));
    let mut sent = vec![];
    for (step, &point) in bounds.iter().step_by(bounds.len().div_ceil(6).max(1)).enumerate() {
        window.point_byte = point;
        window.cursor_off = step % 3 == 2;
        let frame = frame(vec![window.clone()]);
        let (painted, _) = engine.layout_frame(&frame, step as u64 + 1, cursor).unwrap();
        let kept = &engine.last.as_ref().unwrap().frame;
        assert!(painted.glyphs.shares(&kept.glyphs), "step {step}: the frame sent is not a copy of the one kept");
        sent.push((painted.glyphs.to_vec(), painted));
        for (n, (glyphs, earlier)) in sent.iter().enumerate() {
            assert_eq!(&earlier.glyphs.to_vec(), glyphs, "step {step}: frame {n} sent earlier changed");
        }
        both(&mut engine, &frame, 100 + step as u64);
    }
    // A frame sent and then edited by its receiver leaves the engine's alone.
    let (mut painted, _) = engine.layout_frame(&frame(vec![window.clone()]), 200, cursor).unwrap();
    let kept = engine.last.as_ref().unwrap().frame.glyphs.to_vec();
    painted.glyphs.clear();
    assert_eq!(engine.last.as_ref().unwrap().frame.glyphs.to_vec(), kept);
    let (again, _) = engine.layout_frame(&frame(vec![window]), 201, cursor).unwrap();
    assert_eq!(again.glyphs.to_vec(), kept, "the next blink frame has the kept glyphs");
}

/// FRAME, 30 pixels taller, with window 1's pane header across its foot:
/// TEXT in FACES, MARKS.
fn with_header(frame: &mut FrameSnapshot, text: TextSlice, faces: Vec<romacs_layout_input::Face>, marks: romacs_layout_input::BandMarks) {
    frame.height += 30;
    let header = romacs_layout_input::PaneHeaderSnapshot { window: 1, x: 0, y: frame.height - 30, width: frame.width, height: 30, text,
                                                           face: FaceHandle(0), marks, shape: romacs_layout_input::HeaderShape::Pill, rule: None, accent: None };
    frame.pane_headers = Some(romacs_layout_input::PaneHeaders { faces, headers: vec![header] });
}

/// WINDOW's frame with a pane header showing TEXT.
fn barred(window: &WindowSnapshot, text: &str) -> FrameSnapshot {
    let mut frame = frame(vec![window.clone()]);
    let text = TextSlice { utf8: text.into(), face_runs: vec![], raw: vec![], extends: vec![] };
    with_header(&mut frame, text, vec![face("Liberation Sans", 16.0)], romacs_layout_input::BandMarks::default());
    frame
}

/// A pane header that changes, a clock say, over windows that do not:
/// the header is painted again and no window is walked, its cursor and
/// glyphs the last frame's.
#[test]
fn a_changed_bar_alone_walks_no_window() {
    let mut engine = LayoutEngine::new().unwrap();
    let window = snapshot(&mut Rng(5), 1);
    let cursor = Some((1, Color::from_pixel(0x00ff_ffff)));
    let (first, _) = engine.layout_frame(&barred(&window, "12:00"), 1, cursor).unwrap();
    // Checked against the whole layout (`Store::check`).
    let (painted, _) = engine.layout_frame(&barred(&window, "12:01"), 2, cursor).unwrap();
    assert!(painted.glyphs.shares(&first.glyphs));
    assert_eq!(painted.window_cursors, first.window_cursors);
    engine.store.check = false;
    let walked = engine.counts().0;
    engine.layout_frame(&barred(&window, "12:02"), 3, cursor).unwrap();
    assert_eq!(engine.counts().0, walked, "a window was walked");
}

/// Point moves under a pane header that shows where it is, while the
/// renderer holds the frame sent before: the header is painted again and the
/// windows' glyphs are the ones sent, not a copy of them.
#[test]
fn a_moved_point_repaints_the_bar_and_shares_the_windows_glyphs() {
    let mut engine = LayoutEngine::new().unwrap();
    let mut rng = Rng(5);
    let mut window = snapshot(&mut rng, 1);
    let cursor = Some((1, Color::from_pixel(0x00ff_ffff)));
    let bounds: Vec<usize> = window.text.utf8.char_indices().map(|(at, _)| at).collect();
    let mut held = None;
    for (step, &point) in bounds.iter().take(4).enumerate() {
        window.point_byte = point;
        let frame = barred(&window, &format!("{point}:0   *scratch*"));
        let (painted, _) = engine.layout_frame(&frame, step as u64 + 1, cursor).unwrap();
        if let Some(held) = &held {
            assert!(painted.glyphs.shares(held), "step {step}: the windows' glyphs were copied");
        }
        held = Some(painted.glyphs);
        both(&mut engine, &frame, 100 + step as u64);
    }
}

/// Crossing `MAX_FACES` between two `cursors_moved` paints clears `store.faces`
/// and `store.faces.fonts` without bumping `retired`: a pane header's icon must
/// still resolve into `frame.fonts` across both a pill change and an
/// icon-leave/icon-return reuse, and `Store::check` must pass.
#[test]
fn header_icon_survives_max_faces_clear() {
    use romacs_layout_input::{BandMarks, Pill, Segment};
    let mut engine = LayoutEngine::new().unwrap();
    assert!(engine.store.check, "Store::check must be enabled under cfg(test)");
    let mut window = snapshot(&mut Rng(9), 1);
    window.text = TextSlice { utf8: "abcdef".into(), face_runs: vec![], raw: vec![], extends: vec![] };
    (window.start_byte, window.point_byte) = (0, 0);
    (window.stretches, window.images, window.wrap_flips, window.line_numbers, window.mode_line, window.header_line) = (vec![], vec![], vec![], None, None, None);
    let bar_faces = vec![face("Liberation Sans", 16.0), face("Liberation Mono", 14.0)];
    let make = |point: usize, text: &str, pill_fg: [u8; 3], icon: bool| {
        let mut w = window.clone();
        w.point_byte = point;
        let mut s = frame(vec![w]);
        let pill = Pill { background: [90, 20, 20], radius: 6, foreground: Some(pill_fg), border: None };
        let text = TextSlice { utf8: text.into(), face_runs: vec![FaceRun { bytes: 1..5, face: FaceHandle(1) }], raw: vec![], extends: vec![] };
        with_header(&mut s, text, bar_faces.clone(), BandMarks {
            segments: vec![Segment { bytes: 1..5, name: "pos".into(), pill: Some(pill) }],
            icons: if icon { vec![(6, '\u{F0CFB}')] } else { vec![] },
        });
        s
    };
    let mut filler = snapshot(&mut Rng(31), 2);
    filler.text = TextSlice { utf8: "a fading line".into(), face_runs: vec![FaceRun { bytes: 2..8, face: FaceHandle(1) }], raw: vec![], extends: vec![] };
    (filler.start_byte, filler.point_byte) = (0, 0);
    (filler.stretches, filler.images, filler.wrap_flips, filler.line_numbers, filler.mode_line, filler.header_line) = (vec![], vec![], vec![], None, None, None);
    let mut step = 0u32;
    let mut cross_max_faces = |engine: &mut LayoutEngine| {
        while engine.store.faces.len() <= crate::MAX_FACES {
            step += 1;
            let [r, g, b] = step.to_le_bytes()[..3].try_into().unwrap();
            filler.faces[1].foreground = [r, g, b];
            engine.lay_out(&frame(vec![filler.clone()]), &romacs_layout_input::OneColumn).unwrap();
        }
    };
    let check_fonts = |buf: &romacs_display_protocol::FrameGlyphBuffer, expect_icon: bool| {
        let mut saw_icon = false;
        for (face_id, chars) in &buf.char_fonts {
            for (&ch, glyph) in chars {
                assert!(buf.fonts.contains_key(&glyph.resolved_font_id),
                    "face {face_id:?} char {ch:?} references font {:?} missing from frame.fonts", glyph.resolved_font_id);
                if ch == '\u{F0CFB}' { saw_icon = true; }
            }
        }
        assert_eq!(saw_icon, expect_icon, "icon binding presence mismatch");
    };
    let cursor = Some((1, Color::from_pixel(0x00ff_ffff)));
    // Paint 1: a header with an icon and a pill.
    let (first, _) = engine.layout_frame(&make(0, " 1:10 *", [1, 2, 3], true), 1, cursor).unwrap();
    check_fonts(&first, true);
    // Cross MAX_FACES so Paint 2's Store::rules clears store.faces and store.faces.fonts.
    cross_max_faces(&mut engine);
    // Paint 2 (cursors_moved): the header's icon + pill foreground change.
    let (changed, _) = engine.layout_frame(&make(1, " 1:11 *", [9, 8, 7], true), 2, cursor).unwrap();
    check_fonts(&changed, true);
    // Paint 3: icon leaves (icon font pruned from frame.fonts).
    let (without_icon, _) = engine.layout_frame(&make(2, " 1:12  ", [9, 8, 7], false), 3, cursor).unwrap();
    check_fonts(&without_icon, false);
    // Cross MAX_FACES again, then Paint 4 brings the icon back on the reuse path.
    cross_max_faces(&mut engine);
    let (returned, _) = engine.layout_frame(&make(3, " 1:13 *", [9, 8, 7], true), 4, cursor).unwrap();
    check_fonts(&returned, true);
    assert_eq!(engine.store.mismatches, 0);
}

/// A row whose tree alone changes, as when the selected row moves and
/// lights another path: its stretch carries the new connector, its text
/// and faces the same.
#[test]
fn a_changed_tree_alone_paints_the_new_connector() {
    let mut engine = LayoutEngine::new().unwrap();
    let mut window = snapshot(&mut Rng(9), 1);
    (window.text, window.start_byte, window.point_byte) = (TextSlice { utf8: "  ab\n  cd\n".into(), face_runs: vec![], raw: vec![], extends: vec![] }, 0, 0);
    (window.images, window.wrap_flips, window.line_numbers) = (vec![], vec![], None);
    let row = |lit: u64| TreeConnector { step_px: 12, lane: 1, parent: Some(0), cont: true, child: true, rails: 0, active_rails: lit,
        active_branch: lit != 0, node: TreeNodeKind::Ring, rail_color: [90; 3], active_color: [20, 90, 200], node_color: [200, 40, 40] };
    let width = StretchWidth::Width { width: 30, zero_ok: false };
    let drawn = |engine: &mut LayoutEngine, window: &WindowSnapshot| -> Vec<romacs_display_protocol::TreeConnector> {
        let (painted, _) = engine.layout_frame(&frame(vec![window.clone()]), 1, None).unwrap();
        painted.glyphs.iter().filter_map(|glyph| match glyph {
            romacs_display_protocol::FrameGlyph::Stretch { tree: Some(tree), .. } => Some(**tree), _ => None }).collect()
    };
    for lit in [0, 0b1, 0] {
        window.stretches = vec![Stretch { byte: 0, width, tree: Some(row(lit)), rule: None }, Stretch { byte: 5, width, tree: Some(row(0)), rule: None }];
        both(&mut engine, &frame(vec![window.clone()]), 1);
        let trees = drawn(&mut engine, &window);
        assert_eq!(trees.len(), 2, "{trees:?}");
        assert_eq!((trees[0].active_rails, trees[0].active_branch, trees[1].active_rails), (lit, lit != 0, 0));
        assert_eq!(trees[0].node, romacs_display_protocol::TreeNodeKind::Ring);
        assert_eq!(trees[0].active_color, crate::color([20, 90, 200]));
    }
}

/// A tree connector on a tall row spans the full settled row height and
/// survives vertical pixel scrolling while the tall row stays visible,
/// dropping cleanly once the settled row scrolls completely above the viewport.
#[test]
fn a_tree_connector_survives_vscroll_on_a_tall_row() {
    let mut engine = LayoutEngine::new().unwrap();
    let mut window = snapshot(&mut Rng(11), 1);
    let base = face("Liberation Mono", 14.0);
    let tall = face("Liberation Mono", 34.0);
    window.faces = vec![base, tall];
    window.text = TextSlice {
        utf8: " X\nab\n".into(),
        face_runs: vec![
            FaceRun { bytes: 0..1, face: FaceHandle(0) },
            FaceRun { bytes: 1..2, face: FaceHandle(1) },
            FaceRun { bytes: 2..6, face: FaceHandle(0) },
        ],
        raw: vec![],
        extends: vec![],
    };
    window.start_byte = 0;
    window.point_byte = 0;
    (window.images, window.wrap_flips, window.line_numbers, window.mode_line, window.header_line) = (vec![], vec![], None, None, None);
    let tree = TreeConnector {
        step_px: 12, lane: 1, parent: Some(0), cont: true, child: true, rails: 1, active_rails: 0,
        active_branch: false, node: TreeNodeKind::Ring, rail_color: [90; 3], active_color: [20, 90, 200], node_color: [90; 3],
    };
    window.stretches = vec![Stretch { byte: 0, width: StretchWidth::Width { width: 30, zero_ok: false }, tree: Some(tree), rule: None }];
    // Unscrolled: connector spans full tall row up to row 2.
    window.vscroll_px = 0;
    both(&mut engine, &frame(vec![window.clone()]), 1);
    let (painted, _) = engine.layout_frame(&frame(vec![window.clone()]), 1, None).unwrap();
    let row2_y = painted.glyphs.iter().find_map(|g| match g {
        romacs_display_protocol::FrameGlyph::Char { char: 'a', y, .. } => Some(*y), _ => None,
    }).unwrap();
    let (ty, th) = painted.glyphs.iter().find_map(|g| match g {
        romacs_display_protocol::FrameGlyph::Stretch { y, height, tree: Some(_), .. } => Some((*y, *height)), _ => None,
    }).unwrap();
    assert_eq!((ty, th), (0.0, row2_y));
    // Partially scrolled past face 0's height (~17px) while tall row (~40px) is still visible.
    window.vscroll_px = 24;
    both(&mut engine, &frame(vec![window.clone()]), 2);
    let (scrolled, _) = engine.layout_frame(&frame(vec![window.clone()]), 2, None).unwrap();
    let (sy, sh) = scrolled.glyphs.iter().find_map(|g| match g {
        romacs_display_protocol::FrameGlyph::Stretch { y, height, tree: Some(_), .. } => Some((*y, *height)), _ => None,
    }).unwrap();
    assert_eq!((sy, sh), (-24.0, row2_y));
    // Scrolled completely past the tall row: connector is dropped in both paths.
    window.vscroll_px = 64;
    assert!(f64::from(window.vscroll_px) > f64::from(row2_y));
    both(&mut engine, &frame(vec![window.clone()]), 3);
    let (gone, _) = engine.layout_frame(&frame(vec![window.clone()]), 3, None).unwrap();
    assert!(gone.glyphs.iter().all(|g| !matches!(g, romacs_display_protocol::FrameGlyph::Stretch { tree: Some(_), .. })));
}

/// A `(space :align-to right :rule hairline)` in a truncating window with
/// no right fringe ends at the truncation glyph's column rather than being
/// truncated whole: both layouts keep the rule, and no `$' shows for it.
#[test]
fn an_edge_aligned_rule_survives_a_truncating_window_without_a_fringe() {
    use romacs_layout_input::RuleStyle;
    let mut engine = LayoutEngine::new().unwrap();
    let mut window = snapshot(&mut Rng(13), 1);
    (window.faces, window.width, window.wrap, window.chrome) = (vec![face("Liberation Mono", 20.0)], 120, LineWrap::Truncate, WindowChrome::default());
    (window.text, window.start_byte, window.point_byte) = (TextSlice { utf8: "ab \ncd".into(), face_runs: vec![], raw: vec![], extends: vec![] }, 0, 0);
    (window.images, window.wrap_flips, window.line_numbers, window.mode_line, window.header_line) = (vec![], vec![], None, None, None);
    window.stretches = vec![Stretch { byte: 2, width: StretchWidth::AlignTo(120), tree: None, rule: Some(RuleStyle::Hairline) }];
    both(&mut engine, &frame(vec![window.clone()]), 1);
    let (painted, _) = engine.layout_frame(&frame(vec![window]), 1, None).unwrap();
    let rule = painted.glyphs.iter().find_map(|g| match g {
        romacs_display_protocol::FrameGlyph::Stretch { x, width, rule: Some(_), .. } => Some((*x, *width)), _ => None,
    });
    // Liberation Mono at 20px: 12px columns; the `$' column starts at 108.
    assert_eq!(rule, Some((24.0, 84.0)), "the rule ends at the truncation glyph's column");
    assert!(!painted.glyphs.iter().any(|g| matches!(g, romacs_display_protocol::FrameGlyph::Char { char: '$', .. })));
}

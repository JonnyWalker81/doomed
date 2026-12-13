use romacs_display_protocol::{Color, CursorStyle};
use romacs_vm::Vm;

#[test]
fn point_uses_text_geometry_and_selection_switches_cursor_kind() {
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, col) = romacs_layout::frame_metrics(&face).unwrap();
    vm.set_frame_geometry(800, 600, line, col).unwrap();
    vm.eval_source("(setq a (selected-window)) (set-window-new-pixel a 400) (setq b (split-window-internal a 400 t 0.5)) (set-buffer (get-buffer-create \"cursor\")) (insert \"abc\\nλz\\n\") (set-window-buffer a (current-buffer)) (set-window-buffer b (current-buffer)) (setq mode-line-format '(\"%b\")) (select-window a) (goto-char 2)").unwrap();
    let mut snap = vm.frame_snapshot(800, 600).unwrap();
    let first = snap.windows[0].snapshot.id;
    let second = snap.windows[1].snapshot.id;
    let rum = Color::from_pixel(0x9099d9);
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&snap, 1, first, rum).unwrap();
    assert_eq!(frame.window_cursors.len(), 2, "minibuffer has no cursor");
    let cursor = frame.active_cursor().unwrap();
    assert_eq!(cursor.window_id.get(), first as i64);
    assert_eq!(cursor.style, CursorStyle::FilledBox);
    assert_eq!(cursor.color, rum);
    assert_eq!(cursor.x, col as f32);
    assert_eq!(frame.window_cursors[1].style, CursorStyle::Hollow);
    snap.windows[0].snapshot.point_byte = snap.windows[0].snapshot.text.utf8.len();
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&snap, 2, second, rum).unwrap();
    assert_eq!(frame.active_cursor().unwrap().window_id.get(), second as i64);
    assert_eq!(frame.window_cursors[0].y, 2.0 * line as f32, "EOF after newline owns a cursor slot");
    assert_eq!(frame.window_cursors[0].x, 0.0);
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    for revision in 3..8 {
        let (cached, cached_ends) = engine.layout_frame(&snap, revision, Some((second, rum))).unwrap();
        let (fresh, fresh_ends) = romacs_layout::layout_frame_with_cursors(&snap, revision, second, rum).unwrap();
        assert_eq!(cached.glyphs, fresh.glyphs);
        assert_eq!(cached_ends, fresh_ends);
        assert_eq!(cached.fonts.len(), fresh.fonts.len());
        assert_eq!(cached.active_cursor().unwrap().x, fresh.active_cursor().unwrap().x);
        // The snapshot and resolver are wholly owned; VM compaction cannot invalidate either.
        vm.collect_garbage();
    }
}

/// The kind `cursor-type' names reaches the published cursor: a bar or
/// hbar as thick as it says in the selected window, the unselected kind in
/// the other, and none where the kind is none.
#[test]
fn cursor_type_kinds_are_the_published_cursor_styles() {
    use romacs_layout_input::{CursorKind, CursorKinds};
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, col) = romacs_layout::frame_metrics(&face).unwrap();
    vm.set_frame_geometry(800, 600, line, col).unwrap();
    vm.eval_source("(setq a (selected-window)) (set-window-new-pixel a 400) (setq b (split-window-internal a 400 t 0.5)) (set-buffer (get-buffer-create \"kinds\")) (insert \"abc\") (set-window-buffer a (current-buffer)) (set-window-buffer b (current-buffer))").unwrap();
    let mut snap = vm.frame_snapshot(800, 600).unwrap();
    let (first, rum) = (snap.windows[0].snapshot.id, Color::from_pixel(0x9099d9));
    let styles = |snap: &romacs_layout_input::FrameSnapshot| {
        let (frame, _) = romacs_layout::layout_frame_with_cursors(snap, 1, first, rum).unwrap();
        frame.window_cursors.iter().map(|c| (c.window_id.get() == first as i64, c.style)).collect::<Vec<_>>()
    };
    for window in &mut snap.windows[..2] {
        window.snapshot.cursor = CursorKinds { selected: CursorKind::Bar(3), unselected: CursorKind::Hbar(2) };
    }
    assert_eq!(styles(&snap), [(true, CursorStyle::Bar(3.0)), (false, CursorStyle::Hbar(2.0))]);
    // Oversized: no wider than the glyph, no taller than the row.
    for window in &mut snap.windows[..2] {
        window.snapshot.cursor = CursorKinds { selected: CursorKind::Bar(100), unselected: CursorKind::Hbar(100) };
    }
    assert_eq!(styles(&snap), [(true, CursorStyle::Bar(col as f32)), (false, CursorStyle::Hbar(line as f32))]);
    for window in &mut snap.windows[..2] {
        window.snapshot.cursor = CursorKinds { selected: CursorKind::Box, unselected: CursorKind::None };
    }
    assert_eq!(styles(&snap), [(true, CursorStyle::FilledBox)]);
    // The engine lays a kind change out again rather than showing the
    // last layout's cursor.
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let (frame, _) = engine.layout_frame(&snap, 1, Some((first, rum))).unwrap();
    assert_eq!(frame.active_cursor().unwrap().style, CursorStyle::FilledBox);
    snap.windows[0].snapshot.cursor = CursorKinds { selected: CursorKind::Bar(2), unselected: CursorKind::Bar(1) };
    let (frame, _) = engine.layout_frame(&snap, 2, Some((first, rum))).unwrap();
    assert_eq!(frame.active_cursor().unwrap().style, CursorStyle::Bar(2.0));
}

#[test]
fn unused_faces_do_not_multiply_unicode_bindings() {
    let vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let snapshot = romacs_layout_input::WindowSnapshot { wrap_prefixes: vec![], underline_rules: Default::default(), band_stretches: Default::default(), header_line_rule: None,
        id: 1, width: 800, height: 400, start_byte: 0, point_byte: 0, buffer_version: 1,
        text: romacs_layout_input::TextSlice { extends: vec![], utf8: "Καλημέρα Жизнь".into(), face_runs: vec![], raw: vec![] },
        mode_line: None, mode_line_face: romacs_layout_input::FaceHandle(0), header_line: None, header_line_face: romacs_layout_input::FaceHandle(0), vscroll_px: 0, hscroll: Default::default(), tab_width: 8, wrap: Default::default(), cursor_off: false, cursor: Default::default(), stretches: vec![], images: vec![], wrap_flips: vec![], line_numbers: None, chrome: Default::default(),
        faces: vec![face; 24],
    };
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let frame = engine.layout(&snapshot, 1).unwrap();
    assert_eq!(frame.char_fonts.len(), 1, "only the face that uses Unicode needs bindings");
    assert!(frame.char_fonts[&romacs_display_protocol::FaceId::new(0)].contains_key(&'Ж'));
}


/// An ACTIVE minibuffer (a prompt waiting for keys) is the selected window and
/// shows the selected cursor at point, as GNU's does; the window that called
/// the prompt keeps the non-selected hollow cursor. An inactive echo area
/// still has none (the test above).
#[test]
fn selected_minibuffer_shows_the_active_cursor_at_point() {
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, col) = romacs_layout::frame_metrics(&face).unwrap();
    vm.set_frame_geometry(800, 600, line, col).unwrap();
    vm.eval_source("(setq mode-line-format '(\"%b\")) (set-buffer (get-buffer-create \" *Minibuf-1*\")) (insert \"Name: abc\") (set-window-buffer (minibuffer-window) (current-buffer)) (select-window (minibuffer-window))").unwrap();
    let snap = vm.frame_snapshot(800, 600).unwrap();
    let mini = snap.windows.last().unwrap().snapshot.id;
    let main = snap.windows[0].snapshot.id;
    let rum = Color::from_pixel(0x9099d9);
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&snap, 1, mini, rum).unwrap();
    let cursor = frame.active_cursor().expect("the active minibuffer has a cursor");
    assert_eq!(cursor.window_id.get(), mini as i64);
    assert_eq!(cursor.style, CursorStyle::FilledBox);
    assert_eq!(cursor.x, 9.0 * col as f32, "after \"Name: abc\"");
    let main_cursor = frame.window_cursors.iter().find(|c| c.window_id.get() == main as i64).unwrap();
    assert_eq!(main_cursor.style, CursorStyle::Hollow);
}

/// `internal-show-cursor' (dispnew.c, GNU's blink-cursor-mode) turns one
/// window's cursor off: the frame publishes none for it, the other window
/// keeps its own, and turning it on publishes it again.
#[test]
fn a_cursor_shown_off_is_not_published() {
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, col) = romacs_layout::frame_metrics(&face).unwrap();
    vm.set_frame_geometry(800, 600, line, col).unwrap();
    vm.eval_source("(setq a (selected-window)) (set-window-new-pixel a 400) (setq b (split-window-internal a 400 t 0.5)) (set-buffer (get-buffer-create \"blink\")) (insert \"abc\") (set-window-buffer a (current-buffer)) (set-window-buffer b (current-buffer)) (setq mode-line-format '(\"%b\")) (select-window a)").unwrap();
    let rum = Color::from_pixel(0x9099d9);
    let cursors = |vm: &mut Vm| {
        let snap = vm.frame_snapshot(800, 600).unwrap();
        let (selected, other) = (snap.windows[0].snapshot.id, snap.windows[1].snapshot.id);
        let (frame, _) = romacs_layout::layout_frame_with_cursors(&snap, 1, selected, rum).unwrap();
        let ids: Vec<i64> = frame.window_cursors.iter().map(|c| c.window_id.get()).collect();
        (ids, selected as i64, other as i64)
    };
    let (ids, selected, other) = cursors(&mut vm);
    assert_eq!(ids, [selected, other]);
    vm.eval_source("(internal-show-cursor nil nil)").unwrap();
    assert_eq!(vm.eval_source("(internal-show-cursor-p)").unwrap().display().unwrap(), "nil");
    assert_eq!(cursors(&mut vm).0, [other], "the selected window's cursor is off");
    vm.eval_source("(internal-show-cursor nil t)").unwrap();
    assert_eq!(cursors(&mut vm).0, [selected, other]);
}

/// A buffer with no cursor (`cursor-type' nil) is not a blink: the cursor's
/// paint goes either way, but only a blink keeps what stands on the cursor,
/// an IME's anchor, which would stay where another buffer left it.
#[test]
fn a_buffer_without_a_cursor_is_not_a_blink() {
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, col) = romacs_layout::frame_metrics(&face).unwrap();
    vm.set_frame_geometry(800, 600, line, col).unwrap();
    vm.eval_source("(progn (set-buffer (get-buffer-create \"none\")) (set-window-buffer nil (current-buffer)) (insert \"text\"))").unwrap();
    let cursor = |vm: &mut Vm| {
        let snap = vm.frame_snapshot(800, 600).unwrap();
        let selected = snap.windows[0].snapshot.id;
        let (frame, _) = romacs_layout::layout_frame_with_cursors(&snap, 1, selected, Color::from_pixel(0x9099d9)).unwrap();
        (frame.window_cursors.len(), frame.cursor_blinked_off)
    };
    assert_eq!(cursor(&mut vm), (1, false));
    vm.eval_source("(internal-show-cursor nil nil)").unwrap();
    assert_eq!(cursor(&mut vm), (0, true), "a blink");
    vm.eval_source("(internal-show-cursor nil t)").unwrap();
    vm.eval_source("(setq cursor-type nil)").unwrap();
    assert_eq!(cursor(&mut vm), (0, false), "no cursor");
    vm.eval_source("(internal-show-cursor nil nil)").unwrap();
    assert_eq!(cursor(&mut vm), (0, false), "a blink over no cursor is still none");
}

/// A frame that differs from the last one only in which cursors are off is
/// shown from the last layout, stamped with its own presentation; any other
/// change is laid out again.
#[test]
fn a_cursor_only_change_reuses_the_last_layout() {
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, col) = romacs_layout::frame_metrics(&face).unwrap();
    vm.set_frame_geometry(800, 600, line, col).unwrap();
    vm.eval_source("(set-buffer (get-buffer-create \"reuse\")) (insert \"abc\\ndef\") (set-window-buffer nil (current-buffer)) (setq mode-line-format '(\"%b\")) (goto-char 2)").unwrap();
    let rum = Color::from_pixel(0x9099d9);
    let mut snap = vm.frame_snapshot(800, 600).unwrap();
    let id = snap.windows[0].snapshot.id;
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let (on, ends) = engine.layout_frame(&snap, 1, Some((id, rum))).unwrap();
    snap.windows[0].snapshot.cursor_off = true;
    snap.windows[0].snapshot.buffer_version += 1;
    let (off, off_ends) = engine.layout_frame(&snap, 2, Some((id, rum))).unwrap();
    assert_eq!((off.glyphs == on.glyphs, off_ends == ends), (true, true));
    assert!(off.window_cursors.iter().all(|c| c.window_id.get() != id as i64), "the hidden cursor is not published");
    assert_eq!(off.presentation_id.get(), 2);
    snap.windows[0].snapshot.cursor_off = false;
    let (again, _) = engine.layout_frame(&snap, 3, Some((id, rum))).unwrap();
    assert_eq!(again.window_cursors.iter().map(|c| (c.x, c.y)).collect::<Vec<_>>(), on.window_cursors.iter().map(|c| (c.x, c.y)).collect::<Vec<_>>());
    snap.windows[0].snapshot.point_byte = 5;
    let (moved, _) = engine.layout_frame(&snap, 4, Some((id, rum))).unwrap();
    assert_ne!(moved.active_cursor().unwrap().y, on.active_cursor().unwrap().y, "a moved point is laid out again");
}

/// Under a header line taller than a row (`:height 1.1`), point on a
/// column-0 character of shorter ascent than its row's (here a boxed run
/// beside it raises the row's), which the row settles down past half a
/// row of the frame's grid: the published cursor is that glyph's cell,
/// between the header line and the next row, and covers that glyph alone.
#[test]
fn a_cursor_under_a_tall_header_line_is_its_settled_glyph_s_cell() {
    use romacs_display_protocol::{FrameGlyph, GlyphRowRole};
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, col) = romacs_layout::frame_metrics(&face).unwrap();
    vm.set_frame_geometry(800, 600, line, col).unwrap();
    vm.eval_source("(set-buffer (get-buffer-create \"search\")) (internal-make-lisp-face 'header-line) (internal-set-lisp-face-attribute 'header-line :height 1.1 0) (insert \"x\" (propertize \"abc\" 'face '(:box (:line-width 9))) \"\\nnext\\n\") (setq header-line-format \"Search\") (set-window-buffer (selected-window) (current-buffer)) (goto-char 1)").unwrap();
    let snap = vm.frame_snapshot(800, 600).unwrap();
    let id = snap.windows[0].snapshot.id;
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&snap, 1, id, Color::WHITE).unwrap();
    let cursor = frame.active_cursor().unwrap();
    let char_at = |want: char| frame.glyphs.iter().find_map(|g| match g {
        FrameGlyph::Char { char, row_role: GlyphRowRole::Text, x, y, width, height, .. } if *char == want => Some((*x, *y, *width, *height)),
        _ => None,
    }).unwrap();
    let (x, y, width, _) = char_at('x');
    let (_, row_top, _, _) = char_at('a');
    assert!(y > row_top, "the short glyph settles below its row's top");
    assert_eq!((cursor.x, cursor.y, cursor.width), (x, y, width));
    let header_bottom = frame.glyphs.iter().filter(|g| g.row_role() == Some(GlyphRowRole::HeaderLine))
        .filter_map(FrameGlyph::cell_rect).map(|(_, y, _, h)| y + h).fold(0.0, f32::max);
    assert!(header_bottom > 0.0 && cursor.y >= header_bottom, "below the header line ({header_bottom})");
    assert!(cursor.y + cursor.height <= char_at('n').1, "above the next row");
    let covered: Vec<_> = frame.glyphs.iter().filter(|g| cursor.covers(g)).collect();
    assert!(matches!(covered.as_slice(), [FrameGlyph::Char { char: 'x', .. }]), "{covered:?}");
}

/// An oversized `line-number-current-line` (2.5 times the text's size):
/// its label's second digit lands in the cell of the first character
/// after the gutter, where point is. The box draws that character inverse,
/// never the digit.
#[test]
fn an_oversized_current_line_number_is_not_what_the_box_inverts() {
    use romacs_display_protocol::{FrameGlyph, GlyphRowRole};
    use romacs_layout_input::{FaceHandle, LineNumbers};
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, col) = romacs_layout::frame_metrics(&face).unwrap();
    vm.set_frame_geometry(800, 600, line, col).unwrap();
    vm.eval_source("(set-buffer (get-buffer-create \"numbered\")) (insert \"abc\\n\") (set-window-buffer nil (current-buffer)) (goto-char 1)").unwrap();
    let mut snap = vm.frame_snapshot(800, 600).unwrap();
    let window = &mut snap.windows[0].snapshot;
    let big = romacs_layout_input::Face { pixel_size: window.faces[0].pixel_size * 2.5, ..window.faces[0].clone() };
    window.faces.push(big);
    let current = FaceHandle(u32::try_from(window.faces.len() - 1).unwrap());
    window.line_numbers = Some(LineNumbers { columns: 2, face: FaceHandle(0), current, labels: vec![(0, "11".into(), true)] });
    let id = window.id;
    let (frame, _) = romacs_layout::layout_frame_with_cursors(&snap, 1, id, Color::WHITE).unwrap();
    let cursor = frame.active_cursor().unwrap();
    let romacs_display_protocol::CharCell { x, width, .. } = cursor.char_cell.expect("point is on a");
    let in_cell = |glyph: &&FrameGlyph| matches!(glyph, FrameGlyph::Char { x: at, y, height, .. }
        if *at >= x - 0.5 && *at < x + width - 0.5 && cursor.y + 0.5 >= *y && cursor.y + 0.5 < *y + *height);
    let there: Vec<(char, GlyphRowRole)> = frame.glyphs.iter().filter(in_cell).filter_map(|g| match g {
        FrameGlyph::Char { char, row_role, .. } => Some((*char, *row_role)),
        _ => None,
    }).collect();
    assert_eq!(there, vec![('a', GlyphRowRole::Text), ('1', GlyphRowRole::LineNumber)], "the digit lands in a's cell");
    let covered: Vec<char> = frame.glyphs.iter().filter(|g| cursor.covers(g)).filter_map(|g| match g {
        FrameGlyph::Char { char, .. } => Some(*char),
        _ => None,
    }).collect();
    assert_eq!(covered, vec!['a']);
}

/// A zero-width combining mark not composed with its base (`a` U+0301)
/// is a glyph of its own at the place of the character after it: with
/// point on either, the box draws that one inverse alone, laid out whole
/// or with only the cursor placed anew.
#[test]
fn a_zero_width_mark_and_the_character_after_it_invert_alone() {
    use romacs_display_protocol::{FrameGlyph, FrameGlyphBuffer};
    let mut vm = Vm::new();
    let face = vm.display_default_face().unwrap();
    let (line, col) = romacs_layout::frame_metrics(&face).unwrap();
    vm.set_frame_geometry(800, 600, line, col).unwrap();
    vm.eval_source("(set-buffer (get-buffer-create \"marks\")) (insert \"xa\u{301}B\\n\") (set-window-buffer nil (current-buffer)) (goto-char 1)").unwrap();
    let mut snap = vm.frame_snapshot(800, 600).unwrap();
    let id = snap.windows[0].snapshot.id;
    let covered = |frame: &FrameGlyphBuffer| -> Vec<char> {
        let cursor = frame.active_cursor().unwrap();
        frame.glyphs.iter().filter(|g| cursor.covers(g)).filter_map(|g| match g {
            FrameGlyph::Char { char, .. } => Some(*char),
            _ => None,
        }).collect()
    };
    let mut engine = romacs_layout::LayoutEngine::new().unwrap();
    let (first, _) = engine.layout_frame(&snap, 1, Some((id, Color::WHITE))).unwrap();
    let x_of = |want: char| first.glyphs.iter().find_map(|g| match g {
        FrameGlyph::Char { char, x, .. } if *char == want => Some(*x),
        _ => None,
    });
    assert_eq!(x_of('\u{301}'), x_of('B'), "the mark and B are two glyphs at one place");
    for (revision, (point, want)) in (2..).zip([(2, '\u{301}'), (4, 'B')]) {
        snap.windows[0].snapshot.point_byte = point;
        let (whole, _) = romacs_layout::layout_frame_with_cursors(&snap, revision, id, Color::WHITE).unwrap();
        assert_eq!(covered(&whole), vec![want], "laid out whole, point at {point}");
        let (moved, _) = engine.layout_frame(&snap, revision, Some((id, Color::WHITE))).unwrap();
        assert_eq!(moved.layout_identity, first.layout_identity, "the cursor alone was placed");
        assert_eq!((covered(&moved), moved.window_cursors.clone()), (vec![want], whole.window_cursors), "point at {point}");
    }
}

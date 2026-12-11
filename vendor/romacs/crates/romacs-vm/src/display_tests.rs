use super::*;

#[test]
fn idle_frame_snapshots_read_no_busy_badge_options_or_faces() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.leave_busy();
    let resolutions = || BUSY_COLOR_RESOLUTIONS.with(std::cell::Cell::get);
    let before = resolutions();
    let first = vm.frame_snapshot(640, 480).unwrap();
    assert_eq!(resolutions(), before + 1, "initial face revision");
    for _ in 0..3 {
        let next = vm.frame_snapshot(640, 480).unwrap();
        assert_eq!(next.chrome.busy_caption, first.chrome.busy_caption);
        assert_eq!(next.chrome.busy_plate, first.chrome.busy_plate);
    }
    assert_eq!(resolutions(), before + 1, "idle snapshots read cached colours");
    for option in ["romacs-motion-reduced", "romacs-animation"] {
        assert!(!vm.names.contains_key(option), "the snapshot must not look up {option}");
    }
    vm.eval_source_raw(r##"(defface font-lock-comment-face '((t (:foreground "#123456"))) "Comment.")"##).unwrap();
    assert_eq!(vm.frame_snapshot(640, 480).unwrap().chrome.busy_caption, Some([0x12, 0x34, 0x56]));
    assert_eq!(resolutions(), before + 2, "face changes refresh the cache once");
}

#[test]
fn busy_badge_plate_uses_the_visible_minibuffer_host() {
    let mut vm = Vm::new();
    vm.ensure_windows().unwrap();
    let background = vm.intern("background-color");
    let ink = vm.eval_source_raw(r##""#293842""##).unwrap();
    let top = vm.selected_top_frame();
    let geometry = crate::frame::ChildGeometry { left: 10, top: 10, width: 280, height: 80, border: 0 };
    let child = vm.allocate_child_frame(top, vm.buffer_cell(), geometry, vec![(background, ink)]).unwrap();
    let child_id = vm.frame(child).unwrap().id;
    vm.frame_mut(child).unwrap().visible = true;
    let fallback = vm.frame_snapshot(640, 480).unwrap().chrome.busy_plate;
    let child = vm.frame_of_id(child_id).unwrap();
    vm.host_minibuffer(vm.selected_top_frame(), Some(child)).unwrap();
    assert_eq!(vm.frame_snapshot(640, 480).unwrap().chrome.busy_plate, Some(([0x29, 0x38, 0x42], 0.0)));
    let child = vm.frame_of_id(child_id).unwrap();
    vm.frame_mut(child).unwrap().visible = false;
    assert_eq!(vm.frame_snapshot(640, 480).unwrap().chrome.busy_plate, fallback);
}

#[test]
fn snapshot_survives_source_string_and_property_compaction() {
    let mut vm = Vm::new();
    vm.set_gc_moving(true);
    vm.set_collection_floor(1_000_000);
    vm.eval_source_raw("(progn (vector 9) (cons 8 nil))").unwrap();
    vm.eval_source_raw(
        r##"(progn
      (defface g1-face '((t (:foreground "#ff0000"))) "G1")
      (setq source (copy-sequence "Ωμέγα Hello\n"))
      (setq property (list 'g1-face))
      (put-text-property 6 11 'face property source)
      (set-buffer (get-buffer-create "g1"))
      (insert source)
      (set-window-buffer nil (current-buffer)))"##,
    )
    .unwrap();
    let source = vm.eval_source_raw("source").unwrap();
    let property = vm.eval_source_raw("property").unwrap();
    let mut roots = [source, property];
    let snapshot = vm.display_snapshot(640, 480).unwrap();
    vm.collect(&mut roots);
    assert_ne!(roots[0], source, "source string must really move");
    assert_ne!(roots[1], property, "source property cons must really move");
    assert_eq!(vm.source_string(roots[0]).unwrap(), "Ωμέγα Hello\n");
    let after = vm
        .display_snapshot(640, 480)
        .expect("target extraction after compaction");
    assert_eq!(snapshot, after);
    let red = snapshot
        .text
        .face_runs
        .iter()
        .find(|r| snapshot.faces[r.face.0 as usize].foreground == [255, 0, 0])
        .expect("owned red run after GC");
    assert_eq!(&snapshot.text.utf8[red.bytes.clone()], "Hello");
}
/// D3 / VM2-FACEFN1: the lface keeps a function :height as GNU does; the
/// theme, which holds data only, gets the function's value over the default
/// face's height. Validation calls the function with 10 (merge_face_heights)
/// and refuses one that yields no positive integer, signalling or not.
#[test]
fn a_function_height_stays_in_the_lface_and_realizes_over_the_default_height() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let eval = |vm: &mut Vm, s: &str| vm.eval_source(s).map(|v| v.display().unwrap()).unwrap_or_else(|e| format!("VM-ERROR {e}"));
    eval(&mut vm, "(internal-set-lisp-face-attribute 'default :height 200 (selected-frame))");
    eval(&mut vm, "(internal-make-lisp-face 'fh-face)");
    eval(&mut vm, "(defun fh-half (h) (if (integerp h) (/ h 2) h))");
    assert_eq!(eval(&mut vm, "(progn (internal-set-lisp-face-attribute 'fh-face :height 'fh-half (selected-frame)) (internal-get-lisp-face-attribute 'fh-face :height (selected-frame)))"), "fh-half");
    assert_eq!(vm.snapshot_face("fh-face").unwrap().pixel_size, 100.0 * 96.0 / 720.0);
    for bad in ["(lambda (_) nil)", "(lambda (_) (error \"x\"))"] {
        assert_eq!(eval(&mut vm, &format!("(condition-case e (internal-set-lisp-face-attribute 'fh-face :height {bad} (selected-frame)) (error (car (cdr e))))")),
                   "\"Face height does not produce a positive integer\"", "{bad}");
    }
    assert_eq!(eval(&mut vm, "(internal-get-lisp-face-attribute 'fh-face :height (selected-frame))"), "fh-half");
}

#[test]
fn a_band_shows_control_characters_as_gnu_display_does() {
    // TAB, ^A and U+0085 in a header line: caret forms and an octal
    // escape, the face runs moved with the text they cover.
    let (text, runs, _) = super::shown_band("a\tb\u{1}c\u{85}d", vec![(0..1, 'x'), (1..4, 'y'), (4..8, 'z')], &[]);
    assert_eq!(text, "a^Ib^Ac\\205d");
    assert_eq!(runs, vec![(0..1, 'x'), (1..6, 'y'), (6..12, 'z')]);
    let (plain, same, _) = super::shown_band("plain", vec![(0..5, 'x')], &[]);
    assert_eq!((plain.as_str(), same), ("plain", vec![(0..5, 'x')]));
    // A `(space ...)' run shows as one placeholder at its stretch, the
    // runs after it moved back.
    let align = romacs_layout_input::StretchWidth::AlignTo(40);
    let (spaced, runs, stretches) = super::shown_band("ab   cd", vec![(0..2, 'x'), (2..5, 'y'), (5..7, 'z')], &[(2..5, align)]);
    assert_eq!(spaced, "ab cd");
    assert_eq!(runs, vec![(0..2, 'x'), (2..3, 'y'), (3..5, 'z')]);
    assert_eq!(stretches, vec![romacs_layout_input::Stretch { byte: 2, width: align, tree: None, rule: None }]);
}

/// A lone surrogate and a code above U+10FFFF are not printable, so a
/// window row shows each as GNU's octal escape in `escape-glyph'
/// (get_next_display_element), not the Unicode character its placeholder
/// borrows; those characters themselves show as themselves.
#[test]
fn a_row_shows_codes_unicode_lacks_as_octal_escapes_and_their_twins_as_themselves() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(
        r##"(progn
      (internal-make-lisp-face 'escape-glyph)
      (internal-set-lisp-face-attribute 'escape-glyph :foreground "#123456" (selected-frame))
      (set-buffer (get-buffer-create "placeholders"))
      (insert (string ?a #xd800 #x11f600 #x1f600 #xe800 #xe9 ?b) "\n")
      (set-window-buffer nil (current-buffer)))"##,
    )
    .unwrap();
    let snapshot = vm.display_snapshot(640, 480).unwrap();
    let text = &snapshot.text;
    let row = "a\\154000\\4373000\u{1f600}\u{e800}\u{e9}b";
    let start = text.utf8.find(row).unwrap_or_else(|| panic!("{:?}", text.utf8));
    let escaped = |at: usize| text.face_runs.iter().find(|run| run.bytes.contains(&(start + at)))
        .is_some_and(|run| snapshot.faces[run.face.0 as usize].foreground == [0x12, 0x34, 0x56]);
    let escapes = 1..1 + "\\154000\\4373000".len();
    assert!(escapes.clone().all(escaped), "{:?}", text.face_runs);
    assert!(!escaped(0) && !(escapes.end..row.len()).any(escaped), "{:?}", text.face_runs);
}

#[test]
fn set_window_vscroll_initializes_selected_window_before_validating_amount() {
    let mut vm = Vm::new();
    assert_eq!(vm.selected_window_peek(), Value::UNBOUND);
    let err = vm.eval_source(r#"(set-window-vscroll nil "not-a-number")"#).unwrap_err();
    assert!(err.contains("numberp"), "unexpected error: {err}");
    assert_ne!(
        vm.selected_window_peek(),
        Value::UNBOUND,
        "set-window-vscroll must initialize the selected window before validating VSCROLL"
    );
}

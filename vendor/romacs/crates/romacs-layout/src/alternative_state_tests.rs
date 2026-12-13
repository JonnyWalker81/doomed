use super::*;
use romacs_layout_input::{
    FaceHandle, FontAlternativeState, FontSelectionState, PlacedWindowSnapshot,
};

#[test]
fn alternative_snapshot_skipped_round_trip_reaches_retained_resolver() {
    let mut engine = LayoutEngine::new().unwrap();
    let mut snapshot = FrameSnapshot {
        font_selection: FontSelectionState::default(),
        font_alternatives: FontAlternativeState::default(), fontsets: Default::default(), no_font: Default::default(),
        background_alpha: 1.0,
        width: 400,
        height: 300,
        children: vec![], tab_bar: None, chrome: Default::default(), pane_headers: None, windows: vec![PlacedWindowSnapshot {
            buffer_id: None,
            x: 0,
            y: 0,
            snapshot: WindowSnapshot { wrap_prefixes: vec![], underline_rules: Default::default(), band_stretches: Default::default(), header_line_rule: None,
                id: 1,
                width: 400,
                height: 300,
                start_byte: 0,
                point_byte: 0,
                buffer_version: 0,
                text: TextSlice { extends: vec![],
                    utf8: "A".into(),
                    face_runs: vec![],
                    raw: vec![],
                },
                mode_line: None,
                mode_line_face: FaceHandle(0), header_line: None, header_line_face: FaceHandle(0),
                vscroll_px: 0, hscroll: Default::default(), tab_width: 8, wrap: Default::default(), cursor_off: false, cursor: Default::default(), stretches: vec![], images: vec![], wrap_flips: vec![], line_numbers: None, chrome: Default::default(),
                faces: vec![Face { decor: Default::default(),
                    foreground: [255; 3],
                    background: [0; 3],
                    family: "monospace".into(),
                    pixel_size: 16.0, weight: 400, italic: false, width: 5,
                }],
            },
        }],
    };
    engine.layout_frame(&snapshot, 1, None).unwrap();
    let before = snapshot.clone();
    snapshot
        .font_alternatives
        .set_family_alist(vec![vec!["missing".into(), "monospace".into()]]);
    snapshot.font_alternatives.set_family_alist(vec![]);
    assert_eq!(
        snapshot.font_alternatives.family_alist(),
        before.font_alternatives.family_alist()
    );
    assert_ne!(
        snapshot.font_alternatives.revision(),
        before.font_alternatives.revision()
    );
    engine.layout_frame(&snapshot, 2, None).unwrap();
    assert_eq!(
        engine.store.fonts().alternative_state(),
        &snapshot.font_alternatives,
        "LAYOUT_ADOPTS_ALTERNATIVE_REVISION_ON_SKIPPED_ROUND_TRIP"
    );
    assert_eq!(
        before.font_alternatives.revision(),
        0,
        "previous snapshot is immutable"
    );
}

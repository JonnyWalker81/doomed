use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::camera::{
    CameraCancelled, camera_candidates, camera_occluders, camera_project, camera_target_points,
    camera_views, camera_visibility, camera_visibility_cancellable,
};
use super::obj::{ObjError, ObjLimits, ObjMesh, parse_number, parse_obj};
use super::scene::{
    BarycentricError, MAX_MODEL_TRIANGLES, MAX_MODEL_VERTICES, ModelScene, barycentric,
    face_normal, ldexp, remaining_limits, triangle_frame,
};
use super::validate::{
    CameraRequest, SceneBudget, SceneValidationError, format_revision_lisp, parse_manifest,
    validate_scene_geometry, validate_scene_geometry_cancellable,
};

fn mesh(text: &str) -> ObjMesh {
    parse_obj(text.as_bytes(), remaining_limits(&[])).unwrap()
}

fn assert_vec3_exact(got: [f64; 3], expected: [f64; 3], ctx: &str) {
    assert_eq!(got.map(f64::to_bits), expected.map(f64::to_bits), "{ctx}: {got:?} != {expected:?}");
}

#[test]
fn obj_strict_numbers_and_fan_triangulation() {
    for good in ["1", "-1", "+1", "1.", ".5", "1.5e3", "1E-2", "-0.0", "1e6"] {
        assert!(parse_number(good, 1).is_ok(), "{good}");
    }
    for bad in ["inf", "nan", "1e", "e5", ".", "1_0", "0x1", "--1", ""] {
        assert!(matches!(parse_number(bad, 1), Err(ObjError::BadNumber { .. })));
    }
    assert_eq!(
        parse_number("1000001", 1),
        Err(ObjError::NumberOutOfBounds { line: 1 })
    );
    let quad = mesh("v 0 0 0\nv 10 0 0\nv 10 10 0\nv 0 10 0\nf -4 -3 -2 -1\n");
    assert_eq!(quad.triangles, vec![[0, 1, 2], [0, 2, 3]]);
    assert_vec3_exact(
        quad.vertices[quad.triangles[1][1] as usize],
        [10.0, 10.0, 0.0],
        "quad vertex",
    );
}

#[test]
fn compensated_triangle_frame_and_barycentric_match_gnosis_numeric() {
    let e = ldexp(1.0, -27);
    let oblique = [
        [0.0, 0.0, 0.0],
        [1.0, 1.0 + e, 0.0],
        [1.0 + e, 1.0 + 2.0 * e, 0.0],
    ];
    let query = [0.75 + 0.5 * e, 0.75 + 1.25 * e, 0.0];
    let expected = [0.25, 0.25, 0.5];
    for cycle in 0..3 {
        let tri = [oblique[cycle], oblique[(cycle + 1) % 3], oblique[(cycle + 2) % 3]];
        assert!(triangle_frame(tri).is_some(), "cycle {cycle} must be non-degenerate");
        assert!(face_normal(tri).is_some());
        let got = barycentric(query, tri).unwrap();
        let exp = [expected[cycle], expected[(cycle + 1) % 3], expected[(cycle + 2) % 3]];
        assert_vec3_exact(got, exp, "exact cyclic weights");
    }
    // Exact collinearity must remain rejected.
    let collinear = [[0.0, 0.0, 0.0], [5617.0, 1732.0, 9116.0], [28085.0, 8660.0, 45580.0]];
    assert!(triangle_frame(collinear).is_none());
    assert_eq!(
        barycentric([0.0; 3], collinear),
        Err(BarycentricError::DegenerateTriangle)
    );
    // Tiny scales and subnormals keep their normal.
    assert!(face_normal([[0.0; 3], [1e-200, 0.0, 0.0], [1e-200, 1e-209, 0.0]]).is_some());
    assert!(face_normal([[0.0; 3], [5e-324, 0.0, 0.0], [0.0, 5e-324, 0.0]]).is_some());
    // Large scaled off-plane vector does not overflow splitter.
    let s = ldexp(1.0, -1010);
    let b = barycentric([1.0, 1.0, 1.0], [[0.0; 3], [s, -s, 0.0], [s, s, -2.0 * s]]).unwrap();
    assert_vec3_exact(b, [1.0, 0.0, 0.0], "off-plane clamp");
}

#[test]
fn camera_projection_candidates_and_occlusion() {
    let p = camera_project([0.0, -90.0, 2.0], [0.0, 0.0, 1.0]);
    assert!((p[0]).abs() < 1e-12);
    assert!((p[1] - 1.6).abs() < 1e-12);
    assert!((p[2]).abs() < 1e-12);

    let cands = camera_candidates([10.0, -90.0, 1.0], [25.0, 15.0, 0.1]);
    // Matches gnosis-model-camera-candidates's rounding guard: 1.1 - 1.0 > 0.1 in f64.
    assert_eq!(cands.len(), 6);
    assert_vec3_exact(cands[0], [35.0, -90.0, 1.0], "first candidate");
    for c in &cands {
        assert!((c[0] - 10.0).abs() <= 25.0);
        assert!((c[1] - -90.0).abs() <= 15.0);
        assert!((c[2] - 1.0).abs() <= 0.1);
    }
    assert!(camera_candidates([0.0, -90.0, 1.0], [0.0, 0.0, 0.0]).is_empty());

    let target = mesh("v -0.01 -0.01 0\nv 0.01 -0.01 0\nv 0 0.01 0\nf 1 2 3\n");
    let wall = mesh("v 0.05 -0.5 0.5\nv 0.8 -0.5 0.5\nv 0.05 0.5 0.5\nf 1 2 3\n");
    let points = camera_target_points(&target, [0.0; 3], 1.0, None);
    let occ = camera_occluders(
        &[&target, &wall],
        0,
        None,
        [0.0; 3],
        1.0,
        &points,
        &[[0.0, 0.0, 1.0], [-25.0, 0.0, 1.0]],
    );
    assert_eq!(occ.len(), 1);
    assert_eq!(camera_visibility(&occ, [0.0, 0.0, 1.0], &points), (4, 4));
    assert_eq!(camera_visibility(&occ, [-25.0, 0.0, 1.0], &points), (0, 4));
    let views = camera_views(
        &[&target, &wall],
        0,
        None,
        [0.0; 3],
        1.0,
        [0.0, 0.0, 1.0],
        [25.0, 0.0, 0.0],
        &points,
    );
    assert_eq!(views, vec![[25.0, 0.0, 1.0], [15.0, 0.0, 1.0], [10.0, 0.0, 1.0]]);
}

#[test]
fn camera_visibility_handles_over_20k_occluders_without_bailout() {
    let target = mesh("v -0.01 -0.01 0\nv 0.01 -0.01 0\nv 0 0.01 0\nf 1 2 3\n");
    // 25,000 foreground wall triangles (exceeds legacy 20k Elisp bailout).
    let wall = ObjMesh {
        vertices: vec![[0.05, -0.5, 0.5], [0.8, -0.5, 0.5], [0.05, 0.5, 0.5]],
        triangles: vec![[0, 1, 2]; 25_000],
    };
    let points = camera_target_points(&target, [0.0; 3], 1.0, None);
    let views = camera_views(
        &[&target, &wall],
        0,
        None,
        [0.0; 3],
        1.0,
        [0.0, 0.0, 1.0],
        [25.0, 0.0, 0.0],
        &points,
    );
    assert!(views.contains(&[25.0, 0.0, 1.0]));
    assert!(!views.iter().any(|v| v[0] < 0.0));
}

#[test]
fn manifest_and_scene_validation_covers_v2_targets_and_revision_lisp() {
    let json = br#"{
        "version": 2,
        "objects": [{"id": "mesh", "label": "Surface", "path": "surface.obj"}],
        "targets": [
            {"id": "whole", "label": "Whole", "mesh": "mesh", "kind": "object"},
            {"id": "tip", "label": "Tip", "mesh": "mesh", "kind": "point", "face": 0, "barycentric": [0.2, 0.4, 0.4], "tolerance": 1},
            {"id": "patch", "label": "Patch", "mesh": "mesh", "kind": "region", "faces": [1]}
        ],
        "initial_view": [0, 0, 1],
        "license": "CC0",
        "source": "Unit test"
    }"#;
    let parsed = parse_manifest(json, None, None).unwrap();
    let quad = mesh("v 0 0 0\nv 10 0 0\nv 10 10 0\nv 0 10 0\nf -4 -3 -2 -1\n");
    let validated = validate_scene_geometry(
        parsed,
        &[&quad],
        Some(CameraRequest {
            target_id: "tip",
            view: [0.0, 0.0, 1.0],
            bounds: [25.0, 15.0, 0.1],
        }),
    )
    .unwrap();
    assert_eq!(validated.counts, vec![("mesh".to_owned(), 2)]);
    assert_eq!(validated.points.len(), 1);
    assert_eq!(validated.points[0].0, "tip");
    assert!((validated.points[0].1[0] - 8.0).abs() < 1e-12);
    assert!((validated.points[0].1[1] - 4.0).abs() < 1e-12);
    assert!(!validated.views.is_empty());

    let mut hashes = BTreeMap::new();
    hashes.insert("scene.json".to_owned(), "aa".to_owned());
    hashes.insert("a.obj".to_owned(), "bb".to_owned());
    assert_eq!(
        format_revision_lisp(&hashes),
        "((\"a.obj\" \"bb\") (\"scene.json\" \"aa\"))"
    );

    let bad = parse_obj(
        b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
        ObjLimits {
            max_vertices: 2,
            max_triangles: 10,
        },
    );
    assert_eq!(bad, Err(ObjError::TooManyVertices { max: 2 }));
    assert!(ModelScene::new(vec![quad]).is_ok());
}

#[test]
fn scene_budget_and_validate_geometry_enforce_cumulative_vertex_and_triangle_caps() {
    let two_objects = br#"{
        "objects": [
            {"id": "a", "label": "A", "path": "a.obj"},
            {"id": "b", "label": "B", "path": "b.obj"}
        ],
        "initial_view": [0, 0, 1],
        "license": "CC0",
        "source": "Budget test"
    }"#;

    // Two meshes each below MAX_MODEL_VERTICES whose cumulative vertices exceed the cap.
    let half_plus = MAX_MODEL_VERTICES / 2 + 1;
    let mut verts = vec![[0.0, 0.0, 0.0]; half_plus];
    verts[1] = [1.0, 0.0, 0.0];
    verts[2] = [0.0, 1.0, 0.0];
    let mesh_verts = ObjMesh {
        vertices: verts,
        triangles: vec![[0, 1, 2]],
    };
    let parsed = parse_manifest(two_objects, None, None).unwrap();
    let err = validate_scene_geometry(parsed, &[&mesh_verts, &mesh_verts], None).unwrap_err();
    assert!(err.contains("vertices"), "expected vertex cap error, got: {err}");

    // SceneBudget tracks remaining limits incrementally across repeated or distinct meshes.
    let mut budget = SceneBudget::default();
    assert_eq!(budget.remaining().max_vertices, MAX_MODEL_VERTICES);
    assert_eq!(budget.remaining().max_triangles, MAX_MODEL_TRIANGLES);
    budget.record(half_plus, 1).unwrap();
    assert_eq!(budget.remaining().max_vertices, MAX_MODEL_VERTICES - half_plus);
    assert_eq!(budget.remaining().max_triangles, MAX_MODEL_TRIANGLES - 1);
    assert!(budget.record(half_plus, 1).is_err());

    // Two meshes whose cumulative triangles exceed MAX_MODEL_TRIANGLES.
    let tri_half_plus = MAX_MODEL_TRIANGLES / 2 + 1;
    let mesh_tris = ObjMesh {
        vertices: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        triangles: vec![[0, 1, 2]; tri_half_plus],
    };
    let parsed_tris = parse_manifest(two_objects, None, None).unwrap();
    let err_tris = validate_scene_geometry(parsed_tris, &[&mesh_tris, &mesh_tris], None).unwrap_err();
    assert!(err_tris.contains("triangles"), "expected triangle cap error, got: {err_tris}");

    // Cancellation propagates cleanly from validate_scene_geometry_cancellable.
    let single = br#"{
        "objects": [{"id": "a", "label": "A", "path": "a.obj"}],
        "initial_view": [0, 0, 1],
        "license": "CC0",
        "source": "Cancel test"
    }"#;
    let parsed_cancel = parse_manifest(single, None, None).unwrap();
    let simple = mesh("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n");
    assert_eq!(
        validate_scene_geometry_cancellable(parsed_cancel, &[&simple], None, &|| true).unwrap_err(),
        SceneValidationError::Cancelled
    );
}

#[test]
fn camera_visibility_and_scene_validation_abort_promptly_inside_camera_scan() {
    let target = mesh("v -0.01 -0.01 0\nv 0.01 -0.01 0\nv 0 0.01 0\nf 1 2 3\n");
    let wall = ObjMesh {
        vertices: vec![[0.05, -0.5, 0.5], [0.8, -0.5, 0.5], [0.05, 0.5, 0.5]],
        triangles: vec![[0, 1, 2]; 2_048],
    };
    let points = camera_target_points(&target, [0.0; 3], 1.0, None);
    let occ = camera_occluders(
        &[&target, &wall],
        0,
        None,
        [0.0; 3],
        1.0,
        &points,
        &[[0.0, 0.0, 1.0]],
    );
    assert_eq!(occ.len(), 2_048);

    // Cancel after 3 polls inside camera_visibility_cancellable (entry + 512 triangles),
    // well before scanning all 2,048 occluders.
    let mut vis_polls = 0usize;
    let vis_res = camera_visibility_cancellable(&occ, [0.0, 0.0, 1.0], &points, &mut || {
        vis_polls += 1;
        vis_polls >= 3
    });
    assert_eq!(vis_res, Err(CameraCancelled));
    assert_eq!(vis_polls, 3);

    // Through validate_scene_geometry_cancellable with CameraRequest: let framing and
    // occluder collection start finish (first 12 polls return false), then cancel inside
    // the camera visibility scan.
    let two_objects = br#"{
        "objects": [
            {"id": "target", "label": "Target", "path": "target.obj"},
            {"id": "wall", "label": "Wall", "path": "wall.obj"}
        ],
        "initial_view": [0, 0, 1],
        "license": "CC0",
        "source": "Camera cancel test"
    }"#;
    let parsed = parse_manifest(two_objects, None, None).unwrap();
    let polls = AtomicUsize::new(0);
    let err = validate_scene_geometry_cancellable(
        parsed,
        &[&target, &wall],
        Some(CameraRequest {
            target_id: "target",
            view: [0.0, 0.0, 1.0],
            bounds: [25.0, 15.0, 0.1],
        }),
        &|| polls.fetch_add(1, Ordering::Relaxed) >= 12,
    )
    .unwrap_err();
    assert_eq!(err, SceneValidationError::Cancelled);
    assert_eq!(polls.load(Ordering::Relaxed), 13);
}

/// A version 2 scene names every mesh: each mesh without an authored
/// whole-object target gains its object as a fallback target (cameras
/// find it), unless an authored target already holds that id.
#[test]
fn v2_scenes_project_fallback_object_targets_for_untargeted_meshes() {
    let json = br#"{
        "version": 2,
        "objects": [
            {"id": "skull", "label": "Skull", "path": "skull.obj"},
            {"id": "jaw", "label": "Mandible", "path": "jaw.obj"},
            {"id": "hyoid", "label": "Hyoid", "path": "hyoid.obj"}
        ],
        "targets": [
            {"id": "tip", "label": "Tip", "mesh": "skull", "kind": "point", "face": 0, "barycentric": [0.2, 0.4, 0.4], "tolerance": 1},
            {"id": "hyoid", "label": "Angle", "mesh": "jaw", "kind": "region", "faces": [1]}
        ],
        "initial_view": [0, 0, 1],
        "license": "CC0",
        "source": "Unit test"
    }"#;
    let quad = mesh("v 0 0 0\nv 10 0 0\nv 10 10 0\nv 0 10 0\nf -4 -3 -2 -1\n");
    let views_of = |target_id| {
        validate_scene_geometry(
            parse_manifest(json, None, None).unwrap(),
            &[&quad, &quad, &quad],
            Some(CameraRequest {
                target_id,
                view: [0.0, 0.0, 1.0],
                bounds: [25.0, 15.0, 0.1],
            }),
        )
    };
    // The point-only skull and the region-only jaw are whole targets too.
    assert!(!views_of("skull").unwrap().views.is_empty());
    assert!(!views_of("jaw").unwrap().views.is_empty());
    // The hyoid mesh's id belongs to an authored target: no fallback
    // replaces it, and its views are the authored region's.
    assert!(views_of("hyoid").is_ok());
    assert_eq!(
        views_of("nothing").err().as_deref(),
        Some("Model target is absent from its pinned scene")
    );
}

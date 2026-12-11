//! Native 3D models drawn by the GPU renderer (lisp/graphics/romacs-model.el,
//! prim/leaf/model.rs) and pure Rust scene validation / camera visibility
//! shared via `romacs_display_protocol::model`.
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use romacs_display_protocol::model::obj::{
    MAX_OBJ_FILE_BYTES, ObjError, ObjLimits, ObjMesh, ObjParser, READ_CHUNK,
};
use romacs_display_protocol::model::scene::{
    BarycentricError, MAX_MODEL_TRIANGLES, MAX_MODEL_VERTICES, SceneError, barycentric,
    validate_mesh_triangles,
};
use romacs_display_protocol::model::validate::{
    CameraRequest, MAX_MANIFEST_BYTES, OrderedJson, SceneBudget, SceneValidationError,
    ValidatedScene, format_revision_lisp, parse_manifest, validate_scene_geometry_cancellable,
};
use romacs_display_protocol::model::ModelView;
use sha2::{Digest, Sha256};

use super::Value;
use super::leaf_scalars::number;
use super::orderless::{elements, list};
use crate::prim::{Fault, Leaf};

// Whether the open display has a live GPU renderer that can draw models.
defsubr! { name = "romacs-model--available-p", gnu = "romacs:display", effect = Reads,
fn romacs_model_available_p(cx) { Ok(cx.model_available()) }}

// Create a model of MESHES, each (FILE SHA256-OR-NIL), at VIEW (YAW PITCH
// ZOOM) on BACKGROUND (R G B in 0..1), WIDTH x HEIGHT logical pixels: its
// surface id.  It loads asynchronously; a failure comes as its `failed' event.
defsubr! { name = "romacs-model--create", gnu = "romacs:display", effect = Global,
fn romacs_model_create(cx, meshes: Value, view: Value, background: Value, width: Value, height: Value) {
    cx.model_create(meshes, view, background, width, height)
}}

// Request REQ: camera YAW PITCH ZOOM for model ID, looking at TARGET (X Y
// Z) in the model's normalised frame, or at its centre when nil.
defsubr! { name = "romacs-model--set-view", gnu = "romacs:display", effect = Global,
fn romacs_model_set_view(cx, id: Value, req: Value, yaw: Value, pitch: Value, zoom: Value; optional target: Value) {
    cx.model_set_view(id, req, yaw, pitch, zoom, target)
}}

// Request REQ: model ID's per-mesh DISPLAYS, each (INDEX MODE PICKABLE [R
// G B [A]]) with MODE `visible', `ghost' or `hidden'; meshes not listed
// are drawn solid, pickable and bone-coloured.
defsubr! { name = "romacs-model--set-display", gnu = "romacs:display", effect = Global,
fn romacs_model_set_display(cx, id: Value, req: Value, displays: Value) {
    cx.model_set_display(id, req, displays)
}}

// Request REQ: model ID's highlight TARGET (a plist naming a mesh index) or
// nil, and SELECTED mesh index or nil.
defsubr! { name = "romacs-model--set-highlight", gnu = "romacs:display", effect = Global,
fn romacs_model_set_highlight(cx, id: Value, req: Value, target: Value, selected: Value) {
    cx.model_set_highlight(id, req, target, selected)
}}

// Request REQ: model ID's highlight as LAYERS, each (TARGET R G B).
defsubr! { name = "romacs-model--set-highlight-layers", gnu = "romacs:display", effect = Global,
fn romacs_model_set_highlight_layers(cx, id: Value, req: Value, layers: Value) {
    cx.model_set_highlight_layers(id, req, layers)
}}

// Request REQ: model ID drawn WIDTH x HEIGHT logical pixels.
defsubr! { name = "romacs-model--resize", gnu = "romacs:display", effect = Global,
fn romacs_model_resize(cx, id: Value, req: Value, width: Value, height: Value) {
    cx.model_resize(id, req, width, height)
}}

// Request REQ: keep model ID's last picture and stop its interaction.
defsubr! { name = "romacs-model--freeze", gnu = "romacs:display", effect = Global,
fn romacs_model_freeze(cx, id: Value, req: Value) { cx.model_freeze(id, req) }}

// Free surface ID now: t if it was live, nil if already freed or unknown.
defsubr! { name = "romacs-surface-destroy", gnu = "romacs:display", effect = Global,
fn romacs_surface_destroy(cx, id: Value) { cx.surface_destroy(id) }}

// Validate scene JSON FILE and all referenced OBJ geometry in one pass.
// Optional LICENSE and SOURCE override manifest provenance.  When TARGET,
// VIEW and CAMERA bounds are given, also compute varied review cameras
// keeping TARGET visible.  Return (:manifest :revision :names :centre
// :radius :counts :points :views) or signal `user-error'.
defsubr! { name = "romacs-model-validate-scene", gnu = "romacs:model", effect = Reads,
fn romacs_model_validate_scene(
    cx, file: Value;
    optional license: Value, source: Value, target: Value, view: Value, camera: Value
) {
    let path_str = require_string(cx, file)?;
    let license = optional_string(cx, license)?;
    let source = optional_string(cx, source)?;
    let cam = parse_camera_args(cx, target, view, camera)?;
    let (validated, revision) = run_quittable_model_op(cx, |cancelled| {
        validate_scene_file(
            Path::new(&path_str),
            license.as_deref(),
            source.as_deref(),
            cam.as_ref().map(|(t, v, b)| CameraRequest {
                target_id: t.as_str(),
                view: *v,
                bounds: *b,
            }),
            cancelled,
        )
    })?;
    Ok(validated_to_lisp(cx, &validated, &revision))
}}

// Validate OBJ FILE; with integer FACE return its triangle ((X Y Z) ...)
// in original coordinates, else return its triangle count.
defsubr! { name = "romacs-model-obj-triangle", gnu = "romacs:model", effect = Reads,
fn romacs_model_obj_triangle(cx, file: Value; optional face: Value) {
    let path_str = require_string(cx, file)?;
    let path = Path::new(&path_str);
    check_parent_not_symlink(path, "Asset file unavailable")
        .map_err(|msg| user_error(cx, &msg))?;
    let limits = ObjLimits {
        max_vertices: MAX_MODEL_VERTICES,
        max_triangles: MAX_MODEL_TRIANGLES,
    };
    let (mesh, _) = run_quittable_model_op(cx, |cancelled| {
        read_and_parse_obj(path, limits, cancelled)
    })?;
    if face == Value::NIL {
        let count = i64::try_from(mesh.triangles.len())
            .ok()
            .and_then(Value::fixnum)
            .ok_or_else(|| user_error(cx, "OBJ requires 1..2000000 triangles"))?;
        return Ok(count);
    }
    let idx = face
        .integer_value()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| user_error(cx, "Invalid face index"))?;
    let tri = mesh
        .triangles
        .get(idx)
        .ok_or_else(|| user_error(cx, "Face index out of range"))?;
    let corners = [
        vec3_to_lisp(cx, mesh.vertices[tri[0] as usize]),
        vec3_to_lisp(cx, mesh.vertices[tri[1] as usize]),
        vec3_to_lisp(cx, mesh.vertices[tri[2] as usize]),
    ];
    Ok(list(cx, &corners))
}}

// Return clamped compensated barycentric weights (W0 W1 W2) of POINT
// projected onto TRIANGLE ((X0 Y0 Z0) (X1 Y1 Z1) (X2 Y2 Z2)).
defsubr! { name = "romacs-model-barycentric", gnu = "romacs:model", effect = Pure,
fn romacs_model_barycentric(cx, point: Value, triangle: Value) {
    let pt = read_vec3(cx, point)?;
    let verts = seq_items(cx, triangle)?;
    if verts.len() != 3 {
        return Err(user_error(cx, "Triangle requires three vertices"));
    }
    let tri = [
        read_vec3(cx, verts[0])?,
        read_vec3(cx, verts[1])?,
        read_vec3(cx, verts[2])?,
    ];
    let weights = barycentric(pt, tri).map_err(|err| match err {
        BarycentricError::DegenerateTriangle => user_error(cx, "Degenerate surface triangle"),
        BarycentricError::PrecisionExceeded => {
            user_error(cx, "Surface coordinates exceed numeric precision")
        }
    })?;
    Ok(vec3_to_lisp(cx, weights))
}}

fn user_error(cx: &mut Leaf<'_>, message: &str) -> Fault {
    let text = cx.string(message);
    let data = cx.cons(text, Value::NIL);
    Fault::Signal(cx.intern("user-error"), data)
}

fn require_string(cx: &Leaf<'_>, value: Value) -> Result<String, Fault> {
    cx.string_text(value)
        .map_err(|_| Fault::Wrong("stringp", value))
}

fn optional_string(cx: &Leaf<'_>, value: Value) -> Result<Option<String>, Fault> {
    if value == Value::NIL {
        Ok(None)
    } else {
        require_string(cx, value).map(Some)
    }
}

fn seq_items(cx: &mut Leaf<'_>, value: Value) -> Result<Vec<Value>, Fault> {
    if cx.is_vector(value) {
        cx.vector_values(value)
    } else {
        elements(cx, value)
    }
}

fn read_vec3(cx: &mut Leaf<'_>, value: Value) -> Result<[f64; 3], Fault> {
    let items = seq_items(cx, value)?;
    if items.len() != 3 {
        return Err(Fault::Wrong("listp", value));
    }
    Ok([
        number(cx, items[0])?,
        number(cx, items[1])?,
        number(cx, items[2])?,
    ])
}

type CameraArgs = (String, [f64; 3], [f64; 3]);

fn parse_camera_args(
    cx: &mut Leaf<'_>,
    target: Value,
    view: Value,
    camera: Value,
) -> Result<Option<CameraArgs>, Fault> {
    if camera == Value::NIL {
        return Ok(None);
    }
    let target_id = require_string(cx, target)?;
    let v = read_vec3(cx, view)
        .map_err(|_| user_error(cx, "Camera requires finite yaw, pitch and zoom 0.1..64"))?;
    ModelView::new(v[0], v[1], v[2])
        .validated()
        .map_err(|_| user_error(cx, "Camera requires finite yaw, pitch and zoom 0.1..64"))?;
    let bounds = read_vec3(cx, camera)
        .map_err(|_| user_error(cx, "Invalid camera variation bounds"))?;
    if !bounds.iter().all(|b| b.is_finite() && *b >= 0.0) {
        return Err(user_error(cx, "Invalid camera variation bounds"));
    }
    Ok(Some((target_id, v, bounds)))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(digest.as_slice())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0xf)]));
    }
    out
}

fn check_parent_not_symlink(path: &Path, err_msg: &str) -> Result<(), String> {
    let dir = path.parent().ok_or_else(|| err_msg.to_owned())?;
    let meta = crate::host::symlink_metadata(dir).map_err(|_| err_msg.to_owned())?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(err_msg.to_owned());
    }
    Ok(())
}

fn read_manifest_bytes(path: &Path) -> Result<(Vec<u8>, String), String> {
    let err = || "Model scene must be a local JSON file below 64 KiB".to_owned();
    check_parent_not_symlink(path, "Model scene must be a local JSON file below 64 KiB")?;
    let mut input =
        crate::host::open_input(path, libc::O_NONBLOCK | libc::O_NOFOLLOW).map_err(|_| err())?;
    let stat = input.stat().map_err(|_| err())?;
    if !stat.file_type().is_file() || stat.len() > MAX_MANIFEST_BYTES as u64 {
        return Err(err());
    }
    let mut bytes = Vec::with_capacity(usize::try_from(stat.len()).unwrap_or(0));
    let mut chunk = [0u8; 8192];
    loop {
        let n = input.read(&mut chunk).map_err(|_| err())?;
        if n == 0 {
            break;
        }
        if bytes.len() + n > MAX_MANIFEST_BYTES {
            return Err(err());
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
    let digest = sha256_hex(&bytes);
    Ok((bytes, digest))
}

enum ModelOpError {
    Cancelled,
    Invalid(String),
}

fn run_quittable_model_op<T>(
    cx: &mut Leaf<'_>,
    op: impl Fn(&dyn Fn() -> bool) -> Result<T, ModelOpError>,
) -> Result<T, Fault> {
    cx.quittable(|cx| {
        let stop = cx.native_stop();
        match op(&|| stop.due()) {
            Ok(value) => Ok(value),
            Err(ModelOpError::Invalid(msg)) => Err(user_error(cx, &msg)),
            Err(ModelOpError::Cancelled) => {
                cx.native_poll()?;
                op(&|| false).map_err(|err| match err {
                    ModelOpError::Cancelled => user_error(cx, "Model validation cancelled"),
                    ModelOpError::Invalid(msg) => user_error(cx, &msg),
                })
            }
        }
    })
}

fn map_obj_error(err: ObjError, limits: ObjLimits) -> ModelOpError {
    match err {
        ObjError::Cancelled => ModelOpError::Cancelled,
        ObjError::TooLarge => ModelOpError::Invalid("OBJ exceeds 100 MB".to_owned()),
        ObjError::TooManyTriangles { .. } if limits.max_triangles < MAX_MODEL_TRIANGLES => {
            ModelOpError::Invalid("Scene exceeds two million triangles".to_owned())
        }
        ObjError::NoTriangles | ObjError::TooManyTriangles { .. } => {
            ModelOpError::Invalid("OBJ requires 1..2000000 triangles".to_owned())
        }
        ObjError::TooManyVertices { .. } if limits.max_vertices < MAX_MODEL_VERTICES => {
            ModelOpError::Invalid("Scene exceeds two million vertices".to_owned())
        }
        other => ModelOpError::Invalid(other.to_string()),
    }
}

fn read_and_parse_obj(
    path: &Path,
    limits: ObjLimits,
    cancelled: &dyn Fn() -> bool,
) -> Result<(ObjMesh, String), ModelOpError> {
    let unavailable = || ModelOpError::Invalid(format!("Asset file unavailable: {}", path.display()));
    let mut input = crate::host::open_input(path, libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .map_err(|_| unavailable())?;
    let stat = input.stat().map_err(|_| unavailable())?;
    if !stat.file_type().is_file() {
        return Err(unavailable());
    }
    if stat.len() > MAX_OBJ_FILE_BYTES {
        return Err(ModelOpError::Invalid("OBJ exceeds 100 MB".to_owned()));
    }
    let buf_len = usize::try_from(stat.len().min(READ_CHUNK as u64)).unwrap_or(READ_CHUNK).max(4096);
    let mut chunk = vec![0u8; buf_len];
    let mut hasher = Sha256::new();
    let mut parser = ObjParser::new(limits);
    let mut total = 0u64;
    loop {
        if cancelled() {
            return Err(ModelOpError::Cancelled);
        }
        let n = input.read(&mut chunk).map_err(|e| ModelOpError::Invalid(e.to_string()))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_OBJ_FILE_BYTES {
            return Err(ModelOpError::Invalid("OBJ exceeds 100 MB".to_owned()));
        }
        hasher.update(&chunk[..n]);
        parser.feed(&chunk[..n], cancelled).map_err(|e| map_obj_error(e, limits))?;
    }
    let mesh = parser.finish(cancelled).map_err(|e| map_obj_error(e, limits))?;
    let mut work = 0usize;
    validate_mesh_triangles(&mesh, 0, &mut work, cancelled).map_err(|e| match e {
        SceneError::Cancelled => ModelOpError::Cancelled,
        SceneError::DegenerateTriangle { .. } => {
            ModelOpError::Invalid("Degenerate surface triangle".to_owned())
        }
        other => ModelOpError::Invalid(other.to_string()),
    })?;
    Ok((mesh, hex_encode(hasher.finalize().as_slice())))
}

fn validate_scene_file(
    path: &Path,
    license: Option<&str>,
    source: Option<&str>,
    camera: Option<CameraRequest<'_>>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(ValidatedScene, String), ModelOpError> {
    let (manifest_bytes, manifest_hash) =
        read_manifest_bytes(path).map_err(ModelOpError::Invalid)?;
    let parsed = parse_manifest(&manifest_bytes, license, source).map_err(ModelOpError::Invalid)?;
    let dir = path
        .parent()
        .ok_or_else(|| {
            ModelOpError::Invalid("Model scene must be a local JSON file below 64 KiB".to_owned())
        })?;
    let mut loaded: HashMap<String, (ObjMesh, String)> = HashMap::new();
    let mut budget = SceneBudget::default();
    for obj in &parsed.objects {
        if let Some((mesh, _)) = loaded.get(&obj.path) {
            budget
                .record(mesh.vertices.len(), mesh.triangles.len())
                .map_err(ModelOpError::Invalid)?;
        } else {
            let entry = read_and_parse_obj(&dir.join(&obj.path), budget.remaining(), cancelled)?;
            budget
                .record(entry.0.vertices.len(), entry.0.triangles.len())
                .map_err(ModelOpError::Invalid)?;
            loaded.insert(obj.path.clone(), entry);
        }
    }
    let mut hashes = BTreeMap::new();
    hashes.insert("scene.json".to_owned(), manifest_hash);
    let mut mesh_refs = Vec::with_capacity(parsed.objects.len());
    for obj in &parsed.objects {
        let (mesh, hash) = loaded
            .get(&obj.path)
            .ok_or_else(|| ModelOpError::Invalid(format!("Asset file unavailable: {}", obj.path)))?;
        hashes.insert(obj.path.clone(), hash.clone());
        mesh_refs.push(mesh);
    }
    let validated = validate_scene_geometry_cancellable(parsed, &mesh_refs, camera, cancelled)
        .map_err(|e| match e {
            SceneValidationError::Cancelled => ModelOpError::Cancelled,
            SceneValidationError::Invalid(msg) => ModelOpError::Invalid(msg),
        })?;
    let revision = sha256_hex(format_revision_lisp(&hashes).as_bytes());
    Ok((validated, revision))
}

#[expect(clippy::cast_precision_loss, reason = "only for JSON integers outside fixnum range")]
fn json_to_lisp(cx: &mut Leaf<'_>, value: &OrderedJson) -> Value {
    match value {
        OrderedJson::Null => cx.intern(":null"),
        OrderedJson::Bool(true) => Value::TRUE,
        OrderedJson::Bool(false) => cx.intern(":false"),
        OrderedJson::Int(i) => Value::fixnum(*i).unwrap_or_else(|| cx.float(*i as f64)),
        OrderedJson::Uint(u) => i64::try_from(*u)
            .ok()
            .and_then(Value::fixnum)
            .unwrap_or_else(|| cx.float(*u as f64)),
        OrderedJson::Float(f) => cx.float(*f),
        OrderedJson::String(s) => cx.string(s),
        OrderedJson::Array(arr) => {
            let items: Vec<Value> = arr.iter().map(|v| json_to_lisp(cx, v)).collect();
            list(cx, &items)
        }
        OrderedJson::Object(entries) => {
            let mut acc = Value::NIL;
            for (k, v) in entries.iter().rev() {
                let key = cx.intern(k);
                let val = json_to_lisp(cx, v);
                let pair = cx.cons(key, val);
                acc = cx.cons(pair, acc);
            }
            acc
        }
    }
}

fn vec3_to_lisp(cx: &mut Leaf<'_>, v: [f64; 3]) -> Value {
    let vals = [cx.float(v[0]), cx.float(v[1]), cx.float(v[2])];
    list(cx, &vals)
}

fn validated_to_lisp(cx: &mut Leaf<'_>, validated: &ValidatedScene, revision: &str) -> Value {
    let manifest = json_to_lisp(cx, &OrderedJson::Object(validated.manifest.clone()));
    let rev = cx.string(revision);
    let name_vals: Vec<Value> = validated.names.iter().map(|n| cx.string(n)).collect();
    let names = list(cx, &name_vals);
    let centre = vec3_to_lisp(cx, validated.centre);
    let radius = cx.float(validated.radius);
    let count_vals: Vec<Value> = validated
        .counts
        .iter()
        .map(|(id, n)| {
            let key = cx.string(id);
            let num = Value::fixnum(i64::try_from(*n).unwrap_or(i64::MAX)).unwrap_or(Value::NIL);
            cx.cons(key, num)
        })
        .collect();
    let counts = list(cx, &count_vals);
    let point_vals: Vec<Value> = validated
        .points
        .iter()
        .map(|(id, coord)| {
            let key = cx.string(id);
            let xyz = vec3_to_lisp(cx, *coord);
            cx.cons(key, xyz)
        })
        .collect();
    let points = list(cx, &point_vals);
    let view_vals: Vec<Value> = validated
        .views
        .iter()
        .map(|&v| vec3_to_lisp(cx, v))
        .collect();
    let views = list(cx, &view_vals);
    let plist = [
        cx.intern(":manifest"), manifest,
        cx.intern(":revision"), rev,
        cx.intern(":names"), names,
        cx.intern(":centre"), centre,
        cx.intern(":radius"), radius,
        cx.intern(":counts"), counts,
        cx.intern(":points"), points,
        cx.intern(":views"), views,
    ];
    list(cx, &plist)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    fn eval(source: &str) -> String {
        let mut vm = crate::Vm::new();
        let value = vm.eval_source_raw(source).unwrap();
        vm.display(value).unwrap()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "romacs-model-prim-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validate_scene_returns_manifest_revision_frame_points_and_views() {
        let dir = temp_dir("valid");
        std::fs::write(
            dir.join("surface.obj"),
            "v 0 0 0\nv 10 0 0\nv 10 10 0\nv 0 10 0\nf -4 -3 -2 -1\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("scene.json"),
            r#"{"version":2,"objects":[{"id":"mesh","label":"Surface","path":"surface.obj"}],"targets":[{"id":"whole","label":"Whole","mesh":"mesh","kind":"object"},{"id":"tip","label":"Tip","mesh":"mesh","kind":"point","face":0,"barycentric":[0.2,0.4,0.4],"tolerance":1},{"id":"patch","label":"Patch","mesh":"mesh","kind":"region","faces":[1]}],"initial_view":[0,0,1],"license":"CC0","source":"VM test"}"#,
        )
        .unwrap();
        let scene_path = dir.join("scene.json");
        let obj_path = dir.join("surface.obj");
        let code = format!(
            r#"(let* ((v (romacs-model-validate-scene {scene:?} nil nil "tip" '(0 0 1) '(25 15 0.1)))
                      (pt (cdr (assoc "tip" (plist-get v :points))))
                      (tri (romacs-model-obj-triangle {obj:?} 1))
                      (cnt (romacs-model-obj-triangle {obj:?}))
                      (bary (romacs-model-barycentric '(8 4 0) '((0 0 0) (10 0 0) (10 10 0)))))
                 (list (= (length (plist-get v :revision)) 64)
                       (equal (plist-get v :counts) '(("mesh" . 2)))
                       (< (abs (- (nth 0 pt) 8.0)) 1e-9)
                       (< (abs (- (nth 1 pt) 4.0)) 1e-9)
                       (> (length (plist-get v :views)) 0)
                       (equal tri '((0.0 0.0 0.0) (10.0 10.0 0.0) (0.0 10.0 0.0)))
                       (= cnt 2)
                       (< (abs (- (nth 0 bary) 0.2)) 1e-9)))"#,
            scene = scene_path.to_str().unwrap(),
            obj = obj_path.to_str().unwrap(),
        );
        assert_eq!(eval(&code), "(t t t t t t t t)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_scene_and_barycentric_signal_user_error_on_bad_inputs() {
        let dir = temp_dir("invalid");
        std::fs::write(dir.join("bad.obj"), "v 0 0 0\nv 1 0 0\nv 2 0 0\nf 1 2 3\n").unwrap();
        std::fs::write(
            dir.join("scene.json"),
            r#"{"objects":[{"id":"bad","label":"Bad","path":"bad.obj"}],"initial_view":[0,0,1],"license":"CC0","source":"Test"}"#,
        )
        .unwrap();
        let scene_path = dir.join("scene.json");
        let code = format!(
            r"(list (condition-case e (romacs-model-validate-scene {scene:?}) (user-error (car e)))
                     (condition-case e (romacs-model-barycentric '(0 0 0) '((0 0 0) (1 0 0) (2 0 0))) (user-error (car e))))",
            scene = scene_path.to_str().unwrap(),
        );
        assert_eq!(eval(&code), "(user-error user-error)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_scene_and_obj_triangle_abort_cleanly_on_quit() {
        let dir = temp_dir("quit");
        std::fs::write(
            dir.join("surface.obj"),
            "v 0 0 0\nv 10 0 0\nv 10 10 0\nf 1 2 3\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("scene.json"),
            r#"{"objects":[{"id":"mesh","label":"Surface","path":"surface.obj"}],"initial_view":[0,0,1],"license":"CC0","source":"Quit test"}"#,
        )
        .unwrap();
        let scene_path = dir.join("scene.json");
        let obj_path = dir.join("surface.obj");

        // Direct unit check: cancelled predicate aborts OBJ parsing cleanly mid-parse.
        let limits = super::ObjLimits {
            max_vertices: super::MAX_MODEL_VERTICES,
            max_triangles: super::MAX_MODEL_TRIANGLES,
        };
        assert!(matches!(
            super::read_and_parse_obj(&obj_path, limits, &|| true),
            Err(super::ModelOpError::Cancelled)
        ));

        // End-to-end VM check: both primitives poll NativeStop and signal `quit' on C-g.
        let mut vm = crate::Vm::new();
        let signal = std::sync::Arc::new(crate::QuitSignal::new());
        vm.share_quit_signal(signal.clone());
        vm.enter_busy();

        // Confirm `romacs-model-validate-scene' and `romacs-model-obj-triangle' actually poll NativeStop.
        let scene_code = format!(
            r"(romacs-model-validate-scene {scene:?})",
            scene = scene_path.to_str().unwrap(),
        );
        let ((), scene_polls) = crate::quit::query_polls::count(None, || {
            vm.eval_source_raw(&scene_code).unwrap();
        });
        assert!(scene_polls > 0, "validate-scene must poll NativeStop");

        let obj_plain = format!(
            r"(romacs-model-obj-triangle {obj:?})",
            obj = obj_path.to_str().unwrap(),
        );
        let ((), obj_polls) = crate::quit::query_polls::count(None, || {
            vm.eval_source_raw(&obj_plain).unwrap();
        });
        assert!(obj_polls > 0, "obj-triangle must poll NativeStop");

        // Trigger a real quit inside `condition-case' (inhibit-quit guards handler setup).
        vm.eval_source_raw("(setq inhibit-quit t)").unwrap();
        assert!(signal.interrupt());
        let code = format!(
            r"(condition-case e (let ((inhibit-quit nil)) (romacs-model-validate-scene {scene:?})) (quit (car e)))",
            scene = scene_path.to_str().unwrap(),
        );
        let value = vm.eval_source_raw(&code).unwrap();
        assert_eq!(vm.display(value).unwrap(), "quit");

        vm.eval_source_raw("(setq inhibit-quit t)").unwrap();
        assert!(signal.interrupt());
        let obj_code = format!(
            r"(condition-case e (let ((inhibit-quit nil)) (romacs-model-obj-triangle {obj:?})) (quit (car e)))",
            obj = obj_path.to_str().unwrap(),
        );
        let obj_val = vm.eval_source_raw(&obj_code).unwrap();
        assert_eq!(vm.display(obj_val).unwrap(), "quit");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

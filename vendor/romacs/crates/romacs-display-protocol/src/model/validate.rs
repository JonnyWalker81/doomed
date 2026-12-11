//! Pure Gnosis 3D scene manifest and target validation.
//!
//! Operates purely on already-read bytes and parsed [`ObjMesh`] values so this
//! crate performs no file I/O and stays free of the evaluator and renderer.
//! JSON object key order is preserved via [`OrderedJson`], matching Emacs's
//! `json-parse-string`.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

use super::ModelView;
use super::camera::{camera_target_points, camera_views_cancellable, normalize_point};
use super::obj::{ObjLimits, ObjMesh};
use super::scene::{
    MAX_MODEL_MESHES, MAX_MODEL_TRIANGLES, MAX_MODEL_VERTICES, SceneError, compute_scene_frame,
    mesh_point_on,
};

/// Maximum `scene.json` size accepted by Gnosis (64 KiB).
pub const MAX_MANIFEST_BYTES: usize = 65_536;
/// Maximum number of targets in a single scene.
pub const MAX_SCENE_TARGETS: usize = 4_096;
/// Maximum `target_serial` accepted by Gnosis.
pub const MAX_TARGET_SERIAL: u64 = 1_000_000_000;
/// Maximum point target tolerance accepted by Gnosis.
const MAX_TOLERANCE: f64 = 1_000_000.0;
/// Maximum deviation of barycentric weight sum from 1.
const BARYCENTRIC_EPS: f64 = 1e-6;

/// Order-preserving JSON value matching `json-parse-string`'s alist key order.
#[derive(Debug, Clone, PartialEq)]
pub enum OrderedJson {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    String(String),
    Array(Vec<OrderedJson>),
    Object(Vec<(String, OrderedJson)>),
}

impl OrderedJson {
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Self::Uint(u) => Some(u),
            Self::Int(i) => u64::try_from(i).ok(),
            _ => None,
        }
    }

    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "JSON numbers convert to f64 as Lisp float does")]
    pub fn as_finite_f64(&self) -> Option<f64> {
        let n = match *self {
            Self::Int(i) => i as f64,
            Self::Uint(u) => u as f64,
            Self::Float(f) => f,
            _ => return None,
        };
        n.is_finite().then_some(n)
    }

    #[must_use]
    pub fn as_array(&self) -> Option<&[OrderedJson]> {
        match self {
            Self::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_object(&self) -> Option<&[(String, OrderedJson)]> {
        match self {
            Self::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

struct OrderedJsonVisitor;

impl<'de> Visitor<'de> for OrderedJsonVisitor {
    type Value = OrderedJson;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
        Ok(OrderedJson::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(OrderedJson::Int(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(OrderedJson::Uint(v))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
        Ok(OrderedJson::Float(v))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        Ok(OrderedJson::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        Ok(OrderedJson::String(v))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(OrderedJson::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(OrderedJson::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut out = Vec::new();
        while let Some(elem) = seq.next_element()? {
            out.push(elem);
        }
        Ok(OrderedJson::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entries = Vec::new();
        while let Some((k, v)) = map.next_entry::<String, OrderedJson>()? {
            if let Some((_, slot)) = entries.iter_mut().find(|(ek, _)| *ek == k) {
                *slot = v;
            } else {
                entries.push((k, v));
            }
        }
        Ok(OrderedJson::Object(entries))
    }
}

impl<'de> Deserialize<'de> for OrderedJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(OrderedJsonVisitor)
    }
}

fn obj_get<'a>(entries: &'a [(String, OrderedJson)], key: &str) -> Option<&'a OrderedJson> {
    entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn obj_set(entries: &mut Vec<(String, OrderedJson)>, key: &str, value: OrderedJson) {
    if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k == key) {
        *slot = value;
    } else {
        entries.push((key.to_owned(), value));
    }
}

/// One object entry in a scene manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneObject {
    pub id: String,
    pub label: String,
    pub path: String,
}

/// Validated target geometry kind.
#[derive(Debug, Clone, PartialEq)]
pub enum SceneTargetKind {
    Object,
    Point {
        face: u32,
        barycentric: [f64; 3],
        tolerance: f64,
    },
    Region {
        faces: Vec<u32>,
    },
}

/// One validated scene target.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneTarget {
    pub id: String,
    pub label: String,
    pub mesh: String,
    pub kind: SceneTargetKind,
}

/// Parsed manifest prior to OBJ geometry loading.
#[derive(Debug, Clone)]
pub struct ParsedManifest {
    pub entries: Vec<(String, OrderedJson)>,
    pub objects: Vec<SceneObject>,
    pub version: Option<u64>,
    pub initial_view: [f64; 3],
}

/// Optional camera visibility query bundled with scene validation.
#[derive(Debug, Clone, Copy)]
pub struct CameraRequest<'a> {
    pub target_id: &'a str,
    pub view: [f64; 3],
    pub bounds: [f64; 3],
}

/// Complete validated scene summary returned to Lisp.
#[derive(Debug, Clone)]
pub struct ValidatedScene {
    pub manifest: Vec<(String, OrderedJson)>,
    pub names: Vec<String>,
    pub centre: [f64; 3],
    pub radius: f64,
    pub counts: Vec<(String, usize)>,
    pub points: Vec<(String, [f64; 3])>,
    pub views: Vec<[f64; 3]>,
}

/// Check a target or object identifier (`[[:alnum:]_-]+`).
#[must_use]
pub fn is_valid_id(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

/// Check a simple relative asset basename (`[[:alnum:]_-][[:alnum:]_.-]*`).
#[must_use]
pub fn is_valid_asset_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let first_ok = first.is_alphanumeric() || first == '_' || first == '-';
    first_ok && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.')
}

fn has_obj_extension(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        == Some("obj")
}

fn parse_view_array(value: Option<&OrderedJson>) -> Result<[f64; 3], String> {
    let err = || "Camera requires finite yaw, pitch and zoom 0.1..64".to_owned();
    let arr = value.and_then(OrderedJson::as_array).ok_or_else(err)?;
    if arr.len() != 3 {
        return Err(err());
    }
    let yaw = arr[0].as_finite_f64().ok_or_else(err)?;
    let pitch = arr[1].as_finite_f64().ok_or_else(err)?;
    let zoom = arr[2].as_finite_f64().ok_or_else(err)?;
    ModelView::new(yaw, pitch, zoom).validated().map_err(|_| err())?;
    Ok([yaw, pitch, zoom])
}

fn parse_objects(value: Option<&OrderedJson>) -> Result<Vec<SceneObject>, String> {
    let err = || "Scene requires 1..255 unique stable targets and OBJ files".to_owned();
    let arr = value.and_then(OrderedJson::as_array).ok_or_else(err)?;
    if arr.is_empty() || arr.len() > MAX_MODEL_MESHES {
        return Err(err());
    }
    let mut seen = HashSet::with_capacity(arr.len());
    let mut objects = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or_else(err)?;
        let id = obj_get(obj, "id").and_then(OrderedJson::as_str).ok_or_else(err)?;
        let label = obj_get(obj, "label").and_then(OrderedJson::as_str).ok_or_else(err)?;
        let path = obj_get(obj, "path").and_then(OrderedJson::as_str).ok_or_else(err)?;
        if !is_valid_id(id)
            || label.is_empty()
            || !is_valid_asset_name(path)
            || !has_obj_extension(path)
            || !seen.insert(id.to_owned())
        {
            return Err(err());
        }
        objects.push(SceneObject {
            id: id.to_owned(),
            label: label.to_owned(),
            path: path.to_owned(),
        });
    }
    Ok(objects)
}

fn check_version_header(entries: &[(String, OrderedJson)]) -> Result<Option<u64>, String> {
    let version = match obj_get(entries, "version") {
        None => None,
        Some(v) if v.as_u64() == Some(2) => Some(2),
        Some(_) => return Err("Unknown model scene version".to_owned()),
    };
    if let Some(serial) = obj_get(entries, "target_serial")
        && serial.as_u64().is_none_or(|n| n > MAX_TARGET_SERIAL)
    {
        return Err("Invalid target serial".to_owned());
    }
    if version.is_none() && obj_get(entries, "targets").is_some() {
        return Err("Targets require scene version 2".to_owned());
    }
    Ok(version)
}

/// Parse and validate `scene.json` bytes before reading any OBJ files.
///
/// # Errors
/// Returns a user-facing validation error string when size, JSON syntax,
/// metadata, objects, camera, or version checks fail.
pub fn parse_manifest(
    bytes: &[u8],
    license_override: Option<&str>,
    source_override: Option<&str>,
) -> Result<ParsedManifest, String> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err("Model scene must be a local JSON file below 64 KiB".to_owned());
    }
    let value: OrderedJson =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid model scene JSON: {e}"))?;
    let OrderedJson::Object(mut entries) = value else {
        return Err("Scene requires 1..255 unique stable targets and OBJ files".to_owned());
    };
    if let Some(license) = license_override {
        obj_set(&mut entries, "license", OrderedJson::String(license.to_owned()));
    }
    if let Some(source) = source_override {
        obj_set(&mut entries, "source", OrderedJson::String(source.to_owned()));
    }
    let objects = parse_objects(obj_get(&entries, "objects"))?;
    for field in ["license", "source"] {
        let ok = obj_get(&entries, field)
            .and_then(OrderedJson::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !ok {
            return Err(format!("Scene requires {field} metadata"));
        }
    }
    let initial_view = parse_view_array(obj_get(&entries, "initial_view"))?;
    let version = check_version_header(&entries)?;
    Ok(ParsedManifest {
        entries,
        objects,
        version,
        initial_view,
    })
}

fn has_field(obj: &[(String, OrderedJson)], key: &str) -> bool {
    obj_get(obj, key)
        .is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
}

fn parse_point_target(
    obj: &[(String, OrderedJson)],
    face_count: usize,
) -> Result<SceneTargetKind, String> {
    let err = || "Invalid surface point or tolerance".to_owned();
    if has_field(obj, "faces") {
        return Err(err());
    }
    let face = obj_get(obj, "face")
        .and_then(OrderedJson::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&f| (f as usize) < face_count)
        .ok_or_else(err)?;
    let bary_arr = obj_get(obj, "barycentric")
        .and_then(OrderedJson::as_array)
        .ok_or_else(err)?;
    if bary_arr.len() != 3 {
        return Err(err());
    }
    let mut bary = [0.0; 3];
    for (slot, val) in bary.iter_mut().zip(bary_arr) {
        let n = val
            .as_finite_f64()
            .filter(|n| (0.0..=1.0).contains(n))
            .ok_or_else(err)?;
        *slot = n;
    }
    if ((bary[0] + bary[1] + bary[2]) - 1.0).abs() >= BARYCENTRIC_EPS {
        return Err(err());
    }
    let tolerance = obj_get(obj, "tolerance")
        .and_then(OrderedJson::as_finite_f64)
        .filter(|&r| r > 0.0 && r <= MAX_TOLERANCE)
        .ok_or_else(err)?;
    Ok(SceneTargetKind::Point {
        face,
        barycentric: bary,
        tolerance,
    })
}

fn parse_region_target(
    obj: &[(String, OrderedJson)],
    face_count: usize,
) -> Result<SceneTargetKind, String> {
    let err = || "Invalid surface region".to_owned();
    if has_field(obj, "face") || has_field(obj, "barycentric") || has_field(obj, "tolerance") {
        return Err(err());
    }
    let arr = obj_get(obj, "faces")
        .and_then(OrderedJson::as_array)
        .ok_or_else(err)?;
    if arr.is_empty() {
        return Err(err());
    }
    let mut seen = HashSet::with_capacity(arr.len());
    let mut faces = Vec::with_capacity(arr.len());
    for item in arr {
        let face = item
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&f| (f as usize) < face_count && seen.insert(f))
            .ok_or_else(err)?;
        faces.push(face);
    }
    Ok(SceneTargetKind::Region { faces })
}

fn parse_v2_target(
    item: &OrderedJson,
    mesh_counts: &BTreeMap<&str, usize>,
) -> Result<SceneTarget, String> {
    let obj = item
        .as_object()
        .ok_or_else(|| "Invalid model target identity".to_owned())?;
    let id = obj_get(obj, "id")
        .and_then(OrderedJson::as_str)
        .filter(|s| is_valid_id(s))
        .ok_or_else(|| "Invalid model target identity".to_owned())?;
    let label = obj_get(obj, "label")
        .and_then(OrderedJson::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "Invalid model target identity".to_owned())?;
    let mesh = obj_get(obj, "mesh")
        .and_then(OrderedJson::as_str)
        .ok_or_else(|| "Invalid model target identity".to_owned())?;
    let &face_count = mesh_counts
        .get(mesh)
        .ok_or_else(|| "Invalid model target identity".to_owned())?;
    let kind_str = obj_get(obj, "kind")
        .and_then(OrderedJson::as_str)
        .ok_or_else(|| "Unknown model target kind".to_owned())?;
    let kind = match kind_str {
        "object" => {
            if has_field(obj, "face")
                || has_field(obj, "barycentric")
                || has_field(obj, "tolerance")
                || has_field(obj, "faces")
            {
                return Err("Object target has geometry".to_owned());
            }
            SceneTargetKind::Object
        }
        "point" => parse_point_target(obj, face_count)?,
        "region" => parse_region_target(obj, face_count)?,
        _ => return Err("Unknown model target kind".to_owned()),
    };
    Ok(SceneTarget {
        id: id.to_owned(),
        label: label.to_owned(),
        mesh: mesh.to_owned(),
        kind,
    })
}

fn object_target(object: &SceneObject) -> SceneTarget {
    SceneTarget {
        id: object.id.clone(),
        label: object.label.clone(),
        mesh: object.id.clone(),
        kind: SceneTargetKind::Object,
    }
}

/// The object targets a version 2 scene's `authored` targets leave out,
/// as `gnosis-model--targets` projects them: one per mesh with no authored
/// whole-object target, named and labelled like its object, unless an
/// authored target already holds that id. They make every structure
/// nameable; they never count against the authored target limit.
fn fallback_targets(objects: &[SceneObject], authored: &[SceneTarget]) -> Vec<SceneTarget> {
    let whole = |o: &SceneObject| {
        authored
            .iter()
            .any(|t| t.id == o.id || (t.mesh == o.id && t.kind == SceneTargetKind::Object))
    };
    objects
        .iter()
        .filter(|o| !whole(o))
        .map(object_target)
        .collect()
}

fn parse_targets(
    manifest: &ParsedManifest,
    mesh_counts: &BTreeMap<&str, usize>,
) -> Result<Vec<SceneTarget>, String> {
    if manifest.version != Some(2) {
        return Ok(manifest.objects.iter().map(object_target).collect());
    }
    let arr = obj_get(&manifest.entries, "targets")
        .and_then(OrderedJson::as_array)
        .ok_or_else(|| "Scene requires unique targets".to_owned())?;
    if arr.is_empty() || arr.len() > MAX_SCENE_TARGETS {
        return Err("Scene requires unique targets".to_owned());
    }
    let mut seen = HashSet::with_capacity(arr.len());
    let mut targets = Vec::with_capacity(arr.len());
    for item in arr {
        let target = parse_v2_target(item, mesh_counts)?;
        if !seen.insert(target.id.clone()) {
            return Err("Scene requires unique targets".to_owned());
        }
        targets.push(target);
    }
    let fallback = fallback_targets(&manifest.objects, &targets);
    targets.extend(fallback);
    Ok(targets)
}

fn compute_target_views(
    meshes: &[&ObjMesh],
    objects: &[SceneObject],
    targets: &[SceneTarget],
    centre: [f64; 3],
    radius: f64,
    request: CameraRequest<'_>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<Vec<[f64; 3]>, SceneValidationError> {
    let target = targets
        .iter()
        .find(|t| t.id == request.target_id)
        .ok_or_else(|| SceneValidationError::Invalid("Model target is absent from its pinned scene".to_owned()))?;
    let mesh_idx = objects
        .iter()
        .position(|o| o.id == target.mesh)
        .ok_or_else(|| SceneValidationError::Invalid("Invalid model target identity".to_owned()))?;
    let mesh = meshes[mesh_idx];
    let (faces, points) = match &target.kind {
        SceneTargetKind::Object => (None, camera_target_points(mesh, centre, radius, None)),
        SceneTargetKind::Point {
            face, barycentric, ..
        } => {
            let world = mesh_point_on(mesh, *face, *barycentric)
                .ok_or_else(|| SceneValidationError::Invalid("Invalid surface point or tolerance".to_owned()))?;
            (
                Some(vec![*face]),
                vec![normalize_point(world, centre, radius)],
            )
        }
        SceneTargetKind::Region { faces } => (
            Some(faces.clone()),
            camera_target_points(mesh, centre, radius, Some(faces)),
        ),
    };
    camera_views_cancellable(
        meshes,
        mesh_idx,
        faces.as_deref(),
        centre,
        radius,
        request.view,
        request.bounds,
        &points,
        cancelled,
    )
    .map_err(|_| SceneValidationError::Cancelled)
}

fn collect_point_coords(
    objects: &[SceneObject],
    meshes: &[&ObjMesh],
    targets: &[SceneTarget],
) -> Vec<(String, [f64; 3])> {
    let mut points = Vec::new();
    for target in targets {
        if let SceneTargetKind::Point {
            face, barycentric, ..
        } = target.kind
            && let Some(idx) = objects.iter().position(|o| o.id == target.mesh)
            && let Some(coord) = mesh_point_on(meshes[idx], face, barycentric)
        {
            points.push((target.id.clone(), coord));
        }
    }
    points
}

/// Cumulative vertex and triangle budget across a scene's objects, matching
/// the renderer's `ModelScene` limits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SceneBudget {
    vertices: usize,
    triangles: usize,
}

impl SceneBudget {
    /// Remaining per-mesh parser limits from this budget.
    #[must_use]
    pub fn remaining(&self) -> ObjLimits {
        ObjLimits {
            max_vertices: MAX_MODEL_VERTICES.saturating_sub(self.vertices),
            max_triangles: MAX_MODEL_TRIANGLES.saturating_sub(self.triangles),
        }
    }

    /// Charge `vertices` and `triangles` for one object instance.
    ///
    /// # Errors
    /// Returns a user-facing error if either cumulative scene cap is exceeded.
    pub fn record(&mut self, vertices: usize, triangles: usize) -> Result<(), String> {
        let next_triangles = self.triangles.saturating_add(triangles);
        if next_triangles > MAX_MODEL_TRIANGLES {
            return Err("Scene exceeds two million triangles".to_owned());
        }
        let next_vertices = self.vertices.saturating_add(vertices);
        if next_vertices > MAX_MODEL_VERTICES {
            return Err("Scene exceeds two million vertices".to_owned());
        }
        self.vertices = next_vertices;
        self.triangles = next_triangles;
        Ok(())
    }
}

/// Failure from [`validate_scene_geometry_cancellable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneValidationError {
    Cancelled,
    Invalid(String),
}

fn build_validated_scene(
    manifest: ParsedManifest,
    meshes: &[&ObjMesh],
    targets: &[SceneTarget],
    centre: [f64; 3],
    radius: f64,
    views: Vec<[f64; 3]>,
) -> ValidatedScene {
    let points = collect_point_coords(&manifest.objects, meshes, targets);
    let mut names = Vec::with_capacity(manifest.objects.len() + 1);
    names.push("scene.json".to_owned());
    names.extend(manifest.objects.iter().map(|o| o.path.clone()));
    let counts = manifest
        .objects
        .iter()
        .zip(meshes)
        .map(|(o, m)| (o.id.clone(), m.triangles.len()))
        .collect();
    ValidatedScene { manifest: manifest.entries, names, centre, radius, counts, points, views }
}

/// Validate parsed `manifest` against per-object `meshes` (same order as
/// `manifest.objects`), polling `cancelled`, computing framing, point
/// coordinates and optional camera visibility views.
///
/// # Errors
/// Returns [`SceneValidationError::Cancelled`] on cancellation or
/// [`SceneValidationError::Invalid`] on vertex/triangle budget, target,
/// framing, or camera target errors.
pub fn validate_scene_geometry_cancellable(
    manifest: ParsedManifest,
    meshes: &[&ObjMesh],
    camera: Option<CameraRequest<'_>>,
    cancelled: &dyn Fn() -> bool,
) -> Result<ValidatedScene, SceneValidationError> {
    let mut budget = SceneBudget::default();
    for mesh in meshes {
        budget
            .record(mesh.vertices.len(), mesh.triangles.len())
            .map_err(SceneValidationError::Invalid)?;
    }
    let mesh_counts: BTreeMap<&str, usize> = manifest
        .objects
        .iter()
        .zip(meshes)
        .map(|(o, m)| (o.id.as_str(), m.triangles.len()))
        .collect();
    let targets = parse_targets(&manifest, &mesh_counts).map_err(SceneValidationError::Invalid)?;
    let mut work = 0usize;
    let (centre, radius) = compute_scene_frame(meshes.iter().copied(), &mut work, cancelled)
        .map_err(|e| match e {
            SceneError::Cancelled => SceneValidationError::Cancelled,
            other => SceneValidationError::Invalid(other.to_string()),
        })?;
    if cancelled() {
        return Err(SceneValidationError::Cancelled);
    }
    let views = match camera {
        None => Vec::new(),
        Some(req) => {
            let mut is_cancelled = || cancelled();
            compute_target_views(
                meshes,
                &manifest.objects,
                &targets,
                centre,
                radius,
                req,
                &mut is_cancelled,
            )?
        }
    };
    Ok(build_validated_scene(manifest, meshes, &targets, centre, radius, views))
}

/// Validate parsed `manifest` against per-object `meshes` (same order as
/// `manifest.objects`), compute framing, point coordinates and optional camera
/// visibility views.
///
/// # Errors
/// Returns a user-facing validation error string on vertex/triangle limit,
/// target, framing, or camera target errors.
pub fn validate_scene_geometry(
    manifest: ParsedManifest,
    meshes: &[&ObjMesh],
    camera: Option<CameraRequest<'_>>,
) -> Result<ValidatedScene, String> {
    validate_scene_geometry_cancellable(manifest, meshes, camera, &|| false).map_err(|e| match e {
        SceneValidationError::Cancelled => SceneError::Cancelled.to_string(),
        SceneValidationError::Invalid(msg) => msg,
    })
}

/// Format sorted unique `(name, sha256)` pairs as the exact Lisp serialization
/// that `gnosis-assets-revision` hashes.
#[must_use]
pub fn format_revision_lisp(hashes: &BTreeMap<String, String>) -> String {
    let mut out = String::from("(");
    for (i, (name, digest)) in hashes.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str("(\"");
        out.push_str(name);
        out.push_str("\" \"");
        out.push_str(digest);
        out.push_str("\")");
    }
    out.push(')');
    out
}

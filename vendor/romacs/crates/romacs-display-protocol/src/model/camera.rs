//! Pure 9-view camera visibility geometry for Gnosis model review.
//!
//! A view is `[yaw, pitch, zoom]` in degrees (zoom in `MODEL_ZOOM_RANGE`). A normalized
//! point `P = (world - centre) / radius` rotates by `Ry(yaw) * Rx(pitch)` into
//! `Q` and projects to clip coordinates `(Q.x, Q.y) * zoom * 0.8` with larger
//! `Q.z` nearer to the viewer.

use std::f64::consts::FRAC_PI_2;

use super::{MODEL_ZOOM_RANGE, ModelView};
use super::obj::ObjMesh;

/// Fraction of authored visibility a varied camera must retain.
pub const CAMERA_KEEP: f64 = 0.7;

/// Most target triangles sampled for visibility test points.
pub const CAMERA_TARGET_FACES: usize = 128;

/// Candidate camera offsets as fractions of the variation bounds, in fixed order.
pub const CAMERA_OFFSETS: [[f64; 3]; 8] = [
    [1.0, 0.0, 0.0],
    [-1.0, 0.0, 0.0],
    [0.6, 1.0, 0.5],
    [-0.6, -1.0, -0.5],
    [1.0, -0.6, -1.0],
    [-1.0, 0.6, 1.0],
    [0.4, -1.0, 1.0],
    [-0.4, 1.0, -1.0],
];

const GRID_DIM_U16: u16 = 16;
const GRID_DIM: usize = GRID_DIM_U16 as usize;
/// Triangles scanned between cancellation polls in occluder/visibility passes.
const CANCEL_POLL_STRIDE: usize = 256;

/// Returned when a cancellable camera scan observes cancellation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraCancelled;

fn check_cancel(
    counter: &mut usize,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(), CameraCancelled> {
    *counter += 1;
    if (*counter).is_multiple_of(CANCEL_POLL_STRIDE) && cancelled() {
        return Err(CameraCancelled);
    }
    Ok(())
}

enum MeshMask {
    SkipAll,
    SkipFaces(Vec<bool>),
    KeepAll,
}

fn mesh_skip_mask(
    mesh_idx: usize,
    target_mesh: usize,
    target_faces: Option<&[u32]>,
    tri_len: usize,
) -> MeshMask {
    if mesh_idx != target_mesh {
        return MeshMask::KeepAll;
    }
    let Some(faces) = target_faces else {
        return MeshMask::SkipAll;
    };
    let mut mask = vec![false; tri_len];
    for &face in faces {
        if let Some(slot) = mask.get_mut(face as usize) {
            *slot = true;
        }
    }
    MeshMask::SkipFaces(mask)
}

fn clean_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn view_rotation(view: [f64; 3]) -> [[f64; 3]; 3] {
    ModelView::new(view[0], view[1], view[2]).rotation()
}

fn view_direction(view: [f64; 3]) -> [f64; 3] {
    view_rotation(view)[2]
}

/// Clip `[x, y, depth]` of normalized `point` seen from `view`.
#[must_use]
pub fn camera_project(view: [f64; 3], point: [f64; 3]) -> [f64; 3] {
    let r = view_rotation(view);
    let scale = 0.8 * view[2];
    let x = scale * (r[0][0] * point[0] + r[0][1] * point[1] + r[0][2] * point[2]);
    let y = scale * (r[1][0] * point[0] + r[1][1] * point[1] + r[1][2] * point[2]);
    let z = r[2][0] * point[0] + r[2][1] * point[1] + r[2][2] * point[2];
    [x, y, z]
}

/// Varied cameras around `view` within `bounds` (`[dyaw, dpitch, dzoom]`).
#[must_use]
pub fn camera_candidates(view: [f64; 3], bounds: [f64; 3]) -> Vec<[f64; 3]> {
    let [yaw, pitch, zoom] = view;
    let [dyaw, dpitch, dzoom] = bounds;
    let mut out = Vec::with_capacity(CAMERA_OFFSETS.len());
    for [ox, oy, oz] in CAMERA_OFFSETS {
        let candidate = [
            clean_zero(yaw + dyaw * ox),
            clean_zero(pitch + dpitch * oy),
            (zoom + zoom * dzoom * oz).clamp(*MODEL_ZOOM_RANGE.start(), *MODEL_ZOOM_RANGE.end()),
        ];
        let same = candidate[0].to_bits() == yaw.to_bits()
            && candidate[1].to_bits() == pitch.to_bits()
            && candidate[2].to_bits() == zoom.to_bits();
        let within = (candidate[0] - yaw).abs() <= dyaw
            && (candidate[1] - pitch).abs() <= dpitch
            && (candidate[2] - zoom).abs() <= dzoom * zoom;
        if !same && within && !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

/// Normalize original-coordinate `point` within `(centre, radius)`.
#[must_use]
pub fn normalize_point(point: [f64; 3], centre: [f64; 3], radius: f64) -> [f64; 3] {
    [
        (point[0] - centre[0]) / radius,
        (point[1] - centre[1]) / radius,
        (point[2] - centre[2]) / radius,
    ]
}

/// Normalized test points (centroid + 3 vertices per strided face) for a target.
#[must_use]
pub fn camera_target_points(
    mesh: &ObjMesh,
    centre: [f64; 3],
    radius: f64,
    faces: Option<&[u32]>,
) -> Vec<[f64; 3]> {
    let count = faces.map_or(mesh.triangles.len(), <[u32]>::len);
    let stride = 1.max(count.div_ceil(CAMERA_TARGET_FACES));
    let mut points = Vec::with_capacity(count.div_ceil(stride) * 4);
    let mut i = 0;
    while i < count {
        let face = faces.map_or(i, |f| f[i] as usize);
        let tri = mesh.triangles[face];
        let v0 = normalize_point(mesh.vertices[tri[0] as usize], centre, radius);
        let v1 = normalize_point(mesh.vertices[tri[1] as usize], centre, radius);
        let v2 = normalize_point(mesh.vertices[tri[2] as usize], centre, radius);
        let centroid = [
            (v0[0] + v1[0] + v2[0]) / 3.0,
            (v0[1] + v1[1] + v2[1]) / 3.0,
            (v0[2] + v1[2] + v2[2]) / 3.0,
        ];
        points.push(centroid);
        points.push(v0);
        points.push(v1);
        points.push(v2);
        i += stride;
    }
    points
}

struct SightCone {
    axis: [f64; 3],
    cos_spread: f64,
    sin_spread: f64,
    wide: bool,
    target_centre: [f64; 3],
    target_radius: f64,
}

impl SightCone {
    fn new(centre: [f64; 3], radius: f64, points: &[[f64; 3]], views: &[[f64; 3]]) -> Self {
        let axis = view_direction(views[0]);
        let spread = views.iter().fold(0.0f64, |acc, &view| {
            let d = view_direction(view);
            let cos = (d[0] * axis[0] + d[1] * axis[1] + d[2] * axis[2]).clamp(-1.0, 1.0);
            acc.max(cos.acos())
        });
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for p in points {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        let middle = [0, 1, 2].map(|k| f64::midpoint(lo[k], hi[k]));
        let target_centre = [0, 1, 2].map(|k| centre[k] + radius * middle[k]);
        let norm_r = points.iter().fold(0.0f64, |acc, p| {
            let dx = p[0] - middle[0];
            let dy = p[1] - middle[1];
            let dz = p[2] - middle[2];
            acc.max((dx * dx + dy * dy + dz * dz).sqrt())
        });
        Self {
            axis,
            cos_spread: spread.cos(),
            sin_spread: spread.sin(),
            wide: spread > FRAC_PI_2,
            target_centre,
            target_radius: radius * norm_r,
        }
    }

    fn may_occlude(&self, p0: [f64; 3], p1: [f64; 3], p2: [f64; 3]) -> bool {
        if self.wide {
            return true;
        }
        let cx = (p0[0] + p1[0] + p2[0]) / 3.0;
        let cy = (p0[1] + p1[1] + p2[1]) / 3.0;
        let cz = (p0[2] + p1[2] + p2[2]) / 3.0;
        let mut size_sq = 0.0f64;
        for p in [p0, p1, p2] {
            let dx = p[0] - cx;
            let dy = p[1] - cy;
            let dz = p[2] - cz;
            size_sq = size_sq.max(dx * dx + dy * dy + dz * dz);
        }
        let vx = cx - self.target_centre[0];
        let vy = cy - self.target_centre[1];
        let vz = cz - self.target_centre[2];
        let gap = (vx * vx + vy * vy + vz * vz).sqrt();
        let reach = (size_sq.sqrt() + self.target_radius) / gap.max(1e-300);
        if reach >= 1.0 {
            return true;
        }
        let cos_angle = (vx * self.axis[0] + vy * self.axis[1] + vz * self.axis[2]) / gap;
        let bound =
            self.cos_spread * (1.0 - reach * reach).sqrt() - self.sin_spread * reach - 1e-9;
        cos_angle >= bound
    }
}

/// Normalized triangles from `meshes` that may hide `points` from any of `views`,
/// polling `cancelled` at bounded intervals.
///
/// # Errors
/// Returns [`CameraCancelled`] if `cancelled` returns `true`.
pub fn camera_occluders_cancellable(
    meshes: &[&ObjMesh],
    target_mesh: usize,
    target_faces: Option<&[u32]>,
    centre: [f64; 3],
    radius: f64,
    points: &[[f64; 3]],
    views: &[[f64; 3]],
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<Vec<[[f64; 3]; 3]>, CameraCancelled> {
    if cancelled() {
        return Err(CameraCancelled);
    }
    if points.is_empty() || views.is_empty() {
        return Ok(Vec::new());
    }
    let cone = SightCone::new(centre, radius, points, views);
    let mut kept = Vec::new();
    let mut scanned = 0usize;
    for (mesh_idx, mesh) in meshes.iter().enumerate() {
        let skip_mask = match mesh_skip_mask(mesh_idx, target_mesh, target_faces, mesh.triangles.len()) {
            MeshMask::SkipAll => continue,
            MeshMask::SkipFaces(mask) => Some(mask),
            MeshMask::KeepAll => None,
        };
        for (face_idx, tri) in mesh.triangles.iter().enumerate() {
            check_cancel(&mut scanned, cancelled)?;
            if skip_mask.as_ref().is_some_and(|m| m[face_idx]) {
                continue;
            }
            let p0 = mesh.vertices[tri[0] as usize];
            let p1 = mesh.vertices[tri[1] as usize];
            let p2 = mesh.vertices[tri[2] as usize];
            if cone.may_occlude(p0, p1, p2) {
                kept.push([
                    normalize_point(p0, centre, radius),
                    normalize_point(p1, centre, radius),
                    normalize_point(p2, centre, radius),
                ]);
            }
        }
    }
    Ok(kept)
}

/// Normalized triangles from `meshes` that may hide `points` from any of `views`.
/// Unlike the legacy Elisp implementation, there is no 20k occluder bailout.
#[must_use]
pub fn camera_occluders(
    meshes: &[&ObjMesh],
    target_mesh: usize,
    target_faces: Option<&[u32]>,
    centre: [f64; 3],
    radius: f64,
    points: &[[f64; 3]],
    views: &[[f64; 3]],
) -> Vec<[[f64; 3]; 3]> {
    camera_occluders_cancellable(
        meshes,
        target_mesh,
        target_faces,
        centre,
        radius,
        points,
        views,
        &mut || false,
    )
    .unwrap_or_default()
}

struct ProjectedGrid {
    xs: Vec<f64>,
    ys: Vec<f64>,
    ds: Vec<f64>,
    hidden: Vec<bool>,
    x_low: f64,
    y_low: f64,
    x_high: f64,
    y_high: f64,
    cell_x: f64,
    cell_y: f64,
    farthest: f64,
    cells: Vec<Vec<usize>>,
}

impl ProjectedGrid {
    fn from_points(r: [[f64; 3]; 3], scale: f64, points: &[[f64; 3]]) -> Option<Self> {
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        let mut ds = Vec::new();
        for &[px, py, pz] in points {
            let x = scale * (r[0][0] * px + r[0][1] * py + r[0][2] * pz);
            let y = scale * (r[1][0] * px + r[1][1] * py + r[1][2] * pz);
            if x.abs() <= 0.95 && y.abs() <= 0.95 {
                xs.push(x);
                ys.push(y);
                ds.push(r[2][0] * px + r[2][1] * py + r[2][2] * pz);
            }
        }
        if xs.is_empty() {
            return None;
        }
        let (x_low, x_high) = min_max(&xs);
        let (y_low, y_high) = min_max(&ys);
        let farthest = ds.iter().copied().fold(f64::INFINITY, f64::min);
        let cell_x = (x_high - x_low).max(1e-9) / f64::from(GRID_DIM_U16);
        let cell_y = (y_high - y_low).max(1e-9) / f64::from(GRID_DIM_U16);
        let mut cells = vec![Vec::new(); GRID_DIM * GRID_DIM];
        for i in 0..xs.len() {
            let col = grid_bin(xs[i], x_low, cell_x);
            let row = grid_bin(ys[i], y_low, cell_y);
            cells[col + GRID_DIM * row].push(i);
        }
        let count = xs.len();
        Some(Self {
            xs,
            ys,
            ds,
            hidden: vec![false; count],
            x_low,
            y_low,
            x_high,
            y_high,
            cell_x,
            cell_y,
            farthest,
            cells,
        })
    }

    fn apply_occluder(&mut self, rot: [[f64; 3]; 3], scale: f64, verts: [[f64; 3]; 3]) {
        let depths = [0, 1, 2]
            .map(|k| rot[2][0] * verts[k][0] + rot[2][1] * verts[k][1] + rot[2][2] * verts[k][2]);
        if depths[0].max(depths[1]).max(depths[2]) <= self.farthest + 1e-6 {
            return;
        }
        let xs = [0, 1, 2].map(|k| {
            scale * (rot[0][0] * verts[k][0] + rot[0][1] * verts[k][1] + rot[0][2] * verts[k][2])
        });
        let ys = [0, 1, 2].map(|k| {
            scale * (rot[1][0] * verts[k][0] + rot[1][1] * verts[k][1] + rot[1][2] * verts[k][2])
        });
        let min_x = xs[0].min(xs[1]).min(xs[2]);
        let max_x = xs[0].max(xs[1]).max(xs[2]);
        let min_y = ys[0].min(ys[1]).min(ys[2]);
        let max_y = ys[0].max(ys[1]).max(ys[2]);
        if min_x > self.x_high || max_x < self.x_low || min_y > self.y_high || max_y < self.y_low {
            return;
        }
        let area = (xs[1] - xs[0]) * (ys[2] - ys[0]) - (xs[2] - xs[0]) * (ys[1] - ys[0]);
        if area.abs() < 1e-12 {
            return;
        }
        let r0 = grid_bin(min_y, self.y_low, self.cell_y);
        let r1 = grid_bin(max_y, self.y_low, self.cell_y);
        let c0 = grid_bin(min_x, self.x_low, self.cell_x);
        let c1 = grid_bin(max_x, self.x_low, self.cell_x);
        for row in r0..=r1 {
            for col in c0..=c1 {
                for &idx in &self.cells[col + GRID_DIM * row] {
                    if !self.hidden[idx]
                        && covers_point(
                            xs,
                            ys,
                            depths,
                            area,
                            self.xs[idx],
                            self.ys[idx],
                            self.ds[idx],
                        )
                    {
                        self.hidden[idx] = true;
                    }
                }
            }
        }
    }
}

fn covers_point(
    x: [f64; 3],
    y: [f64; 3],
    d: [f64; 3],
    area: f64,
    px: f64,
    py: f64,
    pd: f64,
) -> bool {
    let w0 = ((x[2] - x[1]) * (py - y[1]) - (y[2] - y[1]) * (px - x[1])) / area;
    let w1 = ((x[0] - x[2]) * (py - y[2]) - (y[0] - y[2]) * (px - x[2])) / area;
    let w2 = 1.0 - w0 - w1;
    w0 >= -1e-9 && w1 >= -1e-9 && w2 >= -1e-9 && (w0 * d[0] + w1 * d[1] + w2 * d[2]) > pd + 1e-6
}

fn min_max(values: &[f64]) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for &v in values {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    (lo, hi)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..GRID_DIM before cast"
)]
fn grid_bin(v: f64, low: f64, step: f64) -> usize {
    let raw = ((v - low) / step).floor();
    raw.clamp(0.0, f64::from(GRID_DIM_U16 - 1)) as usize
}

/// Return `(visible, framed)` counts of normalized `points` seen from `view`,
/// polling `cancelled` at bounded intervals.
///
/// # Errors
/// Returns [`CameraCancelled`] if `cancelled` returns `true`.
pub fn camera_visibility_cancellable(
    occluders: &[[[f64; 3]; 3]],
    view: [f64; 3],
    points: &[[f64; 3]],
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(usize, usize), CameraCancelled> {
    if cancelled() {
        return Err(CameraCancelled);
    }
    let r = view_rotation(view);
    let scale = 0.8 * view[2];
    let Some(mut grid) = ProjectedGrid::from_points(r, scale, points) else {
        return Ok((0, 0));
    };
    let mut scanned = 0usize;
    for &tri in occluders {
        check_cancel(&mut scanned, cancelled)?;
        grid.apply_occluder(r, scale, tri);
    }
    let count = grid.hidden.len();
    let hidden = grid.hidden.iter().filter(|&&h| h).count();
    Ok((count - hidden, count))
}

/// Return `(visible, framed)` counts of normalized `points` seen from `view`.
#[must_use]
pub fn camera_visibility(
    occluders: &[[[f64; 3]; 3]],
    view: [f64; 3],
    points: &[[f64; 3]],
) -> (usize, usize) {
    camera_visibility_cancellable(occluders, view, points, &mut || false).unwrap_or((0, 0))
}

/// Return varied cameras within `bounds` of `view` keeping the target visible,
/// polling `cancelled` across occluder and candidate visibility scans.
///
/// # Errors
/// Returns [`CameraCancelled`] if `cancelled` returns `true`.
#[expect(clippy::too_many_arguments, reason = "matches camera_views geometry parameters")]
pub fn camera_views_cancellable(
    meshes: &[&ObjMesh],
    target_mesh: usize,
    target_faces: Option<&[u32]>,
    centre: [f64; 3],
    radius: f64,
    view: [f64; 3],
    bounds: [f64; 3],
    points: &[[f64; 3]],
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<Vec<[f64; 3]>, CameraCancelled> {
    if cancelled() {
        return Err(CameraCancelled);
    }
    let candidates = camera_candidates(view, bounds);
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let mut all_views = Vec::with_capacity(candidates.len() + 1);
    all_views.push(view);
    all_views.extend_from_slice(&candidates);
    let occluders = camera_occluders_cancellable(
        meshes,
        target_mesh,
        target_faces,
        centre,
        radius,
        points,
        &all_views,
        cancelled,
    )?;
    let (base_vis, base_framed) = camera_visibility_cancellable(&occluders, view, points, cancelled)?;
    if base_vis == 0 {
        return Ok(Vec::new());
    }
    #[expect(clippy::cast_precision_loss, reason = "point counts are at most ~512")]
    let min_vis = CAMERA_KEEP * (base_vis as f64);
    #[expect(clippy::cast_precision_loss, reason = "point counts are at most ~512")]
    let min_framed = CAMERA_KEEP * (base_framed as f64);
    let mut kept = Vec::new();
    for candidate in candidates {
        let (vis, framed) = camera_visibility_cancellable(&occluders, candidate, points, cancelled)?;
        #[expect(clippy::cast_precision_loss, reason = "point counts are at most ~512")]
        if vis > 0 && (vis as f64) >= min_vis && (framed as f64) >= min_framed {
            kept.push(candidate);
        }
    }
    Ok(kept)
}

/// Return varied cameras within `bounds` of `view` keeping the target visible.
#[must_use]
pub fn camera_views(
    meshes: &[&ObjMesh],
    target_mesh: usize,
    target_faces: Option<&[u32]>,
    centre: [f64; 3],
    radius: f64,
    view: [f64; 3],
    bounds: [f64; 3],
    points: &[[f64; 3]],
) -> Vec<[f64; 3]> {
    camera_views_cancellable(
        meshes,
        target_mesh,
        target_faces,
        centre,
        radius,
        view,
        bounds,
        points,
        &mut || false,
    )
    .unwrap_or_default()
}

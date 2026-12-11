//! Scene normalisation and compensated triangle geometry shared by the
//! native GPU model renderer and Gnosis scene validation.
//!
//! A scene's centre is the bounding-box midpoint and its radius the largest
//! distance from that centre over *all* vertices (unreferenced ones included),
//! matching the renderer and stored Gnosis camera framing.

use std::fmt;

use super::obj::{ObjError, ObjLimits, ObjMesh};

/// Most meshes in one model (Gnosis accepts 255 scene objects).
pub const MAX_MODEL_MESHES: usize = 255;
/// Most triangles in one model, over all its meshes.
pub const MAX_MODEL_TRIANGLES: usize = 2_000_000;
/// Most vertices in one model, over all its meshes.
pub const MAX_MODEL_VERTICES: usize = 2_000_000;

/// Triangles or vertices handled between two cancellation polls.
pub const CHECK_EVERY: usize = 1 << 16;

#[derive(Debug, Clone, PartialEq)]
pub enum SceneError {
    MeshCount,
    Obj { mesh: usize, source: ObjError },
    DegenerateTriangle { mesh: usize, face: usize },
    DegenerateScene,
    TooLarge,
    Cancelled,
}

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MeshCount => write!(f, "model needs 1..={MAX_MODEL_MESHES} meshes"),
            Self::Obj { mesh, source } => write!(f, "mesh {mesh}: {source}"),
            Self::DegenerateTriangle { mesh, face } => {
                write!(f, "mesh {mesh}: degenerate triangle {face}")
            }
            Self::DegenerateScene => write!(f, "degenerate geometry"),
            Self::TooLarge => write!(
                f,
                "model exceeds {MAX_MODEL_VERTICES} vertices or {MAX_MODEL_TRIANGLES} triangles"
            ),
            Self::Cancelled => write!(f, "model load cancelled"),
        }
    }
}

impl std::error::Error for SceneError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Obj { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn checkpoint(i: usize, cancelled: &dyn Fn() -> bool) -> Result<(), SceneError> {
    if i % CHECK_EVERY == CHECK_EVERY - 1 && cancelled() {
        return Err(SceneError::Cancelled);
    }
    Ok(())
}

/// Decompose finite `x` into `(m, exp)` with `|m| in [0.5, 1)` and `x = m * 2^exp`.
#[must_use]
pub fn frexp(x: f64) -> (f64, i32) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    if exp == 0 {
        let (m, e) = frexp(x * f64::from_bits(1087u64 << 52));
        return (m, e - 64);
    }
    let mantissa = f64::from_bits((bits & 0x800f_ffff_ffff_ffff) | (1022u64 << 52));
    (mantissa, exp - 1022)
}

/// Scale `x` by `2^shift` without overflowing intermediate power-of-two factors.
#[must_use]
pub fn ldexp(mut x: f64, mut shift: i32) -> f64 {
    if x == 0.0 || !x.is_finite() || shift == 0 {
        return x;
    }
    while shift > 1022 {
        x *= f64::from_bits(2045u64 << 52);
        shift -= 1022;
    }
    while shift < -1022 {
        x *= f64::from_bits(1u64 << 52);
        shift += 1022;
    }
    let biased = u32::try_from(shift + 1023).unwrap_or(0);
    x * f64::from_bits(u64::from(biased) << 52)
}

/// Dekker rounding residual of finite `a * b` stored in `product`, using
/// normalized significands so off-plane coordinates never overflow the splitter.
fn product_error(a: f64, b: f64, product: f64) -> f64 {
    let (a_m, a_e) = frexp(a);
    let (b_m, b_e) = frexp(b);
    let shift = a_e + b_e;
    let a_split = 134_217_729.0 * a_m;
    let b_split = 134_217_729.0 * b_m;
    let ah = a_split - (a_split - a_m);
    let bh = b_split - (b_split - b_m);
    let al = a_m - ah;
    let bl = b_m - bh;
    let scaled = ldexp(product, -shift);
    ldexp(al * bl - (((scaled - ah * bh) - al * bh) - ah * bl), shift)
}

/// `a * b - c * d` with residual compensation when close same-sign products cancel.
#[must_use]
pub fn determinant(a: f64, b: f64, c: f64, d: f64) -> f64 {
    let ab = a * b;
    let cd = c * d;
    let diff = ab - cd;
    if ab == 0.0
        || cd == 0.0
        || !diff.is_finite()
        || diff.abs() >= 0.5 * ab.abs().max(cd.abs())
    {
        return diff;
    }
    diff + (product_error(a, b, ab) - product_error(c, d, cd))
}

/// Compensated cross product of 3D vectors `u` and `v`.
#[must_use]
pub fn cross(u: [f64; 3], v: [f64; 3]) -> [f64; 3] {
    [
        determinant(u[1], v[2], u[2], v[1]),
        determinant(u[2], v[0], u[0], v[2]),
        determinant(u[0], v[1], u[1], v[0]),
    ]
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Scaled edges `(u, v)`, compensated normal, and binary scale exponent of a triangle.
pub type TriangleFrame = ([f64; 3], [f64; 3], [f64; 3], i32);

/// Scaled edges, nonzero compensated normal and binary scale exponent of `t`.
/// Returns `None` when the triangle is degenerate.
#[must_use]
pub fn triangle_frame(t: [[f64; 3]; 3]) -> Option<TriangleFrame> {
    let u = sub(t[1], t[0]);
    let v = sub(t[2], t[0]);
    let scale = u.iter().chain(v.iter()).fold(0.0f64, |m, x| m.max(x.abs()));
    if !scale.is_finite() || scale == 0.0 {
        return None;
    }
    let shift = -frexp(scale).1;
    let u = u.map(|x| ldexp(x, shift));
    let v = v.map(|x| ldexp(x, shift));
    let normal = cross(u, v);
    if normal.iter().all(|&c| c == 0.0) || !normal.iter().all(|c| c.is_finite()) {
        return None;
    }
    Some((u, v, normal, shift))
}

/// Unit normal of triangle `t`, or `None` when degenerate.
#[must_use]
pub fn face_normal(t: [[f64; 3]; 3]) -> Option<[f64; 3]> {
    let (_, _, n, _) = triangle_frame(t)?;
    let length = n[0].hypot(n[1]).hypot(n[2]);
    if !length.is_finite() || length == 0.0 {
        return None;
    }
    Some(n.map(|v| v / length))
}

/// Error from projecting a point onto a triangle for barycentric coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarycentricError {
    DegenerateTriangle,
    PrecisionExceeded,
}

/// Clamped barycentric coordinates of `point` projected onto triangle `tri`,
/// matching `gnosis-model--barycentric`.
///
/// # Errors
/// Returns [`BarycentricError::DegenerateTriangle`] when `tri` has zero area,
/// or [`BarycentricError::PrecisionExceeded`] if projection overflows `f64`.
pub fn barycentric(point: [f64; 3], tri: [[f64; 3]; 3]) -> Result<[f64; 3], BarycentricError> {
    let (edge_u, edge_v, normal, shift) =
        triangle_frame(tri).ok_or(BarycentricError::DegenerateTriangle)?;
    let rel = sub(point, tri[0]).map(|x| ldexp(x, shift));
    let peak = normal.iter().fold(0.0f64, |acc, c| acc.max(c.abs()));
    let unit = normal.map(|x| x / peak);
    let den = peak * dot(unit, unit);
    let beta = dot(cross(rel, edge_v), unit) / den;
    let gamma = dot(cross(edge_u, rel), unit) / den;
    let raw = [1.0 - beta - gamma, beta, gamma];
    if !raw.iter().all(|c| c.is_finite()) {
        return Err(BarycentricError::PrecisionExceeded);
    }
    let clamped = raw.map(|n| n.clamp(0.0, 1.0));
    let sum = clamped[0] + clamped[1] + clamped[2];
    Ok(clamped.map(|n| n / sum))
}

/// Original-coordinate point `w0*v0 + w1*v1 + w2*v2` on triangle `face`.
#[must_use]
pub fn mesh_point_on(mesh: &ObjMesh, face: u32, weights: [f64; 3]) -> Option<[f64; 3]> {
    let tri = mesh.triangles.get(face as usize)?;
    let v = tri.map(|i| mesh.vertices[i as usize]);
    Some([0, 1, 2].map(|axis| {
        weights[0] * v[0][axis] + weights[1] * v[1][axis] + weights[2] * v[2][axis]
    }))
}

/// What is left of a model's caps after `meshes`.
#[must_use]
pub fn remaining_limits(meshes: &[ObjMesh]) -> ObjLimits {
    let vertices: usize = meshes.iter().map(|m| m.vertices.len()).sum();
    let triangles: usize = meshes.iter().map(|m| m.triangles.len()).sum();
    ObjLimits {
        max_vertices: MAX_MODEL_VERTICES.saturating_sub(vertices),
        max_triangles: MAX_MODEL_TRIANGLES.saturating_sub(triangles),
    }
}

/// Compute `(centre, radius)` over all vertices of `meshes` using scaled norms
/// so tiny coordinates cannot underflow.
///
/// # Errors
/// Returns [`SceneError::DegenerateScene`] or [`SceneError::Cancelled`].
pub fn compute_scene_frame<'a>(
    meshes: impl IntoIterator<Item = &'a ObjMesh> + Clone,
    work: &mut usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<([f64; 3], f64), SceneError> {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for v in meshes.clone().into_iter().flat_map(|m| m.vertices.iter()) {
        checkpoint(*work, cancelled)?;
        *work += 1;
        for axis in 0..3 {
            lo[axis] = lo[axis].min(v[axis]);
            hi[axis] = hi[axis].max(v[axis]);
        }
    }
    let centre = [0, 1, 2].map(|axis| f64::midpoint(hi[axis], lo[axis]));
    let scale = [0, 1, 2]
        .into_iter()
        .fold(0.0f64, |m, axis| m.max(hi[axis] - lo[axis]))
        / 2.0;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(SceneError::DegenerateScene);
    }
    let mut farthest_sq = 0.0f64;
    for v in meshes.into_iter().flat_map(|m| m.vertices.iter()) {
        checkpoint(*work, cancelled)?;
        *work += 1;
        let x = (v[0] - centre[0]) / scale;
        let y = (v[1] - centre[1]) / scale;
        let z = (v[2] - centre[2]) / scale;
        farthest_sq = farthest_sq.max(x * x + y * y + z * z);
    }
    let radius = scale * farthest_sq.sqrt();
    if !radius.is_finite() || radius <= 0.0 {
        return Err(SceneError::DegenerateScene);
    }
    Ok((centre, radius))
}

/// Validate one mesh's indices and non-degenerate triangles.
///
/// # Errors
/// Returns [`SceneError::Obj`], [`SceneError::DegenerateTriangle`], or [`SceneError::Cancelled`].
pub fn validate_mesh_triangles(
    mesh: &ObjMesh,
    mesh_index: usize,
    work: &mut usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), SceneError> {
    for tri in &mesh.triangles {
        checkpoint(*work, cancelled)?;
        *work += 1;
        if tri.iter().any(|&i| i as usize >= mesh.vertices.len()) {
            return Err(SceneError::Obj {
                mesh: mesh_index,
                source: ObjError::IndexOutOfRange { line: 0 },
            });
        }
    }
    for (face, tri) in mesh.triangles.iter().enumerate() {
        checkpoint(*work, cancelled)?;
        *work += 1;
        let corners = tri.map(|i| mesh.vertices[i as usize]);
        if triangle_frame(corners).is_none() {
            return Err(SceneError::DegenerateTriangle {
                mesh: mesh_index,
                face,
            });
        }
    }
    Ok(())
}

/// A validated, normalised scene: original geometry plus its frame.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelScene {
    meshes: Vec<ObjMesh>,
    face_starts: Vec<u32>,
    centre: [f64; 3],
    radius: f64,
}

impl ModelScene {
    /// Validate `meshes` (already parsed within the model caps) and compute
    /// the scene frame.
    ///
    /// # Errors
    /// Returns [`SceneError`] if mesh counts, limits, indices, or geometry are invalid.
    pub fn new(meshes: Vec<ObjMesh>) -> Result<Self, SceneError> {
        Self::new_cancellable(meshes, &|| false)
    }

    /// [`ModelScene::new`], polling `cancelled` every [`CHECK_EVERY`] items.
    ///
    /// # Errors
    /// Returns [`SceneError`] on validation failure or cancellation.
    pub fn new_cancellable(
        meshes: Vec<ObjMesh>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, SceneError> {
        if meshes.is_empty() || meshes.len() > MAX_MODEL_MESHES {
            return Err(SceneError::MeshCount);
        }
        let vertices: usize = meshes.iter().map(|m| m.vertices.len()).sum();
        let triangles: usize = meshes.iter().map(|m| m.triangles.len()).sum();
        if vertices > MAX_MODEL_VERTICES || triangles > MAX_MODEL_TRIANGLES {
            return Err(SceneError::TooLarge);
        }
        let mut face_starts = Vec::with_capacity(meshes.len());
        let mut next = 0u32;
        let mut work = 0usize;
        for (mesh_index, mesh) in meshes.iter().enumerate() {
            face_starts.push(next);
            next = u32::try_from(mesh.triangles.len())
                .ok()
                .and_then(|n| next.checked_add(n))
                .ok_or(SceneError::TooLarge)?;
            validate_mesh_triangles(mesh, mesh_index, &mut work, cancelled)?;
        }
        let (centre, radius) = compute_scene_frame(&meshes, &mut work, cancelled)?;
        Ok(Self {
            meshes,
            face_starts,
            centre,
            radius,
        })
    }

    #[must_use]
    pub fn meshes(&self) -> &[ObjMesh] {
        &self.meshes
    }

    #[must_use]
    pub fn centre(&self) -> [f64; 3] {
        self.centre
    }

    #[must_use]
    pub fn radius(&self) -> f64 {
        self.radius
    }

    /// Triangle counts per mesh, in mesh order.
    #[must_use]
    pub fn triangle_counts(&self) -> Vec<u32> {
        self.meshes
            .iter()
            .map(|m| m.triangles.len() as u32)
            .collect()
    }

    /// Global GPU face number of `mesh`'s face `face`, when both exist.
    #[must_use]
    pub fn global_face(&self, mesh: u16, face: u32) -> Option<u32> {
        let m = self.meshes.get(mesh as usize)?;
        ((face as usize) < m.triangles.len()).then(|| self.face_starts[mesh as usize] + face)
    }

    /// The (mesh, per-mesh face) a global GPU face number names.
    #[must_use]
    pub fn locate(&self, global: u32) -> Option<(u16, u32)> {
        let mesh = self.face_starts.partition_point(|&start| start <= global);
        let mesh = mesh.checked_sub(1)?;
        let local = global - self.face_starts[mesh];
        ((local as usize) < self.meshes[mesh].triangles.len()).then_some((mesh as u16, local))
    }

    /// The original-coordinate point `w0*v0 + w1*v1 + w2*v2` on `mesh`'s face.
    #[must_use]
    pub fn point_on(&self, mesh: u16, face: u32, weights: [f64; 3]) -> Option<[f64; 3]> {
        mesh_point_on(self.meshes.get(mesh as usize)?, face, weights)
    }

    /// `v` in the normalised frame the GPU draws: `(v - centre) / radius`.
    #[must_use]
    pub fn normalise(&self, v: [f64; 3]) -> [f32; 3] {
        let d = sub(v, self.centre);
        d.map(|c| (c / self.radius) as f32)
    }

    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.meshes.iter().map(|m| m.triangles.len()).sum()
    }
}

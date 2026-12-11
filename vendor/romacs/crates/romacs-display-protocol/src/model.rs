//! Native model view protocol: the values the evaluator, the render thread
//! and the renderer exchange about one model (campaign design §3).
//!
//! Every type here is plain data. The renderer owns geometry and GPU state;
//! the evaluator owns mesh names and callbacks; these types are what crosses
//! between them, in both directions.

pub mod camera;
pub mod display;
pub mod obj;
pub mod scene;
pub mod validate;

pub use display::{MODEL_BONE_RGB, MODEL_GHOST_ALPHA, ModelMeshDisplay, ModelMeshMode};

/// Orbit camera: yaw and pitch in degrees, zoom in [`MODEL_ZOOM_RANGE`],
/// looking at `target`, a point in the model's normalised frame (the
/// scene's bounding sphere is the unit sphere), each coordinate within
/// [`MODEL_MAX_TARGET`]. The default target is the centre, which is what
/// every view stored before panning existed means.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelView {
    pub yaw: f64,
    pub pitch: f64,
    pub zoom: f64,
    pub target: [f64; 3],
}

/// Smallest and largest supported camera zoom.
pub const MODEL_ZOOM_RANGE: std::ops::RangeInclusive<f64> = 0.1..=64.0;
/// Largest absolute coordinate of a camera target, in the normalised frame.
pub const MODEL_MAX_TARGET: f64 = 2.0;
/// Largest absolute camera angle in degrees.
pub(crate) const MODEL_MAX_ANGLE: f64 = 1_000_000.0;
/// Logical edge range of a model glyph (design §2).
pub const MODEL_EDGE_RANGE: std::ops::RangeInclusive<u32> = 32..=2048;
/// Maximum number of meshes in one model.
pub const MODEL_MAX_MESHES: usize = 255;

impl Default for ModelView {
    fn default() -> Self {
        Self::new(0.0, 0.0, 1.0)
    }
}

impl ModelView {
    /// A view of the model's centre.
    #[must_use]
    pub const fn new(yaw: f64, pitch: f64, zoom: f64) -> Self {
        Self {
            yaw,
            pitch,
            zoom,
            target: [0.0; 3],
        }
    }

    /// Validate finite camera angles, the supported zoom range and a
    /// finite target within [`MODEL_MAX_TARGET`].
    pub fn validated(self) -> Result<Self, String> {
        let finite = [self.yaw, self.pitch, self.zoom]
            .iter()
            .all(|v| v.is_finite() && v.abs() <= MODEL_MAX_ANGLE);
        let target = self
            .target
            .iter()
            .all(|v| v.is_finite() && v.abs() <= MODEL_MAX_TARGET);
        if !finite || !MODEL_ZOOM_RANGE.contains(&self.zoom) {
            return Err("model view needs finite angles and zoom 0.1..64".to_owned());
        }
        if !target {
            return Err("model view target needs coordinates within 2".to_owned());
        }
        Ok(self)
    }

    /// Rows of R = Ry(yaw) * Rx(pitch).
    pub fn rotation(&self) -> [[f64; 3]; 3] {
        let (sy, cy) = self.yaw.to_radians().sin_cos();
        let (sp, cp) = self.pitch.to_radians().sin_cos();
        // Ry = [[cy,0,sy],[0,1,0],[-sy,0,cy]], Rx = [[1,0,0],[0,cp,-sp],[0,sp,cp]].
        [
            [cy, sy * sp, sy * cp],
            [0.0, cp, -sp],
            [-sy, cy * sp, cy * cp],
        ]
    }

    /// Normalised point `p` in camera space: R * (p - target).
    #[must_use]
    pub fn camera_point(&self, p: [f64; 3]) -> [f64; 3] {
        let d = [0, 1, 2].map(|i| p[i] - self.target[i]);
        self.rotation()
            .map(|row| row[0] * d[0] + row[1] * d[1] + row[2] * d[2])
    }

    /// This view orbited by a pointer drag of `dx`, `dy` logical pixels:
    /// 0.5° per pixel, both angles wrapped into [0, 360) like canvas-3d's
    /// `canvas-3d-rotate` (no clamp, so a stored (0 -90 z) never jumps on
    /// its first step beyond the wrap).
    pub fn orbited(self, dx: f64, dy: f64) -> Self {
        Self {
            yaw: (self.yaw + 0.5 * dx).rem_euclid(360.0),
            pitch: (self.pitch + 0.5 * dy).rem_euclid(360.0),
            ..self
        }
    }

    /// This view panned by a pointer drag of `dx`, `dy` logical pixels on a
    /// glyph whose shorter edge is `short_edge` pixels: the target moves in
    /// the screen-aligned camera plane so the model follows the pointer,
    /// each coordinate clamped to [`MODEL_MAX_TARGET`].
    #[must_use]
    pub fn panned(self, dx: f64, dy: f64, short_edge: f64) -> Self {
        // The unit sphere spans 0.8 * zoom of the shorter edge's half.
        let k = 2.0 / (short_edge.max(1.0) * 0.8 * self.zoom);
        let (cx, cy) = (-dx * k, dy * k);
        let r = self.rotation();
        let target = [0, 1, 2].map(|i| {
            (self.target[i] + r[0][i] * cx + r[1][i] * cy).clamp(-MODEL_MAX_TARGET, MODEL_MAX_TARGET)
        });
        Self { target, ..self }
    }

    /// This view zoomed by `notches` wheel notches (×1.1 each, positive
    /// zooms in), clamped to the zoom range.
    pub fn zoomed(self, notches: i32) -> Self {
        let zoom = (self.zoom * 1.1f64.powi(notches))
            .clamp(*MODEL_ZOOM_RANGE.start(), *MODEL_ZOOM_RANGE.end());
        Self { zoom, ..self }
    }
}

/// One OBJ file of a model, in Lisp's mesh order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelMeshSpec {
    pub path: std::path::PathBuf,
    /// Expected SHA-256 of the exact bytes parsed, when the caller has one.
    pub sha256: Option<[u8; 32]>,
}

/// A highlight target painted on the model. Mesh numbers are
/// indices into the model's mesh list; labels never reach the renderer.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelTarget {
    /// The whole mesh.
    Object { mesh: u16 },
    /// Every fragment of `mesh` within `tolerance` (original units) of the
    /// barycentric point on face `face`.
    Point {
        mesh: u16,
        face: u32,
        barycentric: [f64; 3],
        tolerance: f64,
    },
    /// The listed faces of `mesh`.
    Region { mesh: u16, faces: Vec<u32> },
}

impl ModelTarget {
    pub fn mesh(&self) -> u16 {
        match self {
            Self::Object { mesh } | Self::Point { mesh, .. } | Self::Region { mesh, .. } => *mesh,
        }
    }

    /// Check the parts that do not depend on topology: barycentric weights
    /// finite, non-negative and summing to 1 ± 1e-6, tolerance finite and
    /// positive, a region nonempty and distinct. Face ranges are checked
    /// against the loaded scene.
    pub fn validated(self) -> Result<Self, String> {
        match &self {
            Self::Object { .. } => {}
            Self::Point {
                barycentric,
                tolerance,
                ..
            } => {
                let sum: f64 = barycentric.iter().sum();
                if !barycentric.iter().all(|w| w.is_finite() && *w >= 0.0)
                    || (sum - 1.0).abs() > 1e-6
                {
                    return Err("point target needs finite weights >= 0 summing to 1".to_owned());
                }
                if !tolerance.is_finite() || *tolerance <= 0.0 {
                    return Err("point target needs a finite tolerance > 0".to_owned());
                }
            }
            Self::Region { faces, .. } => {
                if faces.is_empty() {
                    return Err("region target needs at least one face".to_owned());
                }
                let mut sorted = faces.clone();
                sorted.sort_unstable();
                if sorted.windows(2).any(|w| w[0] == w[1]) {
                    return Err("region target faces must be distinct".to_owned());
                }
            }
        }
        Ok(self)
    }
}

/// Largest number of layers one highlight request may paint.
pub const MODEL_MAX_HIGHLIGHT_LAYERS: usize = 8;

/// One coloured highlight layer: `target` painted in `color`, three
/// sRGB components in 0..=1 (an Emacs colour, like a face colour).
#[derive(Debug, Clone, PartialEq)]
pub struct ModelHighlightLayer {
    pub target: ModelTarget,
    pub color: [f32; 3],
}

impl ModelHighlightLayer {
    /// [`ModelTarget::validated`] plus finite colour components in 0..=1.
    pub fn validated(self) -> Result<Self, String> {
        if !self
            .color
            .iter()
            .all(|c| c.is_finite() && (0.0..=1.0).contains(c))
        {
            return Err("highlight layer colour needs three components in 0..1".to_owned());
        }
        Ok(Self {
            target: self.target.validated()?,
            color: self.color,
        })
    }
}

/// What Lisp asks of a live model. Each request carries its `req` number.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelChange {
    View(ModelView),
    /// Both fields are replaced, and any layers cleared. A target
    /// suppresses `selected` painting.
    Highlight {
        target: Option<ModelTarget>,
        selected: Option<u16>,
    },
    /// Replace the whole highlight (target and selection included) by
    /// at most [`MODEL_MAX_HIGHLIGHT_LAYERS`] coloured layers, painted
    /// together; a later layer wins where layers overlap. Empty clears.
    HighlightLayers(Vec<ModelHighlightLayer>),
    /// Replace every mesh's display: entry `i` is mesh `i`'s, meshes past
    /// the end take [`ModelMeshDisplay::default`]. Empty restores them all.
    Display(Vec<ModelMeshDisplay>),
    /// New logical size, in the model edge range.
    Resize {
        width: u32,
        height: u32,
    },
    /// Keep the last picture; stop interaction and further requests.
    Freeze,
}

/// A pick that landed on geometry. `point` is in the original, unrotated
/// OBJ coordinates of mesh `mesh`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelHit {
    pub mesh: u16,
    pub face: u32,
    pub barycentric: [f64; 3],
    pub point: [f64; 3],
}

/// What the renderer reports about one model (design §3, §6.2).
#[derive(Debug, Clone, PartialEq)]
pub enum ModelEvent {
    /// Loaded and uploaded; triangle counts per mesh, in mesh order.
    Ready { triangles: Vec<u32> },
    /// Load, digest, parse, budget or GPU failure. Terminal.
    Failed { error: String },
    /// Non-fatal. `req` names the request this settles (a rejection or an
    /// invalid highlight), `None` when it settles nothing.
    Error { req: Option<u64>, error: String },
    /// A renderer-originated camera change settled (orbit or wheel).
    View { view: ModelView, rev: u64 },
    /// The readiness fence, reported level-triggered (design §6.2).
    Readiness { current: bool, rev: u64, req: u64 },
    /// A click resolved against the picture presented where it landed.
    Pick {
        hit: Option<ModelHit>,
        view: ModelView,
        rev: u64,
        req: u64,
    },
}

impl ModelEvent {
    /// The Lisp event type symbol name.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Ready { .. } => "ready",
            Self::Failed { .. } => "failed",
            Self::Error { .. } => "error",
            Self::View { .. } => "view",
            Self::Readiness { .. } => "readiness",
            Self::Pick { .. } => "pick",
        }
    }
}

#[cfg(test)]
mod geometry_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orbit_wraps_without_clamping() {
        let v = ModelView::new(0.0, -90.0, 1.1);
        let o = v.orbited(-2.0, 4.0);
        assert_eq!(o.yaw, 359.0);
        assert_eq!(o.pitch, 272.0);
        assert_eq!(o.zoom, 1.1);
    }

    #[test]
    fn zoom_steps_and_clamps() {
        let v = ModelView::default();
        assert!((v.zoomed(1).zoom - 1.1).abs() < 1e-12);
        assert!((v.zoomed(-2).zoom - 1.0 / 1.21).abs() < 1e-12);
        assert_eq!(v.zoomed(100).zoom, 64.0);
        assert_eq!(v.zoomed(-100).zoom, 0.1);
    }

    #[test]
    fn zoom_range_and_target_validation() {
        assert!(ModelView::new(0.0, 0.0, 0.1).validated().is_ok());
        assert!(ModelView::new(0.0, 0.0, 64.0).validated().is_ok());
        assert!(ModelView::new(0.0, 0.0, 0.09).validated().is_err());
        assert!(ModelView::new(0.0, 0.0, 64.1).validated().is_err());
        let aimed = |target| ModelView {
            target,
            ..ModelView::default()
        };
        assert!(aimed([2.0, -2.0, 0.5]).validated().is_ok());
        assert!(aimed([2.1, 0.0, 0.0]).validated().is_err());
        assert!(aimed([f64::NAN, 0.0, 0.0]).validated().is_err());
        // A view from before panning is a view of the centre.
        let centre = ModelView {
            target: [0.0; 3],
            ..ModelView::new(1.0, 2.0, 3.0)
        };
        assert_eq!(ModelView::new(1.0, 2.0, 3.0), centre);
        assert_eq!(ModelView::default(), ModelView { zoom: 1.0, ..centre }.orbited(-2.0, -4.0));
    }

    #[test]
    fn pan_follows_the_pointer_in_the_camera_plane() {
        // Looking down -z (yaw 0, pitch 0): a drag right moves the target
        // left, a drag down moves it up, so the model follows the pointer.
        let v = ModelView::new(0.0, 0.0, 1.0);
        let p = v.panned(40.0, 20.0, 100.0);
        let k = 2.0 / (100.0 * 0.8);
        assert!((p.target[0] + 40.0 * k).abs() < 1e-12, "{:?}", p.target);
        assert!((p.target[1] - 20.0 * k).abs() < 1e-12, "{:?}", p.target);
        assert!(p.target[2].abs() < 1e-12);
        // A point under the pointer stays under it: its camera xy moves by
        // exactly the drag, in clip units of the unit sphere.
        let before = v.camera_point([0.3, 0.2, 0.1]);
        let after = p.camera_point([0.3, 0.2, 0.1]);
        assert!((after[0] - before[0] - 40.0 * k).abs() < 1e-12);
        assert!((after[1] - before[1] + 20.0 * k).abs() < 1e-12);
        // Turned half round, screen right is world -x.
        let turned = ModelView::new(180.0, 0.0, 1.0).panned(40.0, 0.0, 100.0);
        assert!((turned.target[0] - 40.0 * k).abs() < 1e-9, "{:?}", turned.target);
        // Zoomed in, the same drag moves the target less; and it clamps.
        let close = ModelView::new(0.0, 0.0, 8.0).panned(40.0, 0.0, 100.0);
        assert!((close.target[0] * 8.0 + 40.0 * k).abs() < 1e-12);
        let far = v.panned(-1e6, 0.0, 100.0);
        assert_eq!(far, ModelView { target: [MODEL_MAX_TARGET, 0.0, 0.0], ..v });
    }

    #[test]
    fn target_validation() {
        let point = |b: [f64; 3], r: f64| ModelTarget::Point {
            mesh: 0,
            face: 0,
            barycentric: b,
            tolerance: r,
        };
        assert!(point([0.2, 0.3, 0.5], 1.0).validated().is_ok());
        assert!(point([0.2, 0.3, 0.6], 1.0).validated().is_err());
        assert!(point([-0.1, 0.6, 0.5], 1.0).validated().is_err());
        assert!(point([0.2, 0.3, 0.5], 0.0).validated().is_err());
        let region = |faces: Vec<u32>| ModelTarget::Region { mesh: 1, faces };
        assert!(region(vec![3, 1]).validated().is_ok());
        assert!(region(vec![]).validated().is_err());
        assert!(region(vec![1, 1]).validated().is_err());
    }

    #[test]
    fn highlight_layer_validation_checks_colour_and_target() {
        let layer = |target, color| ModelHighlightLayer { target, color };
        let object = ModelTarget::Object { mesh: 2 };
        assert!(layer(object.clone(), [0.0, 0.5, 1.0]).validated().is_ok());
        assert!(layer(object.clone(), [0.0, 1.5, 1.0]).validated().is_err());
        assert!(layer(object, [f32::NAN, 0.0, 0.0]).validated().is_err());
        let empty = ModelTarget::Region {
            mesh: 0,
            faces: vec![],
        };
        assert!(layer(empty, [0.0, 1.0, 0.0]).validated().is_err());
    }
}

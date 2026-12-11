//! Per-mesh display state of a native model: how each mesh is drawn
//! (its colour, whether it is solid, a translucent ghost or hidden) and
//! whether a click may land on it. Plain data that Lisp sets and the
//! renderer reads; it never changes the geometry or what a mesh is called.

/// canvas-3d's bone colour (`render.py`), every mesh's default.
pub const MODEL_BONE_RGB: [f32; 3] = [0.92, 0.77, 0.59];
/// Opacity of a ghost whose request names no alpha.
pub const MODEL_GHOST_ALPHA: f32 = 0.25;

/// How a mesh is drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ModelMeshMode {
    /// Solid, depth-tested and depth-writing.
    #[default]
    Visible,
    /// Translucent at its alpha, drawn after every solid mesh without
    /// writing depth, so what it covers shows through it.
    Ghost,
    /// Not drawn and never picked.
    Hidden,
}

/// One mesh's display: sRGB colour and alpha in 0..=1 (alpha matters
/// only to a ghost), its mode, and whether a click may land on it. An
/// unpickable mesh lets a click through to what lies behind it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelMeshDisplay {
    pub rgba: [f32; 4],
    pub mode: ModelMeshMode,
    pub pickable: bool,
}

impl Default for ModelMeshDisplay {
    fn default() -> Self {
        let [r, g, b] = MODEL_BONE_RGB;
        Self {
            rgba: [r, g, b, 1.0],
            mode: ModelMeshMode::Visible,
            pickable: true,
        }
    }
}

impl ModelMeshDisplay {
    /// A display in `mode`, coloured `rgb` (default bone) at `alpha`
    /// (default opaque, or [`MODEL_GHOST_ALPHA`] for a ghost).
    #[must_use]
    pub fn new(mode: ModelMeshMode, pickable: bool, rgb: Option<[f32; 3]>, alpha: Option<f32>) -> Self {
        let [r, g, b] = rgb.unwrap_or(MODEL_BONE_RGB);
        let default_alpha = if mode == ModelMeshMode::Ghost {
            MODEL_GHOST_ALPHA
        } else {
            1.0
        };
        Self {
            rgba: [r, g, b, alpha.unwrap_or(default_alpha)],
            mode,
            pickable,
        }
    }

    /// Check every colour component is finite and in 0..=1.
    ///
    /// # Errors
    /// A message naming the colour when a component is not.
    pub fn validated(self) -> Result<Self, String> {
        if self
            .rgba
            .iter()
            .all(|c| c.is_finite() && (0.0..=1.0).contains(c))
        {
            Ok(self)
        } else {
            Err("mesh display colour needs four components in 0..1".to_owned())
        }
    }

    /// Whether a click may land on this mesh: pickable and not hidden.
    #[must_use]
    pub fn picks(&self) -> bool {
        self.pickable && self.mode != ModelMeshMode::Hidden
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_solid_pickable_bone() {
        let d = ModelMeshDisplay::default();
        assert_eq!(d.rgba.map(f32::to_bits), [0.92f32, 0.77, 0.59, 1.0].map(f32::to_bits));
        assert_eq!(d.mode, ModelMeshMode::Visible);
        assert!(d.picks());
        assert_eq!(ModelMeshDisplay::new(ModelMeshMode::Visible, true, None, None), d);
    }

    #[test]
    fn ghosts_default_translucent_and_hidden_never_picks() {
        let ghost = ModelMeshDisplay::new(ModelMeshMode::Ghost, false, Some([0.0, 0.5, 1.0]), None);
        assert_eq!(ghost.rgba.map(f32::to_bits), [0.0, 0.5, 1.0, MODEL_GHOST_ALPHA].map(f32::to_bits));
        assert!(!ghost.picks());
        assert!(!ModelMeshDisplay::new(ModelMeshMode::Hidden, true, None, None).picks());
        let opaque_ghost = ModelMeshDisplay::new(ModelMeshMode::Ghost, true, None, Some(0.6));
        assert_eq!(opaque_ghost.rgba[3].to_bits(), 0.6f32.to_bits());
        assert!(opaque_ghost.picks());
    }

    #[test]
    fn colours_outside_the_unit_range_are_refused() {
        let with = |rgba| ModelMeshDisplay {
            rgba,
            ..ModelMeshDisplay::default()
        };
        assert!(with([0.0, 0.0, 0.0, 0.0]).validated().is_ok());
        assert!(with([1.1, 0.0, 0.0, 1.0]).validated().is_err());
        assert!(with([0.0, f32::NAN, 0.0, 1.0]).validated().is_err());
        assert!(with([0.0, 0.0, 0.0, -0.1]).validated().is_err());
    }
}

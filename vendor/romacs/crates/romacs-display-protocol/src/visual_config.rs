//! Complete user-facing visual configuration snapshot.

/// How the cursor is drawn (`CursorLookStyle`), with its light: a glow
/// GLOW_REACH pixels around the selected cursor at GLOW_OPACITY, and an
/// unselected or unfocused cursor at GHOST_OPACITY.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CursorLookConfig {
    pub style: crate::CursorLookStyle,
    pub glow_reach: f32,
    pub glow_opacity: f32,
    pub ghost_opacity: f32,
}

impl Default for CursorLookConfig {
    fn default() -> Self {
        Self {
            style: crate::CursorLookStyle::Soft,
            glow_reach: 6.0,
            glow_opacity: 0.35,
            ghost_opacity: 0.35,
        }
    }
}

/// Motion preference published when the Lisp options change.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MotionConfig {
    pub reduced: bool,
}

/// Desired visual configuration owned by the evaluator and published as one
/// snapshot to the render thread.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VisualConfig {
    #[serde(default)]
    pub cursor_look: CursorLookConfig,
    #[serde(default)]
    pub motion: MotionConfig,
}

// The behavioural slots publish their schema too. Hand-written rather than
// macro-declared because their defaults differ per instance, but a widget needs
// the same description of them either way.
crate::effect_schema!(CursorLookConfig {
    style: crate::CursorLookStyle,
    glow_reach: f32,
    glow_opacity: f32,
    ghost_opacity: f32,
});
crate::effect_schema!(MotionConfig { reduced: bool });

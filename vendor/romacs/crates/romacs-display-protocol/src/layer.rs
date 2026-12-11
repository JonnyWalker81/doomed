//! How a child frame shown as a Romacs layer looks: its corners, light and
//! selection band.
//!
//! A layer is drawn whole, in place and opaque from its first frame. The
//! host's only motion for one is its glow rising to this look's opacity as
//! the layer appears (`render_thread/child_frames.rs` in
//! romacs-display-runtime).

/// One child frame shown as a Romacs layer: where its selection is, and how
/// it looks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Layer {
    /// The band its selection highlight paints, in the frame's own
    /// coordinates, when it shows one.
    pub selection: Option<SelectionBand>,
    /// Its corners' radius in logical pixels; zero is square.
    pub radius: f32,
    /// The colour it glows in, outside its edge (graphics.md's "light,
    /// not chrome": a raised layer glows, it is not outlined).
    pub glow: Option<crate::Color>,
    /// How far its glow reaches, in logical pixels, and how opaque it is.
    pub glow_light: [f32; 2],
    /// The soft shadow it casts onto what lies beneath, when it casts one:
    /// its reach and drop in logical pixels, and its opacity.
    pub shadow: Option<[f32; 3]>,
    /// A 1px hairline round its edge in this colour, glowing or not (an
    /// error toast's, which must read apart from an ordinary one).
    pub outline: Option<crate::Color>,
}

/// A layer's selection highlight: the rounded row band it paints in COLOR
/// under the row's text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectionBand {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub radius: f32,
    pub color: crate::Color,
}

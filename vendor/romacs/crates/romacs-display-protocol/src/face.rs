//! Face (text styling) types.

use crate::geometry::{DeviceScale, LogicalPixels};
use crate::types::{Color, FaceId};
use bitflags::bitflags;
use num_enum::{IntoPrimitive, TryFromPrimitive};

/// The realized face table a frame presentation carries, keyed by face id.
///
/// Every consumer joins glyphs to styling through this one map, so it is named
/// once here rather than respelled at each boundary.  The hasher is `Fx`, not
/// the default SipHash: the keys are engine-minted dense ids, never
/// attacker-supplied, and redisplay probes this table once per glyph.
pub type FrameFaceMap = rustc_hash::FxHashMap<FaceId, Face>;

bitflags! {
    /// Face attributes flags
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct FaceAttributes: u32 {
        const BOLD = 1 << 0;
        const ITALIC = 1 << 1;
        const UNDERLINE = 1 << 2;
        const OVERLINE = 1 << 3;
        const STRIKE_THROUGH = 1 << 4;
        const INVERSE = 1 << 5;
        const BOX = 1 << 6;
    }
}

// Serialize as the raw u32 bit pattern: stable, lossless, and a plain
// integer in snapshot JSON (bitflags' own serde feature would emit the
// "BOLD | ITALIC" string form, which is noisier for machine consumers).
impl serde::Serialize for FaceAttributes {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(self.bits())
    }
}

impl<'de> serde::Deserialize<'de> for FaceAttributes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(FaceAttributes::from_bits_retain(u32::deserialize(
            deserializer,
        )?))
    }
}

/// Underline style.
///
/// The numeric values match GNU Emacs `enum face_underline_type` and the
/// `Smulx` terminfo underline style parameter.
#[repr(u8)]
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    IntoPrimitive,
    TryFromPrimitive,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum UnderlineStyle {
    #[default]
    None = 0,
    Line = 1,
    Double = 2,
    Wave = 3,
    Dotted = 4,
    Dashed = 5,
}

/// A non-font face feature whose availability is owned by a graphical
/// renderer.
///
/// This crosses the evaluator/host/renderer boundary as a closed enum so each
/// renderer must handle new feature variants explicitly at compile time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicalFaceAttribute {
    Foreground,
    Background,
    DistantForeground,
    Stipple,
    Underline(UnderlineStyle),
    Overline,
    StrikeThrough,
    Box,
    InverseVideo,
    Extend,
}

impl UnderlineStyle {
    pub fn from_gnu_code(code: u8) -> Option<Self> {
        Self::try_from(code).ok()
    }

    pub fn gnu_code(self) -> u8 {
        self.into()
    }
}

/// Fully realized vertical placement policy for an underline.
///
/// Keeping this as an enum prevents GNU's descent-line request from being
/// collapsed into the font's ordinary baseline-relative metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum UnderlinePosition {
    /// Offset from the glyph baseline, supplied by the realized font.
    FontMetric { offset_from_baseline: i32 },
    /// Place the underline at the bottom of the glyph row, inset upward.
    DescentLine { pixels_above: u32 },
}

impl Default for UnderlinePosition {
    fn default() -> Self {
        Self::FontMetric {
            offset_from_baseline: 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnderlineGeometry {
    pub top_y: f32,
    pub thickness: f32,
}

impl UnderlinePosition {
    /// Resolve GNU's underline placement and clipping rules for one glyph row.
    pub fn resolve(
        self,
        row_top: f32,
        row_height: f32,
        baseline: f32,
        requested_thickness: f32,
    ) -> UnderlineGeometry {
        let row_height = row_height.max(1.0);
        let row_bottom = row_top + row_height;
        let mut thickness = requested_thickness.max(1.0);
        let offset = match self {
            Self::FontMetric {
                offset_from_baseline,
            } => offset_from_baseline.max(1) as f32,
            Self::DescentLine { pixels_above } => {
                row_height - thickness - (baseline - row_top) - pixels_above as f32
            }
        };
        let mut top_y = baseline + offset;

        // GNU xterm.c keeps decorations inside the current glyph string.
        if row_bottom <= top_y {
            top_y = (row_bottom - 1.0).max(row_top);
        }
        if row_bottom < top_y + thickness {
            thickness = (row_bottom - top_y).max(0.0);
        }

        UnderlineGeometry { top_y, thickness }
    }
}

/// Box type for face
#[repr(u8)]
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    IntoPrimitive,
    TryFromPrimitive,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum BoxType {
    #[default]
    None = 0,
    Line = 1,
    Raised3D = 2,
    Sunken3D = 3,
}

/// Compact participation and vertical-side ownership for one glyph box run.
///
/// GNU stores these as `left_box_line_p` and `right_box_line_p` on every
/// glyph.  Top and bottom are not optional: a boxed face always paints those
/// horizontal edges, including across an `:extend` end-of-line stretch.  This
/// `Unboxed` is distinct from boxed `Neither`: an interior glyph owns no
/// terminal side but still participates in the run. Keeping both facts in one
/// byte preserves the hot `Glyph` layout while preventing bidi from guessing
/// membership from face identity or edge bits.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum BoxVerticalEdges {
    Unboxed,
    Neither,
    Left,
    Right,
    #[default]
    Both,
}

impl BoxVerticalEdges {
    pub const fn from_ownership(left: bool, right: bool) -> Self {
        match (left, right) {
            (false, false) => Self::Neither,
            (true, false) => Self::Left,
            (false, true) => Self::Right,
            (true, true) => Self::Both,
        }
    }

    pub const fn owns_left(self) -> bool {
        matches!(self, Self::Left | Self::Both)
    }

    pub const fn owns_right(self) -> bool {
        matches!(self, Self::Right | Self::Both)
    }

    /// Merge adjacent glyph contributions into one run: only the first
    /// contribution can own the run's left side and only the last can own its
    /// right side.
    pub const fn merged_with(self, last: Self) -> Self {
        if matches!(self, Self::Unboxed) && matches!(last, Self::Unboxed) {
            Self::Unboxed
        } else {
            Self::from_ownership(self.owns_left(), last.owns_right())
        }
    }
}

impl BoxType {
    pub fn from_gnu_code(code: u8) -> Option<Self> {
        Self::try_from(code).ok()
    }

    pub fn gnu_code(self) -> u8 {
        self.into()
    }
}

/// GNU Emacs scalar `:box :line-width` semantics.
///
/// The magnitude is the painted border thickness in device pixels. A positive
/// value expands the glyph row vertically; a negative value paints the top and
/// bottom edges inside the existing row. GNU uses the absolute magnitude for
/// the left and right edges in both cases
/// (`struct face::box_{vertical,horizontal}_line_width`).
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct BoxLineWidth(i32);

/// Logical geometry derived from a GNU `:box :line-width` for one surface.
///
/// GNU stores box widths as device pixels, while Romacs layout and WGPU
/// vertices use logical pixels. Keeping the conversion behind this type makes
/// it impossible for those consumers to use the raw GNU magnitude without
/// naming the device scale that gives it meaning.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxLineGeometry {
    paint_thickness: LogicalPixels,
}

impl BoxLineGeometry {
    #[must_use]
    pub const fn paint_thickness(self) -> LogicalPixels {
        self.paint_thickness
    }
}

impl BoxLineWidth {
    pub const fn from_gnu(value: i32) -> Self {
        Self(value)
    }

    pub const fn is_visible(self) -> bool {
        self.0 != 0
    }

    /// Resolve this GNU device-pixel width into logical layout/render geometry.
    #[must_use]
    pub fn logical_geometry(self, device_scale: DeviceScale) -> BoxLineGeometry {
        let paint_thickness = self.0.unsigned_abs() as f32 / device_scale.get();
        BoxLineGeometry {
            paint_thickness: LogicalPixels::new(paint_thickness)
                .expect("a finite box width divided by a valid scale stays finite"),
        }
    }
}

impl From<i32> for BoxLineWidth {
    fn from(value: i32) -> Self {
        Self::from_gnu(value)
    }
}

/// Fancy box border style — a Romacs extension to GNU's box faces.
///
/// The numeric codes are the wire values used by the C-side
/// `fill_face_data()` (`FaceDataFFI::box_border_style`) and by the
/// GPU border shader's style id.
#[repr(u32)]
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    IntoPrimitive,
    TryFromPrimitive,
    serde::Serialize,
    serde::Deserialize,
)]
#[non_exhaustive]
pub enum BoxBorderStyle {
    #[default]
    Solid = 0,
    Rainbow = 1,
    AnimatedRainbow = 2,
    Gradient = 3,
    Glow = 4,
    Neon = 5,
    Dashed = 6,
    Comet = 7,
    Iridescent = 8,
    Fire = 9,
    Heartbeat = 10,
}

impl BoxBorderStyle {
    pub fn from_gnu_code(code: u32) -> Option<Self> {
        Self::try_from(code).ok()
    }

    pub fn gnu_code(self) -> u32 {
        self.into()
    }

    /// True for any animated/fancy style (everything except plain solid).
    pub fn is_fancy(self) -> bool {
        self != Self::Solid
    }
}

/// One past the last GNU basic face id; dynamic face ids start here.
pub(crate) const FIRST_DYNAMIC_FACE_ID: u32 = 20;

impl FaceId {
    /// The default face's slot in every frame's face table.
    #[must_use]
    pub const fn of_default() -> Self {
        FaceId::new(0)
    }
}

/// A face defines text styling (colors, font, decorations)
#[repr(C)]
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Face {
    /// Face ID
    pub id: FaceId,

    /// Foreground color
    pub foreground: Color,

    /// Background color
    pub background: Color,

    /// Underline color (if different from foreground)
    pub underline_color: Option<Color>,

    /// Overline color
    pub overline_color: Option<Color>,

    /// Strike-through color
    pub strike_through_color: Option<Color>,

    /// Box color
    pub box_color: Option<Color>,

    /// Font family name
    pub font_family: String,

    /// Font size in points (1/72 inch)
    pub font_size: f32,

    /// Font weight (400 = normal, 700 = bold)
    pub font_weight: u16,

    /// Attribute flags
    pub attributes: FaceAttributes,

    /// Underline style
    pub underline_style: UnderlineStyle,

    /// Box type
    pub box_type: BoxType,

    /// GNU scalar box line width, including inside/outside sign semantics.
    pub box_line_width: BoxLineWidth,

    /// The left and right edges' width where `:line-width (VWIDTH . HWIDTH)'
    /// gives them their own (`face->box_vertical_line_width'); else
    /// `box_line_width''s magnitude.
    pub box_vertical_line_width: Option<BoxLineWidth>,

    /// Box corner radius (0 = sharp corners)
    pub box_corner_radius: i32,

    /// Fancy border style; see [`BoxBorderStyle`].
    pub box_border_style: BoxBorderStyle,

    /// Animation speed multiplier for fancy border effects (default 1.0)
    pub box_border_speed: f32,

    /// Secondary box color (for gradient, neon, etc.)
    pub box_color2: Option<Color>,

    /// Absolute path to the resolved font file (from Fontconfig), if available.
    /// Used to pre-load the exact font file into cosmic-text's fontdb.
    pub font_file_path: Option<String>,

    /// Font metrics from Emacs's realized font
    /// Font ascent (FONT_BASE) in pixels
    pub font_ascent: i32,
    /// Font descent (FONT_DESCENT) in pixels
    pub font_descent: i32,
    /// Underline position below baseline (font->underline_position).
    ///
    /// This legacy scalar remains in the stable `#[repr(C)]` prefix. New code
    /// uses [`Self::underline_placement`] so descent-line placement cannot be
    /// confused with a font metric.
    pub underline_position: i32,
    /// Underline thickness (font->underline_thickness)
    pub underline_thickness: i32,

    /// Optional GPU-rendered gradient background.
    /// If present, this overrides the solid `background` color during rendering.
    /// GPU fragment shader evaluates the gradient per-pixel with no CPU overhead.
    pub background_gradient: Option<Box<crate::gradient::Gradient>>,

    /// Lisp face name this realized face came from (e.g.
    /// "font-lock-keyword-face"), when known. `None` for anonymous faces
    /// realized from raw attribute plists.
    pub lisp_name: Option<String>,

    /// The face's primary resolved font, referencing the frame's resolved
    /// font table (`FrameGlyphBuffer::fonts`). When present, the
    /// renderer must rasterize with exactly this font instead of re-running
    /// semantic selection from `font_family`/`font_weight`/attributes.
    pub default_resolved_font_id: Option<crate::font::ResolvedFontId>,

    /// Stipple bitmap painted as the glyph background (GNU `face->stipple`).
    /// When present the renderer tiles this XBM pattern over the glyph's
    /// background rect, painting 1-bits in the face foreground over the solid
    /// background (`highlight-indent-guides`/`indent-bars` rely on this).
    /// Boxed to keep `Face` small, matching `background_gradient`.
    #[serde(default)]
    pub stipple: Option<Box<crate::frame_glyphs::StipplePattern>>,

    /// Typed GNU-compatible vertical placement policy.
    #[serde(default)]
    pub underline_placement: UnderlinePosition,
}

impl Default for Face {
    fn default() -> Self {
        Self {
            id: FaceId::new(0),
            foreground: Color::WHITE,
            background: Color::BLACK,
            underline_color: None,
            overline_color: None,
            strike_through_color: None,
            box_color: None,
            font_family: "monospace".to_string(),
            font_size: 10.0,
            font_weight: 400,
            attributes: FaceAttributes::empty(),
            underline_style: UnderlineStyle::None,
            box_type: BoxType::None,
            box_line_width: BoxLineWidth::default(),
            box_vertical_line_width: None,
            box_corner_radius: 0,
            box_border_style: BoxBorderStyle::Solid,
            box_border_speed: 1.0,
            box_color2: None,
            font_file_path: None,
            font_ascent: 0,
            font_descent: 0,
            underline_position: 1,
            underline_thickness: 1,
            background_gradient: None,
            lisp_name: None,
            default_resolved_font_id: None,
            stipple: None,
            underline_placement: UnderlinePosition::default(),
        }
    }
}

impl Face {
    /// Create a new face with default values
    pub fn new(id: FaceId) -> Self {
        Self {
            id,
            ..Default::default()
        }
    }

    /// Check if face has underline
    pub fn has_underline(&self) -> bool {
        self.underline_style != UnderlineStyle::None
    }
}

#[cfg(test)]
mod tests;

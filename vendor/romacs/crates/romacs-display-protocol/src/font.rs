//! Resolved font identity types.
//!
//! Semantic font selection (family alias resolution, fontset fallback,
//! weight/slant substitution, per-char coverage) happens on the
//! evaluator/layout side. The render thread receives an exact, already
//! resolved font identity and only rasterizes. See
//! `docs/plans/2026-07-05-font-realization-render-boundary-design.md`.

use crate::face::FrameFaceMap;
use crate::types::FaceId;
use rustc_hash::FxHashMap as HashMap;

mod asset;
mod identity;

pub use asset::*;
pub use identity::*;

/// Font slant as carried across the display protocol.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum FontSlantKind {
    #[default]
    Normal,
    Italic,
    Oblique,
}

/// Positive finite logical-pixel advance for one realized fixed font cell.
///
/// Store the IEEE bits so this protocol value remains `Eq + Hash` while its
/// only constructor and deserializer reject NaN, infinity, zero, and negative
/// geometry.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontAdvancePx(u32);

impl FontAdvancePx {
    pub fn new(value: f32) -> Option<Self> {
        (value.is_finite() && value > 0.0).then(|| Self(value.to_bits()))
    }

    #[must_use]
    pub fn get(self) -> f32 {
        f32::from_bits(self.0)
    }
}

impl serde::Serialize for FontAdvancePx {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_f32(self.get())
    }
}

impl<'de> serde::Deserialize<'de> for FontAdvancePx {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = <f32 as serde::Deserialize>::deserialize(deserializer)?;
        Self::new(value).ok_or_else(|| {
            serde::de::Error::custom("font advance must be finite and greater than zero")
        })
    }
}

/// Horizontal-advance contract for one exact realized font.
///
/// Proportional fonts retain each glyph's own advance. Fixed-cell bitmap
/// fonts reserve exactly one cell; monospace outline fonts may contain wide
/// CJK characters, ligatures, and zero-width marks. Their glyph advances must
/// retain those distinctions. Layout publishes the policy once for rendering.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum ResolvedFontAdvance {
    #[default]
    PerGlyph,
    FixedCell(FontAdvancePx),
    /// GNU macfont: preserve glyph widths and align integral multi-cell glyphs.
    MonospaceCells(FontAdvancePx),
}

impl ResolvedFontAdvance {
    #[must_use]
    pub fn monospace_cells(advance_px: f32) -> Self {
        FontAdvancePx::new(advance_px)
            .map(Self::MonospaceCells)
            .unwrap_or(Self::PerGlyph)
    }

    #[must_use]
    pub fn resolve(self, measured_advance_px: f32) -> f32 {
        match self {
            Self::PerGlyph => measured_advance_px,
            Self::FixedCell(advance_px) => advance_px.get(),
            Self::MonospaceCells(cell) => {
                let multiplier = (measured_advance_px / cell.get()).round();
                // GNU macfont_monospace_width_multiplier checks the rounded
                // per-cell advance, rather than assuming every glyph is one
                // cell or inferring a width from its Unicode character.
                if multiplier > 1.0 && (measured_advance_px / multiplier).round() == cell.get() {
                    multiplier * cell.get()
                } else {
                    measured_advance_px.round()
                }
            }
        }
    }

    #[must_use]
    pub fn cell_advance_px(self) -> Option<f32> {
        match self {
            Self::PerGlyph => None,
            Self::FixedCell(advance_px) | Self::MonospaceCells(advance_px) => {
                Some(advance_px.get())
            }
        }
    }
}

/// The resolver's canonical answer for one concrete font instance.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResolvedFont {
    pub id: ResolvedFontId,
    pub identity: ResolvedFontIdentity,
    pub replay: FontReplay,
    /// Family name as realized (selector semantics, not file metadata).
    pub family: String,
    pub full_name: Option<String>,
    pub postscript_name: Option<String>,
    /// CSS weight (400 = normal, 700 = bold).
    pub weight: u16,
    pub slant: FontSlantKind,
    /// OS/2 usWidthClass-style stretch number (5 = normal).
    pub width: u16,
    pub pixel_size: f32,
    pub ascent_px: f32,
    pub descent_px: f32,
    /// GNU `font->space_width`: also the advance used when an ASCII glyph is
    /// unavailable in this primary font.
    #[serde(default)]
    pub space_advance_px: f32,
    /// The per-glyph, bitmap cell, or multi-cell outline advance contract.
    #[serde(default)]
    pub glyph_advance: ResolvedFontAdvance,
    /// The font's own underline metrics, as GNU's font driver records them.
    #[serde(default)]
    pub underline: FontUnderline,
}

/// GNU `font->underline_position` (pixels below the baseline; negative when
/// the font gives none) and `font->underline_thickness` (0 when none), for
/// the underline xterm.c draws (`x-use-underline-position-properties').
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FontUnderline {
    pub position: i32,
    pub thickness: i32,
}

impl Default for FontUnderline {
    fn default() -> Self {
        Self {
            position: -1,
            thickness: 0,
        }
    }
}

impl FontUnderline {
    /// A scalable font's metrics, POSITION and THICKNESS already in pixels:
    /// ftcrfont_open raises a line thicker than 2 pixels by half its
    /// thickness.
    pub fn scaled(position: i32, thickness: i32) -> Self {
        Self {
            position: if thickness > 2 {
                position - thickness / 2
            } else {
                position
            },
            thickness,
        }
    }
}

/// Resolved font table carried by frame state, keyed by [`ResolvedFontId`].
pub type ResolvedFontTable = HashMap<ResolvedFontId, ResolvedFont>;

/// Backend-neutral glyph index in one exact [`ResolvedFont`].
///
/// FreeType exposes the full unsigned 32-bit glyph-index domain. Keeping that
/// domain in the display protocol prevents fixed bitmap fonts from being
/// truncated merely because Swash currently uses 16-bit indices.
#[repr(transparent)]
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct ResolvedGlyphId(u32);

impl ResolvedGlyphId {
    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    pub const fn as_u16(self) -> Option<u16> {
        if self.0 <= u16::MAX as u32 {
            Some(self.0 as u16)
        } else {
            None
        }
    }
}

impl From<u16> for ResolvedGlyphId {
    fn from(value: u16) -> Self {
        Self(u32::from(value))
    }
}

/// One shaped glyph past semantic selection and shaping: the renderable
/// unit. Positions/advances are logical (scale 1.0) pixels; the renderer
/// applies its own scale factor.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResolvedGlyph {
    /// Font this glyph id belongs to, in the frame's font table.
    pub resolved_font_id: ResolvedFontId,
    /// Glyph index within that font.
    pub glyph_id: ResolvedGlyphId,
    /// Pen x offset within the cluster/run.
    pub x: f32,
    /// Pen y offset (baseline-relative).
    pub y: f32,
    /// Horizontal advance.
    pub x_advance: f32,
    /// Source-text byte range (cluster) this glyph covers.
    pub cluster_start: u32,
    pub cluster_end: u32,
}

/// Per-frame shaped composed-cluster table: `face_id → cluster text →
/// shaped glyphs`.
///
/// For grapheme clusters the layout side shapes (emoji ZWJ sequences,
/// combining marks, contextual scripts emitted as composite glyphs),
/// this publishes the exact shaped output — glyph ids in exact fonts — so
/// the render thread rasterizes those glyphs instead of re-shaping the
/// cluster text and risking a different font or cluster segmentation.
pub type ShapedClusterTable = HashMap<FaceId, HashMap<Box<str>, Vec<ResolvedGlyph>>>;

/// Exact layout answer for one visible scalar under one face.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResolvedCharGlyph {
    pub resolved_font_id: ResolvedFontId,
    pub glyph_id: ResolvedGlyphId,
    /// Logical horizontal advance measured from the same opened font.
    pub advance_px: f32,
}

/// Per-frame character glyph table: `face_id → scalar → exact font/glyph`.
///
/// This is the layout side's projection of GNU's realized face/fontset lookup
/// for characters actually on screen. Both primary and fallback characters
/// carry the exact glyph index, so rendering performs neither font selection
/// nor a second charmap lookup.
pub type CharFontTable = HashMap<FaceId, HashMap<char, ResolvedCharGlyph>>;

/// One coherent, borrowed projection of every font binding needed to draw a
/// frame.
///
/// Keeping the catalog generation and all four lookup tables behind one type
/// makes the render boundary compile-time visible: callers cannot accidentally
/// install a new face table while retaining an old generation or fallback
/// table. The wire representation remains the individual fields on
/// `FrameGlyphBuffer`; this is the typed view used once that snapshot is in
/// memory.
#[derive(Clone, Copy, Debug)]
pub struct FrameFontBindings<'a> {
    pub catalog_generation: FontCatalogGeneration,
    pub faces: &'a FrameFaceMap,
    pub fonts: &'a ResolvedFontTable,
    pub char_fonts: &'a CharFontTable,
    pub shaped_clusters: &'a ShapedClusterTable,
}

#[cfg(test)]
mod tests;

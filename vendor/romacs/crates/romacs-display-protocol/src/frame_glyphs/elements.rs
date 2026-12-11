//! Auxiliary per-frame display elements: cursors, bitmaps, panes, and chrome fills.

use super::{FrameGlyph, GlyphRowRole};
use crate::cursor::CursorStyle;
use crate::types::{Color, DisplayWindowId, Point, Rect};

/// Unified per-window cursor emitted by layout.
///
/// Exactly one entry per window exists in `FrameGlyphBuffer::window_cursors`.
/// The selected window's entry has `active: true`; non-selected windows are
/// decorative. Layout owns the geometry: x/y/width/height is the exact,
/// frame-absolute rect the cursor is drawn at, never re-derived from glyphs.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WindowCursor {
    pub window_id: DisplayWindowId,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub style: CursorStyle,
    pub color: Color,
    /// Foreground for the glyph under a box cursor. Default Color::BLACK for
    /// non-selected/decorative cursors that never invert text.
    pub cursor_fg: Color,
    /// True for the selected window's cursor.
    pub active: bool,
    /// The character the cursor shows on, which its box draws inverse:
    /// layout names it, as the cursor may be clamped off it (a character
    /// partly scrolled out on the left) or share its place with another
    /// (a zero-width mark). None on no character (a line's end, a
    /// stretch, an image).
    pub char_cell: Option<CharCell>,
}

/// The character glyph a cursor shows on: where its cell starts, x
/// frame-absolute and unclipped, how wide it is, and the `byte` its glyph
/// carries (none for a truncation glyph).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CharCell {
    pub x: f32,
    pub width: f32,
    pub byte: Option<u32>,
}

impl WindowCursor {
    /// The draw rect `(x, y, width, height)`.
    #[must_use]
    pub const fn rect(&self) -> (f32, f32, f32, f32) {
        (self.x, self.y, self.width, self.height)
    }

    /// Where the character the box draws inverse may be: its cell's
    /// columns, half a pixel to the left for float rounding and at least
    /// a pixel wide for a zero-width mark, by the cursor's rows. Every
    /// glyph [`Self::covers`] takes overlaps it.
    #[must_use]
    pub fn inverse_bounds(&self) -> Option<Rect> {
        self.char_cell.map(|cell| Rect::new(cell.x - 0.5, self.y, cell.width.max(1.0), self.height))
    }

    /// Whether GLYPH is the buffer character this cursor's box draws
    /// inverse: a body character of its window showing the char cell's
    /// byte, whose x is in the cell's columns (the first of a character's
    /// glyphs) and whose cell holds the box's top edge. The byte tells
    /// apart glyphs sharing a place (a zero-width mark and the character
    /// after it); a gutter digit or band character never is one.
    #[must_use]
    pub fn covers(&self, glyph: &FrameGlyph) -> bool {
        let (Some(cell), Some(bounds), FrameGlyph::Char { window_id, row_role: GlyphRowRole::Text, x, y, height, byte, .. }) =
            (self.char_cell, self.inverse_bounds(), glyph)
        else {
            return false;
        };
        let top = self.y + 0.5;
        *window_id == self.window_id
            && *byte == cell.byte
            && *x >= bounds.x
            && *x < bounds.x + bounds.width
            && top >= *y
            && top < *y + *height
    }
}

/// Which fringe a [`FrameGlyph::FringeBitmap`] belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FringeSide {
    Left,
    Right,
}

/// Resolved fringe-bitmap data embedded once per frame in
/// [`FrameGlyphBuffer::fringe_bitmaps`]. Mirrors the user-bitmap registry on
/// the evaluator; `bits` rows are MSB-aligned `u16` (leftmost column is bit 15).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FringeBitmapData {
    /// One MSB-aligned row per `height`; column `b` of row `r` is set when
    /// `(bits[r] >> (15 - b)) & 1 == 1`.
    pub bits: Vec<u16>,
    /// Pixel columns used (1..=16).
    pub width: u8,
    /// Number of rows.
    pub height: u8,
    /// Repeat period (0 = not periodic).
    pub period: u8,
    /// Vertical alignment within the row: 0 = center, 1 = top, 2 = bottom.
    pub align: u8,
}

/// Stipple pattern: XBM bitmap data for tiled background patterns
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StipplePattern {
    /// Pattern width in pixels
    pub width: u32,
    /// Pattern height in pixels
    pub height: u32,
    /// Raw XBM bits: row-by-row, each row is (width+7)/8 bytes, LSB-first
    pub bits: Vec<u8>,
}

impl StipplePattern {
    /// The standard built-in mono bitmaps `:stipple` accepts by name, matching
    /// the X11 `bitmaps` GNU loads (and compiles in). Portable — no file lookup
    /// — so `:stipple "gray3"` (also `face-default-stipple`'s default) works on
    /// every platform. Bits are XBM: row-major, `(width+7)/8` bytes/row,
    /// LSB-first.
    pub fn builtin(name: &str) -> Option<Self> {
        let (width, height, bits): (u32, u32, &[u8]) = match name {
            "gray" | "gray1" => (2, 2, &[0x01, 0x02]),
            "gray3" => (4, 4, &[0x01, 0x00, 0x04, 0x00]),
            "light_gray" => (4, 2, &[0x08, 0x02]),
            _ => return None,
        };
        Some(Self {
            width,
            height,
            bits: bits.to_vec(),
        })
    }
}

/// A root-frame window drawn as a pane (ledger/divergences VM2-PANE-CHROME),
/// over its glyphs: BOUNDS its box in logical pixels, its corners rounded
/// to RADIUS into the frame background, an EDGE one device pixel wide
/// round it, and its paint blended DIM of the way toward the frame
/// background.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Pane {
    pub bounds: Rect,
    pub radius: f32,
    pub edge: Option<Color>,
    pub dim: f32,
}

/// A rounded background behind a chrome row's text (a pane header's
/// pills, VM2-PANE-HEADER): BOUNDS filled in COLOR with corners of RADIUS,
/// over the row's own backgrounds and under its glyphs; outlined 1 px in
/// BORDER where it has one (a floating header's pill, over any content).
/// An OPAQUE one (a floating header's pill) is painted whole over a
/// translucent frame (`alpha-background`), never as see-through as its
/// background.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RoundedFill {
    pub bounds: Rect,
    pub radius: f32,
    pub color: Color,
    #[serde(default)]
    pub border: Option<Color>,
    #[serde(default)]
    pub opaque: bool,
}

impl RoundedFill {
    /// Whether POINT falls on it as it is drawn, its rounded corners' cutouts
    /// outside (`Rect::contains_rounded`).
    #[must_use]
    pub fn contains(&self, point: Point) -> bool { self.bounds.contains_rounded(point, self.radius) }
}

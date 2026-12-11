//! Cursor visual style shared between layout and renderer.

/// Cursor visual style, carrying backend drawing dimensions.
///
/// Filled and hollow cursors use the owning slot rectangle as-is. Bar/Hbar
/// variants carry the thin dimension (width or height) for rendering within
/// that slot.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum CursorStyle {
    /// Filled box cursor (covers entire character cell).
    FilledBox,
    /// Vertical bar cursor with specified render width in pixels.
    Bar(f32),
    /// Horizontal bar cursor with specified render height in pixels.
    Hbar(f32),
    /// Hollow box cursor.
    Hollow,
}

impl CursorStyle {
    /// Returns true if this is a hollow cursor.
    pub fn is_hollow(&self) -> bool {
        matches!(self, Self::Hollow)
    }

    /// Whether this cursor draws purely as a top layer over unchanged text.
    ///
    /// Bar, Hbar, and Hollow cursors are drawn on top of otherwise-normal
    /// glyphs, so they can be composited over a retained static scene. The
    /// filled box uses inverse video — the glyph under it is redrawn in the
    /// cursor foreground color during the text pass — so it is not separable
    /// from the static scene and must go through a full render.
    pub fn is_clean_top_layer(&self) -> bool {
        !matches!(self, Self::FilledBox)
    }
}

#[cfg(test)]
mod tests;

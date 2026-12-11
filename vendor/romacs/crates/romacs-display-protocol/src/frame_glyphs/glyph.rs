//! Core frame glyph variants and per-glyph geometry/identity accessors.

use super::FringeSide;
use crate::face::{BoxVerticalEdges, UnderlineStyle};
use crate::types::{Color, DisplayWindowId, FaceId, ImageId, Px, Rect, SurfaceId};

/// Semantic role of a glyph row emitted by layout.
///
/// This is authoritative layout metadata used by renderer ordering/clipping.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum GlyphRowRole {
    /// Regular buffer text rows.
    #[default]
    Text,
    /// Tab-line row.
    TabLine,
    /// Header-line row.
    HeaderLine,
    /// Mode-line row.
    ModeLine,
    /// Minibuffer/echo text row.
    Minibuffer,
    /// Frame-level tab-bar row.
    TabBar,
    /// A text row's line-number gutter: drawn with the text, but no
    /// character of the buffer.
    LineNumber,
}

impl GlyphRowRole {
    /// True for UI chrome rows that should render above regular text rows.
    pub fn is_chrome(self) -> bool {
        matches!(
            self,
            Self::TabLine | Self::HeaderLine | Self::ModeLine | Self::TabBar
        )
    }

    /// True for a window's text rows, their line-number gutter included.
    #[must_use]
    pub fn is_text_row(self) -> bool {
        matches!(self, Self::Text | Self::LineNumber)
    }
}

/// Stable identity for one materialized display slot within a frame: the
/// grid cell a glyph occupies, which text animation and retained pictures
/// key glyphs by. A cursor is never placed by it; layout gives each cursor
/// its exact rect ([`WindowCursor`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct DisplaySlotId {
    /// Window that owns the slot.
    pub window_id: DisplayWindowId,
    /// Visual row within the owning window.
    pub row: u32,
    /// Visual column within that row.
    pub col: u16,
}

impl DisplaySlotId {
    pub const ZERO: Self = Self {
        window_id: DisplayWindowId::new(0),
        row: 0,
        col: 0,
    };

    /// Best-effort slot identity for direct pixel-emission paths.
    ///
    /// Matrix-backed layout should populate slot ids from explicit row/column
    /// indices. This helper exists for manual glyph construction in tests and
    /// direct frame-space emission paths that have not been matrix-ified yet.
    pub fn from_pixels(
        window_id: DisplayWindowId,
        x: Px,
        y: Px,
        char_width: Px,
        char_height: Px,
    ) -> Self {
        let row = y.cells_rounded(char_height).get();
        let col = x.cells_rounded(char_width).get().min(u16::MAX as u32) as u16;
        Self {
            window_id,
            row,
            col,
        }
    }
}

impl Default for DisplaySlotId {
    fn default() -> Self {
        Self::ZERO
    }
}

/// Resolved face attributes for one `face_id`, used at draw time by every
/// consumer of [`FrameGlyph::Char`].
///
/// These fields were previously inlined on every character glyph as pure
/// denormalization of the glyph's `face_id`. They are now resolved on demand
/// from the frame face table by [`FrameGlyphBuffer::resolved_face`], keeping
/// the per-glyph payload small.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaterializedFaceData {
    pub fg: Color,
    pub bg: Color,
    pub font_ascent: f32,
    pub font_weight: u16,
    pub italic: bool,
    pub font_size: f32,
    pub underline: UnderlineStyle,
    pub underline_color: Option<Color>,
    pub strike_through: bool,
    pub strike_through_color: Option<Color>,
    pub overline: bool,
    pub overline_color: Option<Color>,
    pub overstrike: bool,
}

/// Which scroll bar, of all the ones a presentation draws.
///
/// A window draws at most one scroll bar per axis, so naming the window and
/// the axis names the bar. Two crates need this vocabulary: the compositor
/// answers "which scroll bar is the pointer over" against the projection that
/// placed the panes, and the renderer recognises the same bar while walking
/// the glyphs. Neither can pass the other a pointer position instead — the
/// glyph rects are in the destination presentation and a pointer position is
/// on the root surface, and while a pane is in motion those are different
/// pixels.
#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq)]
pub struct ScrollBarIdentity {
    window: DisplayWindowId,
    /// Matches `FrameGlyph::ScrollBar::horizontal`; a window's two bars differ
    /// in nothing else.
    horizontal: bool,
}

impl ScrollBarIdentity {
    /// Deliberately the whole surface: this is an identity, and the only thing
    /// anyone does with it is compare it to another one. Accessors for the
    /// window and the axis would be a second way to describe a bar, which is
    /// how the two sides come to disagree.
    #[must_use]
    pub const fn new(window: DisplayWindowId, horizontal: bool) -> Self {
        Self { window, horizontal }
    }
}

/// A single glyph to render
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum FrameGlyph {
    /// Character glyph with text
    Char {
        /// Window identifier this glyph belongs to.
        window_id: DisplayWindowId,
        /// Layout row role for ordering.
        row_role: GlyphRowRole,
        /// Authoritative clip rect in frame coordinates.
        clip_rect: Option<Rect>,
        /// Where the character's own raster may draw, when wider than
        /// `clip_rect`, which still bounds its face paint (background, box,
        /// decorations): ink past the text area into its window's fringe.
        #[serde(default)]
        ink_clip: Option<Rect>,
        /// Stable identity of the covered display slot.
        slot_id: DisplaySlotId,
        /// Bidirectional resolved level for this displayed glyph.
        ///
        /// 0 is the default LTR level; odd values indicate RTL runs.
        bidi_level: u8,
        /// Character to render (base character for single-codepoint glyphs)
        char: char,
        /// Composed text for multi-codepoint grapheme clusters (emoji ZWJ, combining marks).
        /// When Some, the renderer uses this instead of `char` for glyph lookup.
        composed: Option<Box<str>>,
        /// Frame-absolute X position
        x: f32,
        /// Frame-absolute Y position
        y: f32,
        /// Frame-absolute baseline Y position (authoritative from layout)
        baseline: f32,
        /// Glyph width
        width: f32,
        /// Row height
        height: f32,
        /// Font ascent
        ascent: f32,
        /// Face ID for font lookup and all visual face attributes.
        ///
        /// Foreground/background colors, font weight/size, italic, and the
        /// underline/strike-through/overline/overstrike decorations are NOT
        /// stored per glyph; they are resolved from the frame face table by
        /// this id at draw time via [`FrameGlyphBuffer::resolved_face`]. The
        /// build path (`set_face`/`set_face_with_font`) populates
        /// `FrameGlyphBuffer::faces` for every emitted `face_id`, so the
        /// lookup is always valid.
        face_id: FaceId,
        /// Vertical sides of this glyph's box run that GNU layout owns.
        ///
        /// Top and bottom rails are properties of every boxed glyph.  GNU's
        /// `left_box_line_p` / `right_box_line_p` flags independently control
        /// only the two terminal sides.
        box_vertical_edges: BoxVerticalEdges,
        /// The byte, from its row's start, of the buffer character it
        /// shows (GNU's glyph charpos, row-relative so an edit leaves
        /// other rows' glyphs equal); none for a glyph no buffer
        /// character makes (bands, line numbers, truncation glyphs).
        byte: Option<u32>,
    },

    /// Stretch (whitespace) glyph
    Stretch {
        /// Window identifier this glyph belongs to.
        window_id: DisplayWindowId,
        /// Layout row role for ordering.
        row_role: GlyphRowRole,
        /// Authoritative clip rect in frame coordinates.
        clip_rect: Option<Rect>,
        /// Stable identity of the covered display slot.
        slot_id: DisplaySlotId,
        /// Bidirectional resolved level for this displayed slot.
        ///
        /// 0 is the default LTR level; odd values indicate RTL runs.
        bidi_level: u8,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        bg: Color,
        face_id: FaceId,
        /// Vertical sides of this glyph's box run that GNU layout owns.
        box_vertical_edges: BoxVerticalEdges,
        /// The reply tree connector a `(tree ...)' display draws in it.
        #[serde(default)]
        tree: Option<Box<super::TreeConnector>>,
        /// The rule a `(space ... :rule STYLE)` draws along its middle.
        #[serde(default)]
        rule: Option<super::RuleStyle>,
    },

    /// Image glyph
    Image {
        window_id: DisplayWindowId,
        row_role: GlyphRowRole,
        clip_rect: Option<Rect>,
        slot_id: Option<DisplaySlotId>,
        image_id: ImageId,
        source_rect: crate::image::ImageSourceRect,
        /// Full image slot, including image margins. Texture sampling uses the
        /// margin-inset `x/y/width/height`; cursor and pointer geometry use this
        /// authoritative slot.
        slot_rect: Rect,
        /// GNU glyph-string box/background extent.  An image may be shorter
        /// than its display row, but its face box spans the complete row.
        box_rect: Rect,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        face_id: FaceId,
        box_vertical_edges: BoxVerticalEdges,
    },



    /// Shader-surface glyph (inline in buffer): a texture the compositor
    /// renders from a user-supplied WGSL shader or uploaded pixels
    /// (`docs/display-engine/SHADER_SURFACES.md`).
    Surface {
        window_id: DisplayWindowId,
        row_role: GlyphRowRole,
        clip_rect: Option<Rect>,
        slot_id: Option<DisplaySlotId>,
        surface_id: SurfaceId,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        face_id: FaceId,
        box_vertical_edges: BoxVerticalEdges,
    },

    /// Fringe bitmap drawn in a window's left or right fringe column. The
    /// monochrome bits live once per frame in
    /// [`FrameGlyphBuffer::fringe_bitmaps`], keyed by `bitmap_index`; the
    /// renderer expands them to foreground quads in the fringe column. GNU draws
    /// these via `rif->draw_fringe_bitmap`.
    FringeBitmap {
        window_id: DisplayWindowId,
        row_role: GlyphRowRole,
        clip_rect: Option<Rect>,
        /// Frame-absolute X of the fringe column's left edge.
        x: f32,
        /// Frame-absolute Y of the row top.
        y: f32,
        /// Fringe column width in pixels.
        width: f32,
        /// Row height in pixels (the bitmap is aligned within this).
        height: f32,
        /// Resolved registry index into `FrameGlyphBuffer::fringe_bitmaps`.
        bitmap_index: u16,
        /// Face id for fg/bg colors (resolved via `resolved_face`).
        face_id: FaceId,
        /// Which fringe this bitmap belongs to.
        side: FringeSide,
    },

    /// Window background
    Background { bounds: Rect, color: Color },

    /// Window border (vertical/horizontal divider)
    Border {
        window_id: DisplayWindowId,
        row_role: GlyphRowRole,
        clip_rect: Option<Rect>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: Color,
    },

    /// Scroll bar (GPU-rendered)
    ScrollBar {
        /// Window identifier this scroll bar belongs to.
        window_id: DisplayWindowId,
        /// Layout row role for ordering.
        row_role: GlyphRowRole,
        /// Authoritative clip rect in frame coordinates.
        clip_rect: Option<Rect>,
        /// True for horizontal, false for vertical
        horizontal: bool,
        /// Frame-absolute position and dimensions of the scroll bar track
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        /// GNU-compatible scroll-bar semantic position.
        position: i64,
        /// GNU-compatible visible portion size.
        portion: i64,
        /// GNU-compatible whole buffer/content size.
        whole: i64,
        /// Thumb start position (pixels from track start)
        thumb_start: f32,
        /// Thumb size (pixels)
        thumb_size: f32,
        /// Track background color
        track_color: Color,
        /// Thumb color
        thumb_color: Color,
    },
}

impl FrameGlyph {
    /// Slot identity for displayed content that occupies a character cell.
    pub fn slot_id(&self) -> Option<DisplaySlotId> {
        match self {
            FrameGlyph::Char { slot_id, .. } | FrameGlyph::Stretch { slot_id, .. } => {
                Some(*slot_id)
            }
            FrameGlyph::Image { slot_id, .. }
            | FrameGlyph::Surface { slot_id, .. } => *slot_id,
            _ => None,
        }
    }

    /// Mutable counterpart to [`Self::slot_id`].
    pub fn slot_id_mut(&mut self) -> Option<&mut DisplaySlotId> {
        match self {
            FrameGlyph::Char { slot_id, .. } | FrameGlyph::Stretch { slot_id, .. } => Some(slot_id),
            FrameGlyph::Image { slot_id, .. }
            | FrameGlyph::Surface { slot_id, .. } => slot_id.as_mut(),
            _ => None,
        }
    }

    /// Bidirectional resolved level for displayed character/stretch slots.
    pub fn bidi_level(&self) -> Option<u8> {
        match self {
            FrameGlyph::Char { bidi_level, .. } | FrameGlyph::Stretch { bidi_level, .. } => {
                Some(*bidi_level)
            }
            _ => None,
        }
    }

    /// Vertical box-edge ownership for face-bearing character cells.
    pub fn box_vertical_edges(&self) -> Option<BoxVerticalEdges> {
        match self {
            FrameGlyph::Char {
                box_vertical_edges, ..
            }
            | FrameGlyph::Stretch {
                box_vertical_edges, ..
            }
            | FrameGlyph::Image {
                box_vertical_edges, ..
            }
            | FrameGlyph::Surface {
                box_vertical_edges, ..
            } => Some(*box_vertical_edges),
            _ => None,
        }
    }

    /// Pixel rect `(x, y, width, height)` of the cell this glyph occupies.
    /// Returns `None` for glyph kinds that occupy no cell (backgrounds,
    /// borders, scroll bars).
    pub fn cell_rect(&self) -> Option<(f32, f32, f32, f32)> {
        match self {
            FrameGlyph::Char {
                x,
                y,
                width,
                height,
                ..
            }
            | FrameGlyph::Stretch {
                x,
                y,
                width,
                height,
                ..
            }
            | FrameGlyph::Surface {
                x,
                y,
                width,
                height,
                ..
            } => Some((*x, *y, *width, *height)),
            FrameGlyph::Image { slot_rect, .. } => {
                Some((slot_rect.x, slot_rect.y, slot_rect.width, slot_rect.height))
            }
            _ => None,
        }
    }

    /// Frame-absolute rectangle used for GNU face box painting.
    pub fn box_rect(&self) -> Option<Rect> {
        match self {
            FrameGlyph::Image { box_rect, .. } => Some(*box_rect),
            _ => self
                .cell_rect()
                .map(|(x, y, width, height)| Rect::new(x, y, width, height)),
        }
    }

    /// Whether box rendering also owns this glyph's face-background fill.
    /// Character and stretch backgrounds have dedicated passes; an image
    /// texture covers only its margin-inset content rectangle.
    pub fn box_requires_background_fill(&self) -> bool {
        matches!(self, FrameGlyph::Image { .. })
    }

    /// This glyph's identity as a scroll bar, if it is one.
    ///
    /// The producer and the drawing adapter both need to name "that scroll
    /// bar" without sharing a pointer position: the compositor resolves which
    /// one a pointer is over, and the renderer has to recognise the same bar
    /// while walking the glyphs. Deriving both from this one accessor is what
    /// keeps them from disagreeing about what identity means.
    pub fn scroll_bar_identity(&self) -> Option<ScrollBarIdentity> {
        match self {
            FrameGlyph::ScrollBar {
                window_id,
                horizontal,
                ..
            } => Some(ScrollBarIdentity::new(*window_id, *horizontal)),
            _ => None,
        }
    }

    /// Owning window id for any window-attached glyph. `None` for the
    /// frame-level background and detached terminal glyphs.
    pub fn window_id(&self) -> Option<DisplayWindowId> {
        match self {
            FrameGlyph::Char { window_id, .. }
            | FrameGlyph::Stretch { window_id, .. }
            | FrameGlyph::Image { window_id, .. }
            | FrameGlyph::Surface { window_id, .. }
            | FrameGlyph::FringeBitmap { window_id, .. }
            | FrameGlyph::Border { window_id, .. }
            | FrameGlyph::ScrollBar { window_id, .. } => Some(*window_id),
            FrameGlyph::Background { .. } => None,
        }
    }

    /// Mutable counterpart to [`Self::window_id`], for relabelling a
    /// window (a pane picture names the master's window, not its owner's).
    pub fn window_id_mut(&mut self) -> Option<&mut DisplayWindowId> {
        match self {
            FrameGlyph::Char { window_id, .. }
            | FrameGlyph::Stretch { window_id, .. }
            | FrameGlyph::Image { window_id, .. }
            | FrameGlyph::Surface { window_id, .. }
            | FrameGlyph::FringeBitmap { window_id, .. }
            | FrameGlyph::Border { window_id, .. }
            | FrameGlyph::ScrollBar { window_id, .. } => Some(window_id),
            FrameGlyph::Background { .. } => None,
        }
    }

    /// Layout row role used for z-ordering. `None` for the frame background.
    pub fn row_role(&self) -> Option<GlyphRowRole> {
        match self {
            FrameGlyph::Char { row_role, .. }
            | FrameGlyph::Stretch { row_role, .. }
            | FrameGlyph::Image { row_role, .. }
            | FrameGlyph::Surface { row_role, .. }
            | FrameGlyph::FringeBitmap { row_role, .. }
            | FrameGlyph::Border { row_role, .. }
            | FrameGlyph::ScrollBar { row_role, .. } => Some(*row_role),
            FrameGlyph::Background { .. } => None,
        }
    }

    /// Authoritative clip rect in frame coordinates, if the glyph carries one.
    pub fn clip_rect(&self) -> Option<Rect> {
        match self {
            FrameGlyph::Char { clip_rect, .. }
            | FrameGlyph::Stretch { clip_rect, .. }
            | FrameGlyph::Image { clip_rect, .. }
            | FrameGlyph::Surface { clip_rect, .. }
            | FrameGlyph::FringeBitmap { clip_rect, .. }
            | FrameGlyph::Border { clip_rect, .. }
            | FrameGlyph::ScrollBar { clip_rect, .. } => *clip_rect,
            FrameGlyph::Background { .. } => None,
        }
    }

    /// The clip a character's raster draws under: its `ink_clip`, or its
    /// `clip_rect` where it has none; another glyph's `clip_rect`.
    #[must_use]
    pub fn ink_clip(&self) -> Option<Rect> {
        match self {
            FrameGlyph::Char { ink_clip: Some(ink), .. } => Some(*ink),
            _ => self.clip_rect(),
        }
    }

    /// Frame-absolute visual rect of this glyph. Unlike [`FrameGlyph::cell_rect`]
    /// (which is only the cursor-cell kinds) this covers every drawn kind,
    /// including borders, scroll bars, and the frame background (whose `bounds`
    /// are its rect). Exhaustive on purpose: a new variant must declare its rect.
    pub fn geometry(&self) -> Option<Rect> {
        match self {
            FrameGlyph::Char { x, y, width, height, .. }
            | FrameGlyph::Stretch { x, y, width, height, .. }
            | FrameGlyph::Image { x, y, width, height, .. }
            | FrameGlyph::Surface { x, y, width, height, .. }
            | FrameGlyph::Border { x, y, width, height, .. }
            | FrameGlyph::ScrollBar { x, y, width, height, .. }
            | FrameGlyph::FringeBitmap { x, y, width, height, .. } => {
                Some(Rect::new(*x, *y, *width, *height))
            }
            FrameGlyph::Background { bounds, .. } => Some(*bounds),
        }
    }

    /// Face id for every inline face-bearing glyph.
    pub fn face_id(&self) -> Option<FaceId> {
        match self {
            FrameGlyph::Char { face_id, .. }
            | FrameGlyph::Stretch { face_id, .. }
            | FrameGlyph::Image { face_id, .. }
            | FrameGlyph::Surface { face_id, .. } => Some(*face_id),
            _ => None,
        }
    }

    /// The image an image glyph draws.
    #[must_use]
    pub fn image_id(&self) -> Option<ImageId> {
        match self {
            FrameGlyph::Image { image_id, .. } => Some(*image_id),
            _ => None,
        }
    }

    /// Mutable counterpart to [`Self::face_id`] for scene-layer identity
    /// remapping.
    ///
    /// Keeping the exhaustive set of inline face-bearing variants beside the
    /// protocol enum avoids renderer-owned layers each carrying a partial,
    /// silently divergent copy of this knowledge.
    pub fn face_id_mut(&mut self) -> Option<&mut FaceId> {
        match self {
            FrameGlyph::Char { face_id, .. }
            | FrameGlyph::Stretch { face_id, .. }
            | FrameGlyph::Image { face_id, .. }
            | FrameGlyph::Surface { face_id, .. } => Some(face_id),
            _ => None,
        }
    }
}

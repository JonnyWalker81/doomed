//! Frame glyph buffer for matrix-based full-frame rendering.
//!
//! Each frame, the C-side matrix walker extracts ALL visible glyphs from
//! Emacs's current_matrix and rebuilds this buffer from scratch. No
//! incremental overlap tracking is needed.

use crate::face::FrameFaceMap;
use crate::types::{Color, DisplayWindowId, FaceId, Rect};
use rustc_hash::FxHashMap as HashMap;

pub use crate::cursor::CursorStyle;
mod builder;
mod elements;
mod glyph;
mod shared;
mod tree;
pub use elements::*;
pub use glyph::*;
pub use shared::Glyphs;
pub use tree::{RuleStyle, TreeConnector, TreeNodeKind};

/// Buffer collecting glyphs for current frame.
///
/// With matrix-based rendering, this buffer is cleared and rebuilt from scratch
/// each frame by the C-side matrix walker. No incremental state management needed.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct FrameGlyphBuffer {
    pub scroll_input_policy: crate::ScrollInputPolicy,
    /// Evaluator interaction snapshot paired with these exact pixels.
    pub presentation_id: crate::PresentationId,
    /// Canonical frame ancestry/placement for this presentation.
    pub frame_placement: crate::presented_frame::PresentedFramePlacement,
    /// Frame dimensions
    pub width: f32,
    pub height: f32,

    /// Default character cell dimensions (from FRAME_COLUMN_WIDTH / FRAME_LINE_HEIGHT)
    pub char_width: f32,
    pub char_height: f32,
    /// Default font pixel size (from FRAME_FONT(f)->pixel_size)
    pub font_pixel_size: f32,

    /// Frame background color
    pub background: Color,

    /// Whether child-frame decorations are suppressed.
    pub undecorated: bool,
    /// Child frame border width (pixels)
    pub border_width: f32,
    /// Child frame border color
    pub border_color: Color,
    /// Child frame outer border width (pixels)
    pub outer_border_width: f32,
    /// Child frame outer border color
    pub outer_border_color: Color,
    /// Background opacity (1.0 = opaque, 0.0 = transparent)
    pub background_alpha: f32,
    /// GNU whole-frame active/inactive opacity; negative means leave unchanged.
    pub frame_alpha: [f32; 2],
    /// Whether this frame should not accept keyboard focus
    pub no_accept_focus: bool,
    /// How a child frame shown as a layer looks.
    pub layer: crate::layer::Layer,
    /// The producer's identity for this frame's glyphs: two buffers with
    /// the same nonzero identity carry the same glyphs, faces and fonts,
    /// so one paints as the other but for their cursors and opacity. Zero
    /// promises nothing.
    pub layout_identity: u64,

    /// All glyphs to render this frame, shared by its copies until one
    /// edits them (`Glyphs`).
    pub glyphs: Glyphs,

    /// The windows drawn as panes over the glyphs, none in GNU's look.
    pub panes: Vec<Pane>,
    /// Text body of the bottom-right editor window, excluding its mode line.
    pub busy_logo_text_area: Option<Rect>,
    /// Text bodies keyed by their opaque buffer IDs, in window order.
    pub busy_logo_owner_areas: Vec<(u64, Rect)>,
    /// The pane-focus face's foreground, also used to tint the busy mark.
    pub busy_logo_foreground: Option<Color>,
    /// Caption's ordinary theme ink and the echo area's face.
    pub busy_caption: Option<(Color, FaceId)>,
    /// The floating echo area's opaque backing ink and radius.
    pub busy_plate: Option<(Color, f32)>,
    /// The text animations the render thread drew into this copy to show
    /// over its glyphs (`crate::text_animation::MotionOverlay`).
    pub motion_overlays: Vec<crate::text_animation::MotionOverlay>,

    /// Rounded backgrounds behind chrome rows' text (`RoundedFill`).
    pub rounded_fills: Vec<RoundedFill>,

    /// Unified per-window cursors emitted by layout. Exactly one entry per
    /// window; the selected window's entry has `active: true`.
    pub window_cursors: Vec<WindowCursor>,

    /// The active cursor is blinked off, not gone: its window keeps point,
    /// so the IME's anchor (cursor area) and composition (preedit) stand.
    pub cursor_blinked_off: bool,

    /// Current face context (set before adding char glyphs).
    current_face_id: FaceId,
    current_font_family: String,
    current_font_size: f32,
    current_overstrike: bool,
    current_window_id: DisplayWindowId,
    current_row_role: GlyphRowRole,
    current_clip_rect: Option<Rect>,

    /// Full face data: face_id -> Face (includes box, underline, etc.)
    /// Rebuilt from scratch each frame by apply_face() in the layout engine.
    pub faces: FrameFaceMap,

    /// Native catalog generation paired with `faces` and `fonts`.
    pub font_catalog_generation: crate::font::FontCatalogGeneration,

    /// Resolved font table referenced by `Face::default_resolved_font_id`
    /// (and eventually shaped glyph runs). Carried alongside `faces` so the
    /// renderer rasterizes the exact fonts layout resolved.
    pub fonts: crate::font::ResolvedFontTable,

    /// Per-character fallback fonts (`face_id → repr char → font id`); see
    /// [`crate::font::CharFontTable`].
    pub char_fonts: crate::font::CharFontTable,

    /// Shaped composed clusters (`face_id → cluster text → resolved
    /// glyphs`); see [`crate::font::ShapedClusterTable`].
    pub shaped_clusters: crate::font::ShapedClusterTable,

    /// Resolved fringe bitmaps for this frame, keyed by registry index. Embedded
    /// once per frame from the evaluator's user-bitmap registry so the renderer
    /// can expand a [`FrameGlyph::FringeBitmap`]'s `bitmap_index` to its bits.
    pub fringe_bitmaps: HashMap<u16, FringeBitmapData>,
}

impl FrameGlyphBuffer {
    /// Text bodies to mark for the live owners, or the default corner when there are none.
    pub fn busy_logo_areas<'a>(&'a self, owners: &'a [u64]) -> impl Iterator<Item = Rect> + 'a {
        self.busy_logo_text_area.filter(|_| owners.is_empty()).into_iter().chain(
            self.busy_logo_owner_areas.iter().filter_map(|&(id, area)| owners.contains(&id).then_some(area)),
        )
    }

    /// Whether SELF and OTHER set their glyphs alike: every field a pass
    /// over a frame's glyphs reads besides the glyphs themselves, their
    /// font tables and their cursors is equal. The fields are destructured
    /// whole, so one added to the frame is placed here on purpose: compared
    /// (lengths bit for bit), or named with why a pass's pixels do not
    /// depend on it. A field
    /// compared here is one [`Self::glyph_pass_copy`] keeps.
    // SMELL(long-function): the exhaustive field list forces each new field
    // to declare whether it affects the glyph pass and its retained copy.
    #[must_use]
    pub fn sets_glyphs_like(&self, other: &Self) -> bool {
        let Self {
            // Compared.
            width,
            height,
            char_width,
            char_height,
            font_pixel_size,
            background,
            background_alpha,
            panes,
            rounded_fills,
            fringe_bitmaps,
            font_catalog_generation,
            // The glyphs and the tables they name, compared by the caller.
            glyphs: _,
            faces: _,
            fonts: _,
            char_fonts: _,
            shaped_clusters: _,
            // The cursors, drawn apart, and what names one presentation of
            // the frame: where it is placed, which layout
            // made it, what input it answers, how to hit-test and scroll it.
            window_cursors: _,
            cursor_blinked_off: _,
            presentation_id: _,
            frame_placement: _,
            layout_identity: _,
            scroll_input_policy: _,
            // Read only by passes that are not a frame's own glyph pass
            // (child-frame placement and decoration, window effects).
            busy_logo_text_area: _, busy_logo_foreground: _, busy_caption: _,
            busy_logo_owner_areas: _, busy_plate: _,
            // Drawn over the frame after its glyph pass.
            motion_overlays: _,
            layer: _,
            frame_alpha: _,
            no_accept_focus: _,
            undecorated: _,
            border_width: _,
            border_color: _,
            outer_border_width: _,
            outer_border_color: _,
            // The builder's state while glyphs are added.
            current_face_id: _,
            current_font_family: _,
            current_font_size: _,
            current_overstrike: _,
            current_window_id: _,
            current_row_role: _,
            current_clip_rect: _,
        } = self;
        width.to_bits() == other.width.to_bits()
            && height.to_bits() == other.height.to_bits()
            && char_width.to_bits() == other.char_width.to_bits()
            && char_height.to_bits() == other.char_height.to_bits()
            && font_pixel_size.to_bits() == other.font_pixel_size.to_bits()
            && *background == other.background
            && background_alpha.to_bits() == other.background_alpha.to_bits()
            && *panes == other.panes
            && *rounded_fills == other.rounded_fills
            && *fringe_bitmaps == other.fringe_bitmaps
            && *font_catalog_generation == other.font_catalog_generation
    }

    /// What a pass over this frame's glyphs reads of it: the fields
    /// [`Self::sets_glyphs_like`] compares, the glyphs, their tables, the
    /// cursors and the presentation they show; the rest (hit testing,
    /// scrolling, input, child-frame placement) empty. A copy kept to
    /// compare with the next frame and to draw from need not carry those.
    #[must_use]
    pub fn glyph_pass_copy(&self) -> Self {
        Self {
            width: self.width,
            height: self.height,
            char_width: self.char_width,
            char_height: self.char_height,
            font_pixel_size: self.font_pixel_size,
            background: self.background,
            background_alpha: self.background_alpha,
            panes: self.panes.clone(),
            rounded_fills: self.rounded_fills.clone(),
            fringe_bitmaps: self.fringe_bitmaps.clone(),
            font_catalog_generation: self.font_catalog_generation,
            glyphs: self.glyphs.clone(),
            faces: self.faces.clone(),
            fonts: self.fonts.clone(),
            char_fonts: self.char_fonts.clone(),
            shaped_clusters: self.shaped_clusters.clone(),
            window_cursors: self.window_cursors.clone(),
            cursor_blinked_off: self.cursor_blinked_off,
            presentation_id: self.presentation_id,
            frame_placement: self.frame_placement,
            layout_identity: self.layout_identity,
            ..Self::default()
        }
    }

    /// Borrow every font binding for this exact frame as one coherent value.
    #[must_use]
    pub fn font_bindings(&self) -> crate::font::FrameFontBindings<'_> {
        crate::font::FrameFontBindings {
            catalog_generation: self.font_catalog_generation,
            faces: &self.faces,
            fonts: &self.fonts,
            char_fonts: &self.char_fonts,
            shaped_clusters: &self.shaped_clusters,
        }
    }

    /// Keep the glyphs KEEP says, in order. A frame that keeps every glyph is left unshared.
    pub(crate) fn retain_glyphs(&mut self, mut keep: impl FnMut(&FrameGlyph) -> bool) {
        let kept: Vec<bool> = self.glyphs.iter().map(&mut keep).collect();
        if kept.iter().all(|kept| *kept) { return; }
        let mut at = 0;
        self.glyphs.retain(|_| { at += 1; kept[at - 1] });
    }
}

#[cfg(test)]
mod tests;

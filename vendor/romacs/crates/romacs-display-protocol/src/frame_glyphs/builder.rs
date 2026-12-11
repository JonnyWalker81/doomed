//! Builder and emission methods for [`FrameGlyphBuffer`].

use super::{
    DisplaySlotId, FrameGlyph, FrameGlyphBuffer, FringeBitmapData, FringeSide, GlyphRowRole,
    Glyphs, MaterializedFaceData, WindowCursor,
};
use crate::cursor::CursorStyle;
use crate::face::{
    BoxBorderStyle, BoxType, BoxVerticalEdges, Face, FaceAttributes, UnderlineStyle,
};
use crate::types::{
    Color, DisplayFrameId, DisplayWindowId, FaceId, ImageId, Px, Rect, SurfaceId,
};
use rustc_hash::FxHashMap as HashMap;

impl FrameGlyphBuffer {
    fn synthesize_face(
        &self,
        face_id: FaceId,
        fg: Color,
        bg: Option<Color>,
        font_family: &str,
        font_weight: u16,
        italic: bool,
        font_size: f32,
        underline: u8,
        underline_color: Option<Color>,
        strike_through: u8,
        strike_through_color: Option<Color>,
        overline: u8,
        overline_color: Option<Color>,
        _overstrike: bool,
    ) -> Face {
        let mut attrs = FaceAttributes::empty();
        if font_weight >= 700 {
            attrs |= FaceAttributes::BOLD;
        }
        if italic {
            attrs |= FaceAttributes::ITALIC;
        }
        let underline_style = UnderlineStyle::from_gnu_code(underline).unwrap_or_default();
        let has_underline = underline_style != UnderlineStyle::None;
        if has_underline {
            attrs |= FaceAttributes::UNDERLINE;
        }
        if strike_through > 0 {
            attrs |= FaceAttributes::STRIKE_THROUGH;
        }
        if overline > 0 {
            attrs |= FaceAttributes::OVERLINE;
        }

        Face {
            id: face_id,
            foreground: fg,
            background: bg.unwrap_or(Color::TRANSPARENT),
            underline_color: has_underline.then_some(underline_color).flatten(),
            overline_color,
            strike_through_color,
            box_color: None,
            font_family: font_family.to_string(),
            font_size,
            font_weight,
            attributes: attrs,
            underline_style,
            box_type: BoxType::None,
            box_line_width: Default::default(),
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
            underline_placement: crate::face::UnderlinePosition::default(),
        }
    }

    pub fn new() -> Self {
        Self {
            glyphs: Glyphs::with_capacity(10000),
            window_cursors: Vec::with_capacity(8),
            ..Self::unreserved()
        }
    }

    /// A WIDTH by HEIGHT buffer of GLYPHS, moved in as they are: no room
    /// reserved for a layout to fill.
    #[must_use]
    pub fn with_glyphs(width: f32, height: f32, glyphs: Vec<FrameGlyph>) -> Self {
        Self { width, height, glyphs: glyphs.into(), ..Self::unreserved() }
    }

    /// An empty buffer that has allocated nothing.
    // SMELL(long-function): one line per field of the buffer, which was
    // `new`'s body; `new` and `with_glyphs` build on it.
    fn unreserved() -> Self {
        Self {
            scroll_input_policy: crate::ScrollInputPolicy::default(),
            presentation_id: crate::PresentationId::default(),
            frame_placement: crate::presented_frame::PresentedFramePlacement::default(),
            width: 0.0,
            height: 0.0,
            char_width: 8.0,
            char_height: 16.0,
            font_pixel_size: 14.0,
            background: Color::BLACK,
            undecorated: false,
            border_width: 0.0,
            border_color: Color::BLACK,
            outer_border_width: 0.0,
            outer_border_color: Color::BLACK,
            background_alpha: 1.0,
            frame_alpha: [-1.0; 2],
            no_accept_focus: false,
            layer: crate::layer::Layer::default(),
            layout_identity: 0,
            glyphs: Glyphs::default(),
            panes: Vec::new(),
            busy_logo_text_area: None,
            busy_logo_owner_areas: Vec::new(),
            busy_logo_foreground: None,
            busy_caption: None,
            busy_plate: None,
            motion_overlays: Vec::new(),
            rounded_fills: Vec::new(),
            window_cursors: Vec::new(),
            cursor_blinked_off: false,
            current_face_id: FaceId::new(0),
            current_font_family: "monospace".to_string(),
            current_font_size: 14.0,
            current_overstrike: false,
            current_window_id: DisplayWindowId::new(0),
            current_row_role: GlyphRowRole::Text,
            current_clip_rect: None,
            faces: HashMap::default(),
            font_catalog_generation: crate::font::FontCatalogGeneration::default(),
            fonts: crate::font::ResolvedFontTable::default(),
            char_fonts: crate::font::CharFontTable::default(),
            shaped_clusters: crate::font::ShapedClusterTable::default(),
            fringe_bitmaps: HashMap::default(),
        }
    }

    /// Create a new buffer with specified dimensions
    pub fn with_size(width: f32, height: f32) -> Self {
        Self { width, height, ..Self::new() }
    }

    fn current_slot_id(&self, x: f32, y: f32) -> DisplaySlotId {
        DisplaySlotId::from_pixels(
            self.current_window_id,
            Px(x),
            Px(y),
            Px(self.char_width),
            Px(self.char_height),
        )
    }

    /// Set frame identity for child frame support.
    /// Called after begin_frame, before glyphs are added.
    pub fn set_frame_identity(
        &mut self,
        frame_id: DisplayFrameId,
        parent_id: DisplayFrameId,
        parent_x: f32,
        parent_y: f32,
        z_order: i32,
        undecorated: bool,
        border_width: f32,
        border_color: Color,
        no_accept_focus: bool,
        background_alpha: f32,
    ) {
        self.frame_placement = crate::presented_frame::PresentedFramePlacement::new(
            frame_id,
            self.presentation_id,
            (parent_id.get() != 0).then_some(parent_id),
            crate::presented_frame::ParentFrameRect::new(
                parent_x,
                parent_y,
                self.width,
                self.height,
            )
            .expect("frame identity placement is valid"),
            z_order,
        );
        self.undecorated = undecorated;
        self.border_width = border_width;
        self.border_color = border_color;
        self.no_accept_focus = no_accept_focus;
        self.background_alpha = background_alpha;
    }

    /// Set current face attributes for subsequent char glyphs (with font family).
    ///
    /// This also synthesizes a baseline `Face` entry for `face_id`, so the
    /// display IR stays self-consistent even when a caller only switches the
    /// current face state and does not separately populate `faces`.
    pub fn set_face_with_font(
        &mut self,
        face_id: FaceId,
        fg: Color,
        bg: Option<Color>,
        font_family: &str,
        font_weight: u16,
        italic: bool,
        font_size: f32,
        underline: u8,
        underline_color: Option<Color>,
        strike_through: u8,
        strike_through_color: Option<Color>,
        overline: u8,
        overline_color: Option<Color>,
        overstrike: bool,
    ) {
        self.current_face_id = face_id;
        self.current_font_family = font_family.to_string();
        self.current_font_size = font_size;
        self.current_overstrike = overstrike;
        self.faces.insert(
            face_id,
            self.synthesize_face(
                face_id,
                fg,
                bg,
                font_family,
                font_weight,
                italic,
                font_size,
                underline,
                underline_color,
                strike_through,
                strike_through_color,
                overline,
                overline_color,
                overstrike,
            ),
        );
    }

    /// Set current face attributes for subsequent char glyphs.
    ///
    /// Uses the current font family and size when synthesizing the baseline
    /// `Face` entry for `face_id`.
    pub fn set_face(
        &mut self,
        face_id: FaceId,
        fg: Color,
        bg: Option<Color>,
        font_weight: u16,
        italic: bool,
        underline: u8,
        underline_color: Option<Color>,
        strike_through: u8,
        strike_through_color: Option<Color>,
        overline: u8,
        overline_color: Option<Color>,
    ) {
        self.current_face_id = face_id;
        self.faces.insert(
            face_id,
            self.synthesize_face(
                face_id,
                fg,
                bg,
                &self.current_font_family,
                font_weight,
                italic,
                self.current_font_size,
                underline,
                underline_color,
                strike_through,
                strike_through_color,
                overline,
                overline_color,
                self.current_overstrike,
            ),
        );
    }

    /// Set authoritative layout draw context for subsequent glyph emissions.
    pub fn set_draw_context(
        &mut self,
        window_id: DisplayWindowId,
        row_role: GlyphRowRole,
        clip_rect: Option<Rect>,
    ) {
        self.current_window_id = window_id;
        self.current_row_role = row_role;
        self.current_clip_rect = clip_rect;
    }

    /// Resolve the face-derived visual attributes for `face_id`.
    ///
    /// Returns what every [`FrameGlyph::Char`] draws with: foreground/background colors, font weight/size,
    /// italic, and the decoration codes/colors, read from this buffer's own
    /// `faces`, `background`, and `font_pixel_size`. The not-found fallback is
    /// white fg, frame background, font weight 400, the frame font pixel size,
    /// and no decorations.
    pub fn resolved_face(&self, face_id: FaceId) -> MaterializedFaceData {
        if let Some(face) = self.faces.get(&face_id) {
            MaterializedFaceData {
                fg: face.foreground,
                bg: face.background,
                font_ascent: face.font_ascent.max(0) as f32,
                font_weight: face.font_weight,
                italic: face.attributes.contains(FaceAttributes::ITALIC),
                font_size: face.font_size,
                underline: face.underline_style,
                underline_color: face.underline_color,
                strike_through: face.attributes.contains(FaceAttributes::STRIKE_THROUGH),
                strike_through_color: face.strike_through_color,
                overline: face.attributes.contains(FaceAttributes::OVERLINE),
                overline_color: face.overline_color,
                overstrike: false,
            }
        } else {
            MaterializedFaceData {
                fg: Color::new(1.0, 1.0, 1.0, 1.0),
                bg: self.background,
                font_ascent: 0.0,
                font_weight: 400,
                italic: false,
                font_size: self.font_pixel_size,
                underline: UnderlineStyle::None,
                underline_color: None,
                strike_through: false,
                strike_through_color: None,
                overline: false,
                overline_color: None,
                overstrike: false,
            }
        }
    }

    /// Add a window background rectangle.
    /// With full-frame rebuild, no stale-background removal is needed.
    pub fn add_background(&mut self, x: f32, y: f32, width: f32, height: f32, color: Color) {
        self.glyphs.push(FrameGlyph::Background {
            bounds: Rect::new(x, y, width, height),
            color,
        });
    }

    /// Add a character glyph. No overlap removal needed with full-frame rebuild.
    pub fn add_char(
        &mut self,
        char: char,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        ascent: f32,
        _overlay_hint: bool,
    ) {
        let row = self.slot_row(y);
        self.add_char_on_row(char, (x, y, row), (width, height, ascent), self.current_face_id, BoxVerticalEdges::Both);
    }

    /// The grid row of a glyph at Y (`DisplaySlotId::from_pixels`): the
    /// same for every glyph a row adds at its top.
    #[must_use]
    pub fn slot_row(&self, y: f32) -> u32 {
        Px(y).cells_rounded(Px(self.char_height)).get()
    }

    /// `add_char` in face `FACE_ID` owning box EDGES, at X, Y on grid row
    /// ROW (`slot_row` of Y), WIDTH wide, HEIGHT tall with its baseline
    /// ASCENT below Y: a layout that adds a row's glyphs finds the row once.
    pub fn add_char_on_row(&mut self, char: char, (x, y, row): (f32, f32, u32), (width, height, ascent): (f32, f32, f32), face_id: FaceId, box_vertical_edges: BoxVerticalEdges) {
        let col = u16::try_from(Px(x).cells_rounded(Px(self.char_width)).get()).unwrap_or(u16::MAX);
        self.glyphs.push(FrameGlyph::Char {
            window_id: self.current_window_id,
            row_role: self.current_row_role,
            clip_rect: self.current_clip_rect,
            ink_clip: None,
            slot_id: DisplaySlotId { window_id: self.current_window_id, row, col },
            bidi_level: 0,
            char,
            composed: None,
            x,
            y,
            baseline: y + ascent,
            width,
            height,
            ascent,
            face_id,
            box_vertical_edges,
            byte: None,
        });
    }

    /// Add a composed (multi-codepoint) character glyph.
    /// Used for grapheme clusters like emoji ZWJ sequences, combining diacritics.
    pub fn add_composed_char(
        &mut self,
        text: &str,
        base_char: char,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        ascent: f32,
        _overlay_hint: bool,
    ) {
        let glyph = FrameGlyph::Char {
            window_id: self.current_window_id,
            row_role: self.current_row_role,
            clip_rect: self.current_clip_rect,
            ink_clip: None,
            slot_id: self.current_slot_id(x, y),
            bidi_level: 0,
            char: base_char,
            composed: Some(text.into()),
            x,
            y,
            baseline: y + ascent,
            width,
            height,
            ascent,
            face_id: self.current_face_id,
            box_vertical_edges: BoxVerticalEdges::Both,
            byte: None,
        };
        self.glyphs.push(glyph);
    }

    /// Name BYTE, a buffer character's from its row's start, as what
    /// the characters from glyph FROM on show: the glyphs layout just
    /// made of it.
    pub fn set_char_bytes(&mut self, from: usize, byte: Option<u32>) {
        for k in from..self.glyphs.len() {
            if let Some(FrameGlyph::Char { byte: at, .. }) = self.glyphs.get_mut(k) {
                *at = byte;
            }
        }
    }

    /// Add a stretch (whitespace) glyph. No overlap removal needed.
    pub fn add_stretch(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        bg: Color,
        face_id: FaceId,
        _overlay_hint: bool,
    ) {
        self.add_stretch_with_box_vertical_edges(
            x,
            y,
            width,
            height,
            bg,
            face_id,
            BoxVerticalEdges::Both,
            _overlay_hint,
        );
    }

    /// Add a stretch with explicit GNU box-run terminal-side ownership.
    #[allow(clippy::too_many_arguments)]
    pub fn add_stretch_with_box_vertical_edges(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        bg: Color,
        face_id: FaceId,
        box_vertical_edges: BoxVerticalEdges,
        _overlay_hint: bool,
    ) {
        let glyph = FrameGlyph::Stretch {
            window_id: self.current_window_id,
            row_role: self.current_row_role,
            clip_rect: self.current_clip_rect,
            slot_id: self.current_slot_id(x, y),
            bidi_level: 0,
            x,
            y,
            width,
            height,
            bg,
            face_id,
            box_vertical_edges,
            tree: None,
            rule: None,
        };
        self.glyphs.push(glyph);
    }

    /// Add an image glyph
    pub fn add_image(&mut self, image_id: ImageId, x: f32, y: f32, width: f32, height: f32) {
        let glyph = FrameGlyph::Image {
            window_id: self.current_window_id,
            row_role: self.current_row_role,
            clip_rect: self.current_clip_rect,
            slot_id: Some(self.current_slot_id(x, y)),
            image_id,
            source_rect: crate::image::ImageSourceRect::FULL,
            slot_rect: Rect::new(x, y, width, height),
            box_rect: Rect::new(x, y, width, height),
            x,
            y,
            width,
            height,
            face_id: self.current_face_id,
            box_vertical_edges: BoxVerticalEdges::Both,
        };
        self.glyphs.push(glyph);
    }


    /// Add a shader-surface glyph.
    pub fn add_surface(&mut self, surface_id: SurfaceId, x: f32, y: f32, width: f32, height: f32) {
        let glyph = FrameGlyph::Surface {
            window_id: self.current_window_id,
            row_role: self.current_row_role,
            clip_rect: self.current_clip_rect,
            slot_id: Some(self.current_slot_id(x, y)),
            surface_id,
            x,
            y,
            width,
            height,
            face_id: self.current_face_id,
            box_vertical_edges: BoxVerticalEdges::Both,
        };
        self.glyphs.push(glyph);
    }

    /// Register a resolved fringe bitmap for this frame, keyed by registry
    /// index. Idempotent: the same index may be registered once per row that
    /// references it; we keep a single copy.
    pub fn register_fringe_bitmap(&mut self, bitmap_index: u16, data: FringeBitmapData) {
        self.fringe_bitmaps.entry(bitmap_index).or_insert(data);
    }

    /// Emit a fringe-bitmap glyph for the current window/row context. The bits
    /// must already be registered via [`Self::register_fringe_bitmap`].
    #[allow(clippy::too_many_arguments)]
    pub fn push_fringe_bitmap(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        bitmap_index: u16,
        face_id: FaceId,
        side: FringeSide,
    ) {
        self.glyphs.push(FrameGlyph::FringeBitmap {
            window_id: self.current_window_id,
            row_role: self.current_row_role,
            clip_rect: self.current_clip_rect,
            x,
            y,
            width,
            height,
            bitmap_index,
            face_id,
            side,
        });
    }

    /// Add a decorative cursor at the exact rect layout gives it.
    pub fn add_cursor(
        &mut self,
        window_id: DisplayWindowId,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        style: CursorStyle,
        color: Color,
    ) {
        // A cursor is at least a pixel each way.
        self.window_cursors.push(WindowCursor {
            window_id,
            x,
            y,
            width: width.max(1.0),
            height: height.max(1.0),
            style,
            color,
            cursor_fg: Color::BLACK,
            active: false,
            char_cell: None,
        });
    }

    /// Return the active (selected window's) cursor, if any.
    pub fn active_cursor(&self) -> Option<&WindowCursor> {
        self.window_cursors.iter().find(|c| c.active)
    }

    /// Image assets whose lifetime is extended by this immutable frame.
    pub fn referenced_images(&self) -> impl Iterator<Item = ImageId> + '_ {
        self.glyphs.iter().filter_map(FrameGlyph::image_id)
    }

    /// Return a mutable reference to the active (selected window's) cursor.
    pub fn active_cursor_mut(&mut self) -> Option<&mut WindowCursor> {
        self.window_cursors.iter_mut().find(|c| c.active)
    }

    /// Add border
    pub fn add_border(&mut self, x: f32, y: f32, width: f32, height: f32, color: Color) {
        self.glyphs.push(FrameGlyph::Border {
            window_id: self.current_window_id,
            row_role: self.current_row_role,
            clip_rect: self.current_clip_rect,
            x,
            y,
            width,
            height,
            color,
        });
    }

    /// Add a scroll bar glyph (GPU-rendered)
    pub fn add_scroll_bar(
        &mut self,
        horizontal: bool,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        position: i64,
        portion: i64,
        whole: i64,
        thumb_start: f32,
        thumb_size: f32,
        track_color: Color,
        thumb_color: Color,
    ) {
        self.glyphs.push(FrameGlyph::ScrollBar {
            window_id: self.current_window_id,
            row_role: self.current_row_role,
            clip_rect: self.current_clip_rect,
            horizontal,
            x,
            y,
            width,
            height,
            position,
            portion,
            whole,
            thumb_start,
            thumb_size,
            track_color,
            thumb_color,
        });
    }

    /// Get glyph count
    pub fn len(&self) -> usize {
        self.glyphs.len()
    }

    /// Check if empty
    pub fn is_empty(&self) -> bool {
        self.glyphs.is_empty()
    }
}

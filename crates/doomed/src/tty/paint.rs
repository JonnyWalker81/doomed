//! A frame laid out in character cells (`romacs_layout`'s cell backend,
//! one pixel per cell) as a grid: each glyph's x and y are its column and
//! row, its width its columns. Child frames go over the root frame,
//! lowest first. Pure: glyphs in, a grid and a cursor out.

use super::grid::{Cell, Grid, Rgb, Style, StyleId, Styles, Underline};
use super::render::{Cursor, Shape};
use romacs_display_protocol::{Color, CursorStyle, FaceId, FrameGlyph, FrameGlyphBuffer, face::FaceAttributes};
use rustc_hash::FxHashMap;

/// One frame to paint: its glyphs, and where its top left is on the grid.
pub struct Layer<'a> {
    pub frame: &'a FrameGlyphBuffer,
    pub origin: (i32, i32),
}

/// The grid COLS by ROWS that LAYERS paint, the root frame first, and
/// where the selected window's cursor shows.
pub fn paint(layers: &[Layer<'_>], cols: u16, rows: u16, styles: &mut Styles) -> (Grid, Option<Cursor>) {
    let root = layers.first().map(|l| l.frame);
    let background = root.map_or([0, 0, 0], |f| rgb(f.background));
    let foreground = root.and_then(|f| f.faces.get(&FaceId::of_default())).map_or([255, 255, 255], |face| rgb(face.foreground));
    let fill = styles.intern(Style::plain(foreground, background));
    let mut grid = Grid::new(cols, rows, Cell::blank(fill));
    let mut cursor = None;
    for layer in layers {
        let mut painter = Painter { grid: &mut grid, styles, faces: FxHashMap::default(), frame: layer.frame, origin: layer.origin, foreground };
        painter.layer();
        if let Some(found) = active_cursor(layer) { cursor = Some(found); }
    }
    (grid, cursor)
}

struct Painter<'a, 'g> {
    grid: &'g mut Grid,
    styles: &'g mut Styles,
    /// Each face's style as this frame publishes it, by face and
    /// background override.
    faces: FxHashMap<(FaceId, Option<Rgb>), StyleId>,
    frame: &'a FrameGlyphBuffer,
    origin: (i32, i32),
    foreground: Rgb,
}

impl Painter<'_, '_> {
    fn layer(&mut self) {
        let frame = self.frame;
        let (ox, oy) = self.origin;
        // A child frame's own area first: its background, inside its border.
        if ox != 0 || oy != 0 || frame.border_width > 0.0 {
            let (w, h) = (cells(frame.width), cells(frame.height));
            let border = cells(frame.border_width);
            let inside = self.styles.intern(Style::plain(self.foreground, rgb(frame.background)));
            self.grid.fill(ox, oy, w, h, inside);
            // The border a window system draws a pixel wide is a line here,
            // in the border's colour on the frame's own background: a cell
            // filled with that colour is a slab around a popup.
            if border > 0 && w >= 2 && h >= 2 {
                let edge = self.styles.intern(Style::plain(rgb(frame.border_color), rgb(frame.background)));
                let (right, bottom) = (ox + w - 1, oy + h - 1);
                for x in ox + 1..right {
                    self.grid.put(x, oy, '─', 1, edge, None);
                    self.grid.put(x, bottom, '─', 1, edge, None);
                }
                for y in oy + 1..bottom {
                    self.grid.put(ox, y, '│', 1, edge, None);
                    self.grid.put(right, y, '│', 1, edge, None);
                }
                for (x, y, corner) in [(ox, oy, '╭'), (right, oy, '╮'), (ox, bottom, '╰'), (right, bottom, '╯')] {
                    self.grid.put(x, y, corner, 1, edge, None);
                }
            }
        }
        // Fills first, then characters over them, as a renderer draws
        // backgrounds under text: a row's stretch may come after its text.
        for glyph in frame.glyphs.iter().filter(|g| !matches!(g, FrameGlyph::Char { .. })) {
            self.glyph(glyph);
        }
        for glyph in frame.glyphs.iter().filter(|g| matches!(g, FrameGlyph::Char { .. })) {
            self.glyph(glyph);
        }
    }

    fn glyph(&mut self, glyph: &FrameGlyph) {
        let (ox, oy) = self.origin;
        {
            match glyph {
                FrameGlyph::Background { bounds, color } => {
                    let style = self.styles.intern(Style::plain(self.foreground, rgb(*color)));
                    self.grid.fill(ox + cells(bounds.x), oy + cells(bounds.y), cells(bounds.width), cells(bounds.height), style);
                }
                FrameGlyph::Stretch { x, y, width, height, bg, face_id, .. } => {
                    let style = self.style(*face_id, Some(rgb(*bg)));
                    self.grid.fill(ox + cells(*x), oy + cells(*y), cells(*width), cells(*height).max(1), style);
                }
                FrameGlyph::Char { char, composed, x, y, width, face_id, .. } => {
                    let style = self.style(*face_id, None);
                    let columns = u8::try_from(cells(*width).clamp(1, 2)).unwrap_or(1);
                    self.grid.put(ox + cells(*x), oy + cells(*y), *char, columns, style, composed.as_deref());
                }
                FrameGlyph::Border { x, y, width, height, color, .. } => {
                    // A window divider: GNU's terminal draws `|'.
                    let style = self.styles.intern(Style::plain(rgb(*color), self.default_background()));
                    for row in 0..cells(*height).max(1) {
                        for col in 0..cells(*width).max(1) {
                            self.grid.put(ox + cells(*x) + col, oy + cells(*y) + row, '|', 1, style, None);
                        }
                    }
                }
                // Fringes, scroll bars, images and surfaces: nothing a
                // text terminal shows.
                _ => {}
            }
        }
    }

    fn default_background(&self) -> Rgb {
        rgb(self.frame.background)
    }

    /// FACE's style, its background BG where a stretch gives its own.
    fn style(&mut self, face: FaceId, bg: Option<Rgb>) -> StyleId {
        if let Some(&id) = self.faces.get(&(face, bg)) {
            return id;
        }
        let style = match self.frame.faces.get(&face) {
            Some(published) => {
                let attributes = published.attributes;
                use romacs_display_protocol::face::UnderlineStyle as U;
                let underline = match published.underline_style {
                    U::None if attributes.contains(FaceAttributes::UNDERLINE) => Underline::Line,
                    U::None => Underline::None,
                    U::Line => Underline::Line,
                    U::Double => Underline::Double,
                    U::Wave => Underline::Wave,
                    U::Dotted => Underline::Dotted,
                    U::Dashed => Underline::Dashed,
                };
                let (mut fg, mut background) = (rgb(published.foreground), bg.unwrap_or_else(|| rgb(published.background)));
                if attributes.contains(FaceAttributes::INVERSE) { std::mem::swap(&mut fg, &mut background); }
                Style {
                    fg, bg: background,
                    bold: published.font_weight >= 600 || attributes.contains(FaceAttributes::BOLD),
                    italic: attributes.contains(FaceAttributes::ITALIC),
                    underline,
                    underline_color: published.underline_color.map(rgb),
                    strike: attributes.contains(FaceAttributes::STRIKE_THROUGH),
                }
            }
            None => Style::plain(self.foreground, bg.unwrap_or_else(|| self.default_background())),
        };
        let id = self.styles.intern(style);
        self.faces.insert((face, bg), id);
        id
    }
}

/// The selected window's cursor in LAYER, as a terminal shows it: GNU's
/// tty shows only the selected window's, and only a box, bar or hbar.
fn active_cursor(layer: &Layer<'_>) -> Option<Cursor> {
    let cursor = layer.frame.window_cursors.iter().find(|c| c.active)?;
    let shape = match cursor.style {
        CursorStyle::FilledBox | CursorStyle::Hollow => Shape::Block,
        CursorStyle::Bar(_) => Shape::Bar,
        CursorStyle::Hbar(_) => Shape::Underline,
    };
    let col = u16::try_from(layer.origin.0 + cells(cursor.x)).ok()?;
    let row = u16::try_from(layer.origin.1 + cells(cursor.y)).ok()?;
    Some(Cursor { col, row, shape })
}

/// A length in cells: the cell layout's pixels are whole cells.
fn cells(px: f32) -> i32 {
    px.round() as i32
}

/// The sRGB bytes of a (linear) layout colour.
pub fn rgb(color: Color) -> Rgb {
    [Color::linear_component_to_srgb_u8(color.r), Color::linear_component_to_srgb_u8(color.g), Color::linear_component_to_srgb_u8(color.b)]
}

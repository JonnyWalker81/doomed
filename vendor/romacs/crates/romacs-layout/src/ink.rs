//! How far a window's text may ink past its text area.
//!
//! A glyph's raster can leave its cell: the breathing mark of a capital
//! polytonic Greek letter or an icon's negative bearing on the left, an
//! italic's overhang on the right. A row's characters ink under the text
//! area widened into the room beside it the window has to itself, its
//! fringes and margins and a glass layer's unpainted padding, all but its
//! outermost pixel, where a border, a pane's edge or the layer's rim goes;
//! on each side the row is not cut on: scrolled on the left, truncated on
//! the right. Their face paint (backgrounds, boxes, decorations) and every
//! other glyph keep the text area's clip, and every position stays its.
use crate::px;
use romacs_display_protocol::{FrameGlyph, FrameGlyphBuffer, Rect};
use romacs_layout_input::WindowChrome;

/// Pixels beside a window's text area, left and right.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Room {
    pub left: f32,
    pub right: f32,
}

impl Room {
    /// The room CHROME's window has beside its text area: its margins and
    /// fringes and PADDING, the room beside its box no window owns, less
    /// the outermost pixel of each side.
    pub(crate) fn of(chrome: &WindowChrome, padding: Room) -> Room {
        let (left, right) = chrome.insets();
        let room = |inset: u32, padding: f32| (px::of(inset) + padding - 1.0).max(0.0);
        Room { left: room(left, padding.left), right: room(right, padding.right) }
    }
}

/// Let the characters of the row whose glyphs start at FROM in FRAME, laid
/// out in AREA, ink under AREA widened by ROOM on each side the row is not
/// cut on, SCROLLED on the left or TRUNCATED on the right, and their cells
/// keep within.
pub(crate) fn clip_row(frame: &mut FrameGlyphBuffer, from: usize, area: Rect, room: Room, scrolled: bool, truncated: bool) {
    let (mut left, mut right) = (!scrolled && room.left > 0.0, !truncated && room.right > 0.0);
    let end = frame.glyphs.len();
    for glyph in frame.glyphs.range(from..end) {
        let FrameGlyph::Char { x, width, clip_rect: Some(clip), .. } = glyph else { continue };
        if *clip != area { continue; }
        left &= *x >= area.x;
        right &= x + width <= area.x + area.width;
    }
    if !left && !right { return; }
    let (dl, dr) = (if left { room.left } else { 0.0 }, if right { room.right } else { 0.0 });
    let widened = Rect::new(area.x - dl, area.y, area.width + dl + dr, area.height);
    for at in from..end {
        if let FrameGlyph::Char { clip_rect: Some(clip), ink_clip, .. } = &mut frame.glyphs[at] && *clip == area { *ink_clip = Some(widened); }
    }
}

/// The padding beside each of WINDOWS a frame PADDING wide on every side
/// and WIDTH wide gives its ink: all of it, where a window's box meets it
/// with no divider between.
pub(crate) fn paddings(windows: &[romacs_layout_input::PlacedWindowSnapshot], width: u32, padding: u32) -> Vec<Room> {
    let room = px::of(padding);
    windows.iter().map(|placed| {
        let chrome = &placed.snapshot.chrome;
        let (left, right) = chrome.insets();
        let outer_left = i64::from(placed.x) - i64::from(left);
        let outer_right = i64::from(placed.x) + i64::from(placed.snapshot.width) + i64::from(right);
        Room {
            left: if padding > 0 && outer_left == i64::from(padding) { room } else { 0.0 },
            right: if padding > 0 && chrome.right_divider == 0 && outer_right == i64::from(width) - i64::from(padding) { room } else { 0.0 },
        }
    }).collect()
}

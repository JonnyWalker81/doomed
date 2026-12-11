//! The motion of the kinds a GPU draws over a block as vectors and masks
//! (`TextAnimationKind::overlaid`): the Romacs mark, a rule's light sweep,
//! a flash and a beacon.  Each is a pure function of its seconds of motion,
//! so the render thread's clock alone moves it, a one-shot kind knows when
//! it has settled (and asks for no more frames), and the renderer draws
//! whatever a frame samples.
//!
//! Such a block is placed where its anchor's character is laid: the row
//! the host placed it on (`TextAnimation::placed`'s RISE) and the column of
//! the glyph showing its byte (`row_byte`).  Without a GPU it is not drawn:
//! the block shows the text Lisp laid out there, its still frame.

use super::{TextAnimation, TextAnimationKind};
use crate::face::FaceAttributes;
use crate::frame_glyphs::{FrameGlyph, FrameGlyphBuffer};
use crate::types::{FaceId, Rect};
use std::f64::consts::TAU;
use std::time::Duration;

/// How the mark moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MarkStyle {
    /// A calm hold broken by crisp chromatic scanline bursts, the busy
    /// mark's timing (`crate::busy_logo`).
    Glitch,
    /// Breathing opacity with a slight shift toward the accent.
    Fade,
    /// Turning about its upright axis like a coin.
    Spin,
}

/// A one-shot rule sweep's length, and a looping one's cycle: its light
/// crosses the track again and again at one steady pace, with no rest.
pub const SWEEP: f64 = 0.65;
pub const LOOP_CYCLE: f64 = 1.3;
/// A flash's opacity at its start.
pub const FLASH_ALPHA: f32 = 0.30;
/// The beacon's breath, the mark's fade and spin periods, in seconds.
pub const BEACON_PERIOD: f64 = 2.2;
pub const MARK_PERIOD: f64 = 2.4;
/// The narrowest a spinning mark gets, as a share of its width: edge on
/// it still reads as a turned letter, never a one-pixel sliver.
pub const SPIN_FLOOR: f32 = 0.30;

/// T (0 to 1) eased in and out.
fn ease_in_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

/// A smooth 0 to 1 and back over PERIOD seconds, 0 at MOVED 0.
#[expect(clippy::cast_possible_truncation, reason = "a share from 0 to 1")]
fn breath(moved: f64, period: f64) -> f32 {
    (0.5 - 0.5 * (TAU * moved / period).cos()) as f32
}

/// How the mark shows after MOVED seconds of motion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkSample {
    /// A glitch burst's seed, during a burst.
    pub glitch: Option<u64>,
    /// Its opacity.
    pub alpha: f32,
    /// How far its colour has moved toward the accent (0 to 1).
    pub tint: f32,
    /// Its width as a share of its full width (a spin's foreshortening).
    pub width: f32,
    /// A specular glint's strength (0 to 1): near face-on in a spin, and a
    /// fainter shimmer as it passes edge on.
    pub glint: f32,
}

impl MarkSample {
    /// The still mark.
    pub const STILL: Self = Self { glitch: None, alpha: 1.0, tint: 0.0, width: 1.0, glint: 0.0 };

    /// STYLE's mark after MOVED seconds.
    #[must_use]
    #[expect(clippy::cast_possible_truncation, reason = "a share from 0 to 1")]
    pub fn at(style: MarkStyle, moved: f64) -> Self {
        match style {
            MarkStyle::Glitch => {
                Self { glitch: crate::busy_logo::BusyLogoSample::at(seconds(moved)).glitch, ..Self::STILL }
            }
            MarkStyle::Fade => {
                let b = breath(moved, MARK_PERIOD);
                Self { alpha: 0.55 + 0.45 * (1.0 - b), tint: 0.35 * b, ..Self::STILL }
            }
            MarkStyle::Spin => {
                let face = (TAU * moved / MARK_PERIOD).cos().abs() as f32;
                let edge = (1.0 - face).powi(6);
                Self { width: face.max(SPIN_FLOOR), alpha: 1.0 - 0.2 * edge, glint: 0.6 * face.powi(16) + 0.25 * edge, ..Self::STILL }
            }
        }
    }
}

fn seconds(moved: f64) -> Duration {
    Duration::from_secs_f64(moved.max(0.0))
}

/// Where a rule sweep's light is after MOVED seconds: its centre as a share
/// of the rule's length (it enters and leaves past either end), or None
/// once a one-shot sweep is over.  A one-shot sweep eases in and out; a
/// looping one moves at one pace, entering as it leaves, so it reads as
/// work going on.
#[must_use]
#[expect(clippy::cast_possible_truncation, reason = "a share of a rule's length")]
pub fn sweep_head(moved: f64, looping: bool) -> Option<f32> {
    if looping {
        return Some((-0.2 + 1.4 * moved.rem_euclid(LOOP_CYCLE) / LOOP_CYCLE) as f32);
    }
    (0.0..SWEEP).contains(&moved).then(|| (-0.2 + 1.4 * ease_in_out(moved / SWEEP)) as f32)
}

/// A flash's opacity after MOVED seconds of its DURATION (milliseconds):
/// from `FLASH_ALPHA` easing out to nothing.
#[must_use]
#[expect(clippy::cast_possible_truncation, reason = "a share from 0 to 1")]
pub fn flash_alpha(moved: f64, duration: u32) -> f32 {
    let d = f64::from(duration.max(1)) / 1000.0;
    let rest = 1.0 - (moved / d).clamp(0.0, 1.0);
    FLASH_ALPHA * (rest * rest * rest) as f32
}

/// The beacon's breath after MOVED seconds (0 to 1).
#[must_use]
pub fn beacon_pulse(moved: f64) -> f32 {
    breath(moved, BEACON_PERIOD)
}

impl TextAnimationKind {
    /// Whether a GPU draws it over its block as an overlay
    /// (`MotionOverlay`): a mark, a sweep, a flash or a beacon.
    #[must_use]
    pub fn overlaid(&self) -> bool {
        matches!(self, Self::Mark { .. } | Self::RuleSweep { .. } | Self::Flash { .. } | Self::Beacon { .. })
    }

    /// Whether its overlay covers its block's text, which is then taken out
    /// under it: all but a flash, which washes over the text.
    #[must_use]
    pub fn covers(&self) -> bool {
        self.overlaid() && !matches!(self, Self::Flash { .. })
    }

    /// The seconds after which it shows the same for good: a one-shot
    /// sweep's or a flash's length; None for one that goes on.
    #[must_use]
    pub fn settles_after(&self) -> Option<f64> {
        match *self {
            Self::RuleSweep { looping: false, .. } => Some(SWEEP),
            Self::Flash { duration_ms, .. } => Some(f64::from(duration_ms) / 1000.0),
            _ => None,
        }
    }

    /// The seconds from MOVED to its next frame at FPS frames a second;
    /// None once it has settled.  A glitching mark holds still between
    /// bursts.
    #[must_use]
    pub fn next_frame(&self, moved: f64, fps: u32) -> Option<f64> {
        if self.settles_after().is_some_and(|end| moved >= end) {
            return None;
        }
        let frame = 1.0 / f64::from(fps.max(1));
        match *self {
            Self::Mark { style: MarkStyle::Glitch, .. } => {
                Some(crate::busy_logo::BusyLogoSample::at(seconds(moved)).next.as_secs_f64().max(frame))
            }
            _ => Some(frame),
        }
    }
}

/// One overlay a frame draws over its glyphs: ANIMATION's KIND in RECT
/// (frame pixels), cut to CLIP, MOVED seconds into its motion, or its still
/// form when STILL.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionOverlay {
    pub kind: TextAnimationKind,
    pub rect: Rect,
    pub clip: Option<Rect>,
    /// The height of the row the block is laid out on, for a kind drawn
    /// along its first row.
    pub row_height: f32,
    pub moved: f64,
    pub still: bool,
}

impl TextAnimation {
    /// Its block in FRAME, placed where its anchor's character is laid
    /// (`row_byte` on the row its RISE names), as wide as its columns are
    /// laid out in its own window (`Self::laid_width`), with the clip of
    /// that character's glyph and its row's height; None where FRAME does
    /// not show it.
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "a block is a few rows tall")]
    pub fn anchored_block(&self, frame: &FrameGlyphBuffer) -> Option<(Rect, Option<Rect>, f32)> {
        let (top, height) = self.rise?;
        let byte = self.row_byte?;
        let (x, y, width, clip) = frame.glyphs.iter().find_map(|glyph| match glyph {
            FrameGlyph::Char { slot_id, row_role, x, y, width, clip_rect, byte: Some(b), .. }
                if *b == byte && row_role.is_text_row() && slot_id.window_id.get().cast_unsigned() == self.window
                    && *y > top - 0.5 && *y < top + height.max(1.0) => Some((*x, *y, *width, *clip_rect)),
            _ => None,
        })?;
        let rect = Rect::new(x, top, self.laid_width(frame, (x, y), width), height * self.rows.max(1) as f32);
        Some((rect, clip, height))
    }

    /// The width its COLS columns take in its window's row of FRAME from
    /// the anchor glyph at (X, Y), CELL wide: up to the right edge of its
    /// COLS-th column from it, each column past the row's last glyph a CELL
    /// more.  A character is a column; a stretch (a tab, a space of a set
    /// width) as many as its width holds CELLs, so a block over a tab ends
    /// where its last character does.  A window's text scale, not the
    /// frame's first window, sizes its columns.
    #[expect(clippy::cast_precision_loss, reason = "a block is a few cells across")]
    fn laid_width(&self, frame: &FrameGlyphBuffer, (x, y): (f32, f32), cell: f32) -> f32 {
        let mut row: Vec<(f32, f32, bool)> = frame.glyphs.iter().filter_map(|glyph| match glyph {
            FrameGlyph::Char { slot_id, row_role, x: gx, y: gy, width, .. }
            | FrameGlyph::Stretch { slot_id, row_role, x: gx, y: gy, width, .. }
                if row_role.is_text_row() && slot_id.window_id.get().cast_unsigned() == self.window
                    && (gy - y).abs() < 0.5 && *gx >= x => Some((*gx, gx + width, matches!(glyph, FrameGlyph::Stretch { .. }))),
            _ => None,
        }).collect();
        row.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut left = self.cols.max(1) as f32;
        let mut right = x;
        for (gx, end, stretch) in row {
            if left <= 0.0 { break; }
            let columns = if stretch { ((end - gx) / cell.max(1.0)).round().max(1.0) } else { 1.0 };
            right = if columns > left { gx + left * cell } else { end };
            left -= columns;
        }
        right - x + cell * left.max(0.0)
    }

    /// Its overlay in FRAME after MOVED seconds, still where STILL; None
    /// for a kind not overlaid or a block FRAME does not show.
    #[must_use]
    pub fn overlay(&self, frame: &FrameGlyphBuffer, moved: f64, still: bool) -> Option<MotionOverlay> {
        if !self.kind.overlaid() {
            return None;
        }
        let (rect, clip, row_height) = self.anchored_block(frame)?;
        Some(MotionOverlay { kind: self.kind.clone(), rect, clip, row_height, moved, still })
    }
}

/// Take WINDOW's text cells inside RECT out of FRAME for an overlay drawn
/// over them, as `super::clear` takes out a scene's block: a cell whose face
/// paints nothing past the frame's background goes, any other is blanked.
pub fn clear_within(frame: &mut FrameGlyphBuffer, window: u64, rect: Rect) {
    let inside = |glyph: &FrameGlyph| match glyph {
        FrameGlyph::Char { slot_id, row_role, x, y, width, height, .. } => {
            row_role.is_text_row() && slot_id.window_id.get().cast_unsigned() == window
                && x + width / 2.0 > rect.x && x + width / 2.0 < rect.right()
                && y + height / 2.0 > rect.y && y + height / 2.0 < rect.bottom()
        }
        _ => false,
    };
    let plain = plain_faces(frame);
    frame.retain_glyphs(|glyph| !(inside(glyph) && char_face(glyph).is_some_and(|id| plain.contains(&id))));
    for glyph in &mut frame.glyphs {
        if inside(glyph) && let FrameGlyph::Char { char, .. } = glyph { *char = ' '; }
    }
}

/// The faces of FRAME that paint nothing past its own background.
pub(super) fn plain_faces(frame: &FrameGlyphBuffer) -> std::collections::HashSet<FaceId> {
    let decorated = FaceAttributes::UNDERLINE | FaceAttributes::OVERLINE | FaceAttributes::STRIKE_THROUGH
        | FaceAttributes::INVERSE | FaceAttributes::BOX;
    let background = frame.background;
    frame.faces.iter()
        .filter(|(_, face)| face.background == background && !face.attributes.intersects(decorated)
                && face.stipple.is_none() && face.background_gradient.is_none())
        .map(|(id, _)| *id).collect()
}

fn char_face(glyph: &FrameGlyph) -> Option<FaceId> {
    match glyph {
        FrameGlyph::Char { face_id, .. } => Some(*face_id),
        _ => None,
    }
}

#[cfg(test)]
#[path = "motion_tests.rs"]
mod tests;

//! Text animations: a block of a window's character cells that the render
//! thread redraws frame after frame, over the glyphs the evaluator laid
//! out, with no evaluator work per frame.  Lisp registers one with its
//! parameters (lisp/ui/romacs-animate.el) and changes it only when they
//! change; the render thread keeps the clock, the motion time and the
//! frames.
use crate::face::Face;
use crate::frame_glyphs::{DisplaySlotId, FrameGlyph, FrameGlyphBuffer};
use crate::types::{Color, FaceId};

mod motion;
pub use motion::{BEACON_PERIOD, LOOP_CYCLE, MARK_PERIOD, SPIN_FLOOR, MarkSample, MarkStyle, MotionOverlay, SWEEP, beacon_pulse, clear_within, flash_alpha, sweep_head};

/// One animation over window WINDOW's text: its ROWS by COLS cells,
/// whose first row is the window's visual row TOP (negative when scrolled
/// above it), starting at column 0; an overlaid kind's at its anchor's
/// character (`motion`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TextAnimation {
    /// The window, as its glyphs name it.
    pub window: u64,
    pub top: i32,
    pub cols: u32,
    pub rows: u32,
    /// Where its block starts, a byte of the text the window published,
    /// for a kind the host places on the row its layout lays that byte on
    /// (`Self::placed`); None for one placed by TOP as counted.
    pub anchor: Option<usize>,
    /// Its laid row's top and height in the frame, in pixels, once the
    /// host placed it: rows of other heights or blank ones before it make
    /// its row in the glyph grid no count of laid rows.
    pub rise: Option<(f32, f32)>,
    /// Its anchor's byte from the start of that laid row, once placed: the
    /// column an overlaid kind starts at (`Self::anchored_block`).
    #[serde(default)]
    pub row_byte: Option<u32>,
    pub fps: u32,
    /// Whether it moves; else it shows the frame it reached.
    pub moving: bool,
    /// Motion is off (`romacs-animation' reduced or nil): it shows its
    /// still frame, not the frame it reached.
    pub still: bool,
    pub kind: TextAnimationKind,
}

/// What draws the cells.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum TextAnimationKind {
    /// The Romacs mark and wordmark (romacs-logo) in cells CELL_ASPECT as
    /// wide as high, a sweep of light crossing them.  A new EPOCH starts
    /// the motion over.
    Logo {
        cell_aspect: f64,
        epoch: u64,
        colours: LogoColours,
    },
    /// A thread in one row whose motion says how a piece of work goes
    /// (romacs_logo::working), BEATS its progress, in COLOUR.  A new EPOCH
    /// starts it over; a new WORK or more BEATS go on from where it was.
    Working {
        work: romacs_logo::working::Work,
        beats: u64,
        epoch: u64,
        colour: [u8; 3],
        /// The bead's: the text's own colour.
        bead: [u8; 3],
    },
    /// The Romacs mark (`romacs_logo::status_icon_path`) fitted to the
    /// block, in COLOUR, moving in STYLE with touches of ACCENT.  A new
    /// EPOCH starts the motion over.
    Mark { style: MarkStyle, epoch: u64, colour: [u8; 3], accent: [u8; 3] },
    /// A hairline along the block's first row in COLOUR that a light in
    /// ACCENT sweeps left to right: once per EPOCH, then still, or over and
    /// over while LOOPING.
    RuleSweep { epoch: u64, colour: [u8; 3], accent: [u8; 3], looping: bool },
    /// A wash of COLOUR over the block fading out over `duration_ms`, once
    /// per EPOCH.
    Flash { epoch: u64, colour: [u8; 3], duration_ms: u32 },
    /// A dot in COLOUR at the block's centre, breathing a soft halo.
    Beacon { epoch: u64, colour: [u8; 3] },
}

/// The colours the logo takes from the theme: the mark's light (the
/// `romacs-landing-mark' face's foreground) and the wordmark's (the
/// `romacs-landing-word' face's).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LogoColours {
    pub mark: [u8; 3],
    pub word: [u8; 3],
}

impl Default for LogoColours {
    /// The stock theme's: its accent and the logo's own wordmark grey.
    fn default() -> Self {
        let word = romacs_logo::WORDMARK_COLOUR;
        Self {
            mark: [0xd4, 0x8a, 0x20],
            word: [(word >> 16) as u8, (word >> 8) as u8, word as u8],
        }
    }
}

impl TextAnimationKind {
    /// Whether the display draws it as a page scene on a GPU: the logo
    /// alone; an overlaid kind is drawn over its block (`Self::overlaid`),
    /// a working thread as its cells.
    pub fn scened(&self) -> bool {
        matches!(self, Self::Logo { .. })
    }

    /// Its EPOCH: a new one starts its motion over.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        match *self {
            Self::Logo { epoch, .. } | Self::Working { epoch, .. } | Self::Mark { epoch, .. }
            | Self::RuleSweep { epoch, .. } | Self::Flash { epoch, .. } | Self::Beacon { epoch, .. } => epoch,
        }
    }
}

impl TextAnimation {
    /// This animation placed on the window's laid-out rows, ROWS their
    /// starts (bytes of its published text, in order), tops (pixels below
    /// ORIGIN_Y, the text area's top in the frame) and heights, END the byte after
    /// its last shown character: its TOP and RISE the row ANCHOR is on.  None when the rows do not show it; itself when
    /// it has no anchor.
    pub fn placed(&self, rows: &[(usize, f32, f32)], end: usize, origin_y: f32) -> Option<Self> {
        let Some(anchor) = self.anchor else { return Some(self.clone()) };
        if anchor >= end && Some(anchor) != rows.last().map(|r| r.0) { return None; }
        let row = rows.iter().rposition(|&(start, ..)| start <= anchor)?;
        let (_, y, height) = rows[row];
        let row_byte = u32::try_from(anchor.saturating_sub(rows[row].0)).ok();
        Some(Self { top: i32::try_from(row).ok()?, rise: Some((origin_y + y, height)), row_byte, ..self.clone() })
    }

    /// Whether NEXT continues this one's motion rather than restarting it:
    /// the same kind in the same epoch.
    pub fn continues(&self, next: &Self) -> bool {
        std::mem::discriminant(&self.kind) == std::mem::discriminant(&next.kind) && self.kind.epoch() == next.kind.epoch()
    }

    /// The cells after MOVED seconds of motion, each a character and its
    /// colour (none for an empty cell).
    pub fn cells(&self, moved: f64) -> Vec<romacs_logo::Cell> {
        let rgb = |[r, g, b]: [u8; 3]| (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
        match self.kind {
            TextAnimationKind::Logo { cell_aspect, .. } => {
                let view = romacs_logo::View {
                    cols: self.cols as usize,
                    rows: self.rows as usize,
                    cell_aspect,
                };
                if view.valid() {
                    romacs_logo::frame(view, moved)
                } else {
                    vec![]
                }
            }
            TextAnimationKind::Working { work, beats, colour, bead, .. } => {
                romacs_logo::working::thread(self.cols as usize, work, beats, rgb(colour), rgb(bead), moved)
            }
            // Drawn over the block, never as cells (`Self::overlay`).
            TextAnimationKind::Mark { .. } | TextAnimationKind::RuleSweep { .. }
            | TextAnimationKind::Flash { .. } | TextAnimationKind::Beacon { .. } => vec![],
        }
    }
}

/// Put CELLS (rows of ANIMATION's columns) over FRAME's glyphs for
/// ANIMATION's block: each cell's character in its colour, a new face like
/// the one the evaluator laid the block out in with that foreground; an
/// empty cell in that face.  A character takes, in its new face, the
/// font and glyph layout resolved for it in the evaluator's frame (a
/// fallback font where the face's own lacks it).  A cell the evaluator
/// laid out no glyph for gets one like its row's others.
///
/// Slots count rows and columns from the frame's corner, so the block is
/// placed from the window's first text row and column: those of its text
/// glyphs, which the evaluator lays out for every cell of the block.
pub fn paint(frame: &mut FrameGlyphBuffer, animation: &TextAnimation, cells: &[romacs_logo::Cell]) {
    let (cols, rows) = (animation.cols as usize, animation.rows as usize);
    if cols == 0 || cells.len() != cols * rows {
        return;
    }
    let in_window = |glyph: &FrameGlyph| text_slot(glyph, animation);
    let Some((first_row, first_col)) = origin(frame, animation) else {
        return;
    };
    let block = |slot: &DisplaySlotId| cell_of(animation, (first_row, first_col), slot);
    // Each cell's glyph, and one glyph per row to model missing cells on.
    let mut at: Vec<Option<usize>> = vec![None; cells.len()];
    let mut model: Vec<Option<usize>> = vec![None; rows];
    for (i, glyph) in frame.glyphs.iter().enumerate() {
        if let Some(slot_id) = in_window(glyph)
            && let Some(cell) = block(&slot_id)
        {
            at[cell] = Some(i);
            model[cell / cols].get_or_insert(i);
        }
    }
    let Some(base) = model
        .iter()
        .flatten()
        .next()
        .and_then(|&i| face_of(&frame.glyphs[i]))
    else {
        return;
    };
    let Some(face) = frame.faces.get(&base).cloned() else {
        return;
    };
    let mut next = frame
        .faces
        .keys()
        .map(|id| id.get())
        .max()
        .unwrap_or(0)
        .max(crate::face::FIRST_DYNAMIC_FACE_ID)
        + 1;
    let mut coloured: Vec<(u32, FaceId)> = vec![];
    // Every character's font and glyph as the evaluator's frame resolved it.
    let mut resolved: std::collections::HashMap<char, crate::font::ResolvedCharGlyph> =
        std::collections::HashMap::new();
    for glyphs in frame.char_fonts.values() {
        for (&c, &glyph) in glyphs {
            resolved.entry(c).or_insert(glyph);
        }
    }
    let char_width = frame.char_width;
    for (cell, &(ch, colour)) in cells.iter().enumerate() {
        let index = match at[cell] {
            Some(index) => index,
            None => {
                let Some(model) = model[cell / cols] else {
                    continue;
                };
                let mut glyph = frame.glyphs[model].clone();
                if let FrameGlyph::Char { x, slot_id, .. } = &mut glyph {
                    let col = first_col + (cell % cols) as u16;
                    *x += (f32::from(col) - f32::from(slot_id.col)) * char_width;
                    slot_id.col = col;
                }
                frame.glyphs.push(glyph);
                frame.glyphs.len() - 1
            }
        };
        let face_id = match colour {
            None => base,
            Some(rgb) => match coloured.iter().find(|(c, _)| *c == rgb) {
                Some(&(_, id)) => id,
                None => {
                    let id = FaceId::new(next);
                    next += 1;
                    frame.faces.insert(
                        id,
                        Face {
                            id,
                            foreground: Color::from_pixel(rgb),
                            ..face.clone()
                        },
                    );
                    coloured.push((rgb, id));
                    id
                }
            },
        };
        if let FrameGlyph::Char {
            char,
            face_id: glyph_face,
            ..
        } = &mut frame.glyphs[index]
        {
            *char = ch;
            *glyph_face = face_id;
        }
        if face_id != base
            && let Some(&glyph) = resolved.get(&ch)
        {
            frame
                .char_fonts
                .entry(face_id)
                .or_default()
                .insert(ch, glyph);
        }
    }
}

/// GLYPH's slot, when it is a text cell of ANIMATION's window.
fn text_slot(glyph: &FrameGlyph, animation: &TextAnimation) -> Option<DisplaySlotId> {
    match glyph {
        FrameGlyph::Char {
            slot_id,
            row_role,
            composed: None,
            ..
        } if row_role.is_text_row() && slot_id.window_id.get() as u64 == animation.window => Some(*slot_id),
        _ => None,
    }
}

/// ANIMATION as FRAME shows it: a working thread only where
/// its own cells are, from a glyph row within the laid row the host
/// placed it on (`TextAnimation::placed`'s RISE: a taller glyph on its
/// line moves its text down within that row) whose cells, and those of
/// the block's rows below it, all hold its still frame's kind of
/// character (braille), so it never paints
/// over text not its own (a line-number gutter, a wrapped line); none
/// while motion is off, the evaluator's still frame showing alone.  Any
/// other kind as it is.
pub fn located(frame: &FrameGlyphBuffer, animation: &TextAnimation) -> Option<TextAnimation> {
    if let TextAnimationKind::Logo { .. } = animation.kind {
        return Some(animation.clone());
    }
    if animation.still {
        return None;
    }
    let (first_row, first_col) = origin(frame, animation)?;
    let (top, height) = animation.rise?;
    let ours = |c: char| ('\u{2800}'..='\u{28ff}').contains(&c);
    // The glyph rows within that laid row, and the cells of its kind of
    // character, by row and column from the window's first.
    let mut rows: Vec<u32> = vec![];
    let mut owned = std::collections::HashSet::new();
    for glyph in &frame.glyphs {
        if let FrameGlyph::Char { slot_id, char, y, row_role, composed: None, .. } = glyph
            && row_role.is_text_row()
            && slot_id.window_id.get() as u64 == animation.window
        {
            if *y > top - 0.5 && *y < top + height.max(1.0) { rows.push(slot_id.row); }
            if ours(*char) { owned.insert((slot_id.row, u32::from(slot_id.col - first_col))); }
        }
    }
    rows.sort_unstable();
    rows.dedup();
    let row = rows.into_iter().find(|&row| {
        (0..animation.rows).all(|r| (0..animation.cols).all(|col| owned.contains(&(row + r, col))))
    })?;
    let top = i32::try_from(i64::from(row) - i64::from(first_row)).ok()?;
    Some(TextAnimation { top, ..animation.clone() })
}

/// ANIMATION's window's first text row and column in FRAME, where its
/// block is placed from.
fn origin(frame: &FrameGlyphBuffer, animation: &TextAnimation) -> Option<(u32, u16)> {
    frame.glyphs.iter().filter_map(|glyph| text_slot(glyph, animation)).fold(None, |origin: Option<(u32, u16)>, slot| {
        Some(origin.map_or((slot.row, slot.col), |(r, c)| (r.min(slot.row), c.min(slot.col))))
    })
}

/// SLOT's cell in ANIMATION's block placed from ORIGIN, if it is in it.
fn cell_of(animation: &TextAnimation, (first_row, first_col): (u32, u16), slot: &DisplaySlotId) -> Option<usize> {
    let (cols, rows) = (animation.cols as usize, animation.rows as usize);
    let row = i64::from(slot.row) - i64::from(first_row) - i64::from(animation.top);
    let col = usize::from(slot.col).checked_sub(usize::from(first_col))?;
    ((0..rows as i64).contains(&row) && col < cols).then(|| row as usize * cols + col)
}

/// Clear ANIMATION's block in FRAME for a scene drawn over it: a cell
/// whose face paints nothing past the frame's own background (its
/// background, and no box, line, inverse video, stipple or gradient) is
/// taken out; any other is blanked, its face kept, as `paint` with blank
/// cells does.  The same pixels as blanking every cell, and a frame of the
/// block's other glyphs alone where its faces are plain, not a glyph for
/// every one of its cells.
pub fn clear(frame: &mut FrameGlyphBuffer, animation: &TextAnimation) {
    let Some(origin) = origin(frame, animation) else { return };
    let in_block = |glyph: &FrameGlyph| text_slot(glyph, animation).and_then(|slot| cell_of(animation, origin, &slot)).is_some();
    let plain = motion::plain_faces(frame);
    frame.retain_glyphs(|glyph| !(in_block(glyph) && face_of(glyph).is_some_and(|id| plain.contains(&id))));
    for glyph in &mut frame.glyphs {
        if in_block(glyph) && let FrameGlyph::Char { char, .. } = glyph { *char = ' '; }
    }
}

fn face_of(glyph: &FrameGlyph) -> Option<FaceId> {
    match glyph {
        FrameGlyph::Char { face_id, .. } => Some(*face_id),
        _ => None,
    }
}

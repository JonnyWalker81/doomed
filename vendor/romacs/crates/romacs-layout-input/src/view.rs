//! Pure layout input views and query/reply types (motion r3).
//!
//! `TextView` is an object-safe read interface over buffer or slice text using
//! borrowed `Slice` chunks (mirroring `romacs_store::chunk::Slice`) and
//! caller-owned scratch vectors. `WindowCtx` borrows window and font state so
//! pure layout queries allocate no snapshots or face tables.
use crate::{
    Face, FaceRun, FontAlternativeState, FontSelectionState, FontsetState, Goal, Hscroll,
    InlineImage, LineNumbers, LineWrap, NoFont, PointPlace, Row, Stretch, TextSlice,
};
use std::ops::Range;
use std::sync::Arc;

/// A borrowed slice of a text's bytes, tagged by its kind, mirroring
/// `romacs_store::chunk::Slice`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slice<'a> {
    /// Valid UTF-8 (equal to GNU's internal bytes).
    Utf8(&'a str),
    /// Raw octets: in a multibyte buffer `< 0x80` has width 1 and `>= 0x80`
    /// has width 2 (code `0x3FFF00 + b`).
    Raw(&'a [u8]),
    /// Verbatim GNU internal multibyte bytes for non-Unicode characters
    /// (lone surrogates `#xD800..=#xDFFF` or `#x110000..=#x1FFFFF`).
    Verbatim(&'a [u8]),
}

/// Object-safe read view of text for pure layout functions.
///
/// All byte offsets are in the view's coordinate space within `bounds()`.
/// Scratch `&mut Vec` sinks avoid steady-state allocations and keep the trait
/// usable through `dyn LayoutHost`.
pub trait TextView {
    /// Accessible byte range (`BEGV..ZV` for a buffer, `0..len` for a slice).
    fn bounds(&self) -> Range<usize>;
    /// Append borrowed slices covering `range` (within `bounds()`, on char boundaries).
    fn slices<'a>(&'a self, range: Range<usize>, out: &mut Vec<Slice<'a>>);
    /// First newline byte offset in `at..limit`.
    fn newline_after(&self, at: usize, limit: usize) -> Option<usize>;
    /// Last newline byte offset in `limit..at`.
    fn newline_before(&self, at: usize, limit: usize) -> Option<usize>;
    /// Append face runs overlapping `range`, with byte offsets in view coordinates.
    fn face_runs(&self, range: Range<usize>, out: &mut Vec<FaceRun>);
    /// Largest character boundary at or before `at`, clamped to `bounds()`.
    fn floor_char_boundary(&self, at: usize) -> usize {
        let b = self.bounds();
        at.clamp(b.start, b.end)
    }
    /// Append stretches inside `range`.
    fn stretches(&self, _range: Range<usize>, _out: &mut Vec<Stretch>) {}
    /// Append inline images inside `range`.
    fn images(&self, _range: Range<usize>, _out: &mut Vec<InlineImage>) {}
    /// Append wrap-flip byte offsets inside `range`.
    fn wrap_flips(&self, _range: Range<usize>, _out: &mut Vec<usize>) {}
}

/// Static table of every single octet, so `SliceView` can borrow `Slice::Raw`.
const RAW_BYTE_TABLE: [u8; 256] = {
    let (mut t, mut i) = ([0u8; 256], 0);
    while i < 256 { t[i] = i as u8; i += 1; }
    t
};

/// Stand-in `TextView` over a `TextSlice` and optional display-element tables
/// from a `WindowSnapshot` or `ShownText`.
#[derive(Clone, Copy, Debug)]
pub struct SliceView<'a> {
    pub text: &'a TextSlice,
    pub stretches: &'a [Stretch],
    pub images: &'a [InlineImage],
    pub wrap_flips: &'a [u32],
}

impl<'a> SliceView<'a> {
    /// A view over `text` with no stretches, images or wrap flips.
    #[must_use]
    pub const fn new(text: &'a TextSlice) -> Self {
        Self { text, stretches: &[], images: &[], wrap_flips: &[] }
    }

    /// A view over `text` with display elements from a snapshot or `ShownText`.
    #[must_use]
    pub const fn with_elements(
        text: &'a TextSlice,
        stretches: &'a [Stretch],
        images: &'a [InlineImage],
        wrap_flips: &'a [u32],
    ) -> Self {
        Self { text, stretches, images, wrap_flips }
    }
}

impl TextView for SliceView<'_> {
    fn bounds(&self) -> Range<usize> { 0..self.text.utf8.len() }

    fn slices<'a>(&'a self, range: Range<usize>, out: &mut Vec<Slice<'a>>) {
        let utf8 = &self.text.utf8;
        let end = range.end.min(utf8.len());
        let start = range.start.min(end);
        if start == end { return; }
        if self.text.raw.is_empty() {
            out.push(Slice::Utf8(&utf8[start..end]));
            return;
        }
        let first = self.text.raw.partition_point(|&b| (b as usize) < start);
        let mut cursor = start;
        for &raw_pos in &self.text.raw[first..] {
            let at = raw_pos as usize;
            if at >= end { break; }
            if at > cursor { out.push(Slice::Utf8(&utf8[cursor..at])); }
            if let Some(ch) = utf8[at..end].chars().next() {
                let clen = ch.len_utf8();
                if clen == 2 && (0x80..=0xFF).contains(&(ch as u32)) {
                    let b = ch as usize;
                    out.push(Slice::Raw(&RAW_BYTE_TABLE[b..=b]));
                } else {
                    out.push(Slice::Verbatim(&utf8.as_bytes()[at..at + clen]));
                }
                cursor = at + clen;
            }
        }
        if cursor < end { out.push(Slice::Utf8(&utf8[cursor..end])); }
    }

    fn newline_after(&self, at: usize, limit: usize) -> Option<usize> {
        let end = limit.min(self.text.utf8.len());
        if at >= end { return None; }
        memchr::memchr(b'\n', &self.text.utf8.as_bytes()[at..end]).map(|i| at + i)
    }

    fn newline_before(&self, at: usize, limit: usize) -> Option<usize> {
        let end = at.min(self.text.utf8.len());
        if limit >= end { return None; }
        memchr::memrchr(b'\n', &self.text.utf8.as_bytes()[limit..end]).map(|i| limit + i)
    }

    fn face_runs(&self, range: Range<usize>, out: &mut Vec<FaceRun>) {
        if range.start >= range.end || self.text.face_runs.is_empty() { return; }
        let first = self.text.face_runs.partition_point(|r| r.bytes.end <= range.start);
        for run in &self.text.face_runs[first..] {
            if run.bytes.start >= range.end { break; }
            let from = run.bytes.start.max(range.start);
            let to = run.bytes.end.min(range.end);
            if from < to { out.push(FaceRun { bytes: from..to, face: run.face }); }
        }
    }

    fn floor_char_boundary(&self, at: usize) -> usize {
        let mut pos = at.min(self.text.utf8.len());
        while pos > 0 && !self.text.utf8.is_char_boundary(pos) { pos -= 1; }
        pos
    }

    fn stretches(&self, range: Range<usize>, out: &mut Vec<Stretch>) {
        if self.stretches.is_empty() || range.start >= range.end { return; }
        let first = self.stretches.partition_point(|s| s.byte < range.start);
        for s in &self.stretches[first..] {
            if s.byte >= range.end { break; }
            out.push(*s);
        }
    }

    fn images(&self, range: Range<usize>, out: &mut Vec<InlineImage>) {
        if self.images.is_empty() || range.start >= range.end { return; }
        let first = self.images.partition_point(|i| i.byte < range.start);
        for img in &self.images[first..] {
            if img.byte >= range.end { break; }
            out.push(*img);
        }
    }

    fn wrap_flips(&self, range: Range<usize>, out: &mut Vec<usize>) {
        if self.wrap_flips.is_empty() || range.start >= range.end { return; }
        let first = self.wrap_flips.partition_point(|&b| (b as usize) < range.start);
        for &b in &self.wrap_flips[first..] {
            let at = b as usize;
            if at >= range.end { break; }
            out.push(at);
        }
    }
}

/// Borrowed window and font context for pure layout queries over `TextView`.
#[derive(Clone, Copy, Debug)]
pub struct WindowCtx<'a> {
    pub window_id: u64,
    pub width: u32,
    pub body_height: f32,
    pub vscroll_px: u32,
    pub hscroll: Hscroll,
    pub wrap: LineWrap,
    pub tab_width: u32,
    pub left_fringe: u32,
    pub right_fringe: u32,
    pub line_glyphs: [Option<char>; 2],
    pub line_numbers: Option<&'a LineNumbers>,
    /// `WindowSnapshot::wrap_prefixes'.
    pub wrap_prefixes: &'a [(usize, u16)],
    pub faces: &'a [Face],
    pub point_byte: Option<usize>,
    pub font_selection: FontSelectionState,
    pub font_alternatives: &'a FontAlternativeState,
    pub fontsets: &'a Arc<FontsetState>,
    pub no_font: &'a NoFont,
}

/// Pure layout query dispatched through `LayoutHost::query`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Query {
    /// Step `n` screen rows from `from` (positive down, negative up).
    /// When `row_start` is true, `from` is already a row start; when `anchor`
    /// is `Some(a)`, `a` is a row start inside `from`'s line (e.g. window start).
    Rows { from: usize, n: i64, anchor: Option<usize>, row_start: bool },
    /// Lay out rows from `from` through `to`, stopping once `y >= y_limit` if set.
    RowsBetween { from: usize, to: usize, y_limit: Option<f32> },
    /// Find the byte offset at `goal` on the single row starting at `row_start`.
    PositionAt { row_start: usize, goal: Goal },
    /// Hit-test text-area coordinates `(x, y)` in a window starting at `win_start`.
    PositionAtXy { win_start: usize, x: f32, y: f32 },
    /// Place `pos` on its row (`PointPlace`).
    XOf { pos: usize },
    /// Visibility and cursor rectangle of `pos` (or the last visible row if
    /// `None`) in a window starting at `start`.
    Visible { start: usize, pos: Option<usize> },
    /// Window start `n` screen rows below (`n > 0`) or above (`n < 0`) `from`
    /// (or `from`'s own row start when `n == 0`).
    StartForRows { from: usize, n: i64 },
    /// Window start putting `pos` on visual row `row` (0-based from top,
    /// negative from bottom, or `None` for the middle), respecting `margin` px.
    /// Returns `None` when a negative `row` asks for more below `pos` than fits.
    Centre { pos: usize, row: Option<i64>, margin: f32 },
    /// Point visibility rule: keep `start` when `pos` is fully shown inside
    /// `margin` px; else scroll just enough when within a window's height (or
    /// `never_centre`) and centre otherwise; when `force_start` is true, keep
    /// `start` and move `pos` to the nearest shown row inside `margin`.
    JustVisible { start: usize, pos: usize, margin: f32, force_start: bool, never_centre: bool },
}

/// Answer to a `Query`.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Rows(MotionRows),
    RowsBetween(SpanRows),
    PositionAt(usize),
    PositionAtXy(Option<PlacedPos>),
    XOf(PointPlace),
    Visible(Option<PlacedPos>),
    Start(usize),
    Centre(Option<usize>),
    JustVisible(Visibility),
}

/// Result of `Query::JustVisible`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Visibility {
    /// New window start byte (unchanged when `pos` already shows or `force_start`).
    pub start: usize,
    /// New point byte (only differs from input `pos` under `force_start`).
    pub point: usize,
    /// True when the window's vertical scroll should be zeroed.
    pub clear_vscroll: bool,
}

/// Result of `Query::Rows`: the row reached after stepping `n` screen rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionRows {
    /// Byte offset of the reached row's start (or `bounds.end` past the last row).
    pub pos: usize,
    /// Signed count of screen rows actually moved.
    pub moved: i64,
    /// Height of the reached row in pixels.
    pub height: f32,
    /// Start byte of the row immediately after `pos` when stepping forward, if any.
    pub next: Option<usize>,
}

/// Result of `Query::RowsBetween`.
#[derive(Clone, Debug, PartialEq)]
pub struct SpanRows {
    /// Laid-out rows from `from` through `to` (or `y_limit`).
    pub rows: Vec<Row>,
    /// Widest row width in pixels.
    pub widest: f32,
    /// Total height of laid-out rows in pixels.
    pub height: f32,
    /// Byte offset after the last laid-out row (next row's start, or `to`).
    pub end: usize,
}

/// Result of `Query::Visible` and `Query::PositionAtXy`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedPos {
    /// Target or hit byte offset in view coordinates.
    pub byte: usize,
    /// Byte offset where the row starts in view coordinates.
    pub row_start: usize,
    /// Row top relative to the text-area top (negative when vscrolled).
    pub row_y: f32,
    /// Row height in pixels.
    pub row_height: f32,
    /// 0-based visual row index from the window start.
    pub vpos: usize,
    /// Cursor/glyph rectangle `[x, y, width, height]` from text-area top-left.
    pub rect: [f32; 4],
    /// Row-local text-relative x in pixels (excluding gutter and hscroll).
    pub text_x: f32,
    /// Position is scrolled off the left edge of its truncated row.
    pub left_hidden: bool,
    /// Position lies past the truncated right edge of its row.
    pub right_hidden: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FaceHandle;

    #[test]
    fn slice_view_reads_slices_newlines_and_runs() {
        let slice = TextSlice {
            utf8: "ab\ncdé\nf".into(),
            face_runs: vec![
                FaceRun { bytes: 0..2, face: FaceHandle(1) },
                FaceRun { bytes: 3..7, face: FaceHandle(2) },
            ],
            raw: vec![5],
            extends: vec![],
        };
        let view = SliceView::new(&slice);
        assert_eq!(view.bounds(), 0..slice.utf8.len());
        assert_eq!(view.newline_after(0, 9), Some(2));
        assert_eq!(view.newline_after(3, 9), Some(7));
        assert_eq!(view.newline_before(7, 0), Some(2));
        assert_eq!(view.newline_before(9, 0), Some(7));
        let mut out = vec![];
        view.slices(3..7, &mut out);
        assert_eq!(out, vec![Slice::Utf8("cd"), Slice::Raw(&[0xe9])]);
        let mut runs = vec![];
        view.face_runs(1..5, &mut runs);
        assert_eq!(runs, vec![
            FaceRun { bytes: 1..2, face: FaceHandle(1) },
            FaceRun { bytes: 3..5, face: FaceHandle(2) },
        ]);
        assert_eq!(view.floor_char_boundary(6), 5);

        let verb_slice = TextSlice { utf8: "a\u{e800}b".into(), face_runs: vec![], raw: vec![1], extends: vec![] };
        let verb_view = SliceView::new(&verb_slice);
        out.clear();
        verb_view.slices(0..verb_slice.utf8.len(), &mut out);
        assert_eq!(out, vec![Slice::Utf8("a"), Slice::Verbatim("\u{e800}".as_bytes()), Slice::Utf8("b")]);
    }
}

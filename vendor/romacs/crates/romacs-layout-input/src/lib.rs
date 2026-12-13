//! Seam L: owned layout input. No evaluator, heap reference or glyph matrix.
use std::ops::Range;
pub mod bands;
pub mod cluster;
pub mod fontset;
pub mod tree;
pub mod view;
pub use fontset::{Alternative, Alternatives, FontDef, Fontset, FontsetMode, FontsetState, FontsetTarget, OpenedDefFont, OtfSpec};
pub use view::{MotionRows, PlacedPos, Query, Reply, Slice, SliceView, SpanRows, TextView, Visibility, WindowCtx};
pub use tree::{RuleStyle, TreeConnector, TreeNodeKind};
pub use bands::{BAND_ACCENT, BAND_PAD, BandMarks, HeaderShape, PaneHeaderSnapshot, PaneHeaders, Pill, Segment, band_columns};

/// GNU font-sort attributes. Height scoring remains deferred (ledger/divergences).
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub enum FontSelectionAttribute { Width, Height, Weight, Slant }
pub(crate) const DEFAULT_FONT_SELECTION_ORDER: [FontSelectionAttribute; 4] = [
    FontSelectionAttribute::Width, FontSelectionAttribute::Height,
    FontSelectionAttribute::Weight, FontSelectionAttribute::Slant,
];

/// Effective GNU font-sort metadata, including history omitted by the raw order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct FontSelectionState {
    order: [FontSelectionAttribute; 4],
    // Width, height, weight, slant. GNU font.c:2338-2354 overwrites only
    // mentioned fields, so duplicates take the last shift and omissions persist.
    shifts: [u8; 4],
    revision: u64,
}

impl Default for FontSelectionState {
    fn default() -> Self {
        Self { order: DEFAULT_FONT_SELECTION_ORDER, shifts: [23, 16, 9, 2], revision: 0 }
    }
}

impl FontSelectionState {
    pub fn order(self) -> [FontSelectionAttribute; 4] { self.order }
    pub fn shifts(self) -> [u8; 4] { self.shifts }
    pub fn revision(self) -> u64 { self.revision }

    /// Apply a validated order. A changed raw order frees realized answers in
    /// GNU xfaces.c:5899-5905, even if its effective shifts are unchanged.
    pub fn set_order(&mut self, order: [FontSelectionAttribute; 4]) -> bool {
        let changed = self.order != order;
        for (attribute, shift) in order.into_iter().zip([23, 16, 9, 2]) {
            let index = match attribute {
                FontSelectionAttribute::Width => 0,
                FontSelectionAttribute::Height => 1,
                FontSelectionAttribute::Weight => 2,
                FontSelectionAttribute::Slant => 3,
            };
            self.shifts[index] = shift;
        }
        self.order = order;
        if changed { self.revision = self.revision.wrapping_add(1); }
        changed
    }
}

/// Owned publication of GNU's alternative-font family alist. Validation and
/// family interning belong to the evaluator before publication.
/// Empty rows, duplicates and entry order are preserved, not normalized.
/// Shared: each frame a layout is asked about carries it.
#[derive(Clone, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct FontAlternativeState {
    family_alist: std::sync::Arc<Vec<Vec<String>>>,
    revision: u64,
}

impl FontAlternativeState {
    pub fn family_alist(&self) -> &[Vec<String>] { &self.family_alist }
    pub fn revision(&self) -> u64 { self.revision }

    /// Every successful GNU setter frees realized faces, even for equal input.
    pub fn set_family_alist(&mut self, rows: Vec<Vec<String>>) {
        self.family_alist = std::sync::Arc::new(rows);
        self.revision = self.revision.wrapping_add(1);
    }
}

/// How many columns a character takes where a layout counts character
/// cells (a batch session's frame): the VM's width rule
/// (`char-width-table`), asked during one layout, and a KEY that changes
/// whenever the rule does, for what a layout keeps of it.
pub trait Columns {
    fn key(&self) -> u64;
    fn columns(&self, ch: char) -> u32;
}

/// Every character one column: what a layout in fonts is given, which
/// counts no cells.
pub struct OneColumn;
impl Columns for OneColumn {
    fn key(&self) -> u64 { 0 }
    fn columns(&self, _: char) -> u32 { 1 }
}

/// One owned publication for the complete singleton frame.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameSnapshot {
    pub font_selection: FontSelectionState,
    pub font_alternatives: FontAlternativeState,
    /// The fontsets characters resolve through.
    pub fontsets: std::sync::Arc<FontsetState>,
    pub width: u32,
    pub height: u32,
    pub windows: Vec<PlacedWindowSnapshot>,
    /// The opacity of every background the frame paints, as its
    /// `alpha-background' setter last applied it (frame.c:6098).
    pub background_alpha: f32,
    /// Visible child frames painted over the windows, lowest first.
    pub children: Vec<ChildFrameSnapshot>,
    /// The tab bar above the windows, while `tab-bar-lines' shows one.
    pub tab_bar: Option<TabBarSnapshot>,
    /// How the panes are drawn around their windows' boxes.
    pub chrome: FrameChrome,
    /// The pane headers over the windows, while `romacs-pane-header` shows them.
    pub pane_headers: Option<PaneHeaders>,
    /// How a character no font has a glyph for shows.
    pub no_font: NoFont,
}

/// How a window-system frame shows a character no installed font has a
/// glyph for: `glyphless-char-display''s `no-font' extra slot, as
/// lookup_glyphless_char_display reads it for C -1 (the graphical half of
/// a cons; nil, `zero-width' or an unknown method is `empty-box').
/// `hex-code' is GNU's default (`glyphless-char-display-control').
#[derive(Clone, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub enum NoFont { ThinSpace, EmptyBox, #[default] HexCode, Acronym(String) }

/// The paint-only pane chrome of the root frame's windows but the
/// mini-window MINIBUFFER (`romacs-pane-*' frame parameters): corners of
/// RADIUS, a one-device-pixel hairline in BORDER round each window's box
/// and the window SELECTED's edge in FOCUS instead, and every other
/// window's colours blended DIM of the way toward the frame background.
/// INTERNAL_BORDER is the gap the windows are placed inside. The default
/// (classic) draws none of it. CURSOR is the frame's `cursor-color',
/// which every frame shows, classic ones too.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameChrome {
    pub internal_border: u32,
    pub radius: u32,
    pub dim: f32,
    pub focus: Option<[u8; 3]>,
    /// The cached theme ink for the badge's ordinary caption text.
    pub busy_caption: Option<[u8; 3]>,
    /// Backing ink and logical radius of the echo floater's plate.
    pub busy_plate: Option<([u8; 3], f32)>,
    pub border: Option<[u8; 3]>,
    pub cursor: Option<[u8; 3]>,
    pub selected: u64,
    pub minibuffer: u64,
    pub style: Style,
}

/// The material a frame's layers are drawn in, from its `romacs-style'
/// parameter (lisp/ui/romacs-chrome.el); the default is the `flat' style.
/// LAYER_RADIUS is the corners of a layer that names none, BAND_RADIUS of a
/// picker's selected row; SHADOW is a layer's (reach, drop, opacity), GLOW
/// its (reach, opacity), in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub layer_radius: f32,
    pub band_radius: f32,
    pub shadow: [f32; 3],
    pub glow: [f32; 2],
}

impl Default for Style {
    fn default() -> Self {
        Style { layer_radius: 8.0, band_radius: 4.0, shadow: [18.0, 6.0, 0.55], glow: [14.0, 0.35] }
    }
}

impl FrameChrome {
    /// Whether it draws anything: GNU's look draws none of it.
    pub fn drawn(&self) -> bool {
        self.radius > 0 || self.dim > 0.0 || self.focus.is_some() || self.border.is_some()
    }
}

impl FrameSnapshot {
    /// Whether OTHER lays out to the same glyphs as this frame, cursors
    /// aside: equal but for publication versions and cursor visibility.
    /// Child frames lay out apart, so they do not count.
    #[must_use]
    pub fn lays_out_like(&self, other: &Self) -> bool { self.lays_out_like_with(other, true) }

    /// `lays_out_like`, points aside unless POINT: equal but for where
    /// point is in windows where point moves no glyph (`point_moves_glyphs`).
    #[must_use]
    pub fn lays_out_like_with(&self, other: &Self, point: bool) -> bool {
        self.tab_bar == other.tab_bar && self.pane_headers == other.pane_headers
            && self.windows_lay_out_like(other, point)
    }

    /// Whether OTHER's windows lay out to the same glyphs as this frame's,
    /// cursors and bars aside, points too unless POINT.
    #[must_use]
    pub fn windows_lay_out_like(&self, other: &Self, point: bool) -> bool {
        (self.font_selection, self.width, self.height) == (other.font_selection, other.width, other.height)
            && self.font_alternatives == other.font_alternatives
            && self.fontsets == other.fontsets
            && self.chrome == other.chrome
            && self.no_font == other.no_font
            && windows_lay_out_like(&self.windows, &other.windows, point)
    }
}

/// Whether window lists A and B lay out alike (`WindowSnapshot::lays_out_like').
pub(crate) fn windows_lay_out_like(a: &[PlacedWindowSnapshot], b: &[PlacedWindowSnapshot], point: bool) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a.x, a.y, a.buffer_id) == (b.x, b.y, b.buffer_id) && a.snapshot.lays_out_like_with(&b.snapshot, point))
}

/// A child frame (GNU's `parent-frame'): its own windows in a rect over the
/// root frame's, in pixels. X and Y place its outer edge in the root frame;
/// the windows are placed inside it, within BORDER.
#[derive(Clone, Debug, PartialEq)]
pub struct ChildFrameSnapshot {
    /// The display's identity for the frame, never the root frame's 1.
    pub id: u64,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub border: u32,
    pub border_color: [u8; 3],
    pub background: [u8; 3],
    /// Its own `alpha-background' (FrameSnapshot::background_alpha).
    pub background_alpha: f32,
    pub windows: Vec<PlacedWindowSnapshot>,
    /// The row of its first window that shows its selection, counted from
    /// the window start: its `romacs-layer-selection' parameter.
    pub selection: Option<u32>,
    /// Its corner radius in pixels (`romacs-layer-radius'), glow colour
    /// (the `romacs-layer-glow' face's foreground, for a layer with
    /// corners) and shadow (`romacs-layer-shadow').
    pub radius: u32,
    pub glow: Option<[u8; 3]>,
    pub shadow: bool,
    /// A 1px hairline in the foreground of `romacs-layer-outline-face'.
    pub outline: Option<[u8; 3]>,
    /// The child frame's own `cursor-color' parameter, or None for root's.
    pub cursor_color: Option<[u8; 3]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlacedWindowSnapshot {
    pub x: u32,
    pub y: u32,
    /// Opaque buffer identity for the busy badge.
    pub buffer_id: Option<u64>,
    pub snapshot: WindowSnapshot,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct FaceHandle(pub u32);

#[derive(Clone, Debug, PartialEq, romacs_snapshot::Snapshot)]
pub struct Face {
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub family: String,
    pub pixel_size: f32,
    /// CSS weight, 400 normal and 700 bold (`:weight').
    pub weight: u16,
    /// Italic or oblique (`:slant').
    pub italic: bool,
    /// OS/2 width class, 5 normal (`:width').
    pub width: u16,
    /// The lines the face draws over its text (`:underline', `:overline',
    /// `:strike-through').
    pub decor: Decor,
}

impl Face {
    /// Whether text in this face lays out as in OTHER: the same font asked
    /// for and the same box. Colours and lines only paint.
    #[must_use]
    pub fn lays_out_as(&self, other: &Face) -> bool {
        self.family == other.family && self.pixel_size.to_bits() == other.pixel_size.to_bits() && self.weight == other.weight
            && self.italic == other.italic && self.width == other.width && self.decor.boxed == other.decor.boxed
    }
}

/// A face's lines, GNU's `:underline', `:overline' and `:strike-through'.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
pub struct Decor {
    pub underline: Option<Line>,
    pub overline: Option<Line>,
    pub strike: Option<Line>,
    /// GNU's `:box'.
    pub boxed: Option<BoxLine>,
}

/// A face's box (xfaces.c realize_gui_face): VERTICAL the left and right
/// edges' width, HORIZONTAL the top and bottom edges', in device pixels,
/// each drawn outside the text when positive (widening the run and the
/// row) and inside it when negative; COLOR, else the foreground; STYLE 1 a
/// line, 2 a released button, 3 a pressed one (protocol `BoxType' codes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
pub struct BoxLine {
    pub vertical: i16,
    pub horizontal: i16,
    pub color: Option<[u8; 3]>,
    pub style: u8,
}

/// One line a face draws: STYLE is romacs-display-protocol's
/// `UnderlineStyle' code (1 line, 2 double, 3 wave, 4 dotted, 5 dashed;
/// overlines and strike-throughs are 1), COLOR the line's own colour, else
/// the face's foreground; for an underline POSITION, `:position' (at the
/// descent line, that many pixels above it), else where the font says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
pub struct Line {
    pub style: u8,
    pub color: Option<[u8; 3]>,
    pub position: Option<u16>,
}

/// Where a window's underlines go (xterm.c x_draw_glyph_string): its
/// buffer's `underline-minimum-offset', `x-underline-at-descent-line' and
/// `x-use-underline-position-properties'.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct UnderlineRules {
    pub minimum_offset: u32,
    pub at_descent_line: bool,
    pub use_position: bool,
}

impl Default for UnderlineRules {
    fn default() -> Self { Self { minimum_offset: 1, at_descent_line: false, use_position: true } }
}

#[derive(Clone, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct FaceRun {
    pub bytes: Range<usize>,
    pub face: FaceHandle,
}

#[derive(Clone, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct TextSlice {
    pub utf8: String,
    pub face_runs: Vec<FaceRun>,
    /// Byte offsets into `utf8` of characters that are raw bytes
    /// (GNU's eight-bit characters), shown as `\NNN`; sorted.
    pub raw: Vec<u32>,
    /// The newlines whose row paints past its text to the window's edge,
    /// each with the face it paints in; sorted by byte.
    pub extends: Vec<Extend>,
}

/// xdisp.c extend_face_to_end_of_line's face for the row the newline at
/// BYTE of a text ends: the merge of only those faces there whose
/// `:extend' is non-nil.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct Extend {
    pub byte: u32,
    pub face: FaceHandle,
}
impl TextSlice {
    /// Whether the character at BYTE is a raw byte.
    pub fn is_raw(&self, byte: usize) -> bool {
        !self.raw.is_empty() && self.raw.binary_search(&(byte as u32)).is_ok()
    }
}

#[derive(Clone, Debug, PartialEq, romacs_snapshot::Snapshot)]
pub struct WindowSnapshot {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub start_byte: usize,
    pub point_byte: usize,
    pub buffer_version: u64,
    pub text: TextSlice,
    pub mode_line: Option<TextSlice>,
    pub mode_line_face: FaceHandle,
    /// The header line above the text, painted in HEADER_LINE_FACE.
    pub header_line: Option<TextSlice>,
    pub header_line_face: FaceHandle,
    pub vscroll_px: u32,
    /// How far the window is scrolled horizontally (GNU's `w->hscroll').
    pub hscroll: Hscroll,
    /// FaceHandle indexes this owned table; entry zero is the default face.
    pub faces: Vec<Face>,
    /// The buffer's `tab-width', GNU's SANE_TAB_WIDTH (1 to 1000, else 8).
    pub tab_width: u32,
    /// How a line wider than the window shows.
    pub wrap: LineWrap,
    /// GNU's `w->cursor_off_p': `internal-show-cursor' hid this window's
    /// cursor, as blink-cursor-mode's timer does every other blink.
    pub cursor_off: bool,
    /// The window's cursor when it is selected and when it is not
    /// (xdisp.c get_window_cursor_type). `CursorKind::None` is not a
    /// blink: nothing of a cursor stands, an IME's anchor included.
    pub cursor: CursorKinds,
    /// The characters of TEXT shown as stretches, in byte order.
    pub stretches: Vec<Stretch>,
    /// The characters of TEXT shown as images, in byte order.
    pub images: Vec<InlineImage>,
    /// The bytes of TEXT whose character's word-wrap class is not its own,
    /// sorted: a space or TAB there is no wrap whitespace, another
    /// character is. GNU's IT_DISPLAYING_WHITESPACE looks under a stretch
    /// or a string at the buffer's text.
    pub wrap_flips: Vec<u32>,
    /// `display-line-numbers': what starts each row.
    pub line_numbers: Option<LineNumbers>,
    /// `wrap-prefix': (byte of a buffer line's start in TEXT, columns its
    /// wrap prefix takes) where that width changes, sorted. A row that
    /// continues a line starts that many columns in (xdisp.c
    /// handle_line_prefix); none where no line has one.
    pub wrap_prefixes: Vec<(usize, u16)>,
    /// The margins and fringes around the text area: WIDTH is the text
    /// area's, and the window's placed X its left edge.
    pub chrome: WindowChrome,
    /// Where its underlines go.
    pub underline_rules: UnderlineRules,
    /// The characters of the header line and of the mode line shown as
    /// stretches, in byte order: an `:align-to' target counts from the
    /// text area's left edge, as GNU's display of a band measures it.
    pub band_stretches: BandStretches,
    /// The colour of a 1 px rule along the header line's bottom edge,
    /// where the header line is a column header stacked under a pane
    /// header (`romacs-pane-header-rule`); none for any other band.
    pub header_line_rule: Option<[u8; 3]>,
}

/// A window's header-line and mode-line stretches (`WindowSnapshot').
#[derive(Clone, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct BandStretches {
    pub header_line: Vec<Stretch>,
    pub mode_line: Vec<Stretch>,
}

/// A window's horizontal scroll in pixels (GNU's first_visible_x): the x
/// on each line, from its start after any line number, that shows at the
/// text area's left edge. ROWS applies to every row but point's, which
/// shows from POINT_ROW: they differ only under `auto-hscroll-mode'
/// `current-line', where the other rows keep `min_hscroll' (init_iterator,
/// display_line's hscroll_this_line). Scrolled rows are truncated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct Hscroll {
    pub rows: u32,
    pub point_row: u32,
}

impl Hscroll {
    /// The same scroll for every row.
    pub fn uniform(px: u32) -> Self { Self { rows: px, point_row: px } }
    pub fn is_zero(&self) -> bool { self.rows == 0 && self.point_row == 0 }
}

/// What GNU's window box shows of a window beside its text area
/// (window_box, dispextern.h): its margins and fringes in pixels, the
/// fringes between the margins and the text or, when OUTSIDE_MARGINS,
/// outside the margins, painted in FRINGE_FACE; the vertical border GNU
/// draws at a window's left edge when another window is left of it
/// (gui_draw_vertical_border), in BORDER's foreground; the bitmaps the
/// fringes show; and the window's right and bottom dividers (window.h:707),
/// right of and below its box, outside the snapshot's width and height. A
/// window with neither margins nor fringes has the default.
#[derive(Clone, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct WindowChrome {
    pub left_margin: u32,
    pub right_margin: u32,
    pub left_fringe: u32,
    pub right_fringe: u32,
    pub outside_margins: bool,
    /// The face the fringes' background is painted in.
    pub fringe_face: FaceHandle,
    pub border: Option<FaceHandle>,
    pub indicators: Indicators,
    pub right_divider: u32,
    pub bottom_divider: u32,
    /// The display table's truncation and continuation glyphs (disptab.h
    /// DISP_TRUNC_GLYPH, DISP_CONTINUE_GLYPH), where it sets them to a
    /// character without a face: shown in the default face for the `$' and
    /// `\\' a window without a fringe shows.
    pub line_glyphs: [Option<char>; 2],
}

impl WindowChrome {
    /// The pixels left and right of the text area inside the window's box:
    /// its margins and fringes, not its divider.
    pub fn insets(&self) -> (u32, u32) {
        (self.left_margin + self.left_fringe, self.right_margin + self.right_fringe)
    }
}

/// The bitmaps GNU's fringes show for each logical indicator
/// (fringe-indicator-alist, update_window_fringes), [left, right]: none
/// where that side shows none. BOB and EOB say whether the window's text
/// starts at the buffer's accessible start and reaches its end, which the
/// boundary indicators mark.
#[derive(Clone, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct Indicators {
    pub truncation: [Option<FringeBitmap>; 2],
    pub continuation: [Option<FringeBitmap>; 2],
    pub top: [Option<FringeBitmap>; 2],
    pub bottom: [Option<FringeBitmap>; 2],
    pub top_bottom: [Option<FringeBitmap>; 2],
    pub up: [Option<FringeBitmap>; 2],
    pub down: [Option<FringeBitmap>; 2],
    pub empty_line: [Option<FringeBitmap>; 2],
    pub bob: bool,
    pub eob: bool,
}

/// One fringe bitmap (fringe.c `struct fringe_bitmap`): a row of BITS per
/// pixel row, its leftmost of WIDTH pixels in the most significant bit,
/// drawn centred in its fringe in FACE's foreground, placed in its row as
/// ALIGN says and, with a PERIOD, repeated down the whole row.
#[derive(Clone, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct FringeBitmap {
    /// GNU's bitmap number (the symbol's `fringe' property).
    pub number: u16,
    pub bits: Vec<u16>,
    pub width: u8,
    pub align: BitmapAlign,
    pub period: u8,
    pub face: FaceHandle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub enum BitmapAlign { #[default] Center, Top, Bottom }

/// The frame's tab bar (GNU's tab bar window, xdisp.c display_tab_bar):
/// one row of TEXT across the top of the frame, HEIGHT pixels tall, on
/// FACE's background, its faces indexing FACES.
#[derive(Clone, Debug, PartialEq)]
pub struct TabBarSnapshot {
    pub height: u32,
    pub text: TextSlice,
    pub face: FaceHandle,
    pub faces: Vec<Face>,
}

/// GNU's line numbers (xdisp.c maybe_produce_line_number): every row
/// starts with the label of the line starting at its byte, in FACE
/// (CURRENT for point's line), else as many blanks as its line's label
/// has glyphs (COLUMNS before any label); a TAB stop and `:align-to'
/// count from after them.
#[derive(Clone, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct LineNumbers {
    pub columns: u32,
    pub face: FaceHandle,
    pub current: FaceHandle,
    /// (byte of a line start in the text, its label, whether point's line).
    pub labels: Vec<(usize, String, bool)>,
}

/// A `(space ...)' display specification the host lays out in place of
/// the character of a window's text at BYTE (a placeholder space in the
/// stretch's face, which gives its height and background; TREE the tree's, RULE its midline rule's).
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct Stretch { pub byte: usize, pub width: StretchWidth, pub tree: Option<TreeConnector>, pub rule: Option<RuleStyle> }

/// An `(image ...)' display specification the host lays out in place of
/// the character of a window's text at BYTE (a placeholder space in the
/// image's face), as GNU's produce_image_glyph makes its glyph: a slot
/// WIDTH pixels wide, ASCENT above the row's baseline and DESCENT below
/// it, holding the slice SOURCE (x, y, width, height in the image's own
/// pixels) of the image FULL pixels in size, IMAGE in the renderer's
/// cache, at BODY_X and BODY_Y in the slot (its margins and relief).
/// RELIEF is `:relief' (raised when positive), its colors from
/// RELIEF_BACKGROUND (0xRRGGBB), else the face's background.
/// A `(surface :id ID ...)` specification is laid out the same way, IMAGE
/// 0 and SURFACE its native surface (a model): the renderer composites
/// that surface in the slot.  SURFACE is 0 for an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct InlineImage {
    pub byte: usize,
    pub image: u32,
    pub surface: u32,
    pub width: i64,
    pub ascent: i64,
    pub descent: i64,
    pub body_x: i64,
    pub body_y: i64,
    pub source: (i64, i64, i64, i64),
    pub full: (i64, i64),
    pub relief: i64,
    pub relief_background: Option<u32>,
}

/// A stretch's width before it depends on where it is laid out, in pixels
/// (GNU's produce_stretch_glyph): `:width', which may be zero when ZERO_OK,
/// or `:align-to' TARGET pixels from the text area's left edge.
/// A cursor's shape (xdisp.c text_cursor_kinds), with a bar's width or an
/// hbar's height in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub enum CursorKind { #[default] Box, Hollow, Bar(u32), Hbar(u32), None }

impl CursorKind {
    /// The kind a `cursor-type' value names (xdisp.c
    /// get_specified_cursor_type): nil none, `box', `hollow', `bar' and
    /// `hbar' two pixels thick, (KIND . N) N pixels, anything else hollow.
    /// `t' is the frame's, resolved by the caller.
    pub fn specified(name: Option<&str>, size: Option<u32>) -> Self {
        match (name, size) {
            (Some("nil"), None) => Self::None,
            (Some("box"), _) => Self::Box,
            (Some("hollow"), None) => Self::Hollow,
            (Some("bar"), size) => Self::Bar(size.unwrap_or(2)),
            (Some("hbar"), size) => Self::Hbar(size.unwrap_or(2)),
            _ => Self::Hollow,
        }
    }
}

/// A window's cursor when selected and when not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct CursorKinds { pub selected: CursorKind, pub unselected: CursorKind }

impl Default for CursorKinds {
    fn default() -> Self { Self { selected: CursorKind::Box, unselected: CursorKind::Hollow } }
}

impl CursorKinds {
    /// SELECTED's kinds where `cursor-in-non-selected-windows' is t: an
    /// unselected window's box is hollow and its bar a pixel thinner
    /// (get_window_cursor_type's non_selected arm).
    pub fn modified(selected: CursorKind) -> Self {
        let unselected = match selected {
            CursorKind::Box => CursorKind::Hollow,
            CursorKind::Bar(width) if width > 1 => CursorKind::Bar(width - 1),
            other => other,
        };
        Self { selected, unselected }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub enum StretchWidth { Width { width: i64, zero_ok: bool }, AlignTo(i64) }

/// What laying a window out established about the text it published, in
/// byte offsets into that text: where its last displayed row ends (GNU's
/// `window_end_pos') and how far its fully visible rows reach, which is
/// where point can be without redisplay choosing another start.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowEnd {
    pub id: u64,
    /// The byte after the last displayed character.
    pub end: usize,
    /// Every position before this byte is on a fully visible row: one past
    /// the text's length when its end position is on one too.
    pub visible_end: usize,
    /// The text area's height: the window's less its mode and header lines'.
    pub body_height: f32,
    /// The rows laid out from the window start, top to bottom, through the
    /// first that reaches the text area's bottom.
    pub rows: Vec<Row>,
    /// The text area's top in the frame, which the rows' Y count from.
    pub origin_y: f32,
    /// Where point shows, when a laid-out row holds it.
    pub point: Option<PointPlace>,
}

/// Where a query's goal x counts from: the text area's left edge
/// (line numbers included, as a pointer coordinate) or the text's left
/// edge (after any line-number gutter, as `vertical-motion`'s COLS).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Goal {
    Window(f32),
    Text(f32),
}

/// Point on its row, in pixels from the text area's left edge, as GNU's
/// hscroll_window_tree reads the cursor: X, where the cursor is drawn,
/// which a truncated row keeps inside the text area (set_cursor_from_row
/// puts it on the glyph past the row's last position); LINE_X, where point
/// is on its line laid out unscrolled and infinitely wide, from the
/// line's start; GUTTER, the line number's width before the text; whether
/// the row is TRUNCATED on the LEFT (scrolled) or RIGHT; and whether point
/// is AT_EOL, on its line's newline or the text's end.
#[derive(Clone, Copy, Debug, Default, PartialEq, romacs_snapshot::Snapshot)]
pub struct PointPlace {
    pub x: f32,
    pub line_x: f32,
    pub gutter: f32,
    pub truncated_left: bool,
    pub truncated_right: bool,
    pub at_eol: bool,
}

/// One screen row: the byte it starts at, its top and its height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Row {
    pub start: usize,
    pub y: f32,
    pub height: f32,
}

/// GNU's `it->line_wrap': `truncate-lines' (or a partial-width window
/// under `truncate-partial-width-windows') truncates, `word-wrap'
/// continues at word boundaries, else lines continue at the window edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub enum LineWrap { Truncate, #[default] Window, Word }

/// Whether face lists A and B agree on every handle both can hold. A list
/// is a table's as far as it had grown, and a handle past the shorter one
/// shows in the runs: another window showing a new face changes nothing here.
fn faces_agree(a: &[Face], b: &[Face]) -> bool {
    let shared = a.len().min(b.len());
    a[..shared] == b[..shared]
}

impl WindowSnapshot {
    /// Whether OTHER lays out to the same glyphs and cursor kinds: equal but
    /// for `buffer_version' (the VM's conservative redraw signal, which also
    /// moves when nothing shown changed) and `cursor_off' (a blink, which
    /// the last layout shows less that cursor).
    #[must_use]
    pub fn lays_out_like(&self, other: &Self) -> bool { self.lays_out_like_with(other, true) }

    /// Whether where point is can move a glyph of this window: only under
    /// `auto-hscroll-mode` `current-line`, which scrolls point's line apart
    /// from the others (`Hscroll`).
    #[must_use]
    pub fn point_moves_glyphs(&self) -> bool { self.hscroll.point_row != self.hscroll.rows }

    /// `lays_out_like`, point aside unless POINT or point can move a glyph.
    #[must_use]
    pub fn lays_out_like_with(&self, other: &Self, point: bool) -> bool {
        // Exhaustive, so a new field must be placed on one side or the other.
        let WindowSnapshot { id, width, height, start_byte, point_byte, buffer_version: _,
            text, mode_line, mode_line_face, header_line, header_line_face, vscroll_px, hscroll, faces, tab_width, wrap, cursor_off: _, cursor, stretches, images, wrap_flips, line_numbers, wrap_prefixes, chrome, underline_rules, band_stretches, header_line_rule } = self;
        let point = point || self.point_moves_glyphs();
        (*id, *width, *height, *start_byte, *mode_line_face, *header_line_face, *vscroll_px, *hscroll, *tab_width)
            == (other.id, other.width, other.height, other.start_byte, other.mode_line_face, other.header_line_face, other.vscroll_px, other.hscroll, other.tab_width)
            && (!point || *point_byte == other.point_byte)
            && *wrap == other.wrap && *stretches == other.stretches && *images == other.images && *wrap_flips == other.wrap_flips && *line_numbers == other.line_numbers && *wrap_prefixes == other.wrap_prefixes && *text == other.text && *mode_line == other.mode_line && *header_line == other.header_line && faces_agree(faces, &other.faces) && *chrome == other.chrome
            && *underline_rules == other.underline_rules && *band_stretches == other.band_stretches && *header_line_rule == other.header_line_rule
            && *cursor == other.cursor
    }
}

/// The stretch a TAB at X takes on a window-system frame (GNU xdisp.c
/// `gui_produce_glyphs`): to the next multiple of TAB_WIDTH spaces of the
/// tab's face, or to the one after when that is less than a space away. X
/// counts from the start of the line, in pixels.
pub fn tab_advance(x: f64, space: f64, tab_width: u32) -> f64 {
    let tab = f64::from(tab_width) * space;
    if tab <= 0.0 { return 0.0; }
    let mut next = ((x + tab) / tab).floor() * tab;
    if next - x < space { next += tab; }
    next - x
}

/// The pixels a stretch of WIDTH at X on its row takes (GNU xdisp.c
/// `produce_stretch_glyph` on a window-system frame), LINE_X being X
/// counted from the start of the line, as `:align-to' measures. A width
/// that is not positive is one pixel unless ZERO_OK; on a row that
/// continues (LAST_VISIBLE_X given), a stretch that would pass its last
/// visible x ends a pixel before it, so it never continues the row. The
/// answer is a single glyph's when positive, and none otherwise.
pub fn stretch_advance(width: StretchWidth, x: f64, line_x: f64, last_visible_x: Option<f64>) -> f64 {
    let (mut width, zero_ok) = match width {
        StretchWidth::Width { width, zero_ok } => (width as f64, zero_ok),
        StretchWidth::AlignTo(target) => ((target as f64 - line_x).max(0.0), true),
    };
    if width <= 0.0 && (width < 0.0 || !zero_ok) { width = 1.0; }
    if let Some(last) = last_visible_x && width > 0.0 && x + width > last {
        width = last - x - 1.0;
    }
    width
}

/// One window's display input for a measurement: what the host would lay
/// out for these faces and text, without presenting it. Entry zero of
/// `faces` is the default face, as in `WindowSnapshot`.
#[derive(Clone, Debug, PartialEq)]
pub struct MeasureInput {
    pub font_selection: FontSelectionState,
    pub font_alternatives: FontAlternativeState,
    pub fontsets: std::sync::Arc<FontsetState>,
    pub faces: Vec<Face>,
    pub text: TextSlice,
    /// How a character no font has a glyph for shows, as the frame's.
    pub no_font: NoFont,
}

/// The host's geometry for a `MeasureInput`, in whole pixels: each
/// character's advance and the row height its face gives it, in text
/// order (a newline advances 0, a TAB its face's space, from which
/// `tab_advance` makes its stretch), and each face's row height: the
/// default face's and those the text uses (0 for any other).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Measured {
    pub glyphs: Vec<(u32, u32)>,
    pub face_heights: Vec<u32>,
    /// Each glyph's ascent, its face's: where the row's baseline is below
    /// its top when it is the tallest above the baseline.
    pub ascents: Vec<u32>,
    /// Each face's ascent, beside FACE_HEIGHTS.
    pub face_ascents: Vec<u32>,
    /// Beside GLYPHS, each in a font of other metrics than its face's: its
    /// row sets it on the row's baseline, as paint does.
    pub fallback: Vec<bool>,
}

#[cfg(test)]
mod tests {
    use super::{stretch_advance, tab_advance, BandMarks, Segment, StretchWidth, TextSlice, bands::BAND_ZONE_GAP};

    /// A band of TEXT with a `centre-align' marker at byte C and a `right-align'
    /// one at byte R (each one character), placed WIDTH wide with 12 px
    /// padding, a 10 px advance each.
    fn zoned(text: &str, c: usize, r: usize, width: f32) -> Vec<Option<(f32, f32)>> {
        let marker = |at: usize, name: &str| Segment { bytes: at..at + 1, name: name.into(), pill: None };
        let marks = BandMarks { segments: vec![marker(c, "centre-align"), marker(r, "right-align")], icons: vec![] };
        let text = TextSlice { extends: vec![], utf8: text.into(), face_runs: vec![], raw: vec![] };
        marks.places(&text, width, 12.0, &vec![10.0; text.utf8.chars().count()])
    }

    /// The centred zone is centred on the band; a side that would come
    /// within the gap pushes it away as little as needed; with no room for
    /// both gaps it follows the left zone, clipped where the right zone
    /// starts; the right zone is flush with the padding, and where the
    /// left zone leaves it no room, clipped after it.
    #[test]
    fn the_centre_zone_centres_yields_and_flows() {
        // "ab|NAME|xy": left 20, centre 40, right 20 in a 400 px band.
        let places = zoned("ab NAME xy", 2, 7, 400.0);
        assert_eq!(places[3], Some((180.0, 10.0)), "centred: 200 - 20");
        assert_eq!(places[9].map(|(x, w)| x + w), Some(388.0), "flush right inside the padding");
        assert_eq!(places[2], Some((32.0, 148.0)), "the centre marker spans the room before the name");
        // A long left side pushes the centre right, the gap kept.
        let places = zoned(&format!("{} NAME xy", "l".repeat(16)), 16, 21, 400.0);
        assert_eq!(places[17].map(|(x, _)| x), Some(12.0 + 160.0 + BAND_ZONE_GAP));
        // A long right side pushes it left.
        let places = zoned(&format!("ab NAME {}", "r".repeat(16)), 2, 7, 400.0);
        let right_x = places[8].unwrap().0;
        assert_eq!(places[6].map(|(x, w)| x + w), Some(right_x - BAND_ZONE_GAP));
        // Both: the name follows the left side, the right side whole.
        let places = zoned(&format!("{} NAME {}", "l".repeat(15), "r".repeat(15)), 15, 20, 400.0);
        assert_eq!(places[16], Some((12.0 + 150.0, 10.0)), "flows after the left zone");
        assert!(places[21..].iter().all(Option::is_some));
        // Too narrow for both sides: the centre clipped where the right starts, a prefix.
        let places = zoned(&format!("{} NAME xy", "l".repeat(12)), 12, 17, 200.0);
        let right_x = places[18].unwrap().0;
        assert!((0..12).all(|i| places[i].is_some_and(|(x, w)| x + w <= right_x + 0.01)), "the left zone whole");
        let name: Vec<usize> = (13..17).filter(|&i| places[i].is_some()).collect();
        assert_eq!(name, [13, 14, 15], "a prefix of the name, after the left zone");
        assert!(name.iter().all(|&i| places[i].is_some_and(|(x, w)| x + w <= right_x + 0.01)));
        // A right zone wider than the left leaves: the left zone shows whole,
        // the right a prefix after it, never over it.
        let places = zoned(&format!("ab NAME {}", "r".repeat(30)), 2, 7, 200.0);
        assert_eq!(places[..2], [Some((12.0, 10.0)), Some((22.0, 10.0))]);
        let right: Vec<usize> = (8..38).filter(|&i| places[i].is_some()).collect();
        assert_eq!(places[right[0]].map(|(x, _)| x), Some(32.0), "the right zone starts after the left");
        assert!(right.windows(2).all(|w| w[1] == w[0] + 1), "a prefix");
        assert!(places[right[right.len() - 1]].is_some_and(|(x, w)| x + w <= 188.01));
        // A left zone too wide for the band: a prefix of it, nothing after.
        let places = zoned(&format!("{} NAME xy", "l".repeat(30)), 30, 35, 200.0);
        let shown: Vec<usize> = (0..30).filter(|&i| places[i].is_some()).collect();
        assert!(shown.windows(2).all(|w| w[1] == w[0] + 1) && shown.len() == 17, "{shown:?}");
        assert!(places[36..].iter().all(Option::is_none));
    }

    /// GNU's stops: the next multiple of TAB_WIDTH spaces, or the one
    /// after when that is less than a space away.
    #[test]
    fn tab_advance_reaches_the_next_stop_a_space_or_more_away() {
        assert_eq!(tab_advance(0.0, 10.0, 8), 80.0);
        assert_eq!(tab_advance(10.0, 10.0, 8), 70.0);
        assert_eq!(tab_advance(79.0, 10.0, 8), 81.0);
        assert_eq!(tab_advance(70.0, 10.0, 8), 10.0);
        assert_eq!(tab_advance(80.0, 10.0, 8), 80.0);
        assert_eq!(tab_advance(3.0, 7.0, 1), 11.0);
    }

    /// GNU's stretch widths: `:width' as given, at least a pixel unless
    /// zero is allowed; `:align-to' to its target from the line's start,
    /// never negative; on a continued row, a pixel short of the last
    /// visible x.
    #[test]
    fn stretch_advance_is_produce_stretch_glyphs() {
        let width = |width, zero_ok| StretchWidth::Width { width, zero_ok };
        assert_eq!(stretch_advance(width(20, true), 10.0, 10.0, None), 20.0);
        assert_eq!(stretch_advance(width(0, true), 10.0, 10.0, None), 0.0);
        assert_eq!(stretch_advance(width(0, false), 10.0, 10.0, None), 1.0);
        assert_eq!(stretch_advance(width(-3, true), 10.0, 10.0, None), 1.0);
        assert_eq!(stretch_advance(StretchWidth::AlignTo(50), 10.0, 30.0, None), 20.0);
        assert_eq!(stretch_advance(StretchWidth::AlignTo(20), 10.0, 30.0, None), 0.0);
        assert_eq!(stretch_advance(width(500, true), 10.0, 10.0, Some(100.0)), 89.0);
        assert_eq!(stretch_advance(width(500, true), 10.0, 10.0, None), 500.0);
        assert_eq!(stretch_advance(StretchWidth::AlignTo(500), 0.0, 0.0, Some(100.0)), 99.0);
    }
}

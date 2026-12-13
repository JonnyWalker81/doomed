//! A grid written to the terminal as escape sequences: only the cells that
//! differ from the grid on screen, in one buffer wrapped in synchronized
//! output (DECSET 2026), so the terminal shows the frame whole.

use super::grid::{Cell, Grid, Rgb, Style, StyleId, Styles, Underline};
use std::fmt::Write as _;

/// The colours a terminal shows (GNU's `tty-display-color-cells').
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    /// 24-bit colour, `COLORTERM=truecolor`.
    Direct,
    /// xterm's 256-colour palette.
    Palette256,
    /// The 16 ANSI colours.
    Ansi16,
}

impl Depth {
    pub fn cells(self) -> i64 {
        match self { Depth::Direct => 16_777_216, Depth::Palette256 => 256, Depth::Ansi16 => 16 }
    }
}

/// What the terminal can do beyond VT100.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    pub depth: Depth,
    /// Curly, dotted and dashed underlines and an underline colour
    /// (SGR 4:N and 58).
    pub styled_underline: bool,
}

/// The terminal cursor's shape (DECSCUSR).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Block,
    Underline,
    Bar,
}

/// Where the cursor shows, if it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub col: u16,
    pub row: u16,
    pub shape: Shape,
}

/// What the terminal shows now, as far as the renderer has written it.
#[derive(Debug, Default)]
pub struct Screen {
    grid: Option<Grid>,
    shape: Option<Shape>,
}

impl Screen {
    /// Forget what is on screen: the next frame is written whole.
    pub fn invalidate(&mut self) {
        self.grid = None;
    }

    /// The bytes that take the terminal from what it shows to NEXT with
    /// CURSOR; NEXT is then what it shows.
    pub fn update(&mut self, next: Grid, cursor: Option<Cursor>, styles: &Styles, caps: Caps, out: &mut Vec<u8>) {
        let mut text = String::with_capacity(4096);
        text.push_str("\x1b[?2026h\x1b[?25l");
        let prev = self.grid.as_ref().filter(|prev| prev.cols == next.cols && prev.rows == next.rows);
        let mut pen: Option<StyleId> = None;
        // Where the terminal's cursor is, when known.
        let mut at: Option<(u16, u16)> = None;
        for row in 0..next.rows {
            for col in 0..next.cols {
                let i = next.index(col, row);
                let cell = next.cells[i];
                if cell.width == 0 {
                    continue;
                }
                if let Some(prev) = prev
                    && prev.cells[i] == cell
                    && prev.clusters.get(&i) == next.clusters.get(&i)
                    // A wide character's continuation that changed under
                    // an unchanged leader would be stale: compare it too.
                    && (cell.width < 2 || prev.cells[i + 1] == next.cells[i + 1])
                {
                    continue;
                }
                if at != Some((col, row)) {
                    let _ = write!(text, "\x1b[{};{}H", row + 1, col + 1);
                }
                if pen != Some(cell.style) {
                    sgr(&mut text, styles.get(cell.style), caps);
                    pen = Some(cell.style);
                }
                match next.clusters.get(&i) {
                    Some(cluster) => text.push_str(cluster),
                    None => text.push(printable(cell)),
                }
                let after = col + u16::from(cell.width);
                // Past the last column the cursor's place is the
                // terminal's to decide (its pending wrap): move next time.
                at = (after < next.cols).then_some((after, row));
            }
        }
        text.push_str("\x1b[0m");
        if let Some(cursor) = cursor {
            let _ = write!(text, "\x1b[{};{}H", cursor.row + 1, cursor.col + 1);
            if self.shape != Some(cursor.shape) {
                let code = match cursor.shape { Shape::Block => 2, Shape::Underline => 4, Shape::Bar => 6 };
                let _ = write!(text, "\x1b[{code} q");
                self.shape = Some(cursor.shape);
            }
            text.push_str("\x1b[?25h");
        }
        text.push_str("\x1b[?2026l");
        out.extend_from_slice(text.as_bytes());
        self.grid = Some(next);
    }
}

/// A cell's character as written: a control character never reaches the
/// terminal (the layout shows those as `^X' or `\NNN' already).
fn printable(cell: Cell) -> char {
    if cell.ch.is_control() { ' ' } else { cell.ch }
}

/// SGR for STYLE from a reset, at CAPS's colour depth.
fn sgr(text: &mut String, style: &Style, caps: Caps) {
    text.push_str("\x1b[0");
    if style.bold { text.push_str(";1"); }
    if style.italic { text.push_str(";3"); }
    match (style.underline, caps.styled_underline) {
        (Underline::None, _) => {}
        (Underline::Line, _) | (_, false) => text.push_str(";4"),
        (Underline::Double, true) => text.push_str(";4:2"),
        (Underline::Wave, true) => text.push_str(";4:3"),
        (Underline::Dotted, true) => text.push_str(";4:4"),
        (Underline::Dashed, true) => text.push_str(";4:5"),
    }
    if style.strike { text.push_str(";9"); }
    colour(text, style.fg, false, caps.depth);
    colour(text, style.bg, true, caps.depth);
    if let (Some([r, g, b]), true, true) = (style.underline_color, caps.styled_underline, style.underline != Underline::None) {
        let _ = write!(text, ";58:2::{r}:{g}:{b}");
    }
    text.push('m');
}

fn colour(text: &mut String, rgb: Rgb, background: bool, depth: Depth) {
    let [r, g, b] = rgb;
    match depth {
        Depth::Direct => { let _ = write!(text, ";{};2;{r};{g};{b}", if background { 48 } else { 38 }); }
        Depth::Palette256 => { let _ = write!(text, ";{};5;{}", if background { 48 } else { 38 }, palette256(rgb)); }
        Depth::Ansi16 => {
            let n = ansi16(rgb);
            let base = match (background, n >= 8) { (false, false) => 30, (false, true) => 82, (true, false) => 40, (true, true) => 92 };
            let _ = write!(text, ";{}", base + n);
        }
    }
}

/// The xterm 256-colour palette entry nearest RGB: the 6x6x6 cube or the
/// grey ramp, whichever is closer.
pub fn palette256([r, g, b]: Rgb) -> u8 {
    const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let step = |c: u8| STEPS.iter().enumerate().min_by_key(|&(_, &s)| (i32::from(s) - i32::from(c)).abs()).map_or(0, |(i, _)| i as u8);
    let (cr, cg, cb) = (step(r), step(g), step(b));
    let cube = [STEPS[cr as usize], STEPS[cg as usize], STEPS[cb as usize]];
    let mean = (u32::from(r) + u32::from(g) + u32::from(b)) / 3;
    let grey_index = (mean.saturating_sub(3) / 10).min(23) as u8;
    let grey = 8 + 10 * grey_index;
    let distance = |[x, y, z]: Rgb| {
        let d = |a: u8, b: u8| (i32::from(a) - i32::from(b)).pow(2);
        d(x, r) + d(y, g) + d(z, b)
    };
    if distance([grey, grey, grey]) < distance(cube) { 232 + grey_index } else { 16 + 36 * cr + 6 * cg + cb }
}

/// The ANSI colour (0-15, xterm's default palette) nearest RGB.
pub fn ansi16(rgb: Rgb) -> u8 {
    const PALETTE: [Rgb; 16] = [
        [0, 0, 0], [205, 0, 0], [0, 205, 0], [205, 205, 0], [0, 0, 238], [205, 0, 205], [0, 205, 205], [229, 229, 229],
        [127, 127, 127], [255, 0, 0], [0, 255, 0], [255, 255, 0], [92, 92, 255], [255, 0, 255], [0, 255, 255], [255, 255, 255],
    ];
    let d = |a: Rgb| (0..3).map(|i| (i32::from(a[i]) - i32::from(rgb[i])).pow(2)).sum::<i32>();
    PALETTE.iter().enumerate().min_by_key(|&(_, &p)| d(p)).map_or(0, |(i, _)| i as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPS: Caps = Caps { depth: Depth::Direct, styled_underline: false };

    fn grid(text: &str) -> Grid {
        let mut grid = Grid::new(4, 1, Cell::blank(StyleId(0)));
        for (i, ch) in text.chars().enumerate() { grid.put(i as i32, 0, ch, 1, StyleId(0), None); }
        grid
    }

    #[test]
    fn an_unchanged_frame_writes_no_cell_and_a_changed_cell_writes_only_itself() {
        let (mut screen, styles) = (Screen::default(), Styles::default());
        let mut out = vec![];
        screen.update(grid("abcd"), None, &styles, CAPS, &mut out);
        assert!(String::from_utf8_lossy(&out).contains("abcd"));
        out.clear();
        screen.update(grid("abcd"), None, &styles, CAPS, &mut out);
        assert_eq!(String::from_utf8_lossy(&out), "\x1b[?2026h\x1b[?25l\x1b[0m\x1b[?2026l");
        out.clear();
        screen.update(grid("abXd"), Some(Cursor { col: 0, row: 0, shape: Shape::Bar }), &styles, CAPS, &mut out);
        let written = String::from_utf8_lossy(&out);
        assert!(written.contains("\x1b[1;3H\x1b[0;38;2;255;255;255;48;2;0;0;0mX"), "{written:?}");
        assert!(written.contains("\x1b[6 q"), "{written:?}");
    }

    #[test]
    fn palette_picks_the_cube_and_the_grey_ramp() {
        assert_eq!(palette256([255, 0, 0]), 196);
        assert_eq!(palette256([128, 128, 128]), 244);
        assert_eq!(ansi16([250, 250, 250]), 15);
    }
}

//! The terminal's screen as data: a grid of cells, each a character in an
//! interned style. Painting (paint.rs) fills one; the renderer
//! (render.rs) writes the difference between two.

use rustc_hash::FxHashMap;

/// An sRGB colour.
pub type Rgb = [u8; 3];

/// How a style underlines its text (SGR 4 and its colon forms).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Underline {
    #[default]
    None,
    Line,
    Double,
    Wave,
    Dotted,
    Dashed,
}

/// What a terminal shows of a face.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Style {
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub italic: bool,
    pub underline: Underline,
    pub underline_color: Option<Rgb>,
    pub strike: bool,
}

impl Style {
    /// Plain text in FG on BG.
    pub const fn plain(fg: Rgb, bg: Rgb) -> Self {
        Style { fg, bg, bold: false, italic: false, underline: Underline::None, underline_color: None, strike: false }
    }
}

/// An index into `Styles`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StyleId(pub u16);

/// Every style painted, each once: a cell names its style by id.
#[derive(Debug)]
pub struct Styles {
    ids: FxHashMap<Style, StyleId>,
    all: Vec<Style>,
}

/// The styles kept before the table starts over (a fade or a rainbow
/// mints one per colour).
const MAX_STYLES: usize = 4096;

impl Default for Styles {
    fn default() -> Self {
        let mut styles = Styles { ids: FxHashMap::default(), all: vec![] };
        styles.intern(Style::plain([255, 255, 255], [0, 0, 0]));
        styles
    }
}

impl Styles {
    pub fn intern(&mut self, style: Style) -> StyleId {
        if let Some(&id) = self.ids.get(&style) {
            return id;
        }
        let id = StyleId(u16::try_from(self.all.len()).expect("styles bounded by MAX_STYLES"));
        self.all.push(style);
        self.ids.insert(style, id);
        id
    }
    pub fn get(&self, id: StyleId) -> &Style {
        &self.all[usize::from(id.0)]
    }
    /// Whether the table is full: the next paint starts it over, and
    /// with it every id a grid on screen names.
    pub fn full(&self) -> bool {
        self.all.len() >= MAX_STYLES
    }
}

/// One character cell. A wide character's cell has WIDTH 2 and the cell
/// after it WIDTH 0, a continuation that shows nothing of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub width: u8,
    pub style: StyleId,
}

impl Cell {
    pub const fn blank(style: StyleId) -> Self {
        Cell { ch: ' ', width: 1, style }
    }
}

/// The screen: ROWS rows of COLS cells, row after row. A cell showing a
/// grapheme cluster longer than one character (an emoji sequence) keeps
/// the cluster in CLUSTERS, by its index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grid {
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<Cell>,
    pub clusters: FxHashMap<usize, Box<str>>,
}

impl Grid {
    pub fn new(cols: u16, rows: u16, fill: Cell) -> Self {
        Grid { cols, rows, cells: vec![fill; usize::from(cols) * usize::from(rows)], clusters: FxHashMap::default() }
    }

    pub fn index(&self, col: u16, row: u16) -> usize {
        usize::from(row) * usize::from(self.cols) + usize::from(col)
    }

    /// Put CH, WIDTH columns wide, at COL, ROW: a wide character that
    /// would cross the right edge shows as blanks, as a terminal's own
    /// line would not hold it; any wide character it overwrites in part
    /// leaves blanks too. CLUSTER is the whole grapheme when CH begins a
    /// longer one.
    pub fn put(&mut self, col: i32, row: i32, ch: char, width: u8, style: StyleId, cluster: Option<&str>) {
        let (Ok(c), Ok(r)) = (u16::try_from(col), u16::try_from(row)) else { return };
        if c >= self.cols || r >= self.rows {
            return;
        }
        let width = width.max(1);
        if c + u16::from(width) > self.cols {
            for x in c..self.cols {
                self.set(x, r, Cell::blank(style));
            }
            return;
        }
        self.set(c, r, Cell { ch, width, style });
        let at = self.index(c, r);
        match cluster {
            Some(text) => { self.clusters.insert(at, text.into()); }
            None => {}
        }
        for x in 1..u16::from(width) {
            self.set(c + x, r, Cell { ch: ' ', width: 0, style });
        }
    }

    /// Blank cells COL.. COL+WIDTH of ROW in STYLE, clipped to the grid.
    pub fn fill(&mut self, col: i32, row: i32, width: i32, height: i32, style: StyleId) {
        let x0 = col.max(0);
        let x1 = (col + width).min(i32::from(self.cols));
        let y0 = row.max(0);
        let y1 = (row + height).min(i32::from(self.rows));
        for y in y0..y1 {
            for x in x0..x1 {
                self.set(x as u16, y as u16, Cell::blank(style));
            }
        }
    }

    /// Set one cell, mending a wide character it splits: the other half
    /// of the wide character becomes a blank of its style.
    fn set(&mut self, col: u16, row: u16, cell: Cell) {
        let at = self.index(col, row);
        let old = self.cells[at];
        self.clusters.remove(&at);
        if old.width == 0 && cell.width != 0 && col > 0 {
            // Overwriting a continuation: its leader loses its right half.
            let lead = at - 1;
            if self.cells[lead].width == 2 {
                self.cells[lead] = Cell::blank(self.cells[lead].style);
                self.clusters.remove(&lead);
            }
        }
        if old.width == 2 && cell.width != 2 && col + 1 < self.cols {
            let next = at + 1;
            if self.cells[next].width == 0 {
                self.cells[next] = Cell::blank(self.cells[next].style);
            }
        }
        self.cells[at] = cell;
    }

    /// The text of ROW, for tests and diagnostics.
    #[cfg(test)]
    pub fn row_text(&self, row: u16) -> String {
        (0..self.cols).map(|c| self.cells[self.index(c, row)]).filter(|c| c.width != 0).map(|c| c.ch).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_character_takes_two_cells_and_overwriting_half_blanks_the_rest() {
        let mut grid = Grid::new(6, 1, Cell::blank(StyleId(0)));
        grid.put(1, 0, '漢', 2, StyleId(0), None);
        assert_eq!(grid.row_text(0), " 漢   ");
        grid.put(2, 0, 'x', 1, StyleId(0), None);
        assert_eq!(grid.row_text(0), "  x   ");
        grid.put(5, 0, '字', 2, StyleId(0), None);
        assert_eq!(grid.row_text(0), "  x   ", "a wide character crossing the edge shows as a blank");
    }
}

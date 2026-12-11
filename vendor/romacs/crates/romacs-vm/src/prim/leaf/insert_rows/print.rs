//! Rows printed: their text, read from the rows with no Lisp called and
//! nothing allocated in the heap, and its runs as layers (layers.rs).
use super::{data, Column, Fault, Leaf, RowSpec, Value, Wide, R, ROWS_A_POLL};
use crate::store_val::StoreVal;
use romacs_store::props::Prop;
use romacs_store::PropSet;
use std::io::Write as _;
use std::ops::Range;

/// The most properties of its own a cell's character may have: a text
/// button's are seven or so.
const OWN: usize = 12;
/// The longest cell printed here, in bytes: past it Lisp prints it, which
/// can be quit.
const LONGEST: usize = 1 << 16;
/// The most properties a category symbol's plist is read for.
const CATEGORY_PROPERTIES: usize = 64;

/// What a run's properties are made of, under its row's.
#[derive(PartialEq)]
pub(super) enum Layer {
    /// A layer the columns share (`RowSpec::shared`): a lead, a cell's
    /// text with none of its own, or its ellipsis, a gap; none, the newline.
    Slot(usize),
    /// A cell's text with properties of its own, OWN, or whose ellipsis
    /// shows in place of it, HIDDEN.
    Own { column: usize, own: PropSet<StoreVal>, hidden: bool },
}

/// Rows printed: their text, in GNU's internal form, which is UTF-8 here;
/// its runs, and where each row's end, when rows have properties; each
/// row's values of them; how many rows.
pub(super) struct Printed {
    pub(super) text: Vec<u8>,
    pub(super) runs: Vec<(usize, Layer)>,
    pub(super) ends: Vec<usize>,
    pub(super) values: Vec<Value>,
    pub(super) rows: usize,
    /// The first run of the row printing, when runs of two rows are not one.
    row_from: Option<usize>,
}

/// Rows printed, with the spec that makes their properties.
pub(crate) struct PrintedRows {
    spec: RowSpec,
    printed: Printed,
}

impl PrintedRows {
    pub(crate) fn rows(&self) -> usize {
        self.printed.rows
    }
}

impl Printed {
    fn push(&mut self, len: usize, layer: Layer) {
        if len == 0 {
            return;
        }
        let in_row = self.row_from.is_none_or(|from| self.runs.len() > from);
        match self.runs.last_mut() {
            Some((last, at)) if in_row && *at == layer => *last += len,
            _ => self.runs.push((len, layer)),
        }
    }

    /// The end of a row, its newline.
    fn end_row(&mut self) {
        self.text.push(b'\n');
        self.push(1, Layer::Slot(0));
        self.rows += 1;
        if self.row_from.is_some() {
            self.ends.push(self.runs.len());
            self.row_from = Some(self.runs.len());
        }
    }

    fn spaces(&mut self, columns: usize, layer: Layer) {
        self.text.resize(self.text.len() + columns, b' ');
        self.push(columns, layer);
    }
}

/// An integer's digits, its sign too.
struct Digits {
    bytes: [u8; 20],
    len: usize,
}

impl Digits {
    fn of(n: i64) -> Self {
        let mut bytes = [0; 20];
        let mut rest = &mut bytes[..];
        // Twenty bytes take any i64.
        let _ = write!(rest, "{n}");
        let len = 20 - rest.len();
        Self { bytes, len }
    }
}

/// A cell's text: a string's, in ASCII or not, or an integer's.
enum Content<'a> {
    Ascii(&'a [u8]),
    Digits(Digits),
    Text(&'a str),
}

impl Content<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            Content::Ascii(bytes) => bytes,
            Content::Digits(digits) => &digits.bytes[..digits.len],
            Content::Text(text) => text.as_bytes(),
        }
    }
}

/// A cell of a row as it prints: its whole text, its properties run by run
/// (none: one bare run), and the bytes that show of it, in how many
/// columns, whether the ellipsis follows them and whether the rest stays,
/// shown as the ellipsis.
struct Printable<'a> {
    content: Content<'a>,
    runs: Vec<(Range<usize>, PropSet<StoreVal>)>,
    shown: usize,
    columns: usize,
    elided: bool,
    hidden: bool,
}

/// How a cell fits its column: as `Printable`'s fields of the same names.
struct Fit {
    shown: usize,
    columns: usize,
    elided: bool,
    hidden: bool,
}

impl RowSpec {
    /// How CONTENT, COLUMNS wide, shows in COLUMN, or None where Lisp
    /// prints it.  A cut cell ends in the ellipsis, its dots before it
    /// dropped; one too narrow for the ellipsis ends in none.
    fn fit(&self, column: &Column, content: &Content<'_>, columns: usize) -> Option<Fit> {
        let whole = Fit { shown: content.bytes().len(), columns, elided: false, hidden: false };
        let Some(width) = column.width.filter(|&width| columns > width) else { return Some(whole) };
        match column.wide {
            Wide::Lisp => return None,
            Wide::Whole => return Some(whole),
            Wide::Cut | Wide::Hide => {}
        }
        let hidden = column.wide == Wide::Hide && !self.ellipsis.is_empty();
        if hidden && width < self.ellipsis_columns {
            return None;
        }
        let elided = hidden || width > self.ellipsis_columns;
        let (mut shown, mut used) = self.prefix(content, if elided { width - self.ellipsis_columns } else { width });
        if elided && !self.ellipsis.is_empty() {
            let (kept, dropped) = self.without_dots(content.bytes(), shown);
            (shown, used) = (kept, used - dropped);
        }
        Some(Fit { shown, columns: used, elided, hidden })
    }

    /// The bytes of CONTENT that show in END columns, and their columns.
    fn prefix(&self, content: &Content<'_>, end: usize) -> (usize, usize) {
        let Content::Text(text) = content else {
            let shown = end.min(content.bytes().len());
            return (shown, shown);
        };
        let mut used = 0;
        for (at, c) in text.char_indices() {
            let next = used + self.rule.width(c as u32);
            if next > end {
                return (at, used);
            }
            used = next;
        }
        (text.len(), used)
    }

    /// The end of TEXT's first END bytes, no stacked dots before an
    /// ellipsis: a last `.` or `…` dropped, and a `?` or `!` after one,
    /// again; and the columns dropped.
    fn without_dots(&self, text: &[u8], mut end: usize) -> (usize, usize) {
        const DOTS: &[u8] = "…".as_bytes();
        let dot = |end: usize| match &text[..end] {
            [.., b'.'] => Some((1, 1)),
            head if head.ends_with(DOTS) => Some((DOTS.len(), self.rule.width(0x2026))),
            _ => None,
        };
        let mut dropped = 0;
        loop {
            if let Some((bytes, columns)) = dot(end) {
                (end, dropped) = (end - bytes, dropped + columns);
            } else if let [.., b'?' | b'!'] = &text[..end] && dot(end - 1).is_some() {
                (end, dropped) = (end - 1, dropped + 1);
            } else {
                return (end, dropped);
            }
        }
    }

    /// CELL printed in column N, the LAST or not.
    fn print(&self, out: &mut Printed, n: usize, cell: &Printable<'_>, last: bool) {
        let column = &self.columns[n];
        let [lead, bare, gap] = self.slots[n];
        let filled = cell.columns + if cell.elided { self.ellipsis_columns } else { 0 };
        let pad = if cell.hidden { 0 } else { column.width.unwrap_or(0).saturating_sub(filled) };
        if column.right {
            out.spaces(pad, Layer::Slot(lead));
        }
        let bytes = cell.content.bytes();
        let end = if cell.hidden { bytes.len() } else { cell.shown };
        out.text.extend_from_slice(&bytes[..end]);
        if cell.runs.is_empty() {
            out.push(cell.shown, Layer::Slot(bare));
            out.push(end - cell.shown, Layer::Own { column: n, own: PropSet::default(), hidden: true });
        }
        for (run, own) in &cell.runs {
            let (from, to) = (run.start.min(end), run.end.min(end));
            let cut = cell.shown.clamp(from, to);
            out.push(cut - from, Layer::Own { column: n, own: own.clone(), hidden: false });
            out.push(to - cut, Layer::Own { column: n, own: own.clone(), hidden: true });
        }
        if cell.elided && !cell.hidden {
            out.text.extend_from_slice(self.ellipsis.as_bytes());
            out.push(self.ellipsis.len(), Layer::Slot(bare));
        }
        if !column.right {
            out.spaces(pad, Layer::Slot(gap));
        }
        if !last {
            out.spaces(column.gap, Layer::Slot(gap));
        }
    }

    /// A print of no row yet, with room for ROWS.
    fn empty_print(&self, rows: usize) -> Printed {
        let line = self.columns.iter().map(|column| column.width.unwrap_or(16) + column.gap).sum::<usize>();
        let joined = self.properties.is_empty();
        Printed {
            text: Vec::with_capacity(rows * line.min(256)),
            runs: Vec::with_capacity(if joined { 16 } else { rows * (self.columns.len() + 1) }),
            ends: Vec::with_capacity(if joined { 0 } else { rows }),
            values: Vec::with_capacity(rows * self.properties.len()),
            rows: 0,
            row_from: (!joined).then_some(0),
        }
    }
}

/// Whether every byte of TEXT is a character and a column of its own.
fn one_column_each(text: &[u8]) -> bool {
    text.iter().fold(0, |other, &b| other | u8::from(b < 0x20) | u8::from(b > 0x7e)) == 0
}

impl Leaf<'_> {
    /// Up to COUNT of ROWS from START, printed by SPEC, up to the first that
    /// takes Lisp to print.  A press quits: nothing is inserted yet.
    pub(crate) fn print_rows(&mut self, spec: RowSpec, rows: Value, start: usize, count: usize) -> R<PrintedRows> {
        let printed = self.quittable(|cx| {
            let mut stop = cx.native_stop();
            loop {
                if let Some(rows) = cx.print_rows_until(&spec, rows, start, count, &stop)? {
                    return Ok(rows);
                }
                cx.native_poll()?;
                // Stopped for something that does not quit.
                stop = crate::quit::NativeStop::never();
            }
        })?;
        Ok(PrintedRows { spec, printed })
    }

    /// ROWS inserted at point as one change after its hooks, BEFORE the
    /// markers there or after (`insert_prepared`).  Returns the characters
    /// inserted.
    pub(crate) fn insert_printed(&mut self, rows: PrintedRows, before: bool) -> R<i64> {
        let PrintedRows { spec, printed: Printed { text, runs, values, ends, .. } } = rows;
        let (runs, uninterned) = self.property_runs(&spec, runs, &values, &ends);
        self.insert_prepared(&text, runs, uninterned, before)
    }

    /// `print_rows`, None when STOP is due.
    fn print_rows_until(&self, spec: &RowSpec, rows: Value, start: usize, count: usize, stop: &crate::quit::NativeStop) -> R<Option<Printed>> {
        let rows = self.elements(rows)?;
        let mut out = spec.empty_print(rows.len().saturating_sub(start).min(count));
        let mut printable = Vec::with_capacity(spec.columns.len());
        let last = spec.columns.len().saturating_sub(1);
        for (n, &row) in rows.iter().skip(start).take(count).enumerate() {
            if n % ROWS_A_POLL == 0 && stop.due() { return Ok(None); }
            let cells = self.elements(row)?;
            printable.clear();
            if !self.printable_row(spec, &cells, &mut printable)? { break; }
            spec.row_values(row, &cells, &mut out.values)?;
            for (i, cell) in printable.iter().enumerate() {
                spec.print(&mut out, i, cell, i == last);
            }
            out.end_row();
        }
        Ok(if stop.due() { None } else { Some(out) })
    }

    /// Put the cells of a row that SPEC's columns print in OUT: whether all
    /// can be, none taking Lisp for what it is or for text that is not plain.
    fn printable_row<'a>(&'a self, spec: &RowSpec, cells: &[Value], out: &mut Vec<Printable<'a>>) -> R<bool> {
        for column in &spec.columns {
            let value = cells.get(column.cell).copied().unwrap_or(Value::NIL);
            let Some(cell) = self.cell(spec, column, value)? else { return Ok(false) };
            out.push(cell);
        }
        Ok(true)
    }

    /// VALUE as a cell of COLUMN, or None where Lisp prints it.
    fn cell<'a>(&'a self, spec: &RowSpec, column: &Column, value: Value) -> R<Option<Printable<'a>>> {
        let (content, runs, columns) = match (value.integer_value(), self.vm.str_view(value)) {
            (Some(n), _) => {
                let digits = Digits::of(n);
                let columns = digits.len;
                (Content::Digits(digits), vec![], columns)
            }
            (None, Some(view)) if view.bytes().len() > LONGEST => return Ok(None),
            (None, Some(view)) if one_column_each(view.bytes()) => {
                let Some(runs) = self.own_runs(spec, value, view.bytes().len()) else { return Ok(None) };
                (Content::Ascii(view.bytes()), runs, view.bytes().len())
            }
            (None, Some(view)) => {
                let plain = view.is_multibyte() || view.bytes().is_ascii();
                let Some(text) = std::str::from_utf8(view.bytes()).ok().filter(|_| plain) else { return Ok(None) };
                if column.ltr && text.chars().any(romacs_core::bidi::strong_right_to_left) { return Ok(None); }
                let Some(runs) = self.own_runs(spec, value, text.len()) else { return Ok(None) };
                let Some(columns) = self.plain_columns(spec, text)? else { return Ok(None) };
                (Content::Text(text), runs, columns)
            }
            (None, None) if value == Value::NIL => (Content::Ascii(b""), vec![], 0),
            _ => return Ok(None),
        };
        let Some(fit) = spec.fit(column, &content, columns) else { return Ok(None) };
        Ok(Some(Printable { content, runs, shown: fit.shown, columns: fit.columns, elided: fit.elided, hidden: fit.hidden }))
    }

    /// STRING's properties run by run, none for a bare string, or None when
    /// one shapes its text, is a row's, or they are too many.
    fn own_runs(&self, spec: &RowSpec, string: Value, len: usize) -> Option<Vec<(Range<usize>, PropSet<StoreVal>)>> {
        let Some(data::Object::String(s) | data::Object::RawString(s)) = self.vm.object_if(string) else { return Some(vec![]) };
        if s.properties.is_empty() {
            return Some(vec![]);
        }
        let runs: Vec<_> = s.properties.runs().iter(0..len).map(|(run, set)| (run, set.clone())).collect();
        let plain = |p: &Prop<StoreVal>| !spec.shaping.contains(&p.key)
            && spec.properties.iter().all(|(k, _)| *k != p.key)
            && (p.key != spec.category.0 || self.plain_category(spec, &p.value));
        runs.iter().all(|(_, set)| set.props().len() <= OWN && set.props().iter().all(plain)).then_some(runs)
    }

    /// Whether the plist of the category symbol VALUE has none of the
    /// properties that shape text.
    fn plain_category(&self, spec: &RowSpec, value: &StoreVal) -> bool {
        self.category_keys(value).is_some_and(|keys| keys.iter().all(|key| !spec.category.1.contains(key)))
    }

    /// The keys of the plist of the category symbol VALUE, or None where it
    /// is no symbol or its plist no short proper plist.
    pub(super) fn category_keys(&self, value: &StoreVal) -> Option<Vec<Value>> {
        let mut plist = self.symbol_plist(self.vm.store_pool.resolve(value)).ok()?;
        let mut keys = vec![];
        for _ in 0..CATEGORY_PROPERTIES {
            let Some((key, rest)) = self.pair(plist) else { return (plist == Value::NIL).then_some(keys) };
            let (_, next) = self.pair(rest)?;
            keys.push(key);
            plist = next;
        }
        None
    }

    /// TEXT's columns, or None when it is not one character a glyph on one
    /// line: a newline, a tab, a character some composition starts.
    fn plain_columns(&self, spec: &RowSpec, text: &str) -> R<Option<usize>> {
        let mut columns = 0;
        for c in text.chars() {
            if matches!(c, '\n' | '\t') {
                return Ok(None);
            }
            if let Some(table) = spec.compositions
                && self.vm.char_table_get(table, c as usize).map_err(Fault::Error)? != Value::NIL {
                return Ok(None);
            }
            columns += spec.rule.width(c as u32);
        }
        Ok(Some(columns))
    }
}

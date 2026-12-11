//! Rows of cells as text and its properties, for `romacs-insert-rows`
//! (`prims/insert_rows.rs`): what a print reads once (here), the rows printed
//! with no Lisp called and nothing allocated in the heap (print.rs), and
//! their properties as the store's sets, made at the insertion (layers.rs).
use super::*;
use crate::properties::Key;
use crate::store_val::{store_key, StoreVal};
use crate::width_rule::WidthRule;
use layers::{ColumnLayers, Pairs};
use romacs_store::Key as StoreKey;
use std::borrow::Cow;

mod layers;
mod print;
pub(crate) use print::PrintedRows;

type R<T> = std::result::Result<T, Fault>;

/// The rows printed or matched between two asks whether to quit.
pub(super) const ROWS_A_POLL: usize = 64;
/// The most columns a column fills, or spaces follow it.
const WIDEST: usize = 10_000;

/// A column: which element of a row is its cell, the columns it fills, how
/// a cell that does not fit them prints, and the properties of its text.
struct Column {
    cell: usize,
    width: Option<usize>,
    right: bool,
    /// The spaces after it, unless it is the last.
    gap: usize,
    wide: Wide,
    /// Whether a cell with a strong right-to-left character takes Lisp.
    ltr: bool,
    layers: ColumnLayers,
}

/// How a cell wider than its column's WIDTH prints.
#[derive(Clone, Copy, PartialEq)]
enum Wide {
    /// Cut to WIDTH, ending in the ellipsis.
    Cut,
    /// Kept whole, the tail a cut would drop shown as the ellipsis
    /// (`display`).
    Hide,
    /// Kept whole.
    Whole,
    /// By Lisp.
    Lisp,
}

/// Where a whole row's value of a property comes from.
enum Source {
    Cell(usize),
    Row,
    Constant(Value),
}

/// What a print of rows reads once.
pub(crate) struct RowSpec {
    columns: Vec<Column>,
    /// The layers the columns share, each once (`layers::share`).
    shared: Vec<Pairs>,
    /// Each column's lead, bare text and gap, in SHARED.
    slots: Vec<[usize; 3]>,
    properties: Vec<(StoreKey, Source)>,
    ellipsis: String,
    ellipsis_columns: usize,
    /// (display ELLIPSIS), over the tail a cut cell hides.
    hidden: (StoreKey, StoreVal),
    rule: WidthRule,
    /// `composition-function-table`, by which characters may show as one.
    compositions: Option<Value>,
    /// The properties a cell of which is no plain text.
    shaping: Vec<StoreKey>,
    /// `category`, and what its symbol's plist may not have for plain text.
    category: (StoreKey, [Value; 3]),
    /// Whether a key of the columns or the rows is a collectible symbol.
    uninterned: bool,
}

/// A column's options, as read from its plist.
struct Options {
    gap: usize,
    wide: Wide,
    ltr: bool,
    whole: Pairs,
    under: Pairs,
    pad: Pairs,
}

impl Leaf<'_> {
    /// COLUMNS and PROPERTIES of `romacs-insert-rows`, checked, with the
    /// current buffer's widths; None where a display table changes them.
    pub(crate) fn row_spec(&mut self, columns: Value, properties: Value, ellipsis: Value) -> R<Option<RowSpec>> {
        if self.display_table()?.is_some() {
            return Ok(None);
        }
        let columns = self.vector_values(columns)?.into_iter().map(|column| self.row_column(column)).collect::<R<Vec<_>>>()?;
        let sources = self.row_sources(properties)?;
        let display = self.key("display")?;
        // One key has one run a character.
        let row_key = |key: StoreKey| sources.iter().filter(|(k, _)| *k == key).count();
        let hides = |c: &Column| (c.wide == Wide::Hide).then_some(display);
        if sources.iter().any(|&(key, _)| row_key(key) > 1)
            || columns.iter().flat_map(|c| c.layers.keys().chain(hides(c))).any(|key| row_key(key) > 0) {
            return Err(Fault::Error("A property of a whole row is given twice".into()));
        }
        let keys = columns.iter().flat_map(|c| c.layers.keys()).chain(sources.iter().map(|&(key, _)| key));
        let uninterned = keys.collect::<Vec<_>>().into_iter().any(|key| self.vm.is_uninterned_key(crate::store_val::key_from_store(key)));
        let rule = self.vm.width_rule().map_err(Fault::Error)?;
        let shaping = ["display", "composition", "invisible"].into_iter().map(|name| self.key(name)).collect::<R<Vec<_>>>()?;
        let category = (self.key("category")?, [self.intern("display"), self.intern("invisible"), self.intern("composition")]);
        let (shared, slots) = layers::share(columns.iter().map(|column| &column.layers));
        let text = if ellipsis == Value::NIL { String::new() } else { self.string_text(ellipsis)? };
        Ok(Some(RowSpec {
            ellipsis_columns: rule.string_columns(&text), ellipsis: text, hidden: (display, self.vm.store_pool.intern(ellipsis)),
            rule, compositions: self.composition_table()?, columns, shared, slots, properties: sources, shaping, category, uninterned,
        }))
    }

    /// The store's key of the symbol NAME.
    fn key(&mut self, name: &str) -> R<StoreKey> {
        let symbol = self.intern(name);
        Key::of(symbol).map(store_key).ok_or_else(|| Fault::Wrong("symbolp", symbol))
    }

    /// PROPERTIES, each (PROPERTY . SOURCE).
    fn row_sources(&self, properties: Value) -> R<Vec<(StoreKey, Source)>> {
        let mut sources = vec![];
        for pair in self.proper_list(properties)? {
            let (key, source) = self.pair(pair).ok_or_else(|| Fault::Wrong("consp", pair))?;
            let source = match (source.integer_value(), self.pair(source)) {
                (Some(n), _) => Source::Cell(usize::try_from(n).map_err(|_| Fault::Wrong("natnump", source))?),
                (None, Some((value, _))) => Source::Constant(value),
                (None, None) if source == Value::TRUE => Source::Row,
                _ => return Err(Fault::Wrong("natnump", source)),
            };
            sources.push((Key::of(key).map(store_key).ok_or_else(|| Fault::Wrong("symbolp", key))?, source));
        }
        Ok(sources)
    }

    /// COLUMN as [CELL WIDTH ALIGN PROPERTIES OPTIONS].
    fn row_column(&mut self, column: Value) -> R<Column> {
        let fields = self.vector_values(column)?;
        let field = |n: usize| fields.get(n).copied().unwrap_or(Value::NIL);
        let options = self.column_options(field(4))?;
        let props = self.column_plist(field(3))?;
        Ok(Column {
            cell: natural(field(0))?,
            width: if field(1) == Value::NIL { None } else { Some(natural(field(1))?.min(WIDEST)) },
            right: field(2) == self.intern("right"),
            gap: options.gap, wide: options.wide, ltr: options.ltr,
            layers: ColumnLayers::new(props, options.under, options.whole, &options.pad),
        })
    }

    /// OPTIONS, a plist of `:gap`, `:cut`, `:elide`, `:borrow`, `:ltr`,
    /// `:whole`, `:under` and `:pad`.
    fn column_options(&mut self, options: Value) -> R<Options> {
        let mut read = Options { gap: 1, wide: Wide::Cut, ltr: false, whole: vec![], under: vec![], pad: vec![] };
        let (mut cut, mut hide, mut borrow) = (true, false, false);
        let plist = self.proper_list(options)?;
        for pair in plist.chunks(2) {
            let &[key, value] = pair else { return Err(Fault::Wrong("plistp", options)) };
            let name = self.symbol_name(key).ok();
            match name.as_deref() {
                Some(":gap") => read.gap = natural(value)?.min(WIDEST),
                Some(":cut") => cut = value != Value::NIL,
                Some(":elide") if value == Value::NIL || value == self.intern("display") => hide = value != Value::NIL,
                Some(":elide") => return Err(Fault::Error("A column's :elide is nil or `display'".into())),
                Some(":borrow") => borrow = value != Value::NIL,
                Some(":ltr") => read.ltr = value != Value::NIL,
                Some(":whole") => read.whole = self.column_plist(value)?,
                Some(":under") => read.under = self.column_plist(value)?,
                Some(":pad") => read.pad = self.column_plist(value)?,
                _ => return Err(Fault::Error("A column's option is none of :gap, :cut, :elide, :borrow, :ltr, :whole, :under, :pad".into())),
            }
        }
        read.wide = match (borrow, cut, hide) {
            (true, _, _) => Wide::Lisp,
            (false, false, _) => Wide::Whole,
            (false, true, true) => Wide::Hide,
            (false, true, false) => Wide::Cut,
        };
        Ok(read)
    }

    /// PLIST's properties, a key given again putting its value in place,
    /// their values interned.
    fn column_plist(&mut self, plist: Value) -> R<Pairs> {
        let mut properties: Vec<(StoreKey, Value)> = vec![];
        for pair in self.proper_list(plist)?.chunks(2) {
            let &[key, value] = pair else { return Err(Fault::Wrong("plistp", plist)) };
            let key = Key::of(key).map(store_key).ok_or_else(|| Fault::Wrong("symbolp", key))?;
            match properties.iter_mut().find(|(k, _)| *k == key) {
                Some(put) => put.1 = value,
                None => properties.push((key, value)),
            }
        }
        Ok(properties.into_iter().map(|(key, value)| (key, self.vm.store_pool.intern(value))).collect())
    }

    /// The elements of the proper list LIST.
    fn proper_list(&self, list: Value) -> R<Vec<Value>> {
        self.vm.list_values(list).map_err(|error| match &*error {
            "circular list" => Fault::Circular(list),
            _ => Fault::Wrong("listp", list),
        })
    }

    /// A vector's elements or a list's.
    pub(super) fn elements(&self, sequence: Value) -> R<Cow<'_, [Value]>> {
        match self.vm.object_if(sequence) {
            Some(data::Object::Vector(elements)) => Ok(Cow::Borrowed(elements)),
            _ => match self.proper_list(sequence) {
                Ok(elements) => Ok(Cow::Owned(elements)),
                Err(Fault::Wrong(..)) => Err(Fault::Wrong("sequencep", sequence)),
                Err(fault) => Err(fault),
            },
        }
    }
}

/// V as a natural number.
fn natural(v: Value) -> R<usize> {
    v.integer_value().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| Fault::Wrong("natnump", v))
}

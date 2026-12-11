//! Printed rows' properties as the store's sets, made at the insertion.
//! A run's set is its row's properties over its column's layer: the lead
//! of a right-aligned cell, the cell's text, or the spaces after it.  The
//! columns' layers are interned once a print, the rows' values once a row,
//! and each set a row's runs share is made once for the row.
use super::print::Layer;
use super::{Fault, Leaf, RowSpec, Source, StoreKey, Value, R};
use crate::properties::Key;
use crate::store_val::{key_from_store, store_key, StoreVal};
use romacs_store::props::Prop;
use romacs_store::{PropSet, Typed};

/// Properties newest first, as a run's plist holds them.
pub(super) type Pairs = Vec<(StoreKey, StoreVal)>;

/// `add-text-properties` of PAIRS on a run whose properties are LIST: a key
/// it has takes the new value in place, another goes in front.
fn add(list: &mut Pairs, pairs: &[(StoreKey, StoreVal)]) {
    for (key, value) in pairs {
        match list.iter_mut().find(|(k, _)| k == key) {
            Some(put) => put.1 = value.clone(),
            None => list.insert(0, (*key, value.clone())),
        }
    }
}

/// The PAIRS whose key neither LIST nor CARRIED has, in front of it.
fn add_under(list: &mut Pairs, pairs: &[(StoreKey, StoreVal)], carried: &[StoreKey]) {
    for (key, value) in pairs {
        if list.iter().all(|(k, _)| k != key) && !carried.contains(key) {
            list.insert(0, (*key, value.clone()));
        }
    }
}

/// A column's properties: PROPS on its cell's text, UNDER there where the
/// cell has not the key, PAD on the spaces after it, WHOLE on all it spans;
/// and the layers of a row they make, its lead, bare cell text and gap,
/// each the plist of a run with none of its own.
pub(super) struct ColumnLayers {
    props: Pairs,
    under: Pairs,
    whole: Pairs,
    pad_keys: Vec<StoreKey>,
    shared: [Pairs; 3],
}

impl ColumnLayers {
    pub(super) fn new(props: Pairs, under: Pairs, whole: Pairs, pad: &Pairs) -> Self {
        let mut lead = vec![];
        add(&mut lead, &whole);
        let mut gap = vec![];
        add(&mut gap, pad);
        add(&mut gap, &whole);
        let pad_keys = pad.iter().map(|&(key, _)| key).collect();
        let mut layers = Self { props, under, whole, pad_keys, shared: [lead, vec![], gap] };
        layers.shared[1] = layers.cell(vec![], None, &[]);
        layers
    }

    /// The keys the column puts.
    pub(super) fn keys(&self) -> impl Iterator<Item = StoreKey> + '_ {
        let pairs = self.props.iter().chain(&self.under).chain(&self.whole);
        pairs.map(|&(key, _)| key).chain(self.pad_keys.iter().copied())
    }

    /// The plist of a run of the cell's text with OWN properties, and those
    /// its category gives, CARRIED; HIDDEN (display ELLIPSIS) when the run is
    /// of a tail the ellipsis shows.
    fn cell(&self, mut own: Pairs, hidden: Option<&(StoreKey, StoreVal)>, carried: &[StoreKey]) -> Pairs {
        if let Some(hidden) = hidden {
            add(&mut own, std::slice::from_ref(hidden));
        }
        add_under(&mut own, &self.under, carried);
        add(&mut own, &self.props);
        add(&mut own, &self.whole);
        own
    }
}

/// The layers COLUMNS share, each once, the first none: each column's
/// lead, bare text and gap as their indices.
pub(super) fn share<'a>(columns: impl Iterator<Item = &'a ColumnLayers>) -> (Vec<Pairs>, Vec<[usize; 3]>) {
    let mut shared: Vec<Pairs> = vec![vec![]];
    let slots = columns.map(|column| column.shared.clone().map(|layer| {
        shared.iter().position(|had| *had == layer).unwrap_or_else(|| {
            shared.push(layer);
            shared.len() - 1
        })
    }));
    let slots = slots.collect();
    (shared, slots)
}

/// The set of ROW's properties over LAYER: their keys never meet.
fn set(row: &Pairs, layer: &Pairs) -> PropSet<StoreVal> {
    PropSet::from_distinct(row.iter().chain(layer).map(|(key, value)| Prop { key: *key, value: value.clone(), typed: Typed::None }))
}

impl Leaf<'_> {
    /// RUNS, with VALUES their rows' properties and ENDS the runs that end
    /// each row, as the store's sets; and whether a key of theirs is a
    /// collectible symbol.
    pub(super) fn property_runs(&mut self, spec: &RowSpec, runs: Vec<(usize, Layer)>, values: &[Value], ends: &[usize])
        -> (Vec<(usize, PropSet<StoreVal>)>, bool) {
        let width = spec.properties.len();
        let mut made: Vec<Option<PropSet<StoreVal>>> = vec![None; spec.shared.len()];
        let mut uninterned = spec.uninterned;
        let mut row: Pairs = Vec::with_capacity(width);
        let (mut values, mut ends) = (values.chunks(width.max(1)), ends.iter());
        let mut end = 0;
        let mut out = Vec::with_capacity(runs.len());
        for (n, (len, layer)) in runs.into_iter().enumerate() {
            if n == end && width > 0 {
                end = ends.next().copied().unwrap_or(usize::MAX);
                row.clear();
                let of_row = spec.properties.iter().zip(values.next().unwrap_or(&[])).rev();
                row.extend(of_row.map(|((key, _), &value)| (*key, self.vm.store_pool.intern(value))));
                made.fill(None);
            }
            let set = match layer {
                Layer::Slot(slot) => made[slot].get_or_insert_with(|| set(&row, &spec.shared[slot])).clone(),
                Layer::Own { column, own, hidden } => {
                    uninterned |= own.props().iter().any(|p| self.vm.is_uninterned_key(key_from_store(p.key)));
                    let carried = self.carried(spec, &own);
                    let own = own.props().iter().map(|p| (p.key, p.value.clone())).collect();
                    set(&row, &spec.columns[column].layers.cell(own, hidden.then_some(&spec.hidden), &carried))
                }
            };
            out.push((len, set));
        }
        (out, uninterned)
    }

    /// The keys OWN's category gives.
    fn carried(&self, spec: &RowSpec, own: &PropSet<StoreVal>) -> Vec<StoreKey> {
        let keys = own.get(spec.category.0).and_then(|category| self.category_keys(&category.value));
        keys.unwrap_or_default().into_iter().filter_map(|key| Key::of(key).map(store_key)).collect()
    }
}

impl RowSpec {
    /// Each row's values of SPEC's properties, in order, for ROW of CELLS.
    pub(super) fn row_values(&self, row: Value, cells: &[Value], out: &mut Vec<Value>) -> R<()> {
        for (_, source) in &self.properties {
            out.push(match source {
                Source::Cell(n) => *cells.get(*n).ok_or_else(|| Fault::Wrong("natnump", row))?,
                Source::Row => row,
                Source::Constant(value) => *value,
            });
        }
        Ok(())
    }
}

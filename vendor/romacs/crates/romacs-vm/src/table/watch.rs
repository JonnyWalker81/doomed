//! The entries an index derived from them watches (`list_index`): a store
//! into one counts against each kind of index watching it, so an index is
//! current exactly while its kind's count stands (and no collection ran).

/// The kinds of index that may watch an entry, a bit each.
pub(crate) const KINDS: usize = 6;

#[derive(Default, romacs_snapshot::Snapshot)]
pub(crate) struct Watch {
    /// The kinds watching each entry, by index; as long as the last watched.
    marks: Vec<u8>,
    /// The stores into watched entries so far, by kind.
    stores: [u64; KINDS],
}

impl Watch {
    /// A store into entry I: what watches it is told.
    #[inline]
    pub(crate) fn stored(&mut self, i: usize) {
        if let Some(&kinds) = self.marks.get(i)
            && kinds != 0
        {
            self.count(kinds);
        }
    }
    #[cold]
    fn count(&mut self, kinds: u8) {
        for (kind, stores) in self.stores.iter_mut().enumerate() {
            if kinds & (1 << kind) != 0 {
                *stores += 1;
            }
        }
    }
    /// Entry I is watched by KIND's indexes.
    pub(crate) fn watch(&mut self, i: usize, kind: usize) {
        if self.marks.len() <= i {
            self.marks.resize(i + 1, 0);
        }
        self.marks[i] |= 1 << kind;
    }
    /// Entry I is no longer watched by KIND's indexes.
    pub(crate) fn unwatch(&mut self, i: usize, kind: usize) {
        if let Some(kinds) = self.marks.get_mut(i) {
            *kinds &= !(1 << kind);
        }
    }
    /// The stores into entries KIND watches so far.
    pub(crate) fn stores(&self, kind: usize) -> u64 {
        self.stores[kind]
    }
}

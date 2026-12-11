//! The names a compilation treats as locally special: a file's value-less
//! `(defvar NAME)`s, and those a body declares. Every builder, lazy body and
//! top-level form of a file starts from the same set, so the set is shared
//! and copied only when one of them adds a name. What a closure keeps of it
//! (`Vm::kept_specials`) is then worked out once per set, not per lambda.
use crate::{NameSet, Vm};
use std::sync::Arc;

/// None when empty: a world image holds no empty table behind a pointer.
#[derive(Clone, Default, Debug, romacs_snapshot::Snapshot)]
pub(crate) struct LocalSpecials(Option<Arc<NameSet<String>>>);

impl LocalSpecials {
    /// Add NAME; false when it was there. Copies the set only when another
    /// holder shares it and NAME is new.
    pub(crate) fn insert(&mut self, name: String) -> bool {
        if self.contains(&name) {
            return false;
        }
        Arc::make_mut(self.0.get_or_insert_with(Default::default)).insert(name)
    }
    /// Add OTHER's names: a set with none takes OTHER's itself.
    pub(crate) fn union(&mut self, other: &Self) {
        match (&mut self.0, &other.0) {
            (_, None) => {}
            (None, Some(_)) => self.0 = other.0.clone(),
            (Some(mine), Some(theirs)) => {
                if !Arc::ptr_eq(mine, theirs) && theirs.iter().any(|name| !mine.contains(name)) {
                    Arc::make_mut(mine).extend(theirs.iter().cloned());
                }
            }
        }
    }
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.0.as_ref().is_some_and(|set| set.contains(name))
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_none()
    }
    pub(crate) fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |set| set.len())
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = &String> {
        self.0.iter().flat_map(|set| set.iter())
    }
    fn same(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl From<NameSet<String>> for LocalSpecials {
    fn from(names: NameSet<String>) -> Self {
        Self((!names.is_empty()).then(|| Arc::new(names)))
    }
}

/// The last set `Vm::kept_specials` answered for, under the specials state
/// it answered in, and its answer.
#[derive(Default, romacs_snapshot::Snapshot)]
pub(crate) struct KeptMemo(Option<(LocalSpecials, u64, Arc<[usize]>)>);

impl Vm {
    /// The slots of SET's names a closure made under it keeps, sorted by
    /// name: those not special everywhere already (eval.c Fdefvar keeps a
    /// value-less `defvar` in the interpreter environment only for a
    /// variable not yet special). A name with no symbol yet is interned, as
    /// reading it would have.
    pub(crate) fn kept_specials(&mut self, set: &LocalSpecials) -> Arc<[usize]> {
        if set.is_empty() {
            return Arc::from([]);
        }
        let key = self.special_changes;
        if let Some((held, at, kept)) = &self.kept_memo.0
            && held.same(set)
            && *at == key
        {
            return kept.clone();
        }
        let mut kept = Vec::with_capacity(set.len());
        for name in set.iter() {
            let slot = match self.names.get(name) { Some(&slot) => slot, None => self.slot(name) };
            if !self.slot_is_special(slot) {
                kept.push(slot);
            }
        }
        kept.sort_unstable_by(|&a, &b| self.symbol_names[a].cmp(&self.symbol_names[b]));
        let kept: Arc<[usize]> = kept.into();
        // Interning above may move no specials state, but read it again so
        // the memo holds the key its answer is valid under.
        let key = self.special_changes;
        self.kept_memo.0 = Some((set.clone(), key, kept.clone()));
        kept
    }
}

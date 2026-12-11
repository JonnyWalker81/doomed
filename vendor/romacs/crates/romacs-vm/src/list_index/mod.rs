//! Indexes of the growing lists Lisp keeps and reads as plain lists
//! (`features`, the timer lists, a Custom group's members, a theme's
//! settings, `current-load-list`'s end), so that a lookup or a change
//! finds its cell without walking the list. Each is derived from its list
//! and is current exactly while no collection has run and nothing has
//! stored into a cell or object it watches (`table::watch`); else it is
//! made again from the list. The lists stay the truth: what Lisp writes
//! to them it writes as GNU's code does.
//! An index holds Values as bits only, read while it is current.
use crate::{Value, Vm};

pub(crate) mod custom;
pub(crate) mod features;
pub(crate) mod load_list;
pub(crate) mod timers;

/// The kinds of index, each watching for itself: a store a timer list
/// sees leaves `features`' index current.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Features,
    Timers,
    IdleTimers,
    LoadList,
    Groups,
    Themes,
}

/// When an index of a kind was made current: the collections, and the
/// stores into the conses and objects its kind watches.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Stamp([u64; 3]);

#[derive(Default)]
pub(crate) struct ListIndexes {
    features: Option<features::FeatureIndex>,
    load_list: Option<load_list::LoadList>,
    /// `timer-list`'s and `timer-idle-list`'s.
    timers: [Option<timers::TimerIndex>; 2],
    groups: custom::Groups,
    themes: custom::Themes,
}

impl Vm {
    /// What KIND's indexes compare their stamps with.
    pub(crate) fn list_stamp(&self, kind: Kind) -> Stamp {
        let kind = kind as usize;
        Stamp([self.forwarded.collection_epoch, self.conses.watch.stores(kind), self.objects.watch.stores(kind)])
    }
    /// The entry V names, a private cons or object: (whether a cons, its
    /// index). An image's entries are never written, so never watched.
    fn watched_entry(&self, v: Value) -> Option<(bool, usize)> {
        if let Some(i) = v.index_if(3) {
            return (i < self.conses.len()).then_some((true, i));
        }
        let i = v.index_if(0)?.checked_sub(1)?;
        (i < self.objects.len()).then_some((false, i))
    }
    /// A store into V, a cons or object, makes KIND's indexes stale.
    pub(crate) fn watch_value(&mut self, v: Value, kind: Kind) {
        match self.watched_entry(v) {
            Some((true, i)) => self.conses.watch.watch(i, kind as usize),
            Some((false, i)) => self.objects.watch.watch(i, kind as usize),
            None => {}
        }
    }
    /// What `watch_value` watched for KIND, WATCHED, is watched no longer.
    pub(crate) fn unwatch_values(&mut self, watched: &mut Vec<Value>, kind: Kind) {
        for v in watched.drain(..) {
            match self.watched_entry(v) {
                Some((true, i)) => self.conses.watch.unwatch(i, kind as usize),
                Some((false, i)) => self.objects.watch.unwatch(i, kind as usize),
                None => {}
            }
        }
    }
}

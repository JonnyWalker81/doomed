//! Custom's indexes: a group's members (`custom-add-to-group`'s `member`
//! and `nconc`) and a theme's settings (`custom-push-theme`'s scan and
//! `delq`). Each kind holds an index per group or theme, all made again
//! once a store into a cell any of them watches, or a collection, makes
//! the kind stale. A list of other shapes than Custom makes is walked as
//! GNU walks it.
use super::{Kind, Stamp};
use crate::{Value, Vm};
use std::collections::{HashMap, HashSet};

/// New cells past which a list is indexed again rather than followed.
const FOLLOWED: usize = 64;

#[derive(Default)]
pub(crate) struct Groups {
    stamp: Stamp,
    indexes: HashMap<u64, Group>,
    watched: Vec<Value>,
}

/// A group's members, each (OPTION WIDGET) of symbols, and its last cell.
struct Group {
    head: Value,
    last: Value,
    members: HashSet<(u64, u64)>,
}

#[derive(Default)]
pub(crate) struct Themes {
    stamp: Stamp,
    indexes: HashMap<u64, Theme>,
    watched: Vec<Value>,
}

/// A theme's settings: each (PROP SYMBOL ...)'s cell by (PROP, SYMBOL),
/// one each, and each cell's previous (nil for the head).
struct Theme {
    head: Value,
    cells: HashMap<(u64, u64), Value>,
    previous: HashMap<u64, Value>,
}

/// Whether V is a symbol, compared by `equal` as by `eq`.
fn symbolp(v: Value) -> bool {
    v.tag() == 7 || v == Value::NIL || v == Value::TRUE
}

impl Vm {
    /// The first two elements of V, a list of at least two, and its cells.
    fn two(&self, v: Value) -> Option<(Value, Value, Value)> {
        let (first, rest) = self.cons_pair_if(v)?;
        let (second, _) = self.cons_pair_if(rest)?;
        Some((first, second, rest))
    }
    /// Make KIND's indexes again when stale: drop them all.
    fn fresh_kind(&mut self, kind: Kind) -> bool {
        let stamp = self.list_stamp(kind);
        let (old, watched) = match kind {
            Kind::Groups => (&mut self.list_indexes.groups.stamp, &mut self.list_indexes.groups.watched),
            _ => (&mut self.list_indexes.themes.stamp, &mut self.list_indexes.themes.watched),
        };
        if *old == stamp { return true; }
        *old = stamp;
        let mut watched = std::mem::take(watched);
        self.unwatch_values(&mut watched, kind);
        match kind {
            Kind::Groups => self.list_indexes.groups.indexes.clear(),
            _ => self.list_indexes.themes.indexes.clear(),
        }
        false
    }
    /// Watch V and, for an entry of a list, ENTRY's first two cells.
    fn watch_entry(&mut self, kind: Kind, cell: Value, entry: Value) {
        let rest = self.cons_pair_if(entry).map_or(Value::NIL, |(_, rest)| rest);
        for v in [cell, entry, rest] {
            self.watch_value(v, kind);
        }
        let watched = match kind {
            Kind::Groups => &mut self.list_indexes.groups.watched,
            _ => &mut self.list_indexes.themes.watched,
        };
        watched.extend([cell, entry, rest]);
    }
    /// Whether GROUP's MEMBERS hold (OPTION WIDGET), and their last cell
    /// (nil when none); None when MEMBERS have no index.
    pub(crate) fn group_member(&mut self, group: Value, members: Value, [option, widget]: [Value; 2]) -> Option<(bool, Value)> {
        if !symbolp(option) || !symbolp(widget) { return None; }
        self.fresh_kind(Kind::Groups);
        // A last cell that is no longer last, as when another group shares
        // the list, makes the index again rather than append past its end.
        let stale = self.list_indexes.groups.indexes.get(&group.0)
            .is_none_or(|index| index.head != members || self.cons_pair_if(index.last).is_some_and(|(_, rest)| rest != Value::NIL));
        if stale {
            let index = self.index_group(members)?;
            self.list_indexes.groups.indexes.insert(group.0, index);
        }
        let index = &self.list_indexes.groups.indexes[&group.0];
        Some((index.members.contains(&(option.0, widget.0)), index.last))
    }
    fn index_group(&mut self, members: Value) -> Option<Group> {
        let mut index = Group { head: members, last: Value::NIL, members: HashSet::new() };
        let mut tail = members;
        for _ in 0..=self.list_limit() {
            if tail == Value::NIL { return Some(index); }
            let (entry, rest) = self.cons_pair_if(tail)?;
            let (option, widget, second) = self.two(entry)?;
            if !symbolp(option) || !symbolp(widget) || self.cons_pair_if(second)?.1 != Value::NIL { return None; }
            self.watch_entry(Kind::Groups, tail, entry);
            index.members.insert((option.0, widget.0));
            (index.last, tail) = (tail, rest);
        }
        None
    }
    /// GROUP's members are HEAD now, CELL holding ENTRY last.
    pub(crate) fn group_added(&mut self, group: Value, [head, cell, entry]: [Value; 3]) {
        let Some((option, widget, _)) = self.two(entry) else { return };
        self.watch_entry(Kind::Groups, cell, entry);
        let stamp = self.list_stamp(Kind::Groups);
        let Some(index) = self.list_indexes.groups.indexes.get_mut(&group.0) else { return };
        index.members.insert((option.0, widget.0));
        (index.head, index.last) = (head, cell);
        self.list_indexes.groups.stamp = stamp;
    }
    /// The cell of THEME's SETTINGS holding (PROP SYMBOL ...) and the cell
    /// before it (nil when the head), both nil when none does; None when
    /// SETTINGS have no index.
    pub(crate) fn theme_entry(&mut self, theme: Value, settings: Value, key: (u64, u64)) -> Option<(Value, Value)> {
        self.fresh_kind(Kind::Themes);
        let followed = match self.list_indexes.themes.indexes.remove(&theme.0) {
            Some(index) if index.head == settings => Some(index),
            Some(index) => self.follow_theme(index, settings),
            None => None,
        };
        let mut index = match followed { Some(index) => index, None => self.index_theme(settings)? };
        if !self.theme_linked(&index, settings, key) { index = self.index_theme(settings)?; }
        let found = index.cells.get(&key).map_or((Value::NIL, Value::NIL), |&cell| (cell, index.previous[&cell.0]));
        self.list_indexes.themes.indexes.insert(theme.0, index);
        Some(found)
    }
    /// Whether the cell INDEX holds for KEY, if any, is still where INDEX
    /// says, after its previous cell or at SETTINGS' head: another theme
    /// sharing the list may have spliced it out.
    fn theme_linked(&self, index: &Theme, settings: Value, key: (u64, u64)) -> bool {
        let Some(&cell) = index.cells.get(&key) else { return true };
        match index.previous[&cell.0] {
            Value::NIL => cell == settings,
            previous => self.cons_pair_if(previous).is_some_and(|(_, rest)| rest == cell),
        }
    }
    /// INDEX with the cells SETTINGS consed onto the list it is of; None
    /// when SETTINGS do not reach that list in a few cells.
    fn follow_theme(&mut self, mut index: Theme, settings: Value) -> Option<Theme> {
        let (mut tail, mut new) = (settings, Vec::new());
        while tail != index.head {
            let (entry, rest) = self.cons_pair_if(tail).filter(|_| new.len() < FOLLOWED)?;
            new.push((tail, entry));
            tail = rest;
        }
        let mut next = index.head;
        for &(cell, entry) in new.iter().rev() {
            self.add_setting(&mut index, cell, entry)?;
            if next != Value::NIL { index.previous.insert(next.0, cell); }
            next = cell;
        }
        index.previous.insert(settings.0, Value::NIL);
        index.head = settings;
        Some(index)
    }
    /// Index CELL, holding ENTRY, a setting no other cell has.
    fn add_setting(&mut self, index: &mut Theme, cell: Value, entry: Value) -> Option<()> {
        let (prop, symbol, _) = self.two(entry)?;
        if index.cells.insert((prop.0, symbol.0), cell).is_some() { return None; }
        self.watch_entry(Kind::Themes, cell, entry);
        Some(())
    }
    fn index_theme(&mut self, settings: Value) -> Option<Theme> {
        let mut index = Theme { head: settings, cells: HashMap::new(), previous: HashMap::new() };
        let (mut tail, mut previous) = (settings, Value::NIL);
        for _ in 0..=self.list_limit() {
            if tail == Value::NIL { return Some(index); }
            let (entry, rest) = self.cons_pair_if(tail)?;
            self.add_setting(&mut index, tail, entry)?;
            index.previous.insert(tail.0, previous);
            (previous, tail) = (tail, rest);
        }
        None
    }
    /// THEME's CELL, before NEXT, left its settings at `theme_entry`, its
    /// key KEY: HEAD is the list now.
    pub(crate) fn theme_removed(&mut self, theme: Value, key: (u64, u64), [cell, next, head]: [Value; 3]) {
        let stamp = self.list_stamp(Kind::Themes);
        let Some(index) = self.list_indexes.themes.indexes.get_mut(&theme.0) else { return };
        index.cells.remove(&key);
        let previous = index.previous.remove(&cell.0).unwrap_or(Value::NIL);
        if next != Value::NIL { index.previous.insert(next.0, previous); }
        index.head = head;
        self.list_indexes.themes.stamp = stamp;
    }
}

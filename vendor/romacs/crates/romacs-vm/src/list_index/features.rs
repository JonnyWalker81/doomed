//! `features`' index: the features of the list it was made from, and the
//! cells `provide` consed on since, so `featurep`, `provide` and `require`
//! ask a set instead of walking the list (fns.c Fmemq).
use super::{Kind, Stamp};
use crate::{Result, Value, Vm};
use std::collections::HashSet;

/// New cells past which a list is indexed again rather than followed.
const FOLLOWED: usize = 64;

pub(crate) struct FeatureIndex {
    /// The list the set is of.
    head: Value,
    stamp: Stamp,
    /// The bits of each member.
    members: HashSet<u64>,
    /// The cells watched.
    cells: Vec<Value>,
}

impl Vm {
    /// Fmemq of FEATURE in LIST, `features`: by the index when LIST is a
    /// true list, else by GNU's walk, with its refusals.
    pub(crate) fn features_member(&mut self, list: Value, feature: Value) -> Result<bool> {
        let index = match self.list_indexes.features.take() {
            Some(mut index) if index.stamp == self.list_stamp(Kind::Features) => {
                if self.follow_features(&mut index, list) { Some(index) } else { self.index_features(list, Some(index)) }
            }
            stale => self.index_features(list, stale),
        };
        let Some(index) = index else { return self.walk_features(list, feature) };
        let found = index.members.contains(&feature.0);
        self.list_indexes.features = Some(index);
        Ok(found)
    }
    /// Take into INDEX the cells LIST consed onto the list INDEX is of:
    /// false when LIST does not reach that list in a few cells.
    fn follow_features(&mut self, index: &mut FeatureIndex, list: Value) -> bool {
        let (mut tail, mut new) = (list, Vec::new());
        while tail != index.head {
            let Some((feature, rest)) = self.cons_pair_if(tail) else { return false };
            if new.len() == FOLLOWED { return false; }
            new.push((tail, feature));
            tail = rest;
        }
        for (cell, feature) in new {
            self.watch_value(cell, Kind::Features);
            index.cells.push(cell);
            index.members.insert(feature.0);
        }
        index.head = list;
        true
    }
    /// The index of LIST, STALE's cells unwatched; None unless LIST is a
    /// true list.
    fn index_features(&mut self, list: Value, stale: Option<FeatureIndex>) -> Option<FeatureIndex> {
        let mut cells = stale.map(|index| index.cells).unwrap_or_default();
        self.unwatch_values(&mut cells, Kind::Features);
        let (mut members, mut tail) = (HashSet::new(), list);
        for _ in 0..=self.list_limit() {
            if tail == Value::NIL {
                for &cell in &cells { self.watch_value(cell, Kind::Features); }
                return Some(FeatureIndex { head: list, stamp: self.list_stamp(Kind::Features), members, cells });
            }
            let (feature, rest) = self.cons_pair_if(tail)?;
            members.insert(feature.0);
            cells.push(tail);
            tail = rest;
        }
        None
    }
    /// GNU's Fmemq walk: the first match ends it, a dotted or circular list
    /// is refused.
    fn walk_features(&self, mut tail: Value, feature: Value) -> Result<bool> {
        for _ in 0..=self.list_limit() {
            if tail == Value::NIL {
                return Ok(false);
            }
            let (head, next) = self.cons_pair(tail)?;
            if head == feature {
                return Ok(true);
            }
            tail = next;
        }
        Err("circular list".into())
    }
}

#[cfg(test)]
mod tests {
    use crate::Vm;

    fn shown(vm: &mut Vm, source: &str) -> String {
        vm.eval_source(source).unwrap_or_else(|e| panic!("{source}: {e}")).display().unwrap()
    }

    /// The index answers as Fmemq of the list as it is now: after `provide`,
    /// a `let` of `features`, `delq` and `setcdr` into the list, and a
    /// collection.
    #[test]
    fn featurep_follows_every_change_of_features() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        shown(&mut vm, "(progn (provide 'fi-a) (provide 'fi-b) (provide 'fi-c))");
        assert_eq!(shown(&mut vm, "(list (featurep 'fi-a) (featurep 'fi-b) (featurep 'fi-none))"), "(t t nil)");
        assert_eq!(shown(&mut vm, "(list (let ((features (list 'fi-x))) (list (featurep 'fi-x) (featurep 'fi-a))) (featurep 'fi-x) (featurep 'fi-a))"), "((t nil) nil t)");
        assert_eq!(shown(&mut vm, "(progn (setq features (delq 'fi-b features)) (list (featurep 'fi-b) (featurep 'fi-a) (featurep 'fi-c)))"), "(nil t t)");
        assert_eq!(shown(&mut vm, "(progn (setcdr features (cons 'fi-d (cdr features))) (list (featurep 'fi-d) (featurep 'fi-c)))"), "(t t)");
        assert_eq!(shown(&mut vm, "(progn (setcar (cdr features) 'fi-e) (list (featurep 'fi-d) (featurep 'fi-e)))"), "(nil t)");
        assert_eq!(shown(&mut vm, "(progn (garbage-collect) (provide 'fi-f) (list (featurep 'fi-f) (featurep 'fi-e) (featurep 'fi-d)))"), "(t t nil)");
    }
}

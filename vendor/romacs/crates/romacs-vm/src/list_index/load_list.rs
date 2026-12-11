//! `current-load-list`'s cursor: whether the list ends in a file's name,
//! known below the head last asked about. The list grows only at its head,
//! so only the cells consed on since are walked, where GNU walks the whole
//! list each time; its cells are watched, so a `setcar` or `setcdr` into
//! one walks it whole again.
use super::{Kind, Stamp};
use crate::{Value, Vm};

pub(crate) struct LoadList {
    head: Value,
    ends_in_file: bool,
    stamp: Stamp,
    cells: Vec<Value>,
}

impl Vm {
    /// Whether LIST, `current-load-list`, ends in a file's name: outside a
    /// load, a `require` is a dependency only then.
    pub(crate) fn load_list_ends_in_file(&mut self, list: Value) -> bool {
        let stamp = self.list_stamp(Kind::LoadList);
        let (mut cursor, current) = match self.list_indexes.load_list.take() {
            Some(cursor) if cursor.stamp == stamp => (cursor, true),
            stale => {
                let mut cells = stale.map(|cursor| cursor.cells).unwrap_or_default();
                self.unwatch_values(&mut cells, Kind::LoadList);
                (LoadList { head: Value::NIL, ends_in_file: false, stamp, cells }, false)
            }
        };
        let (mut tail, mut ends_in_file, mut reached, mut walked) = (list, false, false, Vec::new());
        for _ in 0..self.list_limit() {
            if current && tail == cursor.head && tail != Value::NIL {
                (ends_in_file, reached) = (cursor.ends_in_file, true);
                break;
            }
            let Some((entry, rest)) = self.cons_pair_if(tail) else { break };
            walked.push(tail);
            ends_in_file = rest == Value::NIL && self.source_string(entry).is_ok();
            tail = rest;
        }
        // A list that does not reach the cursor's, another binding say,
        // replaces the cells watched rather than adding to them.
        if !reached { self.unwatch_values(&mut cursor.cells, Kind::LoadList); }
        for &cell in &walked { self.watch_value(cell, Kind::LoadList); }
        cursor.cells.extend(walked);
        (cursor.head, cursor.ends_in_file, cursor.stamp) = (list, ends_in_file, self.list_stamp(Kind::LoadList));
        self.list_indexes.load_list = Some(cursor);
        ends_in_file
    }
}

#[cfg(test)]
mod tests {
    use crate::Vm;

    /// Alternating between two bindings of `current-load-list`, as an
    /// inner and an outer load do, keeps only the cells of the list last
    /// asked about watched.
    #[test]
    fn the_cursor_watches_only_the_list_last_asked_about() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source("(provide 'll-a)").unwrap();
        for _ in 0..20 {
            vm.eval_source("(let ((current-load-list (list 'a 'b 'c))) (require 'll-a))").unwrap();
            vm.eval_source("(let ((current-load-list (list 'x 'y))) (require 'll-a))").unwrap();
        }
        assert_eq!(vm.list_indexes.load_list.as_ref().map(|cursor| cursor.cells.len()), Some(2));
    }
}

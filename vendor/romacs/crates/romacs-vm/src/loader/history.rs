//! `current-load-list`, the definitions of the file being read: what a
//! definition, `provide` and `require` attach to it (lisp.h `LOADHIST_ATTACH`).
use crate::{Result, Value, Vm};

impl Vm {
    /// `LOADHIST_ATTACH` (lisp.h): cons ENTRY onto `current-load-list`, a C
    /// write that tells no watcher, so it runs no Lisp.
    pub(crate) fn attach_load_history(&mut self, entry: Value) -> Result<()> {
        let slot = self.slot("current-load-list");
        let old = self.variable_value(slot)?;
        let history = self.alloc_cons(entry, old);
        self.assign_variable(slot, history)
    }
    /// fns.c Frequire: the file's dependency is recorded even when FEATURE
    /// is present, once per file, and only while a file loads or reads.  A
    /// `require` run by a macro's expansion, as `eval-when-compile` runs it,
    /// is no dependency of the file: GNU's `.elc` does not make that call.
    pub(super) fn attach_require(&mut self, feature: Value) -> Result<()> {
        if !self.mutator.expanding.is_empty() { return Ok(()); }
        let (progress, history) = (self.slot("load-in-progress"), self.slot("current-load-list"));
        let list = self.variable_value(history)?;
        if self.variable_value(progress)? == Value::NIL && !self.load_list_ends_in_file(list) { return Ok(()); }
        let require = self.intern("require");
        let mut tail = list;
        for _ in 0..self.list_limit() {
            let Ok((entry, rest)) = self.cons_pair(tail) else { break };
            if matches!(self.cons_pair(entry), Ok(pair) if pair == (require, feature)) { return Ok(()); }
            tail = rest;
        }
        let entry = self.alloc_cons(require, feature);
        self.attach_load_history(entry)
    }
}

#[cfg(test)]
mod tests {
    use crate::Vm;

    fn shown(vm: &mut Vm, source: &str) -> String {
        vm.eval_source(source).unwrap_or_else(|e| panic!("{source}: {e}")).display().unwrap()
    }

    /// Outside a load, `require` records its feature only in a list that
    /// ends in a file's name, as it is consed onto, rebound and replaced.
    #[test]
    fn require_outside_a_load_records_only_under_a_file() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        shown(&mut vm, "(progn (provide 'hl-a) (setq current-load-list (list 'hl-start)))");
        assert_eq!(shown(&mut vm, "(progn (require 'hl-a) (assq 'require current-load-list))"), "nil");
        assert_eq!(shown(&mut vm, "(let ((current-load-list (list \"/tmp/hl.el\"))) (require 'hl-a) (push 'x current-load-list) (require 'hl-a) current-load-list)"),
            "(x (require . hl-a) \"/tmp/hl.el\")");
        assert_eq!(shown(&mut vm, "(progn (push 'hl-y current-load-list) (require 'hl-a) (assq 'require current-load-list))"), "nil");
        assert_eq!(shown(&mut vm, "(progn (setq current-load-list (list 'hl-z \"/tmp/hl.el\")) (require 'hl-a) current-load-list)"),
            "((require . hl-a) hl-z \"/tmp/hl.el\")");
    }

    /// A `setcar` or `setcdr` into a list already asked about is seen: the
    /// list is walked again, not answered from what its end was.
    #[test]
    fn require_sees_a_load_list_changed_in_place() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        shown(&mut vm, "(provide 'hl-a)");
        assert_eq!(shown(&mut vm, "(progn (setq current-load-list (list 'hl-q)) (require 'hl-a) (setcar current-load-list \"/tmp/hl.el\") (require 'hl-a) current-load-list)"),
            "((require . hl-a) \"/tmp/hl.el\")");
        assert_eq!(shown(&mut vm, "(progn (setq current-load-list (list 'hl-r)) (require 'hl-a) (setcdr current-load-list (list \"/tmp/hl.el\")) (require 'hl-a) current-load-list)"),
            "((require . hl-a) hl-r \"/tmp/hl.el\")");
    }
}

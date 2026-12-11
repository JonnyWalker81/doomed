//! `romacs--map-list`, the loop of the prelude's mapping functions over a
//! list (`lisp/vm/prelude.el`): a `MapCall` a turn, which tests the cursor
//! and makes the call, and a `MapNext` on the back edge, which steps it.
//! The cursor is three adjacent registers of the mapping function's own
//! frame (the argument, the tail and the count), so a collection inside the
//! callee forwards them and its backtrace entry is an ordinary call's.
use crate::node::Node;
use crate::{Builder, Op, Result, Value, Vm};

impl Vm {
    /// `(romacs--map-list FUNCTION LIST COUNT RESULT BODY...)`: FUNCTION,
    /// LIST and COUNT evaluated once, then FUNCTION called on each of at
    /// most COUNT elements of LIST in order, stopping at the first tail that
    /// is not a cons, as GNU's `mapcar1`; each value set to the variable
    /// RESULT (dropped when RESULT is nil), then BODY run. The form's value
    /// is nil.
    pub(super) fn map_list(&mut self, b: &mut Builder, rest: &[Node<'_>]) -> Result<usize> {
        let given = self.expr_node(b, rest[0])?;
        let list = self.expr_node(b, rest[1])?;
        let count = self.expr_node(b, rest[2])?;
        let result = self.node_name(rest[3])?;
        if matches!(result.source(), Some("t")) || result.source().is_some_and(|name| name.starts_with(':')) {
            return Err("cannot set a constant".into());
        }
        // FUNCTION's value, kept from BODY: a `setq' of its variable there
        // does not change which function later turns call.
        let function = b.reg();
        b.emit(Op::Move(function, given));
        let start = b.reg();
        let (tail, left) = (b.reg(), b.reg());
        b.emit(Op::Move(tail, list));
        b.emit(Op::Move(left, count));
        let value = b.reg();
        let turn = b.emit(Op::MapCall(value, function, start, 0));
        if result.source() != Some("nil") {
            self.set_variable(b, &result, value)?;
        }
        self.progn_nodes(b, &rest[4..])?;
        b.emit(Op::MapNext(start, turn));
        b.code[turn] = Op::MapCall(value, function, start, b.code.len());
        let r = b.reg();
        b.emit(Op::Const(r, Value::NIL));
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use crate::Vm;

    fn text(vm: &mut Vm, source: &str) -> String {
        let value = vm.eval_source_raw(source).unwrap();
        vm.display(value).unwrap()
    }

    /// Collect each turn's value into ACC, as the prelude's `mapcar` does.
    fn mapped(vm: &mut Vm, function: &str, list: &str, count: &str) -> String {
        text(vm, &format!(
            "(let ((acc nil) (v nil)) (romacs--map-list {function} {list} {count} v (setq acc (cons v acc))) (nreverse acc))"
        ))
    }

    #[test]
    fn a_turn_calls_the_function_on_each_element_up_to_the_count() {
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun ml-1+ (x) (1+ x))").unwrap();
        assert_eq!(mapped(&mut vm, "#'ml-1+", "(list 1 2 3)", "3"), "(2 3 4)");
        assert_eq!(mapped(&mut vm, "(lambda (x) (* x x))", "(list 1 2 3)", "2"), "(1 4)");
        assert_eq!(mapped(&mut vm, "#'car", "(list '(1) '(2))", "2"), "(1 2)");
        assert_eq!(mapped(&mut vm, "#'ml-1+", "nil", "0"), "nil");
        assert_eq!(mapped(&mut vm, "#'ml-1+", "(list 1 2)", "0"), "nil");
        assert_eq!(text(&mut vm, "(romacs--map-list #'identity (list 1) 1 nil)"), "nil");
    }

    #[test]
    fn the_tail_moves_on_after_the_call_and_stops_at_a_non_cons() {
        let mut vm = Vm::new();
        // Cutting the cell the callee was given ends the walk after it.
        assert_eq!(
            mapped(&mut vm, "(lambda (x) (when (= x 2) (setcdr (memq 2 l) nil)) x)", "(setq l (list 1 2 3 4))", "4"),
            "(1 2)"
        );
        // Extending it is walked up to the count taken first.
        assert_eq!(
            mapped(&mut vm, "(lambda (x) (when (= x 1) (setcdr (cdr l) (list 9))) x)", "(setq l (list 1 2))", "2"),
            "(1 2)"
        );
        // A dotted tail ends the walk; the count is a bound, not a promise.
        assert_eq!(mapped(&mut vm, "#'identity", "'(1 2 . 3)", "5"), "(1 2)");
    }

    #[test]
    fn a_non_local_exit_leaves_the_loop_and_the_function_stays_callable() {
        let mut vm = Vm::new();
        assert_eq!(
            text(&mut vm, "(catch 'out (romacs--map-list (lambda (x) (when (= x 2) (throw 'out x))) (list 1 2 3) 3 nil))"),
            "2"
        );
        assert_eq!(mapped(&mut vm, "#'identity", "(list 7 8)", "2"), "(7 8)");
    }

    #[test]
    fn function_is_read_once_and_result_must_be_settable() {
        let mut vm = Vm::new();
        assert_eq!(
            text(&mut vm, "(let ((f #'identity) (acc nil) (v nil)) (romacs--map-list f (list 1 2) 2 v (setq f #'car) (setq acc (cons v acc))) acc)"),
            "(2 1)"
        );
        assert!(vm.eval_source_raw("(romacs--map-list #'identity (list 1) 1 t)").is_err());
    }
}

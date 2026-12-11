//! `apply` at a direct site: while the symbol's cell holds the primitive, the
//! call goes straight to the spread (`direct`), and the spread is written
//! into the register file (`Vm::prepare_apply`).
use super::*;

fn text(vm: &mut Vm, source: &str) -> String {
    let value = vm.eval_source_raw(source).unwrap();
    vm.display(value).unwrap()
}

const RUN: &str = "(defun apply-run (f l) (apply f 1 2 l))";

#[test]
fn a_direct_apply_spreads_its_arguments_and_its_list() {
    let mut vm = Vm::new();
    text(&mut vm, RUN);
    let result = text(
        &mut vm,
        "(let ((f (lambda (&rest xs) xs)) (n 7))
           (list (apply-run f '(3 4 5)) (apply-run f nil)
                 (apply-run (lambda (a b c) (list n a b c)) '(3))))",
    );
    assert_eq!(result, "((1 2 3 4 5) (1 2) (7 1 2 3))");
}

#[test]
fn a_direct_apply_skips_the_generic_path() {
    let mut vm = Vm::new();
    text(&mut vm, RUN);
    let result = text(
        &mut vm,
        "(let ((i 0) (v nil) (f (lambda (a b c d e) (+ a b c d e))))
           (while (< i 1000) (setq v (apply-run f (list i 0 0))) (setq i (1+ i))) v)",
    );
    assert_eq!(result, "1002");
    assert!(vm.test_stats.apply_hits >= 1000, "only {} applies skipped the generic path", vm.test_stats.apply_hits);
}

#[test]
fn a_single_argument_apply_calls_the_lists_head() {
    let mut vm = Vm::new();
    let result = text(&mut vm, "(defun apply-one (x) (apply x)) (list (apply-one '(+ 1 2)) (apply-one '(list)))");
    assert_eq!(result, "(3 nil)");
}

#[test]
fn a_spread_that_is_no_list_signals() {
    let mut vm = Vm::new();
    text(&mut vm, RUN);
    let result = text(&mut vm, "(condition-case nil (apply-run (lambda (&rest xs) xs) 5) (error 'signalled))");
    assert_eq!(result, "signalled");
}

/// A spread that fails part way (a quit in its poll, or a list that ends
/// in a non-list) has written above its run's extent: it leaves those slots
/// NIL, as every register above a run is, so the next collection finds none
/// (`Program::clear_registers`).
#[test]
fn a_spread_that_fails_leaves_no_register_above_its_run() {
    let mut vm = Vm::new();
    text(&mut vm, RUN);
    for spread in ["5", "'(3 4 . 5)", "'(3 4 5 6 7 8 . 9)"] {
        let result = text(&mut vm, &format!("(condition-case nil (apply-run (lambda (&rest xs) xs) {spread}) (error 'signalled))"));
        assert_eq!(result, "signalled", "{spread}");
        vm.collect(&mut []);
    }
}

#[test]
fn a_spread_longer_than_the_register_file_grows_it() {
    let mut vm = Vm::new();
    text(&mut vm, RUN);
    let result = text(
        &mut vm,
        "(let ((l nil) (i 0)) (while (< i 5000) (setq l (cons i l)) (setq i (1+ i)))
           (let ((all (apply-run (lambda (&rest xs) xs) l)))
             (list (length all) (car all) (nth 2 all) (nth 5001 all))))",
    );
    assert_eq!(result, "(5002 1 4999 0)");
}

#[test]
fn a_redefined_apply_is_called_on_the_next_call() {
    let mut vm = Vm::new();
    text(&mut vm, RUN);
    let result = text(
        &mut vm,
        "(let ((f (lambda (&rest xs) xs)) (original (symbol-function 'apply)))
           (list (apply-run f '(3))
                 (progn (fset 'apply (lambda (&rest _) 'redefined))
                        (prog1 (apply-run f '(3)) (fset 'apply original)))
                 (apply-run f '(3))))",
    );
    assert_eq!(result, "((1 2 3) redefined (1 2 3))");
}

#[test]
fn a_direct_apply_survives_moving_collections() {
    let mut vm = Vm::new();
    vm.set_collection_floor(1);
    text(&mut vm, RUN);
    let before = vm.heap_stats().collections;
    let result = text(
        &mut vm,
        "(let ((i 0) (v nil) (f (lambda (&rest xs) xs)))
           (while (< i 20050) (setq v (apply-run f (list (list i) \"s\"))) (setq i (1+ i))) v)",
    );
    assert_eq!(result, "(1 2 (20049) \"s\")");
    assert!(vm.heap_stats().collections > before, "moving collector was not exercised");
}

// The spread's callee named by a symbol is resolved once and remembered
// (`SymbolEntry`) for as long as no function cell is written: a closure, a
// site leaf and a legacy primitive alike.

fn text_or_error(vm: &mut Vm, source: &str) -> String {
    match vm.eval_source_raw(source) {
        Ok(value) => vm.display(value).unwrap(),
        Err(error) => format!("error: {error}"),
    }
}

#[test]
fn an_apply_of_a_symbol_skips_resolving_it_again() {
    let mut vm = Vm::new();
    text(&mut vm, RUN);
    // A closure, a legacy primitive and a site leaf, each in a loop of its own.
    for (symbol, value) in [("apply-sum", "6"), ("+", "6"), ("cons", "(1 . 2)")] {
        let before = vm.test_stats.symbol_entry_hits;
        let result = text(
            &mut vm,
            &format!(
                "(defun apply-sum (&rest xs) (let ((n 0)) (while xs (setq n (+ n (car xs)) xs (cdr xs))) n))
                 (let ((i 0) (v nil)) (while (< i 1000) (setq v (apply-run '{symbol} (if (eq '{symbol} 'cons) nil '(3)))) (setq i (1+ i))) v)"
            ),
        );
        assert_eq!(result, value, "{symbol}");
        let hits = vm.test_stats.symbol_entry_hits - before;
        assert!(hits >= 999, "only {hits} spreads of {symbol} skipped resolving");
    }
}

#[test]
fn an_applied_symbol_redefined_between_calls_runs_its_new_definition() {
    let mut vm = Vm::new();
    text(&mut vm, RUN);
    let result = text(
        &mut vm,
        "(defun apply-f (&rest xs) (cons 'old xs))
         (let ((a (apply-run 'apply-f nil)) (b (apply-run 'apply-f nil)))
           (fset 'apply-f (lambda (&rest xs) (cons 'new xs)))
           (let ((c (apply-run 'apply-f nil)))
             (fset 'apply-f #'list)
             (list a b c (apply-run 'apply-f nil))))",
    );
    assert_eq!(result, "((old 1 2) (old 1 2) (new 1 2) (1 2))");
}

#[test]
fn an_applied_alias_follows_its_target() {
    let mut vm = Vm::new();
    text(&mut vm, RUN);
    let result = text(
        &mut vm,
        "(defun apply-t (&rest xs) (cons 'one xs))
         (defalias 'apply-al 'apply-t)
         (let ((a (apply-run 'apply-al nil)) (b (apply-run 'apply-al nil)))
           (defun apply-t (&rest xs) (cons 'two xs))
           (list a b (apply-run 'apply-al nil)))",
    );
    assert_eq!(result, "((one 1 2) (one 1 2) (two 1 2))");
}

#[test]
fn an_applied_macro_or_autoload_fails_as_before() {
    let mut vm = Vm::new();
    text(&mut vm, RUN);
    let macro_spread = text_or_error(&mut vm, "(defmacro apply-m (&rest _) nil) (apply-run 'apply-m nil)");
    assert!(macro_spread.contains("macro apply-m is not callable"), "{macro_spread}");
    let autoload_spread = text_or_error(
        &mut vm,
        "(fset 'apply-au '(autoload \"apply-no-such-file\" nil nil nil))
         (condition-case e (apply-run 'apply-au nil) (error (car e)))",
    );
    assert_eq!(autoload_spread, "file-missing");
}

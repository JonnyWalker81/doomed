//! Set A's variables as built-in input-stream cells (command-loop DESIGN
//! §2.1, slice C1b): none can be aliased, made void or buffer-local. GNU
//! refuses each for its `DEFVAR_KBOARD` five; for the five `DEFVAR_LISP` globals
//! it refuses aliasing and making void but allows buffer-local values
//! (divergence D007), and its Lisp `undo-auto--this-command-amalgamating`
//! allows all three (divergence D008).
use romacs_vm::Vm;
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;

const KBOARD: [&str; 5] = ["last-command", "real-last-command", "last-repeatable-command", "prefix-arg", "last-prefix-arg"];
const GLOBAL: [&str; 5] = ["this-command", "real-this-command", "this-original-command", "current-prefix-arg", "last-command-event"];
const AMALGAMATING: &str = "undo-auto--this-command-amalgamating";

fn eval(vm: &mut Vm, source: &str) -> String {
    vm.eval_source(source).and_then(romacs_vm::Local::display).unwrap_or_else(|e| format!("VM-ERROR {e}"))
}

/// The error SOURCE signals, as `(error MESSAGE)`, or `none`.
fn refusal(vm: &mut Vm, source: &str) -> String {
    eval(vm, &format!("(condition-case err (progn {source} 'none) (error err))"))
}

#[test]
fn set_a_refuses_aliasing() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    for name in KBOARD.iter().chain(&GLOBAL).chain(&[AMALGAMATING]) {
        assert_eq!(refusal(&mut vm, &format!("(defvaralias '{name} 'set-a-target)")),
                   format!("(error \"Cannot make a built-in variable an alias: {name}\")"));
    }
}

/// Every cell refuses, exactly, each operation that would make it void or
/// buffer-local, and keeps its value: `makunbound` as any built-in, and
/// `make-local-variable`, `make-variable-buffer-local` and `setq-local` as
/// GNU's KBOARD variables (`data.c:2222`, `:2287`). GNU allows the
/// buffer-local ones for the five globals (D007) and all three for its
/// Lisp `undo-auto--this-command-amalgamating` (D008).
#[test]
fn every_cell_refuses_void_and_buffer_local_values_exactly() {
    let mut vm = gnu_lisp::gnu_lisp(&[]);
    for name in KBOARD.iter().chain(&GLOBAL).chain(&[AMALGAMATING]) {
        eval(&mut vm, &format!("(setq {name} 'kept)"));
        let not_local = format!("(error \"Symbol {name} may not be buffer-local\")");
        let outcomes = [
            (format!("(makunbound '{name})"), format!("(error \"Built-in variable may not be unbound : {name}\")")),
            (format!("(with-temp-buffer (make-local-variable '{name}))"), not_local.clone()),
            (format!("(make-variable-buffer-local '{name})"), not_local.clone()),
            (format!("(with-temp-buffer (setq-local {name} 'local))"), not_local.clone()),
        ];
        for (operation, refused) in outcomes {
            assert_eq!(refusal(&mut vm, &operation), refused, "{operation}");
            assert_eq!(eval(&mut vm, &format!("(list {name} (boundp '{name}) (local-variable-if-set-p '{name}))")), "(kept t nil)", "{operation}");
        }
    }
}

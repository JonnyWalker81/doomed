//! A parked turn's bindings: each kind is set aside and comes back, a
//! foreign write becomes the saved value, nothing tells a watcher.
use super::*;

fn show(vm: &mut Vm, source: &str) -> String {
    let value = vm.eval_source_raw(source).unwrap();
    vm.display(value).unwrap()
}

/// Bind NAME to the value of SOURCE, as `let` does in the current buffer.
fn bind(vm: &mut Vm, name: &str, source: &str) {
    let value = vm.eval_source_raw(source).unwrap();
    let slot = vm.slot(name);
    vm.bind_variable(slot, value).unwrap();
}

/// Each binding kind: parked, the variable shows its outer value; another
/// turn's write meanwhile becomes the saved value; restored, the turn's
/// value is back; unbound, the foreign write is left.
#[test]
fn every_kind_parks_restores_and_keeps_a_foreign_write() {
    let mut vm = Vm::new();
    show(&mut vm, "(progn (defvar ex-plain 'outer) (defvar ex-default 'outer) (make-variable-buffer-local 'ex-default)
                   (defvar ex-local 'outer) (make-local-variable 'ex-local) (setq ex-local 'local-outer)
                   (set (make-local-variable 'fill-column) 71) nil)");
    let cases = [
        ("ex-plain", "outer", "(setq ex-plain 'foreign)", Let::Plain),
        ("ex-default", "outer", "(set-default 'ex-default 'foreign)", Let::Default),
        ("ex-local", "local-outer", "(setq ex-local 'foreign)", Let::Local),
        ("fill-column", "71", "(setq fill-column 'foreign)", Let::Local),
        ("inhibit-modification-hooks", "nil", "(setq inhibit-modification-hooks 'foreign)", Let::Plain),
    ];
    for (name, outer, write, kind) in cases {
        let inner = if name == "fill-column" { "33" } else { "t" };
        let write = if name == "fill-column" { "(setq fill-column 50)" } else { write };
        let foreign = if name == "fill-column" { "50" } else if name == "inhibit-modification-hooks" { "t" } else { "foreign" };
        let from = vm.mutator.dynamic.len();
        bind(&mut vm, name, inner);
        assert_eq!(vm.mutator.dynamic[from].3, kind, "{name}'s binding kind");
        let parked = vm.park_bindings(from).unwrap();
        assert_eq!(show(&mut vm, name), outer, "{name} parked");
        show(&mut vm, write);
        vm.restore_bindings(parked).unwrap();
        assert_eq!(show(&mut vm, name), inner, "{name} restored");
        vm.unbind(1).unwrap();
        assert_eq!(show(&mut vm, name), foreign, "{name} unbound keeps the foreign write");
    }
}

#[test]
fn a_variable_bound_twice_comes_back_level_by_level() {
    let mut vm = Vm::new();
    show(&mut vm, "(defvar ex-twice 'global)");
    bind(&mut vm, "ex-twice", "'outer");
    bind(&mut vm, "ex-twice", "'inner");
    let parked = vm.park_bindings(0).unwrap();
    assert_eq!(show(&mut vm, "ex-twice"), "global");
    show(&mut vm, "(setq ex-twice 'foreign)");
    vm.restore_bindings(parked).unwrap();
    assert_eq!(show(&mut vm, "ex-twice"), "inner");
    vm.unbind(1).unwrap();
    assert_eq!(show(&mut vm, "ex-twice"), "outer");
    vm.unbind(1).unwrap();
    assert_eq!(show(&mut vm, "ex-twice"), "foreign");
}

#[test]
fn a_parked_edit_hold_keeps_its_payload_in_the_mutator() {
    let mut vm = Vm::new();
    let hook = vm.intern("turn-test-edit-hook");
    let hold = vm.hold_reset(hook);
    let parked = vm.park_bindings(0).unwrap();
    assert_eq!(vm.var(vm.known_captured(crate::known::Known::ChangeHold)), Value::NIL);
    assert_eq!(vm.mutator.dynamic[hold].1, hook);
    vm.restore_bindings(parked).unwrap();
    vm.unbind_unused().unwrap();
    assert!(vm.mutator.dynamic.is_empty());
}

/// A buffer's local binding whose buffer is killed while parked binds
/// nothing once restored, and its unbinding changes nothing.
#[test]
fn a_buffer_killed_while_parked_leaves_an_inert_binding() {
    let mut vm = Vm::new();
    show(&mut vm, "(progn (defvar ex-killed 'global) (setq ex-home (current-buffer))
                   (set-buffer (get-buffer-create \"ex-doomed\")) (set (make-local-variable 'ex-killed) 'local) nil)");
    bind(&mut vm, "ex-killed", "'turn");
    show(&mut vm, "(set-buffer ex-home)");
    let parked = vm.park_bindings(0).unwrap();
    assert_eq!(show(&mut vm, "(buffer-local-value 'ex-killed (get-buffer \"ex-doomed\"))"), "local");
    show(&mut vm, "(kill-buffer \"ex-doomed\")");
    vm.restore_bindings(parked).unwrap();
    assert_eq!(show(&mut vm, "(eq (current-buffer) ex-home)"), "t");
    vm.unbind(1).unwrap();
    assert_eq!(show(&mut vm, "ex-killed"), "global");
}

/// The current buffer and match buffer come back as the turn left them,
/// whatever the other turn made current.
#[test]
fn the_current_buffer_comes_back() {
    let mut vm = Vm::new();
    show(&mut vm, "(progn (setq ex-a (get-buffer-create \"ex-a\") ex-b (get-buffer-create \"ex-b\")) (set-buffer ex-a) nil)");
    let parked = vm.park_bindings(0).unwrap();
    show(&mut vm, "(set-buffer ex-b)");
    vm.restore_bindings(parked).unwrap();
    assert_eq!(show(&mut vm, "(buffer-name)"), "\"ex-a\"");
}

#[test]
fn a_watched_variable_hears_only_the_real_let_and_unlet() {
    let mut vm = Vm::new();
    show(&mut vm, "(progn (defvar ex-watched 'global) (defvar ex-heard nil)
                   (add-variable-watcher 'ex-watched (lambda (_ _ op _) (push op ex-heard))) nil)");
    bind(&mut vm, "ex-watched", "'turn");
    let parked = vm.park_bindings(0).unwrap();
    vm.restore_bindings(parked).unwrap();
    let parked = vm.park_bindings(0).unwrap();
    vm.restore_bindings(parked).unwrap();
    vm.unbind(1).unwrap();
    assert_eq!(show(&mut vm, "ex-heard"), "(unlet let)");
}

/// A moving collection while parked keeps both the saved turn values and
/// the parked buffer bases.
#[test]
fn a_moving_collection_while_parked_keeps_the_turn() {
    let mut vm = Vm::new();
    vm.set_gc_moving(true);
    show(&mut vm, "(progn (defvar ex-moved nil) (let ((i 0) (g nil)) (while (< i 2000) (setq g (cons i g) i (1+ i)))) (set-buffer (get-buffer-create \"ex-moved\")) nil)");
    bind(&mut vm, "ex-moved", "(list (copy-sequence \"kept\") 42)");
    let parked = vm.park_bindings(0).unwrap();
    show(&mut vm, "(progn (set-buffer (get-buffer-create \"ex-other\")) (let ((i 0) (g nil)) (while (< i 2000) (setq g (cons i g) i (1+ i)))) nil)");
    vm.collect(&mut []);
    vm.restore_bindings(parked).unwrap();
    assert_eq!(show(&mut vm, "ex-moved"), "(\"kept\" 42)");
    assert_eq!(show(&mut vm, "(buffer-name)"), "\"ex-moved\"");
}

#[test]
fn restore_on_another_stack_is_refused_and_hands_the_handle_back() {
    let mut vm = Vm::new();
    show(&mut vm, "(defvar ex-depth 'global)");
    bind(&mut vm, "ex-depth", "'turn");
    let parked = vm.park_bindings(0).unwrap();
    assert!(vm.park_bindings(0).is_err(), "parked twice");
    bind(&mut vm, "ex-depth", "'stray");
    let (parked, _) = vm.restore_bindings(parked).unwrap_err();
    vm.unbind(1).unwrap();
    vm.restore_bindings(parked).unwrap();
    assert_eq!(show(&mut vm, "ex-depth"), "turn");
}

/// Instructions per park and restore at 2, 10 and 50 plain bindings.
#[test]
fn park_and_restore_cost() {
    let Some(_) = crate::host::instruction_count() else { return eprintln!("no instruction counter: skipped") };
    let mut vm = Vm::new();
    for n in [2usize, 10, 50] {
        for i in 0..n {
            show(&mut vm, &format!("(defvar ex-cost-{i} 'global)"));
            bind(&mut vm, &format!("ex-cost-{i}"), "'turn");
        }
        let mut best = u64::MAX;
        for _ in 0..20 {
            let before = crate::host::instruction_count().unwrap();
            let parked = vm.park_bindings(0).unwrap();
            vm.restore_bindings(parked).unwrap();
            best = best.min(crate::host::instruction_count().unwrap() - before);
        }
        eprintln!("binding-exchange bindings={n} instructions={best}");
        vm.unbind(n).unwrap();
    }
}

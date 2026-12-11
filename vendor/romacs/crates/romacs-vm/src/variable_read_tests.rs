//! What a native read of a variable costs: GNU reads a plain global through
//! its symbol's value cell, a load or two. The counts hold for an optimized
//! build: the dev and test profiles leave this crate at opt-level 0, where a
//! plain read takes about 170.
use crate::*;

const N: u32 = 100_000;

/// Instructions per run of READ, warmed.
fn per_call(vm: &mut Vm, mut read: impl FnMut(&mut Vm)) -> f64 {
    for _ in 0..10 {
        read(vm);
    }
    let before = crate::host::thread_instructions().expect("an instruction counter");
    for _ in 0..N {
        read(vm);
    }
    let total = crate::host::thread_instructions().expect("an instruction counter") - before;
    total as f64 / f64::from(N)
}

/// Over the loop's own cost, a bare slot load's. A test build counts each
/// read (`variable_reads`), about 20 of it; the general way took 200.
#[test]
#[cfg_attr(debug_assertions, ignore = "counts instructions of an optimized build")]
fn a_plain_global_reads_in_a_few_dozen_instructions() {
    let mut vm = Vm::new();
    vm.eval_source_raw("(defvar rd-plain 7)").unwrap();
    let slot = vm.slot("rd-plain");
    assert_eq!(vm.variable_value(slot).unwrap(), Value::integer(7).unwrap());
    let read = per_call(&mut vm, |vm| { std::hint::black_box(vm.variable_value(std::hint::black_box(slot)).unwrap()); });
    let load = per_call(&mut vm, |vm| { std::hint::black_box(vm.var(std::hint::black_box(slot))); });
    let cost = read - load;
    eprintln!("a plain global read: {cost:.0} instructions over a slot load");
    assert!(cost <= 60.0, "a plain global read costs {cost:.0} instructions over a slot load");
}

/// Each kind a buffer's read finds by its redirect alone, its value as
/// `symbol-value` gives it: a Lisp variable local here, a per-buffer
/// built-in, a global built-in, and one local but void. A test build counts
/// each read and checks the current buffer at each lookup, about 70 of the
/// bound; the general way took 260 to 360.
#[test]
#[cfg_attr(debug_assertions, ignore = "counts instructions of an optimized build")]
fn buffer_reads_find_their_place_by_redirect() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source_raw("(progn (defvar rd-local 1) (set-buffer (get-buffer-create \"rd\")) (set (make-local-variable (quote rd-local)) 2) (setq tab-width 5) (make-local-variable 'rd-void))").unwrap();
    for (name, expected) in [("rd-local", Some(2)), ("tab-width", Some(5)), ("inhibit-read-only", None), ("rd-void", None)] {
        let slot = vm.slot(name);
        let value = vm.variable_value(slot).unwrap();
        let wanted = match expected {
            Some(n) => Value::integer(n).unwrap(),
            None if name == "rd-void" => Value::UNBOUND,
            None => Value::NIL,
        };
        assert_eq!(value, wanted, "{name}");
        let read = per_call(&mut vm, |vm| { std::hint::black_box(vm.variable_value(std::hint::black_box(slot)).unwrap()); });
        let load = per_call(&mut vm, |vm| { std::hint::black_box(vm.var(std::hint::black_box(slot))); });
        let cost = read - load;
        eprintln!("{name}: {cost:.0} instructions over a slot load");
        assert!(cost <= 250.0, "{name} costs {cost:.0} instructions over a slot load");
    }
}

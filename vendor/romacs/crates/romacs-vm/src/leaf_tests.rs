use super::*;
use super::leaf::Kind;

fn ok<T>(result: std::result::Result<T, Fault>) -> T {
    result.unwrap_or_else(|_| panic!("unexpected Leaf fault"))
}
fn int(n: i64) -> Value { Value::integer(n).unwrap() }

#[test]
fn entry_barrier_initialized_case_mapping_stays_clean() {
    let mut vm = Vm::new();
    vm.eval_source_raw(
        "(setq entry-case (make-char-table 'case-table)) (set-case-table entry-case)",
    )
    .unwrap();
    vm.check_buffer_entry_store(false, |vm, _| {
        let expected = vm.var(vm.names["entry-case"]);
        assert_eq!(ok(Leaf::new(vm).current_case_mapping(true)), expected);
    });
}

#[test]
fn entry_barrier_initializing_case_mapping_dirties_the_buffer() {
    let mut vm = Vm::new();
    vm.eval_source_raw("(current-buffer)").unwrap();
    let index = vm.buffer_index().unwrap();
    let data::Object::Buffer(text) = vm.objects.entry_mut(index) else {
        panic!("expected a multibyte buffer")
    };
    text.case_tables = [Value::NIL; 4];

    vm.check_buffer_entry_store(true, |vm, index| {
        let expected = vm.standard_case_tables;
        assert_ne!(expected[0], Value::NIL);
        assert_eq!(ok(Leaf::new(vm).current_case_mapping(true)), expected[0]);
        let data::Object::Buffer(text) = &vm.objects[index] else {
            panic!("expected a multibyte buffer")
        };
        assert_eq!(text.case_tables, expected);
    });
}

#[test]
fn leaf_capability_surface_is_present() {
    let source = include_str!("prim.rs");
    let leaf = source.split("mod leaf {").nth(1).unwrap().split("pub(crate) use leaf::Leaf;").next().unwrap();
    for method in ["string", "byte_string", "string_text", "string_bytes", "vector", "vector_values", "vector_len", "vector_get", "vector_set", "setcar", "setcdr", "float", "float_value", "eq", "eql", "equal", "symbol_name", "default_cell", "default_cell_set", "symbol_function", "set_symbol_function", "intern", "obarray_lookup", "obarray_symbols", "kind"] {
        assert!(leaf.contains(&format!("pub fn {method}(")), "missing Leaf::{method}");
    }
}

#[test]
fn leaf_owned_readers_allow_allocation_and_mutation_after_read() {
    let mut vm = Vm::new();
    let before = vm.heap_stats().collections;
    let mut cx = Leaf::new(&mut vm);
    let text = cx.string("héλ🙂");
    let text_copy: String = ok(cx.string_text(text));
    let bytes_copy: Vec<u8> = ok(cx.string_bytes(text));
    let raw = cx.byte_string(&[0, 0x80, 0xff]);
    assert_eq!(ok(cx.string_bytes(raw)), [0, 0x80, 0xff]);
    // P1a: Unicode-only readers keep rejecting raw bytes, now with the
    // named NotUnicode boundary fault required by the string substrate contract.
    assert!(matches!(cx.string_text(raw), Err(Fault::NotUnicode(v)) if v == raw));
    let vector = cx.vector(&[text, raw]);
    let values: Vec<Value> = ok(cx.vector_values(vector));
    let item: Value = ok(cx.vector_get(vector, int(0)));
    let replacement = cx.string("replacement");
    assert_eq!(ok(cx.vector_set(vector, int(0), replacement)), replacement);
    assert_eq!(ok(cx.vector_get(vector, int(0))), replacement);
    assert_eq!(ok(cx.vector_len(vector)), 2);
    assert_eq!(values, [text, raw]);
    assert_eq!(item, text);
    assert_eq!(text_copy, "héλ🙂");
    assert_eq!(bytes_copy, "héλ🙂".as_bytes());
    for index in [-1, 2, Value::MAX_FIXNUM] {
        assert!(matches!(cx.vector_get(vector, int(index)), Err(Fault::Range(v, i)) if v == vector && i == int(index)));
        assert!(matches!(cx.vector_set(vector, int(index), replacement), Err(Fault::Range(v, i)) if v == vector && i == int(index)));
    }
    assert!(matches!(cx.vector_get(vector, raw), Err(Fault::Wrong("integerp", v)) if v == raw));
    for _ in 0..100 { cx.string("allocation without collection"); }
    assert_eq!(vm.heap_stats().collections, before);
}

#[test]
fn leaf_cons_mutation_and_typed_reader_errors() {
    let mut vm = Vm::new();
    let mut cx = Leaf::new(&mut vm);
    let pair = cx.cons(int(1), int(2));
    assert_eq!(ok(cx.setcar(pair, int(3))), int(3));
    assert_eq!(cx.pair(pair), Some((int(3), int(2))));
    assert_eq!(ok(cx.setcdr(pair, pair)), pair);
    assert_eq!(cx.pair(pair), Some((int(3), pair)));
    assert!(matches!(cx.setcar(Value::NIL, pair), Err(Fault::Wrong("consp", Value::NIL))));
    assert!(matches!(cx.setcdr(int(1), pair), Err(Fault::Wrong("consp", _))));
    assert!(matches!(cx.string_text(pair), Err(Fault::Wrong("stringp", v)) if v == pair));
    assert!(matches!(cx.string_bytes(pair), Err(Fault::Wrong("stringp", v)) if v == pair));
    assert!(matches!(cx.vector_values(pair), Err(Fault::Wrong("vectorp", v)) if v == pair));
    assert!(matches!(cx.float_value(pair), Err(Fault::Wrong("floatp", v)) if v == pair));
}

#[test]
fn leaf_gnu_float_bits_identity_and_structural_equality() {
    let mut vm = Vm::new();
    let mut cx = Leaf::new(&mut vm);
    for bits in [0u64, 0x8000_0000_0000_0000, 0x7ff8_0000_0000_0042, 0xfff8_0000_0000_0042] {
        let a = cx.float(f64::from_bits(bits));
        let b = cx.float(f64::from_bits(bits));
        assert_eq!(ok(cx.float_value(a)).to_bits(), bits);
        assert!(cx.eq(a, a));
        assert!(!cx.eq(a, b));
        assert!(cx.eql(a, b));
        assert!(matches!(cx.equal(a, b), Ok(true)));
    }
    let zero = cx.float(0.0);
    let negative = cx.float(-0.0);
    assert!(!cx.eql(zero, negative));
    assert!(matches!(cx.equal(zero, negative), Ok(false)));
    assert!(!cx.eql(zero, int(0)));
    let nan1 = cx.float(f64::from_bits(0x7ff8_0000_0000_0042));
    let nan2 = cx.float(f64::from_bits(0x7ff8_0000_0000_0043));
    assert!(!cx.eql(nan1, nan2));
    assert!(matches!(cx.equal(nan1, nan2), Ok(false)));
    let a = cx.string("same");
    let b = cx.byte_string(b"same");
    assert!(!cx.eq(a, b));
    assert!(matches!(cx.equal(a, b), Ok(true)));
    let va = cx.vector(&[a, int(1)]);
    let vb = cx.vector(&[b, int(1)]);
    assert!(matches!(cx.equal(va, vb), Ok(true)));
    ok(cx.vector_set(vb, int(1), int(2)));
    assert!(matches!(cx.equal(va, vb), Ok(false)));
    let ca = cx.cons(a, Value::NIL);
    let cb = cx.cons(b, Value::NIL);
    ok(cx.setcdr(ca, ca));
    ok(cx.setcdr(cb, cb));
    assert!(matches!(cx.equal(ca, cb), Ok(true)));
    ok(cx.setcar(cb, int(9)));
    assert!(matches!(cx.equal(ca, cb), Ok(false)));
}

#[test]
fn leaf_symbols_and_default_obarray_preserve_identity_and_cells() {
    let mut vm = Vm::new();
    let generated = vm.generated_symbol(GeneratedName(987654));
    let mut cx = Leaf::new(&mut vm);
    assert_eq!(cx.obarray_lookup("leaf-new-symbol"), None);
    let symbol = cx.intern("leaf-new-symbol");
    assert_eq!(cx.intern("leaf-new-symbol"), symbol);
    assert_eq!(cx.obarray_lookup("leaf-new-symbol"), Some(symbol));
    assert_eq!(cx.obarray_lookup("nil"), Some(Value::NIL));
    assert_eq!(cx.obarray_lookup("t"), Some(Value::TRUE));
    assert_eq!(ok(cx.symbol_name(Value::NIL)), "nil");
    assert_eq!(ok(cx.symbol_name(Value::TRUE)), "t");
    let name: String = ok(cx.symbol_name(symbol));
    assert_eq!(name, "leaf-new-symbol");
    assert!(matches!(cx.default_cell(symbol), Err(Fault::VoidVariable(v)) if v == symbol));
    assert_eq!(ok(cx.default_cell_set(symbol, int(11))), int(11));
    assert_eq!(ok(cx.default_cell(symbol)), int(11));
    assert_eq!(ok(cx.symbol_function(symbol)), Value::NIL);
    let alias = cx.intern("car");
    assert_eq!(ok(cx.set_symbol_function(symbol, alias)), alias);
    assert_eq!(ok(cx.symbol_function(symbol)), alias);
    assert!(matches!(cx.set_symbol_function(symbol, symbol), Err(Fault::CyclicFunctionIndirection(v)) if v == symbol));
    let other = cx.intern("leaf-cycle-other");
    ok(cx.set_symbol_function(other, symbol));
    assert!(matches!(cx.set_symbol_function(symbol, other), Err(Fault::CyclicFunctionIndirection(v)) if v == symbol));
    assert_eq!(ok(cx.symbol_function(symbol)), alias);
    assert_eq!(ok(cx.set_symbol_function(Value::NIL, Value::NIL)), Value::NIL);
    assert!(matches!(cx.set_symbol_function(Value::NIL, alias), Err(Fault::SettingConstant(Value::NIL))));
    assert_eq!(ok(cx.set_symbol_function(Value::TRUE, alias)), alias);
    assert_eq!(ok(cx.symbol_function(Value::TRUE)), alias);
    assert!(matches!(cx.symbol_name(int(1)), Err(Fault::Wrong("symbolp", _))));
    assert!(matches!(cx.symbol_function(Value::UNBOUND), Err(Fault::Wrong("symbolp", _))));
    assert!(matches!(cx.default_cell_set(Value::NIL, int(1)), Err(Fault::SettingConstant(Value::NIL))));
    let keyword = cx.intern(":leaf");
    assert!(matches!(cx.default_cell_set(keyword, int(1)), Err(Fault::SettingConstant(v)) if v == keyword));
    let symbols = cx.obarray_symbols();
    assert_eq!(symbols.iter().filter(|&&v| v == symbol).count(), 1);
    assert_eq!(symbols.iter().filter(|&&v| v == Value::NIL).count(), 1);
    assert_eq!(symbols.iter().filter(|&&v| v == Value::TRUE).count(), 1);
    assert!(!symbols.contains(&generated));
    assert!(!symbols.contains(&Value::UNBOUND));
    drop(cx);
    assert_eq!(vm.eval_source_raw("(leaf-new-symbol '(4 5))").unwrap(), int(4));
    // Warm a call site, replace its cell, and prove cache invalidation.
    vm.eval_source_raw("(defun leaf-caller (x) (leaf-new-symbol x))").unwrap();
    assert_eq!(vm.eval_source_raw("(leaf-caller '(8 9))").unwrap(), int(8));
    let cdr = vm.intern("cdr");
    ok(Leaf::new(&mut vm).set_symbol_function(symbol, cdr));
    let result = vm.eval_source_raw("(leaf-caller '(8 9))").unwrap();
    assert_eq!(vm.display(result).unwrap(), "(9)");
}

#[test]
fn leaf_kind_covers_every_current_storage_variant() {
    let mut vm = Vm::new();
    let mut cases = vec![(Value::NIL, Kind::Symbol), (Value::TRUE, Kind::Symbol), (Value::UNBOUND, Kind::Unbound), (int(-1), Kind::Integer)];
    for (source, kind) in [("1.25", Kind::Float), ("\"x\"", Kind::String), ("[1]", Kind::Vector), ("'(x)", Kind::Cons), ("(lambda (x) x)", Kind::Closure), ("#'car", Kind::Symbol), ("(current-buffer)", Kind::Buffer), ("(make-marker)", Kind::Marker), ("(make-overlay 1 1)", Kind::Overlay), ("(make-hash-table)", Kind::HashTable), ("(selected-window)", Kind::Window)] {
        cases.push((vm.eval_source_raw(source).unwrap_or_else(|e| panic!("{source}: {e}")), kind));
    }
    cases.push((Value::reference(Primitive::Car as usize, 6), Kind::Subr));
    cases.push((vm.allocate_object(data::Object::SyntaxTable(Default::default())), Kind::SyntaxTable));
    cases.push((vm.byte_string(b"\xffraw"), Kind::Bytes));
    vm.cells.push(Value::NIL);
    cases.push((Value::reference(vm.cells.len()-1, 5), Kind::Cell));
    cases.push((vm.allocate_object(data::Object::ByteBuffer(Box::new(bytes::ByteBuffer::empty(Default::default(), Default::default())))), Kind::ByteBuffer));
    cases.push((vm.eval_source_raw("(freeze \"x\")").unwrap(), Kind::String));
    cases.push((vm.allocate_object(data::Object::Free), Kind::Invalid));
    cases.push((Value::reference(usize::MAX >> 3, 0), Kind::Invalid));
    let cx = Leaf::new(&mut vm);
    for (value, kind) in cases {
        assert_eq!(cx.kind(value), kind, "{value:?}");
        // The predicates answer exactly as `kind` compared to a constant.
        assert_eq!(cx.is_symbol(value), kind == Kind::Symbol, "is_symbol {value:?}");
        assert_eq!(cx.is_string(value), matches!(kind, Kind::String | Kind::Bytes), "is_string {value:?}");
    }
}

/// `tag_is(k)` is `tag() == k` for every tag, on a value of each kind.
#[test]
fn tag_is_answers_as_tag_compared() {
    let mut vm = Vm::new();
    let mut values = vec![Value::NIL, Value::TRUE, Value::UNBOUND, int(0), int(-1), int(Value::MAX_FIXNUM), int(Value::MIN_FIXNUM)];
    for source in ["'(x)", "'x", "(lambda (x) x)", "\"s\"", "[1]", "1.5"] {
        values.push(vm.eval_source_raw(source).unwrap_or_else(|e| panic!("{source}: {e}")));
    }
    values.push(Value::reference(Primitive::Car as usize, 6));
    vm.cells.push(Value::NIL);
    values.push(Value::reference(vm.cells.len() - 1, 5));
    for v in values {
        for k in 0..8 {
            assert_eq!(v.tag_is(k), v.tag() == k, "{v:?} tag {k}");
        }
    }
}

/// A unibyte buffer's mirror follows every kind of edit without a rebuild,
/// through raw bytes whose width in it differs from the ASCII they replace.
#[test]
fn a_unibyte_buffers_mirror_follows_every_edit() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(r#"(progn (set-buffer (get-buffer-create "mirror")) (set-buffer-multibyte nil)
                        (insert (unibyte-string 65 195 169 10 66 255 67)))"#).unwrap();
    let buffer = vm.buffer_cell();
    vm.mirror_shown(buffer).unwrap();
    for edit in [
        "(insert (unibyte-string 200 97))",
        "(progn (goto-char 2) (insert (unibyte-string 255)))",
        "(delete-region 3 5)",
        "(progn (goto-char 1) (insert-before-markers (unibyte-string 128 66)))",
        "(subst-char-in-region 1 (point-max) 66 200)",
        "(subst-char-in-region 1 (point-max) 200 66)",
        "(upcase-region 1 (point-max))",
        "(downcase-region 1 (point-max))",
        "(progn (narrow-to-region 2 4) (goto-char 3) (insert (unibyte-string 250)) (widen))",
        "(progn (goto-char (point-max)) (insert 10 (unibyte-string 129)))",
        "(transpose-regions 1 2 4 5)",
        "(transpose-regions 1 3 5 6 t)",
        "(erase-buffer)",
        "(insert (unibyte-string 255 65))",
    ] {
        vm.eval_source(edit).unwrap();
        let crate::data::Object::ByteBuffer(b) = vm.object(buffer).unwrap() else { panic!("unibyte buffer") };
        let shown = b.shown().unwrap();
        let all = crate::coordinates::ByteOffset(0)..crate::coordinates::ByteOffset(shown.len_bytes());
        assert_eq!(shown.internal(all).unwrap().as_ref(), crate::text::octets_to_multibyte(&b.all_bytes()).as_slice(), "after {edit}");
    }
}

/// Display asks a unibyte buffer's boundaries in the mirror's bytes, where a
/// raw byte is two: a property or overlay after one must not land inside it.
#[test]
fn a_unibyte_buffers_boundaries_are_the_mirrors() {
    use crate::coordinates::ByteOffset;
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(r#"(progn (set-buffer (get-buffer-create "bounds")) (set-buffer-multibyte nil)
                        (insert (unibyte-string 255 65 66 254 67)) (put-text-property 2 3 'x 1))"#).unwrap();
    let buffer = vm.buffer_cell();
    vm.mirror_shown(buffer).unwrap();
    let end = ByteOffset(7);
    let next = |vm: &Vm, at: usize| -> usize { vm.next_property_boundary(buffer, ByteOffset(at), end).unwrap().0 };
    assert_eq!((next(&vm, 0), next(&vm, 2), next(&vm, 3)), (2, 3, 7));
    vm.eval_source("(make-overlay 5 6)").unwrap();
    assert_eq!((next(&vm, 3), next(&vm, 6)), (6, 7), "from the overlay's start, past the raw byte at 4");
}

/// While insert-file-contents decides a coding, the buffer's multibyte
/// representation is held aside and the unibyte one is current: its locals
/// live in the current one alone, so a local the decision kills lets go of
/// its value at the next collection, and the toggle back keeps the rest.
#[test]
fn a_held_representation_keeps_no_copy_of_the_locals() {
    let mut vm = Vm::new();
    vm.eval_source_raw("(setq hb (get-buffer-create \"hb\") hb-weak (make-hash-table :weakness 'value))
      (set-buffer hb)
      (set (make-local-variable 'hb-dropped) (list 'dropped))
      (set (make-local-variable 'hb-kept) 'kept)
      (puthash 1 hb-dropped hb-weak)").unwrap();
    assert!(Leaf::new(&mut vm).fileio_set_multibyte_flag(false).is_ok());
    vm.eval_source_raw("(kill-local-variable 'hb-dropped)").unwrap();
    vm.collect(&mut []);
    assert_eq!(vm.eval_source_raw("(hash-table-count hb-weak)").unwrap(), Value::integer(0).unwrap(), "the killed local's value is free");
    assert!(Leaf::new(&mut vm).fileio_set_multibyte_flag(true).is_ok());
    let after = vm.eval_source_raw("(list enable-multibyte-characters (local-variable-p 'hb-dropped) hb-kept)").unwrap();
    assert_eq!(vm.display(after).unwrap(), "(t nil kept)");
}

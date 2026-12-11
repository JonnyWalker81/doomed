use romacs_vm::Vm;

fn eval(vm: &mut Vm, source: &str) -> String {
    vm.eval_source(source)
        .and_then(|v| v.display())
        .unwrap_or_else(|e| e.to_string())
}

#[test]
fn filename_native_helper_gc() {
    let mut vm = Vm::new();
    vm.set_collection_floor(1);
    assert_eq!(
        eval(
            &mut vm,
            "(defalias 'substitute-env-in-file-name (lambda (s) (let ((i 0)) (while (< i 20000) (cons s s) (setq i (1+ i)))) (concat s \"//result\")))"
        ),
        "substitute-env-in-file-name"
    );
    let before = vm.heap_stats().collections;
    assert_eq!(
        eval(
            &mut vm,
            "(equal (substitute-in-file-name (concat \"before/\" \"/input\")) \"/result\")"
        ),
        "t"
    );
    assert!(
        vm.heap_stats().collections > before,
        "helper must actually collect"
    );
    assert_eq!(
        eval(
            &mut vm,
            "(defalias 'substitute-env-in-file-name (lambda (s) (let ((i 0)) (while (< i 20000) (cons s s) (setq i (1+ i)))) (aset s 0 47) (aset s 1 47) s))"
        ),
        "substitute-env-in-file-name"
    );
    let before = vm.heap_stats().collections;
    assert_eq!(
        eval(
            &mut vm,
            "(let ((s (copy-sequence \"axb\"))) (let ((result (substitute-in-file-name s))) (list (eq s result) (equal result \"//b\"))))"
        ),
        "(t t)"
    );
    assert!(
        vm.heap_stats().collections > before,
        "identity continuation must collect"
    );
}

#[test]
fn filename_native_real_lisp_helper() {
    let mut vm = Vm::new();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lisp/env.el");
    vm.load_file(&root).expect("load env.el");
    assert_eq!(
        eval(
            &mut vm,
            "(equal (substitute-in-file-name \"prefix/$$LITERAL\") \"prefix/$LITERAL\")"
        ),
        "t"
    );
    assert_eq!(
        eval(
            &mut vm,
            "(equal (substitute-in-file-name \"before//$$UNDEFINED/~/result\") \"~/result\")"
        ),
        "t"
    );
}

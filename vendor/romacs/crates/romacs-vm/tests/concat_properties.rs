use romacs_vm::Vm;

#[test]
fn concat_keeps_plist_order_with_independent_copies() {
    let mut vm = Vm::new();
    let result = vm.eval_source("(let ((a (propertize \"ab\" 'face 'a 'key 1))
                                       (b (propertize \"cd\" 'key 2 'face 'b)))
          (let ((out (concat a \"gap\" b)))
            (put-text-property 0 1 'face 'changed a)
            (list (text-properties-at 0 out) (text-properties-at 2 out)
                  (text-properties-at 5 out) (get-text-property 0 'face a))))").unwrap().display().unwrap();
    assert_eq!(result, "((face a key 1) nil (key 2 face b) changed)");
}

#[test]
fn concat_preserves_properties_at_ascii_and_unicode_offsets() {
    let mut vm = Vm::new();
    vm.set_collection_floor(1);
    for source in [
        "(let* ((s (propertize \"ab\" 'face 'keyword)) (r (concat [4194303] s \"z\"))) (list (get-text-property 0 'face r) (get-text-property 1 'face r) (get-text-property 2 'face r) (get-text-property 3 'face r) (get-text-property 0 'face s)))",
        "(let* ((s (propertize \"ab\" 'face 'keyword)) (r (concat '(4194303) s \"z\"))) (list (get-text-property 0 'face r) (get-text-property 1 'face r) (get-text-property 2 'face r) (get-text-property 3 'face r) (get-text-property 0 'face s)))",
        "(let* ((s (propertize \"ab\" 'face 'keyword)) (r (concat \"x\" s \"z\"))) (list (get-text-property 0 'face r) (get-text-property 1 'face r) (get-text-property 2 'face r) (get-text-property 3 'face r) (get-text-property 0 'face s)))",
        "(let* ((s (propertize (string-as-unibyte \"ab\") 'face 'keyword)) (r (concat \"λ\" s \"z\"))) (list (get-text-property 0 'face r) (get-text-property 1 'face r) (get-text-property 2 'face r) (get-text-property 3 'face r) (get-text-property 0 'face s)))",
        "(let* ((s (propertize \"λ雪\" 'face 'keyword)) (r (concat \"😀\" s \"z\"))) (list (get-text-property 0 'face r) (get-text-property 1 'face r) (get-text-property 2 'face r) (get-text-property 3 'face r) (get-text-property 0 'face s)))",
        "(let* ((s (propertize \"ab\" 'face 'keyword)) (r (concat '(120) nil s [122]))) (list (get-text-property 0 'face r) (get-text-property 1 'face r) (get-text-property 2 'face r) (get-text-property 3 'face r) (get-text-property 0 'face s)))",
    ] {
        let result = vm.eval_source(source).unwrap().display().unwrap();
        assert_eq!(result, "(nil keyword keyword nil keyword)", "CONCAT_RETAINS_PROPERTY_RANGES: {source}");
    }
    for prefix in ["[4194303]", "'(4194303)"] {
        vm.eval_source(&format!("(setq raw-source (propertize \"ab\" 'payload (list 42)) raw-result (concat {prefix} raw-source)) (garbage-collect)")).unwrap();
        assert_eq!(vm.eval_source("(list (get-text-property 0 'payload raw-result) (get-text-property 1 'payload raw-result) (get-text-property 2 'payload raw-result) (get-text-property 0 'payload raw-source))").unwrap().display().unwrap(), "(nil (42) (42) (42))", "CONCAT_RAW_PREFIX_PROPERTY_GC: {prefix}");
    }
    vm.eval_source("(setq kept (concat \"x\" (propertize \"λ\" 'payload (list 42)) \"z\")) (garbage-collect)").unwrap();
    assert_eq!(vm.eval_source("(get-text-property 1 'payload kept)").unwrap().display().unwrap(), "(42)", "CONCAT_PROPERTY_VALUE_IS_ROOTED");
}

#[test]
fn concat_widens_octets_and_carries_properties_across_mixed_widths() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let result = vm.eval_source(r#"(let ((part (unibyte-string ?a 128 ?b 255 ?c)))
          (put-text-property 0 2 'face 'early part)
          (put-text-property 3 5 'face 'late part)
          (let ((out (concat [955] part "λ")))
            (list (length out) (string-bytes out) (aref out 2) (aref out 4)
              (mapcar (lambda (pos) (get-text-property pos 'face out)) '(0 1 2 3 4 5 6)))))"#)
        .unwrap().display().unwrap();
    assert_eq!(result, "(7 11 4194176 4194303 (nil early early nil late late nil))");
}

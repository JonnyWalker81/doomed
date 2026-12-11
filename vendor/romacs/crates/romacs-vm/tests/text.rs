use romacs_vm::Vm;

#[test]
fn scalar_mutation_d001_and_byte_strings_remain_strict() {
    let mut vm = Vm::new();
    // ledger/divergences D001: widths may change in scalar strings.
    for (code, expected) in [(946, "aβc"), (955, "aλc"), (97, "aac"), (128512, "a😀c")] {
        let v = vm
            .eval_source(&format!(
                "(let ((s (copy-sequence \"aβc\"))) (aset s 1 {code}) s)"
            ))
            .unwrap();
        assert_eq!(v.display().unwrap(), format!("\"{expected}\""));
    }
    for code in [-1, 256, 955, 128512] {
        assert!(
            vm.eval_source(&format!("(aset (unibyte-string 0 1 255) 1 {code})"))
                .is_err()
        );
    }
    for code in [0, 255] {
        let v = vm
            .eval_source(&format!(
                "(let ((s (unibyte-string 0 1 255))) (aset s 1 {code}) (aref s 1))"
            ))
            .unwrap();
        assert_eq!(v.as_integer().unwrap(), code);
    }
    // GNU: (t t 3 4) for characterp/encoded widths of 55296 and 1114112.
    // D001 deliberately allows storing them despite GNU's width restriction.
    for (code, width) in [(55296, 3), (1114112, 4)] {
        let v = vm.eval_source(&format!("(let ((s (copy-sequence \"β\"))) (aset s 0 {code}) (list (aref s 0) (string-bytes s)))")).unwrap();
        assert_eq!(v.display().unwrap(), format!("({code} {width})"));
    }
    for code in [-1, 4194304] {
        assert!(
            vm.eval_source(&format!("(aset (copy-sequence \"β\") 0 {code})"))
                .is_err()
        );
    }
}

#[test]
fn aset_unibyte_store_matches_gnu() {
    let mut vm = Vm::new();
    let value = vm.eval_source(r#"
        (let* ((s (make-string 3 0))
               (alias s)
               (first (aset s 1 255))
               (second (aset s 1 128))
               (other (unibyte-string 255 0))
               (third (aset other 0 127)))
          (list first second third (eq alias s) (multibyte-string-p s)
                (length s) (string-bytes s) (aref s 1) (aref other 0)
                (condition-case e (aset s 1 256) (error e))
                (aref s 1)))
    "#).unwrap();
    assert_eq!(
        value.display().unwrap(),
        r#"(255 128 127 t nil 3 3 128 127 (error "Attempt to store non-byte value into unibyte string") 128)"#,
    );
}

#[test]
fn aset_multibyte_store_preserves_coordinates_and_properties() {
    let mut vm = Vm::new();
    let value = vm.eval_source(r#"
        (let* ((s (string ?a ?λ ?b ?雪 ?c))
               (alias s)
               (ascii (aset s 2 ?z))
               ;; GNU rejects these non-ASCII and width-changing writes (D001).
               (same-width (aset s 1 ?β)))
          (put-text-property 2 3 'aset-test 'kept s)
          (let ((expanded (aset s 1 ?雪)))
            (aset s 3 ?山)
            (list ascii same-width expanded (eq s alias) (length s) (string-bytes s)
                  (aref s 1) (aref s 2) (aref s 3) (get-text-property 2 'aset-test s))))
    "#).unwrap();
    assert_eq!(value.display().unwrap(), "(122 946 38634 t 5 9 38634 122 23665 kept)");
}

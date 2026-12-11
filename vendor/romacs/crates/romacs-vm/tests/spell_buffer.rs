//! A buffer's spell checking through its primitives: languages set, a
//! region checked, marks following edits, a word accepted, checking off.
use romacs_vm::Vm;

/// A dictionary in a directory of the test's own: `hello`, `world(s)`.
fn dictionary(name: &str) -> (std::path::PathBuf, String) {
    let dir = std::env::temp_dir().join(format!("romacs-spell-buffer-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dictionary dir");
    std::fs::write(dir.join("t.aff"), "SET UTF-8\nSFX S Y 1\nSFX S 0 s .\n").expect("aff");
    std::fs::write(dir.join("t.dic"), "2\nhello\nworld/S\n").expect("dic");
    let language = format!("(list (list \"t\" {:?} {:?} nil))", dir.join("t.aff").display().to_string(), dir.join("t.dic").display().to_string());
    (dir, language)
}

fn eval(vm: &mut Vm, source: &str) -> String {
    vm.eval_source(source).and_then(romacs_vm::Local::display).unwrap_or_else(|e| panic!("{source}: {e}"))
}

#[test]
fn a_region_is_checked_and_its_marks_follow_edits() {
    let (dir, language) = dictionary("region");
    let mut vm = Vm::new();
    eval(&mut vm, &format!("(romacs-spell-set-languages {language})"));
    assert_eq!(eval(&mut vm, "(romacs-spell-languages)"), "(\"t\")");
    eval(&mut vm, "(insert \"hello wrld zork worlds\")");
    assert_eq!(eval(&mut vm, "(romacs-spell-check-region (point-min) (point-max))"), "((7 . 11) (12 . 16))");
    // Fixing a word drops its mark and moves the next one.
    eval(&mut vm, "(progn (goto-char 8) (insert \"o\"))");
    assert_eq!(eval(&mut vm, "(romacs-spell-errors (point-min) (point-max))"), "((13 . 17))");
    assert_eq!(eval(&mut vm, "(romacs-spell-check-region 7 12)"), "nil");
    assert_eq!(eval(&mut vm, "(romacs-spell-suggest \"helo\")"), "(\"hello\")");
    assert_eq!(eval(&mut vm, "(romacs-spell-suggest \"worlds\")"), "t");
    eval(&mut vm, "(romacs-spell-accept \"zork\")");
    assert_eq!(eval(&mut vm, "(romacs-spell-check-region (point-min) (point-max))"), "nil");
    // A dictionary that cannot load is an error, not a clean text.
    eval(&mut vm, "(romacs-spell-set-languages (list (list \"x\" \"/nonexistent/x.aff\" \"/nonexistent/x.dic\" nil)))");
    assert_eq!(eval(&mut vm, "(condition-case nil (romacs-spell-check-region (point-min) (point-max)) (error 'failed))"), "failed");
    assert_eq!(eval(&mut vm, "(condition-case nil (romacs-spell-suggest \"zork\") (error 'failed))"), "failed");
    eval(&mut vm, "(romacs-spell-set-languages nil)");
    assert_eq!(eval(&mut vm, "(list (romacs-spell-languages) (romacs-spell-check-region (point-min) (point-max)))"), "(nil nil)");
    // With checking off, words and strings are checked against languages given.
    assert_eq!(eval(&mut vm, &format!("(romacs-spell-misspelled \"helo world qqq\" {language})")), "((0 . 4) (11 . 14))");
    assert_eq!(eval(&mut vm, &format!("(romacs-spell-suggest \"helo\" {language})")), "(\"hello\")");
    assert_eq!(eval(&mut vm, "(romacs-spell-misspelled \"helo\")"), "nil");
    std::fs::remove_dir_all(dir).expect("cleanup");
}

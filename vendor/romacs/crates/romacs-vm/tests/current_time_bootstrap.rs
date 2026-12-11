use romacs_vm::Vm;

#[test]
fn current_time_unblocks_pristine_gnu_version() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut vm = Vm::new();
    vm.record_load_steps(true);
    vm.install_lisp_prelude().unwrap();
    vm.set_load_path(&[root.join("lisp"), root.join("lisp/emacs-lisp")])
        .unwrap();
    for relative in [
        "lisp/emacs-lisp/debug-early.el",
        "lisp/emacs-lisp/byte-run.el",
        "lisp/emacs-lisp/backquote.el",
        "lisp/subr.el",
        "lisp/keymap.el",
    ] {
        vm.load_file(&root.join(relative)).unwrap();
    }
    let path = root.join("lisp/version.el");
    let result = vm.load_file(&path).map(drop);
    assert!(result.is_ok(), "CURRENT_TIME_VERSION_COMPLETES: {result:?}");
    let canonical = path.canonicalize().unwrap().to_string_lossy().into_owned();
    let report = vm.load_report();
    let completed = report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["file"] == canonical && s["status"] == "ok")
        .count();
    // Every one of version.el's 21 top-level forms completes.
    assert_eq!(completed, 21, "CURRENT_TIME_VERSION_COMPLETION_PIN_MOVED");
    assert_eq!(
        vm.eval_source("(consp emacs-build-time)")
            .unwrap()
            .display()
            .unwrap(),
        "t",
        "CURRENT_TIME_BUILD_TIME_RECORDED"
    );
}

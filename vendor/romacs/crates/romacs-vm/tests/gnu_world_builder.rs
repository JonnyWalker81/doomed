//! The GNU test executable's world builder and its cold-store regression.
#[path = "support/gnu_lisp.rs"]
mod gnu_lisp;

use romacs_vm::world::{arena, store};
use std::{fs, process::Command};

#[test]
#[ignore = "world builder subprocess"]
fn build_gnu_test_world() {
    if !store::building() {
        return;
    }
    let source = std::env::args_os().skip(1).find_map(|arg| {
        arg.to_str()?.strip_prefix(gnu_lisp::BUILDER_SOURCE_ARG)
            .map(|source| serde_json::from_str::<String>(source).expect("encoded world source"))
    }).expect("world source is a builder argument");
    let _vm = gnu_lisp::gnu_lisp_with(&source);
    panic!("the GNU world builder returned without building");
}

#[test]
fn an_early_temp_writer_restores_the_gnu_world() {
    const CHILD: &str = "ROMACS_GNU_TEST_WORLD_REGRESSION_CHILD";
    if !arena::serves_heap() {
        return;
    }
    if std::env::var_os(CHILD).is_some() {
        fs::write(std::env::temp_dir().join("fixture"), b"before boot").unwrap();
        assert!(!store::building(), "the builder reran the asking test");
        let _vm = gnu_lisp::gnu_lisp(&[]);
        assert!(arena::mapped_image().is_some(), "the early writer must restore from a world");
        return;
    }

    let (dir, reservation) = romacs_vm::host::temp_file(&std::env::temp_dir().join("gnu-world-test-XXXXXX")).unwrap();
    drop(reservation);
    fs::remove_file(&dir).unwrap();
    fs::create_dir(&dir).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "gnu_world_builder::an_early_temp_writer_restores_the_gnu_world", "--nocapture"])
        .env(CHILD, "1")
        .env("NEXTEST_EXECUTION_MODE", "process-per-test")
        .env("TMPDIR", &dir)
        .env(gnu_lisp::TEST_WORLD_STORE, dir.join("worlds"))
        .env_remove("ROMACS_WORLD")
        .output();
    fs::remove_dir_all(&dir).unwrap();

    let output = output.unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stdout.contains("1 passed; 0 failed"), "{stdout}\n{stderr}");
}

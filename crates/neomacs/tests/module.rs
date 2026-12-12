//! Dynamic modules: tests/module/mt-module.c, a module that calls every
//! emacs_env function, built with the system's C compiler and driven by
//! tests/module/module-test.el. Its output must be GNU Emacs 31.2's, which
//! tests/module/gnu-31.2.out holds; with NEOMACS_GNU_EMACS naming a GNU
//! Emacs, that one is run too and must print the same. Skipped, saying so,
//! when there is no `cc`.

use std::path::{Path, PathBuf};
use std::process::Command;

const NEOMACS: &str = env!("CARGO_BIN_EXE_neomacs");

fn source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/module")
}

/// The module and its failing variants, built into a fresh directory; None
/// without a C compiler.
fn build() -> Option<PathBuf> {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    if Command::new(&cc).arg("--version").output().is_err() {
        return None;
    }
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mt-modules-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let suffix = if cfg!(target_os = "macos") { "dylib" } else { "so" };
    for (name, flag) in [("mt-module", None), ("mt-nogpl", Some("-DMT_NO_GPL")), ("mt-noinit", Some("-DMT_NO_INIT")),
                         ("mt-initfail", Some("-DMT_INIT_FAIL")), ("mt-initsignal", Some("-DMT_INIT_SIGNAL"))] {
        let out = dir.join(format!("{name}.{suffix}"));
        let mut command = Command::new(&cc);
        command.args(["-std=c11", "-w", "-O1", "-fPIC", "-shared", "-I"]).arg(source()).arg("-o").arg(&out);
        command.args(flag).arg(source().join("mt-module.c"));
        let status = command.status().unwrap();
        assert!(status.success(), "{cc} failed to build {name}");
    }
    Some(dir)
}

fn run(emacs: &str, dir: &Path) -> String {
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let out = Command::new(emacs).current_dir(dir).env("HOME", &home).env("MT_DIR", dir).env("ROMACS_WORLD", "off")
        .args(["-Q", "--batch", "-l"]).arg(source().join("module-test.el")).output().unwrap();
    assert!(out.status.success(), "{emacs} exited {}: {}", out.status, String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

/// The first line where A and B differ, both shown.
fn first_difference(a: &str, b: &str) -> Option<String> {
    let (mut a_lines, mut b_lines) = (a.lines(), b.lines());
    for n in 1.. {
        match (a_lines.next(), b_lines.next()) {
            (None, None) => return None,
            (x, y) if x == y => continue,
            (x, y) => return Some(format!("line {n}:\n  GNU     {x:?}\n  neomacs {y:?}")),
        }
    }
    None
}

#[test]
fn every_env_function_matches_gnu() {
    let Some(dir) = build() else {
        eprintln!("module test skipped: no C compiler (set CC)");
        return;
    };
    let ours = run(NEOMACS, &dir);
    let expected = std::fs::read_to_string(source().join("gnu-31.2.out")).unwrap();
    if let Some(diff) = first_difference(&expected, &ours) {
        panic!("neomacs differs from GNU 31.2's recorded output at {diff}");
    }
    if let Ok(gnu) = std::env::var("NEOMACS_GNU_EMACS") {
        let live = run(&gnu, &dir);
        if let Some(diff) = first_difference(&live, &ours) {
            panic!("neomacs differs from {gnu} at {diff}");
        }
    }
}

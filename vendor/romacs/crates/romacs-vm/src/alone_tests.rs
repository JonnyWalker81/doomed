//! A test of state the process holds once (`stall_sample`'s `ACTIVE_NATIVE`,
//! the process's CPU clock, SQLite's memory high-water mark) runs again
//! alone in a child process: under `cargo test`, another test's VM on
//! another thread would change it.

const CHILD: &str = "ROMACS_TEST_ALONE";

/// In the test's own child, true: run the body. Otherwise run the calling
/// test alone in a child, assert it passed, and answer false.
pub(crate) fn in_child() -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let name = std::thread::current().name().expect("a named test thread").to_owned();
    let run = std::process::Command::new(std::env::current_exe().expect("this test's binary"))
        .args(["--exact", &name, "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .expect("the test's child");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success() && stdout.contains("1 passed;"),
        "{name} alone failed:\n{stdout}\n{}", String::from_utf8_lossy(&run.stderr));
    false
}

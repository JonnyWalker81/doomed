//! neomacs's emacsclient (src/bin/emacsclient.rs) against a neomacs server:
//! its version is neomacs's `emacs-version' (with-editor takes no other),
//! and it evaluates, visits until `server-edit', and reports errors.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

const NEOMACS: &str = env!("CARGO_BIN_EXE_neomacs");
const CLIENT: &str = env!("CARGO_BIN_EXE_emacsclient");

/// A private directory: HOME for neomacs (no world image is read or
/// written, `ROMACS_WORLD=off') and the server's socket directory.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("neomacs-client-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // server.el refuses a socket directory others can read.
    std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    dir
}

fn neomacs(home: &Path, eval: &str) -> Command {
    let mut command = Command::new(NEOMACS);
    command.env("HOME", home).env("ROMACS_WORLD", "off").args(["--batch", "--eval", eval]);
    command
}

fn client(args: &[&str]) -> Output {
    Command::new(CLIENT).args(args).output().unwrap()
}

#[test]
fn version_is_neomacss_emacs_version() {
    let home = scratch("version");
    let emacs = neomacs(&home, "(princ emacs-version)").output().unwrap();
    let ours = client(&["--version"]);
    assert_eq!(String::from_utf8_lossy(&ours.stdout).trim(), format!("emacsclient {}", String::from_utf8_lossy(&emacs.stdout)));
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn evaluates_visits_until_done_and_reports_errors() {
    let dir = scratch("server");
    let socket = dir.join("s");
    let file = dir.join("visited.txt");
    std::fs::write(&file, "visited\n").unwrap();
    let serve = format!(
        "(progn (setq server-socket-dir {dir:?} server-name \"s\") (server-start) \
         (let ((end (+ (float-time) 60))) (while (< (float-time) end) (accept-process-output nil 0.1))))",
        dir = dir.to_string_lossy());
    let _server = Server(neomacs(&dir, &serve).spawn().unwrap());
    let started = Instant::now();
    while !socket.exists() {
        assert!(started.elapsed() < Duration::from_secs(60), "the server never made its socket");
        std::thread::sleep(Duration::from_millis(50));
    }
    let socket = socket.to_str().unwrap();

    let eval = client(&["-s", socket, "-e", "(+ 1 2)", "(concat \"a b\" \"-&\\n\")"]);
    assert!(eval.status.success());
    assert_eq!(String::from_utf8_lossy(&eval.stdout), "3\n\"a b-&\\n\"\n");

    // A visit waits until the server is done with the file.
    let mut visit = Command::new(CLIENT).args(["-s", socket, file.to_str().unwrap()]).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let shown = Instant::now();
    loop {
        let out = client(&["-s", socket, "-e", "(and (get-buffer \"visited.txt\") t)"]);
        if String::from_utf8_lossy(&out.stdout).trim() == "t" {
            break;
        }
        assert!(shown.elapsed() < Duration::from_secs(20), "the server never visited the file");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(visit.try_wait().unwrap().is_none(), "the visiting client returned before the server was done");
    assert!(client(&["-s", socket, "-e", "(with-current-buffer \"visited.txt\" (server-edit))"]).status.success());
    let done = Instant::now();
    let status = loop {
        if let Some(status) = visit.try_wait().unwrap() {
            break status;
        }
        assert!(done.elapsed() < Duration::from_secs(20), "server-edit did not release the visiting client");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success());

    let error = client(&["-s", socket, "-e", "(error \"boom\")"]);
    assert!(!error.status.success());
    assert_eq!(String::from_utf8_lossy(&error.stderr), "*ERROR*: boom");
}

#[test]
fn an_unreachable_server_runs_the_alternate_editor() {
    let dir = scratch("alternate");
    let out = client(&["-s", dir.join("absent").to_str().unwrap(), "-a", "echo alternate", "file.txt"]);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "alternate file.txt\n");
}

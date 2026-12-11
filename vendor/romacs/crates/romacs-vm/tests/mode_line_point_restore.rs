//! Redisplay restores the shown buffer's point after a mode line's `:eval`
//! narrows the buffer, as GNU's `redisplay_window` does: point saved beyond
//! the new ZV goes to the true end, Z, in a unibyte buffer as in a
//! multibyte one, and stays there through a second redisplay. GNU runs
//! `redisplay_window` only on a live display, so the oracle is the pinned
//! GNU on a text terminal (`-nw`) in a pseudo-terminal.
use romacs_vm::Vm;

/// The buffer of kind MULTI shown in the selected window, point at its end,
/// under a mode line whose `:eval` narrows it to its first character.
fn scene(multi: &str) -> String {
    format!(
        "(progn (set-buffer (get-buffer-create \"{multi}\")) (set-buffer-multibyte {multi})
           (insert (if {multi} \"aéλz\" (unibyte-string 97 233 255 122)))
           (goto-char (point-max)) (set-window-buffer nil (current-buffer))
           (setq mode-line-format '(:eval (progn (narrow-to-region 1 2) \"x\"))))"
    )
}

const READ: &str = "(list enable-multibyte-characters (point) (point-min) (point-max))";

/// The buffer after a first redisplay, then after a forced mode-line update
/// and a second one of the same size.
fn romacs(multi: &str) -> String {
    let mut vm = Vm::new();
    vm.eval_source(&scene(multi)).unwrap();
    vm.display_snapshot(400, 300).unwrap();
    let first = vm.eval_source(READ).unwrap().display().unwrap();
    vm.eval_source("(force-mode-line-update t)").unwrap();
    vm.display_snapshot(400, 300).unwrap();
    let second = vm.eval_source(READ).unwrap().display().unwrap();
    format!("({first} {second})")
}

/// The pinned GNU's answer for both kinds, from one `-nw` session.
fn gnu() -> String {
    let oracle = std::env::var("ROMACS_GNU_ORACLE").expect("pinned GNU oracle");
    let dir = std::env::temp_dir().join(format!("mode-line-point-restore-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("out");
    let probe = |multi: &str| {
        format!("(progn {} (redisplay t) (list {READ} (progn (force-mode-line-update t) (redisplay t) {READ})))", scene(multi))
    };
    let script = format!(
        "(let ((r (list {} {}))) (with-temp-file {:?} (prin1 r (current-buffer))) (kill-emacs 0))",
        probe("t"),
        probe("nil"),
        out.display().to_string()
    );
    std::fs::write(dir.join("probe.el"), script).unwrap();
    // A pseudo-terminal for `-nw`: 80x24 (GNU refuses a 0x0 one), GNU's
    // controlling terminal (it opens /dev/tty), drained until GNU exits.
    let pty = "import fcntl, os, select, struct, subprocess, sys, termios
m, s = os.openpty()
fcntl.ioctl(s, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 80, 0, 0))
p = subprocess.Popen([sys.argv[1], '-nw', '-Q', '-l', sys.argv[2]], stdin=s, stdout=s, stderr=s,
                     start_new_session=True, preexec_fn=lambda: fcntl.ioctl(0, termios.TIOCSCTTY, 0))
os.close(s)
while p.poll() is None:
    if select.select([m], [], [], 0.1)[0]:
        try: os.read(m, 65536)
        except OSError: break
sys.exit(p.wait(timeout=60))";
    let status = std::process::Command::new("python3")
        .args(["-c", pty])
        .arg(oracle)
        .arg(dir.join("probe.el"))
        .env("TERM", "xterm")
        .env("HOME", &dir)
        .status()
        .unwrap();
    assert!(status.success(), "pinned GNU -nw: {status}");
    let answer = std::fs::read_to_string(out).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    answer
}

#[test]
fn point_past_a_mode_line_narrowing_goes_to_z_in_both_kinds() {
    let ours = format!("({} {})", romacs("t"), romacs("nil"));
    assert_eq!(ours, "(((t 5 1 2) (t 5 1 2)) ((nil 5 1 2) (nil 5 1 2)))");
    assert_eq!(gnu(), ours);
}

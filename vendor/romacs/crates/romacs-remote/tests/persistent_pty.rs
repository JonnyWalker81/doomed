//! Persistent PTYs owned by the `romacs-remote` daemon: they survive their
//! client's disconnect, keep draining output into a ring, replay it to the
//! next client and hang up on `PtyClose`; session processes still die with
//! their client. The last test drives the real `pty-bridge` binary.
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, unbounded};
use romacs_remote::client::conn::RemoteConn;
use romacs_remote::server::{daemon, serve_stream};
use romacs_remote_proto::msg::{CAP_PERSISTENT_PTY, ErrorCode, Event, PtyInfo, Request, Response};

const DEADLINE: Duration = Duration::from_secs(15);

struct Client {
    conn: Arc<RemoteConn>,
    sock: UnixStream,
    events: Receiver<Event>,
    output: Vec<u8>,
}

impl Client {
    fn connect(socket: &Path) -> Self {
        let sock = UnixStream::connect(socket).expect("connect daemon");
        let reader = sock.try_clone().expect("clone reader");
        let writer = sock.try_clone().expect("clone writer");
        let (tx, events) = unbounded();
        let sink = Arc::new(move |ev: Event| {
            let _ = tx.send(ev);
        });
        let conn = RemoteConn::from_streams("t".into(), "unix".into(), reader, writer, Duration::from_secs(5), sink, None)
            .expect("handshake");
        Self { conn, sock, events, output: Vec::new() }
    }

    /// Simulate a dropped link: the daemon sees EOF.
    fn drop_link(&self) {
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }

    fn call(&self, op: Request) -> Response {
        self.conn.call(op).expect("rpc")
    }

    fn open(&self, name: &str, program: &str, args: &[&str]) -> PtyInfo {
        let req = Request::PtyOpen {
            name: Some(name.into()),
            program: program.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: "/".into(),
            env: vec![],
            cols: 80,
            rows: 24,
        };
        match self.call(req) {
            Response::PtyOpened { info, created } => {
                assert!(created);
                info
            }
            other => panic!("unexpected open reply: {other:?}"),
        }
    }

    fn attach(&self, proc_id: u64) -> PtyInfo {
        match self.call(Request::PtyAttach { proc_id, cols: 100, rows: 30 }) {
            Response::PtyAttached(info) => info,
            other => panic!("unexpected attach reply: {other:?}"),
        }
    }

    fn list(&self) -> Vec<PtyInfo> {
        match self.call(Request::PtyList) {
            Response::PtyList(infos) => infos,
            other => panic!("unexpected list reply: {other:?}"),
        }
    }

    /// Collect output until it contains `needle`; return the exit if seen.
    fn wait_output(&mut self, needle: &str) -> Option<(Option<i32>, Option<i32>)> {
        let start = Instant::now();
        let mut exit = None;
        while !String::from_utf8_lossy(&self.output).contains(needle) {
            assert!(start.elapsed() < DEADLINE, "no {needle:?} in {:?}", String::from_utf8_lossy(&self.output));
            match self.events.recv_timeout(Duration::from_millis(50)) {
                Ok(Event::ProcOutput { data, .. }) => self.output.extend(data),
                Ok(Event::ProcExit { exit_code, signal, .. }) => exit = Some((exit_code, signal)),
                _ => {}
            }
        }
        exit
    }

    fn wait_exit(&mut self) -> (Option<i32>, Option<i32>) {
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < DEADLINE, "no ProcExit");
            match self.events.recv_timeout(Duration::from_millis(50)) {
                Ok(Event::ProcExit { exit_code, signal, .. }) => return (exit_code, signal),
                Ok(Event::ProcOutput { data, .. }) => self.output.extend(data),
                _ => {}
            }
        }
    }
}

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

fn start_daemon(dir: &Path) -> PathBuf {
    let socket = dir.join("remote.sock");
    let path = socket.clone();
    thread::spawn(move || daemon::run_daemon(&path));
    wait_until("daemon socket", || UnixStream::connect(&socket).is_ok());
    socket
}

fn find(infos: &[PtyInfo], proc_id: u64) -> Option<PtyInfo> {
    infos.iter().find(|i| i.proc_id == proc_id).cloned()
}

/// The numbers of the `tick N` lines in `text`, in order.
fn ticks(text: &str) -> Vec<u32> {
    text.lines().filter_map(|l| l.trim().strip_prefix("tick ")?.parse().ok()).collect()
}

const TICKER: &str = "i=0; while [ $i -lt 120 ]; do i=$((i+1)); echo \"tick $i\"; sleep 0.01; done; \
                      echo ready; read line; echo \"got:$line\"; exec sleep 1000";

#[test]
fn persistent_pty_survives_disconnect_replays_and_closes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let socket = start_daemon(tmp.path());

    let mut a = Client::connect(&socket);
    assert_ne!(a.conn.hello.capabilities & CAP_PERSISTENT_PTY, 0);
    let info = a.open("ticker", "/bin/sh", &["-c", TICKER]);
    assert!(info.running && !info.attached);
    a.attach(info.proc_id);
    a.wait_output("tick 3");
    a.drop_link();

    // The ticker runs on, detached, into its ring.
    let mut b = Client::connect(&socket);
    wait_until("detach on EOF", || find(&b.list(), info.proc_id).is_some_and(|i| !i.attached));
    thread::sleep(Duration::from_millis(1500));
    let listed = find(&b.list(), info.proc_id).expect("still listed");
    assert!(listed.running);
    assert_eq!(listed.name.as_deref(), Some("ticker"));
    assert_eq!(listed.pid, info.pid);
    assert!(pid_alive(info.pid));

    let attached = b.attach(info.proc_id);
    assert!(attached.attached);
    assert_eq!((attached.cols, attached.rows), (100, 30));
    b.wait_output("ready");
    let replayed = ticks(&String::from_utf8_lossy(&b.output));
    assert_eq!(replayed, (1..=120).collect::<Vec<_>>(), "replay is contiguous");

    b.call(Request::ProcInput { proc_id: info.proc_id, data: b"hello\n".to_vec(), eof: false });
    b.wait_output("got:hello");

    assert_eq!(b.call(Request::PtyClose { proc_id: info.proc_id }), Response::Ok);
    assert_eq!(b.wait_exit(), (None, Some(1)));
    assert!(!pid_alive(info.pid), "closed PTY is reaped");
    assert!(find(&b.list(), info.proc_id).is_none());
}

#[test]
fn newer_client_takes_over_a_silently_dropped_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let socket = start_daemon(tmp.path());
    let mut a = Client::connect(&socket);
    let info = a.open("cat", "/bin/cat", &[]);
    a.attach(info.proc_id);
    a.call(Request::ProcInput { proc_id: info.proc_id, data: b"before\n".to_vec(), eof: false });
    a.wait_output("before");

    // A never closes; B takes the PTY over and gets the replay.
    let mut b = Client::connect(&socket);
    b.attach(info.proc_id);
    b.wait_output("before");
    b.call(Request::ProcInput { proc_id: info.proc_id, data: b"after\n".to_vec(), eof: false });
    b.wait_output("after");
    thread::sleep(Duration::from_millis(100));
    let mut told_detached = false;
    while let Ok(ev) = a.events.try_recv() {
        match ev {
            Event::ProcOutput { data, .. } => {
                assert!(!String::from_utf8_lossy(&data).contains("after"), "old client still fed");
            }
            Event::PtyDetached { proc_id } => told_detached = proc_id == info.proc_id,
            _ => {}
        }
    }
    assert!(told_detached, "the displaced client is told it was detached");

    // The displaced client may no longer type into, resize or signal it.
    let pid = info.proc_id;
    for op in [
        Request::ProcInput { proc_id: pid, data: b"intruder\n".to_vec(), eof: false },
        Request::ProcResize { proc_id: pid, cols: 10, rows: 5 },
        Request::ProcSignal { proc_id: pid, signal: 9 },
    ] {
        assert_eq!(a.conn.call(op).expect_err("displaced").code, ErrorCode::PermissionDenied);
    }
    b.call(Request::ProcInput { proc_id: pid, data: b"owner\n".to_vec(), eof: false });
    b.wait_output("owner");
    assert!(!String::from_utf8_lossy(&b.output).contains("intruder"));
    let listed = find(&b.list(), pid).expect("listed");
    assert!(listed.running);
    assert_eq!((listed.cols, listed.rows), (100, 30));

    // A's late EOF must not detach B.
    a.drop_link();
    thread::sleep(Duration::from_millis(200));
    assert!(find(&b.list(), info.proc_id).expect("listed").attached);
    b.call(Request::PtyDetach { proc_id: info.proc_id });
    assert!(!find(&b.list(), info.proc_id).expect("listed").attached);
    assert_eq!(b.call(Request::PtyClose { proc_id: info.proc_id }), Response::Ok);
    assert!(!pid_alive(info.pid));
}

#[test]
fn exited_detached_pty_stays_listed_until_attached() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let socket = start_daemon(tmp.path());
    let mut a = Client::connect(&socket);
    let info = a.open("short", "/bin/sh", &["-c", "echo bye; exit 7"]);
    wait_until("exit", || find(&a.list(), info.proc_id).is_some_and(|i| !i.running));
    assert_eq!(find(&a.list(), info.proc_id).expect("listed").exit_code, Some(7));
    a.attach(info.proc_id);
    let exit = match a.wait_output("bye") {
        Some(exit) => exit,
        None => a.wait_exit(),
    };
    assert_eq!(exit, (Some(7), None));
    assert!(find(&a.list(), info.proc_id).is_none(), "forgotten once its exit is delivered");
}

#[test]
fn exit_follows_the_last_output() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let socket = start_daemon(tmp.path());
    let mut a = Client::connect(&socket);
    let script = "sleep 0.3; i=0; while [ $i -lt 3000 ]; do echo \"line $i\"; i=$((i+1)); done; exit 3";
    let info = a.open("burst", "/bin/sh", &["-c", script]);
    a.attach(info.proc_id);
    let exit = a.wait_exit();
    assert_eq!(exit, (Some(3), None));
    assert!(String::from_utf8_lossy(&a.output).contains("line 2999"), "every byte precedes ProcExit");
}

#[test]
fn close_frees_the_master_while_a_background_job_holds_the_slave() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let socket = start_daemon(tmp.path());
    let gone = tmp.path().join("gone");
    // The background job ignores SIGHUP and reads the slave until the
    // master closes, then leaves a mark.
    let script = format!(
        "exec 3<&0; (trap '' HUP; while read -r l <&3; do :; done; echo x > {}) & exec sleep 1000",
        gone.display()
    );
    let mut a = Client::connect(&socket);
    let info = a.open("held", "/bin/sh", &["-c", &script]);
    a.attach(info.proc_id);
    thread::sleep(Duration::from_millis(200));
    let start = Instant::now();
    assert_eq!(a.call(Request::PtyClose { proc_id: info.proc_id }), Response::Ok);
    assert!(start.elapsed() < Duration::from_secs(2), "SIGHUP ends the shell without the KILL grace");
    assert_eq!(a.wait_exit(), (None, Some(1)));
    wait_until("master closed for the background job", || gone.exists());
}

#[test]
fn close_releases_input_blocked_on_a_full_pty() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let socket = start_daemon(tmp.path());
    let mut a = Client::connect(&socket);
    // Raw mode, as a canonical PTY drops input past its line buffer instead
    // of blocking the writer; a background job that ignores SIGHUP keeps
    // the slave open after the shell dies, so only the close frees input.
    let holder = tmp.path().join("holder.pid");
    let script = format!(
        "stty raw -echo; (trap '' HUP; exec sleep 60) & echo $! > {}; echo raw; exec sleep 1000",
        holder.display()
    );
    let info = a.open("deaf", "/bin/sh", &["-c", &script]);
    a.attach(info.proc_id);
    a.wait_output("raw");
    let holder_pid = fs_read_pid(&holder);
    let _holder = KillOnDrop(holder_pid);
    let conn = Arc::clone(&a.conn);
    let paste = thread::spawn(move || {
        let start = Instant::now();
        let res = conn.call(Request::ProcInput { proc_id: info.proc_id, data: vec![b'x'; 1 << 20], eof: false });
        (res.is_err(), start.elapsed())
    });
    thread::sleep(Duration::from_millis(300));
    let b = Client::connect(&socket);
    assert_eq!(b.call(Request::PtyClose { proc_id: info.proc_id }), Response::Ok);
    let (failed, took) = paste.join().expect("paste thread");
    assert!(failed, "a paste into a closed PTY fails");
    assert!(took < Duration::from_secs(3), "close released the paste after {took:?}");
    assert!(pid_alive(holder_pid), "the slave was still held throughout");
}

fn fs_read_pid(path: &Path) -> u32 {
    wait_until("pid file", || std::fs::read_to_string(path).is_ok_and(|t| t.trim().parse::<u32>().is_ok()));
    std::fs::read_to_string(path).expect("pid file").trim().parse().expect("pid")
}

#[test]
fn verifies_socket_directory_and_peer() {
    let tmp = tempfile::tempdir().expect("tempdir");
    assert!(daemon::verify_private_dir(tmp.path()).is_ok());
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(tmp.path(), &link).expect("symlink");
    assert!(daemon::verify_private_dir(&link).is_err());
    let err = daemon::connect_or_start(&link.join("remote.sock")).expect_err("symlinked dir refused");
    assert!(err.contains("not a private directory"), "{err}");
    let (one, _two) = UnixStream::pair().expect("pair");
    assert!(daemon::verify_peer(&one).is_ok());
}

#[test]
fn session_process_still_dies_with_its_client() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let socket = start_daemon(tmp.path());
    let a = Client::connect(&socket);
    let req = Request::ProcSpawn {
        program: "sleep".into(),
        args: vec!["1000".into()],
        cwd: "/".into(),
        env: vec![],
        pty: Some((80, 24)),
        separate_stderr: false,
    };
    let Response::ProcSpawned { pid, .. } = a.call(req) else { panic!("spawn failed") };
    assert!(pid_alive(pid));
    a.drop_link();
    wait_until("session process killed", || !pid_alive(pid));
}

#[test]
fn stdio_session_does_not_offer_persistent_ptys() {
    let (c2s_r, c2s_w) = std::io::pipe().expect("pipe");
    let (s2c_r, s2c_w) = std::io::pipe().expect("pipe");
    thread::spawn(move || serve_stream(c2s_r, s2c_w, 1));
    let conn = RemoteConn::from_streams("s".into(), "pipe".into(), s2c_r, c2s_w, Duration::from_secs(5), Arc::new(|_| {}), None)
        .expect("handshake");
    assert_eq!(conn.hello.capabilities & CAP_PERSISTENT_PTY, 0);
    let err = conn.call(Request::PtyList).expect_err("unsupported");
    assert_eq!(err.code, ErrorCode::Unsupported);
}

/// A child whose output is read into a channel, killed on drop.
struct Running {
    child: Child,
    out: Receiver<Vec<u8>>,
    seen: Vec<u8>,
}

impl Running {
    fn spawn(cmd: &mut Command) -> Self {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().expect("spawn");
        let mut stdout = child.stdout.take().expect("stdout");
        let (tx, out) = unbounded();
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self { child, out, seen: Vec::new() }
    }

    fn send(&mut self, text: &str) {
        let stdin = self.child.stdin.as_mut().expect("stdin");
        stdin.write_all(text.as_bytes()).expect("write");
        stdin.flush().expect("flush");
    }

    fn expect(&mut self, needle: &str) {
        let start = Instant::now();
        while !String::from_utf8_lossy(&self.seen).contains(needle) {
            assert!(start.elapsed() < DEADLINE, "no {needle:?} in {:?}", String::from_utf8_lossy(&self.seen));
            if let Ok(chunk) = self.out.recv_timeout(Duration::from_millis(50)) {
                self.seen.extend(chunk);
            }
        }
    }

    fn wait(&mut self) -> Option<i32> {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status.code();
            }
            assert!(start.elapsed() < DEADLINE, "child did not exit");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct KillOnDrop(u32);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = Command::new("kill").arg(self.0.to_string()).status();
    }
}

#[test]
fn pty_bridge_binary_reattaches_and_closes() {
    let exe = env!("CARGO_BIN_EXE_romacs-remote");
    let tmp = tempfile::tempdir().expect("tempdir");
    let runtime = tmp.path().to_string_lossy().into_owned();
    let remote = format!("/mock:local:{runtime}");
    let bridge = |extra: &[&str]| {
        let mut cmd = Command::new(exe);
        cmd.env("XDG_RUNTIME_DIR", &runtime).env("ROMACS_REMOTE_EXE", exe);
        cmd.args(["pty-bridge", &remote, "--name", "e2e", "--shell", "/bin/sh"]).args(extra);
        cmd
    };

    let mut first = Running::spawn(&mut bridge(&[]));
    first.send("echo first-$((1+1))\n");
    first.expect("first-2");
    let socket = Path::new(&runtime).join("romacs/remote.sock");
    let daemon_pid = Client::connect(&socket).conn.hello.pid;
    let _daemon = KillOnDrop(daemon_pid);
    drop(first);

    let listed = Command::new(exe).env("XDG_RUNTIME_DIR", &runtime).args(["pty-list", &remote]).output().expect("pty-list");
    assert!(listed.status.success());
    let infos: Vec<PtyInfo> = serde_json::from_slice(&listed.stdout).expect("list json");
    let e2e = infos.iter().find(|i| i.name.as_deref() == Some("e2e")).expect("e2e listed");
    assert!(e2e.running);

    let mut second = Running::spawn(&mut bridge(&[]));
    second.expect("first-2");
    second.send("echo second-$((2+1))\n");
    second.expect("second-3");

    let closed = Command::new(exe).env("XDG_RUNTIME_DIR", &runtime).args(["pty-close", &remote, "e2e"]).status().expect("pty-close");
    assert!(closed.success());
    assert_eq!(second.wait(), Some(129), "bridge mirrors the SIGHUP exit");
    assert!(!pid_alive(e2e.pid));

    // An exited, detached PTY is reached by its id: its transcript and exit.
    let client = Client::connect(&socket);
    let done = client.open("done", "/bin/sh", &["-c", "echo transcript-kept; exit 5"]);
    wait_until("exit", || find(&client.list(), done.proc_id).is_some_and(|i| !i.running));
    drop(client);
    let by_id = |id: u64| {
        let mut cmd = Command::new(exe);
        cmd.env("XDG_RUNTIME_DIR", &runtime).args(["pty-bridge", &remote, "--id", &id.to_string()]);
        cmd
    };
    let mut third = Running::spawn(&mut by_id(done.proc_id));
    third.expect("transcript-kept");
    assert_eq!(third.wait(), Some(5));

    // pty-close takes an id as well as a name.
    let open = Client::connect(&socket).open("by-id", "/bin/cat", &[]);
    let by_id_close = Command::new(exe)
        .env("XDG_RUNTIME_DIR", &runtime)
        .args(["pty-close", &remote, &open.proc_id.to_string()])
        .status()
        .expect("pty-close id");
    assert!(by_id_close.success());
    assert!(!pid_alive(open.pid));
}

#[test]
fn pty_bridge_execs_fallback_without_persistent_support() {
    let exe = env!("CARGO_BIN_EXE_romacs-remote");
    let out = Command::new(exe)
        .args(["pty-bridge", "/ssh:no-such-host.invalid:/", "--", "/bin/echo", "fallback-ran"])
        .env("HOME", std::env::temp_dir())
        .stdin(Stdio::null())
        .output()
        .expect("run bridge");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "fallback-ran");
}

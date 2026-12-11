//! End-to-end integration tests for `romacs-remote`:
//! 1. Native Rust server via `mock` transport (files, cache, inotify, exec, PTY)
//! 2. Zero-dependency Python 3 fallback agent over real pipes
use std::fs::{self, File};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use romacs_remote::FALLBACK_PYTHON_AGENT;
use romacs_remote::client::RemoteManager;
use romacs_remote::client::conn::RemoteConn;
use romacs_remote_proto::msg::{Request, Response};
use romacs_remote_proto::path::parse_remote_path;

#[test]
fn mock_native_fs_cache_exec_and_pty_roundtrip() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::create_dir_all(root.join(".git")).expect("mkdir .git");
    fs::write(root.join("hello.txt"), b"hello romacs remote\n").expect("write");

    let mgr = RemoteManager::default();
    let base = format!("/mock:local:{}", root.display());
    let file_remote = parse_remote_path(&format!("{base}/hello.txt")).expect("parse file");
    let dir_remote = parse_remote_path(&base).expect("parse dir");

    // 1. Compound open_probe (stat + truename + access + git root in 1 RPC)
    let probe = mgr.open_probe(&file_remote, true).expect("open_probe");
    assert!(probe.attr.is_some());
    assert!(probe.readable);
    assert!(probe.writable);
    assert_eq!(probe.vc_kind.as_deref(), Some("Git"));
    assert!(probe.vc_root.as_deref().is_some());

    // 2. ReadDir with attrs + cache population + inotify watch
    let listing = mgr.read_dir(&dir_remote, true).expect("read_dir");
    assert!(listing.entries.iter().any(|e| e.name == "hello.txt"));
    assert!(listing.watched, "native Linux agent should enable inotify cache watch");

    // Cache hit for stat
    let stat = mgr.stat(&file_remote, false).expect("cached stat").expect("exists");
    assert_eq!(stat.size, 20);
    let summary = mgr.summaries();
    assert_eq!(summary.len(), 1);
    assert!(summary[0].cache_hits >= 1);

    // 3. ReadFile & atomic WriteFile
    let (bytes, total, _, _) = mgr.read_file(&file_remote, 0, None).expect("read_file");
    assert_eq!(bytes, b"hello romacs remote\n");
    assert_eq!(total, 20);

    let out_remote = parse_remote_path(&format!("{base}/written.txt")).expect("parse out");
    let (written, attr) = mgr
        .write_file(&out_remote, b"atomic content".to_vec(), None, false, true, Some(0o644))
        .expect("write_file");
    assert_eq!(written, 14);
    assert_eq!(attr.expect("written attr").size, 14);
    assert_eq!(fs::read(root.join("written.txt")).expect("read back"), b"atomic content");

    // 4. Synchronous Exec
    let exec = mgr
        .exec_sync(&dir_remote, "echo".into(), vec!["fast-rpc".into()], vec![], None, true, true, || false)
        .expect("exec");
    assert_eq!(exec.exit_code, Some(0));
    assert_eq!(exec.stdout, b"fast-rpc\n");

    // 5. Multiplexed async process over local pipe bridge
    let bridge = mgr
        .spawn_process(&dir_remote, "cat".into(), vec![], vec![], None, false)
        .expect("spawn cat");
    {
        let mut stdin_f = File::from(bridge.stdin_write);
        stdin_f.write_all(b"multiplexed-data\n").expect("write stdin");
    }
    let mut stdout_f = File::from(bridge.stdout_read);
    let mut got = String::new();
    stdout_f.read_to_string(&mut got).expect("read stdout");
    assert_eq!(got, "multiplexed-data\n");

    // 6. Multiplexed PTY process
    let pty_bridge = mgr
        .spawn_process(
            &dir_remote,
            "/bin/sh".into(),
            vec!["-c".into(), "stty size; echo PTY_OK".into()],
            vec![],
            Some((120, 40)),
            false,
        )
        .expect("spawn pty");
    assert!(pty_bridge.tty_name.is_some());
    drop(pty_bridge.stdin_write);
    let mut pty_out = String::new();
    File::from(pty_bridge.stdout_read).read_to_string(&mut pty_out).expect("read pty");
    assert!(pty_out.contains("40 120"), "expected PTY winsize 40 120 in {pty_out:?}");
    assert!(pty_out.contains("PTY_OK"), "expected PTY_OK in {pty_out:?}");

    // 7. Native remote project_files & grep
    let files = mgr.project_files(&dir_remote, vec![], 100).expect("project_files");
    assert!(files.iter().any(|f| f == "hello.txt"));
    let matches = mgr.grep(&dir_remote, "romacs remote".into(), false, 10).expect("grep");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].line, 1);

    // 8. Push invalidation via external modification on disk
    fs::write(root.join("hello.txt"), b"externally updated content!\n").expect("external write");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let s = mgr.stat(&file_remote, false).expect("stat").expect("exists");
        if s.size == 28 {
            break;
        }
        assert!(Instant::now() < deadline, "inotify push invalidation did not arrive in time");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn python3_fallback_agent_speaks_identical_protocol() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(root.join("sample.bin"), (0u8..=255).collect::<Vec<_>>()).expect("write bin");

    let mut child = Command::new("python3")
        .args(["-u", "-c", FALLBACK_PYTHON_AGENT])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn python3");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");

    let conn = RemoteConn::from_streams(
        "py3-test".into(),
        "py3".into(),
        stdout,
        stdin,
        Duration::from_secs(5),
        Arc::new(|_| {}),
        None,
    )
    .expect("handshake with python3 agent");
    assert_eq!(conn.hello.backend, "python3-fallback");

    // Binary file integrity through JSON+base64+zlib codec
    let resp = conn
        .call(Request::ReadFile {
            path: root.join("sample.bin").to_string_lossy().into_owned(),
            offset: 0,
            max_bytes: None,
            if_hash_differs: None,
        })
        .expect("read bin");
    match resp {
        Response::FileData { data, total_size, .. } => {
            assert_eq!(total_size, 256);
            assert_eq!(data, (0u8..=255).collect::<Vec<_>>());
        }
        other => panic!("unexpected response: {other:?}"),
    }

    // Exec via python3 agent
    let exec = conn
        .call(Request::Exec {
            program: "echo".into(),
            args: vec!["py3-ok".into()],
            cwd: root.to_string_lossy().into_owned(),
            env: vec![],
            stdin: None,
            capture_stdout: true,
            capture_stderr: true,
        })
        .expect("exec");
    match exec {
        Response::Exec(res) => {
            assert_eq!(res.exit_code, Some(0));
            assert_eq!(res.stdout, b"py3-ok\n");
        }
        other => panic!("unexpected exec: {other:?}"),
    }

    conn.close();
    let _ = child.kill();
    let _ = child.wait();
}

//! A keeper that does not answer stops no session: every wait of the
//! client ends at its stop probe within a slice, and a link a stopped wait
//! broke serves no reply meant for the request it broke.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use romacs_keeper::proto::{self, kind};
use romacs_keeper::client::WaitError;
use romacs_keeper::Client;
use romacs_record::{Decoder, Hello, Writer};

/// Well under the ten seconds a wait would otherwise last.
const PROMPT: Duration = Duration::from_millis(250);

/// A probe that says stop once AFTER has passed.
fn stop_after(after: Duration) -> impl FnMut() -> bool + Send + 'static {
    let started = Instant::now();
    move || started.elapsed() >= after
}

fn socket(name: &str) -> (PathBuf, UnixListener) {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    let path = base.join(format!("rk-stalled-{name}-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    (path, listener)
}

fn hello(socket: &mut UnixStream) {
    let mut wire = Vec::new();
    Hello { epoch: 7, pid: 4242, classes: vec![proto::class()] }.record().encode_into(&mut wire);
    socket.write_all(&wire).unwrap();
}

/// Read until COUNT records came: the session's hello and its requests.
fn records(socket: &mut UnixStream, count: usize) {
    let (mut decoder, mut seen, mut buffer) = (Decoder::default(), 0, [0u8; 4096]);
    while seen < count {
        let read = socket.read(&mut buffer).unwrap();
        assert_ne!(read, 0, "the session hung up early");
        decoder.push(&buffer[..read]);
        while decoder.pop().unwrap().is_some() { seen += 1; }
    }
}

/// The reply to request SEQ that an `info` reads as keeper PID.
fn info_reply(seq: u64, pid: u32) -> Vec<u8> {
    let payload = Writer::default().u64(seq).u8(0).u32(pid).u64(0).u64(0).u64(0).finish();
    let mut wire = Vec::new();
    romacs_record::record::encode(1, proto::CLASS, kind::REPLY, &payload, &mut wire);
    wire
}

#[test]
fn a_handshake_nobody_answers_ends_at_the_probe() {
    let (path, _listener) = socket("handshake");
    let started = Instant::now();
    let refused = Client::connect_with(&path, vec![proto::class()], &mut stop_after(Duration::from_millis(50)));
    assert_eq!(refused.err(), Some(WaitError::Interrupted));
    assert!(started.elapsed() < PROMPT, "stopped after {:?}", started.elapsed());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_typed_request_nobody_answers_ends_at_the_probe() {
    let (path, listener) = socket("typed");
    let keeper = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        hello(&mut conn);
        records(&mut conn, 2);
        conn
    });
    let mut client = Client::attach(&path).unwrap();
    let started = Instant::now();
    let listed = client.interruptible(Box::new(stop_after(Duration::from_millis(50))), romacs_keeper::client::PATIENCE, Client::list);
    assert_eq!(listed.err(), Some(WaitError::Interrupted));
    assert!(started.elapsed() < PROMPT, "stopped after {:?}", started.elapsed());
    drop(keeper.join().unwrap());
    let _ = std::fs::remove_file(&path);
}

/// The reply to the stopped request comes late, on the old connection;
/// the session refuses to read on until it heals, and then reads only the
/// new connection's answer.
#[test]
fn a_stopped_request_breaks_the_link_until_it_heals() {
    let (path, listener) = socket("heal");
    let (stopped_tx, stopped_rx) = mpsc::channel::<()>();
    let keeper = std::thread::spawn(move || {
        let (mut first, _) = listener.accept().unwrap();
        hello(&mut first);
        records(&mut first, 2);
        stopped_rx.recv().unwrap();
        let _ = first.write_all(&info_reply(1, 1));
        let (mut second, _) = listener.accept().unwrap();
        hello(&mut second);
        records(&mut second, 2);
        second.write_all(&info_reply(1, 2)).unwrap();
        (first, second)
    });
    let mut client = Client::attach(&path).unwrap();
    let started = Instant::now();
    let stopped = client.request_with(kind::INFO, &[], &[], &mut stop_after(Duration::from_millis(50)));
    assert_eq!(stopped.err(), Some(WaitError::Interrupted));
    assert!(started.elapsed() < PROMPT, "stopped after {:?}", started.elapsed());
    stopped_tx.send(()).unwrap();
    assert!(client.broken().is_some());
    let refused = client.info().unwrap_err();
    assert!(refused.contains("heal it first"), "{refused}");
    client.heal().unwrap();
    assert_eq!(client.broken(), None);
    assert_eq!(client.info().unwrap().pid, 2, "the answer comes from the new connection");
    drop(keeper.join().unwrap());
    let _ = std::fs::remove_file(&path);
}

/// An exec's notice, then no keeper answers the reconnect: within a call
/// given a brief budget, the reconnect's tries share that budget, and the
/// link is left broken for the next call to heal.
#[test]
fn a_reconnect_after_an_exec_keeps_the_calls_budget_and_breaks_the_link() {
    let (path, listener) = socket("exec");
    let keeper = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        hello(&mut conn);
        records(&mut conn, 1);
        let mut wire = Vec::new();
        romacs_record::record::encode(1, proto::CLASS, kind::EVENT, &Writer::default().u8(1).finish(), &mut wire);
        conn.write_all(&wire).unwrap();
        (conn, listener)
    });
    let mut client = Client::attach(&path).unwrap();
    let held = keeper.join().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let started = Instant::now();
    let drained = client.interruptible(Box::new(|| false), Duration::from_millis(25), |client| {
        let events = client.pump()?;
        assert_eq!(events, vec![romacs_keeper::Event::Exec]);
        client.reconnect()
    });
    assert!(matches!(drained, Err(WaitError::Failed(_))), "{drained:?}");
    assert!(started.elapsed() < Duration::from_millis(100), "a 25 ms budget took {:?}", started.elapsed());
    assert!(client.broken().is_some(), "a keeper not found again leaves the link broken");
    let (_, listener) = &held;
    listener.set_nonblocking(true).unwrap();
    assert_eq!(std::iter::from_fn(|| listener.accept().ok()).count(), 1, "one try, none past the budget");
    let _ = std::fs::remove_file(&path);
}

/// When the first reconnect attempt fails immediately and `pause` sleeps straight
/// to the deadline, the post-sleep check stops before dialing a second time.
#[test]
fn a_reconnect_whose_pause_reaches_the_deadline_dials_once() {
    let (path, listener) = socket("pause-deadline");
    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = std::sync::Arc::clone(&attempts);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = std::sync::Arc::clone(&stop);
    let keeper = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        hello(&mut conn);
        records(&mut conn, 1);
        let mut wire = Vec::new();
        romacs_record::record::encode(1, proto::CLASS, kind::EVENT, &Writer::default().u8(1).finish(), &mut wire);
        conn.write_all(&wire).unwrap();
        listener.set_nonblocking(true).unwrap();
        while !done.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok((peer, _)) = listener.accept() {
                seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                drop(peer);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(conn);
    });
    let mut client = Client::attach(&path).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    // 3 ms budget: first attempt gets immediate EOF, then pause sleeps to 3 ms
    // and must NOT dial a second time.
    let res = client.interruptible(Box::new(|| false), Duration::from_millis(3), |client| {
        let _ = client.pump()?;
        client.reconnect()
    });
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    keeper.join().unwrap();
    assert!(matches!(res, Err(WaitError::Failed(_))), "{res:?}");
    assert_eq!(attempts.load(std::sync::atomic::Ordering::Relaxed), 1, "pause past deadline must not dial again");
    let _ = std::fs::remove_file(&path);
}

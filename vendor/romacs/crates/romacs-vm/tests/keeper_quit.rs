//! A keeper that does not answer stops no command: C-g ends any wait on
//! it, as it ends every other wait of a busy evaluator (`quit_async.rs`),
//! and leaves the session attached with what it holds.
use romacs_keeper::proto::{kind, Row};
use romacs_keeper::spawn::Status;
use romacs_record::{Decoder, Handle, Record, Writer};
use romacs_vm::{QuitSignal, Vm};
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How soon after the press the wait must have ended.
const PROMPT: Duration = Duration::from_millis(250);

fn busy_vm() -> (Vm, Arc<QuitSignal>) {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    let signal = Arc::new(QuitSignal::new());
    vm.share_quit_signal(signal.clone());
    vm.enter_busy();
    (vm, signal)
}

fn eval(vm: &mut Vm, source: &str) -> String {
    match vm.eval_source(source) {
        Ok(value) => value.display().unwrap_or_else(|e| format!("ERROR {e}")),
        Err(e) => format!("ERROR {e}"),
    }
}

/// SOURCE's printed value, C-g pressed 200 ms into it; asserts that the
/// evaluation ended within `PROMPT` of the press.
fn quit_into(vm: &mut Vm, signal: &Arc<QuitSignal>, source: &str) -> String {
    let signal = signal.clone();
    let presser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        assert!(signal.interrupt(), "a busy evaluator takes the press");
        Instant::now()
    });
    let value = eval(vm, source);
    let ended = Instant::now();
    let latency = ended.saturating_duration_since(presser.join().unwrap());
    assert!(latency < PROMPT, "{source}: ended {latency:?} after C-g");
    value
}

fn socket(name: &str) -> (PathBuf, UnixListener) {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    let path = base.join(format!("vm-keeper-quit-{name}-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    (path, listener)
}

/// A keeper that greets as pid 4242 and then answers nothing.
fn greet_then_stall(conn: &mut UnixStream) {
    let mut wire = Vec::new();
    let hello = romacs_record::Hello { epoch: 7, pid: 4242, classes: vec![romacs_keeper::proto::class()] };
    hello.record().encode_into(&mut wire);
    conn.write_all(&wire).unwrap();
    let mut buffer = [0u8; 4096];
    while conn.read(&mut buffer).is_ok_and(|read| read > 0) {}
}

#[test]
fn a_keeper_that_never_greets_is_quit() {
    let (path, _listener) = socket("greet");
    let (mut vm, signal) = busy_vm();
    let form = format!("(condition-case nil (romacs--keeper-call 'attach {:?}) (quit 'quit))", path.display().to_string());
    assert_eq!(quit_into(&mut vm, &signal, &form), "quit");
    assert_eq!(eval(&mut vm, "(romacs--keeper-call 'attached)"), "nil");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_keeper_that_stops_answering_is_quit_and_the_session_stays_attached() {
    let (path, listener) = socket("silent");
    let keeper = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        greet_then_stall(&mut conn);
        listener
    });
    let (mut vm, signal) = busy_vm();
    let attach = format!("(plist-get (romacs--keeper-call 'attach {:?}) :pid)", path.display().to_string());
    assert_eq!(eval(&mut vm, &attach), "4242");
    assert_eq!(quit_into(&mut vm, &signal, "(condition-case nil (romacs--keeper-call 'list) (quit 'quit))"), "quit");
    assert_eq!(eval(&mut vm, "(romacs--keeper-call 'attached)"), "4242", "the link and its descriptors stay");
    // Still listening, accepting nothing: a timer's drain of events tries
    // to heal the link once, briefly, and fails as an error.
    let _listener = keeper.join().unwrap();
    let started = Instant::now();
    assert_eq!(eval(&mut vm, "(condition-case nil (romacs--keeper-call 'events) (error 'failed))"), "failed");
    assert!(started.elapsed() < PROMPT, "events waited {:?}", started.elapsed());
    let _ = std::fs::remove_file(&path);
}

/// A listing given a timeout waits on a silent keeper that long, no longer.
#[test]
fn a_list_given_a_timeout_ends_at_it() {
    let (path, listener) = socket("timeout");
    let keeper = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        greet_then_stall(&mut conn);
    });
    let (mut vm, _signal) = busy_vm();
    assert_eq!(eval(&mut vm, &format!("(plist-get (romacs--keeper-call 'attach {:?}) :pid)", path.display().to_string())), "4242");
    let started = Instant::now();
    assert_eq!(eval(&mut vm, "(condition-case nil (romacs--keeper-call 'list 0.1) (error 'failed))"), "failed");
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(100) && took < Duration::from_millis(100) + PROMPT, "took {took:?}");
    drop(vm);
    keeper.join().unwrap();
    let _ = std::fs::remove_file(&path);
}

/// One connection of a scripted keeper: it greets, then answers what the
/// test says to.
struct Scripted(UnixStream, Decoder);

impl Scripted {
    fn accept(listener: &UnixListener) -> Self { Self::accept_as(listener, 7) }

    /// The next connection, greeted by the keeper of incarnation EPOCH.
    fn accept_as(listener: &UnixListener, epoch: u64) -> Self {
        let (mut conn, _) = listener.accept().unwrap();
        let mut wire = Vec::new();
        romacs_record::Hello { epoch, pid: 4242, classes: vec![romacs_keeper::proto::class()] }.record().encode_into(&mut wire);
        conn.write_all(&wire).unwrap();
        let mut scripted = Self(conn, Decoder::default());
        scripted.next();
        scripted
    }

    /// The session's next record, or None once it hung up.
    fn next(&mut self) -> Option<Record> {
        let mut buffer = [0u8; 4096];
        loop {
            if let Some(record) = self.1.pop().unwrap() { return Some(record); }
            match self.0.read(&mut buffer) {
                Ok(0) | Err(_) => return None,
                Ok(read) => self.1.push(&buffer[..read]),
            }
        }
    }

    /// Answer the next request, of kind KIND, with BODY and FDS.
    fn answer(&mut self, request: u16, body: &Writer, fds: &[std::os::fd::BorrowedFd<'_>]) {
        let record = self.next().unwrap();
        assert_eq!(record.kind, request);
        let payload = [Writer::default().u64(record.seq).u8(0).finish(), body.0.clone()].concat();
        let mut wire = Vec::new();
        romacs_record::record::encode(1, romacs_keeper::proto::CLASS, kind::REPLY, &payload, &mut wire);
        romacs_record::channel::send_all(&self.0, &wire, fds).unwrap();
    }

    /// Tell the session BODY unasked.
    fn tell(&mut self, body: &[u8]) {
        let mut wire = Vec::new();
        romacs_record::record::encode(1, romacs_keeper::proto::CLASS, kind::EVENT, body, &mut wire);
        self.0.write_all(&wire).unwrap();
    }

    /// Read on until the session hangs up.
    fn drain(&mut self) { while self.next().is_some() {} }
}

fn row(handle: u64, owner: u32, open: u64, status: Status) -> Writer {
    Row { handle: Handle::from_raw(handle).unwrap(), tag: "terminal".into(), version: 1, metadata: Vec::new(), kept: false, deadline: 0,
          pid: 1234, status, owner, owner_alive: true, open }.write(Writer::default())
}

/// A list reply of ROWS.
fn rows(rows: Vec<Writer>) -> Writer {
    let count = u32::try_from(rows.len()).unwrap();
    Writer([Writer::default().u32(count).finish()].into_iter().chain(rows.into_iter().map(Writer::finish)).collect::<Vec<_>>().concat())
}

/// A slot close quit before its reply, and a child's end the keeper told
/// only the broken connection: once the link heals, the session holds no
/// descriptor the keeper closed or another session took, and the end is
/// still an event.
#[test]
fn a_healed_link_catches_up_with_the_keepers_rows() {
    let (path, listener) = socket("heal");
    let me = std::process::id();
    let keeper = std::thread::spawn(move || {
        let (ours, theirs) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        let mut first = Scripted::accept(&listener);
        first.answer(kind::CLAIM, &row(5, me, 0b11, Status::Running), &[ours.0.as_fd(), ours.1.as_fd()]);
        first.answer(kind::CLAIM, &row(6, me, 0b1, Status::Running), &[theirs.0.as_fd()]);
        while first.next().is_some() {}
        let mut second = Scripted::accept(&listener);
        let list = rows(vec![row(5, me, 0b01, Status::Exited(3)), row(6, 0, 0b1, Status::Running)]);
        second.answer(kind::LIST, &list, &[]);
        while second.next().is_some() {}
        (ours, theirs)
    });
    let (mut vm, signal) = busy_vm();
    eval(&mut vm, &format!("(romacs--keeper-call 'attach {:?})", path.display().to_string()));
    assert!(eval(&mut vm, "(romacs--keeper-call 'claim 5 nil)").contains(":handle 5"));
    assert!(eval(&mut vm, "(romacs--keeper-call 'claim 6 nil)").contains(":handle 6"));
    assert_eq!(quit_into(&mut vm, &signal, "(condition-case nil (romacs--keeper-call 'close-slot 5 1) (quit 'quit))"), "quit");
    let events = eval(&mut vm, "(romacs--keeper-call 'events)");
    assert!(events.contains(":handle 5") && events.contains("(exited 3)"), "{events}");
    let read = |vm: &mut Vm, handle: u8, slot: u8| eval(vm, &format!("(condition-case e (romacs--keeper-call 'read {handle} {slot} 10 0) (error 'none))"));
    assert_eq!(read(&mut vm, 5, 0), "t", "slot 0 is still held, and nothing waits in it");
    assert_eq!(read(&mut vm, 5, 1), "none", "the slot the keeper closed is let go");
    assert_eq!(read(&mut vm, 6, 0), "none", "a handle another session owns now is let go");
    drop(vm);
    drop(keeper.join().unwrap());
    let _ = std::fs::remove_file(&path);
}

/// A child's end told with the keeper's exec survives a reconnect that
/// meets another keeper, and is told once: no later heal tells it again.
#[test]
fn an_end_is_told_once_across_a_failed_reconnect_and_heals() {
    let (path, listener) = socket("told");
    let me = std::process::id();
    let keeper = std::thread::spawn(move || {
        let ours = UnixStream::pair().unwrap();
        let mut first = Scripted::accept(&listener);
        first.answer(kind::CLAIM, &row(5, me, 0b1, Status::Running), &[ours.0.as_fd()]);
        first.tell(&[vec![0], row(5, me, 0b1, Status::Exited(3)).finish()].concat());
        first.tell(&[1]);
        Scripted::accept_as(&listener, 8).drain();
        first.drain();
        let mut healed = Scripted::accept(&listener);
        healed.answer(kind::LIST, &rows(Vec::new()), &[]);
        healed.drain();
        let mut again = Scripted::accept(&listener);
        again.answer(kind::LIST, &rows(vec![row(5, me, 0b1, Status::Exited(3))]), &[]);
        again.drain();
        ours
    });
    let (mut vm, signal) = busy_vm();
    eval(&mut vm, &format!("(romacs--keeper-call 'attach {:?})", path.display().to_string()));
    assert!(eval(&mut vm, "(romacs--keeper-call 'claim 5 nil)").contains(":handle 5"));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(eval(&mut vm, "(condition-case nil (romacs--keeper-call 'events) (error 'failed))"), "failed");
    let events = eval(&mut vm, "(romacs--keeper-call 'events)");
    assert!(events.contains(":handle 5") && events.contains("(exited 3)") && !events.contains("exec"), "{events}");
    assert_eq!(quit_into(&mut vm, &signal, "(condition-case nil (romacs--keeper-call 'info) (quit 'quit))"), "quit");
    assert_eq!(eval(&mut vm, "(romacs--keeper-call 'events)"), "nil", "a second heal tells no end again");
    drop(vm);
    drop(keeper.join().unwrap());
    let _ = std::fs::remove_file(&path);
}

/// A released handle claimed again is the same handle: its end, told
/// once, is not told again by a later heal.
#[test]
fn a_released_and_reclaimed_end_is_not_told_again() {
    let (path, listener) = socket("reclaim");
    let me = std::process::id();
    let keeper = std::thread::spawn(move || {
        let ours = UnixStream::pair().unwrap();
        let mut first = Scripted::accept(&listener);
        first.answer(kind::CLAIM, &row(5, me, 0b1, Status::Running), &[ours.0.as_fd()]);
        first.tell(&[vec![0], row(5, me, 0b1, Status::Exited(3)).finish()].concat());
        first.answer(kind::RELEASE, &Writer::default(), &[]);
        first.answer(kind::CLAIM, &row(5, me, 0b1, Status::Exited(3)), &[ours.0.as_fd()]);
        first.drain();
        let mut healed = Scripted::accept(&listener);
        healed.answer(kind::LIST, &rows(vec![row(5, me, 0b1, Status::Exited(3))]), &[]);
        healed.drain();
        ours
    });
    let (mut vm, signal) = busy_vm();
    eval(&mut vm, &format!("(romacs--keeper-call 'attach {:?})", path.display().to_string()));
    assert!(eval(&mut vm, "(romacs--keeper-call 'claim 5 nil)").contains(":handle 5"));
    std::thread::sleep(Duration::from_millis(100));
    assert!(eval(&mut vm, "(romacs--keeper-call 'events)").contains("(exited 3)"));
    assert_eq!(eval(&mut vm, "(romacs--keeper-call 'release 5)"), "nil");
    assert!(eval(&mut vm, "(romacs--keeper-call 'claim 5 nil)").contains(":handle 5"));
    assert_eq!(quit_into(&mut vm, &signal, "(condition-case nil (romacs--keeper-call 'info) (quit 'quit))"), "quit");
    assert_eq!(eval(&mut vm, "(romacs--keeper-call 'events)"), "nil", "the heal tells no end again");
    drop(vm);
    drop(keeper.join().unwrap());
    let _ = std::fs::remove_file(&path);
}

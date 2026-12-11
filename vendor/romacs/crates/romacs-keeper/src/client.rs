//! A session's side of its keeper.
//!
//! Small, and never a stall: a request is written and its reply awaited in
//! slices of [`SLICE`], each ended early by the caller's stop probe (a
//! quit), the whole bounded by ten seconds. Events that arrive meanwhile
//! queue in [`Client::events`]. The socket is nonblocking and also a
//! descriptor for the session's wait loop: readable means [`Client::pump`]
//! has something.
//!
//! A wait that ends without its answer, stopped or failed, breaks the link:
//! a request may sit half sent, a reply half read, descriptors may have
//! come for a reply nobody takes. Nothing more is read from that socket.
//! Every request is refused until [`Client::heal`] links the session
//! again; the keeper knows the session by its pid, so its handles stay its
//! own. The broken request is never sent again: it may have been done.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use romacs_record::{channel, hello, Agreement, ClassRange, Decoder, Handle, Hello, Reader, Record, Writer};
use rustix::event::{PollFd, PollFlags, Timespec};

use crate::proto::{self, kind, Row};
use crate::spawn::Spec;

/// What the keeper says unasked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A handle's child changed state.
    Status(Row),
    /// The keeper is replacing itself; [`Client::reconnect`] finds it again.
    Exec,
}

/// Why a wait for the keeper ended without its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitError {
    /// The caller's stop probe said to stop: a quit.
    Interrupted,
    /// Anything else, in words.
    Failed(String),
}

impl fmt::Display for WaitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interrupted => f.write_str("the wait for the keeper was interrupted"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl From<String> for WaitError {
    fn from(message: String) -> Self { Self::Failed(message) }
}

impl From<romacs_record::Error> for WaitError {
    fn from(error: romacs_record::Error) -> Self { Self::Failed(error.to_string()) }
}

impl From<WaitError> for String {
    fn from(error: WaitError) -> Self { error.to_string() }
}

/// A reply's body, and the descriptors that came with it.
type Reply = (Vec<u8>, Vec<OwnedFd>);

/// A stop probe, asked between the slices of a wait: true to stop.
pub type Stop = Box<dyn FnMut() -> bool + Send>;

pub struct Client {
    socket: UnixStream,
    decoder: Decoder,
    fds: VecDeque<OwnedFd>,
    seq: u64,
    path: PathBuf,
    /// The probe [`Client::interruptible`] lends the calls it runs.
    stop: Option<Stop>,
    /// Whether a probe stopped a wait since [`Client::interruptible`] began.
    stopped: bool,
    /// When every wait of the call [`Client::interruptible`] runs is over.
    limit: Option<Instant>,
    /// Why the link broke, while it is broken.
    broken: Option<String>,
    /// What the keeper said of itself: its pid and its incarnation.
    pub keeper: Hello,
    /// How each class this session speaks fares with this keeper.
    pub classes: Vec<(ClassRange, Agreement)>,
    pub events: VecDeque<Event>,
}

/// What a keeper answers to [`Client::info`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub pid: u32,
    pub executable: u64,
    pub idle_ms: u64,
    pub handles: u64,
}

/// How long a request waits for its reply, whatever its probe says.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// The longest one poll of the socket waits before the probe is asked again.
pub const SLICE: Duration = Duration::from_millis(25);

/// Between two tries to reach a keeper that is not listening yet.
const RETRY: Duration = Duration::from_millis(5);

fn timespec(wait: Duration) -> Timespec {
    Timespec { tv_sec: 0, tv_nsec: i64::from(wait.min(SLICE).subsec_nanos()) }
}

/// Wait until SOCKET is ready for EVENTS: in slices, asking STOP before
/// each, until DEADLINE. SILENT names who did not answer.
fn ready(socket: &UnixStream, events: PollFlags, deadline: Instant, stop: &mut dyn FnMut() -> bool, silent: &dyn Fn() -> String)
         -> Result<(), WaitError> {
    loop {
        if stop() { return Err(WaitError::Interrupted); }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { return Err(WaitError::Failed(silent())); }
        match rustix::event::poll(&mut [PollFd::new(socket, events)], Some(&timespec(left))) {
            Ok(0) | Err(rustix::io::Errno::INTR) => {}
            Ok(_) => return Ok(()),
            Err(error) => return Err(WaitError::Failed(error.to_string())),
        }
    }
}

/// Wait RETRY before trying again, unless STOP says to stop or DEADLINE
/// has passed, when FAILURE is the answer.
fn pause(deadline: Instant, stop: &mut dyn FnMut() -> bool, failure: WaitError) -> Result<(), WaitError> {
    if stop() { return Err(WaitError::Interrupted); }
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() { return Err(failure); }
    std::thread::sleep(RETRY.min(left));
    // No try starts once the deadline is past.
    if Instant::now() >= deadline { return Err(failure); }
    Ok(())
}

/// A nonblocking connection to the listener at PATH, retried while its
/// backlog is full.
fn dial(path: &Path, deadline: Instant, stop: &mut dyn FnMut() -> bool) -> Result<UnixStream, WaitError> {
    loop {
        match crate::address::connect_nonblocking(path) {
            Ok(socket) => return Ok(socket),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => pause(deadline, stop, WaitError::Failed(format!("no keeper answers: {e}")))?,
            Err(e) => return Err(WaitError::Failed(format!("no keeper answers: {e}"))),
        }
    }
}

impl Client {
    /// Attach to the keeper listening at PATH, speaking CLASSES.
    ///
    /// # Errors
    /// As [`Self::connect_with`].
    pub fn connect(path: &Path, classes: Vec<ClassRange>) -> Result<Self, String> {
        Self::connect_with(path, classes, &mut || false).map_err(String::from)
    }

    /// Attach to the keeper listening at PATH, speaking CLASSES, the
    /// handshake's waits stopped by STOP.
    ///
    /// # Errors
    /// Stopped; no keeper there or none answering; a keeper of another
    /// framing, with both hashes; or no keeper-class version in common, by name.
    pub fn connect_with(path: &Path, classes: Vec<ClassRange>, stop: &mut dyn FnMut() -> bool) -> Result<Self, WaitError> {
        Self::open(path, classes, Instant::now() + PATIENCE, stop)
    }

    /// [`Self::connect_with`], the handshake over by DEADLINE.
    fn open(path: &Path, classes: Vec<ClassRange>, deadline: Instant, stop: &mut dyn FnMut() -> bool) -> Result<Self, WaitError> {
        let socket = dial(path, deadline, stop)?;
        let mut client = Self { socket, decoder: Decoder::default(), fds: VecDeque::new(), seq: 0, path: path.into(), stop: None,
                                stopped: false, limit: None, broken: None, keeper: Hello { epoch: 0, pid: 0, classes: Vec::new() },
                                classes: Vec::new(), events: VecDeque::new() };
        let mut wire = Vec::new();
        Hello { epoch: 0, pid: std::process::id(), classes: classes.clone() }.record().encode_into(&mut wire);
        client.send_by(&wire, &[], deadline, stop)?;
        let first = client.record_by(deadline, stop)?;
        client.keeper = Hello::read(&first).map_err(|e| WaitError::Failed(format!("the keeper's greeting: {e}")))?;
        client.classes = classes.into_iter().map(|ours| { let agreed = hello::agree(&ours, &client.keeper.classes); (ours, agreed) }).collect();
        client.version(proto::CLASS)?;
        Ok(client)
    }

    /// Attach speaking this build's keeper class.
    ///
    /// # Errors
    /// As [`Self::connect`].
    pub fn attach(path: &Path) -> Result<Self, String> { Self::connect(path, vec![proto::class()]) }

    /// Where the keeper listens.
    #[must_use]
    pub fn path(&self) -> &Path { &self.path }

    /// Why the link broke, while it is broken ([`Self::heal`]).
    #[must_use]
    pub fn broken(&self) -> Option<&str> { self.broken.as_deref() }

    /// The version of class ID agreed with this keeper.
    ///
    /// # Errors
    /// Why there is none, naming the class.
    pub fn version(&self, id: u16) -> Result<u16, String> {
        self.classes.iter().find(|(ours, _)| ours.id == id).ok_or_else(|| format!("this session does not speak class {id}"))?.1.version()
    }

    fn gone(&self) -> String { format!("the keeper (pid {}) of this session is gone", self.keeper.pid) }

    fn silent(&self) -> impl Fn() -> String {
        let (pid, path) = (self.keeper.pid, self.path.clone());
        move || if pid == 0 { format!("no keeper answers at {}", path.display()) } else { format!("the keeper (pid {pid}) did not answer") }
    }

    /// The next record, if one has come.
    fn take(&mut self) -> Result<Option<Record>, String> {
        let mut buffer = [0u8; 16384];
        loop {
            if let Some(record) = self.decoder.pop().map_err(|e| e.to_string())? { return Ok(Some(record)); }
            let mut fds = Vec::new();
            match channel::receive(&self.socket, &mut buffer, &mut fds) {
                Ok(0) => return Err(self.gone()),
                Ok(count) => { self.decoder.push(&buffer[..count]); self.fds.extend(fds); }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(_) => return Err(self.gone()),
            }
        }
    }

    /// The next record, waiting for it until DEADLINE unless STOP says stop.
    fn record_by(&mut self, deadline: Instant, stop: &mut dyn FnMut() -> bool) -> Result<Record, WaitError> {
        loop {
            if let Some(record) = self.take()? { return Ok(record); }
            ready(&self.socket, PollFlags::IN, deadline, stop, &self.silent())?;
        }
    }

    /// Send all of BYTES, FDS with the first of them, waiting for room until
    /// DEADLINE unless STOP says stop.
    fn send_by(&mut self, mut bytes: &[u8], mut fds: &[BorrowedFd<'_>], deadline: Instant, stop: &mut dyn FnMut() -> bool) -> Result<(), WaitError> {
        while !bytes.is_empty() {
            match channel::send(&self.socket, bytes, fds) {
                Ok(0) => return Err(WaitError::Failed(self.gone())),
                Ok(sent) => (bytes, fds) = (&bytes[sent..], &[]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => ready(&self.socket, PollFlags::OUT, deadline, stop, &self.silent())?,
                Err(_) => return Err(WaitError::Failed(self.gone())),
            }
        }
        Ok(())
    }

    fn event(&mut self, record: &Record) -> Result<(), String> {
        let mut r = Reader(&record.payload);
        let event = match r.u8().map_err(|e| e.to_string())? {
            0 => Event::Status(Row::read(&mut r).map_err(|e| e.to_string())?),
            _ => Event::Exec,
        };
        self.events.push_back(event);
        Ok(())
    }

    /// Run OP with STOP lent to every wait it makes, all of them over
    /// WITHIN from now. A stopped wait is [`WaitError::Interrupted`], and
    /// leaves the link broken.
    ///
    /// # Errors
    /// Stopped, or OP's own failure.
    pub fn interruptible<T>(&mut self, stop: Stop, within: Duration, op: impl FnOnce(&mut Self) -> Result<T, String>) -> Result<T, WaitError> {
        (self.stop, self.stopped, self.limit) = (Some(stop), false, Some(Instant::now() + within));
        let result = op(self);
        (self.stop, self.limit) = (None, None);
        result.map_err(|e| if self.stopped { WaitError::Interrupted } else { WaitError::Failed(e) })
    }

    /// When a wait that starts now is over: [`PATIENCE`] from now, or the
    /// end of the call [`Self::interruptible`] runs, whichever is sooner.
    fn deadline(&self) -> Instant {
        let patient = Instant::now() + PATIENCE;
        self.limit.map_or(patient, |limit| limit.min(patient))
    }

    /// CALL with the probe [`Self::interruptible`] lent, or one that never stops.
    fn probed<T>(&mut self, call: impl FnOnce(&mut Self, &mut dyn FnMut() -> bool) -> Result<T, WaitError>) -> Result<T, String> {
        let mut probe = self.stop.take();
        let result = call(self, &mut || probe.as_mut().is_some_and(|stop| stop()));
        self.stop = probe;
        self.stopped |= result.as_ref().is_err_and(|e| *e == WaitError::Interrupted);
        result.map_err(String::from)
    }

    /// Send a request and await its reply's body and descriptors.
    ///
    /// # Errors
    /// As [`Self::request_with`].
    pub fn request(&mut self, kind: u16, payload: &[u8], fds: &[BorrowedFd<'_>]) -> Result<(Vec<u8>, Vec<OwnedFd>), String> {
        self.probed(|client, stop| client.request_with(kind, payload, fds, stop))
    }

    /// Send a request and await its reply's body and descriptors, the
    /// waits stopped by STOP. A wait that ends without the reply breaks the
    /// link ([`Self::heal`]).
    ///
    /// # Errors
    /// Stopped; the keeper's refusal, in its words; its silence or death,
    /// by pid; or the link broken before.
    pub fn request_with(&mut self, kind: u16, payload: &[u8], fds: &[BorrowedFd<'_>], stop: &mut dyn FnMut() -> bool)
                        -> Result<(Vec<u8>, Vec<OwnedFd>), WaitError> {
        if let Some(why) = &self.broken {
            return Err(WaitError::Failed(format!("the link to the keeper (pid {}) broke ({why}); heal it first", self.keeper.pid)));
        }
        self.seq += 1;
        let mut wire = Vec::new();
        romacs_record::record::encode(self.seq, proto::CLASS, kind, payload, &mut wire);
        match self.exchange(&wire, fds, self.deadline(), stop) {
            Ok(answer) => answer.map_err(WaitError::Failed),
            Err(error) => Err(self.break_link(error)),
        }
    }

    /// Send WIRE and await its reply: the keeper's answer or refusal, or
    /// why none came.
    fn exchange(&mut self, wire: &[u8], fds: &[BorrowedFd<'_>], deadline: Instant, stop: &mut dyn FnMut() -> bool)
                -> Result<Result<Reply, String>, WaitError> {
        self.send_by(wire, fds, deadline, stop)?;
        loop {
            let record = self.record_by(deadline, stop)?;
            if record.kind == kind::EVENT { self.event(&record)?; continue; }
            let mut r = Reader(&record.payload);
            let (seq, refused) = (r.u64()?, r.u8()? != 0);
            if seq != self.seq { continue; }
            if refused { return Ok(Err(r.str()?.into())); }
            return Ok(Ok((r.0.to_vec(), self.fds.drain(..).collect())));
        }
    }

    /// Stop reading the socket: what sits in it is no longer known. The
    /// keeper sees the end of this connection; the session stays attached.
    fn break_link(&mut self, error: WaitError) -> WaitError {
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
        (self.decoder, self.broken) = (Decoder::default(), Some(error.to_string()));
        self.fds.clear();
        error
    }

    /// Take what arrived unasked, without waiting.
    ///
    /// # Errors
    /// The keeper's death, by pid, or the link broken.
    pub fn pump(&mut self) -> Result<Vec<Event>, String> {
        if let Some(why) = &self.broken { return Err(format!("the link to the keeper (pid {}) broke ({why}); heal it first", self.keeper.pid)); }
        let result = loop {
            match self.take() {
                Ok(Some(record)) if record.kind == kind::EVENT => self.event(&record)?,
                Ok(Some(_)) => {}
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        // An exec's notice is the last thing an old keeper sends.
        if self.events.back() == Some(&Event::Exec) { return Ok(self.events.drain(..).collect()); }
        result.map(|()| self.events.drain(..).collect())
    }

    /// Become the connection FRESH, which must reach the same incarnation
    /// of the keeper, keeping the events not yet taken.
    fn adopt(&mut self, fresh: Self) -> Result<(), WaitError> {
        if fresh.keeper.epoch != self.keeper.epoch {
            return Err(WaitError::Failed(format!("another keeper (pid {}) answers where pid {} was: its handles are not this session's",
                                                 fresh.keeper.pid, self.keeper.pid)));
        }
        let events = std::mem::take(&mut self.events);
        *self = Self { events, stop: self.stop.take(), stopped: self.stopped, limit: self.limit, ..fresh };
        Ok(())
    }

    fn spoken(&self) -> Vec<ClassRange> { self.classes.iter().map(|(ours, _)| ours.clone()).collect() }

    /// Find the keeper again after its exec: the same incarnation, so every
    /// handle and every duplicate this session holds is still good.
    ///
    /// # Errors
    /// As [`Self::reconnect_with`].
    pub fn reconnect(&mut self) -> Result<(), String> { self.probed(Self::reconnect_with) }

    /// [`Self::reconnect`], trying until the keeper listens again, every
    /// try within one deadline, the waits stopped by STOP. Not found again,
    /// the link is broken ([`Self::heal`]).
    ///
    /// # Errors
    /// Stopped; no keeper answers, or another incarnation does.
    pub fn reconnect_with(&mut self, stop: &mut dyn FnMut() -> bool) -> Result<(), WaitError> {
        let found = self.find_again(self.deadline(), stop);
        found.and_then(|fresh| self.adopt(fresh)).map_err(|error| self.break_link(error))
    }

    /// A new connection to the keeper where it listens, tried until DEADLINE.
    fn find_again(&self, deadline: Instant, stop: &mut dyn FnMut() -> bool) -> Result<Self, WaitError> {
        loop {
            match Self::open(&self.path, self.spoken(), deadline, stop) {
                Ok(client) => return Ok(client),
                Err(WaitError::Failed(e)) => pause(deadline, stop, WaitError::Failed(e))?,
                Err(stopped) => return Err(stopped),
            }
        }
    }

    /// Link a broken session again with one try: the same keeper, a new
    /// connection. Nothing when the link is whole.
    ///
    /// # Errors
    /// As [`Self::heal_with`].
    pub fn heal(&mut self) -> Result<(), String> { self.probed(Self::heal_with) }

    /// [`Self::heal`], the waits stopped by STOP.
    ///
    /// # Errors
    /// Stopped; no keeper answers in time, or another incarnation does.
    pub fn heal_with(&mut self, stop: &mut dyn FnMut() -> bool) -> Result<(), WaitError> {
        if self.broken.is_none() { return Ok(()); }
        let fresh = Self::open(&self.path, self.spoken(), self.deadline(), stop)?;
        self.adopt(fresh)
    }

    fn handed(&mut self, kind: u16, payload: &[u8], fds: &[BorrowedFd<'_>]) -> Result<(Row, Vec<OwnedFd>), String> {
        let (body, fds) = self.request(kind, payload, fds)?;
        Ok((Row::read(&mut Reader(&body)).map_err(|e| e.to_string())?, fds))
    }

    fn head(tag: &str, version: u16, metadata: &[u8], kept: bool) -> Writer {
        Writer::default().str(tag).u16(version).bytes(metadata).u8(u8::from(kept))
    }

    /// Have the keeper spawn SPEC's child and keep its descriptors. Returns
    /// the handle's row and this session's duplicates.
    ///
    /// # Errors
    /// As [`Self::request`].
    pub fn spawn(&mut self, tag: &str, version: u16, metadata: &[u8], kept: bool, spec: &Spec) -> Result<(Row, Vec<OwnedFd>), String> {
        self.handed(kind::SPAWN, &spec.write(Self::head(tag, version, metadata, kept)).finish(), &[])
    }

    /// Give the keeper FDS to keep as a new handle with no child.
    ///
    /// # Errors
    /// As [`Self::request`].
    pub fn store(&mut self, tag: &str, version: u16, metadata: &[u8], kept: bool, fds: &[BorrowedFd<'_>]) -> Result<Row, String> {
        Ok(self.handed(kind::STORE, &Self::head(tag, version, metadata, kept).finish(), fds)?.0)
    }

    /// # Errors
    /// As [`Self::request`].
    pub fn list(&mut self) -> Result<Vec<Row>, String> {
        let (body, _) = self.request(kind::LIST, &[], &[])?;
        let mut r = Reader(&body);
        (0..r.u32().map_err(|e| e.to_string())?).map(|_| Row::read(&mut r).map_err(|e| e.to_string())).collect()
    }

    /// Become HANDLE's owner and be handed duplicates of its descriptors.
    /// SUPERSEDES is the pid of the session this one replaces, which the
    /// keeper kills first if it still lives, or 0.
    ///
    /// # Errors
    /// Another live session owns the handle, by pid; or as [`Self::request`].
    pub fn claim(&mut self, handle: Handle, supersedes: u32) -> Result<(Row, Vec<OwnedFd>), String> {
        self.handed(kind::CLAIM, &Writer::default().u64(handle.raw()).u32(supersedes).finish(), &[])
    }

    /// Whether the connected keeper negotiated support for [`Self::release`].
    #[must_use]
    pub fn supports_release(&self) -> bool {
        self.version(proto::CLASS).is_ok_and(|v| v >= proto::RELEASE_VERSION)
    }

    /// Relinquish this session's ownership of HANDLE without closing it.
    ///
    /// # Errors
    /// The keeper speaks protocol version 1 without release support, or as [`Self::request`].
    pub fn release(&mut self, handle: Handle) -> Result<(), String> {
        if !self.supports_release() {
            return Err("this keeper speaks protocol version 1 and does not support release; upgrade it first".into());
        }
        self.plain(kind::RELEASE, Writer::default().u64(handle.raw())).map(drop)
    }

    fn plain(&mut self, kind: u16, payload: Writer) -> Result<Vec<u8>, String> { Ok(self.request(kind, &payload.finish(), &[])?.0) }

    /// # Errors
    /// As [`Self::request`].
    pub fn close_slot(&mut self, handle: Handle, slot: u32) -> Result<(), String> {
        self.plain(kind::CLOSE_SLOT, Writer::default().u64(handle.raw()).u32(slot)).map(drop)
    }

    /// # Errors
    /// As [`Self::request`].
    pub fn close(&mut self, handle: Handle, signal: i32) -> Result<(), String> {
        self.plain(kind::CLOSE, Writer::default().u64(handle.raw()).u32(signal.cast_unsigned())).map(drop)
    }

    /// # Errors
    /// The child has exited, so the signal reaches nothing; or as [`Self::request`].
    pub fn signal(&mut self, handle: Handle, signal: i32, group: bool) -> Result<(), String> {
        self.plain(kind::SIGNAL, Writer::default().u64(handle.raw()).u32(signal.cast_unsigned()).u8(u8::from(group))).map(drop)
    }

    /// # Errors
    /// As [`Self::request`].
    pub fn set_metadata(&mut self, handle: Handle, metadata: &[u8]) -> Result<(), String> {
        self.plain(kind::SET, Writer::default().u64(handle.raw()).u8(0).bytes(metadata)).map(drop)
    }

    /// # Errors
    /// As [`Self::request`].
    pub fn set_kept(&mut self, handle: Handle, kept: bool) -> Result<(), String> {
        self.plain(kind::SET, Writer::default().u64(handle.raw()).u8(1).u8(u8::from(kept))).map(drop)
    }

    /// # Errors
    /// As [`Self::request`].
    pub fn set_deadline(&mut self, handle: Handle, unix_ms: u64) -> Result<(), String> {
        self.plain(kind::SET, Writer::default().u64(handle.raw()).u8(2).u64(unix_ms)).map(drop)
    }

    /// # Errors
    /// As [`Self::request`].
    pub fn configure(&mut self, idle_ms: u64) -> Result<(), String> { self.plain(kind::CONFIGURE, Writer::default().u64(idle_ms)).map(drop) }

    /// Detach by intent. With QUIT the keeper closes this session's handles
    /// that are not kept; without, they stay for a successor.
    ///
    /// # Errors
    /// As [`Self::request`].
    pub fn detach(&mut self, quit: bool) -> Result<(), String> { self.plain(kind::DETACH, Writer::default().u8(u8::from(quit))).map(drop) }

    /// # Errors
    /// As [`Self::request`].
    pub fn close_orphans(&mut self) -> Result<u32, String> {
        let body = self.plain(kind::CLOSE_ORPHANS, Writer::default())?;
        Reader(&body).u32().map_err(|e| e.to_string())
    }

    /// Have the keeper replace itself by the executable at PATH, then find
    /// it again.
    ///
    /// # Errors
    /// The new binary's refusal of the table, in which case nothing
    /// changed; or as [`Self::reconnect`].
    pub fn exec(&mut self, path: &Path) -> Result<(), String> {
        self.plain(kind::EXEC, Writer::default().bytes(path.as_os_str().as_encoded_bytes()))?;
        self.reconnect()
    }

    /// # Errors
    /// As [`Self::request`].
    pub fn shutdown(&mut self) -> Result<(), String> { self.plain(kind::SHUTDOWN, Writer::default()).map(drop) }

    /// # Errors
    /// As [`Self::request`].
    pub fn info(&mut self) -> Result<Info, String> {
        let body = self.plain(kind::INFO, Writer::default())?;
        let mut r = Reader(&body);
        let bad = |e: romacs_record::Error| e.to_string();
        Ok(Info { pid: r.u32().map_err(bad)?, executable: r.u64().map_err(bad)?, idle_ms: r.u64().map_err(bad)?, handles: r.u64().map_err(bad)? })
    }
}

impl AsFd for Client {
    fn as_fd(&self) -> BorrowedFd<'_> { self.socket.as_fd() }
}

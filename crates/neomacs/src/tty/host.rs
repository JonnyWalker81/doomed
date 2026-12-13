//! The VM's terminal host: its keyboard (`HostInput`), which reads and
//! parses the terminal's bytes and paints each frame the VM hands it, and
//! its layout (`LayoutHost`), the same engine in character cells, so the
//! VM measures and moves by what the screen shows.

use super::grid::Styles;
use super::input::{Input, Parser};
use super::paint::{Layer, paint};
use super::render::{Caps, Screen};
use super::term;
use romacs_layout::LayoutEngine;
use romacs_layout_input::{Columns, FrameSnapshot, MeasureInput, Measured, Query, Reply, TextView, WindowCtx};
use romacs_vm::{CommandEvent, HostEvent, HostFrame, HostInput, LayoutHost, WindowEnd};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::os::fd::RawFd;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// How long a lone ESC waits for the rest of an escape sequence.
const ESCAPE_WAIT: Duration = Duration::from_millis(25);
/// How long the keys typed after a lone ESC stay back once the ESC is
/// handed over.  They arrived later than `ESCAPE_WAIT' after it, and Lisp
/// that asks whether a key follows the ESC at once (evil's `evil-esc',
/// `sit-for' of `evil-esc-delay', 0.01 s) must not find them there just
/// because the evaluator was busy when they came.
const ESCAPE_HOLD: Duration = Duration::from_millis(30);

pub type Engine = Rc<RefCell<LayoutEngine>>;

/// The layout the VM measures with: the engine that paints.
pub struct Layout {
    pub engine: Engine,
}

impl LayoutHost for Layout {
    fn measure(&mut self, input: &MeasureInput, columns: &dyn Columns) -> Result<Measured, String> {
        self.engine.try_borrow_mut().map_err(|_| "the layout engine is painting".to_owned())?.measure(input, columns)
    }
    fn measure_band(&mut self, input: &MeasureInput, columns: &dyn Columns) -> Result<Vec<f32>, String> {
        self.engine.try_borrow_mut().map_err(|_| "the layout engine is painting".to_owned())?.measure_band(input, columns)
    }
    fn lay_out(&mut self, frame: &FrameSnapshot, columns: &dyn Columns) -> Result<Vec<WindowEnd>, String> {
        self.engine.try_borrow_mut().map_err(|_| "the layout engine is painting".to_owned())?.lay_out(frame, columns)
    }
    fn query(&mut self, view: &dyn TextView, ctx: &WindowCtx<'_>, columns: &dyn Columns, query: Query) -> Result<Reply, String> {
        self.engine.try_borrow_mut().map_err(|_| "the layout engine is painting".to_owned())?.query(view, ctx, columns, query)
    }
}

/// Timings the host keeps for its report (`NEOMACS_TTY_STATS`).
#[derive(Debug, Default)]
pub struct Stats {
    pub paints: u64,
    pub layout: Duration,
    pub render: Duration,
    pub bytes: u64,
    pub first_paint: Option<Instant>,
    /// The VM's loadup, and with it startup.el's `normal-top-level' (the
    /// init files, the startup hooks, the command line's files).
    pub booted: Option<Duration>,
    pub started: Option<Duration>,
    /// Keys handed to the VM, and for those a paint followed: the time
    /// from the hand-over to the paint's start (the command and the
    /// redisplay's Lisp and snapshot), and the snapshot's part of it.
    pub keys: u64,
    pub key_to_paint: Vec<Duration>,
    pub snapshot: Duration,
    /// When the last key was handed over, until a paint takes it.
    pub key_at: Option<Instant>,
}

/// The terminal's input, read by a thread of its own the moment it arrives
/// and stamped with that time: the evaluator may be busy for longer than
/// the gap between two keys, and when a key came is what tells a lone ESC
/// from the start of an escape sequence.
struct Keyboard {
    chunks: std::sync::Arc<std::sync::Mutex<VecDeque<(Instant, Vec<u8>)>>>,
    /// Readable while chunks wait: one byte a chunk.
    ready: RawFd,
}

impl Keyboard {
    fn start() -> Self {
        let mut fds = [0 as RawFd; 2];
        // A pipe the evaluator polls with its other descriptors.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            panic!("neomacs: no pipe for the keyboard thread");
        }
        for fd in fds {
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        unsafe { libc::fcntl(fds[0], libc::F_SETFL, libc::O_NONBLOCK) };
        let chunks = std::sync::Arc::new(std::sync::Mutex::new(VecDeque::new()));
        let (queue, notify) = (chunks.clone(), fds[1]);
        let _ = std::thread::Builder::new().name("neomacs-keyboard".into()).spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                // The terminal's raw mode reads without waiting: wait here.
                let mut fd = [libc::pollfd { fd: term::STDIN, events: libc::POLLIN, revents: 0 }];
                if unsafe { libc::poll(fd.as_mut_ptr(), 1, -1) } <= 0 { continue }
                let n = unsafe { libc::read(term::STDIN, buf.as_mut_ptr().cast(), buf.len()) };
                if n == 0 {
                    // The terminal hung up: the session ends, as SIGHUP ends it (term.rs).
                    term::leave();
                    term::settle_log();
                    std::process::exit(1);
                }
                if n < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted { continue }
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                queue.lock().unwrap_or_else(|e| e.into_inner()).push_back((Instant::now(), buf[..n as usize].to_vec()));
                unsafe { libc::write(notify, [b'k'].as_ptr().cast(), 1) };
            }
        });
        Keyboard { chunks, ready: fds[0] }
    }

    /// Every chunk read so far, oldest first.
    fn take(&mut self) -> Vec<(Instant, Vec<u8>)> {
        let mut drain = [0u8; 256];
        while unsafe { libc::read(self.ready, drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
        self.chunks.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect()
    }

    fn pending(&self) -> bool {
        !self.chunks.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }
}

/// The terminal as the VM's keyboard and screen.
pub struct Terminal {
    engine: Engine,
    parser: Parser,
    queue: VecDeque<HostEvent>,
    keyboard: Keyboard,
    /// When the bytes the parser still holds arrived.
    partial_at: Option<Instant>,
    /// Keys typed after a lone ESC that is still in `queue' or just left
    /// it: a run for each such ESC, each ending with the next one.
    held: VecDeque<Vec<HostEvent>>,
    /// When the ESC the first held run follows was handed over.
    escape_handed: Option<Instant>,
    wake: RawFd,
    processes: Vec<(RawFd, i16)>,
    screen: Screen,
    styles: Styles,
    caps: Caps,
    size: (u16, u16),
    presentation: u64,
    pub stats: Rc<RefCell<Stats>>,
}

impl Terminal {
    pub fn new(engine: Engine, wake: RawFd, caps: Caps, size: (u16, u16), stats: Rc<RefCell<Stats>>) -> Self {
        Terminal { engine, parser: Parser::default(), queue: VecDeque::new(), keyboard: Keyboard::start(), partial_at: None, held: VecDeque::new(), escape_handed: None, wake, processes: vec![], screen: Screen::default(),
                   styles: Styles::default(), caps, size, presentation: 0, stats }
    }

    /// Read what the terminal and the wake pipe have now, without waiting.
    fn take_ready(&mut self) {
        self.poll(Some(Duration::ZERO), false);
    }

    /// Wait up to TIMEOUT (None: no limit) for terminal input, the wake
    /// pipe or, with PROCESSES, a watched descriptor; queue what came.
    /// Whether a watched descriptor is ready.
    fn poll(&mut self, timeout: Option<Duration>, processes: bool) -> bool {
        let mut fds = vec![
            libc::pollfd { fd: self.keyboard.ready, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: self.wake, events: libc::POLLIN, revents: 0 },
        ];
        if processes {
            fds.extend(self.processes.iter().map(|&(fd, events)| libc::pollfd { fd, events, revents: 0 }));
        }
        let ms = timeout.map_or(-1, |t| i32::try_from(t.as_millis().max(u128::from(!t.is_zero()))).unwrap_or(i32::MAX));
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
        if n <= 0 {
            return false;
        }
        if fds[1].revents != 0 {
            self.read_wake();
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            self.read_terminal();
        }
        fds[2..].iter().any(|fd| fd.revents != 0)
    }

    fn read_wake(&mut self) {
        let mut buf = [0u8; 64];
        let n = unsafe { libc::read(self.wake, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 && buf[..n as usize].contains(&b'w') {
            let size = term::size();
            if size != self.size {
                self.size = size;
                self.screen.invalidate();
                self.queue.push_back(HostEvent::Resize { width: u32::from(size.0), height: u32::from(size.1) });
            }
        }
    }

    /// Queue what the keyboard thread has read. An ESC is the escape key
    /// when nothing followed it within `ESCAPE_WAIT' of its arrival, however
    /// long the evaluator took to come here: ESC then `:' typed while a
    /// command ran is two keys, not Meta-:.
    fn read_terminal(&mut self) {
        let mut inputs = vec![];
        // Where a lone ESC ends, with keys typed after it: `inputs' indexes.
        let mut splits = vec![];
        loop {
            for (at, bytes) in self.keyboard.take() {
                if self.parser.has_partial() && self.partial_at.is_some_and(|began| at.duration_since(began) > ESCAPE_WAIT) {
                    self.parser.flush(&mut inputs);
                    if matches!(inputs.last(), Some(Input::Key(CommandEvent::Character(27)))) {
                        splits.push(inputs.len());
                    }
                }
                self.parser.feed(&bytes, &mut inputs);
                self.partial_at = self.parser.has_partial().then_some(at);
            }
            let Some(began) = self.partial_at else { break };
            // The rest of an escape sequence follows at once, or it was a lone ESC.
            let left = ESCAPE_WAIT.saturating_sub(began.elapsed());
            let mut more = [libc::pollfd { fd: self.keyboard.ready, events: libc::POLLIN, revents: 0 }];
            let ready = !left.is_zero() && unsafe { libc::poll(more.as_mut_ptr(), 1, left.as_millis().max(1) as i32) } > 0;
            if !ready && !self.keyboard.pending() {
                self.parser.flush(&mut inputs);
                self.partial_at = None;
                break;
            }
        }
        for (index, input) in inputs.into_iter().enumerate() {
            if splits.contains(&index) {
                self.held.push_back(vec![]);
            }
            self.queue_input(input);
        }
    }

    /// Move the first held run to the queue once its ESC has been handed
    /// over for `ESCAPE_HOLD'.  How much longer it stays back, if it does.
    fn release_held(&mut self) -> Option<Duration> {
        if self.held.is_empty() {
            return None;
        }
        if !self.queue.is_empty() {
            return Some(ESCAPE_HOLD);
        }
        let waited = self.escape_handed.map_or(ESCAPE_HOLD, |at| at.elapsed());
        if waited < ESCAPE_HOLD {
            return Some(ESCAPE_HOLD - waited);
        }
        self.escape_handed = None;
        let run = self.held.pop_front().unwrap_or_default();
        self.queue.extend(run);
        if self.queue.is_empty() { self.release_held() } else { None }
    }

    fn queue_input(&mut self, input: Input) {
        let mut events = vec![];
        self.input_events(input, &mut events);
        match self.held.back_mut() {
            Some(run) => run.extend(events),
            None => self.queue.extend(events),
        }
    }

    fn input_events(&mut self, input: Input, queue: &mut Vec<HostEvent>) {
        match input {
            Input::Key(event) => queue.push(HostEvent::Key(event)),
            Input::Focus(focused) => queue.push(HostEvent::Focus(focused)),
            // Pasted text as typed, its newlines RET, as a terminal
            // without bracketed paste sends it.
            Input::Paste(text) => {
                for ch in text.chars() {
                    let code = if ch == '\n' { 13 } else { i64::from(u32::from(ch)) };
                    queue.push(HostEvent::Key(CommandEvent::Character(code)));
                }
            }
        }
    }

    fn paint(&mut self, frame: HostFrame<'_>) -> Result<Vec<WindowEnd>, String> {
        let started = Instant::now();
        super::splash::stop();
        {
            let mut stats = self.stats.borrow_mut();
            if let Some(key) = stats.key_at.take() {
                stats.key_to_paint.push(started - key);
            }
            stats.snapshot += frame.snapshot;
        }
        self.presentation += 1;
        let snapshot = &frame.frame;
        if std::env::var_os("NEOMACS_TTY_DUMP").is_some() {
            for w in &snapshot.windows {
                eprintln!("window {} at {},{} {}x{} start {} point {} text {:?} mode {:?}", w.snapshot.id, w.x, w.y, w.snapshot.width, w.snapshot.height,
                    w.snapshot.start_byte, w.snapshot.point_byte, w.snapshot.text.utf8.chars().take(80).collect::<String>(), w.snapshot.mode_line.as_ref().map(|m| m.utf8.clone()));
            }
        }
        let cursor = Some((frame.selected, romacs_display_protocol::Color::from_pixel(0xffffff)));
        let mut engine = self.engine.borrow_mut();
        let (root, mut ends) = engine.layout_frame_in(snapshot, self.presentation, cursor, &frame.columns)?;
        let (children, child_ends) = engine.layout_children_in(snapshot, self.presentation, cursor, &frame.columns)?;
        drop(engine);
        ends.extend(child_ends);
        let laid = started.elapsed();
        if self.styles.full() {
            self.styles = Styles::default();
            self.screen.invalidate();
        }
        let mut layers = vec![Layer { frame: &root, origin: (0, 0) }];
        layers.extend(children.iter().zip(&snapshot.children).map(|(frame, child)| Layer { frame, origin: (child.x, child.y) }));
        let (cols, rows) = (snapshot.width.min(u32::from(u16::MAX)) as u16, snapshot.height.min(u32::from(u16::MAX)) as u16);
        let (grid, cursor) = paint(&layers, cols, rows, &mut self.styles);
        let mut out = Vec::with_capacity(8192);
        self.screen.update(grid, cursor, &self.styles, self.caps, &mut out);
        term::write_all(&out);
        let mut stats = self.stats.borrow_mut();
        stats.paints += 1;
        stats.layout += laid;
        stats.render += started.elapsed() - laid;
        stats.bytes += out.len() as u64;
        stats.first_paint.get_or_insert_with(Instant::now);
        Ok(ends)
    }
}

impl Terminal {
    /// EVENT as handed to the VM, a key's time noted.
    fn handed(&mut self, event: HostEvent) -> HostEvent {
        if matches!(event, HostEvent::Key(_)) {
            let mut stats = self.stats.borrow_mut();
            stats.keys += 1;
            stats.key_at = Some(Instant::now());
        }
        event
    }
}

impl HostInput for Terminal {
    fn input_pending(&mut self) -> bool {
        if self.queue.is_empty() {
            self.take_ready();
            self.release_held();
        }
        !self.queue.is_empty()
    }

    fn take_quit_char(&mut self) -> bool {
        self.take_ready();
        let quit = HostEvent::Key(CommandEvent::Character(romacs_vm::QUIT_CHAR));
        if let Some(i) = self.queue.iter().position(|event| *event == quit) {
            self.queue.remove(i);
            return true;
        }
        for run in &mut self.held {
            if let Some(i) = run.iter().position(|event| *event == quit) {
                run.remove(i);
                return true;
            }
        }
        false
    }

    fn redisplay(&mut self, frame: HostFrame<'_>) -> Result<Vec<WindowEnd>, String> {
        self.paint(frame)
    }

    fn next_event(&mut self, timeout: Option<Duration>) -> Result<HostEvent, String> {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            let hold = self.release_held();
            if let Some(event) = self.queue.pop_front() {
                if self.queue.is_empty() && !self.held.is_empty() {
                    self.escape_handed = Some(Instant::now());
                }
                return Ok(self.handed(event));
            }
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            // Held keys come due before the caller's deadline may.
            let left = match (left, hold) {
                (Some(left), Some(hold)) => Some(left.min(hold)),
                (left, hold) => left.or(hold),
            };
            if self.poll(left, true) {
                return Ok(HostEvent::Process);
            }
            if hold.is_some() && !deadline.is_some_and(|d| Instant::now() >= d) {
                continue;
            }
            if let Some(event) = self.queue.pop_front() {
                return Ok(self.handed(event));
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Ok(HostEvent::Timeout);
            }
        }
    }

    fn watch_processes(&mut self, fds: &[(RawFd, i16)]) {
        self.processes.clear();
        self.processes.extend_from_slice(fds);
    }

    fn discard_input(&mut self) {
        // Held keys stay: they were typed after the ESC whose command is
        // discarding (Doom's ESC ends in `keyboard-quit'), and count as
        // not yet arrived.
        self.queue.retain(|event| !matches!(event, HostEvent::Key(_)));
    }

    fn pointer(&mut self) -> Option<(i32, i32)> {
        None
    }
}

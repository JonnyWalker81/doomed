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

/// The terminal as the VM's keyboard and screen.
pub struct Terminal {
    engine: Engine,
    parser: Parser,
    queue: VecDeque<HostEvent>,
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
        Terminal { engine, parser: Parser::default(), queue: VecDeque::new(), wake, processes: vec![], screen: Screen::default(),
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
            libc::pollfd { fd: term::STDIN, events: libc::POLLIN, revents: 0 },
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

    fn read_terminal(&mut self) {
        let mut buf = [0u8; 4096];
        let n = unsafe { libc::read(term::STDIN, buf.as_mut_ptr().cast(), buf.len()) };
        if n == 0 {
            // The terminal hung up: the session ends, as SIGHUP ends it (term.rs).
            term::leave();
            term::settle_log();
            std::process::exit(1);
        }
        if n < 0 {
            return;
        }
        let mut inputs = vec![];
        self.parser.feed(&buf[..n as usize], &mut inputs);
        if self.parser.has_partial() {
            // The rest of an escape sequence follows at once, or it was a lone ESC.
            let mut more = [libc::pollfd { fd: term::STDIN, events: libc::POLLIN, revents: 0 }];
            let ready = unsafe { libc::poll(more.as_mut_ptr(), 1, ESCAPE_WAIT.as_millis() as i32) };
            if ready > 0 {
                let n = unsafe { libc::read(term::STDIN, buf.as_mut_ptr().cast(), buf.len()) };
                if n > 0 { self.parser.feed(&buf[..n as usize], &mut inputs); }
            }
            if self.parser.has_partial() { self.parser.flush(&mut inputs); }
        }
        for input in inputs {
            self.queue_input(input);
        }
    }

    fn queue_input(&mut self, input: Input) {
        match input {
            Input::Key(event) => self.queue.push_back(HostEvent::Key(event)),
            Input::Focus(focused) => self.queue.push_back(HostEvent::Focus(focused)),
            // Pasted text as typed, its newlines RET, as a terminal
            // without bracketed paste sends it.
            Input::Paste(text) => {
                for ch in text.chars() {
                    let code = if ch == '\n' { 13 } else { i64::from(u32::from(ch)) };
                    self.queue.push_back(HostEvent::Key(CommandEvent::Character(code)));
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
        }
        !self.queue.is_empty()
    }

    fn take_quit_char(&mut self) -> bool {
        self.take_ready();
        let quit = HostEvent::Key(CommandEvent::Character(romacs_vm::QUIT_CHAR));
        match self.queue.iter().position(|event| *event == quit) {
            Some(i) => { self.queue.remove(i); true }
            None => false,
        }
    }

    fn redisplay(&mut self, frame: HostFrame<'_>) -> Result<Vec<WindowEnd>, String> {
        self.paint(frame)
    }

    fn next_event(&mut self, timeout: Option<Duration>) -> Result<HostEvent, String> {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            if let Some(event) = self.queue.pop_front() {
                return Ok(self.handed(event));
            }
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if self.poll(left, true) {
                return Ok(HostEvent::Process);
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
        self.queue.retain(|event| !matches!(event, HostEvent::Key(_)));
    }

    fn pointer(&mut self) -> Option<(i32, i32)> {
        None
    }
}

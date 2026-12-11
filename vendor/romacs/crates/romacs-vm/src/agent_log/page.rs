//! A session's Claude transcript read in pages, in the file's own order:
//! its end first, the rest on demand.  What is not yet read is one hole,
//! named by its caller's token for as long as any of it is left.

use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::path::PathBuf;

use super::claude::{Kind, Record, sniff_shown_for};
use super::lines::{Backward, Forward, Frame, Keep, Next, RawLine, Span, ends_line};

/// Which harness JSONL format a `Transcript` parses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Claude,
    Codex,
    Journal,
}

/// One log of a session: its file, and where to stop reading it (a size it
/// had, as at a turn's start), else its end when opened.
#[derive(Clone, Debug)]
pub struct Log {
    pub path: PathBuf,
    pub end: Option<u64>,
}

/// How much one page shows and reads.  Past any of its limits a page ends
/// at the next place it may.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    /// Lines shown, after which the page ends at the next turn's start, and
    /// at twice as many wherever it may.
    pub lines: usize,
    /// Bytes of the lines shown: what the chat draws, on its main thread.
    pub bytes: u64,
    /// Bytes read, shown or passed over: the reader's own work.
    pub scan: u64,
}

impl Budget {
    /// What no fill reads past: `scan` and four times `bytes`, at least a
    /// record of `Transcript::LARGE` bytes and a head, so that whether a
    /// record is shown whole never depends on the budget.
    #[must_use]
    pub fn cap(&self) -> u64 {
        self.scan.saturating_add(self.bytes.saturating_mul(PAIR_SLACK)).max(Transcript::LARGE + Transcript::HEAD)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// From the hole's end back: scrolling up into it.
    Up,
    /// From the hole's start on: `M-<`.
    Down,
}

/// A shown line: where it is, and its JSON text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub segment: usize,
    pub offset: u64,
    pub text: String,
}

/// A record the chat shows that is longer than `Transcript::LARGE`: where
/// it is and its length, for one row that says it is not shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Large {
    pub segment: usize,
    pub offset: u64,
    pub len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeamKind {
    /// The line at the seam does not go on from the conversation line
    /// before it: it continues from an earlier point, or from one this log
    /// does not hold.  It says nothing of what the user did.
    Earlier,
    /// A compaction's boundary: the conversation above was summarized.
    Summarized,
}

/// A row between lines: at the line it comes before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seam {
    pub segment: usize,
    pub offset: u64,
    pub kind: SeamKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Line(Line),
    Large(Large),
    Seam(Seam),
    /// What is not read yet, by its token.
    Hole(u64),
}

/// One page: its items in the file's order, and the hole read, under its
/// own token, if any of it is left (before the lines reading up, after
/// them reading down): what `romacs_store::rows`'s `replace` takes.
#[derive(Debug, Default)]
pub struct Page {
    pub items: Vec<Item>,
    /// Bytes read from the logs.
    pub scanned: u64,
    /// Calls or results shown whose other half is past the page's edge:
    /// the hard limit cut between them.
    pub unpaired: usize,
    /// Lines passed over that are no JSON object, or a log's last line cut
    /// short before a later log began.
    pub torn: usize,
    /// The snapshot ends in a line still being written (the session's last
    /// log's, never read): the chat says one is coming.  Every fill says
    /// it, whichever way and wherever it reads.
    pub writing: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// No hole has the token (all of it was read, or it never named one).
    NoHole(u64),
    Io(io::ErrorKind, String),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Error::Io(error.kind(), error.to_string())
    }
}

/// Past a limit, a page reads at most this many times its `bytes` more
/// while a line it shows still wants its pair (a result its call, a call
/// its result); no page reads past `scan` and that.
const PAIR_SLACK: u64 = 4;

/// A place between lines: a segment and an offset in it.
type Place = (usize, u64);

struct Segment {
    file: File,
    /// Where its snapshot ends.
    end: u64,
    /// Whether that end is just past a newline.
    ended: bool,
}

/// A seam still to tell: the line it would come before, and the parent the
/// line names (through any progress lines between), None naming nothing.
#[derive(Clone, Debug)]
struct Check {
    target: Place,
    parent: Option<String>,
}

/// What is not read: a byte range, what each side knows to tell a seam at
/// its edge, and how far framing each edge's line got.
struct Hole {
    lo: Place,
    hi: Place,
    /// Whether `hi` is just past a newline; else the bytes back to the
    /// last newline before it are a line still being written.
    ended: bool,
    /// The window a line at `lo` may name and go on from the line before
    /// it: the last link before `lo` that begins one, and the results and
    /// progress lines after it.  None when not known.
    above: Option<HashSet<String>>,
    /// The seams still to tell at `hi` or after it, in the file's order:
    /// lines with no link read between them and it.  One below a row a
    /// page above already gave is told by its line's offset all the same.
    below: Vec<Check>,
    /// Framing the line that starts at `lo`, read down, and the one that
    /// ends at `hi`, read up.
    down: Option<Frame>,
    up: Option<Frame>,
}

/// A session's transcript: its logs in order, and what of them is not
/// read yet, under its token.  A page leaves at most one hole of the one it
/// read, so there is never more than one.
pub struct Transcript {
    format: Format,
    segments: Vec<Segment>,
    hole: Option<(u64, Hole)>,
    /// Whether the snapshot ends in a line still being written.
    writing: bool,
}

impl Transcript {
    /// The longest record a fill reads whole: a longer one is a `Large`
    /// row, or nothing, by its head.  Fixed, whatever the budget.
    pub const LARGE: u64 = 4 << 20;

    /// The most of a longer record a fill reads to tell whether the chat
    /// shows it.
    pub const HEAD: u64 = 4096;

    /// Open LOGS, each to its end given or its file's: the transcript, and
    /// TOKEN for its one hole, all of it, or None when it has no byte.  The
    /// token is the caller's, who names the rows of the same text from one
    /// space (the store refuses a token twice) and keeps it to a fixnum.
    /// It reads one byte of each log, the one before its end.
    ///
    /// # Errors
    ///
    /// A log that cannot be opened or read.
    pub fn open(logs: &[Log], token: u64) -> Result<(Transcript, Option<u64>), Error> {
        Self::open_with(logs, token, Format::Claude)
    }

    /// Open LOGS with explicit harness FORMAT.
    ///
    /// # Errors
    ///
    /// A log that cannot be opened or read.
    pub fn open_with(logs: &[Log], token: u64, format: Format) -> Result<(Transcript, Option<u64>), Error> {
        let mut segments = Vec::new();
        for log in logs {
            // HOST(File::open, block): a harness log its caller names; an open by path, which a FIFO there would block
            let file = File::open(&log.path)?;
            // HOST(metadata, pure): the log's size, where its snapshot ends unless one is given
            let meta = file.metadata()?;
            // HOST(Path::is_dir, pure): already-fetched metadata check rejecting a directory path
            if meta.is_dir() {
                return Err(Error::Io(io::ErrorKind::IsADirectory, format!("{}: is a directory", log.path.display())));
            }
            let size = meta.len();
            let end = log.end.map_or(size, |end| end.min(size));
            let ended = ends_line(&file, end, &mut 0)?;
            segments.push(Segment { file, end, ended });
        }
        let hi = (segments.len().saturating_sub(1), segments.last().map_or(0, |s| s.end));
        let ended = segments.last().is_none_or(|s| s.ended);
        let mut transcript = Transcript { format, segments, hole: None, writing: !ended };
        let hole = Hole { lo: (0, 0), hi, ended, above: None, below: Vec::new(), down: None, up: None };
        let token = transcript.normalize(hole).map(|hole| {
            transcript.hole = Some((token, hole));
            token
        });
        Ok((transcript, token))
    }

    /// The token of the hole left, if any.
    #[must_use]
    pub fn hole(&self) -> Option<u64> {
        self.hole.as_ref().map(|(token, _)| *token)
    }

    /// Read the hole TOKEN names from DIRECTION's side for about BUDGET,
    /// never past `Budget::cap`: a page of its lines, and what is left of
    /// it, under TOKEN still.  A fill takes a line or gets further framing
    /// one, so it always makes headway, though it may show nothing.
    ///
    /// # Errors
    ///
    /// `Error::NoHole` for a token no hole has; `Error::Io` when a log
    /// cannot be read, which leaves no hole.
    pub fn fill(&mut self, token: u64, direction: Direction, budget: Budget) -> Result<Page, Error> {
        let hole = match self.hole.take() {
            Some((own, hole)) if own == token => hole,
            other => {
                self.hole = other;
                return Err(Error::NoHole(token));
            }
        };
        let page = match direction {
            Direction::Up => self.fill_up(hole, budget),
            Direction::Down => self.fill_down(hole, budget),
        }?;
        Ok(self.keep(token, page))
    }

    /// HOLE with its ends moved past empty logs' edges, what it knew of the
    /// logs left behind cleared; None when no byte lies between them.
    fn normalize(&self, mut hole: Hole) -> Option<Hole> {
        while hole.lo.0 < hole.hi.0 && hole.lo.1 >= self.segments[hole.lo.0].end {
            (hole.lo, hole.above, hole.down) = ((hole.lo.0 + 1, 0), None, None);
        }
        while hole.hi.0 > hole.lo.0 && hole.hi.1 == 0 {
            let segment = &self.segments[hole.hi.0 - 1];
            (hole.hi, hole.ended) = ((hole.hi.0 - 1, segment.end), segment.ended);
            (hole.below, hole.up) = (Vec::new(), None);
        }
        (hole.lo.0 < hole.hi.0 || hole.lo.1 < hole.hi.1).then_some(hole)
    }

    /// PAGE's items, the hole it left kept under TOKEN and named among
    /// them, before them reading up, after them reading down.
    fn keep(&mut self, token: u64, (mut page, rest, direction): (Page, Hole, Direction)) -> Page {
        if let Some(rest) = self.normalize(rest) {
            self.hole = Some((token, rest));
            match direction {
                Direction::Up => page.items.insert(0, Item::Hole(token)),
                Direction::Down => page.items.push(Item::Hole(token)),
            }
        } else {
            page.unpaired = 0;
        }
        page
    }

    fn last_segment(&self, segment: usize) -> bool {
        segment + 1 == self.segments.len()
    }

    fn fill_up(&mut self, hole: Hole, budget: Budget) -> io::Result<(Page, Hole, Direction)> {
        let Hole { lo, hi, ended, above, below, down, up: frame } = hole;
        let mut up = Up::new(self.format, budget, below);
        let ((mut segment, mut at), mut ended, mut frame) = (hi, ended, frame);
        up.page.writing = self.writing;
        loop {
            let start = if segment == lo.0 { lo.1 } else { 0 };
            let stopped;
            (at, ended, frame, stopped) = self.up_segment(&mut up, segment, (start, at), ended, frame)?;
            if stopped || segment == lo.0 {
                break;
            }
            segment -= 1;
            (at, ended, frame) = (self.segments[segment].end, self.segments[segment].ended, None);
            // No seam is told across logs.
            up.checks.clear();
        }
        if (segment, at) == lo {
            up.settle(above.as_ref());
        }
        let below = up.carried();
        let page = up.finish();
        Ok((page, Hole { lo, hi: (segment, at), ended, above, below, down, up: frame }, Direction::Up))
    }

    /// Read SEGMENT's lines in [LO, AT) up into UP; ENDED, whether AT is
    /// just past a newline; FRAME, framing the line ending at AT.  Where it
    /// stopped, whether that is past a newline, framing the line ending
    /// there, and whether the page ends there.
    fn up_segment(&self, up: &mut Up, segment: usize, range: (u64, u64), ended: bool, frame: Option<Frame>) -> io::Result<(u64, bool, Option<Frame>, bool)> {
        let (base_read, base_scanned) = (up.edge.read, up.edge.scanned);
        let mut lines = Backward::new(&self.segments[segment].file, range, ended, frame, KEEP)
            .with_chunk(up.edge.budget.scan);
        loop {
            let next = lines.next_line(up.edge.allow());
            up.edge.read = base_read + lines.read;
            up.edge.scanned = base_scanned + lines.consumed();
            let (at, ended) = lines.edge();
            match next? {
                Next::End => return Ok((at, ended, None, false)),
                Next::Short(frame) => return Ok((at, ended, Some(frame), true)),
                Next::Unended => up.page.torn += usize::from(!self.last_segment(segment)),
                Next::Line(line) => up.take(line, segment),
                Next::Long(span, head) => up.take_long(span, &head, segment),
            }
            if up.done() {
                return Ok((at, ended, None, true));
            }
        }
    }

    fn fill_down(&mut self, hole: Hole, budget: Budget) -> io::Result<(Page, Hole, Direction)> {
        let Hole { lo, hi, ended, above, mut below, down: frame, up } = hole;
        let mut down = Down { format: self.format, edge: Edge::new(budget), page: Page::default(), links: above };
        down.page.writing = self.writing;
        let ((mut segment, mut at), mut frame) = (lo, frame);
        loop {
            let end = if segment == hi.0 { hi.1 } else { self.segments[segment].end };
            let stopped;
            (at, frame, stopped) = self.down_segment(&mut down, segment, (at, end), frame)?;
            if stopped || segment == hi.0 {
                break;
            }
            (segment, at, frame) = (segment + 1, 0, None);
            down.links = None;
        }
        if (segment, at) == hi {
            for check in below.drain(..) {
                if !down.continues(check.parent.as_deref()) {
                    down.page.items.push(seam(check.target, SeamKind::Earlier));
                }
            }
        }
        let Down { edge, mut page, links, .. } = down;
        page.scanned = edge.read;
        page.unpaired = edge.open.len();
        Ok((page, Hole { lo: (segment, at), hi, ended, above: links, below, down: frame, up }, Direction::Down))
    }

    /// Read SEGMENT's lines in [AT, HI) down into DOWN; FRAME, framing the
    /// line starting at AT.  Where it stopped, framing the line starting
    /// there, and whether the page ends there.
    fn down_segment(&self, down: &mut Down, segment: usize, range: (u64, u64), frame: Option<Frame>) -> io::Result<(u64, Option<Frame>, bool)> {
        let (base_read, base_scanned) = (down.edge.read, down.edge.scanned);
        let mut lines = Forward::new(&self.segments[segment].file, range, frame, KEEP)
            .with_chunk(down.edge.budget.scan);
        loop {
            if down.done() {
                return Ok((lines.edge(), None, true));
            }
            let next = lines.next_line(down.edge.allow());
            down.edge.read = base_read + lines.read;
            down.edge.scanned = base_scanned + lines.consumed();
            match next? {
                Next::End => return Ok((lines.edge(), None, false)),
                Next::Short(frame) => return Ok((lines.edge(), Some(frame), true)),
                Next::Unended => down.page.torn += usize::from(!self.last_segment(segment)),
                Next::Long(span, head) => down.take_long(span, &head, segment),
                Next::Line(line) => {
                    let rec = Record::parse_for(self.format, &line.bytes);
                    if down.ends_before(rec.as_ref()) {
                        // Read, not taken: the next fill reads it again, its end known.
                        let end = line.start + line.bytes.len() as u64;
                        return Ok((line.start, Some(Frame::At(end)), true));
                    }
                    down.take(line, rec, segment);
                }
            }
        }
    }
}

/// The lines read whole, and the head read of a longer one.
const KEEP: Keep = Keep { whole: Transcript::LARGE, head: Transcript::HEAD };

/// Where a page may end, read either way: never before its first line,
/// never between a call and its result in one turn, and never past its
/// budget's cap.
struct Edge {
    budget: Budget,
    hard: u64,
    /// Total raw bytes read from the logs (for `hard` cap and `Page::scanned`).
    read: u64,
    /// Bytes consumed by lines (excludes unconsumed prefetch still buffered).
    scanned: u64,
    taken: usize,
    /// Lines shown, and their bytes.
    shown: usize,
    shown_bytes: u64,
    /// The ids of the calls whose other half is still to be read: a call's
    /// result reading down, a result's call reading up.
    open: HashSet<String>,
}

impl Edge {
    fn new(budget: Budget) -> Edge {
        Edge { budget, hard: budget.cap(), read: 0, scanned: 0, taken: 0, shown: 0, shown_bytes: 0, open: HashSet::new() }
    }

    /// The bytes the page may still read.
    fn allow(&self) -> u64 {
        self.hard.saturating_sub(self.read)
    }

    /// Whether it is past a limit but the turn's: twice its lines, its
    /// bytes shown or its bytes scanned.
    fn past(&self) -> bool {
        self.shown >= self.budget.lines.saturating_mul(2)
            || self.shown_bytes >= self.budget.bytes
            || self.scanned >= self.budget.scan
    }

    /// Count a shown line of LEN bytes, the calls it WANTS and MEETS.
    /// Streaming DELTA lines add bytes without consuming the turn-line budget.
    fn show(&mut self, len: u64, delta: bool, wants: &[String], meets: &[String]) {
        if !delta {
            self.shown += 1;
        }
        self.shown_bytes += len;
        for id in meets {
            self.open.remove(id);
        }
        self.open.extend(wants.iter().cloned());
    }
}

fn shown_line(segment: usize, line: RawLine) -> Option<Item> {
    let text = String::from_utf8(line.bytes).ok()?;
    Some(Item::Line(Line { segment, offset: line.start, text }))
}

fn seam((segment, offset): Place, kind: SeamKind) -> Item {
    Item::Seam(Seam { segment, offset, kind })
}

/// The row of a record too long to read, if the chat shows it by HEAD.
fn large(format: Format, segment: usize, span: Span, head: &[u8]) -> Option<Item> {
    sniff_shown_for(format, head).then_some(Item::Large(Large { segment, offset: span.start, len: span.len }))
}

/// A seam an Up page holds a place for until the line above its line is read.
struct Pending {
    check: Check,
    /// Its place in `Up::rev`.
    at: usize,
    /// The rows in `Up::rev` when it was held: the page may end with it
    /// untold only while it is the page's top.
    rows: usize,
}

/// A page being read up: its items last first, places held for seams.
struct Up {
    format: Format,
    edge: Edge,
    page: Page,
    rev: Vec<Option<Item>>,
    rows: usize,
    checks: Vec<Pending>,
    /// The last line taken begins a turn.
    turn: bool,
}

impl Up {
    /// A page whose BELOW seams, in the file's order, are at its bottom.
    fn new(format: Format, budget: Budget, below: Vec<Check>) -> Up {
        let mut up = Up { format, edge: Edge::new(budget), page: Page::default(), rev: Vec::new(), rows: 0, checks: Vec::new(), turn: false };
        for check in below.into_iter().rev() {
            up.hold(check);
        }
        up
    }

    fn push(&mut self, item: Option<Item>) {
        if let Some(item) = item {
            self.rev.push(Some(item));
            self.rows += 1;
        }
    }

    fn hold(&mut self, check: Check) {
        self.rev.push(None);
        self.checks.push(Pending { check, at: self.rev.len() - 1, rows: self.rows });
    }

    fn tell(&mut self, pending: &Pending) {
        self.rev[pending.at] = Some(seam(pending.check.target, SeamKind::Earlier));
    }

    /// Whether the page ends with no more read: no result open, no seam
    /// held below a row, and at a turn's start once it shows its lines,
    /// else past a limit.
    fn done(&self) -> bool {
        self.edge.open.is_empty()
            && self.checks.iter().all(|pending| pending.rows == self.rows)
            && ((self.turn && self.edge.shown >= self.edge.budget.lines) || self.edge.past())
    }

    /// Decide the held seams by REC, the line read above them, in their
    /// window: one it joins settles those naming it, one that begins it
    /// settles all.
    fn meet(&mut self, rec: &Record) {
        if let Some((uuid, joins)) = rec.link() {
            for pending in std::mem::take(&mut self.checks) {
                let named = pending.check.parent.as_deref() == Some(uuid);
                if joins && !named {
                    self.checks.push(pending);
                } else if !named {
                    self.tell(&pending);
                }
            }
        }
    }

    /// Decide the held seams by ABOVE, what is known before the hole.
    fn settle(&mut self, above: Option<&HashSet<String>>) {
        let Some(links) = above else { return self.checks.clear() };
        for pending in std::mem::take(&mut self.checks) {
            if !pending.check.parent.as_ref().is_some_and(|parent| links.contains(parent)) {
                self.tell(&pending);
            }
        }
    }

    /// The held seams the hole left keeps, in the file's order: all of
    /// them.  One held below a row (the cap ended the page) is told by its
    /// line's offset when a later fill decides it.
    fn carried(&mut self) -> Vec<Check> {
        self.checks.drain(..).rev().map(|pending| pending.check).collect()
    }

    /// Take LINE of SEGMENT, the next read up.
    fn take(&mut self, line: RawLine, segment: usize) {
        self.edge.taken += 1;
        let place = (segment, line.start);
        let Some(rec) = Record::parse_for(self.format, &line.bytes) else {
            self.page.torn += 1;
            self.turn = false;
            self.checks.clear();
            return;
        };
        self.meet(&rec);
        if rec.shown() {
            self.edge.show(line.bytes.len() as u64, rec.is_delta(), &rec.results, &rec.calls);
            self.push(shown_line(segment, line));
        }
        if rec.kind == Kind::Boundary {
            self.push(Some(seam(place, SeamKind::Summarized)));
        }
        if let Some(parent) = rec.checked_parent() {
            self.hold(Check { target: place, parent: Some(parent.to_owned()) });
        }
        if rec.prompt {
            // Its turn's calls are all below it: a result still open lost its call.
            self.edge.open.clear();
        }
        self.turn = rec.prompt;
    }

    /// Take the record too long to read at SPAN of SEGMENT, by its HEAD:
    /// its link is not known, so no seam below it is told.
    fn take_long(&mut self, span: Span, head: &[u8], segment: usize) {
        self.edge.taken += 1;
        self.checks.clear();
        self.turn = false;
        if let Some(item) = large(self.format, segment, span, head) {
            self.edge.show(0, false, &[], &[]);
            self.push(Some(item));
        }
    }

    /// The page, its items in the file's order.
    fn finish(self) -> Page {
        let Up { edge, mut page, rev, .. } = self;
        page.scanned = edge.read;
        page.unpaired = edge.open.len();
        page.items = rev.into_iter().rev().flatten().collect();
        page
    }
}

/// A page being read down.
struct Down {
    format: Format,
    edge: Edge,
    page: Page,
    /// The window the next line may name and go on (`Hole::above`).
    links: Option<HashSet<String>>,
}

impl Down {
    /// Whether the page ends with no more read: past a limit, no call open.
    fn done(&self) -> bool {
        self.edge.taken > 0 && self.edge.open.is_empty() && self.edge.past()
    }

    /// Whether the page ends before REC, the next line: a turn's start
    /// once it shows its lines.  A call open then never gets its result.
    fn ends_before(&self, rec: Option<&Record>) -> bool {
        self.edge.taken > 0 && self.edge.shown >= self.edge.budget.lines && rec.is_some_and(|rec| rec.prompt)
    }

    /// Whether a line naming PARENT goes on from the lines before it:
    /// always when they are not known.
    fn continues(&self, parent: Option<&str>) -> bool {
        self.links.as_ref().is_none_or(|links| parent.is_some_and(|parent| links.contains(parent)))
    }

    /// Follow REC's link: a result or progress joins the window, any other
    /// link begins a new one.
    fn follow(&mut self, rec: &Record) {
        if let Some((uuid, joins)) = rec.link() {
            match &mut self.links {
                Some(links) if joins => {
                    links.insert(uuid.to_owned());
                }
                None if joins => {}
                _ => self.links = Some(HashSet::from([uuid.to_owned()])),
            }
        }
    }

    /// Take LINE of SEGMENT, with its record REC, the next read down.
    fn take(&mut self, line: RawLine, rec: Option<Record>, segment: usize) {
        self.edge.taken += 1;
        let place = (segment, line.start);
        let Some(rec) = rec else {
            self.page.torn += 1;
            self.links = None;
            return;
        };
        if let Some(parent) = rec.checked_parent()
            && !self.continues(Some(parent))
        {
            self.page.items.push(seam(place, SeamKind::Earlier));
        }
        self.follow(&rec);
        if rec.kind == Kind::Boundary {
            self.page.items.push(seam(place, SeamKind::Summarized));
        }
        if rec.prompt {
            self.edge.open.clear();
        }
        if rec.shown() {
            self.edge.show(line.bytes.len() as u64, rec.is_delta(), &rec.calls, &rec.results);
            self.page.items.extend(shown_line(segment, line));
        }
    }

    /// Take the record too long to read at SPAN of SEGMENT, by its HEAD:
    /// its link is not known, so no seam after it is told.
    fn take_long(&mut self, span: Span, head: &[u8], segment: usize) {
        self.edge.taken += 1;
        self.links = None;
        if let Some(item) = large(self.format, segment, span, head) {
            self.edge.show(0, false, &[], &[]);
            self.page.items.push(item);
        }
    }
}

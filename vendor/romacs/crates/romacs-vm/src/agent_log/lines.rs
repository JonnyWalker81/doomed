//! Lines of a byte range of a file, read from either end, each read counted
//! where it happens and bounded by what the caller allows.
//!
//! A line longer than a reader keeps whole is framed, not read: the reader
//! searches for its other end and returns only its head.  Framing may take
//! more reading than one call allows; a `Frame` says where it got to, the
//! bytes searched are let go, and a reader made with it resumes there.
//! A range's last line may have no newline (a log still being written, or
//! an end given mid-line): it is framed and passed over, never read.
//! Reads are positional (`read_exact_at`): readers of one file share it.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

/// How much a reader asks the file for at once; framing a longer line
/// doubles it, up to what the caller allows.
const CHUNK: u64 = 256 * 1024;
const MIN_CHUNK: u64 = 4096;

/// A whole line of the file, ended by a newline: where it starts, and its
/// bytes without the newline.
pub(crate) struct RawLine {
    pub start: u64,
    pub bytes: Vec<u8>,
}

/// Where a line is, and its length without a newline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub start: u64,
    pub len: u64,
}

/// How far framing a line got, for the next reader of the same edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    /// No newline lies between this offset and the line's known end:
    /// reading up, the line starts below it; reading down, it ends past it.
    Beyond(u64),
    /// The line's other end: its start reading up, its newline's offset
    /// reading down.
    At(u64),
}

pub(crate) enum Next {
    Line(RawLine),
    /// A line ended by a newline and longer than the reader keeps whole:
    /// where it is, and its first bytes.
    Long(Span, Vec<u8>),
    /// The range's last line, with no newline before the range's end.
    Unended,
    /// Framing or reading the next line takes more than allowed: where the
    /// next reader of this edge resumes.  Nothing is consumed.
    Short(Frame),
    /// No line is left in the range.
    End,
}

/// The lines a reader keeps whole, and how much of a longer one it reads.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Keep {
    pub whole: u64,
    pub head: u64,
}

/// Read LEN bytes of FILE at AT, counting them in READ.
fn read_at(file: &File, at: u64, len: u64, read: &mut u64) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; usize::try_from(len).map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?];
    // HOST(pure): a positional read of a harness log the caller opened
    file.read_exact_at(&mut bytes, at)?;
    *read += len;
    Ok(bytes)
}

/// Whether the byte just before END in FILE is a newline, counted in READ.
pub(crate) fn ends_line(file: &File, end: u64, read: &mut u64) -> io::Result<bool> {
    Ok(end == 0 || read_at(file, end - 1, 1, read)? == b"\n")
}

/// Index into a buffer for an offset known to lie in it.
fn index(offset: u64) -> usize {
    usize::try_from(offset).unwrap_or(usize::MAX)
}

/// The bytes of [START, START + WANT) from HELD, the file's bytes from
/// BASE, reading what it lacks after it, if ALLOW covers that.
fn assemble(file: &File, (start, want): (u64, u64), (base, held): (u64, &[u8]), allow: u64, read: &mut u64) -> io::Result<Option<Vec<u8>>> {
    let end = start + want;
    let held_end = base + held.len() as u64;
    let lack = end.saturating_sub(held_end.max(start));
    if lack > allow {
        return Ok(None);
    }
    let from = index(start.saturating_sub(base)).min(held.len());
    let mut bytes = held[from..index(end.min(held_end).saturating_sub(base)).max(from)].to_vec();
    if lack > 0 {
        bytes.extend(read_at(file, held_end.max(start), lack, read)?);
    }
    Ok(Some(bytes))
}

/// FILE's lines in [LO, HI), last first.
pub(crate) struct Backward<'f> {
    file: &'f File,
    lo: u64,
    keep: Keep,
    chunk: u64,
    /// The start of the line returned last, or HI.
    end: u64,
    /// Whether a newline ends the next line, at `end - 1`.
    ended: bool,
    /// The bytes just below `mid`.
    buf: Vec<u8>,
    /// Between it and the next line's end lies no newline, none of it in
    /// `buf`: what a reader before searched.
    mid: u64,
    /// The next line's start, when a reader before found it.
    start: Option<u64>,
    /// Bytes read from the file.
    pub read: u64,
}

impl<'f> Backward<'f> {
    /// The lines of [LO, HI); ENDED, whether HI is just past a newline;
    /// FRAME, how far a reader before got framing the line ending at HI.
    pub fn new(file: &'f File, (lo, hi): (u64, u64), ended: bool, frame: Option<Frame>, keep: Keep) -> Self {
        let body = hi - u64::from(ended && hi > lo);
        let (mid, start) = match frame {
            Some(Frame::Beyond(mid)) => (mid, None),
            Some(Frame::At(start)) => (start, Some(start)),
            None => (body, None),
        };
        Backward { file, lo, keep, chunk: CHUNK, end: hi, ended, buf: Vec::new(), mid, start, read: 0 }
    }

    /// Cap the initial prefetch chunk to CHUNK (at least `MIN_CHUNK`, at most `CHUNK`).
    pub fn with_chunk(mut self, chunk: u64) -> Self {
        self.chunk = chunk.clamp(MIN_CHUNK, CHUNK);
        self
    }

    /// Bytes read from the file that are no longer buffered ahead.
    pub fn consumed(&self) -> u64 {
        self.read.saturating_sub(self.buf.len() as u64)
    }

    /// Where the lines not returned end, and whether a newline ends them.
    pub fn edge(&self) -> (u64, bool) {
        (self.end, self.ended)
    }

    /// The line before those returned, reading at most ALLOW more bytes.
    pub fn next_line(&mut self, mut allow: u64) -> io::Result<Next> {
        if self.end <= self.lo {
            return Ok(Next::End);
        }
        let body = self.end - u64::from(self.ended);
        let start = loop {
            let low = self.mid - self.buf.len() as u64;
            if let Some(start) = self.start {
                break start;
            }
            if let Some(i) = memchr::memrchr(b'\n', &self.buf) {
                break low + i as u64 + 1;
            }
            if low <= self.lo {
                break self.lo;
            }
            let want = self.chunk.max(self.buf.len() as u64).min(low - self.lo).min(allow);
            if want == 0 {
                return Ok(Next::Short(Frame::Beyond(low)));
            }
            allow -= want;
            let mut more = read_at(self.file, low - want, want, &mut self.read)?;
            more.extend_from_slice(&self.buf);
            self.buf = more;
        };
        if !self.ended {
            self.advance(start);
            return Ok(Next::Unended);
        }
        let span = Span { start, len: body - start };
        let long = span.len > self.keep.whole;
        let want = if long { self.keep.head.min(span.len) } else { span.len };
        let low = self.mid - self.buf.len() as u64;
        let Some(bytes) = assemble(self.file, (start, want), (low, &self.buf), allow, &mut self.read)? else {
            return Ok(Next::Short(Frame::At(start)));
        };
        self.advance(start);
        Ok(if long { Next::Long(span, bytes) } else { Next::Line(RawLine { start, bytes }) })
    }

    /// Past the line starting at START: the next ends at its newline,
    /// `buf` keeping what lies below that.
    fn advance(&mut self, start: u64) {
        let body = start.saturating_sub(1);
        let low = self.mid - self.buf.len() as u64;
        self.buf.truncate(index(body.saturating_sub(low)));
        (self.end, self.ended, self.start, self.mid) = (start, true, None, body);
    }
}

/// FILE's lines in [LO, HI), first first.
pub(crate) struct Forward<'f> {
    file: &'f File,
    hi: u64,
    keep: Keep,
    chunk: u64,
    /// Where the next line starts.
    start: u64,
    /// Between the next line's start and it lies no newline, none of it in
    /// `buf` (what a reader before searched); `buf` holds the bytes from it.
    mid: u64,
    buf: Vec<u8>,
    /// The next line's newline, when a reader before found it.
    end: Option<u64>,
    /// Bytes read from the file.
    pub read: u64,
}

impl<'f> Forward<'f> {
    /// The lines of [LO, HI); FRAME, how far a reader before got framing
    /// the line starting at LO.
    pub fn new(file: &'f File, (lo, hi): (u64, u64), frame: Option<Frame>, keep: Keep) -> Self {
        let (mid, end) = match frame {
            Some(Frame::Beyond(mid)) => (mid, None),
            Some(Frame::At(end)) => (end, Some(end)),
            None => (lo, None),
        };
        Forward { file, hi, keep, chunk: CHUNK, start: lo, mid, buf: Vec::new(), end, read: 0 }
    }

    /// Cap the initial prefetch chunk to CHUNK (at least `MIN_CHUNK`, at most `CHUNK`).
    pub fn with_chunk(mut self, chunk: u64) -> Self {
        self.chunk = chunk.clamp(MIN_CHUNK, CHUNK);
        self
    }

    /// Bytes read from the file that are no longer buffered ahead.
    pub fn consumed(&self) -> u64 {
        self.read.saturating_sub(self.buf.len() as u64)
    }

    /// Where the lines not returned start.
    pub fn edge(&self) -> u64 {
        self.start
    }

    /// The line after those returned, reading at most ALLOW more bytes.
    pub fn next_line(&mut self, mut allow: u64) -> io::Result<Next> {
        if self.start >= self.hi {
            return Ok(Next::End);
        }
        let end = loop {
            if let Some(end) = self.end {
                break Some(end);
            }
            if let Some(i) = memchr::memchr(b'\n', &self.buf) {
                break Some(self.mid + i as u64);
            }
            let high = self.mid + self.buf.len() as u64;
            if high >= self.hi {
                break None;
            }
            let want = self.chunk.max(self.buf.len() as u64).min(self.hi - high).min(allow);
            if want == 0 {
                return Ok(Next::Short(Frame::Beyond(high)));
            }
            allow -= want;
            self.buf.extend(read_at(self.file, high, want, &mut self.read)?);
        };
        let start = self.start;
        let Some(end) = end else {
            self.advance(self.hi);
            return Ok(Next::Unended);
        };
        let span = Span { start, len: end - start };
        let long = span.len > self.keep.whole;
        let want = if long { self.keep.head.min(span.len) } else { span.len };
        let Some(bytes) = self.assemble((start, want), allow)? else {
            return Ok(Next::Short(Frame::At(end)));
        };
        self.advance(end + 1);
        Ok(if long { Next::Long(span, bytes) } else { Next::Line(RawLine { start, bytes }) })
    }

    /// The bytes of [START, START + WANT), reading the part before `mid`,
    /// which `buf` does not hold, if ALLOW covers it.
    fn assemble(&mut self, (start, want): (u64, u64), allow: u64) -> io::Result<Option<Vec<u8>>> {
        let end = start + want;
        let lack = end.min(self.mid) - start;
        if lack > allow {
            return Ok(None);
        }
        let mut bytes = if lack > 0 { read_at(self.file, start, lack, &mut self.read)? } else { Vec::new() };
        let held = index(end.saturating_sub(self.mid)).min(self.buf.len());
        bytes.extend_from_slice(&self.buf[..held]);
        Ok(Some(bytes))
    }

    /// Past what lies before NEXT, where the next line starts.
    fn advance(&mut self, next: u64) {
        let drop = index(next - self.mid).min(self.buf.len());
        self.buf.drain(..drop);
        (self.start, self.mid, self.end) = (next, next, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const ALL: Keep = Keep { whole: u64::MAX, head: 0 };

    fn file_of(text: &[u8]) -> File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(text).unwrap();
        file
    }

    /// What a reader gives, as (start, bytes or the head, whether long).
    fn shape(next: Next) -> Option<(u64, Vec<u8>, &'static str)> {
        match next {
            Next::Line(line) => Some((line.start, line.bytes, "line")),
            Next::Long(span, head) => Some((span.start, head, "long")),
            Next::Unended => Some((0, Vec::new(), "unended")),
            Next::Short(_) | Next::End => None,
        }
    }

    fn backward(file: &File, range: (u64, u64), ended: bool, keep: Keep) -> Vec<(u64, Vec<u8>, &'static str)> {
        let mut lines = Backward::new(file, range, ended, None, keep);
        std::iter::from_fn(|| shape(lines.next_line(u64::MAX).unwrap())).collect()
    }

    fn forward(file: &File, range: (u64, u64), keep: Keep) -> Vec<(u64, Vec<u8>, &'static str)> {
        let mut lines = Forward::new(file, range, None, keep);
        std::iter::from_fn(|| shape(lines.next_line(u64::MAX).unwrap())).collect()
    }

    #[test]
    fn both_ways_give_the_same_lines() {
        let file = file_of(b"a\n\nccc\ndd\n");
        let mut back = backward(&file, (0, 10), true, ALL);
        back.reverse();
        assert_eq!(back, forward(&file, (0, 10), ALL));
        let line = |start, text: &[u8]| (start, text.to_vec(), "line");
        assert_eq!(back, vec![line(0, b"a"), line(2, b""), line(3, b"ccc"), line(7, b"dd")]);
        assert_eq!(backward(&file, (3, 7), true, ALL), vec![line(3, b"ccc")]);
    }

    #[test]
    fn lines_longer_than_a_chunk_come_whole_when_kept() {
        let long = vec![b'x'; usize::try_from(CHUNK).unwrap() * 3 + 17];
        let mut text = b"head\n".to_vec();
        text.extend_from_slice(&long);
        text.extend_from_slice(b"\ntail\n");
        let file = file_of(&text);
        let size = text.len() as u64;
        let back = backward(&file, (0, size), true, ALL);
        assert_eq!(back.len(), 3);
        assert_eq!(back[1], (5, long.clone(), "line"));
        let fwd = forward(&file, (0, size), ALL);
        assert_eq!(fwd[1], (5, long, "line"));
        assert_eq!(fwd[2].1, b"tail");
    }

    #[test]
    fn longer_lines_come_framed_with_their_head() {
        let mut text = b"head\n".to_vec();
        text.extend(std::iter::repeat_n(b'x', 1 << 20));
        text.extend_from_slice(b"\ntail\n");
        let file = file_of(&text);
        let size = text.len() as u64;
        let keep = Keep { whole: 1000, head: 7 };
        let mut back = backward(&file, (0, size), true, keep);
        back.reverse();
        assert_eq!(back, forward(&file, (0, size), keep));
        assert_eq!(back[1], (5, b"xxxxxxx".to_vec(), "long"));
        assert_eq!((back[0].2, back[2].2), ("line", "line"));
    }

    #[test]
    fn a_line_being_written_comes_unended_and_unread() {
        let file = file_of(b"one\ntwo\npart");
        assert!(!ends_line(&file, 12, &mut 0).unwrap());
        assert!(ends_line(&file, 8, &mut 0).unwrap());
        let back = backward(&file, (0, 12), false, ALL);
        assert_eq!(back[0], (0, Vec::new(), "unended"));
        assert_eq!(back[1], (4, b"two".to_vec(), "line"));
        assert_eq!(forward(&file, (0, 12), ALL)[2], (0, Vec::new(), "unended"));
    }

    /// Framing resumes where the last reader stopped, every call within
    /// what it allows, in both directions.
    #[test]
    fn framing_resumes_across_readers_within_each_allowance() {
        let mut text = b"head\n".to_vec();
        text.extend(std::iter::repeat_n(b'x', 100_000));
        text.extend_from_slice(b"\ntail\n");
        let file = file_of(&text);
        let size = text.len() as u64;
        let keep = Keep { whole: 4000, head: 16 };
        // Up: past "tail", then the long line a little at a time.
        let mut lines = Backward::new(&file, (0, size), true, None, keep);
        assert!(matches!(lines.next_line(5000).unwrap(), Next::Line(line) if line.bytes == b"tail"));
        let (end, ended) = lines.edge();
        let mut frame = None;
        let mut calls = 0;
        let found = loop {
            let mut lines = Backward::new(&file, (0, end), ended, frame, keep);
            calls += 1;
            match lines.next_line(3000).unwrap() {
                Next::Short(next) => frame = Some(next),
                Next::Long(span, head) => break (span, head, lines.edge()),
                _ => panic!("a long line"),
            }
            assert!(lines.read <= 3000);
        };
        assert_eq!((found.0, found.1.as_slice(), found.2), (Span { start: 5, len: 100_000 }, &b"xxxxxxxxxxxxxxxx"[..], (5, true)));
        assert!(calls > 30);
        // Down: the same line from its start.
        let mut frame = None;
        let found = loop {
            let mut lines = Forward::new(&file, (5, size), frame, keep);
            match lines.next_line(3000).unwrap() {
                Next::Short(next) => frame = Some(next),
                Next::Long(span, _) => break (span, lines.edge()),
                _ => panic!("a long line"),
            }
            assert!(lines.read <= 3000);
        };
        assert_eq!(found, (Span { start: 5, len: 100_000 }, 100_006));
    }

    #[test]
    fn reading_stops_at_what_is_allowed() {
        let mut text = vec![b'x'; 1 << 20];
        text.extend_from_slice(b"\nend\n");
        let file = file_of(&text);
        let size = text.len() as u64;
        let mut back = Backward::new(&file, (0, size), true, None, ALL);
        assert!(matches!(back.next_line(10).unwrap(), Next::Line(line) if line.bytes == b"end"));
        assert_eq!(back.read, 10, "no more than allowed is read ahead");
        let before = back.read;
        assert!(matches!(back.next_line(1000).unwrap(), Next::Short(Frame::Beyond(_))));
        assert!(back.read - before <= 1000);
        let mut fwd = Forward::new(&file, (0, size), None, ALL);
        assert!(matches!(fwd.next_line(4096).unwrap(), Next::Short(Frame::Beyond(4096))));
        assert_eq!(fwd.read, 4096);
    }
}

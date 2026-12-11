//! Pure incremental OBJ geometry parser shared by the native GPU model
//! renderer and Gnosis scene validation.
//!
//! Semantics match Gnosis's validator and stored face indices:
//! - `#` starts a comment; only `v` and `f` lines matter (`vt`, `vn`, `o`,
//!   `g`, `usemtl`, `s`, `mtllib` are ignored).
//! - `v` takes the first three numbers; each must match strict syntax
//!   `[-+]?(D+(.D*)?|.D+)([eE][-+]?D+)?` and satisfy `|n| <= 1e6`.
//! - `f` takes the position index before the first `/` of each reference: a
//!   decimal integer, 1-based when positive, relative to the vertices defined
//!   so far when negative. A polygon `p0..pk` becomes the file-order fan
//!   `(p0, pi, pi+1)`; faces are numbered from 0 in that order.

use std::fmt;

/// Largest OBJ file accepted (Gnosis's 100 MB limit).
pub const MAX_OBJ_FILE_BYTES: u64 = 100_000_000;

/// Largest absolute coordinate accepted.
const MAX_COORDINATE: f64 = 1_000_000.0;

/// Read granularity; also how often a load checks for cancellation.
pub const READ_CHUNK: usize = 1 << 20;

/// Bytes parsed between two cancellation polls, however they split into
/// lines and words.
pub const SCAN_WINDOW: usize = READ_CHUNK;

/// Lines, words or triangles handled between two cancellation polls.
const CHECK_EVERY: usize = 1 << 16;

/// Longest prefix of an offending word an error quotes.
const QUOTED_BYTES: usize = 32;

/// Significant digits a number keeps: 768 covers every binary64 halfway point.
pub const MAX_SIGNIFICANT: usize = 800;

/// Exponent ceiling where magnitude over- or underflows for any mantissa.
const MAX_EXPONENT: i64 = 1_000_000_000_000;

/// One parsed mesh: original vertices and file-order fan triangles.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjMesh {
    pub vertices: Vec<[f64; 3]>,
    pub triangles: Vec<[u32; 3]>,
}

/// Remaining vertex/triangle allowance for one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjLimits {
    pub max_vertices: usize,
    pub max_triangles: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjError {
    ShortVertex { line: usize },
    BadNumber { line: usize, text: String },
    NumberOutOfBounds { line: usize },
    ShortFace { line: usize },
    BadIndex { line: usize, text: String },
    IndexOutOfRange { line: usize },
    NotUtf8 { line: usize },
    TooManyVertices { max: usize },
    TooManyTriangles { max: usize },
    NoTriangles,
    TooLarge,
    NotRegular,
    DigestMismatch,
    Cancelled,
    Io(String),
}

impl fmt::Display for ObjError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ShortVertex { line } => {
                write!(f, "line {line}: OBJ vertex requires three coordinates")
            }
            Self::BadNumber { line, text } => {
                write!(f, "line {line}: invalid OBJ number {text:?}")
            }
            Self::NumberOutOfBounds { line } => write!(f, "line {line}: OBJ number out of bounds"),
            Self::ShortFace { line } => write!(f, "line {line}: OBJ face requires three vertices"),
            Self::BadIndex { line, text } => write!(f, "line {line}: invalid OBJ index {text:?}"),
            Self::IndexOutOfRange { line } => write!(f, "line {line}: OBJ index outside vertices"),
            Self::NotUtf8 { line } => write!(f, "line {line}: OBJ is not valid UTF-8"),
            Self::TooManyVertices { max } => write!(f, "OBJ exceeds {max} vertices"),
            Self::TooManyTriangles { max } => write!(f, "OBJ exceeds {max} triangles"),
            Self::NoTriangles => write!(f, "OBJ contains no triangles"),
            Self::TooLarge => write!(
                f,
                "OBJ exceeds its byte allowance (at most {MAX_OBJ_FILE_BYTES} per file)"
            ),
            Self::NotRegular => write!(f, "OBJ is not a regular file"),
            Self::DigestMismatch => write!(f, "OBJ digest mismatch"),
            Self::Cancelled => write!(f, "model load cancelled"),
            Self::Io(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ObjError {}

/// The first bytes of a word, kept for an error message.
#[derive(Default)]
struct Quote {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Quote {
    fn clear(&mut self) {
        self.bytes.clear();
        self.truncated = false;
    }

    fn push(&mut self, byte: u8) {
        if self.bytes.len() < QUOTED_BYTES + 3 {
            self.bytes.push(byte);
        } else {
            self.truncated = true;
        }
    }

    fn text(&self) -> String {
        let cut = self.truncated || self.bytes.len() > QUOTED_BYTES;
        let mut end = self.bytes.len();
        if cut {
            end = QUOTED_BYTES;
            while end > 0 && std::str::from_utf8(&self.bytes[..end]).is_err() {
                end -= 1;
            }
        }
        let mut text = String::from_utf8_lossy(&self.bytes[..end]).into_owned();
        if cut {
            text.push('…');
        }
        text
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum NumberPart {
    #[default]
    Start,
    Int,
    Frac,
    ExpStart,
    ExpSign,
    Exp,
    Bad,
}

/// One number word, checked and reduced as its bytes arrive in bounded state.
#[derive(Default)]
struct NumberWord {
    quote: Quote,
    part: NumberPart,
    negative: bool,
    mantissa_digits: u64,
    frac_digits: u64,
    significant: Vec<u8>,
    significant_count: u64,
    sticky: bool,
    exp_negative: bool,
    exp: i64,
}

impl NumberWord {
    fn clear(&mut self) {
        self.quote.clear();
        self.part = NumberPart::Start;
        self.negative = false;
        self.mantissa_digits = 0;
        self.frac_digits = 0;
        self.significant.clear();
        self.significant_count = 0;
        self.sticky = false;
        self.exp_negative = false;
        self.exp = 0;
    }

    fn mantissa_digit(&mut self, digit: u8) {
        self.mantissa_digits += 1;
        if self.significant_count == 0 && digit == b'0' {
            return;
        }
        self.significant_count += 1;
        if self.significant.len() < MAX_SIGNIFICANT {
            self.significant.push(digit);
        } else if digit != b'0' {
            self.sticky = true;
        }
    }

    fn push(&mut self, byte: u8) {
        use NumberPart::{Bad, Exp, ExpSign, ExpStart, Frac, Int, Start};
        self.quote.push(byte);
        self.part = match (self.part, byte) {
            (Start, b'+' | b'-') => {
                self.negative = byte == b'-';
                Int
            }
            (Start | Int, b'0'..=b'9') => {
                self.mantissa_digit(byte);
                Int
            }
            (Start | Int, b'.') => Frac,
            (Frac, b'0'..=b'9') => {
                self.mantissa_digit(byte);
                self.frac_digits += 1;
                Frac
            }
            (Int | Frac, b'e' | b'E') => ExpStart,
            (ExpStart, b'+' | b'-') => {
                self.exp_negative = byte == b'-';
                ExpSign
            }
            (ExpStart | ExpSign | Exp, b'0'..=b'9') => {
                self.exp = (self.exp * 10 + i64::from(byte - b'0')).min(MAX_EXPONENT);
                Exp
            }
            _ => Bad,
        };
    }

    fn parse_significant(&self, line: usize) -> Result<f64, ObjError> {
        use std::fmt::Write;
        if self.significant_count == 0 {
            return Ok(if self.negative { -0.0 } else { 0.0 });
        }
        let dropped = (self.significant_count - self.significant.len() as u64) as i64;
        let signed_exp = if self.exp_negative { -self.exp } else { self.exp };
        let exp = signed_exp - self.frac_digits as i64 + dropped - i64::from(self.sticky);
        let mut text = String::with_capacity(self.significant.len() + 24);
        if self.negative {
            text.push('-');
        }
        for &digit in &self.significant {
            text.push(char::from(digit));
        }
        if self.sticky {
            text.push('1');
        }
        let _ = write!(text, "e{exp}");
        text.parse::<f64>().map_err(|_| ObjError::BadNumber {
            line,
            text: self.quote.text(),
        })
    }

    fn value(&self, line: usize) -> Result<f64, ObjError> {
        if !matches!(
            self.part,
            NumberPart::Int | NumberPart::Frac | NumberPart::Exp
        ) || self.mantissa_digits == 0
        {
            return Err(ObjError::BadNumber {
                line,
                text: self.quote.text(),
            });
        }
        let value = self.parse_significant(line)?;
        if !value.is_finite() || value.abs() > MAX_COORDINATE {
            return Err(ObjError::NumberOutOfBounds { line });
        }
        Ok(value)
    }
}

/// Parse one OBJ coordinate number with Gnosis's strict syntax and `|n| <= 1e6`.
///
/// # Errors
/// Returns [`ObjError::BadNumber`] or [`ObjError::NumberOutOfBounds`].
pub fn parse_number(text: &str, line: usize) -> Result<f64, ObjError> {
    let mut word = NumberWord::default();
    for &byte in text.as_bytes() {
        word.push(byte);
    }
    word.value(line)
}

/// One face reference (`7`, `7/1`, `-2//3`), checked as its bytes arrive.
#[derive(Default)]
struct IndexWord {
    quote: Quote,
    past_index: bool,
    len: usize,
    negative: bool,
    digits: usize,
    significant: u32,
    magnitude: i64,
    bad: bool,
}

impl IndexWord {
    fn clear(&mut self) {
        self.quote.clear();
        self.past_index = false;
        self.len = 0;
        self.negative = false;
        self.digits = 0;
        self.significant = 0;
        self.magnitude = 0;
        self.bad = false;
    }

    fn push(&mut self, byte: u8) {
        if self.past_index {
            return;
        }
        if byte == b'/' {
            self.past_index = true;
            return;
        }
        self.quote.push(byte);
        self.len += 1;
        match byte {
            b'-' if self.len == 1 => self.negative = true,
            b'0'..=b'9' => {
                self.digits += 1;
                if self.significant > 0 || byte != b'0' {
                    self.significant = self.significant.saturating_add(1);
                    if self.significant <= 18 {
                        self.magnitude = self.magnitude * 10 + i64::from(byte - b'0');
                    }
                }
            }
            _ => self.bad = true,
        }
    }

    fn resolve(&self, count: usize, line: usize) -> Result<u32, ObjError> {
        if self.bad || self.digits == 0 {
            return Err(ObjError::BadIndex {
                line,
                text: self.quote.text(),
            });
        }
        if self.significant > 18 {
            return Err(ObjError::IndexOutOfRange { line });
        }
        let n = if self.negative {
            -self.magnitude
        } else {
            self.magnitude
        };
        let count = count as i64;
        let resolved = if n > 0 { n - 1 } else { count + n };
        if n == 0 || resolved < 0 || resolved >= count {
            return Err(ObjError::IndexOutOfRange { line });
        }
        Ok(resolved as u32)
    }
}

/// Parse OBJ `bytes` within `limits`.
///
/// # Errors
/// Returns an [`ObjError`] when syntax, UTF-8, or resource limits fail.
pub fn parse_obj(bytes: &[u8], limits: ObjLimits) -> Result<ObjMesh, ObjError> {
    parse_obj_cancellable(bytes, limits, &|| false)
}

/// [`parse_obj`], polling `cancelled` at bounded intervals.
///
/// # Errors
/// Returns [`ObjError::Cancelled`] when `cancelled` fires, or a parse/limit error.
pub fn parse_obj_cancellable(
    bytes: &[u8],
    limits: ObjLimits,
    cancelled: &dyn Fn() -> bool,
) -> Result<ObjMesh, ObjError> {
    let mut parser = ObjParser::new(limits);
    parser.feed(bytes, cancelled)?;
    parser.finish(cancelled)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Record {
    Keyword,
    Vertex(usize),
    Face,
    Ignored,
}

/// Incremental byte-level OBJ parser fed chunks as a file is read.
pub struct ObjParser {
    limits: ObjLimits,
    vertices: Vec<[f64; 3]>,
    triangles: Vec<[u32; 3]>,
    polygon: Vec<u32>,
    line: usize,
    work: usize,
    scanned: usize,
    split_char: Vec<u8>,
    record: Record,
    skipping: bool,
    in_word: bool,
    keyword: u8,
    point: [f64; 3],
    max_refs: usize,
    number: NumberWord,
    index: IndexWord,
}

impl ObjParser {
    #[must_use]
    pub fn new(limits: ObjLimits) -> Self {
        Self {
            limits,
            vertices: Vec::new(),
            triangles: Vec::new(),
            polygon: Vec::new(),
            line: 1,
            work: 0,
            scanned: 0,
            split_char: Vec::new(),
            record: Record::Keyword,
            skipping: false,
            in_word: false,
            keyword: 0,
            point: [0.0; 3],
            max_refs: 0,
            number: NumberWord::default(),
            index: IndexWord::default(),
        }
    }

    fn tick(&mut self, units: usize, cancelled: &dyn Fn() -> bool) -> Result<(), ObjError> {
        self.work += units;
        if self.work >= CHECK_EVERY {
            self.work = 0;
            if cancelled() {
                return Err(ObjError::Cancelled);
            }
        }
        Ok(())
    }

    /// Parse `chunk`, polling `cancelled` every [`SCAN_WINDOW`] bytes.
    ///
    /// # Errors
    /// Returns [`ObjError`] on syntax, UTF-8, limit, or cancellation failure.
    pub fn feed(&mut self, mut chunk: &[u8], cancelled: &dyn Fn() -> bool) -> Result<(), ObjError> {
        while !chunk.is_empty() {
            let allowance = SCAN_WINDOW - self.scanned;
            let (window, rest) = chunk.split_at(allowance.min(chunk.len()));
            self.feed_window(window, cancelled)?;
            chunk = rest;
        }
        Ok(())
    }

    /// Finish the last line and return the parsed mesh.
    ///
    /// # Errors
    /// Returns [`ObjError`] on trailing invalid UTF-8, empty mesh, or syntax/limit failure.
    pub fn finish(mut self, cancelled: &dyn Fn() -> bool) -> Result<ObjMesh, ObjError> {
        if !self.split_char.is_empty() {
            return Err(ObjError::NotUtf8 { line: self.line });
        }
        self.skipping = false;
        self.end_line(cancelled)?;
        if self.triangles.is_empty() {
            return Err(ObjError::NoTriangles);
        }
        Ok(ObjMesh {
            vertices: self.vertices,
            triangles: self.triangles,
        })
    }

    fn feed_window(&mut self, window: &[u8], cancelled: &dyn Fn() -> bool) -> Result<(), ObjError> {
        let joined;
        let bytes = if self.split_char.is_empty() {
            window
        } else {
            let mut start = std::mem::take(&mut self.split_char);
            start.extend_from_slice(window);
            joined = start;
            &joined[..]
        };
        let (valid, invalid) = match std::str::from_utf8(bytes) {
            Ok(_) => (bytes.len(), false),
            Err(e) if e.error_len().is_none() => (e.valid_up_to(), false),
            Err(e) => (e.valid_up_to(), true),
        };
        self.parse_bytes(&bytes[..valid], cancelled)?;
        if invalid {
            return Err(ObjError::NotUtf8 { line: self.line });
        }
        self.split_char.extend_from_slice(&bytes[valid..]);
        self.scanned += window.len();
        if self.scanned >= SCAN_WINDOW {
            self.scanned -= SCAN_WINDOW;
            if cancelled() {
                return Err(ObjError::Cancelled);
            }
        }
        Ok(())
    }

    fn parse_bytes(
        &mut self,
        mut bytes: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), ObjError> {
        while let Some((&byte, rest)) = bytes.split_first() {
            if self.skipping {
                match bytes.iter().position(|b| *b == b'\n') {
                    Some(end) => {
                        self.skipping = false;
                        bytes = &bytes[end..];
                        continue;
                    }
                    None => return Ok(()),
                }
            }
            bytes = rest;
            match byte {
                b'\n' => self.end_line(cancelled)?,
                b'#' => {
                    self.end_word()?;
                    self.skipping = true;
                }
                b' ' | b'\t' | b'\r' => self.end_word()?,
                _ => self.word_byte(byte, cancelled)?,
            }
        }
        Ok(())
    }

    fn start_word(&mut self, byte: u8, cancelled: &dyn Fn() -> bool) -> Result<bool, ObjError> {
        self.in_word = true;
        self.tick(1, cancelled)?;
        match self.record {
            Record::Keyword => {
                self.keyword = byte;
                return Ok(true);
            }
            Record::Vertex(_) => self.number.clear(),
            Record::Face => {
                if self.polygon.len() == self.max_refs {
                    return Err(ObjError::TooManyTriangles {
                        max: self.limits.max_triangles,
                    });
                }
                self.index.clear();
            }
            Record::Ignored => {}
        }
        Ok(false)
    }

    fn word_byte(&mut self, byte: u8, cancelled: &dyn Fn() -> bool) -> Result<(), ObjError> {
        if !self.in_word && self.start_word(byte, cancelled)? {
            return Ok(());
        }
        match self.record {
            Record::Keyword => {
                self.in_word = false;
                self.record = Record::Ignored;
                self.skipping = true;
            }
            Record::Vertex(_) => self.number.push(byte),
            Record::Face => self.index.push(byte),
            Record::Ignored => {}
        }
        Ok(())
    }

    fn end_keyword(&mut self) {
        self.record = match self.keyword {
            b'v' => Record::Vertex(0),
            b'f' => {
                self.polygon.clear();
                self.max_refs = self
                    .limits
                    .max_triangles
                    .saturating_sub(self.triangles.len())
                    .saturating_add(2);
                Record::Face
            }
            _ => {
                self.skipping = true;
                Record::Ignored
            }
        };
    }

    fn end_vertex_coord(&mut self, filled: usize) -> Result<(), ObjError> {
        self.point[filled] = self.number.value(self.line)?;
        if filled < 2 {
            self.record = Record::Vertex(filled + 1);
            return Ok(());
        }
        if self.vertices.len() >= self.limits.max_vertices {
            return Err(ObjError::TooManyVertices {
                max: self.limits.max_vertices,
            });
        }
        self.vertices.push(self.point);
        self.record = Record::Ignored;
        self.skipping = true;
        Ok(())
    }

    fn end_word(&mut self) -> Result<(), ObjError> {
        if !self.in_word {
            return Ok(());
        }
        self.in_word = false;
        match self.record {
            Record::Keyword => self.end_keyword(),
            Record::Vertex(filled) => self.end_vertex_coord(filled)?,
            Record::Face => {
                let index = self.index.resolve(self.vertices.len(), self.line)?;
                self.polygon.push(index);
            }
            Record::Ignored => {}
        }
        Ok(())
    }

    fn end_line(&mut self, cancelled: &dyn Fn() -> bool) -> Result<(), ObjError> {
        self.end_word()?;
        let line = self.line;
        match self.record {
            Record::Vertex(_) => return Err(ObjError::ShortVertex { line }),
            Record::Face => {
                if self.polygon.len() < 3 {
                    return Err(ObjError::ShortFace { line });
                }
                for i in 1..self.polygon.len() - 1 {
                    self.triangles
                        .push([self.polygon[0], self.polygon[i], self.polygon[i + 1]]);
                    self.tick(1, cancelled)?;
                }
            }
            Record::Keyword | Record::Ignored => {}
        }
        self.line += 1;
        self.record = Record::Keyword;
        self.skipping = false;
        self.tick(1, cancelled)
    }
}

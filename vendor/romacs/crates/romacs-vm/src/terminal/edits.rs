//! Byte edits and batches that keep surviving terminal text in the buffer.

use std::ops::Range;

use crate::annotations::AnnotatedBuffer;
use crate::coordinates::ByteOffset;
use super::sideband::{TerminalLinkRun, TerminalSideband};
use super::style::{TerminalCursorShape, TerminalPalette, TerminalStyleRun};

/// What `TerminalHost::publication` hands the VM for one session.
pub enum TerminalPublication {
    /// No new revision is ready yet.
    Pending,
    /// The helper ended; keep the last text and repaint its mode line.
    Disconnected,
    /// One committed revision of grid edits and metadata.
    Delta(Box<TerminalBatch>),
}

/// Both grid updates and metadata committed under one conversation revision.
#[derive(Clone, Debug)]
pub struct TerminalBatch {
    pub base: u64,
    pub revision: u64,
    pub alternate_screen: bool,
    pub screen_gen: u64,
    pub cursor_shape: TerminalCursorShape,
    pub default_colors: [Option<[u8; 3]>; 2],
    pub palette: TerminalPalette,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub bell: u64,
    pub clipboard: Option<String>,
    pub sideband: TerminalSideband,
    pub grids: Vec<TerminalDelta>,
}

impl TerminalBatch {
    /// Construct a full-screen replacement batch (base 0) for tests or resets.
    #[must_use]
    pub fn full(revision: u64, text: impl Into<String>, cursor_byte: usize, screen_start_byte: usize) -> Self {
        Self {
            base: 0,
            revision,
            alternate_screen: false,
            screen_gen: 0,
            cursor_shape: TerminalCursorShape::Block,
            default_colors: [None; 2],
            palette: std::sync::Arc::from([]),
            title: None,
            cwd: None,
            bell: 0,
            clipboard: None,
            sideband: TerminalSideband::default(),
            grids: vec![TerminalDelta {
                edits: vec![TerminalEdit { bytes: 0..0, text: text.into() }],
                keep_styles: 0..0,
                styles: Vec::new(),
                links: Vec::new(),
                cursor_byte,
                screen_start_byte,
                alternate_screen: false,
            }],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalEdit {
    /// Byte range in the previous transcript.
    pub bytes: Range<usize>,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct TerminalDelta {
    pub edits: Vec<TerminalEdit>,
    /// Retain old styles in this byte range; it becomes the new prefix.
    pub keep_styles: Range<usize>,
    /// Changed styles in the new transcript's coordinates.
    pub styles: Vec<TerminalStyleRun>,
    /// Hyperlinks from `keep_styles.len()` on, in the new transcript's coordinates.
    pub links: Vec<TerminalLinkRun>,
    pub cursor_byte: usize,
    pub screen_start_byte: usize,
    pub alternate_screen: bool,
}

impl TerminalDelta {
    pub(crate) fn validate(&self, text: &AnnotatedBuffer) -> Result<usize, String> {
        let old_len = text.len_bytes();
        let mut len = old_len;
        let mut end = 0;
        for edit in &self.edits {
            if edit.bytes.start < end || edit.bytes.start > edit.bytes.end {
                return Err("Overlapping terminal edits".into());
            }
            text.char_of_byte(ByteOffset(edit.bytes.start))?;
            text.char_of_byte(ByteOffset(edit.bytes.end))?;
            len = len
                .checked_sub(edit.bytes.len())
                .and_then(|n| n.checked_add(edit.text.len()))
                .ok_or("Invalid terminal edit length")?;
            end = edit.bytes.end;
        }
        let mut intermediate = old_len;
        for edit in self.edits.iter().rev() {
            intermediate = intermediate - edit.bytes.len() + edit.text.len();
            u32::try_from(intermediate).map_err(|_| "Terminal edit exceeds the buffer byte limit")?;
        }
        if u32::try_from(len).is_err()
            || self.screen_start_byte > self.cursor_byte
            || self.cursor_byte > len
            || self.keep_styles.start > self.keep_styles.end
            || self.keep_styles.end > old_len
        {
            return Err("Invalid terminal coordinates".into());
        }
        self.validate_positions(text)?;
        Ok(len)
    }

    fn validate_positions(&self, text: &AnnotatedBuffer) -> Result<(), String> {
        let mut positions = Positions::new(&self.edits, text);
        positions.check(self.screen_start_byte)?;
        positions.check(self.cursor_byte)?;
        positions = Positions::new(&self.edits, text);
        let mut end = self.keep_styles.len();
        for run in &self.styles {
            if end > run.bytes.start || run.bytes.start >= run.bytes.end {
                return Err("Invalid terminal style range".into());
            }
            positions.check(run.bytes.start)?;
            positions.check(run.bytes.end)?;
            end = run.bytes.end;
        }
        positions = Positions::new(&self.edits, text);
        end = self.keep_styles.len();
        for run in &self.links {
            if end > run.bytes.start || run.bytes.start >= run.bytes.end {
                return Err("Invalid terminal hyperlink range".into());
            }
            positions.check(run.bytes.start)?;
            positions.check(run.bytes.end)?;
            end = run.bytes.end;
        }
        Ok(())
    }
}

/// Monotone boundary queries in the new text before any edit is applied.
struct Positions<'a> {
    text: &'a AnnotatedBuffer,
    edits: std::slice::Iter<'a, TerminalEdit>,
    next: Option<&'a TerminalEdit>,
    old: usize,
    new: usize,
}

impl<'a> Positions<'a> {
    fn new(edits: &'a [TerminalEdit], text: &'a AnnotatedBuffer) -> Self {
        let mut edits = edits.iter();
        let next = edits.next();
        Self { text, edits, next, old: 0, new: 0 }
    }

    fn check(&mut self, at: usize) -> Result<(), String> {
        while let Some(edit) = self.next {
            let start = self.new + edit.bytes.start - self.old;
            if at < start {
                break;
            }
            let end = start + edit.text.len();
            if at <= end {
                return edit
                    .text
                    .is_char_boundary(at - start)
                    .then_some(())
                    .ok_or_else(|| "Terminal coordinate splits a character".into());
            }
            (self.old, self.new) = (edit.bytes.end, end);
            self.next = self.edits.next();
        }
        self.text.char_of_byte(ByteOffset(self.old + at - self.new)).map(drop)
    }
}

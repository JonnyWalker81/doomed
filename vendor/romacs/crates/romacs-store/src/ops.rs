//! Ops: every change to a buffer, as plain data (byte positions, text,
//! handles, ids; no pointers). A buffer's log keeps them by version, so an
//! op is named by `(buffer, version)`.

use crate::anchors::{AnchorId, Bias};
use crate::overlays::OverlayId;
use crate::props::{DisplayKey, FaceKey, InvisibleKey, Key, PropSet, Typed};
use crate::recode::Recode;
use crate::text::Piece;
use std::ops::Range;
use std::sync::Arc;

/// Property runs an op carries, shared: cloning an op costs the same
/// whatever its runs, so the log and a transaction copy no page.
pub type PropRuns<V> = Arc<[(usize, PropSet<V>)]>;

/// An insertion.
#[derive(Clone, Debug)]
pub struct Insert<V> {
    pub at: usize,
    pub piece: Piece,
    /// The inserted text's property runs (lengths sum to the piece's).
    pub props: PropRuns<V>,
    /// GNU's `insert-before-markers`: every marker at AT moves past it.
    pub before_markers: bool,
    /// Whether point at AT moves past the text (GNU inserts at point).
    pub moves_point: bool,
}

/// A change to text properties over a range.
#[derive(Clone, Debug)]
pub enum PropEdit<V> {
    /// `put-text-property`.
    Put { key: Key, value: V, typed: Typed },
    /// `remove-text-properties` / `remove-list-of-text-properties`; shared,
    /// as runs are, so cloning an op is O(1).
    Remove { keys: Arc<[Key]> },
    /// `set-text-properties`, or a restore: these runs over the range.
    Set { runs: PropRuns<V> },
}

/// A change to an overlay's geometry or typed fields. Its plist is the
/// VM's; the VM sends `Evaporate` and `Invisible` when `overlay-put` (or a
/// category) changes what they read.
#[derive(Clone, Debug)]
pub enum OverlayEdit {
    Make {
        range: Range<usize>,
        front_advance: bool,
        rear_advance: bool,
        /// The buffer it belongs to, as the VM names it.
        owner: u32,
    },
    Move {
        range: Range<usize>,
    },
    Delete,
    Evaporate(bool),
    Invisible(Option<InvisibleKey>),
    Face(Option<FaceKey>),
    Display(Option<DisplayKey>),
    ClearOwner(u32),
}

/// One change to a buffer.
#[derive(Clone, Debug)]
pub enum Op<V> {
    Insert(Insert<V>),
    /// Delete RANGE. KEEP asks for the removed text and runs in the
    /// `Delta` (the VM's undo is on); without it neither is built.
    Delete {
        range: Range<usize>,
        keep: bool,
    },
    Props {
        range: Range<usize>,
        edit: PropEdit<V>,
    },
    /// Place a marker, or take it out of the buffer (None).
    Marker {
        id: AnchorId,
        at: Option<(usize, Bias)>,
    },
    Overlay {
        id: OverlayId,
        edit: OverlayEdit,
    },
    /// Replace RANGE with a same-byte-length PIECE without moving markers,
    /// overlays, or text properties (GNU's in-place character overwrite).
    Overwrite {
        range: Range<usize>,
        piece: Piece,
    },
    /// `set-buffer-multibyte` over the whole text: every position moves
    /// with the character it was at.
    SetMultibyte(Recode),
}

/// The positional shadow of a text op: what readers map ranges over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Ins {
        at: usize,
        len: usize,
    },
    Del {
        at: usize,
        len: usize,
    },
    Overwrite {
        at: usize,
        len: usize,
    },
    /// The whole text read again (`set-buffer-multibyte`): no offset from
    /// before it means anything after it.
    Recode,
}

impl<V> Op<V> {
    /// The text change the op makes, if any.
    pub fn change(&self) -> Option<Change> {
        match self {
            Op::Insert(i) => Some(Change::Ins {
                at: i.at,
                len: i.piece.len(),
            }),
            Op::Delete { range, .. } => Some(Change::Del {
                at: range.start,
                len: range.len(),
            }),
            Op::Overwrite { range, .. } => Some(Change::Overwrite {
                at: range.start,
                len: range.len(),
            }),
            Op::SetMultibyte(_) => Some(Change::Recode),
            _ => None,
        }
    }
}

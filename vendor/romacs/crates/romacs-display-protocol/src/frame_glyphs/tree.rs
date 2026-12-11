//! One row's piece of a reply tree as the renderer draws it in its
//! stretch (`FrameGlyph::Stretch`'s `tree`): `romacs_layout_input`'s
//! connector with its colours resolved; and the midline rule a
//! `(space ... :rule STYLE)` draws in its stretch (`FrameGlyph::Stretch`'s
//! `rule`), in its face's foreground.

use crate::types::Color;

/// The mark at a row's node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TreeNodeKind {
    #[default]
    None,
    /// An unread message: a filled dot.
    Filled,
    /// A read message: a ring.
    Ring,
    /// A search or filter hit: a larger dot with a halo.
    Match,
}

/// A row's tree connector: lanes `step_px` apart from the stretch's left
/// edge, its node in `lane`, its parent's in `parent` (the same lane for a
/// single reply), `rails` the lanes crossing the whole row and `active_rails`
/// those of them, or of the parent's rail and the stem, lit as the
/// selected row's path.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TreeConnector {
    pub step_px: u16,
    pub lane: u16,
    pub parent: Option<u16>,
    /// Whether the parent's rail goes on below this row.
    pub cont: bool,
    /// Whether a stem runs from the node to the row's bottom.
    pub child: bool,
    pub rails: u64,
    pub active_rails: u64,
    /// Whether the connector from the parent into the node is lit.
    pub active_branch: bool,
    pub node: TreeNodeKind,
    pub rail_color: Color,
    pub active_color: Color,
    pub node_color: Color,
}

impl TreeConnector {
    /// Whether lane LANE is among BITS (false past bit 63).
    #[must_use]
    pub fn lit(bits: u64, lane: u16) -> bool {
        lane < 64 && bits & (1 << lane) != 0
    }
}

/// The rule a stretch draws along its middle, in its face's foreground:
/// one pixel, two, two hairlines three pixels apart, or a dashed hairline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum RuleStyle {
    Hairline,
    Accent,
    Double,
    Dashed,
    /// A 3px vertical bar along the stretch's left edge, the row's full
    /// height: rails on adjacent rows meet without a gap.
    Rail,
}

//! A `(tree ...)` display specification: one row's piece of a reply
//! tree, drawn as vectors in the stretch it stands in.
//!
//! The tree is laid out in lanes `step_px` pixels apart, lane 0 at the
//! stretch's left edge. A row's node sits in its own `lane`; its `parent`'s
//! lane is the same lane for a single reply (a straight spine) or a lower
//! one for one of several (a fork). `rails` are the lanes whose rails pass
//! through the whole row; the parent's lane is never among them.
//!
//! A `(space ... :rule STYLE)` stretch instead carries a `RuleStyle`: a
//! horizontal rule along its middle.

/// The mark at a row's node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
pub enum TreeNodeKind { #[default] None, Filled, Ring, Match }

/// One row's tree connector, its colours sRGB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
pub struct TreeConnector {
    /// The pixels from one lane to the next.
    pub step_px: u16,
    /// The lane of this row's node.
    pub lane: u16,
    /// The parent's lane: none for a root, the row's own lane for a single
    /// reply, a lower one for one of several.
    pub parent: Option<u16>,
    /// Whether the parent's rail goes on below this row (`├` over `╰`).
    pub cont: bool,
    /// Whether a reply shows below this row: a stem from the node down.
    pub child: bool,
    /// Lanes 0..63 whose rails cross the whole row, as bits.
    pub rails: u64,
    /// Lanes of this row lit as the selected row's path: a rail crossing
    /// it, the parent's rail where it goes on, or the stem below the node.
    pub active_rails: u64,
    /// Whether the connector from the parent to this row's node is lit.
    pub active_branch: bool,
    pub node: TreeNodeKind,
    pub rail_color: [u8; 3],
    pub active_color: [u8; 3],
    pub node_color: [u8; 3],
}

impl TreeConnector {
    /// Whether lane LANE is among BITS (false past bit 63).
    #[must_use]
    pub fn lit(bits: u64, lane: u16) -> bool { lane < 64 && bits & (1 << lane) != 0 }
}

/// The rule a `(space ... :rule STYLE)` stretch draws along its middle:
/// `t` or `hairline` one pixel, `accent` two, `double` two hairlines
/// three pixels apart, `dashed` a dashed hairline; `rail` instead a 3px
/// vertical bar at its left edge, the row's full height, so rails on
/// lines one under another meet as one (a callout's).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
pub enum RuleStyle { Hairline, Accent, Double, Dashed, Rail }

impl RuleStyle {
    /// The style a `:rule` value's symbol NAME asks for; None for nil or
    /// anything else, which draws no rule.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "t" | "hairline" => Some(Self::Hairline),
            "accent" => Some(Self::Accent),
            "double" => Some(Self::Double),
            "dashed" => Some(Self::Dashed),
            "rail" => Some(Self::Rail),
            _ => None,
        }
    }
}

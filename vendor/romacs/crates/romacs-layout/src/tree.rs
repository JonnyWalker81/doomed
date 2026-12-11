//! A `(tree ...)` stretch's connector as a frame carries it on its
//! `FrameGlyph::Stretch`: the snapshot's, its colours resolved; and a
//! `(space ... :rule STYLE)`'s rule.
use romacs_display_protocol::frame_glyphs::{RuleStyle, TreeConnector, TreeNodeKind};
use romacs_layout_input::{RuleStyle as SnapshotRule, TreeConnector as Snapshot, TreeNodeKind as SnapshotNode};

/// ADVANCE at X, cut to end at EDGE when given: a ruled stretch's on a
/// truncating row whose glyphs end there, so a rule aligned to the
/// window's edge stops short of the truncation glyph's column rather than
/// being truncated whole.
pub(crate) fn rule_fit(advance: f32, x: f32, edge: Option<f32>) -> f32 {
    edge.map_or(advance, |edge| advance.min((edge - x).max(0.0)))
}

/// `rule` as the frame's glyph carries it.
pub(crate) fn rule(rule: SnapshotRule) -> RuleStyle {
    match rule {
        SnapshotRule::Hairline => RuleStyle::Hairline,
        SnapshotRule::Accent => RuleStyle::Accent,
        SnapshotRule::Double => RuleStyle::Double,
        SnapshotRule::Dashed => RuleStyle::Dashed,
        SnapshotRule::Rail => RuleStyle::Rail,
    }
}

/// `tree` as the frame's glyph carries it.
pub(crate) fn connector(tree: &Snapshot) -> TreeConnector {
    let node = match tree.node {
        SnapshotNode::None => TreeNodeKind::None,
        SnapshotNode::Filled => TreeNodeKind::Filled,
        SnapshotNode::Ring => TreeNodeKind::Ring,
        SnapshotNode::Match => TreeNodeKind::Match,
    };
    TreeConnector {
        step_px: tree.step_px, lane: tree.lane, parent: tree.parent, cont: tree.cont, child: tree.child,
        rails: tree.rails, active_rails: tree.active_rails, active_branch: tree.active_branch, node,
        rail_color: crate::color(tree.rail_color), active_color: crate::color(tree.active_color),
        node_color: crate::color(tree.node_color),
    }
}

/// Stretch every tree connector in the row FROM.. to span the full settled
/// row [TOP, TOP + HEIGHT] when VISIBLE, or drop ones whose settled row
/// stayed scrolled above the viewport.
pub(crate) fn extend_stretches(frame: &mut romacs_display_protocol::FrameGlyphBuffer, from: usize, top: f32, height: f32, visible: bool) {
    if !visible {
        for k in (from..frame.glyphs.len()).rev() {
            if matches!(frame.glyphs[k], romacs_display_protocol::FrameGlyph::Stretch { tree: Some(_), .. }) {
                frame.glyphs.remove(k);
            }
        }
        return;
    }
    for k in from..frame.glyphs.len() {
        if let romacs_display_protocol::FrameGlyph::Stretch { y, height: h, tree: Some(_), .. } = &mut frame.glyphs[k] {
            (*y, *h) = (top, height);
        }
    }
}

/// Stretch every tree connector in OPS to span the row's full HEIGHT from
/// its top when VISIBLE, or drop ones whose settled row stayed above the
/// viewport, matching `extend_stretches`.
pub(crate) fn extend_ops(ops: &mut Vec<crate::wrap::Op>, height: f32, visible: bool) {
    if !visible {
        ops.retain(|op| !matches!(op, crate::wrap::Op::Stretch { tree: Some(_), .. }));
        return;
    }
    for op in ops {
        if let crate::wrap::Op::Stretch { y, dy, height: h, tree: Some(_), .. } = op {
            (*y, *dy, *h) = (0.0, 0.0, height);
        }
    }
}

//! A top-level frame's native geometry and its pane headers' parameters.

/// A top-level frame's native geometry, as its window and its last
/// layout left it. Unused on a child frame, whose size is its own.
#[derive(Clone, Copy, romacs_snapshot::Snapshot)]
pub(crate) struct TopGeometry {
    pub width: u32,
    pub height: u32,
    /// The mini-window's height in lines (xdisp.c `resize_mini_window`).
    pub mini_lines: u32,
    /// The pixels the last layout left below the root windows for the
    /// mini-window: none while a child frame hosts it.
    pub mini_reserved: u32,
    /// The text area at the last layout, tab bar included.
    pub text_area: [u32; 2],
    /// The pane headers' height as the host measured their row (0 before
    /// one did: a canonical line), one for every pane of the frame.
    pub header_height: u32,
}
impl Default for TopGeometry {
    fn default() -> Self {
        Self { width: 640, height: 480, mini_lines: 1, mini_reserved: 0, text_area: [640, 480], header_height: 0 }
    }
}

/// How a root frame's panes show their pane headers, as its
/// `romacs-pane-header` parameter says: `pill` (the tab a rounded pill,
/// a hairline across the room before the right side), `strip` (a flat
/// strip, the focused pane's marked by an accent bar), else none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum PaneHeaderStyle { #[default] None, Pill, Strip }

impl PaneHeaderStyle {
    /// How its headers are drawn: as a strip in `Strip`, else as pills.
    pub(crate) fn shape(self) -> romacs_layout_input::HeaderShape {
        if self == Self::Strip { romacs_layout_input::HeaderShape::Strip } else { romacs_layout_input::HeaderShape::Pill }
    }
}

/// Where a root frame's pane headers put a buffer's `header-line-format`,
/// as its `romacs-pane-header-header-line` parameter says: `embed` (the
/// default) on the right of the pane's header, `below` as its own band
/// under it, `replace` in place of it, as GNU shows a header line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) enum PaneHeaderLineMode { #[default] Embed, Below, Replace }

/// A root frame's pane header parameters: their style
/// (`romacs-pane-header`) and where a header line goes
/// (`romacs-pane-header-header-line`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub(crate) struct PaneHeaderParams {
    pub style: PaneHeaderStyle,
    pub header_line: PaneHeaderLineMode,
}

impl PaneHeaderParams {
    /// These parameters with the one NAME names set from VALUE, a symbol's
    /// name (none for another value); None when NAME is neither.
    pub(crate) fn with(self, name: &str, value: Option<&str>) -> Option<Self> {
        Some(match name {
            "romacs-pane-header" => Self { style: match value { Some("pill") => PaneHeaderStyle::Pill, Some("strip") => PaneHeaderStyle::Strip, _ => PaneHeaderStyle::None }, ..self },
            "romacs-pane-header-header-line" => Self { header_line: match value { Some("below") => PaneHeaderLineMode::Below, Some("replace") => PaneHeaderLineMode::Replace, _ => PaneHeaderLineMode::Embed }, ..self },
            _ => return None,
        })
    }
}

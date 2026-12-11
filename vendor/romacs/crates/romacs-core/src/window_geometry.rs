//! Pure window geometry: rectangles, split/resize/prepared-size validation,
//! proportional subtree layout, frame band reservation, insets/dividers, and
//! window-part hit testing.
//!
//! Operates strictly on plain IDs, dimensions and node snapshots — no VM,
//! Lisp values, or GC.

/// Canonical character cell metrics (line height and column width in pixels).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellSize {
    pub line: u32,
    pub column: u32,
}

impl CellSize {
    /// Minimum pixel extent for a live window along `axis`.
    #[must_use]
    pub const fn min_window_extent(self, axis: SplitAxis) -> u32 {
        match axis {
            SplitAxis::Horizontal => 2 * self.column,
            SplitAxis::Vertical => self.line,
        }
    }

    /// Canonical cell unit along `axis`.
    #[must_use]
    pub const fn unit(self, axis: SplitAxis) -> u32 {
        match axis {
            SplitAxis::Horizontal => self.column,
            SplitAxis::Vertical => self.line,
        }
    }

    /// Whether a window rectangle of `width` x `height` satisfies the safe minimum.
    #[must_use]
    pub const fn is_safe_window(self, width: u32, height: u32) -> bool {
        width >= 2 * self.column && height >= self.line
    }

    /// Whether a top-level frame text area of `width` x `height` satisfies the
    /// safe minimum (at least two lines and two columns, non-zero cell metrics).
    #[must_use]
    pub const fn is_safe_frame(self, width: u32, height: u32) -> bool {
        self.line > 0
            && self.column > 0
            && (height as u64) >= 2 * (self.line as u64)
            && (width as u64) >= 2 * (self.column as u64)
    }
}

/// Axis along which a combination window divides its children or a resize runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

impl SplitAxis {
    #[must_use]
    pub const fn from_horizontal(horizontal: bool) -> Self {
        if horizontal { Self::Horizontal } else { Self::Vertical }
    }

    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Horizontal)
    }
}

/// Axis-aligned pixel rectangle in frame coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self { x, y, width, height }
    }

    #[must_use]
    pub const fn origin(self, axis: SplitAxis) -> u32 {
        match axis {
            SplitAxis::Horizontal => self.x,
            SplitAxis::Vertical => self.y,
        }
    }

    #[must_use]
    pub const fn extent(self, axis: SplitAxis) -> u32 {
        match axis {
            SplitAxis::Horizontal => self.width,
            SplitAxis::Vertical => self.height,
        }
    }
}

/// Plain snapshot of a window node for prepared-size validation and application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedNode {
    pub index: usize,
    pub new_pixel: u32,
    pub axis: SplitAxis,
    pub children: Vec<PreparedNode>,
}

/// Result of placing one node along a resized axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AxisPlacement {
    pub index: usize,
    pub edge: u32,
    pub extent: u32,
}

/// Validate GNU's prepared-size invariant for `node` along `axis`, optionally
/// omitting the child whose `index` matches `omit` (used during deletion).
#[must_use]
pub fn validate_prepared(node: &PreparedNode, axis: SplitAxis, cell: CellSize, omit: Option<usize>) -> bool {
    if node.children.is_empty() {
        return node.new_pixel >= cell.min_window_extent(axis);
    }
    let mut sum = 0u64;
    for child in &node.children {
        if omit == Some(child.index) {
            continue;
        }
        if !validate_prepared(child, axis, cell, omit) {
            return false;
        }
        if node.axis == axis {
            sum += u64::from(child.new_pixel);
        } else if child.new_pixel != node.new_pixel {
            return false;
        }
    }
    node.axis != axis || sum == u64::from(node.new_pixel)
}

/// Validate that `root`'s prepared size equals `expected_size` and its subtree
/// passes [`validate_prepared`].
#[must_use]
pub fn validate_prepared_root(
    root: &PreparedNode,
    axis: SplitAxis,
    expected_size: u32,
    cell: CellSize,
    omit: Option<usize>,
) -> bool {
    root.new_pixel == expected_size && validate_prepared(root, axis, cell, omit)
}

/// Compute the `(index, edge, extent)` placements for `node` and its subtree
/// along `axis` starting at `edge`.
pub fn plan_prepared_edges(
    node: &PreparedNode,
    axis: SplitAxis,
    edge: u32,
    out: &mut Vec<AxisPlacement>,
) {
    out.push(AxisPlacement { index: node.index, edge, extent: node.new_pixel });
    let same = node.axis == axis;
    let mut at = edge;
    for child in &node.children {
        plan_prepared_edges(child, axis, at, out);
        if same {
            at = at.saturating_add(child.new_pixel);
        }
    }
}

/// Validate a split of a window with `old_extent` into `(old_new_pixel, new_pixels)`
/// along `axis`, assuming the existing subtree already passed `validate_prepared`.
#[must_use]
pub fn split_sizes_fit(
    old_extent: u32,
    old_new_pixel: u32,
    new_pixels: u32,
    axis: SplitAxis,
    cell: CellSize,
) -> bool {
    new_pixels >= cell.min_window_extent(axis)
        && new_pixels.checked_add(old_new_pixel) == Some(old_extent)
}

/// Starting edges `(old_edge, new_edge)` along the split axis when splitting a
/// window starting at `origin`.
#[must_use]
pub const fn split_edges(origin: u32, old_new_pixel: u32, new_pixels: u32, before: bool) -> (u32, u32) {
    if before {
        (origin + new_pixels, origin)
    } else {
        (origin, origin + old_new_pixel)
    }
}

/// Remaining `new_total` for a newly split window given its parent's extent,
/// canonical cell unit, and the sum of its siblings' `new_total` values.
#[must_use]
pub fn split_new_total(parent_extent: u32, unit: u32, sibling_totals_sum: i64) -> i64 {
    let parent_total = i64::from(parent_extent / unit.max(1));
    parent_total.saturating_sub(sibling_totals_sum)
}

/// Normal-size fraction for a child promoted during window recombination.
#[must_use]
pub fn recombine_normal_share(child_extent: u32, parent_extent: u32) -> f64 {
    f64::from(child_extent) / f64::from(parent_extent.max(1))
}

/// Plain snapshot of a window node for proportional geometry planning.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanNode {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    pub axis: SplitAxis,
    pub normal_lines: Option<f64>,
    pub children: Vec<PlanNode>,
}

/// Placed rectangle produced by [`plan_subtree_geometry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedRect {
    pub index: usize,
    pub rect: Rect,
}

/// Failure when planning a window subtree into a target rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanError {
    BelowSafeMinimum,
}

/// Cumulative normal sizes of a vertical combination's children, or all zeros
/// (last child takes all growth) when any child has no numeric normal size.
#[must_use]
pub fn growth_shares(children: &[PlanNode]) -> Vec<f64> {
    let normals: Option<Vec<f64>> = children.iter().map(|c| c.normal_lines).collect();
    match normals {
        Some(normals) => normals
            .iter()
            .scan(0.0, |sum, &n| {
                *sum += n;
                Some(*sum)
            })
            .collect(),
        None => vec![0.0; children.len()],
    }
}

/// Plan `node`'s subtree inside `rect`, distributing vertical mini-window
/// growth `(now, wanted)` proportionally by children's `normal_lines`.
///
/// # Errors
///
/// Returns [`PlanError::BelowSafeMinimum`] when any node's planned rectangle
/// is smaller than two columns wide or one line tall.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "window pixel coordinates fit within u32 after clamping to [edge, total]")]
pub fn plan_subtree_geometry(
    node: &PlanNode,
    rect: Rect,
    growth: (i64, i64),
    cell: CellSize,
    out: &mut Vec<PlacedRect>,
) -> Result<(), PlanError> {
    if !cell.is_safe_window(rect.width, rect.height) {
        return Err(PlanError::BelowSafeMinimum);
    }
    out.push(PlacedRect { index: node.index, rect });
    if node.children.is_empty() {
        return Ok(());
    }
    let horizontal = node.axis.is_horizontal();
    let shares = if horizontal { Vec::new() } else { growth_shares(&node.children) };
    let total = i64::from(rect.extent(node.axis));
    let old_total = i64::from(if horizontal { node.width } else { node.height });
    let stable = if horizontal { (old_total, total) } else { (old_total - growth.0, total - growth.1) };
    let (mut old_edge, mut edge, mut accum) = (0i64, 0i64, (0i64, 0i64));
    let count = node.children.len();
    for (i, child) in node.children.iter().enumerate() {
        old_edge += i64::from(if horizontal { child.width } else { child.height });
        let (child_growth, next) = if horizontal {
            let next = if i + 1 == count { total } else { old_edge * total / old_total.max(1) };
            (growth, next)
        } else {
            step_vertical_child(i, count, &shares, old_edge, total, stable, growth, &mut accum)
        };
        let next = next.clamp(edge, total);
        let size = (next - edge) as u32;
        let child_rect = if horizontal {
            Rect::new(rect.x + edge as u32, rect.y, size, rect.height)
        } else {
            Rect::new(rect.x, rect.y + edge as u32, rect.width, size)
        };
        plan_subtree_geometry(child, child_rect, child_growth, cell, out)?;
        edge = next;
    }
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "internal step helper carrying the vertical loop scalars")]
fn step_vertical_child(
    index: usize,
    count: usize,
    shares: &[f64],
    old_edge: i64,
    total: i64,
    (stable_old, stable_new): (i64, i64),
    growth: (i64, i64),
    accum: &mut (i64, i64),
) -> ((i64, i64), i64) {
    let upto = (
        share_at(index, count, shares, growth.0),
        share_at(index, count, shares, growth.1),
    );
    let stable_edge = old_edge - upto.0;
    let next = if index + 1 == count {
        total
    } else {
        stable_edge * stable_new / stable_old.max(1) + upto.1
    };
    let delta = (upto.0 - accum.0, upto.1 - accum.1);
    *accum = upto;
    (delta, next)
}

#[expect(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "mini-window growth in pixels fits safely in f64/i64")]
fn share_at(index: usize, count: usize, shares: &[f64], growth: i64) -> i64 {
    if index + 1 == count {
        growth
    } else {
        (shares[index] * growth as f64).round() as i64
    }
}

/// Frame text area inside a symmetric internal border.
#[must_use]
pub fn frame_inner_size(native_width: u32, native_height: u32, border: u32) -> Option<(u32, u32)> {
    let double = border.checked_mul(2)?;
    Some((native_width.checked_sub(double)?, native_height.checked_sub(double)?))
}

/// Inputs describing a top-level frame's chrome bands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopFrameChrome {
    pub inner_width: u32,
    pub inner_height: u32,
    pub cell: CellSize,
    /// Previous canonical line height before this layout, used with
    /// `mini_reserved` to recover the current mini-window growth (`now`).
    pub prev_line: u32,
    pub mini_lines: u32,
    pub mini_reserved: u32,
    pub hosted_mini: bool,
    pub tab_bar_lines: u32,
}

/// Computed band reservations and rectangles for a top-level frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopFrameBands {
    pub mini_height: u32,
    pub tab_bar_height: u32,
    pub root_rect: Rect,
    pub mini_rect: Option<Rect>,
    pub growth: (i64, i64),
}

/// Compute a top-level frame's root and mini-window rectangles, chrome band
/// heights, and vertical mini-window growth `(now, wanted)`.
#[must_use]
pub fn plan_top_frame_bands(chrome: TopFrameChrome) -> TopFrameBands {
    let line = chrome.cell.line;
    let mini_height = if chrome.hosted_mini {
        0
    } else {
        chrome
            .mini_lines
            .saturating_mul(line)
            .min(chrome.inner_height.saturating_sub(line))
    };
    let now = (i64::from(chrome.prev_line) - i64::from(chrome.mini_reserved)).min(0);
    let wanted = if chrome.hosted_mini {
        0
    } else {
        i64::from(line) - i64::from(mini_height)
    };
    let tab_bar_height = chrome
        .tab_bar_lines
        .saturating_mul(line)
        .min(chrome.inner_height.saturating_sub(mini_height + line));
    let root_height = chrome.inner_height.saturating_sub(mini_height + tab_bar_height);
    let root_rect = Rect::new(0, tab_bar_height, chrome.inner_width, root_height);
    let mini_rect = (!chrome.hosted_mini).then(|| {
        Rect::new(0, chrome.inner_height.saturating_sub(mini_height), chrome.inner_width, mini_height)
    });
    TopFrameBands {
        mini_height,
        tab_bar_height,
        root_rect,
        mini_rect,
        growth: (now, wanted),
    }
}

/// Check whether `mini_new_pixel` and `root_new_pixel` preserve the combined
/// height of root + mini-window, returning the new mini-window line count.
#[must_use]
pub fn resize_mini_window_lines(
    root_height: u32,
    mini_height: u32,
    root_new_pixel: u32,
    mini_new_pixel: u32,
    line: u32,
) -> Option<u32> {
    if mini_new_pixel == 0 || root_height.checked_add(mini_height) != root_new_pixel.checked_add(mini_new_pixel) {
        return None;
    }
    Some((mini_new_pixel / line.max(1)).max(1))
}

/// Right and bottom divider widths for a window at `window` within `root`.
#[must_use]
pub const fn window_dividers(
    window: Rect,
    root: Rect,
    is_mini: bool,
    is_child_frame: bool,
    frame_dividers: [u32; 2],
) -> [u32; 2] {
    if is_mini || (frame_dividers[0] == 0 && frame_dividers[1] == 0) {
        return [0, 0];
    }
    let rightmost = window.x + window.width >= root.x + root.width;
    let bottommost = window.y + window.height >= root.y + root.height;
    let below = !bottommost || !is_child_frame;
    [
        if rightmost { 0 } else { frame_dividers[0] },
        if below { frame_dividers[1] } else { 0 },
    ]
}

/// Outcome of validating a `set-window-fringes` width update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FringeUpdate {
    pub fits: bool,
    pub widths_changed: bool,
}

/// Check whether `new_fringes` leave at least two canonical columns of text
/// area and whether the effective fringe widths change.
#[must_use]
pub fn evaluate_fringe_update(
    window_width: u32,
    margins: [u32; 2],
    old_fringes: [Option<u32>; 2],
    new_fringes: [Option<u32>; 2],
    frame_fringes: [u32; 2],
    column: u32,
) -> FringeUpdate {
    let eff = |set: [Option<u32>; 2]| [set[0].unwrap_or(frame_fringes[0]), set[1].unwrap_or(frame_fringes[1])];
    let old = eff(old_fringes);
    let next = eff(new_fringes);
    let remaining = i64::from(window_width)
        - i64::from((margins[0] + margins[1]) * column)
        - i64::from(next[0] + next[1]);
    let fits = remaining >= i64::from(2 * column);
    FringeUpdate { fits, widths_changed: fits && next != old }
}

/// Check whether new margins `(left, right)` fit in `window_width` alongside
/// `fringes` while keeping at least 2 columns of text area, and differ from
/// `old_margins`.
#[must_use]
pub fn margins_update_allowed(
    window_width: u32,
    old_margins: [u32; 2],
    new_margins: [u32; 2],
    fringes: [u32; 2],
    column: u32,
) -> bool {
    let needed = (u64::from(new_margins[0]) + u64::from(new_margins[1]) + 2) * u64::from(column)
        + u64::from(fringes[0])
        + u64::from(fringes[1]);
    needed <= u64::from(window_width) && new_margins != old_margins
}

/// Left and right pixel insets around a window's text area (margins, fringes,
/// and right divider).
#[must_use]
pub const fn text_insets(margins: [u32; 2], fringes: [u32; 2], right_divider: u32, column: u32) -> [u32; 2] {
    [
        margins[0] * column + fringes[0],
        margins[1] * column + fringes[1] + right_divider,
    ]
}

/// Text area rectangle inside `window` given horizontal `insets` and `bottom_divider`.
#[must_use]
pub const fn text_area_rect(window: Rect, insets: [u32; 2], bottom_divider: u32) -> Rect {
    Rect {
        x: window.x + insets[0],
        y: window.y,
        width: window.width.saturating_sub(insets[0] + insets[1]),
        height: window.height.saturating_sub(bottom_divider),
    }
}

/// Stable `(columns, rows)` body cell dimensions for a planned window size.
#[expect(clippy::cast_possible_truncation, reason = "clamped to u16::MAX before cast")]
#[must_use]
pub fn stable_body_cells(
    width: u32,
    height: u32,
    insets: [u32; 2],
    bottom_divider: u32,
    has_mode_line: bool,
    cell: CellSize,
) -> (u16, u16) {
    let text_w = width.saturating_sub(insets[0] + insets[1]);
    let columns = (text_w / cell.column.max(1)).clamp(2, u32::from(u16::MAX)) as u16;
    let band = u32::from(has_mode_line);
    let rows = (height.saturating_sub(bottom_divider) / cell.line.max(1))
        .saturating_sub(band)
        .clamp(1, u32::from(u16::MAX)) as u16;
    (columns, rows)
}

/// Inputs for horizontal text-area width calculation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyWidthSpec {
    pub window: Rect,
    pub root: Option<Rect>,
    pub margins: [u32; 2],
    pub fringes: [u32; 2],
    pub right_divider: u32,
    pub column: u32,
    pub count_border: bool,
    pub window_system: bool,
}

/// Horizontal text-area width in pixels for `window-body-width` / `window-text-width`.
#[must_use]
pub fn body_width_pixels(spec: BodyWidthSpec) -> i64 {
    let right = i64::from(spec.window.x) + i64::from(spec.window.width);
    let rightmost = spec.root.is_none_or(|r| right >= i64::from(r.x) + i64::from(r.width));
    let bar = if spec.count_border && !rightmost && !spec.window_system {
        i64::from(spec.column)
    } else {
        0
    };
    let margin_px = i64::from(spec.margins[0] + spec.margins[1]) * i64::from(spec.column);
    i64::from(spec.window.width) - bar - margin_px - i64::from(spec.fringes[0] + spec.fringes[1] + spec.right_divider)
}

/// Vertical text-area height in pixels for `window-body-height` / `window-text-height`:
/// the window less its mode, tab and header lines and its bottom divider.
#[must_use]
pub fn body_height_pixels(window_height: u32, mode_line: i64, tab_line: i64, header_line: i64, bottom_divider: u32) -> i64 {
    i64::from(window_height) - mode_line - tab_line - header_line - i64::from(bottom_divider)
}

/// Convert pixel extent into whole canonical cells (floor or ceiling).
#[must_use]
pub fn total_cells(pixels: u32, unit: u32, ceiling: bool) -> i64 {
    let unit = unit.max(1);
    i64::from(if ceiling { pixels.div_ceil(unit) } else { pixels / unit })
}

/// Compute a validated `set-window-new-pixel` result in `0..=i32::MAX`.
#[must_use]
pub fn compute_new_pixel(current: u32, delta: i64, add: bool) -> Option<u32> {
    let base = if add { i64::from(current) } else { 0 };
    base.checked_add(delta)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| i32::try_from(n).is_ok())
}

/// A part of a window, as `coordinates_in_window` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Text,
    ModeLine,
    TabLine,
    HeaderLine,
    LeftFringe,
    RightFringe,
    LeftMargin,
    RightMargin,
    RightDivider,
    BottomDivider,
}

impl Part {
    /// The symbol that names it in a mouse position, `None` for the text area.
    #[must_use]
    pub const fn name(self) -> Option<&'static str> {
        Some(match self {
            Self::Text => return None,
            Self::ModeLine => "mode-line",
            Self::TabLine => "tab-line",
            Self::HeaderLine => "header-line",
            Self::LeftFringe => "left-fringe",
            Self::RightFringe => "right-fringe",
            Self::LeftMargin => "left-margin",
            Self::RightMargin => "right-margin",
            Self::RightDivider => "right-divider",
            Self::BottomDivider => "bottom-divider",
        })
    }
}

/// Plain pixel dimensions needed to classify coordinates inside a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowPartMetrics {
    pub width: i64,
    pub height: i64,
    pub body_width: i64,
    pub mode_line: i64,
    /// The tab line above the header line (Romacs's pane header).
    pub tab_line: i64,
    pub header_line: i64,
    pub margins_px: [i64; 2],
    pub fringes: [i64; 2],
    pub dividers: [i64; 2],
    pub fringes_outside_margins: bool,
}

/// Classify pixel `(x, y)` relative to a window's top-left corner (`window.c`
/// `coordinates_in_window`).
#[must_use]
pub const fn part_at(m: WindowPartMetrics, x: i64, y: i64) -> Part {
    if y >= m.height - m.dividers[1] {
        return Part::BottomDivider;
    }
    if x >= m.width - m.dividers[0] {
        return Part::RightDivider;
    }
    if y >= m.height - m.dividers[1] - m.mode_line {
        return Part::ModeLine;
    }
    if y < m.tab_line {
        return Part::TabLine;
    }
    if y < m.tab_line + m.header_line {
        return Part::HeaderLine;
    }
    let text = m.fringes[0] + m.margins_px[0];
    if x < text {
        let fringe = if m.fringes_outside_margins {
            x < m.fringes[0]
        } else {
            x >= m.margins_px[0]
        };
        return if fringe { Part::LeftFringe } else { Part::LeftMargin };
    }
    let end = text + m.body_width;
    if x < end {
        return Part::Text;
    }
    let right = x - end;
    let fringe = if m.fringes_outside_margins {
        right >= m.margins_px[1]
    } else {
        right < m.fringes[1]
    };
    if fringe { Part::RightFringe } else { Part::RightMargin }
}

/// Starting x offsets `[[left_fringe, left_margin], [right_fringe, right_margin]]`
/// from a window's left edge.
#[must_use]
pub const fn side_edges(
    fringes: [i64; 2],
    margins_px: [i64; 2],
    body_width: i64,
    fringes_outside_margins: bool,
) -> [[i64; 2]; 2] {
    let right = fringes[0] + margins_px[0] + body_width;
    if fringes_outside_margins {
        [[0, fringes[0]], [right + margins_px[1], right]]
    } else {
        [[margins_px[0], 0], [right, right + fringes[1]]]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CELL: CellSize = CellSize { line: 20, column: 10 };

    #[test]
    fn prepared_validation_checks_sum_cross_axis_minimums_and_omit() {
        let tree = PreparedNode {
            index: 0,
            new_pixel: 400,
            axis: SplitAxis::Horizontal,
            children: vec![
                PreparedNode { index: 1, new_pixel: 200, axis: SplitAxis::Vertical, children: vec![] },
                PreparedNode { index: 2, new_pixel: 200, axis: SplitAxis::Vertical, children: vec![] },
            ],
        };
        assert!(validate_prepared_root(&tree, SplitAxis::Horizontal, 400, CELL, None));
        assert!(!validate_prepared_root(&tree, SplitAxis::Horizontal, 390, CELL, None));
        // Cross-axis requires every child's new_pixel to match the parent's.
        assert!(!validate_prepared(&tree, SplitAxis::Vertical, CELL, None));

        // Omitting child 2 fails unless child 1 absorbed its pixels.
        assert!(!validate_prepared(&tree, SplitAxis::Horizontal, CELL, Some(2)));
        let resized_for_delete = PreparedNode {
            index: 0,
            new_pixel: 400,
            axis: SplitAxis::Horizontal,
            children: vec![
                PreparedNode { index: 1, new_pixel: 400, axis: SplitAxis::Vertical, children: vec![] },
                PreparedNode { index: 2, new_pixel: 10, axis: SplitAxis::Vertical, children: vec![] },
            ],
        };
        assert!(validate_prepared_root(&resized_for_delete, SplitAxis::Horizontal, 400, CELL, Some(2)));

        // Leaf below minimum width (2 * column = 20) fails.
        let tiny = PreparedNode { index: 0, new_pixel: 19, axis: SplitAxis::Vertical, children: vec![] };
        assert!(!validate_prepared(&tiny, SplitAxis::Horizontal, CELL, None));
        assert!(!validate_prepared(&tiny, SplitAxis::Vertical, CELL, None));
    }

    #[test]
    fn plan_prepared_edges_advances_only_along_matching_axis() {
        let tree = PreparedNode {
            index: 0,
            new_pixel: 300,
            axis: SplitAxis::Horizontal,
            children: vec![
                PreparedNode { index: 1, new_pixel: 120, axis: SplitAxis::Vertical, children: vec![] },
                PreparedNode {
                    index: 2,
                    new_pixel: 180,
                    axis: SplitAxis::Vertical,
                    children: vec![
                        PreparedNode { index: 3, new_pixel: 180, axis: SplitAxis::Vertical, children: vec![] },
                        PreparedNode { index: 4, new_pixel: 180, axis: SplitAxis::Vertical, children: vec![] },
                    ],
                },
            ],
        };
        let mut out = Vec::new();
        plan_prepared_edges(&tree, SplitAxis::Horizontal, 10, &mut out);
        assert_eq!(
            out,
            vec![
                AxisPlacement { index: 0, edge: 10, extent: 300 },
                AxisPlacement { index: 1, edge: 10, extent: 120 },
                AxisPlacement { index: 2, edge: 130, extent: 180 },
                AxisPlacement { index: 3, edge: 130, extent: 180 },
                AxisPlacement { index: 4, edge: 130, extent: 180 },
            ]
        );
    }

    #[test]
    fn split_helpers_match_before_and_after_edges() {
        assert!(split_sizes_fit(400, 200, 200, SplitAxis::Horizontal, CELL));
        assert!(!split_sizes_fit(400, 390, 10, SplitAxis::Horizontal, CELL));
        assert!(!split_sizes_fit(400, 210, 200, SplitAxis::Horizontal, CELL));
        assert_eq!(split_edges(50, 200, 100, true), (150, 50));
        assert_eq!(split_edges(50, 200, 100, false), (50, 250));
        assert_eq!(split_new_total(400, 10, 25), 15);
        assert!((recombine_normal_share(150, 300) - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn plan_subtree_geometry_round_trips_mini_window_growth_without_drift() {
        let make_tree = |h0, h1| PlanNode {
            index: 0,
            width: 800,
            height: h0 + h1,
            axis: SplitAxis::Vertical,
            normal_lines: Some(1.0),
            children: vec![
                PlanNode { index: 1, width: 800, height: h0, axis: SplitAxis::Vertical, normal_lines: Some(0.5), children: vec![] },
                PlanNode { index: 2, width: 800, height: h1, axis: SplitAxis::Vertical, normal_lines: Some(0.5), children: vec![] },
            ],
        };
        let initial = make_tree(210, 210);
        let mut shrunk = Vec::new();
        // Mini-window grows by 3 lines (60px): growth goes 0 -> -60.
        plan_subtree_geometry(&initial, Rect::new(0, 0, 800, 360), (0, -60), CELL, &mut shrunk).unwrap();
        assert_eq!(shrunk[1].rect, Rect::new(0, 0, 800, 180));
        assert_eq!(shrunk[2].rect, Rect::new(0, 180, 800, 180));

        // Restoring mini-window back to 1 line (-60 -> 0) recovers exact edges.
        let after_shrink = make_tree(shrunk[1].rect.height, shrunk[2].rect.height);
        let mut restored = Vec::new();
        plan_subtree_geometry(&after_shrink, Rect::new(0, 0, 800, 420), (-60, 0), CELL, &mut restored).unwrap();
        assert_eq!(restored[1].rect, Rect::new(0, 0, 800, 210));
        assert_eq!(restored[2].rect, Rect::new(0, 210, 800, 210));
    }

    #[test]
    fn plan_subtree_geometry_rejects_below_minimum() {
        let leaf = PlanNode { index: 0, width: 100, height: 100, axis: SplitAxis::Vertical, normal_lines: Some(1.0), children: vec![] };
        let mut out = Vec::new();
        assert_eq!(
            plan_subtree_geometry(&leaf, Rect::new(0, 0, 10, 100), (0, 0), CELL, &mut out),
            Err(PlanError::BelowSafeMinimum)
        );
    }

    #[test]
    fn top_frame_bands_places_tab_bar_root_and_mini() {
        let bands = plan_top_frame_bands(TopFrameChrome {
            inner_width: 800,
            inner_height: 600,
            cell: CELL,
            prev_line: CELL.line,
            mini_lines: 2,
            mini_reserved: 20,
            hosted_mini: false,
            tab_bar_lines: 1,
        });
        assert_eq!(bands.mini_height, 40);
        assert_eq!(bands.tab_bar_height, 20);
        assert_eq!(bands.root_rect, Rect::new(0, 20, 800, 540));
        assert_eq!(bands.mini_rect, Some(Rect::new(0, 560, 800, 40)));
        assert_eq!(bands.growth, (0, -20));

        // Hosted mini-window reserves 0 pixels and produces no mini_rect.
        let hosted = plan_top_frame_bands(TopFrameChrome {
            inner_width: 800,
            inner_height: 600,
            cell: CELL,
            prev_line: CELL.line,
            mini_lines: 2,
            mini_reserved: 0,
            hosted_mini: true,
            tab_bar_lines: 0,
        });
        assert_eq!(hosted.mini_height, 0);
        assert_eq!(hosted.mini_rect, None);
        assert_eq!(hosted.root_rect, Rect::new(0, 0, 800, 600));
    }

    #[test]
    fn cell_height_change_uses_previous_line_for_mini_growth() {
        // Old line/mini_reserved = 20/20 (ungrown); incoming cell line = 10,
        // inner_height = 620 -> mini_height = 10, target root height = 610.
        let new_cell = CellSize { line: 10, column: 10 };
        let bands = plan_top_frame_bands(TopFrameChrome {
            inner_width: 800,
            inner_height: 620,
            cell: new_cell,
            prev_line: 20,
            mini_lines: 1,
            mini_reserved: 20,
            hosted_mini: false,
            tab_bar_lines: 0,
        });
        assert_eq!(bands.root_rect, Rect::new(0, 0, 800, 610));
        assert_eq!(bands.growth, (0, 0));

        // Vertical split of old root height 600 into 300+300 (non-numeric normal
        // sizes, where a stale now = -10 would freeze the first child at 300
        // instead of rescaling proportionally to 305).
        let split_no_normal = PlanNode {
            index: 0,
            width: 800,
            height: 600,
            axis: SplitAxis::Vertical,
            normal_lines: None,
            children: vec![
                PlanNode { index: 1, width: 800, height: 300, axis: SplitAxis::Vertical, normal_lines: None, children: vec![] },
                PlanNode { index: 2, width: 800, height: 300, axis: SplitAxis::Vertical, normal_lines: None, children: vec![] },
            ],
        };
        let mut out = Vec::new();
        plan_subtree_geometry(&split_no_normal, bands.root_rect, bands.growth, new_cell, &mut out).unwrap();
        assert_eq!(out[1].rect, Rect::new(0, 0, 800, 305));
        assert_eq!(out[2].rect, Rect::new(0, 305, 800, 305));

        // Unequal 200+400 split with 0.5/0.5 normal_lines: now = 0 scales to
        // 203+407 (whereas now = -10 would have shifted 5px to 205+405).
        let split_unequal = PlanNode {
            index: 0,
            width: 800,
            height: 600,
            axis: SplitAxis::Vertical,
            normal_lines: Some(1.0),
            children: vec![
                PlanNode { index: 1, width: 800, height: 200, axis: SplitAxis::Vertical, normal_lines: Some(0.5), children: vec![] },
                PlanNode { index: 2, width: 800, height: 400, axis: SplitAxis::Vertical, normal_lines: Some(0.5), children: vec![] },
            ],
        };
        out.clear();
        plan_subtree_geometry(&split_unequal, bands.root_rect, bands.growth, new_cell, &mut out).unwrap();
        assert_eq!(out[1].rect, Rect::new(0, 0, 800, 203));
        assert_eq!(out[2].rect, Rect::new(0, 203, 800, 407));

        // Reverse direction: old line 10 with 2-line mini_reserved = 20
        // (now = -10) transitioning to cell line 20 must keep now = -10.
        let grown = plan_top_frame_bands(TopFrameChrome {
            inner_width: 800,
            inner_height: 620,
            cell: CellSize { line: 20, column: 10 },
            prev_line: 10,
            mini_lines: 1,
            mini_reserved: 20,
            hosted_mini: false,
            tab_bar_lines: 0,
        });
        assert_eq!(grown.growth, (-10, 0));
    }

    #[test]
    fn dividers_fringes_margins_and_insets_match_boundaries() {
        let root = Rect::new(0, 0, 800, 580);
        let left = Rect::new(0, 0, 400, 580);
        let right = Rect::new(400, 0, 400, 580);
        assert_eq!(window_dividers(left, root, false, false, [4, 2]), [4, 2]);
        assert_eq!(window_dividers(right, root, false, false, [4, 2]), [0, 2]);
        assert_eq!(window_dividers(right, root, false, true, [4, 2]), [0, 0]);
        assert_eq!(window_dividers(left, root, true, false, [4, 2]), [0, 0]);

        let update = evaluate_fringe_update(100, [2, 2], [None, None], [Some(12), Some(12)], [8, 8], 10);
        assert_eq!(update, FringeUpdate { fits: true, widths_changed: true });
        let too_wide = evaluate_fringe_update(100, [4, 4], [None, None], [Some(8), Some(8)], [8, 8], 10);
        assert_eq!(too_wide, FringeUpdate { fits: false, widths_changed: false });

        assert!(margins_update_allowed(100, [0, 0], [3, 3], [8, 8], 10));
        assert!(!margins_update_allowed(100, [3, 3], [3, 3], [8, 8], 10));
        assert!(!margins_update_allowed(100, [0, 0], [4, 4], [8, 8], 10));

        let insets = text_insets([1, 2], [8, 8], 4, 10);
        assert_eq!(insets, [18, 32]);
        assert_eq!(text_area_rect(Rect::new(10, 20, 200, 100), insets, 2), Rect::new(28, 20, 150, 98));
        assert_eq!(stable_body_cells(200, 100, insets, 2, true, CELL), (15, 3));
    }

    #[test]
    fn part_at_and_side_edges_respect_fringes_outside_margins() {
        let inside = WindowPartMetrics {
            width: 200,
            height: 120,
            body_width: 120,
            mode_line: 20,
            tab_line: 0,
            header_line: 16,
            margins_px: [20, 20],
            fringes: [8, 8],
            dividers: [4, 2],
            fringes_outside_margins: false,
        };
        assert_eq!(part_at(inside, 10, 118), Part::BottomDivider);
        assert_eq!(part_at(inside, 196, 50), Part::RightDivider);
        assert_eq!(part_at(inside, 50, 100), Part::ModeLine);
        assert_eq!(part_at(inside, 50, 10), Part::HeaderLine);
        assert_eq!(part_at(inside, 5, 50), Part::LeftMargin);
        assert_eq!(part_at(inside, 22, 50), Part::LeftFringe);
        assert_eq!(part_at(inside, 30, 50), Part::Text);
        assert_eq!(part_at(inside, 150, 50), Part::RightFringe);
        assert_eq!(part_at(inside, 160, 50), Part::RightMargin);
        assert_eq!(side_edges([8, 8], [20, 20], 120, false), [[20, 0], [148, 156]]);

        let outside = WindowPartMetrics { fringes_outside_margins: true, ..inside };
        assert_eq!(part_at(outside, 5, 50), Part::LeftFringe);
        assert_eq!(part_at(outside, 10, 50), Part::LeftMargin);
        assert_eq!(part_at(outside, 150, 50), Part::RightMargin);
        assert_eq!(part_at(outside, 170, 50), Part::RightFringe);
        assert_eq!(side_edges([8, 8], [20, 20], 120, true), [[0, 8], [168, 148]]);
        assert_eq!(Part::Text.name(), None);
        assert_eq!(Part::ModeLine.name(), Some("mode-line"));

        // A tab line stacks above the header line.
        let tabbed = WindowPartMetrics { tab_line: 24, ..inside };
        assert_eq!(part_at(tabbed, 50, 10), Part::TabLine);
        assert_eq!(part_at(tabbed, 50, 30), Part::HeaderLine);
        assert_eq!(part_at(tabbed, 50, 41), Part::Text);
        assert_eq!(Part::TabLine.name(), Some("tab-line"));
    }

    #[test]
    fn cell_and_pixel_arithmetic_helpers_handle_boundaries() {
        assert_eq!(frame_inner_size(800, 600, 10), Some((780, 580)));
        assert_eq!(frame_inner_size(10, 600, 10), None);
        assert_eq!(resize_mini_window_lines(400, 20, 360, 60, 20), Some(3));
        assert_eq!(resize_mini_window_lines(400, 20, 360, 50, 20), None);
        assert_eq!(resize_mini_window_lines(400, 20, 420, 0, 20), None);
        assert_eq!(total_cells(25, 10, false), 2);
        assert_eq!(total_cells(25, 10, true), 3);
        assert_eq!(compute_new_pixel(100, 50, true), Some(150));
        assert_eq!(compute_new_pixel(100, -150, true), None);
        assert_eq!(compute_new_pixel(100, 50, false), Some(50));
        assert_eq!(
            body_width_pixels(BodyWidthSpec {
                window: Rect::new(0, 0, 200, 100),
                root: Some(Rect::new(0, 0, 400, 100)),
                margins: [1, 1],
                fringes: [0, 0],
                right_divider: 0,
                column: 10,
                count_border: true,
                window_system: false,
            }),
            170
        );
        assert_eq!(body_height_pixels(200, 20, 0, 20, 2), 158);
        assert_eq!(body_height_pixels(200, 20, 24, 20, 2), 134);
    }
}

//! Where a window's pane header and its header line go: a pure decision
//! from its frame's pane header parameters, its buffer's
//! `romacs-pane-header` and whether it has a header line to show.
use crate::frame::{PaneHeaderLineMode, PaneHeaderParams, PaneHeaderStyle};

/// Where a window's pane header and its header line go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum HeaderPlacement {
    /// No pane header at all, as GNU: a batch session, a frame showing
    /// none, a mini-window or a child frame's window.
    Legacy,
    /// The header line alone where the pane header would be.
    HeaderLineOnly,
    /// The pane header alone: no header line to show.
    TabOnly,
    /// The pane header with the header line on its right, no band of its own.
    EmbedHeaderLine,
    /// The pane header, the header line (where it has one) a band under it.
    StackBelow,
    /// No band at all, the body full-bleed whether focused or not: off
    /// the active pane, its header a pill floating in the body's corner.
    FloatUnfocused,
}

impl HeaderPlacement {
    /// Whether the window shows a pane header (its tab line).
    pub(crate) fn has_tab(self) -> bool {
        matches!(self, Self::TabOnly | Self::EmbedHeaderLine | Self::StackBelow)
    }
}

/// What a buffer's `romacs-pane-header` asks for: nil never, t or `below`
/// a header line stacked under the pane header, `embed` or `replace` that
/// mode whatever the frame says, `float` no band but a floating pill off
/// the active pane, anything else (`auto`) the frame's mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneWant { Never, Below, Embed, Replace, Float, Auto }

impl PaneWant {
    /// The want a symbol NAME other than nil and t gives.
    pub(crate) fn named(name: Option<&str>) -> Self {
        match name {
            Some("below") => Self::Below,
            Some("embed") => Self::Embed,
            Some("replace") => Self::Replace,
            Some("float") => Self::Float,
            _ => Self::Auto,
        }
    }
}

/// Where a window goes on a frame of PARAMS, a window system open or not,
/// its buffer wanting WANT and having a header line or not.
pub(crate) fn pane_header_placement(window_system: bool, params: PaneHeaderParams, want: PaneWant, header_line: bool) -> HeaderPlacement {
    if !window_system || params.style == PaneHeaderStyle::None { return HeaderPlacement::Legacy; }
    let mode = match want {
        PaneWant::Never => return HeaderPlacement::HeaderLineOnly,
        PaneWant::Below => return HeaderPlacement::StackBelow,
        PaneWant::Float => return HeaderPlacement::FloatUnfocused,
        PaneWant::Embed => PaneHeaderLineMode::Embed,
        PaneWant::Replace => PaneHeaderLineMode::Replace,
        PaneWant::Auto => params.header_line,
    };
    if !header_line { return HeaderPlacement::TabOnly; }
    match mode {
        PaneHeaderLineMode::Embed => HeaderPlacement::EmbedHeaderLine,
        PaneHeaderLineMode::Below => HeaderPlacement::StackBelow,
        PaneHeaderLineMode::Replace => HeaderPlacement::HeaderLineOnly,
    }
}

#[cfg(test)]
mod tests {
    use super::{HeaderPlacement as P, PaneWant as W, pane_header_placement as place};
    use crate::frame::{PaneHeaderLineMode as M, PaneHeaderParams, PaneHeaderStyle as S};

    fn params(style: S, header_line: M) -> PaneHeaderParams { PaneHeaderParams { style, header_line } }

    #[test]
    fn batch_and_none_stay_legacy() {
        for want in [W::Never, W::Below, W::Embed, W::Replace, W::Float, W::Auto] {
            assert_eq!(place(false, params(S::Pill, M::Embed), want, true), P::Legacy);
            assert_eq!(place(true, params(S::None, M::Below), want, true), P::Legacy);
        }
    }

    #[test]
    fn the_buffer_overrides_the_frame() {
        let frame = params(S::Strip, M::Replace);
        assert_eq!(place(true, frame, W::Never, false), P::HeaderLineOnly);
        assert_eq!(place(true, frame, W::Below, true), P::StackBelow);
        assert_eq!(place(true, frame, W::Below, false), P::StackBelow);
        assert_eq!(place(true, frame, W::Embed, true), P::EmbedHeaderLine);
        assert_eq!(place(true, frame, W::Embed, false), P::TabOnly);
        assert_eq!(place(true, params(S::Pill, M::Embed), W::Replace, true), P::HeaderLineOnly);
        assert_eq!(place(true, params(S::Pill, M::Embed), W::Replace, false), P::TabOnly);
    }

    #[test]
    fn auto_follows_the_frame() {
        for (mode, with) in [(M::Embed, P::EmbedHeaderLine), (M::Below, P::StackBelow), (M::Replace, P::HeaderLineOnly)] {
            assert_eq!(place(true, params(S::Pill, mode), W::Auto, true), with);
            assert_eq!(place(true, params(S::Pill, mode), W::Auto, false), P::TabOnly);
        }
        assert_eq!(W::named(Some("auto")), W::Auto);
        assert_eq!(W::named(None), W::Auto);
        assert_eq!(W::named(Some("below")), W::Below);
    }

    #[test]
    fn float_has_no_band_whatever_the_frame_or_header_line() {
        assert_eq!(W::named(Some("float")), W::Float);
        for style in [S::Pill, S::Strip] {
            for mode in [M::Embed, M::Below, M::Replace] {
                for header_line in [false, true] {
                    let placed = place(true, params(style, mode), W::Float, header_line);
                    assert_eq!(placed, P::FloatUnfocused);
                    assert!(!placed.has_tab());
                }
            }
        }
        assert_eq!(place(false, params(S::Pill, M::Embed), W::Float, true), P::Legacy);
        assert_eq!(place(true, params(S::None, M::Embed), W::Float, false), P::Legacy);
    }
}

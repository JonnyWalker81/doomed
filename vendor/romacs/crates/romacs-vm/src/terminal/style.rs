//! Terminal colours, typography flags, cursor shapes, and face projection.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use romacs_layout_input::{CursorKind, Decor, Face, Line};

/// Terminal defaults follow the editor theme: the default colours and the
/// sixteen base colours (`ansi-color-*' faces) a session has not set itself;
/// a colour the session set, and the 256-colour cube and greys, stay literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
pub enum TerminalColor {
    Foreground,
    Background,
    DimForeground,
    Ansi(u8),
    DimAnsi(u8),
    Rgb([u8; 3]),
    Palette { index: u16, fallback: TerminalFallback },
}

/// What a palette entry means before the terminal program sets it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
pub enum TerminalFallback {
    Foreground,
    DimForeground,
    Ansi(u8),
    DimAnsi(u8),
    Rgb([u8; 3]),
}

pub type TerminalPalette = Arc<[(u16, [u8; 3])]>;

/// The sixteen base colours where no theme gives them: Alacritty's.
pub const DEFAULT_ANSI: [[u8; 3]; 16] = [
    [24, 24, 24], [172, 66, 66], [144, 169, 89], [244, 191, 117],
    [106, 159, 181], [170, 117, 159], [117, 181, 170], [216, 216, 216],
    [107, 107, 107], [197, 85, 85], [170, 194, 110], [254, 202, 136],
    [130, 184, 200], [194, 140, 184], [147, 211, 195], [248, 248, 248],
];

/// A colour at the 0.66 factor a dim cell draws in (Alacritty's factor).
#[must_use]
pub const fn dim(rgb: [u8; 3]) -> [u8; 3] {
    [
        ((rgb[0] as u32 * 66) / 100) as u8,
        ((rgb[1] as u32 * 66) / 100) as u8,
        ((rgb[2] as u32 * 66) / 100) as u8,
    ]
}

/// Underline variant mapped to `romacs_layout_input::Line::style`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
#[repr(u8)]
pub enum TerminalUnderline {
    #[default]
    None = 0,
    Single = 1,
    Double = 2,
    Curly = 3,
    Dotted = 4,
    Dashed = 5,
}

impl TerminalUnderline {
    #[must_use]
    pub const fn code(self) -> Option<u8> {
        match self {
            Self::None => None,
            Self::Single => Some(1),
            Self::Double => Some(2),
            Self::Curly => Some(3),
            Self::Dotted => Some(4),
            Self::Dashed => Some(5),
        }
    }
}

/// Terminal cursor shape reported by DECSCUSR / DECTCEM.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
#[repr(u8)]
pub enum TerminalCursorShape {
    #[default]
    Block = 0,
    Underline = 1,
    Beam = 2,
    Hollow = 3,
    Hidden = 4,
}

impl TerminalCursorShape {
    #[must_use]
    pub const fn from_wire(code: u8) -> Self {
        match code {
            1 => Self::Underline,
            2 => Self::Beam,
            3 => Self::Hollow,
            4 => Self::Hidden,
            _ => Self::Block,
        }
    }

    #[must_use]
    pub const fn to_layout_kind(self) -> CursorKind {
        match self {
            Self::Block => CursorKind::Box,
            Self::Underline => CursorKind::Hbar(2),
            Self::Beam => CursorKind::Bar(2),
            Self::Hollow => CursorKind::Hollow,
            Self::Hidden => CursorKind::None,
        }
    }
}

/// An immutable cell style projected without creating global Lisp faces.
#[expect(clippy::struct_excessive_bools, reason = "cell typography flags match VT SGR attributes")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
pub struct TerminalStyle {
    pub foreground: TerminalColor,
    pub background: TerminalColor,
    pub underline_color: Option<TerminalColor>,
    pub underline: TerminalUnderline,
    pub bold: bool,
    pub italic: bool,
    pub inverse: bool,
    pub hidden: bool,
    pub strike: bool,
}

impl Default for TerminalStyle {
    fn default() -> Self {
        Self {
            foreground: TerminalColor::Foreground,
            background: TerminalColor::Background,
            underline_color: None,
            underline: TerminalUnderline::None,
            bold: false,
            italic: false,
            inverse: false,
            hidden: false,
            strike: false,
        }
    }
}

fn resolve_palette_color(color: TerminalColor, palette: &[(u16, [u8; 3])]) -> TerminalColor {
    let TerminalColor::Palette { index, fallback } = color else { return color };
    let lookup = |slot| palette.iter().find_map(|&(i, rgb)| (i == slot).then_some(rgb));
    if let Some(value) = lookup(index) {
        return TerminalColor::Rgb(value);
    }
    match fallback {
        TerminalFallback::Foreground => TerminalColor::Foreground,
        TerminalFallback::DimForeground => TerminalColor::DimForeground,
        TerminalFallback::Ansi(n) => TerminalColor::Ansi(n),
        TerminalFallback::DimAnsi(n) => {
            lookup(u16::from(n)).map_or(TerminalColor::DimAnsi(n), |value| TerminalColor::Rgb(dim(value)))
        }
        TerminalFallback::Rgb(value) => TerminalColor::Rgb(value),
    }
}

fn resolve_rgb(color: TerminalColor, default: &Face, ansi: &[[u8; 3]; 16]) -> [u8; 3] {
    match color {
        TerminalColor::Foreground => default.foreground,
        TerminalColor::Background => default.background,
        TerminalColor::DimForeground => dim(default.foreground),
        TerminalColor::Ansi(n) => ansi[usize::from(n) % 16],
        TerminalColor::DimAnsi(n) => dim(ansi[usize::from(n) % 16]),
        TerminalColor::Rgb(rgb) => rgb,
        TerminalColor::Palette { .. } => unreachable!("terminal palette resolved before drawing"),
    }
}

impl TerminalStyle {
    /// Resolve named and indexed colours against the current terminal palette.
    #[must_use]
    pub fn with_palette(self, palette: &[(u16, [u8; 3])]) -> Self {
        Self {
            foreground: resolve_palette_color(self.foreground, palette),
            background: resolve_palette_color(self.background, palette),
            underline_color: self.underline_color.map(|c| resolve_palette_color(c, palette)),
            ..self
        }
    }

    /// The face this style draws in over DEFAULT, with ANSI resolved from the theme.
    #[must_use]
    pub(crate) fn face(self, default: &Face, ansi: &[[u8; 3]; 16]) -> Face {
        let (mut foreground, mut background) = (
            resolve_rgb(self.foreground, default, ansi),
            resolve_rgb(self.background, default, ansi),
        );
        if self.inverse {
            std::mem::swap(&mut foreground, &mut background);
        }
        if self.hidden {
            foreground = background;
        }
        let underline = self.underline.code().map(|style| Line {
            style,
            color: self.underline_color.map(|c| resolve_rgb(c, default, ansi)),
            position: None,
        });
        let strike = self.strike.then_some(Line { style: 1, color: None, position: None });
        Face {
            foreground,
            background,
            weight: if self.bold { default.weight.max(700) } else { default.weight },
            italic: self.italic || default.italic,
            decor: Decor { underline, strike, ..default.decor },
            ..default.clone()
        }
    }
}

/// A half-open UTF-8 byte range in the terminal's logical text projection.
#[derive(Clone, Debug, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct TerminalStyleRun {
    pub bytes: Range<usize>,
    pub style: TerminalStyle,
}

#[derive(Default, romacs_snapshot::Snapshot)]
pub(crate) struct TerminalStyles {
    origin: usize,
    runs: VecDeque<TerminalStyleRun>,
    layout_runs: usize,
}

impl TerminalStyles {
    pub(crate) fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    pub(crate) fn has_layout_change(&self) -> bool {
        self.layout_runs > 0
    }

    fn affects_layout(style: TerminalStyle) -> bool {
        style.bold || style.italic
    }

    pub(crate) fn replace(&mut self, keep: Range<usize>, added: Vec<TerminalStyleRun>) {
        let head = self.origin + keep.start;
        let tail = self.origin + keep.end;
        while self.runs.front().is_some_and(|run| run.bytes.end <= head) {
            if let Some(removed) = self.runs.pop_front()
                && Self::affects_layout(removed.style)
            {
                self.layout_runs = self.layout_runs.saturating_sub(1);
            }
        }
        while self.runs.back().is_some_and(|run| run.bytes.start >= tail) {
            if let Some(removed) = self.runs.pop_back()
                && Self::affects_layout(removed.style)
            {
                self.layout_runs = self.layout_runs.saturating_sub(1);
            }
        }
        if keep.is_empty() {
            self.runs.clear();
            self.origin = 0;
            self.layout_runs = 0;
        } else {
            self.origin = head;
            if let Some(first) = self.runs.front_mut() {
                first.bytes.start = first.bytes.start.max(head);
            }
            if let Some(last) = self.runs.back_mut() {
                last.bytes.end = last.bytes.end.min(tail);
            }
        }
        for mut run in added {
            if Self::affects_layout(run.style) {
                self.layout_runs += 1;
            }
            run.bytes.start += self.origin;
            run.bytes.end += self.origin;
            self.runs.push_back(run);
        }
    }

    pub(crate) fn in_range(&self, bytes: Range<usize>) -> Vec<TerminalStyleRun> {
        let (from, to) = (self.origin + bytes.start, self.origin + bytes.end);
        let start = self.runs.partition_point(|run| run.bytes.end <= from);
        (start..self.runs.len())
            .map_while(|index| {
                let run = &self.runs[index];
                (run.bytes.start < to).then(|| TerminalStyleRun {
                    bytes: run.bytes.start - self.origin..run.bytes.end - self.origin,
                    style: run.style,
                })
            })
            .collect()
    }

    pub(crate) fn hidden_ranges(&self, from_byte: usize) -> Vec<Range<usize>> {
        let from = self.origin + from_byte;
        let start = self.runs.partition_point(|run| run.bytes.end <= from);
        (start..self.runs.len())
            .filter_map(|index| {
                let run = &self.runs[index];
                run.style.hidden.then(|| {
                    run.bytes.start.saturating_sub(self.origin)..run.bytes.end.saturating_sub(self.origin)
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_face() -> Face {
        Face {
            decor: Decor::default(),
            foreground: [200, 200, 200],
            background: [0, 0, 0],
            family: String::new(),
            pixel_size: 10.0,
            weight: 400,
            italic: false,
            width: 5,
        }
    }

    #[test]
    fn base_colours_and_typography_map_to_layout_face() {
        let default = default_face();
        let mut ansi = DEFAULT_ANSI;
        ansi[1] = [100, 50, 10];
        let style = TerminalStyle {
            foreground: TerminalColor::DimAnsi(1),
            underline: TerminalUnderline::Curly,
            underline_color: Some(TerminalColor::Rgb([255, 0, 0])),
            bold: true,
            italic: true,
            strike: true,
            ..Default::default()
        };
        let face = style.face(&default, &ansi);
        assert_eq!(face.foreground, [66, 33, 6]);
        assert_eq!(face.weight, 700);
        assert!(face.italic);
        assert_eq!(face.decor.underline, Some(Line { style: 3, color: Some([255, 0, 0]), position: None }));
        assert_eq!(face.decor.strike, Some(Line { style: 1, color: None, position: None }));
    }
}

// What build.rs and the library both say of the font (each `include!`s it).

/// The font's family name, as Fontconfig and a face's `:family` know it.
pub const FAMILY: &str = "Romacs Icons";

/// The codepoint of the R of Romacs's mark, in the Supplementary Private
/// Use Area-A, which no Nerd Fonts glyph uses.
pub const ROMACS: u32 = 0xFE038;

/// The codepoint of Romacs Icons' ellipsis, one column wide: the layout
/// shows U+2026 in it where a face's font paints its own wider.
pub const ELLIPSIS: char = '\u{FE039}';

//! A pane header's text measured and cut in columns under the buffer's
//! width rule (a wide character two, an icon in a private-use area one):
//! a buffer's name cut in its middle or, a special one's, at its end, a
//! status at its end, each with one `…` of its columns; a header line
//! after its last whole segment that fits.
use crate::width_rule::WidthRule;
use std::borrow::Cow;

/// The columns C takes under RULE: an icon in a private-use area one.
fn char_columns(c: char, rule: Option<&WidthRule>) -> usize {
    if c.is_ascii() || matches!(c, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}') { 1 } else { rule.map_or(1, |r| r.width(c as u32)) }
}

/// The columns S takes under RULE (`char_columns`).
pub(super) fn text_columns(s: &str, rule: Option<&WidthRule>) -> usize {
    if s.is_ascii() { return s.len(); }
    s.chars().map(|c| char_columns(c, rule)).sum()
}

/// The end of TEXT's longest prefix of at most ROOM columns under RULE.
fn fitting(text: &str, room: usize, rule: Option<&WidthRule>) -> usize {
    let mut used = 0;
    text.char_indices().find(|&(_, c)| { used += char_columns(c, rule); used > room }).map_or(text.len(), |(at, _)| at)
}

/// The start of TEXT's longest suffix of at most ROOM columns under RULE.
fn fitting_tail(text: &str, room: usize, rule: Option<&WidthRule>) -> usize {
    let mut used = 0;
    text.char_indices().rev().find(|&(_, c)| { used += char_columns(c, rule); used > room }).map_or(0, |(at, c)| at + c.len_utf8())
}

/// The columns an ellipsis takes under RULE: two in a language
/// environment that makes `…` wide.
fn ellipsis(rule: Option<&WidthRule>) -> usize { char_columns('…', rule) }

/// NAME cut in its middle to WIDTH columns under RULE, an ellipsis where
/// it was cut; too narrow for one, its head alone.
pub(super) fn middle_cut<'a>(name: &'a str, width: usize, rule: Option<&WidthRule>) -> Cow<'a, str> {
    let ell = ellipsis(rule);
    if text_columns(name, rule) <= width { return Cow::Borrowed(name); }
    if width <= ell { return Cow::Borrowed(&name[..fitting(name, width, rule)]); }
    let room = width - ell;
    let (head, tail) = (fitting(name, room - room / 2, rule), fitting_tail(name, room / 2, rule));
    Cow::Owned(format!("{}…{}", &name[..head], &name[tail.max(head)..]))
}

/// NAME cut at its end to WIDTH columns under RULE (`word_cut`, back to a
/// blank that keeps 78% of the room), an ellipsis after it: a special
/// buffer's prose name keeps its readable start without dropping its tail
/// identifier when a tight space snap would lose too much.
pub(super) fn end_cut<'a>(name: &'a str, width: usize, rule: Option<&WidthRule>) -> Cow<'a, str> {
    match ellipsis_cut(name, width, rule, 78) {
        (cut, true) => Cow::Owned(format!("{}…", &name[..cut])),
        (cut, false) => Cow::Borrowed(&name[..cut]),
    }
}

/// Where TEXT is cut to fit ROOM columns under RULE before an ellipsis:
/// after its longest prefix that fits, back to the blank before a word it
/// would split where that keeps KEEP percent of ROOM, and before any
/// blank or `·`, `:`, `-` or `,` it would leave dangling.
fn word_cut(text: &str, room: usize, rule: Option<&WidthRule>, keep: usize) -> usize {
    let gap = |c: char| matches!(c, ' ' | '·' | ':' | '-' | ',');
    let mut cut = fitting(text, room, rule);
    let split = text[cut..].chars().next().is_some_and(|c| !gap(c)) && text[..cut].chars().next_back().is_some_and(|c| !gap(c));
    if split && let Some(blank) = text[..cut].rfind(' ') && text_columns(&text[..blank], rule) * 100 >= room * keep { cut = blank; }
    text[..cut].trim_end_matches(gap).len()
}

/// Where TEXT is cut to WIDTH columns under RULE, and whether an ellipsis
/// follows: none where it fits, or where WIDTH holds no more than one.
pub(super) fn ellipsis_cut(text: &str, width: usize, rule: Option<&WidthRule>, keep: usize) -> (usize, bool) {
    let ell = ellipsis(rule);
    if text_columns(text, rule) <= width { return (text.len(), false); }
    if width <= ell { return (fitting(text, width, rule), false); }
    (word_cut(text, width - ell, rule, keep), true)
}

/// Where TEXT, a header line of segments parted by two blanks or ` · `,
/// is cut to ROOM columns under RULE, and whether an ellipsis follows:
/// after its last whole segment that fits, none; else its first segment
/// cut with one (`ellipsis_cut`), or nothing where that leaves under four
/// columns.
pub(super) fn segment_cut(text: &str, room: usize, rule: Option<&WidthRule>) -> (usize, bool) {
    if text_columns(text, rule) <= room { return (text.len(), false); }
    let starts = text.match_indices("  ").chain(text.match_indices(" · ")).map(|(at, _)| at);
    let whole = starts.map(|at| text[..at].trim_end_matches([' ', '·']).len())
        .filter(|&end| !text[..end].trim_start().is_empty() && text_columns(&text[..end], rule) <= room).max();
    if let Some(end) = whole { return (end, false); }
    let (cut, ell) = ellipsis_cut(text, room, rule, 55);
    if text_columns(text[..cut].trim_start(), rule) < 4 { (0, false) } else { (cut, ell) }
}

/// The columns a tab's buffer name may take beside an embedded header
/// line, and whether its mode's name still shows: the whole tab, OVERHEAD
/// columns of pads, icon and glyphs, NAME of its buffer's name and MODE of
/// its mode's name and gap, in 48% of COLUMNS (18 at least), so the header
/// line keeps the rest. Name and mode show whole where they fit; else the
/// mode's name stays on a pane of 70 columns that leaves the name 18, and
/// goes on any other, the name keeping 14 columns at least.
pub(super) fn embedded_name_budget(columns: usize, overhead: usize, name: usize, mode: usize) -> (usize, bool) {
    let pill = (columns * 48 / 100).max(18);
    let fits = overhead + name + mode <= pill;
    if mode > 0 && (fits || (columns >= 70 && pill.saturating_sub(overhead + mode) >= 18)) { return (pill - overhead - mode, true); }
    (pill.saturating_sub(overhead).max(14), false)
}

#[cfg(test)]
mod tests {
    use super::{embedded_name_budget, end_cut, middle_cut, segment_cut, word_cut};

    /// A name cut in its middle takes one `…`, never more columns than it
    /// is given.
    #[test]
    fn a_cut_name_takes_one_ellipsis() {
        assert_eq!(middle_cut("abcdefghij", 10, None), "abcdefghij");
        assert_eq!(middle_cut("abcdefghijkl", 7, None), "abc…jkl");
        assert_eq!(middle_cut("abcdefghijkl", 8, None), "abcd…jkl");
        assert_eq!(middle_cut("abc", 1, None), "a");
    }

    /// A header line is cut at a gap, its trailing blanks and `·` dropped,
    /// unless that would lose more than 45% of the room: then mid-word.
    #[test]
    fn a_cut_header_line_ends_cleanly() {
        let text = "✦ gemini-4-neon · high  bypass  39%  24s";
        let cut = |room| &text[..word_cut(text, room, None, 55)];
        assert_eq!(cut(38), "✦ gemini-4-neon · high  bypass  39%");
        assert_eq!(cut(22), "✦ gemini-4-neon · high");
        assert_eq!(cut(20), "✦ gemini-4-neon", "no word split, no `·` left");
        assert_eq!(cut(13), "✦ gemini-4-ne", "a long word cut in its middle");
        assert_eq!(&"a-branch-name-with-no-gaps"[..word_cut("a-branch-name-with-no-gaps", 9, None, 55)], "a-branch", "no dangling `-`");
    }

    /// A special buffer's prose name keeps its readable start, cut back to
    /// a blank that keeps 78% of the room, preserving identifiers after `: `.
    #[test]
    fn a_prose_name_is_cut_at_its_end() {
        assert_eq!(end_cut("*agent: Romacs Status Bar*", 21, None), "*agent: Romacs Statu…");
        assert_eq!(end_cut("*agent: Romacs Status Bar*", 17, None), "*agent: Romacs…");
        assert_eq!(end_cut("*agent: Romacs Status Bar*", 26, None), "*agent: Romacs Status Bar*");
        assert_eq!(end_cut("*vc-status: romacs*", 17, None), "*vc-status: roma…");
        assert_eq!(end_cut("*Compilation: cargo test*", 20, None), "*Compilation: cargo…");
        assert_eq!(end_cut("*abc*", 1, None), "*");
    }

    /// A header line drops its last whole segments, no `…`; a first
    /// segment too long alone is cut with one, or not shown as a stub.
    #[test]
    fn a_header_line_drops_whole_segments() {
        let agent = "✦ gemini-4-neon · high  bypass  39%  24s · C-c TAB stops";
        let cut = |text: &'static str, room| { let (at, ell) = segment_cut(text, room, None); format!("{}{}", &text[..at], if ell { "…" } else { "" }) };
        assert_eq!(cut(agent, 60), agent);
        assert_eq!(cut(agent, 37), "✦ gemini-4-neon · high  bypass  39%");
        assert_eq!(cut(agent, 41), "✦ gemini-4-neon · high  bypass  39%  24s");
        assert_eq!(cut(agent, 24), "✦ gemini-4-neon · high");
        assert_eq!(cut("feat/pane-header-unified  2 modified · clean upstream", 26), "feat/pane-header-unified");
        assert_eq!(cut("  feat/pane-header-unified  2 modified", 28), "  feat/pane-header-unified", "the gap before it kept");
        assert_eq!(cut("feat/pane-header-unified  2 modified", 12), "feat/pane-h…", "one long segment");
        assert_eq!(cut("abcdefgh  ij", 4), "", "no stub");
    }

    /// The whole tab keeps to 48% of a pane beside its header line: name
    /// and mode both where they fit; else a pane under 70 columns drops
    /// the mode's name, as does one where it would leave the name under 18.
    #[test]
    fn a_tab_beside_a_header_line_keeps_to_its_budget() {
        assert_eq!(embedded_name_budget(72, 4, 26, 7), (23, true));
        assert_eq!(embedded_name_budget(49, 4, 19, 4), (19, false), "*vc-status: romacs* fits whole");
        assert_eq!(embedded_name_budget(48, 4, 26, 7), (19, false));
        assert_eq!(embedded_name_budget(48, 2, 5, 4), (17, true), "a short name keeps its mode");
        assert_eq!(embedded_name_budget(76, 4, 40, 15), (32, false), "a mode that leaves the name under 18 goes");
        assert_eq!(embedded_name_budget(20, 30, 40, 5), (14, false), "a floor for the name");
    }
}

//! The paren `show-paren-mode' shows near point (paren.el's
//! `show-paren--locate-near-paren' and its two helpers): a few syntax reads
//! around point over the scanner's view, which honours `syntax-table'
//! properties as the scan does. Nothing here stops for Lisp.
use super::{Pos, Text, SCHARQUOTE, SCLOSE, SESCAPE, SOPEN, SQUOTE, SWHITESPACE, prefix};

/// The accessible text: BEGV and ZV.
#[derive(Clone, Copy)]
pub(crate) struct Bounds { pub begv: Pos, pub zv: Pos }

/// The line around point as `beginning-of-line' and `end-of-line' see it,
/// fields respected: `show-paren-when-point-in-periphery' reads it.
#[derive(Clone, Copy)]
pub(crate) struct Line { pub bol: i64, pub eol: i64 }

/// A paren found: (DIR . OUTSIDE), DIR 1 for an opener, -1 for a closer,
/// OUTSIDE the buffer position of its outer side.
pub(crate) type Paren = (i64, i64);

/// `show-paren--unescaped-p': an even run of escape and character-quote
/// syntax before POS, as `(skip-syntax-backward "/\\")' counts it.
pub(crate) fn unescaped<T: Text>(text: &T, bounds: Bounds, pos: i64) -> bool {
    let mut at = text.pos(pos);
    let mut escapes = 0_u32;
    while at.char > bounds.begv.char {
        let before = text.dec(at);
        if !matches!(text.syntax(before) & 0xff, SESCAPE | SCHARQUOTE) { break; }
        escapes += 1;
        at = before;
    }
    escapes % 2 == 0
}

/// `show-paren--categorize-paren': the unescaped paren after POS, if any.
pub(crate) fn categorize<T: Text>(text: &T, bounds: Bounds, pos: i64) -> Option<Paren> {
    // `syntax-after' is nil outside the accessible text.
    if pos < bounds.begv.char || pos >= bounds.zv.char { return None; }
    match text.syntax(text.pos(pos)) & 0xff {
        SOPEN if unescaped(text, bounds, pos) => Some((1, pos)),
        SCLOSE if unescaped(text, bounds, pos) => Some((-1, pos + 1)),
        _ => None,
    }
}

/// `show-paren--locate-near-paren' at POINT: the paren just outside point,
/// else (INSIDE) just inside it, else (PERIPHERY, the line) at the code's
/// edge when point is in the whitespace before or after it.
pub(crate) fn locate<T: Text>(text: &T, bounds: Bounds, point: i64, inside: bool, periphery: Option<Line>) -> Option<Paren> {
    let before = categorize(text, bounds, point - 1);
    let after = categorize(text, bounds, point);
    match (before, after) {
        (Some(paren @ (-1, _)), _) | (_, Some(paren @ (1, _))) => return Some(paren),
        _ if inside && (before.is_some() || after.is_some()) => return before.or(after),
        _ => {}
    }
    let line = periphery?;
    let indentation = indentation(text, bounds, line);
    let code_end = code_end(text, line.eol, indentation);
    if point <= indentation {
        categorize(text, bounds, indentation).or_else(|| categorize(text, bounds, code_end - 1))
    } else if point >= code_end {
        categorize(text, bounds, code_end - 1)
    } else {
        None
    }
}

/// `back-to-indentation''s position on LINE: past the whitespace syntax
/// after its start, then back over prefix characters.
fn indentation<T: Text>(text: &T, bounds: Bounds, line: Line) -> i64 {
    let mut at = text.pos(line.bol);
    while at.char < line.eol && text.syntax(at) & 0xff == SWHITESPACE {
        at = text.inc(at);
    }
    // `backward-prefix-chars', its just-in-time propertizing left out.
    let mut start = at;
    while start.char > bounds.begv.char {
        let before = text.dec(start);
        let syntax = text.syntax(before);
        if !(syntax & 0xff == SQUOTE || prefix(syntax)) || !unescaped(text, bounds, before.char) { break; }
        start = before;
    }
    start.char
}

/// The end of LINE's code: its end, back over spaces and tabs, no further
/// back than INDENTATION (`(skip-chars-backward " \t" ind-pos)').
fn code_end<T: Text>(text: &T, eol: i64, indentation: i64) -> i64 {
    let mut at = text.pos(eol);
    while at.char > indentation {
        let before = text.dec(at);
        if !matches!(text.char_at(before), 0x20 | 0x09) { break; }
        at = before;
    }
    at.char
}

#[cfg(test)]
#[path = "near_paren_tests.rs"]
mod tests;

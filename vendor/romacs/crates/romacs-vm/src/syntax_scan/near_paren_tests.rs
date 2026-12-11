//! paren-tests.el's cases over the pure locate, plus escapes and the
//! periphery's prefix characters.
use super::*;
use crate::syntax_scan::tests::Plain;
use crate::syntax_scan::{SCLOSE, SESCAPE, SOPEN, SPUNCT, SQUOTE, SWHITESPACE, SWORD};

fn table(c: u8) -> i32 {
    match c {
        b'(' | b'[' => SOPEN, b')' | b']' => SCLOSE, b'\\' => SESCAPE, b' ' | b'\t' | b'\n' => SWHITESPACE,
        b'\'' => SQUOTE | 1 << 20, b'.' => SPUNCT, _ => SWORD,
    }
}

fn with<T>(text: &str, f: impl FnOnce(&Plain<fn(u8) -> i32>, Bounds) -> T) -> T {
    let plain = Plain { text: text.as_bytes().to_vec(), table: table as fn(u8) -> i32 };
    let bounds = Bounds { begv: plain.pos(1), zv: plain.pos(i64::MAX) };
    f(&plain, bounds)
}

/// The whole text as one line.
fn line(text: &str) -> Option<Line> {
    Some(Line { bol: 1, eol: text.len() as i64 + 1 })
}

#[test]
fn unescaped_counts_the_run_before() {
    with("(insert)", |t, b| assert!(unescaped(t, b, 8)));
    with("(insert\\)", |t, b| assert!(!unescaped(t, b, 9)));
    with("(insert\\\\)", |t, b| assert!(unescaped(t, b, 10)));
}

#[test]
fn categorize_gives_direction_and_outside() {
    with("(insert)", |t, b| {
        assert_eq!(categorize(t, b, 8), Some((-1, 9)));
        assert_eq!(categorize(t, b, 1), Some((1, 1)));
        assert_eq!(categorize(t, b, 2), None);
        assert_eq!(categorize(t, b, 0), None, "before the accessible text");
        assert_eq!(categorize(t, b, 9), None, "at its end");
    });
}

#[test]
fn locate_outside_then_inside() {
    with("(insert)", |t, b| {
        assert_eq!(locate(t, b, 9, false, None), Some((-1, 9)));
        assert_eq!(locate(t, b, 8, false, None), None);
        assert_eq!(locate(t, b, 1, false, None), Some((1, 1)));
        assert_eq!(locate(t, b, 2, false, None), None);
        assert_eq!(locate(t, b, 8, true, None), Some((-1, 9)));
        assert_eq!(locate(t, b, 2, true, None), Some((1, 1)));
    });
    // Point between `)' and `(': the closer before wins.
    with("(a)(b)", |t, b| assert_eq!(locate(t, b, 4, false, None), Some((-1, 4))));
}

#[test]
fn locate_in_periphery() {
    let text = " (insert) ";
    with(text, |t, b| {
        let l = line(text);
        assert_eq!(locate(t, b, 11, false, l), Some((-1, 10)));
        assert_eq!(locate(t, b, 9, false, l), None);
        assert_eq!(locate(t, b, 1, false, l), Some((1, 2)));
        assert_eq!(locate(t, b, 2, false, l), Some((1, 2)));
        assert_eq!(locate(t, b, 3, false, l), None);
    });
    // Indentation stops at the quote, no paren: the closer at the code's end shows.
    let text = "  '(a)";
    with(text, |t, b| assert_eq!(locate(t, b, 1, false, line(text)), Some((-1, 7))));
}

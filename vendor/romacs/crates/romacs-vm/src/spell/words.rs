//! The words of a text that a dictionary is asked about, with the skip
//! rules that keep code-like tokens out: a whitespace-separated chunk that
//! is a URL, an address, a path or code is skipped whole, and so is a word
//! in capitals, with a digit, in camelCase, or of one letter.

use std::ops::Range;
use unicode_general_category::{GeneralCategory, get_general_category};

/// One word to check: where it is, in characters and in bytes of the text,
/// and whether an apostrophe follows it (a Greek elision such as `ἀπ'`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub chars: Range<usize>,
    pub bytes: Range<usize>,
    pub elided: bool,
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}' | '\u{02BC}')
}

/// A letter, a combining mark, or a Greek breathing written as a spacing
/// character (koronis, psili, dasia), which polytonic dictionaries list.
fn is_letter(c: char) -> bool {
    c.is_alphabetic()
        || matches!(c, '\u{1FBD}' | '\u{1FBF}' | '\u{1FFE}')
        || matches!(get_general_category(c),
            GeneralCategory::NonspacingMark | GeneralCategory::SpacingMark | GeneralCategory::EnclosingMark)
}

/// Whether CHUNK, a run of non-space text, is a URL, an e-mail address, a
/// path or a piece of code, none of which is prose.
fn code_chunk(chunk: &str) -> bool {
    chunk.starts_with("www.")
        || chunk.contains(['@', '/', '\\', '_', '=', '`', '<', '>', '{', '}', '|'])
}

/// Whether WORD is checked: two letters or more, not all capitals, no
/// capital after a lower-case letter (camelCase, `iPhone`). A script
/// without case (Hebrew, Arabic) has neither.
fn checkable(word: &str) -> bool {
    let mut letters = 0;
    let (mut lower, mut upper, mut upper_after_first) = (false, false, false);
    for c in word.chars().filter(|c| c.is_alphabetic()) {
        letters += 1;
        if c.is_lowercase() {
            lower = true;
        } else if c.is_uppercase() {
            upper = true;
            upper_after_first |= letters > 1;
        }
    }
    letters > 1 && (lower || !upper) && !upper_after_first
}

/// The words of TEXT, in order.
pub fn words(text: &str) -> Vec<Word> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().enumerate().peekable();
    while let Some(&(_, (byte, c))) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let chunk_end = text[byte..].find(char::is_whitespace).map_or(text.len(), |n| byte + n);
        let chunk: Vec<(usize, (usize, char))> = chars.by_ref().take_while(|&(_, (b, _))| b < chunk_end).collect();
        if !code_chunk(&text[byte..chunk_end]) {
            chunk_words(text, &chunk, chunk_end, &mut out);
        }
        // `take_while' ate the whitespace after the chunk.
    }
    out
}

/// The words of one chunk, given as (character index, (byte, char)).
fn chunk_words(text: &str, chunk: &[(usize, (usize, char))], chunk_end: usize, out: &mut Vec<Word>) {
    let mut k = 0;
    while k < chunk.len() {
        let (start_char, (start_byte, c)) = chunk[k];
        if is_apostrophe(c) || !(is_letter(c) || c.is_ascii_digit()) {
            k += 1;
            continue;
        }
        let mut end = k;
        let mut digit = false;
        while end < chunk.len() {
            let c = chunk[end].1.1;
            let part = if is_apostrophe(c) {
                chunk.get(end + 1).is_some_and(|n| is_letter(n.1.1) && !is_apostrophe(n.1.1))
            } else { is_letter(c) || c.is_alphanumeric() };
            if !part {
                break;
            }
            digit |= c.is_numeric();
            end += 1;
        }
        let (end_char, end_byte) = chunk.get(end).map_or((start_char + (end - k), chunk_end), |&(i, (b, _))| (i, b));
        let word = &text[start_byte..end_byte];
        if !digit && checkable(word) {
            let elided = chunk.get(end).is_some_and(|n| is_apostrophe(n.1.1));
            out.push(Word { chars: start_char..end_char, bytes: start_byte..end_byte, elided });
        }
        k = end;
    }
}

/// R, offsets into CHARS, widened to whole whitespace-separated chunks:
/// what an edit inside R may have changed the words of, since a chunk is
/// skipped or split as a whole. An edge of R on whitespace stays: R does
/// not reach the chunk past it. Empty, R widens to the chunk around it.
#[must_use]
pub fn chunk_bounds(chars: &[char], r: Range<usize>) -> Range<usize> {
    let end = r.end.min(chars.len());
    let start = r.start.min(end);
    let (back, ahead) = if start < end { (!chars[start].is_whitespace(), !chars[end - 1].is_whitespace()) } else { (true, true) };
    let start = if back { chars[..start].iter().rposition(|c| c.is_whitespace()).map_or(0, |i| i + 1) } else { start };
    let end = if ahead { chars[end..].iter().position(|c| c.is_whitespace()).map_or(chars.len(), |i| end + i) } else { end };
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(text: &str) -> Vec<&str> {
        words(text).into_iter().map(|w| &text[w.bytes]).collect()
    }

    #[test]
    fn splits_prose_and_keeps_inner_apostrophes() {
        assert_eq!(texts("Don't stop, well-known words."), ["Don't", "stop", "well", "known", "words"]);
    }

    #[test]
    fn skips_code_like_chunks_and_words() {
        assert_eq!(texts("see https://x.org a@b.c src/main.rs foo_bar `sym' x=1"), ["see"]);
        assert_eq!(texts("NASA camelCase iPhone v2 abc123 I a"), Vec::<&str>::new());
    }

    #[test]
    fn character_positions_count_multibyte_text() {
        let text = "ἀγάπη καὶ λόγος";
        let w = words(text);
        assert_eq!(w.iter().map(|w| w.chars.clone()).collect::<Vec<_>>(), [0..5, 6..9, 10..15]);
        assert_eq!(&text[w[2].bytes.clone()], "λόγος");
    }

    #[test]
    fn notes_elision_and_breathing_marks() {
        let w = words("ἀπ' ᾿Ισαρήλ");
        assert!(w[0].elided);
        assert_eq!(w[1].chars, 4..11);
    }

    #[test]
    fn modifier_apostrophe_elides_and_uncased_scripts_count() {
        let w = words("ἀπʼ שלום");
        assert!(w[0].elided);
        assert_eq!(w[0].chars, 0..2);
        assert_eq!(w[1].chars, 4..8);
    }

    #[test]
    fn chunk_bounds_reach_whitespace() {
        let bounds = |text: &str, r| chunk_bounds(&text.chars().collect::<Vec<_>>(), r);
        assert_eq!(bounds("hello world now", 7..8), 6..11);
        assert_eq!(bounds("wrld-hello/", 10..11), 0..11);
        assert_eq!(bounds("a b", 1..2), 1..2);
        assert_eq!(bounds("ab  cd", 1..3), 0..3);
        // A range ending on a line's newline stops short of the next line.
        assert_eq!(bounds("hello\nqwzx", 0..6), 0..6);
        assert_eq!(bounds("hello\nqwzx", 5..5), 0..5);
    }

    #[test]
    fn combining_marks_stay_inside_words() {
        let text = "cafe\u{301} ok";
        assert_eq!(texts(text), ["cafe\u{301}", "ok"]);
    }
}

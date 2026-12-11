//! Checking a text against a set of dictionaries, and suggesting.
//!
//! A word is asked only of the dictionaries of its script: with `en_US` and
//! `el_GR` both on, an English word is checked by `en_US` alone, and a word
//! in a script no dictionary covers is never flagged. Words are put in NFC
//! first, since no dictionary lists decomposed spellings.

use super::dict::{Dictionary, script_of};
use super::words::words;
use std::collections::HashMap;
use std::ops::Range;

/// How few fast suggestions make the slow n-gram pass run as well.
const FEW_SUGGESTIONS: usize = 3;

/// WORD in NFC, when that differs from it.
fn nfc(word: &str) -> Option<String> {
    let composed = icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(word);
    (composed != word).then(|| composed.into_owned())
}

/// The dictionaries of DICTS that WORD's script asks.
fn asked<'a>(dicts: &'a [&'a Dictionary], word: &str) -> impl Iterator<Item = &'a Dictionary> + 'a {
    let script = script_of(word);
    dicts.iter().copied().filter(move |d| d.script.is_some() && d.script == script)
}

/// Whether some dictionary of DICTS accepts WORD, or, when ELIDED, it with
/// its apostrophe.
fn accepted(dicts: &[&Dictionary], word: &str, elided: bool) -> bool {
    let elision = elided.then(|| format!("{word}'"));
    asked(dicts, word).any(|d| d.check(word) || elision.as_deref().is_some_and(|w| d.check(w)))
}

/// Whether WORD is wrong in DICTS: some dictionary of its script exists and
/// none accepts it as written or in NFC, nor, when ELIDED, with its
/// apostrophe. As written comes first: a dictionary may list spellings NFC
/// changes (Greek oxia accents).
#[must_use]
pub fn wrong(dicts: &[&Dictionary], word: &str, elided: bool) -> bool {
    asked(dicts, word).next().is_some()
        && !accepted(dicts, word, elided)
        && nfc(word).is_none_or(|w| !accepted(dicts, &w, elided))
}

/// The character ranges of TEXT's misspelled words.
#[must_use]
pub fn misspelled(dicts: &[&Dictionary], text: &str) -> Vec<Range<usize>> {
    let mut seen: HashMap<(&str, bool), bool> = HashMap::new();
    words(text).into_iter()
        .filter(|w| {
            let key = (&text[w.bytes.clone()], w.elided);
            *seen.entry(key).or_insert_with(|| wrong(dicts, key.0, key.1))
        })
        .map(|w| w.chars)
        .collect()
}

/// Suggestions for WORD from the dictionaries of its script, in their
/// order, each once: the fast pass, and n-grams only when it found few.
#[must_use]
pub fn suggest(dicts: &[&Dictionary], word: &str) -> Vec<String> {
    let word = nfc(word).unwrap_or_else(|| word.to_owned());
    let pass = |ngrams: bool, out: &mut Vec<String>| {
        let mut one = Vec::new();
        for d in asked(dicts, &word) {
            d.suggest(&word, ngrams, &mut one);
            for s in one.drain(..) {
                if !out.contains(&s) { out.push(s); }
            }
        }
    };
    let mut out = Vec::new();
    pass(false, &mut out);
    if out.len() < FEW_SUGGESTIONS {
        pass(true, &mut out);
    }
    out
}

#[cfg(test)]
#[expect(clippy::single_range_in_vec_init, reason = "one span or one error is a case")]
mod tests {
    use super::*;
    use crate::spell::dict::tests::{english, greek};

    #[test]
    fn flags_each_language_only_by_its_own_dictionaries() {
        let (en, el) = (english(), greek());
        let text = "hello wrld καὶ λογος";
        assert_eq!(misspelled(&[&en, &el], text), [6..10, 15..20]);
        // With English alone, Greek words are not flagged.
        assert_eq!(misspelled(&[&en], text), [6..10]);
        assert_eq!(misspelled(&[&el], text), [15..20]);
    }

    #[test]
    fn accepts_elisions_and_decomposed_input() {
        let el = greek();
        assert!(misspelled(&[&el], "ἀπ' ἐκεῖ").len() == 1);
        assert!(misspelled(&[&el], "λο\u{301}γος").is_empty());
        // Oxia, which NFC makes tonos.
        assert!(misspelled(&[&el], "λ\u{1F79}γος").is_empty());
    }

    /// What the VM does after an edit: recheck the unchecked gaps of the
    /// shown text, widened to whole chunks.
    fn recheck(marks: &mut crate::spell::marks::Marks, dicts: &[&Dictionary], text: &str) {
        let chars: Vec<char> = text.chars().collect();
        let spans: Vec<Range<usize>> = marks.unchecked(0..chars.len()).into_iter()
            .map(|gap| crate::spell::words::chunk_bounds(&chars, gap)).collect();
        let found: Vec<Vec<Range<usize>>> = spans.iter()
            .map(|r| misspelled(dicts, &text.chars().skip(r.start).take(r.len()).collect::<String>())).collect();
        let id = marks.begin(&spans);
        marks.land(id, &found);
    }

    #[test]
    fn edits_recheck_whole_chunks() {
        let en = english();
        let mut marks = crate::spell::marks::Marks::default();
        recheck(&mut marks, &[&en], "hello wrld");
        assert_eq!(marks.errors_in(0..10), [6..10]);
        marks.edit(7, 7, 1);
        recheck(&mut marks, &[&en], "hello world");
        assert!(marks.errors_in(0..11).is_empty());
        let mut marks = crate::spell::marks::Marks::default();
        recheck(&mut marks, &[&en], "wrld-hello");
        assert_eq!(marks.errors_in(0..10), [0..4]);
        marks.edit(10, 10, 1);
        recheck(&mut marks, &[&en], "wrld-hello/");
        assert!(marks.errors_in(0..11).is_empty());
    }

    #[test]
    fn suggests_from_the_words_script() {
        let (en, el) = (english(), greek());
        let s = suggest(&[&en, &el], "helo");
        assert_eq!(s.first().map(String::as_str), Some("hello"));
        assert!(suggest(&[&en], "λογος").is_empty());
    }
}

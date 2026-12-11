//! A text's spell checking (`crate::spell`): the dictionaries it is checked
//! against, its marks, and the check out on the spell thread. It lives on
//! the text beside its other derived indexes, edited with it; the frame
//! step (`spell_frames`) lands answers and sends what a window shows
//! unchecked, and paint reads the marks. No Lisp value is held.

pub(crate) mod check;
pub(crate) mod dict;
pub(crate) mod marks;
pub(crate) mod service;
pub(crate) mod words;

use self::dict::Language;
use self::marks::Marks;
use self::service::SpellAnswer;
use std::ops::Range;

/// One text's spelling state. Off while it has no language. A copy (a
/// world image, a cloned buffer) keeps the languages and checks anew.
#[derive(Default, romacs_snapshot::Snapshot)]
#[snapshot(copied = SpellText::copied)]
pub(crate) struct SpellText {
    languages: Vec<Language>,
    marks: Marks,
    /// The check out: its id in `marks`, and where its answer arrives.
    // CELL(Plain): check handle holding a SpellAnswer slot, no Lisp value
    out: Option<(u64, SpellAnswer)>,
    /// `service::accepted` when the marks were last right.
    accepted: u64,
    /// Why the last answer's dictionaries failed to load, if they did.
    problems: Vec<String>,
}

/// A copy of a text is checked anew, against the same languages.
impl Clone for SpellText {
    fn clone(&self) -> Self {
        Self { languages: self.languages.clone(), ..Self::default() }
    }
}

impl SpellText {
    fn copied(self) -> Self {
        self.clone()
    }

    pub(crate) fn on(&self) -> bool {
        !self.languages.is_empty()
    }

    pub(crate) fn languages(&self) -> &[Language] {
        &self.languages
    }

    /// START..END of the text was replaced by INSERTED characters.
    pub(crate) fn edit(&mut self, start: usize, end: usize, inserted: usize) {
        if self.on() { self.marks.edit(start, end, inserted); }
    }

    /// Check against LANGUAGES from now on (none: off). Whether that
    /// changed anything shown.
    pub(crate) fn set_languages(&mut self, languages: Vec<Language>) -> bool {
        if languages == self.languages { return false; }
        let shown = self.on();
        *self = Self { languages, ..Self::default() };
        shown
    }

    /// The misspelled ranges overlapping R.
    pub(crate) fn errors_in(&self, r: Range<usize>) -> &[Range<usize>] {
        self.marks.errors_in(r)
    }

    /// Why the last check's dictionaries failed to load, if they did.
    pub(crate) fn problems(&self) -> &[String] {
        &self.problems
    }

    /// Whether a check is out.
    pub(crate) fn out(&self) -> bool {
        self.out.is_some()
    }

    /// Take the answer of the check out, if it arrived, and forget the
    /// marks if a word was accepted since they were made: whether the
    /// marks changed.
    pub(crate) fn land(&mut self) -> bool {
        let changed = self.catch_up();
        let Some((id, slot)) = &self.out else { return changed };
        let Some(answer) = service::take(slot) else { return changed };
        let id = *id;
        self.out = None;
        self.problems = answer.problems;
        self.marks.land(id, &answer.errors) || changed
    }

    /// Forget the marks if a word was accepted since they were made, and
    /// the check out with them: whether there were any.
    fn catch_up(&mut self) -> bool {
        let accepted = service::accepted();
        if accepted == self.accepted || !self.on() { return false; }
        self.accepted = accepted;
        self.marks.reset();
        self.out = None;
        true
    }

    /// Whether all of R is checked.
    pub(crate) fn settled(&self, r: Range<usize>) -> bool {
        self.marks.unchecked(r).is_empty()
    }

    /// Send SPANS (text positions, with their TEXTS) to be checked; WAKE
    /// is called when the answer is in. Land first: marks an accept made
    /// stale must go before the answer can land on them.
    pub(crate) fn send(&mut self, spans: &[Range<usize>], texts: Vec<String>, wake: Option<service::Wake>) {
        let id = self.marks.begin(spans);
        let job = service::Job { languages: self.languages.clone(), spans: texts };
        self.out = Some((id, service::check(job, wake)));
    }

    /// The spans to check of a window showing SHOWN, given the text's
    /// characters from FROM (CHARS, read past SHOWN on both sides; CLIPPED
    /// at either end when the read stopped short of the text's ends): the
    /// unchecked gaps of SHOWN widened to whole chunks, less any chunk cut
    /// by the read (checked once a window shows all of it) and the chunk
    /// holding POINT, a word still being typed.
    pub(crate) fn plan(&self, shown: Range<usize>, from: usize, chars: &[char], clipped: (bool, bool), point: Option<usize>) -> Vec<Range<usize>> {
        use self::words::chunk_bounds;
        let typed = point.filter(|p| (from..=from + chars.len()).contains(p)).map(|p| chunk_bounds(chars, p - from..p - from));
        let len = chars.len();
        let first = if clipped.0 { chunk_bounds(chars, 0..0).end } else { 0 };
        let last = if clipped.1 { chunk_bounds(chars, len..len).start } else { len };
        let mut spans: Vec<Range<usize>> = Vec::new();
        for gap in self.marks.unchecked(shown) {
            let local = chunk_bounds(chars, gap.start - from..gap.end - from);
            let local = local.start.max(first)..local.end.min(last);
            let pieces = match &typed {
                Some(t) if t.start <= local.end && local.start <= t.end => [local.start..t.start, t.end..local.end],
                _ => [local, 0..0],
            };
            for piece in pieces.into_iter().filter(|r| r.start < r.end) {
                let span = piece.start + from..piece.end + from;
                match spans.last_mut() {
                    Some(last) if last.end >= span.start => last.end = last.end.max(span.end),
                    _ => spans.push(span),
                }
            }
        }
        spans
    }
}

#[cfg(test)]
#[expect(clippy::single_range_in_vec_init, reason = "one span is a case")]
mod tests {
    use super::*;

    fn on() -> SpellText {
        let language = Language { name: "t".into(), aff: "/t.aff".into(), dic: "/t.dic".into(), personal: None };
        let mut spell = SpellText::default();
        spell.set_languages(vec![language]);
        spell
    }

    fn plan(spell: &SpellText, text: &str, shown: Range<usize>, clipped: (bool, bool), point: Option<usize>) -> Vec<Range<usize>> {
        let chars: Vec<char> = text.chars().collect();
        spell.plan(shown, 0, &chars, clipped, point)
    }

    #[test]
    fn plans_whole_chunks_of_what_is_shown() {
        let spell = on();
        assert_eq!(plan(&spell, "one two three four", 5..9, (false, false), None), [4..13]);
    }

    #[test]
    fn leaves_chunks_cut_by_the_read_and_the_word_at_point() {
        let spell = on();
        // The read starts inside a chunk: it waits until shown whole.
        assert_eq!(plan(&spell, "llo world", 0..9, (true, false), None), [3..9]);
        assert_eq!(plan(&spell, "hello wor", 0..9, (false, true), None), [0..6]);
        assert!(plan(&spell, "cut", 0..3, (true, true), None).is_empty());
        assert_eq!(plan(&spell, "hello wor", 0..9, (false, false), Some(9)), [0..6]);
        assert_eq!(plan(&spell, "one two three", 0..13, (false, false), Some(5)), [0..4, 7..13]);
    }

    #[test]
    fn languages_switch_resets_and_copies_start_fresh() {
        let mut spell = on();
        spell.send(&[0..3], vec!["abc".into()], None);
        assert!(spell.out());
        assert!(!spell.clone().out());
        assert!(spell.set_languages(Vec::new()));
        assert!(!spell.on() && !spell.out());
    }
}

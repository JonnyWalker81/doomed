//! The rows a filter keeps, for `romacs-match-rows' (prims/insert_rows.rs):
//! fzf's extended search in its exact mode, over a row's cells as a line.
use super::completion::CaseFold;
use super::insert_rows::ROWS_A_POLL;
use super::*;
use crate::fzf::{Corpus, Kind, Query, Scratch};

type R<T> = std::result::Result<T, Fault>;

/// A query each of whose terms is one ASCII word that must be in a row: what
/// a row in ASCII answers by its bytes.
struct Words(Vec<(Vec<u8>, bool)>);

impl Words {
    fn of(query: &Query, fold: Option<&CaseFold>) -> Option<Self> {
        if fold.is_some_and(|fold| !fold.plain_ascii()) {
            return None;
        }
        query.sets.iter().map(|set| match &set[..] {
            [term] if term.kind == Kind::Exact && !term.inverse && !term.text.contains(&(b' ' as u32)) => {
                let word = term.text.iter().map(|&c| u8::try_from(c).ok().filter(u8::is_ascii)).collect::<Option<Vec<u8>>>()?;
                Some((word, term.sensitive))
            }
            _ => None,
        }).collect::<Option<Vec<_>>>().map(Self)
    }

    /// Whether WORD is in TEXT.
    fn holds(word: &[u8], sensitive: bool, text: &[u8]) -> bool {
        let Some(&first) = word.first() else { return true };
        let here = |at: usize| text.get(at..at + word.len())
            .is_some_and(|text| if sensitive { text == word } else { text.eq_ignore_ascii_case(word) });
        if sensitive {
            memchr::memchr_iter(first, text).any(here)
        } else {
            memchr::memchr2_iter(first.to_ascii_lowercase(), first.to_ascii_uppercase(), text).any(here)
        }
    }
}

/// Decimal digits of N in BUFFER.
fn decimal(n: i64, buffer: &mut Vec<u8>) {
    use std::io::Write as _;
    buffer.clear();
    // A vector takes whatever is written.
    let _ = write!(buffer, "{n}");
}

impl Leaf<'_> {
    /// The rows of ROWS, COUNT of them from START, whose CELLS (their
    /// indices) QUERY matches.  A press quits.
    pub(crate) fn match_rows(&mut self, rows: Value, query: Value, cells: Value, start: usize, count: usize) -> R<Vec<Value>> {
        self.quittable(|cx| cx.matching_rows(rows, query, cells, start, count))
    }

    fn matching_rows(&mut self, rows: Value, query: Value, cells: Value, start: usize, count: usize) -> R<Vec<Value>> {
        let smart = self.intern("smart");
        let (mut query, mut fold) = self.fzf_query(query, smart)?;
        // Exact mode: a bare word is exact and a quoted one fuzzy.
        for term in query.sets.iter_mut().flatten().filter(|term| !term.inverse) {
            term.kind = match term.kind { Kind::Fuzzy => Kind::Exact, Kind::Exact => Kind::Fuzzy, kind => kind };
        }
        let cells = self.elements(cells)?.iter()
            .map(|&n| n.integer_value().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| Fault::Wrong("natnump", n)))
            .collect::<R<Vec<_>>>()?;
        let words = Words::of(&query, fold.as_ref());
        let rows: Vec<Value> = self.elements(rows)?.iter().skip(start).take(count).copied().collect();
        let (mut kept, mut corpus, mut scratch) = (vec![], Corpus::default(), Scratch::default());
        for (n, row) in rows.into_iter().enumerate() {
            if n % ROWS_A_POLL == 0 { self.native_poll()?; }
            let answer = match &words { Some(words) => self.words_in_row(words, row, &cells)?, None => None };
            let matched = match answer {
                Some(matched) => matched,
                None => {
                    self.row_line(&mut corpus, &mut fold, row, &cells)?;
                    crate::fzf::match_item(&mut scratch, &query, corpus.item(0), false).is_some()
                }
            };
            if matched {
                kept.push(row);
            }
        }
        Ok(kept)
    }

    /// Whether every word is in a cell of ROW, None when a cell is not ASCII.
    fn words_in_row(&self, words: &Words, row: Value, cells: &[usize]) -> R<Option<bool>> {
        let row = self.elements(row)?;
        let mut digits = vec![];
        let mut left = words.0.len();
        let mut found = [false; 8];
        if left > found.len() {
            return Ok(None);
        }
        for &cell in cells {
            let value = row.get(cell).copied().unwrap_or(Value::NIL);
            let text = match (value.integer_value(), self.vm.str_view(value)) {
                (Some(n), _) => { decimal(n, &mut digits); &digits[..] }
                (None, Some(view)) if view.bytes().is_ascii() => view.bytes(),
                (None, None) if value == Value::NIL => continue,
                _ => return Ok(None),
            };
            for (found, (word, sensitive)) in found.iter_mut().zip(&words.0) {
                if !*found && Words::holds(word, *sensitive, text) {
                    *found = true;
                    left -= 1;
                }
            }
        }
        Ok(Some(left == 0))
    }

    /// CORPUS's one candidate: ROW's CELLS, a space between them.
    fn row_line(&mut self, corpus: &mut Corpus, fold: &mut Option<CaseFold>, row: Value, cells: &[usize]) -> R<()> {
        (corpus.original.clear(), corpus.folded.clear(), corpus.bounds.clear());
        let row = self.elements(row)?.into_owned();
        let ascii = |corpus: &mut Corpus, fold: &Option<CaseFold>, text: &[u8]| {
            for &b in text {
                corpus.original.push(b as u32);
                if let Some(fold) = fold { corpus.folded.push(fold.ascii[b as usize]); }
            }
        };
        let mut digits = vec![];
        for (i, &cell) in cells.iter().enumerate() {
            if i > 0 { ascii(corpus, fold, b" "); }
            let value = row.get(cell).copied().unwrap_or(Value::NIL);
            match value.integer_value() {
                Some(n) => { decimal(n, &mut digits); ascii(corpus, fold, &digits); }
                // A cell of another type has no text to match.
                None if self.vm.str_view(value).is_some() => self.fzf_extend(corpus, fold, value)?,
                None => {}
            }
        }
        corpus.end(0);
        Ok(())
    }
}

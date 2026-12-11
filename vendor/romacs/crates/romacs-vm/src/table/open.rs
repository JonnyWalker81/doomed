//! Where a table hands its free entries out: the open cards
//! (`Table::open`). A card is open when a sweep left at least `OPEN_FREE`
//! of its entries free, and allocation takes free entries in open cards
//! alone, the lowest first, pushing at the end when none is left.
//!
//! So the young of a minor never land among a mostly old card's entries,
//! whatever a full left scattered in the old generation: a card the young
//! filled from open holds no more old entries than young ones (the card
//! the cursor stopped in part way, and cards stored into, can hold more).
//! The holes of a fuller card wait until enough of its neighbours die.
//! Each closed card is at least half in use, but the table as a whole is
//! not held to twice its entries in use: open cards, and what the young
//! left free in theirs, add to it (`table/AGENTS.md`).
use super::{CARD, FREE, LOW_BITS, Table, word_of};

/// Free entries a card needs, at a sweep, to be open: half of it.
const OPEN_FREE: usize = CARD / 2;

impl<T> Table<T> {
    /// The lowest free entry at or above `cursor` in an open card, the
    /// cursor left on it: each open card found with none on the way is
    /// closed. None when there is none, and the
    /// cursor past every card until a sweep opens one.
    #[inline(never)]
    pub(super) fn next_open_free(&mut self) -> Option<usize> {
        let mut from = self.cursor;
        while let Some(card) = self.next_open(from / CARD) {
            let start = from.max(card * CARD);
            let end = ((card + 1) * CARD).min(self.colors.len());
            let found = self.colors.as_slice().get(start..end).and_then(|colors| memchr::memchr(FREE, colors));
            if let Some(k) = found {
                self.cursor = start + k;
                return Some(start + k);
            }
            self.open[card / 64] &= !(1 << (card % 64));
            from = (card + 1) * CARD;
        }
        self.cursor = usize::MAX;
        None
    }
    /// The first open card at or above CARD.
    fn next_open(&self, card: usize) -> Option<usize> {
        let mut word = card / 64;
        let mut bits = self.open.get(word)? & (!0u64 << (card % 64));
        while bits == 0 {
            word += 1;
            bits = *self.open.get(word)?;
        }
        Some(word * 64 + bits.trailing_zeros() as usize)
    }
    /// After a sweep's books: each card of RUNS, what it swept (a minor's
    /// set cards, a full's every card), opened if it has `OPEN_FREE` free
    /// entries, the last card's part past the table's end counted free, and
    /// closed if not. The cursor goes down to the lowest opened, a full's to
    /// it whatever it was.
    pub(super) fn open_swept(&mut self, runs: &[std::ops::Range<usize>], minor: bool) {
        let cards = self.cards.len();
        self.open.resize(cards.div_ceil(64), 0);
        if !cards.is_multiple_of(64) && let Some(last) = self.open.last_mut() {
            *last &= (1 << (cards % 64)) - 1;
        }
        // Runs of whole cards, the last cut at the table's end, which a
        // full may have cut lower since.
        let len = self.colors.len();
        let mut lowest = usize::MAX;
        for run in runs.iter().map(|run| run.start.min(len)..run.end.min(len)) {
            for (k, colors) in self.colors[run.clone()].chunks(CARD).enumerate() {
                let card = run.start / CARD + k;
                let bit = 1 << (card % 64);
                if CARD - not_free(colors) >= OPEN_FREE {
                    self.open[card / 64] |= bit;
                    lowest = lowest.min(card);
                } else {
                    self.open[card / 64] &= !bit;
                }
            }
        }
        // On a card's start, so the next allocation asks the open cards
        // first (`next_free`): the one the cursor was in may be closed now.
        let opened = lowest.saturating_mul(CARD);
        let cursor = if minor { self.cursor.min(opened) } else { opened };
        self.cursor = cursor / CARD * CARD;
    }
    /// Whether card CARD is open, for tests.
    #[cfg(test)]
    pub(crate) fn is_open(&self, card: usize) -> bool {
        self.open.get(card / 64).is_some_and(|word| word & (1 << (card % 64)) != 0)
    }
}

/// How many of COLORS (a card's, at most 64) are not FREE, eight at a word.
fn not_free(colors: &[u8]) -> usize {
    let (words, rest) = colors.as_chunks::<8>();
    // Each byte's count, at most 8 a byte: their sum, in the top byte.
    let counts = words.iter().fold(not_free_bytes(word_of(rest)), |counts, word| counts + not_free_bytes(u64::from_le_bytes(*word)));
    usize::from(counts.wrapping_mul(LOW_BITS).to_le_bytes()[7])
}

/// A 1 in each byte of WORD that is not 0, a 0 in the rest.
#[inline]
fn not_free_bytes(word: u64) -> u64 {
    let word = word | word >> 4;
    let word = word | word >> 2;
    (word | word >> 1) & LOW_BITS
}

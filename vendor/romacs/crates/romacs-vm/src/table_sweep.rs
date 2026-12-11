//! One range's sweep of a table (`super::RawTable::sweep_range`): the
//! entries in use that no mark reached are freed, the rest made old, eight
//! colours at a time, and the restored image's untouched entries 64 at a time.
use super::{unreached, ImageSet, FREE, IN_USE, LOW_BITS, OLD};

/// A sweep of one range of a table (`RawTable::sweep_range`): its colours
/// and entries, the range's first index, and what it has counted so far.
pub(super) struct Sweep<'a, T, F> {
    pub(super) colors: &'a mut [u8],
    pub(super) entries: &'a mut [T],
    pub(super) base: usize,
    pub(super) sticky: u8,
    pub(super) old_too: u64,
    pub(super) dead: u8,
    pub(super) quarantine: bool,
    pub(super) destroy: &'a mut F,
    pub(super) freed: usize,
    pub(super) last: usize,
}

impl<T, F: FnMut(usize, &mut T)> Sweep<'_, T, F> {
    /// Sweep the eight entries (fewer at TO) from AT, which lie below the
    /// image's end when IMAGE, the image's entries being the set's: the next
    /// entry to sweep.
    #[inline]
    pub(super) fn step<const IMAGE: bool>(&mut self, at: usize, to: usize, image: &ImageSet) -> usize {
        let (colors, base) = (&mut *self.colors, self.base);
        // The image's untouched entries, 64 at a time: a block whose
        // remembered word is empty and whose colours are all OLD | IN_USE
        // (as the capture left them; a store would have remembered one)
        // keeps every entry and writes nothing.
        if IMAGE && (base + at).is_multiple_of(64) && at + 64 <= to && image.remembered[(base + at) / 64] == 0
            && colors[at..at + 64].chunks_exact(8).all(|word| u64::from_le_bytes(word.try_into().expect("eight colours")) == LOW_BITS * u64::from(OLD | IN_USE))
        {
            self.last = base + at + 64;
            return at + 64;
        }
        let end = (at + 8).min(to);
        if let Ok(bytes) = <[u8; 8]>::try_from(&colors[at..end]) {
            let permanent = if IMAGE { image.permanent_bytes(base + at) } else { 0 };
            self.word(at, u64::from_le_bytes(bytes), permanent);
            return end;
        }
        // A range's last word, cut short at its end: one entry at a time.
        for (i, (color, entry)) in (base + at..).zip(colors[at..end].iter_mut().zip(&mut self.entries[at..end])) {
            if unreached(*color, self.sticky) && !(IMAGE && image.permanent(i)) {
                (self.destroy)(i, entry);
                *color = self.dead;
                self.freed += 1;
                if self.quarantine { self.last = i + 1; }
            } else if *color != FREE {
                if *color & IN_USE != 0 && *color != OLD | IN_USE { *color = OLD | IN_USE; }
                self.last = i + 1;
            }
        }
        end
    }
    /// Sweep the eight entries from AT, whose colours are WORD, PERMANENT
    /// the image's untouched ones among them (`ImageSet::permanent_bytes`),
    /// all at once: each colour in use that no mark reached becomes `dead`,
    /// and every other in use exactly old, in one store (none where nothing
    /// changes, as for old entries to a minor); only the dead are visited,
    /// for DESTROY. A colour in use is reached by its mark, by `OLD` to a
    /// minor (`old_too`), or by being permanent.
    #[expect(clippy::inline_always, reason = "a minor's sweep calls it for every eight colours of its cards; left to `#[inline]`, it stayed a call")]
    #[inline(always)]
    fn word(&mut self, at: usize, word: u64, permanent: u64) {
        let in_use = word & LOW_BITS;
        let reached = (word >> 7 | (word >> 4 & self.old_too) | permanent) & in_use;
        let dead = in_use ^ reached;
        let swept = (word & !(in_use * 0xFF)) | (reached * u64::from(OLD | IN_USE)) | (dead * u64::from(self.dead));
        if swept != word && let Ok(colors) = <&mut [u8; 8]>::try_from(&mut self.colors[at..at + 8]) { *colors = swept.to_le_bytes(); }
        // Anything not FREE ends the table no lower: a survivor, a
        // quarantined entry, old or new.
        if swept != 0 { self.last = self.base + at + 8 - swept.leading_zeros() as usize / 8; }
        if dead == 0 { return; }
        // A byte of 0 or 1 each: their sum, in the top byte.
        self.freed += usize::from(dead.wrapping_mul(LOW_BITS).to_le_bytes()[7]);
        let (base, entries) = (self.base + at, &mut self.entries[at..at + 8]);
        if dead == LOW_BITS {
            // All eight, the young garbage of a minor's own cards.
            for (k, entry) in entries.iter_mut().enumerate() { (self.destroy)(base + k, entry); }
            return;
        }
        let mut bits = dead;
        while bits != 0 {
            let k = bits.trailing_zeros() as usize / 8;
            (self.destroy)(base + k, &mut entries[k]);
            bits &= bits - 1;
        }
    }
}

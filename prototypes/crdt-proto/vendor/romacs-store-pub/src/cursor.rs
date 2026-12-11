//! Owned reusable reader cursor over a [`Text`].
//!
//! Caches one bounded chunk (`<= CHUNK_BYTES`) and a character/byte/raw position
//! inside it so sequential reads and small motions run in O(1) with zero tree
//! walks, and random misses jump via the chunk's 512-byte block table.

use crate::chunk::{Chunk, Encoding, decode_raw_multibyte};
use crate::internal;
use crate::text::{Text, Work};

/// Reusable cursor state held beside a [`Text`]; call [`ReadCursor::reset`]
/// after mutating the text.
#[derive(Clone, Default)]
pub struct ReadCursor {
    chunk: Option<Chunk>,
    chunk_byte: usize,
    chunk_char: usize,
    local_byte: usize,
    local_char: usize,
    local_raw: usize,
    work: Work,
}

impl ReadCursor {
    /// Drop the cached chunk after mutating the text; keeps work counters monotonic.
    pub fn reset(&mut self) {
        self.chunk = None;
        (self.chunk_byte, self.chunk_char) = (0, 0);
        (self.local_byte, self.local_char, self.local_raw) = (0, 0, 0);
    }

    /// Monotonic work counters recorded by this cursor.
    #[must_use]
    pub fn work(&self) -> Work {
        self.work
    }

    /// Whether no chunk is currently cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.chunk.is_none()
    }

    /// Raw byte length of the currently cached chunk (0 when empty).
    #[must_use]
    pub fn chunk_len(&self) -> usize {
        self.chunk.as_ref().map_or(0, Chunk::raw_len)
    }

    /// Byte offset where 0-based character C starts (the length at/past the end).
    pub fn byte_of_char(&mut self, text: &Text, c: usize) -> usize {
        if c == 0 || text.is_ascii() {
            return c.min(text.len_bytes());
        }
        if c >= text.len_chars() || !self.ensure_char(text, c, false) {
            return text.len_bytes();
        }
        self.position_char(c - self.chunk_char);
        self.chunk_byte + self.local_byte
    }

    /// 0-based character offset of byte B, or `None` when out of range or off-boundary.
    pub fn char_of_byte(&mut self, text: &Text, b: usize) -> Option<usize> {
        let len = text.len_bytes();
        if b > len { return None; }
        if b == 0 { return Some(0); }
        if b == len { return Some(text.len_chars()); }
        if text.is_ascii() { return Some(b); }
        self.ensure_byte(text, b, false)
            .then(|| self.position_byte(b - self.chunk_byte))
            .filter(|&ok| ok)
            .map(|_| self.chunk_char + self.local_char)
    }

    /// Whether byte B lies on a character boundary (including 0 and EOF).
    pub fn is_boundary(&mut self, text: &Text, b: usize) -> bool {
        let len = text.len_bytes();
        if b == 0 || b == len { return true; }
        if b > len { return false; }
        if text.is_ascii() { return true; }
        if !self.ensure_byte(text, b, false) { return false; }
        let local = b - self.chunk_byte;
        if local == self.local_byte { return true; }
        let Some(chunk) = self.chunk.as_ref() else { return false };
        if chunk.is_expanded_raw() { self.position_byte(local) } else { chunk.is_boundary(local) }
    }

    /// Character code at 0-based character C, advancing the cursor for sequential
    /// forward (`c + 1`) or backward (`c - 1`) scans in O(1).
    #[inline]
    pub fn char_at_char(&mut self, text: &Text, c: usize) -> Option<u32> {
        if let Some(chunk) = self.chunk.as_ref()
            && c >= self.chunk_char
            && c < self.chunk_char + chunk.chars
        {
            let target = c - self.chunk_char;
            if target == self.local_char {
                return self.decode_fwd().map(|(code, _)| code);
            }
            if target + 1 == self.local_char {
                return self.decode_bwd().map(|(code, _)| code);
            }
        }
        self.char_at_char_slow(text, c)
    }

    fn char_at_char_slow(&mut self, text: &Text, c: usize) -> Option<u32> {
        if c >= text.len_chars() { return None; }
        if self.chunk.is_some() && c + 1 == self.chunk_char {
            return self.ensure_char(text, c, true).then(|| self.decode_bwd())?.map(|(code, _)| code);
        }
        if !self.ensure_char(text, c, false) { return None; }
        self.position_char(c - self.chunk_char);
        self.decode_fwd().map(|(code, _)| code)
    }

    /// GNU code and byte width at byte B; `None` at EOF or off-boundary.
    pub fn char_at_byte(&mut self, text: &Text, b: usize) -> Option<(u32, usize)> {
        if b >= text.len_bytes() { return None; }
        if let Some(chunk) = self.chunk.as_ref()
            && b == self.chunk_byte + self.local_byte
            && self.local_byte < chunk.gnu_len()
        {
            return self.decode_fwd();
        }
        if !self.ensure_byte(text, b, false) || !self.position_byte(b - self.chunk_byte) {
            return None;
        }
        self.decode_fwd()
    }

    /// GNU code and byte width before byte B; `None` at 0 or off-boundary.
    pub fn char_before_byte(&mut self, text: &Text, b: usize) -> Option<(u32, usize)> {
        if b == 0 || b > text.len_bytes() { return None; }
        if self.chunk.is_some()
            && b == self.chunk_byte + self.local_byte
            && self.local_byte > 0
        {
            return self.decode_bwd();
        }
        if !self.ensure_byte(text, b, true) || !self.position_byte(b - self.chunk_byte) {
            return None;
        }
        self.decode_bwd()
    }

    /// Byte offset N characters from byte FROM; `None` when out of bounds or off-boundary.
    #[inline]
    pub fn step_chars(&mut self, text: &Text, from: usize, n: i64) -> Option<usize> {
        if n == 1
            && let Some(chunk) = self.chunk.as_ref()
            && from == self.chunk_byte + self.local_byte
            && self.local_byte < chunk.gnu_len()
        {
            self.step_fwd()?;
            return Some(self.chunk_byte + self.local_byte);
        }
        if n == -1
            && self.chunk.is_some()
            && from == self.chunk_byte + self.local_byte
            && self.local_byte > 0
        {
            self.step_bwd()?;
            return Some(self.chunk_byte + self.local_byte);
        }
        if from > text.len_bytes() { return None; }
        if n == 0 { return Some(from); }
        self.step_many(text, from, n)
    }

    fn step_many(&mut self, text: &Text, mut at: usize, n: i64) -> Option<usize> {
        let forward = n > 0;
        let mut rem = usize::try_from(n.unsigned_abs()).ok()?;
        let len = text.len_bytes();
        while rem > 0 {
            if (forward && at >= len) || (!forward && at == 0) { return None; }
            if !self.ensure_byte(text, at, !forward) || !self.position_byte(at - self.chunk_byte) {
                return None;
            }
            let end = self.chunk.as_ref()?.gnu_len();
            while rem > 0 && if forward { self.local_byte < end } else { self.local_byte > 0 } {
                let w = if forward { self.step_fwd()? } else { self.step_bwd()? };
                at = if forward { at + w } else { at - w };
                rem -= 1;
            }
        }
        Some(at)
    }

    #[inline]
    fn step_fwd(&mut self) -> Option<usize> {
        let chunk = self.chunk.as_ref()?;
        let bytes = chunk.raw_slice();
        let (w, rw) = match chunk.enc {
            Encoding::Raw { multibyte: true } => (1 + usize::from(*bytes.get(self.local_raw)? >= 0x80), 1),
            Encoding::Raw { multibyte: false } => { let _ = bytes.get(self.local_byte)?; (1, 1) }
            Encoding::Internal { .. } => {
                let w = match *bytes.get(self.local_byte)? {
                    0..0x80 => 1,
                    0xC0..0xE0 => 2,
                    0xE0..0xF0 => 3,
                    0xF0..0xF8 => 4,
                    _ => return None,
                };
                (w, w)
            }
        };
        self.local_byte += w;
        self.local_raw += rw;
        self.local_char += 1;
        Some(w)
    }

    #[inline]
    fn step_bwd(&mut self) -> Option<usize> {
        let chunk = self.chunk.as_ref()?;
        let bytes = chunk.raw_slice();
        let (w, rw) = match chunk.enc {
            Encoding::Raw { multibyte: true } => {
                let r = self.local_raw.checked_sub(1)?;
                (1 + usize::from(bytes[r] >= 0x80), 1)
            }
            Encoding::Raw { multibyte: false } => {
                let _ = self.local_byte.checked_sub(1)?;
                (1, 1)
            }
            Encoding::Internal { .. } => {
                let end = self.local_byte;
                let mut start = end.checked_sub(1)?;
                while start > 0 && (bytes[start] & 0xC0) == 0x80 { start -= 1; }
                (end - start, end - start)
            }
        };
        self.local_byte -= w;
        self.local_raw -= rw;
        self.local_char -= 1;
        Some(w)
    }

    #[inline]
    fn decode_fwd(&mut self) -> Option<(u32, usize)> {
        let chunk = self.chunk.as_ref()?;
        let bytes = chunk.raw_slice();
        let (code, w, rw) = match chunk.enc {
            Encoding::Raw { multibyte: true } => {
                let (c, w) = decode_raw_multibyte(*bytes.get(self.local_raw)?);
                (c, w, 1)
            }
            Encoding::Raw { multibyte: false } => (u32::from(*bytes.get(self.local_byte)?), 1, 1),
            Encoding::Internal { .. } => {
                let (c, w) = internal::decode(bytes.get(self.local_byte..)?)?;
                (c, w, w)
            }
        };
        self.local_byte += w;
        self.local_raw += rw;
        self.local_char += 1;
        Some((code, w))
    }

    #[inline]
    fn decode_bwd(&mut self) -> Option<(u32, usize)> {
        let chunk = self.chunk.as_ref()?;
        let bytes = chunk.raw_slice();
        let (code, w, rw) = match chunk.enc {
            Encoding::Raw { multibyte: true } => {
                let r = self.local_raw.checked_sub(1)?;
                let (c, w) = decode_raw_multibyte(bytes[r]);
                (c, w, 1)
            }
            Encoding::Raw { multibyte: false } => {
                let b = self.local_byte.checked_sub(1)?;
                (u32::from(bytes[b]), 1, 1)
            }
            Encoding::Internal { .. } => {
                let end = self.local_byte;
                let mut start = end.checked_sub(1)?;
                while start > 0 && (bytes[start] & 0xC0) == 0x80 { start -= 1; }
                let (c, w) = internal::decode(&bytes[start..end])?;
                (c, w, w)
            }
        };
        self.local_byte -= w;
        self.local_raw -= rw;
        self.local_char -= 1;
        Some((code, w))
    }

    fn ensure_char(&mut self, text: &Text, c: usize, at_end: bool) -> bool {
        if !at_end && self.chunk.as_ref().is_some_and(|ch| c >= self.chunk_char && c < self.chunk_char + ch.chars) {
            return true;
        }
        let Some((chunk, before, steps)) = text.tree().seek_by_counted(|s| c < s.chars) else {
            return false;
        };
        self.work.tree_steps += steps;
        self.load_chunk(chunk, before.bytes, before.chars, at_end);
        true
    }

    fn ensure_byte(&mut self, text: &Text, b: usize, for_back: bool) -> bool {
        let hit = self.chunk.as_ref().is_some_and(|ch| {
            let end = self.chunk_byte + ch.gnu_len();
            if for_back { b > self.chunk_byte && b <= end } else { b >= self.chunk_byte && b < end }
        });
        if hit { return true; }
        let key = if for_back { b - 1 } else { b };
        let Some((chunk, before, steps)) = text.tree().seek_by_counted(|s| key < s.bytes) else {
            return false;
        };
        self.work.tree_steps += steps;
        self.load_chunk(chunk, before.bytes, before.chars, for_back);
        true
    }

    fn load_chunk(&mut self, chunk: &Chunk, chunk_byte: usize, chunk_char: usize, at_end: bool) {
        (self.chunk_byte, self.chunk_char) = (chunk_byte, chunk_char);
        (self.local_byte, self.local_char, self.local_raw) = if at_end {
            (chunk.gnu_len(), chunk.chars, chunk.raw_len())
        } else {
            (0, 0, 0)
        };
        self.chunk = Some(chunk.clone());
    }

    fn position_char(&mut self, target_c: usize) {
        if target_c == self.local_char { return; }
        let Some(chunk) = self.chunk.as_ref() else { return };
        if chunk.is_ascii() || chunk.enc == (Encoding::Raw { multibyte: false }) {
            (self.local_byte, self.local_char, self.local_raw) = (target_c, target_c, target_c);
            return;
        }
        let delta = target_c.abs_diff(self.local_char);
        if chunk.is_expanded_raw() {
            if delta <= 128 {
                walk_raw_chars(chunk.raw_slice(), target_c, &mut self.local_byte, &mut self.local_char, &mut self.local_raw);
                self.work.scanned_bytes += delta;
                return;
            }
            let (byte, scanned) = chunk.byte_of_char_work(target_c);
            self.work.scanned_bytes += scanned;
            (self.local_byte, self.local_char, self.local_raw) = (byte, target_c, target_c);
            return;
        }
        if delta <= 64 {
            let start = self.local_byte;
            walk_internal_chars(chunk.raw_slice(), target_c, &mut self.local_byte, &mut self.local_char);
            self.local_raw = self.local_byte;
            self.work.scanned_bytes += self.local_byte.abs_diff(start);
            return;
        }
        let (byte, scanned) = chunk.byte_of_char_work(target_c);
        self.work.scanned_bytes += scanned;
        (self.local_byte, self.local_char, self.local_raw) = (byte, target_c, byte);
    }

    fn position_byte(&mut self, target_b: usize) -> bool {
        if target_b == self.local_byte { return true; }
        let Some(chunk) = self.chunk.as_ref() else { return false };
        if target_b == chunk.gnu_len() {
            (self.local_byte, self.local_char, self.local_raw) = (target_b, chunk.chars, chunk.raw_len());
            return true;
        }
        if chunk.is_ascii() || chunk.enc == (Encoding::Raw { multibyte: false }) {
            (self.local_byte, self.local_char, self.local_raw) = (target_b, target_b, target_b);
            return true;
        }
        if chunk.is_expanded_raw() {
            let (idx, ok, scanned) = if target_b.abs_diff(self.local_byte) <= 256 {
                walk_raw_bytes(chunk.raw_slice(), self.local_byte, self.local_raw, target_b)
            } else {
                chunk.raw_multibyte_pos_work(target_b)
            };
            self.work.scanned_bytes += scanned;
            if ok { (self.local_byte, self.local_char, self.local_raw) = (target_b, idx, idx); }
            return ok;
        }
        let bytes = chunk.raw_slice();
        if (bytes[target_b] & 0xC0) == 0x80 { return false; }
        let dist = target_b.abs_diff(self.local_byte);
        let (ch, scanned) = if dist <= 256 {
            let (lo, hi) = if target_b > self.local_byte { (self.local_byte, target_b) } else { (target_b, self.local_byte) };
            let delta = bytes[lo..hi].iter().filter(|&&b| (b & 0xC0) != 0x80).count();
            (if target_b > self.local_byte { self.local_char + delta } else { self.local_char - delta }, dist)
        } else {
            chunk.char_of_byte_work(target_b)
        };
        self.work.scanned_bytes += scanned;
        (self.local_byte, self.local_char, self.local_raw) = (target_b, ch, target_b);
        true
    }
}

fn walk_raw_chars(bytes: &[u8], target_c: usize, local_byte: &mut usize, local_char: &mut usize, local_raw: &mut usize) {
    while *local_char < target_c {
        *local_byte += 1 + usize::from(bytes[*local_raw] >= 0x80);
        *local_raw += 1;
        *local_char += 1;
    }
    while *local_char > target_c {
        *local_raw -= 1;
        *local_byte -= 1 + usize::from(bytes[*local_raw] >= 0x80);
        *local_char -= 1;
    }
}

fn walk_internal_chars(bytes: &[u8], target_c: usize, local_byte: &mut usize, local_char: &mut usize) {
    while *local_char < target_c && *local_byte < bytes.len() {
        *local_byte += 1;
        while *local_byte < bytes.len() && (bytes[*local_byte] & 0xC0) == 0x80 { *local_byte += 1; }
        *local_char += 1;
    }
    while *local_char > target_c && *local_byte > 0 {
        *local_byte -= 1;
        while *local_byte > 0 && (bytes[*local_byte] & 0xC0) == 0x80 { *local_byte -= 1; }
        *local_char -= 1;
    }
}

fn walk_raw_bytes(bytes: &[u8], mut g: usize, mut r: usize, target: usize) -> (usize, bool, usize) {
    let start_r = r;
    while g < target && r < bytes.len() {
        let w = 1 + usize::from(bytes[r] >= 0x80);
        if g + w > target { return (r, false, r - start_r + 1); }
        (g, r) = (g + w, r + 1);
    }
    while g > target && r > 0 {
        r -= 1;
        g -= 1 + usize::from(bytes[r] >= 0x80);
        if g < target { return (r, false, start_r - r); }
    }
    (r, g == target, r.abs_diff(start_r))
}

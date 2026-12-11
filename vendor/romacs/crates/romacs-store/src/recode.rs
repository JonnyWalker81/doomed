//! `set-buffer-multibyte`: a text read again under the other flag, and
//! where each of its positions goes (buffer.c's `Fset_buffer_multibyte`).
//!
//! To unibyte, each character becomes the bytes of its internal form, a
//! raw byte its one byte. To multibyte, each byte above 127 becomes a raw
//! byte (`Recode::Raw`, O(chunks) from cached high-byte counts), unless
//! (`Recode::Decode`, flag `t`) it starts a character's internal form, which
//! becomes that character. A position inside a character the change joins
//! goes to its end, as GNU's `advance_to_char_boundary`.

use crate::chunk::{Chunk, Mapper, ScanMode, scan_sources};
use crate::internal::Unheld;
use crate::text::Text;
use crate::tree::Tree;

/// How `set-buffer-multibyte` reads its flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recode {
    /// nil: unibyte.
    Unibyte,
    /// t: multibyte, internal-form sequences read as their characters.
    Decode,
    /// Any other value: multibyte, every byte above 127 a raw byte.
    Raw,
}

impl Recode {
    /// Whether the text is multibyte after it.
    #[must_use]
    pub fn multibyte(self) -> bool {
        self != Recode::Unibyte
    }
}

/// TEXT read under HOW, and where each of WANTED (sorted byte positions)
/// goes in it.
///
/// # Errors
/// `Unheld` for a five-byte character decoding would make; nothing
/// changes then.
pub(crate) fn recode(
    text: &Text,
    how: Recode,
    wanted: &[usize],
) -> Result<(Text, Vec<usize>), Unheld> {
    match how {
        Recode::Raw => Ok(recode_raw(text, wanted)),
        Recode::Unibyte => Ok(recode_unibyte(text, wanted)),
        Recode::Decode => recode_decode(text, wanted),
    }
}

/// Unibyte -> multibyte raw (`'to`): O(chunks) from cached high-byte counts,
/// scanning only chunks that contain a wanted position in one forward pass.
fn recode_raw(text: &Text, wanted: &[usize]) -> (Text, Vec<usize>) {
    let mut chunks = Vec::with_capacity(text.tree().count());
    let mut moved = Vec::with_capacity(wanted.len());
    let (mut old_base, mut new_base) = (0usize, 0usize);
    for chunk in text.tree().items() {
        let old_len = chunk.gnu_len();
        let next = chunk.with_raw_multibyte(true);
        let new_len = next.gnu_len();
        if wanted.get(moved.len()).is_some_and(|&p| p < old_base + old_len) {
            if next.is_expanded_raw() {
                map_unibyte_to_raw(chunk.raw_slice(), old_base, new_base, wanted, &mut moved);
            } else {
                while let Some(&p) = wanted.get(moved.len())
                    && p < old_base + old_len
                {
                    moved.push(new_base + (p - old_base));
                }
            }
        }
        old_base += old_len;
        new_base += new_len;
        chunks.push(next);
    }
    for &p in &wanted[moved.len()..] {
        moved.push(new_base + (p - old_base));
    }
    (Text::from_tree(Tree::from_items(chunks), true), moved)
}

fn map_unibyte_to_raw(
    bytes: &[u8],
    old_base: usize,
    new_base: usize,
    wanted: &[usize],
    moved: &mut Vec<usize>,
) {
    let (mut idx, mut gnu) = (0usize, 0usize);
    while let Some(&p) = wanted.get(moved.len())
        && p < old_base + bytes.len()
    {
        let target = p - old_base;
        while idx < target {
            gnu += 1 + usize::from(bytes[idx] >= 0x80);
            idx += 1;
        }
        moved.push(new_base + gnu);
    }
}

/// Multibyte -> unibyte (`nil`): shares bytes, O(chunks) for ASCII and raw chunks.
fn recode_unibyte(text: &Text, wanted: &[usize]) -> (Text, Vec<usize>) {
    let mut chunks = Vec::with_capacity(text.tree().count());
    let mut moved = Vec::with_capacity(wanted.len());
    let (mut old_base, mut new_base) = (0usize, 0usize);
    for chunk in text.tree().items() {
        let old_len = chunk.gnu_len();
        let uni = chunk.to_unibyte();
        let new_len = uni.gnu_len();
        if wanted.get(moved.len()).is_some_and(|&p| p < old_base + old_len) {
            if chunk.is_expanded_raw() {
                map_raw_to_unibyte(chunk.raw_slice(), old_base, old_len, new_base, wanted, &mut moved);
            } else {
                while let Some(&p) = wanted.get(moved.len())
                    && p < old_base + old_len
                {
                    moved.push(new_base + (p - old_base));
                }
            }
        }
        old_base += old_len;
        new_base += new_len;
        chunks.push(uni);
    }
    for &p in &wanted[moved.len()..] {
        moved.push(new_base + (p - old_base));
    }
    (Text::from_tree(Tree::from_items(chunks), false), moved)
}

fn map_raw_to_unibyte(
    bytes: &[u8],
    old_base: usize,
    old_len: usize,
    new_base: usize,
    wanted: &[usize],
    moved: &mut Vec<usize>,
) {
    let (mut idx, mut gnu) = (0usize, 0usize);
    while let Some(&p) = wanted.get(moved.len())
        && p < old_base + old_len
    {
        let target = p - old_base;
        while idx < bytes.len() && gnu < target {
            let w = 1 + usize::from(bytes[idx] >= 0x80);
            if gnu + w > target {
                break;
            }
            gnu += w;
            idx += 1;
        }
        moved.push(new_base + idx);
    }
}

/// Unibyte -> multibyte decoded (`t`): uses the shared bounded-carry scanner.
fn recode_decode(text: &Text, wanted: &[usize]) -> Result<(Text, Vec<usize>), Unheld> {
    let mut map = Mapper::new(wanted);
    let sources = text
        .tree()
        .items()
        .map(|c: &Chunk| (c.buf.clone(), c.start, c.end));
    let chunks = scan_sources(sources, ScanMode::Decode, Some(&mut map))?;
    Ok((Text::from_tree(Tree::from_items(chunks), true), map.finish()))
}

#[cfg(test)]
mod tests {
    use crate::buffer::{Buffer, Error, MAX_LEN, TEST_MAX_LEN};
    use crate::ops::Op;
    use crate::props::tests::V;
    use crate::recode::Recode;
    use crate::text::Piece;

    #[test]
    fn a_recode_past_the_limit_is_refused_and_changes_nothing() {
        TEST_MAX_LEN.with(|l| l.set(12));
        let mut b: Buffer<V> = Buffer::new(&Piece::octets(&[0xFF; 8]), false);
        let mut place = b.whole();
        let refused = b.apply(Op::SetMultibyte(Recode::Raw), &mut place).err();
        TEST_MAX_LEN.with(|l| l.set(MAX_LEN));
        assert_eq!(refused, Some(Error::TooLong(16)));
        assert!(!b.text().is_multibyte());
        assert_eq!(
            (b.text().len_bytes(), b.version(), place),
            (8, 0, b.whole())
        );
    }
}

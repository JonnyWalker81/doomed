//! GNU's internal text encoding: decoding, sequence widths, and encoding.
//!
//! Unicode scalars use standard UTF-8. Non-Unicode GNU characters use:
//! - raw bytes `#x3FFF80..=#x3FFFFF`: 2 bytes `C0/C1 80..BF`
//! - lone surrogates `#xD800..=#xDFFF`: 3 bytes `ED A0..BF 80..BF`
//! - `#x110000..=#x1FFFFF`: 4 bytes `F4 90..` to `F7 BF..`
//! - `#x200000..=#x3FFF7F`: 5 bytes `F8 88..` (refused as `Unheld::FiveByte`)

/// GNU's code for raw byte B is `BYTE8_OFFSET + B` (B in `#x80..=#xFF`).
pub const BYTE8_OFFSET: u32 = 0x3F_FF00;

/// Text a buffer cannot hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unheld {
    /// GNU's five-byte CODE, after CHARS characters of the text.
    FiveByte { code: u32, chars: usize },
    /// Bytes that are not GNU's internal form.
    Malformed,
}

fn continuation(bytes: &[u8], n: usize) -> Option<u32> {
    let tail = bytes.get(1..n)?;
    tail.iter().try_fold(0u32, |acc, &b| {
        (b & 0xC0 == 0x80).then_some((acc << 6) | u32::from(b & 0x3F))
    })
}

/// The character at the start of internal BYTES and its width.
#[must_use]
pub fn decode(bytes: &[u8]) -> Option<(u32, usize)> {
    let lead = *bytes.first()?;
    let (width, bits) = match lead {
        0..0x80 => return Some((u32::from(lead), 1)),
        0xC0 | 0xC1 => {
            let tail = continuation(bytes, 2)?;
            return Some((BYTE8_OFFSET + 0x80 + ((u32::from(lead) & 1) << 6) + tail, 2));
        }
        0xC2..0xE0 => (2, u32::from(lead & 0x1F)),
        0xE0..0xF0 => (3, u32::from(lead & 0x0F)),
        0xF0..0xF8 => (4, u32::from(lead & 0x07)),
        0xF8 => (5, 0),
        _ => return None,
    };
    let tail = continuation(bytes, width)?;
    let shift = 6 * (u32::try_from(width).ok()? - 1);
    Some(((bits << shift) | tail, width))
}

/// The width of the character whose internal form starts BYTES, as GNU's
/// `multibyte_length` checks it without raw-byte heads (`C0`, `C1`): 0 when
/// BYTES start none. What `set-buffer-multibyte` `t` reads as one character.
#[must_use]
pub fn sequence_len(bytes: &[u8]) -> usize {
    let cont = |n: usize| {
        bytes
            .get(1..n)
            .is_some_and(|t| t.iter().all(|b| b & 0xC0 == 0x80))
    };
    let second = bytes.get(1).copied().unwrap_or(0);
    match bytes.first().copied() {
        Some(0..0x80) => 1,
        Some(0xC2..0xE0) if cont(2) => 2,
        Some(lead @ 0xE0..0xF0) if (lead > 0xE0 || second >= 0xA0) && cont(3) => 3,
        Some(lead @ 0xF0..0xF8) if (lead > 0xF0 || second >= 0x90) && cont(4) => 4,
        Some(0xF8) if second >= 0x88 && cont(5) => {
            let code = decode(bytes).map_or(u32::MAX, |(code, _)| code);
            if code <= 0x3F_FF7F { 5 } else { 0 }
        }
        _ => 0,
    }
}

/// GNU's internal form of character CODE, or None past `#x3FFFFF`.
#[must_use]
pub fn encode(code: u32) -> Option<Vec<u8>> {
    if let Some(c) = char::from_u32(code) {
        return Some(c.to_string().into_bytes());
    }
    let byte = |shift: u32| u8::try_from(0x80 | ((code >> shift) & 0x3F)).ok();
    match code {
        0x3F_FF80..=0x3F_FFFF => {
            let b = code - BYTE8_OFFSET;
            Some(vec![0xC0 | u8::try_from((b >> 6) & 1).ok()?, byte(0)?])
        }
        0xD800..=0xDFFF => Some(vec![0xED, byte(6)?, byte(0)?]),
        0x11_0000..=0x1F_FFFF => Some(vec![
            0xF0 | u8::try_from(code >> 18).ok()?,
            byte(12)?,
            byte(6)?,
            byte(0)?,
        ]),
        0x20_0000..=0x3F_FF7F => Some(vec![0xF8, byte(18)?, byte(12)?, byte(6)?, byte(0)?]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_round_trips_with_gnu_widths() {
        for code in [
            0x41, 0xE9, 0x3042, 0x1F600, 0x3F_FF80, 0x3F_FFFF, 0xD800, 0x11_0000, 0x1F_FFFF,
            0x20_0000,
        ] {
            let internal = encode(code).expect("encodable");
            assert_eq!(decode(&internal), Some((code, internal.len())), "{code:x}");
        }
    }

    #[test]
    fn sequences_are_read_as_gnu_reads_them() {
        let cases: [(&[u8], usize); 12] = [
            (b"a", 1),
            (b"\xc3\xa9", 2),
            (b"\xc0\x80", 0),
            (b"\xc3", 0),
            (b"\xe0\x80\x80", 0),
            (b"\xe0\xa0\x80", 3),
            (b"\xed\xa0\x80", 3),
            (b"\xf0\x80\x80\x80", 0),
            (b"\xf7\xbf\xbf\xbf", 4),
            (b"\xf8\x88\x80\x80\x80", 5),
            (b"\xf8\x8f\xbf\xbe\x80", 0),
            (b"\xf8\x87\xbf\xbf\xbf", 0),
        ];
        for (bytes, len) in cases {
            assert_eq!(sequence_len(bytes), len, "{bytes:x?}");
        }
    }
}

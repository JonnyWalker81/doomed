//! Pure helpers over a persistent PTY's output: the bounded replay ring and
//! the window title its OSC sequences set.
use std::collections::VecDeque;

/// Bounded byte ring: keeps the last `cap` bytes pushed.
#[derive(Debug)]
pub struct Ring {
    bytes: VecDeque<u8>,
    cap: usize,
}

impl Ring {
    pub fn new(cap: usize) -> Self {
        Self { bytes: VecDeque::new(), cap }
    }

    pub fn push(&mut self, data: &[u8]) {
        let tail = &data[data.len().saturating_sub(self.cap)..];
        let overflow = (self.bytes.len() + tail.len()).saturating_sub(self.cap);
        self.bytes.drain(..overflow);
        self.bytes.extend(tail);
    }

    pub fn contents(&self) -> Vec<u8> {
        self.bytes.iter().copied().collect()
    }
}

/// The last window title an OSC 0 or OSC 2 sequence in `chunk` sets.
pub fn osc_title(chunk: &[u8]) -> Option<String> {
    let mut title = None;
    let mut rest = chunk;
    while let Some(start) = rest.windows(2).position(|w| w == b"\x1b]") {
        rest = &rest[start + 2..];
        let [b'0' | b'2', b';', body @ ..] = rest else { continue };
        let Some(end) = body.iter().position(|&b| b == 0x07 || b == 0x1b) else { break };
        title = Some(String::from_utf8_lossy(&body[..end]).into_owned());
        rest = &body[end..];
    }
    title
}

#[cfg(test)]
mod tests {
    use super::{Ring, osc_title};

    #[test]
    fn ring_keeps_only_the_newest_bytes() {
        let mut ring = Ring::new(8);
        ring.push(b"abcdef");
        ring.push(b"ghij");
        assert_eq!(ring.contents(), b"cdefghij");
        ring.push(b"0123456789AB");
        assert_eq!(ring.contents(), b"456789AB");
        let cap = 256 * 1024;
        let mut big = Ring::new(cap);
        big.push(&vec![1; cap + 5]);
        big.push(&[2; 3]);
        assert_eq!(big.contents().len(), cap);
        assert_eq!(&big.contents()[cap - 3..], &[2, 2, 2]);
    }

    #[test]
    fn osc_title_takes_the_last_title_sequence() {
        assert_eq!(osc_title(b"plain output"), None);
        assert_eq!(osc_title(b"\x1b]0;one\x07x\x1b]2;two\x1b\\").as_deref(), Some("two"));
        assert_eq!(osc_title(b"\x1b]7;file://h/tmp\x07"), None);
        assert_eq!(osc_title(b"\x1b]2;unterminated"), None);
    }
}

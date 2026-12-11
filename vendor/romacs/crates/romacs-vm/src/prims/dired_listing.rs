//! Decode the byte-offset footer of a captured GNU ls listing.
use super::*;
use std::ops::Range;

const FILES: &[u8] = b"//DIRED// ";
const SUBDIRS: &[u8] = b"//SUBDIRED// ";
const OPTIONS: &[u8] = b"//DIRED-OPTIONS// --quoting-style=";

// Decode RAW, a GNU ls listing in CODING, as text with `dired-filename' properties.
// Return nil when its coding or footer needs the inherited Lisp path.
defsubr! { name = "romacs--decode-dired-listing", gnu = "romacs:dired", effect = Reads,
fn decode_dired_listing(cx, raw: Value, coding: Value) {
    let bytes = cx.file_name_bytes(raw)?;
    let Some((text, files, subdirs)) = listing(&bytes) else { return Ok(Value::NIL) };
    cx.quittable(|cx| {
        let Some(names) = ranges(cx, text, files, true)? else { return Ok(Value::NIL) };
        if let Some(subdirs) = subdirs && ranges(cx, text, subdirs, false)?.is_none() {
            return Ok(Value::NIL);
        }
        cx.decoded_dired_text(coding, text, names)
    })
}}

fn last_line(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let line_end = bytes.strip_suffix(b"\n")?;
    let start = memchr::memrchr(b'\n', line_end).map_or(0, |i| i + 1);
    Some((&bytes[..start], &line_end[start..]))
}

fn listing(bytes: &[u8]) -> Option<(&str, &[u8], Option<&[u8]>)> {
    let (body, options) = last_line(bytes)?;
    let quoting = options.strip_prefix(OPTIONS)?;
    if quoting.is_empty() || !quoting.iter().all(|c| c.is_ascii_lowercase() || *c == b'-') {
        return None;
    }
    let (mut text, mut footer) = last_line(body)?;
    let subdirs = footer.strip_prefix(SUBDIRS);
    if subdirs.is_some() {
        (text, footer) = last_line(text)?;
    }
    let (text, files) = match footer.strip_prefix(FILES) {
        Some(files) if !files.is_empty() => (text, files),
        None if subdirs.is_none() && body == b"  total 0\n" => (body, &b""[..]),
        _ => return None,
    };
    Some((std::str::from_utf8(text).ok()?, files, subdirs))
}

fn decimal(word: &str) -> Option<usize> {
    word.bytes()
        .all(|c| c.is_ascii_digit())
        .then(|| word.parse().ok())
        .flatten()
}

fn filename_end(text: &str, end: usize) -> bool {
    matches!(
        text.as_bytes().get(end),
        Some(b'\n' | b' ' | b'/' | b'*' | b'@' | b'%' | b'=' | b'|')
    )
}

fn ranges(
    cx: &mut Leaf<'_>,
    text: &str,
    footer: &[u8],
    filenames: bool,
) -> std::result::Result<Option<Vec<Range<usize>>>, Fault> {
    let Ok(footer) = std::str::from_utf8(footer) else {
        return Ok(None);
    };
    let mut offsets = footer.split_ascii_whitespace();
    let mut ranges: Vec<Range<usize>> = Vec::new();
    while let Some(word) = offsets.next() {
        if ranges.len() % 256 == 0 {
            cx.native_poll()?;
        }
        let Some((start, end)) = decimal(word).zip(offsets.next().and_then(decimal)) else {
            return Ok(None);
        };
        if start >= end
            || ranges.last().is_some_and(|last| start < last.end)
            || text.get(start..end).is_none()
            || (filenames && !filename_end(text, end))
        {
            return Ok(None);
        }
        ranges.push(start..end);
    }
    Ok(Some(ranges))
}

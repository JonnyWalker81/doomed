//! Pure, `Vm`-free streaming scanners and encoders for `insert-file-contents`
//! and `write-region`.

/// Bitflag returned by [`scan_ascii_special`]: NUL (`0x00`) seen.
pub(crate) const SPECIAL_NUL: u8 = 1;
/// Bitflag returned by [`scan_ascii_special`]: CR (`0x0D`) seen.
pub(crate) const SPECIAL_CR: u8 = 2;
/// Bitflag returned by [`scan_ascii_special`]: ISO-2022 escape (`0x1B`, `0x0E`, `0x0F`) seen.
pub(crate) const SPECIAL_ISO: u8 = 4;

/// End-of-line conversion mode for streaming `write-region`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EolMode {
    Unix,
    Dos,
    Mac,
}

/// Validated write-region payload prepared before opening or truncating the output file.
pub(crate) enum PreparedWrite {
    PlainString { string: Value, eol: EolMode, bom: bool },
    PlainBuffer { from: usize, to: usize, eol: EolMode, bom: bool },
    Encoded(Vec<u8>),
}

/// Auto-vectorized single-pass scan of `bytes` for NUL, CR, and ISO-2022
/// escape bytes (`0x1B`, `0x0E`, `0x0F`). Stops early once every bit in
/// `stop_mask` has been observed.
#[inline]
pub(crate) fn scan_ascii_special(bytes: &[u8], stop_mask: u8) -> u8 {
    let mut flags = 0u8;
    let (chunks, rem) = bytes.as_chunks::<64>();
    for group in chunks.chunks(256) {
        let mut acc = [0u8; 64];
        for lane in group {
            for i in 0..64 {
                let b = lane[i];
                acc[i] |= u8::from(b == 0)
                    | (u8::from(b == b'\r') << 1)
                    | (u8::from(b == 0x1B || b == 0x0E || b == 0x0F) << 2);
            }
        }
        for f in acc {
            flags |= f;
        }
        if stop_mask != 0 && (flags & stop_mask) != 0 {
            return flags;
        }
    }
    for &b in rem {
        flags |= u8::from(b == 0)
            | (u8::from(b == b'\r') << 1)
            | (u8::from(b == 0x1B || b == 0x0E || b == 0x0F) << 2);
    }
    flags
}

/// Expected UTF-8 width for a valid lead byte, or `0` otherwise.
#[inline]
fn utf8_lead_width(b: u8) -> usize {
    if (0xC2..=0xDF).contains(&b) {
        2
    } else if (0xE0..=0xEF).contains(&b) {
        3
    } else if (0xF0..=0xF4).contains(&b) {
        4
    } else {
        0
    }
}

/// Length of an incomplete UTF-8 lead/continuation prefix at the end of `bytes`.
fn trailing_incomplete_utf8(bytes: &[u8]) -> usize {
    let len = bytes.len();
    let mut cont = 0usize;
    while cont < 3 && cont < len && (bytes[len - 1 - cont] & 0xC0) == 0x80 {
        cont += 1;
    }
    if cont >= len {
        return 0;
    }
    let width = utf8_lead_width(bytes[len - 1 - cont]);
    if width > cont + 1 { cont + 1 } else { 0 }
}

/// Streaming validator for non-ASCII UTF-8 under `undecided`: checks strict
/// UTF-8 across chunk boundaries, rejects a leading UTF-8 BOM, and rejects any
/// control byte in `forbid_mask` (`SPECIAL_NUL | SPECIAL_CR | SPECIAL_ISO`).
pub(crate) struct Utf8StreamScan {
    forbid_mask: u8,
    head: [u8; 3],
    head_len: usize,
    carry: [u8; 4],
    carry_len: usize,
}

impl Utf8StreamScan {
    pub(crate) fn new(forbid_mask: u8) -> Self {
        Self {
            forbid_mask,
            head: [0; 3],
            head_len: 0,
            carry: [0; 4],
            carry_len: 0,
        }
    }

    /// Feed one chunk; returns `false` as soon as the input disqualifies from
    /// the zero-copy UTF-8 streaming path.
    pub(crate) fn feed(&mut self, mut slice: &[u8]) -> bool {
        if slice.is_empty() {
            return true;
        }
        if self.head_len < 3 {
            let take = (3 - self.head_len).min(slice.len());
            self.head[self.head_len..self.head_len + take].copy_from_slice(&slice[..take]);
            self.head_len += take;
            if self.head_len == 3 && self.head == [0xEF, 0xBB, 0xBF] {
                return false;
            }
        }
        if self.forbid_mask != 0 && (scan_ascii_special(slice, self.forbid_mask) & self.forbid_mask) != 0 {
            return false;
        }
        if self.carry_len > 0 {
            let need = utf8_lead_width(self.carry[0]).saturating_sub(self.carry_len);
            let take = need.min(slice.len());
            self.carry[self.carry_len..self.carry_len + take].copy_from_slice(&slice[..take]);
            self.carry_len += take;
            slice = &slice[take..];
            if self.carry_len < utf8_lead_width(self.carry[0]) {
                return true;
            }
            if std::str::from_utf8(&self.carry[..self.carry_len]).is_err() {
                return false;
            }
            self.carry_len = 0;
        }
        if slice.is_empty() {
            return true;
        }
        let tail = trailing_incomplete_utf8(slice);
        let body = &slice[..slice.len() - tail];
        if std::str::from_utf8(body).is_err() {
            return false;
        }
        if tail > 0 {
            self.carry[..tail].copy_from_slice(&slice[slice.len() - tail..]);
            self.carry_len = tail;
        }
        true
    }

    /// Finish scanning; returns `false` if a truncated UTF-8 sequence remains.
    pub(crate) fn finish(self) -> bool {
        self.carry_len == 0
    }
}

/// Append `bytes` to `out`, converting `\n` according to `mode` (`Dos` -> `\r\n`,
/// `Mac` -> `\r`, `Unix` -> identity).
pub(crate) fn encode_eol_slice(mut bytes: &[u8], mode: EolMode, out: &mut Vec<u8>) {
    if mode == EolMode::Unix {
        out.extend_from_slice(bytes);
        return;
    }
    let repl: &[u8] = if mode == EolMode::Dos { b"\r\n" } else { b"\r" };
    while let Some(at) = memchr::memchr(b'\n', bytes) {
        out.extend_from_slice(&bytes[..at]);
        out.extend_from_slice(repl);
        bytes = &bytes[at + 1..];
    }
    out.extend_from_slice(bytes);
}

/// Encode a GNU-internal multibyte slice (never splitting a 2-byte `0xC0`/`0xC1`
/// raw-byte character) into `out` under `utf-8`/`raw-text`/`undecided` and `mode`.
pub(crate) fn encode_internal_slice(mut internal: &[u8], mode: EolMode, out: &mut Vec<u8>) {
    loop {
        let next = match mode {
            EolMode::Unix => memchr::memchr2(0xC0, 0xC1, internal),
            EolMode::Dos | EolMode::Mac => memchr::memchr3(b'\n', 0xC0, 0xC1, internal),
        };
        let Some(at) = next else {
            out.extend_from_slice(internal);
            return;
        };
        out.extend_from_slice(&internal[..at]);
        if internal[at] == b'\n' {
            out.extend_from_slice(if mode == EolMode::Dos { b"\r\n" } else { b"\r" });
            internal = &internal[at + 1..];
        } else if let Some(&follow) = internal.get(at + 1) {
            out.push(0x80 | ((internal[at] & 1) << 6) | (follow & 0x3F));
            internal = &internal[at + 2..];
        } else {
            out.push(internal[at]);
            return;
        }
    }
}

/// Read at most `limit` bytes from `reader` into exact `<= chunk_bytes` buffers
/// (avoiding allocator size-class roundups like 32769 -> 40 KiB in jemalloc).
pub(crate) fn read_chunks_exact(
    reader: &mut impl std::io::Read,
    mut size_left: u64,
    mut remaining: u64,
    chunk_bytes: usize,
) -> std::io::Result<Vec<Vec<u8>>> {
    let step = chunk_bytes.max(1);
    let mut chunks = Vec::with_capacity(usize::try_from(size_left).unwrap_or(0).div_ceil(step));
    while remaining > 0 {
        if size_left == 0 {
            let mut probe = [0u8; 4096];
            let want = usize::try_from(remaining.min(probe.len() as u64)).unwrap_or(probe.len());
            let n = loop {
                match reader.read(&mut probe[..want]) {
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    other => break other?,
                }
            };
            if n == 0 {
                break;
            }
            remaining -= n as u64;
            chunks.push(probe[..n].to_vec());
            continue;
        }
        let want = usize::try_from(remaining.min(size_left).min(step as u64)).unwrap_or(step);
        let mut buf = vec![0u8; want];
        let mut filled = 0usize;
        while filled < want {
            match reader.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        if filled == 0 {
            break;
        }
        buf.truncate(filled);
        remaining -= filled as u64;
        size_left = size_left.saturating_sub(filled as u64);
        chunks.push(buf);
        if filled < want {
            break;
        }
    }
    Ok(chunks)
}

use super::fileio::{refuse, var};
use super::{Fault, Leaf, Value};

#[derive(Clone, Copy)]
enum StreamKind {
    Raw,
    Utf8,
}

fn fixnum(n: i64) -> std::result::Result<Value, Fault> {
    Value::integer(n).map_err(Fault::Error)
}

fn inhibit_detect_flag(cx: &mut Leaf<'_>, attrs: Value, index: i64, name: &str) -> std::result::Result<bool, Fault> {
    let flag = cx.vector_get(attrs, fixnum(index)?)?;
    let encoded = if flag == Value::NIL { -1 } else if flag == Value::TRUE { 1 } else { 0 };
    Ok(0 < encoded + i32::from(var(cx, name)? != Value::NIL))
}

fn stream_plan_undecided(
    cx: &mut Leaf<'_>,
    bytes: Value,
    coding: Value,
    attrs: Value,
    eols: Value,
    inhibit_eol: bool,
) -> std::result::Result<Option<(StreamKind, Value)>, Fault> {
    let Some((is_ascii, has_lf)) = cx.file_piece_summary(bytes) else { return Ok(None) };
    let inhibit_nbd = inhibit_detect_flag(cx, attrs, 27, "inhibit-null-byte-detection")?;
    let inhibit_ied = inhibit_detect_flag(cx, attrs, 28, "inhibit-iso-escape-detection")?;
    let forbid = (if inhibit_nbd { 0 } else { SPECIAL_NUL })
        | (if inhibit_ied { 0 } else { SPECIAL_ISO })
        | (if inhibit_eol { 0 } else { SPECIAL_CR });
    if is_ascii {
        if cx.vector_get(attrs, fixnum(5)?)? == Value::NIL { return Ok(None); }
        if cx.quittable(|cx| cx.file_piece_without_special(bytes, forbid))? != Some(true) {
            return Ok(None);
        }
        let scan_eol = !inhibit_eol && var(cx, "disable-ascii-optimization")? == Value::NIL;
        let final_coding = if cx.kind(eols) == crate::prim::leaf::Kind::Vector && scan_eol && has_lf {
            cx.vector_get(eols, fixnum(0)?)?
        } else {
            coding
        };
        return Ok(Some((StreamKind::Raw, final_coding)));
    }
    let prefer_utf_8 = cx.vector_get(attrs, fixnum(29)?)? != Value::NIL;
    let Some(target) = cx.undecided_utf8_target(prefer_utf_8)? else { return Ok(None) };
    if cx.quittable(|cx| cx.file_piece_valid_utf8(bytes, forbid))? != Some(true) {
        return Ok(None);
    }
    let target_spec = cx.coding_spec(target)?;
    let target_eols = cx.vector_get(target_spec, fixnum(2)?)?;
    let final_coding = if cx.kind(target_eols) != crate::prim::leaf::Kind::Vector {
        target
    } else if cx.kind(eols) != crate::prim::leaf::Kind::Vector {
        let idx = ["unix", "dos", "mac"].iter().position(|e| eols == cx.intern(e)).unwrap_or(0);
        cx.vector_get(target_eols, fixnum(idx as i64)?)?
    } else if !inhibit_eol && has_lf {
        cx.vector_get(target_eols, fixnum(0)?)?
    } else {
        target
    };
    Ok(Some((StreamKind::Utf8, final_coding)))
}

fn stream_plan(cx: &mut Leaf<'_>, bytes: Value, coding: Value) -> std::result::Result<Option<(StreamKind, Value)>, Fault> {
    if bytes == Value::NIL || !cx.is_file_chunks(bytes) {
        return Ok(None);
    }
    let spec = cx.coding_spec(coding)?;
    let attrs = cx.vector_get(spec, fixnum(0)?)?;
    if cx.vector_get(attrs, fixnum(9)?)? != Value::NIL {
        return Err(refuse("insert-file-contents with a post-read-conversion coding system"));
    }
    if cx.vector_get(attrs, fixnum(6)?)? != Value::NIL {
        return Err(refuse("insert-file-contents with a decoding translation table"));
    }
    if cx.vector_get(attrs, fixnum(7)?)? != Value::NIL
        || cx.vector_get(attrs, fixnum(10)?)? != Value::NIL
        || cx.vector_get(attrs, fixnum(24)?)? != Value::NIL
    {
        return Ok(None);
    }
    let eols = cx.vector_get(spec, fixnum(2)?)?;
    let inhibit_eol = var(cx, "inhibit-eol-conversion")? != Value::NIL;
    let kind = cx.vector_get(attrs, fixnum(3)?)?;
    if kind == cx.intern("undecided") {
        return stream_plan_undecided(cx, bytes, coding, attrs, eols, inhibit_eol);
    }
    let stream_kind = if kind == cx.intern("raw-text") {
        StreamKind::Raw
    } else if kind == cx.intern("utf-8") {
        StreamKind::Utf8
    } else {
        return Ok(None);
    };
    if inhibit_eol || eols == cx.intern("unix") {
        return Ok(Some((stream_kind, coding)));
    }
    if cx.kind(eols) == crate::prim::leaf::Kind::Vector {
        let Some((is_ascii, has_lf)) = cx.file_piece_summary(bytes) else { return Ok(None) };
        if is_ascii && var(cx, "disable-ascii-optimization")? != Value::NIL {
            return Ok(None);
        }
        if cx.quittable(|cx| cx.file_piece_without_special(bytes, SPECIAL_CR))? != Some(true) {
            return Ok(None);
        }
        let final_coding = if has_lf { cx.vector_get(eols, fixnum(0)?)? } else { coding };
        return Ok(Some((stream_kind, final_coding)));
    }
    Ok(None)
}

/// Stream file chunks directly into the current buffer's `romacs-store`
/// without flattening when the decided coding is identity or valid UTF-8.
pub(super) fn try_stream_insert(
    cx: &mut Leaf<'_>,
    bytes: &mut Value,
    coding: &mut Value,
    count: i64,
    switch_unibyte: bool,
) -> std::result::Result<Option<usize>, Fault> {
    if count == 0 {
        return Ok(None);
    }
    let Some((kind, final_coding)) = stream_plan(cx, *bytes, *coding)? else { return Ok(None) };
    let Some(piece) = cx.take_file_chunks(*bytes) else { return Ok(None) };
    let target_multibyte = !cx.buffer_shape()?.unibyte && !switch_unibyte;
    let piece = match kind {
        StreamKind::Raw => piece.retag_raw(target_multibyte),
        StreamKind::Utf8 if target_multibyte && piece.has_raw() => {
            let orig = piece.clone();
            let decoded = piece.decode_utf8_mixed(true);
            if decoded.has_raw() && decoded.has_extended_utf8_raw() {
                *bytes = cx.make_file_chunks(orig);
                return Ok(None);
            }
            decoded
        }
        StreamKind::Utf8 => piece.decode_utf8_mixed(target_multibyte),
    };
    if switch_unibyte {
        cx.fileio_set_multibyte_flag(false)?;
    }
    let inserted = cx.insert_piece_before_point(piece)?;
    *coding = final_coding;
    *bytes = Value::NIL;
    Ok(Some(inserted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_special_scan_detects_each_flag() {
        assert_eq!(scan_ascii_special(b"plain ascii\n\ttext", 7), 0);
        assert_eq!(scan_ascii_special(b"has\0nul", 0) & SPECIAL_NUL, SPECIAL_NUL);
        assert_eq!(scan_ascii_special(b"line\r\n", 0) & SPECIAL_CR, SPECIAL_CR);
        assert_eq!(scan_ascii_special(b"esc\x1b(B", 0) & SPECIAL_ISO, SPECIAL_ISO);
        assert_eq!(scan_ascii_special(b"so\x0e", 0) & SPECIAL_ISO, SPECIAL_ISO);
        assert_eq!(scan_ascii_special(b"si\x0f", 0) & SPECIAL_ISO, SPECIAL_ISO);
        let mut big = vec![b'a'; 20_000];
        big[19_999] = b'\r';
        assert_eq!(scan_ascii_special(&big, SPECIAL_CR), SPECIAL_CR);
    }

    #[test]
    fn utf8_stream_scan_handles_split_chars_bom_and_invalid() {
        // Split 2-, 3-, and 4-byte UTF-8 across chunk boundaries.
        let mut s = Utf8StreamScan::new(SPECIAL_NUL | SPECIAL_CR | SPECIAL_ISO);
        assert!(s.feed(b"hello \xC3"));
        assert!(s.feed(b"\xA9 \xE6\x97"));
        assert!(s.feed(b"\xA5 \xF0\x9F"));
        assert!(s.feed(b"\x98\x80\n"));
        assert!(s.finish());

        // UTF-8 BOM split across chunks is rejected for fallback handling.
        let mut bom = Utf8StreamScan::new(0);
        assert!(bom.feed(b"\xEF\xBB"));
        assert!(!bom.feed(b"\xBFhello"));

        // Truncated UTF-8 at EOF fails finish.
        let mut trunc = Utf8StreamScan::new(0);
        assert!(trunc.feed(b"abc\xE6\x97"));
        assert!(!trunc.finish());

        // Emacs extended UTF-8 (> U+10FFFF) is rejected.
        let mut ext = Utf8StreamScan::new(0);
        assert!(!ext.feed(b"a\xF4\x90\x80\x80\n"));
    }

    #[test]
    fn encode_helpers_handle_eol_and_raw_bytes() {
        let mut out = Vec::new();
        encode_eol_slice(b"a\nb\n", EolMode::Dos, &mut out);
        assert_eq!(out, b"a\r\nb\r\n");
        out.clear();
        encode_eol_slice(b"a\nb\n", EolMode::Mac, &mut out);
        assert_eq!(out, b"a\rb\r");
        out.clear();
        // Raw byte 0xFF is encoded in GNU internal form as 0xC1 0xBF.
        encode_internal_slice(b"x\xC1\xBF\ny", EolMode::Dos, &mut out);
        assert_eq!(out, b"x\xFF\r\ny");
    }

    #[test]
    fn streaming_write_region_and_undecided_round_trip_multi_chunk() {
        let dir = std::env::temp_dir().join(format!("romacs-stream-rw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.txt");
        let out_unix = dir.join("out-unix.txt");
        let out_dos = dir.join("out-dos.txt");
        let out_bom = dir.join("out-bom.txt");
        let out_raw = dir.join("out-raw.bin");

        // > 96 KiB UTF-8 file spanning 3+ chunks with split multi-byte chars.
        let mut payload = vec![b'a'; 32 * 1024 - 1];
        payload.extend_from_slice("é\n".as_bytes());
        payload.resize(64 * 1024 - 1, b'b');
        payload.extend_from_slice("日\n".as_bytes());
        payload.resize(96 * 1024 - 2, b'c');
        payload.extend_from_slice("😀\n".as_bytes());
        std::fs::write(&src, &payload).unwrap();

        let mut vm = crate::Vm::new();
        vm.install_lisp_prelude().unwrap();
        vm.eval_source_raw(
            "(progn
               (define-coding-system-internal 'raw-text ?t 'raw-text nil t nil nil nil nil 0 nil nil nil)
               (define-coding-system-internal 'no-conversion ?= 'raw-text nil t nil nil nil nil 0 t nil 'unix)
               (define-coding-system-internal 'utf-8 ?U 'utf-8 nil t nil nil nil nil 0 nil nil nil nil)
               (define-coding-system-internal 'utf-8-with-signature ?U 'utf-8 nil t nil nil nil nil 0 nil nil nil t)
               (set-coding-system-priority 'utf-8 'raw-text)
               (defun format-decode (_format length &optional _visit) length))",
        )
        .unwrap();

        let form = format!(
            "(with-temp-buffer
               (insert-file-contents {src:?} t)
               (let ((read-cs last-coding-system-used))
                 (let ((coding-system-for-write 'utf-8-unix))
                   (write-region nil nil {out_unix:?} nil 'silent))
                 (let ((coding-system-for-write 'utf-8-dos))
                   (write-region nil nil {out_dos:?} nil 'silent))
                 (let ((coding-system-for-write 'utf-8-with-signature-unix))
                   (write-region nil nil {out_bom:?} nil 'silent))
                 (with-temp-buffer
                   (set-buffer-multibyte nil)
                   (let ((coding-system-for-read 'no-conversion))
                     (insert-file-contents {src:?}))
                   (let ((coding-system-for-write 'no-conversion))
                     (write-region nil nil {out_raw:?} nil 'silent)))
                 (list read-cs (buffer-size))))"
        );
        let res = vm.eval_source_raw(&form).unwrap();
        assert_eq!(vm.display(res).unwrap(), "(utf-8-unix 98301)");
        assert_eq!(std::fs::read(&out_unix).unwrap(), payload);
        assert_eq!(std::fs::read(&out_raw).unwrap(), payload);
        let mut expected_bom = vec![0xEF, 0xBB, 0xBF];
        expected_bom.extend_from_slice(&payload);
        assert_eq!(std::fs::read(&out_bom).unwrap(), expected_bom);
        let expected_dos: Vec<u8> = payload
            .iter()
            .flat_map(|&b| if b == b'\n' { vec![b'\r', b'\n'] } else { vec![b] })
            .collect();
        assert_eq!(std::fs::read(&out_dos).unwrap(), expected_dos);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

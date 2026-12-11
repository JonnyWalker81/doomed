//! Length-prefixed multiplexed wire framing with optional DEFLATE compression.
//!
//! Handshake header: `b"RMTR"` + `version: u16 LE` + `codec: u8`
//!   - `Codec::Postcard` (`0`): compact binary (Rust <-> Rust `romacs-remote`)
//!   - `Codec::Json` (`1`): UTF-8 JSON (Rust <-> zero-dependency Python 3 fallback)
//!
//! Each subsequent frame: `[payload_len: u32 LE][flags: u8][payload]`
//!   - `flags & FLAG_DEFLATE != 0`: raw zlib-compressed payload.
use std::io::{self, Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use thiserror::Error;

use crate::msg::Frame;

pub const HANDSHAKE_MAGIC: &[u8; 4] = b"RMTR";
pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;
const MAX_BANNER_SKIP: usize = 8 * 1024;
const COMPRESS_THRESHOLD: usize = 2048;
const FLAG_DEFLATE: u8 = 1 << 0;
const FLAG_WANT_COMPRESS: u8 = 1 << 1;
const KNOWN_FLAGS: u8 = FLAG_DEFLATE | FLAG_WANT_COMPRESS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Codec {
    Postcard = 0,
    Json = 1,
}

impl Codec {
    pub fn from_byte(byte: u8) -> Result<Self, FrameError> {
        match byte {
            0 => Ok(Self::Postcard),
            1 => Ok(Self::Json),
            other => Err(FrameError::UnknownCodec(other)),
        }
    }
}

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("protocol handshake magic not found within banner limit")]
    MissingHandshake,
    #[error("unsupported protocol version {0}")]
    UnsupportedVersion(u16),
    #[error("unknown wire codec {0}")]
    UnknownCodec(u8),
    #[error("frame length {0} exceeds maximum {MAX_FRAME_LEN}")]
    FrameTooLarge(usize),
    #[error("unknown frame flags 0x{0:02x}")]
    UnknownFlags(u8),
    #[error("postcard decode error: {0}")]
    Postcard(#[from] postcard::Error),
    #[error("json decode error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Write the 7-byte handshake header.
pub fn write_handshake(writer: &mut impl Write, codec: Codec) -> Result<(), FrameError> {
    let mut buf = [0u8; 7];
    buf[..4].copy_from_slice(HANDSHAKE_MAGIC);
    buf[4..6].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    buf[6] = codec as u8;
    writer.write_all(&buf)?;
    writer.flush()?;
    Ok(())
}

/// Read the handshake header, skipping up to `MAX_BANNER_SKIP` bytes of stray
/// MOTD or login-shell banner noise before `RMTR`.
pub fn read_handshake(reader: &mut impl Read) -> Result<(u16, Codec), FrameError> {
    let mut matched = 0usize;
    let mut skipped = 0usize;
    let mut byte = [0u8; 1];
    while matched < HANDSHAKE_MAGIC.len() {
        reader.read_exact(&mut byte)?;
        if byte[0] == HANDSHAKE_MAGIC[matched] {
            matched += 1;
        } else {
            skipped += matched + 1;
            if skipped > MAX_BANNER_SKIP {
                return Err(FrameError::MissingHandshake);
            }
            matched = usize::from(byte[0] == HANDSHAKE_MAGIC[0]);
        }
    }
    let mut tail = [0u8; 3];
    reader.read_exact(&mut tail)?;
    let version = u16::from_le_bytes([tail[0], tail[1]]);
    if version != PROTOCOL_VERSION {
        return Err(FrameError::UnsupportedVersion(version));
    }
    let codec = Codec::from_byte(tail[2])?;
    Ok((version, codec))
}

fn encode_payload(frame: &Frame, codec: Codec) -> Result<Vec<u8>, FrameError> {
    match codec {
        Codec::Postcard => Ok(postcard::to_stdvec(frame)?),
        Codec::Json => Ok(serde_json::to_vec(frame)?),
    }
}

fn decode_payload(bytes: &[u8], codec: Codec) -> Result<Frame, FrameError> {
    match codec {
        Codec::Postcard => Ok(postcard::from_bytes(bytes)?),
        Codec::Json => Ok(serde_json::from_slice(bytes)?),
    }
}

fn maybe_compress(raw: Vec<u8>) -> Result<(Vec<u8>, u8), FrameError> {
    if raw.len() < COMPRESS_THRESHOLD {
        return Ok((raw, 0));
    }
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(raw.len() / 2), Compression::fast());
    encoder.write_all(&raw)?;
    let compressed = encoder.finish()?;
    if compressed.len() + 64 < raw.len() {
        Ok((compressed, FLAG_DEFLATE))
    } else {
        Ok((raw, 0))
    }
}

fn decompress_bounded(bytes: &[u8]) -> Result<Vec<u8>, FrameError> {
    let mut decoder = ZlibDecoder::new(bytes).take((MAX_FRAME_LEN + 1) as u64);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out)?;
    if out.len() > MAX_FRAME_LEN {
        return Err(FrameError::FrameTooLarge(out.len()));
    }
    Ok(out)
}

/// Encode and write one frame, compressing when `compress` is true and worthwhile,
/// and optionally signalling `want_compress` to the peer for replies.
pub fn write_frame_with_hint(
    writer: &mut impl Write,
    frame: &Frame,
    codec: Codec,
    compress: bool,
    want_compress: bool,
) -> Result<(), FrameError> {
    let raw = encode_payload(frame, codec)?;
    if raw.len() > MAX_FRAME_LEN {
        return Err(FrameError::FrameTooLarge(raw.len()));
    }
    let (body, mut flags) = if compress { maybe_compress(raw)? } else { (raw, 0) };
    if want_compress {
        flags |= FLAG_WANT_COMPRESS;
    }
    let len = u32::try_from(body.len()).map_err(|_| FrameError::FrameTooLarge(body.len()))?;
    let mut header = [0u8; 5];
    header[..4].copy_from_slice(&len.to_le_bytes());
    header[4] = flags;
    writer.write_all(&header)?;
    writer.write_all(&body)?;
    Ok(())
}

/// Encode and write one frame, compressing when `compress` is true and worthwhile.
pub fn write_frame_opts(
    writer: &mut impl Write,
    frame: &Frame,
    codec: Codec,
    compress: bool,
) -> Result<(), FrameError> {
    write_frame_with_hint(writer, frame, codec, compress, false)
}

/// Encode and write one frame (compressing automatically when worthwhile).
pub fn write_frame(writer: &mut impl Write, frame: &Frame, codec: Codec) -> Result<(), FrameError> {
    write_frame_opts(writer, frame, codec, true)
}

/// Read and decode one frame from `reader`, returning `(frame, peer_wants_compress)`.
pub fn read_frame_with_hint(reader: &mut impl Read, codec: Codec) -> Result<(Frame, bool), FrameError> {
    let mut header = [0u8; 5];
    reader.read_exact(&mut header)?;
    let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let flags = header[4];
    if len > MAX_FRAME_LEN {
        return Err(FrameError::FrameTooLarge(len));
    }
    if flags & !KNOWN_FLAGS != 0 {
        return Err(FrameError::UnknownFlags(flags));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    let frame = if flags & FLAG_DEFLATE != 0 {
        let inflated = decompress_bounded(&body)?;
        decode_payload(&inflated, codec)?
    } else {
        decode_payload(&body, codec)?
    };
    Ok((frame, flags & FLAG_WANT_COMPRESS != 0))
}

/// Read and decode one frame from `reader`.
pub fn read_frame(reader: &mut impl Read, codec: Codec) -> Result<Frame, FrameError> {
    read_frame_with_hint(reader, codec).map(|(f, _)| f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::{Request, Response};
    use std::io::Cursor;

    #[test]
    fn roundtrip_postcard_and_json_small_and_compressed() {
        for codec in [Codec::Postcard, Codec::Json] {
            let mut buf = Vec::new();
            write_handshake(&mut buf, codec).expect("write handshake");
            let small = Frame::Request { id: 7, op: Request::Ping };
            let big = Frame::Response {
                id: 8,
                res: Response::FileData {
                    data: vec![b'A'; 16_384],
                    total_size: 16_384,
                    mtime_sec: 1_700_000_000,
                    mtime_nsec: 42,
                    sha256: vec![1; 32],
                    unchanged: false,
                },
            };
            write_frame(&mut buf, &small, codec).expect("write small");
            write_frame(&mut buf, &big, codec).expect("write big");

            let mut cur = Cursor::new(buf);
            let (ver, decoded_codec) = read_handshake(&mut cur).expect("read handshake");
            assert_eq!(ver, PROTOCOL_VERSION);
            assert_eq!(decoded_codec, codec);
            assert_eq!(read_frame(&mut cur, codec).expect("read small"), small);
            assert_eq!(read_frame(&mut cur, codec).expect("read big"), big);
        }
    }

    #[test]
    fn handshake_skips_login_banner_noise() {
        let mut buf = b"Welcome to Debian Linux!\nLast login: Tue Dec 8\nRM".to_vec();
        write_handshake(&mut buf, Codec::Postcard).expect("write handshake");
        let mut cur = Cursor::new(buf);
        let (ver, codec) = read_handshake(&mut cur).expect("skip banner");
        assert_eq!(ver, PROTOCOL_VERSION);
        assert_eq!(codec, Codec::Postcard);
    }

    #[test]
    fn rejects_oversized_frame_without_allocating() {
        let mut header = [0u8; 5];
        let over = u32::try_from(MAX_FRAME_LEN).expect("fits u32") + 1;
        header[..4].copy_from_slice(&over.to_le_bytes());
        let mut cur = Cursor::new(header);
        assert!(matches!(read_frame(&mut cur, Codec::Postcard), Err(FrameError::FrameTooLarge(_))));
    }
}

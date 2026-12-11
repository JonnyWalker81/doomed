//! Store-level benchmark for `Piece` creation + `Text` insertion, plus
//! validation split, retention, paste, and cursor probes.

use romacs_store::{AnchorId, Bias, Buffer, Op, Piece, Place, Text, Value};
use std::env;
use std::fs::{self, File};
use std::hint::black_box;
use std::io::Read;
use std::path::Path;

const IO_CHUNK: usize = 32 * 1024;

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_u8(&mut self) -> u8 {
        (self.next_u64() >> 56) as u8
    }
}

fn gen_random(len: usize) -> Vec<u8> {
    let mut rng = Rng(0x5EED_CAFE_0000_0001);
    let mut out = Vec::with_capacity(len);
    while out.len() + 8 <= len {
        out.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    while out.len() < len {
        out.push(rng.next_u8());
    }
    out
}

fn gen_random_nl(len: usize) -> Vec<u8> {
    let mut rng = Rng(0x5EED_CAFE_0000_0002);
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let r = rng.next_u64();
        if r.is_multiple_of(100) {
            out.push(b'\n');
        } else {
            let b = ((r >> 8) & 0xFF) as u8;
            out.push(if b == b'\n' { b'x' } else { b });
        }
    }
    out
}

fn gen_utf8(len: usize) -> Vec<u8> {
    const TWO: [&str; 4] = ["é", "ñ", "α", "β"];
    const THREE: [&str; 4] = ["あ", "中", "€", "—"];
    let mut rng = Rng(0x5EED_CAFE_0000_0003);
    let mut out = Vec::with_capacity(len);
    let mut col = 0usize;
    while out.len() < len {
        if col == 79 {
            out.push(b'\n');
            col = 0;
            continue;
        }
        let rem = len - out.len();
        let r = rng.next_u64();
        let bucket = r % 100;
        if bucket < 70 || rem < 2 {
            let b = b'a' + ((r >> 8) % 26) as u8;
            out.push(if (r >> 16).is_multiple_of(7) {
                b' '
            } else {
                b
            });
        } else if bucket < 85 || rem < 3 {
            out.extend_from_slice(TWO[((r >> 8) % 4) as usize].as_bytes());
        } else {
            out.extend_from_slice(THREE[((r >> 8) % 4) as usize].as_bytes());
        }
        col += 1;
    }
    assert!(std::str::from_utf8(&out).is_ok());
    out
}

fn generate(dir: &Path, mb: usize) {
    fs::create_dir_all(dir).expect("create fixture dir");
    let len = mb * 1024 * 1024;
    fs::write(dir.join("random.bin"), gen_random(len)).expect("write random");
    fs::write(dir.join("random_nl.bin"), gen_random_nl(len)).expect("write random_nl");
    fs::write(dir.join("utf8.txt"), gen_utf8(len)).expect("write utf8");
}

struct ChunkReader(File);

impl Iterator for ChunkReader {
    type Item = Vec<u8>;

    fn next(&mut self) -> Option<Vec<u8>> {
        let mut buf = vec![0u8; IO_CHUNK];
        let mut filled = 0;
        while filled < IO_CHUNK {
            match self.0.read(&mut buf[filled..]).expect("read") {
                0 => break,
                n => filled += n,
            }
        }
        if filled == 0 {
            return None;
        }
        buf.truncate(filled);
        Some(buf)
    }
}

fn read_chunks(path: &str) -> ChunkReader {
    ChunkReader(File::open(path).expect("open"))
}

#[derive(Clone, Debug, PartialEq)]
struct UnitV;
impl Value for UnitV {
    fn is_nil(&self) -> bool {
        true
    }
    fn key_list(_: &[romacs_store::Key]) -> Self {
        Self
    }
    fn fixnum(_: u64) -> Self {
        Self
    }
}

fn rss_kib() -> usize {
    let status = fs::read_to_string("/proc/self/status").expect("status");
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

fn run_retention() {
    let total = 16 * 1024 * 1024;
    let count = total / IO_CHUNK;
    let mut kept = Vec::new();
    for round in 0..5 {
        let raw_chunks: Vec<Vec<u8>> = (0..count)
            .map(|i| vec![u8::try_from((i + round) & 0xFF).unwrap_or(0) | 0x80; IO_CHUNK])
            .collect();
        let piece = Piece::from_raw_chunks(raw_chunks, false);
        let backings = piece.weak_backings();
        let mut b: Buffer<UnitV> = Buffer::new(&Piece::octets(b""), false);
        let mut place = Place::whole(0);
        let op = b.insert_op(piece, None, None, &place);
        b.apply(op, &mut place).expect("insert");
        let rss_full = rss_kib();
        b.apply(
            Op::Delete {
                range: 1..b.text().len_bytes(),
                keep: false,
            },
            &mut place,
        )
        .expect("delete");
        for _ in 0..4_200 {
            b.apply(
                Op::Marker {
                    id: AnchorId {
                        origin: 0,
                        serial: 1,
                    },
                    at: Some((0, Bias::Left)),
                },
                &mut place,
            )
            .expect("marker");
        }
        let alive = backings.iter().filter(|w| w.strong_count() > 0).count();
        let rss_after_trim = rss_kib();
        println!(
            "round={round} alive_chunks={alive}/{count} rss_full_kb={rss_full} rss_after_trim_kb={rss_after_trim}"
        );
        assert_eq!(alive, 1);
        kept.push(b);
    }
    black_box(kept);
}

fn run_paste(count: usize, fresh: bool) {
    let payload = "x".repeat(513);
    let shared = Piece::plain(&payload);
    let mut b: Buffer<UnitV> = Buffer::new(&Piece::plain(""), true);
    let mut place = Place::whole(0);
    for _ in 0..count {
        let p = if fresh {
            Piece::plain(&payload)
        } else {
            shared.clone()
        };
        let op = b.insert_op(p, None, None, &place);
        b.apply(op, &mut place).expect("paste");
    }
    black_box(b.text().len_bytes());
}

fn run_cursor() {
    let piece = Piece::from_raw_chunks([vec![0xFF; IO_CHUNK]], true);
    let text = Text::new(&piece, true);
    let mut total = 0u64;
    for _ in 0..8 {
        let mut cursor = text.cursor();
        let mut pos = 0;
        while let Some((code, w)) = cursor.char_at(pos) {
            total += u64::from(code);
            pos += w;
        }
    }
    black_box(total);
}

fn main() {
    let args: Vec<String> = env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("gen") => {
            let dir = Path::new(args.get(2).expect("dir"));
            let mb: usize = args.get(3).expect("mb").parse().expect("mb usize");
            generate(dir, mb);
        }
        Some("read") => {
            let data = fs::read(args.get(2).expect("path")).expect("read");
            black_box(data.len());
            black_box(data);
        }
        Some("read-chunks") => {
            let chunks: Vec<Vec<u8>> = read_chunks(args.get(2).expect("path")).collect();
            black_box(chunks.len());
            black_box(chunks);
        }
        Some("baseline") => {
            let data = fs::read(args.get(2).expect("path")).expect("read");
            let copy = data.clone();
            let nl = memchr::memchr_iter(b'\n', &copy).count();
            black_box((copy.len(), nl));
            black_box(copy);
        }
        Some("validate") => {
            let chunks: Vec<Vec<u8>> = read_chunks(args.get(2).expect("path")).collect();
            let mut ok = 0usize;
            for c in &chunks {
                let mut end = c.len();
                while end > 0 && (c[end - 1] & 0xC0) == 0x80 {
                    end -= 1;
                }
                if end > 0 && c[end - 1] >= 0x80 {
                    end -= 1;
                }
                let mut start = 0;
                while start < end && (c[start] & 0xC0) == 0x80 {
                    start += 1;
                }
                ok += usize::from(simdutf8::basic::from_utf8(&c[start..end]).is_ok());
            }
            black_box((ok, chunks));
        }
        Some("octets") => {
            let piece = Piece::from_raw_chunks(read_chunks(args.get(2).expect("path")), true);
            let text = Text::new(&piece, true);
            black_box((text.len_bytes(), text.len_chars(), text.len_lines()));
            black_box((piece, text));
        }
        Some("internal") => {
            let piece = Piece::from_internal_chunks(read_chunks(args.get(2).expect("path")))
                .expect("internal");
            let text = Text::new(&piece, true);
            black_box((text.len_bytes(), text.len_chars(), text.len_lines()));
            black_box((piece, text));
        }
        Some("octets-vec") => {
            let data = fs::read(args.get(2).expect("path")).expect("read");
            let piece = Piece::from_raw(data, true);
            let text = Text::new(&piece, true);
            black_box((text.len_bytes(), text.len_chars(), text.len_lines()));
            black_box((piece, text));
        }
        Some("internal-vec") => {
            let data = fs::read(args.get(2).expect("path")).expect("read");
            let piece = Piece::from_internal(data).expect("internal");
            let text = Text::new(&piece, true);
            black_box((text.len_bytes(), text.len_chars(), text.len_lines()));
            black_box((piece, text));
        }
        Some("retention") => run_retention(),
        Some("paste") => {
            let count: usize = args.get(2).expect("count").parse().expect("usize");
            let fresh = args.get(3).map(String::as_str) == Some("fresh");
            run_paste(count, fresh);
        }
        Some("cursor") => run_cursor(),
        _ => panic!("unknown insert_bench mode"),
    }
}

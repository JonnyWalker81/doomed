//! Price of the seam today: a typing insert (one char at a moving point mid
//! text) through the store's edit funnel, with no hook field (plain), with
//! a disabled hook (`Option<Replica>` = None, checked before and after),
//! and with a replica attached (the cost while sharing). `Text::insert`
//! alone is the reference the 70-113 ns figure was measured on.
//!
//! cargo run --release --bin hookbench -- [MiB] [reps]

use crdt_proto::Replica;
use romacs_store_pub::{Buffer, Insert, Op, Piece, Place, Text};
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

const N: usize = 10_000;

fn corpus(mib: usize) -> String {
    let line = "(defun insert-region (start end) \"Insert the text between START and END.\" (interactive))\n";
    let mut s = String::with_capacity(mib << 20);
    while s.len() < mib << 20 {
        s.push_str(line);
    }
    s
}

fn ins(at: usize, piece: &Piece) -> Op<()> {
    Op::Insert(Insert { at, piece: piece.clone(), props: Arc::from([]), before_markers: false, moves_point: false })
}

struct Plain {
    store: Buffer<()>,
}
impl Plain {
    #[inline(never)]
    fn replace(&mut self, at: usize, piece: &Piece, _bytes: &[u8]) {
        let mut place = Place::whole(self.store.text().len_bytes());
        self.store.apply(ins(at, piece), &mut place).unwrap();
    }
}

struct Hooked {
    store: Buffer<()>,
    replica: Option<Box<Replica>>,
}
impl Hooked {
    #[inline(never)]
    fn replace(&mut self, at: usize, piece: &Piece, bytes: &[u8]) {
        if let Some(r) = &self.replica {
            r.admit(bytes).unwrap();
        }
        let mut place = Place::whole(self.store.text().len_bytes());
        self.store.apply(ins(at, piece), &mut place).unwrap();
        if let Some(r) = &mut self.replica {
            r.changed(at..at, bytes);
            r.outbox.clear();
        }
    }
}

fn median(v: &mut [f64]) -> (f64, f64, f64) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (v[v.len() / 2], v[0], v[v.len() - 1])
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mib: usize = args.get(1).map_or(15, |a| a.parse().unwrap());
    let reps: usize = args.get(2).map_or(11, |a| a.parse().unwrap());
    let shared_reps: usize = args.get(3).map_or(3, |a| a.parse().unwrap());
    let text = corpus(mib);
    let base: Buffer<()> = Buffer::new(&Piece::plain(&text), true);
    let base_text = Text::new(&Piece::plain(&text), true);
    let chars = ["x", "y", "\r", "é"].map(|c| (Piece::plain(c), c.as_bytes().to_vec()));
    let mid = text.len() / 2;
    let (mut t_text, mut t_plain, mut t_off) = (Vec::new(), Vec::new(), Vec::new());
    let mut check = 0u64;

    for _ in 0..reps {
        // Text::insert alone.
        let mut t = base_text.clone();
        t.insert(mid, &Piece::plain("x"));
        let start = Instant::now();
        let mut p = mid + 1;
        for i in 0..N {
            let (piece, _) = &chars[i % 2];
            t.insert(p, piece);
            p += 1;
        }
        t_text.push(start.elapsed().as_nanos() as f64 / N as f64);
        check = check.wrapping_add(black_box(t.len_bytes()) as u64);

        // Funnel without a hook field.
        let mut b = Plain { store: base.clone() };
        b.replace(mid, &chars[0].0, &chars[0].1);
        let start = Instant::now();
        let mut p = mid + 1;
        for i in 0..N {
            let (piece, bytes) = &chars[i % 2];
            b.replace(p, piece, bytes);
            p += 1;
        }
        t_plain.push(start.elapsed().as_nanos() as f64 / N as f64);
        check = check.wrapping_add(black_box(b.store.text().len_bytes()) as u64);

        // Funnel with the hook present and off.
        let mut b = Hooked { store: base.clone(), replica: black_box(None) };
        b.replace(mid, &chars[0].0, &chars[0].1);
        let start = Instant::now();
        let mut p = mid + 1;
        for i in 0..N {
            let (piece, bytes) = &chars[i % 2];
            b.replace(p, piece, bytes);
            p += 1;
        }
        t_off.push(start.elapsed().as_nanos() as f64 / N as f64);
        check = check.wrapping_add(black_box(b.store.text().len_bytes()) as u64);
    }

    // Hook on: a replica attached, every insert becomes a text::Operation.
    let mut t_on = Vec::new();
    let mut attach_ms = Vec::new();
    for _ in 0..shared_reps {
        let start = Instant::now();
        let replica = Replica::attach(8, text.as_bytes(), crdt_proto::Plant::None).unwrap();
        attach_ms.push(start.elapsed().as_secs_f64() * 1e3);
        let mut b = Hooked { store: base.clone(), replica: Some(Box::new(replica)) };
        b.replace(mid, &chars[0].0, &chars[0].1);
        let start = Instant::now();
        let mut p = mid + 1;
        let mut lap = Instant::now();
        let mut laps = Vec::new();
        for i in 0..N {
            let (piece, bytes) = &chars[i % 4];
            b.replace(p, piece, bytes);
            p += bytes.len();
            if (i + 1) % 2000 == 0 {
                laps.push(format!("{:.1}", lap.elapsed().as_nanos() as f64 / 2000.0 / 1000.0));
                lap = Instant::now();
            }
        }
        t_on.push(start.elapsed().as_nanos() as f64 / N as f64);
        println!("attached, us/op per 2000-insert lap: {}", laps.join(" "));
        let r = b.replica.as_ref().unwrap();
        assert_eq!(r.buf.len(), b.store.text().len_bytes(), "replica and store lengths");
        check = check.wrapping_add(r.buf.len() as u64);
    }

    let (m, lo, hi) = median(&mut t_text);
    println!("{mib} MiB, {N} typing inserts per rep, {reps} reps (shared: {shared_reps})");
    println!("Text::insert alone        median {m:7.1} ns/op  range {lo:.1}..{hi:.1}");
    let (m, lo, hi) = median(&mut t_plain);
    println!("funnel, no hook field     median {m:7.1} ns/op  range {lo:.1}..{hi:.1}");
    let (m, lo, hi) = median(&mut t_off);
    println!("funnel, hook present, off median {m:7.1} ns/op  range {lo:.1}..{hi:.1}");
    let (m, lo, hi) = median(&mut t_on);
    println!("funnel, replica attached  median {m:7.1} ns/op  range {lo:.1}..{hi:.1}");
    let (m, lo, hi) = median(&mut attach_ms);
    println!("attach replica (once)     median {m:7.1} ms     range {lo:.1}..{hi:.1}");
    println!("check {check:x}");
}

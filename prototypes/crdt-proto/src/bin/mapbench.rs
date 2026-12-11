//! Cost of the store <-> replica mapping per edit: `to_replica` on the
//! inserted bytes (UTF-8 check, stand-in check, CR swap) and `to_store`.
use crdt_proto::{Plant, to_replica, to_store};
use std::hint::black_box;
use std::time::Instant;
fn main() {
    let paste: String = "(let ((x 1)) ; é 日本\r\n".repeat(4096 / 24);
    for (name, input) in [("1 char", "x".to_string()), ("1 CR", "\r".to_string()), ("4 KiB paste", paste)] {
        let mut runs = Vec::new();
        let n = if input.len() > 100 { 20_000 } else { 2_000_000 };
        for _ in 0..7 {
            let t = Instant::now();
            let mut sum = 0usize;
            for _ in 0..n {
                let s = to_replica(black_box(input.as_bytes()), Plant::None).unwrap();
                sum += to_store(black_box(&s)).len();
            }
            runs.push(t.elapsed().as_nanos() as f64 / n as f64);
            assert_eq!(sum, n * input.len());
        }
        runs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("{name:12} to_replica+to_store median {:8.1} ns  range {:.1}..{:.1}", runs[3], runs[0], runs[6]);
    }
}

//! Measure the copy and the scanner separately. Repeat with zero calls for
//! the cost of starting the same program and reading the same input.

use std::fs::{self, File};
use std::hint::black_box;
use std::io::{BufRead, BufReader};
use std::time::Instant;

use romacs_json::{compact, scanner::Scanner};

fn scan(input: &[u8]) {
    let mut scanner = Scanner::new(128);
    while let Some(event) = scanner.next(input).unwrap() {
        black_box(event);
    }
    assert_eq!(scanner.position(), input.len());
}

fn repeat(mode: &str, path: &str, calls: usize) {
    let input = fs::read(path).unwrap();
    for _ in 0..calls {
        let bytes = black_box(input.as_slice());
        if mode == "scan" {
            scan(bytes);
        } else {
            black_box(compact::copy(bytes).unwrap());
        }
    }
    println!("{mode} {} bytes, {calls} calls", input.len());
}

fn corpus(paths: &[String]) {
    for path in paths {
        let start = Instant::now();
        let file = BufReader::new(File::open(path).unwrap());
        let mut bytes = 0;
        let mut records = 0;
        for line in file.split(b'\n') {
            let input = line.unwrap();
            let output = compact::copy(&input)
                .unwrap_or_else(|error| panic!("{path} record {}: {error}", records + 1));
            assert!(output == input, "{path} record {} changed", records + 1);
            records += 1;
            bytes += input.len();
        }
        println!(
            "{path} {records} records, {bytes} bytes, {:.3}s",
            start.elapsed().as_secs_f64()
        );
    }
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [mode, path, calls] if matches!(mode.as_str(), "copy" | "scan") => {
            repeat(mode, path, calls.parse().unwrap())
        }
        [mode, paths @ ..] if mode == "corpus" && !paths.is_empty() => corpus(paths),
        _ => panic!("usage: measure (copy|scan) FILE CALLS | measure corpus JSONL..."),
    }
}

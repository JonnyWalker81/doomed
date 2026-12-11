//! A log's first page, as a chat opening it reads it: how long it took,
//! how much it read, and where its lines begin.
//!
//! usage: `first_page LOG [LINES [BYTES [SCAN]]]` (a `Budget`, by default
//! 20 lines, 64 KiB shown, 4 MiB read), printing one JSON object.

use std::path::PathBuf;
use std::time::Instant;

use romacs_vm::agent_log::{Budget, Direction, Item, Log, Transcript};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = PathBuf::from(args.next().ok_or("usage: first_page LOG [LINES [BYTES [SCAN]]]")?);
    let lines = args.next().map_or(Ok(20), |l| l.parse())?;
    let bytes = args.next().map_or(Ok(64 << 10), |b| b.parse())?;
    let scan = args.next().map_or(Ok(4 << 20), |b| b.parse())?;
    let size = std::fs::metadata(&path)?.len();
    let started = Instant::now();
    let (mut transcript, token) = Transcript::open(&[Log { path, end: None }], 1).map_err(|e| format!("{e:?}"))?;
    let token = token.ok_or("an empty log")?;
    let page = transcript.fill(token, Direction::Up, Budget { lines, bytes, scan }).map_err(|e| format!("{e:?}"))?;
    let micros = started.elapsed().as_micros();
    let shown: Vec<_> = page.items.iter().filter_map(|i| if let Item::Line(l) = i { Some(l) } else { None }).collect();
    let first = shown.first().map_or(size, |l| l.offset);
    let text: usize = shown.iter().map(|l| l.text.len()).sum();
    println!(
        "{{\"size\":{size},\"micros\":{micros},\"scanned\":{},\"lines\":{},\"first\":{first},\"span\":{},\"text\":{text},\"unpaired\":{},\"seams\":{},\"writing\":{}}}",
        page.scanned,
        shown.len(),
        size - first,
        page.unpaired,
        page.items.iter().filter(|i| matches!(i, Item::Seam(_))).count(),
        page.writing
    );
    Ok(())
}

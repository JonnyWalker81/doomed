//! Convergence experiment: two sites, each a romacs-store buffer and a
//! `text::Buffer` replica, edit concurrently over a network that reorders,
//! delays and duplicates operations. After quiescence: identical bytes,
//! each store equal to its replica under the mapping, and every marker on
//! the same position at both sites.
//!
//! cargo run --release --bin converge -- [--seeds N] [--start S] [--steps K] [--plant none|nomap|echo|drop|nooverwrite]

use crdt_proto::{Origin, Plant, Refused, Site};
use romacs_store_pub::Bias;
use text::Operation;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

const PIECES: &[&str] = &[
    "a", "xyz", "hello ", "é", "日本", "🦀", "\r\n", "\r", "\n", "ab\rcd", "\r\r\n\n", "line\r\n", "ü\r",
];
/// Inserts a shared buffer must refuse: a raw byte (GNU internal 0xC1 0x80)
/// and the replica's stand-in byte.
const REFUSED: &[&[u8]] = &[&[0xC1, 0x80], &[0x1F]];
const MARKERS: u32 = 12;

fn boundary(site: &Site, rng: &mut Rng) -> usize {
    let mut b = rng.below(site.len() + 1);
    while !site.is_boundary(b) {
        b -= 1;
    }
    b
}

/// A range starting at a boundary, up to MAX chars long.
fn char_range(site: &Site, rng: &mut Rng, max: usize) -> std::ops::Range<usize> {
    let start = boundary(site, rng);
    let mut end = start;
    for _ in 0..rng.below(max + 1) {
        if end == site.len() {
            break;
        }
        end += 1;
        while !site.is_boundary(end) {
            end += 1;
        }
    }
    start..end
}

/// Same-byte-length replacement text, with CRs and multibyte characters.
fn same_len(rng: &mut Rng, mut n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while n > 0 {
        let c: &str = match rng.below(6) {
            0 if n >= 3 => "日",
            1 if n >= 2 => "é",
            2 => "\r",
            3 => "\n",
            _ => *rng.pick(&["q", "R", "s"]),
        };
        out.extend_from_slice(c.as_bytes());
        n -= c.len();
    }
    out
}

struct Stats {
    resyncs: usize,
    markers: usize,
    diverged: usize,
    local: usize,
    refused: usize,
    delivered: usize,
    duplicates: usize,
}

fn local_edit(site: &mut Site, rng: &mut Rng, stats: &mut Stats) -> Result<(), String> {
    stats.local += 1;
    let before = site.bytes();
    let res = match rng.below(100) {
        0..=2 if site.pull => {
            // No gate in pull mode; a burst past the log's reach instead.
            let at = boundary(site, rng);
            for k in 0..5000 {
                if k % 2 == 0 {
                    site.replace(at..at, b"\r", false, Origin::Local).unwrap();
                } else {
                    site.replace(at..at + 1, b"", false, Origin::Local).unwrap();
                }
            }
            site.replace(at..at, "b\r日".as_bytes(), false, Origin::Local).unwrap();
            return Ok(());
        }
        0..=2 => {
            let at = boundary(site, rng);
            let r = site.replace(at..at, rng.pick(REFUSED), false, Origin::Local);
            if r.is_ok() {
                return Err("a shared buffer took a non-shareable insert".into());
            }
            stats.refused += 1;
            if site.bytes() != before {
                return Err("a refused edit changed the store".into());
            }
            return Ok(());
        }
        3..=42 => {
            let at = boundary(site, rng);
            let s = rng.pick(PIECES).to_string();
            let bm = rng.below(5) == 0 && std::env::var_os("GEN_NO_BM").is_none();
            site.replace(at..at, s.as_bytes(), bm, Origin::Local)
        }
        43..=64 => {
            let r = char_range(site, rng, 4);
            site.replace(r, b"", false, Origin::Local)
        }
        65..=82 if std::env::var_os("GEN_NO_OVERWRITE").is_none() => {
            let r = char_range(site, rng, 3);
            let new = same_len(rng, r.len());
            site.overwrite(r, &new, Origin::Local)
        }
        _ if std::env::var_os("GEN_NO_REPLACE").is_none() => {
            let r = char_range(site, rng, 3);
            let s = rng.pick(PIECES).to_string();
            site.replace(r, s.as_bytes(), false, Origin::Local)
        }
        _ => {
            let at = boundary(site, rng);
            let s = rng.pick(PIECES).to_string();
            site.replace(at..at, s.as_bytes(), false, Origin::Local)
        }
    };
    res.map_err(|e: Refused| format!("unexpected refusal {e:?}"))
}

fn check_mirror(sites: &[Site; 2], when: &str) -> Result<(), String> {
    for (i, s) in sites.iter().enumerate() {
        if !s.mirrors() {
            let rep = crdt_proto::to_store(&s.replica.as_ref().unwrap().buf.text());
            return Err(format!(
                "{when}: site {i} store != replica\n  store   {:?}\n  replica {:?}",
                String::from_utf8_lossy(&s.bytes()),
                String::from_utf8_lossy(&rep)
            ));
        }
    }
    Ok(())
}

fn run(seed: u64, steps: usize, plant: Plant) -> Result<Stats, String> {
    let mut rng = Rng(seed);
    let trace = std::env::var_os("TRACE").is_some();
    let mut base = String::new();
    for _ in 0..rng.below(40) {
        base.push_str(rng.pick(PIECES));
    }
    let mut sites = [Site::new(base.as_bytes()), Site::new(base.as_bytes())];
    for (i, s) in sites.iter_mut().enumerate() {
        s.pull = std::env::var_os("PULL").is_some();
        s.share(8 + i as u16, plant).map_err(|e| format!("share refused: {e:?}"))?;
    }
    // The same positions twice: as store markers (Emacs semantics, moved
    // by each site's own edit sequence) and as replica anchors (CRDT
    // positions, resolved against the merged state).
    let mut anchors: [Vec<text::Anchor>; 2] = [Vec::new(), Vec::new()];
    for m in 0..MARKERS {
        let at = boundary(&sites[0], &mut rng);
        let left = rng.below(2) == 0;
        let (bias, zbias) = if left { (Bias::Left, text::Bias::Left) } else { (Bias::Right, text::Bias::Right) };
        for (i, s) in sites.iter_mut().enumerate() {
            s.place_marker(m, at, bias);
            anchors[i].push(s.replica.as_ref().unwrap().buf.anchor_at(at, zbias));
        }
    }
    let mut net: Vec<(usize, Operation)> = Vec::new();
    let mut sent: Vec<(usize, Operation)> = Vec::new();
    let mut dropped = false;
    let mut stats = Stats { resyncs: 0, markers: 0, diverged: 0, local: 0, refused: 0, delivered: 0, duplicates: 0 };

    let mut post = |from: usize, ops: Vec<Operation>, net: &mut Vec<(usize, Operation)>, sent: &mut Vec<(usize, Operation)>| {
        for op in ops {
            if plant == Plant::Drop && !dropped {
                dropped = true;
                continue;
            }
            sent.push((1 - from, op.clone()));
            net.push((1 - from, op));
        }
    };

    for step in 0..steps {
        match rng.below(10) {
            0..=4 => {
                let i = rng.below(2);
                let was = sites[i].bytes();
                local_edit(&mut sites[i], &mut rng, &mut stats).map_err(|e| format!("step {step}: {e}"))?;
                if trace { eprintln!("local site {i}: {:?} -> {:?}  markers {:?}", String::from_utf8_lossy(&was), String::from_utf8_lossy(&sites[i].bytes()), (0..MARKERS).map(|m| sites[i].marker(m).unwrap()).collect::<Vec<_>>()); }
                let ops = sites[i].take_outbox();
                post(i, ops, &mut net, &mut sent);
            }
            5..=8 if !net.is_empty() => {
                // Any message, not the oldest: reordering and delay.
                let k = rng.below(net.len());
                let (to, op) = net.swap_remove(k);
                let ch = sites[to].receive(vec![op]);
                if trace { eprintln!("deliver to {to}: {:?} -> {:?}  markers {:?}", ch.iter().map(|(a,l,n)| (*a,*l,String::from_utf8_lossy(n).into_owned())).collect::<Vec<_>>(), String::from_utf8_lossy(&sites[to].bytes()), (0..MARKERS).map(|m| sites[to].marker(m).unwrap()).collect::<Vec<_>>()); }
                stats.delivered += 1;
            }
            9 if !sent.is_empty() => {
                let (to, op) = sent[rng.below(sent.len())].clone();
                sites[to].receive(vec![op]);
                stats.duplicates += 1;
            }
            _ => {}
        }
        check_mirror(&sites, &format!("step {step}"))?;
    }
    while !net.is_empty() {
        let k = rng.below(net.len());
        let (to, op) = net.swap_remove(k);
        let ch = sites[to].receive(vec![op]);
        if trace { eprintln!("drain to {to}: {:?} -> {:?}  markers {:?}", ch.iter().map(|(a,l,n)| (*a,*l,String::from_utf8_lossy(n).into_owned())).collect::<Vec<_>>(), String::from_utf8_lossy(&sites[to].bytes()), (0..MARKERS).map(|m| sites[to].marker(m).unwrap()).collect::<Vec<_>>()); }
        stats.delivered += 1;
    }
    // Duplicates after quiescence change nothing.
    for _ in 0..sent.len().min(20) {
        let (to, op) = sent[rng.below(sent.len())].clone();
        sites[to].receive(vec![op]);
        stats.duplicates += 1;
    }
    for s in sites.iter_mut().filter(|s| s.pull) {
        s.pull_local();
        stats.resyncs += s.resyncs;
    }
    check_mirror(&sites, "quiescent")?;
    for (i, s) in sites.iter().enumerate() {
        let deferred = s.replica.as_ref().unwrap().buf.deferred_ops_len();
        if deferred != 0 {
            return Err(format!("quiescent: site {i} still defers {deferred} ops"));
        }
    }
    let (a, b) = (sites[0].bytes(), sites[1].bytes());
    if a != b {
        return Err(format!(
            "quiescent: stores differ\n  site 0 {:?}\n  site 1 {:?}",
            String::from_utf8_lossy(&a),
            String::from_utf8_lossy(&b)
        ));
    }
    for m in 0..MARKERS as usize {
        let resolve = |i: usize| sites[i].replica.as_ref().unwrap().buf.offset_for_anchor(&anchors[i][m]);
        if resolve(0) != resolve(1) {
            return Err(format!("quiescent: anchor {m} at {} on site 0, {} on site 1", resolve(0), resolve(1)));
        }
    }
    for m in 0..MARKERS {
        let (pa, pb) = (sites[0].marker(m), sites[1].marker(m));
        stats.markers += 1;
        if pa != pb {
            stats.diverged += 1;
            if std::env::var_os("STRICT_MARKERS").is_some() {
                return Err(format!("quiescent: marker {m} at {pa:?} on site 0, {pb:?} on site 1, text {:?}", String::from_utf8_lossy(&a)));
            }
        }
    }
    Ok(stats)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str, default: &str| -> String {
        args.iter().position(|a| a == name).map_or(default.to_string(), |i| args[i + 1].clone())
    };
    let seeds: u64 = arg("--seeds", "1000").parse().unwrap();
    let start: u64 = arg("--start", "0").parse().unwrap();
    let steps: usize = arg("--steps", "300").parse().unwrap();
    let plant = match arg("--plant", "none").as_str() {
        "none" => Plant::None,
        "nomap" => Plant::NoMap,
        "echo" => Plant::Echo,
        "drop" => Plant::Drop,
        "nooverwrite" => Plant::NoOverwrite,
        p => panic!("unknown plant {p}"),
    };
    let (mut ok, mut failed) = (0u64, 0u64);
    let mut totals = Stats { resyncs: 0, markers: 0, diverged: 0, local: 0, refused: 0, delivered: 0, duplicates: 0 };
    let mut shown = 0;
    for seed in start..start + seeds {
        match run(seed, steps, plant) {
            Ok(s) => {
                ok += 1;
                totals.local += s.local;
                totals.markers += s.markers;
                totals.resyncs += s.resyncs;
                totals.diverged += s.diverged;
                totals.refused += s.refused;
                totals.delivered += s.delivered;
                totals.duplicates += s.duplicates;
            }
            Err(e) => {
                failed += 1;
                if shown < 3 {
                    println!("FAIL seed {seed}: {e}");
                    shown += 1;
                }
            }
        }
    }
    println!(
        "plant={plant:?} seeds={start}..{} steps={steps}: {ok} converged, {failed} failed; local edits {} (refused {}), deliveries {}, duplicate deliveries {}; anchors converged in every passing seed; store markers on different positions {}/{}; log-trimmed resyncs {}",
        start + seeds,
        totals.local,
        totals.refused,
        totals.delivered,
        totals.duplicates,
        totals.diverged,
        totals.markers,
        totals.resyncs
    );
    if failed > 0 {
        std::process::exit(1);
    }
}

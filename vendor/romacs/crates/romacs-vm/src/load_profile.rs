//! Where a load's time goes, with `NEOMACS_LOAD_PROFILE=FILE`: each
//! loaded file's start and inclusive time, and the time spent reading
//! files and forms, expanding top-level forms, compiling them and running
//! them, each exclusive of the loads nested inside. A line of JSON per
//! file as it finishes, and the phase totals after each outermost load.
//! Off (one thread-local read per phase) without the variable.
use std::cell::RefCell;
use std::io::Write;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(crate) enum Phase { Read = 1, Expand = 2, Compile = 3, Run = 4 }
const NAMES: [&str; 5] = ["other", "read", "expand", "compile", "run"];

struct Profile {
    out: std::io::BufWriter<std::fs::File>,
    /// The phases entered, innermost last; the time since `since` is the innermost's.
    stack: Vec<usize>,
    since: Instant,
    totals: [f64; 5],
    files: usize,
    depth: usize,
}

thread_local! {
    static PROFILE: RefCell<Option<Profile>> = RefCell::new(
        std::env::var_os("NEOMACS_LOAD_PROFILE").and_then(|path| std::fs::OpenOptions::new().create(true).append(true).open(path).ok())
            .map(|file| Profile { out: std::io::BufWriter::new(file), stack: vec![0], since: Instant::now(), totals: [0.0; 5], files: 0, depth: 0 }));
}

fn charge(p: &mut Profile) {
    let now = Instant::now();
    let top = *p.stack.last().unwrap_or(&0);
    p.totals[top] += (now - p.since).as_secs_f64();
    p.since = now;
}

/// F's time is PHASE's, less what a nested phase takes.
pub(crate) fn timed<T>(phase: Phase, f: impl FnOnce() -> T) -> T {
    let on = PROFILE.with_borrow_mut(|p| p.as_mut().map(|p| { charge(p); p.stack.push(phase as usize); }).is_some());
    let out = f();
    if on {
        PROFILE.with_borrow_mut(|p| if let Some(p) = p { charge(p); p.stack.pop(); });
    }
    out
}

/// A load of PATH begins: the token its `finished` takes.
pub(crate) fn begin() -> Option<Instant> {
    PROFILE.with_borrow_mut(|p| p.as_mut().map(|p| { p.depth += 1; Instant::now() }))
}

pub(crate) fn finished(path: &std::path::Path, began: Option<Instant>, ok: bool) {
    let Some(began) = began else { return };
    PROFILE.with_borrow_mut(|p| {
        let Some(p) = p else { return };
        p.depth -= 1;
        p.files += 1;
        let epoch = |t: Instant| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()) - t.elapsed().as_secs_f64();
        let _ = writeln!(p.out, "{}", serde_json::json!({"file": path.display().to_string(), "start": epoch(began),
            "ms": began.elapsed().as_secs_f64() * 1e3, "depth": p.depth, "ok": ok}));
        if p.depth == 0 {
            charge(p);
            let totals: serde_json::Map<String, serde_json::Value> = NAMES.iter().zip(p.totals).map(|(n, t)| (n.to_string(), (t * 1e3).into())).collect();
            let _ = writeln!(p.out, "{}", serde_json::json!({"totals_ms": totals, "files": p.files, "at": epoch(Instant::now())}));
        }
        let _ = p.out.flush();
    });
}

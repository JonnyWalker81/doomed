//! `follow` and `dropped_since` against the Lean model's oracle
//! (`crates/romacs-store/lean/`), on seeded histories that trim the log
//! several times. The oracle is told each trim the store made, read from
//! `dropped_since`, so it follows whatever retention rule the store has.
//! Ignored: `ROMACS_FOLLOW_ORACLE` names the oracle binary that
//! `lake build follow-oracle` in `lean/` makes.

#[expect(
    dead_code,
    reason = "the support module's text helper is not used here"
)]
mod support;

use romacs_store::buffer::LOG_KEEP;
use romacs_store::rows::follow;
use romacs_store::{AnchorId, Bias, Buffer, Op, Piece, Recode};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use support::{V, insert};

const ORACLE: &str = "ROMACS_FOLLOW_ORACLE";
const SEEDS: u64 = 12;
const OPS: usize = 6 * LOG_KEEP;
const CHECKPOINT: usize = LOG_KEEP / 2;

/// A small deterministic generator, so a failure names its seed.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap_or(0) % n.max(1)
    }
}

/// One seed's run: the store under test, the oracle's script, the answers
/// the store gave in script order, and what the history touched.
struct Run {
    b: Buffer<V>,
    rng: Rng,
    script: String,
    answers: Vec<String>,
    /// The touched position of the op at each version (index v - 1), if it
    /// changed text.
    touches: Vec<Option<usize>>,
    /// The text's length after each version (index v).
    lens: Vec<usize>,
    /// Bounds below the lowest trimmed touch after their version.
    merged: usize,
    /// `follow` from a trimmed version: positions past 0 it kept, and
    /// positions it gave up.
    kept: usize,
    lost: usize,
    /// Recodes that bumped the version.
    recodes: usize,
    /// The version the log held every op from, at the last trim.
    upto: u64,
    /// Trims, and the fewest ops one kept.
    trims: usize,
    least_kept: u64,
}

impl Run {
    fn new(seed: u64) -> Self {
        let b = Buffer::new(&Piece::plain(&"y".repeat(1_000)), true);
        Run {
            b,
            rng: Rng(seed),
            script: String::new(),
            answers: vec![],
            touches: vec![],
            lens: vec![1_000],
            merged: 0,
            kept: 0,
            lost: 0,
            recodes: 0,
            upto: 0,
            trims: 0,
            least_kept: u64::MAX,
        }
    }

    /// The version from which the log holds every op.
    fn dropped_upto(&self) -> u64 {
        self.b.dropped_since(0).map_or(0, |(_, upto)| upto)
    }

    /// A position to edit at: mostly near the end, as rows grow, now and
    /// then anywhere.
    fn at(&mut self) -> usize {
        let len = self.b.text().len_bytes();
        if self.rng.below(32) == 0 {
            self.rng.below(len + 1)
        } else {
            len - self.rng.below(len.min(64) + 1)
        }
    }

    /// One random op applied; when it bumped the version, logged for the
    /// oracle and recorded.
    fn op(&mut self) {
        let before = self.b.version();
        let len = self.b.text().len_bytes();
        let (op, line, touch) = match self.rng.below(10_000) {
            0 => {
                let how = if self.b.text().is_multibyte() {
                    Recode::Unibyte
                } else {
                    Recode::Decode
                };
                (Op::SetMultibyte(how), "r".to_string(), Some(0))
            }
            1..=599 => {
                let at = self.rng.below(len + 1);
                let id = AnchorId {
                    origin: 0,
                    serial: 1,
                };
                (
                    Op::Marker {
                        id,
                        at: Some((at, Bias::Left)),
                    },
                    "n".to_string(),
                    None,
                )
            }
            600..=5_999 => {
                let at = self.at();
                let n = 1 + self.rng.below(5);
                (insert(at, &"x".repeat(n)), format!("i {at} {n}"), Some(at))
            }
            _ => {
                let at = self.at().min(len);
                let n = self.rng.below(6).min(len - at);
                (
                    Op::Delete {
                        range: at..at + n,
                        keep: false,
                    },
                    format!("d {at} {n}"),
                    Some(at),
                )
            }
        };
        let mut place = self.b.whole();
        assert!(self.b.apply(op, &mut place).is_ok(), "{line} applies");
        if self.b.version() == before {
            return;
        }
        let _ = writeln!(self.script, "{line}");
        self.recodes += usize::from(line == "r");
        self.touches.push(touch);
        self.lens.push(self.b.text().len_bytes());
        let upto = self.dropped_upto();
        if upto != self.upto {
            assert!(upto > self.upto, "a trim moves the boundary forward");
            let keep = self.b.version() - upto;
            let _ = writeln!(self.script, "t {keep}");
            self.upto = upto;
            self.trims += 1;
            self.least_kept = self.least_kept.min(keep);
        }
    }

    /// Queries at a checkpoint: the bound at every trimmed version, held
    /// to the lowest trimmed touch after it; `follow` at versions near the
    /// trim boundary and the steps' ends, at positions about their bounds.
    fn checkpoint(&mut self) {
        let version = self.b.version();
        let upto = self.b.dropped_since(0).map_or(0, |(_, upto)| upto);
        let mut lowest = usize::MAX;
        let mut lows = vec![usize::MAX; usize::try_from(upto).unwrap_or(0) + 1];
        for v in (0..upto).rev() {
            if let Some(t) = self.touches[usize::try_from(v).unwrap_or(0)] {
                lowest = lowest.min(t);
            }
            lows[usize::try_from(v).unwrap_or(0)] = lowest;
        }
        let mut versions = vec![];
        for v in 0..=version {
            let (bound, line) = self.bound(v);
            if v < upto {
                let truth = lows[usize::try_from(v).unwrap_or(0)];
                assert!(
                    bound <= truth,
                    "bound {bound} at {v} above the lowest trimmed touch {truth}"
                );
                self.merged += usize::from(bound < truth);
            }
            if v + 1 == upto || v == upto || v + 2 >= version || self.bound(v + 1).1 != line {
                versions.push(v);
            }
        }
        for _ in 0..64 {
            versions.push(
                u64::try_from(self.rng.below(usize::try_from(version).unwrap_or(0) + 2))
                    .unwrap_or(0),
            );
        }
        for v in versions {
            self.follows(v);
        }
    }

    /// The bound `dropped_since` gives at V, and its oracle line.
    fn bound(&mut self, v: u64) -> (usize, String) {
        match self.b.dropped_since(v) {
            None => (usize::MAX, "none".into()),
            Some((low, upto)) if low == usize::MAX => (low, format!("max {upto}")),
            Some((low, upto)) => (low, format!("{low} {upto}")),
        }
    }

    /// `dropped_since` and `follow` at V asked of both sides.
    fn follows(&mut self, v: u64) {
        let (low, line) = self.bound(v);
        let _ = writeln!(self.script, "b {v}");
        self.answers.push(line);
        let len = self
            .lens
            .get(usize::try_from(v).unwrap_or(usize::MAX))
            .copied()
            .unwrap_or(0);
        let near_end = len.saturating_sub(self.rng.below(65));
        let mut positions = vec![0, len, near_end, self.rng.below(len + 1)];
        if low != usize::MAX {
            positions.extend([low.saturating_sub(1), low, low + 1]);
        }
        let trimmed = low != usize::MAX || self.b.dropped_since(v).is_some();
        for pos in positions {
            let _ = writeln!(self.script, "q {v} {pos}");
            let answer = follow(&self.b, v, pos);
            if trimmed {
                self.kept += usize::from(pos > 0 && answer.is_some());
                self.lost += usize::from(answer.is_none());
            }
            self.answers
                .push(answer.map_or("none".into(), |p| format!("some {p}")));
        }
    }
}

/// The oracle's answers to SCRIPT, one a line.
fn oracle(binary: &Path, script: String) -> Vec<String> {
    let mut child = Command::new(binary)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the oracle starts");
    let mut stdin = child.stdin.take().expect("its stdin");
    let writer = std::thread::spawn(move || stdin.write_all(script.as_bytes()));
    let out = child.wait_with_output().expect("the oracle runs");
    writer
        .join()
        .expect("the writer")
        .expect("the script is written");
    assert!(out.status.success(), "the oracle failed: {:?}", out.status);
    String::from_utf8(out.stdout)
        .expect("utf-8")
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
#[ignore = "needs the Lean oracle: set ROMACS_FOLLOW_ORACLE"]
fn follow_agrees_with_the_lean_model() {
    let binary =
        PathBuf::from(std::env::var_os(ORACLE).expect("ROMACS_FOLLOW_ORACLE names the oracle"));
    assert!(binary.is_file(), "no oracle at {}", binary.display());
    let (mut kept, mut lost, mut merged, mut recodes, mut queries) = (0, 0, 0, 0, 0);
    let (mut trims, mut least_kept) = (0, u64::MAX);
    for seed in 1..=SEEDS {
        let mut run = Run::new(seed);
        for i in 1..=OPS {
            run.op();
            if i % CHECKPOINT == 0 {
                run.checkpoint();
            }
        }
        let theirs = oracle(&binary, std::mem::take(&mut run.script));
        assert_eq!(
            theirs.len(),
            run.answers.len(),
            "seed {seed}: one answer a query"
        );
        for (i, (ours, theirs)) in run.answers.iter().zip(&theirs).enumerate() {
            assert_eq!(ours, theirs, "seed {seed}, query {i}");
        }
        queries += run.answers.len();
        kept += run.kept;
        lost += run.lost;
        merged += run.merged;
        recodes += run.recodes;
        trims += run.trims;
        least_kept = least_kept.min(run.least_kept);
    }
    eprintln!(
        "{queries} answers agree; from trimmed versions {kept} positions kept, {lost} given up; {merged} bounds below the lowest touch; {recodes} recodes; {trims} trims keeping at least {least_kept} ops"
    );
    assert!(
        kept > 0 && lost > 0 && merged > 0 && recodes > 0 && trims > 0,
        "the histories reach every case"
    );
}

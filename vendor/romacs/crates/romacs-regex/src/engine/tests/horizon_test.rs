//! Differential tests for bounded-horizon chunked search and match:
//! fixed splits (1 B, 7 B, 32 KiB) and randomized split points over GNU's
//! regex corpus and font-lock keywords must agree with whole-slice search
//! across every engine tier.
use crate::engine::compile::regex_compile;
use crate::engine::dfa::filter::{DfaMode, prime, with_dfa_mode};
use crate::engine::matcher::route::{RegexEngineOverride, with_regex_engine_override};
use crate::engine::matcher::{HorizonMatch, re_match, re_match_horizon};
use crate::engine::pattern::{CompiledPattern, MatchRegisters};
use crate::engine::search::{HorizonSearch, re_search, re_search_horizon, with_fastmap_disabled};
use crate::engine::syntax::DefaultSyntaxLookup;

const MARGIN: usize = 16;

fn rebase(mut r: MatchRegisters, base: usize) -> MatchRegisters {
    for s in &mut r.start { if *s >= 0 { *s += base as i64; } }
    for e in &mut r.end { if *e >= 0 { *e += base as i64; } }
    r
}
fn floor_b(t: &[u8], at: usize) -> usize {
    let mut p = at.min(t.len());
    while p > 0 && p < t.len() && (t[p] & 0xC0) == 0x80 { p -= 1; }
    p
}
fn ceil_b(t: &[u8], at: usize) -> usize {
    let mut p = at.min(t.len());
    while p < t.len() && (t[p] & 0xC0) == 0x80 { p += 1; }
    p
}
fn chunk_of(bounds: &[usize], pos: usize) -> (usize, usize) {
    let i = match bounds.binary_search(&pos) { Ok(i) => i, Err(i) => i.saturating_sub(1) }.min(bounds.len() - 2);
    (bounds[i], bounds[i + 1])
}
fn rel_pt(point: usize, ws: usize, we: usize) -> usize {
    if point >= ws && point <= we { point - ws } else { usize::MAX }
}

fn chunked_fwd(pat: &CompiledPattern, t: &[u8], bounds: &[usize], origin: usize, limit: usize, point: usize) -> Option<(usize, MatchRegisters)> {
    let (syn, mut cur) = (DefaultSyntaxLookup, origin);
    while cur <= limit {
        if cur == limit {
            let (ws, we) = (floor_b(t, cur.saturating_sub(MARGIN)), ceil_b(t, limit + MARGIN));
            return match re_search_horizon(pat, &t[ws..we], cur - ws, 0, &syn, rel_pt(point, ws, we), false) {
                HorizonSearch::Found(p, r) => Some((ws + p, rebase(r, ws))),
                _ => None,
            };
        }
        let (cs, ce) = chunk_of(bounds, cur);
        let (reach, horizon) = (ce.min(limit), ce < limit);
        let (ws, we) = if (cur == 0 || cur > cs) && (horizon || limit == t.len() || limit + MARGIN <= ce) {
            (cs, ce.min(t.len()))
        } else {
            (floor_b(t, cur.saturating_sub(MARGIN)), if horizon { reach } else { ceil_b(t, limit + MARGIN) })
        };
        match re_search_horizon(pat, &t[ws..we], cur - ws, (reach - cur) as isize, &syn, rel_pt(point, ws, we), horizon) {
            HorizonSearch::Found(p, r) => return Some((ws + p, rebase(r, ws))),
            HorizonSearch::NotFound => if !horizon { return None; } else { cur = reach; }
            HorizonSearch::HitHorizon(rel) => {
                let (cand, mut span) = (ws + rel, (reach - (ws + rel)).max(16) * 2);
                let ws2 = floor_b(t, cand.saturating_sub(MARGIN));
                loop {
                    let target = (cand + span).min(limit);
                    let h = target < limit;
                    let we2 = ceil_b(t, if h { target } else { limit + MARGIN });
                    match re_search_horizon(pat, &t[ws2..we2], cand - ws2, (target - cand) as isize, &syn, rel_pt(point, ws2, we2), h) {
                        HorizonSearch::Found(p, r) => return Some((ws2 + p, rebase(r, ws2))),
                        HorizonSearch::NotFound => if !h { return None; } else { cur = target; break; }
                        HorizonSearch::HitHorizon(r2) if ws2 + r2 > cand => { cur = ws2 + r2; break; }
                        HorizonSearch::HitHorizon(_) => { assert!(h); span = span.saturating_mul(2); }
                    }
                }
            }
        }
    }
    None
}

fn chunked_bwd(pat: &CompiledPattern, t: &[u8], bounds: &[usize], origin: usize, limit: usize, point: usize) -> Option<(usize, MatchRegisters)> {
    let (syn, mut cur) = (DefaultSyntaxLookup, origin);
    loop {
        let (cs, ce) = if cur == 0 { (bounds[0], bounds[1]) } else { chunk_of(bounds, cur - 1) };
        let (at_orig, lo) = (ce >= origin, cs.max(limit));
        let need_l = lo > 0 && lo == cs;
        let (ws, we, h) = if at_orig && !need_l && (origin == t.len() || origin + MARGIN <= ce) {
            (cs, ce, false)
        } else if !at_orig && !need_l && cur < ce {
            (cs, ce, true)
        } else {
            (floor_b(t, lo.saturating_sub(MARGIN)), if at_orig { ceil_b(t, origin + MARGIN) } else { ce }, !at_orig)
        };
        match re_search_horizon(pat, &t[ws..we], cur - ws, -((cur - lo) as isize), &syn, rel_pt(point, ws, we), h) {
            HorizonSearch::Found(p, r) => return Some((ws + p, rebase(r, ws))),
            HorizonSearch::NotFound => { if lo <= limit { return None; } cur = floor_b(t, lo - 1).max(limit); }
            HorizonSearch::HitHorizon(rel) => {
                let cand = ws + rel;
                let (ws2, we2) = (floor_b(t, cand.saturating_sub(MARGIN)), ceil_b(t, origin + MARGIN));
                if let HorizonMatch::Found(_, r) = re_match_horizon(pat, &t[ws2..we2], cand - ws2, origin - ws2, &syn, rel_pt(point, ws2, we2), false) {
                    return Some((cand, rebase(r, ws2)));
                }
                if cand <= limit { return None; }
                cur = floor_b(t, cand - 1).max(limit);
            }
        }
    }
}

fn chunked_look(pat: &CompiledPattern, t: &[u8], bounds: &[usize], origin: usize, point: usize) -> Option<(usize, MatchRegisters)> {
    let syn = DefaultSyntaxLookup;
    let (cs, ce) = if origin < t.len() { chunk_of(bounds, origin) } else { (t.len(), t.len()) };
    if origin < t.len() && (origin == 0 || origin > cs) {
        let h = ce < t.len();
        match re_match_horizon(pat, &t[cs..ce], origin - cs, ce - cs, &syn, rel_pt(point, cs, ce), h) {
            HorizonMatch::Found(e, r) => return Some((cs + e, rebase(r, cs))),
            HorizonMatch::NotFound => return None,
            HorizonMatch::HitHorizon => {}
        }
    }
    let (ws, mut span) = (floor_b(t, origin.saturating_sub(MARGIN)), (ce - origin).max(16) * 2);
    loop {
        let target = (origin + span).min(t.len());
        let (h, we) = (target < t.len(), ceil_b(t, target));
        match re_match_horizon(pat, &t[ws..we], origin - ws, we - ws, &syn, rel_pt(point, ws, we), h) {
            HorizonMatch::Found(e, r) => return Some((ws + e, rebase(r, ws))),
            HorizonMatch::NotFound => return None,
            HorizonMatch::HitHorizon => { assert!(h); span = span.saturating_mul(2); }
        }
    }
}

fn split_bounds(t: &[u8], mut next_step: impl FnMut() -> usize) -> Vec<usize> {
    let (mut out, mut pos) = (vec![0usize], 0);
    while pos < t.len() {
        let step = next_step();
        let next = ceil_b(t, (pos + step).min(t.len()));
        pos = if next == pos { ceil_b(t, pos + 1) } else { next };
        if pos > *out.last().unwrap() { out.push(pos); }
    }
    if *out.last().unwrap() != t.len() { out.push(t.len()); }
    out
}

fn lcg(seed: &mut u64) -> usize {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    (*seed >> 33) as usize
}

fn assert_all_tiers(src: &str, posix: bool, fold: bool, t: &[u8], bounds: &[usize], origin: usize, lim_f: usize, lim_b: usize, point: usize) {
    let Ok(pat) = regex_compile(src, posix, fold) else { return; };
    let syn = DefaultSyntaxLookup;
    let (ref_f, ref_b, ref_l) = with_dfa_mode(DfaMode::Off, || {
        with_regex_engine_override(RegexEngineOverride::Backtracker, || (
            re_search(&pat, t, origin, (lim_f - origin) as isize, &syn, point),
            re_search(&pat, t, origin, -((origin - lim_b) as isize), &syn, point),
            re_match(&pat, t, origin, t.len(), &syn, point),
        ))
    });
    let _ = prime(&pat, &syn);
    let tiers = [
        ("dfa-on", DfaMode::On, RegexEngineOverride::Production, false),
        ("dfa-verify", DfaMode::Verify, RegexEngineOverride::Production, false),
        ("backtracker", DfaMode::Off, RegexEngineOverride::Backtracker, false),
        ("pike", DfaMode::Off, RegexEngineOverride::PikeVm, false),
        ("linear", DfaMode::Off, RegexEngineOverride::LinearSearch, false),
        ("no-fastmap", DfaMode::Off, RegexEngineOverride::Production, true),
    ];
    for (tier, dfa, eng, no_fm) in tiers {
        let run = || {
            assert_eq!(chunked_fwd(&pat, t, bounds, origin, lim_f, point), ref_f, "FWD {tier} {src:?} p={posix} f={fold} o={origin} l={lim_f}");
            assert_eq!(chunked_bwd(&pat, t, bounds, origin, lim_b, point), ref_b, "BWD {tier} {src:?} p={posix} f={fold} o={origin} l={lim_b}");
            assert_eq!(chunked_look(&pat, t, bounds, origin, point), ref_l, "LOOK {tier} {src:?} p={posix} f={fold} o={origin}");
        };
        with_dfa_mode(dfa, || with_regex_engine_override(eng, || if no_fm { with_fastmap_disabled(run) } else { run() }));
    }
}

#[test]
fn fixed_splits_1b_7b_32k_agree_across_all_tiers() {
    let pats = [
        "a+", "a+b\\|a", "a.*?b", "a\\|aa", "foo\\b", "foo\\B", "foo$", "foo\\'", "\\`foo", "^foo",
        "\\=foo", "\\<word\\>", "\\_<sym\\_>", "\\(a+\\)\\1", "foobar", "\\(catch\\|throw\\|require\\)",
        "a*a*a*b", "é+", "→$", "\\bw[a-z]*", "^$", "[[:word:]]+", "\\(?:foo\\|bar\\)*baz",
        "[^a-z\n]+$", "\\s(+[^)]*\\s)", "",
    ];
    let b = "foo word foobar aaaab aaaa foo_bar sym_1 catch throw require ééé→\nfoo\n\n(hello world) aaab".as_bytes();
    for step in [1usize, 7] {
        let bounds = split_bounds(b, || step);
        for &pat in &pats {
            for posix in [false, true] {
                for fold in [false, true] {
                    for &o in &[0, 4, 15, b.len() / 2, b.len()] {
                        let o = floor_b(b, o);
                        assert_all_tiers(pat, posix, fold, b, &bounds, o, b.len(), 0, o);
                        assert_all_tiers(pat, posix, fold, b, &bounds, o, ceil_b(b, o + 31), floor_b(b, o.saturating_sub(31)), 4);
                    }
                }
            }
        }
    }
    let big = format!("{}foobar{}aaaab\nfoo", "x".repeat(32_765), "y".repeat(32_764));
    let (bb, b32) = (big.as_bytes(), split_bounds(big.as_bytes(), || 32 * 1024));
    assert!(b32.len() >= 3);
    for &pat in &["foobar", "a+b\\|a", "foo\\b", "foo\\B", "foo\\'", "^foo", "a+b", "\\(a+\\)\\1"] {
        assert_all_tiers(pat, false, false, bb, &b32, 0, bb.len(), 0, 32_765);
        assert_all_tiers(pat, false, false, bb, &b32, bb.len(), bb.len(), 0, 32_765);
        assert_all_tiers(pat, true, false, bb, &b32, 32_760, bb.len(), 0, 32_765);
    }
    // REGEX-01: earlier longer alternative straddling the seam vs later shorter prefix hit
    // inside the chunk, ending exactly at the horizon, or surviving a longer near-miss.
    let pat = "\\(abcdefghijklMNOP\\)\\|\\(cdefgh\\)";
    for (pad, mid) in [(32_755, "abcdefghijklMNOP"), (32_760, "abcdefghijklMNOP"), (32_760, "abcdefghijklMNOx")] {
        let s = format!("{}{mid}{}", "z".repeat(pad), "z".repeat(32_768));
        let (sb, s32) = (s.as_bytes(), split_bounds(s.as_bytes(), || 32 * 1024));
        for fold in [false, true] {
            assert_all_tiers(pat, false, fold, sb, &s32, 0, sb.len(), 0, 0);
            assert_all_tiers(pat, true, fold, sb, &s32, 0, sb.len(), 0, 0);
        }
    }
}

fn first_lisp_string(line: &str) -> Option<String> {
    let (bytes, mut i, mut out) = (line.as_bytes(), line.find('"')? + 1, String::new());
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some(out),
            b'\\' => {
                i += 1;
                match *bytes.get(i)? {
                    b'n' => out.push('\n'),
                    b't' => out.push('\t'),
                    b'\\' => out.push('\\'),
                    b'"' => out.push('"'),
                    c => { out.push('\\'); out.push(c as char); }
                }
                i += 1;
            }
            _ => { let ch = line[i..].chars().next()?; out.push(ch); i += ch.len_utf8(); }
        }
    }
    None
}

fn load_corpus_patterns() -> Vec<String> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(|p| p.parent()).unwrap();
    let mut pats = Vec::new();
    if let Ok(src) = std::fs::read_to_string(root.join("test/gnu/test/src/regex-resources/TESTS")) {
        for line in src.lines() {
            let p: Vec<&str> = line.splitn(3, ':').collect();
            if p.len() == 3 && !p[1].is_empty() && !p[1].contains("(.*)*") { pats.push(p[1].into()); }
        }
    }
    if let Ok(src) = std::fs::read_to_string(root.join("test/gnu/test/src/regex-emacs-tests.el")) {
        for line in src.lines().filter(|l| l.contains("string-match") || l.contains("looking-at") || l.contains("re-search")) {
            if let Some(q) = first_lisp_string(line) && !q.is_empty() && q.len() <= 64 { pats.push(q); }
        }
    }
    for rel in ["lisp/emacs-lisp/lisp-mode.el", "lisp/org/org.el", "lisp/progmodes/python.el", "lisp/simple.el"] {
        if let Ok(src) = std::fs::read_to_string(root.join(rel)) {
            pats.extend(src.lines().map(str::trim)
                .filter(|t| t.starts_with("(\"") || t.contains("re-search-forward \"") || t.contains("looking-at \""))
                .filter_map(first_lisp_string).filter(|q| !q.is_empty() && q.len() <= 96).take(30));
        }
    }
    pats.sort();
    pats.dedup();
    pats.into_iter().filter(|p| regex_compile(p, false, false).is_ok()).collect()
}

#[test]
fn randomized_split_points_over_gnu_corpus_and_font_lock_agree_across_all_tiers() {
    let pats = load_corpus_patterns();
    assert!(pats.len() >= 80, "expected >= 80 corpus patterns, got {}", pats.len());
    let haystacks = [
        "defun foo-bar (x y)\n  \"docstring with word_1 and 'sym\"\n  (let ((a 123) (b \"abc\\n\"))\n    (when (and x y) (catch 'done (throw 'done (+ a 1)))))\n* Heading :tag1:tag2:\n** TODO [#A] Task <2026-12-04 Fri>\n# comment def class return\naaabbbccc éé→→ foo_bar 12345\n",
        "abbbc aabbbcc xx yy zz :a:b: (foo) [bar] {baz}\n^start middle end$\nword1 word2_word3\n",
    ];
    let mut seed = 0x5EED_CAFE_1234_5678u64;
    for (idx, pat) in pats.iter().enumerate() {
        let t = haystacks[idx % haystacks.len()].as_bytes();
        let bounds = split_bounds(t, || 1 + (lcg(&mut seed) % 19));
        let origin = floor_b(t, lcg(&mut seed) % (t.len() + 1));
        let point = floor_b(t, lcg(&mut seed) % (t.len() + 1));
        assert_all_tiers(pat, idx % 7 == 0, idx % 3 == 1, t, &bounds, origin, t.len(), 0, point);
        assert_all_tiers(pat, idx % 7 == 0, idx % 3 == 1, t, &bounds, origin, ceil_b(t, origin + 29), floor_b(t, origin.saturating_sub(29)), origin);
    }
}

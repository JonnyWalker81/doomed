//! The search loop: try each candidate start, or hand the rest of a
//! forward search to the linear matcher.
//!
//! GNU: `re_search_2` in regex-emacs.c.

use crate::engine::dfa;
use crate::engine::linear;
use crate::engine::required;
use crate::engine::matcher::fail::{
    MATCHER_OVERFLOWED, MatchScratch, clear_matcher_overflow, fail_stack_overflow_free_span,
    fail_stack_push_sites, matcher_interrupt, matcher_overflow_pending,
};
#[cfg(test)]
use crate::engine::matcher::route::MATCHER_ENTRY_COUNT;
use crate::engine::matcher::route::{force_backtrack, force_linear_search};
use crate::engine::matcher::{MatchScratchLease, re_match_candidate_in};
use crate::engine::opcode::{RegexOp, extract_number};
use crate::engine::pattern::{CompiledPattern, MatchRegisters, PREFILTER_MIN_BUILD_SPAN};
use crate::engine::scan::{FoldedScan, SparseAsciiFastmap};
use crate::engine::syntax_lead::{LeadMemo, SyntaxLead};
use crate::engine::syntax::SyntaxLookup;
use crate::engine::translate::{
    AsciiPreimage, ascii_translated_leading_code, multibyte_translated_leading_code,
};
use regex_automata::Span;

// Test/fuzz-only escape hatch: force `re_search` down the no-fastmap path so
// equivalence checks can prove search optimizations never change match results.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum SearchOptimizationOverride {
    #[default]
    Production,
    Disabled,
}

#[cfg(test)]
thread_local! {
    static SEARCH_OPTIMIZATION_OVERRIDE: std::cell::Cell<SearchOptimizationOverride> =
        const { std::cell::Cell::new(SearchOptimizationOverride::Production) };
}

#[cfg(test)]
pub(crate) fn fastmap_force_disabled() -> bool {
    SEARCH_OPTIMIZATION_OVERRIDE.with(|slot| slot.get() == SearchOptimizationOverride::Disabled)
}

/// Run `f` with the fastmap AND prefilter search-skips disabled, so
/// `re_search` scans every position through the pure backtracker/Pike matcher.
/// This is the ORACLE for the prefilter differential fuzzer: comparing it
/// against the normal (prefilter-enabled) search proves the prefilter never
/// changes match results. The previous policy is restored even if `f` unwinds.
#[cfg(test)]
pub fn with_fastmap_disabled<R>(f: impl FnOnce() -> R) -> R {
    let _guard = crate::tls_scope::TlsScope::new(
        &SEARCH_OPTIMIZATION_OVERRIDE,
        SearchOptimizationOverride::Disabled,
    );
    f()
}

#[cfg(not(test))]
#[inline(always)]
pub(crate) fn fastmap_force_disabled() -> bool {
    false
}

/// Build every scanner a search derives lazily from `pattern`, as the first
/// search long enough to use them would.  The differential checker calls this
/// so a short generated text still exercises the optimized scans.
#[cfg(test)]
pub fn build_search_optimizations(pattern: &CompiledPattern) {
    let _ = pattern.literal_prefilter();
    let _ = pattern.syntax_lead();
    if let Some(table) = pattern.translate.as_ref() {
        let _ = pattern.folded_scan(table, true);
    }
}

// ---------------------------------------------------------------------------
// Search knobs (same-binary A/B)
// ---------------------------------------------------------------------------

/// Whether a regexp knob's value turns it on: `1`, `on`, `true` or `yes`.
/// An opt-out knob is off only when explicitly set to `0`/`off`/`false`/`no`.
pub(crate) fn regex_knob_off(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

pub(crate) fn regex_knob_on(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

#[cfg(test)]
thread_local! {
    static ANCHOR_ALT_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Run `f` with `ROMACS_REGEX_ANCHOR_ALT` forced to `on` on this thread.  It is
/// read when a pattern compiles, so compile inside `f`.
#[cfg(test)]
pub fn with_anchor_alt<R>(on: bool, f: impl FnOnce() -> R) -> R {
    let _guard = crate::tls_scope::TlsScope::new(&ANCHOR_ALT_OVERRIDE, Some(on));
    f()
}

/// `ROMACS_REGEX_ANCHOR_ALT` (default on; `off` disables): a pattern whose every
/// alternative begins with `^` (or `\``) searches line starts only, as a
/// pattern whose FIRST opcode is `^` already does (P3.3 Stage 0).  Read once
/// per process, when the first pattern compiles.  On by default since the
/// board A/B (org-editing -1.4% instructions, org-editing-heavy -0.45%, the
/// census pattern pat-026 1.81M -> 0.20M instructions per search).
pub fn anchor_alt_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = ANCHOR_ALT_OVERRIDE.with(|slot| slot.get()) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        // HOST(std::env::var, pure): romacs-vm depends on this crate, so it cannot call host.rs;
        // process-wide ROMACS_REGEX_ANCHOR_ALT developer knob, read once, that selects a matcher
        // strategy
        let on = !regex_knob_off(std::env::var("ROMACS_REGEX_ANCHOR_ALT").ok().as_deref());
        tracing::debug!(target: "romacs::regex", on, "ROMACS_REGEX_ANCHOR_ALT");
        on
    })
}

/// The zero-width anchor that every match of a pattern begins with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StartAnchor {
    /// Some path from the start consumes a character (or succeeds) without
    /// passing `^` or `\``, or the pattern was not analyzed.
    #[default]
    None,
    /// Every path from the start meets `^` or `\`` before anything else, and
    /// one meets `^`: a match can start only at a line start.
    Line,
    /// Every path from the start meets `\`` first: only position 0.
    Buffer,
}

/// Which anchor every path from the start of `bytecode` meets before any
/// other opcode, following the opcodes that neither consume nor test
/// (`no_op`, group markers, jumps and both edges of every failure-point
/// opcode).  GNU's `re_search_2` looks only at the first opcode
/// (`anchored_start`); a candidate this analysis rules out is one where every
/// path dies at the anchor, having pushed a few failure points and consumed
/// nothing, so skipping it changes no result.
pub fn start_anchor(bytecode: &[u8]) -> StartAnchor {
    let mut visited = vec![false; bytecode.len() + 1];
    let mut stack = vec![0usize];
    let mut line = false;
    let mut buf = false;
    while let Some(pc) = stack.pop() {
        if pc >= bytecode.len() {
            // Fell off the end: an empty match with no anchor.
            return StartAnchor::None;
        }
        if std::mem::replace(&mut visited[pc], true) {
            continue;
        }
        let Some(op) = RegexOp::from_byte(bytecode[pc]) else {
            return StartAnchor::None;
        };
        match op {
            RegexOp::BegLine => line = true,
            RegexOp::BegBuf => buf = true,
            RegexOp::NoOp => stack.push(pc + 1),
            RegexOp::StartMemory | RegexOp::StopMemory => stack.push(pc + 2),
            RegexOp::Jump => {
                let target = pc as i64 + 3 + extract_number(bytecode, pc + 1) as i64;
                let Ok(target) = usize::try_from(target) else {
                    return StartAnchor::None;
                };
                stack.push(target);
            }
            RegexOp::OnFailureJump
            | RegexOp::OnFailureKeepStringJump
            | RegexOp::OnFailureJumpLoop
            | RegexOp::OnFailureJumpNastyloop
            | RegexOp::OnFailureJumpSmart => {
                let target = pc as i64 + 3 + extract_number(bytecode, pc + 1) as i64;
                let Ok(target) = usize::try_from(target) else {
                    return StartAnchor::None;
                };
                stack.push(pc + 3);
                stack.push(target);
            }
            _ => return StartAnchor::None,
        }
    }
    match (line, buf) {
        (true, _) => StartAnchor::Line,
        (false, true) => StartAnchor::Buffer,
        (false, false) => StartAnchor::None,
    }
}

/// The syntax-aware first-character set of a forward search the fastmap
/// cannot serve (a leading `\sC` turns it off).  Built by the first long
/// search.
fn syntax_lead_scan(
    pattern: &CompiledPattern,
    use_fastmap: bool,
    long_span: bool,
) -> Option<&SyntaxLead> {
    if use_fastmap || fastmap_force_disabled() {
        return None;
    }
    if long_span {
        pattern.syntax_lead()
    } else {
        pattern.syntax_lead.get().and_then(Option::as_ref)
    }
}

/// Where a forward search's candidates end (and every candidate stops).
#[inline]
fn forward_end(start: usize, text_len: usize, range: isize) -> usize {
    start.saturating_add(range.max(0) as usize).min(text_len)
}

/// Work per byte of the searched span that a forward search's candidates
/// may do before the rest of the search moves to the linear matcher.
const SEARCH_WORK_PER_BYTE: u64 = 8;
/// Work any search may do regardless of its span.
const SEARCH_WORK_BASE: u64 = 8192;

/// The candidate work a forward search over `span` bytes may do before it
/// finishes in the linear matcher.  Each candidate's own cost is linear (a
/// DFA rejection reads at most the rest of the span; the budgeted
/// backtracker pops at most 8,000 failure points before the linear matcher
/// takes the candidate), so what makes a failing scan quadratic is many
/// candidates each reading far ahead -- `a*a*a*b` over a run of `a`s.  An
/// ordinary scan stays far below the budget: most candidates are rejected by
/// the fastmap, the prefilter or the DFA after a few bytes.
#[inline]
fn search_work_budget(span: usize) -> u64 {
    SEARCH_WORK_BASE.saturating_add(SEARCH_WORK_PER_BYTE.saturating_mul(span as u64))
}

/// Finish a forward search in the linear matcher: the candidates
/// `from..=end`, each stopping by `end`, decided in one pass.
///
/// A candidate the linear run hands back ([`linear::SearchOutcome::Defer`]:
/// its paths ran far enough that GNU's fail stack might overflow) is decided
/// by the per-candidate path, overflow included, and the search resumes after
/// it.  Every other candidate is one whose backtracker would stay inside the
/// fail-stack bound, where the linear matcher's answer is the backtracker's.
/// Result of searching a slice whose right edge may be a tentative horizon.
#[derive(Debug, PartialEq, Eq)]
pub enum HorizonSearch {
    Found(usize, MatchRegisters),
    NotFound,
    /// Earliest (forward) or latest (backward) candidate that touched `stop`.
    HitHorizon(usize),
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn linear_search_rest(
    scratch: &mut MatchScratch,
    pattern: &CompiledPattern,
    text: &[u8],
    mut from: usize,
    last: usize,
    stop: usize,
    syntax: &dyn SyntaxLookup,
    point: usize,
) -> HorizonSearch {
    scratch.work_budget = u64::MAX;
    let free_span = fail_stack_overflow_free_span(fail_stack_push_sites(&pattern.buffer));
    let skip = (pattern.fastmap_accurate && !pattern.can_be_null && pattern.translate.is_none())
        .then_some(&pattern.fastmap);
    loop {
        if from > last { return HorizonSearch::NotFound; }
        let span = if scratch.parity_abandoned { usize::MAX } else { free_span };
        match linear::run_search(pattern, text, from, last, stop, syntax, point, skip, span, scratch.horizon) {
            linear::SearchOutcome::Found(start, regs) => return HorizonSearch::Found(start, regs),
            linear::SearchOutcome::NotFound | linear::SearchOutcome::Quit => return HorizonSearch::NotFound,
            linear::SearchOutcome::Horizon(cand) => return HorizonSearch::HitHorizon(cand),
            linear::SearchOutcome::Defer(candidate) => {
                let mut regs = MatchRegisters::default();
                if re_match_candidate_in(scratch, pattern, text, candidate, stop, syntax, point, &mut regs).is_some() {
                    return HorizonSearch::Found(candidate, regs);
                }
                if scratch.hit_horizon { return HorizonSearch::HitHorizon(candidate); }
                if matcher_overflow_pending() { return HorizonSearch::NotFound; }
                from = candidate + 1;
            }
        }
    }
}

/// Search for a match of the compiled pattern in text.
///
/// Equivalent to GNU's `re_search_2()` operating on a single
/// contiguous string. GNU also exposes the two-string variant
/// `re_match_2(pattern, string1, size1, string2, size2, ...)` which
/// walks the buffer text across the gap boundary
/// (`BEG..GPT` and `GPT..ZV`) without copying — for a 100MB buffer
/// that saves a 100MB allocation per search. Audit finding #17 in
/// `drafts/regex-search-audit.md` flags this as missing in romacs.
///
/// We currently allocate the full buffer text via
/// `Buffer::buffer_substring_range(Buffer::accessible_emacs_byte_range())` at
/// the call site in `regex/mod.rs::re_search_forward_with_posix` and friends, which is
/// correctness-equivalent to GNU's `re_match_2_internal` running
/// over a single string but is O(buffer-size) per search instead of
/// O(match-length). Porting the gap-aware path is a separate
/// optimization (audit Phase D Task 4.1, ~1 day).
///
/// # Arguments
/// * `pattern` - Compiled pattern
/// * `text` - Input text
/// * `start` - Starting search position
/// * `range` - How far to search (positive = forward, negative = backward)
/// * `syntax` - Syntax table lookup
/// * `point` - Buffer point (for `\=`)
///
/// # Returns
/// * `Some((match_start, registers))` if found
/// * `None` if no match
#[expect(
    clippy::inline_always,
    reason = "a plain #[inline] wrapper stayed out of line in romacs-vm's caller and cost every search 19 instructions (callgrind, 2026-11-21)"
)]
#[inline(always)]
pub fn re_search(
    pattern: &CompiledPattern,
    text: &[u8],
    start: usize,
    range: isize,
    syntax: &dyn SyntaxLookup,
    point: usize,
) -> Option<(usize, MatchRegisters)> {
    match re_search_horizon(pattern, text, start, range, syntax, point, false) {
        HorizonSearch::Found(pos, regs) => Some((pos, regs)),
        HorizonSearch::NotFound | HorizonSearch::HitHorizon(_) => None,
    }
}

/// [`re_search`] with an optional tentative right horizon.
#[inline(always)]
pub fn re_search_horizon(
    pattern: &CompiledPattern,
    text: &[u8],
    start: usize,
    range: isize,
    syntax: &dyn SyntaxLookup,
    point: usize,
    horizon: bool,
) -> HorizonSearch {
    if !horizon
        && pattern.required.may_reject()
        && !fastmap_force_disabled()
        && required::rejects(pattern, text, start, range)
    {
        clear_matcher_overflow();
        return HorizonSearch::NotFound;
    }
    search_unchecked(pattern, text, start, range, syntax, point, horizon)
}

#[allow(unused_assignments)]
#[inline(never)]
fn search_unchecked(
    pattern: &CompiledPattern,
    text: &[u8],
    start: usize,
    range: isize,
    syntax: &dyn SyntaxLookup,
    point: usize,
    horizon: bool,
) -> HorizonSearch {
    let text_len = text.len();
    let use_fastmap = pattern.fastmap_accurate && !pattern.can_be_null && !fastmap_force_disabled();
    let translate = pattern.translate.as_ref();
    let first_op = {
        let mut pc = 0;
        while pc < pattern.buffer.len() && pattern.buffer[pc] == RegexOp::NoOp as u8 { pc += 1; }
        pattern.buffer.get(pc).copied()
    };
    let start_anchor = if fastmap_force_disabled() { StartAnchor::None } else { pattern.start_anchor };
    let bol_anchored = first_op == Some(RegexOp::BegLine as u8) || start_anchor == StartAnchor::Line;
    let buf_anchored = first_op == Some(RegexOp::BegBuf as u8) || start_anchor == StartAnchor::Buffer;

    clear_matcher_overflow();
    crate::host::rearm_quit_poll();
    let mut lease = MatchScratchLease::take();
    let scratch: &mut MatchScratch = lease.get();
    scratch.work = 0;
    scratch.parity_abandoned = false;
    scratch.horizon = horizon;
    scratch.hit_horizon = false;
    let linear_ok = range >= 0 && pattern.linear.eligible() && !force_backtrack() && !fastmap_force_disabled() && !buf_anchored;
    let fwd_end = forward_end(start, text_len, range);
    if range >= 0 && horizon && start >= fwd_end {
        scratch.horizon = false;
        return HorizonSearch::HitHorizon(start);
    }
    let fwd_last = if horizon { fwd_end.saturating_sub(1) } else { fwd_end };
    scratch.work_budget = if linear_ok { search_work_budget(fwd_end - start.min(text_len)) } else { u64::MAX };
    if linear_ok && force_linear_search() {
        let out = linear_search_rest(scratch, pattern, text, start, fwd_last, fwd_end, syntax, point);
        scratch.horizon = false;
        return out;
    }
    let mut regs = MatchRegisters::default();
    let dfa_enabled = dfa::filter::dfa_mode() != dfa::filter::DfaMode::Off && !fastmap_force_disabled();
    let mut dfa_cold_pending = dfa_enabled && dfa::filter::cold_path_enabled() && !pattern.dfa.initialized();
    let bwd_stop = if horizon { text_len } else { start };
    let dfa_max_stop = if range >= 0 { fwd_end } else { bwd_stop };
    let mut dfa_lease = if !dfa_enabled || dfa_cold_pending { None } else {
        dfa::filter::DfaLease::acquire(pattern, syntax, dfa_max_stop)
            .map(|l| if horizon { l.with_horizon(dfa_max_stop) } else { l })
    };
    let mut dfa_first_step = dfa_lease.as_ref().is_some_and(|lease| lease.inline_first_step_enabled());
    let mut dfa_cold_heat = dfa::filter::ColdSearchHeat::default();
    macro_rules! try_candidate {
        ($pos:expr, $stop:expr) => {{
            let found = match dfa_lease.as_mut() {
                None => {
                    #[cfg(test)]
                    MATCHER_ENTRY_COUNT.with(|c| c.set(c.get() + 1));
                    re_match_candidate_in(scratch, pattern, text, $pos, $stop, syntax, point, &mut regs)
                }
                Some(lease) => {
                    if dfa_first_step {
                        if lease.try_inline_first_step_skip(pattern, text, $pos, $stop, point) {
                            None
                        } else {
                            lease.candidate::<false>(scratch, pattern, text, $pos, $stop, syntax, point, &mut regs)
                        }
                    } else {
                        lease.candidate::<true>(scratch, pattern, text, $pos, $stop, syntax, point, &mut regs)
                    }
                }
            };
            match found {
                Some(end) => Some((end, std::mem::take(&mut regs))),
                None => {
                    if scratch.hit_horizon {
                        scratch.horizon = false;
                        return HorizonSearch::HitHorizon($pos);
                    }
                    let interrupt = matcher_interrupt();
                    if interrupt != 0 {
                        if interrupt & MATCHER_OVERFLOWED != 0 {
                            scratch.horizon = false;
                            return HorizonSearch::NotFound;
                        }
                        clear_matcher_overflow();
                        let out = linear_search_rest(scratch, pattern, text, $pos + 1, fwd_last, $stop, syntax, point);
                        scratch.horizon = false;
                        return out;
                    }
                    if dfa_cold_pending && $pos < $stop && $pos < text_len {
                        let credit = dfa_cold_heat.failure_credit();
                        if credit != 0 {
                            dfa_lease = dfa::filter::DfaLease::after_cold_failure(pattern, syntax, dfa_max_stop, credit)
                                .map(|l| if horizon { l.with_horizon(dfa_max_stop) } else { l });
                            dfa_first_step = dfa_lease.as_ref().is_some_and(|lease| lease.inline_first_step_enabled());
                            dfa_cold_pending = !pattern.dfa.initialized();
                        }
                    }
                    None
                }
            }
        }};
    }

    let result = 'scan: {
        if range >= 0 {
            let (end, last) = (fwd_end, fwd_last);
            let mut pos = start;
            if buf_anchored {
                if start != 0 { break 'scan HorizonSearch::NotFound; }
                break 'scan match try_candidate!(0, end) {
                    Some(r) => HorizonSearch::Found(0, r.1),
                    None => HorizonSearch::NotFound,
                };
            }
            if bol_anchored {
                loop {
                    if pos > last { break 'scan HorizonSearch::NotFound; }
                    if pos == 0 || text[pos - 1] == b'\n' {
                        let first_ok = !use_fastmap || pos >= text_len || match translate {
                            Some(table) => pattern.fastmap[table.translate_byte(text[pos]) as usize],
                            None => pattern.fastmap[text[pos] as usize],
                        };
                        if first_ok && let Some(result) = try_candidate!(pos, end) {
                            break 'scan HorizonSearch::Found(pos, result.1);
                        }
                    }
                    let search_from = pos.min(text_len);
                    match memchr::memchr(b'\n', &text[search_from..last]) {
                        Some(idx) => pos = search_from + idx + 1,
                        None => break 'scan HorizonSearch::NotFound,
                    }
                }
            }
            let long_span = text_len.saturating_sub(start) >= PREFILTER_MIN_BUILD_SPAN;
            if let Some(lead) = syntax_lead_scan(pattern, use_fastmap, long_span) {
                let mut memo = LeadMemo::new();
                let read_limit = syntax.syntax_read_limit();
                let mut plain_until = 0;
                while pos <= last {
                    if pos < text_len {
                        if pos >= plain_until { plain_until = syntax.plain_syntax_until(pos).min(read_limit); }
                        if pos < plain_until {
                            let hi = plain_until.min(text_len).min(last + 1);
                            let multibyte = pattern.target_multibyte;
                            let admitted = text[pos..hi].iter().position(|&byte| lead.admits(byte, multibyte, &mut memo, syntax));
                            let Some(index) = admitted else { pos = hi; continue; };
                            pos += index;
                        } else if pattern.target_multibyte && (text[pos] & 0xC0) == 0x80 {
                            pos += 1;
                            continue;
                        }
                    }
                    if let Some(result) = try_candidate!(pos, end) {
                        break 'scan HorizonSearch::Found(pos, result.1);
                    }
                    pos += 1;
                }
                break 'scan HorizonSearch::NotFound;
            }
            if use_fastmap {
                let folds_exactly = match translate {
                    None => true,
                    Some(table) => table.ascii_preimage_for_span(end.saturating_sub(start)) == AsciiPreimage::AsciiOnly,
                };
                let prefilter = if !folds_exactly { None } else if long_span { pattern.literal_prefilter() } else { pattern.prefilter.get().and_then(Option::as_ref) };
                if let Some(pref) = prefilter {
                    let off = pref.offset;
                    let tail = if horizon { end.saturating_sub(off.saturating_add(pref.max_len.saturating_sub(1))).max(start) } else { last.saturating_add(1) };
                    let (mut next_lit, scan_end) = (start.saturating_add(off).min(text_len), last.saturating_add(1).min(text_len));
                    while next_lit <= scan_end {
                        let Some(span) = pref.pf.find(text, Span { start: next_lit, end: scan_end }) else { break; };
                        let lit_at = span.start;
                        let cand = lit_at.saturating_sub(off);
                        if cand >= tail { break; }
                        next_lit = lit_at + 1;
                        if cand < start || (pattern.target_multibyte && cand < text_len && (text[cand] & 0xC0) == 0x80) { continue; }
                        if let Some(result) = try_candidate!(cand, end) {
                            break 'scan HorizonSearch::Found(cand, result.1);
                        }
                    }
                    if horizon {
                        for cand in tail..=last {
                            let b = text[cand];
                            if pattern.target_multibyte && (b & 0xC0) == 0x80 { continue; }
                            let ok = match translate {
                                None => pattern.fastmap[b as usize],
                                Some(t) if b < 0x80 => pattern.fastmap[t.translate_byte(b) as usize],
                                Some(_) => true,
                            };
                            if ok && let Some(result) = try_candidate!(cand, end) {
                                break 'scan HorizonSearch::Found(cand, result.1);
                            }
                        }
                    }
                } else {
                    let folded = match translate {
                        Some(table) if folds_exactly => pattern.folded_scan(table, long_span),
                        _ => None,
                    };
                    let sparse = match (translate, folded) {
                        (None, _) => pattern.sparse_ascii_fastmap(),
                        (Some(_), Some(FoldedScan::Sparse(bytes))) => Some(*bytes),
                        (Some(_), _) => None,
                    };
                    if let Some(bytes) = sparse {
                        let hi = if last < text_len { last + 1 } else { text_len };
                        while pos <= last {
                            if pos < text_len {
                                let found = match bytes {
                                    SparseAsciiFastmap::One(b0) => memchr::memchr(b0, &text[pos..hi]),
                                    SparseAsciiFastmap::Two(b0, b1) => memchr::memchr2(b0, b1, &text[pos..hi]),
                                    SparseAsciiFastmap::Three(b0, b1, b2) => memchr::memchr3(b0, b1, b2, &text[pos..hi]),
                                };
                                match found {
                                    Some(idx) => pos += idx,
                                    None => { pos = text_len; if pos > last { break; } }
                                }
                            }
                            if let Some(result) = try_candidate!(pos, end) {
                                break 'scan HorizonSearch::Found(pos, result.1);
                            }
                            pos += 1;
                        }
                    } else if let Some(FoldedScan::Table(accept)) = folded {
                        let accept: &[bool; 256] = accept;
                        let hi = if last < text_len { last + 1 } else { text_len };
                        while pos <= last {
                            if pos < hi {
                                match text[pos..hi].iter().position(|&b| accept[b as usize]) {
                                    Some(idx) => pos += idx,
                                    None => pos = hi,
                                }
                            }
                            if pos > last { break; }
                            if let Some(result) = try_candidate!(pos, end) {
                                break 'scan HorizonSearch::Found(pos, result.1);
                            }
                            pos += 1;
                        }
                    } else if let Some(table) = translate && pattern.target_multibyte {
                        while pos <= last {
                            if pos > text_len { break; }
                            if pos < text_len {
                                let byte = text[pos];
                                if byte < 0x80 {
                                    if !pattern.fastmap_translated[ascii_translated_leading_code(table, byte)] { pos += 1; continue; }
                                } else if (byte & 0xC0) == 0x80 {
                                    pos += 1; continue;
                                } else {
                                    let (lead, len) = multibyte_translated_leading_code(table, text, pos);
                                    if !pattern.fastmap_translated[lead] { pos += len; continue; }
                                }
                            }
                            if let Some(result) = try_candidate!(pos, end) { break 'scan HorizonSearch::Found(pos, result.1); }
                            pos += 1;
                        }
                    } else if let Some(table) = translate {
                        while pos <= last {
                            if pos > text_len { break; }
                            if pos < text_len && !pattern.fastmap[table.translate_byte(text[pos]) as usize] { pos += 1; continue; }
                            if let Some(result) = try_candidate!(pos, end) { break 'scan HorizonSearch::Found(pos, result.1); }
                            pos += 1;
                        }
                    } else {
                        while pos <= last {
                            if pos > text_len { break; }
                            if pattern.target_multibyte && pos < text_len && (text[pos] & 0xC0) == 0x80 { pos += 1; continue; }
                            if pos < text_len && !pattern.fastmap[text[pos] as usize] { pos += 1; continue; }
                            if let Some(result) = try_candidate!(pos, end) { break 'scan HorizonSearch::Found(pos, result.1); }
                            pos += 1;
                        }
                    }
                }
            } else {
                while pos <= last {
                    if pos > text_len { break; }
                    if pattern.target_multibyte && pos < text_len && (text[pos] & 0xC0) == 0x80 { pos += 1; continue; }
                    if let Some(result) = try_candidate!(pos, end) { break 'scan HorizonSearch::Found(pos, result.1); }
                    pos += 1;
                }
            }
        } else {
            let end = start.saturating_sub((-range) as usize);
            if use_fastmap {
                let unfolded;
                let folded = match translate {
                    Some(table) if start <= text_len && table.ascii_preimage_for_span(start - end) == AsciiPreimage::AsciiOnly => {
                        pattern.folded_scan(table, start - end >= PREFILTER_MIN_BUILD_SPAN)
                    }
                    None if start <= text_len => {
                        unfolded = pattern.sparse_ascii_fastmap().map(FoldedScan::Sparse);
                        unfolded.as_ref()
                    }
                    _ => None,
                };
                let literal = if translate.is_none() && start <= text_len {
                    pattern.backward_literal().filter(|f| !horizon || start + f.needle().len() <= text_len)
                } else { None };
                if let Some(finder) = literal {
                    let mut upper = if horizon { start + finder.needle().len() } else { start };
                    loop {
                        let Some(idx) = finder.rfind(&text[end..upper]) else { break 'scan HorizonSearch::NotFound; };
                        let cand = end + idx;
                        if let Some(result) = try_candidate!(cand, bwd_stop) { break 'scan HorizonSearch::Found(cand, result.1); }
                        upper = cand + finder.needle().len() - 1;
                    }
                } else if let Some(scan @ (FoldedScan::Sparse(_) | FoldedScan::Table(_))) = folded {
                    let mut upper = start;
                    if upper == text_len {
                        if let Some(result) = try_candidate!(text_len, bwd_stop) { break 'scan HorizonSearch::Found(text_len, result.1); }
                        if end == text_len { break 'scan HorizonSearch::NotFound; }
                        upper = text_len - 1;
                    }
                    loop {
                        let window = &text[end..=upper];
                        let found = match scan {
                            FoldedScan::Sparse(SparseAsciiFastmap::One(b0)) => memchr::memrchr(*b0, window),
                            FoldedScan::Sparse(SparseAsciiFastmap::Two(b0, b1)) => memchr::memrchr2(*b0, *b1, window),
                            FoldedScan::Sparse(SparseAsciiFastmap::Three(b0, b1, b2)) => memchr::memrchr3(*b0, *b1, *b2, window),
                            FoldedScan::Table(accept) => window.iter().rposition(|&b| accept[b as usize]),
                            FoldedScan::PerChar => unreachable!("excluded by the pattern above"),
                        };
                        let Some(idx) = found else { break 'scan HorizonSearch::NotFound; };
                        let cand = end + idx;
                        if let Some(result) = try_candidate!(cand, bwd_stop) { break 'scan HorizonSearch::Found(cand, result.1); }
                        if cand == end { break 'scan HorizonSearch::NotFound; }
                        upper = cand - 1;
                    }
                } else if let Some(table) = translate && pattern.target_multibyte {
                    for pos in (end..=start).rev() {
                        if pos < text_len {
                            let byte = text[pos];
                            let lead = if byte < 0x80 { ascii_translated_leading_code(table, byte) }
                            else if (byte & 0xC0) == 0x80 { continue; }
                            else { multibyte_translated_leading_code(table, text, pos).0 };
                            if !pattern.fastmap_translated[lead] { continue; }
                        }
                        if let Some(result) = try_candidate!(pos, bwd_stop) { break 'scan HorizonSearch::Found(pos, result.1); }
                    }
                } else if let Some(table) = translate {
                    for pos in (end..=start).rev() {
                        if pattern.target_multibyte && pos < text_len && (text[pos] & 0xC0) == 0x80 { continue; }
                        if pos < text_len && !pattern.fastmap[table.translate_byte(text[pos]) as usize] { continue; }
                        if let Some(result) = try_candidate!(pos, bwd_stop) { break 'scan HorizonSearch::Found(pos, result.1); }
                    }
                } else {
                    for pos in (end..=start).rev() {
                        if pattern.target_multibyte && pos < text_len && (text[pos] & 0xC0) == 0x80 { continue; }
                        if pos < text_len && !pattern.fastmap[text[pos] as usize] { continue; }
                        if let Some(result) = try_candidate!(pos, bwd_stop) { break 'scan HorizonSearch::Found(pos, result.1); }
                    }
                }
            } else {
                for pos in (end..=start).rev() {
                    if pattern.target_multibyte && pos < text_len && (text[pos] & 0xC0) == 0x80 { continue; }
                    if let Some(result) = try_candidate!(pos, bwd_stop) { break 'scan HorizonSearch::Found(pos, result.1); }
                }
            }
        }
        HorizonSearch::NotFound
    };
    scratch.horizon = false;
    if dfa_cold_heat.is_isolated() && matches!(result, HorizonSearch::NotFound) && !crate::host::quit_pending() {
        drop(dfa::filter::DfaLease::after_cold_failure(pattern, syntax, dfa_max_stop, 1));
    }
    result
}

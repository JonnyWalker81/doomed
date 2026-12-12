//! Bounded-horizon regex search and match directly over `romacs_store::Text`
//! chunks, eliminating the duplicate `SearchView`/`GapText` buffer copy.
use crate::regexp::SEARCH_MARGIN;
use romacs_regex::{self as regex, CompiledPattern, HorizonMatch, HorizonSearch, MatchRegisters, SyntaxLookup};
use romacs_store::{Cursor, Slice, Text};
use std::cell::RefCell;
use std::ops::Range;

#[inline]
fn store_slice_bytes(slice: Slice<'_>, multibyte: bool) -> Option<&[u8]> {
    match slice {
        Slice::Utf8(s) => Some(s.as_bytes()),
        Slice::Verbatim(b) => Some(b),
        Slice::Raw(b) if !multibyte => Some(b),
        Slice::Raw(_) => None,
    }
}

/// Borrow the non-expanded chunk holding AT clipped to `low..high`.
#[inline]
pub(crate) fn clipped_chunk<'a>(cur: &mut Cursor<'a>, low: usize, high: usize, at: usize) -> Option<(&'a [u8], usize, usize)> {
    let (raw, start) = cur.internal_bytes_at(at)?;
    let (lo, hi) = (start.max(low), (start + raw.len()).min(high));
    Some((&raw[lo - start..hi - start], lo, hi))
}

/// Visit GNU internal byte segments of RANGE in order; stops early if F returns false.
pub(crate) fn visit_internal(cur: &mut Cursor<'_>, range: Range<usize>, mb: bool, mut f: impl FnMut(&[u8]) -> bool) -> bool {
    match cur.visit_internal_bytes(range.clone(), &mut f) {
        Ok(done) => done,
        Err(at) => {
            let mut tmp = Vec::new();
            for (slice, _) in cur.chunks_in(at..range.end) {
                if let Some(b) = store_slice_bytes(slice, mb) {
                    if !f(b) { return false; }
                } else if let Slice::Raw(b) = slice {
                    tmp.clear();
                    crate::text::append_multibyte_octets(&mut tmp, b);
                    if !f(&tmp) { return false; }
                }
            }
            true
        }
    }
}

/// Snap AT down to a character boundary inside `low..=high`.
pub(crate) fn floor_boundary(text: &Text, cur: &mut Cursor<'_>, low: usize, high: usize, at: usize) -> usize {
    let at = at.clamp(low, high);
    if at == low || at == high || !text.is_multibyte() { return at; }
    if let Some((bytes, start)) = cur.internal_bytes_at(at) {
        let mut p = at;
        while p > low && p > start && (bytes[p - start] & 0xC0) == 0x80 { p -= 1; }
        return p;
    }
    text.byte_of_char(text.char_of_byte(at)).max(low)
}

/// Snap AT up to a character boundary inside `low..=high`.
pub(crate) fn ceil_boundary(text: &Text, cur: &mut Cursor<'_>, low: usize, high: usize, at: usize) -> usize {
    let at = at.clamp(low, high);
    if at == low || at == high || !text.is_multibyte() { return at; }
    if let Some((bytes, start)) = cur.internal_bytes_at(at) {
        let (mut p, end) = (at, (start + bytes.len()).min(high));
        while p < end && (bytes[p - start] & 0xC0) == 0x80 { p += 1; }
        return p;
    }
    let ch = text.char_of_byte(at);
    if text.byte_of_char(ch) == at { at } else { text.byte_of_char(ch + 1).min(high) }
}

fn rebase_regs(mut regs: MatchRegisters, base: usize) -> MatchRegisters {
    for s in &mut regs.start { if *s >= 0 { *s += base as i64; } }
    for e in &mut regs.end { if *e >= 0 { *e += base as i64; } }
    regs
}

#[inline]
fn rel_point(point: usize, ws: usize, we: usize) -> usize {
    if point >= ws && point <= we { point - ws } else { usize::MAX }
}

#[derive(Clone, Copy)]
struct Query<'a> {
    pat: &'a CompiledPattern,
    syntax: &'a dyn SyntaxLookup,
    rebase: &'a dyn Fn(usize),
}

/// Chunked regex search state over one buffer's accessible text `low..high`.
pub(crate) struct ChunkSearch<'a> {
    text: &'a Text,
    low: usize,
    high: usize,
    multibyte: bool,
    point: usize,
    scratch: Vec<u8>,
    pub(crate) overflow: bool,
}

impl<'a> ChunkSearch<'a> {
    pub(crate) fn new(text: &'a Text, low: usize, high: usize, point: usize) -> Self {
        Self { text, low, high, multibyte: text.is_multibyte(), point, scratch: Vec::new(), overflow: false }
    }

    fn check_overflow(&mut self) -> bool {
        if regex::take_matcher_overflow() { self.overflow = true; true } else { false }
    }

    fn floor(&self, cur: &mut Cursor<'a>, at: usize) -> usize {
        floor_boundary(self.text, cur, self.low, self.high, at)
    }

    fn ceil(&self, cur: &mut Cursor<'a>, at: usize) -> usize {
        ceil_boundary(self.text, cur, self.low, self.high, at)
    }

    fn fill_scratch(&mut self, cur: &mut Cursor<'a>, range: Range<usize>) -> &[u8] {
        self.scratch.clear();
        if range.start < range.end {
            self.scratch.reserve(range.end - range.start);
            let out = &mut self.scratch;
            visit_internal(cur, range, self.multibyte, |b| { out.extend_from_slice(b); true });
            crate::text::count_copied(self.scratch.len());
        }
        &self.scratch
    }

    #[inline]
    fn chunk_bytes(&self, cur: &mut Cursor<'a>, at: usize) -> Option<(&'a [u8], usize, usize)> {
        clipped_chunk(cur, self.low, self.high, at)
    }

    fn window_bytes<'b>(&'b mut self, cur: &mut Cursor<'a>, range: Range<usize>) -> &'b [u8] {
        if range.is_empty() { return &[]; }
        if let Some((bytes, ws, we)) = self.chunk_bytes(cur, range.start) && range.start >= ws && range.end <= we {
            return &bytes[range.start - ws..range.end - ws];
        }
        self.fill_scratch(cur, range)
    }

    /// Anchored match (`looking-at` / `re_match`) at `origin` bounded by `stop`.
    pub(crate) fn match_at(&mut self, cur: &mut Cursor<'a>, pat: &CompiledPattern, syntax: &dyn SyntaxLookup,
                           rebase: &dyn Fn(usize), origin: usize, stop: usize) -> Option<(usize, MatchRegisters)> {
        self.match_q(cur, Query { pat, syntax, rebase }, origin, stop)
    }

    fn match_q(&mut self, cur: &mut Cursor<'a>, q: Query<'_>, origin: usize, stop: usize) -> Option<(usize, MatchRegisters)> {
        if origin < stop
            && let Some((bytes, ws, we)) = self.chunk_bytes(cur, origin)
            && (origin == self.low || origin > ws)
        {
            let horizon = we < stop;
            if horizon || stop == self.high || stop + SEARCH_MARGIN <= we {
                (q.rebase)(ws);
                match regex::re_match_horizon(q.pat, bytes, origin - ws, we.min(stop) - ws, q.syntax, rel_point(self.point, ws, we), horizon) {
                    HorizonMatch::Found(end, r) => return Some((ws + end, rebase_regs(r, ws))),
                    HorizonMatch::NotFound => { self.check_overflow(); return None; }
                    HorizonMatch::HitHorizon => {}
                }
            }
        }
        let ws = self.floor(cur, origin.saturating_sub(4));
        let mut span = 32usize;
        loop {
            let target = origin.saturating_add(span).min(stop);
            let horizon = target < stop;
            let we = self.ceil(cur, if horizon { target } else { stop.saturating_add(SEARCH_MARGIN) });
            let pt = rel_point(self.point, ws, we);
            let bytes = self.window_bytes(cur, ws..we);
            (q.rebase)(ws);
            let stop_rel = if horizon { we - ws } else { stop - ws };
            match regex::re_match_horizon(q.pat, bytes, origin - ws, stop_rel, q.syntax, pt, horizon) {
                HorizonMatch::Found(end, r) => return Some((ws + end, rebase_regs(r, ws))),
                HorizonMatch::NotFound => { self.check_overflow(); return None; }
                HorizonMatch::HitHorizon => span = span.saturating_mul(2),
            }
        }
    }

    /// Run `looking-at` or `count.unsigned_abs()` forward/backward searches.
    pub(crate) fn run_repeat(&mut self, pat: &CompiledPattern, syntax: &dyn SyntaxLookup, rebase: &dyn Fn(usize),
                             looking: bool, count: i64, limit: usize, point: &mut usize) -> (Option<MatchRegisters>, bool) {
        let q = Query { pat, syntax, rebase };
        let (mut cur, mut matched) = (self.text.cursor(), None);
        for _ in 0..count.unsigned_abs() {
            self.overflow = false;
            let found = if looking { self.match_q(&mut cur, q, *point, self.high) }
                else if count > 0 { self.search_forward(&mut cur, q, *point, limit) }
                else { self.search_backward(&mut cur, q, *point, limit) };
            let Some((_, regs)) = found.filter(|_| !self.overflow) else { return (matched, true); };
            let end = if count > 0 { regs.end[0] } else { regs.start[0] };
            *point = usize::try_from(end).unwrap_or(*point);
            matched = Some(regs);
        }
        (matched, false)
    }

    /// One forward search from ORIGIN, point there, to LIMIT, on CUR, a
    /// cursor of this search's text kept across searches.
    pub(crate) fn forward_from(&mut self, cur: &mut Cursor<'a>, pat: &CompiledPattern, syntax: &dyn SyntaxLookup,
                               rebase: &dyn Fn(usize), origin: usize, limit: usize) -> Option<MatchRegisters> {
        self.overflow = false;
        self.point = origin;
        self.search_forward(cur, Query { pat, syntax, rebase }, origin, limit).filter(|_| !self.overflow).map(|(_, regs)| regs)
    }

    pub(crate) fn cursor(&self) -> Cursor<'a> {
        self.text.cursor()
    }

    fn search_forward(&mut self, cur: &mut Cursor<'a>, q: Query<'_>, origin: usize, limit: usize) -> Option<(usize, MatchRegisters)> {
        let mut at = origin;
        while at <= limit {
            if at == limit { return self.search_point(cur, q, at); }
            let step = if let Some((bytes, ws, we)) = self.chunk_bytes(cur, at) {
                if at == origin && (origin == self.low || origin > ws) && limit <= we && (limit == self.high || limit + SEARCH_MARGIN <= we) {
                    (q.rebase)(ws);
                    let out = regex::re_search(q.pat, bytes, origin - ws, (limit - origin) as isize, q.syntax, rel_point(self.point, ws, we))
                        .map(|(p, r)| (ws + p, rebase_regs(r, ws)));
                    if out.is_none() { self.check_overflow(); }
                    return out;
                }
                self.step_fwd_chunk(cur, q, bytes, ws, we, at, limit)
            } else {
                self.step_fwd_raw(cur, q, at, limit)
            };
            match step { Ok(found) => return found, Err(next) => at = next }
        }
        None
    }

    fn step_fwd_chunk(&mut self, cur: &mut Cursor<'a>, q: Query<'_>, bytes: &'a [u8], ws: usize, we: usize, at: usize, limit: usize) -> Result<Option<(usize, MatchRegisters)>, usize> {
        if at == ws && at > self.low {
            if !q.pat.fastmap_rejects_first_byte(bytes.first().copied()) {
                if let Some((_, r)) = self.match_q(cur, q, at, limit) { return Ok(Some((at, r))); }
                if self.overflow || regex::host::quit_pending() { return Ok(None); }
            }
            return Err(self.ceil(cur, at + 1));
        }
        let reach = we.min(limit);
        let horizon = we < limit || (limit < self.high && limit + SEARCH_MARGIN > we);
        (q.rebase)(ws);
        match regex::re_search_horizon(q.pat, bytes, at - ws, (reach - at) as isize, q.syntax, rel_point(self.point, ws, we), horizon) {
            HorizonSearch::Found(p, r) => Ok(Some((ws + p, rebase_regs(r, ws)))),
            HorizonSearch::NotFound => if self.check_overflow() || !horizon || regex::host::quit_pending() { Ok(None) } else { Err(reach) },
            HorizonSearch::HitHorizon(rel) => self.resolve_fwd_horizon(cur, q, ws + rel, reach, limit),
        }
    }

    fn step_fwd_raw(&mut self, cur: &mut Cursor<'a>, q: Query<'_>, at: usize, limit: usize) -> Result<Option<(usize, MatchRegisters)>, usize> {
        let target = self.ceil(cur, at.saturating_add(32 * 1024).min(limit));
        let horizon = target < limit;
        let ws = self.floor(cur, at.saturating_sub(SEARCH_MARGIN));
        let we = if horizon { target } else { self.ceil(cur, limit.saturating_add(SEARCH_MARGIN)) };
        let pt = rel_point(self.point, ws, we);
        let bytes = self.window_bytes(cur, ws..we);
        (q.rebase)(ws);
        match regex::re_search_horizon(q.pat, bytes, at - ws, (target - at) as isize, q.syntax, pt, horizon) {
            HorizonSearch::Found(p, r) => Ok(Some((ws + p, rebase_regs(r, ws)))),
            HorizonSearch::NotFound => if self.check_overflow() || !horizon || regex::host::quit_pending() { Ok(None) } else { Err(target) },
            HorizonSearch::HitHorizon(rel) => self.resolve_fwd_horizon(cur, q, ws + rel, target, limit),
        }
    }

    fn search_point(&mut self, cur: &mut Cursor<'a>, q: Query<'_>, at: usize) -> Option<(usize, MatchRegisters)> {
        let (ws, we) = (self.floor(cur, at.saturating_sub(SEARCH_MARGIN)), self.ceil(cur, at.saturating_add(SEARCH_MARGIN)));
        let pt = rel_point(self.point, ws, we);
        let bytes = self.window_bytes(cur, ws..we);
        (q.rebase)(ws);
        let out = regex::re_search(q.pat, bytes, at - ws, 0, q.syntax, pt).map(|(p, r)| (ws + p, rebase_regs(r, ws)));
        if out.is_none() { self.check_overflow(); }
        out
    }

    fn resolve_fwd_horizon(&mut self, cur: &mut Cursor<'a>, q: Query<'_>, cand: usize, reach: usize, limit: usize) -> Result<Option<(usize, MatchRegisters)>, usize> {
        let ws = self.floor(cur, cand.saturating_sub(SEARCH_MARGIN));
        let mut span = reach.saturating_sub(cand).max(64).saturating_mul(2);
        loop {
            let target = self.ceil(cur, cand.saturating_add(span).min(limit));
            let horizon = target < limit;
            let we = if horizon { target } else { self.ceil(cur, limit.saturating_add(SEARCH_MARGIN)) };
            let pt = rel_point(self.point, ws, we);
            let bytes = self.window_bytes(cur, ws..we);
            (q.rebase)(ws);
            match regex::re_search_horizon(q.pat, bytes, cand - ws, (target - cand) as isize, q.syntax, pt, horizon) {
                HorizonSearch::Found(p, r) => return Ok(Some((ws + p, rebase_regs(r, ws)))),
                HorizonSearch::NotFound => return if self.check_overflow() || !horizon || regex::host::quit_pending() { Ok(None) } else { Err(target) },
                HorizonSearch::HitHorizon(rel2) => {
                    let cand2 = ws + rel2;
                    if cand2 > cand { return Err(cand2); }
                    span = span.saturating_mul(2);
                }
            }
        }
    }

    fn search_backward(&mut self, cur: &mut Cursor<'a>, q: Query<'_>, origin: usize, limit: usize) -> Option<(usize, MatchRegisters)> {
        let probe0 = if origin > self.low { origin - 1 } else { self.low };
        if let Some((bytes, ws, we)) = self.chunk_bytes(cur, probe0)
            && limit >= ws && (limit == self.low || limit > ws) && origin <= we && (origin == self.high || origin + SEARCH_MARGIN <= we)
        {
            (q.rebase)(ws);
            let out = regex::re_search(q.pat, bytes, origin - ws, -((origin - limit) as isize), q.syntax, rel_point(self.point, ws, we))
                .map(|(p, r)| (ws + p, rebase_regs(r, ws)));
            if out.is_none() { self.check_overflow(); }
            return out;
        }
        let mut at = if origin > limit && q.pat.fastmap_rejects_first_byte(None) { self.floor(cur, origin - 1) } else { origin };
        let mut hits = 0usize;
        loop {
            let probe = if at > self.low { at - 1 } else { self.low };
            let step = if let Some((bytes, ws, we)) = self.chunk_bytes(cur, probe) {
                self.step_bwd_chunk(cur, q, bytes, ws, we, at, origin, limit, &mut hits)
            } else {
                return self.search_backward_suffix(cur, q, at, origin, limit);
            };
            match step { Ok(found) => return found, Err(next) => at = next }
        }
    }

    fn step_bwd_chunk(&mut self, cur: &mut Cursor<'a>, q: Query<'_>, bytes: &'a [u8], ws: usize, we: usize, at: usize, origin: usize, limit: usize, hits: &mut usize) -> Result<Option<(usize, MatchRegisters)>, usize> {
        let lo = ws.max(limit);
        let interior_lo = if lo == ws && lo > self.low { self.ceil(cur, ws + 1) } else { lo };
        let (sub, horizon) = if we >= origin && at == origin && (origin == self.high || origin + SEARCH_MARGIN <= we) {
            (bytes, false)
        } else if we >= origin {
            (&bytes[..origin - ws], true)
        } else {
            (bytes, true)
        };
        if at >= interior_lo && at <= ws + sub.len() && !sub.is_empty() {
            (q.rebase)(ws);
            let pt = rel_point(self.point, ws, ws + sub.len());
            match regex::re_search_horizon(q.pat, sub, at - ws, -((at - interior_lo) as isize), q.syntax, pt, horizon) {
                HorizonSearch::Found(p, r) => return Ok(Some((ws + p, rebase_regs(r, ws)))),
                HorizonSearch::NotFound => {
                    if self.check_overflow() || regex::host::quit_pending() { return Ok(None); }
                    if interior_lo > lo && !q.pat.fastmap_rejects_first_byte(bytes.first().copied()) {
                        if let Some((_, r)) = self.match_q(cur, q, lo, origin) { return Ok(Some((lo, r))); }
                        if self.overflow || regex::host::quit_pending() { return Ok(None); }
                    }
                    return if lo <= limit { Ok(None) } else { Err(self.floor(cur, lo - 1)) };
                }
                HorizonSearch::HitHorizon(rel) => {
                    let cand = ws + rel;
                    *hits += 1;
                    if *hits > 2 { return Ok(self.search_backward_suffix(cur, q, cand, origin, limit)); }
                    if let Some((_, r)) = self.match_q(cur, q, cand, origin) { return Ok(Some((cand, r))); }
                    if self.overflow || cand <= limit || regex::host::quit_pending() { return Ok(None); }
                    return Err(self.floor(cur, cand - 1));
                }
            }
        }
        let first = (at < origin).then(|| self.text.bytes(at..at + 1).first().copied()).flatten();
        if !q.pat.fastmap_rejects_first_byte(first) {
            if let Some((_, r)) = self.match_q(cur, q, at, origin) { return Ok(Some((at, r))); }
            if self.overflow || regex::host::quit_pending() { return Ok(None); }
        }
        if at <= limit { Ok(None) } else { Err(self.floor(cur, at - 1)) }
    }

    fn search_backward_suffix(&mut self, cur: &mut Cursor<'a>, q: Query<'_>, mut at: usize, origin: usize, limit: usize) -> Option<(usize, MatchRegisters)> {
        let we = self.ceil(cur, origin.saturating_add(SEARCH_MARGIN));
        let mut span = origin.saturating_sub(at).max(64 * 1024);
        loop {
            let lo = self.floor(cur, at.saturating_sub(span).max(limit));
            let ws = self.floor(cur, lo.saturating_sub(SEARCH_MARGIN));
            let (pt, multibyte, stop) = (rel_point(self.point, ws, we), self.multibyte, origin - ws);
            let bytes = self.window_bytes(cur, ws..we);
            (q.rebase)(ws);
            let mut overflowed = false;
            for cand in (lo..=at).rev() {
                let c = cand - ws;
                if multibyte && c < bytes.len() && (bytes[c] & 0xC0) == 0x80 { continue; }
                if let Some((_, r)) = regex::re_match(q.pat, bytes, c, stop, q.syntax, pt) { return Some((cand, rebase_regs(r, ws))); }
                if regex::take_matcher_overflow() { overflowed = true; break; }
                if regex::host::quit_pending() { return None; }
            }
            if overflowed { self.overflow = true; return None; }
            if lo <= limit { return None; }
            at = self.floor(cur, lo - 1);
            span = span.saturating_mul(2);
        }
    }
}

/// Zero-copy `romacs_core::bidi::BidiText` adapter over a `romacs_store::Text`.
pub(crate) struct StoreBidiText<'a> {
    text: &'a Text,
    low: usize,
    high: usize,
    // CELL(Plain)
    cursor: RefCell<Cursor<'a>>,
}

impl<'a> StoreBidiText<'a> {
    pub(crate) fn new(text: &'a Text, low: usize, high: usize) -> Self {
        Self { text, low, high, cursor: RefCell::new(text.cursor()) }
    }
}

impl romacs_core::bidi::BidiText for StoreBidiText<'_> {
    fn len(&self) -> usize { self.high - self.low }
    fn byte_at(&self, at: usize) -> Option<u8> {
        let abs = self.low + at;
        if abs >= self.high { return None; }
        self.cursor.borrow_mut().internal_bytes_at(abs)
            .and_then(|(b, s)| b.get(abs - s).copied())
            .or_else(|| self.text.bytes(abs..abs + 1).first().copied())
    }
    fn floor_boundary(&self, at: usize) -> usize {
        floor_boundary(self.text, &mut self.cursor.borrow_mut(), self.low, self.high, self.low + at) - self.low
    }
    fn char_at(&self, pos: usize) -> Option<(char, usize)> {
        let abs = self.low + pos;
        (abs < self.high).then(|| self.cursor.borrow_mut().char_at(abs)).flatten()
            .map(|(code, w)| (char::from_u32(code).unwrap_or('a'), w))
    }
    fn previous(&self, pos: usize) -> usize {
        if pos == 0 { 0 } else { self.cursor.borrow_mut().char_before(self.low + pos).map_or(0, |(_, w)| pos.saturating_sub(w)) }
    }
    fn line_start(&self, pos: usize) -> usize {
        self.cursor.borrow_mut().newline_before(self.low + pos, self.low).map_or(0, |nl| nl + 1 - self.low)
    }
    fn chars_in(&self, start: usize, end: usize) -> usize {
        if start >= end { 0 } else { self.text.char_of_byte(self.low + end) - self.text.char_of_byte(self.low + start) }
    }
}

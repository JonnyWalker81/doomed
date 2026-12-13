//! Pure layout queries over `TextView` and `WindowCtx` (motion r3).
//!
//! All five query entrypoints (`rows`, `rows_between`, `position_at` /
//! `position_at_xy`, `x_of`, `visible`) reuse `LayoutEngine`'s font and line
//! caches without allocating a `FrameSnapshot` or copying `TextSlice`s.
//! Truncated long lines are read in bounded prefixes so cost follows the
//! window width rather than the line length, bypassing `rows::Cache` when cut
//! before a newline.
use crate::faces::Table;
use crate::line::{LineText, LineView, ViewScratch, ViewSpan};
use crate::rows::drawn;
use crate::window::{self, Kept, WrapGeom};
use crate::wrap::{Ask, Clip, Context, Pointed, Restart, Row as Wrapped, Walk, Walked, settled_cursor};
use crate::{LayoutEngine, Metrics, px};
use romacs_layout_input::{
    Columns, Goal, MotionRows, PlacedPos, PointPlace, Query, Reply, Row, Slice, SpanRows,
    TextView, Visibility, WindowCtx,
};
use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::ControlFlow;
use std::rc::Rc;

/// Decode borrowed `Slice` chunks into contiguous UTF-8 (borrowing when the
/// range is a single `Slice::Utf8`) and record byte offsets of raw/non-Unicode
/// placeholder characters into `raw`.
pub(crate) fn slices_to_text<'a>(slices: &[Slice<'a>], raw: &mut Vec<usize>) -> Cow<'a, str> {
    raw.clear();
    match slices {
        [] => Cow::Borrowed(""),
        [Slice::Utf8(s)] => Cow::Borrowed(s),
        _ => {
            let cap: usize = slices.iter().map(|s| match s {
                Slice::Utf8(s) => s.len(),
                Slice::Raw(b) | Slice::Verbatim(b) => b.len(),
            }).sum();
            let mut out = String::with_capacity(cap);
            for &slice in slices {
                match slice {
                    Slice::Utf8(s) => out.push_str(s),
                    Slice::Raw(bytes) => push_raw(bytes, &mut out, raw),
                    Slice::Verbatim(bytes) => push_verbatim(bytes, &mut out, raw),
                }
            }
            Cow::Owned(out)
        }
    }
}

fn push_raw(bytes: &[u8], out: &mut String, raw: &mut Vec<usize>) {
    for &b in bytes {
        if b >= 0x80 { raw.push(out.len()); }
        out.push(char::from(b));
    }
}

fn push_verbatim(bytes: &[u8], out: &mut String, raw: &mut Vec<usize>) {
    raw.push(out.len());
    match std::str::from_utf8(bytes) {
        Ok(s) => out.push_str(s),
        Err(_) => out.extend(bytes.iter().map(|&b| char::from(b))),
    }
}

fn line_start(view: &dyn TextView, at: usize) -> usize {
    let begv = view.bounds().start;
    view.newline_before(at.max(begv), begv).map_or(begv, |nl| nl + 1)
}

fn place_truncated_left(place: PointPlace, shift: f64) -> bool {
    place.truncated_left && f64::from(place.line_x) - shift < f64::from(place.gutter) - 0.5
}

fn place_truncated_right(place: PointPlace, shift: f64) -> bool {
    place.truncated_right && f64::from(place.line_x) - shift > f64::from(place.x) + 0.5
}

/// Dispatch a `Query` against `engine`, `view`, `ctx`, and `columns`.
pub(crate) fn query(
    engine: &mut LayoutEngine, view: &dyn TextView, ctx: &WindowCtx<'_>, columns: &dyn Columns, q: Query,
) -> Result<Reply, String> {
    let store = &mut engine.store;
    store.rules(ctx.font_selection, ctx.font_alternatives, ctx.fontsets, ctx.no_font);
    store.cache.begin();
    let res = store.kept(columns, |kept| {
        let fast_rows = matches!(q, Query::Rows { .. } | Query::RowsBetween { .. } | Query::StartForRows { .. } | Query::Centre { .. } | Query::JustVisible { .. });
        let mut env = Env::new(ctx, view, kept, fast_rows)?;
        let b = view.bounds();
        match q {
            Query::Rows { from, n, anchor, row_start } => Ok(Reply::Rows(rows(&mut env, view, kept, from.clamp(b.start, b.end), n, anchor, row_start)?)),
            Query::RowsBetween { from, to, y_limit } => {
                let from = from.clamp(b.start, b.end);
                Ok(Reply::RowsBetween(rows_between(&mut env, view, kept, from, to.clamp(from, b.end), y_limit)?))
            }
            Query::PositionAt { row_start, goal } => Ok(Reply::PositionAt(position_at(&mut env, view, kept, row_start.clamp(b.start, b.end), goal)?)),
            Query::PositionAtXy { win_start, x, y } => Ok(Reply::PositionAtXy(hit_xy(&mut env, view, kept, win_start.clamp(b.start, b.end), x, y)?)),
            Query::XOf { pos } => Ok(Reply::XOf(x_of(&mut env, view, kept, pos.clamp(b.start, b.end))?)),
            Query::Visible { start, pos } => Ok(Reply::Visible(visible(&mut env, view, kept, start.clamp(b.start, b.end), pos)?)),
            Query::StartForRows { from, n } => Ok(Reply::Start(start_for_rows(&mut env, view, kept, from.clamp(b.start, b.end), n)?)),
            Query::Centre { pos, row, margin } => Ok(Reply::Centre(centre(&mut env, view, kept, pos.clamp(b.start, b.end), row, margin)?)),
            Query::JustVisible { start, pos, margin, force_start, never_centre } => Ok(Reply::JustVisible(just_visible(
                &mut env, view, kept, start.clamp(b.start, b.end), pos.clamp(b.start, b.end), margin, force_start, never_centre,
            )?)),
        }
    });
    store.cache.finish();
    res
}

/// Precomputed window geometry for one query pass.
struct Env<'a, 'v> {
    ctx: &'a WindowCtx<'a>,
    table: Table<'a>,
    line_view: LineView,
    scratch: ViewScratch,
    slices: Vec<Slice<'v>>,
    metrics0: Metrics,
    geom: WrapGeom,
    point_line: Option<usize>,
    fast_rows: bool,
    /// Per face handle, once asked: whether it lays out as the default.
    plain_faces: Vec<Option<bool>>,
}

impl<'a, 'v> Env<'a, 'v> {
    fn new(ctx: &'a WindowCtx<'a>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>, fast_rows: bool) -> Result<Self, String> {
        if ctx.faces.is_empty() { return Err("missing face".into()); }
        let mut table = Table::new(ctx.faces);
        let default = table.get(0, kept.faces, kept.fonts)?;
        let metrics0 = default.metrics;
        let fast_rows = fast_rows && ctx.vscroll_px == 0 && ctx.line_numbers.is_none() && ctx.wrap_prefixes.is_empty()
            && !default.binds_ascii() && default.boxed().is_none() && metrics0.2 > 0.0;
        let numbers_cell = match ctx.line_numbers {
            Some(numbers) => table.get(numbers.face.0 as usize, kept.faces, kept.fonts)?.metrics.2,
            None => 0.0,
        };
        let geom = WrapGeom::new(
            ctx.width, ctx.wrap, ctx.hscroll, ctx.tab_width,
            [ctx.left_fringe, ctx.right_fringe], ctx.line_glyphs, numbers_cell, &default, kept,
        );
        let point_line = (ctx.hscroll.point_row != ctx.hscroll.rows)
            .then(|| ctx.point_byte.map(|pt| line_start(view, pt)))
            .flatten();
        Ok(Self {
            ctx, table, line_view: LineView::default(), scratch: ViewScratch::default(), slices: Vec::new(),
            metrics0, geom, point_line, fast_rows, plain_faces: Vec::new(),
        })
    }

    fn context(&self, line_start: usize, force_point_shift: bool) -> Context {
        let shift = if force_point_shift || self.point_line == Some(line_start) {
            px::of(self.ctx.hscroll.point_row)
        } else {
            px::of(self.ctx.hscroll.rows)
        };
        self.geom.context(self.ctx.line_numbers, line_start, shift, None)
    }

    fn row_budget(&self, shift: f32) -> usize {
        let cols = ((self.geom.width + shift) / self.metrics0.2.max(1.0)).ceil() as usize;
        cols.saturating_mul(2).max(128)
    }

    /// Read one line starting at `start` (up to `limit`), using bounded prefix
    /// chunking when truncated. `must_reach` forces a truncated prefix to cover
    /// at least that byte (for `x_of`).
    fn read_line(
        &mut self,
        view: &'v dyn TextView,
        kept: &mut Kept<'_, '_>,
        start: usize,
        limit: usize,
        force_point_shift: bool,
        must_reach: Option<usize>,
    ) -> Result<LineHandle, String> {
        let bounds = view.bounds();
        let context = self.context(start, force_point_shift);
        if !self.geom.truncate {
            let nl = view.newline_after(start, limit);
            let end = nl.unwrap_or(limit);
            let whole = nl.is_some() || end == bounds.end;
            let span = ViewSpan { start, end, has_newline: nl.is_some(), line_numbers: self.ctx.line_numbers, wrap_prefixes: self.ctx.wrap_prefixes };
            return self.make_line(view, kept, span, whole, context);
        }
        let mut budget = self.row_budget(context.shift);
        if let Some(reach) = must_reach {
            budget = budget.max(reach.saturating_sub(start).saturating_add(16));
        }
        self.read_truncated_line(view, kept, start, limit, budget, context)
    }

    fn read_truncated_line(
        &mut self,
        view: &'v dyn TextView,
        kept: &mut Kept<'_, '_>,
        start: usize,
        limit: usize,
        mut budget: usize,
        context: Context,
    ) -> Result<LineHandle, String> {
        let bounds = view.bounds();
        loop {
            let probe = if limit.saturating_sub(start) <= budget {
                limit
            } else {
                let cut = view.floor_char_boundary(start.saturating_add(budget));
                if cut <= start { limit } else { cut }
            };
            let nl = view.newline_after(start, probe);
            if nl.is_some() || probe >= limit {
                let end = nl.unwrap_or(limit);
                let whole = nl.is_some() || end == bounds.end;
                let span = ViewSpan { start, end, has_newline: nl.is_some(), line_numbers: self.ctx.line_numbers, wrap_prefixes: self.ctx.wrap_prefixes };
                return self.make_line(view, kept, span, whole, context);
            }
            let span = ViewSpan { start, end: probe, has_newline: false, line_numbers: self.ctx.line_numbers, wrap_prefixes: self.ctx.wrap_prefixes };
            let text = self.line_view.read_from_view(view, span, &mut self.scratch, &mut self.slices, &mut self.table, kept)?;
            let line = Rc::new(self.line_view.own(&text));
            let rise = (self.metrics0.0, self.metrics0.1);
            let (row, next, _) = wrap_loose(&line, &context, &Restart::start(rise), None, None, kept);
            if row.truncated {
                return Ok(LineHandle {
                    start, end: probe, has_newline: false, cut_short: true,
                    kind: LineKind::Direct { line, context, rows: RefCell::new(vec![(row, next)]) },
                });
            }
            budget = budget.saturating_mul(2);
        }
    }

    #[expect(clippy::cast_precision_loss, reason = "line length in fast ASCII path is <= 256")]
    fn try_fast_ascii(&mut self, view: &'v dyn TextView, span: ViewSpan<'_>, context: &Context) -> Option<Wrapped> {
        let len = span.end - span.start;
        let cell = self.metrics0.2;
        let bound = context.last_x.min(self.geom.width);
        if !self.fast_rows || context.shift != 0.0 || len > 256 || context.x0 + (len as f32) * cell >= bound {
            return None;
        }
        let range = span.start..span.end;
        self.scratch.runs.clear();
        view.face_runs(range.clone(), &mut self.scratch.runs);
        // A face that asks for the default's font lays out as no face.
        let (faces, plain) = (self.ctx.faces, &mut self.plain_faces);
        if !self.scratch.runs.is_empty() && !self.scratch.runs.iter().all(|run| {
            let at = run.face.0 as usize;
            if plain.len() <= at { plain.resize(at + 1, None); }
            *plain[at].get_or_insert_with(|| faces.get(at).is_some_and(|face| face.lays_out_as(&faces[0])))
        }) { return None; }
        self.scratch.stretches.clear();
        view.stretches(range.clone(), &mut self.scratch.stretches);
        if !self.scratch.stretches.is_empty() { return None; }
        self.scratch.images.clear();
        view.images(range.clone(), &mut self.scratch.images);
        if !self.scratch.images.is_empty() { return None; }
        self.scratch.flips.clear();
        view.wrap_flips(range.clone(), &mut self.scratch.flips);
        if !self.scratch.flips.is_empty() { return None; }
        self.slices.clear();
        view.slices(range, &mut self.slices);
        if !self.slices.iter().all(|s| matches!(s, Slice::Utf8(t) if t.bytes().all(|b| (0x20..=0x7E).contains(&b)))) {
            return None;
        }
        let (ascent, height) = (self.metrics0.0, self.metrics0.1);
        Some(Wrapped {
            restart: Restart::start((ascent, height)), end: len, horizon: usize::MAX,
            raw_height: height, height, settled: None, continued: false, truncated: false,
            mixed: false, pen: context.x0 + (len as f32) * cell, x0: context.x0, ops: None,
        })
    }

    fn make_line(
        &mut self,
        view: &'v dyn TextView,
        kept: &mut Kept<'_, '_>,
        span: ViewSpan<'_>,
        whole: bool,
        context: Context,
    ) -> Result<LineHandle, String> {
        if let Some(row) = self.try_fast_ascii(view, span, &context) {
            return Ok(LineHandle {
                start: span.start, end: span.end, has_newline: span.has_newline, cut_short: false,
                kind: LineKind::Fast { row, context },
            });
        }
        let text = self.line_view.read_from_view(view, span, &mut self.scratch, &mut self.slices, &mut self.table, kept)?;
        let kind = if whole {
            let key = kept.cache.key(&self.line_view, &text, self.ctx.window_id);
            let layout = kept.cache.layout(key, &context);
            LineKind::Cached { key, layout, context }
        } else {
            LineKind::Direct { line: Rc::new(self.line_view.own(&text)), context, rows: RefCell::default() }
        };
        Ok(LineHandle { start: span.start, end: span.end, has_newline: span.has_newline, cut_short: false, kind })
    }
}

enum LineKind {
    Cached { key: u64, layout: usize, context: Context },
    /// A line read short of its end, not cached: the rows wrapped so far,
    /// each with the restart of the row after it.
    Direct { line: Rc<LineText>, context: Context, rows: RefCell<Vec<(Wrapped, Option<Restart>)>> },
    Fast { row: Wrapped, context: Context },
}

/// One laid-out line (either cached in `rows::Cache`, direct, or single-row plain ASCII).
struct LineHandle {
    start: usize,
    end: usize,
    has_newline: bool,
    cut_short: bool,
    kind: LineKind,
}

impl LineHandle {
    fn context(&self) -> &Context {
        match &self.kind {
            LineKind::Cached { context, .. } | LineKind::Direct { context, .. } | LineKind::Fast { context, .. } => context,
        }
    }

    fn line(&self, kept: &Kept<'_, '_>) -> Rc<LineText> {
        match &self.kind {
            LineKind::Cached { key, .. } => kept.cache.line(*key),
            LineKind::Direct { line, .. } => line.clone(),
            LineKind::Fast { .. } => unreachable!("fast ASCII rows are only built for row-only queries"),
        }
    }

    fn next_line_start(&self, view: &dyn TextView, limit: usize) -> Option<usize> {
        if self.has_newline { return Some(self.end + 1); }
        if !self.cut_short { return None; }
        view.newline_after(self.end, limit).map(|nl| nl + 1)
    }

    fn row(&self, index: usize, kept: &mut Kept<'_, '_>) -> Option<Wrapped> {
        match &self.kind {
            LineKind::Cached { key, layout, .. } => kept.cache.row(*key, *layout, index, false, kept.faces, kept.fonts),
            LineKind::Direct { line, context, rows } => direct_row(line, context, index, &mut rows.borrow_mut(), kept),
            LineKind::Fast { row, .. } => (index == 0).then(|| row.clone()),
        }
    }

    /// The index of its row that holds byte AT of it, the last to start at
    /// or before it: a cached line's found by a search of its rows, not a
    /// walk to it.
    fn row_holding(&self, at: usize, kept: &mut Kept<'_, '_>) -> usize {
        if let LineKind::Cached { key, layout, .. } = &self.kind { return kept.cache.locate(*key, *layout, at, kept.faces, kept.fonts); }
        let mut index = 0;
        while self.row(index + 1, kept).is_some_and(|row| row.restart.at <= at) { index += 1; }
        index
    }

    /// The index of its row that starts at byte AT of it, when one does.
    fn row_starting(&self, at: usize, kept: &mut Kept<'_, '_>) -> Option<usize> {
        let index = self.row_holding(at, kept);
        self.row(index, kept).filter(|row| row.restart.at == at).map(|_| index)
    }

    fn all_rows(&self, kept: &mut Kept<'_, '_>) -> Vec<Wrapped> {
        let mut out = Vec::new();
        let mut i = 0;
        while let Some(row) = self.row(i, kept) {
            let cont = row.continued;
            out.push(row);
            if !cont { break; }
            i += 1;
        }
        out
    }

    fn probe(&self, restart: &Restart, point: usize, clip: Option<Clip>, kept: &mut Kept<'_, '_>) -> (Wrapped, Option<Pointed>) {
        let line = self.line(kept);
        let (row, _, pointed) = wrap_loose(&line, self.context(), restart, Some(point), clip, kept);
        (row, pointed)
    }

    fn goal(&self, row: &Wrapped, goal: Goal, kept: &mut Kept<'_, '_>) -> usize {
        let line = self.line(kept);
        let mut walk = Walk { line: &line, context: self.context(), faces: kept.faces, fonts: kept.fonts.reborrow() };
        match walk.row(&walk.standing(&row.restart, false), &row.restart, Ask { goal: Some(goal), ..Ask::default() }) {
            Walked::At(standing) => standing.at,
            Walked::Row { .. } if row.continued && row.end > row.restart.at => {
                walk.line.text[..row.end].char_indices().next_back().map_or(row.restart.at, |(at, _)| at)
            }
            Walked::Row { .. } => row.end,
        }
    }
}

/// Row TARGET of a direct line, wrapped on from the last of ROWS (those
/// wrapped so far, which it extends): a walk down the line wraps each once.
fn direct_row(line: &LineText, context: &Context, target: usize, rows: &mut Vec<(Wrapped, Option<Restart>)>, kept: &mut Kept<'_, '_>) -> Option<Wrapped> {
    while rows.len() <= target {
        let restart = match rows.last() {
            None => Restart::start((line.faces[0].metrics.0, line.faces[0].metrics.1)),
            Some((_, next)) => (*next)?,
        };
        let (row, next, _) = wrap_loose(line, context, &restart, None, None, kept);
        rows.push((row, next));
    }
    rows.get(target).map(|(row, _)| row.clone())
}

fn wrap_loose(
    line: &LineText,
    context: &Context,
    restart: &Restart,
    point: Option<usize>,
    clip: Option<Clip>,
    kept: &mut Kept<'_, '_>,
) -> (Wrapped, Option<Restart>, Option<Pointed>) {
    let mut walk = Walk { line, context, faces: kept.faces, fonts: kept.fonts.reborrow() };
    let standing = walk.standing(restart, false);
    if clip.is_none()
        && let Walked::Row { row, next, point, unsettled: false, .. } = walk.row(&standing, restart, Ask { point, ..Ask::default() })
    {
        return (row, next, point);
    }
    let (row, next, point, _) = drawn(&mut walk, &standing, restart, &Ask { clip, point, ..Ask::default() });
    (row, next, point)
}

fn rows<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    from: usize, n: i64, anchor: Option<usize>, row_start: bool,
) -> Result<MotionRows, String> {
    if env.ctx.width == 0 { return Ok(MotionRows { pos: from, moved: 0, height: env.metrics0.1, next: None }); }
    let line = if row_start { from } else { line_start(view, from) };
    let eff_anchor = anchor.filter(|&a| !row_start && a > line && a <= from).unwrap_or(line);
    if n >= 0 { rows_down(env, view, kept, eff_anchor, from, n) } else { rows_up(env, view, kept, line, eff_anchor, from, n) }
}

fn rows_down<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    start: usize, from: usize, n: i64,
) -> Result<MotionRows, String> {
    let zv = view.bounds().end;
    let (mut cur, mut past_from, mut last_le, mut moved, mut last_h) = (start, false, (from, env.metrics0.1), 0i64, env.metrics0.1);
    let row_next = |h: &LineHandle, r: &Wrapped| if r.continued { Some(h.start + r.end) } else { h.next_line_start(view, zv) };
    loop {
        let handle = env.read_line(view, kept, cur, zv, false, None)?;
        let mut i = 0;
        while let Some(row) = handle.row(i, kept) {
            let rstart = handle.start + row.restart.at;
            last_h = row.height;
            if past_from {
                moved += 1;
                if moved == n { return Ok(MotionRows { pos: rstart, moved, height: row.height, next: row_next(&handle, &row) }); }
            } else if rstart <= from {
                last_le = (rstart, row.height);
            } else {
                past_from = true;
                if n == 0 { return Ok(MotionRows { pos: last_le.0, moved: 0, height: last_le.1, next: Some(rstart) }); }
                moved += 1;
                if moved == n { return Ok(MotionRows { pos: rstart, moved, height: row.height, next: row_next(&handle, &row) }); }
            }
            if !row.continued { break; }
            i += 1;
        }
        if !past_from && n == 0 {
            return Ok(MotionRows { pos: last_le.0, moved: 0, height: last_le.1, next: handle.next_line_start(view, zv) });
        }
        past_from = true;
        if let Some(next) = handle.next_line_start(view, zv) { cur = next; } else {
            return Ok(MotionRows { pos: zv, moved, height: last_h, next: None });
        }
    }
}

fn rows_up<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    line: usize, anchor: usize, from: usize, n: i64,
) -> Result<MotionRows, String> {
    let bounds = view.bounds();
    let want = usize::try_from(n.unsigned_abs()).unwrap_or(usize::MAX);
    if anchor > line {
        let (at, (pos, height)) = row_above(env, view, kept, anchor, from, want)?;
        if at >= want { return Ok(MotionRows { pos, moved: n, height, next: None }); }
    }
    let (mut left, mut taken, mut top) = if from == line && line > bounds.start {
        (want, 0usize, (line, env.metrics0.1))
    } else {
        let (at, row) = row_above(env, view, kept, line, from, want)?;
        if at >= want { return Ok(MotionRows { pos: row.0, moved: n, height: row.1, next: None }); }
        (want - at, at, row)
    };
    let mut cur_line = line;
    while left > 0 && cur_line > bounds.start {
        let prev_start = line_start(view, cur_line - 1);
        let handle = env.read_line(view, kept, prev_start, cur_line, false, None)?;
        if let LineKind::Fast { ref row, .. } = handle.kind {
            if left == 1 { return Ok(MotionRows { pos: handle.start, moved: n, height: row.height, next: None }); }
            (left, taken, top) = (left - 1, taken + 1, (handle.start, row.height));
        } else {
            let prev = handle.all_rows(kept);
            let k = prev.len();
            if k >= left {
                let row = &prev[k - left];
                return Ok(MotionRows { pos: handle.start + row.restart.at, moved: n, height: row.height, next: None });
            }
            (left, taken, top) = (left - k, taken + k, (handle.start + prev[0].restart.at, prev[0].height));
        }
        cur_line = prev_start;
    }
    Ok(MotionRows { pos: top.0, moved: -i64::try_from(taken).unwrap_or(i64::MAX), height: top.1, next: None })
}

/// In the line read from START, the index of the row holding FROM and
/// the start and height of the row WANT rows above it, or of its first
/// row when it has fewer: both found by a search of its rows.
fn row_above<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>, start: usize, from: usize, want: usize,
) -> Result<(usize, (usize, f32)), String> {
    let handle = env.read_line(view, kept, start, view.bounds().end, false, None)?;
    let at = handle.row_holding(from.saturating_sub(handle.start), kept);
    let row = handle.row(at.saturating_sub(want), kept);
    Ok((at, row.map_or((handle.start, env.metrics0.1), |row| (handle.start + row.restart.at, row.height))))
}

fn rows_between<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    from: usize, to: usize, y_limit: Option<f32>,
) -> Result<SpanRows, String> {
    if env.ctx.width == 0 || y_limit.is_some_and(|lim| lim <= 0.0) {
        return Ok(SpanRows { rows: vec![], widest: 0.0, height: 0.0, end: from });
    }
    let mut rows = Vec::new();
    let (mut y, mut widest, mut cur, mut end_byte) = (0.0f32, 0.0f32, from, from);
    loop {
        if y_limit.is_some_and(|lim| y >= lim) { break; }
        let handle = env.read_line(view, kept, cur, to, false, None)?;
        let mut i = 0;
        let mut stopped = false;
        let mut next_line: Option<Option<usize>> = None;
        while let Some(row) = handle.row(i, kept) {
            if y_limit.is_some_and(|lim| y >= lim) { stopped = true; break; }
            let rstart = handle.start + row.restart.at;
            widest = widest.max(row.pen);
            rows.push(Row { start: rstart, y, height: row.height });
            y += row.height;
            if row.continued {
                end_byte = handle.start + row.end;
                i += 1;
            } else {
                end_byte = next_line.get_or_insert_with(|| handle.next_line_start(view, to)).unwrap_or(to);
                break;
            }
        }
        if stopped { break; }
        match next_line.unwrap_or_else(|| handle.next_line_start(view, to)) {
            Some(next) if next < to => cur = next,
            Some(next) => {
                // Trailing empty row at `to` after a final newline.
                if y_limit.is_none_or(|lim| y < lim) {
                    widest = widest.max(window::gutter(env.ctx.line_numbers, env.geom.numbers_cell, next).0);
                    rows.push(Row { start: next, y, height: env.metrics0.1 });
                    y += env.metrics0.1;
                }
                end_byte = next;
                break;
            }
            None => { end_byte = to; break; }
        }
    }
    Ok(SpanRows { rows, widest, height: y, end: end_byte })
}

fn position_at<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    start: usize, goal: Goal,
) -> Result<usize, String> {
    if env.ctx.width == 0 { return Ok(start); }
    // A row that continues a line shows its wrap prefix first, which the
    // line read from START, laid out as a line of its own, does not.
    let goal = match goal {
        Goal::Text(x) if line_start(view, start) != start => {
            let prefixes = env.ctx.wrap_prefixes;
            let columns = prefixes.partition_point(|prefix| prefix.0 <= line_start(view, start)).checked_sub(1).map_or(0, |at| prefixes[at].1);
            Goal::Text(x - f32::from(columns) * env.metrics0.2)
        }
        goal => goal,
    };
    let handle = env.read_line(view, kept, start, view.bounds().end, false, None)?;
    Ok(handle.row(0, kept).map_or(start, |row| handle.start + handle.goal(&row, goal, kept)))
}

fn x_of<'v>(env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>, pos: usize) -> Result<PointPlace, String> {
    if env.ctx.width == 0 { return Ok(PointPlace::default()); }
    let start = line_start(view, pos);
    let handle = env.read_line(view, kept, start, view.bounds().end, true, Some(pos))?;
    let local = pos - handle.start;
    let mut i = 0;
    while let Some(row) = handle.row(i, kept) {
        if row.restart.at <= local && (local < row.end || !row.continued) {
            return Ok(handle.probe(&row.restart, local, None, kept).1.map_or_else(PointPlace::default, |p| p.place));
        }
        if !row.continued { break; }
        i += 1;
    }
    Ok(PointPlace::default())
}

/// One visible row emitted while walking a window from its start.
struct VisRow {
    row: Wrapped,
    y: f32,
    vpos: usize,
}

fn first_line_rows<'v>(
    env: &mut Env<'_, 'v>,
    view: &'v dyn TextView,
    kept: &mut Kept<'_, '_>,
    start: usize,
) -> Result<(LineHandle, usize), String> {
    let zv = view.bounds().end;
    if env.geom.truncate {
        let on_pt = env.point_line.is_some_and(|pl| pl == start || (pl < start && line_start(view, start) == pl));
        return Ok((env.read_line(view, kept, start, zv, on_pt, None)?, 0));
    }
    let line = line_start(view, start);
    if start == line {
        return Ok((env.read_line(view, kept, start, zv, false, None)?, 0));
    }
    let handle = env.read_line(view, kept, line, zv, false, None)?;
    if let Some(i) = handle.row_starting(start - line, kept) { return Ok((handle, i)); }
    Ok((env.read_line(view, kept, start, zv, false, None)?, 0))
}

/// Walk visible window rows from `start`, invoking `visit` on each row until
/// it returns `ControlFlow::Break(result)` or the window/text ends.
fn walk_window_rows<'v, T>(
    env: &mut Env<'_, 'v>,
    view: &'v dyn TextView,
    kept: &mut Kept<'_, '_>,
    start: usize,
    mut visit: impl FnMut(&LineHandle, VisRow, &mut dyn FnMut() -> Option<usize>, &mut Kept<'_, '_>) -> ControlFlow<T>,
) -> Result<Option<T>, String> {
    let zv = view.bounds().end;
    let body = env.ctx.body_height;
    let mut y = -px::of(env.ctx.vscroll_px);
    let mut vpos = 0usize;
    let (mut handle, mut first_idx) = first_line_rows(env, view, kept, start)?;
    loop {
        let mut next_line: Option<Option<usize>> = None;
        let mut i = first_idx;
        first_idx = 0;
        while let Some(row) = handle.row(i, kept) {
            if y >= body { return Ok(None); }
            let row = if y < 0.0 { handle.probe(&row.restart, 0, Some(Clip { y, body }), kept).0 } else { row };
            let row_h = row.height;
            let continued = row.continued;
            let mut get_next = || *next_line.get_or_insert_with(|| handle.next_line_start(view, zv));
            if let ControlFlow::Break(done) = visit(&handle, VisRow { row, y, vpos }, &mut get_next, kept) {
                return Ok(Some(done));
            }
            y += row_h;
            vpos += 1;
            if y >= body { return Ok(None); }
            if !continued { break; }
            i += 1;
        }
        let Some(next) = next_line.unwrap_or_else(|| handle.next_line_start(view, zv)) else { return Ok(None) };
        handle = env.read_line(view, kept, next, zv, false, None)?;
    }
}

fn row_contains(
    handle: &LineHandle,
    row: &Wrapped,
    target: usize,
    next_line: &mut dyn FnMut() -> Option<usize>,
    zv: usize,
) -> bool {
    let rstart = handle.start + row.restart.at;
    rstart <= target && if row.continued {
        target < handle.start + row.end
    } else if target <= handle.end {
        true
    } else if handle.cut_short {
        next_line().map_or(target <= zv, |next| target < next)
    } else {
        false
    }
}

fn visible<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    start: usize, pos: Option<usize>,
) -> Result<Option<PlacedPos>, String> {
    if env.ctx.width == 0 || pos.is_some_and(|p| p < start) { return Ok(None); }
    let zv = view.bounds().end;
    let body = env.ctx.body_height;
    let mut last_vis: Option<(usize, usize, f32, f32)> = None;
    let found = walk_window_rows(env, view, kept, start, |handle, vis, next_line, kept| {
        let rstart = handle.start + vis.row.restart.at;
        last_vis = Some((vis.vpos, rstart, vis.y, vis.row.height));
        let Some(target) = pos else { return ControlFlow::Continue(()) };
        if row_contains(handle, &vis.row, target, next_line, zv) {
            return ControlFlow::Break(place_on_row(handle, &vis, target, body, kept));
        }
        ControlFlow::Continue(())
    })?;
    if pos.is_some() { return Ok(found); }
    Ok(last_vis.map(|(vpos, row_start, row_y, row_height)| PlacedPos {
        byte: row_start, row_start, row_y, row_height, vpos,
        rect: [0.0, row_y, 0.0, row_height], text_x: 0.0, left_hidden: false, right_hidden: false,
    }))
}

fn hit_xy<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    start: usize, click_x: f32, click_y: f32,
) -> Result<Option<PlacedPos>, String> {
    if env.ctx.width == 0 { return Ok(None); }
    let body = env.ctx.body_height;
    walk_window_rows(env, view, kept, start, |handle, vis, next_line, kept| {
        let row_bottom = vis.y + vis.row.height;
        let wins = row_bottom > click_y || row_bottom >= body || (!vis.row.continued && next_line().is_none());
        if !wins { return ControlFlow::Continue(()); }
        let shift = handle.context().shift;
        let hit = handle.start + handle.goal(&vis.row, Goal::Window(click_x + shift), kept);
        ControlFlow::Break(place_on_row(handle, &vis, hit, body, kept))
    })
}

fn place_on_row(
    handle: &LineHandle,
    vis: &VisRow,
    target: usize,
    body: f32,
    kept: &mut Kept<'_, '_>,
) -> PlacedPos {
    let row_start = handle.start + vis.row.restart.at;
    let cut_past = handle.cut_short && target > handle.end;
    let probe_local = if cut_past { handle.end - handle.start } else { target - handle.start };
    let clip = (vis.y < 0.0).then_some(Clip { y: vis.y, body });
    let (probed_row, pointed) = handle.probe(&vis.row.restart, probe_local, clip, kept);
    let shift = f64::from(handle.context().shift);
    let (mut rect, text_x, left_hidden, right_hidden) = match pointed {
        Some(p) => {
            let (dy, h) = probed_row.settled.map_or((0.0, p.rect.2), |ascent| settled_cursor(p.rect, ascent, probed_row.height));
            let left = place_truncated_left(p.place, shift);
            let right = cut_past || place_truncated_right(p.place, shift);
            let rx = if left { (f64::from(p.place.line_x) - shift) as f32 } else { p.rect.0 };
            let tx = (p.place.line_x - vis.row.restart.continued - p.place.gutter).max(0.0);
            ([rx, vis.y + dy, p.rect.1, h], tx, left, right)
        }
        None => ([0.0, vis.y, 0.0, probed_row.height], 0.0, false, cut_past),
    };
    if cut_past { rect[0] = rect[0].max(0.0); }
    PlacedPos {
        byte: target, row_start, row_y: vis.y, row_height: probed_row.height,
        vpos: vis.vpos, rect, text_x, left_hidden, right_hidden,
    }
}

fn start_for_rows<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    from: usize, n: i64,
) -> Result<usize, String> {
    Ok(rows(env, view, kept, from, n, None, false)?.pos)
}

/// Walk screen rows backwards from `pos`'s row while `can_add(above_px, prev_h, count, pos_h)` holds.
fn rows_above_while<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    pos: usize, mut can_add: impl FnMut(f32, f32, usize, f32) -> bool,
) -> Result<(usize, f32), String> {
    let (begv, zv) = (view.bounds().start, view.bounds().end);
    let line = line_start(view, pos);
    let handle = env.read_line(view, kept, line, zv, false, None)?;
    let (mut top, p_h, mut above, mut count) = if let LineKind::Fast { ref row, .. } = handle.kind {
        (handle.start, row.height, 0.0f32, 0usize)
    } else {
        // POS's row, and the rows above it read back from it while they fit.
        let at = handle.row_holding(pos.saturating_sub(handle.start), kept);
        let (mut top, p_h) = handle.row(at, kept).map_or((handle.start, env.metrics0.1), |row| (handle.start + row.restart.at, row.height));
        let (mut above, mut count) = (0.0f32, 0usize);
        for row in (0..at).rev().filter_map(|i| handle.row(i, kept)) {
            if !can_add(above, row.height, count, p_h) { return Ok((top, p_h)); }
            (top, above, count) = (handle.start + row.restart.at, above + row.height, count + 1);
        }
        (top, p_h, above, count)
    };
    let mut cur_line = line;
    while cur_line > begv && can_add(above, 0.001, count, p_h) {
        let prev_start = line_start(view, cur_line - 1);
        let handle = env.read_line(view, kept, prev_start, cur_line, false, None)?;
        if let LineKind::Fast { ref row, .. } = handle.kind {
            if !can_add(above, row.height, count, p_h) { return Ok((top, p_h)); }
            (top, above, count) = (handle.start, above + row.height, count + 1);
        } else {
            for row in handle.all_rows(kept).iter().rev() {
                if !can_add(above, row.height, count, p_h) { return Ok((top, p_h)); }
                (top, above, count) = (handle.start + row.restart.at, above + row.height, count + 1);
            }
        }
        cur_line = prev_start;
    }
    Ok((top, p_h))
}

#[expect(clippy::cast_precision_loss, reason = "window row counts fit in f32")]
fn rows_below_height<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    pos: usize, lines: usize,
) -> Result<f32, String> {
    let zv = view.bounds().end;
    let line_h = env.metrics0.1.max(1.0);
    let mut cur = line_start(view, pos);
    let (mut found, mut taken, mut total) = (false, 0usize, 0.0f32);
    while taken < lines {
        let handle = env.read_line(view, kept, cur, zv, false, None)?;
        let mut i = 0;
        while let Some(row) = handle.row(i, kept) {
            let rstart = handle.start + row.restart.at;
            if (found || !row.continued || pos < handle.start + row.end) && (found || rstart <= pos) {
                found = true;
                total += row.height;
                taken += 1;
                if taken == lines { return Ok(total); }
            }
            if !row.continued { break; }
            i += 1;
        }
        let Some(next) = handle.next_line_start(view, zv) else { break };
        cur = next;
    }
    Ok(total + (lines - taken) as f32 * line_h)
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "window row counts are small non-negative integers")]
fn centre<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    pos: usize, row: Option<i64>, margin: f32,
) -> Result<Option<usize>, String> {
    let body = env.ctx.body_height;
    if env.ctx.width == 0 || body <= 0.0 { return Ok(Some(pos)); }
    let line_h = env.metrics0.1.max(1.0);
    let body_rows = (body / line_h).floor() as i64;
    let margin = margin.clamp(0.0, (body / 4.0).max(0.0));
    let margin_rows = (margin / line_h).floor() as i64;
    match row {
        None => Ok(Some(centre_middle(env, view, kept, pos, body)?)),
        Some(k) if k >= 0 => {
            let want = k.clamp(margin_rows, (body_rows - margin_rows - 1).max(margin_rows)) as usize;
            let (top, _) = rows_above_while(env, view, kept, pos, |above, h, count, p_h| {
                count < want && above + h + p_h <= body
            })?;
            Ok(Some(top))
        }
        Some(k) => {
            let lines = k.saturating_neg().clamp(margin_rows + 1, (body_rows - margin_rows).max(margin_rows + 1)) as usize;
            let target = body - rows_below_height(env, view, kept, pos, lines)?;
            if target <= 0.0 { return Ok(None); }
            let (top, _) = rows_above_while(env, view, kept, pos, |above, h, _, _| above + h <= target)?;
            Ok(Some(top))
        }
    }
}

fn centre_middle<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    pos: usize, body: f32,
) -> Result<usize, String> {
    let (top, _) = rows_above_while(env, view, kept, pos, |above, h, _, p_h| {
        body / 2.0 - above > h * (2.0 / 3.0) && above + h + p_h <= body
    })?;
    Ok(top)
}

fn just_visible_start<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    pos: usize, body: f32, margin: f32, at_top: bool,
) -> Result<usize, String> {
    Ok(rows_above_while(env, view, kept, pos, |above, h, _, p_h| {
        if p_h > body { return false; }
        let eff = margin.min(((body - p_h) / 2.0).max(0.0));
        above + h + p_h <= body - eff && (!at_top || above < eff)
    })?.0)
}

fn row_margin_fit(y: f32, h: f32, body: f32, margin: f32, at_bob: bool) -> (bool, bool) {
    if h > body { let shown = y < body && y + h > 0.0; return (shown, shown); }
    let eff = margin.min(((body - h) / 2.0).max(0.0));
    (if at_bob { y >= 0.0 } else { y >= eff }, y + h <= body - eff)
}

fn within_height<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    from: usize, target: usize, rem: f32, include_target: bool,
) -> Result<bool, String> {
    if rem < 0.0 { return Ok(false); }
    let (start, to) = if include_target {
        let zv = view.bounds().end;
        (from, view.newline_after(target, zv).map_or(zv, |nl| nl + 1))
    } else {
        (rows(env, view, kept, from, 0, None, false)?.pos, target)
    };
    let span = rows_between(env, view, kept, start, to, Some(rem + 0.5))?;
    let dist: f32 = span.rows.iter()
        .take_while(|r| if include_target { r.start <= target } else { r.start < target })
        .map(|r| r.height).sum();
    Ok(dist <= rem)
}

#[derive(Default)]
struct ScreenScan {
    hit: Option<(bool, bool)>,
    hit_full: bool,
    edges: [(Option<usize>, Option<usize>); 3],
    end_after: Option<usize>,
    last_bottom: f32,
}

fn scan_screen<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    start: usize, pos: usize, margin: f32, force_start: bool,
) -> Result<ScreenScan, String> {
    let (zv, body, at_bob) = (view.bounds().end, env.ctx.body_height, start == view.bounds().start && env.ctx.vscroll_px == 0);
    let mut scan = ScreenScan::default();
    walk_window_rows(env, view, kept, start, |handle, vis, next_line, _| {
        let rstart = handle.start + vis.row.restart.at;
        let fit = row_margin_fit(vis.y, vis.row.height, body, margin, at_bob);
        let full = (vis.row.height > body && vis.y < body && vis.y + vis.row.height > 0.0)
            || (vis.y >= 0.0 && vis.y + vis.row.height <= body);
        for (slot, ok) in scan.edges.iter_mut().zip([fit == (true, true), full, vis.y + vis.row.height > 0.0]) {
            if ok { slot.0.get_or_insert(rstart); slot.1 = Some(rstart); }
        }
        scan.last_bottom = vis.y + vis.row.height;
        scan.end_after = if vis.row.continued { Some(handle.start + vis.row.end) } else { next_line() };
        if row_contains(handle, &vis.row, pos, next_line, zv) {
            scan.hit = Some(fit);
            scan.hit_full = full;
            if !force_start && fit == (true, true) { return ControlFlow::Break(()); }
        }
        ControlFlow::Continue(())
    })?;
    Ok(scan)
}

#[expect(clippy::too_many_arguments, reason = "pure point-visibility entrypoint matching Query::JustVisible")]
fn just_visible<'v>(
    env: &mut Env<'_, 'v>, view: &'v dyn TextView, kept: &mut Kept<'_, '_>,
    start: usize, pos: usize, margin: f32, force_start: bool, never_centre: bool,
) -> Result<Visibility, String> {
    let body = env.ctx.body_height;
    if env.ctx.width == 0 || body <= 0.0 {
        return Ok(Visibility { start, point: pos, clear_vscroll: false });
    }
    let margin = margin.clamp(0.0, (body / 4.0).max(0.0));
    if !force_start && pos < start {
        let near = never_centre || within_height(env, view, kept, pos, start, body, false)?;
        let new_start = if near { just_visible_start(env, view, kept, pos, body, margin, true)? }
            else { centre_middle(env, view, kept, pos, body)? };
        return Ok(Visibility { start: new_start, point: pos, clear_vscroll: true });
    }
    let scan = scan_screen(env, view, kept, start, pos, margin, force_start)?;
    if scan.hit == Some((true, true)) {
        return Ok(Visibility { start, point: pos, clear_vscroll: false });
    }
    if force_start && !scan.hit_full {
        let above = pos < start || scan.hit.is_some_and(|(top_ok, _)| !top_ok);
        let pair = scan.edges.into_iter().find(|e| e.0.is_some()).unwrap_or_default();
        return Ok(Visibility { start, point: if above { pair.0 } else { pair.1 }.unwrap_or(start), clear_vscroll: false });
    }
    if scan.hit.is_some_and(|(top_ok, _)| !top_ok) {
        return Ok(Visibility { start: just_visible_start(env, view, kept, pos, body, margin, true)?, point: pos, clear_vscroll: true });
    }
    let near = never_centre || scan.hit.is_some() || match scan.end_after {
        Some(after) => within_height(env, view, kept, after, pos, body - (scan.last_bottom - body).max(0.0), true)?,
        None => true,
    };
    let new_start = if near { just_visible_start(env, view, kept, pos, body, margin, false)? }
        else { centre_middle(env, view, kept, pos, body)? };
    Ok(Visibility { start: new_start, point: pos, clear_vscroll: true })
}

#[cfg(test)]
mod tests {
    use super::*;
    use romacs_layout_input::{
        Face, FaceHandle, FaceRun, FontAlternativeState, FontSelectionState, FontsetState,
        Hscroll, LineNumbers, LineWrap, NoFont, OneColumn, SliceView, TextSlice,
    };
    use std::cell::Cell;
    use std::ops::Range;
    use std::sync::Arc;

    struct CtxHold {
        faces: [Face; 1],
        alts: FontAlternativeState,
        fontsets: Arc<FontsetState>,
        no_font: NoFont,
        line_numbers: Option<LineNumbers>,
    }

    impl CtxHold {
        fn new() -> Self {
            Self {
                faces: [Face {
                    foreground: [255; 3], background: [0; 3], family: "monospace".into(),
                    pixel_size: 16.0, weight: 400, italic: false, width: 5, decor: Default::default(),
                }],
                alts: FontAlternativeState::default(), fontsets: Arc::new(FontsetState::default()),
                no_font: NoFont::default(), line_numbers: None,
            }
        }
        fn ctx(&self, width: u32, body_height: f32, wrap: LineWrap, hscroll: Hscroll) -> WindowCtx<'_> {
            WindowCtx {
                window_id: 1, width, body_height, vscroll_px: 0, hscroll, wrap, tab_width: 8,
                left_fringe: 8, right_fringe: 8, line_glyphs: [None; 2],
                line_numbers: self.line_numbers.as_ref(), wrap_prefixes: &[], faces: &self.faces, point_byte: None,
                font_selection: FontSelectionState::default(), font_alternatives: &self.alts,
                fontsets: &self.fontsets, no_font: &self.no_font,
            }
        }
    }

    fn plain_slice(s: &str) -> TextSlice {
        TextSlice { utf8: s.into(), face_runs: vec![], raw: vec![], extends: vec![] }
    }

    struct CountingSlice<'a> { inner: SliceView<'a>, bytes_read: Cell<usize>, scan_bytes: Cell<usize> }

    impl TextView for CountingSlice<'_> {
        fn bounds(&self) -> Range<usize> { self.inner.bounds() }
        fn slices<'a>(&'a self, range: Range<usize>, out: &mut Vec<Slice<'a>>) {
            self.bytes_read.set(self.bytes_read.get() + range.end.saturating_sub(range.start));
            self.inner.slices(range, out);
        }
        fn newline_after(&self, at: usize, limit: usize) -> Option<usize> {
            let nl = self.inner.newline_after(at, limit);
            let scanned = nl.map_or(limit.min(self.inner.bounds().end), |i| i + 1).saturating_sub(at);
            self.scan_bytes.set(self.scan_bytes.get() + scanned);
            nl
        }
        fn newline_before(&self, at: usize, limit: usize) -> Option<usize> {
            let nl = self.inner.newline_before(at, limit);
            let end = at.min(self.inner.bounds().end);
            let scanned = end.saturating_sub(nl.unwrap_or(limit));
            self.scan_bytes.set(self.scan_bytes.get() + scanned);
            nl
        }
        fn face_runs(&self, range: Range<usize>, out: &mut Vec<FaceRun>) { self.inner.face_runs(range, out); }
        fn floor_char_boundary(&self, at: usize) -> usize { self.inner.floor_char_boundary(at) }
    }

    #[test]
    fn slices_to_text_borrows_single_utf8_and_decodes_raw_and_verbatim() {
        let mut raw = vec![99];
        let borrowed = slices_to_text(&[Slice::Utf8("hello")], &mut raw);
        assert!(matches!(borrowed, Cow::Borrowed("hello")));
        assert!(raw.is_empty());

        let decoded = slices_to_text(&[Slice::Utf8("a"), Slice::Raw(&[b'b', 0x80, 0xFF]), Slice::Utf8("z")], &mut raw);
        assert_eq!(decoded.as_ref(), "ab\u{80}\u{ff}z");
        assert_eq!(raw, vec![2, 4]);

        let vtext = slices_to_text(&[Slice::Utf8("x"), Slice::Verbatim("\u{e800}".as_bytes()), Slice::Verbatim(&[0xFF])], &mut raw);
        assert_eq!(vtext.as_ref(), "x\u{e800}\u{ff}");
        assert_eq!(raw, vec![1, 4]);
    }

    fn q_rows(eng: &mut LayoutEngine, view: &dyn TextView, ctx: &WindowCtx<'_>, from: usize, n: i64) -> MotionRows {
        match eng.query(view, ctx, &OneColumn, Query::Rows { from, n, anchor: None, row_start: false }).unwrap() { Reply::Rows(r) => r, _ => panic!() }
    }
    fn q_span(eng: &mut LayoutEngine, view: &dyn TextView, ctx: &WindowCtx<'_>, from: usize, to: usize) -> SpanRows {
        match eng.query(view, ctx, &OneColumn, Query::RowsBetween { from, to, y_limit: None }).unwrap() { Reply::RowsBetween(s) => s, _ => panic!() }
    }
    fn q_pos(eng: &mut LayoutEngine, view: &dyn TextView, ctx: &WindowCtx<'_>, row_start: usize, goal: Goal) -> usize {
        match eng.query(view, ctx, &OneColumn, Query::PositionAt { row_start, goal }).unwrap() { Reply::PositionAt(b) => b, _ => panic!() }
    }
    fn q_x(eng: &mut LayoutEngine, view: &dyn TextView, ctx: &WindowCtx<'_>, pos: usize) -> PointPlace {
        match eng.query(view, ctx, &OneColumn, Query::XOf { pos }).unwrap() { Reply::XOf(p) => p, _ => panic!() }
    }
    fn q_vis(eng: &mut LayoutEngine, view: &dyn TextView, ctx: &WindowCtx<'_>, start: usize, pos: Option<usize>) -> Option<PlacedPos> {
        match eng.query(view, ctx, &OneColumn, Query::Visible { start, pos }).unwrap() { Reply::Visible(p) => p, _ => panic!() }
    }
    fn q_xy(eng: &mut LayoutEngine, view: &dyn TextView, ctx: &WindowCtx<'_>, win_start: usize, x: f32, y: f32) -> Option<PlacedPos> {
        match eng.query(view, ctx, &OneColumn, Query::PositionAtXy { win_start, x, y }).unwrap() { Reply::PositionAtXy(p) => p, _ => panic!() }
    }

    #[test]
    fn rows_wrapped_and_word_wrapped_up_and_down() {
        let mut engine = LayoutEngine::cells(10, 10);
        let hold = CtxHold::new();
        let text = plain_slice("abcdefghij\nhello world again\nend");
        let view = SliceView::new(&text);

        let ctx = hold.ctx(50, 100.0, LineWrap::Window, Hscroll::default());
        let r = q_rows(&mut engine, &view, &ctx, 0, 1);
        assert_eq!((r.pos, r.moved, r.height), (5, 1, 10.0));
        let r = q_rows(&mut engine, &view, &ctx, 0, 2);
        assert_eq!((r.pos, r.moved), (11, 2));
        let r = q_rows(&mut engine, &view, &ctx, 16, -2);
        assert_eq!((r.pos, r.moved), (5, -2));
        let r = q_rows(&mut engine, &view, &ctx, 16, -99);
        assert_eq!((r.pos, r.moved), (0, -3));

        let wctx = hold.ctx(70, 100.0, LineWrap::Word, Hscroll::default());
        let span = q_span(&mut engine, &view, &wctx, 11, 28);
        assert_eq!(span.rows.iter().map(|r| r.start).collect::<Vec<_>>(), vec![11, 17, 23]);
    }

    #[test]
    fn truncated_hscroll_x_of_visible_and_position_at_xy() {
        let mut engine = LayoutEngine::cells(10, 10);
        let hold = CtxHold::new();
        let text = plain_slice("0123456789abcdefghij\nsecond\n");
        let view = SliceView::new(&text);
        let ctx = hold.ctx(60, 100.0, LineWrap::Truncate, Hscroll::uniform(30));

        let place = q_x(&mut engine, &view, &ctx, 5);
        assert_eq!((place.x, place.line_x, place.truncated_left, place.truncated_right), (20.0, 50.0, true, true));

        let p_left = q_vis(&mut engine, &view, &ctx, 0, Some(1)).unwrap();
        assert!(p_left.left_hidden && p_left.rect[0] == -20.0);

        let p_right = q_vis(&mut engine, &view, &ctx, 0, Some(15)).unwrap();
        assert!(p_right.right_hidden);

        let hit = q_xy(&mut engine, &view, &ctx, 0, 25.0, 15.0).unwrap();
        assert_eq!((hit.vpos, hit.byte), (1, 26));

        assert_eq!(q_pos(&mut engine, &view, &ctx, 0, Goal::Text(45.0)), 4);

        // Zero-height body with multiple lines hides every row (6b).
        let zero_ctx = hold.ctx(60, 0.0, LineWrap::Truncate, Hscroll::default());
        assert_eq!(q_vis(&mut engine, &view, &zero_ctx, 0, Some(0)), None);
        assert_eq!(q_xy(&mut engine, &view, &zero_ctx, 0, 5.0, 0.0), None);
    }

    #[test]
    fn line_numbers_shift_gutter_and_x() {
        let mut engine = LayoutEngine::cells(10, 10);
        let mut hold = CtxHold::new();
        hold.line_numbers = Some(LineNumbers {
            columns: 3, face: FaceHandle(0), current: FaceHandle(0),
            labels: vec![(0, " 1 ".into(), true), (4, " 2 ".into(), false)],
        });
        let text = plain_slice("abc\ndef");
        let view = SliceView::new(&text);
        let ctx = hold.ctx(100, 100.0, LineWrap::Window, Hscroll::default());
        let p = q_x(&mut engine, &view, &ctx, 1);
        assert_eq!((p.gutter, p.x), (30.0, 40.0));
        assert_eq!(q_pos(&mut engine, &view, &ctx, 0, Goal::Window(45.0)), 1);
    }

    #[test]
    fn long_truncated_line_reads_bounded_prefix_only() {
        let mut engine = LayoutEngine::cells(10, 10);
        let hold = CtxHold::new();
        let ctx = hold.ctx(80, 100.0, LineWrap::Truncate, Hscroll::default());
        let counts = [10_000, 1_000_000].map(|len| {
            let s = format!("before\n{}\nafter\n", "x".repeat(len));
            let slice = plain_slice(&s);
            let view = CountingSlice { inner: SliceView::new(&slice), bytes_read: Cell::new(0), scan_bytes: Cell::new(0) };
            // Row-0 visible and hit-test on a huge truncated line must neither scan backward nor forward past the prefix.
            let mid_start = 7 + len / 2;
            let vis0 = q_vis(&mut engine, &view, &ctx, mid_start, Some(mid_start + 3)).unwrap();
            assert_eq!((vis0.vpos, vis0.byte), (0, mid_start + 3));
            let hit0 = q_xy(&mut engine, &view, &ctx, mid_start, 25.0, 5.0).unwrap();
            assert_eq!((hit0.vpos, hit0.byte), (0, mid_start + 2));
            let row0_total = view.bytes_read.get() + view.scan_bytes.get();

            let span = q_span(&mut engine, &view, &ctx, 0, s.len());
            assert_eq!(span.rows.len(), 4);
            let hit = q_xy(&mut engine, &view, &ctx, 0, 5.0, 25.0).unwrap();
            assert_eq!(hit.byte, 7 + len + 1);
            let vis = q_vis(&mut engine, &view, &ctx, 0, Some(7 + len / 2)).unwrap();
            assert!(vis.right_hidden && vis.vpos == 1);
            (row0_total, view.bytes_read.get())
        });
        assert_eq!(counts[0], counts[1], "work must follow view width, not line length: {counts:?}");
        assert!(counts[0].0 < 1024 && counts[0].1 < 2048, "expected bounded reads: {:?}", counts[0]);
    }

    #[test]
    fn start_for_rows_centre_and_just_visible_rules() {
        let (mut eng, hold, mut text) = (LayoutEngine::cells(10, 10), CtxHold::new(), String::with_capacity(200));
        for i in 0..50 { let _ = std::fmt::Write::write_fmt(&mut text, format_args!("L{i:02}\n")); }
        let (slice, ctx, line) = (plain_slice(&text), hold.ctx(100, 100.0, LineWrap::Window, Hscroll::default()), |n: usize| n * 4);
        let view = SliceView::new(&slice);
        let v = |start, point, clear_vscroll| Visibility { start, point, clear_vscroll };
        // start_for_rows: down, up, zero, clamped at edges.
        for (from, n, want) in [(line(10) + 2, 0, line(10)), (line(10), 8, line(18)), (line(10), -4, line(6)), (line(2), -10, 0), (line(48), 10, text.len())] {
            assert_eq!(eng.start_for_rows(&view, &ctx, &OneColumn, from, n).unwrap(), want);
        }
        // centre: middle, top K, bottom -K, margin cap, kept when -K fills window.
        for (pos, row, m, want) in [
            (line(25) + 1, None, 0.0, Some(line(20))), (line(25), Some(0), 0.0, Some(line(25))),
            (line(25), Some(0), 20.0, Some(line(23))), (line(25), Some(-1), 0.0, Some(line(16))),
            (line(25), Some(-3), 0.0, Some(line(18))), (line(25), Some(-20), 0.0, None),
            (text.len(), Some(-3), 0.0, Some(line(43))),
        ] {
            assert_eq!(eng.centre(&view, &ctx, &OneColumn, pos, row, m).unwrap(), want);
        }
        // just_visible: visible stays, near scrolls just enough, far centres (unless never_centre), margin, force_start.
        for (s, p, m, force, never, want) in [
            (line(10), line(15), 0.0, false, false, v(line(10), line(15), false)),
            (line(10), line(20), 0.0, false, false, v(line(11), line(20), true)),
            (line(10), line(29), 0.0, false, false, v(line(20), line(29), true)),
            (line(10), line(30), 0.0, false, false, v(line(25), line(30), true)),
            (line(10), line(30), 0.0, false, true, v(line(21), line(30), true)),
            (line(20), line(19), 0.0, false, false, v(line(19), line(19), true)),
            (line(20), line(9), 0.0, false, false, v(line(4), line(9), true)),
            (0, line(1), 20.0, false, false, v(0, line(1), false)),
            (line(10), line(11), 20.0, false, false, v(line(9), line(11), true)),
            (line(10), line(18), 20.0, false, false, v(line(11), line(18), true)),
            // force_start stands and moves offscreen/clipped point to nearest shown row inside margin.
            (line(20), line(5), 20.0, true, false, v(line(20), line(22), false)),
            (line(20), line(40), 20.0, true, false, v(line(20), line(27), false)),
            (line(20), line(25), 20.0, true, false, v(line(20), line(25), false)),
        ] {
            assert_eq!(eng.just_visible(&view, &ctx, &OneColumn, s, p, m, force, never).unwrap(), want);
        }
        // vscroll keeps shown row and clears hidden row; tall row counts as shown.
        let mut vctx = ctx;
        vctx.vscroll_px = 20;
        assert_eq!(eng.just_visible(&view, &vctx, &OneColumn, line(10), line(15), 0.0, false, false).unwrap(), v(line(10), line(15), false));
        assert_eq!(eng.just_visible(&view, &vctx, &OneColumn, line(10), line(10), 0.0, false, false).unwrap(), v(line(10), line(10), true));
        let tiny = hold.ctx(100, 6.0, LineWrap::Window, Hscroll::default());
        assert_eq!(eng.just_visible(&view, &tiny, &OneColumn, line(10), line(10), 0.0, false, false).unwrap(), v(line(10), line(10), false));
    }

    /// Deep in one long word-wrapped line, the questions that find a row
    /// by searching the line's kept rows answer what a walk from the
    /// line's start finds: upward motion lands on the row N above, a
    /// window starting on a continuation row counts its rows from there,
    /// and scrolling to a far point puts its row on the window's last.
    #[test]
    fn rows_found_deep_in_a_long_line_agree_with_the_walk() {
        let (mut eng, hold) = (LayoutEngine::cells(10, 10), CtxHold::new());
        let words = (0..600).map(|i| format!("word{i} ")).collect::<Vec<_>>().concat();
        let slice = plain_slice(&format!("{words}\nend"));
        let (view, ctx) = (SliceView::new(&slice), hold.ctx(130, 100.0, LineWrap::Word, Hscroll::default()));
        let starts: Vec<usize> = q_span(&mut eng, &view, &ctx, 0, words.len()).rows.iter().map(|r| r.start).collect();
        assert!(starts.len() > 400, "{} rows", starts.len());
        // Rows to the middle of the line, read short of its end and wrapped
        // on from each other, are the cached whole line's.
        let whole: Vec<usize> = q_span(&mut eng, &view, &ctx, 0, words.len() + 1).rows.iter().map(|r| r.start).collect();
        assert_eq!(whole[..starts.len()], starts[..]);
        let half: Vec<usize> = q_span(&mut eng, &view, &ctx, 0, starts[201] - 1).rows.iter().map(|r| r.start).collect();
        assert_eq!(half[..], starts[..=200]);
        // From row K up N rows: to row WANT, MOVED rows.
        for (k, n, want, moved) in [(400, 1, 399, -1), (400, 7, 393, -7), (250, 120, 130, -120), (3, 3, 0, -3), (3, 10, 0, -3)] {
            let r = q_rows(&mut eng, &view, &ctx, starts[k] + 2, -n);
            assert_eq!((r.pos, r.moved), (starts[want], moved), "row {k} up {n}");
        }
        let placed = q_vis(&mut eng, &view, &ctx, starts[300], Some(starts[303] + 1)).unwrap();
        assert_eq!((placed.vpos, placed.row_start), (3, starts[303]));
        let vis = eng.just_visible(&view, &ctx, &OneColumn, starts[300], starts[340] + 1, 0.0, false, true).unwrap();
        assert_eq!((vis.start, vis.point), (starts[331], starts[340] + 1));
    }
}

//! The line plans' primitives (prims/line_events.rs): each runs its pass
//! (`line_events.rs`, `regexp_lines.rs`) in chunks, polling for quit
//! between them, declines what the pass cannot plan, and gives Lisp the
//! plan in character positions.
use super::{Fault, Leaf};
use crate::line_events::{Budget, Checked, Dedup, DuplicateScan, LinePlan, Planned, POLL_MATCHES};
use crate::regexp::{LineKind, LineScan};
use crate::Value;

type R<T> = std::result::Result<T, Fault>;

fn int(n: usize) -> R<Value> {
    let n = i64::try_from(n).map_err(|error| Fault::Error(error.to_string()))?;
    Value::integer(n).map_err(Fault::Error)
}

impl Leaf<'_> {
    /// `romacs--line-events`: KIND's plan for PATTERN from AT, keep's first
    /// unkept position START, to END, or nil.
    pub(crate) fn line_events(&mut self, pattern: Value, kind: LineKind, at: i64, start: i64, end: i64) -> R<Value> {
        let Some((index, window)) = self.line_window(&[at, start], end)? else { return Ok(Value::NIL) };
        let Some(id) = self.vm.line_pattern(index, pattern)? else { return Ok(Value::NIL) };
        let [at, start, end] = [at, start, end].map(|p| self.vm.line_byte(index, p));
        let lines = self.vm.line_view(index, window.clone());
        let mut scan = LineScan::new(kind, &lines, at?, start?, end?);
        loop {
            self.native_poll()?;
            let Some(pattern) = self.vm.line_compiled(id) else { return Ok(Value::NIL) };
            match scan.advance(&self.vm.line_view(index, window.clone()), pattern, &mut Budget::default()) {
                Ok(true) => break,
                Ok(false) => {}
                Err(_) => return Ok(Value::NIL),
            }
        }
        self.line_plan_value(index, scan.plan)
    }

    /// `romacs--duplicate-line-events`: DEDUP's plan from BEG to END, or nil.
    pub(crate) fn duplicate_line_events(&mut self, beg: i64, end: i64, dedup: Dedup) -> R<Value> {
        let Some((index, window)) = self.line_window(&[beg], end)? else { return Ok(Value::NIL) };
        let lines = self.vm.line_view(index, window.clone());
        let (beg, end) = (self.vm.line_byte(index, beg)?, self.vm.line_byte(index, end)?);
        let Some(mut scan) = DuplicateScan::new(&lines, beg, end, dedup) else { return Ok(Value::NIL) };
        loop {
            self.native_poll()?;
            if scan.advance(&self.vm.line_view(index, window.clone()), &mut Budget::default()) { break; }
        }
        self.line_plan_value(index, scan.plan)
    }

    /// The current buffer's object and its accessible text's window, when
    /// POSITIONS and END lie in it and it is multibyte; else None.
    fn line_window(&mut self, positions: &[i64], end: i64) -> R<Option<(usize, std::ops::Range<usize>)>> {
        let (_, begv, zv) = self.point_extent()?;
        if positions.iter().any(|&p| p < begv || p > zv) || end > zv || end < begv {
            return Ok(None);
        }
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        Ok(self.vm.line_text_window(index).map(|window| (index, window)))
    }

    /// PLAN as Lisp takes it, or nil when its deletions meet a hook.
    fn line_plan_value(&mut self, index: usize, plan: Planned) -> R<Value> {
        if let Some(cover) = plan.cover() && self.vm.line_bytes_hooked(cover)? {
            return Ok(Value::NIL);
        }
        let plan = plan.positions(|byte| self.vm.line_char(index, byte)).map_err(Fault::Error)?;
        self.line_plan_vector(plan)
    }

    fn line_plan_vector(&mut self, plan: LinePlan) -> R<Value> {
        let spans = plan.spans.into_iter().map(int).collect::<R<_>>()?;
        let spans = self.vector_from(spans);
        let (first, last) = (self.line_groups(plan.first)?, self.line_groups(plan.last)?);
        let late = if plan.late { Value::TRUE } else { Value::NIL };
        Ok(self.vector(&[spans, int(plan.count)?, first, last, late]))
    }

    /// GROUPS as `match-data' lists them, the last that matched ending it.
    fn line_groups(&mut self, groups: Option<Vec<Option<(usize, usize)>>>) -> R<Value> {
        groups.unwrap_or_default().iter().rev().skip_while(|group| group.is_none())
            .try_fold(Value::NIL, |tail, group| {
                let (start, end) = match group { Some((start, end)) => (int(*start)?, int(*end)?), None => (Value::NIL, Value::NIL) };
                let tail = self.cons(end, tail);
                Ok(self.cons(start, tail))
            })
    }

    /// `romacs--line-events-check`: the cover of SPANS from event FROM on,
    /// `protected' or its error when SIGNAL, or `hooked'.
    pub(crate) fn line_events_check(&mut self, spans: Value, from: usize, signal: bool) -> R<Value> {
        let spans = self.line_span_numbers(spans)?;
        Ok(match self.vm.line_spans_check(&spans, from)? {
            Checked::Clear(start, end) if start < end => self.cons(int(start)?, int(end)?),
            Checked::Clear(..) => Value::NIL,
            Checked::Protected(fault) if signal => return Err(fault),
            Checked::Protected(_) => self.intern("protected"),
            Checked::Hooked => self.intern("hooked"),
        })
    }

    /// `romacs--line-events-delete`: SPANS from event FROM deleted in order,
    /// each with point at its third position, when no Lisp would run between
    /// them: t, else nil with nothing done. The first goes by the kernel, its
    /// undo record maybe the buffer's first change; the rest in bounded runs
    /// or, at a marker, one by one. Polls for quit after each run or single
    /// deletion, as the Lisp loop would between its forms.
    pub(crate) fn line_events_delete(&mut self, spans: Value, from: usize) -> R<Value> {
        let spans = self.line_span_numbers(spans)?;
        if !self.vm.line_spans_quiet(&spans, from)? { return Ok(Value::NIL); }
        self.vm.line_span_delete(&spans[3 * from..3 * from + 3])?;
        let mut at = from + 1;
        while at < spans.len() / 3 {
            self.native_poll()?;
            at = self.vm.line_spans_some(&spans, at, POLL_MATCHES)?;
        }
        Ok(Value::TRUE)
    }

    /// The numbers of the span vector SPANS.
    fn line_span_numbers(&mut self, spans: Value) -> R<Vec<usize>> {
        self.vector_values(spans)?.iter()
            .map(|v| v.integer_value().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| Fault::Wrong("natnump", *v)))
            .collect()
    }
}

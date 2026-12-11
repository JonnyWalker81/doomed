//! Markdown link invisibility and reference-label helpers for
//! `prim::leaf::markdown`.
use super::{Positions, R};
use super::super::{Fault, Leaf};
use crate::buffer::PropertyEdit;
use crate::data;
use crate::markdown;
use crate::Value;
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(super) struct LinkInvisSyms {
    invisible: Value,
    link: Value,
    markup: Value,
}

pub(super) fn clipped_ranges(ranges: &[std::ops::Range<usize>], write: &std::ops::Range<usize>) -> Vec<std::ops::Range<usize>> {
    ranges
        .iter()
        .filter(|r| r.end > write.start && r.start < write.end)
        .map(|r| r.start.max(write.start)..r.end.min(write.end))
        .collect()
}

pub(super) fn min_opt(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

impl Leaf<'_> {
    /// The link reference definition labels defined in BEG..END of the
    /// current buffer, as normalized strings.
    pub(crate) fn markdown_labels(&mut self, beg: Value, end: Value) -> R<Value> {
        let (beg, end) = self.validate_region(beg, end)?;
        let text = self.markdown_text(beg, end)?;
        let parsed = markdown::spans(&text);
        let mut seen = HashSet::new();
        let mut list = Value::NIL;
        for (_, label) in parsed.labels.into_iter().rev() {
            if seen.insert(label.clone()) {
                let s = self.make_string(label.into_bytes(), true);
                list = self.cons(s, list);
            }
        }
        Ok(list)
    }

    /// Decode a Lisp list of normalized label strings into a lookup set.
    pub(super) fn markdown_label_set(&self, labels: Value) -> R<HashSet<String>> {
        let mut set = HashSet::new();
        let mut tail = labels;
        while let Some((head, rest)) = self.pair(tail) {
            let view = self.string_view(head).map_err(|_| Fault::Wrong("stringp", head))?;
            let text: String = view.chars().filter_map(char::from_u32).collect();
            set.insert(markdown::label_key(&text));
            tail = rest;
        }
        if tail != Value::NIL {
            return Err(Fault::Wrong("listp", labels));
        }
        Ok(set)
    }

    /// Sync `invisible' property `romacs-markdown-link' over WRITE from the
    /// parser-owned LINK_HIDE ranges, writing only what differs and leaving
    /// foreign invisibility values alone. Returns the earliest changed char.
    pub(super) fn markdown_put_link_invisibility(&mut self, link_hide: &[std::ops::Range<usize>], write: std::ops::Range<usize>, positions: &Positions, buffer: Value) -> R<Option<i64>> {
        let syms = LinkInvisSyms {
            invisible: self.intern("invisible"),
            link: self.intern("romacs-markdown-link"),
            markup: self.intern("romacs-markdown-markup"),
        };
        let mut first: Option<i64> = None;
        let mut cursor = write.start;
        for range in link_hide {
            if cursor < range.start {
                let span = positions.number(cursor)?..positions.number(range.start)?;
                first = min_opt(first, self.markdown_apply_link_invis(span, false, syms, buffer)?);
            }
            let span = positions.number(range.start)?..positions.number(range.end)?;
            first = min_opt(first, self.markdown_apply_link_invis(span, true, syms, buffer)?);
            cursor = range.end;
        }
        if cursor < write.end {
            let span = positions.number(cursor)?..positions.number(write.end)?;
            first = min_opt(first, self.markdown_apply_link_invis(span, false, syms, buffer)?);
        }
        Ok(first)
    }

    /// Apply `romacs-markdown-link' invisibility (HIDE = true) or clear stale
    /// `romacs-markdown-link' (HIDE = false) across SPAN in BUFFER, skipping
    /// matching runs and foreign invisibility values.
    fn markdown_apply_link_invis(&mut self, span: std::ops::Range<i64>, hide: bool, syms: LinkInvisSyms, buffer: Value) -> R<Option<i64>> {
        if span.start >= span.end {
            return Ok(None);
        }
        let Some(key) = self.vm.property_key("invisible") else {
            if !hide {
                return Ok(None);
            }
            let edit = PropertyEdit::Put(syms.invisible, syms.link);
            let (s, e) = (Value::integer(span.start).map_err(Fault::Error)?, Value::integer(span.end).map_err(Fault::Error)?);
            self.markdown_write(&edit, s, e, buffer)?;
            return Ok(Some(span.start));
        };
        let edits = self.markdown_collect_link_invis_edits(span, hide, key, syms, buffer)?;
        let mut first = None;
        if !edits.is_empty() {
            let edit = if hide { PropertyEdit::Put(syms.invisible, syms.link) } else { PropertyEdit::Remove(vec![syms.invisible]) };
            for run in edits {
                first = first.or(Some(run.start));
                let (s, e) = (Value::integer(run.start).map_err(Fault::Error)?, Value::integer(run.end).map_err(Fault::Error)?);
                self.markdown_write(&edit, s, e, buffer)?;
            }
        }
        Ok(first)
    }

    /// Collect character runs in SPAN of BUFFER whose `invisible' property
    /// needs changing for HIDE. Both absent and explicit nil count as visible.
    fn markdown_collect_link_invis_edits(&self, span: std::ops::Range<i64>, hide: bool, key: crate::properties::Key, syms: LinkInvisSyms, buffer: Value) -> R<Vec<std::ops::Range<i64>>> {
        let sk = crate::store_val::store_key(key);
        let bytes = self.vm.byte_position(buffer, span.start)?..self.vm.byte_position(buffer, span.end)?;
        let Some(data::Object::Buffer(body)) = self.vm.object_if(buffer) else {
            return Err(Fault::Error("romacs-markdown: not a multibyte buffer".into()));
        };
        let mut runs = Vec::new();
        let mut at = bytes.start.0;
        while at < bytes.end.0 {
            let next = body.store().props().single_prop_change(romacs_store::Dir::Forward, at, bytes.end.0, sk).0;
            let had = body.store().props_ref_at(at).and_then(|(s, _)| s.get(sk)).map(|p| self.vm.store_pool.resolve(&p.value));
            let needs = if hide {
                had.is_none() || had == Some(Value::NIL) || had == Some(syms.markup)
            } else {
                had == Some(syms.link)
            };
            if needs {
                let from = self.vm.char_position(buffer, crate::coordinates::ByteOffset(at))?;
                let to = self.vm.char_position(buffer, crate::coordinates::ByteOffset(next))?;
                runs.push(from..to);
            }
            at = next;
        }
        Ok(runs)
    }
}

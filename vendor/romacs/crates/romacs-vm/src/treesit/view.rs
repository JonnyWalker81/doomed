//! A window's first screen fontified from a parse of its own range while
//! its buffer's first whole parse runs on a thread (an early parse, or a
//! first parse ahead).
//!
//! A whole parse costs what the text costs: a 40,000-line C file parses in
//! about 0.4 s, and its first screen would wait that long for its faces.
//! The rows a window shows parse in a few milliseconds from a line where a
//! top-level form starts, so the frame that shows the window fontifies
//! from that tree, the view tree, which its parsers hold only while it
//! fontifies (`View`): no other Lisp sees it. Its parsers had no tree, so
//! no node predates it, and the nodes made from it are outdated by the
//! timestamp the whole tree's parse moves on. The text it fontified is marked again for
//! fontifying when the whole tree lands (`treesit_view_landed`), so the
//! faces a view tree gave stand only until then: what the view could not
//! see (a form starting above its range) is corrected by the whole parse.

use super::{Core, Reader, native};
use crate::text::FrozenText;
use crate::{Value, Vm, data};
use std::cell::RefCell;
use std::rc::Rc;

/// The most bytes above a window's start that a first view parses; past
/// it, the view starts at a top-level line nearer the window.
const BEFORE: usize = 16 * 1024;
/// The bytes below a window's end that a first view parses too, so that a
/// form cut at the view's end leaves its errors out of sight.
const AFTER: usize = 4 * 1024;
/// How many times a view whose edge cuts a form the window shows (a
/// comment longer than the view, a top-level line inside one) parses again,
/// each time `GROWTH` times as wide at that edge.
const RETRIES: u32 = 2;
const GROWTH: usize = 8;

/// The parsers a view tree is lent to while a window fontifies: their
/// cores, which Lisp cannot move, as a collection moves their Values.
pub(crate) struct View {
    // CELL(Plain)
    cores: Vec<Rc<RefCell<Core>>>,
}

/// The view of bytes START..END (0-based) of TEXT, VISIBLE its accessible
/// region: from a line where a top-level form starts, as text shows one (at
/// column 0, not blank, after a blank line), at most BEFORE bytes above
/// START, or VISIBLE's start when that is nearer, to the end of the line
/// AFTER bytes below END.
pub(crate) fn bounds(text: &FrozenText, visible: (usize, usize), (start, end): (usize, usize), (before, after): (usize, usize)) -> (usize, usize) {
    let end = line_end(text, (end + after).min(visible.1), visible.1);
    if start <= visible.0 + before {
        return (visible.0, end);
    }
    let from = start - before;
    let bytes = read(text, from, start);
    // A line start at I is a top-level one when byte I is not blank and
    // the line before it is empty.
    let top = (2..bytes.len()).rev().find(|&i| {
        bytes[i - 1] == b'\n' && bytes[i - 2] == b'\n' && !bytes[i].is_ascii_whitespace()
    });
    let at = match top {
        Some(i) => from + i,
        // No blank line: the first line start in range, which the whole
        // parse corrects if it is inside a form.
        None => bytes.iter().position(|&b| b == b'\n').map_or(from, |i| from + i + 1),
    };
    (at, end)
}

/// A tree of the view of bytes SHOWN of TEXT in LANGUAGE, REGION its
/// accessible bytes (0-based); wider at an edge of the view that cuts a
/// form the window shows.
fn parse(text: &FrozenText, language: &native::Language, region: (usize, usize), shown: (usize, usize)) -> Option<native::Tree> {
    let mut margins = (BEFORE, AFTER);
    let mut attempt = 0;
    loop {
        let (from, to) = bounds(text, region, shown, margins);
        let mut scratch = native::Parser::new();
        scratch.set_language(language);
        let ranges = [((from - region.0) as u32, (to - region.0) as u32)];
        if (from, to) != region && !scratch.set_included_ranges(&ranges) {
            return None;
        }
        let mut tree = scratch.parse(None, &Reader::new(Some(text), region))?;
        let window = ((shown.0 - region.0) as u32, (shown.1 - region.0) as u32);
        let (start, end) = cut(&mut tree, window);
        let (start, end) = (start && from > region.0, end && to < region.1);
        if attempt == RETRIES || !(start || end) {
            return Some(tree);
        }
        attempt += 1;
        if start { margins.0 *= GROWTH; }
        if end { margins.1 *= GROWTH; }
    }
}

/// Which edges of its view TREE's forms are cut at, as an unterminated
/// comment leaves them: the window's bytes WINDOW show an error, and the
/// view's first top-level form (its start) or its last (its end) has one.
/// Error recovery splits a cut comment into several forms, so the one with
/// the error the window shows need not reach the edge.
fn cut(tree: &mut native::Tree, window: (u32, u32)) -> (bool, bool) {
    let generation = tree.generation();
    let root = generation.root();
    let forms: Vec<_> = (0..root.child_count(false)).filter_map(|i| root.child(i, false)).collect();
    let shows = forms.iter().any(|form| form.start() < window.1 && form.end() > window.0 && form.has_error());
    if !shows {
        return (false, false);
    }
    (forms.first().is_some_and(|form| form.has_error()), forms.last().is_some_and(|form| form.has_error()))
}

/// The bytes FROM..TO of TEXT.
fn read(text: &FrozenText, from: usize, to: usize) -> Vec<u8> {
    text.store_text().internal(from..to)
}

/// The end of the line at AT, past its newline, LIMIT at most.
fn line_end(text: &FrozenText, at: usize, limit: usize) -> usize {
    text.store_text().newline_after(at, limit).map_or(limit, |i| i + 1)
}

impl Vm {
    /// Lend BUFFER's parsers that have no tree yet, and see its whole
    /// accessible text, a tree of the view of bytes START..END (0-based) of
    /// it: what a window showing them fontifies from. None when no parser
    /// of BUFFER can take one: a buffer sharing its text, one with a tree
    /// already, or parsers of included ranges only.
    pub(crate) fn treesit_view_begin(&mut self, buffer: Value, start: usize, end: usize) -> crate::Result<Option<View>> {
        if self.treesit_shared(buffer)? {
            return Ok(None);
        }
        let Some(text) = self.treesit_text_of(buffer)? else { return Ok(None) };
        if text.treesit.parsers.iter().any(|(_, core)| core.borrow().tree.is_some()) {
            return Ok(None);
        }
        let parsers = text.treesit.parsers.clone();
        let frozen = text.frozen();
        let mut lent = Vec::new();
        for (parser, core) in parsers {
            let Some(data::Object::Treesit(object)) = self.object_if(parser) else { continue };
            let super::Object::Parser(p) = &**object else { continue };
            let native = p.native.clone();
            let visible = core.borrow().visible;
            let region = ((visible.0 - 1) as usize, (visible.1 - 1) as usize);
            let Some(language) = native.borrow().language() else { continue };
            if !native.borrow().sees_all((region.1 - region.0) as u32) {
                continue;
            }
            let shown = (start.max(region.0), end.min(region.1));
            let Some(tree) = parse(&frozen, &language, region, shown) else { continue };
            {
                let mut c = core.borrow_mut();
                c.tree = Some(tree);
                c.need_reparse = false;
            }
            lent.push(core);
        }
        if lent.is_empty() {
            return Ok(None);
        }
        if let Some(text) = self.treesit_text_of(buffer)? {
            text.treesit.viewed = true;
        }
        Ok(Some(View { cores: lent }))
    }

    /// Take back what VIEW lent: each parser has no tree again.
    pub(crate) fn treesit_view_end(view: View) {
        for core in view.cores {
            let mut c = core.borrow_mut();
            c.tree = None;
            c.need_reparse = true;
        }
    }

    /// Once BUFFER's text has a whole tree, or no first parse running, the
    /// text a view tree fontified is to be fontified again: its
    /// `fontified' marks go, as a cache's, with no edit hooks or undo.
    pub(crate) fn treesit_view_landed(&mut self, buffer: Value) -> crate::Result<()> {
        let key = self.property_key("fontified");
        let Some(text) = self.treesit_text_of(buffer)? else { return Ok(()) };
        if !std::mem::take(&mut text.treesit.viewed) {
            return Ok(());
        }
        let Some(key) = key else { return Ok(()) };
        let len = text.len_bytes();
        if text.prop_remove(0..len, &[crate::store_val::store_key(key)]) {
            text.state.record_change(false);
            text.state.modification.keep_unmodified();
            self.display_state.version += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frozen(text: &str) -> FrozenText {
        crate::text::Text::new(text.as_bytes()).unwrap().frozen()
    }

    #[test]
    fn a_window_near_the_start_parses_from_the_start() {
        let text = "int a;\n\nint b;\n";
        assert_eq!(bounds(&frozen(text), (0, text.len()), (8, 10), (BEFORE, AFTER)), (0, text.len()));
    }

    #[test]
    fn a_window_far_down_parses_from_the_nearest_top_level_line() {
        let body = "x\n".repeat(BEFORE);
        let text = format!("{body}\nint f (void)\n{{\n  return 0;\n}}\n");
        let start = text.find("  return").unwrap();
        let (from, to) = bounds(&frozen(&text), (0, text.len()), (start, start + 4), (BEFORE, AFTER));
        assert_eq!(&text[from..from + 3], "int");
        assert_eq!(to, text.len());
    }
}

//! The display elements of a window's buffer on a terminal frame, in the
//! order xdisp.c's get_next_display_element delivers them: at each stop
//! position the display property (handle_display_prop), then invisibility
//! (handle_invisible_prop), then overlay strings (load_overlay_strings),
//! then the characters, each classified as get_next_display_element and
//! term.c produce_glyphs do. The window's buffer is current throughout.
//! A `composition' property is not realized: composed text shows as its
//! characters (ledger/divergences/VM2-COMPOSITE1.md).
use super::*;
use crate::coordinates::{ByteOffset, CharOffset};
use crate::data::Object;
use romacs_regex::emacs_char::{cat_eq, UnicodeCategory as Category};
use crate::overlay_order::{display_order, OverlayEntry};
mod stretch;

pub(super) type R<T> = std::result::Result<T, Fault>;

/// How the iterator delivers the element (`it->method`, and whether
/// `it->object` is the buffer).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Method { Buffer, Vector { last: bool, buffer: bool }, String, Stretch }

/// How a glyphless character shows (`glyphless-char-display'): a thin
/// space, an empty box, or a box holding its code or an ACRONYM string.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Glyphless { ThinSpace, EmptyBox, HexCode, Acronym(crate::Value) }

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Shape {
    /// A character glyph WIDTH columns wide; a newline is zero wide.
    Glyph { c: u32, width: i64 },
    Tab,
    Stretch { width: i64, zero_ok: bool, rule: Option<romacs_layout_input::RuleStyle> },
    /// `:align-to', TARGET columns from the text area's left edge; RULE, either's `:rule'.
    Align { target: i64, rule: Option<romacs_layout_input::RuleStyle> },
    /// A glyphless character shown as WIDTH columns (term.c
    /// produce_glyphless_glyph).
    Glyphless { width: i64, c: u32, how: Glyphless },
    /// `:relative-width' FACTOR of the glyph C would make, in pixels once
    /// a host measures it (a host's elements only).
    RelativeStretch { factor: f64, c: u32 },
    /// An image's glyph (produce_image_glyph): its slot's width, ascent
    /// and descent; what the host paints in it and its spec are the
    /// source's image AT (Source::image), so elements stay small.
    Image { width: i64, ascent: i64, descent: i64, at: u32 },
    /// A `(tree ...)' connector's stretch WIDTH pixels wide, drawing the source's tree AT.
    Tree { width: i64, at: u32 },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Elem {
    pub shape: Shape,
    pub method: Method,
    /// IT_CHARPOS while the element is loaded.
    pub charpos: i64,
    /// IT_DISPLAYING_WHITESPACE.
    pub whitespace: bool,
    pub text_area: bool,
    /// IT_STRING_CHARPOS, inside a string.
    pub strpos: Option<usize>,
    pub from_display: bool,
    /// The string delivering the element, else nil.
    pub object: crate::Value,
    /// A glyph of the ellipsis that stands for invisible text, not of the
    /// character at CHARPOS (or STRPOS), with its glyph code's face, else nil.
    pub ellipsis: Option<crate::Value>,
    /// A display vector glyph's own face, merged over the text's: the
    /// `escape-glyph' of an escape or control sequence, `nobreak-space' or
    /// `nobreak-hyphen', or a display table glyph code's face; else nil.
    pub face: Option<crate::Value>,
}

/// One delivery: the element (None at the end), and the buffer position
/// the iterator reads from before loading it, when that is the buffer
/// (`GET_FROM_BUFFER` at a character or at a stop position).
#[derive(Clone, Copy, Debug)]
pub(super) struct Slot { pub pre: Option<i64>, pub elem: Option<Elem> }

/// What a window shows of its buffer, fixed for one measurement.
pub(super) struct View {
    pub window: Value,
    pub buffer: Value,
    pub begv: i64,
    pub zv: i64,
    /// The column width in pixels, for `(N)' pixel display specs.
    pub column: i64,
    /// window_box_width (TEXT_AREA) and the margins, in pixels.
    pub box_width: i64,
    pub left_margin: i64,
    pub right_margin: i64,
    /// The x a row's line number takes (lnum_pixel_width), in pixels.
    pub lnum: i64,
}

/// Buffer variables the iterator reads (init_iterator).
struct Look {
    ctl_arrow: bool,
    display_table: Option<Value>,
    nobreak: Value,
    nobreak_ascii: bool,
    raw_hex: bool,
    glyphless: Value,
    unibyte_via_language: bool,
    line_prefix: Value,
}

/// Steps of generating elements between the iterator's polls.
const POLL_STEPS: u32 = 1024;
/// A display string's bytes decoded between polls.
const DECODE_BYTES: usize = 1 << 20;

pub(super) struct Source<'l, 'a> {
    leaf: &'l mut Leaf<'a>,
    view: View,
    look: Look,
    syms: Syms,
    slots: Vec<Slot>,
    /// Next buffer position to deliver, and its byte.
    next: i64,
    byte: usize,
    /// Characters before here need no stop handling.
    run_end: i64,
    stop_due: bool,
    /// The buffer position the iterator read from before the next element.
    pre: Option<i64>,
    ended: bool,
    /// An `:align-to' being computed has counted the line number
    /// (calc_pixel_width_or_height's LNUM_ONCE).
    lnum_added: bool,
    /// How many columns a character takes (width_rule.rs), read once.
    rule: crate::width_rule::WidthRule,
    /// The images the elements show (Shape::Image's AT), with their specs.
    images: Vec<(romacs_layout_input::InlineImage, Value)>, trees: Vec<romacs_layout_input::TreeConnector>,
    /// Steps taken, for `poll'.
    polls: u32,
    /// Which ASCII characters show as themselves (`plain_run'), once asked.
    plain: Option<[bool; 128]>,
    /// The buffer may give its lines a prefix (`line-prefix'): each
    /// newline is then a stop, and the next position starts a line.
    prefixes: bool,
    /// The next position starts a line: its prefix is due before anything
    /// else there (xdisp.c handle_line_prefix).
    line_start: bool,
}

#[derive(Clone, Copy)]
struct Syms {
    display: Value, invisible: Value, before: Value, after: Value, priority: Value, line_prefix: Value,
    space: Value, when: Value, disable_eval: Value, margin: Value,
    left_margin: Value, right_margin: Value, left_fringe: Value, right_fringe: Value, image: Value, surface: Value, tree: Value,
    slice: Value, space_width: Value, height: Value, raise: Value, min_width: Value, width: Value,
    relative_width: Value, align_to: Value, text: Value, left: Value, right: Value, center: Value,
    scroll_bar: Value, plus: Value, minus: Value, zero_width: Value, thin_space: Value, empty_box: Value,
    hex_code: Value, escape_glyph: Value, nobreak_space: Value, nobreak_hyphen: Value,
}

fn fault(message: &str) -> Fault { Fault::Error(message.into()) }
fn unsupported(what: &str) -> Fault { Fault::Error(format!("VM2 window-text-pixel-size {what} is unsupported")) }

/// A replacing display specification (handle_single_display_spec).
/// A margin's string or space shows outside the text area.
#[derive(Clone, Copy)]
enum Replacement { String(Value, bool), Space(Value, bool), Nothing, Tree(Value, bool),
    /// An image spec on a window-system frame, with the `(slice ...)' plist
    /// tail beside it (else nil).
    Image(Value, bool, Value) }

/// One character of a buffer or string, before classification.
#[derive(Clone, Copy)]
struct Origin { charpos: i64, string: Value, strpos: Option<usize>, from_display: bool, text_area: bool, whitespace_under: bool }

impl<'l, 'a> Source<'l, 'a> {
    pub(super) fn new(leaf: &'l mut Leaf<'a>, view: View, start: i64) -> R<Self> {
        let syms = Syms::new(leaf);
        let look = Look::new(leaf)?;
        let byte = leaf.buffer_byte(view.buffer, start)?;
        let rule = leaf.vm.width_rule().map_err(Fault::Error)?;
        let key = crate::properties::Key::of(syms.line_prefix).map(crate::store_val::store_key);
        let text = leaf.vm.shown_text(view.buffer).map_err(Fault::Error)?;
        let prefixes = look.line_prefix != Value::NIL || key.is_some_and(|k| text.store().has_prop_key(k))
            || leaf.vm.overlay_store(view.buffer).is_some_and(|s| !s.overlay_values.is_empty());
        let line_start = prefixes && (start <= view.begv || byte > 0 && text.chunk_from(byte - 1).first() == Some(&b'\n'));
        Ok(Source { leaf, view, look, syms, slots: vec![], next: start, byte, run_end: start, stop_due: true,
            pre: None, ended: false, lnum_added: false, rule, images: vec![], trees: vec![], polls: 0, plain: None,
            prefixes, line_start })
    }

    /// Between steps of generating elements, which can walk far inside one
    /// slot: a motion answers inspect requests and, if Lisp asked, quits.
    fn step(&mut self) -> R<()> {
        self.polls = self.polls.wrapping_add(1);
        if self.polls % POLL_STEPS == 0 { self.leaf.vm.native_poll() } else { Ok(()) }
    }

    /// The buffer's characters from the next one on, before TO and the
    /// next stop, that show as themselves, one glyph each in the buffer's
    /// face: printable ASCII, TAB and newline with no display table or
    /// glyphless method for them. Taken at once, as GNU's iterator would
    /// deliver them one by one, once every element generated was asked for
    /// (DELIVERED of them): their position, byte and number. The last such
    /// character before another is left to the iterator, which reads it as
    /// the one before (a joiner's). None where fewer than two would be taken.
    pub(super) fn plain_run(&mut self, delivered: usize, to: i64) -> R<Option<(i64, usize, usize)>> {
        if delivered != self.slots.len() || self.ended || self.stop_due || self.look.display_table.is_some() { return Ok(None); }
        let limit = self.run_end.min(to) - 1;
        if limit - self.next < 2 { return Ok(None); }
        let plain = self.plain_ascii()?;
        let (start, byte) = (self.next, self.byte);
        let mut len = 0;
        let wanted = usize::try_from(limit - start).unwrap_or(0);
        while len < wanted {
            let chunk = self.text().chunk_from(byte + len);
            let taken = chunk.iter().take(wanted - len).take_while(|&&c| c < 0x80 && plain[usize::from(c)]).count();
            len += taken;
            if taken == 0 || len < wanted && taken < chunk.len() { break; }
        }
        // Stopped by another character: the one before it is the iterator's.
        if len < wanted { len = len.saturating_sub(1); }
        if len < 2 { return Ok(None); }
        (self.next, self.byte) = (start + i64::try_from(len).unwrap_or(i64::MAX), byte + len);
        let before = self.polls;
        self.polls = self.polls.wrapping_add(u32::try_from(len).unwrap_or(u32::MAX));
        if before / POLL_STEPS != self.polls / POLL_STEPS { self.leaf.vm.native_poll()?; }
        Ok(Some((start, byte, len)))
    }
    /// Which ASCII characters show as themselves: printable ones, TAB and
    /// newline, but those `glyphless-char-display' gives a method.
    fn plain_ascii(&mut self) -> R<[bool; 128]> {
        if let Some(plain) = self.plain { return Ok(plain); }
        let mut plain = [false; 128];
        for c in (0x20..0x7f).chain([0x09, 0x0a]) { plain[c as usize] = self.glyphless(c)?.is_none(); }
        // A newline is a stop where the next line may have a prefix.
        if self.prefixes { plain[0x0a] = false; }
        self.plain = Some(plain);
        Ok(plain)
    }

    pub(super) fn window(&self) -> Value { self.view.window }
    /// The leaf the elements come from, for a host layout to measure them.
    pub(super) fn leaf(&mut self) -> &mut Leaf<'a> { self.leaf }
    /// C's columns (CHARACTER_WIDTH).
    pub(super) fn width(&self, c: u32) -> i64 { self.rule.width(c) as i64 }

    /// The image a `Shape::Image' shows, and its spec.
    pub(super) fn image(&self, at: u32) -> (romacs_layout_input::InlineImage, Value) {
        self.images[at as usize]
    }

    fn text(&self) -> &crate::annotations::AnnotatedBuffer {
        match self.leaf.vm.shown_text(self.view.buffer) { Ok(b) => b, _ => unreachable!("checked text buffer") }
    }
    fn char_at(&self, byte: usize) -> u32 {
        // The text's scalar where it lies, then the raw-byte listing (empty
        // for pure Unicode text) decides its code.
        self.text().character_at(ByteOffset(byte)).ok().flatten().and_then(|code| u32::try_from(code).ok()).unwrap_or(0)
    }
    fn buffer_whitespace(&self, pos: i64) -> R<bool> {
        if pos >= self.view.zv { return Ok(false); }
        let byte = self.leaf.buffer_byte(self.view.buffer, pos)?;
        Ok(matches!(self.char_at(byte), 0x20 | 0x09))
    }
    fn property(&mut self, pos: i64, key: Value) -> R<(Value, Value)> {
        let byte = self.leaf.buffer_byte(self.view.buffer, pos)?;
        self.leaf.vm.char_property_at_byte(self.view.buffer, byte, key, Some(self.view.window)).map_err(Fault::Error)
    }

    fn emit(&mut self, elem: Elem) {
        let pre = self.pre.take();
        self.slots.push(Slot { pre, elem: Some(elem) });
    }

    /// Generate until at least one more slot exists, or the text ends.
    fn generate(&mut self) -> R<()> {
        let before = self.slots.len();
        while self.slots.len() == before && !self.ended {
            // Text can show as nothing: this may walk far inside one slot.
            self.step()?;
            if self.stop_due || self.next >= self.run_end {
                self.handle_stop()?;
                continue;
            }
            self.buffer_char()?;
        }
        Ok(())
    }

    fn buffer_char(&mut self) -> R<()> {
        let (pos, byte) = (self.next, self.byte);
        let c = self.char_at(byte);
        self.next += 1;
        self.byte += crate::lstring::char_string(c, &mut [0; 5]);
        if self.pre.is_none() { self.pre = Some(pos); }
        if c == 0x0a && self.prefixes { (self.line_start, self.stop_due) = (true, true); }
        let origin = Origin { charpos: pos, string: Value::NIL, strpos: None, from_display: false, text_area: true,
            whitespace_under: matches!(c, 0x20 | 0x09) };
        self.character(c, origin)
    }

    fn move_to(&mut self, pos: i64) -> R<()> {
        self.next = pos;
        self.byte = self.leaf.buffer_byte(self.view.buffer, pos)?;
        Ok(())
    }

    /// handle_stop at the next buffer position.
    fn handle_stop(&mut self) -> R<()> {
        let p = self.next;
        self.stop_due = false;
        if self.pre.is_none() { self.pre = Some(p); }
        if std::mem::take(&mut self.line_start) { self.line_prefix(p)?; }
        if p < self.view.zv {
            let (spec, overlay) = self.property(p, self.syms.display)?;
            if spec != Value::NIL && let Some(replacement) = self.display_spec(spec, false, false)? {
                let end = match self.overlay_span(overlay)? {
                    Some((_, end)) => end.clamp(self.view.begv, self.view.zv),
                    None => self.display_end(p)?,
                };
                self.overlay_strings(p, p)?;
                let origin = Origin { charpos: p, string: Value::NIL, strpos: None, from_display: true, text_area: true,
                    whitespace_under: self.buffer_whitespace(p)? };
                self.replacement(replacement, origin)?;
                self.move_to(end)?;
                self.stop_due = true;
                return Ok(());
            }
            let (property, overlay) = self.property(p, self.syms.invisible)?;
            let invisible = self.leaf.invisible_kind(property)?;
            if invisible != 0 {
                let (end, ellipsis) = self.skip_invisible(p, invisible == 2)?;
                self.move_to(end)?;
                self.stop_due = true;
                if overlay == Value::NIL && self.has_overlay_strings(p)? {
                    self.overlay_strings(p, end)?;
                }
                if ellipsis { self.ellipsis(Origin { charpos: end, string: Value::NIL, strpos: None, from_display: false,
                    text_area: true, whitespace_under: self.buffer_whitespace(end)? }, true)?; }
                return Ok(());
            }
        }
        self.overlay_strings(p, p)?;
        if p >= self.view.zv {
            self.ended = true;
            return Ok(());
        }
        let zv_byte = self.leaf.buffer_byte(self.view.buffer, self.view.zv)?;
        let boundary = self.leaf.vm.next_property_boundary(self.view.buffer, ByteOffset(self.byte), ByteOffset(zv_byte))
            .map_err(Fault::Error)?;
        self.run_end = (self.text().char_of_byte(boundary).map_err(Fault::Error)?.0 as i64 + 1).max(p + 1);
        Ok(())
    }

    /// xdisp.c handle_line_prefix for the line starting at P: the
    /// `line-prefix' property there, else the variable, a string or a
    /// display spec shown before anything else of the line.
    fn line_prefix(&mut self, p: i64) -> R<()> {
        let mut prefix = if p < self.view.zv { self.property(p, self.syms.line_prefix)?.0 } else { Value::NIL };
        if prefix == Value::NIL { prefix = self.look.line_prefix; }
        if prefix == Value::NIL { return Ok(()); }
        let under = self.buffer_whitespace(p)?;
        if self.nonempty_string(prefix) {
            return self.string(prefix, Origin { charpos: p, string: prefix, strpos: None, from_display: false, text_area: true, whitespace_under: under });
        }
        if self.leaf.vm.str_view(prefix).is_none() && let Some(replacement) = self.display_spec(prefix, false, false)? {
            self.replacement(replacement, Origin { charpos: p, string: Value::NIL, strpos: None, from_display: true, text_area: true, whitespace_under: under })?;
        }
        Ok(())
    }

    /// The span of OVERLAY, nil when a text property gave the value.
    fn overlay_span(&self, overlay: Value) -> R<Option<(i64, i64)>> {
        if overlay == Value::NIL { return Ok(None); }
        self.leaf.vm.overlay_positions(overlay).map_err(Fault::Error)
    }

    /// display_prop_end over the buffer.
    fn display_end(&mut self, p: i64) -> R<i64> {
        let (at, display, buffer) = (Value::integer(p).map_err(Fault::Error)?, self.syms.display, self.view.buffer);
        let end = self.leaf.vm.next_single_char_property_change_values(at, display, buffer, Value::NIL)?;
        Ok(end.integer_value().unwrap_or(self.view.zv))
    }

    /// `handle_invisible_prop` over buffer text from P (`Leaf::skip_hidden`):
    /// the first visible position after it, and whether any of the skipped
    /// text asks for an ellipsis.
    fn skip_invisible(&mut self, p: i64, ellipsis: bool) -> R<(i64, bool)> {
        self.leaf.skip_hidden(self.view.buffer, self.view.window, (p, self.view.zv), ellipsis)
    }

    /// The overlays at P that apply to the window, with their start and end.
    fn overlays_at(&mut self, p: i64) -> R<Vec<(Value, i64, i64)>> {
        let lo = self.leaf.buffer_byte(self.view.buffer, (p - 1).max(self.view.begv))?;
        let hi = self.leaf.buffer_byte(self.view.buffer, (p + 1).min(self.view.zv))?;
        let mut found = vec![];
        self.leaf.vm.visit_overlays_in(self.view.buffer, ByteOffset(lo)..ByteOffset(hi), |overlay, _| found.push(overlay))
            .map_err(Fault::Error)?;
        let mut out = vec![];
        for overlay in found {
            if !self.leaf.vm.overlay_applies_to(overlay, self.view.window) { continue; }
            if let Some((start, end)) = self.leaf.vm.overlay_positions(overlay).map_err(Fault::Error)?
                && (start == p || end == p) && !out.iter().any(|(o, _, _)| *o == overlay) {
                out.push((overlay, start, end));
            }
        }
        Ok(out)
    }

    /// load_overlay_strings at P, overlays in ITREE_DESCENDING order: by
    /// decreasing start, then the earliest inserted first (the reverse of
    /// `overlay_order::tree_order', `Overlay::inserted'). An overlay over
    /// invisible text shows both strings at either end.
    fn overlay_string_list(&mut self, p: i64) -> R<Vec<Value>> {
        let mut overlays = vec![];
        for (overlay, start, end) in self.overlays_at(p)? {
            let inserted = self.leaf.vm.overlay(overlay).map_err(Fault::Error)?.inserted;
            overlays.push((overlay, start, end, inserted));
        }
        overlays.sort_by_key(|&(_, start, _, inserted)| (std::cmp::Reverse(start), inserted));
        let mut entries = vec![];
        for (overlay, start, end, _) in overlays {
            let property = self.leaf.vm.overlay_property(overlay, self.syms.invisible).map_err(Fault::Error)?;
            let invisible = self.leaf.invisible_kind(property)? != 0;
            let priority = self.leaf.vm.overlay_property(overlay, self.syms.priority).map_err(Fault::Error)?
                .integer_value().unwrap_or(0);
            for (key, after, shows) in [(self.syms.before, false, start == p || (end == p && invisible)),
                (self.syms.after, true, end == p || (start == p && invisible))] {
                let string = self.leaf.vm.overlay_property(overlay, key).map_err(Fault::Error)?;
                if shows && self.nonempty_string(string) { entries.push(OverlayEntry { overlay, string, priority, after, start }); }
            }
        }
        Ok(display_order(entries))
    }
    fn nonempty_string(&self, v: Value) -> bool {
        self.leaf.vm.str_view(v).is_some_and(|s| s.chars > 0)
    }
    fn has_overlay_strings(&mut self, p: i64) -> R<bool> { Ok(!self.overlay_string_list(p)?.is_empty()) }

    /// The overlay strings at P, delivered at buffer position CHARPOS.
    fn overlay_strings(&mut self, p: i64, charpos: i64) -> R<()> {
        let under = self.buffer_whitespace(charpos)?;
        for string in self.overlay_string_list(p)? {
            self.string(string, Origin { charpos, string, strpos: None, from_display: false, text_area: true, whitespace_under: under })?;
        }
        Ok(())
    }

    /// STRING's (byte, character) pairs and whether it is unibyte, decoded in
    /// bounded chunks with a poll between, the string borrowed only within one.
    fn string_chars(&mut self, string: Value) -> R<(Vec<(usize, u32)>, bool)> {
        let (mut at, mut out) = (0, vec![]);
        loop {
            let view = self.leaf.vm.str_view(string).ok_or_else(|| fault("display string required"))?;
            let (bytes, unibyte) = (view.bytes(), !view.is_multibyte());
            let end = bytes.len().min(at + DECODE_BYTES);
            while at < end {
                if unibyte {
                    out.push((at, unibyte_char(bytes[at])));
                    at += 1;
                } else {
                    let (c, width) = crate::lstring::string_char(&bytes[at..]);
                    out.push((at, c));
                    at += width;
                }
            }
            if at >= bytes.len() { return Ok((out, unibyte)); }
            self.leaf.vm.native_poll()?;
        }
    }

    /// A string's characters with its own invisible and, unless it came
    /// from a display property, display properties.
    fn string(&mut self, string: Value, origin: Origin) -> R<()> {
        self.leaf.vm.note_string(Some(string));
        let (chars, unibyte) = self.string_chars(string)?;
        if self.look.unibyte_via_language && unibyte && chars.iter().any(|&(_, c)| c > 0x7f) {
            return Err(unsupported("of a unibyte string with `unibyte-display-via-language-environment'"));
        }
        let end_byte = self.leaf.vm.str_view(string).map_or(0, |v| v.bytes().len());
        let mut i = 0;
        while i < chars.len() {
            self.step()?;
            let here = Origin { strpos: Some(i), ..origin };
            let spec = self.leaf.vm.property_textget(string, i as i64, self.syms.display)?;
            if spec != Value::NIL && let Some(replacement) = self.display_spec(spec, true, origin.from_display)? {
                let end = self.string_run_end(string, i, self.syms.display, spec, &chars, end_byte)?;
                let under = here.whitespace_under || matches!(chars[i].1, 0x20 | 0x09);
                self.replacement(replacement, Origin { from_display: true, whitespace_under: under, ..here })?;
                i = end.max(i + 1);
                continue;
            }
            let property = self.leaf.vm.property_textget(string, i as i64, self.syms.invisible)?;
            let invisible = self.leaf.invisible_kind(property)?;
            let boundary = self.leaf.vm.next_property_boundary(string, ByteOffset(chars[i].0), ByteOffset(end_byte))
                .map_err(Fault::Error)?.0;
            let run = char_at_byte(&chars, boundary).max(i + 1);
            if invisible != 0 {
                let (end, ellipsis) = self.skip_invisible_string(string, run, &chars, invisible == 2)?;
                if ellipsis { self.ellipsis(Origin { strpos: Some(end.min(chars.len().saturating_sub(1))), ..origin }, false)?; }
                i = end;
                continue;
            }
            for (k, &(_, c)) in chars.iter().enumerate().take(run).skip(i) {
                self.step()?;
                self.character(c, Origin { strpos: Some(k), whitespace_under: origin.whitespace_under || matches!(c, 0x20 | 0x09), ..origin })?;
            }
            i = run;
        }
        Ok(())
    }

    /// Where STRING's run of PROP, whose value at character AT is VALUE,
    /// ends (GNU's next-single-property-change): its property boundaries
    /// walked by byte, each mapped through CHARS, (byte, char) in order,
    /// without decoding the string again.
    fn string_run_end(&mut self, string: Value, at: usize, prop: Value, value: Value, chars: &[(usize, u32)], end_byte: usize) -> R<usize> {
        let mut byte = chars[at].0;
        loop {
            self.step()?;
            let next = self.leaf.vm.next_property_boundary(string, ByteOffset(byte), ByteOffset(end_byte)).map_err(Fault::Error)?.0;
            if next >= end_byte { return Ok(chars.len()) }
            let k = char_at_byte(chars, next);
            if self.leaf.vm.property_textget(string, k as i64, prop)? != value { return Ok(k) }
            byte = next;
        }
    }

    fn skip_invisible_string(&mut self, string: Value, mut at: usize, chars: &[(usize, u32)], mut ellipsis: bool) -> R<(usize, bool)> {
        let end_byte = self.leaf.vm.str_view(string).map_or(0, |v| v.bytes().len());
        while at < chars.len() {
            self.step()?;
            let property = self.leaf.vm.property_textget(string, at as i64, self.syms.invisible)?;
            match self.leaf.invisible_kind(property)? {
                0 => break,
                2 => ellipsis = true,
                _ => {}
            }
            let boundary = self.leaf.vm.next_property_boundary(string, ByteOffset(chars[at].0), ByteOffset(end_byte))
                .map_err(Fault::Error)?.0;
            at = char_at_byte(&chars, boundary).max(at + 1);
        }
        Ok((at, ellipsis))
    }

    /// setup_for_ellipsis: the display table's ellipsis vector, else `...'.
    fn ellipsis(&mut self, origin: Origin, buffer: bool) -> R<()> {
        let codes = match self.look.display_table.map(|t| self.extra(t, 4)).filter(|v| self.leaf.is_vector(*v)) {
            Some(vector) => { self.leaf.vm.note_read(vector); self.leaf.vector_values(vector).unwrap_or_default() }
            None => vec![Value::integer(0x2e).map_err(Fault::Error)?; 3],
        };
        let glyphs: Vec<(u32, Option<Value>)> = codes.iter().map(|&g| (self.glyph_char(g), None)).collect();
        let first = self.slots.len();
        self.vector(&glyphs, origin, buffer, true)?;
        // Each glyph in its code's face (GLYPH_CODE_FACE), by `face-id'.
        for (slot, code) in self.slots[first..].iter_mut().zip(codes) {
            let id = match self.leaf.pair(code) { Some((_, face)) => face.integer_value(), None => code.integer_value().map(|g| g >> 22) };
            if let Some(e) = slot.elem.as_mut() && let Some(id) = id.filter(|&id| id > 0) { e.ellipsis = Some(self.leaf.face_named_by_id(id)); }
        }
        Ok(())
    }

    fn extra(&self, table: Value, slot: usize) -> Value {
        match self.leaf.vm.object_if(table) {
            Some(Object::CharTable(t)) => t.extras().get(slot).copied().unwrap_or(Value::NIL),
            _ => Value::NIL,
        }
    }
    /// GLYPH_CODE_CHAR, or a space for an invalid glyph code.
    fn glyph_char(&self, glyph: Value) -> u32 {
        match self.leaf.pair(glyph) {
            Some((c, face)) if c.integer_value().is_some_and(|c| (0..=0x3fffff).contains(&c)) && face.integer_value().is_some_and(|f| f >= 0) =>
                c.integer_value().unwrap() as u32,
            Some(_) => 0x20,
            None => glyph.integer_value().filter(|&g| g >= 0).map_or(0x20, |g| (g & 0x3fffff) as u32),
        }
    }
    /// A glyph from the display table's slot, if it holds a glyph code.
    fn table_glyph(&self, slot: usize) -> Option<u32> {
        let table = self.look.display_table?;
        let glyph = self.extra(table, slot);
        let valid = match self.leaf.pair(glyph) {
            Some((c, face)) => c.integer_value().is_some_and(|c| (0..=0x3fffff).contains(&c)) && face.integer_value().is_some_and(|f| f >= 0),
            None => glyph.integer_value().is_some_and(|g| g >= 0),
        };
        valid.then(|| self.glyph_char(glyph))
    }

    /// Glyphs from a display vector, each its own element: an ELLIPSIS, or
    /// the glyphs the character at ORIGIN shows as.
    /// Each glyph comes with its own face, if any.
    fn vector(&mut self, glyphs: &[(u32, Option<Value>)], origin: Origin, buffer: bool, ellipsis: bool) -> R<()> {
        for (k, &(g, face)) in glyphs.iter().enumerate() {
            let shape = self.glyph_shape(g)?;
            let method = Method::Vector { last: k + 1 == glyphs.len(), buffer };
            self.emit(Elem { shape, method, charpos: origin.charpos, whitespace: matches!(g, 0x20 | 0x09) || origin.whitespace_under,
                text_area: origin.text_area, strpos: origin.strpos, from_display: origin.from_display, object: origin.string, ellipsis: ellipsis.then_some(Value::NIL),
                face });
        }
        Ok(())
    }
    /// GLYPH_CODE_FACE: the face a glyph code names by `face-id', if any.
    fn glyph_face(&mut self, glyph: Value) -> Option<Value> {
        let id = match self.leaf.pair(glyph) { Some((_, face)) => face.integer_value(), None => glyph.integer_value().map(|g| g >> 22) };
        id.filter(|&id| id > 0).map(|id| self.leaf.face_named_by_id(id))
    }
    /// produce_glyphs for a glyph character.
    fn glyph_shape(&mut self, c: u32) -> R<Shape> {
        Ok(match c {
            0x09 => Shape::Tab,
            0x0a => Shape::Glyph { c, width: 0 },
            0x20..0x7f => Shape::Glyph { c, width: 1 },
            _ if romacs_regex::emacs_char::char_byte8_p(c) => Shape::Glyph { c, width: 1 },
            _ => Shape::Glyph { c, width: self.width(c) },
        })
    }

    /// get_next_display_element for character C: a display table entry,
    /// a glyphless method, a `nobreak-char-display' glyph, an escape or
    /// control sequence, or the character itself.
    fn character(&mut self, c: u32, origin: Origin) -> R<()> {
        let buffer = origin.string == Value::NIL;
        let plain = if buffer { Method::Buffer } else { Method::String };
        if let Some(table) = self.look.display_table {
            let entry = self.leaf.vm.char_table_get(table, c as usize).map_err(Fault::Error)?;
            if let Ok(items) = self.leaf.vector_values(entry) {
                self.leaf.vm.note_read(entry);
                let glyphs: Vec<(u32, Option<Value>)> = items.into_iter().map(|g| (self.glyph_char(g), self.glyph_face(g))).collect();
                return self.vector(&glyphs, origin, buffer, false);
            }
        }
        // A joiner continuing an emoji or variation sequence is part of the
        // one glyph GNU's composition makes of it (composite.el,
        // emoji-zwj.el), not glyphless; the host draws the sequence.
        if let Some(joiner) = char::from_u32(c).filter(|&j| romacs_layout_input::cluster::is_composition_joiner(j))
            && self.previous_char(origin.string).is_some_and(|prev| romacs_layout_input::cluster::joins(prev, joiner))
            && self.joins_next(joiner, origin)? {
            self.emit(Elem { shape: Shape::Glyph { c, width: 0 }, method: plain, charpos: origin.charpos, whitespace: origin.whitespace_under,
                text_area: origin.text_area, strpos: origin.strpos, from_display: origin.from_display, object: origin.string, ellipsis: None, face: None });
            return Ok(());
        }
        if let Some((width, how)) = self.glyphless(c)? {
            if let Some(how) = how.filter(|_| width > 0) {
                self.emit(Elem { shape: Shape::Glyphless { width, c, how }, method: plain, charpos: origin.charpos,
                    whitespace: origin.whitespace_under, text_area: origin.text_area, strpos: origin.strpos, from_display: origin.from_display, object: origin.string, ellipsis: None, face: None });
            }
            return Ok(());
        }
        let ascii_control = (c < 0x20 && c != 0x0a && c != 0x09) || c == 0x7f;
        let nonascii = c >= 0x80;
        let category = romacs_regex::emacs_char::char_general_category(c);
        let nobreak = nonascii && self.look.nobreak != Value::NIL;
        let space = nobreak && category.is_some_and(|k| cat_eq(k, Category::SpaceSeparator));
        let hyphen = nobreak && matches!(c, 0xad | 0x2010 | 0x2011);
        let escape = self.table_glyph(2).unwrap_or(0x5c);
        // get_next_display_element: an escape or control sequence shows in
        // the escape or control glyph's own face when its display table
        // slot gives one, else in `escape-glyph'; a no-break character in
        // `nobreak-space' or `nobreak-hyphen'; merged over the text's.
        let slot_face = |source: &mut Self, slot: usize| {
            let glyph = source.look.display_table.map(|t| source.extra(t, slot)).unwrap_or(Value::NIL);
            source.glyph_face(glyph).unwrap_or(source.syms.escape_glyph)
        };
        let glyphs: Option<(Vec<u32>, Value)> = if ascii_control && self.look.ctl_arrow {
            Some((vec![self.table_glyph(3).unwrap_or(0x5e), c ^ 0x40], slot_face(self, 3)))
        } else if (space || hyphen) && self.look.nobreak == Value::TRUE {
            Some((vec![if !self.look.nobreak_ascii { c } else if space { 0x20 } else { 0x2d }],
                  if space { self.syms.nobreak_space } else { self.syms.nobreak_hyphen }))
        } else if space || hyphen {
            Some((vec![escape, if space { 0x20 } else { 0x2d }], slot_face(self, 2)))
        } else if ascii_control || (nonascii && (romacs_regex::emacs_char::char_byte8_p(c) || !printable(category))) {
            let code = if romacs_regex::emacs_char::char_byte8_p(c) { c & 0xff } else { c };
            let digits = if self.look.raw_hex { format!("x{code:02x}") } else { format!("{code:03o}") };
            Some((std::iter::once(escape).chain(digits.bytes().map(u32::from)).collect(), slot_face(self, 2)))
        } else {
            None
        };
        if let Some((glyphs, face)) = glyphs {
            let glyphs: Vec<(u32, Option<Value>)> = glyphs.into_iter().map(|g| (g, Some(face))).collect();
            return self.vector(&glyphs, origin, buffer, false);
        }
        let shape = match c {
            0x09 => Shape::Tab,
            0x0a => Shape::Glyph { c, width: 0 },
            _ => self.glyph_shape(c)?,
        };
        self.emit(Elem { shape, method: plain, charpos: origin.charpos, whitespace: matches!(c, 0x20 | 0x09) || origin.whitespace_under,
            text_area: origin.text_area, strpos: origin.strpos, from_display: origin.from_display, object: origin.string, ellipsis: None, face: None });
        Ok(())
    }

    /// Whether a ZWJ at ORIGIN joins the buffer character after it, as a
    /// sequence needs (a trailing ZWJ joins nothing and stays glyphless);
    /// another joiner, or one in a string, needs nothing after it.
    fn joins_next(&mut self, joiner: char, origin: Origin) -> R<bool> {
        if joiner != '\u{200D}' || origin.string != Value::NIL { return Ok(true); }
        if self.next >= self.view.zv { return Ok(false); }
        Ok(char::from_u32(self.char_at(self.byte)).is_some_and(|next| romacs_layout_input::cluster::joins(joiner, next)))
    }

    /// The character the last element showed, when it is a character of
    /// OBJECT (the buffer's text, or the same string).
    fn previous_char(&self, object: Value) -> Option<char> {
        let elem = self.slots.last()?.elem.as_ref()?;
        let Shape::Glyph { c, .. } = elem.shape else { return None };
        (elem.object == object && elem.ellipsis.is_none()).then(|| char::from_u32(c)).flatten()
    }

    /// lookup_glyphless_char_display and term.c produce_glyphless_glyph:
    /// the columns a glyphless character takes and how it shows, 0 (and
    /// no look) for `zero-width', or None when C displays normally.
    fn glyphless(&mut self, c: u32) -> R<Option<(i64, Option<Glyphless>)>> {
        let table = self.look.glyphless;
        let has_extra = matches!(self.leaf.vm.object_if(table), Some(Object::CharTable(t)) if !t.extras().is_empty());
        if !has_extra { return Ok(None); }
        let mut method = self.leaf.vm.char_table_get(table, c as usize).map_err(Fault::Error)?;
        // (GRAPHICAL . TEXT): a window-system frame's.
        if let Some((graphical, _)) = self.leaf.pair(method) { method = graphical; }
        let s = self.syms;
        Ok(if method == Value::NIL { None }
            else if method == s.zero_width { Some((0, None)) }
            else if method == s.thin_space { Some((1, Some(Glyphless::ThinSpace))) }
            else if method == s.empty_box { Some((self.width(c).clamp(1, 4) + 2, Some(Glyphless::EmptyBox))) }
            else if method == s.hex_code { Some((if c < 0x10000 { 6 } else { 8 }, Some(Glyphless::HexCode))) }
            else if let Some(view) = self.leaf.vm.str_view(method) {
                let width = if view.chars == 1 { 1 } else { view.bytes().iter().take_while(|b| b.is_ascii()).take(6).count() as i64 + 2 };
                Some((width, Some(Glyphless::Acronym(method))))
            } else { None })
    }

    /// handle_display_spec: the replacing specification in SPEC, if any.
    /// IN_STRING stops at the first one, as for a string's own property.
    /// In a string from a display property (NESTED) nothing replaces.
    fn display_spec(&mut self, spec: Value, in_string: bool, nested: bool) -> R<Option<Replacement>> {
        let s = self.syms;
        // image.el animates an image by changing its `:index' in place and
        // forcing only the buffer it names (`image-show-frame'): a window
        // showing one is not reused, another view of it included. A still
        // image's spec is not copied: its property is read by the key.
        match self.leaf.pair(spec) {
            Some((head, plist)) if head == s.image => {
                let (animate, index) = (self.leaf.intern(":animate-buffer"), self.leaf.intern(":index"));
                if self.plist_get(plist, animate) != Value::NIL || self.plist_get(plist, index) != Value::NIL { self.leaf.vm.note_unknown(); }
            }
            _ => self.leaf.vm.note_read(spec),
        }
        let mut spec = spec;
        let mut eval = true;
        if let Some((head, tail)) = self.leaf.pair(spec) && head == s.disable_eval {
            eval = false;
            spec = self.leaf.pair(tail).map_or(Value::NIL, |(first, _)| first);
        }
        let simple = |leaf: &Leaf<'_>, head: Value| {
            head != Value::NIL && ![s.image, s.surface, s.tree, s.space, s.when, s.slice, s.space_width, s.height, s.raise, s.left_fringe, s.right_fringe, s.min_width]
                .contains(&head) && !leaf.pair(head).is_some_and(|(h, _)| h == s.margin)
        };
        let items: Vec<Value> = match self.leaf.pair(spec) {
            Some((head, _)) if simple(self.leaf, head) => self.leaf.vm.list_values(spec).unwrap_or_default(),
            _ => self.leaf.vector_values(spec).unwrap_or_else(|_| vec![spec]),
        };
        let mut found = None;
        // `(slice X Y WIDTH HEIGHT)' beside an image picks its part (it->slice).
        let mut slice = Value::NIL;
        for item in items {
            if let Some((head, tail)) = self.leaf.pair(item) && head == s.slice { slice = tail; }
            if let Some(r) = self.single_display_spec(item, eval, nested)? {
                if found.is_none() { found = Some(r); }
                if in_string { break; }
            }
        }
        Ok(found.map(|r| match r { Replacement::Image(spec, text_area, _) => Replacement::Image(spec, text_area, slice), r => r }))
    }

    /// handle_single_display_spec. A nested string's spec matters only
    /// for `min-width', which GNU applies before it stops there; FORM in
    /// `(when FORM ...)' cannot change what a nested string shows.
    fn single_display_spec(&mut self, spec: Value, eval: bool, nested: bool) -> R<Option<Replacement>> {
        let s = self.syms;
        let mut spec = spec;
        if let Some((head, rest)) = self.leaf.pair(spec) && head == s.when {
            let Some((form, value)) = self.leaf.pair(rest) else { return Ok(None) };
            let form = if eval { form } else { Value::NIL };
            if form == Value::NIL { return Ok(None); }
            if form != Value::TRUE && !nested {
                return Err(unsupported("of a `(when FORM ...)' display specification"));
            }
            spec = value;
        }
        if let Some((head, rest)) = self.leaf.pair(spec) && head == s.min_width
            && self.leaf.pair(rest).is_some_and(|(w, _)| self.leaf.pair(w).is_some()) {
            return Err(unsupported("of a `(min-width ...)' display specification"));
        }
        if nested { return Ok(None); }
        if let Some((head, rest)) = self.leaf.pair(spec) {
            let has_arg = self.leaf.pair(rest).is_some();
            if has_arg && [s.height, s.space_width, s.raise].contains(&head) { return Ok(None); }
            if head == s.slice { return Ok(None); }
            if has_arg && (head == s.left_fringe || head == s.right_fringe) { return Ok(Some(Replacement::Nothing)); }
        }
        // `(margin LOCATION)': a nil or absent LOCATION is the text area.
        let (value, location) = match self.leaf.pair(spec) {
            Some((head, rest)) if let Some((h, tail)) = self.leaf.pair(head) && h == s.margin => {
                let location = self.leaf.pair(tail).map_or(Value::NIL, |(l, _)| l);
                if location == Value::NIL || location == s.left_margin || location == s.right_margin {
                    (self.leaf.pair(rest).map_or(rest, |(v, _)| v), location)
                } else { (spec, Value::NIL) }
            }
            _ => (spec, Value::NIL),
        };
        let text_area = location == Value::NIL;
        Ok(if self.leaf.vm.str_view(value).is_some() { Some(Replacement::String(value, text_area)) }
            else if self.leaf.pair(value).is_some_and(|(h, _)| h == s.space) { Some(Replacement::Space(value, text_area)) }
            // valid_image_p, on a window-system frame only: elsewhere the text shows.
            // A live native surface (a model) shows as an image does.
            else if self.leaf.vm.window_system_open()
                && match self.leaf.pair(value) {
                    Some((h, _)) if h == s.image => self.leaf.image_spec(value)?.is_some(),
                    Some((h, _)) if h == s.surface => self.leaf.surface_glyph(value).is_some(),
                    _ => false,
                } { Some(Replacement::Image(value, text_area, Value::NIL)) }
            else if self.leaf.vm.window_system_open() && self.leaf.pair(value).is_some_and(|(h, _)| h == s.tree) { Some(Replacement::Tree(value, text_area)) }
            else { None })
    }

    fn replacement(&mut self, replacement: Replacement, origin: Origin) -> R<()> {
        match replacement {
            Replacement::Nothing => Ok(()),
            Replacement::Tree(spec, text_area) => self.tree_replacement(spec, text_area, origin),
            Replacement::String(string, text_area) => {
                if self.leaf.vm.str_view(string).is_some_and(|v| v.chars == 0) { return Ok(()); }
                self.string(string, Origin { string, strpos: None, from_display: true, text_area, ..origin })
            }
            Replacement::Image(spec, text_area, slice) => {
                let image = if self.leaf.pair(spec).is_some_and(|(h, _)| h == self.syms.surface) {
                    self.leaf.surface_glyph(spec)
                } else {
                    let Some(parsed) = self.leaf.image_spec(spec)? else { return Ok(()) };
                    let window = self.view.window;
                    let face = self.leaf.vm.remapped_default_face(window).map_err(Fault::Error)?;
                    self.leaf.image_glyph(&parsed, slice, face.as_ref())?
                };
                let Some(image) = image else { return Ok(()) };
                let at = self.images.len() as u32;
                self.images.push((image, spec));
                let shape = Shape::Image { width: image.width, ascent: image.ascent, descent: image.descent, at };
                self.emit(Elem { shape, method: Method::Stretch, charpos: origin.charpos, whitespace: origin.whitespace_under,
                    text_area, strpos: origin.strpos, from_display: origin.from_display, object: origin.string, ellipsis: None, face: None });
                Ok(())
            }
            Replacement::Space(spec, text_area) => {
                let origin = Origin { text_area, ..origin };
                let shape = self.stretch_shape(spec, origin)?;
                self.emit(Elem { shape, method: Method::Stretch, charpos: origin.charpos, whitespace: origin.whitespace_under,
                    text_area: origin.text_area, strpos: origin.strpos, from_display: origin.from_display, object: origin.string, ellipsis: None, face: None });
                Ok(())
            }
        }
    }

    fn plist_get(&self, mut plist: Value, key: Value) -> Value {
        for _ in 0..self.leaf.list_limit() {
            let Some((k, rest)) = self.leaf.pair(plist) else { break };
            let Some((v, rest)) = self.leaf.pair(rest) else { break };
            if k == key { return v; }
            plist = rest;
        }
        Value::NIL
    }

    /// calc_pixel_width_or_height for a width on a window-system frame, in
    /// pixels. ANCHOR receives an `:align-to' window element's offset.
    fn pixels(&mut self, prop: Value, mut anchor: Option<&mut i64>) -> R<Option<f64>> {
        let s = self.syms;
        let v = &self.view;
        // A number counts columns; `(N)', pixels.
        let column = v.column as f64;
        if prop == Value::NIL { return Ok(Some(0.0)); }
        let mut prop = prop;
        if self.leaf.kind(prop) == super::Kind::Symbol {
            let name = self.leaf.symbol_name(prop)?;
            if ["in", "mm", "cm"].contains(&name.as_str()) { return Err(unsupported("of a display width in physical units")); }
            // On a window-system frame, the face's font's measures.
            if prop == s.height || prop == s.width { return Err(unsupported("of a font-relative display width in a displayed window")); }
            if prop == s.text { return Ok(Some((v.box_width - v.lnum) as f64)); }
            // An alignment counts the line number once, from the left.
            let once = if anchor.is_some() && !self.lnum_added && (prop == s.left || prop == s.center) { v.lnum } else { 0 };
            let elements = [(s.left, v.left_margin + once), (s.right, v.left_margin + v.box_width), (s.center, v.left_margin + (once + v.box_width) / 2),
                (s.left_fringe, v.left_margin), (s.right_fringe, v.left_margin + v.box_width), (s.left_margin, 0),
                (s.right_margin, v.left_margin + v.box_width), (s.scroll_bar, v.left_margin + v.box_width + v.right_margin)];
            if let Some(a) = anchor.as_deref_mut() && *a < 0 && let Some(&(_, at)) = elements.iter().find(|(k, _)| *k == prop) {
                *a = at;
                self.lnum_added |= once != 0;
                return Ok(Some(0.0));
            }
            let widths = [(s.left_fringe, 0), (s.right_fringe, 0), (s.left_margin, v.left_margin), (s.right_margin, v.right_margin), (s.scroll_bar, 0)];
            if !anchor.as_deref().is_some_and(|a| *a < 0) && let Some(&(_, w)) = widths.iter().find(|(k, _)| *k == prop) {
                return Ok(Some(w as f64));
            }
            self.leaf.vm.note_unknown();
            prop = self.leaf.variable_value(prop)?.unwrap_or(Value::NIL);
        }
        // While no window element anchors an alignment, a number counts
        // from the text area's edge, the line number included once.
        let once = |source: &mut Self, anchor: &Option<&mut i64>| -> f64 {
            if anchor.as_deref().is_some_and(|a| *a < 0) && !source.lnum_added { source.lnum_added = true; source.view.lnum as f64 } else { 0.0 }
        };
        if let Some(n) = self.leaf.number_value(prop) { return Ok(Some(n * column + once(self, &anchor))); }
        let Some((mut car, cdr)) = self.leaf.pair(prop) else { return Ok(None) };
        // An image spec: its own width, margins aside (img->width).
        if car == s.image && self.leaf.vm.window_system_open() && let Some(spec) = self.leaf.image_spec(prop)? {
            self.leaf.vm.note_unknown();
            let env = self.leaf.image_env(Value::NIL)?;
            let (_, entry, _) = self.leaf.image_lookup_display(&spec, &env)?;
            return Ok(Some(f64::from(entry.facts.width)));
        }
        if self.leaf.kind(car) == super::Kind::Symbol {
            if car == s.plus || car == s.minus {
                let mut total = 0.0;
                let mut first = true;
                for item in self.leaf.vm.list_values(cdr).unwrap_or_default() {
                    let Some(px) = self.pixels(item, anchor.as_deref_mut())? else { return Ok(None) };
                    if first { total = if car == s.plus { px } else { -px }; first = false; } else { total += px; }
                }
                return Ok(Some(if car == s.minus { -total } else { total }));
            }
            self.leaf.vm.note_unknown();
            car = self.leaf.variable_value(car)?.unwrap_or(Value::NIL);
        }
        let Some(units) = self.leaf.number_value(car) else { return Ok(None) };
        // (NUM . UNIT): the line number counted before UNIT's measure.
        let offset = once(self, &anchor);
        if cdr == Value::NIL { return Ok(Some(units + offset)); }
        Ok(self.pixels(cdr, anchor)?.map(|factor| units * factor + offset))
    }
}

/// A unibyte string's byte as get_next_display_element shows it: a
/// non-ASCII byte is a raw-byte character (BYTE8_TO_CHAR).
/// The index in CHARS, (byte, char) in byte order, of the first character
/// at or after BYTE; CHARS' length past its end.
fn char_at_byte(chars: &[(usize, u32)], byte: usize) -> usize {
    chars.partition_point(|&(b, _)| b < byte)
}

fn unibyte_char(b: u8) -> u32 {
    if b.is_ascii() { u32::from(b) } else { 0x3fff00 + u32::from(b) }
}

/// printablep (character.c): not a control, surrogate or unassigned
/// character. Codes beyond Unicode have no category.
fn printable(category: Option<i64>) -> bool {
    category.is_some_and(|k| ![Category::Control, Category::Surrogate, Category::Unassigned].into_iter().any(|c| cat_eq(k, c)))
}

impl Source<'_, '_> {
    /// The index of the accessible text's line holding POS.
    pub(super) fn line_of(&mut self, pos: i64) -> R<i64> {
        let begv = self.leaf.buffer_byte(self.view.buffer, self.view.begv)?;
        let at = self.leaf.buffer_byte(self.view.buffer, pos.clamp(self.view.begv, self.view.zv))?;
        let line = |byte| self.text().line_of_byte(crate::coordinates::ByteOffset(byte)).map_err(Fault::Error);
        Ok((line(at)? - line(begv)?) as i64)
    }
}

impl Source<'_, '_> {
    /// The index of the buffer line element INDEX shows, among the
    /// accessible text's (display_count_lines_logically).
    pub(super) fn line_at(&mut self, index: usize) -> R<i64> {
        let slot = self.slot(index)?;
        // Where the element shows, past text the row start skips.
        let pos = slot.elem.map(|e| e.charpos).or(slot.pre).unwrap_or(self.view.zv);
        self.line_of(pos)
    }
    /// Element INDEX, generating up to it (None past the end).
    pub(super) fn slot(&mut self, index: usize) -> R<Slot> {
        while self.slots.len() <= index && !self.ended { self.generate()?; }
        Ok(self.slots.get(index).copied().unwrap_or(Slot { pre: Some(self.next), elem: None }))
    }
}

impl Leaf<'_> {
    /// Whether the current buffer's bytes FROM..TO hold a character GNU's
    /// iterator shows as other glyphs than itself (get_next_display_element):
    /// a control or escape sequence, a raw byte, a no-break character, a
    /// glyphless character; or whether a display table maps characters or
    /// sets the escape or control glyph.
    pub(crate) fn text_shows_glyphs(&mut self, from: usize, to: usize) -> R<bool> {
        let look = Look::new(self)?;
        if let Some(table) = look.display_table
            && let Some(Object::CharTable(t)) = self.vm.object_if(table)
            && (t.parent() != Value::NIL || !t.all_nil() || t.extras().get(2..4).is_some_and(|s| s.iter().any(|&v| v != Value::NIL))) {
            return Ok(true);
        }
        let glyphless = match self.vm.object_if(look.glyphless) { Some(Object::CharTable(t)) if !t.extras().is_empty() => Some(look.glyphless), _ => None };
        let Ok(b) = self.vm.shown_text(self.vm.buffer_cell()) else { return Ok(false) };
        let len = b.len_bytes();
        let text = b.slice(ByteOffset(from.min(len))..ByteOffset(to.min(len))).map_err(Fault::Error)?;
        let mut special = vec![];
        for (at, ch) in text.char_indices() {
            let c = ch as u32;
            if (0x20..0x7f).contains(&c) || c == 0x0a || c == 0x09 { continue; }
            if c < 0x20 || c == 0x7f || b.is_raw_at(from + at) { return Ok(true); }
            special.push(c);
        }
        for c in special {
            let category = romacs_regex::emacs_char::char_general_category(c);
            let nobreak = look.nobreak != Value::NIL
                && (category.is_some_and(|k| cat_eq(k, Category::SpaceSeparator)) || matches!(c, 0xad | 0x2010 | 0x2011));
            if nobreak || (0x80..0xa0).contains(&c) || !printable(category) { return Ok(true); }
            if let Some(table) = glyphless && self.vm.char_table_get(table, c as usize).map_err(Fault::Error)? != Value::NIL { return Ok(true); }
        }
        Ok(false)
    }
}

impl Look {
    fn new(leaf: &mut Leaf<'_>) -> R<Self> {
        let var = |leaf: &mut Leaf<'_>, name: &str| -> R<Value> {
            let symbol = leaf.intern(name);
            Ok(leaf.variable_value(symbol)?.unwrap_or(Value::NIL))
        };
        Ok(Look {
            ctl_arrow: var(leaf, "ctl-arrow")? != Value::NIL,
            display_table: leaf.display_table()?,
            nobreak: var(leaf, "nobreak-char-display")?,
            nobreak_ascii: var(leaf, "nobreak-char-ascii-display")? != Value::NIL,
            raw_hex: var(leaf, "display-raw-bytes-as-hex")? != Value::NIL,
            glyphless: var(leaf, "glyphless-char-display")?,
            unibyte_via_language: var(leaf, "unibyte-display-via-language-environment")? != Value::NIL,
            line_prefix: var(leaf, "line-prefix")?,
        })
    }
}

impl Syms {
    fn new(leaf: &mut Leaf<'_>) -> Self {
        let mut i = |name: &str| leaf.intern(name);
        Syms {
            display: i("display"), invisible: i("invisible"), before: i("before-string"),
            after: i("after-string"), priority: i("priority"), line_prefix: i("line-prefix"),
            space: i("space"), when: i("when"), disable_eval: i("disable-eval"), margin: i("margin"), left_margin: i("left-margin"),
            right_margin: i("right-margin"), left_fringe: i("left-fringe"), right_fringe: i("right-fringe"), image: i("image"), surface: i("surface"), tree: i("tree"),
            slice: i("slice"), space_width: i("space-width"), height: i("height"), raise: i("raise"), min_width: i("min-width"),
            width: i(":width"), relative_width: i(":relative-width"), align_to: i(":align-to"), text: i("text"), left: i("left"),
            right: i("right"), center: i("center"), scroll_bar: i("scroll-bar"), plus: i("+"), minus: i("-"),
            zero_width: i("zero-width"), thin_space: i("thin-space"), empty_box: i("empty-box"), hex_code: i("hex-code"), escape_glyph: i("escape-glyph"), nobreak_space: i("nobreak-space"), nobreak_hyphen: i("nobreak-hyphen"),
        }
    }
}

impl Leaf<'_> {
    /// The byte of character position POS (1-based) in text buffer BUFFER.
    pub(super) fn buffer_byte(&self, buffer: Value, pos: i64) -> R<usize> {
        let Ok(b) = self.vm.shown_text(buffer) else { return Err(fault("text buffer required")) };
        Ok(b.byte_of_char(CharOffset((pos - 1).max(0) as usize)).map_err(Fault::Error)?.0)
    }
    pub(crate) fn number_value(&self, v: Value) -> Option<f64> {
        v.integer_value().map(|n| n as f64).or_else(|| self.float_value(v).ok())
    }
}

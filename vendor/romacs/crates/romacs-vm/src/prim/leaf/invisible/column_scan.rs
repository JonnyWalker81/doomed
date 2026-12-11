//! indent.c `scan_for_column`: columns along point's line as the display
//! shows them, for `current-column` and `move-to-column`. Text hidden by
//! `invisible` (without an ellipsis) counts nothing; a `display` string or
//! `(space ...)` spec counts its own width once for the text it covers.
//! Static compositions and image specs are not measured: their text counts
//! as characters, and a composed `display` string as its characters' own
//! widths, as the display draws them.
use super::{Fault, Leaf, Value};
use crate::coordinates::{ByteOffset, CharOffset};
use crate::data::Object;
use crate::known::Known;

/// Where a column scan may end: at point (`current-column`) or at the
/// accessible end (`move-to-column`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScanEnd { Point, Accessible }

/// Characters a scan counts between two polls.
const SEGMENT: i64 = 1024;

/// How far a column scan got, in character positions: where it stopped,
/// its column there, and the position, column and character of the last
/// thing it counted (`scan_for_column`'s `PREVPOS` and `PREVCOL`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColumnScan {
    pub pos: i64,
    pub column: usize,
    pub prev: (i64, usize, Option<char>),
}

impl ColumnScan {
    fn at(pos: i64) -> Self { Self { pos, column: 0, prev: (pos, 0, None) } }
    /// Counts CHARS, one per position from `pos`, toward GOAL: true once
    /// it stopped there or at a newline.
    fn fold(&mut self, chars: &mut dyn Iterator<Item = char>, rule: &crate::width_rule::WidthRule, goal: usize) -> bool {
        for c in chars {
            if self.column >= goal { return true; }
            self.prev = (self.pos, self.column, Some(c));
            if c == '\n' { return true; }
            self.column += rule.columns(u32::from(c), self.column);
            self.pos += 1;
        }
        false
    }
}

/// A `(space ...)` value as `check_display_width` tells numbers apart.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Number { Fixnum(i64), Float(f64), Other }

/// `check_display_width`'s columns of a `(space ...)` spec's `:width`
/// W, `:relative-width` R and `:align-to` A at COLUMN, before R scales
/// it. As in C, a float is read only from the last key tried: R's, then
/// A's.
#[expect(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "C's (int) (x + 0.5) on a value at most INT_MAX")]
fn space_columns(width: Number, relative: Number, align: Number, column: i64) -> Option<i64> {
    let int_max = i64::from(i32::MAX);
    let fixnum = |n, low, high| match n { Number::Fixnum(n) if (low..=high).contains(&n) => Some(n), _ => None };
    let float = |n, low: i64, high: i64| match n { Number::Float(f) if low as f64 <= f && f <= high as f64 => Some(f), _ => None };
    let align_max = int_max.saturating_add(column);
    fixnum(width, 0, int_max).or_else(|| fixnum(relative, 0, int_max))
        .or_else(|| float(relative, 0, int_max).map(|f| (f + 0.5) as i64))
        .or_else(|| fixnum(align, column, align_max).map(|n| n - column))
        .or_else(|| float(align, column, align_max).map(|f| (f + 0.5) as i64 - column))
}

/// The first of CHARS.
fn first(chars: &mut dyn Iterator<Item = char>) -> Option<char> { chars.next() }

/// A position's offset from the buffer start.
fn offset(pos: i64) -> std::result::Result<usize, Fault> {
    usize::try_from(pos - 1).map_err(|_| Fault::Error("position out of range".into()))
}

/// The position of offset AT from the buffer start.
fn position(at: usize) -> std::result::Result<i64, Fault> {
    i64::try_from(at + 1).map_err(|_| Fault::Error("position out of range".into()))
}

/// The first text-property run change and the first overlay change of
/// BUFFER after FROM, at most TO.
fn next_changes(vm: &crate::Vm, buffer: Value, (from, to): (CharOffset, CharOffset)) -> crate::Result<[CharOffset; 2]> {
    let text = vm.shown_text(buffer)?;
    let (at, limit) = (text.byte_of_char(from)?, text.byte_of_char(to)?);
    let props = text.char_of_byte(vm.next_property_boundary(buffer, at, limit)?.min(limit))?;
    Ok([props, text.char_of_byte(vm.next_overlay_change_byte(buffer, at)?.min(limit))?])
}

impl Leaf<'_> {
    /// `Fmove_to_column`'s scan toward GOAL from the start of point's line,
    /// as far as the accessible end: point is left where it stopped.
    pub(crate) fn scan_to_column(&mut self, goal: usize) -> std::result::Result<ColumnScan, Fault> {
        let scan = self.scan_for_column(ScanEnd::Accessible, goal)?;
        self.goto_char_position(scan.pos)?;
        Ok(scan)
    }

    /// `scan_for_column` from the start of point's line toward END and
    /// column GOAL: past hidden text and `display` stretches, and to a
    /// newline only when one is shown.
    pub(crate) fn scan_for_column(&mut self, end: ScanEnd, goal: usize) -> std::result::Result<ColumnScan, Fault> {
        let rule = self.vm.width_rule().map_err(Fault::Error)?;
        let (start, plain) = self.column_line(end)?;
        let start = self.line_start_position(start)?;
        let end = match end { ScanEnd::Point => self.point()?, ScanEnd::Accessible => self.buffer_shape()?.zv };
        let keys = if plain { Vec::new() } else { self.shown_keys(Known::Display)? };
        let mut scan = ColumnScan::at(start);
        // Where invisibility is next tested (GNU's `NEXT_BOUNDARY`: only
        // there, so never again once a replacement jumped past it), and
        // where a `display` spec may next start.
        let (mut hidden, mut shown) = if plain { (None, end) } else { (Some(start), start) };
        while scan.pos < end {
            self.vm.native_poll()?;
            if hidden == Some(scan.pos) {
                hidden = Some(self.skip_column_hidden(&mut scan.pos, end)?);
                if scan.pos >= end { break; }
            }
            if scan.column >= goal { break; }
            if scan.pos >= shown {
                shown = self.column_boundary(scan.pos, end, &keys)?;
                if let Some(to) = self.display_jump(&mut scan)? { hidden = hidden.filter(|&at| at >= to); continue; }
            }
            let to = hidden.unwrap_or(end).min(shown).min(scan.pos + SEGMENT);
            if self.with_chars((scan.pos, to), |chars| scan.fold(chars, &rule, goal))? { break; }
        }
        Ok(scan)
    }

    /// `skip_invisible` from POS while it lands on its own boundary: POS
    /// past text hidden with no ellipsis (text an ellipsis stands for
    /// still counts its columns), and the boundary where invisibility is
    /// next tested.
    fn skip_column_hidden(&mut self, pos: &mut i64, end: i64) -> std::result::Result<i64, Fault> {
        loop {
            let boundary = self.invisible_boundary(*pos, end)?;
            if self.invisible_at(*pos)? != 1 { return Ok(boundary); }
            *pos = boundary;
            if *pos >= end { return Ok(boundary); }
            self.vm.native_poll()?;
        }
    }

    /// `skip_invisible`'s `NEXT_BOUNDARY` after POS, at most END: the next
    /// text-property run or overlay change when that is more than 100
    /// characters after POS or at END, else where `invisible`'s text property
    /// next changes within those 100 and before the next overlay change.
    /// GNU's runs are its intervals, which may also split where no
    /// property changes.
    fn invisible_boundary(&mut self, pos: i64, end: i64) -> std::result::Result<i64, Fault> {
        let range = (CharOffset(offset(pos)?), CharOffset(offset(end)?));
        let buffer = self.vm.buffer_cell();
        let changes = next_changes(self.vm, buffer, range).map_err(Fault::Error)?;
        let [props, overlay] = [position(changes[0].0)?, position(changes[1].0)?];
        if props > pos + 100 || props >= end { return Ok(props.min(end)); }
        let cap = (pos + 100).min(end).min(overlay);
        let (at, limit, key) = (Value::integer(pos).map_err(Fault::Error)?, Value::integer(cap).map_err(Fault::Error)?, self.known_symbol(Known::Invisible));
        let next = self.vm.next_single_property_change_values(at, key, Value::NIL, limit)?;
        Ok(next.integer_value().unwrap_or(cap).clamp(pos + 1, end))
    }

    /// `check_display_width`'s jump at SCAN's position: a `display`
    /// replacement's columns counted there and, when it covers text, the
    /// position after it, where SCAN goes on.
    fn display_jump(&mut self, scan: &mut ColumnScan) -> std::result::Result<Option<i64>, Fault> {
        let Some((width, to)) = self.display_columns(scan.pos, scan.column)? else { return Ok(None) };
        scan.prev = (scan.pos, scan.column, self.with_chars((scan.pos, scan.pos + 1), first)?);
        scan.column += width;
        if to <= scan.pos { return Ok(None); }
        scan.pos = to;
        Ok(Some(to))
    }

    /// The byte where point's line starts, and whether the text from it
    /// to END (with `ScanEnd::Accessible`, through the newline that ends
    /// the line) has no `invisible` or `display` char property: then
    /// nothing there is skipped or measured. A unibyte buffer is plain only
    /// with no properties or overlays at all.
    pub(crate) fn column_line(&mut self, end: ScanEnd) -> std::result::Result<(usize, bool), Fault> {
        use crate::text::Newlines as _;
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let keys = [Known::Invisible, Known::Display].map(|k| self.known_symbol(k));
        let (vm, buffer) = (&*self.vm, self.vm.buffer_cell());
        match &vm.objects[index] {
            Object::Buffer(b) => {
                let (r, point, body) = (b.accessible(), b.point.0, b.body());
                let start = body.previous_newline(point, r.start.0).map_or(r.start.0, |at| at + 1);
                let stop = match end {
                    ScanEnd::Point => point,
                    ScanEnd::Accessible => body.next_newline(point, r.end.0).map_or(r.end.0, |at| at + 1),
                };
                Ok((start, keys.iter().all(|&key| vm.char_property_absent(buffer, key, start..stop))))
            }
            Object::ByteBuffer(b) => {
                let start = b.store_text().previous_newline(b.point.0, b.restriction.start.0).map_or(b.restriction.start.0, |at| at + 1);
                let plain = b.store().props_is_empty() && vm.overlay_store(buffer).is_none_or(|s| s.overlay_values.is_empty());
                Ok((start, plain))
            }
            _ => Err(Fault::Error("buffer required".into())),
        }
    }

    /// The position of byte START of the current buffer.
    fn line_start_position(&mut self, start: usize) -> std::result::Result<i64, Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        match &self.vm.objects[index] {
            Object::Buffer(b) => position(b.char_of_byte(ByteOffset(start)).map_err(Fault::Error)?.0),
            _ => position(start),
        }
    }

    /// The text properties whose runs decide char property NAME, a
    /// unibyte buffer mirrored first so its overlays can be read.
    pub(crate) fn shown_keys(&mut self, name: Known) -> std::result::Result<Vec<crate::properties::Key>, Fault> {
        let buffer = self.vm.buffer_cell();
        self.vm.mirror_shown(buffer).map_err(Fault::Error)?;
        let property = self.known_symbol(name);
        self.vm.deciding_keys(property).map_err(Fault::Error)
    }

    /// The first position after POS, at most END, where `display` or an
    /// overlay may change.
    fn column_boundary(&mut self, pos: i64, end: i64, keys: &[crate::properties::Key]) -> std::result::Result<i64, Fault> {
        let buffer = self.vm.buffer_cell();
        self.vm.next_keys_change(buffer, (pos, end), keys).map_err(Fault::Error)
    }

    /// `invisible_kind` of the `invisible` char property at POS of the
    /// current buffer, every overlay counted (`invisible-p`).
    pub(crate) fn invisible_at(&mut self, pos: i64) -> std::result::Result<u8, Fault> {
        let (key, at) = (self.known_symbol(Known::Invisible), Value::integer(pos).map_err(Fault::Error)?);
        let property = self.vm.get_char_property_values(at, key, Value::NIL).map_err(Fault::Error)?;
        self.invisible_kind(property)
    }

    /// `check_display_width` at POS, at COLUMN: the columns of a `display`
    /// string or `(space ...)` spec there, and the position after the text
    /// it covers (its overlay's end, else its text property's eq run end).
    fn display_columns(&mut self, pos: i64, column: usize) -> std::result::Result<Option<(usize, i64)>, Fault> {
        let (key, at) = (self.known_symbol(Known::Display), Value::integer(pos).map_err(Fault::Error)?);
        let (spec, overlay) = self.vm.get_char_property_and_overlay_values(at, key, Value::NIL).map_err(Fault::Error)?;
        if spec == Value::NIL { return Ok(None); }
        let Some(width) = self.display_spec_columns(spec, pos, column)? else { return Ok(None) };
        let end = if overlay == Value::NIL {
            self.vm.next_single_property_change_values(at, key, Value::NIL, Value::NIL)?.integer_value()
        } else {
            self.vm.overlay_positions(overlay).map_err(Fault::Error)?.map(|(_, end)| end)
        };
        // GNU's run may end past a narrowing and leave point there; the
        // accessible end stops it.
        let zv = self.buffer_shape()?.zv;
        Ok(Some((width, end.unwrap_or(zv).min(zv))))
    }

    /// The columns SPEC, a `display` value at POS and COLUMN, takes: a
    /// string's `string-width`, a `(space ...)` spec's width; else None.
    fn display_spec_columns(&mut self, spec: Value, pos: i64, column: usize) -> std::result::Result<Option<usize>, Fault> {
        if self.vm.str_view(spec).is_some() {
            let size = self.string_shape(spec)?.0;
            return Ok(self.uncomposed_width(spec, 0, size)?.integer_value().and_then(|w| usize::try_from(w).ok()));
        }
        let Some((head, plist)) = self.pair(spec) else { return Ok(None) };
        if head != self.intern("space") { return Ok(None); }
        let [width, relative, align] = [":width", ":relative-width", ":align-to"].map(|k| self.space_value(plist, k));
        let column = i64::try_from(column).map_err(|_| Fault::Error("column out of range".into()))?;
        let Some(columns) = space_columns(width.0, relative.0, align.0, column) else { return Ok(None) };
        // :relative-width scales by the covered character's width.
        let scale = match self.char_code_at(pos)? {
            Some(c) if relative.1 && !self.buffer_shape()?.unibyte => self.covered_width(c)?,
            _ => 1,
        };
        Ok(usize::try_from(columns).ok().map(|w| w * scale))
    }

    /// `MULTIBYTE_BYTES_WIDTH`'s columns of C, the code of a character a
    /// display spec covers (a raw byte's own): a display-table vector's
    /// glyph count, else its own width.
    fn covered_width(&mut self, c: u32) -> std::result::Result<usize, Fault> {
        if let Some(table) = self.display_table()? {
            let entry = self.vm.char_table_get(table, c as usize).map_err(Fault::Error)?;
            if let Ok(glyphs) = self.vector_len(entry) { return Ok(glyphs.min(1000)); }
        }
        Ok(self.vm.width_rule().map_err(Fault::Error)?.width(c))
    }

    /// The code of the character at POS of the current buffer, a raw
    /// byte's included.
    fn char_code_at(&mut self, pos: i64) -> std::result::Result<Option<u32>, Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let text = crate::text_access::TextRef::of(&self.vm.objects[index]).map_err(Fault::Error)?;
        text.char_of_char(CharOffset(offset(pos)?)).map_err(Fault::Error)
    }

    /// KEY's value in a `(space ...)` PLIST as a number, and whether it is
    /// there and non-nil.
    fn space_value(&mut self, mut plist: Value, key: &str) -> (Number, bool) {
        let key = self.intern(key);
        for _ in 0..self.list_limit() {
            let Some((k, rest)) = self.pair(plist) else { break };
            let Some((v, rest)) = self.pair(rest) else { break };
            if k == key {
                let number = v.integer_value().map(Number::Fixnum)
                    .or_else(|| self.float_value(v).ok().map(Number::Float)).unwrap_or(Number::Other);
                return (number, v != Value::NIL);
            }
            plist = rest;
        }
        (Number::Other, false)
    }

    /// F over the characters of positions FROM..TO of the current buffer,
    /// one per position as columns read them (a raw byte as its stand-in),
    /// cut after the first newline.
    fn with_chars<T>(&mut self, (from, to): (i64, i64), f: impl FnOnce(&mut dyn Iterator<Item = char>) -> T) -> std::result::Result<T, Fault> {
        use crate::text::Newlines as _;
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        match &self.vm.objects[index] {
            Object::Buffer(b) => {
                let byte = |pos| b.byte_of_char(CharOffset(offset(pos)?)).map_err(Fault::Error);
                let (start, end) = (byte(from)?.0, byte(to)?.0);
                let end = b.body().next_newline(start, end).map_or(end, |at| at + 1);
                let text = b.slice_standing_in(ByteOffset(start)..ByteOffset(end), &crate::text::COLUMN_STAND_INS).map_err(Fault::Error)?;
                Ok(f(&mut text.chars()))
            }
            Object::ByteBuffer(b) => {
                let (start, end) = (offset(from)?, offset(to)?);
                let end = b.store_text().next_newline(start, end).map_or(end, |at| at + 1);
                let bytes = b.slice_bytes(start..end).map_err(Fault::Error)?;
                Ok(f(&mut bytes.iter().map(|&byte| if byte < 128 { char::from(byte) } else { '\u{80}' })))
            }
            _ => Err(Fault::Error("buffer required".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{space_columns, Number::{Fixnum, Float, Other}};

    #[test]
    fn space_width_reads_numbers_as_check_display_width_does() {
        assert_eq!(space_columns(Fixnum(7), Other, Other, 2), Some(7));
        assert_eq!(space_columns(Float(3.0), Other, Other, 2), None, "a float :width is never read");
        assert_eq!(space_columns(Other, Float(1.6), Other, 2), Some(2));
        assert_eq!(space_columns(Fixnum(3), Fixnum(1), Other, 2), Some(3));
        assert_eq!(space_columns(Other, Other, Fixnum(10), 2), Some(8));
        assert_eq!(space_columns(Other, Other, Fixnum(2), 6), None, "an :align-to behind the column");
        assert_eq!(space_columns(Other, Other, Float(9.6), 2), Some(8));
        assert_eq!(space_columns(Fixnum(-1), Other, Other, 0), None);
    }
}

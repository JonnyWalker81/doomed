//! Owned scalar snapshot; no buffer borrow escapes this non-collecting leaf.
use super::*;
use crate::coordinates::CharOffset;
use std::ops::Range;

impl Leaf<'_> {
    pub fn following_character(&mut self) -> std::result::Result<Value, Fault> {
        let text = self.vm.current_text().map_err(Fault::Error)?;
        let point = text.point();
        let code = if point >= text.accessible().end {
            0
        } else {
            text.char_at(point).map_err(Fault::Error)?.unwrap_or(0)
        };
        Value::integer(code).map_err(Fault::Error)
    }

    pub fn character_before(&mut self, position: Value) -> std::result::Result<Value, Fault> {
        use crate::coordinates::ByteOffset;
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        // GNU marker positions are byte positions in the marker's own buffer,
        // then interpreted against the current buffer's accessible interval.
        let marker_byte = match self.vm.object_if(position) {
            Some(data::Object::Marker(marker)) => {
                let anchor = marker.anchor.ok_or_else(|| Fault::Error("Marker does not point anywhere".into()))?;
                let buffer = self.vm.marker_anchors(marker.buffer).map_err(|_| Fault::Error("Marker does not point anywhere".into()))?;
                Some(buffer.resolve(anchor).ok_or_else(|| Fault::Error("Marker does not point anywhere".into()))?)
            }
            _ => None,
        };
        let scalar = if position == Value::NIL || marker_byte.is_some() { None } else {
            let n = self.bigint_value(position).ok_or_else(|| Fault::Wrong("integer-or-marker-p", position))?;
            Some(i64::try_from(&n).unwrap_or(if n.sign() == num_bigint::Sign::Minus { i64::MIN } else { i64::MAX }))
        };
        let text = self.vm.text_at(index).map_err(Fault::Error)?;
        let accessible = text.accessible();
        let at = if let Some(p) = scalar {
            let (beginning, end) = text.bounds().map_err(Fault::Error)?;
            if p <= beginning || p > end {
                return Ok(Value::NIL);
            }
            text.byte_of_char(CharOffset((p - 1) as usize))
                .map_err(Fault::Error)?
                .0
        } else {
            marker_byte.unwrap_or(text.point().0)
        };
        if at <= accessible.start.0 || at > accessible.end.0 {
            return Ok(Value::NIL);
        }
        let result = text.char_before(ByteOffset(at)).map_err(Fault::Error)?;
        result.map_or(Ok(Value::NIL), |c| Value::integer(c).map_err(Fault::Error))
    }

    /// The current buffer's index, point and accessible region, in bytes.
    fn point_in_region(&mut self) -> std::result::Result<(usize, usize, Range<usize>), Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let text = self.vm.text_at(index).map_err(Fault::Error)?;
        let accessible = text.accessible();
        Ok((index, text.point().0, accessible.start.0..accessible.end.0))
    }

    /// Whether byte AT of buffer INDEX is a newline. As GNU's bolp and eolp
    /// test the adjacent byte: a newline is one byte in the multibyte form
    /// and never part of another character, so no position is converted.
    fn newline_byte(&self, index: usize, at: usize) -> bool {
        self.vm.text_at(index).is_ok_and(|t| t.newline_at(at))
    }

    /// Whether point is at the accessible region's (beginning, end).
    pub fn point_at_bounds(&mut self) -> std::result::Result<(bool, bool), Fault> {
        let (_, point, region) = self.point_in_region()?;
        Ok((point == region.start, point == region.end))
    }

    /// Whether point begins a line: at the accessible beginning or after a newline.
    pub fn point_at_line_start(&mut self) -> std::result::Result<bool, Fault> {
        let (index, point, region) = self.point_in_region()?;
        Ok(point == region.start || self.newline_byte(index, point - 1))
    }

    /// Whether point ends a line: at the accessible end or before a newline.
    pub fn point_at_line_end(&mut self) -> std::result::Result<bool, Fault> {
        let (index, point, region) = self.point_in_region()?;
        Ok(point == region.end || self.newline_byte(index, point))
    }
}

impl Leaf<'_> {
    /// fns.c Fline_number_at_pos: one more than the newlines from the
    /// accessible start (the buffer start when ABSOLUTE) to POSITION.
    pub fn line_number_at_pos(&mut self, position: Value, absolute: Value) -> std::result::Result<Value, Fault> {
        // display_count_lines: with `selective-display' t, a CR ends a line too.
        let name = self.intern("selective-display");
        let selective = self.variable_value(name)?.is_some_and(|v| v != Value::NIL && v.integer_value().is_none());
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let size = self
            .vm
            .text_at(index)
            .and_then(crate::text_access::TextRef::z)
            .map_err(Fault::Error)?
            - 1;

        let mut pos = match self.marker_position(position) {
            Some(Some(n)) => n,
            Some(None) => return Err(Fault::Error("Marker does not point anywhere".into())),
            None if position == Value::NIL => self.point()?,
            None => {
                let pos = position.integer_value().ok_or_else(|| Fault::Wrong("fixnump", position))?;
                if pos < 1 || pos > size + 1 {
                    return Err(Fault::Range3(position, Value::integer(1).unwrap(), Value::integer(size + 1).map_err(Fault::Error)?));
                }
                pos
            }
        };
        let (low, high) = self
            .vm
            .text_at(index)
            .and_then(crate::text_access::TextRef::bounds)
            .map_err(Fault::Error)?;
        let start = if absolute == Value::NIL { pos = pos.clamp(low, high); low } else { 1 };
        let byte = |c: i64| {
            let text = self.vm.text_at(index).map_err(Fault::Error)?;
            text.byte_of_char(CharOffset((c - 1) as usize)).map(|b| b.0).map_err(Fault::Error)
        };
        let (from, to) = (byte(start)?, byte(pos.max(start))?);
        let breaks = |bytes: &[u8]| bytes.iter().filter(|&&c| c == b'\n' || (selective && c == b'\r')).count();
        let mut newlines = 0usize;
        let text = self.vm.text_at(index).map_err(Fault::Error)?;
        let _ = text.for_each_chunk::<std::convert::Infallible>(from..to, |chunk, _| {
            newlines += breaks(chunk);
            Ok(true)
        });
        Value::integer(newlines as i64 + 1).map_err(Fault::Error)
    }
}

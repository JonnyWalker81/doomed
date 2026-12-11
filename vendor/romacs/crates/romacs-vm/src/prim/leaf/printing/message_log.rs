//! Buffer selection and byte edits for xdisp.c's message_dolog.
use super::super::{Fault, Leaf, Result, Value, data::Object};
use crate::{coordinates::ByteOffset, text::Newlines};
use std::ops::Range;

impl Leaf<'_> {
    /// An established log can append a whole message without running its
    /// Lisp setup. Use that setup for mode initialization, pending part
    /// lines, or a store that needs to call a variable watcher.
    pub(crate) fn try_append_whole_message(
        &mut self,
        text: Value,
    ) -> std::result::Result<bool, Fault> {
        let newline = self.vm.slot("romacs--message-log-need-newline");
        let deactivate = self.vm.slot("deactivate-mark");
        let undo = self.vm.slot("buffer-undo-list");
        if self.vm.variable_value(newline).map_err(Fault::Error)? != Value::NIL
            || !self.vm.mutator.deferred_writes.is_empty()
            || [newline, deactivate, undo]
                .into_iter()
                .any(|slot| self.vm.variable_trapped(self.vm.indirect_variable(slot)))
        {
            return Ok(false);
        }

        let name = self.vm.slot("messages-buffer-name");
        let name = self.vm.variable_value(name).map_err(Fault::Error)?;
        let Some(name) = self.vm.buffer_name_text(name) else {
            return Ok(false);
        };
        let Some(buffer) = self.vm.named_buffer(&name) else {
            return Ok(false);
        };
        let current = self.vm.buffer_cell();
        if current == Value::NIL {
            return Ok(false);
        }
        let mark = self.vm.variable_value(deactivate).map_err(Fault::Error)?;
        if mark == Value::UNBOUND {
            return Ok(false);
        }

        self.vm.set_buffer_cell(buffer);
        let appended = self.append_full_log_without_watchers(text, undo);
        self.vm.set_buffer_cell(current);
        appended?;

        self.vm
            .assign_variable(deactivate, mark)
            .map_err(Fault::Error)?;
        self.vm
            .assign_variable(newline, Value::NIL)
            .map_err(Fault::Error)?;
        Ok(true)
    }

    fn append_full_log_without_watchers(
        &mut self,
        text: Value,
        undo: usize,
    ) -> std::result::Result<(), Fault> {
        self.vm
            .assign_variable(undo, Value::TRUE)
            .map_err(Fault::Error)?;
        let symbol = self.intern("message-log-max");
        let limit = self
            .variable_value(symbol)?
            .ok_or_else(|| Fault::VoidVariable(symbol))?;
        let max = limit.integer_value().and_then(|n| usize::try_from(n).ok());
        self.append_message_log(text, false, max)
    }

    /// Append without properties or change hooks, preserving point and narrowing.
    pub(crate) fn append_message_log(
        &mut self,
        text: Value,
        part: bool,
        max: Option<usize>,
    ) -> std::result::Result<(), Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let view = self.vm.text_at(index).map_err(Fault::Error)?;
        let (point, bounds, end) = (view.point(), view.accessible(), view.len_bytes());
        let buffer = self.vm.buffer_cell();
        let marker = if point.0 == end {
            None
        } else {
            let position = self.vm.char_position(buffer, point)?;
            Some(self.vm.watch_marker(buffer, position, false)?)
        };
        let restriction = if bounds.start.0 == 0 && bounds.end.0 == end {
            None
        } else {
            let saved = self.save_restriction_data()?;
            // Widen even under a labeled restriction. Its markers still
            // follow the edits, and its label stays in force after this call.
            self.vm.text_at_mut(index).map_err(Fault::Error)?.widen();
            Some(saved)
        };
        let edited = self.edit_message_log(index, text, part, max, end);
        if let Some(restriction) = restriction {
            self.restore_restriction_data(restriction)?;
        }
        if let Some(marker) = marker {
            let position = self.vm.release_marker(marker)?;
            let (_, low, high) = self.point_extent()?;
            self.goto_char_position(position.clamp(low, high))?;
        }
        edited
    }

    fn edit_message_log(
        &mut self,
        index: usize,
        text: Value,
        part: bool,
        max: Option<usize>,
        end: usize,
    ) -> std::result::Result<(), Fault> {
        let view = self.string_view_from(text, 0)?;
        let unibyte = matches!(self.vm.objects[index], Object::ByteBuffer(_));
        let extra = usize::from(!part);
        let mut bytes = if unibyte && view.multibyte {
            let mut bytes = Vec::with_capacity(view.len() + extra);
            bytes.extend(view.chars().map(|code| code as u8));
            bytes
        } else if !unibyte && !view.multibyte && !view.bytes.is_ascii() {
            crate::text::octets_to_multibyte(view.bytes)
        } else {
            let mut bytes = Vec::with_capacity(view.bytes.len() + extra);
            bytes.extend_from_slice(view.bytes);
            bytes
        };
        if !part {
            bytes.push(b'\n');
        }
        self.set_point_byte(end)?;
        self.edit_log_bytes(index, end..end, &bytes, false)?;
        if part {
            return Ok(());
        }

        let end = self.message_log_end(index);
        let text = self.vm.text_at(index).map_err(Fault::Error)?;
        let duplicate = duplicate_lines(&text, end, |r| {
            text.internal_bytes(ByteOffset(r.start)..ByteOffset(r.end))
        })
        .map_err(Fault::Error)?;
        if let Some((old, count)) = duplicate {
            self.edit_log_bytes(index, old, b"", false)?;
            if count > 1 {
                let suffix = format!(" [{count} times]");
                let at = self.message_log_end(index) - 1;
                self.set_point_byte(at)?;
                self.edit_log_bytes(index, at..at, suffix.as_bytes(), true)?;
                self.set_point_byte(self.message_log_end(index))?;
            }
        }

        if let Some(max) = max {
            let end = self.message_log_end(index);
            let text = self.vm.text_at(index).map_err(Fault::Error)?;
            let lines = text.line_of_byte(ByteOffset(end)).map_err(Fault::Error)?;
            let keep = if lines <= max {
                0
            } else {
                text.byte_of_line(lines - max).map_err(Fault::Error)?.0
            };
            self.edit_log_bytes(index, 0..keep, b"", false)?;
        }
        Ok(())
    }

    fn message_log_end(&self, index: usize) -> usize {
        self.vm.text_at(index).map_or(0, crate::text_access::TextRef::len_bytes)
    }

    /// The buffer's byte edit, with its normal marker, indirect-buffer,
    /// overlay and redisplay updates. The message log has undo disabled.
    fn edit_log_bytes(
        &mut self,
        index: usize,
        r: Range<usize>,
        text: &[u8],
        before: bool,
    ) -> std::result::Result<(), Fault> {
        if r.is_empty() && text.is_empty() {
            return Ok(());
        }
        let marks = self.vm.family_record(index);
        let region = ByteOffset(r.start)..ByteOffset(r.end);
        let edited = self
            .vm
            .text_at_mut(index)
            .and_then(|mut target| target.replace_with_bias_emptied(region, text, before));
        self.vm.family_fetch(marks);
        let emptied = edited.map_err(Fault::Error)?;
        self.vm
            .evaporate_overlays(self.vm.buffer_cell(), emptied)
            .map_err(Fault::Error)?;
        self.vm.display_state.version += 1;
        Ok(())
    }
}

/// Read the last two LF-terminated lines, excluding their newlines.
fn duplicate_lines<'a>(
    text: &impl Newlines,
    end: usize,
    bytes: impl Fn(Range<usize>) -> Result<std::borrow::Cow<'a, [u8]>>,
) -> Result<Option<(Range<usize>, i64)>> {
    let line_end = end - 1;
    let Some(previous_end) = text.previous_newline(line_end, 0) else {
        return Ok(None);
    };
    let previous_start = text
        .previous_newline(previous_end, 0)
        .map_or(0, |at| at + 1);
    let previous = bytes(previous_start..previous_end)?;
    let line = bytes(previous_end + 1..line_end)?;
    Ok(duplicates(&previous, &line).map(|count| (previous_start..previous_end + 1, count)))
}

fn duplicates(previous: &[u8], line: &[u8]) -> Option<i64> {
    match previous.strip_prefix(line) {
        Some(b"") => Some(2),
        Some(suffix) => {
            let number = suffix.strip_prefix(b" [")?.strip_suffix(b" times]")?;
            // strtoimax accepts leading C whitespace and a sign.
            let number = std::str::from_utf8(number)
                .ok()?
                .trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r'])
                .parse::<i64>()
                .ok()?;
            (number > 0).then_some(number)?.checked_add(1)
        }
        None => {
            let common = previous
                .iter()
                .zip(line)
                .take_while(|(a, b)| a == b)
                .count();
            previous[..common]
                .windows(3)
                .any(|s| s == b"...")
                .then_some(1)
        }
    }
}

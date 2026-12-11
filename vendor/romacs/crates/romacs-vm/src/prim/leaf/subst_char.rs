//! editfns.c Fsubst_char_in_region: same-width characters rewritten in
//! place inside modify_text's bracket (prims/subst_char.rs), each recorded
//! as record_change does unless NOUNDO.
use super::*;
use crate::coordinates::{ByteOffset, CharOffset};

impl Leaf<'_> {
    /// validate_region and the characters' checks, then the character
    /// positions of START..END holding FROM, and END.
    pub fn subst_char_hits(&mut self, start: Value, end: Value, from: Value, to: Value) -> std::result::Result<(Vec<i64>, i64), Fault> {
        let position = |v: Value| match self.marker_position(v) {
            Some(Some(n)) => Ok(n),
            Some(None) => Err(Fault::Error("Marker does not point anywhere".into())),
            None => v.integer_value().ok_or_else(|| Fault::Wrong("integer-or-marker-p", v)),
        };
        let (mut lo, mut hi) = (position(start)?, position(end)?);
        if lo > hi { std::mem::swap(&mut lo, &mut hi); }
        let character = |v: Value| v.integer_value().filter(|&c| (0..=crate::lstring::MAX_CHAR as i64).contains(&c))
            .map(|c| c as u32).ok_or_else(|| Fault::Wrong("characterp", v));
        let (from_c, to_c) = (character(from)?, character(to)?);
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let text = self.vm.text_at(index).map_err(Fault::Error)?;
        let multibyte = text.multibyte();
        let (begv, zv) = text.bounds().map_err(Fault::Error)?;
        // validate_region: args_out_of_range_3 (current_buffer, START, END).
        if lo < begv || hi > zv {
            let buffer = self.vm.buffer_cell();
            let data = self.cons(end, Value::NIL);
            let data = self.cons(start, data);
            let data = self.cons(buffer, data);
            return Err(Fault::Signal(self.intern("args-out-of-range"), data));
        }
        if multibyte && crate::lstring::char_string(from_c, &mut [0; 5]) != crate::lstring::char_string(to_c, &mut [0; 5]) {
            return Err(Fault::Error("Characters in \u{2018}subst-char-in-region\u{2019} have different byte-lengths".into()));
        }
        let position = |at: i64| usize::try_from(at - 1).map_err(|_| Fault::Error("Args out of range".into()));
        let span = position(lo)?..position(hi)?;
        let chunk = if multibyte { super::quit_poll::POLL_STEPS as usize } else { 1 << 16 };
        Ok((self.find_subst_hits(index, span, from_c, chunk)?, hi))
    }

    /// A quit during this scan leaves the buffer untouched.
    fn find_subst_hits(&mut self, index: usize, span: std::ops::Range<usize>, from: u32, chunk: usize)
                       -> std::result::Result<Vec<i64>, Fault> {
        let mut hits = Vec::new();
        for start in span.clone().step_by(chunk) {
            let part = start..span.end.min(start + chunk);
            let text = self.vm.text_at(index).map_err(Fault::Error)?;
            for at in part {
                if text.char_of_char(CharOffset(at)).map_err(Fault::Error)? == Some(from) {
                    hits.push(at as i64 + 1);
                }
            }
            self.native_poll()?;
        }
        Ok(hits)
    }

    /// modify_text's tail for a change of POS..END once its hooks ran: the
    /// first-change entry (none with NOUNDO, which turns undo off) and the
    /// modification count, which NOUNDO keeps from marking the buffer.
    pub fn modify_text_tail(&mut self, pos: i64, end: i64, noundo: bool) -> std::result::Result<(), Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let buffer = self.current_buffer()?;
        if !noundo && !self.vm.buffer_state(buffer).map_err(Fault::Error)?.modified() {
            self.vm.record_first_change().map_err(Fault::Error)?;
        }
        let mut target = self.vm.text_at_mut(index).map_err(Fault::Error)?;
        let state = target.state_mut();
        state.record_text_change((end - pos) as usize);
        if noundo { state.modification.keep_unmodified(); }
        Ok(())
    }

    /// The rewrite of each character at HITS to TO, recorded as a deletion
    /// and an insertion (record_change) unless NOUNDO.
    pub fn subst_char_write(&mut self, hits: &[i64], to: Value, noundo: bool) -> std::result::Result<(), Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let to_c = to.integer_value().expect("checked character") as u32;
        let mut encoded = [0; 5];
        let width = crate::lstring::char_string(to_c, &mut encoded);
        let text = &encoded[..width];
        let byte_buf = [to_c as u8];
        // NOPOLL: the hits, each a same-width overwrite; inside modify_text's
        // bracket, which a quit would leave without its after-change call.
        for &at in hits {
            if !noundo { self.vm.record_change(index, at).map_err(Fault::Error)?; }
            let mut target = self.vm.text_at_mut(index).map_err(Fault::Error)?;
            let replacement = if target.read().multibyte() { text } else { &byte_buf };
            let byte = target.read().byte_of_char(CharOffset((at - 1) as usize)).map_err(Fault::Error)?;
            target.overwrite(byte..ByteOffset(byte.0 + replacement.len()), replacement).map_err(Fault::Error)?;
        }
        self.vm.display_state.version += 1;
        Ok(())
    }
}

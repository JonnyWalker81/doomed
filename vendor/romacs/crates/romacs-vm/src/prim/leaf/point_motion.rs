//! Point's motion by characters and lines in the current buffer, within
//! its accessible region; no buffer borrow escapes these non-collecting
//! leaves.
use super::*;
use crate::coordinates::{ByteOffset, CharOffset};

impl Leaf<'_> {
    /// cmds.c move_point: point COUNT characters on, stopped at the
    /// accessible region's edge, which signals `beginning-of-buffer' or
    /// `end-of-buffer' with point left there.
    pub fn move_point_chars(&mut self, count: i64) -> std::result::Result<(), Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let (to, target, low, high) = {
            let read = self.vm.text_at(index).map_err(Fault::Error)?;
            let point = read.pt().map_err(Fault::Error)?;
            let (low, high) = read.bounds().map_err(Fault::Error)?;
            let target = point.saturating_add(count);
            (read.byte_of_char(CharOffset((target.clamp(low, high) - 1) as usize)).map_err(Fault::Error)?, target, low, high)
        };
        self.vm.put_point(index, to)?;
        match edge(target, low, high) {
            Some(condition) => Err(Fault::Signal(self.intern(condition), Value::NIL)),
            None => Ok(()),
        }
    }

    /// cmds.c Fforward_line: point COUNT lines on (to the start of a line,
    /// point's own for 0), within the accessible region; the lines short.
    pub fn move_point_lines(&mut self, count: i64) -> std::result::Result<i64, Fault> {
        let index = self.vm.buffer_index().map_err(Fault::Error)?;
        let (to, short) = {
            let text = self.vm.text_at(index).map_err(Fault::Error)?;
            let range = text.accessible();
            crate::prim::line_motion(&text, range.start.0..range.end.0, text.point().0, count)
        };
        self.vm.put_point(index, ByteOffset(to))?;
        Ok(short)
    }
}

/// The condition a motion to TARGET signals past LOW..HIGH.
fn edge(target: i64, low: i64, high: i64) -> Option<&'static str> {
    if target < low { Some("beginning-of-buffer") } else if target > high { Some("end-of-buffer") } else { None }
}

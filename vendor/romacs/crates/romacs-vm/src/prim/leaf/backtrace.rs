use super::*;
impl Leaf<'_> {
    /// The call stack as bounded JSON (`inspect.rs').
    pub(crate) fn inspect_frames(&mut self) -> Value {
        let text = self.vm.inspect_snapshot();
        self.make_string(text.into_bytes(), true)
    }
    /// `mapbacktrace`'s start: BASE's point (`Cursor::encode`).
    pub(crate) fn backtrace_first(&self, base: Value) -> std::result::Result<Option<usize>, Fault> {
        Ok(self.vm.backtrace_start(base)?.map(crate::backtrace::Cursor::encode))
    }
    /// The entry at the point TOKEN encodes, and the next point out, 0 at
    /// the bottom. A point the stack has fallen below names nothing.
    pub(crate) fn backtrace_entry(
        &mut self,
        token: usize,
    ) -> std::result::Result<Option<(Vec<Value>, usize)>, Fault> {
        let Some(at) = crate::backtrace::Cursor::decode(token).filter(|&at| self.vm.backtrace_top().contains(at)) else {
            return Ok(None);
        };
        let Some((entry, below)) = self.vm.backtrace_step(at) else { return Ok(None) };
        let next = self.vm.backtrace_step(below).map_or(0, |_| below.encode());
        Ok(Some((self.vm.backtrace_frame_values(entry).to_vec(), next)))
    }
    /// The (EVALD FUNCTION ARGS FLAGS) of the activation NFRAMES out from
    /// BASE's, if there is one.
    pub(crate) fn backtrace_frame_at(&mut self, nframes: Value, base: Value) -> std::result::Result<Option<Vec<Value>>, Fault> {
        Ok(self.vm.backtrace_frame_index(nframes, base)?.map(|entry| self.vm.backtrace_frame_values(entry).to_vec()))
    }
    pub(crate) fn backtrace_locals(&mut self, level: Value, base: Value) -> super::super::Out {
        self.vm.backtrace_locals(level, base)
    }
    pub(crate) fn backtrace_frames_and_locals(&mut self, base: Value) -> super::super::Out {
        self.vm.backtrace_frames_and_locals(base)
    }
    /// GNU Fbacktrace_debug: FLAG, after setting the frame's flag to it.
    pub(crate) fn backtrace_debug(&mut self, level: Value, flag: Value, base: Value) -> super::super::Out {
        if let Some(entry) = self.vm.backtrace_frame_index(level, base)? {
            self.vm.backtrace_set_debug(entry, flag != Value::NIL);
        }
        Ok(flag)
    }
    /// `backtrace-eval`'s unrewind to the activation NFRAMES out from
    /// BASE's: what was swapped, as four integers for the rewind.
    pub(crate) fn backtrace_unrewind(&mut self, nframes: Value, base: Value) -> super::super::Out {
        let entry = self.vm.backtrace_frame_index(nframes, base)?
            .ok_or_else(|| Fault::Error("Activation frame not found!".into()))?;
        let span = self.vm.backtrace_unrewind(entry).map_err(Fault::Error)?;
        let span = span.map(|n| Value::integer(n as i64).expect("backtrace span"));
        Ok(self.vm.list_value(&span))
    }
    pub(crate) fn backtrace_rewind(&mut self, span: Value) -> super::super::Out {
        let mut parts = [0usize; 4];
        let mut tail = span;
        for part in &mut parts {
            let (head, rest) = self.vm.cons_pair(tail).map_err(|_| Fault::Wrong("consp", span))?;
            *part = head.integer_value().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| Fault::Wrong("wholenump", head))?;
            tail = rest;
        }
        self.vm.backtrace_rewind(parts).map_err(Fault::Error)?;
        Ok(Value::NIL)
    }
}

//! GNU `handle_fontified_prop` (`xdisp.c:4667`) for redisplay: the walk
//! over the positions the display iterator would call `fontification-
//! functions` at (`fontify_next`), and the calls, as `dsafe_call1` makes
//! them. The functions are Lisp; the walk is not, and holds nothing but
//! its root frames across them.
use crate::*;
use gc::RootFrame;
use threaded::Escape;

/// What a signal from a function logs, to *Messages* only (GNU `add_to_log`).
const LOG: &str = "(lambda (function pos condition data) \
  (let ((inhibit-message t)) \
    (message \"%s\" (format \"Error during redisplay: %S signaled %S\" (list function pos) (cons condition data)))))";

/// A failure of the walk's own primitives, as a display diagnostic's text.
fn walk_failure(fault: crate::prim::Fault) -> String {
    match fault {
        crate::prim::Fault::Error(text) => text,
        crate::prim::Fault::Wrong(predicate, _) => format!("Wrong type argument: {predicate}"),
        _ => "the fontification walk failed".into(),
    }
}

impl Vm {
    /// Run `fontification-functions` over the text WINDOW shows of the
    /// current buffer from FIRST, the walk's first position, to END. A
    /// signal from a function is logged and the walk goes on; any other
    /// failure ends it. The walk ends where `fontification-functions` is
    /// nil, at `memory-full`, or once the buffer or WINDOW is dead.
    pub(crate) fn fontify_walk(&mut self, window: Value, first: i64, end: i64) -> Result<()> {
        let buffer = self.buffer_cell();
        let frame = self.root_frame(&[window, buffer]);
        let outcome = self.fontify_from(&frame, first, end);
        self.drop_frame(frame);
        outcome
    }

    fn fontify_from(&mut self, frame: &RootFrame, mut pos: i64, mut end: i64) -> Result<()> {
        let functions = self.slot("fontification-functions");
        let memory_full = self.slot("memory-full");
        loop {
            if self.variable_value(functions)? == Value::NIL || self.variable_value(memory_full)? != Value::NIL {
                return Ok(());
            }
            self.fontify_at(functions, pos)?;
            let (window, buffer) = (self.rooted(frame, 0), self.rooted(frame, 1));
            if !self.buffer_state(buffer)?.live || !self.window(window)?.live() {
                return Ok(());
            }
            // GNU's fig leaf: back to the displayed buffer, whose text the
            // functions may have shortened.
            self.set_buffer_cell(buffer);
            end = end.min(crate::prim::point_max(self).map_err(walk_failure)?);
            match crate::prim::fontify_next(self, window, pos, end, true).map_err(walk_failure)? {
                Some(next) => pos = next,
                None => return Ok(()),
            }
        }
    }

    /// The calls at POS: SLOT (`fontification-functions`) bound to nil and
    /// `inhibit-redisplay` to t around them. A lone function or lambda is
    /// called; a list's members are, and its `t` calls the default value's,
    /// read under the binding as GNU reads it.
    fn fontify_at(&mut self, slot: usize, pos: i64) -> Result<()> {
        let functions = self.variable_value(slot)?;
        let inhibit = self.slot("inhibit-redisplay");
        let frame = self.root_frame(&[functions, Value::NIL, Value::NIL]);
        let outcome = self.fontify_bound(&frame, slot, inhibit, pos);
        self.drop_frame(frame);
        outcome
    }

    /// FRAME's calls at POS under SLOT bound to nil and INHIBIT to t; each
    /// binding made is unbound however the calls end.
    fn fontify_bound(&mut self, frame: &RootFrame, slot: usize, inhibit: usize, pos: i64) -> Result<()> {
        // REENTRY(bind_variable, rooted): the functions wait in FRAME across a watcher
        self.bind_variable(slot, Value::NIL)?;
        // REENTRY(bind_variable, rooted): as above
        let called = match self.bind_variable(inhibit, Value::TRUE) {
            Ok(()) => {
                let called = self.fontify_members(frame, slot, pos);
                // REENTRY(unbind_one, rooted): the calls are done; FRAME holds what is read after
                called.and(self.unbind_one())
            }
            Err(error) => Err(error),
        };
        // REENTRY(unbind_one, rooted): as above
        called.and(self.unbind_one())
    }

    /// FRAME holds the functions in 0; 1 and 2 are scratch for the
    /// default value's list and the function being called.
    fn fontify_members(&mut self, frame: &RootFrame, slot: usize, pos: i64) -> Result<()> {
        let functions = self.rooted(frame, 0);
        let lambda = self.intern("lambda");
        match self.cons_pair_if(functions) {
            Some((head, _)) if head != lambda => {}
            _ => {
                self.set_rooted(frame, 2, functions);
                return self.fontify_call(frame, pos);
            }
        }
        while let Some((head, rest)) = self.cons_pair_if(self.rooted(frame, 0)) {
            self.set_rooted(frame, 0, rest);
            if head != Value::TRUE {
                self.set_rooted(frame, 2, head);
                self.fontify_call(frame, pos)?;
                continue;
            }
            let globals = self.default_value(slot)?;
            self.set_rooted(frame, 1, globals);
            while let Some((global, rest)) = self.cons_pair_if(self.rooted(frame, 1)) {
                self.set_rooted(frame, 1, rest);
                if global != Value::TRUE {
                    self.set_rooted(frame, 2, global);
                    self.fontify_call(frame, pos)?;
                }
            }
        }
        Ok(())
    }

    /// xdisp.c `dsafe_call1` of FRAME's function (2) at POS: a signal, a
    /// quit included, is logged and the walk goes on; any other exit ends
    /// it. An escape already pending survives, as `safe_call` keeps it.
    fn fontify_call(&mut self, frame: &RootFrame, pos: i64) -> Result<()> {
        let position = Value::integer(pos)?;
        let pending = (self.mutator.propagated_escape.take(), std::mem::take(&mut self.mutator.propagated_escape_hooked), self.mutator.propagated_eval_depth.take());
        // REENTRY(reader_call, rooted): the function stays in FRAME, read back to log a signal
        let result = self.reader_call(self.rooted(frame, 2), &[position]);
        let escape = std::mem::replace(&mut self.mutator.propagated_escape, pending.0);
        (self.mutator.propagated_escape_hooked, self.mutator.propagated_eval_depth) = (pending.1, pending.2);
        let Err(error) = result else { return Ok(()) };
        let (condition, data) = match escape {
            Some(Escape::Signal(condition, data)) => (condition, data),
            Some(Escape::Error { object, .. }) => self.cons_pair_if(object).ok_or(error)?,
            _ => return Err(error),
        };
        let function = self.rooted(frame, 2);
        // REENTRY(call_prepared_source_raw, rooted): its arguments are passed on; FRAME holds the walk's own
        let _ = self.call_prepared_source_raw(LOG, &[function, position, condition, data]);
        Ok(())
    }
}

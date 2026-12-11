//! A terminal's sideband for Lisp: drained status, progress, resume and
//! notification changes, and the shell command marks of its primary screen.

use super::super::{Fault, Leaf};
use crate::prim::Out;
use crate::Value;
use crate::terminal::sideband::SidebandDrain;
use crate::terminal::{TerminalCommand, TerminalProgramStatus, TerminalProgress, TerminalResume};

impl Leaf<'_> {
    /// Append DRAIN's changes to a drained event's plist ITEMS.
    pub(super) fn sideband_items(&mut self, items: &mut Vec<Value>, drain: SidebandDrain) {
        let events = drain.events;
        if events.status {
            let value = drain.status.map_or(Value::NIL, |status| self.status_plist(&status));
            items.extend([self.intern(":status"), value]);
        }
        if events.progress {
            let value = drain.progress.map_or(Value::NIL, |progress| self.progress_plist(progress));
            items.extend([self.intern(":progress"), value]);
        }
        if events.resume {
            let value = drain.resume.map_or(Value::NIL, |resume| self.resume_plist(&resume));
            items.extend([self.intern(":resume"), value]);
        }
        if let Some(&last) = events.completions.last() {
            let exit = |code: Option<i32>| code.and_then(|code| Value::integer(i64::from(code)).ok()).unwrap_or(Value::NIL);
            let exits: Vec<Value> = events.completions.iter().map(|&code| exit(code)).collect();
            let list = self.vm.list_value(&exits);
            items.extend([self.intern(":completions"), list, self.intern(":finished"), Value::TRUE, self.intern(":exit"), exit(last)]);
        }
        if events.output {
            items.extend([self.intern(":output"), Value::TRUE]);
        }
        if !events.notifications.is_empty() {
            let mut notes = Vec::with_capacity(events.notifications.len());
            for note in events.notifications {
                let title = self.string(&note.title);
                let body = self.optional_string(note.body.as_deref());
                notes.push(self.cons(title, body));
            }
            let list = self.vm.list_value(&notes);
            items.extend([self.intern(":notifications"), list]);
        }
    }

    fn optional_string(&mut self, text: Option<&str>) -> Value {
        text.map_or(Value::NIL, |text| self.string(text))
    }

    fn status_plist(&mut self, status: &TerminalProgramStatus) -> Value {
        let progress = status.progress.and_then(|n| Value::integer(i64::from(n)).ok()).unwrap_or(Value::NIL);
        let values = [
            self.intern(":state"),
            self.intern(status.state.name()),
            self.intern(":message"),
            self.optional_string(status.message.as_deref()),
            self.intern(":progress"),
            progress,
            self.intern(":app"),
            self.optional_string(status.app.as_deref()),
            self.intern(":id"),
            self.optional_string(status.id.as_deref()),
        ];
        self.vm.list_value(&values)
    }

    fn progress_plist(&mut self, progress: TerminalProgress) -> Value {
        let percent = progress.percent.and_then(|n| Value::integer(i64::from(n)).ok()).unwrap_or(Value::NIL);
        let values = [self.intern(":state"), self.intern(progress.state.name()), self.intern(":percent"), percent];
        self.vm.list_value(&values)
    }

    fn resume_plist(&mut self, resume: &TerminalResume) -> Value {
        let argv: Vec<Value> = resume.argv.iter().map(|arg| self.string(arg)).collect();
        let values = [
            self.intern(":command"),
            self.optional_string(resume.command.as_deref()),
            self.intern(":argv"),
            self.vm.list_value(&argv),
            self.intern(":directory"),
            self.optional_string(resume.directory.as_deref()),
        ];
        self.vm.list_value(&values)
    }

    /// SESSION's shell commands as `(PROMPT INPUT OUTPUT DONE EXIT)` lists,
    /// oldest first, each mark a position in its buffer or nil; nil while
    /// the alternate screen shows.
    pub(crate) fn terminal_marks(&mut self, session: i64) -> Out {
        let id = u64::try_from(session).map_err(|_| Fault::Error("Invalid terminal session".into()))?;
        let binding = self
            .vm
            .terminal_bindings
            .get_by_session(id)
            .ok_or_else(|| Fault::Error("Unknown terminal session".into()))?;
        if binding.alternate {
            return Ok(Value::NIL);
        }
        let (buffer, commands) = (binding.buffer, binding.sideband.commands.clone());
        let mut lists = Vec::with_capacity(commands.len());
        for command in commands {
            lists.push(self.command_marks(buffer, command)?);
        }
        Ok(self.vm.list_value(&lists))
    }

    fn command_marks(&mut self, buffer: Value, command: TerminalCommand) -> Out {
        let crate::data::Object::Buffer(text) = self.vm.object(buffer).map_err(Fault::Error)? else {
            return Err(Fault::Error("Missing terminal buffer".into()));
        };
        let position = |byte: Option<usize>| {
            byte.and_then(|at| text.char_of_byte(crate::coordinates::ByteOffset(at)).ok())
                .and_then(|c| Value::integer(i64::try_from(c.0).ok()? + 1).ok())
                .unwrap_or(Value::NIL)
        };
        let marks = [command.prompt, command.input, command.output, command.done].map(position);
        let exit = command.exit.and_then(|code| Value::integer(i64::from(code)).ok()).unwrap_or(Value::NIL);
        Ok(self.vm.list_value(&[marks[0], marks[1], marks[2], marks[3], exit]))
    }
}

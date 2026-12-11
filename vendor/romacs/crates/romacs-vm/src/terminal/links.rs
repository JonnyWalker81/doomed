//! Hyperlinks (OSC 8) as text properties of a terminal's text: the URI under
//! `romacs-term-hyperlink` and `help-echo`, a hover face and the pointer keys
//! of `romacs-term-hyperlink-map`. Faces stay the cells' own.

use crate::buffer::PropertyEdit;
use crate::coordinates::ByteOffset;
use crate::data::Object;
use crate::{Value, Vm};
use super::sideband::TerminalLinkRun;

const KEYS: [&str; 4] = ["romacs-term-hyperlink", "help-echo", "mouse-face", "keymap"];

impl Vm {
    /// Replace the hyperlinks of BUFFER, the text of binding INDEX, from byte
    /// FROM to its end with LINKS. A terminal that never showed one pays nothing.
    pub(super) fn link_terminal_text(
        &mut self,
        index: usize,
        buffer: Value,
        from: usize,
        links: Vec<TerminalLinkRun>,
    ) -> Result<(), String> {
        let sideband = &mut self.terminal_bindings.bindings[index].sideband;
        if !sideband.linked && links.is_empty() {
            return Ok(());
        }
        sideband.linked = true;
        let Object::Buffer(text) = self.object(buffer)? else { return Err("Missing terminal buffer".into()) };
        let end = text.len_bytes();
        // A link is decoration: one that cannot be placed leaves the text as
        // it is rather than fail the publication.
        if from < end {
            let names = KEYS.iter().map(|key| self.intern(key)).collect();
            self.edit_terminal_properties(buffer, from..end, &PropertyEdit::Remove(names));
        }
        for run in links {
            let plist = self.link_plist(&run.uri);
            self.edit_terminal_properties(buffer, run.bytes, &PropertyEdit::Add(plist));
        }
        Ok(())
    }

    fn link_plist(&mut self, uri: &str) -> Value {
        let uri = self.make_lisp_string(uri.as_bytes().to_vec(), !uri.is_ascii());
        let values = [
            self.intern(KEYS[0]),
            uri,
            self.intern(KEYS[1]),
            uri,
            self.intern(KEYS[2]),
            self.intern("highlight"),
            self.intern(KEYS[3]),
            self.intern("romacs-term-hyperlink-map"),
        ];
        self.list_value(&values)
    }

    /// Apply EDIT to BYTES of BUFFER with no change hooks or undo and
    /// whatever its narrowing, as the terminal's own edits are applied;
    /// None when it cannot.
    fn edit_terminal_properties(&mut self, buffer: Value, bytes: std::ops::Range<usize>, edit: &PropertyEdit) -> Option<()> {
        let bytes = ByteOffset(bytes.start)..ByteOffset(bytes.end);
        let plan = self.property_plan_whole(edit, buffer, bytes).ok()??;
        self.property_install(plan, false).ok()
    }
}

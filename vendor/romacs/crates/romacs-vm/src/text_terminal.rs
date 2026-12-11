//! The text terminal a host shows the initial frame on: GNU's tty display
//! (term.c `struct tty_display_info`), its type and colours, which the
//! tty primitives (prims/frame.rs) report. A VM with none attached is
//! batch's or a window system's: no terminal of it is a text terminal.

/// What a terminal host says of the terminal it writes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextTerminal {
    /// Its type, `$TERM` (term.c `tty->type`).
    pub tty_type: String,
    /// The colours it shows: 16777216 for direct colour, 256, 8, or 0
    /// for none (`TN_max_colors`).
    pub color_cells: i64,
}

impl crate::Vm {
    /// Attach (Some) or detach (None) the text terminal the initial frame
    /// is shown on.
    pub fn set_text_terminal(&mut self, terminal: Option<TextTerminal>) {
        self.ui_set(terminal, |ui| &mut ui.text_terminal);
    }
    /// The text terminal attached, if any.
    pub(crate) fn text_terminal(&self) -> Option<TextTerminal> {
        self.ui_ref(|ui| ui.text_terminal.clone()).flatten()
    }
}

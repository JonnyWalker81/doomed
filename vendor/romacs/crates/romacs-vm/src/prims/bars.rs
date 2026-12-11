//! The pane headers' surface for Lisp: what a click on a header finds, and
//! a header's segments as a mode line's text (VM2-PANE-HEADER).
use super::Value;

// The text WINDOW's pane header shows as last painted, with the properties a click there
// reads (`local-map', `keymap', `help-echo', and `romacs-pane-header-piece', the segment, or
// in the `tab' segment `buffer-name' or `mode-name', each character belongs to), and the index
// of its character X pixels from the header's left edge: (STRING . INDEX).  nil in its
// padding, a marker's room (the hairline's), past its text, or where WINDOW shows no header.
defsubr! { name = "romacs--pane-header-string-at", gnu = "romacs:frame", effect = Reads,
fn romacs_pane_header_string_at(cx, window: Value, x: Value) {
    cx.windows().pane_header_string_at(window, x)
}}
// The selected window's pane header segments (`romacs-pane-header-segments') as one line of
// text for the current buffer, `%' doubled.  A mode line naming it, as
// `romacs-pane-header-mode-line-format' does, splices the segments in with their faces and
// click properties instead.
defsubr! { name = "romacs--pane-header-text", gnu = "romacs:frame", effect = Reads,
fn romacs_pane_header_text(cx) {
    cx.windows().pane_header_text()
}}

#![expect(clippy::unnecessary_wraps, reason = "a leaf primitive's body returns Out; infallible primitives wrap in Ok")]
use super::*;

// Start a terminal running SHELL in DIRECTORY, bound to the current buffer, COLUMNS
// wide and ROWS tall, each at most 65535 (the GUI host takes at least 2 columns and 1 row),
// or with both nil the size of the stable text area of the window that controls the
// buffer.  Returns the session number the other `romacs--term-' functions take.
defsubr! { name = "romacs--term-create", gnu = "romacs:terminal", effect = Global,
fn terminal_create(cx, shell: Value, directory: Value; optional columns: Value, rows: Value) {
    cx.terminal_create(shell, directory, columns, rows)
}}

// (romacs--term-adopt HANDLE &optional COLUMNS ROWS): bind the current
// buffer to the terminal whose helper process keeper handle HANDLE names.
defsubr! { name = "romacs--term-adopt", gnu = "romacs:terminal", effect = Global,
fn terminal_adopt(cx, handle: Integer; optional columns: Value, rows: Value) {
    cx.terminal_adopt(handle.0, columns, rows)
}}

// (romacs--term-helper-version SESSION): the record version its helper
// process speaks, or nil.
defsubr! { name = "romacs--term-helper-version", gnu = "romacs:terminal", effect = Reads,
fn terminal_helper_version(cx, session: Integer) {
    cx.terminal_helper_version(session.0)
}}

// (romacs--term-transport-counts SESSION): (FULLS . DELTAS), or nil.
defsubr! { name = "romacs--term-transport-counts", gnu = "romacs:terminal", effect = Reads,
fn terminal_transport_counts(cx, session: Integer) {
    cx.terminal_transport_counts(session.0)
}}

// Send BYTES, a string, to terminal SESSION as input.
defsubr! { name = "romacs--term-send", gnu = "romacs:terminal", effect = Global,
fn terminal_send(cx, session: Integer, bytes: Value) {
    cx.terminal_send(session.0, bytes)
}}

// Make WINDOW (nil for the selected window) follow terminal SESSION when FOLLOW
// is non-nil, or stop following it when FOLLOW is nil.
defsubr! { name = "romacs--term-follow", gnu = "romacs:terminal", effect = Global,
fn terminal_follow(cx, session: Integer, follow: Value; optional window: Value) {
    cx.terminal_follow(session.0, follow, window)
}}

// Stop following the terminal in each window showing one with a published normal
// screen whose point left the cursor or whose start left the grid.
defsubr! { name = "romacs--term-track", gnu = "romacs:terminal", effect = Global,
fn terminal_track(cx) {
    cx.terminal_track()
}}

// Paste TEXT into terminal SESSION, using bracketed paste when requested.
defsubr! { name = "romacs--term-paste", gnu = "romacs:terminal", effect = Global,
fn terminal_paste(cx, session: Integer, text: Value) {
    cx.terminal_paste(session.0, text)
}}

// Close terminal SESSION: unbind its buffer and end its helper process.
defsubr! { name = "romacs--term-close", gnu = "romacs:terminal", effect = Global,
fn terminal_close(cx, session: Integer) {
    cx.terminal_close(session.0)
}}

// Whether the program in terminal SESSION still runs.
defsubr! { name = "romacs--term-running-p", gnu = "romacs:terminal", effect = Reads,
fn terminal_running(cx, session: Integer) {
    cx.terminal_running(session.0)
}}

// Encode input EVENT into a unibyte string for a terminal, using
// APPLICATION-CURSOR (DECCKM) and optional KITTY-FLAGS bitmask.
defsubr! { name = "romacs--term-encode-event", gnu = "romacs:terminal", effect = Reads,
fn terminal_encode_event(cx, event: Value; optional application_cursor: Value, kitty_flags: Value) {
    cx.terminal_encode_event(event, application_cursor != Value::NIL, kitty_flags)
}}

// Send input EVENT from the selected window showing terminal SESSION's active screen.
defsubr! { name = "romacs--term-send-event", gnu = "romacs:terminal", effect = Global,
fn terminal_send_event(cx, session: Integer, event: Value) {
    cx.terminal_send_event(session.0, event)
}}

// Send a mouse report (BUTTON COL ROW PRESSED) to terminal SESSION using its
// negotiated mouse protocol (SGR 1006 or legacy VT200/X10).
defsubr! { name = "romacs--term-send-mouse", gnu = "romacs:terminal", effect = Global,
fn terminal_send_mouse(cx, session: Integer, button: Integer, col: Integer, row: Integer, pressed: Value) {
    cx.terminal_send_mouse(session.0, button.0, col.0, row.0, pressed != Value::NIL)
}}

// Register Lisp symbols used by native fast-path key passthrough:
// MODE-MAP-SYM PASSTHROUGH-MAP-SYM ALTERNATE-MAP-SYM SEND-COMMAND TRACK-HOOK.
defsubr! { name = "romacs--term-configure-passthrough", gnu = "romacs:terminal", effect = Global,
fn terminal_configure_passthrough(
    cx,
    mode_map: Value,
    passthrough_map: Value,
    alternate_map: Value,
    send_command: Value,
    track_hook: Value
) {
    Ok(cx.terminal_configure_passthrough(mode_map, passthrough_map, alternate_map, send_command, track_hook))
}}

// Drain pending metadata events across terminals: a list of `(BUFFER . PLIST)'
// entries, PLIST holding what changed of `:title', `:cwd' with `:cwd-host',
// `:bell', `:clipboard', `:attach-failed', `:status', `:progress', `:resume',
// `:finished' with `:exit', `:output' and `:notifications' ((TITLE . BODY) ...).
// `:output' comes only while `romacs-term-output-hook' has functions.
defsubr! { name = "romacs--term-drain-events", gnu = "romacs:terminal", effect = Global,
fn terminal_drain_events(cx) {
    Ok(cx.terminal_drain_events())
}}

// Terminal SESSION's state as a plist: `:buffer', `:running', `:alternate',
// `:bracketed-paste', `:application-cursor', `:following', `:shell-foreground',
// `:focus-events', `:mouse-mode', `:kitty-flags', `:cursor-shape', `:title',
// `:cwd', `:bell', and once published `:cursor' and `:screen-start'.
defsubr! { name = "romacs--term-state", gnu = "romacs:terminal", effect = Reads,
fn terminal_state(cx, session: Integer) {
    cx.terminal_state(session.0)
}}

// (romacs--term-marks SESSION): SESSION's shell commands (OSC 133) still on its
// primary screen, oldest first, each a list (PROMPT INPUT OUTPUT DONE EXIT) of
// buffer positions (or nil) and its exit status (or nil); nil while the
// alternate screen shows.
defsubr! { name = "romacs--term-marks", gnu = "romacs:terminal", effect = Reads,
fn terminal_marks(cx, session: Integer) {
    cx.terminal_marks(session.0)
}}

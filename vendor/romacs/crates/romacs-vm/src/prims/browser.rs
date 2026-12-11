//! Web pages through the session's browser helper (Romacs only), over
//! `prim/leaf/browser.rs` and `prim/leaf/browser_wait.rs`.
//! lisp/browser/romacs-browser.el is what uses them.
use super::Value;

// Open a page at URL, WIDTH x HEIGHT device pixels at SCALE, painting
// nothing while HIDDEN: its id.  PLIST: `:cef-path' (the directories to
// look for CEF in), `:profile' (a directory; nil for a temporary profile)
// and `:helper' (the program; nil for `romacs-browser' beside Romacs).
// Returns at once: the first page starts the helper in the background,
// and its requests wait for it; a helper that cannot start ends the page
// with a `start-failed' event.  Its events come from
// `romacs-browser--take-events'.
defsubr! { name = "romacs-browser--open", gnu = "romacs:browser", effect = Global,
fn romacs_browser_open(cx, url: Value, width: Value, height: Value, scale: Value, hidden: Value, plist: Value) {
    cx.browser_open(url, (width, height), scale, hidden, plist)
}}

// Load URL in page ID.
defsubr! { name = "romacs-browser--navigate", gnu = "romacs:browser", effect = Global,
fn romacs_browser_navigate(cx, id: Value, url: Value) { cx.browser_navigate(id, url) }}

// Move page ID through its history: HOW is back, forward, reload or stop.
defsubr! { name = "romacs-browser--go", gnu = "romacs:browser", effect = Global,
fn romacs_browser_go(cx, id: Value, how: Value) { cx.browser_go(id, how) }}

// Make page ID WIDTH x HEIGHT device pixels at SCALE.
defsubr! { name = "romacs-browser--resize", gnu = "romacs:browser", effect = Global,
fn romacs_browser_resize(cx, id: Value, width: Value, height: Value, scale: Value) { cx.browser_resize(id, width, height, scale) }}

// Hide page ID when FLAG (it paints nothing), else show it.
defsubr! { name = "romacs-browser--hidden", gnu = "romacs:browser", effect = Global,
fn romacs_browser_hidden(cx, id: Value, flag: Value) {
    let page = crate::prim::leaf::browser_page(id)?;
    cx.browser_do(|host| host.set_hidden(page, flag != Value::NIL))
}}

// Give page ID the keyboard focus when FLAG, else take it away.
defsubr! { name = "romacs-browser--focus", gnu = "romacs:browser", effect = Global,
fn romacs_browser_focus(cx, id: Value, flag: Value) {
    let page = crate::prim::leaf::browser_page(id)?;
    cx.browser_do(|host| host.focus(page, flag != Value::NIL))
}}

// Press the key of EVENT, a Lisp input event, on page ID: down, the text it
// types, up.  A character is the US-layout key that types it, Meta is
// Alt, and a control character is its letter with Control.  When EDITING
// is non-nil (Insert in a focused field), Emacs editing chords carry their
// Chromium editing commands.  A key with Emacs's Alt (A-), Super or Hyper
// is not sent.  A symbol that names no key (a mouse event's) signals an
// error.
defsubr! { name = "romacs-browser--key", gnu = "romacs:browser", effect = Global,
fn romacs_browser_key(cx, id: Value, event: Value; optional editing: Value) { cx.browser_key(id, event, editing) }}

// Type STRING into page ID's focused element at once, as an input method
// commits text.
defsubr! { name = "romacs-browser--text", gnu = "romacs:browser", effect = Global,
fn romacs_browser_text(cx, id: Value, string: Value) { cx.browser_type_text(id, string) }}

// Do the pointer's ACTION on page ID at (X, Y) of its view, in CSS pixels,
// with MODS, a list of `shift', `control' and `meta': ACTION is `move',
// `leave', (down BUTTON CLICKS), (up BUTTON CLICKS), BUTTON 1, 2 or 3, or
// (wheel DX DY), positive DY scrolling up.
defsubr! { name = "romacs-browser--mouse", gnu = "romacs:browser", effect = Global,
fn romacs_browser_mouse(cx, id: Value, action: Value, x: Value, y: Value, mods: Value) { cx.browser_mouse(id, action, (x, y), mods) }}

// Draw page ID's paints in a fresh surface on the open display, and
// return its id for a `(surface :id ID ...)' display object; nil when
// the session has no display (`--batch').
defsubr! { name = "romacs-browser--bind-surface", gnu = "romacs:browser", effect = Global,
fn romacs_browser_bind_surface(cx, id: Value) { cx.browser_bind_surface(id) }}

// Drop page ID's paints and free SURFACE, which `romacs-browser--bind-surface'
// gave it.  Nil.
defsubr! { name = "romacs-browser--unbind-surface", gnu = "romacs:browser", effect = Global,
fn romacs_browser_unbind_surface(cx, id: Value, surface: Value) { cx.browser_unbind_surface(id, surface) }}

// Close page ID.
defsubr! { name = "romacs-browser--close", gnu = "romacs:browser", effect = Global,
fn romacs_browser_close(cx, id: Value) {
    let page = crate::prim::leaf::browser_page(id)?;
    cx.browser_do(|host| host.close(page))
}}

// Page ID's state as last pushed, never waiting: (:url URL :title TITLE
// :loading BOOL :progress FLOAT :can-go-back BOOL :can-go-forward BOOL
// :editable-focus BOOL :dead BOOL).
defsubr! { name = "romacs-browser-page-state", gnu = "romacs:browser", effect = Global,
fn romacs_browser_page_state(cx, id: Value) { cx.browser_page_state(id) }}

// Call the DevTools METHOD with PARAMS-JSON, a JSON object, on page ID and
// wait for its result's JSON, at most TIMEOUT seconds (nil: no limit).
// Nothing else runs meanwhile; C-g quits the wait and drops the request.
// Signals an error with the browser's message when the call fails.
defsubr! { name = "romacs-browser--call", gnu = "romacs:browser", effect = Global,
fn romacs_browser_call(call, id: Value, method: Value, params: Value; optional timeout: Value) -> Reader {
    crate::prim::leaf::browser_call(call)
}}

// Wait until page ID's current load ends (finished, failed, or the page is
// dead), at most TIMEOUT seconds, and return its state as
// `romacs-browser-page-state' does.  C-g quits the wait.
defsubr! { name = "romacs-browser--wait", gnu = "romacs:browser", effect = Global,
fn romacs_browser_wait(call, id: Value; optional timeout: Value) -> Reader {
    crate::prim::leaf::browser_wait(call)
}}

// The page events queued since the last call, each (ID TYPE . PLIST),
// drained.  TYPE `state' carries the page's state plist, one per page
// however often it changed; `load-finished', `load-failed', `crashed',
// `dead' and `closed' carry (:status N); `start-failed', the page's
// helper not starting, carries (:status N :message TEXT), TEXT saying why.
// `prompt' carries (:prompt N :type TYPE ...), the page waiting for
// `romacs-browser--answer'; `prompt-gone' (:prompt N), the page no longer
// waiting; `download' (:download N :status STATUS ...), one per download
// however often it changed.
defsubr! { name = "romacs-browser--take-events", gnu = "romacs:browser", effect = Global,
fn romacs_browser_take_events(cx) { Ok(cx.browser_take_events()) }}

// Answer prompt PROMPT, a `prompt' event's :prompt: when OK, with VALUES,
// a list of strings (a script prompt's text, the files chosen, a user and
// a password, a download's path); else cancel or deny it.  Signals an
// error when the page no longer waits on it.
defsubr! { name = "romacs-browser--answer", gnu = "romacs:browser", effect = Global,
fn romacs_browser_answer(cx, prompt: Value, ok: Value, values: Value) { cx.browser_answer(prompt, ok, values) }}

// Do ACTION, one of cancel, pause or resume, to download ID, a `download'
// event's :download.
defsubr! { name = "romacs-browser--download", gnu = "romacs:browser", effect = Global,
fn romacs_browser_download(cx, id: Value, action: Value) { cx.browser_download(id, action) }}

// The directory of the first CEF runtime among DIRS, a list of directory
// names, found as a start finds it, or nil.  No helper starts.
defsubr! { name = "romacs-browser--cef-runtime", gnu = "romacs:browser", effect = Global,
fn romacs_browser_cef_runtime(cx, dirs: Value) { cx.browser_cef_runtime(dirs) }}

// End the browser helper: every page is dead, each with a `dead' event,
// and the next page starts another.
defsubr! { name = "romacs-browser--shutdown", gnu = "romacs:browser", effect = Global,
fn romacs_browser_shutdown(cx) { cx.browser_do(|host| { host.shutdown(); Ok(()) }) }}

// The browser helper: (:running BOOL :starting BOOL :pages N :cef-dir DIR
// :cef-version VERSION :note TEXT :headless TEXT :paints N :paints-dropped N
// :error TEXT).  :starting says a helper is being started, :pages counts
// the pages held, live or dead and not yet closed, :note tells of a
// temporary profile, :headless says why a window's helper paints nothing
// the window shows, :paints and :paints-dropped count the paints delivered
// into bound page surfaces and those dropped (unbound, no GPU, stale
// binding, or import error) since the session started (two samples give
// the paints per second), and :error says why the last start failed.
defsubr! { name = "romacs-browser-status", gnu = "romacs:browser", effect = Global,
fn romacs_browser_status(cx) { cx.browser_status() }}

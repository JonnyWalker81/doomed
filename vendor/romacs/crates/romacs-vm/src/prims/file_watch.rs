//! Native file-watcher primitives (`file_watch/`, `prim/leaf/file_watch.rs`),
//! used by `lisp/filenotify.el` and `lisp/autorevert.el`.
use super::{Integer, Value};

// (romacs--file-watch-add DIR NAME CHANGE ATTRIBUTES &optional BUFFER):
// Register a watch for DIR (or DIR/NAME when NAME is non-nil) and return its
// integer descriptor. Non-nil BUFFER registers a buffer watch whose events
// are filtered natively against the buffer's visited modtime.
defsubr! { name = "romacs--file-watch-add", gnu = "inotify.c:370", effect = Global,
fn file_watch_add(cx, dir: Value, name: Value, change: Value, attributes: Value; optional buffer: Value) {
    cx.file_watch_add(dir, name, change != Value::NIL, attributes != Value::NIL, buffer)
}}

// (romacs--file-watch-rm ID): remove watch ID and cancel any undelivered
// events for ID queued on the watcher thread or in `romacs--special-events'.
defsubr! { name = "romacs--file-watch-rm", gnu = "inotify.c:272", effect = Global,
fn file_watch_rm(cx, id: Integer) {
    Ok(cx.file_watch_rm(id.0))
}}

// (romacs--file-watch-valid-p ID): non-nil while watch ID is active.
defsubr! { name = "romacs--file-watch-valid-p", gnu = "inotify.c:411", effect = Reads,
fn file_watch_valid_p(cx, id: Value) {
    let Some(id) = id.integer_value() else { return Ok(Value::NIL) };
    Ok(cx.file_watch_valid(id))
}}

// (romacs--file-watch-watching-p): non-nil while any native watch or
// routed delivery is active.
defsubr! { name = "romacs--file-watch-watching-p", gnu = "inotify.c:411", effect = Reads,
fn file_watch_watching_p(cx) {
    Ok(cx.file_watch_watching())
}}

// (romacs--file-watch-drain): drain routed deliveries from the watcher
// thread into `romacs--special-events' after native buffer stale checks.
// Returns non-nil if any event was enqueued.
defsubr! { name = "romacs--file-watch-drain", gnu = "inotify.c:327", effect = Global,
fn file_watch_drain(cx) {
    Ok(if cx.file_watch_drain_to_special() { Value::TRUE } else { Value::NIL })
}}

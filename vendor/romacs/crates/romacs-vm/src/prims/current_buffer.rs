//! GNU buffer.c's current buffer: reading it and selecting another.
use super::*;

defsubr! { name = "current-buffer", gnu = "buffer.c:2326", effect = Reads,
fn current_buffer(cx) {
    if let Some(v) = cx.in_place(crate::point_reads::current_buffer, Value::NIL) { return Ok(v); }
    cx.current_buffer()
}}

defsubr! { name = "set-buffer", gnu = "buffer.c:2430", effect = Global,
fn set_buffer(cx, buffer_or_name: Value) {
    cx.select_buffer(buffer_or_name)
}}

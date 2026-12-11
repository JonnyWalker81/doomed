//! GNU editfns.c's point and the accessible region's bounds, read and set:
//! each tries its in-place case (`crate::point_reads`) first.
use super::*;
use crate::point_reads;

defsubr! { name = "point", gnu = "editfns.c:188", effect = Reads,
fn point(cx) {
    if let Some(v) = cx.in_place(point_reads::point, Value::NIL) { return Ok(v); }
    Value::integer(cx.point_positions()?[0]).map_err(Fault::Error)
}}

defsubr! { name = "point-min", gnu = "editfns.c:877", effect = Reads,
fn point_min(cx) {
    if let Some(v) = cx.in_place(point_reads::point_min, Value::NIL) { return Ok(v); }
    Value::integer(cx.point_positions()?[1]).map_err(Fault::Error)
}}

defsubr! { name = "point-max", gnu = "editfns.c:895", effect = Reads,
fn point_max(cx) {
    if let Some(v) = cx.in_place(point_reads::point_max, Value::NIL) { return Ok(v); }
    Value::integer(cx.point_positions()?[2]).map_err(Fault::Error)
}}

defsubr! { name = "buffer-size", gnu = "editfns.c:855", effect = Reads,
fn buffer_size(cx; optional buffer: Value) {
    if let Some(v) = cx.in_place(point_reads::buffer_size, buffer) { return Ok(v); }
    cx.buffer_size_of(buffer)
}}

defsubr! { name = "goto-char", gnu = "editfns.c:205", effect = Global,
fn goto_char(cx, position: Value) {
    if let Some(v) = cx.in_place(point_reads::goto_char, position) { return Ok(v); }
    cx.goto_position(position)
}}

defsubr! { name = "char-after", gnu = "editfns.c:1038", effect = Reads,
fn char_after(cx; optional position: Value) {
    if let Some(v) = cx.in_place(point_reads::char_after, position) { return Ok(v); }
    cx.character_after(position)
}}

//! GNU editfns.c point predicates. Accessible bounds do not rebase point.
use super::*;

defsubr! { name = "following-char", gnu = "editfns.c:967", effect = Reads,
fn following_char(cx) {
    if let Some(v) = cx.in_place(crate::point_reads::following_char, Value::NIL) { return Ok(v); }
    cx.following_character()
}}

defsubr! { name = "bolp", gnu = "editfns.c:1019", effect = Reads,
fn bolp(cx) {
    if let Some(v) = cx.in_place(crate::point_reads::bolp, Value::NIL) { return Ok(v); }
    Ok(if cx.point_at_line_start()? { Value::TRUE } else { Value::NIL })
}}

defsubr! { name = "eolp", gnu = "editfns.c:1028", effect = Reads,
fn eolp(cx) {
    if let Some(v) = cx.in_place(crate::point_reads::eolp, Value::NIL) { return Ok(v); }
    Ok(if cx.point_at_line_end()? { Value::TRUE } else { Value::NIL })
}}

defsubr! { name = "bobp", gnu = "editfns.c:999", effect = Reads,
fn bobp(cx) {
    if let Some(v) = cx.in_place(crate::point_reads::bobp, Value::NIL) { return Ok(v); }
    Ok(if cx.point_at_bounds()?.0 { Value::TRUE } else { Value::NIL })
}}

defsubr! { name = "eobp", gnu = "editfns.c:1009", effect = Reads,
fn eobp(cx) {
    if let Some(v) = cx.in_place(crate::point_reads::eobp, Value::NIL) { return Ok(v); }
    Ok(if cx.point_at_bounds()?.1 { Value::TRUE } else { Value::NIL })
}}

// char-before at point, with 0 for nil at the start of the accessible region.
defsubr! { name = "preceding-char", gnu = "editfns.c:975", effect = Reads,
fn preceding_char(cx) {
    if let Some(v) = cx.in_place(crate::point_reads::preceding_char, Value::NIL) { return Ok(v); }
    let c = cx.character_before(Value::NIL)?;
    Ok(if c == Value::NIL { Value::integer(0).unwrap() } else { c })
}}

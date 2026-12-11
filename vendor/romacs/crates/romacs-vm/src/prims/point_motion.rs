//! GNU cmds.c's point motion commands: by characters and by lines, within
//! the accessible region.
use super::*;

/// A motion command's count: nil is 1, else a fixnum (CHECK_FIXNUM).
fn count(n: Value) -> std::result::Result<i64, Fault> {
    if n == Value::NIL { return Ok(1); }
    n.integer_value().ok_or_else(|| Fault::Wrong("fixnump", n))
}

defsubr! { name = "forward-char", gnu = "cmds.c:69", effect = Global,
fn forward_char(cx; optional n: Value) {
    if let Some(v) = cx.in_place(crate::point_reads::forward_char, n) { return Ok(v); }
    cx.move_point_chars(count(n)?)?;
    Ok(Value::NIL)
}}

defsubr! { name = "backward-char", gnu = "cmds.c:83", effect = Global,
fn backward_char(cx; optional n: Value) {
    if let Some(v) = cx.in_place(crate::point_reads::backward_char, n) { return Ok(v); }
    cx.move_point_chars(count(n)?.saturating_neg())?;
    Ok(Value::NIL)
}}

defsubr! { name = "forward-line", gnu = "cmds.c:97", effect = Global,
fn forward_line(cx; optional n: Value) {
    // CHECK_INTEGER: a bignum moves as far as any buffer could, and the
    // shortage it answers is counted from N itself.
    let (count, excess) = match n.integer_value() {
        _ if n == Value::NIL => (1, None),
        Some(count) => (count, None),
        None => {
            let n = cx.bigint_value(n).ok_or_else(|| Fault::Wrong("integerp", n))?;
            (if n.sign() == num_bigint::Sign::Minus { -i64::MAX } else { i64::MAX }, Some(n))
        }
    };
    let short = cx.move_point_lines(count)?;
    match excess {
        None => Value::integer(short).map_err(Fault::Error),
        Some(n) => Ok(cx.bigint(n + (i128::from(short) - i128::from(count)))),
    }
}}

// Fbeginning_of_line and Fend_of_line: point to `line-beginning-position'
// and `line-end-position' of N, which respect fields.
defsubr! { name = "beginning-of-line", gnu = "cmds.c:148", effect = Global,
fn beginning_of_line(cx; optional n: Value) {
    to_line_edge(cx, n, false)
}}

defsubr! { name = "end-of-line", gnu = "cmds.c:172", effect = Global,
fn end_of_line(cx; optional n: Value) {
    to_line_edge(cx, n, true)
}}

fn to_line_edge(cx: &mut Leaf<'_>, n: Value, end: bool) -> Out {
    let n = Value::integer(count(n)?).map_err(Fault::Error)?;
    let position = cx.line_field_position(n, end)?;
    let position = position.integer_value().ok_or_else(|| Fault::Wrong("integer-or-marker-p", position))?;
    cx.goto_char_position(position)?;
    Ok(Value::NIL)
}

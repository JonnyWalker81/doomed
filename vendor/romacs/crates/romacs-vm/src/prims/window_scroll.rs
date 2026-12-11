//! GNU window.c `recenter', `scroll-up', `scroll-down' and
//! `move-to-window-line', and simple.el's `line-move', directly over
//! `romacs-layout`'s pure queries.
use super::*;

defsubr! { name = "recenter", gnu = "window.c:7219", effect = Global,
fn recenter(cx; optional arg: Value, redisplay: Value) {
    let target = if arg == Value::NIL || cx.pair(arg).is_some() { None } else {
        super::callint::prefix_numeric(cx, arg).integer_value()
    };
    let redraw = arg == Value::NIL && redisplay != Value::NIL;
    cx.quittable(|cx| cx.recenter_window(target, redraw))
}}

defsubr! { name = "scroll-up", gnu = "window.c:7026", effect = Global,
fn scroll_up(cx; optional arg: Value) { scroll(cx, arg, 1) }}

defsubr! { name = "scroll-down", gnu = "window.c:7039", effect = Global,
fn scroll_down(cx; optional arg: Value) { scroll(cx, arg, -1) }}

fn scroll(cx: &mut Leaf<'_>, arg: Value, direction: i64) -> Out {
    let (whole, n) = if arg == Value::NIL { (true, direction) }
        else if arg == cx.intern("-") { (true, -direction) }
        else { (false, super::callint::prefix_numeric(cx, arg).integer_value().unwrap_or(1) * direction) };
    cx.quittable(|cx| cx.scroll_window(whole, n))
}

defsubr! { name = "move-to-window-line", gnu = "window.c:7502", effect = Global,
fn move_to_window_line(cx, arg: Value) {
    let target = (arg != Value::NIL).then(|| super::callint::prefix_numeric(cx, arg).integer_value().unwrap_or(0));
    cx.quittable(|cx| cx.move_to_window_line(target))
}}

// simple.el `line-move' without its signal, which its Lisp shim raises:
// ARG lines as `next-line' moves (prim/leaf/line_move.rs); t when it moved
// them all or stepped through a tall row by vscroll.
defsubr! { name = "romacs--line-move", gnu = "simple.el:8077", effect = Global,
fn romacs_line_move(cx, arg: Value; optional try_vscroll: Value) {
    let lines = arg.integer_value().ok_or_else(|| Fault::Wrong("fixnump", arg))?;
    Ok(if cx.quittable(|cx| cx.line_move(lines, try_vscroll != Value::NIL))? { Value::TRUE } else { Value::NIL })
}}

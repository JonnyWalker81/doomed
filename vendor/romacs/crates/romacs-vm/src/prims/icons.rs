//! Romacs Icons' glyph names (crates/romacs-icon-font): Nerd Fonts' name
//! for each of the font's glyphs, which lisp/ui/romacs-icons.el and the
//! nerd-icons layer (lisp/ui/nerd-icons.el) ask for one at a time.  The
//! table, about 10,700 names, stays in Rust.
use super::orderless::list;
use super::{Fault, Leaf, Value};

/// NAME's text, a name being ASCII.
fn name_text(cx: &Leaf<'_>, name: Value) -> std::result::Result<String, Fault> {
    let view = cx.string_ref(name).ok_or_else(|| Fault::Wrong("stringp", name))?;
    Ok(String::from_utf8_lossy(view.bytes()).into_owned())
}

// The character of the glyph Nerd Fonts names NAME, a string such as
// "nf-md-folder" (its "nf-" optional), or nil when no glyph has that name.
defsubr! { name = "romacs-icons-glyph", gnu = "romacs:icons", effect = Pure,
fn romacs_icons_glyph(cx, name: Value) {
    let text = name_text(cx, name)?;
    Ok(romacs_icon_font::glyph(&text).and_then(|c| Value::fixnum(i64::from(u32::from(c)))).unwrap_or(Value::NIL))
}}

// The Nerd Fonts names, each with its "nf-", of the glyphs whose name
// starts with PREFIX ("nf-md-", say, or "md-"), every glyph's when PREFIX
// is nil, in the order of their names.
defsubr! { name = "romacs-icons-glyph-names", gnu = "romacs:icons", effect = Pure,
fn romacs_icons_glyph_names(cx; optional prefix: Value) {
    let prefix = if prefix == Value::NIL { String::new() } else { name_text(cx, prefix)? };
    let prefix = prefix.strip_prefix("nf-").unwrap_or(&prefix).to_owned();
    let names: Vec<Value> = romacs_icon_font::names(&prefix).map(|name| cx.make_string(format!("nf-{name}").into_bytes(), false)).collect();
    Ok(list(cx, &names))
}}

//! The settings a print reads from print.c's variables and from the
//! overrides `prin1` is given (`print_bind_overrides`), for `eval_data.rs`.
use super::PrintOptions;
use crate::{Value, known::Known};

/// A print setting a variable or an override sets (print.c's
/// `print_bind_overrides` keys).
#[derive(Clone, Copy)]
pub(super) enum PrintOption { Length, Level, Quoted, Newlines, Nonascii, Multibyte, Controls, Circle, Gensym, SymbolsBare }
impl PrintOption {
    /// Each setting with the variable that holds it.
    pub(super) const VARIABLES: [(PrintOption, Known); 10] = [(Self::Length, Known::PrintLength), (Self::Level, Known::PrintLevel),
        (Self::Quoted, Known::PrintQuoted), (Self::Newlines, Known::PrintEscapeNewlines),
        (Self::Nonascii, Known::PrintEscapeNonascii), (Self::Multibyte, Known::PrintEscapeMultibyte),
        (Self::Controls, Known::PrintEscapeControlCharacters), (Self::Circle, Known::PrintCircle), (Self::Gensym, Known::PrintGensym),
        (Self::SymbolsBare, Known::PrintSymbolsBare)];
    /// The setting an override's KEY names.
    pub(super) fn named(key: &str) -> Option<Self> {
        Some(match key {
            "length" => Self::Length,
            "level" => Self::Level,
            "quoted" => Self::Quoted,
            "escape-newlines" => Self::Newlines,
            "escape-nonascii" => Self::Nonascii,
            "escape-multibyte" => Self::Multibyte,
            "escape-control-characters" => Self::Controls,
            "circle" => Self::Circle,
            "gensym" => Self::Gensym,
            "symbols-bare" => Self::SymbolsBare,
            _ => return None,
        })
    }
}
impl PrintOptions {
    pub(super) fn set(&mut self, option: PrintOption, value: Value) {
        let on = value != Value::NIL;
        match option {
            PrintOption::Length => self.length = value.integer_value().and_then(|n| usize::try_from(n).ok()),
            PrintOption::Level => self.level = value.integer_value(),
            PrintOption::Quoted => self.quoted = on,
            PrintOption::Newlines => self.newlines = on,
            PrintOption::Nonascii => self.nonascii = on,
            PrintOption::Multibyte => self.multibyte = on,
            PrintOption::Controls => self.controls = on,
            PrintOption::Circle => self.circle = on,
            PrintOption::Gensym => self.gensym = on,
            PrintOption::SymbolsBare => self.symbols_bare = on,
        }
    }
}

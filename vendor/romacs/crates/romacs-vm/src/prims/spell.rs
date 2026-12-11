//! Spell checking (lisp/textmodes/flyspell.el, ispell.el): a buffer's
//! languages, checked in process on the spell thread (`crate::spell`), its
//! misspelled words painted in `flyspell-incorrect` by redisplay.
use super::Value;

// (romacs-spell-set-languages LANGUAGES &optional BUFFER): check BUFFER
// (default the current one) against LANGUAGES from now on, each (NAME AFF
// DIC PERSONAL): a dictionary's name, its hunspell files and its personal
// word list (a file or nil). Words are asked only of the languages of their
// script. Nil turns checking off; another set forgets the marks. Windows
// showing BUFFER check what they show after each frame.
defsubr! { name = "romacs-spell-set-languages", gnu = "romacs:spell", effect = Global,
fn romacs_spell_set_languages(cx, languages: Value; optional buffer: Value) {
    cx.spell_set_languages(languages, buffer)
}}

// (romacs-spell-languages &optional BUFFER): the names of the languages
// BUFFER (default the current one) is checked against; nil when off.
defsubr! { name = "romacs-spell-languages", gnu = "romacs:spell", effect = Reads,
fn romacs_spell_languages(cx; optional buffer: Value) {
    cx.spell_languages(buffer)
}}

// (romacs-spell-errors BEG END): the misspelled words found so far in
// BEG..END of the current buffer, each (START . END), in order. Only
// text a window showed, or `romacs-spell-check-region' checked, is known.
defsubr! { name = "romacs-spell-errors", gnu = "romacs:spell", effect = Reads,
fn romacs_spell_errors(cx, beg: Value, end: Value) {
    cx.spell_errors(beg, end)
}}

// (romacs-spell-check-region BEG END): check BEG..END of the current
// buffer now, widened to whole words, waiting for the answer (C-g stops
// the wait); return its misspelled words as `romacs-spell-errors'.
defsubr! { name = "romacs-spell-check-region", gnu = "romacs:spell", effect = Global,
fn romacs_spell_check_region(cx, beg: Value, end: Value) {
    cx.spell_check_region(beg, end)
}}

// (romacs-spell-suggest WORD &optional LANGUAGES): t when WORD is spelled
// right in LANGUAGES (as `romacs-spell-set-languages' takes them; nil: the
// current buffer's), else its suggestions, best first (C-g stops the wait).
defsubr! { name = "romacs-spell-suggest", gnu = "romacs:spell", effect = Global,
fn romacs_spell_suggest(cx, word: Value; optional languages: Value) {
    cx.spell_suggest(word, languages)
}}

// (romacs-spell-misspelled STRING &optional LANGUAGES): the misspelled
// words of STRING in LANGUAGES (nil: the current buffer's), each (START
// . END), character offsets from zero, in order (C-g stops the wait).
defsubr! { name = "romacs-spell-misspelled", gnu = "romacs:spell", effect = Global,
fn romacs_spell_misspelled(cx, string: Value; optional languages: Value) {
    cx.spell_misspelled(string, languages)
}}

// (romacs-spell-accept WORD): accept WORD in every language of its script
// for the rest of the session; every checked text checks again.
defsubr! { name = "romacs-spell-accept", gnu = "romacs:spell", effect = Global,
fn romacs_spell_accept(cx, word: Value) {
    cx.spell_accept(word)
}}

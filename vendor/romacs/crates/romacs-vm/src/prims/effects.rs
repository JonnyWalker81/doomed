//! Renderer effects (lisp/ui/romacs-effects.el): the properties the renderer
//! defines, published to Lisp and set from it.
use super::*;

// Set EFFECT's properties, given as keyword and value pairs; an unknown
// effect or property, or a value of the wrong kind, is an error and
// changes nothing.
defsubr! { name = "romacs--effect-set", gnu = "romacs:display", effect = Global,
fn effect_set(cx, effect: Value; rest properties) { cx.effect_set(effect, properties) }}

// EFFECT's requested properties as a plist.
defsubr! { name = "romacs-effect-get", gnu = "romacs:display", effect = Reads,
fn effect_get(cx, effect: Value) { cx.effect_get(effect) }}

// The effects there are.
defsubr! { name = "romacs-effect-names", gnu = "romacs:display", effect = Reads,
fn effect_names(cx) { cx.effect_names() }}

// EFFECT's properties, each (KEYWORD KIND . NAMES).
defsubr! { name = "romacs-effect-schema", gnu = "romacs:display", effect = Reads,
fn effect_schema(cx, effect: Value) { cx.effect_schema(effect) }}

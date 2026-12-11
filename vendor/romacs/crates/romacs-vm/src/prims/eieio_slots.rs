//! Native fast paths of eieio-core.el's `eieio-oref' and `eieio-oset'
//! (`prim/leaf/eieio_slots.rs'). Each answers LAYOUT itself for a miss,
//! which the Lisp caller then takes through GNU's code.
use super::*;
use crate::prim::leaf::SlotLayout;

// OBJ's SLOT when OBJ is an EIEIO object or a struct whose class's index
// table names SLOT and the slot is bound; else LAYOUT, the vector
// `eieio--slot-layout' (eieio-core.el), for the caller's general path.
defsubr! { name = "romacs--eieio-slot-ref", gnu = "romacs:eieio", effect = Reads,
fn romacs_eieio_slot_ref(cx, obj: Value, slot: Value, layout: Value) {
    let Some(shape) = SlotLayout::read(cx, layout) else { return Ok(layout) };
    Ok(cx.eieio_slot_ref(obj, slot, &shape).unwrap_or(layout))
}}

// Store VALUE in OBJ's SLOT and answer VALUE when OBJ is as for
// `romacs--eieio-slot-ref' and the slot has type t and is not read-only;
// else store nothing and answer LAYOUT.
defsubr! { name = "romacs--eieio-slot-set", gnu = "romacs:eieio", effect = MutatesArgs,
fn romacs_eieio_slot_set(cx, obj: Value, slot: Value, value: Value, layout: Value) {
    let Some(shape) = SlotLayout::read(cx, layout) else { return Ok(layout) };
    Ok(if cx.eieio_slot_set(obj, slot, value, &shape) { value } else { layout })
}}

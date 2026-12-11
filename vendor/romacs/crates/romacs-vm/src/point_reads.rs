//! The point primitives' common case, read or moved in place in the current
//! multibyte buffer: each primitive's leaf tries it first, and the threaded
//! engine runs it at a direct call site as GNU's byte code runs an opcode
//! (threaded.rs `kernel`). None leaves the call to the leaf's general path:
//! no buffer yet, a unibyte buffer, a marker or bignum argument, a motion
//! that reaches the accessible region's edge.
//!
//! Each takes the call's one argument, nil for none, so one handler shape
//! serves them all.
use crate::annotations::AnnotatedBuffer;
use crate::coordinates::{ByteOffset, CharOffset};
use crate::data::Object;
use crate::{Value, Vm};

/// A point primitive's in-place case.
pub(crate) type InPlace = fn(&mut Vm, Value) -> Option<Value>;

/// The current buffer, when it is a multibyte one.
#[inline(always)]
fn current(vm: &Vm) -> Option<&AnnotatedBuffer> {
    let v = vm.buffer_cell();
    if v == Value::NIL || !v.tag_is(0) {
        return None;
    }
    match vm.objects.get(v.payload() as usize - 1)? {
        Object::Buffer(t) => Some(t),
        _ => None,
    }
}

/// The current multibyte buffer, to move its point. A shared look first:
/// another kind of buffer falls back with its entry unmarked.
#[inline(always)]
fn current_mut(vm: &mut Vm) -> Option<&mut AnnotatedBuffer> {
    current(vm)?;
    let index = vm.buffer_cell().payload() as usize - 1;
    match vm.objects.get_entry_mut(index)? {
        Object::Buffer(t) => Some(t),
        _ => None,
    }
}

fn number(n: usize) -> Value {
    Value::fixnum(n as i64).expect("a buffer position is a fixnum")
}

/// A character, or nil for none.
fn character(c: Option<i64>) -> Value {
    c.map_or(Value::NIL, |c| Value::fixnum(c).expect("a character is a fixnum"))
}

/// A fixnum argument's value.
fn fixnum(x: Value) -> Option<i64> {
    x.tag_is(1).then_some(x.0 as i64 >> 2)
}

/// Whether every character of T is one byte, so a byte offset is its
/// character offset.
#[inline(always)]
fn ascii(t: &AnnotatedBuffer) -> bool {
    t.len_bytes() == t.len_chars()
}

/// The position of byte AT.
#[inline(always)]
fn position(t: &AnnotatedBuffer, at: ByteOffset) -> Option<Value> {
    let c = if ascii(t) { at.0 } else { t.char_of_byte(at).ok()?.0 };
    Some(number(c + 1))
}

/// The byte of character position C, None past the text.
fn byte_of_position(t: &AnnotatedBuffer, c: i64) -> Option<ByteOffset> {
    let c = usize::try_from(c.checked_sub(1)?).ok()?;
    if c > t.len_chars() {
        return None;
    }
    if ascii(t) {
        return Some(ByteOffset(c));
    }
    t.byte_of_char(CharOffset(c)).ok()
}

#[inline(never)]
pub(crate) fn current_buffer(vm: &mut Vm, _: Value) -> Option<Value> {
    let v = vm.buffer_cell();
    (v != Value::NIL).then_some(v)
}

#[inline(never)]
pub(crate) fn point(vm: &mut Vm, _: Value) -> Option<Value> {
    let t = current(vm)?;
    position(t, t.point)
}

#[inline(never)]
pub(crate) fn point_min(vm: &mut Vm, _: Value) -> Option<Value> {
    let t = current(vm)?;
    position(t, t.accessible().start)
}

#[inline(never)]
pub(crate) fn point_max(vm: &mut Vm, _: Value) -> Option<Value> {
    let t = current(vm)?;
    position(t, t.accessible().end)
}

#[inline(never)]
pub(crate) fn buffer_size(vm: &mut Vm, buffer: Value) -> Option<Value> {
    if buffer != Value::NIL {
        return None;
    }
    Some(number(current(vm)?.len_chars()))
}

/// GNU Fgoto_char of a fixnum: point there, within the accessible region.
#[inline(never)]
pub(crate) fn goto_char(vm: &mut Vm, x: Value) -> Option<Value> {
    let c = fixnum(x)?;
    let t = current(vm)?;
    let accessible = t.accessible();
    let c = (c.saturating_sub(1).max(0) as usize).min(t.len_chars());
    let at = if ascii(t) { ByteOffset(c) } else { t.byte_of_char(CharOffset(c)).ok()? };
    let at = at.clamp(accessible.start, accessible.end);
    // A move in another turn's buffer: the general case parks on it.
    if at != t.point && !vm.claim_free(vm.buffer_cell().payload() as usize - 1) { return None; }
    current_mut(vm)?.point = at;
    Some(x)
}

/// GNU Fchar_after of nil or a fixnum.
#[inline(never)]
pub(crate) fn char_after(vm: &mut Vm, x: Value) -> Option<Value> {
    let t = current(vm)?;
    let at = if x == Value::NIL {
        t.point
    } else {
        match byte_of_position(t, fixnum(x)?) {
            Some(at) => at,
            None => return Some(Value::NIL),
        }
    };
    if !t.accessible().contains(&at) {
        return Some(Value::NIL);
    }
    if ascii(t) {
        return Some(character(t.byte_at(at.0).map(i64::from)));
    }
    Some(character(t.character_at(at).ok()?))
}

/// GNU Fchar_before of nil or a fixnum.
#[inline(never)]
pub(crate) fn char_before(vm: &mut Vm, x: Value) -> Option<Value> {
    let t = current(vm)?;
    let accessible = t.accessible();
    let at = if x == Value::NIL {
        t.point
    } else {
        match byte_of_position(t, fixnum(x)?) {
            Some(at) => at,
            None => return Some(Value::NIL),
        }
    };
    if at <= accessible.start || at > accessible.end {
        return Some(Value::NIL);
    }
    if ascii(t) {
        return Some(character(t.byte_at(at.0 - 1).map(i64::from)));
    }
    Some(character(t.character_at(ByteOffset(t.char_start_before(at.0))).ok()?))
}

/// GNU Ffollowing_char: the character after point, 0 at the end.
#[inline(never)]
pub(crate) fn following_char(vm: &mut Vm, _: Value) -> Option<Value> {
    let c = char_after(vm, Value::NIL)?;
    Some(if c == Value::NIL { number(0) } else { c })
}

/// GNU Fpreceding_char: the character before point, 0 at the beginning.
#[inline(never)]
pub(crate) fn preceding_char(vm: &mut Vm, _: Value) -> Option<Value> {
    let c = char_before(vm, Value::NIL)?;
    Some(if c == Value::NIL { number(0) } else { c })
}

/// Whether point is at an edge of the accessible region or its line: a
/// newline is one byte and never part of another character, so no
/// position is converted.
fn at_edge(vm: &Vm, line: bool, end: bool) -> Option<Value> {
    let t = current(vm)?;
    let (point, accessible) = (t.point, t.accessible());
    let at = match (line, end) {
        (false, false) => point == accessible.start,
        (false, true) => point == accessible.end,
        (true, false) => point == accessible.start || t.byte_at(point.0 - 1) == Some(b'\n'),
        (true, true) => point == accessible.end || t.byte_at(point.0) == Some(b'\n'),
    };
    Some(if at { Value::TRUE } else { Value::NIL })
}

#[inline(never)]
pub(crate) fn bobp(vm: &mut Vm, _: Value) -> Option<Value> {
    at_edge(vm, false, false)
}

#[inline(never)]
pub(crate) fn eobp(vm: &mut Vm, _: Value) -> Option<Value> {
    at_edge(vm, false, true)
}

#[inline(never)]
pub(crate) fn bolp(vm: &mut Vm, _: Value) -> Option<Value> {
    at_edge(vm, true, false)
}

#[inline(never)]
pub(crate) fn eolp(vm: &mut Vm, _: Value) -> Option<Value> {
    at_edge(vm, true, true)
}

/// Point N characters on, nil for 1, when that stays within the
/// accessible region; the edge's signal is the leaf's.
fn move_chars(vm: &mut Vm, n: i64) -> Option<Value> {
    current(vm)?;
    // A move in another turn's buffer: the general case parks on it.
    if n != 0 && !vm.claim_free(vm.buffer_cell().payload() as usize - 1) { return None; }
    let t = current_mut(vm)?;
    let accessible = t.accessible();
    if ascii(t) {
        let target = (t.point.0 as i64).checked_add(n)?;
        if target < accessible.start.0 as i64 || target > accessible.end.0 as i64 {
            return None;
        }
        t.point = ByteOffset(target as usize);
        return Some(Value::NIL);
    }
    move_multibyte(t, n)
}

/// `move_chars` in a text not all ASCII, out of line so the ASCII case
/// stays as short as it was.
#[inline(never)]
fn move_multibyte(t: &mut AnnotatedBuffer, n: i64) -> Option<Value> {
    let accessible = t.accessible();
    // A short move steps from point's byte, as GNU's does, converting nothing.
    let point = t.point;
    if let Some(at) = t.step_chars_mut(point, n) {
        if at < accessible.start || at > accessible.end {
            return None;
        }
        t.point = at;
        return Some(Value::NIL);
    }
    let point = t.char_of_byte(t.point).ok()?.0 as i64;
    let target = point.checked_add(n)?;
    let low = t.char_of_byte(accessible.start).ok()?.0 as i64;
    let high = t.char_of_byte(accessible.end).ok()?.0 as i64;
    if target < low || target > high {
        return None;
    }
    t.point = t.byte_of_char(CharOffset(target as usize)).ok()?;
    Some(Value::NIL)
}

#[inline(never)]
pub(crate) fn forward_char(vm: &mut Vm, n: Value) -> Option<Value> {
    move_chars(vm, if n == Value::NIL { 1 } else { fixnum(n)? })
}

#[inline(never)]
pub(crate) fn backward_char(vm: &mut Vm, n: Value) -> Option<Value> {
    move_chars(vm, if n == Value::NIL { -1 } else { fixnum(n)?.checked_neg()? })
}

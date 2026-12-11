//! Coarse list kernels shared by sealed handlers and indirect primitive calls.
#![forbid(unsafe_code)]
use super::*;

impl Vm {
    pub(crate) fn traversal_primitive(
        &mut self,
        p: Primitive,
        start: usize,
        n: usize,
    ) -> Result<Value> {
        let arity = if matches!(p, Primitive::Car | Primitive::Cdr | Primitive::Null) {
            1
        } else {
            2
        };
        if n != arity {
            return Err("wrong primitive arity".into());
        }
        let x = self.mutator.stack[start];
        let y = if n > 1 {
            self.mutator.stack[start + 1]
        } else {
            Value::NIL
        };
        self.traversal(p, x, y)
    }
    #[inline(always)]
    pub(crate) fn traversal(&mut self, p: Primitive, x: Value, y: Value) -> Result<Value> {
        use Primitive::*;
        match p {
            Null => Ok(if x == Value::NIL {
                Value::TRUE
            } else {
                Value::NIL
            }),
            Eq => Ok(if self.lisp_eq(x, y) { Value::TRUE } else { Value::NIL }),
            Car | Cdr => {
                if x == Value::NIL {
                    return Ok(x);
                }
                let pair = self.cons_pair(x)?;
                Ok(if p == Car { pair.0 } else { pair.1 })
            }
            Setcar | Setcdr => {
                let i = self.writable_cons(x)?;
                if p == Setcar {
                    self.conses.set_car(i, y);
                } else {
                    self.conses.set_cdr(i, y);
                }
                Ok(y)
            }
            Nth => {
                let count = match self.bigint_value(x).filter(|_| x.integer_value().is_none()) {
                    Some(big) => prim::prims::fns::big_nth_count(&big, y, |t| self.cons_pair(t).ok().map(|p| p.1)) as usize,
                    None => x.as_integer()?.max(0) as usize,
                };
                let mut tail = y;
                // Brent's cycle detector is needed only for counts larger than
                // the heap's possible proper-list length. Reduce the remaining
                // count modulo the cycle, rather than rejecting a valid nth.
                let mut anchor = tail;
                let mut power = 1usize;
                let mut period = 0usize;
                let mut remaining = count;
                while remaining != 0 {
                    if tail == Value::NIL {
                        return Ok(tail);
                    }
                    tail = self.cons_pair(tail)?.1;
                    remaining -= 1;
                    if count > self.list_limit() {
                        period += 1;
                        if tail == anchor {
                            remaining %= period;
                        } else if period == power {
                            anchor = tail;
                            power = power.saturating_mul(2);
                            period = 0;
                        }
                    }
                }
                Ok(if tail == Value::NIL {
                    tail
                } else {
                    self.cons_pair(tail)?.0
                })
            }
            Memq | Assq => {
                let (key, mut tail) = (x, y);
                // Single mutator: neither the arena length nor the mapped-image
                // size can change during this kernel. Keep the circularity bound.
                let limit = self.list_limit();
                let mut steps = 0;
                while tail != Value::NIL {
                    let (item, next) = self.cons_pair(tail)?;
                    if p == Memq {
                        if self.lisp_eq(item, key) {
                            return Ok(tail);
                        }
                    } else if item.tag_is(3) && self.lisp_eq(self.cons_pair(item)?.0, key) {
                        return Ok(item);
                    }
                    tail = next;
                    steps += 1;
                    if steps > limit {
                        return Err("circular list".into());
                    }
                }
                Ok(Value::NIL)
            }
            _ => unreachable!("traversal dispatch"),
        }
    }
}

impl Vm {
    /// The length of the proper list LIST, else UNBOUND: a dotted or
    /// circular list is the primitive's to report.
    #[inline(never)]
    pub(super) fn list_length_kernel(&self, list: Value) -> Value {
        let (mut tail, mut length, limit) = (list, 0usize, self.list_limit());
        while let Some((_, next)) = pair(self, tail) {
            tail = next;
            length += 1;
            if length > limit {
                return Value::UNBOUND;
            }
        }
        if tail == Value::NIL { Value::integer(length as i64).unwrap_or(Value::UNBOUND) } else { Value::UNBOUND }
    }
    /// `nthcdr' of a count below GNU's SMALL_LIST_LEN_MAX on a plain walk,
    /// else UNBOUND.
    #[inline(never)]
    pub(super) fn nthcdr_kernel(&self, count: Value, list: Value) -> Value {
        let Some(count) = count.integer_value().filter(|&n| n <= 127) else { return Value::UNBOUND };
        let mut tail = list;
        for _ in 0..count.max(0) {
            match pair(self, tail) {
                Some((_, next)) => tail = next,
                None if tail == Value::NIL => return Value::NIL,
                None => return Value::UNBOUND,
            }
        }
        tail
    }
    /// `member' over a proper list, else UNBOUND.
    #[inline(never)]
    pub(super) fn member_kernel(&self, element: Value, list: Value) -> Value {
        let (mut tail, mut steps, limit) = (list, 0usize, self.list_limit());
        while let Some((item, next)) = pair(self, tail) {
            match self.equal_kernel(element, item) {
                Value::TRUE => return tail,
                Value::UNBOUND => return Value::UNBOUND,
                _ => {}
            }
            tail = next;
            steps += 1;
            if steps > limit {
                return Value::UNBOUND;
            }
        }
        if tail == Value::NIL { Value::NIL } else { Value::UNBOUND }
    }
    /// `get', else UNBOUND: the tracking observes the read, and a pending
    /// built-in condition's properties go on its plist first.
    #[inline(never)]
    pub(super) fn get_kernel(&self, symbol: Value, property: Value) -> Value {
        if self.tracking.is_some() {
            return Value::UNBOUND;
        }
        match self.plist_owner(symbol) {
            Ok(Some(slot)) if self.slots[slot].condition_pending => Value::UNBOUND,
            Ok(owner) => self.plist_lookup(owner.map_or(Value::NIL, |slot| self.slots[slot].plist), property),
            Err(_) => Value::UNBOUND,
        }
    }
}

// Keep error formatting and image-authentication stack addresses out of the
// tail-threaded handler. Even a cold address escape can inhibit LLVM tail
// calls, so the pair comes back in two registers, not through a pointer to
// the handler's frame an Option would need: UNBOUND twice for no pair,
// which no cons holds (`threaded_dispatch_tests.rs`).
#[inline(never)]
fn mapped_pair(vm: &Vm, value: Value) -> (Value, Value) {
    vm.cons_pair(value).unwrap_or((Value::UNBOUND, Value::UNBOUND))
}
#[inline(always)]
pub(super) fn pair(vm: &Vm, value: Value) -> Option<(Value, Value)> {
    // A cons's index is its payload, so the image test is the index's bit.
    let index = value.index_if(3)?;
    if index & crate::frozen::IMAGE != 0 {
        let pair = mapped_pair(vm, value);
        return (pair != (Value::UNBOUND, Value::UNBOUND)).then_some(pair);
    }
    vm.conses.get(index).copied()
}
#[inline(always)]
fn kernel<const P: usize>(vm: &mut Vm, x: Value, y: Value) -> Option<Value> {
    use Primitive::*;
    let p = prim::descriptor(P)?.legacy()?;
    match p {
        Null => Some(if x == Value::NIL {
            Value::TRUE
        } else {
            Value::NIL
        }),
        Eq => Some(if vm.lisp_eq(x, y) { Value::TRUE } else { Value::NIL }),
        Car | Cdr => {
            if x == Value::NIL {
                return Some(x);
            }
            let (car, cdr) = pair(vm, x)?;
            Some(if p == Car { car } else { cdr })
        }
        Setcar | Setcdr => {
            let i = x.index_if(3)?;
            if i & crate::frozen::IMAGE != 0 || i >= vm.conses.len() {
                return None;
            }
            if p == Setcar {
                vm.conses.set_car(i, y);
            } else {
                vm.conses.set_cdr(i, y);
            }
            Some(y)
        }
        Nth => {
            let count = x.integer_value()?.max(0) as usize;
            if count > vm.list_limit() {
                return None;
            }
            let mut tail = y;
            for _ in 0..count {
                // Nil or malformed tails take the shared diagnostic path.
                tail = pair(vm, tail)?.1;
            }
            Some(if tail == Value::NIL {
                tail
            } else {
                pair(vm, tail)?.0
            })
        }
        Memq | Assq => {
            // Positioned symbols take the general path (`Vm::traversal`).
            let (key, mut tail) = if vm.symbols_with_pos_enabled() { return None } else { (x, y) };
            let limit = vm.list_limit();
            let mut steps = 0;
            while tail != Value::NIL {
                let (item, next) = pair(vm, tail)?;
                if p == Memq {
                    if item == key {
                        return Some(tail);
                    }
                } else if item.tag_is(3) && pair(vm, item)?.0 == key {
                    return Some(item);
                }
                tail = next;
                steps += 1;
                if steps > limit {
                    return None;
                }
            }
            Some(Value::NIL)
        }
        _ => unreachable!("traversal handler"),
    }
}

/// Dispatch a list-traversal kernel op for `threaded_hot`, returning UNBOUND
/// when the general primitive path must run.
#[inline(always)]
pub(super) fn op(vm: &mut Vm, op: super::audited::TraversalOp, x: Value, y: Value) -> Value {
    use super::audited::TraversalOp::{Assq, Car, Cdr, Memq, Nth, PlistGet};
    match op {
        Car => kernel::<{ Primitive::Car as usize }>(vm, x, Value::NIL),
        Cdr => kernel::<{ Primitive::Cdr as usize }>(vm, x, Value::NIL),
        Memq => kernel::<{ Primitive::Memq as usize }>(vm, x, y),
        Assq => kernel::<{ Primitive::Assq as usize }>(vm, x, y),
        Nth => kernel::<{ Primitive::Nth as usize }>(vm, x, y),
        PlistGet => plist_get_eq(vm, x, y),
    }
    .unwrap_or(Value::UNBOUND)
}

#[inline(always)]
fn plist_get_eq(vm: &Vm, mut tail: Value, key: Value) -> Option<Value> {
    if vm.symbols_with_pos_enabled() {
        return None;
    }
    let limit = vm.list_limit();
    let mut steps = 0;
    while tail.tag_is(3) {
        let (item, next) = pair(vm, tail)?;
        if !next.tag_is(3) {
            return Some(Value::NIL);
        }
        let (value, rest) = pair(vm, next)?;
        if item == key {
            return Some(value);
        }
        tail = rest;
        steps += 1;
        if steps > limit {
            return Some(Value::NIL);
        }
    }
    Some(Value::NIL)
}

/// `setcar` (0) or `setcdr` (1) of a private cons, making no call.
#[inline(always)]
pub(super) fn store_half(vm: &mut Vm, x: Value, field: usize, y: Value) -> bool {
    let Some(index) = private_cons(vm, x) else {
        return false;
    };
    vm.conses.set_half_unflagged(index, field, y);
    true
}

/// The private cons X names, in the table.
#[inline(always)]
fn private_cons(vm: &Vm, x: Value) -> Option<usize> {
    let i = x.index_if(3)?;
    (i & crate::frozen::IMAGE == 0 && i < vm.conses.inline_len()).then_some(i)
}

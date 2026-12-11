//! What a T2 primitive's `Step::Call` needs on every call, kept by the
//! mutator so a call from native code allocates nothing once warm: the
//! continuations a register names by index, with an O(1) lookup, and the
//! emptied request Vecs the engine hands back (`threaded::take_step`).

use crate::prim::{Protect, Then};
use crate::Value;

/// Slots in the lookup cache: more than the continuations a hot path uses.
const CACHE: usize = 64;
/// Emptied Vecs kept: a request's `args` and `saved`, for the few requests
/// a nested bracket (insert, then its after-change hooks) has in flight.
const POOL: usize = 8;
/// The largest emptied Vec kept, in Values: a wider one is a rare request's.
const KEPT_CAPACITY: usize = 64;

/// The T2 continuations a `K_THEN` register names by index, append-only, and
/// a direct-mapped cache of their indexes by code address; and the protected
/// calls' `Protect`s, which a primitive's consts are, a few. Holds no Value.
pub(crate) struct Continuations {
    known: Vec<Then>,
    cache: [(usize, u32); CACHE],
    protects: Vec<&'static Protect>,
}

impl Default for Continuations {
    fn default() -> Self {
        Continuations { known: Vec::new(), cache: [(0, 0); CACHE], protects: Vec::new() }
    }
}

impl Continuations {
    /// THEN's index, added if new.
    #[inline]
    pub(crate) fn index(&mut self, then: Then) -> usize {
        let address = then as usize;
        let slot = (address >> 4) % CACHE;
        let (cached, index) = self.cache[slot];
        if cached == address { return index as usize; }
        let index = match self.known.iter().position(|&known| std::ptr::fn_addr_eq(known, then)) {
            Some(index) => index,
            None => { self.known.push(then); self.known.len() - 1 }
        };
        self.cache[slot] = (address, index as u32);
        index
    }
    /// The continuation at INDEX, which `index` gave.
    #[inline]
    pub(crate) fn get(&self, index: usize) -> Then {
        self.known[index]
    }
    /// PROTECT's index, added if new.
    #[inline]
    pub(crate) fn protect_index(&mut self, protect: &'static Protect) -> usize {
        if let Some(index) = self.protects.iter().position(|&known| std::ptr::eq(known, protect)) { return index; }
        self.protects.push(protect);
        self.protects.len() - 1
    }
    /// The `Protect` at INDEX, which `protect_index` gave.
    #[inline]
    pub(crate) fn protect(&self, index: usize) -> &'static Protect {
        self.protects[index]
    }
}

/// Emptied request Vecs, for the next `Step::Call` to fill. Every Vec here is
/// empty, so the pool holds no Value.
#[derive(Default)]
pub(crate) struct StepVecs {
    empty: Vec<Vec<Value>>,
}

impl StepVecs {
    /// A Vec holding VALUES, reusing an emptied one when there is one.
    #[inline]
    pub(crate) fn take(&mut self, values: &[Value]) -> Vec<Value> {
        let mut out = self.empty.pop().unwrap_or_default();
        out.extend_from_slice(values);
        out
    }
    /// Keep USED, emptied, for a later request.
    #[inline]
    pub(crate) fn give(&mut self, mut used: Vec<Value>) {
        if self.empty.len() < POOL && used.capacity() != 0 && used.capacity() <= KEPT_CAPACITY {
            used.clear();
            self.empty.push(used);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prim::{Leaf, Next, Step};

    fn first(_: &mut Leaf<'_>, value: Value, _: &[Value]) -> Next { Ok(Step::Done(value)) }
    fn second(_: &mut Leaf<'_>, _: Value, _: &[Value]) -> Next { Ok(Step::Done(Value::NIL)) }

    #[test]
    fn an_index_names_its_continuation_and_stays_put() {
        let mut known = Continuations::default();
        let (a, b) = (known.index(first), known.index(second));
        assert_ne!(a, b);
        assert_eq!((known.index(first), known.index(second)), (a, b));
        assert!(std::ptr::fn_addr_eq(known.get(a), first as Then));
        assert!(std::ptr::fn_addr_eq(known.get(b), second as Then));
    }

    #[test]
    fn a_given_vec_comes_back_empty_with_its_capacity() {
        let mut pool = StepVecs::default();
        let used = pool.take(&[Value::NIL, Value::TRUE]);
        let capacity = used.capacity();
        pool.give(used);
        let again = pool.take(&[]);
        assert!(again.is_empty());
        assert_eq!(again.capacity(), capacity);
    }
}

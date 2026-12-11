//! Fast `Table<Object>` allocation path: avoids out-of-line
//! `drop_in_place::<Object>` calls and 32-byte stack spills when reusing
//! a `FREE` slot (which sweep always leaves as `Object::Free`).
use super::{CARD, FREE, FRESH, IN_USE, Table};
use crate::data::Object;

#[cold]
#[inline(never)]
fn replace_non_free(slot: &mut Object, value: Object, index: usize) -> usize {
    *slot = value;
    index
}

impl Table<Object> {
    /// Allocate a new `Object` entry, keeping the hot in-card reuse path
    /// call-free and bypassing `drop_in_place::<Object>` for `Object::Free`.
    #[expect(
        clippy::inline_always,
        reason = "inlining the call-free in-card fast path into allocate_float/float_kernel avoids callee-saved spills and drop_in_place"
    )]
    #[inline(always)]
    pub(crate) fn alloc_object(&mut self, value: Object) -> usize {
        let at = self.cursor;
        if self.free != 0
            && !at.is_multiple_of(CARD)
            && let Some(color) = self.colors.get_mut(at)
            && *color == FREE
        {
            #[cfg(test)]
            {
                self.reused += 1;
            }
            self.free -= 1;
            self.cursor = at + 1;
            self.cards.set(at / CARD, FRESH);
            *color = IN_USE;
            let slot = &mut self.entries[at];
            if matches!(slot, Object::Free) {
                std::mem::forget(std::mem::replace(slot, value));
                return at;
            }
            return replace_non_free(slot, value, at);
        }
        self.alloc_object_slow(value)
    }

    /// Allocate a `Float` directly into a `FREE` slot without constructing a
    /// 32-byte `Object` temporary on the stack before branching.
    #[expect(
        clippy::inline_always,
        reason = "keeps float_kernel's hot path free of 32-byte stack spills and store-forwarding stalls"
    )]
    #[inline(always)]
    pub(crate) fn alloc_float(&mut self, value: f64) -> usize {
        let at = self.cursor;
        if self.free != 0
            && !at.is_multiple_of(CARD)
            && let Some(color) = self.colors.get_mut(at)
            && *color == FREE
        {
            #[cfg(test)]
            {
                self.reused += 1;
            }
            self.free -= 1;
            self.cursor = at + 1;
            self.cards.set(at / CARD, FRESH);
            *color = IN_USE;
            let slot = &mut self.entries[at];
            if matches!(slot, Object::Free) {
                std::mem::forget(std::mem::replace(slot, Object::Float(value)));
                return at;
            }
            return replace_non_free(slot, Object::Float(value), at);
        }
        self.alloc_object_slow(Object::Float(value))
    }

    #[cold]
    #[inline(never)]
    fn alloc_object_slow(&mut self, value: Object) -> usize {
        if self.free == 0 {
            return self.push(value);
        }
        let Some(i) = self.next_free() else {
            return self.push(value);
        };
        #[cfg(test)]
        {
            self.reused += 1;
        }
        self.free -= 1;
        self.cursor = i + 1;
        self.cards.set(i / CARD, FRESH);
        self.colors[i] = IN_USE;
        let slot = &mut self.entries[i];
        if matches!(slot, Object::Free) {
            std::mem::forget(std::mem::replace(slot, value));
        } else {
            *slot = value;
        }
        i
    }
}

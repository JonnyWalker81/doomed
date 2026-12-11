//! A table's storage: its entries, colours or cards, in one `Vec`.
//!
//! Everything that reads or writes one element goes through `at` or `at_mut`
//! (and the `Index` impls and `pair_mut`); everything that reads the elements
//! whole, or changes their number or address, goes through `Deref` or the
//! `Vec` methods this type forwards.
use std::ops::{Deref, DerefMut, Index, IndexMut};

/// A table's elements.
#[derive(romacs_snapshot::Snapshot)]
pub(crate) struct Storage<T> {
    vec: Vec<T>,
}

impl<T> Default for Storage<T> {
    fn default() -> Self {
        Self::from(Vec::new())
    }
}

impl<T> From<Vec<T>> for Storage<T> {
    fn from(vec: Vec<T>) -> Self {
        Self { vec }
    }
}

impl<T> Storage<T> {
    /// How many elements there are.
    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.vec.len()
    }
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Element I.
    #[inline(always)]
    pub(crate) fn at(&self, i: usize) -> &T {
        &self.vec[i]
    }
    /// Element I, to change.
    #[inline(always)]
    pub(crate) fn at_mut(&mut self, i: usize) -> &mut T {
        &mut self.vec[i]
    }
    /// Element TARGET to change, beside element SOURCE to read: two
    /// different elements.
    pub(crate) fn pair_mut(&mut self, target: usize, source: usize) -> (&mut T, &T) {
        assert_ne!(target, source, "two different elements");
        if source < target {
            let (low, high) = self.vec.split_at_mut(target);
            (&mut high[0], &low[source])
        } else {
            let (low, high) = self.vec.split_at_mut(source);
            (&mut low[target], &high[0])
        }
    }
    /// Element I, if there is one.
    #[inline(always)]
    pub(crate) fn get(&self, i: usize) -> Option<&T> {
        (i < self.len()).then(|| self.at(i))
    }
    /// The elements whole, as a slice.
    pub(crate) fn as_slice(&self) -> &[T] {
        self
    }
    pub(crate) fn capacity(&self) -> usize {
        self.vec.capacity()
    }
    pub(crate) fn as_ptr(&self) -> *const T {
        self.vec.as_ptr()
    }
    pub(crate) fn as_mut_ptr(&mut self) -> *mut T {
        self.vec.as_mut_ptr()
    }
    pub(crate) fn push(&mut self, value: T) {
        self.vec.push(value);
    }
    pub(crate) fn reserve(&mut self, additional: usize) {
        self.vec.reserve(additional);
    }
    pub(crate) fn try_reserve_exact(&mut self, additional: usize) -> Result<(), std::collections::TryReserveError> {
        self.vec.try_reserve_exact(additional)
    }
    pub(crate) fn shrink_to(&mut self, min_capacity: usize) {
        self.vec.shrink_to(min_capacity);
    }
    /// Discard spare whole pages without shrinking the allocation.
    pub(crate) fn release_spare(&mut self, from: usize, to: usize) {
        let len = self.len();
        let spare = self.vec.spare_capacity_mut();
        let from = from.saturating_sub(len);
        let to = to.saturating_sub(len).min(spare.len());
        if from < to {
            crate::world::arena::release_spare(&mut spare[from..to]);
        }
    }
    pub(crate) fn truncate(&mut self, len: usize) {
        self.vec.truncate(len);
    }
    pub(crate) fn splice(&mut self, range: std::ops::Range<usize>, values: impl IntoIterator<Item = T>) {
        self.vec.splice(range, values);
    }
    pub(crate) fn retain_mut(&mut self, keep: impl FnMut(&mut T) -> bool) {
        self.vec.retain_mut(keep);
    }
}

impl Storage<u8> {
    /// Set BITS in card byte I.
    #[inline(always)]
    pub(crate) fn set(&mut self, i: usize, bits: u8) {
        *self.at_mut(i) |= bits;
    }
}

impl<T: Clone> Storage<T> {
    pub(crate) fn resize(&mut self, len: usize, value: T) {
        self.vec.resize(len, value);
    }
}

impl<T> Index<usize> for Storage<T> {
    type Output = T;
    #[inline(always)]
    fn index(&self, i: usize) -> &T {
        self.at(i)
    }
}

impl<T> IndexMut<usize> for Storage<T> {
    #[inline(always)]
    fn index_mut(&mut self, i: usize) -> &mut T {
        self.at_mut(i)
    }
}

/// A copy of the elements, the table's own.
impl<T: Clone> Clone for Storage<T> {
    fn clone(&self) -> Self {
        Self::from(self.as_slice().to_vec())
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Storage<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl<T: PartialEq, const N: usize> PartialEq<[T; N]> for Storage<T> {
    fn eq(&self, other: &[T; N]) -> bool {
        self.as_slice() == other
    }
}

/// A range of the elements, as a slice.
macro_rules! range_index {
    ($($range:ty),*) => {
        $(
            impl<T> Index<$range> for Storage<T> {
                type Output = [T];
                #[inline(always)]
                fn index(&self, range: $range) -> &[T] {
                    &(**self)[range]
                }
            }
            impl<T> IndexMut<$range> for Storage<T> {
                #[inline(always)]
                fn index_mut(&mut self, range: $range) -> &mut [T] {
                    &mut (**self)[range]
                }
            }
        )*
    };
}
range_index!(std::ops::Range<usize>, std::ops::RangeFrom<usize>, std::ops::RangeTo<usize>, std::ops::RangeFull,
    std::ops::RangeInclusive<usize>, std::ops::RangeToInclusive<usize>);

/// The elements whole.
impl<T> Deref for Storage<T> {
    type Target = [T];
    #[inline(always)]
    fn deref(&self) -> &[T] {
        &self.vec
    }
}

impl<T> DerefMut for Storage<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.vec
    }
}

impl<'a, T> IntoIterator for &'a Storage<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T> IntoIterator for &'a mut Storage<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

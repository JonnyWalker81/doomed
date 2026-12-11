//! `Schema` for the standard library's and other crates' data types the
//! derived types hold: what each owns and contains, for a walk. Byte counts are
//! exact for sequences, text and boxes; for hash tables, B-trees, ropes,
//! bignums and shared pointers they are estimates from their lengths and
//! capacities, without node overhead or padding.
use super::{EMPTY_HASH_TABLE, Schema, Settle, TAKEN, Walk};
use crate::copy::{Copier, Partial, Pointee};
use std::any::Any;
use std::mem::{size_of, size_of_val};

/// Values with nothing to visit and no allocation of their own.
macro_rules! leaves {
    ($($t:ty),* $(,)?) => {
        $(
            impl Schema for $t {
                const LEAF: bool = true;
                fn walk(&self, _: &mut Walk<'_>) {}
                fn any(&self) -> Option<&dyn Any> {
                    Some(self)
                }
                fn settle(&mut self, _: &mut Settle) {}
                fn copy(&self, _: &mut Copier) -> Self {
                    self.clone()
                }
            }
        )*
    };
}
leaves!(u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize, f32, f64, bool, char, (),
        std::time::Duration, std::time::SystemTime, std::num::NonZeroU32, std::num::NonZeroU64, std::num::NonZeroUsize,
        std::hash::RandomState, rustc_hash::FxBuildHasher, foldhash::fast::FixedState,
        romacs_store::Key, romacs_store::AnchorId, romacs_store::Bias);

/// Atomics: leaves, copied by their value now.
macro_rules! atomics {
    ($($t:ty),* $(,)?) => {
        $(
            impl Schema for $t {
                const LEAF: bool = true;
                fn walk(&self, _: &mut Walk<'_>) {}
                fn any(&self) -> Option<&dyn Any> {
                    Some(self)
                }
                fn settle(&mut self, _: &mut Settle) {}
                fn copy(&self, _: &mut Copier) -> Self {
                    <$t>::new(self.load(std::sync::atomic::Ordering::Relaxed))
                }
            }
        )*
    };
}
atomics!(std::sync::atomic::AtomicBool, std::sync::atomic::AtomicU8, std::sync::atomic::AtomicU32,
         std::sync::atomic::AtomicU64, std::sync::atomic::AtomicUsize, std::sync::atomic::AtomicI64);

/// Unsized text, met through a pointer that owns it.
macro_rules! unsized_text {
    ($($t:ty),* $(,)?) => {
        $(
            impl Schema for $t {
                const LEAF: bool = true;
                fn walk(&self, _: &mut Walk<'_>) {}
                fn any(&self) -> Option<&dyn Any> {
                    None
                }
                fn settle(&mut self, _: &mut Settle) {}
            }
        )*
    };
}
unsized_text!(str, std::path::Path, std::ffi::OsStr);

/// Owned text: an allocation of its capacity.
macro_rules! owned_text {
    ($($t:ty),* $(,)?) => {
        $(
            impl Schema for $t {
                fn walk(&self, w: &mut Walk<'_>) {
                    w.own(self.capacity());
                }
                fn any(&self) -> Option<&dyn Any> {
                    Some(self)
                }
                fn settle(&mut self, _: &mut Settle) {}
                fn copy(&self, _: &mut Copier) -> Self {
                    self.clone()
                }
                // A chunk of 64 bytes an element, as a rope's.
                fn weigh(&self, budget: &mut usize) {
                    *budget = budget.saturating_sub(size_of_val(&**self) / 64);
                }
            }
        )*
    };
}
owned_text!(std::path::PathBuf, std::ffi::OsString);

/// The bytes of text a step of a copy takes at most (`String::copy_step`).
const TEXT_CHUNK: usize = 64 << 10;

/// Owned text, copied in chunks of `TEXT_CHUNK` bytes, each ending on a
/// character's boundary.
impl Schema for String {
    fn walk(&self, w: &mut Walk<'_>) {
        w.own(self.capacity());
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, _: &mut Settle) {}
    fn copy(&self, _: &mut Copier) -> Self {
        self.clone()
    }
    // A chunk of 64 bytes an element, as a rope's.
    fn weigh(&self, budget: &mut usize) {
        *budget = budget.saturating_sub(self.len() / 64);
    }
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        let mut made = p.made.take().map_or_else(|| Self::with_capacity(self.len()), crate::copy::unbox::<Self>);
        while p.at < self.len() {
            let mut end = (p.at + TEXT_CHUNK).min(self.len());
            while !self.is_char_boundary(end) {
                end += 1;
            }
            made.push_str(&self[p.at..end]);
            p.at = end;
            if p.at < self.len() && c.tick() {
                p.made = Some(Box::new(made));
                return None;
            }
        }
        Some(made)
    }
}

fn store_slice_bytes(slice: romacs_store::Slice<'_>, multibyte: bool) -> Vec<u8> {
    match slice {
        romacs_store::Slice::Utf8(s) => s.as_bytes().to_vec(),
        romacs_store::Slice::Verbatim(b) => b.to_vec(),
        romacs_store::Slice::Raw(b) if !multibyte => b.to_vec(),
        romacs_store::Slice::Raw(b) => romacs_store::Piece::raw_multibyte(b).to_internal().into_owned(),
    }
}

fn copy_typed(typed: &romacs_store::Typed) -> romacs_store::Typed {
    match typed {
        romacs_store::Typed::FrontSticky(romacs_store::props::Sticky::Keys(keys)) => {
            romacs_store::Typed::FrontSticky(romacs_store::props::Sticky::Keys(std::sync::Arc::from(&**keys)))
        }
        romacs_store::Typed::RearNonsticky(romacs_store::props::Sticky::Keys(keys)) => {
            romacs_store::Typed::RearNonsticky(romacs_store::props::Sticky::Keys(std::sync::Arc::from(&**keys)))
        }
        other => other.clone(),
    }
}

fn copy_prop_set<V: romacs_store::Value + Schema>(
    set: &romacs_store::PropSet<V>,
    c: &mut Copier,
) -> romacs_store::PropSet<V> {
    if set.is_empty() {
        return romacs_store::PropSet::default();
    }
    if let [p] = set.props() {
        return romacs_store::PropSet::from_pairs(&[(p.key, p.value.copy(c), copy_typed(&p.typed))]);
    }
    let pairs: Vec<_> = set
        .props()
        .iter()
        .map(|p| (p.key, p.value.copy(c), copy_typed(&p.typed)))
        .collect();
    romacs_store::PropSet::from_pairs(&pairs)
}

fn store_chunks_buffer<V: romacs_store::Value + Schema>(
    chunks: Vec<Vec<u8>>,
    props: Option<romacs_store::Runs<romacs_store::PropSet<V>>>,
    multibyte: bool,
    src: &romacs_store::Buffer<V>,
) -> romacs_store::Buffer<V> {
    let piece = if chunks.is_empty() {
        romacs_store::Piece::default()
    } else if !multibyte {
        romacs_store::Piece::from_raw_chunks(chunks, false)
    } else {
        romacs_store::Piece::from_internal_chunks(chunks)
            .unwrap_or_else(|_| crate::copy::broken("store buffer held unrepresentable internal bytes"))
    };
    let mut buf = romacs_store::Buffer::new(&piece, multibyte);
    let len = buf.text().len_bytes();
    if let Some(props) = props {
        buf.splice_props(0..len, props);
    }
    let markers = src.markers();
    if !markers.is_empty() {
        for id in markers.in_range(0, len) {
            if let (Some(pos), Some(bias)) = (markers.resolve(id), markers.bias(id)) {
                let _ = buf.set_marker(id, Some((pos, bias)));
            }
        }
    }
    let overlays = src.overlays();
    if !overlays.is_empty() {
        let mut place = romacs_store::Place::whole(len);
        for (id, range, ov) in overlays.all_entries() {
            let make = romacs_store::OverlayEdit::Make {
                range,
                front_advance: ov.front_advance,
                rear_advance: ov.rear_advance,
                owner: ov.owner,
            };
            let _ = buf.apply(romacs_store::Op::Overlay { id, edit: make }, &mut place);
            if ov.evaporate {
                let _ = buf.apply(romacs_store::Op::Overlay { id, edit: romacs_store::OverlayEdit::Evaporate(true) }, &mut place);
            }
            if ov.invisible.is_some() {
                let _ = buf.apply(romacs_store::Op::Overlay { id, edit: romacs_store::OverlayEdit::Invisible(ov.invisible) }, &mut place);
            }
            if ov.face.is_some() {
                let _ = buf.apply(romacs_store::Op::Overlay { id, edit: romacs_store::OverlayEdit::Face(ov.face) }, &mut place);
            }
            if ov.display.is_some() {
                let _ = buf.apply(romacs_store::Op::Overlay { id, edit: romacs_store::OverlayEdit::Display(ov.display) }, &mut place);
            }
        }
    }
    buf
}

/// A store buffer's clone shares its chunks: a copy rebuilds them freshly in
/// the target allocator so no `Arc` points outside the world arena.
impl<V: romacs_store::Value + Schema> Schema for romacs_store::Buffer<V> {
    fn walk(&self, w: &mut Walk<'_>) {
        let len = self.text().len_bytes();
        w.own(len);
        if !self.props_is_empty() {
            for (_, set) in self.prop_runs(0..len) {
                for p in set.props() {
                    p.value.walk(w);
                }
            }
        }
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, _: &mut Settle) {}
    fn copy(&self, c: &mut Copier) -> Self {
        let text = self.text();
        let multibyte = text.is_multibyte();
        let iter = text
            .chunks(0..text.len_bytes())
            .unwrap_or_else(|_| crate::copy::broken("store buffer chunk boundary corrupted"));
        let chunks = iter.map(|(slice, _)| store_slice_bytes(slice, multibyte)).collect();
        let props = (!self.props_is_empty()).then(|| self.props().copy(c));
        store_chunks_buffer(chunks, props, multibyte, self)
    }
    fn weigh(&self, budget: &mut usize) {
        *budget = budget.saturating_sub(self.text().len_bytes() / 64 + self.props().count());
    }
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        let text = self.text();
        let multibyte = text.is_multibyte();
        let len = text.len_bytes();
        if p.fields.is_empty() {
            let mut chunks: Vec<Vec<u8>> = p.made.take().map_or_else(Vec::new, crate::copy::unbox::<Vec<Vec<u8>>>);
            if p.at < len {
                let iter = text
                    .chunks(p.at..len)
                    .unwrap_or_else(|_| crate::copy::broken("store buffer chunk boundary corrupted"));
                for (slice, _) in iter {
                    let bytes = store_slice_bytes(slice, multibyte);
                    p.at += bytes.len();
                    chunks.push(bytes);
                    if p.at < len && c.tick() {
                        p.made = Some(Box::new(chunks));
                        return None;
                    }
                }
            }
            p.field(chunks);
        }
        let props = if self.props_is_empty() {
            None
        } else {
            Some(self.props().copy_step(p.inner(), c)?)
        };
        let chunks: Vec<Vec<u8>> = crate::copy::next_field(&mut p.take_fields());
        Some(store_chunks_buffer(chunks, props, multibyte, self))
    }
}

/// Runs copied per incremental batch before joining onto the target treap and checking the step deadline.
const RUN_COPY_BATCH: usize = 64;

impl<V: romacs_store::Value + Schema> Schema for romacs_store::Runs<romacs_store::PropSet<V>> {
    fn walk(&self, w: &mut Walk<'_>) {
        if !self.props_is_empty() {
            for (_, set) in self.runs() {
                for p in set.props() {
                    p.value.walk(w);
                }
            }
        }
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, _: &mut Settle) {}
    fn copy(&self, c: &mut Copier) -> Self {
        if self.is_empty() {
            return Self::default();
        }
        if self.props_is_empty() {
            return Self::new(self.len(), romacs_store::PropSet::default());
        }
        Self::from_runs(self.runs().map(|(len, set)| (len, copy_prop_set(set, c))))
    }
    fn weigh(&self, budget: &mut usize) {
        *budget = budget.saturating_sub(self.count());
    }
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        let len = self.len();
        if len == 0 {
            return Some(Self::default());
        }
        if self.props_is_empty() {
            return Some(Self::new(len, romacs_store::PropSet::default()));
        }
        let mut prefix: Self = p.made.take().map_or_else(Self::default, crate::copy::unbox::<Self>);
        let mut batch = Vec::with_capacity(RUN_COPY_BATCH);
        let mut iter = self.iter(p.at..len);
        while p.at < len {
            batch.clear();
            for (range, set) in (&mut iter).take(RUN_COPY_BATCH) {
                batch.push((range.len(), copy_prop_set(set, c)));
                p.at = range.end;
            }
            if !batch.is_empty() {
                prefix.join(Self::from_runs(batch.drain(..)));
            }
            if p.at < len && c.spent() {
                p.made = Some(Box::new(prefix));
                return None;
            }
        }
        Some(prefix)
    }
}

impl Schema for romacs_store::ReadCursor {
    fn walk(&self, _: &mut Walk<'_>) {}
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, _: &mut Settle) {}
    fn copy(&self, _: &mut Copier) -> Self {
        Self::default()
    }
}

impl Schema for num_bigint::BigUint {
    fn walk(&self, w: &mut Walk<'_>) {
        w.own(self.iter_u64_digits().len() * size_of::<u64>());
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, _: &mut Settle) {}
    // Its digits are a vector of its own.
    fn copy(&self, _: &mut Copier) -> Self {
        self.clone()
    }
}

impl Schema for num_bigint::BigInt {
    fn walk(&self, w: &mut Walk<'_>) {
        w.own(self.iter_u64_digits().len() * size_of::<u64>());
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, _: &mut Settle) {}
    // Its digits are a vector of its own.
    fn copy(&self, _: &mut Copier) -> Self {
        self.clone()
    }
}

impl<T: Schema> Schema for [T] {
    fn walk(&self, w: &mut Walk<'_>) {
        w.elements(self.iter());
    }
    fn any(&self) -> Option<&dyn Any> {
        None
    }
    fn settle(&mut self, s: &mut Settle) {
        for item in self.iter_mut() {
            item.settle(s);
        }
    }
}

impl<T: Schema, const N: usize> Schema for [T; N] {
    fn walk(&self, w: &mut Walk<'_>) {
        w.elements(self.iter());
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        for item in self.iter_mut() {
            item.settle(s);
        }
    }
    fn copy(&self, c: &mut Copier) -> Self {
        std::array::from_fn(|i| self[i].copy(c))
    }
    fn weigh(&self, budget: &mut usize) {
        super::weigh_elements(N, self.iter(), budget);
    }
    // Element by element, as a sequence's.
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        let made = super::copy_elements(N, |at| &self[at], p, c, || Vec::with_capacity(N), Vec::push)?;
        match made.try_into() {
            Ok(array) => Some(array),
            Err(_) => unreachable!("every element copied"),
        }
    }
}

/// Sequences: an allocation of their capacity, and their elements.
macro_rules! sequences {
    ($($t:ident)::+ $push:ident; $($rest:tt)*) => {
        impl<T: Schema> Schema for $($t)::+<T> {
            fn walk(&self, w: &mut Walk<'_>) {
                w.own(self.capacity() * size_of::<T>());
                w.elements(self.iter());
            }
            fn any(&self) -> Option<&dyn Any> {
                Some(self)
            }
            fn settle(&mut self, s: &mut Settle) {
                for item in self.iter_mut() {
                    item.settle(s);
                }
            }
            fn copy(&self, c: &mut Copier) -> Self {
                self.iter().map(|item| item.copy(c)).collect()
            }
            fn weigh(&self, budget: &mut usize) {
                super::weigh_elements(self.len(), self.iter(), budget);
            }
            // Element by element, each resuming in itself: a step ends
            // where the clock says.
            fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
                super::copy_elements(self.len(), |at| &self[at], p, c, || $($t)::+::<T>::with_capacity(self.len()), |made, copy| made.$push(copy))
            }
        }
        sequences!($($rest)*);
    };
    () => {};
}
sequences!(Vec push; std::collections::VecDeque push_back;);

/// A heap's elements are not reached mutably: making the heap again would
/// run their comparison, which may change them, so they are checked.
impl<T: Schema + Ord> Schema for std::collections::BinaryHeap<T> {
    fn walk(&self, w: &mut Walk<'_>) {
        w.own(self.capacity() * size_of::<T>());
        w.elements(self.iter());
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        for item in self.iter() {
            s.unreachable(item);
        }
    }
    // Its elements' order is a heap's still: copies compare as they do.
    fn copy(&self, c: &mut Copier) -> Self {
        self.iter().map(|item| item.copy(c)).collect::<Vec<T>>().into()
    }
}

impl<T: Schema> Schema for Option<T> {
    fn walk(&self, w: &mut Walk<'_>) {
        if let Some(value) = self {
            w.value(value);
        }
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        if let Some(value) = self {
            value.settle(s);
        }
    }
    fn copy(&self, c: &mut Copier) -> Self {
        self.as_ref().map(|value| value.copy(c))
    }
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        match self {
            Some(value) => value.copy_step(p, c).map(Some),
            None => Some(None),
        }
    }
    fn weigh(&self, budget: &mut usize) {
        if let Some(value) = self {
            value.weigh(budget);
        }
    }
}

impl<T: Schema, E: Schema> Schema for Result<T, E> {
    fn walk(&self, w: &mut Walk<'_>) {
        match self {
            Ok(value) => w.value(value),
            Err(error) => w.value(error),
        }
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        match self {
            Ok(value) => value.settle(s),
            Err(error) => error.settle(s),
        }
    }
    fn copy(&self, c: &mut Copier) -> Self {
        match self {
            Ok(value) => Ok(value.copy(c)),
            Err(error) => Err(error.copy(c)),
        }
    }
}

impl<T: Schema> Schema for std::cell::OnceCell<T> {
    fn walk(&self, w: &mut Walk<'_>) {
        if let Some(value) = self.get() {
            w.value(value);
        }
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        if let Some(value) = self.get_mut() {
            value.settle(s);
        }
    }
    fn copy(&self, c: &mut Copier) -> Self {
        self.get().map_or_else(Self::new, |value| Self::from(value.copy(c)))
    }
}

impl<T: Schema> Schema for std::sync::OnceLock<T> {
    fn walk(&self, w: &mut Walk<'_>) {
        if let Some(value) = self.get() {
            w.value(value);
        }
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        if let Some(value) = self.get_mut() {
            value.settle(s);
        }
    }
    fn copy(&self, c: &mut Copier) -> Self {
        self.get().map_or_else(Self::new, |value| Self::from(value.copy(c)))
    }
    fn weigh(&self, budget: &mut usize) {
        if let Some(value) = self.get() {
            value.weigh(budget);
        }
    }
    // Its value in steps, as the value steps.
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        match self.get() {
            Some(value) => value.copy_step(p, c).map(Self::from),
            None => Some(Self::new()),
        }
    }
}

impl<T: Schema> Schema for std::ops::Range<T> {
    fn walk(&self, w: &mut Walk<'_>) {
        w.value(&self.start);
        w.value(&self.end);
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        self.start.settle(s);
        self.end.settle(s);
    }
    fn copy(&self, c: &mut Copier) -> Self {
        self.start.copy(c)..self.end.copy(c)
    }
}

impl<T: Schema> Schema for std::ops::RangeInclusive<T> {
    fn walk(&self, w: &mut Walk<'_>) {
        w.value(self.start());
        w.value(self.end());
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        // Its bounds are reached only by reading them.
        s.unreachable(self.start());
        s.unreachable(self.end());
    }
    fn copy(&self, c: &mut Copier) -> Self {
        self.start().copy(c)..=self.end().copy(c)
    }
}

/// An empty standard hash table points its control bytes at a static of
/// the executable; another holds an allocation of its buckets.
fn hash_table<E>(w: &mut Walk<'_>, capacity: usize) {
    if capacity == 0 {
        w.note(EMPTY_HASH_TABLE);
    } else {
        w.own(capacity * (size_of::<E>() + 1));
    }
}

/// Room for LEN entries in a hash table's copy, and at least one: an empty
/// table would point at the executable's static (`Settle`).
fn table_room(len: usize) -> usize {
    len.max(1)
}

/// The elements of a map or set ITEMS copied by COPY from P's element on,
/// a step at a time (`Schema::copy_step`): whether all are. A map
/// unchanged since the last step iterates in the same order, and the
/// elements copied before are skipped: a walk of up to the map's length a
/// step, which costs a step less than its entries' addresses taken in one
/// as its copy begins (a list of them faulted into the save arena at once
/// doubled a pass's longest step, measured).
fn copy_items<I>(items: impl Iterator<Item = I>, p: &mut Partial, c: &mut Copier, mut copy: impl FnMut(I, &mut Copier)) -> bool {
    for item in items.skip(p.at) {
        copy(item, c);
        p.at += 1;
        if c.tick() {
            return false;
        }
    }
    true
}

impl<K: Schema + Eq + std::hash::Hash, V: Schema, S: Schema + std::hash::BuildHasher> Schema for std::collections::HashMap<K, V, S> {
    fn walk(&self, w: &mut Walk<'_>) {
        hash_table::<(K, V)>(w, self.capacity());
        w.value(self.hasher());
        w.elements(self.keys());
        w.elements(self.values());
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        if self.capacity() == 0 {
            s.empty_table(|| self.reserve(1));
        }
        s.unreachable(self.hasher());
        for key in self.keys() {
            s.unreachable(key);
        }
        for value in self.values_mut() {
            value.settle(s);
        }
    }
    fn copy(&self, c: &mut Copier) -> Self {
        let mut copy = Self::with_capacity_and_hasher(table_room(self.len()), self.hasher().copy(c));
        for (key, value) in self {
            copy.insert(key.copy(c), value.copy(c));
        }
        copy
    }
    fn weigh(&self, budget: &mut usize) {
        super::weigh_elements(self.len(), self.keys(), budget);
        super::weigh_elements(0, self.values(), budget);
    }
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        let mut made = match p.made.take() {
            Some(made) => crate::copy::unbox::<Self>(made),
            None => Self::with_capacity_and_hasher(table_room(self.len()), self.hasher().copy(c)),
        };
        let done = copy_items(self.iter(), p, c, |(key, value), c| {
            made.insert(key.copy(c), value.copy(c));
        });
        if done { Some(made) } else { p.made = Some(Box::new(made)); None }
    }
}

impl<K: Schema + Eq + std::hash::Hash, S: Schema + std::hash::BuildHasher> Schema for std::collections::HashSet<K, S> {
    fn walk(&self, w: &mut Walk<'_>) {
        hash_table::<K>(w, self.capacity());
        w.value(self.hasher());
        w.elements(self.iter());
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        if self.capacity() == 0 {
            s.empty_table(|| self.reserve(1));
        }
        s.unreachable(self.hasher());
        for key in self.iter() {
            s.unreachable(key);
        }
    }
    fn copy(&self, c: &mut Copier) -> Self {
        let mut copy = Self::with_capacity_and_hasher(table_room(self.len()), self.hasher().copy(c));
        for key in self {
            copy.insert(key.copy(c));
        }
        copy
    }
    fn weigh(&self, budget: &mut usize) {
        super::weigh_elements(self.len(), self.iter(), budget);
    }
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        let mut made = match p.made.take() {
            Some(made) => crate::copy::unbox::<Self>(made),
            None => Self::with_capacity_and_hasher(table_room(self.len()), self.hasher().copy(c)),
        };
        let done = copy_items(self.iter(), p, c, |key, c| {
            made.insert(key.copy(c));
        });
        if done { Some(made) } else { p.made = Some(Box::new(made)); None }
    }
}

/// A B-tree's nodes, counted by the entries they hold.
impl<K: Schema + Ord, V: Schema> Schema for std::collections::BTreeMap<K, V> {
    fn walk(&self, w: &mut Walk<'_>) {
        w.own(self.len() * size_of::<(K, V)>());
        w.elements(self.keys());
        w.elements(self.values());
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        for key in self.keys() {
            s.unreachable(key);
        }
        for value in self.values_mut() {
            value.settle(s);
        }
    }
    fn copy(&self, c: &mut Copier) -> Self {
        self.iter().map(|(key, value)| (key.copy(c), value.copy(c))).collect()
    }
    fn weigh(&self, budget: &mut usize) {
        super::weigh_elements(self.len(), self.keys(), budget);
        super::weigh_elements(0, self.values(), budget);
    }
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        let mut made = p.made.take().map_or_else(Self::new, crate::copy::unbox::<Self>);
        let done = copy_items(self.iter(), p, c, |(key, value), c| {
            made.insert(key.copy(c), value.copy(c));
        });
        if done { Some(made) } else { p.made = Some(Box::new(made)); None }
    }
}

impl<K: Schema + Ord> Schema for std::collections::BTreeSet<K> {
    fn walk(&self, w: &mut Walk<'_>) {
        w.own(self.len() * size_of::<K>());
        w.elements(self.iter());
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        for key in self.iter() {
            s.unreachable(key);
        }
    }
    fn copy(&self, c: &mut Copier) -> Self {
        self.iter().map(|key| key.copy(c)).collect()
    }
    fn weigh(&self, budget: &mut usize) {
        super::weigh_elements(self.len(), self.iter(), budget);
    }
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        let mut made = p.made.take().map_or_else(Self::new, crate::copy::unbox::<Self>);
        let done = copy_items(self.iter(), p, c, |key, c| {
            made.insert(key.copy(c));
        });
        if done { Some(made) } else { p.made = Some(Box::new(made)); None }
    }
}

impl<T: Schema + Pointee + ?Sized> Schema for Box<T> {
    fn walk(&self, w: &mut Walk<'_>) {
        w.own(size_of_val(&**self));
        w.value(&**self);
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, s: &mut Settle) {
        (**self).settle(s);
    }
    fn copy(&self, c: &mut Copier) -> Self {
        (**self).copy_box(c)
    }
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        (**self).copy_box_step(p, c)
    }
    // Its allocation is an element.
    fn weigh(&self, budget: &mut usize) {
        *budget = budget.saturating_sub(1);
        (**self).weigh_pointee(budget);
    }
}

/// Shared pointers: the allocation and its value, the first time the walk
/// meets them; its two counts beside the value. A copy is made once, the
/// first time a copy meets it (`Copier::rc`).
macro_rules! shared {
    ($($t:ident)::+, $copy:ident, $step:ident; $($rest:tt)*) => {
        impl<T: Schema + Pointee + ?Sized> Schema for $($t)::+<T> {
            fn walk(&self, w: &mut Walk<'_>) {
                if w.first_share($($t)::+::as_ptr(self).cast::<u8>() as usize) {
                    w.own(size_of_val(&**self) + 2 * size_of::<usize>());
                    w.value(&**self);
                }
            }
            fn any(&self) -> Option<&dyn Any> {
                Some(self)
            }
            fn settle(&mut self, s: &mut Settle) {
                let address = $($t)::+::as_ptr(self).cast::<u8>() as usize;
                match $($t)::+::get_mut(self) {
                    Some(value) => value.settle(s),
                    None => s.shared(address, &**self),
                }
            }
            fn copy(&self, c: &mut Copier) -> Self {
                (**self).$copy($($t)::+::as_ptr(self).cast::<u8>() as usize, c)
            }
            fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
                (**self).$step($($t)::+::as_ptr(self).cast::<u8>() as usize, p, c)
            }
            // Its allocation is an element.
            fn weigh(&self, budget: &mut usize) {
                *budget = budget.saturating_sub(1);
                (**self).weigh_pointee(budget);
            }
        }
        shared!($($rest)*);
    };
    () => {};
}
shared!(std::rc::Rc, copy_rc, copy_rc_step; std::sync::Arc, copy_arc, copy_arc_step;);

/// A weak pointer's value is its strong pointers' to walk. Its copy points
/// to its value's copy, made now when no copy met it yet, or dangles when
/// the value is gone (`Copier::rc_weak`).
macro_rules! weak {
    ($($t:ident)::+, $copy:ident, $weak:ident; $($rest:tt)*) => {
        impl<T: Schema> Schema for $($t)::+<T> {
            fn walk(&self, _: &mut Walk<'_>) {}
            fn any(&self) -> Option<&dyn Any> {
                Some(self)
            }
            fn settle(&mut self, _: &mut Settle) {}
            fn copy(&self, c: &mut Copier) -> Self {
                // Its value is read through a strong pointer only when no copy
                // met it yet: the count it takes is given back at once.
                let address = self.as_ptr().cast::<u8>() as usize;
                let copied = c.$weak(address, self.strong_count() > 0, |c| {
                    let live = self.upgrade().unwrap_or_else(|| crate::copy::broken("a weak pointer's value gone"));
                    (*live).$copy(address, c)
                });
                copied.unwrap_or_default()
            }
        }
        weak!($($rest)*);
    };
    () => {};
}
weak!(std::rc::Weak, copy_rc, rc_weak; std::sync::Weak, copy_arc, arc_weak;);

impl<T: Schema + Copy> Schema for std::cell::Cell<T> {
    fn walk(&self, w: &mut Walk<'_>) {
        w.value(&self.get());
    }
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, _: &mut Settle) {}
    fn copy(&self, c: &mut Copier) -> Self {
        Self::new(self.get().copy(c))
    }
}

/// A cell or lock a copy finds taken: nothing at rest holds one, so a copy
/// of it is no copy of a VM at rest.
const TAKEN_IN_COPY: &str = "a copy met a cell or lock taken";

impl<T: Schema> Schema for std::cell::RefCell<T> {
    fn walk(&self, w: &mut Walk<'_>) {
        // Mutably, so that a borrow of any kind held now is seen: a restored
        // process would find its count still held.
        match self.try_borrow_mut() {
            Ok(value) => w.value(&*value),
            Err(_) => w.note(TAKEN),
        }
    }
    fn any(&self) -> Option<&dyn Any> {
        None
    }
    fn settle(&mut self, s: &mut Settle) {
        self.get_mut().settle(s);
    }
    fn copy(&self, c: &mut Copier) -> Self {
        Self::new(self.try_borrow().unwrap_or_else(|_| crate::copy::broken(TAKEN_IN_COPY)).copy(c))
    }
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        self.try_borrow().unwrap_or_else(|_| crate::copy::broken(TAKEN_IN_COPY)).copy_step(p, c).map(Self::new)
    }
    fn weigh(&self, budget: &mut usize) {
        if let Ok(value) = self.try_borrow() {
            value.weigh(budget);
        }
    }
}

impl<T: Schema> Schema for std::sync::Mutex<T> {
    fn walk(&self, w: &mut Walk<'_>) {
        match self.try_lock() {
            Ok(value) => w.value(&*value),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => w.value(&*poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => w.note(TAKEN),
        }
    }
    fn any(&self) -> Option<&dyn Any> {
        None
    }
    fn settle(&mut self, s: &mut Settle) {
        // A poisoned lock's value is as settled as any other.
        self.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner).settle(s);
    }
    fn copy(&self, c: &mut Copier) -> Self {
        Self::new(self.held().copy(c))
    }
    fn copy_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Self> {
        self.held().copy_step(p, c).map(Self::new)
    }
    fn weigh(&self, budget: &mut usize) {
        if let Ok(value) = self.try_lock() {
            value.weigh(budget);
        }
    }
}

/// A lock a copy reads: held for the copy, a poisoned one's value as any.
trait Held<T> {
    fn held(&self) -> std::sync::MutexGuard<'_, T>;
}

impl<T> Held<T> for std::sync::Mutex<T> {
    fn held(&self) -> std::sync::MutexGuard<'_, T> {
        match self.try_lock() {
            Ok(value) => value,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => panic!("{TAKEN_IN_COPY}"),
        }
    }
}

impl<T: Schema> Schema for std::sync::RwLock<T> {
    fn walk(&self, w: &mut Walk<'_>) {
        // For writing, so that a reader holding it now is seen.
        match self.try_write() {
            Ok(value) => w.value(&*value),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => w.value(&*poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => w.note(TAKEN),
        }
    }
    fn any(&self) -> Option<&dyn Any> {
        None
    }
    fn settle(&mut self, s: &mut Settle) {
        // A poisoned lock's value is as settled as any other.
        self.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner).settle(s);
    }
    fn copy(&self, c: &mut Copier) -> Self {
        let value = match self.try_read() {
            Ok(value) => value,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => panic!("{TAKEN_IN_COPY}"),
        };
        Self::new(value.copy(c))
    }
}

impl<T: ?Sized + 'static> Schema for std::marker::PhantomData<T> {
    const LEAF: bool = true;
    fn walk(&self, _: &mut Walk<'_>) {}
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, _: &mut Settle) {}
    fn copy(&self, _: &mut Copier) -> Self {
        Self
    }
}

impl<H: 'static> Schema for std::hash::BuildHasherDefault<H> {
    const LEAF: bool = true;
    fn walk(&self, _: &mut Walk<'_>) {}
    fn any(&self) -> Option<&dyn Any> {
        Some(self)
    }
    fn settle(&mut self, _: &mut Settle) {}
    fn copy(&self, _: &mut Copier) -> Self {
        Self::default()
    }
}

#[cfg(test)]
mod store_tests {
    use super::*;

    #[test]
    fn store_buffer_copy_and_copy_step_preserve_both_kinds() {
        let mut raw = vec![0x80u8, b'a', 0xFF];
        raw.extend_from_slice(&romacs_store::internal::encode(0x110000).unwrap());
        let mb: romacs_store::Buffer<()> = romacs_store::Buffer::new(&romacs_store::Piece::from_bytes(raw.clone(), true), true);
        let ub: romacs_store::Buffer<()> = romacs_store::Buffer::new(&romacs_store::Piece::octets(&raw), false);
        let mut copier = Copier::new();
        for mut buf in [mb, ub] {
            let mut place = buf.whole();
            let a = romacs_store::AnchorId { origin: 0, serial: 1 };
            let b = romacs_store::AnchorId { origin: 0, serial: 2 };
            buf.apply(romacs_store::Op::Marker { id: a, at: Some((0, romacs_store::Bias::Left)) }, &mut place).unwrap();
            buf.apply(romacs_store::Op::Marker { id: b, at: Some((buf.text().len_bytes(), romacs_store::Bias::Right)) }, &mut place).unwrap();
            let ov_id = romacs_store::AnchorId { origin: 0, serial: 3 };
            buf.apply(
                romacs_store::Op::Overlay {
                    id: ov_id,
                    edit: romacs_store::OverlayEdit::Make { range: 0..buf.text().len_bytes(), front_advance: true, rear_advance: false, owner: 7 },
                },
                &mut place,
            ).unwrap();
            buf.apply(romacs_store::Op::Overlay { id: ov_id, edit: romacs_store::OverlayEdit::Face(Some(romacs_store::props::FaceKey(9))) }, &mut place).unwrap();
            buf.apply(romacs_store::Op::Overlay { id: ov_id, edit: romacs_store::OverlayEdit::Display(Some(romacs_store::props::DisplayKey(11))) }, &mut place).unwrap();
            let copied = buf.copy(&mut copier);
            assert_eq!(copied.text().is_multibyte(), buf.text().is_multibyte());
            assert_eq!(copied.text().internal(0..copied.text().len_bytes()), buf.text().internal(0..buf.text().len_bytes()));
            assert_eq!(copied.markers().resolve(a), Some(0));
            assert_eq!(copied.markers().bias(a), Some(romacs_store::Bias::Left));
            assert_eq!(copied.markers().resolve(b), Some(buf.text().len_bytes()));
            assert_eq!(copied.markers().bias(b), Some(romacs_store::Bias::Right));
            assert_eq!(copied.markers().in_range(0, buf.text().len_bytes()), vec![a, b]);
            assert_eq!(copied.overlays().range(ov_id), Some(0..buf.text().len_bytes()));
            let cov = copied.overlays().get(ov_id).unwrap();
            assert_eq!((cov.front_advance, cov.rear_advance, cov.owner, cov.face, cov.display), (true, false, 7, Some(romacs_store::props::FaceKey(9)), Some(romacs_store::props::DisplayKey(11))));
            let mut partial = Partial::default();
            let stepped = buf.copy_step(&mut partial, &mut copier).unwrap();
            assert_eq!(stepped.text().internal(0..stepped.text().len_bytes()), buf.text().internal(0..buf.text().len_bytes()));
            assert_eq!(stepped.markers().in_range(0, buf.text().len_bytes()), vec![a, b]);
            assert_eq!(stepped.overlays().range(ov_id), Some(0..buf.text().len_bytes()));
        }
    }

    #[test]
    fn store_buffer_copy_preserves_properties() {
        #[derive(Clone, Debug, PartialEq, Eq)]
        struct TestVal(u64);
        impl romacs_store::Value for TestVal {
            fn is_nil(&self) -> bool { self.0 == 0 }
            fn key_list(_: &[romacs_store::Key]) -> Self { Self(0) }
            fn fixnum(n: u64) -> Self { Self(n) }
        }
        impl Schema for TestVal {
            fn walk(&self, _: &mut Walk<'_>) {}
            fn any(&self) -> Option<&dyn Any> { Some(self) }
            fn settle(&mut self, _: &mut Settle) {}
            fn copy(&self, _: &mut Copier) -> Self { Self(self.0) }
        }

        let mut buf: romacs_store::Buffer<TestVal> =
            romacs_store::Buffer::new(&romacs_store::Piece::plain("abcdef"), true);
        let k1 = romacs_store::Key(2);
        let k2 = romacs_store::Key(40);
        assert!(buf.put_props(0..3, &[(k1, TestVal(11), romacs_store::Typed::None)]));
        assert!(buf.put_props(2..6, &[(k2, TestVal(22), romacs_store::Typed::None)]));
        let mut copier = Copier::new();
        let copied = buf.copy(&mut copier);
        assert_eq!(copied.props_at(0).get(k1).map(|p| &p.value), Some(&TestVal(11)));
        assert_eq!(copied.props_at(2).get(k1).map(|p| &p.value), Some(&TestVal(11)));
        assert_eq!(copied.props_at(2).get(k2).map(|p| &p.value), Some(&TestVal(22)));
        assert!(copied.props_at(5).get(k1).is_none());
        assert_eq!(copied.props_at(5).get(k2).map(|p| &p.value), Some(&TestVal(22)));

        let runs_copy = buf.props().copy(&mut copier);
        assert_eq!(runs_copy.len(), 6);
        assert_eq!(runs_copy.at(2).and_then(|(s, _)| s.get(k1)).map(|p| &p.value), Some(&TestVal(11)));
        assert_eq!(runs_copy.at(2).and_then(|(s, _)| s.get(k2)).map(|p| &p.value), Some(&TestVal(22)));
        let empty_runs: romacs_store::Runs<romacs_store::PropSet<TestVal>> = romacs_store::Runs::default();
        assert!(empty_runs.copy(&mut copier).is_empty());

        let k_face = romacs_store::Key(3);
        let many: romacs_store::Runs<romacs_store::PropSet<TestVal>> = romacs_store::Runs::from_runs(
            (0..500u64).map(|i| (
                2,
                romacs_store::PropSet::from_pairs(&[(k_face, TestVal(i % 7 + 1), romacs_store::Typed::None)]),
            )),
        );
        let mut stepped_copier = Copier::new();
        stepped_copier.until(Some(std::time::Instant::now()));
        let mut partial = Partial::default();
        let mut steps = 0usize;
        let stepped = loop {
            steps += 1;
            if let Some(done) = many.copy_step(&mut partial, &mut stepped_copier) {
                break done;
            }
        };
        assert!(steps > 1, "expected multi-step copy for 500 runs, took {steps}");
        assert_eq!((stepped.len(), stepped.count()), (many.len(), many.count()));
        let orig: Vec<_> = many.runs().map(|(l, s)| (l, s.get(k_face).map(|p| p.value.0))).collect();
        let got: Vec<_> = stepped.runs().map(|(l, s)| (l, s.get(k_face).map(|p| p.value.0))).collect();
        assert_eq!(got, orig);
    }

    #[test]
    #[should_panic(expected = "store buffer held unrepresentable internal bytes")]
    fn store_chunks_buffer_rejects_unrepresentable_internal_bytes() {
        let empty: romacs_store::Buffer<()> = romacs_store::Buffer::new(&romacs_store::Piece::default(), true);
        let _ = store_chunks_buffer(vec![vec![0xF8, 0x88, 0x80, 0x80, 0x80]], None, true, &empty);
    }
}

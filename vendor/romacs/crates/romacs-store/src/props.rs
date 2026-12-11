//! Text property sets: GNU's interval plists, with Lisp values as handles
//! and the display subset the core reads as typed data.

use std::fmt::Debug;
use std::sync::Arc;

/// A Lisp value the store holds for its owner: a counted handle, which
/// the owning VM's collector roots while a copy of it lives. The store
/// compares values with `==` (GNU's `eq`) and asks two things of them.
///
/// The store clones a value when it makes a property set (a put copies
/// the set's other values with the new one) and when a `Txn` keeps an op;
/// never for a snapshot, a publish, a path copy or a log trim, which
/// share or drop `Arc`s. Two clones of a buffer that both edit (a
/// transaction and its head) copy the newest log chunk's ops once. Clone and Drop run on whichever thread lets
/// go of a copy (a reader, the rows writer), so they never touch the Lisp
/// heap.
pub trait Value: Clone + PartialEq + Debug + Send + Sync + 'static {
    /// Whether the value is nil.
    fn is_nil(&self) -> bool;
    /// A list of the symbols KEYS (an inherited `front-sticky` or
    /// `rear-nonsticky` value).
    fn key_list(keys: &[Key]) -> Self;
    /// The fixnum N (a hole's token): an immediate, so a writer thread
    /// with no Lisp heap can make it.
    fn fixnum(n: u64) -> Self;
    /// nil: the empty list.
    #[must_use]
    fn nil() -> Self {
        Self::key_list(&[])
    }
}

/// Text-only buffers carry no property values; `()` supplies the unit [`Value`].
impl Value for () {
    fn is_nil(&self) -> bool {
        true
    }

    fn key_list(_keys: &[Key]) -> Self {}

    fn fixnum(_n: u64) -> Self {}
}

/// A symbol, by the owning VM's number for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key(pub u32);

/// Bit representing KEY in a 64-bit property-presence mask.
/// Keys 0..32 have exact, collision-free bits; keys >= 32 hash into bits 32..64.
#[must_use]
pub const fn key_bit(key: Key) -> u64 {
    if key.0 < 32 {
        1u64 << key.0
    } else {
        let h = (key.0.wrapping_mul(0x9E37_79B9) >> 27) & 31;
        1u64 << (32 + h)
    }
}

/// Whether KEY's bit in a 64-bit mask is exact (never collides with another key).
#[must_use]
pub const fn key_is_exact_bit(key: Key) -> bool {
    key.0 < 32
}

/// Union mask for a slice of keys.
#[must_use]
pub fn keys_mask(keys: &[Key]) -> u64 {
    keys.iter().fold(0u64, |m, &k| m | key_bit(k))
}

/// The face a property names, interned by the VM's face-spec table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FaceKey(pub u32);

/// An `invisible` value, interned by the VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InvisibleKey(pub u32);

/// A `display` value, interned by the VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DisplayKey(pub u32);

/// Which properties a `front-sticky` or `rear-nonsticky` value names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sticky {
    /// t: every property.
    All,
    /// A list of property names.
    Keys(Arc<[Key]>),
}

impl Sticky {
    /// GNU's TMEM: whether KEY is named.
    #[must_use]
    pub fn names(&self, key: Key) -> bool {
        match self {
            Sticky::All => true,
            Sticky::Keys(keys) => keys.contains(&key),
        }
    }
}

/// What the core reads of a property's value, set by the VM when the
/// property is (`Typed::None` for anything else).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Typed {
    #[default]
    None,
    Face(FaceKey),
    Invisible(InvisibleKey),
    Display(DisplayKey),
    /// A non-nil `read-only`.
    ReadOnly,
    /// `modification-hooks`, `insert-in-front-hooks`, `insert-behind-hooks`.
    Hooks,
    FrontSticky(Sticky),
    RearNonsticky(Sticky),
    /// A part of a log not read yet (`rows`), by the adapter's token.
    Hole(u64),
}

/// One property.
#[derive(Clone, Debug)]
pub struct Prop<V> {
    pub key: Key,
    pub value: V,
    pub typed: Typed,
}

/// The properties of a run of text, in GNU's plist order (newest first).
#[derive(Clone, Debug)]
pub struct PropSet<V> {
    props: Option<Arc<[Prop<V>]>>,
    mask: u64,
}

impl<V> Default for PropSet<V> {
    fn default() -> Self {
        Self { props: None, mask: 0 }
    }
}

impl<V: Value> crate::runs::DiffMasked for PropSet<V> {
    #[inline]
    fn diff_mask(&self, other: &Self) -> u64 {
        self.diff_mask_excluding(other, 0)
    }

    #[inline]
    fn diff_mask_excluding(&self, other: &Self, already: u64) -> u64 {
        if <Self as crate::runs::Masked>::same_repr(self, other) {
            return 0;
        }
        let mut diff = (self.mask ^ other.mask) & !already;
        let shared = (self.mask & other.mask) & !already;
        if shared == 0 {
            return diff;
        }
        let skip = already | diff;
        for p in self.props() {
            let bit = key_bit(p.key);
            if (skip & bit) != 0 || (diff & bit) != 0 {
                continue;
            }
            if other.get(p.key).is_none_or(|q| q.value != p.value) {
                diff |= bit;
            }
        }
        if (shared >> 32) != 0 {
            for q in other.props() {
                if !key_is_exact_bit(q.key) {
                    let bit = key_bit(q.key);
                    if ((already | diff) & bit) == 0 && self.get(q.key).is_none() {
                        diff |= bit;
                    }
                }
            }
        }
        diff
    }
}

impl<V: Value> crate::runs::Masked for PropSet<V> {
    #[inline]
    fn mask(&self) -> u64 {
        self.mask
    }

    #[inline]
    fn same_repr(&self, other: &Self) -> bool {
        match (&self.props, &other.props) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    #[inline]
    fn same_order(&self, other: &Self) -> bool {
        if self.same_repr(other) {
            return true;
        }
        let (a, b) = (self.props.as_deref().unwrap_or(&[]), other.props.as_deref().unwrap_or(&[]));
        a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.key == y.key && x.value == y.value)
    }
}

impl<V: Value> PartialEq for PropSet<V> {
    /// GNU's `intervals_equal`: the same keys with `eq` values, any order.
    fn eq(&self, other: &Self) -> bool {
        if self.mask != other.mask {
            return false;
        }
        if let (Some(a), Some(b)) = (&self.props, &other.props)
            && Arc::ptr_eq(a, b)
        {
            return true;
        }
        let (a, b) = (self.props(), other.props());
        a.len() == b.len()
            && a.iter()
                .all(|p| other.get(p.key).is_some_and(|q| q.value == p.value))
    }
}

impl<V: Value> PropSet<V> {
    fn of(props: Vec<Prop<V>>) -> Self {
        if props.is_empty() {
            Self::default()
        } else {
            let mask = props.iter().fold(0u64, |m, p| m | key_bit(p.key));
            Self { props: Some(Arc::from(props)), mask }
        }
    }

    /// Build a set from PAIRS in plist order (first occurrence of each key wins
    /// and stays first, matching GNU's `set-text-properties`).
    #[must_use]
    pub fn from_pairs(pairs: &[(Key, V, Typed)]) -> Self {
        if pairs.is_empty() {
            return Self::default();
        }
        let mut props: Vec<Prop<V>> = Vec::with_capacity(pairs.len());
        let mut mask = 0u64;
        for (key, value, typed) in pairs {
            let bit = key_bit(*key);
            if (mask & bit) != 0 && props.iter().any(|p| p.key == *key) {
                continue;
            }
            mask |= bit;
            props.push(Prop { key: *key, value: value.clone(), typed: typed.clone() });
        }
        Self { props: Some(Arc::from(props)), mask }
    }

    /// A set of PROPS, in plist order, whose keys are distinct: one
    /// allocation, nothing compared.
    #[must_use]
    pub fn from_distinct(props: impl IntoIterator<Item = Prop<V>>) -> Self {
        let props: Arc<[Prop<V>]> = props.into_iter().collect();
        debug_assert!(props.iter().enumerate().all(|(i, p)| props[..i].iter().all(|q| q.key != p.key)), "keys repeat");
        if props.is_empty() {
            return Self::default();
        }
        let mask = props.iter().fold(0u64, |m, p| m | key_bit(p.key));
        Self { props: Some(props), mask }
    }

    /// The 64-bit presence mask of keys in this set.
    #[must_use]
    #[inline]
    pub fn mask(&self) -> u64 {
        self.mask
    }

    /// The properties, newest first.
    #[must_use]
    #[inline]
    pub fn props(&self) -> &[Prop<V>] {
        self.props.as_deref().unwrap_or(&[])
    }

    /// Whether there are none.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.props.is_none()
    }

    /// Opaque address of the shared slice (`None` when empty) for deduplicating
    /// GC/handle accounting across runs that share one `PropSet` `Arc`.
    #[must_use]
    #[inline]
    pub fn arc_ptr(&self) -> Option<usize> {
        self.props.as_ref().map(|a| Arc::as_ptr(a) as *const () as usize)
    }

    /// The shared slice's address: runs that share a set share it.
    #[cfg(test)]
    pub(crate) fn shared(&self) -> Option<*const [Prop<V>]> {
        self.props.as_ref().map(Arc::as_ptr)
    }

    /// How many sets share the slice.
    #[cfg(test)]
    pub(crate) fn sharers(&self) -> usize {
        self.props.as_ref().map_or(0, Arc::strong_count)
    }

    /// KEY's property.
    #[must_use]
    #[inline]
    pub fn get(&self, key: Key) -> Option<&Prop<V>> {
        if (self.mask & key_bit(key)) == 0 {
            return None;
        }
        self.props().iter().find(|p| p.key == key)
    }

    /// The set with KEY bound to VALUE: in place when present, else first.
    #[must_use]
    pub fn put(&self, key: Key, value: &V, typed: &Typed) -> Self {
        if let Some(p) = self.get(key)
            && p.value == *value
            && p.typed == *typed
        {
            return self.clone();
        }
        let prop = Prop { key, value: value.clone(), typed: typed.clone() };
        let mask = self.mask | key_bit(key);
        let old = self.props();
        if old.is_empty() {
            return Self { props: Some(Arc::new([prop])), mask };
        }
        if old.len() == 1 {
            let arc: Arc<[Prop<V>]> = if old[0].key == key {
                Arc::new([prop])
            } else {
                Arc::new([prop, old[0].clone()])
            };
            return Self { props: Some(arc), mask };
        }
        let arc: Arc<[Prop<V>]> = if let Some(idx) = old.iter().position(|p| p.key == key) {
            (0..old.len()).map(|i| if i == idx { prop.clone() } else { old[i].clone() }).collect()
        } else {
            (0..=old.len()).map(|i| if i == 0 { prop.clone() } else { old[i - 1].clone() }).collect()
        };
        Self { props: Some(arc), mask }
    }

    /// The set with every `(key, value, typed)` in PAIRS applied in order.
    /// Single cardinality dispatch: 0 -> clone, 1 -> direct small-Arc `put`, many -> one `Vec`.
    #[must_use]
    pub fn put_many(&self, pairs: &[(Key, V, Typed)]) -> Self {
        match pairs {
            [] => self.clone(),
            [(key, value, typed)] => self.put(*key, value, typed),
            _ => {
                if pairs.iter().all(|(k, v, t)| self.get(*k).is_some_and(|p| p.value == *v && p.typed == *t)) {
                    return self.clone();
                }
                let mut props = self.props().to_vec();
                for (key, value, typed) in pairs {
                    if let Some(p) = props.iter_mut().find(|p| p.key == *key) {
                        p.value = value.clone();
                        p.typed = typed.clone();
                    } else {
                        props.insert(0, Prop { key: *key, value: value.clone(), typed: typed.clone() });
                    }
                }
                Self::of(props)
            }
        }
    }

    /// The set without KEYS.
    #[must_use]
    pub fn without(&self, keys: &[Key]) -> Self {
        if self.is_empty() || (self.mask & keys_mask(keys)) == 0 {
            return self.clone();
        }
        let kept: Vec<Prop<V>> = self
            .props()
            .iter()
            .filter(|p| !keys.contains(&p.key))
            .cloned()
            .collect();
        if kept.len() == self.props().len() {
            return self.clone();
        }
        Self::of(kept)
    }

    /// The first property whose typed value F picks.
    pub fn find_typed<T>(&self, f: impl Fn(&Typed) -> Option<T>) -> Option<T> {
        self.props().iter().find_map(|p| f(&p.typed))
    }

    /// The face the set names.
    #[must_use]
    pub fn face(&self) -> Option<FaceKey> {
        self.find_typed(|t| {
            if let Typed::Face(f) = t {
                Some(*f)
            } else {
                None
            }
        })
    }

    /// The `invisible` value the set holds.
    #[must_use]
    pub fn invisible(&self) -> Option<InvisibleKey> {
        self.find_typed(|t| {
            if let Typed::Invisible(i) = t {
                Some(*i)
            } else {
                None
            }
        })
    }

    /// The `display` value the set holds.
    #[must_use]
    pub fn display(&self) -> Option<DisplayKey> {
        self.find_typed(|t| {
            if let Typed::Display(d) = t {
                Some(*d)
            } else {
                None
            }
        })
    }

    /// Whether the text is read-only or hooked: the core sends a key there
    /// to Lisp (design section 3).
    #[must_use]
    pub fn guarded(&self) -> bool {
        self.props()
            .iter()
            .any(|p| matches!(p.typed, Typed::ReadOnly | Typed::Hooks))
    }

    /// The set's own `front-sticky` (FRONT) or `rear-nonsticky` property.
    fn stickiness(&self, front: bool) -> Option<(Key, &Sticky)> {
        self.props().iter().find_map(|p| match (&p.typed, front) {
            (Typed::FrontSticky(s), true) | (Typed::RearNonsticky(s), false) => Some((p.key, s)),
            _ => None,
        })
    }

    fn sticky_meta(&self, key: Key) -> bool {
        self.get(key)
            .is_some_and(|p| matches!(p.typed, Typed::FrontSticky(_) | Typed::RearNonsticky(_)))
    }
}

/// `text-property-default-nonsticky` lowered: (key, nonsticky).
pub type DefaultNonsticky = [(Key, bool)];

/// What the VM supplies for `insert-and-inherit`.
pub struct Inherit<'a, V> {
    /// The keys of `front-sticky` and `rear-nonsticky`: the merged lists go
    /// under them.
    pub front_sticky: Key,
    pub rear_nonsticky: Key,
    /// `text-property-default-nonsticky`, lowered.
    pub defaults: &'a DefaultNonsticky,
    /// A set's `front-sticky` (true) or `rear-nonsticky` (false) through its
    /// `category`, asked only when the set has no such property of its own
    /// (an explicit nil is `Sticky::Keys([])`, and shadows the category).
    /// GNU reads the category's plist at insert time, so the VM answers then.
    pub category: &'a dyn Fn(&PropSet<V>, bool) -> Option<Sticky>,
}

fn no_category<V>(_: &PropSet<V>, _: bool) -> Option<Sticky> {
    None
}

impl<V: Value> Inherit<'_, V> {
    /// No defaults and no categories, the stickiness keys FRONT and REAR.
    #[must_use]
    pub fn plain(front_sticky: Key, rear_nonsticky: Key) -> Self {
        Inherit {
            front_sticky,
            rear_nonsticky,
            defaults: &[],
            category: &no_category::<V>,
        }
    }

    fn stickiness(&self, set: &PropSet<V>, front: bool) -> Option<Sticky> {
        match set.stickiness(front) {
            Some((_, s)) => Some(s.clone()),
            None => (self.category)(set, front),
        }
    }
}

fn tmem(set: Option<&Sticky>, key: Key) -> bool {
    set.is_some_and(|s| s.names(key))
}

fn default_of(defaults: &DefaultNonsticky, key: Key) -> Option<bool> {
    defaults
        .iter()
        .find(|(k, _)| *k == key)
        .map(|&(_, nonsticky)| nonsticky)
}

/// What an inserted character inherits between LEFT and RIGHT (GNU's
/// `merge_properties_sticky`, intervals.c), for `insert-and-inherit`.
#[must_use]
pub fn inherit<V: Value>(left: &PropSet<V>, right: &PropSet<V>, how: &Inherit<V>) -> PropSet<V> {
    let mut merge = Merge {
        left,
        right,
        how,
        lfront: how.stickiness(left, true),
        lrear: how.stickiness(left, false),
        rfront: how.stickiness(right, true),
        rrear: how.stickiness(right, false),
        props: Vec::new(),
        front: Vec::new(),
        rear: Vec::new(),
    };
    merge.right_side();
    merge.left_side();
    merge.finish()
}

struct Merge<'a, V> {
    left: &'a PropSet<V>,
    right: &'a PropSet<V>,
    how: &'a Inherit<'a, V>,
    lfront: Option<Sticky>,
    lrear: Option<Sticky>,
    rfront: Option<Sticky>,
    rrear: Option<Sticky>,
    props: Vec<Prop<V>>,
    front: Vec<Key>,
    rear: Vec<Key>,
}

impl<V: Value> Merge<'_, V> {
    fn right_side(&mut self) {
        for p in self.right.props() {
            if self.right.sticky_meta(p.key) {
                continue;
            }
            let l = self.left.get(p.key);
            let default = default_of(self.how.defaults, p.key);
            let mut use_left =
                l.is_some() && !(tmem(self.lrear.as_ref(), p.key) || default == Some(true));
            let mut use_right = tmem(self.rfront.as_ref(), p.key) || default == Some(false);
            if use_left && use_right {
                if l.is_some_and(|l| l.value.is_nil()) {
                    use_left = false;
                } else if p.value.is_nil() {
                    use_right = false;
                }
            }
            if let (true, Some(l)) = (use_left, l) {
                self.take(l, true);
            } else if use_right {
                self.take(p, false);
            }
        }
    }

    /// Takes P from the LEFT side or the right, with that side's stickiness.
    fn take(&mut self, p: &Prop<V>, left: bool) {
        let (front, rear) = if left {
            (&self.lfront, &self.lrear)
        } else {
            (&self.rfront, &self.rrear)
        };
        let (front, rear) = (tmem(front.as_ref(), p.key), tmem(rear.as_ref(), p.key));
        self.props.push(p.clone());
        if front {
            self.front.push(p.key);
        }
        if rear {
            self.rear.push(p.key);
        }
    }

    fn left_side(&mut self) {
        for p in self.left.props() {
            if self.left.sticky_meta(p.key) || self.right.get(p.key).is_some() {
                continue;
            }
            let default = default_of(self.how.defaults, p.key);
            if !(tmem(self.lrear.as_ref(), p.key) || default == Some(true)) {
                self.props.push(p.clone());
                if tmem(self.lfront.as_ref(), p.key) {
                    self.front.push(p.key);
                }
            } else if tmem(self.rfront.as_ref(), p.key) || default == Some(false) {
                self.front.push(p.key);
                if tmem(self.rrear.as_ref(), p.key) {
                    self.rear.push(p.key);
                }
            }
        }
    }

    /// GNU's tail: `rear-nonsticky` when its list is not empty, then
    /// `front-sticky` the same unless a `category` already makes every
    /// property front-sticky.
    fn finish(mut self) -> PropSet<V> {
        let props = PropSet::of(std::mem::take(&mut self.props));
        let props = self.sticky(props, false, self.how.rear_nonsticky);
        if (self.how.category)(&props, true) == Some(Sticky::All) {
            return props;
        }
        self.sticky(props, true, self.how.front_sticky)
    }

    fn sticky(&self, props: PropSet<V>, front: bool, key: Key) -> PropSet<V> {
        let keys = if front { &self.front } else { &self.rear };
        if keys.is_empty() {
            return props;
        }
        let sticky = Sticky::Keys(Arc::from(keys.as_slice()));
        let typed = if front {
            Typed::FrontSticky(sticky)
        } else {
            Typed::RearNonsticky(sticky)
        };
        props.put(key, &V::key_list(keys), &typed)
    }
}

/// Classify a subtree summary when searching for bytes where KEY fails PRED.
fn classify_key_unlike<V: Value>(
    s: &crate::runs::RunSummary<PropSet<V>>,
    key: Key,
    bit: u64,
    absent_ok: bool,
    pred: &impl Fn(Option<&Prop<V>>) -> bool,
) -> crate::tree::SubtreeDecision {
    use crate::tree::SubtreeDecision::{AllMatch, Descend, Skip};
    if (s.mask & bit) == 0 {
        if absent_ok { Skip } else { AllMatch }
    } else if (s.changed_mask & bit) == 0 {
        if pred(s.first.get(key)) { Skip } else { AllMatch }
    } else {
        Descend
    }
}

impl<V: Value> crate::runs::Runs<PropSet<V>> {
    #[must_use] #[inline] pub fn props_is_empty(&self) -> bool { self.summary_mask() == 0 }

    /// Whether any byte carries KEY. O(1) for `key.0 < 32` or absent; O(log r) otherwise.
    #[must_use] #[inline]
    pub fn has_prop_key(&self, key: Key) -> bool {
        let bit = key_bit(key);
        (self.summary_mask() & bit) != 0
            && (key_is_exact_bit(key) || self.find_first_in(0..self.len(), bit, |s| s.get(key).is_some()).is_some())
    }

    /// Directional monoid search: first (`Forward`) or end-of-last (`Backward`) byte
    /// in RANGE where KEY does not satisfy PRED, returning `(hit, node_visits)`.
    #[must_use]
    pub fn prop_unlike_by_counted(
        &self,
        dir: crate::runs::Dir,
        range: std::ops::Range<usize>,
        key: Key,
        pred: impl Fn(Option<&Prop<V>>) -> bool,
    ) -> (Option<usize>, usize) {
        let end = range.end.min(self.len());
        if range.start >= end { return (None, 0); }
        let (bit, absent_ok) = (key_bit(key), pred(None));
        if let Some(root) = self.root_summary() {
            match classify_key_unlike(root, key, bit, absent_ok, &pred) {
                crate::tree::SubtreeDecision::Skip => return (None, 0),
                crate::tree::SubtreeDecision::AllMatch => {
                    return (Some(if dir == crate::runs::Dir::Forward { range.start } else { end }), 0);
                }
                crate::tree::SubtreeDecision::Descend => {}
            }
        }
        let mut search = range.start..end;
        if dir == crate::runs::Dir::Forward
            && let Some((set, run)) = self.at(search.start)
        {
            if !pred(set.get(key)) { return (Some(search.start), 1); }
            if run.end >= search.end { return (None, 1); }
            search.start = run.end;
        }
        self.find_byte_counted(dir, search, |s| classify_key_unlike(s, key, bit, absent_ok, &pred), |set| !pred(set.get(key)))
    }

    #[must_use]
    pub fn prop_unlike_by(&self, dir: crate::runs::Dir, range: std::ops::Range<usize>, key: Key, pred: impl Fn(Option<&Prop<V>>) -> bool) -> Option<usize> {
        self.prop_unlike_by_counted(dir, range, key, pred).0
    }

    /// Directional single-key change query (`Forward` or `Backward`), comparing values with SAME.
    #[must_use]
    pub fn single_prop_change_by_counted(
        &self,
        dir: crate::runs::Dir,
        at: usize,
        limit: usize,
        key: Key,
        same: impl Fn(Option<&Prop<V>>, Option<&Prop<V>>) -> bool,
    ) -> (usize, usize) {
        let bit = key_bit(key);
        let empty = if dir == crate::runs::Dir::Forward { at >= limit } else { at <= limit };
        if empty || (self.summary_mask() & bit) == 0 || (self.summary_changed_mask() & bit) == 0 {
            return (limit, 0);
        }
        match dir {
            crate::runs::Dir::Forward => {
                let Some(((s0, r0), next)) = self.at_with_next(at) else { return (limit, 0) };
                if r0.end >= limit { return (limit, 0); }
                let want = s0.get(key);
                let Some((s1, r1)) = next else { return (limit, 0) };
                if !same(want, s1.get(key)) { return (r1.start, 0); }
                if r1.end >= limit { return (limit, 0); }
                let (hit, visits) = self.prop_unlike_by_counted(dir, r1.end..limit, key, |p| same(want, p));
                (hit.unwrap_or(limit), visits)
            }
            crate::runs::Dir::Backward => {
                let Some((s0, r0)) = self.at(at - 1) else { return (limit, 0) };
                if r0.start <= limit { return (limit, 0); }
                let want = s0.get(key);
                let (hit, visits) = self.prop_unlike_by_counted(dir, limit..r0.start, key, |p| same(want, p));
                (hit.unwrap_or(limit), visits)
            }
        }
    }

    /// Single-key change query comparing raw `Option<&V>` equality, returning `(byte, visits)`.
    #[must_use]
    pub fn single_prop_change(&self, dir: crate::runs::Dir, at: usize, limit: usize, key: Key) -> (usize, usize) {
        self.single_prop_change_by_counted(dir, at, limit, key, |a, b| a.map(|x| &x.value) == b.map(|x| &x.value))
    }

    /// Put all PAIRS over RANGE in one pass, returning whether any run changed.
    pub fn put_props(&mut self, range: std::ops::Range<usize>, pairs: &[(Key, V, Typed)]) -> bool {
        !pairs.is_empty() && self.map_changed(range, |_, set| set.put_many(pairs))
    }

    /// Remove KEYS over RANGE, returning whether any run changed.
    pub fn remove_props(&mut self, range: std::ops::Range<usize>, keys: &[Key]) -> bool {
        let mask = keys_mask(keys);
        !range.is_empty() && mask != 0 && (self.summary_mask() & mask) != 0 && self.map_changed(range, |_, set| set.without(keys))
    }

    /// Replace RANGE with a uniform property SET, returning whether anything changed.
    pub fn set_prop_set(&mut self, range: std::ops::Range<usize>, set: PropSet<V>) -> bool {
        if range.is_empty() || self.at(range.start).is_some_and(|(cur, r)| r.end >= range.end && *cur == set) {
            return false;
        }
        let len = range.len();
        self.splice(range, Self::new(len, set));
        true
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A test value: nil, a symbol-like number, or a list of keys.
    #[derive(Clone, Debug, PartialEq)]
    pub(crate) enum V {
        Nil,
        N(u32),
        List(Vec<Key>),
    }

    impl Value for V {
        fn is_nil(&self) -> bool {
            *self == V::Nil
        }
        fn key_list(keys: &[Key]) -> Self {
            V::List(keys.to_vec())
        }
        fn fixnum(n: u64) -> Self {
            V::N(u32::try_from(n).unwrap_or(u32::MAX))
        }
    }

    const FACE: Key = Key(1);
    const MOUSE: Key = Key(2);
    const FRONT: Key = Key(10);
    const REAR: Key = Key(11);

    fn set(props: &[(Key, V, Typed)]) -> PropSet<V> {
        props
            .iter()
            .rev()
            .fold(PropSet::default(), |s, (k, v, t)| s.put(*k, v, t))
    }

    #[test]
    fn rear_sticky_by_default_and_front_sticky_by_request() {
        let left = set(&[(FACE, V::N(1), Typed::Face(FaceKey(1)))]);
        let right = set(&[(MOUSE, V::N(2), Typed::None)]);
        let got = inherit(&left, &right, &Inherit::plain(FRONT, REAR));
        assert_eq!(got, set(&[(FACE, V::N(1), Typed::None)]));
        let front = Typed::FrontSticky(Sticky::Keys(Arc::from([MOUSE])));
        let right = set(&[
            (MOUSE, V::N(2), Typed::None),
            (FRONT, V::List(vec![MOUSE]), front),
        ]);
        let got = inherit(&left, &right, &Inherit::plain(FRONT, REAR));
        assert_eq!(got.get(MOUSE).map(|p| p.value.clone()), Some(V::N(2)));
        assert_eq!(
            got.get(FRONT).map(|p| p.value.clone()),
            Some(V::List(vec![MOUSE]))
        );
    }

    #[test]
    fn rear_nonsticky_and_the_default_alist() {
        let rear = Typed::RearNonsticky(Sticky::All);
        let left = set(&[(FACE, V::N(1), Typed::None), (REAR, V::N(99), rear)]);
        assert!(inherit(&left, &PropSet::default(), &Inherit::plain(FRONT, REAR)).is_empty());
        let left = set(&[(FACE, V::N(1), Typed::None)]);
        assert!(
            inherit(
                &left,
                &PropSet::default(),
                &Inherit {
                    defaults: &[(FACE, true)],
                    ..Inherit::plain(FRONT, REAR)
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn category_stickiness_is_written_out_unless_the_category_has_t() {
        // GNU's tail: the merged lists go under front-sticky and
        // rear-nonsticky even when only a category supplied them, but
        // front-sticky is left out when the category's is t.
        const CAT: Key = Key(20);
        let right = set(&[(MOUSE, V::N(2), Typed::None), (CAT, V::N(1), Typed::None)]);
        let named = |s: &PropSet<V>, front: bool| {
            (front && s.get(CAT).is_some()).then(|| Sticky::Keys(Arc::from([MOUSE, CAT])))
        };
        let how = Inherit {
            category: &named,
            ..Inherit::plain(FRONT, REAR)
        };
        let got = inherit(&PropSet::default(), &right, &how);
        assert_eq!(
            got.get(FRONT).map(|p| p.value.clone()),
            Some(V::List(vec![MOUSE, CAT]))
        );
        let all =
            |s: &PropSet<V>, front: bool| (front && s.get(CAT).is_some()).then_some(Sticky::All);
        let how = Inherit {
            category: &all,
            ..Inherit::plain(FRONT, REAR)
        };
        let got = inherit(&PropSet::default(), &right, &how);
        assert_eq!(
            (got.get(MOUSE).is_some(), got.get(FRONT).is_none()),
            (true, true)
        );
    }

    #[test]
    fn an_explicit_nil_rear_nonsticky_shadows_the_category() {
        let nil = Typed::RearNonsticky(Sticky::Keys(Arc::from([])));
        let left = set(&[(FACE, V::N(1), Typed::None), (REAR, V::Nil, nil)]);
        let every = |_: &PropSet<V>, front: bool| (!front).then_some(Sticky::All);
        let how = Inherit {
            category: &every,
            ..Inherit::plain(FRONT, REAR)
        };
        assert!(
            inherit(&left, &PropSet::default(), &how)
                .get(FACE)
                .is_some()
        );
    }

    #[test]
    fn equality_ignores_order_and_compares_values() {
        let a = set(&[(FACE, V::N(1), Typed::None), (MOUSE, V::N(2), Typed::None)]);
        let b = set(&[(MOUSE, V::N(2), Typed::None), (FACE, V::N(1), Typed::None)]);
        assert_eq!(a, b);
        assert_ne!(a, a.put(FACE, &V::N(3), &Typed::None));
        assert_eq!(a.put(FACE, &V::N(3), &Typed::None).props()[0].key, FACE);
    }
}

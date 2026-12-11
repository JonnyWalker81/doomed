//! Copies that share no allocation with what they copy (`Schema::copy`):
//! what a session image is made of (romacs-vm's `world::save`).
//!
//! A copy is deep. Every allocation a value owns is made again, in the
//! allocator of the thread that copies, and a value shared through an `Rc`
//! or `Arc` is copied once, the first time the copy meets it, and shared
//! again by every later owner in the copy: the source's counts are never
//! touched, so the source is read and never written. A weak pointer shares
//! the copy of the value it points to when the copy holds that value, and
//! dangles otherwise. A value no copy can carry (a handle of a foreign
//! library) is the type's to disarm (`Disarm`).
//!
//! A copy may be made in steps (`Schema::copy_step`): a struct resumes at
//! the field it stopped in, a sequence or map at the element, so a step
//! ends once the copier's clock says its time is spent (`Copier::tick`).
//! Between two steps the source must not change: the caller abandons the
//! copy when it might have.
use rustc_hash::FxHashMap;
use std::any::Any;

/// One copy in progress: the shared allocations copied so far, and when
/// the step under way ends.
#[derive(Default)]
pub struct Copier {
    /// By the source allocation's address, a weak pointer to its copy.
    shared: FxHashMap<usize, Box<dyn Any>>,
    /// The copies a weak pointer met first, kept until the copy ends, so a
    /// strong owner met later shares them.
    kept: Vec<Box<dyn Any>>,
    /// Elements copied since the clock was last asked.
    ticks: u32,
    /// When this step's time is spent: never, without one.
    deadline: Option<std::time::Instant>,
}

/// What a copy cannot get past: a value of another type where it put one,
/// a cycle of shared pointers, a cell another borrow holds. A panic, which
/// the pass that copies catches, and abandons (romacs-vm's `world::save`).
#[cold]
pub(crate) fn broken(what: &str) -> ! {
    panic!("copy: {what}")
}

/// The T BOXED holds, as the copy put it there.
pub fn unbox<T: 'static>(boxed: Box<dyn Any>) -> T {
    match boxed.downcast::<T>() {
        Ok(value) => *value,
        Err(_) => broken("a value of another type"),
    }
}

/// The T ENTRY holds, as the copy put it there.
fn entry<T: 'static>(entry: &dyn Any) -> &T {
    entry.downcast_ref::<T>().unwrap_or_else(|| broken("one type at one address"))
}

/// Elements copied between two looks at the clock.
const TICKS: u32 = 8;

impl Copier {
    /// A copier whose steps take as long as they need (`until`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A copier with room for SHARED shared allocations, so the copy does
    /// not stop to grow its table of them.
    #[must_use]
    pub fn with_room(shared: usize) -> Self {
        Self { shared: FxHashMap::with_capacity_and_hasher(shared, rustc_hash::FxBuildHasher), ..Self::default() }
    }

    /// The step under way ends at DEADLINE: never, with none.
    pub fn until(&mut self, deadline: Option<std::time::Instant>) {
        self.deadline = deadline;
    }

    /// One more element copied: whether the step's time is spent, asked of
    /// the clock every `TICKS` elements.
    pub fn tick(&mut self) -> bool {
        self.ticks += 1;
        if self.ticks < TICKS {
            return false;
        }
        self.spent()
    }

    /// Whether the step's time is spent, asked now.
    pub fn spent(&mut self) -> bool {
        self.ticks = 0;
        self.deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline)
    }

    /// The shared allocations copied.
    #[must_use]
    pub fn shared_count(&self) -> usize {
        self.shared.len()
    }

    /// The copy of the `Rc` at ADDRESS, made by MAKE the first time: MAKE
    /// gets a weak pointer to the copy it is making, which a weak pointer
    /// met meanwhile shares.
    pub fn rc<T: ?Sized + 'static>(&mut self, address: usize, make: impl FnOnce(&mut Self) -> std::rc::Rc<T>) -> std::rc::Rc<T> {
        if let Some(copy) = self.rc_made(address) {
            return copy;
        }
        let copy = make(self);
        self.rc_keep(address, copy)
    }

    /// The copy of the `Rc` at ADDRESS, once one is made.
    pub fn rc_made<T: ?Sized + 'static>(&self, address: usize) -> Option<std::rc::Rc<T>> {
        let weak = entry::<std::rc::Weak<T>>(self.shared.get(&address)?.as_ref());
        // Only a value being made has no strong copy yet: a cycle of
        // strong pointers, which no copy can make.
        Some(weak.upgrade().unwrap_or_else(|| broken("a cycle of shared pointers")))
    }

    /// COPY as the copy of the `Rc` at ADDRESS: or the one a weak pointer
    /// made meanwhile, which the copy shares already.
    pub fn rc_keep<T: ?Sized + 'static>(&mut self, address: usize, copy: std::rc::Rc<T>) -> std::rc::Rc<T> {
        if let Some(made) = self.rc_made(address) {
            return made;
        }
        self.shared.insert(address, Box::new(std::rc::Rc::downgrade(&copy)));
        copy
    }

    /// As `rc`, for an `Arc`.
    pub fn arc<T: ?Sized + 'static>(&mut self, address: usize, make: impl FnOnce(&mut Self) -> std::sync::Arc<T>) -> std::sync::Arc<T> {
        if let Some(copy) = self.arc_made(address) {
            return copy;
        }
        let copy = make(self);
        self.arc_keep(address, copy)
    }

    /// As `rc_made`, for an `Arc`.
    pub fn arc_made<T: ?Sized + 'static>(&self, address: usize) -> Option<std::sync::Arc<T>> {
        let weak = entry::<std::sync::Weak<T>>(self.shared.get(&address)?.as_ref());
        Some(weak.upgrade().unwrap_or_else(|| broken("a cycle of shared pointers")))
    }

    /// As `rc_keep`, for an `Arc`.
    pub fn arc_keep<T: ?Sized + 'static>(&mut self, address: usize, copy: std::sync::Arc<T>) -> std::sync::Arc<T> {
        if let Some(made) = self.arc_made(address) {
            return made;
        }
        self.shared.insert(address, Box::new(std::sync::Arc::downgrade(&copy)));
        copy
    }

    /// The copy, made once by MAKE, of the leaked value at ADDRESS that
    /// values of the source share by reference: a value the copy leaks too.
    pub fn leaked<T: 'static>(&mut self, address: usize, make: impl FnOnce(&mut Self) -> &'static T) -> &'static T {
        if let Some(copy) = self.shared.get(&address) {
            return entry::<&'static T>(copy.as_ref());
        }
        let copy = make(self);
        self.shared.insert(address, Box::new(copy));
        copy
    }

    /// The weak pointer, for the copy, to the `Rc` at ADDRESS, made through
    /// MAKE, as `rc`, when it lives and no copy of it was made yet.
    pub fn rc_weak<T: ?Sized + 'static>(&mut self, address: usize, live: bool,
                                        make: impl FnOnce(&mut Self) -> std::rc::Rc<T>) -> Option<std::rc::Weak<T>> {
        if let Some(weak) = self.shared.get(&address) {
            return Some(entry::<std::rc::Weak<T>>(weak.as_ref()).clone());
        }
        if !live {
            return None;
        }
        let copy = self.rc(address, make);
        let weak = std::rc::Rc::downgrade(&copy);
        self.kept.push(Box::new(copy));
        Some(weak)
    }

    /// As `rc_weak`, for an `Arc`.
    pub fn arc_weak<T: ?Sized + 'static>(&mut self, address: usize, live: bool,
                                         make: impl FnOnce(&mut Self) -> std::sync::Arc<T>) -> Option<std::sync::Weak<T>> {
        if let Some(weak) = self.shared.get(&address) {
            return Some(entry::<std::sync::Weak<T>>(weak.as_ref()).clone());
        }
        if !live {
            return None;
        }
        let copy = self.arc(address, make);
        let weak = std::sync::Arc::downgrade(&copy);
        self.kept.push(Box::new(copy));
        Some(weak)
    }
}

/// Where a copy made in steps stopped (`Schema::copy_step`): the field or
/// element to copy next, the fields copied so far, the part of the value
/// made so far, and where the field being copied stopped.
#[derive(Default)]
pub struct Partial {
    /// The field or element to copy next.
    pub at: usize,
    /// A struct's fields copied so far, in order.
    pub fields: Vec<Box<dyn Any>>,
    /// A sequence or map made so far.
    pub made: Option<Box<dyn Any>>,
    /// Where the field being copied stopped.
    inner: Option<Box<Partial>>,
}

impl Partial {
    /// Where the field being copied stopped: a fresh one for a field begun.
    pub fn inner(&mut self) -> &mut Partial {
        self.inner.get_or_insert_with(Box::default)
    }

    /// A struct's field is copied as VALUE: the next field is due.
    pub fn field<T: 'static>(&mut self, value: T) {
        self.fields.push(Box::new(value));
        self.inner = None;
        self.at += 1;
    }

    /// An element is copied: the next one is due, its partial reused.
    pub fn next(&mut self) {
        self.at += 1;
        if let Some(inner) = &mut self.inner {
            inner.clear();
        }
    }

    /// Where nothing was copied yet, keeping what is allocated.
    fn clear(&mut self) {
        self.at = 0;
        self.fields.clear();
        self.made = None;
        self.inner = None;
    }

    /// The fields copied, in order, to assemble the struct.
    pub fn take_fields(&mut self) -> std::vec::IntoIter<Box<dyn Any>> {
        std::mem::take(&mut self.fields).into_iter()
    }
}

/// The next field from FIELDS, the copy of a field of type T.
pub fn next_field<T: 'static>(fields: &mut std::vec::IntoIter<Box<dyn Any>>) -> T {
    unbox(fields.next().unwrap_or_else(|| broken("a field not copied")))
}

/// A fresh field's copy (`#[snapshot(fresh)]`): its type's default, made
/// once and settled (`Settle`) so no empty table in it points at the
/// executable, and moved into the copy. Never copied, so it leaves no
/// allocation behind in the save arena, and never dropped, so no drop
/// reaches the process from there (romacs-vm's `ArenaSettle` queues work
/// on a pool). A default holding an empty table out of reach is no copy.
#[must_use]
pub fn fresh<T: crate::Schema + Default>() -> T {
    let mut made = T::default();
    let mut settle = crate::Settle::default();
    made.settle(&mut settle);
    if !settle.unsettled().is_empty() {
        broken("a fresh default holds an empty table out of reach");
    }
    made
}

/// What a type whose at-rest variants (`#[snapshot(at_rest)]`) hold
/// resources of this process makes of such a variant in a copy: an inert
/// value of its own, which holds none.
pub trait Disarm: Sized {
    /// This value, an at-rest variant, made inert.
    fn disarmed(&self, c: &mut Copier) -> Self;
}

/// What a pointer copies its pointee into: a new allocation of the same
/// kind, for sized and unsized values alike.
pub trait Pointee {
    /// A copy in a new box.
    fn copy_box(&self, c: &mut Copier) -> Box<Self>;
    /// A copy in a new box, in steps (`Schema::copy_step`).
    fn copy_box_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Box<Self>>;
    /// A copy in a new `Rc`, made through `Copier::rc` at ADDRESS.
    fn copy_rc(&self, address: usize, c: &mut Copier) -> std::rc::Rc<Self>;
    /// A copy in a new `Arc`, made through `Copier::arc` at ADDRESS.
    fn copy_arc(&self, address: usize, c: &mut Copier) -> std::sync::Arc<Self>;
    /// As `copy_rc`, in steps.
    fn copy_rc_step(&self, address: usize, p: &mut Partial, c: &mut Copier) -> Option<std::rc::Rc<Self>>;
    /// As `copy_arc`, in steps.
    fn copy_arc_step(&self, address: usize, p: &mut Partial, c: &mut Copier) -> Option<std::sync::Arc<Self>>;
    /// Weigh the pointee (`Schema::weigh`).
    fn weigh_pointee(&self, budget: &mut usize);
}

impl<T: crate::Schema> Pointee for T {
    fn copy_box(&self, c: &mut Copier) -> Box<Self> {
        Box::new(self.copy(c))
    }
    fn copy_box_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Box<Self>> {
        self.copy_step(p, c).map(Box::new)
    }
    fn copy_rc(&self, address: usize, c: &mut Copier) -> std::rc::Rc<Self> {
        // Made cyclic, so a weak pointer to it met while it is copied shares it.
        c.rc(address, |c| std::rc::Rc::new_cyclic(|weak| {
            c.shared.insert(address, Box::new(weak.clone()));
            self.copy(c)
        }))
    }
    fn copy_arc(&self, address: usize, c: &mut Copier) -> std::sync::Arc<Self> {
        c.arc(address, |c| std::sync::Arc::new_cyclic(|weak| {
            c.shared.insert(address, Box::new(weak.clone()));
            self.copy(c)
        }))
    }
    // Made in steps, and shared once made: a weak pointer to it met
    // meanwhile makes it whole (`Copier::rc_weak`), and that one is kept.
    fn copy_rc_step(&self, address: usize, p: &mut Partial, c: &mut Copier) -> Option<std::rc::Rc<Self>> {
        if let Some(made) = c.rc_made(address) {
            return Some(made);
        }
        let copy = self.copy_step(p, c)?;
        Some(c.rc_keep(address, std::rc::Rc::new(copy)))
    }
    fn copy_arc_step(&self, address: usize, p: &mut Partial, c: &mut Copier) -> Option<std::sync::Arc<Self>> {
        if let Some(made) = c.arc_made(address) {
            return Some(made);
        }
        let copy = self.copy_step(p, c)?;
        Some(c.arc_keep(address, std::sync::Arc::new(copy)))
    }
    fn weigh_pointee(&self, budget: &mut usize) {
        self.weigh(budget);
    }
}

impl<T: crate::Schema> Pointee for [T] {
    fn copy_box(&self, c: &mut Copier) -> Box<Self> {
        self.iter().map(|item| item.copy(c)).collect()
    }
    fn copy_box_step(&self, p: &mut Partial, c: &mut Copier) -> Option<Box<Self>> {
        crate::schema::copy_elements(self.len(), |at| &self[at], p, c, || Vec::with_capacity(self.len()), Vec::push)
            .map(Vec::into_boxed_slice)
    }
    fn copy_rc_step(&self, address: usize, _: &mut Partial, c: &mut Copier) -> Option<std::rc::Rc<Self>> {
        Some(self.copy_rc(address, c))
    }
    fn copy_arc_step(&self, address: usize, _: &mut Partial, c: &mut Copier) -> Option<std::sync::Arc<Self>> {
        Some(self.copy_arc(address, c))
    }
    fn weigh_pointee(&self, budget: &mut usize) {
        crate::schema::weigh_elements(self.len(), self.iter(), budget);
    }
    fn copy_rc(&self, address: usize, c: &mut Copier) -> std::rc::Rc<Self> {
        c.rc(address, |c| self.iter().map(|item| item.copy(c)).collect())
    }
    fn copy_arc(&self, address: usize, c: &mut Copier) -> std::sync::Arc<Self> {
        c.arc(address, |c| self.iter().map(|item| item.copy(c)).collect())
    }
}

/// Unsized text: its bytes copied.
macro_rules! text_pointee {
    ($($t:ty),* $(,)?) => {
        $(
            impl Pointee for $t {
                fn copy_box(&self, _: &mut Copier) -> Box<Self> {
                    Box::from(self)
                }
                fn copy_box_step(&self, _: &mut Partial, c: &mut Copier) -> Option<Box<Self>> {
                    Some(self.copy_box(c))
                }
                fn copy_rc_step(&self, address: usize, _: &mut Partial, c: &mut Copier) -> Option<std::rc::Rc<Self>> {
                    Some(self.copy_rc(address, c))
                }
                fn copy_arc_step(&self, address: usize, _: &mut Partial, c: &mut Copier) -> Option<std::sync::Arc<Self>> {
                    Some(self.copy_arc(address, c))
                }
                // A chunk of 64 bytes an element, as a rope's.
                fn weigh_pointee(&self, budget: &mut usize) {
                    *budget = budget.saturating_sub(size_of_val(self) / 64);
                }
                fn copy_rc(&self, address: usize, c: &mut Copier) -> std::rc::Rc<Self> {
                    c.rc(address, |_| std::rc::Rc::from(self))
                }
                fn copy_arc(&self, address: usize, c: &mut Copier) -> std::sync::Arc<Self> {
                    c.arc(address, |_| std::sync::Arc::from(self))
                }
            }
        )*
    };
}
text_pointee!(str, std::path::Path, std::ffi::OsStr);

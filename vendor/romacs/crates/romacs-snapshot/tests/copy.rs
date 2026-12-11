//! Copies (`Schema::copy`): a copy holds what its source holds, shares no
//! allocation with it, shares within itself what the source shares, and
//! is the same whole or made in steps.
use romacs_snapshot::{Copier, Disarm, EMPTY_HASH_TABLE, Notes, Partial, Schema, Walk};
use serde_json::Value as Json;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

#[derive(romacs_snapshot::Snapshot, PartialEq, Debug)]
pub struct Point(u32, u64);

#[derive(romacs_snapshot::Snapshot)]
pub enum Shape {
    Dot,
    Line(Point),
    Many(Vec<Shape>),
    /// A resource of the process, which a copy disarms.
    #[snapshot(at_rest)]
    Handle(u64),
}

impl Disarm for Shape {
    fn disarmed(&self, _: &mut Copier) -> Self {
        Shape::Dot
    }
}

/// Fixed up as a copy: its count says it was.
#[derive(romacs_snapshot::Snapshot)]
#[snapshot(copied = Counted::copied)]
pub struct Counted(u32);

impl Counted {
    fn copied(self) -> Self {
        Counted(self.0 + 1)
    }
}

thread_local! {
    static DROPS: Cell<usize> = const { Cell::new(0) };
    static MADE: Cell<usize> = const { Cell::new(0) };
}

/// An allocation of its own: its default says on this thread where it
/// made it, and each drop is counted, as a value whose drop reaches the
/// process is (romacs-vm's `ArenaSettle`).
#[derive(romacs_snapshot::Snapshot)]
pub struct Owned(Box<u64>);

impl Default for Owned {
    fn default() -> Self {
        let made = Box::new(0);
        MADE.with(|at| at.set(&raw const *made as usize));
        Owned(made)
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        DROPS.with(|drops| drops.set(drops.get() + 1));
    }
}

#[derive(romacs_snapshot::Snapshot)]
#[snapshot(root)]
pub struct Scene {
    name: String,
    shapes: Vec<Shape>,
    shared: (Rc<Point>, Rc<Point>),
    /// A weak pointer met before the strong one, and one to nothing.
    early: Weak<Point>,
    gone: Weak<Point>,
    late: Rc<Point>,
    text: Rc<str>,
    index: HashMap<u32, String>,
    empty: HashMap<u32, u32>,
    counted: Counted,
    #[snapshot(at_rest)]
    seen: u8,
    /// A derived cache, which a copy makes anew.
    #[snapshot(fresh)]
    cache: HashMap<u32, u32>,
    #[snapshot(fresh)]
    owned: Owned,
}

fn scene() -> Scene {
    let point = Rc::new(Point(1, 2));
    let late = Rc::new(Point(7, 8));
    let shapes = vec![Shape::Dot, Shape::Line(Point(3, 4)), Shape::Many(vec![Shape::Line(Point(5, 6)), Shape::Handle(9)])];
    let index = (0..1000).map(|i| (i, format!("entry {i}"))).collect();
    Scene { name: "scene".to_owned(), shapes, shared: (point.clone(), point), early: Rc::downgrade(&late),
            gone: Rc::downgrade(&Rc::new(Point(0, 0))), late, text: Rc::from("text"), index, empty: HashMap::new(),
            counted: Counted(1), seen: 5, cache: HashMap::new(), owned: Owned(Box::new(1)) }
}

fn census(scene: &Scene) -> Json {
    let mut observe = |_: &dyn std::any::Any, _: &mut Notes| {};
    let mut walk = Walk::new(&mut observe);
    walk.value(scene);
    walk.census()
}

fn copier() -> Copier {
    Copier::new()
}

/// Each kind's count, which a copy keeps.
fn counts(census: &Json) -> Vec<(String, u64)> {
    let mut counts: Vec<_> = census["kinds"].as_array().unwrap().iter()
        .map(|kind| (kind["type"].as_str().unwrap().to_owned(), kind["count"].as_u64().unwrap())).collect();
    counts.sort();
    counts
}

fn check_copy(source: &Scene, copy: &Scene) {
    assert_eq!(copy.name, source.name);
    assert!(!std::ptr::eq(copy.name.as_ptr(), source.name.as_ptr()), "the text is a new allocation");
    assert!(Rc::ptr_eq(&copy.shared.0, &copy.shared.1), "shared once in the copy");
    assert!(!Rc::ptr_eq(&copy.shared.0, &source.shared.0), "never with the source");
    assert_eq!(Rc::strong_count(&source.shared.0), 2, "the source's count untouched");
    assert_eq!(Rc::strong_count(&source.late), 1);
    let early = copy.early.upgrade().expect("the weak pointer met first points to the copy");
    assert!(Rc::ptr_eq(&early, &copy.late), "and the strong owner met later shares it");
    assert!(copy.gone.upgrade().is_none(), "a weak pointer to nothing dangles");
    assert_eq!(&*copy.text, "text");
    assert_eq!(copy.index, source.index);
    assert!(copy.empty.capacity() > 0, "an empty table gets an allocation: it is settled");
    assert_eq!(copy.seen, 0, "an at-rest field takes its default");
    assert!(copy.cache.is_empty() && copy.cache.capacity() > 0, "a fresh table is made anew and settled");
    assert_eq!(DROPS.with(Cell::get), 0, "a fresh field's default is never dropped");
    assert_eq!(&raw const *copy.owned.0 as usize, MADE.with(Cell::get), "the copy holds the default made, no copy of it");
    assert_eq!(copy.counted.0, 2, "the type's fix-up ran");
    assert!(matches!(copy.shapes[2], Shape::Many(ref many) if matches!(many[1], Shape::Dot)), "the handle is disarmed");
    let (source_census, copy_census) = (census(source), census(copy));
    assert_eq!(counts(&copy_census), counts(&source_census), "every kind as many times");
    assert!(copy_census["notes"].get(EMPTY_HASH_TABLE).is_none());
}

#[test]
fn a_copy_holds_what_its_source_holds_and_shares_nothing_with_it() {
    let source = scene();
    let copy = source.copy(&mut copier());
    check_copy(&source, &copy);
}

/// A clock that is always spent ends every step at its first look: the
/// copy is made in many steps, and comes out as the whole one does.
#[test]
fn a_copy_in_steps_is_the_whole_copy() {
    let source = scene();
    let mut copier = Copier::new();
    copier.until(Some(std::time::Instant::now()));
    let mut partial = Partial::default();
    let mut steps = 0;
    let copy = loop {
        steps += 1;
        if let Some(copy) = source.copy_step(&mut partial, &mut copier) {
            break copy;
        }
    };
    assert!(steps > 10, "the map's 1000 entries take a step per 64: {steps}");
    check_copy(&source, &copy);
}

/// A value is large by what it holds at any depth, not by its length: an
/// element holding a short list of long ones is copied in steps, and one
/// holding a short list of short ones whole.
#[test]
fn a_value_large_inside_is_copied_in_steps() {
    let lists = |n| -> Vec<Vec<Shape>> { (0..16).map(|_| (0..n).map(|_| Shape::Dot).collect()).collect() };
    let (nested, small) = (vec![lists(100)], vec![lists(4)]);
    assert!(nested[0].large(), "16 lists of 100 hold 1,600");
    assert!(!small[0].large(), "16 lists of 4 hold 64");
    let steps = |source: &Vec<Vec<Vec<Shape>>>| {
        let mut copier = Copier::new();
        copier.until(Some(std::time::Instant::now()));
        let (mut partial, mut steps) = (Partial::default(), 0);
        let copy = loop {
            steps += 1;
            if let Some(copy) = source.copy_step(&mut partial, &mut copier) {
                break copy;
            }
        };
        assert_eq!(copy[0].iter().map(Vec::len).collect::<Vec<_>>(), source[0].iter().map(Vec::len).collect::<Vec<_>>());
        steps
    };
    assert!(steps(&nested) > 1, "the clock is read inside the large element");
    assert_eq!(steps(&small), 1, "a small element is copied whole");
}

/// Text longer than a chunk is copied in steps, each ending on a
/// character's boundary, into the whole text.
#[test]
fn text_is_copied_in_steps() {
    let text = "añb€😀".repeat(100_000);
    let mut copier = Copier::new();
    copier.until(Some(std::time::Instant::now()));
    let (mut partial, mut steps) = (Partial::default(), 0);
    let copy = loop {
        steps += 1;
        if let Some(copy) = text.copy_step(&mut partial, &mut copier) {
            break copy;
        }
    };
    assert_eq!(copy, text);
    assert!(steps > 1, "{} bytes in one step", text.len());
}

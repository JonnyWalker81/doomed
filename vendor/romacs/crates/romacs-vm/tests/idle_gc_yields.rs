//! An idle collection yields to a key. A key that comes at any of its looks,
//! the first, one in its mark or the last before its sweep, ends it at once;
//! and on a big heap of conses or vectors its mark looks within a frame of
//! the evaluator's CPU time (CPU time, so load on the host does not count).
//! A big vector or strong hash table is traced in parts and a weak table's
//! rounds look too. A buffer's properties are traced whole, between two
//! looks unbroken: that shape is printed, not held to the frame.
use romacs_vm::{HostEvent, HostFrame, HostInput, Vm, WindowEnd};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

/// A host with no key, which notes the evaluator's CPU time at each of
/// the collection's looks for one.
struct Timed(Rc<RefCell<Vec<Duration>>>);
impl HostInput for Timed {
    fn input_pending(&mut self) -> bool { false }
    fn key_pending(&mut self) -> bool {
        self.0.borrow_mut().push(romacs_vm::host::thread_cpu_time());
        false
    }
    fn redisplay(&mut self, _: HostFrame) -> Result<Vec<WindowEnd>, String> { Ok(vec![]) }
    fn next_event(&mut self, _: Option<Duration>) -> Result<HostEvent, String> { Err("no events".into()) }
}

/// A host whose key comes at its look AT, noting the CPU time of that look.
struct KeyAt { looks: usize, at: usize, came: Rc<RefCell<Option<Duration>>> }
impl HostInput for KeyAt {
    fn input_pending(&mut self) -> bool { false }
    fn key_pending(&mut self) -> bool {
        self.looks += 1;
        if self.looks < self.at { return false; }
        self.came.borrow_mut().get_or_insert_with(romacs_vm::host::thread_cpu_time);
        true
    }
    fn redisplay(&mut self, _: HostFrame) -> Result<Vec<WindowEnd>, String> { Ok(vec![]) }
    fn next_event(&mut self, _: Option<Duration>) -> Result<HostEvent, String> { Err("no events".into()) }
}

/// A heap from SETUP, collected, then as much garbage again, on THREADS.
fn big_heap(setup: &str, threads: usize) -> Vm {
    let mut vm = Vm::new();
    vm.set_gc_threads(threads);
    vm.eval_source(setup).unwrap();
    vm.collect_garbage();
    vm.eval_source("(let ((i 0)) (while (< i 1000000) (cons i (make-vector 2 i)) (setq i (1+ i))))").unwrap();
    vm
}

/// The CPU time from the look at which a key comes, AT, to the end of the
/// idle collection it ends, on the heap SETUP leaves.
fn key_served(setup: &str, threads: usize, at: usize) -> Duration {
    let mut vm = big_heap(setup, threads);
    let came = Rc::new(RefCell::new(None));
    vm.set_host_input(Some(Box::new(KeyAt { looks: 0, at, came: came.clone() })));
    assert!(!vm.collect_garbage_until_key(), "a key at look {at} ends it: {:.30}", setup);
    let end = romacs_vm::host::thread_cpu_time();
    vm.set_host_input(None);
    let came = came.borrow().expect("it looked");
    end - came
}

/// An idle collection of the heap SETUP leaves, on THREADS threads, from
/// its start: the longest stretch of CPU time before a look or between two
/// in its mark, and its tail, from the last look of its mark to the look
/// its record takes once it is over, which no key can cut short.
fn idle_collection(setup: &str, threads: usize) -> (Duration, Duration, usize) {
    let mut vm = big_heap(setup, threads);
    let looks = Rc::new(RefCell::new(Vec::new()));
    vm.set_host_input(Some(Box::new(Timed(looks.clone()))));
    let start = romacs_vm::host::thread_cpu_time();
    assert!(vm.collect_garbage_until_key(), "no key: it collects");
    vm.set_host_input(None);
    let mut times = vec![start];
    times.extend(looks.borrow().iter().copied());
    let gaps: Vec<Duration> = times.windows(2).map(|w| w[1] - w[0]).collect();
    let (tail, mark) = gaps.split_last().expect("the record looks");
    (mark.iter().copied().max().unwrap_or_default(), *tail, gaps.len())
}

/// The shapes whose mark a look comes between: many small objects, a big
/// object in parts, or a weak table's rounds.
const BROKEN_UP: [&str; 4] = ["list", "vector", "hash", "weak"];

/// A frame at 120 Hz.
const FRAME: Duration = Duration::from_millis(8);

const SHAPES: [(&str, &str); 5] = [
    ("list", "(defvar kept nil) (let ((i 0)) (while (< i 3000000) (setq kept (cons (cons i i) kept)) (setq i (1+ i))))"),
    ("vector", "(defvar kept (make-vector 4000000 nil)) (let ((i 0)) (while (< i 4000000) (aset kept i (list i)) (setq i (1+ i))))"),
    ("hash", "(defvar kept (make-hash-table :size 1000000)) (let ((i 0)) (while (< i 1000000) (puthash i (list i) kept) (setq i (1+ i))))"),
    ("weak", "(defvar kept (make-hash-table :weakness 'key :size 1000000)) (defvar keys nil)
              (let ((i 0)) (while (< i 1000000) (let ((k (list i))) (if (= 0 (% i 2)) (setq keys (cons k keys))) (puthash k (list i) kept)) (setq i (1+ i))))"),
    ("buffer", "(set-buffer (get-buffer-create \"big\")) (let ((i 0)) (while (< i 200000) (insert (propertize \"some text \" 'face (list i))) (setq i (1+ i))))"),
];

#[test]
fn an_idle_collection_looks_for_a_key_within_a_frame() {
    let mut over = Vec::new();
    for threads in [1, 4] {
        for (name, setup) in SHAPES {
            let (longest, tail, looks) = idle_collection(setup, threads);
            eprintln!("{name:6} threads {threads}: longest gap {longest:?}, tail {tail:?}, looks {looks}");
            if BROKEN_UP.contains(&name) && longest > FRAME {
                over.push(format!("{name} on {threads}: {longest:?}"));
            }
        }
    }
    assert!(over.is_empty(), "past a frame between two looks: {over:?}");
}

#[test]
fn a_key_during_an_idle_collection_ends_it_at_once() {
    for threads in [1, 4] {
        for (name, setup) in SHAPES {
            // One in its mark, early enough that every run comes to it: on
            // more threads the coordinator looks as it waits, so a buffer
            // can take as few as fifty. Its last look before the sweep, the
            // one before the record's: the same in each run on one thread,
            // which looks only as its work comes.
            let mut ats = vec![1, 20];
            if threads == 1 { ats.push(idle_collection(setup, threads).2 - 1); }
            for at in ats {
                let served = key_served(setup, threads, at);
                assert!(served <= Duration::from_millis(2), "{name} on {threads}, key at look {at}: {served:?}");
            }
        }
    }
}

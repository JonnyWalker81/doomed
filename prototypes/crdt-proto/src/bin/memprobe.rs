//! Replica memory: retained heap after attaching to a text, and after a
//! run of typing edits (insert a char, every third edit deletes one), per op.
use crdt_proto::{Plant, Replica};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 { LIVE.fetch_add(l.size() as isize, Relaxed); unsafe { System.alloc(l) } }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) { LIVE.fetch_sub(l.size() as isize, Relaxed); unsafe { System.dealloc(p, l) } }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 { LIVE.fetch_add(n as isize - l.size() as isize, Relaxed); unsafe { System.realloc(p, l, n) } }
}
#[global_allocator]
static A: Counting = Counting;
fn main() {
    let mib: usize = std::env::args().nth(1).map_or(15, |a| a.parse().unwrap());
    let ops: usize = std::env::args().nth(2).map_or(100_000, |a| a.parse().unwrap());
    let line = "(defun insert-region (start end) \"Insert the text between START and END.\" (interactive))\n";
    let text = line.repeat((mib << 20) / line.len());
    let base = LIVE.load(Relaxed);
    let mut r = Replica::attach(8, text.as_bytes(), Plant::None).unwrap();
    let attached = LIVE.load(Relaxed) - base;
    let mut p = text.len() / 2;
    for i in 0..ops {
        if i % 3 == 2 { r.changed(p - 1..p, b""); p -= 1; } else { r.changed(p..p, b"x"); p += 1; }
        r.outbox.clear();
    }
    let after = LIVE.load(Relaxed) - base;
    println!("{mib} MiB text ({} bytes): replica retained {:.1} MiB after attach ({:.2}x text)", text.len(), attached as f64 / 1048576.0, attached as f64 / text.len() as f64);
    println!("after {ops} typing edits: {:.1} MiB, {:.0} bytes per edit kept; visible {} deleted {} ops {}", after as f64 / 1048576.0, (after - attached) as f64 / ops as f64, r.buf.len(), r.buf.deleted_text().len(), r.buf.operations().iter().count());
}

//! One-test process: exact allocator counters cannot race unrelated tests.
use romacs_store::anchors::{AnchorId, Anchors, Bias};
#[path = "support/counting_alloc.rs"]
mod counting_alloc;
use counting_alloc::{Counting, measure};
#[global_allocator]
static A: Counting = Counting;
#[test]
fn edits_collapse_and_movement_allocate_nothing() {
    let positions: Vec<_> = (0..13346)
        .map(|i| (i % 1000, if i & 1 == 0 { Bias::Left } else { Bias::Right }))
        .collect();
    let mut t = Anchors::default();
    let handles: Vec<_> = positions
        .iter()
        .enumerate()
        .map(|(i, &(p, b))| {
            let id = AnchorId { origin: 0, serial: i as u32 + 1 };
            t.create(id, p, b);
            id
        })
        .collect();
    // The counter holds exactly what this one-test process allocates and
    // keeps, so the zeroes below are counts.
    let (kept, _, allocs, live) = measure(|| std::hint::black_box(vec![7u8; 4096]));
    assert!(allocs >= 1 && live == 4096, "{allocs} allocations, {live} bytes kept");
    let ((), _, _, live) = measure(|| drop(kept));
    assert_eq!(live, -4096);
    let ((), _, allocs, live) = measure(|| for i in 0..1024 {
        t.delete(0, 1000);
        t.insert(0, 1000, i & 1 == 0);
        t.create(handles[i % handles.len()], 500, Bias::Right);
        std::hint::black_box(t.resolve(handles[(i + 1) % handles.len()]));
    });
    assert_eq!(allocs, 0, "edit allocated");
    assert_eq!(live, 0, "edit retained heap");
}

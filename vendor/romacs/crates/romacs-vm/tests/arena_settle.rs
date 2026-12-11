//! One-test process on the world arena: a settle gives back the whole pages
//! that freed small blocks span, and joins freed page runs with their free
//! neighbours (`world::arena::settle`), which the free path cannot.
use romacs_vm::world::arena::{self, Arena};
#[global_allocator]
static A: Arena = Arena;

#[test]
fn a_settle_gives_back_free_blocks_and_joins_free_runs() {
    assert!(arena::census().is_some(), "the arena serves this process");
    // Each 64-byte block freed onto its class's list, 20,000 of them side
    // by side in their slabs.
    let blocks: Vec<Box<[u8; 64]>> = (0..20_000).map(|i| Box::new([i as u8; 64])).collect();
    // Runs of 20 pages, side by side: below the length freed runs give
    // their pages back at once.
    let runs: Vec<Vec<u8>> = (0..100).map(|i| vec![i as u8; 20 * 4096]).collect();
    // Something live above them, so the runs never reach the top.
    let above = vec![1u8; 4096 * 4];
    drop(blocks);
    drop(runs);
    let before = arena::census().unwrap();
    arena::settle();
    let after = arena::census().unwrap();
    assert!(before.small_free >= after.small_free + (1 << 20), "the blocks' pages went back: {} then {}", before.small_free, after.small_free);
    // The runs joined into one, whose head alone is kept.
    assert!(before.runs_kept >= 100 * 20 * 4096, "the runs were kept: {}", before.runs_kept);
    assert!(after.runs_kept <= 64 * 4096, "the runs joined and went back: {} kept", after.runs_kept);
    assert_eq!(above[0], 1);
}

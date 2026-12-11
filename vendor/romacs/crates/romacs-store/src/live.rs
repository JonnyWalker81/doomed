//! A walk over the Lisp values a buffer holds, for tests: the reference
//! the counted handles are checked against. The VM roots a value while a
//! copy of it lives (its handle counts clones and drops), so production
//! walks nothing; the invariant below holds the counts to this walk.
//!
//! A node or property set shared between versions is walked once, so the
//! walk meets each value the store holds once: its count of a handle is
//! the handle's copies. It holds what it walked (buffers, an op's sets)
//! until it ends, so no address it remembers is freed and reused by a node
//! walked later; it clones no value for that.

use crate::buffer::Buffer;
use crate::ops::{Op, PropEdit};
use crate::props::{PropSet, Value};
use rustc_hash::FxHashSet;

/// The nodes a walk has met, by address.
#[derive(Default)]
pub(crate) struct Seen(FxHashSet<usize>);

impl Seen {
    /// Whether the node at P is new to the walk; it is not, after.
    pub(crate) fn first<T: ?Sized>(&mut self, p: *const T) -> bool {
        self.0.insert(p.cast::<()>().addr())
    }
}

/// One walk: it calls its function on each value it meets, a value of a
/// shared node or set once.
pub(crate) struct LiveWalk<'a, V> {
    nodes: Seen,
    sets: Seen,
    f: &'a mut dyn FnMut(&V),
    held: Vec<Buffer<V>>,
    held_sets: Vec<PropSet<V>>,
}

impl<'a, V: Value> LiveWalk<'a, V> {
    /// A walk that reports each value to F.
    pub(crate) fn new(f: &'a mut dyn FnMut(&V)) -> Self {
        Self {
            nodes: Seen::default(),
            sets: Seen::default(),
            f,
            held: Vec::new(),
            held_sets: Vec::new(),
        }
    }

    /// The values BUFFER names: its text properties and its log's ops.
    pub(crate) fn buffer(&mut self, buffer: &Buffer<V>) {
        let Self { nodes, sets, f, .. } = self;
        buffer
            .props
            .walk_new(nodes, &mut |set| props(sets, &mut **f, set));
        buffer
            .log
            .walk_new(nodes, &mut |(_, op)| op_values(sets, &mut **f, op));
        self.held.push(buffer.clone());
    }

    /// The values OP carries. A put's value has no address the walk keeps.
    pub(crate) fn op(&mut self, op: &Op<V>) {
        op_values(&mut self.sets, &mut *self.f, op);
        let runs = match op {
            Op::Insert(ins) => &ins.props[..],
            Op::Props {
                edit: PropEdit::Set { runs },
                ..
            } => &runs[..],
            _ => &[],
        };
        self.held_sets
            .extend(runs.iter().map(|(_, set)| set.clone()));
    }
}

fn op_values<V: Value>(sets: &mut Seen, f: &mut dyn FnMut(&V), op: &Op<V>) {
    match op {
        Op::Insert(ins) => ins.props.iter().for_each(|(_, set)| props(sets, f, set)),
        Op::Props {
            edit: PropEdit::Put { value, .. },
            ..
        } => f(value),
        Op::Props {
            edit: PropEdit::Set { runs },
            ..
        } => runs.iter().for_each(|(_, set)| props(sets, f, set)),
        _ => {}
    }
}

/// SET's values, unless the walk met its shared slice before.
fn props<V: Value>(sets: &mut Seen, f: &mut dyn FnMut(&V), set: &PropSet<V>) {
    if set.shared().is_some_and(|p| sets.first(p)) {
        set.props().iter().for_each(|p| f(&p.value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Place;
    use crate::ops::{Insert, Op};
    use crate::props::{Key, Typed};
    use crate::recode::Recode;
    use crate::rows::{Item, Row, Rows, load};
    use crate::store::{Store, TextId, Txn};
    use crate::text::{Piece, Text};
    use std::cell::{Cell, RefCell};
    use std::sync::Arc;

    const ID: TextId = TextId(1);
    const KEY: Key = Key(1);
    /// The twin's handles: its id, plus this.
    const TWIN: u32 = 1_000;

    thread_local! {
        /// Live copies of each handle on this thread.
        static COUNTS: RefCell<Vec<i64>> = RefCell::new(vec![0; 2 * TWIN as usize]);
        /// Handle clones on this thread.
        static CLONES: Cell<usize> = const { Cell::new(0) };
    }

    /// A counted handle, as the VM's: making or cloning one adds a live
    /// copy, dropping one takes it away.
    #[derive(Debug, PartialEq)]
    enum H {
        Imm(u64),
        Keys(Vec<Key>),
        Handle(u32),
    }

    fn bump(id: u32, by: i64) {
        COUNTS.with(|c| c.borrow_mut()[id as usize] += by);
    }

    fn count(id: u32) -> i64 {
        COUNTS.with(|c| c.borrow()[id as usize])
    }

    fn clones() -> usize {
        CLONES.with(Cell::get)
    }

    /// Each handle's live copies, by the counts.
    fn counts() -> Vec<i64> {
        COUNTS.with(|c| c.borrow().clone())
    }

    /// The handles below TWIN, or the twin's.
    fn side(twin: bool) -> std::ops::Range<usize> {
        if twin {
            TWIN as usize..2 * TWIN as usize
        } else {
            0..TWIN as usize
        }
    }

    impl H {
        fn new(id: u32) -> Self {
            bump(id, 1);
            H::Handle(id)
        }
    }

    impl Clone for H {
        fn clone(&self) -> Self {
            match self {
                H::Imm(n) => H::Imm(*n),
                H::Keys(k) => H::Keys(k.clone()),
                H::Handle(id) => {
                    CLONES.with(|c| c.set(c.get() + 1));
                    H::new(*id)
                }
            }
        }
    }

    impl Drop for H {
        fn drop(&mut self) {
            if let H::Handle(id) = self {
                bump(*id, -1);
            }
        }
    }

    impl Value for H {
        fn is_nil(&self) -> bool {
            matches!(self, H::Keys(k) if k.is_empty())
        }
        fn key_list(keys: &[Key]) -> Self {
            H::Keys(keys.to_vec())
        }
        fn fixnum(n: u64) -> Self {
            H::Imm(n)
        }
    }

    fn set(id: u32) -> PropSet<H> {
        PropSet::default().put(KEY, &H::new(id), &Typed::None)
    }

    /// How often WALKING meets each handle: its copies the walked hold.
    fn walked(walking: impl FnOnce(&mut LiveWalk<'_, H>)) -> Vec<i64> {
        let mut met = vec![0; 2 * TWIN as usize];
        let mut report = |v: &H| {
            if let H::Handle(id) = v {
                met[*id as usize] += 1;
            }
        };
        walking(&mut LiveWalk::new(&mut report));
        met
    }

    /// A deterministic stream of numbers below N.
    fn stream(seed: u64) -> impl FnMut(usize) -> usize {
        let mut s = seed;
        move |n| {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            usize::try_from(s >> 33).unwrap_or(0) % n
        }
    }

    /// A random edit of TEXT, its handles OFF past their ids: ranges on
    /// character boundaries, recodes among them.
    fn random_op(next: &mut impl FnMut(usize) -> usize, text: &Text, off: u32) -> Op<H> {
        let len = text.len_bytes();
        let boundary = |mut p: usize| {
            while !text.is_boundary(p) {
                p += 1;
            }
            p
        };
        let id = u32::try_from(next(40)).unwrap_or(0) + off;
        let a = boundary(next(len.max(1)).min(len));
        let b = boundary((a + 1 + next(8)).min(len));
        let (range, value) = (a..b, H::new(id));
        match next(5) {
            0 => Op::Props {
                range,
                edit: PropEdit::Put {
                    key: KEY,
                    value,
                    typed: Typed::None,
                },
            },
            1 => Op::Props {
                range,
                edit: PropEdit::Set {
                    runs: vec![(b - a, set(id))].into(),
                },
            },
            2 => {
                let piece = if text.is_multibyte() {
                    Piece::plain("yé")
                } else {
                    Piece::octets(b"y\xe9")
                };
                Op::Insert(Insert {
                    at: a,
                    props: vec![(piece.len(), set(id))].into(),
                    piece,
                    before_markers: false,
                    moves_point: false,
                })
            }
            3 => Op::Delete { range, keep: false },
            _ => Op::SetMultibyte([Recode::Unibyte, Recode::Decode, Recode::Raw][next(3)]),
        }
    }

    /// A store of one text, 64 bytes.
    fn store() -> Store<H> {
        let mut store = Store::default();
        store.insert(ID, Buffer::new(&Piece::plain(&"x".repeat(64)), true));
        store
    }

    fn whole(store: &Store<H>) -> Place {
        store.head(ID).map_or(Place::whole(0), Buffer::whole)
    }

    fn apply(store: &mut Store<H>, op: Op<H>) {
        let mut place = whole(store);
        let shown = format!("{op:?}");
        let got = store.apply(ID, op, &mut place);
        assert!(
            matches!(got, Some(Ok(_))),
            "{shown}: {:?}",
            got.map(Result::err)
        );
    }

    /// Each handle's copies the walk finds in the store, its snapshots and
    /// an open transaction (what it sees and its ops) are its count.
    fn check(store: &Store<H>, snaps: &[Arc<Buffer<H>>], txn: Option<&Txn<H>>, twin: bool) {
        let met = walked(|w| {
            store
                .head(ID)
                .into_iter()
                .chain(snaps.iter().map(|s| &**s))
                .for_each(|b| w.buffer(b));
            if let Some(txn) = txn {
                w.buffer(txn.buffer());
                txn.ops().iter().for_each(|op| w.op(op));
            }
        });
        assert_eq!(met[side(twin)], counts()[side(twin)]);
    }

    /// One random step on STORE (snapshots and transactions too) and the
    /// same edit on TWIN, which takes neither.
    fn step(
        next: &mut impl FnMut(usize) -> usize,
        (store, twin): (&mut Store<H>, &mut Store<H>),
        snaps: &mut Vec<Arc<Buffer<H>>>,
    ) {
        let text = store.head(ID).map(|b| b.text().clone()).unwrap_or_default();
        let seed = next(1 << 30) as u64;
        let op = |off| random_op(&mut stream(seed), &text, off);
        match next(10) {
            0 => snaps.extend(store.snapshot(ID)),
            1 if !snaps.is_empty() => drop(snaps.swap_remove(next(snaps.len()))),
            2 => {
                let mut txn = store.begin(ID, whole(store)).expect("held");
                assert!(txn.apply(op(0)).is_ok());
                check(store, snaps, Some(&txn), false);
                if next(2) == 0 {
                    assert!(store.commit(txn).is_ok());
                    apply(twin, op(TWIN));
                }
            }
            3 => {
                let first = text.byte_of_char(1);
                for k in 0..3_000_u32 {
                    let n = k % 3;
                    let put = |off| Op::Props {
                        range: 0..first,
                        edit: PropEdit::Put {
                            key: KEY,
                            value: H::new(39 - n + off),
                            typed: Typed::None,
                        },
                    };
                    apply(store, put(0));
                    apply(twin, put(TWIN));
                    if k % 500 == 0 {
                        check(store, snaps, None, false);
                        check(twin, &[], None, true);
                    }
                }
            }
            _ => {
                apply(store, op(0));
                apply(twin, op(TWIN));
            }
        }
    }

    /// Each handle's count is the copies the walk finds, after every op,
    /// through edits, recodes, snapshots, transactions and log trims; with
    /// the snapshots gone the counts are a twin's that never took one, and
    /// with everything gone, exactly zero.
    #[test]
    fn counted_handles_keep_live_exactly_what_the_store_holds() {
        let (mut main, mut twin) = (store(), store());
        let mut snaps = Vec::new();
        let mut next = stream(11);
        for _ in 0..300 {
            step(&mut next, (&mut main, &mut twin), &mut snaps);
            check(&main, &snaps, None, false);
            check(&twin, &[], None, true);
        }
        snaps.clear();
        for id in 0..TWIN {
            assert_eq!(count(id), count(id + TWIN), "handle {id}");
        }
        drop((main, twin));
        assert!(counts().iter().all(|&n| n == 0));
    }

    /// What a lifecycle run holds besides its two stores' heads: buffers
    /// taken out or cloned, snapshots and open transactions.
    #[derive(Default)]
    struct Held {
        loose: Vec<Buffer<H>>,
        snaps: Vec<Arc<Buffer<H>>>,
        txns: Vec<Txn<H>>,
    }

    /// The ids a lifecycle run's texts take, in each store.
    const TEXTS: [TextId; 3] = [TextId(1), TextId(2), TextId(3)];
    /// Handles a log without its open chunk's append token writes from.
    const SPECULATIVE: u32 = 100;

    /// Every buffer STORES and HELD hold.
    fn buffers<'a>(stores: &'a [Store<H>; 2], held: &'a Held) -> Vec<&'a Buffer<H>> {
        let heads = stores
            .iter()
            .flat_map(|s| TEXTS.iter().filter_map(|&id| s.head(id)));
        heads
            .chain(&held.loose)
            .chain(held.snaps.iter().map(|s| &**s))
            .chain(held.txns.iter().map(Txn::buffer))
            .collect()
    }

    /// The lifecycle invariant: one append token at most for an open
    /// chunk; no slot that no live buffer reads holds an op of a log
    /// without the token (a transaction's, a writable clone's), so what
    /// one abandons is freed; and each handle's copies are what the walk
    /// finds.
    fn check_lifecycle(stores: &[Store<H>; 2], held: &Held, step: usize) {
        let all = buffers(stores, held);
        let mut tokens: Vec<_> = all.iter().filter_map(|b| b.log.token()).collect();
        tokens.sort_unstable();
        let n = tokens.len();
        tokens.dedup();
        assert_eq!(tokens.len(), n, "step {step}: two logs append to one chunk");
        let mut read = rustc_hash::FxHashMap::default();
        for (chunk, len) in all.iter().flat_map(|b| b.log.chunks()) {
            let at = read.entry(std::ptr::from_ref(chunk)).or_insert((chunk, 0));
            at.1 = at.1.max(len);
        }
        for (chunk, len) in read.into_values() {
            for (_, op) in chunk.items_from(len) {
                let mut unread = |v: &H| {
                    assert!(
                        !matches!(v, H::Handle(id) if *id >= SPECULATIVE),
                        "step {step}: {v:?} is unread in a chunk"
                    );
                };
                op_values(&mut Seen::default(), &mut unread, op);
            }
        }
        let met = walked(|w| {
            for b in &all {
                w.buffer(b);
            }
            held.txns.iter().flat_map(Txn::ops).for_each(|op| w.op(op));
        });
        assert_eq!(met, counts(), "step {step}");
    }

    /// One random lifecycle step: insert, remove, put a buffer or its
    /// clone back, clone, snapshot, begin, edit, commit (to its store or
    /// another, from a base current or stale), abort or drop.
    fn life_step(
        next: &mut impl FnMut(usize) -> usize,
        stores: &mut [Store<H>; 2],
        held: &mut Held,
    ) {
        let (s, id) = (next(2), TEXTS[next(3)]);
        let seed = next(1 << 30) as u64;
        let edit = |b: &mut Buffer<H>, off: u32| {
            let op = random_op(&mut stream(seed), b.text(), off);
            let mut place = b.whole();
            let _ = b.apply(op, &mut place);
        };
        // A log without the token writes from SPECULATIVE on.
        let off = |b: &Buffer<H>| {
            if b.log.token().is_some() {
                0
            } else {
                SPECULATIVE
            }
        };
        match next(12) {
            0 => stores[s].insert(id, Buffer::new(&Piece::plain(&"x".repeat(16)), true)),
            1 => held.loose.extend(stores[s].remove(id)),
            2 if !held.loose.is_empty() => {
                let k = next(held.loose.len());
                let b = if next(2) == 0 {
                    held.loose.swap_remove(k)
                } else {
                    held.loose[k].clone()
                };
                stores[s].insert(id, b);
            }
            3 => {
                let all = buffers(stores, held);
                if !all.is_empty() {
                    let b = all[next(all.len())].clone();
                    held.loose.push(b);
                }
            }
            4 => held.snaps.extend(stores[s].snapshot(id)),
            5 => held.txns.extend(stores[s].begin(id, Place::whole(0))),
            6 if !held.txns.is_empty() => {
                let k = next(held.txns.len());
                let t = &mut held.txns[k];
                let op = random_op(&mut stream(seed), t.buffer().text(), SPECULATIVE);
                let _ = t.apply(op);
            }
            7 if !held.txns.is_empty() => {
                let t = held.txns.swap_remove(next(held.txns.len()));
                let _ = stores[s].commit(t);
            }
            8 if !held.txns.is_empty() => drop(held.txns.swap_remove(next(held.txns.len()))),
            9 => {
                let edit = stores[s]
                    .head(id)
                    .map(|b| (random_op(&mut stream(seed), b.text(), off(b)), b.whole()));
                if let Some((op, mut place)) = edit {
                    let _ = stores[s].apply(id, op, &mut place);
                }
            }
            10 if !held.loose.is_empty() => {
                let k = next(held.loose.len());
                let b = &mut held.loose[k];
                let o = off(b);
                edit(b, o);
            }
            _ if !held.snaps.is_empty() && next(2) == 0 => {
                drop(held.snaps.swap_remove(next(held.snaps.len())));
            }
            _ if !held.loose.is_empty() => drop(held.loose.swap_remove(next(held.loose.len()))),
            _ => {}
        }
    }

    /// Two stores of three texts through 4,000 random lifecycle steps: the
    /// lifecycle invariant after each, and with everything dropped, every
    /// count zero.
    #[test]
    fn a_random_lifecycle_keeps_one_appender_and_frees_what_it_abandons() {
        let mut stores = [store(), store()];
        let mut held = Held::default();
        let mut next = stream(23);
        for step in 0..4_000 {
            life_step(&mut next, &mut stores, &mut held);
            check_lifecycle(&stores, &held, step);
        }
        drop((stores, held));
        assert!(counts().iter().all(|&n| n == 0));
    }

    /// A walk keeps alive what it walked, until it ends: a buffer it was
    /// lent and dropped after cannot be freed and its address reused.
    #[test]
    fn a_walk_holds_what_it_walked_until_it_ends() {
        let mut b = Buffer::new(&Piece::plain("ab"), true);
        let mut place = b.whole();
        let op = Op::Props {
            range: 0..1,
            edit: PropEdit::Set {
                runs: vec![(1, set(7))].into(),
            },
        };
        assert!(b.apply(op, &mut place).is_ok());
        let mut report = |_: &H| {};
        let mut walk = LiveWalk::new(&mut report);
        walk.buffer(&b);
        drop(b);
        assert!(count(7) > 0);
        drop(walk);
        assert_eq!(count(7), 0);
    }

    fn row(text: &str, id: u32, token: u64) -> Item<H> {
        Item::Row(Row {
            text: text.to_owned(),
            runs: vec![(1, set(id))],
            token: Some(token),
        })
    }

    /// A reader's text keeps its values live past a log trim, the slot's
    /// replacement and the writer's teardown, whether it loaded before or
    /// first loads after; once every reader lets go, nothing is.
    #[test]
    fn a_reader_keeps_its_values_past_the_writers_teardown() {
        let mut rows = Rows::open(Key(30), &[row("started", 5, 1)]).expect("opens");
        let slot = rows.slot();
        let before = load(&slot);
        rows.replace(1, &[row("ended", 6, 1)]).expect("row 1");
        for k in 0..9_000 {
            rows.append(&[row("x", 7 + k % 2, 2 + u64::from(k))])
                .expect("appends");
        }
        assert!(rows.head().since(before.version()).is_none(), "trimmed");
        rows.publish();
        let both = |after: &Buffer<H>| {
            walked(|w| {
                w.buffer(&before);
                w.buffer(after);
            })
        };
        assert_eq!(both(rows.head()), counts());
        drop(rows);
        let after = load(&slot);
        assert_eq!(both(&after), counts());
        assert!(count(5) > 0 && count(6) > 0);
        drop((before, after, slot));
        assert!(counts().iter().all(|&n| n == 0));
    }

    /// What a snapshot, a publish and a put under a held snapshot clone:
    /// no handle for the first two, and for the put only the sets it
    /// makes, whatever the text's runs.
    #[test]
    fn a_handle_is_cloned_only_when_a_set_or_an_op_is_made() {
        let mut s = Store::default();
        s.insert(ID, Buffer::new(&Piece::plain(&"x".repeat(20_000)), true));
        for at in (0..20_000).step_by(2) {
            let op = Op::Props {
                range: at..at + 1,
                edit: PropEdit::Set {
                    runs: vec![(1, set(u32::try_from(at % 900).unwrap_or(0)))].into(),
                },
            };
            apply(&mut s, op);
        }
        let before = clones();
        let snap = s.snapshot(ID);
        assert_eq!(clones(), before, "a snapshot");
        let put = |at| Op::Props {
            range: at..at + 1,
            edit: PropEdit::Put {
                key: Key(2),
                value: H::new(901),
                typed: Typed::None,
            },
        };
        apply(&mut s, put(4_000));
        assert!(clones() - before <= 2, "{} for one put", clones() - before);
        drop(snap);
        let mut rows = Rows::open(Key(30), &[row("a", 5, 1)]).expect("opens");
        rows.append(&[row("b", 6, 2)]).expect("appends");
        let before = clones();
        rows.publish();
        assert_eq!(clones(), before, "a publish");
    }

    /// Under a held snapshot, a put clones only the values of the set it
    /// makes and the op it logs (two), across log seals and trims: a push
    /// copies no chunk and a trim clones no kept op.
    #[test]
    fn a_push_under_a_held_snapshot_clones_only_what_its_op_makes() {
        let mut s = store();
        let snap = s.snapshot(ID);
        let first = clones();
        for k in 0..10_000_u32 {
            let before = clones();
            apply(
                &mut s,
                Op::Props {
                    range: 0..1,
                    edit: PropEdit::Put {
                        key: KEY,
                        value: H::new(k % 30),
                        typed: Typed::None,
                    },
                },
            );
            assert!(clones() - before <= 2, "op {k}: {}", clones() - before);
        }
        assert!(s.head(ID).is_some_and(|b| b.since(0).is_none()), "trimmed");
        assert!(clones() - first <= 20_000);
        eprintln!("held snapshot: {} clones over 10000 puts", clones() - first);
        drop(snap);
    }

    /// A snapshot taken before every put, as a reader's slot published
    /// each frame holds: the head still appends in place, so each put
    /// clones only what its op makes, never the open chunk's earlier puts.
    #[test]
    fn a_push_after_a_fresh_snapshot_clones_only_what_its_op_makes() {
        let mut s = store();
        let first = clones();
        let mut snap = s.snapshot(ID);
        for k in 0..10_000_u32 {
            let before = clones();
            snap = s.snapshot(ID);
            apply(
                &mut s,
                Op::Props {
                    range: 0..1,
                    edit: PropEdit::Put {
                        key: KEY,
                        value: H::new(k % 30),
                        typed: Typed::None,
                    },
                },
            );
            assert!(clones() - before <= 2, "op {k}: {}", clones() - before);
        }
        eprintln!(
            "snapshot each put: {} clones over 10000 puts",
            clones() - first
        );
        drop(snap);
    }

    /// A page logged as one insert keeps its runs shared: a trim that keeps
    /// it, and the edit after, add no reference to its sets (S13).
    #[test]
    fn a_trim_copies_no_retained_page() {
        let empty = || Op::Props {
            range: 0..0,
            edit: PropEdit::Remove {
                keys: Arc::from([]),
            },
        };
        for n in [1_000_usize, 100_000] {
            let shared = set(1);
            let mut b = Buffer::new(&Piece::plain(""), true);
            let mut place = b.whole();
            for _ in 0..=crate::buffer::LOG_KEEP {
                assert!(b.apply(empty(), &mut place).is_ok());
            }
            let runs: Vec<_> = (0..n)
                .map(|i| {
                    (
                        1,
                        if i % 2 == 0 {
                            shared.clone()
                        } else {
                            PropSet::default()
                        },
                    )
                })
                .collect();
            let page = Op::Insert(Insert {
                at: 0,
                piece: Piece::plain(&"x".repeat(n)),
                props: runs.into(),
                before_markers: false,
                moves_point: false,
            });
            assert!(b.apply(page, &mut place).is_ok());
            let page_at = b.version();
            let snap = b.clone();
            let (refs, trimmed) = (shared.sharers(), b.dropped_since(0).map(|(_, u)| u));
            for _ in 0..crate::buffer::LOG_KEEP - 2 * crate::oplog::CHUNK {
                assert!(b.apply(empty(), &mut place).is_ok());
                assert_eq!(shared.sharers(), refs, "{n} runs, at {}", b.version());
            }
            assert!(b.dropped_since(0).map(|(_, u)| u) > trimmed, "trims ran");
            assert!(b.since(page_at - 1).is_some(), "the page is kept");
            assert!(b.apply(empty(), &mut place).is_ok());
            assert_eq!(shared.sharers(), refs, "{n} runs, the edit after");
            drop(snap);
        }
    }
}

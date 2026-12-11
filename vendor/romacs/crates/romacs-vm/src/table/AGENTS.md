# crates/romacs-vm/src/table
A table's entries, colours and cards: `crates/romacs-vm/src/table.rs` holds
the table, `crates/romacs-vm/src/table/storage.rs` its elements,
`crates/romacs-vm/src/table/open.rs` where allocation takes free entries.

## Boundary
- Every element is reached through `Storage`: one at a time by `at` and
  `at_mut` (and the `Index` impls on them), whole only through its `Deref`
  and the `Vec` methods it forwards. Nothing else names the `Vec`.

## Contracts
- A card's bits are set through `Storage::set` (`FRESH` by a handout),
  but for every store's `STORED`, written in `store_parts`.

## Hot paths
- A hot handler, or a helper it inlines, makes no cold call that returns a
  value: a miss leaves by tail call for its slow handler. Inline tests read
  `Table::inline_len` and `inline_get`.

## Unsafe sites
`store_parts`' unchecked card and colour are kept for cost: the checked path
measured +0.35% on keys-c, and one assert of both bounds +0.23%.

## Decisions
- Allocation takes free entries only in cards a sweep left at least half
  free, and pushes at the end otherwise, so the young stay out of mostly old
  cards whatever holes a full scattered. A card the young filled from open
  holds no more old entries than young ones; the card the cursor stopped in
  part way, and cards stored into, can hold more. The cost is memory: a
  closed card is at least half in use, but open cards and the free ends of
  the cards the young filled are not, so a table is not held to twice its
  entries in use (an ordinary workload's objects table measured 4.7 times
  them, against 3.0 before, steady over 600 rounds). Nothing in a session
  compacts. The threshold is `OPEN_FREE`.

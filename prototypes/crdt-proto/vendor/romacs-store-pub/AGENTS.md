# crates/romacs-store

The buffer store: versioned text, markers, properties and overlays as Rust
data, edited by serializable ops and transactions.

## Boundary

- No dependency on the VM. A Lisp value is `V: Value`, a counted handle the
  VM roots while a copy lives; `Value` says when the store clones one.
- A Lisp marker or overlay is a handle to an `AnchorId`. The VM keeps the
  handle; the position lives here.
- Readers (snapshots, `Shown`) never mutate a node; a write copies its path.

## Contracts

- Positions are byte offsets into GNU's internal form, below 4 GiB: a longer
  edit is `Error::TooLong`. `Text` converts to characters and lines, O(log n).
- `Buffer::apply` takes one `Op`, bumps the version (not GNU's `modiff`
  ticks), logs it and returns a `Delta` (old range, new length, removed text
  with its runs, changed property segments) for the VM's undo and indexes;
  `since(V)` reads the log: `LOG_KEEP` ops at least, trimmed 64 at a time.
- A `Txn` edits a clone of the head and commits if nothing landed since its
  base, else `CommitError::Conflict`; callers serialize by the buffer's lock.
- A `TextId` names a text, which indirect buffers share. Each buffer's
  point and narrowing are a plain `Place` the VM keeps; `apply` shifts the
  one it is given, and other buffers' places are parked as anchors.
- Edits and property changes stay inside the place's narrowing (GNU
  signals `args-out-of-range`); markers and overlays may lie outside it.
- Overlays: geometry and typed fields (`evaporate`, `invisible`) the VM
  lowers, a treap per owner. A query or edit costs O(owners + (1 + k)
  log o): k found, or moved plus a delete's empties at its start (as
  GNU's); an empty evaporating overlay goes at once.
- `set-buffer-multibyte`: O(1) keeping bytes, else O(n + m log m); no `follow`.
- Undo and locals stay in the VM; step 2's undo view reads the op log.
- `Rows` is its text's one writer: rows go at the tail, a page replaces a
  hole or named row, a named row grows, and `publish` swaps the slot readers
  `load` without a lock; a reader keeps its offsets with `follow`.

## Tests

- `cargo test --offline -p romacs-store`: unit tests and GNU semantics;
  ignored, `follow_oracle` checks `follow` against Lean's (`lean/AGENTS.md`).

## Traps

- A snapshot shares the anchors' and overlays' chunks under a trie; its first
  edit copies the trie's top (32 pointers) and the paths and chunks it touches.

## Decisions

- One sequencer per buffer and a rope, not a CRDT: Zed's model cost 16x an
  insert. No replicas, ever.
- Treap priorities come from one process-wide stream, and a split merges its
  cut half in at the top: per-tree seeds, and a half hung at the cut, made spines.
- Category stickiness is a lookup the VM answers at an inheriting insert
  (`Inherit`), not a lowered value: GNU reads the plist at insert time.
- Step 2's `buffer-undo-list` view keeps `eq`: one cons per op, made at the
  first read and kept by op id. A `setcar`/`setcdr` on a view cell is found
  by a header bit the view sets on its cells (a collection clears DIRTY
  bits): the write barrier queues it, and the view maps it onto the log.

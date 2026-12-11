# Collaborative editing on Zed's `text` CRDT

neomacs keeps romacs-store as its buffer text engine. Collaborative and multi-replica editing, as Zed does it, is a later feature built on Zed's `text` crate (`text::Buffer`, `text::Operation`, `text::Anchor`, `clock`). This document fixes the design now, so that adding the feature later does not mean reworking the edit path.

The short answer is that the door is already open. Every text change in the VM goes through one place, and that place is where the later feature hooks in. Nothing has to be built today. Code written from today on must keep four invariants, listed in [What to do now](#what-to-do-now).

## The shape is a replica beside the store

romacs-store stays the only owner of buffer text. A shared buffer also holds a replica, a `text::Buffer` that shadows the store byte for byte.

- **Local change.** The VM changes the store, then tells the replica. The replica turns the change into a `text::Operation` for the wire.
- **Remote change.** The replica merges the incoming `text::Operation`, then lists what changed with `edits_since`. The VM applies each change to the store through its normal edit functions, marked remote, so the replica does not hear it a second time.

`text::Buffer` as the primary owner was rejected earlier. It rewrites `\r\n` and `\r` to `\n` on every local edit, it keeps all deleted text and all operations, it cannot list the markers at a position (`insert-before-markers` needs that), and its undo is per-transaction CRDT undo. The replica keeps the store for all Emacs semantics and uses the CRDT only to merge.

## Prototype results

The prototype is a standalone cargo project at `/private/tmp/claude-501/s/633463594803/scratchpad/crdt-proto`. It uses romacs-store at romacs 8f4ae40b (the same source as `vendor/romacs`) and Zed's crates at rev 9d8742092a526bc4ed23267ffca6d72cbbd701bf. `sh run-all.sh` reruns every number below.

Two sites each hold a store and a replica with distinct replica ids. Both make random inserts, deletes, same-length overwrites, and region replacements, with multibyte text, `\r\n`, and lone `\r`. The network delivers operations in random order, late, and twice. Every step checks that each store equals its replica under the mapping. After all operations are delivered, the run checks that both stores hold the same bytes, that no operation is still deferred, and that positions placed before the run agree at both sites.

| Run | Seeds | Result |
| --- | --- | --- |
| Push mode, 300 steps | 10,000 | Every seed: identical bytes, store equals replica, anchors agree |
| Push mode, 2,000 steps | 1,000 | Same |
| Pull mode, 300 steps, with 5,000-edit bursts | 2,000 | Same, including the diff resyncs after bursts |
| Planted: `\r` passed to the replica unmapped (`--plant nomap`) | 200 | Every seed fails at its first edit: "store != replica" |
| Planted: remote changes reported back as local (`--plant echo`) | 200 | Every seed fails: the replica holds text twice |
| Planted: one operation lost (`--plant drop`) | 200 | Every seed fails: "still defers N ops" |
| Store markers required to agree (`STRICT_MARKERS=1`) | 200 | Most seeds fail. See [Markers](#markers) |

Text convergence through the mirror is verified. Store markers do not converge, and the section on markers explains why they should not have to.

## The hook

### Where it goes

Every text change to a multibyte buffer reaches the store through three `TextBody` methods in `crates/romacs-vm/src/text.rs`:

- `TextBody::apply_store_replace` (text.rs:298), called from `append_body` (text.rs:1369) and `replace_body` (text.rs:1383).
- `TextBody::apply_store_rewrite` (text.rs:309), called from `rewrite_body` (text.rs:1392).
- `TextBody::apply_store_overwrite` (text.rs:315), called from `TextBody::overwrite` (text.rs:1758).

These call the free functions `apply_store_replace`, `apply_store_rewrite`, and `apply_store_overwrite` (text.rs:329, text.rs:376, text.rs:427). They are the only VM code that passes `Op::Insert`, `Op::Delete`, or `Op::Overwrite` to `romacs_store::Buffer::apply`. Inside the store, only `apply.rs` changes text (apply.rs:173, apply.rs:210, apply.rs:246-247, apply.rs:147).

Unibyte buffers are a separate object kind, `ByteBuffer` in `bytes.rs`. They call the free functions directly (bytes.rs:180, bytes.rs:261, bytes.rs:279, bytes.rs:302, bytes.rs:437, bytes.rs:439). That path never reaches a replica, because unibyte buffers are not shareable (see [Non-UTF-8 and unibyte buffers](#non-utf-8-and-unibyte-buffers)).

### The interface

The later feature adds one field to `TextBody` and one trait:

```rust
// crates/romacs-vm/src/text.rs
pub(crate) struct TextBody {
	// ...existing fields...
	/// The replica of a shared text; None for every unshared buffer.
	pub(crate) replica: Option<Box<dyn TextReplica>>,
}

pub(crate) trait TextReplica {
	/// Before a local change: may the text take INSERTED (store internal bytes)?
	fn admit(&self, inserted: &[u8]) -> Result<(), Unshareable>;
	/// After a local change: the store replaced OLD (byte range before the
	/// change) with INSERTED.
	fn changed(&mut self, old: Range<usize>, inserted: &[u8]);
}
```

Each of the three funnel methods calls `admit` before the store edit and `changed` after it. The remote path calls the free functions directly, so it never calls `changed`, and no change echoes back. The planted `echo` fault shows what happens otherwise.

The replica lives in `TextBody`, not in the buffer object. Indirect buffers share one `TextBody`, and `buffer-swap-text` moves the `TextBody` with the text, so the replica follows the text in both cases.

### Why an observer and not the op log

The store already logs every op, and `Buffer::since(version)` (buffer.rs:348) returns the ops after a version. A replica could pull from that log before it sends or receives, with no new code on the edit path. The prototype runs that way too (`PULL=1`), and it converges. The observer is still the better seam, for three reasons:

- The log keeps 4,096 ops (`LOG_KEEP`, buffer.rs:20). A command that makes more edits than that between two pulls, such as a large `replace-regexp`, forces a full diff of the text. The 2,000-seed pull run resynced 8,960 times this way. A diff turns many small changes into one large replacement, which collapses any collaborator anchors inside it.
- A pull happens after the edit. Only a call before the edit can refuse content that a shared buffer must not hold.
- The log has one op per store op, so a replacement becomes a delete op and an insert op. The observer sees one change per Emacs edit.

The op log stays useful as a recovery path. If a replica ever misses a change, `since` or a diff can rebuild it.

### Cost while no buffer is shared

The measurement is a typing insert of one character at a moving point in the middle of the text, 10,000 per repetition. The three variants alternate inside each repetition, and the machine load average was about 21 on 12 cores, so each repetition shares the same noise.

| Text | `Text::insert` alone | Funnel, no hook field | Funnel, hook present and off | Funnel, replica attached |
| --- | --- | --- | --- | --- |
| 2 MiB, 21 reps | 26 ns | 84 ns (72-112) | 86 ns (72-99) | 33 µs |
| 15 MiB, 21 reps | 77 ns | 107 ns (88-120) | 108 ns (72-123) | 37 µs |
| 150 MiB, 11 reps | 117 ns | 112 ns (89-130) | 110 ns (86-122) | 42 µs |

Values are medians, with the range in parentheses. The `Text::insert` column matches the 70-113 ns figure from the earlier engine benchmark. A disabled hook is one `Option` check before and one after the store edit. The medians differ by 1-2 ns in either direction, inside a spread of 30-50 ns, so the hook has no measurable cost when it is off.

With a replica attached, a local edit costs 33-42 µs. A sampling profile puts the time in `text::BufferSnapshot::apply_edit_internal`, which slices and rebuilds `sum_tree` paths of the fragment tree and both ropes. That is the same limiter the earlier `rope` benchmark found. At typing speed the cost is below 0.1 ms a keystroke. A Lisp command that makes 10,000 edits in a shared buffer pays about 0.4 s more.

## Position mapping and the CR problem

`text::Buffer::edit` normalises line endings in every local edit. `apply_edit_internal` passes each inserted string through `LineEnding::normalize_arc` (zed `crates/text/src/text.rs:1937`), which replaces the regex `\r\n|\r` with `\n` (text.rs:48). No public method inserts text verbatim. Remote edits and the base text are not normalised, but local edits are the source of every operation.

The design maps bytes one for one:

- The replica holds the store's bytes, with every `\r` (0x0D) replaced by the stand-in byte 0x1F. Going back, every 0x1F becomes `\r`.
- A shared buffer may not contain 0x1F itself. Sharing refuses such a buffer, and `admit` refuses a local insert of it.

Because the mapping keeps the byte length, a store byte offset is the replica offset. Nothing translates positions. The per-edit cost is one pass over the inserted bytes: 23 ns for a one-character edit in both directions, and 3.4 µs for a 4 KiB paste, against the 33 µs `text::Buffer::edit` itself takes.

Two alternatives were rejected:

- **Fork `text`** and remove the `normalize_arc` call. The change is one line, but neomacs would then carry a patched copy of a 6,700-line crate across every Zed update. If the reserved byte ever matters to a user, ask Zed for a verbatim edit method instead.
- **A multi-byte escape**, such as a private-use character for `\r`. It frees all of ASCII, but it changes byte lengths, so every edit needs a CR-count lookup to translate offsets.

## Non-UTF-8 and unibyte buffers

Shared buffers hold UTF-8 only. A buffer is not shareable when its store bytes are not valid UTF-8 or when it contains 0x1F. Invalid UTF-8 covers raw bytes (GNU's internal `C0`/`C1` sequences), characters above U+10FFFF, and lone surrogates. Unibyte buffers (`ByteBuffer` objects) are never shareable. A local insert of such content into a shared buffer is refused by `admit` with an error, before the store changes. The 10,000-seed run tried 45,135 such inserts, and the store was unchanged after each refusal.

An encoding for raw bytes would work, but it would map variable-length GNU sequences to UTF-8 sequences of other lengths. Offsets would then need translation on every edit, which the CR stand-in avoids. Collaboration on binary data, or on files that hold raw bytes, is not a use case worth that cost. The error names the reason, so a user who needs it can convert the buffer first.

## Remote edits and Emacs semantics

A remote change enters the VM below `insdel.rs`, at the `Text::replace` level, through a new VM function that a later unit adds. The table lists what each Emacs mechanism does with a remote change, and why.

| Mechanism | Remote change | Why |
| --- | --- | --- |
| Markers | Move by the store's own rules, as for a local change of the same range | The store applies the change. See [Markers](#markers) |
| Point | Stays before text inserted at point | `replace_piece_checked` (text.rs:1263-1269) moves point past an insertion at point. The remote path needs a variant that keeps it, or two users typing at one place interleave their characters |
| Same-length change | Applied as `Op::Overwrite` | Remote `upcase-region` or `transpose-regions` keeps the local mark where it was. Without this, 5,182 of 12,000 markers ended on different positions, against 4,224 with it (1,000 seeds) |
| Text properties | Local only. Remote text arrives with none | Font-lock refontifies it after the change. Shared properties are a later unit that uses anchors |
| Overlays | Local only | Region, `hl-line`, and search highlights belong to one user |
| `buffer-read-only`, `read-only` property, narrowing | Do not block a remote change | A remote change is a fact, not a request. `Text::validate_range` (text.rs:1727) checks only character boundaries, and the store edit uses `Place::whole` (text.rs:343) |
| `before-change-functions`, `after-change-functions` | Run, with `neomacs-remote-change` bound to `t`. Errors are logged and do not stop the change | lsp-mode sends `didChange` from these hooks, and `syntax-ppss` flushes its cache from them. A change that stopped at one site would diverge from the others |
| A hook that edits the buffer during a remote batch | Refused | Mid-batch, the store has applied only part of what the replica already holds. A local change at that moment would be reported in the wrong coordinates |
| `deactivate-mark` | Not set | A collaborator's typing must not drop the local region |
| `buffer-undo-list` | No record for the remote change. Existing records are rebased | See [Undo](#undo) |

### Markers

Store markers do not converge across sites, and they should not have to. In the 10,000-seed run, 42,993 of 120,000 markers (36%) placed before the run ended on different positions at the two sites. The same positions held as replica anchors (`text::Buffer::anchor_at`) agreed at both sites in every seed.

The smallest case, seed 206 in 4 steps, shows the cause. A marker with insertion type `t` sits at position 3. Site 0 deletes the text around it, so its marker collapses to position 2. Site 1 inserts `a` nearby. At site 0, the `a` arrives at position 2, where the marker now sits, and the marker moves past it. At site 1, the marker was never at the insertion point, and the later deletion leaves it before the `a`. Each site moved its marker correctly for the changes it saw, in the order it saw them.

Emacs markers are positions that each site's own sequence of changes moves. Point, the mark, window starts, and process marks belong to one site, so they need sane movement and not agreement. Anything that must mean the same place at every site must be a `text::Anchor`. Zed does this for selections and diagnostics. Its `language::Operation::UpdateSelections` and `UpdateDiagnostics` carry anchors (zed `crates/language/src/buffer.rs:264-288`).

### Undo

A user must not undo a collaborator's edit. Zed gets this from its history. Only `Buffer::edit` pushes onto the undo stack (zed `crates/text/src/text.rs:880`), and `apply_ops` never does (text.rs:903). `Buffer::undo` then emits an `Operation::Undo` that cancels edits by their ids, so concurrent text from others survives.

neomacs keeps `buffer-undo-list`, because Doom's undo setup (undo-fu, `evil-undo`, vundo) reads and walks it directly. The remote path records no undo entries by construction. Undo records are made in `insdel.rs` (insdel.rs:545, insdel.rs:761, insdel.rs:802), above the `Text::replace` level where remote changes enter. The Lisp side needs one addition. After each remote change at position P that removes L bytes and inserts N, a Rust pass over `buffer-undo-list` rebases the position records:

- `(BEG . END)` moves like a range. A remote insert strictly inside it splits it into two records, so undo deletes only the local text.
- `(TEXT . POS)` and `(nil PROP VAL BEG . END)` move like positions. A position inside a remote deletion moves to the deletion's start.
- `(MARKER . ADJUSTMENT)`, `(t . TIME)`, and `(apply ...)` entries stay as they are.

Undo then makes ordinary local edits, which replicate like any other edit. Zed's `Operation::Undo` is the fallback if rebasing proves too fragile, at the cost of the undo packages above.

## Memory and lifetime

The replica keeps every operation and all deleted text. The prototype measured, with a counting allocator:

- 2.34 times the text size right after attaching (35.1 MiB for a 15 MiB text), on top of the store's own copy.
- 880 bytes kept per typing edit. 100,000 edits on a 15 MiB text grew the replica from 35 MiB to 119 MiB.
- Attaching took 12 ms for 15 MiB and 158 ms for 150 MiB.

Nothing inside `text::Buffer` bounds this, so the lifetime bounds it:

- **Created** when the user shares the buffer or joins a session. The host's replica gives its base text and operations, and a joiner builds its replica from them and replaces its store text with the replica's text. Replica ids start at 8, because `clock::ReplicaId` reserves 0 to 7 (zed `crates/clock/src/clock.rs:18-26`), and the base text belongs to id 0.
- **Dropped** when the user leaves the session, when the buffer is killed (`Text::clear`, text.rs:1010), or when the text changes object kind. `set-buffer-multibyte` builds a new object (`unibyte_storage`, buffer.rs:1420, and `multibyte_storage`, buffer.rs:1381), so it must refuse in a shared buffer. The `insert-file-contents` representation toggle (`fileio_set_multibyte_flag`, fileio.rs:410-458) acts only on empty buffers, so it must refuse in a shared buffer too.
- **Compacted** later. When every site has seen version V, all sites can rebuild their replicas from the text at V as a new base. That needs an agreement step in the protocol, so it is a later unit.

## What to do now

Nothing on the edit path needs to change today. These invariants keep the later feature a local change:

1. Every change to a multibyte buffer's text goes through the three `TextBody` funnel methods (text.rs:298-320). Only `text.rs` passes `Op::Insert`, `Op::Delete`, `Op::Overwrite`, or `Op::SetMultibyte` to the store, plus `bytes.rs` through the free functions for unibyte text. This holds today.
2. neomacs code under `crates/` never edits buffer text except through VM entry points (Lisp commands or `Text::replace*`). The terminal frontend must not keep its own editable copy of a buffer.
3. The unit of sharing is `TextBody`. New code must not split a text's edits across two bodies.
4. A new place that replaces a text wholesale or changes its object kind joins the detach list in [Memory and lifetime](#memory-and-lifetime).

One gap is open today. `TextBody::store_mut()` (text.rs:162) hands out `&mut StoreBuf`, so any VM code could call `apply` with a text op and skip the funnel. Every current caller uses it for markers, overlays, and properties only. A check encodes invariants 1 and 2. It prints nothing today, and it prints the offending line when someone adds a bypass (tried with a planted `b.apply(Op::Insert(ins), &mut place)` under `crates/neomacs/src/`):

```sh
! grep -rnE 'Op::(Insert|Delete|Overwrite|SetMultibyte)\b' vendor/romacs/crates crates --include='*.rs' \
	| grep -vE '^[^:]*romacs-store/|^[^:]*romacs-vm/src/text\.rs:|_tests\.rs:'
```

Run it from the repository root. Whoever owns `tools/` can add it to the repository's checks.

If neomacs ever adopts the store's `Store` and `Txn` (store.rs:170-211), a commit replaces the head buffer whole, without going through `TextBody`. The observer would then have to read `Txn::ops()` at commit. The VM does not use `Txn` today.

## What to do later

Each unit ends in a check. Do them in this order.

1. **Add the seam.** Add the `replica` field and the `TextReplica` calls to the three funnel methods. Check: the typing-insert benchmark through `Text::replace` shows no measurable difference with the field present and off, and romacs's tests pass.
2. **Write the replica adapter.** Put `text::Buffer`, the 0x1F mapping, and the UTF-8 gate behind `TextReplica` in a neomacs crate. Check: the convergence experiment, rewritten to drive the VM's `Text` instead of a bare store, passes 10,000 seeds, and each planted fault fails.
3. **Add the remote path.** Add a VM function that applies a remote change below `insdel.rs`, with the semantics in the table above. Check: ERT tests for a remote insert at point, into `read-only` text, and outside a narrowing, with the hook arguments `(BEG END OLD-LEN)` asserted.
4. **Rebase the undo list.** Check: site A types `hello`, site B inserts `XY` inside it, A undoes, and only A's characters go. The same test passes through `evil-undo` and undo-fu.
5. **Add join and leave.** Snapshot base text and operations, assign replica ids from 8, and detach on kill and on representation changes. Check: a site that joins mid-session converges with the others.
6. **Share positions as anchors.** Replicate collaborator cursors and selections as `text::Anchor`, as `language::Operation::UpdateSelections` does. Check: a collaborator's cursor stays on the same character at every site after concurrent edits.
7. **Compact history.** Rebuild replicas at a version every site has seen. Check: the memory probe stays bounded over 1,000,000 edits.

## Out of scope

This design names three areas and does not cover them:

- **Transport and protocol.** How operations travel between sites, and in what wire format. Zed's `language::proto::serialize_operation` (zed `crates/language/src/proto.rs:37`) is the reference for encoding `text::Operation`.
- **Presence and selections.** Who is in a session, and how their cursors render. Unit 6 covers only the anchor model.
- **Permissions.** Who may join, and who may edit or only read.

## What was not tested

- The prototype drives a bare romacs-store `Buffer`, not the VM. Change hooks, the undo rebase, point handling, and the refusal of hook edits during a remote batch are design only.
- Only two sites took part. Zed's CRDT is built for many sites, but this experiment did not run three or more.
- Text properties and overlays were absent from the experiment.
- The joiner flow, compaction, and any wire encoding were not built.
- The hook cost was measured in the prototype's copy of the funnel, not in the VM's `TextBody`.

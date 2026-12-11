# crates/romacs-vm/src/command_loop
GNU keyboard.c's command loop: the key reader (`read_key_sequence`,
`read_char`, `read_filtered_event`), the input stream it reads into (GNU's
KBOARD), one pass of `command_loop_1` (`step.rs`) and the turn pair
(`turn.rs`).

## Boundary
- Owns the reader, the step, the prologue, the turn pair and the input
  streams: keys, single-command start, raw keys and context cells (set A,
  Lisp-visible as `Fwd::Stream`; `forwarded.rs` owns their watcher classes).
  Hooks, `command-execute`, input methods, filters, translations, the waits,
  the echo and the error shells stay Lisp (`lisp/vm/keyboard.el`).
- Keymap lookups go through C1w's walk (`crates/romacs-vm/src/keymap/walk.rs`)
  and the active maps through `crates/romacs-vm/src/active_keymaps.rs`.

## Contracts
- Orchestration in the `crate::brand` style: no `Value` in a Rust local
  across a Lisp call. Each reading primitive pushes an activation
  (`stream::Act`) with its own result, pending write, walk and
  `KeyseqFrame`, traced and rewritten by the collector, so a read nested in
  its Lisp neither overwrites nor drains it.
- A leaf makes at most one write to a watched variable, as its last effect,
  in the Lisp port's order; `step` completes it before anything else runs.
- `Err(())` means an escape waits in `propagated_escape`. Every read leaves
  through `keyseq::read`'s exit: the end hooks once if the sequence started
  (the escape kept unless they make their own), then its frame popped.
- A turn closes on every exit: `romacs-turn-end` iff `owner--turn-start`
  returned (a hook that is still `ignore` is skipped, a void one starts
  nothing), then the step's typing end. Typing begins once per step and
  ends once, in the command's turn or else in the step.
- The step's and the prologue's own writes (`put`) tell no watcher, as
  GNU's C assigns them; a cell's go straight to the stream unless a world
  build tracks it.
- `Streams::store` is a stream's only writer (Rust privacy is the census).
  Everything goes to the mutator's current stream (`Vm::stream`); a cell's
  `let` restores the stream it was made on. Switching
  (`Vm::input_stream_select`) is refused while a read or a step runs.
- Follow maps are taken at GNU's three points only. `test_undefined` and the
  final remap reuse them only while no Lisp ran since and the first event
  had no position.
- When the contract of a Lisp helper the reader calls by name changes,
  add a fragment to `etc/romacs-runtime-epoch.d`.

## Tests
- `cargo test --profile gate --locked --offline -p romacs-vm --lib command_loop::`
- `tools/test-ert --file test/romacs/lisp/command-loop-tests.el`, and on GNU.
- The `gnu` target's `command_turn::`, `typing_receipts::`, `stream_cells::`
  and `set_a_variables::` rows, with nextest (a process a test).

## Traps
- `(t . E)` and `(no-record . E)` are decoded twice: by `read_char` for the
  queues, and by `idle.rs`'s `host_input` for an event a timer queued during
  the host wait (beta's rows).

## Decisions
- The reads are a field of their own, at rest (`Vm::reads`), not inside
  `InputStream`: only an image's root may hold at-rest fields.
- Writes to watched variables are requests right after the leaf that made
  them (`store`, `flush`), so their watchers run where the Lisp reader's
  `setq` ran them.

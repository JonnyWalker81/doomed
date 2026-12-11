# Architecture

Romacs is a Lisp machine emulator in Rust whose runtime is Emacs Lisp. Rust
provides object memory and collection, the evaluator and compiler, loading,
processes, and the display and input host; Lisp, GNU's and Romacs's own,
runs on it and carries commands and policy. It is a GPU GUI program plus
`--batch`; there is no TTY frontend.

## Bird's eye view

A key event reaches the binary (`crates/romacs-vm-gui`), which runs it in the
main VM as a host-parked turn (`crates/romacs-vm/src/park.rs`). Commands, ripe
timers and window-change hooks edit buffers in `romacs-store` under per-buffer
write claims (`crates/romacs-core/src/claims.rs`) and park off the native stack
at I/O waits so unrelated buffers stay responsive. At the end of a turn the VM
publishes an immutable frame snapshot; the binary lays it out with
`romacs-layout` and hands the scene to `romacs-display-runtime`, whose render
thread draws it with `romacs-renderer-wgpu`.

CPU-bound pure-Elisp batch work runs in pooled worker VMs (`isolate-spawn`)
over frozen snapshots. Always-present local engines (mail, documents, terminal,
spell) run in Rust, and stateful protocols, crash-prone runtimes or foreign
ecosystems (CEF browser, agent host, keeper, BEAM services) run out of process
over `AF_UNIX` sockets (`CONTRACT.md`).

## Where things are

| Looking for | Look in |
|---|---|
| The binary: GUI, `--batch`, the paint loop | `crates/romacs-vm-gui/src/main.rs` |
| The process that holds a session's descriptors and parents its children | `crates/romacs-keeper` |
| Records between Romacs's processes | `crates/romacs-record` |
| The allocator (jemalloc) | `crates/romacs-allocator` |
| Startup, loadup and the world image | `crates/romacs-vm-gui/src/startup.rs`, `loadup.rs`, `world.rs` |
| What a world image may hold | `crates/romacs-snapshot`, its derive in `crates/romacs-snapshot-derive` |
| One Lisp machine (`romacs_vm::Vm`) | `crates/romacs-vm/src/lib.rs` |
| The reader | `crates/romacs-vm/src/reader/` |
| The interpreter and its dispatch | `crates/romacs-vm/src/threaded.rs` |
| Garbage collection | `crates/romacs-vm/src/gc.rs`, `gc_mark.rs`; rooting types in `crates/romacs-brand` |
| Primitives (`defsubr!`) | `crates/romacs-vm/src/prims/`, one file per subject |
| Buffers, text and insertion | `crates/romacs-vm/src/buffer.rs`, `text.rs`, `insdel.rs` |
| The buffer store: versioned text, markers, properties, overlays, undo, transactions; owns each VM buffer's text, properties and marker positions | `crates/romacs-store` (no evaluator) |
| The editor core: turn, wait and buffer-claim types and pure editor modules | `crates/romacs-core` (no evaluator) |
| Windows, frames, the mode line | `crates/romacs-vm/src/window.rs`, `frame.rs`, `mode_line.rs` |
| Keymaps and the command loop | `crates/romacs-vm/src/keymap.rs`, `command.rs` |
| Regular expressions | `crates/romacs-regex` (GNU's regex-emacs.c, no evaluator) |
| JSON scanning and sorted compact copy | `crates/romacs-json` (no evaluator) |
| Spell checking: dictionaries, words, marks, the checking thread | `crates/romacs-vm/src/spell/` |
| Syntax tables and scanning | `crates/romacs-vm/src/syntax_scan.rs`, `syntax_index.rs` |
| Processes and timers | `crates/romacs-vm/src/subprocess.rs`, `crates/romacs-vm-gui/src/timers.rs` |
| Worker VMs (isolates) | `crates/romacs-vm/src/isolate.rs`, `crates/romacs-vm-gui/src/isolate_worker.rs` |
| Tree-sitter | `crates/romacs-vm/src/treesit/`, grammars in `crates/romacs-grammars` |
| What the VM and display exchange | `crates/romacs-display-protocol` |
| Layout | `crates/romacs-layout-input` (owned input), `crates/romacs-layout` (the pass) |
| Faces, themes, fonts | `crates/romacs-face`, `crates/romacs-font` |
| Drawing | `crates/romacs-display-runtime` (the render thread), `romacs-renderer-wgpu`, `romacs-scene` |
| Images | `crates/romacs-imaging` |
| Documents (PDF engine) | `crates/romacs-documents` |
| The browser helper, the one process that loads libcef | `crates/romacs-browser`; its records and runtime staging in `crates/romacs-browser-proto` |
| The browser's frames: DMA-BUF import into the renderer's device, and the thread that copies each paint | `crates/romacs-dmabuf`; `crates/romacs-display-runtime/src/browser_frames.rs` |
| The mode line's icon font, the logo | `crates/romacs-icon-font`, `crates/romacs-logo` |
| Agents (MCP relay, sessions) | `crates/romacs-mcp`, `lisp/agents/`; over a tailnet `crates/romacs-relay`; attachments' outgoing copies `crates/romacs-attach`; harness logs read as transcript pages `crates/romacs-vm/src/agent_log/` |
| Built-in mail: the index, search, sync and send daemon, and its UI | `crates/romacs-mail`, `lisp/mail/` |
| Remote machines: multiplexed binary RPC agent, Tailscale direct transport, push-invalidated cache, and UI | `crates/romacs-remote-proto`, `crates/romacs-remote`, `lisp/remote/` |
| External services: shared `CONTRACT.md` registry, private `AF_UNIX` NDJSON/JSON-RPC client, and `M-x romacs-services` UI | `lisp/session/romacs-service-core.el`, `lisp/session/romacs-service.el`, `lisp/session/romacs-service-socket.el`, `lisp/session/romacs-service-keeper.el`, `lisp/session/romacs-services-ui.el` |
| The Lisp | `lisp/` by subsystem, ours (GNU's files at GNU's paths; GNU's later changes: `tools/lisp-upstream`); Romacs's own directories and `lisp/packages/` in `lisp/bundled.json` |
| What a session loads, in order | `lisp/session/romacs-loadup-bootstrap.el` |
| Runtime data Lisp reads (`data-directory`) | `etc/` |
| Fonts, icons, desktop entry, branding | `assets/` |
| GNU's test suite, pinned | `test/gnu/` (pin and exclusions in `ledger/`); its runner crate `crates/romacs-gnu-tests` |
| Romacs's own test suites | `test/romacs/`: `lisp/` (ERT, `make check-MODULE`), `src/` (ERT on primitives), `romacs-test/` (`romacs-deftest`, `tools/test-elisp`) |
| Bundled packages' test suites | `test/packages/<name>/` (`make check`) |
| Benchmark inputs | `test/bench/` |
| Scripts and tools, with their tests | `tools/` (commands), `tools/lib/` (modules), `tools/tests/` |
| Test harness crates | `crates/romacs-infra` (isolated display sessions), `crates/romacs-gui-tests` (GUI scenarios), `crates/romacs-gui-oracle` (scene checks over captures), `crates/romacs-test-fonts` (pinned font fixtures), `crates/romacs-vm-test-build` and `crates/romacs-vm-gui-test-build` (test module lists made at build) |
| Decisions checks enforce | `ledger/`: pins, censuses, `divergences/` |
| Where Romacs differs from GNU, and why | `ledger/divergences/<ID>.md` |
| Packaging | `nix/`, `flake.nix`, `tools/package-release` |
| Documentation | `doc/` |

## Top level

Each top-level entry, and what it holds:

- `crates/`: the Rust packages, with upstream ones we carry patched under
  `crates/vendor/` (outside the workspace and our censuses); `lisp/`:
  Romacs's and GNU's Lisp; `etc/`: runtime data; `assets/`: fonts, icons,
  branding; `test/`: the test suites; `tools/`: commands and their modules;
  `ledger/`: decisions checks enforce; `doc/`: documentation; `nix/`:
  packaging; `lean/`: the Lake project for the Lean specs, whose sources sit
  beside their crate (`crates/romacs-store/lean/`).
- `Cargo.toml` and `Cargo.lock`: the workspace; `.cargo/`: Cargo and
  cargo-deny configuration; `.config/`: nextest; `rust-toolchain.toml`.
- `flake.nix` and `flake.lock`: the toolchain and packages.
- `Makefile`: the gates and Lisp checks; `.github/`: CI.
- `.dir-locals.el`: the repository's Emacs directory-local settings.
- `.gitattributes`, `.gitignore`, `README.md`, `AGENTS.md`,
  `ARCHITECTURE.md`, `CONTRACT.md` (the service boundary contract),
  `COPYING`, `NOTICE`.

A new top-level entry is named here; `tools/lib/smells.py` fails while one is
not.

## Invariants

- `romacs-vm` reaches the display only through `romacs-display-protocol`,
  the snapshot types of `romacs-layout-input` and the host traits; it depends
  on no renderer, layout engine, font, video or webview crate.
- `romacs-display-protocol`, `romacs-layout-input`, `romacs-layout`,
  `romacs-face`, `romacs-font` and `romacs-regex` hold no evaluator and are
  tested without a VM.
- `test/gnu/test/` is byte-identical to GNU's test suite at the pin, less
  its declared exclusions; `tools/check-derived` verifies it.
- A deliberate difference from GNU is one file in `ledger/divergences/`.

## Cross-cutting concerns

- **Checks:** `tools/check-derived` (derived files, pins, the smell and unsafe
  ratchets, the Python tests), `make gate-small` and `make gate-full` (Rust),
  `make check` (Lisp). AGENTS.md says how to work here.
- **Unsafe:** a `// SAFETY:` comment on every site; a new site declares
  itself with `UNSAFE(reason)`.
- **Smells:** each total held to the merge-base's by `tools/lib/smells.py`;
  a new instance is declared where it occurs. The top level holds only what
  the Top level section names.
- **GNU:** a source of behaviour, not of architecture.
- **Other languages:** the machine stays Rust and Emacs Lisp, one build with
  no foreign runtime. Another ecosystem (Pandoc, Python, the BEAM) comes in
  as an optional external service over a unix socket, or as a short C call
  through libffi (`crates/romacs-vm/src/foreign/`); Lisp stays the glue.
  `CONTRACT.md` is the contract such a service meets; the browser helper,
  the agent host, the keeper and `romacs-jabber` (Elixir/BEAM) are its working
  precedents.

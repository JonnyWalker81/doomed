# crates/romacs-vm/src/agent_log

Agent harnesses' own logs read as a chat's transcript, a page at a time:
the end first, the rest as the chat asks. Pure Rust, no evaluator; it only
reads files. Claude Code's project transcript is the one harness so far.

## Boundary

- It selects which lines a page shows, in the file's order, and the seams
  between them. What a line says stays the harness's Lisp adapter's to
  read (`lisp/agents/romacs-agent-claude-history.el`).
- It never writes. Every read is counted where it happens (`lines.rs`)
  and held to the fill's cap, but `journal::count_turns`'s one whole pass.

## Contracts

- `Transcript::open` reads one byte per log, before its end, and gives
  one hole over them all.
- The hole's token is the caller's, given to `open`, and stays: `fill`
  returns the page's items in the file's order and what is left of the
  hole under that token. Every fill takes or frames a line: headway.
- A page shows user and assistant lines, not meta or sidechain. It ends
  at a turn's start once it shows `Budget::lines`, else past twice as
  many, `Budget::bytes` shown or `Budget::scan` read, never between a call
  and its result in one turn. No fill reads past `Budget::cap`, prefetch
  included, and the cap is at least `Transcript::LARGE` + `HEAD`.
- A record longer than `Transcript::LARGE` (4 MiB), at any budget, is
  framed across fills; a 4 KiB head tells its kind: hidden, dropped; any
  other, one `Item::Large` row.
- `SeamKind::Earlier` comes before a conversation line, no result or
  progress, whose `parentUuid` is outside its window: the last link
  before it that begins one, and the results and progress lines since,
  held as a set. It claims nothing of what the user did. A compaction's
  boundary is a `SeamKind::Summarized` row. A seam sits at its line's
  offset, which places it; none is told across logs or past an unread
  record.
- A log's last line with no newline is passed over: `Page::torn` for an
  earlier log; `Page::writing` on every fill of a snapshot ending in it.

## Tests

- `cargo test -p romacs-vm --lib agent_log` and `--test all -- agent_log_`
  cover lines, records, pages, read bounds by `rchar`, every cut and random
  fill orders against hand-specified rows; every log is built by the test.
- `crates/romacs-vm/examples/agent_log_first_page.rs` times a log's first page.

## Traps

- Results name their call's line, in any order; old logs name `progress`.
- Reading up cannot see the line above a page's top: the hole keeps its
  check. An Up page ends with one held below a row only at the cap; a
  later fill tells it by offset, below rows already given.

## Decisions

- File order, not Claude Code's resume walk: the chat shows what the user
  saw stream, an abandoned turn stays above a seam, and one paging model
  fits every harness whose log is in its own order.
- Pages carry raw JSON lines, not chat events: the Lisp renderer draws
  each line on its own, so a message's blocks may fall on two pages.

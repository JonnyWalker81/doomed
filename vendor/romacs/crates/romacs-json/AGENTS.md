# crates/romacs-json

The shared byte scanner and the agent host's sorted compact copy.
The crate uses Rust standard-library types and has no evaluator dependency.

## Contracts

- A scanner owns its cursor and stack. Borrow the same input bytes for
  each call, at any address. Events give byte offsets.
- An error gives the cursor after GNU would have consumed its bytes.
  The prefix ends at the last token. Call `Scanner::finish` for a whole
  input with optional trailing JSON whitespace.
- Only nonempty containers spend scanner depth. The first 16 levels fit
  inline and deeper levels use a vector. The compact copy limits total
  nesting to 126, so a record around it reads back through serde_json.
- The scan checks number syntax. The copy refuses numbers outside finite
  f64 range and keeps all other scalar spellings except lone surrogate
  escapes. It sorts by decoded key bytes and keeps the last duplicate.

- `decode_string` is the crate's one escape decoder for its callers; the
  copy shares its walk. Its error positions count from the slice given.

## Tests

- `cargo test -p romacs-json` covers the scanner and compact contracts.
- `cargo test -p romacs-json --test fixtures -- --ignored` reads the
  20,000-line synthetic W1 and W2 payload sample named by
  `ROMACS_JSON_FIXTURE_SAMPLE`.
- `crates/romacs-json/examples/measure.rs` compares the whole synthetic
  corpora and measures individual payloads without the supervisor.

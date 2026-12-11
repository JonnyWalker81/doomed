# crates/romacs-vm/src/spell

Spell checking in process: hunspell dictionaries read by spellbook, the
words of a text, each text's marks across its edits, and the one thread
that loads dictionaries and checks.

## Boundary

- No evaluator and no buffer: text comes in as strings, positions are
  character offsets, and results leave as character ranges. Which words
  are shown, with what face, and when a check goes out belong to the VM;
  options and commands belong to the Lisp front end.
- One checker (spellbook) for every language. A second engine, or a
  subprocess per word, is the design this crate replaced.

## Contracts

- A word is asked only of the dictionaries of its script (`check`); a
  word in a script none covers is never flagged, so switching between
  languages never paints the other one.
- `Marks::edit` drops the marks and checked status an edit touches,
  adjacency included, and the spans of the job out that it touches; a
  landing paints only spans no edit touched while it ran.
- The thread (`service`) keeps every dictionary it loaded; a failed load
  is reported in each answer's `problems`, never as flagged words.
- A check's answer arrives in a `SpellAnswer` slot, plain data the VM's text
  holds (and a world image may copy), never a channel. A word accepted
  (`accept`) bumps `accepted()`, which every text compares to know its
  marks are stale.
- `Marks::edit` costs the errors after the edit, shifted in place, as
  the VM's other per-text indexes do.

## Tests

- `cargo test -p romacs-vm --lib spell` covers words, dictionaries, marks and the
  thread, over small dictionaries the tests write.

## Decisions

- spellbook over libhunspell: on en_US and polytonic el_GR they agree
  except hunspell's final-sigma lowercasing of capitals, and spellbook
  checks faster. Its n-gram suggestions are slow on el_GR, so they run
  only when the fast pass gives fewer than three (`check::suggest`).

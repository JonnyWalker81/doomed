# Lean abbreviations

`abbreviations.json` is the table of Lean's unicode abbreviations (`\to` for
→, `\N` for ℕ) that Lean's VS Code extension ships, imported unchanged from
https://github.com/leanprover/vscode-lean4 at commit
`1ff3e6b85da34f98ae40e5b7949c3b0480e57e32`, file
`lean4-unicode-input/src/abbreviations.json`. `lisp/lean/lean-input.el` reads it
to define the input method "Lean".

It is licensed under the Apache License 2.0, as the upstream repository has it
at that commit: `LICENSE`.

To take a newer table, replace the file with upstream's at a later commit and
update the commit above.

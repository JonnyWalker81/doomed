#!/usr/bin/env python3
"""Trim vendor/romacs/Cargo.toml to the vendored crates.

The vendored crates stay their own workspace, excluded from the neomacs root,
so their `workspace = true` keys resolve against upstream's tables. Cargo
ignores [profile] and [patch] outside the root workspace, so those move to the
neomacs root Cargo.toml by hand; here they are dropped.
usage: tools/trim-romacs-workspace.py vendor/romacs
"""
import re
import sys
from pathlib import Path

root = Path(sys.argv[1])
manifest = root / "Cargo.toml"
crates = [
    c for c in (root / "VENDORED_CRATES").read_text().split()
    if not c.startswith("crates/vendor")
]
text = manifest.read_text()

members = "members = [\n" + "".join(f'    "{c}",\n' for c in crates) + "]\n"
text = re.sub(r"(?ms)^members = \[.*?^\]\n", lambda _: members, text, count=1)
text = re.sub(r"(?ms)^default-members = \[.*?^\]\n", "", text, count=1)

# Drop whole top-level tables that only the root workspace may carry.
out, keep = [], True
for line in text.splitlines(keepends=True):
    m = re.match(r"^\[([^\]]+)\]", line)
    if m:
        keep = not re.match(r"(profile|patch|workspace\.metadata)\b", m.group(1))
    if keep:
        out.append(line)
manifest.write_text("".join(out).rstrip() + "\n")

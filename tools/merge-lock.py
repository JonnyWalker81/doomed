#!/usr/bin/env python3
"""Union the [[package]] entries of two Cargo.lock files into the first.

Seeds the neomacs lock with upstream romacs's pins; cargo prunes the entries
nothing uses on its next resolve. usage: merge-lock.py Cargo.lock other.lock
"""
import sys

def blocks(path):
    head, *pkgs = open(path).read().split("[[package]]\n")
    return head, pkgs

def key(b):
    f = dict(l.split(" = ", 1) for l in b.splitlines() if " = " in l and not l.startswith(" "))
    return f.get("name"), f.get("version"), f.get("source")

head, ours = blocks(sys.argv[1])
_, theirs = blocks(sys.argv[2])
seen = {key(b): b for b in ours}
for b in theirs:
    seen.setdefault(key(b), b if b.endswith("\n\n") else b + "\n")
pkgs = sorted(seen.values(), key=lambda b: key(b)[:2])
open(sys.argv[1], "w").write(head + "".join("[[package]]\n" + b for b in pkgs).rstrip() + "\n")

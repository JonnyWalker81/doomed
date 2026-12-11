#!/usr/bin/env python3
"""Restore GNU Emacs Lisp libraries that romacs's tree dropped and packages need.

usage: tools/restore-gnu-lisp.py GNU-LISP-DIR [--check] [--dest LISP-DIR]

Reads the roots in tools/gnu-lisp-restore.txt (GNU file names relative to
lisp/, without .el), adds every absent GNU file they `require' (closure),
copies each source into vendor/romacs/lisp at its GNU path, and writes
vendor/romacs/lisp/neomacs-restored-loaddefs.el: those files' sections of
GNU's loaddefs.el, which the batch bootstrap loads after romacs's own.
A file romacs already has is never touched; the files written are listed
in vendor/romacs/lisp/neomacs-restored.txt, and one a later run no longer
needs is deleted.  Idempotent.

GNU-LISP-DIR is an installed GNU Emacs 31 lisp/ directory (sources may be
.el.gz).  --check lists what would be restored and changes nothing.
--dest restores into another romacs lisp/ (a replay of the vendoring)
instead of vendor/romacs/lisp.
"""
import gzip, re, sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
ROMACS = REPO / "vendor/romacs/lisp"
ROOTS = REPO / "tools/gnu-lisp-restore.txt"
OUT = ROMACS / "neomacs-restored-loaddefs.el"
MANIFEST = ROMACS / "neomacs-restored.txt"  # the files this tool wrote: not romacs's own


def restored():
    return set(MANIFEST.read_text().split()) if MANIFEST.exists() else set()


def romacs_has(rel, ours):
    return rel not in ours and (ROMACS / f"{rel}.el").exists()


def read(path):
    return (gzip.open(path, "rt", encoding="utf-8", errors="surrogateescape") if path.suffix == ".gz"
            else open(path, encoding="utf-8", errors="surrogateescape")).read()


def gnu_sources(gnu):
    """GNU relpath (no .el) -> source path, and feature -> relpath."""
    files, provides = {}, {}
    for p in sorted(gnu.rglob("*.el*")):
        name = p.name
        if not (name.endswith(".el") or name.endswith(".el.gz")):
            continue
        rel = str(p.relative_to(gnu)).removesuffix(".gz").removesuffix(".el")
        files[rel] = p
        for feature in re.findall(r"^\(provide '([^\s()]+)", read(p), re.M):
            provides.setdefault(feature, rel)
    return files, provides


def closure(roots, files, provides, ours):
    todo, seen = list(roots), set()
    while todo:
        rel = todo.pop()
        if rel in seen or romacs_has(rel, ours):
            continue
        if rel not in files:
            sys.exit(f"restore-gnu-lisp: {rel} is no GNU file")
        seen.add(rel)
        text = read(files[rel])
        deps = [provides.get(f) for f in re.findall(r"\(require '([^\s()]+)\)", text)]
        # (load "NAME" ...) of a file in the same directory (calc's calc-loaddefs).
        here = rel.rsplit("/", 1)[0] + "/" if "/" in rel else ""
        deps += [here + n for n in re.findall(r'\(load "([^"/]+?)(?:\.el)?"', text) if here + n in files]
        todo += [d for d in deps if d and not romacs_has(d, ours)]
    return sorted(seen)


def loaddefs_sections(gnu, rels):
    """GNU loaddefs.el's sections for RELS, in GNU's order."""
    text = read(next(p for p in (gnu / "loaddefs.el.gz", gnu / "loaddefs.el") if p.exists()))
    parts = re.split(r"(?m)^(?=\f?\n?;;; Generated autoloads from )", text)
    keep = []
    for part in parts:
        m = re.match(r"\f?\n?;;; Generated autoloads from (\S+)\.el", part)
        if m and m.group(1) in rels:
            body = part.split("\n;;; End of scraped data", 1)[0]
            keep.append(body.rstrip() + "\n")
    return keep


def main():
    global ROMACS, OUT, MANIFEST
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    gnu, check = Path(sys.argv[1]), "--check" in sys.argv
    if "--dest" in sys.argv:
        ROMACS = Path(sys.argv[sys.argv.index("--dest") + 1]).resolve()
        OUT, MANIFEST = ROMACS / OUT.name, ROMACS / MANIFEST.name
    roots = [l.split("#")[0].strip() for l in ROOTS.read_text().splitlines()]
    roots = [r for r in roots if r]
    files, provides = gnu_sources(gnu)
    ours = restored()
    rels = closure(roots, files, provides, ours)
    sections = loaddefs_sections(gnu, set(rels))
    lines = sum(read(files[r]).count("\n") for r in rels)
    print(f"restore-gnu-lisp: {len(rels)} files ({lines} lines), {len(sections)} autoload sections")
    for r in rels:
        print(f"  {r}")
    for gone in sorted(ours - set(rels)):
        print(f"  - {gone} (no longer needed)")
    if check:
        return
    for gone in ours - set(rels):
        path = ROMACS / f"{gone}.el"
        path.unlink(missing_ok=True)
        # An empty directory left behind would still join load-path's subdirs.
        if path.parent != ROMACS and not any(path.parent.iterdir()):
            path.parent.rmdir()
    for r in rels:
        dst = ROMACS / f"{r}.el"
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_text(read(files[r]), encoding="utf-8", errors="surrogateescape")
    MANIFEST.write_text("".join(f"{r}\n" for r in rels))
    OUT.write_text(";;; neomacs-restored-loaddefs.el --- autoloads of the GNU libraries restored into romacs  -*- lexical-binding: t -*-\n"
                   ";; Generated by tools/restore-gnu-lisp.py from GNU Emacs's loaddefs.el; do not edit.\n\n"
                   + "\n".join(sections)
                   + "\n(provide 'neomacs-restored-loaddefs)\n", encoding="utf-8", errors="surrogateescape")


if __name__ == "__main__":
    main()

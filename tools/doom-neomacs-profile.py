#!/usr/bin/env python3
"""Give a Doom install synced by GNU Emacs a profile neomacs starts from.

usage: tools/doom-neomacs-profile.py EMACSDIR [--from MAJOR.MINOR] [--dry-run]

Doom keys its generated profile on the running Emacs's version: startup
reads EMACSDIR/.local/etc/@/init.MAJOR.MINOR.el, and straight builds into
.local/straight/build-EMACS-VERSION.  neomacs reports 32.0.50, so its files
are init.32.0.el and build-32.0.50, names no GNU Emacs 31 reads or writes.
This writes init.32.0.el from the profile GNU synced (the newest one, or
--from's), without the syncing Emacs's own Lisp directories, which Doom
bakes into the profile's load-path ahead of everything (neomacs has its own
on load-path), and links build-32.0.50 to the build directory that profile
loads packages from (neomacs loads every package from its source; it never
reads GNU's .elc).  Idempotent; rerun it after each `doom sync`.
"""
import argparse, re, sys
from pathlib import Path

NEOMACS_VERSION = "32.0"
NEOMACS_BUILD = "build-32.0.50"
EMACS_LISP_ROOT = re.compile(r"""'load-path "([^"]*)/share/emacs/[0-9.]+/lisp\b""")
BUILD_DIR = re.compile(r"/\.local/straight/(build-[0-9.]+)/")


def synced_profiles(profile_dir):
    """MAJOR.MINOR of each profile init file a GNU Emacs wrote, oldest first."""
    versions = []
    for init in profile_dir.glob("init.*.el"):
        m = re.fullmatch(r"init\.([0-9]+\.[0-9]+)\.el", init.name)
        if m and not init.is_symlink() and m.group(1) != NEOMACS_VERSION:
            versions.append(m.group(1))
    return sorted(versions, key=lambda v: tuple(map(int, v.split("."))))


def foreign_lisp_dirs(text):
    """A pattern for the syncing Emacs's own Lisp directories in TEXT: every
    load-path entry under the install that holds share/emacs/VERSION/lisp.
    Packages beside it (a nix emacs-packages-deps, say) stay: GNU loads them,
    some with a compiled module (jinx, vterm)."""
    roots = sorted(set(EMACS_LISP_ROOT.findall(text)))
    if not roots:
        return re.compile(r"(?!)")
    alternatives = "|".join(re.escape(root) for root in roots)
    return re.compile(r"""\(add-to-list 'load-path "(?:%s)/share/emacs/[^"]*"\) ?""" % alternatives)


def derive(emacsdir, source_version=None, dry_run=False):
    """Write neomacs's profile from GNU's SOURCE_VERSION one; return what was done."""
    emacsdir = Path(emacsdir)
    profile_dir = emacsdir / ".local/etc/@"
    versions = synced_profiles(profile_dir)
    if not versions:
        sys.exit(f"doom-neomacs-profile: no synced profile in {profile_dir}: run `doom sync` with GNU Emacs first")
    source_version = source_version or versions[-1]
    source = profile_dir / f"init.{source_version}.el"
    text = source.read_text(encoding="utf-8")
    foreign = foreign_lisp_dirs(text)
    builds = sorted(set(BUILD_DIR.findall(text)))
    if len(builds) != 1:
        sys.exit(f"doom-neomacs-profile: {source} names {len(builds)} straight build directories {builds}, expected one")
    target = profile_dir / f"init.{NEOMACS_VERSION}.el"
    link = emacsdir / ".local/straight" / NEOMACS_BUILD
    done = [f"{target} <- {source.name}, {len(foreign.findall(text))} GNU Lisp directories dropped",
            f"{link} -> {builds[0]}"]
    if not dry_run:
        if target.is_symlink():
            target.unlink()
        target.write_text(foreign.sub("", text), encoding="utf-8")
        if link.is_symlink() and str(Path(link.readlink())) != builds[0]:
            link.unlink()
        if not link.exists() and not link.is_symlink():
            link.symlink_to(builds[0])
    return done


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("emacsdir")
    ap.add_argument("--from", dest="source", help="the GNU profile's MAJOR.MINOR (default: the newest)")
    ap.add_argument("--dry-run", action="store_true", help="say what would be written, write nothing")
    a = ap.parse_args()
    for line in derive(a.emacsdir, a.source, a.dry_run):
        print(("would write " if a.dry_run else "") + line)


if __name__ == "__main__":
    main()

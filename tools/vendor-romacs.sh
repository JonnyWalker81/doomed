#!/usr/bin/env bash
# Copy the romacs Elisp VM's crate closure, Lisp tree and data into vendor/romacs.
# usage: tools/vendor-romacs.sh <path-to-romacs-checkout> <GNU-emacs-lisp-dir> [destination]
# The destination defaults to vendor/romacs; another one lets a check replay
# the whole vendoring and compare it with the tree in place.
set -euo pipefail
src=${1:?path to a romacs checkout}
tools="$(cd "$(dirname "$0")" && pwd)"
gnu_lisp=${2:?GNU Emacs lisp directory, e.g. .../share/emacs/31.2/lisp}
dst=${3:-"$tools/../vendor/romacs"}
crates=$(cd "$src" && cargo metadata --format-version 1 --locked | python3 -I -c '
import json,sys,os
m=json.load(sys.stdin)
pk={p["id"]:p for p in m["packages"]}
nodes={n["id"]:n for n in m["resolve"]["nodes"]}
# The VM, and the layout the terminal paints with.
roots=[i for i in m["workspace_members"] if pk[i]["name"] in ("romacs-vm","romacs-layout")]
seen=set();st=list(roots)
while st:
    i=st.pop()
    if i in seen: continue
    seen.add(i)
    st+=[d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] in (None,"build") for k in d["dep_kinds"])]
for i in sorted(seen):
    if pk[i]["source"] is None:
        print(os.path.relpath(os.path.dirname(pk[i]["manifest_path"]), m["workspace_root"]))
')
mkdir -p "$dst"
for c in $crates; do
  mkdir -p "$dst/$c"
  rsync -a --delete "$src/$c/" "$dst/$c/"
done
rsync -a --delete "$src/lisp/" "$dst/lisp/"
rsync -a --delete "$src/etc/" "$dst/etc/"
# Files outside the crate closure that its build scripts and include_str! read.
mkdir -p "$dst/assets" "$dst/crates/romacs-display-runtime/assets"
rsync -a --delete "$src/assets/icons/" "$dst/assets/icons/"
cp "$src/assets/wordmark.svg" "$dst/assets/"
cp "$src/crates/romacs-display-runtime/assets/window-icon.svg" "$dst/crates/romacs-display-runtime/assets/"
cp "$src"/{Cargo.toml,Cargo.lock,COPYING,NOTICE,ARCHITECTURE.md,rust-toolchain.toml} "$dst/"
(cd "$src" && git rev-parse HEAD) > "$dst/UPSTREAM_REV"
printf '%s\n' $crates > "$dst/VENDORED_CRATES"
python3 -I "$tools/trim-romacs-workspace.py" "$dst"
# neomacs's changes to the crates, made against UPSTREAM_REV, in order: the
# macOS port, then the terminal frontend's (cell painting, terminal
# identity), then what Doom needs of the VM and its Lisp
# (tools/doom-batch.py measures it), then world images on macOS (startup
# from a mapped heap), then the typing path's speed (romacs-perf.patch: the
# native `thing-at-point-looking-at' scan, regex point bounds, GNU's
# input_was_pending redisplay rule), then startup's (romacs-startup.patch:
# startup.el split where the init file ends so a session can resume there
# from an image, recorded builds that key a world on what init read, the
# grammar search's negative cache, and NEOMACS_LOAD_PROFILE's per-file
# timings), then GNU dynamic modules (romacs-modules.patch: emacs_env_31,
# module-load, module suffixes for load/require, user pointers and module
# functions as `Object::Module', which world images refuse), then daily
# workflows' (romacs-daily.patch: `features' and `top-level' not special
# as in GNU, overlay strings sharing a start shown in itree order, a C-g
# under `throw-on-input' an interrupt, callint's reading codes, calendar.el's
# `calendar-setup' for Org's date prompt). A failed
# apply means upstream moved under it: port
# the rejects, then regenerate that patch against the tree the ones before
# it leave.
for p in romacs-macos.patch romacs-tty.patch romacs-doom.patch romacs-world-macos.patch romacs-perf.patch romacs-startup.patch romacs-modules.patch romacs-daily.patch; do
  [ -s "$tools/$p" ] && patch -s -d "$dst" -p1 --forward < "$tools/$p"
done
# GNU libraries romacs dropped that Doom's packages require, copied from
# GNU Emacs's lisp directory (the bootstrap loads buff-menu and their autoloads).
python3 -I "$tools/restore-gnu-lisp.py" "$gnu_lisp" --dest "$dst/lisp"

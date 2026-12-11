#!/usr/bin/env bash
# Replay the whole vendoring into a scratch directory and compare it with
# vendor/romacs byte for byte: the patch files must reproduce the tree.
# usage: tools/vendor-replay-check.sh <path-to-romacs-checkout> <GNU-emacs-lisp-dir> <scratch-dir>
# Exits 0 when the trees match; prints each difference otherwise.
set -euo pipefail
tools="$(cd "$(dirname "$0")" && pwd)"
src=${1:?path to a romacs checkout}
gnu_lisp=${2:?GNU Emacs lisp directory}
scratch=${3:?scratch directory, emptied first}
rm -rf "$scratch"
"$tools/vendor-romacs.sh" "$src" "$gnu_lisp" "$scratch" > "$scratch.log" 2>&1
diff -rq --exclude target "$scratch" "$tools/../vendor/romacs" && echo "vendor replay: identical"

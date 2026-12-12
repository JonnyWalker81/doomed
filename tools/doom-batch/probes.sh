#!/usr/bin/env bash
# Run vm-probes.el under neomacs and GNU Emacs; print the diff (empty = parity).
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
probes="$repo/tools/doom-batch/vm-probes.el"
export ROMACS_RUNTIME_ROOT="${ROMACS_RUNTIME_ROOT:-$repo/vendor/romacs}"
# Both editors run in a home of their own: nothing of the user's (init
# files, caches, a world store) is read or written.
home="$(mktemp -d "${TMPDIR:-/tmp}/probes-home.XXXXXX")"
trap 'rm -rf "$home"' EXIT
export HOME="$home" XDG_CONFIG_HOME="$home/.config" XDG_CACHE_HOME="$home/.cache"
diff <("$repo/target/release/neomacs" --batch -l "$probes" 2>&1) <(emacs --batch -l "$probes" 2>&1) && echo "probes: parity with GNU"

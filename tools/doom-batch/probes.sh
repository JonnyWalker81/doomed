#!/usr/bin/env bash
# Run vm-probes.el under neomacs and GNU Emacs; print the diff (empty = parity).
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
probes="$repo/tools/doom-batch/vm-probes.el"
export ROMACS_RUNTIME_ROOT="${ROMACS_RUNTIME_ROOT:-$repo/vendor/romacs}"
diff <("$repo/target/release/neomacs" --batch -l "$probes" 2>&1) <(emacs --batch -l "$probes" 2>&1) && echo "probes: parity with GNU"

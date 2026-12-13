#!/usr/bin/env bash
# Install doomed for the current user: a pinned copy of the release binaries
# and a `doomed` launcher on PATH.
# usage: tools/install.sh [PREFIX]     (default ~/.local)
# Rerun after each rebuild.  The Lisp tree stays in this checkout.
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd -P)"
prefix="${1:-$HOME/.local}"
libexec="$prefix/share/doomed/bin"
cargo build --release -p doomed --manifest-path "$repo/Cargo.toml"
mkdir -p "$libexec" "$prefix/bin"
# Copy to a temporary name and rename, so a running doomed keeps its file.
for bin in doomed emacsclient; do
  cp "$repo/target/release/$bin" "$libexec/$bin.new"
  mv -f "$libexec/$bin.new" "$libexec/$bin"
done
cat > "$prefix/bin/doomed" <<LAUNCHER
#!/bin/sh
# Written by tools/install.sh.  emacsclient sits beside the binary, where
# with-editor looks first, and is not put on PATH.
export ROMACS_RUNTIME_ROOT="$repo/vendor/romacs"
exec "$libexec/doomed" "\$@"
LAUNCHER
chmod +x "$prefix/bin/doomed"
echo "installed $prefix/bin/doomed -> $libexec/doomed"

#!/usr/bin/env bash
# Install neomacs for the current user: a pinned copy of the release binaries
# and a `neomacs` launcher on PATH.
# usage: tools/install.sh [PREFIX]     (default ~/.local)
# Rerun after each rebuild.  The Lisp tree stays in this checkout.
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
prefix="${1:-$HOME/.local}"
libexec="$prefix/share/neomacs/bin"
cargo build --release -p neomacs --manifest-path "$repo/Cargo.toml"
mkdir -p "$libexec" "$prefix/bin"
# Copy to a temporary name and rename, so a running neomacs keeps its file.
for bin in neomacs emacsclient; do
  cp "$repo/target/release/$bin" "$libexec/$bin.new"
  mv -f "$libexec/$bin.new" "$libexec/$bin"
done
cat > "$prefix/bin/neomacs" <<LAUNCHER
#!/bin/sh
# Written by tools/install.sh.  emacsclient sits beside the binary, where
# with-editor looks first, and is not put on PATH.
export ROMACS_RUNTIME_ROOT="$repo/vendor/romacs"
exec "$libexec/neomacs" "\$@"
LAUNCHER
chmod +x "$prefix/bin/neomacs"
echo "installed $prefix/bin/neomacs -> $libexec/neomacs"

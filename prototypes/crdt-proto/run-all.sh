#!/bin/sh
# Rerun every result the design cites: sh run-all.sh > runs-final.txt 2>&1
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$(cd "$(dirname "$0")" && pwd)/target}"
cd "$(dirname "$0")"
cargo build --release --offline -q || exit 1
B=$CARGO_TARGET_DIR/release
echo "## push mode (observer on the funnel)"
$B/converge --seeds 10000 --steps 300 | tail -1
$B/converge --seeds 1000 --start 10000 --steps 2000 | tail -1
echo "## pull mode (replay of Buffer::since, diff resync past the log)"
PULL=1 $B/converge --seeds 2000 --steps 300 | tail -1
echo "## planted faults: each must fail"
for p in nomap echo drop; do $B/converge --seeds 200 --plant $p | head -1 | cut -c1-200; $B/converge --seeds 200 --plant $p | tail -1; done
echo "## store markers held to convergence (expected to fail)"
STRICT_MARKERS=1 $B/converge --seeds 200 | tail -1
echo "## remote same-length changes as delete+insert (marker divergence comparison)"
$B/converge --seeds 1000 --plant nooverwrite | tail -1
$B/converge --seeds 1000 | tail -1
echo "## hook cost"
uptime
$B/hookbench 15 21 3 | grep -v lap
$B/mapbench
$B/memprobe 15 100000

#!/usr/bin/env python3
"""Per-key paint budget of neomacs-doom: what one key costs in each part of a paint.

    python3 -I tools/bench/budget.py --keys j --n 100 [--file src] [--line 10000] [--editor neomacs-doom]

Runs the session twice, the same up to the keys: once with N keys, once with none, and
prints the difference of the session's NEOMACS_TTY_STATS counters divided by N, so startup
and the harness's own keys cancel out. Uses bench.py's adapters (sandboxed HOME, reaping).
Timings come from the binary's own clocks; a reportable latency is bench.py's.
"""
import argparse
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench as b  # noqa: E402


def session_stats(ad, ctx, file, line, keys):
    d = ctx.run_dir()
    sess, _ = b.open_file(ad, ctx, d, file)
    b.goto(sess, ad, line)
    events = []
    if keys:
        events, _ = b.event_loop(sess, keys, "budget")
    sess.close()
    text = sess.stats_text.decode(errors="replace")
    out = {}
    for tag in ("neomacs-stats", "neomacs-phases"):
        m = re.search(tag + r" ([^\r\n]*)", text)
        if m:
            out.update({k: float(v) for k, v in (kv.split("=") for kv in m.group(1).split())})
    return out, events


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--editor", default="neomacs-doom")
    ap.add_argument("--file", default="src")
    ap.add_argument("--keys", default="j")
    ap.add_argument("--n", type=int, default=100)
    ap.add_argument("--line", type=int, default=10000)
    a = ap.parse_args()
    import signal, atexit
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, b._on_signal)
    atexit.register(b.reap_all)
    b.reap_leftovers()
    corpus = b.gen_corpus(b.DEFAULT_CORPUS)
    ad = b.ADAPTERS[a.editor]
    ctx = b.Ctx(corpus, b.DEFAULT_WORK, f"budget-{a.editor}")
    key = ad.keys.get(a.keys, a.keys.encode())
    try:
        base, _ = session_stats(ad, ctx, a.file, a.line, [])
        with_keys, events = session_stats(ad, ctx, a.file, a.line, [key] * a.n)
    except b.Fail as e:
        print(f"budget: FAILED: {e}", flush=True)
        raise SystemExit(1)
    finally:
        for s in b.SESSIONS:
            s.close()
    fields = ["paints", "snapshot_ms", "visibility_ms", "fontify_ms", "bands_ms", "text_ms", "reuse_ms", "layout_ms", "render_ms", "bytes", "reused", "rebuilt", "texts", "bands", "carried", "dropped"]
    print(f"per key '{a.keys}' (n={a.n}, {a.file} line {a.line}; difference of a session with the keys and one without)")
    for f in fields:
        if f in base and f in with_keys:
            print(f"  {f:14s} {(with_keys[f] - base[f]) / a.n:10.3f}")
    if events:
        print(f"  last-byte p50 ms (one run; bench.py is the reportable number): {b.pct([e['last_ms']['20'] for e in events], 50):.2f}")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Lisp CPU profile of one benchmark action inside a live Doom session (neomacs-doom or emacs-doom).

    python3 -I tools/bench/profile.py open  --editor neomacs-doom --file src   # (find-file FILE) after startup
    python3 -I tools/bench/profile.py keys  --editor neomacs-doom --file src --keys j --n 100 --line 10000
    python3 -I tools/bench/profile.py insert --editor neomacs-doom --file src --n 100 --line 20000

Writes the aggregated profile (bench-profile.el) to --out and prints it. Uses bench.py's adapters,
so the session is the one the benchmark measures, with the same process-group reaping.
Profiles are taken in runs that are not reported: the profiler slows the work it samples.
"""
import argparse
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench as b  # noqa: E402

HELPER = os.path.join(os.path.dirname(os.path.abspath(__file__)), "bench-profile.el")


def lisp(sess, form):
    sess.send(b"\x07")
    sess.capture(quiet=0.2, first_timeout=0.3, timeout=3)
    sess.send(b"\x1b:" + form.encode() + b"\r")
    sess.settle(0.3, timeout=10)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("what", choices=["open", "keys", "insert"])
    ap.add_argument("--editor", default="neomacs-doom")
    ap.add_argument("--file", default="src")
    ap.add_argument("--keys", default="j")
    ap.add_argument("--n", type=int, default=100)
    ap.add_argument("--line", type=int, default=10000)
    ap.add_argument("--out", default=os.path.join(b.SCRATCH, "profile.txt"))
    ap.add_argument("--sample", type=float, default=0, help="also attach macOS `sample` for this many seconds during the keys")
    a = ap.parse_args()
    import signal, atexit
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, b._on_signal)
    atexit.register(b.reap_all)
    b.reap_leftovers()
    corpus = b.gen_corpus(b.DEFAULT_CORPUS)
    ad = b.ADAPTERS[a.editor]
    ctx = b.Ctx(corpus, b.DEFAULT_WORK, f"profile-{a.editor}")
    d = ctx.run_dir()
    if os.path.exists(a.out):
        os.remove(a.out)
    try:
        if a.what == "open":
            sess, _ = b.open_file(ad, ctx, d, "mid")     # a started, idle session
            path = ctx.copy_corpus(a.file, d)
            lisp(sess, f'(load "{HELPER}" nil t)')
            lisp(sess, "(bench-profile-start)")
            t0 = time.perf_counter()
            sess.send(b"\x1b:" + f'(find-file "{path}")'.encode() + b"\r")
            cap = sess.capture(tokens=(b"L000001", b"L000010"), quiet=0.3, timeout=300)
            print(f"find-file to paint: {(cap.chunks[cap.tok_idx][0] - t0) * 1e3:.0f} ms" if cap.ok else "file never painted")
            sess.settle_idle(timeout=120)
        else:
            sess, _ = b.open_file(ad, ctx, d, a.file)
            b.goto(sess, ad, a.line)
            lisp(sess, f'(load "{HELPER}" nil t)')
            lisp(sess, "(bench-profile-start)")
            if a.what == "insert":
                sess.send(ad.insert_on)
                sess.settle(0.3, timeout=5)
                keys = [bytes([ord("a") + i % 26]) for i in range(a.n)]
            else:
                keys = [ad.keys.get(a.keys, a.keys.encode())] * a.n
            sampler = None
            if a.sample:
                import subprocess
                sampler = subprocess.Popen(["/usr/bin/sample", str(sess.pid), str(int(a.sample)), "-mayDie", "-file", a.out + ".sample"],
                                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            events, extras = b.event_loop(sess, keys, a.what)
            if sampler:
                sampler.wait(timeout=a.sample + 60)
            print("p50 last-byte ms (profiled, not a reportable number):",
                  round(b.pct([e["last_ms"]["20"] for e in events], 50), 2), extras)
            if a.what == "insert":
                sess.send(ad.insert_off)
                sess.settle(0.4, timeout=5)
        lisp(sess, f'(bench-profile-stop "{a.out}")')
        b.wait_file(sess, a.out)
        print(open(a.out).read() if os.path.exists(a.out) else "no profile written")
    finally:
        for s in b.SESSIONS:
            s.close()


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Font-lock throughput in the Doom batch session: GNU Emacs vs neomacs.

    python3 -I tools/bench/fontlock.py run --emacs gnu --tag gnu
    python3 -I tools/bench/fontlock.py run --emacs neomacs --tag neo     # NEOMACS=... picks the binary
    python3 -I tools/bench/fontlock.py compare gnu neo                   # timings side by side + face diff

Runs tools/doom-batch/harness.el (strict, stages ac: Doom + the user's config, sandboxed
DOOM_* dirs) and then tools/bench/fontlock-bench.el, which opens the 40k-line corpus in
rustic-mode and times font-lock-ensure, one-window fontification and dd refontification.
Results land in --dir (default $FLB_DIR or <scratch>/flwork): TAG.tsv and TAG.tsv.faces-*.
"""
import argparse, importlib.util, os, statistics, subprocess, sys, time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
BENCH_EL = REPO / "tools/bench/fontlock-bench.el"
spec = importlib.util.spec_from_file_location("doom_batch", REPO / "tools/doom-batch.py")
db = importlib.util.module_from_spec(spec)
spec.loader.exec_module(db)


def run(a):
    out = Path(a.dir) / f"{a.tag}.tsv"
    for f in out.parent.glob(f"{a.tag}.tsv*"):
        f.unlink()
    db.setup()
    rec = Path(a.dir) / f"{a.tag}.records"
    env = db.env_for(a.emacs, rec, True, False, "ac")
    env.update(DOOM_HARNESS_PLANT=a.el, FLB_FILE=a.file, FLB_OUT=str(out), FLB_REPS=str(a.reps))
    if a.profile:
        env["FLB_PROFILE"] = a.profile
    t0 = time.monotonic()
    if a.profile and a.profile.startswith("sample-"):
        sample(a, env, out)
        return
    p = subprocess.run(["timeout", str(a.timeout)] + db.emacs_cmd(a.emacs), env=env, cwd=str(db.SANDBOX_HOME),
                       capture_output=True)
    print(f"{a.tag}: exit {p.returncode}, wall {time.monotonic() - t0:.1f}s")
    if rec.exists():
        for line in rec.read_text(errors="replace").splitlines():
            if line.startswith("error"):
                print("  harness:", line[:300])
    if a.profile and Path(f"{out}.profile").exists():
        print(Path(f"{out}.profile").read_text())
        return
    if not out.exists() or "done" not in out.read_text():
        print(p.stderr.decode(errors="replace")[-3000:])
        sys.exit(1)
    summary(out)


def sample(a, env, out):
    """Start the editor, wait (bounded) for its "ready" row, run macOS `sample` on it, then wait for it."""
    env["FLB_SAMPLE_S"] = str(a.sample_s + 10)
    with open(Path(a.dir) / f"{a.tag}.stderr", "wb") as err:
        proc = subprocess.Popen(db.emacs_cmd(a.emacs), env=env, cwd=str(db.SANDBOX_HOME),
                                stdout=subprocess.DEVNULL, stderr=err, start_new_session=True)
        try:
            deadline = time.monotonic() + 600
            while time.monotonic() < deadline and proc.poll() is None:
                if out.exists() and "ready" in out.read_text():
                    break
                time.sleep(0.5)
            else:
                raise SystemExit("editor never became ready")
            subprocess.run(["/usr/bin/sample", str(proc.pid), str(a.sample_s), "-mayDie", "-file", f"{out}.sample"],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=a.sample_s + 120)
            proc.wait(timeout=a.sample_s + 300)
        finally:
            if proc.poll() is None:
                os.killpg(proc.pid, 9)
    print(f"wrote {out}.sample")


def load(path):
    rows = [l.split("\t") for l in Path(path).read_text().splitlines()]
    info = [r for r in rows if r[0] == "info"]
    series = {"ensure": [float(r[2]) for r in rows if r[0] == "ensure"],
              "ensure.cpu": [float(r[4]) for r in rows if r[0] == "ensure"],
              "dd": [float(r[2]) for r in rows if r[0] == "dd"],
              "dd.cpu": [float(r[3]) for r in rows if r[0] == "dd"]}
    for kind in ("window", "windowsp"):
        per = {}
        for r in rows:
            if r[0] == kind:
                per.setdefault(int(r[1]), []).append(float(r[3]))
        series[kind] = [statistics.mean(v) for _, v in sorted(per.items())]   # mean over positions, per rep
        cpu = {}
        for r in rows:
            if r[0] == kind:
                cpu.setdefault(int(r[1]), []).append(float(r[4]))
        series[kind + ".cpu"] = [statistics.mean(v) for _, v in sorted(cpu.items())]
        for r in rows:
            if r[0] == kind:
                series.setdefault(f"{kind}@{r[2]}", []).append(float(r[3]))
    return info, series


def fmt(xs):
    return f"median {statistics.median(xs):9.2f}  range {min(xs):.2f}-{max(xs):.2f}  n={len(xs)}"


def summary(path):
    info, series = load(path)
    for r in info:
        print("  " + " | ".join(r[1:]))
    for name, xs in series.items():
        if xs:
            print(f"  {name:16s} ms  {fmt(xs)}")


def compare(a):
    d = Path(a.dir)
    for tag in (a.a, a.b):
        print(f"== {tag}")
        summary(d / f"{tag}.tsv")
    print("== face diff")
    bad = 0
    for fa in sorted(d.glob(f"{a.a}.tsv.faces-*")):
        fb = d / fa.name.replace(f"{a.a}.tsv", f"{a.b}.tsv", 1)
        la, lb = fa.read_text().splitlines(), fb.read_text().splitlines() if fb.exists() else None
        if lb is None:
            print(f"  {fb.name}: MISSING"); bad += 1; continue
        same = la == lb
        bad += not same
        print(f"  {fa.name.split('faces-')[1]:12s} {len(la):7d} runs  {'identical' if same else 'DIFFERS'}")
        if not same:
            p = subprocess.run(["diff", str(fa), str(fb)], capture_output=True, text=True)
            print("\n".join(p.stdout.splitlines()[:20]))
    print("faces: identical" if not bad else f"faces: {bad} files differ")
    sys.exit(1 if bad else 0)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    default_dir = os.environ.get("FLB_DIR", str(Path(os.environ.get("DOOM_RUNS", REPO.parent)).parent / "flwork"))
    r = sub.add_parser("run")
    r.add_argument("--emacs", choices=["gnu", "neomacs"], required=True)
    r.add_argument("--tag", required=True)
    r.add_argument("--reps", type=int, default=5)
    r.add_argument("--file", default=str(Path(default_dir).parent / "bench-corpus/src40k.rs"))
    r.add_argument("--timeout", type=int, default=1800)
    r.add_argument("--dir", default=default_dir)
    r.add_argument("--sample-s", type=int, default=15)
    r.add_argument("--el", default=str(BENCH_EL), help="the file to load after Doom (default: fontlock-bench.el)")
    r.add_argument("--profile", choices=["ensure", "window", "windowsp", "sample-ensure", "sample-window", "sample-first"], help="profile one step instead of timing")
    c = sub.add_parser("compare")
    c.add_argument("a"); c.add_argument("b")
    c.add_argument("--dir", default=default_dir)
    a = ap.parse_args()
    Path(a.dir).mkdir(parents=True, exist_ok=True)
    run(a) if a.cmd == "run" else compare(a)


if __name__ == "__main__":
    main()

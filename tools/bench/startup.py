#!/usr/bin/env python3
"""Time from launch to a usable screen, through a pty (tools/bench's harness).

usage: startup.py --editors nvim-user,neomacs-doom --runs 5 [--cases nofile,file] [--out FILE.json]

A run spawns the editor (with no file, or on a small file), waits for its
first screen with a mode line, then types `:` and waits for the `:` prompt
on the bottom row: the editor took a key. It reports, from the spawn:

- screen_ms: the paint that first showed the mode line;
- usable_ms: the paint that showed the `:` prompt;
- idle_s: until the process tree used under 20 ms of CPU in a second.

Editors run alternately, each run in a fresh directory, every editor with
HOME in that directory (neomacs-doom keeps tools/doom-tty.py's sandbox
HOME). `NEOMACS_STARTUP_ENV=K=V,...` adds variables to the neomacs runs
(for example ROMACS_WORLD=off).
"""
import argparse, json, os, re, select, shutil, statistics, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import bench as b  # noqa: E402

SMALL = "".join(f"line {i}: the quick brown fox\n" for i in range(1, 41))

# The mode line each editor draws once its config ran: doom-modeline's
# position (`1:0`, `Top`/`All`), lualine's mode name.
MODELINE = {
    "nvim-user": re.compile(r"NORMAL|\[Scratch\]"),
    "nvim-clean": re.compile(r"\d+,\d+\s+All|0,0-1"),
}
DOOM_MODELINE = re.compile(r"\d+:\d+|DOOM v\d")


def modeline(name):
    return MODELINE.get(name, DOOM_MODELINE)


def wait_screen(sess, pred, timeout):
    """Read until PRED(screen text) holds; the time of the read that made it so, or None."""
    end = time.perf_counter() + timeout
    while time.perf_counter() < end and not sess.eof:
        if not select.select([sess.fd], [], [], min(0.5, max(0.0, end - time.perf_counter())))[0]:
            continue
        try:
            d = os.read(sess.fd, 65536)
        except OSError:
            d = b""
        t = time.perf_counter()
        if not d:
            sess.eof = True
            break
        sess._handle(d, bytearray())
        if pred(sess.screen_text()):
            return t
    return None


def prompt_shown(txt):
    """The `:` prompt on the last row with text."""
    rows = [r for r in txt.split("\n") if r.strip()]
    return bool(rows) and rows[-1].startswith(":")


def env_for(ad, d):
    env = dict(ad.env_for(d))
    if ad.name.startswith("nvim"):
        env["HOME"] = d
    if ad.name.startswith("neomacs"):
        for kv in filter(None, os.environ.get("NEOMACS_STARTUP_ENV", "").split(",")):
            k, _, v = kv.partition("=")
            env[k] = v
    return env


def one(ad, d, case):
    path = None
    if case == "file":
        path = os.path.join(d, "small.txt")
        with open(path, "w") as f:
            f.write(SMALL)
    sess = b.Session(ad.argv(path), cwd=d, prompts=ad.startup_prompts, env=env_for(ad, d))
    try:
        rx = modeline(ad.name)
        want = (lambda txt: rx.search(txt) and "small.txt" in txt) if path else (lambda txt: rx.search(txt))
        t_screen = wait_screen(sess, want, 120)
        if t_screen is None:
            raise b.Fail("no mode line within 120 s; screen:\n" + sess.screen_text())
        sess.send(b":")
        t_usable = wait_screen(sess, prompt_shown, 60)
        if t_usable is None:
            raise b.Fail("`:` never showed its prompt; screen:\n" + sess.screen_text())
        sess.send(ad.esc)
        idle_s, idle = sess.settle_idle(timeout=60)
        sess.note_tree()
        return dict(screen_ms=(t_screen - sess.t_spawn) * 1e3, usable_ms=(t_usable - sess.t_spawn) * 1e3,
                    idle_s=idle_s + (t_usable - sess.t_spawn), reached_idle=idle, forbidden=sorted(sess.forbidden_seen))
    finally:
        sess.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--editors", default="nvim-user,neomacs-doom")
    ap.add_argument("--cases", default="nofile,file")
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--work", default=os.path.join(b.SCRATCH, "startup-work"))
    ap.add_argument("--out")
    a = ap.parse_args()
    editors = [b.ADAPTERS[n] for n in a.editors.split(",")]
    cases = a.cases.split(",")
    rows = []
    for run in range(a.runs):
        for case in cases:
            for ad in editors:
                d = os.path.join(a.work, f"{ad.name}-{case}-{run}")
                shutil.rmtree(d, ignore_errors=True)
                os.makedirs(d)
                try:
                    r = one(ad, d, case)
                    r.update(editor=ad.name, case=case, run=run, ok=True)
                except b.Fail as e:
                    with open(os.path.join(d, "failure.txt"), "w") as f:
                        f.write(str(e))
                    r = dict(editor=ad.name, case=case, run=run, ok=False, error=str(e).split("\n")[0], dump=os.path.join(d, "failure.txt"))
                rows.append(r)
                print(json.dumps(r), flush=True)
    print("\neditor          case    n failed  screen_ms p50 [min-max]     usable_ms p50 [min-max]")
    for ad in editors:
        for case in cases:
            rs = [r for r in rows if r["editor"] == ad.name and r["case"] == case and r["ok"]]
            fails = sum(1 for r in rows if r["editor"] == ad.name and r["case"] == case and not r["ok"])
            if not rs:
                print(f"{ad.name:15} {case:7} 0 FAILED {fails}")
                continue
            s = [r["screen_ms"] for r in rs]
            u = [r["usable_ms"] for r in rs]
            print(f"{ad.name:15} {case:7} {len(rs)} {fails:6}  {statistics.median(s):8.0f} [{min(s):.0f}-{max(s):.0f}]"
                  f"   {statistics.median(u):8.0f} [{min(u):.0f}-{max(u):.0f}]")
    if a.out:
        with open(a.out, "w") as f:
            json.dump(dict(system=b.system_info(), rows=rows), f, indent=1)


if __name__ == "__main__":
    try:
        main()
    finally:
        b.reap_all()

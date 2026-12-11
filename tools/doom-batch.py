#!/usr/bin/env python3
"""Load Doom Emacs plus a user config in batch and tally every failure.

usage: tools/doom-batch.py [--emacs neomacs|gnu] [--strict] [--plant]
                           [--stages ac] [--save NAME] [--compare NAME]

Runs tools/doom-batch/harness.el under neomacs (or GNU Emacs, the oracle)
against a private Doom install and prints a ranked tally of failures by
category: missing primitive, wrong arity, unsupported feature, void
function, void variable, signalled error, reader, crash.

Paths (environment, defaults beside this checkout):
  DOOM_EMACSDIR  the private Doom install       (<repo>/../doom-emacsdir)
  DOOM_HOME      the sandbox HOME, made here    (<repo>/../doom-home)
  DOOMDIR        the user config, read only     ($HOME/.doom.d)
  DOOM_RUNS      saved tallies                  (<repo>/../doom-runs)
  NEOMACS        the neomacs binary             (<repo>/target/release/neomacs)
  ROMACS_RUNTIME_ROOT  its Lisp tree            (<repo>/vendor/romacs)
"""
import argparse, collections, os, re, subprocess, sys, time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
HARNESS = REPO / "tools/doom-batch/harness.el"
PLANT = REPO / "tools/doom-batch/planted.el"
EMACSDIR = Path(os.environ.get("DOOM_EMACSDIR", REPO.parent / "doom-emacsdir"))
SANDBOX_HOME = Path(os.environ.get("DOOM_HOME", REPO.parent / "doom-home"))
DOOMDIR = Path(os.environ.get("DOOMDIR", Path.home() / ".doom.d"))
RUNS = Path(os.environ.get("DOOM_RUNS", REPO.parent / "doom-runs"))
# Doom keys its profile init file (init.MAJOR.MINOR.el) and straight build dir on the
# running Emacs's version; the profile on disk was synced by GNU 31.1.  neomacs is
# 32.0, the GNU oracle on PATH is 31.2.
SYNCED_VERSION = "31.1"
ALIAS_VERSIONS = ("32.0", "31.2")
NEOMACS_VERSION = "32.0"
FOREIGN_LISP_DIR = re.compile(r"""\(add-to-list 'load-path "[^"]*/share/emacs/(?:[0-9.]+/)?(?:lisp|site-lisp)(?:/[^"]*)?"\) ?""")
REAL_EMACSDIR = str(Path.home() / ".config/emacs") + "/"


def setup():
    """Idempotent: the sandbox HOME, and the profile init files rewritten to the private install."""
    (SANDBOX_HOME / ".config").mkdir(parents=True, exist_ok=True)
    # ~/.elisp: config.el puts it on load-path (prettier-js, keychain-environment, ...).
    # Read only, like DOOMDIR.  ~/Repositories/komodo, which config.el also loads,
    # holds no top-level .el file, so it is left out.
    links = [(SANDBOX_HOME / ".config/emacs", EMACSDIR), (SANDBOX_HOME / ".doom.d", DOOMDIR),
             (SANDBOX_HOME / ".elisp", Path.home() / ".elisp")]
    for link, target in links:
        if not link.is_symlink() or Path(os.readlink(link)) != target:
            if link.is_symlink():
                link.unlink()
            link.symlink_to(target)
    profile = EMACSDIR / ".local/etc/@"
    for init in sorted(profile.glob("init.*.el")):
        if init.name.endswith(".orig.el") or init.is_symlink() or init.name in [f"init.{v}.el" for v in ALIAS_VERSIONS]:
            continue
        orig = init.with_suffix(".orig.el")
        if not orig.exists():
            orig.write_bytes(init.read_bytes())
    for orig in sorted(profile.glob("init.*.orig.el")):
        text = orig.read_text(encoding="utf-8")
        text = text.replace(REAL_EMACSDIR, str(EMACSDIR) + "/").replace("~/.config/emacs/", str(EMACSDIR) + "/")
        orig.with_name(orig.name.replace(".orig.el", ".el")).write_text(text, encoding="utf-8")
    # neomacs reads the GNU 31.1 profile: it loads every package from source (the VM
    # never reads GNU .elc), so the 31.1 build tree serves it unchanged.
    synced = (profile / f"init.{SYNCED_VERSION}.el").read_text(encoding="utf-8")
    for version in ALIAS_VERSIONS:
        init = profile / f"init.{version}.el"
        if version == NEOMACS_VERSION:
            # Doom bakes the syncing Emacs's own Lisp directories into the profile's
            # load-path, ahead of everything (`doom--startup-vars').  A profile synced
            # by neomacs would name romacs's tree there, which is on load-path already.
            if init.is_symlink():
                init.unlink()
            init.write_text(FOREIGN_LISP_DIR.sub("", synced), encoding="utf-8")
        elif not init.exists():
            init.symlink_to(f"init.{SYNCED_VERSION}.el")
    build = EMACSDIR / ".local/straight/build-32.0.50"
    if not build.exists():
        build.symlink_to(f"build-{SYNCED_VERSION}")


def results_file(emacs):
    return RUNS / f"daily-{emacs}.tsv"


def env_for(emacs, out, strict, plant, stages):
    env = dict(os.environ)
    env.update(HOME=str(SANDBOX_HOME), EMACSDIR=str(EMACSDIR) + "/", DOOMDIR=str(SANDBOX_HOME / ".doom.d") + "/",
               DOOM_HARNESS_OUT=str(out), DOOM_HARNESS_STRICT="1" if strict else "0",
               DOOM_HARNESS_STAGES=stages, DOOM_HARNESS_RESULTS=str(results_file(emacs)))
    env.pop("DOOMPROFILE", None)
    if plant:
        env["DOOM_HARNESS_PLANT"] = str(PLANT)
    else:
        env.pop("DOOM_HARNESS_PLANT", None)
    if emacs == "neomacs":
        env.setdefault("ROMACS_RUNTIME_ROOT", str(REPO / "vendor/romacs"))
    return env


NEOMACS = Path(os.environ.get("NEOMACS", REPO / "target/release/neomacs"))  # ROMACS_RUNTIME_ROOT picks its Lisp tree


def emacs_cmd(emacs):
    if emacs == "gnu":
        return ["emacs", "--batch", "-l", str(HARNESS)]
    return [str(NEOMACS), "--batch", "-l", str(HARNESS)]


def gnu_subrs():
    """Names of GNU Emacs's primitives (the oracle's subrs), cached."""
    cache = RUNS / "gnu-subrs.txt"
    if not cache.exists():
        RUNS.mkdir(parents=True, exist_ok=True)
        subprocess.run(["emacs", "--batch", "--eval",
                        f'(let (l) (mapatoms (lambda (s) (when (and (fboundp s) (subr-primitive-p (symbol-function s))) (push (symbol-name s) l)))) (with-temp-file "{cache}" (insert (string-join l "\\n"))))'],
                       check=True, capture_output=True)
    return set(cache.read_text().split())


UNSUPPORTED = re.compile(r"not supported|unsupported|not available|not implemented|inotify|file-notify|isolate", re.I)


def classify(sym, data, subrs):
    """(category, key) for an error symbol and its printed data."""
    first = re.match(r"\(\s*([^\s()]+)", data or "")
    head = first.group(1) if first else ""
    if sym == "void-function":
        return ("missing primitive" if head in subrs else "void function", head)
    if sym == "wrong-number-of-arguments":
        return ("wrong arity", re.sub(r"#<[^>]*>", "#<fn>", data)[:120])
    if sym == "void-variable":
        return ("void variable", head)
    if sym in ("invalid-read-syntax", "end-of-file") or data == "read":
        return ("reader", data[:120])
    if UNSUPPORTED.search(data or ""):
        return ("unsupported feature", data[:160])
    norm = re.sub(r'"/[^"]*"', '"<path>"', data or "")
    return ("signalled error", f"{sym} {norm[:160]}")


def run(emacs, strict, plant, stages, timeout):
    setup()
    RUNS.mkdir(parents=True, exist_ok=True)
    out = RUNS / f"records-{emacs}-{'strict' if strict else 'tolerant'}.tsv"
    out.unlink(missing_ok=True)
    results_file(emacs).unlink(missing_ok=True)
    start = time.monotonic()
    try:
        proc = subprocess.run(emacs_cmd(emacs), env=env_for(emacs, out, strict, plant, stages),
                              capture_output=True, timeout=timeout, cwd=str(SANDBOX_HOME))
        code, stderr = proc.returncode, proc.stderr.decode("utf-8", "replace")
    except subprocess.TimeoutExpired as e:
        code, stderr = "timeout", (e.stderr or b"").decode("utf-8", "replace")
    wall = time.monotonic() - start
    (RUNS / f"stderr-{emacs}.txt").write_text(stderr)
    records = []
    if out.exists():
        for line in out.read_text(encoding="utf-8", errors="replace").splitlines():
            f = line.split("\t")
            records.append(f + [""] * (8 - len(f)))
    return records, code, stderr, wall


def tally(records, code, stderr, subrs):
    failures = []  # (category, key, record)
    for r in records:
        kind, stage, file, form, sym, data, loading, bt = r[:8]
        if kind == "error":
            cat, key = classify(sym, data, subrs)
            failures.append((cat, key, r))
    if not any(r[0] == "end" for r in records):
        tail = " | ".join(stderr.strip().splitlines()[-3:])
        failures.append(("crash", f"exit {code}: {tail[:200]}", ["crash", "", "", "", "", tail, "", ""]))
    return failures


def report(failures, records, code, wall, label):
    start = next((r for r in records if r[0] == "start"), None)
    print(f"== {label}: {start[2] if start else '?'} ({start[3] if start else '?'}), exit {code}, wall {wall:.2f}s")
    for r in records:
        if r[0] == "stage":
            print(f"   stage {r[1]} {r[2]}: {r[3]}s")
        if r[0] == "info":
            print(f"   {r[2]}: {r[3]}")
        if r[0] == "skipped":
            print(f"   skipped for safety: {r[2]}")
    by_cat = collections.Counter(c for c, _, _ in failures)
    print(f"   {len(failures)} failures: " + ", ".join(f"{n} {c}" for c, n in by_cat.most_common()))
    groups = collections.defaultdict(list)
    for cat, key, r in failures:
        groups[(cat, key)].append(r)
    for (cat, key), rs in sorted(groups.items(), key=lambda kv: -len(kv[1])):
        r = rs[0]
        print(f"{len(rs):4d}  [{cat}] {key}")
        print(f"        first: stage {r[1]} {Path(r[2]).name if r[2] else ''} :: {r[3][:110]}")
        if r[6]:
            print(f"        loading: {r[6]}")
        if r[7]:
            print(f"        bt: {r[7][:220]}")
    return groups


def daily_report(emacs):
    """Stage d's results beside GNU's from its last run (`--emacs gnu --stages acd`)."""
    def read(name):
        f = results_file(name)
        if not f.exists():
            return {}
        return dict(line.split("\t", 1) for line in f.read_text(encoding="utf-8").splitlines() if "\t" in line)
    ours, gnu = read(emacs), read("gnu")
    print(f"== daily packages ({emacs} vs gnu)")
    for name, value in ours.items():
        same = "same" if gnu.get(name) == value else ("NO GNU RESULT" if name not in gnu else "DIFFERS")
        print(f"   {name}: {same}\n      {emacs}: {value[:300]}")
        if same == "DIFFERS":
            print(f"      gnu: {gnu[name][:300]}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--emacs", choices=["neomacs", "gnu"], default="neomacs")
    ap.add_argument("--strict", action="store_true", help="plain load: a failure aborts its file (gate verdicts)")
    ap.add_argument("--plant", action="store_true", help="also load planted failures")
    ap.add_argument("--stages", default="ac")
    ap.add_argument("--timeout", type=int, default=900)
    ap.add_argument("--save", help="save the tally as RUNS/NAME.tsv")
    ap.add_argument("--compare", help="print N before (RUNS/NAME.tsv) and M after")
    a = ap.parse_args()
    subrs = gnu_subrs()
    records, code, stderr, wall = run(a.emacs, a.strict, a.plant, a.stages, a.timeout)
    failures = tally(records, code, stderr, subrs)
    groups = report(failures, records, code, wall, a.emacs)
    if "d" in a.stages:
        daily_report(a.emacs)
    if a.save:
        with open(RUNS / f"{a.save}.tsv", "w") as f:
            for (cat, key), rs in groups.items():
                f.write(f"{len(rs)}\t{cat}\t{key}\n")
    if a.compare:
        before = {}
        for line in (RUNS / f"{a.compare}.tsv").read_text().splitlines():
            n, cat, key = line.split("\t", 2)
            before[(cat, key)] = int(n)
        after = {k: len(v) for k, v in groups.items()}
        print(f"== {sum(before.values())} failures before ({a.compare}), {sum(after.values())} after")
        for k in sorted(set(before) | set(after), key=lambda k: -max(before.get(k, 0), after.get(k, 0))):
            if before.get(k, 0) != after.get(k, 0):
                print(f"   {before.get(k, 0):4d} -> {after.get(k, 0):4d}  [{k[0]}] {k[1][:120]}")
    sys.exit(0 if not failures else 1)


if __name__ == "__main__":
    main()

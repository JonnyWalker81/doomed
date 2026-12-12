#!/usr/bin/env python3
"""Does a Doom session restored from the init world behave as a fresh start?

neomacs keeps the state Doom's startup leaves as an image (the init world,
crates/neomacs/src/tty/init_world.rs) and restores it on later starts.
This drives Doom sessions (tools/doom-tty.py's sandbox, a private world
store) with a site-start file of its own ahead of the sandbox's (the
planted-config-error check's mechanism: a Lisp file startup loads), which
sets a marker and reads an environment variable, and asserts what each
start must see:

- cold: no image yet, a normal start; a builder makes one;
- warm: restored, the marker and the command line's file;
- the minibuffer history a session saved: in the next restored session;
- another directory, another file and another terminal size: restored,
  with that directory, that file and that size;
- an environment variable the config reads, changed: not restored (the
  image is keyed on the environment), the new value; then restored;
- the startup file edited: the image is stale, not restored, the new
  marker; then restored with it.

It also asserts that the image's manifest names every file of the user's
config Doom loaded (~/.doom.d, read only here), so an edit there stales
the image the same way.

`--planted-failure` makes the store lie: the manifest is rewritten to
claim the edited file's content, so the stale image is restored. The
check must then fail (exit 1).

    DOOM_EMACSDIR=... DOOM_HOME=... DOOM_RUNS=... tools/tty-check/init_world_check.py [--planted-failure]
"""

import argparse
import fcntl
import glob
import hashlib
import json
import os
import shutil
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import tty_check as t  # noqa: E402
from tty_check import Failed  # noqa: E402
import doom_check as dc  # noqa: E402

WORK = os.path.join(t.SCRATCH, "init-world")
STORE = os.path.join(WORK, "store")
SITE = os.path.join(WORK, "site")
MARK = ";; init_world_check marker\n"


def config_with(marker):
    """The check's startup file, setting MARKER."""
    path = os.path.join(SITE, "site-start.el")
    with open(path, "w") as f:
        f.write(f'(setq neomacs-check-marker "{marker}")\n'
                '(setq neomacs-check-env (getenv "NEOMACS_CHECK_VALUE"))\n'
                ';; then the sandbox\'s own (tools/doom-tty/site-start.el)\n'
                '(let ((load-path (remove (directory-file-name (file-name-directory load-file-name)) load-path)))\n'
                '  (load "site-start" t t))\n')
    return path


def setup():
    shutil.rmtree(WORK, ignore_errors=True)
    os.makedirs(STORE)
    os.makedirs(SITE)
    for d in ("dir1", "dir2"):
        os.makedirs(os.path.join(WORK, d))
        with open(os.path.join(WORK, d, f"{d}.txt"), "w") as f:
            f.write(f"{d} text\n")


def config_keyed():
    """Every file of the user's config Doom loaded is a record of the image."""
    read = set()
    for manifest in glob.glob(os.path.join(STORE, "*.json")):
        m = json.load(open(manifest))
        if any("consumer neomacs-init" == line for line in m.get("recipe", [])):
            read |= {os.path.realpath(r["path"]) for r in m.get("records", []) if r.get("kind") == "file-read"}
    doomdir = dc.doom_tty.batch.DOOMDIR
    config = {os.path.realpath(os.path.join(doomdir, n)) for n in ("init.el", "config.el")}
    missing = sorted(config - read)
    if missing:
        raise Failed(f"the image's manifest does not record {missing}")
    print(f"PASS config keyed: {len(read)} files read, the user's init.el and config.el among them", flush=True)


def builders_idle(timeout=300):
    """Wait until no builder holds a world's lock in the store."""
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        busy = 0
        for path in glob.glob(os.path.join(STORE, "*.lock")):
            with open(path) as f:
                try:
                    fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    fcntl.flock(f, fcntl.LOCK_UN)
                except BlockingIOError:
                    busy += 1
        if not busy:
            return
        time.sleep(1)
    raise Failed("a world builder still runs after 300 s")


def session(directory, name, extra=None, cols=120, rows=36, lisp=None):
    """A Doom session started in DIRECTORY on NAME; what it reports, and
    what LISP (evaluated after) returns."""
    sandbox = dc.doom_tty.environment("neomacs")["EMACSLOADPATH"]
    env = {"EMACSLOADPATH": f"{SITE}:{sandbox}", "NEOMACS_WORLD_STORE": STORE}
    env.update(extra or {})
    cwd = os.getcwd()
    os.chdir(os.path.join(WORK, directory))
    try:
        d = dc.Doom("neomacs", [name], env, size=(cols, rows))
    finally:
        os.chdir(cwd)
    try:
        got = d.lisp('(list (bound-and-true-p neomacs-init-world-restored) (bound-and-true-p neomacs-check-marker) '
                     '(bound-and-true-p neomacs-check-env) (abbreviate-file-name default-directory) '
                     '(mapconcat (lambda (w) (file-name-nondirectory (or (buffer-file-name (window-buffer w)) ""))) (window-list) "") (frame-width) (frame-height) (bound-and-true-p doom-modeline-mode))')
        if lisp:
            return got, d.lisp(lisp)
    finally:
        d.close()
    return got


def expect(label, got, restored, marker, directory, name, env=None, size=(120, 36)):
    want = (f'({"t" if restored else "nil"} "{marker}" {json.dumps(env) if env else "nil"} '
            f'"{os.path.join(WORK, directory).replace(os.path.expanduser("~"), "~")}/" "{name}" {size[0]} ')
    if not got.startswith(want) or not got.rstrip().endswith(" t)"):
        raise Failed(f"{label}: got {got.strip()}\n  want {want}... t)")
    print(f"PASS {label}: {got.strip()}", flush=True)


def forge(marker):
    """The planted failure: the init world's manifest claims config.el has
    MARKER's content, as a store that missed the edit would."""
    path = config_with(marker)
    data = open(path, "rb").read()
    for manifest in glob.glob(os.path.join(STORE, "*.json")):
        m = json.load(open(manifest))
        changed = False
        for r in m.get("records", []):
            if r.get("kind") == "file-read" and r.get("path") == path:
                r["result"] = {"len": len(data), "sha256": hashlib.sha256(data).hexdigest()}
                changed = True
        if changed:
            os.chmod(manifest, 0o600)
            with open(manifest, "w") as f:
                json.dump(m, f)
            os.chmod(manifest, 0o400)


def run_checks(planted):
    setup()
    config_with("A")
    expect("cold start", session("dir1", "dir1.txt"), False, "A", "dir1", "dir1.txt")
    builders_idle()
    expect("warm start", session("dir1", "dir1.txt"), True, "A", "dir1", "dir1.txt")
    config_keyed()
    if planted:
        forge("B")
        expect("startup file edited (planted: manifest forged)", session("dir1", "dir1.txt"), False, "B", "dir1", "dir1.txt")
        return
    # A session's history (savehist, a file every session rewrites, which
    # the image is not keyed on) reaches the next restored session.
    got, saved = session("dir1", "dir1.txt", lisp='(progn (add-to-history (quote minibuffer-history) "neomacs-check-history") '
                         '(savehist-save) (bound-and-true-p savehist-mode))')
    expect("warm start, history saved", got, True, "A", "dir1", "dir1.txt")
    if not saved.startswith("t"):
        raise Failed(f"savehist-mode is off in Doom: {saved}")
    got, history = session("dir2", "dir2.txt", cols=100, rows=30, lisp='(and (member "neomacs-check-history" minibuffer-history) t)')
    expect("other directory, file and size", got, True, "A", "dir2", "dir2.txt", size=(100, 30))
    if not history.startswith("t"):
        raise Failed("the last session's history is not in the restored session's")
    print("PASS history: the last session's minibuffer history is restored", flush=True)
    expect("environment changed", session("dir1", "dir1.txt", {"NEOMACS_CHECK_VALUE": "x"}), False, "A", "dir1", "dir1.txt", env="x")
    builders_idle()
    expect("environment kept", session("dir1", "dir1.txt", {"NEOMACS_CHECK_VALUE": "x"}), True, "A", "dir1", "dir1.txt", env="x")
    config_with("B")
    expect("startup file edited", session("dir1", "dir1.txt"), False, "B", "dir1", "dir1.txt")
    builders_idle()
    expect("startup file edited, rebuilt", session("dir1", "dir1.txt"), True, "B", "dir1", "dir1.txt")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--planted-failure", action="store_true")
    parser.add_argument("--keep", action="store_true", help="keep the private store")
    args = parser.parse_args()
    try:
        run_checks(args.planted_failure)
        ok = True
    except Failed as e:
        print(f"FAIL {e}", flush=True)
        ok = False
    finally:
        builders_idle()
        if not args.keep:
            shutil.rmtree(STORE, ignore_errors=True)
    print("init-world check:", "PASS" if ok else "FAIL")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()

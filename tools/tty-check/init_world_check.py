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
  marker; then restored with it;
- a real session: doom_check's workflows (evil, easymotion, leader, M-x,
  windows, magit, a commit, org, corfu, quit) in a restored session, which
  writes Doom's state files as it works and exits (savehist, recentf,
  transient's history, treemacs, org-persist, undo-fu-session...), and a
  new file in Doom's cache directory; the next session is restored all the
  same, and sees what the last one saved: its minibuffer history, its
  transient history, its recent files, the TODO it set in Org and the
  commit it made.

It also asserts that the image's manifest names every file of the user's
config Doom loaded (~/.doom.d, read only here), so an edit there stales
the image the same way.

`--planted-failure` makes the store lie: the manifest is rewritten to
claim the edited file's content, so the stale image is restored.
`--planted-failure stale-state` puts the state files the real session
wrote back as they were before it, as a restored session that never
refreshed the image's copy of them would see them. Either way the check
must fail (exit 1).

    DOOM_EMACSDIR=... DOOM_HOME=... DOOM_RUNS=... tools/tty-check/init_world_check.py [--planted-failure [stale-state]]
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
    listed = os.path.join(str(dc.doom_tty.batch.SANDBOX_HOME), ".cache/neomacs/preload-features.el")
    if os.path.exists(listed):
        os.remove(listed)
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
        if isinstance(lisp, list):
            return got, [d.lisp(expr, timeout=60) for expr in lisp]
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


REAL_WORKFLOWS = ("startup", "evil", "easymotion", "leader", "m-x", "windows", "magit", "magit-commit", "org", "corfu", "quit")
# The state files the real session writes that a planted failure puts back.
STATE_FILES = (".local/cache/savehist", ".local/cache/recentf", ".local/etc/transient/history")


def real_session(planted):
    """A working session in a restored image, then the next session: restored,
    and seeing what the working one saved."""
    emacsdir = str(dc.doom_tty.batch.EMACSDIR)
    saved = {}
    if planted:
        for rel in STATE_FILES:
            path = os.path.join(emacsdir, rel)
            saved[path] = open(path, "rb").read() if os.path.exists(path) else None
    root = dc.project("neomacs")
    notes = os.path.join(root, "notes.org")
    # The sandbox's state files outlive a run: this run's own marks.
    nonce = f"neomacs-check-{os.getpid()}-{int(time.time())}"
    recent = os.path.join(WORK, "dir1", f"{nonce}.txt")
    with open(recent, "w") as f:
        f.write("recent\n")
    sandbox = dc.doom_tty.environment("neomacs")["EMACSLOADPATH"]
    env = {"EMACSLOADPATH": f"{SITE}:{sandbox}", "NEOMACS_WORLD_STORE": STORE}
    d = dc.Doom("neomacs", [os.path.join(root, "evil.txt")], env)
    try:
        if d.lisp("(bound-and-true-p neomacs-init-world-restored)") != "t":
            raise Failed("the working session did not start from the image")
        d.lisp(f'(progn (add-to-history (quote minibuffer-history) "{nonce}") '
               f'(setf (alist-get (quote neomacs-check) transient-history) (list "{nonce}")) t)')
        d.visit(recent)
        failed = []
        for name in REAL_WORKFLOWS:
            if d.s.status is not None:
                raise Failed(f"the working session exited before {name}")
            if not dc.run(name, lambda: (d.reset(), dc.WORKFLOWS[name](d, root)), {}):
                failed.append(name)
        if failed:
            raise Failed(f"workflows failed in the restored session: {failed}")
    finally:
        d.close()
    if d.s.status != 0:
        raise Failed(f"the working session did not exit cleanly: {d.s.status}")
    # A new file in Doom's cache directory keys nothing.
    stray = os.path.join(emacsdir, ".local/cache/neomacs-check-stray")
    with open(stray, "w") as f:
        f.write("x\n")
    for path, data in saved.items():
        if data is None:
            os.remove(path)
        else:
            with open(path, "wb") as f:
                f.write(data)
    try:
        got, seen = session("dir1", "dir1.txt", lisp=[
            f'(and (member "{nonce}" minibuffer-history) t)',
            '(alist-get (quote neomacs-check) transient-history)',
            f'(progn (recentf-mode 1) (and (member "{recent}" (mapcar (function expand-file-name) recentf-list)) t))',
            f'(with-current-buffer (find-file-noselect "{notes}") (goto-char (point-min)) '
            # The text alone: Jinx's jit-lock marks it (`fontified', and in GNU `jinx--pending').
            '(re-search-forward "^[*] .*Task") (substring-no-properties (org-get-todo-state)))',
            f'(let ((default-directory "{root}/")) (car (process-lines "git" "log" "-1" "--format=%s")))'])
    finally:
        os.remove(stray)
    expect("after a real session", got, True, "A", "dir1", "dir1.txt")
    seen = [v.strip() for v in seen]
    want = ["t", f'("{nonce}")', "t", '"TODO"', '"doom-check commit"']
    what = ["minibuffer history", "transient history", "recent files", "Org TODO", "last commit"]
    wrong = [f"{w}: {g} (want {x})" for w, g, x in zip(what, seen, want) if g != x]
    if wrong:
        raise Failed("the restored session after a real one saw " + "; ".join(wrong))
    print(f"PASS real session: the next restored session saw {' '.join(seen)}", flush=True)


def run_checks(planted):
    setup()
    config_with("A")
    expect("cold start", session("dir1", "dir1.txt"), False, "A", "dir1", "dir1.txt")
    builders_idle()
    expect("warm start", session("dir1", "dir1.txt"), True, "A", "dir1", "dir1.txt")
    # The first restored session lists what startup loaded that the image
    # lacked and has it rebuilt with them; the next ones find nothing new.
    builders_idle()
    listed = os.path.join(str(dc.doom_tty.batch.SANDBOX_HOME), ".cache/neomacs/preload-features.el")
    if not os.path.exists(listed):
        raise Failed(f"the first restored session listed no startup loads in {listed}")
    # Loading those can make startup load a few more: the list settles
    # within a few rounds, each one a restored session and a rebuild.
    for round in range(1, 6):
        before = open(listed).read()
        expect(f"warm start, startup loads in the image (round {round})", session("dir1", "dir1.txt"), True, "A", "dir1", "dir1.txt")
        builders_idle()
        after = open(listed).read()
        if after == before:
            break
        print(f"     round {round} listed more: {after[len(before) - 1:-1].strip()}", flush=True)
    else:
        raise Failed("the list of startup loads did not settle in 5 rounds")
    config_keyed()
    if planted == "stale-state":
        real_session(True)
        return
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
    real_session(False)
    # A file made and removed in the home directory changes that
    # directory's modification time, as a shell's history lock or any
    # other program does between two launches: nothing init asked of the
    # directory.  (A name that stays is another matter here: the config
    # visits an Org file while it loads, and projectile lists every
    # directory above it for a project marker.)
    stray = os.path.join(str(dc.doom_tty.batch.SANDBOX_HOME), f".neomacs-check-stray-{os.getpid()}")
    open(stray, "w").close()
    os.remove(stray)
    expect("the home directory's modification time changed", session("dir1", "dir1.txt"), True, "A", "dir1", "dir1.txt")
    # A terminal's per-window variable is the session's own: no part of
    # the image's key, and the session sees its own value.
    for block in ("block:one", "block:two"):
        got, seen = session("dir1", "dir1.txt", {"REX_BLOCK": block}, lisp='(getenv "REX_BLOCK")')
        expect(f"per-window variable {block}", got, True, "A", "dir1", "dir1.txt")
        if block not in seen:
            raise Failed(f"the restored session's REX_BLOCK is {seen}, not {block}")
    expect("environment changed", session("dir1", "dir1.txt", {"NEOMACS_CHECK_VALUE": "x"}), False, "A", "dir1", "dir1.txt", env="x")
    builders_idle()
    expect("environment kept", session("dir1", "dir1.txt", {"NEOMACS_CHECK_VALUE": "x"}), True, "A", "dir1", "dir1.txt", env="x")
    config_with("B")
    expect("startup file edited", session("dir1", "dir1.txt"), False, "B", "dir1", "dir1.txt")
    builders_idle()
    expect("startup file edited, rebuilt", session("dir1", "dir1.txt"), True, "B", "dir1", "dir1.txt")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--planted-failure", nargs="?", const="manifest", choices=("manifest", "stale-state"))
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

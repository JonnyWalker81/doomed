#!/usr/bin/env python3
"""Doom's daily workflows through a pty, on tools/doom-tty.py's sandbox.

One Doom session (neomacs, or `--emacs gnu' for GNU `emacs -nw' as the
oracle) visits a scratch git repository and runs the workflows in order,
each a check asserting on the reconstructed screen, on saved files or on
Lisp state read back through a file. A second session starts Doom with a
planted error in the user's config and must still reach a usable screen.
`--planted-failure' runs a check that must fail.

    DOOM_EMACSDIR=... DOOM_HOME=... DOOM_RUNS=... tools/tty-check/doom_check.py [--emacs gnu] [--only NAME...]
"""

import argparse
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import tty_check as t  # noqa: E402
from tty_check import Failed, has  # noqa: E402

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
_spec = importlib.util.spec_from_file_location("doom_tty", os.path.join(REPO, "tools", "doom-tty.py"))
doom_tty = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(doom_tty)

EVIL_TEXT = "alpha beta gamma\nsecond line\nthird needle here\nfourth line\n" + "".join(f"pad {i}\n" for i in range(20)) + "last line\n"
ORG_TEXT = "* Parent\n** Child one\n** Child two\n* Task\n"
ELISP_TEXT = ";;; code.el --- scratch  -*- lexical-binding: t -*-\n(defun code-scratch ()\n  nil)\n"


def work(emacs):
    """EMACS's scratch directory: a GNU oracle run beside a neomacs one shares no files."""
    return os.path.join(t.SCRATCH, f"doom-{emacs}")


def project(emacs):
    """A fresh git repository with the files the workflows edit, committed."""
    root = os.path.join(work(emacs), "repo")
    shutil.rmtree(root, ignore_errors=True)
    os.makedirs(root)
    for name, text in (("evil.txt", EVIL_TEXT), ("notes.org", ORG_TEXT), ("code.el", ELISP_TEXT)):
        with open(os.path.join(root, name), "w") as f:
            f.write(text)
    git = ["git", "-C", root, "-c", "user.name=doom-check", "-c", "user.email=doom-check@example.invalid"]
    subprocess.run(git + ["init", "-q", "-b", "main"], check=True)
    subprocess.run(git + ["add", "."], check=True)
    subprocess.run(git + ["commit", "-q", "-m", "initial"], check=True)
    return root


class Doom:
    """A Doom session in a pty, with Lisp state read back through files."""

    def __init__(self, emacs, files, extra_env=None, startup=200.0):
        doom_tty.prepare()
        env = doom_tty.environment(emacs)
        env.update(extra_env or {})
        argv = doom_tty.argv(emacs, files)
        self.emacs, self.queries = emacs, 0
        self.s = t.Session(shutil.which(argv[0]), argv[1:], cols=120, rows=36, env=env)
        self.started = time.monotonic()
        # Settled: doom-finalize has run (`doom-init-time'), after the startup hooks.
        if not self.s.wait_for(lambda sc: os.path.basename(files[0]) in sc.text(), startup):
            raise Failed(f"{files[0]} never showed\n{self.s.screen.dump()}")
        self.first_screen = time.monotonic() - self.started
        deadline = time.monotonic() + startup
        while True:
            try:
                if self.lisp("(and doom-init-time t)", timeout=30) == "t":
                    break
            except Failed:
                pass
            if time.monotonic() > deadline:
                raise Failed("doom-init-time never set\n" + self.s.screen.dump())
        self.settled = time.monotonic() - self.started

    def keys(self, *chunks, gap=0.15):
        """Each chunk sent alone, and each lone ESC let settle: an ESC still
        unread when the next key arrives is Meta, in GNU+evil as here."""
        for chunk in chunks:
            self.s.send(chunk)
            self.s.pump(gap)
            if chunk == "\x1b":
                self.s.settle(quiet=0.4, timeout=5)

    def lisp(self, expr, timeout=20.0):
        """EXPR's value printed, evaluated by M-: in the selected window's buffer."""
        self.queries += 1
        out = os.path.join(work(self.emacs), f"q{os.getpid()}-{self.queries}")
        if os.path.exists(out):
            os.remove(out)
        self.keys("\x07")
        self.s.send("\x1b:" + f'(with-temp-file "{out}" (prin1 (with-current-buffer (window-buffer (selected-window)) {expr}) (current-buffer)))' + "\r")
        end = time.monotonic() + timeout
        while not os.path.exists(out) or os.path.getsize(out) == 0 and time.monotonic() < end - timeout / 2:
            if time.monotonic() > end:
                raise Failed(f"no answer to {expr}\n{self.s.screen.dump()}")
            self.s.pump_quietly(0.05)
        self.s.pump(0.2)
        with open(out) as f:
            return f.read()

    def expect(self, predicate, what, timeout=10.0):
        t.expect(self.s, predicate, what, timeout)

    def lacks(self, text, what, timeout=5.0):
        self.expect(lambda sc: text not in sc.text(), what, timeout)

    def visit(self, path):
        self.keys("\x1b", ":e " + path + "\r")
        self.expect(lambda sc: os.path.basename(path) in mode_rows(sc), f"{path} never became the shown buffer")
        self.s.settle()

    def line(self):
        return int(self.lisp("(line-number-at-pos)"))

    def close(self):
        self.s.close()


def mode_rows(screen):
    """The rows doom-modeline draws: those naming a buffer and its position."""
    return "\n".join(l for l in screen.lines() if re.search(r"\d+:\d+", l))


def gutter(screen, text):
    """The line number drawn left of the row showing TEXT."""
    for line in screen.lines():
        if text in line:
            m = re.match(r"\s*(\d+)\s", line)
            return m and int(m.group(1))
    return None


BLOCK, BAR = (0, 1, 2), (5, 6)


def check_startup(d, root):
    """doom-modeline, the user's theme, relative line numbers."""
    d.visit(os.path.join(root, "evil.txt"))
    state = d.lisp("(list (bound-and-true-p doom-modeline-mode) custom-enabled-themes display-line-numbers)")
    if not state.startswith("(t ") or "nordic" not in state or not state.endswith(" relative)"):
        raise Failed(f"Doom's look is not on: {state}\n{d.s.screen.dump()}")
    d.expect(lambda sc: gutter(sc, "second line") == 1 and gutter(sc, "fourth line") == 3,
             "relative line numbers are not drawn")
    d.expect(lambda sc: re.search(r"evil\.txt.*\b1:0\b", mode_rows(sc)), "doom-modeline lacks the buffer and 1:0")


def check_evil(d, root):
    path = os.path.join(root, "evil.txt")
    d.visit(path)
    d.keys("\x1b", "gg")
    if d.s.screen.cursor_shape not in BLOCK:
        raise Failed(f"normal state's cursor is shape {d.s.screen.cursor_shape}, not a block")
    d.keys("i")
    d.expect(lambda sc: sc.cursor_shape in BAR, "insert state's cursor is not a bar")
    d.keys("\x1b")
    d.expect(lambda sc: sc.cursor_shape in BLOCK, "ESC left the bar cursor")
    row = d.s.screen.row
    d.keys("j")
    d.expect(lambda sc: sc.row == row + 1, "j did not move the cursor down a row")
    d.expect(lambda sc: gutter(sc, "alpha beta") == 1 and gutter(sc, "third needle") == 1, "relative numbers did not follow j")
    d.keys("gg", "w")
    if d.lisp("(current-column)") != "6":
        raise Failed("w did not reach beta")
    d.keys("G")
    # evil-goto-line: `point-max', the empty line after the final newline.
    if d.line() != 26:
        raise Failed(f"G reached line {d.line()}, not 26")
    d.keys("gg")
    if d.line() != 1:
        raise Failed("gg did not reach the first line")
    d.keys("/needle\r")
    if d.line() != 3:
        raise Failed("/needle did not find line 3")
    d.keys("dd")
    d.lacks("third needle", "dd left the line")
    d.keys("u")
    d.expect(has("third needle here"), "u did not restore the line")
    # evil's gg keeps the column (`evil-start-of-line' nil): 0 to the word.
    d.keys("gg", "0", "ciw", "omega", "\x1b")
    d.expect(has("omega beta gamma"), "ciw omega ESC did not change the word")
    d.keys("w", ".")
    d.expect(has("omega omega gamma"), ". did not repeat the change")
    d.keys("V", "y", "G", "p")
    d.expect(lambda sc: sc.text().count("omega omega gamma") == 2, "V y G p did not put the line")
    d.keys(":w\r")
    d.s.settle()
    with open(path) as f:
        saved = f.read()
    if not saved.startswith("omega omega gamma\n") or not saved.endswith("last line\nomega omega gamma\n"):
        raise Failed(f":w saved {saved!r}")


def check_leader(d, root):
    """SPC shows which-key; SPC f f, SPC b b and SPC SPC through vertico."""
    d.visit(os.path.join(root, "evil.txt"))
    d.keys("\x1b", " ")
    d.expect(lambda sc: "+buffer" in sc.text() and "+file" in sc.text(), "SPC showed no which-key popup", timeout=5)
    d.keys("\x07")
    d.keys("\x1b", " f", "f")
    d.expect(has("Find file"), "SPC f f opened no find-file prompt")
    d.keys("notes")
    d.expect(lambda sc: "notes.org" in sc.lines()[-1] or sum("notes.org" in l for l in sc.lines()) >= 1, "find-file listed no notes.org")
    d.keys("\x07", "\x07")
    d.keys("\x1b", " b", "b")
    d.expect(lambda sc: re.search(r"[Ss]witch to", sc.text()), "SPC b b opened no buffer switcher")
    d.expect(has("evil.txt"), "SPC b b listed no evil.txt")
    d.keys("\x07", "\x07")
    d.keys("\x1b", " ", " ")
    d.expect(has("Fd"), "SPC SPC opened no consult-fd prompt")
    d.keys("code")
    d.expect(has("code.el"), "consult-fd found no code.el", timeout=10)
    d.keys("\x07", "\x07")


def check_mx(d, root):
    d.keys("\x1b", "\x1bx")
    d.expect(has("M-x"), "M-x opened no prompt")
    d.keys("wri fil")
    d.expect(has("write-file"), "orderless did not match write-file from `wri fil'")
    d.keys("\x07", "\x07")


def check_windows(d, root):
    d.visit(os.path.join(root, "evil.txt"))
    d.keys("\x1b", "\x17o")
    before = int(d.lisp("(length (window-list))"))
    d.keys("\x17v")
    d.keys("\x17s")
    after = int(d.lisp("(length (window-list))"))
    if after != before + 2:
        raise Failed(f"C-w v, C-w s made {after - before} windows\n{d.s.screen.dump()}")
    edges = lambda: [int(n) for n in d.lisp("(window-edges)").strip("()").split()]
    start = edges()
    d.keys("\x08" if start[0] > 0 else "\x0c")
    moved = edges()
    if moved[0] == start[0]:
        raise Failed(f"C-h/C-l stayed in the window at {start}")
    d.keys("\x0c" if start[0] > 0 else "\x08")
    back = edges()
    d.keys("\x0b" if back[1] > 0 else "\x0a")
    if edges()[1] == back[1]:
        raise Failed("C-k/C-j stayed in the window")
    # Doom's popups are side windows, which `delete-other-windows' keeps.
    d.keys("\x17o")
    if int(d.lisp("(length (window-list))")) != before:
        raise Failed("C-w o left the split windows")


def check_magit(d, root):
    with open(os.path.join(root, "notes.org"), "a") as f:
        f.write("* Added for magit\n")
    d.visit(os.path.join(root, "evil.txt"))
    d.keys("\x1b", " g", "g")
    d.expect(has("Unstaged changes"), "SPC g g showed no unstaged changes", timeout=20)
    d.keys("gg")
    d.lisp("(progn (goto-char (point-min)) (re-search-forward \"^Unstaged changes\") (beginning-of-line))")
    d.keys("s")
    d.expect(has("Staged changes"), "s staged nothing", timeout=10)
    staged = subprocess.run(["git", "-C", root, "diff", "--cached", "--name-only"], capture_output=True, text=True).stdout.split()
    if "notes.org" not in staged:
        raise Failed(f"the index has {staged}")
    d.keys("q")
    d.expect(lambda sc: "evil.txt" in mode_rows(sc) and "Staged changes" not in sc.text(), "q left magit")


def check_org(d, root):
    d.visit(os.path.join(root, "notes.org"))
    d.keys("\x1b", "gg", "\t")
    d.lacks("Child one", "TAB did not fold Parent")
    d.keys("\t")
    d.expect(has("Child one"), "TAB did not unfold Parent")
    d.keys("G")
    d.lisp("(progn (goto-char (point-min)) (re-search-forward \"^\\\\* Task\") (beginning-of-line))")
    d.keys(" m", "t")
    if d.s.wait_for(has("[t]"), 2):
        d.keys("t")
    d.expect(lambda sc: re.search(r"\* (TODO|\[ \]|\S+) Task|TODO Task", sc.text()), "SPC m t put no TODO on Task")


def check_corfu(d, root):
    d.visit(os.path.join(root, "code.el"))
    d.keys("\x1b", "G", "o", "(with-cur")
    d.expect(lambda sc: "with-current-buffer" in sc.text(), "no corfu popup offered with-current-buffer", timeout=5)
    d.keys("\r")
    d.keys("\x1b")
    if "(with-current-buffer" not in d.lisp("(buffer-string)"):
        raise Failed("RET did not insert the candidate")


def check_quit(d, root):
    d.keys("\x1b", ":wa\r")
    d.s.settle()
    # `:q' only closes the window while others show (evil-quit).
    d.keys(":qa\r")
    if d.s.wait_for(lambda sc: re.search(r"[Qq]uit|y or n|yes or no", sc.lines()[-1]), 3):
        d.keys("y")
        if "yes or no" in d.s.screen.lines()[-1]:
            d.keys("es\r")
    status = d.s.reap(block=True, timeout=10)
    if status != 0:
        raise Failed(f":q exited {status}\n{d.s.screen.dump()}")
    if d.s.screen.alt is not None:
        raise Failed(":q left the alternate screen on")


WORKFLOWS = {
    "startup": check_startup, "evil": check_evil, "leader": check_leader, "m-x": check_mx,
    "windows": check_windows, "magit": check_magit, "org": check_org, "corfu": check_corfu,
    "quit": check_quit,
}


def check_planted_config_error(emacs):
    """A config error (tools/doom-tty/site-start.el's plant) does not stop the
    session: Doom settles, its look is on and a file can be visited."""
    root = project(emacs)
    d = Doom(emacs, [os.path.join(root, "evil.txt")], {"DOOM_TTY_PLANT_CONFIG_ERROR": "1"})
    try:
        messages = d.lisp("(with-current-buffer \"*Messages*\" (buffer-string))")
        if "raising the planted config error" not in messages:
            raise Failed("the planted error was never raised")
        if not d.lisp("(bound-and-true-p doom-modeline-mode)").startswith("t"):
            raise Failed("Doom did not finish starting after the planted error")
        d.visit(os.path.join(root, "notes.org"))
    finally:
        d.close()


def run(name, fn, timings, *args):
    started = time.monotonic()
    try:
        fn(*args)
        verdict = "PASS"
    except Failed as e:
        verdict = "FAIL"
        print(f"--- {name}: {e}")
    extra = " ".join(f"{k}={v:.1f}" for k, v in timings.items())
    print(f"{verdict} {name} ({time.monotonic() - started:.1f}s) {extra}".rstrip(), flush=True)
    return verdict == "PASS"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--emacs", choices=("neomacs", "gnu"), default="neomacs")
    parser.add_argument("--only", nargs="*")
    parser.add_argument("--planted-failure", action="store_true")
    args = parser.parse_args()
    if args.planted_failure:
        root = project(args.emacs)
        d = Doom(args.emacs, [os.path.join(root, "evil.txt")])
        try:
            ok = run("planted-failure", lambda: d.expect(has("text that is not there"), "planted failure", 1.0), {})
        finally:
            d.close()
        sys.exit(0 if ok else 1)
    failed = 0
    names = [n for n in WORKFLOWS if not args.only or n in args.only]
    if names:
        root = project(args.emacs)
        d = Doom(args.emacs, [os.path.join(root, "evil.txt")])
        print(f"doom started: screen {d.first_screen:.1f}s settled {d.settled:.1f}s", flush=True)
        try:
            for name in names:
                if d.s.status is not None:
                    print(f"FAIL {name}: the session exited {d.s.status}")
                    failed += 1
                    continue
                failed += not run(name, WORKFLOWS[name], {}, d, root)
                if name != "quit":
                    d.keys("\x07", "\x1b", "\x07")
        finally:
            d.close()
    if not args.only or "planted-config-error" in args.only:
        failed += not run("planted-config-error", check_planted_config_error, {}, args.emacs)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Does neomacs paint the same screen with its redisplay caches on and off?

Runs the same scenes in two neomacs-doom sessions (tools/bench's sandbox): one as
built, one with NEOMACS_NO_DISPLAY_CACHE=1, which turns off whole-snapshot reuse
and the rows carried between full redisplays. After each step it waits for the
screen to go quiet and compares the two grids cell by cell: character and SGR
attributes (colours, bold, reverse ...) and the cursor.

    python3 tools/tty-check/cache_check.py            # exit 0 when every step matches
    python3 tools/tty-check/cache_check.py --plant    # cache side runs with a planted
                                                      # stale-row bug; must go red

Scenes: j, k, C-d, dd, insert, visual selection, split windows, isearch
highlight, which-key popup.
"""
import argparse
import dataclasses
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "bench"))
import tty_check  # noqa: E402
import bench as b  # noqa: E402

ESC = b"\x1b"

# Each scene: a name and its steps, each step (label, bytes to send).
SCENES = [
    ("j", [("j", b"j")] * 8),
    ("k", [("k", b"k")] * 8),
    ("C-d", [("C-d", b"\x04")] * 3),
    ("dd", [("dd", b"dd")] * 3),
    ("insert", [("o", b"o"), ("type", b"let x = 1;"), ("esc", ESC)]),
    ("visual", [("v", b"v"), ("jj", b"jj"), ("e", b"e"), ("esc", ESC)]),
    ("split", [("C-w s", b"\x17s"), ("j", b"jjj"), ("C-w w", b"\x17w"), ("k", b"kk"), ("C-w o", b"\x17o")]),
    ("isearch", [("/fn", b"/fn\r"), ("n", b"n"), ("n", b"n"), ("esc", ESC)]),
    ("which-key", [("SPC", b" "), ("esc", ESC)]),
]


class AttrScreen(tty_check.Screen):
    """tty_check's screen, with each cell's SGR attributes kept beside its character
    (character + NUL + attributes; plain where none), so a face change shows."""

    def __init__(self, cols, rows):
        super().__init__(cols, rows)
        self.attr = {}

    def _put(self, ch):
        w = tty_check.char_width(ch)
        if w == 0:
            return
        if self.col + w > self.cols:
            self.col = 0
            self._index()
        key = ",".join(f"{k}={v}" for k, v in sorted(self.attr.items()))
        self.cells[self.row][self.col] = ch + ("\0" + key if key else "")
        if w == 2 and self.col + 1 < self.cols:
            self.cells[self.row][self.col + 1] = ""
        self.col = min(self.col + w, self.cols)

    def _csi(self, params, inter, final):
        if final != "m" or inter or (params and params[0] in "?<>="):
            return super()._csi(params, inter, final)
        parts = [p for p in re.split(r";", params)] if params else ["0"]
        i = 0
        while i < len(parts):
            p = parts[i]
            sub = p.split(":")
            code = int(sub[0]) if sub[0].isdigit() else 0
            if code in (38, 48, 58):
                slot = {38: "fg", 48: "bg", 58: "ul"}[code]
                if len(sub) > 1:  # colon form: 38:2::r:g:b or 38:5:n
                    self.attr[slot] = ":".join(s for s in sub[1:] if s)
                elif i + 1 < len(parts) and parts[i + 1] == "5":
                    self.attr[slot] = "5:" + parts[i + 2] if i + 2 < len(parts) else "5"
                    i += 2
                elif i + 1 < len(parts) and parts[i + 1] == "2":
                    self.attr[slot] = "2:" + ":".join(parts[i + 2:i + 5])
                    i += 4
            elif code == 0:
                self.attr.clear()
            elif code in (1, 2, 3, 5, 7, 8, 9, 53):
                self.attr[str(code)] = "1"
            elif code == 4:
                self.attr["4"] = sub[1] if len(sub) > 1 else "1"
                if self.attr["4"] == "0":
                    del self.attr["4"]
            elif code in (22,):
                self.attr.pop("1", None); self.attr.pop("2", None)
            elif code in (23, 24, 25, 27, 28, 29, 55):
                self.attr.pop({23: "3", 24: "4", 25: "5", 27: "7", 28: "8", 29: "9", 55: "53"}[code], None)
            elif 30 <= code <= 37 or 90 <= code <= 97:
                self.attr["fg"] = str(code)
            elif 40 <= code <= 47 or 100 <= code <= 107:
                self.attr["bg"] = str(code)
            elif code == 39:
                self.attr.pop("fg", None)
            elif code == 49:
                self.attr.pop("bg", None)
            elif code == 59:
                self.attr.pop("ul", None)
            i += 1

    def lines(self):
        return ["".join(c.split("\0", 1)[0] for c in r) for r in self.cells]


def grid(sess):
    sess.screen_text()  # feed the backlog
    s = sess.screen
    return [list(r) for r in s.cells], (s.row, s.col, s.cursor_visible)


def run(ad):
    """Every step's settled grid, in order, for adapter AD."""
    # One directory for both runs: the mode line shows the file's path.
    ctx = b.Ctx(b.gen_corpus(b.DEFAULT_CORPUS), b.DEFAULT_WORK, "cache-check")
    d = ctx.run_dir()
    sess, _ = b.open_file(ad, ctx, d, "src")
    shots = []
    try:
        b.goto(sess, ad, 10000)
        sess.settle(1.0, timeout=20)
        shots.append(("start", "goto", grid(sess)))
        for scene, steps in SCENES:
            for step, keys in steps:
                sess.send(keys)
                # Past the 0.5 s idle timers (which-key, eldoc, jit-lock-context).
                sess.settle(1.2, timeout=20)
                shots.append((scene, step, grid(sess)))
            sess.send(ESC)
            sess.settle(0.5, timeout=10)
        return shots
    finally:
        sess.close()


def plain(cell):
    ch, _, attr = cell.partition("\0")
    return f"{ch!r}[{attr}]"


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--plant", action="store_true", help="plant a stale-row bug on the cache side (must fail)")
    ap.add_argument("--show", default="", help="print the cache side's screen after each step of these scenes (comma list)")
    a = ap.parse_args()
    b.Screen = AttrScreen
    b.reap_leftovers()
    import atexit
    atexit.register(b.reap_all)
    base = b.ADAPTERS["neomacs-doom"]
    if why := base.available():
        print(f"cache_check: neomacs-doom unavailable: {why}"); return 2

    def with_env(extra):
        return dataclasses.replace(base, env=lambda d: {**base.env(d), **extra})

    on = run(with_env({"NEOMACS_PLANT_STALE_ROWS": "1"} if a.plant else {}))
    off = run(with_env({"NEOMACS_NO_DISPLAY_CACHE": "1"}))
    bad = 0
    for (scene, step, (g1, c1)), (_, _, (g2, c2)) in zip(on, off):
        diffs = [(r, c) for r in range(len(g1)) for c in range(len(g1[r])) if g1[r][c] != g2[r][c]]
        ok = not diffs and c1 == c2
        print(f"{'ok  ' if ok else 'DIFF'} {scene:10s} {step:8s}" + ("" if ok else f" {len(diffs)} cells, cursor {c1} vs {c2}"))
        if scene in a.show.split(","):
            print("\n".join("".join(c.split("\0", 1)[0] for c in r) for r in g1))
        if not ok:
            bad += 1
            for r, c in diffs[:4]:
                print(f"       row {r} col {c}: cache {plain(g1[r][c])} vs none {plain(g2[r][c])}")
    total = len(on)
    print(f"cache_check{' (planted bug)' if a.plant else ''}: {total - bad}/{total} steps identical")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())

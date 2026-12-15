#!/usr/bin/env python3
"""Drive the real doomed binary through a pty and check what it shows.

Each check starts `doomed` in a fresh pty, types keys, and reads the
screen back from the bytes it wrote with a small VT model (enough for
what doomed and GNU's terminfo output write: cursor motion, SGR, erase,
the alternate screen, autowrap, scroll regions, line and character
insertion and deletion). A failing
check prints the screen it saw.

usage: python3 -I tools/tty-check/tty_check.py [--binary PATH] [--only NAME...] [--planted-failure]
Scratch files live under $TTY_CHECK_DIR (default the session scratchpad).
"""
import argparse
import fcntl
import os
import pty
import re
import select
import signal
import statistics
import struct
import sys
import termios
import time
import unicodedata

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
WORLD_VARIABLES = ("ROMACS_WORLD", "DOOMED_INIT_WORLD", "DOOMED_WORLD_STORE", "DOOMED_WORLD_TRACE", "ROMACS_RUNTIME_ROOT")
SCRATCH = os.environ.get("TTY_CHECK_DIR", "/private/tmp/claude-501/s/633463594803/scratchpad/tty-check")


def char_width(ch):
    if unicodedata.combining(ch):
        return 0
    return 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1


class Screen:
    """A VT screen: rows of cells, a cursor, a main and an alternate buffer,
    with what GNU's terminfo output uses as well (autowrap, a scroll region,
    inserting and deleting lines and characters)."""

    def __init__(self, cols, rows):
        self.cols, self.rows = cols, rows
        self.main = self._blank()
        self.alt = None
        self.row = self.col = 0
        self.cursor_visible = True
        self.cursor_shape = 0
        self.pending = b""
        self.cleared = False
        self.top, self.bottom = 0, rows - 1  # DECSTBM's scroll region
        self.saved = (0, 0)

    def _blank(self):
        return [[" "] * self.cols for _ in range(self.rows)]

    @property
    def cells(self):
        return self.alt if self.alt is not None else self.main

    def resize(self, cols, rows):
        def fit(buf):
            if buf is None:
                return None
            buf = [r[:cols] + [" "] * max(0, cols - len(r)) for r in buf[:rows]]
            return buf + [[" "] * cols for _ in range(rows - len(buf))]
        self.cols, self.rows = cols, rows
        self.top, self.bottom = 0, rows - 1
        self.main, self.alt = fit(self.main), fit(self.alt)
        self.row, self.col = min(self.row, rows - 1), min(self.col, cols - 1)

    def feed(self, data):
        data = self.pending + data
        self.pending = b""
        i = 0
        text = None
        while i < len(data):
            b = data[i]
            if b == 0x1B:
                m = re.compile(rb"\x1b\[([\x30-\x3f]*)([\x20-\x2f]*)([\x40-\x7e])").match(data, i)
                if m:
                    self._csi(m.group(1).decode(), m.group(2).decode(), chr(m.group(3)[0]))
                    i = m.end()
                    continue
                if i + 1 >= len(data) or (data[i + 1:i + 2] == b"[" and not m):
                    self.pending = data[i:]
                    return
                op = data[i + 1:i + 2]
                if op in (b"(", b")", b"*", b"+"):
                    # ESC ( B and kin: a character set designation, three bytes, nothing drawn.
                    if i + 2 >= len(data):
                        self.pending = data[i:]
                        return
                    i += 3
                    continue
                if op == b"7":
                    self.saved = (self.row, self.col)
                elif op == b"8":
                    self.row, self.col = self.saved
                elif op == b"M":
                    self._reverse_index()
                elif op in (b"]", b"P"):
                    # OSC or DCS: skipped through its terminator.
                    end = re.compile(rb"\x07|\x1b\\").search(data, i + 2)
                    if not end:
                        self.pending = data[i:]
                        return
                    i = end.end()
                    continue
                i += 2  # ESC = / ESC >: keypad modes, nothing drawn
                continue
            if b == 0x0D:
                self.col = 0; i += 1; continue
            if b == 0x0A:
                self._index(); i += 1; continue
            if b == 0x08:
                self.col = max(self.col - 1, 0); i += 1; continue
            if b < 0x20:
                i += 1; continue
            # A UTF-8 character.
            n = 1 if b < 0x80 else 2 if b < 0xE0 else 3 if b < 0xF0 else 4
            if i + n > len(data):
                self.pending = data[i:]
                return
            ch = data[i:i + n].decode("utf-8", "replace")
            i += n
            self._put(ch)

    def _put(self, ch):
        w = char_width(ch)
        if w == 0:
            return
        if self.col + w > self.cols:
            # xterm's deferred autowrap: a character past the last column
            # starts the next line.
            self.col = 0
            self._index()
        cells = self.cells
        cells[self.row][self.col] = ch
        if w == 2 and self.col + 1 < self.cols:
            cells[self.row][self.col + 1] = ""
        self.col = min(self.col + w, self.cols)

    def _csi(self, params, inter, final):
        nums = [int(p) if p.isdigit() else 0 for p in params.split(";")] if params and params[0] not in "?<>=" else []
        n = lambda k, d=1: nums[k] if len(nums) > k and nums[k] else d
        if final == "H" or final == "f":
            self.row, self.col = min(n(0) - 1, self.rows - 1), min(n(1) - 1, self.cols - 1)
        elif final == "J" and n(0, 0) == 2 and not params.startswith("?"):
            for r in self.cells:
                r[:] = [" "] * self.cols
            self.cleared = True
        elif final == "J":
            cells = self.cells
            if n(0, 0) == 0:
                cells[self.row][self.col:] = [" "] * (self.cols - self.col)
                for r in cells[self.row + 1:]:
                    r[:] = [" "] * self.cols
            elif n(0, 0) == 1:
                cells[self.row][:self.col + 1] = [" "] * min(self.col + 1, self.cols)
                for r in cells[:self.row]:
                    r[:] = [" "] * self.cols
        elif final == "K":
            row = self.cells[self.row]
            col = min(self.col, self.cols)
            mode = n(0, 0)
            if mode == 0:
                row[col:] = [" "] * (self.cols - col)
            elif mode == 1:
                row[:col + 1] = [" "] * min(col + 1, self.cols)
            else:
                row[:] = [" "] * self.cols
        elif final == "@":
            row, col = self.cells[self.row], min(self.col, self.cols - 1)
            k = min(n(0), self.cols - col)
            row[col:] = ([" "] * k + row[col:])[:self.cols - col]
        elif final == "P":
            row, col = self.cells[self.row], min(self.col, self.cols - 1)
            k = min(n(0), self.cols - col)
            row[col:] = row[col + k:] + [" "] * k
        elif final == "X":
            row, col = self.cells[self.row], min(self.col, self.cols - 1)
            k = min(n(0), self.cols - col)
            row[col:col + k] = [" "] * k
        elif final in "LM" and self.top <= self.row <= self.bottom:
            cells, k = self.cells, min(n(0), self.bottom - self.row + 1)
            region = cells[self.row:self.bottom + 1]
            blank = [[" "] * self.cols for _ in range(k)]
            region = (blank + region)[:len(region)] if final == "L" else region[k:] + blank
            cells[self.row:self.bottom + 1] = region
            self.col = 0
        elif final == "r":
            self.top, self.bottom = n(0) - 1, min(n(1, self.rows), self.rows) - 1
            self.row = self.col = 0
        elif final == "S":
            for _ in range(n(0)):
                self._scroll_up()
        elif final == "T":
            for _ in range(n(0)):
                self._scroll_down()
        elif final == "d":
            self.row = min(n(0) - 1, self.rows - 1)
        elif final == "G" or final == "`":
            self.col = min(n(0) - 1, self.cols - 1)
        elif final in "hl" and params.startswith("?"):
            for mode in params[1:].split(";"):
                if mode == "1049":
                    if final == "h":
                        self.alt = self._blank()
                    else:
                        self.alt = None
                elif mode == "25":
                    self.cursor_visible = final == "h"
        elif final == "q" and inter == " ":
            self.cursor_shape = n(0, 0)
        elif final == "A":
            self.row = max(self.row - n(0), 0)
        elif final == "B":
            self.row = min(self.row + n(0), self.rows - 1)
        elif final == "C":
            self.col = min(self.col + n(0), self.cols - 1)
        elif final == "D":
            self.col = max(self.col - n(0), 0)

    def _scroll_up(self):
        cells = self.cells
        cells[self.top:self.bottom + 1] = cells[self.top + 1:self.bottom + 1] + [[" "] * self.cols]

    def _scroll_down(self):
        cells = self.cells
        cells[self.top:self.bottom + 1] = [[" "] * self.cols] + cells[self.top:self.bottom]

    def _index(self):
        """LF: down a row, the scroll region scrolling at its bottom."""
        if self.row == self.bottom:
            self._scroll_up()
        else:
            self.row = min(self.row + 1, self.rows - 1)

    def _reverse_index(self):
        if self.row == self.top:
            self._scroll_down()
        else:
            self.row = max(self.row - 1, 0)

    def lines(self):
        return ["".join(r) for r in self.cells]

    def text(self):
        return "\n".join(self.lines())

    def dump(self):
        bar = "+" + "-" * self.cols + "+"
        rows = [bar] + ["|" + "".join(c if c else "" for c in r).ljust(self.cols) + "|" for r in self.cells] + [bar]
        return "\n".join(rows) + f"\ncursor row={self.row} col={self.col} visible={self.cursor_visible} alt={self.alt is not None}"


# A terminal's answers to the queries term/xterm.el sends at startup
# (`xterm--query'), as an xterm 390 with a dark background gives them.  A
# terminal that answers none costs GNU's and doomed's startup 2 s a query.
REPLIES = [
    (b"\x1b[>0c", b"\x1b[>41;390;0c"),               # DA2: xterm, version 390
    (b"\x1b[c", b"\x1b[?62;22;52c"),                 # DA1: VT220, ANSI colour, OSC 52
    (b"\x1b[>0q", b"\x1bP>|XTerm(390)\x1b\\"),       # XTVERSION
    (b"\x1b]11;?\x1b\\", b"\x1b]11;rgb:1c1c/1c1c/1c1c\x1b\\"),  # background
    (b"\x1b]10;?\x1b\\", b"\x1b]10;rgb:e4e4/e4e4/e4e4\x1b\\"),  # foreground
]


class Session:
    def __init__(self, binary, args, cols=80, rows=24, env=None, answer=True):
        self.answer = answer
        self.answered = 0
        self.screen = Screen(cols, rows)
        self.started = time.monotonic()
        environment = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": os.path.join(SCRATCH, "home"),
            "XDG_CONFIG_HOME": os.path.join(SCRATCH, "home", ".config"),
            "TERM": "xterm-256color",
            "COLORTERM": "truecolor",
            "LANG": "en_US.UTF-8",
            "TMPDIR": os.path.join(SCRATCH, "tmp"),
            "DOOMED_TTY_STATS": "1",
        }
        # The caller's choice of world image (crates/doomed/src/world.rs)
        # and runtime tree; without them the default store is under HOME.
        environment.update({k: v for k, v in os.environ.items() if k in WORLD_VARIABLES})
        environment.update(env or {})
        os.makedirs(environment["HOME"], exist_ok=True)
        os.makedirs(environment["TMPDIR"], exist_ok=True)
        pid, fd = pty.fork()
        if pid == 0:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
            os.execve(binary, [binary] + args, environment)
        self.pid, self.fd = pid, fd
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        self.raw = bytearray()
        self.status = None

    def pump(self, timeout):
        """Read what the program writes for up to TIMEOUT seconds; True if any came."""
        got = False
        end = time.monotonic() + timeout
        while True:
            left = end - time.monotonic()
            r, _, _ = select.select([self.fd], [], [], max(left, 0))
            if not r:
                return got
            try:
                data = os.read(self.fd, 65536)
            except OSError:
                return got
            if not data:
                return got
            self.raw += data
            self.screen.feed(data)
            self.reply()
            got = True
            if left <= 0:
                return got

    def wait_for(self, predicate, timeout=10.0):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if predicate(self.screen):
                return True
            if self.status is not None:
                break
            self.pump_quietly(min(0.05, max(end - time.monotonic(), 0)))
        return predicate(self.screen)

    def settle(self, quiet=0.3, timeout=5.0):
        """Read until the program has written nothing for QUIET seconds."""
        end = time.monotonic() + timeout
        while time.monotonic() < end and self.pump(quiet):
            pass

    def send(self, data):
        if isinstance(data, str):
            data = data.encode()
        os.write(self.fd, data)

    def resize(self, cols, rows):
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        self.screen.resize(cols, rows)

    def termios_flags(self):
        return termios.tcgetattr(self.fd)

    def reap(self, block=False, timeout=5.0):
        """The exit code, reading what the program writes meanwhile (a
        program writing to a full pty would never exit); killed after
        TIMEOUT seconds."""
        if self.status is not None:
            return self.status
        end = time.monotonic() + timeout
        while True:
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                self.status = os.waitstatus_to_exitcode(status)
                return self.status
            if not block:
                return None
            if time.monotonic() >= end:
                os.kill(self.pid, signal.SIGKILL)
                _, status = os.waitpid(self.pid, 0)
                self.status = os.waitstatus_to_exitcode(status)
                return self.status
            self.pump_quietly(0.02)

    def pump_quietly(self, timeout):
        r, _, _ = select.select([self.fd], [], [], timeout)
        if r:
            try:
                data = os.read(self.fd, 65536)
            except OSError:
                return
            self.raw += data
            self.screen.feed(data)
            self.reply()

    def reply(self):
        """Answer the queries written since the last answer, as the terminal would."""
        if not self.answer:
            return
        while True:
            hits = [(self.raw.find(q, self.answered), q, a) for q, a in REPLIES]
            hits = [h for h in hits if h[0] >= 0]
            if not hits:
                return
            at, query, answer = min(hits)
            self.answered = at + len(query)
            os.write(self.fd, answer)

    def close(self):
        if self.status is None:
            try:
                os.kill(self.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            self.reap(block=True)
        try:
            os.close(self.fd)
        except OSError:
            pass


class Failed(Exception):
    pass


def expect(session, predicate, what, timeout=10.0):
    if not session.wait_for(predicate, timeout):
        raise Failed(f"{what}\n{session.screen.dump()}")


def has(text):
    return lambda screen: text in screen.text()


def mode_line(screen):
    """The mode line: the last row but one, as GNU's single window has it."""
    return screen.lines()[-2]


def scratch_file(name, content):
    path = os.path.join(SCRATCH, "files", name)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(content)
    return path


def check_open_type_save_quit(binary, timings):
    path = scratch_file("edit.txt", "first line of the file\nsecond line\n")
    s = Session(binary, [path])
    try:
        expect(s, has("first line of the file"), "the file's first line never showed")
        timings["first_paint_s"] = time.monotonic() - s.started
        expect(s, lambda sc: "edit.txt" in mode_line(sc), "no mode line naming the file")
        s.settle()
        s.send("hello ")
        expect(s, has("hello first line"), "typed text did not show at point")
        # Rough per-key time: one key, wait until it shows.
        samples = []
        for i, ch in enumerate("abcdefghijklmnopqrstuvwxyz" * 2):
            before = s.screen.lines()[0]
            t = time.monotonic()
            s.send(ch)
            if not s.wait_for(lambda sc: sc.lines()[0] != before, 5):
                raise Failed(f"key {ch!r} never showed\n{s.screen.dump()}")
            samples.append(time.monotonic() - t)
        timings["key_to_screen_ms_median"] = statistics.median(samples) * 1e3
        timings["key_to_screen_ms_p90"] = sorted(samples)[int(len(samples) * 0.9)] * 1e3
        s.send("\x18\x13")  # C-x C-s
        expect(s, has("Wrote"), "C-x C-s did not report a write")
        with open(path, encoding="utf-8") as f:
            saved = f.read()
        if not saved.startswith("hello abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz" + "first line"):
            raise Failed(f"the file on disk is {saved!r}\n{s.screen.dump()}")
        s.send("\x18\x03")  # C-x C-c
        status = s.reap(block=True, timeout=10)
        s.pump(0.2)
        if status != 0:
            raise Failed(f"C-x C-c exited {status}\n{s.screen.dump()}")
        attrs = s.termios_flags()
        lflag = attrs[3]
        if not (lflag & termios.ICANON and lflag & termios.ECHO):
            raise Failed(f"the terminal was left raw: lflag={lflag:#x}")
        if s.screen.alt is not None:
            raise Failed("the alternate screen was left on")
        tail = bytes(s.raw[-400:])
        m = re.search(rb"doomed-stats ([^\r\n]*)", bytes(s.raw))
        if m:
            timings["stats"] = m.group(1).decode()
    finally:
        s.close()


def check_minibuffer(binary, timings):
    path = scratch_file("mini.txt", "minibuffer check\n")
    s = Session(binary, [path])
    try:
        expect(s, has("minibuffer check"), "the file never showed")
        s.settle()
        s.send("\x1bx")  # M-x
        expect(s, lambda sc: sc.lines()[-1].startswith("M-x"), "M-x opened no prompt")
        s.send("\x07")  # C-g
        expect(s, lambda sc: "Quit" in sc.lines()[-1] or not sc.lines()[-1].startswith("M-x"), "C-g left the M-x prompt")
        s.settle()
        if s.screen.lines()[-1].startswith("M-x"):
            raise Failed(f"C-g did not cancel M-x\n{s.screen.dump()}")
        s.send("\x18\x06")  # C-x C-f
        expect(s, lambda sc: "Find file" in sc.lines()[-1], "C-x C-f prompted for no file")
        s.send("\x07")
        s.settle()
        # M-: evaluates: the frame is the terminal's, with no window system.
        s.send("\x1b:")
        expect(s, lambda sc: "Eval" in sc.lines()[-1], "M-: opened no prompt")
        s.send("(list (frame-width) (frame-height) window-system (display-graphic-p) (tty-type) (display-color-cells))\r")
        expect(s, has("(80 24 nil nil \"xterm-256color\" 16777216)"), "the frame is not the terminal's")
        # The cursor's shape follows `cursor-type' (DECSCUSR).
        s.send("\x1b:(setq-default cursor-type 'bar)\r")
        expect(s, lambda sc: sc.cursor_shape == 6, "cursor-type bar did not show a bar cursor")
        s.send("\x1b:(setq-default cursor-type 'hbar)\r")
        expect(s, lambda sc: sc.cursor_shape == 4, "cursor-type hbar did not show an underline cursor")
    finally:
        s.close()


def check_sentinels_while_idle(binary, timings):
    """A child that exits while the session idles has its sentinel run at
    once: apheleia starts `diff' from prettier's sentinel, and format on
    save waited for the next timer when the exit went unreported."""
    path = scratch_file("sentinels.txt", "sentinels check\n")
    s = Session(binary, [path])
    try:
        expect(s, has("sentinels check"), "the file never showed")
        s.settle()
        s.send("\x1b:")
        expect(s, lambda sc: "Eval" in sc.lines()[-1], "M-: opened no prompt")
        # (a) exits at 300ms and its sentinel starts (b), as prettier's
        # starts `diff', which exits at once; (c) closes its output and
        # exits at 500ms. Each sentinel shows what has run, so the screen
        # says when the last one ran.
        done = "(lambda (name) (lambda (_p _e) (push name tc-r) (message \"tc-ran %s.\" (string-join (sort (copy-sequence tc-r) #'string<) \"+\"))))"
        s.send(
            f"(let ((done {done})) (setq tc-r nil)"
            " (make-process :name \"tc-a\" :command '(\"sh\" \"-c\" \"sleep 0.3; echo a\")"
            "  :sentinel (lambda (p e) (funcall (funcall done \"a\") p e)"
            "   (make-process :name \"tc-b\" :command '(\"sh\" \"-c\" \"echo b\") :sentinel (funcall done \"b\"))))"
            " (make-process :name \"tc-c\" :command '(\"sh\" \"-c\" \"exec 1>&- 2>&-; sleep 0.5\") :sentinel (funcall done \"c\"))"
            " nil)\r")
        sent = time.monotonic()
        ran = s.wait_for(has("tc-ran a+b+c."), 5.0)
        elapsed = time.monotonic() - sent
        timings["all_sentinels_ms"] = elapsed * 1e3
        if not ran or elapsed > 1.2:
            raise Failed(f"the sentinels ran {elapsed:.2f}s after the start, not by 1.2s\n{s.screen.dump()}")
    finally:
        s.close()


def check_resize(binary, timings):
    path = scratch_file("resize.txt", "".join(f"line {i:03d} " + "x" * 50 + "\n" for i in range(100)))
    s = Session(binary, [path], cols=80, rows=24)
    try:
        expect(s, has("line 000"), "the file never showed")
        expect(s, lambda sc: "resize.txt" in sc.lines()[22], "no mode line on row 23 at 80x24")
        s.settle()
        s.resize(50, 12)
        os.kill(s.pid, signal.SIGWINCH)
        expect(s, lambda sc: "resize.txt" in sc.lines()[10], "no mode line on row 11 after resizing to 50x12")
        s.settle()
        lines = s.screen.lines()
        # A long line truncated or continued at column 50.
        if not lines[0].startswith("line 000 ") or not (lines[0].endswith("\\") or lines[0].endswith("$")):
            raise Failed(f"line 0 does not end at the new width with a continuation mark\n{s.screen.dump()}")
        s.resize(100, 30)
        os.kill(s.pid, signal.SIGWINCH)
        expect(s, lambda sc: "resize.txt" in sc.lines()[28], "no mode line on row 29 after growing to 100x30")
        expect(s, lambda sc: "line 026" in sc.text(), "the window did not grow to show more lines")
    finally:
        s.close()


def check_wide(binary, timings):
    text = "ab漢字cd|\n😀x|\néa|\n"
    path = scratch_file("wide.txt", text)
    s = Session(binary, [path])
    try:
        expect(s, has("|"), "the file never showed")
        s.settle()
        lines = s.screen.lines()
        # Each `|' sits where its columns put it: 漢字 and 😀 are two columns each.
        cols = []
        for i, expected in enumerate([8, 3, 2]):
            line = s.screen.cells[i]
            # Column of `|': count cells, a wide character's second being "".
            at = next((c for c, ch in enumerate(line) if ch == "|"), None)
            cols.append(at)
            if at != expected:
                raise Failed(f"row {i}: `|' at column {at}, expected {expected}\n{s.screen.dump()}")
        # Point moves over a wide character by one character and two columns.
        s.send("\x01\x06\x06\x06")  # C-a C-f C-f C-f: after 漢
        s.settle()
        if (s.screen.row, s.screen.col) != (0, 4):
            raise Failed(f"cursor at {(s.screen.row, s.screen.col)} after a b 漢, expected (0, 4)\n{s.screen.dump()}")
    finally:
        s.close()


def check_mouse_and_keys(binary, timings):
    """An SGR click moves point; arrows and a kitty-protocol key arrive as keys."""
    path = scratch_file("mouse.txt", "0123456789\nsecond\n")
    s = Session(binary, [path])
    try:
        expect(s, has("0123456789"), "the file never showed")
        s.settle()
        s.send("\x1b[<0;6;1M\x1b[<0;6;1m")  # click column 6, row 1 (1-based)
        expect(s, lambda sc: (sc.row, sc.col) == (0, 5), "a click at column 6 did not move point there")
        s.send("\x1b[B")  # down
        expect(s, lambda sc: (sc.row, sc.col) == (1, 5), "the down arrow did not move point down")
        s.send("\x1b[101;5u")  # kitty C-e: end of line
        expect(s, lambda sc: (sc.row, sc.col) == (1, 6), "kitty-protocol C-e did not end the line")
    finally:
        s.close()


def check_sigterm_restores(binary, timings):
    """SIGTERM gives the terminal back as it was."""
    path = scratch_file("term.txt", "terminate me\n")
    s = Session(binary, [path])
    try:
        expect(s, has("terminate me"), "the file never showed")
        s.settle()
        os.kill(s.pid, signal.SIGTERM)
        status = s.reap(block=True, timeout=10)
        s.pump(0.2)
        lflag = s.termios_flags()[3]
        if not (lflag & termios.ICANON and lflag & termios.ECHO) or s.screen.alt is not None:
            raise Failed(f"after SIGTERM (status {status}) lflag={lflag:#x} alt={s.screen.alt is not None}")
    finally:
        s.close()


def check_planted_failure(binary, timings):
    """A check that must fail: the driver reports red."""
    path = scratch_file("planted.txt", "what is there\n")
    s = Session(binary, [path])
    try:
        expect(s, has("what is there"), "the file never showed")
        expect(s, has("text that is not there"), "planted failure: the screen lacks text that is not there", timeout=1.0)
    finally:
        s.close()


CHECKS = {
    "open-type-save-quit": check_open_type_save_quit,
    "minibuffer": check_minibuffer,
    "sentinels-while-idle": check_sentinels_while_idle,
    "resize": check_resize,
    "wide": check_wide,
    "mouse-and-keys": check_mouse_and_keys,
    "sigterm-restores": check_sigterm_restores,
}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=os.path.join(ROOT, "target", "release", "doomed"))
    parser.add_argument("--only", nargs="*")
    parser.add_argument("--planted-failure", action="store_true")
    args = parser.parse_args()
    checks = dict(CHECKS)
    if args.planted_failure:
        checks = {"planted-failure": check_planted_failure}
    if args.only:
        checks = {k: v for k, v in checks.items() if k in args.only}
    failed = 0
    for name, check in checks.items():
        timings = {}
        started = time.monotonic()
        try:
            check(args.binary, timings)
            verdict = "PASS"
        except Failed as e:
            verdict = "FAIL"
            failed += 1
            print(f"--- {name}: {e}")
        extra = " ".join(f"{k}={v:.1f}" if isinstance(v, float) else f"{k}=[{v}]" for k, v in timings.items())
        print(f"{verdict} {name} ({time.monotonic() - started:.1f}s) {extra}".rstrip())
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()

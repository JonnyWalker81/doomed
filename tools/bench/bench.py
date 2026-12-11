#!/usr/bin/env python3
"""Terminal-editor latency harness for neomacs.

Drives any terminal editor through a pseudo-terminal (120x40, TERM=xterm-256color),
timestamps every read() of the pty itself, and verifies from the editor that the keys
had their effect. Python 3 standard library only.

Rerun everything:
    python3 -I /Users/phantom/Repositories/neomacs/tools/bench/bench.py all
Pieces: corpus | floor | run --editors nvim,emacs --scenarios keystroke --runs 10 | selftest

Add an editor: add one Adapter(...) to ADAPTERS (argv prefix + the key bytes for its
states). neomacs, when it exists, is a copy of NVIM with argv_prefix=("neomacs",) and
a splash marker, because it takes `neomacs FILE` and evil's vim keys.

Method notes (details in the JSON written next to this file):
  * Latency = time from the start of os.write(key) to the read() that returned the last
    byte of the burst the key caused. A burst ends at the first inter-read gap larger
    than the quiescence window W. The window never adds to the number (we timestamp the
    last byte, not the moment we gave up waiting); it only decides which late bytes
    count. Raw time-to-first-byte is reported beside it, and a sweep of W shows how
    much the choice matters. Capture continues past W (to CAPTURE_QUIET) so that bytes
    arriving after the burst are counted as `late_bytes`, not silently dropped.
  * Terminal queries (DA1, DSR, OSC 10/11, DECRQM, XTVERSION) are answered by the
    harness as a real terminal would; without that, nvim waits ~300 ms and Emacs ~450 ms
    at startup for replies that never come.
"""
import argparse
import ctypes
import dataclasses
import datetime
import fcntl
import hashlib
import json
import math
import os
import platform
import random
import re
import select
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import termios
import time
import traceback
import tty
from dataclasses import dataclass, field
from typing import Callable, Optional

HERE = os.path.dirname(os.path.abspath(__file__))
ROWS, COLS = 40, 120
SCRATCH = "/private/tmp/claude-501/s/633463594803/scratchpad"
DEFAULT_CORPUS = os.path.join(SCRATCH, "bench-corpus")
DEFAULT_WORK = os.path.join(SCRATCH, "bench-work")

# Quiescence windows (seconds). CAPTURE_* is how long we keep listening after the last
# byte; HEAD_W is the window the headline number uses; SWEEP_W is reported alongside.
EVENT_CAPTURE_QUIET = 0.060
EVENT_HEAD_W = 0.020
EVENT_SWEEP_W = (0.005, 0.010, 0.020, 0.030, 0.050)
SHOT_CAPTURE_QUIET = 0.300
SHOT_HEAD_W = 0.050
SHOT_SWEEP_W = (0.010, 0.020, 0.050, 0.100, 0.200)

KEY_TARGET_LINE = 20000
MOTION_START_LINE = 10000
NKEYS = 200
NPAGES = 100


# ----------------------------------------------------------------------------- corpus

WORDS = ["alpha", "beta", "gamma", "delta", "omega", "buffer", "cursor", "window", "frame",
         "region", "symbol", "string", "vector", "table", "index", "count", "width", "height",
         "offset", "token", "parser", "lexer", "widget", "signal", "handle", "render"]
TYPES = ["u8", "u32", "i64", "usize", "f64", "bool", "String", "Vec<u8>"]


def corpus_line(i: int, rng: random.Random) -> str:
    """One source-like line. Lowercase `foo` appears on every third line, never as Foo/FOO
    (Emacs replace-string folds case, nvim :s does not; keeping one spelling keeps both equal)."""
    a, b, c = rng.choice(WORDS), rng.choice(WORDS), rng.choice(WORDS)
    t, u = rng.choice(TYPES), rng.choice(TYPES)
    n = rng.randrange(1000)
    ind = " " * (4 * rng.randrange(4))
    k = rng.randrange(9)
    foo = "foo" if i % 3 == 0 else a
    if k == 0:
        s = f"fn {foo}_{b}(ctx: &mut Ctx, {c}: {t}) -> Result<{u}, Error> {{"
    elif k == 1:
        s = f"let {a}_{foo} = ctx.{b}({c}).map_err(|e| Error::{b.title()}(e))?;"
    elif k == 2:
        s = f"if {a} > {n} && {foo}.{b}() != {c} {{ return Err(Error::Limit({n})); }}"
    elif k == 3:
        s = f"// {a} {b} {foo} handling for {c}, see issue #{n}"
    elif k == 4:
        s = f"pub struct {a.title()}{b.title()} {{ pub {foo}: {t}, pub {c}: {u} }}"
    elif k == 5:
        s = f"for ({a}, {foo}) in {b}.iter().enumerate() {{ total += {a} * {n}; }}"
    elif k == 6:
        s = ""
    elif k == 7:
        s = f"const {a.upper()}_{b.upper()}: {t} = {n}; // {foo}"
    else:
        s = f"match {foo}.{a}() {{ Some({b}) => {c}.push({b}), None => continue, }}"
    s = f"{ind}{s}"
    return f"{s} // L{i:06d}"


def gen_corpus(corpus_dir: str) -> dict:
    os.makedirs(corpus_dir, exist_ok=True)
    out = {}
    for key, fname, min_bytes, min_lines in (("src", "src40k.rs", 0, 40000), ("big", "big15mb.txt", 15_000_000, 0),
                                              ("mid", "src8k.rs", 0, 8000)):
        rng = random.Random(0x4E454F4D + len(key))
        lines, size, i = [], 0, 0
        while i < min_lines or size < min_bytes:
            i += 1
            ln = corpus_line(i, rng)
            lines.append(ln)
            size += len(ln) + 1
        data = ("\n".join(lines) + "\n").encode()
        path = os.path.join(corpus_dir, fname)
        if not (os.path.exists(path) and open(path, "rb").read() == data):
            with open(path, "wb") as f:
                f.write(data)
        text = data.decode()
        out[key] = dict(path=path, lines=len(lines), bytes=len(data), sha256=hashlib.sha256(data).hexdigest(),
                        foo_lines=sum(1 for l in lines if "foo" in l), foo_occurrences=text.count("foo"),
                        case_variants=len(re.findall(r"(?i)foo", text)) - text.count("foo"),
                        max_line_len=max(map(len, lines)), last_token=f"L{len(lines):06d}")
    with open(os.path.join(corpus_dir, "manifest.json"), "w") as f:
        json.dump(out, f, indent=1)
    assert all(v["case_variants"] == 0 and v["max_line_len"] < COLS for v in out.values())
    return out


# ------------------------------------------------------------------ CPU time of a child

_libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib")


class _TaskInfo(ctypes.Structure):
    _fields_ = [("virtual", ctypes.c_uint64), ("resident", ctypes.c_uint64), ("user", ctypes.c_uint64),
                ("system", ctypes.c_uint64), ("t_user", ctypes.c_uint64), ("t_system", ctypes.c_uint64)] + \
               [(f"i{i}", ctypes.c_int32) for i in range(12)]


class _Timebase(ctypes.Structure):
    _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]


_tb = _Timebase()
_libc.mach_timebase_info(ctypes.byref(_tb))


def _own_cpu_ms(pid: int) -> float:
    ti = _TaskInfo()
    if _libc.proc_pidinfo(pid, 4, 0, ctypes.byref(ti), ctypes.sizeof(ti)) != ctypes.sizeof(ti):   # PROC_PIDTASKINFO
        return 0.0
    return (ti.user + ti.system) * _tb.numer / _tb.denom / 1e6


def descendants(pid: int) -> list:
    buf = (ctypes.c_int * 64)()
    n = _libc.proc_listchildpids(pid, buf, ctypes.sizeof(buf))
    kids = [c for c in list(buf)[:max(n, 0)] if c > 0]
    return kids + [g for c in kids for g in descendants(c)]


def proc_cpu_ms(pid: int) -> float:
    """CPU of the process and its live descendants. nvim's TUI is a client process that spawns the
    editor core as a child (`nvim --embed`), so the child pid alone misses almost all of the work."""
    buf = (ctypes.c_int * 64)()
    n = _libc.proc_listchildpids(pid, buf, ctypes.sizeof(buf))
    return _own_cpu_ms(pid) + sum(proc_cpu_ms(c) for c in list(buf)[:max(n, 0)] if c > 0)


# ------------------------------------------------------------------- terminal responder

class Responder:
    """Answers terminal queries the way a real terminal emulator would."""
    PATTERNS = [
        (re.compile(rb"\x1b\[c"), lambda m: b"\x1b[?62;22c"),
        (re.compile(rb"\x1b\[>0c"), lambda m: b"\x1b[>0;276;0c"),
        (re.compile(rb"\x1b\[5n"), lambda m: b"\x1b[0n"),
        (re.compile(rb"\x1b\[6n"), lambda m: b"\x1b[1;1R"),
        (re.compile(rb"\x1b\]11;\?(\x07|\x1b\\)"), lambda m: b"\x1b]11;rgb:0000/0000/0000" + m.group(1)),
        (re.compile(rb"\x1b\]10;\?(\x07|\x1b\\)"), lambda m: b"\x1b]10;rgb:ffff/ffff/ffff" + m.group(1)),
        (re.compile(rb"\x1b\[\?(\d+)\$p"), lambda m: b"\x1b[?" + m.group(1) + b";0$y"),
        (re.compile(rb"\x1b\[>0?q"), lambda m: b"\x1bP>|bench-pty 1\x1b\\"),
    ]

    def __init__(self):
        self.tail = b""
        self.answered = 0

    def feed(self, data: bytes) -> bytes:
        buf = self.tail + data
        reply, cut = b"", 0
        for rx, fn in self.PATTERNS:
            for m in rx.finditer(buf):
                reply += fn(m)
                cut = max(cut, m.end())
                self.answered += 1
        self.tail = buf[cut:][-64:]
        return reply


# ----------------------------------------------------------------------------- session

@dataclass
class Capture:
    chunks: list            # [(t_abs, nbytes)]
    data: bytes
    ok: bool                # tokens all seen / at least one byte seen
    tok_idx: Optional[int]  # chunk index at which the last required token completed
    eof: bool


SESSIONS = []     # every Session made since the last run_once cleared it (stats are read from the last)


class Session:
    def __init__(self, argv, cwd, prompts=(), raw_tty=False, env_extra=(), graceful=None):
        self.argv, self.prompts, self.fired = list(argv), list(prompts), set()
        self.graceful = graceful          # keys that end the editor cleanly in close(), so it can print its stats
        self.stats_text = b""             # everything read after the editor's `neomacs-stats` marker appeared
        self._tail = b""
        SESSIONS.append(self)
        self.responder = Responder()
        self.eof = False
        self.status = None
        master, slave = os.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
        if raw_tty:
            tty.setraw(slave)
        env = {k: os.environ[k] for k in ("PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR") if k in os.environ}
        # nvim keeps swap files in $XDG_STATE_HOME keyed by path; a stale one from a killed run would
        # block the next run on an E325 prompt, so each session gets its own state dir.
        env.update(TERM="xterm-256color", LANG="en_US.UTF-8", XDG_STATE_HOME=os.path.join(cwd, ".state"))
        env.update(dict(env_extra))
        self.t_spawn = time.perf_counter()
        pid = os.fork()
        if pid == 0:
            try:
                os.setsid()
                fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
                for fd in (0, 1, 2):
                    os.dup2(slave, fd)
                os.close(master)
                os.close(slave)
                os.chdir(cwd)
                os.execvpe(argv[0], argv, env)
            finally:
                os._exit(127)
        os.close(slave)
        self.pid, self.fd = pid, master

    def send(self, b: bytes) -> float:
        t = time.perf_counter()
        try:
            os.write(self.fd, b)
        except OSError as e:
            raise Fail(f"write to the pty failed ({e}); the editor exited early")
        return t

    def _handle(self, d: bytes, data: bytearray):
        reply = self.responder.feed(d)
        if reply:
            os.write(self.fd, reply)
        data += d
        if self.stats_text or b"neomacs-stats" in self._tail + d:
            self.stats_text += d
        self._tail = d[-16:]
        for trig, rep in self.prompts:
            if trig not in self.fired and trig in data[-(len(trig) + len(d)):]:
                self.fired.add(trig)
                os.write(self.fd, rep)

    def capture(self, tokens=(), quiet=EVENT_CAPTURE_QUIET, first_timeout=2.0, timeout=30.0) -> Capture:
        """Read and timestamp until `tokens` have all appeared (if given) and then `quiet`
        seconds pass with no output; or, with no tokens, until one burst has been followed by
        `quiet` of silence. Nothing is ever left undrained."""
        start = time.perf_counter()
        deadline = start + timeout
        chunks, data = [], bytearray()
        pending, tok_idx, last = set(tokens), None, None
        while True:
            now = time.perf_counter()
            if pending:
                limit = deadline
            elif not chunks:
                limit = start + first_timeout
            else:
                limit = last + quiet
            rem = min(limit, deadline) - now
            if rem <= 0:
                break
            if not select.select([self.fd], [], [], rem)[0]:
                continue
            try:
                d = os.read(self.fd, 65536)
            except OSError:
                d = b""
            t = time.perf_counter()
            if not d:
                self.eof = True
                break
            before = len(data)
            self._handle(d, data)
            chunks.append((t, len(d)))
            last = t
            for tok in list(pending):
                if data.find(tok, max(0, before - len(tok))) >= 0:
                    pending.discard(tok)
                    if not pending:
                        tok_idx = len(chunks) - 1
        ok = (not pending) if tokens else bool(chunks)
        return Capture(chunks, bytes(data), ok, tok_idx, self.eof)

    def settle(self, quiet=0.3, timeout=10.0, tokens=()):
        return self.capture(tokens=tokens, quiet=quiet, first_timeout=quiet, timeout=timeout)

    def cpu_ms(self) -> float:
        """User+system CPU time the child has used so far (libproc; `ps` is blocked in the sandbox)."""
        return proc_cpu_ms(self.pid)

    def wait_exit(self, timeout=10.0):
        """Drain until the child exits. Returns (seconds_since_call_start, exit_status or None)."""
        t0 = time.perf_counter()
        data = bytearray()
        while time.perf_counter() - t0 < timeout:
            r = select.select([self.fd], [], [], 0.002)[0]
            if r:
                try:
                    d = os.read(self.fd, 65536)
                except OSError:
                    d = b""
                if d:
                    self._handle(d, data)
            pid, st = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                self.status = st
                return time.perf_counter() - t0, st
        return None, None

    def close(self):
        if self.status is None and self.graceful and not self.eof:
            try:
                os.write(self.fd, self.graceful)
                self.wait_exit(4.0)
            except OSError:
                pass
        # nvim's TUI client spawns the editor core (`nvim --embed`) as a child; killing only the client
        # orphans the core. Collect the whole tree first, then kill it all.
        tree = descendants(self.pid) if self.status is None else []
        for victim in tree:
            try:
                os.kill(victim, signal.SIGKILL)
            except ProcessLookupError:
                pass
        if self.status is None:
            try:
                os.kill(self.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            try:
                os.waitpid(self.pid, 0)
            except ChildProcessError:
                pass
        try:
            os.close(self.fd)
        except OSError:
            pass


# ------------------------------------------------------------------------------ adapters

@dataclass(frozen=True)
class Adapter:
    name: str
    argv_prefix: tuple
    splash: bytes                      # text of the no-file startup screen
    quit_keys: bytes
    goto: Callable[[int], bytes]       # go to line N
    top: bytes
    bottom: bytes
    insert_on: bytes                   # enter insert state (b"" if always inserting)
    insert_off: bytes                  # back to normal state
    motion: bytes                      # one line down
    pagedown: bytes
    save: Callable[[str], bytes]       # write the buffer to PATH without ending the session
    cursor_query: Callable[[str], bytes]   # write the 1-based cursor line number to PATH
    subst_prep: bytes                  # everything for the whole-file substitution except the commit key
    subst_commit: bytes
    subst_done: Callable[[int, int], bytes]  # (occurrences, lines) -> text the editor prints when finished
    startup_prompts: tuple = ()
    quit_prompts: tuple = ()
    scenarios: tuple = ("cold_start", "open_40k", "open_15mb", "keystroke", "motion", "bulk_replace", "scroll",
                       "keystroke_lnabs", "motion_lnabs", "keystroke_lnrel", "motion_lnrel",
                       "keystroke_mid", "motion_mid", "keystroke_mid_lnrel", "motion_mid_lnrel")
    env: tuple = ()                    # extra environment, (name, value) pairs
    check_screen: bool = True          # False for planted-failure adapters whose screen shows nothing useful
    label: str = ""
    settle_s: float = 0.0              # after first paint, drain until this long a quiet before the keys start (async plugins)
    needs_env: str = ""                # name of an env var that must be set for this adapter to run (else NOT MEASURED)
    collect_stats: bool = False        # editor prints `neomacs-stats k=v ...` to stderr on exit; parse it into the run
    ln_abs: bytes = b""                # keys that turn absolute line numbers on in the current buffer
    ln_rel: bytes = b""                # keys that turn relative line numbers on (current line shown as 0 or its number)

    def argv(self, file=None):
        return list(self.argv_prefix) + ([file] if file else [])


def bare_nvim() -> str:
    """`nvim` on this machine is a nixvim wrapper whose --cmd lines put ~40 plugins on the runtimepath,
    and --clean does not remove them. Benchmark the unwrapped binary so `--clean` means clean."""
    exe = shutil.which("nvim")
    try:
        txt = open(os.path.realpath(exe), errors="replace").read()
        m = re.search(r'exec "([^"]*neovim-unwrapped[^"]*/bin/nvim)"', txt)
        if m and os.path.exists(m.group(1)):
            return m.group(1)
    except (OSError, UnicodeDecodeError):
        pass
    return exe


NVIM_BIN = bare_nvim()
NVIM_ESC = b"\x1c\x0e"   # <C-\><C-n>: to normal state from anywhere, no ESC-prefix ambiguity
NVIM = Adapter(
    name="nvim", argv_prefix=(NVIM_BIN, "--clean"), splash=b"NVIM v",
    quit_keys=NVIM_ESC + b":qa!\r",
    goto=lambda n: NVIM_ESC + b"%dG0" % n, top=NVIM_ESC + b"gg", bottom=NVIM_ESC + b"G",
    insert_on=b"i", insert_off=NVIM_ESC, motion=b"j", pagedown=b"\x06",
    save=lambda p: NVIM_ESC + b":w! %s\r" % p.encode(),
    cursor_query=lambda p: NVIM_ESC + (":call writefile([line('.')], '%s')\r" % p).encode(),
    subst_prep=NVIM_ESC + b":%s/foo/bar/g", subst_commit=b"\r",
    subst_done=lambda occ, lines: b"%d substitutions on %d lines" % (occ, lines),
    ln_abs=NVIM_ESC + b":set number norelativenumber\r", ln_rel=NVIM_ESC + b":set number relativenumber\r",
    label="bare nvim --clean (unwrapped binary, no config, no plugins)",
)
# nvim-user: the `nvim` on PATH (a nixvim wrapper whose config is ~40 plugins: treesitter, blink.cmp, copilot,
# supermaven, an LSP set that includes rust_analyzer, lualine, gitsigns...) run the way the user runs it, no --clean.
# Nothing of the user's is written and no credentials are readable: HOME and the XDG dirs point at a scratch tree.
# The data dir is a copy-on-write clone of ~/.local/share/nvim so parsers and plugin data still load. Cargo/rustup
# stay at their real (read-only) homes so rust-analyzer's rustup shim can find its toolchain.
NVIM_USER_HOME = os.environ.get("BENCH_NVIM_USER_HOME", os.path.join(SCRATCH, "nvim-user-home"))
NVIM_USER = dataclasses.replace(
    NVIM, name="nvim-user", argv_prefix=(shutil.which("nvim"),), splash=b"Recent Files", settle_s=1.5,
    env=(("HOME", NVIM_USER_HOME), ("XDG_DATA_HOME", os.path.join(NVIM_USER_HOME, "share")),
         ("XDG_CONFIG_HOME", os.path.join(NVIM_USER_HOME, "config")), ("XDG_CACHE_HOME", os.path.join(NVIM_USER_HOME, "cache")),
         ("CARGO_HOME", os.path.expanduser("~/.cargo")), ("RUSTUP_HOME", os.path.expanduser("~/.rustup"))),
    label="the user's nixvim config (about 40 plugins), no --clean, state redirected to scratch")
EMACS = Adapter(
    name="emacs", argv_prefix=("emacs", "-nw", "-Q"), splash=b"GNU Emacs",
    quit_keys=b"\x18\x03",
    goto=lambda n: b"\x1bgg%d\r" % n, top=b"\x1b<", bottom=b"\x1b>",
    insert_on=b"", insert_off=b"", motion=b"\x0e", pagedown=b"\x16",
    save=lambda p: b"\x18\x17\x01\x0b%s\r" % p.encode(),
    cursor_query=lambda p: b"\x1b:" + ('(write-region (number-to-string (line-number-at-pos)) nil "%s")\r' % p).encode(),
    subst_prep=b"\x1b<\x1bxreplace-string\rfoo\rbar", subst_commit=b"\r",
    subst_done=lambda occ, lines: b"Replaced %d occurrences" % occ,
    startup_prompts=((b"really open", b"y"),),
    ln_abs=b"\x1bxdisplay-line-numbers-mode\r", ln_rel=b"\x1b:(setq display-line-numbers 'relative)\r",
)
# neomacs today: vanilla romacs Lisp, GNU Emacs keys, no init file (so the emacs -Q adapter's keys apply).
# The binary is a copy made at the start of the session so a rebuild cannot change it mid-run; the copy does
# not sit next to the build record, so the Lisp tree is named with ROMACS_RUNTIME_ROOT.
NEOMACS_BIN = os.environ.get("BENCH_NEOMACS_BIN", os.path.join(SCRATCH, "bench-bin", "neomacs"))
NEOMACS_ROOT = os.environ.get("BENCH_NEOMACS_ROOT", os.path.join(os.path.dirname(os.path.dirname(HERE)), "vendor", "romacs"))
NEOMACS = dataclasses.replace(
    EMACS, name="neomacs", argv_prefix=(NEOMACS_BIN,), splash=b"This buffer is for text that is not saved",
    collect_stats=True,
    env=(("NEOMACS_TTY_STATS", "1"), ("ROMACS_RUNTIME_ROOT", NEOMACS_ROOT)),
    label="vanilla romacs Lisp, no init file, GNU Emacs keys")
# neomacs-doom: neomacs with the user's Doom config (evil, vim keys). The tty frontend does not load an init file
# yet, so this is not run unless BENCH_NEOMACS_DOOM_BIN names a binary that does. Then also set
# BENCH_NEOMACS_DOOM_ENV="NAME=VALUE,NAME=VALUE" for whatever points it at the Doom tree (its init directory, DOOMDIR),
# and BENCH_NEOMACS_DOOM_ARGS="--flag,--flag" for argv between the binary and the file.
# Keys are evil's: C-g leaves nothing half-typed (ESC would combine with the next byte into a Meta key), `i` / ESC
# enter and leave insert state, `:` is ex, C-f pages, and M-: reads a Lisp form for the cursor-line probe.
def _doom_env():
    pairs = [kv.split("=", 1) for kv in os.environ.get("BENCH_NEOMACS_DOOM_ENV", "").split(",") if "=" in kv]
    return tuple(("NEOMACS_TTY_STATS", "1"),) + tuple((k, v) for k, v in pairs)


NEOMACS_DOOM = dataclasses.replace(
    NVIM, name="neomacs-doom",
    argv_prefix=(os.environ.get("BENCH_NEOMACS_DOOM_BIN", NEOMACS_BIN),) + tuple(a for a in os.environ.get("BENCH_NEOMACS_DOOM_ARGS", "").split(",") if a),
    splash=b"DOOM v", needs_env="BENCH_NEOMACS_DOOM_BIN", collect_stats=True, env=_doom_env(),
    quit_keys=b"\x07:qa!\r", goto=lambda n: b"\x07%dG0" % n, top=b"\x07gg", bottom=b"\x07G",
    insert_off=b"\x1b", pagedown=b"\x06",
    save=lambda p: b"\x07:w! %s\r" % p.encode(),
    cursor_query=lambda p: b"\x1b:" + ('(write-region (number-to-string (line-number-at-pos)) nil "%s")\r' % p).encode(),
    subst_prep=b"\x07:%s/foo/bar/g", subst_done=lambda occ, lines: b"%d substitutions on %d lines" % (occ, lines),
    ln_abs=b"\x1b:(setq display-line-numbers t)\r", ln_rel=b"\x1b:(setq display-line-numbers 'relative)\r",
    label="neomacs with the Doom config (evil keys); runs only when BENCH_NEOMACS_DOOM_BIN is set")
# Doom: the user's own ~/.config/emacs is not bootable on the installed Emacs (it was synced for 31.1;
# `doom sync` would modify it), so Doom runs from a scratch copy that was re-synced for this Emacs.
DOOM_COPY = os.environ.get("BENCH_DOOM_COPY", os.path.join(SCRATCH, "doom-copy"))
EMACS_DOOM = dataclasses.replace(
    EMACS, name="emacs-doom", argv_prefix=("emacs", "-nw", "--init-directory", os.path.join(DOOM_COPY, "emacs")),
    splash=b"DOOM v", quit_prompts=((b"Really", b"y"),), scenarios=("cold_start",),
    env=(("DOOMDIR", os.path.join(DOOM_COPY, "doom.d")),),
    label="startup only; Doom Emacs from a scratch copy of the user's config, not the user's tree")

# Planted-failure adapters: they speak nvim's keys to something that cannot honour them.
PLANTED = {
    # cat gets the vim keys minus <C-\\> (a tty turns that into SIGQUIT, which would end the run early)
    "cat-as-vim": dataclasses.replace(
        NVIM, name="cat-as-vim", argv_prefix=("sh", "-c", "exec cat"), check_screen=False, label="vim keys sent to `cat`",
        goto=lambda n: b"%dG0" % n, insert_off=b"\x1b", save=lambda p: b"\x1b:w! %s\r" % p.encode()),
    "nvim-readonly": dataclasses.replace(NVIM, name="nvim-readonly", argv_prefix=(NVIM_BIN, "--clean", "-M"),
                                        label="nvim -M (modifications and writes disabled)"),
    "emacs-readonly-buffer": dataclasses.replace(
        EMACS, name="emacs-readonly-buffer", label="emacs with the visited buffer read-only; write-file still succeeds"),
}
ADAPTERS = {a.name: a for a in (NVIM_USER, NVIM, EMACS, NEOMACS, NEOMACS_DOOM, EMACS_DOOM)}


def open_argv(ad: Adapter, file: Optional[str]):
    argv = ad.argv(file)
    if ad.name == "emacs-readonly-buffer":
        argv += ["--eval", "(setq buffer-read-only t)"]
    return argv


# ------------------------------------------------------------------------ stats helpers

def pct(xs, p):
    s = sorted(xs)
    k = (len(s) - 1) * p / 100
    f, c = math.floor(k), math.ceil(k)
    return s[f] + (s[c] - s[f]) * (k - f)


def spread(xs):
    return dict(n=len(xs), median=pct(xs, 50), min=min(xs), max=max(xs), p25=pct(xs, 25), p75=pct(xs, 75))


def bimodal(xs):
    """Ashman's D on the best 2-means split of log values; flagged only when each mode holds
    >=10% (and >=2) of the samples and the mode medians differ by >=30%."""
    n = len(xs)
    if n < 8:
        return None
    v = sorted(math.log(max(x, 1e-6)) for x in xs)
    s1 = [0.0]
    s2 = [0.0]
    for x in v:
        s1.append(s1[-1] + x)
        s2.append(s2[-1] + x * x)
    best = None
    for k in range(2, n - 1):
        m1, m2 = s1[k] / k, (s1[n] - s1[k]) / (n - k)
        sse = (s2[k] - k * m1 * m1) + ((s2[n] - s2[k]) - (n - k) * m2 * m2)
        if best is None or sse < best[0]:
            best = (sse, k, m1, m2)
    _, k, m1, m2 = best
    if min(k, n - k) < max(2, 0.1 * n) or m2 - m1 < math.log(1.3):
        return None
    v1 = (s2[k] - k * m1 * m1) / k
    v2 = ((s2[n] - s2[k]) - (n - k) * m2 * m2) / (n - k)
    d = math.sqrt(2) * (m2 - m1) / math.sqrt(v1 + v2 + 1e-12)
    if d < 2:
        return None
    return dict(D=round(d, 2), low_mode_ms=round(math.exp(m1), 3), high_mode_ms=round(math.exp(m2), 3),
                high_mode_fraction=round((n - k) / n, 3))


def spearman(ys):
    n = len(ys)
    if n < 5:
        return 0.0
    order = sorted(range(n), key=lambda i: ys[i])
    rank = [0] * n
    for r, i in enumerate(order):
        rank[i] = r
    d2 = sum((i - rank[i]) ** 2 for i in range(n))
    return 1 - 6 * d2 / (n * (n * n - 1))


def drift_flag(run_values):
    if len(run_values) < 6:
        return dict(spearman=None, second_half_vs_first=None, flagged=False, note="fewer than 6 runs")
    rho = spearman(run_values)
    h = len(run_values) // 2
    a, b = statistics.median(run_values[:h]), statistics.median(run_values[-h:])
    rel = (b - a) / a if a else 0.0
    return dict(spearman=round(rho, 2), second_half_vs_first=round(rel, 3),
                flagged=bool(abs(rho) >= 0.7 and abs(rel) >= 0.10))


# ------------------------------------------------------------------------- measurement

def burst_end(chunks, start, w):
    i = start
    while i + 1 < len(chunks) and chunks[i + 1][0] - chunks[i][0] <= w:
        i += 1
    return i


def analyze(chunks, t0, sweep, start=0):
    """Latency record for one stimulus: first byte, and last byte of the burst under each window."""
    ev = dict(first_ms=(chunks[0][0] - t0) * 1e3, bytes=sum(n for _, n in chunks), chunks=len(chunks))
    if start:
        ev["token_ms"] = (chunks[start][0] - t0) * 1e3
    ev["last_ms"], ev["late_bytes"] = {}, {}
    for w in sweep:
        i = burst_end(chunks, start, w)
        ev["last_ms"][str(int(w * 1000))] = (chunks[i][0] - t0) * 1e3
        ev["late_bytes"][str(int(w * 1000))] = sum(n for _, n in chunks[i + 1:])
    return ev


class Fail(Exception):
    pass


@dataclass
class Ctx:
    corpus: dict
    work: str
    run_id: str
    nkeys: int = NKEYS
    npages: int = NPAGES

    def run_dir(self):
        d = os.path.join(self.work, self.run_id)
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d)
        return d

    def copy_corpus(self, key, d):
        dst = os.path.join(d, os.path.basename(self.corpus[key]["path"]))
        shutil.copyfile(self.corpus[key]["path"], dst)
        return dst


def file_tokens(corpus_entry):
    return (b"L000001", b"L000035")


def open_editor(ad, ctx, d, key, quiet=SHOT_CAPTURE_QUIET, probe_settle=False):
    """Spawn the editor on a per-run copy of a corpus file and wait for the first full paint."""
    path = ctx.copy_corpus(key, d) if key else None
    sess = Session(open_argv(ad, path), cwd=d, prompts=ad.startup_prompts, env_extra=ad.env,
                   graceful=ad.quit_keys if ad.collect_stats else None)
    toks = () if not ad.check_screen else ((file_tokens(None)) if key else (ad.splash,))
    cap = sess.capture(tokens=toks, quiet=quiet, first_timeout=quiet if not toks else 20, timeout=60)
    if toks and not cap.ok:
        sess.close()
        raise Fail(f"first paint never showed {toks!r} within 60 s")
    if not cap.chunks and ad.check_screen:
        sess.close()
        raise Fail("no output at startup")
    ev = analyze(cap.chunks, sess.t_spawn, SHOT_SWEEP_W, start=cap.tok_idx or 0) if cap.chunks else {}
    if ev and (ad.settle_s or probe_settle):
        late = sess.capture(quiet=max(ad.settle_s, 1.0), first_timeout=max(ad.settle_s, 1.0), timeout=10)
        ev["settled_ms"] = ((late.chunks[-1][0] if late.chunks else cap.chunks[-1][0]) - sess.t_spawn) * 1e3
        ev["settle_bytes"] = len(late.data)
    return sess, path, ev


def quit_editor(ad, sess):
    t = sess.send(ad.quit_keys)
    for trig, rep in ad.quit_prompts:
        cap = sess.settle(0.3, timeout=3, tokens=())
        if trig in cap.data:
            sess.send(rep)
    el, st = sess.wait_exit(10)
    if el is None:
        raise Fail("editor did not exit within 10 s of the quit keys")
    if not (os.WIFEXITED(st) and os.WEXITSTATUS(st) == 0):
        raise Fail(f"editor exit status {st}")
    return (time.perf_counter() - t) * 1e3


def wait_file(sess, path, size=None, timeout=15.0):
    """Keep draining the pty until `path` exists (and has `size` bytes if given)."""
    t_end = time.perf_counter() + timeout
    while time.perf_counter() < t_end:
        sess.settle(0.05, timeout=0.3)
        if os.path.exists(path) and (size is None and os.path.getsize(path) > 0 or os.path.getsize(path) == size):
            sess.settle(0.05, timeout=0.2)
            return True
    return os.path.exists(path)


def check_buffer(sess, ad, d, expected: bytes, tag):
    out = os.path.join(d, f"saved-{tag}.txt")
    sess.send(ad.save(out))
    wait_file(sess, out, size=len(expected))
    if not os.path.exists(out):
        raise Fail("effect check: editor never wrote the buffer out (keys had no editing effect)")
    got = open(out, "rb").read()
    if got != expected:
        gl, el = got.split(b"\n"), expected.split(b"\n")
        diff = next((i + 1 for i, (a, b) in enumerate(zip(gl, el)) if a != b), min(len(gl), len(el)) + 1)
        raise Fail(f"effect check: buffer differs from expected (got {len(got)} B, want {len(expected)} B, "
                   f"first differing line {diff})")


def query_cursor_line(sess, ad, d, tag):
    out = os.path.join(d, f"cursor-{tag}.txt")
    sess.send(ad.cursor_query(out))
    wait_file(sess, out)
    if not os.path.exists(out):
        raise Fail("effect check: cursor-line query produced no file")
    return int(open(out).read().strip())


def goto_and_wait(sess, ad, n):
    sess.send(ad.goto(n))
    sess.settle(0.3, timeout=15, tokens=(b"L%06d" % n,) if ad.check_screen else ())


def event_loop(sess, keys_iter, label):
    """Send each key and time it. Every key must cause screen output."""
    events, cpu0 = [], sess.cpu_ms()
    t_loop = time.perf_counter()
    for i, key in enumerate(keys_iter):
        t0 = sess.send(key)
        cap = sess.capture(quiet=EVENT_CAPTURE_QUIET, first_timeout=2.0)
        if not cap.chunks:
            raise Fail(f"{label}: no screen update within 2 s for event {i}")
        events.append(analyze(cap.chunks, t0, EVENT_SWEEP_W))
    cpu1 = sess.cpu_ms()
    return events, dict(cpu_ms_per_event=(cpu1 - cpu0) / len(events), wall_ms_per_event=(time.perf_counter() - t_loop) * 1e3 / len(events))


# ---------------------------------------------------------------------------- scenarios

def sc_cold_start(ad, ctx, d):
    sess, _, ev = open_editor(ad, ctx, d, None, probe_settle=True)
    try:
        cpu = sess.cpu_ms()
        quit_ms = quit_editor(ad, sess)
    finally:
        sess.close()
    return dict(events=[ev], extras=dict(editor_cpu_ms=cpu, quit_ms=quit_ms, responder_answers=sess.responder.answered,
                                         settled_ms=ev.get("settled_ms", 0), settle_bytes=ev.get("settle_bytes", 0)), head_w="50")


def sc_open(key):
    def run(ad, ctx, d):
        sess, _, ev = open_editor(ad, ctx, d, key, probe_settle=True)
        try:
            cpu = sess.cpu_ms()
            # effect check: jump to the end and see the last line of the file on screen
            sess.send(ad.bottom)
            cap = sess.settle(0.3, timeout=20, tokens=(ctx.corpus[key]["last_token"].encode(),))
            if not cap.ok:
                raise Fail(f"effect check: last line {ctx.corpus[key]['last_token']} never appeared after jumping to end")
            quit_ms = quit_editor(ad, sess)
        finally:
            sess.close()
        return dict(events=[ev], extras=dict(editor_cpu_ms=cpu, quit_ms=quit_ms, settled_ms=ev.get("settled_ms", 0),
                                             settle_bytes=ev.get("settle_bytes", 0)), head_w="50")
    return run


def enable_line_numbers(sess, ad, mode):
    """mode 'abs' or 'rel'. Then check the gutter is on screen: the editor shows the target line's number."""
    sess.send(ad.ln_abs if mode == "abs" else ad.ln_rel)
    sess.settle(0.3, timeout=10)


def check_gutter(sess, ad, mode, line):
    """After a goto to LINE with numbers on, read the row gutters from the bytes the editor wrote.
    Absolute: five-digit numbers near LINE start many rows. Relative: small offsets 1..19 start many rows
    and at most the cursor row (vim's `number relativenumber`) shows an absolute number."""
    sess.send(ad.goto(line))
    cap = sess.settle(0.3, timeout=15, tokens=(b"L%06d" % line,))
    txt = re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]|\r\n", b"\x00", cap.data)
    absn = {int(m) for m in re.findall(rb"\x00 *(\d{5}) ", txt)}
    reln = {int(m) for m in re.findall(rb"\x00 *(\d{1,2}) ", txt)} & set(range(1, 20))
    if mode == "abs" and len(absn) < 10:
        raise Fail(f"effect check: absolute line numbers on, but only {len(absn)} gutter numbers near {line} were drawn")
    if mode == "rel" and (len(reln) < 8 or len(absn) > 2):
        raise Fail(f"effect check: relative line numbers on, but gutter shows {len(reln)} distinct offsets and "
                   f"{len(absn)} absolute numbers")


def sc_keystroke(ad, ctx, d, ln=None, key="src", target=KEY_TARGET_LINE):
    sess, path, _ = open_editor(ad, ctx, d, key)
    try:
        if ln:
            enable_line_numbers(sess, ad, ln)
            check_gutter(sess, ad, ln, target)
        else:
            goto_and_wait(sess, ad, target)
        if ad.insert_on:
            sess.send(ad.insert_on)
            sess.settle(0.3, timeout=5)
        typed = bytes(ord("a") + i % 26 for i in range(ctx.nkeys))
        events, extras = event_loop(sess, (typed[i:i + 1] for i in range(ctx.nkeys)), "keystroke")
        if ad.insert_off:
            sess.send(ad.insert_off)
            sess.settle(0.3, timeout=5)
        lines = open(path, "rb").read().split(b"\n")
        lines[target - 1] = typed + lines[target - 1]
        check_buffer(sess, ad, d, b"\n".join(lines), "key")
    finally:
        sess.close()
    return dict(events=events, extras=extras, head_w="20")


def sc_motion(ad, ctx, d, ln=None, key="src", start=MOTION_START_LINE):
    sess, path, _ = open_editor(ad, ctx, d, key)
    try:
        if ln:
            enable_line_numbers(sess, ad, ln)
            check_gutter(sess, ad, ln, start)
        else:
            goto_and_wait(sess, ad, start)
        events, extras = event_loop(sess, (ad.motion for _ in range(ctx.nkeys)), "motion")
        line = query_cursor_line(sess, ad, d, "motion")
        if line != start + ctx.nkeys:
            raise Fail(f"effect check: cursor on line {line}, expected {start + ctx.nkeys}")
    finally:
        sess.close()
    return dict(events=events, extras=extras, head_w="20")


def sc_scroll(ad, ctx, d):
    sess, path, _ = open_editor(ad, ctx, d, "src")
    try:
        events, extras = event_loop(sess, (ad.pagedown for _ in range(ctx.npages)), "scroll")
        line = query_cursor_line(sess, ad, d, "scroll")
        per_page = (line - 1) / ctx.npages
        extras["lines_per_page"] = per_page
        # a page is about one screen: 36-39 lines on 40 rows. Anything far off means keys were lost.
        if not 30 <= per_page <= 40:
            raise Fail(f"effect check: cursor on line {line} after {ctx.npages} page-downs ({per_page:.1f} lines/page)")
    finally:
        sess.close()
    return dict(events=events, extras=extras, head_w="20")


def sc_bulk(ad, ctx, d):
    entry = ctx.corpus["src"]
    sess, path, _ = open_editor(ad, ctx, d, "src")
    try:
        text = open(path, "rb").read()
        sess.send(ad.subst_prep)
        sess.settle(0.5, timeout=10)
        cpu0 = sess.cpu_ms()
        t0 = sess.send(ad.subst_commit)
        done = ad.subst_done(entry["foo_occurrences"], entry["foo_lines"])
        cap = sess.capture(tokens=(done,), quiet=SHOT_CAPTURE_QUIET, first_timeout=60, timeout=120)
        if not cap.ok:
            raise Fail(f"effect check: editor never reported {done!r}")
        cpu1 = sess.cpu_ms()
        ev = analyze(cap.chunks, t0, SHOT_SWEEP_W, start=cap.tok_idx or 0)
        check_buffer(sess, ad, d, text.replace(b"foo", b"bar"), "bulk")
    finally:
        sess.close()
    return dict(events=[ev], extras=dict(editor_cpu_ms=cpu1 - cpu0, occurrences=entry["foo_occurrences"]), head_w="50")


SCENARIOS = {"cold_start": sc_cold_start, "open_40k": sc_open("src"), "open_15mb": sc_open("big"),
             "keystroke": sc_keystroke, "motion": sc_motion, "bulk_replace": sc_bulk, "scroll": sc_scroll,
             # line-number variants (the user's Doom config turns on relative numbers)
             "keystroke_lnabs": lambda ad, ctx, d: sc_keystroke(ad, ctx, d, "abs"),
             "motion_lnabs": lambda ad, ctx, d: sc_motion(ad, ctx, d, "abs"),
             "keystroke_lnrel": lambda ad, ctx, d: sc_keystroke(ad, ctx, d, "rel"),
             "motion_lnrel": lambda ad, ctx, d: sc_motion(ad, ctx, d, "rel"),
             # the same on an 8000-line, 0.6 MB file: below the user's snacks `bigfile` threshold (1.5 MB), so the
             # config's treesitter, LSP and gutter features are all active, as on a normal source file
             "keystroke_mid": lambda ad, ctx, d: sc_keystroke(ad, ctx, d, key="mid", target=4000),
             "motion_mid": lambda ad, ctx, d: sc_motion(ad, ctx, d, key="mid", start=2000),
             "keystroke_mid_lnrel": lambda ad, ctx, d: sc_keystroke(ad, ctx, d, "rel", key="mid", target=4000),
             "motion_mid_lnrel": lambda ad, ctx, d: sc_motion(ad, ctx, d, "rel", key="mid", start=2000)}


def run_once(ad, scn, ctx):
    d = ctx.run_dir()
    t = time.time()
    SESSIONS.clear()
    try:
        r = SCENARIOS[scn](ad, ctx, d)
        r.update(ok=True, why="")
    except Fail as e:
        r = dict(ok=False, why=str(e), events=[], extras={})
    except Exception:
        r = dict(ok=False, why="harness error: " + traceback.format_exc(limit=3), events=[], extras={})
    r["wall_s"] = time.time() - t
    for sess in SESSIONS:
        m = re.search(rb"neomacs-stats ([^\r\n]*)", sess.stats_text)
        if m:
            r["internal_stats"] = {k: float(v) for k, v in (kv.split("=") for kv in m.group(1).decode().split())}
    shutil.rmtree(d, ignore_errors=True)
    return r


# ----------------------------------------------------------------------------- summary

def summarize(runs):
    failed = [dict(run=i, why=r["why"]) for i, r in enumerate(runs) if not r["ok"]]
    if failed:
        return dict(status="FAILED", n_runs=len(runs), n_failed=len(failed), failed_runs=failed[:5])
    w = runs[0]["head_w"]
    sweep = sorted(runs[0]["events"][0]["last_ms"], key=int)
    ev_all = [e for r in runs for e in r["events"]]
    last = [e["last_ms"][w] for e in ev_all]
    first = [e["first_ms"] for e in ev_all]
    run_med = [statistics.median(e["last_ms"][w] for e in r["events"]) for r in runs]
    out = dict(status="OK", n_runs=len(runs), events_per_run=len(runs[0]["events"]), window_ms=int(w),
               last_byte_ms=dict(per_run_median=spread(run_med), pooled=dict(p50=pct(last, 50), p95=pct(last, 95), p99=pct(last, 99), max=max(last))),
               first_byte_ms=dict(per_run_median=spread([statistics.median(e["first_ms"] for e in r["events"]) for r in runs]),
                                  pooled=dict(p50=pct(first, 50), p95=pct(first, 95), max=max(first))),
               per_run_p95_last_ms=spread([pct([e["last_ms"][w] for e in r["events"]], 95) for r in runs]) if len(runs[0]["events"]) > 1 else None,
               per_run_max_last_ms=spread([max(e["last_ms"][w] for e in r["events"]) for r in runs]) if len(runs[0]["events"]) > 1 else None,
               window_sweep_median_ms={s: statistics.median(e["last_ms"][s] for e in ev_all) for s in sweep},
               late_bytes_after_window=dict(events_with_late_bytes=sum(1 for e in ev_all if e["late_bytes"][w] > 0), events=len(ev_all)),
               flags=[])
    if "token_ms" in ev_all[0]:
        out["token_ms"] = spread([e["token_ms"] for e in ev_all])
    ex_keys = runs[0]["extras"].keys()
    out["extras"] = {k: spread([r["extras"][k] for r in runs]) for k in ex_keys if all(isinstance(r["extras"].get(k), (int, float)) for r in runs)}
    stat_runs = [r["internal_stats"] for r in runs if "internal_stats" in r]
    if stat_runs:
        out["internal_stats_median"] = {k: statistics.median(x[k] for x in stat_runs) for k in stat_runs[0] if all(k in x for x in stat_runs)}
        out["internal_stats_runs_with_report"] = len(stat_runs)
    out["drift_across_runs"] = drift_flag(run_med)
    if out["drift_across_runs"]["flagged"]:
        out["flags"].append("DRIFT across runs")
    bm = bimodal(last)
    out["bimodal"] = bm
    if bm:
        out["flags"].append("BIMODAL")
    if len(runs[0]["events"]) >= 40:
        q = len(runs[0]["events"]) // 4
        ratios = [statistics.median(e["last_ms"][w] for e in r["events"][-q:]) / statistics.median(e["last_ms"][w] for e in r["events"][:q]) for r in runs]
        out["within_run_last_quarter_over_first_quarter"] = statistics.median(ratios)
        if not 0.8 <= out["within_run_last_quarter_over_first_quarter"] <= 1.25:
            out["flags"].append("DRIFT within runs")
    # a spread wider than 25% of the median between runs is noisy even without a flag
    sp = out["last_byte_ms"]["per_run_median"]
    if sp["median"] and (sp["max"] - sp["min"]) / sp["median"] > 0.25:
        out["flags"].append("NOISY (run medians span >25% of median)")
    return out


def system_info():
    def ver(cmd):
        try:
            return subprocess.run(cmd, capture_output=True, text=True).stdout.splitlines()[0]
        except Exception as e:
            return str(e)
    return dict(date=datetime.datetime.now().isoformat(timespec="seconds"), machine=platform.platform(),
                cpus=os.cpu_count(), python=platform.python_version(), nvim=ver([NVIM_BIN, "--version"]), nvim_binary=NVIM_BIN, nvim_path_wrapper=shutil.which("nvim"),
                emacs=ver(["emacs", "--version"]), loadavg=os.getloadavg(), term=f"xterm-256color {COLS}x{ROWS}")


# ------------------------------------------------------------------------------ floor

def floor(n_start=40, n_keys=300):
    """Cost of the harness+pty with no editor: spawn-to-first-byte of /bin/echo, and the
    write()->read() round trip through a raw pty to `cat` (the kernel pty and one tiny process)."""
    starts = []
    for _ in range(n_start):
        s = Session(["/bin/echo", "R"], cwd="/")
        cap = s.capture(quiet=0.02, first_timeout=2)
        starts.append(dict(first_ms=(cap.chunks[0][0] - s.t_spawn) * 1e3, last_ms=(cap.chunks[-1][0] - s.t_spawn) * 1e3))
        s.wait_exit(2)
        s.close()
    s = Session(["/bin/cat"], cwd="/", raw_tty=True)
    time.sleep(0.05)
    evs = []
    for i in range(n_keys):
        t0 = s.send(b"x")
        cap = s.capture(quiet=EVENT_CAPTURE_QUIET, first_timeout=2)
        evs.append(analyze(cap.chunks, t0, EVENT_SWEEP_W))
    s.close()
    f = [e["first_ms"] for e in evs]
    w = str(int(EVENT_HEAD_W * 1000))
    la = [e["last_ms"][w] for e in evs]
    return dict(
        spawn_echo_first_byte_ms=spread([x["first_ms"] for x in starts]),
        cat_roundtrip_first_byte_ms=dict(p50=pct(f, 50), p95=pct(f, 95), max=max(f)),
        cat_roundtrip_last_byte_ms=dict(p50=pct(la, 50), p95=pct(la, 95), max=max(la)),
        n_starts=n_start, n_keys=n_keys)


# ------------------------------------------------------------------------------ selftest

def selftest(corpus, work):
    res = {}
    for name, ad in PLANTED.items():
        ctx = Ctx(corpus, work, f"selftest-{name}", nkeys=30)
        r = run_once(ad, "keystroke", ctx)
        s = summarize([r])
        res[name] = dict(label=ad.label, summary=s, caught=s["status"] == "FAILED")
    return res


# -------------------------------------------------------------------------------- report

def fmt_row(scn, ed, s):
    if s["status"] != "OK":
        return f"{scn:13} {ed:11} FAILED  ({s['n_failed']}/{s['n_runs']} runs) {s['failed_runs'][0]['why'][:110]}"
    lb, fb = s["last_byte_ms"], s["first_byte_ms"]
    m = lb["per_run_median"]
    line = (f"{scn:13} {ed:11} n={s['n_runs']:<3} W={s['window_ms']:<3}ms last-byte median {m['median']:9.2f} "
            f"[{m['min']:.2f}..{m['max']:.2f}] first-byte {fb['per_run_median']['median']:8.2f}")
    if s["events_per_run"] > 1:
        p = lb["pooled"]
        line += f" | pooled p50 {p['p50']:.2f} p95 {p['p95']:.2f} max {p['max']:.2f}"
    if s["flags"]:
        line += "  FLAGS: " + ",".join(s["flags"])
    return line


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["all", "corpus", "floor", "run", "selftest"])
    ap.add_argument("--corpus", default=DEFAULT_CORPUS)
    ap.add_argument("--work", default=DEFAULT_WORK)
    ap.add_argument("--editors", default="nvim-user,nvim,emacs,neomacs,neomacs-doom")
    ap.add_argument("--scenarios", default=",".join(NVIM.scenarios))
    ap.add_argument("--runs", type=int, default=10)
    ap.add_argument("--doom-runs", type=int, default=10)
    ap.add_argument("--out", default=os.path.join(HERE, "results", f"neomacs-{datetime.date.today().isoformat()}.json"))
    a = ap.parse_args()

    corpus = gen_corpus(a.corpus)
    os.makedirs(a.work, exist_ok=True)
    os.makedirs(os.path.dirname(a.out), exist_ok=True)
    if a.cmd == "corpus":
        print(json.dumps(corpus, indent=1))
        return
    result = dict(system=system_info(), corpus=corpus,
                  windows=dict(event_capture_quiet_ms=EVENT_CAPTURE_QUIET * 1e3, event_headline_ms=EVENT_HEAD_W * 1e3,
                               event_sweep_ms=[w * 1e3 for w in EVENT_SWEEP_W], shot_capture_quiet_ms=SHOT_CAPTURE_QUIET * 1e3,
                               shot_headline_ms=SHOT_HEAD_W * 1e3, shot_sweep_ms=[w * 1e3 for w in SHOT_SWEEP_W]),
                  scenarios={}, raw={})
    if a.cmd in ("all", "floor"):
        result["floor"] = floor()
        print("floor:", json.dumps(result["floor"], indent=1))
    if a.cmd in ("all", "selftest"):
        result["selftest"] = selftest(corpus, a.work)
        for k, v in result["selftest"].items():
            print(f"selftest {k:22} caught={v['caught']}  {v['summary'].get('failed_runs', [{}])[0].get('why', v['summary'])}")
    if a.cmd in ("all", "run"):
        eds = [ADAPTERS[e] for e in a.editors.split(",")]
        if a.cmd == "all":
            result["load_before"] = os.getloadavg()
        for scn in a.scenarios.split(","):
            group = [ad for ad in eds if scn in ad.scenarios and (not ad.needs_env or os.environ.get(ad.needs_env))]
            result.setdefault("loadavg_at_scenario_start", {})[scn] = os.getloadavg()
            for ad in eds:
                if ad.needs_env and not os.environ.get(ad.needs_env) and scn in ad.scenarios:
                    result["scenarios"].setdefault(scn, {})[ad.name] = dict(status="NOT MEASURED", why=f"{ad.needs_env} is not set")
            runs = {ad.name: [] for ad in group}
            for i in range(a.runs):                 # alternate editors run by run so drift hits both
                for ad in group:
                    runs[ad.name].append(run_once(ad, scn, Ctx(corpus, a.work, f"{scn}-{ad.name}-{i}")))
            for ad in group:
                s = summarize(runs[ad.name])
                result["scenarios"].setdefault(scn, {})[ad.name] = s
                result["raw"].setdefault(scn, {})[ad.name] = runs[ad.name]
                print(fmt_row(scn, ad.name, s), flush=True)
        if a.cmd == "all" and not os.path.isdir(DOOM_COPY):
            result["scenarios"].setdefault("cold_start", {})["emacs-doom"] = dict(status="NOT MEASURED", why=f"no Doom copy at {DOOM_COPY}")
        elif a.cmd == "all":
            runs = [run_once(EMACS_DOOM, "cold_start", Ctx(corpus, a.work, f"doom-{i}")) for i in range(a.doom_runs)]
            s = summarize(runs)
            result["scenarios"].setdefault("cold_start", {})["emacs-doom"] = s
            result["raw"].setdefault("cold_start", {})["emacs-doom"] = runs
            print(fmt_row("cold_start", "emacs-doom", s), flush=True)
            result["load_after"] = os.getloadavg()
    with open(a.out, "w") as f:
        json.dump(result, f, indent=1)
    print("wrote", a.out)


if __name__ == "__main__":
    main()

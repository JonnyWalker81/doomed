#!/usr/bin/env python3
"""Terminal-editor latency harness: neomacs against Neovim with the user's config.

Drives each editor through a pseudo-terminal (120x40, TERM=xterm-256color), timestamps
every read() of the pty, and checks from the editor (saved file, cursor position) that
each scenario's keys did their work. Python 3 standard library only. See README.md.

    python3 -I tools/bench/bench.py floor
    python3 -I tools/bench/bench.py selftest
    python3 -I tools/bench/bench.py probe  --editors nvim-user,neomacs-doom
    python3 -I tools/bench/bench.py run    --editors nvim-user,neomacs-doom --scenarios keystroke --runs 5

Method (details land in the JSON):
  * Latency = start of os.write(key) to the read() that returned the last byte of the
    burst the key caused. A burst ends at the first inter-read gap longer than the
    window W; the window only decides which late bytes belong to the key, it never adds
    to the number. First-byte time and a sweep over W are reported beside it.
  * Keys are paced: one key every PACE_S (or right after the previous burst if that
    took longer), like steady typing. Bytes that arrive between bursts (idle timers,
    async plugin paints) are counted as `between_bytes`, not as latency.
  * Before the keys start, the editor's whole process tree must use < IDLE_CPU_MS of
    CPU in an IDLE_WINDOW_S window (deferred package loads, parsers, timers done).
  * Every editor runs in its own session and process group. The harness kills the
    group and every descendant (TERM, then KILL after a short grace) on normal exit,
    on error, on SIGTERM/SIGINT/SIGHUP, and at the next start for anything a SIGKILLed
    harness left behind (a pid ledger in the work dir).
"""
import argparse
import atexit
import ctypes
import dataclasses
import datetime
import fcntl
import hashlib
import importlib.util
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
REPO = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, os.path.join(REPO, "tools", "tty-check"))
from tty_check import Screen  # noqa: E402  (the VT model the tty checks use)
ROWS, COLS = 40, 120
SCRATCH = os.environ.get("BENCH_SCRATCH", "/private/tmp/claude-501/s/633463594803/scratchpad")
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
PACE_S = float(os.environ.get("BENCH_PACE_S", "0.120"))  # one key every 120 ms: about 100 words a minute
IDLE_WINDOW_S, IDLE_CPU_MS, IDLE_TIMEOUT_S = 1.0, 20.0, 90.0

MID_LINE = 20000               # middle of the 40k-line file
FORBIDDEN_CHILDREN = ("rust-analyzer", "copilot", "sm-agent", "node")

# ----------------------------------------------------------------------------- corpus

WORDS = ["alpha", "beta", "gamma", "delta", "omega", "buffer", "cursor", "window", "frame",
         "region", "symbol", "string", "vector", "table", "index", "count", "width", "height",
         "offset", "token", "parser", "lexer", "widget", "signal", "handle", "render"]
TYPES = ["u8", "u32", "i64", "usize", "f64", "bool", "String", "Vec<u8>"]


def corpus_line(i: int, rng: random.Random) -> str:
    """One source-like line. Lowercase `foo` appears on every third line, never as Foo/FOO."""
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


def children(pid: int) -> list:
    buf = (ctypes.c_int * 256)()
    n = _libc.proc_listchildpids(pid, buf, ctypes.sizeof(buf))
    return [c for c in list(buf)[:max(n, 0)] if c > 0]


def descendants(pid: int) -> list:
    kids = children(pid)
    return kids + [g for c in kids for g in descendants(c)]


def proc_name(pid: int) -> str:
    buf = ctypes.create_string_buffer(256)
    n = _libc.proc_name(pid, buf, 256)
    return buf.raw[:max(n, 0)].decode(errors="replace")


def proc_cpu_ms(pid: int) -> float:
    """CPU of the process and its live descendants (nvim's TUI runs the core as a child, `nvim --embed`)."""
    return _own_cpu_ms(pid) + sum(proc_cpu_ms(c) for c in children(pid))


def alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


# ------------------------------------------------------------ process-group bookkeeping

LIVE = {}                                    # pid -> Session not yet reaped
LEDGER = os.path.join(DEFAULT_WORK, ".live-pids.json")


def _write_ledger():
    os.makedirs(os.path.dirname(LEDGER), exist_ok=True)
    tmp = LEDGER + ".tmp"
    with open(tmp, "w") as f:
        json.dump({str(p): dict(name=os.path.basename(s.argv[0]), tree=s.tree_seen) for p, s in LIVE.items()}, f)
    os.replace(tmp, LEDGER)


def reap_leftovers():
    """Kill what a harness killed by SIGKILL left behind: each ledger pid's group, and every pid
    seen in its tree, if that pid still runs a program of the recorded kind."""
    try:
        left = json.load(open(LEDGER))
    except (OSError, ValueError):
        return []
    killed = []
    for pid_s, rec in left.items():
        pid = int(pid_s)
        for p in [pid] + [int(x) for x in rec.get("tree", [])]:
            name = proc_name(p) if alive(p) else ""
            if name and (name == rec["name"] or name.startswith(("nvim", "neomacs", "emacs", "cat"))):
                try:
                    if p == pid:
                        os.killpg(p, signal.SIGKILL)
                    os.kill(p, signal.SIGKILL)
                except (ProcessLookupError, PermissionError):
                    pass
                killed.append((p, name))
    os.remove(LEDGER)
    return killed


def reap_all():
    for s in list(LIVE.values()):
        try:
            s.kill_tree()
        except Fail as e:
            print("reap:", e, file=sys.stderr)


def _on_signal(signum, _frame):
    reap_all()
    sys.exit(128 + signum)


# ------------------------------------------------------------------- terminal responder

class Responder:
    """Answers terminal queries the way a real terminal emulator would."""
    PATTERNS = [
        (re.compile(rb"\x1b\[c"), lambda m: b"\x1b[?62;22c"),
        (re.compile(rb"\x1b\[>0?c"), lambda m: b"\x1b[>0;276;0c"),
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


SESSIONS = []     # every Session made since the last run_once cleared it


class Fail(Exception):
    pass


class Session:
    def __init__(self, argv, cwd, prompts=(), raw_tty=False, env=None, graceful=None):
        self.argv, self.prompts, self.fired = list(argv), list(prompts), set()
        self.graceful = graceful          # keys that end the editor cleanly in close(), so it can print its stats
        self.stats_text = b""
        self._tail = b""
        self.tree_seen = []
        self.forbidden_seen = set()
        self.reaped = False
        SESSIONS.append(self)
        self.responder = Responder()
        self.screen = Screen(COLS, ROWS)
        self.backlog = bytearray()        # bytes not yet fed to the screen model (fed lazily, off the timed path)
        self.eof = False
        self.status = None
        master, slave = os.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
        if raw_tty:
            tty.setraw(slave)
        self.t_spawn = time.perf_counter()
        pid = os.fork()
        if pid == 0:
            try:
                os.setsid()               # own session and process group: pgid == pid
                fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
                for fd in (0, 1, 2):
                    os.dup2(slave, fd)
                os.close(master)
                os.close(slave)
                os.chdir(cwd)
                os.execvpe(self.argv[0], self.argv, env if env is not None else os.environ)
            finally:
                os._exit(127)
        os.close(slave)
        self.pid, self.fd = pid, master
        LIVE[pid] = self
        _write_ledger()

    def note_tree(self):
        """Remember every descendant ever seen (a reparented orphan cannot be found later), and
        any process this run must never start."""
        new = False
        for p in descendants(self.pid):
            if p not in self.tree_seen:
                self.tree_seen.append(p)
                new = True
                name = proc_name(p)
                if any(f in name for f in FORBIDDEN_CHILDREN):
                    self.forbidden_seen.add(name)
        if new:
            _write_ledger()

    def send(self, b: bytes) -> float:
        if b.startswith(b"\x07") and len(b) > 1:
            # C-g quits and discards the input queued behind it (GNU and neomacs alike): alone, then settle.
            self.send(b"\x07")
            self.capture(quiet=0.2, first_timeout=0.3, timeout=3)
            b = b[1:]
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
        self.backlog += d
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
        `quiet` of silence."""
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
            if pending:
                txt = self.screen_text()
                for tok in list(pending):
                    if tok.decode() in txt:
                        pending.discard(tok)
                if not pending:
                    tok_idx = len(chunks) - 1
        ok = (not pending) if tokens else bool(chunks)
        return Capture(chunks, bytes(data), ok, tok_idx, self.eof)

    def screen_text(self) -> str:
        if self.backlog:
            self.screen.feed(bytes(self.backlog))
            self.backlog.clear()
        return self.screen.text()

    def drain_until(self, t_end, chunks=None) -> int:
        """Read whatever arrives until t_end; returns the byte count. Appends (t, n) per read to
        `chunks` when given."""
        data = bytearray()
        while True:
            rem = t_end - time.perf_counter()
            if rem <= 0 or self.eof:
                return len(data)
            if select.select([self.fd], [], [], rem)[0]:
                try:
                    d = os.read(self.fd, 65536)
                except OSError:
                    d = b""
                if not d:
                    self.eof = True
                    return len(data)
                t = time.perf_counter()
                self._handle(d, data)
                if chunks is not None:
                    chunks.append((t, len(d)))

    def settle(self, quiet=0.3, timeout=10.0, tokens=()):
        return self.capture(tokens=tokens, quiet=quiet, first_timeout=quiet, timeout=timeout)

    def settle_idle(self, window=IDLE_WINDOW_S, cpu_ms=IDLE_CPU_MS, timeout=IDLE_TIMEOUT_S):
        """Drain until the process tree uses less than cpu_ms of CPU in `window` seconds.
        Returns (seconds waited, reached_idle)."""
        t0 = time.perf_counter()
        while time.perf_counter() - t0 < timeout:
            self.note_tree()
            c0 = self.cpu_ms()
            self.drain_until(time.perf_counter() + window)
            if self.cpu_ms() - c0 < cpu_ms:
                return time.perf_counter() - t0, True
        return time.perf_counter() - t0, False

    def cpu_ms(self) -> float:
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

    def _poll_exit(self, grace, drain=True):
        """Up to `grace` seconds for the editor and its tree to be gone, reading the pty meanwhile:
        on macOS an exiting process blocks in tty close until its unread output drains."""
        t_end = time.perf_counter() + grace
        while True:
            if self.status is None:
                try:
                    pid, st = os.waitpid(self.pid, os.WNOHANG)
                    if pid:
                        self.status = st
                except ChildProcessError:
                    self.status = -1
            if self.status is not None and not any(alive(p) for p in self.tree_seen):
                return True
            rem = t_end - time.perf_counter()
            if rem <= 0:
                return False
            if drain and self.fd is not None and select.select([self.fd], [], [], min(rem, 0.01))[0]:
                try:
                    if not os.read(self.fd, 65536):
                        self.eof = True
                except OSError:
                    self.eof = True
            else:
                time.sleep(min(rem, 0.01))

    def kill_tree(self):
        """TERM the editor's process group and every descendant ever seen, KILL after a grace.
        nvim's TUI puts its `nvim --embed` core in a process group of its own, so the group
        alone is not enough. Never blocks without a bound."""
        if self.reaped:
            return
        self.note_tree()
        groups = {self.pid}
        for p in self.tree_seen:
            try:
                groups.add(os.getpgid(p))
            except (ProcessLookupError, PermissionError):
                pass
        groups.discard(os.getpgrp())          # never our own group
        for sig, grace in ((signal.SIGTERM, 0.5), (signal.SIGKILL, 2.0)):
            for g in groups:
                try:
                    os.killpg(g, sig)
                except (ProcessLookupError, PermissionError):
                    pass
            for p in self.tree_seen:
                if alive(p):
                    try:
                        os.kill(p, sig)
                    except (ProcessLookupError, PermissionError):
                        pass
            if self._poll_exit(grace):
                break
        try:
            os.close(self.fd)                 # hang up the pty: a drain-blocked exit finishes
        except OSError:
            pass
        self.fd = None
        self._poll_exit(3.0, drain=False)
        survivors = [p for p in [self.pid] + self.tree_seen if alive(p) and (p != self.pid or self.status is None)]
        self.reaped = True
        if not survivors:
            LIVE.pop(self.pid, None)          # survivors stay in the ledger for the next start to kill
        _write_ledger()
        if survivors:
            raise Fail(f"processes survived SIGKILL: {survivors} {[proc_name(p) for p in survivors]}")

    def close(self):
        if self.reaped:
            return
        if self.status is None and self.graceful and not self.eof:
            try:
                self.send(self.graceful)
                self.wait_exit(5.0)
            except (OSError, Fail):
                pass
        self.kill_tree()


# ------------------------------------------------------------------------------ adapters

@dataclass(frozen=True)
class Adapter:
    name: str
    label: str
    argv: Callable[[Optional[str]], list]  # FILE -> argv
    env: Callable[[str], dict]             # run dir -> full environment
    esc: bytes                             # to normal state from anywhere, nothing half-typed
    quit_keys: bytes
    save: Callable[[str], bytes]           # write the whole buffer to PATH, no hooks, no session end
    query: Callable[[str, str], bytes]     # (expression kind, PATH) -> keys that write the answer to PATH
    insert_on: bytes = b"i"
    insert_off: bytes = b"\x1b"
    keys: dict = field(default_factory=dict)   # scenario key name -> bytes (j k w C-f C-d dd x / n G)
    goto: Callable[[int], bytes] = lambda n: b""
    quit_prompts: tuple = ()
    startup_prompts: tuple = ()
    collect_stats: bool = False
    available: Callable[[], str] = lambda: ""  # "" when runnable, else why not
    w_model: str = ""                       # exact `w` model name, or "" for a plausibility check only
    # keys that make the visited file's window the only, selected one (Doom opens its dashboard above it)
    post_open: Callable[[str], bytes] = lambda path: b""

    def env_for(self, d):
        return self.env(d)


def _base_env(d, extra=()):
    env = {k: os.environ[k] for k in ("PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR") if k in os.environ}
    env.update(TERM="xterm-256color", LANG="en_US.UTF-8")
    env.update(dict(extra))
    return env


def bare_nvim() -> str:
    """`nvim` here is a nixvim wrapper whose --cmd lines put its plugins on the runtimepath,
    and --clean does not remove them. Run the unwrapped binary for --clean."""
    exe = shutil.which("nvim") or "nvim"
    try:
        txt = open(os.path.realpath(exe), errors="replace").read()
        m = re.search(r'exec "([^"]*neovim-unwrapped[^"]*/bin/nvim)"', txt)
        if m and os.path.exists(m.group(1)):
            return m.group(1)
    except (OSError, UnicodeDecodeError):
        pass
    return exe


NVIM_BIN = bare_nvim()
NVIM_WRAPPER = shutil.which("nvim") or "nvim"
NVIM_ESC = b"\x1c\x0e"   # <C-\><C-n>: to normal state from anywhere
VIM_KEYS = {"j": b"j", "k": b"k", "w": b"w", "C-f": b"\x06", "C-d": b"\x04", "dd": b"dd", "x": b"x",
            "/": b"/foo", "ret": b"\r", "n": b"n", "G": b"G"}


def _nvim_query(kind, path):
    if kind == "cursor":
        return NVIM_ESC + (":call writefile([line('.') . ' ' . col('.')], '%s')\r" % path).encode()
    lua = ("local b=vim.api.nvim_get_current_buf() "
           "local ok,hl=pcall(function() return vim.treesitter.highlighter.active[b]~=nil end) "
           "local pk={} for k,_ in pairs(package.loaded) do pk[#pk+1]=k end "
           "vim.fn.writefile({vim.json.encode({filetype=vim.bo.filetype, number=vim.wo.number, "
           "relativenumber=vim.wo.relativenumber, syntax=vim.bo.syntax, treesitter=ok and hl, swapfile=vim.bo.swapfile, "
           "lsp_clients=#vim.lsp.get_clients(), lua_modules_loaded=#pk, scripts_sourced=#vim.fn.getscriptinfo(), "
           "snacks=package.loaded['snacks']~=nil, blink=package.loaded['blink.cmp']~=nil, "
           "gitsigns=package.loaded['gitsigns']~=nil, lualine=package.loaded['lualine']~=nil, "
           "spider=package.loaded['spider']~=nil, copilot=package.loaded['copilot']~=nil, "
           "w_map=vim.fn.maparg('w','n'), laststatus=vim.o.laststatus})}, '%s')" % path)
    return NVIM_ESC + b":lua " + lua.encode() + b"\r"


def _nvim_env(extra=()):
    def env(d):
        return _base_env(d, (("XDG_STATE_HOME", os.path.join(d, ".state")),) + tuple(extra))
    return env


# The user's config, held back from the network and from language servers the same way the Doom side is:
# vim.lsp.enable/start are no-ops (no rust-analyzer, no copilot language server), and supermaven's setup is a
# stub that leaves the <Tab> map the config deletes right after. State, cache and data dirs are private per run
# (the plugins and parsers live in the nix store, so this does not unload anything: see `probe`). copilot.lua's
# setup is a stub too: with no language server it pops an error notification over the buffer on every file.
NVIM_USER_GUARD = ("lua local l=vim.lsp l.enable=function() end l.start=function() end l.start_client=function() end "
                   "package.preload['supermaven-nvim']=function() return {setup=function() "
                   "vim.keymap.set('i','<Tab>','<Tab>') end} end "
                   "package.preload['copilot']=function() return {setup=function() end} end")


def _nvim_user_env(d):
    return _base_env(d, (("XDG_STATE_HOME", os.path.join(d, ".state")), ("XDG_CACHE_HOME", os.path.join(d, ".cache")),
                         ("XDG_DATA_HOME", os.path.join(d, ".data"))))


NVIM_USER = Adapter(
    name="nvim-user", label="the user's nixvim wrapper (PATH nvim) and config; LSP and AI completion held back; private state/cache/data",
    argv=lambda f: [NVIM_WRAPPER, "--cmd", NVIM_USER_GUARD] + ([f] if f else []),
    env=_nvim_user_env, esc=NVIM_ESC, quit_keys=NVIM_ESC + b":qa!\r",
    save=lambda p: NVIM_ESC + b":noautocmd w! %s\r" % p.encode(), query=_nvim_query,
    insert_off=NVIM_ESC, keys=VIM_KEYS, goto=lambda n: NVIM_ESC + b"%dG0" % n)
NVIM_CLEAN = dataclasses.replace(
    NVIM_USER, name="nvim-clean", label="unwrapped nvim --clean -n (no config, no plugins)",
    argv=lambda f: [NVIM_BIN, "--clean", "-n"] + ([f] if f else []), env=_nvim_env(), w_model="vim")


def _doom_tty():
    spec = importlib.util.spec_from_file_location("doom_tty", os.path.join(REPO, "tools", "doom-tty.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


_DOOM = {}


def _doom(emacs):
    """(env, argv-prefix) of tools/doom-tty.py's sandboxed Doom session, prepared once."""
    if emacs not in _DOOM:
        mod = _doom_tty()
        mod.prepare()
        env = dict(os.environ)
        env.pop("DOOMPROFILE", None)
        env.update(mod.environment(emacs))
        env.update(TERM="xterm-256color", LANG="en_US.UTF-8", DOOM_TTY_NO_LSP="1")
        if emacs == "neomacs":
            env["NEOMACS_TTY_STATS"] = "1"
        _DOOM[emacs] = (env, mod.argv(emacs, []))
    return _DOOM[emacs]


def _doom_available():
    missing = [k for k in ("DOOM_EMACSDIR", "DOOM_HOME", "DOOM_RUNS") if not os.environ.get(k)]
    return f"set {', '.join(missing)} (see README)" if missing else ""


def _emacs_query(kind, path):
    if kind == "cursor":
        form = '(write-region (format "%%d %%d" (line-number-at-pos) (1+ (current-column))) nil "%s")' % path
    else:
        form = ('(write-region (prin1-to-string (list :mode major-mode :line-numbers display-line-numbers '
                ':evil (bound-and-true-p evil-local-mode) :evil-state (bound-and-true-p evil-state) '
                ':font-lock font-lock-mode :so-long (bound-and-true-p so-long-minor-mode) '
                ':doom-init (and (boundp (quote doom-init-time)) doom-init-time t) :features (length features) '
                ':lsp (bound-and-true-p lsp-mode) :lsp-loaded (featurep (quote lsp-mode)) :hl-line (bound-and-true-p hl-line-mode) '
                ':modeline (bound-and-true-p doom-modeline-mode) :corfu (bound-and-true-p corfu-mode) '
                ':large-file (bound-and-true-p doom-large-file-p) :w-binding (key-binding "w") '
                ':underscore-syntax (string (char-syntax ?_)) :buffer-size (buffer-size))) nil "%s")' % path)
    return b"\x1b:" + form.encode() + b"\r"


EVIL_ESC = b"\x07"   # C-g: Doom's escape in every evil state, and nothing for the next byte to combine with
NEOMACS_BIN = os.environ.get("NEOMACS", os.path.join(REPO, "target", "release", "neomacs"))
NEOMACS_DOOM = Adapter(
    name="neomacs-doom", label="neomacs with the user's Doom config (evil keys), tools/doom-tty.py sandbox, LSP held back",
    argv=lambda f: _doom("neomacs")[1] + ([f] if f else []), env=lambda d: _doom("neomacs")[0],
    esc=EVIL_ESC, quit_keys=EVIL_ESC + b"\x1b:(kill-emacs 0)\r",
    save=lambda p: EVIL_ESC + b":w! %s\r" % p.encode(), query=_emacs_query,
    keys=VIM_KEYS, goto=lambda n: EVIL_ESC + b"%dG0" % n, collect_stats=True, available=_doom_available,
    startup_prompts=((b"really open", b"y"),),   # large-file-warning-threshold, answered at once
    post_open=lambda p: EVIL_ESC + b"\x1b:" + ('(let ((w (get-buffer-window (get-file-buffer "%s")))) (select-window w) '
                                               '(delete-other-windows w))' % p).encode() + b"\r")
EMACS_DOOM = dataclasses.replace(
    NEOMACS_DOOM, name="emacs-doom", label="GNU emacs -nw 31.2 with the same Doom sandbox and config",
    argv=lambda f: _doom("gnu")[1] + ([f] if f else []), env=lambda d: _doom("gnu")[0], collect_stats=False)
# vanilla neomacs: romacs Lisp, no init file, GNU Emacs keys. Only scenarios with a one-key Emacs equivalent run.
EMACS_KEYS = {"j": b"\x0e", "k": b"\x10", "C-f": b"\x16", "x": b"\x04", "G": b"\x1b>"}
NEOMACS = Adapter(
    name="neomacs", label="neomacs, vanilla romacs Lisp, no init file, GNU Emacs keys",
    argv=lambda f: [NEOMACS_BIN] + ([f] if f else []),
    # HOME is the run's scratch directory: the user's own would load their init file (and its
    # *Warnings* window took 9 of the 40 rows) and write to their ~/.config/emacs.
    env=lambda d: _base_env(d, (("HOME", d), ("NEOMACS_TTY_STATS", "1"), ("ROMACS_RUNTIME_ROOT", os.environ.get("ROMACS_RUNTIME_ROOT", os.path.join(REPO, "vendor", "romacs"))))
                            + tuple((k, os.environ[k]) for k in ("NEOMACS_WORLD_STORE",) if k in os.environ)),
    esc=b"\x07", quit_keys=b"\x07\x1b:(kill-emacs 0)\r",
    save=lambda p: b"\x07\x1b:" + ('(write-region nil nil "%s")' % p).encode() + b"\r", query=_emacs_query,
    insert_on=b"", insert_off=b"", keys=EMACS_KEYS, goto=lambda n: b"\x07\x1bgg%d\r\x01" % n, collect_stats=True,
    startup_prompts=((b"really open", b"y"),))

# Planted failure: nvim --clean whose keys still paint but do the wrong thing, so each effect check must go red
# (as opposed to failing on "no screen update").
WRONG_MAPS = ("nnoremap j 2j|nnoremap k 2k|nnoremap w W|nnoremap <C-f> <C-d>|nnoremap <C-d> <C-f>|"
              "nnoremap dd 2dd|nnoremap x xx|nnoremap n nn|nnoremap G gg|inoremap a b")
PLANTED = dataclasses.replace(
    NVIM_CLEAN, name="nvim-wrong", label="nvim --clean with every benchmark key remapped to a near miss",
    argv=lambda f: [NVIM_BIN, "--clean", "-n", "-c", WRONG_MAPS] + ([f] if f else []))

# A second neomacs binary (NEOMACS_B), run alternately with the first for a before/after pair, with
# its own Lisp tree when NEOMACS_B_ROOT names one (a binary and the Lisp it was built with go together;
# ROMACS_RUNTIME_ROOT is the first binary's).
NEOMACS_B_BIN = os.environ.get("NEOMACS_B", "")


def _neomacs_b_env(env):
    root = os.environ.get("NEOMACS_B_ROOT")
    return dict(env, ROMACS_RUNTIME_ROOT=root) if root else env
NEOMACS_DOOM_B = dataclasses.replace(
    NEOMACS_DOOM, name="neomacs-doom-b", label="neomacs-doom on the NEOMACS_B binary",
    argv=lambda f: [NEOMACS_B_BIN] + _doom("neomacs")[1][1:] + ([f] if f else []),
    env=lambda d: _neomacs_b_env(_doom("neomacs")[0]),
    available=lambda: _doom_available() or ("" if os.path.exists(NEOMACS_B_BIN) else "set NEOMACS_B to a neomacs binary"))
NEOMACS_B = dataclasses.replace(
    NEOMACS, name="neomacs-b", label="vanilla neomacs on the NEOMACS_B binary",
    argv=lambda f: [NEOMACS_B_BIN] + ([f] if f else []),
    env=lambda d: _neomacs_b_env(NEOMACS.env(d)),
    available=lambda: "" if os.path.exists(NEOMACS_B_BIN) else "set NEOMACS_B to a neomacs binary")

ADAPTERS = {a.name: a for a in (NVIM_USER, NVIM_CLEAN, NEOMACS, NEOMACS_DOOM, EMACS_DOOM, PLANTED, NEOMACS_DOOM_B, NEOMACS_B)}


# ------------------------------------------------------------------------ stats helpers

def pct(xs, p):
    s = sorted(xs)
    k = (len(s) - 1) * p / 100
    f, c = math.floor(k), math.ceil(k)
    return s[f] + (s[c] - s[f]) * (k - f)


def spread(xs):
    return dict(n=len(xs), median=pct(xs, 50), p90=pct(xs, 90), min=min(xs), max=max(xs))


def drift_flag(run_values):
    if len(run_values) < 5:
        return dict(flagged=False, note="fewer than 5 runs")
    h = len(run_values) // 2
    a, b = statistics.median(run_values[:h]), statistics.median(run_values[-h:])
    rel = (b - a) / a if a else 0.0
    return dict(second_half_vs_first=round(rel, 3), flagged=bool(abs(rel) >= 0.15))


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


@dataclass
class Ctx:
    corpus: dict
    work: str
    run_id: str

    def run_dir(self):
        d = os.path.join(self.work, self.run_id)
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d)
        return d

    def copy_corpus(self, key, d):
        dst = os.path.join(d, os.path.basename(self.corpus[key]["path"]))
        shutil.copyfile(self.corpus[key]["path"], dst)
        return dst


def spawn(ad, d, path):
    return Session(ad.argv(path), cwd=d, prompts=ad.startup_prompts, env=ad.env_for(d),
                   graceful=ad.quit_keys if ad.collect_stats else None)


def open_file(ad, ctx, d, key):
    """Spawn on a per-run copy of a corpus file; wait for the first paint showing its first screen,
    then for the process tree to go idle."""
    path = ctx.copy_corpus(key, d)
    sess = spawn(ad, d, path)
    cap = sess.capture(tokens=(b"L000001", b"L000010"), quiet=SHOT_CAPTURE_QUIET, timeout=120)
    if not cap.ok:
        raise Fail("first paint never showed lines 1..10 within 120 s; screen:\n" + sess.screen_text())
    first = (cap.chunks[cap.tok_idx][0] - sess.t_spawn) * 1e3
    if ad.post_open(path):
        sess.settle_idle(timeout=120)
        sess.send(ad.post_open(path))
        if not sess.capture(tokens=(b"L000030",), quiet=0.3, timeout=30).ok:
            raise Fail("setup: the file's window never filled the frame; screen:\n" + sess.screen_text())
    idle_s, idle = sess.settle_idle()
    sess.settle_info = dict(first_paint_ms=first, idle_wait_s=idle_s, reached_idle=idle)
    if not idle:
        raise Fail(f"editor never went idle ({IDLE_CPU_MS} ms CPU per {IDLE_WINDOW_S} s) within {IDLE_TIMEOUT_S} s")
    return sess, path


def quit_editor(ad, sess):
    t = sess.send(ad.quit_keys)
    for trig, rep in ad.quit_prompts:
        cap = sess.settle(0.3, timeout=3)
        if trig in cap.data:
            sess.send(rep)
    el, st = sess.wait_exit(10)
    if el is None:
        raise Fail("editor did not exit within 10 s of the quit keys")
    return (time.perf_counter() - t) * 1e3


def wait_file(sess, path, size=None, timeout=20.0):
    t_end = time.perf_counter() + timeout
    while time.perf_counter() < t_end:
        sess.settle(0.05, timeout=0.3)
        if os.path.exists(path) and os.path.getsize(path) > 0 and (size is None or os.path.getsize(path) == size):
            sess.settle(0.05, timeout=0.2)
            return True
    return os.path.exists(path)


def check_buffer(sess, ad, d, expected: bytes, tag):
    out = os.path.join(d, f"saved-{tag}.txt")
    sess.send(ad.save(out))
    wait_file(sess, out, size=len(expected))
    if not os.path.exists(out):
        raise Fail("effect check: editor never wrote the buffer out")
    got = open(out, "rb").read()
    if got != expected:
        gl, el = got.split(b"\n"), expected.split(b"\n")
        diff = next((i + 1 for i, (a, b) in enumerate(zip(gl, el)) if a != b), min(len(gl), len(el)) + 1)
        raise Fail(f"effect check: saved buffer differs from expected (got {len(got)} B, want {len(expected)} B, "
                   f"first differing line {diff}: got {gl[diff - 1][:60] if diff <= len(gl) else None!r})")


def query(sess, ad, d, kind, tag):
    out = os.path.join(d, f"{kind}-{tag}.txt")
    sess.send(ad.query(kind, out))
    wait_file(sess, out)
    if not os.path.exists(out):
        raise Fail(f"effect check: {kind} query produced no file")
    sess.settle(0.2, timeout=2)
    return open(out).read().strip()


def cursor(sess, ad, d, tag):
    line, col = query(sess, ad, d, "cursor", tag).split()
    return int(line), int(col)


def goto(sess, ad, n):
    sess.send(ad.goto(n))
    cap = sess.settle(0.3, timeout=20, tokens=(b"L%06d" % n,))
    if not cap.ok:
        raise Fail(f"setup: line {n} never appeared after goto")
    sess.settle_idle(timeout=30)


def echoed_char(screen):
    """The character just left of the cursor, looking past a line-number gutter and a
    continuation glyph to the previous row when the cursor starts a wrapped row."""
    cells, r, c = screen.cells, screen.row, screen.col
    left = "".join(cells[r][:c])
    if left.strip(" 0123456789"):
        return left[-1] if left else ""
    if r == 0:
        return ""
    prev = "".join(cells[r - 1]).rstrip("\\ ")
    return prev[-1] if prev else ""


def event_loop(sess, keys, label):
    """Send each key (paced) and time it. Every key must cause screen output."""
    events, cpu0 = [], sess.cpu_ms()
    t_loop = time.perf_counter()
    for i, key in enumerate(keys):
        t0 = sess.send(key)
        cap = sess.capture(quiet=EVENT_CAPTURE_QUIET, first_timeout=15.0, timeout=60)
        if not cap.chunks:
            raise Fail(f"{label}: no screen update within 15 s for event {i}")
        ev = analyze(cap.chunks, t0, EVENT_SWEEP_W)
        ev["between_bytes"] = sess.drain_until(t0 + PACE_S)
        events.append(ev)
    sess.note_tree()
    cpu1 = sess.cpu_ms()
    return events, dict(cpu_ms_per_event=(cpu1 - cpu0) / len(events), wall_ms_per_event=(time.perf_counter() - t_loop) * 1e3 / len(events))


def typing_loop(sess, typed, label):
    """Type TYPED open-loop, one byte every PACE_S whatever the editor is doing, as a typist
    who does not wait for the screen; each character must differ from the one before.

    Per key: echo_ms, from the write to the first read after which the screen model shows
    that character just left of the cursor (a key whose echo comes only after later keys
    were typed gets that read's time); and last_ms[w], the end of the burst holding the echo
    under quiet window w (settled). The screen model is fed after the typing, off the timed
    path."""
    cpu0 = sess.cpu_ms()
    sess.screen_text()                       # flush the backlog: from here on it holds only these bytes
    chunks, sent = [], []
    t_start = time.perf_counter()
    for i in range(len(typed)):
        sess.drain_until(t_start + i * PACE_S, chunks)
        sent.append(sess.send(typed[i:i + 1]))
    t_end = time.perf_counter() + 60
    while time.perf_counter() < t_end:       # until 1 s with no output after the last key
        n = len(chunks)
        sess.drain_until(time.perf_counter() + 1.0, chunks)
        if len(chunks) == n:
            break
    cpu1 = sess.cpu_ms()
    buf, pos = bytes(sess.backlog), 0
    sess.backlog.clear()
    echo_at, pending = [None] * len(typed), []
    for ci, (t, n) in enumerate(chunks):
        sess.screen.feed(buf[pos:pos + n])
        pos += n
        pending += [j for j in range(len(typed)) if echo_at[j] is None and j not in pending and sent[j] <= t]
        ch = echoed_char(sess.screen)
        hit = next((k for k, j in enumerate(pending) if chr(typed[j]) == ch), None)
        if hit is not None:
            for j in pending[:hit + 1]:
                echo_at[j] = ci
            pending = pending[hit + 1:]
    missing = sum(1 for e in echo_at if e is None)
    if missing > len(typed) // 20:
        raise Fail(f"{label}: {missing} of {len(typed)} typed characters never showed at the cursor (first missing #"
                   f"{echo_at.index(None)}; cursor at row {sess.screen.row} col {sess.screen.col}, {echoed_char(sess.screen)!r} left of it); "
                   "screen:\n" + sess.screen_text())
    events = []
    for j, ci in enumerate(echo_at):
        if ci is None:
            continue
        t0 = sent[j]
        ev = dict(echo_ms=(chunks[ci][0] - t0) * 1e3, first_ms=(chunks[ci][0] - t0) * 1e3, last_ms={}, late_bytes={})
        for w in EVENT_SWEEP_W:
            e = burst_end(chunks, ci, w)
            ev["last_ms"][str(int(w * 1000))] = (chunks[e][0] - t0) * 1e3
            ev["late_bytes"][str(int(w * 1000))] = 0
        events.append(ev)
    sess.note_tree()
    return events, dict(cpu_ms_per_key=(cpu1 - cpu0) / len(typed), echo_missing=missing,
                        typing_s=sent[-1] - t_start, drain_after_last_key_s=(chunks[-1][0] - sent[-1]) if chunks else 0.0)


# ------------------------------------------------------------------------ expectations

def lines_of(path):
    return open(path, "rb").read().split(b"\n")


def vim_w(lines, line, col, n, underscore_word=True):
    """Final (line, col), 1-based line and col, after n `w` from (line, col) under vim's default
    iskeyword (letters, digits, `_`) on ASCII text; lines are bytes without newlines."""
    def cls(l, c):
        s = lines[l - 1]
        if c >= len(s):
            return 0
        ch = chr(s[c])
        if ch in " \t":
            return 0
        if ch.isalnum() or (ch == "_" and underscore_word):
            return 2
        return 1

    last = len(lines) - (1 if lines and lines[-1] == b"" else 0)

    def inc(l, c):
        if c < len(lines[l - 1]):
            return l, c + 1, (0 if c + 1 < len(lines[l - 1]) else 2)
        if l < last:
            return l + 1, 0, 1
        return l, c, -1

    l, c = line, col - 1
    for _ in range(n):
        sclass = cls(l, c)
        l, c, i = inc(l, c)
        if i == -1:
            break
        if sclass != 0:
            while cls(l, c) == sclass:
                l, c, i = inc(l, c)
                if i == -1:
                    break
        while cls(l, c) == 0:
            if c == 0 and lines[l - 1] == b"":
                break
            l, c, i = inc(l, c)
            if i == -1:
                break
    return l, c + 1


# ---------------------------------------------------------------------------- scenarios

def sc_open(key):
    """Cold start on a file: spawn to the first paint of its first screen, then `G` sent at once:
    spawn to the paint showing the file's last line (the editor is usable)."""
    def run(ad, ctx, d):
        path = ctx.copy_corpus(key, d)
        last = ctx.corpus[key]["last_token"].encode()
        sess = spawn(ad, d, path)
        cap = sess.capture(tokens=(b"L000001", b"L000010"), quiet=0.0, timeout=120)
        if not cap.ok:
            raise Fail("first paint never showed lines 1..10 within 120 s")
        first = (cap.chunks[cap.tok_idx][0] - sess.t_spawn) * 1e3
        sess.send((ad.post_open(path)[1:] if ad.post_open(path) else ad.esc) + ad.keys["G"])   # no C-g: no settle in the timed path
        cap2 = sess.capture(tokens=(last,), quiet=SHOT_CAPTURE_QUIET, timeout=120)
        if not cap2.ok:
            raise Fail(f"effect check: last line {last!r} never appeared after G")
        usable = (cap2.chunks[cap2.tok_idx][0] - sess.t_spawn) * 1e3
        cpu = sess.cpu_ms()
        idle_s, _ = sess.settle_idle(timeout=120)
        sess.note_tree()
        quit_ms = quit_editor(ad, sess)
        ev = dict(first_ms=first, last_ms={"0": usable}, late_bytes={"0": 0})
        return dict(events=[ev], head_w="0", extras=dict(first_paint_ms=first, usable_ms=usable, cpu_ms_at_usable=cpu,
                                                       idle_after_usable_s=idle_s + usable / 1e3, quit_ms=quit_ms))
    return run


def sc_keystroke(key="src", target=MID_LINE, nkeys=200):
    def run(ad, ctx, d):
        sess, path = open_file(ad, ctx, d, key)
        goto(sess, ad, target)
        if ad.insert_on:
            sess.send(ad.insert_on)
            sess.settle(0.3, timeout=5)
        typed = bytes(ord("a") + i % 26 for i in range(nkeys))
        events, extras = typing_loop(sess, typed, "keystroke")
        if ad.insert_off:
            sess.send(ad.insert_off)
            sess.settle(0.4, timeout=5)
        lines = lines_of(path)
        lines[target - 1] = typed + lines[target - 1]
        check_buffer(sess, ad, d, b"\n".join(lines), "key")
        return dict(events=events, extras=extras, head_w="20")
    return run


def sc_motion(k, start, n, expect):
    """n presses of motion key k from (start, 1); expect(lines, n) gives the final (line, col) or a check."""
    def run(ad, ctx, d, key="src"):
        sess, path = open_file(ad, ctx, d, key)
        goto(sess, ad, start)
        events, extras = event_loop(sess, (ad.keys[k] for _ in range(n)), f"motion {k}")
        got = cursor(sess, ad, d, k)
        extras["final_line"], extras["final_col"] = got
        expect(ad, lines_of(path), got)
        return dict(events=events, extras=extras, head_w="20")
    return run


def exact(want):
    def check(ad, lines, got):
        if got[0] != want:
            raise Fail(f"effect check: cursor on line {got[0]}, expected {want}")
    return check


def w_check(start, n):
    def check(ad, lines, got):
        if ad.w_model == "vim":
            want = vim_w(lines, start, 1, n)
            if got != want:
                raise Fail(f"effect check: after {n} w cursor at {got}, vim's w gives {want}")
        else:
            lo, hi = vim_w(lines, start, 1, n // 3)[0], vim_w(lines, start, 1, 2 * n)[0]
            if not lo <= got[0] <= hi:
                raise Fail(f"effect check: after {n} w cursor on line {got[0]}, outside the plausible {lo}..{hi}")
    return check


def per_page(lo, hi, start, n):
    def check(ad, lines, got):
        pp = (got[0] - start) / n
        if not lo <= pp <= hi:
            raise Fail(f"effect check: cursor on line {got[0]} after {n} pages ({pp:.1f} lines/page, want {lo}..{hi})")
    return check


def sc_delete(k, n):
    def run(ad, ctx, d):
        sess, path = open_file(ad, ctx, d, "src")
        lines = lines_of(path)
        # x: a line long enough that n x's never reach its end
        target = MID_LINE if k == "dd" else next(i for i in range(MID_LINE, MID_LINE + 200) if len(lines[i - 1]) >= n + 10)
        goto(sess, ad, target)
        if k == "dd":
            # the first `d` only enters operator-pending state (evil paints a cursor change for it); the second
            # one deletes. Send the first untimed, time the second.
            def keys():
                for _ in range(n):
                    sess.send(ad.keys[k][:1])
                    sess.capture(quiet=0.15, first_timeout=0.15, timeout=3)
                    yield ad.keys[k][1:]
            events, extras = event_loop(sess, keys(), k)
        else:
            events, extras = event_loop(sess, (ad.keys[k] for _ in range(n)), k)
        if k == "dd":
            want = lines[:target - 1] + lines[target - 1 + n:]
        else:
            want = list(lines)
            want[target - 1] = lines[target - 1][n:]
        check_buffer(sess, ad, d, b"\n".join(want), k)
        return dict(events=events, extras=extras, head_w="20")
    return run


def sc_search(n=30):
    """`/foo` typed, then RET timed (the jump), then n presses of `n`. The cursor must be on the
    (n+1)th `foo` after the start."""
    def run(ad, ctx, d):
        sess, path = open_file(ad, ctx, d, "src")
        lines = lines_of(path)
        goto(sess, ad, MID_LINE)
        sess.send(ad.keys["/"])
        sess.settle(0.3, timeout=10)
        jump, _ = event_loop(sess, [ad.keys["ret"]], "search RET")
        events, extras = event_loop(sess, (ad.keys["n"] for _ in range(n)), "search n")
        # matches after the cursor (MID_LINE, column 1); one `foo` per line at most in this corpus
        hits = [i + 1 for i in range(MID_LINE - 1, len(lines)) if lines[i].find(b"foo", 1 if i + 1 == MID_LINE else 0) >= 0]
        want = hits[n]
        got = cursor(sess, ad, d, "search")
        if got[0] != want:
            raise Fail(f"effect check: cursor on line {got[0]} after /foo and {n} n, expected {want}")
        extras["ret_ms"] = jump[0]["last_ms"]["20"]
        return dict(events=events, extras=extras, head_w="20")
    return run


SCENARIOS = {
    "keystroke": sc_keystroke(),
    "motion_j": sc_motion("j", 10000, 100, exact(10100)),
    "motion_k": sc_motion("k", 10200, 100, exact(10100)),
    "motion_w": sc_motion("w", MID_LINE, 100, w_check(MID_LINE, 100)),
    "scroll_cf": sc_motion("C-f", 10000, 50, per_page(28, 40, 10000, 50)),
    "scroll_cd": sc_motion("C-d", 10000, 50, per_page(14, 22, 10000, 50)),
    "edit_dd": sc_delete("dd", 50),
    "edit_x": sc_delete("x", 40),
    "search_n": sc_search(30),
    # the same on an 8000-line, 0.6 MB file: below nvim-user's snacks bigfile (1 MiB) and Doom's large-file
    # (1 MB) thresholds, so line numbers, treesitter/font-lock and the rest of each config are active
    "keystroke_mid": sc_keystroke("mid", 4000),
    "motion_j_mid": lambda ad, ctx, d: sc_motion("j", 2000, 100, exact(2100))(ad, ctx, d, key="mid"),
    "cold_start": sc_open("src"),
    "open_15mb": sc_open("big"),
}
NEEDS = {"cold_start": ("G",), "open_15mb": ("G",), "keystroke": (), "motion_j": ("j",), "motion_k": ("k",),
         "motion_w": ("w",), "scroll_cf": ("C-f",), "scroll_cd": ("C-d",), "edit_dd": ("dd",), "edit_x": ("x",),
         "search_n": ("/", "n"), "keystroke_mid": (), "motion_j_mid": ("j",)}


def applicable(ad, scn):
    return all(k in ad.keys for k in NEEDS[scn])


def run_once(ad, scn, ctx):
    d = ctx.run_dir()
    t = time.time()
    SESSIONS.clear()
    load = os.getloadavg()[0]
    try:
        r = SCENARIOS[scn](ad, ctx, d)
        r.update(ok=True, why="")
    except Fail as e:
        r = dict(ok=False, why=str(e), events=[], extras={})
    except Exception:
        r = dict(ok=False, why="harness error: " + traceback.format_exc(limit=3), events=[], extras={})
    finally:
        for sess in SESSIONS:
            try:
                sess.close()
            except Fail as e:
                r = dict(ok=False, why=str(e), events=[], extras={})
    for sess in SESSIONS:
        if sess.forbidden_seen:
            r.update(ok=False, why=f"forbidden child process started: {sorted(sess.forbidden_seen)}")
        if hasattr(sess, "settle_info"):
            r.setdefault("extras", {}).update({k: float(v) for k, v in sess.settle_info.items()})
        m = re.search(rb"neomacs-stats ([^\r\n]*)", sess.stats_text)
        if m:
            r["internal_stats"] = {k: float(v) for k, v in (kv.split("=") for kv in m.group(1).decode().split())}
            # The snapshot's parts (romacs_vm::phase_times), when the binary reports them.
            m = re.search(rb"neomacs-phases ([^\r\n]*)", sess.stats_text)
            if m:
                r["internal_stats"].update({k: float(v) for k, v in (kv.split("=") for kv in m.group(1).decode().split())})
    r["wall_s"] = time.time() - t
    r["load1_at_start"] = load
    shutil.rmtree(d, ignore_errors=True)
    return r


# ----------------------------------------------------------------------------- summary

def summarize(runs):
    failed = [dict(run=i, why=r["why"]) for i, r in enumerate(runs) if not r["ok"]]
    if failed:
        return dict(status="FAILED", n_runs=len(runs), n_failed=len(failed), failed_runs=failed[:5])
    w = runs[0]["head_w"]
    ev_all = [e for r in runs for e in r["events"]]
    last = [e["last_ms"][w] for e in ev_all]
    first = [e["first_ms"] for e in ev_all]
    run_med = [statistics.median(e["last_ms"][w] for e in r["events"]) for r in runs]
    out = dict(status="OK", n_runs=len(runs), events_per_run=len(runs[0]["events"]), window_ms=int(w),
               last_byte_ms=dict(per_run_median=spread(run_med),
                                 pooled=dict(p50=pct(last, 50), p90=pct(last, 90), p99=pct(last, 99), max=max(last))),
               first_byte_ms=dict(pooled=dict(p50=pct(first, 50), p90=pct(first, 90), max=max(first))),
               load1=spread([r["load1_at_start"] for r in runs]), flags=[])
    if all("echo_ms" in e for e in ev_all):
        # echo: the typed character is on screen at the cursor. settled: the last byte of the key's
        # own burst, or the echo if that came later (in a later key's burst).
        echo = [e["echo_ms"] for e in ev_all]
        settled = [max(e["echo_ms"], e["last_ms"][w]) for e in ev_all]
        out["echo_ms"] = dict(per_run_median=spread([statistics.median(e["echo_ms"] for e in r["events"]) for r in runs]),
                              pooled=dict(p50=pct(echo, 50), p90=pct(echo, 90), p99=pct(echo, 99), max=max(echo)))
        out["settled_ms"] = dict(per_run_median=spread([statistics.median(max(e["echo_ms"], e["last_ms"][w]) for e in r["events"])
                                                        for r in runs]),
                                 pooled=dict(p50=pct(settled, 50), p90=pct(settled, 90), p99=pct(settled, 99), max=max(settled)))
    sweep = sorted(runs[0]["events"][0]["last_ms"], key=int)
    if len(sweep) > 1:
        out["window_sweep_p50_ms"] = {s: pct([e["last_ms"][s] for e in ev_all], 50) for s in sweep}
        out["window_sweep_p90_ms"] = {s: pct([e["last_ms"][s] for e in ev_all], 90) for s in sweep}
        out["events_with_late_bytes"] = sum(1 for e in ev_all if e["late_bytes"][w] > 0)
        out["events_with_between_bytes"] = sum(1 for e in ev_all if e.get("between_bytes"))
    ex_keys = runs[0]["extras"].keys()
    out["extras"] = {k: spread([r["extras"][k] for r in runs]) for k in ex_keys
                     if all(isinstance(r["extras"].get(k), (int, float)) for r in runs)}
    stat_runs = [r["internal_stats"] for r in runs if "internal_stats" in r]
    if stat_runs:
        out["internal_stats_median"] = {k: statistics.median(x[k] for x in stat_runs) for k in stat_runs[0] if all(k in x for x in stat_runs)}
    out["drift_across_runs"] = drift_flag(run_med)
    if out["drift_across_runs"]["flagged"]:
        out["flags"].append("DRIFT")
    sp = out["last_byte_ms"]["per_run_median"]
    if sp["median"] and (sp["max"] - sp["min"]) / sp["median"] > 0.25:
        out["flags"].append("NOISY (run medians span >25% of median)")
    return out


def system_info():
    def ver(cmd):
        try:
            return subprocess.run(cmd, capture_output=True, text=True, timeout=20).stdout.splitlines()[0]
        except Exception as e:
            return str(e)
    return dict(date=datetime.datetime.now().isoformat(timespec="seconds"), machine=platform.platform(),
                cpus=os.cpu_count(), python=platform.python_version(), nvim=ver([NVIM_BIN, "--version"]),
                nvim_binary=NVIM_BIN, nvim_wrapper=NVIM_WRAPPER, emacs=ver(["emacs", "--version"]),
                neomacs_binary=NEOMACS_BIN, neomacs_sha256=hashlib.sha256(open(NEOMACS_BIN, "rb").read()).hexdigest()[:16]
                if os.path.exists(NEOMACS_BIN) else None,
                runtime_root=os.environ.get("ROMACS_RUNTIME_ROOT"), neomacs_b_root=os.environ.get("NEOMACS_B_ROOT"),
                neomacs_b_binary=NEOMACS_B_BIN, neomacs_b_sha256=hashlib.sha256(open(NEOMACS_B_BIN, "rb").read()).hexdigest()[:16]
                if os.path.exists(NEOMACS_B_BIN) else None,
                loadavg=os.getloadavg(), term=f"xterm-256color {COLS}x{ROWS}", pace_ms=PACE_S * 1e3,
                idle=dict(window_s=IDLE_WINDOW_S, cpu_ms=IDLE_CPU_MS, timeout_s=IDLE_TIMEOUT_S))


# ------------------------------------------------------------------------------ floor

def floor(n_start=40, n_keys=300):
    """Harness+pty with no editor: spawn-to-first-byte of /bin/echo, and the write()->read()
    round trip through a raw pty to `cat`."""
    starts = []
    for _ in range(n_start):
        s = Session(["/bin/echo", "R"], cwd="/")
        cap = s.capture(quiet=0.02, first_timeout=2)
        starts.append((cap.chunks[0][0] - s.t_spawn) * 1e3)
        s.wait_exit(2)
        s.close()
    s = Session(["/bin/cat"], cwd="/", raw_tty=True)
    time.sleep(0.05)
    evs = []
    for _ in range(n_keys):
        t0 = s.send(b"x")
        cap = s.capture(quiet=EVENT_CAPTURE_QUIET, first_timeout=2)
        evs.append(analyze(cap.chunks, t0, EVENT_SWEEP_W))
    s.close()
    f = [e["first_ms"] for e in evs]
    la = [e["last_ms"]["20"] for e in evs]
    return dict(spawn_echo_first_byte_ms=spread(starts), cat_roundtrip_first_byte_ms=spread(f),
                cat_roundtrip_last_byte_ms=spread(la), n_starts=n_start, n_keys=n_keys)


# ------------------------------------------------------------------------------ probe

def probe(ad, ctx, key):
    """What the editor loaded on a corpus file: config, plugins/modules, line numbers, modes."""
    d = ctx.run_dir()
    SESSIONS.clear()
    try:
        sess, path = open_file(ad, ctx, d, key)
        info = query(sess, ad, d, "config", "probe")
        sess.note_tree()
        tree = sorted({proc_name(p) for p in sess.tree_seen})
        return dict(ok=True, probe=info, screen=sess.screen_text(), process_tree=tree, settle=sess.settle_info, forbidden=sorted(sess.forbidden_seen))
    except Fail as e:
        return dict(ok=False, why=str(e))
    finally:
        for s in SESSIONS:
            s.close()
        shutil.rmtree(d, ignore_errors=True)


# -------------------------------------------------------------------------------- report

def fmt_row(scn, ed, s):
    if s["status"] != "OK":
        return f"{scn:14} {ed:13} {s['status']}  {s.get('n_failed', '')}/{s.get('n_runs', '')} {s.get('failed_runs', [{}])[0].get('why', s.get('why', ''))[:140]}"
    lb = s["last_byte_ms"]
    m, p = lb["per_run_median"], lb["pooled"]
    line = (f"{scn:14} {ed:13} n={s['n_runs']}x{s['events_per_run']:<3} p50 {p['p50']:9.2f} p90 {p['p90']:9.2f} max {p['max']:9.2f}"
            f"  run-medians [{m['min']:.2f}..{m['max']:.2f}] load {s['load1']['median']:.1f}")
    if "echo_ms" in s:
        e, st = s["echo_ms"], s["settled_ms"]
        line += (f"\n{'':28} echo p50 {e['pooled']['p50']:9.2f} p90 {e['pooled']['p90']:9.2f}  run-medians [{e['per_run_median']['min']:.2f}.."
                 f"{e['per_run_median']['max']:.2f}]   settled p50 {st['pooled']['p50']:9.2f} p90 {st['pooled']['p90']:9.2f}")
    if s["flags"]:
        line += "  FLAGS: " + ",".join(s["flags"])
    return line


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["corpus", "floor", "run", "selftest", "probe", "reap"])
    ap.add_argument("--corpus", default=DEFAULT_CORPUS)
    ap.add_argument("--work", default=DEFAULT_WORK)
    ap.add_argument("--editors", default="nvim-user,neomacs-doom,nvim-clean,neomacs,emacs-doom")
    ap.add_argument("--scenarios", default=",".join(SCENARIOS))
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--out", default="")
    ap.add_argument("--probe-files", default="src,mid")
    a = ap.parse_args()

    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, _on_signal)
    atexit.register(reap_all)
    left = reap_leftovers()
    if left:
        print("killed leftovers of an earlier harness:", left, flush=True)
    if a.cmd == "reap":
        return

    corpus = gen_corpus(a.corpus)
    os.makedirs(a.work, exist_ok=True)
    out = a.out or os.path.join(HERE, "results", f"{a.cmd}-{datetime.datetime.now().strftime('%Y%m%dT%H%M')}.json")
    os.makedirs(os.path.dirname(out), exist_ok=True)
    if a.cmd == "corpus":
        print(json.dumps(corpus, indent=1))
        return
    result = dict(system=system_info(), corpus=corpus,
                  windows=dict(event_capture_quiet_ms=EVENT_CAPTURE_QUIET * 1e3, event_headline_ms=EVENT_HEAD_W * 1e3,
                               event_sweep_ms=[w * 1e3 for w in EVENT_SWEEP_W]), scenarios={}, raw={})
    eds = [ADAPTERS[e] for e in a.editors.split(",")]
    if a.cmd == "floor":
        result["floor"] = floor()
        print("floor:", json.dumps(result["floor"], indent=1))
    if a.cmd == "probe":
        for ad in eds:
            for key in a.probe_files.split(","):
                why = ad.available()
                r = probe(ad, Ctx(corpus, a.work, f"probe-{ad.name}-{key}"), key) if not why else dict(ok=False, why=why)
                result.setdefault("probe", {}).setdefault(ad.name, {})[key] = r
                print(ad.name, key, json.dumps(r), flush=True)
    if a.cmd == "selftest":
        for scn in a.scenarios.split(","):
            r = run_once(PLANTED, scn, Ctx(corpus, a.work, f"selftest-{scn}"))
            caught = not r["ok"] and r["why"].startswith("effect check")
            result.setdefault("selftest", {})[scn] = dict(caught_by_effect_check=caught, why=r["why"])
            print(f"selftest {scn:14} caught={caught}  {r['why'][:150]}", flush=True)
    if a.cmd == "run":
        for scn in a.scenarios.split(","):
            group = []
            for ad in eds:
                why = ad.available() or ("" if applicable(ad, scn) else "no one-key equivalent in this keymap")
                if why:
                    result["scenarios"].setdefault(scn, {})[ad.name] = dict(status="NOT MEASURED", why=why)
                    print(fmt_row(scn, ad.name, result["scenarios"][scn][ad.name]), flush=True)
                else:
                    group.append(ad)
            runs = {ad.name: [] for ad in group}
            for i in range(a.runs):                 # alternate editors run by run so drift hits all
                for ad in group:
                    runs[ad.name].append(run_once(ad, scn, Ctx(corpus, a.work, f"{scn}-{ad.name}-{i}")))
            for ad in group:
                s = summarize(runs[ad.name])
                result["scenarios"].setdefault(scn, {})[ad.name] = s
                result["raw"].setdefault(scn, {})[ad.name] = runs[ad.name]
                print(fmt_row(scn, ad.name, s), flush=True)
            with open(out, "w") as f:                # partial results survive an interrupted run
                json.dump(result, f, indent=1)
        result["load_after"] = os.getloadavg()
    with open(out, "w") as f:
        json.dump(result, f, indent=1)
    print("wrote", out)


if __name__ == "__main__":
    main()

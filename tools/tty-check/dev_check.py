#!/usr/bin/env python3
"""Daily development workflows through a pty, on tools/doom-tty.py's sandbox.

doom_check.py's sibling: the work the user does every day in their Doom
config, each workflow one Doom session (neomacs, or `--emacs gnu' for GNU
`emacs -nw', the oracle) on a scratch project, its checks in order, each
asserting what the user would see on screen and the real effect (a file
on disk, a git object, a server process).

- lsp-rust: rust-analyzer (DOOM_TTY_LSP lets the sandbox start it; the
  project's .envrc puts it on PATH through direnv, as the user's projects
  do) on a two-module cargo project: attach, diagnostics, definition,
  references, hover, completion, rename, code action, format on save,
  workspace symbols, shutdown on quit.
- lsp-ts: typescript-language-server: attach, diagnostics, definition,
  references, completion.
- search, files, editing, org, magit: see each check.

Every session's process tree is killed when it ends, and the run fails if
a language server it started outlives it.  `--planted-failure' runs a
check that must fail.  Latencies of the LSP actions (key to screen) are
printed as `latency NAME SECONDS'.

    DOOM_EMACSDIR=... DOOM_HOME=... DOOM_RUNS=... tools/tty-check/dev_check.py [--emacs gnu] [--only SESSION...]
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import doom_check as dc  # noqa: E402
import tty_check as t  # noqa: E402
from tty_check import Failed, has  # noqa: E402

# The Rust toolchain a project's nix devshell gives (the user's Neovim runs
# this rust-analyzer): ~/.cargo/bin's rust-analyzer is a rustup proxy with
# no binary behind it, and the sandbox's login shell has no ~/.cargo/bin.
RUST_TOOLS = os.environ.get("DEV_CHECK_RUST_TOOLS", ":".join([
    "/nix/store/5mhh6gcgm7m6n9bglq236y5gnkllblcw-rust-analyzer-2026-11-23/bin",
    "/nix/store/xnakyha0b68wlfyrq1n02b32dsgsvg86-cargo-1.99.1/bin",
    "/nix/store/pmc98966cmc88rqv7mx9cx3r8blpmkvl-rustc-1.99.1/bin",
    "/nix/store/d47mkphjd40s06s1n20d55nmxwfapm84-rustfmt-1.99.1/bin"])).split(":")
GIT_ID = ["-c", "user.name=dev-check", "-c", "user.email=dev-check@example.invalid"]
LATENCIES = []


def work(emacs):
    return dc.work(emacs)


def git(root, *args, check=True):
    return subprocess.run(["git", "-C", root] + GIT_ID + list(args), check=check, capture_output=True, text=True).stdout


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(text)


def read(path):
    with open(path) as f:
        return f.read()


def fresh_repo(root, files):
    shutil.rmtree(root, ignore_errors=True)
    for name, text in files.items():
        write(os.path.join(root, name), text)
    git(root, "init", "-q", "-b", "main")
    git(root, "add", ".")
    git(root, "commit", "-q", "-m", "initial")
    return root


def direnv_allow(root):
    """The sandbox's direnv trusts ROOT's .envrc (its allow list is under the sandbox HOME)."""
    env = dict(os.environ)
    env.update(dc.doom_tty.environment("gnu"))
    env.pop("EMACSLOADPATH", None)
    subprocess.run(["direnv", "allow", root], check=True, env=env, capture_output=True)


# --- process trees ---------------------------------------------------------

def process_table():
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,command="], capture_output=True, text=True).stdout
    table = {}
    for line in out.splitlines():
        parts = line.split(None, 2)
        if len(parts) >= 2:
            table[int(parts[0])] = (int(parts[1]), parts[2] if len(parts) > 2 else "")
    return table


def descendants(pid):
    """PID's live descendants, {pid: command}."""
    table = process_table()
    found, frontier = {}, [pid]
    while frontier:
        parent = frontier.pop()
        for child, (ppid, cmd) in table.items():
            if ppid == parent and child not in found:
                found[child] = cmd
                frontier.append(child)
    return found


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


class Dev(dc.Doom):
    """A Doom session whose whole process tree goes when it closes."""

    def __init__(self, emacs, files, extra_env=None, lsp=True, **kw):
        self.spawned = {}
        env = {"DOOM_TTY_LSP": "1"} if lsp else {}
        loaded = os.path.join(work(emacs), f"idle-loaded-{os.getpid()}")
        if os.path.exists(loaded):
            os.remove(loaded)
        env["DOOM_TTY_IDLE_LOADED"] = loaded
        env.update(extra_env or {})
        # Ready once doom-modeline draws the file: a C-g (each Lisp query
        # starts with one) any earlier can abort Doom's startup.
        name = os.path.basename(files[0])
        try:
            super().__init__(emacs, files, env, ready=lambda sc: name in dc.mode_rows(sc), **kw)
            # Doom's idle loader drops a package when a key arrives while it
            # loads (site-start.el): no key until it is through.
            began, nudged = time.monotonic(), False
            while not os.path.exists(loaded):
                # A key the start-up's own queries sent while the loader was
                # at a package dropped that package for good (in GNU too):
                # load what is left as the loader would have.
                if not nudged and time.monotonic() - began > 60:
                    print("idle loader: a package was dropped, loading the rest", flush=True)
                    self.lisp("(progn (mapc (lambda (p) (require p nil t)) (cdr doom-incremental-packages)) t)", timeout=120)
                    nudged = True
                if time.monotonic() - began > 240:
                    raise Failed(f"Doom's idle loader never finished\n{self.s.screen.dump()}")
                self.s.pump_quietly(0.25)
            self.idle_loaded = time.monotonic() - began
        except BaseException:
            if hasattr(self, "s"):
                self.close()
            raise

    def servers(self, name):
        """Live descendant processes whose command names NAME."""
        tree = descendants(self.s.pid)
        self.spawned.update(tree)
        return {p: c for p, c in tree.items() if name in c}

    def visit(self, path):
        """Doom's visit, once more after a C-g when the ESC before `:e' met a
        busy editor (Doom's idle package loader) and came out as M-:."""
        try:
            super().visit(path)
        except Failed:
            if not any("Eval:" in l for l in minibuffer_rows(self.s.screen)):
                raise
            print(f"visit {os.path.basename(path)}: ESC : read as M-:, retried", flush=True)
            self.quit()
            super().visit(path)

    def close(self):
        self.spawned.update(descendants(self.s.pid) if self.s.status is None else {})
        for pid in self.spawned:
            try:
                os.kill(pid, 9)
            except (ProcessLookupError, PermissionError):
                pass
        super().close()
        left = [p for p in self.spawned if alive(p)]
        if left:
            time.sleep(1)
            left = [p for p in left if alive(p)]
        if left:
            raise Failed(f"processes left after the session: {left}")

    def timed(self, name, keys, predicate, what, timeout=30.0):
        """KEYS sent, then PREDICATE awaited; the latency recorded."""
        self.s.settle(quiet=0.3, timeout=5)
        start = time.monotonic()
        for k in keys:
            self.s.send(k)
            self.s.pump(0.05)
        if not self.s.wait_for(predicate, timeout):
            raise Failed(f"{what}\n{self.s.screen.dump()}")
        took = time.monotonic() - start
        LATENCIES.append((self.emacs, name, took))
        print(f"latency {self.emacs} {name} {took:.2f}", flush=True)
        return took

    def until(self, expr, want, timeout, what, gap=1.0):
        """EXPR's printed value awaited until it is WANT (a predicate or a
        string), asked every GAP seconds."""
        ok = want if callable(want) else (lambda v: v == want)
        end = time.monotonic() + timeout
        value = None
        while time.monotonic() < end:
            value = self.lisp(expr)
            if ok(value):
                return value
            self.s.pump(gap)
        messages = self.lisp('(with-current-buffer "*Messages*" (buffer-substring-no-properties (max 1 (- (point-max) 1200)) (point-max)))')
        raise Failed(f"{what}: {expr} is {value}\n{self.s.screen.dump()}\n*Messages* ends:\n{messages}")


def row_with(screen, text):
    for i, line in enumerate(screen.lines()):
        if text in line:
            return i
    return None


def cursor_line(screen):
    return screen.lines()[screen.row]


# --- lsp-rust ---------------------------------------------------------------

RUST_MAIN = """mod util;

fn main() {
    let total = util::compute_total(2, 3);
    println!("{}", total);
    let again = util::compute_total(total, 1);
    println!("{}", again);
}
"""

RUST_UTIL = """/// Adds two numbers for the dev check.
pub fn compute_total(a: i32, b: i32) -> i32 {
    a + b
}

pub fn scale_value(v: i32) -> i32 {
    v * 2
}
"""


def new_project_dir(emacs, stem):
    """A directory no earlier run used: lsp-mode asks to import a project it
    has not seen (its session file, under the sandbox's Doom cache, keeps
    the ones it has), as it asks the user for each new project."""
    for old in os.listdir(work(emacs)) if os.path.isdir(work(emacs)) else ():
        if old.startswith(stem + "-"):
            shutil.rmtree(os.path.join(work(emacs), old), ignore_errors=True)
    return os.path.join(work(emacs), f"{stem}-{int(time.time())}")


def rust_project(emacs):
    root = new_project_dir(emacs, "rustproj")
    target = os.path.join(work(emacs), "rust-target")
    fresh_repo(root, {
        "README.txt": "A scratch cargo project for dev_check.py.\n",
        "Cargo.toml": '[package]\nname = "devcheck"\nversion = "0.1.0"\nedition = "2021"\n\n[dependencies]\n',
        "src/main.rs": RUST_MAIN,
        "src/util.rs": RUST_UTIL,
        ".gitignore": "target\n",
        ".envrc": "".join(f"PATH_add {d}\n" for d in RUST_TOOLS) + f"export CARGO_TARGET_DIR={target}\n",
    })
    direnv_allow(root)
    return root


def goto(d, regexp):
    """Point at the start of REGEXP's first match in the shown buffer, which
    lsp-mode manages (else gd and friends fall back to dumb-jump)."""
    out = d.lisp(f'(progn (goto-char (point-min)) (re-search-forward "{regexp}") (goto-char (match-beginning 0)) (list (bound-and-true-p lsp-mode) (point)))')
    return out


def lsp_import(d, path, what):
    """PATH visited in a project lsp-mode has not seen: its question, answered
    `i' (import the suggested root), as the user would.  No C-g meanwhile:
    it would cancel the question."""
    d.keys("\x1b", ":e " + path + "\r")
    # The question outgrows the echo area: its first lines scroll away.
    d.expect(lambda sc: "Select action:" in sc.text() and "Do nothing: ask again" in sc.text(),
             f"{what}: lsp-mode never asked to import the project", timeout=90)
    d.keys("i")


def rust_attach(d, root):
    lsp_import(d, os.path.join(root, "src/main.rs"), "main.rs")
    # rust-analyzer starts; it is ready once it has indexed the workspace
    # (lsp-mode's workspace status).
    d.until("(and (bound-and-true-p lsp-mode) (mapcar (lambda (w) (lsp--workspace-status w)) (lsp-workspaces)))",
            "(initialized)", 120, "rust-analyzer never attached")
    if not d.servers("rust-analyzer"):
        raise Failed("no rust-analyzer process under the editor")
    # Indexing done: a definition request answers (the server's first answers come after it loads cargo metadata).
    d.until("(progn (goto-char (point-min)) (re-search-forward \"compute_total\") (let ((l (lsp-request \"textDocument/definition\" (lsp--text-document-position-params)))) (and l (length l))))",
            lambda v: v not in ("nil", "0"), 120, "rust-analyzer never answered a definition request")


def rust_diagnostics(d, root):
    d.visit(os.path.join(root, "src/main.rs"))
    goto(d, "    println!(.{}., again)")
    d.keys("\x1b", "O", 'let broken: i32 = "text";', "\x1b", ":w\r")
    d.until("(let ((errs (seq-filter (lambda (e) (eq (flycheck-error-level e) 'error)) flycheck-current-errors))) (mapcar #'flycheck-error-line errs))",
            lambda v: "7" in v, 60, "flycheck shows no error on line 7")
    # On screen: ]e goes to it and its message shows (popup tip or echo area).
    d.keys("\x1b", "gg", "]e")
    # flycheck-popup-tip draws the diagnostic at point (the E0308 error or its "expected due to this" note).
    d.expect(lambda sc: "E0308" in sc.text(), "the error's message is not shown", timeout=10)
    if d.line() != 7:
        raise Failed(f"]e went to line {d.line()}, not 7")
    d.keys("\x1b", "dd", ":w\r")
    d.until("(length (seq-filter (lambda (e) (eq (flycheck-error-level e) 'error)) flycheck-current-errors))",
            "0", 60, "the error did not clear after the fix")


def lsp_goto(d, regexp):
    out = goto(d, regexp)
    if not out.startswith("(t "):
        raise Failed(f"lsp-mode is not on in {d.lisp('(buffer-name)')}")


def rust_definition(d, root):
    d.visit(os.path.join(root, "src/main.rs"))
    lsp_goto(d, "compute_total")
    d.keys("\x1b")
    d.timed("rust gd", ["gd"], lambda sc: "util.rs" in dc.mode_rows(sc) and "pub fn compute_total" in cursor_line(sc),
            "gd did not reach compute_total in util.rs")
    # C-o comes back.
    d.keys("\x0f")
    d.expect(lambda sc: "main.rs" in dc.mode_rows(sc), "C-o did not return to main.rs")


def xref_list(group, text, n):
    """consult-xref's candidates: a file group, then N lines showing TEXT."""
    def ok(sc):
        rows = minibuffer_rows(sc)
        return any("Go to xref" in r for r in rows) and any(r.strip() == "src/" + group for r in rows) and sum(text in r for r in rows) >= n
    return ok


def rust_references(d, root):
    d.visit(os.path.join(root, "src/util.rs"))
    lsp_goto(d, "compute_total")
    d.keys("\x1b")
    d.timed("rust gD", ["gD"], xref_list("main.rs", "compute_total", 2), "gD listed no references in main.rs")
    # Narrowed to the second main.rs reference (line 6), then chosen.
    d.keys("total, 1")
    d.s.settle()
    d.keys("\r")
    d.expect(lambda sc: "main.rs" in dc.mode_rows(sc) and "compute_total(total, 1)" in cursor_line(sc),
             "choosing the reference did not jump to main.rs line 6")
    if d.line() != 6:
        raise Failed(f"the reference jump reached line {d.line()}")


def rust_hover(d, root):
    d.visit(os.path.join(root, "src/main.rs"))
    lsp_goto(d, "compute_total")
    d.keys("\x1b")
    d.timed("rust K", ["K"], has("Adds two numbers for the dev check"), "K showed no documentation")
    d.quit()
    d.keys("\x1b")


def rust_completion(d, root):
    d.visit(os.path.join(root, "src/main.rs"))
    goto(d, "    println!(.{}., again)")
    d.keys("\x1b", "O")
    d.timed("rust completion", ["let s = util::sca"], has("scale_value"), "corfu offered no scale_value", timeout=20)
    d.keys("\x0e", "\r")
    d.keys("\x1b")
    text = d.lisp("(buffer-substring-no-properties (line-beginning-position) (line-end-position))")
    if "util::scale_value" not in text:
        raise Failed(f"accepting the candidate left {text}")
    d.keys("\x1b", "dd", ":w\r")


def rust_rename(d, root):
    d.visit(os.path.join(root, "src/util.rs"))
    lsp_goto(d, "scale_value")
    d.keys("\x1b", " c", "r")
    d.expect(has("Rename"), "SPC c r opened no rename prompt")
    d.keys("\x01\x0b", "double_value", "\r")
    d.until("(with-current-buffer (find-file-noselect (expand-file-name \"src/util.rs\" (project-root (project-current)))) (save-excursion (goto-char (point-min)) (and (search-forward \"double_value\" nil t) t)))",
            "t", 30, "rename did not change util.rs")
    d.keys("\x1b", ":wa\r")
    d.s.settle()
    if "pub fn double_value" not in read(os.path.join(root, "src/util.rs")):
        raise Failed("util.rs on disk lacks the renamed function")


def rust_code_action(d, root):
    d.visit(os.path.join(root, "src/util.rs"))
    lsp_goto(d, "v \\\\* 2")
    d.keys("\x1b")
    d.timed("rust code action", [" c", "a"], lambda sc: any("Select code action" in r for r in minibuffer_rows(sc)) and any("wrapping_" in r for r in minibuffer_rows(sc)),
            "SPC c a offered no wrapping_* action")
    pick(d, "wrapping", "SPC c a", "wrapping_")
    d.expect(has("v.wrapping_mul(2)"), "the action's edit is not shown")
    d.keys("\x1b", ":w\r")


def rust_format(d, root):
    d.visit(os.path.join(root, "src/util.rs"))
    d.keys("\x1b", "G", "o", "pub fn   ugly( x:i32)->i32{x}", "\x1b", ":w\r")
    path = os.path.join(root, "src/util.rs")
    end = time.monotonic() + 30
    while time.monotonic() < end and "pub fn ugly(x: i32) -> i32 {" not in read(path):
        d.s.pump(0.5)
    if "pub fn ugly(x: i32) -> i32 {" not in read(path):
        raise Failed(f"format on save left {read(path)[-80:]!r}")
    d.expect(has("pub fn ugly(x: i32) -> i32 {"), "the formatted code is not shown")


def rust_symbols(d, root):
    d.visit(os.path.join(root, "src/main.rs"))
    d.keys("\x1b", " c", "j")
    d.expect(lambda sc: re.search(r"[Ss]ymbol", sc.text()), "SPC c j opened no symbol prompt", timeout=10)
    d.timed("rust workspace symbol", ["compute_tot"], lambda sc: any("compute_total" in r and "Symbol" not in r for r in minibuffer_rows(sc)),
            "workspace symbols listed no compute_total", timeout=20)
    d.s.settle()
    d.keys("\r")
    d.expect(lambda sc: "util.rs" in dc.mode_rows(sc) and "fn compute_total" in cursor_line(sc), "choosing the symbol did not jump to it")


def rust_shutdown(d, root):
    pids = list(d.servers("rust-analyzer"))
    if not pids:
        raise Failed("no rust-analyzer to shut down")
    quit_editor(d)
    end = time.monotonic() + 10
    while time.monotonic() < end and any(alive(p) for p in pids):
        time.sleep(0.2)
    if any(alive(p) for p in pids):
        raise Failed(f"rust-analyzer {pids} outlived the editor")


# --- lsp-ts -----------------------------------------------------------------

TYPESCRIPT = os.environ.get("DEV_CHECK_TYPESCRIPT", "/nix/store/4sxawrgzj7y8022mymy691488qf25swz-typescript-5.9.3/lib/node_modules/typescript")

TS_UTIL = """/** Formats a greeting for the dev check. */
export function makeGreeting(name: string): string {
  return "hello " + name;
}
"""

TS_MAIN = """import { makeGreeting } from "./util";

const first = makeGreeting("a");
const second = makeGreeting(first);
console.log(second);
"""


def ts_project(emacs):
    root = new_project_dir(emacs, "tsproj")
    fresh_repo(root, {
        "README.txt": "A scratch TypeScript project for dev_check.py.\n",
        "package.json": '{"name": "devcheck", "version": "0.1.0", "private": true}\n',
        "tsconfig.json": '{"compilerOptions": {"strict": true, "target": "es2020", "module": "commonjs"}, "include": ["src"]}\n',
        "src/util.ts": TS_UTIL,
        "src/main.ts": TS_MAIN,
        ".gitignore": "node_modules\n",
        # lsp-mode's ts-ls finds tsserver on PATH (a devshell's typescript), not in node_modules.
        ".envrc": f"PATH_add {os.path.dirname(os.path.dirname(os.path.dirname(TYPESCRIPT)))}/bin\n",
    })
    direnv_allow(root)
    # The project's own TypeScript, as `npm install' would leave it.
    os.makedirs(os.path.join(root, "node_modules"))
    os.symlink(TYPESCRIPT, os.path.join(root, "node_modules/typescript"))
    return root


def ts_attach(d, root):
    lsp_import(d, os.path.join(root, "src/main.ts"), "main.ts")
    d.until("(and (bound-and-true-p lsp-mode) (mapcar (lambda (w) (lsp--workspace-status w)) (lsp-workspaces)))",
            "(initialized)", 120, "typescript-language-server never attached")
    if not d.servers("typescript-language-server"):
        raise Failed("no typescript-language-server process under the editor")


def ts_diagnostics(d, root):
    d.visit(os.path.join(root, "src/main.ts"))
    goto(d, "console.log")
    d.keys("\x1b", "O", "const broken: number = makeGreeting(1);", "\x1b", ":w\r")
    d.until("(mapcar #'flycheck-error-line (seq-filter (lambda (e) (eq (flycheck-error-level e) 'error)) flycheck-current-errors))",
            lambda v: "5" in v, 60, "flycheck shows no error on line 5")
    d.keys("\x1b", "gg", "]e")
    d.expect(lambda sc: "not assignable" in sc.text(), "the error's message is not shown", timeout=10)
    d.keys("\x1b", "5G", "dd", ":w\r")
    d.until("(length (seq-filter (lambda (e) (eq (flycheck-error-level e) 'error)) flycheck-current-errors))",
            "0", 60, "the error did not clear after the fix")


def ts_definition(d, root):
    d.visit(os.path.join(root, "src/main.ts"))
    lsp_goto(d, "makeGreeting(.a.)")
    d.keys("\x1b")
    d.timed("ts gd", ["gd"], lambda sc: "util.ts" in dc.mode_rows(sc) and "export function makeGreeting" in cursor_line(sc),
            "gd did not reach makeGreeting in util.ts")


def ts_references(d, root):
    d.visit(os.path.join(root, "src/util.ts"))
    lsp_goto(d, "makeGreeting")
    d.keys("\x1b")
    d.timed("ts gD", ["gD"], xref_list("main.ts", "makeGreeting", 2), "gD listed no references in main.ts")
    d.keys("(first)")
    d.s.settle()
    d.keys("\r")
    d.expect(lambda sc: "main.ts" in dc.mode_rows(sc) and "makeGreeting(first)" in cursor_line(sc),
             "choosing the reference did not jump to main.ts line 4")


def ts_completion(d, root):
    d.visit(os.path.join(root, "src/main.ts"))
    d.keys("\x1b", "G", "o")
    d.timed("ts completion", ["makeGre"], lambda sc: sum("makeGreeting" in l for l in sc.lines()) > sum("makeGreeting" in l for l in sc.lines()[:7]),
            "corfu offered no makeGreeting", timeout=20)
    d.keys("\x0e", "\r")
    d.keys("\x1b")
    text = d.lisp("(buffer-substring-no-properties (line-beginning-position) (line-end-position))")
    if not text.strip('"').startswith("makeGreeting"):
        raise Failed(f"accepting the candidate left {text}")
    d.keys("\x1b", "dd", ":w\r")


def ts_shutdown(d, root):
    pids = list(d.servers("typescript-language-server")) + list(d.servers("tsserver"))
    if not pids:
        raise Failed("no typescript-language-server to shut down")
    quit_editor(d)
    end = time.monotonic() + 10
    while time.monotonic() < end and any(alive(p) for p in pids):
        time.sleep(0.2)
    if any(alive(p) for p in pids):
        raise Failed(f"the TypeScript servers {pids} outlived the editor")


def quit_editor(d):
    d.keys("\x1b", ":wa\r")
    d.s.settle()
    d.keys(":qa\r")
    if d.s.wait_for(lambda sc: re.search(r"[Qq]uit|y or n|yes or no", sc.lines()[-1]), 3):
        d.keys("y")
        if "yes or no" in d.s.screen.lines()[-1]:
            d.keys("es\r")
    status = d.s.reap(block=True, timeout=60)
    if status != 0:
        raise Failed(f":qa exited {status}")


# --- search: in files and in the buffer -------------------------------------

def text_project(emacs, stem="textproj"):
    root = os.path.join(work(emacs), stem)
    fresh_repo(root, {
        "README.txt": "A scratch project for dev_check.py's search.\n",
        "src/alpha.txt": "needle in alpha\nother line\nfiller\n",
        "src/beta.txt": "needle beta first\nsecond needle here\nthird line\n",
        "docs/gamma.md": "# Gamma\n\nnothing to find here\n",
        "words.txt": "apple banana cherry\nbanana split\nno fruit here\ncherry banana apple\nlast\n",
    })
    return root


def minibuffer_rows(sc):
    """The rows below the last mode line: the minibuffer and vertico's candidates."""
    lines = sc.lines()
    last = max((i for i, l in enumerate(lines) if re.search(r"\d+:\d+", l)), default=-1)
    return lines[last + 1:]


def search_project(d, root):
    d.visit(os.path.join(root, "README.txt"))
    d.keys("\x1b", " s", "p")
    d.expect(lambda sc: re.search(r"[Rr]ipgrep|[Ss]earch", "\n".join(minibuffer_rows(sc))), "SPC s p opened no search prompt")
    d.keys("needle")
    d.expect(lambda sc: any("alpha.txt" in l for l in minibuffer_rows(sc)) and any("beta.txt" in l for l in minibuffer_rows(sc)),
             "ripgrep listed no hits in alpha.txt and beta.txt", timeout=15)
    # consult's `#' splits the input: ripgrep's pattern, then a filter on its hits.
    d.keys("#second")
    d.expect(lambda sc: any("second needle here" in l for l in minibuffer_rows(sc)) and not any("needle in alpha" in l for l in minibuffer_rows(sc)),
             "#second did not narrow the hits", timeout=10)
    d.keys("\r")
    d.expect(lambda sc: "beta.txt" in dc.mode_rows(sc) and "second needle here" in cursor_line(sc), "RET did not jump to the hit")
    if d.line() != 2:
        raise Failed(f"the hit is line {d.line()}, not 2")


def search_resume(d, root):
    d.visit(os.path.join(root, "README.txt"))
    d.keys("\x1b", " '")
    d.expect(lambda sc: any("needle#second" in l for l in minibuffer_rows(sc)), "SPC ' did not resume the last search with its input")
    d.expect(lambda sc: any("second needle here" in l for l in minibuffer_rows(sc)), "the resumed search lists no hit", timeout=10)
    d.quit()


def search_export(d, root):
    """C-c C-e exports the hits to a writable grep buffer (wgrep); an edit
    there, finished with C-c C-c, lands in the file."""
    d.visit(os.path.join(root, "README.txt"))
    d.keys("\x1b", " s", "p")
    d.expect(lambda sc: re.search(r"[Rr]ipgrep|[Ss]earch", "\n".join(minibuffer_rows(sc))), "SPC s p opened no search prompt")
    d.keys("needle")
    d.expect(lambda sc: any("beta.txt" in l for l in minibuffer_rows(sc)), "ripgrep listed no hits", timeout=15)
    d.s.settle()
    d.keys("\x03\x05")
    d.expect(has("Exported grep results"), "C-c C-e showed no exported hits", timeout=15)
    d.expect(lambda sc: sum(".txt:" in l and "needle" in l for l in sc.lines()) >= 3, "the export lacks the hits")
    d.lisp("(progn (goto-char (point-min)) (re-search-forward \"needle in alpha\") (goto-char (match-beginning 0)) (point))", quit=False)
    d.keys("\x1b", "cw", "pin", "\x1b", "\x03\x03")
    d.s.settle()
    end = time.monotonic() + 10
    while time.monotonic() < end and "pin in alpha" not in read(os.path.join(root, "src/alpha.txt")):
        d.keys("\x1b", ":wa\r")
        d.s.pump(0.5)
    if "pin in alpha" not in read(os.path.join(root, "src/alpha.txt")):
        raise Failed(f"the wgrep edit did not reach alpha.txt: {read(os.path.join(root, 'src/alpha.txt'))!r}\n{d.s.screen.dump()}")
    d.lisp("(progn (dolist (b (buffer-list)) (when (string-match-p \"[Ee]xport\\\\|grep\" (buffer-name b)) (with-current-buffer b (set-buffer-modified-p nil) (let ((kill-buffer-query-functions nil)) (kill-buffer b))))) (delete-other-windows) t)")


def search_buffer(d, root):
    d.visit(os.path.join(root, "words.txt"))
    d.keys("\x1b", "gg", " s", "s")
    d.expect(lambda sc: any("banana split" in l for l in minibuffer_rows(sc)) or re.search(r"[Gg]o to line|[Ss]earch", "\n".join(minibuffer_rows(sc))),
             "SPC s s opened no consult-line prompt")
    d.keys("fruit")
    d.expect(lambda sc: any("no fruit here" in l for l in minibuffer_rows(sc)) and not any("banana split" in l for l in minibuffer_rows(sc)),
             "consult-line did not narrow to the fruit line", timeout=10)
    d.keys("\r")
    d.expect(lambda sc: "no fruit here" in cursor_line(sc), "RET did not jump to the line")
    if d.line() != 3:
        raise Failed(f"consult-line reached line {d.line()}")


def search_star(d, root):
    d.visit(os.path.join(root, "words.txt"))
    d.keys("\x1b", "gg", "w")
    d.keys("*")
    if d.line() != 2:
        raise Failed(f"* from banana reached line {d.line()}, not 2")
    d.expect(lambda sc: "banana split" in cursor_line(sc), "* left the cursor off banana split")
    d.keys("*")
    if d.line() != 4:
        raise Failed(f"the second * reached line {d.line()}, not 4")
    d.keys("#")
    if d.line() != 2:
        raise Failed(f"# reached line {d.line()}, not 2")
    d.keys("n")
    if d.line() != 1:
        raise Failed(f"n after # reached line {d.line()}, not 1")


# --- files: finding, recent, buffers, projects, dired, treemacs --------------

def prompted(sc, query):
    """Whether a prompt (text ending in a colon, or M-x) shows QUERY as its
    input, after consult's async `#' or find-file's directory if any."""
    return any(re.search(r"(:|M-x)\s+\S*" + re.escape(query) + r"\s*($|\[)", l.rstrip()) for l in sc.lines())


def pick(d, query, what, row_text=None, timeout=10):
    """QUERY typed into the open completion, then RET once ROW_TEXT is a candidate."""
    d.keys(query)
    try:
        d.expect(lambda sc: prompted(sc, query), f"{what}: the prompt never showed the typed {query}", timeout=10)
    except Failed:
        # Seen in GNU too, right after projectile's "File ... added to
        # project" message: the typed keys never reach the prompt.
        print(f"pick {what}: typed {query!r} not in the prompt, typed again", flush=True)
        d.keys(query)
        d.expect(lambda sc: prompted(sc, query), f"{what}: the prompt never showed the typed {query}", timeout=timeout)
    want = row_text or query
    d.expect(lambda sc: any(want in l for l in minibuffer_rows(sc)), f"{what}: no candidate {want}", timeout=timeout)
    d.s.settle()
    d.keys("\r")


def files_fd(d, root):
    d.visit(os.path.join(root, "README.txt"))
    d.keys("\x1b", " ", " ")
    d.expect(has("Fd"), "SPC SPC opened no consult-fd prompt")
    pick(d, "beta", "SPC SPC", "beta.txt")
    d.expect(lambda sc: "beta.txt" in dc.mode_rows(sc), "SPC SPC did not open beta.txt")


def files_project(d, root):
    d.visit(os.path.join(root, "README.txt"))
    d.keys("\x1b", " p", "f")
    d.expect(lambda sc: re.search(r"[Ff]ind file", "\n".join(minibuffer_rows(sc))), "SPC p f opened no find-file prompt")
    pick(d, "gamma", "SPC p f", "gamma.md")
    d.expect(lambda sc: "gamma.md" in dc.mode_rows(sc), "SPC p f did not open gamma.md")


def files_find_file(d, root):
    d.visit(os.path.join(root, "README.txt"))
    for keys in ((" .",), (" f", "f")):
        d.keys("\x1b", *keys)
        d.expect(lambda sc: re.search(r"[Ff]ind file", "\n".join(minibuffer_rows(sc))), f"SPC {''.join(keys).strip()} opened no find-file prompt")
        d.expect(lambda sc: any("src/" in l for l in minibuffer_rows(sc)), "find-file listed no src/ in the project root")
        pick(d, "src/alph", "find-file", "alpha.txt")
        d.expect(lambda sc: "alpha.txt" in dc.mode_rows(sc), "find-file did not open alpha.txt")
        d.visit(os.path.join(root, "README.txt"))


def files_recent(d, root):
    d.visit(os.path.join(root, "docs/gamma.md"))
    d.visit(os.path.join(root, "README.txt"))
    d.keys("\x1b", " f", "r")
    d.expect(lambda sc: any("gamma.md" in l for l in minibuffer_rows(sc)), "SPC f r listed no gamma.md")
    pick(d, "gamma", "SPC f r", "gamma.md")
    d.expect(lambda sc: "gamma.md" in dc.mode_rows(sc), "SPC f r did not open gamma.md")


def files_buffers(d, root):
    d.visit(os.path.join(root, "src/beta.txt"))
    d.visit(os.path.join(root, "README.txt"))
    for keys in ((" ,",), (" b", "b")):
        d.keys("\x1b", *keys)
        d.expect(lambda sc: any("beta.txt" in l for l in minibuffer_rows(sc)), f"SPC {''.join(keys).strip()} listed no beta.txt")
        pick(d, "beta", "buffer switch", "beta.txt")
        d.expect(lambda sc: "beta.txt" in dc.mode_rows(sc), "the buffer switch did not show beta.txt")
        d.visit(os.path.join(root, "README.txt"))


def files_projects(d, root):
    other = text_project(d.emacs, "otherproj")
    write(os.path.join(other, "only-here.txt"), "only in the other project\n")
    git(other, "add", ".")
    git(other, "commit", "-q", "-m", "more")
    d.visit(os.path.join(other, "words.txt"))
    d.visit(os.path.join(root, "README.txt"))
    d.expect(lambda sc: "filesproj/README.txt" in dc.mode_rows(sc), "README.txt of filesproj is not shown")
    d.keys("\x1b", " p", "p")
    d.expect(lambda sc: any("otherproj" in l for l in minibuffer_rows(sc)), "SPC p p listed no otherproj")
    pick(d, "otherproj", "SPC p p", "otherproj")
    # Doom then asks for a file in the project.
    d.expect(lambda sc: any("only-here.txt" in l for l in minibuffer_rows(sc)), "SPC p p offered no file of otherproj", timeout=15)
    pick(d, "only-here", "SPC p p file", "only-here.txt")
    d.expect(lambda sc: "only-here.txt" in dc.mode_rows(sc), "SPC p p did not open only-here.txt")


def files_dired(d, root):
    """The config's bindings: SPC f d (+default/dired) and C-x C-j (dired-jump);
    its SPC o is the user's org map, so Doom's SPC o - is gone."""
    d.visit(os.path.join(root, "src/alpha.txt"))
    d.keys("\x1b", " f", "d")
    d.expect(lambda sc: re.search(r"Dired", "\n".join(minibuffer_rows(sc))), "SPC f d asked for no directory")
    d.s.settle()
    d.keys("\r")
    d.expect(lambda sc: "beta.txt" in sc.text() and "alpha.txt" in sc.text() and "src" in dc.mode_rows(sc), "SPC f d opened no dired of src/")
    d.visit(os.path.join(root, "words.txt"))
    d.keys("\x1b", "\x18\x0a")
    d.expect(lambda sc: "words.txt" in sc.text() and "docs" in sc.text() and "Dired" in "".join(dc.mode_rows(sc)), "C-x C-j opened no dired of the project root")
    d.visit(os.path.join(root, "src/alpha.txt"))
    d.keys("\x1b", " f", "d")
    d.expect(lambda sc: re.search(r"Dired", "\n".join(minibuffer_rows(sc))), "SPC f d asked for no directory")
    d.s.settle()
    d.keys("\r")
    d.expect(lambda sc: "beta.txt" in sc.text() and "src" in dc.mode_rows(sc), "SPC f d opened no dired of src/")
    d.lisp("(progn (goto-char (point-min)) (re-search-forward \"beta.txt\") (dired-move-to-filename) (point))")
    d.keys("\x1b", "\r")
    d.expect(lambda sc: "beta.txt" in dc.mode_rows(sc) and "needle beta first" in sc.text(), "RET in dired did not open beta.txt")


def files_treemacs(d, root):
    """SPC : +treemacs/toggle (M-x), Doom's command that shows the current
    project: the config binds no key to it (its SPC o is the user's org map)."""
    d.visit(os.path.join(root, "README.txt"))
    d.keys("\x1b", " :")
    d.expect(lambda sc: any("M-x" in l for l in minibuffer_rows(sc)), "SPC : opened no M-x prompt")
    pick(d, "+treemacs/toggle", "M-x +treemacs/toggle", "+treemacs/toggle")
    d.expect(lambda sc: "docs" in sc.text() and "src" in sc.text() and "words.txt" in sc.text(), "+treemacs/toggle showed no project tree", timeout=20)
    d.lisp("(progn (goto-char (point-min)) (re-search-forward \"words.txt\") (point))", quit=False)
    d.keys("\r")
    d.expect(lambda sc: "words.txt" in dc.mode_rows(sc) and "banana split" in sc.text(), "RET in treemacs did not open words.txt", timeout=10)
    d.lisp("(progn (when (fboundp 'treemacs-get-local-window) (let ((w (treemacs-get-local-window))) (when w (delete-window w)))) t)")


# --- editing and navigation --------------------------------------------------

EDIT_TEXT = "one two three\nfour five six\ncall(arg1, \"quoted text\", arg3)\nalpha\nbeta\ngamma\nfoo bar foo baz foo\nend\n"
EDIT_EL = ";;; edit.el --- scratch  -*- lexical-binding: t -*-\n(defun edit-scratch (x)\n(let ((y 1))\n(+ x y)))\n"


def edit_project(emacs):
    root = os.path.join(work(emacs), "editproj")
    fresh_repo(root, {"README.txt": "edit\n", "edit.txt": EDIT_TEXT, "edit.el": EDIT_EL, "other.txt": "other buffer\n",
                      "src/lib.rs": "pub fn lib() {}\n", "Cargo.toml": '[package]\nname = "editproj"\nversion = "0.1.0"\nedition = "2021"\n'})
    return root


def buffer_text(d):
    return d.lisp("(buffer-substring-no-properties (point-min) (point-max))").encode().decode("unicode_escape")[1:-1]


def line_text(d, n):
    return d.lisp(f"(save-excursion (goto-char (point-min)) (forward-line {n - 1}) (buffer-substring-no-properties (line-beginning-position) (line-end-position)))").strip('"').replace('\\"', '"')


def elisp_string(text):
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'


def fresh_edit(d, root, name="edit.txt", text=EDIT_TEXT):
    """NAME reverted to TEXT on disk and in its buffer, then shown."""
    path = os.path.join(root, name)
    # The last check's buffer goes unsaved first, so `:e' meets no
    # "changed on disk" question.
    d.lisp(f"(let ((b (get-file-buffer {elisp_string(path)}))) (when b (with-current-buffer b (set-buffer-modified-p nil)) (let ((kill-buffer-query-functions nil)) (kill-buffer b))) t)")
    write(path, text)
    d.visit(path)
    d.keys("\x1b", "gg0")


def edit_visual(d, root):
    fresh_edit(d, root)
    d.keys("w", "viw", "y", "j", "$", "p")
    d.expect(has("four five sixtwo"), "viw y j $ p did not put the word")
    d.keys("gg", "V", "j", "y", "G", "p")
    # G stops on the empty line after the final newline (evil, GNU too).
    if line_text(d, 10) != "one two three" or line_text(d, 11) != "four five sixtwo":
        raise Failed(f"V j y G p put {line_text(d, 10)!r} {line_text(d, 11)!r}")


def edit_text_objects(d, root):
    fresh_edit(d, root)
    d.keys("3G", "0", 'f"', 'ci"', "new", "\x1b")
    d.expect(has('call(arg1, "new", arg3)'), 'ci" did not change the quoted text')
    d.keys("0", "f(", "l", "di(")
    d.expect(lambda sc: "call()" in sc.text(), "di( did not empty the parens")
    d.keys("gg0", "daw")
    d.expect(lambda sc: any(l.strip().endswith("two three") and "one" not in l for l in sc.lines()), "daw did not delete one")


def edit_repeat_macro(d, root):
    fresh_edit(d, root)
    d.keys("4G", "A", ";", "\x1b", "j", ".")
    if line_text(d, 4) != "alpha;" or line_text(d, 5) != "beta;":
        raise Failed(f". did not repeat A;: {line_text(d, 4)!r} {line_text(d, 5)!r}")
    d.keys("gg", "qa", "A!", "\x1b", "j", "q")
    d.keys("2@a")
    got = [line_text(d, n) for n in (1, 2, 3)]
    if not all(g.endswith("!") for g in got):
        raise Failed(f"qa A! j q 2@a left {got}")
    d.expect(has("four five six!"), "the macro's edit is not shown")


def edit_marks_jumps(d, root):
    fresh_edit(d, root)
    d.keys("2G", "ma", "G", "`a")
    if d.line() != 2:
        raise Failed(f"`a reached line {d.line()}")
    d.keys("gg", "6G", "G")
    d.keys("\x0f")
    if d.line() != 6:
        raise Failed(f"C-o reached line {d.line()}, not 6")
    d.keys("\x0f")
    if d.line() != 1:
        raise Failed(f"the second C-o reached line {d.line()}, not 1")
    # Forward is <C-i> (GUI) or C-M-, here, neither of which a terminal
    # sends; TAB is indent-for-tab-command (GNU too). By name, then.
    d.keys("\x1b", " :")
    pick(d, "better-jumper-jump-forward", "M-x better-jumper-jump-forward")
    d.s.settle()
    if d.line() != 6:
        raise Failed(f"better-jumper-jump-forward reached line {d.line()}, not 6")


def edit_undo_redo(d, root):
    fresh_edit(d, root)
    path = os.path.join(root, "edit.txt")
    d.keys("dd", ":w\r")
    d.s.settle()
    if read(path).startswith("one"):
        raise Failed("dd :w did not save")
    d.keys("u")
    d.expect(has("one two three"), "u after :w did not restore the line")
    d.keys("\x12")
    d.lacks("one two three", "C-r did not redo the delete")
    d.keys("u", ":w\r")
    d.s.settle()
    if not read(path).startswith("one two three"):
        raise Failed("the undone delete is not on disk after :w")


def edit_windows_buffers(d, root):
    fresh_edit(d, root)
    d.keys(":vsplit " + os.path.join(root, "other.txt") + "\r")
    d.expect(lambda sc: "other.txt" in dc.mode_rows(sc) and "edit.txt" in dc.mode_rows(sc), ":vsplit did not show both files")
    d.keys("A", " edited", "\x1b", ":w\r")
    d.keys("\x17w")
    d.keys("A", " too", "\x1b", ":w\r")
    d.s.settle()
    if read(os.path.join(root, "other.txt")) != "other buffer edited\n":
        raise Failed(f"other.txt is {read(os.path.join(root, 'other.txt'))!r}")
    if not read(os.path.join(root, "edit.txt")).startswith("one two three too\n"):
        raise Failed("the edit in the second window did not land in edit.txt")


def edit_substitute(d, root):
    fresh_edit(d, root)
    d.keys(":%s/foo/qux")
    # evil previews the replacement as it is typed.
    d.expect(lambda sc: "qux bar" in sc.text(), ":%s/foo/qux showed no preview", timeout=5)
    d.keys("/g\r")
    d.expect(has("qux bar qux baz qux"), ":%s///g did not replace every foo")
    d.keys("u")
    d.expect(has("foo bar foo baz foo"), "u did not undo the substitution")


def edit_comment(d, root):
    fresh_edit(d, root, "edit.el", EDIT_EL)
    d.keys("2G", "gcc")
    d.expect(has(";; (defun edit-scratch (x)"), "gcc did not comment the line")
    d.keys("gcc")
    d.lacks(";; (defun", "gcc did not uncomment the line")


def edit_surround(d, root):
    fresh_edit(d, root)
    d.keys("w", "ysiw\"")
    d.expect(has('one "two" three'), 'ysiw" did not surround two')
    d.keys("cs\"'")
    d.expect(has("one 'two' three"), "cs\"' did not change the quotes")
    d.keys("ds'")
    d.expect(has("one two three"), "ds' did not delete the quotes")


def edit_multiple_cursors(d, root):
    fresh_edit(d, root)
    d.keys("7G", "0", "gzm")
    d.keys("ciw", "zap", "\x1b")
    d.keys("gzu")
    if line_text(d, 7) != "zap bar zap baz zap":
        raise Failed(f"gzm ciw zap left {line_text(d, 7)!r}\n{d.s.screen.dump()}")


def edit_snippet(d, root):
    """`struct' TAB in a Rust buffer expands the user's own rust-mode/struct
    (~/.doom.d/snippets): a derive line whose field comes first, then the
    name.  (When a key cut Doom's idle loader short, doom-snippets' struct
    won instead, in GNU too; Dev waits for the loader.)"""
    fresh_edit(d, root, "src/lib.rs", "pub fn lib() {}\n")
    d.until("(format \"%S\" (list (bound-and-true-p yas-minor-mode) (featurep 'yasnippet)))",
            lambda v: v.startswith('"(t '), 30, "yasnippet is not on in the Rust buffer", gap=5.0)
    d.keys("G", "o", "struct", "\t")
    d.expect(lambda sc: "#[derive(Debug, Clone)]" in sc.text() and "struct Name {" in sc.text(), "struct TAB did not expand the snippet")
    d.keys("\t")
    d.s.settle()
    d.keys("Point", "\x1b")
    d.expect(has("struct Point {"), "the snippet's second field did not take Point")
    text = buffer_text(d)
    if "#[derive(Debug, Clone)]\nstruct Point {\n" not in text or not text.rstrip().endswith("}"):
        raise Failed(f"the snippet left {text!r}")


def edit_pairs_indent(d, root):
    fresh_edit(d, root, "edit.el", EDIT_EL)
    d.keys("G", "o", "(list ")
    d.keys("\x1b")
    # G stops on the empty line after the final newline; o opens line 6.
    if line_text(d, 6) != "(list )":
        raise Failed(f"smartparens did not pair: {line_text(d, 6)!r}")
    d.keys("dd", "3G", "==", "4G", "==")
    if line_text(d, 3) != "  (let ((y 1))" or line_text(d, 4) != "    (+ x y)))":
        raise Failed(f"== left {line_text(d, 3)!r} {line_text(d, 4)!r}")
    d.keys("1G", ">>")
    if not line_text(d, 1).startswith(" "):
        raise Failed(f">> did not indent: {line_text(d, 1)!r}")


# --- org -------------------------------------------------------------------

ORG_DEV = """#+title: Dev check

* TODO Agenda item
SCHEDULED: <{today}>
* Plain heading
* Target heading
Some text under the target.
* Links
[[*Target heading][go to target]]
* Code
#+begin_src emacs-lisp
(+ 1 2)
#+end_src
* Table
|a|bbb|
|cc|d|
"""


def org_home(emacs):
    """The config's ~/org under the sandbox HOME (scratch), its GTD files
    as the config makes them, plus a dev-check file the agenda reads."""
    if "SANDBOX_REAL_CONFIG" in os.environ:
        raise Failed("the org session writes ~/org: never against the real config")
    home = str(dc.doom_tty.batch.SANDBOX_HOME)
    gtd = os.path.join(home, "org/gtd")
    for name, title, blurb in (("inbox", "Inbox", "Capture landing zone — process to zero regularly"),
                               ("projects", "Projects", "Active projects with sub-tasks"),
                               ("someday", "Someday", "Maybe/someday items — review weekly"),
                               ("reference", "Reference", "Non-actionable reference material")):
        write(os.path.join(gtd, f"{name}.org"), f"#+title: {title}\n#+filetags:\n\n# {blurb}\n")
    with open(os.path.join(gtd, "projects.org"), "a") as f:
        f.write("* Project Devcheck\n** Next Actions\n")
    write(os.path.join(gtd, "devcheck.org"), ORG_DEV.format(today=time.strftime("%Y-%m-%d %a")))
    roam = os.path.join(home, "org/roam")
    for old in os.listdir(roam) if os.path.isdir(roam) else ():
        if "devcheck" in old:
            os.remove(os.path.join(roam, old))
    root = os.path.join(work(emacs), "orgproj")
    fresh_repo(root, {"README.txt": "org\n"})
    return root


def org_file(name="devcheck.org"):
    return os.path.join(str(dc.doom_tty.batch.SANDBOX_HOME), "org/gtd", name)


def heading(d, title):
    d.lisp(f'(progn (goto-char (point-min)) (re-search-forward "^\\\\*+ .*{title}") (beginning-of-line) (point))')


def org_capture(d, root):
    d.visit(os.path.join(root, "README.txt"))
    d.keys("\x1b", " X")
    d.expect(lambda sc: "[i]" in sc.text() and "Idea" in sc.text() and "[t]" in sc.text(), "SPC X showed no capture templates", timeout=15)
    d.keys("i")
    d.expect(lambda sc: any("Idea:" in l for l in minibuffer_rows(sc)), "the Idea template asked for no idea")
    d.keys("devcheck captured idea\r")
    inbox = org_file("inbox.org")
    end = time.monotonic() + 10
    while time.monotonic() < end and "devcheck captured idea" not in read(inbox):
        d.s.pump(0.3)
    text = read(inbox)
    if not re.search(r"\* Ideas\n(.*\n)*\*\* \[\d{4}-\d\d-\d\d .*\] devcheck captured idea", text):
        raise Failed(f"inbox.org after capture: {text!r}")


def org_agenda(d, root):
    d.visit(os.path.join(root, "README.txt"))
    # The config's SPC o is its org-life map; org-agenda is SPC n a.
    d.keys("\x1b", " n", "a")
    d.expect(lambda sc: "Agenda for current week" in sc.text() or "[a]" in sc.text(), "SPC n a showed no agenda dispatcher", timeout=15)
    d.keys("a")
    d.expect(lambda sc: "Agenda item" in sc.text() and re.search(r"devcheck:.*Agenda item", sc.text()), "the agenda lists no Agenda item from devcheck.org", timeout=30)
    d.keys("q")


def org_todo(d, root):
    d.visit(org_file())
    heading(d, "Plain heading")
    d.keys("\x1b", " m", "t")
    d.expect(lambda sc: "[n]" in sc.text() or "NEXT" in sc.text(), "SPC m t showed no keyword choice", timeout=10)
    d.keys("n")
    d.expect(lambda sc: re.search(r"NEXT\s+Plain heading", sc.text()), "NEXT is not shown on the heading")
    d.keys(" m", "t")
    d.expect(lambda sc: "[d]" in sc.text() or "DONE" in sc.text(), "SPC m t showed no keyword choice the second time")
    d.keys("d")
    d.expect(lambda sc: re.search(r"DONE\s+Plain heading", sc.text()), "DONE is not shown on the heading")
    d.keys("\x1b", ":w\r")
    d.s.settle()
    text = read(org_file())
    if not re.search(r"\* DONE Plain heading\n\s*CLOSED: \[", text) or ":LOGBOOK:" not in text:
        raise Failed(f"DONE left no CLOSED stamp and LOGBOOK: {text[:400]!r}")


def org_schedule(d, root):
    d.visit(org_file())
    heading(d, "Target heading")
    d.keys("\x1b", " m", "d", "s")
    d.expect(lambda sc: any("Date" in l for l in minibuffer_rows(sc)), "SPC m d s asked for no date", timeout=10)
    d.keys("+2d\r")
    want = time.strftime("%Y-%m-%d", time.localtime(time.time() + 2 * 86400))
    d.expect(lambda sc: re.search(r"(SCHEDULED: |Scheduled to )<" + want, sc.text()), f"no SCHEDULED <{want}> shown")
    d.keys("\x1b", ":w\r")
    d.s.settle()
    if f"SCHEDULED: <{want}" not in read(org_file()):
        raise Failed("the schedule is not saved")


def org_refile(d, root):
    d.visit(org_file())
    heading(d, "Plain heading")
    # C-c C-w is eyebrowse's prefix in this config (GNU too); SPC m r r refiles.
    d.keys("\x1b", " m", "r", "r")
    d.expect(lambda sc: "Refile" in sc.text(), "SPC m r r asked for no refile target", timeout=15)
    pick(d, "Next Actions", "refile", "Next Actions")
    d.lacks("Plain heading", "the refiled heading is still shown")
    d.keys("\x1b", ":wa\r")
    d.s.settle()
    projects = read(org_file("projects.org"))
    if not re.search(r"\*\* Next Actions\n\*\*\* \w* ?Plain heading", projects):
        raise Failed(f"projects.org after refile: {projects!r}")


def org_links(d, root):
    d.visit(org_file())
    d.expect(lambda sc: "go to target" in sc.text() and "[[*Target" not in sc.text(), "the link is not drawn as its description")
    d.lisp('(progn (goto-char (point-min)) (search-forward "go to target") (goto-char (match-beginning 0)) (point))')
    d.keys("\x1b", "\r")
    d.expect(lambda sc: "Target heading" in cursor_line(sc), "RET on the link did not go to its heading")
    heading(d, "Links")
    d.keys("\x1b", "o", "\x1b", " m", "l", "l")
    d.expect(lambda sc: any("Insert link:" in l for l in minibuffer_rows(sc)), "SPC m l l asked for no link", timeout=10)
    d.keys("https://example.invalid/devcheck\r")
    d.expect(lambda sc: any("Description" in l for l in minibuffer_rows(sc)), "no description asked")
    d.keys("example devcheck\r")
    d.expect(has("example devcheck"), "the inserted link is not shown")
    d.keys("\x1b", ":w\r")
    d.s.settle()
    if "[[https://example.invalid/devcheck][example devcheck]]" not in read(org_file()):
        raise Failed("the link is not saved")


def org_src(d, root):
    d.visit(org_file())
    d.lisp('(progn (goto-char (point-min)) (search-forward "(+ 1 2)") (point))')
    d.keys("\x1b", "\x03'")
    d.expect(lambda sc: "Org Src" in sc.text() or "org-src" in sc.text().lower(), "C-c ' opened no source edit buffer", timeout=15)
    d.keys("gg", "A", " ;; edited", "\x1b", "\x03'")
    d.expect(lambda sc: "devcheck.org" in dc.mode_rows(sc) and "(+ 1 2) ;; edited" in sc.text(), "C-c ' did not bring the edit back")
    d.keys("\x1b", ":w\r")
    d.s.settle()
    if "(+ 1 2) ;; edited" not in read(org_file()):
        raise Failed("the source edit is not saved")


def org_table(d, root):
    d.visit(org_file())
    d.lisp('(progn (goto-char (point-min)) (search-forward "|a|") (point))')
    d.keys("\x1b", "i", "\t", "\x1b")
    # The config draws tables without their bars (org-modern); the text has them.
    d.expect(lambda sc: re.search(r"\ba\s+bbb\b", sc.text()) and re.search(r"\bcc\s+d\b", sc.text()), "the table is not shown")
    text = buffer_text(d)
    if "| a  | bbb |\n| cc | d   |" not in text:
        raise Failed(f"TAB did not align the table: {text[-80:]!r}")


def org_indent(d, root):
    """Text under a heading is shown indented (org-indent-mode's `line-prefix'), the file's own text is not."""
    path = os.path.join(root, "indent.org")
    write(path, "* Top\n** Second\n*** Third\n- deep item\nbody under third\n")
    d.visit(path)
    def columns(sc):
        found = {}
        for line in sc.lines():
            for word in ("Top", "deep item", "body under third"):
                if word in line and word not in found:
                    found[word] = line.index(word)
        return found
    d.expect(lambda sc: len(columns(sc)) == 3, "the org file is not shown")
    at = columns(d.s.screen)
    if not (at["deep item"] >= at["Top"] + 4 and at["body under third"] >= at["Top"] + 4):
        raise Failed(f"text under a third-level heading is not indented: columns {at}\n{d.s.screen.dump()}")
    if "\n- deep item\nbody under third" not in buffer_text(d):
        raise Failed("the indentation is in the buffer's text")


def org_wrap(d, root):
    """A paragraph longer than the window, under an indented heading, wraps at
    words with its continuation rows indented as its first (org-indent-mode's
    `wrap-prefix'), no continuation glyph, and the cursor on the word point is at."""
    path = os.path.join(root, "wrap.org")
    words = [f"word{i:02d}" for i in range(60)]
    write(path, "* Top\n** Second\n" + " ".join(words) + "\n")
    d.visit(path)
    d.expect(lambda sc: any("word00" in line for line in sc.lines()), "the org file is not shown")
    lines = d.s.screen.lines()
    first = next(i for i, line in enumerate(lines) if "word00" in line)
    rows = [line.rstrip() for line in lines[first:] if "word" in line][:3]
    if len(rows) < 2:
        raise Failed(f"the paragraph does not wrap\n{d.s.screen.dump()}")
    indent = rows[0].index("word00")
    for row in rows[1:]:
        if row.index("word") != indent:
            raise Failed(f"a continuation row does not start under the first: {rows}\n{d.s.screen.dump()}")
    if any(row.endswith("\\") for row in rows):
        raise Failed(f"a row broken at a space shows the continuation glyph: {rows}")
    target = rows[1].split()[1]
    d.keys("\x1b", "gg", f"/{target}\r")
    d.s.pump(0.5)
    y, x = d.s.screen.row, d.s.screen.col
    line = d.s.screen.lines()[y]
    if line[x:x + len(target)] != target:
        raise Failed(f"the cursor is not on {target}: row {y} column {x}: {line!r}")
    # Screen-line motion goes up one row. (GNU counts the goal column from
    # the row's visual start, prefix included, so not straight up.)
    d.keys("gk")
    d.s.pump(0.5)
    if d.s.screen.row != y - 1:
        raise Failed(f"gk from row {y} column {x} went to row {d.s.screen.row} column {d.s.screen.col}")


def org_ctrl_return(d, root):
    """C-RET adds an item of the same kind below, from normal and insert state.
    The key is sent as a terminal with the kitty keyboard protocol reports
    it (`CSI 13 ; 5 u'), which GNU's terminal does not read."""
    if d.emacs != "neomacs":
        return
    path = os.path.join(root, "items.org")
    write(path, "* List\n- first\n- [ ] box\n")
    d.visit(path)
    d.keys("\x1b", "gg", "/first\r", "\x1b[13;5u", "second", "\x1b")
    d.keys("gg", "/box\r", "A", "\x1b[13;5u", "below", "\x1b")
    text = buffer_text(d)
    if "- first\n- second\n- [ ] box\n- [ ] below" not in text:
        raise Failed(f"C-RET did not add items of the same kind: {text!r}")


def org_export(d, root):
    d.visit(org_file())
    html = org_file("devcheck.html")
    if os.path.exists(html):
        os.remove(html)
    d.keys("\x1b", "\x03\x05")
    d.expect(lambda sc: "[h]" in sc.text() and "HTML" in sc.text(), "C-c C-e showed no export dispatcher", timeout=15)
    d.keys("h", "h")
    end = time.monotonic() + 30
    while time.monotonic() < end and not os.path.exists(html):
        d.s.pump(0.5)
    if not os.path.exists(html) or "Target heading" not in read(html):
        raise Failed("C-c C-e h h wrote no devcheck.html")
    # The config's own Markdown export (localleader e m).
    d.keys("\x1b", " m", "e", "m")
    d.expect(lambda sc: "Table of Contents" in sc.text() and "[Target heading]" in sc.text(), "SPC m e m showed no Markdown export", timeout=15)
    d.keys("q")


def org_roam(d, root):
    d.visit(os.path.join(root, "README.txt"))
    d.keys("\x1b", " n", "r", "f")
    d.expect(lambda sc: "Node:" in sc.text(), "SPC n r f asked for no node", timeout=30)
    d.keys("devcheck roam node")
    d.s.settle()
    # No such node: RET makes it through the default template.
    d.keys("\r")
    if d.s.wait_for(lambda sc: "[d]" in sc.text() and "default" in sc.text(), 5):
        d.keys("d")
    d.expect(lambda sc: "devcheck_roam_node.org" in sc.text() and re.search(r"title: +devcheck roam node", sc.text()), "no capture buffer for the new node", timeout=15)
    d.keys("\x1b", "\x03\x03")
    roam = os.path.join(str(dc.doom_tty.batch.SANDBOX_HOME), "org/roam")
    end = time.monotonic() + 10
    made = []
    while time.monotonic() < end and not made:
        made = [n for n in os.listdir(roam) if n.endswith("-devcheck_roam_node.org")]
        d.s.pump(0.3)
    if not made:
        raise Failed(f"no roam file was made: {os.listdir(roam)}")
    d.visit(org_file())
    heading(d, "Links")
    d.keys("\x1b", "o", "\x1b", " n", "r", "i")
    d.expect(lambda sc: "Node:" in sc.text(), "SPC n r i asked for no node", timeout=15)
    pick(d, "devcheck roam", "SPC n r i", "devcheck roam node")
    d.expect(has("devcheck roam node"), "the node link is not shown")
    d.keys("\x1b", ":w\r")
    d.s.settle()
    if not re.search(r"\[\[id:[0-9A-Fa-f-]+\]\[devcheck roam node\]\]", read(org_file())):
        raise Failed("no id link to the node is saved")


# --- magit -----------------------------------------------------------------

# Far enough apart (past diff's 3 lines of context) to make two hunks.
MAGIT_A = "line one\nline two\nline three\nline four\nline five\nline six\nline seven\nline eight\nline nine\nline ten\n" + "".join(f"filler {n}\n" for n in range(11, 30)) + "line thirty\n"


def magit_project(emacs):
    root = os.path.join(work(emacs), "magitproj")
    bare = os.path.join(work(emacs), "magit-remote.git")
    shutil.rmtree(bare, ignore_errors=True)
    fresh_repo(root, {"a.txt": MAGIT_A, "b.txt": "bee\n", "README.txt": "magit\n"})
    subprocess.run(["git", "init", "-q", "--bare", "-b", "main", bare], check=True)
    git(root, "remote", "add", "origin", bare)
    git(root, "push", "-q", "-u", "origin", "main")
    return root


def status(d, root):
    d.visit(os.path.join(root, "README.txt"))
    d.keys("\x1b", " g", "g")
    d.expect(lambda sc: "Head:" in sc.text() and "main" in sc.text(), "SPC g g showed no magit status", timeout=30)
    d.s.settle()


def section(d, regexp):
    d.lisp(f'(progn (goto-char (point-min)) (re-search-forward "{regexp}") (beginning-of-line) (point))', quit=False)
    d.keys("\x1b")


def magit_hunks(d, root):
    a = os.path.join(root, "a.txt")
    write(a, MAGIT_A.replace("line two\n", "line two changed\n").replace("line thirty\n", "line thirty changed\n"))
    status(d, root)
    d.expect(has("Unstaged changes"), "no unstaged changes shown")
    section(d, "^modified +a.txt")
    d.keys("\t")
    d.expect(lambda sc: "+line two changed" in sc.text() and "+line thirty changed" in sc.text() and "-line two" in sc.text(),
             "TAB on a.txt showed no diff hunks")
    # The second hunk alone: s stages it, u unstages it.
    d.lisp('(progn (goto-char (point-min)) (re-search-forward "^@@" nil t 2) (beginning-of-line) (point))', quit=False)
    d.keys("\x1b", "s")
    end = time.monotonic() + 10
    while time.monotonic() < end and "line thirty changed" not in git(root, "diff", "--no-ext-diff", "--cached"):
        d.s.pump(0.3)
    cached, unstaged = git(root, "diff", "--no-ext-diff", "--cached"), git(root, "diff", "--no-ext-diff")
    if "+line thirty changed" not in cached or "+line two changed" in cached or "+line two changed" not in unstaged:
        raise Failed(f"s on the second hunk staged:\n{cached}")
    d.expect(has("Staged changes"), "no staged changes shown")
    section(d, "^Staged changes")
    d.lisp('(progn (goto-char (point-min)) (re-search-forward "^Staged changes") (re-search-forward "^@@") (beginning-of-line) (point))', quit=False)
    d.keys("\x1b", "u")
    end = time.monotonic() + 10
    while time.monotonic() < end and git(root, "diff", "--no-ext-diff", "--cached"):
        d.s.pump(0.3)
    if git(root, "diff", "--no-ext-diff", "--cached"):
        raise Failed("u left the hunk staged")
    git(root, "checkout", "--", "a.txt")
    d.keys("q")


def magit_commit_amend(d, root):
    write(os.path.join(root, "b.txt"), "bee\nbuzz\n")
    status(d, root)
    section(d, "^modified +b.txt")
    d.keys("s")
    d.expect(has("Staged changes"), "s staged nothing")
    d.keys("c", "c")
    d.expect(lambda sc: "COMMIT_EDITMSG" in dc.mode_rows(sc), "c c opened no commit message", timeout=60)
    d.keys("\x1b", "i", "devcheck first message", "\x1b", "\x03\x03")
    subject = lambda: git(root, "log", "-1", "--format=%s").strip()
    if not d.s.wait_for(lambda sc: subject() == "devcheck first message", 30):
        raise Failed(f"no commit: {subject()!r}")
    count = git(root, "rev-list", "--count", "HEAD").strip()
    d.expect(lambda sc: "Head:" in sc.text(), "magit status did not come back")
    d.keys("c", "a")
    d.expect(lambda sc: "COMMIT_EDITMSG" in dc.mode_rows(sc) and "devcheck first message" in sc.text(), "c a opened no message to amend", timeout=60)
    d.keys("\x1b", "gg", "cc", "devcheck amended message", "\x1b", "\x03\x03")
    if not d.s.wait_for(lambda sc: subject() == "devcheck amended message", 30):
        raise Failed(f"no amend: {subject()!r}")
    if git(root, "rev-list", "--count", "HEAD").strip() != count:
        raise Failed("c a made a new commit instead of amending")
    d.keys("q")


def magit_log(d, root):
    status(d, root)
    d.keys("l", "l")
    d.expect(lambda sc: "devcheck amended message" in sc.text() and "initial" in sc.text(), "l l showed no log with both commits", timeout=20)
    d.keys("q")
    d.keys("q")


def magit_branch(d, root):
    status(d, root)
    d.keys("b", "c")
    d.expect(lambda sc: "branch starting at" in sc.text(), "b c asked for no starting point", timeout=10)
    pick(d, "main", "b c start", "main")
    d.expect(lambda sc: "Name for new branch" in sc.text(), "b c asked for no name")
    d.keys("devcheck-feature\r")
    d.expect(lambda sc: re.search(r"Head:\s+devcheck-feature", sc.text()), "the new branch is not checked out", timeout=10)
    if git(root, "rev-parse", "--abbrev-ref", "HEAD").strip() != "devcheck-feature":
        raise Failed("git HEAD is not devcheck-feature")
    d.keys("b", "b")
    d.expect(lambda sc: "Checkout" in sc.text(), "b b asked for no branch")
    pick(d, "main", "b b", "main")
    d.expect(lambda sc: re.search(r"Head:\s+main", sc.text()), "b b did not check out main", timeout=10)
    d.keys("q")


def magit_stash(d, root):
    write(os.path.join(root, "README.txt"), "magit\nstashed change\n")
    d.visit(os.path.join(root, "README.txt"))
    key = "Z" if d.lisp("(progn (require 'evil-collection-magit nil t) (bound-and-true-p evil-collection-magit-use-z-for-folds))") == "t" else "z"
    status(d, root)
    d.keys(key)
    d.expect(lambda sc: "Stash" in sc.text() and "both" in sc.text(), f"{key} showed no stash menu")
    d.keys("z")
    d.expect(lambda sc: "Stash message" in sc.lines()[-1], "z asked for no stash message")
    d.keys("devcheck stash\r")
    end = time.monotonic() + 10
    while time.monotonic() < end and "devcheck stash" not in git(root, "stash", "list"):
        d.s.pump(0.3)
    if "devcheck stash" not in git(root, "stash", "list") or "stashed change" in read(os.path.join(root, "README.txt")):
        raise Failed(f"no stash made: {git(root, 'stash', 'list')!r}")
    d.expect(lambda sc: "Stashes" in sc.text(), "the status lists no stash")
    d.keys(key, "p")
    d.expect(lambda sc: "Pop stash" in sc.text() or "stash@{0}" in sc.text(), "Z p asked for no stash", timeout=10)
    d.keys("\r")
    end = time.monotonic() + 10
    while time.monotonic() < end and "stashed change" not in read(os.path.join(root, "README.txt")):
        d.s.pump(0.3)
    if "stashed change" not in read(os.path.join(root, "README.txt")) or git(root, "stash", "list"):
        raise Failed("Z p did not pop the stash")
    git(root, "checkout", "--", "README.txt")
    d.keys("q")


def magit_merge_conflict(d, root):
    git(root, "checkout", "-q", "-f", "main")
    if not git(root, "branch", "--list", "devcheck-feature", check=False).strip():
        git(root, "branch", "devcheck-feature")
    git(root, "checkout", "-q", "devcheck-feature")
    write(os.path.join(root, "a.txt"), MAGIT_A.replace("line five", "line five FEATURE"))
    git(root, "commit", "-q", "-am", "feature edit")
    git(root, "checkout", "-q", "main")
    write(os.path.join(root, "a.txt"), MAGIT_A.replace("line five", "line five MAIN"))
    git(root, "commit", "-q", "-am", "main edit")
    status(d, root)
    d.keys("m", "m")
    d.expect(lambda sc: "Merge" in sc.text(), "m m asked for nothing", timeout=10)
    pick(d, "devcheck-feature", "m m", "devcheck-feature")
    # "Unmerged into origin/main" is on screen before the merge, so wait for the file's own row.
    d.expect(lambda sc: re.search(r"unmerged +\S*a\.txt", sc.text()), "the conflict is not shown in status", timeout=20)
    d.s.settle()
    section(d, "unmerged +[^ \\n]*a\\\\.txt")
    d.keys("\r")
    d.expect(lambda sc: "a.txt" in dc.mode_rows(sc) and "<<<<<<<" in sc.text(), "RET did not show the conflict markers", timeout=15)
    # diff-hl's git process ends about now and its sentinel fails on the
    # combined diff of a conflicted file ("Can't find the beginning of the
    # hunk"); the error discards type-ahead, as command-error-default-function does in GNU.
    d.s.pump(3)
    d.s.settle()
    d.lisp('(progn (goto-char (point-min)) (re-search-forward "^<<<<<<<") (beginning-of-line) (point))', quit=False)
    # smerge: keep the other side (the feature's line).
    d.keys("\x1b", "\x03^o")
    d.lacks("<<<<<<<", "smerge C-c ^ o left the markers")
    d.keys(":w\r")
    status(d, root)
    # vc-git-resolve-when-done stages the file when the last conflict is saved.
    d.expect(lambda sc: re.search(r"modified +\S*a\.txt", sc.text()) and not re.search(r"unmerged +\S*a\.txt", sc.text()),
             "saving the resolved file did not stage it", timeout=20)
    d.s.settle()
    d.keys("c", "c")
    d.expect(lambda sc: "COMMIT_EDITMSG" in dc.mode_rows(sc) and "Merge branch" in sc.text(), "c c offered no merge message", timeout=60)
    d.keys("\x1b", "\x03\x03")
    parents = lambda: git(root, "log", "-1", "--format=%P").split()
    if not d.s.wait_for(lambda sc: len(parents()) == 2, 30):
        raise Failed("no merge commit")
    text = read(os.path.join(root, "a.txt"))
    if "line five FEATURE" not in text or "<<<<" in text:
        raise Failed(f"the resolved a.txt is {text!r}")
    d.keys("q")


def magit_blame(d, root):
    d.visit(os.path.join(root, "a.txt"))
    d.keys("\x1b", "5G", " g", "B")
    d.expect(lambda sc: "feature edit" in sc.text() and "dev-check" in sc.text(), "SPC g B showed no blame headings", timeout=20)
    d.keys("q")
    d.lacks("feature edit", "q did not end the blame")


def magit_push(d, root):
    status(d, root)
    d.keys("P", "p")
    # The first push asks where branch.main.pushRemote should point.
    d.expect(lambda sc: "pushRemote" in sc.text(), "P p asked for no push remote", timeout=10)
    pick(d, "origin", "P p", "origin")
    bare = os.path.join(work(d.emacs), "magit-remote.git")
    local = git(root, "rev-parse", "HEAD").strip()
    end = time.monotonic() + 30
    while time.monotonic() < end and subprocess.run(["git", "-C", bare, "rev-parse", "main"], capture_output=True, text=True).stdout.strip() != local:
        d.s.pump(0.5)
    if subprocess.run(["git", "-C", bare, "rev-parse", "main"], capture_output=True, text=True).stdout.strip() != local:
        raise Failed(f"P p did not push main\n{d.s.screen.dump()}")
    d.expect(lambda sc: "Unpushed" not in sc.text() and "Unmerged into origin" not in sc.text(), "status still lists unpushed commits", timeout=10)
    d.keys("q")


# --- keys: evil, the user's bindings and leader keys, on the dashboard too ----

KEYS_DUMP = os.path.join(HERE, "keys-dump.el") if "HERE" in globals() else os.path.join(os.path.dirname(os.path.abspath(__file__)), "keys-dump.el")


def keys_dump_file(emacs):
    return os.path.join(work(emacs), "keys.dump")


def keys_project(emacs):
    if os.path.exists(keys_dump_file(emacs)):
        os.remove(keys_dump_file(emacs))
    return edit_project(emacs)


def keys_dump(d, label):
    """The bindings active right now (buffer and evil state kept), appended under LABEL."""
    count = d.lisp(f'(progn (load "{KEYS_DUMP}" nil t) (devcheck-keys-dump "{keys_dump_file(d.emacs)}" "{label}"))', quit=False)
    if not count.isdigit() or int(count) < 50:
        raise Failed(f"the {label} key dump wrote {count!r} bindings")


def leader(d, keys, shows, what, timeout=10):
    """SPC then KEYS, each alone; SHOWS on screen proves the command ran. Then C-g."""
    d.keys(" ", *keys)
    d.expect(shows if callable(shows) else (lambda sc: shows in sc.text()), what, timeout=timeout)
    d.quit()
    d.keys("\x1b")


def keys_dashboard(d, root):
    """`EDITOR FILE' starts in the user's dashboard: a Doom dashboard buffer in normal state."""
    state = d.lisp('(format "%S" (list major-mode (bound-and-true-p evil-state) (buffer-name)))')
    if "dashboard-mode" not in state or " normal " not in state:
        raise Failed(f"the session did not start in the dashboard in normal state: {state}")
    keys_dump(d, "dashboard")


def keys_dashboard_leader(d, root):
    # which-key lists the leader map: the user's own prefixes among Doom's.
    d.keys(" ")
    d.expect(lambda sc: "org-life" in sc.text() and "buffer" in sc.text() and "yank/copy" in sc.text(),
             "SPC on the dashboard showed no which-key list with the user's prefixes", timeout=10)
    d.keys("o")
    d.expect(lambda sc: "Capture (DWIM)" in sc.text() and "agenda/review" in sc.text(), "SPC o showed no org-life list", timeout=10)
    d.quit()
    d.keys("\x1b")
    leader(d, ["b", "b"], lambda sc: any("Switch to:" in l for l in minibuffer_rows(sc)), "SPC b b on the dashboard asked for no buffer")
    leader(d, ["f", "f"], lambda sc: any("Find file" in l for l in minibuffer_rows(sc)), "SPC f f on the dashboard asked for no file")
    leader(d, [" "], lambda sc: any("Fd" in l for l in minibuffer_rows(sc)), "SPC SPC on the dashboard opened no consult-fd prompt")
    leader(d, [":"], lambda sc: any("M-x" in l for l in minibuffer_rows(sc)), "SPC : on the dashboard opened no M-x prompt")


def keys_dashboard_motion(d, root):
    """Evil motions move point in the dashboard (Doom snaps it to the
    dashboard's buttons, so only the direction is asked), and `:' opens the ex line."""
    d.keys("\x1b", "gg")
    top = d.line()
    d.keys("j")
    down = d.line()
    if down <= top:
        raise Failed(f"j on the dashboard went from line {top} to {down}")
    d.keys("G")
    last = d.line()
    if last < down:
        raise Failed(f"G on the dashboard reached line {last}, above j's {down}")
    d.keys("k")
    if d.line() >= last and last != down:
        raise Failed(f"k on the dashboard stayed on line {d.line()}")
    d.keys("gg")
    if d.line() != top:
        raise Failed(f"gg on the dashboard reached line {d.line()}, not {top}")
    d.keys(":")
    d.expect(lambda sc: sc.lines()[-1].startswith(":"), ": on the dashboard opened no ex line")
    d.quit()
    d.keys("\x1b")


def keys_states(d, root):
    """The bindings of a file buffer in normal, insert and visual state."""
    fresh_edit(d, root)
    keys_dump(d, "file-normal")
    d.keys("i")
    if d.lisp("evil-state", quit=False) != "insert":
        raise Failed("i did not enter insert state")
    keys_dump(d, "file-insert")
    d.keys("\x1b", "v")
    if d.lisp("evil-state", quit=False) != "visual":
        raise Failed("v did not enter visual state")
    keys_dump(d, "file-visual")
    d.keys("\x1b")
    if d.lisp("evil-state") != "normal":
        raise Failed("ESC did not return to normal state")


def keys_user_bindings(d, root):
    """The user's own leader keys and window keys do their work in a file buffer."""
    path = fresh_edit(d, root) or os.path.join(root, "edit.txt")
    # SPC y f: jr/copy-file-path.
    d.keys(" ", "y", "f")
    d.until("(format \"%s\" (car kill-ring))", lambda v: "edit.txt" in v, 10, "SPC y f copied no file path")
    # SPC i u 4: a UUID at point.
    # (The text is whatever the config's `uuidgen' call prints: under the
    # sandbox PATH that is macOS uuidgen's usage text, in GNU too.)
    d.keys("\x1b", "G", "o", "\x1b")
    before = len(buffer_text(d))
    d.keys(" ", "i", "u", "4")
    d.until("(buffer-size)", lambda v: v.isdigit() and int(v) > before + 8, 10, "SPC i u 4 inserted nothing")
    d.keys("\x1b")
    # SPC f /: consult-line.
    leader(d, ["f", "/"], lambda sc: any("Go to line" in l for l in minibuffer_rows(sc)), "SPC f / opened no consult-line prompt")
    # C-h and C-l (the user's :n bindings) move between side-by-side windows.
    d.keys(":vsplit\r")
    d.s.settle()
    edge = lambda: int(d.lisp("(car (window-edges))"))
    d.keys("\x1b", "\x0c")
    right = edge()
    d.keys("\x08")
    left = edge()
    if not (left == 0 and right > 0):
        raise Failed(f"C-l then C-h left the selected window at columns {right} then {left}")


def keys_esc_then_ex(d, root):
    """ESC then `:w' RET typed at a person's pace saves, from insert state
    and while a slow command still runs.  The second is neomacs's own: it
    reads the keyboard on a thread and knows the `:' came well after the
    ESC, where GNU, busy when both arrived, reads Meta-: (and evaluates `w')."""
    path = os.path.join(root, "edit.txt")
    fresh_edit(d, root)
    d.lisp("(progn (define-key evil-normal-state-map \"Q\" (lambda () (interactive) (let ((i 0)) (while (< i 40000000) (setq i (1+ i)))))) t)")
    if d.emacs == "neomacs":
        # A terminal with the kitty keyboard protocol reports the escape
        # key as `CSI 27 u': the escape key however soon a key follows.
        d.keys("\x1b")
        d.s.settle(quiet=0.5, timeout=5)
        before = read(path)
        d.keys("i", "x")
        d.s.send("\x1b[27u:w\r")
        if not d.s.wait_for(lambda sc: read(path) != before or "Eval:" in sc.lines()[-1] or "Debugger" in sc.text(), 10) or read(path) == before:
            raise Failed(f"`CSI 27 u' :w RET in one write did not save\n{d.s.screen.dump()}")
    for slow in ((False, True) if d.emacs == "neomacs" else (False,)):
        for gap in (0.15, 0.06, 0.04):
            d.keys("\x1b")
            d.s.settle(quiet=0.5, timeout=5)
            before = read(path)
            d.keys("i", "x")
            if slow:
                d.keys("\x1b")
                d.s.send("Q")
                time.sleep(0.1)
            d.s.send("\x1b")
            time.sleep(gap)
            d.s.send(":w\r")
            what = f"ESC, {gap * 1000:.0f} ms, :w RET" + (" during a slow command" if slow else " from insert state")
            if not d.s.wait_for(lambda sc: read(path) != before or "Eval:" in sc.lines()[-1] or "Debugger" in sc.text(), 10) or read(path) == before:
                raise Failed(f"{what} did not save\n{d.s.screen.dump()}")


def keys_parity(d, root):
    """Every binding dumped above is the one GNU Emacs has with this config."""
    mine = keys_dump_file(d.emacs)
    if d.emacs == "gnu":
        if len(read(mine).splitlines()) < 2000:
            raise Failed(f"GNU's key dump holds only {len(read(mine).splitlines())} lines")
        return
    gnu = keys_dump_file("gnu")
    if not os.path.exists(gnu):
        raise Failed(f"no GNU key dump at {gnu}: run --emacs gnu --only keys first")
    # key-description spells the event `C-i' as <C-i> in GNU 31.2 and C-<i> here.
    lines = lambda path: {l.replace("\tC-<i>\t", "\t<C-i>\t") for l in read(path).splitlines()}
    a, b = lines(gnu), lines(mine)
    # The global map differs by Emacs version (GNU is 31.2; neomacs carries
    # newer Lisp: C-x W for C-x w, more C-x v keys) and by GNU's macOS build
    # (its s- keys): counted, and excused where an active map only inherits it.
    pair = lambda l: tuple(l.split("\t")[1:])
    globally = {pair(l) for l in a ^ b if l.startswith("global-map\t")}
    differs = sorted(l for l in a ^ b if not l.startswith("global-map\t") and pair(l) not in globally)
    print(f"key bindings compared: {len(a & b)} the same; {len(globally)} global-map differences by Emacs version; {len(differs)} others", flush=True)
    if differs:
        raise Failed("bindings differ from GNU's:\n" + "\n".join(("- " if l in a else "+ ") + l for l in differs[:60]))




SESSIONS = {
    "lsp-rust": (rust_project, "README.txt", [
        ("attach", rust_attach), ("diagnostics", rust_diagnostics), ("definition", rust_definition),
        ("references", rust_references), ("hover", rust_hover), ("completion", rust_completion),
        ("rename", rust_rename), ("code-action", rust_code_action), ("format", rust_format),
        ("symbols", rust_symbols), ("shutdown", rust_shutdown)]),
    "lsp-ts": (ts_project, "README.txt", [
        ("attach", ts_attach), ("diagnostics", ts_diagnostics), ("definition", ts_definition),
        ("references", ts_references), ("completion", ts_completion), ("shutdown", ts_shutdown)]),
    "search": (text_project, "README.txt", [
        ("project", search_project), ("resume", search_resume), ("export", search_export),
        ("buffer", search_buffer), ("star", search_star)]),
    "files": (lambda e: text_project(e, "filesproj"), "README.txt", [
        ("fd", files_fd), ("project", files_project), ("find-file", files_find_file), ("recent", files_recent),
        ("buffers", files_buffers), ("projects", files_projects), ("dired", files_dired), ("treemacs", files_treemacs)]),
    "editing": (edit_project, "README.txt", [
        ("visual", edit_visual), ("text-objects", edit_text_objects), ("repeat-macro", edit_repeat_macro),
        ("marks-jumps", edit_marks_jumps), ("undo-redo", edit_undo_redo), ("windows-buffers", edit_windows_buffers),
        ("substitute", edit_substitute), ("comment", edit_comment), ("surround", edit_surround),
        ("multiple-cursors", edit_multiple_cursors), ("snippet", edit_snippet), ("pairs-indent", edit_pairs_indent)]),
    "org": (org_home, "README.txt", [
        ("capture", org_capture), ("agenda", org_agenda), ("todo", org_todo), ("schedule", org_schedule),
        ("refile", org_refile), ("links", org_links), ("src", org_src), ("table", org_table),
        ("indent", org_indent), ("wrap", org_wrap), ("ctrl-return", org_ctrl_return), ("export", org_export), ("roam", org_roam)]),
    "keys": (keys_project, "README.txt", [
        ("dashboard", keys_dashboard), ("dashboard-leader", keys_dashboard_leader), ("dashboard-motion", keys_dashboard_motion),
        ("states", keys_states), ("user-bindings", keys_user_bindings), ("esc-then-ex", keys_esc_then_ex), ("parity", keys_parity)]),
    "magit": (magit_project, "README.txt", [
        ("hunks", magit_hunks), ("commit-amend", magit_commit_amend), ("log", magit_log), ("branch", magit_branch),
        ("stash", magit_stash), ("merge-conflict", magit_merge_conflict), ("blame", magit_blame), ("push", magit_push)]),
}
LSP_SESSIONS = {"lsp-rust", "lsp-ts"}


def run_session(emacs, name, only_checks=None):
    builder, first, checks = SESSIONS[name]
    root = builder(emacs)
    failed = 0
    d = Dev(emacs, [os.path.join(root, first)], lsp=name in LSP_SESSIONS)
    print(f"{name}: doom started: screen {d.first_screen:.1f}s settled {d.settled:.1f}s idle loader {d.idle_loaded:.1f}s", flush=True)
    try:
        for check, fn in checks:
            if only_checks and check not in only_checks and check != "attach":
                continue
            label = f"{name}/{check}"
            if d.s.status is not None:
                print(f"FAIL {label}: the session exited {d.s.status}", flush=True)
                failed += 1
                continue
            reset = (lambda: None) if check == "shutdown" else d.reset
            failed += not dc.run(label, lambda: (reset(), fn(d, root)), {})
    finally:
        try:
            d.close()
        except Failed as e:
            print(f"FAIL {name}/cleanup: {e}", flush=True)
            failed += 1
    return failed


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--emacs", choices=("neomacs", "gnu"), default="neomacs")
    parser.add_argument("--only", nargs="*", help="SESSION or SESSION/CHECK")
    parser.add_argument("--planted-failure", action="store_true")
    args = parser.parse_args()
    if args.planted_failure:
        root = rust_project(args.emacs)
        d = Dev(args.emacs, [os.path.join(root, "README.txt")])
        try:
            ok = dc.run("planted-failure", lambda: rust_attach(d, root) or d.timed("planted", ["gd"], has("fn no_such_function"), "planted failure", 5), {})
        finally:
            d.close()
        sys.exit(0 if ok else 1)
    wanted = {}
    for item in args.only or SESSIONS:
        session, _, check = item.partition("/")
        wanted.setdefault(session, set())
        if check:
            wanted[session].add(check)
    failed = 0
    for name in SESSIONS:
        if name in wanted:
            failed += run_session(args.emacs, name, wanted[name])
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()

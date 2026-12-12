#!/usr/bin/env python3
"""Start Doom Emacs plus the user config in a terminal, in the batch harness's sandbox.

usage: tools/doom-tty.py [--emacs neomacs|gnu] [--print] [ARGS...]

Runs `neomacs ARGS` (or the oracle, `emacs -nw ARGS`) in this terminal
against the private Doom install tools/doom-batch.py sets up: the sandbox
HOME, whose ~/.config/emacs is the private install and ~/.doom.d the user's
config (read only), and tools/doom-tty/site-start.el, which skips the
config's outside effects.  --print writes the environment and argv instead,
one `KEY=VALUE` per line then the argv, for a harness to start it itself.
Paths come from the same variables as tools/doom-batch.py's.
"""
import fcntl, importlib.util, os, re, shlex, shutil, sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location("doom_batch", REPO / "tools/doom-batch.py")
batch = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(batch)
SITE = REPO / "tools/doom-tty"


def environment(emacs="neomacs"):
    """The variables a sandboxed interactive run sets over the caller's environment."""
    home = batch.SANDBOX_HOME
    env = {"HOME": str(home), "DOOMDIR": str(home / ".doom.d") + "/",
           # startup.el finds the init directory under $XDG_CONFIG_HOME first: the
           # caller's would be the real ~/.config/emacs.
           "XDG_CONFIG_HOME": str(home / ".config"), "XDG_CACHE_HOME": str(home / ".cache"),
           "XDG_DATA_HOME": str(home / ".local/share"), "XDG_STATE_HOME": str(home / ".local/state"),
           # site-start.el first, then the default load-path (the empty element).
           # GNU here is nix's emacsWithPackages, whose site-lisp subdirs.el
           # puts its own directory first; ours comes after it and its
           # subdirs.el moves it back in front, so our site-start.el wins.
           "EMACSLOADPATH": f"{SITE}:" if emacs == "neomacs" else f":{SITE}"}
    if emacs == "neomacs":
        env["ROMACS_RUNTIME_ROOT"] = os.environ.get("ROMACS_RUNTIME_ROOT", str(REPO / "vendor/romacs"))
        # The world store defaults under XDG_CACHE_HOME, the sandbox's here.
        env.update({k: os.environ[k] for k in ("ROMACS_WORLD", "NEOMACS_INIT_WORLD", "NEOMACS_WORLD_STORE", "NEOMACS_WORLD_TRACE") if k in os.environ})
    return env


def argv(emacs="neomacs", args=()):
    return ([str(batch.NEOMACS)] if emacs == "neomacs" else ["emacs", "-nw"]) + list(args)


def prepare():
    """The sandbox and the neomacs profile, idempotently (tools/doom-batch.py's
    setup), one caller at a time: setup rewrites the profile in place."""
    batch.SANDBOX_HOME.mkdir(parents=True, exist_ok=True)
    with open(batch.SANDBOX_HOME / ".doom-tty.lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        _prepare()


def _prepare():
    batch.setup()
    # A ~/.emacs.d shadows ~/.config/emacs (startup.el `startup--xdg-or-homedot');
    # a session that started before the XDG variables were pinned left one.
    stray = batch.SANDBOX_HOME / ".emacs.d"
    if stray.is_dir() and not stray.is_symlink():
        shutil.rmtree(stray)
    # The user's tools (fd for SPC SPC, git, rg) are on PATH through
    # ~/.nix-profile/bin, which the config's exec-path-from-shell takes
    # from a login shell run under the sandbox HOME: the same link here.
    profile = Path.home() / ".nix-profile"
    link = batch.SANDBOX_HOME / ".nix-profile"
    if profile.exists() and not link.is_symlink():
        link.symlink_to(profile)
    # treemacs's saved workspaces name projects under the user's home; one the
    # sandbox HOME lacks stops startup at a prompt, as it would the user's.
    persist = batch.EMACSDIR / ".local/cache/treemacs-persist"
    if persist.exists():
        for rel in re.findall(r"^ - path :: ~/(\S+)$", persist.read_text(encoding="utf-8"), re.M):
            (batch.SANDBOX_HOME / rel).mkdir(parents=True, exist_ok=True)


def main():
    args = sys.argv[1:]
    emacs = "neomacs"
    if args[:1] == ["--emacs"]:
        emacs, args = args[1], args[2:]
    show = args[:1] == ["--print"]
    if show:
        args = args[1:]
    prepare()
    env, cmd = environment(emacs), argv(emacs, args)
    if show:
        for k, v in env.items():
            print(f"{k}={v}")
        print("unset DOOMPROFILE")
        print(shlex.join(cmd))
        return
    full = dict(os.environ)
    full.pop("DOOMPROFILE", None)
    full.update(env)
    os.chdir(batch.SANDBOX_HOME)
    os.execvpe(cmd[0], cmd, full)


if __name__ == "__main__":
    main()

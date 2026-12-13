# doomed

doomed is a terminal Emacs written in Rust that runs an unmodified Doom Emacs
config. The aim is Emacs's power with the startup speed and typing feel of
Neovim, in a terminal.

It is built on [romacs](vendor/romacs), an Emacs Lisp VM in Rust, vendored
here with patches. doomed adds the terminal front end and the Doom support.
Behaviour is checked against GNU Emacs 31: where the two differ on the same
input, GNU is right.

This is a personal project and still early. It runs one author's Doom config
day to day on macOS and NixOS (aarch64).

## Build and install

The flake provides everything the build needs: the Rust toolchain that
`rust-toolchain.toml` pins, a C compiler, pkg-config, and on Linux
Fontconfig, FreeType and Expat.

```sh
nix develop            # or `direnv allow`, which uses .envrc
bash tools/install.sh  # builds the release binary, then installs it
```

`tools/install.sh [PREFIX]` installs to `~/.local` by default. It writes a
`doomed` launcher to `PREFIX/bin` and copies the binary and `emacsclient` to
`PREFIX/share/doomed/bin`. The Lisp tree stays in this checkout, and the
launcher points at it, so keep the checkout where it is. Rerun the script
after each rebuild.

Without Nix, install Rust with rustup (it reads `rust-toolchain.toml`) and a C
compiler. On Linux you also need the Fontconfig, FreeType and Expat
development files where pkg-config finds them.

## Set up Doom

doomed runs a Doom install that GNU Emacs has already synced. Doom keys its
generated profile on the Emacs version, and doomed reports 32.0, so give it a
profile of its own from the one GNU wrote:

```sh
doom sync                                          # with GNU Emacs, as usual
python3 tools/doomed-profile.py ~/.config/emacs    # your Doom directory
```

The script writes `.local/etc/@/init.32.0.el` beside GNU's profile and links
the straight build directory. It drops the GNU install's own Lisp directories
from `load-path` and keeps packages installed beside it, such as nix-built
jinx or vterm with their compiled modules. GNU's files are left alone. Rerun
it after every `doom sync`. A chemacs setup works too: point the script at the
profile's `user-emacs-directory`.

## Use

```sh
doomed [FILE...]          # edit in this terminal, like `emacs -nw`
doomed --batch ARGS...    # like `emacs --batch`
```

`emacsclient` is installed beside the binary, where with-editor looks for it.

## Fast starts

The first launch runs your whole config, which can take several seconds.
Meanwhile, a background process saves an image of the session as it stands
once init has finished, under `~/.cache/doomed/worlds`. Later launches restore
that image instead of running init. On the author's config that brings a start
from 7–12 s down to 0.5–1.5 s.

- **When the image is used.** It is tied to the executable, every file init
  read, and the environment. Variables a terminal or shell sets per window are
  left out of that comparison. A rebuild, a config edit or a different
  environment means one cold start, then fast ones again. Each project's
  direnv or nix dev shell is its own environment.
- **When it is not.** A launch with an option argument (anything starting
  with `-`) always runs init.
- **Processes.** Processes that startup began, such as a direnv export, get a
  few seconds to finish before the image is saved. A server still running then
  (a Copilot language server, say) is stopped, and its package starts it again
  when needed.
- **Preloading.** Packages Doom would load in the first idle seconds are
  loaded into the image too. The list lives in
  `~/.cache/doomed/preload-features.el`.

`DOOMED_WORLD_TRACE=1 doomed` prints to stderr whether the image was used,
and if not, why.

## Environment variables

| Variable | Effect |
| --- | --- |
| `DOOMED_WORLD_TRACE=1` | Say on stderr how the session started and why an image was not used. |
| `DOOMED_STAGE_TRACE=1` | Say on stderr what each startup hook function costs. |
| `DOOMED_LOAD_PROFILE=FILE` | Append a JSON line per loaded file to FILE, with read, expand, compile and run times. |
| `DOOMED_INIT_WORLD=off` | Never use the saved image. |
| `DOOMED_WORLD_STORE=DIR` | Keep images in DIR instead of `~/.cache/doomed/worlds`. |
| `ROMACS_RUNTIME_ROOT=DIR` | The romacs Lisp tree. The launcher sets it. |

## Layout

- `crates/doomed`: the binary. `src/tty` is the terminal front end (input,
  painting, the saved image), `src/world.rs` the image store, and `src/main.rs`
  the batch session.
- `vendor/romacs`: the VM, the layout engine and the Lisp tree. Changes to it
  are kept as patches in `tools/romacs-*.patch`.
  `tools/vendor-replay-check.sh` replays the vendoring from a romacs checkout
  and checks that the patches reproduce the tree byte for byte.
- `tools/tty-check`: checks that drive the real binary through a pty.
- `tools/doom-batch`, `tools/doom-tty.py`: a sandboxed Doom install for checks
  (Doom workflows, key bindings, batch probes). The sandbox reads your config
  but writes nothing outside it.
- `tools/bench`: startup and typing benchmarks.

## Checks

```sh
cargo test --release -p doomed
python3 tools/tty-check/tty_check.py
bash tools/doom-batch/probes.sh               # batch parity with GNU `emacs`
```

The Doom checks need the sandbox's paths in `DOOM_EMACSDIR`, `DOOM_HOME` and
`DOOM_RUNS`, as set up by `tools/doom-batch.py`. Never point these at your
real Doom install.

```sh
python3 tools/tty-check/doom_check.py --emacs doomed
python3 tools/tty-check/dev_check.py --emacs doomed    # `--emacs gnu` runs GNU as the reference
python3 tools/tty-check/cache_check.py
python3 tools/tty-check/init_world_check.py
```

## License

GPL-3.0-or-later. romacs is a modified version of GNU Emacs. Files inherited
from GNU Emacs keep their copyright and licence notices (see
`vendor/romacs/COPYING` and `vendor/romacs/NOTICE`).

# Editor latency bench

`bench.py` drives each editor through a pty (120x40) and times every key from
the moment it is written until the last byte of the paint it causes. A burst
ends after 20 ms of silence for key events, or 50 ms for one-shot scenarios.
Keys are sent 120 ms apart. Before the first key, the editor has to be idle,
meaning under 20 ms of CPU in a 1 s window. Every scenario checks the result
afterwards: it reads the saved file or asks the editor where the cursor is.
`selftest` runs `nvim-wrong` (mappings that do the wrong thing) and expects
every scenario to fail.

The keystroke scenarios (`keystroke`, `keystroke_mid`) are open-loop: one
character every 120 ms whatever the editor is doing, as a typist who does not
wait for the screen. Each row gets two more numbers:

- echo: from the write until the first read after which the typed character
  is on screen just left of the cursor (the screen model in
  `tools/tty-check`). A key shown only after later keys were typed gets the
  time of that later read. A run fails if more than 5% of the keys never
  show.
- settled: the end of the burst that holds the echo.

Echo is the number that matches how typing feels. The older last-byte number
of a closed-loop harness rewarded an editor that paints the previous key when
the next one arrives.

## Editors

| name | what |
|---|---|
| `nvim-user` | `nvim` on PATH (the user's nixvim wrapper), the real config. State, cache and data dirs are private to the run. LSP (`vim.lsp.enable/start`), copilot and supermaven are stubbed out with `--cmd`. |
| `nvim-clean` | `nvim --clean -n` |
| `neomacs-doom` | neomacs with the user's Doom config, via `tools/doom-tty.py` (sandboxed `DOOM_*` dirs). `DOOM_TTY_NO_LSP=1` makes `lsp!` a no-op. Evil keys, relative line numbers. |
| `emacs-doom` | GNU Emacs 31 with the same Doom sandbox |
| `neomacs` | neomacs with no init, Emacs keys, HOME set to the run's scratch dir |
| `neomacs-doom-b`, `neomacs-b` | the same on the binary `NEOMACS_B` (with Lisp tree `NEOMACS_B_ROOT`), run alternately with the first for a before/after pair |

On both sides, LSP and the AI completion plugins are held back so that no
rust-analyzer or node process runs. The harness flags any of them that does
start.

## Scenarios (40k-line, 3 MB Rust file unless noted)

`keystroke` (200 chars inserted at line 20000), `motion_j`, `motion_k`,
`motion_w`, `scroll_cf`, `scroll_cd`, `edit_dd`, `edit_x`, `search_n`
(`/foo<RET>` then 30 `n`), `keystroke_mid` and `motion_j_mid` (an 8k-line,
0.6 MB file), `cold_start` (launch until the last line is shown after `G`),
`open_15mb` (the same on a 15 MB text file).

Note: nvim-user's snacks `bigfile` (1 MiB threshold) turns off treesitter,
line numbers and swap on the 3 MB file. Doom keeps every mode on: rustic,
smartparens, corfu, yasnippet-capf, and the user's `font-lock-ensure` hook. On
the 0.6 MB file (`*_mid`), nvim-user runs with all features on.

## Running

Run alone on the machine; check `uptime` first.

```sh
S=/path/to/scratch
export DOOM_EMACSDIR=$S/doom-emacsdir DOOM_HOME=$S/doom-home DOOM_RUNS=$S/doom-runs \
       NEOMACS_WORLD_STORE=$S/worlds ROMACS_RUNTIME_ROOT=$PWD/vendor/romacs
# optional: NEOMACS=/path/to/neomacs binary (defaults to target/release/neomacs)
python3 -I tools/bench/bench.py corpus
python3 -I tools/bench/bench.py selftest
python3 -I tools/bench/bench.py floor
python3 -I tools/bench/bench.py run --editors nvim-user,neomacs-doom --runs 5 \
        --out tools/bench/results/run.json
python3 -I tools/bench/bench.py reap   # kills anything a killed harness left
```

`--scenarios a,b` limits the set. `probe` prints which plugins/modules loaded.

Every editor runs in its own session. On exit, timeout, exception or signal,
the harness sends TERM and then KILL to every process it has seen in the tree.
It also keeps a pid ledger in the work dir, so the next start reaps leftovers.

## Profiling neomacs

```sh
python3 -I tools/bench/profile.py keys --keys j --n 200 --line 10000 --sample 20 --out $S/prof-j.txt
python3 -I tools/bench/profile.py insert --out $S/prof-ins.txt
python3 -I tools/bench/profile.py open --file src --out $S/prof-open.txt
```

This writes the Lisp CPU profile (`bench-profile.el`) to `--out` and the native
`sample` output to `--out`.sample. `NEOMACS_TTY_STATS=1` prints per-paint
layout, render and snapshot timings when neomacs exits.

## Results (2026-12-11)

| file | contents |
|---|---|
| `results/main-baseline.json` | all four editors on the pre-fix binary: keystroke, motion_j/k/w, scroll_cf. The run was stopped there because the Mac idle-slept. |
| `results/main-baseline-2.json` | all four editors on the pre-fix binary, the remaining scenarios (run under `caffeinate`) |
| `results/after-fix.json` | neomacs-doom with the `looking-back` and `field-end` fixes |
| `results/emacs-doom.json` | GNU Emacs + Doom, a reduced set |
| `results/emacs-doom-keystroke-pace1s.json` | GNU keystroke with `BENCH_PACE_S=1.0` |
| `results/floor.json`, `results/selftest.json` | harness floor, planted failures |
| `results/typing-echo.json` | keystroke_mid echo/settled: nvim-user, emacs-doom, neomacs base and f5 (base ran on the new Lisp tree, whose primitive it lacks; only the nvim-user and emacs-doom rows stand) |
| `results/typing-echo-mid.json`, `results/typing-echo-40k.json` | base vs f5 with each binary's own Lisp; 40k includes nvim-user and emacs-doom |
| `results/typing-echo-f6.json` | f5 vs f6 (scan polls in the primitive; superseded) |
| `results/typing-echo-final.json` | base vs the final binary, both keystroke scenarios, 5 runs |
| `results/motion-final.json` | nvim-user vs neomacs-doom (final binary): motion_j, scroll_cf, scroll_cd, edit_dd |

Caveats:

- Run under `caffeinate -i -s`, or the Mac idle-sleeps in the middle of a run.
- GNU emacs-doom's 3.4 ms closed-loop `keystroke` was explained by the echo
  check: GNU shows key k only once key k+1 arrives (its capf runs under
  `while-no-input` and is aborted). Its echo is 123 ms at a 120 ms pace.
- Before 2026-12-11 the `neomacs` adapter ran with the user's real HOME. It
  loaded their init, whose `*Warnings*` window took 9 of the 40 rows (hence
  26.7 lines per `C-v`), and it wrote to their `~/.config/emacs`.

`results/baseline.json` and `results/doom-startup.json` come from an earlier
pass on an overloaded machine. Do not use them.

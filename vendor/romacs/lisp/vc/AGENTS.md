# lisp/vc

GNU's vc plus Romacs's review views.  GNU's files (`vc.el`, `vc-git.el`,
`vc-dir.el`...) stay close to GNU for upstream ports: new code, new files.

## Boundary

- Generic views carry no "git" literal and no process call: `vc-change*.el`,
  `vc-commit.el`, `vc-status*.el`, `vc-review.el`, `vc-log-*.el`,
  `vc-region-history.el`, `vc-blame.el`, `vc-reflog.el`, `vc-rebase.el`,
  `vc-ops*.el`, `lisp/ui/romacs-sections.el`.  They reach git only through
  `vc-call-backend` (`vc-ops-step` inside an operation).
- Git lives in one backend file per view, `vc-git-change.el` (runner and
  joins), `vc-git-review.el`, `vc-git-status.el`, `vc-git-log.el`,
  `vc-git-history.el`, `vc-git-ops.el`, `vc-git-blame.el`,
  `vc-git-reflog.el`, `vc-git-bisect.el`, `vc-git-rebase.el`, named `vc-git-`
  so `vc-call-backend` finds them.  Each requires `vc-git` and no sibling;
  `vc-git.el` requires them all after its provide.  A new part joins that list.

## The change and running git

- A change is (ROOT BASE TARGET), each endpoint a revision, `:index` or
  `:worktree`, BASE nil the empty tree; every review surface is one, shown
  by `vc-change-show`.
- Git runs async, never blocking an interactive path, through
  `vc-git--async` (paths go through it), `vc-git--review-run` (no optional
  locks), `vc-git--ops-run` (no prompt, no editor) or `vc-git--bisect-run`.
  Async backend calls return a stopper (`vc-change-cancel`); views drop
  stale results by generation.  Parallel queries meet in
  `vc-git--change-join`.
- One write at a time: a view holds it (`vc-change-write`) until its
  refresh shows; operations hold one lock per repository (`vc-ops-core.el`).

## Safety rules

- Paths are literal (`vc-git--async` sets GIT_LITERAL_PATHSPECS); `--` ends
  revisions.  Branches by full ref (refs/heads/NAME), never a bare name.
- Resolve ids once (`change-resolve`) and check them again before mutating:
  discard only while the disk fingerprint and object names match, land
  from the id trunk was found at, drop a branch only at its expected id,
  look at a worktree again before removing it.
- Never a plain push --force: force is a lease on the remote-tracking id.

## Tests

- `test/romacs/lisp/vc-*-tests.el`: parsers on fixture strings; each
  user-facing command on real git in a temp repo, HOME and
  GIT_CONFIG_GLOBAL at scratch files, signing off.  Fakes keep arity.
- `python3 tools/test-ert --binary ROMACS --file FILE`, plus GNU's
  `test/gnu/test/lisp/vc/vc-git-tests.el`.

## Traps and UI

- A closure never captures a special variable: never name a local `values`
  or another GNU special (a join that did hung status reads).
- No key in UI text: hints from live keymaps (`romacs-key-hints`), popup
  labels from keymap-popup descriptions.  Faces inherit theme faces; icons
  through `romacs-icon` and the `vc` surface, all fine with icons off.
  Commands declare their mode: `(interactive nil vc-change-mode)`.

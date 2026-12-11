# lisp/ui

Romacs's native UI layer: pane chrome, child-frame layers, floating popups,
themes and face roles, live key hints, lists, foldable sections, icons, and
the in-buffer UI kit.  Full UI language and `7+1` surface contract: `doc/ui.org`.

## Boundary

- Chrome & themes: `lisp/ui/romacs-faces.el`, `lisp/ui/romacs-chrome.el`, `lisp/ui/romacs-theme.el`,
  `lisp/ui/romacs-theme-roles.el`, `lisp/ui/romacs-pane-header.el` (windows' tab lines, no mode lines).
- Layers & popups: `lisp/ui/romacs-layer.el` (placement, glass, toasts,
  workspace window), `lisp/ui/romacs-floater.el` (kinds, focus, the hide
  seam, key-taking), `lisp/ui/romacs-popup.el` (menus, hints, cards,
  drawers), `lisp/ui/romacs-input.el` (floating inputs).
- Buffer UI: `lisp/ui/romacs-key-hint.el`, `lisp/ui/romacs-list.el`,
  `lisp/ui/romacs-sections.el`, `lisp/ui/romacs-grid.el`, `lisp/ui/romacs-truncate.el`,
  `lisp/ui/romacs-working.el`, `lisp/ui/romacs-search-floater.el`.
- In-buffer kit: `lisp/ui/romacs-ui.el` (rules, pills, chips, callouts),
  `lisp/ui/romacs-ui-faces.el` (its derived faces), `lisp/ui/romacs-ui-motion.el`
  (GPU marks, sweeps, beacons, flashes, badge), `lisp/ui/romacs-ui-showcase.el`.
- Reusable UI mechanisms only; never imports domain packages (`lisp/agents/`,
  `lisp/packages/gnosis/`, `lisp/mail/`, `lisp/browser/`).

## Contracts

- Workspace buffers stay pure read-only views; transient prompts, menus, and
  inputs live in child-frame layers and never split or resize root windows.
- `7+1` floating surfaces: 7 non-focusing menu kinds and 1 focusable `input`,
  all tagged `romacs-popup-kind`, share `romacs-floater-hide-frame`, logical
  focus and `romacs-layer-workspace-window`.
- Theme face roles only (zero raw hex), live key hints; derived faces update on
  `romacs-chrome-faces-functions` and floor contrast against their own realized
  background (`romacs-color-legible`, `romacs-theme-roles-floors`).
- Rules are `(space ... :rule STYLE)` stretches in a foreground-only face;
  animated kinds anchor on a real character the kit inserted, never a stretch.
- `romacs-layer-glass` nil falls back to a 1px child frame (single-line
  `romacs-input`: `read-string`); `--batch` skips frames.

## Tests

- Focused ERT: `make check-romacs-input`, `make check-romacs-popup`,
  `make check-romacs-key-hint`, `make check-romacs-list`, `make check-romacs-sections`,
  `make check-romacs-ui`, `make check-romacs-ui-motion`.
- Look: `romacs-ui-showcase` in `tools/romacs-headless` across themes.

## Traps

- `lisp/ui/romacs-popup.el` (over 800 lines) and `lisp/ui/romacs-layer.el`
  (at it) must not grow; new floater mechanism goes in `lisp/ui/romacs-floater.el`.
- Window-anchored layers derive frame, metrics and clamp rect from the anchor
  window's root frame, decide focus by `romacs-floater-focused-frame`, and hide
  their frame regardless of selection.
- Fringeless layers reserve a trailing column (`romacs-layer-display-table`);
  keep window-tracking hooks while any session needs tracking (visible input,
  visible or pending pill), removing them only when none remain.
- The display's kind parser takes face symbols and natural epochs, at exact arity.

## Decisions

- One floating input (`romacs-input`) replaces per-package child frames.

;;; romacs-faces.el --- The faces of Romacs's chrome  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The faces the panes, layers, toasts, the landing and the completion
;; panel are drawn in.  None carries a colour of its own: a theme sets
;; them (lisp/ui/romacs-theme.el), and without one they inherit standard
;; faces or are derived from them (romacs-chrome.el
;; `romacs-chrome-derived-faces').

;;; Code:

(defgroup romacs-faces nil
  "The faces of Romacs's chrome."
  :group 'faces)

(defface romacs-layer-glow '((t))
  "The colour a raised layer glows in, the theme's accent: the focus edge,
a layer's glow, completion matches.")

(defface romacs-pane-header-mark '((t))
  "Romacs's R in a pane header: the mark's red where it shows on the
frame's background (`romacs-chrome-derived-faces'), else the default
foreground.")

(defface romacs-pane-focus '((t :inherit romacs-layer-glow))
  "The selected pane's edge: its foreground.")

(defface romacs-pane-border '((t))
  "The hairline round every other pane: its foreground.")

;; The pane headers' grounds and hairline, which
;; lisp/ui/romacs-pane-header.el derives with their text faces.
(defface romacs-pane-header-rule '((t :inherit romacs-pane-border))
  "The hairline across a `pill' pane header's room, and along a `strip'
one's bottom edge: its foreground.")

(defface romacs-pane-header-strip '((t :inherit mode-line-active))
  "The focused pane's header in the `strip' style.")

(defface romacs-pane-header-strip-inactive '((t :inherit mode-line-inactive))
  "Another pane's header in the `strip' style.")

(defface romacs-layer-glass '((t))
  "A glass layer's background.")

(defface romacs-layer-toast '((t :inherit romacs-layer-glass))
  "A message toast's text and background.")

(defface romacs-layer-toast-error '((t :inherit error))
  "An error toast: its foreground is the toast's glow.")

(defface romacs-layer-selection '((t :inherit region))
  "The band a layer's selected row is drawn on.")

(defface romacs-landing-mark '((t :inherit romacs-layer-glow))
  "The landing's mark: its key light.")

(defface romacs-landing-word '((t :inherit default))
  "The landing's wordmark.")

(defface romacs-landing-tutorial '((t :inherit romacs-layer-glow :weight bold))
  "The landing's tutorial hint, the one a newcomer should see first: bold,
in the theme's accent.")

(defface romacs-complete-current '((t :extend t))
  "Face used to highlight the currently selected candidate.")

(defface romacs-complete-match '((t :inherit romacs-layer-glow))
  "Face of the characters a completion style matched in a candidate,
in place of the style's own (`romacs-fzf-match', `completions-common-part',
orderless's).")

(defface romacs-complete-prompt '((t :inherit shadow))
  "Face of a completing prompt's label and count in the panel: the input
is what the panel shows first.")

(provide 'romacs-faces)
;;; romacs-faces.el ends here

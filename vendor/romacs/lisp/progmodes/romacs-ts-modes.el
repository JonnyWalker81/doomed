;;; romacs-ts-modes.el --- Tree-sitter modes for the shipped grammars  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; For each language whose grammar Romacs ships
;; (crates/romacs-grammars/sources.json), its tree-sitter mode is the
;; mode: a file that names the regex mode, through `auto-mode-alist',
;; `interpreter-mode-alist' or a mode line, opens in the ts mode, through
;; `major-mode-remap-defaults', which a user's `major-mode-remap-alist'
;; still overrides.  The regex mode's hook runs too, after the ts mode's,
;; so an init or a package that hooks `c-mode' or `python-mode' keeps
;; working.  The cookies run at startup (romacs-bundled-autoloads.el);
;; --batch keeps GNU's modes.  ledger/divergences VM2-TS-DEFAULT.

;;; Code:

;;;###autoload
(defconst romacs-ts-modes
  '((c-mode . c-ts-mode) (c++-mode . c++-ts-mode) (c-or-c++-mode . c-or-c++-ts-mode)
    (java-mode . java-ts-mode) (python-mode . python-ts-mode)
    (js-mode . js-ts-mode) (javascript-mode . js-ts-mode) (js-json-mode . json-ts-mode)
    (sh-mode . bash-ts-mode) (css-mode . css-ts-mode) (mhtml-mode . mhtml-ts-mode)
    (conf-toml-mode . toml-ts-mode))
  "Each regex mode Romacs ships, and the tree-sitter mode that replaces it.
Go, Rust, YAML, TypeScript and Kotlin have no regex mode here: their
tree-sitter modes are in `auto-mode-alist' already.")

;;;###autoload
(defun romacs-ts-modes-run-legacy-hooks ()
  "Run the hooks of the regex modes the current major mode replaces."
  (pcase-dolist (`(,legacy . ,mode) romacs-ts-modes)
    ;; An alias of another regex mode (`javascript-mode') has that
    ;; mode's hook; a deleted mode is an alias of its ts mode.
    (let ((def (symbol-function legacy)))
      (when (and (eq mode major-mode) (or (eq def mode) (not (and def (symbolp def)))))
        (run-hooks (intern (format "%s-hook" legacy)))))))

;;;###autoload
(pcase-dolist (`(,legacy . ,mode) romacs-ts-modes)
  (add-to-list 'major-mode-remap-defaults (cons legacy mode))
  (add-hook (intern (format "%s-hook" mode)) #'romacs-ts-modes-run-legacy-hooks 90))

(provide 'romacs-ts-modes)
;;; romacs-ts-modes.el ends here

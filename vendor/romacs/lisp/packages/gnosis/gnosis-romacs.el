;;; gnosis-romacs.el --- Gnosis's review look under Romacs -*- lexical-binding: t; -*-

;; Copyright (C) 2026 Free Software Foundation, Inc.
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; What a review draws only under Romacs, in its in-buffer UI kit
;; (lisp/ui/romacs-ui.el): gnosis.el requires it there, and nowhere else,
;; so GNU Emacs keeps the classic review text.

;;; Code:

(require 'romacs-ui)

(defface gnosis-face-parathema-label '((t :inherit romacs-ui-kv-label :weight semibold))
  "The label of a review's explanation (parathema): the kit's muted label,
semibold, apart from the explanation's own text.")

(defun gnosis-romacs-parathema ()
  "What a review's explanation starts under, after the current buffer's
text: one blank line, then `── Parathema ─────' to the right edge in the
separator's colour; right under a separator, the label alone on a line.
Laid out apart from the centred text."
  (let* ((end (point-max))
         (label (propertize "Parathema" 'face 'gnosis-face-parathema-label))
         (text (if (eq (get-text-property (max (point-min) (1- end)) 'face) 'gnosis-face-separator)
                   (concat "\n" label)
                 (concat (if (eq (char-before end) ?\n) "\n" "\n\n")
                         (romacs-ui-rule :label label :face 'gnosis-face-separator)))))
    (propertize text 'gnosis-display-layout 'independent)))

(provide 'gnosis-romacs)
;;; gnosis-romacs.el ends here

;;; romacs-browser-eww.el --- EWW's entry points, opening the Romacs browser  -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; The Romacs browser replaces EWW (ledger/divergences/LISP-BROWSER-EWW.md).
;; Code and keys that call EWW's entry points open the browser instead:
;; `eww', `eww-open-file', `eww-browse', `eww-browse-url' and
;; `eww-search-words', and
;; GNU's `browse-web', once an alias of `eww'.
;; `eww-mode' and the rest of EWW are gone, and so is the `eww' feature.

;;; Code:

(require 'romacs-browser-mode)

(declare-function browse-url-file-url "browse-url" (file))

;;;###autoload
(defun eww (url &optional new-buffer _buffer)
  "Open URL in the Romacs browser: in this browser buffer's page, else
(or with NEW-BUFFER) in a new browser buffer.  URL may be a URL, a host
or words to search, as at the browser's prompt.  The legacy BUFFER
argument is accepted for compatibility and ignored.  With no CEF runtime
in `romacs-browser-cef-path', fall back to
`browse-url-secondary-browser-function'."
  (interactive (list (romacs-browser-read-url "Open: ") current-prefix-arg))
  (let ((resolved (romacs-browser-url-from-input url)))
    (if (and (not new-buffer) (derived-mode-p 'romacs-browser-mode) romacs-browser-page)
        (romacs-browser-open-url resolved nil)
      (romacs-browser-browse-url resolved))))
(make-obsolete 'eww 'romacs-browser "0.0.23")

;;;###autoload
(defun eww-open-file (file &optional new-buffer)
  "Open FILE in the Romacs browser, by its file:// URL: in this browser
buffer's page, else (or with NEW-BUFFER) in a new browser buffer.  With no
CEF runtime in `romacs-browser-cef-path', fall back to
`browse-url-secondary-browser-function'."
  (interactive "fFile: \nP")
  (require 'browse-url)
  (let ((url (browse-url-file-url (expand-file-name file))))
    (if (and (not new-buffer) (derived-mode-p 'romacs-browser-mode) romacs-browser-page)
        (romacs-browser-open-url url nil)
      (romacs-browser-browse-url url))))
(make-obsolete 'eww-open-file 'browse-url-of-file "0.0.23")

;;;###autoload
(defun eww-browse ()
  "Open the next command-line argument's URL in the browser:
`emacs -f eww-browse URL'.  Signals an error when no argument is left."
  (interactive)
  (if command-line-args-left
      (romacs-browser-browse-url (romacs-browser-url-from-input (pop command-line-args-left)))
    (error "No URL given")))
(make-obsolete 'eww-browse 'romacs-browser "0.0.23")

;;;###autoload
(defalias 'browse-web #'eww)

;;;###autoload
(define-obsolete-function-alias 'eww-browse-url #'romacs-browser-browse-url "0.0.23")

;;;###autoload
(define-obsolete-function-alias 'eww-search-words #'romacs-browser-search-words "0.0.23")

(provide 'romacs-browser-eww)

;;; romacs-browser-eww.el ends here

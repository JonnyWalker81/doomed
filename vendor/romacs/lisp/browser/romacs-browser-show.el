;;; romacs-browser-show.el --- Show a page that had no browser buffer  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; A page can live in a buffer of no browser mode, out of sight, as an
;; agent's page does (lisp/agents/romacs-agent-browser.el).  Showing it
;; makes that buffer a browser buffer like any other.

;;; Code:

(require 'romacs-browser-mode)

(defun romacs-browser-show-page-in-buffer (buffer)
  "Make BUFFER, which owns a page out of sight, a browser buffer named
for the web, and show it beside the selected window without selecting
it."
  (with-current-buffer buffer
    (unless (derived-mode-p 'romacs-browser-mode)
      (let ((page romacs-browser-page))
        (rename-buffer (generate-new-buffer-name "*web*"))
        (romacs-browser-mode)
        (romacs-browser-view-attach page)
        (romacs-browser--on-own-event 'state (romacs-browser-page-state page)))))
  (unless (get-buffer-window buffer 'visible)
    (save-selected-window
      (display-buffer buffer '((display-buffer-reuse-window display-buffer-use-some-window display-buffer-pop-up-window)
                               (inhibit-same-window . t)))))
  (romacs-browser--sync-views))

(provide 'romacs-browser-show)
;;; romacs-browser-show.el ends here

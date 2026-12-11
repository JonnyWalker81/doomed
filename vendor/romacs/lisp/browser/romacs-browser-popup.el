;;; romacs-browser-popup.el --- Pages a page opens, in their own buffers  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; A page that opens another (`window.open', a link with
;; `target="_blank"') gets it as a real page linked to it, so an OAuth
;; login's `window.opener.postMessage' reaches it.  The new page arrives
;; as its opener's `popup' event and gets a browser buffer of its own,
;; shown as `romacs-browser-popup-action' says for where the page wants
;; to be: a login popup in another window, a new tab in the selected one,
;; a background tab nowhere until visited.  It paints once a window shows
;; its buffer.
;;
;; Such a page that closes itself (`window.close()', as a login popup
;; does once done) leaves its buffer as `romacs-browser-popup-close-action'
;; says: by default the buffer goes, and its window returns to what it
;; showed before, the opener most often.  A page closed otherwise (by the
;; session, or one the session opened) leaves its buffer be.

;;; Code:

(require 'romacs-browser)
(require 'romacs-browser-view)

(declare-function romacs-browser-mode "romacs-browser-mode" ())
(declare-function romacs-browser--on-own-event "romacs-browser-mode" (type plist))
(declare-function romacs-browser-page-state "prims/browser.rs" (id))

(defvar-local romacs-browser-popup-p nil
  "Non-nil in the buffer of a page a page opened.")

(defcustom romacs-browser-popup-action
  '((popup . other-window)
    (foreground-tab . switch)
    (background-tab . background)
    (new-window . other-window))
  "How the buffer of a page a page opens is shown, by where the page
wants to be: `popup' (`window.open' with window features, such as a
login), `foreground-tab' (a `target=\"_blank\"' link),
`background-tab' (a middle click) or `new-window'.  Each is shown in
another window (`other-window'), in the selected window (`switch'), or
not at all (`background'); one not named here is `switch'."
  :type '(alist :key-type (choice (const popup) (const foreground-tab) (const background-tab) (const new-window))
                :value-type (choice (const :tag "In another window" other-window)
                                    (const :tag "In the selected window" switch)
                                    (const :tag "Not shown" background)))
  :group 'romacs-browser)

(defcustom romacs-browser-popup-close-action 'kill
  "What becomes of a browser buffer whose page closed itself
\(`window.close()'): `kill' kills it and `bury' buries it, each
window that showed it returning to what it showed before, or `keep'
keeps it, saying the page closed."
  :type '(choice (const :tag "Kill the buffer" kill)
                 (const :tag "Bury the buffer" bury)
                 (const :tag "Keep the buffer" keep))
  :group 'romacs-browser)

(defvar romacs-browser-popup-claim-functions nil
  "Functions called with (OPENER PLIST) for a page the page OPENER
opened, PLIST its `popup' event's, before it gets a buffer of its own:
the first that returns non-nil, the buffer it gave the page, has taken
it.")

(defun romacs-browser-popup--action (disposition)
  "How a page that wants to be shown as DISPOSITION is shown."
  (alist-get disposition romacs-browser-popup-action 'switch))

(defun romacs-browser-popup--show (buffer action)
  "Show BUFFER as ACTION, one of `romacs-browser-popup-action''s, says."
  (pcase action
    ('other-window (pop-to-buffer buffer t))
    ('background (message "Opened %s in the background" (buffer-name buffer)))
    (_ (pop-to-buffer-same-window buffer))))

(defun romacs-browser-popup-open (opener plist)
  "Give the page OPENER opened, PLIST's :popup-page, a browser buffer of
its own, shown as `romacs-browser-popup-action' says for PLIST's
:disposition, unless one of `romacs-browser-popup-claim-functions' took
it; the `popup' event's handler.  Returns the buffer, or nil when the
page is gone already (it closed in the same batch of events)."
  ;; The mode needs this file: it loads here, not at its top.
  (require 'romacs-browser-mode)
  (or (run-hook-with-args-until-success 'romacs-browser-popup-claim-functions opener plist)
      (let* ((page (plist-get plist :popup-page))
             (state (ignore-errors (romacs-browser-page-state page)))
             (buffer (and state (generate-new-buffer "*web*"))))
        (when buffer
          (with-current-buffer buffer
            (romacs-browser-mode)
            (setq romacs-browser-popup-p t)
            (romacs-browser-view-attach page)
            ;; Its first states came before its buffer did.
            (romacs-browser--on-own-event 'state state))
          (romacs-browser-popup--show buffer (romacs-browser-popup--action (plist-get plist :disposition)))
          (romacs-browser--sync-views))
        buffer)))

(defun romacs-browser-popup-closed ()
  "Apply `romacs-browser-popup-close-action' to this buffer after its
popup page closed itself (its page and surface are already detached)."
  (let ((buffer (current-buffer)))
    (pcase romacs-browser-popup-close-action
      ('kill (dolist (window (get-buffer-window-list buffer nil t))
               (when (buffer-live-p buffer) (quit-restore-window window 'kill)))
             (when (buffer-live-p buffer) (kill-buffer buffer)))
      ('bury (dolist (window (get-buffer-window-list buffer nil t))
               (quit-restore-window window 'bury))
             (bury-buffer buffer)))))

(provide 'romacs-browser-popup)
;;; romacs-browser-popup.el ends here

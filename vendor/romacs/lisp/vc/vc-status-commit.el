;;; vc-status-commit.el --- Committing from a VC status buffer  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Commit composition and execution for `vc-status': commit, amend,
;; reword, extend, fixup and squash.  Writes the message beside the
;; staged change view and restores the window layout on completion.

;;; Code:

(require 'log-edit)
(require 'keymap-popup)
(require 'romacs-key-hint)
(require 'vc-change)

(declare-function vc-status--root "vc-status" ())
(declare-function vc-status--files "vc-status" (kind))
(declare-function vc-status-refresh "vc-status" ())
(defvar vc-status--data)

(defcustom vc-status-commit-unfold-limit 30
  "The most staged files the change beside a commit message shows unfolded."
  :type 'natnum
  :group 'vc-status)

(defvar-local vc-status--commit-status nil "The status buffer a message buffer commits for.")
(defvar-local vc-status--commit-keys nil "The `commit' keys a message buffer commits with.")
(defvar-local vc-status--commit-view nil "The staged change shown beside a message buffer.")
(defvar-local vc-status--commit-windows nil "The window layout before committing.")

(defun vc-status--output (text)
  "Show TEXT, a failed operation's output, in a buffer of its own."
  (with-current-buffer (get-buffer-create "*vc-status output*")
    (let ((inhibit-read-only t)) (erase-buffer) (insert text "\n"))
    (special-mode)
    (display-buffer (current-buffer))))

(defun vc-status--drop-draft (message-buffer message)
  "Drop MESSAGE-BUFFER and its staged change unless its text changed."
  (when (and (buffer-live-p message-buffer)
             (equal (with-current-buffer message-buffer (save-restriction (widen) (buffer-string))) message))
    (let ((view (buffer-local-value 'vc-status--commit-view message-buffer))
          (windows (buffer-local-value 'vc-status--commit-windows message-buffer)))
      (if (and windows (frame-live-p (window-configuration-frame windows)))
          (progn (set-window-configuration windows)
                 (when (buffer-live-p view) (kill-buffer view))
                 (kill-buffer message-buffer))
        (when (buffer-live-p view) (quit-windows-on view t))
        (quit-windows-on message-buffer t)))))

(defun vc-status--committed (status message-buffer message error)
  "Finish a commit for STATUS of MESSAGE with ERROR or nil, then refresh."
  (if error
      (progn (vc-status--output error)
             (message "Not committed: %s" (car (split-string error "\n")))
             (when (buffer-live-p message-buffer) (pop-to-buffer message-buffer)))
    (message "Committed")
    (vc-status--drop-draft message-buffer message))
  (when (buffer-live-p status)
    (with-current-buffer status
      (setq vc-change--writing 'done vc-change--write-calls 0)
      (vc-status-refresh))))

(defun vc-status--run-commit (status message keys &optional message-buffer)
  "Commit for STATUS with MESSAGE and KEYS asynchronously."
  (with-current-buffer status
    (vc-change-write
     "committed"
     (lambda ()
       (message "Committing...")
       (apply #'vc-call-backend (vc-change-backend vc-change--change) 'commit (vc-status--root) message
              (vc-change-write-callback
               status (lambda (error) (vc-status--committed status message-buffer message error)))
              keys)))))

(defun vc-status--head-keys ()
  "The `commit' keys holding a commit to HEAD as shown."
  (list :head (plist-get vc-status--data :oid) :branch (plist-get vc-status--data :branch)))

(defun vc-status--message-done ()
  "Commit with the message buffer's text."
  (interactive nil log-edit-mode)
  (vc-status--run-commit vc-status--commit-status (buffer-string) vc-status--commit-keys (current-buffer)))

(defun vc-status--prefill (buffer revision)
  "Fill message BUFFER with REVISION's message when empty."
  (vc-call-backend (vc-change-backend vc-change--change) 'commit-message (vc-status--root) revision
                   (lambda (text _error)
                     (when (and text (buffer-live-p buffer))
                       (with-current-buffer buffer
                         (when (= (buffer-size) 0) (insert text) (goto-char (point-min))))))))

(defun vc-status--show-staged (root base)
  "Show the staged change of ROOT from BASE below the selected window."
  (save-selected-window
    (let* ((display-buffer-overriding-action '(display-buffer-below-selected))
           (view (vc-change-show root base :index "staged")))
      (with-current-buffer view
        (setq vc-change-unfold-limit vc-status-commit-unfold-limit)
        (unless (vc-change-busy-p) (vc-change-refresh)))
      view)))

(defun vc-status--message-hints ()
  "The commit message buffer's header line: how to commit or cancel."
  (romacs-key-hints-after " " '((log-edit-done . "commit") (log-edit-kill-buffer . "cancel")
                                (log-edit-show-diff . "staged change"))
                          'shadow))

(defun vc-status--compose (keys &optional prefill)
  "Compose a commit message for KEYS, prefilling from PREFILL when empty."
  (let* ((status (current-buffer))
         (root (vc-status--root))
         (base (plist-get vc-status--data :oid))
         (buffer (get-buffer-create (format "*commit message: %s*" (abbreviate-file-name (directory-file-name root)))))
         (windows (current-window-configuration)))
    (when (and prefill (= (buffer-size buffer) 0)) (vc-status--prefill buffer prefill))
    (log-edit #'vc-status--message-done nil nil buffer 'log-edit-mode)
    (with-current-buffer buffer
      (setq default-directory root
            header-line-format '(:eval (vc-status--message-hints))
            log-edit-diff-function (lambda () (vc-status--show-staged root base))
            vc-status--commit-status status vc-status--commit-keys keys
            vc-status--commit-windows (or vc-status--commit-windows windows)
            vc-status--commit-view (vc-status--show-staged root base)))
    (message "%s" (romacs-key-hint "Commit with \\[log-edit-done]"))))

(defun vc-status--require-staged ()
  "Refuse when nothing is staged."
  (unless (vc-status--files 'staged) (user-error "Nothing staged")))

(defun vc-status-commit ()
  "Commit what is staged, the message written in a buffer of its own."
  (interactive nil vc-status-mode)
  (vc-status--require-staged)
  (vc-status--compose nil))

(defun vc-status-amend ()
  "Rewrite the last commit with what is staged and an edited message."
  (interactive nil vc-status-mode)
  (vc-status--compose (append '(:amend t) (vc-status--head-keys)) "HEAD"))

(defun vc-status-reword ()
  "Rewrite only the last commit's message, nothing staged taken in."
  (interactive nil vc-status-mode)
  (vc-status--compose (append '(:reword t) (vc-status--head-keys)) "HEAD"))

(defun vc-status-extend ()
  "Add what is staged to the last commit, its message kept."
  (interactive nil vc-status-mode)
  (vc-status--require-staged)
  (vc-status--run-commit (current-buffer) nil (append '(:extend t) (vc-status--head-keys))))

(defun vc-status-fixup (revision)
  "Commit what is staged as a fixup of REVISION, to fold into it later."
  (interactive (progn (vc-status--require-staged)
                      (list (vc-change-read-revision "Fixup commit: " (vc-status--root))))
               vc-status-mode)
  (vc-status--fold-into :fixup revision))

(defun vc-status-squash (revision)
  "Commit what is staged as a squash into REVISION, to fold in later."
  (interactive (progn (vc-status--require-staged)
                      (list (vc-change-read-revision "Squash into commit: " (vc-status--root))))
               vc-status-mode)
  (vc-status--fold-into :squash revision))

(defun vc-status--fold-into (how revision)
  "Commit what is staged to fold into REVISION later, HOW `:fixup' or `:squash'."
  (let ((status (current-buffer)) (keys (vc-status--head-keys)))
    (vc-change-write
     "committed"
     (lambda ()
       (vc-call-backend (vc-change-backend vc-change--change) 'change-resolve (vc-status--root) (list revision)
                        (vc-change-write-callback
                         status
                         (lambda (ids error)
                           (when (buffer-live-p status)
                             (with-current-buffer status (setq vc-change--writing nil))
                             (cond (error (message "Not committed: %s" error))
                                   ((null (car ids)) (message "No revision %s" revision))
                                   (t (vc-status--run-commit status nil (append (list how (car ids)) keys))))))))))))

(keymap-popup-define vc-status-commit-map
  "Commit"
  :group "Commit"
  "c" ("Commit" vc-status-commit)
  :group "Edit the last commit"
  "a" ("Amend" vc-status-amend)
  "e" ("Extend" vc-status-extend)
  "w" ("Reword" vc-status-reword)
  :group "Fold into a commit later"
  "f" ("Fixup" vc-status-fixup)
  "s" ("Squash" vc-status-squash))

(provide 'vc-status-commit)
;;; vc-status-commit.el ends here

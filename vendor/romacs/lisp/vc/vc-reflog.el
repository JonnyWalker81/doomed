;;; vc-reflog.el --- Where HEAD or a branch has been  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `vc-reflog' lists the entries of HEAD's or a branch's reflog, newest
;; first: the commit it moved to, what moved it (a commit, a checkout, a
;; reset, a rebase...), its message and age.  An entry shows as its
;; commit's change; work lost to a reset or a rebase comes back from its
;; entry through the branch popup (a branch made there) or the reset
;; popup, which act on the entry at point.  The backend reads the whole
;; reflog in one call, `reflog'.

;;; Code:

(require 'cl-lib)
(require 'romacs-list-rows)
(require 'romacs-key-hint)
(require 'vc-change)
(require 'vc-ops)

(defface vc-reflog-action '((t :inherit font-lock-keyword-face))
  "What made a reflog entry: a commit, a checkout, a reset...")

(defvar-local vc-reflog--root nil "The worktree whose reflog the buffer lists.")
(defvar-local vc-reflog--ref nil "The ref whose reflog the buffer lists.")
(defvar-local vc-reflog--rows nil "The entries listed, as rows, newest first.")
(defvar-local vc-reflog--stop nil "What stops the backend's reading.")
(defvar-local vc-reflog--error nil "Why the reflog could not be read, or nil.")

(defun vc-reflog-row (entry now count)
  "ENTRY, one of COUNT reflog entries, as a list row read at NOW
\(seconds): [PLACE SHORT ACTION MESSAGE AGE ENTRY], PLACE its place from
the oldest, 1 the oldest, which newer entries leave alone; the full ids
MESSAGE names shortened."
  (vector (- count (plist-get entry :index)) (vc-change-short (plist-get entry :id)) (plist-get entry :action)
          (replace-regexp-in-string "\\_<[0-9a-f]\\{40,64\\}\\_>" #'vc-change-short (plist-get entry :message) t t)
          (vc-change-age (plist-get entry :time) now) entry))

(defconst vc-reflog--columns
  '(("Commit" 1 8 :face vc-change-id)
    ("Action" 2 18 :face vc-reflog-action)
    ("Message" 3 fill)
    ("Age" 4 4 :align right :face shadow))
  "The reflog's columns.")

;;;; Reading

(defun vc-reflog--came (buffer entries error)
  "ENTRIES of BUFFER's reflog came, or the ERROR reading them."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (let ((now (float-time)) (count (length entries)))
        (setq vc-reflog--stop nil vc-reflog--error error
              vc-reflog--rows (vconcat (mapcar (lambda (entry) (vc-reflog-row entry now count)) entries))))
      (romacs-list-rows-show (romacs-rows-sequence vc-reflog--rows) nil t))))

(defun vc-reflog-refresh ()
  "Read the reflog anew."
  (interactive nil vc-reflog-mode)
  (vc-change-cancel vc-reflog--stop)
  (let ((buffer (current-buffer)) (stop nil))
    (setq stop (vc-call-backend (vc-responsible-backend vc-reflog--root) 'reflog vc-reflog--root vc-reflog--ref
                                (lambda (entries error)
                                  (when (and (buffer-live-p buffer) (eq stop (buffer-local-value 'vc-reflog--stop buffer)))
                                    (vc-reflog--came buffer entries error)))))
    (setq vc-reflog--stop stop)))

(defun vc-reflog--empty ()
  "What the reflog shows with no entry: why, or that it is still read."
  (cond (vc-reflog--error (propertize (concat "  " vc-reflog--error) 'face 'error))
        (vc-reflog--stop (propertize "  Reading the reflog..." 'face 'shadow))
        (t (propertize "  No entries." 'face 'shadow))))

(defun vc-reflog--repository-changed (key)
  "An operation ended in the repository KEY names: read its reflogs anew."
  (dolist (buffer (buffer-list))
    (when (and (eq (buffer-local-value 'major-mode buffer) 'vc-reflog-mode)
               (equal (vc-ops-repository (buffer-local-value 'vc-reflog--root buffer)) key))
      (with-current-buffer buffer (vc-reflog-refresh)))))

(add-hook 'vc-ops-changed-functions #'vc-reflog--repository-changed)

;;;; What is at point

(defun vc-reflog--entry ()
  "The entry at point, or a `user-error'."
  (let ((row (plist-get (romacs-list-row) :cells)))
    (if (vectorp row) (aref row 5) (user-error "No entry on this line"))))

(defun vc-reflog--commit-at-point ()
  "The commit of the entry at point, or nil."
  (let ((row (plist-get (romacs-list-row) :cells)))
    (and (vectorp row) (plist-get (aref row 5) :id))))

(defun vc-reflog--shows-p (id)
  "Whether an entry listed moved to commit ID."
  (seq-some (lambda (row) (equal (plist-get (aref row 5) :id) id)) vc-reflog--rows))

;;;; Commands

(defun vc-reflog-show-commit ()
  "Show the change of the entry at point's commit from its parent."
  (interactive nil vc-reflog-mode)
  (let ((default-directory vc-reflog--root) (entry (vc-reflog--entry)))
    (vc-change-show-revision (plist-get entry :id)
                             (format "%s %s" (vc-change-short (plist-get entry :id)) (plist-get entry :message)))))

(defun vc-reflog-copy-id ()
  "Copy the full id of the entry at point's commit to the kill ring."
  (interactive nil vc-reflog-mode)
  (let ((id (plist-get (vc-reflog--entry) :id)))
    (kill-new id)
    (message "Copied %s" id)))

(defconst vc-reflog--hints
  '((vc-reflog-show-commit . "change") (vc-ops-branch-map-popup . "branch from here")
    (vc-ops-reset-map-popup . "reset here") (vc-reflog-copy-id . "copy id")
    (romacs-list-rows-filter . "filter") (vc-reflog-refresh . "refresh"))
  "The commands the header hints at.")

(defun vc-reflog--header ()
  "The header line: whose reflog, where, then hints in what is left."
  (let ((title (concat " " (propertize (format "Reflog of %s" (string-replace "%" "%%" (or vc-reflog--ref "")))
                                       'face 'vc-change-title)
                       (propertize (concat "  " (string-replace "%" "%%" (abbreviate-file-name (or vc-reflog--root ""))))
                                   'face 'shadow)
                       "   ")))
    (romacs-key-hints-after title vc-reflog--hints 'shadow)))

(defvar-keymap vc-reflog-mode-map
  :doc "Keys of a reflog."
  :parent romacs-list-rows-mode-map
  "RET" #'vc-reflog-show-commit
  "w" #'vc-reflog-copy-id
  "g" #'vc-reflog-refresh
  "b" #'vc-ops-branch-map-popup
  "X" #'vc-ops-reset-map-popup
  "A" #'vc-ops-cherry-pick-map-popup)

(define-derived-mode vc-reflog-mode romacs-list-rows-mode "Reflog"
  "The entries of a reflog, newest first.
\\{vc-reflog-mode-map}"
  :interactive nil
  (setq-local romacs-list-rows-columns vc-reflog--columns
              romacs-list-empty-function #'vc-reflog--empty
              header-line-format '((:eval (vc-reflog--header)))
              revert-buffer-function (lambda (&rest _) (vc-reflog-refresh))
              vc-ops-revision-function #'vc-reflog--commit-at-point
              vc-ops-shows-function #'vc-reflog--shows-p)
  (add-hook 'kill-buffer-hook (lambda () (vc-change-cancel vc-reflog--stop)) nil t))

;;;; Entry points

(defun vc-reflog-show (root ref)
  "Show REF's reflog in the worktree ROOT; return its buffer."
  (let* ((root (file-name-as-directory (expand-file-name root)))
         (buffer (get-buffer-create (format "*vc-reflog %s: %s*" (abbreviate-file-name (directory-file-name root)) ref))))
    (with-current-buffer buffer
      (unless (derived-mode-p 'vc-reflog-mode)
        (vc-reflog-mode)
        (setq default-directory root vc-reflog--root root vc-reflog--ref ref)
        (romacs-list-rows-show (romacs-rows-sequence []) nil))
      (vc-reflog-refresh))
    (pop-to-buffer buffer)
    buffer))

;;;###autoload
(defun vc-reflog ()
  "Show HEAD's reflog in the current worktree: where it has been."
  (interactive)
  (vc-reflog-show (vc-ops-root) "HEAD"))

;;;###autoload
(defun vc-reflog-branch (branch)
  "Show BRANCH's reflog: where it has pointed."
  (interactive (list (vc-ops-read-branch "Reflog of branch: ")))
  (vc-reflog-show (vc-ops-root) branch))

(provide 'vc-reflog)
;;; vc-reflog.el ends here

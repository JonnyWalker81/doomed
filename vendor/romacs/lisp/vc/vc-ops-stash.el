;;; vc-ops-stash.el --- Stashing changes away and back  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The stash popup: stash the changes (with the untracked files when the
;; popup's switch says so), only the staged ones, or all but the staged
;; ones; pop, apply, drop (after asking) or show a stash: the one at
;; point in a status buffer, else one read.  A stash is known by its id:
;; one stashed meanwhile moves the others' names, never what is acted on.

;;; Code:

(require 'vc-ops-core)

(keymap-popup-define vc-ops-stash-map
  "Stash"
  :group "Stash"
  "z" ("Stash changes" vc-ops-stash)
  "i" ("Stash the staged" vc-ops-stash-staged)
  "w" ("Stash the unstaged" vc-ops-stash-unstaged)
  "u" ("With untracked files" :switch vc-ops-stash-untracked)
  :group "Use a stash"
  "p" ("Pop" vc-ops-stash-pop)
  "a" ("Apply" vc-ops-stash-apply)
  "x" ("Drop" vc-ops-stash-drop)
  "v" ("Show" vc-ops-stash-show))

(defun vc-ops--read-message ()
  "A stash's message read, nil when left empty."
  (let ((text (string-trim (read-string "Stash message (empty: the default): "))))
    (unless (string-empty-p text) text)))

(defun vc-ops--stash (message keys)
  "Stash with MESSAGE and the backend's `ops-stash-push' KEYS."
  (vc-ops-act (vc-ops-root) "Stashing" "stashed" 'ops-stash-push (list message) keys))

(defun vc-ops-stash (message)
  "Stash the changes, staged and not, with MESSAGE (nil: the default);
the untracked files too when the popup's switch says so."
  (interactive (list (vc-ops--read-message)))
  (vc-ops--stash message (and vc-ops-stash-untracked '(:untracked t))))

(defun vc-ops-stash-staged (message)
  "Stash only the staged changes, with MESSAGE (nil: the default)."
  (interactive (list (vc-ops--read-message)))
  (vc-ops--stash message '(:staged t)))

(defun vc-ops-stash-unstaged (message)
  "Stash the changes, with MESSAGE (nil: the default), the staged ones
left in place too."
  (interactive (list (vc-ops--read-message)))
  (vc-ops--stash message (append '(:keep-index t) (and vc-ops-stash-untracked '(:untracked t)))))

(defun vc-ops--read-stash (prompt)
  "The stash at point, else one read with PROMPT, the newest by default:
a plist of its :name and :id."
  (or (vc-ops-at-point :stash vc-ops-stash-function)
      (let* ((stashes nil)
             (name (vc-ops-read prompt 'ops-stashes
                                (lambda (value) (mapcar (lambda (s) (plist-get s :name)) (setq stashes value)))
                                "stash@{0}")))
        (or (seq-find (lambda (s) (equal (plist-get s :name) name)) stashes)
            (user-error "No stash %s" name)))))

(defun vc-ops--use-stash (action stash doing done)
  "ACTION, `pop', `apply' or `drop', on STASH, a plist of :name and :id:
on the stash of that id, wherever it is now, refused once it is gone."
  (let ((root (vc-ops-root)) (name (plist-get stash :name)))
    (vc-ops-run
     root (format "%s %s" doing name) (format "%s %s" done name)
     (lambda (finish)
       (vc-ops-step
        finish root 'ops-stashes
        (vc-ops-then
         finish
         (lambda (stashes)
           (if-let* ((now (seq-find (lambda (s) (equal (plist-get s :id) (plist-get stash :id))) stashes)))
               (vc-ops-step finish root 'ops-stash action (plist-get now :name) finish)
             (funcall finish (format "%s is no longer stashed" name))))))))))

(defun vc-ops-stash-pop (stash)
  "Apply STASH and drop it once it applied."
  (interactive (list (vc-ops--read-stash "Pop stash: ")))
  (vc-ops--use-stash 'pop stash "Popping" "popped"))

(defun vc-ops-stash-apply (stash)
  "Apply STASH, keeping it."
  (interactive (list (vc-ops--read-stash "Apply stash: ")))
  (vc-ops--use-stash 'apply stash "Applying" "applied"))

(defun vc-ops-stash-drop (stash)
  "Drop STASH after asking."
  (interactive (let ((stash (vc-ops--read-stash "Drop stash: ")))
                 (unless (y-or-n-p (format "Drop %s (%s)? " (plist-get stash :name) (plist-get stash :subject)))
                   (user-error "Left alone"))
                 (list stash)))
  (vc-ops--use-stash 'drop stash "Dropping" "dropped"))

(defun vc-ops-stash-show (stash)
  "Show what STASH holds: its change from the commit it was made on."
  (interactive (list (vc-ops--read-stash "Show stash: ")))
  (vc-change-show-revision (plist-get stash :id)))

(provide 'vc-ops-stash)
;;; vc-ops-stash.el ends here

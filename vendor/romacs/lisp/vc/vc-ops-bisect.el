;;; vc-ops-bisect.el --- Finding the commit that broke something  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The bisect popup: start between a bad and a good revision, mark the
;; commit checked out good or bad or skip it, or run a command at each
;; commit until the first bad one is found (its output in a buffer of its
;; own, as it comes); show the log of the commits still to test, the
;; first bad commit once found, and end the bisect.  Each step runs
;; through `vc-ops-run' and says what the backend said: how much is left
;; to test, or which commit is the first bad one.  The status buffer's
;; banner shows the bisect's state, and log graphs mark its commits.
;;
;; The backend reads the state from files (`ops-bisect-state') and runs
;; the steps (`ops-bisect', `ops-bisect-run').

;;; Code:

(require 'vc-ops-core)

(declare-function vc-log-graph-show "vc-log-graph" (root scope &optional title))

(defun vc-ops-bisect-state (&optional root)
  "The bisect in progress in ROOT (default this worktree), a plist as the
backend's `ops-bisect-state' gives it, or nil when none is."
  (let ((root (or root (vc-ops-root))))
    (and (vc-find-backend-function (vc-ops-backend root) 'ops-bisect-state)
         (vc-ops-call root 'ops-bisect-state))))

(defun vc-ops-bisect-idle-p ()
  "Whether no bisect is in progress here."
  (not (ignore-errors (vc-ops-bisect-state))))

(defun vc-ops-bisecting-p ()
  "Whether a bisect is in progress here."
  (not (vc-ops-bisect-idle-p)))

(defun vc-ops--bisect-state-or-error ()
  "The bisect in progress here, or a `user-error'."
  (or (vc-ops-bisect-state) (user-error "No bisect is in progress here")))

(defun vc-ops--said (text)
  "The first line of TEXT, the backend's output, that says something."
  (seq-find (lambda (line) (not (string-blank-p line))) (split-string (or text "") "\n")))

(defun vc-ops--bisect-then (finish &optional prefix)
  "A bisect step's callback of (TEXT ERROR): ERROR goes to FINISH, else it
finishes and says PREFIX and what the backend said."
  (lambda (text error)
    (funcall finish error)
    (when-let* ((said (and (not error) (vc-ops--said text))))
      (message "%s%s" (or prefix "") said))))

(defun vc-ops--bisect (action args doing done)
  "Run bisect ACTION with ARGS as an operation (`vc-ops-run' with DOING
and DONE), then say what the backend said."
  (let ((root (vc-ops-root)))
    (vc-ops-run root doing done
                (lambda (finish) (vc-ops-step finish root 'ops-bisect action args (vc-ops--bisect-then finish)))
                t)))

(defun vc-ops--bisect-mark (action)
  "Mark HEAD, the commit checked out, by ACTION, `good', `bad' or `skip':
the commit HEAD is as this runs, named by its id, which the message says."
  (vc-ops--bisect-state-or-error)
  (let ((root (vc-ops-root)) (name (symbol-name action)))
    (vc-ops-run root (format "Marking HEAD %s" name) (format "marked HEAD %s" name)
                (lambda (finish)
                  (vc-ops-step finish root 'change-resolve '("HEAD")
                               (vc-ops-then finish
                                            (lambda (ids)
                                              (let ((id (or (car ids) (error "HEAD names no commit"))))
                                                (vc-ops-step finish root 'ops-bisect action (list id)
                                                             (vc-ops--bisect-then
                                                              finish (format "%s %s: " (vc-change-short id) name))))))))
                t)))

;;;; Commands

(defun vc-ops-bisect-start (bad good)
  "Start bisecting between BAD, a revision with the fault, and GOOD, one
without it; the commit between is checked out to test."
  (interactive (let* ((default (or (vc-ops-revision-at-point) "HEAD"))
                      (bad (vc-ops-read (format-prompt "Bad revision" (vc-change-short default)) 'change-revisions
                                        #'identity default)))
                 (list bad (vc-ops-read (format "Good revision (before %s): " bad) 'change-revisions #'identity))))
  (when (string-empty-p good) (user-error "A good revision is needed"))
  (vc-ops--bisect 'start (list bad good) "Starting the bisect" "started the bisect"))

(defun vc-ops-bisect-good ()
  "Mark HEAD, the commit checked out, good: the fault came after it."
  (interactive)
  (vc-ops--bisect-mark 'good))

(defun vc-ops-bisect-bad ()
  "Mark HEAD, the commit checked out, bad: the fault is in it or before."
  (interactive)
  (vc-ops--bisect-mark 'bad))

(defun vc-ops-bisect-skip ()
  "Skip HEAD, the commit checked out: it cannot be tested."
  (interactive)
  (vc-ops--bisect-mark 'skip))

(defun vc-ops-bisect-reset ()
  "End the bisect: back to the branch it started from."
  (interactive)
  (vc-ops--bisect-state-or-error)
  (vc-ops--bisect 'reset nil "Ending the bisect" "ended the bisect"))

(defun vc-ops--bisect-output (root command)
  "A buffer of its own for the output of COMMAND bisecting ROOT, emptied."
  (with-current-buffer (get-buffer-create (format "*vc-bisect: %s*" (abbreviate-file-name (directory-file-name root))))
    (let ((inhibit-read-only t))
      (erase-buffer)
      (insert (propertize (format "Bisecting with: %s" command) 'face 'bold) "\n\n"))
    (setq default-directory root)
    (special-mode)
    (current-buffer)))

(defun vc-ops--bisect-insert (buffer text)
  "Add TEXT to BUFFER's end; windows at the end follow it."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (let ((inhibit-read-only t)
            (following (seq-filter (lambda (w) (= (window-point w) (point-max))) (get-buffer-window-list buffer nil t))))
        (save-excursion (goto-char (point-max)) (insert text))
        (dolist (window following) (set-window-point window (point-max)))))))

(defun vc-ops--bisect-found (buffer)
  "The line of BUFFER's output naming the first bad commit, or nil."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (save-excursion
        (goto-char (point-max))
        (and (re-search-backward "^[0-9a-f]+ is the first '?[a-z]+'? commit$" nil t) (match-string 0))))))

(defun vc-ops-bisect-run (command)
  "Bisect by running shell COMMAND at each commit: exit status 0 is good,
125 skip, any other bad.  Its output shows as it comes, in a buffer of
its own; the popup's stop ends it."
  (interactive (progn (vc-ops--bisect-state-or-error)
                      (list (read-shell-command "Run at each commit (0 good, 125 skip, else bad): "))))
  (let* ((root (vc-ops-root))
         (buffer (vc-ops--bisect-output root command)))
    (display-buffer buffer)
    (vc-ops-run root (format "Bisecting with %s" command) "bisected"
                (lambda (finish)
                  (vc-ops-step finish root 'ops-bisect-run command
                               (lambda (text) (vc-ops--bisect-insert buffer text))
                               (lambda (error)
                                 (funcall finish (and error (format "%s says why" (buffer-name buffer))))
                                 (when-let* ((found (and (not error) (vc-ops--bisect-found buffer))))
                                   (message "%s" found))))))))

(defun vc-ops-bisect-log ()
  "Show the log of the commits still to test: the bad one's history
without the good ones'."
  (interactive)
  (let* ((state (vc-ops--bisect-state-or-error))
         (bad (or (car (plist-get state :bad)) (user-error "No commit is marked bad yet"))))
    (vc-log-graph-show (vc-ops-root) (list :revisions (list bad) :exclude (mapcar #'car (plist-get state :good)))
                       "bisect")))

(defun vc-ops-bisect-show-first-bad ()
  "Show the first bad commit's change, once the bisect found it."
  (interactive)
  (let ((found (plist-get (vc-ops--bisect-state-or-error) :first-bad)))
    (vc-change-show-revision (or (car found) (user-error "The first bad commit is not found yet")))))

(defun vc-ops--bisect-unfound-p ()
  "Whether no bisect here has found its first bad commit yet."
  (not (plist-get (ignore-errors (vc-ops-bisect-state)) :first-bad)))

(keymap-popup-define vc-ops-bisect-map
  "Bisect"
  :group ("Start" :inapt-if #'vc-ops-bisecting-p)
  "B" ("Start: a bad and a good revision" vc-ops-bisect-start)
  :group ("HEAD, the commit checked out" :inapt-if #'vc-ops-bisect-idle-p)
  "g" ("Good" vc-ops-bisect-good)
  "b" ("Bad" vc-ops-bisect-bad)
  "s" ("Skip" vc-ops-bisect-skip)
  "!" ("Run a command at each" vc-ops-bisect-run)
  :group ("Bisecting" :inapt-if #'vc-ops-bisect-idle-p)
  "l" ("Log of the commits left" vc-ops-bisect-log)
  "v" ("Show the first bad commit" vc-ops-bisect-show-first-bad :inapt-if #'vc-ops--bisect-unfound-p)
  "r" ("Reset: end it" vc-ops-bisect-reset)
  "k" ("Stop it" vc-ops-cancel))

(provide 'vc-ops-bisect)
;;; vc-ops-bisect.el ends here

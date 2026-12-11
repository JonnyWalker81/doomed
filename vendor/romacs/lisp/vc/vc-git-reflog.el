;;; vc-git-reflog.el --- Git backend of vc-reflog  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The backend of vc-reflog.el: one `git log --walk-reflogs' read whole.

;;; Code:

(require 'cl-lib)
(require 'vc-git)

(defun vc-git-reflog-parse (text)
  "TEXT, `git log --walk-reflogs --date=unix' lines of ID NUL SELECTOR NUL
SUBJECT, as (:id :index :time :action :message) plists, newest first:
INDEX the entry's place, 0 the newest; TIME when it was made; ACTION
what made it (\"commit\", \"checkout\", \"reset\"...), MESSAGE the rest."
  (let ((index -1))
    (mapcar (lambda (line)
              (pcase-let* ((`(,id ,selector . ,subject) (split-string line "\0"))
                           (subject (string-join subject "\0"))
                           (cut (string-search ": " subject)))
                (list :id id :index (cl-incf index)
                      :time (and (string-match "@{\\([0-9]+\\)}\\'" selector)
                                 (string-to-number (match-string 1 selector)))
                      :action (if cut (substring subject 0 cut) "")
                      :message (if cut (substring subject (+ cut 2)) subject))))
            (split-string text "\n" t))))

(defun vc-git-reflog (root ref callback)
  "Start reading REF's reflog in ROOT (\"HEAD\", a branch); return a
stopper.  CALLBACK gets its entries (`vc-git-reflog-parse') and nil, or
nil and an error."
  (vc-git--async root (list "log" "--walk-reflogs" "--date=unix" "--no-show-signature"
                            "--format=%H%x00%gd%x00%gs" "--end-of-options" ref "--")
                 (vc-git--change-output callback #'vc-git-reflog-parse)))

(provide 'vc-git-reflog)
;;; vc-git-reflog.el ends here

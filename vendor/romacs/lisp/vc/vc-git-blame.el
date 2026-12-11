;;; vc-git-blame.el --- Git backend of vc-blame  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The backend of vc-blame.el.  One `git blame --incremental' streams an
;; entry per stretch of lines one commit gave, in the order git finds
;; them, not the lines' order; an entry is read once it came whole
;; (`vc-git-blame-parse').  A commit's author, time and summary come with
;; its first entry only: the commits seen are kept across the stream.

;;; Code:

(require 'cl-lib)
(require 'vc-git)

(defun vc-git--blame-path (text)
  "TEXT, a path as git blame writes it, unquoted."
  (if (string-prefix-p "\"" text) (car (read-from-string text)) text))

(defun vc-git--blame-entry (lines commits)
  "LINES, one whole --incremental entry, as a chunk plist (see
`vc-git-blame-parse'); COMMITS, a table of ids to (:author :time
:summary), learns the commit's first entry and gives later ones theirs."
  (pcase-let* ((`(,id ,orig ,line ,count) (split-string (car lines) " "))
               (info (gethash id commits)) (previous nil) (file nil))
    (dolist (field (cdr lines))
      (let* ((cut (string-search " " field))
             (key (if cut (substring field 0 cut) field))
             (value (if cut (substring field (1+ cut)) "")))
        (pcase key
          ("author" (setq info (plist-put info :author value)))
          ("author-time" (setq info (plist-put info :time (string-to-number value))))
          ("summary" (setq info (plist-put info :summary value)))
          ("previous" (let ((space (string-search " " value)))
                        (setq previous (cons (substring value 0 space) (vc-git--blame-path (substring value (1+ space)))))))
          ("filename" (setq file (vc-git--blame-path value))))))
    (puthash id info commits)
    (let ((committed (vc-git--change-oid id)))
      (list :id committed :line (string-to-number line) :count (string-to-number count)
            :orig-line (string-to-number orig) :file file
            :previous (car previous) :previous-file (cdr previous)
            :author (and committed (plist-get info :author)) :time (and committed (plist-get info :time))
            :summary (and committed (plist-get info :summary))))))

(defun vc-git-blame-parse (text commits)
  "TEXT, `git blame --incremental' output, as (CHUNKS . REST): a chunk
plist per whole entry in it, in order, and the text after the last one,
an entry still coming.  A chunk is (:id :line :count :orig-line :file
:previous :previous-file :author :time :summary): COUNT lines from LINE
\(from 1) came from commit ID (nil: not committed yet), as lines from
ORIG-LINE of FILE there; PREVIOUS is the commit before ID and
PREVIOUS-FILE the file's path in it, nil where the file begins.
COMMITS, a hash table of ids, is what earlier output said of them."
  (let ((lines (split-string text "\n")) (chunks nil) (entry nil))
    ;; The last of LINES is the text after the last newline: a line still coming.
    (while (cdr lines)
      (let ((line (pop lines)))
        (push line entry)
        (when (string-prefix-p "filename " line)
          (push (vc-git--blame-entry (nreverse entry) commits) chunks)
          (setq entry nil))))
    (cons (nreverse chunks) (mapconcat #'identity (nreverse (cons (car lines) entry)) "\n"))))

(cl-defun vc-git-blame (root file chunks done &key revision contents)
  "Start blaming FILE of ROOT, relative to it; return a stopper.
CHUNKS gets lists of chunks (`vc-git-blame-parse') as git finds them;
DONE gets nil once all came, or git's error.  FILE is as it is on disk,
at REVISION when given; or CONTENTS, a buffer, is its text (lines not
committed yet have no id)."
  (let ((rest "") (commits (make-hash-table :test #'equal)))
    (vc-git--async root (append '("blame" "--incremental") (and contents '("--contents" "-"))
                                (and revision (list revision)) (list "--" file))
                   (lambda (_out error) (funcall done error))
                   :input contents
                   :filter (lambda (_process text)
                             (pcase-let ((`(,found . ,left) (vc-git-blame-parse (concat rest text) commits)))
                               (setq rest left)
                               (when found (funcall chunks found)))))))

(provide 'vc-git-blame)
;;; vc-git-blame.el ends here

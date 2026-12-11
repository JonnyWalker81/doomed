;;; vc-change-marks.el --- Reviewed marks kept per repository  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; A change view's reviewed marks outlive it: each repository keeps them
;; in a file its backend names (`change-state-file'), a readable Lisp
;; plist.  :reviewed lists the marks, each (FILE . CONTENT), CONTENT the
;; file's object name, or for a file on disk its fingerprint: a file
;; changed since it was reviewed has another key, and shows unreviewed.
;; :changes lists the changes a review list's rows were opened as, each
;; (NAME ID KEY...), NAME the row's revision name, ID the commit the
;; change ended at and the KEYs its files': a row whose head is still ID
;; counts its reviewed files from them, without asking the backend.
;;
;; A file is read once, then again only when it changed on disk since;
;; it is written whole to a file beside it, renamed over it.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'vc)

(defvar vc-change-marks-changed-functions nil
  "Functions called with a marks file once it was written: views counting
from it draw again.")

(defvar vc-change-marks--cache (make-hash-table :test #'equal)
  "Marks files to (TIME . DATA): when each was read last and what it held.")

(defun vc-change-marks-file (backend root)
  "The file BACKEND keeps the marks of ROOT's repository in, from its
`change-state-file', or nil when it names none."
  (when-let* ((function (ignore-errors (vc-find-backend-function backend 'change-state-file))))
    (funcall function root)))

(defun vc-change-marks-empty ()
  "Marks with nothing marked and no change recorded."
  (list :reviewed (make-hash-table :test #'equal) :changes nil))

(defun vc-change-marks-parse (text)
  "The marks TEXT, a marks file's contents, holds; empty marks when it
holds none or is not readable."
  (let ((data (ignore-errors (car (read-from-string text))))
        (marks (vc-change-marks-empty)))
    (when (and (consp data) (plistp data))
      (dolist (key (plist-get data :reviewed))
        (when (consp key) (puthash key t (plist-get marks :reviewed))))
      (plist-put marks :changes (seq-filter #'consp (plist-get data :changes))))
    marks))

(defun vc-change-marks-print (marks)
  "MARKS as a marks file's text."
  (let ((print-length nil) (print-level nil) (print-escape-newlines t))
    (concat ";; Reviewed marks of a repository's change views  -*- mode: lisp-data -*-\n"
            (prin1-to-string (list :reviewed (hash-table-keys (plist-get marks :reviewed))
                                   :changes (plist-get marks :changes)))
            "\n")))

(defun vc-change-marks--time (file)
  "When FILE was last written, or nil when there is none."
  (file-attribute-modification-time (file-attributes file)))

(defun vc-change-marks-read (file)
  "The marks FILE holds, read anew only when it changed since it was last
read here; empty marks when it is missing or unreadable."
  (let ((time (vc-change-marks--time file))
        (cached (gethash file vc-change-marks--cache)))
    (if (and cached time (equal (car cached) time))
        (cdr cached)
      (let ((marks (if (and time (file-readable-p file))
                       (vc-change-marks-parse (with-temp-buffer
                                                (let ((coding-system-for-read 'utf-8-unix))
                                                  (insert-file-contents file))
                                                (buffer-string)))
                     (vc-change-marks-empty))))
        (puthash file (cons time marks) vc-change-marks--cache)
        marks))))

(defun vc-change-marks-write (file marks)
  "Write MARKS to FILE whole: to a file beside it first, then renamed over
it, so a reader never sees half of it."
  (make-directory (file-name-directory file) t)
  (let ((temp (make-temp-file (expand-file-name ".reviewed-" (file-name-directory file))))
        (coding-system-for-write 'utf-8-unix))
    (condition-case err
        (progn (write-region (vc-change-marks-print marks) nil temp nil 'silent)
               (rename-file temp file t))
      (error (ignore-errors (delete-file temp)) (signal (car err) (cdr err)))))
  (puthash file (cons (vc-change-marks--time file) marks) vc-change-marks--cache)
  (run-hook-with-args 'vc-change-marks-changed-functions file)
  marks)

(defun vc-change-marks-update (file function)
  "Call FUNCTION with FILE's marks as they are on disk now, to change them,
then write them; return them."
  (let ((marks (vc-change-marks-read file)))
    (funcall function marks)
    (vc-change-marks-write file marks)))

(defun vc-change-marks-set (marks key reviewed)
  "Mark KEY reviewed in MARKS, or with REVIEWED nil take the mark away."
  (if reviewed (puthash key t (plist-get marks :reviewed)) (remhash key (plist-get marks :reviewed))))

(defun vc-change-marks-record (marks name id keys)
  "Record in MARKS that the change of the row NAME, ending at commit ID,
has files KEYS, in place of what was recorded of NAME before."
  (plist-put marks :changes (cons (cons name (cons id keys))
                                  (seq-remove (lambda (c) (equal (car c) name)) (plist-get marks :changes)))))

(defun vc-change-marks-progress (marks name id)
  "(REVIEWED . TOTAL) of the change recorded for row NAME ending at ID, or
nil when none was, or it ended elsewhere."
  (when-let* ((change (assoc name (plist-get marks :changes)))
              ((equal (cadr change) id)))
    (let ((reviewed (plist-get marks :reviewed)))
      (cons (seq-count (lambda (key) (gethash key reviewed)) (cddr change))
            (length (cddr change))))))

(provide 'vc-change-marks)
;;; vc-change-marks.el ends here

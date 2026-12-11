;;; warm-restart-kept-out.el --- Buffers whose text never reaches a session image  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Which buffers neither a restart's session image (warm-restart.el) nor
;; an idle checkpoint (romacs-checkpoint-write.el) may write, their text
;; and their undo alike, whether modified or saved: a buffer its package
;; left out (`warm-restart-left-out'), plaintext EPA decrypted (a visit, an
;; `insert-file' or a revert of an encrypted file, with
;; `auto-encryption-mode' on or since turned off), an Org entry org-crypt
;; decrypted, and a file in a memory-only directory (romacs-ram-files.el).
;; Asking costs no file name handler a call: a remote file is never a
;; memory-only one.  ledger/divergences VM2-SESSION-IMAGE.

;;; Code:

(require 'romacs-ram-files)

(defvar epa-file-name-regexp)
(defvar epa-file--decrypted)
(defvar org-crypt--decrypted)

(defvar-local warm-restart-left-out nil
  "A reason string when this buffer never goes into a session image,
unsaved edits and all: a restart goes ahead without it, and the restored
session names it if its text was unsaved (romacs-ram-files.el).")

(defun warm-restart-kept-out--encrypted-p ()
  "Non-nil when EPA decrypted text into the current buffer, or it visits a
file named as an encrypted one, whether `auto-encryption-mode' is on."
  (or (bound-and-true-p epa-file--decrypted)
      (and buffer-file-name (boundp 'epa-file-name-regexp) (stringp epa-file-name-regexp)
           (string-match-p epa-file-name-regexp buffer-file-name))))

(defun warm-restart-kept-out--org-crypt-p ()
  "Non-nil when org-crypt decrypted an entry in the current buffer, or text
it decrypted is in it."
  (or (bound-and-true-p org-crypt--decrypted)
      (save-restriction (widen) (text-property-not-all (point-min) (point-max) 'org-crypt-key nil))))

(defun warm-restart-kept-out-reason ()
  "Why the current buffer's text and undo never go into a session image or
a checkpoint, or nil: its `warm-restart-left-out', decrypted text (EPA or
org-crypt), or a memory-only file (`romacs-ram-files-p')."
  (cond (warm-restart-left-out
         (if (stringp warm-restart-left-out) warm-restart-left-out "left out of session images"))
        ((warm-restart-kept-out--encrypted-p) "an encrypted file's text, kept out of session images")
        ((warm-restart-kept-out--org-crypt-p) "decrypted org-crypt text, kept out of session images")
        ((or (and buffer-file-name (romacs-ram-files-p buffer-file-name))
             (and buffer-file-truename (romacs-ram-files-p buffer-file-truename)))
         "a memory-only file, kept off the disk")))

(provide 'warm-restart-kept-out)
;;; warm-restart-kept-out.el ends here

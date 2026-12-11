;;; romacs-mode-buffers.el --- Switch among one kind of buffer -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; `C-x b' narrowed to the buffers of some major modes.
;; `romacs-mode-buffers' lists them most recently used first, the current
;; one last; `romacs-read-mode-buffer' reads one as `read-buffer' does
;; (category `buffer', so the completion UI draws each one's icon; in
;; that order; the first the default), each optionally annotated in one
;; column; `romacs-switch-to-mode-buffer' switches to it.  A mode's
;; switcher is one call:
;;
;;   (defun my-terminal-switch (&optional other-window)
;;     (interactive "P")
;;     (romacs-switch-to-mode-buffer "Terminal" 'romacs-term-mode
;;                                   :other-window other-window))

;;; Code:
(require 'cl-lib)
(require 'seq)

(defconst romacs-mode-buffers-column 30
  "The widest a candidate's name pushes the annotations' column: a longer
name's annotation follows it.")

(defun romacs-mode-buffers (modes &optional predicate current)
  "The live buffers whose major mode is or derives from MODES, a mode or a
list of modes, and that PREDICATE, a function of a buffer, accepts when
non-nil: most recently used first (`buffer-list'), CURRENT last.
Internal buffers, those whose names start with a space, are left out."
  (let ((modes (ensure-list modes)) (found nil))
    (dolist (buffer (buffer-list))
      (when (and (not (string-prefix-p " " (buffer-name buffer)))
                 (provided-mode-derived-p (buffer-local-value 'major-mode buffer) modes)
                 (or (null predicate) (funcall predicate buffer)))
        (push buffer found)))
    (setq found (nreverse found))
    (if (memq current found) (nconc (delq current found) (list current)) found)))

(defun romacs-mode-buffers--named (name named)
  "The buffer NAMED, an alist of names and buffers, has under NAME: its
own, else the only one whose name differs from NAME in case alone."
  (or (cdr (assoc name named))
      (let ((folded (seq-filter (lambda (entry) (string-equal-ignore-case name (car entry))) named)))
        (and (null (cdr folded)) (cdar folded)))))

(defun romacs-mode-buffers--annotator (named annotate)
  "An `annotation-function' over the names in NAMED, an alist of names and
buffers: what ANNOTATE, a function of a buffer, says of each one's buffer,
asked once, after two spaces and the padding that aligns every annotation
in one column (`romacs-mode-buffers-column' at most)."
  (let ((width (min romacs-mode-buffers-column
                    (apply #'max 0 (mapcar (lambda (entry) (string-width (car entry))) named))))
        (said (make-hash-table :test #'equal)))
    (lambda (name)
      (with-memoization (gethash name said)
        (let* ((buffer (cdr (assoc name named)))
               (text (and (buffer-live-p buffer) (funcall annotate buffer))))
          (if (or (null text) (string-empty-p text)) ""
            (concat (make-string (+ 2 (max 0 (- width (string-width name)))) ?\s) text)))))))

(defun romacs-read-mode-buffer (prompt modes &optional predicate annotate)
  "Read one of the buffers of MODES that PREDICATE accepts
\(`romacs-mode-buffers'), with PROMPT, a `format-prompt' string, as
`read-buffer' does: completion category `buffer', most recently used
first, the current buffer last, the first the default.  ANNOTATE, when
non-nil, is a function of a buffer returning its annotation.  Return the
buffer, or nil when there is none; signal a `user-error' when the one
read was killed while it was read."
  (when-let* ((buffers (romacs-mode-buffers modes predicate (current-buffer))))
    (let* ((named (mapcar (lambda (buffer) (cons (buffer-name buffer) buffer)) buffers))
           (default (caar named))
           (completion-ignore-case read-buffer-completion-ignore-case)
           (completion-extra-properties
            `(:category buffer :display-sort-function identity :cycle-sort-function identity
              ,@(and annotate
                     (list :annotation-function (romacs-mode-buffers--annotator named annotate)))))
           (name (completing-read (format-prompt prompt default) (mapcar #'car named)
                                  nil t nil 'buffer-name-history default))
           (buffer (romacs-mode-buffers--named name named)))
      (if (buffer-live-p buffer) buffer
        (user-error "No open buffer is named %s" name)))))

(cl-defun romacs-switch-to-mode-buffer (prompt modes &key predicate annotate other-window if-none)
  "Switch to one of the buffers of MODES that PREDICATE accepts, read with
PROMPT and annotated by ANNOTATE (`romacs-read-mode-buffer'): in the
selected window, whatever display actions say, or with OTHER-WINDOW in
another.  With none, call IF-NONE, a function of no arguments, and
return its value, or without it signal a `user-error'.  Return the
buffer switched to."
  (if-let* ((buffer (romacs-read-mode-buffer prompt modes predicate annotate)))
      (let ((switch-to-buffer-obey-display-actions nil))
        (if other-window
            (switch-to-buffer-other-window buffer)
          (switch-to-buffer buffer nil t)))
    (if if-none (funcall if-none)
      (user-error "No %s buffers are open" (mapconcat #'symbol-name (ensure-list modes) " or ")))))

(provide 'romacs-mode-buffers)
;;; romacs-mode-buffers.el ends here

;;; vc-change-syntax.el --- Lazy hunk fontification, word refinement and syntax highlighting  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Faces patch lines as they appear, refines hunks word by word and
;; colours their code with each file's major mode in small idle slices.
;; Shared by `vc-change-files-mode', `vc-status-mode' and
;; `vc-region-history-mode'.

;;; Code:

(require 'cl-lib)
(require 'diff-mode)
(require 'romacs-sections)

(defvar vc-change-syntax)
(defvar vc-change-refine)
(defvar vc-change--refined)
(defvar vc-change--refine-timer)
(defvar vc-change--refine-queue)

(declare-function vc-change-file-section "vc-change" (&optional section))

(defun vc-change--line-face (char)
  "The face of a patch line starting with CHAR."
  (pcase char (?+ 'diff-added) (?- 'diff-removed) (?\\ 'shadow) (_ 'diff-context)))

(defun vc-change-hunk-p (section)
  "Whether SECTION is a hunk."
  (and section (plist-get (romacs-section-data section) :hunk)))

(defun vc-change--fontify (start end)
  "Face the patch lines between START and END and queue their hunks' refining."
  (save-excursion
    (goto-char start)
    (forward-line 0)
    (with-silent-modifications
      (while (< (point) end)
        (let ((section (romacs-sections-at)))
          (when (and (vc-change-hunk-p section) (not (romacs-sections-heading-p section)))
            (put-text-property (point) (line-beginning-position 2) 'face (vc-change--line-face (char-after)))
            (vc-change--queue-refine section)))
        (forward-line 1)))))

(defun vc-change--queue-refine (hunk)
  "Refine HUNK word by word when Emacs is next idle, unless done or queued."
  (when (and (or vc-change-refine vc-change-syntax) (not (gethash hunk vc-change--refined)))
    (puthash hunk 'queued vc-change--refined)
    (push hunk vc-change--refine-queue)
    (vc-change--refine-later)))

(defun vc-change--refine-later ()
  "Refine the queued hunks when Emacs is next idle."
  (unless vc-change--refine-timer
    (setq vc-change--refine-timer (run-with-idle-timer 0.1 nil #'vc-change--refine (current-buffer)))))

(defvar vc-change--modes (make-hash-table :test #'equal)
  "File names to the major modes their names ask for.")

(defun vc-change--syntax-mode (file)
  "The major mode FILE's name asks for, found once."
  (with-memoization (gethash file vc-change--modes)
    (with-temp-buffer
      (let ((buffer-file-name file) (enable-local-variables nil))
        (delay-mode-hooks (set-auto-mode)))
      major-mode)))

(defconst vc-change--syntax-slice 100
  "Lines a hunk side is colored by at a time: what one idle step costs
stays small however long the hunk is.")

(defvar vc-change--syntax-buffers (make-hash-table :test #'eq)
  "Major modes to the hidden buffer each colors code in, its mode set once.")

(defun vc-change--syntax-buffer (mode)
  "The hidden buffer that colors code as MODE does."
  (let ((buffer (gethash mode vc-change--syntax-buffers)))
    (unless (buffer-live-p buffer)
      (setq buffer (generate-new-buffer (format " *vc-change %s*" mode) t))
      (with-current-buffer buffer
        (let ((enable-local-variables nil) (inhibit-message t) (message-log-max nil))
          (delay-mode-hooks (funcall mode))))
      (puthash mode buffer vc-change--syntax-buffers))
    buffer))

(defun vc-change--syntax-runs (mode texts)
  "The faces MODE colors TEXTS with, joined as lines: for each text, its
runs (FROM TO FACE), FROM and TO within the text."
  (with-current-buffer (vc-change--syntax-buffer mode)
    (let ((inhibit-read-only t) (inhibit-message t) (message-log-max nil))
      (erase-buffer)
      (insert (string-join texts "\n"))
      (font-lock-ensure))
    (goto-char (point-min))
    (mapcar (lambda (_)
              (let ((bol (point)) (eol (line-end-position)) (runs nil))
                (while (< (point) eol)
                  (let ((next (next-single-property-change (point) 'face nil eol)))
                    (when-let* ((face (get-text-property (point) 'face)))
                      (push (list (- (point) bol) (- next bol) face) runs))
                    (goto-char next)))
                (forward-line 1)
                (nreverse runs)))
            texts)))

(defun vc-change--side-slice (hunk marker)
  "From point, the next `vc-change--syntax-slice' lines of HUNK's side whose
lines start with MARKER (+ or -): each (POS TEXT OWN), POS where TEXT
starts, OWN whether the line is MARKER's.  Point ends after them."
  (let ((lines nil) (end (romacs-section-end hunk)))
    (while (and (< (point) end) (< (length lines) vc-change--syntax-slice))
      (when (memq (char-after) (list ?\s marker))
        (push (list (1+ (point)) (buffer-substring-no-properties (1+ (point)) (line-end-position))
                    (eq (char-after) marker))
              lines))
      (forward-line 1))
    (nreverse lines)))

(defun vc-change--syntax-step (job)
  "Color one slice of a hunk's code as its file's mode does, the colors
over the patch faces.  JOB is (syntax HUNK MARKER POS): the slice of the
side whose lines start with MARKER, from POS.  Return the job for the
rest of the hunk, or nil when it is done."
  (pcase-let ((`(syntax ,hunk ,marker ,pos) job))
    (when (and (romacs-sections-live-p hunk) (marker-buffer pos))
      (let ((mode (vc-change--syntax-mode (plist-get (romacs-section-data (vc-change-file-section hunk)) :file))))
        (unless (memq mode '(fundamental-mode nil))
          (goto-char pos)
          (let ((lines (vc-change--side-slice hunk marker)))
            (when (seq-some (lambda (line) (or (nth 2 line) (eq marker ?+))) lines)
              (with-silent-modifications
                (cl-loop for line in lines
                         for runs in (vc-change--syntax-runs mode (mapcar #'cadr lines))
                         when (or (nth 2 line) (eq marker ?+))
                         do (dolist (run runs)
                              (add-face-text-property (+ (car line) (car run)) (+ (car line) (cadr run))
                                                      (nth 2 run))))))
            (cond ((< (point) (romacs-section-end hunk))
                   (list 'syntax hunk marker (set-marker pos (point))))
                  ((eq marker ?+)
                   (list 'syntax hunk ?- (set-marker pos (romacs-section-body hunk))))
                  (t (set-marker pos nil) nil))))))))

(defun vc-change--refine-hunk (hunk)
  "Refine HUNK word by word, if it is still in its view; return the job
that colors its code, if any."
  (puthash hunk t vc-change--refined)
  (when (romacs-sections-live-p hunk)
    (let ((inhibit-read-only t))
      (when vc-change-refine
        (diff--refine-hunk (romacs-section-start hunk) (romacs-section-end hunk) t)))
    (when vc-change-syntax
      (list 'syntax hunk ?+ (copy-marker (romacs-section-body hunk))))))

(defun vc-change--refine (buffer)
  "Refine BUFFER's queued hunks and color their code, the last shown
first, a hunk or a slice of its code at a time, until a key is typed; the
rest wait for the next idle time."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (setq vc-change--refine-timer nil)
      (save-excursion
        (while (and vc-change--refine-queue (not (input-pending-p)))
          (let* ((item (pop vc-change--refine-queue))
                 (next (with-demoted-errors "vc-change refine: %S"
                         (if (eq (car-safe item) 'syntax)
                             (vc-change--syntax-step item)
                           (vc-change--refine-hunk item)))))
            (when next (push next vc-change--refine-queue)))))
      (when vc-change--refine-queue (vc-change--refine-later)))))

(provide 'vc-change-syntax)
;;; vc-change-syntax.el ends here

;;; romacs-term-compat.el --- `term' entry points opening `romacs-term'  -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Native `romacs-term' replaces GNU's `term.el' (ledger/divergences/LISP-TERM.md).
;; Code and keys calling `term' or `ansi-term' open `romacs-term' instead, and
;; internal callers running a command in a terminal use `romacs-term-run-command'.
;; `term-mode', `make-term', `serial-term' and the `term' feature are gone.

;;; Code:

(require 'romacs-term)

(declare-function split-string-shell-command "shell" (string))
(defvar explicit-shell-file-name)

(defun romacs-term--read-program ()
  "Prompt with shell completion and history for a program to launch."
  (read-shell-command
   "Run program: "
   (or (and (boundp 'explicit-shell-file-name) explicit-shell-file-name)
       (getenv "ESHELL")
       shell-file-name)))

(defun romacs-term--star-name (name)
  "Return NAME wrapped in asterisks unless it already begins and ends with one."
  (if (and (>= (length name) 2)
           (string-prefix-p "*" name)
           (string-suffix-p "*" name))
      name
    (format "*%s*" name)))

(defun romacs-term--command-script (program args)
  "Create a self-removing executable wrapper script running PROGRAM with ARGS.
The wrapper ignores any flags appended by the terminal helper (such as `-i')."
  (let ((file (make-temp-file "romacs-term-cmd-"))
        (ok nil))
    (unwind-protect
        (let ((cmd (mapconcat #'shell-quote-argument (cons program args) " ")))
          (with-temp-file file
            (insert "#!/bin/sh\nrm -f -- \"$0\"\nexec " cmd "\n"))
          (set-file-modes file #o700)
          (setq ok t)
          file)
      (unless ok
        (ignore-errors (delete-file file))))))

;;;###autoload
(defun romacs-term-create-command-buffer (name program args directory cols rows &optional focus)
  "Create a `romacs-term' buffer NAME running PROGRAM with ARGS in DIRECTORY.
Uses COLS by ROWS and displays the buffer only when FOCUS is non-nil.
Runs via a self-removing wrapper script so helper `-i' flags are ignored."
  (let* ((buf-name (generate-new-buffer-name name))
         (resolved (or (executable-find program) program))
         (script (romacs-term--command-script resolved args))
         (started nil))
    (unwind-protect
        (let ((buf (romacs-term-create-buffer buf-name script directory cols rows focus))
              (cleanup (lambda (&rest _) (ignore-errors (delete-file script)))))
          (with-current-buffer buf
            (add-hook 'kill-buffer-hook cleanup nil t)
            (add-hook 'romacs-term-attach-failed-functions cleanup nil t))
          (setq started t)
          buf)
      (unless started
        (ignore-errors (delete-file script))))))

;;;###autoload
(defun romacs-term-run-command (name program &rest args)
  "Open a new `romacs-term' buffer named NAME running PROGRAM with ARGS.
Runs in `default-directory' and returns the new terminal buffer."
  (romacs-term--ensure-keymaps)
  (let* ((buf-name (generate-new-buffer-name name))
         (directory (or (and (boundp 'default-directory) default-directory) "/"))
         (resolved (or (executable-find program) program))
         (script (romacs-term--command-script resolved args))
         (started nil))
    (unwind-protect
        (let ((buf (romacs-term--start buf-name script directory))
              (cleanup (lambda (&rest _) (ignore-errors (delete-file script)))))
          (with-current-buffer buf
            (add-hook 'kill-buffer-hook cleanup nil t)
            (add-hook 'romacs-term-attach-failed-functions cleanup nil t))
          (setq started t)
          buf)
      (unless started
        (ignore-errors (delete-file script))))))

;;;###autoload
(defun term (program)
  "Open a `romacs-term' buffer running command string PROGRAM."
  (interactive (list (romacs-term--read-program)))
  (let ((argv (and (stringp program) (split-string-shell-command program))))
    (if argv
        (apply #'romacs-term-run-command "*terminal*" (car argv) (cdr argv))
      (romacs-term))))
(make-obsolete 'term 'romacs-term "0.1.2")

;;;###autoload
(defun ansi-term (program &optional new-buffer-name)
  "Open a fresh `romacs-term' buffer running PROGRAM.
Optional NEW-BUFFER-NAME sets the buffer base name."
  (interactive (list (romacs-term--read-program)))
  (let ((argv (and (stringp program) (split-string-shell-command program)))
        (name (if (and (stringp new-buffer-name) (not (string-empty-p new-buffer-name)))
                  (romacs-term--star-name new-buffer-name)
                "*ansi-term*")))
    (if argv
        (apply #'romacs-term-run-command name (car argv) (cdr argv))
      (romacs-term nil '(4)))))
(make-obsolete 'ansi-term 'romacs-term "0.1.2")

(provide 'romacs-term-compat)

;;; romacs-term-compat.el ends here

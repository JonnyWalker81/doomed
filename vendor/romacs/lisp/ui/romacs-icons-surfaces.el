;;; romacs-icons-surfaces.el --- Icons beside files in dired and buffers in ibuffer  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Two of the places icons show in (`romacs-icons-surfaces'); completion's
;; are romacs-complete.el's (`romacs-icons-for-completion').
;;
;; Dired: a file line's icon is the `display' of the space before the
;; file's name, which `dired-hide-details-mode' leaves showing, so the
;; icon stands between the mark and the name with details hidden or not.
;; A jit-lock function puts it as lines show, so a directory of any size
;; costs only the lines a window shows.  A buffer with nerd-icons-dired's
;; mode on keeps that package's icons instead.
;;
;; Ibuffer: the `icon' column, which Romacs's default `ibuffer-formats'
;; shows before each buffer's name (romacs-defaults.el).

;;; Code:

(require 'romacs-icons)
(require 'ibuf-macs)

(defvar dired-re-dir)
(defvar dired-re-sym)
(declare-function dired-move-to-filename "dired" (&optional raise-error eol))
(declare-function dired-move-to-end-of-filename "dired" (&optional no-error))
(declare-function ibuffer-update "ibuffer" (arg &optional silent))

;;;; Dired

(defun romacs-icons-dired--p ()
  "Whether this dired buffer shows icons."
  (and (romacs-icons-p 'dired) (not (bound-and-true-p nerd-icons-dired-mode))))

(defun romacs-icons-dired--props (icon index)
  "The text-property list placing ICON in dired, cached by ICON in INDEX."
  (let ((cache (plist-get index :dired-props)))
    (or (gethash icon cache)
        (puthash icon (list 'display (concat " " icon " ") 'romacs-icons t) cache))))

(defun romacs-icons-dired--fontify (start end)
  "Show the icon of each file whose line is between START and END."
  (when (romacs-icons-dired--p)
    (let ((index (romacs-icons--index)))
      (save-excursion
        (goto-char start)
        (forward-line 0)
        (while (< (point) end)
          (let ((kind (cond ((looking-at-p dired-re-dir) 'dir)
                            ((looking-at-p dired-re-sym) 'sym))))
            (when-let* ((name (dired-move-to-filename))
                        (end-name (dired-move-to-end-of-filename t))
                        (file (buffer-substring-no-properties name end-name))
                        (icon (pcase kind
                                ('dir (romacs-icons--directory (file-name-nondirectory (directory-file-name file)) index))
                                ('sym (gethash 'symlink (plist-get index :kinds)))
                                (_ (romacs-icons--file-or-kind (file-name-nondirectory file) index)))))
              (add-text-properties (1- name) name (romacs-icons-dired--props icon index))))
          (forward-line 1))))))

(defun romacs-icons-dired--clear ()
  "Take this buffer's icons away."
  (with-silent-modifications
    (save-restriction
      (widen)
      (let ((at (point-min)))
        (while (setq at (text-property-any at (point-max) 'romacs-icons t))
          (remove-list-of-text-properties at (1+ at) '(display romacs-icons))
          (setq at (1+ at)))))))

(defun romacs-icons-dired--setup ()
  "Show icons in this dired buffer as its lines show, while they are wanted."
  (jit-lock-register #'romacs-icons-dired--fontify))

(defun romacs-icons-dired--refresh ()
  "Show or take away every dired buffer's icons, as they are wanted now."
  (dolist (buffer (buffer-list))
    (with-current-buffer buffer
      (when (derived-mode-p 'dired-mode)
        (romacs-icons-dired--clear)
        (when (romacs-icons-dired--p) (jit-lock-refontify))))))

(defun romacs-icons-dired--on-external ()
  "Step aside while `nerd-icons-dired-mode' is on, and come back when it stops."
  (romacs-icons-dired--clear)
  (when (romacs-icons-dired--p) (jit-lock-refontify)))

(add-hook 'dired-mode-hook #'romacs-icons-dired--setup)
(add-hook 'nerd-icons-dired-mode-hook #'romacs-icons-dired--on-external)
(add-hook 'romacs-icons-refresh-hook #'romacs-icons-dired--refresh)

;;;; Ibuffer

(define-ibuffer-column icon (:name " ")
  (or (and (romacs-icons-p 'ibuffer)
           (not (bound-and-true-p nerd-icons-ibuffer-mode))
           (romacs-icons-for-buffer))
      " "))

(defun romacs-icons-ibuffer--refresh ()
  "Show or take away every ibuffer buffer's icons, as they are wanted now."
  (dolist (buffer (buffer-list))
    (with-current-buffer buffer
      (when (derived-mode-p 'ibuffer-mode)
        (ibuffer-update nil t)))))

(add-hook 'romacs-icons-refresh-hook #'romacs-icons-ibuffer--refresh)

(provide 'romacs-icons-surfaces)
;;; romacs-icons-surfaces.el ends here

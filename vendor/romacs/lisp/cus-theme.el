;;; cus-theme.el --- describing themes  -*- lexical-binding: t -*-

;; Copyright (C) 2001-2026 Free Software Foundation, Inc.

;; Author: Alex Schroeder <alex@gnu.org>
;; Maintainer: emacs-devel@gnu.org
;; Keywords: help, faces
;; Package: emacs

;; This file is part of Romacs.

;; Romacs is free software: you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation, either version 3 of the License, or
;; (at your option) any later version.

;; Romacs is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
;; GNU General Public License for more details.

;; You should have received a copy of the GNU General Public License
;; along with Romacs.  If not, see <https://www.gnu.org/licenses/>.

;;; Commentary:

;; Describing themes.  The theme chooser and the theme editor are gone:
;; `load-theme' chooses, and a theme is a file written with `deftheme'
;; or `def-romacs-theme'.

;;; Code:

(require 'help-mode)

;;;###autoload
(defun describe-theme (theme)
  "Display a description of the Custom theme THEME (a symbol)."
  (interactive
   (list
    (intern (completing-read "Describe theme: "
                             (mapcar #'symbol-name
				     (custom-available-themes))))))
  (unless (custom-theme-name-valid-p theme)
    (error "Invalid theme name `%s'" theme))
  (help-setup-xref (list 'describe-theme theme)
		   (called-interactively-p 'interactive))
  (with-help-window (help-buffer)
    (with-current-buffer standard-output
      (describe-theme-1 theme))))

(defun describe-theme-from-file (theme &optional file short)
  "Describe THEME from its FILE without loading it.

If FILE is nil try to look in `custom-theme-load-path' for the
theme's file using the theme's name.
If SHORT is non-nil, show only the first line of thene's documentation."
    (let ((file (or file
                  (locate-file (concat (symbol-name theme) "-theme.el")
			       (custom-theme--load-path)
			       '("" "c")))))
      (with-temp-buffer
        (insert-file-contents file)
        (catch 'found
          (let (sexp)
            (while (setq sexp (let ((read-circle nil))
	                        (condition-case nil
		                    (read (current-buffer))
		                  (end-of-file nil))))
              (when (eq (car-safe sexp) 'deftheme)
	        (throw 'found (if short
                                  (car (split-string (nth 2 sexp) "\n"))
                                (nth 2 sexp))))))))))

(defun describe-theme-1 (theme)
  "Print where THEME is defined, whether it is enabled, and its documentation."
  (prin1 theme)
  (princ " is a custom theme")
  (let ((fn (locate-file (concat (symbol-name theme) "-theme.el")
			 (custom-theme--load-path)
			 '("" "c")))
	doc)
    (when fn
      (princ (substitute-command-keys " in `"))
      (help-insert-xref-button (file-name-nondirectory fn)
			       'help-theme-def fn)
      (princ (substitute-quotes "'")))
    (princ ".\n")
    (if (custom-theme-p theme)
	(progn
	  (if (custom-theme-enabled-p theme)
	      (princ "It is loaded and enabled.")
	    (princ "It is loaded but disabled."))
	  (setq doc (get theme 'theme-documentation)))
      (princ "It is not loaded.")
      ;; Attempt to grab the theme documentation from file.
      (when fn
	(setq doc (describe-theme-from-file theme fn))))
    (princ "\n\nDocumentation:\n")
    (princ (if (stringp doc)
	       (substitute-command-keys doc)
	     "No documentation available."))))

;;;###autoload
(defun customize-themes (&optional _buffer)
  "Choose a theme to load, as `load-theme' does."
  (interactive)
  (call-interactively #'load-theme))

;;;###autoload
(defun customize-create-theme (&optional _theme _buffer)
  "Say that the theme editor is gone, and how a theme is written."
  (interactive)
  (message "%s" (substitute-command-keys
                 "The theme editor is gone: write a theme file with `deftheme' or `def-romacs-theme'")))

(provide 'cus-theme)

;;; cus-theme.el ends here

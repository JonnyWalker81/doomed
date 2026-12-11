;;; documents-places.el --- Places in documents: registers, bookmarks, sessions  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Where in a document to go back to, however it was kept: a register, a
;; bookmark or a saved session.  Each holds a file, a page and how far
;; down it the window's top was, in points.  Its commands run in a
;; document's buffer and its handlers are what registers, bookmarks and
;; sessions call, so it is autoloaded rather than required.

;;; Code:

(require 'cl-lib)

(declare-function romacs-document--goto "prims/document.rs" (id page y center))
(declare-function register-read-with-preview "register" (prompt &optional pred))
(declare-function bookmark-get-filename "bookmark" (bookmark-name-or-record))
(declare-function bookmark-prop-get "bookmark" (bookmark-name-or-record prop))
(declare-function documents--title "documents" ())
(defvar documents--id)
(defvar documents--page)
(defvar documents--pages)
(defvar documents--top)
(defvar documents--pending)
(defvar desktop-buffer-mode-handlers)

;;;; Registers

(cl-defstruct (documents-register (:constructor documents--make-register))
  "A place in a document a register holds."
  file page top)

;;;###autoload
(defun documents-point-to-register (register)
  "Keep the place shown in REGISTER, for \\[jump-to-register]."
  (interactive (list (register-read-with-preview "Place to register: ")) documents-mode)
  (set-register register (documents--make-register :file buffer-file-name :page documents--page :top documents--top)))

(defun documents-visit-place (file page top)
  "Show FILE with PAGE's point TOP at the window's top."
  (switch-to-buffer (find-file-noselect file))
  (unless (derived-mode-p 'documents-mode) (user-error "%s is not viewed as a document" file))
  (if documents--pages
      (romacs-document--goto documents--id page (and top (> top 0) top) nil)
    (setq documents--pending (cons page (or top 0)))))

(with-eval-after-load 'register
  (cl-defmethod register-val-jump-to ((value documents-register) _arg)
    (documents-visit-place (documents-register-file value) (documents-register-page value)
                           (documents-register-top value)))
  (cl-defmethod register-val-describe ((value documents-register) _verbose)
    (princ (format "%s, page %d" (file-name-nondirectory (documents-register-file value))
                   (documents-register-page value)))))

;;;; Bookmarks

;;;###autoload
(defun documents-bookmark-record ()
  "A bookmark of the place shown."
  `(,(format "%s, p. %d" (documents--title) documents--page)
    (filename . ,buffer-file-name) (page . ,documents--page) (top . ,documents--top)
    (handler . documents-bookmark-jump)))

;;;###autoload
(defun documents-bookmark-jump (bookmark)
  "Show the place BOOKMARK holds."
  (documents-visit-place (bookmark-get-filename bookmark) (or (bookmark-prop-get bookmark 'page) 1)
                         (bookmark-prop-get bookmark 'top)))

;;;; Saved sessions

;;;###autoload
(defun documents-restore (file _name data)
  "The buffer of FILE, a document a saved session had at DATA's place."
  (let ((buffer (find-file-noselect file t)))
    (with-current-buffer buffer
      (when (derived-mode-p 'documents-mode)
        (setq documents--pending (cons (or (plist-get data :page) 1) (or (plist-get data :top) 0)))))
    buffer))

;;;###autoload
(with-eval-after-load 'desktop
  (add-to-list 'desktop-buffer-mode-handlers '(documents-mode . documents-restore)))

(provide 'documents-places)
;;; documents-places.el ends here

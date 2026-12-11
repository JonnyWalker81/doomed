;;; documents-search.el --- Finding text in a document  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Commands of `documents-mode' that find text: page by page from the one
;; shown, a few dozen pages between two looks at the keyboard, marking the
;; hits on the first page that has them.  They run in a document's buffer,
;; so they are autoloaded from documents.el's keys rather than required.

;;; Code:

(require 'cl-lib)

(declare-function documents--live "documents" ())
(declare-function documents-query "documents" (query))
(declare-function documents-mark "documents" (hits))
(defvar documents--page)
(defvar documents--pages)
(defvar documents--sought)
(defvar documents--seeking)

(defconst documents--search-step 64 "Pages a search reads between two looks at the keyboard.")

;;;###autoload
(defun documents-search (text)
  "Go to the next page with TEXT; empty searches again for the last."
  (interactive (list (read-string (format-prompt "Search" documents--sought))) documents-mode)
  (documents--search (if (string-empty-p text) (or documents--sought (user-error "Nothing to search for")) text) 1))

;;;###autoload
(defun documents-search-again ()
  "Go to the next page with the text last searched for."
  (interactive nil documents-mode)
  (documents--search (or documents--sought (user-error "Nothing to search for")) 1))

;;;###autoload
(defun documents-search-back ()
  "Go to the previous page with the text last searched for."
  (interactive nil documents-mode)
  (documents--search (or documents--sought (user-error "Nothing to search for")) -1))

(defun documents--search (text step)
  "Find TEXT from the page after the current one, STEP 1 or -1 pages at a time."
  (documents--live)
  (let ((again (equal text documents--sought)) (seeking (list text)))
    (setq documents--sought text documents--seeking seeking)
    (documents--seek (current-buffer) seeking text (+ documents--page (if again step 0)) step)))

(defun documents--seek (buffer seeking text page step)
  "Look for TEXT from PAGE in BUFFER while SEEKING is its search; then on."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (when (eq seeking documents--seeking)
        (let* ((first (if (> step 0) page (max 1 (- page documents--search-step -1))))
               (last (if (> step 0) (min documents--pages (+ page documents--search-step -1)) page))
               (hits (and (<= 1 first last documents--pages) (documents-query (list 'search first last text))))
               (hits (if (> step 0) hits (let ((on (car (last hits)))) (and on (cl-remove-if-not (lambda (h) (= (car h) (car on))) hits))))))
          (cond (hits (setq documents--seeking nil)
                      (documents-mark (cl-remove-if-not (lambda (h) (= (car h) (caar hits))) hits))
                      (message "%s: page %d" text (caar hits)))
                ((not (<= 1 first last documents--pages))
                 (setq documents--seeking nil)
                 (message "No more %s" text))
                (t (force-mode-line-update)
                   (run-with-timer 0 nil #'documents--seek buffer seeking text
                                   (if (> step 0) (1+ last) (1- first)) step))))))))

(provide 'documents-search)
;;; documents-search.el ends here

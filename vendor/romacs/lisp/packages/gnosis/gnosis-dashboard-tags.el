;;; gnosis-dashboard-tags.el --- Tags view of the Gnosis dashboard  -*- lexical-binding: t; -*-
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;; Copyright (C) 2023-2026  Free Software Foundation, Inc.

;; Author: Thanos Apollo <public@thanosapollo.org>
;; Keywords: extensions
;; URL: https://thanosapollo.org/projects/gnosis

;; This program is free software; you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation, either version 3 of the License, or
;; (at your option) any later version.

;; This program is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
;; GNU General Public License for more details.

;; You should have received a copy of the GNU General Public License
;; along with this program.  If not, see <https://www.gnu.org/licenses/>.

;;; Commentary:

;; Browse, rename, merge and delete thema tags.

;;; Code:

(require 'gnosis-dashboard-core)
(require 'gnosis-dashboard-themata)

(defun gnosis-dashboard-output-tag (tag)
  "Output TAG name and total themata."
  (let ((themata (gnosis-get-tag-themata tag)))
    `(,tag ,(number-to-string (length themata)))))

(defun gnosis-dashboard-rename-tag ()
  "Rename TAG to NEW-TAG."
  (interactive)
  (let* ((owner (gnosis-dashboard--command-owner))
         (current-line (line-number-at-pos))
         (tag (tabulated-list-get-id))
         (new-tag (replace-regexp-in-string
                   "-" "_" (read-string "New tag name: "))))
    (gnosis-dashboard--command-owner owner)
    (gnosis-tag-rename tag new-tag)
    (gnosis-dashboard-output-tags)
    (forward-line (- current-line 1))))

(defun gnosis-dashboard-bulk-rename-tags ()
  "Bulk-rename marked (or all displayed) tags via regex.
Prompts for a regex pattern and replacement string, previews
which tags will be renamed (and how many will merge), then
applies via `gnosis--tag-rename-batch'.
Keep marks on cancellation or mutation failure."
  (interactive)
  (let* ((owner (gnosis-dashboard--command-owner))
         (tags (or (copy-sequence gnosis-dashboard--selected-ids)
		   gnosis-dashboard-tags-current))
	 (pattern (gnosis-dashboard--pcre-to-emacs
		   (read-string "Rename pattern (regex): ")))
         (_ (gnosis-dashboard--command-owner owner))
	 (replacement (replace-regexp-in-string
		       "-" "_"
		       (read-string "Replacement: ")))
         (_ (gnosis-dashboard--command-owner owner))
	 (all-tags (mapcar #'car (gnosis-sqlite-select (gnosis--ensure-db)
						       "SELECT DISTINCT tag FROM thema_tag")))
	 (existing-ht (let ((ht (make-hash-table :test 'equal)))
			(dolist (t1 all-tags ht)
			  (puthash t1 t ht))))
	 pairs)
    (dolist (tag tags)
      (let ((new (replace-regexp-in-string pattern replacement tag)))
	(unless (string= tag new)
	  (push (cons tag new) pairs))))
    (unless pairs
      (user-error "No tags match the pattern"))
    (let ((merges (cl-count-if (lambda (p) (gethash (cdr p) existing-ht))
			       pairs)))
      (when (y-or-n-p (format "Rename %d tag(s)%s?"
			      (length pairs)
			      (if (> merges 0)
				  (format " (%d will merge into existing)" merges)
				"")))
	(gnosis-dashboard--command-owner owner)
	(gnosis--tag-rename-batch pairs)
	(setq gnosis-dashboard--selected-ids nil)
	(remove-overlays nil nil 'gnosis-mark t)
	(gnosis-dashboard-output-tags)))))

(defun gnosis-dashboard-merge-case-duplicates ()
  "Merge tags that differ only by case.
For each group of case-variants, the most-used tag is kept as
canonical; ties are broken alphabetically.  The rest are renamed
to the canonical form via `gnosis--tag-rename-batch'."
  (interactive)
  (let* ((owner (gnosis-dashboard--command-owner))
         (tag-counts (gnosis-sqlite-select (gnosis--ensure-db)
					   "SELECT tag, COUNT(*) FROM thema_tag GROUP BY tag"))
	 (groups (make-hash-table :test 'equal))
	 pairs)
    ;; Group tags by downcased form
    (dolist (row tag-counts)
      (let ((tag (car row))
	    (count (cadr row)))
	(push (cons tag count) (gethash (downcase tag) groups))))
    ;; Build rename pairs for groups with >1 variant
    (maphash (lambda (_key variants)
	       (when (> (length variants) 1)
		 ;; Sort: highest count first, then alphabetically for ties
		 (let* ((sorted (sort variants
				      (lambda (a b)
					(if (= (cdr a) (cdr b))
					    (string< (car a) (car b))
					  (> (cdr a) (cdr b))))))
			(canonical (caar sorted)))
		   (dolist (v (cdr sorted))
		     (push (cons (car v) canonical) pairs)))))
	     groups)
    (if (not pairs)
	(message "No case-duplicate tags found")
      (when (y-or-n-p (format "Merge %d tag(s) into %d canonical form(s)?"
			      (length pairs)
			      (length (seq-uniq (mapcar #'cdr pairs)))))
	(gnosis-dashboard--command-owner owner)
	(gnosis--tag-rename-batch pairs)
	(remove-overlays nil nil 'gnosis-mark t)
	(gnosis-dashboard-output-tags)))))

(defun gnosis-dashboard-delete-tag (&optional tag)
  "Delete TAG or marked tags from all themata.
Keep marks on cancellation or mutation failure."
  (interactive)
  (let ((owner (gnosis-dashboard--command-owner))
        (tags (or (copy-sequence gnosis-dashboard--selected-ids)
                  (list (or tag (tabulated-list-get-id))))))
    (when (y-or-n-p (format "Delete %d tag(s)?" (length tags)))
      (gnosis-dashboard--command-owner owner)
      (let ((db (gnosis--ensure-db)))
        (gnosis-sqlite-with-transaction db
          (gnosis-sqlite-execute-batch
           db "DELETE FROM thema_tag WHERE tag IN (%s)" tags)))
      (setq gnosis-dashboard--selected-ids nil)
      (remove-overlays nil nil 'gnosis-mark t)
      (setq gnosis-dashboard-tags-current
            (seq-difference gnosis-dashboard-tags-current tags #'equal))
      (setq tabulated-list-entries
            (cl-remove-if (lambda (entry) (member (car entry) tags))
                          tabulated-list-entries))
      (dolist (tag tags)
        (gnosis-dashboard-table-delete tag)))))

(defun gnosis-dashboard-suspend-tag (&optional tag)
  "Suspend themata of TAG or marked tags.
Keep marks on cancellation or mutation failure."
  (interactive)
  (let* ((owner (gnosis-dashboard--command-owner))
         (tags (or (copy-sequence gnosis-dashboard--selected-ids)
                   (list (or tag (tabulated-list-get-id)))))
         (themata (mapcar #'car
			  (gnosis-sqlite-select-batch (gnosis--ensure-db)
						      "SELECT DISTINCT thema_id FROM thema_tag WHERE tag IN (%s)"
						      tags)))
         (suspend (if current-prefix-arg 0 1))
         (action (if (= suspend 0) "Unsuspend" "Suspend")))
    (when (y-or-n-p (format "%s %d themata across %d tag(s)?"
                            action (length themata) (length tags)))
      (gnosis-dashboard--command-owner owner)
      (gnosis-toggle-suspend-themata themata suspend t)
      (setq gnosis-dashboard--selected-ids nil)
      (remove-overlays nil nil 'gnosis-mark t)
      (message "%sed %d themata" action (length themata)))))

(defun gnosis-dashboard-tag-view-themata (&optional tag)
  "View themata for TAG, or the tag at point in the current owned view."
  (interactive)
  (unless tag (gnosis-dashboard--command-owner))
  (let ((tag (or tag (tabulated-list-get-id))))
    (gnosis-dashboard--push-current-view)
    (gnosis-dashboard-output-themata (gnosis-get-tag-themata tag))))

(keymap-popup-define gnosis-dashboard-tags-mode-map
  "Tags"
  :parent gnosis-dashboard-common-map
  :description (lambda ()
                 (format "Tags (%s)"
                         (propertize
                          (number-to-string
                           (length gnosis-dashboard-tags-current))
                          'face 'font-lock-type-face)))
  :group "Navigate"
  "RET" ("View themata" gnosis-dashboard-tag-view-themata)
  "q" ("Back" gnosis-dashboard-tags-back)
  "SPC" ("Search" gnosis-dashboard-search-tags)
  "l" ("Filter current" gnosis-dashboard-filter-tags)
  :group "Edit"
  "r" ("Rename tag" gnosis-dashboard-rename-tag :stay-open t)
  "R" ("Bulk regex rename" gnosis-dashboard-bulk-rename-tags :stay-open t)
  "C" ("Merge case duplicates" gnosis-dashboard-merge-case-duplicates :stay-open t)
  "s" ("Suspend tag" gnosis-dashboard-suspend-tag :stay-open t)
  "d" ("Delete tag" gnosis-dashboard-delete-tag :stay-open t))

(define-derived-mode gnosis-dashboard-tags-mode
  tabulated-list-mode "Gnosis Tags"
  "Major mode for dashboard output of tags."
  :keymap gnosis-dashboard-tags-mode-map
  :interactive nil
  (gnosis-dashboard--common-setup))

(defun gnosis-dashboard-tags--entries (&optional tags)
  "Table entries of TAGS that still have themata, with their counts.
TAGS defaults to every current database tag."
  (let ((counts (gnosis-sqlite-select (gnosis--ensure-db)
                                      "SELECT tag, COUNT(*) FROM thema_tag GROUP BY tag"))
        (table (make-hash-table :test 'equal)))
    (pcase-dolist (`(,tag ,count) counts) (puthash tag count table))
    (cl-loop for tag in (or tags (mapcar #'car counts))
             for count = (gethash tag table)
             when count
             collect (list tag (vector tag (number-to-string count))))))

(cl-defun gnosis-dashboard-output-tags (&optional (tags nil tags-supplied-p))
  "Format the Gnosis dashboard with existing TAGS.
When TAGS is omitted, use every current database tag.
Ignore deleted tags in retained selections and navigation history."
  (interactive)
  (let* ((database (gnosis--ensure-db))
         (entries (and (or tags (not tags-supplied-p))
                       (gnosis-dashboard-tags--entries tags))))
    (pop-to-buffer-same-window (gnosis-dashboard--buffer))
    (gnosis-dashboard-tags-mode)
    (setq gnosis-dashboard-tags-current (mapcar #'car entries)
          gnosis-dashboard--database database)
    (setf gnosis-dashboard--current '(:type tags))
    (setq tabulated-list-format
          [("Name" 35 t :pad-right 2)
           ("Total Themata" 10
            gnosis-dashboard-sort-total-themata :right-align t)])
    (tabulated-list-init-header)
    (setq tabulated-list-entries entries)
    (gnosis-dashboard-table-print t)))

(defun gnosis-dashboard--pcre-to-emacs (pattern)
  "Convert PCRE-style braces in PATTERN to Emacs regex syntax.
Translates {n}, {n,}, {n,m} to \\{n\\}, \\{n,\\}, \\{n,m\\}."
  (replace-regexp-in-string
   "{\\([0-9]+,?[0-9]*\\)}"
   "\\\\{\\1\\\\}"
   pattern))

(defun gnosis-dashboard-filter-tags (&optional pattern)
  "Filter current tags view by regex PATTERN."
  (interactive)
  (unless gnosis-dashboard-tags-current
    (user-error "No tags to filter"))
  (let* ((owner (gnosis-dashboard--command-owner))
         (pattern (gnosis-dashboard--pcre-to-emacs
                   (or pattern (read-string "Filter tags (regex): "))))
         (_ (gnosis-dashboard--command-owner owner))
         (filtered (cl-remove-if-not
                    (lambda (tag) (string-match-p pattern tag))
                    gnosis-dashboard-tags-current)))
    (if filtered
        (progn
          (gnosis-dashboard--push-current-view)
          (gnosis-dashboard-output-tags filtered))
      (message "No tags match pattern: %s" pattern))))

(defun gnosis-dashboard-search-tags (&optional pattern)
  "Search all tags by regex PATTERN."
  (interactive)
  (let* ((pattern (gnosis-dashboard--pcre-to-emacs
                   (or pattern (read-string "Search tags (regex): "))))
         (all-tags (mapcar #'car (gnosis-select 'tag 'thema-tag)))
         (all-tags (seq-uniq all-tags))
         (filtered (cl-remove-if-not
                    (lambda (tag) (string-match-p pattern tag))
                    all-tags)))
    (if filtered
        (progn
          (when gnosis-dashboard-tags-current
            (gnosis-dashboard--push-current-view))
          (gnosis-dashboard-output-tags filtered))
      (message "No tags match pattern: %s" pattern))))

(defun gnosis-dashboard-tags-back ()
  "Go back to the previous tags view, or to main dashboard."
  (interactive)
  (gnosis-dashboard--back))


(provide 'gnosis-dashboard-tags)
;;; gnosis-dashboard-tags.el ends here

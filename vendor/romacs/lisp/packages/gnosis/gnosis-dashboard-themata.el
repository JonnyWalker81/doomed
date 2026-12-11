;;; gnosis-dashboard-themata.el --- Themata view of the Gnosis dashboard  -*- lexical-binding: t; -*-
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

;; Browse, filter and edit themata in a dashboard table.

;;; Code:

(require 'gnosis-dashboard-core)

(defun gnosis-dashboard-edit-thema ()
  "Edit the thema at point in the current database-owned view."
  (interactive)
  (gnosis-dashboard--command-owner)
  (let ((id (tabulated-list-get-id)))
    (gnosis-edit-thema id)))

(defun gnosis-dashboard-suspend-thema ()
  "Suspend or unsuspend themata.
With \\[universal-argument], unsuspend.  Without it, suspend.
For a single thema, toggle its current value even when marked.
Retain marks if confirmation is declined or the operation fails."
  (interactive nil gnosis-dashboard-themata-mode)
  (let* ((owner (gnosis-dashboard--command-owner))
         (ids (gnosis-dashboard--target-ids))
         (suspend-value (if (= (length ids) 1)
                            (if (gnosis-suspended-p (car ids)) 0 1)
                          (if current-prefix-arg 0 1)))
         (action (if (= suspend-value 1) "Suspend" "Unsuspend")))
    (when (y-or-n-p (if (= (length ids) 1)
                       (format "%s thema? " action)
                     (format "%s %d themata? " action (length ids))))
      (gnosis-dashboard--command-owner owner)
      (gnosis-toggle-suspend-themata ids suspend-value t)
      (gnosis-dashboard--update-entries ids)
      (setq gnosis-dashboard--selected-ids nil)
      (remove-overlays nil nil 'gnosis-mark t)
      (when (and (not current-prefix-arg) (> (length ids) 1))
        (message "Use %s to unsuspend."
                 (propertize "C-u s" 'face 'font-lock-constant-face))))))

(defun gnosis-dashboard-delete ()
  "Delete marked themata or thema at point."
  (interactive nil gnosis-dashboard-themata-mode)
  (let ((owner (gnosis-dashboard--command-owner))
        (ids (gnosis-dashboard--target-ids)))
    (when (y-or-n-p (format "Delete %d themata?" (length ids)))
      (gnosis-dashboard--command-owner owner)
      (gnosis-delete-themata ids)
      (gnosis-dashboard--remove-entries ids)
      (setq gnosis-dashboard--selected-ids nil))))

(defun gnosis-dashboard-search-thema (&optional str)
  "Search for themata with STR."
  (interactive)
  ;; Save current themata view and position to history
  ;; before showing new search results
  (when gnosis-dashboard-themata-current-ids
    (gnosis-dashboard--push-current-view))
  (gnosis-dashboard-output-themata
   (gnosis-collect-thema-ids
    :query (or str (read-string "Search for thema: ")))))

(defun gnosis-dashboard-filter-themata (&optional str ids)
  "Filter themata IDS by searching within them for STR.
If IDS is not provided, use current themata being displayed."
  (interactive)
  (let* ((owner (unless ids (gnosis-dashboard--command-owner)))
         (ids (or ids gnosis-dashboard-themata-current-ids))
         (query (or str (read-string "Filter current themata: "))))
    (when owner (gnosis-dashboard--command-owner owner))
    ;; Validate inputs
    (unless ids (user-error "No themata to filter"))
    (when (string-empty-p query) (user-error "Search query cannot be empty"))
    (let ((filtered (gnosis-dashboard--keep ids (gnosis-collect-thema-ids :query query))))
      (if filtered
          (progn
            ;; Save current position and IDs to history
            (gnosis-dashboard--push-current-view)
            (gnosis-dashboard-output-themata filtered))
        (message "No themata match the filter")))))

(defun gnosis-dashboard-themata-show-new (max-reviews)
  "Show themata with at most MAX-REVIEWS total reviews.
With prefix arg, prompt for count.  Default 0 (never reviewed)."
  (interactive (list (if current-prefix-arg
                         (read-number "Max reviews: " 0)
                       0)))
  (let ((ids (gnosis-get-themata-by-reviews max-reviews)))
    (if ids
        (progn
          (setq gnosis-dashboard--history nil)
          (gnosis-dashboard-output-themata ids))
      (message "No themata with at most %d reviews" max-reviews))))

(defun gnosis-dashboard-filter-themata-by-reviews (&optional max-reviews)
  "Filter current themata to those with at most MAX-REVIEWS total reviews.
With prefix arg, prompt for count.  Default 0 (never reviewed)."
  (interactive)
  (let* ((owner (gnosis-dashboard--command-owner))
         (max-reviews (or max-reviews
                          (if current-prefix-arg
                              (read-number "Max reviews: " 0)
                            0))))
    (gnosis-dashboard--command-owner owner)
    (unless gnosis-dashboard-themata-current-ids
      (user-error "No themata to filter"))
    (let ((filtered (gnosis-get-themata-by-reviews
                     max-reviews gnosis-dashboard-themata-current-ids)))
      (if filtered
          (progn
            (gnosis-dashboard--push-current-view)
            (gnosis-dashboard-output-themata filtered))
	(message "No themata in current view with at most %d reviews"
		 max-reviews)))))

(defun gnosis-dashboard-themata-back ()
  "Go back to the previous themata view, nodes view, or main dashboard."
  (interactive)
  (gnosis-dashboard--back))

(keymap-popup-define gnosis-dashboard-themata-mode-map
  "Themata"
  :parent gnosis-dashboard-common-map
  :description (lambda ()
                 (format "Themata (%s)"
                         (propertize
                          (number-to-string
                           (length gnosis-dashboard-themata-current-ids))
                          'face 'font-lock-type-face)))
  :group "Navigate"
  "q" ("Back" gnosis-dashboard-themata-back)
  "SPC" ("Search" gnosis-dashboard-search-thema)
  "l" ("Filter current" gnosis-dashboard-filter-themata)
  "n" ("Filter new/low reviews" gnosis-dashboard-filter-themata-by-reviews)
  "RET" ("Edit at point" gnosis-dashboard-edit-thema)
  :group "Edit"
  "e" ("Edit thema" gnosis-dashboard-edit-thema :stay-open t)
  "a" ("Add thema" gnosis-add-thema :stay-open t)
  "s" ("Suspend" gnosis-dashboard-suspend-thema :stay-open t)
  "d" ("Delete" gnosis-dashboard-delete :stay-open t)
  "b" ("Bulk link" gnosis-dashboard-bulk-link :stay-open t)
  "t" ("Modify tags" gnosis-dashboard-modify-tags :stay-open t))

(define-derived-mode gnosis-dashboard-themata-mode
  tabulated-list-mode "Gnosis Themata"
  "Major mode for gnosis dashboard themata output."
  :keymap gnosis-dashboard-themata-mode-map
  :interactive nil
  (gnosis-dashboard--common-setup))

(defconst gnosis-dashboard--link-regexp "\\[\\[id:[^]]+\\]\\[\\(.*?\\)\\]\\]"
  "An Org ID link, its description in group 1.")

(defun gnosis-dashboard--text-cell (value)
  "VALUE as one line of text, Org ID links shown by their description.
Newlines and tabs show as spaces."
  (let ((text (if (stringp value) value (format "%s" (or value "")))))
    (when (string-match-p "[\n\t]" text)
      (setq text (replace-regexp-in-string "[\n\t]" " " text t t)))
    (if (string-search "[[id:" text)
        (replace-regexp-in-string gnosis-dashboard--link-regexp "\\1" text)
      text)))

(defun gnosis-dashboard--list-cell (items)
  "ITEMS, a list, as one line: its nonblank elements joined by commas."
  (mapconcat #'identity
             (cl-loop for item in items
                      for text = (string-trim (gnosis-dashboard--text-cell item))
                      unless (string-empty-p text) collect text)
             ", "))

(defun gnosis-dashboard--type-cell (type)
  "Thema TYPE as `gnosis-thema-types' names it."
  (let ((type (format "%s" type)))
    (or (car (assoc-string type gnosis-thema-types t)) (capitalize type))))

(defun gnosis-dashboard--due-cell (suspended due-day reps today)
  "The Due cell of a thema: SUSPENDED, else new (no REPS), else DUE-DAY.
Dates before TODAY are overdue, dates on TODAY due now, later ones
scheduled."
  (cond ((eql suspended 1) (propertize "Suspended" 'face 'gnosis-dashboard-suspended))
        ((eql reps 0) (propertize "New" 'face 'gnosis-dashboard-new))
        ((not (integerp due-day)) "")
        (t (let ((date (apply #'format "%04d-%02d-%02d" (gnosis--int-to-date due-day))))
             (cond ((< due-day today) (propertize date 'face 'gnosis-dashboard-overdue))
                   ((= due-day today) (propertize date 'face 'gnosis-dashboard-due))
                   (t (propertize date 'face 'gnosis-dashboard-scheduled)))))))

(defun gnosis-dashboard--format-entry (row &optional today)
  "Format database ROW as a table entry with single-line cells.
ROW is (ID KEIMENON HYPOTHESIS ANSWER TAGS TYPE SUSPENDED DUE-DAY REPS);
TODAY defaults to the logical day.  A suspended thema's row is dimmed,
its Due cell set apart."
  (pcase-let* ((`(,id ,keimenon ,hypothesis ,answer ,tags ,type ,suspended ,due ,reps) row)
               (cells (list (gnosis-dashboard--text-cell keimenon)
                            (gnosis-dashboard--list-cell (ensure-list hypothesis))
                            (gnosis-dashboard--list-cell (ensure-list answer))
                            (gnosis-dashboard--list-cell (ensure-list tags))
                            (gnosis-dashboard--type-cell type))))
    (list id (vconcat (if (eql suspended 1)
                          (mapcar (lambda (cell) (propertize cell 'face 'gnosis-dashboard-dim))
                                  cells)
                        cells)
                      (list (gnosis-dashboard--due-cell suspended due reps
                                                        (or today (gnosis--today-int))))))))

(defun gnosis-dashboard--output-themata (thema-ids)
  "Read current rows for THEMA-IDS in their requested order.
Formatting is independent of the database and the destination buffer.
No rows survive refresh in a separate cache: core and study writes are
therefore visible without dashboard-specific invalidation hooks."
  (cl-assert (listp thema-ids))
  (let ((entries (make-hash-table :test 'equal))
        (today (gnosis--today-int)))
    (dolist (row (gnosis-sqlite-select-batch
                 (gnosis--ensure-db)
                 "SELECT themata.id, themata.keimenon, themata.hypothesis, themata.answer, (SELECT '(' || GROUP_CONCAT(tag, ' ') || ')' FROM thema_tag WHERE thema_id = themata.id) AS tags, themata.type, scheduler_state.suspended, scheduler_state.due_day, scheduler_state.reps FROM themata JOIN scheduler_state ON themata.id = scheduler_state.thema_id WHERE themata.id IN (%s)"
                 thema-ids))
      (puthash (car row) (gnosis-dashboard--format-entry row today) entries))
    (cl-loop for id in thema-ids
             for entry = (gethash id entries)
             when entry collect entry)))

(defun gnosis-dashboard--update-entries (ids)
  "Re-fetch and update tabulated-list entries for IDS.
Settle pending rendering, and print the table anew when a sort key or a
filter is active, so the rows shown are those it sorts and keeps."
  (when buffer-file-name
    (user-error "Dashboard view now visits a file"))
  (gnosis-dashboard--finish-render)
  (let* ((new-entries (gnosis-dashboard--output-themata ids))
         (update-map (make-hash-table :test 'equal)))
    (dolist (entry new-entries)
      (puthash (car entry) entry update-map))
    (setq tabulated-list-entries
          (mapcar (lambda (entry)
                    (if-let* ((replacement (gethash (car entry) update-map)))
                        (progn
                          (when tabulated-list--original-order
                            (puthash replacement
                                     (gethash entry tabulated-list--original-order)
                                     tabulated-list--original-order)
                            (remhash entry tabulated-list--original-order))
                          replacement)
                      entry))
                  tabulated-list-entries))
    ;; A sort may move the rows, a filter hide or show them.
    (if (or tabulated-list-sort-key tabulated-list--filter)
        (gnosis-dashboard-table-print t)
      (dolist (entry new-entries)
        (gnosis-dashboard-table-replace (car entry) (cadr entry))))))

(defun gnosis-dashboard--remove-entries (ids)
  "Remove IDS from the collection and its displayed rows.
Settle pending rendering before deleting the affected lines."
  (when buffer-file-name
    (user-error "Dashboard view now visits a file"))
  (gnosis-dashboard--finish-render)
  (let ((id-set (make-hash-table :test 'equal)))
    (dolist (id ids) (puthash id t id-set))
    (setq tabulated-list-entries
          (cl-remove-if (lambda (entry)
                          (when (gethash (car entry) id-set)
                            (when tabulated-list--original-order
                              (remhash entry tabulated-list--original-order))
                            t))
                        tabulated-list-entries)
          gnosis-dashboard-themata-current-ids
          (cl-remove-if (lambda (id) (gethash id id-set))
                        gnosis-dashboard-themata-current-ids))
    (dolist (id ids) (gnosis-dashboard-table-delete id))))

(defun gnosis-dashboard-update-entry (id)
  "Update thema ID in the current themata view after `gnosis-save-hook'.
Other views read fresh data when next opened."
  (when (and (not buffer-file-name)
             (eq major-mode 'gnosis-dashboard-themata-mode)
             (eq gnosis-dashboard--database gnosis-db))
    (gnosis-dashboard--update-entries (list id))))

(add-hook 'gnosis-save-hook #'gnosis-dashboard-update-entry)

(defcustom gnosis-dashboard-render-chunk-size 5000
  "Number of entries per chunk for progressive rendering.
The first chunk is rendered immediately; remaining chunks are
appended via timers so the UI stays responsive."
  :type '(integer :tag "Entries (at least 1)")
  :group 'gnosis)

(defvar gnosis-dashboard-chunk-size 500
  "Obsolete cache-warming chunk size; rows are now read on demand.")
(make-obsolete-variable 'gnosis-dashboard-chunk-size
                        "Cache warming is no longer needed" "0.10.6")

(defun gnosis-dashboard-warm-cache ()
  "Do nothing; dashboard rows are now read on demand."
  (declare (obsolete "Rows are read on demand; no warming is needed" "0.10.6"))
  nil)

(define-obsolete-function-alias 'gnosis-dashboard-rebuild-cache
  #'gnosis-dashboard-return "0.10.6")

(defun gnosis-dashboard--compute-column-format (width)
  "Compute the themata column format vector for window WIDTH.
Cap fixed-vocabulary metadata columns (`Hypothesis', `Type', `Tags') so
they never waste space at wide widths, keep each column at a usable
minimum (with 1 cell of right margin on `Due'), and split the remaining
room between `Keimenon' and `Answer'."
  (let* ((avail (- width 2 (* 5 2) 11))
         (hyp (min 14 (max 10 (/ (* avail 15) 100))))
         (type (min 7 (max 5 (/ (* avail 8) 100))))
         (tags (min 22 (max 10 (/ (* avail 17) 100))))
         (main (max 20 (- avail hyp type tags)))
         (ans (max 10 (/ (* main 45) 100)))
         (keim (- main ans)))
    `[("Keimenon"   ,keim t :pad-right 2)
      ("Hypothesis" ,hyp  t :pad-right 2 :face gnosis-dashboard-hypothesis)
      ("Answer"     ,ans  t :pad-right 2 :face gnosis-dashboard-answer)
      ("Tags"       ,tags t :pad-right 2 :face gnosis-dashboard-tags)
      ("Type"       ,type t :pad-right 2 :face gnosis-dashboard-type)
      ("Due"        11    t)]))

(defun gnosis-dashboard--set-column-format ()
  "Set `tabulated-list-format' based on current window width."
  (setf tabulated-list-format
        (gnosis-dashboard--compute-column-format (window-width))))


(defun gnosis-dashboard--finish-render (&optional keep-generation)
  "Settle the collection before a synchronous mutation or sort.
Honor the active sort key and retire queued callbacks even if already fired.
KEEP-GENERATION is non-nil for an append callback completing this rendering."
  (unless buffer-file-name
    (let ((pending gnosis-dashboard--pending-entries))
      (gnosis-dashboard--cancel-load keep-generation)
      (when pending
        ;; Sorting must own both spines, not a retained prefix or borrowed suffix.
        (setq tabulated-list-entries (append tabulated-list-entries pending nil))
        (if tabulated-list-sort-key
            (gnosis-dashboard-table-print t)
          (gnosis-dashboard-table-append pending))))))

(defun gnosis-dashboard--progressive-render (entries gen &optional restore-id)
  "Render ENTRIES in bounded chunks for generation GEN.
When RESTORE-ID is non-nil, select it once rendered unless the user moves.
Appending or settling chunks preserves inputs and pending snapshots.
`tabulated-list-entries' is mutable Emacs-owned view state; copy it for
snapshots that must survive native table commands."
  (unless buffer-file-name
    (let* ((size (max 1 gnosis-dashboard-render-chunk-size))
           (first-chunk (seq-take entries size)))
      ;; Native sorting indexes entry objects.  Seed its one rank table from
      ;; the entire logical collection, not the initially displayed prefix.
      (setq-local tabulated-list--original-order (make-hash-table :test 'eq))
      (cl-loop for entry in entries for rank from 0
               do (puthash entry rank tabulated-list--original-order))
      (setq tabulated-list-entries first-chunk
            gnosis-dashboard--pending-entries (nthcdr size entries))
      (gnosis-dashboard-table-print)
      (when (and restore-id (assoc restore-id first-chunk))
        (gnosis-dashboard--goto-id restore-id)
        (setq restore-id nil))
      (when gnosis-dashboard--pending-entries
        (setq gnosis-dashboard--timer
              (run-with-timer gnosis-dashboard-timer-delay nil
                              #'gnosis-dashboard--append-chunk
                              (current-buffer) gen restore-id (point)))))))

(defun gnosis-dashboard--append-chunk (buffer gen &optional restore-id expected-point)
  "Append the next owned chunk to BUFFER for generation GEN.
Restore RESTORE-ID only if point still equals EXPECTED-POINT."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (when (and (not buffer-file-name)
                 (eq major-mode 'gnosis-dashboard-themata-mode)
                 (= gen gnosis-dashboard--load-generation)
                 (eq gnosis-dashboard--database gnosis-db)
                 gnosis-dashboard--pending-entries)
        (unless (eql (point) expected-point) (setq restore-id nil))
        (setq gnosis-dashboard--timer nil)
        ;; Native header sorting may have reordered the rendered prefix.
        ;; Settle and sort the collection rather than append out of order.
        (if tabulated-list-sort-key
            (gnosis-dashboard--finish-render t)
          (let* ((size (max 1 gnosis-dashboard-render-chunk-size))
                 (chunk (seq-take gnosis-dashboard--pending-entries size)))
            (gnosis-dashboard-table-append chunk)
            (setq tabulated-list-entries (append tabulated-list-entries chunk)
                  gnosis-dashboard--pending-entries
                  (nthcdr size gnosis-dashboard--pending-entries))
            (when (and restore-id (assoc restore-id chunk))
              (gnosis-dashboard--goto-id restore-id)
              (setq restore-id nil))
            (when gnosis-dashboard--pending-entries
              (setq gnosis-dashboard--timer
                    (run-with-timer gnosis-dashboard-timer-delay nil
                                    #'gnosis-dashboard--append-chunk
                                    buffer gen restore-id (point))))))))))

(defun gnosis-dashboard-output-themata (thema-ids &optional restore-id)
  "Display THEMA-IDS in the gnosis dashboard.
When RESTORE-ID is non-nil, select that row once rendered."
  (cl-assert (listp thema-ids) t "`thema-ids' must be a list of thema ids.")
  (let* ((database (gnosis--ensure-db))
         (entries (gnosis-dashboard--output-themata thema-ids)))
    (pop-to-buffer-same-window (gnosis-dashboard--buffer))
    (gnosis-dashboard-themata-mode)
    (gnosis-dashboard--set-column-format)
    (tabulated-list-init-header)
    (setq gnosis-dashboard--current '(:type themata)
          gnosis-dashboard-themata-current-ids (mapcar #'car entries)
          gnosis-dashboard--database database)
    (gnosis-dashboard--progressive-render
     entries gnosis-dashboard--load-generation restore-id)))

(defun gnosis-dashboard-view-all-themata ()
  "Display all themata and reset dashboard navigation history."
  (interactive)
  (setq gnosis-dashboard--history nil)
  (gnosis-dashboard-output-themata (gnosis-collect-thema-ids)))

(defun gnosis-dashboard-bulk-link ()
  "Bulk link string in marked or all displayed themata."
  (interactive nil gnosis-dashboard-themata-mode)
  (let* ((owner (gnosis-dashboard--command-owner))
         (ids (gnosis-dashboard--target-ids t))
         (string (read-string "String to replace: "))
         (_ (gnosis-dashboard--command-owner owner))
         (nodes (gnosis-study-topic-candidates))
         (node-title (gnosis-completing-read
                      "Select node: "
                      (mapcar #'car nodes) t))
         (node-id (cdr (assoc node-title nodes)))
         (_ (gnosis-dashboard--command-owner owner))
         (updated (gnosis-bulk-link-themata
                   ids string node-id
                   (lambda () (gnosis-dashboard--command-owner owner)))))
    (when updated
      (gnosis-dashboard--update-entries updated)
      (setq gnosis-dashboard--selected-ids nil)
      (remove-overlays nil nil 'gnosis-mark t))))

(defun gnosis-dashboard-modify-tags ()
  "Add or remove tags on marked or displayed thema at point.
Uses +tag/-tag syntax: +foo adds tag foo, -bar removes tag bar."
  (interactive nil gnosis-dashboard-themata-mode)
  (let* ((owner (gnosis-dashboard--command-owner))
         (ids (gnosis-dashboard--target-ids))
         (tags (gnosis-get-tags--unique))
         (candidates (cl-loop for tag in tags
                              nconc (list (concat "+" tag)
                                          (concat "-" tag))))
         (input (completing-read-multiple
                 "Modify tags (+add -remove): " candidates))
         (parsed (gnosis-tags--parse-filter input))
         (add-tags (car parsed))
         (remove-tags (cdr parsed)))
    (when (or add-tags remove-tags)
      (gnosis-dashboard--command-owner owner)
      (gnosis-modify-thema-tags ids add-tags remove-tags)
      (setq gnosis-dashboard--selected-ids nil)
      (gnosis-dashboard-return)
      (message "Modified tags on %d themata" (length ids)))))

(defun gnosis-dashboard-suffix-query (query)
  "Search for thema content for QUERY."
  (interactive "sSearch for thema content: ")
  (gnosis-dashboard-output-themata (gnosis-collect-thema-ids :query query)))

(defun gnosis-dashboard-themata-show-orphaned ()
  "Show themata with orphaned links (referencing deleted nodes)."
  (interactive nil gnosis-dashboard-themata-mode)
  (let* ((orphaned-rows (gnosis--orphaned-links))
         (thema-ids (when orphaned-rows
                      (cl-remove-duplicates (mapcar #'car orphaned-rows)))))
    (if thema-ids
        (progn
          (setq gnosis-dashboard--history nil)
          (gnosis-dashboard-output-themata thema-ids))
      (message "No themata with orphaned links"))))

(defun gnosis-dashboard-view-by-tags ()
  "Prompt for tags and display matching themata."
  (interactive)
  (let* ((filter (gnosis-tags-filter-prompt))
	 (ids (gnosis-filter-by-tags (car filter) (cdr filter))))
    (when ids
      (gnosis-dashboard--push-current-view
       (cons 'tags
             (mapcar #'car
                     (gnosis-sqlite-select
                      (gnosis--ensure-db)
                      "SELECT DISTINCT tag FROM thema_tag"))))
      (gnosis-dashboard-output-themata ids))))



(provide 'gnosis-dashboard-themata)
;;; gnosis-dashboard-themata.el ends here

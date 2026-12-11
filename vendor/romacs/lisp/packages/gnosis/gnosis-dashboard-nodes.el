;;; gnosis-dashboard-nodes.el --- Nodes view of the Gnosis dashboard  -*- lexical-binding: t; -*-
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

;; Browse nodes, their links and linked themata; study and review topics.

;;; Code:

(require 'gnosis-dashboard-core)
(require 'gnosis-dashboard-themata)

(declare-function gnosis-review-count-due "gnosis-review" ())
(declare-function gnosis-review-resume "gnosis-review" ())
(declare-function gnosis-review--session-target "gnosis-review" ())
(declare-function gnosis-review-topic "gnosis-review"
                  (&optional node-id fwd-depth back-depth target validate))
(declare-function gnosis-study-topic "gnosis-study" (&optional node))
(declare-function gnosis-study-repair "gnosis-study" ())
(declare-function gnosis-practice-topic "gnosis-study"
                  (&optional nodes fwd back target validate))
(declare-function gnosis-review-due-topic "gnosis-study"
                  (&optional nodes fwd back target validate))
(declare-function gnosis-weak-nodes "gnosis-weak" (&optional node-ids threshold today))
(declare-function gnosis-weak--start "gnosis-weak" (nodes mode))
(defvar gnosis-weak-severe-threshold)

(defcustom gnosis-dashboard-nodes-default-sort-column "Backlinks"
  "Default column to sort nodes dashboard by."
  :type '(radio (const :tag "Title" "Title")
                (const :tag "Links (forward links count)" "Links")
                (const :tag "Backlinks (backlinks count)" "Backlinks")
                (const :tag "Themata (themata links count)" "Themata"))
  :group 'gnosis)

(defcustom gnosis-dashboard-nodes-default-sort-ascending nil
  "Whether to sort nodes dashboard in ascending order.

When nil, sort in descending order (larger values first).
When non-nil, sort in ascending order (smaller values first)."
  :type 'boolean
  :group 'gnosis)

(defun gnosis-dashboard-view-all-nodes ()
  "Display all nodes and reset dashboard navigation history."
  (interactive)
  (setq gnosis-dashboard--history nil)
  (gnosis-dashboard-output-nodes))

(defun gnosis-dashboard-view-isolated-nodes ()
  "Display isolated nodes with all nodes as the previous view.
Reset dashboard navigation history before opening these views."
  (interactive)
  (setq gnosis-dashboard--history nil)
  (gnosis-dashboard-output-nodes)
  (gnosis-dashboard-nodes-show-isolated))

(defun gnosis-dashboard-rebuild-nodes ()
  "Rebuild the node index from files."
  (interactive)
  (gnosis-nodes-db-sync t))

(defun gnosis-dashboard-get-themata-links (node-id)
  "Return list of thema IDs that link to NODE-ID.
Queries the thema-links table where dest = NODE-ID."
  (gnosis-select 'source 'thema-links `(= dest ,node-id) t))

(defun gnosis-dashboard-get-backlink-ids (node-id)
  "Return list of node IDs that link to NODE-ID (backlinks)."
  (gnosis-select 'source 'node-links `(= dest ,node-id) t))

(defun gnosis-dashboard-get-forward-link-ids (node-id)
  "Return list of node IDs that NODE-ID links to (forward links)."
  (gnosis-select 'dest 'node-links `(= source ,node-id) t))

(defun gnosis-dashboard-nodes--count (count)
  "COUNT as a cell: zero dimmed, as nothing to follow."
  (if (zerop count)
      (propertize "0" 'face 'gnosis-dashboard-dim)
    (number-to-string count)))

(defun gnosis-dashboard-nodes--data (&optional node-ids)
  "Get nodes data formatted for `tabulated-list-mode'.
If NODE-IDS is provided, only get data for those nodes.
Returns list of (ID [TITLE LINK-COUNT BACKLINK-COUNT THEMATA-LINKS-COUNT])."
  (let* ((nodes-data (gnosis-nodes-get-nodes-data node-ids))
	 (all-ids (mapcar #'car nodes-data))
	 ;; Bulk fetch forward links (1 query instead of N)
	 (fwd-raw (if all-ids
		      (gnosis-select '[source dest] 'node-links
				     `(in source ,(vconcat all-ids)))
		    (gnosis-select '[source dest] 'node-links)))
	 (fwd-hash (let ((h (make-hash-table :test 'equal)))
		     (dolist (link fwd-raw h)
		       (puthash (nth 0 link)
				(1+ (or (gethash (nth 0 link) h) 0)) h))))
	 ;; Bulk fetch themata links (1 query instead of N)
	 (themata-raw (if all-ids
			  (gnosis-select '[dest source] 'thema-links
					 `(in dest ,(vconcat all-ids)))
			(gnosis-select '[dest source] 'thema-links)))
	 (themata-hash (let ((h (make-hash-table :test 'equal)))
			 (dolist (link themata-raw h)
			   (puthash (nth 0 link)
				    (1+ (or (gethash (nth 0 link) h) 0)) h)))))
    (mapcar
     (lambda (node)
       (let* ((id (nth 0 node))
	      (title (nth 1 node))
	      (link-count (gnosis-dashboard-nodes--count (or (gethash id fwd-hash) 0)))
	      (backlink-count (gnosis-dashboard-nodes--count (nth 2 node)))
	      (themata-links-count
	       (gnosis-dashboard-nodes--count (or (gethash id themata-hash) 0))))
	 (list id (vector title link-count backlink-count themata-links-count))))
     nodes-data)))

(defun gnosis-dashboard-nodes--show-results (ids empty-message &optional display-fn)
  "Display nonempty IDS after saving the current view to navigation history.
Otherwise display EMPTY-MESSAGE literally, leaving the view unchanged.
DISPLAY-FN defaults to `gnosis-dashboard-output-nodes'."
  (if ids
      (progn
        (gnosis-dashboard--push-current-view)
        (funcall (or display-fn #'gnosis-dashboard-output-nodes) ids))
    (message "%s" empty-message)))

(defun gnosis-dashboard-nodes--show-related
    (get-ids-fn no-results-msg &optional display-fn)
  "Show related items for the node at point.

GET-IDS-FN takes a node-id and returns related IDs.
NO-RESULTS-MSG is displayed when no related items are found.
DISPLAY-FN displays results, defaults to `gnosis-dashboard-output-nodes'."
  (gnosis-dashboard--command-owner)
  (let* ((node-id (tabulated-list-get-id))
         (related-ids (funcall get-ids-fn node-id)))
    (gnosis-dashboard-nodes--show-results related-ids no-results-msg display-fn)))

(defun gnosis-dashboard-nodes-show-links ()
  "Show forward links of the node at point."
  (interactive)
  (gnosis-dashboard-nodes--show-related
   #'gnosis-dashboard-get-forward-link-ids
   "No forward links found for this node"))

(defun gnosis-dashboard-nodes-show-backlinks ()
  "Show backlinks of the node at point."
  (interactive)
  (gnosis-dashboard-nodes--show-related
   #'gnosis-dashboard-get-backlink-ids
   "No backlinks found for this node"))

(defun gnosis-dashboard-nodes-show-themata-links ()
  "Show themata that link to the node at point."
  (interactive)
  (gnosis-dashboard-nodes--show-related
   #'gnosis-dashboard-get-themata-links
   "No themata link to this node"
   #'gnosis-dashboard-output-themata))

(defun gnosis-dashboard-nodes-show-isolated ()
  "Show isolated nodes (nodes with no connections at all).
Isolated nodes have no backlinks, no forward links, and no themata links."
  (interactive)
  (let* ((all-nodes-data (gnosis-nodes-get-nodes-data))
	 (all-ids (mapcar #'car all-nodes-data))
	 ;; Bulk fetch forward links (1 query instead of N)
	 (fwd-raw (when all-ids
		    (gnosis-select '[source dest] 'node-links
				   `(in source ,(vconcat all-ids)))))
	 (fwd-set (let ((h (make-hash-table :test 'equal)))
		    (dolist (link fwd-raw h)
		      (puthash (nth 0 link) t h))))
	 ;; Bulk fetch themata links (1 query instead of N)
	 (themata-raw (when all-ids
			(gnosis-select '[dest source] 'thema-links
				       `(in dest ,(vconcat all-ids)))))
	 (themata-set (let ((h (make-hash-table :test 'equal)))
			(dolist (link themata-raw h)
			  (puthash (nth 0 link) t h))))
         (isolated-ids (cl-loop for node in all-nodes-data
				for id = (nth 0 node)
				for backlink-count = (nth 2 node)
				when (and (= backlink-count 0)
					  (not (gethash id fwd-set))
					  (not (gethash id themata-set)))
				collect id)))
    (gnosis-dashboard-nodes--show-results isolated-ids "No isolated nodes found")))

(defun gnosis-dashboard-nodes-search-by-title (query)
  "Search ALL nodes by title for QUERY.
Searches the database for nodes whose titles contain the search term."
  (interactive "sSearch all nodes by title: ")
  (when (string-empty-p query)
    (user-error "Search query cannot be empty"))
  (let* ((all-nodes (gnosis-select '[id title] 'nodes))
         (matching-ids (cl-loop for node in all-nodes
				for id = (nth 0 node)
				for title = (nth 1 node)
				when (string-match-p (regexp-quote query) title)
				collect id)))
    (gnosis-dashboard-nodes--show-results
     matching-ids (format "No nodes found with title matching '%s'" query))))

(defun gnosis-dashboard-nodes-filter-by-title (&optional query)
  "Filter CURRENT nodes by title for QUERY.
Only searches within currently displayed nodes."
  (interactive)
  (let* ((owner (gnosis-dashboard--command-owner))
         (query (or query (read-string "Filter current nodes by title: "))))
    (gnosis-dashboard--command-owner owner)
    (unless gnosis-dashboard-nodes-current-ids
      (user-error "No nodes to filter"))
    (when (string-empty-p query)
      (user-error "Search query cannot be empty"))
    (let* ((current-nodes
            (gnosis-select
             '[id title] 'nodes
             `(in id ,(vconcat
                       gnosis-dashboard-nodes-current-ids))))
           (matching-ids (cl-loop for node in current-nodes
				  for id = (nth 0 node)
				  for title = (nth 1 node)
				  when (string-match-p (regexp-quote query) title)
				  collect id)))
      (gnosis-dashboard-nodes--show-results
       matching-ids (format "No nodes in current view match '%s'" query)))))

(defun gnosis-dashboard-nodes-search-by-content (query)
  "Search all nodes for QUERY in files under `gnosis-nodes-dir'."
  (interactive "sSearch all nodes by content: ")
  (when (string-empty-p query)
    (user-error "Search query cannot be empty"))
  (let ((matching-ids (gnosis-nodes-search-content query)))
    (gnosis-dashboard-nodes--show-results
     matching-ids (format "No nodes found matching '%s'" query))))

(defun gnosis-dashboard-nodes-filter-by-content (&optional query)
  "Filter current nodes by searching their files for QUERY."
  (interactive)
  (let* ((owner (gnosis-dashboard--command-owner))
         (query (or query (read-string "Filter current nodes by content: "))))
    (gnosis-dashboard--command-owner owner)
    (unless gnosis-dashboard-nodes-current-ids
      (user-error "No nodes to filter"))
    (when (string-empty-p query)
      (user-error "Search query cannot be empty"))
    (let ((matching-ids (gnosis-nodes-search-content
			 query gnosis-dashboard-nodes-current-ids)))
      (gnosis-dashboard-nodes--show-results
       matching-ids (format "No nodes in current view match '%s'" query)))))

(defun gnosis-dashboard-nodes-search-by-tag (tag)
  "Search ALL nodes by TAG."
  (interactive
   (list (completing-read "Search nodes by tag: "
                          (gnosis-nodes--all-tags)
                          nil t)))
  (when (string-empty-p tag)
    (user-error "Tag cannot be empty"))
  (let ((matching-ids (gnosis-nodes--nodes-by-tag tag)))
    (gnosis-dashboard-nodes--show-results
     matching-ids (format "No nodes found with tag '%s'" tag))))

(defun gnosis-dashboard-nodes-filter-by-tag (&optional tag)
  "Filter CURRENT nodes by TAG."
  (interactive)
  (let* ((owner (gnosis-dashboard--command-owner))
         (tag (or tag (completing-read "Filter nodes by tag: "
                                       (gnosis-nodes--all-tags) nil t))))
    (gnosis-dashboard--command-owner owner)
    (unless gnosis-dashboard-nodes-current-ids
      (user-error "No nodes to filter"))
    (when (string-empty-p tag)
      (user-error "Tag cannot be empty"))
    (let* ((nodes-with-tag (gnosis-nodes--nodes-by-tag tag))
           (matching-ids
            (gnosis-dashboard--keep gnosis-dashboard-nodes-current-ids nodes-with-tag)))
      (gnosis-dashboard-nodes--show-results
       matching-ids (format "No nodes in current view have tag '%s'" tag)))))

(defun gnosis-dashboard-nodes-show-due ()
  "Show nodes linked to today's due themata."
  (interactive)
  (let* ((due-thema-ids (gnosis-review-get-due-themata))
         (node-ids (when due-thema-ids
                     (cl-remove-duplicates
                      (gnosis-select 'dest 'thema-links
                                     `(in source ,(vconcat due-thema-ids)) t)
                      :test #'equal))))
    (gnosis-dashboard-nodes--show-results node-ids "No nodes linked to due themata")))

(defun gnosis-dashboard-nodes-back ()
  "Go back to the previous nodes view, or to main dashboard if at top level."
  (interactive)
  (gnosis-dashboard--back))

(defun gnosis-dashboard-nodes-visit ()
  "Visit the node at point."
  (interactive)
  (gnosis-dashboard--command-owner)
  (gnosis-nodes-goto-id
   (or (tabulated-list-get-id) (user-error "No node at point"))))

(defun gnosis-dashboard-nodes-refresh ()
  "Refresh the current nodes view."
  (interactive)
  (gnosis-dashboard-output-nodes gnosis-dashboard-nodes-current-ids))

(defun gnosis-dashboard-nodes--sort-by (column &optional ascending)
  "Sort nodes dashboard by COLUMN.
If ASCENDING is non-nil, sort in ascending order, otherwise descending.
Moves cursor to the beginning of the buffer after sorting."
  (gnosis-dashboard--check-rendering)
  (setq tabulated-list-sort-key (cons column (not ascending)))
  (tabulated-list-init-header)
  (gnosis-dashboard-table-print t)
  (goto-char (point-min)))

(defun gnosis-dashboard-nodes-sort-by-title ()
  "Sort nodes by title in ascending order and move to the first row."
  (interactive)
  (gnosis-dashboard-nodes--sort-by "Title" t))

(defun gnosis-dashboard-nodes-sort-by-links ()
  "Sort nodes by descending forward link count and move to the first row."
  (interactive)
  (gnosis-dashboard-nodes--sort-by "Links"))

(defun gnosis-dashboard-nodes-sort-by-backlinks ()
  "Sort nodes by descending backlink count and move to the first row."
  (interactive)
  (gnosis-dashboard-nodes--sort-by "Backlinks"))

(defun gnosis-dashboard-nodes-sort-by-themata ()
  "Sort nodes by descending thema link count and move to the first row."
  (interactive)
  (gnosis-dashboard-nodes--sort-by "Themata"))

(keymap-popup-define gnosis-dashboard-nodes-sort-map
  "Sort Nodes"
  :description "Sort Nodes"
  :group "Sort By"
  "C-t" ("Title" gnosis-dashboard-nodes-sort-by-title)
  "l" ("Links" gnosis-dashboard-nodes-sort-by-links)
  "b" ("Backlinks" gnosis-dashboard-nodes-sort-by-backlinks)
  "t" ("Themata" gnosis-dashboard-nodes-sort-by-themata))

(keymap-popup-define gnosis-dashboard-nodes-search-map
  "Search Nodes"
  :description "Search Nodes"
  :group "Search All Nodes"
  "C-t" ("By title" gnosis-dashboard-nodes-search-by-title)
  "c" ("By content" gnosis-dashboard-nodes-search-by-content)
  "t" ("By tag" gnosis-dashboard-nodes-search-by-tag))

(keymap-popup-define gnosis-dashboard-nodes-filter-map
  "Filter Nodes"
  :description "Filter Nodes"
  :group "Filter Current Nodes"
  "C-t" ("By title" gnosis-dashboard-nodes-filter-by-title)
  "c" ("By content" gnosis-dashboard-nodes-filter-by-content)
  "t" ("By tag" gnosis-dashboard-nodes-filter-by-tag))

(defun gnosis-dashboard-nodes-review ()
  "Review themata for node at point."
  (interactive)
  (let ((owner (gnosis-dashboard--command-owner)))
    (gnosis-review-topic
     (or (tabulated-list-get-id) (user-error "No topic at point"))
     nil nil nil (lambda () (gnosis-dashboard--command-owner owner)))))

(defun gnosis-dashboard-nodes-review-with-depth ()
  "Review themata for node at point, prompting for link depths."
  (interactive)
  (let* ((owner (gnosis-dashboard--command-owner))
         (node (or (tabulated-list-get-id) (user-error "No topic at point")))
         (_ (require 'gnosis-review))
         (target (gnosis-review--session-target))
         (fwd (read-number "Forward link depth: " 1))
         (_ (gnosis-dashboard--command-owner owner))
         (back (read-number "Backlink depth: " 0)))
    (gnosis-dashboard--command-owner owner)
    (gnosis-review-topic
     node fwd back target (lambda () (gnosis-dashboard--command-owner owner)))))

(defun gnosis-dashboard-nodes-study ()
  "Open the study view for the node at point."
  (interactive)
  (gnosis-dashboard--command-owner)
  (gnosis-study-topic (or (tabulated-list-get-id) (user-error "No topic at point"))))

(defun gnosis-dashboard-nodes-practice ()
  "Practise marked nodes or the node at point, without rescheduling."
  (interactive)
  (let ((owner (gnosis-dashboard--command-owner)))
    (gnosis-practice-topic
     (or (copy-sequence gnosis-dashboard--selected-ids)
         (list (or (tabulated-list-get-id) (user-error "No topic at point"))))
     nil nil nil (lambda () (gnosis-dashboard--command-owner owner)))))

(defun gnosis-dashboard-nodes-due ()
  "Review due themata of marked nodes or the node at point."
  (interactive)
  (let ((owner (gnosis-dashboard--command-owner)))
    (gnosis-review-due-topic
     (or (copy-sequence gnosis-dashboard--selected-ids)
         (list (or (tabulated-list-get-id) (user-error "No topic at point"))))
     nil nil nil (lambda () (gnosis-dashboard--command-owner owner)))))

(keymap-popup-define gnosis-dashboard-nodes-mode-map
  "Nodes"
  :parent gnosis-dashboard-common-map
  :description (lambda ()
                 (format "Nodes (%s)"
                         (propertize
                          (number-to-string
                           (length gnosis-dashboard-nodes-current-ids))
                          'face 'font-lock-type-face)))
  :group "Navigate"
  "RET" ("Visit node" gnosis-dashboard-nodes-visit)
  "q" ("Back" gnosis-dashboard-nodes-back)
  "g" ("Refresh" gnosis-dashboard-nodes-refresh :stay-open t)
  :group "Search/Filter/Sort"
  "SPC" ("Search all..." :keymap gnosis-dashboard-nodes-search-map)
  "l" ("Filter current..." :keymap gnosis-dashboard-nodes-filter-map)
  "s" ("Sort..." :keymap gnosis-dashboard-nodes-sort-map)
  :group "View"
  "f" ("Show links" gnosis-dashboard-nodes-show-links)
  "b" ("Show backlinks" gnosis-dashboard-nodes-show-backlinks)
  "t" ("Show themata links" gnosis-dashboard-nodes-show-themata-links)
  "i" ("Show isolated" gnosis-dashboard-nodes-show-isolated)
  "d" ("Show due" gnosis-dashboard-nodes-show-due)
  :group "Study"
  "S" ("Topic study view" gnosis-dashboard-nodes-study)
  "r" ("Review due topics" gnosis-dashboard-nodes-due)
  "p" ("Practice topics" gnosis-dashboard-nodes-practice)
  :group "Review ahead"
  "a" ("Reschedule topic" gnosis-dashboard-nodes-review)
  "R" ("Reschedule with depth" gnosis-dashboard-nodes-review-with-depth))

(define-derived-mode gnosis-dashboard-nodes-mode
  tabulated-list-mode "Gnosis Nodes"
  "Major mode for gnosis dashboard nodes output."
  :keymap gnosis-dashboard-nodes-mode-map
  :interactive nil
  (gnosis-dashboard--common-setup))

(defun gnosis-dashboard-output-nodes (&optional node-ids)
  "Display nodes in dashboard.
If NODE-IDS is provided, display only those nodes.
Otherwise display all nodes.  Shows title, link count,
backlink count, and themata links count."
  (interactive)
  (let* ((database (gnosis--ensure-db))
         (entries (gnosis-dashboard-nodes--data node-ids)))
    (pop-to-buffer-same-window (gnosis-dashboard--buffer))
    (gnosis-dashboard-nodes-mode)
    (setq gnosis-dashboard--database database)
    (setf tabulated-list-format
          `[("Title" ,(/ (window-width) 2) t :pad-right 2)
            ("Links" ,(/ (window-width) 8)
             gnosis-dashboard-sort-count :right-align t :pad-right 2)
            ("Backlinks" ,(/ (window-width) 8)
             gnosis-dashboard-sort-count :right-align t :pad-right 2)
            ("Themata" ,(/ (window-width) 8)
             gnosis-dashboard-sort-count :right-align t)]
          tabulated-list-entries nil
          ;; Default sort based on user preferences.
          ;; tabulated-list uses FLIP where t=descending,
          ;; nil=ascending, so we invert the custom value.
          tabulated-list-sort-key
          (cons gnosis-dashboard-nodes-default-sort-column
		(not gnosis-dashboard-nodes-default-sort-ascending)))
    (tabulated-list-init-header)
    (setq tabulated-list-entries entries
          gnosis-dashboard-nodes-current-ids (mapcar #'car entries))
    (gnosis-dashboard-table-print t)))

;;; Weak notes

(defun gnosis-dashboard-weak--entry (node)
  "Weak NODE, a plist of `gnosis-weak-nodes', as a table entry."
  (let ((score (plist-get node :score)))
    (list (plist-get node :node)
          (vector (or (plist-get node :title) (plist-get node :node))
                  (propertize (number-to-string (plist-get node :weak))
                              'face 'gnosis-dashboard-value)
                  (number-to-string (plist-get node :themata))
                  (propertize (format "%d%%" (round (* 100 score)))
                              'face (if (>= score gnosis-weak-severe-threshold)
                                        'gnosis-weak-severe
                                      'gnosis-dashboard-due))
                  (or (plist-get (car (plist-get node :items)) :keimenon) "")))))

(defun gnosis-dashboard-weak--entries (&optional node-ids)
  "Entries of the weak nodes among NODE-IDS, or of every weak node.
Weakest first."
  (require 'gnosis-weak)
  (mapcar #'gnosis-dashboard-weak--entry (gnosis-weak-nodes node-ids)))

(defun gnosis-dashboard-weak--start (mode)
  "Start a MODE batch of the weak themata of marked nodes or the one at point."
  (let ((owner (gnosis-dashboard--command-owner))
        (nodes (or (copy-sequence gnosis-dashboard--selected-ids)
                   (list (or (tabulated-list-get-id) (user-error "No note at point"))))))
    (gnosis-dashboard--command-owner owner)
    (gnosis-weak--start nodes mode)))

(defun gnosis-dashboard-weak-practice ()
  "Practise the weak themata of marked notes or the note at point.
Weakest first, without rescheduling."
  (interactive)
  (gnosis-dashboard-weak--start 'practice))

(defun gnosis-dashboard-weak-review ()
  "Review the due weak themata of marked notes or the note at point."
  (interactive)
  (gnosis-dashboard-weak--start 'due))

(keymap-popup-define gnosis-dashboard-weak-mode-map
  "Weak notes"
  :parent gnosis-dashboard-common-map
  :description (lambda ()
                 (format "Weak notes (%s)"
                         (propertize (number-to-string
                                      (length gnosis-dashboard-weak-current-ids))
                                     'face 'gnosis-dashboard-value)))
  :group "Navigate"
  "RET" ("Visit note" gnosis-dashboard-nodes-visit)
  "q" ("Back" gnosis-dashboard-nodes-back)
  "t" ("Show themata links" gnosis-dashboard-nodes-show-themata-links)
  :group "Study"
  "p" ("Practice weak themata" gnosis-dashboard-weak-practice)
  "r" ("Review due weak themata" gnosis-dashboard-weak-review)
  "S" ("Topic study view" gnosis-dashboard-nodes-study))

(define-derived-mode gnosis-dashboard-weak-mode
  tabulated-list-mode "Gnosis Weak"
  "Major mode for the notes whose linked themata are weak."
  :keymap gnosis-dashboard-weak-mode-map
  :interactive nil
  (gnosis-dashboard--common-setup))

(defun gnosis-dashboard-output-weak (&optional node-ids)
  "Display weak notes, weakest first: those among NODE-IDS, or all.
A note is weak when a linked thema's weakness reaches
`gnosis-weak-threshold'; Weakness is its weakest thema's."
  (interactive)
  (let* ((database (gnosis--ensure-db))
         (entries (gnosis-dashboard-weak--entries node-ids))
         (width (window-width)))
    (pop-to-buffer-same-window (gnosis-dashboard--buffer))
    (gnosis-dashboard-weak-mode)
    (setq gnosis-dashboard--database database
          gnosis-dashboard--current '(:type weak)
          tabulated-list-format
          `[("Note" ,(max 16 (/ width 3)) t :pad-right 2)
            ("Weak" 6 gnosis-dashboard-sort-count :right-align t :pad-right 2)
            ("Scored" 7 gnosis-dashboard-sort-count :right-align t :pad-right 2)
            ("Weakness" 8 gnosis-dashboard-sort-count :right-align t :pad-right 2)
            ("Weakest thema" 0 nil)])
    (tabulated-list-init-header)
    (setq tabulated-list-entries entries
          gnosis-dashboard-weak-current-ids (mapcar #'car entries))
    (gnosis-dashboard-table-print)))


(provide 'gnosis-dashboard-nodes)
;;; gnosis-dashboard-nodes.el ends here

;;; gnosis-dashboard.el --- Dashboard for Gnosis  -*- lexical-binding: t; -*-
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;; Copyright (C) 2023-2026  Free Software Foundation, Inc.

;; Author: Thanos Apollo <public@thanosapollo.org>
;; Keywords: extensions
;; URL: https://thanosapollo.org/projects/gnosis

;; Version: 0.0.1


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

;;; Code:

(require 'gnosis-dashboard-core)
(require 'gnosis-dashboard-themata)
(require 'gnosis-dashboard-tags)
(require 'gnosis-dashboard-nodes)

(declare-function gnosis-review-count-due "gnosis-review" ())
(declare-function gnosis-review-resume "gnosis-review" ())
(declare-function gnosis-study-topic "gnosis-study" (&optional node))
(declare-function gnosis-study-repair "gnosis-study" ())
(declare-function gnosis-practice-topic "gnosis-study"
                  (&optional nodes fwd back target validate))
(declare-function gnosis-weak-nodes "gnosis-weak" (&optional node-ids threshold today))
(defvar gnosis-weak-severe-threshold)
(autoload 'gnosis-inbox "gnosis-inbox" "Review agent drafts waiting in the inbox." t)
(autoload 'gnosis-inbox-count "gnosis-inbox")

(defface gnosis-face-dashboard-header
  '((t :inherit (bold font-lock-constant-face)))
  "Face for dashboard header.

Avoid using an increased height value as this messes up with
`gnosis-center-string' implementation"
  :group 'gnosis)

(defcustom gnosis-dashboard-show-menu nil
  "Whether opening the dashboard also opens its menu.
Its keys show on the dashboard itself; \\`?' opens the menu."
  :type 'boolean
  :group 'gnosis)

(defvar gnosis-dashboard-modules
  '(gnosis-dashboard-module-header
    gnosis-dashboard-module-today-stats
    gnosis-dashboard-module-average-rev
    gnosis-dashboard-module-pending
    gnosis-dashboard-module-keys)
  "Variables holding the dashboard's sections, top to bottom.
Each holds a function inserting its section at point, without a final
newline.  The first shows at once; the rest follow a single rule under
the title, separated from one another by blank lines.")

(defun gnosis-dashboard--count (n face)
  "N as text in FACE, or dimmed when zero."
  (propertize (if (floatp n) (format "%.2f" n) (number-to-string n))
              'face (if (zerop n) 'gnosis-dashboard-dim face)))

(defun gnosis-dashboard--center-line (line)
  "Center single dashboard LINE in the current window, preserving spacing."
  (if (string-blank-p line)
      ""
    (let ((padding (max 0 (/ (- (window-width) (string-width line)) 2))))
      (concat (make-string padding ?\s) line))))

(defun gnosis-dashboard--lines (&rest lines)
  "Insert LINES centered, one per line, without a final newline."
  (insert (mapconcat #'gnosis-dashboard--center-line lines "\n")))

(defvar gnosis-dashboard-module-header
  (lambda ()
    (insert "\n"
	    (gnosis-center-string
	     (format "%s" (propertize "Gnosis Dashboard" 'face
				      'gnosis-face-dashboard-header))))))

(defvar gnosis-dashboard-module-today-stats
  (lambda ()
    (let* ((activity (gnosis-study-activity))
           (total (plist-get activity :total)))
      (gnosis-dashboard--lines
       (format "Studied today: %s %s"
               (gnosis-dashboard--count total 'gnosis-dashboard-good)
               (if (= total 1) "attempt" "attempts"))
       (format "Scheduled: %s (New: %s) · Practice: %s"
               (gnosis-dashboard--count (plist-get activity :scheduled) 'gnosis-dashboard-value)
               (gnosis-dashboard--count (plist-get activity :new) 'gnosis-dashboard-new)
               (gnosis-dashboard--count (plist-get activity :practice) 'gnosis-dashboard-value))
       (format "Due themata: %s (Overdue: %s)"
               (gnosis-dashboard--count (gnosis-review-count-due) 'gnosis-dashboard-due)
               (gnosis-dashboard--count (gnosis-review-count-overdue)
                                        'gnosis-dashboard-overdue)))))
  "Today's study: attempts made, themata scheduled and due.")

(defvar gnosis-dashboard-module-average-rev
  (lambda ()
    (let ((streak (string-to-number
                   (gnosis-dashboard--streak
                    (cl-loop for (date total) in (gnosis-review-activity)
                             when (> total 0) collect date)))))
      (gnosis-dashboard--lines
       (format "Reviews per active day: %s"
               (gnosis-dashboard--count (float (gnosis-calculate-average-daily-reviews))
                                        'gnosis-dashboard-value))
       (format "Review streak: %s %s"
               (gnosis-dashboard--count streak 'gnosis-dashboard-good)
               (if (= streak 1) "day" "days")))))
  "Review averages and the current streak.")

(defun gnosis-dashboard--key-for (target)
  "The key the dashboard binds to TARGET, a command or a submenu's map.
Read live from the dashboard's active maps; nil when unbound."
  (where-is-internal
   (if (and (boundp target) (keymapp (symbol-value target)))
       (keymap-popup--enter-name 'gnosis-dashboard-mode-map target)
     target)
   (if (derived-mode-p 'gnosis-dashboard-mode)
       (current-active-maps)
     (list gnosis-dashboard-mode-map))
   t))

(defun gnosis-dashboard--key (target)
  "The key bound to TARGET as the dashboard shows keys, or nil."
  (when-let* ((key (gnosis-dashboard--key-for target)))
    (propertize (key-description key) 'face 'gnosis-dashboard-key)))

(defvar gnosis-dashboard-module-pending
  (lambda ()
    (require 'gnosis-weak)
    (let ((weak-nodes (gnosis-weak-nodes)))
      (gnosis-dashboard--lines
       (format "Inbox drafts: %s · Weak notes: %s"
               (gnosis-dashboard--count (gnosis-inbox-count) 'gnosis-dashboard-value)
               (gnosis-dashboard--count (length weak-nodes) 'gnosis-dashboard-due)))))
  "What waits for attention: agent drafts and weak notes.")

(defconst gnosis-dashboard--hints
  '(((gnosis-review . "review") (gnosis-study-topic . "study")
     (gnosis-practice-topic . "practice") (gnosis-dashboard-themata-map . "themata")
     (gnosis-dashboard-nodes-map . "nodes"))
    ((gnosis-inbox . "inbox") (gnosis-dashboard-output-weak . "weak")
     (gnosis-dashboard-history . "history") (gnosis-dashboard-menu . "menu")))
  "What the dashboard hints at: lines of (COMMAND-OR-MAP . WHAT).
Each shows with its key, read live; unbound ones are left out.")

(defun gnosis-dashboard--hint-line (hints)
  "HINTS, a list of (COMMAND-OR-MAP . WHAT), as one line."
  (mapconcat #'identity
             (cl-loop for (target . what) in hints
                      for key = (gnosis-dashboard--key target)
                      when key collect (concat key " " what))
             "   "))

(defvar gnosis-dashboard-module-keys
  (lambda ()
    (apply #'gnosis-dashboard--lines
           (mapcar #'gnosis-dashboard--hint-line gnosis-dashboard--hints)))
  "The dashboard's main keys.")

(defun gnosis-dashboard--insert-modules (modules)
  "Insert the sections of MODULES below the title.
Draws one rule before the first section and separates subsequent
sections with a blank line.  Each section starts at the beginning of a
line and leaves point at its last line's end."
  (let ((first t))
    (dolist (module modules)
      (if first
          (progn
            (gnosis-insert-separator)
            (insert "\n")
            (setq first nil))
        (insert "\n\n"))
      (funcall (symbol-value module)))))

(defun gnosis-dashboard--streak (dates)
  "Return current review streak number as a string.
DATES: Dates in the activity log, a list of YYYYMMDD integers."
  (let ((date-set (make-hash-table :test 'eql))
        (count 0))
    (dolist (d dates)
      (puthash d t date-set))
    (cl-loop for i from -1 downto -9999
             for d1 = (gnosis-date i)
             while (gethash (gnosis--date-to-int d1) date-set)
             do (cl-incf count))
    (when (gethash (gnosis--today-int) date-set)
      (cl-incf count))
    (number-to-string count)))

(defvar-keymap gnosis-dashboard-history-mode-map
  :doc "Keymap for recorded Gnosis study activity."
  :parent gnosis-dashboard-table-map
  "RET" #'gnosis-dashboard-history-details)

(define-derived-mode gnosis-dashboard-history-mode tabulated-list-mode "Gnosis History"
  "Browse scheduled daily aggregates and recorded practice sessions.
\\<gnosis-dashboard-history-mode-map>\\[gnosis-dashboard-history-details] shows practice evidence.
\\[revert-buffer] refreshes; \\[quit-window] returns to the previous view."
  (setq tabulated-list-format
        [("Date" 11 t)
         ("Attempts" 9 gnosis-dashboard-sort-total-themata)
         ("New" 5 (lambda (a b)
                    (< (string-to-number (aref (cadr a) 2))
                       (string-to-number (aref (cadr b) 2)))))
         ("Type" 17 t)
         ("Summary" 0 t)])
  (setq tabulated-list-sort-key '("Date" . t))
  (gnosis-dashboard--protect-rendering 'history)
  (add-hook 'tabulated-list-revert-hook #'gnosis-dashboard-history-refresh nil t)
  (tabulated-list-init-header))

(defun gnosis-dashboard--history-date (date)
  "Format logical DATE, a (YEAR MONTH DAY) list."
  (propertize (apply #'format "%04d/%02d/%02d" date) 'face 'org-date))

(defun gnosis-dashboard--history-entries (scheduled practice)
  "Format SCHEDULED daily rows and PRACTICE session plists as history rows."
  (append
   (mapcar
    (lambda (row)
      (list (car row)
            (vector (gnosis-dashboard--history-date (gnosis--int-to-date (car row)))
                    (number-to-string (nth 1 row)) (number-to-string (nth 2 row))
                    (propertize "Scheduled day" 'face 'font-lock-type-face)
                    "Daily aggregate")))
    scheduled)
   (mapcar
    (lambda (session)
      (list (cons 'practice (plist-get session :session-id))
            (vector
             (gnosis-dashboard--history-date
              (gnosis-date nil (cons (plist-get session :first-us) 1000000)))
             (number-to-string (plist-get session :attempts)) "—"
             (propertize "Practice session" 'face 'font-lock-type-face)
             (propertize
              (format "%s · %d distinct · %d voided"
                      (plist-get session :status) (plist-get session :unique)
                      (plist-get session :voids))
              'help-echo (plist-get session :session-id)))))
    practice)))

(defun gnosis-dashboard-history-refresh (&optional history)
  "Refresh study history, optionally using scheduled daily rows HISTORY.
Explicit refresh adopts the current database.  Preserve the selected row
and sort order; read effective counts again rather than replaying a snapshot."
  (interactive)
  (unless (and (derived-mode-p 'gnosis-dashboard-history-mode)
               (eq gnosis-dashboard--buffer-owner 'history)
               (not buffer-file-name))
    (user-error "Open Gnosis History first"))
  (let* ((database (gnosis--ensure-db))
         (entries
          (gnosis-sqlite-with-transaction database
            (gnosis-dashboard--history-entries
             (or history (gnosis-review-activity)) (gnosis-study-practice-history)))))
    (setq tabulated-list-entries entries
          tabulated-list--original-order nil
          gnosis-dashboard--database database)
    (gnosis-dashboard-table-print t)))

(defun gnosis-dashboard-history-details ()
  "Show recorded evidence for the practice session at point.
Display the selected session identity, not the current active session.
This is a read-only snapshot: close it and refresh History for later changes."
  (interactive)
  (unless (and (derived-mode-p 'gnosis-dashboard-history-mode)
               (eq gnosis-dashboard--buffer-owner 'history)
               (not buffer-file-name)
               (eq gnosis-dashboard--database gnosis-db))
    (user-error "History is stale; refresh it first"))
  (let ((id (tabulated-list-get-id)))
    (unless (eq (car-safe id) 'practice)
      (user-error "Select a practice session; scheduled rows are daily aggregates"))
    (let ((events (gnosis-study-practice-events (cdr id))))
      (unless events (user-error "Practice evidence was deleted; refresh History"))
      (with-help-window (generate-new-buffer "*Gnosis Practice Evidence*")
        (princ (propertize "Practice session\n" 'face 'bold))
        (princ (format "%s\n\n" (cdr id)))
        (princ "Recorded attempts; voided events do not count as studied.\n")
        (princ "Timestamps use the current local timezone.  No scheduling changes.\n\n")
        (dolist (event events)
          (princ (format "Attempt %d · Thema %d · %s · %s%s\n"
                         (nth 3 event) (nth 1 event)
                         (format-time-string "%Y-%m-%d %H:%M:%S.%6N %z"
                                             (cons (nth 4 event) 1000000))
                         (if (= (nth 5 event) 3) "Success" "Failure")
                         (if (nth 6 event) " (voided)" "")))
          (princ (format "  Event: %s\n" (car event)))
          (when (nth 6 event)
            (princ (format "  Correction: %s\n" (nth 6 event)))))))))

(defun gnosis-dashboard-history (&optional history)
  "Display study history, optionally using scheduled daily rows HISTORY.
Keep scheduled daily aggregates alongside typed practice-session entries.
Refuse to replace an unrelated buffer named *Gnosis History*."
  (interactive)
  (let ((buffer (gnosis-dashboard--buffer t)))
    (with-current-buffer buffer
      (unless (derived-mode-p 'gnosis-dashboard-history-mode)
        (gnosis-dashboard-history-mode))
      (setq gnosis-dashboard--buffer-owner 'history)
      (gnosis-dashboard-history-refresh history)
      (setq gnosis-dashboard--current '(:type history)))
    (pop-to-buffer buffer)))

(keymap-popup-define gnosis-dashboard-nodes-map
  "Nodes"
  :description "Nodes"
  :group "Nodes"
  "a" ("View all nodes" gnosis-dashboard-view-all-nodes)
  "t" ("View nodes by tag" gnosis-dashboard-nodes-search-by-tag)
  "i" ("View isolated nodes" gnosis-dashboard-view-isolated-nodes))

(keymap-popup-define gnosis-dashboard-themata-map
  "Themata"
  :description "Themata"
  :group "Themata"
  "a" ("View all themata" gnosis-dashboard-view-all-themata)
  "SPC" ("Search themata" gnosis-dashboard-suffix-query)
  "t" ("View by tags" gnosis-dashboard-view-by-tags)
  "T" ("View all tags" gnosis-dashboard-output-tags)
  "n" ("View new" gnosis-dashboard-themata-show-new)
  "o" ("Show orphaned" gnosis-dashboard-themata-show-orphaned))

(keymap-popup-define gnosis-dashboard-import-export-map
  "Import/Export"
  :description "Import/Export"
  :group "Import/Export"
  "e" ("Export themata" gnosis-export-db)
  "i" ("Import themata" gnosis-import-db)
  "I" ("Import Anki" gnosis-import-anki))

(keymap-popup-define gnosis-dashboard-maintenance-map
  "Maintenance"
  :description "Maintenance"
  :group "Maintenance"
  "s" ("Sync nodes" gnosis-nodes-db-sync)
  "S" ("Rebuild nodes" gnosis-dashboard-rebuild-nodes)
  "l" ((lambda ()
         (let ((n gnosis-dashboard--link-issues))
           (if (null n)
               "Link health"
             (format "Link health %s"
                     (propertize
                      (format "[%d %s]" n
                              (if (= n 1) "issue" "issues"))
                      'face (if (zerop n) 'success 'warning))))))
       gnosis-links-check)
  "L" ("Link sync" gnosis-links-sync)
  "m" ("Monkeytype" gnosis-monkeytype-start))

(keymap-popup-define gnosis-dashboard-mode-map
  "Gnosis Dashboard"
  :description "Gnosis Dashboard"
  :group "Navigate"
  "n" ("Nodes" :keymap gnosis-dashboard-nodes-map)
  "t" ("Themata" :keymap gnosis-dashboard-themata-map)
  "H" ("History" gnosis-dashboard-history)
  :group "Actions"
  "r" ("Review" gnosis-review)
  "a" ("Add thema" gnosis-add-thema)
  "SPC" ("Search" gnosis-dashboard-search-thema)
  :group "Study"
  "s" ("Study topic" gnosis-study-topic)
  "p" ("Practice topics" gnosis-practice-topic)
  "w" ("Repair questions" gnosis-study-repair)
  "e" ("Exams" gnosis-exam)
  "R" ("Resume batch" gnosis-review-resume)
  :group "Attention"
  "i" ("Inbox drafts" gnosis-inbox)
  "W" ("Weak notes" gnosis-dashboard-output-weak)
  :group "More"
  "x" ("Import/Export" :keymap gnosis-dashboard-import-export-map)
  "!" ("Maintenance" :keymap gnosis-dashboard-maintenance-map))

(defun gnosis-dashboard-menu ()
  "Show the dashboard's menu."
  (interactive)
  (keymap-popup gnosis-dashboard-mode-map))

(keymap-set gnosis-dashboard-mode-map "?" #'gnosis-dashboard-menu)

(define-derived-mode gnosis-dashboard-mode
  tabulated-list-mode "Gnosis Dashboard"
  "Major mode for displaying Gnosis dashboard."
  :keymap gnosis-dashboard-mode-map
  :interactive nil
  (gnosis-dashboard--common-setup))

(defun gnosis-dashboard-enable-mode ()
  "Enable `gnosis-dashboard-mode' if not already in a dashboard mode."
  (when (and (eq gnosis-dashboard--buffer-owner 'dashboard)
             (not buffer-file-name)
	     (not (or (derived-mode-p 'gnosis-dashboard-mode) (gnosis-dashboard--view))))
    (gnosis-dashboard-mode)))

(defun gnosis-dashboard--compute-link-issues ()
  "Start an incremental automatic link count for this dashboard.
Keep the badge unknown until a complete, unchanged database scan finishes.
The explicit `gnosis-links-check' report remains synchronous."
  (unless buffer-file-name
    (when (timerp gnosis-dashboard--timer)
      (cancel-timer gnosis-dashboard--timer))
    (setq gnosis-dashboard--link-issues nil
          gnosis-dashboard--link-audit (gnosis--link-audit-new))
    (setq gnosis-dashboard--timer
          (run-with-timer
           0.01 nil #'gnosis-dashboard--link-audit-chunk
           (current-buffer) gnosis-dashboard--load-generation
           gnosis-dashboard--database gnosis-dashboard--link-audit
           (gnosis--link-audit-revision gnosis-dashboard--database)))))

(defun gnosis-dashboard--link-audit-chunk (buffer generation db audit revision)
  "Continue BUFFER's AUDIT only for GENERATION, DB and REVISION.
Each callback reads one bounded page, then yields to the command loop.
Check the captured content identity before and after reading: text and
indexes read in different callbacks must belong to the same database
revision.  Restart after a write, without publishing a partial count."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (when (and (not buffer-file-name)
                 (eq major-mode 'gnosis-dashboard-mode)
                 (= generation gnosis-dashboard--load-generation)
                 (eq db gnosis-db) (eq db gnosis-dashboard--database)
                 (eq audit gnosis-dashboard--link-audit)
                 (gnosis-sqlite-live-p db))
        (setq gnosis-dashboard--timer nil)
        (if (not (equal revision (gnosis--link-audit-revision db)))
            (gnosis-dashboard--compute-link-issues)
          (let ((done (gnosis--link-audit-page db audit)))
            (cond
             ((not (equal revision (gnosis--link-audit-revision db)))
              (gnosis-dashboard--compute-link-issues))
             (done
              (setq gnosis-dashboard--link-issues (plist-get audit :count)
                    gnosis-dashboard--link-audit nil))
             (t
              (setq gnosis-dashboard--timer
                    (run-with-timer
                     0.01 nil #'gnosis-dashboard--link-audit-chunk
                     buffer generation db audit revision))))))))))

(defun gnosis-dashboard--load-stats (buffer marker generation)
  "Load dashboard statistics into BUFFER at MARKER position.
GENERATION prevents stale updates when the user navigates away."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (when (and (not buffer-file-name)
                 (eq major-mode 'gnosis-dashboard-mode)
                 (= generation gnosis-dashboard--load-generation)
                 (eq gnosis-dashboard--database gnosis-db))
        (let ((inhibit-read-only t))
          (delete-region marker (point-max))
          (goto-char marker)
          (gnosis-dashboard--insert-modules (cdr gnosis-dashboard-modules))
          (goto-char (point-min)))
        (setq gnosis-dashboard--timer
              (run-with-idle-timer
               0.5 nil
               (lambda ()
                 (when (buffer-live-p buffer)
                   (with-current-buffer buffer
                     (when (and (not buffer-file-name)
                                (eq major-mode 'gnosis-dashboard-mode)
                                (= generation gnosis-dashboard--load-generation)
                                (eq gnosis-dashboard--database gnosis-db))
                       (setq gnosis-dashboard--timer nil)
                       (gnosis-dashboard--compute-link-issues)))))))))))

;;;###autoload
(defun gnosis-dashboard ()
  "Launch gnosis dashboard.
Refuse to replace unrelated buffers named `gnosis-dashboard-buffer-name'."
  (interactive)
  (let* ((buffer (gnosis-dashboard--buffer))
         (inhibit-read-only t))
    (with-current-buffer buffer
      (erase-buffer)
      (gnosis-dashboard-mode)
      (setq gnosis-dashboard--history nil
            gnosis-dashboard--database (gnosis--ensure-db))
      ;; Show header immediately
      (funcall (symbol-value (car gnosis-dashboard-modules)))
      (let ((stats-start (point-marker))
            (gen gnosis-dashboard--load-generation))
        (insert "\n" (gnosis-center-string "Loading statistics..."))
        (pop-to-buffer-same-window buffer)
        (goto-char (point-min))
        (gnosis-dashboard-enable-mode)
        ;; Defer expensive stats modules
        (setq gnosis-dashboard--timer
              (run-with-timer gnosis-dashboard-timer-delay nil
                              #'gnosis-dashboard--load-stats
                              buffer stats-start gen)))
      (when gnosis-dashboard-show-menu
        (keymap-popup gnosis-dashboard-mode-map)))))

(provide 'gnosis-dashboard)
;;; gnosis-dashboard.el ends here


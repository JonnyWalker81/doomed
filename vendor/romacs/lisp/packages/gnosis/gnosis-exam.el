;;; gnosis-exam.el --- Exam-date retention ramp and coverage  -*- lexical-binding: t; -*-
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;; Copyright (C) 2026  Free Software Foundation, Inc.

;; Author: Thanos Apollo <public@thanosapollo.org>
;; Keywords: extensions
;; URL: https://git.thanosapollo.org/gnosis
;; Version: 0.0.1

;; This program is free software; you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation, either version 3 of the License, or
;; (at your option) any later version.

;;; Commentary:

;; An exam is a name, a date and a tag selection.  For themata in its
;; scope, scheduled reviews accepted before the exam use a desired
;; retention that ramps linearly from the active baseline toward the
;; exam's target over `gnosis-exam-ramp-days', and that is raised
;; further when needed so the next due day falls before the exam.
;;
;; The retention actually used is recorded through an immutable
;; `scheduler_config' row (on a 0.001 grid), so review events stay
;; replayable without knowing exam plans.  Exam plans never rewrite
;; existing due dates or history.
;;
;; Two exceptions are inherent: a review on the day before the exam is
;; due on exam day at the earliest, and an item so stable that even
;; 0.999 schedules it after the exam stays due later (it is then
;; predicted above 99.9% on exam day).  Targets are therefore bounded by
;; the 0.999 grid top.
;;
;; The coverage view partitions each exam's scope into unseen, due,
;; review scheduled before the exam, at risk (no review planned before
;; the exam and predicted below target there without further review)
;; and on track.  RET reviews due work first, then at-risk items not
;; already reviewed today.

;;; Code:

(require 'cl-lib)
(require 'seq)
(require 'subr-x)
(require 'gnosis-db)
(require 'gnosis-fsrs)
(require 'gnosis-sqlite)

(defvar gnosis-nodes-dir)
(declare-function gnosis-org-get-file-info "gnosis-org" (filename))
(declare-function gnosis-review-loop "gnosis-review"
                  (collector &optional mode target validate))
(declare-function gnosis-review--session-target "gnosis-review" ())
(declare-function gnosis-get-tags--unique "gnosis-tags" ())
(declare-function gnosis-tags-filter-prompt "gnosis-tags" (&optional tags))
(declare-function gnosis-study-read-topics "gnosis-study" ())
(declare-function org-read-date "org"
                  (&optional with-time to-time from-string prompt
                             default-time default-input inactive))

(defgroup gnosis-exam nil
  "Exam-date scheduling and coverage."
  :group 'gnosis)

(defcustom gnosis-exam-default-target 0.95
  "Desired retention reached on the day before a new exam."
  :type 'number)

(defcustom gnosis-exam-ramp-days 30
  "Days before an exam over which retention ramps toward its target."
  :type 'natnum)

(defcustom gnosis-exam-unseen-buffer-days 7
  "Days before an exam by which every unseen thema should be seen once.
Used to compute daily new-card pacing in `gnosis-exam-coverage'."
  :type 'natnum)

(defcustom gnosis-exam-batch-size 40
  "Maximum themata in one coverage batch, or nil for no limit.
Short batches keep reviews quick; start the next batch with one key."
  :type '(choice (const :tag "No limit" nil) natnum))

(defconst gnosis-exam--grid 1000
  "Exam retention resolution: 1/1000.  Bounds new config rows.")

;;; Pure scheduling core

(defun gnosis-exam--day-number (day)
  "Return an absolute day number for YYYYMMDD integer DAY."
  (let ((date (gnosis--int-to-date day)))
    (time-to-days (encode-time 0 0 12 (nth 2 date) (nth 1 date) (nth 0 date)))))

(defun gnosis-exam-days-until (day exam-day)
  "Return calendar days from YYYYMMDD DAY until YYYYMMDD EXAM-DAY."
  (- (gnosis-exam--day-number exam-day) (gnosis-exam--day-number day)))

(defun gnosis-exam-ramp (base target days-left &optional ramp-days)
  "Return ramped retention for DAYS-LEFT before an exam.
Rise linearly from BASE, RAMP-DAYS (default `gnosis-exam-ramp-days')
before the day preceding the exam, to TARGET on that day.  Never return
less than BASE."
  (let* ((ramp-days (max 1 (or ramp-days gnosis-exam-ramp-days)))
         (progress (min 1.0 (max 0.0 (- 1.0 (/ (float (1- days-left)) ramp-days))))))
    (max base (+ base (* (- target base) progress)))))

(defun gnosis-exam--calendar-interval (stability retention)
  "Return the scheduler's calendar interval for STABILITY at RETENTION."
  (max 1 (round (romacs-fsrs-interval nil stability retention))))

(defun gnosis-exam-retention (base stability days-left target &optional ramp-days)
  "Return exam retention for a review DAYS-LEFT before an exam, or nil.
BASE is the active desired retention, STABILITY the post-review FSRS
stability (independent of retention) and TARGET the exam target.  The
result is the smallest 0.001 grid value at least the ramp (see
`gnosis-exam-ramp' with RAMP-DAYS) whose interval keeps the next due day
before the exam.  It stops at 0.999: an item still due later is then
predicted above 99.9% on exam day.  Return nil when BASE already
satisfies both, or when the exam is not in the future."
  (when (> days-left 0)
    (let* ((ramp (gnosis-exam-ramp base target days-left ramp-days))
           (cap (max 1 (1- days-left)))
           (fits (lambda (step)
                   (<= (gnosis-exam--calendar-interval
                        stability (/ step (float gnosis-exam--grid)))
                       cap))))
      (unless (and (<= ramp base)
                   (<= (gnosis-exam--calendar-interval stability base) cap))
        (let* ((top (1- gnosis-exam--grid))
               (low (min top (max 1 (ceiling (- (* (max base ramp) gnosis-exam--grid)
                                                 1e-6)))))
               (high top))
          ;; Intervals shrink as retention rises: find the first fitting step.
          (if (funcall fits low)
              (setq high low)
            (while (< (1+ low) high)
              (let ((mid (/ (+ low high) 2)))
                (if (funcall fits mid) (setq high mid) (setq low mid)))))
          (let ((retention (/ high (float gnosis-exam--grid))))
            (and (> retention base) retention)))))))

(defun gnosis-exam-in-scope-p (tags exam-tags)
  "Return non-nil when thema TAGS fall in EXAM-TAGS (INCLUDE . EXCLUDE).
Empty INCLUDE selects every thema; any EXCLUDE tag removes it."
  (and (or (null (car exam-tags))
           (seq-intersection tags (car exam-tags)))
       (not (seq-intersection tags (cdr exam-tags)))))

(defun gnosis-exam-predicted-retention (stability last-review-day exam-day)
  "Return predicted recall on EXAM-DAY from STABILITY and LAST-REVIEW-DAY.
Return nil when memory state is unknown."
  (when (and stability last-review-day)
    (romacs-fsrs-retrievability
     nil stability (max 0 (gnosis-exam-days-until last-review-day exam-day)))))

(defun gnosis-exam-unseen-pace (unseen-count today exam-day &optional buffer-days)
  "Return new cards/day needed to see UNSEEN-COUNT cards before EXAM-DAY.
Target seeing every unseen card BUFFER-DAYS (default
`gnosis-exam-unseen-buffer-days') before EXAM-DAY, starting from TODAY.
Return 0 when UNSEEN-COUNT is 0, nil when EXAM-DAY is not in the future,
or UNSEEN-COUNT when already within BUFFER-DAYS of the exam."
  (let* ((buffer (max 0 (or buffer-days gnosis-exam-unseen-buffer-days)))
         (days-left (gnosis-exam-days-until today exam-day))
         (window (- days-left buffer)))
    (cond
     ((<= unseen-count 0) 0)
     ((<= days-left 0) nil)
     ((<= window 0) unseen-count)
     (t (ceiling unseen-count window)))))

(defun gnosis-exam-coverage (rows today exam-day target &optional buffer-days)
  "Return coverage plist for scheduler ROWS on TODAY before EXAM-DAY.
Each row is (ID REPS DUE-DAY STABILITY LAST-REVIEW-DAY).  The buckets
partition the rows:
  :unseen     never reviewed;
  :due        seen and due by TODAY;
  :scheduled  next review already scheduled before EXAM-DAY;
  :at-risk    no review scheduled before EXAM-DAY, and recall on
              EXAM-DAY without further review is predicted below
              TARGET or unknown; lowest prediction first;
  :on-track   the remaining seen themata.
:reviewed-today lists at-risk IDs already reviewed on TODAY.
:new-per-day is the daily new-card rate needed to see every unseen card
:pace-buffer-days (default `gnosis-exam-unseen-buffer-days') before
EXAM-DAY.  Nothing here assumes the outcome of a future review."
  (let (unseen due scheduled risk on-track fresh)
    (pcase-dolist (`(,id ,reps ,due-day ,stability ,last) rows)
      (cond
       ((zerop reps) (push id unseen))
       ((<= due-day today) (push id due))
       ((< due-day exam-day) (push id scheduled))
       (t
        (let ((r (gnosis-exam-predicted-retention stability last exam-day)))
          (if (and r (>= r target))
              (push id on-track)
            (push (cons id (or r -1.0)) risk)
            (when (and last (>= last today)) (push id fresh)))))))
    (let* ((unseen-list (nreverse unseen))
           (buffer (max 0 (or buffer-days gnosis-exam-unseen-buffer-days))))
      (list :total (length rows)
            :unseen unseen-list
            :due (nreverse due)
            :scheduled (nreverse scheduled)
            :at-risk (mapcar #'car (sort (nreverse risk)
                                         (lambda (a b) (< (cdr a) (cdr b)))))
            :on-track (nreverse on-track)
            :reviewed-today (nreverse fresh)
            :new-per-day (gnosis-exam-unseen-pace
                          (length unseen-list) today exam-day buffer)
            :pace-buffer-days buffer))))

(defun gnosis-exam-cram-ids (coverage &optional limit)
  "Return the default batch from COVERAGE: due, then at risk.
At-risk themata already reviewed today are left out, so a batch never
repeats today's work.  Keep at most LIMIT IDs when LIMIT is non-nil."
  (let* ((fresh (plist-get coverage :reviewed-today))
         (ids (append (plist-get coverage :due)
                      (seq-remove (lambda (id) (memq id fresh))
                                  (plist-get coverage :at-risk)))))
    (if (and limit (> (length ids) limit)) (seq-take ids limit) ids)))

;;; Storage

(defun gnosis-exam--nodes-table-p (db)
  "Return non-nil when DB has the schema-13 `exam_nodes' table."
  (and (sqlite-select
        db "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'exam_nodes'")
       t))

(defun gnosis-exam--normalize-nodes (nodes)
  "Validate and return deduplicated sorted list of Org node IDs for NODES."
  (let ((list (if (stringp nodes) (list nodes) nodes)))
    (unless (and (listp list)
                 (cl-every (lambda (id) (and (stringp id) (not (string-blank-p id)))) list))
      (user-error "Exam nodes must be a list of nonempty Org node IDs"))
    (sort (delete-dups (copy-sequence list)) #'string<)))

(defun gnosis-exam--stored-nodes (db exam-id)
  "Return sorted list of Org node IDs stored for EXAM-ID in DB."
  (when (gnosis-exam--nodes-table-p db)
    (mapcar #'car
            (gnosis-sqlite-select
             db "SELECT node_id FROM exam_nodes WHERE exam_id = ? ORDER BY node_id"
             (list exam-id)))))

(defun gnosis-exam--node-level (level)
  "Return integer heading LEVEL for a `nodes.level' value."
  (string-to-number (format "%s" (or level 0))))

(defun gnosis-exam--file-structure (file cache)
  "Return cached Org structure plist for FILE in CACHE, or `:none'.
The plist holds `:parents', `:children', and authored `:links' tables
parsed directly from FILE so structural hierarchy never guesses from
heading title prefixes."
  (or (gethash file cache)
      (let* ((path (and (stringp file) (not (string-empty-p file))
                        (boundp 'gnosis-nodes-dir) (stringp gnosis-nodes-dir)
                        (expand-file-name file gnosis-nodes-dir)))
             (info (when (and path (file-regular-p path))
                     (require 'gnosis-org)
                     (ignore-errors (gnosis-org-get-file-info path))))
             (val (if (not info)
                      :none
                    (let ((parents (make-hash-table :test #'equal))
                          (children (make-hash-table :test #'equal))
                          (links (make-hash-table :test #'equal)))
                      (dolist (item (butlast info 2))
                        (let ((id (plist-get item :id))
                              (master (plist-get item :master)))
                          (when (and (stringp id) (stringp master))
                            (puthash id master parents)
                            (push id (gethash master children)))))
                      (dolist (link (car (last (butlast info))))
                        (when (and (stringp (car link)) (stringp (cdr link)))
                          (push (car link) (gethash (cdr link) links))))
                      (list :parents parents :children children :links links)))))
        (puthash file val cache))))

(defun gnosis-exam--structural-parent (db nid file level cache)
  "Return the structural parent ID of NID in FILE using CACHE, or nil.
Prefer the Org file's parsed `:master' hierarchy; when FILE is absent on
disk, fall back to same-file `node_links' parent edges or a file root."
  (let ((struct (gnosis-exam--file-structure file cache)))
    (if (not (eq struct :none))
        (gethash nid (plist-get struct :parents))
      (let ((nl (gnosis-exam--node-level level)))
        (when (> nl 0)
          (or (caar (sort
                     (cl-loop for (pid plevel) in
                              (gnosis-sqlite-select
                               db "SELECT n.id, n.level
                                     FROM node_links l
                                     JOIN nodes n ON n.id = l.dest
                                    WHERE l.source = ? AND n.file = ?"
                               (list nid file))
                              for pl = (gnosis-exam--node-level plevel)
                              when (< pl nl)
                              collect (list pid pl))
                     (lambda (a b)
                       (or (> (nth 1 a) (nth 1 b))
                           (and (= (nth 1 a) (nth 1 b))
                                (string< (car a) (car b)))))))
              (cl-loop for (pid plevel) in
                       (gnosis-sqlite-select
                        db "SELECT id, level FROM nodes WHERE file = ? ORDER BY id"
                        (list file))
                       when (and (not (equal pid nid))
                                 (zerop (gnosis-exam--node-level plevel)))
                       return pid)))))))

(defun gnosis-exam--node-ancestors (db nid cache)
  "Return hash table of structural ancestor IDs of NID in DB using CACHE."
  (let ((ancestors (make-hash-table :test #'equal))
        (cur nid))
    (while cur
      (let* ((info (car (gnosis-sqlite-select
                         db "SELECT file, level FROM nodes WHERE id = ?"
                         (list cur))))
             (parent (and info
                          (gnosis-exam--structural-parent
                           db cur (nth 0 info) (nth 1 info) cache))))
        (if (and parent (not (gethash parent ancestors)))
            (progn (puthash parent t ancestors)
                   (setq cur parent))
          (setq cur nil))))
    ancestors))

(defun gnosis-exam--node-children (db nid cache)
  "Return direct structural children and non-ancestor forward links of NID."
  (let* ((info (car (gnosis-sqlite-select
                     db "SELECT file, level FROM nodes WHERE id = ?"
                     (list nid))))
         (file (nth 0 info))
         (nl (and info (gnosis-exam--node-level (nth 1 info))))
         (struct (and file (gnosis-exam--file-structure file cache)))
         (ancestors (gnosis-exam--node-ancestors db nid cache))
         (children
          (cond
           ((and struct (not (eq struct :none)))
            (gethash nid (plist-get struct :children)))
           (info
            (cl-loop for (cid clevel) in
                     (gnosis-sqlite-select
                      db "SELECT id, level FROM nodes WHERE file = ?"
                      (list file))
                     when (and (not (equal cid nid))
                               (> (gnosis-exam--node-level clevel) nl)
                               (equal nid (gnosis-exam--structural-parent
                                           db cid file clevel cache)))
                     collect cid))))
         (raw-links
          (if (and struct (not (eq struct :none)))
              (gethash nid (plist-get struct :links))
            (mapcar #'car
                    (gnosis-sqlite-select
                     db "SELECT dest FROM node_links WHERE source = ?"
                     (list nid)))))
         (linked (cl-remove-if (lambda (dest) (gethash dest ancestors))
                               raw-links)))
    (append children linked)))

(defun gnosis-exam--single-subtree (db root cache)
  "Return list of node IDs in the syllabus subtree rooted at single ROOT."
  (let ((visited (make-hash-table :test #'equal))
        (blocked (gnosis-exam--node-ancestors db root cache))
        (queue (list root)))
    (puthash root t visited)
    (while queue
      (dolist (next (gnosis-exam--node-children db (pop queue) cache))
        (when (and (stringp next)
                   (not (gethash next visited))
                   (not (gethash next blocked)))
          (puthash next t visited)
          (push next queue))))
    (hash-table-keys visited)))

(defun gnosis-exam-subtree-nodes (db root-ids)
  "Return sorted union of Org node IDs in the subtrees rooted at ROOT-IDS in DB.
Compute each root's subtree independently before taking their union,
traversing structural heading children and non-ancestor `node_links' edges."
  (let ((roots (gnosis-exam--normalize-nodes root-ids))
        (cache (make-hash-table :test #'equal)))
    (when roots
      (sort (delete-dups
             (cl-loop for root in roots
                      append (gnosis-exam--single-subtree db root cache)))
            #'string<))))

(defun gnosis-exam-list (&optional db)
  "Return exams in DB as plists ordered by date and name."
  (let* ((db (or db (gnosis--ensure-db)))
         (node-map (make-hash-table :test #'eql)))
    (when (gnosis-exam--nodes-table-p db)
      (pcase-dolist (`(,eid ,nid)
                     (gnosis-sqlite-select
                      db "SELECT exam_id, node_id FROM exam_nodes ORDER BY exam_id, node_id"))
        (puthash eid (append (gethash eid node-map) (list nid)) node-map)))
    (mapcar (lambda (row)
              (let ((nodes (gethash (nth 0 row) node-map)))
                (append (list :id (nth 0 row) :name (nth 1 row) :exam-day (nth 2 row)
                              :target (nth 3 row) :tags (nth 4 row))
                        (when nodes (list :nodes nodes)))))
            (gnosis-sqlite-select
             db "SELECT id, name, exam_day, target_retention, tags FROM exams
                  ORDER BY exam_day, name"))))

(defun gnosis-exam--validate (name exam-day target tags)
  "Validate NAME, EXAM-DAY, TARGET and TAGS before a write."
  (unless (and (stringp name) (not (string-blank-p name)))
    (user-error "Exam name must be nonempty"))
  (unless (and (integerp exam-day)
               (equal (gnosis--int-to-date exam-day)
                      (let ((d (decode-time
                                (encode-time 0 0 12 (% exam-day 100)
                                             (% (/ exam-day 100) 100)
                                             (/ exam-day 10000)))))
                        (list (nth 5 d) (nth 4 d) (nth 3 d)))))
    (user-error "Exam date must be a valid YYYYMMDD day"))
  (unless (and (gnosis-fsrs--finite-number-p target)
               (< 0 target)
               (<= target (/ (1- gnosis-exam--grid) (float gnosis-exam--grid))))
    (user-error "Exam target retention must be above 0 and at most %s"
                (/ (1- gnosis-exam--grid) (float gnosis-exam--grid))))
  (unless (and (consp tags) (cl-every #'stringp (car tags))
               (listp (cdr tags)) (cl-every #'stringp (cdr tags)))
    (user-error "Exam tags must be (INCLUDE . EXCLUDE) string lists")))

(defun gnosis-exam--replace-nodes (db id nodes)
  "Replace stored `exam_nodes' rows for exam ID in DB with NODES."
  (when (gnosis-exam--nodes-table-p db)
    (gnosis-sqlite-execute db "DELETE FROM exam_nodes WHERE exam_id = ?" (list id))
    (dolist (node nodes)
      (gnosis-sqlite-execute db "INSERT INTO exam_nodes VALUES (?, ?)"
                             (list id node)))))

(defun gnosis-exam-save (name exam-day tags &optional target db nodes)
  "Create or replace exam NAME on EXAM-DAY over TAGS in DB.
TAGS is (INCLUDE . EXCLUDE); TARGET defaults to the existing exam's
target or `gnosis-exam-default-target'.  Optional NODES is an Org node ID
or list of Org node IDs scoping the exam to those syllabus subtrees in
addition to TAGS.  Return the exam ID."
  (let* ((db (or db (gnosis--ensure-db)))
         (existing (car (gnosis-sqlite-select
                         db "SELECT id, target_retention FROM exams WHERE name = ?"
                         (list name))))
         (target (or target (cadr existing) gnosis-exam-default-target))
         (nodes (gnosis-exam--normalize-nodes nodes)))
    (gnosis-exam--validate name exam-day target tags)
    (gnosis-sqlite-with-transaction db
      (let ((id (if existing
                    (progn
                      (gnosis-sqlite-execute
                       db "UPDATE exams SET exam_day = ?, target_retention = ?, tags = ?
                            WHERE id = ?"
                       (list exam-day target tags (car existing)))
                      (car existing))
                  (let ((next (1+ (or (caar (gnosis-sqlite-select db "SELECT MAX(id) FROM exams")) 0))))
                    (gnosis-sqlite-execute db "INSERT INTO exams VALUES (?, ?, ?, ?, ?)"
                                           (list next name exam-day target tags))
                    next))))
        (gnosis-exam--replace-nodes db id nodes)
        id))))

(defun gnosis-exam-delete (id &optional db)
  "Delete exam ID from DB.  Schedules and review history are unchanged."
  (gnosis-sqlite-execute (or db (gnosis--ensure-db))
                         "DELETE FROM exams WHERE id = ?" (list id)))

(defun gnosis-exam--write-exact (db sql exam &rest params)
  "Run SQL in DB on exactly the stored row equal to EXAM plist.
SQL ends in a WHERE clause matching every exam column; PARAMS precede
EXAM's columns.  Refuse without writing unless one row changed and
stored nodes match EXAM."
  (gnosis-sqlite-with-transaction db
    (unless (equal (plist-get exam :nodes)
                   (gnosis-exam--stored-nodes db (plist-get exam :id)))
      (user-error "Exam %s changed; press g to refresh.  Nothing was written"
                  (plist-get exam :name)))
    (unless (eql 1 (gnosis-sqlite-execute
                    db sql (append params
                                   (list (plist-get exam :id) (plist-get exam :name)
                                         (plist-get exam :exam-day) (plist-get exam :target)
                                         (plist-get exam :tags)))))
      (user-error "Exam %s changed; press g to refresh.  Nothing was written"
                  (plist-get exam :name)))))

(defun gnosis-exam--write-target (exam target db)
  "Set TARGET on the row equal to EXAM in DB, changing nothing else."
  (gnosis-exam--validate (plist-get exam :name) (plist-get exam :exam-day)
                         target (plist-get exam :tags))
  (gnosis-exam--write-exact
   db "UPDATE exams SET target_retention = ?
        WHERE id = ? AND name = ? AND exam_day = ? AND target_retention = ? AND tags = ?"
   exam target))

(defun gnosis-exam--write-nodes (exam nodes db)
  "Set syllabus NODES on the row equal to EXAM in DB."
  (let ((normalized (gnosis-exam--normalize-nodes nodes)))
    (gnosis-sqlite-with-transaction db
      (gnosis-exam--write-exact
       db "UPDATE exams SET name = name
            WHERE id = ? AND name = ? AND exam_day = ? AND target_retention = ? AND tags = ?"
       exam)
      (gnosis-exam--replace-nodes db (plist-get exam :id) normalized))))

(defun gnosis-exam--write-delete (exam db)
  "Delete the row equal to EXAM from DB."
  (gnosis-exam--write-exact
   db "DELETE FROM exams
        WHERE id = ? AND name = ? AND exam_day = ? AND target_retention = ? AND tags = ?"
   exam))

(defun gnosis-exam-review-retention (db thema-id review-day base stability)
  "Return exam retention for THEMA-ID reviewed on REVIEW-DAY in DB, or nil.
BASE is the active retention and STABILITY the post-review stability.
Take the most demanding of all future exams in scope."
  (let ((exams (and (sqlite-select
                     db "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'exams'")
                    ;; Validated pre-12 fixtures have no exam plans.
                    (gnosis-sqlite-select
                     db "SELECT id, exam_day, target_retention, tags FROM exams
                          WHERE exam_day > ?" (list review-day)))))
    (when exams
      (let* ((tags (mapcar #'car (gnosis-sqlite-select
                                  db "SELECT tag FROM thema_tag WHERE thema_id = ?"
                                  (list thema-id))))
             (links-loaded nil)
             (links nil))
        (cl-loop for (exam-id exam-day target exam-tags) in exams
                 for exam-nodes = (gnosis-exam--stored-nodes db exam-id)
                 for in-nodes = (or (null exam-nodes)
                                    (progn
                                      (unless links-loaded
                                        (setq links-loaded t
                                              links (mapcar #'car
                                                            (gnosis-sqlite-select
                                                             db "SELECT dest FROM thema_links WHERE source = ?"
                                                             (list thema-id)))))
                                      (and links
                                           (seq-intersection
                                            links (gnosis-exam-subtree-nodes db exam-nodes)))))
                 for retention = (and in-nodes
                                      (gnosis-exam-in-scope-p tags exam-tags)
                                      (gnosis-exam-retention
                                       base stability
                                       (gnosis-exam-days-until review-day exam-day)
                                       target))
                 when retention maximize retention)))))

(defun gnosis-exam-scope-rows (exam-tags &optional db exam-nodes)
  "Return unsuspended scheduler rows for EXAM-TAGS and EXAM-NODES in DB.
Rows are (ID REPS DUE-DAY STABILITY LAST-REVIEW-DAY)."
  (let* ((db (or db (gnosis--ensure-db)))
         (include (car exam-tags))
         (exclude (cdr exam-tags))
         (marks (lambda (items) (mapconcat (lambda (_) "?") items ",")))
         (tag-where
          (concat
           (when include
             (format " AND EXISTS (SELECT 1 FROM thema_tag AS t
                       WHERE t.thema_id = s.thema_id AND t.tag IN (%s))"
                     (funcall marks include)))
           (when exclude
             (format " AND NOT EXISTS (SELECT 1 FROM thema_tag AS t
                       WHERE t.thema_id = s.thema_id AND t.tag IN (%s))"
                     (funcall marks exclude)))))
         (tag-params (append include exclude)))
    (if (null exam-nodes)
        (gnosis-sqlite-select
         db (concat "SELECT s.thema_id, s.reps, s.due_day, s.stability, s.last_review_day
                       FROM scheduler_state AS s
                      WHERE s.suspended = 0"
                    tag-where
                    " ORDER BY s.thema_id")
         tag-params)
      (let* ((subtree (gnosis-exam-subtree-nodes db exam-nodes))
             (linked (and subtree
                          (delete-dups
                           (mapcar #'car
                                   (gnosis-sqlite-select-batch
                                    db "SELECT source FROM thema_links WHERE dest IN (%s)"
                                    subtree))))))
        (when linked
          (let ((rows (gnosis-sqlite-select-batch
                       db (concat "SELECT s.thema_id, s.reps, s.due_day, s.stability, s.last_review_day
                                     FROM scheduler_state AS s
                                    WHERE s.suspended = 0"
                                  tag-where
                                  " AND s.thema_id IN (%s)")
                       linked tag-params)))
            (sort rows (lambda (a b) (< (car a) (car b))))))))))

(defun gnosis-exam-exam-coverage (exam &optional db today buffer-days)
  "Return coverage for EXAM plist in DB on TODAY with optional BUFFER-DAYS."
  (gnosis-exam-coverage (gnosis-exam-scope-rows (plist-get exam :tags) db
                                                (plist-get exam :nodes))
                        (or today (gnosis--today-int))
                        (plist-get exam :exam-day) (plist-get exam :target)
                        buffer-days))

;;;###autoload
(defun gnosis-exam-status (&optional db today)
  "Return one count plist per exam in DB on TODAY, for agents and tools.
Keys: :name :exam-day :days-left :target :total :unseen :due :scheduled
:at-risk :on-track; the buckets partition :total (see
`gnosis-exam-coverage').  Counts only; read-only."
  (let ((db (or db (gnosis--ensure-db)))
        (today (or today (gnosis--today-int))))
    (mapcar (lambda (exam)
              (let ((coverage (gnosis-exam-exam-coverage exam db today)))
                (append (list :name (plist-get exam :name)
                              :exam-day (plist-get exam :exam-day)
                              :days-left (gnosis-exam-days-until today (plist-get exam :exam-day))
                              :target (plist-get exam :target)
                              :total (plist-get coverage :total))
                        (cl-loop for key in '(:unseen :due :scheduled :at-risk :on-track)
                                 append (list key (length (plist-get coverage key)))))))
            (gnosis-exam-list db))))

;;; Coverage view

(defface gnosis-exam-title '((t :inherit bold :height 1.1))
  "Exam names in the coverage view.")
;; Meanings, not syntax colours: a theme may draw its warning and error
;; alike (Matte Black's are both red), so neighbouring bar segments differ
;; in shade too (`gnosis-exam--segments').
(defface gnosis-exam-unseen '((t :inherit shadow))
  "Unseen bucket in the coverage view.")
(defface gnosis-exam-at-risk '((t :inherit error :weight bold))
  "At-risk bucket in the coverage view: recall at the exam is predicted
below target.")
(defface gnosis-exam-due '((t :inherit completions-common-part :weight normal))
  "Due bucket in the coverage view: routine review work to do now.
Uses a non-error accent face so due items never read as errors even in
themes whose `warning' shares red with `error'.")
(defface gnosis-exam-scheduled '((t :inherit default))
  "Review-scheduled-before-exam bucket in the coverage view: nothing to
do yet, so the theme's plain foreground.")
(defface gnosis-exam-on-track '((t :inherit font-lock-string-face))
  "On-track bucket in the coverage view.
Distinct in hue from `gnosis-exam-due' and `gnosis-exam-at-risk' across
light, dark, high-contrast and monochrome-accent themes.")

(defconst gnosis-exam-buffer-name "*Gnosis Exams*"
  "Name of the exam coverage buffer.")

(defvar-local gnosis-exam--database nil
  "Database rendered in this coverage buffer.")

(defvar-local gnosis-exam--view nil
  "Token for this coverage view's lifetime, or nil once retired.
A new token is issued only when the view adopts a database; file or
mode reassociation retires the view permanently.")

(defvar-local gnosis-exam--retired nil
  "Non-nil once this buffer stopped being an exam view.")

(defconst gnosis-exam--segments
  '((:due gnosis-exam-due ?█ "due")
    (:at-risk gnosis-exam-at-risk ?█ "at risk")
    (:scheduled gnosis-exam-scheduled ?▓ "scheduled before exam")
    (:on-track gnosis-exam-on-track ?▒ "on track")
    (:unseen gnosis-exam-unseen ?░ "unseen"))
  "Bar segments and legend buckets in identical left-to-right order:
coverage key, face, bar character and legend label.  Urgent buckets
\(`:due' and `:at-risk') draw solid blocks; quieter buckets use lighter
shades.")

(defun gnosis-exam--bar (coverage width)
  "Return a bar of WIDTH cells for the partitioned COVERAGE."
  (let ((total (max 1 (plist-get coverage :total)))
        (used 0)
        (last (caar (last gnosis-exam--segments))))
    (mapconcat
     (pcase-lambda (`(,key ,face ,char ,_label))
       (let ((cells (if (eq key last)
                        (- width used)
                      (round (* width (/ (float (length (plist-get coverage key)))
                                         total))))))
         (setq cells (max 0 (min cells (- width used))))
         (setq used (+ used cells))
         (propertize (make-string cells char) 'face face)))
     gnosis-exam--segments "")))

(defun gnosis-exam--date-string (day)
  "Return YYYY-MM-DD for YYYYMMDD DAY."
  (apply #'format "%04d-%02d-%02d" (gnosis--int-to-date day)))

(defun gnosis-exam--scope-string (tags &optional nodes db)
  "Return a short description of exam TAGS (INCLUDE . EXCLUDE) and NODES."
  (let* ((node-part
          (when nodes
            (let* ((db (or db (gnosis--ensure-db)))
                   (titles (mapcar (lambda (id)
                                     (or (caar (gnosis-sqlite-select
                                                db "SELECT title FROM nodes WHERE id = ?"
                                                (list id)))
                                         id))
                                   nodes)))
              (concat "subtree " (string-join titles ", ")))))
         (tag-part
          (when (or (car tags) (cdr tags) (not nodes))
            (concat
             (if (car tags) (string-join (car tags) ", ")
               (if nodes "" "all themata"))
             (when (cdr tags) (concat ", not " (string-join (cdr tags) ", ")))))))
    (concat "scope: "
            (string-join (delq nil (list node-part
                                         (and tag-part (not (string-empty-p tag-part)) tag-part)))
                         " · "))))

(defun gnosis-exam--pace-string (coverage days)
  "Return a faced unseen-card pacing line for COVERAGE with DAYS left, or nil."
  (let ((unseen (length (plist-get coverage :unseen)))
        (rate (plist-get coverage :new-per-day))
        (buffer (plist-get coverage :pace-buffer-days)))
    (when (and (> unseen 0) (> days 0) rate)
      (concat
       "\n  "
       (propertize (format "pace: %d new/day" rate) 'face 'gnosis-exam-due)
       (propertize
        (if (> (- days buffer) 0)
            (format " to see all %d unseen %d days before exam" unseen buffer)
          (format " (within %d-day buffer; %d unseen left)" buffer unseen))
        'face 'shadow)))))

(defun gnosis-exam--insert-exam (exam today)
  "Insert the coverage section for EXAM on TODAY."
  (let* ((coverage (gnosis-exam-exam-coverage exam gnosis-exam--database today))
         (days (gnosis-exam-days-until today (plist-get exam :exam-day)))
         (count (lambda (key face label)
                  (let ((n (length (plist-get coverage key))))
                    (propertize (format "%d %s" n label)
                                'face (if (zerop n) 'shadow face)))))
         (pace (gnosis-exam--pace-string coverage days))
         (start (point)))
    (insert (propertize (plist-get exam :name) 'face 'gnosis-exam-title)
            (propertize
             (format "  %s · %s · target %s%% · %s"
                     (gnosis-exam--date-string (plist-get exam :exam-day))
                     (cond ((> days 1) (format "%d days" days))
                           ((= days 1) "tomorrow")
                           ((= days 0) "today")
                           (t "past"))
                     (string-remove-suffix
                      ".0" (format "%.1f" (* 100 (plist-get exam :target))))
                     (gnosis-exam--scope-string (plist-get exam :tags)
                                                (plist-get exam :nodes)
                                                gnosis-exam--database))
             'face 'shadow)
            "\n  " (gnosis-exam--bar coverage 40) "\n  "
            (format "%d in scope: " (plist-get coverage :total))
            (string-join
             (mapcar (pcase-lambda (`(,key ,face ,_char ,label))
                       (funcall count key face label))
                     gnosis-exam--segments)
             "   ")
            (or pace "")
            "\n")
    (put-text-property start (point) 'gnosis-exam exam)))

(defun gnosis-exam--hints ()
  "The legend and key hints under the exams: keys as `help-key-binding'
\(`substitute-command-keys'), the prose dim."
  (let ((text (substitute-command-keys
               (concat
                "\\<gnosis-exam-mode-map>"
                "At risk: no review before the exam, and recall there without one\n"
                "is predicted below target or unknown.\n\n"
                "\\[gnosis-exam-cram] due, then at risk (not today's)  "
                "\\[gnosis-exam-review-due] due  \\[gnosis-exam-review-at-risk] at risk early  "
                "\\[gnosis-exam-review-unseen] unseen  \\[gnosis-exam-add] add/edit  "
                "\\[gnosis-exam-set-nodes] syllabus  \\[gnosis-exam-set-target] target  "
                "\\[gnosis-exam-delete-at-point] delete  \\[gnosis-exam-refresh] refresh"))))
    (add-face-text-property 0 (length text) 'shadow t text)
    text))

(defun gnosis-exam--render ()
  "Render every exam into the current coverage buffer."
  (let ((inhibit-read-only t)
        (line (line-number-at-pos))
        (today (gnosis--today-int))
        (exams (gnosis-exam-list gnosis-exam--database)))
    (erase-buffer)
    (if (null exams)
        (insert (propertize
                 (substitute-command-keys
                  "\\<gnosis-exam-mode-map>No exams.  Press \\[gnosis-exam-add] to add one.\n")
                 'face 'shadow))
      (dolist (exam exams)
        (gnosis-exam--insert-exam exam today)
        (insert "\n")))
    (insert (gnosis-exam--hints))
    (goto-char (point-min))
    (forward-line (1- line))))

(defun gnosis-exam--retire ()
  "Retire this exam view; detaching or refreshing never revives it."
  (setq gnosis-exam--view nil
        gnosis-exam--database nil
        gnosis-exam--retired t))

(defun gnosis-exam--context ()
  "Capture the exam view owner ahead of any prompt or confirmation.
Return a plist with :db, :buffer, :view and :exams, the database's exam
plans at capture time.  Outside an exam view only the database counts."
  (let ((in-view (derived-mode-p 'gnosis-exam-mode)))
    (when (and in-view (not (gnosis-exam--owned-p)))
      (user-error "Exam view is stale; press g to refresh"))
    (let ((db (if in-view gnosis-exam--database (gnosis--ensure-db))))
      (list :db db
            :buffer (and in-view (current-buffer))
            :view (and in-view gnosis-exam--view)
            :exams (gnosis-exam-list db)))))

(defun gnosis-exam--owned-p (&optional context)
  "Return non-nil while the current view (or CONTEXT) still owns its writes.
Without CONTEXT, check the current buffer is a live exam view of the
current database.  With CONTEXT from `gnosis-exam--context', also
require the same view occurrence and, when CONTEXT has :exams,
unchanged exam plans."
  (let ((buffer (if context (plist-get context :buffer) (current-buffer)))
        (db (if context (plist-get context :db) gnosis-exam--database)))
    (and (eq db gnosis-db)
         (gnosis-sqlite-live-p db)
         (or (null buffer)
             (and (buffer-live-p buffer)
                  (with-current-buffer buffer
                    (and (derived-mode-p 'gnosis-exam-mode)
                         (not gnosis-exam--retired)
                         (not buffer-file-name)
                         gnosis-exam--view
                         (eq db gnosis-exam--database)
                         (or (null context)
                             (eq gnosis-exam--view (plist-get context :view)))))))
         (or (not (plist-member context :exams))
             (equal (plist-get context :exams) (gnosis-exam-list db))))))

(defun gnosis-exam--check (context)
  "Signal unless CONTEXT still owns the action; return its database."
  (unless (gnosis-exam--owned-p context)
    (user-error "Exam view or plans changed; nothing was written"))
  (plist-get context :db))

(defun gnosis-exam--rerender (context)
  "Redraw CONTEXT's view if that exact occurrence still owns its buffer.
The captured plans are ignored: a successful write changes them."
  (let ((buffer (plist-get context :buffer)))
    (when (and buffer
               (gnosis-exam--owned-p
                (list :db (plist-get context :db) :buffer buffer
                      :view (plist-get context :view))))
      (with-current-buffer buffer (gnosis-exam--render)))))

(defun gnosis-exam--selected (exam context)
  "Return EXAM if it equals a current plan in CONTEXT, else refuse.
A displayed row whose plan changed, or whose ID now names another exam,
never selects or writes anything."
  (or (car (member exam (plist-get context :exams)))
      (user-error "Exam %s changed since shown; press g to refresh"
                  (plist-get exam :name))))

(defun gnosis-exam--at-point ()
  "Return the exam at point, or the only exam."
  (unless (gnosis-exam--owned-p)
    (user-error "Exam view is stale; press g to refresh"))
  (or (get-text-property (point) 'gnosis-exam)
      (get-text-property (max (point-min) (1- (line-beginning-position))) 'gnosis-exam)
      (let ((exams (gnosis-exam-list gnosis-exam--database)))
        (and (= (length exams) 1) (car exams)))
      (user-error "No exam at point")))

(defun gnosis-exam--start (bucket)
  "Start a scheduled review of BUCKET for the exam at point.
BUCKET is `cram', `due', `at-risk' or `unseen'."
  (let* ((context (gnosis-exam--context))
         (exam (gnosis-exam--selected (gnosis-exam--at-point) context))
         (db (plist-get context :db))
         (_ (require 'gnosis-review))
         (target (gnosis-review--session-target))
         (coverage (gnosis-exam-exam-coverage exam db))
         (ids (if (eq bucket 'cram)
                  (gnosis-exam-cram-ids coverage gnosis-exam-batch-size)
                (let ((ids (plist-get coverage (intern (format ":%s" bucket)))))
                  (if (and gnosis-exam-batch-size (> (length ids) gnosis-exam-batch-size))
                      (seq-take ids gnosis-exam-batch-size)
                    ids)))))
    (if (null ids)
        (message "Nothing %s for %s"
                 (pcase bucket ('cram "due or at risk") ('at-risk "at risk")
                        (_ (symbol-name bucket)))
                 (plist-get exam :name))
      ;; Plans may change during the batch; only the view must persist.
      (let ((owner (list :db db :buffer (plist-get context :buffer)
                         :view (plist-get context :view))))
        (gnosis-review-loop
         ids nil target
         (lambda ()
           (unless (gnosis-exam--owned-p owner)
             (user-error "Exam view changed; reopen it before retrying")))))
      (gnosis-exam--rerender context))))

(defun gnosis-exam-cram ()
  "Review due themata of the exam at point, then those at risk.
At-risk themata already reviewed today are skipped."
  (interactive)
  (gnosis-exam--start 'cram))

(defun gnosis-exam-review-due ()
  "Review due themata of the exam at point."
  (interactive)
  (gnosis-exam--start 'due))

(defun gnosis-exam-review-at-risk ()
  "Review at-risk themata early, before they are due.
At risk means no review is scheduled before the exam and predicted
recall on exam day without further review is below target."
  (interactive)
  (gnosis-exam--start 'at-risk))

(defun gnosis-exam-review-unseen ()
  "Review never-seen themata of the exam at point."
  (interactive)
  (gnosis-exam--start 'unseen))

(defun gnosis-exam-refresh ()
  "Refresh the coverage view against the current database.
A view retired by file or mode reassociation cannot be refreshed."
  (interactive)
  (unless (derived-mode-p 'gnosis-exam-mode)
    (user-error "Not an exam view"))
  (when (or gnosis-exam--retired buffer-file-name)
    (user-error "This buffer is no longer an exam view; open M-x gnosis-exam"))
  (let ((db (gnosis--ensure-db)))
    (unless (and gnosis-exam--view (eq db gnosis-exam--database))
      (setq gnosis-exam--view (list 'gnosis-exam-view)
            gnosis-exam--database db)))
  (gnosis-exam--render))

(defun gnosis-exam-add (name exam-day tags &optional context nodes)
  "Add or update exam NAME on EXAM-DAY over TAGS (INCLUDE . EXCLUDE).
CONTEXT is the owner captured before the prompts (see
`gnosis-exam--context'); refuse when its database, view or plans
changed meanwhile.  Optional NODES scopes the exam to those Org syllabus
subtrees; interactively, pass a prefix argument to select syllabus nodes."
  (interactive
   (let ((context (gnosis-exam--context)))
     (require 'gnosis-tags)
     (require 'org)
     (let* ((current (and (plist-get context :buffer)
                          (get-text-property (point) 'gnosis-exam)))
            (current (and current (gnosis-exam--selected current context)))
            (name (read-string "Exam: " (plist-get current :name)))
            (date (org-read-date nil nil nil "Exam date: "
                                 nil (and current (gnosis-exam--date-string
                                                   (plist-get current :exam-day)))))
            (tags (gnosis-tags-filter-prompt (gnosis-get-tags--unique)))
            (nodes (if current-prefix-arg
                       (progn (require 'gnosis-study) (gnosis-study-read-topics))
                     (plist-get current :nodes))))
       (list name
             (string-to-number (string-replace "-" "" date))
             tags
             context
             nodes))))
  (let ((context (or context (gnosis-exam--context))))
    (gnosis-exam-save name exam-day tags nil (gnosis-exam--check context) nodes)
    (gnosis-exam--rerender context)))

(defun gnosis-exam-set-nodes (nodes &optional exam context)
  "Set Org syllabus subtree NODES for EXAM, by default the one at point.
Empty NODES clears syllabus scoping.  CONTEXT is the owner captured
before the prompt; refuse when it changed."
  (interactive
   (let* ((context (gnosis-exam--context))
          (exam (gnosis-exam--selected (gnosis-exam--at-point) context)))
     (require 'gnosis-study)
     (list (gnosis-study-read-topics) exam context)))
  (let* ((context (or context (gnosis-exam--context)))
         (exam (gnosis-exam--selected (or exam (gnosis-exam--at-point)) context)))
    (gnosis-exam--write-nodes exam nodes (gnosis-exam--check context))
    (gnosis-exam--rerender context)))

(defun gnosis-exam-set-target (target &optional exam context)
  "Set the exam-day TARGET retention of EXAM, by default the one at point.
CONTEXT is the owner captured before the prompt; refuse when it changed."
  (interactive
   (let* ((context (gnosis-exam--context))
          (exam (gnosis-exam--selected (gnosis-exam--at-point) context)))
     (list (read-number (format "Exam target retention (at most %s): "
                                (/ (1- gnosis-exam--grid) (float gnosis-exam--grid)))
                        (plist-get exam :target))
           exam context)))
  (let* ((context (or context (gnosis-exam--context)))
         (exam (gnosis-exam--selected (or exam (gnosis-exam--at-point)) context)))
    (gnosis-exam--write-target exam target (gnosis-exam--check context))
    (gnosis-exam--rerender context)))

(defun gnosis-exam-delete-at-point ()
  "Delete the exam at point; schedules and history are unchanged."
  (interactive)
  (let* ((context (gnosis-exam--context))
         (exam (gnosis-exam--selected (gnosis-exam--at-point) context)))
    (when (yes-or-no-p (format "Delete exam %s? " (plist-get exam :name)))
      (gnosis-exam--write-delete exam (gnosis-exam--check context))
      (gnosis-exam--rerender context))))

(defvar-keymap gnosis-exam-mode-map
  :parent special-mode-map
  "RET" #'gnosis-exam-cram
  "c" #'gnosis-exam-cram
  "d" #'gnosis-exam-review-due
  "r" #'gnosis-exam-review-at-risk
  "n" #'gnosis-exam-review-unseen
  "a" #'gnosis-exam-add
  "s" #'gnosis-exam-set-nodes
  "t" #'gnosis-exam-set-target
  "k" #'gnosis-exam-delete-at-point
  "g" #'gnosis-exam-refresh)

(define-derived-mode gnosis-exam-mode special-mode "Gnosis Exams"
  "Exam coverage: unseen, due and at-risk themata per exam."
  (setq-local truncate-lines t)
  ;; File association keeps the major mode but ends the view.
  (add-hook 'after-set-visited-file-name-hook #'gnosis-exam--retire nil t)
  (add-hook 'change-major-mode-hook #'gnosis-exam--retire nil t))

;;;###autoload
(defun gnosis-exam ()
  "Show exam coverage and start focused review batches."
  (interactive)
  (let ((buffer (get-buffer gnosis-exam-buffer-name)))
    (unless (and buffer
                 (with-current-buffer buffer
                   (and (derived-mode-p 'gnosis-exam-mode)
                        (not gnosis-exam--retired) (not buffer-file-name))))
      ;; Never repurpose a retired or unrelated buffer of that name.
      (setq buffer (generate-new-buffer gnosis-exam-buffer-name))
      (with-current-buffer buffer (gnosis-exam-mode)))
    (with-current-buffer buffer
      (gnosis-exam-refresh))
    (pop-to-buffer-same-window buffer)))

(provide 'gnosis-exam)
;;; gnosis-exam.el ends here

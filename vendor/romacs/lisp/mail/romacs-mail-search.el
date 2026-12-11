;;; romacs-mail-search.el --- Paged mail thread search view -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; Thread list view built on `romacs-list-rows-mode' and `romacs-rows-sql'.
;; The daemon compiles a query into SQL (`from', `where', `args') which is
;; passed unchanged to `romacs-rows-sql' over the read-only SQLite index.
;;
;; `s' searches as the query is typed: the list shows the newest
;; `romacs-mail-search-live-limit' threads of each query typed so far
;; and RET keeps it (all of it).  For a query with words, each row shown
;; asks the daemon why it matched (`hits') and shows that line, its words
;; marked; a thread opens with the query, its matches marked.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'keymap-popup)
(require 'romacs-key-hint)
(require 'romacs-mail)
(require 'romacs-mail-commands)
(require 'romacs-mail-find)
(require 'romacs-working)
(require 'romacs-rows)
(require 'romacs-list-rows)

(declare-function romacs-mail-show "romacs-mail-show" (thread-id &optional query))
(declare-function romacs-mail-tree "romacs-mail-tree" (thread-id &optional query))
(declare-function romacs-option-save "romacs-option" (symbol value))
(declare-function romacs-mail-compose "romacs-mail-send" (&optional to subject other-headers continue switch-function yank-action send-actions return-action))
(declare-function romacs-mail-reply "romacs-mail-send" (message &optional all))
(declare-function romacs-mail-forward "romacs-mail-send" (message))

(defconst romacs-mail-search--sql-columns
  '("newest" "subject" "authors" "total" "unread" "tags" "attach")
  "Thread columns selected from the daemon's SQL relation (doc/mail-protocol.org).")

(defconst romacs-mail-search--columns
  '(("State" 1 5)
    ("Date" 2 6 :align right)
    ("Thread" 4 nil))
  "Display columns of `romacs-mail-search-mode': invariant state slots
(unread in col 1, flag/attach/replied in col 3) matching `romacs-mail-tree'.")

(defconst romacs-mail-search--lead 13 "Columns the State and Date take, with their gaps.")
(defconst romacs-mail-search--subject-col 38 "Column where a wide row's subject starts.")
(defconst romacs-mail-search--narrow-width 88 "Columns under which a search list is narrow.")
(defconst romacs-mail-search--narrow-subject-col 20 "Column where a narrow row's subject starts.")
(defconst romacs-mail-search--header-hints
  '(romacs-mail-search-show-thread romacs-mail-search-filter romacs-mail-search-help
    romacs-mail-archive romacs-mail-search)
  "Commands the search header line names as space permits, in order.")
(defconst romacs-mail-search--state-tags '("unread" "flagged" "replied" "attachment")
  "Tags already rendered as state glyphs and hidden from tag chips.")

(defvar-local romacs-mail-search--base-query nil "Unfiltered base query for this search buffer.")
(defvar-local romacs-mail-search--filter nil "Active in-place filter narrowing base query, or nil.")
(defvar-local romacs-mail-search--query nil "Effective query string displayed by this search buffer.")
(defvar-local romacs-mail-search--source nil "Wrapped `romacs-rows-source' currently shown.")
(defvar-local romacs-mail-search--generation 0 "Monotonic generation guarding async `search' replies.")
(defvar-local romacs-mail-search--search-id nil "Materialized `search_results' slot id, or nil.")
(defvar-local romacs-mail-search--slot-dirty nil "Non-nil when an in-flight replace may have overwritten our slot.")
(defvar-local romacs-mail-search--partial nil "Non-nil when the list holds only the newest matching threads.")
(defvar-local romacs-mail-search--live nil
  "Non-nil while the list is a live search's preview: it asks the newest
threads only, also when it searches again for changed mail.")
(defvar-local romacs-mail-search--pending nil "The query asked and not yet answered, or nil.")
(defvar-local romacs-mail-search--pending-filter nil "Filter of the in-flight `search' request, applied on success.")
(defvar-local romacs-mail-search--changed nil
  "Non-nil when mail changed while a search was asked: search again
once it is answered.")
(defvar-local romacs-mail-search--shown nil
  "The query and the daemon's `from', `where' and `args' the list shows.")
(defvar-local romacs-mail-search--terms nil
  "The query's text terms, as the daemon's `search' gave them.")
(defvar-local romacs-mail-search--hits nil
  "Hash table from a thread id to why it matched (a `hits' hash table),
`wait' while asked, or `none'.")
(defconst romacs-mail-search-live-limit 200
  "Threads a search shows while its query is typed: the newest.")
(defvar-local romacs-mail-search--on-reply nil
  "Function told how many threads a reply found (nil after an error).")
(defvar romacs-mail-search--preview nil
  "The search buffer shown while a query is typed, for the search to keep.")

(defvar-local romacs-mail-search--restore-id nil "Thread id to place point back on after a filter rollback.")

;;; Pure row formatting

(defun romacs-mail-search--query-tags (query)
  "Return positive `tag:NAME' values searched by QUERY."
  (let ((tags nil)
        (pos 0)
        (q (or query "")))
    (while (string-match "\\(?:\\`\\|[[:space:](\"]\\)tag:\\([^[:space:])\"]+\\)" q pos)
      (let ((tag (match-string 1 q)))
        (unless (member tag tags) (push tag tags)))
      (setq pos (match-end 0)))
    (nreverse tags)))

(defun romacs-mail-search--hidden-tags (query)
  "Return tags hidden from search chips for QUERY."
  (append romacs-mail-search--state-tags (romacs-mail-search--query-tags query)))

(defun romacs-mail-search--state-glyph (unread-p tags attach)
  "Return fixed-column state glyphs for UNREAD-P, TAGS and ATTACH.
Slot 1 (col 1): unread; slot 2 (col 3): spam, flag, attachment, or replied.
Matches `romacs-mail-tree' slot coordinates so glyphs never shift across views."
  (romacs-ui-state-slots
   (list (and unread-p (romacs-mail-glyph 'unread 'romacs-mail-unread-mark))
         (cond ((member "spam" tags) (romacs-mail-icon 'mail-spam 'romacs-mail-spam-mark))
               ((member "flagged" tags) (romacs-mail-icon 'mail-flag 'romacs-mail-flag-mark))
               ((or (and (integerp attach) (> attach 0)) (member "attachment" tags))
                (romacs-mail-icon 'mail-attach 'romacs-mail-attach-mark))
               ((member "replied" tags) (romacs-mail-glyph 'replied 'romacs-mail-replied-mark))))))

(defun romacs-mail-search--fit-subject (subject count-str budget char-px)
  "Fit SUBJECT and COUNT-STR within BUDGET columns (using CHAR-PX when graphic)."
  (let* ((cnt-w (string-width count-str))
         (subj-budget (max 4 (- budget cnt-w)))
         (fitted (if (and char-px (> char-px 0) (fboundp 'string-pixel-width))
                     (let ((max-px (max char-px (- (* budget char-px)
                                                   (string-pixel-width count-str)))))
                       (romacs-mail-find-truncate-px subject max-px))
                   (romacs-mail-truncate-width subject subj-budget))))
    (concat fitted count-str)))

(defun romacs-mail-search--narrow-p (width)
  "Whether a list WIDTH columns wide is narrow: one state glyph, short
dates and first names, the hit line before tags and counts."
  (< (or width 100) romacs-mail-search--narrow-width))

(defun romacs-mail-search--subject-col (narrow)
  "The column every row's subject starts at, NARROW or not."
  (if narrow romacs-mail-search--narrow-subject-col romacs-mail-search--subject-col))

(defun romacs-mail-search--subject-and-hit (subject count hit budget narrow char-px)
  "SUBJECT and COUNT, then HIT's excerpt, in BUDGET columns.
The subject takes what it needs up to half the room (a third when NARROW),
never under 14 columns, and the hit the rest; the hit has none when that
is too short to read, the subject then all of it.  CHAR-PX is the font
cell width."
  (let* ((room (min budget (max 14 (/ budget (if narrow 3 2)))
                    (+ (string-width subject) (string-width count))))
         (hit (and hit (>= (- budget room) (if narrow 14 20)) hit))
         (room (if hit room budget)))
    (concat (romacs-mail-search--fit-subject subject count room char-px)
            (if hit (concat "  " (romacs-mail-find-excerpt hit (- budget room 2))) ""))))

(defun romacs-mail-search--format-row (raw sql-key &optional hidden width char-px hit)
  "Convert RAW SQL thread row and SQL-KEY into a formatted display row vector.
HIDDEN lists omitted tags, WIDTH is the target row width in columns, and
CHAR-PX is the font cell width.  HIT, a `hits' hash table, is why the
thread matched: its line follows the subject, an excerpt around its first
word, and its author names the row.  It takes at most half the room, and
only where it can be read; narrow, the tags and the count go before it
does."
  (let* ((id (nth 0 raw))
         (newest (nth 1 raw))
         (subject (or (nth 2 raw) "(no subject)"))
         (authors (or (nth 3 raw) ""))
         (total (or (nth 4 raw) 1))
         (unread (or (nth 5 raw) 0))
         (tags (split-string (or (nth 6 raw) "") " " t))
         (attach (or (nth 7 raw) 0))
         (unread-p (or (and (integerp unread) (> unread 0)) (member "unread" tags)))
         (narrow (romacs-mail-search--narrow-p width))
         (column (romacs-mail-search--subject-col narrow))
         (avail (max 20 (- (or width 100) column)))
         (hit-text (romacs-mail-find-hit-text hit 'romacs-mail-snippet))
         (tags-str (if (and narrow hit-text) ""
                     (romacs-mail-format-tags-bounded
                      tags (or hidden romacs-mail-search--state-tags)
                      (min 40 (max 12 (/ avail 2))))))
         (tags-w (string-width tags-str))
         (subj-budget (max 10 (- avail (if (> tags-w 0) (+ tags-w 3) 1))))
         (count-str (if (and (integerp total) (> total 1) (not (and narrow hit-text)))
                        (propertize (format " (%d)" total) 'face 'romacs-mail-count)
                      ""))
         ;; A hit line's own author, not the thread's first.
         (who (if (and hit-text (stringp (gethash "author" hit)))
                  (romacs-mail-find-sender-name (gethash "author" hit))
                authors))
         (author-fit (propertize (romacs-mail-truncate-width
                                  (if narrow (romacs-mail-find-first-name who) who)
                                  (- column romacs-mail-search--lead 2))
                                 'face (if unread-p 'romacs-mail-author 'romacs-mail-author-read)))
         (subj-styled (propertize subject 'face (if unread-p 'romacs-mail-subject-unread 'romacs-mail-subject)))
         (subj-fit (romacs-mail-search--subject-and-hit
                    subj-styled count-str hit-text subj-budget narrow char-px))
         (subj-anchor (propertize " " 'display `(space :align-to ,column)))
         (body-cell (concat author-fit subj-anchor subj-fit
                            (if (> tags-w 0)
                                (concat (propertize " " 'display `(space :align-to (- right ,(+ tags-w 1))))
                                        tags-str)
                              "")))
         (meta (list :id id :newest newest :subject subject :authors authors
                     :total total :unread unread :tags tags :attach attach)))
    (vector id
            (romacs-mail-search--state-glyph unread-p tags attach)
            (propertize (romacs-mail-compact-date newest) 'face 'romacs-mail-date)
            author-fit
            body-cell
            tags-str
            meta
            sql-key)))

(defun romacs-mail-search--buffer-metrics (buf)
  "Return (WIDTH . CHAR-PX) for search buffer BUF."
  (let* ((win (and (buffer-live-p buf) (get-buffer-window buf)))
         (width (if (buffer-live-p buf) (romacs-list-columns buf) 100))
         (char-px (and win (display-graphic-p (window-frame win))
                       (window-font-width win))))
    (cons width char-px)))

(defun romacs-mail-search--format-page (page key-fn &optional buf hidden hits)
  "Return PAGE with its `:rows' formatted using KEY-FN for BUF and HIDDEN tags.
HITS maps a thread id to why it matched."
  (let* ((raw-rows (plist-get page :rows))
         (start (or (plist-get page :start) 0))
         (n (plist-get page :n))
         (slice (if n (seq-subseq raw-rows start (+ start n))
                  (if (> start 0) (seq-subseq raw-rows start) raw-rows)))
         (metrics (romacs-mail-search--buffer-metrics buf))
         (first-key (plist-get page :first))
         (idx 0)
         (formatted (vconcat
                     (mapcar (lambda (raw)
                               (prog1 (romacs-mail-search--format-row
                                       raw (funcall key-fn raw first-key idx)
                                       hidden (car metrics) (cdr metrics)
                                       (let ((hit (and hits (gethash (nth 0 raw) hits))))
                                         (and (hash-table-p hit) hit)))
                                 (setq idx (1+ idx))))
                             slice))))
    (list :rows formatted
          :first (plist-get page :first)
          :last (plist-get page :last)
          :less (plist-get page :less)
          :more (plist-get page :more)
          :stamp (plist-get page :stamp))))

(defun romacs-mail-search--wrap-source (sql-source &optional query)
  "Wrap `romacs-rows-sql' SQL-SOURCE to yield formatted mail thread rows for QUERY."
  (let* ((key-fn (romacs-rows-source-key sql-source))
         (buf (current-buffer))
         (hidden (romacs-mail-search--hidden-tags (or query romacs-mail-search--query)))
         (hits romacs-mail-search--hits)
         (format (lambda (p)
                   (let ((page (romacs-mail-search--format-page p key-fn buf hidden hits)))
                     (romacs-mail-search--want-hits buf (plist-get page :rows))
                     page))))
    (romacs-rows-source
     (lambda (view anchor n land)
       (let ((page (romacs-rows-ask sql-source view anchor n
                                    (lambda (p) (funcall land (funcall format p))))))
         (if (romacs-rows-page-p page)
             (funcall format page)
           page)))
     :id 0
     :key (lambda (row &rest _) (aref row 7))
     :cancel (lambda (ticket) (romacs-rows-cancel sql-source ticket)))))

;;; Why rows matched

(defun romacs-mail-search--want-hits (buf rows)
  "Ask the daemon why the threads of ROWS (formatted rows) in BUF matched,
those not asked yet; draw them again when it answers."
  (when (buffer-live-p buf)
    (with-current-buffer buf
      (when (and romacs-mail-search--terms romacs-mail-search--hits
                 (romacs-mail-find-capable-p "hits"))
        (let ((hits romacs-mail-search--hits)
              (want nil))
          (seq-doseq (row rows)
            (let ((id (aref row 0)))
              (unless (gethash id hits)
                (puthash id 'wait hits)
                (push id want))))
          (when want
            (romacs-mail-request
             "hits" (romacs-agent-rpc-object "query" romacs-mail-search--query
                                             "threads" (vconcat want)
                                             "utc_offset" (or (car (current-time-zone)) 0))
             (lambda (result err)
               (let ((found nil))
                 (unless err
                   (seq-doseq (hit (gethash "hits" result))
                     (puthash (gethash "thread" hit) hit hits)
                     (push (gethash "thread" hit) found)))
                 (dolist (id want)
                   (when (eq (gethash id hits) 'wait) (puthash id 'none hits)))
                 (when (and found (buffer-live-p buf))
                   (with-current-buffer buf
                     (when (and (eq hits romacs-mail-search--hits) romacs-mail-search--source)
                       (romacs-rows-changed romacs-mail-search--source found)))))))))))))

;;; Query loading and live updates

(defun romacs-mail-search--base ()
  "Return the unfiltered base query for the current search buffer."
  (or romacs-mail-search--base-query romacs-mail-search--query "*"))

(defun romacs-mail-search-filtered-p ()
  "Return non-nil when the current search buffer has an active or pending filter."
  (and (or romacs-mail-search--filter
           (and romacs-mail-search--pending romacs-mail-search--pending-filter)
           (romacs-list-rows-filter-text))
       t))

(defun romacs-mail-search--header-line ()
  "Build the header line string for the current search buffer."
  (let* ((win (get-buffer-window (current-buffer)))
         (width (if win (window-body-width win) (frame-width)))
         (pending-f (and romacs-mail-search--pending romacs-mail-search--pending-filter))
         (filter (or romacs-mail-search--filter pending-f (romacs-list-rows-filter-text)))
         (clearable (romacs-mail-search-filtered-p))
         (clear-w (if clearable (string-width (romacs-key-hints '(romacs-mail-search-clear-filter) 'romacs-mail-muted width)) 0))
         (lead (romacs-mail-find-search-lead
                (romacs-mail-icon 'search 'romacs-mail-section)
                (or romacs-mail-search--base-query romacs-mail-search--pending romacs-mail-search--query "")
                filter (and (null romacs-mail-search--filter) pending-f 'romacs-mail-count)
                (if romacs-mail-search--pending (propertize " ..." 'face 'romacs-mail-count) "")
                (if (or (null romacs-mail-search--source) (romacs-mail-syncing-p))
                    (concat " " (romacs-working-still 4 'running)) "")
                (max 0 (- width (if clearable (+ clear-w 4) 4)))))
         (room (- width (string-width lead) 4))
         (cmds (if clearable (cons 'romacs-mail-search-clear-filter romacs-mail-search--header-hints)
                 romacs-mail-search--header-hints))
         (hints (if (> room 6) (romacs-key-hints cmds 'romacs-mail-muted room) "")))
    (romacs-mail-find-escape-header (if (string-empty-p hints) lead (concat lead "   " hints)))))

(defun romacs-mail-search--restore-point ()
  "Move point back to `romacs-mail-search--restore-id' if set, syncing windows."
  (when-let* ((id romacs-mail-search--restore-id))
    (setq romacs-mail-search--restore-id nil)
    (when (romacs-list-goto id)
      (dolist (w (get-buffer-window-list nil nil t)) (set-window-point w (point))))))

(defun romacs-mail-search--apply-reply (result)
  "Show SQL search RESULT (`from', `where', `args') in the current buffer.
The same query's rows again, as after changed mail or a whole search
replacing a live one, are drawn in place: the row at point and the
list's filter stay."
  (let* ((db (romacs-mail-index-db))
         (from (gethash "from" result))
         (raw-where (gethash "where" result))
         (where (and (stringp raw-where) (not (string-empty-p raw-where)) raw-where))
         (raw-args (gethash "args" result))
         (args (and raw-args (not (eq raw-args :null)) (append raw-args nil))))
    (unless db
      (error "Mail SQLite index is not open"))
    (let ((terms (gethash "terms" result)))
      (setq romacs-mail-search--terms (and (vectorp terms) (append terms nil))))
    (let ((total (gethash "total" result))
          (shown (list romacs-mail-search--query from where args))
          (sid (gethash "search" result)))
      (setq romacs-mail-search--search-id (and (integerp sid) sid)
            romacs-mail-search--slot-dirty nil
            romacs-mail-search--partial (and (integerp total) (> total romacs-mail-search-live-limit)))
      (if (and romacs-mail-search--source (equal shown romacs-mail-search--shown)
               (not (romacs-list-rows-filter-text)))
          (romacs-rows-changed romacs-mail-search--source)
        (romacs-mail-search--show-source db from where args)
        (setq romacs-mail-search--shown shown))
      (romacs-mail-search--restore-point)
      (when romacs-mail-search--on-reply
        (funcall romacs-mail-search--on-reply total)))))

(defun romacs-mail-search--show-source (db from where args)
  "Show the rows of FROM, WHERE and ARGS in DB as a new source."
  (let ((source (romacs-mail-search--wrap-source
                 (romacs-rows-sql db :from from :columns romacs-mail-search--sql-columns
                                  :id "id" :order '(("newest" . desc) ("id" . asc))
                                  :where where :args args))))
    (setq romacs-mail-search--source source)
    (romacs-mail-search--fit-columns)
    (romacs-list-rows-show source)))

(defun romacs-mail-search--handle-reply (query live filter result err)
  "Handle the current `search' reply RESULT/ERR for QUERY, LIVE, and FILTER."
  (setq romacs-mail-search--pending nil romacs-mail-search--pending-filter nil)
  (force-mode-line-update)
  (cond
   ((and err live) (when romacs-mail-search--on-reply (funcall romacs-mail-search--on-reply nil)))
   (err (romacs-mail--notify (format "Search error: %s" (or (gethash "message" err) "unknown")) 'error)
        (let ((fallback (or (and romacs-mail-search--slot-dirty romacs-mail-search--query)
                            (and (null romacs-mail-search--source) romacs-mail-search--base-query))))
          (when (and fallback (not (equal query fallback)))
            (romacs-mail-search--run fallback nil (and romacs-mail-search--query romacs-mail-search--filter)))))
   ;; Only a query that searched takes the list's place: one typed half leaves the last one shown.
   (t (unless (and (equal query romacs-mail-search--query) romacs-mail-search--hits)
        (setq romacs-mail-search--hits (make-hash-table :test #'eql)))
      (setq romacs-mail-search--query query romacs-mail-search--filter filter)
      (force-mode-line-update)
      (romacs-mail-search--apply-reply result)))
  (when (and romacs-mail-search--changed romacs-mail-search--query)
    (setq romacs-mail-search--changed nil)
    (romacs-mail-search--run romacs-mail-search--query romacs-mail-search--live romacs-mail-search--filter)))

(defun romacs-mail-search--run (query &optional live filter)
  "Run daemon `search' for QUERY in the current search buffer.
LIVE, for a query being typed, asks only the newest threads and keeps
quiet about a query not yet whole.  FILTER becomes `romacs-mail-search--filter'
only when the request succeeds."
  (let* ((buf (current-buffer))
         (gen (cl-incf romacs-mail-search--generation))
         (params (apply #'romacs-agent-rpc-object
                        "query" query "utc_offset" (or (car (current-time-zone)) 0)
                        (append (and (integerp romacs-mail-search--search-id)
                                     (list "replace" romacs-mail-search--search-id))
                                (and live (list "limit" romacs-mail-search-live-limit))))))
    (setq romacs-mail-search--live live romacs-mail-search--pending query
          romacs-mail-search--pending-filter filter
          romacs-mail-search--slot-dirty (or romacs-mail-search--slot-dirty
                                             (integerp romacs-mail-search--search-id)))
    (force-mode-line-update)
    (romacs-mail-request
     "search" params
     (lambda (result err)
       (when (buffer-live-p buf)
         (with-current-buffer buf
           (when (= romacs-mail-search--generation gen)
             (romacs-mail-search--handle-reply query live filter result err))))))))

(defun romacs-mail-search--on-changed (params)
  "Notify every live search buffer that thread rows in PARAMS changed.
Why the changed threads matched is asked again, all threads' when PARAMS
names none.  Direct views refresh via `romacs-rows-changed'; materialized
views re-run `search' with `replace' so archived or deleted rows leave
the list; while a search is asked, once it is answered."
  (let ((ids (let ((v (and (hash-table-p params) (gethash "threads" params))))
               (and (vectorp v) (append v nil)))))
    (dolist (buf (buffer-list))
      (when (buffer-live-p buf)
        (with-current-buffer buf
          (when (derived-mode-p 'romacs-mail-search-mode)
            (when (hash-table-p romacs-mail-search--hits)
              (if ids
                  (dolist (id ids) (remhash id romacs-mail-search--hits))
                (clrhash romacs-mail-search--hits)))
            (cond
             ;; Also the first search, before there are rows.
             (romacs-mail-search--pending (setq romacs-mail-search--changed t))
             ((not romacs-mail-search--source))
             ((not (and (integerp romacs-mail-search--search-id)
                        romacs-mail-search--query))
              (romacs-rows-changed romacs-mail-search--source ids))
             (t (romacs-mail-search--run romacs-mail-search--query romacs-mail-search--live
                                         romacs-mail-search--filter)))))))))

(defun romacs-mail-search--on-status (_params)
  "Refresh header-line busy indicators on open search buffers."
  (dolist (buf (buffer-list))
    (when (and (buffer-live-p buf) (with-current-buffer buf (derived-mode-p 'romacs-mail-search-mode)))
      (with-current-buffer buf (force-mode-line-update)))))
(defun romacs-mail-search--on-reconnect ()
  "Re-run searches in all open search buffers after daemon reconnect."
  (dolist (buf (buffer-list))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (and (derived-mode-p 'romacs-mail-search-mode) romacs-mail-search--query)
          (romacs-mail-search-refresh))))))
(add-hook 'romacs-mail-changed-functions #'romacs-mail-search--on-changed)
(add-hook 'romacs-mail-status-functions #'romacs-mail-search--on-status)
(add-hook 'romacs-mail-reconnect-functions #'romacs-mail-search--on-reconnect)

;;; Row inspection and actions

(defun romacs-mail-search--current-meta ()
  "Return the metadata plist of the thread row at point, or signal `user-error'."
  (let* ((row (romacs-list-row))
         (cells (and row (plist-get row :cells))))
    (unless (and (vectorp cells) (>= (length cells) 7))
      (user-error "No thread on this line"))
    (aref cells 6)))

(defun romacs-mail-search--target ()
  "What the shared mail commands act on: the thread at point."
  (let* ((meta (romacs-mail-search--current-meta))
         (thread (format "thread:%d" (plist-get meta :id))))
    (list :query thread
          :tags (plist-get meta :tags)
          :all (if (romacs-list-rows-filter-text)
                   (lambda (_apply) (user-error "Press L to clear legacy row filter before bulk tagging"))
                 romacs-mail-search--query)
          :with-message #'romacs-mail-search--with-last-message
          :stash (list :id thread :from (plist-get meta :authors) :subject (plist-get meta :subject)
                       :tags (plist-get meta :tags) :query romacs-mail-search--query))))

(defun romacs-mail-search-show-thread ()
  "Open the thread at point as `romacs-mail-thread-view' says."
  (interactive nil romacs-mail-search-mode)
  (romacs-mail-show (plist-get (romacs-mail-search--current-meta) :id) romacs-mail-search--query))

(defun romacs-mail-search-tree ()
  "Open the thread at point as a tree."
  (interactive nil romacs-mail-search-mode)
  (require 'romacs-mail-tree)
  (romacs-mail-tree (plist-get (romacs-mail-search--current-meta) :id) romacs-mail-search--query))

(defun romacs-mail-search--set-filter (filter)
  "Apply in-place FILTER (nil or blank clears) over the buffer's base query."
  (let* ((base (romacs-mail-search--base))
         (filter (and filter (not (string-blank-p filter)) (string-trim filter)))
         (effective (romacs-mail-find-combine-query base filter))
         (had-view (romacs-list-rows-filter-text)))
    (setq romacs-mail-search--base-query base)
    (when (and had-view romacs-mail-search--source)
      (romacs-list-rows-show romacs-mail-search--source))
    (if (and (equal romacs-mail-search--query effective)
             (equal romacs-mail-search--filter filter)
             (not romacs-mail-search--partial)
             (not romacs-mail-search--pending)
             (not romacs-mail-search--slot-dirty))
        (progn (romacs-mail-search--restore-point) (force-mode-line-update))
      (romacs-mail-search--run effective nil filter))))

(defun romacs-mail-search--live-reply (buf minibuffer)
  "Return an `--on-reply' callback updating MINIBUFFER and BUF's point."
  (lambda (total)
    (romacs-mail-find-status
     (if total (romacs-mail-find-count total "thread" "threads") "")
     minibuffer)
    (goto-char (point-min))
    (dolist (w (get-buffer-window-list buf nil t)) (set-window-point w (point)))
    (romacs-list-highlight)))

(defun romacs-mail-search--preview-filter (buf base text minibuffer)
  "Preview filter TEXT over BASE in search buffer BUF, updating MINIBUFFER."
  (when (buffer-live-p buf)
    (with-current-buffer buf
      (let ((filter (and text (not (string-blank-p text)) (string-trim text))))
        (setq romacs-mail-search--base-query base
              romacs-mail-search--on-reply (romacs-mail-search--live-reply buf minibuffer))
        (romacs-mail-find-status "..." minibuffer)
        (romacs-mail-search--run (romacs-mail-find-combine-query base text) t filter)))))

(defun romacs-mail-search--read-filter ()
  "Read an in-place filter over the search header line, previewing as typed."
  (let ((buf (current-buffer)) (base (romacs-mail-search--base))
        (saved-id (get-text-property (pos-bol) 'romacs-list-id))
        (old (if romacs-mail-search--pending romacs-mail-search--pending-filter romacs-mail-search--filter))
        (previewed nil) (done nil))
    (unwind-protect
        (prog1 (romacs-mail-read-query
                "Filter: " (or old "")
                (lambda (text)
                  (setq previewed t)
                  (romacs-mail-search--preview-filter buf base text (current-buffer)))
                t)
          (setq done t))
      (when (buffer-live-p buf)
        (with-current-buffer buf
          (setq romacs-mail-search--on-reply nil romacs-mail-search--live nil)
          (when (and (not done) previewed)
            (setq romacs-mail-search--restore-id saved-id)
            (romacs-mail-search--set-filter old)))))))

(defun romacs-mail-search-filter (filter)
  "Filter this search buffer in place by FILTER; empty input clears the filter."
  (interactive (list (romacs-mail-search--read-filter)) romacs-mail-search-mode)
  (romacs-mail-search--set-filter filter))

(defun romacs-mail-search-clear-filter ()
  "Clear any active filter and restore the unfiltered base search."
  (interactive nil romacs-mail-search-mode)
  (if (not (romacs-mail-search-filtered-p))
      (message "No filter active")
    (romacs-mail-search--set-filter nil)))

(defun romacs-mail-search-filter-by-tag (tag)
  "Filter this search buffer in place to threads tagged TAG; empty clears."
  (interactive (list (completing-read "Filter by tag: " (romacs-mail-known-tags) nil nil nil
                                      'romacs-mail-tag-history))
               romacs-mail-search-mode)
  (let ((tag (string-trim (or tag ""))))
    (romacs-mail-search--set-filter (and (not (string-empty-p tag)) (concat "tag:" tag)))))

(defun romacs-mail-search-edit (query)
  "Search QUERY, read starting from this one."
  (interactive (list (romacs-mail-search-read "Edit search: " romacs-mail-search--query))
               romacs-mail-search-mode)
  (romacs-mail-search query))

(defun romacs-mail-search-save (name key)
  "Save this query as a saved search NAME, on KEY under the jump (none when empty).
It persists in the image, as `romacs-option-save' does."
  (interactive (list (read-string "Name: " romacs-mail-search--query)
                     (let ((key (read-string "Jump key (empty for none): ")))
                       (unless (or (string-empty-p key) (key-valid-p key))
                         (user-error "Not a key: %s" key))
                       key))
               romacs-mail-search-mode)
  (require 'romacs-option)
  (romacs-option-save
   'romacs-mail-saved-searches
   (append romacs-mail-saved-searches
           (list (append (list :name name :query romacs-mail-search--query)
                         (and (not (string-empty-p key)) (list :key key))))))
  (message "Saved search %s" name))

(defun romacs-mail-search-refresh ()
  "Re-run the current (or pending) search query."
  (interactive nil romacs-mail-search-mode)
  (let ((query (or romacs-mail-search--pending romacs-mail-search--query romacs-mail-search--base-query))
        (filter (cond (romacs-mail-search--pending romacs-mail-search--pending-filter)
                      (romacs-mail-search--query romacs-mail-search--filter))))
    (when query (romacs-mail-search--run query nil filter))))

(defun romacs-mail-search--with-last-message (action)
  "Fetch the thread at point asynchronously and pass its last message to ACTION."
  (require 'romacs-mail-send)
  (let ((id (plist-get (romacs-mail-search--current-meta) :id)))
    (romacs-mail-request
     "show" (romacs-agent-rpc-object "thread" id)
     (lambda (result err)
       (if err
           (romacs-mail--notify (format "Show failed: %s" (or (gethash "message" err) "error")) 'error)
         (let* ((msgs (and (hash-table-p result) (gethash "messages" result)))
                (last-msg (and (vectorp msgs) (> (length msgs) 0) (aref msgs (1- (length msgs))))))
           (if last-msg
               (funcall action last-msg)
             (romacs-mail--notify "Thread has no messages" 'error))))))))

(defun romacs-mail-search-reply ()
  "Reply to the last message in the thread at point."
  (interactive nil romacs-mail-search-mode)
  (romacs-mail-search--with-last-message (lambda (m) (romacs-mail-reply m nil))))
(defun romacs-mail-search-reply-all ()
  "Reply to all recipients of the last message in the thread at point."
  (interactive nil romacs-mail-search-mode)
  (romacs-mail-search--with-last-message (lambda (m) (romacs-mail-reply m t))))
(defun romacs-mail-search-forward ()
  "Forward the last message in the thread at point."
  (interactive nil romacs-mail-search-mode)
  (romacs-mail-search--with-last-message #'romacs-mail-forward))

;;; Mode and entry point

(keymap-popup-define romacs-mail-search-mode-map
  "Mail Search"
  :parent romacs-list-rows-mode-map
  :group "Read"
  "RET" ("Open thread" romacs-mail-search-show-thread)
  "z" ("Open as tree" romacs-mail-search-tree)
  "SPC" ("Scroll down" scroll-up-command)
  "DEL" ("Scroll up" scroll-down-command)
  "<" ("First thread" romacs-list-rows-first)
  ">" ("Last thread" romacs-list-rows-last)
  :group "Query"
  "/" ("Filter" romacs-mail-search-filter)
  "L" ("Clear filter" romacs-mail-search-clear-filter)
  "t" ("Filter by tag" romacs-mail-search-filter-by-tag)
  "s" ("New search" romacs-mail-search)
  "E" ("Edit search" romacs-mail-search-edit)
  "j" ("Saved search" romacs-mail-jump)
  "S" ("Save this search" romacs-mail-search-save)
  "=" ("Refresh" romacs-mail-search-refresh)
  "G" ("Sync" romacs-mail-sync)
  :group "Tag"
  "a" ("Archive" romacs-mail-archive)
  "+" ("Add tags" romacs-mail-add-tag)
  "-" ("Remove tags" romacs-mail-remove-tag)
  "*" ("Tag all matching" romacs-mail-tag-all)
  "k" ("Tag menu" romacs-mail-tag-jump)
  :group "Message"
  "d" ("Delete" romacs-mail-delete)
  "c" ("Copy" :keymap romacs-mail-stash-map)
  :group "Compose"
  "m" ("New message" romacs-mail-compose)
  "r" ("Reply" romacs-mail-search-reply)
  "R" ("Reply all" romacs-mail-search-reply-all)
  "f" ("Forward" romacs-mail-search-forward)
  :group "View"
  "?" ("Help" romacs-mail-search-help)
  "q" ("Quit" quit-window))
;; Keys that repeat another's command: bound, not listed in the menu.
(keymap-set romacs-mail-search-mode-map "l" #'romacs-mail-search-filter)
(keymap-set romacs-mail-search-mode-map "<remap> <isearch-forward>" #'isearch-forward)
(keymap-set romacs-mail-search-mode-map "b" #'scroll-down-command)
(keymap-set romacs-mail-search-mode-map "g" #'romacs-mail-search-refresh)
(keymap-set romacs-mail-search-mode-map "u" #'romacs-mail-search-refresh)
(keymap-set romacs-mail-search-mode-map "x" #'quit-window)

(defun romacs-mail-search-help ()
  "Open the floating glass command menu for `romacs-mail-search-mode'."
  (interactive nil romacs-mail-search-mode)
  (keymap-popup romacs-mail-search-mode-map))

(define-derived-mode romacs-mail-search-mode romacs-list-rows-mode "Mail-Search"
  "Major mode for paged mail thread search results.
\\{romacs-mail-search-mode-map}"
  :interactive nil
  (setq-local romacs-list-rows-columns romacs-mail-search--columns
              romacs-list-rows-filter-command #'romacs-mail-search-filter
              truncate-string-ellipsis "…"
              romacs-mail-target-function #'romacs-mail-search--target
              header-line-format '(:eval (romacs-mail-search--header-line))
              romacs-list-empty-function (lambda () (propertize "No matching threads." 'face 'romacs-mail-muted))
              revert-buffer-function (lambda (&rest _) (romacs-mail-search-refresh)))
  (add-hook 'window-size-change-functions #'romacs-mail-search--resized nil t)
  (add-hook 'post-command-hook #'romacs-mail-find-mark-row nil t)
  (add-hook 'window-selection-change-functions #'romacs-mail-find-mark-row nil t)
  (add-hook 'romacs-list-highlight-hook #'romacs-mail-find-mark-row nil t))

(defun romacs-mail-search--one-band ()
  "Leave the row's mark to `romacs-mail-find-mark-row'."
  (hl-line-mode -1))
(add-hook 'romacs-mail-search-mode-hook #'romacs-mail-search--one-band)
(defvar-local romacs-mail-search--narrow nil "Whether the list was last laid out narrow.")
(defun romacs-mail-search--fit-columns ()
  "Note whether the list is narrow for its width; non-nil when that changed."
  (let ((narrow (romacs-mail-search--narrow-p (romacs-list-columns (current-buffer)))))
    (unless (eq narrow romacs-mail-search--narrow)
      (setq romacs-mail-search--narrow narrow)
      t)))
(defun romacs-mail-search--resized (window)
  "Lay the list in WINDOW out again when its width crosses into narrow or out."
  (with-current-buffer (window-buffer window)
    (when (and romacs-mail-search--source (romacs-mail-search--fit-columns))
      (romacs-list-rows-redraw))))

;;; Searching as the query is typed

(defun romacs-mail-search-read (prompt &optional initial)
  "Read a query with PROMPT (INITIAL its start), showing its threads as it
is typed in the window it was asked from.  The list is left for
`romacs-mail-search' to keep; \\[keyboard-quit] puts the window back."
  (let* ((window (selected-window))
         (before (list (window-buffer window) (window-start window) (window-point window)))
         (preview nil)
         (done nil))
    (when (buffer-live-p romacs-mail-search--preview)
      (kill-buffer romacs-mail-search--preview))
    (unwind-protect
        (prog1 (romacs-mail-read-query
                prompt initial
                (lambda (query)
                  (when (window-live-p window)
                    (let ((minibuffer (current-buffer)))
                      (unless (buffer-live-p preview)
                        (setq preview (generate-new-buffer "*romacs-mail-search*"))
                        (with-current-buffer preview (romacs-mail-search-mode)))
                      (unless (eq (window-buffer window) preview)
                        (set-window-buffer window preview))
                      (romacs-mail-find-status "..." minibuffer)
                      (with-current-buffer preview
                        (setq romacs-mail-search--on-reply (romacs-mail-search--live-reply preview minibuffer))
                        (romacs-mail-search--run query t))))))
          (setq done t romacs-mail-search--preview preview))
      (unless done
        (when (buffer-live-p preview) (kill-buffer preview))
        (when (and (window-live-p window) (buffer-live-p (car before)))
          (set-window-buffer window (car before))
          (set-window-start window (nth 1 before) t)
          (set-window-point window (nth 2 before)))))))

(defun romacs-mail-search--adopt-preview (query name)
  "The list shown while QUERY was typed, named NAME and showing all of
QUERY's threads, or nil when there is none to keep."
  (let ((preview romacs-mail-search--preview))
    (setq romacs-mail-search--preview nil)
    (when (buffer-live-p preview)
      (if (get-buffer name)
          (progn (kill-buffer preview) nil)
        (with-current-buffer preview
          (setq romacs-mail-search--base-query query
                romacs-mail-search--filter nil
                romacs-mail-search--on-reply nil
                romacs-mail-search--live nil)
          (rename-buffer name)
          (when (or (not (equal romacs-mail-search--query query)) romacs-mail-search--partial)
            (romacs-mail-search--run query)))
        preview))))

;;;###autoload
(defun romacs-mail-search (query)
  "Search mail threads matching QUERY, shown as it is typed, each term
completed: people by name for `from:' and `to:', tags, folders, dates."
  (interactive (list (romacs-mail-search-read "Mail search: ")))
  (let* ((q (string-trim query))
         (q (if (string-empty-p q) "*" q))
         (name (format "*romacs-mail-search: %s*" q))
         (buf (or (romacs-mail-search--adopt-preview q name)
                  (let ((buf (get-buffer-create name)))
                    (with-current-buffer buf
                      (unless (derived-mode-p 'romacs-mail-search-mode) (romacs-mail-search-mode))
                      (setq romacs-mail-search--base-query q)
                      (romacs-mail-search--run q))
                    buf))))
    (pop-to-buffer-same-window buf)))

(provide 'romacs-mail-search)
;;; romacs-mail-search.el ends here

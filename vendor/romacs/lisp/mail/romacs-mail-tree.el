;;; romacs-mail-tree.el --- Mail thread tree -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; A thread as a tree, one row per message in reply order (the daemon's
;; `tree' request, doc/mail-protocol.org): state glyphs, a compact date,
;; the author in a colour that stays with them, the reply graph, the
;; subject where it changes, tags and a one-line snippet.  Pressing RET
;; opens the selected message alone in a buffer (`romacs-mail-show-mode'
;; over `show {message}') and marks it read; moving in the tree never
;; fetches or opens messages.
;;
;; The tree filters itself (`l', `/', `t', `O'): matches show with their
;; ancestors as dim context rows, and the graph is drawn for the rows
;; that show, so it never points at a row that is gone.  A filter's words
;; go to the daemon (`filter'), which matches them in each message's
;; author, subject and own lines as they are typed and gives the line a
;; word is in, shown in place of the row's snippet.  Opened from a search,
;; every row shows, those the query does not match dim, point on the
;; first match.  Opened messages mark the words of both.  Keys follow
;; notmuch-tree's (lisp/mail/AGENTS.md).

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'keymap-popup)
(require 'romacs-mail)
(require 'romacs-mail-commands)
(require 'romacs-mail-find)
(require 'romacs-mail-show)
(require 'romacs-mail-tree-format)
(require 'romacs-rows)
(require 'romacs-list-rows)

(declare-function romacs-mail-compose "romacs-mail-send" (&optional to subject other-headers continue switch-function yank-action send-actions return-action))
(declare-function romacs-mail-reply "romacs-mail-send" (message &optional all))
(declare-function romacs-mail-forward "romacs-mail-send" (message))
(declare-function romacs-mail-search "romacs-mail-search" (query))

(defvar romacs-complete-preselect)

(defconst romacs-mail-tree--header-hints
  '(romacs-mail-tree-show-message romacs-mail-tree-filter romacs-mail-tree-reply-sender
    romacs-mail-tree-help romacs-mail-tree-next-unread romacs-mail-tree-toggle-subtree
    romacs-mail-tree-toggle-view)
  "Commands the tree header line names as space permits, in order.")

(defvar-local romacs-mail-tree--thread-id nil "Thread id this tree shows.")
(defvar-local romacs-mail-tree--rows nil "Vector of the daemon's row hash tables, in tree order.")
(defvar-local romacs-mail-tree--by-id nil "Hash table from message id to its row.")
(defvar-local romacs-mail-tree--visible nil "Vector of the rows shown, in order.")
(defvar-local romacs-mail-tree--context nil "Hash table of the ids shown only as context.")
(defvar-local romacs-mail-tree--places nil
  "Each shown row's `romacs-mail-tree-place', as `romacs-mail-tree--visible'.")
(defvar-local romacs-mail-tree--index nil "Hash table from a shown message id to its index in `romacs-mail-tree--visible'.")
(defvar-local romacs-mail-tree--formatted nil
  "Vector of the shown rows as list rows, each nil until a page asks for it.")
(defvar-local romacs-mail-tree--source nil "The source of the shown rows.")
(defvar-local romacs-mail-tree--format nil "Function making shown row I a list row.")
(defvar-local romacs-mail-tree--summary-cache nil "`romacs-mail-tree--summary' of rows until changed.")
(defvar-local romacs-mail-tree--collapsed nil "Hash table of message ids whose replies are hidden.")
(defvar-local romacs-mail-tree--only nil "Sender (`from') whose messages alone match, or nil.")
(defvar-local romacs-mail-tree--filter nil "Filter text the messages match, or nil.")
(defvar-local romacs-mail-tree--found nil
  "Daemon matches for the filter's words (id -> match), or nil to match locally.")
(defvar-local romacs-mail-tree--filter-generation 0 "Generation guarding `filter' replies.")
(defvar-local romacs-mail-tree--query nil "The search this tree was opened from, or nil.")
(defvar-local romacs-mail-tree--query-matches nil "Hash table of message ids the search matches, or nil.")
(defvar-local romacs-mail-tree--query-terms nil "The search's text terms.")
(defvar-local romacs-mail-tree--snippets nil
  "Snippets by message id, sent after rows and kept across refetches.")
(defvar-local romacs-mail-tree--truncated nil "Non-nil when the thread was truncated to its first rows.")
(defvar-local romacs-mail-tree--viewer nil "The buffer showing an opened message of this thread.")
(defvar-local romacs-mail-tree--generation 0 "Monotonic generation guarding async `tree' replies.")
(defvar-local romacs-mail-tree--own-changes 0 "`changed' events pending from tags this tree applied.")

(defvar romacs-mail-tree--filter-history nil "Tree filters read.")

;;; Pure row logic

(defun romacs-mail-tree--terms (filter)
  "Return FILTER's words, downcased; `tag:T' words match a tag."
  (and filter (split-string (downcase filter) nil t)))

(defun romacs-mail-tree--text-terms (filter)
  "Return FILTER's words that match text, not tags."
  (seq-remove (lambda (term) (string-prefix-p "tag:" term)) (romacs-mail-tree--terms filter)))

(defun romacs-mail-tree--matcher (filter only &optional found)
  "Return a predicate over rows for FILTER and sender ONLY, or nil when neither.
A row matches when it is from ONLY, has every `tag:T' of FILTER as a tag,
and FILTER's words: as FOUND (a hash table of message ids) says, else
each in its author, subject or snippet."
  (let ((terms (romacs-mail-tree--terms filter)))
    (when (or terms only)
      (lambda (row)
        (and (or (null only) (equal (gethash "from" row) only))
             (cl-every
              (lambda (term)
                (cond
                 ((string-prefix-p "tag:" term)
                  (member (substring term 4) (romacs-mail-tree--tags row)))
                 (found (gethash (gethash "id" row) found))
                 (t (cl-some (lambda (key)
                               (let ((text (gethash key row)))
                                 (and (stringp text) (string-search term (downcase text)))))
                             '("name" "from" "subject" "snippet")))))
              terms))))))

(defun romacs-mail-tree--dimmed (rows by-id collapsed matches)
  "Return (SHOWN . CONTEXT) for ROWS as `romacs-mail-tree--shown' does,
every row showing, those not in MATCHES (a hash table of ids) as context."
  (let ((shown (car (romacs-mail-tree--shown rows by-id collapsed nil)))
        (context (make-hash-table :test #'eql)))
    (seq-doseq (row shown)
      (unless (gethash (gethash "id" row) matches)
        (puthash (gethash "id" row) t context)))
    (cons shown context)))

(defun romacs-mail-tree--shown (rows by-id collapsed match)
  "Return (SHOWN . CONTEXT) for ROWS, the vector of a thread's rows in order.
SHOWN is the vector of rows that show: those MATCH keeps (all when nil)
and their ancestors (BY-ID finds a parent's row), none under an id in
COLLAPSED (a hash table or nil).  CONTEXT is a hash table of the ids
shown only as ancestors."
  (let ((keep (and match (make-hash-table :test #'eql)))
        (context (make-hash-table :test #'eql))
        (out nil) (skip nil))
    (when match
      (seq-doseq (row rows)
        (when (funcall match row)
          (puthash (gethash "id" row) 'match keep)
          (let ((parent (gethash "parent" row)))
            (while (and (integerp parent) (not (gethash parent keep)))
              (puthash parent 'context keep)
              (setq parent (let ((up (gethash parent by-id))) (and up (gethash "parent" up)))))))))
    (seq-doseq (row rows)
      (let ((depth (romacs-mail-tree--depth row))
            (id (gethash "id" row)))
        (when (and skip (<= depth skip)) (setq skip nil))
        (unless skip
          (let ((kind (if keep (gethash id keep) 'match)))
            ;; A fold hides replies only under a row that shows with its count.
            (when kind
              (push row out)
              (when (eq kind 'context) (puthash id t context))
              (when (and collapsed (gethash id collapsed)) (setq skip depth)))))))
    (cons (vconcat (nreverse out)) context)))

(defun romacs-mail-tree--descendants (rows index)
  "Return how many rows of ROWS after INDEX reply under it."
  (let ((depth (romacs-mail-tree--depth (aref rows index)))
        (n 0) (i (1+ index)))
    (while (and (< i (length rows)) (> (romacs-mail-tree--depth (aref rows i)) depth))
      (setq n (1+ n) i (1+ i)))
    n))

(defun romacs-mail-tree--find (rows from step pred)
  "Return the index of the first row of ROWS past FROM going STEP that PRED keeps."
  (let ((i (+ from step)) (found nil))
    (while (and (not found) (>= i 0) (< i (length rows)))
      (if (funcall pred (aref rows i)) (setq found i) (setq i (+ i step))))
    found))

(defun romacs-mail-tree--find-unread (rows from step)
  "Return the index of the first unread row of ROWS past FROM going STEP, or nil."
  (romacs-mail-tree--find rows from step #'romacs-mail-tree--unread-p))

(defun romacs-mail-tree--sibling (rows index step)
  "Return the index of the sibling of row INDEX in ROWS going STEP, or nil."
  (let ((depth (romacs-mail-tree--depth (aref rows index)))
        (i (+ index step)) (found nil) (done nil))
    (while (and (not done) (>= i 0) (< i (length rows)))
      (let ((d (romacs-mail-tree--depth (aref rows i))))
        (cond ((< d depth) (setq done t))
              ((= d depth) (setq found i done t))
              (t (setq i (+ i step))))))
    found))

(defun romacs-mail-tree--parent-index (rows index)
  "Return the index of the nearest row above INDEX in ROWS that it replies under."
  (let ((depth (romacs-mail-tree--depth (aref rows index)))
        (i (1- index)) (found nil))
    (while (and (not found) (>= i 0))
      (if (< (romacs-mail-tree--depth (aref rows i)) depth) (setq found i) (setq i (1- i))))
    found))

(defun romacs-mail-tree--searching-p ()
  "Whether rows show as matches of a search or a filter, others as context."
  (and (or romacs-mail-tree--filter romacs-mail-tree--only romacs-mail-tree--query-matches) t))
(defun romacs-mail-tree--clearable-p ()
  "Return non-nil when the tree has any active or pending filter to clear."
  (and (or (romacs-mail-tree--searching-p) romacs-mail-tree--query (romacs-list-rows-filter-text)) t))

(defvar-local romacs-mail-tree--ancestor-overlays nil
  "Overlays lighting the graph of the selected row's path up its thread.")

(defun romacs-mail-tree--path (places index)
  "Return the (UP . ROW) steps of PLACES from row INDEX up to its root:
ROW replies under UP."
  (let ((steps nil) up)
    (while (setq up (and index (romacs-mail-tree-place-up (aref places index))))
      (push (cons up index) steps)
      (setq index up))
    steps))

(defun romacs-mail-tree--lit (places path i)
  "Return (RAILS . BRANCH), what of row I of PLACES the selected row's PATH
lights: the lanes, as bits, of the rails from each UP down past I to its
ROW, and whether I is a ROW, its branch from its UP lit."
  (let ((rails 0) (branch nil))
    (pcase-dolist (`(,up . ,row) path)
      (cond ((= i row) (setq branch t))
            ((and (<= up i) (< i row))
             (setq rails (logior rails (ash 1 (romacs-mail-tree-place-lane (aref places up))))))))
    (cons rails branch)))

(defun romacs-mail-tree--light (bol eol lit)
  "Light the graph on the line from BOL to EOL as LIT, (RAILS . BRANCH)."
  (when-let* ((start (text-property-any bol eol 'romacs-mail-graph t))
              (end (next-single-property-change start 'romacs-mail-graph nil eol))
              (ov (make-overlay start end)))
    (overlay-put ov 'face 'romacs-mail-tree-active)
    (overlay-put ov 'priority 5)
    (when-let* ((spec (get-text-property start 'display)))
      (overlay-put ov 'display `(tree :active-rails ,(car lit) :active ,(cdr lit) ,@(cdr spec))))
    (push ov romacs-mail-tree--ancestor-overlays)))

(defun romacs-mail-tree--mark-ancestors (&rest _)
  "Light the graph of the selected row's path up its thread."
  (mapc #'delete-overlay romacs-mail-tree--ancestor-overlays)
  (setq romacs-mail-tree--ancestor-overlays nil)
  (when-let* ((id (romacs-mail-tree--id-at-point))
              (index (and romacs-mail-tree--index (gethash id romacs-mail-tree--index)))
              (places romacs-mail-tree--places)
              (path (romacs-mail-tree--path places index))
              (win (get-buffer-window (current-buffer)))
              (end (min (point-max) (window-end win t))))
    (save-excursion
      (goto-char (window-start win))
      (while (< (point) end)
        (when-let* ((rid (get-text-property (point) 'romacs-list-id))
                    (i (gethash rid romacs-mail-tree--index))
                    (lit (romacs-mail-tree--lit places path i))
                    ((or (/= (car lit) 0) (cdr lit))))
          (romacs-mail-tree--light (point) (pos-eol) lit))
        (forward-line 1)))))

(defun romacs-mail-tree--summary (rows)
  "Return a plist summarising ROWS: :count, :unread, :first, :last dates,
:authors (the three names with most messages), :others (how many more)
and :common, the tags every row has."
  (let ((counts (make-hash-table :test #'equal))
        (unread 0) (first nil) (last nil))
    (seq-doseq (row rows)
      (let ((date (gethash "date" row)))
        (when (romacs-mail-tree--unread-p row) (setq unread (1+ unread)))
        (when (integerp date)
          (setq first (if first (min first date) date)
                last (if last (max last date) date)))
        (cl-incf (gethash (romacs-mail-tree--name row) counts 0))))
    (let ((names nil))
      (maphash (lambda (name n) (push (cons name n) names)) counts)
      (setq names (sort names (lambda (a b) (or (> (cdr a) (cdr b))
                                                (and (= (cdr a) (cdr b)) (string< (car a) (car b)))))))
      (list :count (length rows) :unread unread :first first :last last
            :authors (mapcar #'car (take 3 names))
            :others (max 0 (- (length names) 3))
            :common (romacs-mail-tree--common-tags rows)))))

(defun romacs-mail-tree--thread-summary ()
  "`romacs-mail-tree--summary' of this tree's rows, kept until they change."
  (or romacs-mail-tree--summary-cache
      (setq romacs-mail-tree--summary-cache (romacs-mail-tree--summary romacs-mail-tree--rows))))

(defun romacs-mail-tree--summary-parts (summary &optional now)
  "Return SUMMARY as (COUNTS . DETAILS), two strings, years relative to NOW.
COUNTS is the message count and, when some are, the unread count;
DETAILS the top authors and the date span.  SUMMARY is what
`romacs-mail-tree--summary' returns."
  (let* ((count (plist-get summary :count))
         (unread (plist-get summary :unread))
         (first (plist-get summary :first))
         (last (plist-get summary :last))
         (others (plist-get summary :others))
         (sep (propertize " · " 'face 'romacs-mail-muted))
         ;; One style at both ends: days, with the year when not this one.
         (day (lambda (secs)
                (format-time-string (if (equal (format-time-string "%Y" secs)
                                               (format-time-string "%Y" (or now (float-time))))
                                        "%b %-d" "%b %-d %Y")
                                    secs)))
         (span (and first (let ((a (funcall day first)) (b (funcall day last)))
                            (if (equal a b) b (concat a " – " b))))))
    (cons
     (concat (propertize (format "%d message%s" count (if (= count 1) "" "s")) 'face 'romacs-mail-count)
             (if (> unread 0)
                 (concat sep (propertize (format "%d unread" unread) 'face '(bold romacs-mail-unread-mark)))
               ""))
     (concat (propertize (string-join (plist-get summary :authors) ", ") 'face 'romacs-mail-author)
             (if (> others 0) (propertize (format " +%d" others) 'face 'romacs-mail-muted) "")
             (if span (concat sep (propertize span 'face 'romacs-mail-date)) "")))))

;;; Drawing

;; Rows are formatted when a page asks for them, not all at once: a long
;; thread's first rows show without formatting the rest.

(defun romacs-mail-tree--lazy-source (rows format)
  "A source over the vector ROWS, row I made a list row by (FORMAT I) on demand.
The list rows are kept in `romacs-mail-tree--formatted'."
  (let* ((cache (make-vector (length rows) nil))
         (inner (romacs-rows-sequence cache :id 0)))
    (setq romacs-mail-tree--formatted cache)
    (romacs-rows-source
     (lambda (view anchor n land)
       (let* ((page (funcall (romacs-rows-source-ask inner) view anchor n land))
              (start (plist-get page :start)))
         (dotimes (k (plist-get page :n))
           (let ((i (+ start k)))
             (unless (aref cache i) (aset cache i (funcall format i)))))
         page))
     :id 0
     :key (romacs-rows-source-key inner))))

(defun romacs-mail-tree--narrow-p (width)
  "Return non-nil when a tree WIDTH columns wide is narrow."
  (< width romacs-mail-tree--narrow-width))

(defun romacs-mail-tree--fold-count (rows id)
  "Return how many of ROWS reply under message ID, found by its id: a
refresh in place gives the rows new objects."
  (let ((index (cl-position id rows :key (lambda (r) (gethash "id" r)))))
    (if index (romacs-mail-tree--descendants rows index) 0)))

(defun romacs-mail-tree--formatter (visible width places)
  "Return a function making shown row I of VISIBLE a list row, WIDTH wide,
its graph drawn at its one of PLACES."
  (let* ((narrow (romacs-mail-tree--narrow-p width))
         (room (max 0 (- width (romacs-mail-tree--graph-col narrow))))
         (char-px (and (display-graphic-p) (default-font-width)))
         (room-px (* room (or char-px 8)))
         (buffer (current-buffer))
         (rows romacs-mail-tree--rows)
         (collapsed romacs-mail-tree--collapsed)
         (context romacs-mail-tree--context)
         (searching (romacs-mail-tree--searching-p))
         (ctx (list :now (float-time) :narrow narrow :room room :char-px char-px
                    :step (romacs-mail-tree--step places room-px)
                    :searching searching
                    :terms (romacs-mail-tree--marked-terms)
                    :found romacs-mail-tree--found
                    :common (plist-get (romacs-mail-tree--thread-summary) :common)
                    :root (and (> (length rows) 0) (gethash "id" (aref rows 0))))))
    (lambda (i)
      (with-current-buffer buffer
        (let* ((row (aref visible i))
               (id (gethash "id" row)))
          (romacs-mail-tree--format-row
           row ctx (aref places i)
           (and collapsed (gethash id collapsed)
                (let ((n (romacs-mail-tree--fold-count romacs-mail-tree--rows id)))
                  (and (> n 0) n)))
           (gethash id context)))))))

(defvar-local romacs-mail-tree--width nil "Last window column width laid out for this tree.")

(defun romacs-mail-tree--redisplay (&optional keep-id)
  "Show the rows that show, keeping each window on its row when KEEP-ID is
`keep', or moving point to KEEP-ID's row when it is a message id."
  (pcase-let ((`(,visible . ,context)
               (if (and romacs-mail-tree--query-matches
                        (not (or romacs-mail-tree--filter romacs-mail-tree--only)))
                   (romacs-mail-tree--dimmed romacs-mail-tree--rows romacs-mail-tree--by-id
                                             romacs-mail-tree--collapsed romacs-mail-tree--query-matches)
                 (romacs-mail-tree--shown romacs-mail-tree--rows romacs-mail-tree--by-id
                                          romacs-mail-tree--collapsed
                                          (romacs-mail-tree--matcher romacs-mail-tree--filter romacs-mail-tree--only
                                                                     romacs-mail-tree--found)))))
    (setq romacs-mail-tree--visible visible
          romacs-mail-tree--places (romacs-mail-tree--topology visible)
          romacs-mail-tree--context context))
  (let ((index (make-hash-table :test #'eql)))
    (seq-do-indexed (lambda (row i) (puthash (gethash "id" row) i index)) romacs-mail-tree--visible)
    (setq romacs-mail-tree--index index))
  (let ((width (romacs-list-columns (current-buffer))))
    (setq romacs-mail-tree--width width
          romacs-list-rows-columns (romacs-mail-tree--columns-for (romacs-mail-tree--narrow-p width))
          romacs-mail-tree--format (romacs-mail-tree--formatter romacs-mail-tree--visible width
                                                                        romacs-mail-tree--places)
          romacs-mail-tree--source (romacs-mail-tree--lazy-source romacs-mail-tree--visible
                                                                  romacs-mail-tree--format)))
  (romacs-list-rows-show romacs-mail-tree--source nil (eq keep-id 'keep))
  (when (and keep-id (not (eq keep-id 'keep))) (romacs-mail-tree--goto keep-id t))
  (romacs-mail-find-mark-row)
  (romacs-mail-tree--mark-ancestors))

(defun romacs-mail-tree--resized (window)
  "Lay the tree out again when WINDOW's column width or layout changes."
  (with-current-buffer (window-buffer window)
    (let ((width (romacs-list-columns (current-buffer))))
      (when (and romacs-mail-tree--source
                 (or (not (eql width romacs-mail-tree--width))
                     (not (eq (romacs-mail-tree--narrow-p width)
                              (eq romacs-list-rows-columns romacs-mail-tree--narrow-columns)))))
        (romacs-mail-tree--redisplay 'keep)))))

(defun romacs-mail-tree--refresh-in-place (&optional ids)
  "Draw the shown rows again from their rows' current state, each in its place.
With IDS, only the rows of those message ids changed.  A row already
drawn is formatted again at once, so the list finds it by its id."
  (let ((visible romacs-mail-tree--visible)
        (formatted romacs-mail-tree--formatted))
    (dotimes (i (length visible))
      (let ((row (aref visible i)))
        (when (or (null ids) (memq (gethash "id" row) ids))
          (aset visible i (gethash (gethash "id" row) romacs-mail-tree--by-id row))
          (when (aref formatted i)
            (aset formatted i (funcall romacs-mail-tree--format i)))))))
  (romacs-rows-changed romacs-mail-tree--source ids))

(defun romacs-mail-tree--goto (id &optional quiet)
  "Move to the row of message ID, growing the list to it; return its start.
Unless QUIET, report when the row is not shown, as under a filter."
  (let ((pos (or (romacs-list-goto id)
                 (progn (romacs-list-rows-grow) (romacs-list-goto id)))))
    (if pos
        (progn
          (when (eq (window-buffer (selected-window)) (current-buffer))
            (set-window-point (selected-window) pos))
          (romacs-mail-find-mark-row)
          (romacs-mail-tree--mark-ancestors)
          pos)
      (unless quiet (message "That message is not shown here"))
      nil)))

(defun romacs-mail-tree--id-at-point ()
  "Return the message id of the row at point, or nil."
  (get-text-property (pos-bol) 'romacs-list-id))

(defun romacs-mail-tree--row-at-point ()
  "Return the row hash at point, or signal `user-error'."
  (or (and romacs-mail-tree--by-id
           (gethash (romacs-mail-tree--id-at-point) romacs-mail-tree--by-id))
      (user-error "No message on this line")))

(defun romacs-mail-tree--visible-index ()
  "Return the index in `romacs-mail-tree--visible' of the row at point."
  (or (gethash (gethash "id" (romacs-mail-tree--row-at-point)) romacs-mail-tree--index)
      (user-error "No message on this line")))

(defun romacs-mail-tree--matching-p (row)
  "Return non-nil when ROW shows as a match, not only as context."
  (not (gethash (gethash "id" row) romacs-mail-tree--context)))

;;; Header line

(defun romacs-mail-tree--filter-ready-p ()
  "Return non-nil when `romacs-mail-tree--filter' has current results."
  (and romacs-mail-tree--filter romacs-mail-tree--rows (hash-table-p romacs-mail-tree--context)
       (or romacs-mail-tree--found
           (not (and (romacs-mail-tree--text-terms romacs-mail-tree--filter)
                     (romacs-mail-find-capable-p "filter"))))))

(defun romacs-mail-tree--header-filter (&optional budget)
  "What narrows this tree, for its header line, fitting within BUDGET columns."
  (let ((filter (or romacs-mail-tree--filter (romacs-list-rows-filter-text))))
    (romacs-mail-find-header-badges
     filter romacs-mail-tree--only (and romacs-mail-tree--query-matches romacs-mail-tree--query)
     (cond ((romacs-mail-tree--filter-ready-p)
            (- (length romacs-mail-tree--visible) (hash-table-count romacs-mail-tree--context)))
           ((and (not filter) (not romacs-mail-tree--only) romacs-mail-tree--query-matches)
            (hash-table-count romacs-mail-tree--query-matches)))
     budget)))

(defun romacs-mail-tree--marked-only-p ()
  "Return non-nil when showing the full thread with search matches marked."
  (and romacs-mail-tree--query-matches
       (not (or romacs-mail-tree--filter romacs-mail-tree--only (romacs-list-rows-filter-text)))))

(defun romacs-mail-tree--clear-hint ()
  "Return the key hint clearing the current filter or search marks."
  (if (romacs-mail-tree--marked-only-p)
      (romacs-key-hint "\\[romacs-mail-tree-clear-filter] unmark" 'romacs-mail-muted)
    (romacs-key-hints '(romacs-mail-tree-clear-filter) 'romacs-mail-muted)))

(defun romacs-mail-tree--header-hints-str (clearable room)
  "Format tree header hints fitting within ROOM columns for CLEARABLE state."
  (if (<= room 6)
      ""
    (if (not clearable)
        (romacs-key-hints romacs-mail-tree--header-hints 'romacs-mail-muted room)
      (let* ((lead (romacs-mail-tree--clear-hint))
             (sep (propertize " · " 'face 'romacs-mail-muted))
             (rest-cmds (remq 'romacs-mail-tree-filter romacs-mail-tree--header-hints))
             (rest-room (- room (string-width lead) (string-width sep)))
             (rest (if (> rest-room 6) (romacs-key-hints rest-cmds 'romacs-mail-muted rest-room) "")))
        (cond ((> (string-width lead) room) "")
              ((string-empty-p rest) lead)
              (t (concat lead sep rest)))))))

(defun romacs-mail-tree--header-line ()
  "Build the header line of a tree buffer."
  (let* ((rows romacs-mail-tree--rows)
         (win (get-buffer-window (current-buffer)))
         (width (if win (window-body-width win) (frame-width)))
         (narrow (romacs-mail-tree--narrow-p width))
         (clearable (romacs-mail-tree--clearable-p))
         (clear-w (if clearable (string-width (romacs-mail-tree--clear-hint)) 0))
         (subject (or (and (> (length rows) 0) (gethash "subject" (aref rows 0))) "Loading thread..."))
         (parts (and (> (length rows) 0) (romacs-mail-tree--summary-parts (romacs-mail-tree--thread-summary))))
         (counts (concat (if parts (concat "  " (car parts)) "")
                         (if romacs-mail-tree--truncated
                             (propertize (format " · first %d shown" (length rows)) 'face 'romacs-mail-count) "")))
         (avail (max 0 (- width clear-w 4)))
         (min-f (romacs-mail-find-min-badge-width (or romacs-mail-tree--filter (romacs-list-rows-filter-text))
                                                  romacs-mail-tree--only romacs-mail-tree--query-matches avail))
         (icon (romacs-mail-icon 'mail 'romacs-mail-section))
         (icon-str (if (or (string-empty-p icon) narrow) " " (concat " " icon " ")))
         (lead-room (min (if narrow 24 66) (max 0 (- avail min-f (string-width icon-str)))))
         (lead (if (> lead-room 0)
                   (concat icon-str (propertize (romacs-mail-truncate-width subject lead-room) 'face 'romacs-mail-header-subject))
                 ""))
         (counts (if (and clearable (> (+ (string-width lead) (string-width counts) min-f) avail)) "" counts))
         (filter (romacs-mail-tree--header-filter (- avail (string-width lead) (string-width counts))))
         (details (if (and parts (not narrow) (not clearable)) (concat "  " (cdr parts)) ""))
         (used (+ (string-width lead) (string-width counts) (string-width filter)))
         (details (if (<= (+ used (string-width details) (max 24 (+ clear-w 6))) width) details ""))
         (hints (romacs-mail-tree--header-hints-str clearable (- width used (string-width details) 4))))
    (romacs-mail-find-escape-header
     (concat lead counts filter details (if (string-empty-p hints) "" (concat "   " hints))))))

;;; Loading

(defun romacs-mail-tree--fetch (&optional first)
  "Fetch this tree's rows; FIRST places point on the first unread row."
  (let ((buf (current-buffer))
        (gen (cl-incf romacs-mail-tree--generation))
        (req-query romacs-mail-tree--query))
    (romacs-mail-request
     "tree" (if req-query
                (romacs-agent-rpc-object "thread" romacs-mail-tree--thread-id
                                         "query" req-query
                                         "utc_offset" (or (car (current-time-zone)) 0))
              (romacs-agent-rpc-object "thread" romacs-mail-tree--thread-id))
     (lambda (result err)
       (when (buffer-live-p buf)
         (with-current-buffer buf
           (when (= romacs-mail-tree--generation gen)
             (if err
                 (romacs-mail--notify (format "Tree failed: %s" (or (gethash "message" err) "error")) 'error)
               (setq romacs-mail-tree--truncated (eq (gethash "truncated" result) t))
               (when (equal req-query romacs-mail-tree--query)
                 (romacs-mail-tree--take-matches result))
               (romacs-mail-tree--apply (gethash "rows" result) first)))))))))

(defun romacs-mail-tree--take-matches (result)
  "Keep the search's matches and terms a `tree' RESULT gives."
  (let ((matches (gethash "matches" result))
        (terms (gethash "terms" result)))
    (setq romacs-mail-tree--query-terms (and (vectorp terms) (append terms nil))
          romacs-mail-tree--query-matches
          (and (vectorp matches) (> (length matches) 0)
               (let ((table (make-hash-table :test #'eql)))
                 (seq-doseq (id matches) (puthash id t table))
                 table)))))

(defun romacs-mail-tree--same-shape-p (old new)
  "Return non-nil when row vectors OLD and NEW hold the same ids in order."
  (and (= (length old) (length new))
       (cl-every (lambda (a b) (eql (gethash "id" a) (gethash "id" b))) old new)))

(defun romacs-mail-tree--apply (rows first)
  "Take ROWS (a vector) as this tree's; FIRST places point on the first unread row."
  (let ((rows (if (vectorp rows) rows []))
        (by-id (make-hash-table :test #'eql))
        (keep (romacs-mail-tree--id-at-point)))
    (seq-doseq (row rows) (puthash (gethash "id" row) row by-id))
    (romacs-mail-tree--fill-snippets by-id)
    ;; Under a filter, a changed tag can change what matches: what shows
    ;; is worked out again, not only drawn again.
    (let ((in-place (and (not first) romacs-mail-tree--source
                         (not (or romacs-mail-tree--filter romacs-mail-tree--only
                                  romacs-mail-tree--query-matches))
                         (romacs-mail-tree--same-shape-p romacs-mail-tree--rows rows))))
      (setq romacs-mail-tree--rows rows
            romacs-mail-tree--by-id by-id
            romacs-mail-tree--summary-cache nil)
      (when (> (length rows) 0)
        (romacs-mail-rename-for-subject "*romacs-mail-tree:" "Mail" (gethash "subject" (aref rows 0))))
      (setq-local romacs-mail-author-palette (romacs-mail-author-palette rows))
      (if in-place
          (romacs-mail-tree--refresh-in-place)
        (romacs-mail-tree--redisplay keep)
        (when first
          (let ((at (romacs-mail-tree--first-row romacs-mail-tree--visible)))
            (when (> (length romacs-mail-tree--visible) 0)
              (romacs-mail-tree--goto (gethash "id" (aref romacs-mail-tree--visible at)))
              (romacs-mail-find-mark-row)
              (romacs-mail-tree--mark-ancestors))))))
    (force-mode-line-update)))

(defun romacs-mail-tree--first-row (visible)
  "Index in VISIBLE of the row a tree opens on: the first unread match,
else the first match (rows that show as context do not match), else the
first unread row, else the first."
  (let ((match (lambda (row) (romacs-mail-tree--matching-p row))))
    (or (and romacs-mail-tree--query-matches
             (or (romacs-mail-tree--find visible -1 1
                                         (lambda (row) (and (funcall match row) (romacs-mail-tree--unread-p row))))
                 (romacs-mail-tree--find visible -1 1 match)))
        (romacs-mail-tree--find-unread visible -1 1)
        0)))

(defun romacs-mail-tree--on-changed (params)
  "Refetch open trees whose thread appears in `changed' PARAMS."
  (let* ((vec (and (hash-table-p params) (gethash "threads" params)))
         (ids (and (vectorp vec) (append vec nil))))
    (dolist (buf (buffer-list))
      (with-current-buffer buf
        (when (and (derived-mode-p 'romacs-mail-tree-mode)
                   romacs-mail-tree--thread-id
                   (or (null ids) (memq romacs-mail-tree--thread-id ids)))
          (if (and ids (> romacs-mail-tree--own-changes 0))
              (cl-decf romacs-mail-tree--own-changes)
            (romacs-mail-tree--fetch)))))))

(defun romacs-mail-tree--on-reconnect ()
  "Refetch every open tree after the daemon reconnects."
  (dolist (buf (buffer-list))
    (with-current-buffer buf
      (when (and (derived-mode-p 'romacs-mail-tree-mode) romacs-mail-tree--thread-id)
        (setq romacs-mail-tree--own-changes 0)
        (romacs-mail-tree--fetch)))))

(add-hook 'romacs-mail-changed-functions #'romacs-mail-tree--on-changed)

(defun romacs-mail-tree--fill-snippets (by-id)
  "Give the rows of BY-ID the snippets this tree has."
  (when romacs-mail-tree--snippets
    (maphash (lambda (id text)
               (when-let* ((row (gethash id by-id)))
                 (puthash "snippet" text row)))
             romacs-mail-tree--snippets)))

(defun romacs-mail-tree--on-snippets (params)
  "Fill the snippets of `snippets' event PARAMS into the open tree of its
thread, its rows each in its place."
  (let ((thread (gethash "thread" params))
        (snippets (gethash "snippets" params)))
    (when (hash-table-p snippets)
      (dolist (buf (buffer-list))
        (with-current-buffer buf
          (when (and (derived-mode-p 'romacs-mail-tree-mode)
                     (eql romacs-mail-tree--thread-id thread))
            (unless romacs-mail-tree--snippets
              (setq romacs-mail-tree--snippets (make-hash-table :test #'eql)))
            (maphash (lambda (id text)
                       (puthash (string-to-number id) text romacs-mail-tree--snippets))
                     snippets)
            (when romacs-mail-tree--source
              (romacs-mail-tree--fill-snippets romacs-mail-tree--by-id)
              (setq romacs-mail-tree--summary-cache nil)
              ;; A filter matches snippets too: what shows is worked out again.
              (if (or romacs-mail-tree--filter romacs-mail-tree--only)
                  (romacs-mail-tree--redisplay (romacs-mail-tree--id-at-point))
                (romacs-mail-tree--refresh-in-place)))))))))

(add-hook 'romacs-mail-snippets-functions #'romacs-mail-tree--on-snippets)
(add-hook 'romacs-mail-reconnect-functions #'romacs-mail-tree--on-reconnect)

;;; Opening messages

(defun romacs-mail-tree--viewer-buffer ()
  "Return this tree's message buffer, made again when it was killed."
  (unless (buffer-live-p romacs-mail-tree--viewer)
    (setq romacs-mail-tree--viewer
          (get-buffer-create (format "*romacs-mail-message: %s*" romacs-mail-tree--thread-id))))
  romacs-mail-tree--viewer)

(defun romacs-mail-tree--mark-read-locally (row)
  "Show ROW read now; the daemon's `changed' for it is then not refetched."
  (when (romacs-mail-tree--unread-p row)
    (puthash "tags" (vconcat (remove "unread" (romacs-mail-tree--tags row))) row)
    (setq romacs-mail-tree--summary-cache nil)
    (cl-incf romacs-mail-tree--own-changes)
    (romacs-mail-tree--refresh-in-place (list (gethash "id" row)))))

(defun romacs-mail-tree--marked-terms ()
  "The words rows and opened messages mark: the filter's, else the search's."
  (mapcar (lambda (term) (string-trim-right term "\\*"))
          (or (romacs-mail-tree--text-terms romacs-mail-tree--filter)
              romacs-mail-tree--query-terms)))

(defun romacs-mail-tree--mark-viewer ()
  "Mark the words of `romacs-mail-tree--marked-terms' in the message buffer."
  (when (buffer-live-p romacs-mail-tree--viewer)
    (let ((terms (romacs-mail-tree--marked-terms)))
      (with-current-buffer romacs-mail-tree--viewer (romacs-mail-show-mark-terms terms)))))

(defun romacs-mail-tree-message-read (tree id)
  "Show message ID read in TREE: its viewer has just asked the daemon to."
  (when (buffer-live-p tree)
    (with-current-buffer tree
      (when-let* ((row (and romacs-mail-tree--by-id (gethash id romacs-mail-tree--by-id))))
        (romacs-mail-tree--mark-read-locally row)))))

(defun romacs-mail-tree--index-of (id)
  "Return the index in `romacs-mail-tree--visible' of message ID, else point's."
  (or (and id romacs-mail-tree--index (gethash id romacs-mail-tree--index))
      (romacs-mail-tree--visible-index)))

(defun romacs-mail-tree-last-matching-p (tree &optional id)
  "Return non-nil when no matching message follows ID in TREE."
  (with-current-buffer tree
    (null (romacs-mail-tree--find romacs-mail-tree--visible
                                  (romacs-mail-tree--index-of id) 1
                                  #'romacs-mail-tree--matching-p))))

(defun romacs-mail-tree--viewer-ops (tree)
  "Return the callbacks TREE gives its message buffer."
  (list :step (lambda (n id viewer) (romacs-mail-tree-step tree n id viewer))
        :last-p (lambda (id) (romacs-mail-tree-last-matching-p tree id))
        :target (lambda (id) (romacs-mail-tree-message-target tree id))
        :read (lambda (id) (romacs-mail-tree-message-read tree id))))

(defun romacs-mail-tree-step (tree n &optional id viewer)
  "Move TREE to the next matching message after ID (previous when N < 0).
Shows that message in VIEWER (else TREE's message buffer) and returns its
id, or nil when there is no such message."
  (with-current-buffer tree
    (let ((next (romacs-mail-tree--find romacs-mail-tree--visible
                                        (romacs-mail-tree--index-of id)
                                        (if (< n 0) -1 1)
                                        #'romacs-mail-tree--matching-p)))
      (if (null next)
          (progn (message "No such message") nil)
        (let ((next-id (gethash "id" (aref romacs-mail-tree--visible next)))
              (buf (or viewer (romacs-mail-tree--viewer-buffer))))
          (romacs-mail-tree--goto next-id)
          (dolist (win (get-buffer-window-list tree nil t))
            (set-window-point win (point)))
          (romacs-mail-find-mark-row)
          (romacs-mail-show-message-in buf romacs-mail-tree--thread-id next-id tree
                                       (romacs-mail-tree--marked-terms)
                                       (romacs-mail-tree--viewer-ops tree))
          next-id)))))

(defun romacs-mail-tree--viewer-message (id)
  "Return the message the viewer shows when it is message ID, else nil."
  (let ((viewer romacs-mail-tree--viewer))
    (and (buffer-live-p viewer)
         (with-current-buffer viewer
           (and (eql romacs-mail-show--message-id id) (car romacs-mail-show--messages))))))

(defun romacs-mail-tree--with-message (fn &optional id)
  "Call FN with the full message (as `show' gives it) of message ID, else
of the row at point."
  (let* ((id (or id (gethash "id" (romacs-mail-tree--row-at-point))))
         (shown (romacs-mail-tree--viewer-message id)))
    (require 'romacs-mail-send)
    (if shown
        (funcall fn shown)
      (romacs-mail-request
       "show" (romacs-agent-rpc-object "message" id)
       (lambda (result err)
         (let ((msgs (and (hash-table-p result) (gethash "messages" result))))
           (if (or err (not (vectorp msgs)) (= (length msgs) 0))
               (romacs-mail--notify "Could not load the message" 'error)
             (funcall fn (aref msgs 0)))))))))

(defun romacs-mail-tree-message-target (tree &optional id)
  "What the shared mail commands act on for message ID in TREE.
Falls back to TREE's row at point when ID is nil."
  (with-current-buffer tree
    (romacs-mail-tree--target (or id (romacs-mail-tree--id-at-point)))))

(defun romacs-mail-tree--target (&optional id)
  "What the shared mail commands act on: message ID's row, else the one at point."
  (let* ((row (if id
                  (or (gethash id romacs-mail-tree--by-id) (user-error "No such message here"))
                (romacs-mail-tree--row-at-point)))
         (thread (format "thread:%d" romacs-mail-tree--thread-id))
         (shown (romacs-mail-tree--viewer-message (gethash "id" row))))
    (list :query (format "id:%S" (gethash "message_id" row))
          :tags (romacs-mail-tree--tags row)
          :all (if (or romacs-mail-tree--filter romacs-mail-tree--only)
                   ;; A filter's matches; its dim context rows are not.
                   (romacs-mail-query-within
                    thread (cl-loop for shown across romacs-mail-tree--visible
                                    unless (gethash (gethash "id" shown) romacs-mail-tree--context)
                                    collect (format "id:%S" (gethash "message_id" shown))))
                 thread)
          :with-message (let ((tree (current-buffer)) (id (gethash "id" row)))
                          (lambda (fn) (with-current-buffer tree (romacs-mail-tree--with-message fn id))))
          :stash (list :id (gethash "message_id" row) :from (gethash "from" row)
                       :to (and shown (gethash "to" shown)) :subject (gethash "subject" row)
                       :path (and shown (gethash "path" shown))
                       :tags (romacs-mail-tree--tags row) :query thread))))

;;; Commands

(defun romacs-mail-tree--move-to-index (index)
  "Move to the shown row at INDEX, or say there is none."
  (if index
      (romacs-mail-tree--goto (gethash "id" (aref romacs-mail-tree--visible index)))
    (message "No such message")))

(defun romacs-mail-tree-next-matching ()
  "Move to the next message matching the filter (any, without one)."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tree--move-to-index
   (romacs-mail-tree--find romacs-mail-tree--visible (romacs-mail-tree--visible-index) 1
                           #'romacs-mail-tree--matching-p)))

(defun romacs-mail-tree-previous-matching ()
  "Move to the previous message matching the filter (any, without one)."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tree--move-to-index
   (romacs-mail-tree--find romacs-mail-tree--visible (romacs-mail-tree--visible-index) -1
                           #'romacs-mail-tree--matching-p)))

(defun romacs-mail-tree-next-unread ()
  "Move to the next unread message."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tree--move-to-index
   (romacs-mail-tree--find-unread romacs-mail-tree--visible (romacs-mail-tree--visible-index) 1)))

(defun romacs-mail-tree-previous-unread ()
  "Move to the previous unread message."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tree--move-to-index
   (romacs-mail-tree--find-unread romacs-mail-tree--visible (romacs-mail-tree--visible-index) -1)))

(defun romacs-mail-tree-next-sibling ()
  "Move to the next reply to the same message."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tree--move-to-index
   (romacs-mail-tree--sibling romacs-mail-tree--visible (romacs-mail-tree--visible-index) 1)))

(defun romacs-mail-tree-previous-sibling ()
  "Move to the previous reply to the same message."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tree--move-to-index
   (romacs-mail-tree--sibling romacs-mail-tree--visible (romacs-mail-tree--visible-index) -1)))

(defun romacs-mail-tree-parent ()
  "Move to the message this one replies to."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tree--move-to-index
   (romacs-mail-tree--parent-index romacs-mail-tree--visible (romacs-mail-tree--visible-index))))

(defun romacs-mail-tree-toggle-subtree ()
  "Hide or show the replies under the message at point."
  (interactive nil romacs-mail-tree-mode)
  (let ((id (gethash "id" (romacs-mail-tree--row-at-point))))
    (when (and (not (and romacs-mail-tree--collapsed (gethash id romacs-mail-tree--collapsed)))
               (= 0 (romacs-mail-tree--fold-count romacs-mail-tree--rows id)))
      (user-error "No replies to fold"))
    (unless romacs-mail-tree--collapsed
      (setq romacs-mail-tree--collapsed (make-hash-table :test #'eql)))
    (if (gethash id romacs-mail-tree--collapsed)
        (remhash id romacs-mail-tree--collapsed)
      (puthash id t romacs-mail-tree--collapsed))
    (romacs-mail-tree--redisplay id)))

(defun romacs-mail-tree--refilter (&optional keep-id)
  "Show the rows the filter keeps, point on KEEP-ID's row, else the first match."
  (let ((keep (or keep-id (romacs-mail-tree--id-at-point))))
    (romacs-mail-tree--redisplay)
    (let* ((at (and keep (gethash keep romacs-mail-tree--index)))
           (index (if (and at (romacs-mail-tree--matching-p (aref romacs-mail-tree--visible at)))
                      at
                    (romacs-mail-tree--find romacs-mail-tree--visible -1 1 #'romacs-mail-tree--matching-p))))
      (when index (romacs-mail-tree--goto (gethash "id" (aref romacs-mail-tree--visible index))))
      ;; Typed in the minibuffer, the tree's windows keep their own points.
      (dolist (window (get-buffer-window-list nil nil t))
        (set-window-point window (point)))
      (romacs-mail-find-mark-row)
      (romacs-mail-tree--mark-ancestors)
      (romacs-mail-tree--tell-reader)
      (force-mode-line-update))))

(defun romacs-mail-tree--set-filter (text)
  "Filter the tree by TEXT; nil or blank shows every message.
Its words go to the daemon, the tree following its answer."
  (let ((text (and text (not (string-blank-p text)) (string-trim text))))
    (unless (equal text romacs-mail-tree--filter)
      (setq romacs-mail-tree--filter text romacs-mail-tree--found nil)
      (let ((words (romacs-mail-tree--text-terms text)))
        (if (and words (romacs-mail-find-capable-p "filter"))
            (romacs-mail-tree--ask-filter words)
          (cl-incf romacs-mail-tree--filter-generation)
          (romacs-mail-tree--refilter)
          (romacs-mail-tree--mark-viewer))))))

(defun romacs-mail-tree--ask-filter (words)
  "Ask the daemon which messages hold WORDS; filter by its answer."
  (let ((tree (current-buffer))
        (gen (cl-incf romacs-mail-tree--filter-generation)))
    (romacs-mail-tree--tell-reader t)
    (force-mode-line-update)
    (romacs-mail-request
     "filter" (romacs-agent-rpc-object "thread" romacs-mail-tree--thread-id "words" (vconcat words))
     (lambda (result err)
       (when (buffer-live-p tree)
         (with-current-buffer tree
           (when (= gen romacs-mail-tree--filter-generation)
             (let ((found (make-hash-table :test #'eql)))
               (unless err
                 (seq-doseq (m (gethash "matches" result))
                   (puthash (gethash "id" m) m found)))
               (setq romacs-mail-tree--found found))
             (romacs-mail-tree--refilter)
             (romacs-mail-tree--mark-viewer))))))))

(defvar-local romacs-mail-tree--reader nil
  "The minibuffer reading this tree's filter, told how many messages match.")

(defun romacs-mail-tree--tell-reader (&optional asking)
  "Tell the filter's reader how many messages match, or \"...\" when ASKING."
  (when (buffer-live-p romacs-mail-tree--reader)
    (romacs-mail-find-status
     (cond ((or asking (and romacs-mail-tree--filter (not (romacs-mail-tree--filter-ready-p)))) "...")
           ((not romacs-mail-tree--filter) "")
           (t (romacs-mail-find-count (- (length romacs-mail-tree--visible)
                                         (hash-table-count romacs-mail-tree--context))
                                      "match" "matches")))
     romacs-mail-tree--reader)))

(defun romacs-mail-tree--filter-candidates (rows)
  "Return completion candidates (`tag:TAG' and author names) for thread ROWS."
  (let ((tags (delete-dups (mapcan #'romacs-mail-tree--tags (append rows nil))))
        (authors (delete-dups (mapcar #'romacs-mail-tree--name (append rows nil)))))
    (append (mapcar (lambda (tag) (concat "tag:" tag)) (sort tags #'string<))
            (sort authors #'string<))))

(defun romacs-mail-tree--read-filter ()
  "Read a filter over the tree's header line, completing tags and authors."
  (let ((tree (current-buffer))
        (old romacs-mail-tree--filter)
        (cands (romacs-mail-tree--filter-candidates romacs-mail-tree--rows)))
    (unwind-protect
        (condition-case nil
            (minibuffer-with-setup-hook
                (lambda ()
                  (setq-local romacs-complete-preselect 'prompt)
                  (let ((mb (current-buffer)))
                    (with-current-buffer tree (setq romacs-mail-tree--reader mb) (romacs-mail-tree--tell-reader)))
                  (add-hook 'after-change-functions
                            (lambda (&rest _)
                              (let ((text (minibuffer-contents-no-properties)))
                                (with-current-buffer tree (romacs-mail-tree--set-filter text))))
                            nil t))
              (romacs-mail-find-over-window
               (lambda () (completing-read "Filter: " cands nil nil old 'romacs-mail-tree--filter-history))))
          (quit (with-current-buffer tree (romacs-mail-tree--set-filter old)) (signal 'quit nil)))
      (when (buffer-live-p tree)
        (with-current-buffer tree (setq romacs-mail-tree--reader nil))))))

(defun romacs-mail-tree-filter (text)
  "Show the messages matching TEXT, words in the author, subject or snippet
and `tag:T', their ancestors dim for context.  Empty TEXT shows all."
  (interactive (list (romacs-mail-tree--read-filter)) romacs-mail-tree-mode)
  (romacs-mail-tree--set-filter text))

(defun romacs-mail-tree-filter-by-tag (tag)
  "Show the messages tagged TAG, read from this thread's tags; empty clears."
  (interactive (list (completing-read "Filter by tag: "
                                      (delete-dups (mapcan #'romacs-mail-tree--tags (append romacs-mail-tree--rows nil)))
                                      nil nil nil 'romacs-mail-tag-history))
               romacs-mail-tree-mode)
  (let ((tag (string-trim (or tag ""))))
    (romacs-mail-tree--set-filter (and (not (string-empty-p tag)) (concat "tag:" tag)))))

(defun romacs-mail-tree-clear-filter ()
  "Clear every active or pending filter and show all messages of the thread."
  (interactive nil romacs-mail-tree-mode)
  (if (not (romacs-mail-tree--clearable-p))
      (message "No filter active")
    (setq romacs-mail-tree--filter nil romacs-mail-tree--found nil romacs-mail-tree--only nil
          romacs-mail-tree--query nil romacs-mail-tree--query-matches nil romacs-mail-tree--query-terms nil)
    (cl-incf romacs-mail-tree--filter-generation)
    (if romacs-mail-tree--rows (romacs-mail-tree--refilter) (force-mode-line-update))
    (romacs-mail-tree--mark-viewer)))

(defun romacs-mail-tree-only-author ()
  "Show only the messages from the sender at point; again, show all."
  (interactive nil romacs-mail-tree-mode)
  (let ((row (romacs-mail-tree--row-at-point)))
    (setq romacs-mail-tree--only (and (not romacs-mail-tree--only) (gethash "from" row)))
    (romacs-mail-tree--refilter (gethash "id" row))))

(defun romacs-mail-tree-show-message ()
  "Open the message at point in a buffer."
  (interactive nil romacs-mail-tree-mode)
  (let* ((tree (current-buffer))
         (thread romacs-mail-tree--thread-id)
         (id (gethash "id" (romacs-mail-tree--row-at-point)))
         (terms (romacs-mail-tree--marked-terms))
         (buf (romacs-mail-tree--viewer-buffer)))
    (pop-to-buffer-same-window buf)
    (romacs-mail-show-message-in buf thread id tree terms
                                 (romacs-mail-tree--viewer-ops tree))))

(defun romacs-mail-tree-reply ()
  "Reply to all recipients of the message at point."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tree--with-message (lambda (m) (romacs-mail-reply m t))))

(defun romacs-mail-tree-reply-sender ()
  "Reply to the sender of the message at point."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tree--with-message (lambda (m) (romacs-mail-reply m nil))))

(defun romacs-mail-tree-forward ()
  "Forward the message at point."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tree--with-message #'romacs-mail-forward))

(defun romacs-mail-tree--last-matching-p ()
  "Return non-nil when no matching message follows the one at point."
  (null (romacs-mail-tree--find romacs-mail-tree--visible (romacs-mail-tree--visible-index) 1
                                #'romacs-mail-tree--matching-p)))

(defun romacs-mail-tree-archive-message-then-next ()
  "Archive the message at point, then move to the next matching one."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-archive)
  (unless (romacs-mail-tree--last-matching-p) (romacs-mail-tree-next-matching)))

(defun romacs-mail-tree-archive-message-then-next-or-exit ()
  "Archive the message at point, then move to the next matching one or quit."
  (interactive nil romacs-mail-tree-mode)
  (let ((last (romacs-mail-tree--last-matching-p)))
    (romacs-mail-archive)
    (if last (quit-window) (romacs-mail-tree-next-matching))))

(defun romacs-mail-tree-archive-thread ()
  "Archive every message of the thread."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tag-thread romacs-mail-tree--thread-id '("archived") '("inbox" "unread")))
(defun romacs-mail-tree-archive-thread-then-exit ()
  "Archive every message of the thread, then quit."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-tree-archive-thread)
  (quit-window))
(defun romacs-mail-tree-refresh ()
  "Fetch the tree again."
  (interactive nil romacs-mail-tree-mode)
  (setq romacs-mail-tree--own-changes 0)
  (romacs-mail-tree--fetch))
(defun romacs-mail-tree-toggle-view ()
  "Show this thread flat, every message in one buffer."
  (interactive nil romacs-mail-tree-mode)
  (romacs-mail-show-flat romacs-mail-tree--thread-id t))

(keymap-popup-define romacs-mail-tree-mode-map
  "Mail Tree"
  :parent romacs-list-rows-mode-map
  :group "Move"
  "n" ("Next matching" romacs-mail-tree-next-matching)
  "p" ("Previous matching" romacs-mail-tree-previous-matching)
  "N" ("Next message" romacs-list-next)
  "P" ("Previous message" romacs-list-previous)
  "}" ("Next unread" romacs-mail-tree-next-unread)
  "{" ("Previous unread" romacs-mail-tree-previous-unread)
  "]" ("Next sibling" romacs-mail-tree-next-sibling)
  "[" ("Previous sibling" romacs-mail-tree-previous-sibling)
  "^" ("Parent" romacs-mail-tree-parent)
  :group "Read"
  "RET" ("Open message" romacs-mail-tree-show-message)
  "SPC" ("Scroll down" scroll-up-command)
  "DEL" ("Scroll up" scroll-down-command)
  :group "View"
  "/" ("Filter" romacs-mail-tree-filter)
  "L" ("Clear filter" romacs-mail-tree-clear-filter)
  "t" ("Filter by tag" romacs-mail-tree-filter-by-tag)
  "O" ("Only this author" romacs-mail-tree-only-author)
  "H" ("Fold replies" romacs-mail-tree-toggle-subtree)
  "T" ("Flat view" romacs-mail-tree-toggle-view)
  :group "Tag"
  "a" ("Archive, next" romacs-mail-tree-archive-message-then-next)
  "x" ("Archive, next or quit" romacs-mail-tree-archive-message-then-next-or-exit)
  "A" ("Archive thread" romacs-mail-tree-archive-thread)
  "X" ("Archive thread, quit" romacs-mail-tree-archive-thread-then-exit)
  "+" ("Add tags" romacs-mail-add-tag)
  "-" ("Remove tags" romacs-mail-remove-tag)
  "*" ("Tag thread" romacs-mail-tag-all)
  "k" ("Tag menu" romacs-mail-tag-jump)
  :group "Message"
  "d" ("Delete" romacs-mail-delete)
  "c" ("Copy" :keymap romacs-mail-stash-map)
  "V" ("Raw message" romacs-mail-view-raw)
  "w" ("Save attachment" romacs-mail-save-attachment)
  "|" ("Pipe message" romacs-mail-pipe-message)
  :group "Compose"
  "r" ("Reply" romacs-mail-tree-reply-sender)
  "R" ("Reply all" romacs-mail-tree-reply)
  "f" ("Forward" romacs-mail-tree-forward)
  "m" ("New message" romacs-mail-compose)
  :group "Mail"
  "s" ("Search" romacs-mail-search)
  "j" ("Saved search" romacs-mail-jump)
  "G" ("Sync" romacs-mail-sync)
  "=" ("Refresh" romacs-mail-tree-refresh)
  "?" ("Help" romacs-mail-tree-help)
  "q" ("Quit" quit-window))
;; Keys that repeat another's command: bound, not listed in the menu.
(keymap-set romacs-mail-tree-mode-map "l" #'romacs-mail-tree-filter)
(keymap-set romacs-mail-tree-mode-map "<remap> <isearch-forward>" #'isearch-forward)
(keymap-set romacs-mail-tree-mode-map "g" #'romacs-mail-tree-refresh)
(keymap-set romacs-mail-tree-mode-map "TAB" #'romacs-mail-tree-toggle-subtree)

(defun romacs-mail-tree-help ()
  "Open the floating glass command menu for `romacs-mail-tree-mode'."
  (interactive nil romacs-mail-tree-mode)
  (keymap-popup romacs-mail-tree-mode-map))
(defun romacs-mail-tree--one-band ()
  "Leave the row band to `romacs-mail-find-mark-row': the list's
own `hl-line' moves only after a command in the tree, so a filter typed
in the minibuffer would leave it on a row point left."
  (hl-line-mode -1))
(define-derived-mode romacs-mail-tree-mode romacs-list-rows-mode "Mail-Tree"
  "Major mode for viewing a mail thread as a tree.
\\{romacs-mail-tree-mode-map}"
  :interactive nil
  (setq-local romacs-list-rows-columns romacs-mail-tree--columns
              romacs-list-rows-filter-command #'romacs-mail-tree-filter
              truncate-string-ellipsis "…"
              romacs-mail-target-function #'romacs-mail-tree--target
              header-line-format '(:eval (romacs-mail-tree--header-line))
              romacs-list-empty-function (lambda () (propertize "Loading thread..." 'face 'romacs-mail-muted))
              revert-buffer-function (lambda (&rest _) (romacs-mail-tree-refresh)))
  (add-hook 'window-size-change-functions #'romacs-mail-tree--resized nil t)
  (add-hook 'post-command-hook #'romacs-mail-find-mark-row nil t)
  (add-hook 'post-command-hook #'romacs-mail-tree--mark-ancestors nil t)
  (add-hook 'window-selection-change-functions #'romacs-mail-find-mark-row nil t)
  (add-hook 'romacs-list-highlight-hook #'romacs-mail-find-mark-row nil t)
  (add-hook 'romacs-list-highlight-hook #'romacs-mail-tree--mark-ancestors nil t))

(defun romacs-mail-tree--find-buffer (thread-id)
  "Return the live `romacs-mail-tree-mode' buffer for THREAD-ID, or nil."
  (cl-find-if (lambda (b)
                (with-current-buffer b
                  (and (derived-mode-p 'romacs-mail-tree-mode)
                       (eql romacs-mail-tree--thread-id thread-id))))
              (buffer-list)))

;;;###autoload
(defun romacs-mail-tree (thread-id &optional query)
  "Show mail thread THREAD-ID as a tree; press RET to open a message.
QUERY, the search it was found by, marks the messages it matches."
  (interactive "nThread ID: ")
  (let ((buf (or (romacs-mail-tree--find-buffer thread-id)
                 (get-buffer-create (format "*romacs-mail-tree: %s*" thread-id)))))
    (with-current-buffer buf
      (unless (derived-mode-p 'romacs-mail-tree-mode)
        (romacs-mail-tree-mode))
      (setq romacs-mail-tree--thread-id thread-id
            romacs-mail-tree--query (and query (not (member (string-trim query) '("" "*"))) query)
            romacs-mail-tree--query-matches nil
            romacs-mail-tree--query-terms nil
            ;; Opened anew, a buried tree forgets how it was narrowed.
            romacs-mail-tree--filter nil
            romacs-mail-tree--found nil
            romacs-mail-tree--only nil)
      ;; No fold hides what a search found.
      (when romacs-mail-tree--query
        (setq romacs-mail-tree--collapsed nil))
      (cl-incf romacs-mail-tree--filter-generation))
    (pop-to-buffer-same-window buf)
    (with-current-buffer buf
      (romacs-mail-tree--fetch t))
    buf))

;; A mode hook: `romacs-list-mode' turns `hl-line-mode' on after the mode's body.
(add-hook 'romacs-mail-tree-mode-hook #'romacs-mail-tree--one-band)

(provide 'romacs-mail-tree)
;;; romacs-mail-tree.el ends here

;;; romacs-agent-task-read.el --- A task's progress and history, as MCP reads them  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; What an orchestrator reads of a task it manages, as plain data: what it
;; does now, from its summary (`romacs-agent-summary'), and its latest
;; history as a page of items, as T3 Code's thread_read gives a thread's.
;;
;; The history is read through the readers its chat reads with
;; (`romacs-agent-log-source-fill'), never a copy: its harness's own logs,
;; live or not, as far as the harness has written them; a live ring host's
;; snapshot when it has none (agy); else its journal or old SQLite records.
;; Each read takes a log's end, at most `romacs-agent-history-view-bytes' of
;; it, or an old chat's latest `romacs-agent-task-read--records', so a huge
;; transcript never holds the editor.  Positions count items from the
;; read's start: the history's own unless it was cut (historyCut).  An
;; item's id is its record's place (its transcript coordinate, seq or tool
;; id).  A harness log only grows, so what was read of it keeps its ids and
;; positions; a message still streaming shows once its harness writes it.

;;; Code:

(require 'cl-lib)
(require 'seq)
(require 'subr-x)
(require 'romacs-mcp)
(require 'romacs-agent)
(require 'romacs-agent-summary)
(require 'romacs-agent-handoff)
(require 'romacs-agent-history)
(require 'romacs-agent-events)

;;; Progress: what a task does now

(defun romacs-agent-task-read--name (value)
  "VALUE, a symbol or a string, as a plain string; :null for nil."
  (cond ((null value) :null)
        ((symbolp value) (symbol-name value))
        ((stringp value) (substring-no-properties value))
        (t (format "%s" value))))

(defun romacs-agent-task-read--worker (row)
  "Worker ROW of a session (`romacs-agent-summary-children-rows') as an
object: a delegated thread by its taskId, a harness's own subagent or
command by its tool id, each with its state key and what it says it
does; fields it has none of are left out."
  (let ((object (romacs-mcp--object))
        (thread (plist-get row :id)))
    (pcase-dolist (`(,key . ,value)
                   `(("kind" . ,(cond (thread "thread") ((plist-get row :subagent) "subagent") (t "command")))
                     ("id" . ,(or thread (plist-get row :tool)))
                     ("taskId" . ,thread)
                     ("title" . ,(plist-get row :title))
                     ("state" . ,(plist-get row :state))
                     ("stateKey" . ,(plist-get row :key))
                     ("activity" . ,(plist-get row :activity))
                     ("unit" . ,(plist-get row :unit))))
      (when value (puthash key (romacs-agent-task-read--name value) object)))
    object))

(defun romacs-agent-task-read-progress (summary)
  "What the session SUMMARY says (`romacs-agent-summary') does now, as an
object: its state key as its views show it, what it does, the tool its
turn runs, when that turn began and when it was last active, the unit it
watches, its context used of its window, and its workers
\(`romacs-agent-task-read--worker'), each :null when it has none."
  (let ((null (lambda (v) (or v :null))))
    (romacs-mcp--object
     "stateKey" (romacs-agent-task-read--name (romacs-agent-summary-state-key summary))
     "activity" (romacs-agent-task-read--name (romacs-agent-summary-activity summary))
     "activeTool" (romacs-agent-task-read--name (romacs-agent-summary-active-tool summary))
     "turnStartedAt" (funcall null (romacs-agent-summary-turn-start summary))
     "lastActivityAt" (funcall null (romacs-agent-summary-last-time summary))
     "watchUnit" (romacs-agent-task-read--name (romacs-agent-summary-watch-unit summary))
     "contextUsed" (funcall null (romacs-agent-summary-context-used summary))
     "contextWindow" (funcall null (romacs-agent-summary-context-window summary))
     "workers" (vconcat (mapcar #'romacs-agent-task-read--worker (romacs-agent-summary-children-rows summary))))))

(defun romacs-agent-task-read-workers-active (summary)
  "How many of the session SUMMARY says's workers still go on: their state
key one of `romacs-agent-ui--live-keys'."
  (cl-count-if (lambda (row) (memq (plist-get row :key) romacs-agent-ui--live-keys))
               (romacs-agent-summary-children-rows summary)))

;;; Reading: a session's latest events, bounded

(declare-function romacs--harness-log-open "crates/romacs-vm/src/prims/agent_log.rs" (logs &optional harness))
(declare-function romacs--harness-log-fill "crates/romacs-vm/src/prims/agent_log.rs" (handle direction lines bytes scan))

(defconst romacs-agent-task-read--records 4000
  "The most of an old chat's SQLite records a read replays, those just
before its journal's page.")

(defun romacs-agent-task-read--budget ()
  "How much of a log's end a read takes: (LINES BYTES SCAN), as
`romacs--harness-log-fill' takes it, `romacs-agent-history-view-bytes' of it."
  (list most-positive-fixnum romacs-agent-history-view-bytes romacs-agent-history-view-bytes))

(defun romacs-agent-task-read--plan-events (plan)
  "The events of segment PLAN's newest run when it is a harness log, its
end read within `romacs-agent-task-read--budget', to where its harness
has written it: (EVENTS . CUT), CUT whether history before them was left
unread (the run's start, or runs before it); nil when the newest
segment's is no log to read (missing, empty, its harness keeps none) or
shows nothing yet: an older one is never taken for the current."
  (when-let* ((run (car (last plan)))
              ((eq (plist-get run :kind) 'paged))
              ;; Adjacent logs of one harness are one run: its newest is
              ;; the newest segment's.
              (newest (car (last (plist-get run :paths))))
              ((< 0 (or (file-attribute-size (file-attributes (if (consp newest) (car newest) newest))) 0)))
              (read (condition-case nil
                        (romacs-agent-history-open-run run (romacs-agent-task-read--budget))
                      (error nil))))
    (when (cdr read) (romacs-agent-history-close (cdr read)))
    (and (car read) (cons (car read) (or (and (cdr read) t) (not (eq run (car plan))))))))

(defun romacs-agent-task-read--run-harness (record)
  "The harness RECORD, a run note, names, a symbol; nil for any other."
  (when-let* (((hash-table-p record))
              ((romacs-agent--note-p record "run"))
              (name (gethash "harness" (gethash "note" record)))
              ((stringp name)))
    (intern name)))

(defun romacs-agent-task-read--placed (session records gap)
  "SESSION's RECORDS as a replay takes them: (HARNESS . RECORDS), HARNESS
the one the first of them ran under, found without searching its records
\(`romacs-agent--harness-at' may), nil for a session that never switched
harness.  A run note first names it; one inside SQLite, its last run
note there before it (one row, indexed), else the one it began in.  Past SQLite
with GAP, records unread before them, run notes were unseen: those up to
a run note in RECORDS ran under one unknown and are left out, the note
naming the rest's; with none in them, all ran under its harness now."
  (if-let* ((start (romacs-agent--switched-from session)))
      (let* ((first (seq-find #'hash-table-p records))
             (seq (and first (gethash "seq" first)))
             (end (and (integerp seq) (romacs-agent-events-p session) (romacs-agent-events-end session)))
             (unseen (and gap (not (and end (< seq end)))))
             (switch (and unseen (cl-position-if #'romacs-agent-task-read--run-harness records))))
        (cond ((romacs-agent-task-read--run-harness first) (cons (romacs-agent-task-read--run-harness first) records))
              (switch (let ((rest (nthcdr switch records))) (cons (romacs-agent-task-read--run-harness (car rest)) rest)))
              (unseen (cons (romacs-agent-harness session) records))
              (t (let ((note (and end (romacs-agent-events-last-note session "run" (min seq end)))))
                   (cons (or (and (hash-table-p note) (stringp (gethash "harness" note)) (intern (gethash "harness" note)))
                             (intern start))
                         records)))))
    (cons nil records)))

(defun romacs-agent-task-read--replayed (session records &optional gap)
  "RECORDS, SESSION's journal records, replayed on a copy of it
\(`romacs-agent-replay-copy') as the events they raise; one that is an
event already (a `large' record's) as it is.  GAP when records before
them were left unread: those of an unknown harness are left out
\(`romacs-agent-task-read--placed')."
  (pcase-let* ((`(,harness . ,records) (romacs-agent-task-read--placed session records gap))
               (copy (romacs-agent-replay-copy session nil harness))
               (events nil)
               (romacs-agent-event-functions (list (lambda (_ event) (push event events)))))
    (setf (romacs-agent-message copy) nil)
    (dolist (record records)
      (if (hash-table-p record) (romacs-agent-replay-record copy record) (push record events)))
    (nreverse events)))

(defun romacs-agent-task-read--ring-events (session)
  "Live ring host SESSION's events from its ring's snapshot
\(`romacs-agent--fetch-ring'), when it has no harness log to read:
\(EVENTS . CUT), CUT when the ring's first record is not the first; nil
for no snapshot."
  (when-let* ((snap (romacs-agent--fetch-ring session)))
    (let* ((records (plist-get snap :records))
           (cut (and (hash-table-p (car records)) (> (gethash "seq" (car records) 1) 1))))
      (cons (romacs-agent-task-read--replayed session records cut) cut))))

(defun romacs-agent-task-read--journal-page (session)
  "The page at the end of SESSION's journal read within
`romacs-agent-task-read--budget' (`romacs--harness-log-fill'): (ITEMS .
MORE), MORE when the journal goes on above them; nil for no journal."
  (when-let* ((dir (romacs-agent-dir session))
              (journal (expand-file-name "journal.jsonl" dir))
              ((file-regular-p journal))
              (handle (condition-case nil (romacs--harness-log-open (list journal) 'journal) (error nil))))
    (unwind-protect
        (let ((page (apply #'romacs--harness-log-fill handle 'up (romacs-agent-task-read--budget))))
          (cons (plist-get page :items) (and (plist-get page :hole) t)))
      (romacs-agent-history-close handle))))

(defun romacs-agent-task-read--sqlite-records (session start end)
  "SESSION's SQLite records from seq START to seq END, oldest first."
  (let ((records nil))
    (romacs-agent-events-read session (lambda (record) (push record records)) start end)
    (nreverse records)))

(defun romacs-agent-task-read--past (records end)
  "Journal RECORDS after the last whose seq is before END, SQLite's end:
those SQLite does not hold.  Only a seq says so: a record with none (a
`large' one's notice) goes with what follows it."
  (let ((past records))
    (cl-loop for tail on records
             for seq = (and (hash-table-p (car tail)) (gethash "seq" (car tail)))
             when (and (integerp seq) (< seq end)) do (setq past (cdr tail)))
    past))

(defun romacs-agent-task-read--kept-events (session)
  "SESSION's events from its journal's last page and, an old chat's, the
SQLite records before it when that page reaches back to them (read
whole, or holding a record SQLite has): (EVENTS . CUT), CUT whether
earlier records, or the transcript it was imported from, were left
unread; nil when those show nothing.  Bounded: the page is split from
SQLite by seq (`romacs-agent-events-end', one indexed look), not by
looking for their seam in the journal, and no more than
`romacs-agent-task-read--records' SQLite records are read."
  (pcase-let* ((`(,items . ,more) (romacs-agent-task-read--journal-page session))
               (records (romacs-agent-events-journal-records items))
               (end (and (romacs-agent-events-p session) (romacs-agent-events-end session)))
               (past (if end (romacs-agent-task-read--past records end) records))
               (reach (and end (> end 1) (or (not more) (not (eq past records)))))
               (start (and reach (max 1 (- end romacs-agent-task-read--records))))
               (cut (if reach (> start 1) more))
               (events (romacs-agent-task-read--replayed
                        session (append (and reach (romacs-agent-task-read--sqlite-records session start end)) past)
                        cut)))
    (and events (cons events (and (or cut (romacs-agent-imported session)) t)))))

(defun romacs-agent-task-read-events (session)
  "SESSION's latest history as the events its chat draws, read bounded by
the readers its chat reads with: (EVENTS . CUT), CUT whether earlier
history was left unread.  Its newest segment's harness log, as far as it
has written it, live or not: what is read of it stays as it is as it
grows.  Else, live, its ring host's snapshot; else its journal's end,
with an old chat's SQLite records before it; else none.  Read from
those, history in older segments is left out, and said to be."
  (let ((plan (romacs-agent-history-segment-plan session)))
    (or (and plan (romacs-agent-task-read--plan-events plan))
        (let ((read (or (and (romacs-agent--live-host-p session) (romacs-agent-task-read--ring-events session))
                        (romacs-agent-task-read--kept-events session)
                        (list nil))))
          (cons (car read) (or (cdr read) (and plan t)))))))

;;; Items: events as T3 Code's timeline items

(defconst romacs-agent-task-read--notices
  '(status error unstarted compacted renewed exit gap seam large approval plan answered rolled-back)
  "The events the activity view lists as notices.")

(cl-defstruct (romacs-agent-task-read--fold (:constructor romacs-agent-task-read--fold-make) (:copier nil))
  "Events made into items so far: the items, newest first; the assistant
message streaming, its parts newest first and its first event; the
turn's last message; its tool calls' items by id; whether tools and
notices are items (the activity view)."
  items stream start replied (tools (make-hash-table :test #'equal)) activity)

(defun romacs-agent-task-read--anchor (event)
  "EVENT's place in its history, holding as the history grows: its
record's seq, its transcript line's coordinate, or its turn's uuid; nil
for none."
  (let ((seq (plist-get event :seq)) (at (plist-get event :at)) (uuid (plist-get event :uuid)))
    (cond ((integerp seq) (format "s%d" seq))
          ((and (consp at) (integerp (car at)) (integerp (cdr at))) (format "a%d.%d" (car at) (cdr at)))
          ((stringp uuid) (concat "u" uuid)))))

(defun romacs-agent-task-read--push (fold type event &rest fields)
  "Push an item of TYPE made at EVENT, with FIELDS (:status :title :text),
onto FOLD's items; return it."
  (let ((item (append (list :type type :anchor (romacs-agent-task-read--anchor event)
                            :time (plist-get event :time))
                      fields)))
    (push item (romacs-agent-task-read--fold-items fold))
    item))

(defun romacs-agent-task-read--flush (fold status)
  "Push the assistant message FOLD streams, if it says anything, as an
item with STATUS, the blank its reader ends it with left off; it streams
nothing after."
  (when-let* ((parts (romacs-agent-task-read--fold-stream fold))
              (text (string-trim-right (apply #'concat (reverse parts))))
              ((not (string-empty-p text))))
    (romacs-agent-task-read--push fold "assistant" (romacs-agent-task-read--fold-start fold)
                                  :status status :text text)
    (setf (romacs-agent-task-read--fold-replied fold) text))
  (setf (romacs-agent-task-read--fold-stream fold) nil (romacs-agent-task-read--fold-start fold) nil))

(defun romacs-agent-task-read--from (from)
  "Who a message came FROM (a name, or a plist naming one), as a string."
  (cond ((stringp from) from)
        ((consp from) (or (plist-get from :name) (plist-get from :id) "another session"))
        (t "another session")))

(defun romacs-agent-task-read--input (fold event)
  "Push input EVENT onto FOLD as an item: other sessions' messages, a
delegated task's wake, or the user's own prompt."
  (let ((text (plist-get event :text)) (messages (plist-get event :messages)))
    (cond (messages
           (romacs-agent-task-read--push
            fold "message" event :status "completed" :text text
            :title (concat "From " (string-join (delete-dups (mapcar #'romacs-agent-handoff-sender messages)) ", "))))
          ((romacs-agent-handoff-wake-p text)
           (romacs-agent-task-read--push fold "wake" event :status "completed" :title "Delegated tasks ended" :text text))
          (t (romacs-agent-task-read--push fold "user" event :status "completed" :text text)))))

(defun romacs-agent-task-read--tool (fold event)
  "Fold tool EVENT into FOLD: a call started is an item, running; its end
gives that item its status and output."
  (let ((id (plist-get event :id)) (tools (romacs-agent-task-read--fold-tools fold)))
    (pcase (plist-get event :state)
      ('started
       (let ((item (romacs-agent-task-read--push fold "tool" event :status "running"
                                                 :title (romacs-agent-handoff-tool-line event) :text nil)))
         (when (stringp id) (plist-put item :tool-id id) (puthash id item tools))))
      ((and (or 'completed 'failed) state)
       (when-let* ((item (gethash id tools)))
         (plist-put item :status (symbol-name state))
         (let ((output (plist-get event :output)))
           (plist-put item :text (if (stringp output) output (and output (format "%s" output))))))))))

(defun romacs-agent-task-read--notice (fold event)
  "Push EVENT onto FOLD as a notice, when the activity view lists its kind
\(`romacs-agent-task-read--notices'): a state the chat notes, an error, a
compaction, a renewal."
  (let ((type (plist-get event :type)) (text (plist-get event :text)))
    (when (and (memq type romacs-agent-task-read--notices)
               (not (and (eq type 'status) (member text '("requesting" "selection armed")))))
      (romacs-agent-task-read--push
       fold "notice" event :status (if (memq type '(error unstarted)) "failed" "completed")
       :title (symbol-name type)
       :text (let ((said (or text (plist-get event :why) (plist-get event :name) (plist-get event :status))))
               (and said (if (stringp said) said (format "%s" said))))))))

(defun romacs-agent-task-read--done (fold event)
  "Fold turn end EVENT into FOLD: its streamed message is an item, and so
is its reply unless it is the turn's last message again; in the activity
view, so is the end, failed or interrupted as it says."
  (romacs-agent-task-read--flush fold "completed")
  (let ((text (plist-get event :text)) (replied (romacs-agent-task-read--fold-replied fold)))
    (when (and (stringp text) (not (string-blank-p text)) (not (plist-get event :error))
               (not (and replied (equal (string-trim text) (string-trim replied)))))
      (romacs-agent-task-read--push fold "assistant" event :status "completed" :text text)))
  (when (romacs-agent-task-read--fold-activity fold)
    (romacs-agent-task-read--push
     fold "turn" event :status (cond ((plist-get event :error) "failed") ((plist-get event :interrupted) "interrupted")
                                     (t "completed"))
     :title "Turn ended" :text (and (plist-get event :error) (or (plist-get event :reason) (plist-get event :text)))))
  (setf (romacs-agent-task-read--fold-replied fold) nil))

(defun romacs-agent-task-read--step (fold event)
  "Fold EVENT, the next of a history, into FOLD.  Work under a tool call
\(an event with a :parent) is that call's, not an item."
  (let ((top (not (plist-get event :parent))) (activity (romacs-agent-task-read--fold-activity fold)))
    (pcase (plist-get event :type)
      ('input (romacs-agent-task-read--flush fold "completed")
              (setf (romacs-agent-task-read--fold-replied fold) nil)
              (when (plist-get event :text) (romacs-agent-task-read--input fold event)))
      ('arrival (when top
                  (romacs-agent-task-read--push
                   fold "message" event :status "completed" :text (plist-get event :text)
                   :title (concat "From " (romacs-agent-task-read--from (plist-get event :from))))))
      ('delta (when (and top (stringp (plist-get event :text)))
                (unless (romacs-agent-task-read--fold-stream fold) (setf (romacs-agent-task-read--fold-start fold) event))
                (push (plist-get event :text) (romacs-agent-task-read--fold-stream fold))))
      ('message-end (when top (romacs-agent-task-read--flush fold "completed")))
      ('done (romacs-agent-task-read--done fold event))
      ('tool (when (and activity top) (romacs-agent-task-read--flush fold "completed")
                   (romacs-agent-task-read--tool fold event)))
      (_ (when activity (romacs-agent-task-read--notice fold event))))))

(defun romacs-agent-task-read--ids (items)
  "Give each of ITEMS, in order, its :id: its tool call's id, else its
type and its anchor, else its type and the anchor before it (a turn end
a log's reader made), a count after it when an earlier item has the
same.  None counts positions: ids hold as items come after them."
  (let ((seen (make-hash-table :test #'equal)) (previous "start"))
    (dolist (item items)
      (let* ((tool (plist-get item :tool-id))
             (anchor (plist-get item :anchor))
             (base (cond (tool (concat "tool:" tool))
                         (anchor (concat (plist-get item :type) ":" anchor))
                         (t (concat (plist-get item :type) ":" previous "+"))))
             (count (puthash base (1+ (gethash base seen -1)) seen)))
        (plist-put item :id (if (> count 0) (format "%s#%d" base count) base))
        (when anchor (setq previous anchor))))
    items))

(defun romacs-agent-task-read--confirmed (events)
  "EVENTS without a last turn end no record confirms: a harness log's
reader ends a turn where the log ends, :provisional, though it may go on
\(`romacs-agent-claude-history--events')."
  (let ((last (car (last events))))
    (if (and (eq (plist-get last :type) 'done) (plist-get last :provisional))
        (butlast events)
      events)))

(defun romacs-agent-task-read-items (events view)
  "EVENTS, a history's in order, as items in VIEW, \"messages\" (the
user's prompts, messages from other sessions, wakes and the assistant's
messages) or \"activity\" (those with tool calls, turn ends and
notices): chronological plists of :id :type :status :title :text :time.
A message still streaming at the end is an item, its status streaming;
a turn end only its harness's next event confirms is none yet."
  (let ((fold (romacs-agent-task-read--fold-make :activity (equal view "activity"))))
    (dolist (event (romacs-agent-task-read--confirmed events)) (romacs-agent-task-read--step fold event))
    (romacs-agent-task-read--flush fold "streaming")
    (romacs-agent-task-read--ids (nreverse (romacs-agent-task-read--fold-items fold)))))

;;; A page of items

(defun romacs-agent-task-read--int (arguments key default low high)
  "ARGUMENTS' KEY, an integer, within LOW and HIGH (clamped, as T3 Code
clamps a limit past its maximum); DEFAULT when not given."
  (let ((value (gethash key arguments)))
    (cond ((memq value '(nil :null)) default)
          ((not (integerp value)) (user-error "%s must be an integer" key))
          (t (max low (min high value))))))

(defun romacs-agent-task-read--object (item position max offset)
  "ITEM at POSITION as an object, its text from OFFSET, at most MAX
characters of it, and where the rest begins when it is cut."
  (let* ((text (plist-get item :text))
         (text (and text (substring-no-properties text)))
         (start (min (or offset 0) (length (or text ""))))
         (end (and text (min (length text) (+ start max))))
         (cut (and text (< end (length text)))))
    (romacs-mcp--object
     "position" position "itemId" (plist-get item :id) "type" (plist-get item :type)
     "status" (or (plist-get item :status) :null)
     "title" (if-let* ((title (plist-get item :title))) (substring-no-properties title) :null)
     "text" (if text (substring text start end) :null)
     "textTruncated" (if cut t :false) "nextTextOffset" (if cut end :null)
     "time" (or (plist-get item :time) :null))))

(defun romacs-agent-task-read--window (count arguments)
  "The positions, (START . END), of COUNT items a page given ARGUMENTS
shows: itemId's alone; from after on, reading forward; else the latest
before before (default all), newest first."
  (let* ((limit (romacs-agent-task-read--int arguments "limit" 20 1 100))
         (after (romacs-agent-task-read--int arguments "after" nil -1 most-positive-fixnum))
         (before (romacs-agent-task-read--int arguments "before" count 0 most-positive-fixnum)))
    (if after
        (let ((start (min count (1+ after)))) (cons start (min count (+ start limit))))
      (let ((end (min count before))) (cons (max 0 (- end limit)) end)))))

(defconst romacs-agent-task-read--cut-note
  "Some items are cut off (textTruncated): read the rest with that itemId and textOffset=nextTextOffset, or raise \
maxCharsPerItem."
  "What a page with an item cut says.")

(defun romacs-agent-task-read-page (items cut arguments)
  "A page of ITEMS (`romacs-agent-task-read-items'), the history's latest
read (earlier left out when CUT), as ARGUMENTS ask (romacs_task_read's):
the items, chronological, how many there are, and where to read on."
  (let* ((vec (vconcat items)) (count (length vec))
         (max (romacs-agent-task-read--int arguments "maxCharsPerItem" 4000 100 20000))
         (item-id (gethash "itemId" arguments))
         (found (and item-id (or (cl-position item-id vec :key (lambda (item) (plist-get item :id)) :test #'equal)
                                 (user-error "No item %s in the task's history read: read the page again" item-id))))
         (window (if found (cons found (1+ found)) (romacs-agent-task-read--window count arguments)))
         (offset (and found (romacs-agent-task-read--int arguments "textOffset" 0 0 most-positive-fixnum)))
         (page (cl-loop for position from (car window) below (cdr window)
                        collect (romacs-agent-task-read--object (aref vec position) position max offset))))
    (romacs-mcp--object
     "items" (vconcat page) "totalItems" count "historyCut" (if cut t :false)
     "hasMore" (if (< (cdr window) count) t :false)
     "earlierPosition" (if (and page (> (car window) 0)) (car window) :null)
     "nextPosition" (if page (1- (cdr window)) :null)
     "note" (if (cl-some (lambda (object) (eq (gethash "textTruncated" object) t)) page)
                romacs-agent-task-read--cut-note
              :null))))

(defun romacs-agent-task-read (session arguments)
  "A page of SESSION's latest history as ARGUMENTS ask (romacs_task_read's
view, limit, before, after, maxCharsPerItem, itemId and textOffset):
read (`romacs-agent-task-read-events'), made items in its view
\(`romacs-agent-task-read-items'), and paged (`romacs-agent-task-read-page')."
  (let ((view (let ((view (gethash "view" arguments))) (if (memq view '(nil :null)) "messages" view))))
    (unless (member view '("messages" "activity"))
      (user-error "view must be messages or activity, not %S" view))
    (pcase-let ((`(,events . ,cut) (romacs-agent-task-read-events session)))
      (romacs-agent-task-read-page (romacs-agent-task-read-items events view) cut arguments))))

(provide 'romacs-agent-task-read)
;;; romacs-agent-task-read.el ends here

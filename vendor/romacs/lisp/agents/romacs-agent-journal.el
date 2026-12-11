;;; romacs-agent-journal.el --- Journal file I/O, manifest persistence and record transitions -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Layer 4 of the `romacs-agent' DAG.  Owns pure record/event transition
;; helpers, journal file slicing and scanning, host status and ring
;; snapshot parsing, replay copy construction, manifest and segment
;; persistence, and supervisor stop-marker helpers.

;;; Code:
(require 'cl-lib)
(require 'json)
(require 'seq)
(require 'romacs-mcp)
(require 'romacs-agent-record)
(require 'romacs-agent-core)
(require 'romacs-agent-drivers)
(require 'romacs-agent-transport)

(declare-function romacs--harness-log-open "crates/romacs-vm/src/prims/agent_log.rs" (logs &optional harness))
(declare-function romacs--harness-log-fill "crates/romacs-vm/src/prims/agent_log.rs" (handle direction lines bytes scan))
(declare-function romacs--harness-log-close "crates/romacs-vm/src/prims/agent_log.rs" (handle))

(defconst romacs-agent--increments '(delta thinking tool-output)
  "The events of a stream's increments, as they come: a reply's text, its
reasoning's, a running tool's output.  Applying one changes no fact of its
session a summary says (`romacs-agent-summary') but its last time, so
raising one keeps the summary, retimed: an event function that writes such
a fact on one drops the summary itself (`romacs-agent--summary-stale').")

(defun romacs-agent--increments-only-p (record cursor events)
  "Whether journal RECORD, of driver CURSOR and decoded EVENTS, changes no
fact a summary says, its time aside: a harness's line (its \"out\", no
\"in\", no CURSOR) whose EVENTS are a stream's increments alone
\(`romacs-agent--increments'), the parser's note of what streamed, or
none at all."
  (and (hash-table-p (gethash "out" record)) (eq (gethash "in" record :absent) :absent) (null cursor)
       (cl-every (lambda (event)
                   (let ((type (plist-get event :type)) (state (plist-get event :state)))
                     (or (memq type romacs-agent--increments)
                         (and (eq type 'record-state) (eq (car state) :streamed) (null (cddr state))))))
                 events)))

(defun romacs-agent--compaction-input-p (prompt text)
  "Whether TEXT starts with the compaction PROMPT as a whole command."
  (let ((case-fold-search t))
    (and prompt (string-match-p (concat "\\`[ \t\n]*" (regexp-quote prompt)
                                       "\\(?:[ \t\n]\\|\\'\\)")
                               (or text ""))
         t)))

(defun romacs-agent--input-transition (event input-seq done-seq driver-state compact-prompt answering)
  "Compute input EVENT's changes from the previous turn and driver state.
ANSWERING is what the previous turn answered."
  (let ((steer (> (or input-seq 0) done-seq)))
    (list :begins (not steer)
          :answering (unless steer (romacs-agent--turn-answers (plist-get event :own) (plist-get event :messages)
                                                              answering))
          :seq (or (plist-get event :seq) input-seq)
          :compact-turn (if (or compact-prompt (plist-member driver-state :compact-turn))
                            (or (and steer (plist-get driver-state :compact-turn))
                                (romacs-agent--compaction-input-p compact-prompt (plist-get event :text)))
                          :absent))))

(defun romacs-agent--refused-text (before event)
  "What a turn ends with whose instance refused its sign-in (EVENT): on
which, the instance its run was launched on (BEFORE's :attempt-provider,
`romacs-agent--attempt-provider'), and why, the harness's words."
  (format "Sign-in refused on %s: %s" (or (plist-get before :attempt-provider) (plist-get before :provider))
          (or (plist-get event :reason) (plist-get event :text))))

(defun romacs-agent--completed-turn (before event room)
  "Return the completed turn's state from BEFORE, EVENT, and account ROOM.
BEFORE has the session's count, provider, model, context window, cost and
limit: a limit again while it moves on from one (`:moving') is the same
move's, as nothing goes to its harness meanwhile.  A turn its instance
refused the sign-in for (EVENT's :failure `authentication') says where
and why."
  (let ((limit (plist-get event :limit))
        (reply (if (eq (plist-get event :failure) 'authentication) (romacs-agent--refused-text before event)
                 (plist-get event :text)))
        (cost (plist-get event :cost)))
    (list :seq (or (plist-get event :seq) 0)
          :turns (1+ (plist-get before :turns))
          :reply reply :failed (plist-get event :error)
          :limited (when limit
                     (append (list :provider (plist-get before :provider)
                                   :model (and (eq limit 'model) (plist-get before :model))
                                   :text (or reply (plist-get event :reason))
                                   :window (plist-get room :window) :resets (plist-get room :resets))
                             (when-let* ((time (plist-get event :time))) (list :time time))
                             (cl-loop for key in '(:moving :moving-since)
                                      for value = (plist-get (plist-get before :limited) key)
                                      when value append (list key value))))
          :context-window (or (plist-get event :context-window) (plist-get before :context-window))
          :cost (if (numberp cost) cost (plist-get before :cost)))))

(defun romacs-agent--attempt-provider (session)
  "The instance SESSION's run was launched on (its run note's), else the
one it runs on now: what its turns' sign-in says is of that one."
  (or (plist-get (romacs-agent-driver-state session) :credentials-provider) (romacs-agent-provider session)))

(defun romacs-agent--attempt-stamp (session)
  "The credentials stamp SESSION's run was launched with (its run note's,
`romacs-agent--run-note'), or nil when it says none (an older build's
run, or a harness whose driver cannot say): unknown."
  (plist-get (romacs-agent-driver-state session) :credentials-stamp))

(defun romacs-agent--apply-driver-state (session updates)
  "Fold driver UPDATES into SESSION."
  (let ((state (romacs-agent-driver-state session)))
    (cl-loop for (key value) on updates by #'cddr do (setq state (plist-put state key value)))
    (setf (romacs-agent-driver-state session) state)))

(defun romacs-agent--exit-transition (event state input-seq completed-seq per-turn)
  "Compute an exit EVENT's effect on the turn from its prior state."
  (list :interrupted (and (not per-turn) (> (or input-seq 0) completed-seq))
        :failure (unless (eq state 'idle)
                   (format "the harness exited (%s) before its turn ended" (plist-get event :status)))
        :seq (or (plist-get event :seq) 0)))

(defun romacs-agent--manifest-put (session &rest fields)
  "Write changed FIELDS (NAME VALUE ...) into SESSION's own manifest.
Replay copies share a path with the recorded session and leave it alone."
  (unless (romacs-agent--replay-copy-p session)
    (let* ((file (expand-file-name "manifest.json" (romacs-agent-dir session)))
           ;; Read with null and false kept: they are written back.
           (manifest (and (file-readable-p file)
                          (with-temp-buffer
                            (let ((coding-system-for-read 'utf-8)) (insert-file-contents file))
                            (ignore-errors (json-parse-buffer :object-type 'hash-table
                                                              :null-object :null :false-object :false))))))
      (when (and manifest (cl-loop for (name value) on fields by #'cddr
                                   thereis (not (equal (gethash name manifest) value))))
        (cl-loop for (name value) on fields by #'cddr do (puthash name value manifest))
        (romacs-agent--write-json file manifest)))))

(defun romacs-agent--update-manifest (session &optional then)
  "Write SESSION's title back to its manifest.
THEN, when given, is called once written."
  (romacs-agent--manifest-put session "title" (romacs-agent-title session)
                              "titleAuto" (romacs-agent--title-auto-json (romacs-agent-title-auto session)))
  (when then (funcall then)))

(defun romacs-agent--record-echo (session input)
  "Remember that the supervisor journaled INPUT for SESSION."
  (cl-incf (romacs-agent-inputs session))
  ;; A cold summary replays its last turns alone: request ids go on past
  ;; the prompts it skipped, which this one's id is above.
  (let ((request (and (hash-table-p input) (gethash "romacsRequest" input))))
    (when (integerp request)
      (setf (romacs-agent-inputs session) (max (romacs-agent-inputs session) request))))
  (when (and (hash-table-p input) (eq (gethash "romacsBrief" input) t))
    (setf (romacs-agent-brief session) nil))
  ;; An interrupt written before a startup line is echoed does not clear it.
  (let ((pending (romacs-agent-startup-pending session)))
    (when (or (eq pending t) (equal pending (romacs-agent--step-id input)))
      (setf (romacs-agent-startup-pending session) nil))))

(defun romacs-agent--record-input-events (session input)
  "Decode SESSION's journaled INPUT."
  (cond ((and (hash-table-p input) (stringp (gethash "prompt" input)))
         (list '(:type record-state :state (:incoming nil))
               (romacs-agent--record-prompt input (romacs-agent-incoming session))))
        ((hash-table-p input)
         (let* ((steer (> (or (romacs-agent-input-seq session) 0) (romacs-agent-completed-seq session)))
                (context (romacs-agent--record-input-context input steer)))
           (romacs-agent--annotate-input-events
            (romacs-agent--decode-driver-record session 'in input)
            context)))
        (t (list (list :type 'input :text (if (stringp input) input (romacs-agent--json input)))))))

(defun romacs-agent--record-events (session record input)
  "Decode SESSION's RECORD, with INPUT from it or `:absent'."
  (let ((out (gethash "out" record :absent))
        (exit (gethash "exit" record :absent))
        (note (gethash "note" record :absent)))
    (cond ((hash-table-p out) (romacs-agent--decode-driver-record session 'out out))
          ((stringp out) (list (list :type 'unknown :raw out)))
          ((not (eq input :absent)) (romacs-agent--record-input-events session input))
          ((not (eq exit :absent)) (list (list :type 'exit :status exit)))
          ((hash-table-p note) (romacs-agent--record-note-events note)))))

(defun romacs-agent--apply-record-state (session state parent)
  "Apply decoded STATE to SESSION, from the tool PARENT when streaming."
  (cl-loop for (key value) on state by #'cddr
           do (pcase key
                (:reply (setf (romacs-agent-reply session) value))
                (:incoming (setf (romacs-agent-incoming session) value))
                (:message (setf (romacs-agent-message session) value))
                (:streamed
                 (let ((streamed (romacs-agent-streamed session)))
                   (puthash value (or parent (gethash value streamed) t) streamed)))
                (:compacting (setf (romacs-agent-compacting session) value))
                (:resume-at (setf (romacs-agent-driver-state session)
                                  (plist-put (romacs-agent-driver-state session) :resume-at value))))))

(defun romacs-agent--format-record-status (event)
  "Render a journal status EVENT in the editor's local time."
  (pcase (plist-get event :kind)
    ('handoff
     (let ((from (plist-get event :from)) (to (plist-get event :to))
           (resets (plist-get event :resets)))
       (format "%s: %s%s"
               (if (stringp to) (format "moved from %s to %s" from to) (format "stays on %s" from))
               (plist-get event :why)
               (if (numberp resets) (format-time-string " (resets %a %H:%M)" resets) ""))))
    ('resume-scheduled
     (format-time-string "resumes by itself at %a %H:%M, once its limit resets" (plist-get event :at)))
    ('resume-fired (format "resumed on %s: its limit reset" (plist-get event :on)))
    ('resume-cancelled (format "will not resume by itself: %s" (plist-get event :why)))))

(defun romacs-agent--retire-parser-ids (session gone)
  "Forget SESSION's parser ids, except those of tasks still running unless GONE."
  (let ((workers (romacs-agent-subagents session)))
    (dolist (table (list (romacs-agent-streamed session) (romacs-agent-tools session)))
      (if (or gone (null workers))
          (clrhash table)
        (maphash (lambda (id owner)
                   (unless (or (plist-get (gethash id workers) :task)
                               (plist-get (gethash owner workers) :task))
                     (remhash id table)))
                 table)))))

(defun romacs-agent--step-id (object)
  "What names a driver line written, to know its echo by: its request id
\=(JSON-RPC's \"id\", a control message's \"request_id\", or that of the
response it carries); t for one with none, whose echo is the next line
journaled."
  (or (and (hash-table-p object)
           (or (gethash "id" object) (gethash "request_id" object)
               (let ((response (gethash "response" object)))
                 (and (hash-table-p response) (gethash "request_id" response)))))
      t))

(defun romacs-agent--ready-p (session)
  "Whether SESSION's harness takes messages: started up, when its driver
has startup steps."
  (or (not (romacs-agent--harness-get session :next))
      (plist-get (romacs-agent-driver-state session) :ready)))

(defun romacs-agent--ready-state (state input-seq completed-seq)
  "Derive the ready state from STATE and the last input and completion."
  (if (and (memq state '(starting running)) (<= (or input-seq 0) completed-seq))
      'idle
    state))

(defvar romacs-agent--unplaced (make-hash-table :test #'eq :weakness 'key)
  "Replay copies whose harness is still to be set from their first record
\(`romacs-agent--harness-at').")

(defun romacs-agent--place (copy harness)
  "Set replay COPY's harness to HARNESS, the one its next record ran
under: it is placed (`romacs-agent--unplaced')."
  (remhash copy romacs-agent--unplaced)
  ;; Under another harness than the live one, the live conversation is
  ;; none of its records'.
  (unless (eq harness (romacs-agent-harness copy))
    (setf (romacs-agent-harness-session copy) nil))
  (setf (romacs-agent-harness copy) harness (romacs-agent-driver copy) nil)
  (romacs-agent--summary-stale (romacs-agent-id copy)))

(defun romacs-agent--switched-from (session)
  "The name of the harness SESSION's records began in, once it switched
harness (its manifest's startHarness), else nil."
  (when-let* ((manifest (romacs-agent--manifest-of session))
              (start (gethash "startHarness" manifest))
              ((stringp start)))
    start))

(defun romacs-agent--manifest-of (session)
  "SESSION's manifest as read now, or nil."
  (and (romacs-agent-dir session)
       (romacs-agent--read-json (expand-file-name "manifest.json" (romacs-agent-dir session)))))

(defun romacs-agent--start-harness (session)
  "The harness SESSION's records began in: its manifest's `startHarness'
once it switched harness (`romacs-agent-switch-harness'), else its own."
  (if-let* ((start (romacs-agent--switched-from session))) (intern start) (romacs-agent-harness session)))

(defun romacs-agent--scratch (session)
  "A copy of SESSION to replay its journal into: it parses as SESSION does,
and changes nothing of SESSION's, writes nothing to its harness, and sends
nothing that waits."
  (let ((scratch (copy-romacs-agent session)))
    (setf (romacs-agent-seq scratch) 0 (romacs-agent-turns scratch) 0
          (romacs-agent-input-seq scratch) 0 (romacs-agent-done-seq scratch) 0
          (romacs-agent-completed-seq scratch) 0
          (romacs-agent-title-auto scratch) nil
          (romacs-agent-streamed scratch) (make-hash-table :test #'equal)
          (romacs-agent-tools scratch) (make-hash-table :test #'equal)
          (romacs-agent-approvals scratch) (make-hash-table :test #'equal)
          ;; Its replayed turn ends never send what waits for the live ones,
          ;; nor does its replayed startup write to the harness.
          (romacs-agent-queue scratch) nil (romacs-agent-queue-tail scratch) nil
          (romacs-agent-queue-length scratch) 0
          (romacs-agent-connection scratch) nil (romacs-agent-caught-up scratch) nil
          ;; The live session's: its rows come from its own events.
          (romacs-agent-subagents scratch) nil
          ;; The live session's: a confirmation replayed here is not this copy's.
          (romacs-agent-pending-selection scratch) nil (romacs-agent-models-request scratch) nil
          (romacs-agent-driver-state scratch) nil (romacs-agent-startup-pending scratch) nil
          (romacs-agent-driver scratch) nil)
    (puthash scratch t romacs-agent--copies)
    ;; Its harness is the one its first record ran under, wherever that is.
    (puthash scratch t romacs-agent--unplaced)
    scratch))

(defun romacs-agent--clear-message (session)
  "Clear SESSION's in-flight message slot before replaying records."
  (setf (romacs-agent-message session) nil))

(defconst romacs-agent--journal-slice (* 1024 1024)
  "The bytes of a journal read at a time by `romacs-agent--journal-lines'.")

(defun romacs-agent--journal-lines (file offset &optional end)
  "FILE's whole lines from byte OFFSET, about `romacs-agent--journal-slice'
bytes of them (more when one line is longer), as (LINES . NEXT): LINES
decoded, NEXT the byte after the last, or nil when none follows; nil when
no whole line is left.  Bytes from END on, when given, are not read: what
was written since a reading began.  Its bytes are read as they are and
each line is decoded, so offsets are the file's own."
  (let ((size (min (or end most-positive-fixnum) (or (file-attribute-size (file-attributes file)) 0)))
        (slice romacs-agent--journal-slice) (found nil))
    (when (< offset size)
      (with-temp-buffer
        (set-buffer-multibyte nil)
        (while (not found)
          (erase-buffer)
          (insert-file-contents-literally file nil offset (min size (+ offset slice)))
          (goto-char (point-max))
          (cond ((search-backward "\n" nil t) (setq found (point)))
                ;; The file's last line, unended: it waits for its end.
                ((>= (+ offset slice) size) (setq found 'none))
                (t (setq slice (* 2 slice)))))
        (unless (eq found 'none)
          (cons (mapcar (lambda (line) (decode-coding-string line 'utf-8))
                        (split-string (buffer-substring-no-properties (point-min) found) "\n" t))
                (and (< (+ offset found) size) (+ offset found))))))))

(defun romacs-agent--parse-line (line)
  "LINE, a journal's, as its record, or nil."
  (ignore-errors (json-parse-string line :object-type 'hash-table :null-object :null :false-object :false)))

(defun romacs-agent--journal-page (journal large)
  "JOURNAL's last turns as the Rust journal pager reads them, all of it
when not LARGE: its page (:items :hole), or nil when it cannot be read."
  (when-let* ((handle (romacs--harness-log-open (list journal) 'journal)))
    (unwind-protect
        (if large
            (romacs--harness-log-fill handle 'up 2 262144 1048576)
          (romacs--harness-log-fill handle 'up 100000 524288 1048576))
      (romacs--harness-log-close handle))))

(defun romacs-agent--page-records (items)
  "The journal records a page's ITEMS hold, in order."
  (delq nil (mapcar (lambda (item)
                      (when (eq (car-safe item) 'line)
                        (let ((record (romacs-agent--parse-line (nth 3 item))))
                          (and (hash-table-p record) record))))
                    items)))

(defun romacs-agent--journal-file-last (session needles predicate &optional from)
  "The last record of SESSION's journal that PREDICATE holds for, or nil.
Only a line holding one of NEEDLES, strings, is parsed: the journal is
read back from its end in growing spans, so a long one is read only as
far back as that record, nor before byte FROM, a record's start."
  (let* ((journal (expand-file-name "journal.jsonl" (romacs-agent-dir session)))
         (end (file-attribute-size (file-attributes journal)))
         (from (or from 0))
         (pattern (regexp-opt needles)) (span 262144) (found nil))
    (when (and end (file-readable-p journal))
      (with-temp-buffer
        (set-buffer-multibyte nil)
        (while (and (not found) (> end from))
          (let ((start (max from (- end span))))
            (erase-buffer)
            (insert-file-contents-literally journal nil start end)
            ;; Begun inside a record: its part is read whole with the next span.
            (let ((first (if (= start from) (point-min)
                           (goto-char (point-min))
                           (min (point-max) (1+ (line-end-position))))))
              (goto-char (point-max))
              (while (and (not found) (re-search-backward pattern first t))
                (let ((record (ignore-errors
                                (json-parse-string
                                 (decode-coding-string (buffer-substring (line-beginning-position) (line-end-position)) 'utf-8)
                                 :object-type 'hash-table :null-object :null :false-object :false))))
                  (when (and (hash-table-p record) (funcall predicate record)) (setq found record))
                  (goto-char (line-beginning-position))))
              (setq end (if (= start from) from (+ start (1- first))) span (* 4 span)))))))
    found))

(defun romacs-agent--live-records (records)
  "RECORDS, a journal's, without the turns rolled back: each rollback note
drops its prompt's record and every one after it, up to the note, which
stays.  A renewal's note drops every record before it: its conversation
begins there.  The journal itself keeps them all."
  (let ((kept nil))
    (dolist (record records (nreverse kept))
      (when (romacs-agent--note-p record "renew") (setq kept nil))
      (when (romacs-agent--rollback-note-p record)
        (when-let* ((cell (cl-member (gethash "to" (gethash "note" record)) kept
                                     :key #'romacs-agent--record-request :test #'equal)))
          (setq kept (cdr cell))))
      (push record kept))))

(defun romacs-agent--read-lines (function skip)
  "Call FUNCTION with each record of the current buffer's lines, in order,
but for those SKIP passes over (`romacs-agent--read-journal')."
  (goto-char (point-min))
  (let ((skip (and skip (save-excursion (funcall skip)))))
    ;; Each line's end by a newline's search: `line-end-position' over a
    ;; journal's long lines costs many times more.
    (while (not (eobp))
      (let* ((start (point))
             (end (if (search-forward "\n" nil t) (1- (point)) (point-max))))
        (unless (and skip (funcall skip start end))
          (let ((record (ignore-errors
                          (json-parse-string (buffer-substring start end)
                                             :object-type 'hash-table :null-object :null :false-object :false))))
            (when (hash-table-p record) (funcall function record))))
        (goto-char (min (1+ end) (point-max)))))))

(defun romacs-agent--read-journal-file (session function from end skip)
  "`romacs-agent--read-journal' of SESSION's journal file, FROM and END bytes."
  (let ((journal (expand-file-name "journal.jsonl" (romacs-agent-dir session))))
    (when (file-readable-p journal)
      (with-temp-buffer
        (let ((coding-system-for-read 'utf-8)) (insert-file-contents journal nil from end))
        (romacs-agent--read-lines function skip)))))

(defun romacs-agent--ring-host-p (session)
  "Whether SESSION's supervisor `host.json' declares memory-only ring mode."
  (when-let* ((dir (romacs-agent-dir session))
              (meta (romacs-agent--read-json (expand-file-name "host.json" dir))))
    (eq (gethash "ring" meta) t)))

(defun romacs-agent--cold-attach-host-p (session)
  "Whether SESSION's supervisor replays a cold summary to an attachment
from seq 0: its `host.json' declares a ring, or a journal's hot tail
\(`coldAttach')."
  (when-let* ((dir (romacs-agent-dir session))
              (meta (romacs-agent--read-json (expand-file-name "host.json" dir))))
    (or (eq (gethash "ring" meta) t) (eq (gethash "coldAttach" meta) t))))

(defun romacs-agent--dir-status (dir)
  "Read host-written `status.json' in DIR as a hash table, or nil."
  (when dir
    (let ((file (expand-file-name "status.json" dir)))
      (when (file-exists-p file)
        (romacs-agent--read-json file)))))

(defun romacs-agent--read-status (session)
  "Read SESSION's host-written `status.json' hash table, or nil."
  (romacs-agent--dir-status (romacs-agent-dir session)))

(defun romacs-agent--status-active-p (status)
  "Whether host STATUS hash table shows running, starting, or attention."
  (and (hash-table-p status)
       (or (member (gethash "state" status) '("starting" "running" "ask"))
           (> (or (gethash "attention" status) 0) 0))))

(defun romacs-agent--status-state (name)
  "Map host status string NAME to a `romacs-agent' state symbol, or nil."
  (pcase name
    ("starting" 'starting) ("running" 'running) ("ask" 'waiting-approval)
    ("idle" 'idle) ("unstarted" 'unstarted) ("exited" 'ended)))

(defvar romacs-agent--turns-partial (make-hash-table :test #'eq :weakness 'key)
  "Sessions loaded from a partial tail whose full turn count is uncounted.")

(defun romacs-agent--apply-status (session status &optional keep-seq)
  "Apply host STATUS fields to SESSION and return its mapped state symbol.
When KEEP-SEQ is non-nil, leave `romacs-agent-seq' unchanged for cold attach.
Its request ids go on above the last its host saw (`lastRequest'), whose
prompt a cold summary may not hold."
  (when (hash-table-p status)
    (let ((seq (gethash "seq" status))
          (request (gethash "lastRequest" status))
          (done (gethash "doneSeq" status))
          (turns (gethash "turns" status))
          (failed (romacs-agent--value (gethash "failed" status)))
          (state (romacs-agent--status-state (gethash "state" status))))
      (when (and (not keep-seq) (integerp seq) (> seq (romacs-agent-seq session)))
        (setf (romacs-agent-seq session) seq))
      (when (and (integerp done) (> done (romacs-agent-completed-seq session)))
        (setf (romacs-agent-completed-seq session) done
              (romacs-agent-done-seq session) done))
      (when (and (not keep-seq) (integerp turns) (> turns (romacs-agent-turns session)))
        (setf (romacs-agent-turns session) turns))
      (when (integerp request)
        (setf (romacs-agent-inputs session) (max (romacs-agent-inputs session) request)))
      (when (stringp failed) (setf (romacs-agent-failed session) failed))
      state)))

(defun romacs-agent--parse-ring-snapshot (text)
  "Parse a host's ring reply TEXT into `(:meta HASH :records LIST)', or nil."
  (let ((parsed nil))
    (dolist (line (split-string text "\n" t))
      (when-let* ((obj (ignore-errors
                         (json-parse-string line :object-type 'hash-table
                                            :null-object :null :false-object :false)))
                  ((hash-table-p obj)))
        (push obj parsed)))
    (let* ((ordered (nreverse parsed))
           (meta (car (last ordered))))
      (when (and (hash-table-p meta) (eq (gethash "ring" meta) t))
        (list :meta meta :records (butlast ordered))))))

(defun romacs-agent--fetch-ring (session)
  "Request a read-only ring snapshot from SESSION's live ring host socket.
Sends nothing unless SESSION's `host.json' declares `\"ring\": true'.
Return `(:meta HASH :records LIST)' for a ring host, or nil otherwise."
  (let ((socket (romacs-agent-host-socket session)))
    (when (and (romacs-agent--ring-host-p session) socket (file-exists-p socket))
      (condition-case nil
          (let* ((chunks nil) (done nil)
                 (proc (make-network-process
                        :name "romacs-agent-ring" :family 'local :service socket
                        :coding 'no-conversion :noquery t
                        :filter (lambda (_p chunk) (push chunk chunks))
                        :sentinel (lambda (_p _ev) (setq done t)))))
            (unwind-protect
                (progn
                  (process-send-string proc "{\"ring\":true}\n")
                  (let ((deadline (+ (float-time) 2.0)))
                    (while (and (not done) (process-live-p proc) (< (float-time) deadline))
                      (accept-process-output proc 0.05 nil 1)))
                  (romacs-agent--parse-ring-snapshot
                   (decode-coding-string (apply #'concat (nreverse chunks)) 'utf-8)))
              (when (process-live-p proc) (delete-process proc))))
        (error nil)))))

(defun romacs-agent--attachment-record-kind (record notes-only)
  "Classify RECORD received by an attachment.
NOTES-ONLY is non-nil when the connection was opened for a notes host."
  (cond ((not (hash-table-p record)) nil)
        ((gethash "refused" record) (if notes-only 'notes-refused 'refused))
        ((gethash "attached" record)
         (cond (notes-only 'notes-attached)
               ((eq (gethash "notesOnly" record) t) 'unexpected-notes-host)
               (t 'attached)))
        (t 'journal)))

(defun romacs-agent--attached-state (approvals-p input-seq completed-seq)
  "Derive a detached session's state from APPROVALS-P and its turn cursors.
INPUT-SEQ and COMPLETED-SEQ say whether the last turn is still underway."
  (cond (approvals-p 'waiting-approval)
        ((> (or input-seq 0) completed-seq) 'running)
        (t 'idle)))

(defun romacs-agent--apply-ring-attached (session process record)
  "Apply the host status attached RECORD carries to SESSION: a ring's, or
a journal host's cold summary's (`coldSummary').  Return `(STATE .
REATTACH-EVENT)' for either, or nil.  Only a ring marks PROCESS and has a
`ring-reattach' event: a summary's chat pages its journal as before."
  (let ((ring (and (hash-table-p record) (eq (gethash "ring" record) t))))
    (when (or ring (and (hash-table-p record) (eq (gethash "coldSummary" record) t)))
      (when ring (process-put process 'ring-host t))
      (cons (romacs-agent--apply-status session record)
            (and ring (list :type 'ring-reattach :host-seq (or (gethash "seq" record) 0)))))))

(defun romacs-agent--attach-from (session)
  "Initial attach `from' seq for SESSION: 0, its cold summary, on a first
attach to a supervisor that has one (`romacs-agent--cold-attach-host-p')."
  (if (and (zerop (romacs-agent-seq session)) (romacs-agent--cold-attach-host-p session))
      0
    (max 1 (romacs-agent-seq session))))

(defvar romacs-agent--segments (make-hash-table :test #'eq :weakness 'key)
  "Each session to its recorded manifest segments, oldest first: each
\(:harness SYM :config-dir DIR-OR-NIL :id ID).")

(defun romacs-agent-segments (session)
  "SESSION's recorded manifest segments, oldest first, or nil."
  (gethash session romacs-agent--segments))

(defun romacs-agent--set-segments (session segments)
  "Store SEGMENTS as SESSION's recorded manifest segments."
  (if segments (puthash session segments romacs-agent--segments)
    (remhash session romacs-agent--segments))
  segments)

(defun romacs-agent--segment-of (object)
  "Decode manifest segment hash table OBJECT into (:harness :config-dir :id),
or nil when malformed."
  (when (hash-table-p object)
    (let ((harness (romacs-agent--value (gethash "harness" object)))
          (id (romacs-agent--value (gethash "id" object)))
          (config-dir (romacs-agent--value (gethash "configDir" object))))
      (when (and (stringp harness) (not (string-empty-p harness))
                 (stringp id) (not (string-empty-p id)))
        (list :harness (intern harness) :config-dir config-dir :id id)))))

(defun romacs-agent--segments-of (raw)
  "Decode RAW, a manifest `segments' vector or list, oldest first."
  (when (or (vectorp raw) (listp raw))
    (delq nil (mapcar #'romacs-agent--segment-of raw))))

(defun romacs-agent--segments-object (segments)
  "Encode SEGMENTS, oldest first, as a JSON vector for `manifest.json'."
  (vconcat (mapcar (lambda (seg)
                     (romacs-mcp--object "harness" (symbol-name (plist-get seg :harness))
                                         "configDir" (or (plist-get seg :config-dir) :null)
                                         "id" (plist-get seg :id)))
                   segments)))

(defun romacs-agent--record-segment (session harness config-dir id)
  "Record segment (HARNESS CONFIG-DIR ID) in SESSION's segments.
Segments are keyed by (HARNESS, ID): an existing entry with the same
HARNESS and ID has its `:config-dir' replaced in place; otherwise the
segment is appended.  Return non-nil if SESSION's segments changed."
  (when (and harness (stringp id) (not (string-empty-p id)))
    (let* ((seg (list :harness harness :config-dir config-dir :id id))
           (current (romacs-agent-segments session))
           (found (cl-position-if (lambda (item)
                                    (and (eq (plist-get item :harness) harness)
                                         (equal (plist-get item :id) id)))
                                  current)))
      (cond
       (found
        (unless (equal (nth found current) seg)
          (let ((copy (copy-sequence current)))
            (setcar (nthcdr found copy) seg)
            (romacs-agent--set-segments session copy))
          t))
       (t
        (romacs-agent--set-segments session (append current (list seg)))
        t)))))

(defun romacs-agent--legacy-chain (notes harness config-dir current-id)
  "Derive oldest-first segments from `renew' NOTES and CURRENT-ID, or nil.
Returns nil if any note names a harness switch or a null conversation id."
  (let ((ids nil) (ok t))
    (dolist (note notes)
      (let ((from (romacs-agent--value (gethash "from" note)))
            (to (romacs-agent--value (gethash "to" note)))
            (switched (romacs-agent--value (gethash "harness" note))))
        (if (or switched
                (not (stringp from)) (string-empty-p from)
                (not (stringp to)) (string-empty-p to))
            (setq ok nil)
          (unless (equal (car ids) from) (push from ids))
          (unless (equal (car ids) to) (push to ids)))))
    (when ok
      (unless (equal (car ids) current-id) (push current-id ids))
      (mapcar (lambda (id) (list :harness harness :config-dir config-dir :id id))
              (nreverse ids)))))

(defun romacs-agent--legacy-incomplete-p (session)
  "Non-nil when SESSION's existing legacy manifest could not derive exact segments."
  (and (not (romacs-agent-segments session))
       (when-let* ((manifest (romacs-agent--manifest-of session)))
         (and (not (romacs-agent--segments-of (gethash "segments" manifest)))
              (or (romacs-agent--value (gethash "startHarness" manifest))
                  (romacs-agent--value (gethash "harnessSession" manifest)))))))

(defconst romacs-agent--option-keys
  '((:model . "model") (:effort . "effort") (:role . "role") (:parent . "parent") (:request . "clientRequestId")
    (:wake . "wake") (:worktree . "worktree") (:branch . "branch") (:plan . "plan") (:plan-from . "planFrom")
    (:mode . "mode") (:fork . "forkedFrom") (:tracked . "tracked"))
  "A session's start options and their manifest names.")

(defun romacs-agent--options-object (options)
  (let ((object (romacs-mcp--object)))
    (pcase-dolist (`(,key . ,name) romacs-agent--option-keys)
      (when (plist-get options key) (puthash name (plist-get options key) object)))
    object))

(defun romacs-agent--options-of (object)
  (and (hash-table-p object)
       (cl-loop for (key . name) in romacs-agent--option-keys
                when (gethash name object) append (list key (gethash name object)))))

(defun romacs-agent--host-pid (session)
  (let ((host (romacs-agent--read-json (expand-file-name "host.json" (romacs-agent-dir session)))))
    (and host (gethash "pid" host))))

(defun romacs-agent--host-pid-gone-p (session)
  "Whether SESSION's `host.json' names a supervisor pid that is no longer alive."
  (when-let* ((pid (romacs-agent--host-pid session))
              ((integerp pid)))
    (not (eql (signal-process pid 0) 0))))

(defun romacs-agent-harness-pid (session)
  "The pid of SESSION's harness, from its supervisor's record."
  (let ((host (romacs-agent--read-json (expand-file-name "host.json" (romacs-agent-dir session)))))
    (and host (gethash "harness" host))))

;; Its record field's accessor, loaded before, left an inliner that would
;; still read the field in the callers compiled after.
(function-put 'romacs-agent-stopped 'compiler-macro nil)

(defun romacs-agent-stopped (session)
  "Whether this editor stopped SESSION's harness (`romacs-agent-stop'): an
end, not a lost attachment, though its supervisor journals none.  Its
mark is a file in its directory, kept for a restart, and no field of its
record: a record an earlier definition made reads it the same."
  (when-let* ((dir (romacs-agent-dir session)))
    (file-exists-p (expand-file-name "stopped" dir))))

(defun romacs-agent--set-stopped (session stopped)
  "Mark SESSION STOPPED by this editor, or not; STOPPED `reaped' when it
was put to sleep (`romacs-agent-reaped-p').
Return non-nil when an existing stop marker was removed."
  (when-let* ((dir (romacs-agent-dir session)))
    (let ((file (expand-file-name "stopped" dir)))
      (if stopped
          (with-temp-file file (when (eq stopped 'reaped) (insert "reaped")))
        (when (file-exists-p file)
          (delete-file file)
          t)))))

(defun romacs-agent--stopped-state (dir)
  "Return the state recorded by the stop marker in DIR, or nil."
  (when-let* (dir (file (expand-file-name "stopped" dir)) ((file-exists-p file)))
    (ignore-error file-missing
      (let ((coding-system-for-read 'no-conversion))
        (with-temp-buffer
          (insert-file-contents file)
          (if (equal (buffer-string) "reaped") 'idle 'ended))))))

(defun romacs-agent-reaped-p (session)
  "Whether SESSION's harness was stopped to sleep, so it can resume."
  (eq (romacs-agent--stopped-state (romacs-agent-dir session)) 'idle))

(defun romacs-agent--ended-state (session)
  "What SESSION reads once its harness has ended: idle when that is how
it goes on (asleep after a reap, or between a per-turn harness's runs),
else ended."
  (or (romacs-agent--stopped-state (romacs-agent-dir session))
      (if (romacs-agent--per-turn-p session) 'idle 'ended)))

(provide 'romacs-agent-journal)
;;; romacs-agent-journal.el ends here

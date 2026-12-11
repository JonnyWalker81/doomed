;;; romacs-agent-history.el --- The harnesses' own sessions, read and resumed -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Each harness driver supplies how to find, describe and read its own
;; transcripts.  This library lists them by provider instance, shows one
;; read-only, and resumes it as a Romacs session.
;;
;; Harness files are only ever read.  Listing is directory metadata; the
;; newest `romacs-agent-history-limit' transcripts of a directory are
;; described from a bounded head of each, cached by size and time, so a
;; redraw reads nothing new.  A view renders the end of a transcript: a
;; page of it (`romacs-agent-history-page') where its harness reads it a
;; page at a time, through `romacs--harness-log-open', pages above it read as
;; the view asks for them; at most `romacs-agent-history-view-bytes' of it
;; otherwise.

;;; Code:

(require 'cl-lib)
(require 'romacs-agent)
(require 'romacs-agent-transcript)
(require 'romacs-agent-ui)

(defcustom romacs-agent-history-limit 50
  "How many of a directory's newest transcripts the home page lists."
  :type 'integer :group 'romacs-agent)

(defcustom romacs-agent-history-per-project 3
  "How many history rows a project shows until `h' shows them all."
  :type 'integer :group 'romacs-agent)

(defcustom romacs-agent-history-view-bytes (* 2 1024 1024)
  "How much of a transcript's end its view renders, in bytes, where its
harness reads it whole: the most of it a handoff reads."
  :type 'integer :group 'romacs-agent)

(defcustom romacs-agent-history-page '(40 262144 4194304)
  "How much of a transcript a view draws at a time, where its harness reads
it a page at a time: about LINES of its lines and BYTES of their text, no
more than SCAN bytes of it read (`romacs--harness-log-fill')."
  :type '(list (natnum :tag "Lines") (natnum :tag "Bytes") (natnum :tag "Bytes read"))
  :group 'romacs-agent)

(declare-function romacs--harness-log-open "crates/romacs-vm/src/prims/agent_log.rs" (logs &optional harness))
(declare-function romacs--harness-log-fill "crates/romacs-vm/src/prims/agent_log.rs" (handle direction lines bytes scan))
(declare-function romacs--harness-log-close "crates/romacs-vm/src/prims/agent_log.rs" (handle))
(declare-function romacs--agent-transcript-describe "crates/romacs-vm/src/prims/agent_log.rs" (path size harness))
(declare-function romacs--agent-transcripts-scan "crates/romacs-vm/src/prims/agent_log.rs" (places limit cache))
(declare-function romacs-agent-index-unloaded "romacs-agent-index" (&optional parent))

(defconst romacs-agent-history--heads '(131072 524288 1048576)
  "The heads read, in turn, until one names its transcript: Codex writes
its instructions before the first prompt.")

(defvar romacs-agent-history--descriptions (make-hash-table :test #'equal)
  "A transcript's path to (SIZE MTIME . DESCRIPTION), DESCRIPTION nil for
one with nothing to resume.")

(defvar romacs-agent-history--listing nil
  "The transcripts the last listing described, newest first per directory.")

;;; Listing

(defun romacs-agent-history--get (harness key)
  "How HARNESS's history is read: its driver's :history KEY."
  (plist-get (plist-get (romacs-agent--driver-of harness) :history) key))

(defun romacs-agent-history--places ()
  "The directories holding history, once per harness: (DIR HARNESS PROVIDER
CONFIG-DIR), every instance's own and its harness's default (under the
first instance of that harness, run with the default directory)."
  (let ((places nil))
    (dolist (provider (romacs-agent-instances))
      (let* ((harness (plist-get provider :harness))
             (default (romacs-agent--home harness nil))
             (config-dir (romacs-agent--config-dir provider)))
        (when (and (plist-get provider :enabled)
                   (or (memq harness '(claude codex))
                       (romacs-agent-history--get harness :files)))
          (push (list (or config-dir default) harness (plist-get provider :name) config-dir) places)
          (push (list default harness (plist-get provider :name) nil) places))))
    (let ((seen (make-hash-table :test #'equal)))
      (cl-loop for place in (nreverse places)
               for key = (list (car place) (cadr place))
               unless (gethash key seen)
               collect (progn (puthash key t seen) place)))))

(defun romacs-agent-history--native-desc (harness entry)
  "Build a description plist from native Rust scan/describe ENTRY for HARNESS."
  (when (plist-get entry :cwd)
    (list :harness harness
          :id (plist-get entry :id)
          :cwd (plist-get entry :cwd)
          :title (romacs-agent-transcript-title (plist-get entry :prompt)))))

(defun romacs-agent-history--describe (path size mtime harness)
  "PATH's description, read from its head once per SIZE and MTIME.
Claude and Codex use the native incremental head reader; custom drivers
use their `:describe' hook.  I/O failures are never cached."
  (let ((cached (gethash path romacs-agent-history--descriptions)))
    (if (and cached (eql (car cached) size) (equal (cadr cached) mtime))
        (cddr cached)
      (if (memq harness '(claude codex))
          (let* ((head (romacs--agent-transcript-describe path size harness))
                 (desc (romacs-agent-history--native-desc harness head)))
            (unless (plist-get head :unreadable)
              (puthash path (cons size (cons mtime desc)) romacs-agent-history--descriptions))
            desc)
        (let ((description nil) (heads romacs-agent-history--heads))
          (while heads
            (setq description (funcall (romacs-agent-history--get harness :describe)
                                       (romacs-agent-transcript-read path 0 (min size (car heads))
                                                                     (romacs-agent-history--get harness :keep))
                                       path))
            (setq heads (and (not (plist-get description :title)) (> size (car heads)) (cdr heads))))
          (puthash path (cons size (cons mtime description)) romacs-agent-history--descriptions)
          description)))))

(declare-function romacs-agent-t3-thread-titles "romacs-agent-t3" (store))
(declare-function romacs-agent-t3-title-key "romacs-agent-t3" (instance native))

(defun romacs-agent-history--t3-stores ()
  "Return a table mapping T3-configured provider names to (T3-ID . STORE)."
  (let ((table (make-hash-table :test #'equal)))
    (dolist (i (romacs-agent-instances) table)
      (when (plist-get i :t3-store)
        (puthash (plist-get i :name) (cons (plist-get i :t3-id) (plist-get i :t3-store)) table)))))

(defun romacs-agent-history--t3-title (from-t3 stores provider id)
  "Return T3's truncated title for PROVIDER's native ID, or nil."
  (when-let* ((t3 (gethash provider from-t3))
              (titles (let ((kept (gethash (cdr t3) stores 'unread)))
                        (if (not (eq kept 'unread)) kept
                          (require 'romacs-agent-t3)
                          (puthash (cdr t3) (romacs-agent-t3-thread-titles (cdr t3)) stores))))
              (title (gethash (romacs-agent-t3-title-key (car t3) id) titles))
              (trimmed (string-trim title))
              ((not (string-empty-p trimmed))))
    (truncate-string-to-width trimmed 60 nil nil t)))

(defun romacs-agent-history--build-item (from-t3 stores path size mtime provider config-dir description)
  "Build one listing plist from DESCRIPTION, applying any T3 title override."
  (when (plist-get description :title)
    (let ((t3-title (romacs-agent-history--t3-title from-t3 stores provider (plist-get description :id))))
      (append (and t3-title (list :title t3-title))
              (list :path path :size size :mtime mtime :provider provider :config-dir config-dir)
              description))))

(defun romacs-agent-history--cache-entries ()
  "Return cached `(PATH SIZE MTIME)' tuples from the description cache."
  (let ((entries nil))
    (maphash (lambda (path value) (push (list path (car value) (cadr value)) entries))
             romacs-agent-history--descriptions)
    entries))

(defun romacs-agent-history--scan-native (places from-t3 stores)
  "Scan Claude and Codex PLACES natively via `romacs--agent-transcripts-scan'."
  (when places
    (cl-loop for entry in (romacs--agent-transcripts-scan
                           places romacs-agent-history-limit (romacs-agent-history--cache-entries))
             for path = (plist-get entry :path)
             for size = (plist-get entry :size)
             for mtime = (plist-get entry :mtime)
             for description = (if (plist-get entry :cached)
                                   (cddr (gethash path romacs-agent-history--descriptions))
                                 (let ((desc (romacs-agent-history--native-desc (plist-get entry :harness) entry)))
                                   (unless (plist-get entry :unreadable)
                                     (puthash path (cons size (cons mtime desc)) romacs-agent-history--descriptions))
                                   desc))
             for item = (romacs-agent-history--build-item
                         from-t3 stores path size mtime
                         (plist-get entry :provider) (plist-get entry :config-dir) description)
             when item collect item)))

(defun romacs-agent-history--scan-custom (places from-t3 stores)
  "Scan non-native harness PLACES via their Lisp `:files' and `:describe' hooks."
  (cl-loop for (dir harness provider config-dir) in places
           append
           (let ((files (sort (funcall (romacs-agent-history--get harness :files) dir romacs-agent-history-limit)
                              (lambda (a b) (> (nth 2 a) (nth 2 b))))))
             (cl-loop for (path size mtime) in (seq-take files romacs-agent-history-limit)
                      for desc = (romacs-agent-history--describe path size mtime harness)
                      for item = (romacs-agent-history--build-item
                                  from-t3 stores path size mtime provider config-dir desc)
                      when item collect item))))

(defun romacs-agent-history--scan ()
  "The harnesses' transcripts: the newest of each directory, described
\(from their heads, once per size and time).  A transcript of an
instance T3 Code configures takes the title T3 gave its thread, when T3
ran it: its first prompt is then T3's preamble."
  (let ((from-t3 (romacs-agent-history--t3-stores))
        (stores (make-hash-table :test #'equal))
        (native nil)
        (custom nil))
    (dolist (place (romacs-agent-history--places))
      (if (memq (cadr place) '(claude codex)) (push place native) (push place custom)))
    (nconc (romacs-agent-history--scan-native (nreverse native) from-t3 stores)
           (romacs-agent-history--scan-custom (nreverse custom) from-t3 stores))))

(defun romacs-agent-history-list ()
  "List the harnesses' transcripts by scanning their directories directly."
  (setq romacs-agent-history--listing (romacs-agent-history--scan)))

(defun romacs-agent-history-find (harness config-dir id)
  "HARNESS's conversation ID kept in CONFIG-DIR (nil: its default), as
an item of the listing (`romacs-agent-history-list'), the description
nil when its head names no prompt; nil when no transcript has it."
  (let ((path (and (funcall (or (plist-get (romacs-agent--driver-of harness) :native-id-p) #'stringp) id)
                   (funcall (romacs-agent-history--get harness :find) (romacs-agent--home harness config-dir) id))))
    (when path
      (let* ((attributes (file-attributes path))
             (size (file-attribute-size attributes))
             (mtime (float-time (file-attribute-modification-time attributes))))
        (append (list :path path :size size :mtime mtime :harness harness :id id :config-dir config-dir)
                (romacs-agent-history--describe path size mtime harness))))))

(defun romacs-agent-history-items (&optional rows)
  "The listed transcripts no Romacs session continues, loaded or a row,
newest first.  Optional ROWS supplies already-read unloaded session rows
from `romacs-agent-index-unloaded' to avoid a second manifest scan."
  (when romacs-agent-history--listing
    (let ((known (make-hash-table :test #'equal)))
      ;; A conversation by its identity: two configuration directories can
      ;; hold the same id.
      (maphash (lambda (_id session)
                 (puthash (romacs-agent--native-key (romacs-agent-harness session) (romacs-agent-config-dir session)
                                                    (romacs-agent--native-id session))
                          t known)
                 (when-let* ((imported (romacs-agent-imported session))) (puthash (plist-get imported :path) t known)))
               romacs-agent--sessions)
      ;; And unloaded sessions kept on disk, from their manifest row projection.
      (let ((unloaded (or rows (and (file-directory-p (romacs-agent--state-root))
                                    (romacs-agent-index-unloaded)))))
        (dolist (row unloaded)
          (when-let* ((path (nth 25 row)))
            (puthash path t known))
          (when-let* ((native (nth 24 row))
                      (harness (nth 2 row))
                      ((and (stringp harness) (not (string-empty-p harness)))))
            (puthash (romacs-agent--native-key (intern harness) (nth 23 row) native) t known))))
      (sort (cl-remove-if (lambda (item)
                            (or (gethash (romacs-agent--native-key (plist-get item :harness) (plist-get item :config-dir)
                                                                   (plist-get item :id))
                                         known)
                                (gethash (plist-get item :path) known)))
                          romacs-agent-history--listing)
            (lambda (a b) (> (plist-get a :mtime) (plist-get b :mtime)))))))

;;; The view

(defconst romacs-agent-history--facts
  '((:model . romacs-agent-model) (:permission-mode . romacs-agent-permission-mode)
    (:context-used . romacs-agent-context-used) (:context-window . romacs-agent-context-window))
  "The header's facts a transcript tells, and the session's fields for them.")

(defun romacs-agent-history--keep-facts (session facts)
  "Give SESSION the transcript's last FACTS where it has none of its own:
an imported session's own turns know better."
  (pcase-dolist (`(,key . ,field) romacs-agent-history--facts)
    (when (and (plist-get facts key) (null (funcall field session)))
      (pcase key
        (:model (setf (romacs-agent-model session) (plist-get facts key)))
        (:permission-mode (setf (romacs-agent-permission-mode session) (plist-get facts key)))
        (:context-used (setf (romacs-agent-context-used session) (plist-get facts key)))
        (:context-window (setf (romacs-agent-context-window session) (plist-get facts key))))))
  (romacs-agent--changed session))

(defun romacs-agent-history-first-request (harness imported)
  "The first request of the transcript IMPORTED names, read from its head
by HARNESS's history, or nil."
  (let ((path (plist-get imported :path)))
    (when (file-readable-p path)
      (let ((end (min (or (plist-get imported :size) (file-attribute-size (file-attributes path)) 0) (* 512 1024))))
        (cl-find 'input (funcall (romacs-agent-history--get harness :events)
                                 (romacs-agent-transcript-read path 0 end (romacs-agent-history--get harness :keep)))
                 :key (lambda (event) (plist-get event :type)))))))

(defun romacs-agent-history--called (events)
  "EVENTS but a result whose call is not among them: it shows nothing."
  (let ((started (make-hash-table :test #'equal)))
    (seq-filter (lambda (event)
                  (or (not (eq (plist-get event :type) 'tool))
                      (if (eq (plist-get event :state) 'started) (puthash (plist-get event :id) t started)
                        (gethash (plist-get event :id) started))))
                events)))

(defun romacs-agent-history-paged-p (harness)
  "Whether HARNESS's history reads its transcripts a page at a time."
  (and (romacs-agent-history--get harness :page-events) t))

(declare-function romacs-agent--record-answer "romacs-agent-record" (note))

(defun romacs-agent-history--resolve-segment (_session seg)
  "Resolve manifest segment SEG into a `paged' or `missing' entry."
  (let* ((harness (plist-get seg :harness))
         (id (plist-get seg :id))
         (config-dir (plist-get seg :config-dir)))
    (or (when (romacs-agent-history-paged-p harness)
          (let* ((finder (romacs-agent-history--get harness :find))
                 (dir (romacs-agent--home harness config-dir))
                 (path (and finder dir id (funcall finder dir id)))
                 (size (and path (file-readable-p path) (file-attribute-size (file-attributes path)))))
            (when size (list :kind 'paged :harness harness :path path :size size))))
        (list :kind 'missing :harness harness :id id))))

(defun romacs-agent-history--coalesce-plan (items)
  "Coalesce adjacent paged ITEMS of the same harness into multi-path runs."
  (let ((runs nil))
    (dolist (item items)
      (if (and (eq (plist-get item :kind) 'paged)
               (eq (plist-get (car runs) :kind) 'paged)
               (eq (plist-get (car runs) :harness) (plist-get item :harness)))
          (setcar runs (plist-put (car runs) :paths
                                  (append (plist-get (car runs) :paths) (list (plist-get item :path)))))
        (push (if (eq (plist-get item :kind) 'paged)
                  (list :kind 'paged :harness (plist-get item :harness)
                        :paths (list (plist-get item :path)))
                item)
              runs)))
    (nreverse runs)))

(defun romacs-agent-history-segment-plan (session &optional include-empty)
  "Ordered segment rendering plan for SESSION, oldest first, or nil.
Each entry is `(:kind paged :harness H :paths PATHS)' or
`(:kind missing :harness H :id ID)'.
Returns non-nil when at least one paged log file has bytes (or, with
INCLUDE-EMPTY, when any segment exists).  Persists derived legacy
`segments' on first resolution when none are missing."
  (let ((explicit (romacs-agent-segments session)))
    (when-let* ((segments (or explicit (romacs-agent--derive-legacy-segments session))))
      (let ((items nil) (missing nil) (bytes 0))
        (dolist (seg segments)
          (let ((resolved (romacs-agent-history--resolve-segment session seg)))
            (pcase (plist-get resolved :kind)
              ('paged (setq bytes (+ bytes (plist-get resolved :size))))
              ('missing (setq missing t)))
            (push resolved items)))
        (when (or (> bytes 0) (and include-empty items))
          (unless (or explicit missing)
            (romacs-agent--set-segments session segments)
            (when (and (romacs-agent-dir session)
                       (file-exists-p (expand-file-name "manifest.json" (romacs-agent-dir session))))
              (ignore-errors
                (romacs-agent--manifest-put session "segments" (romacs-agent--segments-object segments)))))
          (romacs-agent-history--coalesce-plan (nreverse items)))))))

(defun romacs-agent-history-unavailable-note (session)
  "Note to show when SESSION's harness history is unavailable, or nil.
Dispatches through the harness's `:history' `:unavailable-note' entry
when SESSION has recorded segments but no readable transcript."
  (when-let* ((note (romacs-agent-history--get (romacs-agent-harness session) :unavailable-note))
              ((romacs-agent-history-segment-plan session t)))
    (if (functionp note) (funcall note session) note)))

(defun romacs-agent-history-segment-logs (session)
  "Resolved harness log paths for SESSION's segments, oldest first:
\(HARNESS . PATHS) when every segment belongs to one paged harness, every
file is readable on disk, and at least one file holds bytes; nil otherwise."
  (when-let* ((plan (romacs-agent-history-segment-plan session))
              ((= (length plan) 1))
              ((eq (plist-get (car plan) :kind) 'paged)))
    (cons (plist-get (car plan) :harness) (plist-get (car plan) :paths))))

(defun romacs-agent-history-conversation-log-p (session)
  "Whether SESSION's active harness segment has a non-empty log file on disk."
  (let* ((harness (romacs-agent-harness session))
         (segments (romacs-agent-segments session))
         (last-seg (car (last segments)))
         (seg (cond ((and last-seg (eq (plist-get last-seg :harness) harness)) last-seg)
                    ((romacs-agent-harness-session session)
                     (list :harness harness :config-dir (romacs-agent-config-dir session)
                           :id (romacs-agent-harness-session session))))))
    (when-let* ((seg seg)
                (finder (romacs-agent-history--get harness :find))
                (dir (romacs-agent--home harness (plist-get seg :config-dir)))
                (path (funcall finder dir (plist-get seg :id)))
                ((file-readable-p path))
                (size (file-attribute-size (file-attributes path))))
      (> size 0))))

(defconst romacs-agent-history-page-answers-limit 20
  "Maximum approval answer notes from `romacs.jsonl' shown on one page.")

(defun romacs-agent-history-romacs-index (session)
  "Read SESSION's `romacs.jsonl' into `(REQUESTS . ANSWERS)', or nil.
REQUESTS maps turn uuid to `romacsRequest'; ANSWERS maps turn uuid to
`(TOTAL . LIST)' holding at most `romacs-agent-history-page-answers-limit'
decoded `attributed' events."
  (let ((file (and (romacs-agent-dir session)
                   (expand-file-name "romacs.jsonl" (romacs-agent-dir session)))))
    (when (and file (file-readable-p file)
               (> (or (file-attribute-size (file-attributes file)) 0) 0))
      (let ((requests (make-hash-table :test #'equal))
            (answers (make-hash-table :test #'equal)))
        (with-temp-buffer
          (insert-file-contents file)
          (goto-char (point-min))
          (while (not (eobp))
            (let ((rec (ignore-errors
                         (json-parse-string (buffer-substring-no-properties (point) (line-end-position))
                                            :object-type 'hash-table :null-object :null :false-object :false))))
              (when (hash-table-p rec)
                (pcase (gethash "type" rec)
                  ("sent"
                   (let ((uuid (romacs-agent--value (gethash "uuid" rec)))
                         (req (romacs-agent--value (gethash "request" rec))))
                     (when (and (stringp uuid) req) (puthash uuid req requests))))
                  ("answer"
                   (when-let* ((uuid (romacs-agent--value (gethash "turnUuid" rec)))
                               ((stringp uuid)))
                     (let* ((cell (or (gethash uuid answers) (cons 0 nil)))
                            (count (car cell)))
                       (setcar cell (1+ count))
                       (when (< count romacs-agent-history-page-answers-limit)
                         (setcdr cell (cons (romacs-agent--record-answer rec) (cdr cell))))
                       (puthash uuid cell answers)))))))
            (forward-line 1)))
        (maphash (lambda (k cell) (puthash k (cons (car cell) (nreverse (cdr cell))) answers)) answers)
        (cons requests answers)))))

(defun romacs-agent-history--flush-answers (pending omitted result)
  "Push PENDING answer events and an optional OMITTED notice onto RESULT."
  (dolist (ans pending) (push ans result))
  (when (> omitted 0)
    (push (list :type 'status :journal t
                :text (format "%d approval notes omitted (more in the journal view)" omitted))
          result))
  result)

(defun romacs-agent-history-enrich-page (events index)
  "Enrich harness-log page EVENTS using exact `romacs.jsonl' INDEX.
Attaches `:request' only on exact turn `:uuid' matches and injects at most
`romacs-agent-history-page-answers-limit' approval answer notes per page,
noting overflow for the journal view.  Never guesses from text."
  (if (not index)
      events
    (let ((requests (car index)) (answers (cdr index))
          (remaining romacs-agent-history-page-answers-limit)
          (result nil) (pending nil) (omitted 0))
      (dolist (event events)
        (cond
         ((memq (plist-get event :type) '(input arrival))
          (setq result (romacs-agent-history--flush-answers pending omitted result)
                pending nil omitted 0)
          (let* ((uuid (plist-get event :uuid))
                 (req (and (stringp uuid) (gethash uuid requests)))
                 (cell (and (stringp uuid) (gethash uuid answers))))
            (push (if req (append event (list :request req)) event) result)
            (when cell
              (let ((take (min remaining (length (cdr cell)))))
                (setq pending (seq-take (cdr cell) take)
                      omitted (- (car cell) take)
                      remaining (- remaining take))))))
         ((eq (plist-get event :type) 'done)
          (setq result (romacs-agent-history--flush-answers pending omitted result)
                pending nil omitted 0)
          (push event result))
         (t (push event result))))
      (nreverse (romacs-agent-history--flush-answers pending omitted result)))))

(defun romacs-agent-history-close (handle)
  "Close a paged history HANDLE."
  (when (integerp handle) (romacs--harness-log-close handle)))

(defun romacs-agent-history-page (harness handle &optional budget below)
  "The page above what is drawn of HANDLE's transcript, read by HARNESS's
history within BUDGET (`romacs-agent-history-page' by default), BELOW
when the transcript's lines below it are drawn: (EVENTS . MORE), MORE
whether some of it is unread still."
  (let* ((page (apply #'romacs--harness-log-fill handle 'up (or budget romacs-agent-history-page)))
         (more (plist-get page :hole)))
    (cons (funcall (romacs-agent-history--get harness :page-events) (plist-get page :items) more below)
          more)))

(defun romacs-agent-history-open-logs (harness logs &optional budget)
  "The last page of HARNESS's LOGS (each PATH or (PATH . END), oldest
first), read within BUDGET: (EVENTS . HANDLE), HANDLE naming the unread
rest for `romacs-agent-history-page' and `romacs-agent-history-close', nil
when read whole."
  (if-let* ((handle (romacs--harness-log-open logs harness)))
      (let ((keep nil))
        (unwind-protect
            (let ((page (romacs-agent-history-page harness handle budget)))
              (setq keep (and (cdr page) handle))
              (cons (car page) keep))
          (unless keep (romacs-agent-history-close handle))))
    (list nil)))

(defun romacs-agent-history-open-run (run &optional budget)
  "Open a `paged' segment RUN and return `(EVENTS . HANDLE)'."
  (when (eq (plist-get run :kind) 'paged)
    (romacs-agent-history-open-logs (plist-get run :harness) (plist-get run :paths) budget)))

(defun romacs-agent-history-open-page (harness imported &optional budget)
  "The last page of the transcript IMPORTED names (:path, and :size, how
much of it was the harness's before Romacs went on with it), read by
HARNESS's history within BUDGET: (EVENTS . HANDLE), HANDLE naming the
rest of it, for `romacs-agent-history-page' and then
`romacs--harness-log-close', nil when it was read whole; nil when the file
is gone."
  (let ((path (plist-get imported :path)))
    (when (file-readable-p path)
      (romacs-agent-history-open-logs harness (list (cons path (plist-get imported :size))) budget))))

(defun romacs-agent-history--window (harness imported)
  "The transcript IMPORTED names read whole by HARNESS's history: its last
`romacs-agent-history-view-bytes', from a prompt on.  Return (EVENTS .
CUT), CUT whether earlier turns were left out; nil when the file is gone."
  (let* ((path (plist-get imported :path))
         (end (or (plist-get imported :size) (file-attribute-size (file-attributes path)) 0))
         (beg (max 0 (- end romacs-agent-history-view-bytes))))
    (when (file-readable-p path)
      (let ((events (funcall (romacs-agent-history--get harness :events)
                             (romacs-agent-transcript-read path beg end (romacs-agent-history--get harness :keep)))))
        ;; Cut: from the first prompt on.
        (when (> beg 0)
          (while (and events (not (memq (plist-get (car events) :type) '(input arrival)))) (pop events)))
        (cons (romacs-agent-history--called events) (> beg 0))))))

(defun romacs-agent-history-events (harness imported)
  "The events of the transcript IMPORTED names (:path, and :size, how much
of it was the harness's before Romacs went on with it), read by HARNESS's
history: its last `romacs-agent-history-view-bytes', from a prompt on
where HARNESS reads it whole, its page of that many bytes otherwise.
Return (EVENTS . CUT), CUT whether earlier turns were left out; nil when
the file is gone."
  (if (romacs-agent-history-paged-p harness)
      (when-let* ((read (romacs-agent-history-open-page
                         harness imported
                         (list most-positive-fixnum romacs-agent-history-view-bytes romacs-agent-history-view-bytes))))
        (unwind-protect (cons (car read) (and (cdr read) t))
          (when (cdr read) (romacs--harness-log-close (cdr read)))))
    (romacs-agent-history--window harness imported)))

(defun romacs-agent-history-draw (session imported)
  "Draw the transcript IMPORTED names (:path, and :size, how much of it
was the harness's before Romacs went on with it) into the current view,
for SESSION: its end, from a prompt on."
  (let ((facts nil))
    (dolist (event (romacs-agent-log-draw-imported session imported))
      (pcase-dolist (`(,key . ,_) romacs-agent-history--facts)
        (when (plist-get event key) (setq facts (plist-put facts key (plist-get event key))))))
    (romacs-agent-history--keep-facts session facts)))

(defvar-local romacs-agent-history--item nil "The transcript this view shows.")

(defvar-keymap romacs-agent-history-text-map
  :doc "Keys of a harness transcript's text: a chat's, but read-only."
  :parent romacs-agent-log-transcript-map
  "<remap> <self-insert-command>" #'undefined
  "?" #'describe-mode
  "g" #'undefined
  "u" #'undefined
  "D" #'undefined
  "q" #'quit-window
  "r" #'romacs-agent-history-resume-this)

(defvar-keymap romacs-agent-history-mode-map
  :doc "Keys of a harness transcript's view: its text's, wherever point is."
  :parent romacs-agent-history-text-map)

(define-derived-mode romacs-agent-history-mode special-mode "Agent history"
  "A harness's own transcript, read-only, drawn as a chat's transcript
\(romacs-agent-log.el) with no composer, so none of a chat's composing
commands applies: \\[romacs-agent-history-resume-this] goes on with it.
\\{romacs-agent-history-text-map}"
  :interactive nil
  (setq-local truncate-lines nil word-wrap t)
  (setq-local header-line-format "")
  ;; As a chat's: its bars never in what one copies.
  (add-function :filter-return (local 'filter-buffer-substring-function) #'romacs-agent-log--undecorated)
  (setq romacs-agent-log--text-map romacs-agent-history-text-map))

;;;###autoload
(defun romacs-agent-history-open (item &optional action)
  "Show the transcript ITEM (one of `romacs-agent-history-items') read-only,
as `romacs-agent-display' does with ACTION."
  (let ((buffer (cl-find-if (lambda (buffer) (equal (plist-get (buffer-local-value 'romacs-agent-history--item buffer) :path)
                                                    (plist-get item :path)))
                            (buffer-list))))
    (unless buffer
      (let ((ready nil))
        (setq buffer (generate-new-buffer (format "*history: %s*" (plist-get item :title))))
        (unwind-protect
            (progn
              (with-current-buffer buffer
                (romacs-agent-history-mode)
                (setq romacs-agent-history--item item
                      romacs-agent-log--session (romacs-agent--make
                                                 :id (plist-get item :id) :harness (plist-get item :harness)
                                                 :provider (plist-get item :provider) :config-dir (plist-get item :config-dir)
                                                 :cwd (plist-get item :cwd) :title (plist-get item :title) :state 'history
                                                 :tools (make-hash-table :test #'equal) :streamed (make-hash-table :test #'equal))
                      romacs-agent-ui--session romacs-agent-log--session
                      ;; No composer: the transcript is the whole buffer.
                      romacs-agent-log--end (point-max-marker))
                (set-marker-insertion-type romacs-agent-log--end t))
              ;; Shown first: its rules fit its window.
              (romacs-agent-display buffer action)
              (with-current-buffer buffer
                (romacs-agent-history-draw romacs-agent-log--session (list :path (plist-get item :path)))
                (romacs-agent-log--header-show))
              (setq ready t))
          (unless ready
            (when (buffer-live-p buffer) (kill-buffer buffer))))))
    (romacs-agent-display buffer action)
    ;; On its last entry, its end in view: nothing here is typed at.
    (goto-char (point-max))
    (romacs-agent-log-previous 1)
    (recenter -1)
    buffer))

(defun romacs-agent-history-resume (item &optional action)
  "Go on with the transcript ITEM as a Romacs session, through its
harness's own resume, and show its chat, as `pop-to-buffer' does with
ACTION: the session already going on with it, when there is one,
attached or resumed."
  (let* ((id (plist-get item :id))
         (known (romacs-agent--native-session (plist-get item :harness) (plist-get item :config-dir) id))
         (session (if known (romacs-agent--continue known)
                    (romacs-agent-import (plist-get item :harness) id (plist-get item :path)
                                         (plist-get item :cwd) (plist-get item :title)
                                         (plist-get item :provider) (plist-get item :config-dir)))))
    (romacs-agent-ui--batch)
    (romacs-agent-show session action)))

(defun romacs-agent-history-resume-this ()
  "Go on with this transcript as a Romacs session."
  (interactive nil romacs-agent-history-mode)
  (let ((item romacs-agent-history--item) (view (current-buffer)))
    (romacs-agent-history-resume item)
    (kill-buffer view)))

(provide 'romacs-agent-history)
;;; romacs-agent-history.el ends here

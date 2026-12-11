;;; romacs-agent-drivers.el --- Harness driver registry, queries and environment -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Layer 1 of the `romacs-agent' DAG.  Owns harness driver registration
;; (`romacs-agent-define-harness'), worker driver discovery, driver
;; capability queries, native conversation identity, and harness
;; environment scrubbing.

;;; Code:
(require 'cl-lib)
(require 'seq)
(require 'romacs-agent-core)

(defun romacs-agent-mode-kind-of (harness mode &optional plan)
  "Canonical mode kind for HARNESS's permission MODE, or `plan' when PLAN."
  (if plan 'plan
    (when-let* ((mode mode)
                (driver (cdr (gethash harness romacs-agent--driver-table))))
      (if-let* ((kind (plist-get driver :mode-kind)))
          (funcall kind mode)
        (let ((modes (plist-get driver :modes)))
          (and (listp modes) (plist-get (cdr (assoc mode modes)) :kind)))))))

(defun romacs-agent-mode-kind (session)
  "SESSION's permission mode as every harness's is read: `plan' in plan
mode, else what its driver's :mode-kind makes of the mode its harness
said, or nil when that is none of them or not known."
  (romacs-agent-mode-kind-of (romacs-agent-harness session)
                             (romacs-agent-permission-mode session)
                             (plist-get (romacs-agent-options session) :plan)))

(defun romacs-agent-modes (session)
  "The permission modes SESSION's harness offers, each (MODE :kind KIND
:label LABEL :description DESC)."
  (let ((modes (romacs-agent--harness-get session :modes)))
    (if (functionp modes) (funcall modes session) modes)))

(defun romacs-agent-request-event (session id request)
  "Recover SESSION's approval event for its pending REQUEST with ID."
  (or (when-let* ((decode (romacs-agent--harness-get session :request-event)))
        (funcall decode id request))
      (list :type 'approval :request-id id)))

(defvar romacs-agent--drivers nil
  "Each harness Romacs runs and its driver, (HARNESS . DRIVER), the last
defined first.")

(defvar romacs-agent--driver-table (make-hash-table :test #'eq)
  "Harness to its cell of `romacs-agent--drivers', the lookup by name.")

(defvar romacs-agent--driver-generation 0
  "Counts the drivers' definitions: what was derived from them (T3's
instances) is derived again when it changes.")

(defun romacs-agent-define-harness (harness &rest driver)
  "Define how Romacs runs HARNESS, by DRIVER's keys:

  :display NAME, :icon ICON     its name and its icon in views, a string
      or a role of `romacs-agent-glyph-alist';
  :config-variable VARIABLE, :config-default DIRECTORY
      the variable naming its configuration directory, and the
      directory it uses while that is unset;
  :program-option, :arguments-option
      the options holding its program and its extra arguments;
  :effort-option NAME   the MCP model option for effort, reasoningEffort
      or effort (default); targets accept both spellings;
  :mode-kind (MODE)   optional: what its permission MODE, as its
      `session' or `mode' events say it, is among every harness's:
      `bypass' (nothing asked), `auto' (a reviewer answers), `ask',
      `edits' (edits go unasked) or `plan'; nil for none of them
      (`romacs-agent-mode-kind');
  :modes MODES   optional: list (or function of SESSION) of modes the
      harness offers, each (MODE :kind KIND :label LABEL :description DESC);
  :set-mode (SESSION MODE)   optional: pure planner for applying permission
      MODE to SESSION, returning a wire object to write now, `restart' to
      relaunch on it, or nil when the next turn carries it
      (`romacs-agent-set-mode'); must have no side effects before the
      caller validates and commits the switch;
  :idle-compact-prompt TEXT   optional: a prompt that compacts the
      harness's conversation while its prompt cache is warm;
  :scrub NAMES   variables it sets for the commands it runs (its own
      session's): no harness Romacs runs inherits them;
  :lifetime   `persistent' (one process reading lines) or `per-turn'
      (one run per turn, its prompt on stdin);
  :select (SESSION MODEL EFFORT) optional, for a persistent harness: how an
                           idle one takes a new model and effort: (ID .
                           LINE) pairs to write, each acknowledged with
                           a `selection-ack' event; nil when its
                           next message carries them; else `restart':
                           resumed with the new option words
  :models-probe (INSTANCE) optional: how INSTANCE's program is asked for
                           its models with no session, nil when it is
                           not to be, or a string saying why not now
                           (it must never renew the account's sign-in
                           under its sessions), else a plist: :argv its
                           words, :input what it reads, and :read a
                           function of each object it writes, nil until
                           (:models ROWS) or (:error TEXT) answers
                           (`romacs-agent--probe-models')
  :argv (SESSION RESUME)   its command line, RESUME going on with its
      conversation;
  :input (SESSION TEXT ID)   the object a persistent harness reads as the
      user's message, ID its request id;
  :background-waiting (SESSION)   optional: whether SESSION's open turn is
      parked waiting on background workers
      (`romacs-agent--background-waiting-p');
  :clear-background-waiting (SESSION)   optional: clear SESSION's parked
      background-waiting state immediately when a waiting turn resumes;
  :interrupt (SESSION)   the object interrupting its turn, `signal' (the
      run ends by SIGTERM), or nil when there is no turn to interrupt;
  :respond (SESSION REQUEST-ID ALLOW MESSAGE)   the object answering an
      approval it asked for: ALLOW nil denies with MESSAGE, t allows as
      asked, a plist allows with :answers ((QUESTION . ANSWER) ...) to
      the questions its `approval' event's :questions asked, or with
      :always for the rest of the session;
  :request-event (ID REQUEST)   optional: recover the approval event
      shown for a pending REQUEST in a new view;
  :decode (DIRECTION OBJECT CONTEXT)   decode a journaled object in
      direction `in' (written to the harness) or `out' (written by it);
  :decode-context (SESSION DIRECTION OBJECT)   optional: read the values
      the decoder needs before calling it.  The decoder treats those
      values and the object as read-only and returns a list of events.
  Decoder events include:
      `handshake' events (:state PLIST) fold into its startup state.
      `done' ends a turn: :error, :text, :reason, :limit (refused at
      its usage limit) and :failure `authentication' (its account's
      sign-in refused, `romacs-agent-sign-in-refuse').
      `record-state' applies private bookkeeping (:state PLIST of
      :reply, :message, :streamed, :compacting, :incoming or :resume-at).
      A tool
      event with :state started marks its :id as seen.
      `selection-ack' carries :request-id and :ok.  `model-inventory'
      carries :models, cached only for a live session;
      `approval' carries :approval-wire, the pending request to keep
      before delivery.  `answered' removes it; `approval-withdrawn'
      removes it silently.  Both identify it with :request-id;
  :next (SESSION)   its next object to write (from
      `romacs-agent-driver-state'): a startup step, or once ready a line
      it owes (an answer to its harness's request); :ready once started
      up, or nil to wait for an answer; absent, it is ready at launch.
      Messages wait until ready;
  :resume-environment ENTRIES   added to its environment on a resume;
  :streamed-skip ()   optional: called in a buffer of journal lines, a
      function of a line's start and end saying whether it only streams
      what a whole record among them says again (Claude's `stream_event'
      deltas before their `assistant' record): a chat's replay passes
      over it unparsed (`romacs-agent--read-journal');
  :usage (HOME CALLBACK)   optional: ask, asynchronously, the usage of
      the account configured at HOME (its configuration directory,
      absolute), without a turn: CALLBACK is called once with a
      `rate-limit' snapshot (`romacs-agent-usage'), or with nil and a
      string saying why it is not known now.  It reads the sign-in its
      harness keeps and never renews it: only the harness's own
      sessions do, or a renewal rotates the tokens under them.  An
      account at its limit is asked again and again
      (`romacs-agent-room-check-interval'), any by `romacs-agent-refresh';
  :usage-request (SESSION)   optional: the line asking SESSION's live
      harness for its account's usage, its answer decoded as a
      `rate-limit' snapshot; nil when it cannot be asked yet.  Asked in
      place of :usage while the account has such a session;
  :credentials-stamp (HOME)   optional: the stamp of the account's
      sign-in configured at HOME, its credentials file's
      (`romacs-agent--file-stamp'), which changes as it signs in again:
      a refused sign-in no longer holds once it does
      (`romacs-agent-sign-in-refused');
  :presented-plan-p (SESSION ID)   optional: whether request ID is the
      plan the harness presents, its allowing taking it out of plan mode
      (`romacs-agent-respond'); a harness whose plans are no request marks
      its `plan' events :proceed instead, which the chat offers to proceed
      with by leaving plan mode;
  :native-id-p (STRING)   whether STRING can name its conversation;
  :forks (SESSION)   present when a session can start from another's
      conversation as it stands, by the harness's own fork (its options'
      :fork, the source's native id): whether SESSION's next run forks its
      source again, having no conversation of its own yet;
  :rollback (SESSION RECORDS REQUEST)   how SESSION's conversation goes
      back to before prompt REQUEST, RECORDS its journal's live records
      (`romacs-agent--live-records'): a line to write its live harness, or
      (relaunch [BEFORE]), its next run starting there, BEFORE (when
      given) called once the rollback is journaled and before that run;
      a `user-error' when it cannot;
  :resume-at (RECORDS REQUEST)   optional: where its conversation resumes
      once rolled back to before prompt REQUEST, of RECORDS (as
      :rollback's), or nil for its start: kept in the rollback's note, so
      a resume reads it from the fold (`:resume-at' of
      `romacs-agent-driver-state'), never from the records;
  :owed-turns (SESSION)   optional: the messages SESSION's harness is owed
      as turns of their own, each (TEXT IMAGES), that its next run would
      lose (a missed steer's): a renewal sends them to the new one;
  :renew (SESSION)   present when SESSION can go on in a new conversation
      (romacs-agent-renew.el): the id its next run begins it under, or
      nil when the harness names it as it starts.  A driver may fold
      :renew-block (NATIVE . REASON) into its state to keep an unfinished
      conversation on its own native id, or nil to clear the block;
  :manual-renew-only   non-nil leaves automatic compaction to the
      harness while still allowing explicitly requested renewal;
  :conversation-files (HOME SESSION)   the files, relative to its
      configuration directory HOME, that hold SESSION's conversation:
      what moves with it to another instance of the harness;
  :cwd-copies (HOME SESSION FROMS TO)   optional, for a harness that
      files a conversation by the directory it ran in: the copies, each
      (SOURCE . TARGET), absolute, under HOME, that let SESSION's
      conversation, run in the first of the names FROMS that holds it,
      resume from TO; `lost' when none holds it or it cannot be put
      where the harness looks, and it begins anew (`romacs-agent--rehome');
  :tool-error (OUTPUT)   optional: normalize a failed tool call's OUTPUT text;
  :subagent-tool (NAME INPUT)   optional: return (:title TITLE :type TYPE)
      when tool NAME with INPUT starts a harness-internal subagent, else nil;
  :sender-fields ALIST   optional: alist of (PLIST-KEY . JSON-KEY) for
      harness-specific external sender identity fields on messages
      (`romacs-agent-make-message', `romacs-agent--message-json');
  :external-reply-line (ADDRESS)   optional: reply instruction line for an
      external peer at ADDRESS on this harness;
  :history PLIST   optional transcript reader.  :files (DIRECTORY LIMIT)
      returns (PATH SIZE MTIME) rows; :find (DIRECTORY ID) returns a path
      or nil.  :keep (OBJECT) selects parsed JSON lines.  :describe
      (OBJECTS PATH) returns the description of a bounded head, or nil;
      :events (OBJECTS) returns chat events in order.  :page-events
      (ITEMS ABOVE BELOW), optional, reads a page `romacs--harness-log-fill'
      gives as chat events, ABOVE when the transcript goes on above it
      (its first turn may have begun there), BELOW when below it (its
      last turn may go on); with it a view reads the transcript a page
      at a time.  :unavailable-note, optional string or function of
      SESSION shown when an offline session has recorded segments but no
      readable transcript.  The
      reader owns the format; `romacs-agent-history' owns indexing and
      display.

The file defining it is kept (:file) so background readers can load its driver.
Defining it again replaces it."
  (when-let* ((file (and (not (plist-member driver :file)) (or load-file-name buffer-file-name))))
    (setq driver (append driver (list :file file))))
  (let ((cell (gethash harness romacs-agent--driver-table)))
    (if cell
        (setcdr cell driver)
      (setq cell (cons harness driver))
      (push cell romacs-agent--drivers)
      (puthash harness cell romacs-agent--driver-table)))
  (cl-incf romacs-agent--driver-generation)
  (when (boundp 'romacs-agent--sessions)
    (maphash (lambda (_id s) (when (eq (romacs-agent-harness s) harness) (setf (romacs-agent-driver s) nil)))
             romacs-agent--sessions))
  harness)

(defun romacs-agent--driver-files (&optional harnesses)
  "Return driver files for HARNESSES, or for all registered drivers when nil."
  (seq-uniq (cl-loop for (harness . driver) in romacs-agent--drivers
                     for file = (plist-get driver :file)
                     when (and file (or (null harnesses) (memq harness harnesses)))
                     collect file)))

(defun romacs-agent--driver-features (&optional harnesses)
  "Return feature symbols for registered HARNESSES (all when nil)
that `require' can locate on `load-path'."
  (seq-uniq (cl-loop for file in (romacs-agent--driver-files harnesses)
                     for feat = (intern (file-name-base file))
                     when (and (featurep feat) (locate-library (symbol-name feat)))
                     collect feat)))

(defun romacs-agent--driver-sources (&optional harnesses)
  "Capture the driver files and search path a reader of HARNESSES needs."
  (when-let* ((files (romacs-agent--driver-files harnesses)))
    (list :files files :load-path load-path)))

(defun romacs-agent--load-driver-sources (sources)
  "Load the drivers in SOURCES and retain their search path in this reader."
  (when sources
    (setq load-path (seq-uniq (append (plist-get sources :load-path) load-path)))
    (let ((loaded (mapcar #'file-name-sans-extension (romacs-agent--driver-files))))
      (dolist (file (plist-get sources :files))
        (unless (member (file-name-sans-extension file) loaded)
          (with-demoted-errors "romacs-agent: loading driver: %S" (load file nil t)))))))

(defun romacs-agent--driver-of (harness)
  (or (cdr (gethash harness romacs-agent--driver-table))
      (user-error "No harness %s (Romacs runs: %s)" harness
                  (mapconcat (lambda (h) (symbol-name (car h))) romacs-agent--drivers ", "))))

(defun romacs-agent--driver (session)
  "SESSION's driver, looked up once."
  (or (romacs-agent-driver session)
      (setf (romacs-agent-driver session) (romacs-agent--driver-of (romacs-agent-harness session)))))

(defun romacs-agent--harness-get (session key)
  (plist-get (romacs-agent--driver session) key))

(defun romacs-agent--decode-driver-record (session direction object &optional driver)
  "Decode OBJECT in DIRECTION with SESSION's context: its driver's events,
nil for a driver without :decode.
DRIVER, when given, is the driver whose records a probe of SESSION reads."
  (when-let* ((driver (or driver (romacs-agent--driver session)))
              (decode (plist-get driver :decode)))
    (funcall decode direction object
             (when-let* ((context (plist-get driver :decode-context)))
               (funcall context session direction object)))))

(defun romacs-agent--idle-compact-prompt (session)
  "SESSION's harness prompt for idle compaction, if it has one."
  (plist-get (or (romacs-agent-driver session)
                 (cdr (gethash (romacs-agent-harness session) romacs-agent--driver-table)))
             :idle-compact-prompt))

(defun romacs-agent-request-id (session)
  "A new request id for SESSION's harness, above every line it was given."
  (setf (romacs-agent-requests session) (1+ (max (romacs-agent-requests session) (romacs-agent-inputs session)))))

(defun romacs-agent--harness-display (harness)
  (or (plist-get (romacs-agent--driver-of harness) :display) (capitalize (symbol-name harness))))

(defun romacs-agent--per-turn-p (session)
  (eq (romacs-agent--harness-get session :lifetime) 'per-turn))

(defun romacs-agent--argv (session resume)
  "SESSION's harness's command line, RESUME going on with its conversation."
  (funcall (romacs-agent--harness-get session :argv) session resume))

(defun romacs-agent--driver-sender-fields ()
  "External sender identity fields declared by registered drivers:
an alist of (PLIST-KEY . JSON-KEY)."
  (cl-loop for driver in (mapcar #'cdr romacs-agent--drivers)
           append (plist-get driver :sender-fields)))

(defun romacs-agent--external-reply-line (address &optional receiver)
  "Reply instruction line for external peer ADDRESS on RECEIVER, or nil.
Uses RECEIVER's driver `:external-reply-line' when RECEIVER is given,
else the first registered driver declaring one."
  (when-let* ((formatter (or (and receiver (romacs-agent--harness-get receiver :external-reply-line))
                             (and (null receiver)
                                  (cl-some (lambda (entry) (plist-get (cdr entry) :external-reply-line))
                                           romacs-agent--drivers)))))
    (funcall formatter address)))

(defun romacs-agent--home (harness config-dir)
  "HARNESS's configuration directory CONFIG-DIR (nil: its default), absolute."
  (directory-file-name (expand-file-name (or config-dir (plist-get (romacs-agent--driver-of harness) :config-default)))))

(defun romacs-agent--native-key (harness config-dir native)
  "The identity of HARNESS's conversation NATIVE in CONFIG-DIR: two
configuration directories can hold the same id."
  (format "%s\n%s\n%s" harness (romacs-agent--home harness config-dir) native))

(defun romacs-agent--import-id (harness config-dir native)
  "The session id of HARNESS's conversation NATIVE in CONFIG-DIR, imported:
a digest of its identity, UUID-shaped."
  (let ((hash (secure-hash 'sha256 (romacs-agent--native-key harness config-dir native))))
    (format "%s-%s-%s-%s-%s" (substring hash 0 8) (substring hash 8 12) (substring hash 12 16)
            (substring hash 16 20) (substring hash 20 32))))

(defun romacs-agent--native-session (harness config-dir native)
  "The session going on with HARNESS's conversation NATIVE in CONFIG-DIR."
  (let ((key (romacs-agent--native-key harness config-dir native)))
    (cl-find-if (lambda (session)
                  (and (eq (romacs-agent-harness session) harness)
                       (equal (romacs-agent--native-key harness (romacs-agent-config-dir session)
                                                        (romacs-agent--native-id session))
                              key)))
                (hash-table-values romacs-agent--sessions))))

(defun romacs-agent--driver-anew (session &rest state)
  "SESSION's driver state for a new run: STATE, and what its conversation
keeps across runs (`:rolled-back', `:resume-at', `:renew-block', and
`:renew-continuation')."
  (let ((old (romacs-agent-driver-state session)))
    (append state
            (cl-loop for key in '(:rolled-back :resume-at :renew-block :renew-continuation)
                     when (plist-member old key) append (list key (plist-get old key))))))

(defun romacs-agent--ring-launch-p (session)
  "Launch target for SESSION in `--ring' mode: log path string, t, or nil.
Returns the log path its harness's `:log-path' names (Claude, a resumed
Codex thread), t when none exists yet and it declares `:ring t' (a fresh
Codex thread), or nil otherwise (agy, per-turn harnesses)."
  (unless (romacs-agent--per-turn-p session)
    (let ((log-fn (romacs-agent--harness-get session :log-path)))
      (or (and log-fn (funcall log-fn session))
          (and (romacs-agent--harness-get session :ring) t)))))

(defun romacs-agent--steer-deferred-p (session)
  "Whether SESSION's driver places steers from journal order instead of
drawing them optimistically on submit."
  (when-let* ((session)
              (driver (or (romacs-agent-driver session)
                          (cdr (gethash (romacs-agent-harness session) romacs-agent--driver-table)))))
    (and (plist-get driver :steer-deferred) t)))

(defun romacs-agent--background-waiting-p (session)
  "Whether SESSION's open turn is parked waiting on background workers.
Its driver's `:background-waiting' predicate says; nil when absent."
  (when-let* ((session)
              (driver (or (romacs-agent-driver session)
                          (cdr (gethash (romacs-agent-harness session) romacs-agent--driver-table))))
              (pred (plist-get driver :background-waiting)))
    (and (funcall pred session) t)))

(defun romacs-agent--editor-variable-p (name)
  "Whether NAME is one of the editor's own variables, ROMACS_*: each
describes this editor's run (its build, sources, usage log, font), so no
harness or command it runs inherits one.  A rule, not a list: a new
launch variable is covered as it is added.  Nothing a harness runs reads
one of the editor's (its relay and supervisor read none)."
  (string-prefix-p "ROMACS_" name))

(defun romacs-agent--editor-variables ()
  "The names of the editor's own variables its environment holds now."
  (cl-loop for entry in process-environment
           when (and (string-match "\\`\\([^=]+\\)=" entry)
                     (romacs-agent--editor-variable-p (match-string 1 entry)))
           collect (match-string 1 entry)))

(defconst romacs-agent-git-variables '("GIT_DIR" "GIT_WORK_TREE" "GIT_INDEX_FILE")
  "What points git at another repository than the directory it runs in:
an editor's, inherited, would send a harness's git (and Romacs's own) to
the editor's checkout.")

(defconst romacs-agent-orchestrator-variables '("T3CODE_THREAD_ID" "T3CODE_CLI_PATH")
  "Variables an orchestrator running this editor sets for its own child:
no harness Romacs runs is that child.")

(defun romacs-agent--dropped-variables ()
  "What no harness inherits: the editor's launch variables, an
orchestrator's, git's repository pointers, and every harness's own (its
configuration variable, and what it sets for the commands it runs): a
harness parent's would otherwise reach any child, a Claude Code parent's
a Codex child too.  A session's own configuration variable is given again,
by `env'."
  ;; The launch markers are named whatever the editor's environment holds:
  ;; it holds none (`romacs--launch-markers'), the user manager's may.
  (delete-dups (append (romacs-agent--editor-variables) (romacs--launch-markers)
                       romacs-agent-orchestrator-variables romacs-agent-git-variables
                       (cl-loop for (_ . driver) in romacs-agent--drivers
                                append (cons (plist-get driver :config-variable) (plist-get driver :scrub))))))

(defun romacs-agent--harness-environment ()
  "The editor's environment without what no harness inherits
\=(`romacs-agent--dropped-variables'): a list of its own, so a `setenv'
under it never changes the editor's."
  (let ((dropped (make-hash-table :test #'equal)))
    (dolist (name (romacs-agent--dropped-variables)) (puthash name t dropped))
    (copy-sequence
     (cl-remove-if (lambda (entry)
                     (let ((end (string-search "=" entry)))
                       (and end (or (gethash (substring entry 0 end) dropped)
                                    (romacs-agent--editor-variable-p (substring entry 0 end))))))
                   process-environment))))

(defun romacs-agent--environment-arguments ()
  "systemd-run arguments giving a unit this session's environment, by
name: systemd-run takes each value from its own environment, so none
shows on a command line other users can read."
  (cl-loop for entry in process-environment
           when (string-match "\\`\\([A-Za-z_][A-Za-z0-9_]*\\)=" entry)
           collect (concat "--setenv=" (match-string 1 entry))))

(provide 'romacs-agent-drivers)
;;; romacs-agent-drivers.el ends here

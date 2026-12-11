;;; romacs-agent-ui.el --- Agent sessions' state, header and workers -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Romacs's own interface to agent sessions (romacs-agent.el), beside the
;; chat itself (romacs-agent-log.el, its menu romacs-agent-menu.el):
;;
;; - One state for a session (`romacs-agent-ui--state-key'), every view's:
;;   the header, the workers' rows and the agent board
;;   (romacs-agent-board.el, `romacs-agents').
;; - What runs under a session: its delegated sessions and its harness's
;;   own subagents, as rows, summarised in its header.
;; - A chat's header: harness, permission mode, model, context used.

;;; Code:
(require 'romacs-truncate)
(require 'romacs-ui-faces)
(require 'cl-lib)
(require 'romacs-agent)
(require 'romacs-agent-summary)
(require 'romacs-agent-glyphs)
(require 'romacs-key-hint)
(require 'romacs-agent-rows)
(require 'romacs-agent-ask)
(require 'romacs-markdown)
(require 'romacs-agent-log)
(require 'romacs-agent-menu)

;;;###autoload
(defvar romacs-agents-map
  (let ((map (make-sparse-keymap)))
    (define-key map "n" #'romacs-agent-start)
    (define-key map "b" #'romacs-agent-switch)
    (define-key map "B" #'romacs-agent-switch-all)
    (define-key map "a" #'romacs-agents)
    map)
  "Global prefix map for starting and finding agent sessions.
\\{romacs-agents-map}")

;; Global, so under C-x (C-c C-<key> is a major mode's).  Its keys are plain
;; letters: gud's and edebug's under C-x C-a are control keys, and the
;; prefix maps merge.
;;;###autoload (define-key ctl-x-map "\C-a" romacs-agents-map)
;; gud binds its own global map on C-x C-a as it loads: the agents' map
;; goes under it, gud's keys first (LISP-GUD-PREFIX).
;;;###autoload (with-eval-after-load 'gud (unless (keymap-parent gud-global-map) (set-keymap-parent gud-global-map romacs-agents-map)))

(declare-function romacs-agents "romacs-agent-board" ())
(declare-function romacs-agent-switch "romacs-agent-switch" (&optional all))
(declare-function romacs-agent-switch-all "romacs-agent-switch" ())
(declare-function romacs-agent-resume-time "romacs-agent-reap" (session))
(declare-function romacs-agent-watch-unit "romacs-agent-watch" (session))
(declare-function romacs-agent-watch-label "romacs-agent-watch" (unit))
(declare-function romacs-agent-index-unloaded-sessions "romacs-agent-index" (&optional parent))

;;; Faces

(defface romacs-agent-prompt '((t :inherit highlight :extend t))
  "A user's prompt in a chat: a band across the window, so what the user
said stands apart from what agents and sessions said.")
(defface romacs-agent-note '((t :inherit romacs-agent-dim :slant italic))
  "A note of what happened to the session (a compaction, a model switch, a
fork), said by no one: the quietest row.")
(defface romacs-agent-rule '((t :inherit romacs-ui-rule))
  "The rule closing a turn and above the composer: the kit's rule colour.")
(defface romacs-agent-running '((t :inherit romacs-working-running))
  "What is running: a tool's mark, the live rule.  The working thread's
colour, which no theme's syntax faces can make read as an error.")
(defface romacs-agent-dim '((t :inherit shadow))
  "Settled rows, thinking, folded output and metadata.")
;; Its colour derived with the chat's other dim faces, now it is defined.
(romacs-agent-log--derive)
(defface romacs-agent-done '((t :inherit success))
  "A settled mark.")
(defface romacs-agent-approval '((t :inherit romacs-working-waiting :weight bold))
  "An approval the harness waits for.")
(defface romacs-agent-error '((t :inherit error))
  "A failed tool call or turn.")
(defface romacs-agent-model '((t :inherit font-lock-type-face))
  "The model in a chat's header.")
(defface romacs-agent-model-next '((t :inherit romacs-agent-model :slant italic))
  "The model a session switches to once its turn ends.")
(defface romacs-agent-model-was '((t :inherit shadow))
  "The model a session runs on while a switch away from it waits.")
(defface romacs-agent-effort '((t :weight bold))
  "A reasoning effort; each level's face inherits it.")
(defface romacs-agent-effort-default '((t :inherit shadow))
  "No effort named: the harness's own.")
(defface romacs-agent-effort-low '((t :inherit (romacs-agent-effort success))) "Effort low.")
(defface romacs-agent-effort-medium '((t :inherit (romacs-agent-effort font-lock-constant-face))) "Effort medium.")
(defface romacs-agent-effort-high '((t :inherit (romacs-agent-effort font-lock-keyword-face))) "Effort high.")
(defface romacs-agent-effort-xhigh '((t :inherit (romacs-agent-effort warning))) "Effort xhigh.")
(defface romacs-agent-effort-max '((t :inherit (romacs-agent-effort error))) "Effort max.")
(defface romacs-agent-effort-ultra '((t :inherit (romacs-agent-effort error) :underline t)) "Effort ultra.")
(defface romacs-agent-context '((t :inherit font-lock-number-face))
  "Context tokens in a chat's header.")
(defface romacs-agent-mode-bypass '((t :inherit error :weight normal))
  "A chat's header: its harness asks nothing.")
(defface romacs-agent-mode-auto '((t :inherit warning :weight normal))
  "A chat's header: a reviewer answers what its harness asks.")
(defface romacs-agent-mode-ask '((t :inherit success :weight normal))
  "A chat's header: its harness asks the user.")
(defface romacs-agent-mode-edits '((t :inherit font-lock-builtin-face))
  "A chat's header: its harness edits files unasked, and asks the rest.")
(defface romacs-agent-mode-plan '((t :inherit font-lock-keyword-face :weight bold))
  "A chat's header: its harness plans and changes nothing.")
(defface romacs-agent-mode-unknown '((t :inherit shadow))
  "A chat's header: its harness's permission mode not known.")
(defface romacs-agent-section '((t :inherit font-lock-function-name-face :weight bold))
  "A project heading on the home page.")
(defface romacs-agent-delegate '((t :inherit romacs-working-running))
  "Face of a delegated task's title: the theme's colour for work, never a
syntax face's, which a theme may draw as red as an error.")
(defface romacs-agent-message '((t :inherit romacs-working-running))
  "The other session on a message's row: its sender, or the one it goes
to; the theme's colour for work, never a syntax face's.")
(defface romacs-agent-message-bar '((t :inherit romacs-working-running))
  "The bar before each line of a message between sessions.")
(defface romacs-agent-ui-sent '((t :inherit shadow :slant italic))
  "A message this chat sent another thread: set apart from words for the
user.")
(defface romacs-agent-link '((t :inherit link))
  "Face of a link to a delegated task's thread.")
(defface romacs-agent-unread '((t :weight bold))
  "A session whose last turn ended since its chat was shown.")

(defvar-local romacs-agent-ui--session nil)

;;; What the board and the header share

(require 'keymap-popup)
(require 'romacs-agent-diff)
(require 'romacs-agent-rollback)
(require 'romacs-agent-renew)
(require 'romacs-agent-handoff)
(require 'romacs-agent-idle)

(defalias 'romacs-agent-ui--tool-name #'romacs-agent-rows-name)

(defun romacs-agent-ui--subagent-tool-p (session name input)
  "Return subagent metadata (:title :type) when tool NAME with INPUT on
SESSION spawns an internal subagent, via SESSION's driver `:subagent-tool'."
  (when-let* ((session)
              (classifier (romacs-agent--harness-get session :subagent-tool)))
    (funcall classifier name input)))

(defun romacs-agent-ui--subagent-meta (session event)
  "Return subagent metadata (:title :type) for tool EVENT on SESSION, or nil.
Uses driver-normalized `:subagent' metadata first, falling back to
SESSION's driver `:subagent-tool' hook."
  (let ((meta (plist-get event :subagent)))
    (cond ((consp meta) meta)
          (meta (list :title (plist-get event :title)))
          (t (romacs-agent-ui--subagent-tool-p session (plist-get event :name) (plist-get event :input))))))

(defun romacs-agent-ui--selection-label (selection)
  "SELECTION, a model and effort, for a person: unnamed, the harness's own."
  (mapconcat #'identity (or (delq nil (list (plist-get selection :model) (plist-get selection :effort)))
                            '("harness's own"))
             " · "))

(defun romacs-agent-ui--context-share (used window)
  "How full a context of WINDOW tokens is with USED of them, as \"NN%\",
or nil when either is not known."
  (and (numberp used) (numberp window) (> window 0)
       (format "%d%%" (round (* 100.0 (/ used (float window)))))))

;;; What runs under a session
;;
;; A session's delegated tasks and its harness's own subagents, as rows for
;; the actions menu and a line for the header.  Both are made here, once per
;; batch of the events that change them: drawing only reads them.

(defvar romacs-agent-ui--children-changed (make-hash-table :test #'eq)
  "The sessions whose rows are to be made again.")
(defvar romacs-agent-ui--children-timer nil)

(defvar romacs-agent-ui--unloaded-waiting (make-hash-table :test #'equal)
  "Persisted session IDs with live descendants, updated by the worker batch.")

(defvar romacs-agent-ui-changed-hook nil
  "Run once per batch of events that may change sessions' states.
The agent board and chat headers follow.")

(defun romacs-agent-ui--batch ()
  "At the end of a batch, refresh changed rows and run
`romacs-agent-ui-changed-hook'."
  (unless romacs-agent-ui--children-timer
    (setq romacs-agent-ui--children-timer (run-at-time 0 nil #'romacs-agent-ui--children-flush))))

(defun romacs-agent-ui--children-changed (session)
  "Make SESSION's rows again at the end of this batch of events: not while
it replays (`romacs-agent--replaying-p'), drawn once it catches up
\(`romacs-agent-ui--caught-up')."
  (unless (romacs-agent--replaying-p session)
    (puthash session t romacs-agent-ui--children-changed)
    (romacs-agent-ui--batch)))

(defun romacs-agent-ui--children-flush ()
  (setq romacs-agent-ui--children-timer nil)
  (let ((sessions (hash-table-keys romacs-agent-ui--children-changed)))
    (clrhash romacs-agent-ui--children-changed)
    (romacs-agent-ui--flush-rows sessions)
    ;; While a start restores, its views are told once, by the batch its
    ;; end runs (`romacs-agent-restored-hook'): not a turn of its loading
    ;; at a time, each redrawing every row.
    (unless romacs-agent--restoring (romacs-agent--run-hook 'romacs-agent-ui-changed-hook))))

(defun romacs-agent-ui--flush-rows (sessions)
  "Make SESSIONS' rows again; their headers and an open actions menu
follow, and the parent of one whose state that changed, in the next batch."
  (dolist (session sessions)
    (let ((owner (or (romacs-agent-loaded (romacs-agent-id session)) session)))
      (romacs-agent-ui--summarize-children owner)
      (when (romacs-agent-ui--worker-state-moved-p owner)
        (romacs-agent-ui--parent-changed owner))
      (romacs-agent-ui--header-refresh owner)
      ;; Its chat's actions menu, when open, lists its workers as they are.
      (when-let* ((buffer (gethash (romacs-agent-id owner) romacs-agent-log--chats))
                  ((buffer-live-p buffer))
                  ((buffer-live-p keymap-popup--buffer))
                  ((eq buffer (plist-get (keymap-popup--session-state keymap-popup--buffer) :source))))
        (keymap-popup--refresh keymap-popup--buffer)))))

(defun romacs-agent-ui--parent-changed (session)
  "Queue SESSION's parent, including a parent known only to the store: not
while SESSION replays, as its catching up does (`romacs-agent-ui--caught-up')."
  (when-let* (((not (romacs-agent--replaying-p session)))
              (id (plist-get (romacs-agent-options session) :parent))
              (parent (romacs-agent-get id t)))
    (romacs-agent-ui--children-changed parent)))

(defun romacs-agent-ui--put-unloaded-waiting (id live)
  "Say whether session ID, not loaded, waits on a worker LIVE
\(`romacs-agent-ui--unloaded-waiting'): its summary's state follows."
  (if live (puthash id t romacs-agent-ui--unloaded-waiting) (remhash id romacs-agent-ui--unloaded-waiting))
  (romacs-agent--summary-stale id))

(defun romacs-agent-ui--worker-state-moved-p (session)
  "Announce SESSION's state or update its persisted projection's liveness."
  (let ((id (romacs-agent-id session)))
    (if (eq (gethash id romacs-agent--sessions) session)
        (progn
          (romacs-agent-ui--put-unloaded-waiting id nil)
          (romacs-agent-ui--announce session))
      (let ((previous (gethash id romacs-agent-ui--unloaded-waiting))
            (live (and (romacs-agent-ui--live-rows-p (romacs-agent-children-rows session)) t)))
        (romacs-agent-ui--put-unloaded-waiting id live)
        (not (eq previous live))))))

(defun romacs-agent-ui-worker (session id)
  "SESSION's harness worker with ID, if known."
  (when-let* ((id) (workers (romacs-agent-subagents session)))
    (gethash id workers)))

(defun romacs-agent-ui--track-subagent (session event)
  "Keep what tool EVENT says of SESSION's harness's own subagents."
  (let* ((id (plist-get event :id)) (row (romacs-agent-ui-worker session id))
         (parent (plist-get event :parent))
         (name (plist-get event :name)) (time (plist-get event :time)))
    (pcase (plist-get event :state)
      ('started
       (cond ((plist-get (romacs-agent-ui-worker session parent) :subagent)
              (romacs-agent-ui--track-task session (list :id parent :state 'progress :activity name :time time)))
             ((and (stringp id) (not row) (not parent))
              (when-let* ((meta (romacs-agent-ui--subagent-meta session event)))
                (romacs-agent-ui--track-task
                 session (list :id id :state 'started :subagent t :time time :seq (plist-get event :seq)
                               :title (plist-get meta :title)))))))
      ;; A background task ends by its own notice.
      ((or 'completed 'failed)
       (when (and row (plist-get row :subagent) (not (plist-get row :task)))
         (romacs-agent-ui--track-task session event))))))

(defun romacs-agent-ui--task-state (state)
  "A harness task's end STATE in a card's words."
  (pcase state ('completed "completed") ('failed "failed") (_ "cancelled")))

(defvar romacs-agent-ui--task-tools (make-hash-table :test #'eq :weakness 'key)
  "Each session's running harness tasks: a table of task id to the tool id
whose row runs it.  A task's event finds its row by it, not by a scan.")

(defun romacs-agent-ui--task-tools (session)
  "SESSION's table of running harness tasks (`romacs-agent-ui--task-tools')."
  (or (gethash session romacs-agent-ui--task-tools)
      (let ((tasks (make-hash-table :test #'equal)))
        (when-let* ((rows (romacs-agent-subagents session)))
          (maphash (lambda (id row)
                     (when-let* ((task (plist-get row :task))) (puthash task id tasks)))
                   rows))
        (puthash session tasks romacs-agent-ui--task-tools))))

(defun romacs-agent-ui--forget-task (session row)
  "ROW no longer runs its task: SESSION's index forgets it."
  (when-let* ((task (plist-get row :task)))
    (remhash task (romacs-agent-ui--task-tools session))))

(defun romacs-agent-ui--task-row (row event)
  "Return worker ROW with the lifecycle change described by EVENT.
A row that starts keeps the record it started at, :since.  An end only
inferred (:inferred, `romacs-agent-ui-end-workers-but') gives way to the
harness's own report of it."
  (let ((row (copy-sequence row))
        (state (plist-get event :state)))
    (pcase state
      ('started
       (when (plist-get event :subagent)
         (setq row (plist-put (plist-put row :subagent t) :hidden nil)))
       (unless (equal (plist-get row :state) "running")
         (setq row (plist-put (plist-put (plist-put (plist-put row :activity nil) :started (plist-get event :time))
                                         :since (plist-get event :seq))
                              :inferred nil)))
       (when (and (not (plist-get row :title)) (plist-get event :title))
         (setq row (plist-put row :title (plist-get event :title))))
       (setq row (plist-put row :state "running"))
       (setq row (plist-put row :unseen nil))
       (plist-put row :task (plist-get event :task)))
      ('backgrounded (plist-put row :hidden nil))
      ('progress
       (if (equal (plist-get row :state) "running")
           (plist-put (plist-put row :activity (plist-get event :activity))
                      :time (or (plist-get event :time) (plist-get row :time)))
         row))
      ;; Ended once: a second notice of its end (its status update, then
      ;; its notification) leaves it as it ended.
      ((or 'completed 'failed 'stopped)
       (if (or (equal (plist-get row :state) "running") (plist-get row :inferred))
           (plist-put (plist-put (plist-put (plist-put (plist-put row :task nil) :inferred nil)
                                            :state (romacs-agent-ui--task-state state))
                                 :unseen (eq state 'failed))
                      :time (or (plist-get event :time) (plist-get row :time)))
         row))
      (_ row))))

(defun romacs-agent-ui--track-task (session event)
  "Keep what task EVENT says of the work SESSION's harness runs under a tool
call: its subagents, and commands.  The task's row is its tool's, made
here for a tool that is not a subagent's: hidden while it runs in the
foreground, as the tool's own card shows it."
  (let* ((table (romacs-agent-subagents session))
         (task (plist-get event :task))
         (id (or (plist-get event :id) (and task (gethash task (romacs-agent-ui--task-tools session)))))
         (old (and id table (gethash id table)))
         (state (plist-get event :state)))
    (when (and id (or old (memq state '(started completed failed stopped))))
      (let ((row (romacs-agent-ui--task-row
                  (or old (list :tool id :state "running" :since (plist-get event :seq)
                                :time (plist-get event :time) :started (plist-get event :time)
                                :title (plist-get event :title) :subagent (plist-get event :subagent)
                                :hidden (not (plist-get event :background))))
                  event)))
        (unless (equal old row)
          (unless table (setq table (setf (romacs-agent-subagents session) (make-hash-table :test #'equal))))
          (when (and old (not (equal (plist-get old :task) (plist-get row :task))))
            (romacs-agent-ui--forget-task session old))
          (when (and (eq state 'started) task) (puthash task id (romacs-agent-ui--task-tools session)))
          (puthash id row table)
          (romacs-agent-ui--children-changed session))))))

(defun romacs-agent-ui--end-subagents (session next gone time)
  "End SESSION's foreground workers at TIME, and background ones when GONE.
When NEXT starts a new turn, discard the rows of finished workers."
  (when-let* ((table (romacs-agent-subagents session)))
    (maphash (lambda (id row)
               (let ((running (equal (plist-get row :state) "running")))
                 (cond (next (unless running
                               (romacs-agent-ui--forget-task session row)
                               (remhash id table)))
                       ((and running (or gone (not (plist-get row :task))))
                        (romacs-agent-ui--forget-task session row)
                        (puthash id (romacs-agent-ui--task-row row (list :state 'stopped :time time)) table)))))
             table)
    (when (zerop (hash-table-count table)) (setf (romacs-agent-subagents session) nil))
    (romacs-agent-ui--children-changed session)))

(defconst romacs-agent-ui--state-statuses
  '("detached" "attached" "stopped" "asleep" "supervisor not reachable" "cancelled")
  "The `status' events that change what a session's state reads.")

(defun romacs-agent-ui--state-event-p (event)
  "Whether EVENT may change its session's state (`romacs-agent-ui--state-key'):
a plan only when it is offered to proceed with (`romacs-agent-plan-offer')."
  (or (memq (plist-get event :type)
            '(run session input approval answered done exit unstarted settled watch-changed rolled-back title))
      (and (eq (plist-get event :type) 'plan) (plist-get event :proceed))
      (and (eq (plist-get event :type) 'status) (member (plist-get event :text) romacs-agent-ui--state-statuses))))

(defvar romacs-agent-ui--announced (make-hash-table :test #'eq :weakness 'key)
  "Each session's state key as its views were last told of it.")

(defun romacs-agent-ui--announce (session)
  "Note SESSION's state key as its views' now; return whether it moved."
  (let ((key (romacs-agent-ui--state-key session)))
    (unless (eq key (gethash session romacs-agent-ui--announced))
      (puthash session key romacs-agent-ui--announced)
      t)))

(defun romacs-agent-ui--state-moved-p (session event)
  "Whether SESSION's EVENT may have changed a state its views show.  An
event whose kind can is, a `changed' or `handshake' one only when the
state's key differs from the one its views were last told: an option, a
driver handshake, or a selection that leaves it as it was redraws no
row."
  (if (memq (plist-get event :type) '(changed handshake))
      (romacs-agent-ui--announce session)
    (and (romacs-agent-ui--state-event-p event)
         (progn (romacs-agent-ui--announce session) t))))

(defconst romacs-agent-ui--gone-statuses '("asleep" "stopped")
  "The `status' events that say this editor stopped a session's harness:
put to sleep, or ended.  Its supervisor journals no exit then.")

(defun romacs-agent-ui--harness-gone-p (event)
  "Whether EVENT says its session's harness is gone, and the work it ran
in the background with it: its exit, a stop here
\(`romacs-agent-ui--gone-statuses'), or a new run (a resume, a renewal,
a switch of harness), which the run before it may have left unjournaled."
  (pcase (plist-get event :type)
    ((or 'exit 'run) t)
    ('status (and (member (plist-get event :text) romacs-agent-ui--gone-statuses) t))))

(defun romacs-agent-ui-track-workers (session event)
  "Update SESSION's harness workers from EVENT, for local or remote views."
  (pcase (plist-get event :type)
    ('tool (romacs-agent-ui--track-subagent session event))
    ;; A harness's notice of a task's end alone (`romacs-agent--claude-task-update').
    ((or 'task 'task-end) (romacs-agent-ui--track-task session event))
    ('input (romacs-agent-ui--end-subagents session t nil nil))
    ('done (romacs-agent-ui--end-subagents session nil nil (plist-get event :time)))
    (_ (when (romacs-agent-ui--harness-gone-p event)
         (romacs-agent-ui--end-subagents session nil t (plist-get event :time))))))

(defun romacs-agent-ui-running-workers (session)
  "The tool ids of SESSION's harness's workers that run, as rows say."
  (when-let* ((table (romacs-agent-subagents session)))
    (cl-loop for id being the hash-keys of table using (hash-values row)
             when (equal (plist-get row :state) "running") collect id)))

(defun romacs-agent-ui-end-workers-but (session seq ids)
  "End SESSION's workers that run here, started by its record SEQ, but are
not among IDS: those its own editor says ran once it had applied its
records through SEQ (its service's row).  A stop, a reap or another
harness there ended them, and no record says so: their end is inferred
\(:inferred), and the harness's own report of it, should it come, says
how they ended (`romacs-agent-ui--task-row')."
  (when-let* ((table (romacs-agent-subagents session)))
    (let ((gone nil))
      (maphash (lambda (id row)
                 (when (and (equal (plist-get row :state) "running") (not (member id ids))
                            (integerp (plist-get row :since)) (<= (plist-get row :since) seq))
                   (push id gone)))
               table)
      (dolist (id gone)
        (puthash id (plist-put (plist-put (copy-sequence (gethash id table)) :state "cancelled") :inferred t)
                 table))
      (when gone (romacs-agent-ui--children-changed session)))))

(defun romacs-agent-ui-reset-workers (session)
  "Forget SESSION's worker state before replaying it from a fresh snapshot."
  (remhash session romacs-agent-ui--task-tools)
  (setf (romacs-agent-subagents session) nil)
  (romacs-agent-ui--children-changed session))

(defun romacs-agent-ui--stopped-p (session)
  "Whether SESSION's harness surely runs no more: nothing attaches it, and
it ended, never started, or was stopped here (`romacs-agent-stopped')."
  (and (not (process-live-p (romacs-agent-connection session)))
       (or (memq (romacs-agent-state session) '(ended unstarted))
           (romacs-agent-stopped session))))

(defun romacs-agent-ui--restore-workers (session _manifest)
  "Refresh the worker rows of SESSION, now that its saved state is loaded.
Its harness gone (`romacs-agent-ui--stopped-p'), what it still ran ended
with it.  One a supervisor still runs keeps its workers."
  (when (and (romacs-agent-subagents session) (romacs-agent-ui--stopped-p session))
    (romacs-agent-ui--end-subagents session nil t nil))
  (romacs-agent-ui--children-changed session)
  (romacs-agent-ui--parent-changed session))

(add-hook 'romacs-agent-loaded-functions #'romacs-agent-ui--restore-workers)

(defun romacs-agent-ui--track-children (session event)
  "Note what EVENT changes of what runs under SESSION, or above it.
Return whether SESSION's state may have moved (`romacs-agent-ui--state-moved-p'),
decided once per event."
  (let ((moved (romacs-agent-ui--state-moved-p session event)))
    (romacs-agent-ui-track-workers session event)
    (when (eq (plist-get event :type) 'watch-changed)
      (romacs-agent-ui--children-changed session))
    (when moved (romacs-agent-ui--parent-changed session))
    moved))

;; A row's :key is its state's (`romacs-agent-ui--states'), made with
;; the rows: drawing, ranking and its parent's state only read it.

(defun romacs-agent-ui--child-row (child)
  "Delegated session CHILD as a row: its state's :key, and the one it
shows once nothing goes on in it, :inactive."
  (let* ((key (if (romacs-agent-settled-p child) 'settled (romacs-agent-ui--state-key child)))
         (unit (and (eq key 'watching) (romacs-agent-watch-unit child))))
    (list :session child :key key :inactive (romacs-agent-ui--inactive-key child key)
          :title (romacs-agent-title child) :time (romacs-agent-last-time child)
          :unit unit :activity (and unit (nth 2 (romacs-agent-ui--state-of key unit))))))

(defun romacs-agent-ui--inactive-key (session key)
  "The state SESSION, whose state is KEY, shows once nothing goes on in it."
  (cond ((or (memq key '(failed unstarted)) (romacs-agent-failed session)) 'failed)
        ((> (romacs-agent-done-seq session) 0) 'completed)
        (t 'idle)))

(defun romacs-agent-ui--row-key (row)
  "Harness task ROW's state key, by its status: a failure is news until a
turn of its session starts, a completion never (its session's turn tells it)."
  (let ((key (romacs-agent-ui--status-key (plist-get row :state))))
    (if (or (eq key 'completed) (and (eq key 'failed) (not (plist-get row :unseen)))) 'idle key)))

(defun romacs-agent-ui--row-rank (row)
  (romacs-agent-ui--rank (plist-get row :key)))

(defun romacs-agent-ui--summarize-children (session)
  "Make SESSION's loaded and stored worker rows and its summary."
  (let ((rows (append (mapcar #'romacs-agent-ui--child-row
                              (append (romacs-agent-children session)
                                      (when-let* ((id (romacs-agent-id session)))
                                        (romacs-agent-index-unloaded-sessions id))))
                      (and (romacs-agent-subagents session)
                           (mapcar (lambda (row) (append (list :key (romacs-agent-ui--row-key row)) row))
                                   (cl-remove-if (lambda (row) (plist-get row :hidden))
                                                 (hash-table-values (romacs-agent-subagents session))))))))
    (setf (romacs-agent-children-rows session)
          (sort rows (lambda (a b)
                       (let ((x (romacs-agent-ui--row-rank a)) (y (romacs-agent-ui--row-rank b)))
                         (if (= x y) (> (or (plist-get a :time) 0) (or (plist-get b :time) 0)) (< x y)))))
          (romacs-agent-children-summary session)
          (romacs-agent-ui--workers-summary (romacs-agent-children-rows session)))
    (romacs-agent--summary-stale (romacs-agent-id session))))

(defconst romacs-agent-ui--worker-kinds
  '((approval approval "Needs approval" romacs-agent-approval)
    (question question "Asks you" romacs-agent-approval)
    (failed failure "Failed" romacs-agent-error)
    (subagents working "Working" romacs-agent-running)
    (threads threads "Threads live" romacs-agent-running))
  "What a session's header counts of its workers, as (KIND GLYPH WORD
FACE), GLYPH its mark's role (`romacs-agent-glyph-alist'): what wants
the user, then its harness's own subagents running, then its delegated
threads still live.")

(defun romacs-agent-ui--worker-kind (row)
  "The kinds worker ROW counts as (`romacs-agent-ui--worker-kinds')."
  (let ((key (plist-get row :key)))
    (delq nil (list (and (memq key '(approval question failed)) key)
                    (cond ((plist-get row :session) (and (memq key romacs-agent-ui--live-keys) 'threads))
                          ;; A command the harness runs is no subagent.
                          ((and (eq key 'working) (plist-get row :subagent)) 'subagents))))))

(defun romacs-agent-ui--workers-summary (rows)
  "ROWS, a session's workers ranked, as its header's counts by kind
\(`romacs-agent-ui--worker-kinds'), or nil when none counts: hovering lists
every worker by title and state."
  (let* ((kinds (mapcan #'romacs-agent-ui--worker-kind rows))
         (parts (delq nil (mapcar (lambda (kind) (let ((count (cl-count (car kind) kinds)))
                                                   (and (> count 0) (romacs-agent-ui--count kind count))))
                                  romacs-agent-ui--worker-kinds))))
    (when parts
      (let ((text (mapconcat #'identity parts (propertize (if romacs-agent-glyphs " " " · ") 'face 'romacs-agent-dim)))
            (listing (mapconcat (lambda (row)
                                  (let* ((key (plist-get row :key))
                                         (activity (and (eq key 'watching) (plist-get row :activity))))
                                    (format "%s: %s" (or (plist-get row :title) "task")
                                            (or (and activity (or (get-text-property 0 'help-echo activity) activity))
                                                (downcase (nth 2 (romacs-agent-ui--state-of key)))))))
                                (seq-take rows 20) "\n")))
        (add-text-properties 0 (length text) (list 'help-echo listing) text)
        text))))

(defvar romacs-agent-ui--turn-starts (make-hash-table :test #'eq :weakness 'key)
  "Each session's last turn start seen live: (TIME . DONE-SEQ), the turn
end it came after.")

(defun romacs-agent-ui--see-failed-children (session event)
  "SESSION's live turn starts at EVENT, a message after a turn's end (one
steering the turn under way starts none): a failure of a task it
delegated that was there when its turn before started has been in view a
whole turn, and is seen now, as opening the task's chat sees it."
  (when (and (eq (plist-get event :type) 'input) (romacs-agent--live-p session))
    (let ((before (gethash session romacs-agent-ui--turn-starts)))
      (unless (and before (eql (cdr before) (romacs-agent-done-seq session)))
        (when before
          (dolist (child (romacs-agent-children session))
            (when (and (eq (romacs-agent-ui--state-key child) 'failed)
                       (<= (or (romacs-agent-last-time child) 0) (car before)))
              (romacs-agent-mark-seen child))))
        (puthash session (cons (or (plist-get event :time) (float-time)) (romacs-agent-done-seq session))
                 romacs-agent-ui--turn-starts)))))

(defun romacs-agent-ui--on-event (session event)
  "Follow SESSION's EVENT in what runs under it and above it, and the
views a changed state moves (the chat draws it, and its header, itself:
`romacs-agent-log--on-event').  While SESSION replays, only its workers
are kept: its views and its parent's follow once it catches up
\(`romacs-agent-ui--caught-up')."
  (romacs-agent-ui--see-failed-children session event)
  (if (romacs-agent--replaying-p session)
      (romacs-agent-ui-track-workers session event)
    (when (romacs-agent-ui--track-children session event)
      (romacs-agent-ui--batch))))

(add-hook 'romacs-agent-event-functions #'romacs-agent-ui--on-event)

(defun romacs-agent-ui--caught-up (session)
  "SESSION's replay is over: its state is announced, its rows and its
parent's made again, and its views drawn, once, in one batch."
  (romacs-agent-ui--announce session)
  (romacs-agent-ui--children-changed session)
  (romacs-agent-ui--parent-changed session)
  (romacs-agent-ui--batch))

(add-hook 'romacs-agent-caught-up-functions #'romacs-agent-ui--caught-up)
(add-hook 'romacs-agent-replay-aborted-functions #'romacs-agent-ui--caught-up)

(defun romacs-agent-ui--reparented (session event)
  "SESSION went under another parent (EVENT, `reparented', :from the one
it left, nil for none): both parents' rows are made again now, so what
reads them next sees it moved, and their views follow in this batch."
  (when (eq (plist-get event :type) 'reparented)
    (romacs-agent-ui--flush-rows
     (delq nil (mapcar (lambda (id) (and id (romacs-agent-get id t)))
                       (list (plist-get event :from) (plist-get (romacs-agent-options session) :parent)))))
    (romacs-agent-ui--batch)))

(add-hook 'romacs-agent-event-functions #'romacs-agent-ui--reparented)

;;; A session's state
;;
;; One vocabulary for a chat's header, its workers' rows and summary.
;; The states rank as T3 Code ranks its
;; threads' (Sidebar.logic.ts), what wants the user first.

(defcustom romacs-agent-glyphs t
  "Whether chats say a state by a glyph (🛠️ working, ✋ waiting for you, ❗
failed...) where the frame can draw it: the word shows on hover."
  :type 'boolean :group 'romacs-agent
  ;; Sessions' worker summaries and chats' headers are
  ;; made ahead: made again when it is set, never by loading this file
  ;; (which remakes the headers once its definitions are in, at its end).
  :initialize #'custom-initialize-default
  :set (lambda (symbol value)
         (set-default symbol value)
         (romacs-agent-ui--glyphs-changed)))

(defconst romacs-agent-ui--states
  (seq-map-indexed
   (lambda (state rank) (append state (list rank)))
   '((approval approval "Needs approval" romacs-agent-approval)
     (question question "Asks you" romacs-agent-approval)
     (failed failure "Failed" romacs-agent-error)
     (working working "Working" romacs-agent-running)
     (waiting waiting "Waiting on its workers" romacs-agent-running)
     (watching watching "Waiting on job" romacs-agent-running)
     (completed completed "Completed" romacs-agent-done)
     ;; Nothing to say: no glyph.
     (idle nil "Idle" romacs-agent-dim)
     (detached detached "Detached" romacs-agent-dim)
     (unstarted failure "Never started" romacs-agent-error)
     (ended ended "Ended" romacs-agent-dim)
     (history history "History" romacs-agent-dim)
     (settled nil "Settled" romacs-agent-dim)))
  "Every state a session or its worker is in, as (KEY GLYPH WORD FACE
RANK), GLYPH its mark's role (`romacs-agent-glyph-alist'), RANK its
place here.")

(defconst romacs-agent-ui--live-keys '(approval question working waiting watching)
  "The states something still goes on in.")

(defun romacs-agent-ui--state-of (key &optional unit)
  "The state KEY names, with words for UNIT when watching it."
  (let ((state (assq key romacs-agent-ui--states)))
    (if (and (eq key 'watching) unit)
        (pcase-let ((`(,name ,glyph ,_ ,face ,rank) state))
          (list name glyph (romacs-agent-watch-label unit) face rank))
      state)))

(defun romacs-agent-ui--rank (key)
  (nth 4 (romacs-agent-ui--state-of key)))

(defun romacs-agent-ui--news-p (key)
  "Whether state KEY reports news about a turn or its workers."
  (and (not (eq key 'watching))
       (< (romacs-agent-ui--rank key) (romacs-agent-ui--rank 'idle))))

(defun romacs-agent-ui--live-rows-p (rows)
  "Whether a ranked worker row in ROWS is live."
  (let ((last (romacs-agent-ui--rank 'watching)))
    (cl-loop for row in rows
             while (<= (romacs-agent-ui--row-rank row) last)
             thereis (memq (plist-get row :key) romacs-agent-ui--live-keys))))

(defun romacs-agent-ui--workers-live-p (session)
  "Whether one of SESSION's workers still goes on."
  (or (romacs-agent-ui--live-rows-p (romacs-agent-children-rows session))
      (and (not (gethash (romacs-agent-id session) romacs-agent--sessions))
           (gethash (romacs-agent-id session) romacs-agent-ui--unloaded-waiting))))

(defun romacs-agent-ui--state-key (session)
  "SESSION's state key (`romacs-agent-ui--states'), from its data alone:
its workers' as their rows were last made.  What goes on comes first,
then a settled session says nothing more.  A delegated session's
completion went to its parent: not news to the user."
  (let ((state (romacs-agent-state session)))
    (cond ((eql (romacs-agent-settled-seq session) romacs-agent--inactive-settlement) 'settled)
          ((eq state 'waiting-approval)
           (let ((questions (romacs-agent-questions session)))
             (if (and questions (not (seq-difference (romacs-agent-asks session) questions))) 'question 'approval)))
          ;; Cancelled, its failure is the user's own doing.
          ((and (romacs-agent-failed session) (romacs-agent-unseen-p session) (not (romacs-agent-cancelled session)))
           'failed)
          ((and (memq state '(starting running)) (romacs-agent--background-waiting-p session))
           (if (romacs-agent-watch-unit session) 'watching 'waiting))
          ((memq state '(starting running)) 'working)
          ((romacs-agent-plan-offer-waits session) 'question)
          ((eq state 'history) 'history)
          ((and (not (eq state 'ended)) (romacs-agent-watch-unit session)) 'watching)
          ((romacs-agent-ui--workers-live-p session) 'waiting)
          ((romacs-agent-settled-p session) 'settled)
          ((romacs-agent-cancelled session) 'ended)
          ((eq state 'detached) 'detached)
          ((eq state 'unstarted) 'unstarted)
          ((and (romacs-agent-unseen-p session) (not (romacs-agent-failed session))
                (not (plist-get (romacs-agent-options session) :parent)))
           'completed)
          ((eq state 'ended) 'ended)
          (t 'idle))))

(defun romacs-agent-ui--shown-key (key parent done failed)
  "A session's state KEY (`romacs-agent-ui--state-key') as every view shows
it: a delegated one whose PARENT is known and whose turn ended well
\(DONE past 0, not FAILED) is done, where its parent's user reads it."
  (if (and (eq key 'idle) parent (> done 0) (not failed)) 'completed key))

(defun romacs-agent-ui--status-key (word)
  "A task's status WORD, as `romacs-agent-tools--status' or a harness
task's row says it, as a state key."
  (pcase word
    ((or "running" "starting") 'working)
    ("waiting" 'approval)
    ("failed" 'failed)
    ("completed" 'completed)
    ((or "idle" "detached") (intern word))
    (_ 'ended)))

(defun romacs-agent-ui--glyph (role word face)
  "The mark of ROLE, or WORD where glyphs are off or it cannot be drawn,
in FACE, with WORD's hover text or WORD itself as help."
  (let ((glyph (romacs-agent-glyph role)))
    (propertize (if (and romacs-agent-glyphs (romacs-agent-ui--drawable-p glyph)) glyph word)
                'face face 'help-echo (or (get-text-property 0 'help-echo word) word))))

(defun romacs-agent-ui--drawable-p (glyph)
  "Whether the frame can draw GLYPH, a mark of one or more characters:
each character, but the joiners and variation selectors between them."
  (and (not (string-empty-p glyph))
       (seq-every-p (lambda (c) (or (memq c '(#x200D #xFE0E #xFE0F)) (char-displayable-p c))) glyph)))

(defun romacs-agent-ui--label (state)
  "STATE's glyph (`romacs-agent-ui--glyph'), or nil for a state without one."
  (pcase-let ((`(,_ ,glyph ,word ,face) state))
    (and glyph (romacs-agent-ui--glyph glyph word face))))

(defun romacs-agent-ui--count (state count)
  "COUNT of what is in STATE: its glyph and the count, else the count and
its word."
  (pcase-let* ((`(,_ ,glyph ,word ,face) state)
               (shown (romacs-agent-ui--glyph glyph word face))
               (word (downcase word)))
    (propertize (if (equal (substring-no-properties shown) (nth 2 state)) (format "%d %s" count word)
                  (format "%s%d" (romacs-agent-glyph glyph) count))
                'face face 'help-echo (format "%d %s" count word))))

(defun romacs-agent-ui--rollup (keys)
  "Count live and news states in KEYS in rank order (✋1 🛠️2), or return nil."
  (let ((parts (delq nil (mapcar (lambda (state)
                                   (let* ((key (car state)) (count (cl-count key keys)))
                                     (and (> count 0)
                                          (or (memq key romacs-agent-ui--live-keys) (romacs-agent-ui--news-p key))
                                          (romacs-agent-ui--count state count))))
                                 romacs-agent-ui--states))))
    (and parts (mapconcat #'identity parts (propertize (if romacs-agent-glyphs " " " · ") 'face 'romacs-agent-dim)))))

;;; A state's mark
;;
;; One mark for each kind of state, the same in every view of agents (the
;; board's rows, a chat's chips): what waits for the user ◆, failed ✗,
;; working ●, done ✓, nothing more ·.

(defface romacs-agent-chip '((t :weight bold :inverse-video t))
  "A state chip: a short word on its state's colour, set off from text.")
(defface romacs-agent-chip-done '((t :inherit (success romacs-agent-chip)))
  "A chip of something that finished well.")
(defface romacs-agent-chip-failed '((t :inherit (error romacs-agent-chip)))
  "A chip of something that failed.")
(defface romacs-agent-chip-working '((t :inherit (romacs-working-running romacs-agent-chip)))
  "A chip of something still working.")
(defface romacs-agent-chip-you '((t :inherit (romacs-working-waiting romacs-agent-chip)))
  "A chip of something waiting for the user.")
(defconst romacs-agent-ui--marks
  '((you chip-you romacs-agent-approval romacs-agent-chip-you "needs you")
    (failed failed romacs-agent-error romacs-agent-chip-failed "failed")
    (working chip-working romacs-agent-running romacs-agent-chip-working "working")
    (done ok romacs-agent-done romacs-agent-chip-done "done")
    (idle task-idle romacs-agent-dim nil "idle"))
  "Each kind of state (`romacs-agent-ui--chip-kind') as (KIND MARK FACE
CHIP-FACE WORD), MARK its glyph's role (`romacs-agent-glyph-alist'),
what wants the user first: the one mark every view of agents says it
by.")

(defun romacs-agent-ui--chip-kind (key)
  "The kind of state KEY (`romacs-agent-ui--states'): `you' waits for the
user, `failed', `working', `done' finished well and unseen, `idle' says
nothing more."
  (pcase key
    ((or 'approval 'question) 'you)
    ((or 'failed 'unstarted) 'failed)
    ((or 'working 'watching 'waiting) 'working)
    ('completed 'done)
    (_ 'idle)))

(defun romacs-agent-ui--mark (kind)
  "KIND's mark (`romacs-agent-ui--marks') in its face, its word on hover."
  (pcase-let ((`(,_ ,mark ,face ,_ ,word) (assq kind romacs-agent-ui--marks)))
    (propertize (romacs-agent-glyph mark) 'face face 'help-echo word)))

(defun romacs-agent-ui--kind-counts (keys)
  "State KEYS as each kind's mark and count, what wants the user first
\(◆1 ●2 ✗1 ✓3), or nil when none counts; `idle' is not counted."
  (let ((kinds (mapcar #'romacs-agent-ui--chip-kind keys)))
    (and-let* ((parts (delq nil (mapcar (lambda (entry)
                                          (let ((count (cl-count (car entry) kinds)))
                                            (and (> count 0) (not (eq (car entry) 'idle))
                                                 (concat (romacs-agent-ui--mark (car entry))
                                                         (propertize (number-to-string count) 'face (nth 2 entry))))))
                                        romacs-agent-ui--marks))))
      (string-join parts " "))))

;; Restored sessions raised no events for the board.
(add-hook 'romacs-agent-restored-hook #'romacs-agent-ui--batch)

;;; The header
;;
;; A value, never a form: the buffer's `header-line-format' is the string
;; `romacs-agent-log--header-show' last made, so showing it runs no Lisp.
;; It is made where the board's views are told a session changed: after
;; each of the session's events (a `changed' one too, for what no harness
;; event says), when the batch remakes the session's rows, and when what
;; draws a glyph changes.  It makes and writes nothing while the header
;; would read the same.  The string is the whole line, the same for every
;; window: what depends on a window is display's, which clips the band
;; where the window ends.

(defun romacs-agent-ui--harness-icon (harness)
  (let* ((icon (or (plist-get (cdr (gethash harness romacs-agent--driver-table)) :icon) 'chip-working))
         ;; Keep the header-line glyph unstyled so it shares the band's default
         ;; face run; an extra span here costs ~5-8k per idle/tick expansion.
         (icon (if (symbolp icon) (romacs-agent-glyph icon) icon)))
    (if (romacs-agent-ui--drawable-p icon) icon (symbol-name harness))))

(defun romacs-agent-ui--effort (effort)
  "EFFORT for a person, in its level's face: one Romacs does not know in
`romacs-agent-effort', none as \"default\"."
  (if effort
      (let ((face (intern (concat "romacs-agent-effort-" effort))))
        (propertize effort 'face (if (facep face) face 'romacs-agent-effort)))
    (propertize "default" 'face 'romacs-agent-effort-default)))

(defun romacs-agent-ui--default-effort (session selection)
  "The model default for SELECTION, using SESSION's running model when known."
  (let* ((current (equal selection (romacs-agent--selection session)))
         (model (and current (romacs-agent-model session)))
         (reported (and current (plist-get (romacs-agent-driver-state session) :reported-effort))))
    (or (and reported (equal model (car reported)) (cdr reported))
        (romacs-agent--model-default-effort
         session (if model (plist-put (copy-sequence selection) :model model) selection)))))

(defvar-local romacs-agent-ui--header-default-effort nil
  "The chat's running model and catalogue state, with its default effort.")

(defun romacs-agent-ui--current-effort (session)
  "The effort to display for SESSION, without reading a catalogue per event."
  (or (plist-get (romacs-agent-options session) :effort)
      (let* ((selection (romacs-agent--selection session))
             (key (list selection (romacs-agent-model session) (romacs-agent-harness session)
                        (plist-get (romacs-agent-driver-state session) :reported-effort)
                        (gethash (romacs-agent-provider session) romacs-agent--models-probes)
                        romacs-agent-models (romacs-agent--providers))))
        (unless (equal key (car romacs-agent-ui--header-default-effort))
          (setq romacs-agent-ui--header-default-effort
                (cons key (romacs-agent-ui--default-effort session selection))))
        (cdr romacs-agent-ui--header-default-effort))))

(defun romacs-agent-ui--header-inputs (session &optional summary)
  "All that SESSION's header reads of it, a plist, with whether glyphs
are on: the header is made from it (`romacs-agent-ui--header-text'), and
made again when it differs.  Its state is as every view of it says it,
its SUMMARY's (`romacs-agent-summary'), when given."
  (let* ((key (if summary (romacs-agent-summary-state-key summary) (romacs-agent-ui--state-key session))))
    (list :harness (romacs-agent-harness session) :provider (romacs-agent-provider session)
          :mode (romacs-agent-mode-kind session) :mode-said (romacs-agent-permission-mode session)
          :model (romacs-agent-model session) :effort (romacs-agent-ui--current-effort session)
          :switch (romacs-agent-ui--switch-of session)
          :workers (romacs-agent-children-summary session)
          :share (romacs-agent-ui--context-share (romacs-agent-context-used session)
                                                 (romacs-agent-context-window session))
          :resume (romacs-agent-resume-time session)
          :state key :unit (and (eq key 'watching) (romacs-agent-watch-unit session))
          :glyphs romacs-agent-glyphs)))

(defun romacs-agent-ui--mode (kind said)
  "Permission mode KIND (`romacs-agent-mode-kind') as a chat's header
shows it, each in its colour, \"?\" when not known; SAID, the harness's
own name for it, on hover."
  (propertize (if kind (symbol-name kind) "?")
              'face (pcase kind
                      ('bypass 'romacs-agent-mode-bypass) ('auto 'romacs-agent-mode-auto)
                      ('ask 'romacs-agent-mode-ask) ('edits 'romacs-agent-mode-edits)
                      ('plan 'romacs-agent-mode-plan) (_ 'romacs-agent-mode-unknown))
              'help-echo (if said (format "Permission mode: %s" said) "Permission mode not known yet")))

(defun romacs-agent-ui--switch-of (session)
  "What SESSION switches to once it can, a plist (:harness :provider
:model :effort), or nil: a selection armed (`romacs-agent-select'), or
another harness at its turn's end (`romacs-agent-renew-pending-switch')."
  (or (when-let* ((switch (romacs-agent-pending-selection session))
                  ;; In effect already, its harness coming back.
                  ((not (eq (plist-get switch :state) 'resuming))))
        (list :harness (romacs-agent-harness session) :provider (plist-get switch :provider)
              :model (plist-get switch :model) :effort (plist-get switch :effort)))
      (romacs-agent-renew-pending-switch session)))

;;; The chip: what a chat runs on
;;
;; The harness's glyph, the model and the effort, and what a switch waiting
;; goes to: the chat's header and its composer both show it, and a click
;; on it switches (`romacs-agent-chat-switch').  Made when what it says
;; changes, never as it is drawn.

(defvar-keymap romacs-agent-ui-chip-map
  :doc "Keys of a chat's chip: what it runs on."
  "<header-line> <mouse-1>" #'romacs-agent-ui-chip-click)

(defun romacs-agent-ui-chip-click (event)
  "Switch the model or harness of the chat whose chip EVENT clicked:
`romacs-agent-chat-switch', or what the clicked window's keys remap it to."
  (interactive "e")
  (with-selected-window (posn-window (event-start event))
    (call-interactively (or (command-remapping #'romacs-agent-chat-switch) #'romacs-agent-chat-switch))))

;; A mouse event's command: never one for M-x.
(put 'romacs-agent-ui-chip-click 'completion-predicate #'ignore)

(defvar-local romacs-agent-ui--chip nil
  "The chat's chip, (INPUTS . TEXT): the inputs it was last made from.")

(defun romacs-agent-ui--chip-model (harness model)
  "MODEL short (`romacs-agent-ui--instance'), \"...\" when not known yet."
  (let ((short (and model (romacs-agent-ui--instance nil harness model nil))))
    (if (or (null short) (string-empty-p short)) "..." short)))

(defun romacs-agent-ui--chip-side (glyph harness provider model effort face &optional whole)
  "One side of a chip: GLYPH, MODEL of HARNESS under PROVIDER when given,
and EFFORT: MODEL in FACE, EFFORT in its level's face; all of it in FACE
when WHOLE.  A glyph not whole is the band's: one face run fewer
\(`romacs-agent-ui--harness-icon')."
  (concat (and glyph (concat (if whole (propertize glyph 'face face) glyph) " "))
          (propertize (concat (and provider (concat provider " · "))
                              (romacs-agent-ui--chip-model harness model)
                              (and effort " · "))
                      'face face)
          (and effort (if whole (propertize effort 'face face) (romacs-agent-ui--effort effort)))))

(defun romacs-agent-ui--chip-help (harness provider model effort switch)
  "The chip's help: in full what it shows in short."
  (let ((said (lambda (harness provider model effort)
                (format "%s%s: %s, effort %s"
                        ;; A session not started yet may have none.
                        (cond ((gethash harness romacs-agent--driver-table) (romacs-agent--harness-display harness))
                              (harness (symbol-name harness))
                              (t "Agent"))
                        (if provider (format " (%s)" provider) "")
                        (or model "not reported yet") (or effort "the harness's own")))))
    (concat (funcall said harness provider model effort)
            (and switch (concat "\nNext, once it can: "
                                (funcall said (plist-get switch :harness)
                                         (or (plist-get switch :provider)
                                             (and (eq (plist-get switch :harness) harness) provider))
                                         (or (plist-get switch :model) "its default")
                                         (plist-get switch :effort))))
            (substitute-command-keys
             "\n\\<romacs-agent-log-mode-map>mouse-1 or \\[romacs-agent-chat-switch]: switch model or harness"))))

(defun romacs-agent-ui--chip-text (harness provider model effort switch)
  "The chip for a session of HARNESS under PROVIDER on MODEL at EFFORT,
and SWITCH waiting (`romacs-agent-ui--switch-of'): \"✳ opus-5-5 · high\",
\"→ ◎ gpt-6-sol · high\" after it while a switch waits."
  (let* ((next-harness (plist-get switch :harness))
         (other (and switch (not (eq next-harness harness))))
         (next-provider (plist-get switch :provider))
         (next-effort (plist-get switch :effort))
         ;; While a switch waits, what it leaves dims and where it goes reads first.
         (text (concat (romacs-agent-ui--chip-side (romacs-agent-ui--harness-icon harness) harness nil model effort
                                                   (if switch 'romacs-agent-model-was 'romacs-agent-model) switch)
                       (and switch
                            (concat (propertize " → " 'face 'romacs-agent-model-was)
                                    (romacs-agent-ui--chip-side
                                     (and other (romacs-agent-ui--harness-icon next-harness)) next-harness
                                     (and next-provider (not other) (not (equal next-provider provider)) next-provider)
                                     (or (plist-get switch :model) "default")
                                     ;; The effort its harness keeps is said once.
                                     (and (or other (not (equal next-effort effort)))
                                          ;; Left to the harness again, within it.
                                          (or next-effort (and (not other) "default")))
                                     'romacs-agent-model-next t))))))
    (add-text-properties 0 (length text)
                         (list 'help-echo (romacs-agent-ui--chip-help harness provider model effort switch)
                               'mouse-face 'highlight 'keymap romacs-agent-ui-chip-map)
                         text)
    text))

(defun romacs-agent-ui--chip (inputs)
  "The chip of INPUTS (`romacs-agent-ui--header-inputs'), made again only
when what it reads of them changed (`romacs-agent-ui--chip')."
  (let ((key (list (plist-get inputs :harness) (plist-get inputs :provider) (plist-get inputs :model)
                   (plist-get inputs :effort) (plist-get inputs :switch) (plist-get inputs :glyphs))))
    (unless (equal key (car romacs-agent-ui--chip))
      (setq romacs-agent-ui--chip (cons key (apply #'romacs-agent-ui--chip-text (butlast key)))))
    (cdr romacs-agent-ui--chip)))

(defun romacs-agent-ui-chip-of (chat)
  "The chip CHAT's header last showed, or nil."
  (cdr (buffer-local-value 'romacs-agent-ui--chip chat)))

(defun romacs-agent-ui--header-text (inputs)
  "A chat's header for INPUTS (`romacs-agent-ui--header-inputs'), only what
is worth a glance, what matters most first: what it runs on (its chip:
harness, model, effort and a switch waiting, where the composer shows it
too, never moved by what follows), its state, its permission mode, its
workers, and how full its context is.  The whole line: a window
too narrow for it shows its start, display clipping the band where the
window ends."
  (cl-destructuring-bind (&key mode mode-said workers share state unit resume &allow-other-keys)
      inputs
    (mapconcat
     #'identity
     (delq nil
           (list (romacs-agent-ui--chip inputs)
                 (romacs-agent-ui--label (romacs-agent-ui--state-of state unit))
                 (romacs-agent-ui--mode mode mode-said)
                 (and resume (propertize (concat (romacs-agent-glyph 'resume) (format-time-string "%H:%M" resume)) 'face 'warning
                                         'help-echo "Resumes by itself when its limit resets; z in the actions menu cancels"))
                 workers
                 (and share (propertize share 'face 'romacs-agent-context))))
     "  ")))

(defun romacs-agent-ui--header-refresh (session)
  "Make the header of SESSION's chat say what SESSION says now: its
workers' states, which its own events do not tell it, among it."
  (when-let* ((buffer (gethash (romacs-agent-id session) romacs-agent-log--chats))
              ((buffer-live-p buffer))
              ;; A copy a journal is replayed into names the same buffer.
              ((eq (buffer-local-value 'romacs-agent-log--session buffer) session)))
    (with-current-buffer buffer (romacs-agent-log--header-show))))

(defun romacs-agent-ui--headers-remake ()
  "Make every chat's header again, a transcript's view's too, whose
session is no recorded one."
  (dolist (buffer (buffer-list))
    (when (buffer-local-value 'romacs-agent-log--session buffer)
      (with-current-buffer buffer
        ;; What draws a glyph may have changed: the chip too is made anew.
        (setq romacs-agent-log--header-made nil romacs-agent-ui--chip nil)
        (romacs-agent-log--header-show)))))

(defun romacs-agent-ui--models-reported (instance)
  "Refresh the default effort in chats of INSTANCE."
  (let ((provider (plist-get instance :name)))
    (dolist (buffer (buffer-list))
      (when-let* ((session (buffer-local-value 'romacs-agent-log--session buffer))
                  ((equal (romacs-agent-provider session) provider)))
        (with-current-buffer buffer
          (setq romacs-agent-ui--header-default-effort nil)
          (romacs-agent-log--header-show))))))

(add-hook 'romacs-agent-models-changed-functions #'romacs-agent-ui--models-reported)

(defun romacs-agent-ui--glyphs-changed ()
  "What draws a glyph changed (`romacs-agent-glyphs', a mark of
`romacs-agent-glyph-alist', the frame's font):
every session's workers' line and every chat's header are made again."
  (mapc #'romacs-agent-ui--summarize-children (romacs-agent-sessions))
  (romacs-agent-ui--headers-remake))

(add-hook 'after-setting-font-hook #'romacs-agent-ui--glyphs-changed)
(add-hook 'romacs-agent-glyph-alist-changed-hook #'romacs-agent-ui--glyphs-changed)

;;; Words rows share

(defun romacs-agent-ui--ago (time)
  "How long ago TIME was, compactly."
  (if (not (numberp time)) ""
    (let ((seconds (max 0 (- (float-time) time))))
      (cond ((< seconds 60) "now")
            ((< seconds 3600) (format "%dm" (/ seconds 60)))
            ((< seconds 86400) (format "%dh" (/ seconds 3600)))
            (t (format "%dd" (/ seconds 86400)))))))

(defun romacs-agent-ui--instance (provider harness model default)
  "The model column: PROVIDER when not DEFAULT, then MODEL without its
HARNESS's prefix (claude-opus-5-5 is opus-5-5)."
  (let ((provider (and provider (not (equal provider default)) provider))
        (model (if (and model harness) (string-remove-prefix (concat (symbol-name harness) "-") model) model)))
    (mapconcat #'identity (delq nil (list provider model)) " · ")))

;; Loaded into a running session, its open chats' headers are this file's:
;; an older version's form names functions this one has changed.
(romacs-agent-ui--headers-remake)

(provide 'romacs-agent-ui)
;;; romacs-agent-ui.el ends here

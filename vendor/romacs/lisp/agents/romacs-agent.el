;;; romacs-agent.el --- Agent sessions that outlive the editor -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; An agent session is a harness (Claude Code's stream-json CLI, or Codex's
;; JSON-RPC `codex app-server') run by its own supervisor, `romacs-agent-host', which owns the harness's stdio and
;; journals every line under $XDG_STATE_HOME/romacs/agents/ID/.  The
;; supervisor is nobody's child (a transient user unit), so the harness
;; and its turn survive a closed window, a server stop and a new build: the
;; next server attaches to the supervisor's socket and replays the journal.
;; The harness reaches Romacs's tools through `romacs-mcp --reconnect', which
;; keeps the harness's MCP session across server restarts.
;;
;; The harness runs with the user's own configuration and permission mode:
;; Romacs passes none.  When the harness asks the user to approve a tool
;; (Claude Code's `can_use_tool' request, Codex's approval requests), the session raises an `approval' event and
;; writes back exactly what the user answered.
;;
;; Events are plists with a :type (session status delta thinking tool
;; compacted approval done error input exit unknown), the session and the journal
;; :seq; `romacs-agent-event-functions' receive them (romacs-agent-ui.el
;; renders them).

;;; Code:
(require 'cl-lib)
(require 'json)
(require 'romacs-mcp)
(require 'romacs-agent-record)
(require 'romacs-agent-driver)
(require 'romacs-agent-usage)
(require 'romacs-agent-core)
(require 'romacs-agent-drivers)
(require 'romacs-agent-providers)
(require 'romacs-agent-transport)
(require 'romacs-agent-journal)
(require 'romacs-agent-relay)
(require 'romacs-agent-state)
(require 'romacs-agent-attach)
(require 'romacs-agent-selection)
(require 'romacs-agent-launch)
(function-put 'romacs-agent-stopped 'compiler-macro nil)

(defvar romacs-agent--quiet)
(declare-function romacs-agent-show "romacs-agent-log")
(declare-function romacs-agent-pool "romacs-agent-pools" (harness))
(declare-function romacs-agent-pool-pick "romacs-agent-pools" (harness &optional except))
(declare-function romacs-agent-machines-start "romacs-agent-remote" ())
(declare-function romacs-agent-index-session "romacs-agent-index" (id))
(declare-function romacs-agent-item "romacs-agent-queue" (text &rest keys))
(declare-function romacs-agent-item-own "romacs-agent-queue" (item))
(declare-function romacs-agent--held-p "romacs-agent-queue" (session))
(declare-function romacs-agent--admit "romacs-agent-queue" (session item &optional first keep))
(declare-function romacs-agent--dequeue "romacs-agent-queue" (session item))
(declare-function romacs-agent--load "romacs-agent-kept" (dir))
(declare-function romacs-agent--unloaded-p "romacs-agent-fold" (dir &optional listed marked live))
(declare-function romacs-agent-restore-soon "romacs-agent-fold" ())
(declare-function romacs-agent-ui--batch "romacs-agent-ui" ())
(declare-function romacs-agent-watch-stop "romacs-agent-watch" (session))

(autoload 'romacs-agent-summary "romacs-agent-summary"
  "Session ID's state as plain data, what its views read of it.

\(fn ID &optional SOURCE)")

;;; Startup probes

;; Keep startup's probe available without loading this library.
;;;###autoload
(progn
  (defun romacs-agent--restore-at-startup ()
    "Schedule a restore at GUI startup when supervisors or obligations exist."
    (unless noninteractive
      (let ((root (romacs-agent--runtime-root)) (marks (romacs-agent--marks-dir)))
        (when (or (and (file-directory-p root) (file-expand-wildcards (concat root "*/host.sock")))
                  (and (file-directory-p marks) (romacs-agent--mark-files marks 1)))
          (run-at-time 0 nil (lambda () (require 'romacs-agent) (romacs-agent-restore-soon)))))))

  (add-hook 'after-init-hook #'romacs-agent--restore-at-startup)

  (defun romacs-agent--machines-at-startup ()
    "At GUI startup, take part with the other machines of
`romacs-agent-machines' when it names any (`romacs-agent-machines-start')."
    (when (and (not noninteractive) (bound-and-true-p romacs-agent-machines))
      (run-at-time 0 nil (lambda ()
                           (require 'romacs-agent-remote)
                           (romacs-agent-machines-start)))))

  (add-hook 'after-init-hook #'romacs-agent--machines-at-startup))

;;; Modes, plans and approvals

(defun romacs-agent--ensure-attached (id)
  "Attach session ID to its supervisor if available.
Return non-nil if there is an attachment connection after the attempt."
  (when-let* ((session (romacs-agent-loaded id)))
    (and (not (romacs-agent-cancelled session))
         (file-exists-p (romacs-agent-host-socket session))
         (processp (romacs-agent--attach session 0)))))

(defun romacs-agent--check-mode-relaunch (session mode)
  "Refuse a mode relaunch of SESSION to MODE while held, selecting, or busy."
  (when (or (romacs-agent--held-p session) (romacs-agent-pending-selection session))
    (user-error "Session %s is switching, rolling back, or renewing: switch mode after" (romacs-agent-title session)))
  (unless (romacs-agent--harness-free-p session)
    (user-error "Session %s is busy: switch to %s once this turn ends" (romacs-agent-title session) mode)))

(defun romacs-agent-set-mode (session mode)
  "Switch SESSION to harness permission MODE (one of `romacs-agent-modes').
Switching to \"plan\" delegates to `romacs-agent-set-plan' so the prior
mode is kept; any other mode leaves plan mode and asks the driver's
`:set-mode' to apply it live, relaunch the harness when required, or take
effect on the next turn."
  (let* ((modes (romacs-agent-modes session))
         (entry (and modes (assoc mode modes))))
    (when (and modes (not entry))
      (user-error "Mode %s is not offered by %s" mode (romacs-agent-harness session)))
    (if (equal mode "plan")
        (romacs-agent-set-plan session t)
      (let* ((options (romacs-agent-options session))
             (was-plan (plist-get options :plan))
             (now (romacs-agent-permission-mode session)))
        (unless (and (not was-plan) (equal mode now) (equal mode (plist-get options :mode)))
          (romacs-agent--check-note session)
          (let* ((setter (romacs-agent--harness-get session :set-mode))
                 (plan-fn (and was-plan (not setter) (romacs-agent--harness-get session :plan)))
                 (live (process-live-p (romacs-agent-connection session)))
                 (action (cond (setter (funcall setter session mode))
                               (plan-fn (funcall plan-fn session nil mode))))
                 (relaunch (and live (eq action 'restart))))
            (when relaunch (romacs-agent--check-mode-relaunch session mode))
            (romacs-agent--set-options
             session (append (list :mode mode) (romacs-agent--without options '(:plan :plan-from :mode))))
            (when (and live (hash-table-p action)) (romacs-agent--line session action))
            (let ((label (or (and entry (plist-get (cdr entry) :label)) mode)))
              (romacs-agent--note session (romacs-mcp--object "type" "mode" "mode" mode "label" label)))
            (when relaunch (romacs-agent--relaunch session))))))))

(defun romacs-agent-set-plan (session on)
  "Put SESSION in its harness's own plan mode when ON, else back in the
mode it had: what plan mode lets it do is the harness's to say.  A
harness running takes it now (its driver's :plan), else at its next
launch."
  (let* ((options (romacs-agent-options session))
         (now (romacs-agent-permission-mode session))
         ;; The mode to go back to: never plan itself, unknown till the
         ;; harness says (`mode' events fill it in).
         (from (or (plist-get options :plan-from) (and now (not (equal now "plan")) now)
                   (plist-get options :mode))))
    (unless (eq (and (plist-get options :plan) t) (and on t))
      ;; Its note able to go first: never the option changed and its note lost.
      (romacs-agent--check-note session)
      (romacs-agent--set-options
       session (append (and on (list :plan t)) (and on from (list :plan-from from))
                       (romacs-agent--without options '(:plan :plan-from))))
      (when-let* ((line (romacs-agent--harness-get session :plan))
                  ((process-live-p (romacs-agent-connection session)))
                  (object (funcall line session on from)))
        (romacs-agent--line session object))
      (romacs-agent--note session (romacs-mcp--object "type" "plan" "on" (if on t :false))))))

(defun romacs-agent-proceed (id seq)
  "Proceed with the plan session ID offers, its event's SEQ: it leaves
plan mode (`romacs-agent-set-plan'), and its next message carries the
plan out.  Refused unless SEQ is the plan it offers
\(`romacs-agent-plan-offered'): asked first of its row while it is not
loaded, so a stale SEQ loads nothing, then of its loaded record once
every record of it is folded in (`romacs-agent--read-through-p'): an offer
its row or kept state still names may since be replaced, proceeded with
or taken back."
  (cl-flet ((offered (session)
              (unless (and seq session (eql seq (romacs-agent-plan-offered session)))
                (user-error "That plan is no longer offered"))
              session))
    (offered (romacs-agent-get id t))
    (let ((session (romacs-agent-get id)))
      (unless (and session (romacs-agent--read-through-p session))
        (user-error "Its records are still being read: try again once it has caught up"))
      (romacs-agent-set-plan (offered session) nil))))

(defun romacs-agent--answer-unasked (session id)
  "Allow SESSION's request ID that no user is asked, under the `allow'
policy: only while it still waits.  Romacs denies nothing on its user's
behalf: what it does not allow waits on the user."
  (when (and (romacs-agent--live-p session) (gethash id (romacs-agent-approvals session))
             (not (romacs-agent--user-answers-p session id)))
    (condition-case err
        (romacs-agent-respond session id t nil 'policy)
      (error (message "Romacs could not answer %s: %s" id (error-message-string err))))))

(setq romacs-agent--auto-answer-function #'romacs-agent--answer-unasked)

;;; Session metadata and settlement

(defun romacs-agent-rename (id title)
  "Name session ID TITLE, its own name from now on, in its manifest and
its row too; its views follow."
  (let ((session (or (romacs-agent-get id) (user-error "No session %s" id))))
    (setf (romacs-agent-title session) title (romacs-agent-title-auto session) nil)
    ;; Those of a session not loaded read its row: drawn again once it says it.
    (romacs-agent--update-manifest session #'romacs-agent-ui--batch)
    (romacs-agent--changed session)
    (romacs-agent-ui--batch)))

(defun romacs-agent-settle (session &optional undo)
  "Settle SESSION until explicitly brought back, or bring it back with UNDO.
Settled, it no longer goes on from a usage limit: that message goes."
  (romacs-agent--keep-settlement session undo)
  (unless undo
    (dolist (item (cl-remove romacs-agent--limit-continue (romacs-agent-queue session)
                             :key #'romacs-agent-item-own :test-not #'equal))
      (romacs-agent--dequeue session item)))
  (when (and (not undo) (not (eq (plist-get (romacs-agent-pending-selection session) :state) 'resuming)))
    (romacs-agent--cancel-select session)
    (setf (romacs-agent-pending-selection session) nil))
  ;; Its views follow, as they follow its events.
  (romacs-agent--raise session (list :type 'settled)))

(defun romacs-agent-settle-recorded (id &optional undo)
  "Settle the thread ID without loading it, or bring it back with UNDO.
What is asked is done, whatever the thread says now: a view passes what
the user saw, never a toggle of state that may be a moment ahead of its
draw.  Return nil when the thread is gone."
  (let* ((live (gethash id romacs-agent--sessions))
         (session (or live (romacs-agent-index-session id))))
    (when (and session (or live (file-readable-p (expand-file-name "manifest.json" (romacs-agent-dir session)))))
      (if live (romacs-agent-settle live undo)
        (romacs-agent--keep-settlement session undo)
        (unless undo (remhash id romacs-agent--quiet))
        (romacs-agent--raise session (list :type 'settled))
        (when (and undo (not (gethash id romacs-agent--sessions)))
          (romacs-agent--unloaded-p (romacs-agent-dir session))))
      t)))

;;; Lifecycle

(defun romacs-agent--project-default ()
  "The directory a new session works in by default: the current
project's root, else `default-directory'.  The harness's own
configuration directory comes from its instance, never from here."
  (let ((project (project-current nil)))
    (if project (project-root project) default-directory)))

(defun romacs-agent--start-arguments (directory)
  "`romacs-agent-start''s arguments, asked for, DIRECTORY offered.
A chat opens with no initial prompt."
  (let* ((cwd (read-directory-name "Project directory: " directory))
         (selection (romacs-agent--read-selection current-prefix-arg (equal current-prefix-arg '(16)))))
    (list cwd nil nil (car selection) (cdr selection))))

(defun romacs-agent--start-instance (provider)
  "The instance a session started under PROVIDER runs on: PROVIDER an
instance's name, or a harness (a symbol) whose pool picks one
\(`romacs-agent-pool-pick'); nil, `romacs-agent-default-provider', else the
first enabled instance's harness's pool.  A `user-error' says why none can
start there: unknown, disabled, or its configuration directory missing."
  (let* ((name (or provider (romacs-agent--default-provider-name)
                   (plist-get (romacs-agent--configured (romacs-agent--default-provider)) :harness)))
         (pool (and (symbolp name) name))
         (instance (or (and pool (romacs-agent-pool-pick pool))
                       (and pool (romacs-agent-pool pool)
                            (user-error "Every %s account's sign-in is refused: sign in again" pool))
                       (romacs-agent--configured name)
                       (user-error "No agent provider %s; configured: %s" name
                                   (mapconcat #'identity (cl-loop for i in (romacs-agent-instances)
                                                                  when (plist-get i :enabled) collect (plist-get i :name))
                                              ", ")))))
    (unless (plist-get instance :enabled)
      (user-error "Agent provider %s is disabled" (plist-get instance :name)))
    ;; The directory as configured: the harness's default too, when named.
    (romacs-agent--check-config-dir (plist-get instance :name) (plist-get instance :config-dir))
    (romacs-agent--check-companions)
    instance))

;;;###autoload
(defun romacs-agent-start (cwd &optional prompt title provider options known)
  "Start a session working in the project directory CWD under instance
PROVIDER (a name in `romacs-agent-providers', by default
`romacs-agent-default-provider'), sending PROMPT when given.  OPTIONS is a plist: :model and :effort for
the harness, :role, :parent (the delegating session's id) and :request
\(its client request id) for the record, :id its id when it is made
before it.  KNOWN, when given, is called
with the session before its harness starts.  Return the session.
Interactively, open the chat without sending an initial prompt."
  (interactive (romacs-agent--start-arguments (romacs-agent--project-default)))
  (let* ((instance (romacs-agent--start-instance provider))
         ;; A T3 id names its instance.
         (name (plist-get instance :name))
         (session (progn
                    (romacs-agent--create
                     :id (or (plist-get options :id) (romacs-agent--uuid)) :harness (plist-get instance :harness) :provider name
                     :options (romacs-agent--instance-options instance (cl-loop for (key value) on options by #'cddr
                                                                                unless (eq key :id) append (list key value)))
                     :config-dir (romacs-agent--config-dir instance) :cwd (expand-file-name cwd)
                     ;; The project's name until the first prompt names it.
                     :title (or title (file-name-nondirectory (directory-file-name (expand-file-name cwd))))
                     :title-auto (null title)))))
    (when known (funcall known session))
    (let ((prompt (and prompt (not (string-empty-p prompt)) prompt)))
      (if (romacs-agent--per-turn-p session)
          ;; No harness runs until a prompt starts a turn.
          (progn (setf (romacs-agent-state session) 'idle)
                 (romacs-agent--changed session)
                 (romacs-agent--manifest session nil)
                 (when prompt (romacs-agent-send session prompt)))
        (romacs-agent--launch-attempt
         session
         (lambda ()
           (romacs-agent--launch session (romacs-agent--argv session nil))
           (romacs-agent--attach session romacs-agent--launch-tries)
           ;; Its first prompt goes once its harness is ready.
           (when prompt (romacs-agent-send session prompt))))))
    (when (called-interactively-p 'any) (romacs-agent-show session))
    session))

(defun romacs-agent--create (&rest fields)
  "A new session of FIELDS (`romacs-agent--make''s, :id among them),
known, with its private directory."
  (let* ((id (plist-get fields :id))
         (session (apply #'romacs-agent--make
                         :dir (expand-file-name id (romacs-agent--state-root))
                         :host-socket (romacs-agent--host-socket id)
                         fields)))
    (make-directory (romacs-agent-dir session) t)
    (set-file-modes (romacs-agent-dir session) #o700)
    (puthash id session romacs-agent--sessions)
    (romacs-agent--index session)
    session))

(defun romacs-agent--conversation (harness config-dir thread)
  "The session going on with HARNESS's conversation THREAD in CONFIG-DIR,
known or recorded (and loaded then), or nil.  Sessions are named by the
conversation's identity: one directory per conversation, so every server
finds the one that goes on with it.  Sessions imported before took
THREAD itself as their id."
  (let ((legacy (expand-file-name thread (romacs-agent--state-root))))
    (or (romacs-agent--native-session harness config-dir thread)
        ;; Loaded by the name its conversation's identity gave it: still that
        ;; conversation, unless it moved to another instance since.
        (and (romacs-agent--load (expand-file-name (romacs-agent--import-id harness config-dir thread)
                                                   (romacs-agent--state-root)))
             (romacs-agent--native-session harness config-dir thread))
        (and (file-directory-p legacy) (romacs-agent--load legacy)
             (romacs-agent--native-session harness config-dir thread)))))

(defun romacs-agent--import-create (id harness thread transcript cwd title provider config-dir options)
  "Create and launch a newly imported session ID, cleaning up on early failure."
  (make-directory (romacs-agent--state-root) t)
  (let ((dir (expand-file-name id (romacs-agent--state-root))) (session nil))
    ;; Made once: a second server importing it meanwhile is told so.
    (condition-case nil (make-directory dir)
      (file-already-exists (user-error "Another Romacs is resuming this conversation: try again")))
    (unwind-protect
        (progn
          (setq session (romacs-agent--create
                         :id id :harness harness :provider provider :config-dir config-dir :cwd cwd :title title
                         :harness-session thread :options options
                         :imported (list :path transcript :size (file-attribute-size (file-attributes transcript)))))
          (if (romacs-agent--per-turn-p session)
              (romacs-agent--manifest session nil)
            (let ((argv (romacs-agent--argv session t)))
              ;; Its supervisor's from here.
              (setq dir nil)
              (romacs-agent--launch-attempt
               session (lambda ()
                         (romacs-agent--launch session argv)
                         (romacs-agent--attach session romacs-agent--launch-tries)))))
          (setq dir nil)
          (when (romacs-agent--per-turn-p session)
            (setf (romacs-agent-state session) 'idle)
            (romacs-agent--changed session))
          session)
      ;; Failed before: no session, no request naming it, and no directory claiming one.
      (when dir
        (remhash id romacs-agent--sessions)
        (when (plist-get options :request)
          (remhash (cons (plist-get options :parent) (plist-get options :request)) romacs-agent--requests))
        (delete-directory dir t)))))

(defun romacs-agent-import (harness thread transcript cwd title provider config-dir &optional options)
  "A session going on with HARNESS's own conversation THREAD, kept in its
TRANSCRIPT, in CWD, titled TITLE, under instance PROVIDER run with
CONFIG-DIR (nil: the harness's default), started with OPTIONS as
`romacs-agent-start' takes them (a delegated task's :parent, :wake and
:request among them).  A persistent harness resumes THREAD at once; a
per-turn one with its first message.  Romacs only reads TRANSCRIPT.  A
session already going on with THREAD is continued, OPTIONS unused.  An
import that fails before its supervisor starts leaves nothing behind:
its directory would otherwise tell every later import that another
Romacs is resuming THREAD.  Once started, the supervisor owns it."
  (unless (funcall (or (plist-get (romacs-agent--driver-of harness) :native-id-p) #'stringp) thread)
    (user-error "Not a conversation id: %s" thread))
  ;; Its transcript is what it goes on from: none, nothing is made.
  (unless (and (stringp transcript) (file-readable-p transcript))
    (user-error "No transcript of conversation %s to go on from: %s" thread (or transcript "none given")))
  (romacs-agent--check-config-dir provider config-dir)
  (romacs-agent--check-companions)
  (let ((id (romacs-agent--import-id harness config-dir thread))
        (existing (romacs-agent--conversation harness config-dir thread)))
    (if existing
        (romacs-agent--continue existing)
      (romacs-agent--import-create id harness thread transcript cwd title provider config-dir options))))

(defun romacs-agent-fork (session)
  "Start a session going on from SESSION's conversation as it stands, in
its directory, on its instance, model and effort, by its harness's own
fork: SESSION's harness and its transcript are not touched, and both go
on apart.  Its first record says what it was forked from, so its chat
shows SESSION's transcript to there.  Refused while SESSION's harness is
busy, or after it ended in the middle of a turn: half a turn is no state
to go on from.  A delegating session's fork has none of its tasks: they
go on reporting to SESSION.  A delegated task's fork works in its
directory, the task's worktree, but has no :worktree or :branch of its
own: the task's parent merges the task's.  Return the new session."
  (unless (romacs-agent--harness-get session :forks)
    (user-error "%s cannot fork a session" (romacs-agent--harness-get session :display)))
  (unless (romacs-agent--harness-free-p session)
    (user-error "Session %s is busy: fork it when it is idle" (romacs-agent-title session)))
  (when (romacs-agent-interrupted session)
    (user-error "Session %s ended in the middle of a turn: resume it, then fork it when it is idle"
                (romacs-agent-title session)))
  (unless (or (> (romacs-agent-turns session) 0) (romacs-agent-input-seq session) (romacs-agent-imported session))
    (user-error (if (plist-get (romacs-agent-options session) :fork)
                    "Session %s is a fork with nothing of its own yet: send it a message first"
                  "Session %s has no conversation to fork yet")
                (romacs-agent-title session)))
  (let ((instance (romacs-agent--configured (romacs-agent-provider session))))
    ;; The harness finds the conversation in the directory it was kept in.
    (unless (and instance (equal (romacs-agent--config-dir instance) (romacs-agent-config-dir session)))
      (user-error "Session %s's instance %s no longer keeps its conversations where it did"
                  (romacs-agent-title session) (romacs-agent-provider session))))
  (romacs-agent-start (romacs-agent-cwd session) nil
                      (format "%s (fork)" (string-remove-suffix " (fork)" (romacs-agent-title session)))
                      (romacs-agent-provider session)
                      (append (romacs-agent--wanted session) (list :fork (romacs-agent--native-id session)))
                      ;; Journaled before its supervisor's first record, which follows on from it.
                      (lambda (fork) (romacs-agent--note fork (romacs-agent--fork-note session 0)))))

(defun romacs-agent-send (session text &optional delivered valid images messages user)
  "Send TEXT to SESSION's harness as the user's next message, then call
DELIVERED, when given: at once when it may go (`romacs-agent--may-write-p'),
into the turn under way when its harness takes that, else once it may.
VALID, when given, is asked as it goes: nil drops it.  IMAGES are the
files the user attached to it.  MESSAGES: it comes from other sessions
\(`romacs-agent--input').  USER: its user wrote it, theirs to change
while it waits.  `user-error' when its harness ended: resume it."
  (romacs-agent--admit session (romacs-agent-item text :images images :messages messages
                                                  :delivered delivered :valid valid :user user)))

(defun romacs-agent-interrupt (session)
  "Interrupt SESSION's turn; queued messages stay.  A per-turn harness's
run ends (its supervisor journals the exit): the next message continues
its thread."
  (let ((how (funcall (romacs-agent--harness-get session :interrupt) session)))
    (pcase how
      ;; The harness alone: the supervisor goes on to journal its exit.
      ('signal (when-let* (((process-live-p (romacs-agent-connection session)))
                           (pid (romacs-agent-harness-pid session)))
                 (signal-process pid 'TERM)))
      ('nil (user-error "Session %s has no turn to interrupt yet" (romacs-agent-title session)))
      (_ (romacs-agent--line session how)))))

(defun romacs-agent-respond (session request-id allow &optional message by)
  "Answer SESSION's approval REQUEST-ID: ALLOW, as a driver's :respond
takes it, allows (t, or a plist of :answers or :always), else it is denied
with MESSAGE.  BY is who answered: `user' or `policy' (this editor's), or
an actor, a plist of :kind (`user' or `policy'), :login and :client.  A
note says so in SESSION's records first, so every view shows who decided
\(doc/agent-protocol.org, Attribution).  A request is
answered once in its run, by whoever answers first: an editor's user,
its policy, or another machine's through its service."
  (unless (gethash request-id (romacs-agent-approvals session)) (user-error "No such approval request"))
  (when (member request-id (plist-get (romacs-agent-driver-state session) :answered))
    (user-error "That request is answered"))
  (let ((plan (when-let* ((plan-p (romacs-agent--harness-get session :presented-plan-p)))
                (funcall plan-p session request-id))))
    ;; Claimed before anything is written, which may wait on the host:
    ;; let go of only should its answer not be written.
    (setf (romacs-agent-driver-state session)
          (plist-put (romacs-agent-driver-state session) :answered
                     (cons request-id (plist-get (romacs-agent-driver-state session) :answered))))
    (condition-case err
        (romacs-agent--answer session request-id (if (and plan allow) t allow) message by)
      ((error quit)
       (setf (romacs-agent-driver-state session)
             (plist-put (romacs-agent-driver-state session) :answered
                        (delete request-id (plist-get (romacs-agent-driver-state session) :answered))))
       (signal (car err) (cdr err))))
    ;; Written: whatever follows, it stays answered.  Its presented plan
    ;; allowed: the harness back in the mode it had before plan mode, as
    ;; its own client does.
    (when (and plan allow) (romacs-agent-set-plan session nil))))

(defun romacs-agent--answer (session request-id allow message by)
  "Write SESSION's answer ALLOW (MESSAGE) to REQUEST-ID, BY's note first.
A presented plan is allowed once: its ALLOW is t, no rule for the session."
  (let ((line (funcall (romacs-agent--harness-get session :respond) session request-id allow message)))
    (when-let* ((actor (romacs-agent--actor by)))
      (let ((note (romacs-mcp--object
                   "type" "answer" "request" request-id "by" (symbol-name (plist-get actor :kind))
                   "login" (or (plist-get actor :login) :null) "client" (or (plist-get actor :client) :null)
                   "decision" (if allow "allow" "deny")
                   "scope" (if (and (consp allow) (plist-get allow :always)) "session" "once")
                   "reason" (or message :null)
                   "answers" (let ((object (romacs-mcp--object)))
                               (pcase-dolist (`(,question . ,answer) (and (consp allow) (plist-get allow :answers)))
                                 (puthash question answer object))
                               object))))
        (romacs-agent--note session note)
        (when-let* ((turn-uuid (gethash session romacs-agent--turn-uuids)))
          (let ((copy (copy-hash-table note)))
            (puthash "turnUuid" turn-uuid copy)
            (romacs-agent--romacs-log session copy)))))
    (romacs-agent--line session line)))

(defun romacs-agent-stop (session &optional reaped)
  "End SESSION: its unit stops, ending the harness and everything it started.
It reads ended, not detached: its supervisor, stopped too, journals no end.
REAPED: its task is done and it only sleeps (`romacs-agent-reaped-p'); it
reads idle, and its next message resumes it."
  (unless reaped (romacs-agent-watch-stop session))
  (romacs-agent--set-stopped session (if reaped 'reaped t))
  (prog1 (romacs-agent--stop-harness session)
    (unless (or reaped (process-live-p (romacs-agent-connection session))
                (eq (romacs-agent-state session) 'starting))
      (setf (romacs-agent-state session) 'ended)
      (romacs-agent--raise session (list :type 'status :text "stopped")))))

;;; One question

(defvar romacs-agent--asks (make-hash-table :test #'equal)
  "A one-shot session's id to its `romacs-agent-ask' handler.")

(defun romacs-agent-ask (prompt resolve reject &rest options)
  "Ask PROMPT of a one-shot session; call RESOLVE with its reply, or
REJECT with why it has none, once.  OPTIONS: :provider (an instance of
`romacs-agent-providers'), :model and :effort (the instance's and the
harness's own defaults when absent), :cwd (default a private empty
directory, removed after) and :title.  The session stops once its first
turn ends.  Return a function that cancels: it stops the session, and
neither callback runs after it."
  (let* ((own (not (plist-get options :cwd)))
         (cwd (or (plist-get options :cwd) (make-temp-file "romacs-agent-ask-" t)))
         (session nil) (settled nil))
    (cl-flet ((settle (function value)
                (unless settled
                  (setq settled t)
                  (when session
                    (remhash (romacs-agent-id session) romacs-agent--asks)
                    (ignore-errors (romacs-agent-stop session)))
                  (when own (ignore-errors (delete-directory cwd t)))
                  (when function (funcall function value)))))
      (let ((handler (lambda (event)
                       (pcase (plist-get event :type)
                         ('done (if (or (plist-get event :error) (not (stringp (plist-get event :text))))
                                    (settle reject (or (plist-get event :text) "the harness answered nothing"))
                                  (settle resolve (plist-get event :text))))
                         ('exit (settle reject (format "the harness exited (%s) before answering"
                                                       (plist-get event :status))))))))
        (condition-case err
            (romacs-agent-start cwd prompt (or (plist-get options :title) "ask") (plist-get options :provider)
                                (list :model (plist-get options :model) :effort (plist-get options :effort)
                                      :role "ask")
                                ;; Known before it launches: a fast run's end is not missed.
                                (lambda (new)
                                  (setq session new)
                                  (puthash (romacs-agent-id new) handler romacs-agent--asks)))
          (error (settle nil nil) (signal (car err) (cdr err)))))
      (lambda () (settle nil nil)))))

(defun romacs-agent--ask-event (session event)
  "Forward EVENT to SESSION's one-shot `romacs-agent-ask' handler, if any."
  (when-let* ((handler (gethash (romacs-agent-id session) romacs-agent--asks)))
    (funcall handler event)))

(add-hook 'romacs-agent-event-functions #'romacs-agent--ask-event)

(romacs-mcp-register-method
 "romacs/hello"
 (lambda (peer params)
   (let ((id (gethash "session" params)))
     (process-put peer 'romacs-agent-session id)
     ;; Its incarnation: a resumed harness's relay numbers its calls anew.
     (process-put peer 'romacs-agent-relay (gethash "relay" params))
     (when-let* ((session (romacs-agent-get id)))
       (romacs-mcp-own-peer peer)
       ;; A session another process is attached to: its relay belongs
       ;; there, through its route, and retries until the route leads there.
       (unless (process-live-p (romacs-agent-connection session))
         (when (romacs-agent--ensure-attached id)
           (run-at-time 0 nil (lambda () (when (memq peer romacs-mcp--peers) (romacs-mcp--close peer))))))))
   (romacs-mcp--object)))

(provide 'romacs-agent)

(require 'romacs-agent-queue)
(require 'romacs-agent-pools)
(require 'romacs-agent-kept)
(require 'romacs-agent-fold)
;; The harnesses Romacs runs.
(require 'romacs-agent-claude)
(require 'romacs-agent-codex)
(require 'romacs-agent-agy)
(require 'romacs-agent-ui)
(require 'romacs-agent-tools)
(require 'romacs-agent-limits-view)
(require 'romacs-agent-watch)
(require 'romacs-agent-store)
(require 'romacs-agent-events)
;;; romacs-agent.el ends here

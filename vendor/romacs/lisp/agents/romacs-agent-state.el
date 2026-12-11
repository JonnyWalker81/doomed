;;; romacs-agent-state.el --- Session event folding, state transitions and replay -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Session state machine and replay engine for `romacs-agent':
;; - Held-observer release (`romacs-agent--release', `romacs-agent--changed').
;; - Session lookup (`romacs-agent-get', `romacs-agent-requested'), options,
;;   seen/settled markers, and activity summary (`romacs-agent-doing').
;; - Applying public events and journal records (`romacs-agent--raise',
;;   `romacs-agent--record') plus replay (`romacs-agent-events').

;;; Code:
(require 'cl-lib)
(require 'json)
(require 'romacs-mcp)
(require 'romacs-agent-core)
(require 'romacs-agent-drivers)
(require 'romacs-agent-providers)
(require 'romacs-agent-transport)
(require 'romacs-agent-journal)
(require 'romacs-agent-relay)

(declare-function romacs-agent--dispatch-soon "romacs-agent-queue" (session))
(declare-function romacs-agent--journal-end "romacs-agent-kept" (session))
(declare-function romacs-agent--note-room "romacs-agent-pools" (session event))
(declare-function romacs-agent--time-of-text "romacs-agent-pools" (text))
(declare-function romacs-agent-events-note-seq "romacs-agent-events" (session type end))
(declare-function romacs-agent-events-p "romacs-agent-events" (session))
(declare-function romacs-agent-events-seam "romacs-agent-events" (session))
(declare-function romacs-agent-index-session "romacs-agent-index" (id))
(declare-function romacs-agent-load-session "romacs-agent-fold" (id))
(declare-function romacs-agent-mark "romacs-agent-fold" (id kind on))
(declare-function romacs-agent-room-of "romacs-agent-pools" (provider))
(declare-function romacs-agent-sign-in-holds "romacs-agent-pools" (instance stamp))
(declare-function romacs-agent-sign-in-refuse "romacs-agent-pools" (instance stamp reason))
(declare-function romacs-agent-summary--retime "romacs-agent-summary" (session))

;;; Upper-layer dispatch seams

(defvar romacs-agent--record-before-function nil
  "Function called with (SESSION RECORD) before folding RECORD in
`romacs-agent--record'.")

(defvar romacs-agent--after-record-function nil
  "Function called with (SESSION) after a caught-up journal record is folded.")

(defvar romacs-agent--selection-ack-function nil
  "Function called with (SESSION REQUEST-ID OK) on a `selection-ack' record event.")

(defvar romacs-agent--settle-function nil
  "Function called with (SESSION) at points where a waiting selection may apply.")

(defvar romacs-agent--auto-answer-function nil
  "Function called with (SESSION REQUEST-ID) to answer an unasked approval.")

(defvar romacs-agent--forget-ask-function nil
  "Function called with (SESSION REQUEST-ID) to forget a parent approval notice.")

;;; Held-observer release and change notifications

(defun romacs-agent--release-later ()
  "Set the hold's release timer (`romacs-agent--held'), unless it has one,
due or running (`romacs-agent--releasing'): one a hold, however many
admissions end in it.  One dropped unfired, as with `timer-list' bound
around it, is set again."
  (let ((timer (nth 3 romacs-agent--held)))
    (unless (and timer (or (eq romacs-agent--releasing romacs-agent--held) (memq timer timer-list)))
      (setf (nth 3 romacs-agent--held) (run-at-time 0 nil #'romacs-agent--release)))))

(defun romacs-agent--hand-out (held)
  "Call each callback HELD answers with its answer, oldest first, and
those answered meanwhile after them, each one's error or quit said, not
passed on.  Should a callback leave by a throw, the answers after it
stay held, before those that came meanwhile."
  (while (nth 2 held)
    (let ((answers (reverse (nth 2 held))))
      (setf (nth 2 held) nil)
      (unwind-protect
          (while answers
            (let ((each (pop answers)))
              (romacs-agent--call-guarded "an answer" (car each) (cdr each))))
        (setf (nth 2 held) (nconc (nth 2 held) (nreverse answers)))))))

(defun romacs-agent--release ()
  "Let the hold go (`romacs-agent--held'), from its one timer, unless an
admission is under way (the outermost one's end sets it again).  First
every answer, in the order its admission ended, so an outer draft whose
line admits inner ones is answered after them (`romacs-agent--hand-out'):
a callback's throw, error or quit touches its own answer alone, and
should one leave by a throw, a timer goes on with the rest.  The hold
keeps its timer meanwhile, so what the callbacks set off waits behind
it.  After the last answer, the observers' calls are made, and each
session told it changed, in order (`romacs-agent--run-held')."
  (when-let* ((held romacs-agent--held))
    (let ((romacs-agent--releasing held) (done nil))
      (unwind-protect
          (when (zerop romacs-agent--admitting)
            (romacs-agent--hand-out held)
            (setq romacs-agent--held nil done t)
            (romacs-agent--run-held
             (append (reverse (nth 1 held))
                     (mapcar (lambda (session) (lambda () (romacs-agent--changed session))) (reverse (nth 0 held))))))
        (unless done
          (let ((inhibit-quit t))
            (setf (nth 3 held) nil)
            (when (zerop romacs-agent--admitting) (romacs-agent--release-later))))))))

(defun romacs-agent--changed (session)
  "Tell SESSION's views its state changed where no harness event says so
\(a turn launched, a selection armed or in effect, its options set, its
connection gone, its last turn seen): a `changed' event, as settling is
a `settled' one, so every view follows one stream of events.  Whatever
writes a field a view shows outside `romacs-agent--raise' calls this
after the write.  While drafts are admitted and answered, it is said
once, after their answers (`romacs-agent--held'); its summary is stale
at once."
  (romacs-agent--summary-stale (romacs-agent-id session))
  (if romacs-agent--held
      (cl-pushnew session (car romacs-agent--held))
    (romacs-agent--raise session (list :type 'changed))))

;;; Session lookup, options and state queries

(defun romacs-agent-get (id &optional row-only)
  "The session ID names, loaded from its record the first time it is asked
for when this process does not have it loaded yet (one a start left a row,
or has not reached): every caller that names a session by its id gets it.
With ROW-ONLY, read the store's row for an unloaded session without
loading its records or attaching.  Nil when none is recorded."
  (or (gethash id romacs-agent--sessions)
      (if row-only (romacs-agent-index-session id) (romacs-agent-load-session id))))

(defun romacs-agent--reparent (session parent wake)
  "Make session id PARENT SESSION's parent, its ends waking it by WAKE:
in its options, its manifest (what a restart and the rows read) and the
lookup tables.  The client request id it was started by was its old
parent's, and goes."
  (romacs-agent--unindex session)
  (romacs-agent--set-options
   session (append (list :parent parent :wake wake)
                   (romacs-agent--without (romacs-agent-options session) '(:parent :wake :request))))
  (romacs-agent--index session))

(defun romacs-agent-requested (parent request)
  "The session PARENT started with client request id REQUEST, or nil;
loaded if a start left it a row."
  (when-let* ((id (or (gethash (cons parent request) romacs-agent--requests)
                      (run-hook-with-args-until-success 'romacs-agent-requested-functions parent request))))
    (romacs-agent-get id)))

(defun romacs-agent--set-options (session options)
  "Make OPTIONS SESSION's, in its manifest too.  Out of plan mode, it
offers no plan to proceed with."
  (setf (romacs-agent-options session) options)
  (unless (plist-get options :plan) (setf (romacs-agent-plan-offer session) nil))
  (romacs-agent--manifest-put session "options" (romacs-agent--options-object options))
  (romacs-agent--changed session))

(defun romacs-agent--mode-seen (session mode)
  "SESSION's harness says it is in permission MODE.  Live only (on a
replay the options are already the last word): gone into plan mode of
its own, the session is in plan mode; in plan mode, the mode to go back
to is first known."
  (let ((before (romacs-agent-permission-mode session)) (options (romacs-agent-options session)))
    (setf (romacs-agent-permission-mode session) mode)
    (when (romacs-agent--live-p session)
      (cond ((and (equal mode "plan") (not (plist-get options :plan)))
             (romacs-agent--set-options
              session (append (list :plan t) (and before (not (equal before "plan")) (list :plan-from before)) options)))
            ((and (plist-get options :plan) (not (plist-get options :plan-from)) mode (not (equal mode "plan")))
             (romacs-agent--set-options session (append (list :plan-from mode) options)))))))

(defun romacs-agent-doing (session)
  "What SESSION does now, from its own facts: `waiting' while it says so
or a live request of it is its user's to answer
\(`romacs-agent--user-answers-p'), `working' while it starts or runs a
turn (unless parked waiting on background workers), `failed' when idle
after a turn that failed (until the next), else `idle'.  A chat's
separator says it (`romacs-agent-log--doing')."
  (let ((state (romacs-agent-state session)))
    (cond ((or (eq state 'waiting-approval)
               (cl-loop for id being the hash-keys of (romacs-agent-approvals session)
                        thereis (romacs-agent--user-answers-p session id)))
           'waiting)
          ((and (memq state '(starting running)) (not (romacs-agent--background-waiting-p session))) 'working)
          ((and (eq state 'idle) (romacs-agent-failed session)) 'failed)
          (t 'idle))))

(defun romacs-agent--allow-tool-calls (session)
  "Answer every request SESSION's harness waits on that no user is asked
\(`romacs-agent--auto-answer-function'), when its records are the live
ones: what came while no editor was attached, or an answer lost with its
connection, is answered on catching up."
  (when (and romacs-agent--auto-answer-function (romacs-agent--live-p session))
    (dolist (id (hash-table-keys (romacs-agent-approvals session)))
      (funcall romacs-agent--auto-answer-function session id))))

;;; Event application

(defun romacs-agent--apply-input-event (session event)
  "Apply input EVENT to SESSION before telling its observers."
  (let* ((state (romacs-agent-driver-state session))
         (transition (romacs-agent--input-transition event (romacs-agent-input-seq session)
                                                    (romacs-agent-done-seq session) state
                                                    (romacs-agent--idle-compact-prompt session)
                                                    (romacs-agent-answering session)))
         (compacting (plist-get transition :compact-turn))
         (own (plist-get event :own)))
    (unless (eq compacting :absent)
      (setf (romacs-agent-driver-state session) (plist-put state :compact-turn compacting)))
    (when-let* ((messages (plist-get event :messages)))
      (romacs-agent--received session messages))
    (when (plist-get transition :begins)
      (setf (romacs-agent-answering session) (plist-get transition :answering)
            (romacs-agent-own-turn session) own))
    (setf (romacs-agent-state session) 'running
          (romacs-agent-activity session) nil
          (romacs-agent-turn-start session) (plist-get event :time)
          (romacs-agent-input-seq session) (plist-get transition :seq))
    (unless own
      (setf (romacs-agent-brief session) nil (romacs-agent-plan-offer session) nil)
      (when (eq (romacs-agent-title-auto session) t)
        (romacs-agent--title-from session (plist-get event :text))))))

(defun romacs-agent--apply-completed-turn (session completed)
  "Apply COMPLETED to SESSION and keep its outcome for its parent."
  (let ((seq (plist-get completed :seq)))
    (romacs-agent--set-asks session nil)
    (romacs-agent--set-questions session nil)
    (setf (romacs-agent-state session) 'idle
          (romacs-agent-activity session) nil
          (romacs-agent-reply session) (plist-get completed :reply)
          (romacs-agent-failed session) (plist-get completed :failed)
          (romacs-agent-limited session) (plist-get completed :limited)
          (romacs-agent-turns session) (plist-get completed :turns)
          (romacs-agent-done-seq session) seq
          (romacs-agent-completed-seq session) seq
          (romacs-agent-interrupted session) nil
          (romacs-agent-context-window session) (plist-get completed :context-window)
          (romacs-agent-cost session) (plist-get completed :cost))
    (romacs-agent--note-end session)))

(defun romacs-agent--complete-turn (session event)
  "Finish SESSION's turn from EVENT, then schedule any waiting work."
  (let* ((provider (romacs-agent-provider session))
         (room (and (plist-get event :limit) (not (romacs-agent--replay-copy-p session))
                    (romacs-agent-room-of provider)))
         (before (list :turns (romacs-agent-turns session) :provider provider
                       :model (romacs-agent-model session)
                       :context-window (romacs-agent-context-window session)
                       :cost (romacs-agent-cost session) :limited (romacs-agent-limited session)
                       :attempt-provider (romacs-agent--attempt-provider session))))
    (romacs-agent--apply-completed-turn session (romacs-agent--completed-turn before event room))
    ;; Seen live only: a replay's, a copy's or a worker's fold says nothing now.
    (when (romacs-agent--live-p session)
      (romacs-agent--sign-in-seen session event)))
  ;; In a persistent harness the selection applies before the queued message.
  (when (and romacs-agent--settle-function
             (or (romacs-agent-queue session) (romacs-agent-pending-selection session))
             (not (romacs-agent--per-turn-p session))
             (process-live-p (romacs-agent-connection session)))
    (run-at-time 0 nil romacs-agent--settle-function session)))

(defun romacs-agent--sign-in-seen (session event)
  "A live turn end (EVENT) says whether the instance SESSION's run was
launched on (`romacs-agent--attempt-provider') takes the login it was
launched with (`romacs-agent--attempt-stamp'; an unknown one says
nothing): refused, it is kept so (`romacs-agent-sign-in-refuse'); gone
through, a refusal of that login is kept no more
\(`romacs-agent-sign-in-holds')."
  (let ((provider (romacs-agent--attempt-provider session)) (stamp (romacs-agent--attempt-stamp session)))
    (when stamp
      (cond ((eq (plist-get event :failure) 'authentication)
             (romacs-agent-sign-in-refuse provider stamp (or (plist-get event :reason) (plist-get event :text))))
            ((not (plist-get event :error))
             (romacs-agent-sign-in-holds provider stamp))))))

(defun romacs-agent--apply-session-event (session event)
  "Apply the harness identity and permission mode in EVENT to SESSION."
  (let ((native (plist-get event :harness-session))
        (before (romacs-agent-harness-session session)))
    (setf (romacs-agent-model session) (or (plist-get event :model) (romacs-agent-model session))
          (romacs-agent-harness-session session) native
          (romacs-agent-state session) 'running)
    (when (and native (not (equal native before)))
      ;; Replayed, its segments are kept now and its manifest once caught up.
      (if (romacs-agent--manifest-later session)
          (romacs-agent--note-segment session native)
        (romacs-agent--keep-harness-session session))))
  (when-let* ((mode (plist-get event :permission-mode)))
    (romacs-agent--mode-seen session mode)))

(defun romacs-agent--keep-harness-session (session)
  "Write SESSION's harness conversation and segments to its manifest; a
failed write is said, not signalled.  Non-nil unless it failed."
  (condition-case err
      (progn (when-let* ((native (romacs-agent-harness-session session)))
               (romacs-agent--put-harness-session session native))
             t)
    (file-error (message "Could not keep the harness session for %s: %s"
                         (romacs-agent-id session) (error-message-string err))
                nil)))

(defvar romacs-agent--manifest-owed (make-hash-table :test #'eq :weakness 'key)
  "The sessions whose replay put off a manifest write
\(`romacs-agent--manifest-later').")

(defun romacs-agent--manifest-later (session)
  "Whether SESSION replays (`romacs-agent--replaying-p'): its manifest is
then written once, as it is when its replay ends
\(`romacs-agent--manifest-caught-up'), not a record at a time."
  (when (romacs-agent--replaying-p session)
    (puthash session t romacs-agent--manifest-owed)))

(defun romacs-agent--manifest-caught-up (session)
  "Write what SESSION's replay put off of its manifest, its harness
conversation, segments and title as the replay left them; each field
only when it changed (`romacs-agent--manifest-put').  A failed write is
said, and owed still: written at its next catching up."
  (when (gethash session romacs-agent--manifest-owed)
    (let ((kept (romacs-agent--keep-harness-session session))
          (titled (condition-case err (progn (romacs-agent--update-manifest session) t)
                    (file-error (message "Could not update the manifest for %s: %s"
                                         (romacs-agent-id session) (error-message-string err))
                                nil))))
      (when (and kept titled) (remhash session romacs-agent--manifest-owed)))))

(add-hook 'romacs-agent-caught-up-functions #'romacs-agent--manifest-caught-up)
(add-hook 'romacs-agent-replay-aborted-functions #'romacs-agent--manifest-caught-up)

(defun romacs-agent--apply-selection-event (session event)
  "Apply the selection in EVENT to SESSION: another account leaves its limit."
  (let* ((before (plist-get event :from))
         (after (plist-get event :to))
         (model (plist-get after :model)))
    (unless (equal model (plist-get before :model))
      (setf (romacs-agent-context-window session) nil))
    (unless (equal (plist-get after :provider) (plist-get before :provider))
      (setf (romacs-agent-limited session) nil))
    (when model (setf (romacs-agent-model session) model))))

(defun romacs-agent--run-attempt (_session event)
  "What the run EVENT starts knows of its attempt's sign-in: its note's
instance and credentials stamp (`romacs-agent--run-note'), else nothing."
  (when-let* ((credentials (plist-get event :credentials))
              ((stringp credentials))
              (time (romacs-agent--time-of-text (plist-get event :stamp))))
    (list :credentials-stamp (cons credentials time) :credentials-provider (plist-get event :provider))))

(defun romacs-agent--clear-approvals (session)
  "Forget and clear SESSION's pending approvals, asks and questions."
  (when romacs-agent--forget-ask-function
    (maphash (lambda (id _) (funcall romacs-agent--forget-ask-function session id))
             (romacs-agent-approvals session)))
  (clrhash (romacs-agent-approvals session))
  (romacs-agent--set-asks session nil)
  (romacs-agent--set-questions session nil))

(defun romacs-agent--apply-run-event (session event)
  "Start SESSION's run from EVENT on the currently defined driver: its
harness's, the one EVENT names when it does (`romacs-agent-switch-harness').
A new run starting while an earlier turn never finished means the prior
supervisor died without journaling an `exit' record (e.g. SIGKILL/OOM):
clear its stale approvals and mark the turn interrupted so resume ends it."
  (when (and (not (romacs-agent--per-turn-p session))
             (> (or (romacs-agent-input-seq session) 0) (romacs-agent-completed-seq session)))
    (romacs-agent--clear-approvals session)
    (setf (romacs-agent-interrupted session) t))
  (when-let* ((harness (plist-get event :harness))) (setf (romacs-agent-harness session) harness))
  (setf (romacs-agent-driver session) nil
        (romacs-agent-renewing session) nil
        (romacs-agent-driver-state session)
        (apply #'romacs-agent--driver-anew session :run (plist-get event :seq) (romacs-agent--run-attempt session event))
        (romacs-agent-permission-mode session) nil
        (romacs-agent-startup-pending session) nil))

(defun romacs-agent--apply-approval-event (session event)
  "Register what the user must answer in EVENT or arrange the policy reply."
  (let ((id (plist-get event :request-id)))
    (if (romacs-agent--auto-answer-p session event)
        (when (and romacs-agent--auto-answer-function (romacs-agent--live-p session))
          (run-at-time 0 nil romacs-agent--auto-answer-function session id))
      (romacs-agent--set-asks session (cons id (romacs-agent-asks session)))
      (when (plist-get event :questions)
        (romacs-agent--set-questions session (cons id (romacs-agent-questions session))))
      (setf (romacs-agent-state session) 'waiting-approval))))

(defun romacs-agent--apply-answered-event (session id)
  "Remove request ID from SESSION's pending user answers."
  (let ((remaining (remove id (romacs-agent-asks session))))
    (romacs-agent--set-asks session remaining)
    (romacs-agent--set-questions session (remove id (romacs-agent-questions session)))
    (setf (romacs-agent-state session) (if remaining 'waiting-approval 'running))))

(defun romacs-agent--apply-unstarted-event (session event)
  "Record the failure to launch SESSION from EVENT."
  (setf (romacs-agent-state session) 'unstarted (romacs-agent-failed session) t
        (romacs-agent-reply session) (plist-get event :text)
        (romacs-agent-done-seq session) (plist-get event :seq))
  (romacs-agent--note-end session))

(defun romacs-agent--apply-exit-event (session event)
  "End SESSION's run from EVENT and keep any failed turn for its parent."
  (setf (romacs-agent-driver-state session) (romacs-agent--driver-anew session)
        (romacs-agent-startup-pending session) nil)
  (romacs-agent--clear-approvals session)
  (let ((transition (romacs-agent--exit-transition event (romacs-agent-state session)
                                                   (romacs-agent-input-seq session)
                                                   (romacs-agent-completed-seq session)
                                                   (romacs-agent--per-turn-p session))))
    (setf (romacs-agent-interrupted session) (plist-get transition :interrupted))
    (when-let* ((failure (plist-get transition :failure)))
      (setf (romacs-agent-failed session) t
            (romacs-agent-reply session) failure
            (romacs-agent-done-seq session) (plist-get transition :seq))
      (romacs-agent--note-end session)))
  (setf (romacs-agent-state session) (romacs-agent--ended-state session)))

(defun romacs-agent--apply-mode-refused (session event)
  "Clear a refused plan or permission mode from SESSION's options when live."
  (when (romacs-agent--live-p session)
    (let ((options (romacs-agent-options session)))
      (pcase (plist-get event :type)
        ('plan-refused (romacs-agent--set-options session (romacs-agent--without options '(:plan :plan-from))))
        ('mode-refused
         (let ((refused (plist-get event :mode)))
           (when (or (null refused) (equal (plist-get options :mode) refused))
             (romacs-agent--set-options session (romacs-agent--without options '(:mode))))))))))

(defun romacs-agent--apply-renewed-event (session event)
  "Apply a `renewed' EVENT to SESSION, clearing any cut-off turn on switch."
  (when (and (plist-get event :switch)
             (> (or (romacs-agent-input-seq session) 0) (romacs-agent-completed-seq session)))
    ;; A turn the old harness was cut off in is left with it:
    ;; the new one has no such turn to finish or steer.
    (setf (romacs-agent-input-seq session) nil (romacs-agent-interrupted session) nil))
  (setf (romacs-agent-harness-session session) (plist-get event :to)
        ;; A cleared conversation has no brief to carry.
        (romacs-agent-brief session) (let ((brief (plist-get event :brief)))
                                       (and (stringp brief) (not (string-empty-p brief)) brief))
        (romacs-agent-renewing session) (or (plist-get event :seq) t)))

(defun romacs-agent--apply-event (session event)
  "Apply a public EVENT to SESSION."
  (pcase (plist-get event :type)
    ('session (romacs-agent--apply-session-event session event))
    ('usage (setf (romacs-agent-context-used session) (plist-get event :context-used)))
    ('incoming (setf (romacs-agent-incoming session)
                     (list :text (plist-get event :text) :prompt (plist-get event :prompt)
                           :messages (plist-get event :messages))))
    ('cache (romacs-agent--apply-driver-state
             session (list :cache-expires
                           (and (plist-get event :ttl) (plist-get event :time)
                                (+ (plist-get event :time) (plist-get event :ttl))))))
    ('renewed (romacs-agent--apply-renewed-event session event))
    ('forked (setf (romacs-agent-options session)
                   (plist-put (copy-sequence (romacs-agent-options session))
                              :forked (list (plist-get event :from) (plist-get event :seq-from)))))
    ('selection (romacs-agent--apply-selection-event session event))
    ('run (romacs-agent--apply-run-event session event))
    ('handshake (romacs-agent--apply-driver-state session (plist-get event :state)))
    ('input (romacs-agent--apply-input-event session event))
    ;; A plan offered to proceed with is a fact of the session, kept with
    ;; it: a replayed one counts, as a restart brings it back.
    ('plan (when (and (plist-get event :proceed) (plist-get (romacs-agent-options session) :plan))
             (setf (romacs-agent-plan-offer session) (plist-get event :seq))))
    ('plan-switch (unless (plist-get event :on) (setf (romacs-agent-plan-offer session) nil)))
    ;; A rollback takes the offered plan back with its turns.
    ('rolled-back (setf (romacs-agent-plan-offer session) nil))
    ('approval (romacs-agent--apply-approval-event session event))
    ('mode (romacs-agent--mode-seen session (plist-get event :permission-mode)))
    ('title (romacs-agent--apply-title-event session event))
    ('tool (when (and (eq (plist-get event :state) 'started) (not (plist-get event :parent)))
             (setf (romacs-agent-activity session) (plist-get event :name))))
    ((or 'plan-refused 'mode-refused) (romacs-agent--apply-mode-refused session event))
    ('answered (romacs-agent--apply-answered-event session (plist-get event :request-id)))
    ('rate-limit (when (romacs-agent-caught-up session) (romacs-agent--note-room session event)))
    ('done (romacs-agent--complete-turn session event))
    ('unstarted (romacs-agent--apply-unstarted-event session event))
    ('exit (romacs-agent--apply-exit-event session event))))

(defun romacs-agent--raise (session event)
  "Apply EVENT to SESSION's state and give it to the event functions.
A usage report is no activity of SESSION's: a session asked its
account's usage while idle stays as idle (its reaper, its place on the
board).  SESSION's summary is made again when next read, except after a
stream's increment (`romacs-agent--increments'), which only retimes it."
  (when-let* ((time (plist-get event :time))
              ((not (eq (plist-get event :type) 'rate-limit))))
    (setf (romacs-agent-last-time session) time))
  (romacs-agent--apply-event session event)
  (if (memq (plist-get event :type) romacs-agent--increments)
      (romacs-agent-summary--retime session)
    (romacs-agent--summary-stale (romacs-agent-id session)))
  (romacs-agent--run-hook 'romacs-agent-event-functions session event))

(defun romacs-agent--title-from (session text)
  "Name SESSION, whose title was generated, after its first prompt TEXT."
  (let ((line (romacs-agent--task-line text)))
    (unless (string-empty-p line)
      (setf (romacs-agent-title session) (truncate-string-to-width line 60 nil nil t)
            (romacs-agent-title-auto session) 'prompt)
      (unless (romacs-agent--manifest-later session) (romacs-agent--update-manifest session)))))

(defun romacs-agent--apply-title-event (session event)
  "Apply a harness-supplied title in EVENT when SESSION's title is automatic."
  (when (romacs-agent-title-auto session)
    (let* ((raw (plist-get event :title))
           (line (and (stringp raw) (romacs-agent--task-line raw))))
      (when (and line (not (string-empty-p line)))
        (let ((title (truncate-string-to-width line 60 nil nil t)))
          (unless (and (equal title (romacs-agent-title session))
                       (eq (romacs-agent-title-auto session) 'harness))
            (setf (romacs-agent-title session) title
                  (romacs-agent-title-auto session) 'harness)
            (unless (romacs-agent--manifest-later session) (romacs-agent--update-manifest session))))))))

(defun romacs-agent-mark-seen (session)
  "SESSION's last turn end has been shown, in its manifest too."
  (unless (eql (romacs-agent-seen-seq session) (romacs-agent-done-seq session))
    (setf (romacs-agent-seen-seq session) (romacs-agent-done-seq session))
    (romacs-agent--manifest-put session "seenSeq" (romacs-agent-seen-seq session))
    (romacs-agent--changed session)))

(defun romacs-agent--seen-caught-up (session)
  "SESSION was recorded before its turn ends were kept as seen: what it
caught up with counts as seen, not news."
  (unless (romacs-agent-seen-seq session) (romacs-agent-mark-seen session)))

(defun romacs-agent--keep-settlement (session undo)
  "Keep SESSION's settlement in its manifest and record."
  (let ((seen (romacs-agent-done-seq session))
        (settled (unless undo romacs-agent--inactive-settlement))
        (copy (romacs-agent--replay-copy-p session)))
    (apply #'romacs-agent--manifest-put session "seenSeq" seen "settledSeq" (or settled :null)
           (when settled (list "resumeAt" :null "switch" :null)))
    (setf (romacs-agent-seen-seq session) seen
          (romacs-agent-settled-seq session) settled)
    (when (and settled (not copy)) (romacs-agent-mark (romacs-agent-id session) 'resume nil))))

(defun romacs-agent--note-end (session)
  "Keep SESSION's turn end for its parent, when it has one.
Exclude Romacs's maintenance turns, but report work after a handoff or a
usage limit.
Each end is (SEQ RESULT FAILED ANSWERS), ANSWERS the id of the message
the turn began with."
  (when (and (plist-get (romacs-agent-options session) :parent)
             (romacs-agent--work-turn-p (romacs-agent-own-turn session)))
    (push (list (romacs-agent-done-seq session) (romacs-agent-reply session) (romacs-agent-failed session)
                (romacs-agent-answering session))
          (romacs-agent-ends session))))

;;; Journal record folding and replay

(defun romacs-agent--apply-record-event (session event &optional next)
  "Apply EVENT's bookkeeping and return its public event, if any.
SESSION owns the bookkeeping.  NEXT names the parent of a streamed delta."
  (pcase (plist-get event :type)
    ('record-state (romacs-agent--apply-record-state session (plist-get event :state) (plist-get next :parent)) nil)
    ('record-status (list :type 'status :text (romacs-agent--format-record-status event)))
    ('cwd (romacs-agent--apply-cwd-event session event))
    ('selection-ack
     (when romacs-agent--selection-ack-function
       (funcall romacs-agent--selection-ack-function session (plist-get event :request-id) (plist-get event :ok)))
     nil)
    ('model-inventory
     (when (romacs-agent--live-p session)
       (romacs-agent--keep-models (romacs-agent--instance (romacs-agent-provider session)
                                                         (romacs-agent-harness session))
                                  (plist-get event :models)))
     nil)
    ('approval
     (if-let* ((wire (plist-get event :approval-wire)))
         (progn
           (puthash (plist-get event :request-id) wire (romacs-agent-approvals session))
           (romacs-agent--without event '(:approval-wire)))
       event))
    ('approval-withdrawn
     (let ((id (plist-get event :request-id)))
       (remhash id (romacs-agent-approvals session))
       (romacs-agent-tools--forget-ask session id))
     nil)
    ('answered
     (remhash (plist-get event :request-id) (romacs-agent-approvals session))
     event)
    ('tool
     (when (eq (plist-get event :state) 'started)
       (puthash (plist-get event :id) (or (plist-get event :parent) t) (romacs-agent-tools session)))
     event)
    ((or 'done 'exit)
     (romacs-agent--retire-parser-ids session (eq (plist-get event :type) 'exit))
     event)
    (_ event)))

(defun romacs-agent--apply-record-events (session events)
  "Apply EVENTS' bookkeeping before notifying SESSION's observers.
Return the public events in their original order."
  (cl-loop for (event . rest) on events
           for public = (romacs-agent--apply-record-event session event (car rest))
           when public collect public))

(defun romacs-agent--deliver-record-events (session events seq time)
  "Deliver EVENTS in order, annotated with record SEQ and TIME."
  (cl-loop for (event . rest) on events
           do (romacs-agent--raise session (append event (list :seq seq :last (null rest) :time time)))))

(defun romacs-agent--after-record (session _seq _ends)
  "Advance a caught-up SESSION after a journal record."
  (when (romacs-agent-caught-up session)
    (when romacs-agent--after-record-function
      (funcall romacs-agent--after-record-function session))
    (when (eq (romacs-agent-loaded (romacs-agent-id session)) session)
      (romacs-agent--dispatch-soon session))))

(defun romacs-agent--record (session record)
  "Apply one journal RECORD of SESSION.
The original session acknowledges held notes during catch-up."
  (when romacs-agent--record-before-function
    (funcall romacs-agent--record-before-function session record))
  (let ((seq (gethash "seq" record)))
    (when (and (integerp seq) (gethash session romacs-agent--unplaced))
      (romacs-agent--place session (romacs-agent--harness-at session seq)))
    (when (and (integerp seq) (> seq (romacs-agent-seq session)))
      (setf (romacs-agent-seq session) seq)
      (let ((cursor (romacs-agent--record-cursor record))
            (input (gethash "in" record :absent)))
        (when cursor
          (romacs-agent--apply-driver-state session cursor))
        (unless (eq input :absent)
          (romacs-agent--record-echo session input))
        (let* ((decoded (romacs-agent--record-events session record input))
               (events (romacs-agent--apply-record-events session decoded))
               (time (gethash "t" record))
               (ends (cl-some (lambda (event) (memq (plist-get event :type) '(done exit))) events)))
          ;; Its bookkeeping (a request withdrawn) raises no event.
          (unless (romacs-agent--increments-only-p record cursor decoded)
            (romacs-agent--summary-stale (romacs-agent-id session)))
          (romacs-agent--deliver-record-events session events seq time)
          (romacs-agent--after-record session seq ends))))))

(defun romacs-agent-replay-copy (session from &optional harness)
  "A copy of SESSION to replay its records from place FROM into
\(`romacs-agent--scratch'), its harness's run as it was at FROM: the
seq of the last run note before it in the store, else the live
session's.  HARNESS, when given, is the one its first record ran under,
not looked for in its records (`romacs-agent--harness-at').  Every
reader of a session's history replays into one."
  (let ((scratch (romacs-agent--scratch session)))
    (when harness (romacs-agent--place scratch harness))
    (setf (romacs-agent-driver-state scratch)
          (list :run (or (and from (romacs-agent-events-p session) (romacs-agent-events-note-seq session "run" from))
                         (plist-get (romacs-agent-driver-state session) :run))))
    scratch))

(defun romacs-agent-replay-record (copy record)
  "Fold RECORD into COPY (`romacs-agent-replay-copy'), as a view's replay
does: nothing of the live session's is written (its manifest), nor, as
for any copy, let go (`romacs-agent--held-echoed')."
  (unless (romacs-agent--replay-copy-p copy)
    (error "Replay requires a copy of the session"))
  (romacs-agent--record copy record))

(defconst romacs-agent--events-page 2000
  "The seqs of SQLite's records `romacs-agent-events' reads at a time: each
page a short read, so a long replay holds no snapshot of the store.")

(defun romacs-agent-events (session &optional end from)
  "SESSION's journal as the events it raised, in order, replayed on a
copy (`romacs-agent--scratch'): SESSION is left as it is.  From place
FROM to place END (`romacs-agent--journal-end'), each when given.
Records in SQLite are read a page of seqs at a time
\(`romacs-agent--events-page')."
  (let* ((scratch (romacs-agent--scratch session)) (events nil)
         (romacs-agent-event-functions (list (lambda (_ event) (push event events))))
         (fold (lambda (record) (romacs-agent--record scratch record))))
    (if (not (romacs-agent-events-p session))
        (romacs-agent--read-journal session fold from end)
      ;; Its journal's records past them read at once.
      (let ((end (or end (romacs-agent--journal-end session))) (seam (car (romacs-agent-events-seam session))))
        (cl-loop for page from (or from 0) below (min end seam) by romacs-agent--events-page
                 do (romacs-agent--read-journal session fold page (min end seam (+ page romacs-agent--events-page))))
        (when (< (max (or from 0) seam) end)
          (romacs-agent--read-journal session fold (max (or from 0) seam) end))))
    (nreverse events)))

(provide 'romacs-agent-state)
;;; romacs-agent-state.el ends here

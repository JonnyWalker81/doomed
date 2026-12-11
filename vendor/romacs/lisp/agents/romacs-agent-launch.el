;;; romacs-agent-launch.el --- Prompt delivery, supervisor launch, attempts and resume -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Execution and supervisor launch layer for `romacs-agent':
;; - Prompt/message envelope formatting and sending to persistent or
;;   per-turn harnesses (`romacs-agent--input', `romacs-agent--turn').
;; - Manifest writing and `romacs-agent-host' launching (`romacs-agent--launch').
;; - Launch attempt deadlines, relaunch orchestration, fork notes, and
;;   resuming sessions (`romacs-agent-resume', `romacs-agent--continue').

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
(require 'romacs-agent-state)
(require 'romacs-agent-attach)
(require 'romacs-agent-selection)

(defvar romacs-agent--parent-reply-line)
(declare-function romacs-agent--check-message-run "romacs-agent-queue" (session attached))
(declare-function romacs-agent--home-stamp "romacs-agent-pools" (harness config-dir))
(declare-function romacs-agent--journal-after "romacs-agent-kept" (session seq &optional limit))
(declare-function romacs-agent--journal-end "romacs-agent-kept" (session))
(declare-function romacs-agent--recorded-p "romacs-agent-kept" (session))
(declare-function romacs-agent--sent "romacs-agent-queue" (write))
(declare-function romacs-agent--time-text "romacs-agent-pools" (time))
(declare-function romacs-agent--turn-under-way-p "romacs-agent-queue" (session))
(declare-function romacs-agent--valid-stamp-p "romacs-agent-pools" (stamp))
(declare-function romacs-agent-item "romacs-agent-queue" (text &rest keys))
(declare-function romacs-agent-tools--wakes-p "romacs-agent-wake")

;;; Prompt delivery and per-turn harnesses

(defun romacs-agent--turn-answers-p (receiver message)
  "Whether RECEIVER's turn's reply answers MESSAGE: one from its parent,
which a successful reply wakes by RECEIVER's wake rule.  Under the rules
none and failure it does not, so a call answers the message."
  (and receiver (equal (plist-get message :kind) "parent")
       (plist-get (plist-get message :from) :session) (not (plist-get message :wake))
       (romacs-agent-tools--wakes-p receiver (list 0 "reply" nil))
       t))

(defun romacs-agent--message-reply-line (message &optional receiver)
  "The line saying how to answer MESSAGE, which RECEIVER gets, with its
own id or address filled in: never left for the receiver to guess.  One
channel each: the turn's reply when it reaches the sender
\(`romacs-agent--turn-answers-p'), else the call to make."
  (let* ((from (plist-get message :from))
         (address (plist-get from :address))
         (external (and address (romacs-agent--external-reply-line address receiver))))
    (cond ((romacs-agent--turn-answers-p receiver message)
           romacs-agent--parent-reply-line)
          (external external)
          ((plist-get from :session)
           (format "Reply to %s with romacs_task_reply(messageId=\"%s\", text=...)."
                   (if (plist-get message :wake) "this result" "this message")
                   (romacs-agent--attribute (plist-get message :id))))
          (t "Its sender is outside Romacs and has no reply route: it reads only your turn's reply."))))

(defun romacs-agent--message-envelope (message text &optional receiver)
  "TEXT as its harness reads it when it comes from another session:
wrapped in a <romacs-message> naming MESSAGE (`romacs-agent-make-message'),
then the line saying how RECEIVER answers it
\(`romacs-agent--message-reply-line').
The body cannot close the envelope early."
  (let* ((from (plist-get message :from)) (reply (plist-get message :in-reply-to)))
    (concat (format "<romacs-message id=\"%s\" kind=\"%s\" from=\"%s\""
                    (romacs-agent--attribute (plist-get message :id)) (romacs-agent--attribute (plist-get message :kind))
                    (romacs-agent--attribute (or (plist-get from :name) "unknown")))
            (if (plist-get from :session) (format " from-session=\"%s\"" (romacs-agent--attribute (plist-get from :session))) "")
            ;; Its user wrote it, in that session's chat.
            (if (plist-get from :by-user) " by-user=\"true\"" "")
            (if reply (format " in-reply-to=\"%s\"" (romacs-agent--attribute reply)) "")
            ">\n" (replace-regexp-in-string "</romacs-message" "<\\/romacs-message" text t t)
            "\n</romacs-message>\n" (romacs-agent--message-reply-line message receiver))))

(defun romacs-agent--messages-text (messages text &optional receiver)
  "What RECEIVER's harness reads of TEXT, the MESSAGES' delivery: each
message from another session in its envelope; a delegated task's results
\(each with :wake) TEXT as it is, its wakes, then a line saying how to
answer each."
  (if (cl-some (lambda (m) (plist-get m :wake)) messages)
      (concat text "\n\n" (mapconcat (lambda (m) (romacs-agent--message-reply-line m receiver)) messages "\n"))
    (mapconcat (lambda (m) (romacs-agent--message-envelope m (or (plist-get m :text) text) receiver)) messages "\n\n")))

(defun romacs-agent--prepare-prompt (text messages time &optional session)
  "Return (PROMPT . MESSAGES) for TEXT and MESSAGES stamped with TIME, the
prompt as SESSION's harness reads it."
  (let ((stamped (mapcar (lambda (m) (plist-put (plist-put (copy-sequence m)
                                                          :text (or (plist-get m :text) text))
                                               :time time))
                        messages)))
    (cons (if stamped (romacs-agent--messages-text stamped text session) text) stamped)))

(defun romacs-agent--limit-continuation (from to seq)
  "The message a session stopped at FROM's usage limit, its turn end SEQ,
goes on with on TO: the same account, its limit reset, or another its
conversation moved to.  All data, so kept across a restart; its own turn
\=(`romacs-agent--limit-continue'), which answers what the stopped turn
did; named by SEQ, so one made again for that limit is the same one."
  (romacs-agent-item
   (if (equal from to) "Your usage limit has reset; go on from where you were."
     (format "Your last turn stopped at %s's usage limit; you now run on %s, the same conversation. Go on from where you were."
             from to))
   :kind 'next :own romacs-agent--limit-continue :id (format "limit-continue-%d" seq)))

(defun romacs-agent--input-sent (session request answering)
  "Commit a written REQUEST to SESSION, with its ANSWERING message id."
  (when (plist-get request :brief)
    (setf (romacs-agent-brief session) nil))
  ;; The write can return before its echo.  A steer keeps its turn's owner.
  (cond ((not (romacs-agent--turn-under-way-p session))
         (setf (romacs-agent-state session) 'running
               (romacs-agent-answering session) answering
               (romacs-agent-own-turn session) (plist-get request :own))
         (romacs-agent--after-write "romacs-agent--changed" (lambda () (romacs-agent--changed session))))
        ((romacs-agent--background-waiting-p session)
         (when-let* ((clear (romacs-agent--harness-get session :clear-background-waiting)))
           (funcall clear session))
         (romacs-agent--after-write "romacs-agent--changed" (lambda () (romacs-agent--changed session)))))
  (romacs-agent--after-write "romacs-agent-input-functions"
                            (lambda () (romacs-agent--run-hook 'romacs-agent-input-functions
                                                               session (plist-get request :id)))))

(defun romacs-agent--input (session text &optional images messages own queued)
  "Write TEXT to SESSION's persistent harness, with the attached IMAGES.
MESSAGES, when given, are deliveries from other sessions.  OWN names a
prompt Romacs supplies.  QUEUED names the persisted queue entry.
The harness reads the delivery envelopes and any renewal brief.  The
journal keeps the original text, file paths, and metadata for replay.
Both encodings use the same request id and turn uuid."
  (let* ((romacs-agent--message-uuid (romacs-agent--uuid))
         (encode (romacs-agent--harness-get session :input))
         (images (romacs-agent--sendable-images images))
         (id (romacs-agent-request-id session))
         (record (funcall encode session text id))
         (prompt (romacs-agent--prepare-prompt text messages (float-time) session))
         (brief (and (or (not own) (equal own romacs-agent--renew-continuation))
                     (romacs-agent-brief session)))
         (request (list :id id :own own :queued queued :images images :messages (cdr prompt) :brief brief))
         ;; Resolve the parent before handing the request to the transport.
         (answering (romacs-agent--turn-answers own (cdr prompt) (romacs-agent-answering session)))
         (turn-uuid nil))
    (romacs-agent--decorate-input-record record request)
    (let ((wire (let ((romacs-agent--message-images images))
                  (funcall encode session (if brief (concat brief (car prompt)) (car prompt)) id))))
      (setq turn-uuid (romacs-agent--value (gethash "uuid" wire)))
      (romacs-agent--sent (lambda () (romacs-agent--line session wire record))))
    ;; Written: what fails after is said, never a failed write.
    (romacs-agent--after-write
     "romacs-agent--input-sent"
     (lambda ()
       (when (stringp turn-uuid)
         (puthash session turn-uuid romacs-agent--turn-uuids)
         (romacs-agent--romacs-log session (romacs-mcp--object "type" "sent" "request" id "uuid" turn-uuid)))
       (romacs-agent--input-sent session request answering)))))

(defun romacs-agent--turn (session text &optional images messages)
  "Run one turn of SESSION's per-turn harness on prompt TEXT with the
attached IMAGES; MESSAGES as `romacs-agent--input' says.  The supervisor
journals the prompt and gives it to the harness itself, so the turn goes
on whatever becomes of this server."
  (when messages
    ;; Its prompt's record is the supervisor's: the messages' go before
    ;; it, read with it (`romacs-agent--record').
    ;; Named by its prompt: only that prompt takes them (a launch that
    ;; failed leaves them to no later one).
    (pcase-let ((`(,prompt . ,messages) (romacs-agent--prepare-prompt text messages (float-time) session)))
      (romacs-agent--note session (romacs-mcp--object "type" "messages" "text" text
                                                      "prompt" (secure-hash 'sha1 prompt)
                                                      "messages" (vconcat (mapcar #'romacs-agent--message-json messages))))
      (setq text prompt)))
  (romacs-agent--check-session-config session)
  (let ((input (expand-file-name "input" (romacs-agent-dir session)))
        (images (romacs-agent--sendable-images images)))
    (let ((coding-system-for-write 'utf-8-unix))
      (write-region text nil input nil 'silent))
    (set-file-modes input #o600)
    (setf (romacs-agent-state session) 'starting)
    (romacs-agent--changed session)
    (setf (romacs-agent-journal-start session) (romacs-agent--journal-end session))
    (romacs-agent--launch session (let ((romacs-agent--message-images images)) (romacs-agent--argv session t))
                          input images)
    (romacs-agent--attach session romacs-agent--launch-tries)))

;;; Launch attempts, manifest and supervisor spawning

(defvar romacs-agent--attempts (make-hash-table :test #'eq :weakness 'key)
  "Each session launching to its attempt, (TOKEN TIMER RAN): TIMER the
attempt's deadline (`romacs-agent-start-deadline'), nil until it
launches; RAN non-nil once its run began.  One at a time: a new attempt
replaces an earlier one.")

(defvar romacs-agent--resuming (make-hash-table :test #'equal)
  "The ids of the sessions resumed whose launch waits for their move.")

(defun romacs-agent--attempt (session)
  "Begin a launch attempt of SESSION: its token."
  (romacs-agent--attempt-over session)
  (let ((token (list 'attempt)))
    (puthash session (list token nil nil) romacs-agent--attempts)
    token))

(defun romacs-agent--attempt-current-p (session token)
  "Whether TOKEN is SESSION's launch attempt still: no other began since,
and its deadline has not ended it."
  (eq (car (gethash session romacs-agent--attempts)) token))

(defun romacs-agent--attempt-over (session &optional _event)
  "SESSION's launch attempt is over: its deadline disarmed."
  (when-let* ((attempt (gethash session romacs-agent--attempts)))
    (when (timerp (nth 1 attempt)) (cancel-timer (nth 1 attempt)))
    (remhash session romacs-agent--attempts)))

(defun romacs-agent--attempt-ended (session event)
  "Its launch failed (EVENT): SESSION's attempt is over.  A run of it began:
its deadline now waits for the run to come up."
  (pcase (plist-get event :type)
    ('unstarted (romacs-agent--attempt-over session))
    ('run (when-let* ((attempt (gethash session romacs-agent--attempts))) (setf (nth 2 attempt) t)))))

(add-hook 'romacs-agent-event-functions #'romacs-agent--attempt-ended)

(defun romacs-agent--attempt-due (session token)
  "The deadline of SESSION's launch attempt TOKEN.  Still `starting', or
`detached' with no run begun (its new supervisor never attached: a
session with records of an earlier run is taken for detached), it ends
failed.  A run that began and never came up is said failed and left
running: stopped here, its queue would resume it at once, and it may yet
come up."
  (when (romacs-agent--attempt-current-p session token)
    (let ((ran (nth 2 (gethash session romacs-agent--attempts))))
      (romacs-agent--attempt-over session)
      (when (or (eq (romacs-agent-state session) 'starting)
                (and (eq (romacs-agent-state session) 'detached) (not ran)))
        (remhash (romacs-agent-id session) romacs-agent--resuming)
        (romacs-agent--unstarted
         session (format (if ran "its harness began but did not come up within %s s of its launch: stop it to try again"
                           "no run of its harness began within %s s of its launch")
                         romacs-agent-start-deadline)
         ran)))))

(defun romacs-agent--unstarted (session why &optional running)
  "End SESSION unstarted and failed, WHY its reason: shown in its view,
logged (`romacs-agent-issues-record', the usage log), its held notes
sent through another host, unless its supervisor is RUNNING."
  (romacs-agent--raise session (list :type 'unstarted :seq (1+ (romacs-agent-seq session)) :text why))
  (when (fboundp 'romacs-usage-log-note)
    (romacs-usage-log-note "agent-unstarted" :session (romacs-agent-id session) :reason why))
  (unless running (romacs-agent--no-supervisor session)))

(defun romacs-agent--launch-attempt (session launch)
  "Call LAUNCH, which launches SESSION, as one launch attempt with a
deadline (`romacs-agent-start-deadline', from the launch:
`romacs-agent--attempted')."
  (romacs-agent--attempted session (romacs-agent--attempt session) t launch))

(defun romacs-agent--attempted (session token now launch)
  "Call LAUNCH, SESSION's launch attempt TOKEN, unless the attempt is over
\(its deadline passed, another began).  An error or a quit in it ends
SESSION unstarted and failed, saying why, while it is `starting', as a
supervisor that never came up does: no attach is left to, and what waits
for its start would wait for ever.  NOW, called from where the attempt
began: the error then reaches that caller too."
  (when (romacs-agent--attempt-current-p session token)
    ;; Its deadline from now, the launch's start.
    (setf (nth 1 (gethash session romacs-agent--attempts))
          (run-at-time romacs-agent-start-deadline nil #'romacs-agent--attempt-due session token))
    (condition-case err (funcall launch)
      ((error quit)
       (when (eq (romacs-agent-state session) 'starting)
         (romacs-agent--unstarted session (format "its supervisor could not start: %s" (error-message-string err))))
       (when now (signal (car err) (cdr err)))))))

(defun romacs-agent--manifest (session argv)
  "Write SESSION's `manifest.json' recording ARGV and current state."
  (romacs-agent--seed-segments session)
  (when (and (romacs-agent-harness-session session)
             (not (romacs-agent--legacy-incomplete-p session)))
    (romacs-agent--record-segment session (romacs-agent-harness session)
                                  (romacs-agent-config-dir session)
                                  (romacs-agent-harness-session session)))
  (romacs-agent--write-json
   (expand-file-name "manifest.json" (romacs-agent-dir session))
   (romacs-mcp--object "id" (romacs-agent-id session) "harness" (symbol-name (romacs-agent-harness session))
                       "provider" (romacs-agent-provider session)
                       "configDir" (or (romacs-agent-config-dir session) :null)
                       "cwd" (romacs-agent-cwd session) "title" (romacs-agent-title session)
                       "titleAuto" (romacs-agent--title-auto-json (romacs-agent-title-auto session))
                       "imported" (let ((imported (romacs-agent-imported session)))
                                    (if imported (apply #'romacs-mcp--object "path" (plist-get imported :path)
                                                        "size" (plist-get imported :size)
                                                        (and (plist-get imported :harness)
                                                             (list "harness" (symbol-name (plist-get imported :harness)))))
                                      :null))
                       ;; Once it switched harness, the one its records began in: kept.
                       "startHarness" (or (romacs-agent--switched-from session) :null)
                       ;; A per-turn harness's thread, known before any turn when imported.
                       "harnessSession" (or (romacs-agent-harness-session session) :null)
                       "segments" (if (romacs-agent-segments session)
                                      (romacs-agent--segments-object (romacs-agent-segments session))
                                    :null)
                       "created" (float-time) "argv" (vconcat argv)
                       "unit" (or (romacs-agent-unit session) :null)
                       "options" (romacs-agent--options-object (romacs-agent-options session))
                       "switch" (romacs-agent--switch-object session)
                       "seenSeq" (or (romacs-agent-seen-seq session) :null)
                       "settledSeq" (or (romacs-agent-settled-seq session) :null)
                       ;; Read by builds before `romacs-agent--host-socket', a
                       ;; rollback to one among them.
                       "hostSocket" (romacs-agent-host-socket session))))

(defun romacs-agent--before-launch (session)
  "Make SESSION ready for its supervisor's launch (`romacs-agent--launch')."
  ;; A notes-only host of it is let go: this supervisor takes the lock as
  ;; it ends, and is the one attached.
  (romacs-agent--end-notes-host session)
  ;; The process launching it attaches it: its relays lead here from the start.
  (romacs-agent-relay-claimed (romacs-agent-id session))
  (romacs-agent--set-stopped session nil))

(defun romacs-agent--run-note (session)
  "The note SESSION's supervisor journals first, where its run's records
start: the instance it is launched on, and the credentials stamp its
launch finds by its harness's driver in the directory the harness gets
\(`romacs-agent--home-stamp'): a refusal or a turn gone through in this
run is of that login (`romacs-agent--attempt-stamp')."
  (let ((stamp (romacs-agent--home-stamp (romacs-agent-harness session) (romacs-agent-config-dir session))))
    (json-serialize
     (romacs-mcp--object "type" "run" "provider" (romacs-agent-provider session)
                         "harness" (symbol-name (romacs-agent-harness session))
                         ;; Its two parts: the file, and its time to the nanosecond.
                         "credentials" (if (romacs-agent--valid-stamp-p stamp) (car stamp) :null)
                         "stamp" (if (romacs-agent--valid-stamp-p stamp) (romacs-agent--time-text (cdr stamp)) :null)))))

(defun romacs-agent--host-command (session argv input images)
  "Build `romacs-agent-host' argv for SESSION running ARGV with INPUT/IMAGES.
Uses memory-only `--ring' mode (with `--log' when known) for ring-capable
harnesses, its journal otherwise, numbered on from its last seq
\(`romacs-agent--seq-floor')."
  (let* ((host (romacs-agent--program "romacs-agent-host"))
         (ring (romacs-agent--ring-launch-p session)))
    (append (list host "--dir" (romacs-agent-dir session)
                  "--socket" (romacs-agent-host-socket session)
                  "--note" (romacs-agent--run-note session))
            (romacs-agent--seq-floor session)
            (and ring (cons "--ring" (and (stringp ring) (list "--log" ring))))
            (and input (list "--input" input))
            (and images (list "--input-images" (json-serialize (vconcat images))))
            (cons "--" argv))))

(defun romacs-agent--launch (session argv &optional input images)
  "Run SESSION's supervisor with harness ARGV, as a user unit when a user
manager answers, else detached.  INPUT is a file the supervisor gives the
harness as its whole stdin, and IMAGES what the journal keeps as attached
to it."
  (romacs-agent--before-launch session)
  (let* ((command (romacs-agent--host-command session argv input images))
         (unit (format "romacs-agent-%s" (romacs-agent--key (romacs-agent-id session))))
         (default-directory (file-name-as-directory (romacs-agent-cwd session))))
    (make-directory (file-name-directory (romacs-agent-host-socket session)) t)
    (set-file-modes (file-name-directory (romacs-agent-host-socket session)) #o700)
    ;; Arguments (paths, a directory) go out as UTF-8, whatever the locale:
    ;; the supervisor reads UTF-8.  The harness gets the editor's
    ;; environment but for the editor's own launch variables.
    (if (zerop (let* ((coding-system-for-write 'utf-8-unix)
                      ;; Named from the editor's environment, before it is cleared.
                      (dropped (romacs-agent--dropped-variables))
                      (process-environment (romacs-agent--harness-environment)))
                 (apply #'call-process "systemd-run" nil nil nil
                      (append (list "--user" "--quiet" "--collect" (concat "--unit=" unit)
                                    "--slice=romacs-agents.slice"
                                    (concat "--working-directory=" (expand-file-name default-directory)))
                              (mapcar (lambda (p) (concat "--property=" p)) romacs-agent-unit-properties)
                              ;; Nor from the user manager's own environment.
                              (list (concat "--property=UnsetEnvironment="
                                            (string-join dropped " ")))
                              (romacs-agent--environment-arguments)
                              (cons "--" command)))))
        (setf (romacs-agent-unit session) unit)
      ;; A session the agents service started is tracked, or not started:
      ;; said as a launch that failed is.
      (when (plist-get (romacs-agent-options session) :tracked)
        (error "Session %s is not started: no user unit could be made for its host" (romacs-agent-title session)))
      (let ((coding-system-for-write 'utf-8-unix)
            (process-environment (romacs-agent--harness-environment)))
        (apply #'call-process "setsid" nil 0 nil "--fork" command))
      (setf (romacs-agent-unit session) nil))
    ;; It numbers its records from now on: notes wait for it to attach.
    (puthash (romacs-agent-id session) (romacs-agent-seq session) romacs-agent--launched)
    (romacs-agent--manifest session argv)))

;;; Relaunch, resume and continuation

(defun romacs-agent--relaunch (session &optional before)
  "Run SESSION's harness anew, its conversation where its journal now has
it (a rollback's, a renewal's): stopped first when it runs.  BEFORE, when
given, is called just before the resume."
  (if (not (process-live-p (romacs-agent-connection session)))
      (progn (when before (funcall before)) (romacs-agent-resume session))
    ;; Held from here: nothing more goes to the run it ends, attached still
    ;; while it stops (its exit, or the resume, starts the next run's state).
    (setf (romacs-agent-driver-state session) (plist-put (romacs-agent-driver-state session) :relaunching t))
    (puthash session t romacs-agent--relaunching)
    (condition-case err
        (romacs-agent--stop-then session (lambda () (romacs-agent--resume-when-gone session 50 before)))
      ;; Its stop not even started: held still, as for one that does not stop.
      (error (remhash session romacs-agent--relaunching)
             (romacs-agent--not-stopped session)
             (signal (car err) (cdr err))))))

(defun romacs-agent--not-stopped (session)
  "SESSION's old run did not stop for its relaunch: held still, so nothing
goes to the conversation it left; a stop and a resume go on."
  (romacs-agent--raise session (list :type 'error :text "Its harness did not stop for the relaunch: stop it, then resume it")))

(defun romacs-agent--resume-when-gone (session tries &optional before)
  "Resume SESSION once its connection to the stopped supervisor is gone,
looking again for TRIES tenths of a second; BEFORE as `romacs-agent--relaunch'.
Not once it was resumed meanwhile, nor cancelled: nothing runs then.  A
settled one goes on, as a message to it does."
  (cond ((not (gethash session romacs-agent--relaunching)))
        ((romacs-agent-cancelled session) (remhash session romacs-agent--relaunching))
        ((not (process-live-p (romacs-agent-connection session)))
         (remhash session romacs-agent--relaunching)
         (when before (funcall before))
         (romacs-agent-resume session))
        ((> tries 0) (run-at-time 0.1 nil #'romacs-agent--resume-when-gone session (1- tries) before))
        (t (remhash session romacs-agent--relaunching)
           (romacs-agent--not-stopped session))))

(defun romacs-agent--fork-note (source after)
  "The note saying a fork goes on from SOURCE as it stands now; AFTER is
the seq of SOURCE's the fork's last such note took it to, 0 for none."
  (romacs-mcp--object "type" "fork" "from" (romacs-agent-id source) "title" (romacs-agent-title source)
                      "seq" (romacs-agent-seq source) "turns" (romacs-agent-turns source) "after" after))

(defun romacs-agent--refork (session)
  "SESSION's next run forks its source again: when the source went on since
SESSION's last fork note, a new one says how far the fork now goes."
  (when-let* ((forking (romacs-agent--harness-get session :forks))
              ((funcall forking session))
              (forked (plist-get (romacs-agent-options session) :forked))
              (source (romacs-agent-get (car forked)))
              ((> (romacs-agent-seq source) (cadr forked))))
    (romacs-agent--note session (romacs-agent--fork-note source (cadr forked)))))

(defun romacs-agent--continuation (session)
  "Choose how SESSION can continue, without starting or attaching it."
  (cond ((romacs-agent--per-turn-p session) 'turn)
        ((process-live-p (romacs-agent-connection session)) 'attached)
        ((eq (plist-get (romacs-agent-pending-selection session) :state) 'restarting) 'restart)
        ((when-let* ((socket (romacs-agent-host-socket session))) (file-exists-p socket)) 'attach)
        (t 'resume)))

(defun romacs-agent--check-continuation (session)
  "Check SESSION's continuation prerequisites without changing the session."
  (unless (eq (romacs-agent-state session) 'starting)
    (pcase (romacs-agent--continuation session)
      ('turn (romacs-agent--check-session-config session))
      ('attached (unless (romacs-agent-stopped session)
                   (romacs-agent--check-message-run session t))
                 ;; Its directory gone, it is resumed elsewhere.
                 (when (romacs-agent--cwd-gone-p session)
                   (romacs-agent--check-resume session)))
      ('attach (unless (romacs-agent--listening-p (romacs-agent-host-socket session))
                 (romacs-agent--check-resume session)))
      ('resume (romacs-agent--check-resume session)))))

(defun romacs-agent--continue (session)
  "SESSION, going on: attached to its supervisor when one runs, else
resumed; a per-turn harness goes on with its next message.  One a
worker folds still goes on once it is folded."
  (pcase (romacs-agent--continuation session)
    ;; A stopped supervisor leaves its socket behind.
    ('attach (unless (processp (romacs-agent--attach session 0))
               (romacs-agent-resume session)))
    ('resume (romacs-agent-resume session)))
  session)

(defun romacs-agent--unsupervised-state (session)
  "The state SESSION reads with no supervisor to attach to, its records'
state given: nil when that stands (`ended', or `idle' between a per-turn
harness's runs); else ended if stopped here (`romacs-agent--ended-state'),
detached if a supervisor ever ran it or its harness runs per turn, and
unstarted if none did."
  (let ((state (romacs-agent-state session)) (per-turn (romacs-agent--per-turn-p session)))
    (unless (or (eq state 'ended) (and per-turn (eq state 'idle)))
      (cond ((romacs-agent-stopped session) (romacs-agent--ended-state session))
            ((or per-turn (romacs-agent--recorded-p session)) 'detached)
            (t 'unstarted)))))

(defconst romacs-agent--resume-reach (* 4 1024 1024)
  "How far back from its journal's end a resume looks for the last record
it has seen (`romacs-agent--journal-after'): further, it reads on from
where its last run began.")

(defun romacs-agent--read-on-from-seen (session)
  "What SESSION's last supervisor journaled is read on, as it attaches,
from the last record it has seen, not from where that run began: a long
run is not read again.  Its records' place now, moved or not."
  (when-let* ((from (and (> (romacs-agent-seq session) 0)
                         (romacs-agent--journal-after session (romacs-agent-seq session) romacs-agent--resume-reach)))
              ((integerp from)))
    (setf (romacs-agent-journal-start session) from)))

(defun romacs-agent-resume (session)
  "Run SESSION's harness again on its conversation, after it ended, in the
configuration directory its instance had when it started: the harness
keeps the conversation there."
  (when (process-live-p (romacs-agent-connection session))
    (user-error "Session %s is still attached" (romacs-agent-title session)))
  (when (romacs-agent--per-turn-p session)
    (user-error "Session %s continues with its next message" (romacs-agent-title session)))
  ;; Resumed already, waiting for its move: that launch drains the queue.
  (unless (gethash (romacs-agent-id session) romacs-agent--resuming)
    (romacs-agent--resume-now session)))

(defun romacs-agent--check-resume (session)
  "Check SESSION's configuration directory and launch companions."
  (romacs-agent--check-session-config session)
  (romacs-agent--check-companions))

(defun romacs-agent--resume-now (session)
  "Resume SESSION (`romacs-agent-resume'), its launch once it is moved."
  (romacs-agent--check-resume session)
  (remhash session romacs-agent--relaunching)
  (romacs-agent--rehome session)
  (romacs-agent--refork session)
  (setf (romacs-agent-state session) 'starting (romacs-agent-driver-state session) (romacs-agent--driver-anew session)
        (romacs-agent-startup-pending session) nil)
  (romacs-agent--changed session)
  ;; A turn the harness's end cut short goes on (Claude Code's own switch).
  (let ((environment (append (romacs-agent--harness-get session :resume-environment) process-environment)))
    ;; A launch that fails, is quit or never runs ends it failed
    ;; (`romacs-agent--launch-attempt').
    (puthash (romacs-agent-id session) t romacs-agent--resuming)
    (romacs-agent--launch-attempt
     session
     (lambda ()
       (remhash (romacs-agent-id session) romacs-agent--resuming)
       (romacs-agent--read-on-from-seen session)
       (let ((process-environment environment))
         ;; A conversation that never began (its first run never started) is
         ;; begun, under its own id: there is none to resume.
         (romacs-agent--launch session (romacs-agent--argv session (romacs-agent--conversation-p session))))
       ;; What waited goes once it is ready, after a turn its harness's end
       ;; cut, which it takes up (`romacs-agent--may-write-p').
       (romacs-agent--attach session romacs-agent--launch-tries)))))

(setq romacs-agent--resume-function #'romacs-agent-resume)

(provide 'romacs-agent-launch)
;;; romacs-agent-launch.el ends here

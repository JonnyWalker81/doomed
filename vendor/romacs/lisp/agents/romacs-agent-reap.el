;;; romacs-agent-reap.el --- Idle reaping and usage-limit recovery -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Session lifecycle timers: stopping idle harnesses to sleep
;; (`romacs-agent-reap-after', `romacs-agent-sleep-after') and recovering
;; from account usage limits by moving across pool accounts or resuming
;; at the earliest limit reset.

;;; Code:
(require 'cl-lib)
(require 'seq)
(require 'romacs-mcp)
(require 'romacs-agent)
(require 'romacs-agent-pools)
(require 'romacs-agent-index)
(require 'romacs-agent-wake)

;;; Reaping finished tasks
;;
;; A session whose turn has ended may keep no processes it does not use:
;; with `romacs-agent-reap-after' (a delegated task) or
;; `romacs-agent-sleep-after' (a user's own session) set, after that long
;; idle its harness is stopped to sleep (`romacs-agent-stop' REAPED), and
;; it reads idle; its next message, a romacs_task_send or what a watch
;; tells it, resumes its conversation.  Both are nil by default: no
;; harness is stopped for its idle time alone.  One explicitly settled
;; (`romacs-agent-settle') is stopped to sleep whatever they say, as soon
;; as it is idle, loaded or not.  One its harness still works for (a shell
;; it started runs on, a build in the background) is kept.  A harness idle
;; for days also holds a sign-in that may be renewed under it, and its own
;; failed renewal has been seen to sign its account out.  One timer looks
;; at every session, and only while a harness the reaper watches runs:
;; never a timer a session.

(defcustom romacs-agent-reap-after nil
  "Seconds a delegated task may sit idle after a turn before its harness
is stopped to sleep, or nil (the default) to keep every task's harness
but a settled one's (`romacs-agent-settle').  Its conversation stays,
and its next message resumes it."
  :type '(choice (const :tag "Never" nil) number)
  :group 'romacs-agent)

(defcustom romacs-agent-sleep-after nil
  "Seconds a user's own session may sit idle after a turn before its
harness is stopped to sleep, or nil (the default) to keep it running
unless it is settled (`romacs-agent-settle').  Its
conversation stays, and its next message resumes it.  An hour is as long
as a harness's prompt cache lasts: a harness kept longer saves nothing,
and keeps a sign-in that may have been renewed under it."
  :type '(choice (const :tag "Never" nil) number)
  :group 'romacs-agent)

(defconst romacs-agent-tools--shells '("bash" "sh" "zsh" "dash" "fish" "ksh")
  "What a harness runs its commands in: one running means work goes on.")

(defun romacs-agent-tools--reap-delay (session)
  "Seconds SESSION may sit idle, or nil to keep it: a delegated task's
`romacs-agent-reap-after', a user's own session's `romacs-agent-sleep-after'."
  (if (plist-get (romacs-agent-options session) :parent) romacs-agent-reap-after romacs-agent-sleep-after))

(defun romacs-agent-tools--idle-p (session)
  "Whether SESSION's harness runs and has nothing to do: no turn, nothing
waiting to be sent or written and not yet journaled back, no question
unanswered."
  (and (eq (romacs-agent-state session) 'idle)
       (not (romacs-agent-stopped session))
       (null (romacs-agent-queue session))
       (<= (romacs-agent-requests session) (romacs-agent-inputs session))
       (zerop (hash-table-count (romacs-agent-approvals session)))
       (or (process-live-p (romacs-agent-connection session)) (romacs-agent-unit session))))

(defun romacs-agent-tools--processes (unit pid)
  "The pids a session's supervisor PID runs beside: its UNIT's (its
cgroup) when it runs as that unit, else PID's descendants; a supervisor
run detached shares the cgroup it was started in with others."
  (let* ((line (and unit (ignore-errors (with-temp-buffer (insert-file-contents (format "/proc/%d/cgroup" pid))
                                                          (buffer-string)))))
         (group (and line (string-match (format "^0::\\(.*/%s\\.service\\)$" (regexp-quote unit)) line)
                     (concat "/sys/fs/cgroup" (match-string 1 line)))))
    (if group
        (mapcan (lambda (procs) (mapcar #'string-to-number (split-string (with-temp-buffer (insert-file-contents procs)
                                                                                           (buffer-string)))))
                (directory-files-recursively group "\\`cgroup\\.procs\\'"))
      (let ((children (make-hash-table)) (found (list pid)) (todo (list pid)))
        (dolist (p (list-system-processes))
          (when-let* ((parent (alist-get 'ppid (process-attributes p)))) (push p (gethash parent children))))
        (while todo
          (dolist (child (gethash (pop todo) children)) (push child found) (push child todo)))
        found))))

(defun romacs-agent-tools--working-p (session)
  "Whether SESSION's harness still works for something after its turn: a
shell it started runs among its processes."
  (when-let* ((pid (romacs-agent--host-pid session)))
    (cl-some (lambda (p) (member (alist-get 'comm (process-attributes p)) romacs-agent-tools--shells))
             (romacs-agent-tools--processes (romacs-agent-unit session) pid))))

(defconst romacs-agent-tools--reap-every 60
  "Seconds between the reaper's looks, while a task's harness runs.")

(defvar romacs-agent-tools--reaper nil
  "The reaper, one timer for every task: it runs while some task's harness
does (`romacs-agent-tools--reap-sweep'), and none runs at rest.")

(defun romacs-agent-tools--reap-watched-p (session)
  "Whether SESSION is a task the reaper watches: one with an idle time
\(`romacs-agent-tools--reap-delay') or settled, its harness's supervisor
attached, not cancelled nor already stopped.  A unit's name kept by an
ended or detached session is no harness running."
  (and (or (romacs-agent-tools--reap-delay session) (romacs-agent-settled-p session))
       (not (romacs-agent-cancelled session))
       (not (romacs-agent-stopped session))
       (process-live-p (romacs-agent-connection session))))

(defun romacs-agent-tools--reap-due-p (session)
  "Whether SESSION's harness is to stop now: its replay over (what it does
is known), nothing to do, settled or idle its time since its last
record, and no shell of its at work."
  (and (or (romacs-agent--per-turn-p session) (romacs-agent-caught-up session)
           (not (process-live-p (romacs-agent-connection session))))
       (romacs-agent-tools--idle-p session)
       (or (romacs-agent-settled-p session)
           (when-let* ((delay (romacs-agent-tools--reap-delay session)))
             (>= (- (float-time) (or (romacs-agent-last-time session) 0)) delay)))
       (not (romacs-agent-tools--working-p session))))

(defun romacs-agent-tools--quiet-due (id)
  "Whether the unloaded session ID, its supervisor running
\(`romacs-agent--quiet', `romacs-agent--settled-live'), is due to stop by
its row: settled, or idle its time.  Nil for one to look at again later,
and `never' for one no reaper stops (`romacs-agent-tools--reap-delay')."
  (let* ((row (romacs-agent-index-session id))
         (delay (and row (romacs-agent-tools--reap-delay row))))
    (cond ((not row) 'never)
          ((romacs-agent-settled-p row) t)
          ((not delay) 'never)
          ((>= (- (float-time) (or (romacs-agent-last-time row) 0)) delay) t))))

(defun romacs-agent-tools--reap-sweep ()
  "Stop to sleep the harness of each watched task that is due; with no
other task's harness left running, stop looking.  One a restart left
unloaded, its supervisor running, is stopped from its own files, never
loaded for it (`romacs-agent-tools--reap-unloaded')."
  (let ((due nil) (watched 0))
    (maphash (lambda (_id session)
               (when (romacs-agent-tools--reap-watched-p session)
                 (if (romacs-agent-tools--reap-due-p session) (push session due) (cl-incf watched))))
             romacs-agent--sessions)
    (cl-incf watched (romacs-agent-tools--reap-unloaded))
    ;; Asked again just before: a stop before it may have run Lisp (an undo).
    (dolist (session due)
      (when (and (romacs-agent-tools--reap-watched-p session) (romacs-agent-tools--reap-due-p session))
        (romacs-agent-stop session t)))
    (when (and (zerop watched) (timerp romacs-agent-tools--reaper))
      (cancel-timer romacs-agent-tools--reaper)
      (setq romacs-agent-tools--reaper nil))))

(defun romacs-agent-tools--reap-watch ()
  "Run the reaper, unless it runs."
  (unless (timerp romacs-agent-tools--reaper)
    (setq romacs-agent-tools--reaper
          (let ((every (romacs-agent-tools--reap-period)))
            (run-at-time every every #'romacs-agent-tools--reap-sweep)))))

(defun romacs-agent-tools--reap-period ()
  "Seconds between the reaper's looks: `romacs-agent-tools--reap-every',
or a session's whole idle time when that is shorter."
  (apply #'min romacs-agent-tools--reap-every
         (mapcar (lambda (after) (max 1 after))
                 (seq-filter #'numberp (list romacs-agent-reap-after romacs-agent-sleep-after)))))

(defun romacs-agent-tools--reap-on-event (session event)
  "A session's turn ended: it may be done, so the reaper runs.  One
settled is stopped to sleep at once when idle
\(`romacs-agent-tools--reap-settled')."
  (pcase (plist-get event :type)
    ('done (when (or (romacs-agent-tools--reap-delay session) (romacs-agent-settled-p session))
             (romacs-agent-tools--reap-watch)))
    ('settled (if (romacs-agent-settled-p session) (romacs-agent-tools--reap-settled session)
                (remhash (romacs-agent-id session) romacs-agent--settled-live)))))

(add-hook 'romacs-agent-event-functions #'romacs-agent-tools--reap-on-event)
;; After a restart, tasks may be idle already: its first look finds them.
(add-hook 'romacs-agent-restored-hook #'romacs-agent-tools--reap-watch)

;;; Reaping a harness left unloaded
;;
;; A session a restart left unloaded, its supervisor running, is stopped
;; to sleep from its own files once due: its status idle with nothing
;; asked of its user, nothing kept to send, no shell of its at work.  It
;; is never loaded nor attached for that: loading reads its records.

(defun romacs-agent-tools--start-time (pid)
  "When process PID started, in clock ticks since boot: field 22 of its
`/proc/PID/stat', as its supervisor keeps its own (`startTime'), or nil."
  (ignore-errors
    (with-temp-buffer
      (insert-file-contents (format "/proc/%d/stat" pid))
      (goto-char (point-max))
      (search-backward ")")
      (string-to-number (nth 19 (split-string (buffer-substring (1+ (point)) (point-max))))))))

(defun romacs-agent-tools--host-pid-p (pid host socket)
  "Whether PID is still the supervisor its HOST record (`host.json') names,
listening on SOCKET: alive, started when HOST says (its `startTime', when
it says), and its command naming SOCKET.  A pid used again by another
process is none."
  (and (eql (signal-process pid 0) 0)
       (let ((kept (gethash "startTime" host)))
         (or (not (integerp kept)) (eql (romacs-agent-tools--start-time pid) kept)))
       (string-search socket (or (alist-get 'args (process-attributes pid)) ""))))

(defun romacs-agent-tools--host-of (id host manifest)
  "(UNIT PID HARNESS) of the supervisor of session ID, as its HOST and
MANIFEST records (tables, or nil) say: UNIT nil when it runs detached,
HARNESS the harness's pid it records.  `dead' when its socket is gone or
PID is no longer that supervisor (`romacs-agent-tools--host-pid-p'), so
no other process is ever stopped; nil when its records name no pid."
  (let* ((socket (romacs-agent--host-socket id))
         (pid (and (hash-table-p host) (gethash "pid" host)))
         (unit (and (hash-table-p manifest) (romacs-agent--value (gethash "unit" manifest)))))
    (cond ((not (file-exists-p socket)) 'dead)
          ((not (integerp pid)) nil)
          ((not (romacs-agent-tools--host-pid-p pid host socket)) 'dead)
          (t (let ((harness (gethash "harness" host)))
               (list (and (stringp unit) unit) pid (and (integerp harness) harness)))))))

(defun romacs-agent-tools--current-status (dir host manifest)
  "DIR's `status.json' when it is its supervisor's of the run HOST records,
as a session's row trusts it (crates/romacs-vm/src/agent_log/rows.rs):
HOST no notes host, its run named there too, and its harness MANIFEST's;
else nil, a status left by an earlier run."
  (when-let* (((and (hash-table-p host) (hash-table-p manifest) (not (eq (gethash "notesOnly" host) t))))
              (run (gethash "hostRun" host))
              ((and (stringp run) (not (string-empty-p run))))
              (status (romacs-agent--dir-status dir))
              ((equal (gethash "hostRun" status) run))
              ((equal (gethash "harness" status) (gethash "harness" manifest))))
    status))

(defun romacs-agent-tools--dir-idle-p (id status)
  "Whether the unloaded session ID has nothing to do by its own files: its
STATUS (`romacs-agent-tools--current-status') idle with nothing asked of
its user, and no message kept waiting for it (one its store cannot tell
counts as kept)."
  (and (hash-table-p status) (equal (gethash "state" status) "idle")
       (eql (gethash "attention" status 0) 0)
       (not (file-exists-p (expand-file-name (format "%s.queued" id) (romacs-agent--marks-dir))))
       (not (condition-case nil (romacs-agent-store-queued id) (romacs-agent-store-unread t)))))

(defun romacs-agent-tools--signal-host (unit pid harness)
  "Stop the supervisor PID: its UNIT, a job systemd takes or refuses; run
detached, it, and its HARNESS when that is still its child.  Non-nil
when the stop was taken (a PID already gone is stopped)."
  (if unit
      (eql (call-process "systemctl" nil nil nil "--user" "--no-block" "stop" unit) 0)
    (let ((child (and (integerp harness) (eql (alist-get 'ppid (process-attributes harness)) pid))))
      (prog1 (or (eql (signal-process pid 'TERM) 0) (not (eql (signal-process pid 0) 0)))
        (when child (ignore-errors (signal-process harness 'TERM)))))))

(defun romacs-agent-tools--stop-host (session found)
  "Stop SESSION, not loaded, to sleep as `romacs-agent-stop' REAPED does,
its supervisor FOUND (`romacs-agent-tools--host-of'): marked reaped,
then stopped (`romacs-agent-tools--signal-host').  Non-nil once stopped,
no longer looked at; a stop refused leaves its mark as it was, and it is
looked at again, as is one that could not be asked (no systemctl)."
  (let* ((id (romacs-agent-id session))
         (before (romacs-agent--stopped-state (romacs-agent-dir session))))
    (romacs-agent--set-stopped session 'reaped)
    (if (ignore-errors (apply #'romacs-agent-tools--signal-host found))
        (progn (remhash id romacs-agent--quiet)
               (remhash id romacs-agent--settled-live)
               (romacs-agent--summary-stale id)
               t)
      (romacs-agent--set-stopped session (pcase before ('idle 'reaped) ('ended t)))
      nil)))

(defun romacs-agent-tools--time-up (manifest status)
  "Whether an unsettled unloaded session, by its MANIFEST and STATUS, has
been idle its time (`romacs-agent-reap-after' for a task, else
`romacs-agent-sleep-after'): t, nil while it is not, `none' when no
time is set for it."
  (let* ((options (gethash "options" manifest))
         (delay (if (and (hash-table-p options) (romacs-agent--value (gethash "parent" options)))
                    romacs-agent-reap-after romacs-agent-sleep-after))
         (updated (gethash "updated" status)))
    (cond ((not (numberp delay)) 'none)
          ((>= (- (float-time) (if (numberp updated) updated 0)) delay) t))))

(defun romacs-agent-tools--still-due (id dir found run)
  "Whether the unloaded session ID, recorded in DIR, is still one to stop
by its files read now, after its processes were looked at (an undo, a
relaunch or a turn may have come since): t when its supervisor is still
FOUND (`romacs-agent-tools--host-of') of the run RUN, its status idle
\(`romacs-agent-tools--dir-idle-p'), and it settled or idle its time;
`none' when it is none to stop; nil to look again later."
  (let* ((host (romacs-agent--read-json (expand-file-name "host.json" dir)))
         (manifest (romacs-agent--read-json (expand-file-name "manifest.json" dir)))
         (status (romacs-agent-tools--current-status dir host manifest)))
    (cond ((not (and status (equal (gethash "hostRun" host) run)
                     (equal (romacs-agent-tools--host-of id host manifest) found)
                     (romacs-agent-tools--dir-idle-p id status)))
           nil)
          ((romacs-agent--dir-settled-p dir manifest) t)
          (t (romacs-agent-tools--time-up manifest status)))))

(defun romacs-agent-tools--reap-host (id)
  "Stop to sleep the harness of session ID, not loaded, when its own files
say nothing goes on (`romacs-agent-tools--dir-idle-p', no shell of its at
work) and it is still due (`romacs-agent-tools--still-due'), never
loading it: `reaped' once stopped, `dead' when its supervisor no longer
runs, `kept' when it runs but is none to stop, nil while it works or its
stop was refused: looked at again."
  (let* ((dir (expand-file-name id (romacs-agent--state-root)))
         (host (romacs-agent--read-json (expand-file-name "host.json" dir)))
         (manifest (romacs-agent--read-json (expand-file-name "manifest.json" dir)))
         (found (if (file-directory-p dir) (romacs-agent-tools--host-of id host manifest) 'dead))
         (session (and (consp found) (romacs-agent--make :id id :dir dir :unit (car found)))))
    (cond ((not found) 'kept)
          ((eq found 'dead) 'dead)
          ((or (not (romacs-agent-tools--dir-idle-p id (romacs-agent-tools--current-status dir host manifest)))
               (romacs-agent-tools--working-p session))
           nil)
          (t (pcase (romacs-agent-tools--still-due id dir found (gethash "hostRun" host))
               ('t (and (romacs-agent-tools--stop-host session found) 'reaped))
               ('none 'kept))))))

(defun romacs-agent-tools--reap-unloaded ()
  "Stop to sleep each unloaded session's harness that is due
\(`romacs-agent-tools--quiet-due'), from its own files
\(`romacs-agent-tools--reap-host'); one whose supervisor ended is no
longer looked at.  Return how many are still to look at."
  (let ((watched 0))
    (dolist (id (delete-dups (append (hash-table-keys romacs-agent--quiet)
                                     (hash-table-keys romacs-agent--settled-live))))
      (pcase (if (gethash id romacs-agent--sessions) 'never
               (ignore-error romacs-agent-store-unread (romacs-agent-tools--quiet-due id)))
        ('never (remhash id romacs-agent--settled-live))
        ('nil (cl-incf watched))
        (_ (pcase (romacs-agent-tools--reap-host id)
             ('nil (cl-incf watched))
             ('dead (remhash id romacs-agent--quiet) (remhash id romacs-agent--settled-live))
             ('kept (remhash id romacs-agent--settled-live))))))
    watched))

(defun romacs-agent-tools--reap-settled (session)
  "SESSION was settled: its harness is stopped to sleep now when it is
idle, else the reaper looks at it until it is.  One not loaded is
stopped from its own files (`romacs-agent-tools--reap-host'), never
loaded for that."
  (let ((id (romacs-agent-id session)))
    (if (eq (gethash id romacs-agent--sessions) session)
        (when (romacs-agent-tools--reap-watched-p session)
          (if (romacs-agent-tools--reap-due-p session) (romacs-agent-stop session t)
            (romacs-agent-tools--reap-watch)))
      (unless (or (romacs-agent-cancelled session) (romacs-agent-stopped session)
                  (romacs-agent-tools--reap-host id))
        (puthash id t romacs-agent--settled-live)
        (romacs-agent-tools--reap-watch)))))

(defun romacs-agent-tools--let-go (session event)
  "SESSION was cancelled (EVENT, as `romacs-agent-tools--cancel' says it):
nothing it was owed or due goes on, its resume at a limit's reset, its
ends waiting for its parent and their marks."
  (when (and (eq (plist-get event :type) 'status) (equal (plist-get event :text) "cancelled")
             (romacs-agent-cancelled session))
    (romacs-agent-tools--cancel-resume session)
    (romacs-agent-mark (romacs-agent-id session) 'resume nil)
    (remhash session romacs-agent-tools--held)
    (romacs-agent-tools--drop-pending session (plist-get (romacs-agent-options session) :parent))
    (romacs-agent-tools--owed-paid session)))

(add-hook 'romacs-agent-event-functions #'romacs-agent-tools--let-go)

(defun romacs-agent-tools--owed-kept-p (dir manifest)
  "Whether the session recorded in DIR, with MANIFEST, may still owe its
parent an end: marked so, not cancelled, and its parent one that takes
them (`romacs-agent--takes-ends-p').  A settled parent's are kept: they
wait until it is brought back."
  (and (file-exists-p (expand-file-name (format "%s.owed" (file-name-nondirectory (directory-file-name dir)))
                                        (romacs-agent--marks-dir)))
       (not (file-exists-p (expand-file-name "cancelled" dir)))
       (let ((options (gethash "options" manifest)))
         (romacs-agent--takes-ends-p (and (hash-table-p options) (romacs-agent--value (gethash "parent" options)))))))

;; A task owing its parent an end is loaded as a restore runs, so it is
;; handed on (`romacs-agent-tools--wake-missed').
(add-to-list 'romacs-agent-mark-kinds (cons 'owed #'romacs-agent-tools--owed-kept-p))

;;; Going on under another instance

(defcustom romacs-agent-switch-on-limit 'lossless
  "What a session whose turn ends at its account's usage limit does:
`lossless', after `romacs-agent-switch-delay' seconds it moves to the next
account of its harness's pool with room (`romacs-agent-move-on'), its
conversation as is, and goes on there; a delegated task's parent is not
woken for that end.  nil, it stays, and a delegated task's parent is
woken with where it could go on; the chat's actions menu still moves it
by hand.  Each limit moves it once at most, never to an account
at its own limit, and only between turns: one turn's requests are never
split across accounts."
  :type '(choice (const :tag "Move to the next account with room" lossless) (const :tag "Stay" nil))
  :group 'romacs-agent)

(defcustom romacs-agent-switch-delay 30
  "Seconds a session waits at its account's limit before it moves on
\(`romacs-agent-switch-on-limit')."
  :type 'number :group 'romacs-agent)

(defun romacs-agent-tools--spent (session)
  "Journal that SESSION stays at its limit, every account of its pool
spent, and when the first resets."
  (romacs-agent--note session (romacs-mcp--object
                               "type" "handoff" "from" (romacs-agent-provider session) "to" :null
                               "why" (format "every %s account is at its limit" (romacs-agent-harness session))
                               "resets" (or (romacs-agent--earliest-reset (romacs-agent-harness session)) :null))))

(defun romacs-agent-tools--lossless-p (session)
  "Whether SESSION has an account of its own harness with room to move to."
  (and (cl-find-if (lambda (a) (plist-get a :lossless)) (romacs-agent-alternatives session)) t))

(defun romacs-agent-tools--moving-p (session)
  "The turn end SESSION waits at its usage limit from to move on, or nil
\=(`romacs-agent-tools--arm-move')."
  (plist-get (romacs-agent-limited session) :moving))

(defun romacs-agent-tools--arm-move (session)
  "SESSION, at its usage limit, moves on after `romacs-agent-switch-delay':
its `limited' says `:moving' with the turn end it waits from, and while
it does its messages wait (`romacs-agent--open-p') and so do its ends
\=(`romacs-agent-tools--wake')."
  (let ((seq (romacs-agent-done-seq session)))
    (setf (romacs-agent-limited session)
          (append (list :moving seq :moving-since (float-time))
                  (romacs-agent--without (romacs-agent-limited session) '(:moving :moving-since))))
    (run-at-time romacs-agent-switch-delay nil #'romacs-agent-tools--hand-over session seq)))

(defun romacs-agent-tools--at-limit (session)
  "SESSION waits at its usage limit, as `romacs-agent-switch-on-limit'
says: moving on, once (`romacs-agent-tools--arm-move'); with every account
spent, said and resumed at the first reset, unless that is waited for
already: its ends go to its parent."
  (cond ((romacs-agent-tools--moving-p session))
        ((romacs-agent-tools--lossless-p session) (romacs-agent-tools--arm-move session))
        ((not (romacs-agent-resume-time session))
         (romacs-agent-tools--spent session)
         (romacs-agent-tools--schedule-resume session))))

(defun romacs-agent-tools--switch-on-limit (session event)
  "SESSION's turn ended at its account's usage limit (EVENT): it waits
there (`romacs-agent-tools--at-limit')."
  (when (and (plist-get event :limit) (not (romacs-agent-settled-p session))
             ;; A live end: one replayed is seen to as its replay ends.
             (romacs-agent-caught-up session)
             (eq romacs-agent-switch-on-limit 'lossless))
    (romacs-agent-tools--at-limit session)))

(defun romacs-agent-tools--hand-over (session seq)
  "Move SESSION on, still waiting at its limit from turn end SEQ; with a
selection pending, once that is in effect, waiting at most
`romacs-agent-start-deadline' since the wait began; with no account left,
say so: its end then goes to its parent as it would have."
  ;; A session no longer the one loaded (a load replaced it) is not this
  ;; one's to move or wake: the one loaded waits for its own.
  (when (and (eql (romacs-agent-tools--moving-p session) seq)
             (eq (romacs-agent-loaded (romacs-agent-id session)) session))
    (cond ((or (romacs-agent-cancelled session) (romacs-agent-settled-p session))
           (romacs-agent-tools--not-moved session nil))
          ;; One asked meanwhile (romacs_task_switch, or a move a restart
          ;; cut): it decides first, unless it never comes to it.
          ((romacs-agent-pending-selection session)
           (if (< (- (float-time) (or (plist-get (romacs-agent-limited session) :moving-since) 0))
                  romacs-agent-start-deadline)
               (run-at-time romacs-agent-switch-delay nil #'romacs-agent-tools--hand-over session seq)
             (romacs-agent-tools--withdraw-move session)
             (romacs-agent-tools--not-moved session "Its move to another account did not take effect")))
          ((not (romacs-agent-tools--lossless-p session))
           (romacs-agent-tools--spent session)
           (romacs-agent-tools--schedule-resume session)
           (romacs-agent-tools--not-moved session nil))
          (t (condition-case err (romacs-agent-move-on session "usage limit")
               (error (romacs-agent-tools--not-moved session (error-message-string err))))))))

(defun romacs-agent-tools--withdraw-move (session)
  "Take back the selection SESSION waits on: selected as it runs now, as
a user would (`romacs-agent-select'), a stop under way for it ends on the
account it has, so no late commit moves it after its parent was told."
  (let ((now (romacs-agent--selection session)))
    (condition-case err
        (romacs-agent-select session (plist-get now :model) (plist-get now :effort) (plist-get now :provider))
      (error (romacs-agent--raise session (list :type 'error :text (error-message-string err)))))))

(defun romacs-agent-tools--moves-again-p (limited idle asked room)
  "Whether a session its replay leaves at its usage limit waits there
again, a restart having cut that: LIMITED (`romacs-agent-limited'), IDLE,
nothing ASKED of it since, and no ROOM known back on that limit's account
\=(none known is none).  A selection pending is waited out
\=(`romacs-agent-tools--hand-over')."
  (and limited idle (not asked) (not room)))

(defun romacs-agent-tools--room-back-p (provider since)
  "Whether instance PROVIDER is known to have room again since SINCE, its
limit's time: its limit reset, or a report of room newer than that.  A
limit of unknown time (kept by an older Romacs) knows only its reset."
  (when-let* ((room (romacs-agent-room-of provider)) ((romacs-agent-room provider)))
    (let ((resets (plist-get room :resets)) (time (plist-get room :time)))
      (or (and (numberp resets) (> (float-time) resets))
          (and (numberp since) (numberp time) (> time since))))))

(defun romacs-agent-tools--limit-caught-up (session)
  "SESSION's replay is over: still at its usage limit as a restart left it,
it waits there (`romacs-agent-tools--at-limit'); else the ends it held
from its parent while it replayed go on (`romacs-agent-tools--wake-replayed')."
  (when (and (romacs-agent--live-p session)
             (eq romacs-agent-switch-on-limit 'lossless) (not (romacs-agent-settled-p session))
             (romacs-agent-tools--moves-again-p
              (romacs-agent-limited session) (eq (romacs-agent-state session) 'idle)
              (> (or (romacs-agent-input-seq session) 0) (romacs-agent-done-seq session))
              (romacs-agent-tools--room-back-p (plist-get (romacs-agent-limited session) :provider)
                                               (plist-get (romacs-agent-limited session) :time))))
    (romacs-agent-tools--at-limit session))
  (romacs-agent-tools--wake-replayed session))

(add-hook 'romacs-agent-caught-up-functions #'romacs-agent-tools--limit-caught-up)

(defun romacs-agent-tools--wake-replayed (session)
  "The turn ends SESSION, a delegated task, held from its parent while it
replayed go on (`romacs-agent-tools--wake'): its replay over, or cut.
With none, its `owed' mark, kept while its ends were not known, goes
when nothing is owed (`romacs-agent-tools--owed-paid')."
  (when (plist-get (romacs-agent-options session) :parent)
    (if (romacs-agent-tools--unhanded session) (romacs-agent-tools--wake session)
      (romacs-agent-tools--owed-paid session))))

(add-hook 'romacs-agent-replay-aborted-functions #'romacs-agent-tools--wake-replayed)

(defun romacs-agent-tools--limit-loaded (session _manifest)
  "SESSION, loaded at its usage limit with a move to another account still
pending (a restart cut it), waits for it as a live move does: its ends
held, for a bounded time (`romacs-agent-tools--arm-move')."
  (let ((switch (romacs-agent-pending-selection session)))
    (when (and (romacs-agent-limited session) (not (romacs-agent-tools--moving-p session))
               (eq romacs-agent-switch-on-limit 'lossless)
               (plist-get switch :provider) (not (equal (plist-get switch :provider) (romacs-agent-provider session)))
               (not (romacs-agent-settled-p session)) (not (romacs-agent-cancelled session)))
      (romacs-agent-tools--arm-move session))))

(add-hook 'romacs-agent-loaded-functions #'romacs-agent-tools--limit-loaded)

;;; Resuming at a limit's reset

(defcustom romacs-agent-resume-at-reset t
  "Whether a session stopped at its limit, with no account of its pool
left with room, goes on by itself once the first of their limits resets
\(plus `romacs-agent-resume-margin'), on the first account with room."
  :type 'boolean :group 'romacs-agent)

(defcustom romacs-agent-resume-margin 60
  "Seconds after a limit's reported reset a session resumes at."
  :type 'number :group 'romacs-agent)

(defvar romacs-agent-tools--resumes (make-hash-table :test #'eq :weakness 'key)
  "Each session waiting to resume to (TIME . TIMER).")

(defvar romacs-agent-tools--resets-used (make-hash-table :test #'eq :weakness 'key)
  "Each session to the reset its last resume was scheduled for: another
needs a newer one reported, so a limit that stays never schedules again.")

(defun romacs-agent-resume-time (session)
  "When SESSION resumes by itself at its limit's reset, or nil; for a
session made from its row (`romacs-agent-index-session'), as the row
says."
  (or (car (gethash session romacs-agent-tools--resumes))
      (plist-get (romacs-agent-options session) :resume-at)))

(defun romacs-agent-tools--keep-resume (session time)
  "Record in SESSION's manifest that it resumes at TIME (nil: no longer):
its own record, written as asked, so a restarted server arms it again."
  ;; Marked before it is kept, unmarked after: a stop between leaves a mark
  ;; too many, never a resume unmarked.
  (when time (romacs-agent-mark (romacs-agent-id session) 'resume t))
  (romacs-agent--manifest-put session "resumeAt" (or time :null))
  (unless time (romacs-agent-mark (romacs-agent-id session) 'resume nil)))

(defun romacs-agent-tools--put-resume (session pending)
  "Make PENDING, (TIME . TIMER) or nil for none, SESSION's resume at its
limit's reset (`romacs-agent-tools--resumes'): its summary's
`romacs-agent-resume-time' follows."
  (if pending (puthash session pending romacs-agent-tools--resumes) (remhash session romacs-agent-tools--resumes))
  (romacs-agent--summary-stale (romacs-agent-id session)))

(defun romacs-agent-tools--arm-resume (session time)
  (unless (romacs-agent-settled-p session)
    (romacs-agent-tools--put-resume
     session (cons time (run-at-time (max 1 (- time (float-time))) nil #'romacs-agent-tools--resume session time)))
    (romacs-agent--changed session)))

(defun romacs-agent-tools--schedule-resume (session)
  "SESSION waits at its limit, every account spent: it resumes by itself
at the earliest reset plus the margin, journaled, unless that is unknown
or `romacs-agent-resume-at-reset' is off."
  (when-let* (((and romacs-agent-resume-at-reset (not (romacs-agent-settled-p session))
                    (not (romacs-agent-resume-time session))))
              (resets (romacs-agent--earliest-reset (romacs-agent-harness session)))
              ((> resets (gethash session romacs-agent-tools--resets-used 0))))
    (puthash session resets romacs-agent-tools--resets-used)
    (let ((time (max (+ resets romacs-agent-resume-margin) (+ (float-time) romacs-agent-switch-delay))))
      (romacs-agent-tools--arm-resume session time)
      (romacs-agent-tools--keep-resume session time)
      (romacs-agent--note session (romacs-mcp--object "type" "resume" "state" "scheduled" "at" time)))))

(defun romacs-agent-tools--cancel-resume (session &optional why)
  "SESSION no longer resumes by itself; WHY, when given, is journaled."
  (when-let* ((pending (gethash session romacs-agent-tools--resumes)))
    (cancel-timer (cdr pending))
    (romacs-agent-tools--put-resume session nil)
    (romacs-agent-tools--keep-resume session nil)
    (when why (romacs-agent--note session (romacs-mcp--object "type" "resume" "state" "cancelled" "why" why)))
    (romacs-agent--changed session)))

(defun romacs-agent-tools--resume (session time)
  "SESSION's resume at TIME is due: still stopped at its limit, it goes on
under the first account of its pool with room, first of what waits
\=(`romacs-agent--limit-continuation'); else nothing.
An account still spent (its report not yet renewed) waits for the next
reset, once."
  (cond
   ((not (equal (romacs-agent-resume-time session) time)))
   ;; Turned off since: forgotten.
   ((or (not romacs-agent-resume-at-reset) (romacs-agent-settled-p session))
    (romacs-agent-tools--put-resume session nil)
    (romacs-agent-tools--keep-resume session nil))
   ;; Its journal still replaying: what it is at is not yet known.
   ((and (process-live-p (romacs-agent-connection session)) (not (romacs-agent-caught-up session)))
    (romacs-agent-tools--arm-resume session time))
   (t
    (romacs-agent-tools--put-resume session nil)
    (romacs-agent-tools--keep-resume session nil)
    (when (and (eq (romacs-agent-loaded (romacs-agent-id session)) session) (not (romacs-agent-cancelled session))
               (not (romacs-agent-stopped session)) (romacs-agent-limited session)
               (<= (or (romacs-agent-input-seq session) 0) (romacs-agent-done-seq session)))
      (let ((target (romacs-agent-pool-pick (romacs-agent-harness session))))
        (if (not (and target (romacs-agent-room (plist-get target :name))))
            (romacs-agent-tools--schedule-resume session)
          (romacs-agent--note session (romacs-mcp--object "type" "resume" "state" "fired" "on" (plist-get target :name)))
          (if (equal (plist-get target :name) (romacs-agent-provider session))
              ;; An ended harness, resumed to take it.
              (romacs-agent--admit (romacs-agent--continue session)
                                   (romacs-agent--limit-continuation (plist-get target :name) (plist-get target :name)
                                                                     (romacs-agent-done-seq session))
                                   t)
            (romacs-agent-move-on session "limit reset"))))))))

(defun romacs-agent-tools--rearm-resume (session manifest)
  "SESSION, loaded by a new server, resumes at the time its MANIFEST
kept, if any; with `romacs-agent-resume-at-reset' off, that is forgotten."
  (when-let* ((time (gethash "resumeAt" manifest)) ((numberp time)))
    (if (and romacs-agent-resume-at-reset (not (romacs-agent-settled-p session)))
        (romacs-agent-tools--arm-resume session time)
      (romacs-agent-tools--keep-resume session nil))))

(add-hook 'romacs-agent-loaded-functions #'romacs-agent-tools--rearm-resume)

(defun romacs-agent-tools--room-back (provider)
  "Instance PROVIDER has room again before the reset sessions wait for:
each waiting to resume on its harness's pool resumes now."
  (let ((harness (plist-get (cl-find provider (romacs-agent-instances) :key (lambda (i) (plist-get i :name))
                                     :test #'equal)
                            :harness))
        (due nil))
    (maphash (lambda (session pending)
               (when (eq (romacs-agent-harness session) harness) (push (cons session (car pending)) due)))
             romacs-agent-tools--resumes)
    (pcase-dolist (`(,session . ,time) due)
      (cancel-timer (cdr (gethash session romacs-agent-tools--resumes)))
      ;; Its reset not reached: a limit there again waits for it again.
      (remhash session romacs-agent-tools--resets-used)
      (condition-case err
          (romacs-agent-tools--resume session time)
        ;; It waits on as it did, its own failure said.
        (error (unless (romacs-agent-settled-p session)
                 (romacs-agent-tools--arm-resume session time)
                 ;; Kept as it can be: the others still go on.
                 (ignore-errors (romacs-agent-tools--keep-resume session time)))
               (message "Resuming %s: %s" (romacs-agent-id session) (error-message-string err)))))))

(add-hook 'romacs-agent-room-functions #'romacs-agent-tools--room-back)

(defun romacs-agent-tools--not-moved (session why)
  "SESSION stays where its limit stopped it, WHY when said: no longer
`:moving', its messages go, and its end goes to its parent."
  (when-let* ((limited (romacs-agent-limited session)))
    (setf (romacs-agent-limited session) (romacs-agent--without limited '(:moving :moving-since))))
  (when why (romacs-agent--raise session (list :type 'status :text why)))
  (romacs-agent-tools--wake session)
  (romacs-agent--dispatch-soon session))

(defun romacs-agent-tools--moved (session from to limited &optional kept)
  "SESSION, at its usage limit LIMITED, was put on another account: moved
off FROM, the ends from the one its move waited from (else its last, a
move a restart applied) are answered by its going on, handed on to no
one, and kept so once its continuation is (KEPT, as
`romacs-agent-moved-functions' says); not (TO is FROM), it stays
\=(`romacs-agent-tools--not-moved')."
  (if (equal to from) (romacs-agent-tools--not-moved session nil)
    ;; Every end from the limit on, not the newest alone: a limit reported
    ;; again (a duplicate completion) ends a turn too, and the turn going on
    ;; answers them all.  Those there now: the going on's own come later.
    (let* ((from-seq (or (plist-get limited :moving) (romacs-agent-done-seq session)))
           (seqs (cl-loop for end in (romacs-agent-ends session) when (>= (car end) from-seq) collect (car end))))
      (dolist (seq seqs) (romacs-agent-tools--answer session seq t))
      ;; Written only once the continuation is kept: a stop before that
      ;; leaves the end to its parent, never neither.
      (funcall (or kept (lambda (then) (funcall then '(ok nil))))
               (lambda (answer)
                 (when (eq (car answer) 'ok)
                   (dolist (seq seqs) (romacs-agent-tools--write-answered session seq))
                   (romacs-agent-tools--owed-paid session)))))))

(add-hook 'romacs-agent-moved-functions #'romacs-agent-tools--moved)

(defun romacs-agent-tools--limit-on-event (session event)
  (pcase (plist-get event :type)
    ('done (romacs-agent-tools--switch-on-limit session event))
    ;; A message after the limit: a resume is not its (none goes while it
    ;; moves).  Its turn may end at the limit again: that end schedules a
    ;; resume anew, the reset not yet used by one that fired.
    ('input (when (and (romacs-agent-caught-up session) (not (romacs-agent-pending-selection session)))
              (when (romacs-agent-resume-time session) (remhash session romacs-agent-tools--resets-used))
              (romacs-agent-tools--cancel-resume session "a message came")))
    ('settled
     (when (romacs-agent-settled-p session)
       (romacs-agent-tools--cancel-resume session)
       (when (romacs-agent-tools--moving-p session)
         (romacs-agent-tools--not-moved session nil))))))

(add-hook 'romacs-agent-event-functions #'romacs-agent-tools--limit-on-event)

;; A session due to resume when its limit resets is loaded as a restore
;; runs, so its resume is set again.  With `romacs-agent-resume-at-reset'
;; off none is set at a load (`romacs-agent-tools--rearm-resume'): its
;; mark goes, never loading it, and its manifest keeps the time.
(add-to-list 'romacs-agent-mark-kinds
             (cons 'resume (lambda (dir manifest) (and romacs-agent-resume-at-reset
                                                       (numberp (gethash "resumeAt" manifest))
                                                       (not (file-exists-p (expand-file-name "cancelled" dir)))
                                                       (not (romacs-agent--dir-settled-p dir manifest))))))

(provide 'romacs-agent-reap)
;;; romacs-agent-reap.el ends here

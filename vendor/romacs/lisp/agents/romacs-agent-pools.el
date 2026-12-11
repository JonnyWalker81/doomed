;;; romacs-agent-pools.el --- Account pools, usage limits, and sign-in state -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Per-instance usage-limit tracking, spent-account polling, sign-in
;; refusal records, and harness account pools.

;;; Code:

(require 'cl-lib)
(require 'seq)
(require 'romacs-agent)
(require 'romacs-agent-usage)
(require 'romacs-mcp)

;;; Room on an instance, and pools of them

(defvar romacs-agent--room (make-hash-table :test #'equal)
  "An instance's name to what is known of its account's usage limits
\(`romacs-agent-usage': its windows, when they were checked, whether
they can be asked now).  Kept on disk (`romacs-agent--room-file') as
what a restart needs changes (`romacs-agent-usage-gist'): a restarted
server knows which accounts are spent, and how full each window was.")

(defvar romacs-agent--room-loaded nil
  "Whether `romacs-agent--room' holds what was kept on disk.")

(defun romacs-agent--room-file ()
  (expand-file-name "room.eld" (romacs-agent--state-root)))

(defun romacs-agent--room-entry-p (entry)
  "Whether ENTRY, of the kept room file, is an instance's limits: its name
and a plist whose :time is a number, its :resets one or none."
  (and (consp entry) (stringp (car entry)) (proper-list-p (cdr entry))
       (numberp (plist-get (cdr entry) :time))
       (let ((resets (plist-get (cdr entry) :resets))) (or (null resets) (numberp resets)))))

(defun romacs-agent--room-kept ()
  "The limits kept in the room file, (NAME . LIMITS) each, those an older
Romacs kept in the shape of now (`romacs-agent-usage-upgrade'): what is
not an entry (`romacs-agent--room-entry-p') is not known, skipped."
  (let ((kept (ignore-errors (with-temp-buffer (insert-file-contents (romacs-agent--room-file))
                                               (read (current-buffer))))))
    (and (proper-list-p kept)
         (mapcar (lambda (entry) (cons (car entry) (romacs-agent-usage-upgrade (cdr entry))))
                 (cl-remove-if-not #'romacs-agent--room-entry-p kept)))))

(defun romacs-agent--room-table ()
  "`romacs-agent--room', its kept limits read once."
  (unless romacs-agent--room-loaded
    (setq romacs-agent--room-loaded t)
    (pcase-dolist (`(,name . ,room) (romacs-agent--room-kept))
      (unless (gethash name romacs-agent--room) (puthash name room romacs-agent--room)))
    ;; Kept spent: they may have room by now, asked soon.
    (romacs-agent--room-watch 10))
  romacs-agent--room)

(defun romacs-agent--room-get (provider)
  "What `romacs-agent--room' knows of instance PROVIDER's limits, in the
shape of now: one an older Romacs left in this editor's table, its Lisp
loaded again since, too (`romacs-agent-usage-upgrade')."
  (romacs-agent-usage-upgrade (gethash provider (romacs-agent--room-table))))

(defun romacs-agent--with-lock (file function)
  "Call FUNCTION holding FILE's lock, a directory FILE.lock made atomically,
so one process at a time reads, merges and replaces FILE.  Held by
another, FUNCTION is tried again shortly, never run without the lock and
never waited for on the command loop; a lock older than 10 s is a crashed
writer's, taken over."
  (let ((lock (concat file ".lock")))
    (if (romacs-agent--take-lock lock)
        (unwind-protect (funcall function) (ignore-errors (delete-directory lock)))
      (run-at-time 0.2 nil #'romacs-agent--with-lock file function))))

(defun romacs-agent--take-lock (lock)
  "Take LOCK, a directory made atomically, its parent made first; one
older than 10 s is a crashed writer's, taken over.  Whether it was got."
  (make-directory (file-name-directory lock) t)
  (let ((made (file-attribute-modification-time (file-attributes lock))))
    (when (and made (> (float-time (time-since made)) 10)) (ignore-errors (delete-directory lock))))
  (condition-case nil (progn (make-directory lock) t) (file-already-exists nil)))

(defun romacs-agent--room-merged (mine theirs)
  "An account's limits MINE (this server's) and THEIRS (another's, read
from disk) as one: the newer checked, mine when as new."
  (if (and theirs (or (null mine) (> (plist-get theirs :time) (plist-get mine :time)))) theirs mine))

(defun romacs-agent--keep-room ()
  "Write `romacs-agent--room' to its file, merged with what another server
wrote there meanwhile, under its lock: each account's newer limits win."
  (romacs-agent--with-lock (romacs-agent--room-file) #'romacs-agent--merge-room))

(defun romacs-agent--merge-room ()
  (let ((file (romacs-agent--room-file)) (rows nil))
    (pcase-dolist (`(,name . ,room) (romacs-agent--room-kept))
      (puthash name (romacs-agent--room-merged (romacs-agent-usage-upgrade (gethash name romacs-agent--room)) room)
               romacs-agent--room))
    (maphash (lambda (name room) (push (cons name room) rows)) romacs-agent--room)
    (make-directory (file-name-directory file) t)
    (let ((temporary (make-temp-file (expand-file-name "room-" (file-name-directory file)) nil ".tmp")))
      (with-temp-file temporary (prin1 rows (current-buffer)))
      (rename-file temporary file t))))

(defvar romacs-agent-room-functions nil
  "Functions called with an instance's name once a report gives it room
again, after it was at its limit: what waits for its reset goes on.")

(defvar romacs-agent-limits-functions nil
  "Functions called with an instance's name once what is known of its
account's limits changes (`romacs-agent-note-room'): a view of them
draws again.")

(defun romacs-agent--note-room (session event)
  "Keep EVENT, a `rate-limit' report of SESSION's harness, as its
instance's (`romacs-agent-note-room')."
  (romacs-agent-note-room (romacs-agent-provider session) event))

(defun romacs-agent-refuses-account-p (event)
  "Whether EVENT, a turn's `rate-limit' report, says its account refuses
requests: rejected at a window of the account's own, one it reports
\(its :windows), as what is kept of it then has no room
\(`romacs-agent-room'); not at its overage's, nor a model's own window,
which refuse only the models they limit."
  (and (eq (plist-get event :status) 'rejected)
       (not (string-match-p "overage" (format "%s" (plist-get event :window))))
       (assoc (plist-get event :window) (plist-get event :windows))
       t))

(defun romacs-agent-note-room (provider event)
  "Fold EVENT, a `rate-limit' report of instance PROVIDER's usage, into
what is known of its limits (`romacs-agent-usage-apply'), unless it is
older: a replay reports the past too.  An instance it gives room again
runs `romacs-agent-room-functions'; any change runs
`romacs-agent-limits-functions'."
  (let* ((table (romacs-agent--room-table))
         (known (romacs-agent--room-get provider))
         (spent (not (romacs-agent-room provider)))
         (time (or (plist-get event :time) (float-time))))
    (when-let* ((room (romacs-agent-usage-apply known event time)))
      (puthash provider room table)
      (when (or (plist-get event :snapshot)
                (not (equal (romacs-agent-usage-gist known (float-time)) (romacs-agent-usage-gist room (float-time)))))
        (romacs-agent--keep-room))
      ;; Keeping can merge newer limits from disk before waiters wake.
      (unless (eq spent (not (romacs-agent-room provider)))
        (romacs-agent--room-watch)
        (when spent (romacs-agent--run-hook 'romacs-agent-room-functions provider)))
      (romacs-agent--run-hook 'romacs-agent-limits-functions provider))))

(defun romacs-agent--note-paused (provider why &optional asked)
  "Mark instance PROVIDER's limits as not askable now, WHY: they stay as
last checked.  ASKED, when the failed ask began (now by default): limits
checked since then are not marked."
  (romacs-agent-note-room provider (list :type 'rate-limit :paused why :time (or asked (float-time)))))

;;; Asking spent accounts again

(defcustom romacs-agent-room-check-interval 600
  "Seconds between asks of each account at its limit for its usage
\(`romacs-agent--ask-usage'), while one is: an account whose limit reset
early, or was lifted, gets room again without a turn on it.  nil never
asks; the reports turns make are then all that is known."
  :type '(choice (number :tag "Seconds") (const :tag "Never" nil))
  :group 'romacs-agent)

(defvar romacs-agent--room-timer nil
  "The timer asking the spent accounts again (`romacs-agent-check-room').")

(defvar romacs-agent--room-asking (make-hash-table :test #'equal)
  "The instances whose usage is being asked now, each to t.")

(defun romacs-agent--room-spent-instances ()
  "The enabled instances at their limit whose usage can be asked."
  (cl-remove-if-not (lambda (i) (and (plist-get i :enabled) (not (romacs-agent-room (plist-get i :name)))
                                     (let ((driver (romacs-agent--driver-of (plist-get i :harness))))
                                       (or (plist-get driver :usage) (plist-get driver :usage-request)))))
                    (romacs-agent-instances)))

(defun romacs-agent--room-watch (&optional first)
  "Ask the spent accounts again every `romacs-agent-room-check-interval'
while there is one (the first time in FIRST seconds, default that
interval); with none, stop."
  (let ((due (and romacs-agent-room-check-interval (romacs-agent--room-spent-instances))))
    (cond ((and due (not romacs-agent--room-timer))
           (setq romacs-agent--room-timer
                 (run-at-time (or first romacs-agent-room-check-interval) romacs-agent-room-check-interval
                              #'romacs-agent-check-room)))
          ((and (not due) romacs-agent--room-timer)
           (cancel-timer romacs-agent--room-timer)
           (setq romacs-agent--room-timer nil)))))

(defun romacs-agent-check-room ()
  "Ask each account at its limit for its usage now, without a turn
\(`romacs-agent--ask-usage'), so one with room again draws new work, and
what waited for its reset goes on."
  (interactive)
  (dolist (instance (romacs-agent--room-spent-instances))
    (let ((name (plist-get instance :name)))
      (unless (gethash name romacs-agent--room-asking)
        (puthash name t romacs-agent--room-asking)
        (romacs-agent--ask-usage instance (lambda (_outcome) (remhash name romacs-agent--room-asking))))))
  (romacs-agent--room-watch))

(defun romacs-agent--refresh-stale-usage (session event)
  "Poll SESSION's account usage after a live turn when its harness exposes
`:usage' but does not push `rate-limit' updates during turns."
  (when (and romacs-agent-room-check-interval
             (eq (plist-get event :type) 'done)
             (romacs-agent-caught-up session)
             (not (romacs-agent--replay-copy-p session)))
    (let* ((provider (romacs-agent-provider session))
           (instance (and provider (romacs-agent--instance provider (romacs-agent-harness session))))
           (driver (and instance (romacs-agent--driver-of (plist-get instance :harness))))
           (checked (or (plist-get (romacs-agent--room-get provider) :time) 0)))
      (when (and instance
                 (plist-get driver :usage)
                 (not (plist-get driver :usage-request))
                 (not (gethash provider romacs-agent--room-asking))
                 (>= (- (float-time) checked) romacs-agent-room-check-interval))
        (puthash provider t romacs-agent--room-asking)
        (romacs-agent--ask-usage instance (lambda (_outcome) (remhash provider romacs-agent--room-asking)))))))

(add-hook 'romacs-agent-event-functions #'romacs-agent--refresh-stale-usage)

;;; Asking an account's usage

(defun romacs-agent--usage-session (name)
  "A session of instance NAME its harness can be asked its account's
usage by: attached already (a timer attaches none), its replay over, an
idle one first; nil with none."
  (let ((ready (cl-remove-if-not
                (lambda (s) (and (equal (romacs-agent-provider s) name) (romacs-agent--live-p s)
                                 (process-live-p (romacs-agent-connection s))
                                 (romacs-agent--harness-get s :usage-request)))
                (romacs-agent-sessions))))
    (or (cl-find 'idle ready :key #'romacs-agent-state) (car ready))))

(defun romacs-agent--ask-session-usage (name)
  "Ask a session of instance NAME (`romacs-agent--usage-session') for its
account's usage, by its driver's :usage-request: its answer comes as its
`rate-limit' report.  The session asked, or nil when none could be."
  (when-let* ((session (romacs-agent--usage-session name))
              (line (funcall (romacs-agent--harness-get session :usage-request) session)))
    (romacs-agent--line session line)
    session))

(defconst romacs-agent--usage-answer-seconds 30
  "Seconds a session asked for its account's usage has to answer before
the account is asked by its harness's :usage instead.")

(defun romacs-agent--ask-harness-usage (instance answer)
  "Ask INSTANCE's usage by its harness's :usage, kept as its report
\(`romacs-agent-note-room'), or its limits marked paused with why
\(`romacs-agent--note-paused'); ANSWER as `romacs-agent--ask-usage'."
  (let* ((name (plist-get instance :name)) (harness (plist-get instance :harness))
         (usage (plist-get (romacs-agent--driver-of harness) :usage))
         (asked (float-time))
         (failed (lambda (why)
                   (with-demoted-errors "romacs-agent: marking usage paused: %S" (romacs-agent--note-paused name why asked))
                   (funcall answer (list :error why)))))
    (if (not usage)
        (funcall answer nil)
      (condition-case err
          (funcall usage (romacs-agent--home harness (plist-get instance :config-dir))
                   (lambda (report &optional why)
                     (if (not report)
                         (funcall failed (or why "not known"))
                       (with-demoted-errors "romacs-agent: keeping usage: %S" (romacs-agent-note-room name report))
                       (funcall answer (list :report report)))))
        (error (funcall failed (error-message-string err)))))))

(defun romacs-agent--ask-usage (instance answer)
  "Ask INSTANCE's usage, without a turn: of a session of it when one can
say, which needs no sign-in of Romacs's, else by its harness's :usage
\(`romacs-agent--ask-harness-usage').  ANSWER with (:asked SESSION-ID),
its report to come, the harness asked after all when none came in
`romacs-agent--usage-answer-seconds' (its session ended, say);
\(:report EVENT), kept; (:error WHY), its limits then marked paused; or
nil when its harness cannot say."
  (let ((name (plist-get instance :name)) (asked (float-time)))
    (if-let* ((session (condition-case nil (romacs-agent--ask-session-usage name) (error nil))))
        (progn
          (run-at-time romacs-agent--usage-answer-seconds nil
                       (lambda ()
                         (unless (> (or (plist-get (romacs-agent--room-get name) :time) 0) asked)
                           (romacs-agent--ask-harness-usage instance #'ignore))))
          (funcall answer (list :asked (romacs-agent-id session))))
      (romacs-agent--ask-harness-usage instance answer))))

;;; Asking every account again

(defun romacs-agent--refresh-models (instance answer)
  "Ask INSTANCE's harness for its models (`romacs-agent--probe-models');
ANSWER with its outcome, or nil when it cannot be asked now."
  (let ((answered nil))
    (cond ((process-live-p (gethash (plist-get instance :name) romacs-agent--models-probes))
           (funcall answer (list :error "being asked already")))
          ((or (romacs-agent--probe-models instance (lambda (outcome) (setq answered t) (funcall answer outcome)))
               answered))
          (t (funcall answer nil)))))

(defun romacs-agent--refresh-line (result)
  "RESULT, one account's of `romacs-agent-refresh', as a line."
  (let ((name (car result)) (usage (plist-get (cdr result) :usage)) (models (plist-get (cdr result) :models)))
    (format "%s: %s; %s" (propertize name 'face 'bold)
            (pcase usage
              (`(:report ,report)
               (let ((summary (romacs-agent-usage-summary (romacs-agent-usage-apply nil report 0) (float-time))))
                 (if (plist-get summary :window)
                     (format "usage %d%% (%s)" (round (* 100 (plist-get summary :used))) (plist-get summary :window))
                   "usage checked")))
              (`(:asked ,session) (format "usage asked of session %s" session))
              (`(:error ,why) (format "usage not known: %s" why))
              (_ "no usage to ask"))
            (pcase models
              (`(:models ,rows) (format "%d models" (length rows)))
              (`(:error ,why) (format "models not asked: %s" why))
              (_ "models not asked")))))

(defun romacs-agent--refresh-say (results)
  (message "%s" (if results (mapconcat #'romacs-agent--refresh-line results "\n") "No agent account is enabled")))

(define-obsolete-function-alias 'romacs-agent-refresh-models #'romacs-agent-refresh "0.0.22")

;;;###autoload
(defun romacs-agent-refresh (&optional done)
  "Ask every enabled account, now, what Romacs otherwise learns only from
its sessions: its usage (`romacs-agent--ask-usage'), and its models, kept
for the pickers.  For a change Romacs is not told of: a usage limit
reset or lifted, a new model.  Neither is asked on a timer.

Each harness asks without renewing the account's sign-in (its :usage and
:models-probe): one whose sign-in is due to renew says so, and its next
session renews it.  DONE, when given, is called once every answer is
in, with a list of (NAME :usage OUTCOME :models OUTCOME), an outcome
being (:report EVENT), (:asked SESSION-ID), (:models ROWS), (:error
TEXT), or nil when the harness cannot be asked; interactively, each
account's is said."
  (interactive (list #'romacs-agent--refresh-say))
  (let* ((instances (romacs-agent--enabled-instances))
         (results (mapcar (lambda (i) (list (plist-get i :name) :usage nil :models nil)) instances))
         ;; One for the asking itself: an answer that comes at once ends nothing.
         (pending 1)
         (settle (lambda () (when (and (zerop (cl-decf pending)) done) (funcall done results))))
         (answer (lambda (name key)
                   (cl-incf pending)
                   (let ((once nil))
                     (lambda (outcome)
                       (unless once
                         (setq once t)
                         (setf (plist-get (cdr (assoc name results)) key) outcome)
                         (funcall settle)))))))
    (when (called-interactively-p 'interactive)
      (message "Asking %d agent accounts..." (length instances)))
    (dolist (instance instances)
      (let ((name (plist-get instance :name)))
        (romacs-agent--ask-usage instance (funcall answer name :usage))
        (romacs-agent--refresh-models instance (funcall answer name :models))))
    (funcall settle)
    results))

(defun romacs-agent-room-of (provider)
  "What is known of instance PROVIDER's account's limits
\(`romacs-agent-usage'), with what they say of it now
\(`romacs-agent-usage-summary': :status, :window, :used, :resets), or nil
with nothing known.  While its sign-in is refused
\(`romacs-agent-sign-in-refused'), its :status is `unavailable', with
the :reason, and no reset brings it back."
  (let* ((room (romacs-agent--room-get provider))
         (summary (and room (romacs-agent-usage-summary room (float-time))))
         (reason (romacs-agent-sign-in-refused provider)))
    (when (or room reason)
      (append (if reason (list :status 'unavailable :reason reason :resets nil) summary)
              (romacs-agent--without summary '(:status :resets))
              room))))

(defun romacs-agent-room (provider)
  "Whether instance PROVIDER has room: nothing known of its limits, no
window of them full (`romacs-agent-usage-summary'), or the last of those
reset since; none while its sign-in is refused (status `unavailable')."
  (let ((room (romacs-agent-room-of provider)))
    (pcase (plist-get room :status)
      ('unavailable nil)
      ('rejected (and (plist-get room :resets) (> (float-time) (plist-get room :resets))))
      (_ t))))

;;; Instances whose sign-in is refused

;; An account whose login was refused is skipped until its user signs in
;; again or a turn on that login goes through.  Its own file, apart from
;; its usage (room.eld), read again by each editor as it changes.

(defun romacs-agent--home-stamp (harness config-dir)
  "HARNESS's credentials stamp of its configuration directory CONFIG-DIR
\(nil: its default), by its driver's :credentials-stamp: a value that
changes as its user signs in again; nil when the driver cannot say."
  (when-let* ((stamp (plist-get (romacs-agent--driver-of harness) :credentials-stamp)))
    (funcall stamp (romacs-agent--home harness config-dir))))

;; A credentials stamp is (TRUENAME . TIME): the credentials file a
;; driver names (`romacs-agent--file-stamp'), its links resolved, and its
;; modification time, exact, as (TICKS . HZ).  Two harnesses' files in one
;; directory, changed at one moment, are two logins.

(defun romacs-agent--file-stamp (file)
  "The credentials stamp of FILE, the credentials a driver keeps (its
`:credentials-stamp'): its truename and exact modification time, or nil
with none."
  (let ((truename (file-truename file)))
    (when-let* ((attributes (file-attributes truename)))
      (cons truename (time-convert (file-attribute-modification-time attributes) 1000000000)))))

(defun romacs-agent--valid-stamp-p (stamp)
  "Whether STAMP is a credentials stamp: a truename and a time (TICKS . HZ)."
  (and (consp stamp) (stringp (car stamp))
       (consp (cdr stamp)) (integerp (cadr stamp)) (integerp (cddr stamp)) (> (cddr stamp) 0)))

(defun romacs-agent--same-stamp-p (one other)
  "Whether credentials stamps ONE and OTHER are one login: the same file at
the same time.  What is no stamp (nil, malformed) is none."
  (and (romacs-agent--valid-stamp-p one) (romacs-agent--valid-stamp-p other)
       (equal (car one) (car other)) (time-equal-p (cdr one) (cdr other))))

(defun romacs-agent--time-text (time)
  "TIME, (TICKS . HZ), as a run note carries it: its nanoseconds since the
epoch, a decimal integer, exact either side of it (a JSON number rounds)."
  (number-to-string (car (time-convert time 1000000000))))

(defun romacs-agent--time-of-text (text)
  "The time TEXT says (`romacs-agent--time-text'), or nil when it says none."
  (and (stringp text) (string-match-p "\\`-?[0-9]+\\'" text)
       (cons (string-to-number text) 1000000000)))

(defun romacs-agent--credentials-stamp (instance)
  "Instance INSTANCE's credentials stamp now, of its configured directory
\(`romacs-agent--home-stamp')."
  (when-let* ((configured (romacs-agent--configured instance)))
    (romacs-agent--home-stamp (plist-get configured :harness) (plist-get configured :config-dir))))

(defun romacs-agent--sign-in-file ()
  (expand-file-name "sign-in.eld" (romacs-agent--state-root)))

(defvar romacs-agent--sign-in-cache nil
  "The sign-in file as this editor last read it: (FILE VERSION . ENTRIES),
VERSION its modification time and inode (each write a new file).")

(defun romacs-agent--sign-in-read (file)
  "FILE's entries, (INSTANCE STAMP . REASON) each, STAMP a credentials
stamp (`romacs-agent--valid-stamp-p') and REASON a string: what is not
one is skipped, so nothing read from the file can signal later."
  (let ((kept (ignore-errors (with-temp-buffer (insert-file-contents file) (read (current-buffer))))))
    (and (proper-list-p kept)
         (cl-remove-if-not (lambda (entry) (and (consp entry) (stringp (car entry)) (consp (cdr entry))
                                                (romacs-agent--valid-stamp-p (cadr entry)) (stringp (cddr entry))))
                           kept))))

(defun romacs-agent--sign-in-entries ()
  "The refused sign-ins, as every editor has written them: the file read
again whenever it changed since this editor last read it."
  (let* ((file (romacs-agent--sign-in-file))
         (attributes (file-attributes file))
         (version (and attributes (cons (file-attribute-modification-time attributes)
                                        (file-attribute-inode-number attributes)))))
    (unless (and (equal (car romacs-agent--sign-in-cache) file) (equal (cadr romacs-agent--sign-in-cache) version))
      (setq romacs-agent--sign-in-cache (cons file (cons version (and version (romacs-agent--sign-in-read file))))))
    (cddr romacs-agent--sign-in-cache)))

(defun romacs-agent-sign-in-refused (instance)
  "Why instance INSTANCE's sign-in is refused, or nil: its login was
refused, and is the one it has now (its credentials stamp the refused
one's)."
  (when-let* ((entry (assoc instance (romacs-agent--sign-in-entries)))
              ((romacs-agent--same-stamp-p (cadr entry) (romacs-agent--credentials-stamp instance))))
    (cddr entry)))

(defconst romacs-agent--sign-in-wait 0.2
  "Seconds a sign-in write waits for another editor's to end.  Each holds
the lock for one read and one write of a file of a line or two, a few
milliseconds; waited for on the command loop, it is bounded below what a
user notices.  Not got by then, the observation is dropped: the next
launch or turn on that login says it again.")

(defun romacs-agent--sign-in-update (instance function)
  "Make INSTANCE's entry FUNCTION's of it ((STAMP . REASON), or nil for
none) in the sign-in file as it is now, holding its lock, waited for at
most `romacs-agent--sign-in-wait' seconds, the file replaced whole.  The
lock not got by then, nothing is written."
  (let* ((file (romacs-agent--sign-in-file)) (lock (concat file ".lock"))
         (deadline (+ (float-time) romacs-agent--sign-in-wait)) (held nil))
    (while (and (not (setq held (romacs-agent--take-lock lock))) (< (float-time) deadline))
      (sleep-for 0.01))
    (when held
      (unwind-protect
          (let* ((entries (romacs-agent--sign-in-read file))
                 (old (cdr (assoc instance entries)))
                 (new (funcall function old)))
            (unless (equal old new)
              (setq entries (append (and new (list (cons instance new)))
                                    (cl-remove instance entries :key #'car :test #'equal)))
              (let ((temporary (make-temp-file (expand-file-name "sign-in-" (file-name-directory file)) nil ".tmp")))
                (with-temp-file temporary (prin1 entries (current-buffer)))
                (rename-file temporary file t))
              (setq romacs-agent--sign-in-cache nil)))
        (ignore-errors (delete-directory lock))))))

(defun romacs-agent-sign-in-refuse (instance stamp reason)
  "Instance INSTANCE refused the login of credentials STAMP, for REASON:
skipped (`romacs-agent-room') while that login is its own.  Kept only
while it still is, as the lock is held: a login made since says nothing
of this one's refusal."
  (romacs-agent--sign-in-update
   instance (lambda (old)
              (if (romacs-agent--same-stamp-p stamp (romacs-agent--credentials-stamp instance))
                  (cons stamp (or reason "sign-in refused"))
                old))))

(defun romacs-agent-sign-in-holds (instance stamp)
  "A turn on instance INSTANCE with the login of credentials STAMP went
through: a refusal of that login is kept no more."
  (when (assoc instance (romacs-agent--sign-in-entries))
    (romacs-agent--sign-in-update
     instance (lambda (old) (unless (romacs-agent--same-stamp-p (car old) stamp) old)))))

(defcustom romacs-agent-pools nil
  "Each harness's accounts in the order new work draws on them: an alist
of (HARNESS NAME...), each NAME an instance of `romacs-agent-providers'
\(T3 Code's among them), where accounts are defined.  A harness not
listed pools its enabled instances in their order there.  A harness
where an instance is asked for (the symbol `claude'; \"claude\" in an
agent's tool call) means its pool: the first account with room
\(`romacs-agent-pool-pick'); an instance's name pins it."
  :type '(alist :key-type symbol :value-type (repeat string))
  :group 'romacs-agent)

(defun romacs-agent-pool (harness)
  "HARNESS's enabled instances, in its pool's order (`romacs-agent-pools')."
  (let ((instances (cl-remove-if-not (lambda (i) (and (plist-get i :enabled) (eq (plist-get i :harness) harness)))
                                     (romacs-agent-instances)))
        (order (alist-get harness (romacs-agent--here :pools romacs-agent-pools))))
    (if (null order) instances
      (delq nil (mapcar (lambda (name) (cl-find name instances :key (lambda (i) (plist-get i :name)) :test #'equal))
                        order)))))

(defun romacs-agent-pool-name (name)
  "NAME, a provider an agent's tool call names, as `romacs-agent-start'
takes it: a harness's name (\"claude\") its pool, the symbol; any other
an instance's name, as it is."
  (let ((harness (and (stringp name) (intern-soft name))))
    (if (and harness (gethash harness romacs-agent--driver-table)) harness name)))

(defun romacs-agent-pool-pick (harness &optional except)
  "The instance new work of HARNESS draws on: the first of its pool with
room, but EXCEPT; with none, the one whose limit resets first; nil when
every one's sign-in is refused (`romacs-agent-sign-in-refused')."
  (let ((pool (cl-remove except (romacs-agent-pool harness) :key (lambda (i) (plist-get i :name)) :test #'equal)))
    (or (cl-find-if (lambda (i) (romacs-agent-room (plist-get i :name))) pool)
        (car (sort (copy-sequence (cl-remove 'unavailable pool
                                             :key (lambda (i) (plist-get (romacs-agent-room-of (plist-get i :name)) :status))))
                   (lambda (a b) (< (or (plist-get (romacs-agent-room-of (plist-get a :name)) :resets) most-positive-fixnum)
                                    (or (plist-get (romacs-agent-room-of (plist-get b :name)) :resets) most-positive-fixnum))))))))

(defun romacs-agent-alternatives (session)
  "The enabled instances SESSION could go on under, with room
\(`romacs-agent--alternatives')."
  (romacs-agent--alternatives (romacs-agent-harness session) (romacs-agent-provider session)))

(defun romacs-agent--alternatives (harness provider)
  "The enabled instances a session of HARNESS on instance PROVIDER could go
on under, with room: of its harness first, in its pool's order (the same
conversation moves), then the others (a handoff), each a plist of
:provider and :lossless."
  (cl-loop for i in (append (romacs-agent-pool harness)
                            (cl-remove-if (lambda (i) (or (not (plist-get i :enabled)) (eq (plist-get i :harness) harness)))
                                          (romacs-agent-instances)))
           unless (or (equal (plist-get i :name) provider)
                      (not (romacs-agent-room (plist-get i :name))))
           collect (list :provider (plist-get i :name) :lossless (eq (plist-get i :harness) harness))))

(defvar romacs-agent-moved-functions nil
  "Functions called with a session at its usage limit, the account a
selection moved it from, the one it runs on, the limit it was at
\=(`romacs-agent-limited') and KEPT, once the selection is in effect: the
two accounts are the same when the move did not take effect.  KEPT, nil
when no continuation was made, is a function of THEN, which it calls
with the answer of the continuation's write (`romacs-agent--keep-item')
once that is kept.")

(defun romacs-agent--earliest-reset (harness)
  "When the first of HARNESS's spent accounts gets room again, or nil."
  (let ((resets (delq nil (mapcar (lambda (i) (plist-get (romacs-agent-room-of (plist-get i :name)) :resets))
                                  (romacs-agent-pool harness)))))
    (and resets (apply #'min resets))))

(defun romacs-agent-move-on (session &optional why)
  "Move SESSION, its conversation as is, to the next account of its pool
with room (`romacs-agent-alternatives'), from its next turn on, journaling
the move and WHY (default: asked).  Once it takes effect, a session whose
last turn stopped at its limit is told to go on there.  Return the
account; with none, a `user-error' saying when the first resets."
  (let* ((harness (romacs-agent-harness session))
         (target (or (plist-get (cl-find-if (lambda (a) (plist-get a :lossless)) (romacs-agent-alternatives session))
                                :provider)
                     (let ((resets (romacs-agent--earliest-reset harness)))
                       (user-error "Every %s account is at its limit%s" harness
                                   (if resets (format-time-string ": the first resets at %a %H:%M" resets) "")))))
         (from (romacs-agent-provider session))
         (room (romacs-agent-room-of from))
         (wanted (romacs-agent--wanted session)))
    ;; The same move asked again while it is pending: nothing new.
    (unless (equal (plist-get wanted :provider) target)
      (romacs-agent--note session (romacs-mcp--object "type" "handoff" "from" from "to" target "why" (or why "asked")
                                                      "window" (or (plist-get room :window) :null)
                                                      "resets" (or (plist-get room :resets) :null)))
      (romacs-agent-select session (plist-get wanted :model) (plist-get wanted :effort) target))
    target))

(defun romacs-agent--moved (session from to limited)
  "SESSION's selection of another account is in effect: it left FROM for
TO, or stayed (TO is FROM).  LIMITED, the limit its last turn stopped at
\=(nil: none), is told to `romacs-agent-moved-functions'; moved, the turn
goes on there first, before anything waiting, as its harness comes back
\=(`romacs-agent--go-on').  Those are told at once, with when that
continuation is kept (`romacs-agent--enqueue-kept'), nil when none is made."
  (when limited
    (let ((item (romacs-agent--limit-continuation from to (romacs-agent-done-seq session))))
      (romacs-agent--run-hook
       'romacs-agent-moved-functions session from to limited
       (unless (or (equal to from) (not (romacs-agent--goes-on-p session))
                   ;; Made already, a move a stop cut done again: the same one.
                   (cl-find (romacs-agent-item-id item) (romacs-agent-queue session)
                            :key #'romacs-agent-item-id :test #'equal))
         (prog1 (romacs-agent--enqueue-kept session item)
           (run-at-time 0 nil #'romacs-agent--go-on session)))))))

(provide 'romacs-agent-pools)
;;; romacs-agent-pools.el ends here

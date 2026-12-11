;;; romacs-agent-delegate.el --- Task delegation, messaging, and queries -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Task delegation, worktree isolation, inter-session messaging and reply
;; routing, task record projection and prefix resolution, task listing,
;; switching, renewal, cancellation, and interactive adoption commands.

;;; Code:
(require 'cl-lib)
(require 'seq)
(require 'romacs-mcp)
(require 'romacs-agent)
(require 'romacs-agent-summary)
(require 'romacs-agent-index)
(require 'romacs-agent-worktree)
(require 'romacs-agent-renew)
(require 'romacs-agent-issues)
(require 'romacs-agent-task-read)
(require 'romacs-agent-wake)

;;; Delegation (T3 Code's delegate_task, task_status, task_cancel)
;;
;; A session delegates a task to a child session under any instance of any
;; harness: `wait' answers when the child's turn ends (deferred: the editor
;; keeps running), `async' answers at once and wakes the parent with the
;; child's result when it ends, as T3 Code wakes a parent thread.  A wake
;; is sent once per child turn: the child's directory records the journal
;; seq last delivered once the parent's harness has it (`woken'), and each
;; end a `wait' answered with (`answered'), so a server restarted meanwhile
;; delivers what it missed, and a replay never repeats one.

(defun romacs-agent-tools--caller ()
  "The id of the session calling the current tool, or nil."
  (let ((peer (plist-get romacs-mcp--active :peer)))
    (and (processp peer) (process-get peer 'romacs-agent-session))))

(defun romacs-agent-tools--running-next (summary)
  "What a caller is told to do about the task SUMMARY says, still running."
  (pcase (romacs-agent-summary-wake-rule summary)
    ("none" "It will not wake you: read its result with romacs_task_status when you need it.")
    ("failure" "Only its failure wakes you, so end your turn now: do not wait on it or poll it.")
    ("all" "You are woken once every task you delegated with wake all has ended, so end your turn now: do not wait or poll.")
    (_ "Its end wakes you with its result, so end your turn now: do not wait on it or poll it.")))

(defun romacs-agent-tools--task (summary)
  "The session SUMMARY says (`romacs-agent-summary') as a task record, with
what it does now (`romacs-agent-task-read-progress'); one still running
says what to do next, and one whose plan offer waits on its user says so
\(planOffered)."
  (let* ((null (lambda (v) (or v :null)))
         (status (romacs-agent-tools--status summary))
         (task (romacs-mcp--object
                "taskId" (romacs-agent-summary-id summary) "status" status
                "state" (symbol-name (romacs-agent-summary-state summary)) "title" (romacs-agent-summary-title summary)
                "provider" (romacs-agent-summary-provider summary)
                "harness" (symbol-name (romacs-agent-summary-harness summary))
                "model" (funcall null (or (romacs-agent-summary-model summary)
                                          (romacs-agent-summary-requested-model summary)))
                "role" (funcall null (romacs-agent-summary-role summary))
                "parent" (funcall null (romacs-agent-summary-parent summary))
                "turns" (romacs-agent-summary-turns summary) "result" (funcall null (romacs-agent-summary-reply summary))
                "cost" (funcall null (romacs-agent-summary-cost summary))
                "cwd" (funcall null (romacs-agent-summary-cwd summary))
                "conversation" (romacs-agent-summary-conversation summary)
                "worktree" (funcall null (romacs-agent-summary-worktree summary))
                "branch" (funcall null (romacs-agent-summary-branch summary))
                "pendingApproval" (if (> (romacs-agent-summary-waiting-count summary) 0) t :false)
                "limit" (romacs-agent-tools--limit-object summary)
                "next" (if (equal status "running") (romacs-agent-tools--running-next summary) :null))))
    (when (romacs-agent-summary-plan-offer-waits summary) (puthash "planOffered" t task))
    (maphash (lambda (key value) (puthash key value task)) (romacs-agent-task-read-progress summary))
    task))

(defconst romacs-agent-tools--ack-keys
  '("taskId" "status" "state" "title" "provider" "harness" "model" "worktree" "branch" "limit" "next"
    "planOffered")
  "The fields of a task's record (`romacs-agent-tools--task') an action on
it answers with: what its caller acts on next.")

(defun romacs-agent-tools--ack (session &optional result)
  "SESSION's task record as an action on it answers (a message, a reply,
a delegation, a switch, a renewal, a cancel), from its summary as the
action left it: `romacs-agent-tools--ack-keys' and resultChars, its last
result's length, never that result again (it would repeat into the
caller's context each time).  RESULT, a result the caller has not had
yet, goes with it when given.  The whole record is romacs_task_status's."
  (let* ((summary (romacs-agent-summary (romacs-agent-id session)))
         (task (romacs-agent-tools--task summary)) (ack (romacs-mcp--object)))
    (dolist (key romacs-agent-tools--ack-keys)
      (when-let* ((value (gethash key task))) (puthash key value ack)))
    ;; A limit's text is the turn's reply: its result again.
    (when (hash-table-p (gethash "limit" ack)) (remhash "text" (gethash "limit" ack)))
    (puthash "resultChars" (length (or (romacs-agent-summary-reply summary) "")) ack)
    (when result (puthash "result" result ack))
    ack))

(defun romacs-agent-tools--listed-p (summary caller all)
  "Whether the task SUMMARY says is listed for CALLER, including other
delegated tasks with ALL."
  (let ((parent (romacs-agent-summary-parent summary)))
    (or (equal parent caller) (and all parent))))

(defun romacs-agent-tools--visible-prefix (prefix caller)
  "Return stored ids with PREFIX that CALLER can see in the full task list."
  (when (>= (length prefix) 8)
    (cl-remove-if-not
     (lambda (id)
       (when-let* ((summary (romacs-agent-summary id)))
         (romacs-agent-tools--listed-p summary caller t)))
     (romacs-agent-index-prefixed-ids prefix))))

(defun romacs-agent-tools--ask-owner (id)
  "Load session ID if known, its turns counted in full when it loaded from
its records' tail (`romacs-agent-tools--count-turns'); t when found."
  (when-let* ((session (romacs-agent-get id)))
    (romacs-agent-tools--count-turns session)
    t))

(defun romacs-agent-tools--resolve (id)
  "The id of the task named by ID, exact or a unique prefix the caller
sees, asked of its owner (`romacs-agent-tools--ask-owner').  A
`user-error' when none is, or ID names several."
  (if (romacs-agent-tools--ask-owner id) id
    (let ((matches (romacs-agent-tools--visible-prefix id (romacs-agent-tools--caller))))
      (when (cdr matches)
        (user-error "Ambiguous task id %s. Use one of these full ids: %s"
                    id (string-join matches ", ")))
      (or (and matches (romacs-agent-tools--ask-owner (car matches)) (car matches))
          (user-error "No task %s. Call romacs_task_list for task ids." id)))))

(declare-function romacs--journal-turn-count "crates/romacs-vm/src/prims/agent_log.rs" (path))
(declare-function romacs-agent-events-seam "romacs-agent-events" (session))
(declare-function romacs-agent-events-turns "romacs-agent-events" (session &optional end))

(defun romacs-agent-tools--count-turns (session)
  "Count SESSION's turns once when it loaded from its records' tail
\(`romacs-agent--turns-partial'): the turn ends in its journal, and an
old chat's in SQLite before its journal's (`romacs-agent-events-seam'),
or, its journal a copy of some of them, whichever are more."
  (when (gethash session romacs-agent--turns-partial)
    (remhash session romacs-agent--turns-partial)
    (let* ((dir (romacs-agent-dir session))
           (journal (and dir (expand-file-name "journal.jsonl" dir)))
           (in-journal (or (and journal (file-regular-p journal) (ignore-errors (romacs--journal-turn-count journal))) 0))
           (seam (romacs-agent-events-seam session))
           (count (pcase seam
                    ('nil in-journal)
                    (`(,end . 0) (+ in-journal (or (romacs-agent-events-turns session end) 0)))
                    (_ (max in-journal (or (romacs-agent-events-turns session) 0))))))
      (when (> count (romacs-agent-turns session))
        (setf (romacs-agent-turns session) count)
        (romacs-agent--summary-stale (romacs-agent-id session))))))

(defun romacs-agent-tools--told (id answer)
  "Return ANSWER applied to ID after ensuring session ID is loaded."
  (romacs-agent-tools--ask-owner id)
  (funcall answer id))

(defun romacs-agent-tools--known (id)
  "Return the task with exact ID or a unique visible prefix matching ID
\(`romacs-agent-tools--resolve'), to act on."
  (romacs-agent-get (romacs-agent-tools--resolve id)))

(defun romacs-agent-tools--limit-object (summary)
  "The last end at its instance's usage limit of the session SUMMARY says,
with the instances that have room, as a task record says it; or null."
  (if-let* ((limited (romacs-agent-summary-limited summary)))
      (romacs-mcp--object
       "provider" (plist-get limited :provider) "model" (or (plist-get limited :model) :null)
       "text" (or (plist-get limited :text) :null)
       "window" (or (plist-get limited :window) :null) "resets" (or (plist-get limited :resets) :null)
       "alternatives" (vconcat (mapcar (lambda (a) (romacs-mcp--object "provider" (plist-get a :provider)
                                                                       "lossless" (if (plist-get a :lossless) t :false)))
                                       (romacs-agent-summary-alternatives summary))))
    :null))

(defconst romacs-agent-tools--child-note
  "You are a delegated task: your parent sees only your final reply.  Do the work yourself, \
start no delegated tasks unless your task says to, and end with a self-contained result.  A later \
turn your parent need not act on (no landing, decision or blocker) may end with a one-paragraph \
reply starting [quiet]: it wakes no one, and your parent can still read it."
  "What a delegated session is told after its task: in its first message,
not its system prompt, which stays its parent's.")

(defun romacs-agent-tools--brief (role task)
  "What a child is started on: TASK, as the ROLE sub-agent when one is
named, then `romacs-agent-tools--child-note'; an empty TASK stays empty."
  (if (string-empty-p (string-trim task)) task
   (concat (if (and role (not (string-empty-p role))) (format "Act as the %s sub-agent for this task.\n\n" role) "")
          task "\n\n" romacs-agent-tools--child-note)))

(defun romacs-agent-tools--answer-request (arguments)
  "Answer the request of a task the caller delegated, as its user would:
allow (with answers to its questions) or deny with a message."
  (romacs-mcp--instance arguments)
  (let* ((caller (romacs-agent-tools--caller))
         (child (romacs-agent-tools--own (romacs-agent-tools--known (gethash "taskId" arguments)) caller "answer it"))
         (answers (gethash "answers" arguments))
         (allow (not (eq (gethash "allow" arguments) :false))))
    (romacs-agent-respond child (gethash "requestId" arguments)
                          (if (and allow (hash-table-p answers) (> (hash-table-count answers) 0))
                              (list :answers (let ((alist nil))
                                               (maphash (lambda (question answer) (push (cons question answer) alist))
                                                        answers)
                                               (nreverse alist)))
                            allow)
                          (gethash "message" arguments)
                          (list :kind 'user :login (user-login-name) :client (format "task %s" caller)))
    (romacs-agent-tools--ack child)))

(defun romacs-agent-tools--wait (child timeout-ms arrived)
  "A deferred answer: CHILD's task record (`romacs-agent-tools--ack') once
its turn ends, asks for an approval, or TIMEOUT-MS passes (the child goes
on; its end then wakes the parent).  An end its parent has not had yet
is this answer's to give, in place of its wake: its result goes with
the record, cut as a wake's.  The wait ends within the session relay's
reply timeout, counted from the request's ARRIVED time, which would
otherwise withdraw the call (and retire this wait) and drop its answer."
  (let ((deadline (min (+ (float-time) (/ (or timeout-ms 600000) 1000.0))
                       (+ arrived (max 1 (- romacs-agent-reply-timeout 5))))))
    (romacs-mcp-defer
     (lambda ()
       (let* ((summary (romacs-agent-summary-held child))
              (status (romacs-agent-tools--status summary)) (seq (romacs-agent-summary-done-seq summary)))
         (cond ((member status '("completed" "failed"))
                (let ((new (romacs-agent-tools--wanted-p child seq)))
                  (when new (romacs-agent-tools--answer child seq))
                  (list (romacs-agent-tools--ack
                         child (and new (romacs-agent-tools--wake-result
                                         (romacs-agent-id child) (or (romacs-agent-summary-reply summary) "")))))))
               ((member status '("cancelled" "waiting")) (list (romacs-agent-tools--ack child)))
               ((> (float-time) deadline)
                (let ((ack (romacs-agent-tools--ack child))) (puthash "waitTimedOut" t ack) (list ack))))))
     deadline)))

(defun romacs-agent-tools--wake-waits (_session _event)
  "A wait answers when its child's status changes: every session event
asks the woken deferred requests again (`romacs-mcp-defer')."
  (romacs-mcp-deferred-wake))

(add-hook 'romacs-agent-event-functions #'romacs-agent-tools--wake-waits)

(defun romacs-agent-tools--delegated (child arguments arrived prompted)
  "What romacs_delegate_task ARGUMENTS, arrived at ARRIVED, answer with
its task CHILD: its record once started (PROMPTED as
`romacs-agent-tools--started' says), or its end for mode wait.  One
cancelled, taken over again, is sent nothing: its record at once, its
note saying so."
  (if (romacs-agent-summary-cancelled (romacs-agent-summary-held child))
      (let ((ack (romacs-agent-tools--ack child)))
        (puthash "note" (format "Task %s is cancelled: nothing was sent to it." (romacs-agent-id child)) ack)
        ack)
    (romacs-agent-tools--started
     child (lambda ()
             (if (equal (gethash "mode" arguments) "wait")
                 (romacs-agent-tools--wait child (gethash "timeoutMs" arguments) arrived)
               (romacs-agent-tools--ack child)))
     prompted)))

(defun romacs-agent-tools--delegate (arguments)
  "Start a child session on ARGUMENTS' task, or find the one this caller
started with the same clientRequestId.  The child runs on the instance
its target names, else on its delegating session's own (claude to
claude, codex to codex); a caller that is no agent session gets the
default instance.  With isolation \"worktree\" it runs in a new
worktree of its directory's repository (`romacs-agent-worktree-create');
with resume it goes on with that conversation of the instance's
\(`romacs-agent-tools--adopt')."
  (romacs-mcp--instance arguments)
  (let* ((parent (romacs-agent-tools--caller))
         (delegating (and parent (romacs-agent-summary parent)))
         (request (gethash "clientRequestId" arguments))
         (target (gethash "target" arguments (romacs-mcp--object)))
         (options (gethash "options" target (romacs-mcp--object)))
         ;; New work draws on its delegating session's harness's pool; a
         ;; conversation resumed is its own account's.
         (provider (if (gethash "provider" target) (romacs-agent-pool-name (gethash "provider" target))
                     (and delegating (romacs-agent-summary-harness delegating))))
         (pinned (or (gethash "provider" target) (and delegating (romacs-agent-summary-provider delegating))))
         ;; Refused before anything starts, or any worktree is made.
         (wake (romacs-agent-tools--wake-arg (gethash "wake" arguments)))
         (cwd (or (gethash "cwd" arguments)
                  (and delegating (romacs-agent-summary-cwd delegating))
                  default-directory))
         ;; This request's arrival: a deferred answer runs with none active.
         (arrived (or (plist-get romacs-mcp--active :arrived) (float-time)))
         (start-options (list :model (gethash "model" target)
                              :effort (or (gethash "reasoningEffort" options) (gethash "effort" options))
                              :role (gethash "role" arguments) :parent parent :request request :wake wake))
         (start (lambda (cwd &rest worktree)
                  (romacs-agent-start
                   cwd (romacs-agent-tools--brief (gethash "role" arguments) (gethash "task" arguments))
                   (gethash "title" arguments) provider (append start-options worktree))))
         (answer (lambda (child &optional prompted)
                   (romacs-agent-tools--delegated child arguments arrived prompted)))
         (known (and request (romacs-agent-requested parent request)))
         ;; A brief is sent: its answer waits for the task to have it.
         (briefed (let ((task (gethash "task" arguments))) (and (stringp task) (not (string-empty-p task))))))
    (cond (known (funcall answer known))
          ((gethash "resume" arguments)
           (funcall answer (romacs-agent-tools--adopt arguments pinned start-options)))
          ((equal (gethash "isolation" arguments) "worktree")
           ;; A child that cannot start leaves no worktree behind.
           (romacs-agent--start-instance provider)
           (romacs-agent-tools--isolated (romacs-agent-tools--isolating (cons parent request) cwd start)
                                         (lambda (child) (funcall answer child briefed))))
          (t (funcall answer (funcall start cwd) briefed)))))

(defun romacs-agent-tools--cannot-receive (id)
  "Why session ID cannot go on with a message as it is set up now, or nil
when it can: its own check (`romacs-agent--check-continuation'), asked of
it by id, as what it looks at (its supervisor's socket, its directories)
is no fact its summary keeps."
  (condition-case err
      (progn (romacs-agent--check-continuation (or (romacs-agent-get id) (user-error "No session %s" id)))
             nil)
    (user-error (error-message-string err))))

(defun romacs-agent-tools--not-receiving (summary)
  "Why the session SUMMARY says (`romacs-agent-summary') cannot take a
queued message on its current setup, or nil when it can: cancelled; one
starting can (no continuation is checked then, as
`romacs-agent--check-continuation' says); else as its owner says
\(`romacs-agent-tools--cannot-receive')."
  (cond ((romacs-agent-summary-cancelled summary) "it was cancelled")
        ((eq (romacs-agent-summary-state summary) 'starting) nil)
        (t (romacs-agent-tools--cannot-receive (romacs-agent-summary-id summary)))))

(defun romacs-agent-tools--reply-route (sender target)
  "Give SENDER, the calling session, a reply route to the session the
summary TARGET says when a message it received from it permits it."
  (when-let* ((message (and sender target
                            (cl-find (romacs-agent-summary-id target) (romacs-agent-received sender) :test #'equal
                                     :key (lambda (item) (plist-get (plist-get item :from) :session)))))
              ((not (romacs-agent-tools--not-receiving target))))
    (format "Use romacs_task_reply with messageId %s." (plist-get message :id))))

(defun romacs-agent-tools--owner-route (parent caller)
  "Tell CALLER how to ask the task owner PARENT, or the user: the owner,
asked for by id (`romacs-agent-tools--ask-owner'), and the caller as a
sender, read from their summaries.  When the owner cannot take a
message, why."
  (let* ((owner (and (romacs-agent-tools--ask-owner parent) (romacs-agent-summary parent)))
         (sender (and caller (romacs-agent-summary caller)))
         (why (and owner (eq (romacs-agent-tools--send-route owner caller sender) 'send)
                   (or (romacs-agent-tools--not-receiving owner) 'none))))
    (cond ((eq why 'none) "Please ask that session with romacs_task_send.")
          ;; Its own messages received: the caller's record.
          ((romacs-agent-tools--reply-route (and caller (romacs-agent-get caller)) owner))
          (why (format "It cannot take a message now (%s). Please ask the user to arrange it."
                       (string-trim-right why "[ \t\n.]+")))
          (t "Please ask the user to arrange it."))))

(defun romacs-agent-tools--own (session caller what)
  "SESSION, when CALLER delegated it (a caller that is no agent session
owns the sessions none delegated); else a `user-error' saying who may do WHAT."
  (let ((parent (plist-get (romacs-agent-options session) :parent)))
    (unless (equal parent caller)
      (if parent
          (user-error "Task %s belongs to session %s, and among agents only the session that delegated it may %s. %s"
                      (romacs-agent-id session) parent what (romacs-agent-tools--owner-route parent caller))
        (user-error "Session %s is a root session. Ask the user to %s."
                    (romacs-agent-id session) what)))
    session))

(defun romacs-agent-tools--check-message-target (session)
  "Refuse to send to a cancelled SESSION."
  (when (romacs-agent-cancelled session)
    (user-error "Task %s (%s) was cancelled" (romacs-agent-id session) (romacs-agent-title session))))

(defun romacs-agent-tools--tell (child text &optional mode valid messages)
  "Send TEXT to CHILD as its next message by the session's own send:
now when it is idle, once its running turn ends, once its harness is
back when it had ended.  MODE `steer' writes it into the running turn,
as the chat's steer does (a harness run per turn takes it after);
`interrupt' interrupts the turn and sends it first.  VALID, when given,
is asked before a waiting message goes: nil drops it.  MESSAGES, when
given, say it comes from other sessions (`romacs-agent--input').  Its
next turn end wakes its parent by its wake rule, as its first did.  An
empty TEXT sends nothing.  Return how it went (`romacs-agent-tools--delivery'),
`queued' for an interrupt the turn could not take yet, `discarded' for a
rejected steer, and nil for empty text."
  (romacs-agent-tools--check-message-target child)
  (unless (string-empty-p (string-trim text))
    (pcase (romacs-agent-tools--delivery child mode)
      ('steered
       (let ((item (romacs-agent-send child text nil valid nil messages)))
         (cond ((eq (romacs-agent-item-held item) 'written) 'steered)
               ((memq item (romacs-agent-queue child)) 'queued)
               (t 'discarded))))
      ('interrupting
       ;; First in line before the cut: a turn not yet under way
       ;; (Codex's before it names it) cannot be cut, and it goes after.
       (romacs-agent-send-later child text t nil valid messages)
       (condition-case nil (progn (romacs-agent-interrupt child) 'interrupting)
         (user-error 'queued)))
      (delivery
       ;; One starting is going on already: attaching it again would take its
       ;; supervisor from the attachment under way.
       (unless (eq (romacs-agent-state child) 'starting) (romacs-agent--continue child))
       ;; It waits for the turn running: that turn's result is made before it.
       (when (eq delivery 'queued) (romacs-agent-issues-told child))
       (romacs-agent-send-later child text nil nil valid messages)
       delivery))))

(defun romacs-agent-tools--delivery (child mode)
  "How a message by MODE reaches CHILD as it is now: `steered' into its
running turn, `interrupting' that turn, `queued' behind it, or `sent' as
its next turn at once.  A steer a turn cannot take (none runs, or its
harness runs a process a turn) is queued or sent."
  (let ((busy (memq (romacs-agent-state child) '(running waiting-approval))))
    (cond ((and busy (eq mode 'steer) (not (romacs-agent--per-turn-p child))) 'steered)
          ((and busy (eq mode 'interrupt)) 'interrupting)
          ;; Starting: it waits for the harness, as behind a turn.
          ((or busy (eq (romacs-agent-state child) 'starting)) 'queued)
          (t 'sent))))

(defconst romacs-agent-tools--send-modes '("queue" "replace" "interrupt")
  "How romacs_task_send delivers, as its schema names them: after the running
turn (into it with steer), in place of what the sender has waiting, or
cutting the turn short.  `steer' is taken as a mode too, as it was one.")

(defun romacs-agent-tools--sent-by-p (item caller)
  "Whether ITEM, waiting, is CALLER's own messages (a session id, or nil
for outside Romacs) and nothing else: no task's result, no other sender's."
  (let ((messages (romacs-agent-item-messages item)))
    (and messages
         (cl-every (lambda (message)
                     (and (not (plist-get message :wake))
                          (equal (plist-get (plist-get message :from) :session) caller)))
                   messages))))

(defvar romacs-agent-tools--replacing nil
  "The session a `replace' admits into, its messages held meanwhile.")

(defun romacs-agent-tools--replacing-p (session)
  "Whether a `replace' holds SESSION's messages (`romacs-agent-hold-functions')."
  (eq session romacs-agent-tools--replacing))

(add-hook 'romacs-agent-hold-functions #'romacs-agent-tools--replacing-p)

(defun romacs-agent-tools--waiting-from (target caller)
  "CALLER's messages waiting for TARGET that a `replace' takes the place
of: not one being written already."
  ;; A copy: the queue's tail, shared, grows as the replacement is queued.
  (cl-remove-if-not (lambda (item) (and (romacs-agent-tools--sent-by-p item caller)
                                        (not (memq (romacs-agent-item-held item) '(sending written)))))
                    (copy-sequence (romacs-agent-queue target))))

(defun romacs-agent-tools--send-route (target caller sender)
  "Whether CALLER may send to the session the summary TARGET says, needs a
reply, or needs its owner.  SENDER is the calling session's summary, if
known."
  (let ((parent (romacs-agent-summary-parent target))
        (sender-parent (and sender (romacs-agent-summary-parent sender)))
        (id (romacs-agent-summary-id target)))
    (cond ((and caller (or (null parent) (equal id sender-parent))) 'reply)
          ((or (equal parent caller)
               (and parent sender (not (equal caller id)) (equal parent sender-parent)))
           'send)
          (t 'owner))))

(defun romacs-agent-tools--message (kind sender &optional in-reply-to by-user)
  "A new message (`romacs-agent-make-message'): from SENDER, a session (nil: one
outside Romacs), what it is to the receiver KIND, answering message
IN-REPLY-TO; BY-USER, its user wrote it in SENDER's chat."
  (romacs-agent-make-message (concat "m-" (romacs-agent--uuid)) kind
                        (and sender (list :session (romacs-agent-id sender)
                                          :name (or (romacs-agent-title sender) (romacs-agent-id sender))
                                          :by-user by-user))
                        in-reply-to))

(defun romacs-agent-tools--kind (sender target)
  "What SENDER, a session or nil (outside Romacs), is to TARGET: parent,
child, sibling, or external."
  (let ((parent-of (lambda (session) (plist-get (romacs-agent-options session) :parent))))
    (cond ((null sender) "external")
          ((equal (funcall parent-of target) (romacs-agent-id sender)) "parent")
          ((equal (funcall parent-of sender) (romacs-agent-id target)) "child")
          ((and (funcall parent-of target) (equal (funcall parent-of target) (funcall parent-of sender))) "sibling")
          (t "external"))))

(defun romacs-agent-tools--message-to (sender target text mode &optional in-reply-to by-user)
  "Send TEXT from SENDER (a session, or nil) to TARGET as a message by MODE
\(`romacs-agent-tools--send-modes'), answering IN-REPLY-TO when given;
BY-USER, SENDER's user wrote it.  A sibling's parent gets a copy with
its next wake.  Answer TARGET's task record (`romacs-agent-tools--ack')
and the message's id."
  (when (string-empty-p (string-trim (or text ""))) (user-error "message is empty"))
  (unless (member mode (cons "steer" romacs-agent-tools--send-modes))
    (user-error "mode must be one of %s" (string-join romacs-agent-tools--send-modes ", ")))
  (let* ((caller (and sender (romacs-agent-id sender)))
         (kind (romacs-agent-tools--kind sender target))
         (message (romacs-agent-tools--message kind sender in-reply-to by-user))
         (delivery nil))
    (let ((replaced (and (equal mode "replace") (romacs-agent-tools--waiting-from target caller))))
      (if (not replaced)
          (setq delivery (romacs-agent-tools--tell target text (intern mode) nil (list message)))
        ;; Nothing goes meanwhile, so no message it replaces is written
        ;; first; its replacement admitted, they go: now, not at dispatch,
        ;; so each stays all data the store keeps; a refusal keeps them.
        (let ((romacs-agent-tools--replacing target))
          (setq delivery (romacs-agent-tools--tell target text (intern mode) nil (list message)))
          (dolist (item replaced) (romacs-agent--dequeue target item)))
        (condition-case err
            (romacs-agent--dispatch target)
          (error
           (unless (cl-some (lambda (item) (memq message (romacs-agent-item-messages item)))
                            (romacs-agent-queue target))
             (signal (car err) (cdr err)))
           (setq delivery 'queued)
           (romacs-agent--raise target (list :type 'error :text (error-message-string err)))))))
    ;; Text no harness takes is never copied: it would ride every wake after.
    (when (and (equal kind "sibling") (romacs-agent--encodable-p (romacs-agent-item text)))
      (let ((parent (plist-get (romacs-agent-options target) :parent)))
        (puthash parent (append (gethash parent romacs-agent-tools--copies) (list (list sender target mode text)))
                 romacs-agent-tools--copies)))
    (let ((record (romacs-agent-tools--ack target)))
      (puthash "messageId" (plist-get message :id) record)
      ;; What became of it, a steer asked for included: T3 Code's delivery.
      (puthash "delivery" (symbol-name delivery) record)
      record)))

(defun romacs-agent-tools--send (arguments)
  "Send ARGUMENTS' message to task taskId: the caller's own task, or
another task of the caller's parent, its parent then copied."
  (romacs-mcp--instance arguments)
  (let* ((caller (romacs-agent-tools--caller))
         (task (romacs-agent-tools--known (gethash "taskId" arguments)))
         (sender (and caller (romacs-agent-get caller)))
         (target (romacs-agent-summary-held task)))
    (pcase (romacs-agent-tools--send-route target caller (and sender (romacs-agent-summary-held sender)))
      ('reply (user-error "You cannot send messages to session %s. %s"
                          (romacs-agent-id task)
                          (or (romacs-agent-tools--reply-route sender target) "Please ask the user.")))
      ('owner (romacs-agent-tools--own task caller "send it messages")))
    (romacs-agent-tools--message-to sender task (gethash "message" arguments)
                                    (romacs-agent-tools--send-mode arguments) (gethash "inReplyTo" arguments))))

(defun romacs-agent-tools--reply-ids (prefix received)
  "Return up to eight ids from RECEIVED, putting PREFIX matches first.
Order matches and the remaining ids by most recent first."
  (let ((groups (seq-group-by (lambda (id) (string-prefix-p prefix id))
                              (mapcar (lambda (message) (plist-get message :id)) received))))
    (seq-take (append (alist-get t groups) (alist-get nil groups)) 8)))

(defun romacs-agent-answer (session id text &optional mode by-user)
  "Answer the message ID SESSION received with TEXT, routed to its sender
whatever it is to SESSION, by MODE (`romacs-agent-tools--send-modes',
default queue), linked to ID.  BY-USER: SESSION's user wrote it (its
chat), said so to the sender, and SESSION's journal keeps that it was
answered.  Return the sender's task record with the answer's messageId;
a `user-error' for a message SESSION did not receive, one from outside
Romacs (its own channel's reply line says how), or a sender gone."
  (let* ((message (or (romacs-agent-received-message session id)
                      (if-let* ((received (romacs-agent-received session)))
                          (user-error "No received message %s. Use a full messageId: %s" id
                                      (string-join (romacs-agent-tools--reply-ids id received) ", "))
                        (user-error "No message %s. This session has no received message ids." id))))
         (sender-id (plist-get (plist-get message :from) :session))
         (sender (cond ((null sender-id)
                        ;; Its own channel's, when it came by one: the call to copy.
                        (user-error "Message %s came from outside Romacs. %s" id
                                    (romacs-agent--message-reply-line message session)))
                       ;; One a start left a row: loaded, to be answered.
                       ((romacs-agent-get sender-id))
                       (t (user-error "Message %s's sender, session %s, is gone" id sender-id))))
         ;; Its note first able to go: never an answer sent and its note lost.
         (record (progn (when by-user (romacs-agent--check-note session))
                        (romacs-agent-tools--message-to session sender text (or mode "queue") id by-user))))
    ;; An agent's answer is its tool call, in its journal; its user's is
    ;; this note.
    (when by-user
      (romacs-agent--note session (romacs-mcp--object "type" "replied" "message" id "reply" (gethash "messageId" record)
                                                      "byUser" t)))
    record))

(defun romacs-agent-tools--reply (arguments)
  "Answer the message messageId the caller received (`romacs-agent-answer')."
  (romacs-mcp--instance arguments)
  (romacs-agent-answer (or (when-let* ((id (romacs-agent-tools--caller))) (romacs-agent-get id))
                           (user-error "romacs_task_reply answers a message an agent session received: you are none"))
                       (or (gethash "messageId" arguments) (user-error "messageId is required"))
                       (gethash "text" arguments) (romacs-agent-tools--send-mode arguments)))

(defun romacs-agent-tools--send-mode (arguments)
  "The mode ARGUMENTS ask to deliver by: their mode (queue by default), or
steer when their steer is true, which goes with mode queue alone."
  (let ((mode (or (gethash "mode" arguments) "queue")))
    (if (not (eq (gethash "steer" arguments) t)) mode
      (unless (equal mode "queue") (user-error "steer goes with mode queue, not %s" mode))
      "steer")))

(defun romacs-agent-tools--same-directory-p (a b)
  (equal (file-name-as-directory (file-truename a)) (file-name-as-directory (file-truename b))))

(defun romacs-agent-tools--adopt (arguments provider options)
  "The caller's task going on with the conversation ARGUMENTS' resume
names, of instance PROVIDER, in its own directory cwd, started with
OPTIONS: imported (`romacs-agent-import') with task as its next message,
as is, no brief around it.  A conversation a session already goes on
with is that task, sent nothing, when the caller delegated it, and
refused otherwise.  Its transcript is found as the history finds one."
  (require 'romacs-agent-history)
  (let* ((thread (gethash "resume" arguments))
         (cwd (or (gethash "cwd" arguments)
                  (user-error "resume needs cwd: the directory conversation %s was held in" thread)))
         (instance (romacs-agent--start-instance provider))
         (harness (plist-get instance :harness))
         (config-dir (romacs-agent--config-dir instance))
         (known (romacs-agent--conversation harness config-dir thread)))
    (when (equal (gethash "isolation" arguments) "worktree")
      (user-error "resume goes on in the conversation's own directory: isolation worktree does not apply"))
    (if known
        (romacs-agent-tools--own known (plist-get options :parent) "take it over")
      (let ((item (or (romacs-agent-history-find harness config-dir thread)
                      (user-error "No %s conversation %s in %s: name the instance that ran it as target.provider"
                                  (plist-get (romacs-agent--driver-of harness) :display) thread
                                  (romacs-agent--home harness config-dir)))))
        (unless (plist-get item :cwd)
          (user-error "Conversation %s names no directory it was held in: it cannot be resumed" thread))
        (unless (romacs-agent-tools--same-directory-p (plist-get item :cwd) cwd)
          (user-error "Conversation %s was held in %s: give that directory as cwd" thread (plist-get item :cwd)))
        (let ((child (romacs-agent-import harness thread (plist-get item :path) (expand-file-name cwd)
                                          (or (gethash "title" arguments) (plist-get item :title) (romacs-agent--short thread))
                                          (plist-get instance :name) config-dir
                                          (romacs-agent--instance-options instance options))))
          (romacs-agent-tools--tell child (gethash "task" arguments))
          child)))))

(defconst romacs-agent-tools--row-result 300
  "The most of a task's result a row of romacs_task_list carries.")

(defconst romacs-agent-tools--row-dropped '("next" "workers" "activity" "turnStartedAt" "contextUsed" "contextWindow")
  "The fields of a task's record (`romacs-agent-tools--task') a row of
romacs_task_list leaves out: advice, and progress romacs_task_status has.")

(defun romacs-agent-tools--row (summary)
  "The task record of the session SUMMARY says, as romacs_task_list shows
it: its result's head and length, its workers counted (workerCount, and
activeWorkers still going on), and no advice."
  (let* ((task (romacs-agent-tools--task summary)) (result (gethash "result" task)))
    (dolist (key romacs-agent-tools--row-dropped) (remhash key task))
    (puthash "workerCount" (length (romacs-agent-summary-children-rows summary)) task)
    (puthash "activeWorkers" (romacs-agent-task-read-workers-active summary) task)
    (when (stringp result)
      (puthash "resultChars" (length result) task)
      (when (> (length result) romacs-agent-tools--row-result)
        (puthash "result" (concat (substring result 0 romacs-agent-tools--row-result) "…") task)))
    task))

(defun romacs-agent-tools--list-statuses (status)
  "romacs_task_list's STATUS argument as the words it keeps, active
spelled out (running, waiting or watching): nil (no filter) for none
given or an empty array.  A `user-error' when it is neither a string nor
an array of strings: the schema's anyOf is the handler's to check."
  (let ((words (cond ((memq status '(nil :null)) nil)
                     ((stringp status) (list status))
                     ((and (vectorp status) (cl-every #'stringp status)) (append status nil))
                     (t (user-error "status must be a string or an array of strings")))))
    (mapcan (lambda (word) (if (equal word "active") (list "running" "waiting" "watching") (list word))) words)))

(defun romacs-agent-tools--list-filter (arguments)
  "A predicate on summaries for romacs_task_list's ARGUMENTS: status, a
status or state key or a list of them (`romacs-agent-tools--list-statuses'),
and titleContains, a part of the title in any case."
  (let* ((wanted (romacs-agent-tools--list-statuses (gethash "status" arguments)))
         (part (let ((part (gethash "titleContains" arguments))) (and (stringp part) (downcase part)))))
    (lambda (summary)
      (and (or (null wanted)
               (member (romacs-agent-tools--status summary) wanted)
               (member (symbol-name (or (romacs-agent-summary-state-key summary) 'idle)) wanted))
           (or (null part) (string-search part (downcase (or (romacs-agent-summary-title summary) ""))))))))

(defun romacs-agent-tools--list-tasks (arguments)
  "The summaries romacs_task_list's ARGUMENTS ask for, filtered
\(`romacs-agent-tools--list-filter'), not yet sorted: parent's children
\(a task id, exact or a prefix), else the caller's tasks, or with all
every delegated task."
  (let* ((caller (romacs-agent-tools--caller))
         (all (eq (gethash "all" arguments) t))
         (parent (let ((parent (gethash "parent" arguments)))
                   (and (stringp parent) (romacs-agent-tools--resolve parent))))
         (keep (romacs-agent-tools--list-filter arguments)))
    (cl-remove-if-not (lambda (summary)
                        (and (or parent (romacs-agent-tools--listed-p summary caller all)) (funcall keep summary)))
                      ;; An agent's own tasks alone: others' rows are passed over on disk.
                      (romacs-agent-tools--listing (or parent (and (not all) caller))))))

(defun romacs-agent-tools--list (arguments)
  "The caller's tasks, or with all every session's, or with parent that
task's own, filtered as ARGUMENTS ask (`romacs-agent-tools--list-tasks'),
most recently active first, as rows (`romacs-agent-tools--row'), from
their summaries (`romacs-agent-summary'): a restarted server lists them
all, those left unloaded as their rows have them."
  (romacs-mcp--instance arguments)
  (let* ((limit (max 1 (min 200 (or (gethash "limit" arguments) romacs-agent-tools--list-page))))
         (offset (max 0 (or (gethash "offset" arguments) 0)))
         (tasks (romacs-agent-tools--list-tasks arguments))
         ;; Stable: those as recent stay in the listing's order.
         (sorted (sort tasks (lambda (a b) (> (or (romacs-agent-summary-last-time a) 0)
                                              (or (romacs-agent-summary-last-time b) 0)))))
         (total (length sorted))
         ;; Rows made for the page alone: a long history stays one answer.
         (page (seq-take (nthcdr offset sorted) limit)))
    (romacs-mcp--object
     "tasks" (vconcat (mapcar #'romacs-agent-tools--row page))
     "total" total
     "nextOffset" (if (< (+ offset limit) total) (+ offset limit) :null))))

(defconst romacs-agent-tools--list-page 50
  "The rows romacs_task_list answers by default: a page, not every task.")

(defun romacs-agent-tools--listing (&optional parent)
  "Every session's summary, or with PARENT its direct children's
\(`romacs-agent-summaries-under'), in the order the task list takes them
before it sorts by recency: the loaded ones by their directories, newest
first, as `romacs-agent-sessions' orders them, then those known by their
rows, as the store lists them."
  (let ((loaded nil) (rows nil))
    (dolist (summary (if parent (romacs-agent-summaries-under parent) (romacs-agent-summary nil)))
      (if (gethash (romacs-agent-summary-id summary) romacs-agent--sessions) (push summary loaded) (push summary rows)))
    (nconc (sort (nreverse loaded) (lambda (a b) (string> (or (romacs-agent-summary-dir a) "")
                                                          (or (romacs-agent-summary-dir b) ""))))
           (nreverse rows))))

(defun romacs-agent-tools--started (child then &optional prompted)
  "A deferred answer: THEN's, once CHILD's supervisor is attached (or a
per-turn harness, which has none between turns, is created), and, when
PROMPTED (a task started with its brief), once its supervisor has the
brief: an editor stopped right after leaves no task that never had it.
The call's failure when it never started, an end then answered, so it
wakes no one besides."
  (let ((next nil))
    (romacs-mcp-defer
     (lambda ()
       (cond (next (funcall next))
             ((eq (romacs-agent-state child) 'unstarted)
              (romacs-agent-tools--answer child (romacs-agent-done-seq child))
              (user-error "Task %s (%s) did not start: %s" (romacs-agent-id child) (romacs-agent-title child)
                          (romacs-agent-reply child)))
             ;; Its harness gone before it had its brief: it never will.
             ((and prompted (not (romacs-agent--per-turn-p child)) (not (romacs-agent-input-seq child))
                   (eq (romacs-agent-state child) 'ended)
                   (not (process-live-p (romacs-agent-connection child))))
              ;; The caller has the failure: its end wakes no one besides.
              (romacs-agent-tools--answer child (romacs-agent-done-seq child))
              (user-error "Task %s (%s) ended before it had its brief: %s" (romacs-agent-id child)
                          (romacs-agent-title child) (or (romacs-agent-reply child) "its harness exited")))
             ((and (or (process-live-p (romacs-agent-connection child)) (romacs-agent--per-turn-p child)
                       (not (eq (romacs-agent-state child) 'starting)))
                   (or (not prompted) (romacs-agent--per-turn-p child) (romacs-agent-input-seq child)))
              (let ((value (funcall then)))
                (if (eq (car-safe value) 'romacs-mcp--deferred)
                    (progn (romacs-mcp-deferred-retime (nth 2 value)) (funcall (setq next (cadr value))))
                  (list value)))))))))

(defun romacs-agent-tools--switch (arguments)
  "Go on with the task taskId (the caller's own session by default) under
instance provider (default its own: a model or effort changes in place):
of its harness, the same session and conversation, once its running turn
ends; of another, the same session in a new conversation there, briefed
on this one (`romacs-agent-switch-harness-soon')."
  (romacs-mcp--instance arguments)
  (let* ((caller (romacs-agent-tools--caller))
         (task (romacs-agent-tools--known
                (or (gethash "taskId" arguments) caller (user-error "taskId is required: you are no session"))))
         (id (romacs-agent-id task))
         (provider (or (gethash "provider" arguments) (romacs-agent-provider task)))
         (instance (or (romacs-agent--configured provider) (user-error "No agent provider %s" provider)))
         (model (gethash "model" arguments)) (effort (gethash "effort" arguments))
         (next (gethash "next" arguments)))
    (unless (equal id caller) (romacs-agent-tools--own task caller "move it"))
    (if (eq (plist-get instance :harness) (romacs-agent-harness task))
        (let ((wanted (romacs-agent--wanted task))
              (verb (if (equal provider (romacs-agent-provider task)) "change" "move")))
          ;; One change waits at a time: this one replaces a harness switch.
          (romacs-agent-run-on task provider (or model (plist-get wanted :model)) (or effort (plist-get wanted :effort)))
          (when (and next (not (string-empty-p (string-trim next))))
            (if (equal id caller)
                ;; Its own next step: its own words.
                (romacs-agent-tools--tell task next)
              (romacs-agent-tools--message-to (romacs-agent-get caller) task next "queue")))
          (let ((record (romacs-agent-tools--ack task)))
            (puthash "next" (if (equal id caller)
                                (format "You %s once this turn ends, the same conversation: end your turn now." verb)
                              (format "It %ss once its running turn ends, the same conversation; its next end wakes you as before."
                                      verb))
                     record)
            record))
      ;; Another harness: the same task, in a new conversation there.
      (let* ((when (romacs-agent-switch-harness-soon task (romacs-agent-pool-name provider) model effort next))
             (record (romacs-agent-tools--ack task)))
        (puthash "next" (cond ((equal id caller) "You switch once this turn ends: end your turn now. Your next turn there starts on a brief of this one.")
                              ((eq when 'now) "It switches now: the same task, a new conversation there on a brief of this one; its next end wakes you as before.")
                              (t "It switches once its running turn ends, the same task; its next end wakes you as before."))
                 record)
        record))))

(defvar romacs-agent-tools--making (make-hash-table :test #'equal)
  "A caller's (PARENT . CLIENT-REQUEST-ID) to its isolated task being made:
the same request repeated meanwhile waits for that one.")

(defun romacs-agent-tools--isolating (key cwd start)
  "The making of KEY's isolated task, a cell whose car becomes (:child
SESSION) or (:error MESSAGE): CWD's worktree made in the background, then
the child START starts in it, whether or not anyone still waits."
  (or (and (cdr key) (gethash key romacs-agent-tools--making))
      (let ((cell (list nil)))
        (when (cdr key) (puthash key cell romacs-agent-tools--making))
        (romacs-agent-worktree-create
         cwd (lambda (made)
               (remhash key romacs-agent-tools--making)
               (setcar cell
                       (cond
                        ((plist-get made :error) made)
                        ;; Its parent cancelled meanwhile: no writer starts under it.
                        ((when-let* ((parent (and (car key) (romacs-agent-loaded (car key)))))
                           (romacs-agent-cancelled parent))
                         (list :error (format "Worktree %s (branch %s) was made, but the task that asked for it was cancelled"
                                              (plist-get made :path) (plist-get made :branch))))
                        (t
                         (condition-case err
                             (list :child (funcall start (plist-get made :cwd) :worktree (plist-get made :path)
                                                   :branch (plist-get made :branch)))
                           (error (list :error (format "Worktree %s (branch %s) was made, but the child did not start: %s"
                                                       (plist-get made :path) (plist-get made :branch)
                                                       (error-message-string err))))))))))
        cell)))

(defun romacs-agent-tools--isolated (cell answer)
  "A deferred answer: ANSWER's value for the child CELL comes to hold, or
CELL's error as the call's."
  (let ((next nil))
    (romacs-mcp-defer
     (lambda ()
       (let ((made (car cell)))
         (cond (next (funcall next))
               ((null made) nil)
               ((plist-get made :error) (user-error "%s" (plist-get made :error)))
               (t (let ((value (funcall answer (plist-get made :child))))
                    (if (eq (car-safe value) 'romacs-mcp--deferred)
                        (progn (romacs-mcp-deferred-retime (nth 2 value)) (funcall (setq next (cadr value))))
                      (list value))))))))))

(defun romacs-agent-tools--renew (arguments)
  "Renew the task taskId (the caller's own session by default): now, or
once its running turn ends (`romacs-agent-renew-soon')."
  (romacs-mcp--instance arguments)
  (let* ((caller (romacs-agent-tools--caller))
         (task (romacs-agent-tools--known
                (or (gethash "taskId" arguments) caller (user-error "taskId is required: you are no session"))))
         (own (equal (romacs-agent-id task) caller)))
    (unless own (romacs-agent-tools--own task caller "renew it"))
    (let ((when (romacs-agent-renew-soon task (or (gethash "why" arguments) (if own "its own" "its parent's"))))
          (record (romacs-agent-tools--ack task)))
      (puthash "next" (cond (own "You renew once this turn ends: end your turn now. Your next message carries a brief.")
                            ((eq when 'now) "It renews now; your next message to it carries a brief of its conversation.")
                            (t "It renews once its running turn ends; its next end wakes you as before."))
               record)
      record)))

(defun romacs-agent-tools--subtree (session)
  "SESSION and the tasks it delegated, theirs too, all the way down, not
yet cancelled.  The lineage is walked whatever each one's state: a task
may still run under a coordinator whose own harness ended.  Loaded ones
by the index, unloaded ones by their rows, loaded to be acted on only
when their supervisor still runs: one whose supervisor is gone runs
nothing."
  (let ((todo (list (romacs-agent-id session))) (seen nil) (found nil))
    (while todo
      (let ((id (pop todo)))
        (unless (member id seen)
          (push id seen)
          (when-let* ((at (if (equal id (romacs-agent-id session)) session
                            (or (romacs-agent-loaded id)
                                (and (file-exists-p (romacs-agent--host-socket id)) (romacs-agent-load-session id)))))
                      ((not (romacs-agent-cancelled at))))
            (push at found))
          (setq todo (append (mapcar #'romacs-agent-id (gethash id romacs-agent--children))
                             (mapcar #'car (romacs-agent-index-unloaded id))
                             todo)))))
    (nreverse found)))

(defun romacs-agent-tools--cancel (arguments)
  "Cancel the task ARGUMENTS name and every task under it: all marked
first, so none's end wakes a parent being cancelled, then each stopped."
  (romacs-mcp--instance arguments)
  (let* ((child (romacs-agent-tools--known (gethash "taskId" arguments)))
         (tree (progn (romacs-agent-tools--own child (romacs-agent-tools--caller) "cancel it")
                      (romacs-agent-tools--subtree child))))
    (dolist (task tree)
      (setf (romacs-agent-cancelled task) t)
      (romacs-agent--clear-queue task)
      ;; A restarted server knows it was cancelled.
      (with-temp-file (expand-file-name "cancelled" (romacs-agent-dir task))))
    (dolist (task tree)
      ;; An idle one has no end of a run to tell its views.
      (romacs-agent--raise task (list :type 'status :text "cancelled"))
      (romacs-agent-stop task))
    (romacs-agent-tools--ack child)))

(defun romacs-agent-tools--adopt-task (arguments)
  "Make the caller task taskId's parent (`romacs-agent-adopt-session') by
ARGUMENTS' wake and steal, once its records are folded
\(`romacs-agent-tools--told'): answer its short record, its parent before
too."
  (romacs-mcp--instance arguments)
  (let ((caller (or (romacs-agent-tools--caller)
                    (user-error "romacs_task_adopt makes the calling agent session a parent: you are none"))))
    (romacs-agent-tools--told
     (romacs-agent-tools--resolve (gethash "taskId" arguments))
     (lambda (id)
       (let* ((before (romacs-agent-tools--parent-id id))
              (child (romacs-agent-adopt-session id caller (gethash "wake" arguments)
                                                 (eq (gethash "steal" arguments) t)))
              (record (romacs-agent-tools--ack child)))
         (puthash "parent" caller record)
         (puthash "previousParent" (or before :null) record)
         (puthash "wake" (romacs-agent-tools--wake-rule child) record)
         record)))))

(defun romacs-agent-tools--name (id)
  "Session ID's title, or ID."
  (or (when-let* ((session (romacs-agent-get id t))) (romacs-agent-title session)) id))

(defun romacs-agent-read-session (prompt &optional exclude)
  "Read a session's id with PROMPT, by title and id, among every session
the task list has (`romacs-agent-tools--listing') but EXCLUDE, an id."
  (let* ((ids (make-hash-table :test #'equal))
         (names (cl-loop for summary in (romacs-agent-tools--listing)
                         for id = (romacs-agent-summary-id summary)
                         unless (equal id exclude)
                         collect (let ((name (format "%s  %s" (or (romacs-agent-summary-title summary) "") id)))
                                   (puthash name id ids)
                                   name))))
    (gethash (romacs-agent--read-ordered prompt names nil nil t) ids)))

(defun romacs-agent-read-adoption (&optional child)
  "Read the arguments of `romacs-agent-adopt': CHILD, a session's id (read
when nil), its new parent's, and, when another session owns CHILD,
whether to take it over."
  (let* ((child (or child (romacs-agent-read-session "Adopt session: ")))
         (parent (romacs-agent-read-session (format "Parent of %s: " (romacs-agent-tools--name child)) child))
         (old (romacs-agent-tools--parent-id child)))
    (list child parent
          (and old (not (equal old parent))
               (y-or-n-p (format "%s belongs to %s.  Take it over? "
                                 (romacs-agent-tools--name child) (romacs-agent-tools--name old)))))))

(defun romacs-agent-adopt (child parent &optional steal)
  "Make session PARENT the parent of session CHILD, both ids
\(`romacs-agent-adopt-session'), taking CHILD from the session that owns
it with STEAL.  Interactively, read both, asked before taking it over."
  (interactive (romacs-agent-read-adoption))
  (romacs-agent-adopt-session child parent nil steal)
  (message "%s now runs under %s" (romacs-agent-tools--name child) (romacs-agent-tools--name parent)))

(defun romacs-agent-tools--read (arguments)
  "romacs_task_read: a page of the history of the task ARGUMENTS name
\(taskId, exact or a prefix; default the caller's own session), as
`romacs-agent-task-read' pages it, under its task record without its
result (resultChars says its length)."
  (romacs-mcp--instance arguments)
  (let* ((named (gethash "taskId" arguments))
         (id (if (stringp named) (romacs-agent-tools--resolve named)
               (or (romacs-agent-tools--caller) (user-error "Name a taskId: this caller is no session"))))
         (session (or (romacs-agent-get id) (user-error "No task %s" id)))
         (page (romacs-agent-task-read session arguments))
         (task (romacs-agent-tools--task (romacs-agent-summary id)))
         (result (gethash "result" task)))
    (puthash "resultChars" (if (stringp result) (length result) 0) task)
    (remhash "result" task)
    (puthash "task" task page)
    page))

(provide 'romacs-agent-delegate)
;;; romacs-agent-delegate.el ends here

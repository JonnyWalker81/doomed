;;; romacs-agent-codex.el --- Codex, as Romacs runs it  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Codex's driver (`romacs-agent-define-harness'): one `codex app-server'
;; process per session, JSON-RPC lines both ways (codex-cli 0.164).  It
;; starts up by `initialize', `initialized', then `thread/start', or
;; `thread/resume' going on with its thread (one `codex exec' made too),
;; or for a fork's first run `thread/fork' of its source's (Codex writes
;; the new thread's rollout then).
;; A message is a `turn/start', or a `turn/steer' into the turn running;
;; an interrupt is `turn/interrupt'.  Its approval requests come to the
;; user; any other request it makes is refused.
;;
;; A request's id names its method ("turn/start:12"): an answer says what
;; it answers with no table kept.  Sessions an earlier Romacs ran by
;; `codex exec --json' journaled that run's lines: they read as before.

;;; Code:

(require 'romacs-agent)
(require 'romacs-agent-driver)
(require 'romacs-agent-codex-history)
(require 'romacs-agent-glyphs)

(defcustom romacs-agent-codex-program "codex"
  "The Codex CLI executable."
  :type 'string :group 'romacs-agent)

(defcustom romacs-agent-codex-service-tier nil
  "The service tier Codex's turns run on, or nil to leave it to Codex.
A string is sent with every turn, as `turn/start's serviceTier, and the
thread keeps it: \"default\" is the standard tier, and a thread resumed
on another one moves to it at its next turn.  A thread otherwise keeps
the tier it was made on."
  :type '(choice (const :tag "Codex's own" nil) (string :tag "Tier")) :group 'romacs-agent)

(defcustom romacs-agent-codex-arguments nil
  "Further arguments for `codex app-server', passed through untouched, as
`romacs-agent-claude-arguments' are for Claude Code."
  :type '(repeat string) :group 'romacs-agent)

;;; Writing to it

(defun romacs-agent--codex-request (method number params)
  "The request METHOD with PARAMS, its id NUMBER under METHOD's name."
  (romacs-agent-driver-rpc-request method number params))

(defun romacs-agent--codex-mcp-words (session)
  "Codex's -c words for SESSION's MCP servers: Romacs's relay, then the
`romacs-agent-extra-mcp-servers'."
  (append
   (list "-c" (format "mcp_servers.romacs.command=%S" (romacs-agent--program "romacs-mcp"))
         "-c" (format "mcp_servers.romacs.args=[%s]"
                      (mapconcat (lambda (word) (format "%S" word))
                                 (romacs-agent--relay-args session)
                                 ","))
         ;; Codex's own limit on a call.
         "-c" (format "mcp_servers.romacs.tool_timeout_sec=%d" (+ (truncate romacs-agent-reply-timeout) 15)))
   (mapcan (pcase-lambda (`(,name ,command ,args ,env))
             (append (list "-c" (format "mcp_servers.%s.command=%S" name command)
                           "-c" (format "mcp_servers.%s.args=[%s]" name
                                        (mapconcat (lambda (word) (format "%S" word)) args ",")))
                     (mapcan (pcase-lambda (`(,variable . ,value))
                               (list "-c" (format "mcp_servers.%s.env.%s=%S" name variable value)))
                             env)))
           (romacs-agent--extra-mcp-servers session))))

(defun romacs-agent--codex-argv (session _resume)
  "`codex app-server''s command line for SESSION: whether it goes on with
a thread is its startup's to say."
  (let ((instance (romacs-agent--instance (romacs-agent-provider session) 'codex)))
    (append (romacs-agent--environment-words session)
            (list (plist-get instance :program) "app-server")
            ;; Romacs's tools, through the reconnecting relay.
            (romacs-agent--codex-mcp-words session)
            (plist-get instance :arguments))))

(defun romacs-agent--codex-forking (session)
  "Whether SESSION, a fork, forks its source's thread again on its next
run: its own is not named yet (Codex writes it when it forks)."
  (and (plist-get (romacs-agent-options session) :fork) (not (romacs-agent-harness-session session))))

(defun romacs-agent--codex-window (window place monthly)
  "A limit WINDOW Codex reports at PLACE (primary, secondary), as a usage
window (`romacs-agent-usage'), or nil: named by its length (five_hour,
seven_day, N_minutes), one that says none as its place's on Codex's
plans, MONTHLY the plans whose first is a month."
  (when (and (hash-table-p window) (numberp (gethash "usedPercent" window)))
    (let ((mins (or (romacs-agent--value (gethash "windowDurationMins" window))
                    (pcase place ("primary" (if monthly 43200 300)) (_ 10080))))
          (resets (romacs-agent--value (gethash "resetsAt" window))))
      (romacs-agent-usage-window (romacs-agent--codex-window-name mins place) (/ (gethash "usedPercent" window) 100.0)
                                 (and (numberp resets) resets) :minutes mins))))

(defun romacs-agent--codex-window-name (mins place)
  "A window MINS long, at PLACE: five_hour, seven_day, N_minutes, else PLACE."
  (pcase mins (300 "five_hour") (10080 "seven_day") ((pred numberp) (format "%d_minutes" mins)) (_ place)))

(defun romacs-agent--codex-rollback (session records request)
  "The `thread/revert' taking SESSION's live thread back to before prompt
REQUEST: the turn it started, by the id its `turn/start' was answered
with, goes with every later one."
  (unless (and (romacs-agent--harness-live-p session) (romacs-agent--ready-p session))
    (user-error "Codex rolls back a thread it has loaded: resume the session first"))
  (let* ((input (gethash "in" (or (cl-find request records :key #'romacs-agent--record-request :test #'equal)
                                  (user-error "No such prompt in this session's conversation"))))
         (answer (and (equal (gethash "method" input) "turn/start")
                      (cl-find-if (lambda (record)
                                    (let ((out (gethash "out" record)))
                                      (and (hash-table-p out) (not (gethash "method" out))
                                           (equal (gethash "id" out) (gethash "id" input)))))
                                  records)))
         (turn (and answer (hash-table-p (gethash "result" (gethash "out" answer)))
                    (gethash "id" (gethash "turn" (gethash "result" (gethash "out" answer)))))))
    (unless turn
      (user-error (if (equal (gethash "method" input) "turn/steer")
                      "That message steered a turn: roll back to the turn's own prompt"
                    "Codex never started a turn for that prompt")))
    (romacs-agent--codex-request "thread/revert" (romacs-agent-request-id session)
                                 (romacs-mcp--object "threadId" (romacs-agent-harness-session session)
                                                     "beforeTurnId" turn))))

(defun romacs-agent--codex-thread (session number)
  "The request starting SESSION's thread: going on with the one it has, a
fork of the one its options' :fork names, else a new one."
  (let ((thread (romacs-agent-harness-session session))
        (fork (plist-get (romacs-agent-options session) :fork))
        (params (romacs-mcp--object "cwd" (romacs-agent-cwd session)
                                    "developerInstructions" (romacs-agent--instructions session))))
    (when-let* ((model (plist-get (romacs-agent-options session) :model))) (puthash "model" model params))
    (if (or thread fork)
        (progn (puthash "threadId" (or thread fork) params)
               ;; Its turns are in the journal already (a fork's, in its source's).
               (puthash "excludeTurns" t params)
               (romacs-agent--codex-request (if thread "thread/resume" "thread/fork") number params))
      (romacs-agent--codex-request "thread/start" number params))))

(defun romacs-agent--codex-text (text)
  (romacs-mcp--object "type" "text" "text" text "text_elements" []))

(defun romacs-agent--codex-items (text)
  "The input items of a message of TEXT, with the images attached to it,
each by its path, named in a caption before it."
  (vconcat (list (romacs-agent--codex-text text))
           (mapcan (lambda (file)
                     (list (romacs-agent--codex-text (romacs-agent--image-caption file))
                           (romacs-mcp--object "type" "localImage" "path" file)))
                   (seq-filter #'romacs-agent-image-file-p romacs-agent--message-images))))

(defconst romacs-agent--codex-modes
  '(("never dangerFullAccess user" :kind bypass :label "Bypass" :description "Full access, never ask")
    ("on-request workspaceWrite auto_review" :kind auto :label "Auto"
     :description "Workspace edits with auto reviewer")
    ("on-request workspaceWrite user" :kind edits :label "Accept edits"
     :description "Workspace writes, ask outside")
    ("untrusted readOnly user" :kind ask :label "Ask" :description "Read-only sandbox, ask for changes")
    ("plan" :kind plan :label "Plan" :description "Research and plan before making changes"))
  "Permission modes Codex offers.")

(defun romacs-agent--codex-apply-mode (mode params)
  "Apply a 3-word Codex permission MODE string to `turn/start' PARAMS."
  (pcase (split-string mode " ")
    (`(,approval ,sandbox ,reviewer)
     (puthash "approvalPolicy" approval params)
     (puthash "sandboxPolicy" (romacs-mcp--object "type" sandbox) params)
     (puthash "approvalsReviewer" reviewer params))))

(defun romacs-agent--codex-turn (session number items)
  "The `turn/start' of ITEMS, on SESSION's model and effort, its reasoning
summarized in detail."
  (let ((params (romacs-mcp--object "threadId" (romacs-agent-harness-session session) "input" items
                                    "summary" "detailed"))
        (options (romacs-agent-options session)))
    (when-let* ((model (plist-get options :model))) (puthash "model" model params))
    (when-let* ((effort (plist-get options :effort))) (puthash "effort" effort params))
    (when-let* ((mode (plist-get options :mode)))
      (romacs-agent--codex-apply-mode mode params))
    ;; A resumed thread keeps the tier it was made on whatever Codex's own
    ;; settings ask now; a turn's is the thread's from there on.
    (when romacs-agent-codex-service-tier
      (puthash "serviceTier" romacs-agent-codex-service-tier params))
    ;; Every turn says its mode, as T3 Code does: leaving plan mode clears
    ;; it.  Only to a Codex that was told this client speaks its
    ;; experimental API: one started before refuses the whole turn.
    (when-let* (((plist-get (romacs-agent-driver-state session) :experimental))
                (model (or (plist-get options :model) (romacs-agent-model session))))
      (puthash "collaborationMode"
               (romacs-mcp--object "mode" (if (plist-get options :plan) "plan" "default")
                                   "settings" (let ((settings (romacs-mcp--object "model" model)))
                                                (when-let* ((effort (plist-get options :effort)))
                                                  (puthash "reasoning_effort" effort settings))
                                                settings))
               params))
    (romacs-agent--codex-request "turn/start" number params)))

(defun romacs-agent--codex-input (session text id)
  "The message of TEXT: steering the turn running, else a new turn."
  (let ((items (romacs-agent--codex-items text))
        (turn (plist-get (romacs-agent-driver-state session) :turn)))
    (if turn
        (romacs-agent--codex-request "turn/steer" id
                                     (romacs-mcp--object "threadId" (romacs-agent-harness-session session)
                                                         "expectedTurnId" turn "input" items))
      (romacs-agent--codex-turn session id items))))

(defun romacs-agent--codex-interrupt (session)
  (when-let* ((turn (plist-get (romacs-agent-driver-state session) :turn)))
    (romacs-agent--codex-request "turn/interrupt" (romacs-agent-request-id session)
                                 (romacs-mcp--object "threadId" (romacs-agent-harness-session session)
                                                     "turnId" turn))))

(defun romacs-agent--codex-approval-id (run wire)
  "The approval id of request WIRE in RUN."
  (romacs-agent-driver-approval-id run wire))

(defun romacs-agent--codex-questions (params)
  "`item/tool/requestUserInput''s PARAMS as an `approval' event's
:questions (`romacs-agent--claude-questions''s shape).  Each takes words
of the user's own too: Codex marks every one isOther."
  (cl-loop for q across (gethash "questions" params)
           for options = (cl-loop for o across (or (romacs-agent--value (gethash "options" q)) [])
                                  collect (cons (gethash "label" o) (romacs-agent--value (gethash "description" o))))
           collect (list (gethash "question" q)
                         :header (romacs-agent--value (gethash "header" q))
                         :options (mapcar #'car options)
                         :notes (cl-remove-if (lambda (note) (member (cdr note) '(nil ""))) options)
                         :multi nil)))

(defun romacs-agent--codex-given-answers (params result)
  "The answers RESULT gives `requestUserInput''s PARAMS, as Claude's are:
a table from each question to its answers' labels, joined; nil when it
gives none."
  (let ((given (and (hash-table-p result) (gethash "answers" result))) (object (romacs-mcp--object)))
    (when (and (hash-table-p given) (hash-table-p params) (vectorp (gethash "questions" params)))
      (cl-loop for q across (gethash "questions" params)
               for answer = (gethash (gethash "id" q) given)
               for labels = (and (hash-table-p answer) (gethash "answers" answer))
               when (and (stringp (gethash "question" q)) (vectorp labels))
               do (puthash (gethash "question" q) (mapconcat (lambda (l) (format "%s" l)) labels ", ") object))
      (and (> (hash-table-count object) 0) object))))

(defun romacs-agent--codex-answers (params answers)
  "ANSWERS ((QUESTION . ANSWER) ...) as `requestUserInput''s answers, by
question id: an option by its label, other words as Codex's own client
gives them, a user_note."
  (let ((object (romacs-mcp--object)))
    (cl-loop for q across (gethash "questions" params)
             for answer = (string-trim (or (cdr (assoc (gethash "question" q) answers)) ""))
             for labels = (cl-loop for o across (or (romacs-agent--value (gethash "options" q)) [])
                                   collect (gethash "label" o))
             unless (string-empty-p answer)
             do (puthash (gethash "id" q)
                         (romacs-mcp--object "answers" (vector (if (member answer labels) answer
                                                                 (concat "user_note: " answer))))
                         object))
    object))

(defun romacs-agent--codex-respond (session request-id allow _message)
  "The answer to approval REQUEST-ID: what it asked when ALLOW, for the
rest of the session when ALLOW is (:always t), with the user's answers
when it asked questions; else declined (Codex takes no reason), a
question by no answers."
  (pcase-let ((`(,wire ,method ,params) (gethash request-id (romacs-agent-approvals session)))
              (always (and (consp allow) (plist-get allow :always))))
    (romacs-mcp--object
     "id" wire
     "result" (pcase method
                ("item/permissions/requestApproval"
                 (romacs-mcp--object "permissions" (if allow (gethash "permissions" params) (romacs-mcp--object))
                                     "scope" (if always "session" "turn")))
                ("item/tool/requestUserInput"
                 (romacs-mcp--object "answers" (romacs-agent--codex-answers
                                                params (and (consp allow) (plist-get allow :answers)))))
                (_ (romacs-mcp--object "decision" (cond (always "acceptForSession") (allow "accept") (t "decline"))))))))

(defun romacs-agent--codex-select (session model effort)
  "Nothing to write: each turn names its model and effort.  Neither can be
cleared in a live thread: `restart' then."
  (let ((now (romacs-agent--selection session)))
    (when (or (and (plist-get now :model) (not model)) (and (plist-get now :effort) (not effort)))
      'restart)))

;;; The models it offers

(defun romacs-agent--codex-models (result)
  "The model rows of RESULT, `model/list''s: each by the model a turn
names, its label, efforts and default effort."
  (cl-loop for model across (or (romacs-agent--value (gethash "data" result)) [])
           for id = (gethash "model" model)
           for efforts = (romacs-agent--value (gethash "supportedReasoningEfforts" model))
           when (stringp id)
           collect (cons id (list :label (or (romacs-agent--value (gethash "displayName" model)) id)
                                  :default-model (eq (gethash "isDefault" model) t)
                                  :efforts (cl-loop for option across (or efforts [])
                                                    collect (gethash "reasoningEffort" option))
                                  :default-effort (romacs-agent--value (gethash "defaultReasoningEffort" model))))))

(defun romacs-agent--codex-probed-models (line)
  "What LINE says to the models probe, or nil: its `model/list''s rows,
or why it, or the `initialize' before it, failed."
  (let ((error (romacs-agent--codex-error line)))
    (pcase (gethash "id" line)
      ("initialize:1" (and error (list :error error)))
      ("model/list:2" (if error (list :error error)
                        (list :models (romacs-agent--codex-models (gethash "result" line))))))))

(defun romacs-agent--codex-models-probe (instance)
  "How INSTANCE's Codex is asked for its models with no session
\(`:models-probe'): an `app-server' of its own, `initialize', then
`model/list' of the models its picker shows."
  (list :argv (append (list (plist-get instance :program) "app-server") (plist-get instance :arguments))
        :input (mapconcat (lambda (object) (concat (json-serialize object) "\n"))
                          (list (romacs-agent--codex-initialize 1)
                                (romacs-mcp--object "method" "initialized")
                                (romacs-agent--codex-request "model/list" 2 (romacs-mcp--object)))
                          "")
        :read #'romacs-agent--codex-probed-models))

;;; Its startup, and what it is owed

(defun romacs-agent--codex-owed-line (session owed)
  "The line OWED stands for: a refusal of a request Romacs does not
answer, or a message a steer missed its turn with, as a new turn."
  (pcase owed
    (`(:reply ,id ,method)
     (romacs-agent-driver-rpc-refuse id method))
    (`(:turn ,steer ,text ,images . ,rest)
     ;; Another session's message goes as it was steered, in its envelope.
     (let ((line (romacs-agent--codex-turn session (romacs-agent-request-id session)
                                           (let ((romacs-agent--message-images images))
                                             (romacs-agent--codex-items
                                              (if (car rest) (romacs-agent--messages-text (car rest) text session) text))))))
       ;; Its echo is known by the steer it stands for.
       (puthash "clientUserMessageId" steer (gethash "params" line))
       line))))

(defun romacs-agent--codex-owed-now (session)
  "The line SESSION's harness is owed first now: a refusal always; a
missed steer's turn not while something holds the session (a renewal's
note, a rollback): that one waits, and goes with the conversation it is
left to (`romacs-agent--codex-owed-turns')."
  (let ((owed (plist-get (romacs-agent-driver-state session) :owed)))
    (if (romacs-agent--held-p session)
        (cl-find :reply owed :key #'car)
      (car owed))))

(defun romacs-agent--codex-owed-turns (session)
  "The messages SESSION's harness is owed as turns of their own (missed
steers): each (TEXT IMAGES), oldest first."
  (cl-loop for owed in (plist-get (romacs-agent-driver-state session) :owed)
           when (eq (car owed) :turn) collect (list (nth 2 owed) (nth 3 owed))))

(defun romacs-agent--codex-initialize (number)
  "Romacs's `initialize', its id NUMBER."
  (romacs-agent--codex-request
   "initialize" number
   (romacs-mcp--object "clientInfo" (romacs-mcp--object "name" "romacs" "title" "Romacs" "version" emacs-version)
                       "capabilities" (romacs-mcp--object "experimentalApi" t "requestAttestation" :false
                                                          "optOutNotificationMethods" ["turn/diff/updated"]))))

(defun romacs-agent--codex-startup-action (state)
  "Return the next Codex startup action from the echoed driver STATE."
  (let ((sent (plist-get state :sent)))
    (cond ((plist-get state :thread) :ready)
          ((null sent) :initialize)
          ((and (equal sent "initialize") (plist-get state :initialized)) :initialized)
          ((equal sent "initialized") :thread))))

(defun romacs-agent--codex-next (session)
  "Return the next line owed to Codex, or SESSION's next startup step."
  (let ((state (romacs-agent-driver-state session)))
    (or (when-let* ((owed (romacs-agent--codex-owed-now session)))
          (romacs-agent--codex-owed-line session owed))
        (pcase (romacs-agent--codex-startup-action state)
          (:ready :ready)
          (:initialize (romacs-agent--codex-initialize (romacs-agent-request-id session)))
          (:initialized (romacs-mcp--object "method" "initialized"))
          (:thread (romacs-agent--codex-thread session (romacs-agent-request-id session)))))))

(defun romacs-agent--codex-paid (owed test)
  "The handshake event dropping the first of OWED that TEST accepts."
  (romacs-agent-driver-paid owed test))

(defun romacs-agent--codex-message (state object)
  "The events of message OBJECT from the prior driver STATE: for a steer
what to do should it miss its turn.  A missed steer's turn is its
message again: its text and record (another session's) the steer's."
  (let* ((params (gethash "params" object))
         (steer (romacs-agent--value (gethash "clientUserMessageId" params)))
         (owed (and steer (cl-find-if (lambda (owed) (and (eq (car owed) :turn) (equal (cadr owed) steer)))
                                      (plist-get state :owed))))
         (text (if owed (nth 2 owed) (romacs-agent--text-of (gethash "input" params))))
         (messages (if owed (nth 4 owed) (romacs-agent--messages-of (gethash "romacsMessages" object))))
         (images (append (or (gethash "images" object)
                             (cl-loop for item across (gethash "input" params)
                                      when (equal (gethash "type" item) "localImage") collect (gethash "path" item)))
                         nil)))
    (append (list (append (list :type 'input :text text :images images) (and messages (list :messages messages))))
            (if (equal (gethash "method" object) "turn/steer")
                (list (list :type 'handshake
                            :state (list :steers (cons (list (gethash "id" object) text images messages)
                                                       (plist-get state :steers)))))
              (and steer (romacs-agent--codex-paid
                          (plist-get state :owed) (lambda (owed) (and (eq (car owed) :turn) (equal (cadr owed) steer)))))))))

(defun romacs-agent--codex-answered (id asked result)
  "Decode reply RESULT to approval ID with the ASKED input."
  (list (list :type 'answered :request-id id
              :answers (romacs-agent--codex-given-answers asked result)
              :behavior (if (or (member (gethash "decision" result) '("accept" "acceptForSession"))
                                (cl-some (lambda (key)
                                           (let ((given (gethash key result)))
                                             (and (hash-table-p given) (> (hash-table-count given) 0))))
                                         '("permissions" "answers")))
                            "allow" "deny"))))

(defun romacs-agent--codex-decode-input (object context)
  "Decode OBJECT written to Codex, using the prior CONTEXT."
  (let ((method (gethash "method" object))
        (id (gethash "id" object))
        (state (plist-get context :state)))
    (cond
     ((member method '("turn/start" "turn/steer")) (romacs-agent--codex-message state object))
     ((member method '("initialize" "initialized" "thread/start" "thread/resume" "thread/fork"))
      (list (list :type 'handshake
                  :state (append (list :sent (if (string-prefix-p "thread/" method) "thread" method))
                                 (and (equal method "initialize")
                                      (eq (gethash "experimentalApi" (gethash "capabilities" (gethash "params" object))) t)
                                      (list :experimental t))))))
     ((null method)
      (let* ((approval (romacs-agent--codex-approval-id (plist-get state :run) id))
             (request (plist-get context :request)))
        (if request
            (romacs-agent--codex-answered approval (nth 2 request) (gethash "result" object))
          (romacs-agent--codex-paid (plist-get state :owed)
                                   (lambda (owed) (and (eq (car owed) :reply) (equal (cadr owed) id))))))))))

;;; What it writes

(defun romacs-agent--codex-error (object)
  "The message of OBJECT's error, or nil."
  (romacs-agent-driver-rpc-error object))

(defun romacs-agent--codex-mode (result)
  "The permission mode a thread's start RESULT says, as Codex puts it:
its approval policy, sandbox and approvals reviewer, one word each, or
nil when it says no policy."
  (let ((approval (romacs-agent--value (gethash "approvalPolicy" result)))
        (sandbox (romacs-agent--value (gethash "sandbox" result))))
    (when approval
      (string-join (list (if (stringp approval) approval "granular")
                         (or (and (hash-table-p sandbox) (romacs-agent--value (gethash "type" sandbox))) "?")
                         (or (romacs-agent--value (gethash "approvalsReviewer" result)) "user"))
                   " "))))

(defun romacs-agent--codex-mode-kind (mode)
  "Codex's permission MODE (`romacs-agent--codex-mode') among every
harness's (`romacs-agent-mode-kind')."
  (pcase-let ((`(,approval ,sandbox ,reviewer) (split-string mode " ")))
    (cond ((and (equal approval "never") (member sandbox '("dangerFullAccess" "externalSandbox"))) 'bypass)
          ((equal reviewer "auto_review") 'auto)
          ((equal sandbox "workspaceWrite") 'edits)
          ((member approval '("untrusted" "on-request" "granular")) 'ask))))

(defun romacs-agent--codex-answer (state model interrupted id object &optional mode)
  "Decode the answer OBJECT for request ID, with driver STATE.
MODEL is the configured fallback.  INTERRUPTED says a prior turn was cut.
MODE, when non-nil, is the session's configured `:mode' override."
  (let ((result (romacs-agent--value (gethash "result" object)))
        (error (romacs-agent--codex-error object))
        (method (romacs-agent-driver-rpc-method id)))
    (pcase method
      ((guard (and error (member method '("initialize" "thread/start" "thread/resume" "thread/fork"))))
       (list (list :type 'error :text (format "Codex could not start: %s" error))))
      ("initialize" (list (list :type 'handshake :state (list :initialized t))))
      ((or "thread/start" "thread/resume" "thread/fork")
       (let* ((thread-obj (gethash "thread" result))
              (thread (gethash "id" thread-obj))
              (title (romacs-agent--value (gethash "name" thread-obj)))
              (selected-model (or (romacs-agent--value (gethash "model" result)) model))
              (effort (romacs-agent--value (gethash "reasoningEffort" result))))
         (append (list (list :type 'handshake :state
                             (append (list :thread thread)
                                     (and (stringp effort) (list :reported-effort (cons selected-model effort)))))
                       (append (list :type 'session :harness-session thread :model selected-model)
                               (when-let* ((reported (or mode (romacs-agent--codex-mode result))))
                                 (list :permission-mode reported))))
                 (and (stringp title) (list (list :type 'title :title title)))
                 (when interrupted
                   (list (list :type 'done :error t :interrupted t :reason "Cut short when Codex stopped"))))))
      ("turn/start"
       (cond (error (list (list :type 'done :error t :text error :reason error)))
             ;; Acknowledged after its end: it stays over.
             ((member (gethash "id" (gethash "turn" result)) (plist-get state :ended))
              nil)
             (t (list (list :type 'handshake :state (list :turn (gethash "id" (gethash "turn" result))))))))
      ("turn/steer" (romacs-agent--codex-steered state id error))
      ;; An interrupt that found the turn over has nothing to say.
      ("turn/interrupt" nil)
      ("thread/revert" (if error
                           (list (list :type 'error :text (format "Codex could not roll back: %s" error))
                                 (list :type 'reverted :error error))
                         (list (list :type 'reverted))))
      (_ (and error (list (list :type 'error :text error)))))))

(defun romacs-agent--codex-steered (state id error)
  "Steer ID answered: done with, or, failed with ERROR (its turn ended
first), owed as a turn of its own."
  (let* ((steer (assoc id (plist-get state :steers)))
         (steers (remove steer (plist-get state :steers))))
    (if (not (and error steer))
        (list (list :type 'handshake :state (list :steers steers)))
      (list (list :type 'status :text (format "Not steered (%s): sent as a new turn" error))
            (list :type 'handshake
                  :state (list :steers steers
                               :owed (append (plist-get state :owed) (list (cons :turn steer)))))))))

(defun romacs-agent--codex-request-event (id request)
  "Describe Codex REQUEST with handle ID, or nil if unsupported."
  (pcase-let* ((`(,_ ,method ,params) request)
               (user (equal method "item/tool/requestUserInput"))
               (`(,tool ,input)
                (pcase method
                  ("item/commandExecution/requestApproval"
                   (list "Bash" (romacs-mcp--object "command" (romacs-agent--value (gethash "command" params))
                                                   "cwd" (romacs-agent--value (gethash "cwd" params)))))
                  ("item/fileChange/requestApproval"
                   (list "Edit" (romacs-mcp--object "grantRoot" (or (romacs-agent--value (gethash "grantRoot" params))
                                                                   :null))))
                  ("item/permissions/requestApproval" (list "Permissions" (gethash "permissions" params)))
                  ("item/tool/requestUserInput" (list "Question" params)))))
    (when tool
      (list :type 'approval :request-id id :tool tool :input input
            :questions (and user (romacs-agent--codex-questions params))
            :user user :description (romacs-agent--value (gethash "reason" params))))))

(defun romacs-agent--codex-asked (state id method params)
  "The events of request ID, METHOD with PARAMS, Codex asks of Romacs:
An approval or questions go to the user.  STATE holds the run and its
owed lines."
  (let* ((wire (list id method params))
         (handle (romacs-agent--codex-approval-id (plist-get state :run) id))
         ;; Answers are journaled and shown.
         (secret (and (equal method "item/tool/requestUserInput")
                      (cl-some (lambda (q) (eq (gethash "isSecret" q) t)) (gethash "questions" params))))
         (event (unless secret (romacs-agent--codex-request-event handle wire))))
    (if event
        (list (append event (list :approval-wire wire)))
      (append (when secret
                (list (list :type 'status :text "Codex asked for a secret: answer it in Codex's own client")))
              (list (list :type 'handshake
                          :state (list :owed (append (plist-get state :owed)
                                                     (list (list :reply id method))))))))))

(defun romacs-agent--codex-tool (item)
  "An item's tool name and input, for the tool block."
  (pcase (gethash "type" item)
    ("commandExecution" (list "Bash" (romacs-mcp--object "command" (gethash "command" item))))
    ("mcpToolCall" (list (format "mcp__%s__%s" (gethash "server" item) (gethash "tool" item))
                         (gethash "arguments" item)))
    ("dynamicToolCall" (list (gethash "tool" item) (gethash "arguments" item)))
    ("fileChange" (list "Edit" (romacs-mcp--object "changes" (gethash "changes" item))))
    ("webSearch" (list "WebSearch" (romacs-mcp--object "query" (gethash "query" item))))
    ("collabAgentToolCall"
     (list (pcase (gethash "tool" item)
             ("spawnAgent" "Start subagent") ("sendInput" "Message subagent")
             ("resumeAgent" "Resume subagent") ("wait" "Wait for subagents")
             ("closeAgent" "Close subagent") (_ "Subagent action"))
           (romacs-mcp--object "prompt" (gethash "prompt" item :null)
                               "receivers" (gethash "receiverThreadIds" item []))))
    (type (list type nil))))

(defun romacs-agent--codex-output (item)
  (let ((output (or (romacs-agent--value (gethash "aggregatedOutput" item))
                    (romacs-agent--value (gethash "result" item))
                    (romacs-agent--value (gethash "contentItems" item))
                    (romacs-agent--value (gethash "error" item)) "")))
    (cond ((stringp output) output)
          ((vectorp output) (romacs-agent--text-of output))
          ((and (hash-table-p output) (gethash "content" output)) (romacs-agent--text-of (gethash "content" output)))
          ((and (hash-table-p output) (gethash "message" output)) (gethash "message" output))
          (t (romacs-agent--json output)))))

(defun romacs-agent--codex-tool-events (id item completed shown)
  "Decode tool ITEM by ID, whose start is already SHOWN and whose end is COMPLETED."
  (let ((started (unless shown
                   (pcase-let ((`(,name ,input) (romacs-agent--codex-tool item)))
                     (list (list :type 'tool :state 'started :id id :name name :input input)))))
        (failed (or (member (gethash "status" item) '("failed" "declined"))
                    (eq (gethash "success" item) :false)
                    (let ((exit (gethash "exitCode" item))) (and (integerp exit) (/= 0 exit))))))
    (append started
            (when completed
              (list (list :type 'tool :state (if failed 'failed 'completed) :id id
                          ;; Its input as it ended: some items fill theirs in
                          ;; only then (a web search's query).
                          :input (cadr (romacs-agent--codex-tool item))
                          :output (romacs-agent--codex-output item)))))))

(defun romacs-agent--codex-agent-event (id state &optional title activity)
  "A worker with ID in STATE, with TITLE and ACTIVITY when supplied."
  (when (and (stringp id) state)
    (list :type 'task :id id :task id :state state :subagent t :background t
          :title title :activity activity)))

(defun romacs-agent--codex-collab-events (item)
  "Worker state snapshots from a completed collaboration ITEM."
  (let ((states (gethash "agentsStates" item))
        (tool (gethash "tool" item))
        (title (and (equal (gethash "tool" item) "spawnAgent")
                    (romacs-agent--value (gethash "prompt" item)))))
    (when (hash-table-p states)
      (cl-loop for id in (sort (hash-table-keys states) #'string<)
               for snapshot = (gethash id states)
               for state = (and (hash-table-p snapshot)
                                (pcase (gethash "status" snapshot)
                                  ((or "pendingInit" "running")
                                   (when (member tool '("spawnAgent" "resumeAgent" "sendInput")) 'started))
                                  ("completed" 'completed)
                                  ((or "errored" "notFound") 'failed)
                                  ((or "interrupted" "shutdown") 'stopped)))
               for event = (romacs-agent--codex-agent-event id state title)
               when event collect event))))

(defun romacs-agent--codex-activity-event (item)
  "The worker lifecycle event of an app-server activity ITEM, if known."
  (let* ((kind (gethash "kind" item))
         (title (romacs-agent--value (gethash "agentPath" item)))
         (state (pcase kind ("started" 'started) ("interacted" 'progress)
                            ("interrupted" 'stopped) ("completed" 'completed)))
         (event (romacs-agent--codex-agent-event (gethash "agentThreadId" item) state
                                                 (and (stringp title) (file-name-nondirectory title))
                                                 (and (eq state 'progress) "Message sent"))))
    (if (and event (memq state '(completed stopped))) (plist-put event :summary title) event)))

(defun romacs-agent--codex-child-progress (thread method params)
  "A progress event for worker THREAD's app-server METHOD and PARAMS."
  (when-let* (((equal method "item/started"))
              (item (gethash "item" params))
              ((hash-table-p item))
              (activity (pcase (gethash "type" item)
                          ("commandExecution"
                           (let ((command (romacs-agent--value (gethash "command" item))))
                             (if (and (stringp command) (not (string-empty-p command))) command "Running a command")))
                          ("reasoning" "Thinking")
                          ("agentMessage" "Writing a reply")
                          ((or "fileChange" "webSearch" "mcpToolCall" "dynamicToolCall")
                           (car (romacs-agent--codex-tool item))))))
    (list (romacs-agent--codex-agent-event thread 'progress nil activity))))

(defun romacs-agent--codex-item (session item completed &optional id)
  "The events of ITEM, started or COMPLETED; ID, when given, names it."
  (let ((id (or id (gethash "id" item))) (type (gethash "type" item)))
    (romacs-agent--codex-decode-item type id item completed
                                    (romacs-agent--codex-item-shown-p session type id))))

(defun romacs-agent--codex-item-shown-p (session type id)
  "Whether SESSION has already shown an item of TYPE under ID."
  (gethash id (if (member type '("agentMessage" "reasoning"))
                  (romacs-agent-streamed session)
                (romacs-agent-tools session))))

(defun romacs-agent--codex-decode-item (type id item completed shown)
  "Decode ITEM of TYPE by ID, with its COMPLETED and SHOWN flags."
  (pcase type
    ("agentMessage"
     (when completed
       (let ((text (gethash "text" item)))
         (list (list :type 'record-state :state (list :reply text))
               (list :type 'delta :text (if shown "\n" (concat text "\n")) :message id)
               (list :type 'message-end :message id)))))
    ("reasoning"
     (when (and completed (not shown))
       (let ((text (mapconcat #'identity (append (or (romacs-agent--value (gethash "summary" item))
                                                     (romacs-agent--value (gethash "content" item))
                                                     (and (stringp (gethash "text" item)) (list (gethash "text" item))))
                                                 nil)
                              "\n\n")))
         (unless (string-empty-p text) (list (list :type 'thinking :text text))))))
    ("contextCompaction" (when completed (list (list :type 'status :text "Context compacted"))))
    ;; A plan proposed (plan mode): the completed item is the plan, no
    ;; request; proceeding with it is leaving plan mode (:proceed).
    ("plan" (when (and completed (stringp (gethash "text" item)))
              (list (list :type 'plan :text (gethash "text" item) :proceed t))))
    ("subAgentActivity"
     (when-let* (((or completed (equal (gethash "kind" item) "started")))
                 (event (romacs-agent--codex-activity-event item)))
       (list event)))
    ("collabAgentToolCall"
     (append (romacs-agent--codex-tool-events id item completed shown)
             (and completed (romacs-agent--codex-collab-events item))))
    ((or "userMessage" "hookPrompt" "todo_list" "error") nil)
    (_ (romacs-agent--codex-tool-events id item completed shown))))

(defun romacs-agent--codex-plan (params marks)
  "Format a plan update from PARAMS, using MARKS by step status."
  (let ((steps (mapconcat (lambda (step)
                            (concat (or (alist-get (gethash "status" step) marks nil nil #'equal)
                                        (alist-get 'default marks)) " "
                                    (gethash "step" step)))
                          (gethash "plan" params) "  ")))
    (concat "Plan: " (if-let* ((why (romacs-agent--value (gethash "explanation" params)))) (concat why "  ") "") steps)))

(defun romacs-agent--codex-done (turn reply window)
  "Decode the end of TURN using the prior REPLY and context WINDOW."
  (let* ((status (gethash "status" turn))
         (reason (or (romacs-agent--codex-error turn) (and (equal status "interrupted") "Interrupted")))
         (ms (gethash "durationMs" turn)))
    (list :type 'done :text reply :error (not (equal status "completed"))
          :interrupted (equal status "interrupted") :reason reason :duration (and (numberp ms) (/ ms 1000.0))
          ;; Refused at its account's usage limit, or its sign-in refused.
          :limit (romacs-agent--codex-error-is turn "usageLimitExceeded")
          :failure (and (romacs-agent--codex-error-is turn "unauthorized") 'authentication)
          :context-window window)))

(defun romacs-agent--codex-error-is (turn info)
  "Whether TURN's error says INFO, its codexErrorInfo."
  (let ((error (gethash "error" turn)))
    (and (hash-table-p error) (equal (gethash "codexErrorInfo" error) info))))

(defun romacs-agent--codex-credentials-stamp (home)
  "The stamp of the sign-in kept at HOME (`:credentials-stamp' of
`romacs-agent-define-harness'), its auth.json's (`romacs-agent--file-stamp'):
Codex rewrites that file as its user signs in or it renews the sign-in.
Nil with none."
  (romacs-agent--file-stamp (expand-file-name "auth.json" home)))

(defun romacs-agent--codex-turn-started-events (state params)
  "Decode the start of a Codex turn from driver STATE and PARAMS."
  (let ((turn (gethash "id" (gethash "turn" params))))
    (cons '(:type record-state :state (:reply nil))
          (unless (member turn (plist-get state :ended))
            (list (list :type 'handshake :state (list :turn turn)))))))

(defun romacs-agent--codex-turn-completed-events (state reply params)
  "Decode completed turn PARAMS with driver STATE and last REPLY."
  (let* ((turn (gethash "turn" params)) (id (gethash "id" turn)))
    ;; The last few ended: an acknowledgement may come after its end.
    (list (list :type 'handshake
                :state (list :turn (unless (equal id (plist-get state :turn)) (plist-get state :turn))
                             :ended (seq-take (cons id (plist-get state :ended)) 8)))
          (romacs-agent--codex-done turn reply (plist-get state :window)))))

(defun romacs-agent--codex-rate-limits-events (params)
  "Decode Codex account usage PARAMS into a `rate-limit' patch of its
account's limits (`romacs-agent-usage'): its main allowance's windows,
not a model's own."
  (let* ((limits (gethash "rateLimits" params))
         (id (and (hash-table-p limits) (romacs-agent--value (gethash "limitId" limits))))
         (plan (and (hash-table-p limits) (romacs-agent--value (gethash "planType" limits))))
         (monthly (member plan '("free" "go")))
         (windows (and (hash-table-p limits) (member id '(nil "codex"))
                       (delq nil (list (romacs-agent--codex-window (gethash "primary" limits) "primary" monthly)
                                       (romacs-agent--codex-window (gethash "secondary" limits) "secondary" monthly))))))
    (when windows
      (list (append (list :type 'rate-limit :windows windows) (and (stringp plan) (list :plan plan)))))))

(defun romacs-agent--codex-token-usage-events (state params)
  "Decode context usage PARAMS with the previous window in STATE."
  (let* ((usage (gethash "tokenUsage" params))
         (window (romacs-agent--value (gethash "modelContextWindow" usage))))
    (append (list (list :type 'usage :context-used (gethash "totalTokens" (gethash "last" usage))))
            (when (and window (not (eql window (plist-get state :window))))
              (list (list :type 'handshake :state (list :window window)))))))

(defun romacs-agent--codex-notified (context method params)
  "Decode notification METHOD with PARAMS and prior CONTEXT."
  (let ((state (plist-get context :state)))
    (pcase method
      ("turn/started" (romacs-agent--codex-turn-started-events state params))
      ("turn/completed" (romacs-agent--codex-turn-completed-events state (plist-get context :reply) params))
      ((or "item/started" "item/completed")
       (let ((item (gethash "item" params)))
         (romacs-agent--codex-decode-item (gethash "type" item) (gethash "id" item) item
                                         (equal method "item/completed") (plist-get context :shown))))
      ("item/agentMessage/delta"
       (let ((id (gethash "itemId" params)))
         (list (list :type 'record-state :state (list :streamed id))
               (list :type 'delta :text (gethash "delta" params) :message id))))
      ("item/reasoning/summaryTextDelta"
       (list (list :type 'record-state :state (list :streamed (gethash "itemId" params)))
             (list :type 'thinking :text (gethash "delta" params))))
      ("item/commandExecution/outputDelta" (list (list :type 'tool-output :id (gethash "itemId" params) :text (gethash "delta" params))))
      ("item/mcpToolCall/progress"
       (when-let* ((message (romacs-agent--value (gethash "message" params))))
         (list (list :type 'tool-output :id (gethash "itemId" params) :text (concat message "\n")))))
      ("item/reasoning/summaryPartAdded"
       (when (> (gethash "summaryIndex" params 0) 0) (list (list :type 'thinking :text "\n\n"))))
      ("turn/plan/updated" (list (list :type 'status :text (romacs-agent--codex-plan params (plist-get context :marks)))))
      ("account/rateLimits/updated" (romacs-agent--codex-rate-limits-events params))
      ("thread/tokenUsage/updated" (romacs-agent--codex-token-usage-events state params))
      ((or "thread/name/updated" "thread/started")
       (let* ((thread (romacs-agent--value (gethash "thread" params)))
              (name (or (romacs-agent--value (gethash "threadName" params))
                        (and (hash-table-p thread) (romacs-agent--value (gethash "name" thread))))))
         (and (stringp name) (list (list :type 'title :title name)))))
      ("error"
       (let ((text (romacs-agent--codex-error params)))
         (if (eq (gethash "willRetry" params) t) (list (list :type 'status :text (format "Retrying: %s" text)))
           (list (list :type 'error :text text)))))
      ("serverRequest/resolved"
       (when-let* ((id (plist-get context :resolved))) (list (list :type 'answered :request-id id :how 'harness))))
      ("model/rerouted" (list (list :type 'status :text (format "Model rerouted to %s" (gethash "toModel" params)))))
      ((or "warning" "configWarning" "deprecationNotice")
       (list (list :type 'status :text (or (gethash "message" params) (gethash "summary" params)))))
      ((or "thread/status/changed" "thread/settings/updated" "thread/compacted" "thread/readState/changed"
           "mcpServer/startupStatus/updated" "remoteControl/status/changed" "skills/changed" "turn/diff/updated"
           "item/fileChange/outputDelta" "item/fileChange/patchUpdated" "item/reasoning/textDelta" "item/plan/delta"
           "hook/started" "hook/completed" "turn/moderationMetadata")
       nil)
      ((pred (string-prefix-p "account/")) nil)
      (_ (list (list :type 'unknown :raw params :method method))))))

;;; `codex exec --json''s lines, as earlier sessions journaled them

(defun romacs-agent--codex-exec-item-type (item)
  "Return an exec ITEM's type in app-server's words."
  (pcase (gethash "type" item)
    ("agent_message" "agentMessage") ("command_execution" "commandExecution")
    ("mcp_tool_call" "mcpToolCall") ("file_change" "fileChange") ("web_search" "webSearch")
    (type type)))

(defun romacs-agent--codex-exec-item (item)
  "An exec run's ITEM in the app-server's words."
  (let ((item (copy-hash-table item)))
    (pcase-dolist (`(,old . ,new) '(("aggregated_output" . "aggregatedOutput") ("exit_code" . "exitCode")))
      (when-let* ((value (gethash old item))) (puthash new value item)))
    (puthash "type" (romacs-agent--codex-exec-item-type item) item)
    item))

(defun romacs-agent--codex-exec-events (context line)
  "Decode a journaled `codex exec --json' LINE with prior CONTEXT."
  (cl-flet ((item (completed)
              (let ((item (romacs-agent--codex-exec-item (gethash "item" line))))
                (romacs-agent--codex-decode-item (gethash "type" item) (plist-get context :id) item
                                                completed (plist-get context :shown)))))
    (pcase (gethash "type" line)
      ("thread.started" (list (list :type 'session :harness-session (gethash "thread_id" line)
                                    :model (plist-get context :model))))
      ("turn.started" '((:type record-state :state (:reply nil))))
      ("item.started" (item nil))
      ("item.updated" nil)
      ("item.completed" (item t))
      ("turn.completed" (list (list :type 'done :text (plist-get context :reply))))
      ("turn.failed" (list (list :type 'done :error t :text (or (romacs-agent--codex-error line) "turn failed"))))
      ("error" (list (list :type 'error :text (gethash "message" line))))
      (_ (list (list :type 'unknown :raw line))))))

(defun romacs-agent--codex-goal-events (method params)
  "Decode Codex's goal notification METHOD with PARAMS."
  (let* ((thread (gethash "threadId" params))
         (goal (gethash "goal" params))
         (status (and (hash-table-p goal) (gethash "status" goal))))
    (when (and (stringp thread) (or (stringp status) (equal method "thread/goal/cleared")))
      (list (list :type 'handshake
                  :state (list :renew-block
                               (when (and status (not (equal status "complete")))
                                 (cons thread "Codex keeps the unfinished goal on this thread"))))))))

(defun romacs-agent--codex-other-thread-p (own params)
  "Whether PARAMS identifies a thread other than the session's OWN."
  (let ((thread (and (hash-table-p params) (gethash "threadId" params))))
    (and own (stringp thread) (not (equal own thread)))))

(defun romacs-agent--codex-notification-context (session method params)
  "Read the values needed for Codex notification METHOD with PARAMS."
  (pcase method
    ((or "turn/started" "thread/tokenUsage/updated") (list :state (romacs-agent-driver-state session)))
    ("turn/completed" (list :state (romacs-agent-driver-state session) :reply (romacs-agent-reply session)))
    ((or "item/started" "item/completed")
     (let ((item (gethash "item" params)))
       (list :shown (romacs-agent--codex-item-shown-p session (gethash "type" item) (gethash "id" item)))))
    ("serverRequest/resolved"
     (let ((id (romacs-agent--codex-approval-id (plist-get (romacs-agent-driver-state session) :run)
                                              (gethash "requestId" params))))
       (list :resolved (and (gethash id (romacs-agent-approvals session)) id))))
    ("turn/plan/updated"
     (list :marks (list (cons "completed" (romacs-agent-glyph 'ok))
                        (cons "inProgress" (romacs-agent-glyph 'step-doing))
                        (cons 'default (romacs-agent-glyph 'step-todo)))))))

(defun romacs-agent--codex-exec-context (session line)
  "Read the values needed for an older Codex exec LINE."
  (pcase (gethash "type" line)
    ("thread.started" (list :model (plist-get (romacs-agent-options session) :model)))
    ("turn.completed" (list :reply (romacs-agent-reply session)))
    ((or "item.started" "item.completed")
     ;; Its ids count from item_0 every run.
     (let* ((item (gethash "item" line))
            (id (format "%d:%s" (romacs-agent-turns session) (gethash "id" item))))
       (list :id id :shown (romacs-agent--codex-item-shown-p session
                                                           (romacs-agent--codex-exec-item-type item) id))))))

(defun romacs-agent--codex-decode-context (session direction line)
  "Read the values needed to decode Codex LINE in DIRECTION."
  (let ((state (romacs-agent-driver-state session))
        (method (gethash "method" line))
        (id (gethash "id" line)))
    (cond ((eq direction 'in)
           (list :state state :request (unless method
                                          (gethash (romacs-agent--codex-approval-id (plist-get state :run) id)
                                                   (romacs-agent-approvals session)))))
          ((gethash "type" line) (romacs-agent--codex-exec-context session line))
          ((and method id) (list :state state))
          ((not method)
           (let ((options (romacs-agent-options session)))
             (list :state state :model (plist-get options :model) :mode (plist-get options :mode)
                   :interrupted (romacs-agent-interrupted session))))
          (t (let ((own (romacs-agent-harness-session session)) (params (gethash "params" line)))
               (nconc (list :thread own)
                      (unless (romacs-agent--codex-other-thread-p own params)
                        (romacs-agent--codex-notification-context session method params))))))))

(defun romacs-agent--codex-decode (direction line context)
  "Decode Codex LINE in DIRECTION using CONTEXT."
  (if (eq direction 'in)
      (romacs-agent--codex-decode-input line context)
    (romacs-agent--codex-decode-output line context)))

(defun romacs-agent--codex-decode-output (line context)
  "Decode a Codex app-server or older exec output LINE with CONTEXT."
  (let* ((method (gethash "method" line)) (id (gethash "id" line))
         (params (gethash "params" line))
         (state (plist-get context :state)))
    (cond ((gethash "type" line) (romacs-agent--codex-exec-events context line))
          ((and method id) (romacs-agent--codex-asked state id method params))
          ((and method (romacs-agent--codex-other-thread-p (plist-get context :thread) params))
           (romacs-agent--codex-child-progress (gethash "threadId" params) method params))
          ((and (hash-table-p params) (member method '("thread/goal/updated" "thread/goal/cleared")))
           (romacs-agent--codex-goal-events method params))
          (method (romacs-agent--codex-notified context method params))
          (t (romacs-agent--codex-answer state (plist-get context :model)
                                        (plist-get context :interrupted) id line
                                        (plist-get context :mode))))))

(defun romacs-agent--codex-conversation-files (home session)
  "The files under HOME, relative to it, that hold SESSION's Codex
thread: its rollout, wherever its day put it."
  (when-let* ((thread (romacs-agent-harness-session session)))
    (mapcar (lambda (rollout) (file-relative-name rollout home))
            (file-expand-wildcards (expand-file-name (format "sessions/*/*/*/rollout-*-%s.jsonl" thread) home)))))

(defun romacs-agent--codex-log-path (session)
  "Existing Codex rollout JSONL path for SESSION, or nil for a fresh thread."
  (when-let* ((thread (romacs-agent-harness-session session))
              (home (romacs-agent--home 'codex (romacs-agent-config-dir session))))
    (romacs-agent-codex-history--find home thread)))

(romacs-agent-define-harness 'codex
  :display "Codex" :icon 'codex :t3-driver "codex"
  :config-variable "CODEX_HOME" :config-default "~/.codex"
  :program-option 'romacs-agent-codex-program :arguments-option 'romacs-agent-codex-arguments
  :effort-option "reasoningEffort"
  :mode-kind #'romacs-agent--codex-mode-kind
  :modes romacs-agent--codex-modes
  :set-mode #'ignore
  ;; What Codex sets for the commands it runs (codex-cli 0.164, read from
  ;; a child's environment).
  :scrub '("CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS" "CODEX_CI" "CODEX_SANDBOX_NETWORK_DISABLED"
           "CODEX_SESSION_ID" "CODEX_THREAD_ID" "CODEX_TOOL_CALL_ID" "CODEX_VERSION")
  :lifetime 'persistent :forks #'romacs-agent--codex-forking
  :conversation-files #'romacs-agent--codex-conversation-files
  :rollback #'romacs-agent--codex-rollback
  :owed-turns #'romacs-agent--codex-owed-turns
  ;; A renewed conversation is a new thread, named once Codex starts it
  ;; (`romacs-agent--codex-thread').
  :renew #'ignore
  :manual-renew-only t
  :credentials-stamp #'romacs-agent--codex-credentials-stamp
  :select #'romacs-agent--codex-select
  :models-probe #'romacs-agent--codex-models-probe
  :argv #'romacs-agent--codex-argv
  :next #'romacs-agent--codex-next
  :input #'romacs-agent--codex-input
  ;; A message steers the turn once Codex has named it, else waits for its end.
  :steerable (lambda (session) (plist-get (romacs-agent-driver-state session) :turn))
  :interrupt #'romacs-agent--codex-interrupt
  :respond #'romacs-agent--codex-respond
  :request-event #'romacs-agent--codex-request-event
  :decode #'romacs-agent--codex-decode
  :decode-context #'romacs-agent--codex-decode-context
  :native-id-p #'romacs-agent--uuid-p
  :ring t
  :log-path #'romacs-agent--codex-log-path
  :history '(:find romacs-agent-codex-history--find
             :keep romacs-agent-codex-history--keep
             :events romacs-agent-codex-history--events
             :page-events romacs-agent-codex-history--page-events
             :unavailable-note "Codex history unavailable"))

(provide 'romacs-agent-codex)
;;; romacs-agent-codex.el ends here

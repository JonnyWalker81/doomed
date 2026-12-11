;;; romacs-agent-claude.el --- Claude Code, as Romacs runs it  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Claude Code's driver (`romacs-agent-define-harness'): one `claude -p'
;; process per session, stream-json lines both ways.  Its approvals come
;; to Romacs (--permission-prompt-tool stdio) and are answered by
;; control_response; an interrupt is a control_request.

;;; Code:

(require 'romacs-agent)
(require 'romacs-agent-driver)
(require 'romacs-agent-claude-history)
(require 'romacs-agent-gate)
(require 'parse-time)

(defcustom romacs-agent-claude-program "claude"
  "The Claude Code executable."
  :type 'string :group 'romacs-agent)

(defcustom romacs-agent-claude-arguments nil
  "Further arguments for Claude Code, passed through untouched.
Romacs passes no permission mode of its own: the user's configuration
decides, and these arguments may say otherwise."
  :type '(repeat string) :group 'romacs-agent)

(defun romacs-agent--claude-forking (session)
  "Whether SESSION, a fork, still has to be made: Claude Code writes the
fork's transcript with its first message, so until one was sent every
run forks its source again."
  (and (plist-get (romacs-agent-options session) :fork) (not (romacs-agent-input-seq session))))

(defun romacs-agent--claude-message (record)
  "The uuid of RECORD when it is a message of Claude Code's own in its
conversation (a subagent's is not), else nil."
  (let ((out (gethash "out" record)))
    (and (hash-table-p out) (equal (gethash "type" out) "assistant")
         (not (romacs-agent--value (gethash "parent_tool_use_id" out)))
         (stringp (gethash "uuid" out))
         (gethash "uuid" out))))

(defun romacs-agent--claude-cursor (records &optional request)
  "The uuid of the last message of Claude Code's own in RECORDS (a
subagent's are not the conversation's), before prompt REQUEST's when given."
  (let ((last nil))
    (catch 'found
      (dolist (record records last)
        (when (and request (equal (romacs-agent--record-request record) request)) (throw 'found last))
        (setq last (or (romacs-agent--claude-message record) last))))))

(defun romacs-agent--claude-head (session)
  "Where SESSION's conversation was rolled back to, while nothing was said
since: the uuid its harness resumes at, `fresh' when it went back to its
start or was renewed (a new conversation, under its new id); else nil.
Its fold keeps both (`:rolled-back', `:resume-at'), so its records are
not read: only when its kept state, or a rollback's note, comes from an
earlier build that kept neither (`romacs-agent--claude-head-read')."
  (let ((state (romacs-agent-driver-state session)))
    (cond ((not (plist-member state :rolled-back))
           (let ((head (romacs-agent--claude-head-read session)))
             (setf (romacs-agent-driver-state session)
                   (plist-put (romacs-agent-driver-state session) :rolled-back (and head t)))
             head))
          ((not (plist-get state :rolled-back)) nil)
          ((and (plist-member state :resume-at) (not (eq (plist-get state :resume-at) 'unknown)))
           (or (plist-get state :resume-at) 'fresh))
          (t (romacs-agent--claude-head-read session)))))

(defun romacs-agent--claude-head-read (session)
  "`romacs-agent--claude-head', from SESSION's records: its journal's last
prompt, rollback or renewal, read from its end (only as far back as that),
and all of them only after a rollback.  For what an earlier build kept:
its fold keeps the answer now."
  (when-let* ((last (romacs-agent--journal-last
                     session '("romacsRequest" "\"rollback\"" "\"renew\"")
                     (lambda (record) (or (romacs-agent--record-request record) (romacs-agent--rollback-note-p record)
                                          (romacs-agent--note-p record "renew")))))
              ((or (romacs-agent--rollback-note-p last) (romacs-agent--note-p last "renew"))))
    (if (romacs-agent--note-p last "renew")
        ;; Its conversation begins at the note: its last message after it,
        ;; read from the end only as far back as the note.
        (or (romacs-agent--claude-message
             (romacs-agent--journal-last session '("\"renew\"" "\"assistant\"")
                                         (lambda (record) (or (romacs-agent--note-p record "renew")
                                                              (romacs-agent--claude-message record)))))
            'fresh)
      (or (romacs-agent--claude-cursor (romacs-agent--live-records (romacs-agent--journal-records session))) 'fresh))))

(cl-defun romacs-agent--claude-rollback (session records request)
  "SESSION goes back to before prompt REQUEST by its next run: resumed at
the message before it (`romacs-agent--claude-head'), or, with none, as a
conversation anew under a new id."
  (unless (cl-find request records :key #'romacs-agent--record-request :test #'equal)
    (user-error "No such prompt in this session's conversation"))
  (unless (romacs-agent--claude-cursor records request)
    ;; What came before is in its source's transcript, not this journal.
    (when (or (plist-get (romacs-agent-options session) :fork) (romacs-agent-imported session))
      (user-error "This conversation began before its first prompt here: roll back to a later one"))
    ;; Back to its start: a conversation anew under a new id, taken once
    ;; the rollback is journaled.
    (cl-return-from romacs-agent--claude-rollback
      (list 'relaunch (lambda ()
                        (let ((native (romacs-agent--uuid)))
                          ;; Its manifest first: a write that fails leaves
                          ;; the session, and what its views say, as they were.
                          (romacs-agent--put-harness-session session native)
                          (setf (romacs-agent-harness-session session) native)
                          (romacs-agent--changed session))))))
  '(relaunch))

(defun romacs-agent--claude-renew (_session)
  "The id of a renewed conversation: Claude Code begins it under the one
its command line gives (`romacs-agent--claude-head')."
  (romacs-agent--uuid))

(defun romacs-agent--claude-mcp-servers (session)
  "The mcpServers object of SESSION's mcp.json: Romacs's relay, then the
`romacs-agent-extra-mcp-servers'."
  (let ((servers (romacs-mcp--object
                  "romacs" (romacs-mcp--object
                            "command" (romacs-agent--program "romacs-mcp")
                            "args" (vconcat (romacs-agent--relay-args session))
                            ;; Claude Code's own limit on a call, in ms: past
                            ;; the relay's, so the relay's answer is the one.
                            "timeout" (* 1000 (+ (truncate romacs-agent-reply-timeout) 15))))))
    (pcase-dolist (`(,name ,command ,args ,env) (romacs-agent--extra-mcp-servers session) servers)
      (puthash name (apply #'romacs-mcp--object "command" command "args" (vconcat args)
                           (and env (list "env" (let ((object (make-hash-table :test #'equal)))
                                                  (pcase-dolist (`(,variable . ,value) env object)
                                                    (puthash variable value object))))))
               servers))))

(defun romacs-agent--claude-argv (session resume)
  "Claude Code's command line for SESSION, resuming its conversation when
RESUME is non-nil."
  (let ((dir (romacs-agent-dir session))
        (instance (romacs-agent--instance (romacs-agent-provider session) (romacs-agent-harness session))))
    (romacs-agent--keep-json
     (expand-file-name "mcp.json" dir)
     (romacs-mcp--object "mcpServers" (romacs-agent--claude-mcp-servers session)))
    (append (romacs-agent--environment-words session)
            (list (format "MCP_TOOL_TIMEOUT=%d" (* 1000 (+ (truncate romacs-agent-reply-timeout) 15))))
            (list (plist-get instance :program) "-p" "--output-format" "stream-json"
                  "--input-format" "stream-json" "--verbose" "--include-partial-messages"
                  ;; Without it the stream carries thinking blocks with no text.
                  "--thinking-display" "summarized"
                  ;; The harness's own approvals come to this session's UI.
                  "--permission-prompt-tool" "stdio"
                  "--mcp-config" (expand-file-name "mcp.json" dir)
                  "--append-system-prompt" (romacs-agent--instructions session))
            (let ((head (and resume (romacs-agent--claude-head session))))
              (cond ((romacs-agent--claude-forking session)
                     (list "--resume" (plist-get (romacs-agent-options session) :fork) "--fork-session"
                           "--session-id" (romacs-agent-id session)))
                    ;; Rolled back to its start: a conversation anew.
                    ((eq head 'fresh) (list "--session-id" (romacs-agent--native-id session)))
                    (head (list "--resume" (romacs-agent--native-id session) "--resume-session-at" head))
                    (resume (list "--resume" (romacs-agent--native-id session)))
                    (t (list "--session-id" (romacs-agent--native-id session)))))
            (romacs-agent--option-words session "--model" "--effort")
            (plist-get instance :arguments))))

(defun romacs-agent--claude-image (file)
  "FILE as a message's image content block."
  (romacs-mcp--object
   "type" "image"
   "source" (romacs-mcp--object
             "type" "base64"
             "media_type" (romacs-agent-driver-image-mime file)
             "data" (romacs-agent-driver-image-base64 file))))

(defun romacs-agent--claude-user (_session text _id)
  "The harness's message of TEXT, with the images attached to it as content,
each after a line naming where it is saved: the model can refer to it.
When `romacs-agent--message-uuid' is non-nil, attaches it as `uuid' so
Claude's log preserves the exact turn id."
  (let* ((images (seq-filter #'romacs-agent-image-file-p romacs-agent--message-images))
         (msg (romacs-mcp--object
               "type" "user"
               "message" (romacs-mcp--object
                          "role" "user"
                          "content" (if images
                                        (vconcat (list (romacs-mcp--object "type" "text" "text" text))
                                                 (mapcan (lambda (file)
                                                           (list (romacs-mcp--object
                                                                  "type" "text"
                                                                  "text" (romacs-agent--image-caption file))
                                                                 (romacs-agent--claude-image file)))
                                                         images))
                                      text)))))
    (when (bound-and-true-p romacs-agent--message-uuid)
      (puthash "uuid" romacs-agent--message-uuid msg))
    msg))

(defun romacs-agent--claude-reason (result)
  "Why RESULT, a turn's end, failed, in the harness's words, or nil."
  (when (eq (gethash "is_error" result) t)
    (let ((errors (append (romacs-agent--value (gethash "errors" result)) nil)))
      (if errors
          (mapconcat (lambda (e) (if (stringp e) e (romacs-agent--json e))) errors "; ")
        (romacs-agent--value (gethash "result" result))))))

(defun romacs-agent--claude-status (line)
  "The events of LINE, a status: a compaction's end has no status of its own."
  (let ((status (romacs-agent--value (gethash "status" line))))
    (cond ((equal (gethash "compact_result" line) "failed")
           (list (list :type 'error :text (format "Compaction failed: %s" (gethash "compact_error" line)))))
          (status (list (list :type 'status :text status))))))

(defconst romacs-agent--claude-peer-open
  "\\`[ \t\n]*<cross-session-message\\(\\(?: [^>\n]*\\)?\\)>\n?"
  "The head of a message another Claude Code session sent this one, its
attributes in group 1.")

(defun romacs-agent--claude-attribute (attributes name)
  "The value of attribute NAME in ATTRIBUTES, an envelope's, or nil."
  (and (string-match (format "\\(?:\\`\\| \\)%s=\"\\([^\"]*\\)\"" (regexp-quote name)) attributes)
       (match-string 1 attributes)))

(defun romacs-agent--claude-peer (line text)
  "The `input' event of TEXT, LINE's, when another Claude Code session sent
it (its own channel's <cross-session-message> envelope), else nil.  Its
record is an external sender's, addressed by the envelope's from: what
the model's SendMessage answers it by.  Its id is LINE's own, the same on
every replay."
  (when (string-match romacs-agent--claude-peer-open text)
    (let* ((attributes (match-string 1 text))
           (body (substring text (match-end 0)))
           (address (romacs-agent--claude-attribute attributes "from"))
           (uuid (romacs-agent--value (gethash "uuid" line))))
      (when (string-match "\n?</cross-session-message>[ \t\n]*\\'" body)
        (setq body (substring body 0 (match-beginning 0))))
      (list (list :type 'input :text body
                  :messages (list (append (romacs-agent-make-message
                                           (concat "m-" (or uuid (secure-hash 'md5 text))) "external"
                                           (list :name (or (romacs-agent--claude-attribute attributes "from-name") address)
                                                 :address address
                                                 :claude-session (romacs-agent--claude-attribute attributes "from-session"))
                                           nil body)
                                          (list :time (romacs-agent--claude-time line)))))))))

(defun romacs-agent--claude-time (line)
  "LINE's own time (its timestamp), or nil."
  (when-let* ((stamp (romacs-agent--value (gethash "timestamp" line))))
    (ignore-errors (float-time (date-to-time stamp)))))

(defun romacs-agent--claude-notification (text)
  "TEXT, a user's turn Claude Code wrote itself, read as its notification
of a background task (<task-notification>): (:from :state :text), or nil."
  (when (and (stringp text) (string-match-p "\\`[ \t\n]*<task-notification>" text))
    (let ((tag (lambda (name) (and (string-match (format "<%s>\\(\\(?:.\\|\n\\)*?\\)</%s>" name name) text)
                                   (string-trim (match-string 1 text))))))
      (list :from "background task" :state (funcall tag "status")
            :text (or (funcall tag "summary") (funcall tag "result") "")
            ;; RET shows all of it, its result too.
            :full text))))

(defun romacs-agent--claude-incoming (text)
  "TEXT, a user's turn nobody typed, as what came from elsewhere: Claude
Code's notification, another session's message or a task's wakes
\(`romacs-agent-incoming-of'), each a plist; nil for none."
  (if-let* ((notification (romacs-agent--claude-notification text)))
      (list notification)
    (romacs-agent-incoming-of text)))

(defun romacs-agent--claude-injected (text parent)
  "The events of TEXT, a turn nobody typed: what came from elsewhere, as
`arrival' events, else a local command's output.  The compaction's own
\"Compacted\" is already said by its row."
  (or (mapcar (lambda (incoming) (append (list :type 'arrival :parent parent) incoming))
              (romacs-agent--claude-incoming text))
      (let ((output (string-trim (replace-regexp-in-string "</?local-command-\\(?:stdout\\|stderr\\)>" "" text))))
        (unless (member output '("" "Compacted"))
          (list (list :type 'status :text output :parent parent))))))

(defconst romacs-agent--claude-task-ends
  '(("completed" . completed) ("failed" . failed) ("killed" . stopped) ("stopped" . stopped))
  "The statuses of a Claude Code task's status update that end it, and
the end each is.")

(defun romacs-agent--claude-task-update (task patch)
  "The events of task TASK's status update PATCH: moved to the
background (`task'), or ended (`task-end').  An end comes before the
task's own notification, which the transcript draws with its summary:
it is the workers' rows' alone, and no client is sent it."
  (when (and task (hash-table-p patch))
    (let ((end (cdr (assoc (gethash "status" patch) romacs-agent--claude-task-ends))))
      (delq nil (list (and (eq (gethash "is_backgrounded" patch) t)
                           (list :type 'task :task task :state 'backgrounded))
                      (and end (list :type 'task-end :task task :state end)))))))

(defun romacs-agent--claude-task-says (line)
  "What LINE, a task's notice, says of it: started (in the background or
not), what it is doing, or how it ended."
  (pcase (gethash "subtype" line)
    ("task_started" (list :state 'started :task (gethash "task_id" line)
                          :title (romacs-agent--value (gethash "description" line))
                          :subagent (equal (gethash "task_type" line) "local_agent")
                          :background (or (eq (gethash "is_backgrounded" line) t)
                                          (equal (gethash "task_type" line) "local_agent"))))
    ("task_progress" (append (list :state 'progress
                                   :activity (or (romacs-agent--value (gethash "last_tool_name" line))
                                                 (romacs-agent--value (gethash "description" line))))
                             ;; A subagent's: its live view's, not the transcript's.
                             (and (romacs-agent--value (gethash "subagent_type" line)) (list :subagent t))))
    (_ (list :state (pcase (gethash "status" line)
                      ("completed" 'completed) ("failed" 'failed) (_ 'stopped))
             :summary (romacs-agent--value (gethash "summary" line))))))

(defun romacs-agent--claude-task (line)
  "LINE, a notice of work the harness runs under a tool call (a subagent,
or a command), as `task' events: its tool's :id, else its :task, then
what it says (`romacs-agent--claude-task-says'); a status update moves
it to the background or ends it (`romacs-agent--claude-task-update').
A task starts only under a tool.  Work a subagent runs is that
subagent's: no event."
  (let ((id (romacs-agent--value (gethash "tool_use_id" line)))
        (task (romacs-agent--value (gethash "task_id" line)))
        (subtype (gethash "subtype" line)))
    (cond
     ((or (romacs-agent--value (gethash "parent_task_id" line))
          (eq (gethash "owned_by_subagent" line) t))
      nil)
     ((equal subtype "task_updated") (romacs-agent--claude-task-update task (gethash "patch" line)))
     ((if (equal subtype "task_started") id (or id task))
      (list (append (list :type 'task) (if id (list :id id) (list :task task))
                    (romacs-agent--claude-task-says line)))))))

(defun romacs-agent--claude-mode-refused (state id response)
  "Decode Claude Code's mode refusal RESPONSE for ID and prior driver STATE."
  (let ((asked (plist-get state :mode-asked)))
    (cons (list :type 'error :text (format "Claude Code would not switch to %s mode: %s"
                                           (or asked "that") (or (romacs-agent--value (gethash "error" response)) "")))
          (cond ((equal asked "plan") (list (list :type 'plan-refused)))
                ((not (member asked '(nil "default")))
                 (list (list :type 'mode-refused :mode asked)
                       (list :type 'handshake
                             :state (list :owed (append (plist-get state :owed)
                                                        (list (list :line (format "romacs-mode-default-%s" id) "default")))))))))))

(defconst romacs-agent--claude-modes
  '(("bypassPermissions" :kind bypass :label "Bypass" :description "Run tools without asking")
    ("auto" :kind auto :label "Auto" :description "Approve safe actions automatically")
    ("acceptEdits" :kind edits :label "Accept edits" :description "Approve file edits without asking")
    ("default" :kind ask :label "Ask" :description "Ask before edits and commands")
    ("plan" :kind plan :label "Plan" :description "Research and plan before making changes"))
  "Permission modes Claude Code offers.")

(defun romacs-agent--claude-set-mode (session mode)
  "The control request putting SESSION's Claude Code in permission MODE."
  (romacs-mcp--object "type" "control_request"
                      "request_id" (format "romacs-mode-%d" (romacs-agent-request-id session))
                      "request" (romacs-mcp--object "subtype" "set_permission_mode" "mode" mode)))

(defun romacs-agent--claude-plan (session on from)
  "The line putting SESSION's Claude Code in plan mode when ON, else back
in mode FROM (the default when it had none)."
  (romacs-agent--claude-set-mode session (if on "plan" (or from "default"))))

(defun romacs-agent--claude-presented-plan-p (session id)
  "Whether SESSION's request ID is the plan Claude Code presents: its
ExitPlanMode call, whose allowing its own client follows by setting the
mode it had before plan mode."
  (let ((request (gethash id (romacs-agent-approvals session))))
    (and (hash-table-p request) (equal (gethash "tool_name" request) "ExitPlanMode"))))

(defun romacs-agent--claude-cache-ttl (usage)
  "Seconds the prompt cache a request with USAGE wrote lives: an hour or
five minutes, as it says; nil when it wrote none (served wholly from the
cache, it reports none) or does not say."
  (let ((made (and (hash-table-p usage) (gethash "cache_creation" usage))))
    (when (hash-table-p made)
      (cl-flet ((wrote (key) (let ((n (gethash key made))) (and (numberp n) (> n 0)))))
        (cond ((wrote "ephemeral_1h_input_tokens") 3600)
              ((wrote "ephemeral_5m_input_tokens") 300))))))

(defun romacs-agent--claude-request-event (id request)
  "The approval event for REQUEST ID from Claude Code."
  (when (hash-table-p request)
    (let ((tool (gethash "tool_name" request))
          (input (gethash "input" request)))
      (list :type 'approval :request-id id :tool tool :input input
            :description (gethash "description" request) :plan (equal tool "ExitPlanMode")
            :questions (and (equal tool "AskUserQuestion") (romacs-agent--claude-questions input))))))

(defun romacs-agent--claude-control-request (owed id request)
  "Decode Claude Code's control REQUEST with ID and the currently OWED lines."
  (pcase (gethash "subtype" request)
    ("hook_callback"
     (list (list :type 'handshake
                 :state (list :owed (append owed (list (list :hook id request)))))))
    ("can_use_tool"
     (let* ((event (romacs-agent--claude-request-event id request))
            (input (plist-get event :input))
            (plan (and (plist-get event :plan) (hash-table-p input)
                       (romacs-agent--value (gethash "plan" input)))))
       (append
        (and (stringp plan) (not (string-empty-p (string-trim plan))) (list (list :type 'plan :text plan)))
        (list (append event
                      (list :user (and (member (plist-get event :tool) '("AskUserQuestion" "ExitPlanMode")) t)
                            :approval-wire request))))))))

(defun romacs-agent--claude-control-response (response state selection approval)
  "Decode RESPONSE with driver STATE and its known SELECTION or APPROVAL."
  (let ((id (gethash "request_id" response))
        (subtype (gethash "subtype" response)))
    (when id
      (cond
       (selection
        (list (list :type 'selection-ack :request-id id :ok (equal subtype "success"))))
       ((equal id (plist-get state :initialize))
        (let* ((answer (gethash "response" response))
               (models (and (hash-table-p answer) (romacs-agent--claude-models answer))))
          (append (when models (list (list :type 'model-inventory :models models)))
                  '((:type handshake :state (:initialized t))))))
       (approval
        (list (list :type 'approval-withdrawn :request-id id)))
       ((string-prefix-p "romacs-usage-" id) (list (romacs-agent--claude-usage-answer response)))
       ((and (string-prefix-p "romacs-mode-" id) (equal subtype "error"))
        (romacs-agent--claude-mode-refused state id response))))))

(defun romacs-agent--claude-system-events (line)
  "Decode a Claude Code system LINE."
  (pcase (gethash "subtype" line)
    ("init" (list (list :type 'session :model (gethash "model" line)
                        :harness-session (gethash "session_id" line)
                        :permission-mode (gethash "permissionMode" line)
                        :mcp (gethash "mcp_servers" line))))
    ("status" (append (and (stringp (gethash "permissionMode" line))
                           (list (list :type 'mode :permission-mode (gethash "permissionMode" line))))
                      (romacs-agent--claude-status line)))
    ((or "task_started" "task_progress" "task_notification" "task_updated") (romacs-agent--claude-task line))
    (_ nil)))

(defun romacs-agent--claude-stream-events (line parent id)
  "Decode streamed Claude Code LINE from PARENT with prior message ID."
  (let ((event (gethash "event" line)))
    (pcase (and event (gethash "type" event))
      ("message_start"
       (let ((message (gethash "message" event)))
         (cons (list :type 'record-state :state (list :message (gethash "id" message)))
               (unless parent
                 (list (list :type 'cache :ttl (romacs-agent--claude-cache-ttl (gethash "usage" message))))))))
      ("content_block_delta"
       (let ((delta (gethash "delta" event)))
         (cons (list :type 'record-state :state (list :streamed id))
               (pcase (gethash "type" delta)
                 ("text_delta" (list (list :type 'delta :text (gethash "text" delta) :parent parent :message id)))
                 ("thinking_delta" (list (list :type 'thinking :text (gethash "thinking" delta) :parent parent))))))))))

(defconst romacs-agent--claude-subagent-tools '("Agent" "Task")
  "Claude Code tool names that spawn an internal subagent.")

(defun romacs-agent--claude-subagent-tool (name input)
  "Return (:title TITLE :type TYPE) when Claude tool NAME with INPUT spawns
a subagent, else nil."
  (when (member name romacs-agent--claude-subagent-tools)
    (list :title (and (hash-table-p input) (or (gethash "description" input) "task"))
          :type (and (hash-table-p input) (gethash "subagent_type" input)))))

(defun romacs-agent--claude-tool-error (output)
  "Strip Claude Code's `<tool_use_error>' wrapper tags from OUTPUT."
  (string-trim (replace-regexp-in-string "</?tool_use_error>" "" (or output ""))))

(defun romacs-agent--claude-reply-line (address)
  "Claude Code's reply instruction for an external peer at ADDRESS."
  (format "Reply to this message with SendMessage(to=\"%s\", message=...)."
          (romacs-agent--attribute address)))

(defun romacs-agent--claude-message-events (message parent streamed)
  "Decode a Claude assistant MESSAGE from PARENT, already STREAMED when non-nil."
  (let ((id (gethash "id" message))
        (usage (gethash "usage" message))
        (text nil))
    (append
     ;; The prompt this call sent: the context it fills.
     (when (and (hash-table-p usage) (not parent))
       (list (list :type 'usage :context-used (+ (or (gethash "input_tokens" usage) 0)
                                                 (or (gethash "cache_read_input_tokens" usage) 0)
                                                 (or (gethash "cache_creation_input_tokens" usage) 0)))))
     (cl-loop for block across (gethash "content" message)
              for btype = (gethash "type" block)
              when (equal btype "text") do (setq text t)
              when (and (equal btype "thinking") (not streamed))
              collect (list :type 'thinking :text (gethash "thinking" block) :parent parent)
              when (and (equal btype "text") (not streamed))
              collect (list :type 'delta :text (gethash "text" block) :parent parent :message id)
              when (equal btype "tool_use")
              collect (let* ((tname (gethash "name" block))
                             (tinput (gethash "input" block))
                             (sub (romacs-agent--claude-subagent-tool tname tinput)))
                        (append (list :type 'tool :state 'started :id (gethash "id" block)
                                      :name tname :input tinput :parent parent)
                                (when sub (list :subagent sub)))))
     ;; The message's text is whole: its view may render it once.
     (when text (list (list :type 'message-end :message id :parent parent))))))

(defun romacs-agent--claude-assistant-events (line parent streamed)
  "Decode a live Claude assistant LINE from PARENT, already STREAMED when non-nil.
An API error's code (its `error') is kept for the turn's end, the next
line (`romacs-agent--claude-result-events')."
  (let ((uuid (gethash "uuid" line))
        (message (gethash "message" line))
        (code (romacs-agent--value (gethash "error" line))))
    (append (when (and (not parent) (stringp uuid))
              (list (list :type 'record-state :state (list :resume-at uuid))))
            (when (and (not parent) (stringp code))
              (list (list :type 'handshake :state (list :api-error code))))
            (romacs-agent--claude-message-events message parent streamed))))

(defun romacs-agent--claude-user-events (line parent compacting)
  "Decode a Claude Code user LINE from PARENT, with its prior COMPACTING state."
  (let ((content (gethash "content" (gethash "message" line))))
    (cond
     ;; The synthetic line right after a boundary is its summary: a
     ;; string from /compact, text blocks from an automatic compaction.
     ((and compacting (eq (gethash "isSynthetic" line) t))
      (list (list :type 'compacted :text (romacs-agent--text-of content))))
     ;; Another Claude Code session's message, to this session's own
     ;; conversation: an input, said to be theirs.
     ((and (not parent)
           ;; Text, never a tool's result: those are most of these lines.
           (or (stringp content)
               (and (> (length content) 0) (equal (gethash "type" (aref content 0)) "text")))
           (romacs-agent--claude-peer line (romacs-agent--text-of content))))
     ((stringp content) (romacs-agent--claude-injected content parent))
     ;; Text blocks of what came from elsewhere (no tool's result).
     ((and (not (cl-some (lambda (b) (and (hash-table-p b) (equal (gethash "type" b) "tool_result"))) content))
           (romacs-agent--claude-incoming (romacs-agent--text-of content)))
      (romacs-agent--claude-injected (romacs-agent--text-of content) parent))
     (t
      (cl-loop for block across content
               for btype = (gethash "type" block)
               when (equal btype "tool_result")
               collect (let* ((failed (eq (gethash "is_error" block) t))
                              (raw (romacs-agent--text-of (gethash "content" block))))
                         (list :type 'tool :state (if failed 'failed 'completed)
                               :id (gethash "tool_use_id" block)
                               :output (if failed (romacs-agent--claude-tool-error raw) raw)
                               :parent parent))
               when (equal btype "text")
               collect (list :type 'status :text (gethash "text" block) :parent parent))))))

(defun romacs-agent--claude-result-events (line api-error &optional refused)
  "Decode a Claude Code result LINE, API-ERROR the code its turn's API
error said (`romacs-agent--claude-assistant-events'), or nil; REFUSED,
its account refused a request of the turn
\(`romacs-agent--claude-rate-limit-event')."
  (list (list :type 'done :cost (gethash "total_cost_usd" line)
              :error (eq (gethash "is_error" line) t) :text (gethash "result" line)
              ;; Its account's sign-in refused.
              :failure (and (eq (gethash "is_error" line) t) (equal api-error "authentication_failed")
                            'authentication)
              ;; Refused at a usage limit: its instance's, or its model's
              ;; alone (one that needs usage credits the account has spent;
              ;; its other models still run).
              ;; A turn that says no API error at all, a compaction's, ends
              ;; at the limit its account's report said it was refused at.
              :limit (pcase (romacs-agent--value (gethash "api_error" line))
                       ("usage_limit_reached" t) ("model_requires_usage_credits" 'model)
                       ('nil (and refused (not api-error) t)))
              :reason (romacs-agent--claude-reason line)
              :duration (let ((ms (gethash "duration_ms" line))) (and (numberp ms) (/ ms 1000.0)))
              :context-window (let ((usage (gethash "modelUsage" line)) (window nil))
                                (when (hash-table-p usage)
                                  (maphash (lambda (_ model)
                                             (let ((size (and (hash-table-p model) (gethash "contextWindow" model))))
                                               (when (numberp size) (setq window (max size (or window 0))))))
                                           usage))
                                window))))

(defun romacs-agent--claude-rate-limit-event (line)
  "Decode the usage window reported in Claude Code LINE, a patch of its
account's limits (`romacs-agent-usage').  One that refuses its account
is kept for the turn's end (`romacs-agent--claude-result-events'): a
failed compaction's end says no API error of its own."
  (let ((info (gethash "rate_limit_info" line)))
    (when (hash-table-p info)
      (let ((event (list :type 'rate-limit
                         :status (romacs-agent--claude-limit-status (gethash "status" info))
                         :window (romacs-agent--value (gethash "rateLimitType" info))
                         :windows (romacs-agent--claude-windows info))))
        (cons event (and (romacs-agent-refuses-account-p event)
                         (list (list :type 'handshake :state (list :refused t)))))))))

(defun romacs-agent--claude-decode-context (session direction line)
  "Read the values needed to decode Claude's LINE in DIRECTION."
  (if (eq direction 'in)
      (list :owed (plist-get (romacs-agent-driver-state session) :owed))
    (append
     (list :compacting (romacs-agent-compacting session))
     (pcase (gethash "type" line)
       ("stream_event" (list :message (romacs-agent-message session)))
       ("result" (let ((state (romacs-agent-driver-state session)))
                   (list :api-error (plist-get state :api-error) :refused (plist-get state :refused))))
       ("assistant"
        (list :streamed (gethash (gethash "id" (gethash "message" line)) (romacs-agent-streamed session))))
       ("control_request" (list :owed (plist-get (romacs-agent-driver-state session) :owed)))
       ("control_response"
        (let ((id (gethash "request_id" (gethash "response" line))))
          (list :state (romacs-agent-driver-state session)
                :selection (and id (member id (plist-get (romacs-agent-pending-selection session) :waiting)) t)
                :approval (and id (gethash id (romacs-agent-approvals session)) t))))))))

(defun romacs-agent--claude-decode (direction line context)
  "Decode Claude's LINE in DIRECTION using CONTEXT."
  (if (eq direction 'in)
      (romacs-agent--claude-decode-input line (plist-get context :owed))
    (romacs-agent--claude-decode-output line context)))

(defun romacs-agent--claude-decode-output (line context)
  "Decode Claude Code's output LINE using the previous CONTEXT."
  (let* ((type (gethash "type" line))
         (parent (romacs-agent--value (gethash "parent_tool_use_id" line)))
         (compacting (plist-get context :compacting))
         (boundary (and (equal type "system") (equal (gethash "subtype" line) "compact_boundary"))))
    ;; Only the next line can be the summary: a compaction cut short leaves
    ;; no mark for a later run's line to match.
    (append (unless (eq compacting boundary)
              (list (list :type 'record-state :state (list :compacting boundary))))
            (pcase type
              ("system" (romacs-agent--claude-system-events line))
              ("stream_event" (romacs-agent--claude-stream-events line parent (plist-get context :message)))
              ("assistant"
               (romacs-agent--claude-assistant-events line parent (plist-get context :streamed)))
              ("user" (romacs-agent--claude-user-events line parent compacting))
              ("result" (let ((api-error (plist-get context :api-error))
                              (refused (plist-get context :refused)))
                          ;; Its turn's error and refusal end with it.
                          (append (and api-error (list (list :type 'handshake :state (list :api-error nil))))
                                  (and refused (list (list :type 'handshake :state (list :refused nil))))
                                  (romacs-agent--claude-result-events line api-error refused))))
              ("control_request"
               (romacs-agent--claude-control-request (plist-get context :owed)
                                                   (gethash "request_id" line) (gethash "request" line)))
              ("control_response"
               (romacs-agent--claude-control-response (gethash "response" line) (plist-get context :state)
                                                      (plist-get context :selection) (plist-get context :approval)))
              ("rate_limit_event" (romacs-agent--claude-rate-limit-event line))
              ((or "custom-title" "ai-title" "summary")
               (when-let* ((title (or (romacs-agent--value (gethash "customTitle" line))
                                      (romacs-agent--value (gethash "aiTitle" line))
                                      (romacs-agent--value (gethash "summary" line))))
                           ((stringp title)))
                 (list (list :type 'title :title title))))
              ((or "prompt_suggestion" "tool_progress" "command_lifecycle") nil)
              (_ (list (list :type 'unknown :raw line)))))))

;;; An account's usage, asked without a turn

(defconst romacs-agent--claude-usage-url "https://api.anthropic.com/api/oauth/usage?skip_spend=1"
  "Where Claude Code itself reads its account's usage (its /usage view):
every window's, nothing spent asking.")

(defun romacs-agent--claude-iso (text)
  "TEXT, an ISO 8601 time, in seconds since the epoch; nil for no time."
  (and (stringp text) (float-time (parse-iso8601-time-string text))))

(defun romacs-agent--claude-percent (table key)
  "TABLE's KEY, a percentage, or nil when it is not a number."
  (let ((value (and (hash-table-p table) (gethash key table))))
    (and (numberp value) value)))

(defconst romacs-agent--claude-model-weeks '(("seven_day_opus" . "Weekly · Opus") ("seven_day_sonnet" . "Weekly · Sonnet"))
  "The account's own weekly windows of one model family, by id, and their
names: full, they refuse the account.")

(defun romacs-agent--claude-window (id used resets)
  "Claude window ID, USED until RESETS, as a usage window: an Opus or
Sonnet week named so (`romacs-agent--claude-model-weeks')."
  (if-let* ((label (cdr (assoc id romacs-agent--claude-model-weeks))))
      (romacs-agent-usage-window id used resets :minutes 10080 :label label)
    (romacs-agent-usage-window id used resets)))

(defun romacs-agent--claude-rows (limits)
  "The usage windows LIMITS name, as (ID PERCENT RESETS MODEL) each:
five_hour, seven_day and the Opus and Sonnet weeks as themselves, and
those of one model (model_scoped, as `get_usage' says them, or the
endpoint's `limits'), MODEL its name."
  (let ((all (gethash "limits" limits)))
    (cl-flet ((kind (name) (seq-filter (lambda (l) (and (hash-table-p l) (equal (gethash "kind" l) name)))
                                       (if (vectorp all) all []))))
      (append
       (cl-loop for (id . also) in '(("five_hour" . "session") ("seven_day" . "weekly_all"))
                for window = (gethash id limits)
                for other = (car (kind also))
                for percents = (delq nil (list (romacs-agent--claude-percent window "utilization")
                                               (romacs-agent--claude-percent other "percent")))
                when percents
                collect (list id (apply #'max percents)
                              (romacs-agent--claude-iso (or (and (hash-table-p window) (gethash "resets_at" window))
                                                            (and other (gethash "resets_at" other))))))
       (cl-loop for row across (let ((rows (gethash "model_scoped" limits))) (if (vectorp rows) rows []))
                for percent = (romacs-agent--claude-percent row "utilization")
                when (and percent (stringp (gethash "display_name" row)))
                collect (list nil percent (romacs-agent--claude-iso (gethash "resets_at" row)) (gethash "display_name" row)))
       (cl-loop for row in (kind "weekly_scoped")
                for model = (let ((scope (gethash "scope" row)))
                              (and (hash-table-p scope) (hash-table-p (gethash "model" scope))
                                   (gethash "display_name" (gethash "model" scope))))
                for percent = (romacs-agent--claude-percent row "percent")
                when (and percent (stringp model))
                collect (list nil percent (romacs-agent--claude-iso (gethash "resets_at" row)) model))
       (cl-loop for id in '("seven_day_opus" "seven_day_sonnet")
                for percent = (romacs-agent--claude-percent (gethash id limits) "utilization")
                when percent
                collect (list id percent (romacs-agent--claude-iso (gethash "resets_at" (gethash id limits)))))))))

(defun romacs-agent--claude-spend (limits)
  "The share of its monthly spending limit LIMITS say the account has
spent, a percentage, or nil when it has none: its spend when that is in
one currency and scale, else its extra usage's."
  (let* ((spend (gethash "spend" limits)) (extra (gethash "extra_usage" limits)))
    (cl-flet ((share (used limit) (and (numberp used) (numberp limit) (> limit 0) (* 100.0 (/ (float used) limit)))))
      (or (when (and (hash-table-p spend) (eq (gethash "enabled" spend) t))
            (let ((used (gethash "used" spend)) (limit (gethash "limit" spend)))
              (and (hash-table-p used) (hash-table-p limit)
                   (equal (gethash "currency" used) (gethash "currency" limit))
                   (equal (gethash "exponent" used) (gethash "exponent" limit))
                   (share (gethash "amount_minor" used) (gethash "amount_minor" limit)))))
          (when (and (hash-table-p extra) (eq (gethash "is_enabled" extra) t))
            (or (share (gethash "used_credits" extra) (gethash "monthly_limit" extra))
                (romacs-agent--claude-percent extra "utilization")))))))

(defun romacs-agent--claude-scoped-id (model first)
  "The id of MODEL's own weekly window: `romacs-agent-usage-overage' for
the FIRST, the one a turn's overage report names."
  (if first romacs-agent-usage-overage
    (concat "seven_day_" (replace-regexp-in-string "[^a-z0-9]+" "_" (downcase model)))))

(defun romacs-agent--claude-limits (limits)
  "LIMITS, the rate_limits `get_usage' answers or the usage endpoint's
answer (the same keys), as usage windows (`romacs-agent-usage'): a
window it names as null, or with no number, is not known, never 0%."
  (let ((first t) (windows nil))
    (pcase-dolist (`(,id ,percent ,resets ,model) (romacs-agent--claude-rows limits))
      (let ((id (or id (prog1 (romacs-agent--claude-scoped-id model first) (setq first nil)))))
        (unless (assoc id windows)
          (push (if model
                    (romacs-agent-usage-window id (/ percent 100.0) resets :minutes 10080 :scope model
                                               :label (concat "Weekly · " model))
                  (romacs-agent--claude-window id (/ percent 100.0) resets))
                windows))))
    (when-let* ((spend (romacs-agent--claude-spend limits)))
      (push (romacs-agent-usage-window "monthly_spend" (/ spend 100.0) nil :kind 'monthly :label "Monthly spend"
                                       :scope 'credits)
            windows))
    (nreverse windows)))

(defun romacs-agent--claude-snapshot (limits time &optional plan)
  "A `rate-limit' snapshot of LIMITS (`romacs-agent--claude-limits') as of
TIME, the account's PLAN when known: one naming no window says none
applies.  Nil when LIMITS is no answer."
  (when (hash-table-p limits)
    (append (list :type 'rate-limit :snapshot t :windows (romacs-agent--claude-limits limits))
            (and time (list :time time))
            (and (stringp plan) (list :plan plan)))))

(defun romacs-agent--claude-usage-request (session)
  "The control request asking SESSION's Claude Code for its account's
usage (`:usage-request'), once it is initialized: its plan limits alone,
not the scan of its transcripts, and answered beside its turns."
  (when (plist-get (romacs-agent-driver-state session) :initialized)
    (romacs-mcp--object "type" "control_request"
                        "request_id" (format "romacs-usage-%d" (romacs-agent-request-id session))
                        "request" (romacs-mcp--object "subtype" "get_usage" "skip_behaviors" t "detached" t))))

(defun romacs-agent--claude-usage-answer (response)
  "What Claude Code's RESPONSE to `get_usage' says of its account: a
`rate-limit' snapshot, else its limits marked paused, and why."
  (let* ((answer (gethash "response" response))
         (snapshot (and (equal (gethash "subtype" response) "success") (hash-table-p answer)
                        (eq (gethash "rate_limits_available" answer) t)
                        (romacs-agent--claude-snapshot (gethash "rate_limits" answer) nil
                                                       (romacs-agent--value (gethash "subscription_type" answer))))))
    (or snapshot
        (list :type 'rate-limit
              :paused (cond ((not (equal (gethash "subtype" response) "success"))
                             (format "its session could not say: %s" (or (romacs-agent--value (gethash "error" response)) "refused")))
                            (t "its sign-in has no plan limits"))))))

(defun romacs-agent--claude-token (home)
  "The Claude.ai sign-in kept at HOME: (TOKEN . EXPIRES), EXPIRES in
seconds since the epoch, or nil."
  (when-let* ((object (romacs-agent--read-json (expand-file-name ".credentials.json" home)))
              (oauth (gethash "claudeAiOauth" object))
              ((hash-table-p oauth))
              (token (gethash "accessToken" oauth))
              ((stringp token)))
    (cons token (/ (or (gethash "expiresAt" oauth) 0) 1000.0))))

;; Only Claude Code's own sessions renew a sign-in.  A renewal rotates the
;; refresh token, and a session holding the old one then loses the account's
;; sign-in when it renews in turn: so Romacs reads the sign-in, and runs no
;; Claude Code that would renew it (a models probe, `claude auth status').

(defconst romacs-agent--claude-renew-margin 600
  "Seconds before its expiry by which Claude Code may renew a sign-in: it
renews minutes ahead, so one with less left is not touched.")

(defun romacs-agent--claude-renew-due (sign-in)
  "Why SIGN-IN (`romacs-agent--claude-token') is not to be touched now, its
renewal due (`romacs-agent--claude-renew-margin'), or nil: none, or a
fresh one."
  (when (and sign-in (<= (cdr sign-in) (+ (float-time) romacs-agent--claude-renew-margin)))
    "token lapsed, start a session to refresh"))

(defun romacs-agent--claude-credentials-stamp (home)
  "The stamp of the sign-in kept at HOME (`:credentials-stamp' of
`romacs-agent-define-harness'), its credentials file's
\(`romacs-agent--file-stamp'): Claude Code rewrites that file as its user
signs in or it renews the sign-in.  Nil with none."
  (romacs-agent--file-stamp (expand-file-name ".credentials.json" home)))

(defun romacs-agent--claude-usage-report (object time)
  "OBJECT, what Claude's usage endpoint answered, as a `rate-limit'
snapshot as of TIME (`romacs-agent--claude-snapshot'), or nil."
  (romacs-agent--claude-snapshot object time))

(defun romacs-agent--claude-run (name command environment then)
  "Run COMMAND in ENVIRONMENT, its stdout kept; THEN is called with it and
its exit status once it ends.  The process is returned."
  (let ((out (generate-new-buffer (format " *%s*" name) t))
        (process-environment environment))
    (make-process
     :name name :buffer out :command command :connection-type 'pipe :noquery t
     :sentinel (lambda (process _event)
                 (unless (process-live-p process)
                   (let ((text (with-current-buffer out (buffer-string))))
                     (kill-buffer out)
                     (funcall then text (process-exit-status process))))))))

(defun romacs-agent--claude-fetch-usage (token callback)
  "Ask the usage endpoint by TOKEN; CALLBACK with its report, or with nil
and why not, as of when it was asked: a turn's report made meanwhile is
newer.  The token goes to curl on its stdin, never on a command line."
  (let* ((asked (float-time))
         (process
         (romacs-agent--claude-run
          "romacs-agent-usage"
          (list "curl" "--silent" "--max-time" "20" "--header" "@-"
                "--header" "anthropic-beta: oauth-2025-04-20" "--write-out" "\n%{http_code}"
                romacs-agent--claude-usage-url)
          process-environment
          (lambda (text status)
            (let* ((end (and (eql status 0) (string-search "\n" text (max 0 (- (length text) 5)))))
                   (code (and end (substring text (1+ end))))
                   (object (and (equal code "200")
                                (ignore-errors (json-parse-string (substring text 0 end)
                                                                  :object-type 'hash-table
                                                                  :null-object nil :false-object nil))))
                   (report (and (hash-table-p object) (romacs-agent--claude-usage-report object asked))))
              (funcall callback report
                       (unless report
                         (pcase code
                           ('nil "no answer")
                           ("401" "its sign-in was refused")
                           ("429" "asked too often: ask later")
                           ("200" "no limit reported")
                           (_ (format "answered %s" code))))))))))
    (process-send-string process (format "Authorization: Bearer %s\n" token))
    (process-send-eof process)))

(defun romacs-agent--claude-usage (home callback)
  "Ask the usage of the account signed in at HOME (`:usage' of
`romacs-agent-define-harness'); CALLBACK with its report, or with nil and
why not: no sign-in, one due to renew (`romacs-agent--claude-renew-due'),
no answer."
  (if-let* ((sign-in (romacs-agent--claude-token home)))
      (if-let* ((due (romacs-agent--claude-renew-due sign-in)))
          (funcall callback nil due)
        (romacs-agent--claude-fetch-usage (car sign-in) callback))
    (funcall callback nil "not signed in")))

(defun romacs-agent--claude-limit-status (status)
  (pcase status ("rejected" 'rejected) ("allowed_warning" 'warning) (_ 'allowed)))

(defconst romacs-agent--claude-stream-ids
  (list "five_hour" "seven_day" "seven_day_opus" "seven_day_sonnet" romacs-agent-usage-overage)
  "The windows a turn's report may patch: the account's own (its Opus and
Sonnet weeks among them: full, they refuse the account, as its turns'
ends say), and the overage's, which a snapshot names.  Another model's
window (model_scoped) is known from snapshots alone.")

(defun romacs-agent--claude-stream-window (id status used resets)
  "Window ID a turn's report says is USED (a fraction) until RESETS
\(seconds since the epoch), STATUS its word: full once rejected, but for
the overage's; nil when its use is not known or ID is no window a turn
patches (`romacs-agent--claude-stream-ids')."
  (let ((used (if (and (equal status "rejected") (not (equal id romacs-agent-usage-overage))) 1.0 used)))
    (and (numberp used) (member id romacs-agent--claude-stream-ids)
         (romacs-agent--claude-window id used (and (numberp resets) resets)))))

(defun romacs-agent--claude-windows (info)
  "The window INFO, a rate_limit_info, reports, as usage windows
\(`romacs-agent-usage'): its own alone (its rateLimitType), a turn's
report patching only that, from its unifiedWindows row, else its top
level."
  (when-let* ((top (romacs-agent--value (gethash "rateLimitType" info))))
    (let ((row (let ((windows (gethash "unifiedWindows" info)))
                 (and (hash-table-p windows) (gethash top windows)))))
      (cl-flet ((field (key) (romacs-agent--value (or (and (hash-table-p row) (gethash key row)) (gethash key info)))))
        (delq nil (list (romacs-agent--claude-stream-window top (field "status") (field "utilization") (field "resetsAt"))))))))

(defun romacs-agent--claude-models (answer)
  "The model rows in ANSWER, what Claude Code says to `initialize': each
model by the id its alias resolves to, its label and efforts and nothing
else of the answer, which also describes the account.  The \"default\"
alias is no model."
  (let ((models (gethash "models" answer)))
    (cl-loop for model across (if (vectorp models) models [])
             for id = (and (hash-table-p model)
                           (or (romacs-agent--value (gethash "resolvedModel" model)) (gethash "value" model)))
             for efforts = (and id (romacs-agent--value (gethash "supportedEffortLevels" model)))
             when (and (stringp id) (not (equal (gethash "value" model) "default")))
             ;; No efforts is what it says too: not left to the catalogue.
             collect (cons id (list :label (or (romacs-agent--value (gethash "displayName" model)) id)
                                    :efforts (and (vectorp efforts) (append efforts nil)))))))

(defun romacs-agent--claude-models-probe (instance)
  "How INSTANCE's Claude Code is asked for its models with no session
\(`:models-probe'): its `initialize' alone, keeping no conversation, under
the user's settings, so its models are a session's, but running none of
their hooks, nor the instance's own arguments, which may name more.  Nil
for an instance whose arguments name settings of their own: its sessions
alone say what it offers.  Not while its sign-in is due to renew
\(`romacs-agent--claude-renew-due'): the probe would renew it."
  (cond
   ((seq-some (lambda (word) (string-match-p "\\`--setting\\(?:s\\|-sources\\)\\(?:=\\|\\'\\)" word))
              (plist-get instance :arguments))
    nil)
   ((romacs-agent--claude-renew-due
     (romacs-agent--claude-token (romacs-agent--home 'claude (plist-get instance :config-dir)))))
   (t
    (list :argv (list (plist-get instance :program) "-p" "--output-format" "stream-json"
                      "--input-format" "stream-json" "--verbose" "--no-session-persistence"
                      "--strict-mcp-config" "--settings" "{\"disableAllHooks\":true}")
          :input (concat (json-serialize (romacs-mcp--object "type" "control_request" "request_id" "romacs-models"
                                                             "request" (romacs-mcp--object "subtype" "initialize")))
                         "\n")
          :read #'romacs-agent--claude-probed-models))))

(defun romacs-agent--claude-probed-models (line)
  "What LINE says to the models probe's `initialize', or nil."
  (let ((response (and (equal (gethash "type" line) "control_response") (gethash "response" line))))
    (when (and (hash-table-p response) (equal (gethash "request_id" response) "romacs-models"))
      (if (and (equal (gethash "subtype" response) "success") (hash-table-p (gethash "response" response)))
          (list :models (romacs-agent--claude-models (gethash "response" response)))
        (list :error (format "%s" (or (romacs-agent--value (gethash "error" response)) "refused")))))))

(defun romacs-agent--claude-select (session model effort)
  "The control requests moving SESSION's idle Claude Code to MODEL at
EFFORT.  Neither can be cleared in a live harness: `restart' then."
  (let ((now (romacs-agent--selection session)))
    (if (or (and (plist-get now :model) (not model)) (and (plist-get now :effort) (not effort)))
        'restart
      (cl-flet ((request (subtype &rest fields)
                  (let ((id (format "romacs-select-%d" (romacs-agent-request-id session)))
                        (body (romacs-mcp--object "subtype" subtype)))
                    (cl-loop for (name value) on fields by #'cddr do (puthash name value body))
                    (cons id (romacs-mcp--object "type" "control_request" "request_id" id "request" body)))))
        (append (unless (equal model (plist-get now :model))
                  (list (request "set_model" "model" model)))
                (unless (equal effort (plist-get now :effort))
                  (list (request "apply_flag_settings" "settings" (romacs-mcp--object "effortLevel" effort)))))))))

;; A record's image files are trusted as what the user attached: the journal
;; is this user's private state, whoever can rewrite it can read those files
;; anyway, and a recalled image shows in the tray before anything is sent.
(defun romacs-agent--claude-decode-input (line owed)
  "Decode outbound LINE with the currently OWED requests."
  (pcase (gethash "type" line)
    ("user" (list (list :type 'input :text (romacs-agent--text-of (gethash "content" (gethash "message" line)))
                        :images (append (gethash "images" line) nil))
                  ;; Spoken to before any initialize: a run of before, ready as
                  ;; it is.  A refusal reported before it was another turn's.
                  (list :type 'handshake :state (list :spoken t :refused nil))))
    ("control_request"
     (pcase (gethash "subtype" (gethash "request" line))
       ("initialize" (list (list :type 'handshake :state (list :initialize (gethash "request_id" line)))))
       ("set_permission_mode"
        (list (list :type 'handshake
                    :state (list :mode-asked (gethash "mode" (gethash "request" line))
                                 :owed (cl-remove (gethash "request_id" line) owed :key #'cadr :test #'equal)))))))
    ("control_response"
     (let* ((id (gethash "request_id" (gethash "response" line)))
            (why (let ((out (gethash "response" (gethash "response" line))))
                   (and (hash-table-p out) (hash-table-p (gethash "hookSpecificOutput" out))
                        (gethash "additionalContext" (gethash "hookSpecificOutput" out))))))
       (if (cl-find id owed :key #'cadr :test #'equal)
           ;; A reply it owed, written: owed no more; what it told is shown.
           (append (and (stringp why) (list (list :type 'status :text why)))
                   (list (list :type 'handshake :state (list :owed (cl-remove id owed :key #'cadr :test #'equal)))))
         (let ((out (gethash "response" (gethash "response" line))))
           (list (list :type 'answered :request-id id
                       :behavior (and (hash-table-p out) (gethash "behavior" out))
                       ;; A question's answers, as its input carried them back.
                       :answers (and (hash-table-p out) (hash-table-p (gethash "updatedInput" out))
                                     (gethash "answers" (gethash "updatedInput" out)))))))))
    (_ nil)))

;;; Romacs on Claude Code's own hooks

(defconst romacs-agent--claude-hooks
  (romacs-mcp--object "PreToolUse" (vector (romacs-mcp--object "matcher" "Edit|Write|MultiEdit"
                                                               "hookCallbackIds" ["romacs-gate"])))
  "The hooks Romacs takes on each run: Claude Code tells it of every
edit before writing it (`romacs-agent-gate-check').")

(defun romacs-agent--claude-startup-action (state want-mode mode)
  "Return Claude's next action from STATE, requested WANT-MODE and current MODE."
  (cond ((plist-get state :owed) :reply)
        ((and (plist-get state :initialized) want-mode (not (equal mode want-mode))
              (not (equal (plist-get state :mode-asked) want-mode)))
         :mode)
        ((or (plist-get state :initialized) (plist-get state :spoken)) :ready)
        ((not (plist-get state :initialize)) :initialize)))

(defun romacs-agent--claude-next (session)
  "Return SESSION's next line owed to Claude Code, or its startup step."
  (let* ((state (romacs-agent-driver-state session))
         (options (romacs-agent-options session))
         (want-mode (or (and (plist-get options :plan) "plan") (plist-get options :mode))))
    (pcase (romacs-agent--claude-startup-action state want-mode (romacs-agent-permission-mode session))
      (:reply (romacs-agent--claude-reply session (car (plist-get state :owed))))
      (:mode (romacs-agent--claude-set-mode session want-mode))
      (:ready :ready)
      (:initialize
       (romacs-mcp--object
        "type" "control_request"
        "request_id" (format "romacs-init-%d" (romacs-agent-request-id session))
        "request" (romacs-mcp--object "subtype" "initialize" "hooks" romacs-agent--claude-hooks))))))

(defun romacs-agent--claude-hook (request)
  "The answer to hook REQUEST: what the gate tells the model of an edit,
as context, the edit going on under the session's own permission mode;
else nothing to say.  Judged as it is written, on the file as it is then."
  (let* ((input (gethash "input" request))
         (why (and (hash-table-p input) (equal (gethash "hook_event_name" input) "PreToolUse")
                   (romacs-agent-gate-check (gethash "tool_name" input) (gethash "tool_input" input)))))
    (if why
        (romacs-mcp--object "hookSpecificOutput"
                            (romacs-mcp--object "hookEventName" "PreToolUse" "additionalContext" why))
      (romacs-mcp--object))))

(defun romacs-agent--claude-reply (_session owed)
  "The line OWED asks for, written live only: (:hook ID REQUEST), the
answer to a hook; (:line ID MODE), a switch to permission mode MODE."
  (pcase (car owed)
    (:line (romacs-mcp--object "type" "control_request" "request_id" (cadr owed)
                               "request" (romacs-mcp--object "subtype" "set_permission_mode" "mode" (nth 2 owed))))
    (_ (romacs-mcp--object "type" "control_response"
                           "response" (romacs-mcp--object "subtype" "success" "request_id" (cadr owed)
                                                          "response" (romacs-agent--claude-hook (nth 2 owed)))))))

(defun romacs-agent--claude-interrupt (session)
  (romacs-mcp--object "type" "control_request"
                      "request_id" (format "romacs-interrupt-%d" (romacs-agent-request-id session))
                      "request" (romacs-mcp--object "subtype" "interrupt")))

(defun romacs-agent--claude-questions (input)
  "AskUserQuestion's INPUT as an `approval' event's :questions: each
\(QUESTION :header HEADER :options LABELS :notes ((LABEL . DESCRIPTION) ...)
:multi MULTI)."
  (let ((questions (and (hash-table-p input) (gethash "questions" input))))
    (cl-loop for q across (if (vectorp questions) questions [])
             for options = (cl-loop for o across (let ((o (gethash "options" q))) (if (vectorp o) o []))
                                    collect (cons (gethash "label" o) (romacs-agent--value (gethash "description" o))))
             when (stringp (gethash "question" q))
             collect (list (gethash "question" q)
                           :header (romacs-agent--value (gethash "header" q))
                           :options (mapcar #'car options)
                           :notes (cl-remove-if-not #'cdr options)
                           :multi (eq (gethash "multiSelect" q) t)))))

(defconst romacs-agent--claude-stream-end
  "\"type\":\"stream_event\"\\(?:,\"uuid\":\"[^\"]*\"\\)?},\"seq\":[0-9]+,\"t\":[-+.0-9eE]+}"
  "How a `stream_event' record's line ends: keys are written sorted.")

(defconst romacs-agent--claude-assistant-end
  "\"type\":\"assistant\"\\(?:,\"uuid\":\"[^\"]*\"\\)?},\"seq\":[0-9]+,\"t\":[-+.0-9eE]+}$"
  "How an `assistant' record's line ends.")

(defun romacs-agent--claude-streamed-skip ()
  "In a buffer of journal lines, a function of a line's start and end
saying whether it is a `stream_event' of a content block an `assistant'
record among them says whole; nil when none does.  Claude writes an
`assistant' record as each of a message's blocks ends, before the next
begins, under the message's id: a block is whole when a record of its
message follows, wherever the lines begin.  One cut short, or still
streaming, has none: its deltas are read, and every message's own start
and end.  A stream line starts with its message's id (`api_message_id')
and a block's names it by the event's `index'; no string can hold a
quoted key."
  (let ((whole (make-hash-table :test #'equal)))
    (goto-char (point-min))
    (while (re-search-forward romacs-agent--claude-assistant-end nil t)
      (let* ((end (point))
             (record (ignore-errors (json-parse-string (buffer-substring (line-beginning-position) end)
                                                       :object-type 'hash-table)))
             (message (and (hash-table-p record) (hash-table-p (gethash "out" record))
                           (gethash "message" (gethash "out" record))))
             (id (and (hash-table-p message) (gethash "id" message)))
             (content (and id (gethash "content" message))))
        (when (and (stringp id) (vectorp content))
          (puthash id (line-beginning-position) whole))))
    (and (> (hash-table-count whole) 0)
         (lambda (start end)
           (and (eq (char-after (+ start 9)) ?a)
                (save-excursion
                  (goto-char start)
                  (when-let* (((looking-at "{\"out\":{\"api_message_id\":\"\\([^\"]+\\)\""))
                              (last (gethash (match-string 1) whole))
                              ((< start last))
                              ((progn (goto-char end)
                                      (looking-back romacs-agent--claude-stream-end (max start (- end 200))))))
                    (goto-char start)
                    ;; A message's own events (its start, its end) name
                    ;; no block, and are read.
                    (re-search-forward "\"index\":[0-9]+" end t))))))))

(defun romacs-agent--claude-session-rules (request)
  "The permission updates allowing REQUEST's tool for the rest of the
session: what Claude Code suggests, kept to the session, else its tool."
  (let ((suggestions (gethash "permission_suggestions" request)))
    (if (and (vectorp suggestions) (> (length suggestions) 0))
        (vconcat (mapcar (lambda (suggestion)
                           (let ((update (copy-hash-table suggestion)))
                             (puthash "destination" "session" update)
                             update))
                         suggestions))
      (vector (romacs-mcp--object "type" "addRules" "behavior" "allow" "destination" "session"
                                  "rules" (vector (romacs-mcp--object "toolName" (gethash "tool_name" request))))))))

(defun romacs-agent--claude-respond (session request-id allow message)
  "The control_response answering approval REQUEST-ID: denied with MESSAGE
when ALLOW is nil, else allowed (`romacs-agent-respond'): with the user's
answers in its input, and for the session when asked."
  (let* ((request (gethash request-id (romacs-agent-approvals session)))
         (input (copy-hash-table (or (gethash "input" request) (romacs-mcp--object))))
         (answers (and (consp allow) (plist-get allow :answers))))
    (when answers
      (puthash "answers" (let ((object (romacs-mcp--object)))
                           (dolist (answer answers object) (puthash (car answer) (cdr answer) object)))
               input))
    (romacs-mcp--object
     "type" "control_response"
     "response" (romacs-mcp--object
                 "subtype" "success" "request_id" request-id
                 "response" (cond ((null allow)
                                   (romacs-mcp--object "behavior" "deny" "message" (or message "Denied by the user")))
                                  ((and (consp allow) (plist-get allow :always))
                                   (romacs-mcp--object "behavior" "allow" "updatedInput" input
                                                       "updatedPermissions" (romacs-agent--claude-session-rules request)))
                                  (t (romacs-mcp--object "behavior" "allow" "updatedInput" input)))))))

(defun romacs-agent--claude-conversation-files (home session)
  "The files under HOME, relative to it, that hold SESSION's Claude Code
conversation: its transcript and the directory beside it (tool results,
subagents), its file history (what a rewind restores) and its shell
environment."
  (let ((id (romacs-agent--native-id session)))
    (cl-remove-if-not (lambda (file) (file-exists-p (expand-file-name file home)))
                (append (mapcar (lambda (transcript) (file-relative-name transcript home))
                                (file-expand-wildcards (expand-file-name (format "projects/*/%s.jsonl" id) home)))
                        (mapcar (lambda (dir) (file-relative-name dir home))
                                (cl-remove-if-not #'file-directory-p
                                                  (file-expand-wildcards (expand-file-name (format "projects/*/%s" id) home))))
                        (list (concat "file-history/" id) (concat "session-env/" id))))))

(defconst romacs-agent--claude-project-max 200
  "The longest project name Claude Code files under projects/ as it is:
a longer one is cut there and given a hash this cannot make.")

(defun romacs-agent--claude-project (directory)
  "The directory under projects/ where Claude Code files the
conversations run in DIRECTORY: its path, each character but an ASCII
letter or digit a hyphen."
  (replace-regexp-in-string "[^A-Za-z0-9]" "-" (directory-file-name (expand-file-name directory))))

(defun romacs-agent--claude-cwd-copies (home session froms to)
  "The copies, (SOURCE . TARGET) under HOME, that let SESSION's Claude
Code conversation resume from TO, where Claude Code looks: its transcript
and the directory beside it, from the project of the first of the names
FROMS that holds it to TO's.  `lost' when none does, or TO's project's
name is longer than Claude Code keeps."
  (let* ((projects (expand-file-name "projects" home)) (id (romacs-agent--native-id session))
         (new (romacs-agent--claude-project to))
         (old (cl-loop for from in froms
                       for project = (romacs-agent--claude-project from)
                       when (and (<= (length project) romacs-agent--claude-project-max)
                                 (file-exists-p (expand-file-name (concat project "/" id ".jsonl") projects)))
                       return project)))
    (if (or (null old) (> (length new) romacs-agent--claude-project-max)) 'lost
      (cl-loop for name in (list (concat id ".jsonl") id)
               for source = (expand-file-name name (expand-file-name old projects))
               when (file-exists-p source)
               collect (cons source (expand-file-name name (expand-file-name new projects)))))))

(defun romacs-agent--claude-log-path (session)
  "Path to SESSION's active Claude Code harness log, or nil."
  (when-let* ((home (romacs-agent--home 'claude (romacs-agent-config-dir session)))
              (id (romacs-agent--native-id session)))
    (or (romacs-agent-claude-history--find home id)
        (when-let* ((cwd (romacs-agent-cwd session))
                    (proj (romacs-agent--claude-project cwd))
                    ((<= (length proj) romacs-agent--claude-project-max)))
          (expand-file-name (format "projects/%s/%s.jsonl" proj id) home)))))

(defun romacs-agent--claude-mode-kind (mode)
  "Claude Code's permission MODE among every harness's (`romacs-agent-mode-kind')."
  (romacs-agent-driver-mode-kind romacs-agent--claude-modes mode))

(romacs-agent-define-harness 'claude
  :display "Claude Code" :icon 'claude :t3-driver "claudeAgent"
  :config-variable "CLAUDE_CONFIG_DIR" :config-default "~/.claude"
  :program-option 'romacs-agent-claude-program :arguments-option 'romacs-agent-claude-arguments
  :idle-compact-prompt "/compact"
  :mode-kind #'romacs-agent--claude-mode-kind
  :modes romacs-agent--claude-modes
  :set-mode #'romacs-agent--claude-set-mode
  ;; What Claude Code sets for the commands it runs (a parent session's).
  :scrub '("CLAUDECODE" "CLAUDE_AGENT_SDK_VERSION" "CLAUDE_CODE_CHILD_SESSION" "CLAUDE_CODE_ENTRYPOINT"
           "CLAUDE_CODE_EXECPATH" "CLAUDE_CODE_MESSAGING_SOCKET" "CLAUDE_CODE_MESSAGING_TOKEN"
           "CLAUDE_CODE_SESSION_ATTENDED" "CLAUDE_CODE_SESSION_ID" "CLAUDE_EFFORT" "CLAUDE_PID")
  :lifetime 'persistent :forks #'romacs-agent--claude-forking
  :streamed-skip #'romacs-agent--claude-streamed-skip
  :conversation-files #'romacs-agent--claude-conversation-files
  :cwd-copies #'romacs-agent--claude-cwd-copies
  :rollback #'romacs-agent--claude-rollback
  :resume-at #'romacs-agent--claude-cursor
  ;; A renewed conversation is named by Romacs, as a first one is.
  :renew #'romacs-agent--claude-renew
  :next #'romacs-agent--claude-next
  :plan #'romacs-agent--claude-plan
  :presented-plan-p #'romacs-agent--claude-presented-plan-p
  :select #'romacs-agent--claude-select
  :models-probe #'romacs-agent--claude-models-probe
  :argv #'romacs-agent--claude-argv
  :input #'romacs-agent--claude-user
  :interrupt #'romacs-agent--claude-interrupt
  :respond #'romacs-agent--claude-respond
  :request-event #'romacs-agent--claude-request-event
  :decode #'romacs-agent--claude-decode
  :decode-context #'romacs-agent--claude-decode-context
  :tool-error #'romacs-agent--claude-tool-error
  :subagent-tool #'romacs-agent--claude-subagent-tool
  :sender-fields '((:claude-session . "claudeSession"))
  :external-reply-line #'romacs-agent--claude-reply-line
  :usage #'romacs-agent--claude-usage
  :usage-request #'romacs-agent--claude-usage-request
  :credentials-stamp #'romacs-agent--claude-credentials-stamp
  ;; A turn the harness's end cut short goes on (Claude Code's own switch).
  :resume-environment '("CLAUDE_CODE_RESUME_INTERRUPTED_TURN=1")
  :native-id-p #'romacs-agent--uuid-p
  :log-path #'romacs-agent--claude-log-path
  :history '(:find romacs-agent-claude-history--find
             :keep romacs-agent-claude-history--keep
             :events romacs-agent-claude-history--events
             :page-events romacs-agent-claude-history--page-events))

(provide 'romacs-agent-claude)
;;; romacs-agent-claude.el ends here

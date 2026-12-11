;;; romacs-agent-agy.el --- Antigravity CLI, as Romacs runs it  -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Antigravity CLI's driver (`romacs-agent-define-harness'): one `agy acp'
;; process per session, JSON-RPC 2.0 lines both ways (ACP stdio transport).
;; It starts up by `initialize', then `session/new', or `session/resume'
;; going on with its conversation, and applies any requested model, effort
;; (`thought_level') or plan mode via `session/set_config_option'.
;; A message is a `session/prompt'; an interrupt is `session/cancel'.
;; Its `session/request_permission' requests come to the user (or Romacs's
;; approval policy); any other request it makes is refused.
;;
;; A request's id names its method ("session/prompt:12"): an answer says
;; what it answers with no table kept.

;;; Code:

(require 'cl-lib)
(require 'json)
(require 'seq)
(require 'subr-x)
(require 'romacs-agent)
(require 'romacs-agent-agy-brain)
(require 'romacs-agent-agy-usage)
(require 'romacs-agent-driver)
(require 'romacs-agent-glyphs)
(require 'romacs-agent-record)
(require 'romacs-mcp)

(defcustom romacs-agent-agy-program "agy"
  "The Antigravity CLI executable."
  :type 'string :group 'romacs-agent)

(defcustom romacs-agent-agy-arguments nil
  "Further arguments for `agy acp', passed through untouched, as
`romacs-agent-claude-arguments' are for Claude Code."
  :type '(repeat string) :group 'romacs-agent)

;;; Wire helpers

(defun romacs-agent--agy-request (method number params)
  "The JSON-RPC 2.0 request METHOD with PARAMS, its id NUMBER under METHOD's name."
  (romacs-agent-driver-rpc-request method number params "2.0"))

(defun romacs-agent--agy-auth-error-p (object)
  "Whether OBJECT reports an authentication failure."
  (let ((code (romacs-agent-driver-rpc-error-code object))
        (msg (romacs-agent-driver-rpc-error object)))
    (or (eql code -32000)
        (and (stringp msg) (string-match-p "authentication required\\|not authenticated\\|sign in" (downcase msg))))))

;;; Command line and MCP servers

(defconst romacs-agent--agy-modes
  '(("bypass" :kind bypass :label "Bypass" :description "Auto-approve all tools (--dangerously-skip-permissions)")
    ("auto" :kind auto :label "Auto" :description "Approve edits and safe commands; ask before irreversible actions")
    ("accept-edits" :kind edits :label "Accept edits" :description "Approve file edits in the workspace without asking")
    ("default" :kind ask :label "Ask" :description "Ask before edits and commands")
    ("plan" :kind plan :label "Plan" :description "Plan carefully before executing a task"))
  "Permission modes Antigravity offers.")

(defun romacs-agent--agy-bypass-p (session)
  "Whether SESSION runs with `--dangerously-skip-permissions' (bypass mode)."
  (let* ((options (romacs-agent-options session))
         (explicit (plist-get options :mode)))
    (cond ((equal explicit "bypass") t)
          ((and (stringp explicit) (not (equal explicit "plan"))) nil)
          (t (let ((instance (romacs-agent--instance (romacs-agent-provider session) 'agy)))
               (and (member "--dangerously-skip-permissions" (plist-get instance :arguments)) t))))))

(defun romacs-agent--agy-effective-mode (mode bypass)
  "Effective Romacs permission mode from ACP MODE and BYPASS flag.
`agy acp' reports `default' even under `--dangerously-skip-permissions';
any non-plan mode under bypass is reported as `bypass'."
  (cond ((equal mode "plan") "plan")
        (bypass "bypass")
        (t mode)))

(defun romacs-agent--agy-argv (session _resume)
  "`agy acp''s command line for SESSION; its startup says if it resumes."
  (let* ((instance (romacs-agent--instance (romacs-agent-provider session) 'agy))
         (config-dir (romacs-agent-config-dir session))
         (bypass (romacs-agent--agy-bypass-p session))
         (extra (cl-remove "--dangerously-skip-permissions" (plist-get instance :arguments) :test #'equal)))
    (append (romacs-agent--environment-words session)
            (list "AGY_CLI_DISABLE_AUTO_UPDATE=true"
                  (plist-get instance :program) "acp" "--stdio")
            (when config-dir (list "--gemini-dir" config-dir))
            (when bypass (list "--dangerously-skip-permissions"))
            extra)))

(defun romacs-agent--agy-mcp-servers (session)
  "ACP mcpServers vector for SESSION: Romacs's relay, then
`romacs-agent-extra-mcp-servers'."
  (vconcat
   (list (romacs-mcp--object
          "name" "romacs"
          "command" (romacs-agent--program "romacs-mcp")
          "args" (vconcat (romacs-agent--relay-args session))
          "env" []))
   (mapcar (pcase-lambda (`(,name ,command ,args ,env))
             (romacs-mcp--object
              "name" name "command" command "args" (vconcat args)
              "env" (vconcat (mapcar (pcase-lambda (`(,variable . ,value))
                                       (romacs-mcp--object "name" variable "value" value))
                                     env))))
           (romacs-agent--extra-mcp-servers session))))

;;; Models and config options

(defun romacs-agent--agy-initialize (number)
  "Romacs's ACP `initialize' request with id NUMBER."
  (romacs-agent--agy-request
   "initialize" number
   (romacs-mcp--object "protocolVersion" 1
                       "clientCapabilities" (romacs-mcp--object "elicitation" (romacs-mcp--object "form" (romacs-mcp--object)))
                       "clientInfo" (romacs-mcp--object "name" "romacs" "title" "Romacs" "version" emacs-version))))

(defun romacs-agent--agy-probed-models (line)
  "What LINE says to the models probe, or nil."
  (let ((err (romacs-agent-driver-rpc-error line)))
    (pcase (gethash "id" line)
      ("initialize:1" (and err (list :error err)))
      ("session/new:2" (if err (list :error err)
                         (list :models (romacs-agent--agy-models (gethash "result" line))))))))

(defun romacs-agent--agy-models-probe (instance)
  "How INSTANCE's Antigravity CLI is asked for its models with no session."
  (let ((config-dir (romacs-agent--config-dir instance)))
    (list :argv (append (list "env" "AGY_CLI_DISABLE_AUTO_UPDATE=true"
                              (plist-get instance :program) "acp" "--stdio")
                        (when config-dir (list "--gemini-dir" config-dir))
                        (plist-get instance :arguments))
          :input (mapconcat (lambda (object) (concat (json-serialize object) "\n"))
                            (list (romacs-agent--agy-initialize 1)
                                  (romacs-agent--agy-request
                                   "session/new" 2
                                   (romacs-mcp--object "cwd" (expand-file-name "~/") "mcpServers" [])))
                            "")
          :read #'romacs-agent--agy-probed-models)))

;;; Writing to it

(defun romacs-agent--agy-session-request (session number)
  "Start or resume SESSION's ACP conversation with request id NUMBER."
  (let* ((native (romacs-agent-harness-session session))
         (params (romacs-mcp--object
                  "cwd" (romacs-agent-cwd session)
                  "mcpServers" (romacs-agent--agy-mcp-servers session)
                  "_meta" (romacs-mcp--object
                           "antigravity" (romacs-mcp--object
                                          "systemPrompt" (romacs-mcp--object
                                                          "append" (romacs-agent--instructions session)))))))
    (when native (puthash "sessionId" native params))
    (romacs-agent--agy-request (if native "session/resume" "session/new") number params)))

(defun romacs-agent--agy-config-request (session number config-id value)
  "Build a `session/set_config_option' request for SESSION."
  (romacs-agent--agy-request
   "session/set_config_option" number
   (romacs-mcp--object "sessionId" (romacs-agent-harness-session session)
                       "configId" config-id "value" value)))

(defun romacs-agent--agy-select (session model effort)
  "Requests moving SESSION's idle Antigravity session to MODEL and EFFORT.
Clearing either to nil restarts the session.  Before `session/new' or
`session/resume' has answered, return nil so startup applies the
committed options."
  (let ((now (romacs-agent--selection session)))
    (cond
     ((or (and (plist-get now :model) (not model)) (and (plist-get now :effort) (not effort)))
      'restart)
     ((not (plist-get (romacs-agent-driver-state session) :session)) nil)
     (t
      (cl-flet ((req (config-id value)
                  (let* ((num (romacs-agent-request-id session))
                         (obj (romacs-agent--agy-config-request session num config-id value)))
                    (cons (gethash "id" obj) obj))))
        (append (when (and model (not (equal model (plist-get now :model))))
                  (list (req "model" model)))
                (when (and effort (not (equal effort (plist-get now :effort))))
                  (list (req "thought_level" effort)))))))))

(defun romacs-agent--agy-plan (session on from)
  "The request putting SESSION in plan mode when ON, else back in FROM."
  (when (romacs-agent-harness-session session)
    (let ((wire-mode (if on "plan" (if (or (null from) (equal from "bypass")) "default" from))))
      (romacs-agent--agy-config-request session (romacs-agent-request-id session) "mode" wire-mode))))

(defun romacs-agent--agy-set-mode (session mode)
  "Apply permission MODE to SESSION: live via ACP, or `restart' when
toggling `--dangerously-skip-permissions' is required."
  (let ((running-bypass (plist-get (romacs-agent-driver-state session) :bypass)))
    (cond
     ((equal mode "plan") (romacs-agent--agy-plan session t nil))
     ((equal mode "bypass")
      (if running-bypass (romacs-agent--agy-plan session nil "default") 'restart))
     (running-bypass 'restart)
     ((romacs-agent-harness-session session)
      (romacs-agent--agy-config-request session (romacs-agent-request-id session) "mode" mode)))))

(defun romacs-agent--agy-mode-kind (mode)
  "Antigravity's MODE among every harness's (`romacs-agent-mode-kind')."
  (or (romacs-agent-driver-mode-kind romacs-agent--agy-modes mode)
      (and (equal mode "always-proceed") 'bypass)))

(defun romacs-agent--agy-image (file)
  "FILE as an ACP image content block."
  (romacs-mcp--object
   "type" "image"
   "mimeType" (romacs-agent-driver-image-mime file)
   "data" (romacs-agent-driver-image-base64 file)))

(defun romacs-agent--agy-prompt-blocks (text)
  "ACP prompt content vector for TEXT and attached images."
  (vconcat (list (romacs-mcp--object "type" "text" "text" text))
           (mapcan (lambda (file)
                     (list (romacs-mcp--object "type" "text" "text" (romacs-agent--image-caption file))
                           (romacs-agent--agy-image file)))
                   (seq-filter #'romacs-agent-image-file-p romacs-agent--message-images))))

(defun romacs-agent--agy-input (session text id)
  "ACP `session/prompt' request for TEXT under request ID."
  (let* ((req (romacs-agent--agy-request
               "session/prompt" id
               (romacs-mcp--object "sessionId" (romacs-agent-harness-session session)
                                   "prompt" (romacs-agent--agy-prompt-blocks text))))
         (req-id (gethash "id" req))
         (state (romacs-agent-driver-state session))
         (baselines (plist-get state :step-baselines)))
    (when (and (romacs-agent--live-p session)
               (null (plist-get state :prompt))
               (not (assoc req-id baselines)))
      (romacs-agent--apply-driver-state
       session
       (list :step-baselines (seq-take (cons (cons req-id (romacs-agent--agy-last-step-index session))
                                             baselines)
                                       8))))
    req))

(defun romacs-agent--agy-interrupt (session)
  "ACP `session/cancel' notification for SESSION's active prompt, or nil."
  (when (and (plist-get (romacs-agent-driver-state session) :prompt)
             (romacs-agent-harness-session session))
    (romacs-agent-driver-rpc-notification
     "session/cancel"
     (romacs-mcp--object "sessionId" (romacs-agent-harness-session session))
     "2.0")))

(defun romacs-agent--agy-steerable-p (session)
  "Whether SESSION's open ACP prompt accepts a steering `session/prompt'."
  (and (plist-get (romacs-agent-driver-state session) :prompt)
       (zerop (hash-table-count (romacs-agent-approvals session)))))

(defun romacs-agent--agy-background-waiting-p (session)
  "Whether SESSION's open ACP prompt is parked waiting on background work."
  (let ((state (romacs-agent-driver-state session)))
    (and (plist-get state :waiting-bg)
         (plist-get state :prompt)
         (or (plist-get state :subagents) (plist-get state :bg-tools))
         (zerop (hash-table-count (romacs-agent-approvals session))))))

(defun romacs-agent--agy-clear-background-waiting (session)
  "Clear SESSION's parked background-waiting flag."
  (romacs-agent--apply-driver-state session '(:waiting-bg nil)))

(defun romacs-agent--agy-option-id (options allow always)
  "Pick the ACP permission optionId from OPTIONS for ALLOW and ALWAYS."
  (let ((opts (if (vectorp options) (append options nil) nil)))
    (cl-flet ((find-kind (kinds)
                (cl-some (lambda (kind)
                           (cl-loop for opt in opts
                                    when (and (hash-table-p opt) (equal (gethash "kind" opt) kind))
                                    return (gethash "optionId" opt)))
                         kinds)))
      (or (cond ((not allow) (find-kind '("reject_once" "reject_always")))
                (always (find-kind '("allow_always" "allow_once")))
                (t (find-kind '("allow_once" "allow_always"))))
          (and (car opts) (hash-table-p (car opts)) (gethash "optionId" (car opts)))
          (if allow "allow" "deny")))))

(defun romacs-agent--agy-interaction-p (params)
  "Whether `session/request_permission' PARAMS is an interactive question."
  (let* ((tc (and (hash-table-p params) (gethash "toolCall" params)))
         (tid (and (hash-table-p tc) (romacs-agent--value (gethash "toolCallId" tc))))
         (opts (and (hash-table-p params) (gethash "options" params))))
    (and (stringp tid) (string-prefix-p "interaction_" tid)
         (vectorp opts) (> (length opts) 0))))

(defun romacs-agent--agy-interaction-questions (params)
  "Build Romacs `:questions' list from an `interaction_*' permission PARAMS."
  (let* ((tc (gethash "toolCall" params))
         (q (or (and (hash-table-p tc) (romacs-agent--agy-non-blank (romacs-agent--value (gethash "title" tc))))
                "Choose an option."))
         (labels (cl-loop for opt across (gethash "options" params)
                          when (hash-table-p opt)
                          collect (or (romacs-agent--agy-non-blank (romacs-agent--value (gethash "name" opt)))
                                      (romacs-agent--agy-non-blank (romacs-agent--value (gethash "optionId" opt)))
                                      ""))))
    (list (list q :header "Question" :options labels :multi nil :no-other t))))

(defun romacs-agent--agy-other-field-p (field)
  "Whether JSON schema FIELD is an Antigravity `Other' companion text field."
  (and (hash-table-p field)
       (equal (romacs-agent--value (gethash "type" field)) "string")
       (equal (romacs-agent--value (gethash "title" field)) "Other")))

(defun romacs-agent--agy-schema-choices (schema)
  "Return ((LABEL . VALUE) ...) for JSON SCHEMA's `oneOf'/`anyOf'/`enum'."
  (let ((alts (or (romacs-agent--value (gethash "oneOf" schema))
                  (romacs-agent--value (gethash "anyOf" schema))))
        (enums (romacs-agent--value (gethash "enum" schema))))
    (cond
     ((vectorp alts)
      (cl-loop for item across alts
               when (hash-table-p item)
               for val = (romacs-agent--value (gethash "const" item))
               for title = (or (romacs-agent--agy-non-blank (romacs-agent--value (gethash "title" item)))
                               (and (stringp val) val))
               when (and title val) collect (cons title val)))
     ((vectorp enums)
      (cl-loop for val across enums
               when (stringp val) collect (cons val val))))))

(defun romacs-agent--agy-elicitation-field (key idx field folded)
  "Build one elicitation field plist for KEY at 1-based IDX from FIELD and FOLDED."
  (let* ((is-array (equal (romacs-agent--value (gethash "type" field)) "array"))
         (items (and is-array (romacs-agent--value (gethash "items" field))))
         (choices (romacs-agent--agy-schema-choices (if (hash-table-p items) items field)))
         (desc (romacs-agent--agy-non-blank (romacs-agent--value (gethash "description" field))))
         (title (romacs-agent--agy-non-blank (romacs-agent--value (gethash "title" field))))
         (other-key (let ((ok (concat key "_other"))) (and (member ok folded) ok))))
    (list :id key :question (or desc title key)
          :header (if desc (or title (format "Question %d" idx)) (format "Question %d" idx))
          :options (mapcar #'car choices) :values choices :multi is-array :other-key other-key)))

(defun romacs-agent--agy-elicitation-fields (params)
  "Parse `elicitation/create' form PARAMS into ordered field plists, or nil."
  (let* ((mode (and (hash-table-p params) (romacs-agent--value (gethash "mode" params))))
         (schema (and (equal mode "form") (romacs-agent--value (gethash "requestedSchema" params))))
         (props (and (hash-table-p schema) (romacs-agent--value (gethash "properties" schema)))))
    (when (hash-table-p props)
      (let* ((keys (hash-table-keys props))
             (folded (cl-loop for k in keys for other = (concat k "_other")
                              when (romacs-agent--agy-other-field-p (gethash other props)) collect other))
             (visible (cl-remove-if (lambda (k) (member k folded)) keys))
             (ordered (if (and visible (cl-every (lambda (k) (string-match-p "\\`q[0-9]+\\'" k)) visible))
                          (sort (copy-sequence visible)
                                (lambda (a b) (< (string-to-number (substring a 1))
                                                 (string-to-number (substring b 1)))))
                        visible)))
        (cl-loop for key in ordered for idx from 1 for field = (gethash key props)
                 when (hash-table-p field)
                 collect (romacs-agent--agy-elicitation-field key idx field folded))))))

(defun romacs-agent--agy-elicitation-questions (params)
  "Build Romacs `:questions' list from `elicitation/create' PARAMS, or nil."
  (when-let* ((fields (romacs-agent--agy-elicitation-fields params)))
    (mapcar (lambda (f)
              (list (plist-get f :question)
                    :header (plist-get f :header)
                    :options (plist-get f :options)
                    :multi (plist-get f :multi)))
            fields)))

(defun romacs-agent--agy-interaction-option-id (params answers)
  "Resolve chosen optionId for `interaction_*' PARAMS from ANSWERS alist."
  (let* ((tc (gethash "toolCall" params))
         (q (or (and (hash-table-p tc) (romacs-agent--agy-non-blank (romacs-agent--value (gethash "title" tc))))
                "Choose an option."))
         (ans (string-trim (or (cdr (assoc q answers)) (cdar answers) "")))
         (opts (append (gethash "options" params) nil)))
    (or (cl-loop for o in opts
                 when (and (hash-table-p o) (equal (gethash "optionId" o) ans))
                 return (gethash "optionId" o))
        (cl-loop for o in opts
                 when (and (hash-table-p o)
                           (equal (romacs-agent--agy-non-blank (romacs-agent--value (gethash "name" o))) ans))
                 return (gethash "optionId" o)))))

(defun romacs-agent--agy-split-multi-answer (answer values)
  "Split comma-joined ANSWER against VALUES into (SELECTED . EXTRA).
VALUES is an alist of (LABEL . WIRE-VALUE)."
  (let ((parts (cl-remove-if #'string-empty-p (mapcar #'string-trim (split-string answer ","))))
        (selected nil) (extra nil))
    (dolist (p parts)
      (if-let* ((hit (or (assoc p values) (rassoc p values))))
          (push (cdr hit) selected)
        (push p extra)))
    (cons (nreverse selected) (nreverse extra))))

(defun romacs-agent--agy-elicitation-content (params answers)
  "Encode ANSWERS alist into an `elicitation/create' response content table."
  (let ((content (romacs-mcp--object)))
    (dolist (f (romacs-agent--agy-elicitation-fields params) content)
      (let* ((raw (string-trim (or (cdr (assoc (plist-get f :question) answers)) "")))
             (id (plist-get f :id))
             (other-key (plist-get f :other-key))
             (values (plist-get f :values)))
        (unless (string-empty-p raw)
          (if (plist-get f :multi)
              (pcase-let ((`(,sel . ,extra) (romacs-agent--agy-split-multi-answer raw values)))
                (when sel (puthash id (vconcat sel) content))
                (when extra
                  (if other-key (puthash other-key (string-join extra "\n") content)
                    (puthash id (vconcat sel extra) content))))
            (if-let* ((hit (or (assoc raw values) (rassoc raw values))))
                (puthash id (cdr hit) content)
              (puthash (or other-key id) raw content))))))))

(defun romacs-agent--agy-respond (session request-id allow _message)
  "JSON-RPC response answering ACP permission or elicitation REQUEST-ID."
  (pcase-let* ((`(,wire ,method ,params) (gethash request-id (romacs-agent-approvals session)))
               (answers (and (consp allow) (plist-get allow :answers)))
               (always (and (consp allow) (plist-get allow :always))))
    (cond
     ((equal method "elicitation/create")
      (let ((content (and allow (romacs-agent--agy-elicitation-content params answers))))
        (romacs-mcp--object
         "jsonrpc" "2.0" "id" wire
         "result" (if (and content (> (hash-table-count content) 0))
                      (romacs-mcp--object "action" "accept" "content" content)
                    (romacs-mcp--object "action" "cancel")))))
     ((and (equal method "session/request_permission") (romacs-agent--agy-interaction-p params))
      (let ((opt (and allow (romacs-agent--agy-interaction-option-id params answers))))
        (romacs-mcp--object
         "jsonrpc" "2.0" "id" wire
         "result" (romacs-mcp--object
                   "outcome" (if opt (romacs-mcp--object "outcome" "selected" "optionId" opt)
                               (romacs-mcp--object "outcome" "cancelled"))))))
     (t
      (let ((option-id (romacs-agent--agy-option-id (and (hash-table-p params) (gethash "options" params))
                                                    allow always)))
        (romacs-mcp--object
         "jsonrpc" "2.0" "id" wire
         "result" (romacs-mcp--object "outcome" (romacs-mcp--object "outcome" "selected" "optionId" option-id))))))))

;;; Startup and owed lines

(defun romacs-agent--agy-owed-line (session owed)
  "The JSON-RPC object OWED asks to write."
  (pcase owed
    (`(:reply ,id ,method) (romacs-agent-driver-rpc-refuse id method "2.0"))
    (`(:config ,config-id ,value)
     (romacs-agent--agy-config-request session (romacs-agent-request-id session) config-id value))))

(defun romacs-agent--agy-next (session)
  "Return the next line owed to `agy acp', or SESSION's next startup step."
  (let* ((state (romacs-agent-driver-state session))
         (owed (plist-get state :owed))
         (inflight (plist-get state :config-inflight))
         (sent (plist-get state :sent)))
    (cond
     ((when-let* ((reply (cl-find :reply owed :key #'car)))
        (romacs-agent--agy-owed-line session reply)))
     ((and (null inflight) (car owed))
      (romacs-agent--agy-owed-line session (car owed)))
     (inflight nil)
     ((plist-get state :session) :ready)
     ((null sent) (romacs-agent--agy-initialize (romacs-agent-request-id session)))
     ((and (equal sent "initialize") (plist-get state :initialized))
      (romacs-agent--agy-session-request session (romacs-agent-request-id session))))))

;;; Tool normalization (for `romacs-agent-rows')

(defun romacs-agent--agy-tool-name (raw-name)
  "Normalize Antigravity tool RAW-NAME."
  (let ((raw (and (stringp raw-name) (string-trim raw-name))))
    (cond
     ((not (stringp raw)) "tool")
     ((string-match "\\`\\(?:Run\\|Running\\) \\([A-Za-z0-9_:-]+\\)\\??\\'" raw)
      (romacs-agent--agy-tool-name (match-string 1 raw)))
     ((string-match "\\`default_api:\\(.+\\)\\'" raw) (match-string 1 raw))
     ((string-match "\\`[^:]+:\\(romacs_.+\\)\\'" raw) (match-string 1 raw))
     (t raw))))

(defun romacs-agent--agy-tool-read-input (args)
  "Convert `read_file' ARGS into a Read row's input object."
  (let* ((start (romacs-agent--value (gethash "StartLine" args)))
         (end (romacs-agent--value (gethash "EndLine" args)))
         (input (romacs-mcp--object "file_path" (or (romacs-agent--value (gethash "Path" args)) ""))))
    (when (integerp start) (puthash "offset" start input))
    (when (and (integerp start) (integerp end) (>= end start))
      (puthash "limit" (1+ (- end start)) input))
    input))

(defun romacs-agent--agy-first-line (text)
  "First non-blank trimmed line of TEXT, or nil."
  (when (and (stringp text) (string-match "\\`[ \t\n\r]*\\([^\n\r]+\\)" text))
    (let ((line (string-trim (match-string 1 text))))
      (unless (string-empty-p line) line))))

(defun romacs-agent--agy-subagent-title (args)
  "Display title for an `invoke_subagent' call from ARGS."
  (or (romacs-agent--agy-non-blank (romacs-agent--value (gethash "Role" args)))
      (when-let* ((line (romacs-agent--agy-first-line (romacs-agent--value (gethash "Prompt" args)))))
        (truncate-string-to-width line 60 nil nil "…"))
      (romacs-agent--agy-non-blank (romacs-agent--value (gethash "TypeName" args)))
      "subagent"))

(defun romacs-agent--agy-subagent-type (args)
  "Subtitle string (type, model, workspace) for `invoke_subagent' ARGS, or nil."
  (let* ((type-name (romacs-agent--agy-non-blank (romacs-agent--value (gethash "TypeName" args))))
         (model (romacs-agent--agy-non-blank (romacs-agent--value (gethash "Model" args))))
         (workspace (romacs-agent--agy-non-blank (romacs-agent--value (gethash "Workspace" args))))
         (parts (delq nil (list type-name
                                (and model (not (equal model "inherit")) model)
                                (and workspace (not (equal workspace "inherit")) workspace)))))
    (when parts (string-join parts " · "))))

(defun romacs-agent--agy-subagent-tool (name input)
  "Return (:title TITLE :type TYPE) if tool NAME with INPUT is a subagent."
  (when (equal name "Agent")
    (list :title (and (hash-table-p input) (or (gethash "description" input) "subagent"))
          :type (and (hash-table-p input) (gethash "subagent_type" input)))))

(defun romacs-agent--agy-tool-subagent-input (args)
  "Convert `invoke_subagent' ARGS into an Agent row's input object."
  (let ((input (romacs-mcp--object "description" (romacs-agent--agy-subagent-title args)))
        (sub-type (romacs-agent--agy-subagent-type args))
        (prompt (romacs-agent--value (gethash "Prompt" args)))
        (model (romacs-agent--agy-non-blank (romacs-agent--value (gethash "Model" args))))
        (workspace (romacs-agent--agy-non-blank (romacs-agent--value (gethash "Workspace" args)))))
    (when sub-type (puthash "subagent_type" sub-type input))
    (when (and (stringp prompt) (not (string-empty-p prompt))) (puthash "prompt" prompt input))
    (when (and model (not (equal model "inherit"))) (puthash "model" model input))
    (when (and workspace (not (equal workspace "inherit"))) (puthash "workspace" workspace input))
    input))

(defun romacs-agent--agy-subagent-conv-id (update)
  "Extract subagent `conversationId' from ACP UPDATE output, or nil."
  (let* ((raw (romacs-agent--value (gethash "rawOutput" update)))
         (obj (cond ((hash-table-p raw) raw)
                    ((and (stringp raw) (string-match-p "\\`[ \t\n]*{" raw))
                     (ignore-errors (json-parse-string raw :object-type 'hash-table :null-object nil :false-object nil)))
                    ((when-let* ((text (romacs-agent--agy-content-text (gethash "content" update)))
                                 ((string-match-p "\\`[ \t\n]*{" text)))
                       (ignore-errors (json-parse-string text :object-type 'hash-table :null-object nil :false-object nil)))))))
    (when (hash-table-p obj)
      (romacs-agent--agy-non-blank (or (romacs-agent--value (gethash "conversationId" obj))
                                       (romacs-agent--value (gethash "conversation_id" obj)))))))

(defun romacs-agent--agy-tool-message-input (args subagents &optional retired)
  "Convert `send_message' ARGS into a `Message subagent' input object."
  (let* ((recipient (romacs-agent--value (gethash "Recipient" args)))
         (entry (or (romacs-agent--agy-subagent-entry subagents recipient)
                    (romacs-agent--agy-subagent-entry retired recipient)))
         (input (romacs-mcp--object "recipient" (or recipient "")
                                    "message" (or (romacs-agent--value (gethash "Message" args)) ""))))
    (when (nth 2 entry) (puthash "recipient_title" (nth 2 entry) input))
    input))

(defun romacs-agent--agy-tool-manage-input (args)
  "Convert `manage_subagents' ARGS into a `Manage subagents' input object."
  (let ((input (romacs-mcp--object "action" (or (romacs-agent--value (gethash "Action" args)) "list")))
        (ids (romacs-agent--value (gethash "ConversationIds" args))))
    (when (vectorp ids) (puthash "conversation_ids" ids input))
    input))

(defun romacs-agent--agy-tool-define-input (args)
  "Convert `define_subagent' ARGS into a `Define subagent' input object."
  (let ((input (romacs-mcp--object "name" (or (romacs-agent--value (gethash "Name" args)) "subagent")))
        (desc (romacs-agent--value (gethash "Description" args))))
    (when (stringp desc) (puthash "description" desc input))
    input))

(defun romacs-agent--agy-tool (update &optional subagents retired resolved-name)
  "Return (NAME INPUT) for ACP tool_call/tool_call_update UPDATE.
SUBAGENTS and RETIRED are the driver state's active and completed subagent
lists, when available.  RESOLVED-NAME overrides name/title extraction."
  (let* ((name (or resolved-name
                   (romacs-agent--agy-tool-name (or (romacs-agent--value (gethash "name" update))
                                                    (romacs-agent--value (gethash "title" update))))))
         (args (or (and (hash-table-p (gethash "args" update)) (gethash "args" update))
                   (and (hash-table-p (gethash "rawInput" update)) (gethash "rawInput" update))
                   (romacs-mcp--object))))
    (pcase name
      ("run_command"
       (list "Bash" (romacs-mcp--object "command" (or (romacs-agent--value (gethash "CommandLine" args))
                                                      (romacs-agent--value (gethash "title" update)) "")
                                        "description" (romacs-agent--value (gethash "toolSummary" args)))))
      ("read_file" (list "Read" (romacs-agent--agy-tool-read-input args)))
      ("edit_file"
       (list "Edit" (romacs-mcp--object "file_path" (or (romacs-agent--value (gethash "Path" args)) "")
                                        "old_string" (or (romacs-agent--value (gethash "Target" args)) "")
                                        "new_string" (or (romacs-agent--value (gethash "Replacement" args)) ""))))
      ("write_file"
       (list "Write" (romacs-mcp--object "file_path" (or (romacs-agent--value (gethash "Path" args)) "")
                                         "content" (or (romacs-agent--value (gethash "Content" args)) ""))))
      ("grep_search"
       (list "Grep" (romacs-mcp--object "pattern" (or (romacs-agent--value (gethash "Query" args)) "")
                                        "path" (romacs-agent--value (gethash "SearchPath" args)))))
      ("find_by_name"
       (list "Glob" (romacs-mcp--object "pattern" (or (romacs-agent--value (gethash "Pattern" args)) "")
                                        "path" (romacs-agent--value (gethash "SearchDirectory" args)))))
      ("search_web" (list "WebSearch" (romacs-mcp--object "query" (or (romacs-agent--value (gethash "query" args)) ""))))
      ("read_url" (list "WebFetch" (romacs-mcp--object "url" (or (romacs-agent--value (gethash "Url" args))
                                                                 (romacs-agent--value (gethash "url" args)) ""))))
      ("invoke_subagent" (list "Agent" (romacs-agent--agy-tool-subagent-input args)))
      ("send_message" (list "Message subagent" (romacs-agent--agy-tool-message-input args subagents retired)))
      ("manage_subagents" (list "Manage subagents" (romacs-agent--agy-tool-manage-input args)))
      ("define_subagent" (list "Define subagent" (romacs-agent--agy-tool-define-input args)))
      (_ (list name args)))))

(defun romacs-agent--agy-content-text (content)
  "Extract text from an ACP content vector or object."
  (cond
   ((stringp content) content)
   ((hash-table-p content)
    (or (romacs-agent--value (gethash "text" content))
        (when-let* ((inner (romacs-agent--value (gethash "content" content))))
          (romacs-agent--agy-content-text inner))
        ""))
   ((vectorp content)
    (mapconcat #'romacs-agent--agy-content-text content ""))
   (t "")))

(defun romacs-agent--agy-output (update)
  "Extract tool output string from ACP tool_call_update UPDATE."
  (let ((raw (romacs-agent--value (gethash "rawOutput" update)))
        (content (romacs-agent--value (gethash "content" update))))
    (cond
     ((stringp raw) raw)
     ((hash-table-p raw)
      (or (and (stringp (gethash "output" raw)) (gethash "output" raw))
          (and (stringp (gethash "text" raw)) (gethash "text" raw))
          (and (stringp (gethash "error" raw)) (gethash "error" raw))
          (and (hash-table-p (gethash "error" raw)) (romacs-agent--value (gethash "message" (gethash "error" raw))))
          (romacs-agent--json raw)))
     (content (romacs-agent--agy-content-text content))
     (t ""))))

;;; Decoding input and output

(defun romacs-agent--agy-close-message (state reply)
  "Events closing an open streamed assistant message in STATE, or nil."
  (when-let* ((msg (plist-get state :msg-open)))
    (append (unless (and (stringp reply) (string-suffix-p "\n" reply))
              (list (list :type 'delta :text "\n" :message msg)))
            (list (list :type 'message-end :message msg)
                  (list :type 'handshake :state (list :msg-open nil))))))

(defun romacs-agent--agy-elicitation-given-answers (params result)
  "Extract question-to-answer hash table from `elicitation/create' RESULT, or nil."
  (let ((content (and (hash-table-p result) (gethash "content" result)))
        (table (romacs-mcp--object)))
    (when (hash-table-p content)
      (dolist (f (romacs-agent--agy-elicitation-fields params))
        (let* ((val (romacs-agent--value (gethash (plist-get f :id) content)))
               (other (and (plist-get f :other-key)
                           (romacs-agent--agy-non-blank (romacs-agent--value (gethash (plist-get f :other-key) content)))))
               (values (plist-get f :values))
               (labels (append (cond ((vectorp val)
                                      (cl-loop for v across val
                                               collect (or (car (rassoc v values)) (format "%s" v))))
                                     ((stringp val) (list (or (car (rassoc val values)) val))))
                               (when other (list other)))))
          (when labels (puthash (plist-get f :question) (string-join labels ", ") table))))
      (and (> (hash-table-count table) 0) table))))

(defun romacs-agent--agy-decode-input-reply (object id state request)
  "Decode JSON-RPC reply OBJECT for ID written to `agy acp'."
  (if (not request)
      (romacs-agent-driver-paid (plist-get state :owed)
                                (lambda (item) (and (eq (car item) :reply) (equal (cadr item) id))))
    (let* ((approval (romacs-agent-driver-approval-id (plist-get state :run) id))
           (method (nth 1 request))
           (params (nth 2 request))
           (result (gethash "result" object)))
      (if (equal method "elicitation/create")
          (let ((accepted (and (hash-table-p result) (equal (gethash "action" result) "accept")))
                (answers (and (hash-table-p result) (romacs-agent--agy-elicitation-given-answers params result))))
            (list (append (list :type 'answered :request-id approval :behavior (if accepted "allow" "deny"))
                          (when answers (list :answers answers)))))
        (let* ((outcome (and (hash-table-p result) (gethash "outcome" result)))
               (opt-id (and (hash-table-p outcome) (gethash "optionId" outcome)))
               (asked-opts (and (hash-table-p params) (gethash "options" params)))
               (chosen (and (vectorp asked-opts)
                            (cl-loop for o across asked-opts
                                     when (and (hash-table-p o) (equal (gethash "optionId" o) opt-id))
                                     return (gethash "kind" o))))
               (allowed (if (romacs-agent--agy-interaction-p params)
                            (and (stringp opt-id) (not (string-empty-p opt-id)))
                          (or (member chosen '("allow_once" "allow_always"))
                              (and (null chosen) (stringp opt-id) (string-prefix-p "allow" opt-id))))))
          (list (list :type 'answered :request-id approval :behavior (if allowed "allow" "deny"))))))))

(defun romacs-agent--agy-decode-input-config (id params state)
  "Track `session/set_config_option' ID from PARAMS against STATE."
  (let* ((config-id (and (hash-table-p params) (gethash "configId" params)))
         (value (and (hash-table-p params) (gethash "value" params)))
         (owed (plist-get state :owed))
         (match (cl-find-if (lambda (item)
                              (and (eq (car item) :config)
                                   (equal (nth 1 item) config-id)
                                   (equal (nth 2 item) value)))
                            owed))
         (updates (append (when match (list :owed (remove match owed) :config-inflight id))
                          (when (equal config-id "mode") (list :mode-inflight id :mode-asked value)))))
    (when updates
      (list (list :type 'handshake :state updates)))))

(defun romacs-agent--agy-prompt-patch (id state context old-id mid-reply steer-event)
  "Build handshake state patch for `session/prompt' ID under STATE and CONTEXT."
  (let* ((subagents (plist-get state :subagents))
         (superseded (plist-get state :superseded-prompts))
         (next-superseded (if (and old-id (not (equal old-id id)))
                              (seq-take (cons old-id (remove old-id superseded)) 16)
                            superseded))
         (seen (plist-get state :seen-subagents))
         (next-seen (if (or subagents old-id) seen
                      (romacs-agent--agy-keep-seen seen (plist-get context :existing-subagent-ids)))))
    (append (list :prompt id :waiting-bg nil)
            (unless mid-reply (list :msg-open nil :open-tools nil :bg-candidates nil))
            (when mid-reply
              (list :deferred-steers (append (plist-get state :deferred-steers) (list steer-event))))
            (when (and (null old-id) (integerp (plist-get context :step-idx)))
              (list :step-idx (plist-get context :step-idx)))
            (when-let* ((baselines (plist-get state :step-baselines))
                        ((assoc id baselines)))
              (list :step-baselines (cl-remove id baselines :key #'car :test #'equal)))
            (unless (equal next-superseded superseded) (list :superseded-prompts next-superseded))
            (unless (equal next-seen seen) (list :seen-subagents next-seen))
            (when (and (plist-get context :snapshot-seen) (null subagents) (null old-id)
                       (not (plist-get state :seen-seeded)))
              (list :seen-seeded t))
            (when subagents
              (list :subagents (mapcar (lambda (e) (list (car e) (nth 1 e) (nth 2 e) id)) subagents))))))

(defun romacs-agent--agy-decode-input-prompt (object id params state context)
  "Decode `session/prompt' OBJECT with ID and PARAMS under STATE and CONTEXT."
  (let* ((text (romacs-agent--text-of (and (hash-table-p params) (gethash "prompt" params))))
         (images (append (or (gethash "images" object) nil) nil))
         (old-id (plist-get state :prompt))
         (mid-reply (and old-id (plist-get state :msg-open)))
         (steer-event (when mid-reply
                        (append (list :type 'input :text text :images images)
                                (romacs-agent--record-input-context object t))))
         (patch (romacs-agent--agy-prompt-patch id state context old-id mid-reply steer-event)))
    (if mid-reply
        (list (list :type 'handshake :state patch))
      (list (list :type 'record-state :state (list :reply nil))
            (list :type 'handshake :state patch)
            (list :type 'input :text text :images images)))))

(defun romacs-agent--agy-decode-input (object context)
  "Decode JSON-RPC OBJECT written to `agy acp' using CONTEXT."
  (let ((method (gethash "method" object))
        (id (gethash "id" object))
        (params (gethash "params" object))
        (state (plist-get context :state)))
    (cond
     ((equal method "session/prompt")
      (romacs-agent--agy-decode-input-prompt object id params state context))
     ((member method '("initialize" "session/new" "session/resume"))
      (list (list :type 'handshake :state (list :sent (if (string-prefix-p "session/" method) "session" method)))))
     ((equal method "session/set_config_option")
      (romacs-agent--agy-decode-input-config id params state))
     ((null method)
      (romacs-agent--agy-decode-input-reply object id state (plist-get context :request))))))

(defun romacs-agent--agy-startup-configs (options current-model current-effort current-mode)
  "The (:config ID VALUE) entries aligning the ACP session with OPTIONS."
  (let ((want-model (plist-get options :model))
        (want-effort (plist-get options :effort))
        (want-mode (cond ((plist-get options :plan) "plan")
                         ((let ((m (plist-get options :mode)))
                            (and (stringp m) (not (equal m "bypass")) m)))))
        (configs nil))
    (when (and want-model (not (equal want-model current-model)))
      (push (list :config "model" want-model) configs))
    (when (and want-effort (not (equal want-effort current-effort)))
      (push (list :config "thought_level" want-effort) configs))
    (when (and want-mode (not (equal want-mode current-mode)))
      (push (list :config "mode" want-mode) configs))
    (nreverse configs)))

(defun romacs-agent--agy-end-subagents (state end-state &optional prompt-id existing-ids)
  "Task and state events ending active subagents in STATE with END-STATE.
When PROMPT-ID is non-nil, only entries launched in PROMPT-ID (or with no
recorded prompt id) are ended.  EXISTING-IDS are recorded into
`:seen-subagents' when no active entries remain."
  (when-let* ((subagents (plist-get state :subagents)))
    (let ((ending nil)
          (remaining nil))
      (dolist (entry subagents)
        (if (or (null prompt-id) (null (nth 3 entry)) (equal (nth 3 entry) prompt-id))
            (push entry ending)
          (push entry remaining)))
      (when ending
        (let* ((ending (nreverse ending))
               (remaining (nreverse remaining))
               (ended-ids (delq nil (mapcar #'cadr ending)))
               (seen (romacs-agent--agy-keep-seen
                      (plist-get state :seen-subagents)
                      (if remaining ended-ids (append existing-ids ended-ids))))
               (retired (if (eq end-state 'completed)
                            (romacs-agent--agy-keep-retired (plist-get state :retired-subagents) ending)
                          (plist-get state :retired-subagents))))
          (cons (list :type 'handshake
                      :state (list :subagents remaining :seen-subagents seen
                                   :retired-subagents retired :brain-stamp nil))
                (mapcar (lambda (entry)
                          (list :type 'task :id (car entry) :state end-state :subagent t))
                        ending)))))))

(defun romacs-agent--agy-session-subagent-patch (context state)
  "Build `:seen-subagents', `:seen-seeded', and `:retired-subagents' patch."
  (let* ((active (plist-get state :subagents))
         (seen (plist-get state :seen-subagents))
         (next-seen (if active seen
                      (romacs-agent--agy-keep-seen seen (plist-get context :existing-subagent-ids))))
         (retired (plist-get state :retired-subagents))
         (next-retired (if (or active (plist-get context :interrupted))
                           retired
                         (romacs-agent--agy-merge-retired
                          retired active (plist-get context :resumable-subagents)))))
    (append (unless (equal next-seen seen) (list :seen-subagents next-seen))
            (when (and (plist-get context :snapshot-seen) (null active)
                       (not (plist-get state :seen-seeded)))
              (list :seen-seeded t))
            (unless (equal next-retired retired) (list :retired-subagents next-retired)))))

(defun romacs-agent--agy-answer-session (context state result)
  "Decode ACP `session/new' or `session/resume' RESULT."
  (let* ((sid (or (and (hash-table-p result) (romacs-agent--value (gethash "sessionId" result)))
                  (plist-get context :harness-session)))
         (config-options (and (hash-table-p result) (romacs-agent--value (gethash "configOptions" result))))
         (model-opt (romacs-agent--agy-config-option config-options "model"))
         (thought-opt (romacs-agent--agy-config-option config-options "thought_level"))
         (mode-opt (romacs-agent--agy-config-option config-options "mode"))
         (modes-obj (and (hash-table-p result) (romacs-agent--value (gethash "modes" result))))
         (current-model (or (and (hash-table-p model-opt) (romacs-agent--value (gethash "currentValue" model-opt)))
                            (plist-get (plist-get context :options) :model)))
         (current-effort (and (hash-table-p thought-opt) (romacs-agent--value (gethash "currentValue" thought-opt))))
         (raw-mode (or (and (hash-table-p mode-opt) (romacs-agent--value (gethash "currentValue" mode-opt)))
                       (and (hash-table-p modes-obj) (romacs-agent--value (gethash "currentModeId" modes-obj)))))
         (bypass (plist-get context :bypass))
         (effective-mode (romacs-agent--agy-effective-mode raw-mode bypass))
         (models (and (hash-table-p result) (romacs-agent--agy-models result)))
         (plan (romacs-agent--agy-tier-plan result))
         (needed (romacs-agent--agy-startup-configs (plist-get context :options)
                                                    current-model current-effort raw-mode)))
    (append
     (when models (list (list :type 'model-inventory :models models)))
     (list (list :type 'handshake
                 :state (append (list :session sid :bypass bypass)
                                (when plan (list :plan plan))
                                (romacs-agent--agy-session-subagent-patch context state)
                                (when needed (list :owed (append (plist-get state :owed) needed)))))
           (append (list :type 'session :harness-session sid :model current-model)
                   (when effective-mode (list :permission-mode effective-mode))))
     (when (plist-get context :interrupted)
       (append (romacs-agent--agy-end-subagents state 'stopped)
               (list (list :type 'handshake
                           :state '(:prompt nil :waiting-bg nil :open-tools nil :bg-candidates nil :bg-tools nil
                                    :pending-tools nil :step-idx nil :step-baselines nil :deferred-steers nil))
                     (list :type 'done :error t :interrupted t :reason "Cut short when Antigravity stopped")))))))

(defun romacs-agent--agy-answer-config (state id result err)
  "Decode ACP `session/set_config_option' RESULT or ERR for ID."
  (let* ((was-startup (equal id (plist-get state :config-inflight)))
         (was-mode (equal id (plist-get state :mode-inflight)))
         (asked-mode (and was-mode (plist-get state :mode-asked)))
         (config-options (and (hash-table-p result) (romacs-agent--value (gethash "configOptions" result))))
         (model-opt (romacs-agent--agy-config-option config-options "model"))
         (mode-opt (romacs-agent--agy-config-option config-options "mode"))
         (new-model (and (hash-table-p model-opt) (romacs-agent--value (gethash "currentValue" model-opt))))
         (raw-mode (and (hash-table-p mode-opt) (romacs-agent--value (gethash "currentValue" mode-opt))))
         (mode (and raw-mode (romacs-agent--agy-effective-mode raw-mode (plist-get state :bypass))))
         (state-clear (append (when was-startup '(:config-inflight nil))
                              (when was-mode '(:mode-inflight nil :mode-asked nil)))))
    (append
     (when state-clear (list (list :type 'handshake :state state-clear)))
     (when (and was-startup (null err) new-model (plist-get state :session))
       (list (list :type 'session :harness-session (plist-get state :session) :model new-model)))
     (when err
       (list (list :type 'status :text (format "Antigravity config option failed: %s" err))))
     (when (and err was-mode)
       (list (if (equal asked-mode "plan")
                 (list :type 'plan-refused)
               (list :type 'mode-refused :mode asked-mode))))
     (when mode (list (list :type 'mode :permission-mode mode)))
     (list (list :type 'selection-ack :request-id id :ok (null err))))))

(defun romacs-agent--agy-prompt-outcome (context state stop err object)
  "Resolve prompt completion outcome as (:limit :is-error :reason)."
  (let* ((cancelled (equal stop "cancelled"))
         (step (and (not err) (not cancelled)
                    (romacs-agent--agy-parse-error-step (plist-get context :error-step))))
         (limit (or (and err (romacs-agent--agy-limit-error err object))
                    (and (not cancelled) (plist-get state :limit-notice))
                    (plist-get step :limit)
                    (and (equal stop "refusal")
                         (list :text "You have reached your Antigravity quota for this period."))))
         (step-err (and (not limit) (plist-get step :error)))
         (is-error (or (not (null err)) (not (null limit)) (not (null step-err))
                       (member stop '("error" "refusal" "refused"))))
         (reason (or err (and cancelled "Interrupted") (plist-get limit :text)
                     step-err (and is-error stop))))
    (list :limit limit :is-error is-error :reason reason)))

(defun romacs-agent--agy-answer-prompt (context state result err object &optional id)
  "Decode ACP `session/prompt' RESULT or ERR for request ID."
  (let ((active (plist-get state :prompt))
        (superseded (plist-get state :superseded-prompts)))
    (cond
     ((and id (member id superseded))
      (list (list :type 'handshake :state (list :superseded-prompts (remove id superseded)))))
     ((and active id (not (equal id active))) nil)
     (t
      (let* ((stop (and (hash-table-p result) (romacs-agent--value (gethash "stopReason" result))))
             (cancelled (equal stop "cancelled"))
             (reply (plist-get context :reply))
             (outcome (romacs-agent--agy-prompt-outcome context state stop err object))
             (limit (plist-get outcome :limit))
             (is-error (plist-get outcome :is-error))
             (rate-limit (and limit (romacs-agent--agy-rate-limit-event limit (plist-get state :plan))))
             (subagent-end (if (or is-error cancelled) 'stopped 'completed)))
        (append
         (romacs-agent--agy-close-message state reply)
         (plist-get state :deferred-steers)
         (romacs-agent--agy-end-subagents state subagent-end id (plist-get context :existing-subagent-ids))
         (list (list :type 'handshake
                     :state (list :prompt nil :limit-notice nil :waiting-bg nil
                                  :open-tools nil :bg-candidates nil :bg-tools nil
                                  :pending-tools nil :brain-stamp nil :step-idx nil :deferred-steers nil)))
         (when rate-limit (list rate-limit))
         (list (list :type 'done :text reply :error (or is-error cancelled)
                     :interrupted cancelled :reason (plist-get outcome :reason) :limit (and limit t)
                     :failure (and (romacs-agent--agy-auth-error-p object) 'authentication)
                     :context-window (plist-get state :window)))))))))

(defun romacs-agent--agy-answer (context id object)
  "Decode JSON-RPC response OBJECT for request ID using CONTEXT."
  (let* ((state (plist-get context :state))
         (result (romacs-agent--value (gethash "result" object)))
         (err (romacs-agent-driver-rpc-error object))
         (method (romacs-agent-driver-rpc-method id)))
    (pcase method
      ;; A start request refused is a launch that failed, at once: not
      ;; signed in, ACP's auth_required (-32000) answers `session/new'.
      ((guard (and err (member method '("initialize" "session/new" "session/resume"))))
       (let ((auth (romacs-agent--agy-auth-error-p object)))
         (list (list :type 'unstarted
                     :text (if auth
                               (format "Antigravity is not signed in (auth_required: %s): sign in, then stop and resume it" err)
                             (format "Antigravity could not start: %s" err))
                     :failure (and auth 'authentication)))))
      ("initialize" (list (list :type 'handshake :state (list :initialized t))))
      ((or "session/new" "session/resume") (romacs-agent--agy-answer-session context state result))
      ("session/set_config_option" (romacs-agent--agy-answer-config state id result err))
      ("session/prompt" (romacs-agent--agy-answer-prompt context state result err object id))
      (_ (and err (list (list :type 'error :text err)))))))

(defun romacs-agent--agy-request-event (id request)
  "Describe ACP server REQUEST under handle ID, or nil if unsupported."
  (pcase-let ((`(,_ ,method ,params) request))
    (cond
     ((equal method "elicitation/create")
      (when-let* ((questions (romacs-agent--agy-elicitation-questions params)))
        (list :type 'approval :request-id id :tool "Question" :input params
              :questions questions :user t
              :description (romacs-agent--value (gethash "message" params)))))
     ((and (equal method "session/request_permission") (romacs-agent--agy-interaction-p params))
      (let* ((tc (gethash "toolCall" params))
             (questions (romacs-agent--agy-interaction-questions params)))
        (list :type 'approval :request-id id :tool "Question" :input tc
              :questions questions :user t :description (caar questions))))
     ((equal method "session/request_permission")
      (let* ((tool-call (and (hash-table-p params) (gethash "toolCall" params)))
             (desc (and (hash-table-p tool-call) (romacs-agent--value (gethash "title" tool-call)))))
        (pcase-let ((`(,tool ,input) (if (hash-table-p tool-call) (romacs-agent--agy-tool tool-call) (list "Tool" nil))))
          (list :type 'approval :request-id id :tool tool :input input :description desc)))))))

(defun romacs-agent--agy-asked (state id method params)
  "Decode ACP server request ID, METHOD with PARAMS under driver STATE."
  (let* ((wire (list id method params))
         (handle (romacs-agent-driver-approval-id (plist-get state :run) id))
         (event (romacs-agent--agy-request-event handle wire)))
    (if event
        (list (append event (list :approval-wire wire)))
      (list (list :type 'handshake
                  :state (list :owed (append (plist-get state :owed) (list (list :reply id method)))))))))

(defun romacs-agent--agy-plan-status (entries marks)
  "Format ACP plan ENTRIES vector using MARKS alist."
  (concat "Plan: "
          (mapconcat (lambda (entry)
                       (let ((status (and (hash-table-p entry) (gethash "status" entry)))
                             (content (and (hash-table-p entry) (or (gethash "content" entry) ""))))
                         (concat (or (alist-get status marks nil nil #'equal) (alist-get 'default marks))
                                 " " content)))
                     entries "  ")))

(defun romacs-agent--agy-plan-marks ()
  "Glyph alist for formatting ACP plan and `update_steps' checklists."
  (list (cons "completed" (romacs-agent-glyph 'ok))
        (cons "in_progress" (romacs-agent-glyph 'step-doing))
        (cons 'default (romacs-agent-glyph 'step-todo))))

(defun romacs-agent--agy-update-steps-entries (args)
  "Convert `update_steps' ARGS into an ACP plan entries vector, or nil."
  (when-let* ((steps (and (hash-table-p args) (romacs-agent--value (gethash "steps" args))))
              ((vectorp steps))
              ((> (length steps) 0)))
    (let ((entries
           (cl-loop for step across steps
                    when (and (hash-table-p step) (stringp (romacs-agent--value (gethash "title" step))))
                    collect (let ((st (romacs-agent--value (gethash "status" step))))
                              (romacs-mcp--object
                               "content" (romacs-agent--value (gethash "title" step))
                               "status" (cond ((equal st "done") "completed")
                                              ((stringp st) st)
                                              (t "pending")))))))
      (when entries (vconcat entries)))))

(defun romacs-agent--agy-tool-has-input-p (update)
  "Whether ACP tool_call/tool_call_update UPDATE carries input arguments."
  (or (hash-table-p (gethash "args" update))
      (not (null (romacs-agent--value (gethash "rawInput" update))))))

(defun romacs-agent--agy-tool-failed-p (status update)
  "Whether ACP tool UPDATE with STATUS failed, including non-zero shell exit."
  (or (member status '("failed" "cancelled" "error"))
      (when (equal status "completed")
        (let* ((raw (romacs-agent--value (gethash "rawOutput" update)))
               (code (and (hash-table-p raw)
                          (or (romacs-agent--value (gethash "exitCode" raw))
                              (romacs-agent--value (gethash "exit_code" raw))))))
          (and (integerp code) (/= code 0))))))

(defun romacs-agent--agy-subagent-start (raw-name id input update shown failed state)
  "Task and state events starting a subagent for RAW-NAME call ID."
  (when (and (equal raw-name "invoke_subagent") (not shown) (not failed))
    (let* ((title (or (and (hash-table-p input) (gethash "description" input)) "subagent"))
           (conv-id (romacs-agent--agy-subagent-conv-id update))
           (entry (list id conv-id title (plist-get state :prompt)))
           (next (append (cl-remove id (plist-get state :subagents) :key #'car :test #'equal)
                         (list entry)))
           (seen (plist-get state :seen-subagents))
           (patch (append (list :subagents next :brain-stamp nil)
                          (when (and conv-id (member conv-id seen))
                            (list :seen-subagents (remove conv-id seen))))))
      (list (list :type 'handshake :state patch)
            (list :type 'task :id id :task id :state 'started :subagent t :background t :title title)))))

(defun romacs-agent--agy-subagent-kill (subagents ids &optional seen retired)
  "Task and state events stopping SUBAGENTS or dropping RETIRED matched by IDS."
  (when (vectorp ids)
    (let* ((targets (append ids nil))
           (stopped nil) (remaining nil)
           (next-retired (cl-remove-if (lambda (e)
                                         (or (member (car e) targets)
                                             (and (nth 1 e) (member (nth 1 e) targets))))
                                       retired)))
      (dolist (entry subagents)
        (if (or (member (car entry) targets) (and (nth 1 entry) (member (nth 1 entry) targets)))
            (push entry stopped)
          (push entry remaining)))
      (cond
       (stopped
        (let* ((stopped (nreverse stopped))
               (next-seen (romacs-agent--agy-keep-seen seen (delq nil (mapcar #'cadr stopped)))))
          (cons (list :type 'handshake
                      :state (list :subagents (nreverse remaining) :seen-subagents next-seen
                                   :retired-subagents next-retired :brain-stamp nil))
                (mapcar (lambda (entry) (list :type 'task :id (car entry) :state 'stopped :subagent t))
                        stopped))))
       ((not (equal next-retired retired))
        (list (list :type 'handshake :state (list :retired-subagents next-retired))))))))

(defun romacs-agent--agy-subagent-send-message (state input)
  "Task and state events after `send_message' with INPUT under STATE.
Updates an active subagent's activity, or revives a previously completed
subagent back into `:subagents'."
  (let* ((subagents (plist-get state :subagents))
         (retired (plist-get state :retired-subagents))
         (recipient (and (hash-table-p input) (romacs-agent--agy-non-blank (gethash "recipient" input))))
         (active (romacs-agent--agy-subagent-entry subagents recipient))
         (old (unless active (romacs-agent--agy-subagent-entry retired recipient))))
    (cond
     (active
      (list (list :type 'handshake :state '(:brain-stamp nil))
            (list :type 'task :id (car active) :state 'progress :subagent t :activity "Message sent")))
     (old
      (let* ((tid (car old)) (cid (nth 1 old)) (title (nth 2 old))
             (entry (list tid cid title (plist-get state :prompt)))
             (next (append subagents (list entry)))
             (seen (remove cid (plist-get state :seen-subagents))))
        (list (list :type 'handshake :state (list :subagents next :seen-subagents seen :brain-stamp nil))
              (list :type 'task :id tid :task tid :state 'started :subagent t :background t :title title)
              (list :type 'task :id tid :state 'progress :subagent t :activity "Message sent")))))))

(defun romacs-agent--agy-subagent-ended (raw-name id input update shown ended failed state)
  "Task and state events after RAW-NAME call ID ends with ENDED and FAILED."
  (let ((subagents (plist-get state :subagents))
        (seen (plist-get state :seen-subagents)))
    (when ended
      (pcase raw-name
        ("invoke_subagent"
         (when-let* ((shown) (existing (assoc id subagents)))
           (cond
            (failed
             (let ((next-seen (romacs-agent--agy-keep-seen seen (delq nil (list (nth 1 existing))))))
               (list (list :type 'handshake
                           :state (list :subagents (cl-remove id subagents :key #'car :test #'equal)
                                        :seen-subagents next-seen :brain-stamp nil))
                     (list :type 'task :id id :state 'failed :subagent t))))
            ((when-let* ((conv-id (romacs-agent--agy-subagent-conv-id update))
                         ((not (equal conv-id (nth 1 existing)))))
               (let ((next (mapcar (lambda (e)
                                     (if (equal (car e) id)
                                         (list id conv-id (nth 2 e) (nth 3 e))
                                       e))
                                   subagents)))
                 (list (list :type 'handshake
                             :state (list :subagents next :seen-subagents (remove conv-id seen) :brain-stamp nil)))))))))
        ("send_message" (unless failed (romacs-agent--agy-subagent-send-message state input)))
        ("manage_subagents"
         (when (and (not failed) (hash-table-p input))
           (pcase (gethash "action" input)
             ("kill_all"
              (append (romacs-agent--agy-end-subagents state 'stopped)
                      (when (plist-get state :retired-subagents)
                        (list (list :type 'handshake :state '(:retired-subagents nil))))))
             ("kill" (romacs-agent--agy-subagent-kill
                      subagents (gethash "conversation_ids" input) seen
                      (plist-get state :retired-subagents))))))))))

(defun romacs-agent--agy-pending-tools-next (pending id raw-name input ended)
  "Update PENDING tool alist for ID with RAW-NAME and INPUT when ENDED."
  (let ((rest (cl-remove id pending :key #'car :test #'equal)))
    (if (and (not ended)
             (member raw-name '("invoke_subagent" "send_message" "manage_subagents" "update_steps")))
        (cons (cons id (cons raw-name input)) rest)
      rest)))

(defun romacs-agent--agy-tool-patch (state id raw-name input shown ended)
  "Build handshake state patch for tool ID under STATE."
  (let* ((pending (plist-get state :pending-tools))
         (next-pending (romacs-agent--agy-pending-tools-next pending id raw-name input ended)))
    (append (when (and (not shown) (plist-get state :limit-notice)) '(:limit-notice nil))
            (romacs-agent--agy-tool-bg-patch state id raw-name ended)
            (unless (equal next-pending pending) (list :pending-tools next-pending))
            (when (plist-get state :waiting-bg) '(:waiting-bg nil)))))

(defun romacs-agent--agy-tool-events (context update)
  "Decode ACP `tool_call' or `tool_call_update' UPDATE with CONTEXT."
  (let* ((id (gethash "toolCallId" update))
         (state (plist-get context :state))
         (saved (and (stringp id) (assoc id (plist-get state :pending-tools))))
         (raw-field (or (romacs-agent--value (gethash "name" update))
                        (romacs-agent--value (gethash "title" update))))
         (raw-name (if raw-field (romacs-agent--agy-tool-name raw-field) (or (cadr saved) "tool")))
         (status (romacs-agent--value (gethash "status" update)))
         (shown (plist-get context :shown))
         (ended (member status '("completed" "failed" "cancelled" "error")))
         (failed (romacs-agent--agy-tool-failed-p status update))
         (has-input (romacs-agent--agy-tool-has-input-p update)))
    (when (stringp id)
      (pcase-let* ((`(,name ,parsed-input)
                    (romacs-agent--agy-tool update (plist-get state :subagents)
                                            (plist-get state :retired-subagents) raw-name))
                   (input (if (and (not has-input) saved) (cddr saved) parsed-input))
                   (patch (romacs-agent--agy-tool-patch state id raw-name input shown ended))
                   (plan-entries (and (equal raw-name "update_steps") (not failed)
                                      (or (not shown) has-input)
                                      (romacs-agent--agy-update-steps-entries input))))
        (append
         (when patch (list (list :type 'handshake :state patch)))
         (unless shown (romacs-agent--agy-close-message state (plist-get context :reply)))
         (unless shown
           (let ((sub (and (equal raw-name "invoke_subagent") (romacs-agent--agy-subagent-tool name input))))
             (list (append (list :type 'tool :state 'started :id id :name name :input input)
                           (when sub (list :subagent sub))))))
         (when (and plan-entries (plist-get context :marks))
           (list (list :type 'status :text (romacs-agent--agy-plan-status plan-entries (plist-get context :marks)))))
         (romacs-agent--agy-subagent-start raw-name id input update shown failed state)
         (when ended
           (list (append (list :type 'tool :state (if failed 'failed 'completed) :id id
                               :output (romacs-agent--agy-output update))
                         (when (or has-input (not shown)) (list :input input)))))
         (romacs-agent--agy-subagent-ended raw-name id input update shown ended failed state))))))

(defun romacs-agent--agy-message-chunk (context state update)
  "Decode an `agent_message_chunk' UPDATE.  The turn's reply is its last
message with words, as Codex's: `:reply-msg', else an open message (live load)."
  (let ((text (romacs-agent--agy-content-text (gethash "content" update))))
    (unless (string-empty-p text)
      (let* ((open (plist-get state :msg-open))
             (part (if open (or (plist-get state :msg-part) 0) (1+ (or (plist-get state :msg-part) 0))))
             (msg-id (or open (format "%s:%d" (or (plist-get state :prompt) "m") part)))
             (own (if (plist-get state :reply-msg) (equal msg-id (plist-get state :reply-msg)) open))
             (words (not (string-blank-p text)))
             (reply (cond (own (concat (plist-get context :reply) text)) (words text) (t (plist-get context :reply))))
             (notice (romacs-agent--agy-quota-notice text))
             (patch (append (unless open (list :msg-open msg-id :msg-part part))
                            (when (and words (not (equal msg-id (plist-get state :reply-msg)))) (list :reply-msg msg-id))
                            (romacs-agent--agy-promote-bg-tools state)
                            (when (plist-get state :waiting-bg) '(:waiting-bg nil))
                            (cond (notice (list :limit-notice notice))
                                  ((and (plist-get state :limit-notice) words) (list :limit-notice nil))))))
        (append (when patch (list (list :type 'handshake :state patch)))
                (list (list :type 'record-state :state (list :reply reply :streamed msg-id))
                      (list :type 'delta :text text :message msg-id)))))))

(defun romacs-agent--agy-usage-update (context state update)
  "Decode a `usage_update' UPDATE with CONTEXT under driver STATE."
  (let* ((used (romacs-agent--value (gethash "used" update)))
         (size (romacs-agent--value (gethash "size" update)))
         (promo (romacs-agent--agy-promote-bg-tools state))
         (open (plist-get state :msg-open))
         (no-tools (null (if promo (plist-get promo :open-tools) (plist-get state :open-tools))))
         (has-bg (or (plist-get state :subagents) (if promo (plist-get promo :bg-tools) (plist-get state :bg-tools))))
         (steers (plist-get state :deferred-steers))
         (waiting (and open no-tools (null steers) has-bg (not (plist-get state :waiting-bg))))
         (detached (and open no-tools (null (plist-get state :prompt))))
         (patch (append promo
                        (when (and (numberp size) (not (eql size (plist-get state :window)))) (list :window size))
                        (when waiting (list :waiting-bg t))
                        (when steers (list :deferred-steers nil)))))
    (append (when (or waiting detached steers) (romacs-agent--agy-close-message state (plist-get context :reply)))
            (when (numberp used) (list (list :type 'usage :context-used used)))
            (when patch (list (list :type 'handshake :state patch)))
            (when steers (cons (list :type 'record-state :state (list :reply nil)) steers)))))

(defun romacs-agent--agy-settle-subagents (state scan)
  "Return (EVENTS . NEXT-STATE) for brain SCAN against driver STATE."
  (let ((subagents (plist-get state :subagents)))
    (if (or (null scan) (null subagents))
        (cons nil state)
      (let* ((settled (plist-get scan :settled))
             (matched-ids (plist-get scan :matched-ids))
             (stamp (plist-get scan :brain-stamp))
             (done nil) (remaining nil) (changed nil))
        (dolist (entry subagents)
          (let ((cid (or (nth 1 entry) (cdr (assoc (car entry) matched-ids)))))
            (unless (equal cid (nth 1 entry)) (setq changed t))
            (if (assoc (car entry) settled)
                (push (list (car entry) cid (nth 2 entry) (nth 3 entry)) done)
              (push (list (car entry) cid (nth 2 entry) (nth 3 entry)) remaining))))
        (let* ((done (nreverse done))
               (remaining (nreverse remaining))
               (clear-bg (and (null remaining) (null (plist-get state :bg-tools)) (plist-get state :waiting-bg)))
               (seen (romacs-agent--agy-keep-seen
                      (plist-get state :seen-subagents) (delq nil (mapcar #'cadr done))))
               (done-completed (cl-remove-if-not (lambda (e) (eq (cdr (assoc (car e) settled)) 'completed)) done))
               (retired (if done-completed
                            (romacs-agent--agy-keep-retired (plist-get state :retired-subagents) done-completed)
                          (plist-get state :retired-subagents)))
               (patch (append (when (or done changed) (list :subagents remaining))
                              (when done (list :seen-subagents seen))
                              (when done-completed (list :retired-subagents retired))
                              (when clear-bg '(:waiting-bg nil))
                              (list :brain-stamp (and remaining stamp))))
               (next (copy-sequence state)))
          (cl-loop for (k v) on patch by #'cddr do (setq next (plist-put next k v)))
          (cons (cons (list :type 'handshake :state patch)
                      (mapcar (lambda (entry) (list :type 'task :id (car entry) :state (cdr (assoc (car entry) settled)) :subagent t))
                              done))
                next))))))

(defun romacs-agent--agy-config-update (state update)
  "Decode a `config_option_update' UPDATE under driver STATE."
  (let* ((models (romacs-agent--agy-models update))
         (mode-opt (romacs-agent--agy-config-option (romacs-agent--value (gethash "configOptions" update)) "mode"))
         (raw-mode (and (hash-table-p mode-opt) (romacs-agent--value (gethash "currentValue" mode-opt))))
         (mode (and raw-mode (romacs-agent--agy-effective-mode raw-mode (plist-get state :bypass)))))
    (append (when models (list (list :type 'model-inventory :models models)))
            (when mode (list (list :type 'mode :permission-mode mode))))))

(defun romacs-agent--agy-session-update (context update)
  "Decode ACP `session/update' payload UPDATE with CONTEXT."
  (let* ((kind (gethash "sessionUpdate" update))
         (settled-res (romacs-agent--agy-settle-subagents
                       (plist-get context :state) (plist-get context :brain-scan)))
         (settled-events (car settled-res))
         (state (cdr settled-res))
         (ctx (if settled-events (plist-put (copy-sequence context) :state state) context))
         (body
          (pcase kind
            ("agent_message_chunk" (romacs-agent--agy-message-chunk ctx state update))
            ("agent_thought_chunk"
             (let ((text (romacs-agent--agy-content-text (gethash "content" update))))
               (unless (string-empty-p text)
                 (let ((patch (append (romacs-agent--agy-promote-bg-tools state)
                                      (when (plist-get state :waiting-bg) '(:waiting-bg nil)))))
                   (append (when patch (list (list :type 'handshake :state patch))) (list (list :type 'thinking :text text)))))))
            ((or "tool_call" "tool_call_update") (romacs-agent--agy-tool-events ctx update))
            ("usage_update" (romacs-agent--agy-usage-update ctx state update))
            ("current_mode_update"
             (when-let* ((mode (romacs-agent--value (gethash "currentModeId" update))))
               (list (list :type 'mode :permission-mode (romacs-agent--agy-effective-mode mode (plist-get state :bypass))))))
            ("config_option_update" (romacs-agent--agy-config-update state update))
            ("plan"
             (when-let* ((entries (romacs-agent--value (gethash "entries" update))) ((vectorp entries)))
               (list (list :type 'status :text (romacs-agent--agy-plan-status entries (plist-get ctx :marks))))))
            ("session_info_update"
             (when-let* ((title (romacs-agent--agy-non-blank (romacs-agent--value (gethash "title" update)))))
               (list (list :type 'title :title title))))
            ((or "available_commands_update" "user_message_chunk") nil)
            (_ (list (list :type 'unknown :raw update :method kind))))))
    (append settled-events body)))

(defun romacs-agent--agy-decode-output (line context)
  "Decode JSON-RPC output LINE from `agy acp' with CONTEXT."
  (let ((method (gethash "method" line))
        (id (gethash "id" line))
        (params (gethash "params" line))
        (state (plist-get context :state)))
    (cond
     ((and method id) (romacs-agent--agy-asked state id method params))
     ((equal method "session/update")
      (when-let* ((update (and (hash-table-p params) (gethash "update" params)))
                  ((hash-table-p update)))
        (romacs-agent--agy-session-update context update)))
     (method (list (list :type 'unknown :raw params :method method)))
     (t (romacs-agent--agy-answer context id line)))))

(defun romacs-agent--agy-update-context (session state update)
  "Read decode context for ACP `session/update' payload UPDATE."
  (let* ((kind (and (hash-table-p update) (gethash "sessionUpdate" update)))
         (live (romacs-agent--live-p session))
         (tool-kind (member kind '("tool_call" "tool_call_update")))
         (tid (and tool-kind (gethash "toolCallId" update)))
         (shown (and (stringp tid) (gethash tid (romacs-agent-tools session))))
         (raw-field (and tool-kind (or (romacs-agent--value (gethash "name" update))
                                       (romacs-agent--value (gethash "title" update)))))
         (raw-name (and tool-kind
                        (if raw-field (romacs-agent--agy-tool-name raw-field)
                          (cadr (and (stringp tid) (assoc tid (plist-get state :pending-tools))))))))
    (append (list :state state :reply (romacs-agent-reply session))
            (when tool-kind (list :shown shown))
            (when (or (equal kind "plan") (equal raw-name "update_steps"))
              (list :marks (romacs-agent--agy-plan-marks)))
            (when (and live (plist-get state :subagents) (equal kind "usage_update"))
              (when-let* ((scan (romacs-agent--agy-settled-subagents session state)))
                (list :brain-scan scan))))))

(defun romacs-agent--agy-answer-context (session state id line)
  "Read decode context for Antigravity JSON-RPC response LINE with ID."
  (let* ((rpc-method (romacs-agent-driver-rpc-method id))
         (result (romacs-agent--value (gethash "result" line)))
         (stop (and (hash-table-p result) (romacs-agent--value (gethash "stopReason" result))))
         (sid (or (and (hash-table-p result) (romacs-agent--value (gethash "sessionId" result)))
                  (romacs-agent-harness-session session)))
         (live (romacs-agent--live-p session))
         (session-resp (and live (null (plist-get state :subagents))
                            (hash-table-p result)
                            (member rpc-method '("session/new" "session/resume"))))
         (prompt-resp (and live (equal rpc-method "session/prompt")))
         (step-idx (plist-get state :step-idx)))
    (append (list :state state
                  :harness-session (romacs-agent-harness-session session)
                  :options (romacs-agent-options session)
                  :bypass (romacs-agent--agy-bypass-p session)
                  :reply (romacs-agent-reply session)
                  :interrupted (romacs-agent-interrupted session))
            (when session-resp (list :snapshot-seen t))
            (when (or session-resp (and prompt-resp (plist-get state :subagents)))
              (when-let* ((ids (romacs-agent--agy-existing-subagent-ids session sid)))
                (list :existing-subagent-ids ids)))
            (when (and session-resp (equal rpc-method "session/resume")
                       (not (romacs-agent-interrupted session)))
              (when-let* ((resumable (romacs-agent--agy-resumable-subagents session sid)))
                (list :resumable-subagents resumable)))
            (when (and prompt-resp (integerp step-idx) (member stop '("end_turn" "refusal")))
              (when-let* ((err-step (romacs-agent--agy-error-step-after session step-idx sid)))
                (list :error-step err-step))))))

(defun romacs-agent--agy-decode-context (session direction line)
  "Read the values needed to decode Antigravity LINE in DIRECTION."
  (let ((state (romacs-agent-driver-state session))
        (method (gethash "method" line))
        (id (gethash "id" line)))
    (cond
     ((eq direction 'in)
      (let* ((live (romacs-agent--live-p session))
             (new-turn (and live (equal method "session/prompt") (null (plist-get state :prompt))))
             (fresh-prompt (and new-turn (null (plist-get state :subagents)))))
        (append (list :state state
                      :request (unless method
                                 (gethash (romacs-agent-driver-approval-id (plist-get state :run) id)
                                          (romacs-agent-approvals session))))
                (when new-turn
                  (let ((saved (assoc id (plist-get state :step-baselines))))
                    (list :step-idx (if saved (cdr saved) (romacs-agent--agy-last-step-index session)))))
                (when fresh-prompt (list :snapshot-seen t))
                (when fresh-prompt
                  (when-let* ((ids (romacs-agent--agy-existing-subagent-ids session)))
                    (list :existing-subagent-ids ids))))))
     ((and method id) (list :state state))
     ((not method) (romacs-agent--agy-answer-context session state id line))
     ((equal method "session/update")
      (let ((params (gethash "params" line)))
        (romacs-agent--agy-update-context
         session state (and (hash-table-p params) (gethash "update" params)))))
     (t (list :state state)))))

(defun romacs-agent--agy-decode (direction line context)
  "Decode Antigravity LINE in DIRECTION using CONTEXT."
  (if (eq direction 'in)
      (romacs-agent--agy-decode-input line context)
    (romacs-agent--agy-decode-output line context)))

(romacs-agent-define-harness 'agy
  :display "Antigravity" :icon 'agy
  :config-variable "GEMINI_HOME" :config-default "~/.gemini"
  :program-option 'romacs-agent-agy-program :arguments-option 'romacs-agent-agy-arguments
  :mode-kind #'romacs-agent--agy-mode-kind
  :modes romacs-agent--agy-modes
  :set-mode #'romacs-agent--agy-set-mode
  ;; What Antigravity sets for the commands it runs (a parent session's).
  :scrub '("ANTIGRAVITY_AGENT" "ANTIGRAVITY_AGENTAPI_EXE" "ANTIGRAVITY_APP_DATA_DIR"
           "ANTIGRAVITY_CONVERSATION_ID" "ANTIGRAVITY_CSRF_TOKEN" "ANTIGRAVITY_LS_ADDRESS"
           "ANTIGRAVITY_LS_VERSION" "ANTIGRAVITY_PROJECT_ID" "ANTIGRAVITY_SOURCE_METADATA"
           "ANTIGRAVITY_TRAJECTORY_ID")
  :lifetime 'persistent
  ;; A renewed conversation is a new ACP session, named once Antigravity starts it.
  :renew #'ignore
  :manual-renew-only t
  :select #'romacs-agent--agy-select
  :plan #'romacs-agent--agy-plan
  :models-probe #'romacs-agent--agy-models-probe
  :usage #'romacs-agent--agy-usage
  :credentials-stamp #'romacs-agent--agy-credentials-stamp
  :conversation-files #'romacs-agent--agy-conversation-files
  :argv #'romacs-agent--agy-argv
  :next #'romacs-agent--agy-next
  :input #'romacs-agent--agy-input
  :steerable #'romacs-agent--agy-steerable-p
  :steer-deferred t
  :background-waiting #'romacs-agent--agy-background-waiting-p
  :clear-background-waiting #'romacs-agent--agy-clear-background-waiting
  :interrupt #'romacs-agent--agy-interrupt
  :respond #'romacs-agent--agy-respond
  :request-event #'romacs-agent--agy-request-event
  :decode #'romacs-agent--agy-decode
  :decode-context #'romacs-agent--agy-decode-context
  :subagent-tool #'romacs-agent--agy-subagent-tool
  :native-id-p #'romacs-agent--uuid-p)

(defun romacs-agent--agy-caught-up (session)
  "Snapshot existing AGY subagent ids and resumable entries after replay."
  (when (and (eq (romacs-agent-harness session) 'agy)
             (romacs-agent--live-p session)
             (romacs-agent-harness-session session))
    (let ((state (romacs-agent-driver-state session)))
      (when (and (null (plist-get state :subagents))
                 (or (null (plist-get state :prompt))
                     (not (plist-get state :seen-seeded))))
        (let* ((seen (plist-get state :seen-subagents))
               (next-seen (romacs-agent--agy-keep-seen
                           seen (romacs-agent--agy-existing-subagent-ids session)))
               (retired (plist-get state :retired-subagents))
               (next-retired (if retired retired
                               (romacs-agent--agy-merge-retired
                                nil nil (romacs-agent--agy-resumable-subagents session))))
               (next (plist-put (copy-sequence state) :seen-seeded t)))
          (unless (equal next-seen seen)
            (setq next (plist-put next :seen-subagents next-seen)))
          (unless (equal next-retired retired)
            (setq next (plist-put next :retired-subagents next-retired)))
          (setf (romacs-agent-driver-state session) next))))))

(add-hook 'romacs-agent-caught-up-functions #'romacs-agent--agy-caught-up)

(provide 'romacs-agent-agy)
;;; romacs-agent-agy.el ends here

;;; romacs-agent-tools.el --- What agent sessions call in Romacs -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; MCP tools for agent sessions (romacs-agent.el), on the native endpoint
;; (romacs-mcp.el).  They do what they are asked: Romacs has no permission
;; layer of its own (the harness's is the user's).  What keeps the user's
;; data safe is engineering: an edit is one undo group, the first change a
;; session makes to a file keeps that file's earlier content (its pre-image,
;; under the session's directory), and nothing is saved unless asked.
;;
;; Every call a session makes is recorded in its directory's call log
;; before it runs and again when it ends (a deferred call when its answer
;; is ready), so after a server restart the harness can ask
;; `romacs_call_outcome' whether a call whose reply was lost ran: `not
;; executed', `unknown' (it was running, or is too old to be known) or
;; `done' with the result.  A call is never run again on its own.

;;; Code:
(require 'cl-lib)
(require 'romacs-mcp)
(require 'romacs-mcp-editor)
(require 'romacs-mcp-session)
(require 'romacs-mcp-dev)
(require 'romacs-agent)
(require 'romacs-agent-summary)
(require 'romacs-agent-attachments)
(require 'romacs-agent-limits)
(require 'romacs-agent-wake)
(require 'romacs-agent-reap)
(require 'romacs-agent-delegate)

(defcustom romacs-agent-eval-budget 0
  "Milliseconds an agent's `romacs_eval' may run before it is quit, as
by C-g, at its next safepoint.  0 means no budget."
  :type 'integer :group 'romacs-agent)

;; A session's calls are a log, calls.jsonl in its directory: one line per
;; state a call reaches, appended (no rewrite per call).  A new server
;; reads it once; past `romacs-agent-tools--kept' calls it keeps the newest
;; and remembers that older ones were forgotten, so a call it no longer
;; knows answers `unknown', never `not executed'.

(defconst romacs-agent-tools--kept 1024
  "Calls a new server keeps from a session's log.")

(defvar romacs-agent-tools--calls (make-hash-table :test #'equal)
  "Session id to its calls: a table from a call's key to its record, and
`:forgotten' t when older calls were dropped.")

(defvar romacs-agent-tools--generation 0
  "The last evaluation's deadline generation.")

;;; Call records

(defun romacs-agent-tools--dir (session-id)
  (expand-file-name session-id (romacs-agent--state-root)))

(defun romacs-agent-tools--log-file (session-id)
  (expand-file-name "calls.jsonl" (romacs-agent-tools--dir session-id)))

(defun romacs-agent-tools--load (session-id)
  "SESSION-ID's calls as its log left them, compacted when long."
  (let ((table (make-hash-table :test #'equal)) (order nil)
        (file (romacs-agent-tools--log-file session-id)))
    (when (file-readable-p file)
      (with-temp-buffer
        (let ((coding-system-for-read 'utf-8)) (insert-file-contents file))
        (goto-char (point-min))
        (while (not (eobp))
          (when-let* ((line (ignore-errors (json-parse-string (buffer-substring (point) (line-end-position))
                                                              :object-type 'hash-table)))
                      (key (gethash "key" line)))
            (if (equal key "forgotten")
                (puthash :forgotten t table)
              (unless (gethash key table) (push key order))
              (puthash key line table)))
          (forward-line 1)))
      (when (> (length order) romacs-agent-tools--kept)
        (dolist (key (nthcdr romacs-agent-tools--kept order)) (remhash key table))
        (puthash :forgotten t table)
        ;; A private file renamed over the log: an interrupted compaction
        ;; leaves the log as it was.
        (let ((coding-system-for-write 'utf-8-unix))
          (romacs-mcp-write-private
           file (lambda ()
                  (insert (romacs-agent--json (romacs-mcp--object "key" "forgotten")) "\n")
                  (dolist (key (reverse (seq-take order romacs-agent-tools--kept)))
                    (insert (romacs-agent--json (gethash key table)) "\n")))))))
    table))

(defun romacs-agent-tools--table (session-id)
  (or (gethash session-id romacs-agent-tools--calls)
      (puthash session-id (romacs-agent-tools--load session-id) romacs-agent-tools--calls)))

(defun romacs-agent-tools--note (session-id key record)
  "Record RECORD for call KEY of SESSION-ID: in memory, and one line
appended to its log.  Past twice `romacs-agent-tools--kept' calls in
memory, its table is let go: the next call reads the log back, its
newest kept and the log compacted (`romacs-agent-tools--load'), so a
long run holds and appends a bounded number."
  (puthash "key" key record)
  (let ((table (romacs-agent-tools--table session-id)))
    (puthash key record table)
    (let ((dir (romacs-agent-tools--dir session-id)))
      (when (file-directory-p dir)
        (let ((coding-system-for-write 'utf-8-unix) (file (romacs-agent-tools--log-file session-id)))
          (write-region (concat (json-serialize record :false-object :false :null-object :null) "\n")
                        nil file t 'silent)
          (set-file-modes file #o600))
        ;; Written: the log has every record the table had.
        (when (> (hash-table-count table) (* 2 romacs-agent-tools--kept))
          (remhash session-id romacs-agent-tools--calls))))))

(defun romacs-agent-tools--key (peer id)
  "A call's key: the relay that sent it (its incarnation) and its request
ID, so a resumed harness reusing ids never reads another's record."
  (concat (or (process-get peer 'romacs-agent-relay) "") ":" (romacs-agent--json id)))

(defun romacs-agent-tools--text (value)
  "VALUE as the log keeps it: Unicode text (a raw byte U+FFFD), cut short."
  (romacs-mcp--unicode (truncate-string-to-width (if (stringp value) value (format "%S" value)) 1024)))

(defun romacs-agent-tools--finish (session key name start value failed)
  (romacs-agent-tools--note session key (romacs-mcp--object
                                         "state" "done" "tool" name "ms" (round (* 1000 (- (float-time) start)))
                                         "failed" (if failed t :false)
                                         "result" (romacs-agent-tools--text value))))

(defun romacs-agent-tools--call (peer id name run)
  "Run the tool call RUN for PEER, recorded when PEER is a session's
relay: `running' on disk first, then `done' with its result.  A deferred
call stays running until its answer is ready."
  (let ((session (and (processp peer) (process-get peer 'romacs-agent-session))))
    (if (not (and session id))
        (funcall run)
      (let ((key (romacs-agent-tools--key peer id)) (start (float-time)) (done nil))
        (romacs-agent-tools--note session key (romacs-mcp--object "state" "running" "tool" name "at" start))
        (unwind-protect
            (let ((value (funcall run)))
              (setq done t)
              (if (eq (car-safe value) 'romacs-mcp--deferred)
                  (let ((poll (nth 1 value)))
                    (romacs-mcp-defer
                     (lambda ()
                       (let ((ok nil))
                         (unwind-protect
                             (let ((answer (funcall poll)))
                               (setq ok t)
                               (when answer (romacs-agent-tools--finish session key name start (car answer) nil))
                               answer)
                           (unless ok (romacs-agent-tools--finish session key name start "signalled an error" t)))))
                     (nth 2 value) (nth 3 value)))
                (romacs-agent-tools--finish session key name start value nil)
                value))
          (unless done (romacs-agent-tools--finish session key name start "signalled an error" t)))))))

(setq romacs-mcp-call-function #'romacs-agent-tools--call)

(defun romacs-agent-tools--outcome (arguments)
  (let* ((peer (plist-get romacs-mcp--active :peer))
         (session (process-get peer 'romacs-agent-session))
         (table (and session (romacs-agent-tools--table session)))
         (record (and table (gethash (romacs-agent-tools--key peer (gethash "id" arguments)) table))))
    (cond ((not session) (romacs-mcp--object "outcome" "unknown" "reason" "not an agent session"))
          ((and (not record) (gethash :forgotten table))
           (romacs-mcp--object "outcome" "unknown" "reason" "older calls are no longer recorded"))
          ((not record) (romacs-mcp--object "outcome" "not executed"))
          ((equal (gethash "state" record) "running")
           (romacs-mcp--object "outcome" "unknown" "reason" "it was running when Romacs stopped"))
          (t (romacs-mcp--object "outcome" "done" "failed" (gethash "failed" record :false)
                                 "result" (gethash "result" record))))))

;;; Editing

(defun romacs-agent-tools--session-dir ()
  (when-let* ((session (process-get (plist-get romacs-mcp--active :peer) 'romacs-agent-session)))
    (romacs-agent-tools--dir session)))

(defun romacs-agent-tools--pre-image (buffer)
  "Keep BUFFER's content as it was before this session first changed it."
  (when-let* ((dir (romacs-agent-tools--session-dir))
              (name (or (buffer-file-name buffer) (buffer-name buffer)))
              (file (expand-file-name (concat (secure-hash 'sha1 name) ".pre") (expand-file-name "pre-images" dir))))
    (unless (file-exists-p file)
      (make-directory (file-name-directory file) t)
      (with-current-buffer buffer
        (save-restriction
          (widen)
          (let ((coding-system-for-write 'utf-8-unix))
            (write-region (point-min) (point-max) file nil 'silent))))
      (set-file-modes file #o600)
      (with-temp-file (concat file ".name") (insert name)))))

(defun romacs-agent-tools--live-buffer (name)
  (or (get-buffer name) (user-error "No buffer named %s" name)))

(defun romacs-agent-tools--buffer-edit (arguments)
  "Apply every edit, last first, as one undo group, or none."
  (romacs-mcp--instance arguments)
  (let* ((buffer (romacs-agent-tools--live-buffer (gethash "name" arguments)))
         (tick (gethash "expectedTick" arguments))
         (edits (append (gethash "edits" arguments) nil)))
    (with-current-buffer buffer
      (when (and (integerp tick) (/= tick (buffer-modified-tick)))
        (user-error "Buffer changed (tick %d, expected %d): read it again" (buffer-modified-tick) tick))
      (when buffer-read-only (user-error "Buffer %s is read-only" (buffer-name)))
      (let ((sorted (sort (mapcar (lambda (edit)
                                    (let ((start (gethash "start" edit)) (end (gethash "end" edit))
                                          (text (gethash "text" edit)))
                                      (unless (and (integerp start) (integerp end) (stringp text)
                                                   (<= (point-min) start end (point-max)))
                                        (user-error "Bad edit: start and end in %d..%d, and text" (point-min) (point-max)))
                                      (list start end text)))
                                  edits)
                          (lambda (a b) (> (car a) (car b))))))
        (cl-loop for (a b) on sorted while b
                 when (> (cadr b) (car a)) do (user-error "Edits overlap"))
        (romacs-agent-tools--pre-image buffer)
        (undo-boundary)
        ;; All or none: a failing edit (read-only text) undoes the others.
        (atomic-change-group
          (save-excursion
            (dolist (edit sorted)
              (goto-char (car edit))
              (delete-region (car edit) (cadr edit))
              (insert (nth 2 edit)))))
        (undo-boundary)
        (romacs-mcp--object "name" (buffer-name) "tick" (buffer-modified-tick) "size" (buffer-size))))))

(defun romacs-agent-tools--visit (arguments)
  (let* ((path (expand-file-name (gethash "path" arguments)))
         (buffer (find-file-noselect path))
         (line (gethash "line" arguments)))
    (with-current-buffer buffer
      (when (integerp line) (goto-char (point-min)) (forward-line (1- line)))
      (romacs-mcp--object "name" (buffer-name) "tick" (buffer-modified-tick) "modified" (if (buffer-modified-p) t :false)))))

(defun romacs-agent-tools--file-write (arguments)
  "Replace a file's buffer text; save only when asked."
  (romacs-mcp--instance arguments)
  (let* ((path (expand-file-name (gethash "path" arguments)))
         (buffer (find-file-noselect path)))
    (with-current-buffer buffer
      (when buffer-read-only (user-error "Buffer %s is read-only" (buffer-name)))
      (romacs-agent-tools--pre-image buffer)
      (undo-boundary)
      (atomic-change-group
        (save-restriction
          (widen)
          (erase-buffer)
          (insert (gethash "text" arguments))))
      (undo-boundary)
      (when (eq (gethash "save" arguments) t) (save-buffer))
      (romacs-mcp--object "name" (buffer-name) "tick" (buffer-modified-tick)
                          "saved" (if (buffer-modified-p) :false t)))))

;;; Evaluation

(defun romacs-agent-tools--bounded (arguments run)
  "Call RUN within ARGUMENTS' budget: quit, as by C-g, when it runs out."
  (let ((budget (let ((b (gethash "budgetMs" arguments))) (if (integerp b) b romacs-agent-eval-budget)))
        (generation (cl-incf romacs-agent-tools--generation)))
    (when (> budget 0) (romacs--call-deadline generation budget))
    (unwind-protect (funcall run)
      (romacs--call-deadline nil))))

(defun romacs-agent-tools--eval (arguments)
  "`romacs_eval' with a budget."
  (romacs-mcp--instance arguments)
  (romacs-agent-tools--bounded
   arguments
   ;; A command the agent's code starts gets no editor launch variable
   ;; either (`romacs-agent--editor-variable-p').
   (lambda ()
     (let ((process-environment (romacs-agent--harness-environment)))
       (romacs-mcp-eval-string (gethash "code" arguments))))))

(defun romacs-agent-tools--effort-option (instance)
  "The name INSTANCE's harness's effort goes by in a target's options."
  (or (plist-get (romacs-agent--driver-of (plist-get instance :harness)) :effort-option) "effort"))

(defun romacs-agent-tools--model (instance row)
  "ROW of `romacs-agent--models' as T3 Code lists a model."
  (let ((efforts (plist-get (cdr row) :efforts)))
    (romacs-mcp--object
     "id" (car row) "label" (or (plist-get (cdr row) :label) (car row))
     "options" (if efforts
                   (vector (romacs-mcp--object "id" (romacs-agent-tools--effort-option instance)
                                               "values" (vconcat efforts)
                                               "default" (or (plist-get (cdr row) :default-effort) :null)))
                 []))))

(defun romacs-agent-tools--pools ()
  "Each harness's pool (`romacs-agent-pool'): its accounts in order, each
with its last limit report and the sessions at work on it, and the one
new work draws on now."
  (let ((live (make-hash-table :test #'equal)))
    ;; This editor's loaded sessions, by their summaries.
    (maphash (lambda (id _)
               (when-let* ((summary (romacs-agent-summary id))
                           ((memq (romacs-agent-summary-state summary) '(starting running waiting-approval))))
                 (cl-incf (gethash (romacs-agent-summary-provider summary) live 0))))
             romacs-agent--sessions)
    (cl-loop for (harness) in romacs-agent--drivers
             for pool = (romacs-agent-pool harness)
             when pool
             collect (romacs-mcp--object
                      "harness" (symbol-name harness)
                      "next" (plist-get (romacs-agent-pool-pick harness) :name)
                      "accounts"
                      (vconcat (mapcar (lambda (i)
                                         (let ((room (romacs-agent-room-of (plist-get i :name))))
                                           (romacs-mcp--object
                                            "providerInstanceId" (plist-get i :name)
                                            "room" (if (romacs-agent-room (plist-get i :name)) t :false)
                                            "status" (if room (symbol-name (plist-get room :status)) :null)
                                            "reason" (or (plist-get room :reason) :null)
                                            "used" (or (plist-get room :used) :null)
                                            "resets" (or (plist-get room :resets) :null)
                                            "window" (or (plist-get room :window) :null)
                                            "live" (gethash (plist-get i :name) live 0))))
                                       pool))))))

(defun romacs-agent-tools--capabilities (arguments)
  "Each provider instance (`romacs-agent-instances'): its harness,
directory, program, models, whether it is enabled and where it comes
from; and each one Romacs cannot run, with why.  The models are those
known: a harness not asked yet in this run is asked in the background."
  (romacs-mcp--instance arguments)
  (pcase-let ((`(,instances . ,constraints) (romacs-agent-instances t)))
    (romacs-agent--want-models (cl-remove-if-not (lambda (i) (plist-get i :enabled)) instances))
    (romacs-mcp--object
     "default" (or (ignore-errors (romacs-agent--default-provider)) :null)
     "providers"
     (vconcat
      (mapcar (lambda (instance)
                (let ((dir (or (plist-get instance :config-dir)
                               (plist-get (romacs-agent--driver-of (plist-get instance :harness)) :config-default))))
                  (romacs-mcp--object
                   "providerInstanceId" (plist-get instance :name) "displayName" (plist-get instance :display)
                   "harness" (symbol-name (plist-get instance :harness))
                   "enabled" (if (plist-get instance :enabled) t :false)
                   "source" (symbol-name (plist-get instance :source))
                   "t3InstanceId" (or (plist-get instance :t3-id) :null)
                   "configDir" (expand-file-name dir) "configDirExists" (if (file-directory-p dir) t :false)
                   "program" (plist-get instance :program)
                   "programFound" (if (executable-find (plist-get instance :program)) t :false)
                   "options" (vector (romacs-agent-tools--effort-option instance))
                   "models" (vconcat (mapcar (lambda (row) (romacs-agent-tools--model instance row))
                                             (romacs-agent--models instance))))))
              instances))
     "pools" (vconcat (romacs-agent-tools--pools))
     "constraints"
     (vconcat (mapcar (lambda (c) (romacs-mcp--object "source" (symbol-name (plist-get c :source))
                                                      "id" (or (plist-get c :id) :null) "reason" (plist-get c :reason)))
                      constraints)))))

;;; Restart requests (the agents-develop-Romacs-live loop)

(defvar warm-restart-last-result)
(declare-function warm-restart-request "warm-restart")
(declare-function romacs-session-reset-target "romacs-live" ())
(declare-function romacs-server--build-label "romacs-server" (true))

(defun romacs-agent-tools--restart-wake-file (session)
  (expand-file-name "restart-wake" (romacs-agent-dir session)))

(defvar romacs-restart-requester)
(declare-function romacs-restart-record "warm-restart" (&optional id))

(defun romacs-agent-tools--restart (arguments)
  "Schedule a supervised restart once this call's reply is out and the
editor is between commands; tell the calling session its verdict."
  (romacs-mcp--instance arguments)
  (require 'warm-restart)
  (let* ((id (romacs-agent-tools--caller))
         (session (and id (romacs-agent-get id)))
         (target (or (gethash "target" arguments)
                     (and (eq (gethash "fresh" arguments) t) (romacs-session-reset-target)))))
    (warm-restart-request
     :target target
     :fresh (and (eq (gethash "fresh" arguments) t)
                 (if (eq (gethash "keepBuffers" arguments) t) 'buffers 'unsaved))
     :delay (gethash "delay" arguments)
     :expiry (gethash "expiry" arguments)
     ;; What the image cannot carry ends, or comes back with its package:
     ;; no process of the user's holds a restart.
     :force t
     ;; Just before the restart: the supervisor's verdict is told this
     ;; session; a build without verdicts (a rollback to an older one)
     ;; tells it from the wake file.
     :before (and session (lambda ()
                            (setq romacs-restart-requester id)
                            (romacs-agent-mark id 'wake t)
                            (write-region "verdict" nil (romacs-agent-tools--restart-wake-file session) nil 'silent)))
     :failed (and session (lambda (why)
                            (setq romacs-restart-requester nil)
                            (ignore-errors (delete-file (romacs-agent-tools--restart-wake-file session)))
                            (romacs-agent-mark id 'wake nil)
                            (romacs-agent-tools--deliver session (format "Romacs restart did not start, this session goes on: %s" why)
                                                         #'ignore))))
    (romacs-mcp--object
     "status" (symbol-name (plist-get warm-restart-last-result :status))
     "target" (or target :null)
     "waitsFor" "this call's reply, then the editor between commands"
     "verdict" "told this session when the new Romacs is judged; romacs_restart_status reads the record")))

(defun romacs-agent-tools--restart-status (arguments)
  "The record of a restart: its plan, its phases with times, its verdict."
  (romacs-mcp--instance arguments)
  (require 'warm-restart)
  (or (romacs-restart-record (gethash "restart" arguments))
      (romacs-mcp--object "state" "none" "restart" (or (gethash "restart" arguments) :null)
                          "message" "No restart record")))

(defun romacs-agent-tools--build-text ()
  "Which build this process runs, for the restarted sessions' message."
  (let ((root (getenv "ROMACS_RUNTIME_ROOT")))
    (format "Romacs restarted into %s"
            (or (and root (fboundp 'romacs-server--build-label)
                     (when-let* ((label (romacs-server--build-label root))) (format "%s (%s)" label root)))
                (and root (format "the build at %s" root))
                (format "the build at %s" invocation-directory)))))

(defun romacs-agent-tools--restart-wakes ()
  "After a restart: tell each session that asked for it, once.  One whose
wake file says `verdict' is told by the restart's supervisor instead
\(`romacs-restart-verdict')."
  (let ((text nil))
    (dolist (session (romacs-agent-sessions))
      (let ((file (romacs-agent-tools--restart-wake-file session)))
        (when (and (file-exists-p file)
                   (not (equal (with-temp-buffer (insert-file-contents file) (buffer-string)) "verdict")))
          (romacs-agent-tools--deliver session (or text (setq text (romacs-agent-tools--build-text)))
                                       (lambda () (ignore-errors (delete-file file))
                                         (romacs-agent-mark (romacs-agent-id session) 'wake nil))
                                       (lambda () (file-exists-p file))))))))

(add-hook 'romacs-agent-restored-hook #'romacs-agent-tools--restart-wakes)
;; A session that asked to be told of a restart is loaded as a restore
;; runs, so it is told: one left a row would never be.
(add-to-list 'romacs-agent-mark-kinds
             (cons 'wake (lambda (dir _manifest) (file-exists-p (expand-file-name "restart-wake" dir)))))

;;; Options

(declare-function romacs-option-describe "romacs-option" (symbol))
(declare-function romacs-option-search "romacs-option" (query &rest keys))
(declare-function romacs-option-set "romacs-option" (symbol value))
(declare-function romacs-option-save "romacs-option" (symbol value))

(defconst romacs-agent-tools--flags '(:risky :safe :local :setter :obsolete :loaded)
  "The keys of an option's record that are true or false.")

(defun romacs-agent-tools--json (value)
  "An option record's VALUE as JSON: a symbol by its name, a list as an array."
  (cond ((null value) :null)
        ((eq value t) t)
        ((symbolp value) (symbol-name value))
        ((listp value) (vconcat (mapcar #'romacs-agent-tools--json value)))
        (t value)))

(defun romacs-agent-tools--object (record)
  "RECORD, a plist of `romacs-option.el', as a JSON object."
  (let ((object (romacs-mcp--object)))
    (cl-loop for (key value) on record by #'cddr
             do (puthash (substring (symbol-name key) 1)
                         (cond ((memq key romacs-agent-tools--flags) (if value t :false))
                               (t (romacs-agent-tools--json value)))
                         object))
    object))

(defun romacs-agent-tools--option-symbol (arguments)
  "The symbol ARGUMENTS name, which must exist: no tool interns a client's name."
  (let ((name (gethash "name" arguments)))
    (or (intern-soft name) (user-error "Unknown option: %s" name))))

(defun romacs-agent-tools--option-value (arguments)
  "The value ARGUMENTS give, Lisp syntax read and never evaluated."
  (let* ((text (gethash "value" arguments))
         (parsed (condition-case failure (read-from-string text)
                   (error (user-error "Value does not read as Lisp: %s"
                                      (error-message-string failure)))))
         (rest (substring text (cdr parsed))))
    (unless (string-match-p "\\`[ \t\n]*\\'" rest)
      (user-error "Text after the value: %s" rest))
    (car parsed)))

(defun romacs-agent-tools--option-describe (arguments)
  (romacs-mcp--instance arguments)
  (require 'romacs-option)
  (romacs-agent-tools--object (romacs-option-describe (romacs-agent-tools--option-symbol arguments))))

(defun romacs-agent-tools--option-search (arguments)
  (romacs-mcp--instance arguments)
  (require 'romacs-option)
  (let* ((name (gethash "group" arguments)) (kind (gethash "kind" arguments))
         (group (and name (intern-soft name)))
         (rows (progn
                 (unless (member kind '(nil "variable" "face")) (user-error "Unknown kind: %s" kind))
                 (when (and name (not (and group (get group 'custom-group))))
                   (user-error "Unknown group: %s" name))
                 (romacs-option-search (gethash "query" arguments)
                                       :group group
                                       :kind (and kind (intern kind))
                                       :docs (eq (gethash "docs" arguments) t)
                                       :limit (gethash "limit" arguments 50)))))
    (romacs-mcp--object
     "scope" "loaded"
     "options" (vconcat (mapcar (lambda (row)
                                  (romacs-mcp--object "name" (symbol-name (car row))
                                                      "kind" (symbol-name (nth 1 row))
                                                      "summary" (or (nth 2 row) :null)))
                                rows)))))

(defun romacs-agent-tools--option-write (write verb arguments)
  "Call WRITE, `romacs-option-set' or `-save', for ARGUMENTS, and say so:
the user sees what an agent changed.  VERB names it."
  (romacs-mcp--instance arguments)
  (require 'romacs-option)
  (let ((outcome (romacs-agent-tools--bounded
                  arguments
                  (lambda () (funcall write (romacs-agent-tools--option-symbol arguments)
                                      (romacs-agent-tools--option-value arguments))))))
    (message "Agent %s %s %s: %s" (or (romacs-agent-tools--caller) "over MCP") verb
             (plist-get outcome :option) (plist-get outcome :value))
    (romacs-agent-tools--object outcome)))

;;; Registration

(romacs-mcp-register-tool
 "romacs_eval"
 "Evaluate Emacs Lisp in the running editor (its buffers, frames and state) and return the last value printed. \
Runs at a wait point of the editor's command loop; C-g or budgetMs (default 0, none) quits it at its next \
safepoint. instance (from romacs_identity) is optional: given, a call that would reach a restarted Romacs is \
refused. Never safe to repeat after an unknown outcome: on `Romacs instance mismatch', call romacs_identity, \
then romacs_call_outcome for your in-flight ids."
 (romacs-mcp--schema '(("instance" . "string") ("code" . "string") ("budgetMs" . "integer")) '("code"))
 #'romacs-agent-tools--eval)

(romacs-mcp-register-tool
 "romacs_buffer_edit"
 "Replace ranges of a buffer's text, atomically and as one undo group. Positions are Emacs positions (1 is the \
first character); edits must not overlap. With expectedTick the edit is refused if the buffer changed since you \
read it (romacs_buffer_read gives the tick). Safe to repeat with expectedTick."
 (romacs-mcp--schema '(("instance" . "string") ("name" . "string") ("expectedTick" . "integer") ("edits" . "array"))
                     '("name" "edits"))
 #'romacs-agent-tools--buffer-edit)

(romacs-mcp-register-tool
 "romacs_file_write"
 "Make a file's buffer text TEXT (visiting it first), as one undo group; save it only when save is true. The \
file's earlier content is kept for this session."
 (romacs-mcp--schema '(("instance" . "string") ("path" . "string") ("text" . "string") ("save" . "boolean"))
                     '("path" "text"))
 #'romacs-agent-tools--file-write)

(romacs-mcp-register-tool
 "romacs_visit"
 "Visit a file in a buffer (not shown), optionally at a line, and return the buffer's name and tick."
 (romacs-mcp--schema '(("path" . "string") ("line" . "integer")) '("path"))
 #'romacs-agent-tools--visit)

(romacs-mcp-register-tool
 "romacs_call_outcome"
 "After a Romacs restart answered a call `outcome unknown': what happened to the call with request id ID: \
`not executed' (safe to repeat), `unknown' (it was running; read the state again before repeating) or `done' \
with its result."
 (romacs-mcp--object "type" "object" "properties"
                     (romacs-mcp--object "id" (romacs-mcp--object))
                     "required" ["id"] "additionalProperties" :false)
 #'romacs-agent-tools--outcome
 (romacs-mcp--object "readOnlyHint" t))

(defun romacs-agent-tools--delegate-description ()
  "romacs_delegate_task's description, naming the instances it accepts now."
  (concat
   "Start a child agent session on TASK, as T3 Code's delegate_task. The child gets only TASK (and ROLE): none of \
your conversation, so write a complete brief: the goal, the files and facts it needs, constraints, and what done \
means. target {provider, model, options {reasoningEffort|effort}}, role, cwd (default the caller's), title. \
provider defaults to your own session's instance \
(claude to claude, codex to codex); name another to run there: "
   (or (ignore-errors
         (mapconcat #'identity (cl-loop for i in (romacs-agent-instances) when (plist-get i :enabled)
                                        collect (plist-get i :name))
                    ", "))
       "see romacs_orchestrator_capabilities")
   " (romacs_orchestrator_capabilities has their models and options). mode async (default) answers at once with \
the taskId and wakes you with the child's result when its turn ends: end your turn then, do not poll. Ends that come \
together or while you work wake you once; an empty result, or one whose paragraphs a child all starts with [quiet] (nothing for you to \
act on: no landing, decision or blocker), wakes no one and stays readable by romacs_task_status. wake: end (default), failure (only a failure wakes you), all (one wake when \
every task you delegated with all has ended), none (read it with romacs_task_status). mode wait answers when it ends, asks for an \
approval, or timeoutMs (default 600000) passes, and the child goes on. The same clientRequestId returns the task it \
started before. isolation \"worktree\" gives the child its own checkout of cwd's repository, on a new branch at your \
HEAD: it commits there, and you merge the branch and remove the worktree (the task's worktree and branch); Romacs \
never removes one. Use it for children that edit files at the same time. resume takes over an existing conversation \
of the provider (a Claude Code session id or a Codex thread id) as your task: cwd is required, the directory it was \
held in; task is sent to it as is, as its next message (empty: none). Taking over one you already own returns its \
task and sends nothing; one another session owns is refused. Answers the task's short record: taskId, status, \
title, provider, model, worktree and branch, next, and resultChars, its last result's length; a wait's carries the \
result it waited for (cut as a wake's), never one you had. romacs_task_status reads a task's whole record and \
result. Talk to a running task with romacs_task_send; romacs_task_list finds your tasks again."))

(romacs-mcp-register-tool
 "romacs_delegate_task"
 #'romacs-agent-tools--delegate-description
 (romacs-mcp--object
  "type" "object"
  "properties" (romacs-mcp--object
                "instance" (romacs-mcp--object "type" "string")
                "task" (romacs-mcp--object "type" "string") "role" (romacs-mcp--object "type" "string")
                "mode" (romacs-mcp--object "type" "string" "enum" ["async" "wait"])
                "wake" (romacs-mcp--object "type" "string" "enum" (vconcat romacs-agent-tools--wake-rules))
                "target" (romacs-mcp--object
                          "type" "object"
                          "properties" (romacs-mcp--object
                                        "provider" (romacs-mcp--object
                                                    "type" "string"
                                                    "description" "An instance (providerInstanceId, or a T3 instance id); default your own session's.")
                                        "model" (romacs-mcp--object "type" "string")
                                        "options" (romacs-mcp--object "type" "object")))
                "cwd" (romacs-mcp--object "type" "string") "title" (romacs-mcp--object "type" "string")
                "isolation" (romacs-mcp--object "type" "string" "enum" ["shared" "worktree"])
                "timeoutMs" (romacs-mcp--object "type" "integer")
                "clientRequestId" (romacs-mcp--object "type" "string")
                "resume" (romacs-mcp--object
                          "type" "string"
                          "description" "A conversation id of the provider's to go on with, in cwd, instead of a new one."))
  "required" ["task"] "additionalProperties" :false)
 #'romacs-agent-tools--delegate)

(romacs-mcp-register-tool
 "romacs_task_status"
 "A delegated task's status (running, waiting, completed, failed, cancelled), provider, model, turns, cost and its \
last result, whole: the tools that act on a task answer only its length (resultChars). What it does now: stateKey (as \
its chat shows it: working, waiting, watching, approval, question, completed, failed, idle...), activity, activeTool \
(its running turn's tool), turnStartedAt, lastActivityAt, watchUnit, contextUsed of contextWindow, and workers: its \
delegated threads (taskId) and its harness's own subagents and commands, each with kind, title, state and stateKey. \
romacs_task_read reads its messages and tool calls."
 (romacs-mcp--schema '(("instance" . "string") ("taskId" . "string")) '("taskId"))
 (lambda (arguments)
   (romacs-mcp--instance arguments)
   (romacs-agent-tools--told (romacs-agent-tools--resolve (gethash "taskId" arguments))
                             (lambda (id) (romacs-agent-tools--task (romacs-agent-summary id)))))
 (romacs-mcp--object "readOnlyHint" t))

(romacs-mcp-register-tool
 "romacs_task_read"
 "Read a task's latest history (taskId, default your own session), as T3 Code's thread_read: task, its record \
(romacs_task_status's, its result's length alone), and items, chronological, each {position, itemId, type, status, \
title, text, textTruncated, nextTextOffset, time}. view messages (default): prompts, messages from other sessions, \
wakes, assistant messages (one still streaming says so); activity adds tool calls (name and argument, status, output), \
turn ends and notices (errors, compactions, renewals). The latest limit items (default 20, at most 100); before \
earlierPosition reads older ones (null: none older), after nextPosition newer ones (after -1 from the start; hasMore: \
newer ones remain). Text past maxCharsPerItem (default 4000, at most 20000) is cut: itemId with textOffset \
nextTextOffset reads on. Read from the harness's own log, a message shows once the harness writes it. Positions count \
from the read's start, the history's own unless historyCut (a long one is read from its end); itemIds name records, so \
they hold as the log grows."
 (romacs-mcp--object
  "type" "object"
  "properties" (romacs-mcp--object
                "instance" (romacs-mcp--object "type" "string") "taskId" (romacs-mcp--object "type" "string")
                "view" (romacs-mcp--object "type" "string" "enum" ["messages" "activity"])
                "limit" (romacs-mcp--object "type" "integer" "description" "Max 100.")
                "before" (romacs-mcp--object "type" "integer")
                "after" (romacs-mcp--object "type" "integer" "description" "-1 reads from the start.")
                "maxCharsPerItem" (romacs-mcp--object "type" "integer" "description" "Max 20000.")
                "itemId" (romacs-mcp--object "type" "string")
                "textOffset" (romacs-mcp--object "type" "integer"))
  "additionalProperties" :false)
 #'romacs-agent-tools--read
 (romacs-mcp--object "readOnlyHint" t))

(romacs-mcp-register-tool
 "romacs_task_send"
 "Delivery: queued until the task's turn ends unless steer is true, which reaches a running task at its next tool \
boundary. Send a message to a task you delegated, or to another task of your own parent (your parent gets a copy with its \
next wake, never woken for it); any other session is refused. It reads it as a <romacs-message> naming you, and \
answers as its last line says: your own task by its turn's reply when that wakes you (wake end or all), else by romacs_task_reply; inReplyTo links this one to a message it answers. An idle task gets \
it at once; one whose harness ended is resumed for it. mode queue (default); replace: in place of your messages still \
waiting for it; interrupt: its turn cut short, then this first. A task's next turn end wakes its parent with its reply \
by its wake rule: end your turn then, do \
not poll. Answers the messageId, its delivery (steered into the running turn, interrupting it, queued behind it, or \
sent as its next turn now: a steer no turn can take is queued or sent) and the task's short record (taskId, status, \
title, provider, model, next, resultChars), never its last result: romacs_task_status reads that."
 (romacs-mcp--object
  "type" "object"
  "properties" (romacs-mcp--object
                "instance" (romacs-mcp--object "type" "string") "taskId" (romacs-mcp--object "type" "string")
                "message" (romacs-mcp--object "type" "string")
                "steer" (romacs-mcp--object "type" "boolean"
                                            "description" "Into the running turn, at its next tool boundary (default false).")
                "mode" (romacs-mcp--object "type" "string" "enum" (vconcat romacs-agent-tools--send-modes))
                "inReplyTo" (romacs-mcp--object "type" "string"
                                                "description" "The id of a message this one answers."))
  "required" ["taskId" "message"] "additionalProperties" :false)
 #'romacs-agent-tools--send)

(romacs-mcp-register-tool
 "romacs_task_reply"
 "Answer a message another session sent you (a <romacs-message>, by its id): routed back to its sender, whatever \
it is to you (parent, child, sibling), linked to the message it answers. When a message's last line says your \
turn's reply answers it, use this only for an interim note to its sender while you work. mode as romacs_task_send's. \
Answers the reply's messageId and the sender's short record, as romacs_task_send's."
 (romacs-mcp--object
  "type" "object"
  "properties" (romacs-mcp--object
                "instance" (romacs-mcp--object "type" "string")
                "messageId" (romacs-mcp--object "type" "string") "text" (romacs-mcp--object "type" "string")
                "steer" (romacs-mcp--object "type" "boolean"
                                            "description" "Into the running turn, at its next tool boundary (default false).")
                "mode" (romacs-mcp--object "type" "string" "enum" (vconcat romacs-agent-tools--send-modes)))
  "required" ["messageId" "text"] "additionalProperties" :false)
 #'romacs-agent-tools--reply)

(romacs-mcp-register-tool
 "romacs_task_list"
 "The tasks you delegated (with all, every session's; with parent, that task's own), most recently active first: \
each task's record with the first 300 characters of its result and resultChars, its whole length, its stateKey, \
activeTool, watchUnit, lastActivityAt, workerCount and activeWorkers. status keeps those whose status or stateKey is \
one given (active: running, waiting or watching); titleContains those whose title has it, in any case. They are kept \
on disk, so a restarted Romacs or a lead that lost its context finds them again. A page at a time: limit rows \
(default 50, at most 200) from offset; total counts them all and nextOffset reads on. Read one whole with \
romacs_task_status, its history with romacs_task_read; talk to one with romacs_task_send."
 (romacs-mcp--object
  "type" "object"
  "properties" (romacs-mcp--object
                "instance" (romacs-mcp--object "type" "string") "all" (romacs-mcp--object "type" "boolean")
                "parent" (romacs-mcp--object "type" "string" "description" "A task id: list the tasks it delegated.")
                "status" (romacs-mcp--object
                          "anyOf" (vector (romacs-mcp--object "type" "string")
                                          (romacs-mcp--object "type" "array" "items" (romacs-mcp--object "type" "string")))
                          "description" "A status or stateKey, or several (none: every task); active for running, waiting or watching.")
                "titleContains" (romacs-mcp--object "type" "string")
                "limit" (romacs-mcp--object "type" "integer") "offset" (romacs-mcp--object "type" "integer"))
  "additionalProperties" :false)
 #'romacs-agent-tools--list
 (romacs-mcp--object "readOnlyHint" t))

(romacs-mcp-register-tool
 "romacs_task_switch"
 "Change a task's model or effort, or go on with it under another provider instance (taskId, default your own \
session), e.g. when its model or instance hits a usage limit. The same session and conversation go on, once its \
running turn ends (your own: end your turn): in place with model or effort alone (provider defaults to its own), \
or moved as is to an instance of the same harness (claude to claude2); on another harness, the same task goes on \
there in a new conversation that starts on a brief of this one. model and effort default to the task's; next is a message \
it is given. A task's record names its usage limit and the instances with room."
 (romacs-mcp--schema '(("instance" . "string") ("taskId" . "string") ("provider" . "string") ("model" . "string")
                       ("effort" . "string") ("next" . "string"))
                     nil)
 #'romacs-agent-tools--switch)

(romacs-mcp-register-tool
 "romacs_task_renew"
 "Go on with a task (taskId, default your own session) in a new conversation of its harness, to free its \
context: the same task, parent, wake rule and worktree; its next message carries a brief of the conversation so \
far (its first request, the latest turns, its tool calls). Now when it is idle, else once its running turn ends \
(your own: end your turn). The old conversation stays in its journal."
 (romacs-mcp--schema '(("instance" . "string") ("taskId" . "string") ("why" . "string")) nil)
 #'romacs-agent-tools--renew)

(romacs-mcp-register-tool
 "romacs_task_cancel"
 "Cancel a delegated task: its session stops, with everything its harness started."
 (romacs-mcp--schema '(("instance" . "string") ("taskId" . "string")) '("taskId"))
 #'romacs-agent-tools--cancel)

(romacs-mcp-register-tool
 "romacs_task_adopt"
 "Become a session's parent, as if you had delegated it: its turn ends wake you by wake (default its rule so far, \
else end), and you may send it messages, answer or cancel it; its own tasks stay under it. Ends it had before wake no \
one. A session another session owns is refused unless steal is true, which takes it over. Answers the task's short \
record (taskId, status, title, provider, model, next, resultChars) with parent, previousParent and wake."
 (romacs-mcp--object
  "type" "object"
  "properties" (romacs-mcp--object
                "instance" (romacs-mcp--object "type" "string") "taskId" (romacs-mcp--object "type" "string")
                "wake" (romacs-mcp--object "type" "string" "enum" (vconcat romacs-agent-tools--wake-rules))
                "steal" (romacs-mcp--object "type" "boolean"
                                            "description" "Take it from the session that owns it (default false)."))
  "required" ["taskId"] "additionalProperties" :false)
 #'romacs-agent-tools--adopt-task)

(romacs-mcp-register-tool
 "romacs_task_answer"
 "Answer a request a task you delegated waits on (a question it asks, a plan it presents, a call it asks to run), \
as its user would: you are told of each with its requestId. allow (default true) with answers, an object from each \
question's text to the answer chosen; allow false denies, message saying why. The user may answer it in the task's \
chat instead; a request answered already is refused."
 (romacs-mcp--object
  "type" "object"
  "properties" (romacs-mcp--object
                "instance" (romacs-mcp--object "type" "string")
                "taskId" (romacs-mcp--object "type" "string") "requestId" (romacs-mcp--object "type" "string")
                "allow" (romacs-mcp--object "type" "boolean") "answers" (romacs-mcp--object "type" "object")
                "message" (romacs-mcp--object "type" "string"))
  "required" ["taskId" "requestId"] "additionalProperties" :false)
 #'romacs-agent-tools--answer-request)

(romacs-mcp-register-tool
 "romacs_restart"
 "Restart Romacs into a new process, supervised: the session (buffers, windows, histories) and its agent sessions \
carry over, and the new process must show its socket, a window, its init done and its restore done within \
deadlines, or the old build is started again with the same session. target is a build directory (one holding \
romacs-vm-gui and lisp/) or a binary; omitted, this build again. It starts once this call's reply is out and the \
editor is between commands. This session is told the verdict (verified, rolled back and why) when it is known; \
romacs_restart_status reads the record."
 (romacs-mcp--schema '(("instance" . "string") ("target" . "string") ("delay" . "number") ("expiry" . "number")) nil)
 #'romacs-agent-tools--restart)

(romacs-mcp-register-tool
 "romacs_restart_status"
 "A restart's record, the newest when restart (its id) is omitted: its plan, each phase with its time, the \
checks that failed and the verdict (verified, rolled-back, rollback-failed)."
 (romacs-mcp--schema '(("instance" . "string") ("restart" . "string")) nil)
 #'romacs-agent-tools--restart-status
 (romacs-mcp--object "readOnlyHint" t))

(romacs-mcp-register-tool
 "romacs_restart_request"
 "Restart Romacs into a new process once your turn ends, carrying the session (buffers, windows, histories) \
and its agent sessions: after an install, the new build runs. target is a build directory (one holding \
romacs-vm-gui and lisp, e.g. the launcher's current) or a binary; omitted, the session's restart \
command or its own binary. fresh true makes it a reset (romacs-session-reset): onto the installed build \
when target is omitted, carrying no live Lisp files, kill ring, registers, histories or kept globals, only \
unsaved text and agent sessions; keepBuffers true carries the file buffers and their windows too. It waits until your turn has ended, nothing is BLOCKED (unsaved work that cannot be \
carried), no Romacs tool call is in flight and the editor is between commands, for delay seconds (default 2), up \
to expiry seconds (default 900). The same supervised restart as romacs_restart, whose verdict this session is \
told."
 (romacs-mcp--schema '(("instance" . "string") ("target" . "string") ("delay" . "number")
                       ("expiry" . "number") ("force" . "boolean") ("fresh" . "boolean")
                       ("keepBuffers" . "boolean"))
                     nil)
 #'romacs-agent-tools--restart)

(romacs-mcp-register-tool
 "romacs_orchestrator_capabilities"
 "The provider instances romacs_delegate_task can start: harness, configuration directory, program and options; \
and each harness's pool of accounts in order, each with its last usage-limit report (status, used, resets) and \
the sessions at work on it. A target provider naming a harness (\"claude\") draws on its pool: the first account \
with room, `next'; naming an instance pins it."
 (romacs-mcp--schema '(("instance" . "string")) nil)
 #'romacs-agent-tools--capabilities
 (romacs-mcp--object "readOnlyHint" t))

(romacs-mcp-register-tool
 "romacs_option_search"
 "Find user options and faces by words in their names, or in their documentation with docs. group keeps one \
customization group, kind `variable' or `face' one kind, limit (default 50) bounds the rows. Only options whose \
library is loaded are known: load it first to find the rest. Obsolete options are left out."
 (romacs-mcp--schema '(("instance" . "string") ("query" . "string") ("group" . "string") ("kind" . "string")
                       ("docs" . "boolean") ("limit" . "integer"))
                     '("query"))
 #'romacs-agent-tools--option-search
 (romacs-mcp--object "readOnlyHint" t))

(romacs-mcp-register-tool
 "romacs_option_describe"
 "One option or face: documentation, groups, its raw :type as Lisp, standard and current values printed as Lisp, \
state (GNU's: standard, saved, set, themed, changed, rogue), the themes setting it, and whether it is risky. An \
autoloaded option whose library is not loaded says loaded false and little else."
 (romacs-mcp--schema '(("instance" . "string") ("name" . "string")) '("name"))
 #'romacs-agent-tools--option-describe
 (romacs-mcp--object "readOnlyHint" t))

(romacs-mcp-register-tool
 "romacs_option_set"
 "Set a user option for this session, through its :set as GNU does. value is Lisp syntax, read and not evaluated: \
72, t, nil, \"text\", (a b). A value that does not fit :type is refused and nothing changes. The answer gives \
previous, value and state: set previous back to restore the value, though what a :set function did stays done. \
A value is null when it has no printed form or is past 8 KB. A setter that waits for input quits at budgetMs \
(default 0, none). Faces are read-only here. Loads the option's library when it must."
 (romacs-mcp--schema '(("instance" . "string") ("name" . "string") ("value" . "string") ("budgetMs" . "integer"))
                     '("name" "value"))
 (lambda (arguments) (romacs-agent-tools--option-write #'romacs-option-set "set" arguments)))

(romacs-mcp-register-tool
 "romacs_option_save"
 "As romacs_option_set, and mark the value saved: it persists in the live image, the source of truth, and the \
answer says persists \"image\". Nothing is written to any file. A value meant to survive an image reset belongs \
in the user's init.el, which only its owner writes: propose that edit to the user as code."
 (romacs-mcp--schema '(("instance" . "string") ("name" . "string") ("value" . "string") ("budgetMs" . "integer"))
                     '("name" "value"))
 (lambda (arguments) (romacs-agent-tools--option-write #'romacs-option-save "saved" arguments)))

(romacs-mcp-enable-editor-tools)
;; Gnosis's agent API, when gnosis is installed (it loads at a tool's first call).
(when (locate-library "gnosis-agent") (require 'romacs-agent-gnosis))
(require 'romacs-agent-context) (require 'romacs-agent-documents) (require 'romacs-agent-browser) (require 'romacs-agent-mail) (require 'romacs-agent-term)
(romacs-mcp-enable-session-tools)
(romacs-mcp-enable-dev-tools)

(provide 'romacs-agent-tools)
;;; romacs-agent-tools.el ends here

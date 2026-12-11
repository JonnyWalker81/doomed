;;; romacs-agent-codex-history.el --- Read Codex rollouts -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Discover Codex rollouts and decode their recorded conversations.

;;; Code:

(require 'cl-lib)
(require 'romacs-agent-transcript)
(require 'romacs-agent-record)
(declare-function romacs-agent--text-of "romacs-agent-transport" (content))
(declare-function romacs-agent-incoming-of "romacs-agent-wake" (text))

(defun romacs-agent-codex-history--field (object &rest keys)
  "OBJECT's value at KEYS, each a key of the object the last one gave."
  (while (and keys (hash-table-p object)) (setq object (gethash (pop keys) object)))
  (and (null keys) object))

(defun romacs-agent-codex-history--keep (object)
  "Whether Codex's rollout line OBJECT is one its history reads."
  (pcase (gethash "type" object)
    ((or "session_meta" "turn_context") t)
    ("response_item"
     (member (romacs-agent-codex-history--field object "payload" "type")
             '("message" "function_call" "function_call_output" "custom_tool_call" "custom_tool_call_output"
               "local_shell_call" "web_search_call")))
    ("event_msg"
     (pcase (romacs-agent-codex-history--field object "payload" "type")
       ((or "user_message" "task_complete" "token_count") t)
       ("item_completed" (equal (romacs-agent-codex-history--field object "payload" "item" "type") "UserMessage"))))))

(defun romacs-agent-codex-history--find (dir id)
  "Codex's rollout of thread ID under DIR, whatever day it began, or nil."
  (car (file-expand-wildcards (expand-file-name (format "sessions/*/*/*/rollout-*-%s.jsonl" id) dir))))

(defun romacs-agent-codex-history--prompt (payload)
  "The user's typed text in a Codex event PAYLOAD, or nil."
  (pcase (gethash "type" payload)
    ("user_message" (romacs-agent--value (gethash "message" payload)))
    ("item_completed" (romacs-agent--text-of (gethash "content" (gethash "item" payload))))))

(defun romacs-agent-codex-history--input (payload)
  (let ((arguments (gethash "arguments" payload)) (input (gethash "input" payload)))
    (cond ((stringp arguments)
           (let ((object (ignore-errors (json-parse-string arguments :object-type 'hash-table
                                                           :null-object :null :false-object :false))))
             (if (hash-table-p object)
                 (progn (when (and (gethash "cmd" object) (not (gethash "command" object)))
                          (puthash "command" (gethash "cmd" object) object))
                        object)
               (romacs-mcp--object "code" arguments))))
          ((stringp input) (romacs-mcp--object "code" input))
          (t nil))))

(defun romacs-agent-codex-history--output (output)
  (cond ((stringp output) output)
        ((vectorp output) (romacs-agent--text-of output))
        ((hash-table-p output) (or (gethash "output" output) (romacs-agent--text-of (or (gethash "content" output) ""))))
        (t "")))

(defun romacs-agent-codex-history--response (type payload message)
  "Events of a Codex response of TYPE, PAYLOAD and assistant MESSAGE number."
  (pcase type
    ("message"
     (when (equal (gethash "role" payload) "assistant")
       (let ((id (format "history:%d" message))
             (text (romacs-agent--text-of (gethash "content" payload))))
         (unless (string-empty-p text)
           (list (list :type 'delta :text (concat text "\n") :message id)
                 (list :type 'message-end :message id))))))
    ((or "function_call" "custom_tool_call")
     (let ((name (gethash "name" payload)))
       (list (list :type 'tool :state 'started :id (gethash "call_id" payload)
                   :name (if (member name '("exec_command" "shell")) "Bash" name)
                   :input (romacs-agent-codex-history--input payload)))))
    ((or "function_call_output" "custom_tool_call_output")
     (list (list :type 'tool :state 'completed :id (gethash "call_id" payload)
                 :output (romacs-agent-codex-history--output (gethash "output" payload)))))
    (_ (let ((id (or (romacs-agent--value (gethash "call_id" payload))
                     (romacs-agent--value (gethash "id" payload)))))
         (list (list :type 'tool :state 'started :id id :name type :input nil)
               (list :type 'tool :state 'completed :id id :output ""))))))

(defun romacs-agent-codex-history--usage (payload)
  "What the token usage in PAYLOAD says about the conversation, or nil."
  (let* ((info (gethash "info" payload))
         (usage (and (hash-table-p info) (gethash "last_token_usage" info))))
    (when (hash-table-p usage)
      (list :type 'meta :context-used (gethash "input_tokens" usage)
            :context-window (romacs-agent--value (gethash "model_context_window" info))))))

(defun romacs-agent-codex-history--turn-start (payload)
  "Events beginning a turn from PAYLOAD, or nil."
  (when-let* ((prompt (romacs-agent-codex-history--prompt payload)))
    (if-let* ((incoming (romacs-agent-incoming-of prompt)))
        (mapcar (lambda (note) (append (list :type 'arrival) note)) incoming)
      (when (romacs-agent-transcript-title prompt)
        (list (list :type 'input :text prompt))))))

(defun romacs-agent-codex-history--tag (event at)
  "Attach transcript coordinate AT to EVENT when AT is non-nil."
  (if at (append event (list :at at)) event))

(defun romacs-agent-codex-history--events (objects &optional above below)
  "A Codex rollout's OBJECTS as chat events.
Each entry is a hash table, `(AT . TABLE)' with transcript coordinate
`(SEGMENT . OFFSET)', or a prebuilt page event (`large').  ABOVE and
BELOW indicate unread pages before or after OBJECTS.  Without BELOW, a
turn no task_complete ended ends at their end, :provisional: the rollout
may go on."
  (let ((events nil) (turn (and above 'above)) (last nil) (model nil) (messages 0))
    (cl-flet ((close (&optional provisional)
                (when (if (eq turn 'above) events turn)
                  (push (append (list :type 'done :duration (and (stringp turn) (romacs-agent-transcript-duration turn last)))
                                (and provisional (list :provisional t)))
                        events))
                (setq turn nil)))
      (dolist (entry objects)
        (let* ((tagged (and (consp entry) (hash-table-p (cdr entry))))
               (at (and tagged (car entry)))
               (line (if tagged (cdr entry) entry))
               (payload (and (hash-table-p line) (gethash "payload" line))))
          (cond
           ((not (hash-table-p line)) (push line events))
           ((hash-table-p payload)
            (let ((kind (gethash "type" line)) (type (gethash "type" payload)) (time (gethash "timestamp" line)))
              (setq last (or time last))
              (pcase kind
                ("turn_context"
                 (when-let* ((name (romacs-agent--value (gethash "model" payload)))
                             ((and (stringp name) (not (equal name model)))))
                   (setq model name)
                   (push (list :type 'meta :model name) events)))
                ("event_msg"
                 (pcase type
                   ("task_complete" (close))
                   ("token_count" (when-let* ((u (romacs-agent-codex-history--usage payload))) (push u events)))
                   (_ (when-let* ((begun (romacs-agent-codex-history--turn-start payload)))
                        (close)
                        (setq turn time)
                        (dolist (ev begun) (push (romacs-agent-codex-history--tag ev at) events))))))
                ("response_item"
                 (when (and (equal type "message") (equal (gethash "role" payload) "assistant")) (cl-incf messages))
                 (dolist (ev (romacs-agent-codex-history--response type payload messages))
                   (push (romacs-agent-codex-history--tag ev at) events)))))))))
      (unless below (close t)))
    (nreverse events)))

(defun romacs-agent-codex-history--page-events (items above below)
  "Convert a Rust page's ITEMS from a Codex rollout into chat events.
ABOVE and BELOW indicate unread content before or after this page."
  (romacs-agent-codex-history--events
   (delq nil (mapcar (lambda (item)
                       (pcase item
                         (`(line ,seg ,off ,text)
                          (when-let* ((table (romacs-agent-transcript-parse text)))
                            (cons (cons seg off) table)))
                         (`(large ,seg ,off ,bytes)
                          (list :type 'large :bytes bytes :at (cons seg off)))))
                     items))
   above below))

(provide 'romacs-agent-codex-history)
;;; romacs-agent-codex-history.el ends here

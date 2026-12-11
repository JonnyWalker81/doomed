;;; romacs-agent-claude-history.el --- Read Claude Code transcripts -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Discover Claude Code transcripts and decode their recorded conversations.

;;; Code:

(require 'cl-lib)
(require 'romacs-agent-transcript)
(require 'romacs-agent-record)
(declare-function romacs-agent--text-of "romacs-agent-transport" (content))
(declare-function romacs-agent--claude-incoming "romacs-agent-claude" (text))
(declare-function romacs-agent--claude-user-events "romacs-agent-claude" (line parent compacting))
(declare-function romacs-agent--claude-message-events "romacs-agent-claude" (message parent streamed))

(defun romacs-agent-claude-history--tool-result-p (content)
  "Whether CONTENT contains a tool result."
  (and (vectorp content)
       (cl-some (lambda (block)
                  (and (hash-table-p block) (equal (gethash "type" block) "tool_result")))
                content)))

(defun romacs-agent-claude-history--prompt (content)
  "The user's typed text in a Claude Code message CONTENT, or nil (a tool
result, an injected context)."
  (cond ((stringp content) (and (romacs-agent-transcript-title content) content))
        ((vectorp content)
         (unless (romacs-agent-claude-history--tool-result-p content)
           (let ((text (romacs-agent--text-of content)))
             (and (romacs-agent-transcript-title text) text))))))

(defun romacs-agent-claude-history--keep (object)
  "Whether Claude Code's transcript line OBJECT is a message's."
  (member (gethash "type" object) '("user" "message" "assistant")))

(defun romacs-agent-claude-history--find (dir id)
  "Claude Code's transcript of session ID under DIR, in whichever
project it was run, or nil."
  (car (file-expand-wildcards (expand-file-name (format "projects/*/%s.jsonl" id) dir))))

(defun romacs-agent-claude-history--turn-start (content mode &optional uuid)
  "Events beginning a turn from CONTENT in MODE, tagged with UUID, or nil."
  (unless (romacs-agent-claude-history--tool-result-p content)
    (let ((extra (and (stringp uuid) (list :uuid uuid))))
      (if-let* ((incoming (romacs-agent--claude-incoming (romacs-agent--text-of content))))
          (mapcar (lambda (note) (append (list :type 'arrival) note extra)) incoming)
        (when-let* ((prompt (romacs-agent-claude-history--prompt content)))
          (list (list :type 'meta :permission-mode mode)
                (append (list :type 'input :text prompt) extra)))))))

(defun romacs-agent-claude-history--events (objects &optional above below)
  "A Claude Code transcript's OBJECTS as chat events: each a line's hash
table, `(AT . TABLE)' with its transcript coordinate `(SEGMENT . OFFSET)',
or an event a page made between them, drawn as it is.  ABOVE when the
transcript goes on before OBJECTS, which may begin inside a turn; BELOW
when it goes on after them, so their last turn has not ended.  Else that
turn ends at their end, :provisional: the transcript may go on."
  (let ((events nil) (turn (and above 'above)) (last nil) (model nil))
    (cl-flet ((close (&optional provisional)
                ;; A turn begun above ends here when it showed anything.
                (when (if (eq turn 'above) events turn)
                  (push (append (list :type 'done :duration (and (stringp turn) (romacs-agent-transcript-duration turn last)))
                                (and provisional (list :provisional t)))
                        events))
                (setq turn nil))
              (emit (event at) (push (if at (append event (list :at at)) event) events)))
      (dolist (entry objects)
        (let* ((tagged (and (consp entry) (hash-table-p (cdr entry))))
               (at (and tagged (car entry)))
               (line (if tagged (cdr entry) entry)))
          (cond
           ((not (hash-table-p line)) (push line events))
           ((or (eq (gethash "isSidechain" line) t) (eq (gethash "isMeta" line) t)))
           (t
            (pcase (gethash "type" line)
              ((and "user" (guard (eq (gethash "isCompactSummary" line) t)))
               (emit (list :type 'compacted :text (romacs-agent--text-of (gethash "content" (gethash "message" line)))) at))
              ("user"
               (let* ((content (gethash "content" (gethash "message" line)))
                      (begun (romacs-agent-claude-history--turn-start
                              content (gethash "permissionMode" line) (romacs-agent--value (gethash "uuid" line)))))
                 (cond (begun (close) (setq turn (gethash "timestamp" line)) (dolist (event begun) (emit event at)))
                       ((vectorp content)
                        (dolist (event (romacs-agent--claude-user-events line (romacs-agent--value (gethash "parent_tool_use_id" line)) nil))
                          (when (eq (plist-get event :type) 'tool) (emit event at)))))))
              ("assistant"
               (let* ((message (gethash "message" line))
                      (name (gethash "model" message))
                      (parent (romacs-agent--value (gethash "parent_tool_use_id" line))))
                 (when (and (stringp name) (not (equal name model)) (not (string-prefix-p "<" name)))
                   (setq model name)
                   (push (list :type 'meta :model name) events))
                 (dolist (event (romacs-agent--claude-message-events message parent nil)) (emit event at)))))
            (setq last (or (gethash "timestamp" line) last))))))
      (unless below (close t)))
    (nreverse events)))

(defun romacs-agent-claude-history--page-events (items above below)
  "A page's ITEMS (`romacs--harness-log-fill') as chat events: its lines read
as `romacs-agent-claude-history--events' reads a transcript's, ABOVE and
BELOW as it takes them, with a seam before a line that goes on from an
earlier point, and a record too long to show, as rows between them.  A
compaction's seam draws nothing: its summary's line says it."
  (romacs-agent-claude-history--events
   (delq nil (mapcar (lambda (item)
                       (pcase item
                         (`(line ,seg ,off ,text)
                          (when-let* ((table (romacs-agent-transcript-parse text)))
                            (cons (cons seg off) table)))
                         (`(seam ,seg ,off earlier) (list :type 'seam :at (cons seg off)))
                         (`(large ,seg ,off ,bytes) (list :type 'large :bytes bytes :at (cons seg off)))))
                     items))
   above below))

(provide 'romacs-agent-claude-history)
;;; romacs-agent-claude-history.el ends here

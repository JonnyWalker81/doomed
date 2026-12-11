;;; romacs-agent-switch.el --- Switch to an open agent chat  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `romacs-agent-switch' switches to one of the open chat buffers, those in
;; `romacs-agent-log-mode', read as `switch-to-buffer' reads a buffer
;; (`romacs-switch-to-mode-buffer'): each with its icon, the most recently
;; used first and the current buffer last, annotated with its session's
;; state, harness and model, and project.  It offers the chats of sessions
;; the user started, not those another session delegated (subagents,
;; named *subagent: ...*); `romacs-agent-switch-all' offers every chat.
;; The board (`romacs-agents') is the place for every thread; this is the
;; switch between the chats already open.

;;; Code:
(require 'subr-x)
(require 'romacs-agent)
(require 'romacs-agent-summary)
(require 'romacs-agent-ui)
(require 'romacs-agent-log)
(require 'romacs-mode-buffers)

(declare-function romacs-agents "romacs-agent-board" ())

(defun romacs-agent-switch--started-p (buffer)
  "Whether chat BUFFER shows a session the user started, not one another
session delegated."
  (not (when-let* ((summary (with-current-buffer buffer (romacs-agent-log--summary))))
         (romacs-agent-summary-parent summary))))

(defun romacs-agent-switch--annotation (summary)
  "What a chat's candidate says of its session's SUMMARY: its state, as
its chat's header says it, harness and model, and project, each in its
face; nil without a SUMMARY."
  (when summary
    (pcase-let* ((`(,_ ,glyph ,word ,face) (romacs-agent-ui--state-of (romacs-agent-summary-state-key summary)
                                                                       (romacs-agent-summary-watch-unit summary)))
                 (harness (romacs-agent-summary-harness summary))
                 (instance (romacs-agent-ui--instance
                            (and harness (symbol-name harness)) harness
                            (or (romacs-agent-summary-model summary) (romacs-agent-summary-selected-model summary))
                            nil))
                 (project (file-name-nondirectory (directory-file-name (or (romacs-agent-summary-cwd summary) "")))))
      (string-join (delq nil (list (if glyph (romacs-agent-ui--glyph glyph word face) (propertize word 'face face))
                                   (and (not (string-empty-p instance)) (propertize instance 'face 'romacs-agent-model))
                                   (and (not (string-empty-p project)) (propertize project 'face 'romacs-agent-dim))))
                   " "))))

(defun romacs-agent-switch--annotate (buffer)
  "What chat BUFFER's candidate says of its session
\(`romacs-agent-switch--annotation')."
  (romacs-agent-switch--annotation (with-current-buffer buffer (romacs-agent-log--summary))))

(defun romacs-agent-switch--none (all)
  "Say no chat is open to switch to, ALL or only those the user started:
point to `romacs-agent-switch-all' when subagents' are, else offer the
board (`romacs-agents')."
  (cond ((and (not all) (romacs-mode-buffers 'romacs-agent-log-mode))
         (user-error "%s" (substitute-command-keys
                           "Only subagents' chats are open: \\[romacs-agent-switch-all] lists them")))
        ((y-or-n-p "No agent chats are open.  Show the board? ")
         (romacs-agents))))

;;;###autoload
(defun romacs-agent-switch (&optional all)
  "Switch to an open agent chat in the selected window, read as
`switch-to-buffer' reads a buffer: the most recently used first, the
current chat last, each annotated with its session's state.  It offers
the sessions you started, not those another session delegated; with
ALL, every chat (`romacs-agent-switch-all').  With none open, offer the
board (`romacs-agents')."
  (interactive)
  (romacs-switch-to-mode-buffer (if all "Agent chat (all)" "Agent chat") 'romacs-agent-log-mode
                                :predicate (unless all #'romacs-agent-switch--started-p)
                                :annotate #'romacs-agent-switch--annotate
                                :if-none (lambda () (romacs-agent-switch--none all))))

;;;###autoload
(defun romacs-agent-switch-all ()
  "Switch to any open agent chat, subagents' too (`romacs-agent-switch')."
  (interactive)
  (romacs-agent-switch t))

(provide 'romacs-agent-switch)
;;; romacs-agent-switch.el ends here

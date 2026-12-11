;;; romacs-agent-menu.el --- An agent chat's actions menu  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The actions of an agent chat (romacs-agent-log.el), as a keymap-popup
;; menu: what waits on the user, the turn, what the session runs on and
;; the unsettled workers it delegated, the session, the view.  Its
;; title names the session; each worker row says its state, then its
;; title, and its digit opens the worker the row showed.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-agent)
(require 'romacs-agent-glyphs)
(require 'keymap-popup)
(require 'romacs-working)
(require 'romacs-agent-log)
(require 'romacs-agent-summary)
(require 'romacs-attach)
(require 'romacs-markdown)

(defvar romacs-complete-file-preview)

(declare-function romacs-agents "romacs-agent-board" ())
(declare-function romacs-agent-resume-time "romacs-agent-reap" (session))
(declare-function romacs-agent-tools--cancel-resume "romacs-agent-reap" (session &optional why))
(declare-function romacs-agent-ui--default-effort "romacs-agent-ui" (session selection))
(declare-function romacs-agent-ui--selection-label "romacs-agent-ui" (selection))
(declare-function romacs-agent-ui--instance "romacs-agent-ui" (provider harness model default))
(declare-function romacs-agent-log-attach-paste "romacs-agent-log-attach" (type at &optional spaced))
(declare-function romacs-agent-log-link "romacs-agent-log-links" (&optional copy))

(defun romacs-agent-menu--title ()
  "The actions menu's title: whose chat it is, its name first to read."
  (concat "Agent · " (propertize (or (when-let* ((summary (romacs-agent-log--summary)))
                                       (romacs-agent-summary-title summary))
                                     "chat")
                                 'face 'bold)))

(defun romacs-agent-menu--worker-rows ()
  "The chat's live delegated rows, in panel order, each naming its worker
by :id."
  (when-let* ((summary (romacs-agent-log--summary)))
    (car (romacs-agent-log-activity-delegated-rows (romacs-agent-summary-children-rows summary)))))

(defun romacs-agent-menu--thread-rows ()
  "Every thread the chat delegated, settled ones too, in its rows' order,
each with the state it shows (a settled one's, as it was left)."
  (when-let* ((summary (romacs-agent-log--summary)))
    (mapcar (lambda (row) (if (eq (plist-get row :key) 'settled) (plist-put (copy-sequence row) :key (plist-get row :inactive)) row))
            (seq-filter #'romacs-agent-log-activity--thread (romacs-agent-summary-children-rows summary)))))

(defun romacs-agent-menu--workers ()
  "The ids of the chat's live delegated sessions, in panel order."
  (mapcar (lambda (row) (plist-get row :id)) (romacs-agent-menu--worker-rows)))

(defvar-local romacs-agent-menu--shown nil
  "The id of the worker each digit's row last showed, however the menu
was opened, a vector of nine, the chat's own: a digit opens that one,
saying so when it settled since.")

(defun romacs-agent-menu--slots ()
  (unless (and (local-variable-p 'romacs-agent-menu--shown)
               (vectorp romacs-agent-menu--shown) (= (length romacs-agent-menu--shown) 9))
    (setq romacs-agent-menu--shown (make-vector 9 nil)))
  romacs-agent-menu--shown)

(defun romacs-agent-menu--worker-label (index)
  "Draw the panel row for the worker at INDEX and remember its digit."
  (let* ((row (nth index (romacs-agent-menu--worker-rows)))
         (child (aset (romacs-agent-menu--slots) index (plist-get row :id))))
    (when child
      (propertize (romacs-agent-log-activity-delegated-line row keymap-popup--max-description-width)
                  'keymap-popup-preformatted t))))

(defun romacs-agent-menu--open-worker (id)
  "Open the chat of worker ID if it is still among the unsettled workers."
  (let ((child (and (member id (romacs-agent-menu--workers)) (romacs-agent-get id))))
    (if (and child (not (romacs-agent-settled-p child)))
        (romacs-agent-show child)
      (user-error "%s is no longer in the Workers list" (if child (romacs-agent-title child) id)))))

(defun romacs-agent-menu-open-worker ()
  "Open the chat of the worker the menu showed on the digit just pressed."
  (interactive nil romacs-agent-log-mode)
  (let ((index (- last-command-event ?1)))
    (romacs-agent-menu--open-worker (or (and (< -1 index 9) (aref (romacs-agent-menu--slots) index))
                                       (user-error "No such worker")))))

(defun romacs-agent-menu--thread-line (row)
  "Thread ROW as a line to choose: its state's mark, its title, its state
and its id, which makes the line its own whatever the titles."
  (let ((state (assq (plist-get row :key) romacs-agent-log-activity--delegated-states))
        (id (romacs-agent-log-activity--thread row)))
    (concat (romacs-agent-glyph (nth 1 state)) " " (or (plist-get row :title) "Delegated thread") "  "
            (propertize (or (romacs-agent-log-activity--delegated-label row) "Done") 'face 'shadow) "  "
            (propertize (romacs-agent--short id) 'face 'shadow))))

(defun romacs-agent-menu-threads ()
  "Open the chat of a thread this chat delegated, live or not, chosen from
all of them by its title and state."
  (interactive nil romacs-agent-log-mode)
  (let* ((rows (or (romacs-agent-menu--thread-rows) (user-error "This chat delegated no threads")))
         ;; Its id makes each line its own, whatever the titles.
         (named (mapcar (lambda (row) (cons (romacs-agent-menu--thread-line row) (romacs-agent-log-activity--thread row)))
                        rows))
         (id (cdr (assoc (romacs-agent--read-ordered "Thread: " (mapcar #'car named) nil nil t) named))))
    (romacs-agent-show (or (romacs-agent-get id) (user-error "Thread %s is gone" id)))))

;;; The session's commands, as the menu offers them

(defun romacs-agent-menu--session ()
  "The chat's session, loaded, for a command of this menu: a chat whose
source takes this editor's commands only (`romacs-agent-log--commands-p')."
  (unless (romacs-agent-log--commands-p) (user-error "This chat's session takes no commands from here"))
  (romacs-agent-log--loaded romacs-agent-log--session))

(defvar romacs-agent-ui--live-keys)

(defun romacs-agent-chat-settle ()
  "Settle this chat's thread until it is brought back from the board, and
kill the chat (`romacs-agent-settle-recorded').  Say when its delegated
tasks are still at work: their results wait for it."
  (interactive nil romacs-agent-log-mode)
  (let* ((summary (or (romacs-agent-log--summary) (user-error "This chat has no thread")))
         (working (cl-some (lambda (child) (and (plist-get child :id)
                                                (memq (plist-get child :key) romacs-agent-ui--live-keys)))
                           (romacs-agent-summary-children-rows summary))))
    (unless (romacs-agent-settle-recorded (romacs-agent-summary-id summary))
      (user-error "That thread is gone"))
    (kill-buffer (current-buffer))
    (message (if working "Settled.  Its delegated tasks are still at work: their results wait until you bring it back."
               "Settled: the board brings it back"))))

(defun romacs-agent-chat-stop ()
  "Stop the session."
  (interactive nil romacs-agent-log-mode)
  (when (yes-or-no-p "Stop this agent session? ") (romacs-agent-stop (romacs-agent-menu--session))))

(defun romacs-agent-chat-resume () "Resume the session." (interactive nil romacs-agent-log-mode) (romacs-agent-resume (romacs-agent-menu--session)))

(defun romacs-agent-chat-fork ()
  "Go on from this session's conversation in a new session, its own chat;
this one goes on too (`romacs-agent-fork')."
  (interactive nil romacs-agent-log-mode)
  (romacs-agent-show (romacs-agent-fork (romacs-agent-menu--session))))

(defun romacs-agent-chat-renew ()
  "Go on in a new conversation of this session's harness, its next message
carrying a brief of this one (`romacs-agent-renew'): its context is freed,
the session stays."
  (interactive nil romacs-agent-log-mode)
  (let ((session (romacs-agent-menu--session)))
    (romacs-agent-renew session "by hand"
                        (lambda (outcome)
                          (run-at-time 0 nil (lambda ()
                                               (pcase outcome
                                                 (`(:done ,_) (message "Renewed: a new conversation"))
                                                 (`(:error ,why) (message "Not renewed: %s" why)))))))))

(defun romacs-agent-chat-rename (title)
  "Name this session TITLE (`romacs-agent-rename'), and its chat after it."
  (interactive (list (read-string "Title: " (romacs-agent-title (romacs-agent-menu--session))))
               romacs-agent-log-mode)
  (let ((session (romacs-agent-menu--session)))
    (romacs-agent-rename (romacs-agent-id session) title)
    (rename-buffer (romacs-agent-log--buffer-name session) t)))

(defun romacs-agent-chat-effort (effort)
  "Run this session at reasoning EFFORT from its next turn on, its model
kept; nil leaves it to the harness."
  (interactive
   (let* ((session (romacs-agent-menu--session))
          (_ (romacs-agent--want-models
              (list (romacs-agent--instance (romacs-agent-provider session) (romacs-agent-harness session)))))
          (efforts (or (romacs-agent--efforts session) (user-error "This model offers no effort")))
          (wanted (romacs-agent--wanted session)))
     (list (romacs-agent--read-effort efforts (plist-get wanted :effort)
                                     (romacs-agent-ui--default-effort session wanted))))
   romacs-agent-log-mode)
  (let ((session (romacs-agent-menu--session)))
    ;; One change waits at a time: this one replaces a harness switch (`romacs-agent-run-on').
    (unless (romacs-agent-run-on session nil (plist-get (romacs-agent--wanted session) :model) effort)
      (message "Effort is already %s" (or effort "the harness's")))))

(defun romacs-agent-menu--effort-for (fields now)
  "The effort a picker's row of FIELDS (`romacs-agent--instance-rows') is
run at, in a list: NOW when it offers it, else its default; with a
prefix argument, asked for."
  (let* ((efforts (plist-get fields :efforts))
         (fitting (if (member now efforts) now (plist-get fields :default-effort))))
    (list (if (and current-prefix-arg efforts) (romacs-agent--read-effort efforts fitting) fitting))))

(defun romacs-agent-chat-model (model effort)
  "Run this session on MODEL, of its own instance, from its next turn on,
at EFFORT: the effort it runs at when MODEL takes it, else MODEL's default;
with a prefix argument, asked for."
  (interactive
   (let* ((session (romacs-agent-menu--session))
          (instance (romacs-agent--instance (romacs-agent-provider session) (romacs-agent-harness session)))
          (_ (romacs-agent--want-models (list instance)))
          (fields (cdr (romacs-agent--pick-row
                        (lambda ()
                          (romacs-agent--instance-rows
                           instance (romacs-agent--harness-display (romacs-agent-harness session)) nil)))))
          (model (plist-get fields :model)))
     (cons model (romacs-agent-menu--effort-for fields (plist-get (romacs-agent--wanted session) :effort))))
   romacs-agent-log-mode)
  (unless (romacs-agent-run-on (romacs-agent-menu--session) nil model effort)
    (message "Already on %s" (romacs-agent-ui--selection-label (list :model model :effort effort)))))

(defun romacs-agent-menu--model-label ()
  "The model entry: the model running, and the one to come if it differs."
  (let* ((summary (romacs-agent-log--summary))
         (harness (and summary (romacs-agent-summary-harness summary)))
         (shown (lambda (model)
                  (propertize (or (and model (romacs-agent-ui--instance nil harness model nil)) "default")
                              ;; A menu's value is never dim: dim is a command it cannot run.
                              'face 'bold)))
         (now (and summary (romacs-agent-summary-selected-model summary)))
         (switch (and summary (romacs-agent-summary-pending-selection summary)))
         (next (plist-get switch :model)))
    (concat "Model: " (funcall shown now)
            (if (or (null switch) (equal now next)) ""
              (concat " → " (funcall shown next))))))

(defun romacs-agent-menu--handoff-rows ()
  "The named models available for handoff, grouped by account."
  (seq-filter (lambda (row) (plist-get (cdr row) :model))
              (romacs-agent--account-rows)))

(defun romacs-agent-menu--switch-rows (session)
  "The rows `romacs-agent-chat-switch' offers: every account's named
models (`romacs-agent-menu--handoff-rows'), the one SESSION runs on noted."
  (let ((provider (romacs-agent-provider session))
        (model (or (romacs-agent-model session) (plist-get (romacs-agent--selection session) :model))))
    (mapcar (lambda (row)
              (if (and (equal (plist-get (cdr row) :provider) provider) (equal (plist-get (cdr row) :model) model))
                  (cons (car row) (plist-put (copy-sequence (cdr row)) :note
                                             (string-trim-right (concat "● now  " (plist-get (cdr row) :note)))))
                row))
            (romacs-agent-menu--handoff-rows))))

(defun romacs-agent-chat-switch (provider model effort)
  "Run this session on MODEL of account PROVIDER, any harness's, at
EFFORT: the effort it runs at when MODEL takes it, else MODEL's default;
with a prefix argument, asked for.  Within its harness from its next turn
on; another harness's goes on in a new conversation briefed on this one,
once its turn ends (`romacs-agent-run-on').  Its header's chip says what
it runs on, and what it switches to meanwhile."
  (interactive
   (let* ((session (romacs-agent-menu--session))
          (fields (cdr (romacs-agent--pick-row (lambda () (romacs-agent-menu--switch-rows session)) "Run on"))))
     (append (list (plist-get fields :provider) (plist-get fields :model))
             (romacs-agent-menu--effort-for fields (romacs-agent-ui--current-effort session))))
   romacs-agent-log-mode)
  (unless (romacs-agent-chat-handoff provider model nil effort)
    (message "Already on %s" (romacs-agent-ui--selection-label (list :model model :effort effort)))))

(defun romacs-agent-menu--handoff-default-effort (session fields same)
  "The default effort for FIELDS, retaining SESSION when SAME."
  (let ((provider (plist-get fields :provider)) (model (plist-get fields :model)))
    (or (if same
            (let ((running (romacs-agent--selection session)))
              (when (and (equal provider (plist-get running :provider))
                         (equal model (or (romacs-agent-model session) (plist-get running :model))))
                (romacs-agent-ui--default-effort session running)))
          (plist-get (romacs-agent--instance-options (romacs-agent--configured provider) (list :model model))
                     :effort))
        (plist-get fields :default-effort))))

(defun romacs-agent-menu--handoff-arguments ()
  "Read the target model, reasoning effort and next task for handoff."
  (let* ((fields (cdr (romacs-agent--pick-row #'romacs-agent-menu--handoff-rows "Harness and model")))
         (provider (plist-get fields :provider))
         (model (or (plist-get fields :model) (user-error "Choose a harness and model")))
         (session (romacs-agent-menu--session))
         (same (romacs-agent-menu--moves-p session provider))
         (wanted (romacs-agent--wanted session))
         (efforts (plist-get fields :efforts))
         (current (and (equal provider (plist-get wanted :provider))
                       (equal model (plist-get wanted :model))
                       (plist-get wanted :effort)))
         (default (romacs-agent-menu--handoff-default-effort session fields same))
         (effort (when efforts
                   (romacs-agent--read-effort efforts (if (member current efforts) current default) default))))
    (list provider model
          (unless same (read-string "Go on with: " nil nil "Go on from where this thread left off."))
          effort)))

(cl-defun romacs-agent-chat-handoff (provider model next &optional (effort nil effort-chosen))
  "Continue this thread on PROVIDER and MODEL at EFFORT.
Within a harness, change this session after its running turn ends.
Across harnesses, go on in this session and chat, in a new conversation
of that harness briefed on this one, told NEXT."
  (interactive (romacs-agent-menu--handoff-arguments) romacs-agent-log-mode)
  (let ((session (romacs-agent-menu--session)))
    (cond
     ((not (romacs-agent-menu--moves-p session provider))
      (romacs-agent-menu--hand-off session provider model next effort))
     ((and (symbolp provider) (null model))
      (romacs-agent-chat-next-account))
     (t
      (let* ((wanted (romacs-agent--wanted session))
             (target (if (symbolp provider) (plist-get wanted :provider) provider))
             (model (or model (plist-get wanted :model)))
             (previous (plist-get wanted :effort))
             (instance (romacs-agent--instance target (romacs-agent-harness session))))
        (romacs-agent-run-on session target model
                             (if effort-chosen effort
                               (and previous (romacs-agent--effort-fits-p instance model previous) previous))))))))

(defun romacs-agent-chat-next-account ()
  "Go on under the next account of this session's harness with room, its
conversation as is (`romacs-agent-move-on')."
  (interactive nil romacs-agent-log-mode)
  (let* ((session (romacs-agent-menu--session)) (to (romacs-agent-move-on session)))
    (message "%s goes on under %s, its conversation as is%s" (romacs-agent-title session) to
             (if (memq (romacs-agent-state session) '(starting running waiting-approval)) ", once this turn ends" ""))))

(defun romacs-agent-menu--moves-p (session provider)
  "Whether SESSION goes on under PROVIDER as it is: its harness's pool, or
an instance of its harness."
  (eq (romacs-agent-run-on-harness session provider) (romacs-agent-harness session)))

(defun romacs-agent-menu--hand-off (session provider model next effort)
  "Go on with SESSION under PROVIDER, another harness, on MODEL at EFFORT,
in this chat: a new conversation briefed on this one, told NEXT, now
when it is idle, else once its turn ends (`romacs-agent-run-on')."
  (when romacs-agent-log-queue--editing
    (user-error "Finish editing the queued message before switching harnesses"))
  (let ((when (romacs-agent-run-on
               session provider model effort next
               (lambda (outcome)
                 (when-let* ((message (plist-get outcome :error)))
                   (message "Switching %s failed: %s" (romacs-agent-title session) message))))))
    (message "Switching %s to %s%s" (romacs-agent-title session) provider
             (if (eq when 'soon) " once this turn ends" "..."))))

(defun romacs-agent-chat-plan ()
  "Put this session in its harness's plan mode, or take it out: what plan
mode lets it do is the harness's; a plan it presents asks you whether to
proceed."
  (interactive nil romacs-agent-log-mode)
  (let ((session (romacs-agent-menu--session)))
    (romacs-agent-set-plan session (not (plist-get (romacs-agent-options session) :plan)))))

(defun romacs-agent-menu--mode-candidates (modes)
  "Completion alist of (LABEL . ENTRY) for harness MODES."
  (mapcar (lambda (entry)
            (cons (or (plist-get (cdr entry) :label) (car entry)) entry))
          modes))

(defun romacs-agent-chat-permission-mode (mode)
  "Switch this session to permission MODE among its harness's modes."
  (interactive
   (let* ((session (romacs-agent-menu--session))
          (modes (or (romacs-agent-modes session)
                     (user-error "%s offers no switchable modes" (romacs-agent-harness session))))
          (rows (romacs-agent-menu--mode-candidates modes))
          (current-kind (romacs-agent-mode-kind session))
          (default (car (cl-find-if (lambda (row) (eq (plist-get (cddr row) :kind) current-kind)) rows)))
          (table (lambda (string pred action)
                   (if (eq action 'metadata)
                       `(metadata
                         (display-sort-function . identity)
                         (annotation-function
                          . ,(lambda (cand)
                               (when-let* ((desc (plist-get (cddr (assoc cand rows)) :description)))
                                 (concat "  " (propertize desc 'face 'completions-annotations))))))
                     (complete-with-action action rows string pred))))
          (choice (completing-read "Permission mode: " table nil t nil nil default)))
     (list (car (cdr (assoc choice rows)))))
   romacs-agent-log-mode)
  (romacs-agent-set-mode (romacs-agent-menu--session) mode))

(defun romacs-agent-menu--mode-label ()
  "The mode entry: the session's current permission mode."
  (let* ((summary (romacs-agent-log--summary))
         (kind (and summary (romacs-agent-mode-kind-of
                             (romacs-agent-summary-harness summary)
                             (romacs-agent-summary-permission-mode summary)
                             (romacs-agent-summary-plan summary)))))
    (concat "Mode: " (propertize (if kind (symbol-name kind) "default") 'face 'bold))))

(defun romacs-agent-menu--thinking-label ()
  "The reasoning entry: how this chat shows agent thinking."
  (let ((mode (or romacs-agent-log--thinking-display romacs-agent-log-thinking-display)))
    (concat "Reasoning: " (propertize (pcase mode ('hide "hidden") (_ (symbol-name mode))) 'face 'bold))))

(defun romacs-agent-menu--waits-p ()
  "Whether something waits on the user here: a request the chat shows
still pending, ahead of its session's summary, or what the summary counts."
  (and romacs-agent-log--session
       (or (romacs-agent-log--pending)
           (when-let* ((summary (romacs-agent-log--summary)))
             (> (romacs-agent-summary-user-wait-count summary) 0)))))

(defun romacs-agent-menu--asks-p ()
  "Whether a request waits on the user here, not a plan offered alone:
what only a request takes (allowing for the session, denying, going to
it) is offered then."
  (and romacs-agent-log--session
       (or (romacs-agent-log--pending)
           (when-let* ((summary (romacs-agent-log--summary)))
             (memq (romacs-agent-summary-user-wait-kind summary) '(approval question))))))

(defun romacs-agent-chat-new ()
  "Start a new session, in this one's directory."
  (interactive nil romacs-agent-log-mode)
  (apply #'funcall-interactively #'romacs-agent-start
         (romacs-agent--start-arguments (file-name-as-directory (romacs-agent-cwd (romacs-agent-menu--session))))))

(defun romacs-agent-menu--effort-label ()
  "The effort entry: the effort running, its level when it follows the
model's default, and the effort to come if a switch under way changes it."
  (let* ((summary (romacs-agent-log--summary))
         (switch (and summary (romacs-agent-summary-pending-selection summary)))
         (now (propertize (or (and summary (romacs-agent-summary-effort summary))
                              (when-let* ((level (and summary (romacs-agent-summary-default-effort summary))))
                                (format "%s (default)" level))
                              "default")
                          'face 'bold))
         (next (and switch (propertize (or (plist-get switch :effort) "default") 'face 'bold))))
    (concat "Effort: " now (when (and next (not (equal now next))) (concat " → " next)))))

;;; What the chat does with its turns and files

(defun romacs-agent-menu--last-prompt (session)
  "The request id of SESSION's last prompt still in its conversation."
  (car (last (delq nil (mapcar #'romacs-agent--record-request
                               (romacs-agent--live-records (romacs-agent--journal-records session)))))))

(defun romacs-agent-chat-rollback (&optional last)
  "Take this session back to just before the turn at point (with a prefix
argument LAST, its last turn): its conversation, and its files when the
turn has a checkpoint.  Without one, offer the conversation alone.  Files
changed meanwhile by something else are named, and restored only when
you say so."
  (interactive "P" romacs-agent-log-mode)
  (let* ((session (romacs-agent-menu--session))
         (request (or (cond (last (romacs-agent-menu--last-prompt session))
                            ;; From the composer, only the last turn, asked for.
                            ((>= (point) romacs-agent-log--end)
                             (user-error (substitute-command-keys
                                          "Put point on a turn, or \\[universal-argument] for the last")))
                            (t (romacs-agent-log-turns-here)))
                      (user-error "No turn here")))
         (files (seq-find (lambda (c) (and (equal (car c) request) (eq (nth 1 c) 'start)))
                          (romacs-agent-diff--checkpoints session))))
    (unless (let ((turn (truncate-string-to-width (or (romacs-agent-log-turns-text request) "the last turn") 50 nil nil t)))
              (if files (y-or-n-p (format "Roll back to before %s, its conversation and its files? " turn))
                (y-or-n-p (format "No checkpoint of %s's files: roll back its conversation only? " turn))))
      (user-error "Not rolled back"))
    (cl-labels ((go (force)
                  (romacs-agent-rollback
                   session request
                   (lambda (outcome)
                     ;; Asked from the command loop, not from git's sentinel.
                     (run-at-time 0 nil
                                  (lambda ()
                                    (pcase outcome
                                      (`(:done ,n) (message "Rolled back %d turn%s" n (if (= n 1) "" "s")))
                                      (`(:clobbered ,names)
                                       (if (yes-or-no-p (format "Changed meanwhile by something else: %s.  Restore them anyway? "
                                                                (string-join names ", ")))
                                           (go t)
                                         (message "Not rolled back")))
                                      (`(:error ,why) (message "Not rolled back: %s" why))))))
                   :files (and files t) :force force)))
      (go nil))))

(defun romacs-agent-chat-diff (&optional all)
  "Show what the turn at point changed in the project (the last turn
from the composer) in a change view, in another window; with a prefix
argument ALL, what every turn of the session did."
  (interactive "P" romacs-agent-log-mode)
  (let ((session (romacs-agent-menu--session)))
    (romacs-agent-diff-turn session (unless all (or (and (< (point) romacs-agent-log--end) (romacs-agent-log-turns-here))
                                                    (romacs-agent-diff-current session)
                                                    (user-error "No turn yet"))))))

(defun romacs-agent-chat-cancel-resume ()
  "This session no longer resumes by itself when its limit resets."
  (interactive nil romacs-agent-log-mode)
  (romacs-agent-tools--cancel-resume (romacs-agent-menu--session) "cancelled by hand"))

(defun romacs-agent-menu--link (file)
  "Put a link to FILE at the composer's end, the chat's current."
  (romacs-agent-log--edit-draft
   (lambda ()
     (goto-char (point-max))
     (unless (or (= (point) romacs-agent-log--input) (memq (char-before) '(?\s ?\n))) (insert " "))
     (insert (romacs-agent-log-images-link file)))
   :show 'open))

(defun romacs-agent-chat-attach (&optional ask)
  "Link a file in the composer, [image](PATH) for an image: the agent
reads it where it is, and the chat shows it.  Interactively the
clipboard's image: the file it was copied from (a screenshot), else the
image saved once in `romacs-attach-save-directory'.  With a prefix
argument ASK, when the clipboard holds no image, or in a chat whose
session takes no commands from here, read a file name with image previews."
  (interactive "P" romacs-agent-log-mode)
  (if-let* ((type (and (not ask) (romacs-agent-log--commands-p) (romacs-attach-clipboard-image-type))))
      ;; At the composer's end, unless the draft is sent meanwhile.
      (when (romacs-agent-log--edit-draft
             (lambda () (romacs-agent-log-attach-paste type (point-max) t))
             :show 'open)
        (message "Attaching the clipboard's image..."))
    (let* ((romacs-complete-file-preview t)
           (cwd (and (romacs-agent-log--commands-p) (romacs-agent-cwd romacs-agent-log--session)))
           (dir (file-name-as-directory
                 (if (and cwd (not (file-remote-p cwd)) (file-directory-p cwd)) cwd default-directory))))
      (romacs-agent-menu--link (expand-file-name (read-file-name "Attach file: " dir nil t) dir)))))

(defun romacs-agent-menu--links-label ()
  "The view menu entry for Markdown link display."
  (concat "Links: " (propertize (if romacs-markdown-link-descriptive "descriptive" "literal") 'face 'bold)))

(keymap-popup-define romacs-agent-menu-map
  "Actions of an agent chat: what waits on you, the turn, what it runs on,
the session, the view."
  :popup-key "?"
  :exit-key "C-g"
  :description #'romacs-agent-menu--title
  :group ("Waits on you" :if #'romacs-agent-menu--waits-p)
  "y" ("Allow" romacs-agent-log-allow)
  "!" ("Allow for this session" romacs-agent-log-allow-always :if #'romacs-agent-menu--asks-p)
  "d" ("Deny" romacs-agent-log-deny :if #'romacs-agent-menu--asks-p)
  "j" ("Go to it" romacs-agent-log-next-ask :if #'romacs-agent-menu--asks-p)
  :group "Turn"
  "i" ("Interrupt" romacs-agent-log-interrupt :inapt-if (lambda () (not (romacs-agent-log--running-p))))
  "k" ("Interrupt, then send" romacs-agent-log-interrupt-and-send)
  "q" ("Send when the turn ends" romacs-agent-log-queue)
  "A" ("Attach clipboard image" romacs-agent-chat-attach :c-u "attach a file")
  "u" ("Roll back this turn" romacs-agent-chat-rollback :c-u "roll back the last turn"
       :inapt-if (lambda () (not (romacs-agent--harness-free-p romacs-agent-log--session))))
  "D" ("Diff this turn" romacs-agent-chat-diff :c-u "diff the session")
  :group ("Queued" :if (lambda () (and romacs-agent-log--session
                                       (romacs-agent-log-source-queue romacs-agent-log--source romacs-agent-log--session))))
  "Q" ("Edit the queued message here" romacs-agent-log-queue-edit :inapt-if #'romacs-agent-log-queue-cannot-edit-p)
  "X" ("Drop the queued message here" romacs-agent-log-queue-drop :inapt-if #'romacs-agent-log-queue-cannot-drop-p)
  "<" ("Send it sooner" romacs-agent-log-queue-sooner :inapt-if (lambda () (romacs-agent-log-queue-not-here-p -1)))
  ">" ("Send it later" romacs-agent-log-queue-later :inapt-if (lambda () (romacs-agent-log-queue-not-here-p 1)))
  :group ("Runs on" :if #'romacs-agent-log--commands-p)
  "m" (#'romacs-agent-menu--model-label romacs-agent-chat-switch)
  "E" (#'romacs-agent-menu--effort-label romacs-agent-chat-effort)
  "P" (#'romacs-agent-menu--mode-label romacs-agent-chat-permission-mode)
  "H" ("Switch harness or model" romacs-agent-chat-handoff)
  "N" ("Next account with room" romacs-agent-chat-next-account)
  "z" ("Cancel the resume at its limit's reset" romacs-agent-chat-cancel-resume
       :if (lambda () (and romacs-agent-log--session (romacs-agent-resume-time romacs-agent-log--session))))
  ;; No :if: a group whose rows are all empty is not drawn, and a digit
  ;; whose worker settled since says so rather than falling through.
  :group "Workers"
  "1" ((lambda () (romacs-agent-menu--worker-label 0)) romacs-agent-menu-open-worker)
  "2" ((lambda () (romacs-agent-menu--worker-label 1)) romacs-agent-menu-open-worker)
  "3" ((lambda () (romacs-agent-menu--worker-label 2)) romacs-agent-menu-open-worker)
  "4" ((lambda () (romacs-agent-menu--worker-label 3)) romacs-agent-menu-open-worker)
  "5" ((lambda () (romacs-agent-menu--worker-label 4)) romacs-agent-menu-open-worker)
  "6" ((lambda () (romacs-agent-menu--worker-label 5)) romacs-agent-menu-open-worker)
  "7" ((lambda () (romacs-agent-menu--worker-label 6)) romacs-agent-menu-open-worker)
  "8" ((lambda () (romacs-agent-menu--worker-label 7)) romacs-agent-menu-open-worker)
  "9" ((lambda () (romacs-agent-menu--worker-label 8)) romacs-agent-menu-open-worker)
  "t" ((lambda () (let ((n (length (romacs-agent-menu--thread-rows))))
                    (and (> n 0) (format "All %d threads" n))))
       romacs-agent-menu-threads)
  :row
  :group ("Session" :if #'romacs-agent-log--commands-p)
  "b" ("Agent board" romacs-agents)
  "n" ("New session" romacs-agent-chat-new)
  "R" ("Rename" romacs-agent-chat-rename)
  "f" ("Fork" romacs-agent-chat-fork)
  "F" ("Fresh conversation, briefed" romacs-agent-chat-renew)
  "r" ("Resume" romacs-agent-chat-resume :inapt-if #'romacs-agent-log--running-p)
  "x" ("Stop" romacs-agent-chat-stop)
  "s" ("Settle and close" romacs-agent-chat-settle)
  :group "View"
  "T" (#'romacs-agent-menu--thinking-label romacs-agent-log-toggle-thinking)
  "L" (#'romacs-agent-menu--links-label romacs-markdown-toggle-link-display)
  "l" ("Inspect or open link" romacs-agent-log-link :c-u "copy link destination")
  "e" ("Earlier turns" romacs-agent-log-earlier)
  "w" ("Copy the code block or entry at point" romacs-agent-log-copy))

(put 'romacs-agent-menu-map-popup 'command-modes '(romacs-agent-log-mode))

(provide 'romacs-agent-menu)
;;; romacs-agent-menu.el ends here

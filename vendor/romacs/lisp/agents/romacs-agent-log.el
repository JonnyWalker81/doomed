;;; romacs-agent-log.el --- An agent session's chat, as its log  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Top layer of the `romacs-agent-log' DAG
;; (core -> blocks -> render -> source -> draft -> log):
;; - `romacs-agent-log-core': faces, options, bare keymaps, state/structs,
;;   source generics, sealed writing, and deferred composer undo shifts.
;; - `romacs-agent-log-blocks': streaming, reasoning fold, tool/task blocks.
;; - `romacs-agent-log-render': approvals, event dispatch, separator/header/ticker.
;; - `romacs-agent-log-source': local source methods, replay, paging.
;; - `romacs-agent-log-draft': draft editing, submission, prompt recall.
;; - `romacs-agent-log': live-event adapter, chat lifecycle, desktop restore,
;;   interactive commands, keymap bindings, `romacs-agent-log-mode', and
;;   companion chat submodules.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-agent-log-core)
(require 'romacs-agent-log-blocks)
(require 'romacs-agent-log-render)
(require 'romacs-agent-log-source)
(require 'romacs-agent-log-draft)
(require 'romacs-agent-log-links)
(require 'romacs-agent)
(require 'romacs-agent-rows)
(require 'romacs-agent-store)
(require 'romacs-working)
(require 'romacs-agent-log-activity)
(require 'romacs-agent-log-attach)
(require 'romacs-agent-composer)
(require 'romacs-markdown)
(require 'romacs-markdown-code)

(defvar romacs-agent-ui-changed-hook)
(declare-function romacs-layer--root-frame "romacs-layer" ())
(declare-function romacs-agents "romacs-agent-board" ())
(declare-function romacs-agent-ui--summarize-children "romacs-agent-ui" (session))
(declare-function romacs-agent-menu--session "romacs-agent-menu" ())
(declare-function romacs-agent-log-source-queue "romacs-agent-log-queue" (source session))
(declare-function romacs-agent-log-tables-refit "romacs-agent-log-tables" (&rest _))
(declare-function romacs-agent-log-tables-refresh "romacs-agent-log-tables" ())
(declare-function romacs-agent-log-tables--cancel "romacs-agent-log-tables" ())
(declare-function romacs-agent-log-rounds-refresh "romacs-agent-log-rounds" ())

;;; Events

(defun romacs-agent-log--on-event (session event)
  "Draw SESSION's EVENT in its chat, once: a record drawn already is not.
Its header says what SESSION says after it, drawn or not, but in a chat
not filled yet while SESSION replays (`romacs-agent--replaying-p')."
  (when-let* ((buffer (gethash (romacs-agent-id session) romacs-agent-log--chats))
              ((buffer-live-p buffer)))
    (with-current-buffer buffer
      (cond (romacs-agent-log--filled (romacs-agent-log--draw-live session event))
            ;; Not drawn yet: its fill will draw this.  A copy a journal
            ;; is replayed into names the same chat, and says nothing here;
            ;; nor a replay, whose end's batch draws headers once.
            ((and (eq romacs-agent-log--session session) (not (romacs-agent--replaying-p session)))
             (romacs-agent-log--header-show))))))

(defun romacs-agent-log--draw-live (session event)
  "Draw SESSION's live EVENT in the current chat, once: a record drawn
already is not.  Each source's live events come here, and the header
says what the chat's session says after each."
  (let ((seq (plist-get event :seq)))
    (when (or (null seq) (> seq romacs-agent-log--seq))
      (unless (and (eq session romacs-agent-log--session)
                   (equal (romacs-agent-title session) romacs-agent-log--title))
        (setq romacs-agent-log--title (romacs-agent-title session))
        (romacs-agent-log--set-session session))
      (pcase (plist-get event :type)
        ('ring-reattach
         (when (> (or (plist-get event :host-seq) 0) romacs-agent-log--seq)
           (romacs-agent-log--refill-ring session)))
        (_ (romacs-agent-log-draw session event)))
      (romacs-agent-log--progress event)
      (when (and seq (plist-get event :last)) (setq romacs-agent-log--seq seq))
      (romacs-agent-composer-observe-event (current-buffer) session event)
      (romacs-agent-log--separator)
      (when (eq (car romacs-agent-log--state) 'working) (romacs-agent-log--tick-start)))
    (romacs-agent-log--header-show)))

(add-hook 'romacs-agent-event-functions #'romacs-agent-log--on-event)

(defun romacs-agent-log--progress (event)
  "Step the working thread on for EVENT when it is progress: a call begun
or ended, a line of its output, a message ended."
  (pcase (plist-get event :type)
    ((or 'tool 'message-end) (romacs-working-advance (current-buffer)))
    ;; A line of output each.
    ('tool-output (romacs-working-advance (current-buffer) (cl-count ?\n (or (plist-get event :text) ""))))))

;;; The chat

(defun romacs-agent-log--unregister-chat ()
  "Release this chat if it still owns its source's registration."
  (let ((chats (romacs-agent-log-source-chats romacs-agent-log--source))
        (id romacs-agent-log--session-id))
    (when (eq (gethash id chats) (current-buffer))
      (remhash id chats)
      (romacs-agent-log-source-close romacs-agent-log--source id))))

(defun romacs-agent-log-close-chat (id &optional source)
  "Kill the open chat buffer for session ID on SOURCE (default local), if any."
  (let ((buffer (gethash id (romacs-agent-log-source-chats (or source romacs-agent-log-local)))))
    (when (buffer-live-p buffer)
      (kill-buffer buffer))))

(defun romacs-agent-log-chat (session &optional later source)
  "SESSION's chat buffer, made when it has none, and drawn from its
records now, or with LATER when a window first shows it.  SOURCE is
where the chat reads and acts on SESSION, this editor by default
\(`romacs-agent-log--source')."
  (let* ((source (or source romacs-agent-log-local))
         (chats (romacs-agent-log-source-chats source))
         (buffer (gethash (romacs-agent-id session) chats)))
    (unless (buffer-live-p buffer)
      (setq buffer (generate-new-buffer (romacs-agent-log--buffer-name session)))
      (with-current-buffer buffer
        (romacs-agent-log-mode)
        (setq romacs-agent-log--source source)
        (unless (romacs-agent-log-source-restorable-p source)
          (setq-local desktop-save-buffer nil
                      warm-restart-left-out "another source's chat: open it again from its board"))
        (romacs-agent-log--set-session session)
        (setq romacs-agent-log--end (point-min-marker)
              romacs-agent-log--input (point-min-marker))
        (set-marker-insertion-type romacs-agent-log--end t)
        (romacs-agent-log--separator t)
        (romacs-working-show buffer buffer (romacs-agent-log--divider-marker) romacs-agent-log--thread-cols
                             (romacs-agent-log--work romacs-agent-log--state))
        (puthash (romacs-agent-id session) buffer chats)
        (add-hook 'kill-buffer-hook #'romacs-agent-log--unregister-chat nil t)
        (add-hook 'window-buffer-change-functions #'romacs-agent-log--shown nil t)))
    (unless later (with-current-buffer buffer (romacs-agent-log--ensure-filled)))
    buffer))

(defun romacs-agent-log--show-end (window)
  "WINDOW at the chat's end, its composer, on its bottom line."
  (with-selected-window window
    (goto-char (point-max))
    (recenter -1)))

(defun romacs-agent-log--ensure-filled ()
  "Draw the chat when it is not; non-nil when it drew it now."
  (unless romacs-agent-log--filled
    (romacs-agent-log-source-fill romacs-agent-log--source romacs-agent-log--session)
    (setq romacs-agent-log--filled t)
    (when (romacs-agent-log--commands-p)
      (romacs-agent-ui--summarize-children romacs-agent-log--session))
    (romacs-agent-log--separator t)
    (romacs-agent-log--activity-refresh)
    (romacs-agent-log--header-show)
    t))

(defun romacs-agent-log--shown (_window)
  "A window shows this chat: drawn now, when it was not, each window
showing it then at its end (a restored chat's windows are put back before
it is drawn), its header made again, and its clock going while its turn
runs."
  (when (romacs-agent-log--ensure-filled)
    (mapc #'romacs-agent-log--show-end (get-buffer-window-list nil nil t)))
  (romacs-agent-log--activity-refresh)
  (romacs-agent-log--header-show)
  (when (memq (romacs-agent-state romacs-agent-log--session) '(starting running waiting-approval))
    (romacs-agent-log--tick-start)))

(defun romacs-agent-log--headers-refresh ()
  "Make the header of every shown chat say what its session says now: run
after a batch of events remade sessions' states (their workers')."
  (dolist (window (window-list-1 nil 'nomini 'visible))
    (with-current-buffer (window-buffer window)
      (when (derived-mode-p 'romacs-agent-log-mode)
        (romacs-agent-log--activity-refresh)
        (romacs-agent-log--header-show)))))

(add-hook 'romacs-agent-ui-changed-hook #'romacs-agent-log--headers-refresh)

(defcustom romacs-agent-display-function #'pop-to-buffer-same-window
  "How an agent buffer is shown (a chat, a transcript, a call's output):
a function called with the buffer, which selects a window showing it.
The default takes the selected window, never another or a new one."
  :type 'function :group 'romacs-agent)

(defun romacs-agent-display (buffer &optional action)
  "Show agent BUFFER: as `pop-to-buffer' does with ACTION when given, else
by `romacs-agent-display-function'."
  (when (and (not action) (frame-parent (selected-frame)))
    (let ((win (and (fboundp 'romacs-agent-composer--anchor-window)
                    (romacs-agent-composer--anchor-window))))
      (select-frame-set-input-focus (romacs-layer--root-frame))
      (when win (select-window win))))
  (if action (pop-to-buffer buffer action) (funcall romacs-agent-display-function buffer)))

(defun romacs-agent-log-show (session &optional action source)
  "Show SESSION's chat (`romacs-agent-display' with ACTION); SOURCE's
session, this editor's by default."
  (let* ((buffer (romacs-agent-log-chat session nil source))
         (was-comp (and (not action)
                        (frame-parent (selected-frame))
                        (eq (window-buffer (selected-window))
                            (buffer-local-value 'romacs-agent-log--composer buffer))
                        (romacs-agent-composer-visible-p buffer))))
    (romacs-agent-display buffer action)
    (romacs-agent-log--show-end (selected-window))
    (romacs-agent-log-source-seen romacs-agent-log--source session)
    (when-let* ((win (and was-comp (romacs-agent-composer--window-for buffer))))
      (romacs-agent-composer-open buffer win))
    buffer))

(defun romacs-agent-show (session &optional action source)
  "Show SESSION's chat (`romacs-agent-display' with ACTION); SOURCE's
session, this editor's by default."
  (romacs-agent-log-show session action source))
;; A session outlives the editor in its supervisor: a restored chat
;; (desktop.el, warm-restart.el) carries which session it shows and the
;; composer's unsent text; its transcript is drawn from the records.
(defun romacs-agent-log--desktop-save (_dirname)
  "Return desktop save metadata for the current agent chat buffer."
  ;; A queued message in the composer to edit is no draft: it waits
  ;; where it was, as it was, for the next session.  Gone from the queue
  ;; meanwhile, the composer's text is all there is of it: a draft.
  (list :session (romacs-agent-id romacs-agent-log--session)
        :draft (if (and romacs-agent-log-queue--editing
                        (memq romacs-agent-log-queue--editing
                              (romacs-agent-log-source-queue romacs-agent-log--source romacs-agent-log--session)))
                   ""
                 (romacs-agent-log--draft-raw))))

(defun romacs-agent-log-desktop-restore (_file _name misc)
  "The chat of MISC's session with its draft, drawn when a window first
shows it through the real session (log pages plus ring), never a SQLite row."
  (when-let* ((id (plist-get misc :session))
              (session (or (romacs-agent-loaded id) (romacs-agent-get id)))
              (buffer (romacs-agent-log-chat session t)))
    (with-current-buffer buffer
      ;; A chat sending its draft has one already: the one it sends.
      (let ((draft (or (plist-get misc :draft) "")))
        (unless (or romacs-agent-log--sending (string-empty-p draft))
          (romacs-agent-log--edit-draft
           (lambda () (save-excursion (goto-char (point-max)) (insert draft))))
          (when romacs-agent-log--floating
            (romacs-agent-composer-sync-pill (current-buffer))))))
    buffer))

(defvar desktop-buffer-mode-handlers)
(defvar warm-restart-left-out)
(add-to-list 'desktop-buffer-mode-handlers '(romacs-agent-log-mode . romacs-agent-log-desktop-restore))
;; A desktop or warm-restart image saved before the old chat view went
;; names its mode: its session and draft come back in this chat.
(define-obsolete-function-alias 'romacs-agent-chat-mode #'romacs-agent-log-mode "0.0.21")
(add-to-list 'desktop-buffer-mode-handlers '(romacs-agent-chat-mode . romacs-agent-log-desktop-restore))

;;; Commands

(defun romacs-agent-log-send ()
  "On the transcript, open the entry at point.
Past the transcript, open the floating composer when floating, else send
the inline composer's text (`romacs-agent-log-steer')."
  (interactive nil romacs-agent-log-mode)
  (cond ((< (point) romacs-agent-log--input) (romacs-agent-log-open))
        (romacs-agent-log--floating (romacs-agent-composer-open (current-buffer) (selected-window)))
        (t (romacs-agent-log-steer))))

(defun romacs-agent-log-steer ()
  "Send the composer's text now, wherever point is: into the turn under
way, when one runs."
  (interactive nil romacs-agent-log-mode)
  (romacs-agent-log--submit 'send))

(defun romacs-agent-log-queue ()
  "Send the composer's text once the turn under way ends."
  (interactive nil romacs-agent-log-mode)
  (romacs-agent-log--submit 'queue))

(defun romacs-agent-log-interrupt ()
  "Interrupt the turn under way."
  (interactive nil romacs-agent-log-mode)
  (romacs-agent-log--act #'romacs-agent-log-source-interrupt))

(defun romacs-agent-log-interrupt-and-send ()
  "Interrupt the turn under way; the composer's text is sent once it ends.
With no text, only the interrupt goes (`romacs-agent-log-interrupt')."
  (interactive nil romacs-agent-log-mode)
  (if (string-empty-p (romacs-agent-log--draft))
      (romacs-agent-log-interrupt)
    (romacs-agent-log--submit 'interrupt)))

(defun romacs-agent-log--ask-here ()
  "The approval to answer: the one at point, else the oldest pending; its
block is shown, and it is checked the session still waits on it."
  (let* ((at (get-text-property (point) 'romacs-agent-log-request))
         (pending (romacs-agent-log--pending))
         (ask (if at (cl-find at pending :key #'romacs-agent-log-ask-id :test #'equal) (car pending))))
    (unless ask (user-error (if at "That request is answered" "Nothing waits on you")))
    ;; Shown where it is asked: point at it says which is answered.  One
    ;; outside what a narrowed chat shows is not answered blind.
    (unless at
      (unless (<= (point-min) (romacs-agent-log-ask-start ask) (point-max))
        (user-error "What waits on you is outside what the chat shows: widen it"))
      (goto-char (romacs-agent-log-ask-start ask)))
    (romacs-agent-log-ask-id ask)))

(defun romacs-agent-log-allow (&optional always)
  "Allow the request at point, else the oldest pending; with ALWAYS, for
the session.  Questions open their answering layer."
  (interactive nil romacs-agent-log-mode)
  (if (and (not always) (not (romacs-agent-log--pending)) (romacs-agent-log--proceed-offered))
      ;; Nothing asked, a plan offered (a harness whose plan is no
      ;; request): allowing is proceeding with it.
      (romacs-agent-log-proceed)
    (romacs-agent-log--allow-ask always)))

(defun romacs-agent-log--allow-ask (always)
  "Allow the request at point, else the oldest pending; with ALWAYS, for
the session."
  (let* ((id (romacs-agent-log--ask-here))
         (questions (get-text-property (point) 'romacs-agent-log-questions)))
    (cond (questions (romacs-agent-log--act #'romacs-agent-log-source-ask id questions))
          ;; A plan is proceeded with, or not: no rule for the session.
          ((and always (get-text-property (point) 'romacs-agent-log-plan))
           (user-error (substitute-command-keys
                        "A plan is proceeded with once: \\[romacs-agent-log-allow] proceeds")))
          (t (romacs-agent-log--act #'romacs-agent-log-source-respond id (if always (list :always t) t) nil)))))

(defun romacs-agent-log-allow-always ()
  "Allow the request at point, else the oldest pending, for the session."
  (interactive nil romacs-agent-log-mode)
  (romacs-agent-log-allow t))

(defun romacs-agent-log-deny (reason)
  "Deny the request at point, else the oldest pending, telling the agent
REASON when given."
  (interactive (list (read-string "Deny, telling the agent (RET: nothing): ")) romacs-agent-log-mode)
  (let ((id (romacs-agent-log--ask-here)))
    (romacs-agent-log--act #'romacs-agent-log-source-respond id nil (and (not (string-empty-p reason)) reason))))

(defun romacs-agent-log-next-ask ()
  "Go to the next approval that waits on you, round them all."
  (interactive nil romacs-agent-log-mode)
  (let* ((pending (romacs-agent-log--pending))
         (next (or (cl-find-if (lambda (ask) (> (romacs-agent-log-ask-start ask) (point))) pending) (car pending))))
    (unless next (user-error "Nothing waits on you"))
    (goto-char (romacs-agent-log-ask-start next))
    (recenter)))

(defun romacs-agent-log--entry-hidden-p (pos)
  "Whether the entry at POS is hidden reasoning."
  (and (get-text-property pos 'romacs-agent-log-thinking) (invisible-p pos)))

(defun romacs-agent-log--move (n)
  "Move to the Nth visible entry from point (back when N is negative)."
  (let ((pos (point)))
    (dotimes (_ (abs n))
      (setq pos (if (> n 0)
                    (let ((next (next-single-property-change pos 'romacs-agent-log-entry)))
                      (while (and next (or (not (get-text-property next 'romacs-agent-log-entry))
                                           (romacs-agent-log--entry-hidden-p next)))
                        (setq next (next-single-property-change next 'romacs-agent-log-entry)))
                      (or next pos))
                  (let ((prev (previous-single-property-change pos 'romacs-agent-log-entry)))
                    (while (and prev (> prev (point-min))
                                (or (not (get-text-property prev 'romacs-agent-log-entry))
                                    (romacs-agent-log--entry-hidden-p prev)))
                      (setq prev (previous-single-property-change prev 'romacs-agent-log-entry)))
                    (if (and prev (get-text-property prev 'romacs-agent-log-entry)
                             (not (romacs-agent-log--entry-hidden-p prev)))
                        prev pos)))))
    (goto-char (min pos romacs-agent-log--end))))

(defun romacs-agent-log-next (n)
  "Move to the next entry; with N, the Nth."
  (interactive "p" romacs-agent-log-mode)
  (romacs-agent-log--move n))

(defun romacs-agent-log-previous (n)
  "Move to the previous entry; with N, the Nth."
  (interactive "p" romacs-agent-log-mode)
  (romacs-agent-log--move (- n)))

(defun romacs-agent-log--move-kind (kind n)
  "Move to the Nth entry of KIND from point (back when N is negative)."
  (let ((pos (point)) (forward (> n 0)))
    (dotimes (_ (abs n))
      (let ((found nil))
        (while (and (not found)
                    (let ((next (if forward
                                    (next-single-property-change pos 'romacs-agent-log-entry nil romacs-agent-log--end)
                                  (previous-single-property-change pos 'romacs-agent-log-entry nil (point-min)))))
                      (and (/= next pos) (setq pos next))))
          (setq found (eq (get-text-property pos 'romacs-agent-log-entry) kind)))
        (unless found (user-error "No more prompts"))))
    (goto-char pos)))

(defun romacs-agent-log-next-prompt (n)
  "Move to the next prompt; with N, the Nth."
  (interactive "p" romacs-agent-log-mode)
  (romacs-agent-log--move-kind 'prompt n))

(defun romacs-agent-log-previous-prompt (n)
  "Move to the previous prompt; with N, the Nth."
  (interactive "p" romacs-agent-log-mode)
  (romacs-agent-log--move-kind 'prompt (- n)))

(defun romacs-agent-log--open-delegated-thread (id)
  "Open the delegated thread with ID in this window."
  (if-let* ((child (romacs-agent-get id)))
      (romacs-agent-show child)
    (user-error "That delegated thread is no longer available")))

(defun romacs-agent-log-copy-job-unit ()
  "Copy the full unit name from the watched job row at point."
  (interactive nil romacs-agent-log-mode)
  (if-let* ((unit (get-text-property (point) 'romacs-agent-log-job-unit)))
      (progn (kill-new unit) (message "%s" unit))
    (user-error "No watched job at point")))

(defun romacs-agent-log--thinking-bounds (pos)
  "Return (BEG . END) of the single reasoning block around POS, or nil."
  (when (get-text-property pos 'romacs-agent-log-thinking)
    (let* ((limit (marker-position romacs-agent-log--end))
           (run-beg (if (and (> pos (point-min)) (get-text-property (1- pos) 'romacs-agent-log-thinking))
                        (previous-single-property-change pos 'romacs-agent-log-thinking nil (point-min))
                      pos))
           (run-end (next-single-property-change pos 'romacs-agent-log-thinking nil limit))
           (beg pos))
      (while (and (> beg run-beg) (not (eq (get-text-property beg 'romacs-agent-log-entry) 'thinking)))
        (let ((prev (previous-single-property-change beg 'romacs-agent-log-entry nil run-beg)))
          (setq beg (if (and (> prev run-beg) (eq (get-text-property (1- prev) 'romacs-agent-log-entry) 'thinking))
                        (1- prev) prev))))
      (let* ((next-entry (next-single-property-change (min (1+ beg) run-end) 'romacs-agent-log-entry nil run-end))
             (end (if (and next-entry (< next-entry run-end)
                           (eq (get-text-property next-entry 'romacs-agent-log-entry) 'thinking))
                      next-entry run-end)))
        (cons beg end)))))

(defun romacs-agent-log--toggle-thinking-here ()
  "Expand or collapse the reasoning block at point inline."
  (pcase-let* ((`(,beg . ,end) (or (romacs-agent-log--thinking-bounds (point))
                                   (user-error "No reasoning block here")))
               (tail-beg (text-property-any beg end 'romacs-agent-log-thinking-tail t))
               (tail-end (and tail-beg (next-single-property-change tail-beg 'romacs-agent-log-thinking-tail nil end))))
    (unless tail-beg (user-error "This reasoning block is already shown in full"))
    (let ((collapsed (invisible-p tail-beg)))
      (romacs-agent-log--ensure-thinking-display)
      (unless collapsed
        (add-to-invisibility-spec '(romacs-agent-log-thinking-collapsed . t)))
      (romacs-agent-log--writing
        (put-text-property tail-beg tail-end 'invisible
                           (if collapsed romacs-agent-log--thinking-preview-invis
                             romacs-agent-log--thinking-collapsed-invis)))
      (setq romacs-agent-log--thinking-overrides t)
      (when (and (not collapsed) (> (point) tail-beg)) (goto-char beg)))))

(defun romacs-agent-log--reset-thinking-overrides ()
  "Restore every inline-toggled reasoning tail to follow the buffer's display."
  (when (and romacs-agent-log--thinking-overrides (markerp romacs-agent-log--end))
    (let ((pos (point-min)) (limit (marker-position romacs-agent-log--end)))
      (romacs-agent-log--writing
        (while (setq pos (text-property-any pos limit 'romacs-agent-log-thinking-tail t))
          (let ((end (next-single-property-change pos 'romacs-agent-log-thinking-tail nil limit)))
            (put-text-property pos end 'invisible romacs-agent-log--thinking-tail-invis)
            (setq pos end)))))
    (remove-from-invisibility-spec '(romacs-agent-log-thinking-collapsed . t))
    (setq romacs-agent-log--thinking-overrides nil)))

(defun romacs-agent-log-toggle-thinking (&optional mode)
  "Cycle this chat's reasoning display between `summary', `full' and `hide'.
When MODE is one of those symbols, set it directly."
  (interactive nil romacs-agent-log-mode)
  (unless (derived-mode-p 'romacs-agent-log-mode)
    (user-error "Not in an agent chat buffer"))
  (let* ((current (or romacs-agent-log--thinking-display romacs-agent-log-thinking-display))
         (next (if (memq mode '(summary full hide)) mode
                 (pcase current ('summary 'full) ('full 'hide) (_ 'summary)))))
    (setq romacs-agent-log--thinking-display next)
    (romacs-agent-log--reset-thinking-overrides)
    (romacs-agent-log--apply-thinking-display)
    (message "Reasoning: %s" (pcase next ('hide "hidden") (_ (symbol-name next))))))

(defun romacs-agent-log-open-journal (session)
  "Open a read-only journal view of SESSION's recorded turns."
  (let* ((session (romacs-agent-log--loaded session))
         (name (format "*agent journal: %s*" (or (romacs-agent-title session) (romacs-agent-id session))))
         (buffer (get-buffer-create name)))
    (with-current-buffer buffer
      (let ((inhibit-read-only t))
        (erase-buffer)
        (romacs-agent-log-mode)
        (setq-local desktop-save-buffer nil)
        (setq romacs-agent-log--session session
              romacs-agent-log--source romacs-agent-log-local
              romacs-agent-log--end (copy-marker (point-min) t)
              romacs-agent-log--input (copy-marker (point-max) t)
              romacs-agent-log--blocks (make-hash-table :test #'equal)
              romacs-agent-log--subagents nil
              romacs-agent-log--filled t)
        (let ((from (romacs-agent-tail-start session romacs-agent-log-turns romacs-agent-log-records)))
          (setq romacs-agent-log--from from)
          (when from
            (insert (romacs-agent-log--earlier-line from)))
          (romacs-agent-log--replay session from nil))
        (when (= (point-min) (marker-position romacs-agent-log--end))
          (romacs-agent-log--note nil "no journal records for this session"))
        (goto-char (point-min)))
      (setq buffer-read-only t))
    (romacs-agent-display buffer)
    buffer))

(defun romacs-agent-log-open ()
  "Open the thread, earlier turns, journal view, reasoning, tool, or link at point."
  (interactive nil romacs-agent-log-mode)
  (cond ((get-text-property (point) 'romacs-agent-log-delegated-thread)
         (romacs-agent-log--open-delegated-thread (get-text-property (point) 'romacs-agent-log-delegated-thread)))
        ((get-text-property (point) 'romacs-agent-log-earlier) (romacs-agent-log-earlier))
        ((get-text-property (point) 'romacs-agent-log-journal)
         (romacs-agent-log-open-journal romacs-agent-log--session))
        ((get-text-property (point) 'romacs-agent-log-thinking) (romacs-agent-log--toggle-thinking-here))
        ((romacs-agent-log-links-open-at (point)))
        ((get-text-property (point) 'romacs-agent-log-full)
         (let ((full (get-text-property (point) 'romacs-agent-log-full))
               (tool (get-text-property (point) 'romacs-agent-log-tool))
               (title (string-trim (buffer-substring-no-properties (line-beginning-position) (line-end-position)))))
           (with-current-buffer (get-buffer-create "*agent output*")
             (let ((inhibit-read-only t))
               (erase-buffer)
               (insert title "\n")
               (when-let* ((details (and tool (romacs-agent-rows-details tool (car full) (cdr full)))))
                 (insert "\n" details "\n"))
               (when (car full) (insert "\nInput:\n" (romacs-agent-log--json (car full)) "\n"))
               (when (cdr full) (insert "\nOutput:\n" (cdr full) "\n"))
               (goto-char (point-min)))
             (view-mode 1)
             (romacs-agent-display (current-buffer)))))
        (t (user-error "Nothing to open here"))))

(defun romacs-agent-log--follow-conversation (dest)
  "Open a `conversation://ID' link inside Romacs if ID names a known session."
  (when (string-prefix-p "conversation://" dest)
    (let* ((id (substring dest (length "conversation://")))
           (session (or (romacs-agent-get id)
                        (user-error "Unknown conversation: %s" id))))
      (romacs-agent-show session)
      t)))

(setq romacs-agent-log-links--open-command 'romacs-agent-log-open)
(add-hook 'romacs-markdown-follow-link-functions #'romacs-agent-log--follow-conversation)

(defun romacs-agent-log--code-at (pos)
  "The fenced code block of the entry at POS that holds POS, as
`romacs-markdown-code-at' gives it, or nil."
  (when (< pos romacs-agent-log--end)
    (pcase-let ((`(,start . ,end) (romacs-agent-log--entry-at pos)))
      (romacs-markdown-code-at pos start end))))

(defun romacs-agent-log-copy ()
  "Copy the code of the code block at point, without its fences; else
the entry at point."
  (interactive nil romacs-agent-log-mode)
  (if-let* ((code (romacs-agent-log--code-at (point))))
      (progn (kill-new (romacs-markdown-code-text code))
             (message "Copied the code"))
    (pcase-let ((`(,start . ,end) (romacs-agent-log--entry-at (point))))
      ;; Its text, its bars and other decoration left out.
      (kill-new (string-trim (substring-no-properties (romacs-agent-log--undecorated (buffer-substring start end)))))
      (message "Copied"))))

(defun romacs-agent-log-open-code ()
  "Open the code of the code block at point in a new buffer of its
language's mode: a copy to work on, never written back to the chat."
  (interactive nil romacs-agent-log-mode)
  (romacs-markdown-code-open (or (romacs-agent-log--code-at (point)) (user-error "No code block at point"))))

(defun romacs-agent-log-type (n)
  "Type the key's character N times into the composer.
With the floating composer active, opens it and inserts there; in inline
mode, jumps to the composer end when point is on the transcript."
  (interactive "p" romacs-agent-log-mode)
  (if romacs-agent-log--floating
      (romacs-agent-composer-open (current-buffer) (selected-window)
                                  (and (characterp last-command-event)
                                       (make-string n last-command-event)))
    (unless (and (markerp romacs-agent-log--input) (>= (point) romacs-agent-log--input))
      (goto-char (point-max)))
    (self-insert-command n)))

(defun romacs-agent-log-yank-to-composer (&optional arg)
  "Yank into the composer, opening the floating composer when active."
  (interactive "P" romacs-agent-log-mode)
  (if romacs-agent-log--floating
      (let ((chat (current-buffer)))
        (romacs-agent-composer-open chat (selected-window))
        (with-current-buffer (romacs-agent-composer-buffer chat)
          (goto-char (point-max))
          (romacs-agent-log-attach-yank arg)))
    (romacs-agent-log-attach-yank arg)))

(defun romacs-agent-log-composer ()
  "Go to or open the composer."
  (interactive nil romacs-agent-log-mode)
  (if romacs-agent-log--floating
      (romacs-agent-composer-open (current-buffer) (selected-window))
    (goto-char (point-max))))

(defun romacs-agent-log-proceed (&optional seq)
  "Proceed with the plan the chat's session offers, the one of event SEQ:
interactively the plan at point, else the one offered now.  Its session
leaves plan mode, back in the mode it had, and the next message carries
it out."
  (interactive (list (get-text-property (point) 'romacs-agent-log-proceed)) romacs-agent-log-mode)
  (romacs-agent-proceed (romacs-agent-id (romacs-agent-menu--session))
                        (or seq (romacs-agent-log--proceed-offered) (user-error "No plan to proceed with")))
  (save-restriction (widen) (romacs-agent-log--separator))
  (romacs-agent-log--header-show))

;;; Keys and mode

(dolist (binding
         '(("<remap> <self-insert-command>" . romacs-agent-log-type)
           ("<remap> <yank>" . romacs-agent-log-yank-to-composer)
           ("SPC" . scroll-up-command)
           ("DEL" . scroll-down-command)
           ("?" . romacs-agent-menu-map-popup)
           ("n" . romacs-agent-log-next)
           ("p" . romacs-agent-log-previous)
           ("M-n" . romacs-agent-log-next-prompt)
           ("M-p" . romacs-agent-log-previous-prompt)
           ("RET" . romacs-agent-log-open)
           ("TAB" . forward-button)
           ("C-c C-u" . romacs-agent-log-copy-job-unit)
           ("w" . romacs-agent-log-copy)
           ("C-c '" . romacs-agent-log-open-code)
           ("l" . romacs-agent-log-link)
           ("L" . romacs-markdown-toggle-link-display)
           ("T" . romacs-agent-log-toggle-thinking)
           ("e" . romacs-agent-log-earlier)
           ("u" . romacs-agent-chat-rollback)
           ("D" . romacs-agent-chat-diff)
           ("g" . romacs-agent-log-composer)))
  (keymap-set romacs-agent-log-transcript-map (car binding) (cdr binding)))

(keymap-set romacs-agent-log-plan-map "y" #'romacs-agent-log-proceed)

(dolist (binding
         '(("y" . romacs-agent-log-allow)
           ("!" . romacs-agent-log-allow-always)
           ("d" . romacs-agent-log-deny)))
  (keymap-set romacs-agent-log-ask-map (car binding) (cdr binding)))

(dolist (binding
         `(("RET" . romacs-agent-log-send)
           ("DEL" . romacs-agent-log-attach-delete-backward)
           ("<remap> <self-insert-command>" . (menu-item "" romacs-agent-log-type
                                                         :filter ,(lambda (cmd) (and romacs-agent-log--floating cmd))))
           ("<remap> <yank>" . romacs-agent-log-yank-to-composer)
           ("C-j" . newline)
           ("S-<return>" . newline)
           ("C-c C-c" . romacs-agent-log-interrupt)
           ("C-c C-i" . romacs-agent-log-interrupt)
           ("C-c C-k" . romacs-agent-log-interrupt-and-send)
           ("C-c C-q" . romacs-agent-log-queue)
           ("C-c C-s" . romacs-agent-log-steer)
           ("C-c C-a" . romacs-agent-chat-attach)
           ("C-c C-y" . romacs-agent-log-allow)
           ("C-c C-d" . romacs-agent-log-deny)
           ("C-c C-p" . romacs-agent-log-next-ask)
           ("C-c C-n" . romacs-agent-chat-new)
           ("C-c C-r" . romacs-agent-chat-rename)
           ("C-c C-e" . romacs-agent-chat-effort)
           ("C-c C-m" . romacs-agent-chat-switch)
           ("C-c C-j" . romacs-agent-log-composer)
           ("C-c C-l" . romacs-agent-log-link)
           ("C-c C-b" . romacs-agents)
           ("C-c C-t" . romacs-agents)
           ("C-c ?" . romacs-mode-menu)
           ("C-c C-/" . describe-mode)
           ("M-p" . romacs-agent-log-history-previous)
           ("M-n" . romacs-agent-log-history-next)))
  (keymap-set romacs-agent-log-mode-map (car binding) (cdr binding)))

(declare-function romacs-mode-menu-register "romacs-mode-menu" (mode target))

(with-eval-after-load 'romacs-mode-menu
  (romacs-mode-menu-register 'romacs-agent-log-mode
                             '(romacs-agent-menu . romacs-agent-menu-map)))

(define-derived-mode romacs-agent-log-mode fundamental-mode "Agent"
  "An agent session's chat: its transcript, and below, the composer.
\\{romacs-agent-log-mode-map}
On the transcript's text:
\\{romacs-agent-log-transcript-map}"
  :interactive nil
  (setq-local truncate-lines nil word-wrap t
              romacs-agent-log--floating (romacs-agent-composer-active-p))
  ;; Floating mode keeps the chat buffer a pure read-only transcript so
  ;; stray keys (C-j, S-RET, quoted-insert) never insert past `--input'.
  (when romacs-agent-log--floating (setq-local buffer-read-only t))
  ;; A reply's Markdown marks read as their faces (romacs-agent-log-faces.el).
  (add-to-invisibility-spec 'romacs-markdown-markup)
  (setq-local romacs-markdown-link-at-point-function #'romacs-agent-log-links-at)
  (romacs-markdown-setup-link-display)
  (add-hook 'romacs-markdown-link-display-hook #'romacs-agent-log-tables-refresh nil t)
  (add-hook 'romacs-markdown-link-display-hook #'romacs-agent-log-rounds-refresh nil t)
  (setq-local romacs-agent-log--thinking-display romacs-agent-log-thinking-display
              romacs-agent-log--thinking-applied nil)
  (setq-local scroll-conservatively 101)
  (setq-local header-line-format "")
  (setq-local desktop-save-buffer #'romacs-agent-log--desktop-save)
  (setq-local pending-undo-list nil undo-in-region nil)
  ;; A quote's bar is decoration: never in what one copies.
  (add-function :filter-return (local 'filter-buffer-substring-function) #'romacs-agent-log--undecorated)
  (add-hook 'window-size-change-functions #'romacs-agent-log-tables-refit nil t)
  ;; A narrower pane can leave the chat without resizing any pane still in it.
  (add-hook 'window-configuration-change-hook #'romacs-agent-log-tables-refit nil t)
  (add-hook 'kill-buffer-hook #'romacs-agent-log-tables--cancel nil t)
  (add-hook 'change-major-mode-hook #'romacs-agent-log-tables--cancel nil t)
  (romacs-agent-log-attach-setup)
  (add-hook 'after-change-functions #'romacs-agent-log--composer-plain nil t)
  (add-hook 'after-change-functions #'romacs-agent-log--draft-emptied nil t))

(setq romacs-agent-log-page-init-function #'romacs-agent-log-mode)

(provide 'romacs-agent-log)
;; Its turns' place in the transcript, which needs it loaded.
(require 'romacs-agent-log-turns)
;; Its replies' faces as they stream.
(require 'romacs-agent-log-faces)
(require 'romacs-agent-log-tables)
(require 'romacs-agent-log-attach)
;; Its rounds, told at a glance.
(require 'romacs-agent-log-rounds)
(require 'romacs-agent-log-queue)
;;; romacs-agent-log.el ends here

;;; romacs-term-attention.el --- Unified terminal attention and smart notifications -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Tracks per-terminal attention state (`working', `blocked', `done',
;; `error' or nil for seen `idle') across live `romacs-term' buffers.
;; Background completion (`working' -> `idle'/`done', OSC 133;D command
;; finish, or OSC 9/99 notification) marks unseen `done' and optionally
;; notifies, suppressing noise when the terminal is in the selected
;; window.  Selecting a window showing the terminal clears unseen `done'
;; back to idle while preserving `blocked' and `error' until replaced.
;; Provides `romacs-term-attention-next' and `romacs-term-attention-list'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-term)
(require 'romacs-term-events)
(require 'romacs-list)
(require 'romacs-key-hint)

(declare-function notifications-notify "notifications" (&rest params))

(defgroup romacs-term-attention nil
  "Attention tracking and notifications for Romacs terminals."
  :group 'terminals)

(defcustom romacs-term-attention-notify t
  "Non-nil emits notifications for background terminal attention transitions.
Notifications are suppressed when the terminal buffer is already shown in
the selected window."
  :type 'boolean
  :group 'romacs-term-attention)

(defcustom romacs-term-attention-desktop-notify nil
  "Non-nil also forwards background terminal alerts to `notifications-notify'.
Ignored in batch (`noninteractive') sessions."
  :type 'boolean
  :group 'romacs-term-attention)

(defcustom romacs-term-attention-notify-function #'romacs-term-attention-default-notify
  "Function called with (ENTRY TITLE BODY) to deliver a terminal notification.
Set to nil to disable delivery even when `romacs-term-attention-notify'
is non-nil."
  :type '(choice (const :tag "None" nil) function)
  :group 'romacs-term-attention)

(defface romacs-term-attention-name
  '((t :inherit bold))
  "Face for terminal buffer names in attention lists and alerts."
  :group 'romacs-term-attention)

(defface romacs-term-attention-detail
  '((t :inherit shadow))
  "Face for secondary detail text in attention lists and alerts."
  :group 'romacs-term-attention)

(defface romacs-term-attention-idle
  '((t :inherit shadow))
  "Face for idle terminal status badges in `romacs-term-attention-mode'."
  :group 'romacs-term-attention)

(defconst romacs-term-attention-buffer-name "*romacs-term-attention*"
  "Buffer name for the terminal attention dashboard.")

(defvar-local romacs-term-attention-state nil
  "Current attention state of this terminal buffer.
One of nil (seen idle), `working', `blocked', `done' (unseen completed
work) or `error'.")

(defvar-local romacs-term-attention--unseen-note nil
  "Unseen background OSC 9/99 notification as (TITLE . BODY), or nil.")

(defvar romacs-term-attention-change-functions nil
  "Abnormal hook run with (OLD NEW) when `romacs-term-attention-state' changes.")

(defvar romacs-term-attention--dying-buffer nil
  "Terminal buffer currently being closed or killed, excluded from entries.")

;;;; Pure state transitions and ranking

(defun romacs-term-attention--urgency (state)
  "Return numeric sort rank for attention STATE (lower is more urgent)."
  (pcase state
    ('blocked 0)
    ('error 1)
    ('done 2)
    ('working 3)
    (_ 4)))

(defun romacs-term-attention--state-face (state)
  "Return the named face for attention STATE."
  (pcase state
    ('blocked 'romacs-term-status-blocked)
    ('error 'romacs-term-status-error)
    ('done 'romacs-term-status-done)
    ('working 'romacs-term-status-working)
    (_ 'romacs-term-attention-idle)))

(defun romacs-term-attention--status-next (current old-state new-state focused)
  "Return next attention state from CURRENT on OLD-STATE -> NEW-STATE.
FOCUSED is non-nil when the terminal buffer is in the selected window."
  (pcase new-state
    ('blocked 'blocked)
    ('error 'error)
    ('working 'working)
    ('done (if focused nil 'done))
    (_ (cond ((and (not focused) (or (eq old-state 'working) (eq current 'working))) 'done)
             ((and (not focused) (eq current 'done)) 'done)
             (t nil)))))

(defun romacs-term-attention--command-next (current focused)
  "Return next attention state from CURRENT when a command finishes.
FOCUSED is non-nil when the terminal buffer is in the selected window."
  (cond ((memq current '(blocked error)) current)
        (focused nil)
        (t 'done)))

(defun romacs-term-attention--note-next (current focused)
  "Return next attention state from CURRENT on an OSC 9/99 notification.
FOCUSED is non-nil when the terminal buffer is in the selected window."
  (cond ((memq current '(blocked error)) current)
        (focused current)
        (t 'done)))

(defun romacs-term-attention--focus-next (current)
  "Return next attention state from CURRENT when the user focuses the terminal.
Clears unseen `done' to nil while keeping `blocked', `error' and `working'."
  (if (eq current 'done) nil current))

(defun romacs-term-attention--should-notify-status-p (prev-attention old-state next-state focused)
  "Return non-nil when transitioning to NEXT-STATE should trigger an alert.
Notifies only on background transitions from `working' (recorded in
PREV-ATTENTION or OLD-STATE) into `blocked', `done' or `error'."
  (and (not focused)
       (or (eq prev-attention 'working) (eq old-state 'working))
       (memq next-state '(blocked done error))
       t))

(defun romacs-term-attention-effective-state (attention status progress)
  "Return effective entry state symbol from ATTENTION, STATUS and PROGRESS."
  (or attention
      (let ((reported (plist-get status :state)))
        (cond ((memq reported '(blocked error working)) reported)
              ((eq (plist-get progress :state) 'error) 'error)
              (progress 'working)
              (t 'idle)))))

(defun romacs-term-attention--sort-entries (entries)
  "Return a copy of ENTRIES sorted by urgency, then buffer name."
  (sort (copy-sequence entries)
        (lambda (a b)
          (let ((ua (romacs-term-attention--urgency (plist-get a :state)))
                (ub (romacs-term-attention--urgency (plist-get b :state))))
            (if (/= ua ub)
                (< ua ub)
              (string< (or (plist-get a :name) "") (or (plist-get b :name) "")))))))

(defun romacs-term-attention--needs-attention-p (entry)
  "Return non-nil when ENTRY has an urgent or unseen attention state."
  (and (memq (plist-get entry :state) '(blocked error done)) t))

(defun romacs-term-attention--pick-next (entries current-buffer)
  "Return the next urgent entry from ENTRIES after CURRENT-BUFFER, or nil."
  (let ((urgent (cl-remove-if-not #'romacs-term-attention--needs-attention-p entries)))
    (when urgent
      (let ((tail (cl-member current-buffer urgent :key (lambda (e) (plist-get e :buffer)))))
        (or (cadr tail) (car urgent))))))

;;;; Buffer inspection and entry collection

(defun romacs-term-attention-focused-p (buffer)
  "Return non-nil when BUFFER is currently displayed in the selected window."
  (let ((win (selected-window)))
    (and (window-live-p win) (eq (window-buffer win) buffer))))

(defun romacs-term-attention-terminal-p (buffer)
  "Return non-nil when BUFFER is a live `romacs-term' buffer."
  (and (buffer-live-p buffer)
       (not (eq buffer romacs-term-attention--dying-buffer))
       (with-current-buffer buffer
         (or romacs-term-session (derived-mode-p 'romacs-term-mode)))))

(defun romacs-term-attention--safe-state (session)
  "Return `romacs--term-state' plist for SESSION, or nil when unavailable."
  (when (and session (fboundp 'romacs--term-state))
    (ignore-errors (romacs--term-state session))))

(defun romacs-term-attention-entry (buffer)
  "Build a structured attention entry plist for terminal BUFFER."
  (with-current-buffer buffer
    (let* ((session romacs-term-session)
           (term-state (romacs-term-attention--safe-state session))
           (status romacs-term-program-status)
           (progress romacs-term-progress)
           (state (romacs-term-attention-effective-state romacs-term-attention-state status progress))
           (note romacs-term-attention--unseen-note)
           (running (and session (fboundp 'romacs--term-running-p)
                         (ignore-errors (romacs--term-running-p session)) t)))
      (list :buffer buffer
            :name (buffer-name buffer)
            :cwd (or (plist-get term-state :cwd) default-directory)
            :title (or romacs-term-title (plist-get term-state :title))
            :state state
            :message (or (plist-get status :message) (and note (or (cdr note) (car note))))
            :progress (or (plist-get status :progress) (plist-get progress :percent))
            :app (plist-get status :app)
            :last-exit-code romacs-term-last-exit-code
            :running running))))

(defun romacs-term-attention-entries ()
  "Return structured plists for all live terminals sorted by urgency.
Entries are ordered `blocked' > `error' > `done' > `working' > `idle',
with buffer name as a deterministic tie-breaker."
  (romacs-term-attention--sort-entries
   (cl-loop for buf in (buffer-list)
            when (romacs-term-attention-terminal-p buf)
            collect (romacs-term-attention-entry buf))))

;;;; Notifications

(defun romacs-term-attention--format-alert (entry title body)
  "Return a propertized echo-area alert string for ENTRY, TITLE and BODY."
  (let* ((state (plist-get entry :state))
         (badge (propertize (format "[%s]" (symbol-name state))
                            'face (romacs-term-attention--state-face state)))
         (who (propertize (or (plist-get entry :app) (plist-get entry :name) "terminal")
                          'face 'romacs-term-attention-name))
         (detail (or body title (plist-get entry :message) (plist-get entry :title))))
    (if (and (stringp detail) (not (string-empty-p detail)))
        (format "%s %s: %s" badge who (propertize detail 'face 'romacs-term-attention-detail))
      (format "%s %s" badge who))))

(defun romacs-term-attention-default-notify (entry title body)
  "Emit a faced echo-area alert for ENTRY with TITLE and BODY.
When `romacs-term-attention-desktop-notify' is non-nil in an interactive
session, also invoke `notifications-notify'."
  (message "%s" (romacs-term-attention--format-alert entry title body))
  (when (and romacs-term-attention-desktop-notify (not noninteractive)
             (fboundp 'notifications-notify))
    (ignore-errors
      (notifications-notify
       :title (or title (format "%s (%s)" (or (plist-get entry :app) (plist-get entry :name))
                                (plist-get entry :state)))
       :body (or body (plist-get entry :message) (plist-get entry :name) "")))))

(defun romacs-term-attention--deliver-notify (buffer title body)
  "Deliver a background notification for BUFFER with TITLE and BODY."
  (when (and romacs-term-attention-notify (functionp romacs-term-attention-notify-function)
             (not (romacs-term-attention-focused-p buffer)))
    (funcall romacs-term-attention-notify-function
             (romacs-term-attention-entry buffer) title body)))

;;;; Event hooks

(defun romacs-term-attention--set-state (next)
  "Set `romacs-term-attention-state' to NEXT and run change hook when different."
  (let ((old romacs-term-attention-state))
    (unless (eq old next)
      (setq romacs-term-attention-state next)
      (when (fboundp 'force-mode-line-update) (force-mode-line-update))
      (run-hook-with-args 'romacs-term-attention-change-functions old next)
      t)))

(defun romacs-term-attention--mark-seen (buffer)
  "Clear unseen `done' and unseen notification flags on terminal BUFFER."
  (when (romacs-term-attention-terminal-p buffer)
    (with-current-buffer buffer
      (let* ((had-note romacs-term-attention--unseen-note)
             (changed (romacs-term-attention--set-state
                       (romacs-term-attention--focus-next romacs-term-attention-state))))
        (setq romacs-term-attention--unseen-note nil)
        (when (or changed had-note)
          (when (and had-note (not changed) (fboundp 'force-mode-line-update))
            (force-mode-line-update))
          (romacs-term-attention--redraw-if-open))))))

(defun romacs-term-attention--on-status (old new)
  "Update buffer-local attention state on program status change OLD -> NEW."
  (let* ((buf (current-buffer))
         (focused (romacs-term-attention-focused-p buf))
         (prev romacs-term-attention-state)
         (old-state (plist-get old :state))
         (new-state (plist-get new :state))
         (next (romacs-term-attention--status-next prev old-state new-state focused)))
    (romacs-term-attention--set-state next)
    (when (romacs-term-attention--should-notify-status-p prev old-state next focused)
      (romacs-term-attention--deliver-notify
       buf (or (plist-get new :app) (buffer-name buf)) (plist-get new :message)))
    (romacs-term-attention--redraw-if-open)))

(defun romacs-term-attention--on-command-finished (_exit)
  "Mark unseen `done' when a shell command finishes in an unfocused terminal."
  (let* ((buf (current-buffer))
         (focused (romacs-term-attention-focused-p buf))
         (next (romacs-term-attention--command-next romacs-term-attention-state focused)))
    (romacs-term-attention--set-state next)
    (romacs-term-attention--redraw-if-open)))

(defun romacs-term-attention--on-notification (title body)
  "Record unseen notification (TITLE, BODY) and alert when unfocused."
  (let* ((buf (current-buffer))
         (focused (romacs-term-attention-focused-p buf)))
    (unless focused
      (setq romacs-term-attention--unseen-note (cons title body))
      (romacs-term-attention--set-state
       (romacs-term-attention--note-next romacs-term-attention-state nil))
      (romacs-term-attention--deliver-notify buf title body)
      (romacs-term-attention--redraw-if-open))))

(defun romacs-term-attention--on-window-change (&optional _frame-or-window)
  "Clear unseen `done' when the selected window shows a terminal buffer."
  (let ((win (selected-window)))
    (when (window-live-p win)
      (romacs-term-attention--mark-seen (window-buffer win)))))

(defun romacs-term-attention--on-close ()
  "Refresh the attention list excluding the closing terminal buffer."
  (let ((romacs-term-attention--dying-buffer (current-buffer)))
    (romacs-term-attention--redraw-if-open)))

(defun romacs-term-attention--on-kill-buffer ()
  "Refresh the attention list when any terminal buffer is killed."
  (when (or romacs-term-session (derived-mode-p 'romacs-term-mode))
    (let ((romacs-term-attention--dying-buffer (current-buffer)))
      (romacs-term-attention--redraw-if-open))))

;;;; Attention list UI (`romacs-list-mode')

(defun romacs-term-attention--make-row (entry)
  "Build a `romacs-list' row plist from attention ENTRY."
  (list :id (plist-get entry :buffer) :kind 'terminal :entry entry))

(defun romacs-term-attention--cell-state (row)
  "Format the urgency state badge cell for ROW."
  (let* ((entry (plist-get row :entry))
         (state (plist-get entry :state))
         (pct (plist-get entry :progress))
         (label (if pct (format "%s %d%%" state pct) (symbol-name state))))
    (propertize label 'face (romacs-term-attention--state-face state))))

(defun romacs-term-attention--cell-name (row)
  "Format the terminal buffer name cell for ROW."
  (propertize (or (plist-get (plist-get row :entry) :name) "")
              'face 'romacs-term-attention-name))

(defun romacs-term-attention--cell-context (row)
  "Format the app, title or directory context cell for ROW."
  (let* ((entry (plist-get row :entry))
         (text (or (plist-get entry :app)
                   (plist-get entry :title)
                   (and (plist-get entry :cwd) (abbreviate-file-name (plist-get entry :cwd)))
                   "")))
    (propertize text 'face 'romacs-term-attention-detail)))

(defun romacs-term-attention--cell-detail (row)
  "Format the message, exit code or exited status cell for ROW."
  (let* ((entry (plist-get row :entry))
         (msg (plist-get entry :message))
         (exit (plist-get entry :last-exit-code))
         (running (plist-get entry :running)))
    (cond ((and (stringp msg) (not (string-empty-p msg)))
           (propertize msg 'face 'romacs-term-attention-detail))
          ((not running) (propertize "exited" 'face 'romacs-term-exited))
          ((integerp exit)
           (propertize (format "exit %d" exit)
                       'face (if (zerop exit) 'romacs-term-attention-detail 'romacs-term-status-error)))
          (t (propertize (or (and (plist-get entry :cwd) (abbreviate-file-name (plist-get entry :cwd))) "")
                         'face 'romacs-term-attention-detail)))))

(defun romacs-term-attention--format-line (row width)
  "Render terminal attention ROW into a single line of WIDTH columns."
  (romacs-list-cells
   (list (cons #'romacs-term-attention--cell-state 13)
         (cons #'romacs-term-attention--cell-name 22)
         (cons #'romacs-term-attention--cell-context 20)
         (cons #'romacs-term-attention--cell-detail 'fill))
   row width "  "))

(defun romacs-term-attention--live-p (rows)
  "Return non-nil when any terminal in ROWS is currently working."
  (cl-some (lambda (row) (eq (plist-get (plist-get row :entry) :state) 'working)) rows))

(defun romacs-term-attention--empty ()
  "Return the empty-state message when no terminal buffers exist."
  (propertize "No live terminals." 'face 'romacs-term-attention-detail))

(defun romacs-term-attention--hints (width)
  "Build command-resolved key hint line fitted to WIDTH columns."
  (romacs-key-hints
   '((romacs-term-attention-visit . "visit")
     (romacs-term-attention-refresh . "refresh")
     (romacs-term-attention-kill . "kill")
     (quit-window . "quit"))
   'romacs-term-attention-detail
   width))

(defun romacs-term-attention--redraw (&optional _refresh)
  "Redraw `*romacs-term-attention*' with all live terminals sorted by urgency."
  (romacs-list-render (current-buffer)
                      (mapcar #'romacs-term-attention--make-row (romacs-term-attention-entries))))

(defun romacs-term-attention--redraw-if-open (&rest _)
  "Redraw `*romacs-term-attention*' if it exists and is live."
  (when-let* ((buf (get-buffer romacs-term-attention-buffer-name)))
    (when (buffer-live-p buf)
      (with-current-buffer buf
        (when (derived-mode-p 'romacs-term-attention-mode)
          (romacs-term-attention--redraw))))))

(defun romacs-term-attention--current-buffer ()
  "Return the live terminal buffer for the row at point, or signal `user-error'."
  (let* ((row (romacs-list-row))
         (buf (and row (plist-get row :id))))
    (cond ((null row) (user-error "No live terminal on this line"))
          ((not (buffer-live-p buf))
           (romacs-term-attention--redraw)
           (user-error "Terminal buffer was closed"))
          (t buf))))

;;;; Interactive commands and mode

(defun romacs-term-attention-visit ()
  "Visit the terminal buffer on the current line."
  (interactive nil romacs-term-attention-mode)
  (let ((buf (romacs-term-attention--current-buffer)))
    (pop-to-buffer buf)
    (romacs-term-attention--mark-seen buf)))

(defun romacs-term-attention-refresh ()
  "Refresh the terminal attention list."
  (interactive nil romacs-term-attention-mode)
  (romacs-term-attention--redraw t))

(defun romacs-term-attention-kill ()
  "Kill the terminal buffer on the current line and refresh the list."
  (interactive nil romacs-term-attention-mode)
  (let ((buf (romacs-term-attention--current-buffer)))
    (let ((romacs-term--closing t))
      (kill-buffer buf))
    (romacs-term-attention--redraw t)))

(defvar-keymap romacs-term-attention-mode-map
  :doc "Keymap for `romacs-term-attention-mode'."
  :parent romacs-list-mode-map
  "RET" #'romacs-term-attention-visit
  "g" #'romacs-term-attention-refresh
  "k" #'romacs-term-attention-kill
  "q" #'quit-window)

(define-derived-mode romacs-term-attention-mode romacs-list-mode "Term-Attention"
  "Major mode listing live Romacs terminals sorted by attention urgency.
\\{romacs-term-attention-mode-map}"
  :interactive nil
  (setq-local romacs-list-redraw-function #'romacs-term-attention--redraw
              romacs-list-line-function #'romacs-term-attention--format-line
              romacs-list-empty-function #'romacs-term-attention--empty
              romacs-list-hint-function #'romacs-term-attention--hints
              romacs-list-live-function #'romacs-term-attention--live-p))

;;;###autoload
(defun romacs-term-attention-next ()
  "Jump to the next highest-priority terminal needing attention.
Prioritizes `blocked', then `error', then unseen `done'.  Cycles when
already visiting an urgent terminal; reports clearly when none need
attention."
  (interactive)
  (let ((target (romacs-term-attention--pick-next (romacs-term-attention-entries) (current-buffer))))
    (if (not target)
        (message "No terminals need attention")
      (let ((buf (plist-get target :buffer)))
        (if (eq buf (current-buffer))
            (message "Already on the only terminal needing attention (%s)"
                     (propertize (symbol-name (plist-get target :state))
                                 'face (romacs-term-attention--state-face (plist-get target :state))))
          (pop-to-buffer buf)
          (romacs-term-attention--mark-seen buf))))))

;;;###autoload
(defun romacs-term-attention-list ()
  "Display `*romacs-term-attention*' listing all live terminals by urgency."
  (interactive)
  (let ((buf (get-buffer-create romacs-term-attention-buffer-name)))
    (with-current-buffer buf
      (unless (derived-mode-p 'romacs-term-attention-mode)
        (romacs-term-attention-mode))
      (romacs-term-attention--redraw))
    (pop-to-buffer buf)))

(add-hook 'romacs-term-status-change-functions #'romacs-term-attention--on-status)
(add-hook 'romacs-term-command-finished-functions #'romacs-term-attention--on-command-finished)
(add-hook 'romacs-term-notification-functions #'romacs-term-attention--on-notification)
(add-hook 'romacs-term-mode-hook #'romacs-term-attention--redraw-if-open)
(add-hook 'romacs-term-exit-hook #'romacs-term-attention--redraw-if-open)
(add-hook 'romacs-term-close-hook #'romacs-term-attention--on-close)
(add-hook 'kill-buffer-hook #'romacs-term-attention--on-kill-buffer)
(add-hook 'window-selection-change-functions #'romacs-term-attention--on-window-change)
(add-hook 'window-buffer-change-functions #'romacs-term-attention--on-window-change)

(provide 'romacs-term-attention)
;;; romacs-term-attention.el ends here

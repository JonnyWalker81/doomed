;;; romacs-term-events.el --- What a terminal's program reports beside its text -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; A terminal's helper reports metadata beside the grid: the window title,
;; the working directory (OSC 7, from remote shells too), the bell, OSC 52
;; clipboard writes, shell command marks (OSC 133), hyperlinks (OSC 8),
;; program status (OSC 7501), progress (OSC 9;4), notifications (OSC 9
;; and 99) and a resume command (OSC 7577).  Romacs drains them natively
;; after each publication and calls `romacs-term--on-events', which
;; applies them to each terminal buffer and runs their hooks.  Focus
;; changes go the other way, to programs that asked for them.

;;; Code:

(require 'romacs-term)

(declare-function romacs--term-drain-events "terminal.rs" ())
(declare-function romacs--term-state "terminal.rs" (session))
(declare-function romacs--term-send "terminal.rs" (session bytes))
(declare-function romacs--term-marks "terminal.rs" (session))
(declare-function romacs--term-paste "terminal.rs" (session text))
(declare-function browse-url "browse-url" (url &rest args))
(declare-function keymap-popup-attach "keymap-popup" (keymap bindings &rest opts))
(declare-function romacs-mode-menu-register "romacs-mode-menu" (mode target))
(declare-function shell-quote-argument "subr" (argument &optional posix))

;;;; Status faces

(defface romacs-term-status-working '((t :inherit font-lock-function-name-face))
  "A terminal's mode-line cue while its program reports work or progress.")

(defface romacs-term-status-blocked '((t :inherit warning))
  "A terminal's mode-line cue while its program waits on the user.")

(defface romacs-term-status-done '((t :inherit success))
  "A terminal's mode-line cue once its program reports it is done.")

(defface romacs-term-status-error '((t :inherit error))
  "A terminal's mode-line cue when its program reports an error.")

(defconst romacs-term--status-faces
  '((working . romacs-term-status-working) (blocked . romacs-term-status-blocked)
    (done . romacs-term-status-done) (error . romacs-term-status-error))
  "The mode-line face of each reported program state; `idle' shows nothing.")

;;;; Hooks and buffer state

(defvar romacs-term-status-change-functions nil
  "Abnormal hook run with (OLD NEW) when a terminal's program status changes.
Each is a `romacs-term-program-status' plist or nil.")
(defvar romacs-term-progress-change-functions nil
  "Abnormal hook run with (OLD NEW) when a terminal's progress changes (OSC 9;4).
Each is a `romacs-term-progress' plist or nil.")
(defvar romacs-term-notification-functions nil
  "Abnormal hook run with (TITLE BODY) when a terminal's program notifies.
BODY is nil when the notification has only a title.")
(defvar romacs-term-command-finished-functions nil
  "Abnormal hook run with (EXIT) when a shell command finishes (OSC 133;D).
EXIT is its exit status, or nil when the shell did not say.  It runs once
per command, in order, even for commands that finished together.")
(defvar romacs-term-output-hook nil
  "Normal hook run in a terminal buffer after its shown text changed.
While it has no functions the native side does not report output.")

(defvar romacs-term-program-status nil
  "The program's reported status (OSC 7501), or nil.
A plist: `:state' (`idle', `working', `blocked', `done' or `error'),
`:message', `:progress' (0 to 100), `:app', `:id' and `:updated', the
`float-time' it arrived.")
(make-variable-buffer-local 'romacs-term-program-status)

(defvar romacs-term-progress nil
  "The program's progress bar (OSC 9;4), or nil.
A plist: `:state' (`normal', `error', `indeterminate' or `paused') and
`:percent' (0 to 100, or nil).")
(make-variable-buffer-local 'romacs-term-progress)

(defvar romacs-term-last-exit-code nil
  "The exit status of the last finished shell command, or nil.")
(make-variable-buffer-local 'romacs-term-last-exit-code)

(defvar romacs-term-resume-command nil
  "The shell command line that starts the program again (OSC 7577), or nil.
`romacs-term-resume' types it at a prompt; nothing runs it unasked.")
(make-variable-buffer-local 'romacs-term-resume-command)

(defvar romacs-term-resume-directory nil
  "The directory `romacs-term-resume-command' runs in, or nil.")
(make-variable-buffer-local 'romacs-term-resume-directory)

(defvar romacs-term-directory-host nil
  "The host of the terminal's directory (OSC 7) when not this machine, or nil.")
(make-variable-buffer-local 'romacs-term-directory-host)

;;;; Applying drained events

(defun romacs-term--live-session-p (buffer)
  "Return non-nil when BUFFER is live and still owns a terminal session."
  (and (buffer-live-p buffer) (buffer-local-value 'romacs-term-session buffer)))

(defun romacs-term--run-hook (buffer what hook &rest args)
  "Run HOOK with ARGS while BUFFER owns a session, reporting errors as WHAT."
  (when (romacs-term--live-session-p buffer)
    (condition-case err (apply #'run-hook-with-args hook args)
      (error (message "Terminal %s hook error: %s" what (error-message-string err))))))

(defun romacs-term--follow-directory (directory)
  "Make DIRECTORY `default-directory' when tracked and it is a directory."
  (when (and romacs-term-track-directory (file-directory-p directory))
    (setq default-directory (file-name-as-directory directory))))

(defun romacs-term--apply-directory (raw host)
  "Follow the terminal's directory RAW, on HOST when not this machine.
A remote shell's directory changes `default-directory' only when that is
already a remote directory on HOST.  A local directory is checked with no
file name handlers, so a report that reads as a remote name stays inert."
  (setq romacs-term-directory-host host)
  (condition-case nil
      (let ((prefix (and (stringp default-directory) (fboundp 'file-remote-p) (file-remote-p default-directory))))
        (cond ((not (stringp raw)))
              (prefix
               (when (and (not (file-remote-p raw))
                          (or (not host) (equal host (file-remote-p default-directory 'host))))
                 (romacs-term--follow-directory (concat prefix raw))))
              ((not host)
               (let ((file-name-handler-alist nil))
                 (romacs-term--follow-directory raw)))))
    (error nil)))

(defun romacs-term--apply-metadata (buffer props)
  "Apply PROPS' title, directory, bell, clipboard and attach failure to BUFFER."
  (when (plist-member props :cwd)
    (romacs-term--apply-directory (plist-get props :cwd) (plist-get props :cwd-host)))
  (when (plist-member props :title)
    (setq romacs-term-title (plist-get props :title))
    (romacs-term--run-hook buffer "title" 'romacs-term-title-functions romacs-term-title))
  (when (and (plist-get props :bell) (functionp romacs-term-bell-function)
             (romacs-term--live-session-p buffer))
    (condition-case err (funcall romacs-term-bell-function)
      (error (message "Terminal bell error: %s" (error-message-string err)))))
  (let ((clip (plist-get props :clipboard)))
    (when (and romacs-term-osc52-clipboard (stringp clip) (fboundp 'kill-new)
               (romacs-term--live-session-p buffer))
      (condition-case err (kill-new clip)
        (error (message "Terminal clipboard error: %s" (error-message-string err))))))
  (let ((fail (plist-get props :attach-failed)))
    (when (and (stringp fail) (buffer-live-p buffer))
      (condition-case err
          (run-hook-with-args 'romacs-term-attach-failed-functions fail)
        (error (message "Terminal attach hook error: %s" (error-message-string err)))))))

(defun romacs-term--set-status (buffer status)
  "Make STATUS BUFFER's program status and run the status hook."
  (let ((old romacs-term-program-status))
    (setq romacs-term-program-status
          (and status (append status (list :updated (float-time)))))
    (when (fboundp 'force-mode-line-update) (force-mode-line-update))
    (romacs-term--run-hook buffer "status" 'romacs-term-status-change-functions
                           old romacs-term-program-status)))

(defun romacs-term--resume-line (resume)
  "Return the command line RESUME, an OSC 7577 plist, asks for, or nil."
  (or (plist-get resume :command)
      (and (plist-get resume :argv)
           (mapconcat (if (fboundp 'shell-quote-argument) #'shell-quote-argument #'identity)
                      (plist-get resume :argv) " "))))

(defun romacs-term--apply-sideband (buffer props)
  "Apply PROPS' status, progress, resume, command and output news to BUFFER."
  (when (plist-member props :status)
    (romacs-term--set-status buffer (plist-get props :status)))
  (when (plist-member props :progress)
    (let ((old romacs-term-progress))
      (setq romacs-term-progress (plist-get props :progress))
      (when (fboundp 'force-mode-line-update) (force-mode-line-update))
      (romacs-term--run-hook buffer "progress" 'romacs-term-progress-change-functions
                             old romacs-term-progress)))
  (when (plist-member props :resume)
    (let ((resume (plist-get props :resume)))
      (setq romacs-term-resume-command (romacs-term--resume-line resume)
            romacs-term-resume-directory (plist-get resume :directory))))
  (dolist (exit (plist-get props :completions))
    (setq romacs-term-last-exit-code exit)
    (romacs-term--run-hook buffer "command" 'romacs-term-command-finished-functions exit))
  (dolist (note (plist-get props :notifications))
    (romacs-term--run-hook buffer "notification" 'romacs-term-notification-functions (car note) (cdr note)))
  (when (plist-get props :output)
    (romacs-term--run-hook buffer "output" 'romacs-term-output-hook))
  (when (and (plist-get props :exited) (romacs-term--live-session-p buffer))
    (condition-case err (romacs-term-check-exit t)
      (error (message "Terminal exit hook error: %s" (error-message-string err))))))

(defun romacs-term--apply-event (buffer props)
  "Apply one drained metadata event plist PROPS to terminal BUFFER."
  (when (romacs-term--live-session-p buffer)
    (with-current-buffer buffer
      (romacs-term--apply-metadata buffer props)
      (when (romacs-term--live-session-p buffer)
        (romacs-term--apply-sideband buffer props)))))

(defun romacs-term--on-events ()
  "Drain and dispatch pending native metadata events for all terminals."
  (when (fboundp 'romacs--term-drain-events)
    (dolist (entry (romacs--term-drain-events))
      (romacs-term--apply-event (car entry) (cdr entry)))))

;;;; Mode-line cue

(defun romacs-term--status-cue ()
  "Return the mode-line cue for the program's status or progress, or nil.
It names an active state (not `idle') and a percent, in the state's face."
  (let* ((status romacs-term-program-status)
         (progress romacs-term-progress)
         (state (cond (status (plist-get status :state))
                      ((eq (plist-get progress :state) 'error) 'error)
                      (progress 'working)))
         (face (cdr (assq state romacs-term--status-faces)))
         (percent (or (plist-get status :progress) (plist-get progress :percent)))
         (words (delq nil (list (and status (symbol-name state))
                                (if percent (format "%d%%" percent) (and (not status) "busy"))))))
    (when face
      (propertize (concat " " (mapconcat #'identity words " "))
                  'face face 'help-echo (plist-get status :message)))))

;;;; Shell command marks

(defun romacs-term--marks ()
  "Return this terminal's command marks (`romacs--term-marks'), or nil."
  (and romacs-term-session (fboundp 'romacs--term-marks) (romacs--term-marks romacs-term-session)))

(defun romacs-term--prompt-positions ()
  "Return where each command's input starts (else its prompt), in order."
  (let ((positions nil))
    (dolist (marks (romacs-term--marks))
      (let ((at (or (nth 1 marks) (nth 0 marks))))
        (when at (setq positions (cons at positions)))))
    (sort positions #'<)))

(defun romacs-term--prompt-step (n)
  "Move point to the Nth prompt after point, or before it when N is negative."
  (let ((positions (romacs-term--prompt-positions)) (target nil))
    (dotimes (_ (abs n))
      (let ((from (or target (point))))
        (setq target (if (> n 0)
                         (let ((rest positions))
                           (while (and rest (<= (car rest) from)) (setq rest (cdr rest)))
                           (car rest))
                       (let ((found nil))
                         (dolist (at positions) (when (< at from) (setq found at)))
                         found)))
        (unless target
          (signal 'user-error (list (if (> n 0) "No next prompt" "No previous prompt"))))))
    (goto-char target)))

(defun romacs-term-previous-prompt (&optional n)
  "Move point to the input of the Nth shell prompt before point (OSC 133).
Leaving the cursor puts the window in free mode."
  (interactive "p" romacs-term-mode)
  (romacs-term--prompt-step (- (or n 1))))

(defun romacs-term-next-prompt (&optional n)
  "Move point to the input of the Nth shell prompt after point (OSC 133).
Leaving the cursor puts the window in free mode."
  (interactive "p" romacs-term-mode)
  (romacs-term--prompt-step (or n 1)))

(defun romacs-term-last-output-bounds ()
  "Return (START . END) of the most recent shell command's output, or nil.
START is where its output began (OSC 133;C); END where it finished
\(OSC 133;D), or the cursor while it still runs.  Both are clamped to
the accessible region.  Nil when no command output is on the primary
screen, when none of it is accessible, or when its end precedes its start."
  (let ((last nil))
    (dolist (marks (romacs-term--marks))
      (when (nth 2 marks) (setq last marks)))
    (when last
      (let* ((raw-start (nth 2 last))
             (raw-end (or (nth 3 last)
                          (plist-get (romacs--term-state romacs-term-session) :cursor)
                          (point-max)))
             (start (max raw-start (point-min)))
             (end (min raw-end (point-max))))
        (and (<= raw-start raw-end)
             (if (= raw-start raw-end)
                 (and (<= (point-min) raw-start) (<= raw-start (point-max)))
               (< start end))
             (cons start end))))))

(defun romacs-term-copy-last-output ()
  "Copy the most recent shell command's output to the kill ring."
  (interactive nil romacs-term-mode)
  (let ((bounds (romacs-term-last-output-bounds)))
    (unless bounds (signal 'user-error '("No command output")))
    (kill-new (buffer-substring-no-properties (car bounds) (cdr bounds)))
    (message "Copied %d characters of output" (- (cdr bounds) (car bounds)))))

;;;; Hyperlinks and resuming

(defun romacs-term-open-hyperlink-at-point (&optional event)
  "Open the terminal hyperlink (OSC 8) at point, or at pointer EVENT's position."
  (interactive (list last-nonmenu-event) romacs-term-mode)
  (let* ((posn (and (consp event) (car (cdr event))))
         (pos (if (and (consp posn) (integerp (nth 1 posn))) (nth 1 posn) (point)))
         (buffer (if (and (consp posn) (windowp (car posn))) (window-buffer (car posn)) (current-buffer)))
         (uri (get-text-property pos 'romacs-term-hyperlink buffer)))
    (unless uri (signal 'user-error '("No terminal hyperlink here")))
    (if (fboundp 'browse-url) (browse-url uri) (message "%s" uri))))

(defvar romacs-term-hyperlink-map
  (let ((map (make-sparse-keymap)))
    (define-key map [down-mouse-2] 'ignore)
    (define-key map [mouse-2] 'romacs-term-open-hyperlink-at-point)
    (define-key map [C-down-mouse-1] 'ignore)
    (define-key map [C-mouse-1] 'romacs-term-open-hyperlink-at-point)
    map)
  "Pointer keys on terminal hyperlink text; only pointer keys, so typing passes.")
(fset 'romacs-term-hyperlink-map romacs-term-hyperlink-map)

(defun romacs-term-resume ()
  "Type `romacs-term-resume-command' at the terminal's prompt, without running it.
A running terminal must show its shell, not another program.  In a
terminal that has exited, first start a new one in
`romacs-term-resume-directory' (else `default-directory')."
  (interactive nil romacs-term-mode)
  (let ((command romacs-term-resume-command)
        (directory (or romacs-term-resume-directory default-directory)))
    (unless command (signal 'user-error '("No resume command")))
    (when (string-match-p "[[:cntrl:]]" command)
      (signal 'user-error '("Resume command holds control characters")))
    (if (romacs-term-running-p)
        (let ((state (romacs--term-state romacs-term-session)))
          (if (and (plist-get state :shell-foreground)
                   (not (plist-get state :alternate-screen)))
              (romacs--term-paste (romacs-term--snap) command)
            (signal 'user-error '("A program other than the shell is running: quit it first"))))
      (let ((default-directory (file-name-as-directory directory)))
        (with-current-buffer (romacs-term nil '(4))
          (romacs--term-send romacs-term-session command))))))

;;;; Keys, popup and mode line

;; Vectors and `define-key': the workspace loads this before `keymap-set'.
(define-key romacs-term-mode-map [3 16] 'romacs-term-previous-prompt) ; C-c C-p
(define-key romacs-term-mode-map [3 14] 'romacs-term-next-prompt)     ; C-c C-n
(define-key romacs-term-mode-map [3 15] 'romacs-term-copy-last-output) ; C-c C-o
(setq romacs-term--mode-line-cue-function #'romacs-term--status-cue)
(when (fboundp 'with-eval-after-load) ; Not before subr.el: the workspace's load.
  (with-eval-after-load 'romacs-mode-menu
    (keymap-popup-attach romacs-term-mode-map
                         '(:group "Program" romacs-term-interrupt "Interrupt"
                                  romacs-term-send-next-key "Send next key"
                           :group "Shell" romacs-term-previous-prompt "Previous prompt"
                                  romacs-term-next-prompt "Next prompt"
                                  romacs-term-copy-last-output "Copy last output"
                                  romacs-term-resume "Type resume command"
                           :group "Buffer" romacs-term-leave "Toggle input mode")
                         :description "Terminal" :exit-key "C-g")
    (romacs-mode-menu-register 'romacs-term-mode 'romacs-term-mode-map)))

(provide 'romacs-term-events)
;;; romacs-term-events.el ends here

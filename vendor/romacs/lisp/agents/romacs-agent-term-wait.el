;;; romacs-agent-term-wait.el --- Terminal snapshots and deferred waits for agents -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Reading terminal snapshots (visible, recent, recent-unwrapped,
;; last-output) and non-blocking deferred `term_wait' replies via
;; `romacs-mcp-defer'.  Watches wake on `romacs-term-output-hook',
;; `romacs-term-status-change-functions',
;; `romacs-term-command-finished-functions', `romacs-term-close-hook'
;; and `kill-buffer-hook'.  Hooks are installed only while at least one
;; watch is active so the native side reports no output events when idle.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-mcp)
(require 'romacs-term)
(require 'romacs-term-events)
(require 'romacs-term-attention)

(declare-function romacs--term-state "terminal.rs" (session))

(defconst romacs-agent-term-wait--sources '("visible" "recent" "recent-unwrapped" "last-output")
  "Allowed `source' values for `term_read' and `term_wait'.")

(defconst romacs-agent-term-wait--states '("idle" "working" "blocked" "done" "error")
  "Allowed OSC 7501 / attention state names for `term_wait' `until_status'.")

(defconst romacs-agent-term-wait--default-lines 80
  "Default maximum line count for `term_read' and `term_wait'.")

(defconst romacs-agent-term-wait--max-lines 1000
  "Upper bound on line count for `term_read' and `term_wait'.")

(defconst romacs-agent-term-wait--default-timeout-ms 30000
  "Default timeout in milliseconds for `term_wait'.")

(defconst romacs-agent-term-wait--max-timeout-ms 300000
  "Maximum timeout in milliseconds for `term_wait'.")

(defvar romacs-agent-term--watches nil
  "Active deferred `term_wait' watch plists.")

;;;; Pure helpers

(defun romacs-agent-term-wait--arg (arguments name)
  "Return NAME from JSON hash table ARGUMENTS, treating `:null' as nil."
  (let ((value (gethash name arguments)))
    (unless (eq value :null) value)))

(defun romacs-agent-term-wait--clamp-lines (lines)
  "Validate and clamp LINES to 1..`romacs-agent-term-wait--max-lines'."
  (cond ((null lines) romacs-agent-term-wait--default-lines)
        ((not (integerp lines)) (user-error "lines must be an integer"))
        ((< lines 1) (user-error "lines must be at least 1"))
        (t (min lines romacs-agent-term-wait--max-lines))))

(defun romacs-agent-term-wait--check-source (source default)
  "Validate read SOURCE, defaulting to DEFAULT when nil."
  (let ((resolved (or source default)))
    (unless (member resolved romacs-agent-term-wait--sources)
      (user-error "source must be one of %s" (string-join romacs-agent-term-wait--sources ", ")))
    resolved))

(defun romacs-agent-term-wait--check-timeout (timeout-ms)
  "Validate TIMEOUT-MS in milliseconds and return it."
  (let ((ms (or timeout-ms romacs-agent-term-wait--default-timeout-ms)))
    (unless (and (integerp ms) (>= ms 1) (<= ms romacs-agent-term-wait--max-timeout-ms))
      (user-error "timeout_ms must be an integer between 1 and %d" romacs-agent-term-wait--max-timeout-ms))
    ms))

(defun romacs-agent-term-wait--check-statuses (statuses)
  "Validate `until_status' JSON vector STATUSES and return a list of symbols."
  (when statuses
    (unless (and (vectorp statuses) (> (length statuses) 0))
      (user-error "until_status must be a non-empty array of state names"))
    (cl-loop for item across statuses
             unless (and (stringp item) (member item romacs-agent-term-wait--states))
             do (user-error "Invalid until_status %S; expected one of %s"
                            item (string-join romacs-agent-term-wait--states ", "))
             collect (intern item))))

(defun romacs-agent-term-wait--check-regex (regex)
  "Validate REGEX as an Emacs regular expression, signaling `user-error' if bad."
  (when regex
    (unless (stringp regex) (user-error "regex must be a string"))
    (condition-case err
        (string-match-p regex "")
      (invalid-regexp (user-error "Invalid regex %S: %s" regex (error-message-string err))))
    regex))

(defun romacs-agent-term-wait--last-lines (text count)
  "Return the last COUNT lines of TEXT without a trailing newline."
  (if (or (null text) (string-empty-p text))
      ""
    (let* ((trimmed (string-remove-suffix "\n" text))
           (parts (split-string trimmed "\n")))
      (string-join (last parts count) "\n"))))

(defun romacs-agent-term-wait--line-count (text)
  "Return the number of lines in TEXT (0 for an empty string)."
  (if (or (null text) (string-empty-p text))
      0
    (length (split-string (string-remove-suffix "\n" text) "\n"))))

(defun romacs-agent-term-wait--status-object (status)
  "Convert OSC 7501 STATUS plist to a JSON hash table, or `:null'."
  (if (null status)
      :null
    (romacs-mcp--object
     "state" (let ((s (plist-get status :state))) (if s (symbol-name s) :null))
     "message" (or (plist-get status :message) :null)
     "progress" (or (plist-get status :progress) :null)
     "app" (or (plist-get status :app) :null)
     "id" (or (plist-get status :id) :null)
     "updated" (or (plist-get status :updated) :null))))

(defun romacs-agent-term-wait--progress-object (progress)
  "Convert OSC 9;4 PROGRESS plist to a JSON hash table, or `:null'."
  (if (null progress)
      :null
    (romacs-mcp--object
     "state" (let ((s (plist-get progress :state))) (if s (symbol-name s) :null))
     "percent" (or (plist-get progress :percent) :null))))

;;;; Buffer snapshot reading

(defun romacs-agent-term-wait--unwrap-region (start end)
  "Return text from START to END with `romacs-term-soft-wrap' newlines joined.
Romacs's terminal projection already omits newlines for Alacritty
`WRAPLINE' rows; this additionally joins any explicit soft-wrap breaks."
  (let ((pos start) (chunks nil))
    (while (< pos end)
      (let ((next (or (next-single-property-change pos 'romacs-term-soft-wrap nil end) end)))
        (unless (and (get-text-property pos 'romacs-term-soft-wrap)
                     (= (- next pos) 1)
                     (eq (char-after pos) ?\n))
          (push (buffer-substring-no-properties pos next) chunks))
        (setq pos next)))
    (apply #'concat (nreverse chunks))))

(defun romacs-agent-term-wait--mask-span (out base from to)
  "Replace non-newline characters in OUT covering buffer positions FROM..TO.
BASE is the buffer position corresponding to index 0 of OUT."
  (let ((i (max 0 (- from base)))
        (limit (min (length out) (- to base))))
    (while (< i limit)
      (unless (= (aref out i) ?\n)
        (aset out i ?\s))
      (setq i (1+ i)))))

(defun romacs-agent-term-wait--mask-hidden-props (out start end)
  "Mask characters with `romacs-term-hidden' or `invisible' properties in OUT."
  (let ((pos start))
    (while (< pos end)
      (let* ((hidden (or (get-text-property pos 'romacs-term-hidden)
                         (and (fboundp 'invisible-p) (invisible-p pos))))
             (next-h (or (next-single-property-change pos 'romacs-term-hidden nil end) end))
             (next-i (or (next-single-property-change pos 'invisible nil end) end))
             (next (min next-h next-i)))
        (when hidden
          (romacs-agent-term-wait--mask-span out start pos next))
        (setq pos next)))))

(defun romacs-agent-term-wait--redact-concealed (start end hidden-ranges)
  "Return text from START to END with concealed characters replaced by spaces.
Applies native SGR-8 HIDDEN-RANGES and `romacs-term-hidden'/`invisible' spans."
  (let ((out (copy-sequence (buffer-substring-no-properties start end))))
    (dolist (span hidden-ranges)
      (when (and (consp span) (integerp (car span)) (integerp (cdr span)))
        (romacs-agent-term-wait--mask-span out start (car span) (cdr span))))
    (romacs-agent-term-wait--mask-hidden-props out start end)
    out))

(defun romacs-agent-term-wait--visible-text (buffer state)
  "Return the currently visible terminal viewport text for BUFFER and STATE."
  (with-current-buffer buffer
    (let* ((screen-start (plist-get state :screen-start))
           (hidden (plist-get state :hidden-ranges))
           (win (get-buffer-window buffer t)))
      (cond ((and (integerp screen-start)
                  (>= screen-start (point-min))
                  (<= screen-start (point-max)))
             (romacs-agent-term-wait--redact-concealed screen-start (point-max) hidden))
            ((window-live-p win)
             (let ((ws (max (point-min) (min (point-max) (window-start win))))
                   (we (max (point-min) (min (point-max) (window-end win t)))))
               (romacs-agent-term-wait--redact-concealed ws (max ws we) hidden)))
            (t (romacs-agent-term-wait--last-lines
                (romacs-agent-term-wait--redact-concealed (point-min) (point-max) hidden)
                (or (plist-get state :rows) 24)))))))

(defun romacs-agent-term-wait--term-state (session)
  "Return `romacs--term-state' plist for SESSION, or nil when unavailable."
  (when (and session (fboundp 'romacs--term-state))
    (ignore-errors (romacs--term-state session))))

(defun romacs-agent-term-read-snapshot (buffer source lines)
  "Read terminal BUFFER text according to SOURCE and line limit LINES.
Returns a plist `(:text STR :lines N :note STR-OR-NIL)'."
  (with-current-buffer buffer
    (save-restriction
      (widen)
      (let* ((state (romacs-agent-term-wait--term-state romacs-term-session))
             (note nil)
             (text (pcase source
                     ("visible"
                      (romacs-agent-term-wait--visible-text buffer state))
                     ("recent"
                      (romacs-agent-term-wait--last-lines
                       (buffer-substring-no-properties (point-min) (point-max)) lines))
                     ("recent-unwrapped"
                      (romacs-agent-term-wait--last-lines
                       (romacs-agent-term-wait--unwrap-region (point-min) (point-max)) lines))
                     ("last-output"
                      (let ((bounds (romacs-term-last-output-bounds)))
                        (if bounds
                            (buffer-substring-no-properties (car bounds) (cdr bounds))
                          (setq note "No OSC 133 command output marks recorded yet")
                          ""))))))
        (list :text text :lines (romacs-agent-term-wait--line-count text) :note note)))))

;;;; Watch parsing, matching and answer shaping

(defun romacs-agent-term-wait--parse (buffer arguments)
  "Validate `term_wait' ARGUMENTS for BUFFER and return a watch plist."
  (let* ((match (romacs-agent-term-wait--arg arguments "match"))
         (regex (romacs-agent-term-wait--check-regex (romacs-agent-term-wait--arg arguments "regex")))
         (source (romacs-agent-term-wait--check-source
                  (romacs-agent-term-wait--arg arguments "source") "recent-unwrapped"))
         (lines (romacs-agent-term-wait--clamp-lines (romacs-agent-term-wait--arg arguments "lines")))
         (statuses (romacs-agent-term-wait--check-statuses
                    (romacs-agent-term-wait--arg arguments "until_status")))
         (cmd-done (eq (romacs-agent-term-wait--arg arguments "until_command_done") t))
         (until-exit (eq (romacs-agent-term-wait--arg arguments "until_exit") t))
         (timeout-ms (romacs-agent-term-wait--check-timeout
                      (romacs-agent-term-wait--arg arguments "timeout_ms"))))
    (when (and match regex) (user-error "Give match or regex, not both"))
    (when (and match (or (not (stringp match)) (string-empty-p match)))
      (user-error "match must be a non-empty string"))
    (unless (or match regex statuses cmd-done until-exit)
      (user-error "Give at least one condition: match, regex, until_status, until_command_done, or until_exit"))
    (list :buffer buffer :name (buffer-name buffer)
          :match match :regex regex :source source :lines lines
          :until-status statuses :until-command-done cmd-done :until-exit until-exit
          :deadline (+ (float-time) (/ timeout-ms 1000.0)))))

(defun romacs-agent-term-wait--status-matches-p (buffer statuses)
  "Return the matching state symbol if BUFFER's state is in STATUSES, else nil."
  (when statuses
    (with-current-buffer buffer
      (let* ((reported (plist-get romacs-term-program-status :state))
             (effective (romacs-term-attention-effective-state
                         romacs-term-attention-state romacs-term-program-status romacs-term-progress)))
        (cond ((and reported (memq reported statuses)) reported)
              ((memq effective statuses) effective))))))

(defun romacs-agent-term-wait--text-matches-p (watch text)
  "Return match reason string (`\"match\"' or `\"regex\"') for WATCH on TEXT."
  (cond ((and (plist-get watch :match) (string-search (plist-get watch :match) text)) "match")
        ((and (plist-get watch :regex) (string-match-p (plist-get watch :regex) text)) "regex")))

(defun romacs-agent-term-wait--build-answer (watch matched reason &optional extra)
  "Build the JSON result object for WATCH with MATCHED, REASON and EXTRA plist."
  (let* ((buf (plist-get watch :buffer))
         (live (buffer-live-p buf))
         (entry (and live (romacs-term-attention-entry buf)))
         (obj (romacs-mcp--object
               "buffer" (plist-get watch :name)
               "matched" (if matched t :false)
               "timed_out" (if (equal reason "timeout") t :false)
               "reason" reason
               "running" (if (and entry (plist-get entry :running)) t :false)
               "attention_state" (if entry (symbol-name (plist-get entry :state)) "exited")
               "last_exit_code" (if (and entry (integerp (plist-get entry :last-exit-code)))
                                    (plist-get entry :last-exit-code)
                                  :null))))
    (when live
      (with-current-buffer buf
        (puthash "status" (romacs-agent-term-wait--status-object romacs-term-program-status) obj)))
    (cl-loop for (k v) on extra by #'cddr
             when k do (puthash k v obj))
    obj))

(defun romacs-agent-term-wait--check-live (watch now)
  "Evaluate WATCH against its live buffer at timestamp NOW.
Returns a JSON object when finished, or nil to keep waiting."
  (let* ((buf (plist-get watch :buffer))
         (running (with-current-buffer buf (and (romacs-term-running-p) t)))
         (status-hit (romacs-agent-term-wait--status-matches-p buf (plist-get watch :until-status))))
    (cond ((and (plist-get watch :until-exit)
                (or (plist-get watch :exited) (plist-get watch :closed) (not running)))
           (romacs-agent-term-wait--build-answer watch t "exit"))
          ((and (plist-get watch :until-command-done) (plist-get watch :command-done))
           (let* ((out (romacs-agent-term-read-snapshot buf "last-output" (plist-get watch :lines)))
                  (extra (list "exit_code" (or (plist-get watch :exit-code) :null)
                               "last_output" (plist-get out :text))))
             (when (plist-get out :note)
               (setq extra (append extra (list "note" (plist-get out :note)))))
             (romacs-agent-term-wait--build-answer watch t "command_done" extra)))
          (status-hit
           (romacs-agent-term-wait--build-answer
            watch t "status" (list "matched_state" (symbol-name status-hit))))
          (t (romacs-agent-term-wait--check-output-or-timeout watch now)))))

(defun romacs-agent-term-wait--check-output-or-timeout (watch now)
  "Check text match conditions and deadline for WATCH at NOW."
  (let* ((buf (plist-get watch :buffer))
         (snap (and (or (plist-get watch :match) (plist-get watch :regex) (>= now (plist-get watch :deadline)))
                    (romacs-agent-term-read-snapshot buf (plist-get watch :source) (plist-get watch :lines))))
         (text (and snap (plist-get snap :text)))
         (hit (and text (romacs-agent-term-wait--text-matches-p watch text))))
    (cond (hit (romacs-agent-term-wait--build-answer watch t hit (list "text" text)))
          ((>= now (plist-get watch :deadline))
           (romacs-agent-term-wait--build-answer watch nil "timeout" (list "text" (or text "")))))))

(defun romacs-agent-term-wait--poll (watch)
  "Check WATCH; return `(RESULT)' and clean up when done, else nil."
  (let* ((buf (plist-get watch :buffer))
         (dead (or (plist-get watch :killed) (not (buffer-live-p buf))))
         (result (if dead
                     (romacs-agent-term-wait--build-answer
                      watch (plist-get watch :until-exit)
                      (if (plist-get watch :until-exit) "exit" "killed"))
                   (romacs-agent-term-wait--check-live watch (float-time)))))
    (when result
      (romacs-agent-term-wait--unwatch watch)
      (list result))))

;;;; Hook lifecycle (installed only while watches exist)

(defun romacs-agent-term-wait--wake-buffer (buffer &optional updater)
  "Apply UPDATER to watches on BUFFER and wake deferred MCP polls."
  (let ((woken nil))
    (dolist (watch romacs-agent-term--watches)
      (when (eq (plist-get watch :buffer) buffer)
        (when updater (funcall updater watch))
        (setq woken t)))
    (when woken (romacs-mcp-deferred-wake))))

(defun romacs-agent-term-wait--on-output ()
  "Wake watches waiting on output in the current terminal buffer."
  (romacs-agent-term-wait--wake-buffer (current-buffer)))

(defun romacs-agent-term-wait--on-status (_old _new)
  "Wake watches waiting on program status in the current terminal buffer."
  (romacs-agent-term-wait--wake-buffer (current-buffer)))

(defun romacs-agent-term-wait--on-command-finished (exit)
  "Record command completion EXIT on watches for the current buffer and wake."
  (romacs-agent-term-wait--wake-buffer
   (current-buffer)
   (lambda (w) (plist-put w :command-done t) (plist-put w :exit-code exit))))

(defun romacs-agent-term-wait--on-attention (_old _new)
  "Wake watches waiting on attention state changes in the current buffer."
  (romacs-agent-term-wait--wake-buffer (current-buffer)))

(defun romacs-agent-term-wait--on-exit ()
  "Record terminal program exit on watches for the current buffer and wake."
  (romacs-agent-term-wait--wake-buffer
   (current-buffer)
   (lambda (w) (plist-put w :exited t))))

(defun romacs-agent-term-wait--on-close ()
  "Record terminal session close on watches for the current buffer and wake."
  (romacs-agent-term-wait--wake-buffer
   (current-buffer)
   (lambda (w) (plist-put w :closed t))))

(defun romacs-agent-term-wait--on-kill-buffer ()
  "Record buffer kill on watches for the current buffer and wake."
  (romacs-agent-term-wait--wake-buffer
   (current-buffer)
   (lambda (w) (plist-put w :killed t))))

(defun romacs-agent-term-wait--ensure-hooks (buffer)
  "Install terminal wait hooks globally and buffer-local kill hook on BUFFER."
  (add-hook 'romacs-term-output-hook #'romacs-agent-term-wait--on-output)
  (add-hook 'romacs-term-status-change-functions #'romacs-agent-term-wait--on-status)
  (add-hook 'romacs-term-progress-change-functions #'romacs-agent-term-wait--on-status)
  (add-hook 'romacs-term-attention-change-functions #'romacs-agent-term-wait--on-attention)
  (add-hook 'romacs-term-command-finished-functions #'romacs-agent-term-wait--on-command-finished)
  (add-hook 'romacs-term-exit-hook #'romacs-agent-term-wait--on-exit)
  (add-hook 'romacs-term-close-hook #'romacs-agent-term-wait--on-close)
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (add-hook 'kill-buffer-hook #'romacs-agent-term-wait--on-kill-buffer nil t))))

(defun romacs-agent-term-wait--remove-hooks ()
  "Remove global terminal wait hooks once no watches remain."
  (remove-hook 'romacs-term-output-hook #'romacs-agent-term-wait--on-output)
  (remove-hook 'romacs-term-status-change-functions #'romacs-agent-term-wait--on-status)
  (remove-hook 'romacs-term-progress-change-functions #'romacs-agent-term-wait--on-status)
  (remove-hook 'romacs-term-attention-change-functions #'romacs-agent-term-wait--on-attention)
  (remove-hook 'romacs-term-command-finished-functions #'romacs-agent-term-wait--on-command-finished)
  (remove-hook 'romacs-term-exit-hook #'romacs-agent-term-wait--on-exit)
  (remove-hook 'romacs-term-close-hook #'romacs-agent-term-wait--on-close))

(defun romacs-agent-term-wait--unwatch (watch)
  "Remove WATCH from active watches and uninstall hooks when none remain."
  (let ((buf (plist-get watch :buffer)))
    (setq romacs-agent-term--watches (delq watch romacs-agent-term--watches))
    (when (and (buffer-live-p buf)
               (not (cl-some (lambda (w) (eq (plist-get w :buffer) buf)) romacs-agent-term--watches)))
      (with-current-buffer buf
        (remove-hook 'kill-buffer-hook #'romacs-agent-term-wait--on-kill-buffer t)))
    (unless romacs-agent-term--watches
      (romacs-agent-term-wait--remove-hooks))))

(defun romacs-agent-term-wait-start (buffer arguments)
  "Start a `term_wait' on BUFFER with ARGUMENTS: immediate result or deferred."
  (let* ((watch (romacs-agent-term-wait--parse buffer arguments))
         (immediate (romacs-agent-term-wait--poll watch)))
    (if immediate
        (car immediate)
      (push watch romacs-agent-term--watches)
      (romacs-agent-term-wait--ensure-hooks buffer)
      (romacs-mcp-defer
       (lambda () (romacs-agent-term-wait--poll watch))
       (plist-get watch :deadline)
       (lambda () (romacs-agent-term-wait--unwatch watch))))))

(provide 'romacs-agent-term-wait)
;;; romacs-agent-term-wait.el ends here

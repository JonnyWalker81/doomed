;;; romacs-agent-limits.el --- Each account's usage limits, at a glance  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; What an orchestrator needs to place work: each harness's accounts in
;; their pool's order, each with its limit windows as last checked
;; (`romacs-agent-usage'), whether they could be asked since, its live
;; sessions, and whether new work draws on it now; then a line saying
;; what to do.  Read from what is kept alone: turns report it, and an
;; account at its limit is asked again (`romacs-agent-check-room').
;; As T3 Code's Limits view, one row per window, a window not known
;; drawing none.  `romacs-agent-limits-accounts' is what both
;; `romacs_limits' and the *Limits* buffer draw.

;;; Code:

(require 'cl-lib)
(require 'romacs-mcp)
(require 'romacs-agent)
(require 'romacs-agent-usage)

(defun romacs-agent-limits--in (seconds)
  "SECONDS from now, compactly: 2d4h, 2d, 1h12m, 1h, 9m."
  (let* ((s (max 0 (round seconds))) (d (/ s 86400)) (h (/ (% s 86400) 3600)) (m (/ (% s 3600) 60)))
    (cond ((> d 0) (if (> h 0) (format "%dd%dh" d h) (format "%dd" d)))
          ((> h 0) (if (> m 0) (format "%dh%02dm" h m) (format "%dh" h)))
          (t (format "%dm" m)))))

(defun romacs-agent-limits--reset (resets now)
  "When RESETS (seconds since the epoch) is, from NOW: its local time and
how long until it, or that it is past."
  (cond ((not (numberp resets)) nil)
        ((<= resets now) "reset since")
        (t (format "%s (in %s)" (format-time-string (if (< (- resets now) 86400) "%H:%M" "%a %H:%M") resets)
                   (romacs-agent-limits--in (- resets now))))))

(defun romacs-agent-limits--sessions (name)
  "The sessions running under instance NAME now: how many, and how many
of them are in a turn."
  (let ((live 0) (busy 0))
    (dolist (session (romacs-agent-sessions))
      (when (and (equal (romacs-agent-provider session) name)
                 (process-live-p (romacs-agent-connection session)))
        (cl-incf live)
        (when (memq (romacs-agent-state session) '(running waiting-approval)) (cl-incf busy))))
    (cons live busy)))

(defun romacs-agent-limits--window (window now)
  "WINDOW, an (ID . WINDOW) of an account's limits, as a row as of NOW:
its :id, :label, :kind, :used, :resets, :scope, :past (reset since, its use no
longer known) and :pace (`romacs-agent-usage-pace')."
  (let ((props (cdr window)))
    (list :id (car window) :label (or (plist-get props :label) (car window)) :kind (plist-get props :kind)
          :used (plist-get props :used) :resets (plist-get props :resets) :scope (plist-get props :scope)
          :past (romacs-agent-usage-past-p props now)
          :pace (romacs-agent-usage-pace props now))))

(defun romacs-agent-limits-account (instance pick now)
  "INSTANCE's account as a row as of NOW, PICK the name of its pool's
pick: :name, :pick, :room, :status, :reason (its sign-in refused), :live
and :busy (its sessions), :plan, :time (last checked, nil for never),
:paused (why it cannot be asked now) and :windows
\(`romacs-agent-limits--window')."
  (let* ((name (plist-get instance :name))
         (room (romacs-agent-room-of name))
         (sessions (romacs-agent-limits--sessions name))
         (time (plist-get room :time)))
    (list :name name :harness (plist-get instance :harness) :pick (equal name pick)
          :room (romacs-agent-room name) :status (plist-get room :status) :reason (plist-get room :reason)
          :live (car sessions) :busy (cdr sessions) :plan (plist-get room :plan)
          :time (and (numberp time) (> time 0) time) :paused (plist-get room :paused)
          :windows (mapcar (lambda (w) (romacs-agent-limits--window w now)) (plist-get room :windows)))))

(defun romacs-agent-limits-accounts (harness now)
  "HARNESS's accounts in their pool's order as rows as of NOW
\(`romacs-agent-limits-account')."
  (let ((pick (plist-get (romacs-agent-pool-pick harness) :name)))
    (mapcar (lambda (i) (romacs-agent-limits-account i pick now)) (romacs-agent-pool harness))))

(defun romacs-agent-limits-harnesses ()
  "Every harness with an enabled account, in the order they were defined."
  (let ((enabled (mapcar (lambda (i) (plist-get i :harness))
                         (cl-remove-if-not (lambda (i) (plist-get i :enabled)) (romacs-agent-instances)))))
    (cl-remove-if-not (lambda (h) (memq h enabled)) (reverse (mapcar #'car romacs-agent--drivers)))))

(defun romacs-agent-limits--fullest (account)
  "ACCOUNT's fullest window that can refuse it, not past its reset, or nil."
  (car (sort (cl-remove-if (lambda (w) (or (plist-get w :past) (plist-get w :scope))) (plist-get account :windows))
             (lambda (a b) (> (plist-get a :used) (plist-get b :used))))))

(defun romacs-agent-limits--others (spent refused paused)
  "What a suggestion adds of the SPENT, REFUSED and PAUSED accounts."
  (concat (if spent (format "; %s at the limit" (mapconcat (lambda (a) (plist-get a :name)) spent ", ")) "")
          (if refused (format "; %s's sign-in refused" (mapconcat (lambda (a) (plist-get a :name)) refused ", ")) "")
          (if paused (format "; %s not asked now (%s)" (mapconcat (lambda (a) (plist-get a :name)) paused ", ")
                             (plist-get (car paused) :paused))
            "")))

(defun romacs-agent-limits--suggestion (harness accounts now)
  "A line saying where HARNESS's new work goes, ACCOUNTS its rows
\(`romacs-agent-limits-accounts'), as of NOW."
  (let* ((pick (cl-find-if (lambda (a) (plist-get a :pick)) accounts))
         (refused (cl-remove-if-not (lambda (a) (eq (plist-get a :status) 'unavailable)) accounts))
         (spent (cl-remove-if (lambda (a) (or (plist-get a :room) (memq a refused))) accounts))
         (paused (cl-remove-if-not (lambda (a) (plist-get a :paused)) accounts)))
    (cond
     ((null accounts) (format "No %s account is enabled." harness))
     ((null pick) (format "Every %s account's sign-in is refused: sign in again." harness))
     ((cl-every (lambda (a) (and (null (plist-get a :time)) (null (plist-get a :windows)))) accounts)
      (format "No limit reported yet: new work goes to %s." (plist-get pick :name)))
     ((= (+ (length spent) (length refused)) (length accounts))
      (let ((first (car (sort (copy-sequence spent)
                              (lambda (a b) (< (or (plist-get (romacs-agent-room-of (plist-get a :name)) :resets) most-positive-fixnum)
                                               (or (plist-get (romacs-agent-room-of (plist-get b :name)) :resets) most-positive-fixnum)))))))
        (format "Every %s account is at its limit%s: %s is back first%s." harness
                (if refused " or its sign-in refused" "") (plist-get first :name)
                (let ((resets (plist-get (romacs-agent-room-of (plist-get first :name)) :resets)))
                  (if (numberp resets) (format ", in %s" (romacs-agent-limits--in (- resets now))) "")))))
     (t
      (let ((full (romacs-agent-limits--fullest pick)))
        (concat (format "New work goes to %s" (plist-get pick :name))
                (if (and full (>= (plist-get full :used) 0.8))
                    (format " (%s at %d%%%s)" (plist-get full :label) (round (* 100 (plist-get full :used)))
                            (if (numberp (plist-get full :resets))
                                (format ", resets in %s" (romacs-agent-limits--in (- (plist-get full :resets) now)))
                              ""))
                  "")
                (romacs-agent-limits--others spent refused paused)
                "."))))))

(defun romacs-agent-limits--window-object (window now)
  "WINDOW, a row (`romacs-agent-limits--window'), as the tool says it."
  (romacs-mcp--object
   "window" (plist-get window :label)
   "used" (if (plist-get window :past) :null (round (* 100 (plist-get window :used))))
   "resets" (or (romacs-agent-limits--reset (plist-get window :resets) now) :null)
   "model" (let ((scope (plist-get window :scope))) (if (stringp scope) scope :null))))

(defun romacs-agent-limits--account-object (account now)
  "ACCOUNT, a row (`romacs-agent-limits-account'), as the tool says it."
  (romacs-mcp--object
   "account" (plist-get account :name)
   "pick" (if (plist-get account :pick) t :false)
   "room" (if (plist-get account :room) t :false)
   "sessions" (plist-get account :live) "busy" (plist-get account :busy)
   "plan" (or (plist-get account :plan) :null)
   "windows" (vconcat (mapcar (lambda (w) (romacs-agent-limits--window-object w now)) (plist-get account :windows)))
   "checked" (if (plist-get account :time) (format-time-string "%FT%T%z" (plist-get account :time)) :null)
   "paused" (or (plist-get account :paused) :null)))

(defun romacs-agent-limits-report (&optional harnesses)
  "Each harness's accounts and their limits, of HARNESSES (symbols;
default every harness with an enabled account): a list of tables, one a
harness."
  (let ((now (float-time)))
    (mapcar (lambda (harness)
              (let ((accounts (romacs-agent-limits-accounts harness now)))
                (romacs-mcp--object
                 "harness" (symbol-name harness)
                 "suggestion" (romacs-agent-limits--suggestion harness accounts now)
                 "accounts" (vconcat (mapcar (lambda (a) (romacs-agent-limits--account-object a now)) accounts)))))
            (or harnesses (romacs-agent-limits-harnesses)))))

(defun romacs-agent-limits--tool (arguments)
  (romacs-mcp--instance arguments)
  (let ((harness (gethash "harness" arguments)))
    (when (and harness (not (gethash (intern-soft harness) romacs-agent--driver-table)))
      (user-error "No harness %s" harness))
    (romacs-mcp--object "harnesses" (vconcat (romacs-agent-limits-report (and harness (list (intern harness))))))))

(romacs-mcp-register-tool
 "romacs_limits"
 "Each harness's accounts in their pool's order: each usage window it knows (Session, Weekly, Weekly · <model>, \
Monthly spend) with its use in percent and reset (a window not known is left out, never 0%; one past its reset says \
so, its use null; model names the one model a scoped window limits), the account's plan, when its limits were last \
checked, paused when they cannot be asked now (its sign-in lapsed with no session to ask: its windows are then as of \
that check), its live sessions (and how many are in a turn), whether new work draws on it now (pick), and a line per \
harness saying where new work goes. Turns report usage, and an account at its limit is asked again every few minutes \
(of one of its sessions, else of its harness's usage endpoint), so one that reset early gets room. harness: one \
harness (claude, codex)."
 (romacs-mcp--schema '(("instance" . "string") ("harness" . "string")) nil)
 #'romacs-agent-limits--tool
 (romacs-mcp--object "readOnlyHint" t))

(provide 'romacs-agent-limits)
;;; romacs-agent-limits.el ends here

;;; romacs-agent-usage.el --- An account's usage limits, one shape for every harness  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; What harnesses report of an account's usage limits, and how their
;; reports fold into what is known of it, as T3 Code does.  Values only:
;; the table, the file and the clock are `romacs-agent-note-room''s.
;;
;; An account's limits are a plist of
;;   :time     when they were last checked, seconds since the epoch
;;             (0: never);
;;   :windows  (ID . WINDOW) each, ordered by kind, then id;
;;   :plan     the account's plan, when its harness says;
;;   :paused   why they cannot be asked now, or nil: its windows are
;;             then those of :time.
;; A WINDOW is a plist of :kind (session, weekly, monthly or other),
;; :label, :used (a fraction), :resets (seconds since the epoch, or nil),
;; :minutes (its length, when known) and :scope: the model it alone
;; limits, or `credits' for use paid beyond the plan.  A scoped window
;; never refuses its account.
;; A report, a `rate-limit' event, carries :windows as above, :time and,
;; when it names every window, :snapshot t: a snapshot replaces the
;; windows, any other report patches the windows it names.  A report of
;; :paused REASON alone says the limits could not be asked.

;;; Code:

(require 'cl-lib)
(require 'seq)

(defconst romacs-agent-usage-overage "seven_day_overage_included"
  "The window a turn's report names for the model its account's plan
includes beyond the plan's limits: a snapshot gives this id to the first
model-scoped window it names, so the turn's report finds it.")

(defconst romacs-agent-usage--lengths '(("five_hour" . 300) ("seven_day" . 10080))
  "Minutes long each window is that harnesses name the same way.")

(defconst romacs-agent-usage--kinds '(session weekly monthly other)
  "The kinds of windows, in the order they are listed.")

(defun romacs-agent-usage--kind (minutes)
  "The kind of a window MINUTES long."
  (cond ((not (numberp minutes)) 'other)
        ((>= minutes 43200) 'monthly)
        ((>= minutes 10080) 'weekly)
        (t 'session)))

(defun romacs-agent-usage--label (kind id)
  "What a window of KIND, ID, is called when its harness names it no better."
  (pcase kind ('session "Session") ('weekly "Weekly") ('monthly "Monthly") (_ id)))

(defun romacs-agent-usage-window (id used resets &rest props)
  "Window ID, USED (a fraction, clamped to 0..1) until RESETS (seconds
since the epoch, or nil), as (ID . WINDOW).  PROPS may give :minutes,
known by ID otherwise, :kind, by its length otherwise, :label, by its
kind otherwise, :resets-in (seconds from the report's time when RESETS
is nil), and :scope."
  (let* ((minutes (or (plist-get props :minutes) (cdr (assoc id romacs-agent-usage--lengths))))
         (kind (or (plist-get props :kind) (romacs-agent-usage--kind minutes)))
         (resets-in (plist-get props :resets-in)))
    (cons id (append (list :kind kind :label (or (plist-get props :label) (romacs-agent-usage--label kind id))
                           :used (min 1.0 (max 0.0 (float used))) :resets resets)
                     (and (null resets) (numberp resets-in) (list :resets-in resets-in))
                     (and minutes (list :minutes minutes))
                     (and (plist-get props :scope) (list :scope (plist-get props :scope)))))))

(defun romacs-agent-usage--sorted (windows)
  "WINDOWS ordered by kind, then id."
  (cl-flet ((rank (w) (or (cl-position (plist-get (cdr w) :kind) romacs-agent-usage--kinds) 9)))
    (sort (copy-sequence windows)
          (lambda (a b) (or (< (rank a) (rank b)) (and (= (rank a) (rank b)) (string< (car a) (car b))))))))

(defun romacs-agent-usage--without (plist keys)
  (cl-loop for (key value) on plist by #'cddr unless (memq key keys) append (list key value)))

(defun romacs-agent-usage--placed (windows reported)
  "The REPORTED windows a patch of WINDOWS can place: all but
`romacs-agent-usage-overage' while no snapshot has named it."
  (seq-filter (lambda (w) (or (not (equal (car w) romacs-agent-usage-overage)) (assoc (car w) windows)))
              reported))

(defun romacs-agent-usage--patched (windows reported time)
  "WINDOWS with REPORTED ones as of TIME: a known window takes the use and
the reset reported (its reset kept when none is and it is still ahead),
and keeps what it is; an unknown one is added."
  (append (mapcar (pcase-lambda (`(,id . ,old))
                    (if-let* ((window (cdr (assoc id reported))))
                        (cons id (append (list :used (plist-get window :used)
                                               :resets (or (plist-get window :resets)
                                                           (and (not (romacs-agent-usage-past-p old time))
                                                                (plist-get old :resets))))
                                         (romacs-agent-usage--without old '(:used :resets))))
                      (cons id old)))
                  windows)
          (seq-remove (lambda (w) (assoc (car w) windows)) reported)))

(defun romacs-agent-usage--resolve (windows time)
  "Resolve any relative `:resets-in' offsets in WINDOWS against TIME."
  (mapcar (pcase-lambda (`(,id . ,window))
            (let ((in (plist-get window :resets-in)))
              (if (and (numberp in) (numberp time))
                  (cons id (append (list :resets (or (plist-get window :resets) (+ time in)))
                                   (romacs-agent-usage--without window '(:resets :resets-in))))
                (cons id window))))
          windows))

(defun romacs-agent-usage-apply (known report time)
  "KNOWN limits with REPORT, made at TIME, folded in; nil when it is older
than KNOWN's check (a replay's) or names no window it can place."
  (let* ((windows (romacs-agent-usage--resolve (plist-get report :windows) time))
         (placed (romacs-agent-usage--placed (plist-get known :windows) windows)))
    (cond
     ((and known (> (or (plist-get known :time) 0) time)) nil)
     ((plist-get report :paused)
      (unless (equal (plist-get known :paused) (plist-get report :paused))
        (append (list :paused (plist-get report :paused))
                (if known (romacs-agent-usage--without known '(:paused)) (list :time 0)))))
     ((plist-get report :snapshot)
      (list :time time :windows (romacs-agent-usage--sorted windows)
            :plan (or (plist-get report :plan) (plist-get known :plan))))
     (placed
      (list :time time
            :windows (romacs-agent-usage--sorted (romacs-agent-usage--patched (plist-get known :windows) placed time))
            :plan (or (plist-get report :plan) (plist-get known :plan)))))))

(defun romacs-agent-usage-past-p (window now)
  "Whether WINDOW has reset by NOW."
  (let ((resets (plist-get window :resets))) (and (numberp resets) (<= resets now))))

(defun romacs-agent-usage-summary (limits now)
  "What LIMITS say of their account as of NOW: :status `rejected' while
an unscoped window not reset since is full, its :resets the latest of
those windows' (nil when one's is not known); else `allowed', its
:resets the latest reset of a full window that has passed (what tells
that its room came back), or the fullest window's.  :window and :used
are that window's."
  (let* ((own (seq-remove (lambda (w) (plist-get (cdr w) :scope)) (plist-get limits :windows)))
         (full (seq-filter (lambda (w) (>= (plist-get (cdr w) :used) 1.0)) own))
         (spent (seq-remove (lambda (w) (romacs-agent-usage-past-p (cdr w) now)) full))
         (live (seq-remove (lambda (w) (romacs-agent-usage-past-p (cdr w) now)) own))
         (latest (lambda (a b) (let ((ra (plist-get (cdr a) :resets)) (rb (plist-get (cdr b) :resets)))
                                 (or (null ra) (and rb (> ra rb))))))
         (pick (car (cond (spent (sort (copy-sequence spent) latest))
                          (full (sort (copy-sequence full) latest))
                          (t (sort (copy-sequence live) (lambda (a b) (> (plist-get (cdr a) :used)
                                                                         (plist-get (cdr b) :used)))))))))
    (append (list :status (if spent 'rejected 'allowed))
            (and pick (list :window (car pick) :used (plist-get (cdr pick) :used)
                            :resets (plist-get (cdr pick) :resets))))))

(defun romacs-agent-usage-gist (limits now)
  "What of LIMITS a restarted server needs as of NOW: whether the account
is spent and until when, which windows there are, its plan and pause."
  (let ((summary (romacs-agent-usage-summary limits now)))
    (list (plist-get summary :status) (plist-get summary :resets) (mapcar #'car (plist-get limits :windows))
          (plist-get limits :plan) (plist-get limits :paused))))

(defun romacs-agent-usage-pace (window now)
  "How WINDOW is used for the time it has run as of NOW: (ELAPSED . PACE),
ELAPSED the share of its length gone, PACE `ahead' (used faster than
that), `on' or `under'; nil when its length or reset is not known."
  (let ((minutes (plist-get window :minutes)) (resets (plist-get window :resets)))
    (when (and (numberp minutes) (numberp resets) (> resets now))
      (let* ((elapsed (min 1.0 (max 0.0 (- 1.0 (/ (- resets now) (* 60.0 minutes))))))
             (used (plist-get window :used)))
        (cons elapsed (cond ((> used (+ elapsed 0.05)) 'ahead) ((< used (- elapsed 0.05)) 'under) (t 'on)))))))

(defun romacs-agent-usage--old-name (name)
  "NAME, a window's as reports of before named it, as windows are now."
  (pcase name ("300 minutes" "five_hour") ("10080 minutes" "seven_day") (_ name)))

(defun romacs-agent-usage--old-window (name report)
  "Window NAME as an older Romacs kept it (REPORT of :status :used
:resets), now; nil for one whose use is not known, one never used with no
reset (an empty answer's) and an overage one, which no snapshot named."
  (let* ((full (eq (plist-get report :status) 'rejected))
         (used (if full 1.0 (plist-get report :used)))
         (resets (plist-get report :resets)))
    (when (and (numberp used) (not (string-match-p "overage" name)) (or (> used 0) resets))
      (romacs-agent-usage-window (romacs-agent-usage--old-name name) used resets))))

(defun romacs-agent-usage-upgrade (entry)
  "ENTRY, an account's limits as kept, in the shape of now: an older
Romacs kept its :status and windows of (NAME :status :used :resets) or,
older still, its one window at the top."
  (if (not (plist-member entry :status))
      entry
    (let ((old (or (plist-get entry :windows)
                   (list (cons (or (plist-get entry :window) "limit") entry)))))
      (list :time (plist-get entry :time)
            :windows (romacs-agent-usage--sorted
                      (delq nil (mapcar (lambda (w) (romacs-agent-usage--old-window (car w) (cdr w))) old)))))))

(provide 'romacs-agent-usage)
;;; romacs-agent-usage.el ends here

;;; diary-lib.el --- Diary sexps for Org agenda entries  -*- lexical-binding: t -*-

;; Copyright (C) 1989-1990, 1992-1995, 2001-2026 Free Software Foundation, Inc.
;; SPDX-License-Identifier: GPL-3.0-or-later

;; Keywords: calendar

;;; Commentary:

;; The diary sexps Org's `%%(...)' entries call (`diary-anniversary',
;; `diary-block', `diary-cyclic', `diary-date', `diary-float'), the
;; evaluator that runs one for a date, and the time parser timers use.
;; A sexp reads the dynamic variables `date' (the day asked about) and
;; `entry' (its text), and returns nil, or the entry or (MARK . ENTRY)
;; when it applies.  Its date arguments are in `calendar-date-style''s
;; order.  There is no diary file, diary mode or diary display
;; (ledger/divergences/CAL-FLOATER.md).

;;; Code:

(require 'calendar)

(defcustom diary-unknown-time -9999
  "What `diary-entry-time' returns for a string with no time it knows."
  :type 'integer
  :group 'calendar)

(defun diary-sexp-entry (sexp entry date)
  "Run SEXP, a string, as a diary sexp for DATE with ENTRY as its text.
Return the text it gives: a string, (MARK . STRING), ENTRY when it
returns another non-nil value, or nil when it does not apply.  A failing
sexp warns and gives nil, unless `calendar-debug-sexp' is non-nil."
  (let ((result
         (calendar-dlet ((date date) (entry entry))
           (if calendar-debug-sexp
               (let ((debug-on-error t))
                 (eval (car (read-from-string sexp)) t))
             (condition-case err
                 (eval (car (read-from-string sexp)) t)
               (error
                (display-warning 'diary (format "Bad diary sexp %s:\nError: %S\n" sexp err) :error)
                nil))))))
    (cond ((stringp result) result)
          ((and (consp result) (stringp (cdr result))) result)
          (result entry))))

(defun diary-make-date (a b c)
  "The date (MONTH DAY YEAR) of A B C, in `calendar-date-style''s order."
  (pcase calendar-date-style
    ('iso (list b c a))
    ('european (list b a c))
    (_ (list a b c))))

(defun diary-ordinal-suffix (n)
  "The ordinal suffix of N: \"st\", \"nd\", \"rd\" or \"th\"."
  (if (or (memq (% n 100) '(11 12 13)) (< 3 (% n 10)))
      "th"
    (aref ["th" "st" "nd" "rd"] (% n 10))))

(defun diary-entry-time (s)
  "The time at the start of string S as an integer HHMM: 1325 for 1:25pm.
Knows XXXX, X:XX and XX:XX (24-hour), XXam, XXpm, XX:XXam and XX:XXpm, in
either case, with `.' allowed for `:'.  `diary-unknown-time' otherwise."
  (let (case-fold-search)
    (cond ((string-match "\\`[ \t\n]*\\([0-9]?[0-9]\\)[:.]?\\([0-9][0-9]\\)\\(\\>\\|[^ap]\\)" s)
           (+ (* 100 (string-to-number (match-string 1 s))) (string-to-number (match-string 2 s))))
          ((string-match "\\`[ \t\n]*\\([0-9]?[0-9]\\)\\([ap]\\)m\\>" s)
           (+ (* 100 (% (string-to-number (match-string 1 s)) 12))
              (if (equal ?a (downcase (aref s (match-beginning 2)))) 0 1200)))
          ((string-match "\\`[ \t\n]*\\([0-9]?[0-9]\\)[:.]\\([0-9][0-9]\\)\\([ap]\\)m\\>" s)
           (+ (* 100 (% (string-to-number (match-string 1 s)) 12))
              (string-to-number (match-string 2 s))
              (if (equal ?a (downcase (aref s (match-beginning 3)))) 0 1200)))
          (t diary-unknown-time))))

;;;; The sexps, called by `diary-sexp-entry' with `date' and `entry' bound

(defun diary--matches-p (value field)
  "Whether VALUE fits FIELD: a list of values, a value, or t for any."
  (or (eq field t) (equal value field) (and (listp field) (memq value field))))

(defun diary-date (month day year &optional mark)
  "Diary sexp: the entry applies on MONTH DAY YEAR, each an integer, a list
of them, or t for any; in `calendar-date-style''s order.  MARK is the
mark returned with it."
  (with-no-warnings (defvar date) (defvar entry))
  (let ((ddate (diary-make-date month day year)))
    (and (diary--matches-p (calendar-extract-day date) (calendar-extract-day ddate))
         (diary--matches-p (calendar-extract-month date) (calendar-extract-month ddate))
         (diary--matches-p (calendar-extract-year date) (calendar-extract-year ddate))
         (cons mark entry))))

(defun diary-block (m1 d1 y1 m2 d2 y2 &optional mark)
  "Diary sexp: the entry applies from M1 D1 Y1 through M2 D2 Y2, in
`calendar-date-style''s order.  MARK is the mark returned with it."
  (with-no-warnings (defvar date) (defvar entry))
  (let ((d (calendar-absolute-from-gregorian date)))
    (and (<= (calendar-absolute-from-gregorian (diary-make-date m1 d1 y1)) d
             (calendar-absolute-from-gregorian (diary-make-date m2 d2 y2)))
         (cons mark entry))))

(defun diary-anniversary (month day &optional year mark)
  "Diary sexp: the entry applies on the anniversaries of MONTH DAY YEAR, in
`calendar-date-style''s order; February 29 is March 1 in other years.
`%d' in the entry is the years since, `%s' its ordinal suffix.  MARK is
the mark returned with it."
  (with-no-warnings (defvar date) (defvar entry))
  (let* ((ddate (diary-make-date month day year))
         (dd (calendar-extract-day ddate))
         (mm (calendar-extract-month ddate))
         (yy (calendar-extract-year ddate))
         (y (calendar-extract-year date))
         (diff (if yy (- y yy) 100)))
    (and (= mm 2) (= dd 29) (not (calendar-leap-year-p y))
         (setq mm 3 dd 1))
    (and (> diff 0) (calendar-date-equal (list mm dd y) date)
         (cons mark (format entry diff (diary-ordinal-suffix diff))))))

(defun diary-cyclic (n month day year &optional mark)
  "Diary sexp: the entry applies every N days from MONTH DAY YEAR, in
`calendar-date-style''s order.  `%d' in the entry is the repetitions
since, `%s' its ordinal suffix.  MARK is the mark returned with it."
  (with-no-warnings (defvar date) (defvar entry))
  (or (> n 0) (user-error "Day count must be positive"))
  (let* ((diff (- (calendar-absolute-from-gregorian date)
                  (calendar-absolute-from-gregorian (diary-make-date month day year))))
         (cycle (/ diff n)))
    (and (>= diff 0) (zerop (% diff n))
         (cons mark (format entry cycle (diary-ordinal-suffix cycle))))))

(defun diary--float-base-day (month n day m y)
  "The base day `diary-float' counts from in month M of year Y: DAY, else
the first day for a positive N, else the last; nil when M is not one of
MONTH (an integer, a list of them, or t)."
  (and (diary--matches-p m month)
       (or day (if (> n 0) 1 (calendar-last-day-of-month m y)))))

(defun diary-float (month dayname n &optional day mark)
  "Diary sexp: the entry applies on the Nth DAYNAME (0 for Sunday) after
MONTH DAY when N is positive, before it when negative.  DAY is 1 by
default for a positive N, else the month's last day.  MONTH is an
integer, a list of them, or t for any.  MARK is the mark returned with it."
  (with-no-warnings (defvar date) (defvar entry))
  (and (= dayname (calendar-day-of-week date))
       (let* ((limit (calendar-nth-named-absday (- n) dayname (calendar-extract-month date)
                                                (calendar-extract-year date) (calendar-extract-day date)))
              ;; The first and last base dates the entry could count from.
              (first (calendar-gregorian-from-absolute (if (> n 0) (- limit 6) limit)))
              (last (calendar-gregorian-from-absolute (if (> n 0) limit (+ limit 6))))
              (m1 (calendar-extract-month first)) (d1 (calendar-extract-day first))
              (y1 (calendar-extract-year first))
              (m2 (calendar-extract-month last)) (d2 (calendar-extract-day last))
              (y2 (calendar-extract-year last)))
         (and (if (and (= m1 m2) (= y1 y2))
                  (let ((d (diary--float-base-day month n day m1 y1)))
                    (and d (<= d1 d d2)))
                (let ((b1 (diary--float-base-day month n day m1 y1))
                      (b2 (diary--float-base-day month n day m2 y2)))
                  (or (and b1 (<= d1 b1)) (and b2 (<= b2 d2)))))
              (cons mark entry)))))

(provide 'diary-lib)

;;; diary-lib.el ends here

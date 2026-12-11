;;; holidays.el --- Holidays: the forms, the lists, and which fall on a day  -*- lexical-binding: t -*-

;; Copyright (C) 1989-1990, 1992-1994, 1997, 2001-2026 Free Software Foundation, Inc.
;; SPDX-License-Identifier: GPL-3.0-or-later

;; Keywords: holidays, calendar

;;; Commentary:

;; `calendar-holidays' lists holiday forms; `calendar-check-holidays'
;; says which fall on a date (Org's `%%(org-calendar-holiday)' calls it).
;; A form runs with `displayed-month' and `displayed-year' bound to the
;; middle of a window of `calendar-total-months' months, as GNU's did,
;; and returns the ((MONTH DAY YEAR) STRING) entries visible there, so
;; users' own forms keep working.  The forms are Gregorian and Julian:
;; fixed and floating days, Easter (Western and Orthodox), Advent and
;; sexps.  The Hebrew, Islamic, Bahá'í, Chinese and solar holidays are
;; gone with their calendars (ledger/divergences/CAL-FLOATER.md).

;;; Code:

(require 'calendar)

(defgroup holidays nil
  "Holidays support in the calendar."
  :prefix "holiday-"
  :group 'calendar)

(defcustom calendar-christian-all-holidays-flag nil
  "Non-nil means `holiday-christian-holidays' lists the minor holidays too."
  :type 'boolean
  :group 'holidays)

(defun holidays--set-calendar-holidays (sym val)
  "Set SYM to VAL and recompute `calendar-holidays' unless customized."
  (custom-set-default sym val)
  (when (get 'calendar-holidays 'standard-value)
    (custom-reevaluate-setting 'calendar-holidays)))

;;;###autoload
(defcustom holiday-general-holidays
  '((holiday-fixed 1 1 "New Year's Day")
    (holiday-float 1 1 3 "Martin Luther King Day")
    (holiday-fixed 2 2 "Groundhog Day")
    (holiday-fixed 2 14 "Valentine's Day")
    (holiday-float 2 1 3 "President's Day")
    (holiday-fixed 3 17 "St. Patrick's Day")
    (holiday-fixed 4 1 "April Fools' Day")
    (holiday-float 5 0 2 "Mother's Day")
    (holiday-float 5 1 -1 "Memorial Day")
    (holiday-fixed 6 14 "Flag Day")
    (holiday-float 6 0 3 "Father's Day")
    (holiday-fixed 7 4 "Independence Day")
    (holiday-float 9 1 1 "Labor Day")
    (holiday-float 10 1 2 "Columbus Day")
    (holiday-fixed 10 31 "Halloween")
    (holiday-fixed 11 11 "Veteran's Day")
    (holiday-float 11 4 4 "Thanksgiving"))
  "General holidays; the default is the United States'.
See `calendar-holidays' for the forms.  Set it with `setopt' or Customize."
  :set #'holidays--set-calendar-holidays
  :type 'sexp
  :group 'holidays)
;;;###autoload
(put 'holiday-general-holidays 'risky-local-variable t)

;;;###autoload
(defcustom holiday-local-holidays nil
  "Local holidays.  See `calendar-holidays' for the forms."
  :set #'holidays--set-calendar-holidays
  :type 'sexp
  :group 'holidays)
;;;###autoload
(put 'holiday-local-holidays 'risky-local-variable t)

;;;###autoload
(defcustom holiday-other-holidays nil
  "Your own holidays.  See `calendar-holidays' for the forms."
  :set #'holidays--set-calendar-holidays
  :type 'sexp
  :group 'holidays)
;;;###autoload
(put 'holiday-other-holidays 'risky-local-variable t)

;;;###autoload
(defcustom holiday-christian-holidays
  '((holiday-easter-etc)
    (holiday-fixed 12 25 "Christmas")
    (if calendar-christian-all-holidays-flag
        (append
         (holiday-fixed 1 6 "Epiphany")
         (holiday-julian 12 25 "Christmas (Julian calendar)")
         (holiday-greek-orthodox-easter)
         (holiday-fixed 8 15 "Assumption")
         (holiday-advent 0 "Advent"))))
  "Christian holidays; the minor ones when `calendar-christian-all-holidays-flag'.
See `calendar-holidays' for the forms."
  :set #'holidays--set-calendar-holidays
  :type 'sexp
  :group 'holidays)
;;;###autoload
(put 'holiday-christian-holidays 'risky-local-variable t)

;;;###autoload
(defcustom calendar-holidays
  (append holiday-general-holidays holiday-local-holidays
          holiday-other-holidays holiday-christian-holidays)
  "The holiday forms `calendar-check-holidays' runs.
Each form returns a list of ((MONTH DAY YEAR) STRING) entries for the
dates it gives in the window of months round `displayed-month' and
`displayed-year': (holiday-fixed MONTH DAY STRING), (holiday-float MONTH
DAYNAME N STRING &optional DAY), (holiday-easter-etc N STRING),
\(holiday-greek-orthodox-easter N STRING), (holiday-advent N STRING),
\(holiday-julian MONTH DAY STRING), (holiday-sexp SEXP STRING), or any
form returning such entries."
  :type 'sexp
  :group 'holidays)
;;;###autoload
(put 'calendar-holidays 'risky-local-variable t)

;;;; The window the forms answer for

(defvar displayed-month nil "The middle month of the window holiday forms answer for.")
(defvar displayed-year nil "The year of `displayed-month'.")
(defvar calendar-total-months 3 "How many months the holiday forms' window holds.")

(defun calendar-get-month-range ()
  "The window's first and last months, as (M1 Y1 M2 Y2)."
  (let* ((y1 displayed-year)
         (y2 displayed-year)
         (m1 (1- displayed-month))
         (m2 (% (+ (1- m1) calendar-total-months) 12)))
    (if (= m2 0) (setq m2 12))
    (cond ((> m1 1) (when (< m2 m1) (setq y2 (1+ y1))))
          ((= m1 0) (setq m1 12 y1 (1- y1))))
    (list m1 y1 m2 y2)))

(defun calendar--month-overlap-p (m1 m2 mon n)
  "Return non-nil if months [M1, M2] meet [MON, MON+N]."
  (if (zerop n)
      (<= m1 mon m2)
    (setq n (+ mon n))
    (if (<= n 12)
        (<= (max m1 mon) (min m2 n))
      (or (<= (max m1 1) (min m2 (- n 12)))
          (<= (max m1 mon) (min m2 12))))))

(defun calendar-month-visible-p (month &optional n)
  "The year MONTH is in when it is in the window; with N non-zero, the
list of years in the window of MONTH through MONTH+N."
  (or n (setq n 0))
  (pcase-let ((`(,m1 ,y1 ,m2 ,y2) (calendar-get-month-range))
              (r nil))
    (if (= y1 y2)
        (if (calendar--month-overlap-p m1 m2 month n) (push y1 r))
      (if (calendar--month-overlap-p 1 m2 month n) (push y2 r))
      (if (calendar--month-overlap-p m1 12 month n) (push y1 r)))
    (if (zerop n) (car r) r)))

(defun calendar-date-is-visible-p (date)
  "Return non-nil if DATE is valid and in the window."
  (and (calendar-date-is-valid-p date)
       (< -2 (calendar-interval displayed-month displayed-year
                                (calendar-extract-month date) (calendar-extract-year date))
          (1- calendar-total-months))))

(defun holiday-filter-visible-calendar (hlist)
  "The entries of HLIST, ((DATE) TEXT) lists, whose dates are in the window."
  (delq nil (mapcar (lambda (p) (and (car p) (calendar-date-is-visible-p (car p)) p)) hlist)))

;;;; Which holidays fall when

(defvar holiday--reported nil
  "Failing holiday forms already reported, so each is reported once.")

(defun holiday--run (form)
  "The entries holiday FORM gives, or nil, reported once, when it fails."
  (if calendar-debug-sexp
      (let ((debug-on-error t)) (eval form t))
    (condition-case err
        (eval form t)
      (error
       (unless (member form holiday--reported)
         (push form holiday--reported)
         (display-warning 'holidays (format "Bad holiday list item: %s\nError: %s\n" form err) :error))
       nil))))

(defun calendar-holiday-list ()
  "The holidays `calendar-holidays' gives in the window, sorted by date."
  (let (res)
    (dolist (form calendar-holidays)
      (when-let* ((h (holiday--run form)))
        (setq res (append h res))))
    (sort res #'calendar-date-compare)))

;;;###autoload
(defun calendar-check-holidays (date)
  "The names of the holidays in `calendar-holidays' that fall on DATE,
\(MONTH DAY YEAR), or nil."
  (let ((displayed-month (calendar-extract-month date))
        (displayed-year (calendar-extract-year date))
        (calendar-total-months 1)
        holiday-list)
    (calendar-increment-month displayed-month displayed-year 1)
    (dolist (h (calendar-holiday-list) holiday-list)
      (when (calendar-date-equal date (car h))
        (setq holiday-list (append holiday-list (cdr h)))))))

;;;###autoload
(defun holiday-in-range (d1 d2)
  "The holidays from absolute day D1 to D2, as ((MONTH DAY YEAR) STRING)."
  (let* ((start (calendar-gregorian-from-absolute d1))
         (end (calendar-gregorian-from-absolute d2))
         (displayed-month (calendar-extract-month start))
         (displayed-year (calendar-extract-year start))
         (calendar-total-months 3)
         (windows (1+ (/ (calendar-interval displayed-month displayed-year
                                            (calendar-extract-month end) (calendar-extract-year end))
                         3)))
         holidays)
    (calendar-increment-month displayed-month displayed-year 1)
    (dotimes (_ windows)
      (setq holidays (append holidays (calendar-holiday-list)))
      (calendar-increment-month displayed-month displayed-year 3))
    (seq-filter (lambda (h) (<= d1 (calendar-absolute-from-gregorian (car h)) d2)) holidays)))

;;;; The forms

;;;###autoload
(defun holiday-fixed (month day string)
  "Holiday STRING on MONTH DAY (Gregorian), as (((MONTH DAY YEAR) STRING))
when that month is in the window, else nil."
  (when-let* ((y (calendar-month-visible-p month)))
    (list (list (list month day y) string))))

;;;###autoload
(defun holiday-float (month dayname n string &optional day)
  "Holiday STRING on the Nth DAYNAME (0 for Sunday) after MONTH DAY when N
is positive, before it when negative; DAY is 1 by default for a positive N,
else the month's last day.  As a list of ((MONTH DAY YEAR) STRING) in the
window."
  (pcase-let*
      ((`(,m1 ,y1 ,m2 ,y2) (calendar-get-month-range))
       ;; The first and last base dates whose holiday is in the window.
       (d1 (+ (calendar-nth-named-absday 1 dayname m1 y1) (* -7 n) (if (> n 0) 1 -7)))
       (d2 (+ (calendar-nth-named-absday -1 dayname m2 y2) (* -7 n) (if (> n 0) 7 -1)))
       (`(,d1m ,_ ,d1y) (calendar-gregorian-from-absolute d1))
       (`(,d2m ,_ ,d2y) (calendar-gregorian-from-absolute d2)))
    (let (years dates)
      (if (or (= d1y d2y) (>= month d1m)) (push d1y years))
      (if (and (/= d1y d2y) (<= month d2m)) (push d2y years))
      (dolist (y years)
        (let* ((d (or day (if (> n 0) 1 (calendar-last-day-of-month month y))))
               (base (calendar-absolute-from-gregorian (list month d y))))
          (when (<= d1 base d2)
            (push (list (calendar-nth-named-day n dayname month y d) string) dates))))
      dates)))

;;;###autoload
(defun holiday-sexp (sexp string)
  "Holiday STRING on the date SEXP gives for `year', in the window.
SEXP and STRING are forms over `year' and `date' respectively; a nil date
is no holiday."
  (pcase-let ((`(,_ ,y1 ,_ ,y2) (calendar-get-month-range)))
    (holiday-filter-visible-calendar
     (calendar-dlet (year date)
       (list (progn (setq year y1 date (eval sexp t))
                    (list date (if date (eval string t))))
             (when (/= y1 y2)
               (setq year y2 date (eval sexp t))
               (list date (if date (eval string t)))))))))

(defun holiday-after (ref n string)
  "Holiday STRING N days after (before, when negative) the absolute day
REF gives for a year, for each year in the window."
  (pcase-let ((`(,_ ,y1 ,_ ,y2) (calendar-get-month-range)))
    (holiday-filter-visible-calendar
     (list (list (calendar-gregorian-from-absolute (+ n (funcall ref y1))) string)
           (when (/= y1 y2)
             (list (calendar-gregorian-from-absolute (+ n (funcall ref y2))) string))))))

;;;###autoload
(defun holiday-advent (&optional n string)
  "Holiday STRING N days after Advent Sunday (before, when negative); with
no N, Advent itself."
  (if (not n)
      (holiday-advent 0 "Advent")
    (holiday-after (lambda (year)
                     (calendar-dayname-on-or-before 0 (calendar-absolute-from-gregorian (list 12 3 year))))
                   n string)))

(defconst holiday--easter-days
  '((-46 "Ash Wednesday") (-2 "Good Friday") (0 "Easter Sunday"))
  "The days round Easter `holiday-easter-etc' lists by default.")

(defconst holiday--easter-all-days
  '((-63 "Septuagesima Sunday") (-56 "Sexagesima Sunday") (-49 "Shrove Sunday")
    (-48 "Shrove Monday") (-47 "Shrove Tuesday") (-14 "Passion Sunday") (-7 "Palm Sunday")
    (-3 "Maundy Thursday") (35 "Rogation Sunday") (39 "Ascension Day")
    (49 "Pentecost (Whitsunday)") (50 "Whitmonday") (56 "Trinity Sunday") (60 "Corpus Christi"))
  "The days round Easter it lists too when `calendar-christian-all-holidays-flag'.")

;;;###autoload
(defun holiday-easter-etc (&optional n string)
  "Holiday STRING N days after Western Easter (before, when negative).
With no N, the days round Easter: `holiday--easter-days', and
`holiday--easter-all-days' when `calendar-christian-all-holidays-flag'."
  (if n
      (holiday-after #'holiday-easter-etc-abs n string)
    (mapcan (lambda (e) (apply #'holiday-easter-etc e))
            (append (and calendar-christian-all-holidays-flag holiday--easter-all-days)
                    holiday--easter-days))))

(defun holiday-easter-etc-abs (y)
  "The absolute day of Western Easter in year Y."
  (let* ((century (1+ (/ y 100)))
         ;; The age of the moon for April 5, by the Nicaean rule, with
         ;; Gregorian century and Metonic corrections.
         (shifted-epact (% (+ 14 (* 11 (% y 19)) (- (/ (* 3 century) 4))
                              (/ (+ 5 (* 8 century)) 25) (* 30 century))
                           30))
         (adjusted-epact (if (or (zerop shifted-epact)
                                 (and (= shifted-epact 1) (< 10 (% y 19))))
                             (1+ shifted-epact)
                           shifted-epact))
         (paschal-moon (- (calendar-absolute-from-gregorian (list 4 19 y)) adjusted-epact)))
    (calendar-dayname-on-or-before 0 (+ paschal-moon 7))))

;;;###autoload
(defun holiday-greek-orthodox-easter (&optional n string)
  "Holiday STRING N days after Orthodox Easter (before, when negative),
by the rule of the Council of Nicaea; with no N, Pascha itself."
  (holiday-after #'holiday-greek-orthodox-easter-abs (or n 0)
                 (or string "Pascha (Greek Orthodox Easter)")))

(defun holiday-greek-orthodox-easter-abs (y)
  "The absolute day of Orthodox Easter in Gregorian year Y."
  (let* ((julian-year (calendar-extract-year
                       (calendar-julian-from-absolute (calendar-absolute-from-gregorian (list 3 31 y)))))
         (shifted-epact (% (+ 14 (* 11 (% julian-year 19))) 30))
         (paschal-moon (- (calendar-julian-to-absolute (list 4 19 julian-year)) shifted-epact)))
    (calendar-dayname-on-or-before 0 (+ paschal-moon 7))))

;;;; The Julian calendar

(defun calendar-julian-to-absolute (date)
  "The absolute day of the Julian DATE, (MONTH DAY YEAR)."
  (let ((month (calendar-extract-month date))
        (year (calendar-extract-year date)))
    (+ (calendar-day-number date)
       ;; A Julian leap year that is no Gregorian one.
       (if (and (zerop (% year 100)) (not (zerop (% year 400))) (> month 2)) 1 0)
       (* 365 (1- year))
       (/ (1- year) 4)
       -2)))

(defun calendar-julian-from-absolute (date)
  "The Julian date (MONTH DAY YEAR) of the absolute day DATE."
  (let* ((approx (/ (+ date 2) 366))
         (year (+ approx (calendar-sum y approx
                                       (>= date (calendar-julian-to-absolute (list 1 1 (1+ y))))
                                       1)))
         (month (1+ (calendar-sum m 1
                                  (> date (calendar-julian-to-absolute
                                           (list m (if (and (= m 2) (zerop (% year 4))) 29
                                                     (aref [31 28 31 30 31 30 31 31 30 31 30 31] (1- m)))
                                                 year)))
                                  1))))
    (list month (- date (1- (calendar-julian-to-absolute (list month 1 year)))) year)))

;;;###autoload
(defun holiday-julian (month day string)
  "Holiday STRING on the Julian MONTH DAY, at the Gregorian dates in the window."
  (pcase-let ((`(,_ ,y1 ,_ ,y2) (calendar-get-month-range)))
    (holiday-filter-visible-calendar
     (mapcar (lambda (year)
               (list (calendar-gregorian-from-absolute
                      (calendar-julian-to-absolute (list month day year)))
                     string))
             (delete-dups (list (1- y1) y1 y2))))))

(provide 'holidays)

;;; holidays.el ends here

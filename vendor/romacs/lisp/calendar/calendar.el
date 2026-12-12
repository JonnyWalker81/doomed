;;; calendar.el --- Dates: Gregorian and ISO arithmetic, names and styles  -*- lexical-binding: t -*-

;; Copyright (C) 1988-1995, 1997, 2000-2026 Free Software Foundation, Inc.
;; SPDX-License-Identifier: GPL-3.0-or-later

;; Keywords: calendar

;;; Commentary:

;; The calendar's core: pure arithmetic on dates, which are lists
;; (MONTH DAY YEAR), and on absolute day numbers (days since the
;; imaginary Gregorian 12/31/1 BC), with the names, date styles and
;; date strings GNU's calendar gives them.  The functions keep GNU's
;; names and answers, so Org and other packages call them unchanged.
;;
;; The month view and its commands are calendar-floater.el (`calendar'
;; is autoloaded from there); diary sexps are diary-lib.el, holidays
;; holidays.el.  GNU's three-month window, diary file and display, and
;; the other calendar systems are gone (ledger/divergences/CAL-FLOATER.md).

;;; Code:

(defgroup calendar nil
  "Dates, the month view, diary sexps and holidays."
  :prefix "calendar-"
  :group 'applications)

(defgroup calendar-hooks nil
  "Calendar hooks."
  :prefix "calendar-"
  :group 'calendar)

(defmacro calendar-dlet (binders &rest body)
  "Like `dlet' over BINDERS around BODY, without warnings about the
unprefixed names diary sexps and holiday forms read."
  (declare (indent 1) (debug let))
  (let ((vars (mapcar (lambda (binder) (if (consp binder) (car binder) binder)) binders)))
    `(with-suppressed-warnings ((lexical ,@vars))
       (dlet ,binders ,@body))))

;;;; Options

(defcustom calendar-week-start-day 0
  "The day of the week on which a week in the calendar begins.
0 means Sunday (default), 1 means Monday, and so on."
  :type 'natnum)

(defcustom calendar-weekend-days '(0 6)
  "Days of the week considered weekend days: 0 means Sunday, 1 Monday."
  :type '(repeat integer))

(defcustom calendar-setup nil
  "The calendar's window setup, as GNU's calendar.el has it: nil, `one-frame',
`two-frames' or `calendar-only'.  Org's date prompt reads it
(`org-read-date' binds it around its calendar); the month view here
always uses a window of the selected frame."
  :type '(choice (const :tag "Standard Calendar display" nil)
                 (const :tag "Calendar and diary in separate frame" one-frame)
                 (const :tag "Calendar and diary in separate frames" two-frames)
                 (const :tag "Calendar only in separate frame" calendar-only)))

(defcustom calendar-debug-sexp nil
  "Non-nil means a diary sexp or holiday form that fails enters the debugger."
  :type 'boolean)

(defcustom calendar-iso-date-display-form
  '((format "%s-%.2d-%.2d" year (string-to-number month) (string-to-number day)))
  "Pseudo-pattern for a date in the ISO style; see `calendar-date-display-form'."
  :type 'sexp
  :risky t)

(defcustom calendar-european-date-display-form
  '((if dayname (concat dayname ", ")) day " " monthname " " year)
  "Pseudo-pattern for a date in the European style.
See `calendar-date-display-form'."
  :type 'sexp
  :risky t)

(defcustom calendar-american-date-display-form
  '((if dayname (concat dayname ", ")) monthname " " day ", " year)
  "Pseudo-pattern for a date in the American style.
See `calendar-date-display-form'."
  :type 'sexp
  :risky t)

(defvar calendar-date-style)

(defcustom calendar-date-display-form calendar-american-date-display-form
  "Pseudo-pattern governing how `calendar-date-string' writes a date.
A list of expressions over `month', `day' and `year' (numbers as strings)
and `monthname' and `dayname' (nil when the day name is left out), whose
values are concatenated."
  :type 'sexp
  :risky t)

(defun calendar-set-date-style (style)
  "Set the style of calendar and diary dates to STYLE, a symbol:
`american', `european' or `iso' (anything else is `american').  Sets
`calendar-date-style' and the `calendar-date-display-form' of the style."
  (interactive (list (intern (completing-read (format-prompt "Date style" "american")
                                              '("american" "european" "iso") nil t
                                              nil nil "american"))))
  (unless (memq style '(american european iso)) (setq style 'american))
  (setq calendar-date-style style
        calendar-date-display-form
        (symbol-value (intern (format "calendar-%s-date-display-form" style)))))

(defcustom calendar-date-style 'american
  "Your preferred style for writing dates: `american' (month/day/year),
`european' (day/month/year) or `iso' (year/month/day).
It sets the order of the date arguments of diary sexps such as
`diary-date', read when the sexp runs, and, through
`calendar-set-date-style', the form of displayed dates."
  :type '(choice (const :value american :tag "American (Month/Day/Year)")
                 (const :value european :tag "European (Day/Month/Year)")
                 (const :value iso :tag "ISO 8601 (Year/Month/Day)"))
  :initialize #'custom-initialize-default
  :set (lambda (_symbol value) (calendar-set-date-style value)))

(defcustom calendar-abbrev-length 3
  "Length of the default abbreviations of day and month names."
  :type 'natnum)

(defun calendar-abbrev-construct (full &optional maxlen)
  "A vector of the abbreviations of the strings of sequence FULL, each at
most MAXLEN (default `calendar-abbrev-length') characters."
  (let ((maxlen (or maxlen calendar-abbrev-length)))
    (apply #'vector (mapcar (lambda (f) (substring f 0 (min maxlen (length f)))) full))))

(defcustom calendar-day-name-array
  ["Sunday" "Monday" "Tuesday" "Wednesday" "Thursday" "Friday" "Saturday"]
  "The day names, from Sunday."
  :type '(vector string string string string string string string))

(defcustom calendar-day-abbrev-array (calendar-abbrev-construct calendar-day-name-array)
  "The abbreviated day names, from Sunday."
  :type '(vector string string string string string string string))

(defcustom calendar-day-header-array (calendar-abbrev-construct calendar-day-abbrev-array 2)
  "The month view's column headers, from Sunday."
  :type '(vector string string string string string string string))

(defcustom calendar-month-name-array
  ["January" "February" "March" "April" "May" "June"
   "July" "August" "September" "October" "November" "December"]
  "The month names, from January."
  :type '(vector string string string string string string
                 string string string string string string))

(defcustom calendar-month-abbrev-array (calendar-abbrev-construct calendar-month-name-array)
  "The abbreviated month names, from January."
  :type '(vector string string string string string string
                 string string string string string string))

(defvar calendar-buffer "*Calendar*"
  "Name of the buffer the month view draws in.")

;;;; Dates

(defsubst calendar-extract-month (date)
  "The month of DATE, a list (MONTH DAY YEAR)."
  (car date))

(defsubst calendar-extract-day (date)
  "The day of DATE, a list (MONTH DAY YEAR)."
  (cadr date))

(defsubst calendar-extract-year (date)
  "The year of DATE, a list (MONTH DAY YEAR)."
  (nth 2 date))

(defsubst calendar-leap-year-p (year)
  "Return t if YEAR is a Gregorian leap year; a negative year is BC, -1
being 1 BC."
  (if (< year 0) (setq year (1- (abs year))))
  (and (zerop (% year 4))
       (or (not (zerop (% year 100))) (zerop (% year 400)))))

(defsubst calendar-last-day-of-month (month year)
  "The last day of MONTH in YEAR."
  (if (and (= month 2) (calendar-leap-year-p year))
      29
    (aref [31 28 31 30 31 30 31 31 30 31 30 31] (1- month))))

(defsubst calendar-day-number (date)
  "The day number of DATE within its year: 1 for January 1."
  (let* ((month (calendar-extract-month date))
         (day-of-year (+ (calendar-extract-day date) (* 31 (1- month)))))
    (when (> month 2)
      (setq day-of-year (- day-of-year (/ (+ 23 (* 4 month)) 10)))
      (when (calendar-leap-year-p (calendar-extract-year date))
        (setq day-of-year (1+ day-of-year))))
    day-of-year))

(defsubst calendar-absolute-from-gregorian (date)
  "The number of days from the imaginary Gregorian 12/31/1 BC to DATE.
DATE is (MONTH DAY YEAR); a negative year is BC, -1 being 1 BC, and dates
before 12/31/1 BC give negative numbers."
  (let ((year (calendar-extract-year date)))
    (cond ((zerop year) (user-error "There was no year zero"))
          ((> year 0)
           (let ((offset (1- year)))
             (+ (calendar-day-number date) (* 365 offset)
                (/ offset 4) (- (/ offset 100)) (/ offset 400))))
          (t
           (let ((offset (abs (1+ year))))
             (- (calendar-day-number date) (* 365 offset) (/ offset 4)
                (- (/ offset 100)) (/ offset 400)
                (calendar-day-number '(12 31 -1))))))))

(defun calendar-gregorian-from-absolute (date)
  "The date (MONTH DAY YEAR) of the absolute day number DATE, a day since
the imaginary Gregorian 12/31/1 BC; years BC are not handled."
  ;; Reingold, Dershowitz and Clamen, "Calendrical Calculations, Part II",
  ;; Software--Practice and Experience 23(4), 1993, footnote on page 384.
  (let* ((d0 (1- date))
         (n400 (/ d0 146097)) (d1 (% d0 146097))
         (n100 (/ d1 36524)) (d2 (% d1 36524))
         (n4 (/ d2 1461)) (d3 (% d2 1461))
         (n1 (/ d3 365))
         (day (1+ (% d3 365)))
         (year (+ (* 400 n400) (* 100 n100) (* n4 4) n1))
         (month 1))
    (if (or (= n100 4) (= n1 4))
        (list 12 31 year)
      (setq year (1+ year))
      (let (mdays)
        (while (< (setq mdays (calendar-last-day-of-month month year)) day)
          (setq day (- day mdays) month (1+ month))))
      (list month day year))))

(defmacro calendar-increment-month (mon yr n &optional nmonths)
  "Increment the variables MON and YR by N months, backward when N is
negative.  A negative YR is BC, -1 being 1 BC.  NMONTHS is the number of
months a year (default 12)."
  `(let ((nmonths (or ,nmonths 12))
         macro-y)
     (if (< ,yr 0) (setq ,yr (1+ ,yr)))
     (setq macro-y (+ (* ,yr nmonths) ,mon -1 ,n)
           ,mon (1+ (mod macro-y nmonths))
           ,yr (/ macro-y nmonths))
     (and (< macro-y 0) (> ,mon 1) (setq ,yr (1- ,yr)))
     (if (< ,yr 1) (setq ,yr (1- ,yr)))))

(defmacro calendar-sum (index initial condition expression)
  "For INDEX = INITIAL, +1, ... (as long as CONDITION holds), sum EXPRESSION."
  (declare (debug (symbolp form form form)))
  `(let ((,index ,initial)
         (sum 0))
     (while ,condition
       (setq sum (+ sum ,expression)
             ,index (1+ ,index)))
     sum))

(defun calendar-interval (mon1 yr1 mon2 yr2)
  "The number of months from MON1 YR1 to MON2 YR2, positive when the second
is later; a negative year is BC, -1 being 1 BC."
  (if (< yr1 0) (setq yr1 (1+ yr1)))
  (if (< yr2 0) (setq yr2 (1+ yr2)))
  (+ (* 12 (- yr2 yr1)) (- mon2 mon1)))

(defun calendar-current-date (&optional offset)
  "Today's date as (MONTH DAY YEAR), or OFFSET days from it."
  (let* ((now (decode-time))
         (now (list (decoded-time-month now) (decoded-time-day now) (decoded-time-year now))))
    (if (zerop (or offset 0))
        now
      (calendar-gregorian-from-absolute (+ offset (calendar-absolute-from-gregorian now))))))

(defun calendar-day-of-week (date)
  "The day of the week of DATE, 0 for Sunday, 1 for Monday and so on."
  (mod (calendar-absolute-from-gregorian date) 7))

(defun calendar-week-end-day ()
  "The day of the week a week ends on, after `calendar-week-start-day'."
  (mod (+ calendar-week-start-day 6) 7))

(defun calendar-date-is-valid-p (date)
  "Return t if DATE is a valid date (MONTH DAY YEAR) of year 1 or later."
  (when (and (listp date) (length= date 3))
    (let ((month (calendar-extract-month date))
          (day (calendar-extract-day date))
          (year (calendar-extract-year date)))
      (and (integerp month) (integerp day) (integerp year)
           (<= 1 month 12) (<= 1 year)
           (<= 1 day (calendar-last-day-of-month month year))))))

(defun calendar-date-equal (date1 date2)
  "Return t if DATE1 and DATE2 are the same date."
  (and (= (calendar-extract-month date1) (calendar-extract-month date2))
       (= (calendar-extract-day date1) (calendar-extract-day date2))
       (= (calendar-extract-year date1) (calendar-extract-year date2))))

(defun calendar-date-compare (date1 date2)
  "Return t if the date in the car of DATE1 is before that of DATE2."
  (< (calendar-absolute-from-gregorian (car date1))
     (calendar-absolute-from-gregorian (car date2))))

(defun calendar-dayname-on-or-before (dayname date)
  "The absolute day of the DAYNAME (0 for Sunday) on or before absolute DATE.
Given d+6 it is the DAYNAME on or after d, given d+7 the one after d."
  (- date (% (- date dayname) 7)))

(defun calendar-nth-named-absday (n dayname month year &optional day)
  "The absolute day of the Nth DAYNAME (0 for Sunday) after MONTH DAY YEAR
when N is positive, before it when negative, both inclusive.  DAY is 1 by
default for a positive N, else the month's last day."
  (if (> n 0)
      (+ (* 7 (1- n))
         (calendar-dayname-on-or-before
          dayname (+ 6 (calendar-absolute-from-gregorian (list month (or day 1) year)))))
    (+ (* 7 (1+ n))
       (calendar-dayname-on-or-before
        dayname (calendar-absolute-from-gregorian
                 (list month (or day (calendar-last-day-of-month month year)) year))))))

(defun calendar-nth-named-day (n dayname month year &optional day)
  "The date of the Nth DAYNAME after or before MONTH DAY YEAR, as
`calendar-nth-named-absday' finds it."
  (calendar-gregorian-from-absolute (calendar-nth-named-absday n dayname month year day)))

;;;; Names and strings

(defun calendar-day-name (date &optional abbrev absolute)
  "The name of DATE's day of the week, or of the day numbered DATE (0 for
Sunday) when ABSOLUTE.  ABBREV `header' gives `calendar-day-header-array''s
name, another non-nil value the abbreviation."
  (aref (cond ((eq abbrev 'header) calendar-day-header-array)
              (abbrev calendar-day-abbrev-array)
              (t calendar-day-name-array))
        (if absolute date (calendar-day-of-week date))))

(defun calendar-month-name (month &optional abbrev)
  "The name of month number MONTH, from 1; its abbreviation when ABBREV."
  (aref (if abbrev calendar-month-abbrev-array calendar-month-name-array) (1- month)))

(defun calendar-date-string (date &optional abbreviate nodayname)
  "DATE as `calendar-date-display-form' writes it, its names abbreviated
when ABBREVIATE, without the day's name when NODAYNAME."
  (let ((month (calendar-extract-month date)))
    (calendar-dlet
        ((dayname (unless nodayname (calendar-day-name date abbreviate)))
         (monthname (calendar-month-name month abbreviate))
         (day (number-to-string (calendar-extract-day date)))
         (month (number-to-string month))
         (year (number-to-string (calendar-extract-year date))))
      (mapconcat #'eval calendar-date-display-form))))

(defun calendar-day-of-year-string (&optional date)
  "The day number of DATE (default today) in its year, and the days left."
  (let* ((d (or date (calendar-current-date)))
         (year (calendar-extract-year d))
         (day (calendar-day-number d))
         (remaining (- (calendar-day-number (list 12 31 year)) day)))
    (format "Day %d of %d; %d day%s remaining in the year"
            day year remaining (if (= remaining 1) "" "s"))))

;;;; ISO weeks

(defun calendar-iso-to-absolute (date)
  "The absolute day of the ISO date DATE, (WEEK DAY YEAR) with DAY 1 for
Monday through 0 for Sunday: weeks start on Monday, and week 1 is the
first with four days in the year."
  (let ((day (calendar-extract-day date)))
    (+ (calendar-dayname-on-or-before
        1 (+ 3 (calendar-absolute-from-gregorian (list 1 1 (calendar-extract-year date)))))
       (* 7 (1- (calendar-extract-month date)))
       (if (zerop day) 6 (1- day)))))

(defun calendar-iso-from-absolute (date)
  "The ISO date (WEEK DAY YEAR) of the absolute day DATE; see
`calendar-iso-to-absolute'."
  (let* ((approx (calendar-extract-year (calendar-gregorian-from-absolute (- date 3))))
         (year (+ approx (calendar-sum y approx
                                       (>= date (calendar-iso-to-absolute (list 1 1 (1+ y))))
                                       1))))
    (list (1+ (/ (- date (calendar-iso-to-absolute (list 1 1 year))) 7))
          (% date 7)
          year)))

(defun calendar-iso-date-string (&optional date)
  "The ISO week date of DATE (default today), as \"Day D of week W of Y\"."
  (let* ((d (calendar-absolute-from-gregorian (or date (calendar-current-date))))
         (day (% d 7))
         (iso (calendar-iso-from-absolute d)))
    (format "Day %s of week %d of %d"
            (if (zerop day) 7 day) (calendar-extract-month iso) (calendar-extract-year iso))))

;;;; Reading a date

(defun calendar-read-date (&optional noday default-date)
  "Read a Gregorian date in the minibuffer and return it as (MONTH DAY YEAR).
DEFAULT-DATE (default today) gives the defaults.  NODAY t reads no day and
returns (MONTH 1 YEAR); another non-nil NODAY returns (MONTH YEAR)."
  (let* ((default (or default-date (calendar-current-date)))
         (year (calendar--read-number "Year (>0)" (lambda (x) (> x 0))
                                      (calendar-extract-year default)))
         (names (append calendar-month-name-array nil))
         (defmon (calendar-month-name (calendar-extract-month default)))
         (month (1+ (seq-position names (completing-read (format-prompt "Month name" defmon)
                                                         names nil t nil nil defmon)
                                  #'string-equal-ignore-case))))
    (cond ((eq noday t) (list month 1 year))
          (noday (list month year))
          (t (let ((last (calendar-last-day-of-month month year))
                   (defday (calendar-extract-day default)))
               (list month
                     (calendar--read-number (format "Day (1-%d)" last)
                                            (lambda (x) (<= 1 x last))
                                            (and (<= defday last) defday))
                     year))))))

(defun calendar--read-number (prompt valid default)
  "Read a number with PROMPT until VALID accepts it; DEFAULT on empty input."
  (let (value)
    (while (not (and (integerp value) (funcall valid value)))
      (setq value (read-number (format-prompt prompt default) default)))
    value))

(provide 'calendar)

;;; calendar.el ends here

;;; icalendar.el --- Read iCalendar events as diary text  -*- lexical-binding: t -*-

;; Copyright (C) 2002-2026 Free Software Foundation, Inc.
;; SPDX-License-Identifier: GPL-3.0-or-later

;; Keywords: calendar

;;; Commentary:

;; A small RFC 5545 reader: `icalendar-import-buffer' and
;; `icalendar-import-file' write a calendar's events as diary text, the
;; way mail readers (notmuch's text/calendar parts) show an invitation.
;; Times move to the local zone (through the VTIMEZONE's rule, else the
;; TZID's name); dates are in `calendar-date-style''s order; recurring
;; events become `diary-cyclic' or `diary-date' sexps within a
;; `diary-block'.  GNU's iCalendar parser, exporter and
;; mode are gone (ledger/divergences/CAL-FLOATER.md).

;;; Code:

(require 'calendar)
(require 'time-date)

(defgroup icalendar nil
  "Reading iCalendar events as diary text."
  :group 'calendar)

(defcustom icalendar-import-format "%s%d%l%o"
  "How an event's text follows its date: `%s' the summary, `%d' the
description, `%l' the location, `%o' the organizer, `%u' the URL, `%t' the
status, `%c' the class, each in its own format below when present."
  :type 'string)

(defcustom icalendar-import-format-summary "%s" "Format of the summary." :type 'string)
(defcustom icalendar-import-format-description "\n Desc: %s" "Format of the description." :type 'string)
(defcustom icalendar-import-format-location "\n Location: %s" "Format of the location." :type 'string)
(defcustom icalendar-import-format-organizer "\n Organizer: %s" "Format of the organizer." :type 'string)
(defcustom icalendar-import-format-url "\n URL: %s" "Format of the URL." :type 'string)
(defcustom icalendar-import-format-status "\n Status: %s" "Format of the status." :type 'string)
(defcustom icalendar-import-format-class "\n Class: %s" "Format of the class." :type 'string)

;;;; Reading: pure

(defun icalendar--lines (text)
  "The content lines of TEXT, unfolded, as (NAME PARAMS VALUE): PARAMS an
alist of upper-case parameter names and values."
  (let ((unfolded (replace-regexp-in-string "\r?\n[ \t]" "" text)))
    (delq nil (mapcar (lambda (line)
                        (when (string-match "\\`\\([-A-Za-z0-9]+\\)\\(\\(?:;\\(?:[^\":]+\\|\"[^\"]*\"\\)*\\)?\\):\\(.*\\)\\'" line)
                          (let ((name (match-string 1 line))
                                (params (match-string 2 line))
                                (value (match-string 3 line)))
                            (list (upcase name) (icalendar--params params)
                                  (string-trim-right value "\r")))))
                      (split-string unfolded "\n")))))

(defun icalendar--params (text)
  "The parameters in TEXT, \";NAME=VALUE...\", as an alist."
  (let ((pos 0) params)
    (while (string-match ";\\([^=;]+\\)=\\(\"[^\"]*\"\\|[^;]*\\)" text pos)
      (push (cons (upcase (match-string 1 text))
                  (string-trim (match-string 2 text) "\"" "\""))
            params)
      (setq pos (match-end 0)))
    (nreverse params)))

(defun icalendar--components (lines)
  "The components LINES hold, as (NAME PROPERTIES CHILDREN), PROPERTIES the
content lines and CHILDREN the components inside."
  (let (stack done)
    (dolist (line lines)
      (pcase line
        (`("BEGIN" ,_ ,name) (push (list name nil nil) stack))
        (`("END" ,_ ,_)
         (let* ((c (pop stack))
                (c (list (car c) (nreverse (nth 1 c)) (nreverse (nth 2 c)))))
           (if stack (push c (nth 2 (car stack))) (push c done))))
        (_ (when stack (push line (nth 1 (car stack)))))))
    (nreverse done)))

(defun icalendar--prop (component name)
  "The first content line NAME of COMPONENT, or nil."
  (assoc name (nth 1 component)))

(defun icalendar--value (component name)
  "The value of COMPONENT's NAME, unescaped, or nil."
  (when-let* ((line (icalendar--prop component name)))
    (string-replace "\\n" "\n " (string-replace "\\\"" "\"" (string-replace "\\;" ";" (string-replace "\\," "," (nth 2 line)))))))

(defun icalendar--children (component name)
  "COMPONENT's components named NAME, and in those it holds."
  (mapcan (lambda (c) (if (equal (car c) name) (list c) (icalendar--children c name)))
          (nth 2 component)))

;;;; Zones and times

(defun icalendar--tz-part (observance dst)
  "OBSERVANCE (a STANDARD or DAYLIGHT component) as POSIX TZ parts, (NAME
OFFSET . START), NAME \"DST\" when DST."
  (let* ((to (icalendar--value observance "TZOFFSETTO"))
         (rule (icalendar--value observance "RRULE"))
         (start (icalendar--value observance "DTSTART"))
         (month (and rule (string-match "BYMONTH=\\([0-9]+\\)" rule) (match-string 1 rule)))
         (byday (and rule (string-match "BYDAY=\\(-?[0-9]*\\)\\([A-Z][A-Z]\\)" rule)
                     (cons (match-string 1 rule) (match-string 2 rule)))))
    (when to
      (list (concat (if dst "DST" "STD") (if (eq (aref to 0) ?-) "+" "-")
                    (substring to 1 3) ":" (substring to 3 5))
            (and month byday start
                 (format "M%s.%s.%d/%s:%s:%s" month
                         (if (member (car byday) '("-1" "")) "5" (car byday))
                         (seq-position '("SU" "MO" "TU" "WE" "TH" "FR" "SA") (cdr byday))
                         (substring start -6 -4) (substring start -4 -2) (substring start -2)))))))

(defun icalendar--zones (calendar)
  "CALENDAR's VTIMEZONEs as an alist of TZID and POSIX TZ rule."
  (mapcar (lambda (tz)
            (let ((std (icalendar--tz-part (car (icalendar--children tz "STANDARD")) nil))
                  (dst (icalendar--tz-part (car (icalendar--children tz "DAYLIGHT")) t)))
              (cons (icalendar--value tz "TZID")
                    (if (and std dst (cadr std) (cadr dst))
                        (concat (car std) (car dst) "," (cadr dst) "," (cadr std))
                      (car std)))))
          (icalendar--children calendar "VTIMEZONE")))

(defun icalendar--decode (value zone &optional days)
  "VALUE, an iCalendar date or date-time, as a local decoded time DAYS days
on, or nil; a date alone is midnight.  ZONE is a POSIX TZ rule or a zone's
name, local when nil; a trailing Z is UTC."
  (when (string-match "\\`\\([0-9]\\{4\\}\\)\\([0-9][0-9]\\)\\([0-9][0-9]\\)\\(?:T\\([0-9][0-9]\\)\\([0-9][0-9]\\)\\([0-9][0-9]\\)\\(Z\\)?\\)?" value)
    (let ((n (lambda (i) (if (match-string i value) (string-to-number (match-string i value)) 0))))
      (decode-time (encode-time (list (funcall n 6) (funcall n 5) (funcall n 4)
                                      (+ (funcall n 3) (or days 0)) (funcall n 2) (funcall n 1)
                                      nil -1 (if (match-string 7 value) t zone)))))))

(defun icalendar--time (event name zones &optional days)
  "EVENT's NAME (DTSTART, DTEND) as a local decoded time DAYS days on, or
nil; its zone is its TZID's rule in ZONES, else the TZID's name."
  (when-let* ((line (icalendar--prop event name)))
    (let ((tzid (cdr (assoc "TZID" (nth 1 line)))))
      (icalendar--decode (nth 2 line) (and tzid (or (cdr (assoc tzid zones)) tzid)) days))))

(defun icalendar--duration (value)
  "RFC 5545 duration VALUE (such as \"PT1H30M\" or \"P2D\") as a decoded
time delta, or nil."
  (when (and value
             (string-match
              "\\`\\([+-]\\)?P\\(?:\\([0-9]+\\)W\\|\\(?:\\([0-9]+\\)D\\)?\\(?:T\\(?:\\([0-9]+\\)H\\)?\\(?:\\([0-9]+\\)M\\)?\\(?:\\([0-9]+\\)S\\)?\\)?\\)\\'"
              value))
    (let* ((sign (if (equal (match-string 1 value) "-") -1 1))
           (n (lambda (i) (if (match-string i value) (* sign (string-to-number (match-string i value))) 0))))
      (make-decoded-time :day (+ (* 7 (funcall n 2)) (funcall n 3))
                         :hour (funcall n 4) :minute (funcall n 5) :second (funcall n 6)))))

(defun icalendar--end (event start zones &optional days)
  "EVENT's end time from DTEND or DURATION, as a local decoded time DAYS
days on, or nil."
  (or (icalendar--time event "DTEND" zones days)
      (when-let* ((delta (icalendar--duration (icalendar--value event "DURATION"))))
        (let* ((end (decoded-time-add start delta))
               (end (if days (decoded-time-add end (make-decoded-time :day days)) end)))
          (decode-time (encode-time end))))))

(defun icalendar--all-day-p (event)
  "Non-nil when EVENT's DTSTART is a date with no time."
  (when-let* ((prop (icalendar--prop event "DTSTART")))
    (not (string-search "T" (nth 2 prop)))))

;;;; Writing diary text: pure

(defun icalendar--date (time separator)
  "The date of decoded TIME in `calendar-date-style''s order, its fields
joined by SEPARATOR."
  (let ((y (decoded-time-year time)) (m (decoded-time-month time)) (d (decoded-time-day time)))
    (mapconcat #'number-to-string
               (pcase calendar-date-style ('iso (list y m d)) ('european (list d m y)) (_ (list m d y)))
               separator)))

(defun icalendar--clock (time)
  "The hours and minutes of decoded TIME, HH:MM."
  (format "%02d:%02d" (decoded-time-hour time) (decoded-time-minute time)))

(defun icalendar--text (event)
  "EVENT's text after its date, as `icalendar-import-format' lays it out."
  (let ((case-fold-search nil)
        (text icalendar-import-format))
    (pcase-dolist (`(,spec ,prop ,format)
                   '(("%c" "CLASS" icalendar-import-format-class)
                     ("%d" "DESCRIPTION" icalendar-import-format-description)
                     ("%l" "LOCATION" icalendar-import-format-location)
                     ("%o" "ORGANIZER" icalendar-import-format-organizer)
                     ("%s" "SUMMARY" icalendar-import-format-summary)
                     ("%t" "STATUS" icalendar-import-format-status)
                     ("%u" "URL" icalendar-import-format-url)))
      (let ((value (icalendar--value event prop)))
        (setq text (string-replace spec (if (and value (> (length value) 0))
                                            (string-replace "%s" value (symbol-value format))
                                          "")
                                   text))))
    text))

(defun icalendar--rule (event)
  "EVENT's RRULE as an alist of upper-case names and values, or nil."
  (when-let* ((rule (icalendar--value event "RRULE")))
    (mapcar (lambda (part) (let ((kv (split-string part "="))) (cons (car kv) (cadr kv))))
            (split-string rule ";"))))

(defun icalendar--bydays (rule)
  "Weekday numbers (0 Sunday .. 6 Saturday) in RULE's BYDAY, or nil."
  (delq nil (mapcar (lambda (d)
                      (and (>= (length d) 2)
                           (seq-position '("SU" "MO" "TU" "WE" "TH" "FR" "SA") (substring d -2))))
                    (split-string (or (cdr (assoc "BYDAY" rule)) "") "," t))))

(defun icalendar--weekly-end (start days every count)
  "Decoded date of the COUNT-th weekly occurrence from START on DAYS every
EVERY weeks."
  (let* ((d0 (calendar-absolute-from-gregorian
              (list (decoded-time-month start) (decoded-time-day start) (decoded-time-year start))))
         (days (or days (list (mod d0 7))))
         (week0 (calendar-dayname-on-or-before 1 d0))
         (count (max 1 count))
         (every (max 1 every))
         (day d0)
         (seen 0))
    (while (< seen count)
      (when (and (zerop (% (/ (- day week0) 7) every))
                 (memq (mod day 7) days))
        (setq seen (1+ seen)))
      (when (< seen count) (setq day (1+ day))))
    (pcase-let ((`(,m ,d ,y) (calendar-gregorian-from-absolute day)))
      (make-decoded-time :year y :month m :day d))))

(defun icalendar--repeat-sexp (rule start stop)
  "The diary sexp repeating RULE's frequency from decoded START, with
ending decoded date STOP or nil."
  (let* ((every (max 1 (string-to-number (or (cdr (assoc "INTERVAL" rule)) "1"))))
         (date (icalendar--date start " "))
         (days (icalendar--bydays rule))
         (d0 (calendar-absolute-from-gregorian
              (list (decoded-time-month start) (decoded-time-day start) (decoded-time-year start)))))
    (pcase (cdr (assoc "FREQ" rule))
      ("DAILY" (format "(diary-cyclic %d %s)" every date))
      ((and "WEEKLY" (guard (cdr days)))
       (if (= every 1)
           (format "(memq (calendar-day-of-week date) '%S)" days)
         (format "(and (memq (calendar-day-of-week date) '%S) (zerop (%% (/ (- (calendar-absolute-from-gregorian date) %d) 7) %d)))"
                 days (calendar-dayname-on-or-before 1 d0) every)))
      ("WEEKLY" (format "(diary-cyclic %d %s)" (* 7 every) date))
      ("MONTHLY" (format "(diary-date %s)" (icalendar--date-args "t" (number-to-string (decoded-time-day start)) "t")))
      ("YEARLY"
       (let ((match (format "(diary-date %s)"
                            (icalendar--date-args (number-to-string (decoded-time-month start))
                                                  (number-to-string (decoded-time-day start))
                                                  "t"))))
         (if stop match
           (format "(and (>= (calendar-extract-year date) %d) %s)"
                   (decoded-time-year start) match)))))))

(defun icalendar--date-args (month day year)
  "MONTH DAY YEAR, strings, in `calendar-date-style''s order."
  (string-join (pcase calendar-date-style
                 ('iso (list year month day)) ('european (list day month year)) (_ (list month day year)))
               " "))

(defun icalendar--last (rule start)
  "The decoded day RULE's COUNT or UNTIL ends on, from decoded START, or nil."
  (let ((count (cdr (assoc "COUNT" rule)))
        (until (cdr (assoc "UNTIL" rule)))
        (every (max 1 (string-to-number (or (cdr (assoc "INTERVAL" rule)) "1")))))
    (cond (until (icalendar--decode until nil))
          ((and count (equal (cdr (assoc "FREQ" rule)) "WEEKLY"))
           (icalendar--weekly-end start (icalendar--bydays rule) every (string-to-number count)))
          (count
           (let* ((n (* (max 0 (1- (string-to-number count))) every))
                  (step (pcase (cdr (assoc "FREQ" rule))
                          ("DAILY" (make-decoded-time :day n))
                          ("MONTHLY" (make-decoded-time :month n))
                          ("YEARLY" (make-decoded-time :year n)))))
             (and step (decoded-time-add start step)))))))

(defun icalendar--head (event zones start end start-t end-t)
  "The date part of EVENT's diary entry from decoded START and END, with
ZONES: a repeating sexp, a block over an all-day span, or its date and
its times START-T to END-T."
  (let ((rule (icalendar--rule event))
        (times (concat start-t (if (and end-t (not (equal start-t end-t)))
                                   (concat "-" end-t)
                                 ""))))
    (cond (rule
           (let ((stop (icalendar--last rule start)))
             (format "%%%%(and %s%s)%s" (icalendar--repeat-sexp rule start stop)
                     (if stop (format " (diary-block %s %s)" (icalendar--date start " ")
                                      (icalendar--date stop " "))
                       "")
                     (if start-t (concat " " times) ""))))
          ((and (not start-t) end
                (not (equal (icalendar--date start "/") (icalendar--date end "/"))))
           (format "%%%%(and (diary-block %s %s))" (icalendar--date start " ")
                   (icalendar--date (icalendar--end event start zones -1) " ")))
          (start-t (concat (icalendar--date start "/") " " times))
          (t (icalendar--date start "/")))))

(defun icalendar--entry (event zones)
  "EVENT as a diary entry, with ZONES for its times, or nil without DTSTART."
  (when-let* ((start (icalendar--time event "DTSTART" zones)))
    (let* ((timed (not (icalendar--all-day-p event)))
           (end (icalendar--end event start zones)))
      (concat (icalendar--head event zones start end
                               (and timed (icalendar--clock start))
                               (and timed end (icalendar--clock end)))
              " " (icalendar--text event)))))

(defun icalendar-entries (text)
  "The diary entries of the events in the iCalendar TEXT, a list of strings."
  (let ((calendar (car (icalendar--components (icalendar--lines text)))))
    (when calendar
      (let ((zones (icalendar--zones calendar)))
        (delq nil (mapcar (lambda (event) (icalendar--entry event zones))
                          (icalendar--children calendar "VEVENT")))))))

;;;; Importing: the effects

;;;###autoload
(defun icalendar-import-buffer (&optional diary-filename do-not-ask non-marking)
  "Write the events of the first iCalendar object in the current buffer as
diary entries at the end of the file DIARY-FILENAME, visited and saved;
read its name when nil.  NON-MARKING starts each entry with `&'.
DO-NOT-ASK is accepted for GNU's callers: no event is asked about.
Return t, or nil when the buffer holds no iCalendar object."
  (interactive)
  (ignore do-not-ask)
  (save-excursion
    (goto-char (point-min))
    (if (not (re-search-forward "^BEGIN:VCALENDAR\\s-*$" nil t))
        (progn (message "Current buffer does not contain iCalendar contents!") nil)
      (let ((entries (icalendar-entries (buffer-substring-no-properties (match-beginning 0) (point-max))))
            (file (or diary-filename (read-file-name "Add appointments to this file: "))))
        (with-current-buffer (find-file-noselect file)
          (goto-char (point-max))
          (dolist (entry entries)
            (insert (if (bolp) "" "\n") (if non-marking "&" "") entry "\n"))
          (save-buffer))
        t))))

;;;###autoload
(defun icalendar-import-file (ical-filename diary-filename &optional non-marking)
  "Write the events of the iCalendar file ICAL-FILENAME as diary entries at
the end of DIARY-FILENAME; NON-MARKING starts each with `&'."
  (interactive "fImport iCalendar data from file: \nFInto file: \nP")
  (with-temp-buffer
    (insert-file-contents ical-filename)
    (icalendar-import-buffer diary-filename t non-marking)))

(provide 'icalendar)

;;; icalendar.el ends here

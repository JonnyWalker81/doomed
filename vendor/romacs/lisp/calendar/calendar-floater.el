;;; calendar-floater.el --- The calendar: one month in a floater  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; `calendar' shows one month in a floater (romacs-popup.el's `card'):
;; the month's title, the weekday row, six week rows, and a footer with
;; the selected day and its holidays.  The calendar buffer's point is the
;; selected day: each day cell carries its date in the `calendar-date'
;; text property, and every motion computes the new date and redraws the
;; month round it.  The commands act on the calendar buffer whatever
;; buffer is current, so the floater's own keys, Org's date prompt
;; (`org-read-date' moves it from the minibuffer) and Lisp all drive the
;; same state.  Under the date prompt it sits below the prompt's layer,
;; else at the top centre.  It takes the keys of `calendar-mode-map' once
;; the command that showed it ends with it still shown; RET picks the day
;; (`calendar-pick-function').  In batch it keeps its buffer and shows
;; nothing.

;;; Code:

(eval-when-compile (require 'cl-lib))
(require 'calendar)
(require 'holidays)

(declare-function romacs-popup-show "romacs-popup" (kind buffer &rest args))
(declare-function romacs-popup-hide "romacs-popup" (buffer))
(declare-function romacs-popup-take-keys "romacs-popup" (buffer &optional on-exit))
(declare-function romacs-chrome-top "romacs-chrome" (&optional frame))
(declare-function romacs--minibuffer-host "crates/romacs-vm/src/prims/frame.rs" (&optional frame))
(declare-function org-agenda-list "org-agenda" (&optional arg start-day span with-hour))
(defvar org-agenda-sticky)
(defvar romacs-popup-look)

;;;; Options

(defcustom calendar-move-hook nil
  "Hook run after the selected day of the calendar moves."
  :type 'hook
  :group 'calendar-hooks)

(defcustom calendar-mode-hook nil
  "Hook run when the calendar buffer is set up."
  :type 'hook
  :group 'calendar-hooks)

(defcustom calendar-mark-holidays-flag t
  "Non-nil means the month view marks the days `calendar-holidays' names."
  :type 'boolean
  :group 'calendar)

(defcustom calendar-pick-function #'calendar-floater-agenda
  "Function RET in the calendar calls with the selected date, (MONTH DAY YEAR),
after the floater closes.  The default shows that day's Org agenda."
  :type 'function
  :group 'calendar)

(defcustom calendar-floater-glyphs
  '((previous . "‹") (next . "›") (holiday . "•") (separator . " · ") (rule . "─"))
  "The month view's glyphs, by role: `previous' and `next' flank the
month's title, `holiday' marks a holiday and leads the footer's holiday
names, `separator' goes between names and hints, `rule' draws the line
above the footer."
  :type '(alist :key-type symbol :value-type string)
  :group 'calendar)

(defcustom calendar-floater-offset 80
  "Pixels from the top of the frame's text to the floater, when it shows
without a prompt."
  :type 'natnum
  :group 'calendar)

(defcustom calendar-floater-gap 8
  "Pixels between a prompt's layer and the floater below it."
  :type 'natnum
  :group 'calendar)

(defface calendar-month-header '((t :inherit romacs-popup-title))
  "The month and year atop the month view."
  :group 'calendar)

(defface calendar-weekday-header '((t :inherit romacs-popup-dim))
  "The weekday names over the month view's columns."
  :group 'calendar)

(defface calendar-weekend-header '((t :inherit calendar-weekday-header))
  "The names of `calendar-weekend-days' over their columns."
  :group 'calendar)

(defface calendar-today '((t :inherit romacs-popup-key))
  "Today's day in the month view."
  :group 'calendar)

(defface calendar-selected '((t :inherit romacs-layer-selection))
  "The selected day's cell in the month view."
  :group 'calendar)

(defface holiday '((t :inherit romacs-popup-also))
  "A holiday's mark in the month view, and the names in its footer."
  :group 'calendar)

(defface calendar-floater-dim '((t :inherit romacs-popup-dim))
  "The month view's arrows, its rule, and its key hints' words."
  :group 'calendar)

;;;; The month as text: pure

(defconst calendar-floater--width 30
  "Columns of the floater: a margin, seven cells of four, and a last column
left empty, so that no row reaches the window's edge.")

(defun calendar-floater--glyph (role)
  "The glyph of ROLE in `calendar-floater-glyphs'."
  (alist-get role calendar-floater-glyphs ""))

(defun calendar-floater--fit (string)
  "STRING cut or padded to the month view's width less its margins."
  (truncate-string-to-width string (- calendar-floater--width 2) nil ?\s "…"))

(defun calendar-floater--cells (month year)
  "The 42 cells of MONTH in YEAR from `calendar-week-start-day': the day
number, or nil before the first day and after the last."
  (let ((lead (mod (- (calendar-day-of-week (list month 1 year)) calendar-week-start-day) 7))
        (last (calendar-last-day-of-month month year)))
    (cl-loop for i below 42
             collect (let ((day (- i lead -1))) (and (<= 1 day last) day)))))

(defun calendar-floater--title (month year)
  "The title row of MONTH in YEAR: its name between the arrows."
  (let* ((name (format "%s %d" (calendar-month-name month) year))
         (previous (calendar-floater--glyph 'previous))
         (next (calendar-floater--glyph 'next))
         (room (max 0 (- calendar-floater--width 2 (string-width name)
                         (string-width previous) (string-width next))))
         (left (/ room 2)))
    (concat " " (propertize previous 'face 'calendar-floater-dim) (make-string left ?\s)
            (propertize name 'face 'calendar-month-header) (make-string (- room left) ?\s)
            (propertize next 'face 'calendar-floater-dim))))

(defun calendar-floater--weekdays ()
  "The weekday header row, from `calendar-week-start-day'."
  (concat " "
          (mapconcat (lambda (i)
                       (let ((day (mod (+ i calendar-week-start-day) 7)))
                         (propertize (format " %-2s " (calendar-day-name day 'header t))
                                     'face (if (memq day calendar-weekend-days)
                                               'calendar-weekend-header
                                             'calendar-weekday-header))))
                     (number-sequence 0 6))))

(defun calendar-floater--cell (day date today holidays)
  "The four-column cell of DAY in DATE's month: TODAY's in its face, the
selected DATE's on the selection band, a holiday (in HOLIDAYS, an alist
of day and names) marked."
  (if (null day)
      "    "
    (let* ((cell (list (calendar-extract-month date) day (calendar-extract-year date)))
           (digits (number-to-string day))
           (number (concat (if (< day 10) "  " " ")
                           (if (equal cell today) (propertize digits 'face 'calendar-today) digits)))
           (mark (if (assq day holidays) (calendar-floater--glyph 'holiday) " ")))
      (setq mark (propertize (truncate-string-to-width mark 1 nil ?\s) 'face 'holiday))
      (let ((text (concat number mark)))
        (when (= day (calendar-extract-day date))
          (add-face-text-property 0 (length text) 'calendar-selected t text))
        (propertize text 'calendar-date cell 'mouse-face 'highlight)))))

(defun calendar-floater--weeks (date today holidays)
  "The six week rows of DATE's month; see `calendar-floater--cell'."
  (let ((cells (calendar-floater--cells (calendar-extract-month date) (calendar-extract-year date))))
    (mapconcat (lambda (week)
                 (concat " " (mapconcat (lambda (day) (calendar-floater--cell day date today holidays))
                                        (seq-subseq cells (* 7 week) (* 7 (1+ week))))))
               (number-sequence 0 5) "\n")))

(defun calendar-floater--footer (date holidays)
  "The rule, DATE written out, and its holidays' names from HOLIDAYS."
  (let ((names (cdr (assq (calendar-extract-day date) holidays))))
    (concat " " (propertize (calendar-floater--fit
                             (apply #'concat (make-list (- calendar-floater--width 2)
                                                        (calendar-floater--glyph 'rule))))
                            'face 'calendar-floater-dim)
            "\n " (calendar-floater--fit (calendar-date-string date)) "\n "
            (propertize (calendar-floater--fit
                         (if names
                             (concat (calendar-floater--glyph 'holiday) " "
                                     (mapconcat #'identity names (calendar-floater--glyph 'separator)))
                           ""))
                        'face 'holiday))))

(defun calendar-floater--hints ()
  "The keys of the floater's commands, as the keymap binds them."
  (let ((pick (if (eq calendar-pick-function #'calendar-floater-agenda) "agenda" "pick")))
    (concat " " (calendar-floater--fit
                 (substitute-command-keys
                  (format "\\<calendar-mode-map>\\[calendar-scroll-right] \\[calendar-scroll-left] %s  \\[calendar-floater-pick] %s"
                          (propertize "month" 'face 'calendar-floater-dim)
                          (propertize pick 'face 'calendar-floater-dim)))))))

(defun calendar-floater--text (date today holidays hints)
  "The month view of DATE, selected, with TODAY and HOLIDAYS (an alist of
day and names) marked, and the key hints when HINTS."
  (concat (calendar-floater--title (calendar-extract-month date) (calendar-extract-year date)) "\n"
          (calendar-floater--weekdays) "\n"
          (calendar-floater--weeks date today holidays) "\n"
          (calendar-floater--footer date holidays)
          (and hints (concat "\n" (calendar-floater--hints)))))

(defun calendar-floater--month-holidays (month year)
  "The holidays of MONTH in YEAR, as an alist of day and names."
  (let (days)
    (dolist (h (holiday-in-range (calendar-absolute-from-gregorian (list month 1 year))
                                 (calendar-absolute-from-gregorian
                                  (list month (calendar-last-day-of-month month year) year))))
      (let* ((day (calendar-extract-day (car h)))
             (cell (assq day days)))
        (if cell
            (setcdr cell (append (cdr cell) (cdr h)))
          (push (cons day (cdr h)) days))))
    days))

;;;; The calendar buffer

(defvar-local calendar-floater--hints nil
  "Non-nil while the floater takes keys, and shows the keys' hints.")

(defvar-local calendar-floater--holidays nil
  "The holidays last drawn, as ((MONTH . YEAR) . ALIST).")

(defvar calendar-mark-ring nil
  "Dates `calendar-set-mark' saved, newest first.")

(defun calendar-floater--buffer ()
  "The calendar buffer, made in `calendar-mode' when missing."
  (or (get-buffer calendar-buffer)
      (with-current-buffer (get-buffer-create calendar-buffer)
        (calendar-mode)
        (current-buffer))))

(defun calendar-floater--holidays-of (month year)
  "The holidays of MONTH in YEAR to mark, computed once a month drawn."
  (cond ((not calendar-mark-holidays-flag) nil)
        ((equal (car calendar-floater--holidays) (cons month year))
         (cdr calendar-floater--holidays))
        (t (cdr (setq calendar-floater--holidays
                      (cons (cons month year) (calendar-floater--month-holidays month year)))))))

(defun calendar-floater--draw (date)
  "Draw DATE's month in the calendar buffer with DATE selected, point on it."
  (with-current-buffer (calendar-floater--buffer)
    (let ((inhibit-read-only t)
          (holidays (calendar-floater--holidays-of (calendar-extract-month date)
                                                   (calendar-extract-year date))))
      (erase-buffer)
      (insert (calendar-floater--text date (calendar-current-date) holidays calendar-floater--hints))
      (goto-char (point-min))
      (let ((match (text-property-search-forward 'calendar-date date #'equal)))
        (goto-char (prop-match-beginning match)))
      (when-let* ((window (get-buffer-window (current-buffer) t)))
        (set-window-point window (point))
        (set-window-start window (point-min))
        (set-window-hscroll window 0)))))

(defun calendar-floater--date ()
  "The selected date of the calendar buffer, or today when it has none."
  (with-current-buffer (calendar-floater--buffer)
    (or (get-text-property (point) 'calendar-date) (calendar-current-date))))

;;;; Showing it

(defun calendar-floater--graphic-p ()
  "Non-nil when the floater can show: a graphic session with layers."
  (and (not noninteractive) (display-graphic-p) (require 'romacs-popup nil t)))

(defun calendar-floater--shown-p ()
  "Non-nil while the floater shows."
  (when-let* ((buffer (get-buffer calendar-buffer)))
    (get-buffer-window buffer 'visible)))

(defun calendar-floater--root ()
  "The frame floaters show over: the selected frame's outermost parent."
  (let ((frame (selected-frame)))
    (while (frame-parent frame) (setq frame (frame-parent frame)))
    frame))

(defun calendar-floater--anchor (width)
  "The floater's outer top-left (LEFT . TOP) for an outer WIDTH in pixels:
centred under the prompt's layer while one shows, else top centre."
  (let* ((host (and (fboundp 'romacs--minibuffer-host) (romacs--minibuffer-host)))
         (root (calendar-floater--root)))
    (if (and host (frame-visible-p host) (minibufferp (window-buffer (minibuffer-window host))))
        (pcase-let ((`(,left . ,top) (frame-position host)))
          (cons (+ left (/ (- (frame-pixel-width host) width) 2))
                (+ top (frame-pixel-height host) calendar-floater-gap)))
      (cons (/ (- (frame-native-width root) width) 2)
            (+ (romacs-chrome-top root) calendar-floater-offset)))))

(defun calendar-floater--place ()
  "Show the floater where `calendar-floater--anchor' says."
  (let* ((buffer (calendar-floater--buffer))
         (lines (with-current-buffer buffer (count-lines (point-min) (point-max))))
         (padding (plist-get (alist-get 'card romacs-popup-look) :padding))
         (width (+ (* calendar-floater--width (frame-char-width (calendar-floater--root))) (* 2 padding))))
    (romacs-popup-show 'card buffer :anchor (calendar-floater--anchor width)
                       :columns calendar-floater--width :lines lines)))

(defun calendar-floater--follow-prompt ()
  "Move the shown floater under the prompt that just opened."
  (when (calendar-floater--shown-p) (calendar-floater--place)))

(defun calendar-floater--take-keys ()
  "Once the command that showed the floater ends with it shown and no
prompt open, make it take its keys and show their hints."
  (remove-hook 'post-command-hook #'calendar-floater--take-keys)
  (when (and (calendar-floater--shown-p) (zerop (minibuffer-depth)))
    (with-current-buffer (calendar-floater--buffer)
      (setq calendar-floater--hints t))
    (calendar-floater--draw (calendar-floater--date))
    (calendar-floater--place)
    (romacs-popup-take-keys (calendar-floater--buffer) #'calendar-floater--keys-ended)))

(defun calendar-floater--keys-ended ()
  "Clean up hooks and forget hints once the floater no longer takes keys."
  (remove-hook 'minibuffer-setup-hook #'calendar-floater--follow-prompt)
  (remove-hook 'post-command-hook #'calendar-floater--take-keys)
  (when-let* ((buffer (get-buffer calendar-buffer)))
    (with-current-buffer buffer
      (setq calendar-floater--hints nil))))

(defun calendar-floater--show (date)
  "Draw DATE's month and show the floater, when it can show."
  (with-current-buffer (calendar-floater--buffer)
    (setq calendar-floater--hints nil
          calendar-floater--holidays nil))
  (calendar-floater--draw date)
  (when (calendar-floater--graphic-p)
    (calendar-floater--place)
    ;; After the prompt's own setup, which shows its layer.
    (add-hook 'minibuffer-setup-hook #'calendar-floater--follow-prompt 90)
    (add-hook 'post-command-hook #'calendar-floater--take-keys)))

;;;; Commands

;;;###autoload
(defun calendar (&optional arg)
  "Show today's month in a floater, today selected.
With prefix ARG, read the month to show.  The floater takes the keys
of `calendar-mode-map', which move the selected day, pick it or close
the floater; any other key closes it and runs.  The calendar buffer is
current after the call, as GNU's `calendar' leaves it, for callers
that move it."
  (interactive "P")
  (calendar-floater--show (if arg (calendar-read-date t) (calendar-current-date)))
  (set-buffer (calendar-floater--buffer)))

(defvar-keymap calendar-mode-map
  :doc "Keys of the calendar floater."
  :full nil
  "C-f" #'calendar-forward-day "<right>" #'calendar-forward-day
  "C-b" #'calendar-backward-day "<left>" #'calendar-backward-day
  "C-n" #'calendar-forward-week "<down>" #'calendar-forward-week
  "C-p" #'calendar-backward-week "<up>" #'calendar-backward-week
  ">" #'calendar-scroll-left "<" #'calendar-scroll-right
  "M-}" #'calendar-forward-month "M-{" #'calendar-backward-month
  "C-x ]" #'calendar-forward-year "C-x [" #'calendar-backward-year
  "C-v" #'calendar-scroll-calendar-left "M-v" #'calendar-scroll-calendar-right
  "." #'calendar-goto-today "g d" #'calendar-goto-date
  "h" #'calendar-cursor-holidays
  "C-SPC" #'calendar-set-mark "C-@" #'calendar-set-mark
  "RET" #'calendar-floater-pick "<mouse-1>" #'calendar-floater-mouse-select
  "q" #'calendar-exit "<escape>" #'calendar-exit)

(define-derived-mode calendar-mode special-mode "Calendar"
  "The calendar floater's buffer: one month, point on the selected day.
\\{calendar-mode-map}"
  (setq-local cursor-type nil
              truncate-lines t
              mode-line-format nil
              header-line-format nil
              buffer-undo-list t))

(defun calendar-cursor-to-date (&optional error event)
  "The selected date of the calendar, (MONTH DAY YEAR): the day at point
in the calendar buffer, or at EVENT's position when given.  nil, or an
error when ERROR, off a day."
  (let ((date (if event
                  (let ((posn (event-start event)))
                    (with-current-buffer (window-buffer (posn-window posn))
                      (get-text-property (posn-point posn) 'calendar-date)))
                (with-current-buffer (if (derived-mode-p 'calendar-mode) (current-buffer)
                                       (calendar-floater--buffer))
                  (get-text-property (point) 'calendar-date)))))
    (or date (and error (user-error "Not on a date!")))))

(defun calendar-goto-date (date &optional noecho)
  "Select DATE, (MONTH DAY YEAR), drawing its month; read it interactively.
NOECHO is accepted for GNU's callers and ignored."
  (interactive (list (calendar-read-date)) calendar-mode)
  (ignore noecho)
  (calendar-floater--draw date)
  (run-hooks 'calendar-move-hook))

(defun calendar-floater--move-days (n)
  "Select the day N days after the selected one."
  (calendar-goto-date
   (calendar-gregorian-from-absolute (+ n (calendar-absolute-from-gregorian (calendar-floater--date))))))

(defun calendar-floater--move-months (n)
  "Select the same day N months after the selected one, or its month's last."
  (pcase-let ((`(,month ,day ,year) (calendar-floater--date)))
    (calendar-increment-month month year n)
    (calendar-goto-date (list month (min day (calendar-last-day-of-month month year)) year))))

(defun calendar-forward-day (arg)
  "Select the day ARG days later."
  (interactive "p" calendar-mode)
  (calendar-floater--move-days arg))

(defun calendar-backward-day (arg)
  "Select the day ARG days earlier."
  (interactive "p" calendar-mode)
  (calendar-floater--move-days (- arg)))

(defun calendar-forward-week (arg)
  "Select the day ARG weeks later."
  (interactive "p" calendar-mode)
  (calendar-floater--move-days (* 7 arg)))

(defun calendar-backward-week (arg)
  "Select the day ARG weeks earlier."
  (interactive "p" calendar-mode)
  (calendar-floater--move-days (* -7 arg)))

(defun calendar-forward-month (arg)
  "Select the same day ARG months later, or that month's last day."
  (interactive "p" calendar-mode)
  (calendar-floater--move-months arg))

(defun calendar-backward-month (arg)
  "Select the same day ARG months earlier, or that month's last day."
  (interactive "p" calendar-mode)
  (calendar-floater--move-months (- arg)))

(defun calendar-forward-year (arg)
  "Select the same day ARG years later."
  (interactive "p" calendar-mode)
  (calendar-floater--move-months (* 12 arg)))

(defun calendar-backward-year (arg)
  "Select the same day ARG years earlier."
  (interactive "p" calendar-mode)
  (calendar-floater--move-months (* -12 arg)))

(defun calendar-scroll-left (&optional arg event)
  "Show the month ARG (default 1) months later, the same day selected.
EVENT is accepted for GNU's callers and ignored."
  (interactive (list (prefix-numeric-value current-prefix-arg) last-nonmenu-event) calendar-mode)
  (ignore event)
  (calendar-floater--move-months (or arg 1)))

(defun calendar-scroll-right (&optional arg event)
  "Show the month ARG (default 1) months earlier, the same day selected.
EVENT is accepted for GNU's callers and ignored."
  (interactive (list (prefix-numeric-value current-prefix-arg) last-nonmenu-event) calendar-mode)
  (ignore event)
  (calendar-floater--move-months (- (or arg 1))))

(defun calendar-scroll-calendar-left (&optional arg event)
  "Show the month three times ARG (default 1) months later, as GNU's
three-month calendar scrolled.  EVENT is ignored."
  (interactive (list (prefix-numeric-value current-prefix-arg) last-nonmenu-event) calendar-mode)
  (calendar-scroll-left (* 3 (or arg 1)) event))

(defun calendar-scroll-calendar-right (&optional arg event)
  "Show the month three times ARG (default 1) months earlier.  EVENT is ignored."
  (interactive (list (prefix-numeric-value current-prefix-arg) last-nonmenu-event) calendar-mode)
  (calendar-scroll-right (* 3 (or arg 1)) event))

(defun calendar-goto-today ()
  "Select today."
  (interactive nil calendar-mode)
  (calendar-goto-date (calendar-current-date)))

(defun calendar-set-mark (_arg &optional _event)
  "Push the selected date on `calendar-mark-ring'."
  (interactive "P" calendar-mode)
  (push (calendar-floater--date) calendar-mark-ring)
  (message "Mark set"))

(defun calendar-cursor-holidays (&optional date _event)
  "Show the holidays of DATE, by default the selected day, in the echo area."
  (interactive nil calendar-mode)
  (let* ((date (or date (calendar-floater--date)))
         (holidays (calendar-check-holidays date)))
    (message "%s: %s" (calendar-date-string date t)
             (if holidays (mapconcat #'identity holidays "; ") "No holidays known"))))

(defun calendar-floater-mouse-select (event)
  "Select the day clicked on, as EVENT gives it."
  (interactive "e" calendar-mode)
  (when-let* ((date (calendar-cursor-to-date nil event)))
    (calendar-goto-date date)))

(defun calendar-exit (&optional kill)
  "Close the calendar floater; kill its buffer too when KILL."
  (interactive nil calendar-mode)
  (remove-hook 'minibuffer-setup-hook #'calendar-floater--follow-prompt)
  (remove-hook 'post-command-hook #'calendar-floater--take-keys)
  (when-let* ((buffer (get-buffer calendar-buffer)))
    (when (fboundp 'romacs-popup-hide) (romacs-popup-hide buffer))
    (when kill (kill-buffer buffer))))

(defun calendar-floater-pick ()
  "Close the floater and call `calendar-pick-function' with the selected day."
  (interactive nil calendar-mode)
  (let ((date (calendar-floater--date)))
    (calendar-exit)
    (funcall calendar-pick-function date)))

(defun calendar-floater-agenda (date)
  "Show the Org agenda of DATE, (MONTH DAY YEAR), alone."
  (let ((org-agenda-sticky nil))
    (org-agenda-list nil (calendar-absolute-from-gregorian date) 'day)))

(provide 'calendar-floater)

;;; calendar-floater.el ends here

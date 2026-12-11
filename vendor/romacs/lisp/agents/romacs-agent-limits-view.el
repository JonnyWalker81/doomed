;;; romacs-agent-limits-view.el --- The *Limits* buffer: each account's usage, drawn  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `romacs-agent-limits' shows *Limits*: a section per harness, its
;; accounts in pool order, as T3 Code's usage page.  Under each account a
;; line per window it knows: a bar of its use, solid cells short of the
;; row's top over a light track, so each row's bar stands apart, a full
;; window taut end to end; a tick
;; where the window's time is, so a bar past it runs ahead of its pace;
;; its use, a pace mark and its reset.  An account whose limits cannot be
;; asked now says so, and its bars dim: they are as last checked.
;;
;; Rows are plists made by pure functions of the accounts' rows
;; (`romacs-agent-limits-accounts'); the buffer is a list (romacs-list.el)
;; drawn again only as limits change, and while it shows, each bar at its
;; new use at once.  Every mark is a role of `romacs-agent-glyph-alist'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-agent)
(require 'romacs-agent-usage)
(require 'romacs-agent-limits)
(require 'romacs-agent-glyphs)
(require 'romacs-agent-ui)
(require 'romacs-list)
(require 'romacs-key-hint)
(require 'romacs-truncate)

(declare-function romacs-color-legible "romacs-theme" (color &optional background contrast))
(declare-function romacs-color-hex "romacs-theme" (color))

;;; Faces

(defface romacs-agent-limits-heading '((t :inherit bold))
  "A harness's name over its accounts."
  :group 'romacs-agent)
(defface romacs-agent-limits-account '((t :weight bold))
  "An account's name."
  :group 'romacs-agent)
(defface romacs-agent-limits-label '((t :inherit romacs-agent-dim))
  "A window's name, and what an account's line says beside its name."
  :group 'romacs-agent)
(defface romacs-agent-limits-ok '((t :inherit success))
  "A window with room: under `romacs-agent-limits-warn-at' used."
  :group 'romacs-agent)
(defface romacs-agent-limits-warn '((t :inherit warning))
  "A window nearly used: from `romacs-agent-limits-warn-at'."
  :group 'romacs-agent)
(defface romacs-agent-limits-full '((t :inherit error))
  "A window used up."
  :group 'romacs-agent)
(defface romacs-agent-limits-track '((t :inherit shadow))
  "The unused rest of a window's bar, and a bar as last checked."
  :group 'romacs-agent)
(defface romacs-agent-limits-tick '((t :inherit default :weight bold))
  "The tick on a bar where its window's time is."
  :group 'romacs-agent)
(defface romacs-agent-limits-paused '((t :inherit romacs-working-waiting))
  "An account whose limits cannot be asked now."
  :group 'romacs-agent)
(defface romacs-agent-limits-refused '((t :inherit error))
  "An account whose sign-in is refused."
  :group 'romacs-agent)

(defconst romacs-agent-limits-warn-at 0.75
  "The use from which a window's bar warns.")

(defun romacs-agent-limits--apart-p (a b)
  "Whether colours A and B, #rrggbb, are told apart by hue: 30 degrees."
  (let* ((la (romacs-color-oklab a)) (lb (romacs-color-oklab b))
         (turn (abs (- (atan (nth 2 la) (nth 1 la)) (atan (nth 2 lb) (nth 1 lb))))))
    (>= (min turn (- (* 2 float-pi) turn)) (/ float-pi 6))))

(defun romacs-agent-limits--levels ()
  "Each bar face, its colour and the face it falls back on: room, nearly
used and used up are the theme's success,
warning and error, but where one's hue is too near the next one's, the
working thread's running colour for room and its waiting colour for
nearly used (romacs-working.el chooses those apart by hue)."
  (let* ((colour (lambda (face) (romacs-color-hex (face-foreground face nil t))))
         (full (funcall colour 'error))
         (warn (funcall colour 'warning))
         (warn (if (and warn full (romacs-agent-limits--apart-p warn full)) warn (funcall colour 'romacs-working-waiting)))
         (ok (funcall colour 'success))
         (ok (if (and ok warn (romacs-agent-limits--apart-p ok warn) (or (null full) (romacs-agent-limits--apart-p ok full)))
                 ok
               (funcall colour 'romacs-working-running))))
    (list (list 'romacs-agent-limits-ok ok 'success) (list 'romacs-agent-limits-warn warn 'warning)
          (list 'romacs-agent-limits-full full 'error) (list 'romacs-agent-limits-track (funcall colour 'shadow) 'shadow)
          (list 'romacs-agent-limits-refused full 'error))))

(defun romacs-agent-limits--derive (&rest _)
  "Make the bars' colours (`romacs-agent-limits--levels') read at 3:1 on
the theme's background (a bar is no text, but must read), each as its
default spec, so a theme's or the user's own spec still wins."
  (when (fboundp 'romacs-color-legible)
    (pcase-dolist (`(,face ,colour ,from) (romacs-agent-limits--levels))
      (let ((colour (and colour (romacs-color-legible colour nil 3.0))))
        (face-spec-set face (if colour `((t :foreground ,colour)) `((t :inherit ,from))) 'face-defface-spec)))))

(add-hook 'enable-theme-functions #'romacs-agent-limits--derive)
(add-hook 'disable-theme-functions #'romacs-agent-limits--derive)
(romacs-agent-limits--derive)

;;; Drawing a window: pure

(defun romacs-agent-limits--level-face (used)
  "The face of a bar USED (a fraction): room, nearly used, used up."
  (cond ((>= used 1.0) 'romacs-agent-limits-full)
        ((>= used romacs-agent-limits-warn-at) 'romacs-agent-limits-warn)
        (t 'romacs-agent-limits-ok)))

(defun romacs-agent-limits--cells (glyph width)
  "WIDTH columns of GLYPH repeated: a glyph two columns wide, half as many."
  (let ((w (max 1 (string-width glyph))))
    (concat (apply #'concat (make-list (/ width w) glyph)) (make-string (% width w) ?\s))))

(defun romacs-agent-limits--tick (bar at fill face)
  "BAR with the `limits-tick' mark at column AT: on the stroke within FILL
columns, in its FACE; past them, on the track."
  (concat (substring bar 0 at)
          (propertize (romacs-agent-glyph 'limits-tick) 'face (if (< at fill) face 'romacs-agent-limits-tick))
          (substring bar (1+ at))))

(defun romacs-agent-limits-bar (used width &optional tick face)
  "A bar WIDTH columns of USED (a fraction): whole cells of a solid block
short of the cell's top (`romacs-agent-glyph' `limits-bar'), so each
row keeps a gap above its bar, the unused rest the light track
\(`limits-slack'); a full bar is taut (`limits-taut') end to end.  TICK
\(a fraction) puts the `limits-tick' mark where it falls.  FACE, when
given, draws the bar's use in it, not its level's."
  (let* ((used (min 1.0 (max 0.0 used)))
         (face (or face (romacs-agent-limits--level-face used)))
         (cell (max 1 (string-width (romacs-agent-glyph 'limits-bar))))
         (cells (/ width cell))
         (whole (round (* used cells)))
         (bar (if (>= used 1.0)
                  (propertize (romacs-agent-limits--cells (romacs-agent-glyph 'limits-taut) (* cells cell)) 'face face)
                (concat (propertize (romacs-agent-limits--cells (romacs-agent-glyph 'limits-bar) (* cell whole)) 'face face)
                        (propertize (romacs-agent-limits--cells (romacs-agent-glyph 'limits-slack) (* cell (- cells whole)))
                                    'face 'romacs-agent-limits-track)))))
    (romacs-list-cell (if (and tick (< tick 1.0) (> cells 2))
                          (romacs-agent-limits--tick bar (min (1- (length bar)) (floor (* tick (length bar))))
                                                     (if (>= used 1.0) (length bar) (* cell whole))
                                                     face)
                        bar)
                      width)))

(defun romacs-agent-limits--pace-mark (pace)
  "The mark of PACE (`romacs-agent-usage-pace''s): ahead, on or under."
  (pcase pace
    ('ahead (propertize (romacs-agent-glyph 'limits-ahead) 'face 'romacs-agent-limits-warn))
    ('on (propertize (romacs-agent-glyph 'limits-on) 'face 'romacs-agent-limits-label))
    ('under (propertize (romacs-agent-glyph 'limits-under) 'face 'romacs-agent-limits-ok))
    (_ " ")))

(defun romacs-agent-limits--when (resets now)
  "When RESETS is from NOW, as a window's line says it: how long, then
its local time, as 1d22h · Mon 08:00; nil when it is not known."
  (cond ((not (numberp resets)) nil)
        ((<= resets now) "reset · unchecked")
        (t (format "%s · %s" (romacs-agent-limits--in (- resets now))
                   (format-time-string (if (< (- resets now) 86400) "%H:%M" "%a %H:%M") resets)))))

(defun romacs-agent-limits--reset-text (resets now)
  "When RESETS is from NOW, faced: how long in the text's face, the clock
time dim."
  (let ((text (or (romacs-agent-limits--when resets now) "")))
    (if (string-match " · " text)
        (concat (substring text 0 (match-beginning 0))
                (propertize (substring text (match-beginning 0)) 'face 'romacs-agent-limits-label))
      (propertize text 'face 'romacs-agent-limits-label))))

(defun romacs-agent-limits--ago (time now)
  "TIME from NOW, as an account's line says when it was checked."
  (cond ((null time) "never checked")
        ((< (- now time) 60) "checked just now")
        (t (format "checked %s ago" (romacs-agent-limits--in (- now time))))))

(defconst romacs-agent-limits--label-width 16 "Columns a window's name takes.")
(defconst romacs-agent-limits--indent "      " "What a window's line starts with.")

(defun romacs-agent-limits--bar-width (width)
  "The columns a window's bar takes in a line WIDTH wide."
  (max 10 (min 48 (- width (length romacs-agent-limits--indent) romacs-agent-limits--label-width 30))))

(defun romacs-agent-limits--gauge (window used width stale)
  "WINDOW's bar at USED and its use in percent.  STALE, as last checked:
dim, no tick.  Past its reset, its use is not known: empty."
  (let ((past (plist-get window :past)))
    (concat (romacs-agent-limits-bar (if past 0.0 used) (romacs-agent-limits--bar-width width)
                                     (and (not past) (not stale) (car (plist-get window :pace)))
                                     (and stale 'romacs-agent-limits-track))
            (propertize (format " %4s" (if past "--" (format "%d%%" (round (* 100 used)))))
                        'face (if (or stale past) 'romacs-agent-limits-label (romacs-agent-limits--level-face used))))))

(defun romacs-agent-limits--window-line (row width)
  "ROW, a window's, drawn WIDTH wide."
  (let ((window (plist-get row :window)))
    (romacs-truncate
     (concat romacs-agent-limits--indent
             (propertize (romacs-list-cell (plist-get window :label) romacs-agent-limits--label-width)
                         'face 'romacs-agent-limits-label)
             " "
             (romacs-agent-limits--gauge window (plist-get window :used) width (plist-get row :stale))
             "  " (romacs-agent-limits--pace-mark (and (not (plist-get row :stale)) (cdr (plist-get window :pace))))
             "  " (romacs-agent-limits--reset-text (plist-get window :resets) (plist-get row :now)))
     width)))

;;; Drawing an account and a harness: pure

(defun romacs-agent-limits--state (account now)
  "What ACCOUNT's line says after its name, as of NOW."
  (let ((ago (romacs-agent-limits--ago (plist-get account :time) now)))
    (cond
     ((eq (plist-get account :status) 'unavailable)
      (propertize (format "%s sign-in refused: %s" (romacs-agent-glyph 'denied) (or (plist-get account :reason) ""))
                  'face 'romacs-agent-limits-refused))
     ((plist-get account :paused)
      (concat (propertize (format "%s paused" (romacs-agent-glyph 'limits-paused)) 'face 'romacs-agent-limits-paused)
              (propertize (format " · %s · %s" ago (plist-get account :paused)) 'face 'romacs-agent-limits-label)))
     (t (propertize (string-join (delq nil (list (plist-get account :plan)
                                                 (and (> (plist-get account :live) 0) (format "%d live" (plist-get account :live)))
                                                 (and (> (plist-get account :busy) 0) (format "%d busy" (plist-get account :busy)))
                                                 ago))
                                 " · ")
                    'face 'romacs-agent-limits-label)))))

(defun romacs-agent-limits--account-line (row width)
  "ROW, an account's, WIDTH wide: its pick mark, name and state."
  (let ((account (plist-get row :account)))
    (romacs-truncate
     (concat "  " (if (plist-get account :pick) (romacs-agent-glyph-padded 'picked 'unpicked)
                    (propertize (romacs-agent-glyph-padded 'unpicked 'picked) 'face 'romacs-agent-limits-label))
             " " (propertize (romacs-list-cell (plist-get account :name) 14) 'face 'romacs-agent-limits-account)
             " " (romacs-agent-limits--state account (plist-get row :now)))
     width)))

(defun romacs-agent-limits-pool (accounts now)
  "What ACCOUNTS (`romacs-agent-limits-accounts') hold as one pool as of
NOW: (:room N :of N :kinds ((KIND . USED) ...)), USED the mean of the
accounts' unscoped windows of KIND not reset since, of those whose
limits are current: a paused account's are as last checked."
  (list :room (cl-count-if (lambda (a) (plist-get a :room)) accounts) :of (length accounts)
        :kinds (cl-loop for kind in '(session weekly monthly)
                        for uses = (cl-loop for account in (cl-remove-if (lambda (a) (or (plist-get a :paused)
                                                                                         (eq (plist-get a :status) 'unavailable)))
                                                                         accounts)
                                            for window = (cl-find-if (lambda (w) (and (eq (plist-get w :kind) kind) (not (plist-get w :scope))
                                                                                      (not (plist-get w :past))))
                                                                     (plist-get account :windows))
                                            when window collect (plist-get window :used))
                        when uses collect (cons kind (/ (apply #'+ uses) (length uses))))))

(defun romacs-agent-limits--pool-kind (kind used compact)
  "A pool's mean USED of KIND as its heading says it; COMPACT, its
initial alone and no bar."
  (let ((name (pcase kind ('session "Session") ('weekly "Weekly") (_ "Monthly"))))
    (concat (format "  %s " (if compact (substring name 0 1) name))
            (if compact "" (concat (romacs-agent-limits-bar used 8) " "))
            (propertize (format "%d%%" (round (* 100 used))) 'face (romacs-agent-limits--level-face used)))))

(defun romacs-agent-limits--harness-line (row width)
  "ROW, a harness's heading with its pool, WIDTH wide: compact under 90
columns."
  (let ((pool (plist-get row :pool)) (compact (< width 90)))
    (romacs-truncate
     (concat (romacs-agent-ui--harness-icon (plist-get row :harness)) " "
             (propertize (romacs-agent--harness-display (plist-get row :harness)) 'face 'romacs-agent-limits-heading)
             (format "   %d/%d with room   mean" (plist-get pool :room) (plist-get pool :of))
             (mapconcat (pcase-lambda (`(,kind . ,used)) (romacs-agent-limits--pool-kind kind used compact))
                        (plist-get pool :kinds) " "))
     width)))

(defun romacs-agent-limits-rows (now)
  "The rows of *Limits* as of NOW: each harness with an enabled account
\(`romacs-agent-limits-harnesses'), then its accounts, each followed by
its windows."
  (cl-loop for harness in (romacs-agent-limits-harnesses)
           for accounts = (romacs-agent-limits-accounts harness now)
           append (cons (list :id (list 'harness harness) :kind 'harness :harness harness
                              :pool (romacs-agent-limits-pool accounts now))
                        (cl-loop for account in accounts
                                 for name = (plist-get account :name)
                                 append (cons (list :id (list 'account name) :kind 'account :account account :now now)
                                              (mapcar (lambda (w)
                                                        (list :id (list 'window name (plist-get w :id)) :kind 'window :account account
                                                              :window w :now now
                                                              :stale (and (or (plist-get account :paused)
                                                                              (eq (plist-get account :status) 'unavailable))
                                                                          t)))
                                                      (plist-get account :windows)))))))

;;; The buffer

(defconst romacs-agent-limits--name "*Limits*")

(defvar-local romacs-agent-limits--asking nil
  "Whether the accounts are being asked now (`romacs-agent-limits-refresh'):
the banner's thread waves until every answer is in.")

(defun romacs-agent-limits--line (row width)
  "ROW as a line WIDTH wide."
  (pcase (plist-get row :kind)
    ('harness (romacs-agent-limits--harness-line row width))
    ('account (romacs-agent-limits--account-line row width))
    ('window (romacs-agent-limits--window-line row width))))

(defvar romacs-agent-limits-mode-map)

(defun romacs-agent-limits--keys-text (width)
  "The view's keys within WIDTH."
  (romacs-key-hints '((romacs-agent-limits-refresh . "check now") (romacs-agent-limits-open . "sessions")
                      (romacs-agent-limits-start . "start a session") (quit-window . "quit"))
                    'romacs-agent-dim width "  "))

(defun romacs-agent-limits--empty ()
  (propertize "No agent account is enabled." 'face 'romacs-agent-dim))

(defun romacs-agent-limits--redraw (&rest _)
  "Draw *Limits* anew."
  (romacs-list-render (current-buffer) (romacs-agent-limits-rows (float-time))))

(defvar romacs-agent-limits--soon nil "The timer drawing *Limits* after a batch of changes.")

(defun romacs-agent-limits--changed (&rest _)
  "Draw *Limits* again once this batch of changes is done, while it shows;
hidden, it is drawn as it shows again (`romacs-list-mode')."
  (when-let* ((buffer (get-buffer romacs-agent-limits--name))
              ((romacs-list-windows buffer))
              ((not romacs-agent-limits--soon)))
    (setq romacs-agent-limits--soon
          (run-at-time 0 nil (lambda ()
                               (setq romacs-agent-limits--soon nil)
                               (when (buffer-live-p buffer)
                                 (with-current-buffer buffer (romacs-agent-limits--redraw))))))))

(defun romacs-agent-limits--event (_session event)
  "Draw *Limits* again as EVENT changes what it says of an account: its
sessions, live or busy."
  (when (memq (plist-get event :type) '(session input done exit))
    (romacs-agent-limits--changed)))

(add-hook 'romacs-agent-limits-functions #'romacs-agent-limits--changed)
(add-hook 'romacs-agent-event-functions #'romacs-agent-limits--event)
(add-hook 'romacs-agent-glyph-alist-changed-hook #'romacs-agent-limits--changed)

(defun romacs-agent-limits--live-p (_rows)
  "Whether the banner's thread moves: while the accounts are asked."
  romacs-agent-limits--asking)

(defun romacs-agent-limits--account-at ()
  "The account of the row at point, or a `user-error'."
  (or (plist-get (romacs-list-row) :account) (user-error "No account on this line")))

(defun romacs-agent-limits-refresh ()
  "Ask every account its usage now (`romacs-agent-refresh'), the banner's
thread moving until every answer is in."
  (interactive nil romacs-agent-limits-mode)
  (let ((buffer (current-buffer)))
    (setq romacs-agent-limits--asking t)
    (romacs-agent-limits--redraw)
    (romacs-agent-refresh (lambda (results)
                            (when (buffer-live-p buffer)
                              (with-current-buffer buffer
                                (setq romacs-agent-limits--asking nil)
                                (romacs-agent-limits--redraw)))
                            (message "%s" (mapconcat #'romacs-agent--refresh-line results "\n"))))))

(defun romacs-agent-limits--sessions-of (name)
  "The sessions this editor has of instance NAME, live ones first."
  (let ((sessions (cl-remove-if-not (lambda (s) (equal (romacs-agent-provider s) name)) (romacs-agent-sessions))))
    (append (cl-remove-if-not (lambda (s) (process-live-p (romacs-agent-connection s))) sessions)
            (cl-remove-if (lambda (s) (process-live-p (romacs-agent-connection s))) sessions))))

(defun romacs-agent-limits-open ()
  "Open a session of the account at point: its only one, else one read."
  (interactive nil romacs-agent-limits-mode)
  (let* ((name (plist-get (romacs-agent-limits--account-at) :name))
         (sessions (or (romacs-agent-limits--sessions-of name)
                       (user-error (substitute-command-keys
                                    (format "No session on %s: \\[romacs-agent-limits-start] starts one" name)))))
         (titles (mapcar (lambda (s) (cons (format "%s  %s" (romacs-agent-title s) (romacs-agent-state s)) s)) sessions)))
    (romacs-agent-show (if (cdr sessions)
                           (cdr (assoc (completing-read (format "Session on %s: " name) titles nil t) titles))
                         (car sessions)))))

(defun romacs-agent-limits-start (directory)
  "Start a session on the account at point, in DIRECTORY: its sign-in
renewed by its harness as it starts, a paused account's limits can be
asked again."
  (interactive (list (read-directory-name (format "Start a session on %s in: " (plist-get (romacs-agent-limits--account-at) :name))
                                          (romacs-agent--project-default)))
               romacs-agent-limits-mode)
  (romacs-agent-show (romacs-agent-start directory nil nil (plist-get (romacs-agent-limits--account-at) :name))))

(defvar-keymap romacs-agent-limits-mode-map
  :doc "Keys of *Limits*."
  :parent romacs-list-mode-map
  "g" #'romacs-agent-limits-refresh
  "RET" #'romacs-agent-limits-open
  "s" #'romacs-agent-limits-start)

(define-derived-mode romacs-agent-limits-mode romacs-list-mode "Limits"
  "Each agent account's usage limits, by harness.
\\{romacs-agent-limits-mode-map}"
  :interactive nil
  (setq-local cursor-type nil
              romacs-list-redraw-function #'romacs-agent-limits--redraw
              romacs-list-line-function #'romacs-agent-limits--line
              romacs-list-group-kind 'harness
              romacs-list-rule-face 'romacs-agent-rule
              romacs-list-empty-function #'romacs-agent-limits--empty
              romacs-list-hint-function #'romacs-agent-limits--keys-text
              romacs-list-banner t
              romacs-list-live-function #'romacs-agent-limits--live-p))

;;;###autoload
(defun romacs-agent-limits ()
  "Show each agent account's usage limits, by harness, in *Limits*."
  (interactive)
  (let ((buffer (or (get-buffer romacs-agent-limits--name)
                    (with-current-buffer (get-buffer-create romacs-agent-limits--name)
                      (romacs-agent-limits-mode)
                      (current-buffer)))))
    (pop-to-buffer buffer)
    (with-current-buffer buffer (romacs-agent-limits--redraw))))

(provide 'romacs-agent-limits-view)
;;; romacs-agent-limits-view.el ends here

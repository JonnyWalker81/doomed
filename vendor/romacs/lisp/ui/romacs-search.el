;;; romacs-search.el --- Isearch with all of its matches at hand  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `romacs-search-mode' gives Isearch its matches as a set
;; (romacs-search-set.el) and shows them in a floater over the window
;; (romacs-search-floater.el): a row a match, the current one selected.
;; Typing, repeating, toggling and leaving are Isearch's own commands; its
;; variables, hooks and rings hold what they always do.
;;
;; The floater shows after a pause when a match lies outside the window, or
;; at once on \\`<down>' (`romacs-search-floater').  While it shows, \\`C-n' and
;; \\`<down>', \\`C-p' and \\`<up>' move by match with the buffer following;
;; \\`TAB' keeps the pattern and takes terms that must be on the match's line
;; too.  \\`C-g' goes back to where the search began, whatever was typed.
;;
;; Matches are found in slices while no input waits, so no key waits for
;; them: a move or a term whose match is not found yet is pending, and
;; landed on by the slice that finds it.  A command that sets out from there
;; waits for it.  A keyboard macro draws nothing and waits for what it asks.
;; A search whose matches cannot be read (an error in its regexp or filter)
;; goes on without them.
;;
;; A search whose matches are not this buffer's text in order stays Isearch
;; alone: one with its own search function (history, Info, file names), over
;; several buffers, in the minibuffer, or in a list, which filters its rows.
;; ledger/divergences LISP-SEARCH.

;;; Code:

(eval-when-compile (require 'cl-lib))
(require 'isearch)
(require 'romacs-search-set)

(defgroup romacs-search nil
  "Isearch with all of its matches at hand."
  :group 'isearch)

(defcustom romacs-search-floater 'pause
  "When a search shows its matches in a floater.
`pause': `romacs-search-delay' after the last key, when a match lies
outside the window.  `always': with every search of two matches or more.
`key': only on \\`<down>', which shows it at once in any case."
  :type '(choice (const :tag "After a pause" pause) (const :tag "Always" always)
                 (const :tag "On a key" key)))

(defcustom romacs-search-delay 0.4
  "Seconds without a key until the floater shows."
  :type 'number)

(defcustom romacs-search-rows 11
  "Most matches the floater shows at once."
  :type 'natnum)

(autoload 'romacs-search-floater-show "romacs-search-floater")
(declare-function romacs-search-floater-hide "romacs-search-floater" ())
(declare-function romacs-search-floater-fontify "romacs-search-floater" (session))

;;; The session

(cl-defstruct (romacs-search-session (:copier nil))
  "One search, from its start to its end, through `isearch-edit-string' too."
  buffer window
  ;; What \\`C-g' restores, a plist of `romacs-search--origin'.
  origin
  ;; The set of the pattern's matches; the terms that narrow it and theirs.
  set terms narrowed
  ;; Where narrowing began; what is pending: the marker from which the terms'
  ;; match is yet to be found, and the moves to make from there, each a number
  ;; of matches.
  base seeking moves
  ;; After `isearch-edit-string': `restart' until Isearch is empty again,
  ;; `search' until it has searched.
  resumed
  ;; Isearch's states -> (FUNCTION . LAX), what `romacs-search-query' found them with.
  (found (make-hash-table :test 'eq :weakness 'key))
  ;; Whether the floater is wanted, and the index its first row shows.
  active (top 0)
  ;; A marker where the current match starts, and Isearch's state there.
  here state
  ;; When it was last drawn; the timers of finding matches, of the pause and
  ;; of giving the rows their faces.
  (drawn 0) timer pause faces
  ;; Seconds of a slice while a match is pending in a text that changes.
  slice)

(defvar romacs-search--session nil "The search being made, or nil.")

(defvar romacs-search--suspended nil
  "The session `isearch-edit-string' left, for the search it starts again.")

(defun romacs-search--sync-p ()
  "Whether what is asked is found at once rather than in slices."
  (or executing-kbd-macro noninteractive))

(defun romacs-search--plain-p ()
  "Whether the search about to start is one of this buffer's text."
  (and (not (minibufferp))
       (not (derived-mode-p 'romacs-list-mode))
       (memq isearch-search-fun-function '(nil isearch-search-fun-default))
       (null isearch-push-state-function)
       (null isearch-wrap-function)
       (null isearch-message-function)
       (not (char-table-p (with-no-warnings (bound-and-true-p translation-table-for-input))))
       (null (bound-and-true-p multi-isearch-next-buffer-current-function))))

(defun romacs-search--origin ()
  "The selected window's place, for `romacs-search--restore'."
  (list :window (selected-window) :point (copy-marker isearch-opoint) :start (copy-marker (window-start))
        :hscroll (window-hscroll) :vscroll (window-vscroll nil t)
        :mark (and (mark t) (copy-marker (mark t))) :active mark-active :ring (copy-sequence mark-ring)))

(defun romacs-search--start ()
  "Begin a session, on `isearch-mode-hook', or go on with a suspended one."
  (let ((suspended (and (not isearch-suspended) romacs-search--suspended)))
    (unless isearch-suspended (setq romacs-search--suspended nil))
    (setq romacs-search--session
          (and (romacs-search--plain-p)
               (if (and suspended (eq (romacs-search-session-buffer suspended) (current-buffer)))
                   (progn (setf (romacs-search-session-resumed suspended) 'restart
                                (romacs-search-session-window suspended) (selected-window))
                          suspended)
                 (make-romacs-search-session :buffer (current-buffer) :window (selected-window)
                                             :origin (romacs-search--origin)))))
    (when romacs-search--session
      (add-hook 'pre-redisplay-functions #'romacs-search--before-redisplay nil t)
      (add-hook 'pre-command-hook #'romacs-search--before-command -90)
      (add-hook 'kill-buffer-hook #'romacs-search--close nil t))))

(defun romacs-search--before-redisplay (_window)
  "See to it that a search's matches are found anew when its text changed.
The text's revision says so: not every write runs a change hook."
  (when-let* ((session romacs-search--session)
              (set (romacs-search-session-set session))
              ((not (romacs-search-set-current-p set))))
    (romacs-search--go-on session 0.1)))

(defun romacs-search--end ()
  "End the session, on `isearch-mode-end-hook', or keep it for one suspended.
A search given up goes back to where it began, whatever command gave it up."
  (when romacs-search--session
    (when (and isearch-mode-end-hook-quit (romacs-search--session-p))
      (romacs-search--restore romacs-search--session)
      ;; The text may have moved it: `isearch-done' pushes no mark for it.
      (setq isearch-opoint (point)))
    (if (and isearch-suspended (null romacs-search--suspended))
        (let ((session romacs-search--session))
          (romacs-search--leave session)
          (setq romacs-search--suspended session romacs-search--session nil))
      (romacs-search--close))))

(defun romacs-search--leave (session)
  "Take SESSION's floater, timers and hooks away."
  (romacs-search--cancel session)
  (romacs-search--hide session)
  (remove-hook 'pre-command-hook #'romacs-search--before-command)
  (when (buffer-live-p (romacs-search-session-buffer session))
    (with-current-buffer (romacs-search-session-buffer session)
      (remove-hook 'pre-redisplay-functions #'romacs-search--before-redisplay t)
      (remove-hook 'kill-buffer-hook #'romacs-search--close t))))

(defun romacs-search--close ()
  "End the session for good."
  (when-let* ((session romacs-search--session))
    (romacs-search--leave session)
    (dolist (key '(:point :start :mark))
      (when-let* ((marker (plist-get (romacs-search-session-origin session) key)))
        (set-marker marker nil)))
    (when (romacs-search-session-here session) (set-marker (romacs-search-session-here session) nil))
    (setq romacs-search--session nil)))

(defun romacs-search--live-p (session)
  "Whether SESSION is the search being made and its buffer and window are there."
  (and session (eq session romacs-search--session)
       (buffer-live-p (romacs-search-session-buffer session))
       (window-live-p (romacs-search-session-window session))
       (eq (window-buffer (romacs-search-session-window session)) (romacs-search-session-buffer session))))

(defun romacs-search--cancel (session)
  "Let SESSION's timers go."
  (dolist (timer (list (romacs-search-session-timer session) (romacs-search-session-pause session)
                       (romacs-search-session-faces session)))
    (when (timerp timer) (cancel-timer timer)))
  (setf (romacs-search-session-timer session) nil
        (romacs-search-session-faces session) nil
        (romacs-search-session-pause session) nil))

(defun romacs-search--shown (session)
  "The set SESSION's floater shows."
  (or (romacs-search-session-narrowed session) (romacs-search-session-set session)))

(defun romacs-search--landed ()
  "Where the match Isearch has landed on starts, or nil."
  (and isearch-success (null isearch-error) isearch-other-end (not (equal isearch-string ""))
       (min (point) isearch-other-end)))

(defun romacs-search--landed-on ()
  "The match Isearch has landed on, (START . END), or nil."
  (and-let* ((start (romacs-search--landed))) (cons start (max (point) isearch-other-end))))

(defun romacs-search--current ()
  "Where the search's current match starts now, or nil."
  (and romacs-search--session (romacs-search-session-here romacs-search--session)
       (marker-position (romacs-search-session-here romacs-search--session))))

(defun romacs-search--here (session start)
  "Keep START, where SESSION's current match starts or nil, as its text changes."
  (let ((here (or (romacs-search-session-here session)
                  (setf (romacs-search-session-here session) (make-marker)))))
    (setf (romacs-search-session-state session) (car isearch-cmds))
    (set-marker here start (romacs-search-session-buffer session))
    (set-marker-insertion-type here t)))

(defun romacs-search--index (session)
  "The index of SESSION's current match in the set it shows, or nil."
  (and-let* ((set (romacs-search--shown session)) (start (romacs-search--current)))
    (romacs-search-set-index set start)))

;;; Following Isearch

(defun romacs-search--update ()
  "Follow Isearch to its new state, on `isearch-update-post-hook'."
  (when-let* ((session romacs-search--session)
              ((eq (current-buffer) (romacs-search-session-buffer session)))
              ((not (romacs-search--restarting-p session))))
    (romacs-search--cancel session)
    (let ((start (romacs-search--landed)))
      ;; An update that searched for nothing has the match's old positions.
      (when (and start (romacs-search--current)
                 (eq (car isearch-cmds) (romacs-search-session-state session)))
        (setq start (romacs-search--current)))
      (romacs-search--here session start)
      (if (null start)
          (romacs-search--forget session)
        (romacs-search--follow session start))
      (romacs-search--refresh session)
      (when start (romacs-search--later session)))))

(defun romacs-search--restarting-p (session)
  "Whether Isearch, starting SESSION again, has yet to search for its string.
Its state may be the one before, though the search of it is another."
  (pcase (romacs-search-session-resumed session)
    ('restart (setf (romacs-search-session-resumed session) 'search))
    ('search (setf (romacs-search-session-resumed session) nil)
             (remhash (car isearch-cmds) (romacs-search-session-found session))
             nil)))

;; The last search's kind is Isearch's to know only while it searches; a
;; state it goes back to was found as it was then.

(defun romacs-search--lax (session)
  "Whether the search that found Isearch's state was of words half typed."
  (let ((found (gethash (car isearch-cmds) (romacs-search-session-found session))))
    (if (and found (eq (car found) isearch-regexp-function)) (cdr found)
      (romacs-search--found session (and isearch-regexp-function (isearch--lax-regexp-function-p) t)))))

(defun romacs-search--found (session lax)
  "Note that Isearch's state was found by a search that was LAX, and return LAX."
  (puthash (car isearch-cmds) (cons isearch-regexp-function lax) (romacs-search-session-found session))
  lax)

(defun romacs-search--forget (session)
  "Leave SESSION with no set: the search has no match."
  (romacs-search--say nil nil)
  (setf (romacs-search-session-set session) nil
        (romacs-search-session-narrowed session) nil
        (romacs-search-session-seeking session) nil
        (romacs-search-session-moves session) nil))

(defun romacs-search--retire (session)
  "Leave SESSION with nothing but Isearch: its matches cannot be read."
  (romacs-search--cancel session)
  (romacs-search--forget session)
  (setf (romacs-search-session-terms session) nil
        (romacs-search-session-active session) nil)
  (romacs-search--hide session))

(defmacro romacs-search--reading (session &rest body)
  "BODY, which reads SESSION's matches; an error in it retires them."
  (declare (indent 1) (debug t))
  `(condition-case nil (progn ,@body) (error (romacs-search--retire ,session) nil)))

(defun romacs-search--follow (session start)
  "Give SESSION the set of Isearch's query, read from START when it is new
or does not reach the match there."
  (romacs-search--renew session)
  (let ((set (romacs-search-session-set session))
        (query (romacs-search-query (romacs-search--lax session))))
    (unless (and set (equal query (romacs-search-set-query set))
                 (or (= start (romacs-search-set-anchor set)) (romacs-search-set-index set start)))
      (setf (romacs-search-session-moves session) nil)
      (romacs-search--anew session query start))))

(defun romacs-search--anew (session query start)
  "Give SESSION the set of QUERY, read from START, and its terms that set."
  (setf (romacs-search-session-set session) (romacs-search-set-make query start)
        (romacs-search-session-top session) 0)
  (when (romacs-search-session-terms session) (romacs-search--renarrow session)))

(defun romacs-search--renew (session)
  "Start SESSION's set again if its text is not the one it was found in.
Return whether it was started again.  What is pending still is; the
current match stays if the terms, if any, still have it."
  (when-let* ((set (romacs-search-session-set session))
              ((not (romacs-search-set-current-p set))))
    (if-let* ((start (romacs-search--current))
              (seeking (list (or (romacs-search-session-seeking session)
                                 (and (romacs-search-session-narrowed session)
                                      (null (romacs-search-session-moves session))
                                      (romacs-search-session-here session)))))
              (moves (list (romacs-search-session-moves session))))
        (with-current-buffer (romacs-search-session-buffer session)
          (romacs-search--anew session (romacs-search-query (plist-get (romacs-search-set-query set) :lax)) start)
          (setf (romacs-search-session-seeking session) (car seeking)
                (romacs-search-session-moves session) (car moves))
          (romacs-search--go-on session 0.1))
      (romacs-search--forget session))
    t))

(defun romacs-search--refresh (session)
  "Show, redraw or hide SESSION's floater as its state now has it."
  (unless (romacs-search--sync-p)
    (romacs-search--renew session)
    (if (not (romacs-search--wanted-p session)) (romacs-search--hide session)
      (romacs-search--fill session)
      (when (romacs-search-session-set session)
        (setf (romacs-search-session-drawn session) (float-time))
        (romacs-search-floater-show session)
        (unless (romacs-search-session-faces session)
          (setf (romacs-search-session-faces session)
                (run-with-timer 0.02 nil #'romacs-search--timed session #'romacs-search--faces)))))))

(defun romacs-search--timed (session function)
  "Call FUNCTION with SESSION, from a timer: it leaves the match data alone."
  (save-match-data (funcall function session)))

(defun romacs-search--faces (session)
  "Give SESSION's rows their faces, now that no key comes, and draw them."
  (setf (romacs-search-session-faces session) 'done)
  (when (and (romacs-search--live-p session) (romacs-search-session-set session)
             (not (romacs-search--renew session))
             (with-current-buffer (romacs-search-session-buffer session)
               (romacs-search-floater-fontify session)))
    (romacs-search-floater-show session)))

(defun romacs-search--hide (_session)
  "Hide the floater."
  (when (featurep 'romacs-search-floater) (romacs-search-floater-hide)))

(defun romacs-search--wanted-p (session)
  "Whether SESSION's floater shows now."
  (and (romacs-search-session-set session) (romacs-search--live-p session)
       (or (romacs-search-session-active session)
           (and (eq romacs-search-floater 'always) (not defining-kbd-macro)
                (> (romacs-search-set-count (romacs-search-session-set session)) 1)
                (setf (romacs-search-session-active session) t)))))

(defun romacs-search--fill (session)
  "Find what SESSION's rows need now, a moment at most."
  (let ((set (romacs-search--shown session))
        (below (+ (romacs-search-session-top session) (romacs-search--rows session))))
    (romacs-search--scan session 0.004 (lambda () (> (romacs-search-set-last set) below)))))

(defun romacs-search--scan (session &optional seconds enough)
  "Find more of the matches SESSION shows, as `romacs-search-set-scan' does."
  (when-let* ((set (romacs-search--shown session)))
    (romacs-search--reading session (romacs-search-set-scan set seconds enough))))

(defun romacs-search--rows (session)
  "How many matches SESSION's floater shows at once."
  (let ((window (romacs-search-session-window session)))
    (max 1 (min romacs-search-rows
                (if (window-live-p window) (- (window-body-height window) 4) romacs-search-rows)))))

(defconst romacs-search--slice 0.004 "Seconds a slice of finding matches takes.")

(defconst romacs-search--slice-most 2.0
  "Seconds a slice takes at most while a match is pending; input ends it.")

(defun romacs-search--slice (session renewed)
  "Seconds SESSION's next slice takes, RENEWED if its set was started again.
Text that changes as fast as it is read would never let a pending match
be found: each start while one is, the slice doubles."
  (setf (romacs-search-session-slice session)
        (cond ((not (romacs-search--pending-p session)) nil)
              (renewed (min romacs-search--slice-most
                            (* 2 (or (romacs-search-session-slice session) romacs-search--slice))))
              (t (romacs-search-session-slice session))))
  (or (romacs-search-session-slice session) romacs-search--slice))

(defun romacs-search--later (session)
  "Go on finding SESSION's matches while no input waits.
Show them once no key has come for a while."
  (romacs-search--go-on session 0.001)
  (when (and (romacs-search-session-set session)
             (eq romacs-search-floater 'pause)
             (not (romacs-search--sync-p))
             (not (romacs-search-session-active session))
             (not defining-kbd-macro))
    (setf (romacs-search-session-pause session)
          (run-with-idle-timer romacs-search-delay nil #'romacs-search--timed session #'romacs-search--pause))))

(defun romacs-search--go-on (session delay)
  "See to it that SESSION's next slice comes, in DELAY seconds if none is due."
  (unless (or (romacs-search--sync-p) (romacs-search-session-timer session)
              (null (romacs-search-session-set session)))
    (setf (romacs-search-session-timer session)
          (run-with-timer delay nil #'romacs-search--timed session #'romacs-search--work))))

(defun romacs-search--work (session)
  "Find a slice more of SESSION's matches, and come back for the rest."
  (setf (romacs-search-session-timer session) nil)
  (when (romacs-search--live-p session)
    (with-current-buffer (romacs-search-session-buffer session)
      (let ((done (romacs-search--scan
                   session (romacs-search--slice session (romacs-search--renew session)))))
        (romacs-search--settle session)
        (romacs-search--counted session done)
        (unless done (romacs-search--go-on session (if (input-pending-p) 0.05 0.001)))))))

(defvar lazy-count-update-hook)

(defun romacs-search--say (current total)
  "Say the current match is number CURRENT of TOTAL, where Isearch counts none."
  (unless (or isearch-lazy-count
              (and (eql current isearch-lazy-count-current) (eql total isearch-lazy-count-total)))
    (setq isearch-lazy-count-current current isearch-lazy-count-total total)
    (run-hooks 'lazy-count-update-hook)))

(defun romacs-search--counted (session done)
  "Say how many matches SESSION has, DONE if that is all of them."
  (when done
    (let* ((set (romacs-search--shown session)) (index (romacs-search--index session)))
      (romacs-search--say (and index (romacs-search-set-place set index)) (romacs-search-set-count set))))
  (when (and (or (romacs-search-session-active session) (eq romacs-search-floater 'always))
             (or done (time-less-p 0.1 (time-since (romacs-search-session-drawn session)))))
    (romacs-search--refresh session)))

(defun romacs-search--pause (session)
  "Show SESSION's floater, a pause having gone by, if a match is out of sight.
While that is not known, ask again."
  (setf (romacs-search-session-pause session) nil)
  (when (and (romacs-search--live-p session)
             (romacs-search-session-set session)
             (eq (selected-window) (romacs-search-session-window session)))
    (romacs-search--renew session)
    (romacs-search--fill session)
    (cond ((null (romacs-search-session-set session)))
          ((romacs-search--beyond-p session)
           (setf (romacs-search-session-active session) t)
           (romacs-search--refresh session))
          ((not (romacs-search-set-done-p (romacs-search-session-set session)))
           (setf (romacs-search-session-pause session)
                 (run-with-timer 0.2 nil #'romacs-search--timed session #'romacs-search--pause))))))

(defun romacs-search--beyond-p (session)
  "Whether a match of SESSION's, of several, lies outside its window."
  (let* ((set (romacs-search-session-set session))
         (window (romacs-search-session-window session))
         (first (car (romacs-search-set-ref set (romacs-search-set-first set))))
         (last (car (romacs-search-set-ref set (romacs-search-set-last set)))))
    (and first last (> (romacs-search-set-count set) 1)
         (or (not (romacs-search-set-done-p set))
             (< first (window-start window))
             (> last (window-end window))))))

;;; Moving by match

(defun romacs-search--step (session match)
  "Make MATCH, (START . END), SESSION's current match, as if stepped to.
`isearch-update' is the caller's."
  (let ((forward isearch-forward)
        (query (romacs-search-set-query (romacs-search-session-set session))))
    (goto-char (car match))
    (let* ((isearch-forward t)
           (isearch-search-fun-function (lambda () (romacs-search-query-function query))))
      (setq isearch-error nil isearch-wrapped nil isearch-just-started t)
      (isearch-search))
    (when (and isearch-success (not forward))
      (let ((end (point)))
        (goto-char isearch-other-end)
        (setq isearch-other-end end)))
    (setq isearch-barrier (point))
    (isearch-push-state)
    (romacs-search--found session (plist-get query :lax))
    (romacs-search--here session (romacs-search--landed))))

(defun romacs-search--move (n)
  "Go N matches on in the set the floater shows, round its ends.
What is not found within a moment is pending."
  (let ((session romacs-search--session))
    (when (and session (romacs-search-session-set session))
      (romacs-search--renew session))
    (unless (and session (romacs-search--shown session)) (user-error "No matches"))
    ;; From the row it was on, not the one a changed text would land on.
    (when (eq (romacs-search-session-seeking session) (romacs-search-session-here session))
      (setf (romacs-search-session-seeking session) nil))
    (cl-callf append (romacs-search-session-moves session) (list n))
    (if (romacs-search--sync-p) (romacs-search--land session)
      (romacs-search--scan session 0.02 (lambda () (romacs-search--reached-p session)))
      (romacs-search--settle session)
      (romacs-search--go-on session 0.001))
    (when-let* ((set (romacs-search--shown session))
                ((romacs-search-set-done-p set))
                ((= 0 (romacs-search-set-count set))))
      (ding))))

;;; What is pending

(defun romacs-search--pending-p (session)
  "Whether SESSION has a match yet to land on."
  (or (romacs-search-session-seeking session) (romacs-search-session-moves session)))

(defun romacs-search--target (session)
  "The match SESSION is to land on next, (START . END), or nil until it is found."
  (when-let* ((set (romacs-search--shown session)))
    (let* ((first (romacs-search-set-first set)) (last (romacs-search-set-last set))
           (done (romacs-search-set-done-p set))
           (seeking (romacs-search-session-seeking session))
           (move (if seeking 0 (car (romacs-search-session-moves session))))
           (to (and-let* ((from (romacs-search--from session move))) (+ from move))))
      (cond ((or (null to) (> first last)) nil)
            (done (romacs-search-set-ref set (+ first (mod (- to first) (1+ (- last first))))))
            (t (romacs-search-set-ref set to))))))

(defun romacs-search--from (session move)
  "The index SESSION's next MOVE starts from, or nil if it is not found yet.
Where the current match is gone, that is the one before its place, going on."
  (cond ((romacs-search-session-seeking session) (romacs-search--landing session))
        ((romacs-search--index session))
        (t (let ((set (romacs-search--shown session)) (here (romacs-search--current)))
             (and-let* ((next (or (and here (romacs-search-set-after-index set here))
                                  (and (romacs-search-set-done-p set) (1+ (romacs-search-set-last set))))))
               (if (> move 0) (1- next) next))))))

(defun romacs-search--landing (session)
  "The index SESSION's terms land on, or nil if that is not found yet.
It is the first from where it is sought, round the buffer's end."
  (let ((set (romacs-search--shown session)))
    (or (romacs-search-set-after-index set (marker-position (romacs-search-session-seeking session)))
        (and (romacs-search-set-done-p set) (romacs-search-set-first set)))))

(defun romacs-search--reached-p (session)
  "Whether all SESSION is to land on is found."
  (let ((set (romacs-search--shown session)) (moves (romacs-search-session-moves session))
        (at (romacs-search--from session (or (car (romacs-search-session-moves session)) 0))))
    (and at (cl-loop for move in moves do (cl-incf at move)
                     always (<= (romacs-search-set-first set) at (romacs-search-set-last set))))))

(defun romacs-search--settle (session)
  "Go to what SESSION is to land on, as far as it is found."
  (when (and (romacs-search--pending-p session) (romacs-search--live-p session))
    (with-selected-window (romacs-search-session-window session)
      (let (match stepped)
        (while (and (romacs-search--pending-p session) (setq match (romacs-search--target session)))
          (if (not (romacs-search-session-seeking session)) (pop (romacs-search-session-moves session))
            (setf (romacs-search-session-seeking session) nil)
            (when (equal match (romacs-search--landed-on)) (setq match nil)))
          (when match
            (romacs-search--step session match)
            (setq stepped t)))
        (when stepped (isearch-update))))
    (when (and (romacs-search--shown session) (romacs-search-set-done-p (romacs-search--shown session)))
      (setf (romacs-search-session-seeking session) nil
            (romacs-search-session-moves session) nil))))

(defun romacs-search--land (session)
  "Go to the match SESSION is to land on, waiting for it to be found."
  (romacs-search--renew session)
  (when (romacs-search--pending-p session)
    (romacs-search--wait session (lambda () (romacs-search--reached-p session)))
    (romacs-search--settle session)))

(defun romacs-search--wait (session enough)
  "Find SESSION's matches until ENOUGH says so; \\`C-g' gives the search up."
  (condition-case nil
      (romacs-search--scan session nil enough)
    (quit (if (eq session romacs-search--session) (romacs-search-abort) (signal 'quit nil)))))

(defconst romacs-search--waitless
  '(romacs-search-next romacs-search-previous romacs-search-open romacs-search-exit
    romacs-search-narrow-char romacs-search-narrow-delete romacs-search-abort
    isearch-abort isearch-cancel
    isearch-toggle-input-method isearch-toggle-specified-input-method isearch-transient-input-method
    isearch-help-for-help isearch-describe-bindings isearch-describe-key isearch-describe-mode help-quit)
  "Commands that do not set out from the match pending, or wait for it themselves.")

(defun romacs-search--waits-p (command)
  "Whether COMMAND sets out from the match pending."
  (not (or (memq command romacs-search--waitless)
           (memq command isearch-menu-bar-commands)
           (and isearch-allow-prefix
                (memq command '(universal-argument universal-argument-more digit-argument negative-argument)))
           (and isearch-allow-scroll (symbolp command)
                (or (get command 'isearch-scroll) (get command 'scroll-command))))))

(defun romacs-search--before-command ()
  "Land on the match pending, before a command that sets out from there."
  (when (and (romacs-search--session-p)
             (romacs-search--pending-p romacs-search--session)
             (romacs-search--waits-p this-command))
    ;; The command loop runs this with quits held back.
    (condition-case nil
        (let ((inhibit-quit nil)) (romacs-search--land romacs-search--session))
      (quit (when (romacs-search--session-p) (condition-case nil (romacs-search-abort) (quit nil)))
            (setq this-command #'romacs-search--quit)))))

(defun romacs-search--quit ()
  "Quit, in place of the command that waited."
  (interactive)
  (signal 'quit nil))

(defun romacs-search-next (&optional n)
  "Go to the Nth next match of the floater."
  (interactive "p")
  (romacs-search--move (or n 1)))

(defun romacs-search-previous (&optional n)
  "Go to the Nth previous match of the floater."
  (interactive "p")
  (romacs-search--move (- (or n 1))))

(defun romacs-search-open ()
  "Show the matches in a floater, or go to the next of those it shows."
  (interactive)
  (let ((session romacs-search--session))
    (if (romacs-search-session-active session) (romacs-search-next)
      (setf (romacs-search-session-active session) t)
      (romacs-search--refresh session))))

;;; Narrowing

(defun romacs-search-narrow ()
  "Keep the pattern, and take terms that must be on a match's line too.
A term after ! must not be there; one with a capital respects case."
  (interactive)
  (let ((session romacs-search--session))
    (romacs-search--renew session)
    (setf (romacs-search-session-active session) t
          (romacs-search-session-terms session) ""
          (romacs-search-session-base session) (copy-marker (romacs-search--current) t))
    (romacs-search--renarrow session)
    (romacs-search--refresh session)))

(defun romacs-search--renarrow (session)
  "Read SESSION's set anew for its terms."
  (setf (romacs-search-session-narrowed session)
        (and (not (string-blank-p (or (romacs-search-session-terms session) "")))
             (romacs-search-set-narrow (romacs-search-session-set session)
                                       (romacs-search-session-terms session)))
        (romacs-search-session-seeking session) (romacs-search-session-base session)
        (romacs-search-session-moves session) nil)
  (when (romacs-search-session-narrowed session)
    (setf (romacs-search-session-top session) 0)))

(defun romacs-search--terms (session terms)
  "Make TERMS, nil for none, what SESSION's matches must have on their line."
  (romacs-search--renew session)
  (romacs-search--cancel session)
  (setf (romacs-search-session-terms session) terms)
  ;; Blank terms that were blank change nothing, nor what is pending.
  (when (and (romacs-search-session-set session)
             (or (romacs-search-session-narrowed session) (not (string-blank-p (or terms "")))))
    (romacs-search--renarrow session))
  (when (romacs-search--shown session)
    (if (romacs-search--sync-p) (romacs-search--scan session)
      (romacs-search--scan session 0.004 (lambda () (or (not (romacs-search--pending-p session))
                                                        (romacs-search--target session))))))
  (romacs-search--settle session)
  (romacs-search--refresh session)
  (romacs-search--later session))

(defun romacs-search-narrow-char (&optional char count)
  "Add CHAR, the last typed, to the terms COUNT times."
  (interactive (list last-command-event (prefix-numeric-value current-prefix-arg)))
  (romacs-search--terms romacs-search--session
                        (concat (romacs-search-session-terms romacs-search--session)
                                (make-string (or count 1) (if (eq char ?\S-\s) ?\s char)))))

(defun romacs-search-narrow-delete ()
  "Take back the terms' last character, or stop narrowing if there is none."
  (interactive)
  (let ((terms (romacs-search-session-terms romacs-search--session)))
    (romacs-search--terms romacs-search--session
                          (and (> (length terms) 0) (substring terms 0 -1)))))

;;; Leaving

(defun romacs-search-exit ()
  "End the search on the match its terms land on, waiting for it.
Where none has them there is nothing to end on."
  (interactive)
  (let* ((session romacs-search--session) (narrowed (romacs-search-session-narrowed session)))
    (romacs-search--land session)
    (when narrowed
      (romacs-search--wait session (lambda () (> (romacs-search-set-count (romacs-search--shown session)) 0)))
      (let ((set (romacs-search-session-narrowed session)))
        (unless (and set (> (romacs-search-set-count set) 0)) (user-error "No matches"))))
    (isearch-exit)))

(defun romacs-search-abort ()
  "Give the search up and go back to where it began: point, mark, what the
window showed, and what was folded."
  (interactive)
  (discard-input)
  (setq isearch-success nil)
  ;; It leaves by `exit-recursive-edit' in a recursive search.
  (unwind-protect (isearch-done t) (isearch-clean-overlays))
  (signal 'quit nil))

(defun romacs-search--abort (abort &rest arguments)
  "`romacs-search-abort' for the mode's searches, else ABORT with ARGUMENTS.
Around `isearch-abort', which a quit in `isearch-edit-string' calls itself."
  (if (romacs-search--session-p) (romacs-search-abort) (apply abort arguments)))

(defun romacs-search--restore (session)
  "Put SESSION's window, and its buffer's point and mark, back where they were."
  (let* ((origin (romacs-search-session-origin session))
         (window (plist-get origin :window))
         (mark (plist-get origin :mark)))
    (goto-char (plist-get origin :point))
    (when (and (window-live-p window) (eq (window-buffer window) (current-buffer)))
      (set-window-point window (point))
      (set-window-start window (plist-get origin :start) t)
      (set-window-hscroll window (plist-get origin :hscroll))
      (set-window-vscroll window (plist-get origin :vscroll) t))
    (set-marker (mark-marker) (and mark (marker-position mark)))
    ;; `isearch-edit-string' pushes a mark.
    (setq mark-active (plist-get origin :active) mark-ring (plist-get origin :ring))))

;;; The mode

(defun romacs-search--shown-p ()
  "Whether the floater is wanted and has matches to move over."
  (and (romacs-search--session-p) (romacs-search-session-active romacs-search--session)
       (romacs-search-session-set romacs-search--session)))

(defun romacs-search--matched-p ()
  "Whether the search has a match."
  (and (romacs-search--session-p) (romacs-search-session-set romacs-search--session)))

(defun romacs-search--narrowing-p ()
  "Whether what is typed is terms."
  (and (romacs-search--session-p) (romacs-search-session-terms romacs-search--session)))

(defconst romacs-search--keys
  '(([remap isearch-cancel] romacs-search-abort romacs-search--session-p)
    ([remap isearch-printing-char] romacs-search-narrow-char romacs-search--narrowing-p)
    ([remap isearch-delete-char] romacs-search-narrow-delete romacs-search--narrowing-p)
    ([remap isearch-repeat-forward] romacs-search-next romacs-search--narrowing-p)
    ([remap isearch-repeat-backward] romacs-search-previous romacs-search--narrowing-p)
    ([remap isearch-exit] romacs-search-exit romacs-search--narrowing-p)
    ([down] romacs-search-open romacs-search--matched-p)
    ([up] romacs-search-previous romacs-search--shown-p)
    ("\C-n" romacs-search-next romacs-search--shown-p)
    ("\C-p" romacs-search-previous romacs-search--shown-p)
    ("\t" romacs-search-narrow romacs-search--narrow-p))
  "What the mode binds in `isearch-mode-map': KEY, COMMAND and when, a predicate.
At any other time, KEY does what it did before.")

(defun romacs-search--session-p ()
  "Whether the search is one this mode follows."
  (and romacs-search--session (eq (current-buffer) (romacs-search-session-buffer romacs-search--session))))

(defun romacs-search--narrow-p ()
  "Whether \\`TAB' starts narrowing."
  (and (romacs-search--matched-p) (not (romacs-search--narrowing-p))))

(defun romacs-search--key (command predicate before)
  "A binding that is COMMAND while PREDICATE holds, else BEFORE."
  `(menu-item "" ,command :filter ,(lambda (binding) (if (funcall predicate) binding before))))

(defvar romacs-search--replaced nil
  "What `romacs-search--keys' replaced: each (KEY OURS BEFORE).")

(defun romacs-search--bind ()
  "Bind the mode's keys."
  (pcase-dolist (`(,key ,command ,predicate) romacs-search--keys)
    (let* ((before (lookup-key isearch-mode-map key))
           (before (and (not (numberp before)) before))
           (ours (romacs-search--key command predicate before)))
      (define-key isearch-mode-map key ours)
      (push (list key ours before) romacs-search--replaced))))

(defun romacs-search--unbind ()
  "Give the mode's keys back, but for those bound anew since."
  (pcase-dolist (`(,key ,ours ,before) romacs-search--replaced)
    (when (eq (romacs-search--raw key) ours)
      (define-key isearch-mode-map key before (null before))))
  (setq romacs-search--replaced nil))

(defun romacs-search--raw (key)
  "KEY's binding in `isearch-mode-map' as it is stored."
  (let ((map (if (= (length key) 2) (lookup-key isearch-mode-map (vector (aref key 0))) isearch-mode-map))
        (event (aref key (1- (length key)))) (found nil))
    (when (keymapp map)
      (map-keymap (lambda (bound binding) (when (equal bound event) (setq found (or found binding)))) map))
    found))

;;;###autoload
(define-minor-mode romacs-search-mode
  "Toggle Isearch's matches in a floater, narrowing, and \\`C-g' back to the start.
Off, Isearch is as it is without this library."
  :global t
  (if romacs-search-mode
      (progn
        (unless romacs-search--replaced (romacs-search--bind))
        (advice-add 'isearch-abort :around #'romacs-search--abort)
        (add-hook 'isearch-mode-hook #'romacs-search--start 90)
        (add-hook 'isearch-update-post-hook #'romacs-search--update)
        (add-hook 'isearch-mode-end-hook #'romacs-search--end -90))
    (romacs-search--unbind)
    (advice-remove 'isearch-abort #'romacs-search--abort)
    (remove-hook 'isearch-mode-hook #'romacs-search--start)
    (remove-hook 'isearch-update-post-hook #'romacs-search--update)
    (remove-hook 'isearch-mode-end-hook #'romacs-search--end)
    (setq romacs-search--suspended nil)
    (romacs-search--close)))

(provide 'romacs-search)
;;; romacs-search.el ends here

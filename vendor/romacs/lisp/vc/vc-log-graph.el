;;; vc-log-graph.el --- A repository's history, a line per commit  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; `vc-log-graph-show' lists the commits of a scope (a repository's head
;; or every ref, a range, a file through its renames) a line each: the
;; backend's graph re-faced, the short id, ref chips, subject, author and
;; age.  Its rows come from one backend process streaming its lines
;; (romacs-rows.el): the list asks for a screen of them and paints as the
;; first arrive, the rest come as the process goes on, and a line is read
;; and laid out only once the list asks for it.  The process dies with
;; the buffer.
;;
;; The backend answers, through `vc-call-backend':
;;
;;   `log-graph ROOT SCOPE LINES DONE'  starts the stream and returns a
;;       stopper (`vc-change-cancel'); LINES gets the lines as they come,
;;       a list at a time, DONE nil at the end or an error.
;;   `log-graph-parse LINE'  a line as a plist: :graph, the graph's text,
;;       each character of lane N with the property `vc-log-lane' N, and
;;       on a commit's line :id :short :parents :refs :author :time
;;       :subject, :refs each (KIND . NAME), KIND `current', `head',
;;       `branch', `remote', `tag' or `other'.
;;   `log-message ROOT ID CALLBACK'  the commit's message and what it
;;       changed, as (TEXT ERROR).
;;
;; A commit's change opens in the change view (vc-change.el), from its
;; first parent; a marked commit and the one at point show the change
;; between them.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'vc)
(require 'romacs-rows)
(require 'romacs-list-rows)
(require 'romacs-key-hint)
(require 'romacs-icons)
(require 'vc-change)
(require 'vc-commit)
(require 'vc-log-filter)
(require 'vc-ops)

(defgroup vc-log-graph nil
  "Logs of commits, a line each under their graph."
  :group 'vc
  :prefix "vc-log-graph-")

(defcustom vc-log-graph-glyphs
  '((?* . "●") (?| . "│") (?/ . "╱") (?\\ . "╲") (?- . "─"))
  "How each character of a log's graph is drawn: (CHAR . STRING).
A character not here is drawn as itself; nil draws the graph as the
backend gives it."
  :type '(alist :key-type character :value-type string))

(defcustom vc-log-graph-graph-width 24
  "The most columns a log's graph takes right of its commit's mark: past
them the lanes are cut, so a merge of many leaves its subject room."
  :type 'natnum)

(defcustom vc-log-graph-author-width 16
  "The columns a log's author column takes."
  :type 'natnum)

(defface vc-log-graph-id '((t :inherit vc-change-id))
  "A commit's short id in a log.")

(defface vc-log-graph-commit '((t :inherit bold))
  "A commit's mark in a log's graph.")

(defface vc-log-graph-author '((t :inherit font-lock-variable-name-face))
  "A commit's author in a log.")

(defface vc-log-graph-age '((t :inherit shadow))
  "How old a commit is, in a log.")

(defface vc-log-graph-branch '((t :inherit font-lock-constant-face :box (:line-width (-1 . -1))))
  "A local branch's chip in a log.")

(defface vc-log-graph-current '((t :inherit (bold vc-log-graph-branch)))
  "The chip of the checked-out branch, or of a detached head, in a log.")

(defface vc-log-graph-remote '((t :inherit font-lock-type-face :box (:line-width (-1 . -1))))
  "A remote branch's chip in a log.")

(defface vc-log-graph-tag '((t :inherit font-lock-string-face :box (:line-width (-1 . -1))))
  "A tag's chip in a log.")

(defface vc-log-graph-ref '((t :inherit shadow :box (:line-width (-1 . -1))))
  "The chip of any other ref in a log.")

(defface vc-log-graph-bisect-bad '((t :inherit error :box (:line-width (-1 . -1))))
  "The chip of a commit a bisect marked bad, or found the first bad.")

(defface vc-log-graph-bisect-good '((t :inherit success :box (:line-width (-1 . -1))))
  "The chip of a commit a bisect marked good.")

(defface vc-log-graph-bisect-skip '((t :inherit shadow :box (:line-width (-1 . -1))))
  "The chip of a commit a bisect skipped.")

(defface vc-log-graph-bisect-current '((t :inherit (bold warning) :box (:line-width (-1 . -1))))
  "The chip of the commit a bisect picked to test.")

(defface vc-log-graph-marked '((t :inherit secondary-selection :extend t))
  "The marked commit's line in a log.")

(defface vc-log-graph-hint '((t :inherit shadow))
  "A log's header hints.")

(defface vc-log-graph-lane-1 '((t :inherit font-lock-keyword-face)) "A log graph's first lane colour.")
(defface vc-log-graph-lane-2 '((t :inherit font-lock-string-face)) "A log graph's second lane colour.")
(defface vc-log-graph-lane-3 '((t :inherit font-lock-type-face)) "A log graph's third lane colour.")
(defface vc-log-graph-lane-4 '((t :inherit font-lock-function-name-face)) "A log graph's fourth lane colour.")
(defface vc-log-graph-lane-5 '((t :inherit font-lock-constant-face)) "A log graph's fifth lane colour.")
(defface vc-log-graph-lane-6 '((t :inherit font-lock-variable-name-face)) "A log graph's sixth lane colour.")

(defconst vc-log-graph--lanes
  [vc-log-graph-lane-1 vc-log-graph-lane-2 vc-log-graph-lane-3
   vc-log-graph-lane-4 vc-log-graph-lane-5 vc-log-graph-lane-6]
  "The faces of a graph's lanes, by lane, round again past the last.")

(defconst vc-log-graph--chips
  '((current vc-log-graph-current branch) (head vc-log-graph-current commit)
    (bisect-first vc-log-graph-bisect-bad nil) (bisect-current vc-log-graph-bisect-current nil)
    (bisect-bad vc-log-graph-bisect-bad nil) (bisect-good vc-log-graph-bisect-good nil)
    (bisect-skip vc-log-graph-bisect-skip nil)
    (branch vc-log-graph-branch branch) (remote vc-log-graph-remote branch)
    (tag vc-log-graph-tag tag) (other vc-log-graph-ref nil))
  "Each ref kind's chip, in the order chips show: (KIND FACE ICON-ROLE).")

;;; Rows: pure but for the icons' and glyphs' options

(defun vc-log-graph--icon (role)
  "ROLE's icon for the vc surface, or nil while icons do not show there."
  (and role (romacs-icons-p 'vc) (romacs-icon role)))

(defconst vc-log-graph--subject-room 24
  "The columns a subject keeps before chips are cut, when it is that long.")

(defun vc-log-graph--graph-span (graph limit)
  "The columns of GRAPH shown in LIMIT, as (FROM . TO): its first ones,
or, its commit's mark past them, those ending at the mark, an ellipsis's
column before them."
  (let ((mark (string-search "*" graph)))
    (if (and mark (>= mark limit))
        (cons (min mark (+ (- mark limit) 2)) (1+ mark))
      (cons 0 (min limit (length graph))))))

(defun vc-log-graph--graph (graph limit)
  "GRAPH, as `log-graph-parse' gives it, drawn with `vc-log-graph-glyphs'
in its lanes' faces, the commit's mark in its own: LIMIT columns of it
\(`vc-log-graph--graph-span'), an ellipsis where it is cut."
  (pcase-let ((`(,from . ,to) (vc-log-graph--graph-span graph limit))
              (pieces nil)
              (ellipsis (propertize (truncate-string-ellipsis) 'face 'shadow)))
    (cl-loop for i from from below to do
      (let* ((char (aref graph i))
             (lane (get-text-property i 'vc-log-lane graph))
             (face (cond ((eq char ?*) 'vc-log-graph-commit)
                         (lane (aref vc-log-graph--lanes (mod lane (length vc-log-graph--lanes))))))
             (glyph (or (alist-get char vc-log-graph-glyphs) (string char))))
        (push (if face (propertize glyph 'face face) glyph) pieces)))
    (concat (if (> from 0) ellipsis "")
            (apply #'concat (nreverse pieces))
            (if (> (length graph) to) ellipsis ""))))

(defun vc-log-graph--chip (name face role)
  "A chip of NAME in FACE, ROLE's icon in it, and a space after."
  (let* ((icon (vc-log-graph--icon role))
         (chip (concat " " (and icon (concat icon " ")) name " ")))
    (add-face-text-property 0 (length chip) face t chip)
    (concat chip " ")))

(defun vc-log-graph--chips (refs)
  "REFS, each (KIND . NAME), as a list of chips, kind by kind."
  (mapcan (pcase-lambda (`(,kind ,face ,role))
            (mapcan (lambda (ref) (and (eq (car ref) kind) (list (vc-log-graph--chip (cdr ref) face role)))) refs))
          vc-log-graph--chips))

(defun vc-log-graph--cut-chip (chip width)
  "CHIP, its trailing space aside, cut to WIDTH columns, its ellipsis in
its box."
  (let* ((box (substring chip 0 -1))
         (face (get-text-property 0 'face box))
         (cut (romacs-truncate box width)))
    (add-face-text-property 0 (length cut) face t cut)
    (concat cut " ")))

(defun vc-log-graph--fit-chips (chips room)
  "CHIPS in ROOM columns (nil: any): the first that fit whole, else the
first cut to fit, then how many did not."
  (if (or (null room) (<= (apply #'+ (mapcar #'string-width chips)) room))
      (apply #'concat chips)
    (let ((kept nil) (used 0) (left (- room 4)))
      (while (and chips (<= (+ used (string-width (car chips))) left))
        (setq used (+ used (string-width (car chips))))
        (push (pop chips) kept))
      (when (and (null kept) chips (>= left 12))
        (push (vc-log-graph--cut-chip (pop chips) (1- left)) kept))
      (concat (apply #'concat (nreverse kept))
              (if chips (propertize (format "+%d " (length chips)) 'face 'vc-log-graph-hint) "")))))

(defun vc-log-graph--graph-limit (width)
  "The columns a graph takes in a text cell WIDTH columns wide (nil: any)."
  (if width (min vc-log-graph-graph-width (max 1 (/ width 4))) vc-log-graph-graph-width))

(defun vc-log-graph--text (graph chips subject width)
  "GRAPH, CHIPS, a list, and SUBJECT as a text cell of WIDTH columns (nil:
any): chips are left out before the subject is cut, past
`vc-log-graph--subject-room'."
  (let ((room (and width (- width (string-width graph) 1
                            (min (string-width subject) vc-log-graph--subject-room)))))
    (concat graph " " (vc-log-graph--fit-chips chips room) subject)))

(defun vc-log-graph-row (index record now &optional width)
  "RECORD, line INDEX of a log read at NOW (seconds), as a list row laid
out for a text cell WIDTH columns wide (nil: any): [ID SHORT TEXT AUTHOR
AGE INDEX RECORD WIDTH REFS].  ID is the commit's, or INDEX on a line of
graph alone; TEXT is the graph, the ref chips and the subject; REFS every
ref's name, for filters, chips shown or not."
  (let ((graph (vc-log-graph--graph (plist-get record :graph) (vc-log-graph--graph-limit width))))
    (if-let* ((id (plist-get record :id)))
        (vector id (plist-get record :short)
                (vc-log-graph--text graph (vc-log-graph--chips (plist-get record :refs)) (plist-get record :subject) width)
                (plist-get record :author) (vc-change-age (plist-get record :time) now) index record width
                (mapconcat #'cdr (plist-get record :refs) " "))
      (vector index "" graph "" "" index record width ""))))

(defun vc-log-graph--columns (id-width)
  "The log's columns, its ids ID-WIDTH wide."
  `(("Commit" 1 ,id-width :face vc-log-graph-id)
    ("Subject" 2 fill)
    ("Author" 3 ,vc-log-graph-author-width :face vc-log-graph-author)
    ("Age" 4 4 :align right :face vc-log-graph-age)))

(defun vc-log-graph-bisect-refs (state)
  "STATE, a bisect's (the backend's `ops-bisect-state'), as a table of
commit ids to the chips a log adds them: a list of (KIND . NAME) each."
  (let ((table (make-hash-table :test #'equal)))
    (cl-flet ((add (id kind name) (when id (push (cons kind name) (gethash id table)))))
      (add (car (plist-get state :first-bad)) 'bisect-first "first bad")
      (add (plist-get state :expected) 'bisect-current "to test")
      (add (car (plist-get state :bad)) 'bisect-bad "bad")
      (dolist (good (plist-get state :good)) (add (car good) 'bisect-good "good"))
      (dolist (skip (plist-get state :skip)) (add (car skip) 'bisect-skip "skip")))
    table))

(defun vc-log-graph--bisect-parse (parse refs)
  "PARSE, a backend's line parser, its commits given their chips of REFS
\(`vc-log-graph-bisect-refs') too; PARSE itself when REFS has none."
  (if (zerop (hash-table-count refs)) parse
    (lambda (line)
      (let ((record (funcall parse line)))
        (if-let* ((more (gethash (plist-get record :id) refs)))
            (plist-put record :refs (append more (plist-get record :refs)))
          record)))))

;;; The feed: a stream's lines, made rows as they are asked for

(cl-defstruct (vc-log-graph--feed (:constructor vc-log-graph--feed-make) (:copier nil))
  "The lines of one log, as they stream in; each made a row once asked for."
  (lines (make-vector 1024 nil)) (count 0) done error parse (now (float-time)) pending
  (width #'ignore))

(defun vc-log-graph--feed-add (feed lines)
  "Add LINES, a list of strings, to FEED's."
  (let* ((count (vc-log-graph--feed-count feed))
         (need (+ count (length lines)))
         (vector (vc-log-graph--feed-lines feed)))
    (when (> need (length vector))
      (setq vector (vconcat vector (make-vector (- (max need (* 2 (length vector))) (length vector)) nil)))
      (setf (vc-log-graph--feed-lines feed) vector))
    (dolist (line lines)
      (aset vector count line)
      (setq count (1+ count)))
    (setf (vc-log-graph--feed-count feed) count)))

(defun vc-log-graph--feed-read (feed start end)
  "Make FEED's lines from START to END rows laid out for the width its
WIDTH function gives now: those not made yet, or for another width."
  (let ((lines (vc-log-graph--feed-lines feed))
        (parse (vc-log-graph--feed-parse feed))
        (now (vc-log-graph--feed-now feed))
        (width (funcall (vc-log-graph--feed-width feed))))
    (cl-loop for i from start below end
             for line = (aref lines i)
             unless (and (vectorp line) (eql (aref line 7) width))
             do (aset lines i (vc-log-graph-row i (if (stringp line) (funcall parse line) (aref line 6)) now width)))))

(defun vc-log-graph--find (feed id key)
  "Where FEED's row named ID is: at KEY when it is there, else where it is,
else KEY."
  (let ((lines (vc-log-graph--feed-lines feed)) (count (vc-log-graph--feed-count feed)))
    (cond ((null id) key)
          ((and (< -1 key count) (vectorp (aref lines key)) (equal id (aref (aref lines key) 0))) key)
          ((cl-position id lines :end count :test #'equal :key (lambda (row) (and (vectorp row) (aref row 0)))))
          (t key))))

(defun vc-log-graph--near (feed id key n)
  "Where FEED's row named ID is, looked for within N lines of KEY, where it
was, those lines read first; or nil.  A new listing moves a row by the
commits added or gone above it: a page's worth, its cost."
  (let ((from (max 0 (- key n))) (to (min (vc-log-graph--feed-count feed) (+ key n))))
    (when (< from to) (vc-log-graph--feed-read feed from to))
    (let ((at (vc-log-graph--find feed id -1))) (and (>= at 0) at))))

(defun vc-log-graph--span (feed anchor n)
  "The lines of FEED a page of N rows at ANCHOR has, as (START . END)."
  (let ((count (vc-log-graph--feed-count feed)))
    (cl-flet ((span (from to)
                (let ((start (max 0 (min from count)))) (cons start (max start (min to count))))))
      (pcase anchor
        ('first (span 0 n))
        ('last (span (- count n) count))
        (`(after ,_ . ,key) (span (1+ key) (+ 1 key n)))
        (`(before ,_ . ,key) (span (- key n) key))
        (`(at ,id . ,key) (let ((at (or (and id (vc-log-graph--near feed id (or key 0) n)) key 0)))
                            (span at (+ at n))))))))

(defun vc-log-graph--page (feed anchor n)
  "FEED's page of N rows at ANCHOR, as romacs-rows.el gives one."
  (pcase-let ((`(,start . ,end) (vc-log-graph--span feed anchor n)))
    (vc-log-graph--feed-read feed start end)
    (list :rows (vc-log-graph--feed-lines feed) :start start :n (- end start)
          :first start :last (1- end) :less (> start 0)
          :more (or (< end (vc-log-graph--feed-count feed)) (not (vc-log-graph--feed-done feed))))))

(defun vc-log-graph--waits-p (feed anchor n page)
  "Whether PAGE, of N rows at ANCHOR, waits for FEED's lines still to come:
none came for it yet; or, at a row named by id that has not come, its
lines have not reached a page past where it was.  Its old line is no
answer while it may still come: a new listing moves it down."
  (and (not (vc-log-graph--feed-done feed))
       (pcase anchor
         (`(before . ,_) nil)
         (`(at ,(and id (pred identity)) . ,key)
          (or (= (plist-get page :n) 0)
              (and (< (vc-log-graph--feed-count feed) (+ (or key 0) n))
                   (not (vc-log-graph--near feed id (or key 0) n)))))
         (_ (= (plist-get page :n) 0)))))

(defun vc-log-graph--ask (feed view anchor n land)
  "FEED's page of N rows at ANCHOR in VIEW, or a ticket when its rows have
not come yet: LAND gets the page when they do."
  (when (plist-get view :order) (signal 'romacs-rows-unsupported (list view)))
  (let ((page (vc-log-graph--page feed anchor n)))
    (if (vc-log-graph--waits-p feed anchor n page)
        (car (push (list anchor n land) (vc-log-graph--feed-pending feed)))
      page)))

(defun vc-log-graph--feed-land (feed)
  "Land FEED's pages waited for whose rows came, or all once it is done."
  (let ((waiting (reverse (vc-log-graph--feed-pending feed))))
    (setf (vc-log-graph--feed-pending feed) nil)
    (pcase-dolist ((and ticket `(,anchor ,n ,land)) waiting)
      ;; A ticket landing one before may have been given back.
      (when land
        (let ((page (vc-log-graph--page feed anchor n)))
          (if (vc-log-graph--waits-p feed anchor n page)
              (push ticket (vc-log-graph--feed-pending feed))
            (funcall land page)))))))

(defun vc-log-graph--feed-cancel (feed ticket)
  "Give FEED back TICKET: its page is no longer wanted."
  (setf (nth 2 ticket) nil
        (vc-log-graph--feed-pending feed) (delq ticket (vc-log-graph--feed-pending feed))))

(defun vc-log-graph--feed-end (feed error)
  "FEED has all its lines, or failed with ERROR: land what waits."
  (setf (vc-log-graph--feed-done feed) t (vc-log-graph--feed-error feed) error)
  (vc-log-graph--feed-land feed))

(defun vc-log-graph-source (feed)
  "A source of rows (romacs-rows.el) over FEED, each row's KEY its line.
A filter matches the cells a view shows and every ref's name besides."
  (let ((rows (romacs-rows-source (lambda (view anchor n land) (vc-log-graph--ask feed view anchor n land))
                                  :id 0
                                  :key (lambda (row &rest _) (aref row 5))
                                  :cancel (lambda (ticket) (vc-log-graph--feed-cancel feed ticket)))))
    (romacs-rows-source (lambda (view anchor n land)
                          (romacs-rows-ask rows (if (plist-get view :filter)
                                                    (plist-put (copy-sequence view) :cells (append (plist-get view :cells) '(8)))
                                                  view)
                                           anchor n land))
                        :id 0 :filters t
                        :key (romacs-rows-source-key rows)
                        :cancel (lambda (ticket) (romacs-rows-cancel rows ticket)))))

;;; The view

(defvar-local vc-log-graph--root nil "The worktree the log is of.")
(defvar-local vc-log-graph--backend nil "The backend listing the log.")
(defvar-local vc-log-graph--scope nil "What the log lists, as `vc-log-graph-show' takes it.")
(defvar-local vc-log-graph--base-scope nil "The initial scope before interactive filters.")
(defvar-local vc-log-graph--follow-timer nil "Idle timer updating a visible commit inspector.")
(defvar-local vc-log-graph--title nil "What the header calls the log.")
(defvar-local vc-log-graph--feed nil "The lines of the log's current listing.")
(defvar-local vc-log-graph--stops nil "What stops the backend calls under way.")
(defvar-local vc-log-graph--fitted nil "Whether the id column fits the listing's first commit.")
(defvar-local vc-log-graph--to-end nil "Whether the log goes to its end once it is read whole.")
(defvar-local vc-log-graph--mark nil "The marked commit's id, or nil.")
(defvar-local vc-log-graph--mark-overlay nil "The overlay showing the marked commit's line.")

(defconst vc-log-graph--hints
  '((vc-log-graph-show-commit . "change") (vc-log-graph-describe . "message")
    (vc-log-filter-map-popup . "search") (romacs-list-rows-filter . "filter")
    (vc-log-graph-mark . "mark") (vc-log-graph-show-marked . "marked → here")
    (vc-log-graph-copy-id . "copy id") (vc-log-graph-refresh . "refresh")
    (vc-ops-branch-map-popup . "branch") (vc-ops-cherry-pick-map-popup . "pick")
    (vc-ops-revert-map-popup . "revert") (vc-ops-reset-map-popup . "reset")
    (vc-ops-rebase-map-popup . "rebase") (vc-ops-merge-map-popup . "merge")
    (vc-ops-tag-map-popup . "tag") (vc-ops-bisect-map-popup . "bisect") (vc-ops-stash-map-popup . "stash")
    (vc-ops-fetch-map-popup . "fetch") (vc-ops-pull-map-popup . "pull") (vc-ops-push-map-popup . "push"))
  "The commands the header hints at.")

(defun vc-log-graph--status ()
  "How the log's listing goes, for the header: running, failed, or done."
  (let ((feed vc-log-graph--feed))
    (cond ((null feed) "")
          ((vc-log-graph--feed-error feed) (propertize "  failed" 'face 'error))
          ((and vc-log-graph--to-end (not (vc-log-graph--feed-done feed)))
           (propertize (format "  going to the end, %d lines read..." (vc-log-graph--feed-count feed))
                       'face 'vc-log-graph-hint))
          ((not (vc-log-graph--feed-done feed)) (propertize "  ..." 'face 'vc-log-graph-hint))
          (t ""))))

(defun vc-log-graph--header ()
  "The header line: the icon, title, root, active filters, then hints."
  (let* ((badges (vc-log-filter-badges vc-log-graph--scope))
         (title (concat " " (if-let* ((icon (vc-log-graph--icon 'commit))) (concat icon " ") "")
                        (propertize (string-replace "%" "%%" (or vc-log-graph--title "")) 'face 'vc-change-title)
                        (propertize (concat "  " (string-replace "%" "%%" (abbreviate-file-name (or vc-log-graph--root ""))))
                                    'face 'vc-log-graph-hint)
                        (if badges (concat "  " badges) "")
                        (vc-log-graph--status) "   ")))
    (romacs-key-hints-after title vc-log-graph--hints 'vc-log-graph-hint)))

(defun vc-log-graph--empty ()
  "What the log shows with no row: why, or that it is still listing."
  (let ((feed vc-log-graph--feed))
    (propertize (cond ((and feed (vc-log-graph--feed-error feed)) (concat "  " (vc-log-graph--feed-error feed)))
                      ((and feed (vc-log-graph--feed-done feed)) "  No commits.")
                      (t "  Reading the log..."))
                'face (if (and feed (vc-log-graph--feed-error feed)) 'error 'vc-log-graph-hint))))

(defun vc-log-graph--stop ()
  "Stop the log's backend calls, their listing dropped first: what they
say as they stop goes nowhere."
  (when vc-log-graph--follow-timer
    (cancel-timer vc-log-graph--follow-timer)
    (setq vc-log-graph--follow-timer nil))
  (let ((stops vc-log-graph--stops))
    (setq vc-log-graph--feed nil vc-log-graph--stops nil)
    (mapc #'vc-change-cancel stops)))

(defun vc-log-graph--fill-width ()
  "The columns the log's text cell has now."
  (let ((fixed (cl-loop for column in romacs-list-rows-columns
                        sum (if (numberp (nth 2 column)) (nth 2 column) 0))))
    (max 8 (- (romacs-list-columns (current-buffer)) fixed (1- (length romacs-list-rows-columns))))))

(defun vc-log-graph--ellipsis ()
  "The ellipsis cut text ends in: one that takes one column's pixels, as
the columns after it count on."
  "…")

(defun vc-log-graph--id-width (feed from)
  "The columns the short id of FEED's first commit from line FROM on
takes, seven at least, or nil while none came."
  (let ((lines (vc-log-graph--feed-lines feed)) (width nil))
    (cl-loop for i from from below (vc-log-graph--feed-count feed)
             until width
             do (vc-log-graph--feed-read feed i (1+ i))
             (let ((short (aref (aref lines i) 1)))
               (unless (string-empty-p short) (setq width (max 7 (string-width short))))))
    width))

(defun vc-log-graph--arrived (feed lines)
  "LINES of FEED, the log's, came: its id column fits the first commit's,
then pages land.  A log printed before that commit came is drawn again."
  (let ((from (vc-log-graph--feed-count feed)))
    (vc-log-graph--feed-add feed lines)
    (unless vc-log-graph--fitted
      (when-let* ((width (vc-log-graph--id-width feed from)))
        (setq vc-log-graph--fitted t
              romacs-list-rows-columns (vc-log-graph--columns width))
        (when (> (or (plist-get romacs-list-rows--ends :rows) 0) 0) (romacs-list-rows-redraw))))
    (vc-log-graph--feed-land feed)
    (when vc-log-graph--to-end (force-mode-line-update))))

(defun vc-log-graph--ended (feed error)
  "FEED, the log's, has all its lines, or failed with ERROR: a log asked
to go to its end goes."
  (vc-log-graph--feed-end feed error)
  (when error (message "Log: %s" error))
  (when vc-log-graph--to-end
    (vc-log-graph--stay)
    (romacs-list-rows-show-last))
  (force-mode-line-update))

(defun vc-log-graph--current (buffer feed function)
  "FUNCTION calling FUNCTION with FEED and its arguments in BUFFER, while
FEED is BUFFER's listing; dropped once it is not."
  (lambda (&rest args)
    (when (and (buffer-live-p buffer) (eq feed (buffer-local-value 'vc-log-graph--feed buffer)))
      (with-current-buffer buffer (apply function feed args)))))

(defun vc-log-graph-refresh (&optional keep)
  "List the log's commits anew, from one new backend listing; with KEEP,
each window stays on its commit."
  (interactive nil vc-log-graph-mode)
  (vc-log-graph--stop)
  (vc-log-graph--stay)
  (let* ((buffer (current-buffer))
         (feed (vc-log-graph--feed-make
                :parse (vc-log-graph--bisect-parse (vc-find-backend-function vc-log-graph--backend 'log-graph-parse)
                                                   (vc-log-graph-bisect-refs (ignore-errors (vc-ops-bisect-state vc-log-graph--root))))
                :width (lambda () (and (buffer-live-p buffer) (with-current-buffer buffer (vc-log-graph--fill-width)))))))
    (setq vc-log-graph--feed feed vc-log-graph--fitted nil
          romacs-list-rows-columns (vc-log-graph--columns 9))
    (push (vc-call-backend vc-log-graph--backend 'log-graph vc-log-graph--root vc-log-graph--scope
                           (vc-log-graph--current buffer feed #'vc-log-graph--arrived)
                           (vc-log-graph--current buffer feed #'vc-log-graph--ended))
          vc-log-graph--stops)
    (romacs-list-rows-show (vc-log-graph-source feed) nil keep)))

;;; Commands

(defun vc-log-graph--commit ()
  "The row of the commit at point, or a `user-error'."
  (let ((row (plist-get (romacs-list-row) :cells)))
    (if (and (vectorp row) (stringp (aref row 0))) row
      (user-error "No commit on this line"))))

(defun vc-log-graph--title-of (row)
  "A change view's title for ROW's commit: its short id and subject."
  (concat (aref row 1) " " (plist-get (aref row 6) :subject)))

(defun vc-log-graph-show-commit ()
  "Show the commit at point's change from its first parent."
  (interactive nil vc-log-graph-mode)
  (let ((row (vc-log-graph--commit)))
    (vc-change-show vc-log-graph--root (car (plist-get (aref row 6) :parents)) (aref row 0)
                    (vc-log-graph--title-of row))))

(defun vc-log-graph--show-mark ()
  "Show the marked commit's line, if it is in the buffer."
  (let ((at (and vc-log-graph--mark (save-excursion (romacs-list-goto vc-log-graph--mark)))))
    (cond (at (unless vc-log-graph--mark-overlay
                (setq vc-log-graph--mark-overlay (make-overlay at at))
                (overlay-put vc-log-graph--mark-overlay 'face 'vc-log-graph-marked))
              (move-overlay vc-log-graph--mark-overlay at (save-excursion (goto-char at) (min (point-max) (1+ (pos-eol))))))
          (vc-log-graph--mark-overlay
           (delete-overlay vc-log-graph--mark-overlay)
           (setq vc-log-graph--mark-overlay nil)))))

(defun vc-log-graph-mark ()
  "Mark the commit at point, or unmark it: the change from it to another
commit shows next."
  (interactive nil vc-log-graph-mode)
  (let ((id (aref (vc-log-graph--commit) 0)))
    (setq vc-log-graph--mark (unless (equal id vc-log-graph--mark) id))
    (vc-log-graph--show-mark)))

(defun vc-log-graph--marked-range ()
  "(BASE . TARGET): the marked commit and the one at point, BASE the one
further down the log, the older, whatever a filter shows; or a
`user-error'."
  (let* ((row (vc-log-graph--commit))
         (mark (or vc-log-graph--mark (user-error "No commit is marked")))
         (line (vc-log-graph--find vc-log-graph--feed mark -1))
         (older-mark (if (< line 0) (user-error "The marked commit is not in this log")
                       (> line (aref row 5)))))
    (if older-mark (cons mark (aref row 0)) (cons (aref row 0) mark))))

(defun vc-log-graph-show-marked ()
  "Show the change between the marked commit and the one at point, from
the older to the other (`vc-log-graph--marked-range')."
  (interactive nil vc-log-graph-mode)
  (pcase-let ((`(,base . ,target) (vc-log-graph--marked-range)))
    (vc-change-show vc-log-graph--root base target
                    (format "%s..%s" (vc-change-short base) (vc-change-short target)))))

(defun vc-log-graph--commit-at-point ()
  "The id of the commit at point, or nil."
  (let ((row (plist-get (romacs-list-row) :cells)))
    (and (vectorp row) (stringp (aref row 0)) (aref row 0))))

(defun vc-log-graph--name-at-point ()
  "A branch at the commit at point, local first, or nil."
  (let* ((row (plist-get (romacs-list-row) :cells))
         (refs (and (vectorp row) (plist-get (aref row 6) :refs))))
    (cdr (or (seq-find (lambda (ref) (memq (car ref) '(current branch))) refs)
             (assq 'remote refs)))))

(defun vc-log-graph--shows-p (id)
  "Whether this log, as listed so far, has commit ID."
  (and vc-log-graph--feed (>= (vc-log-graph--find vc-log-graph--feed id -1) 0)))

(defun vc-log-graph--range-at-point ()
  "The marked range around point's commit (`vc-log-graph--marked-range'),
or nil with no commit marked."
  (and vc-log-graph--mark (vc-log-graph--commit-at-point) (vc-log-graph--marked-range)))

(defun vc-log-graph--repository-changed (key)
  "An operation ended in the repository KEY names: list its logs anew."
  (dolist (buffer (buffer-list))
    (when (and (eq (buffer-local-value 'major-mode buffer) 'vc-log-graph-mode)
               (equal (vc-ops-repository (buffer-local-value 'vc-log-graph--root buffer)) key))
      (with-current-buffer buffer (vc-log-graph-refresh t)))))

(add-hook 'vc-ops-changed-functions #'vc-log-graph--repository-changed)

(defun vc-log-graph-copy-id ()
  "Copy the full id of the commit at point to the kill ring."
  (interactive nil vc-log-graph-mode)
  (let ((id (aref (vc-log-graph--commit) 0)))
    (kill-new id)
    (message "Copied %s" id)))

(defun vc-log-graph--inspector-window ()
  "Return a visible window showing this log's commit inspector, or nil."
  (when-let* ((root vc-log-graph--root)
              (buf (get-buffer (vc-commit-buffer-name root))))
    (get-buffer-window buf)))

(defun vc-log-graph--follow-update (buffer)
  "Update BUFFER's visible commit inspector to the commit at point."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (setq vc-log-graph--follow-timer nil)
      (when-let* (((vc-log-graph--inspector-window))
                  (id (vc-log-graph--commit-at-point))
                  ((vc-find-backend-function vc-log-graph--backend 'commit-info)))
        (vc-commit-show vc-log-graph--root vc-log-graph--backend id
                        (vc-log-filter-highlight-regexp vc-log-graph--scope))))))

(defun vc-log-graph--schedule-follow ()
  "Schedule an idle update of the commit inspector if it is visible."
  (when (and vc-log-graph--root (vc-log-graph--inspector-window))
    (when vc-log-graph--follow-timer (cancel-timer vc-log-graph--follow-timer))
    (setq vc-log-graph--follow-timer
          (run-with-idle-timer 0.08 nil #'vc-log-graph--follow-update (current-buffer)))))

(defun vc-log-graph-describe ()
  "Inspect the commit at point's full message, trailers and diffstat.
With a backend providing `commit-info', display or toggle a `vc-commit-mode'
inspector window that follows point as you navigate; otherwise show
`log-message' in the echo area."
  (interactive nil vc-log-graph-mode)
  (let ((id (aref (vc-log-graph--commit) 0)))
    (if (vc-find-backend-function vc-log-graph--backend 'commit-info)
        (let* ((win (vc-log-graph--inspector-window))
               (buf (and win (window-buffer win))))
          (if (and win buf (equal id (buffer-local-value 'vc-commit--id buf))
                   (> (length (window-list)) 1))
              (delete-window win)
            (vc-commit-show vc-log-graph--root vc-log-graph--backend id
                            (vc-log-filter-highlight-regexp vc-log-graph--scope))))
      (push (vc-call-backend vc-log-graph--backend 'log-message vc-log-graph--root id
                             (vc-log-graph--current (current-buffer) vc-log-graph--feed
                                                    (lambda (_feed text error) (message "%s" (or error text)))))
            vc-log-graph--stops))))

(defun vc-log-graph--stay ()
  "Go to the log's end no more once it is read: another command ran."
  (setq vc-log-graph--to-end nil)
  (remove-hook 'pre-command-hook #'vc-log-graph--stay t)
  (force-mode-line-update))

(defun vc-log-graph-last ()
  "Move to the log's last commit, the mark left where point was.  While
the log is still being read, go there once it is, its last page shown
without the rows between; any command meanwhile stays where it is."
  (interactive nil vc-log-graph-mode)
  (if (vc-log-graph--feed-done vc-log-graph--feed)
      (romacs-list-rows-show-last)
    (setq vc-log-graph--to-end t)
    (add-hook 'pre-command-hook #'vc-log-graph--stay nil t)
    (force-mode-line-update)))

(defvar-keymap vc-log-graph-mode-map
  :doc "Keys of a log graph."
  :parent romacs-list-rows-mode-map
  "<remap> <end-of-buffer>" #'vc-log-graph-last
  "RET" #'vc-log-graph-show-commit
  "." #'vc-log-graph-mark
  "=" #'vc-log-graph-show-marked
  "i" #'vc-log-graph-describe
  "s" #'vc-log-filter-map-popup
  "w" #'vc-log-graph-copy-id
  "g" #'vc-log-graph-refresh
  "b" #'vc-ops-branch-map-popup
  "m" #'vc-ops-merge-map-popup
  "r" #'vc-ops-rebase-map-popup
  "A" #'vc-ops-cherry-pick-map-popup
  "V" #'vc-ops-revert-map-popup
  "X" #'vc-ops-reset-map-popup
  "t" #'vc-ops-tag-map-popup
  "B" #'vc-ops-bisect-map-popup
  "z" #'vc-ops-stash-map-popup
  "f" #'vc-ops-fetch-map-popup
  "F" #'vc-ops-pull-map-popup
  "P" #'vc-ops-push-map-popup)

(define-derived-mode vc-log-graph-mode romacs-list-rows-mode "Log"
  "A log of commits, a line each under their graph.
\\{vc-log-graph-mode-map}"
  :interactive nil
  ;; A row takes some 30 microseconds to read, lay out and print in Lisp:
  ;; a hundred a slice keeps idle growth to a few milliseconds a turn.
  (setq-local romacs-list-rows-slice 100
              romacs-list-rows-columns (vc-log-graph--columns 9)
              romacs-list-empty-function #'vc-log-graph--empty
              truncate-string-ellipsis (vc-log-graph--ellipsis)
              header-line-format '((:eval (vc-log-graph--header)))
              revert-buffer-function (lambda (&rest _) (vc-log-graph-refresh))
              vc-ops-revision-function #'vc-log-graph--commit-at-point
              vc-ops-range-function #'vc-log-graph--range-at-point
              vc-ops-name-function #'vc-log-graph--name-at-point
              vc-ops-shows-function #'vc-log-graph--shows-p)
  (add-hook 'romacs-list-highlight-hook #'vc-log-graph--show-mark nil t)
  (add-hook 'post-command-hook #'vc-log-graph--schedule-follow nil t)
  (add-hook 'kill-buffer-hook #'vc-log-graph--stop nil t)
  (add-hook 'change-major-mode-hook #'vc-log-graph--stop nil t))

;;; Opening a log

(defun vc-log-graph--buffer-name (root title)
  "The name of the log of ROOT called TITLE."
  (format "*vc-log %s: %s*" (abbreviate-file-name (directory-file-name root)) title))

;;;###autoload
(defun vc-log-graph-show (root scope &optional title)
  "Show the log of SCOPE in the worktree ROOT, called TITLE; return its buffer.
SCOPE is a plist: :revisions, the revisions whose history it lists (by
default the head), :all non-nil for every ref's, :exclude, revisions
whose history it leaves out, and :file, a file, relative to ROOT, whose
history it follows through renames.  A log of the same scope is shown
as it is; `vc-log-graph-refresh' lists it anew."
  (let* ((root (file-name-as-directory (expand-file-name root)))
         (backend (or (vc-responsible-backend root t) (user-error "%s is under no version control" root)))
         (title (or title "log"))
         (buffer (get-buffer-create (vc-log-graph--buffer-name root title))))
    (with-current-buffer buffer
      (unless (and (derived-mode-p 'vc-log-graph-mode) (equal vc-log-graph--scope scope))
        (vc-log-graph-mode)
        (setq default-directory root vc-log-graph--root root vc-log-graph--backend backend
              vc-log-graph--scope scope vc-log-graph--base-scope scope vc-log-graph--title title)
        (vc-log-graph-refresh)))
    (pop-to-buffer buffer)
    buffer))

(defun vc-log-graph--here ()
  "The backend and root of `default-directory' when the backend lists log
graphs, else nil."
  (when-let* ((backend (vc-responsible-backend default-directory t))
              ((vc-find-backend-function backend 'log-graph)))
    (list backend (vc-call-backend backend 'root default-directory))))

;;;###autoload
(defun vc-log-graph-repository (&optional all)
  "Show the log of the current repository's head; with ALL, of every ref.
A backend without log graphs shows its root log (`vc-print-root-log')."
  (interactive "P")
  (pcase (vc-log-graph--here)
    (`(,_ ,root) (vc-log-graph-show root (and all '(:all t)) (if all "all refs" "head")))
    (_ (call-interactively #'vc-print-root-log))))

;;;###autoload
(defun vc-log-graph-file (&optional ask)
  "Show the log of the current buffer's file, followed through renames.
With ASK, out of a file's buffer, or with a backend without log graphs,
show the log of the current fileset (`vc-print-log'), with its prompts."
  (interactive "P")
  (pcase (and buffer-file-name (not ask) (vc-log-graph--here))
    (`(,_ ,root) (let ((file (file-relative-name (file-truename buffer-file-name) (file-truename root))))
                   (vc-log-graph-show root (list :file file) file)))
    (_ (call-interactively #'vc-print-log))))

;;;###autoload
(defun vc-log-graph-range (base target)
  "Show the log of the commits TARGET has and BASE lacks."
  (interactive (let* ((root (vc-change--root))
                      (base (vc-change-read-revision "Log from revision: " root)))
                 (list base (vc-change-read-revision (format "Log from %s to revision: " base) root))))
  (vc-log-graph-show (vc-change--root) (list :revisions (list target) :exclude (list base))
                     (format "%s..%s" base target)))

(provide 'vc-log-graph)
;;; vc-log-graph.el ends here

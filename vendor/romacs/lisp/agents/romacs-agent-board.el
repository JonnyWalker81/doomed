;;; romacs-agent-board.el --- Agent threads as a flat todo drawer  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; A drawer of unsettled root sessions across projects, ordered by urgency
;; and recency. Delegated children stay in their parent chat and can be
;; reached via a `parent:ID' filter. Settling moves a thread to the Settled
;; view and records it for undo. Harness transcripts count as settled.
;; On graphic displays the default drawer floats over the left edge of the
;; frame; opening a thread uses the underlying window.

;;; Code:
(require 'cl-lib)
(require 'keymap-popup)
(require 'subr-x)
(require 'romacs-agent)
(require 'romacs-agent-summary)
(require 'romacs-agent-index)
(require 'romacs-agent-glyphs)
(require 'romacs-agent-ui)
(require 'romacs-key-hint)
(require 'romacs-truncate)
(require 'romacs-agent-history)
(require 'romacs-list)
(require 'romacs-popup)

(declare-function romacs-mode-menu-register "romacs-mode-menu" (mode target))
(declare-function romacs-list-row-bounds "romacs-list" (&optional position))

;;; Faces and options

(defface romacs-agent-board-row '((t :inherit romacs-layer-selection :extend t))
  "The agent board's selected item across both of its lines."
  :group 'romacs-agent)

(defface romacs-agent-board-bar '((t :inherit (romacs-popup-key romacs-layer-selection)))
  "The accent bar along the left edge of the selected board item."
  :group 'romacs-agent)

(defface romacs-agent-board-header '((t :inherit romacs-popup-title))
  "The agent board's header title."
  :group 'romacs-agent)

(defface romacs-agent-board-project '((t :inherit romacs-popup-also :weight semi-bold))
  "The project name in a board item's subtitle."
  :group 'romacs-agent)

(defface romacs-agent-board-meta '((t :inherit romacs-agent-dim))
  "Secondary metadata (model, context) in a board item's subtitle."
  :group 'romacs-agent)

(defface romacs-agent-board-settled '((t :inherit romacs-popup-also))
  "A settled or idle thread's title, quieter than active items yet legible."
  :group 'romacs-agent)

(defface romacs-agent-board-filter '((t :inherit romacs-popup-key))
  "Active filter terms shown in the board's header."
  :group 'romacs-agent)

(defconst romacs-agent-board--name "*romacs-agents*")

(defcustom romacs-agent-board-window-limit 64
  "Unloaded root sessions read on initial unfiltered board paint.
Set nil to read every session on disk at open."
  :type '(choice (const :tag "Read all" nil) integer)
  :group 'romacs-agent)

(defcustom romacs-agent-board-display 'drawer
  "How `romacs-agents' presents the board on graphic displays.
`drawer' floats it as a glass side drawer over the frame; `window' shows
it in the selected window.  A matching `display-buffer-alist' entry
always takes precedence."
  :type '(choice (const :tag "Floating side drawer" drawer)
                 (const :tag "Regular window" window))
  :group 'romacs-agent)

(defcustom romacs-agent-board-drawer-side 'left
  "Which side of the frame the floating board drawer docks to."
  :type '(choice (const left) (const right))
  :group 'romacs-agent)

(defcustom romacs-agent-board-drawer-width 56
  "Width of the floating board drawer: columns (integer) or frame fraction."
  :type '(choice integer float)
  :group 'romacs-agent)

(defcustom romacs-agent-board-history-limit 20
  "Transcripts shown in the Settled view before `h' expands all of them."
  :type 'natnum
  :group 'romacs-agent)

;;; The view: what the user chose, kept in the board's buffer

(defvar-local romacs-agent-board--settled nil "Non-nil: the Settled view shows.")
(defvar-local romacs-agent-board--words nil "Filter terms every thread shown matches, or nil.")
(defvar-local romacs-agent-board--settled-undo nil "Stack of recently settled session ID lists for undo.")
(defvar-local romacs-agent-board--all-history nil "Every transcript shows in Settled, not only the newest slice.")
(defvar-local romacs-agent-board--window-size nil "Current unloaded root window size, growing as the user scrolls.")
(defvar-local romacs-agent-board--more-sessions 0 "Unscanned older sessions beyond the current board window.")
(defvar-local romacs-agent-board--growing nil "Non-nil while auto-growing the board window.")
(defvar-local romacs-agent-board--last-rows nil "Rows rendered in the latest draw, for header counts.")
(defconst romacs-agent-board--scroll-margin 8
  "Lines from the end of the board at which the next window loads automatically.")
(defconst romacs-agent-board--context-threshold 60
  "Minimum context fill percentage shown in a board item's subtitle.")

(defun romacs-agent-board--view ()
  "The board's view, from its buffer's choices, for `romacs-agent-board-rows'."
  (list :settled romacs-agent-board--settled
        :words romacs-agent-board--words
        :all-history romacs-agent-board--all-history))

;;; Rows

(defun romacs-agent-board--children-of (summaries)
  "Map each parent id in SUMMARIES to its direct child summaries."
  (let ((children (make-hash-table :test #'equal)))
    (dolist (summary (reverse summaries))
      (when-let* ((parent (romacs-agent-summary-parent summary)))
        (push summary (gethash parent children))))
    children))

(defvar romacs-agent-board-source romacs-agent-log-local
  "Whose sessions the board shows and opens: this editor's or a remote's.")

(cl-defgeneric romacs-agent-board-source-live (source id)
  "SOURCE's session ID to act on, as it is now, or nil when it is gone.")

(cl-defgeneric romacs-agent-board-source-history (_source)
  "The harness transcripts the board lists with SOURCE's sessions, newest first."
  nil)

(cl-defmethod romacs-agent-board-source-history ((_source romacs-agent-log-local-source))
  (when romacs-agent-board--settled
    (romacs-agent-history-items
     (unless (eq romacs-agent-summary--unloaded-rows :unbound)
       romacs-agent-summary--unloaded-rows))))

(defun romacs-agent-board--project (cwd)
  "A project's abbreviated directory for CWD."
  (abbreviate-file-name (directory-file-name (expand-file-name (or cwd "~")))))

(defun romacs-agent-board--short-project (dir &optional disambiguate)
  "Short label for abbreviated project directory DIR.
When DISAMBIGUATE is non-nil, prepend its parent directory name."
  (let ((base (file-name-nondirectory dir)))
    (cond ((string-empty-p base) dir)
          ((not disambiguate) base)
          (t (let* ((parent (file-name-directory dir))
                    (up (and parent (file-name-nondirectory (directory-file-name parent)))))
               (if (and up (not (string-empty-p up))) (concat up "/" base) base))))))

(defun romacs-agent-board--project-labels (cwds)
  "Map each abbreviated directory in CWDS to a short unique display label."
  (let ((unique (make-hash-table :test #'equal))
        (counts (make-hash-table :test #'equal))
        (labels (make-hash-table :test #'equal)))
    (dolist (cwd cwds)
      (unless (gethash cwd unique)
        (puthash cwd t unique)
        (cl-incf (gethash (romacs-agent-board--short-project cwd) counts 0))))
    (maphash (lambda (cwd _)
               (let ((base (romacs-agent-board--short-project cwd)))
                 (puthash cwd (romacs-agent-board--short-project cwd (> (gethash base counts 0) 1)) labels)))
             unique)
    labels))

(defun romacs-agent-board--text (summary)
  "What a filter's words match in SUMMARY: title, project, provider, model."
  (downcase (string-join (delq nil (list (romacs-agent-summary-title summary)
                                         (romacs-agent-summary-cwd summary)
                                         (romacs-agent-summary-provider summary)
                                         (romacs-agent-summary-model summary)))
                         " ")))

(defun romacs-agent-board--text-matches-p (text words &optional parent)
  "Whether lower-case TEXT and PARENT match all filter terms in WORDS."
  (cl-every (lambda (word)
              (if (string-prefix-p "parent:" word)
                  (equal parent (substring word (length "parent:")))
                (string-search (downcase word) text)))
            words))

(defun romacs-agent-board--matches-p (summary words)
  "Whether SUMMARY matches all filter terms in WORDS."
  (or (null words)
      (romacs-agent-board--text-matches-p (romacs-agent-board--text summary) words
                                          (romacs-agent-summary-parent summary))))

(defun romacs-agent-board--sorted (summaries keys)
  "SUMMARIES by rank of their KEYS (a table), then the newest first."
  (sort (copy-sequence summaries)
        (lambda (a b)
          (let ((x (romacs-agent-ui--rank (gethash a keys)))
                (y (romacs-agent-ui--rank (gethash b keys))))
            (if (= x y)
                (> (or (romacs-agent-summary-last-time a) 0) (or (romacs-agent-summary-last-time b) 0))
              (< x y))))))

(defun romacs-agent-board--parent-filter-p (words)
  "Whether filter WORDS include an explicit `parent:ID' drill-down."
  (and (cl-some (lambda (word) (string-prefix-p "parent:" word)) words) t))

(defun romacs-agent-board--child-keys (session children keys)
  "Unsettled state keys of SESSION's direct delegated children."
  (if-let* ((direct (gethash (romacs-agent-summary-id session) children)))
      (cl-loop for child in direct
               for key = (gethash child keys)
               unless (eq key 'settled)
               collect key)
    (cl-loop for row in (romacs-agent-summary-children-rows session)
             for key = (plist-get row :key)
             when (and (plist-get row :id) (not (eq key 'settled)))
             collect key)))

(defun romacs-agent-board--thread-row (session children keys labels)
  "Flat board row plist for SESSION using CHILDREN, KEYS, and project LABELS."
  (let ((cwd (romacs-agent-board--project (romacs-agent-summary-cwd session))))
    (list :kind 'thread :id (romacs-agent-summary-id session) :summary session
          :key (gethash session keys) :cwd cwd
          :project (or (gethash cwd labels) (romacs-agent-board--short-project cwd))
          :children (romacs-agent-board--child-keys session children keys))))

(defun romacs-agent-board--history-text (item cwd)
  "Lower-case searchable text for transcript ITEM in project CWD."
  (downcase (string-join (delq nil (list (plist-get item :title) cwd
                                         (when-let* ((h (plist-get item :harness))) (format "%s" h))))
                         " ")))

(defun romacs-agent-board--history-rows (history view labels)
  "Flat transcript rows from newest-first HISTORY for VIEW using LABELS."
  (let* ((words (plist-get view :words))
         (items (seq-filter (lambda (item)
                              (or (null words)
                                  (romacs-agent-board--text-matches-p
                                   (romacs-agent-board--history-text item (romacs-agent-board--project (plist-get item :cwd)))
                                   words)))
                            history))
         (limit (if (and (boundp 'romacs-agent-history-per-project)
                         (< romacs-agent-history-per-project romacs-agent-board-history-limit)
                         (not (eql romacs-agent-history-per-project 3)))
                    romacs-agent-history-per-project
                  romacs-agent-board-history-limit))
         (shown (if (plist-get view :all-history) items (seq-take items limit))))
    (append (mapcar (lambda (item)
                      (let ((cwd (romacs-agent-board--project (plist-get item :cwd))))
                        (list :kind 'history :id (plist-get item :path) :item item
                              :cwd cwd :project (or (gethash cwd labels) (romacs-agent-board--short-project cwd)))))
                    shown)
            (and (> (length items) (length shown))
                 (list (list :kind 'more :id 'more :count (- (length items) (length shown))))))))

(defun romacs-agent-board--prepare (sessions history)
  "Index SESSIONS, sort roots across all projects, and compute project labels."
  (let ((children (romacs-agent-board--children-of sessions))
        (keys (make-hash-table :test #'eq))
        cwds)
    (dolist (session sessions)
      (puthash session (romacs-agent-summary-state-key session) keys)
      (push (romacs-agent-board--project (romacs-agent-summary-cwd session)) cwds))
    (dolist (item history)
      (push (romacs-agent-board--project (plist-get item :cwd)) cwds))
    (let* ((sorted (romacs-agent-board--sorted sessions keys))
           (roots (seq-filter (lambda (session) (null (romacs-agent-summary-parent session))) sorted)))
      (list sorted children keys roots history (romacs-agent-board--project-labels cwds)))))

(defun romacs-agent-board--listing-rows (listing view)
  "Project a prepared LISTING into flat rows for VIEW."
  (pcase-let* ((`(,sessions ,children ,keys ,roots ,history ,labels) listing)
               (words (plist-get view :words))
               (settled-view (and (plist-get view :settled) t))
               (pool (if (romacs-agent-board--parent-filter-p words) sessions roots))
               (threads (cl-loop for session in pool
                                 when (and (eq (eq (gethash session keys) 'settled) settled-view)
                                           (romacs-agent-board--matches-p session words))
                                 collect (romacs-agent-board--thread-row session children keys labels))))
    (append threads
            (when settled-view
              (or (romacs-agent-board--history-rows history view labels)
                  (and (plist-get view :reading)
                       (list (list :kind 'reading :id 'reading))))))))

(defun romacs-agent-board-rows (sessions history view)
  "The board's flat rows for SESSIONS and HISTORY in VIEW.
Active view lists unsettled root sessions across projects ordered by
urgency then recency; Settled view lists settled root sessions followed
by harness transcripts.  An explicit `parent:ID' filter term in VIEW's
:words lists that parent's delegated children flat.
Each row is a plist of :kind (`thread', `history', `more', or `reading'),
:id, and for threads/history :project and :cwd."
  (romacs-agent-board--listing-rows (romacs-agent-board--prepare sessions history) view))

;;; Cells and subtitles

(defun romacs-agent-board-state (row)
  "ROW's state: its 1-cell HUD mark when glyphs are on, else its word."
  (when-let* ((key (plist-get row :key)))
    (let* ((state (romacs-agent-ui--state-of key (romacs-agent-summary-watch-unit (plist-get row :summary))))
           (word (nth 2 state)))
      (if romacs-agent-glyphs
          (let ((mark (if (eq key 'settled)
                          (propertize (romacs-agent-glyph 'board-settled) 'face 'romacs-agent-dim)
                        (romacs-agent-ui--mark (romacs-agent-ui--chip-kind key)))))
            (if word (propertize mark 'help-echo word) mark))
        (romacs-agent-ui--label state)))))

(defun romacs-agent-board-state-width ()
  "The state column's width: 1 cell with monochrome glyphs, else up to 9."
  (if romacs-agent-glyphs
      1
    (min 9 (apply #'max 1 (mapcar (lambda (state) (string-width (or (romacs-agent-ui--label state) "")))
                                  romacs-agent-ui--states)))))

(defun romacs-agent-board-title (row)
  "ROW's title: bold unread, crisp active, softer when idle or settled."
  (let* ((summary (plist-get row :summary))
         (key (plist-get row :key))
         (text (or (romacs-agent-summary-title summary) "")))
    (propertize text
                'help-echo text
                'face (cond ((eq key 'settled) 'romacs-agent-board-settled)
                            ((romacs-agent--unseen-p (romacs-agent-summary-seen-seq summary)
                                                     (romacs-agent-summary-done-seq summary))
                             'romacs-agent-unread)
                            ((memq key '(idle ended detached)) 'romacs-agent-board-settled)
                            (t 'default)))))

(defun romacs-agent-board--status-word (row)
  "Short semantic status cue for ROW when glyph mode hides the state word."
  (when romacs-agent-glyphs
    (pcase (plist-get row :key)
      ('approval (propertize "approval" 'face 'romacs-agent-approval))
      ('question (propertize "question" 'face 'romacs-agent-approval))
      ('failed (propertize "failed" 'face 'romacs-agent-error))
      ('watching (let* ((unit (romacs-agent-summary-watch-unit (plist-get row :summary)))
                        (label (and unit (nth 2 (romacs-agent-ui--state-of 'watching unit)))))
                   (propertize (or label "watching") 'face 'romacs-agent-running)))
      ('working (propertize "working" 'face 'romacs-agent-running)))))

(defun romacs-agent-board-doing (row)
  "ROW's worker rollup, active tool, or concise status cue."
  (let ((children (plist-get row :children)))
    (or (and children
             (if romacs-agent-glyphs
                 (romacs-agent-ui--kind-counts children)
               (romacs-agent-ui--rollup children)))
        (and (eq (plist-get row :key) 'working)
             (when-let* ((tool (romacs-agent-summary-active-tool (plist-get row :summary))))
               (propertize (romacs-agent-ui--tool-name tool) 'face 'romacs-agent-running)))
        (and children romacs-agent-glyphs
             (let ((n (length children)))
               (propertize (format "%s %d" (romacs-agent-glyph 'delegate) n)
                           'face 'romacs-agent-board-meta
                           'help-echo (format "%d delegated thread%s" n (if (= n 1) "" "s")))))
        (romacs-agent-board--status-word row))))

(defun romacs-agent-board-context (row)
  "How full ROW's context is when it meets the display threshold.
Returns nil below `romacs-agent-board--context-threshold' percent."
  (when-let* ((summary (plist-get row :summary))
              (used (romacs-agent-summary-context-used summary))
              (window (romacs-agent-summary-context-window summary))
              ((and (numberp used) (numberp window) (> window 0)))
              (pct (round (* 100.0 (/ used (float window)))))
              ((>= pct romacs-agent-board--context-threshold)))
    (propertize (format "%d%%" pct)
                'face (if (>= pct 85) 'warning 'romacs-agent-board-meta))))

(defun romacs-agent-board-instance (row)
  "ROW's harness and model; its account on hover."
  (let* ((summary (plist-get row :summary))
         (harness (romacs-agent-summary-harness summary))
         (model (or (romacs-agent-summary-model summary)
                    (romacs-agent-summary-selected-model summary)))
         (short (if (and model harness) (string-remove-prefix (concat (symbol-name harness) "-") model) model))
         (icon (and romacs-agent-glyphs (fboundp 'romacs-agent-ui--harness-icon)
                    (romacs-agent-ui--harness-icon harness)))
         (text (if icon
                   (concat icon (if (and short (not (string-empty-p short))) (concat " " short) ""))
                 (romacs-agent-ui--instance (and harness (symbol-name harness)) harness model nil))))
    (propertize text 'face 'romacs-agent-board-meta
                'help-echo (format "account %s" (romacs-agent-summary-provider summary)))))

(defun romacs-agent-board--span (seconds)
  "SECONDS, compactly."
  (cond ((< seconds 60) (format "%ds" seconds))
        ((< seconds 3600) (format "%dm" (/ seconds 60)))
        (t (format "%dh" (/ seconds 3600)))))

(defun romacs-agent-board-time (row)
  "How long ROW's turn has run, else how long ago it last did something."
  (let* ((summary (plist-get row :summary)) (start (romacs-agent-summary-turn-start summary)))
    (propertize (if (and (eq (plist-get row :key) 'working) (numberp start))
                    (romacs-agent-board--span (floor (- (float-time) start)))
                  (romacs-agent-ui--ago (romacs-agent-summary-last-time summary)))
                'face 'romacs-popup-also)))

(defun romacs-agent-board--right-cell (text width)
  "Right-align TEXT inside WIDTH columns."
  (let* ((text (or text ""))
         (cut (if (<= (string-width text) width) text (romacs-truncate text width)))
         (pad (max 0 (- width (string-width cut)))))
    (concat (make-string pad ?\s) cut)))

(defun romacs-agent-board--time-cell (row)
  "Right-aligned 4-column time cell for ROW."
  (romacs-agent-board--right-cell (romacs-agent-board-time row) 4))

(defun romacs-agent-board--subtitle-text (row)
  "Second-line subtitle for thread ROW: project, activity/rollup, model, context."
  (let* ((sep (propertize " · " 'face 'romacs-agent-board-meta))
         (project (when-let* ((name (plist-get row :project)))
                    (propertize name 'face 'romacs-agent-board-project
                                'help-echo (plist-get row :cwd))))
         (parts (delq nil (list project
                                (romacs-agent-board-doing row)
                                (let ((inst (romacs-agent-board-instance row)))
                                  (and (not (string-empty-p inst)) inst))
                                (romacs-agent-board-context row)))))
    (mapconcat #'identity parts sep)))

;;; Lines (2-line todo cards)

(defun romacs-agent-board--align-pad (text col &optional align-col)
  "Pad TEXT to width COL, snapping visually to ALIGN-COL (default COL)."
  (let ((n (max 1 (- col (string-width text)))))
    (concat text (propertize (make-string n ?\s) 'display `(space :align-to ,(or align-col col))))))

(defun romacs-agent-board--align-right (left right width &optional right-margin)
  "Place RIGHT flush against WIDTH's right edge (less RIGHT-MARGIN) after LEFT."
  (let* ((margin (or right-margin 1))
         (rw (string-width right))
         (extra (ceiling (* 0.65 (cl-count-if (lambda (c) (>= c #x2500)) right))))
         (target (+ rw extra margin))
         (gap (max 1 (- width (string-width left) target))))
    (concat left
            (propertize (make-string gap ?\s) 'display `(space :align-to (- right ,target)))
            right)))

(defun romacs-agent-board--state-cell (row width)
  "State mark for ROW padded to WIDTH columns."
  (romacs-list-cell (romacs-agent-board-state row) width))

(defun romacs-agent-board--live-cell (fn row width live)
  "Format FN on ROW to WIDTH, marking it live when LIVE is non-nil."
  (let ((cell (romacs-list-cell (funcall fn row) width)))
    (if live (propertize cell 'romacs-list-live (list fn width)) cell)))

(defun romacs-agent-board--thread-glyph-line (row width)
  "Thread ROW with 1-cell HUD mark, crisp title, and subtitle, WIDTH cols wide."
  (let* ((gutter (if romacs-list-selection-bar 1 0))
         (live (eq (plist-get row :key) 'working))
         (title-col 2)
         (time-w 4)
         (head (romacs-agent-board--align-pad (or (romacs-agent-board-state row) "")
                                              title-col (+ gutter title-col)))
         (title (romacs-truncate (romacs-agent-board-title row) (max 8 (- width title-col time-w 2))))
         (time (romacs-agent-board--live-cell #'romacs-agent-board--time-cell row time-w live))
         (line1 (romacs-agent-board--align-right (concat head title) time width 1))
         (lead2 (romacs-agent-board--align-pad "" title-col (+ gutter title-col)))
         (sub-w (max 8 (- width title-col 2)))
         (sub (if live
                  (romacs-agent-board--live-cell #'romacs-agent-board--subtitle-text row sub-w t)
                (romacs-truncate (romacs-agent-board--subtitle-text row) sub-w))))
    (concat line1 "\n" lead2 sub)))

(defun romacs-agent-board--thread-plain-line (row width)
  "Thread ROW rendered as plain text when `romacs-agent-glyphs' is nil."
  (let* ((lead (if romacs-list-selection-bar "" " "))
         (state-w (romacs-agent-board-state-width))
         (head (concat lead (romacs-agent-board--state-cell row state-w) " "))
         (live (eq (plist-get row :key) 'working))
         (time-w 4)
         (title-w (max 8 (- width (string-width head) 1 time-w)))
         (time (romacs-agent-board--live-cell #'romacs-agent-board--time-cell row time-w live))
         (line1 (concat head (romacs-list-cell (romacs-agent-board-title row) title-w) " " time))
         (sub-lead (concat lead "  "))
         (sub-w (max 8 (- width (string-width sub-lead))))
         (sub (romacs-agent-board--live-cell #'romacs-agent-board--subtitle-text row sub-w live)))
    (concat (if (<= (string-width line1) width) line1 (romacs-truncate line1 width))
            "\n" sub-lead sub)))

(defun romacs-agent-board--thread-line (row width)
  "Thread ROW rendered as two lines WIDTH columns wide."
  (if romacs-agent-glyphs
      (romacs-agent-board--thread-glyph-line row width)
    (romacs-agent-board--thread-plain-line row width)))

(defun romacs-agent-board--history-line (row width)
  "Transcript ROW rendered as two lines WIDTH columns wide."
  (let* ((gutter (if romacs-list-selection-bar 1 0))
         (item (plist-get row :item))
         (glyph (propertize (romacs-agent-glyph 'board-history) 'face 'romacs-agent-dim))
         (title-col (if romacs-agent-glyphs 2 (+ (if romacs-list-selection-bar 0 1) (romacs-agent-board-state-width) 1)))
         (head (if romacs-agent-glyphs
                   (romacs-agent-board--align-pad glyph title-col (+ gutter title-col))
                 (concat (if romacs-list-selection-bar "" " ")
                         (romacs-list-cell glyph (romacs-agent-board-state-width)) " ")))
         (raw-title (or (plist-get item :title) ""))
         (title (propertize (romacs-truncate raw-title (max 8 (- width title-col 6)))
                            'face 'romacs-agent-board-settled 'help-echo raw-title))
         (age (romacs-agent-board--right-cell
               (propertize (romacs-agent-ui--ago (plist-get item :mtime)) 'face 'romacs-popup-also) 4))
         (line1 (romacs-agent-board--align-right (concat head title) age width 1))
         (sub-lead (if romacs-agent-glyphs
                       (romacs-agent-board--align-pad "" title-col (+ gutter title-col))
                     (concat (if romacs-list-selection-bar "" " ") "  ")))
         (harness (when-let* ((h (plist-get item :harness))) (propertize (format "%s" h) 'face 'romacs-agent-board-meta)))
         (project (when-let* ((p (plist-get row :project)))
                    (propertize p 'face 'romacs-agent-board-project 'help-echo (plist-get row :cwd))))
         (sub (mapconcat #'identity (delq nil (list project harness)) (propertize " · " 'face 'romacs-agent-board-meta))))
    (concat line1 "\n" sub-lead (romacs-truncate sub (max 8 (- width (string-width sub-lead) 2))))))

(defun romacs-agent-board--line (row width)
  "ROW as one or two lines WIDTH columns wide."
  (pcase (plist-get row :kind)
    ('thread (romacs-agent-board--thread-line row width))
    ('history (romacs-agent-board--history-line row width))
    ('more (romacs-key-hint
            (format "  %s %d more  (\\[romacs-agent-board-history] shows all)"
                    (romacs-agent-glyph 'board-history) (plist-get row :count))
            'romacs-popup-also))
    ('reading (propertize
               (romacs-truncate (concat "  " (romacs-agent-glyph 'board-history) " Reading harness transcripts...")
                                (max 1 width))
               'face 'romacs-agent-dim))))

(defun romacs-agent-board--keys-of (rows)
  "The states of every thread ROWS show."
  (delq nil (mapcar (lambda (row) (and (eq (plist-get row :kind) 'thread) (plist-get row :key))) rows)))

(defun romacs-agent-board--live-p (rows)
  "Whether one of the threads ROWS show works: the banner moves."
  (and (seq-intersection (romacs-agent-board--keys-of rows) romacs-agent-ui--live-keys) t))

;;; Fixed header (`header-line-format') and pinned footer (`mode-line-format')

(defvar romacs-agent-board-mode-map)
(defvar-local romacs-agent-board--footer-cache nil
  "Cached (KEY KEYMAP-GENERATION STRING) for the pinned bottom footer.")

(defun romacs-agent-board--header (width)
  "Fixed 1-line header WIDTH columns wide: title, filter, and counts."
  (let* ((machine (and (not (eq romacs-agent-board--drawn-source 'drawing))
                       (romacs-agent-board-source-machine (or romacs-agent-board--drawn-source romacs-agent-board-source))))
         (raw-title (concat " " (propertize (if romacs-agent-board--settled "Settled" "Agents")
                                            'face 'romacs-agent-board-header)
                            (if machine (propertize (concat " · " machine) 'face 'romacs-popup-also) "")
                            (if romacs-agent-board--words
                                (concat "  " (propertize (concat "/ " (string-join romacs-agent-board--words " "))
                                                         'face 'romacs-agent-board-filter))
                              "")))
         (rows romacs-agent-board--last-rows)
         (count (cl-count-if (lambda (r) (memq (plist-get r :kind) '(thread history))) rows))
         (rollup (unless romacs-agent-board--settled
                   (let ((keys (romacs-agent-board--keys-of rows)))
                     (if romacs-agent-glyphs
                         (romacs-agent-ui--kind-counts keys)
                       (romacs-agent-ui--rollup keys)))))
         (summary (propertize (number-to-string count) 'face 'romacs-popup-also))
         (right (concat (if rollup (concat rollup (propertize " · " 'face 'romacs-agent-dim)) "") summary))
         (title (romacs-truncate raw-title (max 8 (- width (string-width right) 3)))))
    (romacs-agent-board--align-right title right width 1)))

(defun romacs-agent-board--footer-specs (row &optional finished)
  "Prioritized (COMMAND . LABEL) hints for ROW and FINISHED count."
  (let ((kind (plist-get row :kind))
        (key (plist-get row :key))
        (hist-label (if romacs-agent-board--all-history "recent" "all")))
    (if romacs-agent-board--settled
        (delq nil
              (list (when (memq kind '(thread history)) '(romacs-agent-board-open . "open"))
                    (when (eq kind 'thread) '(romacs-agent-board-settle . "restore"))
                    (when (eq kind 'history) '(romacs-agent-board-resume . "resume"))
                    (cons 'romacs-agent-board-history hist-label)
                    '(romacs-agent-board-toggle-settled . "inbox")))
      (delq nil
            (list (when (memq key '(approval question)) '(romacs-agent-board-approve . "approve"))
                  (when row '(romacs-agent-board-open . "open"))
                  (when (eq kind 'thread) '(romacs-agent-board-settle . "settle"))
                  (when (and finished (> finished 0))
                    (cons 'romacs-agent-board-settle-finished (format "settle %d" finished)))
                  '(romacs-agent-board-toggle-settled . "settled")
                  (when romacs-agent-board--settled-undo '(romacs-agent-board-undo-settle . "undo"))
                  '(romacs-agent-board-filter . "filter")
                  '(romacs-agent-board-new . "new"))))))

(defun romacs-agent-board--footer-string (width row finished)
  "Pinned 1-line footer WIDTH columns wide for ROW and FINISHED count."
  (let* ((close (romacs-key-hints '((quit-window . "close")) 'romacs-popup-also))
         (limit (max 8 (- width (string-width close) 3)))
         (left (romacs-key-hints (romacs-agent-board--footer-specs row finished) 'romacs-popup-also limit "  ")))
    (romacs-agent-board--align-right (concat " " left) close width 1)))

(defun romacs-agent-board--footer ()
  "Cached pinned bottom footer for the board's `mode-line-format'."
  (let* ((row (romacs-list-row))
         (width (or romacs-list--width 55))
         (finished (if romacs-agent-board--settled 0
                     (length (romacs-agent-board--finished romacs-agent-board--last-rows))))
         (undo (and romacs-agent-board--settled-undo t))
         (key (list romacs-agent-board--settled romacs-agent-board--all-history
                    finished undo (plist-get row :kind) (plist-get row :key) width)))
    (unless (and (equal key (car romacs-agent-board--footer-cache))
                 (eql (cadr romacs-agent-board--footer-cache) (romacs--keymap-generation)))
      (setq romacs-agent-board--footer-cache
            (list key (romacs--keymap-generation) (romacs-agent-board--footer-string width row finished))))
    (nth 2 romacs-agent-board--footer-cache)))

;;; Drawing

(defun romacs-agent-board--empty ()
  "What the board says with no row: a calm line in the text's own colour,
then a quiet one; the footer names the commands."
  (concat (propertize (if romacs-agent-board--settled "Nothing is settled" "All settled") 'face 'bold) "\n"
          (propertize (if romacs-agent-board--settled "No settled sessions" "No active sessions") 'face 'romacs-agent-dim)))

(defvar-local romacs-agent-board--listing nil
  "The board's prepared listing as (SOURCE LOADED-LIMIT . DATA).")

(defun romacs-agent-board--full-needed-p (source)
  "Whether the current board view requires reading every session on disk."
  (or romacs-agent-board--words
      romacs-agent-board--settled
      (null romacs-agent-board-window-limit)
      (not (romacs-agent-log-local-source-p source))))

(defun romacs-agent-board--listing (source)
  "Return the current listing from SOURCE, reading it once after a change.
Unfiltered opens read `romacs-agent-board--window-size' (default
`romacs-agent-board-window-limit') rows; filtering or Settled upgrades to full."
  (let* ((full (romacs-agent-board--full-needed-p source))
         (target (unless full (or romacs-agent-board--window-size romacs-agent-board-window-limit)))
         (cached romacs-agent-board--listing)
         (loaded (and cached (cadr cached)))
         (usable (and cached (eq (car cached) source)
                      (or (null loaded) (and (not full) (integerp loaded) (<= target loaded))))))
    (unless usable
      (let* ((romacs-agent-summary--window-more 0)
             (romacs-agent-summary--unloaded-rows nil)
             (summaries (if target
                            (romacs-agent-summary nil source target)
                          (romacs-agent-summary nil source)))
             (more (if target romacs-agent-summary--window-more 0))
             (prepared (romacs-agent-board--prepare summaries (romacs-agent-board-source-history source))))
        (setq romacs-agent-board--more-sessions more
              romacs-agent-board--listing (cl-list* source (and (> more 0) target) prepared))))
    (cddr romacs-agent-board--listing)))

(defun romacs-agent-board--near-end-p (pos)
  "Whether buffer position POS is near `point-max' for auto-growing the window."
  (let* ((total (count-lines (point-min) (point-max)))
         (margin (min romacs-agent-board--scroll-margin (max 2 (/ total 3)))))
    (<= (count-lines pos (point-max)) margin)))

(defun romacs-agent-board--maybe-grow (&optional window start)
  "Load the next board window when point or WINDOW nears the end of loaded rows."
  (when (and (not romacs-agent-board--growing)
             (> romacs-agent-board--more-sessions 0)
             (integerp romacs-agent-board-window-limit)
             (not (romacs-agent-board--full-needed-p romacs-agent-board-source))
             (if window
                 (and (> start (point-min))
                      (romacs-agent-board--near-end-p (window-end window t)))
               (and (not (memq this-command '(romacs-agents revert-buffer)))
                    (> (point) (point-min))
                    (romacs-agent-board--near-end-p (point)))))
    (let ((romacs-agent-board--growing t)
          (base (or romacs-agent-board--window-size romacs-agent-board-window-limit)))
      (setq romacs-agent-board--window-size (* 2 (max base 1)))
      (romacs-agent-board--redraw))))

(defun romacs-agent-board--render (buffer &optional columns)
  "Draw BUFFER's board COLUMNS wide, by default as wide as its windows."
  (with-current-buffer buffer
    (let* ((source romacs-agent-board-source)
           (rows (romacs-agent-board--listing-rows (romacs-agent-board--listing source)
                                                   (romacs-agent-board--view)))
           (width (or columns (romacs-list-columns buffer))))
      (setq romacs-agent-board--drawn-source 'drawing
            romacs-agent-board--last-rows rows
            romacs-list-banner (not romacs-agent-board--settled)
            romacs-agent-board--footer-cache nil)
      (romacs-list-render buffer rows width)
      (setq romacs-agent-board--drawn-source source
            header-line-format (romacs-agent-board--header width))
      (force-mode-line-update))))

(defun romacs-agent-board--fresh (row)
  "ROW of its session's summary read again, for its live cells."
  (let ((summary (or (romacs-agent-summary-kept (plist-get row :id))
                     (romacs-agent-summary (plist-get row :id) romacs-agent-board-source))))
    (if (or (null summary) (eq summary (plist-get row :summary))) row
      (plist-put (copy-sequence row) :summary summary))))

(defun romacs-agent-board--shown ()
  "The board's buffer, while it shows."
  (when-let* ((buffer (get-buffer romacs-agent-board--name))
              ((romacs-list-windows buffer)))
    buffer))

(defun romacs-agent-board--refresh ()
  "Invalidate the listing and draw it again while the board shows."
  (let ((shown (romacs-agent-board--shown)))
    (when-let* ((buffer (or shown (get-buffer romacs-agent-board--name))))
      (with-current-buffer buffer (setq romacs-agent-board--listing nil))
      (when shown (romacs-agent-board--render buffer)))))

(defun romacs-agent-board--local-refresh ()
  "Refresh the board when its listing is this editor's own."
  (when (romacs-agent-log-local-source-p romacs-agent-board-source)
    (romacs-agent-board--refresh)))

(defun romacs-agent-board--listing-event (_session event)
  "Invalidate the local listing when EVENT can move its filter inputs."
  (when-let* (((memq (plist-get event :type) '(changed selection cwd title)))
              ((romacs-agent-log-local-source-p romacs-agent-board-source))
              (buffer (get-buffer romacs-agent-board--name)))
    (with-current-buffer buffer (setq romacs-agent-board--listing nil))))

(add-hook 'romacs-agent-event-functions #'romacs-agent-board--listing-event)
(add-hook 'romacs-agent-ui-changed-hook #'romacs-agent-board--local-refresh)

(defun romacs-agent-board--redraw (&optional listing-changed)
  "Draw the board, re-reading the listing when LISTING-CHANGED is non-nil."
  (when listing-changed (setq romacs-agent-board--listing nil))
  (romacs-agent-board--render (current-buffer)))

;;; Commands

(defvar-local romacs-agent-board--drawn-source nil
  "The source whose sessions the board shows, drawn whole; `drawing' mid-draw.")

(defun romacs-agent-board--acting ()
  "Refuse unless this editor acts on the sessions the board shows, drawn whole."
  (unless (and (not (eq romacs-agent-board--drawn-source 'drawing))
               (romacs-agent-log-source-commands-p (or romacs-agent-board--drawn-source romacs-agent-board-source)))
    (user-error "These sessions are another machine's: shown, not acted on from here")))

(defun romacs-agent-board--session ()
  "The session on this item, to act on."
  (romacs-agent-board--acting)
  (romacs-agent-board--live (or (plist-get (romacs-list-row) :summary) (user-error "No thread on this line"))))

(defconst romacs-agent-board--here '(display-buffer-same-window)
  "Where what the board opens shows: in its window (or the user's, from a drawer).")

(defun romacs-agent-board--show-chat (session)
  "Show SESSION's chat."
  (romacs-agent-show session romacs-agent-board--here romacs-agent-board-source))

(defun romacs-agent-board--open-row (row)
  "Open ROW, a thread, transcript, or \"more\" row."
  (pcase (plist-get row :kind)
    ('thread (romacs-agent-board--show-chat (romacs-agent-board--live (plist-get row :summary))))
    ('history (romacs-agent-history-open (plist-get row :item) romacs-agent-board--here))
    ('more (romacs-agent-board-history))))

(defun romacs-agent-board-open ()
  "Open the thread on this item, the transcript read-only, or expand
all transcripts."
  (interactive nil romacs-agent-board-mode)
  (romacs-agent-board--open-row (or (romacs-list-row) (user-error "Nothing on this line"))))

(defun romacs-agent-board-mouse-open (event)
  "Select and open the board item clicked by mouse EVENT."
  (interactive "e" romacs-agent-board-mode)
  (when-let* ((pos (posn-point (event-start event))))
    (goto-char pos)
    (when-let* ((bounds (romacs-list-row-bounds)))
      (goto-char (car bounds))
      (romacs-list-highlight)
      (romacs-agent-board-open))))

(defun romacs-agent-board-scroll-up ()
  "Scroll the board forward by a few lines."
  (interactive nil romacs-agent-board-mode)
  (ignore-errors (scroll-up 4)))

(defun romacs-agent-board-scroll-down ()
  "Scroll the board backward by a few lines."
  (interactive nil romacs-agent-board-mode)
  (ignore-errors (scroll-down 4)))

(defun romacs-agent-board--live (summary)
  "The session of SUMMARY as it is now, unless gone: then redraw the board."
  (or (romacs-agent-board-source-live romacs-agent-board-source (romacs-agent-summary-id summary))
      (progn (romacs-agent-board--redraw t)
             (user-error "That thread is gone: the board is drawn again"))))

(cl-defmethod romacs-agent-board-source-live ((_source romacs-agent-log-local-source) id)
  "Session ID, loaded first when it is not."
  (romacs-agent-get id))

(defun romacs-agent-board-approve ()
  "Allow the tool call this thread waits on; a question opens its chat."
  (interactive nil romacs-agent-board-mode)
  (let* ((session (romacs-agent-board--session))
         (asks (romacs-agent-asks session))
         (tool (car (seq-difference asks (romacs-agent-questions session)))))
    (cond (tool (romacs-agent-respond session tool t nil 'user))
          (asks (romacs-agent-board--show-chat session))
          (t (user-error "%s waits on no approval" (romacs-agent-title session))))))

(defun romacs-agent-board-interrupt ()
  "Interrupt this thread's turn."
  (interactive nil romacs-agent-board-mode)
  (romacs-agent-interrupt (romacs-agent-board--session)))

(defun romacs-agent-board-stop ()
  "Stop this thread's harness."
  (interactive nil romacs-agent-board-mode)
  (let ((session (romacs-agent-board--session)))
    (when (yes-or-no-p (format "Stop %s? " (romacs-agent-title session)))
      (romacs-agent-stop session))))

(defun romacs-agent-board-resume ()
  "Resume this thread, or go on with this transcript as a thread."
  (interactive nil romacs-agent-board-mode)
  (romacs-agent-board--acting)
  (let ((row (romacs-list-row)))
    (if (eq (plist-get row :kind) 'history)
        (romacs-agent-history-resume (plist-get row :item) romacs-agent-board--here)
      (romacs-agent-resume (romacs-agent-board--session)))))

(defun romacs-agent-board--live-workers-p (summary)
  "Whether SUMMARY has any delegated worker still live."
  (cl-some (lambda (child)
             (and (plist-get child :id)
                  (memq (plist-get child :key) romacs-agent-ui--live-keys)))
           (romacs-agent-summary-children-rows summary)))

(defun romacs-agent-board-settle ()
  "Hide this thread in Settled and close its chat, or restore a settled one."
  (interactive nil romacs-agent-board-mode)
  (romacs-agent-board--acting)
  (let* ((row (romacs-list-row))
         (summary (or (plist-get row :summary) (user-error "No thread on this line")))
         (id (romacs-agent-summary-id summary))
         (was-settled (eq (plist-get row :key) 'settled)))
    (unless (romacs-agent-settle-recorded id was-settled) (user-error "That thread is gone"))
    (unless was-settled
      (romacs-agent-log-close-chat id)
      (push (list id) romacs-agent-board--settled-undo))
    (romacs-agent-board--redraw t)
    (unless was-settled
      (if (romacs-agent-board--live-workers-p summary)
          (message "Delegated tasks are still at work. Their results will wait until you bring this thread back.")
        (message "%s" (romacs-key-hint "Settled (\\[romacs-agent-board-undo-settle] to undo)"))))))

(defun romacs-agent-board-undo-settle ()
  "Restore the most recently settled thread or batch on this board."
  (interactive nil romacs-agent-board-mode)
  (romacs-agent-board--acting)
  (unless romacs-agent-board--settled-undo
    (user-error "Nothing to undo"))
  (let* ((ids (pop romacs-agent-board--settled-undo))
         (restored (cl-remove-if-not (lambda (id) (romacs-agent-settle-recorded id t)) ids)))
    (unless restored
      (user-error "That thread is gone"))
    (romacs-agent-board--redraw t)
    (romacs-list-goto (car restored))
    (romacs-list-highlight)
    (message "Restored %d thread%s" (length restored) (if (cdr restored) "s" ""))))

(declare-function romacs-agent-adopt "romacs-agent-delegate" (child parent &optional steal))
(declare-function romacs-agent-read-adoption "romacs-agent-delegate" (&optional child))

(defun romacs-agent-board-adopt ()
  "Move this thread under another thread, read, as its parent
\(`romacs-agent-adopt')."
  (interactive nil romacs-agent-board-mode)
  (apply #'romacs-agent-adopt (romacs-agent-read-adoption (romacs-agent-id (romacs-agent-board--session))))
  (romacs-agent-board--redraw t))

(defun romacs-agent-board--finished (rows)
  "The ids of the threads of ROWS with nothing going on."
  (cl-loop for row in rows
           when (and (eq (plist-get row :kind) 'thread)
                     (not (memq (plist-get row :key) romacs-agent-ui--live-keys))
                     (not (eq (plist-get row :key) 'settled)))
           collect (plist-get row :id)))

(defun romacs-agent-board-settle-finished ()
  "Settle every thread shown with nothing going on."
  (interactive nil romacs-agent-board-mode)
  (romacs-agent-board--acting)
  (let ((finished (romacs-agent-board--finished (romacs-list-shown-rows))))
    (unless finished (user-error "No finished threads"))
    (when (y-or-n-p (format "Settle %d finished thread%s? " (length finished) (if (cdr finished) "s" "")))
      (dolist (id finished)
        (romacs-agent-settle-recorded id)
        (romacs-agent-log-close-chat id))
      (push finished romacs-agent-board--settled-undo)
      (romacs-agent-board--redraw t)
      (message "%s" (romacs-key-hint
                     (format "Settled %d thread%s (\\[romacs-agent-board-undo-settle] to undo)"
                             (length finished) (if (cdr finished) "s" "")))))))

(defun romacs-agent-board-new (&optional source)
  "Start a new thread on SOURCE, offering this item's project directory."
  (interactive (list (romacs-agent-board--read-machine)) romacs-agent-board-mode)
  (let* ((source (or source romacs-agent-board-source))
         (row (romacs-list-row))
         (shown (or romacs-agent-board--drawn-source romacs-agent-board-source))
         (cwd (and (eq source shown)
                   (cond ((plist-get row :summary) (romacs-agent-summary-cwd (plist-get row :summary)))
                         ((plist-get row :item) (plist-get (plist-get row :item) :cwd))
                         ((plist-get row :cwd))))))
    (romacs-agent-board-source-new source cwd)))

(declare-function romacs-agent-remote--hosts "romacs-agent-remote" ())
(declare-function romacs-agent-remote-source "romacs-agent-remote" (name))

(defun romacs-agent-board--read-machine ()
  "The source of the machine a new thread runs on: local when alone, else read."
  (let* ((board (or romacs-agent-board--drawn-source romacs-agent-board-source))
         (shown (and (not (eq board 'drawing)) (romacs-agent-board-source-machine board))))
    (if (not (or shown (romacs-agent-machines-other) (bound-and-true-p romacs-agent-remote-hosts)
                 (bound-and-true-p romacs-agent-remote-host)))
        romacs-agent-log-local
      (require 'romacs-agent-remote)
      (let* ((here (or (car (romacs-agent-machine-here)) (system-name)))
             (others (mapcar #'car (romacs-agent-remote--hosts)))
             (names (delete-dups (append (list here) (and shown (list shown)) others)))
             (name (romacs-agent--read-ordered "Run on machine: " names nil nil t nil nil (or shown here))))
        (cond ((equal name here) romacs-agent-log-local)
              ((equal name shown) board)
              (t (romacs-agent-remote-source name)))))))

(cl-defgeneric romacs-agent-board-source-new (source cwd)
  "Start a session where SOURCE's sessions run, in directory CWD offered.")

(cl-defgeneric romacs-agent-board-source-machine (_source)
  "The name of the machine SOURCE's sessions run on, nil for this one's."
  nil)

(cl-defmethod romacs-agent-board-source-new ((_source romacs-agent-log-local-source) cwd)
  (apply #'funcall-interactively #'romacs-agent-start
         (romacs-agent--start-arguments (if cwd (file-name-as-directory cwd) (romacs-agent--project-default)))))

(defun romacs-agent-board-filter ()
  "Show only threads whose title, project, provider, or model match every word.
A parent:ID term matches threads directly delegated by session ID."
  (interactive nil romacs-agent-board-mode)
  (let ((board (current-buffer)) (before romacs-agent-board--words))
    (cl-flet ((filter (text)
                (with-current-buffer board
                  (setq romacs-agent-board--words (split-string text nil t))
                  (romacs-agent-board--redraw))))
      (condition-case nil
          (filter (minibuffer-with-setup-hook
                      (lambda ()
                        (add-hook 'after-change-functions
                                  (lambda (&rest _) (when (buffer-live-p board) (filter (minibuffer-contents-no-properties))))
                                  nil t))
                    (read-from-minibuffer "Filter: " (string-join before " "))))
        (quit (filter (string-join before " ")))))))

(defun romacs-agent-board-toggle-settled ()
  "Switch between the active todo inbox and the Settled view."
  (interactive nil romacs-agent-board-mode)
  (setq romacs-agent-board--settled (not romacs-agent-board--settled))
  (when romacs-agent-board--settled (romacs-agent-history-list))
  (romacs-agent-board--redraw t)
  (goto-char (point-min))
  (unless (romacs-list-row) (romacs-list-next 1))
  (dolist (win (romacs-list-windows (current-buffer)))
    (set-window-start win (point-min) t))
  (romacs-list-highlight))

(defun romacs-agent-board-history ()
  "Show every transcript in Settled, or toggle back to the newest slice."
  (interactive nil romacs-agent-board-mode)
  (if romacs-agent-board--settled
      (setq romacs-agent-board--all-history (not romacs-agent-board--all-history))
    (setq romacs-agent-board--settled t romacs-agent-board--all-history t))
  (romacs-agent-history-list)
  (romacs-agent-board--redraw t))

(defun romacs-agent-board--revert (&rest _)
  "Draw the board again, resetting its window; list transcripts when Settled."
  (setq romacs-agent-board--window-size nil)
  (when romacs-agent-board--settled (romacs-agent-history-list))
  (romacs-agent-board--redraw t))

(defun romacs-agent-board-close ()
  "Close the agent board drawer or window."
  (interactive nil romacs-agent-board-mode)
  (if (romacs-popup-drawer-p romacs-agent-board--name)
      (romacs-popup-dismiss romacs-agent-board--name)
    (quit-window)))

(defvar-keymap romacs-agent-board-mode-map
  :doc "Keys of the agent board, besides `special-mode''s."
  :parent romacs-list-mode-map
  "RET" #'romacs-agent-board-open "c" #'romacs-agent-board-new
  "a" #'romacs-agent-board-approve "A" #'romacs-agent-board-adopt
  "i" #'romacs-agent-board-interrupt "k" #'romacs-agent-board-stop
  "r" #'romacs-agent-board-resume "h" #'romacs-agent-board-history
  "s" #'romacs-agent-board-settle "S" #'romacs-agent-board-settle-finished
  "u" #'romacs-agent-board-undo-settle "/" #'romacs-agent-board-filter
  "M-RET" #'romacs-agent-board-toggle-settled
  "<escape>" #'romacs-agent-board-close "C-g" #'romacs-agent-board-close
  "C-x C-a a" #'romacs-agent-board-close
  "<down-mouse-1>" #'ignore "<mouse-1>" #'romacs-agent-board-mouse-open
  "<wheel-up>" #'romacs-agent-board-scroll-down "<mouse-4>" #'romacs-agent-board-scroll-down
  "<wheel-down>" #'romacs-agent-board-scroll-up "<mouse-5>" #'romacs-agent-board-scroll-up)

(keymap-popup-annotate romacs-agent-board-mode-map
  :description "Agents" :exit-key "C-g"
  :group "Sessions" romacs-agent-board-open "Open" romacs-agent-board-new "New session"
  romacs-agent-board-resume "Resume" romacs-agent-board-history "History"
  :group "Running" romacs-agent-board-approve "Approve" romacs-agent-board-adopt "Adopt"
  romacs-agent-board-interrupt "Interrupt" romacs-agent-board-stop "Stop"
  :group "Settle" romacs-agent-board-settle "Settle session"
  romacs-agent-board-settle-finished "Settle finished" romacs-agent-board-undo-settle "Undo settle"
  :group "Board" romacs-agent-board-filter "Filter" romacs-agent-board-toggle-settled "Show active or settled")
(with-eval-after-load 'romacs-mode-menu
  (romacs-mode-menu-register 'romacs-agent-board-mode 'romacs-agent-board-mode-map))

(define-derived-mode romacs-agent-board-mode romacs-list-mode "Agents"
  "The agent board: every unsettled thread across projects, urgent first.
\\{romacs-agent-board-mode-map}"
  :interactive nil
  (setq-local cursor-type nil
              revert-buffer-function #'romacs-agent-board--revert
              hl-line-face 'romacs-agent-board-row
              mode-line-format '((:eval (romacs-agent-board--footer)))
              romacs-list-multiline t
              romacs-list-selection-bar (propertize "▎" 'face 'romacs-agent-board-bar)
              romacs-list-redraw-function #'romacs-agent-board--redraw
              romacs-list-line-function #'romacs-agent-board--line
              romacs-list-rule-face 'romacs-agent-rule
              romacs-list-empty-function #'romacs-agent-board--empty
              romacs-list-empty-mark 'romacs-agent-board-mark
              romacs-list-banner t
              romacs-list-live-function #'romacs-agent-board--live-p
              romacs-list-fresh-function #'romacs-agent-board--fresh)
  (add-hook 'post-command-hook #'romacs-agent-board--maybe-grow nil t)
  (add-hook 'window-scroll-functions #'romacs-agent-board--maybe-grow nil t))

(defun romacs-agent-board--buffer ()
  "Return the board buffer, creating and initializing it if needed."
  (or (get-buffer romacs-agent-board--name)
      (with-current-buffer (get-buffer-create romacs-agent-board--name)
        (romacs-agent-board-mode)
        (current-buffer))))

(defun romacs-agent-board--use-drawer-p ()
  "Whether `romacs-agents' should default to the floating glass side drawer."
  (and (eq romacs-agent-board-display 'drawer)
       (display-graphic-p)
       (not noninteractive)))

(defun romacs-agent-board--show ()
  "Show or refresh the agent board without toggling an open drawer closed."
  (romacs-agent-know-sessions)
  (let* ((buffer (romacs-agent-board--buffer))
         (drawer (romacs-agent-board--use-drawer-p))
         (action (if drawer
                     `((romacs-popup-drawer-display-buffer)
                       (side . ,romacs-agent-board-drawer-side)
                       (window-width . ,romacs-agent-board-drawer-width)
                       (footer . t))
                   '(display-buffer-same-window)))
         (window (display-buffer buffer action)))
    (with-current-buffer buffer
      (setq romacs-agent-board--window-size nil)
      (when romacs-agent-board--settled (romacs-agent-history-list))
      (romacs-agent-board--render buffer))
    (when window
      (set-window-start window (with-current-buffer buffer (point-min)) t)
      (unless (frame-parameter (window-frame window) 'no-accept-focus)
        (unless (eq (window-frame window) (selected-frame)) (select-frame-set-input-focus (window-frame window)))
        (select-window window)))))

(defun romacs-agent-board-open-threads (session)
  "Show the agent board filtered to threads delegated by SESSION."
  (with-current-buffer (romacs-agent-board--buffer)
    (setq romacs-agent-board--words (list (concat "parent:" (romacs-agent-id session)))
          romacs-agent-board--settled nil))
  (romacs-agent-board--show))

;;;###autoload
(defun romacs-agents ()
  "Show the agent board: all unsettled sessions across projects as a todo list.
On graphic displays, opens as a floating glass side drawer by default
\(`romacs-agent-board-display'); calling it while the drawer is open
closes it.  A `display-buffer-alist' entry for `*romacs-agents*' overrides
the placement.  Its keys act on the selected thread.
\\{romacs-agent-board-mode-map}"
  (interactive)
  (if (romacs-popup-drawer-p romacs-agent-board--name)
      (romacs-popup-dismiss romacs-agent-board--name)
    (romacs-agent-board--show)))

(provide 'romacs-agent-board)
;;; romacs-agent-board.el ends here

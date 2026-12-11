;;; romacs-list.el --- Lists of rows, a line each  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; A list: rows drawn as lines in a buffer of `romacs-list-mode' (or a mode
;; derived from it), under a banner (the working thread, romacs-working.el)
;; and over a line of
;; key hints.  What a row is belongs to the mode: a plist with at least
;; :id, which names it across redraws, and :kind.  The list owns drawing,
;; point kept on its row across redraws in every window showing it, row
;; motion past rules, columns fitted to the width, cells asked again every
;; second while their row is live, drill-down into a level, and the banner.
;;
;; A mode derived from `romacs-list-mode' sets, buffer-locally:
;;
;;   `romacs-list-redraw-function'  draws the buffer anew, with
;;                                  `romacs-list-render' of its rows
;;   `romacs-list-line-function'    a row as a line WIDTH wide; columns
;;                                  through `romacs-list-cells'
;;   `romacs-list-group-kind'       the :kind of a group's row: a rule
;;                                  before each group but the first
;;   `romacs-list-empty-function'   the text shown with no rows
;;   `romacs-list-empty-mark'       an animation ID: a Romacs mark before it
;;   `romacs-list-hint-function'    the last line, WIDTH wide
;;   `romacs-list-banner'           whether it has a banner
;;   `romacs-list-live-function'    whether ROWS have something live: the
;;                                  banner moves only then
;;   `romacs-list-fresh-function'   a live row as it is now, for its cells
;;   `romacs-list-level-variable'   where its level is kept (drill-down)
;;
;; It draws once per batch: a mode calls its redraw after a batch of
;; changes, never per row.
;;
;; loadup.el loads it before tabulated-list.el, whose mode derives from
;; it, while this directory is not yet on `load-path': what it uses from
;; here loads later, truncation as a list's mode starts, the banner and
;; hl-line as they are first used.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-ui)

(declare-function romacs-truncate "romacs-truncate" (string width &optional padding))
(declare-function romacs-working-still "romacs-working" (cols work &optional running-face))
(declare-function romacs-working-show "romacs-working" (id buffer start cols &optional work running-face))
(declare-function romacs-working-stop "romacs-working" (id))
(declare-function romacs-ui-mark-insert "romacs-ui-motion" (id &rest args))
(declare-function hl-line-highlight "hl-line" ())
(defvar hl-line-overlay)
(defvar hl-line-face)
(defvar hl-line-sticky-flag)
(defvar hl-line-overlay-buffer)

(defgroup romacs-list nil
  "Lists of rows, a line each."
  :group 'romacs)

(defface romacs-list-row '((t :inherit (romacs-ui-row-active hl-line) :extend t))
  "A list's row at point: the kit's focused row band (falling back on
`hl-line'), its background alone, so each column keeps its own face.")

(defface romacs-list-row-marked-active '((t :inherit (romacs-ui-row-marked-active romacs-list-row) :extend t))
  "A marked row that is also the focused window's row at point: preserves
the marked wash tint while lifting cleanly above unfocused marked rows.")

(defface romacs-list-row-inactive '((t :inherit (romacs-ui-row-inactive romacs-list-row)))
  "A list's row at point in an unfocused window, each window its own
row: the kit's calmer band (`romacs-ui-row-inactive'), so a pane out of
focus does not shout; the focused row's until the theme derives it.")

(defface romacs-list-rule '((t :inherit romacs-ui-rule))
  "The rule before a list's group.")

;;; What a mode sets

(defvar-local romacs-list-redraw-function #'ignore
  "Draw the current buffer's list anew: compute its rows and call
`romacs-list-render'.  Called with no argument; with one non-nil, the
data under the rows changed.")

(defvar-local romacs-list-line-function (lambda (row _width) (format "%S" (plist-get row :id)))
  "A row as a line: called with the row and the width in columns.")

(defvar-local romacs-list-group-kind nil
  "The :kind of a group's row: a rule goes before each such row but the
first.  Nil: no groups.")

(defvar-local romacs-list-rule-face 'romacs-list-rule "The face of the rule before a group.")

(defvar-local romacs-list-empty-function (lambda () "")
  "The text shown when there is no row; lines after its first are
indented to it.")

(defvar-local romacs-list-empty-mark nil
  "An animation ID, or nil: with one, the text shown when there is no row
follows a compact Romacs mark animated under that ID.")

(defvar-local romacs-list-hint-function nil
  "The list's last line, a function of its width giving it, or nil for none.")

(defvar-local romacs-list-multiline nil
  "Non-nil when rows may span multiple lines.
Uses a whole-row selection overlay instead of single-line `hl-line-mode'.")

(defvar-local romacs-list-selection-bar nil
  "Optional 1-cell display string shown in a list-owned left gutter on
selected rows.")

(defvar-local romacs-list-banner nil
  "Whether the list's first line is a banner: the chat's working thread
\(romacs-working.el), moving while the list has something live.")

(defvar-local romacs-list-live-function #'ignore
  "Whether the list's rows, its argument, have something live: its banner
moves only while they do.")

(defvar-local romacs-list-fresh-function #'identity
  "A row as it is now, from the row drawn: what its live cells are asked
again of, once a second.")

(defvar-local romacs-list-level-variable 'romacs-list-level
  "The buffer-local variable holding the list's level, what
`romacs-list-enter' goes into: nil, the top.")

(defvar-local romacs-list-level nil "The list's level, unless its mode keeps it elsewhere.")

;;; Rows in the buffer

(defun romacs-list--row-at (position)
  "The row whose line POSITION is on, as its properties there say, or nil.
A line of a source's row (romacs-list-rows.el) holds the row itself, and
what names it: the row is made a plist, its :cells the source's."
  (let ((row (get-text-property position 'romacs-list-row)))
    (if (and row (plist-member (text-properties-at position) 'romacs-list-id))
        (list :id (get-text-property position 'romacs-list-id) :kind 'row :cells row)
      row)))

(defun romacs-list-row ()
  "The row on point's line, or nil: anywhere on it, its newline too, as a
mark put over its first columns (`tabulated-list-put-tag') carries none."
  (let ((start (pos-bol)))
    (or (romacs-list--row-at start)
        (let* ((end (min (point-max) (1+ (pos-eol))))
               (at (next-single-property-change start 'romacs-list-row nil end)))
          (and (< at end) (romacs-list--row-at at))))))

(defun romacs-list--find (id)
  "Where the line of the row named ID starts, or nil."
  (when id
    (or (text-property-any (point-min) (point-max) 'romacs-list-id id)
        (save-excursion
          (goto-char (point-min))
          (when-let* ((at (if (get-text-property (point) 'romacs-list-id)
                              (text-property-search-forward 'romacs-list-id id #'equal)
                            (text-property-search-forward 'romacs-list-row id
                                                          (lambda (id row) (equal id (plist-get row :id)))))))
            (goto-char (prop-match-beginning at))
            (pos-bol))))))

(defun romacs-list-goto (id)
  "Move to the row named ID, when it shows; return where it starts."
  (when-let* ((at (romacs-list--find id))) (goto-char at)))

(defun romacs-list-row-bounds (&optional position)
  "Return (START . END) covering all lines of the row at POSITION, or nil."
  (save-excursion
    (when position (goto-char position))
    (when-let* ((row (romacs-list-row)))
      (let* ((bol (pos-bol))
             (at (if (eq (romacs-list--row-at bol) row) bol
                   (next-single-property-change bol 'romacs-list-row nil (min (point-max) (1+ (pos-eol))))))
             (start (if (eq (get-text-property at 'romacs-list-row) row)
                        (or (previous-single-property-change (1+ at) 'romacs-list-row) (point-min))
                      bol))
             (end (or (next-single-property-change at 'romacs-list-row) (point-max))))
        (goto-char start)
        (setq start (pos-bol))
        (goto-char (max start (1- end)))
        (cons start (min (point-max) (1+ (pos-eol))))))))

(defun romacs-list-shown-rows ()
  "The rows the list shows, in order: each row once."
  (let ((rows nil) (prev nil))
    (save-excursion
      (goto-char (point-min))
      (while (not (eobp))
        (when-let* ((row (romacs-list-row)))
          (unless (eq row prev)
            (push row rows)
            (setq prev row)))
        (forward-line 1)))
    (nreverse rows)))

(defun romacs-list--spot (position)
  "What a redraw keeps of POSITION: the id of its line's row and the line."
  (save-excursion
    (goto-char position)
    (cons (plist-get (romacs-list-row) :id) (line-number-at-pos))))

(defun romacs-list--back (spot &optional snap-row)
  "Where SPOT (`romacs-list--spot') is in the list drawn anew: its row,
else the start of its line.  When SNAP-ROW is non-nil in a multi-line
list, snap to the start of a row."
  (or (romacs-list--find (car spot))
      (save-excursion
        (goto-char (point-min))
        (forward-line (1- (cdr spot)))
        (if (not (and snap-row romacs-list-multiline))
            (point)
          (if-let* ((bounds (romacs-list-row-bounds)))
              (car bounds)
            (romacs-list-next 1)
            (unless (romacs-list-row) (romacs-list-previous 1))
            (point))))))

;;; Columns

(defun romacs-list-cell (text width)
  "TEXT in exactly WIDTH columns: padded when it fits, a mark of several
code points kept whole, else cut."
  (let* ((text (or text ""))
         (cut (if (<= (string-width text) width) text (romacs-truncate text width))))
    ;; Cut by its characters' widths, a composed mark can still run over.
    (while (> (string-width cut) width) (setq cut (substring cut 0 -1)))
    (concat cut (make-string (- width (string-width cut)) ?\s))))

(defun romacs-list--widths (columns width head)
  "COLUMNS' widths in a row WIDTH wide after HEAD columns: `fill' takes
what the others and the gaps between them leave."
  (let* ((fixed (mapcar (lambda (column)
                          (let ((w (cdr column))) (cond ((eq w 'fill) nil) ((functionp w) (funcall w)) (t w))))
                        columns))
         (rest (- width head (apply #'+ (delq nil (copy-sequence fixed))) (1- (length fixed)))))
    (mapcar (lambda (w) (or w (max 8 rest))) fixed)))

(defun romacs-list--cell-of (function width row live)
  "FUNCTION's cell for ROW, WIDTH wide; LIVE, a cell to ask again."
  (let ((cell (romacs-list-cell (funcall function row) width)))
    (if (and live (symbolp function) (get function 'romacs-list-live))
        (propertize cell 'romacs-list-live (list function width))
      cell)))

(defun romacs-list-cells (columns row width &optional head live)
  "ROW in a line WIDTH wide: HEAD, then COLUMNS, each (FUNCTION . WIDTH).
FUNCTION, called with ROW, gives its cell's text or nil.  WIDTH is a
number, `fill' for the column taking what the others leave, or a
function giving the number.  While LIVE, a cell whose FUNCTION has a
non-nil `romacs-list-live' property is asked again every second.  A line
too narrow for every column loses the last ones, and keeps still: a cut
cell could not keep its width."
  (let* ((head (or head ""))
         (widths (romacs-list--widths columns width (string-width head))))
    (cl-flet ((line (live)
                (concat head (mapconcat #'identity
                                        (cl-mapcar (lambda (column width) (romacs-list--cell-of (car column) width row live))
                                                   columns widths)
                                        " "))))
      (let ((line (line live)))
        (if (<= (string-width line) width) line (romacs-truncate (line nil) width))))))

;;; Rows printed natively

(defun romacs-list-insert-rows (rows columns properties fallback &optional start count ellipsis before)
  "Insert COUNT of ROWS from START at point as `romacs-insert-rows' does,
with COLUMNS, PROPERTIES, ELLIPSIS and BEFORE as it takes them.  A row it
stops on is FALLBACK's: called with the row, it inserts it.  The row
after is tried natively again, alone: a row that takes Lisp takes it
alone, and a buffer whose changes are seen in pieces costs a row's
native try a row, never all the rows' again."
  (let* ((at (or start 0))
         (end (if count (+ at count) (length rows)))
         (probe nil))
    (while (< at end)
      (let ((n (romacs-insert-rows rows columns properties at (if probe 1 (- end at)) ellipsis before)))
        (setq at (+ at n)
              probe (= n 0))
        (when (and probe (< at end))
          (funcall fallback (elt rows at))
          (setq at (1+ at)))))))

;;; The filter

(defun romacs-list-filter-lighter (filter)
  "How a list shows FILTER, its active filter, in `mode-line-process'."
  (and filter (list " /" (string-replace "%" "%%" filter))))

(defun romacs-list-read-filter (initial show)
  "Read a list's filter in the minibuffer from INITIAL, calling SHOW with
its text as it is typed and once read.  Quitting shows INITIAL again."
  (let ((done nil))
    (unwind-protect
        (progn (funcall show (minibuffer-with-setup-hook
                                 (lambda ()
                                   (add-hook 'post-command-hook
                                             (lambda ()
                                               (with-demoted-errors "Filter: %S"
                                                 (funcall show (minibuffer-contents-no-properties))))
                                             nil t))
                               (read-from-minibuffer "Filter: " initial)))
               (setq done t))
      (unless done (funcall show initial)))))

;;; The banner

(defun romacs-list--banner-id ()
  "The id the buffer's banner shows by."
  (cons 'romacs-list (current-buffer)))

(defun romacs-list--banner-work (rows)
  "The banner's work for ROWS: running while they have something live."
  (if (funcall romacs-list-live-function rows) 'running 'idle))

(defun romacs-list--banner (rows width)
  "WIDTH columns of the banner at rest, for ROWS: while they have nothing
live, a crisp rule in the list's rule face, like those between groups;
else the working thread."
  (require 'romacs-working)
  (let ((work (romacs-list--banner-work rows)))
    (if (eq work 'idle) (romacs-ui-rule :width width :face romacs-list-rule-face)
      (romacs-working-still width work))))

;;; Drawing

(defvar-local romacs-list--width nil "The width the list was last drawn at.")
(defvar-local romacs-list--ticker nil "The timer asking the list's live cells again.")
(defvar-local romacs-list--selection-ov nil "Whole-row selection overlay for multi-line lists.")
(defvar-local romacs-list--bar-ovs nil "Left-edge bar overlays for multi-line lists.")
(defvar-local romacs-list--inactive-ovs nil
  "The row at point of each unfocused window showing the list, shown in
that window alone: ((WINDOW . OVERLAY) ...).")

(defun romacs-list--level ()
  "The list's level."
  (symbol-value romacs-list-level-variable))

(defun romacs-list--with-gutter (text)
  "Prepend a 1-cell gutter space to every line of TEXT."
  (concat " " (string-replace "\n" "\n " text)))

(defun romacs-list--insert-empty ()
  "Insert the text shown when there is no row, after a blank line and the
list's mark when it has one (`romacs-list-empty-mark'); its lines after
the first start where the first's text does."
  (when romacs-list-empty-mark
    (require 'romacs-ui-motion)
    (insert "\n ")
    (romacs-ui-mark-insert romacs-list-empty-mark :cols 2 :rows 1)
    (insert " "))
  (let ((indent (concat "\n" (make-string (current-column) ?\s))))
    (insert (string-replace "\n" indent (funcall romacs-list-empty-function)) "\n")))

(defun romacs-list--insert-rows (rows width)
  "Insert ROWS as lines WIDTH wide (including any selection-bar gutter),
a rule before each group but the first."
  (let ((first t)
        (content-w (max 1 (- width (if romacs-list-selection-bar 1 0)))))
    (dolist (row rows)
      (when (and romacs-list-group-kind (eq (plist-get row :kind) romacs-list-group-kind) (not first))
        (insert (romacs-ui-rule :width width :face romacs-list-rule-face) "\n"))
      (setq first nil)
      (let* ((raw (funcall romacs-list-line-function row content-w))
             (text (if romacs-list-selection-bar (romacs-list--with-gutter raw) raw)))
        (insert (propertize text 'romacs-list-row row) "\n")))))

(defun romacs-list--stop-banner ()
  "Show the list's banner no more: there is none unless one was shown."
  (when (featurep 'romacs-working) (romacs-working-stop (romacs-list--banner-id))))

(defun romacs-list-draw (rows width)
  "Draw ROWS, WIDTH columns wide, in the current buffer: the row point was
on stays under point, else its line.  Shown anew, point is on the first
row, in a level past its heading."
  (let ((id (plist-get (romacs-list-row) :id))
        (line (line-number-at-pos))
        (inhibit-read-only t))
    (setq romacs-list--width width)
    (erase-buffer)
    (when romacs-list-banner (insert (romacs-list--banner rows width) "\n"))
    (if rows
        (romacs-list--insert-rows rows width)
      (romacs-list--insert-empty))
    (when romacs-list-hint-function (insert (funcall romacs-list-hint-function width)))
    (if romacs-list-banner
        (romacs-working-show (romacs-list--banner-id) (current-buffer) (point-min) width
                             (romacs-list--banner-work rows))
      (romacs-list--stop-banner))
    (goto-char (point-min))
    (cond ((romacs-list-goto id))
          ((null id) (unless (romacs-list-row) (romacs-list-next 1))
           (when (and (romacs-list--level) (cadr rows)) (romacs-list-next 1)))
          (t (forward-line (max 1 (1- line)))
             (if-let* ((bounds (romacs-list-row-bounds)))
                 (goto-char (car bounds))
               (romacs-list-next 1)
               (unless (romacs-list-row) (romacs-list-previous 1)))))))

(defun romacs-list-windows (buffer)
  "The windows showing BUFFER on a visible frame: a hidden layer's kept
frame shows nothing."
  (seq-filter (lambda (window) (frame-visible-p (window-frame window)))
              (get-buffer-window-list buffer nil t)))

(defun romacs-list-columns (buffer)
  "The columns BUFFER's list has: its narrowest window's, else the
selected frame's.  Multi-line lists reserve only the truncation column;
single-line lists keep emoji slack."
  (let* ((windows (romacs-list-windows buffer))
         (raw (if windows (apply #'min (mapcar #'window-body-width windows)) (frame-width)))
         (multi (buffer-local-value 'romacs-list-multiline buffer)))
    (max 1 (- raw (if multi 1 3)))))

(defun romacs-list--clear-selection ()
  "Remove whole-row selection and left-bar overlays in the current buffer."
  (when (overlayp romacs-list--selection-ov) (delete-overlay romacs-list--selection-ov))
  (mapc #'delete-overlay romacs-list--bar-ovs)
  (setq romacs-list--selection-ov nil romacs-list--bar-ovs nil))

(defun romacs-list--sync-bars (start end)
  "Place left-edge bar overlays on each line in START..END when configured."
  (mapc #'delete-overlay romacs-list--bar-ovs)
  (setq romacs-list--bar-ovs nil)
  (when romacs-list-selection-bar
    (save-excursion
      (goto-char start)
      (while (< (point) end)
        (let ((bol (pos-bol)) (eol (pos-eol)))
          (when (< bol eol)
            (let ((ov (make-overlay bol (1+ bol) nil t nil)))
              (overlay-put ov 'display romacs-list-selection-bar)
              (overlay-put ov 'priority 10)
              (push ov romacs-list--bar-ovs))))
        (forward-line 1)))))

(defun romacs-list--sync-selection ()
  "Update the multi-line row selection overlay at point."
  (if-let* ((bounds (romacs-list-row-bounds)))
      (progn
        (if (overlayp romacs-list--selection-ov)
            (move-overlay romacs-list--selection-ov (car bounds) (cdr bounds))
          (setq romacs-list--selection-ov (make-overlay (car bounds) (cdr bounds) nil t nil)))
        (overlay-put romacs-list--selection-ov 'face hl-line-face)
        (overlay-put romacs-list--selection-ov 'window (selected-window))
        (overlay-put romacs-list--selection-ov 'priority -50)
        (romacs-list--sync-bars (car bounds) (cdr bounds)))
    (romacs-list--clear-selection))
  (force-mode-line-update))

(defun romacs-list--window-row (window)
  "Where the row at WINDOW's point is, (START . END): its line, or its
lines in a multi-line list."
  (save-excursion
    (goto-char (window-point window))
    (or (and romacs-list-multiline (romacs-list-row-bounds))
        (cons (pos-bol) (min (point-max) (1+ (pos-eol)))))))

(defun romacs-list--inactive-overlay (window)
  "The overlay of the row at point of WINDOW, unfocused, moved onto it."
  (let ((overlay (or (cdr (assq window romacs-list--inactive-ovs)) (make-overlay 1 1)))
        (row (romacs-list--window-row window)))
    (move-overlay overlay (car row) (cdr row) (current-buffer))
    (overlay-put overlay 'window window)
    (overlay-put overlay 'priority -50)
    (overlay-put overlay 'face (if (eq hl-line-face 'romacs-list-row) 'romacs-list-row-inactive hl-line-face))
    overlay))

(defun romacs-list--highlights-p ()
  "Whether the list highlights its rows at point: a list that turns
`hl-line-mode' off draws its own (as mail's do), and gets none of ours."
  (or (bound-and-true-p hl-line-mode) romacs-list-multiline))

(defun romacs-list--other-windows ()
  "The windows showing the list but the selected one."
  (delq (selected-window) (get-buffer-window-list (current-buffer) nil t)))

(defun romacs-list--unfocus (windows)
  "Show the row at point of each of WINDOWS in `romacs-list-row-inactive',
each in its own window, and of no other window; of none, when the list
does not highlight (`romacs-list--highlights-p')."
  (let* ((windows (and (romacs-list--highlights-p) windows))
         (kept (mapcar (lambda (window) (cons window (romacs-list--inactive-overlay window))) windows)))
    (dolist (pair romacs-list--inactive-ovs)
      (unless (memq (car pair) windows) (delete-overlay (cdr pair))))
    (setq romacs-list--inactive-ovs kept)))

(defun romacs-list--sync-cursor-face ()
  "Use `romacs-list-row-marked-active' on the focused cursor overlay when
point is on a row marked with a `romacs-list-marked' overlay, else
`romacs-list-row'."
  (when (and (eq hl-line-face 'romacs-list-row)
             (overlayp (bound-and-true-p hl-line-overlay)))
    (let ((marked (seq-some (lambda (ov) (overlay-get ov 'romacs-list-marked))
                            (overlays-at (pos-bol)))))
      (overlay-put hl-line-overlay 'face
                   (if marked 'romacs-list-row-marked-active 'romacs-list-row)))))

(defun romacs-list--focus (&rest _)
  "Show the row at point of the selected window in `hl-line-face', in it
alone, highlighted anew when it shows the list, as no command may have
moved it there, and the row at point of each other window showing the
list in `romacs-list-row-inactive' (`romacs-list--unfocus').  A window
change function, which runs in the list's buffer."
  (dolist (overlay (list (bound-and-true-p hl-line-overlay) romacs-list--selection-ov))
    (when (overlayp overlay) (overlay-put overlay 'window (selected-window))))
  (when (eq (window-buffer (selected-window)) (current-buffer))
    (cond (romacs-list-multiline (romacs-list--sync-selection))
          ((bound-and-true-p hl-line-mode)
           (hl-line-highlight)
           (romacs-list--sync-cursor-face))))
  (romacs-list--unfocus (romacs-list--other-windows)))

(defun romacs-list--scrolled (window _start)
  "Move the row at point of WINDOW, unfocused, with its point: scrolling
another window (`scroll-other-window') moves it, and changes neither the
selection nor a window's buffer.  A `window-scroll-functions' hook,
which runs in WINDOW's buffer."
  (unless (eq window (selected-window))
    (with-current-buffer (window-buffer window)
      (romacs-list--unfocus (romacs-list--other-windows)))))

(defvar romacs-list-highlight-hook nil
  "Run by `romacs-list-highlight', after each draw: a list that marks its
row at point itself marks it again here, as a draw replaced its text.")

(defun romacs-list-highlight ()
  "Highlight the row at point now: hl-line moves it after a command, and a
draw that no command made is followed by none.  Not from a buffer the
selected window does not show, as the highlight follows that window: it
would take the highlight from it (`romacs-list--focus'), but for a
multi-line list's own, as its first window shows it.  The rows at point
of the other windows showing the list are highlighted too.  Then run
`romacs-list-highlight-hook'."
  (when (and romacs-list-multiline (not (eq (window-buffer) (current-buffer))))
    (romacs-list--sync-selection))
  (romacs-list--focus)
  (run-hooks 'romacs-list-highlight-hook))

(defun romacs-list-render (buffer rows &optional width)
  "Draw ROWS in BUFFER's list, WIDTH columns wide, by default as wide as
its windows: each window showing it keeps the row at its point and at
its start, or once drawn first, the row the draw put point on."
  (with-current-buffer buffer
    (let* ((windows (romacs-list-windows buffer))
           (spots (mapcar (lambda (window)
                            (list window (romacs-list--spot (window-point window))
                                  (romacs-list--spot (window-start window))))
                          windows))
           (drawn romacs-list--width))
      (romacs-list-draw rows (or width (romacs-list-columns buffer)))
      (pcase-dolist (`(,window ,at ,start) spots)
        (if (not drawn)
            ;; Drawn first: where the draw put point, starting at the top.
            (progn
              (set-window-point window (point))
              (set-window-start window (point-min) t))
          (set-window-point window (romacs-list--back at t))
          (set-window-start window (save-excursion (goto-char (romacs-list--back start)) (line-beginning-position))
                            t)))
      ;; A multi-line list's bar goes on the row at point of the first
      ;; window showing it, when the selected window does not.
      (when (and romacs-list-multiline windows (not (memq (selected-window) windows)))
        (goto-char (window-point (car windows))))
      (romacs-list-highlight)
      (when (and windows (not romacs-list--ticker)
                 (text-property-not-all (point-min) (point-max) 'romacs-list-live nil))
        (setq romacs-list--ticker (run-at-time 1 1 #'romacs-list--tick buffer))))))

;;; Cells at work, once a second

(defun romacs-list--tick (buffer)
  "Ask again each live cell of BUFFER's list (`romacs-list-cells'), the
same width, of its row as it is now (`romacs-list-fresh-function'),
while the list shows one; else stop."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (let ((live nil) (now (make-hash-table :test #'eq)))
        (when (romacs-list-windows buffer)
          (save-excursion
            (let ((inhibit-read-only t) (at (point-min)))
              (while (setq at (text-property-not-all at (point-max) 'romacs-list-live nil))
                (let* ((end (next-single-property-change at 'romacs-list-live nil (point-max)))
                       (spec (get-text-property at 'romacs-list-live))
                       (row (get-text-property at 'romacs-list-row))
                       (fresh (with-memoization (gethash row now) (funcall romacs-list-fresh-function row)))
                       (cell (romacs-list-cell (funcall (car spec) fresh) (cadr spec))))
                  (setq live t)
                  (unless (equal (buffer-substring-no-properties at end) (substring-no-properties cell))
                    (goto-char at)
                    (delete-region at end)
                    (insert (propertize cell 'romacs-list-live spec 'romacs-list-row row)))
                  (setq at (+ at (length cell))))))))
        (unless live (romacs-list--stop-ticker))))))

(defun romacs-list--stop-ticker ()
  "Stop asking the list's live cells again."
  (when romacs-list--ticker
    (cancel-timer romacs-list--ticker)
    (setq romacs-list--ticker nil)))

(defun romacs-list--stop ()
  "Stop the list's clock and banner: its buffer goes, or leaves the mode."
  (romacs-list--stop-ticker)
  (romacs-list--stop-banner)
  (romacs-list--clear-selection)
  (mapc (lambda (pair) (delete-overlay (cdr pair))) romacs-list--inactive-ovs)
  (setq romacs-list--inactive-ovs nil))

;;; Windows

(defun romacs-list--in (window)
  "WINDOW's buffer when it is a list, else nil: a window that shows
another buffer now runs the list's window hooks too."
  (let ((buffer (window-buffer window)))
    (and (provided-mode-derived-p (buffer-local-value 'major-mode buffer) 'romacs-list-mode) buffer)))

(defun romacs-list--shown-in (window)
  "Draw the list anew as WINDOW shows it: it was not followed hidden."
  (when-let* ((buffer (romacs-list--in window))
              ;; The buffer it showed runs the hook too.
              ((eq buffer (current-buffer))))
    (funcall romacs-list-redraw-function)))

(defun romacs-list--resized (window)
  "Draw the list again when WINDOW, showing it, changed its width."
  (when-let* ((buffer (romacs-list--in window)))
    (unless (eql (romacs-list-columns buffer) (buffer-local-value 'romacs-list--width buffer))
      (with-current-buffer buffer (funcall romacs-list-redraw-function)))))

;;; Commands

(defun romacs-list--step (step)
  "Move one row forward (STEP > 0) or backward (STEP < 0), skipping non-rows."
  (let ((start (point)) (current (romacs-list-row)))
    (forward-line step)
    (while (and (or (not (romacs-list-row)) (and current (eq (romacs-list-row) current)))
                (not (if (> step 0) (eobp) (bobp))))
      (forward-line step))
    (if-let* ((bounds (romacs-list-row-bounds)))
        (goto-char (car bounds))
      (goto-char start))))

(defun romacs-list-next (&optional n)
  "Move to the Nth next row (previous, N negative)."
  (interactive "p" romacs-list-mode)
  (let ((step (if (< (or n 1) 0) -1 1)))
    (dotimes (_ (abs (or n 1)))
      (romacs-list--step step))))

(defun romacs-list-previous (&optional n)
  "Move to the Nth previous row."
  (interactive "p" romacs-list-mode)
  (romacs-list-next (- (or n 1))))

(defun romacs-list-enter (level)
  "Show LEVEL of the list, nil its top; point on its first row, or back
up, on the row of the level it came from."
  (let ((from (romacs-list--level)))
    (set romacs-list-level-variable level)
    (funcall romacs-list-redraw-function)
    (goto-char (point-min))
    (if level (unless (romacs-list-row) (romacs-list-next 1)) (romacs-list-goto from))))

(defun romacs-list-up ()
  "Show the list's top level again."
  (interactive nil romacs-list-mode)
  (unless (romacs-list--level) (user-error "At the top already"))
  (romacs-list-enter nil))

(defun romacs-list--revert (&rest _)
  "Draw the list again, its data read anew: its `revert-buffer-function'."
  (funcall romacs-list-redraw-function t))

(defun romacs-list--highlight ()
  "Highlight the row at point, in the face the mode chose.  A list made
in a buffer the selected window does not show takes no highlight from
the buffer it does show."
  (if romacs-list-multiline
      (add-hook 'post-command-hook #'romacs-list--sync-selection nil t)
    (require 'hl-line)
    (if (eq (window-buffer) (current-buffer))
        (hl-line-mode 1)
      (let ((hl-line-overlay-buffer nil)) (hl-line-mode 1)))
    (add-hook 'post-command-hook #'romacs-list--sync-cursor-face 10 t)))

(defvar-keymap romacs-list-mode-map
  :doc "Keys of a list, besides `special-mode''s."
  :suppress t
  :parent special-mode-map
  "n" #'romacs-list-next
  "p" #'romacs-list-previous
  ;; Line motion moves by row: the rules between groups are no stop.
  "<remap> <next-line>" #'romacs-list-next
  "<remap> <previous-line>" #'romacs-list-previous)

(define-derived-mode romacs-list-mode special-mode "List"
  "A list of rows, a line each, under a banner.
\\{romacs-list-mode-map}"
  :interactive nil
  ;; Loaded now, its directory on `load-path': its cells cut through it.
  (require 'romacs-truncate)
  ;; The row at point is highlighted in the selected window alone; each
  ;; other window showing the list gets its own (`romacs-list--focus').
  ;; Hide the text cursor so row focus reads cleanly without slicing
  ;; through column-0 gutter marks (`romacs-cursor-shape-mode' respects nil).
  (setq-local truncate-lines t
              cursor-type nil
              revert-buffer-function #'romacs-list--revert
              hl-line-face 'romacs-list-row
              hl-line-sticky-flag nil)
  ;; After every mode's body, before the mode hooks: a derived mode's
  ;; `hl-line-face' is the overlay's, and a hook may still turn it off.
  (add-hook 'change-major-mode-after-body-hook #'romacs-list--highlight nil t)
  (add-hook 'window-buffer-change-functions #'romacs-list--shown-in nil t)
  (add-hook 'window-size-change-functions #'romacs-list--resized nil t)
  ;; The row at point calms out of focus: as the selection moves, and as
  ;; the list is shown in or taken from the selected window.
  (add-hook 'window-selection-change-functions #'romacs-list--focus nil t)
  (add-hook 'window-buffer-change-functions #'romacs-list--focus nil t)
  (add-hook 'window-scroll-functions #'romacs-list--scrolled nil t)
  (add-hook 'kill-buffer-hook #'romacs-list--stop nil t)
  (add-hook 'change-major-mode-hook #'romacs-list--stop nil t))

(provide 'romacs-list)
;;; romacs-list.el ends here

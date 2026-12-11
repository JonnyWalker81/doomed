;;; tabulated-list.el --- generic major mode for tabulated lists -*- lexical-binding: t -*-

;; Copyright (C) 2011-2026 Free Software Foundation, Inc.

;; Author: Chong Yidong <cyd@stupidchicken.com>
;; Keywords: extensions, lisp
;; Version: 1.0

;; This file is part of Romacs.

;; Romacs is free software: you can redistribute it and/or modify
;; it under the terms of the GNU General Public License as published by
;; the Free Software Foundation, either version 3 of the License, or
;; (at your option) any later version.

;; Romacs is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
;; GNU General Public License for more details.

;; You should have received a copy of the GNU General Public License
;; along with Romacs.  If not, see <https://www.gnu.org/licenses/>.

;;; Commentary:

;; This file defines Tabulated List mode, a generic major mode for
;; displaying lists of tabulated data, intended for other major modes
;; to inherit from.  It provides several utility routines, e.g. for
;; pretty-printing lines of tabulated data to fit into the appropriate
;; columns.

;; For usage information, see the documentation of `tabulated-list-mode'.

;; This package originated from Tom Tromey's Package Menu mode,
;; extended and generalized to be used by other modes.

;;; Code:

(eval-when-compile (require 'cl-lib))
;; Romacs: a tabulated list is a list (romacs-list.el), each entry's line
;; a row; ledger/divergences/LISP-TABULATED-LIST.md.
(require 'romacs-list)

(defgroup tabulated-list nil
  "Tabulated-list customization group."
  :group 'convenience
  :group 'display)

(defcustom tabulated-list-gui-sort-indicator-asc ?▼
  "Indicator for columns sorted in ascending order, for GUI frames.
See `tabulated-list-tty-sort-indicator-asc' for the indicator used on
text-mode frames."
  :group 'tabulated-list
  :type 'character
  :version "27.1")

(defcustom tabulated-list-gui-sort-indicator-desc ?▲
  "Indicator for columns sorted in descending order, for GUI frames.
See `tabulated-list-tty-sort-indicator-desc' for the indicator used on
text-mode frames."
  :group 'tabulated-list
  :type 'character
  :version "27.1")

(defcustom tabulated-list-tty-sort-indicator-asc ?v
  "Indicator for columns sorted in ascending order, for text-mode frames.
See `tabulated-list-gui-sort-indicator-asc' for the indicator used on GUI
frames."
  :group 'tabulated-list
  :type 'character
  :version "27.1")

(defcustom tabulated-list-tty-sort-indicator-desc ?^
  "Indicator for columns sorted in ascending order, for text-mode frames.
See `tabulated-list-gui-sort-indicator-asc' for the indicator used on GUI
frames."
  :group 'tabulated-list
  :type 'character
  :version "27.1")

(defface tabulated-list-fake-header
  '((t :overline t :underline t :weight bold))
  "Face used on fake header lines."
  :version "27.1")

;; Romacs: the header's faces.  Their ink is the header band's, which
;; dims with an unfocused pane; the theme derives the indicator's accent
;; and the hover's surface (romacs-ui-faces.el).
(defface tabulated-list-header '((t :weight semibold))
  "Face of a column's label in the header line.")

(defface tabulated-list-header-sort '((t :inherit tabulated-list-header :weight bold))
  "Face of the label of the column the entries are sorted by.")

(defface tabulated-list-sort-indicator '((t :inherit shadow))
  "Face of the sort indicator after the sorted column's label.")

(defface tabulated-list-header-hover '((t :inherit header-line-highlight))
  "Face of a sortable column's label under the mouse.")

;; The reason `tabulated-list-format' and other variables are
;; permanent-local is to make it convenient to switch to a different
;; major mode, switch back, and have the original Tabulated List data
;; still valid.  See, for example, ebuff-menu.el.

(defvar-local tabulated-list-format nil
  "The format of the current Tabulated List mode buffer.
This should be a vector of elements (NAME WIDTH SORT . PROPS),
where:
 - NAME is a string describing the column.
   This is the label for the column in the header line.
   Different columns must have non-`equal' names.
 - WIDTH is the width to reserve for the column.
   For the final element, its numerical value is ignored.
 - SORT specifies how to sort entries by this column.
   If nil, this column cannot be used for sorting.
   If t, sort by comparing the string value printed in the column.
   Otherwise, it should be a predicate function suitable for
   `sort', accepting arguments with the same form as the elements
   of `tabulated-list-entries'.
 - PROPS is a plist of additional column properties.
   Currently supported properties are:
   - `:right-align': If non-nil, the column should be right-aligned.
   - `:pad-right': Number of additional padding spaces to the
     right of the column (defaults to 1 if omitted).
   - `:face': Face of the column's cells, under a face a cell's
     text has of its own.")
(put 'tabulated-list-format 'permanent-local t)

(defvar-local tabulated-list-use-header-line t
  "Whether the Tabulated List buffer should use a header line.")

(defvar-local tabulated-list-entries nil
  "Entries displayed in the current Tabulated List buffer.
This should be either a function, or a list.
If a list, each element has the form (ID [DESC1 ... DESCN]),
where:

 - ID is nil, or a Lisp object uniquely identifying this entry,
   which is used to keep the cursor on the \"same\" entry when
   rearranging the list.  Comparison is done with `equal'.

 - Each DESC is a column descriptor, one for each column
   specified in `tabulated-list-format'.  The descriptor DESC is
   one of:

    - A string, which is printed as-is, and must not contain any
      newlines.

    - An image descriptor (a list), which is used to insert an
      image (see Info node `(elisp) Image Descriptors').

    - A list (LABEL . PROPS), which means to use
      `insert-text-button' to insert a text button with label
      LABEL and button properties PROPS.  LABEL must not contain
      any newlines.

If `tabulated-list-entries' is a function, it is called with no
arguments and must return a list of the above form.")
(put 'tabulated-list-entries 'permanent-local t)

(defvar-local tabulated-list-groups nil
  "Groups displayed in the current Tabulated List buffer.
This should be either a function, or a list.
If a list, each element has the form (GROUP-NAME ENTRY1 ENTRY2 ...),
where:

 - GROUP-NAME is a group name as a string, which is displayed
   at the top line of each group.

 - ENTRY1, ENTRY2 and so on each have the same format as an element
   of `tabulated-list-entries'.

If `tabulated-list-groups' is a function, it is called with no
arguments and must return a list of the above form.")
(put 'tabulated-list-groups 'permanent-local t)

(defvar-local tabulated-list-padding 0
  "Number of characters preceding each Tabulated List mode entry.
By default, lines are padded with spaces, but you can use the
function `tabulated-list-put-tag' to change this.")
(put 'tabulated-list-padding 'permanent-local t)

(defvar tabulated-list-revert-hook nil
  "Hook run before reverting a Tabulated List buffer.
This is commonly used to recompute `tabulated-list-entries'.")

(defvar-local tabulated-list-printer 'tabulated-list-print-entry
  "Function for inserting a Tabulated List entry at point.
It is called with two arguments, ID and COLS.  ID is a Lisp
object identifying the entry, and COLS is a vector of column
descriptors, as documented in `tabulated-list-entries'.")

(defvar tabulated-list--near-rows)

(defvar tabulated-list--native t
  "Whether `tabulated-list-print-entry' prints natively where it can
\(`romacs-insert-rows'): nil prints every entry in Lisp, the same.")

(defvar tabulated-list--overflow t
  "Whether a column printed before the one printing may run past its
width: a right-aligned cell's spaces then align it by `display'.  A
row printed whole tells, as it goes.")

(defvar-local tabulated-list--filter nil
  "The words the entries shown match (`tabulated-list-filter'), or nil.")
(put 'tabulated-list--filter 'permanent-local t)

(defvar-local tabulated-list-sort-key nil
  "Sort key for the current Tabulated List mode buffer.
If nil, no additional sorting is performed.
Otherwise, this should be a cons cell (NAME . FLIP).
NAME is a string matching one of the column names in
`tabulated-list-format' (the corresponding SORT entry in
`tabulated-list-format' then specifies how to sort).  FLIP, if
non-nil, means to invert the resulting sort.")
(put 'tabulated-list-sort-key 'permanent-local t)

(defsubst tabulated-list-get-id (&optional pos)
  "Return the entry ID of the Tabulated List entry at POS.
The value is an ID object from `tabulated-list-entries', or nil.
POS, if omitted or nil, defaults to point."
  (get-text-property (or pos (point)) 'tabulated-list-id))

(defsubst tabulated-list-get-entry (&optional pos)
  "Return the Tabulated List entry at POS.
The value is a vector of column descriptors, or nil if there is
no entry at POS.  POS, if omitted or nil, defaults to point."
  (get-text-property (or pos (point)) 'tabulated-list-entry))

(defun tabulated-list-put-tag (tag &optional advance)
  "Put TAG in the padding area of the current line.
TAG should be a string, with length <= `tabulated-list-padding'.
If ADVANCE is non-nil, move forward by one line afterwards."
  (unless (stringp tag)
    (error "Invalid argument to `tabulated-list-put-tag'"))
  (unless (> tabulated-list-padding 0)
    (error "Unable to tag the current line"))
  (save-excursion
    (beginning-of-line)
    (when (tabulated-list-get-entry)
      (let ((beg (point))
	    (inhibit-read-only t))
	(forward-char tabulated-list-padding)
	(insert-and-inherit
	 (let ((width (string-width tag)))
	   (if (<= width tabulated-list-padding)
	       (concat tag
		       (make-string (- tabulated-list-padding width) ?\s))
	     (truncate-string-to-width tag tabulated-list-padding))))
	(delete-region beg (+ beg tabulated-list-padding)))))
  (if advance
      (forward-line)))

(defun tabulated-list-clear-all-tags ()
  "Clear all tags from the padding area in the current buffer."
  (unless (> tabulated-list-padding 0)
    (error "There can be no tags in current buffer"))
  (save-excursion
    (goto-char (point-min))
    (let ((inhibit-read-only t)
          ;; Match non-space in the first n characters.
          (re (format "^ \\{0,%d\\}[^ ]" (1- tabulated-list-padding)))
          (empty (make-string tabulated-list-padding ? )))
      (while (re-search-forward re nil 'noerror)
        (tabulated-list-put-tag empty)))))

(defvar-keymap tabulated-list-mode-map
  :doc "Local keymap for `tabulated-list-mode' buffers."
  :parent (make-composed-keymap button-buffer-map
                                special-mode-map)
  "n"             #'next-line
  "p"             #'previous-line
  "M-<left>"      #'tabulated-list-previous-column
  "M-<right>"     #'tabulated-list-next-column
  "S"             #'tabulated-list-sort
  "/"             #'tabulated-list-filter
  "}"             #'tabulated-list-widen-current-column
  "{"             #'tabulated-list-narrow-current-column
  "<follow-link>" 'mouse-face
  "<mouse-2>"     #'mouse-select-window)

(defvar-keymap tabulated-list-sort-button-map
  :doc "Local keymap for `tabulated-list-mode' sort buttons."
  "<header-line> <mouse-1>" #'tabulated-list-col-sort
  "<header-line> <mouse-2>" #'tabulated-list-col-sort
  "<mouse-1>"               #'tabulated-list-col-sort
  "<mouse-2>"               #'tabulated-list-col-sort
  "RET"                     #'tabulated-list-sort
  "<follow-link>"           'mouse-face)

(defun tabulated-list-make-glyphless-char-display-table ()
  "Make the `glyphless-char-display' table used for text-mode frames.
This table is used for displaying the sorting indicators, see
variables `tabulated-list-tty-sort-indicator-asc' and
`tabulated-list-tty-sort-indicator-desc' for more information."
  (let ((table (make-char-table 'glyphless-char-display nil)))
    (set-char-table-parent table glyphless-char-display)
    (aset table
          tabulated-list-gui-sort-indicator-desc
          (cons nil (char-to-string tabulated-list-tty-sort-indicator-desc)))
    (aset table
          tabulated-list-gui-sort-indicator-asc
          (cons nil (char-to-string tabulated-list-tty-sort-indicator-asc)))
    table))

(defvar tabulated-list--header-string nil
  "Holds the header if `tabulated-list-use-header-line' is nil.
Populated by `tabulated-list-init-header'.")
(defvar tabulated-list--header-overlay nil)

(define-obsolete-function-alias 'tabulated-list-line-number-width
  'header-line-indent--line-number-width "29.1")
(define-obsolete-function-alias 'tabulated-list-watch-line-number-width
  'header-line-indent--watch-line-number-width "29.1")
(define-obsolete-function-alias 'tabulated-list-window-scroll-function
  'header-line-indent--window-scroll-function "29.1")

(defun tabulated-list-init-header ()
  "Set up header line for the Tabulated List buffer."
  ;; FIXME: Should share code with tabulated-list-print-col!
  (let* ((x (max tabulated-list-padding 0))
	 (button-props `(help-echo "Click to sort by column"
			           mouse-face tabulated-list-header-hover
			           keymap ,tabulated-list-sort-button-map))
         (len (length tabulated-list-format))
         ;; Pre-compute width for available-space compution.
         (hcols (mapcar #'car tabulated-list-format))
         (tabulated-list--near-rows (list hcols hcols))
	 (cols nil))
    (push (propertize " " 'display
                      `(space :align-to (+ header-line-indent-width ,x)))
          cols)
    (dotimes (n len)
      (let* ((col (aref tabulated-list-format n))
             (not-last-col (< n (1- len)))
	     (label (nth 0 col))
             (lablen (length label))
	     (width (nth 1 col))
	     (props (nthcdr 3 col))
	     (pad-right (or (plist-get props :pad-right) 1))
             (right-align (plist-get props :right-align))
             (next-x (+ x pad-right width))
             (available-space
              (and not-last-col
                   (if right-align
                       width
                     (tabulated-list--available-space width n)))))
        (when (and (>= lablen 3)
                   not-last-col
                   (> lablen available-space))
          (setq label (truncate-string-to-width label available-space
                                                nil nil t)))
	(push (tabulated-list--header-label
               col label
               ;; Romacs: nor before a right-aligned label it would push
               ;; into the next column.
               (and not-last-col
                    (or (< lablen 3) (and right-align (> (+ (string-width label) 2) width))))
               (and right-align (+ x width (- (string-width label))))
               button-props)
	      cols)
        (when right-align
          (let ((shift (- width (string-width (car cols)))))
            (when (> shift 0)
              (setq cols
                    (cons (car cols)
                          (cons
                           (propertize
                            (make-string shift ?\s)
                            'display
                            `(space :align-to
                                    (+ header-line-indent-width ,(+ x shift))))
                           (cdr cols))))
              (setq x (+ x shift)))))
	(if (>= pad-right 0)
	    (push (propertize
                   " "
		   'display `(space :align-to
                                    (+ header-line-indent-width ,next-x))
		   'face 'fixed-pitch)
		  cols))
        (setq x next-x)))
    (setq cols (apply 'concat (nreverse cols)))
    (if tabulated-list-use-header-line
	(setq header-line-format (list "" 'header-line-indent cols))
      (setq-local tabulated-list--header-string cols))))

(defun tabulated-list--header-label (col label short right button-props)
  "COL's LABEL in the header line, with BUTTON-PROPS where COL sorts.
The sorted column's label is followed by the sort indicator in a run of
its own, unless SHORT, its label alone in the sorted face.  A
right-aligned column's, whose label starts at column RIGHT, is led by
it, a space where the column has room for one, and a space aligned to
RIGHT, so the label ends where the column's cells do however wide the
indicator's glyph draws, apart from it, never running into the next
column."
  (let ((name (car col)))
    (cond
     ((not (nth 2 col))
      (propertize label 'tabulated-list-column-name name 'face 'tabulated-list-header))
     ((equal name (car tabulated-list-sort-key))
      (let* ((mark (if (cdr tabulated-list-sort-key)
                       tabulated-list-gui-sort-indicator-desc
                     tabulated-list-gui-sort-indicator-asc))
             (indicator (cond (short "")
                              (right (concat (string mark)
                                             (and (<= (+ (string-width label) 3) (nth 1 col)) " ")
                                             (propertize " " 'display `(space :align-to (+ header-line-indent-width ,right)))))
                              (t (format " %c" mark))))
             (indicator (apply #'propertize indicator 'face 'tabulated-list-sort-indicator
                               'tabulated-list-column-name name button-props))
             (label (apply #'propertize label 'face 'tabulated-list-header-sort
                           'tabulated-list-column-name name button-props)))
        (if right (concat indicator label) (concat label indicator))))
     (t (apply #'propertize label 'face 'tabulated-list-header
               'tabulated-list-column-name name button-props)))))

(defun tabulated-list-print-fake-header ()
  "Insert a fake Tabulated List \"header line\" at the start of the buffer.
Do nothing if `tabulated-list--header-string' is nil."
  (when tabulated-list--header-string
    (goto-char (point-min))
    (let ((inhibit-read-only t))
      (insert tabulated-list--header-string "\n")
      (if tabulated-list--header-overlay
          (move-overlay tabulated-list--header-overlay (point-min) (point))
        (setq-local tabulated-list--header-overlay
                    (make-overlay (point-min) (point)))
        (overlay-put tabulated-list--header-overlay 'fake-header t)
        (overlay-put tabulated-list--header-overlay
                     'face 'tabulated-list-fake-header)))))

(defsubst tabulated-list-header-overlay-p (&optional pos)
  "Return non-nil if there is a fake header.
Optional arg POS is a buffer position where to look for a fake header;
defaults to `point-min'."
  (seq-find (lambda (o) (overlay-get o 'fake-header))
            (overlays-at (or pos (point-min)))))

(defun tabulated-list-revert (&rest _ignored)
  "The `revert-buffer-function' for `tabulated-list-mode'.
It runs `tabulated-list-revert-hook', then calls `tabulated-list-print'."
  (interactive)
  (unless (derived-mode-p 'tabulated-list-mode)
    (error "The current buffer is not in Tabulated List mode"))
  (run-hooks 'tabulated-list-revert-hook)
  (tabulated-list-print t))

(defun tabulated-list--column-number (name)
  (let ((len (length tabulated-list-format))
	(n 0)
	found)
    (while (and (< n len) (null found))
      (if (equal (car (aref tabulated-list-format n)) name)
	  (setq found n))
      (setq n (1+ n)))
    (or found
	(error "No column named %s" name))))

(defun tabulated-list--get-sorter ()
  "Return a sorting predicate for the current tabulated-list.
Return nil if `tabulated-list-sort-key' specifies an unsortable
column.  Negate the predicate that would be returned if
`tabulated-list-sort-key' has a non-nil cdr."
  (when (and tabulated-list-sort-key
             (car tabulated-list-sort-key))
    (let* ((sort-column (car tabulated-list-sort-key))
           (n (tabulated-list--column-number sort-column))
           (sorter (nth 2 (aref tabulated-list-format n))))
      (when (eq sorter t); Default sorter checks column N:
        (setq sorter (lambda (A B)
                       (let ((a (aref (cadr A) n))
                             (b (aref (cadr B) n)))
                         (string< (if (stringp a) a (car a))
                                  (if (stringp b) b (car b)))))))
      ;; Reversed order.  Romacs: an unsortable column has no sorter
      ;; either way.
      (if (and sorter (cdr tabulated-list-sort-key))
          (lambda (a b) (funcall sorter b a))
        sorter))))

(defun tabulated-list--text (cell)
  "CELL's text: a string's, a button's label, nil for an image."
  (let ((label (if (consp cell) (car cell) cell)))
    (and (stringp label) label)))

(defun tabulated-list--sort (entries sorter)
  "ENTRIES sorted in place by SORTER, as `sort' sorts them, and returned.
Romacs: a column sorted by its text (SORT t) sorts by its cells' text
as keys, in the same stable order as the predicate."
  (let* ((name (car tabulated-list-sort-key))
         (n (and name (tabulated-list--column-number name))))
    (if (not (and n (eq (nth 2 (aref tabulated-list-format n)) t)))
        (sort entries sorter)
      (sort entries
            :key (lambda (entry)
                   (let ((cell (aref (cadr entry) n)))
                     ;; GNU compares an image's or a symbol's name.
                     (or (tabulated-list--text cell) (format "%s" (if (consp cell) (car cell) cell)))))
            :reverse (and (cdr tabulated-list-sort-key) t) :in-place t))))

(defconst tabulated-list--lighter '(tabulated-list--filter (" /" tabulated-list--filter))
  "How a list shows its filter in `mode-line-process', as Romacs's lists do.")

(defun tabulated-list--filtered (entries)
  "Those of ENTRIES whose cells' text matches `tabulated-list--filter', in
order (`romacs-match-rows'); all of them without a filter.  A filter
shows in `mode-line-process'."
  (if (not tabulated-list--filter)
      entries
    (unless (eq (car-safe mode-line-process) tabulated-list--lighter)
      (setq mode-line-process (list tabulated-list--lighter mode-line-process)))
    (mapcar #'car (romacs-match-rows
                   (mapcar (lambda (entry) (cons entry (mapcar #'tabulated-list--text (cadr entry)))) entries)
                   tabulated-list--filter
                   (number-sequence 1 (length tabulated-list-format))))))

(defun tabulated-list--set-filter (text)
  "Show the entries matching TEXT, all of them when it is empty."
  (let ((filter (and (not (string-empty-p text)) text)))
    (unless (equal filter tabulated-list--filter)
      (setq tabulated-list--filter filter)
      (tabulated-list-print t))))

(defun tabulated-list-filter ()
  "Show only the entries whose cells match words read in the minibuffer,
as they are typed, in fzf's extended syntax (`romacs-match-rows'); no
words, all of them.  Quitting shows what was shown."
  (interactive nil tabulated-list-mode)
  (let ((window (selected-window)) (buffer (current-buffer)))
    (romacs-list-read-filter
     (or tabulated-list--filter "")
     (lambda (text)
       (cond ((and (window-live-p window) (eq (window-buffer window) buffer))
              (with-selected-window window (tabulated-list--set-filter text)))
             ((buffer-live-p buffer)
              (with-current-buffer buffer (tabulated-list--set-filter text))))))))

(defsubst tabulated-list--col-local-max-widths (col)
   "Return maximum entry widths at column COL around current row.
Check the current row, the previous one and the next row."
  (apply #'max (mapcar (lambda (x)
                         (let ((nt (elt x col)))
                           (string-width (if (stringp nt) nt (car nt)))))
                       tabulated-list--near-rows)))

(defun tabulated-list-print (&optional remember-pos update)
  "Populate the current Tabulated List mode buffer.
This sorts the `tabulated-list-entries' list if sorting is
specified by `tabulated-list-sort-key'.  It then erases the
buffer and inserts the entries with `tabulated-list-printer'.

If `tabulated-list-groups' is non-nil, each group of entries
is printed and sorted separately.

Optional argument REMEMBER-POS, if non-nil, means to move point
to the entry with the same ID element as the current line.

Non-nil UPDATE argument means to use an alternative printing
method which is faster if most entries haven't changed since the
last print.  The only difference in outcome is that tags will not
be removed from entries that haven't changed (see
`tabulated-list-put-tag').  Don't use this immediately after
changing `tabulated-list-sort-key'."
  (let ((inhibit-read-only t)
        (groups (if (functionp tabulated-list-groups)
		    (funcall tabulated-list-groups)
		  tabulated-list-groups))
	(entries (if (functionp tabulated-list-entries)
		     (funcall tabulated-list-entries)
		   tabulated-list-entries))
        (sorter (tabulated-list--get-sorter))
        entry-id saved-pt saved-col)
    (and remember-pos
	 (setq entry-id (tabulated-list-get-id))
	 (setq saved-col (current-column)))
    ;; Sort the entries, if necessary.
    (when sorter
      (if groups
          (setq groups
                (mapcar (lambda (group)
                          (cons (car group) (tabulated-list--sort (cdr group) sorter)))
                        groups))
        (setq entries (tabulated-list--sort entries sorter))))
    (unless (functionp tabulated-list-groups)
      (setq tabulated-list-groups groups))
    (unless (functionp tabulated-list-entries)
      (setq tabulated-list-entries entries))
    ;; Romacs: those shown, the filter's; the list keeps them all.
    (when tabulated-list--filter
      (setq entries (tabulated-list--filtered entries)
            groups (delq nil (mapcar (lambda (group)
                                       (when-let* ((kept (tabulated-list--filtered (cdr group))))
                                         (cons (car group) kept)))
                                     groups))))
    ;; Without a sorter, we have no way to just update.
    (when (and update (not sorter))
      (setq update nil))
    (if update (goto-char (point-min))
      ;; Redo the buffer, unless we're just updating.
      (erase-buffer)
      (unless tabulated-list-use-header-line
        (tabulated-list-print-fake-header)))
    ;; Finally, print the resulting list.
    (if groups
        (dolist (group groups)
          (insert (car group) ?\n)
          (when-let* ((saved-pt-new (tabulated-list-print-entries
                                     (cdr group) sorter update entry-id)))
            (setq saved-pt saved-pt-new)))
      (setq saved-pt (tabulated-list-print-entries
                      entries sorter update entry-id)))
    (when update
      (delete-region (point) (point-max)))
    (set-buffer-modified-p nil)
    ;; If REMEMBER-POS was specified, move to the "old" location.
    (prog1 (if saved-pt
	       (progn (goto-char saved-pt)
		      (move-to-column saved-col))
	     (goto-char (point-min)))
      ;; No command follows a print that none made: the row it left point on.
      (romacs-list-highlight))))

(defun tabulated-list-print-entries (entries sorter update entry-id)
  "Print ENTRIES at point, as `tabulated-list-print' does, UPDATE with
SORTER; return where the entry with id ENTRY-ID starts, if printed.
Romacs: a whole print by the default printer is native where it can be."
  (if-let* ((columns (and (not update)
                          (eq tabulated-list-printer #'tabulated-list-print-entry)
                          (tabulated-list--native-columns))))
      (tabulated-list--print-native entries columns entry-id)
    (tabulated-list--print-entries-lisp entries sorter update entry-id)))

(defun tabulated-list--print-entries-lisp (entries sorter update entry-id)
  "GNU's `tabulated-list-print-entries': ENTRIES one by one."
  (let (saved-pt)
    (while entries
      (let* ((elt (car entries))
             (tabulated-list--near-rows
              (list
               (or (tabulated-list-get-entry (pos-bol 0)) (cadr elt))
               (cadr elt)
               (or (cadr (cadr entries)) (cadr elt))))
             (id (car elt)))
        (and entry-id
             (equal entry-id id)
             (setq entry-id nil
                   saved-pt (point)))
        ;; If the buffer is empty, simply print each elt.
        (if (or (not update) (eobp))
            (apply tabulated-list-printer elt)
          (while (let ((local-id (tabulated-list-get-id)))
                   ;; If we find id, then nothing to update.
                   (cond ((equal id local-id)
                          (forward-line 1)
                          nil)
                         ;; If this entry sorts after id (or it's the
                         ;; end), then just insert id and move on.
                         ((or (not local-id)
                              (funcall sorter elt
                                       ;; FIXME: Might be faster if
                                       ;; don't construct this list.
                                       (list local-id (tabulated-list-get-entry))))
                          (apply tabulated-list-printer elt)
                          nil)
                         ;; We find an entry that sorts before id,
                         ;; it needs to be deleted.
                         (t t)))
            (let ((old (point)))
              (forward-line 1)
              (delete-region old (point))))))
      (setq entries (cdr entries)))
    saved-pt))

;;; Romacs: entries printed natively (`romacs-insert-rows')

(defconst tabulated-list--properties
  '((tabulated-list-id . 0) (tabulated-list-entry . 1) (romacs-list-row . 2))
  "The properties of an entry's whole line, from its row (`tabulated-list--row').")

(defun tabulated-list--native-columns ()
  "The columns to print natively by (`tabulated-list--columns'), or nil
where Lisp prints: `tabulated-list--native' nil, or a negative :pad-right."
  (and tabulated-list--native (tabulated-list--columns)))

(defun tabulated-list--columns ()
  "The columns of `tabulated-list-format', after `tabulated-list-padding',
as `romacs-insert-rows' takes them for rows of `tabulated-list--row';
nil where a column's :pad-right is negative."
  (let* ((n (length tabulated-list-format))
         (padding (max tabulated-list-padding 0))
         (x padding)
         ;; The padding: a cell past the row's last, so empty.
         (columns (and (> padding 0) (list (vector (+ 4 n) padding nil nil '(:gap 0))))))
    (catch 'lisp
      (dotimes (i n)
        (let* ((col (aref tabulated-list-format i))
               (pad (or (plist-get (nthcdr 3 col) :pad-right) 1)))
          (when (< pad 0) (throw 'lisp nil))
          (setq x (+ x pad (nth 1 col)))
          (push (tabulated-list--column i col (and (< i (1- n)) x)) columns)))
      (vconcat (nreverse columns)))))

(defun tabulated-list--column (i col next-x)
  "Column I, COL of `tabulated-list-format', as `romacs-insert-rows' takes
it, the next column at NEXT-X; NEXT-X nil, the last, never cut nor
padded unless right-aligned.  A cell wider than a column before a
right-aligned one takes Lisp, which lends it what the next has spare."
  (let* ((props (nthcdr 3 col))
         (right (plist-get props :right-align))
         (face (plist-get props :face))
         (next (and next-x (aref tabulated-list-format (1+ i)))))
    (vector (+ 4 i) (and (or right next-x) (nth 1 col)) (and right 'right) nil
            `(:whole (tabulated-list-column-name ,(car col))
              :under (help-echo tabulated-list--help-echo ,@(and face (list 'face face)))
              :ltr t
              ,@(if next-x
                    `(:gap ,(or (plist-get props :pad-right) 1) :elide display
                      :pad (display (space :align-to ,next-x))
                      ,@(and (plist-get (nthcdr 3 next) :right-align) '(:borrow t)))
                  '(:cut nil))))))

(defun tabulated-list--cell (cell)
  "CELL as text: a button (LABEL . PROPS) made one as `insert-text-button'
makes it; a string or an image as it is."
  (if (and (consp cell) (not (eq (car cell) 'image)))
      (apply #'make-text-button (copy-sequence (car cell)) nil (cdr cell))
    cell))

(defun tabulated-list--row (id cols next)
  "The row of the entry ID with COLS: [ID COLS ROW NEXT C0 ... CN], ROW
its line's `romacs-list-row', NEXT the next entry's COLS, then each
cell's text (`tabulated-list--cell')."
  (apply #'vector id cols (list :id id :kind 'entry) next (mapcar #'tabulated-list--cell cols)))

(defun tabulated-list--rows (entries)
  "ENTRIES' rows (`tabulated-list--row'), a vector."
  (let ((rows (make-vector (length entries) nil)) (i 0))
    (while entries
      (let ((entry (pop entries)))
        (aset rows i (tabulated-list--row (car entry) (cadr entry) (cadr (car entries))))
        (setq i (1+ i))))
    rows))

(defun tabulated-list--print-row (row)
  "Print ROW (`tabulated-list--row') in Lisp, its neighbours the line
before and the next entry, as `tabulated-list-print-entries' has them."
  (let* ((cols (aref row 1))
         (tabulated-list--near-rows
          (list (or (tabulated-list-get-entry (pos-bol 0)) cols) cols (or (aref row 3) cols))))
    (tabulated-list--print-entry-lisp (aref row 0) cols)))

(defun tabulated-list--print-native (entries columns entry-id)
  "Print ENTRIES at point natively by COLUMNS, a row that takes Lisp in
Lisp; return where the entry with id ENTRY-ID starts, if printed."
  (let* ((rows (tabulated-list--rows entries))
         (at (and entry-id (seq-position entries entry-id (lambda (entry id) (equal (car entry) id)))))
         (ellipsis (truncate-string-ellipsis))
         (print (lambda (start count)
                  (romacs-list-insert-rows rows columns tabulated-list--properties
                                           #'tabulated-list--print-row start count ellipsis)))
         (saved nil))
    (when at
      (funcall print 0 at)
      (setq saved (point)))
    (funcall print (or at 0) (- (length rows) (or at 0)))
    saved))

(defun tabulated-list-print-entry (id cols)
  "Insert a Tabulated List entry at point.
This is the default `tabulated-list-printer' function.  ID is a
Lisp object identifying the entry to print, and COLS is a vector
of column descriptors."
  (if-let* ((columns (tabulated-list--native-columns)))
      (let ((inhibit-read-only t))
        (romacs-list-insert-rows (vector (tabulated-list--row id cols nil)) columns tabulated-list--properties
                                 (lambda (_) (tabulated-list--print-entry-lisp id cols))
                                 0 1 (truncate-string-ellipsis)))
    (tabulated-list--print-entry-lisp id cols)))

(defun tabulated-list--print-entry-lisp (id cols)
  "GNU's `tabulated-list-print-entry': the entry ID with COLS, in Lisp."
  (let ((beg   (point))
	(x     (max tabulated-list-padding 0))
	(ncols (length tabulated-list-format))
	(inhibit-read-only t))
    (if (> tabulated-list-padding 0)
	(insert (make-string x ?\s)))
    (let ((tabulated-list--near-rows ; Bind it if not bound yet (Bug#25506).
           (or (bound-and-true-p tabulated-list--near-rows)
               (list (or (tabulated-list-get-entry (pos-bol 0))
                         cols)
                     cols)))
          (tabulated-list--overflow nil))
      (dotimes (n ncols)
        (setq x (tabulated-list-print-col n (aref cols n) x))))
    (insert ?\n)
    ;; Ever so slightly faster than calling `put-text-property' twice.
    (add-text-properties
     beg (point)
     `(tabulated-list-id ,id tabulated-list-entry ,cols
       romacs-list-row (:id ,id :kind entry)))))

(defun tabulated-list--available-space (width n)
  (let* ((next-col-format (aref tabulated-list-format (1+ n)))
         (next-col-right-align (plist-get (nthcdr 3 next-col-format)
                                          :right-align))
         (next-col-width (nth 1 next-col-format)))
    (if next-col-right-align
        (- (+ width next-col-width)
           (min next-col-width
                (tabulated-list--col-local-max-widths (1+ n))))
      width)))

(defun tabulated-list--help-echo (window object pos)
  "The help of the cell at POS of OBJECT, shown in WINDOW: its column's
name and its text, as \"NAME: TEXT\"."
  (with-current-buffer (if (bufferp object) object (window-buffer window))
    (let* ((string (and (stringp object) object))
           (name (get-text-property pos 'tabulated-list-column-name string))
           (entry (get-text-property pos 'tabulated-list-entry string))
           (n (and name entry (ignore-errors (tabulated-list--column-number name))))
           (cell (and n (< n (length entry)) (aref entry n))))
      (when n
        (concat name ": " (cond ((stringp cell) cell) ((eq (car-safe cell) 'image) " ") (t (car-safe cell))))))))

(defun tabulated-list--elide (label width)
  "LABEL cut to WIDTH columns as `romacs-insert-rows' elides a cell: its
text kept whole, what does not fit shown as the ellipsis by a `display'
property, and no dots left stacked before the ellipsis."
  (let* ((ellipsis (truncate-string-ellipsis))
         (cut (truncate-string-to-width label width nil nil ellipsis t))
         (end (length cut))
         (at (text-property-any 0 end 'display ellipsis cut)))
    (when at
      (while (let ((c (and (> at 0) (aref cut (1- at)))))
               (cond ((memq c '(?. ?…)) (setq at (1- at)))
                     ((and (memq c '(?? ?!)) (> at 1) (memq (aref cut (- at 2)) '(?. ?…)))
                      (setq at (1- at))))))
      (put-text-property at end 'display ellipsis cut))
    cut))

(defun tabulated-list--under (string props)
  "A copy of STRING with PROPS, a plist, where its text has not the
property, of its own or through its `category', as `romacs-insert-rows'
puts a column's :under."
  (let ((string (copy-sequence string)) (end (length string)))
    (while props
      (let ((prop (pop props)) (value (pop props)) (at 0))
        (when value
          (while (< at end)
            (let ((next (next-property-change at string end)))
              (unless (get-text-property at prop string)
                (put-text-property at next prop value string))
              (setq at next))))))
    string))

(defun tabulated-list-print-col (n col-desc x)
  "Insert a specified Tabulated List entry at point.
N is the column number, COL-DESC is a column descriptor (see
`tabulated-list-entries'), and X is the column number at point.
Return the column number after insertion."
  (let* ((format    (aref tabulated-list-format n))
	 (width     (nth 1 format))
	 (props     (nthcdr 3 format))
	 (pad-right (or (plist-get props :pad-right) 1))
         (right-align (plist-get props :right-align))
         (cell (tabulated-list--cell col-desc))
         (label (if (stringp cell) cell " "))
         (label-width (string-width label))
	 (opoint (point))
	 (not-last-col (< (1+ n) (length tabulated-list-format)))
	 (available-space (and not-last-col
                               (if right-align
                                   width
                                 (tabulated-list--available-space width n)))))
    ;; Truncate labels if necessary (except last column).
    ;; Don't truncate to `width' if the next column is align-right
    ;; and has some space left, truncate to `available-space' instead.
    (when (and not-last-col
	       (> label-width available-space))
      (setq label (tabulated-list--elide label available-space)
            ;; Romacs: a cell cut without an ellipsis is as wide as what is left.
	    label-width (if (get-text-property (1- (length label)) 'display label)
                            available-space
                          (string-width label))))
    (setq label (bidi-string-mark-left-to-right label))
    (when (and right-align (> width label-width))
      (let ((shift (- width label-width)))
        ;; Romacs: aligned by `display' only past a cell that ran over.
        (insert (if tabulated-list--overflow
                    (propertize (make-string shift ?\s) 'display `(space :align-to ,(+ x shift)))
                  (make-string shift ?\s)))
        (setq width (- width shift))
        (setq x (+ x shift))))
    (insert (if (stringp cell)
                (tabulated-list--under label `(help-echo tabulated-list--help-echo face ,(plist-get props :face)))
              (propertize label 'display col-desc 'help-echo #'tabulated-list--help-echo)))
    (when (> label-width width) (setq tabulated-list--overflow t))
    (let ((next-x (+ x pad-right width)))
      ;; No need to append any spaces if this is the last column.
      (when not-last-col
        (let ((spaces (make-string (+ (max pad-right 0) (- width (min width label-width))) ?\s)))
          ;; Romacs: all its spaces align it, as native ones do, unless
          ;; it ran over.
          (insert (if (<= label-width width) (propertize spaces 'display `(space :align-to ,next-x)) spaces))))
      (put-text-property opoint (point) 'tabulated-list-column-name (car format))
      next-x)))

(defun tabulated-list-delete-entry ()
  "Delete the Tabulated List entry at point.
Return a list (ID COLS), where ID is the ID of the deleted entry
and COLS is a vector of its column descriptors.  Move point to
the beginning of the deleted entry.  Return nil if there is no
entry at point.

This function only changes the buffer contents; it does not alter
`tabulated-list-entries'."
  ;; Assume that each entry occupies one line.
  (let* ((id (tabulated-list-get-id))
	 (cols (tabulated-list-get-entry))
	 (inhibit-read-only t))
    (when cols
      (delete-region (pos-bol) (1+ (pos-eol)))
      (list id cols))))

(defun tabulated-list-set-col (col desc &optional change-entry-data)
  "Change the Tabulated List entry at point, setting COL to DESC.
COL is the column number to change, or the name of the column to change.
DESC is the new column descriptor, which is inserted via
`tabulated-list-print-col'.

If CHANGE-ENTRY-DATA is non-nil, modify the underlying entry data
by setting the appropriate slot of the vector originally used to
print this entry.  If `tabulated-list-entries' has a list value,
this is the vector stored within it."
  (let* ((opoint (point))
         (eol    (pos-eol))
         (pos    (pos-bol))
	 (id     (tabulated-list-get-id pos))
	 (entry  (tabulated-list-get-entry pos))
	 (prop 'tabulated-list-column-name)
	 (inhibit-read-only t)
	 name)
    (cond ((numberp col)
	   (setq name (car (aref tabulated-list-format col))))
	  ((stringp col)
	   (setq name col
		 col (tabulated-list--column-number col)))
	  (t
	   (error "Invalid column %s" col)))
    (unless entry
      (error "No Tabulated List entry at position %s" opoint))
    (unless (equal (get-text-property pos prop) name)
      (while (and (setq pos
			(next-single-property-change pos prop nil eol))
		  (< pos eol)
		  (not (equal (get-text-property pos prop) name)))))
    (when (< pos eol)
      (delete-region pos (next-single-property-change pos prop nil eol))
      (goto-char pos)
      (let ((tabulated-list--near-rows
             (list
              (tabulated-list-get-entry (pos-bol 0))
              entry
              (or (tabulated-list-get-entry (pos-bol 2)) entry))))
        (tabulated-list-print-col col desc (current-column)))
      (if change-entry-data
	  (aset entry col desc))
      (put-text-property pos (point) 'tabulated-list-id id)
      (put-text-property pos (point) 'tabulated-list-entry entry)
      (goto-char opoint))))

(defun tabulated-list-col-sort (&optional e)
  "Sort Tabulated List entries by the column of the mouse click E."
  (interactive "e")
  (let* ((pos (event-start e))
	 (obj (posn-object pos)))
    (with-current-buffer (window-buffer (posn-window pos))
      (tabulated-list--sort-by-column-name
       (get-text-property (if obj (cdr obj) (posn-point pos))
			  'tabulated-list-column-name
			  (car obj))))))

(defun tabulated-list-sort (&optional n)
  "Sort Tabulated List entries by the column at point.
With a numeric prefix argument N, sort the Nth column.

If the numeric prefix is -1, restore order the list was
originally displayed in."
  (interactive "P")
  (when (and n
             (or (>= n (length tabulated-list-format))
                 (< n -1)))
    (user-error "Invalid column number"))
  (if (equal n -1)
      ;; Restore original order.
      (progn
        (unless tabulated-list--original-order
          (error "Order is already in original order"))
        (setq tabulated-list-entries
              (sort tabulated-list-entries
                    (lambda (e1 e2)
                      (< (gethash e1 tabulated-list--original-order)
                         (gethash e2 tabulated-list--original-order)))))
        (setq tabulated-list-sort-key nil)
        (tabulated-list-init-header)
        (tabulated-list-print t))
    ;; Sort based on a column name.
    (let ((name (if n
		    (car (aref tabulated-list-format n))
		  (get-text-property (point)
				     'tabulated-list-column-name))))
      (if (nth 2 (assoc name (append tabulated-list-format nil)))
          (tabulated-list--sort-by-column-name name)
        (user-error "Cannot sort by %s" name)))))

(defun tabulated-list--sort-by-column-name (name)
  (when (and name (derived-mode-p 'tabulated-list-mode))
    (unless tabulated-list--original-order
      ;; Store the original order so that we can restore it later.
      (setq tabulated-list--original-order (make-hash-table))
      (cl-loop for elem in tabulated-list-entries
               for i from 0
               do (setf (gethash elem tabulated-list--original-order) i)))
    ;; Flip the sort order on a second click.
    (if (equal name (car tabulated-list-sort-key))
	(setcdr tabulated-list-sort-key
		(not (cdr tabulated-list-sort-key)))
      (setq tabulated-list-sort-key (cons name nil)))
    (tabulated-list-init-header)
    (tabulated-list-print t)))

(defun tabulated-list-widen-current-column (&optional n)
  "Widen the current tabulated-list column by N chars.
Interactively, N is the prefix numeric argument, and defaults to
1."
  (interactive "p")
  ;; Romacs: the column point is in, as its text says, else as GNU
  ;; counts it from the widths.
  (when-let* ((col-nb (let ((name (get-text-property (point) 'tabulated-list-column-name)))
                        (if name (tabulated-list--column-number name) (tabulated-list--column-at-point)))))
    ;; `tabulated-list-format' may be a constant (sharing list
    ;; structures), so copy it before mutating.
    (setq tabulated-list-format (copy-tree tabulated-list-format t))
    (setf (cadr (aref tabulated-list-format col-nb))
          (max 1 (+ (cadr (aref tabulated-list-format col-nb)) n)))
    (tabulated-list-print t)
    (tabulated-list-init-header)))

(defun tabulated-list--column-at-point ()
  "The number of the column point's column is in, by GNU's count of the
columns' widths and the entry's cells, or nil."
  (let ((start (current-column))
        (entry (tabulated-list-get-entry))
        (nb-cols (length tabulated-list-format))
        (col-nb 0)
        (total-width 0)
        (found nil))
    (while (and (not found) (< col-nb nb-cols))
      (if (>= start
              (setq total-width
                    (+ total-width
                       (max (cadr (aref tabulated-list-format col-nb))
                            (let ((desc (aref entry col-nb)))
                              (string-width (if (stringp desc) desc (car desc)))))
                       (or (plist-get (nthcdr 3 (aref tabulated-list-format col-nb))
                                      :pad-right)
                           1))))
          (setq col-nb (1+ col-nb))
        (setq found t)))
    (and found col-nb)))

(defun tabulated-list-narrow-current-column (&optional n)
  "Narrow the current tabulated list column by N chars.
Interactively, N is the prefix numeric argument, and defaults to
1."
  (interactive "p")
  (tabulated-list-widen-current-column (- n)))

(defun tabulated-list-next-column (&optional arg)
  "Go to the start of the next column after point on the current line.
If ARG is provided, move that many columns."
  (interactive "p")
  (dotimes (_ (or arg 1))
    (let ((next (or (next-single-property-change
                     (point) 'tabulated-list-column-name)
                    (point-max))))
      (when (<= next (line-end-position))
        (goto-char next)))))

(defun tabulated-list-previous-column (&optional arg)
  "Go to the start of the column point is in on the current line.
If ARG is provided, move that many columns."
  (interactive "p")
  (dotimes (_ (or arg 1))
    (let ((prev (or (previous-single-property-change
                     (point) 'tabulated-list-column-name)
                    1)))
      (unless (< prev (pos-bol))
        (goto-char prev)))))

;;; The mode definition:

(defvar tabulated-list--original-order nil)

(define-derived-mode tabulated-list-mode romacs-list-mode "Tabulated"
  "Generic major mode for browsing a list of items.
This mode is usually not used directly; instead, other major
modes are derived from it, using `define-derived-mode'.

In this major mode, the buffer is divided into multiple columns,
which are labeled using the header line.  Each non-empty line
belongs to one \"entry\", and the entries can be sorted according
to their column values.

An inheriting mode should usually do the following in their body:

 - Set `tabulated-list-format', specifying the column format.
 - Set `tabulated-list-revert-hook', if the buffer contents need
   to be specially recomputed prior to `revert-buffer'.
 - Maybe set a `tabulated-list-entries' function (see below).
 - Maybe set `tabulated-list-printer' (see below).
 - Maybe set `tabulated-list-padding'.
 - Call `tabulated-list-init-header' to initialize `header-line-format'
   according to `tabulated-list-format'.

An inheriting mode is usually accompanied by a \"list-FOO\"
command (e.g. `list-packages', `list-processes').  This command
creates or switches to a buffer and enables the major mode in
that buffer.  If `tabulated-list-entries' is not a function, the
command should initialize it to a list of entries for displaying.
Finally, it should call `tabulated-list-print'.

`tabulated-list-print' calls the printer function specified by
`tabulated-list-printer', once for each entry.  The default
printer is `tabulated-list-print-entry', but a mode that keeps
data in an ewoc may instead specify a printer function (e.g., one
that calls `ewoc-enter-last'), with `tabulated-list-print-entry'
as the ewoc pretty-printer."
  (setq-local truncate-lines t)
  (setq-local buffer-undo-list t)
  (setq-local revert-buffer-function #'tabulated-list-revert)
  (setq-local glyphless-char-display
              (tabulated-list-make-glyphless-char-display-table))
  (setq-local text-scale-remap-header-line t)
  (setq-local tabulated-list--original-order nil)
  ;; Avoid messing up the entries' display just because the first
  ;; column of the first entry happens to begin with a R2L letter.
  (setq bidi-paragraph-direction 'left-to-right)
  (header-line-indent-mode))

(put 'tabulated-list-mode 'mode-class 'special)

;;; Tabulated list groups

(defun tabulated-list-groups (entries metadata)
  "Make a flat list of groups from list of ENTRIES.
Return the data structure suitable to be set to the variable
`tabulated-list-groups'.  METADATA is a property list with two keys:
PATH-FUNCTION is a function to put an entry from ENTRIES to the tree
\(see `tabulated-list-groups-categorize' for more information);
SORT-FUNCTION is a function to sort groups in the tree
\(see `tabulated-list-groups-sort' for more information)."
  (let* ((path-function (plist-get metadata :path-function))
         (sort-function (plist-get metadata :sort-function))
         (tree (tabulated-list-groups-categorize entries path-function)))
    (when sort-function
      (setq tree (tabulated-list-groups-sort tree sort-function)))
    (tabulated-list-groups-flatten tree)))

(defun tabulated-list-groups-categorize (entries path-function)
  "Make a tree of groups from list of ENTRIES.
On each entry from ENTRIES apply PATH-FUNCTION that should return a list of
paths that the entry has on the group tree that means that every entry
can belong to multiple categories.  Every path is a list of strings
where every string is an outline heading at increasing level of deepness."
  (let ((tree nil)
        (hash (make-hash-table :test #'equal)))
    (cl-labels
        ((trie-add (list tree)
           (when list
             (setf (alist-get (car list) tree nil nil #'equal)
                   (trie-add (cdr list)
                             (alist-get (car list) tree nil nil #'equal)))
             tree))
         (trie-get (tree path)
           (mapcar (lambda (elt)
                     (cons (car elt)
                           (if (cdr elt)
                               (trie-get (cdr elt) (cons (car elt) path))
                             (apply #'vector (nreverse
                                              (gethash (reverse
                                                        (cons (car elt) path))
                                                       hash))))))
                   (reverse tree))))
      (dolist (entry entries)
        (dolist (path (funcall path-function entry))
          (unless (gethash path hash)
            (setq tree (trie-add path tree)))
          (cl-pushnew entry (gethash path hash))))
      (trie-get tree nil))))

(defun tabulated-list-groups-sort (tree sort-function &optional level)
  "Sort TREE using the sort function SORT-FUN."
  (unless level (setq level 1))
  (mapcar (lambda (elt)
            (if (vectorp (cdr elt))
                elt
              (cons (car elt) (tabulated-list-groups-sort
                               (cdr elt) sort-function (1+ level)))))
          (funcall sort-function tree level)))

(defun tabulated-list-groups-flatten (tree)
  "Flatten multi-level TREE to single level."
  (let ((header "") acc)
    (cl-labels
        ((flatten (tree level)
           (mapcar (lambda (elt)
                     (setq header (format "%s%s %s\n" header
                                          (make-string level ?*)
                                          (car elt)))
                     (cond
                      ((vectorp (cdr elt))
                       (setq acc (cons (cons (string-trim-right header)
                                             (append (cdr elt) nil))
                                       acc))
                       (setq header ""))
                      (t (flatten (cdr elt) (1+ level)))))
                   tree)))
      (flatten tree 1)
      (nreverse acc))))

(provide 'tabulated-list)

;;; tabulated-list.el ends here

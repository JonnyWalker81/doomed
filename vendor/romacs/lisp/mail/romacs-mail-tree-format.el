;;; romacs-mail-tree-format.el --- Pure formatting for mail thread trees -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:
;; Pure reply-graph layout, fixed-slot state cells, and row formatting for
;; `romacs-mail-tree-mode'.  Keeping these pure helpers separate keeps
;; `romacs-mail-tree.el' focused on navigation, filtering, and daemon sync.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-mail)
(require 'romacs-mail-find)

(defconst romacs-mail-tree--state-width 5
  "Columns reserved for state marks in a wide tree (flag/attach/replied + match).")
(defconst romacs-mail-tree--narrow-state-width 3
  "Columns reserved for state marks in a narrow tree.")
(defconst romacs-mail-tree--author-width 20
  "Columns reserved for the sender name in a wide tree.")
(defconst romacs-mail-tree--narrow-author-width 11
  "Columns reserved for the sender name in a narrow tree.")
(defconst romacs-mail-tree--graph-col 34
  "Column where the reply graph starts in a wide tree (5+1+6+1+20+1).")
(defconst romacs-mail-tree--narrow-graph-col 23
  "Column where the reply graph starts in a narrow tree (3+1+6+1+11+1).")
(defconst romacs-mail-tree--columns
  '(("State" 1 5) ("Date" 2 6 :align right) ("Thread" 5 nil))
  "Display columns of `romacs-mail-tree-mode'.
The Thread cell carries the sender, a `:align-to' anchor fixing the
graph's pixel origin, the drawn graph, snippet, and right-aligned tags.")
(defconst romacs-mail-tree--narrow-columns
  '(("State" 1 3) ("Date" 2 6 :align right) ("Thread" 5 nil))
  "Display columns of a tree narrower than `romacs-mail-tree--narrow-width'.")
(defconst romacs-mail-tree--narrow-width 90
  "Columns under which a tree is narrow: first names and fewer tags.")
(defconst romacs-mail-tree--max-lane 60
  "The rightmost lane a graph draws in: its rails are a fixnum's bits.")
(defconst romacs-mail-tree--state-tags '("unread" "flagged" "replied" "attachment" "spam")
  "Tags the state column shows as glyphs, never as chips.")

(defun romacs-mail-tree--tags (row)
  "Return the tag strings of tree ROW."
  (let ((tags (gethash "tags" row)))
    (and (vectorp tags) (append tags nil))))

(defun romacs-mail-tree--unread-p (row)
  "Return non-nil when tree ROW is unread."
  (member "unread" (romacs-mail-tree--tags row)))

(defun romacs-mail-tree--depth (row)
  "Return the depth of tree ROW."
  (or (gethash "depth" row) 0))

(defun romacs-mail-tree--name (row)
  "Return the display name of tree ROW's sender."
  (let ((name (gethash "name" row)))
    (if (and (stringp name) (not (string-empty-p name)) (not (equal name "Unknown")))
        name
      (or (gethash "from" row) "?"))))

(defun romacs-mail-tree--common-tags (rows)
  "Return the tags every one of ROWS has."
  (if (= (length rows) 0)
      nil
    (seq-reduce (lambda (common row) (seq-intersection common (romacs-mail-tree--tags row)))
                rows (romacs-mail-tree--tags (aref rows 0)))))

(defface romacs-mail-tree-node '((t :inherit romacs-mail-muted))
  "A read message's node in a tree graph: a clear dim ring in its foreground."
  :group 'romacs-mail)

(defface romacs-mail-tree-match-node '((t :inherit romacs-icons-orange))
  "A search match's node in a tree graph: a dot with a halo."
  :group 'romacs-mail)

(defconst romacs-mail-tree--node-faces
  '((match . romacs-mail-tree-match-node) (filled . romacs-mail-unread-mark) (ring . romacs-mail-tree-node))
  "The face of each kind of node in a tree graph.")

(cl-defstruct (romacs-mail-tree-place (:constructor romacs-mail-tree--place) (:copier nil))
  "Where a row sits in its thread's graph.
LANE is its node's lane; PARENT the lane of the row it replies under (nil
for a root), its own for a single reply, the one left of it for one of
several; CONT whether that parent's rail goes on below; CHILD whether a
reply shows below it; RAILS the lanes crossing its row, as bits; UP the
index of the row it replies under."
  (lane 0) parent cont child (rails 0) up)

(defun romacs-mail-tree--ups (rows)
  "Return a vector of the index each of ROWS replies under, or nil: the
nearest row above it that is shallower."
  (let ((ups (make-vector (length rows) nil)) (stack nil))
    (dotimes (i (length rows))
      (let ((depth (romacs-mail-tree--depth (aref rows i))))
        (while (and stack (>= (caar stack) depth)) (pop stack))
        (aset ups i (cdar stack))
        (push (cons depth i) stack)))
    ups))

(defun romacs-mail-tree--topology (rows)
  "Return a vector of each of ROWS' `romacs-mail-tree-place'.
A single reply goes on down its parent's lane; each of several forks into
the lane right of the parent's, whose rail runs down to the last of them."
  (let* ((n (length rows)) (ups (romacs-mail-tree--ups rows))
         (kids (make-vector n 0)) (last (make-vector n nil))
         (places (make-vector n nil)) (open 0))
    (dotimes (i n)
      (when-let* ((up (aref ups i))) (cl-incf (aref kids up)) (aset last up i)))
    (dotimes (i n)
      (let* ((up (aref ups i))
             (from (and up (romacs-mail-tree-place-lane (aref places up))))
             (fork (and up (> (aref kids up) 1)))
             (lane (cond ((not up) 0) (fork (min romacs-mail-tree--max-lane (1+ from))) (t from)))
             (bit (if from (ash 1 from) 0)))
        (aset places i (romacs-mail-tree--place
                        :lane lane :parent from :up up :child (> (aref kids i) 0)
                        :cont (and fork (not (eql (aref last up) i)))
                        :rails (logand open (lognot bit))))
        (when (and fork (eql (aref last up) i)) (setq open (logand open (lognot bit))))
        (when (> (aref kids i) 1) (setq open (logior open (ash 1 lane))))))
    places))

(defun romacs-mail-tree--graph-col (narrow)
  "Return the column where the reply graph starts for NARROW or wide layout."
  (if narrow romacs-mail-tree--narrow-graph-col romacs-mail-tree--graph-col))

(defun romacs-mail-tree--graph-budget (room-px)
  "Return the maximum pixel width for the reply graph inside ROOM-PX,
always reserving room for the message preview."
  (let* ((room-px (max 0 room-px))
         (preview (min (floor room-px 2) 64))
         (avail (max 0 (- room-px preview))))
    (min avail (max 120 (min 220 (floor (* 0.25 room-px)))))))

(defun romacs-mail-tree--pad (step)
  "Return total horizontal stretch padding (left + right) in pixels for STEP."
  (if (< step 6) 6 10))

(defun romacs-mail-tree--step (places room-px)
  "Return the pixels from lane to lane of PLACES' graph in ROOM-PX of room,
or nil when the graph cannot fit within its budget without clipping."
  (let* ((top (seq-reduce (lambda (top place) (max top (romacs-mail-tree-place-lane place))) places 0))
         (budget (romacs-mail-tree--graph-budget room-px))
         (wide (floor (max 0 (- budget 10)) (1+ top)))
         (fit (if (>= wide 6) wide (min 5 (floor (max 0 (- budget 6)) (1+ top))))))
    (and (>= fit 3) (min 16 fit))))

(defun romacs-mail-tree--node (unread match)
  "The node of a row: a MATCH of a search, else UNREAD or read."
  (cond (match 'match) (unread 'filled) (t 'ring)))

(defun romacs-mail-tree--spec (place step node)
  "The `(tree ...)' display spec drawing PLACE in lanes STEP apart, with NODE."
  (pcase-let (((cl-struct romacs-mail-tree-place lane parent cont child rails) place))
    `(tree :width ,(+ (romacs-mail-tree--pad step) (* (1+ lane) step)) :step ,step :lane ,lane :parent ,parent
           :cont ,cont :child ,child :rails ,rails :node ,node
           :rail-face romacs-mail-rail :active-face romacs-mail-tree-active
           :node-face ,(alist-get node romacs-mail-tree--node-faces))))

(defun romacs-mail-tree--fallback (place node)
  "The text PLACE's graph with NODE shows as without a window system."
  (pcase-let (((cl-struct romacs-mail-tree-place lane parent cont rails) place))
    (concat (mapconcat (lambda (k) (cond ((eql k parent) (if cont "├─" "╰─"))
                                         ((/= 0 (logand rails (ash 1 k))) "│ ")
                                         (t "  ")))
                       (number-sequence 0 (1- lane)) "")
            (if (and parent (eql parent lane)) "↳" "")
            (propertize (pcase node ('match "◆") ('filled "●") (_ "○"))
                        'face (alist-get node romacs-mail-tree--node-faces))
            " ")))

(defun romacs-mail-tree--graph-cell (place step node)
  "PLACE's graph with NODE, lanes STEP pixels apart: drawn as vectors on a
window system, its `romacs-mail-graph' text the rails in characters.
When STEP is nil, omit the graph so preview text keeps its room."
  (if (null step)
      ""
    (let ((text (romacs-mail-tree--fallback place node)))
      (add-face-text-property 0 (length text) 'romacs-mail-rail t text)
      (add-text-properties 0 (length text) `(romacs-mail-graph t display ,(romacs-mail-tree--spec place step node)) text)
      text)))

(defun romacs-mail-tree--graph-width (graph char-px)
  "The columns GRAPH takes: its drawn pixels in columns CHAR-PX wide on a
window system, else its text's."
  (if char-px
      (ceiling (plist-get (cdr (get-text-property 0 'display graph)) :width) char-px)
    (string-width graph)))

(defun romacs-mail-tree--secondary-mark (tags)
  "Return the highest-priority secondary state glyph for TAGS, or nil."
  (cond ((member "spam" tags) (romacs-mail-icon 'mail-spam 'romacs-mail-spam-mark))
        ((member "flagged" tags) (romacs-mail-icon 'mail-flag 'romacs-mail-flag-mark))
        ((member "attachment" tags) (romacs-mail-icon 'mail-attach 'romacs-mail-attach-mark))
        ((member "replied" tags) (romacs-mail-glyph 'replied 'romacs-mail-replied-mark))))

(defun romacs-mail-tree--state-cell (tags narrow &optional hit show-unread)
  "Return fixed-column state glyphs for TAGS.
Unread is normally signalled by the tree node dot; when SHOW-UNREAD is
non-nil (graph omitted in a cramped split), fall back to the unread dot.
Wide uses two invariant slots (5 cols); NARROW uses one slot (3 cols)."
  (let ((unread (and show-unread (member "unread" tags)
                     (romacs-mail-glyph 'unread 'romacs-mail-unread-mark)))
        (mark (romacs-mail-tree--secondary-mark tags))
        (hit-glyph (and (eq hit 'match) (romacs-mail-glyph 'hit 'romacs-mail-hit-mark))))
    (romacs-ui-state-slots
     (if narrow
         (list (or hit-glyph unread mark))
       (list (or unread mark) hit-glyph)))))

(defun romacs-mail-tree--lead-cell (tags narrow searching context &optional show-unread)
  "Return the fixed-column State cell for TAGS, NARROW, SEARCHING and CONTEXT.
State glyphs stay full-strength in their fixed columns even on context
rows; SHOW-UNREAD keeps an unread cue when the graph is omitted."
  (romacs-mail-tree--state-cell tags narrow (and searching (not context) 'match) show-unread))

(defun romacs-mail-tree--highlight (text terms)
  "Return TEXT with each of TERMS in it in `romacs-mail-match'."
  (if (null terms)
      text
    (let ((text (copy-sequence text)) (case-fold-search t))
      (dolist (term terms)
        (let ((start 0))
          (while (string-match (regexp-quote term) text start)
            (add-face-text-property (match-beginning 0) (match-end 0) 'romacs-mail-match nil text)
            (setq start (max (1+ start) (match-end 0))))))
      text)))

(defun romacs-mail-tree--columns-for (narrow &optional _searching)
  "Return the tree's display columns for NARROW or wide layout."
  (if narrow romacs-mail-tree--narrow-columns romacs-mail-tree--columns))

(defun romacs-mail-tree--truncate-faced (text width)
  "Truncate propertized TEXT to WIDTH columns with `…', trimming trailing
whitespace or punctuation before the ellipsis and keeping its face."
  (if (<= (string-width text) width)
      text
    (let* ((face (get-text-property 0 'face text))
           (cut (truncate-string-to-width text (max 0 (1- width))))
           (trimmed (string-trim-right cut "[,;: \t-]+")))
      (concat (if (string-empty-p trimmed) cut trimmed)
              (propertize "…" 'face face)))))

(defun romacs-mail-tree--thread-cell (lead hit snippet chips room &optional lead-w)
  "Format Thread cell with LEAD, HIT or SNIPPET, and right-aligned CHIPS.
Fits within ROOM columns, LEAD taking LEAD-W of them (else its text's)."
  (let* ((room (max 1 (or room 80)))
         (lead-w (or lead-w (string-width lead)))
         (chips-w (if (and chips (not (string-empty-p chips))) (string-width chips) 0))
         (show-chips (and (> chips-w 0) (>= (- room lead-w chips-w 2) 14)))
         (body-room (max 1 (- room lead-w (if show-chips (+ chips-w 2) 0))))
         (body (if hit
                   (romacs-mail-find-excerpt hit body-room)
                 (romacs-mail-tree--truncate-faced snippet body-room))))
    (if (not show-chips)
        (concat lead body)
      (concat lead body (romacs-mail-tree--chips-pad (max 2 (- room lead-w (string-width body) chips-w)) chips-w)
              chips))))

(defun romacs-mail-tree--chips-pad (n chips-w)
  "N spaces up to CHIPS-W columns of chips at the window's right edge,
where they line up from row to row however wide each row's graph draws."
  (propertize (make-string n ?\s) 'display `(space :align-to (- right ,(1+ chips-w)))))

(defun romacs-mail-tree--fold-mark (hidden)
  "The mark of a row with HIDDEN replies folded under it, or \"\"."
  (if hidden
      (concat (romacs-mail-glyph 'closed 'romacs-mail-count)
              (propertize (format " %d " hidden) 'face 'romacs-mail-count
                          'help-echo (format "%d replies folded" hidden)))
    ""))

(defun romacs-mail-tree--snippet-face (searching context)
  "Return the snippet face for SEARCHING and CONTEXT states."
  (cond (context 'romacs-mail-context) (searching 'default) (t 'romacs-mail-snippet)))

(defun romacs-mail-tree--pixel-width (text &optional buffer)
  "Return TEXT's rendered pixel width in BUFFER without capping to the
selected window's body width."
  (if (zerop (length text))
      0
    (if (and (fboundp 'buffer-text-pixel-size) (fboundp 'work-buffer--prepare-pixelwise))
        (with-work-buffer
          (work-buffer--prepare-pixelwise text buffer)
          (car (buffer-text-pixel-size nil nil 100000)))
      (string-pixel-width text buffer))))

(defun romacs-mail-tree--fit-author-px (text limit-px)
  "Trim propertized TEXT with `…' until its pixel width in the current
buffer fits in LIMIT-PX, preserving face and highlight properties."
  (if (<= (romacs-mail-tree--pixel-width text (current-buffer)) limit-px)
      text
    (let ((w (1- (string-width text)))
          (face (get-text-property 0 'face text))
          (out text))
      (while (and (> w 1) (> (romacs-mail-tree--pixel-width out (current-buffer)) limit-px))
        (setq out (truncate-string-to-width text w nil nil (propertize "…" 'face face))
              w (1- w)))
      out)))

(defun romacs-mail-tree--format-author (row ctx unread &optional prefix context)
  "Format the Author column for ROW using CTX, UNREAD, rendered PREFIX,
and CONTEXT (dimmed when shown only as an ancestor of a match)."
  (let* ((from (or (gethash "from" row) ""))
         (narrow (plist-get ctx :narrow))
         (author-w (if narrow romacs-mail-tree--narrow-author-width romacs-mail-tree--author-width))
         (char-px (plist-get ctx :char-px))
         (author (if context 'romacs-mail-context (romacs-mail-author-face from)))
         (name (romacs-mail-tree--name row))
         (display (romacs-mail-truncate-width (if narrow (car (split-string name)) name) author-w))
         (face (if (and unread (not context)) (list 'bold author) author))
         (styled (romacs-mail-tree--highlight (propertize display 'face face) (plist-get ctx :terms))))
    (if (not char-px)
        styled
      (let* ((target-px (* (romacs-mail-tree--graph-col narrow) char-px))
             (prefix-px (if prefix (romacs-mail-tree--pixel-width prefix (current-buffer))
                          (* (- (romacs-mail-tree--graph-col narrow) author-w 1) char-px)))
             (limit-px (max char-px (- target-px prefix-px char-px))))
        (romacs-mail-tree--fit-author-px styled limit-px)))))

(defun romacs-mail-tree--padded-prefix (state-cell date-cell narrow)
  "Return STATE-CELL and right-aligned DATE-CELL padded to their exact
rendered column widths, matching `romacs-insert-rows'."
  (let ((state-w (if narrow romacs-mail-tree--narrow-state-width romacs-mail-tree--state-width)))
    (concat state-cell (make-string (max 0 (- state-w (string-width state-cell))) ?\s) " "
            (make-string (max 0 (- 6 (string-width date-cell))) ?\s) date-cell " ")))

(defun romacs-mail-tree--author-anchor (author narrow)
  "Return the `:align-to' spacer placing the reply graph at a fixed pixel
origin after AUTHOR, padded cleanly in text for non-GUI runs."
  (let* ((author-w (if narrow romacs-mail-tree--narrow-author-width romacs-mail-tree--author-width))
         (pad (make-string (max 1 (1+ (- author-w (string-width author)))) ?\s)))
    (propertize pad 'display `(space :align-to ,(romacs-mail-tree--graph-col narrow)))))

(defun romacs-mail-tree--format-lead (graph hidden subject unread terms)
  "Format the Thread cell lead: GRAPH, HIDDEN fold mark, and changed SUBJECT.
UNREAD controls subject weight; TERMS are highlighted."
  (concat (or graph "")
          (romacs-mail-tree--fold-mark hidden)
          (if subject
              (concat (romacs-mail-tree--highlight
                       (propertize subject 'face (if unread 'romacs-mail-subject-unread 'romacs-mail-subject))
                       terms)
                      (propertize " · " 'face 'romacs-mail-muted))
            "")))

(defun romacs-mail-tree--format-row (row ctx place &optional hidden context)
  "Return tree ROW as a list row vector, its graph drawn at PLACE.
CTX is a plist: :now, :narrow, :room, :searching, :terms, :found, :common,
:root, :step (pixels between lanes) and :char-px (a column's pixels on a
window system).  HIDDEN counts folded replies; CONTEXT marks rows that
show only for their matching replies."
  (let* ((unread (romacs-mail-tree--unread-p row))
         (tags (romacs-mail-tree--tags row))
         (narrow (plist-get ctx :narrow))
         (terms (plist-get ctx :terms))
         (subject (and (eq (gethash "subject_changed" row) t)
                       (not (eql (gethash "id" row) (plist-get ctx :root)))
                       (let ((s (or (gethash "subject" row) "")))
                         (if (string-empty-p s) "(no subject)" s))))
         (chips (and (not context)
                     (romacs-mail-format-tags-bounded
                      tags (append romacs-mail-tree--state-tags (plist-get ctx :common))
                      (if narrow 12 24))))
         (snippet (or (gethash "snippet" row) ""))
         (found (let ((f (plist-get ctx :found))) (and f (gethash (gethash "id" row) f))))
         (searching (plist-get ctx :searching))
         (snippet-face (romacs-mail-tree--snippet-face searching context))
         (graph (and place (romacs-mail-tree--graph-cell
                            place (plist-get ctx :step)
                            (romacs-mail-tree--node unread (and searching (not context))))))
         (lead (romacs-mail-tree--format-lead graph hidden subject unread terms))
         (state-cell (romacs-mail-tree--lead-cell
                      tags narrow searching context (and place (null (plist-get ctx :step)))))
         (date-cell (propertize (romacs-mail-compact-date (gethash "date" row) (plist-get ctx :now))
                                'face (if context 'romacs-mail-rail 'romacs-mail-date)))
         (author (romacs-mail-tree--format-author
                  row ctx unread (romacs-mail-tree--padded-prefix state-cell date-cell narrow) context))
         (thread (romacs-mail-tree--thread-cell
                  lead
                  (romacs-mail-find-hit-text found snippet-face)
                  (romacs-mail-tree--highlight (propertize snippet 'face snippet-face) terms)
                  chips
                  (plist-get ctx :room)
                  (and graph (not (string-empty-p graph))
                       (+ (string-width lead) (- (romacs-mail-tree--graph-width graph (plist-get ctx :char-px))
                                                 (string-width graph)))))))
    (vector
     (gethash "id" row)
     state-cell
     date-cell
     author
     thread
     (concat author (romacs-mail-tree--author-anchor author narrow) thread))))

(provide 'romacs-mail-tree-format)
;;; romacs-mail-tree-format.el ends here

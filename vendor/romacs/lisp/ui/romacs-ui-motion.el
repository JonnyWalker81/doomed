;;; romacs-ui-motion.el --- Reusable GPU motion: marks, sweeps, beacons, flashes  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Small animated touches any buffer inserts, drawn by the GPU over real
;; text (lisp/ui/romacs-animate.el's overlaid kinds) so no Lisp runs per
;; frame, in root windows and in floating child frames alike:
;;
;;   `romacs-ui-mark-insert'        the Romacs R, glitching, fading or spinning
;;   `romacs-ui-rule-sweep-insert'  a rule a band of light runs along
;;   `romacs-ui-beacon-insert'      a status dot, pulsing while live, else still
;;   `romacs-ui-flash'              a one-shot wash over existing text
;;   `romacs-ui-floating-badge'     a glass card with a mark, a rule and text
;;
;; Each anchors on a character it inserted (a block it marks with the text
;; property `romacs-ui-motion'), never on a stretch: the GPU finds the
;; block by that character.  The inserted text is the still frame a
;; display without a GPU shows: an `R', a row of `─', a `●'.  A buffer
;; redrawn from scratch loses the block, and its animation draws nothing
;; until the block is inserted again under the same ID.  An animation
;; stops with its buffer.

;;; Code:

(require 'cl-lib)
(require 'romacs-animate)
(require 'romacs-ui)

(defvar romacs-popup-look)
(declare-function romacs-popup-show "romacs-popup" (kind buffer &rest args))
(declare-function romacs-popup-hide "romacs-popup" (buffer))
(declare-function romacs-layer-workspace-window "romacs-layer" (&optional frame))
(declare-function romacs-layer-root-frame "romacs-layer" (&optional frame-or-window))

(defconst romacs-ui-motion--blank ?⠀
  "The still frame's filler: a blank braille cell, a character the display
draws as a glyph, unlike a space, so a block can start on one.")

(defvar-local romacs-ui-motion--epochs nil
  "This buffer's animations' epochs, an alist (ID . EPOCH): a new one
restarts the motion of a one-shot sweep or flash.")

(defun romacs-ui-motion-epoch (id)
  "Animation ID's epoch in the current buffer, 1 until it is bumped."
  (or (alist-get id romacs-ui-motion--epochs nil nil #'equal) 1))

(defun romacs-ui-motion--bump (id)
  "Start animation ID's motion over: its epoch, in its buffer, plus one."
  (when-let* ((buffer (romacs-animate-buffer id)))
    (with-current-buffer buffer
      (setf (alist-get id romacs-ui-motion--epochs nil nil #'equal) (1+ (romacs-ui-motion-epoch id))))
    (romacs-animate-refresh id)))

(defun romacs-ui-motion--face (face default)
  "FACE when it is a face symbol, else DEFAULT: the display takes symbols."
  (if (and face (symbolp face) (facep face)) face default))

(defun romacs-ui-motion--anchored-p (marker id)
  "Whether the block ID inserted still starts at MARKER."
  (and (marker-buffer marker) (equal (get-text-property marker 'romacs-ui-motion) id)))

(defun romacs-ui-motion-start (id marker cols rows kind-fn &optional anchor-fn)
  "Animate ID over the COLS by ROWS block starting at MARKER, its kind
what KIND-FN returns for an epoch (see `romacs-animate-start').  The
block shows while ANCHOR-FN, given MARKER, says so: by default while the
text there is still the block ID inserted (`romacs-ui-motion--anchored-p')."
  (let ((anchored (or anchor-fn (lambda (m) (romacs-ui-motion--anchored-p m id)))))
    (romacs-animate-start
     id (marker-buffer marker) 30 #'ignore
     (lambda (_window)
       (when (funcall anchored marker)
         (list :start (marker-position marker) :cols cols :rows rows
               :kind (funcall kind-fn (romacs-ui-motion-epoch id))))))))

(defun romacs-ui-motion-stop (id)
  "Stop animation ID and forget its epoch."
  (when-let* ((buffer (romacs-animate-buffer id)))
    (with-current-buffer buffer
      (setq romacs-ui-motion--epochs (cl-remove id romacs-ui-motion--epochs :key #'car :test #'equal))))
  (romacs-animate-stop id))

(defun romacs-ui-motion--insert-block (id text)
  "Insert TEXT at point marked as ID's block; return a marker at its start."
  (let ((start (point)))
    (insert (propertize text 'romacs-ui-motion id))
    (copy-marker start t)))

;;;; The mark

(defun romacs-ui-mark-text (cols rows)
  "The mark's still frame: ROWS lines of COLS blank cells, an `R' at
their centre, lines after the first indented to the current column."
  (let ((indent (make-string (current-column) ?\s))
        (centre (cons (/ (1- rows) 2) (/ (1- cols) 2))))
    (mapconcat (lambda (row)
                 (apply #'string (mapcar (lambda (col) (if (equal (cons row col) centre) ?R romacs-ui-motion--blank))
                                         (number-sequence 0 (1- cols)))))
               (number-sequence 0 (1- rows))
               (concat "\n" indent))))

(cl-defun romacs-ui-mark-insert (id &key (style 'glitch) (cols 3) (rows 2) face accent-face)
  "Insert the Romacs mark at point as animation ID and start it.
STYLE is `glitch', `fade' or `spin'.  The block is COLS by ROWS cells (3
by 2 by default; 2 by 1 fits a floating card's line), lines after the
first starting at point's column; its still frame is an `R' in FACE
\(`romacs-ui-mark' by default) at its centre.  ACCENT-FACE, by default
`romacs-ui-mark-accent', colours the glints.  Return ID."
  (let* ((face (romacs-ui-motion--face face 'romacs-ui-mark))
         (accent (romacs-ui-motion--face accent-face 'romacs-ui-mark-accent))
         (text (romacs-ui-mark-text cols rows)))
    (add-face-text-property 0 (length text) face t text)
    (romacs-ui-motion-start id (romacs-ui-motion--insert-block id text) cols rows
                            (lambda (epoch) (list 'mark style epoch face accent)))
    id))

;;;; Rule sweep, beacon

(defun romacs-ui-motion--room ()
  "The columns from point to the edge of the window showing this buffer."
  (let ((window (or (get-buffer-window (current-buffer) t) (selected-window))))
    (max 1 (- (window-body-width window) (current-column) 1))))

(cl-defun romacs-ui-rule-sweep-insert (id &key cols face accent-face looping)
  "Insert COLS `─' (by default to the window's edge) at point as animation
ID, a rule in FACE (`romacs-ui-rule') a band of ACCENT-FACE light
\(`romacs-ui-rule-accent') runs along: once, or over and over when
LOOPING.  `romacs-ui-rule-sweep-trigger' runs a one-shot one again.  Return ID."
  (let* ((cols (or cols (romacs-ui-motion--room)))
         (face (romacs-ui-motion--face face 'romacs-ui-rule))
         (accent (romacs-ui-motion--face accent-face 'romacs-ui-rule-accent))
         (marker (romacs-ui-motion--insert-block id (propertize (make-string cols ?─) 'face face))))
    (romacs-ui-motion-start id marker cols 1
                            (lambda (epoch) (list 'rule-sweep epoch face accent (and looping t))))
    id))

(defun romacs-ui-rule-sweep-trigger (id)
  "Run sweep ID's band of light along its rule again, from the start."
  (romacs-ui-motion--bump id))

(cl-defun romacs-ui-beacon-insert (id &key face still)
  "Insert a `●' at point as animation ID, a dot pulsing in FACE
\(`romacs-ui-beacon' by default): a live state's.  STILL makes it the
same GPU dot at rest, never pulsing, for a settled or idle state; it asks
for no frames.  Return ID."
  (let ((face (romacs-ui-motion--face face 'romacs-ui-beacon)))
    (romacs-ui-motion-start id (romacs-ui-motion--insert-block id (propertize "●" 'face face)) 1 1
                            (lambda (epoch) (list 'beacon epoch face)))
    (when still (romacs-animate-pause id))
    id))

;;;; Flash

(defvar romacs-ui-motion--flash-count 0
  "Flashes started so far in any buffer: each flash's epoch, never reused,
so a cleanup bound to one flash never matches a later one.")

(defvar-local romacs-ui-motion--flash-timer nil
  "The timer that forgets this buffer's flash once it settles.")

(defun romacs-ui-motion--extent (start end)
  "The (COLS . ROWS) block from START over the text up to END."
  (save-excursion
    (goto-char start)
    (let ((from (current-column)) (cols 1) (rows 1))
      (while (progn (goto-char (min end (line-end-position)))
                    (setq cols (max cols (- (current-column) from)))
                    (and (< (point) end) (zerop (forward-line 1)) (< (point) end)))
        (setq rows (1+ rows)))
      (cons cols rows))))

(defun romacs-ui-motion--settle (id buffer epoch)
  "Stop flash ID in BUFFER when it is still the flash of EPOCH."
  (when (and (buffer-live-p buffer) (eq (romacs-animate-buffer id) buffer)
             (= epoch (with-current-buffer buffer (romacs-ui-motion-epoch id))))
    (with-current-buffer buffer (setq romacs-ui-motion--flash-timer nil))
    (romacs-ui-motion-stop id)))

(defun romacs-ui-motion--schedule-settle (id epoch seconds)
  "Forget flash ID of EPOCH in the current buffer after SECONDS, in place
of the cleanup of the flash it replaced; or when the buffer's major mode
changes, which clears the timer and epoch this buffer keeps."
  (when (timerp romacs-ui-motion--flash-timer)
    (cancel-timer romacs-ui-motion--flash-timer))
  (add-hook 'change-major-mode-hook #'romacs-ui-motion--forget-flash nil t)
  (setq romacs-ui-motion--flash-timer
        (run-at-time seconds nil #'romacs-ui-motion--settle id (current-buffer) epoch)))

(defun romacs-ui-motion--forget-flash ()
  "Cancel this buffer's flash cleanup and stop its flash, before a new
major mode clears the locals that track them."
  (when (timerp romacs-ui-motion--flash-timer)
    (cancel-timer romacs-ui-motion--flash-timer))
  (setq romacs-ui-motion--flash-timer nil)
  (let ((id (list 'romacs-ui-flash (current-buffer))))
    (when (romacs-animate-buffer id) (romacs-ui-motion-stop id))))

(cl-defun romacs-ui-flash (start end &key face (duration-ms 240))
  "Wash the text from START to END in FACE (`romacs-ui-flash') once, over
DURATION-MS milliseconds, drawn by the GPU over the text where it is.
A buffer has one flash and one cleanup: a new flash replaces the last
and its cleanup, and is forgotten once it settles.  Return the flash's
animation ID."
  (let* ((id (list 'romacs-ui-flash (current-buffer)))
         (face (romacs-ui-motion--face face 'romacs-ui-flash))
         (extent (romacs-ui-motion--extent start (max start end)))
         (epoch (cl-incf romacs-ui-motion--flash-count)))
    (setf (alist-get id romacs-ui-motion--epochs nil nil #'equal) epoch)
    (romacs-ui-motion-start id (copy-marker start) (car extent) (cdr extent)
                            (lambda (e) (list 'flash e face duration-ms))
                            (lambda (marker) (marker-buffer marker)))
    (romacs-ui-motion--schedule-settle id epoch (+ 0.25 (/ duration-ms 1000.0)))
    id))

;;;; Floating badge

(defconst romacs-ui-badge-buffer " *romacs-ui-badge*"
  "The buffer the floating badge shows.")

(defun romacs-ui-motion--badge-fill (title body style width)
  "Fill the badge's buffer: the mark in STYLE and TITLE, a rule WIDTH wide, BODY."
  (let ((inhibit-read-only t))
    (erase-buffer)
    (setq-local mode-line-format nil header-line-format nil cursor-type nil truncate-lines t)
    (romacs-ui-mark-insert 'romacs-ui-badge :style style :cols 2 :rows 1)
    (insert " " (propertize title 'face 'romacs-ui-section-heading) "\n"
            (romacs-ui-rule :width width) "\n")
    (when body (insert (propertize body 'face 'romacs-ui-rule-label)))
    (goto-char (point-min))))

(defun romacs-ui-motion--badge-anchor (columns)
  "The top left, in pixels, of a card COLUMNS wide at the workspace
window's top right."
  (let* ((window (romacs-layer-workspace-window))
         (root (romacs-layer-root-frame))
         (padding (or (plist-get (alist-get 'card romacs-popup-look) :padding) 12))
         (edges (window-edges window t nil t)))
    (cons (max 0 (- (nth 2 edges) 16 (* columns (frame-char-width root)) (* 2 padding)))
          (+ (nth 1 edges) 16))))

(cl-defun romacs-ui-floating-badge (title &key body (style 'glitch) (width 28))
  "Show TITLE in a compact glass card at the workspace window's top
right: the Romacs mark animated in STYLE (`glitch', `fade' or `spin')
before it, a crisp rule WIDTH columns wide below, then BODY, muted, on
lifted glass (`romacs-ui-motion--badge-face').  The card eases in as a
floating layer.  On a display without frames (batch)
only its buffer is filled.  Return the buffer."
  (let ((buffer (get-buffer-create romacs-ui-badge-buffer))
        (lines (if body (+ 2 (length (split-string body "\n"))) 2)))
    (with-current-buffer buffer (romacs-ui-motion--badge-fill title body style width))
    (when (and (display-graphic-p) (not noninteractive) (require 'romacs-popup nil t))
      (romacs-popup-show 'card buffer :anchor (romacs-ui-motion--badge-anchor (1+ width))
                         :columns (1+ width) :lines lines :face (romacs-ui-motion--badge-face)))
    buffer))

(defun romacs-ui-motion--badge-face ()
  "The badge card's surface: the floating inputs' lifted glass, lighter
than a light theme's background and lifted from a dark one's, else the
popups' own."
  (if (or (facep 'romacs-input-surface) (require 'romacs-input-core nil t)) 'romacs-input-surface 'romacs-popup))

(defun romacs-ui-floating-badge-hide ()
  "Hide the floating badge, if it shows."
  (when (and (get-buffer romacs-ui-badge-buffer) (fboundp 'romacs-popup-hide))
    (romacs-popup-hide romacs-ui-badge-buffer)))

(defun romacs-ui-floating-badge-visible-p ()
  "Whether the floating badge shows."
  (when-let* ((buffer (get-buffer romacs-ui-badge-buffer)))
    (cl-some (lambda (window) (frame-visible-p (window-frame window)))
              (get-buffer-window-list buffer nil t))))

(provide 'romacs-ui-motion)
;;; romacs-ui-motion.el ends here

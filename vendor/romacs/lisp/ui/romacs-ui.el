;;; romacs-ui.el --- Shared in-buffer UI kit: rules, pills, chips, callouts  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Pure formatters every Romacs view shares, each returning a propertized
;; string in the kit's theme-derived faces (lisp/ui/romacs-ui-faces.el):
;;
;;   `romacs-ui-rule'             crisp GPU midline rules, labelled or not
;;   `romacs-ui-pill'             a lifted glass pill
;;   `romacs-ui-chip'             a compact chip in a 1px inset box
;;   `romacs-ui-fit-chips'        chips fitted to a width, overflow as +N
;;   `romacs-ui-hue-face'         a stable hue of the Oklch wheel for a key
;;   `romacs-ui-kv-block'         aligned key-value header lines
;;   `romacs-ui-section-heading'  chevron, icon, title, count, trailing rule
;;   `romacs-ui-callout'          a tinted band with a continuous left rail
;;   `romacs-ui-state-slots'      fixed two-column state glyphs
;;
;; A rule is a `(space ... :rule STYLE)' stretch the GPU draws as a
;; pixel-snapped 1px line in its face's foreground (STYLE `hairline',
;; `accent', `double' or `dashed').  Under a rule of a fixed width are as
;; many box-drawing characters, what copying the buffer shows; under one
;; reaching an edge, one space.  A callout's rail is `(space :width 1
;; :rule rail)' on a graphic display: a 3px bar the row's full height, so
;; the rails of its lines meet as one; its text, and batch's, is `▌'.
;; Animated marks, sweeps, beacons and flashes are lisp/ui/romacs-ui-motion.el's.
;;
;; The kit is a mechanism: it never requires a domain package.

;;; Code:

(require 'cl-lib)
(require 'romacs-ui-faces)
(require 'romacs-icons)

;;;; Rules

(defconst romacs-ui-rule-styles
  '((hairline . ?─) (accent . ?━) (double . ?═) (dashed . ?╌))
  "Rule styles the GPU draws, each with the character its text shows.")

(defun romacs-ui--rule-run (style face extent &optional cols)
  "Text in FACE displayed as a stretch of EXTENT (`:width N' or
`:align-to X', a plist) carrying a STYLE rule: COLS rule characters of
STYLE for a rule of a fixed width, else one space, as a rule to an edge
covers whatever width it reaches."
  (propertize (if cols (make-string cols (alist-get style romacs-ui-rule-styles ?─)) " ")
              'face face 'display `(space ,@extent :rule ,style)))

(defun romacs-ui--muted (text face)
  "TEXT with FACE under its own faces."
  (let ((text (copy-sequence text)))
    (add-face-text-property 0 (length text) face t text)
    text))

(defun romacs-ui--rule-tail (style face align-to width meta)
  "The rule run that ends a rule: to ALIGN-TO, else to column WIDTH, else
to the right edge, leaving room for META's width and the space before it."
  (let* ((room (if meta (1+ (string-width meta)) 0))
         (target (cond (align-to (if (> room 0) `(- ,align-to ,room) align-to))
                       (width (- width room))
                       (t (if (> room 0) `(- right ,room) 'right)))))
    (romacs-ui--rule-run style face (list :align-to target))))

(cl-defun romacs-ui-rule (&key label meta (style 'hairline) face align-to width)
  "A rule as a propertized string the GPU draws as a crisp 1px midline.
STYLE is `hairline' (the default), `accent', `double' or `dashed'; FACE,
by default `romacs-ui-rule' (`romacs-ui-rule-accent' for `accent'), gives
its colour.  Plain, it spans the text area: WIDTH columns when given,
else to the right edge.  ALIGN-TO, a `:align-to' position such as `right'
or a column, makes it a trailing rule after text already on the line.
LABEL makes it `── LABEL ─────', and META, right-aligned text, ends it."
  (let ((face (or face (if (eq style 'accent) 'romacs-ui-rule-accent 'romacs-ui-rule)))
        (meta (and meta (romacs-ui--muted meta 'romacs-ui-rule-label))))
    (concat
     (cond (label (concat (romacs-ui--rule-run style face '(:width 2) 2) " "
                          (romacs-ui--muted label 'romacs-ui-rule-label) " "
                          (romacs-ui--rule-tail style face align-to width meta)))
           ((or align-to meta) (romacs-ui--rule-tail style face align-to width meta))
           (width (romacs-ui--rule-run style face (list :width width) width))
           (t (romacs-ui--rule-run style face '(:width text))))
     (if meta (concat " " meta) ""))))

;;;; Pills and chips

(defun romacs-ui--icon (icon &optional face)
  "ICON and a space: a string as it is, a role symbol through `romacs-icon'
in FACE; the empty string for nil or a role with no icon here."
  (let ((glyph (cond ((stringp icon) icon)
                     ((and icon (symbolp icon)) (romacs-icon icon face)))))
    (if (and glyph (not (string-empty-p glyph))) (concat glyph " ") "")))

(defun romacs-ui--badge (text icon face)
  "TEXT padded by a space each side after ICON, FACE under its own faces."
  (romacs-ui--muted (concat " " (romacs-ui--icon icon) text " ") face))

(cl-defun romacs-ui-pill (text &key tone icon face)
  "TEXT as a lifted glass pill, with ICON (a string or a `romacs-icon'
role) before it.  TONE, one of `romacs-ui-tones', colours its text;
FACE, when given, replaces the tone's face.  TEXT's own faces win."
  (romacs-ui--badge text icon (or face (if tone (romacs-ui-faces--tone-face 'pill tone) 'romacs-ui-pill))))

(cl-defun romacs-ui-chip (text &key tone icon face)
  "TEXT as a compact chip in a 1px inset hairline box, with ICON (a string
or a `romacs-icon' role) before it.  TONE, one of `romacs-ui-tones',
colours text and box; FACE, when given, replaces the tone's face."
  (romacs-ui--badge text icon (or face (if tone (romacs-ui-faces--tone-face 'chip tone) 'romacs-ui-chip))))

(defun romacs-ui-fit-chips (chips room)
  "Join CHIPS, strings, within ROOM columns, collapsing the overflow into
a `+N ' count; all of them when ROOM is nil or they fit."
  (if (or (null chips) (null room) (<= (apply #'+ (mapcar #'string-width chips)) room))
      (apply #'concat chips)
    (let ((kept nil) (used 0) (limit (- room 4)))
      (while (and chips (<= (+ used (string-width (car chips))) limit))
        (setq used (+ used (string-width (car chips))))
        (push (pop chips) kept))
      (concat (apply #'concat (nreverse kept))
              (if chips (propertize (format "+%d " (length chips)) 'face 'romacs-ui-rule-label) "")))))

(defun romacs-ui-hue-face (key)
  "The face of `romacs-ui-hue-faces' KEY always gets: by its hash."
  (aref romacs-ui-hue-faces (mod (sxhash-equal key) (length romacs-ui-hue-faces))))

;;;; Structure

(cl-defun romacs-ui-kv-block (rows &key label-width)
  "ROWS, ((LABEL . VALUE) ...), as aligned header lines: each LABEL in
`romacs-ui-kv-label' padded to LABEL-WIDTH columns (by default the widest
label's and two), then VALUE.  A row whose VALUE is nil or empty is left out."
  (let* ((rows (cl-remove-if (lambda (row) (or (null (cdr row)) (equal (cdr row) ""))) rows))
         (width (or label-width (+ 2 (apply #'max 0 (mapcar (lambda (row) (string-width (car row))) rows))))))
    (mapconcat (lambda (row)
                 (concat (propertize (truncate-string-to-width (car row) width nil ?\s) 'face 'romacs-ui-kv-label)
                         (cdr row) "\n"))
               rows "")))

(cl-defun romacs-ui-section-heading (title &key icon count open meta rule)
  "A section heading line: a `▾' chevron when OPEN, else `▸', ICON (a
string or a `romacs-icon' role), TITLE in `romacs-ui-section-heading', COUNT
in a muted pill, META muted after it, and with RULE a trailing hairline to
the right edge (RULE t) or to RULE, an `:align-to' position.  Its line has
no newline: `romacs-sections-insert' takes it as a heading."
  (concat (propertize (if open "▾" "▸") 'face 'romacs-ui-rule-label) " "
          (romacs-ui--icon icon 'romacs-ui-section-heading)
          (propertize title 'face 'romacs-ui-section-heading)
          (if count (concat " " (romacs-ui-pill (format "%s" count) :tone 'muted)) "")
          (if meta (concat "  " (romacs-ui--muted meta 'romacs-ui-rule-label)) "")
          (if rule (concat " " (romacs-ui-rule :align-to (if (eq rule t) 'right rule))) "")))

(defun romacs-ui--rail (face)
  "A callout line's rail in FACE: `▌', which a graphic display draws as a
crisp 3px bar the row's full height (`(space :width 1 :rule rail)'), so
rails on lines one under another meet with no notch."
  (if (display-graphic-p)
      (propertize "▌" 'face face 'display '(space :width 1 :rule rail))
    (propertize "▌" 'face face)))

(cl-defun romacs-ui-callout (text &key (tone 'info) title)
  "TEXT as a callout: each line on a band tinted toward TONE (one of
`romacs-ui-callout-tones'), after a rail in TONE's colour
\(`romacs-ui--rail'); TITLE, bold in that colour, as its first line.
Lines end in newlines; the band extends to the window's edge."
  (let ((band (romacs-ui-faces--tone-face 'callout tone))
        (rail (romacs-ui-faces--tone-face 'callout-rail tone)))
    (mapconcat (lambda (line)
                 (romacs-ui--muted (concat (romacs-ui--rail rail) " " line "\n") band))
               (append (and title (list (propertize title 'face rail))) (split-string text "\n"))
               "")))

(defun romacs-ui-state-slots (glyphs)
  "Lay GLYPHS (strings or nil) in fixed two-column slots from column 1.
An empty slot uses two plain spaces so unmarked rows stay on the native
fast path."
  (let ((col 1) (out (list " ")))
    (dolist (glyph glyphs)
      (setq col (+ col 2))
      (push (if glyph
                (concat glyph (propertize " " 'display `(space :align-to ,col)))
              "  ")
            out))
    (apply #'concat (nreverse out))))

(provide 'romacs-ui)
;;; romacs-ui.el ends here

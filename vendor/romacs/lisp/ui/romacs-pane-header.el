;;; romacs-pane-header.el --- Each pane's header: configuration as data  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Every pane of the root frame shows a header in its tab-line slot: its
;; buffer's tab (name, state, mode) and the segments
;; `romacs-pane-header-segments' lists.  Rust renders and paints them
;; (crates/romacs-vm/src/pane_header/, ledger/divergences
;; VM2-PANE-HEADER); this file holds their configuration as data, the
;; faces, what a click on one does, and the edges where GNU Lisp
;; changes what a segment shows (Flymake, isearch, repeat).
;;
;; `romacs-pane-header-style' is the look: `pill', `strip', or `none',
;; where no header shows and each window's mode line shows the same
;; segments instead.  A buffer chooses with `romacs-pane-header'.

;;; Code:

(require 'cl-lib)
(require 'romacs-theme)
(require 'romacs-faces)
(require 'romacs-ui-faces)
(declare-function romacs--pane-header-text "crates/romacs-vm/src/prims/bars.rs" ())
(declare-function romacs-chrome-apply "romacs-chrome" (&rest _))
(declare-function romacs-icon "romacs-icons" (name &optional face))
(declare-function romacs-icons-for-mode "romacs-icons" (mode))
(declare-function flymake-diagnostics "flymake" (&optional beg end))
(declare-function flymake-diagnostic-type "flymake" (diag))
(declare-function flymake--severity "flymake" (type))
(declare-function flymake--state-foreign-diags "flymake" (state))
(declare-function flymake--diag-overlay "flymake" (diag))
(declare-function vc-root-dir "vc")
(defvar isearch-lazy-count-current)
(defvar isearch-lazy-count-total)
(defvar romacs-chrome-faces-functions)
(defvar romacs-chrome--last-dim)
(defvar romacs-classic-chrome)
(defvar ruler-mode)

(defgroup romacs-pane-header nil
  "The header each pane shows."
  :group 'mode-line :prefix "romacs-pane-header-")

;; The status bar's names, before the options they now name.
(define-obsolete-variable-alias 'romacs-status-bar-segments 'romacs-pane-header-segments "0.1.2")
(define-obsolete-variable-alias 'romacs-status-bar-name-width 'romacs-pane-header-name-width "0.1.2")
(define-obsolete-variable-alias 'romacs-mode-line-repeat 'romacs-pane-header-repeat "0.1.2")

;;;; Faces

(defface romacs-pane-header '((t :inherit default))
  "The focused pane's header in the `pill' style: its ground.")
(defface romacs-pane-header-inactive '((t :inherit default))
  "Another pane's header in the `pill' style: its ground.")
(defface romacs-pane-header-sub '((t :inherit default))
  "The focused pane's stacked header line under its pane header.")
(defface romacs-pane-header-sub-inactive '((t :inherit shadow))
  "Another pane's stacked header line under its pane header.")
(defface romacs-pane-header-tab '((t :inherit bold))
  "The focused pane's buffer name; in the `pill' style its background is the tab's.")
(defface romacs-pane-header-tab-inactive '((t :inherit shadow))
  "Another pane's buffer name; in the `pill' style its background is the tab's.")
(defface romacs-pane-header-float '((t :inherit romacs-pane-header-tab-inactive))
  "An unfocused floating pane header pill: its opaque surface and buffer name.")
(defface romacs-pane-header-float-border '((t :inherit shadow))
  "The 1px outline around a floating pane header pill: its foreground.")
(defface romacs-pane-header-icon '((t :inherit shadow))
  "The focused pane's mode icon: calm, its colour left to real badges.")
(defface romacs-pane-header-icon-inactive '((t :inherit shadow))
  "Another pane's mode icon.")
(defface romacs-pane-header-dim '((t :inherit shadow))
  "Secondary header text: the mode name, the read-only and narrowing glyphs.")
(defface romacs-pane-header-dim-inactive '((t :inherit shadow))
  "Another pane's secondary header text, quieter than its buffer's name.")
(defface romacs-pane-header-modified '((t :inherit warning))
  "The modified glyph: a warning amber.")
(defface romacs-pane-header-modified-inactive '((t :inherit warning))
  "Another pane's modified glyph: a softer amber.")
(defface romacs-pane-header-state '((t :inherit bold))
  "An editor state (macro, overwrite, recursive edit).")
(defface romacs-pane-header-state-pill '((t))
  "The pill an editor state shows on.")
(defface romacs-pane-header-error '((t :inherit error))
  "An error count or state.")
(defface romacs-pane-header-warning '((t :inherit warning))
  "A warning count or state.")
(defface romacs-pane-header-info '((t :inherit success))
  "An informational count.")
(defface romacs-pane-header-ok '((t :inherit success))
  "A good state.")

(defun romacs-pane-header--hex (face &optional background)
  "FACE's foreground, or BACKGROUND when non-nil, as #rrggbb, or nil."
  (romacs-color-hex (if background (face-background face nil t) (face-foreground face nil t))))

(defun romacs-pane-header--dimmed-contrast (fg ground canvas dim)
  "FG's contrast on GROUND once pane dim DIM blends both toward CANVAS.
The renderer blends in linear light, so luminance blends linearly."
  (let* ((c (romacs-color-luminance canvas))
         (a (+ (* (- 1 dim) (romacs-color-luminance fg)) (* dim c)))
         (b (+ (* (- 1 dim) (romacs-color-luminance ground)) (* dim c))))
    (/ (+ (max a b) 0.05) (+ (min a b) 0.05))))

(defun romacs-pane-header--floor (color grounds canvas dim &optional minimum after)
  "COLOR floored to read at MINIMUM (4.5:1 by default) on each of GROUNDS,
and at AFTER (MINIMUM by default) once pane dim DIM blends it and them
toward CANVAS; the closest it comes when no colour does."
  (when (and color grounds canvas)
    (let* ((minimum (or minimum 4.5)) (after (or after minimum)) out)
      (while (progn (setq out (romacs-color-floor-on color grounds minimum))
                    (and (< minimum 21)
                         (cl-some (lambda (g) (< (romacs-pane-header--dimmed-contrast out g canvas dim) after)) grounds)))
        (setq minimum (+ minimum 0.25)))
      out)))

(defun romacs-pane-header--chroma (colour)
  "COLOUR's Oklab chroma."
  (let ((lab (romacs-color-oklab colour))) (sqrt (+ (expt (nth 1 lab) 2) (expt (nth 2 lab) 2)))))

(defconst romacs-pane-header--grey 0.035
  "The chroma at or under which a colour reads as a grey, as
`romacs-ui-faces--hue' has it.")

(defun romacs-pane-header--hued (color grounds canvas dim &optional minimum after)
  "COLOR floored as `romacs-pane-header--floor' does, its hue kept: where
that drains it to a grey or white (no colour of its hue reads at 4.5:1
on a low-contrast theme), the colour of its hue and chroma, still a
colour in sRGB, that reads best there."
  (let ((out (romacs-pane-header--floor color grounds canvas dim minimum after)))
    (if (or (null out) (> (romacs-pane-header--chroma out) romacs-pane-header--grey)) out
      (let ((lch (romacs-color--lch color)) (best out) (score nil))
        (dotimes (i 101)
          (let ((try (romacs-color-from-oklab (romacs-color--oklch (/ i 100.0) (nth 1 lch) (nth 2 lch)))))
            (when (> (romacs-pane-header--chroma try) romacs-pane-header--grey)
              (let ((worst (apply #'min (mapcar (lambda (g) (romacs-pane-header--dimmed-contrast try g canvas dim)) grounds))))
                (when (or (null score) (> worst score)) (setq best try score worst))))))
        best))))

(defun romacs-pane-header--muted (colour ground contrast)
  "COLOUR darkened, its hue and chroma kept as far as sRGB allows, until
it reads at CONTRAST on GROUND, a dark one; COLOUR where it reads no
brighter already."
  (if (<= (romacs-color-contrast colour ground) contrast) colour
    (let ((low -1.0) (high 0.0))
      (dotimes (_ 12)
        (let ((mid (/ (+ low high) 2)))
          (if (< (romacs-color-contrast (romacs-color-lift colour mid) ground) contrast)
              (setq low mid)
            (setq high mid))))
      (romacs-color-lift colour high))))

(defvar romacs-pane-header-style)

(defun romacs-pane-header--light-p (bg)
  "Whether BG, #rrggbb, is a light background."
  (> (car (romacs-color-oklab bg)) 0.5))

(defun romacs-pane-header--grounds (colours)
  "The backgrounds header text shows on for COLOURS' :style, a plist:
:active, the focused pane's (a `pill' header's frame and tab, a `strip'
header's strip); :inactive, another pane's; :shared, both's, where the
counts and states show (the frame, both strips).  A mode line's (`none')
are its mode lines, all three."
  (let ((bg (plist-get colours :bg)) (strips (plist-get colours :strips)))
    (pcase (plist-get colours :style)
      ('none (let ((lines (delete-dups (copy-sequence (plist-get colours :mode-lines)))))
               (list :active lines :inactive lines :shared lines)))
      ('strip (list :active (list (nth 0 strips)) :inactive (list (nth 1 strips)) :shared (delete-dups (copy-sequence strips))))
      (_ (list :active (list bg (plist-get colours :surface)) :inactive (list bg (plist-get colours :surface-inactive))
               :shared (list bg))))))

(defun romacs-pane-header--own-background (face)
  "FACE's background where a theme or the user gave it a spec, as #rrggbb;
else nil, the derived one standing."
  (and (or (get face 'theme-face) (get face 'face-modified))
       (romacs-pane-header--hex face t)))

(defun romacs-pane-header-colours ()
  "The theme's colours `romacs-pane-header-faces-derive' takes, from its faces."
  (let ((bg (romacs-pane-header--hex 'default t)) (fg (romacs-pane-header--hex 'default)))
    ;; Classic chrome shows GNU's mode lines, the segments spliced in.
    (list :style (if (bound-and-true-p romacs-classic-chrome) 'none romacs-pane-header-style)
          :bg bg :fg fg
          ;; A mode line with no background of its own shows the frame's.
          :mode-lines (list (or (romacs-pane-header--hex 'mode-line-active t) bg)
                            (or (romacs-pane-header--hex 'mode-line-inactive t) bg))
          ;; A strip a theme or the user coloured: its text floors on that.
          :strips (list (romacs-pane-header--own-background 'romacs-pane-header-strip)
                        (romacs-pane-header--own-background 'romacs-pane-header-strip-inactive))
          :accent (or (romacs-pane-header--hex 'romacs-pane-focus) fg)
          :dim (or (bound-and-true-p romacs-chrome--last-dim) 0.0)
          :muted (romacs-pane-header--hex 'shadow) :warning (romacs-pane-header--hex 'warning)
          :error (romacs-pane-header--hex 'error) :success (romacs-pane-header--hex 'success))))

(defun romacs-pane-header--surfaces (colours)
  "COLOURS with the grounds the headers stand on, banded off the
background (`romacs-color-band'): :surface, the focused pane's tab, a
clear lift toward the text tinted with the accent; :surface-inactive,
another pane's, a neutral step under half that, so the headers alone
tell which pane is focused; :strips, the `strip' style's active and
inactive bands, low in chroma whatever the mode line's tint, unless
COLOURS gives either; and
:rule, a whisper of a hairline (1.6:1, as `romacs-ui-rule')."
  (let* ((bg (plist-get colours :bg)) (fg (plist-get colours :fg))
         (light (romacs-pane-header--light-p bg))
         (band (lambda (contrast fallback &optional toward)
                 (or (romacs-color-band bg (or toward fg) contrast) (romacs-color-mix bg fg fallback))))
         (given (plist-get colours :strips)))
    (append (list :surface (funcall band (if light 1.4 1.5) 0.14 (romacs-color-mix fg (plist-get colours :accent) 0.35))
                  :surface-inactive (funcall band (if light 1.15 1.2) 0.06)
                  :strips (list (or (nth 0 given) (funcall band 1.3 0.12)) (or (nth 1 given) (funcall band 1.15 0.06)))
                  :rule (funcall band 1.6 0.26))
            colours)))

(defun romacs-pane-header--sub-faces (bg muted accent dim)
  "Derived attributes for stacked column-header rows under a pane header:
pane background BG; the active label MUTED with a fifth of ACCENT, so a
table's column labels read as its structure, not its first row, at
5.0:1; the inactive one neutral, at 4.5:1 after DIM."
  `((romacs-pane-header-sub
     :background ,bg
     :foreground ,(romacs-pane-header--floor (if accent (romacs-color-mix muted accent 0.2) muted) (list bg) bg 0.0 5.0))
    (romacs-pane-header-sub-inactive
     :background ,bg :foreground ,(romacs-pane-header--floor (romacs-color-mix muted bg 0.2) (list bg) bg dim 4.5 4.5))))

(defun romacs-pane-header--float-faces (bg fg light dim)
  "Derived attributes for an unfocused floating pane header pill over BG:
a calm opaque surface banded off BG (1.12 when LIGHT, else 1.24), its
foreground floored to 5.5:1 (4.8:1 after pane dim DIM), and a 1px border
at 2.2:1 on the pill."
  (let* ((float-bg (or (romacs-color-band bg fg (if light 1.12 1.24))
                       (romacs-color-mix bg fg (if light 0.05 0.08))))
         (float-fg (romacs-pane-header--floor (romacs-color-mix fg float-bg 0.2) (list float-bg) bg dim 5.5 4.8))
         (border (romacs-color-floor-on (romacs-color-mix float-bg fg 0.30) (list float-bg) 2.2)))
    `((romacs-pane-header-float :background ,float-bg :foreground ,float-fg)
      (romacs-pane-header-float-border :foreground ,border))))

(defun romacs-pane-header-faces-derive (colours)
  "The header faces' attributes from COLOURS, a plist as
`romacs-pane-header-colours' gives: (FACE ATTRIBUTE VALUE...) each.  Every
foreground reads at 4.5:1 on each ground it shows on
\(`romacs-pane-header--grounds').  The focused pane is never dimmed, its
name read at 7:1, ahead of every other; another pane's name still reads
at 4.5:1 once pane dim blends it, and its details, the counts and the
states at 3:1 (an inactive pane's text, WCAG's incidental), so a light
theme's red and amber stay colours; on a dark theme, where pane dim
costs less, its details at 4.8:1 (4.3:1 dimmed).  Another pane's name
is a step brighter than its details, so it leads.  The states are kept
apart in hue (`romacs-ui-faces-states'): the modified dot a warning
amber on every theme, at 3:1 on its tab, a graphic's bar; another
pane's, on a dark theme, a muted amber near 3.8:1, never brighter than
the focused pane's."
  (when (and (plist-get colours :bg) (plist-get colours :fg))
    (let* ((colours (romacs-pane-header--surfaces (romacs-ui-faces-states colours)))
           (bg (plist-get colours :bg)) (fg (plist-get colours :fg))
           (strips (plist-get colours :strips)) (dim (plist-get colours :dim)) (accent (plist-get colours :accent))
           (muted (or (plist-get colours :muted) (romacs-color-mix fg bg 0.45)))
           ;; Amber even where no amber reaches the kit's bar for a warning.
           (warning (let ((theirs (plist-get colours :warning)))
                      (if (and theirs (> (romacs-pane-header--chroma theirs) romacs-pane-header--grey)) theirs
                        (romacs-ui-hue-colour 75 bg fg 4.5))))
           (light (romacs-pane-header--light-p bg))
           (grounds (romacs-pane-header--grounds colours))
           (active (plist-get grounds :active)) (inactive (plist-get grounds :inactive)) (shared (plist-get grounds :shared))
           ;; The focused pane's text, never dimmed.
           (lead (lambda (colour) (romacs-pane-header--floor colour active bg 0.0)))
           ;; Another pane's details, and the counts and states on either.
           (detail (lambda (colour) (romacs-pane-header--floor colour inactive bg dim 4.5 3.0)))
           (signal (lambda (colour) (romacs-pane-header--hued colour shared bg dim 4.5 3.0)))
           (quiet (funcall detail (romacs-color-mix muted bg 0.3)))
           ;; Lifted on a dark theme, the name still a step ahead.
           (details (if light quiet (romacs-pane-header--floor quiet inactive bg dim 4.8 4.3)))
           (lead-name (romacs-pane-header--floor fg active bg 0.0 7.0))
           ;; Another pane's name, between its details and the focused
           ;; pane's name, read once dimmed.
           (name (romacs-pane-header--floor (romacs-color-mix quiet lead-name 0.45) inactive bg dim))
           ;; Another pane's modified dot: on a dark theme muted toward its
           ;; tab, so it never outshines the focused pane's.
           (resting (let ((amber (romacs-color-chroma warning 0.8)))
                      (if light amber (romacs-pane-header--muted amber (car (last inactive)) 3.8)))))
      `((romacs-pane-header-tab :weight bold :background ,(plist-get colours :surface) :foreground ,lead-name)
        (romacs-pane-header-tab-inactive :background ,(plist-get colours :surface-inactive) :foreground ,name)
        (romacs-pane-header-icon :foreground ,(funcall lead (romacs-color-mix fg muted 0.5)))
        (romacs-pane-header-icon-inactive :foreground ,details)
        (romacs-pane-header-dim :foreground ,(funcall lead muted))
        (romacs-pane-header-dim-inactive :foreground ,details)
        (romacs-pane-header-modified :foreground ,(romacs-pane-header--hued warning active bg 0.0 3.0))
        (romacs-pane-header-modified-inactive
         :foreground ,(romacs-pane-header--hued resting inactive bg dim 3.0))
        (romacs-pane-header-state :weight bold :foreground ,(funcall signal accent))
        ;; The frame's colour on the accent, the accent moved until the pair reads.
        (romacs-pane-header-state-pill :background ,(romacs-pane-header--floor accent (list bg) bg dim) :foreground ,bg)
        (romacs-pane-header-error :foreground ,(funcall signal (plist-get colours :error)))
        (romacs-pane-header-warning :foreground ,(funcall signal warning))
        (romacs-pane-header-info :foreground ,(funcall signal (plist-get colours :success)))
        (romacs-pane-header-ok :foreground ,(funcall signal (plist-get colours :success)))
        (romacs-pane-header-rule :foreground ,(plist-get colours :rule))
        (romacs-pane-header-strip :background ,(nth 0 strips) :foreground ,(romacs-pane-header--floor fg (list (nth 0 strips)) bg 0.0))
        (romacs-pane-header-strip-inactive :background ,(nth 1 strips) :foreground ,name)
        ,@(append (romacs-pane-header--sub-faces bg muted accent dim) (romacs-pane-header--float-faces bg fg light dim))))))

(defun romacs-pane-header-refresh-faces (&rest _)
  "Give the header faces the theme's colours (`romacs-pane-header-faces-derive').
A theme's own spec for one still wins, as does one set by hand
\(`face-modified'); a display without colours keeps their inherited specs."
  (pcase-dolist (`(,face . ,attributes) (romacs-pane-header-faces-derive (romacs-pane-header-colours)))
    (let ((spec `((t ,@(cl-loop for (key value) on attributes by #'cddr when value append (list key value))))))
      (unless (or (get face 'face-modified) (equal spec (get face 'face-defface-spec)))
        (face-spec-set face spec 'face-defface-spec)))))

;;;; Segment state

(defvar romacs-pane-header--icons ["" "" "" "" "" "" ""]
  "The glyphs the headers show: narrow, modified, read-only, region,
record, overwrite and branch.")
(defvar romacs-pane-header--icon-epoch 0 "Bumped whenever `romacs-pane-header--icons' changes.")
(defvar-local romacs-pane-header--mode-icon "" "The current buffer's major mode glyph.")
(defvar romacs-pane-header--spec-epoch 0 "Bumped whenever the segment lists are rewired.")
(defvar romacs-pane-header--triggers (make-hash-table :test 'eq)
  "Each hook or variable a segment refreshes on: (KIND CALLBACK RUN...).")
(defvar romacs-pane-header-ignore-recursive-depth 0
  "Number of active internal recursive edits the `state' segment omits.")

(defun romacs-pane-header--glyph (name &optional face)
  "Icon NAME in FACE from `romacs-icon', or the empty string."
  (or (and (fboundp 'romacs-icon) (romacs-icon name face)) ""))

(defun romacs-pane-header--fire (trigger &optional event)
  "Run every refresher registered under TRIGGER with variable EVENT."
  (dolist (f (cddr (gethash trigger romacs-pane-header--triggers))) (funcall f event)))

(defun romacs-pane-header--refresh-mode-icon ()
  "Refresh `romacs-pane-header--mode-icon' in the current buffer."
  (let ((g (or (and (fboundp 'romacs-icons-for-mode) (romacs-icons-for-mode major-mode))
               (romacs-pane-header--glyph 'romacs 'romacs-pane-header-mark))))
    (setq romacs-pane-header--mode-icon (if (or (null g) (string-empty-p g)) "" (concat g " ")))))

(defun romacs-pane-header--refresh-icons (&rest _)
  "Refresh the cached glyphs and every buffer's mode glyph from `romacs-icon'.
The modified glyph is a bullet, which reads at any size; `*' in ASCII."
  (setq romacs-pane-header--icons
        (apply #'vector (mapcar (lambda (name)
                                  (if (eq name 'modified) (if (bound-and-true-p romacs-icons-ascii) "*" "•")
                                    (romacs-pane-header--glyph name)))
                                '(narrow modified read-only region record overwrite branch)))
        romacs-pane-header--icon-epoch (1+ romacs-pane-header--icon-epoch))
  (dolist (b (buffer-list)) (with-current-buffer b (romacs-pane-header--refresh-mode-icon)))
  (force-mode-line-update t))

(defun romacs-pane-header--on-var (_symbol _value _operation where)
  "Mark the headers showing WHERE, else all, stale: a watched variable changed."
  (if (buffer-live-p where) (with-current-buffer where (force-mode-line-update)) (force-mode-line-update t)))

(defun romacs-pane-header--on-icon-var (symbol value operation _where)
  "Refresh the cached glyphs with SYMBOL bound to VALUE by OPERATION."
  (when (memq operation '(set makunbound))
    (cl-progv (list symbol) (list (and (eq operation 'set) value)) (romacs-pane-header--refresh-icons))))

(defun romacs-pane-header--callback (trigger kind)
  "The hook function or variable watcher of TRIGGER, of KIND, that fires
its refreshers."
  (cond ((eq trigger 'window-buffer-change-functions)
         (lambda (wf) (dolist (w (if (framep wf) (window-list wf 'never) (list wf)))
                        (with-current-buffer (window-buffer w) (romacs-pane-header--fire trigger)))))
        ((eq kind 'hook) (lambda (&rest _) (romacs-pane-header--fire trigger)))
        (t (lambda (s v o w) (when (memq o '(set makunbound))
                               (romacs-pane-header--fire trigger (list w s (and (eq o 'set) v))))))))

(defun romacs-pane-header--register (trigger kind run)
  "Register refresher RUN under TRIGGER, of KIND (`hook' or `var')."
  (let ((record (gethash trigger romacs-pane-header--triggers)))
    (unless record
      (let ((callback (romacs-pane-header--callback trigger kind)))
        (if (eq kind 'hook) (add-hook trigger callback 90) (add-variable-watcher trigger callback))
        (setq record (puthash trigger (list kind callback) romacs-pane-header--triggers))))
    (push run (cddr record))))

(defun romacs-pane-header--evaluator (name fn var local)
  "A function of ALL that sets VAR to FN's value for segment NAME and marks
the headers stale when it changed: every buffer's when ALL or not LOCAL."
  (lambda (all)
    (let ((v (condition-case err (funcall fn) (error (message "Pane header `%s': %S" name err) nil))))
      (unless (equal-including-properties v (and (boundp var) (symbol-value var)))
        (set var v)
        (force-mode-line-update (or all (not local)))))))

(defun romacs-pane-header--runner (var eval1 local)
  "The refresher calling EVAL1 for VAR, LOCAL or global, on an EVENT
\(WHERE SYMBOL VALUE)."
  (lambda (&optional event)
    (pcase-let ((`(,w ,s ,val) event))
      (cond
       ((not local) (if s (cl-progv (list s) (list val) (funcall eval1 t)) (funcall eval1 t)))
       ((buffer-live-p w) (with-current-buffer w (cl-progv (list s) (list val) (funcall eval1 nil))))
       (s (dolist (b (buffer-list))
            (when (or (local-variable-p var b) (eq b (current-buffer)))
              (with-current-buffer b
                (if (local-variable-p s b) (funcall eval1 t) (cl-progv (list s) (list val) (funcall eval1 t)))))))
       (t (funcall eval1 nil))))))

(defun romacs-pane-header--wire-fn (name fn triggers local)
  "Wire `:function' segment NAME calling FN on TRIGGERS, per buffer when LOCAL."
  (let* ((var (intern (format "romacs-pane-header--seg-%s" name)))
         (run (romacs-pane-header--runner var (romacs-pane-header--evaluator name fn var local) local)))
    (unless (boundp var) (set-default var nil))
    (when local (make-variable-buffer-local var))
    (dolist (trigger (if local (cons 'after-change-major-mode-hook triggers) triggers))
      (romacs-pane-header--register
       trigger (if (string-match-p "-\\(?:hooks?\\|functions\\)\\'" (symbol-name trigger)) 'hook 'var) run))
    (if local (dolist (b (buffer-list)) (with-current-buffer b (funcall run))) (funcall run))))

(defun romacs-pane-header--wire-item (item)
  "Wire segment ITEM's `:var' and `:function' refreshers."
  (let* ((spec (cdr item)) (var (plist-get spec :var)) (fn (plist-get spec :function)))
    (when var
      (romacs-pane-header--register var 'var (lambda (&optional ev) (force-mode-line-update (or (null ev) (null (car ev)))))))
    (when fn
      (romacs-pane-header--wire-fn (car item) fn (plist-get spec :on)
                                   (if (plist-member spec :local) (plist-get spec :local) t)))))

(defun romacs-pane-header--sync-segments ()
  "Rewire the refreshers the segment lists name and bump their epoch."
  (maphash (lambda (k v) (funcall (if (eq (car v) 'hook) #'remove-hook #'remove-variable-watcher) k (cadr v)))
           romacs-pane-header--triggers)
  (clrhash romacs-pane-header--triggers)
  (when (bound-and-true-p romacs-pane-header-mode)
    (let (seen)
      (dolist (item (append (bound-and-true-p romacs-pane-header-segments)
                            (bound-and-true-p romacs-pane-header-inactive-segments)
                            (bound-and-true-p romacs-pane-header-float-segments)))
        (when (and (consp item) (not (memq (car item) seen)))
          (push (car item) seen)
          (romacs-pane-header--wire-item item)))))
  (setq romacs-pane-header--spec-epoch (1+ romacs-pane-header--spec-epoch))
  (force-mode-line-update t))

;;;; Segments

(defvar romacs-pane-header-repeat nil
  "The keys a pending repeat takes, as `romacs-popup-repeat-echo' sets them.")

(defun romacs-pane-header-repeat-text (map)
  "MAP's keys after the keyboard glyph, as the `repeat' segment shows them."
  (let (keys (g (romacs-pane-header--glyph 'keyboard)))
    (map-keymap (lambda (ev b) (when (and b (not (consp ev))) (push (key-description (vector ev)) keys))) map)
    (concat (unless (string-empty-p g) (concat g " ")) (string-join (nreverse keys) " ") " ")))

(defun romacs-pane-header--search ()
  "The active incremental search's match count, or nil."
  (when (and (bound-and-true-p isearch-mode) (natnump isearch-lazy-count-current)
             (natnump isearch-lazy-count-total) (> isearch-lazy-count-total 0))
    (let ((g (romacs-pane-header--glyph 'search 'romacs-pane-header-dim)))
      (concat "  " (unless (string-empty-p g) (concat g " "))
              (format "%d/%d" isearch-lazy-count-current isearch-lazy-count-total)))))

(defun romacs-pane-header--counts ()
  "The current buffer's Flymake error, warning and note counts, a list."
  (let ((counts (list 0 0 0)))
    (dolist (d (flymake-diagnostics) counts)
      (let ((level (flymake--severity (flymake-diagnostic-type d))))
        (cl-incf (nth (cond ((>= level (flymake--severity :error)) 0)
                            ((>= level (flymake--severity :warning)) 1)
                            (t 2))
                      counts))))))

(defun romacs-pane-header--diagnostics ()
  "Flymake's error, warning and note counts with their glyphs, the ones
above zero only; nil when Flymake is off or reports none."
  (when (and (bound-and-true-p flymake-mode) (fboundp 'flymake-diagnostics))
    (let ((shown (cl-loop for count in (romacs-pane-header--counts)
                          for glyph in '(error warning note)
                          for face in '(romacs-pane-header-error romacs-pane-header-warning romacs-pane-header-info)
                          when (> count 0)
                          collect (let ((g (romacs-pane-header--glyph glyph face)))
                                    (concat (unless (string-empty-p g) (concat g " "))
                                            (propertize (number-to-string count) 'face face))))))
      (and shown (concat "  " (string-join shown "  "))))))

(defun romacs-pane-header--flymake-buffers (state)
  "The current buffer and those Flymake STATE holds foreign diagnostics of."
  (let ((out (list (current-buffer))))
    (when state
      (maphash (lambda (f ds)
                 (when-let* ((b (or (and (bufferp f) f)
                                    (and (stringp f) (find-buffer-visiting f))
                                    (cl-some (lambda (d) (and (flymake--diag-overlay d) (overlay-buffer (flymake--diag-overlay d)))) ds))))
                   (when (buffer-live-p b) (cl-pushnew b out :test #'eq))))
               (flymake--state-foreign-diags state)))
    out))

(defun romacs-pane-header--around-flymake (fn &rest args)
  "Run Flymake FN with ARGS, then refresh the diagnostics of every buffer
it touched."
  (let* ((state (or (plist-get (cdr args) :state) (and (= (length args) 1) (car args))))
         (before (romacs-pane-header--flymake-buffers state)))
    (unwind-protect (apply fn args)
      (dolist (b (cl-union before (romacs-pane-header--flymake-buffers state) :test #'eq))
        (when (buffer-live-p b) (with-current-buffer b (romacs-pane-header--fire 'flymake-mode-hook)))))))

(with-eval-after-load 'flymake
  (advice-add 'flymake--publish-diagnostics :around #'romacs-pane-header--around-flymake)
  (advice-add 'flymake--clear-state :around #'romacs-pane-header--around-flymake)
  (advice-add 'flymake--clear-foreign-diags :around #'romacs-pane-header--around-flymake))

;;;; Options

(defun romacs-pane-header--set-segments (option value)
  "Set OPTION to VALUE and rewire the segments' refreshers."
  (set-default-toplevel-value option value)
  (when (fboundp 'romacs-pane-header--sync-segments) (romacs-pane-header--sync-segments)))

(defcustom romacs-pane-header-style 'pill
  "How the panes show their headers: `pill' (the buffer's tab a rounded
pill, a hairline across the room before the right side), `strip' (a flat
band ruled off the body, the focused pane's marked by an accent), or
`none' (no header; each window's mode line shows the segments)."
  :type '(choice (const pill) (const strip) (const none))
  :initialize #'custom-initialize-default
  :set (lambda (option value)
         (set-default-toplevel-value option value)
         (romacs-pane-header-refresh-faces)
         (when (fboundp 'romacs-chrome-apply) (romacs-chrome-apply))))

(defcustom romacs-pane-header-header-line 'embed
  "Where a buffer's `header-line-format' goes when pane headers are shown:
`embed' (absorb it into the right side of the pane header, except
column-header modes in `romacs-pane-header-column-modes'), `below'
\(stack it as a sub-bar under the pane header), or `replace' (let the
header line replace the pane header)."
  :type '(choice (const :tag "Embed in pane header" embed)
                 (const :tag "Stack below pane header" below)
                 (const :tag "Replace pane header" replace))
  :initialize #'custom-initialize-default
  :set (lambda (option value)
         (set-default-toplevel-value option value)
         (romacs-pane-header-refresh-faces)
         (when (fboundp 'romacs-chrome-apply) (romacs-chrome-apply))))

(defcustom romacs-pane-header-name-width 48
  "Most columns a header gives its buffer's name; a longer one is cut in
its middle, or at its end where it starts with `*' or holds a space."
  :type 'natnum :set (lambda (s v) (set-default-toplevel-value s v) (force-mode-line-update t)))

(defcustom romacs-pane-header-segments
  '(tab right-align state selection
    (search :function romacs-pane-header--search :on (lazy-count-update-hook isearch-mode-end-hook) :priority 90)
    (repeat :var romacs-pane-header-repeat :priority 60)
    global-mode
    (diagnostics :function romacs-pane-header--diagnostics :on (flymake-mode-hook) :priority 70)
    header-line process (vc :priority 40))
  "The focused pane's header segments, in order.
A symbol names a built-in segment: `tab' (the buffer's icon, name, state
and mode), `state', `position', `selection', `global-mode',
`minor-modes', `header-line', `process', `vc', `buffer', `mode-icon',
`buffer-name', `narrow', `modified', `major-mode', or an alignment,
`centre-align' or `right-align'.  (NAME :function F :on HOOKS) shows F's
value, refreshed on HOOKS or variables; (NAME :var V) shows V's.
`:priority' orders what a narrow pane drops first: the lowest."
  :type '(repeat sexp) :set #'romacs-pane-header--set-segments)

(defcustom romacs-pane-header-inactive-segments
  '(tab right-align
    (diagnostics :function romacs-pane-header--diagnostics :on (flymake-mode-hook) :priority 70)
    header-line process)
  "The segments every other pane's header shows, as `romacs-pane-header-segments'."
  :type '(repeat sexp) :set #'romacs-pane-header--set-segments)

(defcustom romacs-pane-header-float-segments '(tab)
  "The segments a floating unfocused pane header pill shows.
In a floating pill Rust omits the mode label from `tab'; any segment
accepted by `romacs-pane-header-segments' may be added here."
  :type '(repeat sexp) :set #'romacs-pane-header--set-segments)

(defcustom romacs-pane-header-column-modes '(tabulated-list-mode ibuffer-mode proced-mode ruler-mode)
  "Major modes, and minor `ruler-mode', whose buffers show both their
column header line and the pane header (`romacs-pane-header' t)."
  :type '(repeat symbol))

(defcustom romacs-pane-header-float-modes
  '(romacs-browser-mode documents-mode image-mode pdf-view-mode doc-view-mode)
  "Major modes (and derived modes) whose buffers float their pane header
while their `romacs-pane-header' is `auto': zero top bar when focused,
compact floating corner pill when unfocused (`romacs-pane-header--derived')."
  :type '(repeat symbol)
  :initialize #'custom-initialize-default
  :set #'romacs-pane-header--set-float-modes)

(defvar-local romacs-pane-header 'auto
  "How this buffer's panes place their pane header and `header-line-format':
`auto' (the default, follows `romacs-pane-header-header-line'),
`embed' (absorb `header-line-format' into the pane header's right side),
`below' or t (stack `header-line-format' below the pane header),
`replace' (let `header-line-format' replace the pane header),
`float' (no top bar when focused; compact floating corner pill when unfocused),
or nil (never show a pane header).")
(put 'romacs-pane-header 'risky-local-variable t)

;;;; Clicks

(defcustom romacs-pane-header-click-actions
  '((buffer-name switch-to-buffer focused)
    (mode-name describe-mode)
    (diagnostics flymake-show-buffer-diagnostics)
    (vc romacs-pane-header-vc-status)
    (process list-processes))
  "What a click on a header piece runs, after it selects the pane:
\(PIECE COMMAND [focused]); with `focused', only when the pane was
already selected.  A piece is a segment's name, or in the tab
`buffer-name' or `mode-name'."
  :type '(alist :key-type symbol :value-type (list function (set (const focused)))))

(defun romacs-pane-header-vc-status ()
  "Show the version control status of the current buffer's repository:
`romacs-vc-status' where it is defined, else `vc-dir'."
  (interactive)
  (if (fboundp 'romacs-vc-status)
      (call-interactively 'romacs-vc-status)
    (vc-dir (or (vc-root-dir) default-directory))))

(defun romacs-pane-header--piece (position)
  "The header piece POSITION, an event's start, is on, or nil."
  (let ((object (posn-string position)))
    (and (consp object) (stringp (car object)) (< (cdr object) (length (car object)))
         (get-text-property (cdr object) 'romacs-pane-header-piece (car object)))))

(defun romacs-pane-header-select (event)
  "Select the pane whose header EVENT clicked, then run what
`romacs-pane-header-click-actions' gives the piece it clicked on."
  (interactive "e")
  (let* ((position (event-start event)) (window (posn-window position))
         (focused (eq window (selected-window)))
         (action (cdr (assq (romacs-pane-header--piece position) romacs-pane-header-click-actions))))
    (when (window-live-p window)
      (select-window window)
      (when (and action (commandp (car action)) (or focused (not (memq 'focused (cdr action)))))
        (call-interactively (car action))))))

;;;; Column and float modes

(defun romacs-pane-header--automatic-p ()
  "Whether this buffer leaves its pane header to Romacs: none of t, nil,
`embed', `below', `replace' or `float', which a user or mode chose."
  (not (memq romacs-pane-header '(t nil embed below replace float))))

(defun romacs-pane-header--column-mode ()
  "Show the pane header with this buffer's column header line, when its
mode is one of `romacs-pane-header-column-modes' and the buffer chose no
header of its own."
  (when (and (romacs-pane-header--automatic-p)
             (apply #'derived-mode-p (remq 'ruler-mode romacs-pane-header-column-modes)))
    (setq-local romacs-pane-header t)))

(defvar-local romacs-pane-header--derived nil
  "The pane header Romacs derives for this buffer, which only a buffer
whose `romacs-pane-header' is `auto' follows: `float' or `embed' as
`romacs-pane-header-sync-buffer' derives it, else nil.  A change of major
mode clears it.")

(defun romacs-pane-header-sync-buffer ()
  "Set the current buffer's `romacs-pane-header--derived' when its major
mode derives from one of `romacs-pane-header-float-modes': `embed' for a
browser page showing its URL header line
\(`romacs-browser-show-header-line'), whatever the frame does with
header lines, else `float'; nil for any other mode.  Its own
`romacs-pane-header' is left alone."
  (if (and romacs-pane-header-float-modes
           (apply #'derived-mode-p romacs-pane-header-float-modes))
      (setq-local romacs-pane-header--derived
                  (if (and (derived-mode-p 'romacs-browser-mode)
                           (bound-and-true-p romacs-browser-show-header-line))
                      'embed
                    'float))
    (kill-local-variable 'romacs-pane-header--derived)))

(defun romacs-pane-header-sync-buffers ()
  "Run `romacs-pane-header-sync-buffer' in every live buffer and redisplay
the pane headers."
  (dolist (buf (buffer-list))
    (with-current-buffer buf (romacs-pane-header-sync-buffer)))
  (force-mode-line-update t))

(defun romacs-pane-header--set-float-modes (option value)
  "Set OPTION to VALUE and derive every live buffer's float again."
  (set-default-toplevel-value option value)
  (romacs-pane-header-sync-buffers))

(defvar-local romacs-pane-header--before-ruler nil
  "The buffer's own `romacs-pane-header' before `ruler-mode' showed the
header, in a list; nil when it had none of its own.")

(defun romacs-pane-header--ruler ()
  "Show the pane header with `ruler-mode''s ruler, as
`romacs-pane-header-column-modes' says, unless the buffer chose; give it
back what it had once the ruler goes, unless it chose since."
  (when (memq 'ruler-mode romacs-pane-header-column-modes)
    (cond ((and ruler-mode (romacs-pane-header--automatic-p)
                (not (local-variable-p 'romacs-pane-header--before-ruler)))
           (setq romacs-pane-header--before-ruler
                 (and (local-variable-p 'romacs-pane-header) (list romacs-pane-header)))
           (setq-local romacs-pane-header t))
          ((and (not ruler-mode) (local-variable-p 'romacs-pane-header--before-ruler))
           ;; A choice made while the ruler showed stands.
           (when (eq romacs-pane-header t)
             (if romacs-pane-header--before-ruler
                 (setq-local romacs-pane-header (car romacs-pane-header--before-ruler))
               (kill-local-variable 'romacs-pane-header)))
           (kill-local-variable 'romacs-pane-header--before-ruler)))))

;;;; The mode

(defconst romacs-pane-header--compat-vars
  '(global-mode-string mode-line-misc-info mode-line-modes mode-line-process minor-mode-alist)
  "GNU variables segments show, watched so a change shows.")
(defconst romacs-pane-header--icon-vars '(romacs-icons-source romacs-icons-ascii romacs-icons--font)
  "Variables the glyphs follow.")
(defvar romacs-pane-header--gnu-modes
  (and (boundp 'mode-line-modes) (remq (assq 'compilation-in-progress mode-line-modes) (copy-sequence mode-line-modes)))
  "GNU's `mode-line-modes', which the `minor-modes' segment shows.")
(defvar romacs-pane-header--gnu-misc (and (default-boundp 'mode-line-misc-info) (default-value 'mode-line-misc-info))
  "GNU's `mode-line-misc-info', which the `global-mode' segment shows.")
(defvar romacs-pane-header-mode-line-format '((:eval (or (romacs--pane-header-text) "")))
  "The mode line `romacs-pane-header-mode' installs: Rust splices in the
window's header segments, which the `none' style shows there.")
(put 'romacs-pane-header-mode-line-format 'risky-local-variable t)
(defvar romacs-pane-header--gnu-mode-line (default-value 'mode-line-format)
  "The default mode line `romacs-pane-header-mode' replaces.")
(defvar romacs-pane-header--gnu-bindings nil
  "The global tab-line mouse bindings `romacs-pane-header-mode' replaced.")

(defun romacs-pane-header--bind (on)
  "Bind a click on a header to `romacs-pane-header-select' when ON, else
restore the bindings it replaced; a press starts no drag."
  (if on
      (progn
        (unless romacs-pane-header--gnu-bindings
          (setq romacs-pane-header--gnu-bindings
                (mapcar (lambda (key) (cons key (lookup-key global-map key)))
                        (list [tab-line mouse-1] [tab-line down-mouse-1]))))
        (define-key global-map [tab-line mouse-1] #'romacs-pane-header-select)
        (define-key global-map [tab-line down-mouse-1] nil t))
    (pcase-dolist (`(,key . ,command) romacs-pane-header--gnu-bindings)
      (define-key global-map key (and (commandp command) command)))
    (setq romacs-pane-header--gnu-bindings nil)))

(defun romacs-pane-header--watch (on)
  "Watch the variables segments show when ON, else stop."
  (let ((watch (if on #'add-variable-watcher #'remove-variable-watcher)))
    (dolist (v romacs-pane-header--compat-vars) (funcall watch v #'romacs-pane-header--on-var))
    (dolist (v romacs-pane-header--icon-vars) (funcall watch v #'romacs-pane-header--on-icon-var))))

(defun romacs-pane-header--hooks (on)
  "Add the header's hooks when ON, else remove them."
  (let ((hook (if on (lambda (h f) (add-hook h f 90)) #'remove-hook)))
    (funcall hook 'after-change-major-mode-hook #'romacs-pane-header--refresh-mode-icon)
    (funcall hook 'after-change-major-mode-hook #'romacs-pane-header--column-mode)
    (funcall hook 'after-change-major-mode-hook #'romacs-pane-header-sync-buffer)
    (funcall hook 'ruler-mode-hook #'romacs-pane-header--ruler)
    (funcall hook 'romacs-icons-refresh-hook #'romacs-pane-header--refresh-icons)
    (funcall hook 'romacs-chrome-faces-functions #'romacs-pane-header-refresh-faces)))

(define-minor-mode romacs-pane-header-mode
  "Show a header on each pane (`romacs-pane-header-style'), with the
segments `romacs-pane-header-segments' lists; in the `none' style, in
each window's mode line instead.  A click on a header selects its pane
and acts on the piece clicked (`romacs-pane-header-click-actions')."
  :global t :group 'romacs-pane-header
  (romacs-pane-header--watch romacs-pane-header-mode)
  (romacs-pane-header--hooks romacs-pane-header-mode)
  (romacs-pane-header--bind romacs-pane-header-mode)
  (when romacs-pane-header-mode
    (romacs-pane-header-refresh-faces)
    (romacs-pane-header--refresh-icons)
    (dolist (b (buffer-list)) (with-current-buffer b (romacs-pane-header--column-mode)))
    (romacs-pane-header-sync-buffers))
  (romacs-pane-header--sync-segments)
  (let ((from (if romacs-pane-header-mode romacs-pane-header--gnu-mode-line romacs-pane-header-mode-line-format))
        (to (if romacs-pane-header-mode romacs-pane-header-mode-line-format romacs-pane-header--gnu-mode-line)))
    (when (eq (default-value 'mode-line-format) from) (setq-default mode-line-format to)))
  (when (fboundp 'romacs-chrome-apply) (romacs-chrome-apply)))

(define-obsolete-function-alias 'romacs-mode-line-mode #'romacs-pane-header-mode "0.1.2")

(provide 'romacs-pane-header)
;;; romacs-pane-header.el ends here

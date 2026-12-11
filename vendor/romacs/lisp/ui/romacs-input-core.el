;;; romacs-input-core.el --- Pure layout, faces, and helpers for floating inputs  -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Foundation layer for window-anchored floating glass inputs (doc/ui.org):
;; options, theme-derived faces with contrast floors, pure geometry,
;; bounded line-wrapping, live key hints, header alignment, focus-return
;; policy, and child-frame parameter builders.  Input frames hide, hand
;; focus back and announce their shows through `romacs-floater'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-chrome)
(require 'romacs-theme)
(require 'romacs-layer)
(require 'romacs-popup)
(require 'romacs-floater)
(require 'romacs-key-hint)
(require 'romacs-truncate)

(defgroup romacs-input nil
  "Window-anchored floating glass inputs."
  :group 'romacs-layer)

(defcustom romacs-input-floating t
  "Whether Romacs uses floating glass inputs on graphic displays."
  :type 'boolean
  :group 'romacs-input)

(defconst romacs-input--padding 10
  "Glass padding in pixels around an open floating input.")

(defconst romacs-input--pill-padding 8
  "Glass padding in pixels around a collapsed 1-line pill.")

(defconst romacs-input--radius 10
  "Corner radius in pixels of a floating input or pill.")

;;; Faces

(defface romacs-input-surface '((t :inherit romacs-layer-glass))
  "Elevated glass surface of a floating input card."
  :group 'romacs-input)

(defface romacs-input-header '((t :inherit (romacs-popup-title romacs-input-surface)))
  "Seamless 1-line header band inside a floating input."
  :group 'romacs-input)

(defface romacs-input-key '((t :inherit romacs-popup-key))
  "Key-hint face floored to >= 4.5:1 against `romacs-input-surface'."
  :group 'romacs-input)

(defface romacs-input-badge '((t :inherit romacs-input-key))
  "Active input-method or mode badge in a floating input header."
  :group 'romacs-input)

(defface romacs-input-hint '((t :inherit romacs-popup-also))
  "Dimmed hint labels and separators floored to >= 3.0:1 on `romacs-input-surface'."
  :group 'romacs-input)

(defface romacs-input-placeholder '((t :inherit (shadow italic)))
  "Dimmed placeholder shown when a floating input buffer is empty."
  :group 'romacs-input)

(defface romacs-input-pill '((t :inherit (romacs-popup-title italic)))
  "Primary text of a collapsed 1-line floating pill."
  :group 'romacs-input)

(defun romacs-input--set-face (face spec)
  "Apply SPEC as FACE's default spec when it changed."
  (unless (equal spec (get face 'face-defface-spec))
    (face-spec-set face spec 'face-defface-spec)))

(defun romacs-input--legible-surface (surface)
  "Adjust SURFACE hex so either black or white reaches at least 7.0:1 contrast."
  (let ((s surface)
        (target (if (> (romacs-color-luminance surface) 0.25) "#ffffff" "#000000")))
    (while (and (< (max (romacs-color-contrast "#ffffff" s)
                        (romacs-color-contrast "#000000" s))
                   7.0)
                (not (equal s target)))
      (let ((next (romacs-color-mix s target 0.2)))
        (setq s (if (equal next s) target next))))
    s))

(defun romacs-input--apply-card-faces (surface fg badge key hint ph)
  "Apply derived SURFACE and foreground colors to the `romacs-input-*' faces."
  (romacs-input--set-face
   'romacs-input-surface
   `((t :background ,surface ,@(and fg (list :foreground fg)))))
  (romacs-input--set-face
   'romacs-input-header
   `((t :inherit romacs-input-surface :weight bold ,@(and fg (list :foreground fg)))))
  (romacs-input--set-face
   'romacs-input-badge
   `((t :inherit romacs-input-surface :weight bold ,@(and badge (list :foreground badge)))))
  (romacs-input--set-face
   'romacs-input-key
   `((t :inherit romacs-input-surface :weight semibold ,@(and key (list :foreground key)))))
  (romacs-input--set-face
   'romacs-input-hint
   `((t :inherit romacs-input-surface ,@(and hint (list :foreground hint)))))
  (romacs-input--set-face
   'romacs-input-placeholder
   `((t :inherit (italic romacs-input-surface) ,@(and ph (list :foreground ph))))))

(defun romacs-input--derive-faces (&rest _)
  "Derive lifted `romacs-input-surface' and contrast-floored card faces."
  (when-let* ((bg (face-background 'default nil t))
              (hex (romacs-color-hex bg))
              (raw-surface (if (> (romacs-color-luminance hex) 0.5)
                               (romacs-color-mix hex "#ffffff" 0.72)
                             (romacs-chrome-mix 0.16)))
              (surface (romacs-input--legible-surface raw-surface)))
    (let* ((raw-fg (face-foreground 'default nil t))
           (fg (and raw-fg (romacs-color-legible raw-fg surface 7.0)))
           (accent-src (or (face-foreground 'romacs-layer-glow nil t)
                           (face-foreground 'romacs-popup-key nil t)
                           fg))
           (accent-hex (and accent-src (romacs-color-hex accent-src)))
           (badge (and accent-hex (romacs-color-legible accent-hex surface 4.5)))
           (hint-src (or (face-foreground 'romacs-popup-dim nil t)
                         (face-foreground 'shadow nil t)
                         fg))
           (hint-raw (and hint-src (romacs-color-hex hint-src)))
           (hint-hex (and hint-raw (romacs-color-chroma hint-raw 0.35)))
           (hint (and hint-hex (romacs-color-legible hint-hex surface 4.3)))
           (key (and accent-hex (romacs-color-legible accent-hex surface 4.8)))
           (ph-src (or (face-foreground 'shadow nil t) hint-src))
           (ph-raw (and ph-src (romacs-color-hex ph-src)))
           (ph-hex (and ph-raw (romacs-color-chroma ph-raw 0.35)))
           (ph (and ph-hex (romacs-color-legible ph-hex surface 4.5))))
      (romacs-input--apply-card-faces surface fg badge key hint ph))))

(add-hook 'romacs-chrome-faces-functions #'romacs-input--derive-faces)
(romacs-input--derive-faces)

;;; Pure core: layout, wrapping, formatting, focus policy

(defun romacs-input-active-p (&optional require-glass)
  "Non-nil when floating inputs are active on the current display.
When REQUIRE-GLASS is non-nil, also requires `romacs-layer-glass'."
  (and romacs-input-floating
       (not noninteractive)
       (display-graphic-p)
       (or (not require-glass) romacs-layer-glass)
       t))

(defun romacs-input--wrap-char (state ch cols tab)
  "Advance word-wrap STATE [X CARRY ROWS BLANK WRAP-X] by character CH.
Matches `row_break' in crates/romacs-layout/src/wrap.rs across plain text,
buffers, and string `display' overlays without materializing the line."
  (if (eq ch ?\n)
      (progn
        (aset state 0 0) (aset state 1 0) (aset state 2 (1+ (aref state 2)))
        (aset state 3 nil) (aset state 4 nil))
    (let* ((x (aref state 0)) (carry (aref state 1))
           (blank (aref state 3)) (white (memq ch '(?\s ?\t)))
           (adv (if (eq ch ?\t) (- tab (% (+ carry x) tab)) (char-width ch))))
      (when (and blank (not white)) (aset state 4 x))
      (aset state 3 white)
      (if (and (> x 0) (> (+ x adv) cols))
          (let ((wx (aref state 4)))
            (if wx
                (let* ((ncarry (+ carry wx))
                       (word (- x wx))
                       (nadv (if (eq ch ?\t) (- tab (% (+ ncarry word) tab)) adv)))
                  (aset state 2 (1+ (aref state 2)))
                  (aset state 4 nil)
                  (if (and (> word 0) (> (+ word nadv) cols))
                      (let ((c2 (+ ncarry (if (eq ch ?\t) cols word))))
                        (aset state 1 c2)
                        (aset state 2 (1+ (aref state 2)))
                        (aset state 0 (if (eq ch ?\t) (- tab (% c2 tab)) adv)))
                    (aset state 1 ncarry)
                    (aset state 0 (+ word nadv))))
              (let ((ncarry (+ carry (if (eq ch ?\t) cols x))))
                (aset state 1 ncarry)
                (aset state 2 (1+ (aref state 2)))
                (aset state 4 nil)
                (aset state 0 (if (eq ch ?\t) (- tab (% ncarry tab)) adv)))))
        (aset state 0 (+ x adv))))))

(defun romacs-input--line-rows (text columns &optional limit)
  "Visual rows TEXT (one line without newlines) occupies wrapped to COLUMNS.
Stops once LIMIT rows are reached; honours tabs and word-wrap breaks."
  (let ((cols (max 1 columns)) (len (length text))
        (tab (if (and (integerp tab-width) (> tab-width 0)) tab-width 8))
        (state (vector 0 0 1 nil nil)) (i 0))
    (while (and (< i len) (or (not limit) (< (aref state 2) limit)))
      (romacs-input--wrap-char state (aref text i) cols tab)
      (setq i (1+ i)))
    (if limit (min (aref state 2) limit) (aref state 2))))

(defun romacs-input--wrapped-lines (text columns &optional limit)
  "Total visual rows string TEXT occupies wrapped to COLUMNS, capped at LIMIT."
  (let ((total 0))
    (cl-loop for line in (split-string (or text "") "\n")
             while (or (not limit) (< total limit))
             do (setq total (+ total (romacs-input--line-rows
                                      line columns (and limit (- limit total))))))
    (max 1 total)))

(defun romacs-input--buffer-line-rows (pos cols limit)
  "Count visual rows from POS to end of current logical line in COLS up to LIMIT.
Returns (ROWS . NEXT-POS) without materializing the full logical line."
  (let* ((tab (if (and (integerp tab-width) (> tab-width 0)) tab-width 8))
         (state (vector 0 0 1 nil nil))
         (done nil))
    (while (and (not done) (< pos (point-max)) (< (aref state 2) limit))
      (pcase-let ((`(,disp . ,ov) (get-char-property-and-overlay pos 'display)))
        (cond
         ((stringp disp)
          (let ((end (if ov (overlay-end ov) (next-single-char-property-change pos 'display)))
                (i 0) (len (length disp)))
            (while (and (< i len) (< (aref state 2) limit))
              (romacs-input--wrap-char state (aref disp i) cols tab)
              (setq i (1+ i)))
            (setq pos end)))
         ((eq (char-after pos) ?\n)
          (setq done t))
         (t
          (romacs-input--wrap-char state (char-after pos) cols tab)
          (setq pos (1+ pos))))))
    (cons (min (aref state 2) limit)
          (if (and (< pos (point-max)) (eq (char-after pos) ?\n)) (1+ pos) pos))))

(defun romacs-input--buffer-lines (buffer columns limit &optional extra-lines-fn)
  "Visual row count of BUFFER wrapped to COLUMNS, stopping at LIMIT."
  (with-current-buffer buffer
    (save-restriction
      (widen)
      (let ((total (if extra-lines-fn (or (funcall extra-lines-fn buffer columns) 0) 0))
            (pos (point-min)))
        (when (zerop (buffer-size))
          (setq total (max 1 (1+ total))))
        (while (and (< pos (point-max)) (< total limit))
          (pcase-let ((`(,rows . ,next)
                       (romacs-input--buffer-line-rows pos columns (- limit total))))
            (setq total (+ total rows) pos next)))
        (when (and (> (buffer-size) 0) (< total limit) (eq (char-before (point-max)) ?\n))
          (setq total (1+ total)))
        (max 1 (min total limit))))))

(cl-defun romacs-input-geometry
    (window-width window-height char-width char-height border text min-lines max-lines
                  &key min-columns max-columns (side-inset 16) (bottom-inset 22)
                  (top-inset 12) (header-lines 0) extra-lines-fn)
  "Compute window-clamped floating input geometry for TEXT in a window.
Returns a plist (:columns COLS :lines TOTAL :body BODY :header HEADER
:fits FITS :too-small SMALL).  Fits both width and height inside
WINDOW-WIDTH x WINDOW-HEIGHT minus insets and BORDER before counting rows."
  (let* ((cw (max 1 char-width))
         (ch (max 1 char-height))
         (avail-w (- window-width (* 2 side-inset) (* 2 border)))
         (avail-h (- window-height top-inset bottom-inset (* 2 border)))
         (win-cols (/ avail-w cw))
         (avail-rows (/ avail-h ch))
         (hdr (if (>= avail-rows (+ header-lines 1)) header-lines 0))
         (room-body (max 0 (- avail-rows hdr)))
         (too-small (or (< room-body 1) (< avail-w (* 8 cw))))
         (cols (let ((base (if max-columns (min max-columns win-cols) win-cols)))
                 (max 1 (if min-columns (min (max 1 win-cols) (max min-columns base)) base)))))
    (if too-small
        (list :columns cols :lines 1 :body 1 :header 0 :fits nil :too-small t)
      (let* ((eff-max (max 1 (min max-lines room-body)))
             (eff-min (min (max 1 min-lines) eff-max))
             (wrap-cols (max 1 (- cols 3)))
             (limit (1+ eff-max))
             (wrapped (if (bufferp text)
                          (romacs-input--buffer-lines text wrap-cols limit extra-lines-fn)
                        (romacs-input--wrapped-lines text wrap-cols limit)))
             (body (max eff-min (min eff-max wrapped))))
        (list :columns cols :lines (+ hdr body) :body body :header hdr
              :fits (<= wrapped eff-max) :too-small nil)))))

(defun romacs-input--accent-keys (hint)
  "Rewrite HINT so key spans use `romacs-input-key' and `<escape>' reads `ESC'."
  (let* ((s (copy-sequence hint))
         (esc (key-description [?\e]))
         (pos 0))
    (while (setq pos (string-search "<escape>" s pos))
      (let ((face (get-text-property pos 'face s)))
        (setq s (concat (substring s 0 pos)
                        (propertize esc 'face face)
                        (substring s (+ pos (length "<escape>"))))
              pos (+ pos (length esc)))))
    (let ((i 0) (len (length s)))
      (while (< i len)
        (let ((next (next-single-property-change i 'face s len))
              (face (get-text-property i 'face s)))
          (when (or (eq face 'help-key-binding)
                    (and (listp face) (memq 'help-key-binding face)))
            (put-text-property i next 'face 'romacs-input-key s))
          (setq i next))))
    s))

(defun romacs-input-format-hints (commands &optional max-cols separator)
  "Build a live key-hint string for COMMANDS styled for `romacs-input-surface'.
COMMANDS is a list of commands or (COMMAND . LABEL) pairs.  Keys render in
`romacs-input-key', labels in `romacs-input-hint', and `<escape>' as `ESC'."
  (romacs-input--accent-keys
   (romacs-key-hints commands 'romacs-input-hint max-cols (or separator "  "))))

(defun romacs-input-format-hint (template)
  "Format a single `romacs-key-hint' TEMPLATE with keys in `romacs-input-key'."
  (romacs-input--accent-keys (romacs-key-hint template 'romacs-input-hint)))

(defun romacs-input--escape-percent (text)
  "Escape literal `%' in TEXT for `header-line-format', preserving faces."
  (replace-regexp-in-string "%" (lambda (match) (concat match match)) text t t))

(defun romacs-input-format-header (left right width)
  "Format a 1-line header band of WIDTH columns with LEFT and right-aligned RIGHT."
  (let* ((inner (max 1 (- width 2)))
         (left (or left ""))
         (right (or right "")))
    (if (or (string-empty-p right) (< inner (+ (string-width right) 4)))
        (concat " " (romacs-input--escape-percent (romacs-truncate left inner)) " ")
      (let ((room (max 1 (- inner (string-width right) 2))))
        (concat " " (romacs-input--escape-percent (romacs-truncate left room))
                (propertize " " 'display `(space :align-to (- right ,(string-width right))))
                (romacs-input--escape-percent right))))))

(defun romacs-input-should-return-focus-p (return-focus selected-frame input-frame)
  "Return non-nil when hiding should return focus to the owning window.
Returns non-nil when RETURN-FOCUS is set or SELECTED-FRAME is INPUT-FRAME."
  (and (or return-focus (and input-frame (eq selected-frame input-frame))) t))

(defun romacs-input-sync-placeholder (buffer overlay text)
  "Show TEXT in OVERLAY when BUFFER is empty, else hide it."
  (when (and (buffer-live-p buffer) (overlayp overlay))
    (with-current-buffer buffer
      (overlay-put overlay 'after-string
                   (when (and text (zerop (buffer-size)))
                     (propertize text 'face 'romacs-input-placeholder 'cursor t))))))

;;; Frame parameters & helpers

(defun romacs-input--cursor-color ()
  "Return a legible cursor hex color against `romacs-input-surface', or nil."
  (when-let* ((surface (face-background 'romacs-input-surface nil t))
              (shex (romacs-color-hex surface)))
    (let* ((raw (face-background 'cursor nil t))
           (chex (and raw (romacs-color-hex raw))))
      (if (and chex (>= (romacs-color-contrast chex shex) 4.5))
          chex
        (or (romacs-color-hex (face-foreground 'romacs-input-badge nil t))
            (romacs-color-hex (face-foreground 'romacs-input-surface nil t)))))))

(defun romacs-input--frame-parameters (&optional rim)
  "Child-frame parameters for an open focusable floating input with RIM."
  (let ((edge (or rim 'romacs-layer-glow))
        (cursor (romacs-input--cursor-color)))
    `(,@(romacs-layer-glass-parameters romacs-layer-glass 'romacs-input-surface
                                       romacs-input--padding romacs-input--radius)
      ,@(when romacs-layer-glass
          `((romacs-layer-outline-face . ,edge)
            (romacs-layer-glow-face . ,edge)))
      ,@(when cursor `((cursor-color . ,cursor)))
      (romacs-popup-kind . input)
      (romacs-layer-interaction . focusable)
      (no-accept-focus . nil)
      (no-focus-on-map . nil)
      (cursor-type . (bar . 2)))))

(defun romacs-input--pill-parameters (&optional rim)
  "Child-frame parameters for a collapsed 1-line non-focusing pill with RIM."
  (let ((edge (or rim 'romacs-layer-glow)))
    `(,@(romacs-layer-glass-parameters romacs-layer-glass 'romacs-input-surface
                                       romacs-input--pill-padding romacs-input--radius)
      ,@(when romacs-layer-glass
          `((romacs-layer-outline-face . ,edge)
            (romacs-layer-glow-face . ,edge)))
      (romacs-popup-kind . input)
      (romacs-layer-interaction . passive)
      (no-accept-focus . t)
      (no-focus-on-map . t)
      (cursor-type . nil))))

(defun romacs-input--hide-frame (frame)
  "Hide FRAME through `romacs-floater-hide-frame', which runs
`romacs-floater-hide-functions' when it was visible; the caller hands
focus back (`romacs-input--restore-focus')."
  (romacs-floater-hide-frame frame :keep-focus t))

(defun romacs-input--announce (frame)
  "Run `romacs-floater-show-functions' with FRAME and `input' when FRAME,
a layer shown anew (`romacs-layer-show-functions'), is an input's or pill's."
  (when (eq (frame-parameter frame 'romacs-popup-kind) 'input)
    (run-hook-with-args 'romacs-floater-show-functions frame 'input)))

(add-hook 'romacs-layer-show-functions #'romacs-input--announce)

(defun romacs-input--show-top (window)
  "Keep WINDOW showing `point-min' when the whole draft fits."
  (with-current-buffer (window-buffer window)
    (unless (= (window-start window) (point-min))
      (set-window-start window (point-min) t))
    (unless (zerop (window-vscroll window)) (set-window-vscroll window 0))
    (unless (zerop (window-hscroll window)) (set-window-hscroll window 0))))

(defun romacs-input--restore-focus (owner window root)
  "Focus WINDOW's root frame, else ROOT, when shown, and select WINDOW when
it is shown and displays OWNER (`romacs-floater-return-focus'): a dead
or invisible frame is never selected."
  (romacs-floater-return-focus root window owner))

(defun romacs-input--default-anchor-window ()
  "Default root-frame window for a floating input: the window the user
works in (`romacs-layer-workspace-window'), never a layer's or a minibuffer's."
  (romacs-layer-workspace-window))

(provide 'romacs-input-core)
;;; romacs-input-core.el ends here

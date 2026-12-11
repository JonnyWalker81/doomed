;;; romacs-chrome.el --- Pane chrome: gaps, rounded panes, focus edge, dimming  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The root frame's windows are drawn as panes: apart by a gap, with
;; rounded corners, a hairline round each, the selected one's edge in an
;; accent, and the others dimmed toward the frame background.
;;
;; The gap is GNU's: the `right-divider-width' and `bottom-divider-width'
;; window dividers between the windows and the `internal-border-width'
;; round them, so every window edge, body, minimum size, split, balance
;; and fit is the answer GNU gives for a frame with those parameters.
;; Corners, hairline, focus edge and dimming are paint only, inside each
;; window's box; they change no number any primitive returns.  The
;; sizes reach the display as frame parameters of the root frame; the
;; colours are faces, which the display reads as it paints.
;;
;; Each pane shows a header in its tab-line slot, in the look
;; `romacs-pane-header-style' gives (romacs-pane-header.el): the frame
;; parameter `romacs-pane-header' this file sets.  While the panes show
;; headers no window draws a mode line.  Layers anchored at the top keep
;; clear of the top row's headers (`romacs-chrome-top').
;;
;; `romacs-classic-chrome' sets every pane value to 0 and turns the
;; headers off: GNU's look, with the geometry of a GNU frame without
;; dividers or border, and its mode lines.
;; ledger/divergences VM2-PANE-CHROME and VM2-PANE-HEADER.

;;; Code:

(require 'romacs-faces)

(defgroup romacs-chrome nil
  "How the root frame's windows are drawn as panes."
  :group 'frames
  :prefix "romacs-pane-")

(defun romacs-chrome--set (option value)
  "Set OPTION to VALUE and apply the chrome to the root frame."
  (set-default-toplevel-value option value)
  (romacs-chrome-apply))

(defcustom romacs-pane-gap 6
  "Pixels between the panes and round them.
They are the root frame's `right-divider-width', `bottom-divider-width'
and `internal-border-width'."
  :type 'natnum
  :initialize #'custom-initialize-default
  :set #'romacs-chrome--set)

(defcustom romacs-pane-radius 6
  "Pixels of each pane's rounded corners."
  :type 'natnum
  :initialize #'custom-initialize-default
  :set #'romacs-chrome--set)

(defcustom romacs-pane-dim 0.12
  "How far the panes other than the selected one are blended toward the
frame background, from 0 to 0.3."
  :type 'float
  :initialize #'custom-initialize-default
  :set (lambda (option value)
         (unless (and (numberp value) (<= 0 value 0.3))
           (user-error "`%s' must be a number from 0 to 0.3" option))
         (romacs-chrome--set option value)))

(defconst romacs-style-flat
  '(:radius-pane 6 :radius-layer 8 :radius-band 4
    :shadow-layer (18 6 0.55) :glow-layer (14 0.35) :dim-inactive 0.12)
  "The `flat' style's tokens, which every style starts from: corners in
pixels, a layer's shadow as (REACH DROP OPACITY) and its glow as (REACH
OPACITY), and how far an unselected pane is blended into the frame.")

(defconst romacs-style-modern nil
  "What the `modern' style changes of `romacs-style-flat'.")

(defcustom romacs-style-overrides nil
  "Style tokens, a property list, over the enabled theme's style."
  :type 'plist
  :initialize #'custom-initialize-default
  :set #'romacs-chrome--set)

(defvar romacs-style--resolved romacs-style-flat
  "The tokens last published (`romacs-chrome--style-sync').")

(defun romacs-style--scheme ()
  "The enabled colour scheme of highest precedence, or nil."
  (let ((found nil))
    (when (fboundp 'romacs-theme--colour-scheme-p)
      (dolist (theme (and (boundp 'custom-enabled-themes) custom-enabled-themes))
        (when (and (null found) (not (eq theme 'user)) (romacs-theme--colour-scheme-p theme))
          (setq found theme))))
    found))

(defun romacs-style--tokens (style)
  "The tokens STYLE, a theme's declared `romacs-style', sets over flat's: a
style's name or a property list; a theme that declares none is `modern'."
  (cond ((memq style '(nil modern)) romacs-style-modern)
        ((eq style 'flat) nil)
        (t style)))

(defun romacs-style--over (&rest styles)
  "STYLES, property lists, each later one's tokens over the earlier ones'."
  (let ((merged nil))
    (dolist (style styles merged)
      (setq merged (copy-sequence merged))
      (while style
        (setq merged (plist-put merged (car style) (car (cdr style)))
              style (cdr (cdr style)))))))

(defun romacs-style--round (x)
  "X to two decimals, so equal faces give equal tokens."
  (/ (round (* 100 x)) 100.0))

(defun romacs-style-lighting (background glow)
  "The lighting of a layer over BACKGROUND that glows in GLOW, two
#RRGGBB colours, as style tokens: :shadow-layer (REACH DROP OPACITY) and
:glow-layer (REACH OPACITY).  Every theme gets the same lift.  A shadow
darkens what lies under it, so its weight follows the background's
luminance: broad and dense on a dark one, which black barely darkens,
tight and faint on a light one, where a dense one reads as a smudge.  A
glow is fainter the more the accent stands off the background, so a
bright accent on near-black does not outshine the frame's own edge."
  (let* ((lum (romacs-color-luminance background))
         (accent (romacs-color-luminance glow))
         (contrast (/ (+ (max lum accent) 0.05) (+ (min lum accent) 0.05))))
    (list :shadow-layer (list (round (- 18 (* 8 lum))) (round (- 6 (* 2 lum)))
                              (romacs-style--round (min 0.55 (/ 0.14 (max lum 0.01)))))
          ;; A rim close to the edge, not a halo across the frame.
          :glow-layer (list 10 (romacs-style--round (max 0.18 (min 0.35 (/ 1.4 (max 1.0 (- contrast 1))))))))))

(defun romacs-style--theme-lighting ()
  "`romacs-style-lighting' of the enabled theme's faces: the default
background and `romacs-layer-glow'; nil while no theme is enabled or
either is not a colour."
  (when-let* ((custom-enabled-themes)
              (background (romacs-chrome--hex (face-background 'default nil t)))
              (glow (romacs-chrome--hex (face-foreground 'romacs-layer-glow nil t))))
    (romacs-style-lighting background glow)))

(defun romacs-style-resolve ()
  "The style in force: `romacs-style-flat', under the lighting the
enabled theme's faces give (`romacs-style-lighting'), under the enabled
colour scheme's own style, under `romacs-style-overrides'."
  (let ((scheme (romacs-style--scheme)))
    (romacs-style--over romacs-style-flat
                        (romacs-style--theme-lighting)
                        (romacs-style--tokens (and scheme (get scheme 'romacs-style)))
                        romacs-style-overrides)))

(defun romacs-style--wire (style)
  "STYLE as the host reads it from the `romacs-style' frame parameter."
  (vconcat (list (plist-get style :radius-layer) (plist-get style :radius-band))
           (plist-get style :shadow-layer) (plist-get style :glow-layer)))

(defun romacs-style--option (option token style)
  "OPTION's value where the user changed it from flat's TOKEN, else STYLE's."
  (let ((value (symbol-value option)))
    (if (equal value (plist-get romacs-style-flat token)) (plist-get style token) value)))

(defun romacs-chrome--root-frame ()
  "The root frame: the selected frame's outermost parent."
  (let ((frame (selected-frame)))
    (while (frame-parent frame) (setq frame (frame-parent frame)))
    frame))

(defun romacs-chrome--hex (color)
  "COLOR, a colour name, as #RRGGBB, or nil when it is unknown; a
#RRGGBB as written (`--batch' has no display to read a colour's values)."
  (if (and (stringp color) (string-match-p "\\`#[[:xdigit:]]\\{6\\}\\'" color))
      (downcase color)
    (when-let* ((values (and color (color-values color))))
      (apply #'format "#%02x%02x%02x" (mapcar (lambda (v) (ash v -8)) values)))))

;; Chrome colours and themes.  Every chrome colour is a face: the focus
;; edge (`romacs-pane-focus', by default `romacs-layer-glow'), the
;; hairline (`romacs-pane-border'), a layer's glow (`romacs-layer-glow'),
;; the completion panel's selected row and matches
;; (`romacs-complete-current', and `romacs-complete-match', which
;; inherits the glow; its prompt inherits `shadow'), a glass layer's
;; background (`romacs-layer-glass').  A theme that sets one of them is
;; obeyed.  For the ones it leaves unset the faces' default specs are
;; derived from faces every theme sets, again whenever a theme is enabled
;; or disabled; with no theme enabled they are the built-in palette's.
;; The display reads the faces as it paints, so a theme, `custom-set-faces'
;; or `set-face-attribute' shows on the next frame.  The dimming tint is
;; not a face: it is the default background.

(defconst romacs-chrome-builtin-accent "#d48a20"
  "The built-in palette's accent (lisp/session/romacs-startup.el), Omarchy Rum's:
the focus edge, glow and match colour while no theme is enabled.")

(defun romacs-chrome-mix (amount)
  "The default background moved AMOUNT, from 0 to 1, toward the default
foreground, as #RRGGBB, or nil when either is unknown."
  (let ((bg (color-values (face-background 'default nil t)))
        (fg (color-values (face-foreground 'default nil t))))
    (when (and bg fg)
      (apply #'format "#%02x%02x%02x"
             (seq-mapn (lambda (b f) (round (/ (+ (* (- 1 amount) b) (* amount f)) 257.0))) bg fg)))))

(defun romacs-chrome--chromatic (color)
  "COLOR as #RRGGBB when it has a clear hue, nil when it is a grey."
  (when-let* ((values (and color (color-values color))))
    (and (>= (- (apply #'max values) (apply #'min values)) (* 0.2 65535))
         (romacs-chrome--hex color))))

(defun romacs-chrome--accent ()
  "The enabled theme's accent: the cursor's colour, which marks where
input goes as the focus edge does; when that is a grey (black or white
cursors are common), the link colour, the colour themes give what can
be acted on; else the prompt's; else the cursor's grey."
  (let ((cursor (face-background 'cursor nil t)))
    (or (seq-some #'romacs-chrome--chromatic
                  (list cursor (face-foreground 'link nil t) (face-foreground 'minibuffer-prompt nil t)))
        (romacs-chrome--hex cursor))))

(defun romacs-chrome-derived-faces ()
  "The chrome faces' default specs, each (FACE ATTRIBUTE VALUE...):
derived from `default', `cursor', `link' and `minibuffer-prompt', which
every theme sets.  The accent is the
built-in one while no theme is enabled.  A face whose colour cannot be
derived is left out."
  (let ((accent (if custom-enabled-themes (romacs-chrome--accent) romacs-chrome-builtin-accent)))
    (seq-filter
     (lambda (spec) (nth 2 spec))
     `((romacs-layer-glow :foreground ,accent)
       (romacs-pane-border :foreground ,(romacs-chrome-mix 0.15))
       (romacs-layer-glass :background ,(romacs-chrome-mix 0.08))
       (romacs-complete-current :background ,(romacs-chrome-mix 0.2) :extend t)
       (romacs-pane-header-mark :foreground ,(romacs-chrome--mark-color))))))

(defconst romacs-chrome-mark-red "#ff5f59"
  "The Romacs mark's red (assets/branding.md: Modus Vivendi's red).")

(defun romacs-chrome--mark-color ()
  "The colour Romacs's R draws in on the pane headers: the mark's red where
it reaches the 3:1 contrast WCAG asks of graphics on the frame's
background, which the headers are drawn on, else the default foreground."
  (let* ((bg (face-background 'default nil t))
         ;; A named colour (tango's "grey75") as #rrggbb, which the contrast takes.
         (hex (and (stringp bg) (color-defined-p bg)
                   (apply #'format "#%02x%02x%02x" (mapcar (lambda (c) (/ c 256)) (color-values bg))))))
    (if (and hex (fboundp 'romacs-color-contrast)
             (>= (romacs-color-contrast romacs-chrome-mark-red hex) 3.0))
        romacs-chrome-mark-red
      (face-foreground 'default nil t))))

(defvar romacs-chrome-faces-functions nil
  "Functions called with no argument once the chrome's derived faces are
set (`romacs-chrome--set-faces'): faces derived from them in turn (a
menu's keys from the glow and the glass) follow.")

(defun romacs-chrome--set-faces (&rest _)
  "Make `romacs-chrome-derived-faces' the faces' default specs, run
`romacs-chrome-faces-functions', then publish the style, whose lighting
follows the faces (`romacs-chrome--style-sync').  A theme's spec for a
face still wins \(faces.el `face-spec-recalc').  Run from
`enable-theme-functions' and `disable-theme-functions', at startup and
after the init."
  (pcase-dolist (`(,face . ,attributes) (romacs-chrome-derived-faces))
    (let ((spec `((t ,@attributes))))
      (when (and (facep face) (not (equal spec (get face 'face-defface-spec))))
        (face-spec-set face spec 'face-defface-spec))))
  (run-hooks 'romacs-chrome-faces-functions)
  (romacs-chrome--style-sync))

(defun romacs-chrome--parameters (classic)
  "The root frame's chrome parameters, GNU's look when CLASSIC, which no
theme's or user's tokens change."
  (let ((gap (if classic 0 romacs-pane-gap)) (style (if classic romacs-style-flat romacs-style--resolved)))
    `((right-divider-width . ,gap)
      (bottom-divider-width . ,gap)
      (internal-border-width . ,gap)
      (romacs-pane-radius . ,(if classic 0 (romacs-style--option 'romacs-pane-radius :radius-pane style)))
      (romacs-pane-dim . ,(if classic 0.0 (float (romacs-style--option 'romacs-pane-dim :dim-inactive style))))
      (romacs-pane-chrome . ,(not classic))
      (romacs-style . ,(romacs-style--wire style)))))

(defvar romacs-classic-chrome)
(defvar romacs-pane-header-style)
(defvar romacs-pane-header-header-line)
(defvar romacs-chrome--last-dim nil
  "Last effective `romacs-pane-dim' published by `romacs-chrome-apply'.")

(defun romacs-chrome-apply (&rest _)
  "Apply the chrome options and the style in force to the root frame, on a
window system only."
  (setq romacs-style--resolved (romacs-style-resolve))
  (let* ((frame (romacs-chrome--root-frame))
         (classic (bound-and-true-p romacs-classic-chrome))
         (params (romacs-chrome--parameters classic))
         (next-dim (cdr (assq 'romacs-pane-dim params))))
    (when (window-system frame)
      ;; The panes' headers, while `romacs-pane-header-mode' shows them (VM2-PANE-HEADER).
      (modify-frame-parameters
       frame `((romacs-pane-header . ,(and (not classic) (bound-and-true-p romacs-pane-header-mode)
                                           romacs-pane-header-style))
               (romacs-pane-header-header-line . ,(if classic 'replace
                                                    (or (bound-and-true-p romacs-pane-header-header-line) 'embed)))
               ,@params))
      ;; Toasts shown keep clear of where the headers are now.
      (when (and (bound-and-true-p romacs-layer--toasts) (fboundp 'romacs-layer--toast-stack))
        (romacs-layer--toast-stack)))
    (unless (equal romacs-chrome--last-dim next-dim)
      (setq romacs-chrome--last-dim next-dim)
      (run-hooks 'romacs-chrome-faces-functions))))

(defun romacs-chrome--style-sync (&rest _)
  "Publish the style in force, if it changed: once a theme's faces are
set (`romacs-chrome--set-faces')."
  (unless (equal (romacs-style-resolve) romacs-style--resolved)
    (romacs-chrome-apply)))

(defun romacs-chrome-refresh (&rest _)
  "Derive the chrome faces a theme leaves unset and apply the chrome to
the root frame: at startup and from `after-init-hook', so the chrome
follows the faces an init sets."
  (romacs-chrome--set-faces)
  (romacs-chrome-apply))

(define-minor-mode romacs-classic-chrome
  "Draw the root frame's windows as GNU does: no gaps, corners, hairlines,
focus edge, dimming or pane headers, and `window-divider-mode' off.  Off,
the `romacs-pane-' options and `romacs-pane-header-style' apply again."
  :global t
  :group 'romacs-chrome
  (when (and romacs-classic-chrome (bound-and-true-p window-divider-mode))
    (window-divider-mode -1))
  (romacs-chrome-apply))

(defun romacs-chrome-top (&optional frame)
  "Where a layer of FRAME (default the root frame) anchored at its top
starts, in the native pixels child frames are placed in: below the tab
bar and the headers of the panes at the top, inside the internal border."
  (let* ((root (or frame (romacs-chrome--root-frame)))
         (top (nth 1 (window-edges (frame-root-window root) nil nil t)))
         (header 0))
    (dolist (window (window-list root 'never))
      (when (= (nth 1 (window-edges window nil nil t)) top)
        (setq header (max header (window-tab-line-height window)))))
    (+ top header)))

(defun romacs-chrome-bottom (&optional frame except)
  "Where a layer of FRAME (default the root frame) anchored at its bottom
ends, in the native pixels child frames are placed in: the bottom of the
root window, the top of the minibuffer line or, with no line, the frame's
bottom inside its internal border; or the top of the layer hosting the
minibuffer, unless it is EXCEPT, where that layer reaches below it.  That
layer is a child frame (`romacs--minibuffer-host'), which the root
window's edges know nothing of."
  (let* ((root (or frame (romacs-chrome--root-frame)))
         (bottom (nth 3 (window-edges (frame-root-window root) nil nil t)))
         (host (romacs--minibuffer-host)))
    (when (and host (not (eq host except)) (eq (frame-parent host) root) (frame-visible-p host))
      (let ((top (cdr (frame-position host))))
        (when (> (+ top (frame-pixel-height host)) bottom)
          (setq bottom (min bottom top)))))
    bottom))

(defun romacs-chrome-state (&optional frame)
  "The chrome FRAME (default the root frame) shows, as a plist."
  (let ((frame (or frame (romacs-chrome--root-frame))))
    (list :classic (and (bound-and-true-p romacs-classic-chrome) t)
          :gap romacs-pane-gap :radius romacs-pane-radius :dim romacs-pane-dim
          :right-divider (frame-right-divider-width frame)
          :bottom-divider (frame-bottom-divider-width frame)
          :internal-border (frame-internal-border-width frame)
          :pane-radius (or (frame-parameter frame 'romacs-pane-radius) 0)
          :pane-dim (or (frame-parameter frame 'romacs-pane-dim) 0.0)
          :focus (and (frame-parameter frame 'romacs-pane-chrome) (face-foreground 'romacs-pane-focus frame t))
          :border (and (frame-parameter frame 'romacs-pane-chrome) (face-foreground 'romacs-pane-border frame t))
          :pane-header (frame-parameter frame 'romacs-pane-header)
          :pane-header-header-line (frame-parameter frame 'romacs-pane-header-header-line))))

(add-hook 'enable-theme-functions #'romacs-chrome--set-faces)
(add-hook 'disable-theme-functions #'romacs-chrome--set-faces)
(add-hook 'after-init-hook #'romacs-chrome-refresh)

(provide 'romacs-chrome)
;;; romacs-chrome.el ends here

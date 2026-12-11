;;; romacs-ui-faces.el --- The in-buffer UI kit's theme-derived faces  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The faces of lisp/ui/romacs-ui.el's rules, pills, chips, hues, callouts
;; and motion marks.  Each `defface' inherits a semantic face, so batch
;; and a theme without colours still draw; on a graphic display
;; `romacs-ui-faces-derive' computes their colours from the theme's own
;; (default, glow, glass, `success', `warning', `error', `shadow') and the
;; Oklch hue wheel, its states kept apart in hue (error red, warning
;; amber, info cyan, success green; the mark in the accent), every
;; foreground floored for contrast against what it is drawn over: the
;; buffer, and the floating glass a badge shows on.
;; They follow every theme switch on `romacs-chrome-faces-functions'.
;;
;; Derivation is pure: `romacs-ui-faces-derive' maps a plist of colours to
;; (FACE . ATTRIBUTES); `romacs-ui-faces-refresh' reads the theme and
;; applies what changed.

;;; Code:

(require 'cl-lib)
(require 'romacs-theme)
(require 'romacs-faces)

(defvar romacs-chrome-faces-functions)
(declare-function romacs-chrome--chromatic "romacs-chrome" (color))
(declare-function romacs-color-from-oklab "crates/romacs-vm/src/prims/colour.rs" (lab))
(declare-function romacs-color--oklch "crates/romacs-vm/src/prims/colour.rs" (l chroma hue))
(declare-function romacs-color-oklab "crates/romacs-vm/src/prims/colour.rs" (hex))

(defgroup romacs-ui nil
  "Romacs's shared in-buffer UI kit: rules, pills, chips, callouts, motion."
  :group 'romacs)

(defconst romacs-ui-tones '(accent info success warning error muted)
  "The tones pills and chips come in, each a theme role.")

(defconst romacs-ui-callout-tones '(info warning note error)
  "The tones a callout comes in.")

(defconst romacs-ui-hues '(20 65 110 155 200 245 290 335)
  "Oklch hues, in degrees, of `romacs-ui-hue-faces': eight, 45 degrees
apart round the whole wheel, so no two keys' colours are near.  They tell
keys apart and mean nothing: the first is a red as near an error's as
any, which only the states (`romacs-ui-faces--states') keep apart.")

(defconst romacs-ui-faces--fallbacks
  '((accent . romacs-layer-glow) (info . font-lock-type-face) (success . success)
    (warning . warning) (error . error) (muted . shadow) (note . romacs-layer-glow))
  "What each tone's faces inherit until a theme gives them colours.")

;;;; Faces

(defface romacs-ui-rule '((t :inherit shadow))
  "A crisp hairline rule: the GPU draws it in this face's foreground.")

(defface romacs-ui-rule-accent '((t :inherit romacs-layer-glow))
  "An accented rule, in the theme's accent.")

(defface romacs-ui-rule-label '((t :inherit shadow))
  "The label and meta text of a labelled rule.")

(defface romacs-ui-pill '((t :inherit romacs-layer-glass))
  "A lifted glass pill: a band standing off the buffer's background.")

(defface romacs-ui-chip '((t :inherit shadow :box (:line-width (-1 . -1))))
  "A compact chip with a 1px inset hairline box.")

(defun romacs-ui-faces--tone-face (kind tone)
  "The face of KIND (`pill', `chip', `callout' or `callout-rail') in TONE."
  (intern (format "romacs-ui-%s-%s" kind tone)))

(dolist (tone romacs-ui-tones)
  (let ((base (alist-get tone romacs-ui-faces--fallbacks)))
    (custom-declare-face (intern (format "romacs-ui-%s" tone)) `((t :inherit ,base))
                         (format "Text in the %s tone, legible on the background." tone) :group 'romacs-ui)
    (custom-declare-face (romacs-ui-faces--tone-face 'pill tone)
                         `((t :inherit (,base romacs-ui-pill)))
                         (format "A glass pill in the %s tone." tone) :group 'romacs-ui)
    (custom-declare-face (romacs-ui-faces--tone-face 'chip tone)
                         `((t :inherit ,base :box (:line-width (-1 . -1))))
                         (format "A boxed chip in the %s tone." tone) :group 'romacs-ui)))

(defconst romacs-ui-hue-faces
  (vconcat (mapcar (lambda (i) (intern (format "romacs-ui-hue-%d" i)))
                   (number-sequence 0 (1- (length romacs-ui-hues)))))
  "One face per hue of `romacs-ui-hues'; `romacs-ui-hue-face' picks one by key.")

(let ((fallbacks [font-lock-constant-face font-lock-string-face font-lock-type-face
                  font-lock-function-name-face font-lock-keyword-face font-lock-variable-name-face
                  font-lock-builtin-face font-lock-preprocessor-face]))
  (dotimes (i (length romacs-ui-hue-faces))
    (custom-declare-face (aref romacs-ui-hue-faces i) `((t :inherit ,(aref fallbacks i)))
                         (format "Hue %d of the Oklch wheel, legible on the background." i)
                         :group 'romacs-ui)))

(defface romacs-ui-kv-label '((t :inherit shadow))
  "The label column of a key-value block.")

(defface romacs-ui-section-heading '((t :inherit bold))
  "A section heading's title.")

(defface romacs-ui-callout-rail '((t :inherit romacs-layer-glow))
  "A callout's left rail, in the accent where its tone gives no colour.")

(dolist (tone romacs-ui-callout-tones)
  (let ((base (alist-get tone romacs-ui-faces--fallbacks)))
    (custom-declare-face (romacs-ui-faces--tone-face 'callout tone) '((t :extend t))
                         (format "A %s callout's tinted band." tone) :group 'romacs-ui)
    (custom-declare-face (romacs-ui-faces--tone-face 'callout-rail tone)
                         `((t :inherit (,base romacs-ui-callout-rail)))
                         (format "A %s callout's rail and title." tone) :group 'romacs-ui)))

(defface romacs-ui-mark '((t :inherit romacs-layer-glow :weight bold))
  "The Romacs mark's R: the theme's accent, never an error's red, legible
on the background.")

(defface romacs-ui-mark-accent '((t :inherit romacs-layer-glow))
  "The Romacs mark's luminous companion (its glints), near its R's colour.")

(defface romacs-ui-beacon '((t :inherit success))
  "A status beacon's dot.")

(defface romacs-ui-flash '((t :inherit romacs-layer-glow))
  "The colour a flash washes text in.")

(defface romacs-ui-row-active '((t))
  "A list's row at point in the focused window: the current line's band,
lifted to a visible minimum on low-contrast dark themes.  Unset until the
theme derives it, so `romacs-list-row' falls back on `hl-line'.")

(defface romacs-ui-row-inactive '((t))
  "A row at point in an unfocused window: the focused row's band, calmed
to half its lift off the background.  Unset until the theme derives it,
so a face inheriting it first falls back on the next face it inherits.")

(defface romacs-ui-row-marked '((t))
  "A marked row: a calm, low-chroma band in a hue apart from the current
line's, never louder than the focused row.  Unset until the theme derives
it, so a face inheriting it first falls back on the next face it inherits.")

(defface romacs-ui-row-marked-active '((t))
  "A marked row that is also the focused window's row at point: combines
the marked hue with a clear lift above both the cursor row and an
unfocused marked row.")

(defface romacs-ui-row-marked-indicator '((t :inherit romacs-ui-info))
  "The gutter glyph of a marked row, harmonized with `romacs-ui-row-marked'.")

(defface romacs-ui-row-muted '((t :inherit romacs-ui-muted))
  "Secondary metadata and dimmed text inside list tables: mixed toward the
pane background so it steps clearly back from primary text on low-contrast
dark and light themes too, without the glass-surface floor of `romacs-ui-muted'.")

;;;; Colours

(defun romacs-ui-hue-colour (degrees &optional bg fg contrast)
  "The colour at Oklch hue DEGREES that reads on BG at CONTRAST (5.5:1 by
default), one chroma for every hue, so that hues alone tell colours apart.
BG and FG, #rrggbb, default to the theme's.  It starts nearer BG than FG
and moves toward FG only until it reads: a light theme's colours stay
colours, not near-black.  Nil when the theme has no colours."
  (let ((fg (or fg (romacs-color-hex (face-foreground 'default nil t))))
        (bg (or bg (romacs-color-hex (face-background 'default nil t))))
        (contrast (or contrast 5.5)))
    (when (and fg bg)
      (let* ((fl (car (romacs-color-oklab fg)))
             (bl (car (romacs-color-oklab bg)))
             (step (if (> fl bl) 0.01 -0.01))
             (hue (* degrees (/ float-pi 180)))
             (lightness (+ bl (* 0.4 (- fl bl))))
             (colour nil))
        ;; Lightness alone moves, in Oklch, so the chroma that tells hues
        ;; apart stays as far as the gamut allows.
        (while (progn (setq colour (romacs-color-from-oklab (romacs-color--oklch lightness 0.13 hue)))
                      (and (< (romacs-color-contrast colour bg) contrast) (< 0 lightness 1)))
          (setq lightness (+ lightness step)))
        colour))))

(defun romacs-ui-faces--on (colour backgrounds minimum)
  "COLOUR floored at MINIMUM on every one of BACKGROUNDS, or nil."
  (and colour (romacs-color-floor-on colour (delq nil backgrounds) minimum)))

(defconst romacs-ui-faces--tint-step '(0.045 . -0.035)
  "How far, in Oklch lightness, a callout's band stands off the
background: (DARK . LIGHT), lighter on a dark theme, darker on a light one.")

(defconst romacs-ui-faces--tint-floor 0.2
  "The least Oklch lightness of a dark theme's callout band: near black a
step of `romacs-ui-faces--tint-step' would still be black.")

(defconst romacs-ui-faces--tint-chroma 0.03
  "The low Oklch chroma of a callout's band, in its tone's hue.")

(defun romacs-ui-faces--tint (bg tone fg)
  "BG's callout band in TONE's hue: one fixed Oklch lightness step off BG
\=(`romacs-ui-faces--tint-step', at least `romacs-ui-faces--tint-floor'
on a dark theme) at one low chroma, so every theme's callouts weigh the
same.  The step shrinks only as far as FG must still read on it at 7:1,
or at 85% of a low-contrast theme's own contrast."
  (pcase-let* ((`(,l . ,_) (romacs-color-oklab bg))
               (step (if (< l 0.5) (max (car romacs-ui-faces--tint-step) (- romacs-ui-faces--tint-floor l))
                       (cdr romacs-ui-faces--tint-step)))
               (hue (romacs-ui-faces--hue tone))
               (floor (min 7.0 (* 0.85 (romacs-color-contrast fg bg))))
               (tint nil))
    (while (progn (setq tint (romacs-color-from-oklab
                              (romacs-color--oklch (+ l step) (if hue romacs-ui-faces--tint-chroma 0)
                                                   (* (or hue 0) (/ float-pi 180)))))
                  (and (< (romacs-color-contrast fg tint) floor) (> (abs step) 0.006)))
      (setq step (* step 0.8)))
    tint))

(defun romacs-ui-faces--surface (bg fg)
  "The pills' lifted surface: BG banded toward FG, as `romacs-color-band'."
  (or (romacs-color-band bg fg 1.15) (romacs-color-mix bg fg 0.12)))

;;;; Semantic states

(defconst romacs-ui-faces--states
  '((error (340 . 45) 25 15 35)
    (warning (50 . 95) 75 85 100 65)
    (info (195 . 235) 215 195 250 185 260)
    (success (115 . 175) 145 130 160 120 170))
  "Each state's hue band, (FROM . TO) in Oklch degrees round the wheel, and
the hues it is derived at, best first, when the theme's colour for it
falls outside the band or near another state's or the accent: an amber
accent moves warning to a yellow gold, a cyan one info to cobalt.")

(defconst romacs-ui-faces--light-states
  '((warning (72 . 100) 82 75 95))
  "States whose band and hues differ on a light background, as in
`romacs-ui-faces--states': there the contrast floor darkens an orange
amber toward an error's brown red, so warning keeps to a yellow ochre.")

(defun romacs-ui-faces--hue (colour &optional chroma)
  "COLOUR's Oklch hue in degrees; nil for a grey, which has none, or for a
colour of no more than CHROMA (0.035 by default)."
  (when colour
    (pcase-let ((`(,_ ,a ,b) (romacs-color-oklab colour)))
      (and (> (sqrt (+ (* a a) (* b b))) (or chroma 0.035))
           (mod (* (atan b a) (/ 180 float-pi)) 360)))))

(defun romacs-ui-faces--light-p (bg)
  "Whether BG, #rrggbb, is a light background: Oklch lightness over a half."
  (> (car (romacs-color-oklab bg)) 0.5))

(defun romacs-ui-faces--apart-p (hue others &optional degrees)
  "Whether HUE is DEGREES (30 by default) or more round the wheel from
each hue of OTHERS (nil ones ignored)."
  (cl-every (lambda (other)
              (or (null other)
                  (let ((d (mod (abs (- hue other)) 360))) (>= (min d (- 360 d)) (or degrees 30)))))
            others))

(defun romacs-ui-faces--in-band-p (hue band)
  "Whether HUE lies in BAND, (FROM . TO) round the wheel."
  (if (<= (car band) (cdr band)) (<= (car band) hue (cdr band))
    (or (>= hue (car band)) (<= hue (cdr band)))))

(defun romacs-ui-faces--farthest (hues avoid)
  "The first of HUES 30 degrees or more from each of AVOID, else the one
farthest from the nearest of them."
  (let ((gap (lambda (h) (apply #'min 360 (mapcar (lambda (o) (let ((d (mod (abs (- h o)) 360))) (min d (- 360 d))))
                                                  (delq nil (copy-sequence avoid)))))))
    (or (cl-find-if (lambda (h) (romacs-ui-faces--apart-p h avoid)) hues)
        (car (sort (copy-sequence hues) (lambda (a b) (> (funcall gap a) (funcall gap b))))))))

(defun romacs-ui-faces--state (colours state avoid)
  "STATE's colour from COLOURS: the theme's when its hue is in STATE's
band and apart from the hues AVOID, else one derived at the first of its
hues apart from them (`romacs-ui-faces--farthest'), floored for the
background.  A light background takes `romacs-ui-faces--light-states'
first; on a dark one a derived warning is a little brighter, to stand
off an amber."
  (pcase-let* ((bg (plist-get colours :bg))
               (light (romacs-ui-faces--light-p bg))
               (`(,band . ,hues) (or (and light (alist-get state romacs-ui-faces--light-states))
                                     (alist-get state romacs-ui-faces--states)))
               (theme (plist-get colours (intern (format ":%s" state))))
               (hue (romacs-ui-faces--hue theme)))
    (if (and hue (romacs-ui-faces--in-band-p hue band) (romacs-ui-faces--apart-p hue avoid))
        theme
      (romacs-ui-hue-colour (romacs-ui-faces--farthest hues avoid) bg (plist-get colours :fg)
                            (if (and (eq state 'warning) (not light)) 7.0 4.5)))))

(defun romacs-ui-faces--mark (colours error)
  "The mark's colour from COLOURS: the accent while 35 degrees or more
from ERROR's hue, else a derived gold, so the R never reads as an alarm."
  (let* ((accent (plist-get colours :accent)) (hue (romacs-ui-faces--hue accent)))
    (if (and hue (romacs-ui-faces--apart-p hue (list (romacs-ui-faces--hue error)) 35))
        accent
      (romacs-ui-hue-colour 75 (plist-get colours :bg) (plist-get colours :fg) 4.5))))

(defun romacs-ui-faces--semantic (colours)
  "COLOURS with distinct states: error red, warning amber, info cyan and
success green, each 30 degrees or more from the others and the accent
\(`romacs-ui-faces--state'), and the mark in the accent."
  (let* ((hue #'romacs-ui-faces--hue)
         (accent (funcall hue (plist-get colours :accent)))
         (red (romacs-ui-faces--state colours 'error nil))
         (warning (romacs-ui-faces--state colours 'warning (list (funcall hue red) accent)))
         (info (romacs-ui-faces--state colours 'info (list accent (funcall hue red) (funcall hue warning))))
         (success (romacs-ui-faces--state colours 'success (list accent (funcall hue warning) (funcall hue info)))))
    (append (list :error red :warning warning :info info :success success
                  :mark (romacs-ui-faces--mark colours red))
            colours)))

(defun romacs-ui-faces-states (colours)
  "COLOURS, a plist as `romacs-ui-faces-derive' takes, with its :error,
:warning, :info and :success kept apart in hue (`romacs-ui-faces--semantic'):
a warning amber on every theme, never an error's red nor a grey."
  (romacs-ui-faces--semantic
   (if (plist-get colours :accent) colours (plist-put (copy-sequence colours) :accent (plist-get colours :fg)))))

;;;; Derivation

(defun romacs-ui-faces--tone (colours tone)
  "TONE's source colour in COLOURS (`romacs-ui-faces-derive')."
  (pcase tone
    ('note (or (plist-get colours :note) (plist-get colours :accent)))
    ('muted (or (plist-get colours :muted) (romacs-color-mix (plist-get colours :fg) (plist-get colours :bg) 0.45)))
    (_ (or (plist-get colours (intern (format ":%s" tone))) (plist-get colours :accent)))))

(defun romacs-ui-faces--rules (colours)
  "The rule faces' attributes from COLOURS."
  (let ((bg (plist-get colours :bg)) (fg (plist-get colours :fg)) (glass (plist-get colours :glass)))
    `((romacs-ui-rule :foreground ,(romacs-ui-faces--on (romacs-color-mix bg fg 0.26) (list bg glass) 1.6))
      (romacs-ui-rule-accent :foreground ,(romacs-ui-faces--on (plist-get colours :accent) (list bg glass) 3.0))
      (romacs-ui-rule-label :foreground ,(romacs-ui-faces--on (romacs-color-mix fg bg 0.4) (list bg glass) 4.5)))))

(defun romacs-ui-faces--pills (colours)
  "The pill faces' attributes from COLOURS: tone text on a lifted surface,
inset a pixel all round in the background, so pills on lines one under
another stand apart instead of fusing into one column."
  (let* ((bg (plist-get colours :bg)) (fg (plist-get colours :fg))
         (surface (romacs-ui-faces--surface bg fg)))
    (cons `(romacs-ui-pill :background ,surface :foreground ,(romacs-ui-faces--on fg (list surface) 7.0)
                           :box (:line-width (-1 . -1) :color ,bg))
          (mapcar (lambda (tone)
                    (list (romacs-ui-faces--tone-face 'pill tone) :inherit 'romacs-ui-pill
                          :foreground (romacs-ui-faces--on (romacs-ui-faces--tone colours tone) (list surface) 4.5)
                          :weight (if (eq tone 'muted) 'normal 'semibold)))
                  romacs-ui-tones))))

(defun romacs-ui-faces--chip (colours tone)
  "TONE's chip attributes from COLOURS: tone text, a hairline box of it."
  (let* ((bg (plist-get colours :bg)) (glass (plist-get colours :glass))
         (ink (romacs-ui-faces--on (if tone (romacs-ui-faces--tone colours tone) (plist-get colours :fg))
                                   (list bg glass) 4.5)))
    (list :foreground ink
          :box (list :line-width '(-1 . -1)
                     :color (romacs-ui-faces--on (romacs-color-mix bg ink 0.5) (list bg glass) 2.0)))))

(defun romacs-ui-faces--chips (colours)
  "The chip faces' attributes from COLOURS."
  (cons (cons 'romacs-ui-chip (romacs-ui-faces--chip colours 'muted))
        (mapcar (lambda (tone) (cons (romacs-ui-faces--tone-face 'chip tone) (romacs-ui-faces--chip colours tone)))
                romacs-ui-tones)))

(defconst romacs-ui-faces--starved-chroma 0.1
  "The Oklch chroma under which a light theme's hue reads lighter, at
4.5:1 (`romacs-ui-faces--hues').")

(defun romacs-ui-faces--hues (colours)
  "The hue wheel's attributes from COLOURS.  On a light background a hue
the gamut starves of chroma at 5.5:1 (`romacs-ui-faces--starved-chroma':
teal) reads at 4.5:1, lighter, so lightness keeps it from its neighbours."
  (let* ((bg (plist-get colours :bg)) (fg (plist-get colours :fg))
         (light (romacs-ui-faces--light-p bg)) (i -1))
    (mapcar (lambda (hue)
              (let ((colour (romacs-ui-hue-colour hue bg fg)))
                (when (and light (not (romacs-ui-faces--hue colour romacs-ui-faces--starved-chroma)))
                  (setq colour (romacs-ui-hue-colour hue bg fg 4.5)))
                (list (aref romacs-ui-hue-faces (setq i (1+ i))) :foreground colour)))
            romacs-ui-hues)))

(defun romacs-ui-faces--callouts (colours)
  "The callout bands' and rails' attributes from COLOURS."
  (let ((bg (plist-get colours :bg)) (fg (plist-get colours :fg)))
    (cons `(romacs-ui-callout-rail :foreground ,(romacs-ui-faces--on (plist-get colours :accent) (list bg) 3.0))
          (mapcan (lambda (tone)
                    (let* ((ink (romacs-ui-faces--tone colours tone))
                           (tint (romacs-ui-faces--tint bg ink fg)))
                      (list (list (romacs-ui-faces--tone-face 'callout tone) :background tint :extend t)
                            (list (romacs-ui-faces--tone-face 'callout-rail tone) :weight 'bold
                                  :foreground (romacs-ui-faces--on ink (list tint) 4.5)))))
                  romacs-ui-callout-tones))))

(defun romacs-ui-faces--structure (colours)
  "The tone text, key-value, heading and motion faces' attributes from COLOURS."
  (let* ((bg (plist-get colours :bg)) (fg (plist-get colours :fg)) (glass (plist-get colours :glass))
         (on (list bg glass)))
    `(,@(mapcar (lambda (tone) (list (intern (format "romacs-ui-%s" tone))
                                     :foreground (romacs-ui-faces--on (romacs-ui-faces--tone colours tone) on 4.5)))
                romacs-ui-tones)
      (romacs-ui-kv-label :foreground ,(romacs-ui-faces--on (romacs-color-mix fg bg 0.42) on 4.5))
      (romacs-ui-section-heading :weight bold :foreground ,(romacs-ui-faces--on fg on 7.0))
      (romacs-ui-mark :weight bold :foreground ,(romacs-ui-faces--on (plist-get colours :mark) on 3.0))
      (romacs-ui-mark-accent :foreground ,(romacs-ui-faces--on (romacs-color-mix (plist-get colours :mark) fg 0.35) on 3.0))
      (romacs-ui-beacon :foreground ,(romacs-ui-faces--on (plist-get colours :success) on 3.0))
      (romacs-ui-flash :foreground ,(plist-get colours :accent)))))

(defconst romacs-ui-faces--active-lift '(1.38 . 1.22)
  "The least contrast, (DARK . LIGHT), a focused list row's band stands
off the background with, so the cursor row clearly leads marked rows and
its halved inactive band stays visible on muted dark themes too.")

(defun romacs-ui-faces--row-active (bg hl-line fg)
  "The band of a focused list's row at point: HL-LINE lifted toward FG
until it stands at least `romacs-ui-faces--active-lift' off BG."
  (let* ((light (romacs-ui-faces--light-p bg))
         (target (if light (cdr romacs-ui-faces--active-lift) (car romacs-ui-faces--active-lift)))
         (band hl-line))
    (if (>= (romacs-color-contrast band bg) target)
        band
      (let ((low 0.0) (high 0.5))
        (dotimes (_ 10)
          (let ((mid (/ (+ low high) 2.0)))
            (if (< (romacs-color-contrast (romacs-color-mix band fg mid) bg) target)
                (setq low mid)
              (setq high mid))))
        (romacs-color-mix band fg high)))))

(defun romacs-ui-faces--row-inactive (bg active)
  "The band of a row at point in an unfocused window: mixed from BG toward
ACTIVE to half of ACTIVE's contrast lift off BG, so it is clearly calmer
than the active row yet still visible on every theme."
  (let ((target (1+ (* 0.50 (1- (romacs-color-contrast active bg)))))
        (low 0.0) (high 1.0))
    (dotimes (_ 10)
      (let ((mid (/ (+ low high) 2.0)))
        (if (< (romacs-color-contrast (romacs-color-mix bg active mid) bg) target)
            (setq low mid)
          (setq high mid))))
    (romacs-color-mix bg active high)))

(defconst romacs-ui-faces--marked-lift '(1.14 . 1.07)
  "The contrast, (DARK . LIGHT), a marked row's band stands off the
background with: a quiet hue wash under half the active cursor's lift.")

(defconst romacs-ui-faces--marked-active-lift '(1.54 . 1.32)
  "The contrast, (DARK . LIGHT), of a marked row under the focused cursor:
keeps the marked hue while adding a full cursor step above both an
unfocused marked row and an unmarked cursor row.")

(defconst romacs-ui-faces--marked-chroma '(0.026 . 0.020)
  "The low Oklch chroma, (DARK . LIGHT), of marked-row bands.")

(defun romacs-ui-faces--marked-band (bg tone fg &optional lifts)
  "A marked row's band in TONE's hue: stepped from BG's Oklch lightness
at calm chroma (`romacs-ui-faces--marked-chroma') until it stands LIFTS
\=(default `romacs-ui-faces--marked-lift') off BG, as long as FG still
reads on it at 4.5:1."
  (let* ((light (romacs-ui-faces--light-p bg))
         (lifts (or lifts romacs-ui-faces--marked-lift))
         (target (if light (cdr lifts) (car lifts)))
         (chroma (if light (cdr romacs-ui-faces--marked-chroma) (car romacs-ui-faces--marked-chroma)))
         (step (if light -0.004 0.004))
         (hue (romacs-ui-faces--hue tone))
         (rad (* (or hue 0) (/ float-pi 180)))
         (l (car (romacs-color-oklab bg)))
         (band (romacs-color-from-oklab (romacs-color--oklch l (if hue chroma 0) rad)))
         (next nil))
    (while (and (< (romacs-color-contrast band bg) target)
                (setq l (+ l step))
                (<= 0.0 l 1.0)
                (setq next (romacs-color-from-oklab (romacs-color--oklch l (if hue chroma 0) rad)))
                (>= (romacs-color-contrast fg next) 4.5))
      (setq band next))
    band))

(defun romacs-ui-faces--marked-hue (colours)
  "The colour of COLOURS whose hue a marked row's band takes: info's, else
success's where info's is within 40 degrees of a chromatic current-line
band (a near-neutral grey `hl-line' never blocks the cool info hue)."
  (let ((info (plist-get colours :info))
        (hl-line (romacs-ui-faces--hue (plist-get colours :hl-line) 0.025)))
    (if (romacs-ui-faces--apart-p (romacs-ui-faces--hue info 0) (list hl-line) 40)
        info
      (plist-get colours :success))))

(defun romacs-ui-faces--tables (colours)
  "The tables' faces' attributes from COLOURS: sort indicator, hover,
focused and unfocused row bands (`romacs-ui-row-active', `-inactive'),
and marked-row bands (`romacs-ui-row-marked', `-marked-active',
`-marked-indicator') in one hue apart from the current line's."
  (let* ((bg (plist-get colours :bg)) (fg (plist-get colours :fg)) (hl-line (plist-get colours :hl-line))
         (active (and hl-line (romacs-ui-faces--row-active bg hl-line fg)))
         (mark-hue (romacs-ui-faces--marked-hue colours))
         (mark-band (romacs-ui-faces--marked-band bg mark-hue fg))
         (mark-active (romacs-ui-faces--marked-band bg mark-hue fg romacs-ui-faces--marked-active-lift))
         (grounds (delq nil (list bg active mark-band mark-active))))
    `((tabulated-list-sort-indicator :foreground ,(romacs-ui-faces--on (plist-get colours :accent) (list bg) 4.5))
      (tabulated-list-header-hover :background ,(romacs-ui-faces--surface bg fg))
      (romacs-ui-row-marked :background ,mark-band :extend t)
      (romacs-ui-row-marked-active :background ,mark-active :extend t)
      (romacs-ui-row-marked-indicator :foreground ,(romacs-ui-faces--on mark-hue grounds 4.5))
      (romacs-ui-row-muted :foreground ,(romacs-ui-faces--on (romacs-color-mix fg bg 0.33) (list bg) 3.5))
      ,@(and active `((romacs-ui-row-active :background ,active :extend t)
                      (romacs-ui-row-inactive :background ,(romacs-ui-faces--row-inactive bg active) :extend t))))))

(defun romacs-ui-faces-derive (colours)
  "The kit's faces as ((FACE . ATTRIBUTES) ...) for COLOURS, a plist of
#rrggbb colours: :bg and :fg (required, else nil), :glass (the floating
layers' background), :accent, :info, :note, :success, :warning, :error,
:muted, :hl-line (the current line's band).  The states are kept
apart and the mark takes the accent (`romacs-ui-faces--semantic').
Pure: every foreground is floored for contrast against the backgrounds
it is drawn on."
  (when (and (plist-get colours :bg) (plist-get colours :fg))
    (let ((colours (romacs-ui-faces--semantic
                    (if (plist-get colours :accent) colours
                      (plist-put (copy-sequence colours) :accent (plist-get colours :fg))))))
      (append (romacs-ui-faces--rules colours) (romacs-ui-faces--pills colours)
              (romacs-ui-faces--chips colours) (romacs-ui-faces--hues colours)
              (romacs-ui-faces--callouts colours) (romacs-ui-faces--structure colours)
              (romacs-ui-faces--tables colours)))))

;;;; The theme's colours

(defun romacs-ui-faces--hex (face &optional background)
  "FACE's realised foreground, or background when BACKGROUND, as #rrggbb;
nil for a face not defined."
  (and (facep face)
       (romacs-color-hex (if background (face-background face nil t) (face-foreground face nil t)))))

(defun romacs-ui-faces--accent ()
  "The theme's accent: its glow when that has a hue, else its link, else text."
  (let ((glow (romacs-ui-faces--hex 'romacs-layer-glow)) (link (romacs-ui-faces--hex 'link)))
    (or (and (fboundp 'romacs-chrome--chromatic)
             (or (and glow (romacs-chrome--chromatic glow)) (and link (romacs-chrome--chromatic link))))
        glow link)))

(defun romacs-ui-faces-colours ()
  "The theme's colours `romacs-ui-faces-derive' takes, read from its faces."
  (let ((bg (romacs-ui-faces--hex 'default t)) (fg (romacs-ui-faces--hex 'default)))
    (list :bg bg :fg fg
          :glass (romacs-ui-faces--hex 'romacs-layer-glass t)
          :accent (romacs-ui-faces--accent)
          :note (and bg fg (romacs-ui-hue-colour 295 bg fg))
          :success (romacs-ui-faces--hex 'success) :warning (romacs-ui-faces--hex 'warning)
          :error (romacs-ui-faces--hex 'error) :muted (romacs-ui-faces--hex 'shadow)
          :hl-line (romacs-ui-faces--hex 'hl-line t))))

(defun romacs-ui-faces--set (face attributes)
  "Make ATTRIBUTES, those with a value, FACE's default spec, when it changed."
  (let* ((kept (cl-loop for (key value) on attributes by #'cddr when value append (list key value)))
         (spec `((t ,@kept))))
    (when (and kept (facep face) (not (equal spec (get face 'face-defface-spec))))
      (face-spec-set face spec 'face-defface-spec))))

(defun romacs-ui-faces-refresh (&rest _)
  "Give the kit's faces the theme's colours (`romacs-ui-faces-derive').
On `romacs-chrome-faces-functions', once the chrome set the glow and glass;
a display without colours (batch) keeps their inherited specs."
  (pcase-dolist (`(,face . ,attributes) (romacs-ui-faces-derive (romacs-ui-faces-colours)))
    (romacs-ui-faces--set face attributes)))

(add-hook 'romacs-chrome-faces-functions #'romacs-ui-faces-refresh)
;; `hl-line' is defined as a list first highlights a row.
(with-eval-after-load 'hl-line (romacs-ui-faces-refresh))
(romacs-ui-faces-refresh)

(provide 'romacs-ui-faces)
;;; romacs-ui-faces.el ends here

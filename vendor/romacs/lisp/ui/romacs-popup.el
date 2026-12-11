;;; romacs-popup.el --- Romacs's floating menus: one look and keyboard model  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Romacs's menus are layers (romacs-layer.el) of four kinds, each a
;; placement and a look from one table, `romacs-popup-look':
;;
;; `panel'    a key menu floating over the frame, centred above the status
;;            bar, sized to its text (which-key, keymap-popup); its room,
;;            `romacs-popup-room', is the frame's;
;; `cursor'   a chip or short menu after a buffer position (eval results);
;; `palette'  a centred prompt and list (romacs-complete's panel);
;; `hints'    the keys of an active transient map;
;; `viewer'   a centred picture or file (romacs-attach.el's viewer);
;; `drawer'   a full-height glass side panel docked to the left or right edge.
;;
;; A menu never takes focus: keys reach the command loop as in GNU,
;; through the map its caller activated.  Dismissing a menu hides it;
;; deactivating a map is its caller's.  A menu whose buffer has keys of
;; its own takes them while it shows (`romacs-popup-take-keys').  The Lisp APIs
;; packages call stay GNU's; only where and how a menu shows is Romacs's
;; (ledger/divergences VM2-MENU-LAYERS).  Their keys are laid out by
;; romacs-grid.el.

;;; Code:

(eval-when-compile (require 'cl-lib))
(require 'seq)
(require 'subr-x)
(require 'romacs-layer)
(require 'romacs-floater)
(require 'romacs-grid)
(require 'romacs-theme)

(defgroup romacs-popup nil
  "Romacs's floating menus."
  :group 'romacs-layer)

(defface romacs-popup '((t :inherit romacs-layer-glass))
  "A menu's text and background.")

(defface romacs-popup-key '((t :inherit romacs-layer-glow :weight bold))
  "A key in a menu, bold: the theme's accent, made legible on the menu's glass
\(`romacs-popup--key-spec').")

(defface romacs-popup-title '((t :inherit bold))
  "A menu's title.")

(defface romacs-popup-group-title '((t :inherit bold))
  "A group's title in a menu: the text's own colour, bold, above its
keys' labels in plain weight; dim is for what cannot be used.")

(defface romacs-popup-description '((t))
  "What a key in a menu does.")

(defface romacs-popup-dim '((t :inherit shadow))
  "A menu's secondary text.")

(declare-function romacs-color-floor-on "romacs-theme" (fg backgrounds minimum))

(defface romacs-popup-also '((t :inherit romacs-popup-dim))
  "The other keys a command in a key-hint card has, after its label: the
theme's dim text, made legible on the menu's glass (`romacs-popup-legible').")

(defface romacs-popup-drawer-header '((t :inherit romacs-popup :box nil))
  "A drawer's fixed top header band, seamless with its glass surface.")

(defface romacs-popup-drawer-footer '((t :inherit romacs-popup :box nil))
  "A drawer's pinned bottom footer band, separated by a hairline overline.")

(defconst romacs-popup-key-contrast 4.5
  "The contrast a menu's text keeps on its glass, WCAG AA for text.")

(defun romacs-popup-legible (color &optional contrast)
  "COLOR moved in lightness until it reads on the menus' glass (the
`romacs-popup' face's background) at CONTRAST, by default
`romacs-popup-key-contrast', as #RRGGBB; COLOR itself when either colour
is unknown.  For a caller's own colours on a menu: the glass, not the
editor's background, is what they are drawn over."
  (or (romacs-popup--floor color contrast) color))

(defun romacs-popup--floor (color &optional contrast)
  "COLOR legible on the menus' glass (`romacs-popup-legible'), or nil when
it or the glass is no colour the frame knows."
  (romacs-color-legible color (or (face-background 'romacs-popup nil t) (face-background 'default nil t))
                        (or contrast romacs-popup-key-contrast)))

(defun romacs-popup--set-spec (face spec)
  "Make SPEC FACE's default spec, unless it is already."
  (unless (equal spec (get face 'face-defface-spec))
    (face-spec-set face spec 'face-defface-spec)))

(defun romacs-popup--key-spec (&rest _)
  "Make `romacs-popup-key' the theme's accent (`romacs-layer-glow') and
`romacs-popup-also' its dim text, each legible on the menu's glass
\(`romacs-popup-legible'); a theme whose accent is a grey (a monochrome
one) gives its keys its link colour, else the text's.  Run from
`romacs-chrome-faces-functions', once the glow and glass are set."
  (let* ((accent (face-foreground 'romacs-layer-glow nil t))
         ;; A grey accent (a monochrome theme's) has no hue to set keys
         ;; apart from labels.
         (accent (or (romacs-chrome--chromatic accent)
                     ;; A grey accent: the theme's link colour, what it gives
                     ;; what can be acted on; else the text's own.
                     (romacs-chrome--chromatic (face-foreground 'link nil t))
                     (face-foreground 'default nil t)))
         ;; Only a colour the floor computed: an unknown one leaves the
         ;; face its inherited colour.
         (key (romacs-popup--floor accent))
         (also (romacs-popup--floor (face-foreground 'romacs-popup-dim nil t))))
    (romacs-popup--set-spec 'romacs-popup-key `((t :inherit romacs-layer-glow :weight bold ,@(and key (list :foreground key)))))
    (romacs-popup--set-spec 'romacs-popup-also `((t :inherit romacs-popup-dim ,@(and also (list :foreground also)))))
    (let ((rule (or (face-foreground 'romacs-popup-dim nil t) (face-foreground 'shadow nil t))))
      (romacs-popup--set-spec 'romacs-popup-drawer-footer
                              `((t :inherit romacs-popup :box nil ,@(and rule (list :overline rule))))))))

;; Whenever the chrome has derived the glow and the glass.
(add-hook 'romacs-chrome-faces-functions #'romacs-popup--key-spec)

(defvaralias 'romacs-popup-look 'romacs-floater-kinds
  "Each menu kind's look: corner radius and padding in pixels.")

(defvar romacs-popup--panels (make-hash-table :test 'eq)
  "BUFFER -> t for buffers shown as `panel' menus: while one shows, no
hints do.  A panel's hiding or its buffer's death removes it.")

(defvar romacs-popup-panel-functions nil
  "Functions called with no argument after a `panel' menu shows or hides,
so what depends on one being shown (transient-map hints) can follow.")

(defun romacs-popup--parameters (kind face &optional buffer)
  "The frame parameters of a KIND menu in FACE: its glass, or GNU's square
child frame while `romacs-layer-glass' is nil, and its interaction
\(`romacs-floater-interaction-parameters', BUFFER's while it takes keys)."
  (let ((look (alist-get kind romacs-popup-look)))
    `(,@(romacs-layer-glass-parameters romacs-layer-glass face
                                       (plist-get look :padding) (plist-get look :radius))
      ,@(romacs-floater-interaction-parameters kind buffer)
      (romacs-popup-kind . ,kind))))

(cl-defun romacs-popup-show (kind buffer &key anchor columns lines max-lines (face 'romacs-popup))
  "Show BUFFER as a KIND menu (see `romacs-popup-look') and return its
frame, or nil when it cannot show.  ANCHOR is a `cursor' menu's
\(WINDOW . POSITION), a `hints' menu's window (the selected one), a
`card''s top-left (LEFT . TOP) in pixels, a `palette''s when not centred.
COLUMNS and LINES size it, by default to BUFFER's text, at most
MAX-LINES lines (by default the kind's); FACE paints its background.
Run `romacs-floater-show-functions' once shown."
  (let* ((buffer (window-normalize-buffer buffer))
         (frame (romacs-layer--frame buffer)))
    (modify-frame-parameters frame (romacs-popup--parameters kind face buffer))
    (set-window-hscroll (frame-root-window frame) 0)
    (when-let* ((shown (romacs-layer-show buffer
                                          :position (pcase kind
                                                      ('panel 'float)
                                                      ('palette (if anchor `(pixel ,(car anchor) ,(cdr anchor)) 'center))
                                                      ('viewer 'center)
                                                      ('cursor `(at ,(car anchor) ,(cdr anchor)))
                                                      ('hints `(window-bottom ,(or anchor (selected-window))))
                                                      ('card `(pixel ,(car anchor) ,(cdr anchor)))
                                                      ('drawer `(drawer ,(or anchor 'left)))
                                                      (_ (error "Unknown menu kind %S" kind)))
                                          :columns columns :lines lines
                                          ;; A key menu is modal and may be taller than a
                                          ;; list: the frame less a few lines of its windows;
                                          ;; a card is laid out to fit already.
                                          :max-lines (cond (max-lines)
                                                           ((memq kind '(card viewer)) lines)
                                                           ((eq kind 'drawer)
                                                            (max romacs-layer-max-lines
                                                                 (frame-text-lines (romacs-layer--root-frame))))
                                                           ((and lines (eq kind 'panel)) lines)
                                                           ((eq kind 'panel)
                                                            (max romacs-layer-max-lines
                                                                 (- (frame-text-lines (romacs-layer--root-frame)) 4)))))))
      (when (eq kind 'panel)
        (unless (gethash buffer romacs-popup--panels)
          (puthash buffer t romacs-popup--panels)
          (with-current-buffer buffer (add-hook 'kill-buffer-hook #'romacs-popup--panel-killed nil t)))
        (run-hooks 'romacs-popup-panel-functions))
      (run-hook-with-args 'romacs-floater-show-functions shown kind)
      shown)))

(defun romacs-popup--panel-killed ()
  "Forget the current buffer's panel, as the buffer is killed, and tell
`romacs-popup-panel-functions' once its layer is gone."
  (remhash (current-buffer) romacs-popup--panels)
  (run-at-time 0 nil #'run-hooks 'romacs-popup-panel-functions))

(put 'romacs-popup--panel-killed 'permanent-local-hook t)

(defun romacs-popup-hide (buffer)
  "Hide the menu showing BUFFER through `romacs-floater-hide'; its frame is kept."
  (let* ((buf (get-buffer buffer))
         (panel (and buf (romacs-popup-panel-p buf)))
         (drawer (and buf (romacs-popup-drawer-p buf))))
    (romacs-floater-hide buffer)
    (when drawer (romacs-popup--unstyle-drawer-bands buf))
    (when panel
      (remhash buf romacs-popup--panels)
      (run-hooks 'romacs-popup-panel-functions))))

(defun romacs-popup--panel-shown-p ()
  "Non-nil while some `panel' menu shows: the first visible one ends the
walk over the registered ones."
  (catch 'shown
    (maphash (lambda (buffer _) (when (romacs-popup-panel-p buffer) (throw 'shown t))) romacs-popup--panels)))

(defun romacs-popup-kind-p (kind buffer)
  "Non-nil while BUFFER shows as a visible popup of KIND."
  (let ((frame (and (get-buffer buffer) (romacs-layer--frame-of (get-buffer buffer)))))
    (and frame (frame-visible-p frame) (eq (frame-parameter frame 'romacs-popup-kind) kind))))

(defun romacs-popup-panel-p (buffer)
  "Non-nil while BUFFER shows as a visible `panel' menu."
  (romacs-popup-kind-p 'panel buffer))

(defun romacs-popup-drawer-p (buffer)
  "Non-nil while BUFFER shows as a visible `drawer' menu."
  (romacs-popup-kind-p 'drawer buffer))

(defun romacs-popup-dismiss (&optional buffer)
  "Dismiss BUFFER's popup, ending key-taking when it owns the keys.
When BUFFER is nil, dismiss the popup currently taking keys."
  (romacs-floater-dismiss buffer #'romacs-popup-hide))

;;;; Hints: the keys of an active transient map

(defcustom romacs-popup-hints-delay 0.4
  "Idle seconds before an active transient map's keys show as hints."
  :type 'number)

(defcustom romacs-popup-hints-ignore '(universal-argument-map minibuffer-local-map)
  "Variables whose keymaps never show as hints."
  :type '(repeat symbol))

(defcustom romacs-popup-hints-strip '("windmove-" "text-scale-" "romacs-attach-edit-")
  "Prefixes dropped from a command's name in a hint."
  :type '(repeat string))

(defvar romacs-popup--hint-maps (make-hash-table :test 'eq :weakness 'key)
  "MAP -> its `set-transient-map' MESSAGE text, for every map activated.")


(defvar romacs-popup--hints-shown nil "The map whose hints show.")
(defvar romacs-popup--hints-place nil "Where they show: `romacs-popup--hints-place'.")
(defvar romacs-popup--hints-pending nil "The map a timer will show, and the timer.")
(defvar romacs-popup--hints-scheduled nil "A reconcile is scheduled.")

(defun romacs-popup--hints-buffer ()
  (or (get-buffer " *romacs-hints*")
      (with-current-buffer (get-buffer-create " *romacs-hints*")
        (setq-local mode-line-format nil header-line-format nil cursor-type nil truncate-lines t)
        (current-buffer))))

(defun romacs-popup--hint-target ()
  "The innermost registered map of `overriding-terminal-local-map' that
may show hints, or nil: none while a `panel' shows, an ignored map, or a
map activated with hints inhibited.  `internal-push-keymap' composes
\(keymap INNERMOST ... add-keymap-witness . OUTER); another map there
\(isearch's, set directly) has none."
  (when (and (bound-and-true-p romacs-popup-hints-mode)
             (> (hash-table-count romacs-popup--hint-maps) 0)
             (not (romacs-popup--panel-shown-p)))
    (let ((tail (cdr-safe overriding-terminal-local-map)) found)
      (while (and (consp tail) (not found) (keymapp (car tail)))
        (let ((map (car tail)))
          (when (and (gethash map romacs-popup--hint-maps)
                     (not (seq-some (lambda (v) (and (boundp v) (eq (symbol-value v) map))) romacs-popup-hints-ignore)))
            (setq found map)))
        (setq tail (cdr tail)))
      found)))

(defun romacs-popup--hint-label (binding)
  "What a hint says BINDING does, or nil to leave it out."
  (cond ((null binding) nil)
        ((keymapp binding) "+...")
        ((and (consp binding) (eq (car binding) 'menu-item)) (and (stringp (nth 1 binding)) (nth 1 binding)))
        ((symbolp binding)
         (let ((name (symbol-name binding)))
           (dolist (prefix romacs-popup-hints-strip name)
             (when (string-prefix-p prefix name) (setq name (substring name (length prefix)))))))
        ((functionp binding)
         (let ((doc (ignore-errors (documentation binding t))))
           (if (and doc (not (string-empty-p doc))) (car (split-string doc "\n")) "function")))))

(defun romacs-popup--hint-fragments (items)
  "ITEMS, character intervals (INDEX LO HI BINDING) in traversal order, as
the parts of each that no earlier one covers, (INDEX LO HI BINDING) in
ascending LO.  Each interval paints the units between the sorted bounds
that no earlier one painted, a union-find skipping painted units: N
intervals in O(N log N), whatever ranges and singletons mix."
  (let* ((sorted (sort (mapcan (lambda (item) (list (nth 1 item) (1+ (nth 2 item)))) items) #'<))
         (bounds (vconcat (let (unique) (dolist (b sorted (nreverse unique)) (unless (eql b (car unique)) (push b unique))))))
         (m (length bounds))
         (position (make-hash-table :test 'eql :size m))
         ;; NEXT[K]: the first unpainted unit from K; unit K is
         ;; [BOUNDS[K], BOUNDS[K+1]), the last bound only an end.
         (next (make-vector m 0))
         (painted (make-vector m nil))
         (find (lambda (k)
                 (while (/= (aref next k) k)
                   (aset next k (aref next (aref next k)))
                   (setq k (aref next k)))
                 k))
         fragments)
    (dotimes (k m) (puthash (aref bounds k) k position) (aset next k k))
    (dolist (item items)
      (let ((k (funcall find (gethash (nth 1 item) position)))
            (end (gethash (1+ (nth 2 item)) position)))
        (while (< k end)
          (aset painted k item)
          (aset next k (1+ k))
          (setq k (funcall find (1+ k))))))
    (let ((k 0))
      (while (< k (1- m))
        (let ((item (aref painted k)) (start k))
          (while (and (< (1+ k) (1- m)) (eq (aref painted (1+ k)) item)) (setq k (1+ k)))
          (when item (push (list (car item) (aref bounds start) (1- (aref bounds (1+ k))) (nth 3 item)) fragments))
          (setq k (1+ k)))))
    (nreverse fragments)))

(defun romacs-popup--keymap-value (map)
  "MAP, a keymap or a symbol whose function is one (autoloaded first, as
`map-keymap' does), as the list; else nil or MAP itself when it is no
symbol."
  (if (and map (symbolp map))
      (and (keymapp map)
           (let ((value (indirect-function map)))
             (when (autoloadp value) (setq value (autoload-do-load value map)))
             (and (keymapp value) (indirect-function value))))
    map))

(defun romacs-popup--walk-keymap (map function)
  "Call FUNCTION with (EVENT BINDING LEVEL CHAR-TABLE) for MAP's bindings,
its parents' and embedded maps' too, in `map-keymap''s order.  LEVEL
counts the runs of one map's own bindings; CHAR-TABLE is non-nil when
that run's map is a full one, its characters in a char-table or vector."
  (let ((level 0))
    (named-let walk ((map (romacs-popup--keymap-value map)))
      (while (consp map)
        (if (keymapp (car map))
            (progn (walk (romacs-popup--keymap-value (car map)))
                   (setq map (cdr map)))
          ;; A run of bindings after an embedded map has no head of its
          ;; own: `map-keymap-internal' takes it with one.
          (let* ((run (if (eq (car map) 'keymap) map (cons 'keymap map)))
                 (full (let ((tail (cdr run)) found)
                         (while (and (consp tail) (not found) (not (eq (car tail) 'keymap)) (not (keymapp (car tail))))
                           (setq found (or (char-table-p (car tail)) (vectorp (car tail))) tail (cdr tail)))
                         found))
                 (this (setq level (1+ level))))
            (setq map (map-keymap-internal (lambda (event binding) (funcall function event binding this full)) run))))
        (setq map (romacs-popup--keymap-value map))))))

(defun romacs-popup--order< (a b)
  "A before B, each (LEVEL CLASS VALUE), in that order of significance."
  (or (< (car a) (car b))
      (and (= (car a) (car b))
           (or (< (nth 1 a) (nth 1 b))
               (and (= (nth 1 a) (nth 1 b)) (< (nth 2 a) (nth 2 b)))))))

(defun romacs-popup--map-items (map)
  "MAP's effective bindings with its parents, nil ones kept, in one
traversal: (CHARACTERS . OTHERS), CHARACTERS (INDEX LO HI BINDING ORDER)
fragments no earlier binding covers, OTHERS (INDEX EVENT BINDING ORDER)
for function keys, the first of each.  INDEX is the traversal's, which
decides the effective binding; ORDER, (LEVEL CLASS VALUE), the order
the map was written in: its own bindings before its parents', a sparse
map's newest last (it stores them newest first), a full map's
characters by code.  Remaps, defaults, menu-bar and mouse events are
left out."
  (let ((seen (make-hash-table :test 'eq)) (orders (make-hash-table :test 'eql)) (n 0) characters others)
    (romacs-popup--walk-keymap
     map
     (lambda (event binding level full)
       (setq n (1+ n))
       (puthash n (cons level (and full (or (integerp event) (consp event)))) orders)
       (cond
        ((consp event) (push (list n (car event) (cdr event) binding) characters))
        ((integerp event) (push (list n event event binding) characters))
        ((or (memq event '(remap t menu-bar tool-bar)) (string-match-p "mouse" (symbol-name event))))
        ((gethash event seen))
        (t (puthash event t seen) (push (list n event binding) others)))))
    ;; A full map's character, or a fragment of its range, goes by its own
    ;; code; anything else by its place, newest stored first.
    (let ((order (lambda (item lo)
                   (pcase-let ((`(,level . ,by-code) (gethash (car item) orders)))
                     (append item (list (if (and by-code lo) (list level 0 lo) (list level 1 (- (car item))))))))))
      (cons (mapcar (lambda (fragment) (funcall order fragment (nth 1 fragment)))
                    (romacs-popup--hint-fragments (nreverse characters)))
            (mapcar (lambda (item) (funcall order item nil)) (nreverse others))))))

(defun romacs-popup--hint-entries (map)
  "MAP's bindings as (KEY . LABEL), in one traversal
\(`romacs-popup--map-items'): what a key is bound to first (a map's own
before its parents') is its effective binding, a nil one included, for a
character range as for a single key, so a range shows split around the
keys bound before it.  One entry per binding
\(`romacs-popup--hint-groups'), in the order MAP was written in."
  (delq nil (mapcar (pcase-lambda (`(,keys . ,binding))
                      (when-let* ((label (romacs-popup--hint-label binding))) (cons keys label)))
                    (romacs-popup--hint-groups (romacs-popup--hint-keys map)))))

(defun romacs-popup--hint-keys (map)
  "MAP's bindings as (KEY BINDING) in the order MAP was written in
\(`romacs-popup--map-items').  The meta keys, ESC's, read as M- keys at
ESC's place (`romacs-popup--hint-meta-keys')."
  (pcase-let ((`(,characters . ,others) (romacs-popup--map-items map)))
    ;; `sort' is stable: a range's parts stay in ascending order.
    (mapcan (pcase-lambda (`(,_ ,key ,binding))
              (if (and (equal key [?\e]) (keymapp binding))
                  (romacs-popup--hint-meta-keys map binding)
                (list (list (if (vectorp key) (key-description key) key) binding))))
            (sort (nconc (mapcar (pcase-lambda (`(,_ ,lo ,hi ,binding ,order))
                                   (list order (if (= lo hi) (vector lo)
                                                 (format "%s..%s" (key-description (vector lo)) (key-description (vector hi))))
                                         binding))
                                 characters)
                         (mapcar (pcase-lambda (`(,_ ,event ,binding ,order)) (list order (vector event) binding)) others))
                  (lambda (a b) (romacs-popup--order< (car a) (car b)))))))

(defconst romacs-popup--hint-meta-range 256
  "A meta range is read key by key up to this many keys; a longer one,
rare in an ESC map, is left out.")

(defun romacs-popup--hint-meta-keys (map esc)
  "MAP's meta keys as (KEY BINDING), at ESC's place: every event any of
its ESC maps names (a range's keys one by one), in the order written,
bound to what `lookup-key' finds for it in MAP, the unbound left out; so
the card agrees with a key's lookup, however its maps compose.  When
they cannot be read (a prefix library that fails to load), ESC itself,
its binding ESC."
  (condition-case nil
      (let ((seen (make-hash-table :test 'eql)) (n 0) (events nil))
        (romacs-popup--walk-keymap
         (lookup-key map [?\e])
         (lambda (event _binding level full)
           (setq n (1+ n))
           (dolist (key (cond ((not (consp event)) (list event))
                              ((< (- (cdr event) (car event)) romacs-popup--hint-meta-range)
                               (number-sequence (car event) (cdr event)))))
             (unless (or (gethash key seen)
                         (and (symbolp key) (or (memq key '(remap t menu-bar tool-bar)) (string-match-p "mouse" (symbol-name key)))))
               (puthash key t seen)
               (push (list (if (and full (integerp key)) (list level 0 key) (list level 1 (- n))) key) events)))))
        (delq nil (mapcar (pcase-lambda (`(,_ ,key))
                            (let ((binding (lookup-key map (vector ?\e key))))
                              (and binding (not (numberp binding))
                                   (list (key-description (vector ?\e key)) binding))))
                          (sort (nreverse events) (lambda (a b) (romacs-popup--order< (car a) (car b)))))))
    (error (list (list (key-description [?\e]) esc)))))

(defcustom romacs-popup-hints-keys-per-command 2
  "Most keys a hint shows for one command: its shortest."
  :type 'natnum)

(defun romacs-popup--hint-groups (keys)
  "KEYS, (KEY BINDING) in order, as one (KEYS . BINDING) per binding at
its first key's place, KEYS its `romacs-popup-hints-keys-per-command'
shortest joined by \"/\": aliases such as `n' and `C-f' share a hint."
  (let ((groups nil) (by-binding (make-hash-table :test 'eq)))
    (pcase-dolist (`(,key ,binding) keys)
      (if-let* ((group (and binding (gethash binding by-binding))))
          (setcdr group (cons key (cdr group)))
        (push (list binding key) groups)
        (when binding (puthash binding (car groups) by-binding))))
    (mapcar (pcase-lambda (`(,binding . ,keys))
              (cons (string-join (seq-take (seq-sort-by #'string-width #'< (nreverse keys))
                                           (max 1 romacs-popup-hints-keys-per-command))
                                 "/")
                    binding))
            (nreverse groups))))

(defun romacs-popup--hints-place ()
  "Where hints show now: the selected window (of the root frame, not the
minibuffer) and its edges."
  (let ((window (romacs-layer--toast-window)))
    (list window (window-edges window t nil t))))

(defcustom romacs-popup-hints-max-lines 2
  "Most lines a transient map's hints take, `romacs-layer-max-lines' at
most; the last one's overflow is elided."
  :type 'natnum)

(defun romacs-popup--hint-lines (entries columns max width)
  "ENTRIES, strings, packed in order into lines of at most COLUMNS as
measured by WIDTH, three spaces apart: at most MAX lines, the last cut
with an ellipsis when entries are left over."
  (let ((lines nil) (line nil) (sep "   "))
    (dolist (entry entries)
      (let ((joined (if line (concat line sep entry) entry)))
        (if (or (null line) (<= (funcall width joined) columns))
            (setq line joined)
          (push line lines)
          (setq line entry))))
    (when line (push line lines))
    (setq lines (or (nreverse lines) '("")))
    (let* ((kept (seq-take lines (max 1 max)))
           (rest (nthcdr (length kept) lines))
           (last (car (last kept)))
           (dots (if (<= (funcall width (truncate-string-ellipsis)) columns) (truncate-string-ellipsis) ""))
           (fit (lambda (s)
                  (if (<= (funcall width s) columns) s
                    ;; The longest start that fits as painted, the dots too.
                    (let ((cut (truncate-string-to-width s (max 0 (- columns (funcall width dots))))))
                      (while (and (> (length cut) 0) (> (funcall width (concat cut dots)) columns))
                        (setq cut (substring cut 0 -1)))
                      (concat cut dots))))))
      (mapcar fit (append (butlast kept) (list (if rest (concat last sep (car rest)) last)))))))

(defun romacs-popup--hints-show (map)
  "Show MAP's keys as hints in the selected window, retiring the toast of
its MESSAGE (shown once, here, while the hints show)."
  (let* ((place (romacs-popup--hints-place))
         (window (car place))
         (lines (romacs-popup--hint-lines
                 (mapcar (lambda (e) (concat (propertize (car e) 'face 'romacs-popup-key) " "
                                             (propertize (cdr e) 'face 'romacs-popup-description)))
                         (romacs-popup--hint-entries map))
                 (max 10 (- (window-body-width window) 4)) (min romacs-popup-hints-max-lines romacs-layer-max-lines) #'romacs-layer--toast-width))
         (buffer (romacs-popup--hints-buffer))
         (message (gethash map romacs-popup--hint-maps)))
    (with-current-buffer buffer
      (let ((inhibit-read-only t)) (erase-buffer) (insert (string-join lines "\n")) (goto-char (point-min))))
    (romacs-popup-show 'hints buffer :anchor window :lines (length lines)
                       :columns (1+ (apply #'max (mapcar #'romacs-layer--toast-width lines))))
    ;; Shown once it shows: a failure before leaves the next reconcile to
    ;; try again.
    (setq romacs-popup--hints-shown map romacs-popup--hints-place place)
    (romacs-popup--hints-follow-hooks t)
    (when (stringp message)
      (dolist (toast (seq-filter (lambda (toast) (equal (nth 3 toast) message)) romacs-layer--toasts))
        (cancel-timer (nth 2 toast))
        (romacs-layer--toast-expire (car toast))))))

(defun romacs-popup--hints-hide ()
  (setq romacs-popup--hints-shown nil romacs-popup--hints-place nil)
  (romacs-popup--hints-follow-hooks nil)
  (romacs-popup-hide (romacs-popup--hints-buffer)))

(defun romacs-popup--hints-follow (frame)
  "After a change to FRAME's windows (the selection, a size), reconcile
the shown hints when FRAME is the root frame."
  (when (and romacs-popup--hints-shown (eq frame (romacs-layer--root-frame)))
    (romacs-popup--hints-schedule)))

(defun romacs-popup--hints-follow-hooks (on)
  "Follow window changes while hints show (ON), else not."
  (dolist (hook '(window-selection-change-functions window-size-change-functions))
    (if on (add-hook hook #'romacs-popup--hints-follow) (remove-hook hook #'romacs-popup--hints-follow))))

(defun romacs-popup--hints-cancel ()
  "Cancel the timer that would show hints."
  (when (cdr romacs-popup--hints-pending) (cancel-timer (cdr romacs-popup--hints-pending)))
  (setq romacs-popup--hints-pending nil))

(defun romacs-popup--hints-due (map)
  "The pause before MAP's hints is over: show them if MAP is still the
target, else follow what is."
  (setq romacs-popup--hints-pending nil)
  (if (eq (romacs-popup--hint-target) map)
      (romacs-popup--hints-show map)
    (romacs-popup--hints-reconcile)))

(defun romacs-popup--hints-reconcile ()
  "Show, move, hide or schedule hints for what `romacs-popup--hint-target'
is now and where the selected window is."
  (setq romacs-popup--hints-scheduled nil)
  (let ((target (romacs-popup--hint-target)))
    (cond ((and target (eq target romacs-popup--hints-shown))
           (unless (equal romacs-popup--hints-place (romacs-popup--hints-place))
             (romacs-popup--hints-show target)))
          (romacs-popup--hints-shown (romacs-popup--hints-hide)))
    (unless (eq target (car romacs-popup--hints-pending))
      (romacs-popup--hints-cancel))
    (when (and target (not (eq target romacs-popup--hints-shown)) (not romacs-popup--hints-pending))
      ;; A fresh delay from now, also when Emacs is already idle (an idle
      ;; timer whose time has passed fires at once).
      (let ((delay (if-let* ((idle (current-idle-time))) (time-add idle romacs-popup-hints-delay) romacs-popup-hints-delay)))
        (setq romacs-popup--hints-pending
              (cons target (run-with-idle-timer delay nil #'romacs-popup--hints-due target)))))))

(defun romacs-popup--hints-schedule (&rest _)
  "Reconcile the hints once, when the current command or timer is done:
a map popped and pushed again within a command (repeat-mode) shows no
change."
  (unless romacs-popup--hints-scheduled
    (setq romacs-popup--hints-scheduled t)
    (run-at-time 0 nil #'romacs-popup--hints-reconcile)))

(defun romacs-popup--keymap-stack (keymap symbol &rest _)
  "After KEYMAP is pushed on or popped off SYMBOL, follow it with hints."
  (ignore keymap)
  (when (eq symbol 'overriding-terminal-local-map) (romacs-popup--hints-schedule)))

(defun romacs-popup--holds-hint-map (keymap)
  "Non-nil when KEYMAP, composed by `internal-push-keymap', holds a map
registered for hints: a walk over its pushed maps only."
  (and (> (hash-table-count romacs-popup--hint-maps) 0)
       (let ((tail (cdr-safe keymap)) found)
         (while (and (consp tail) (not found) (keymapp (car tail)))
           (setq found (gethash (car tail) romacs-popup--hint-maps) tail (cdr tail)))
         found)))

(defun romacs-popup--keymap-set (_symbol value &rest _)
  "`overriding-terminal-local-map' is about to be VALUE (isearch replaces
and restores it): follow it with hints when that can change them, hints
shown or due, or VALUE holding a registered map.  `read-key' binding it
around each read, with no hints, schedules nothing."
  (when (or romacs-popup--hints-shown romacs-popup--hints-pending (romacs-popup--holds-hint-map value))
    (romacs-popup--hints-schedule)))

(defun romacs-popup--set-transient-map (orig map &rest args)
  "Register MAP for hints and call ORIG, `set-transient-map', with MAP
and ARGS unchanged; its MESSAGE text is what it then shows."
  (unless romacs-popup-hints-inhibit (puthash map t romacs-popup--hint-maps))
  (prog1 (apply orig map args)
    (when (and (nth 2 args) (not romacs-popup-hints-inhibit) (current-message))
      (puthash map (substring-no-properties (current-message)) romacs-popup--hint-maps))))

(defun romacs-popup--hints-claim (text)
  "Claim TEXT, the echo area's new message, when it is the MESSAGE of the
map whose hints show."
  (and romacs-popup--hints-shown
       (equal (gethash romacs-popup--hints-shown romacs-popup--hint-maps) (substring-no-properties text))))

(defvar romacs-pane-header-repeat)
(declare-function romacs-pane-header-repeat-text "romacs-pane-header" (map))

(defun romacs-popup-repeat-echo (map)
  "`repeat-echo-function': the repeat map MAP's keys show once, as hints
while `romacs-popup-hints-mode' is on, else in the pane header's repeat
segment; MAP nil, the repeat over, clears that."
  (let ((text (and map (not (bound-and-true-p romacs-popup-hints-mode)) (fboundp 'romacs-pane-header-repeat-text)
                   (romacs-pane-header-repeat-text map))))
    (unless (equal text (bound-and-true-p romacs-pane-header-repeat))
      (setq romacs-pane-header-repeat text)
      (force-mode-line-update t))))

(defvar repeat-mode)
(defvar repeat-echo-function)
(declare-function repeat-echo-message "repeat" (map))

(defun romacs-popup--repeat-echo-install ()
  "As `repeat-mode' turns on, show its pending repeats through
`romacs-popup-repeat-echo' where `repeat-echo-function' is still GNU's
`repeat-echo-message' (a message, a toast after every repeat); a user's
own choice stays."
  (when (and repeat-mode (eq repeat-echo-function #'repeat-echo-message))
    (setq repeat-echo-function #'romacs-popup-repeat-echo)))

(add-hook 'repeat-mode-hook #'romacs-popup--repeat-echo-install)

(define-minor-mode romacs-popup-hints-mode
  "Show the keys of an active transient map (repeat-mode's and the like)
as hints at the bottom of the selected window, after a pause."
  :global t :group 'romacs-popup
  (if romacs-popup-hints-mode
      (progn (advice-add 'set-transient-map :around #'romacs-popup--set-transient-map)
             (advice-add 'internal-push-keymap :after #'romacs-popup--keymap-stack)
             (advice-add 'internal-pop-keymap :after #'romacs-popup--keymap-stack)
             (add-variable-watcher 'overriding-terminal-local-map #'romacs-popup--keymap-set)
             (add-hook 'romacs-popup-panel-functions #'romacs-popup--hints-reconcile)
             (add-hook 'romacs-layer-echo-claim-functions #'romacs-popup--hints-claim)
             (romacs-popup--hints-reconcile))
    (advice-remove 'set-transient-map #'romacs-popup--set-transient-map)
    (advice-remove 'internal-push-keymap #'romacs-popup--keymap-stack)
    (advice-remove 'internal-pop-keymap #'romacs-popup--keymap-stack)
    (remove-variable-watcher 'overriding-terminal-local-map #'romacs-popup--keymap-set)
    (remove-hook 'romacs-popup-panel-functions #'romacs-popup--hints-reconcile)
    (remove-hook 'romacs-layer-echo-claim-functions #'romacs-popup--hints-claim)
    (romacs-popup--hints-cancel)
    (romacs-popup--hints-hide)))

;;;; Key hints: a card for a pending prefix (which-key's automatic hints)
;;
;; After a prefix key and which-key's pause, the keys that can follow it
;; and what they do, in a content-sized card at the selected pane's
;; bottom right.  which-key stays the switch, the timer and the source of
;; descriptions (`which-key-add-key-based-replacements',
;; `which-key-replacement-alist'); the bindings, their order and the card
;; are Romacs's.  which-key's explicit commands (`which-key-show-top-level'
;; and the like) keep its pages in the `panel'.  Design: popup-layers.md
;; §19.2.

(defface romacs-popup-group '((t :inherit romacs-popup-group-title))
  "A prefix's name in a key-hint card: `+name'.")

(defcustom romacs-popup-prefix-names
  '((ctl-x-4-map . "other-window") (ctl-x-5-map . "frame") (ctl-x-r-map . "register")
    (narrow-map . "narrow") (tab-prefix-map . "tab") (vc-prefix-map . "vc")
    (project-prefix-map . "project") (ctl-x-x-map . "buffer") (window-prefix-map . "window")
    (romacs-browser-prefix-map . "web")
    (kmacro-keymap . "kmacro") (mule-keymap . "coding") (iso-transl-ctl-x-8-map . "char")
    (abbrev-map . "abbrev"))
  "Names of GNU's own prefix maps in a key-hint card, (VARIABLE . NAME).
A prefix key bound to VARIABLE's value is `+NAME' where no which-key
replacement names it; a key bound to anything else never is."
  :type '(alist :key-type symbol :value-type string))

(defvar which-key--pages-obj)
(defvar which-key--buffer)
(defvar which-key--automatic-display)
(defvar which-key-mode)
(declare-function make-which-key--pages "which-key")
(declare-function which-key--maybe-replace "which-key" (key-binding))
(declare-function which-key--compute-binding "which-key" (binding))
(declare-function which-key--popup-showing-p "which-key" ())

(defvar romacs-popup--card nil
  "The card's state, apart from whether it shows: (PREFIX PAGE PAGES
COLUMNS), PREFIX its key vector, PAGES its pages of rows.")

(defvar romacs-popup--card-place nil
  "Where the shown card was placed for: the selected window and its edges.")

(defvar romacs-popup--card-pages nil
  "The `which-key--pages' object the card gave which-key, to tell it from
one of which-key's explicit panels.")

;;; Bindings

(defun romacs-popup--card-winners (prefix)
  "PREFIX's next keys over `(current-active-maps t)', as `key-binding'
resolves them: within a map with its parents a nil hides its parent's
binding, between maps the first non-nil binding wins.  A list of (KEY
BINDING SOURCE ORDER), KEY a vector, SOURCE `global' or `mode', in
precedence order."
  (let ((global (current-global-map)) (seen (make-hash-table :test 'eq)) (i 0) characters others)
    (dolist (map (current-active-maps t))
      (let ((prefix-map (lookup-key map prefix t)))
        (when (keymapp prefix-map)
          (pcase-let ((`(,chars . ,keys) (romacs-popup--map-items prefix-map))
                      (source (if (eq map global) 'global 'mode)))
            (dolist (item chars)
              (when (nth 3 item) (push (list (setq i (1+ i)) (nth 1 item) (nth 2 item) (cons (nth 3 item) source)) characters)))
            (dolist (item keys)
              (when (and (nth 2 item) (not (gethash (nth 1 item) seen)))
                (puthash (nth 1 item) t seen)
                (push (list (setq i (1+ i)) (vector (nth 1 item)) (nth 2 item) source) others)))))))
    (let ((winners (nconc (mapcan (pcase-lambda (`(,order ,lo ,hi (,binding . ,source)))
                                    (if (= lo hi) (list (list order (vector lo) binding source))
                                      ;; A range shows as one entry, its first key and last.
                                      (list (list order (vector lo hi) binding source))))
                                  (romacs-popup--hint-fragments (nreverse characters)))
                          (nreverse others))))
      (mapcar (pcase-lambda (`(,order ,key ,binding ,source)) (list key binding source order))
              (sort winners (lambda (a b) (< (car a) (car b))))))))

(defun romacs-popup--humanise (name)
  "NAME, a command's or a map's, without GNU's naming noise."
  (let ((name (replace-regexp-in-string "\\`ctl-x-" "" name)))
    ;; Stacked suffixes too: `vc-prefix-map' is `vc'.
    (replace-regexp-in-string "\\(?:-\\(?:prefix\\|command\\|map\\)\\)+\\'" "" name)))

(defun romacs-popup--card-entry (prefix winner)
  "WINNER of PREFIX as the card shows it: (KEY LABEL PREFIX-P SOURCE ORDER
BINDING ALSO SORT), ALSO nil (`romacs-popup--card-merge' fills it),
SORT the binding as which-key's own sort sees it, (FULL-KEY . NAME): the
whole sequence's description, carrying its event (a range's first) as
`romacs-popup-event', and the command's name; or nil to leave it out
\(`ignore', `undefined', a which-key replacement to nil)."
  (pcase-let* ((`(,key ,binding ,source ,order) winner)
               (item (and (eq (car-safe binding) 'menu-item) binding))
               (binding (if item (nth 2 item) binding))
               (prefix-p (keymapp binding))
               (key-desc (if (= (length key) 2)
                             (format "%s..%s" (key-description (vector (aref key 0))) (key-description (vector (aref key 1))))
                           (key-description key)))
               ;; NAME as which-key passes it: a symbol's name (a prefix
               ;; command's too), `prefix' for a keymap with none.
               (name (cond ((and binding (symbolp binding)) (symbol-name binding))
                           (prefix-p "prefix")
                           (t (or (romacs-popup--hint-label binding) "function"))))
               (map (and prefix-p (if (symbolp binding) (indirect-function binding) binding)))
               ;; As which-key's own collection makes it: the whole sequence
               ;; described at once (a range as its cons event), and a
               ;; command's name after `which-key-compute-remaps'.
               (sort-key (cons (propertize (key-description (vconcat prefix (if (= (length key) 2)
                                                                                (vector (cons (aref key 0) (aref key 1)))
                                                                              key)))
                                           'romacs-popup-event (aref key 0))
                               (if (and binding (symbolp binding) (fboundp 'which-key--compute-binding))
                                   (which-key--compute-binding binding)
                                 name))))
    (unless (memq binding '(ignore undefined))
      (cond
       ((and item (stringp (nth 1 item))) (list key-desc (nth 1 item) prefix-p source order binding nil sort-key))
       (t
        (let* ((full (string-trim (concat (key-description prefix) " " key-desc)))
               (replaced (if (fboundp 'which-key--maybe-replace) (which-key--maybe-replace (cons full name)) (cons full name))))
          (when replaced
            ;; The replaced key less the prefix's keys, one token each (a
            ;; replacement may respell them: which-key drops `<>').
            (let ((shown-key (let ((tokens (split-string (car replaced) " " t)))
                               (if (> (length tokens) (length prefix))
                                   (string-join (nthcdr (length prefix) tokens) " ")
                                 (car replaced)))))
              (list shown-key
                    (cond ((not (equal (cdr replaced) name)) (cdr replaced))
                          (prefix-p (romacs-popup--prefix-name binding map key full))
                          (t (romacs-popup--humanise name)))
                    prefix-p source order binding nil sort-key)))))))))

(defcustom romacs-popup-prefix-keys '(("C-x 8" . "char"))
  "Names of GNU's own anonymous prefix maps in a key-hint card, (KEY .
NAME), KEY the whole sequence: used only while KEY holds a keymap no
variable names (a key rebound to a command or a named map is not)."
  :type '(alist :key-type string :value-type string))

(defvar romacs-popup--map-names nil
  "(TICK . INDEX): INDEX maps a keymap to a variable holding it, built from
the obarray when `load-history' was TICK long; built again only when a
load has added to it.")

(defun romacs-popup--map-names-refresh ()
  "Build `romacs-popup--map-names' again when a load has added to
`load-history': once per card, not per prefix."
  (let ((tick (length load-history)))
    (unless (eql (car romacs-popup--map-names) tick)
      (let ((index (make-hash-table :test 'eq :weakness 'key)))
        (mapatoms (lambda (symbol)
                    (when (and (boundp symbol) (not (keywordp symbol)))
                      (let ((value (symbol-value symbol)))
                        (when (and (consp value) (eq (car value) 'keymap) (not (gethash value index)))
                          (puthash value symbol index))))))
        (setq romacs-popup--map-names (cons tick index))))))

(defun romacs-popup--map-variable (map)
  "A variable whose value is MAP, from `romacs-popup--map-names'."
  (and romacs-popup--map-names (gethash map (cdr romacs-popup--map-names))))

(defun romacs-popup--prefix-name (binding map key full)
  "A prefix's name when no which-key replacement gives one: BINDING (a
keymap, or a symbol whose function is MAP) as KEY, the whole sequence
FULL.  GNU's own maps by `romacs-popup-prefix-names'; an ESC map `meta';
MAP's own prompt; the variable holding it, humanised; the prefix
command's name; `romacs-popup-prefix-keys' for an anonymous one; else
`prefix'."
  (let ((variable (and (consp map) (romacs-popup--map-variable map))))
    (or (seq-some (pcase-lambda (`(,var . ,label)) (and (or (eq var binding) (eq var variable)) label))
                  romacs-popup-prefix-names)
        (and (equal key [27]) "meta")
        (keymap-prompt map)
        (and variable (romacs-popup--humanise (symbol-name variable)))
        (and binding (symbolp binding) (romacs-popup--humanise (symbol-name binding)))
        (cdr (assoc full romacs-popup-prefix-keys))
        "prefix")))

(defun romacs-popup--event-rank (event)
  "EVENT's place among a card's keys, a list for `romacs-popup--rank<':
unmodified keys, then C-, M-, C-M- and other modifiers; within each,
letters (lower case before upper), digits, punctuation, then named keys
\(SPC, TAB, RET, ESC, DEL, <left>, <f1>...).  SPC, TAB, RET, ESC and
DEL are named keys whatever their modifiers (M-RET is M-, not C-M-); C-@
ranks just after C-SPC, the key that types it."
  (let* ((char (and (integerp event) (logand event #x3fffff)))
         (named-char (memq char '(?\t ?\r ?\e ?\d ?\s)))
         ;; A character's modifiers are its bits, Control too for C-a
         ;; (whose bit is its code); a symbol's are its name's.
         (mods (if char
                   (append (event-modifiers (logior (- event char) ?a))
                           (and (< char ?\s) (not named-char) '(control)))
                 (event-modifiers event)))
         ;; C-@ is NUL, the key C-SPC types: SPC, just after C-SPC.
         (nul (eql char 0))
         (base (cond (named-char (single-key-description char))
                     (nul "SPC")
                     (char (if (< char ?\s) (event-basic-type char) char))
                     (t (symbol-name (event-basic-type event)))))
         ;; One order whatever the event's representation.
         (mods (seq-filter (lambda (m) (memq m mods)) '(control meta super hyper alt shift))))
    (list (pcase mods ('nil 0) ('(control) 1) ('(meta) 2) ('(control meta) 3) (_ 4))
          (mapconcat #'symbol-name mods "-")
          (cond ((stringp base) 3)
                ((<= ?0 base ?9) 1)
                ((string-match-p "[[:alpha:]]" (string base)) 0)
                (t 2))
          (if (stringp base) base (downcase base))
          (if (or nul (and (integerp base) (/= base (downcase base)))) 1 0))))

(defun romacs-popup--rank< (a b)
  "Whether rank A, a list of numbers and strings, sorts before rank B:
element by element, numbers by `<', strings by `string-version-lessp'
\(<f2> before <f10>)."
  (let (result)
    (while (and a (null result))
      (let ((x (pop a)) (y (pop b)))
        (unless (equal x y)
          (setq result (list (if (numberp x) (< x y) (string-version-lessp x y)))))))
    (car result)))

(defun romacs-popup--key-event (key)
  "The event KEY, a key sequence's description as which-key sorts it
\(`C-x a', a range `C-x a .. z'), ends with (a range's first): its
`romacs-popup-event' property, else read; nil when it names none."
  (or (and (> (length key) 0) (get-text-property 0 'romacs-popup-event key))
      (let ((keys (ignore-errors (key-parse (replace-regexp-in-string "\\(?: \\.\\. \\|\\.\\.\\)\\S-+\\'" "" key)))))
        (and (> (length keys) 0) (aref keys (1- (length keys)))))))

(defun romacs-popup-key-order (a b)
  "Whether which-key binding A, (KEY . DESCRIPTION), sorts before B: by
key, unmodified keys first, then C-, M-, C-M- and the rest; within each,
letters (lower case before upper), digits, punctuation, then named keys
\(`romacs-popup--event-rank').  A value for `which-key-sort-order', and
Romacs's: the option orders a key-hint card's rows."
  (let ((ea (romacs-popup--key-event (car a))) (eb (romacs-popup--key-event (car b))))
    (cond ((and ea eb) (romacs-popup--rank< (romacs-popup--event-rank ea) (romacs-popup--event-rank eb)))
          ((or ea eb) (and ea t))
          (t (string< (car a) (car b))))))

(defconst romacs-popup--merged-key-width 18
  "The widest a command's keys in one row grow, its first key and the
others after its label with their separators: four two-cell modified
keys.  A key past it starts the command's next row.")

(defun romacs-popup--card-merge (entries)
  "ENTRIES with the keys of one command in one row, at its first key's
place, the others its seventh element (ALSO), drawn after its label
\(`romacs-popup--card-text'), while the row's keys stay within
`romacs-popup--merged-key-width': one command is one binding (`eq') with
one label, prefix-ness and source, so two keys a replacement labels
apart, or two anonymous functions, stay apart.  Linear in ENTRIES."
  (let ((rows (make-hash-table :test 'eq)) out)
    (dolist (e entries (nreverse out))
      ;; By binding, then by what the row shows: the command's newest row.
      (let* ((labels (or (gethash (nth 5 e) rows) (puthash (nth 5 e) (make-hash-table :test 'equal) rows)))
             (id (list (nth 1 e) (nth 2 e) (nth 3 e)))
             (row (gethash id labels)))
        (if (and row (<= (+ (string-width (car row)) (string-width (car e))
                            (seq-reduce (lambda (w k) (+ w 2 (string-width k))) (nth 6 row) 2))
                         romacs-popup--merged-key-width))
            (setcar (nthcdr 6 row) (append (nth 6 row) (list (car e))))
          (push (puthash id (copy-sequence e) labels) out))))))

(defun romacs-popup--card-entries (prefix)
  "The entries PREFIX's card shows, in its order: as
`which-key-sort-order' sorts which-key's bindings (Romacs's
`romacs-popup-key-order'; nil keeps the maps' order: a mode's before
global ones), one command's keys in one row (`romacs-popup--card-merge')."
  (romacs-popup--map-names-refresh)
  (let ((entries (sort (delq nil (mapcar (lambda (w) (romacs-popup--card-entry prefix w)) (romacs-popup--card-winners prefix)))
                       (lambda (a b) (< (nth 4 a) (nth 4 b)))))
        (order (bound-and-true-p which-key-sort-order)))
    (romacs-popup--card-merge
     ;; Stable: what the order leaves tied keeps the maps' order.
     (if order (sort entries (lambda (a b) (funcall order (nth 7 a) (nth 7 b)))) entries))))

;;; Layout

(defun romacs-popup--card-text (entry &optional bare)
  "ENTRY's text after its key as the card draws it: its label (a prefix's
after `+') and, unless BARE, the command's other keys
\(`romacs-popup--card-merge') after it."
  (concat (propertize (if (nth 2 entry) (concat "+" (nth 1 entry)) (nth 1 entry))
                      'face (if (nth 2 entry) 'romacs-popup-group 'romacs-popup-description))
          (and (nth 6 entry) (not bare)
               ;; Dim: what else runs it, not another key column.
               (propertize (concat "  " (string-join (nth 6 entry) "  ")) 'face 'romacs-popup-also))))

(defun romacs-popup--card-column (entries width)
  "ENTRIES as one card column of lines at most WIDTH columns wide: keys
right-aligned in one key column, two spaces, the text
\(`romacs-popup--card-text'): where it does not fit, without the
command's other keys, then cut at a word (the key never is)."
  (let* ((key-width (seq-reduce (lambda (w e) (max w (string-width (car e)))) entries 0))
         (room (max 1 (- width key-width 2))))
    (mapcar (lambda (e)
              (let* ((text (romacs-popup--card-text e))
                     ;; Other keys only where they fit, in cells and as painted.
                     (text (if (and (<= (string-width text) room)
                                    (or (null (nth 6 e)) (<= (romacs-layer--toast-width text) room)))
                               text
                             (romacs-popup--card-text e t))))
                (concat (make-string (- key-width (string-width (car e))) ?\s)
                        (propertize (car e) 'face 'romacs-popup-key)
                        ;; The gap to the label a stretch, so a bold key
                        ;; painted wider than its cells cannot move it.
                        (propertize "  " 'romacs-grid-align (+ key-width 2))
                        (romacs-grid-cut text room))))
            entries)))

(defun romacs-popup--card-blocks (entries rows width)
  "ENTRIES as the card's columns of at most ROWS lines, each drawn with
its own key column: broken by `romacs-grid-chunks', each entry measured
as `romacs-popup--card-column' draws it beside its column's widest key,
so the breaks are scored as the columns will be."
  (mapcar (lambda (chunk) (romacs-popup--card-column chunk width))
          (romacs-grid-chunks entries rows
                                (lambda (e) (string-width (car e)))
                                ;; An entry drawn beside a key column K wide,
                                ;; as `romacs-popup--card-column' draws it.
                                (lambda (e k)
                                  (let ((full (+ k 2 (string-width (romacs-popup--card-text e)))))
                                    ;; Only a label cut to the room, or one with other
                                    ;; keys (measured as painted), needs drawing.
                                    (if (and (<= full width) (null (nth 6 e))) full
                                      (string-width (car (romacs-popup--card-column
                                                          (list (cons (make-string k ?x) (cdr e))) width)))))))))

(defun romacs-popup--card-may-fit (entries rows width)
  "Whether ENTRIES could fit one page of ROWS rows and WIDTH columns: as
many columns of ROWS as the narrowest a column can be (its shortest key,
the gap, a cell of a cut label) leave room for hold them all.  When not,
the card pages without trying."
  (let ((narrowest (+ 3 (seq-reduce (lambda (w e) (min w (string-width (car e)))) entries most-positive-fixnum))))
    (<= (length entries) (* rows (max 1 (/ (+ width romacs-grid-gap) (+ narrowest romacs-grid-gap)))))))

(defun romacs-popup--card-painted-fits (pages rows width)
  "Whether every page of PAGES, its footer too, is at most ROWS rows and,
as painted, WIDTH columns."
  (seq-every-p (lambda (page) (let ((rows-of (split-string page "\n")))
                                (and (<= (length rows-of) rows)
                                     (seq-every-p (lambda (row) (<= (romacs-layer--toast-width row) width)) rows-of))))
               pages))

(defun romacs-popup--card-paged (entries rows width)
  "ENTRIES in pages of ROWS rows: the body, a blank row, and `N/M · C-h
next' (`first' on the last), every page padded to the tallest so the
footer stays put; one page, when the shorter columns fit everything,
has no footer.  Nil when ROWS leaves no body."
  (when (>= rows 3)
    (let* ((text (lambda (page) (string-join page "\n")))
           (pages (romacs-grid-pages (romacs-popup--card-blocks entries (- rows 2) width)
                                     (- rows 2) width nil (- rows 2)))
           (count (length pages)) (i 0)
           (tallest (seq-reduce (lambda (n page) (max n (length page))) pages 0)))
      (if (= count 1)
          ;; Shorter columns fit it all: one page, no footer.
          (list (funcall text (car pages)))
      (mapcar (lambda (page)
                (setq i (1+ i))
                (concat (funcall text (append page (make-list (- tallest (length page)) ""))) "\n\n"
                        (format "%d/%d · " i count)
                        (propertize (key-description (vector help-char)) 'face 'romacs-popup-key)
                        (if (< i count) " next" " first")))
              pages)))))

(defun romacs-popup--card-pages (entries rows width)
  "ENTRIES in pages of at most ROWS rows and WIDTH columns, laid out by
`romacs-grid-pages' (`romacs-popup--card-blocks'): one page in the
fewest columns that hold it, else pages whose last row (inside ROWS),
below a blank one, is `N/M · C-h next' (`first' on the last), a label
cut at a word where one column is too narrow for it; each as painted
within the room.  Nil when no layout fits: a key wider than the room,
or no rows to spare."
  (let ((key-width (seq-reduce (lambda (w e) (max w (string-width (car e)))) entries 0)))
    (when (and entries (>= rows 1) (< (+ key-width 2) width))
      (let* ((one (and (romacs-popup--card-may-fit entries rows width)
                       (romacs-grid-pages (romacs-popup--card-blocks entries rows width) rows width nil rows)))
             (one (and one (= (length one) 1) (list (string-join (car one) "\n")))))
        ;; One page where it fits as painted; else pages, as painted.
        (if (and one (romacs-popup--card-painted-fits one rows width)) one
          (let ((pages (romacs-popup--card-paged entries rows width)))
            (and pages (romacs-popup--card-painted-fits pages rows width) pages)))))))

;;; Placement

(defun romacs-popup--rect-meets (a b)
  "Whether rectangles A and B, (LEFT TOP RIGHT BOTTOM), overlap."
  (and a b (< (nth 0 a) (nth 2 b)) (< (nth 0 b) (nth 2 a)) (< (nth 1 a) (nth 3 b)) (< (nth 1 b) (nth 3 a))))

(defun romacs-popup--card-bounds (window)
  "Where WINDOW's card may go: its text area less 12 px each side, in the
root frame's pixels, (LEFT TOP RIGHT BOTTOM)."
  (pcase-let ((`(,left ,top ,right ,bottom) (window-edges window t nil t)))
    (list (+ left 12) (+ top 12) (- right 12) (- bottom 12))))

(defun romacs-popup--card-place (window bounds width height)
  "The outer top left of a WIDTH by HEIGHT card in BOUNDS: bottom right,
bottom left, top right or top left, the first over neither point's glyph
in WINDOW nor a shown minibuffer layer; bottom right when all are."
  (pcase-let* ((`(,left ,top ,right ,bottom) bounds)
               (body (window-edges window t nil t))
               (posn (posn-at-point (window-point window) window))
               (xy (and posn (posn-x-y posn)))
               (cw (frame-char-width (romacs-layer--root-frame))) (ch (frame-char-height (romacs-layer--root-frame)))
               ;; Point's glyph where the window draws it: after an hscroll, or
               ;; at a truncated row's last column for a point past it (GNU's
               ;; posn too), a column the card's inset bounds never reach.
               (point (and xy (let ((x (+ (nth 0 body) (car xy))) (y (+ (nth 1 body) (cdr xy))))
                                (list x y (+ x cw) (+ y ch)))))
               (host (and (fboundp 'romacs--minibuffer-host) (romacs--minibuffer-host)))
               (panel (and host (frame-visible-p host)
                           (let ((p (frame-position host))) (list (car p) (cdr p) (+ (car p) (frame-pixel-width host)) (+ (cdr p) (frame-pixel-height host))))))
               (candidates (list (cons (- right width) (- bottom height)) (cons left (- bottom height))
                                 (cons (- right width) top) (cons left top))))
    (or (seq-find (pcase-lambda (`(,x . ,y))
                    (let ((rect (list x y (+ x width) (+ y height))))
                      (not (or (romacs-popup--rect-meets rect point) (romacs-popup--rect-meets rect panel)))))
                  candidates)
        (car candidates))))

;;; Showing and hiding

(defun romacs-popup--card-display-p ()
  "Whether which-key's automatic hints show as Romacs's card."
  (and (bound-and-true-p which-key-mode) (display-graphic-p)
       (eq (bound-and-true-p which-key-popup-type) 'custom)
       (eq (bound-and-true-p which-key-custom-show-popup-function) #'romacs-popup-which-key-show)))

(defun romacs-popup--card-layout (prefix)
  "PREFIX's card: (PAGES WINDOW BOUNDS), or nil when no card fits: the
selected pane's bounds, at most half its lines and 70% of its columns,
else the frame's above the minibuffer line."
  (let* ((root (romacs-layer--root-frame))
         (window (romacs-layer--toast-window))
         (cw (frame-char-width root)) (ch (frame-char-height root))
         (padding (plist-get (alist-get 'card romacs-popup-look) :padding))
         (entries (romacs-popup--card-entries prefix))
         (fit (cl-function (lambda (bounds lines &optional (columns most-positive-fixnum))
                (pcase-let ((`(,left ,top ,right ,bottom) bounds))
                  ;; The title and the blank row under it take two rows and
                  ;; the window's last column the continuation glyph, all
                  ;; inside the caps.
                  (let ((rows (- (min (floor (- bottom top (* 2 padding)) ch) lines) 2))
                        (width (- (min (floor (- right left (* 2 padding)) cw) columns) 1)))
                    (and entries (>= rows 1) (> width 0)
                         (<= (string-width (key-description prefix)) width)
                         (romacs-popup--card-pages entries rows width))))))))
    ;; In its pane, a card keeps to half the pane's lines and 70% of its
    ;; columns: it shows the keys, not hides the text they act on.
    (let* ((pane (romacs-popup--card-bounds window))
           (pages (funcall fit pane (max 1 (floor (* 0.5 (window-body-height window))))
                           (max 1 (floor (* 0.7 (window-body-width window)))))))
      (if pages (list pages window pane)
        (let* ((frame-bounds (list 12 (+ (romacs-chrome-top root) 12)
                                   (- (frame-native-width root) 12) (- (romacs-chrome-bottom root) 12)))
               (pages (funcall fit frame-bounds (frame-text-lines root))))
          (and pages (list pages window frame-bounds)))))))

(defvar romacs-popup-prefix-renderer nil "Optional `(PREFIX PAGE)' override for pending prefix hints.")

(defun romacs-popup-show-prefix (kind prefix page pages text &rest show-args)
  "Show TEXT as PREFIX's PAGE of PAGES in a KIND popup, hooking auto-hide."
  (let ((window (romacs-layer--toast-window))
        (buffer (if (and (boundp 'which-key--buffer) (buffer-live-p which-key--buffer)) which-key--buffer
                  (setq which-key--buffer (get-buffer-create " *which-key*")))))
    (with-current-buffer buffer
      (let ((inhibit-read-only t))
        (setq-local mode-line-format nil header-line-format nil cursor-type nil truncate-lines t)
        (erase-buffer) (insert text) (goto-char (point-min))))
    (setq romacs-popup--card (list (vconcat prefix) page pages)
          romacs-popup--card-place (list window (window-edges window t nil t)))
    (apply #'romacs-popup-show kind buffer show-args)
    (romacs-popup--card-hooks t) t))

(defun romacs-popup--card-render (prefix page)
  "Show PREFIX's card at PAGE (wrapping); nil when no card fits."
  (if romacs-popup-prefix-renderer (funcall romacs-popup-prefix-renderer prefix page)
    (when-let* ((layout (romacs-popup--card-layout prefix)))
      (pcase-let* ((`(,pages ,window ,bounds) layout)
                   (page (mod page (length pages)))
                   (title (propertize (key-description prefix) 'face 'romacs-popup-key))
                   (text (concat title "\n\n" (nth page pages)))
                   (all (cons title (mapcan (lambda (p) (split-string p "\n")) (copy-sequence pages))))
                   (root (romacs-layer--root-frame))
                   (cw (frame-char-width root)) (ch (frame-char-height root))
                   (padding (plist-get (alist-get 'card romacs-popup-look) :padding))
                   (lines (+ 2 (seq-reduce (lambda (n p) (max n (length (split-string p "\n")))) pages 1)))
                   (columns (1+ (seq-reduce (lambda (w l) (max w (romacs-layer--toast-width l))) all 1)))
                   (`(,x . ,y) (romacs-popup--card-place window bounds (+ (* columns cw) (* 2 padding)) (+ (* lines ch) (* 2 padding)))))
        (romacs-popup-show-prefix 'card prefix page pages text :anchor (cons x y) :columns columns :lines lines)))))

(defun romacs-popup--card-hide (&rest _)
  "Hide the card or grouped prefix panel, keeping its state."
  (romacs-popup--card-hooks nil)
  (when-let* ((buffer (and (boundp 'which-key--buffer) which-key--buffer))
              ((buffer-live-p buffer))
              (frame (romacs-layer--frame-of buffer))
              ((memq (frame-parameter frame 'romacs-popup-kind) '(card panel))))
    (romacs-popup-hide buffer)))

(defun romacs-popup--card-follow (frame)
  "A window change on FRAME: hide the card when FRAME is the root frame
and the card's pane moved (another window selected, its edges changed);
showing the card itself changes nothing it was placed for."
  (when (and (eq frame (romacs-layer--root-frame))
             (not (equal romacs-popup--card-place
                         (let ((window (romacs-layer--toast-window))) (list window (window-edges window t nil t))))))
    (romacs-popup--card-hide)))

(defun romacs-popup--card-hooks (on)
  "Hide the card on the next key, a focus change or a window change while
it shows (ON), else not."
  (if on
      (progn (add-hook 'romacs--key-read-functions #'romacs-popup--card-hide)
             (add-hook 'window-selection-change-functions #'romacs-popup--card-follow)
             (add-hook 'window-size-change-functions #'romacs-popup--card-follow)
             (add-function :after after-focus-change-function #'romacs-popup--card-hide))
    (remove-hook 'romacs--key-read-functions #'romacs-popup--card-hide)
    (remove-hook 'window-selection-change-functions #'romacs-popup--card-follow)
    (remove-hook 'window-size-change-functions #'romacs-popup--card-follow)
    (remove-function after-focus-change-function #'romacs-popup--card-hide)))

(defun romacs-popup--card-record (prefix title)
  "Give which-key a one-page pages object for PREFIX, so its timer sees
the prefix as shown."
  (setq romacs-popup--card-pages
        (make-which-key--pages :pages (list "") :height 1 :widths (list 1) :keys/page (list 0)
                               :page-nums (list 1) :num-pages 1 :total-keys 0
                               :prefix prefix :prefix-title (or title "")))
  (setq which-key--pages-obj romacs-popup--card-pages))

(defun romacs-popup--which-key-create (orig &optional prefix-keys from-keymap filter prefix-title)
  "`which-key--create-buffer-and-show' advice: an automatic hint for a
prefix shows as the card; anything else as which-key does."
  (if (and (bound-and-true-p which-key--automatic-display) (null from-keymap) (null filter)
           (> (length prefix-keys) 0) (romacs-popup--card-display-p))
      (progn (romacs-popup--card-record prefix-keys prefix-title)
             (romacs-popup--card-render prefix-keys 0))
    (funcall orig prefix-keys from-keymap filter prefix-title)))

(defun romacs-popup--card-help (prefix _event)
  "`romacs--prefix-help-functions': PREFIX's help key pages its card (its
first page when none showed), unless the card is not the display, a
macro plays, or one of which-key's explicit panels shows."
  (when (and (romacs-popup--card-display-p) (> (length prefix) 0) (not executing-kbd-macro)
             (not (and (fboundp 'which-key--popup-showing-p) (which-key--popup-showing-p)
                       (not (eq which-key--pages-obj romacs-popup--card-pages)))))
    ;; Taken only when a card shows: where none fits, GNU's fallback runs.
    (let ((page (if (equal (car romacs-popup--card) (vconcat prefix)) (1+ (nth 1 romacs-popup--card)) 0)))
      (when (romacs-popup--card-render prefix page)
        (romacs-popup--card-record prefix nil)
        t))))

(defun romacs-popup--card-mode-hook ()
  "`which-key-mode' off: no card."
  (unless (bound-and-true-p which-key-mode)
    (romacs-popup--card-hide)
    (setq romacs-popup--card nil)))

(with-eval-after-load 'which-key
  (advice-add 'which-key--create-buffer-and-show :around #'romacs-popup--which-key-create)
  (add-hook 'which-key-mode-hook #'romacs-popup--card-mode-hook))
(add-hook 'romacs--prefix-help-functions #'romacs-popup--card-help)

;;;; which-key's `custom' popup type (which-key.el `which-key-custom-*')


(defun romacs-popup-which-key-show (dimensions)
  "Show which-key's buffer as a `panel' menu as wide as its text, with
the column a fringe-less window keeps for its continuation glyph;
DIMENSIONS is (LINES . COLUMNS)."
  (romacs-popup-show 'panel which-key--buffer :lines (car dimensions)
                     :columns (1+ (car (romacs-layer--text-size which-key--buffer)))))

(defun romacs-popup-which-key-hide ()
  "Hide which-key's panel or card: which-key is done with the prefix."
  (romacs-popup--card-hooks nil)
  (setq romacs-popup--card nil)
  (when (buffer-live-p which-key--buffer)
    (romacs-popup-hide which-key--buffer)))

(defun romacs-popup-room (kind)
  "The room a KIND menu floating over the root frame has for its text,
\(COLUMNS . ROWS): the frame's text area below its top chrome and above
`romacs-chrome-bottom', less the kind's padding each side and
`romacs-layer-margin' (above it `romacs-layer-float-gap'), in the
frame's columns and lines."
  (let* ((root (romacs-layer--root-frame))
         (padding (if romacs-layer-glass
                      (plist-get (alist-get kind romacs-popup-look) :padding)
                    (alist-get 'child-frame-border-width romacs-layer-frame-parameters)))
         (inset (* 2 (+ padding romacs-layer-margin))))
    (cons (max 1 (/ (- (frame-text-width root) inset) (frame-char-width root)))
          (max 1 (/ (- (romacs-chrome-bottom root) (romacs-chrome-top root)
                       (* 2 padding) romacs-layer-margin (romacs-layer-float-gap root))
                    (frame-char-height root))))))

(defun romacs-popup-panel-columns ()
  "The columns a `panel' menu's text can fill (`romacs-popup-room'),
less the one a fringe-less window keeps for its continuation glyph."
  (max 1 (1- (car (romacs-popup-room 'panel)))))

(defun romacs-popup-which-key-max-dimensions (_selected-window-width)
  "The most which-key's panel shows, as (LINES . COLUMNS)."
  (cons romacs-layer-max-lines (romacs-popup-panel-columns)))

;;;; Menus that take keys (romacs-floater.el)
;;
;; `romacs-popup-display-buffer' shows any buffer as a menu that takes keys.

(defvaralias 'romacs-popup--keys-buffer 'romacs-floater--keys-buffer)
(defvaralias 'romacs-popup--keys-exit 'romacs-floater--keys-exit)
(defvaralias 'romacs-popup--keys-map 'romacs-floater--keys-map)
(defalias 'romacs-popup--keys-window #'romacs-floater--keys-window)
(defalias 'romacs-popup--keys-done #'romacs-floater--keys-done)
(defalias 'romacs-popup--keys-restore #'romacs-floater--keys-restore)
(defalias 'romacs-popup--menu-command #'romacs-floater--menu-command)
(defalias 'romacs-popup--outside-mouse-p #'romacs-floater--outside-mouse-p)
(defalias 'romacs-popup--menu-key #'romacs-floater--menu-key)

(defun romacs-popup-take-keys (buffer &optional on-exit)
  "Make the menu showing BUFFER take the keys its local map binds
\(`romacs-floater-take-keys'), hidden by `romacs-popup-hide' on its
exit, then ON-EXIT, if given."
  (romacs-floater-take-keys buffer on-exit #'romacs-popup-hide))

(defun romacs-popup-menu-key ()
  "Run the key just typed in the menu taking keys, or hide it and replay it."
  (declare (completion ignore))
  (interactive)
  (romacs-floater--menu-key (this-command-keys-vector)))

;;;###autoload
(defun romacs-popup-display-buffer (buffer alist)
  "Show BUFFER as a centred `palette' menu taking its keys
\(`romacs-popup-take-keys'): a `display-buffer' action, as an entry of
`display-buffer-alist' names it.  ALIST's `window-width', a fraction of
the frame's columns or a number of them (by default 0.7), and
`window-height', its most lines (by default the frame's less six), size
it.  Return its window, or nil when it cannot show."
  (let* ((root (romacs-layer--root-frame))
         (width (or (alist-get 'window-width alist) 0.7))
         (columns (if (integerp width) width (floor (* (frame-width root) width))))
         (most (or (alist-get 'window-height alist) (max 6 (- (frame-text-lines root) 6))))
         (frame (romacs-popup-show 'palette buffer :columns columns :max-lines most
                                   :lines (min most (with-current-buffer buffer (count-lines (point-min) (point-max)))))))
    (when frame
      (romacs-popup-take-keys buffer)
      ;; A menu's own look: no mode line of its window.
      (set-window-parameter (frame-root-window frame) 'mode-line-format 'none)
      (frame-root-window frame))))

(defconst romacs-popup--drawer-band-remaps
  '((header-line romacs-popup-drawer-header)
    (header-line-active romacs-popup-drawer-header)
    (header-line-inactive romacs-popup-drawer-header)
    (mode-line romacs-popup-drawer-footer)
    (mode-line-active romacs-popup-drawer-footer)
    (mode-line-inactive romacs-popup-drawer-footer))
  "Face remappings so a drawer's header and footer bands match its glass.")

(defun romacs-popup--style-drawer-bands (buffer)
  "Remap BUFFER's header-line and mode-line faces to match drawer glass."
  (when (and (display-graphic-p)
             (not (plist-get (cdar (get 'romacs-popup-drawer-footer 'face-defface-spec)) :overline)))
    (romacs-popup--key-spec))
  (with-current-buffer buffer
    (unless (assq 'header-line face-remapping-alist)
      (setq-local face-remapping-alist
                  (append romacs-popup--drawer-band-remaps face-remapping-alist)))))

(defun romacs-popup--unstyle-drawer-bands (buffer)
  "Remove drawer glass band remappings added to BUFFER."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (setq-local face-remapping-alist
                  (seq-remove (lambda (entry) (member entry romacs-popup--drawer-band-remaps))
                              face-remapping-alist)))))

;;;###autoload
(defun romacs-popup-drawer-display-buffer (buffer alist)
  "Show BUFFER as a floating glass side `drawer' taking its keys
\(`romacs-popup-take-keys'): a `display-buffer' action.  ALIST's `side'
is `left' (default) or `right', `window-width' is a column count or
fraction of the frame's width (default 56, clamped to the frame), and
non-nil `footer' keeps BUFFER's `mode-line-format' pinned at the bottom
as a glass footer (otherwise hidden).  Return its window, or nil."
  (let* ((root (romacs-layer--root-frame))
         (total (frame-width root))
         (side (or (alist-get 'side alist) 'left))
         (width (or (alist-get 'window-width alist) 56))
         (raw (if (integerp width) width (floor (* total width))))
         (columns (max 32 (min raw (max 32 (- total 6)))))
         (frame (progn (romacs-popup--style-drawer-bands buffer)
                       (romacs-popup-show 'drawer buffer :anchor side :columns columns))))
    (when frame
      (romacs-popup-take-keys buffer)
      (let* ((win (frame-root-window frame))
             (footer (or (alist-get 'footer alist)
                         (with-current-buffer buffer
                           (and (local-variable-p 'mode-line-format)
                                (not (eq mode-line-format (default-value 'mode-line-format))))))))
        (set-window-parameter win 'mode-line-format (if footer nil 'none))
        win))))

(provide 'romacs-popup)
;;; romacs-popup.el ends here

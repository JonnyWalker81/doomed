;;; romacs-mode-menu.el --- Universal mode menu and grouped prefix menus  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; One universal mode menu (`romacs-mode-menu', bound to `C-;' and
;; `C-c ?' by `romacs-mode-menu-mode') and grouped prefix menus replacing
;; which-key's flat key list.
;;
;; Both reuse `keymap-popup' descriptions and `romacs-grid' layout:
;; - Pressing `C-;' or `C-c ?' opens the current buffer's registered menu, its
;;   annotated local keymap, or an automatically grouped fallback of the
;;   buffer's live local bindings.
;; - Pausing after a prefix key (`C-x', `C-c', `C-h', `C-x p', ...)
;;   renders curated groups from `keymap-popup' annotations on that
;;   prefix (or derived from the mode's own annotated map), with live
;;   mode/minor-mode additions kept visible and extra bindings paged via
;;   `C-h'.  Unannotated prefixes auto-group into Mode, Submenus, and
;;   Commands with humanised labels instead of raw symbol names.
;;
;; Domain packages register their own menus with
;; `romacs-mode-menu-register' and `romacs-mode-menu-register-prefix';
;; lazy `(FEATURE . SYMBOL)' targets load on first use.

;;; Code:

(eval-when-compile (require 'cl-lib))
(require 'seq)
(require 'subr-x)
(require 'romacs-grid)
(require 'romacs-popup)
(require 'keymap-popup)

;; Ensure `keymap-popup' uses Romacs's floating glass panel when `romacs-popup'
;; is loaded, even if `keymap-popup' loaded earlier before `romacs-popup'.
(when (and (fboundp 'romacs-popup-show)
           (eq (default-value 'keymap-popup-backend)
               #'keymap-popup-backend-side-window))
  (set-default 'keymap-popup-backend #'keymap-popup-backend-layer))

(defgroup romacs-mode-menu nil
  "Universal mode menu and grouped prefix menus."
  :group 'romacs-popup)

(defun romacs-mode-menu--sync-prefix-renderer ()
  "Sync `romacs-popup-prefix-renderer' with `romacs-mode-menu-mode'."
  (setq romacs-popup-prefix-renderer
        (and (bound-and-true-p romacs-mode-menu-mode)
             romacs-mode-menu-prefix-hints
             #'romacs-mode-menu--render-prefix-panel)))

(defcustom romacs-mode-menu-prefix-hints t
  "When non-nil, `romacs-mode-menu-mode' renders prefix hints as grouped menus."
  :type 'boolean
  :set (lambda (option value)
         (set-default option value)
         (romacs-mode-menu--sync-prefix-renderer))
  :group 'romacs-mode-menu)

(defvar romacs-mode-menu--saved-global nil
  "Prior `global-map' bindings replaced by `romacs-mode-menu-mode'.
Alist of (KEY . DEF) entries.")

(defun romacs-mode-menu--keys ()
  "Return the list of valid key strings configured in `romacs-mode-menu-key'."
  (let ((raw (cond ((stringp romacs-mode-menu-key) (list romacs-mode-menu-key))
                   ((listp romacs-mode-menu-key) romacs-mode-menu-key))))
    (delete-dups (seq-filter (lambda (k) (and (stringp k) (key-valid-p k))) raw))))

(defun romacs-mode-menu--raw-global-binding (key)
  "Return the raw binding for KEY in `global-map' without running filters."
  (let* ((vec (key-parse key))
         (n (length vec))
         (parent (if (> n 1) (lookup-key global-map (substring vec 0 (1- n)) t) global-map))
         (last (and (> n 0) (aref vec (1- n)))))
    (when (keymapp parent)
      (catch 'found
        (map-keymap-internal
         (lambda (ev def) (when (equal ev last) (throw 'found def)))
         parent)
        nil))))

(defun romacs-mode-menu--restore-global-key ()
  "Restore the previous raw `global-map' bindings for `romacs-mode-menu'."
  (dolist (entry romacs-mode-menu--saved-global)
    (pcase-let ((`(,key . ,prev) entry))
      (when (eq (romacs-mode-menu--raw-global-binding key) #'romacs-mode-menu)
        (define-key global-map (key-parse key) prev))))
  (setq romacs-mode-menu--saved-global nil))

(defun romacs-mode-menu--install-global-key ()
  "Bind `romacs-mode-menu' in `global-map' when `romacs-mode-menu-mode' is on.
Using `global-map' preserves modes that bind `C-c' as a direct command
\(browser insert, terminal) or bind `C-c ?' locally (BibTeX)."
  (romacs-mode-menu--restore-global-key)
  (when (bound-and-true-p romacs-mode-menu-mode)
    (dolist (key (romacs-mode-menu--keys))
      (let ((prev (romacs-mode-menu--raw-global-binding key)))
        (unless (eq prev #'romacs-mode-menu)
          (push (cons key prev) romacs-mode-menu--saved-global))
        (define-key global-map (key-parse key) #'romacs-mode-menu)))))

(defun romacs-mode-menu--set-key (option value)
  "Set OPTION to VALUE and update the global bindings when active."
  (romacs-mode-menu--restore-global-key)
  (set-default option value)
  (romacs-mode-menu--install-global-key))

(defcustom romacs-mode-menu-key '("C-;" "C-c ?")
  "Key sequence or list of key sequences bound globally to `romacs-mode-menu'."
  :type '(choice (const :tag "None" nil) key (repeat key))
  :set #'romacs-mode-menu--set-key
  :group 'romacs-mode-menu)

(defvar romacs-mode-menu--modes (make-hash-table :test 'eq)
  "Map of major or minor mode symbol to registered menu target.")

(defvar romacs-mode-menu--prefixes (make-hash-table :test 'equal)
  "Map of (PREFIX-VECTOR . MODE-OR-NIL) to registered prefix menu target.")

(defconst romacs-mode-menu--ignored-commands
  '(self-insert-command undefined ignore digit-argument negative-argument
    universal-argument)
  "Commands omitted from automatically grouped fallback menus.")

(defconst romacs-mode-menu--ignored-events
  '(menu-bar tool-bar tab-bar header-line mode-line remap keymap-popup
    t left-fringe right-fringe vertical-scroll-bar horizontal-scroll-bar)
  "Non-keyboard events omitted from automatically grouped fallback menus.")

;;; Registration

(defun romacs-mode-menu--normalize-prefix (prefix)
  "Return PREFIX as a key vector."
  (cond ((vectorp prefix) prefix)
        ((stringp prefix) (key-parse prefix))
        (t (error "Invalid prefix key: %S" prefix))))

;;;###autoload
(defun romacs-mode-menu-register (mode target)
  "Register TARGET as the mode menu for major or minor MODE.
TARGET is a keymap symbol, a command or zero-argument function returning
a keymap, or a lazy `(FEATURE . SYMBOL)' pair loaded on first use."
  (puthash mode target romacs-mode-menu--modes)
  target)

;;;###autoload
(defun romacs-mode-menu-register-prefix (prefix target &optional mode)
  "Register TARGET as the grouped prefix menu for PREFIX.
PREFIX is a key string (e.g. \"C-x\") or key vector.  When MODE is
non-nil, apply to buffers derived from MODE.  TARGET is a keymap symbol,
function returning a keymap, or a lazy `(FEATURE . SYMBOL)' pair."
  (let ((key (cons (romacs-mode-menu--normalize-prefix prefix) mode)))
    (puthash key target romacs-mode-menu--prefixes)
    target))

(defun romacs-mode-menu--resolve-target (target)
  "Resolve TARGET, loading its feature when it is a `(FEATURE . SYMBOL)' pair."
  (if (and (consp target) (symbolp (car target)) (symbolp (cdr target)))
      (and (require (car target) nil t) (cdr target))
    target))

(defun romacs-mode-menu--mode-chain (mode)
  "Return MODE and its `derived-mode-parent' ancestors, most specific first."
  (let (chain (cur mode) (seen (make-hash-table :test 'eq)))
    (while (and cur (symbolp cur) (not (gethash cur seen)))
      (puthash cur t seen)
      (push cur chain)
      (setq cur (get cur 'derived-mode-parent)))
    (nreverse chain)))

;;; Label helpers

(defun romacs-mode-menu--strip-mode-prefix (words mode)
  "Drop leading WORDS shared with MODE's name, keeping at least one word."
  (let ((mode-words (and mode (split-string (symbol-name mode) "-" t))))
    (while (and (cdr words) mode-words
                (or (equal (car words) (car mode-words))
                    (and (equal (car words) "romacs")
                         (equal (car mode-words) "romacs"))))
      (setq words (cdr words) mode-words (cdr mode-words)))
    (when (and (cdr words) (member (car words) '("romacs" "mode")))
      (setq words (cdr words)))
    words))

(defun romacs-mode-menu--humanise-name (name &optional mode)
  "Turn Elisp symbol NAME into a short readable label, stripping MODE words."
  (let* ((clean (replace-regexp-in-string
                 "\\(?:-\\(?:prefix\\|command\\|map\\)\\)+\\'" "" name))
         (clean (replace-regexp-in-string "\\`ctl-x-" "" clean))
         (words (romacs-mode-menu--strip-mode-prefix
                 (split-string clean "-" t) mode))
         (joined (mapconcat #'identity words " ")))
    (if (string-empty-p joined) name
      (concat (upcase (substring joined 0 1)) (substring joined 1)))))

(defun romacs-mode-menu--binding-label (binding &optional mode)
  "Return a readable label for keymap BINDING in MODE, or nil."
  (cond
   ((and (consp binding) (eq (car binding) 'menu-item))
    (or (and (stringp (nth 1 binding)) (not (string-empty-p (nth 1 binding)))
             (nth 1 binding))
        (romacs-mode-menu--binding-label (nth 2 binding) mode)))
   ((symbolp binding)
    (romacs-mode-menu--humanise-name (symbol-name binding) mode))
   ((keymapp binding)
    (or (keymap-prompt binding)
        (and-let* ((var (romacs-popup--map-variable binding)))
          (romacs-mode-menu--humanise-name (symbol-name var) mode))
        "Prefix"))
   ((functionp binding)
    (let ((doc (ignore-errors (documentation binding t))))
      (if (and doc (not (string-empty-p doc)))
          (car (split-string doc "\n"))
        "Command")))))

;;; Mode menu resolution and automatic fallback

(defun romacs-mode-menu--event-typed-p (event)
  "Return non-nil when keymap EVENT is a keyboard event."
  (cond
   ((integerp event) t)
   ((consp event) (and (integerp (car event)) (integerp (cdr event))))
   ((symbolp event)
    (and (not (memq event romacs-mode-menu--ignored-events))
         (not (string-match-p "mouse\\|wheel\\|drag\\|touch"
                              (symbol-name event)))))))

(defun romacs-mode-menu--effective-binding (binding)
  "Unwrap a `menu-item' BINDING to its real command or keymap."
  (if (and (consp binding) (eq (car binding) 'menu-item))
      (nth 2 binding)
    binding))

(defun romacs-mode-menu--collect-entries (map &optional prefix)
  "Collect displayable entries from keymap MAP under optional PREFIX vector.
Returns records (KEY-STR LABEL PREFIX-P BUCKET BINDING)."
  (let (out (seen (make-hash-table :test 'equal)))
    (map-keymap
     (lambda (event binding)
       (let ((eff (romacs-mode-menu--effective-binding binding)))
         (when (and eff (romacs-mode-menu--event-typed-p event)
                    (not (consp event))
                    (not (memq eff romacs-mode-menu--ignored-commands)))
           (let* ((vec (if prefix (vconcat prefix (vector event)) (vector event)))
                  (key-str (key-description vec)))
             (unless (or (gethash key-str seen)
                         (eq eff #'romacs-mode-menu))
               (puthash key-str t seen)
               (cond
                ((and (null prefix) (memq event (list ?\C-c meta-prefix-char)) (keymapp eff))
                 (setq out (nconc (nreverse (romacs-mode-menu--collect-entries
                                             eff (vector event)))
                                  out)))
                ((keymapp eff)
                 (push (list key-str (romacs-mode-menu--binding-label binding major-mode)
                             t 'submenus eff)
                       out))
                ((commandp eff)
                 (let ((bucket (cond
                                ((and prefix (eql (aref prefix 0) ?\C-c)) 'mode)
                                (prefix 'keys)
                                ((and (integerp event) (>= event ?\s) (< event 127))
                                 'actions)
                                (t 'keys))))
                   (push (list key-str (romacs-mode-menu--binding-label binding major-mode)
                               nil bucket eff)
                         out)))))))))
     map)
    (nreverse out)))

(defun romacs-mode-menu--bucket-specs (entries bucket title)
  "Build `keymap-popup-attach' specs for BUCKET entries under TITLE."
  (let ((items (seq-filter (lambda (e) (eq (nth 3 e) bucket)) entries)))
    (when items
      (cons :group
            (cons title
                  (mapcan (lambda (e)
                            (if (nth 2 e)
                                (list (nth 0 e) (list (nth 1 e) :keymap (nth 4 e)))
                              (list (nth 0 e) (list (nth 1 e) (nth 4 e)))))
                          items))))))

(defun romacs-mode-menu--fallback-exit-key (_map)
  "Return the universal dismiss key (`C-g') for fallback menus."
  "C-g")

(defun romacs-mode-menu--fallback-keymap ()
  "Build a grouped `keymap-popup' keymap from the current buffer's local map."
  (let* ((local (or (current-local-map) (current-global-map)))
         (entries (romacs-mode-menu--collect-entries local))
         (specs (append (romacs-mode-menu--bucket-specs entries 'actions "Actions")
                        (romacs-mode-menu--bucket-specs entries 'mode "Mode (C-c)")
                        (romacs-mode-menu--bucket-specs entries 'keys "Keys")
                        (romacs-mode-menu--bucket-specs entries 'submenus "Submenus")))
         (map (make-sparse-keymap))
         (title (string-trim (substring-no-properties (format-mode-line mode-name)))))
    (set-keymap-parent map local)
    (when specs
      (keymap-popup-attach map specs
                           :description (if (string-empty-p title) "Mode Menu" title)
                           :exit-key (romacs-mode-menu--fallback-exit-key local)))
    (and specs map)))

(defun romacs-mode-menu--registered-minor ()
  "Return the registered menu target for an active minor mode, or nil."
  (catch 'found
    (maphash (lambda (mode target)
               (when (and (boundp mode) (symbol-value mode)
                          (not (eq mode major-mode)))
                 (throw 'found target)))
             romacs-mode-menu--modes)
    nil))

(defun romacs-mode-menu--registered-major ()
  "Return the registered menu target for `major-mode' or an ancestor, or nil."
  (cl-loop for mode in (romacs-mode-menu--mode-chain major-mode)
           for target = (gethash mode romacs-mode-menu--modes)
           when target return target))

(defun romacs-mode-menu--target-keymap (target)
  "Resolve TARGET to a keymap if it names or returns one, else nil."
  (let ((resolved (romacs-mode-menu--resolve-target target)))
    (cond
     ((keymapp resolved) resolved)
     ((and (symbolp resolved) (boundp resolved) (keymapp (symbol-value resolved)))
      (symbol-value resolved))
     ((and (functionp resolved) (not (commandp resolved)))
      (let ((val (funcall resolved)))
        (and (keymapp val) val))))))

(defun romacs-mode-menu--open-target (target)
  "Open mode menu TARGET (keymap symbol, command, function, or lazy pair)."
  (let ((resolved (romacs-mode-menu--resolve-target target)))
    (cond
     ((keymapp resolved) (keymap-popup resolved) t)
     ((and (symbolp resolved) (boundp resolved) (keymapp (symbol-value resolved)))
      (keymap-popup (symbol-value resolved)) t)
     ((commandp resolved) (call-interactively resolved) t)
     ((functionp resolved)
      (let ((res (funcall resolved)))
        (when (keymapp res) (keymap-popup res)))
      t))))

(defun romacs-mode-menu--local-annotated-p (map)
  "Return non-nil when keymap MAP carries `keymap-popup' descriptions."
  (and (keymapp map)
       (keymap-popup--descriptions-present-p
        (keymap-popup--collect-descriptions map))))

;;;###autoload
(defun romacs-mode-menu ()
  "Open the organized floater menu for the current buffer's mode.
Checks registered minor-mode menus, registered major-mode menus (walking
parent modes), an annotated local keymap, and finally builds a grouped
menu automatically from the buffer's live local bindings."
  (interactive)
  (let ((minor (romacs-mode-menu--registered-minor))
        (major (romacs-mode-menu--registered-major))
        (local (current-local-map)))
    (cond
     ((and minor (romacs-mode-menu--open-target minor)))
     ((and major (romacs-mode-menu--open-target major)))
     ((romacs-mode-menu--local-annotated-p local)
      (keymap-popup local))
     ((when-let* ((fallback (romacs-mode-menu--fallback-keymap)))
        (keymap-popup fallback)
        t))
     (t (message "No mode bindings in %s" major-mode)))))

;;; Organized prefix menus (replacing which-key flat lists)

(defun romacs-mode-menu--prefix-keymap (prefix)
  "Return (MAP . MODE-STRIP-PREFIX) for PREFIX, or nil if uncurated.
Checks registered mode-specific prefix menus, live annotated keymaps at
PREFIX, registered global prefix menus, and the current mode's menu."
  (let ((vec (romacs-mode-menu--normalize-prefix prefix)))
    (or
     (cl-loop for mode in (romacs-mode-menu--mode-chain major-mode)
              for target = (gethash (cons vec mode) romacs-mode-menu--prefixes)
              for map = (and target (romacs-mode-menu--target-keymap target))
              when (romacs-mode-menu--local-annotated-p map)
              return (cons map nil))
     (cl-loop for active in (current-active-maps t)
              for sub = (lookup-key active vec t)
              when (romacs-mode-menu--local-annotated-p sub)
              return (cons sub nil))
     (when-let* ((target (gethash (cons vec nil) romacs-mode-menu--prefixes))
                 (map (romacs-mode-menu--target-keymap target))
                 ((romacs-mode-menu--local-annotated-p map)))
       (cons map nil))
     (when-let* ((target (or (romacs-mode-menu--registered-minor)
                             (romacs-mode-menu--registered-major)))
                 (map (romacs-mode-menu--target-keymap target))
                 ((romacs-mode-menu--local-annotated-p map)))
       (cons map (key-description vec))))))

(defun romacs-mode-menu--strip-prefix-rows (rows prefix-str)
  "Filter ROWS to entries under PREFIX-STR and strip that prefix from keys.
Drop entries shadowed by `romacs-mode-menu-key' while `romacs-mode-menu-mode'
is enabled."
  (let ((lead (concat prefix-str " "))
        (menu-keys (and (bound-and-true-p romacs-mode-menu-mode)
                        (romacs-mode-menu--keys))))
    (keymap-popup--dedupe-descriptions
     (keymap-popup--map-groups
      rows
      (lambda (group)
        (plist-put
         (copy-sequence group) :entries
         (seq-keep
          (lambda (entry)
            (let ((k (plist-get entry :key)))
              (when (and (stringp k) (string-prefix-p lead k)
                         (not (member k menu-keys)))
                (plist-put (copy-sequence entry) :key
                           (substring k (length lead))))))
          (plist-get group :entries))))))))

(defun romacs-mode-menu--rows-keys (rows)
  "Return a hash-table of key strings present in ROWS."
  (let ((seen (make-hash-table :test 'equal)))
    (dolist (row rows seen)
      (dolist (group row)
        (dolist (entry (plist-get group :entries))
          (when-let* ((k (plist-get entry :key)))
            (puthash k t seen)))))))

(defun romacs-mode-menu--render-entry-line (key label prefix-p key-width)
  "Format one prefix menu line with right-aligned KEY, LABEL, PREFIX-P, KEY-WIDTH."
  (let* ((shown (keymap-popup--display-key key))
         (kw (max key-width (string-width shown)))
         (lead (make-string (- kw (string-width shown)) ?\s))
         (key-str (concat lead (propertize shown 'face 'keymap-popup-key)
                          (propertize "  " 'romacs-grid-align (+ 4 kw))))
         (text (if prefix-p
                   (propertize (concat label " ›") 'face 'keymap-popup-submenu)
                 (propertize label 'face 'romacs-popup-description))))
    (concat "  " key-str text)))

(defun romacs-mode-menu--render-winner-block (title winners)
  "Render WINNERS from `romacs-popup--card-entries' as a titled block."
  (when winners
    (let* ((kw (seq-reduce (lambda (w e)
                             (max w (string-width (keymap-popup--display-key (car e)))))
                           winners 0))
           (header (propertize title 'face 'keymap-popup-group-header))
           (lines (mapcar
                   (lambda (e)
                     (let* ((raw (nth 1 e))
                            (label (if (and (not (nth 2 e))
                                            (string-match-p "-" raw)
                                            (not (string-match-p " " raw)))
                                       (romacs-mode-menu--humanise-name raw major-mode)
                                     (if (string-empty-p raw) raw
                                       (concat (upcase (substring raw 0 1))
                                               (substring raw 1))))))
                       (romacs-mode-menu--render-entry-line
                        (car e) (romacs-grid-cut label 22) (nth 2 e) kw)))
                   winners)))
      (cons header lines))))

(defun romacs-mode-menu--split-extra-blocks (entries title max-per-block)
  "Chunk ENTRIES into titled blocks of at most MAX-PER-BLOCK items."
  (let (blocks (rest entries) (idx 0))
    (while rest
      (let* ((chunk (seq-take rest max-per-block))
             (hdr (if (= idx 0) title (format "%s (%d)" title (1+ idx)))))
        (push (romacs-mode-menu--render-winner-block hdr chunk) blocks)
        (setq rest (nthcdr max-per-block rest) idx (1+ idx))))
    (nreverse blocks)))

(defun romacs-mode-menu--filter-live-rows (rows prefix)
  "Filter curated ROWS against live bindings under PREFIX.
Return (FILTERED-ROWS . OVERRIDE-WINNERS), where OVERRIDE-WINNERS lists
live replacements for any curated entry shadowed by a different command."
  (let (overrides)
    (cons
     (keymap-popup--dedupe-descriptions
      (keymap-popup--map-groups
       rows
       (lambda (group)
         (plist-put
          (copy-sequence group) :entries
          (seq-filter
           (lambda (e)
             (let* ((key (plist-get e :key))
                    (full (and key (vconcat prefix (key-parse key))))
                    (live (and full (key-binding full t))))
               (cond
                ((null live) nil)
                ((eq (plist-get e :type) 'keymap) (keymapp live))
                ((eq (plist-get e :command) live) t)
                ((and (commandp live) (not (memq live romacs-mode-menu--ignored-commands)))
                 (push (list key (romacs-mode-menu--binding-label live major-mode)
                             nil 'mode 0 live nil nil)
                       overrides)
                 nil))))
           (plist-get group :entries))))))
     (nreverse overrides))))

(defun romacs-mode-menu--entry-covered-p (winner shown)
  "Return non-nil when WINNER's key or merged alias is in SHOWN."
  (or (gethash (car winner) shown)
      (seq-some (lambda (k) (gethash k shown)) (nth 6 winner))))

(defun romacs-mode-menu--prefix-winners (prefix)
  "Return live `romacs-popup--card-entries' for PREFIX without metadata rows."
  (seq-remove (lambda (e) (equal (car e) "<keymap-popup>"))
              (romacs-popup--card-entries (romacs-mode-menu--normalize-prefix prefix))))

(defun romacs-mode-menu--merge-mode-extras (overrides unshown strip-prefix)
  "Combine OVERRIDES with non-duplicated mode entries from UNSHOWN."
  (let ((seen (make-hash-table :test 'equal)) out)
    (dolist (e overrides)
      (unless (gethash (car e) seen)
        (puthash (car e) t seen)
        (push e out)))
    (unless strip-prefix
      (dolist (e unshown)
        (when (and (eq (nth 3 e) 'mode) (not (gethash (car e) seen)))
          (puthash (car e) t seen)
          (push e out))))
    (nreverse out)))

(defun romacs-mode-menu--curated-layout (prefix map strip-prefix)
  "Build (TITLE PRIMARY-BLOCKS EXTRA-BLOCKS ROW-COUNTS) from curated MAP."
  (let* ((raw (keymap-popup--resolve-descriptions
               (keymap-popup--collect-descriptions map) map))
         (winners (romacs-mode-menu--prefix-winners prefix))
         (stripped (if strip-prefix
                       (romacs-mode-menu--strip-prefix-rows raw strip-prefix)
                     raw))
         (filtered (romacs-mode-menu--filter-live-rows stripped prefix))
         (rows (car filtered))
         (overrides (cdr filtered))
         (rendered-rows (keymap-popup--rows-to-columns rows nil))
         (primary (apply #'append rendered-rows))
         (shown (romacs-mode-menu--rows-keys rows))
         (unshown (seq-remove (lambda (e)
                                (romacs-mode-menu--entry-covered-p e shown))
                              winners))
         (mode-extra (romacs-mode-menu--merge-mode-extras overrides unshown strip-prefix))
         (mode-keys (let ((h (make-hash-table :test 'equal)))
                      (dolist (e mode-extra h) (puthash (car e) t h))))
         (tail-extra (seq-remove (lambda (e) (gethash (car e) mode-keys)) unshown))
         (mode-blocks (and mode-extra
                           (list (romacs-mode-menu--render-winner-block
                                  "Mode" (seq-take mode-extra 14)))))
         (tail-blocks (and tail-extra
                           (romacs-mode-menu--split-extra-blocks
                            tail-extra "More" 12)))
         (desc (keymap-popup--meta map 'description))
         (title (and desc (keymap-popup--resolve-description desc))))
    (when primary
      (list title
            (append primary mode-blocks)
            tail-blocks
            (if (or mode-blocks strip-prefix) nil (mapcar #'length rendered-rows))))))

(defun romacs-mode-menu--auto-prefix-layout (prefix)
  "Build (TITLE PRIMARY-BLOCKS nil nil) by auto-grouping PREFIX bindings."
  (let* ((entries (romacs-mode-menu--prefix-winners prefix))
         (mode-items (seq-filter (lambda (e) (and (eq (nth 3 e) 'mode) (not (nth 2 e)))) entries))
         (submenus (seq-filter (lambda (e) (nth 2 e)) entries))
         (globals (seq-filter (lambda (e) (and (not (eq (nth 3 e) 'mode)) (not (nth 2 e)))) entries))
         (blocks (delq nil
                       (append
                        (romacs-mode-menu--split-extra-blocks mode-items "Mode" 12)
                        (romacs-mode-menu--split-extra-blocks submenus "Submenus" 12)
                        (romacs-mode-menu--split-extra-blocks globals "Commands" 12)))))
    (when blocks
      (list nil blocks nil nil))))

(defun romacs-mode-menu--prefix-can-page-p (prefix)
  "Return non-nil when `help-char' is unbound under PREFIX so paging works."
  (let ((vec (romacs-mode-menu--normalize-prefix prefix)))
    (null (key-binding (vconcat vec (vector help-char)) t))))

(defun romacs-mode-menu--prefix-pages (prefix rows cols)
  "Compute (TITLE . PAGES) for PREFIX inside ROWS by COLS, or nil."
  (let* ((vec (romacs-mode-menu--normalize-prefix prefix))
         (found (romacs-mode-menu--prefix-keymap vec))
         (layout (or (and found
                          (romacs-mode-menu--curated-layout
                           vec (car found) (cdr found)))
                     (romacs-mode-menu--auto-prefix-layout vec))))
    (when layout
      (pcase-let* ((`(,title ,primary ,extra ,row-counts) layout)
                   (body-rows (max 1 (- rows 5)))
                   (can-page (romacs-mode-menu--prefix-can-page-p vec))
                   (p1 (romacs-grid-pages primary body-rows cols row-counts))
                   (p2 (and can-page extra (romacs-grid-pages extra body-rows cols)))
                   (pages (if can-page (append p1 p2) (list (car p1)))))
        (when (car pages) (cons title pages))))))

(defun romacs-mode-menu--prefix-header (prefix title body-width)
  "Format the prefix panel header with PREFIX, TITLE, and right-aligned quit hint."
  (let* ((left (concat (propertize (key-description prefix) 'face 'keymap-popup-key)
                       (if (and title (not (string-empty-p title)))
                           (concat "  " (propertize title 'face 'keymap-popup-title))
                         "")))
         (hint (concat (propertize (substitute-command-keys "\\[keyboard-quit]")
                                   'face 'keymap-popup-key)
                       "  " (propertize "Dismiss" 'face 'romacs-popup-also)))
         (width (max body-width (+ (string-width left) 3 (string-width hint))))
         (gap (propertize (make-string (max 2 (- width (string-width left) (string-width hint))) ?\s)
                          'display `(space :align-to (- right ,(1+ (string-width hint))))))
         (rule (if (display-graphic-p)
                   (concat "\n" (propertize " " 'display '(space :align-to right :rule hairline)
                                            'face 'romacs-popup-dim))
                 "")))
    (concat left gap hint rule)))

(defun romacs-mode-menu--format-prefix-page (prefix title pages index)
  "Format page INDEX of PAGES for PREFIX and optional TITLE."
  (let* ((count (length pages))
         (page (nth index pages))
         (body-width (apply #'max 20 (mapcar #'string-width page)))
         (header (romacs-mode-menu--prefix-header prefix title body-width))
         (can-page (and (> count 1) (romacs-mode-menu--prefix-can-page-p prefix)))
         (footer (when can-page
                   (concat (propertize (format "  %d/%d · " (1+ index) count) 'face 'romacs-popup-also)
                           (propertize (key-description (vector help-char)) 'face 'keymap-popup-key)
                           (propertize (if (< (1+ index) count) " more bindings" " curated")
                                       'face 'romacs-popup-also)))))
    (concat header (if (display-graphic-p) "\n" "\n\n") (string-join page "\n")
            (if footer (concat "\n\n" footer) ""))))

(defun romacs-mode-menu--render-prefix-panel (prefix page)
  "Render PREFIX's grouped menu at PAGE into a floating `panel'."
  (let* ((room (romacs-popup-room 'panel))
         (cols (max 20 (1- (car room))))
         (rows (max 6 (cdr room)))
         (result (romacs-mode-menu--prefix-pages prefix rows cols)))
    (when result
      (pcase-let* ((`(,title . ,pages) result)
                   (idx (mod page (length pages)))
                   (text (romacs-mode-menu--format-prefix-page prefix title pages idx))
                   (lines (split-string text "\n"))
                   (width (1+ (seq-reduce (lambda (w l) (max w (romacs-layer--toast-width l))) lines 1)))
                   (height (length lines)))
        (romacs-popup-show-prefix 'panel prefix idx pages text
                                  :columns (min width cols) :lines height)))))

;;; Global minor mode

(declare-function org-at-table-p "org" (&optional table-type))
(declare-function org-table-field-info "org-table" (arg))
(defvar org-mode-map)

(defun romacs-mode-menu--org-help-filter (cmd)
  "Use `romacs-mode-menu' outside Org tables while bound to `C-c ?'."
  (if (and (bound-and-true-p romacs-mode-menu-mode)
           (member "C-c ?" (romacs-mode-menu--keys))
           (not (org-at-table-p)))
      #'romacs-mode-menu
    cmd))

(with-eval-after-load 'org
  (when (eq (keymap-lookup org-mode-map "C-c ?") #'org-table-field-info)
    (keymap-set org-mode-map "C-c ?"
                '(menu-item "" org-table-field-info
                            :filter romacs-mode-menu--org-help-filter))))

;;;###autoload
(define-minor-mode romacs-mode-menu-mode
  "Bind `romacs-mode-menu' globally and replace which-key pasta with grouped menus."
  :global t
  :group 'romacs-mode-menu
  (romacs-mode-menu--install-global-key)
  (romacs-mode-menu--sync-prefix-renderer))

;;; Built-in lazy registrations (loaded on first use)

(dolist (spec '(("C-x" . (romacs-menus-prefixes . romacs-menus-ctl-x-map))
                ("C-h" . (romacs-menus-prefixes . romacs-menus-help-map))
                ("C-x p" . (romacs-menus-prefixes . romacs-menus-project-map))
                ("C-x v" . (romacs-menus-prefixes . romacs-menus-vc-map))
                ("C-x r" . (romacs-menus-prefixes . romacs-menus-register-map))
                ("C-x W" . (romacs-menus-prefixes . romacs-menus-window-map))
                ("C-x t" . (romacs-menus-prefixes . romacs-menus-tab-map))
                ("C-x 4" . (romacs-menus-prefixes . romacs-menus-other-window-map))
                ("C-x 5" . (romacs-menus-prefixes . romacs-menus-frame-map))
                ("C-x n" . (romacs-menus-prefixes . romacs-menus-narrow-map))
                ("C-x x" . (romacs-menus-prefixes . romacs-menus-buffer-map))
                ("M-s" . (romacs-menus-prefixes . romacs-menus-search-map))
                ("M-g" . (romacs-menus-prefixes . romacs-menus-goto-map))))
  (romacs-mode-menu-register-prefix (car spec) (cdr spec)))

(dolist (spec '((org-mode . (romacs-menus-editing . romacs-menus-org-map))
                (prog-mode . (romacs-menus-editing . romacs-menus-prog-map))
                (emacs-lisp-mode . (romacs-menus-editing . romacs-menus-elisp-map))
                (markdown-mode . (romacs-menus-editing . romacs-menus-markdown-map))
                (markdown-ts-mode . (romacs-menus-editing . romacs-menus-markdown-map))
                (text-mode . (romacs-menus-editing . romacs-menus-text-map))
                (sh-mode . (romacs-menus-editing . romacs-menus-sh-map))
                (bash-ts-mode . (romacs-menus-editing . romacs-menus-sh-map))
                (dired-mode . (romacs-menus-tools . romacs-menus-dired-map))
                (ibuffer-mode . (romacs-menus-tools . romacs-menus-ibuffer-map))
                (diff-mode . (romacs-menus-tools . romacs-menus-diff-map))
                (compilation-mode . (romacs-menus-tools . romacs-menus-compilation-map))
                (grep-mode . (romacs-menus-tools . romacs-menus-grep-map))
                (occur-mode . (romacs-menus-tools . romacs-menus-occur-map))
                (help-mode . (romacs-menus-tools . romacs-menus-help-mode-map))
                (Info-mode . (romacs-menus-tools . romacs-menus-info-map))
                (eshell-mode . (romacs-menus-tools . romacs-menus-eshell-map))
                (comint-mode . (romacs-menus-tools . romacs-menus-comint-map))
                (log-edit-mode . (romacs-menus-tools . romacs-menus-log-edit-map))
                (vc-dir-mode . (romacs-menus-tools . romacs-menus-vc-dir-map))))
  (romacs-mode-menu-register (car spec) (cdr spec)))

(provide 'romacs-mode-menu)
;;; romacs-mode-menu.el ends here

;;; romacs-browser-mode.el --- A keyboard-driven web page in a buffer  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later

;;; Commentary:

;; A buffer in `romacs-browser-mode' shows one web page and drives it from
;; the keyboard, in one of three states, named in the mode line:
;;
;; - Normal: plain keys are commands (`romacs-browser-mode-map'): f follows
;;   a hint, o opens a URL, l and r go back and forward, n, p, SPC and DEL
;;   scroll, and C-q sends the next key to the page as is.  Unbound keys
;;   (printing or not) go to the page.
;; - Insert: keys go to the page, except C-g and ESC (back to Normal),
;;   C-x, M-x and C-h.  C-q sends the next key whatever it is.  The page
;;   focusing a text field enters it, leaving the field leaves it.
;; - Passthrough: for a web app's own shortcuts.  Keys go to the page but
;;   C-c, C-x, M-x and C-g, as in a terminal running a full-screen
;;   program; C-c C-j toggles it, as it does in a terminal.
;;
;; A state's keymap is chosen as each key sequence starts, so a page
;; event between the keys of C-x b does not split it.  The mouse goes to
;; the page in every state (`romacs-browser-pointer').
;;
;; A page that crashes, or whose helper ends, leaves its buffer one line
;; saying so; g opens its URL again in the buffer.

;;; Code:

(require 'keymap-popup)
(require 'romacs-browser)
(require 'romacs-browser-adblock)
(require 'romacs-browser-dark)
(require 'romacs-browser-dialogs)
(require 'romacs-browser-downloads)
(require 'romacs-browser-log)
(require 'romacs-browser-url)
(require 'romacs-browser-hint)
(require 'romacs-browser-kill)
(require 'romacs-browser-view)
(require 'romacs-browser-popup)
(require 'romacs-browser-pointer)
(require 'romacs-mode-buffers)

(declare-function romacs-browser--go "prims/browser.rs" (id how))
(declare-function romacs-browser--key "prims/browser.rs" (id event &optional editing))
(declare-function romacs-browser-page-state "prims/browser.rs" (id))
(declare-function romacs-term-passthrough-keymap "romacs-term" (exceptions &optional command))
(declare-function romacs-pane-header-sync-buffer "romacs-pane-header" ())

(defface romacs-browser-normal-state
  '((t :inherit mode-line-emphasis))
  "Face of the mode line's Normal badge in a browser buffer."
  :group 'romacs-browser)

(defface romacs-browser-insert-state
  '((t :inherit success :weight bold))
  "Face of the mode line's Insert badge in a browser buffer."
  :group 'romacs-browser)

(defface romacs-browser-passthrough-state
  '((t :inherit warning :weight bold))
  "Face of the mode line's Passthrough badge in a browser buffer."
  :group 'romacs-browser)

(defface romacs-browser-zoom-badge
  '((t :inherit mode-line-emphasis))
  "Face of the mode line's zoom percentage badge in a browser buffer."
  :group 'romacs-browser)

(defcustom romacs-browser-zoom-step 0.5
  "CEF zoom level step for `romacs-browser-zoom-in' and `romacs-browser-zoom-out'.
CEF scales pages by 1.2^level, so 0.5 is roughly 10% per step."
  :type 'number
  :group 'romacs-browser)

(defcustom romacs-browser-buffer-name-format "*web: %s*"
  "Format string for naming a browser buffer from its page's title.
Must contain one `%s' placeholder for the page title."
  :type 'string
  :group 'romacs-browser)

(defconst romacs-browser--header-line-format
  '(:eval (plist-get romacs-browser-state :url))
  "Header-line format showing the current page URL when enabled.")

(defun romacs-browser--set-show-header-line (symbol value)
  "Set SYMBOL to VALUE; sync live browser buffers' header line and float."
  (set-default symbol value)
  (let ((fmt (and value romacs-browser--header-line-format)))
    (dolist (buf (buffer-list))
      (when (and (buffer-live-p buf) (provided-mode-derived-p (buffer-local-value 'major-mode buf) 'romacs-browser-mode))
        (with-current-buffer buf
          (setq-local header-line-format fmt)
          (when (fboundp 'romacs-pane-header-sync-buffer) (romacs-pane-header-sync-buffer))))))
  (force-mode-line-update t))

(defcustom romacs-browser-show-header-line nil
  "When non-nil, show the page URL in the browser buffer's header line.
Defaults to nil so the web page fills the entire viewport."
  :type 'boolean
  :set #'romacs-browser--set-show-header-line
  :group 'romacs-browser)

(defvar-local romacs-browser-key-state 'normal
  "Where this browser buffer's keys go: `normal', `insert' or `passthrough'.")

(defvar-local romacs-browser--editable-focus nil
  "Whether the page's focus took text at its last state event.")

(defvar-local romacs-browser--find-text nil
  "The text the last find in this page looked for.")

(defvar-local romacs-browser--zoom-percent 100
  "Current zoom percentage of this browser buffer's page.")

;;;; Keymaps

;;;###autoload
(defvar romacs-browser-prefix-map
  (let ((map (make-sparse-keymap)))
    (define-key map "o" #'romacs-browser)
    (define-key map "w" #'romacs-browser)
    (define-key map "O" #'romacs-browser-other-window)
    (define-key map "b" #'romacs-browser-switch-buffer)
    (define-key map "s" #'romacs-browser-search-words)
    (define-key map "l" #'romacs-browser-log)
    (define-key map "u" #'romacs-browser-adblock-update)
    (define-key map "a" #'romacs-browser-adblock-status)
    (define-key map "d" #'romacs-browser-downloads-status)
    (define-key map "D" #'romacs-browser-download-dired)
    (define-key map "k" #'romacs-browser-download-cancel)
    map)
  "Global prefix map for opening, switching, and inspecting browser pages.
\\{romacs-browser-prefix-map}")

;;;###autoload
(define-key ctl-x-map "w" romacs-browser-prefix-map)

(defvar romacs-browser-mode-map
  (let ((map (make-sparse-keymap)))
    (dolist (binding
             '(("f" . romacs-browser-follow-hint) ("F" . romacs-browser-follow-hint-new-buffer)
               ("y" . romacs-browser-copy-hint-url) ("o" . romacs-browser-open)
               ("O" . romacs-browser-open-new-buffer)
               ("C-l" . romacs-browser-open) ("M-l" . romacs-browser-open-new-buffer)
               ("l" . romacs-browser-back) ("r" . romacs-browser-forward)
               ("g" . romacs-browser-reload) ("C-c C-r" . romacs-browser-reload)
               ("w" . romacs-browser-copy-url) ("C-c C-u" . romacs-browser-copy-url)
               ("C-c C-l" . romacs-browser-copy-hint-url)
               ("i" . romacs-browser-insert) ("C-c C-i" . romacs-browser-insert)
               ("n" . romacs-browser-scroll-line-down) ("C-n" . romacs-browser-scroll-line-down)
               ("p" . romacs-browser-scroll-line-up) ("C-p" . romacs-browser-scroll-line-up)
               ("C-b" . romacs-browser-scroll-left) ("C-f" . romacs-browser-scroll-right)
               ("SPC" . romacs-browser-scroll-page-down) ("DEL" . romacs-browser-scroll-page-up)
               ("<backspace>" . romacs-browser-scroll-page-up)
               ("M-<" . romacs-browser-scroll-top) ("M->" . romacs-browser-scroll-bottom)
               ("/" . romacs-browser-find) ("C-s" . romacs-browser-find)
               ("C-r" . romacs-browser-find-backward)
               ("C-q" . romacs-browser-send-next-key)
               ("C-c C-j" . romacs-browser-passthrough)
               ("C-c C-a" . romacs-browser-toggle-adblock)
               ("C-c C-d" . romacs-browser-toggle-dark-mode)
               ("C-+" . romacs-browser-zoom-in)
               ("C-=" . romacs-browser-zoom-in)
               ("C--" . romacs-browser-zoom-out)
               ("C-0" . romacs-browser-zoom-reset)
               ("C-y" . romacs-browser-yank)
               ("M-y" . romacs-browser-yank-from-kill-ring)
               ("M-w" . romacs-browser-kill-ring-save)
               ("C-w" . romacs-browser-kill-region)
               ("<remap> <yank>" . romacs-browser-yank)
               ("<remap> <yank-from-kill-ring>" . romacs-browser-yank-from-kill-ring)
               ("<remap> <kill-ring-save>" . romacs-browser-kill-ring-save)
               ("<remap> <kill-region>" . romacs-browser-kill-region)
               ("<remap> <self-insert-command>" . romacs-browser-send-key)
               ("<remap> <scroll-up-command>" . romacs-browser-scroll-page-down)
               ("<remap> <scroll-down-command>" . romacs-browser-scroll-page-up)
               ("<remap> <beginning-of-buffer>" . romacs-browser-scroll-top)
               ("<remap> <end-of-buffer>" . romacs-browser-scroll-bottom)))
      (define-key map (kbd (car binding)) (cdr binding)))
    ;; Override `special-mode-map's non-browser page keys and forward
    ;; unbound non-printing keys to the page.
    (dolist (key '("0" "1" "2" "3" "4" "5" "6" "7" "8" "9" "-" "<" ">" "h" "?"
                   "TAB" "<tab>" "<backtab>" "RET" "<return>" "<escape>"
                   "<up>" "<down>" "<left>" "<right>"
                   "S-<up>" "S-<down>" "S-<left>" "S-<right>"
                   "<prior>" "<next>" "<home>" "<end>" "<delete>"
                   "<f5>" "<f6>" "<f7>" "<f8>" "<f9>" "<f12>"))
      (define-key map (kbd key) 'romacs-browser-send-key))
    (romacs-browser-bind-pointer map))
  "Keys of a browser buffer in Normal: bound keys are commands, C-q sends
the next key as is, and unbound keys go to the page.")

(keymap-popup-annotate romacs-browser-mode-map
  :description "Browser" :exit-key "C-g" :group "Pages" romacs-browser-open "Open URL" romacs-browser-reload "Reload"
  romacs-browser-back "Back" romacs-browser-forward "Forward"
  :group "Links" romacs-browser-follow-hint "Follow link"
  romacs-browser-follow-hint-new-buffer "Open link in new buffer" romacs-browser-copy-url "Copy URL"
  :group "Page controls" romacs-browser-find "Find" romacs-browser-insert "Insert mode"
  romacs-browser-passthrough "Toggle passthrough" romacs-browser-zoom-reset "Reset zoom")

(defvar romacs-browser-insert-map
  (let ((map (make-sparse-keymap)))
    (dolist (binding
             '(("C-g" . romacs-browser-normal)
               ("<escape>" . romacs-browser-normal)
               ("C-q" . romacs-browser-send-next-key)
               ("C-y" . romacs-browser-yank)
               ("M-y" . romacs-browser-yank-from-kill-ring)
               ("M-w" . romacs-browser-kill-ring-save)
               ("C-w" . romacs-browser-kill-region)
               ("C-k" . romacs-browser-kill-line)
               ("<remap> <yank>" . romacs-browser-yank)
               ("<remap> <yank-from-kill-ring>" . romacs-browser-yank-from-kill-ring)
               ("<remap> <kill-ring-save>" . romacs-browser-kill-ring-save)
               ("<remap> <kill-region>" . romacs-browser-kill-region)
               ("<remap> <kill-line>" . romacs-browser-kill-line)))
      (define-key map (kbd (car binding)) (cdr binding)))
    (romacs-browser-bind-pointer map))
  "Keys of a browser buffer in Insert that stay with Romacs, above the
generated bindings that send every other key to the page.")

(defvar romacs-browser-passthrough-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "C-c C-j") 'romacs-browser-passthrough)
    (define-key map (kbd "C-q") 'romacs-browser-send-next-key)
    (romacs-browser-bind-pointer map))
  "Keys of a browser buffer in Passthrough that stay with Romacs, above
the generated bindings that send every other key to the page.")

(defvar romacs-browser--route-maps nil
  "The Insert and Passthrough keymaps, (INSERT . PASSTHROUGH), built on
first use: each state's own map over generated bindings to the page.")

(defun romacs-browser--set-exceptions (symbol value)
  "Set exception list SYMBOL to VALUE, and drop the keymaps built from
the old one (`romacs-browser--route-maps')."
  (set-default symbol value)
  (setq romacs-browser--route-maps nil))

(defcustom romacs-browser-insert-exceptions '("C-x" "M-x" "C-h")
  "Keys that keep their Emacs bindings in Insert, as `kbd' strings.
`romacs-browser-insert-map' binds C-g, ESC and C-q besides.  After
a plain `setq' of it, set `romacs-browser--route-maps' to nil; Customize
and `setopt' do that."
  :type '(repeat string)
  :set #'romacs-browser--set-exceptions
  :group 'romacs-browser)

(defcustom romacs-browser-passthrough-exceptions '("C-c" "C-x" "M-x" "C-g")
  "Keys that keep their Emacs bindings in Passthrough, as `kbd' strings.
After a plain `setq' of it, set `romacs-browser--route-maps' to nil;
Customize and `setopt' do that."
  :type '(repeat string)
  :set #'romacs-browser--set-exceptions
  :group 'romacs-browser)

(defun romacs-browser--passthrough-keymap (exceptions)
  "A keymap sending every page key not in EXCEPTIONS to `romacs-browser-send-key'.
Built on `romacs-term-passthrough-keymap' so terminals and browser pages
share one key-ownership model, plus Control chords on non-letter ASCII
characters (such as `C-/') and `C-S-<letter>' chords (such as `C-S-z')
that a terminal cannot encode."
  (let ((map (romacs-term-passthrough-keymap exceptions 'romacs-browser-send-key))
        (skip (mapcar (lambda (k) (key-description (kbd k))) exceptions)))
    (dolist (code (number-sequence 33 126))
      (unless (or (<= ?A code ?Z) (<= ?a code ?z) (memq code '(?@ ?\[ ?\\ ?\] ?^ ?_)))
        (dolist (mod '(#x4000000 #xc000000))
          (let ((key (vector (logior code mod))))
            (unless (member (key-description key) skip)
              (define-key map key 'romacs-browser-send-key))))))
    (dolist (code (number-sequence 1 26))
      (dolist (mod '(#x2000000 #xa000000))
        (let ((key (vector (logior code mod))))
          (unless (member (key-description key) skip)
            (define-key map key 'romacs-browser-send-key)))))
    map))

(defun romacs-browser--route-maps ()
  "The Insert and Passthrough keymaps, built once from the exception lists
with romacs-term's generator, so the two share one key-ownership model."
  (or romacs-browser--route-maps
      (progn
        (require 'romacs-term)
        (setq romacs-browser--route-maps
              (cons (make-composed-keymap
                     (list romacs-browser-insert-map
                           (romacs-browser--passthrough-keymap romacs-browser-insert-exceptions)))
                    (make-composed-keymap
                     (list romacs-browser-passthrough-map
                           (romacs-browser--passthrough-keymap romacs-browser-passthrough-exceptions))))))))

(defun romacs-browser--state-map (state)
  "The local keymap of key state STATE."
  (pcase state
    ('insert (car (romacs-browser--route-maps)))
    ('passthrough (cdr (romacs-browser--route-maps)))
    (_ romacs-browser-mode-map)))

(defun romacs-browser--use-state-map ()
  "Give a browser buffer its key state's local map."
  (when (derived-mode-p 'romacs-browser-mode)
    (let ((map (romacs-browser--state-map romacs-browser-key-state)))
      (unless (eq (current-local-map) map) (use-local-map map)))))

(defun romacs-browser--set-key-state (state)
  "Put this browser buffer's keys in STATE and update the mode line; the
keymap follows when the next key sequence starts."
  (unless (eq romacs-browser-key-state state)
    (setq romacs-browser-key-state state)
    (force-mode-line-update)))

;;;; The page

(defun romacs-browser--live-p ()
  "Whether this buffer shows a page that is not dead."
  (and romacs-browser-page (not (plist-get (romacs-browser-page-state romacs-browser-page) :dead))))

(defun romacs-browser--page ()
  "This buffer's live page, or a `user-error' saying there is none."
  (or (and (romacs-browser--live-p) romacs-browser-page)
      (user-error "This buffer shows no live page")))

(defun romacs-browser--eval (expression &optional timeout)
  "Evaluate the JavaScript EXPRESSION in this buffer's page, waiting at most
TIMEOUT seconds (10 by default); return its value."
  (plist-get (plist-get (romacs-browser-call (romacs-browser--page) "Runtime.evaluate"
                                             (list :expression expression :returnByValue t) (or timeout 10))
                        :result)
             :value))

(defun romacs-browser--zoom-badge ()
  "Return the mode line's zoom percentage badge when zoomed away from 100%."
  (if (= romacs-browser--zoom-percent 100)
      ""
    (propertize (format " %d%%" romacs-browser--zoom-percent)
                'face 'romacs-browser-zoom-badge)))

(defun romacs-browser--badge ()
  "The mode line's key-state badge, in its state's face, plus zoom, adblock
and the active downloads."
  (concat
   (pcase romacs-browser-key-state
     ('insert (propertize " Insert" 'face 'romacs-browser-insert-state))
     ('passthrough (propertize " Pass" 'face 'romacs-browser-passthrough-state))
     (_ (propertize " Normal" 'face 'romacs-browser-normal-state)))
   (romacs-browser--zoom-badge)
   (romacs-browser-adblock--badge)
   (romacs-browser-downloads-badge)))

(defun romacs-browser--retitle (title)
  "Name this buffer after TITLE using `romacs-browser-buffer-name-format'.
Does nothing when TITLE is nil or empty, or the buffer already has that name."
  (unless (or (null title) (string-empty-p title))
    (let ((name (format romacs-browser-buffer-name-format title)))
      (unless (equal (buffer-name) name)
        (rename-buffer name t)))))

(defun romacs-browser--focus-edge (editable)
  "Follow the page's focus into a text field (EDITABLE) or out of one:
Normal enters Insert on the way in, Insert leaves on the way out."
  (unless (eq editable romacs-browser--editable-focus)
    (setq romacs-browser--editable-focus editable)
    (cond ((and editable (eq romacs-browser-key-state 'normal)) (romacs-browser--set-key-state 'insert))
          ((and (not editable) (eq romacs-browser-key-state 'insert)) (romacs-browser--set-key-state 'normal)))))

(defun romacs-browser--gone-line (type plist)
  "The text a buffer shows for its page's death by event TYPE with PLIST:
what happened (for a failed start, its whole message, the reason
included), and the key that opens the page again."
  (concat (pcase type
            ('crashed "The page crashed.")
            ('start-failed (string-trim (or (plist-get plist :message) "The browser could not start.")))
            (_ "The page is gone: the browser ended."))
          (substitute-command-keys "  \\<romacs-browser-mode-map>\\[romacs-browser-reload] opens it again.")))

(defun romacs-browser--gone (type plist)
  "Show that this buffer's page died by event TYPE (`crashed', `dead' or
`start-failed') with PLIST, with the key that opens it again, and put
the keys in Normal.  A failed start's whole message goes to the echo
area too."
  (romacs-browser-view-gone (romacs-browser--gone-line type plist))
  (when (eq type 'start-failed) (message "%s" (plist-get plist :message)))
  (romacs-browser--set-key-state 'normal)
  (romacs-browser--use-state-map))

(defun romacs-browser--on-event (page type plist)
  "React to this buffer's PAGE's event TYPE with PLIST, unless the buffer
shows another page since: a state's title and focus edge and whether the
page runs headless (`romacs-browser-status'); a finished load's history
entry, and outside Passthrough the
key state the loaded page's focus calls for (Insert in a text field the
page focused, such as an `autofocus' one, else Normal); a death's line
in place of the page; a page a page opened that closed itself leaves
\(`romacs-browser-popup-closed')."
  (when (eq page romacs-browser-page)
    (romacs-browser--on-own-event type plist)))

(defun romacs-browser--on-own-event (type plist)
  "React to the event TYPE with PLIST of the page this buffer shows, as
`romacs-browser--on-event' says."
  (romacs-browser-adblock--on-event romacs-browser-page type plist)
  (romacs-browser-dark--on-event romacs-browser-page type plist)
  (romacs-browser-log--on-event romacs-browser-page type plist)
  (pcase type
    ((or 'crashed 'dead 'start-failed)
     (setq romacs-browser--zoom-percent 100)
     (romacs-browser--gone type plist))
    ('closed (romacs-browser-view-gone (if (plist-get plist :itself)
                                           "The page closed itself."
                                         "The page closed."))
             (setq romacs-browser-page nil)
             (when (and romacs-browser-popup-p (plist-get plist :itself))
               (romacs-browser-popup-closed)))
    ('state (romacs-browser--retitle (plist-get plist :title))
            (romacs-browser--focus-edge (and (plist-get plist :editable-focus) t))
            (romacs-browser-view-headless (plist-get (romacs-browser-status) :headless)))
    ('load-finished (when-let* ((state (ignore-errors (romacs-browser-page-state romacs-browser-page))))
                      (romacs-browser-history-add (plist-get state :url) (plist-get state :title)))
                    (unless (eq romacs-browser-key-state 'passthrough)
                      (romacs-browser--set-key-state (if romacs-browser--editable-focus 'insert 'normal))))))

(defun romacs-browser--kill ()
  "Free this buffer's surface and close its page as the buffer dies."
  (ignore-errors (romacs-browser-view-close)))

;;;; The mode

(define-derived-mode romacs-browser-mode special-mode "Browser"
  "Major mode of a buffer showing one web page, driven from the keyboard.
Keys go to commands in Normal, to the page in Insert and Passthrough;
the mode line names the state.

\\{romacs-browser-mode-map}"
  (setq-local mode-line-process '(:eval (romacs-browser--badge))
              header-line-format (and romacs-browser-show-header-line romacs-browser--header-line-format)
              bookmark-make-record-function #'romacs-browser-bookmark-make-record
              revert-buffer-function (lambda (&rest _) (romacs-browser-reload))
              cursor-type nil
              buffer-read-only t)
  (add-hook 'romacs-browser-page-functions #'romacs-browser--on-event nil t)
  (add-hook 'kill-buffer-hook #'romacs-browser--kill nil t)
  (add-hook 'romacs--sequence-start-functions #'romacs-browser--use-state-map)
  (dolist (hook '(window-size-change-functions window-buffer-change-functions window-selection-change-functions))
    (add-hook hook #'romacs-browser--sync-views)))

(defun romacs-browser-make-buffer (url)
  "A new browser buffer opening URL, its page sized to the selected
window and shown in the buffer (`romacs-browser-view-open')."
  (let ((buffer (generate-new-buffer "*web*")))
    (with-current-buffer buffer
      (romacs-browser-mode)
      (romacs-browser-view-open url))
    buffer))

(defun romacs-browser-open-url (url &optional new-buffer)
  "Open URL: in this browser buffer's page, else (or with NEW-BUFFER) in a
new browser buffer, which is shown.  Returns the buffer."
  (if (and (not new-buffer) (derived-mode-p 'romacs-browser-mode) romacs-browser-page)
      (progn (romacs-browser-navigate (romacs-browser--page) url) (current-buffer))
    (let ((buffer (romacs-browser-make-buffer url)))
      (pop-to-buffer-same-window buffer)
      buffer)))

;;;###autoload
(defun romacs-browser (url)
  "Open URL in a new browser buffer, reading it with completion over
bookmarks and history: a URL, a host, `KEYWORD TERMS' for a search
engine, or text for the default engine."
  (interactive (list (romacs-browser-read-url "Open: ")))
  (romacs-browser-open-url url t))

;;;###autoload
(defun romacs-browser-other-window (url)
  "Open URL in a new browser buffer in another window.
Reads URL with completion over bookmarks and history, switches to the
target window first so the page is sized to it, and returns the buffer."
  (interactive (list (romacs-browser-read-url "Open in other window: ")))
  (let ((buffer (generate-new-buffer "*web*")))
    (switch-to-buffer-other-window buffer)
    (with-current-buffer buffer
      (romacs-browser-mode)
      (romacs-browser-view-open url))
    buffer))

;;;###autoload
(defun romacs-browser-switch-buffer (&optional other-window)
  "Switch to an open browser buffer read as `switch-to-buffer' reads one
\(`romacs-switch-to-mode-buffer').  With prefix argument OTHER-WINDOW,
display it in another window.  With none open, open a URL
\(`romacs-browser')."
  (interactive "P")
  (romacs-switch-to-mode-buffer "Browser buffer" 'romacs-browser-mode
                                :other-window other-window
                                :if-none (lambda () (call-interactively #'romacs-browser))))

(defface romacs-browser-fallback '((t :inherit warning))
  "The echo area's word that a URL went to the secondary browser.")

(defvar browse-url-secondary-browser-function)

(defvar romacs-browser--in-fallback nil
  "Non-nil while `romacs-browser--fallback' is calling the secondary browser.")

(defun romacs-browser--fallback (url args)
  "Hand URL and ARGS to `browse-url-secondary-browser-function', saying
why in the echo area: no CEF runtime is in `romacs-browser-cef-path'."
  (require 'browse-url)
  (let* ((target browse-url-secondary-browser-function)
         (resolved (and (symbolp target) (indirect-function target)))
         (self (indirect-function #'romacs-browser-browse-url)))
    (when (or romacs-browser--in-fallback
              (null target)
              (eq target 'romacs-browser-browse-url)
              (and resolved (eq resolved self)))
      (user-error "No CEF runtime in `romacs-browser-cef-path', and no other browser"))
    (message "%s" (propertize (format "No CEF runtime in `romacs-browser-cef-path': %s opens in `%s'.  \
Install your distribution's cef package for the browser."
                                      url target)
                              'face 'romacs-browser-fallback))
    (let ((romacs-browser--in-fallback t))
      (apply target url args))))

;;;###autoload
(defun romacs-browser-browse-url (url &rest args)
  "Open URL in a new browser buffer; a `browse-url-browser-function'.
With no CEF runtime in `romacs-browser-cef-path', hand URL and ARGS to
`browse-url-secondary-browser-function' instead, saying why in the
echo area."
  (if (romacs-browser-cef-runtime)
      (romacs-browser-open-url url t)
    (romacs-browser--fallback url args)))

;;;###autoload
(defun romacs-browser-search-words ()
  "Search the region's text, or the word at point, with
`romacs-browser-default-search-engine', in a new browser buffer (or the
secondary browser when no CEF runtime is available)."
  (interactive)
  (let ((terms (if (use-region-p)
                   (buffer-substring-no-properties (region-beginning) (region-end))
                 (current-word))))
    (unless terms (user-error "No words at point"))
    (romacs-browser-browse-url
     (or (romacs-browser-search-url romacs-browser-default-search-engine terms)
         (user-error "No search engine `%s' in `romacs-browser-search-engines'"
                     romacs-browser-default-search-engine)))))

;;;; Commands: pages

(defun romacs-browser-open (url)
  "Open URL in this buffer's page, read with completion over bookmarks
and history."
  (interactive (list (romacs-browser-read-url "Open: ")) romacs-browser-mode)
  (romacs-browser-open-url url))

(defun romacs-browser-open-new-buffer (url)
  "Open URL, read with completion over bookmarks and history, in a new
browser buffer."
  (interactive (list (romacs-browser-read-url "Open in new buffer: ")) romacs-browser-mode)
  (romacs-browser-open-url url t))

(defun romacs-browser-back ()
  "Go back in this page's history."
  (interactive nil romacs-browser-mode)
  (romacs-browser--go (romacs-browser--page) 'back))

(defun romacs-browser-forward ()
  "Go forward in this page's history."
  (interactive nil romacs-browser-mode)
  (romacs-browser--go (romacs-browser--page) 'forward))

(defun romacs-browser-reload ()
  "Reload this page; a dead one's URL opens again in a new page here."
  (interactive nil romacs-browser-mode)
  (if (or (romacs-browser--live-p) (null romacs-browser-page))
      (romacs-browser--go (romacs-browser--page) 'reload)
    (romacs-browser--reopen)))

(defun romacs-browser--reopen ()
  "Open this buffer's dead page's URL, as its state last gave it, in a
new page shown here, then close the dead one.  A new page that cannot
start dies in turn, and the same key tries again."
  (let* ((dead romacs-browser-page)
         (url (plist-get (romacs-browser-page-state dead) :url)))
    (when (member url '(nil "")) (user-error "This buffer's page had no URL"))
    (romacs-browser-view-open url)
    (remhash dead romacs-browser--buffers)
    (ignore-errors (romacs-browser-close-page dead))
    (setq romacs-browser--editable-focus nil
          romacs-browser--zoom-percent 100)))

(defun romacs-browser--zoom (params)
  "Apply zoom PARAMS via `Romacs.page.zoom' and update the mode-line badge.
Returns the resulting zoom percentage reported by CEF."
  (let* ((res (romacs-browser-call (romacs-browser--page) "Romacs.page.zoom" params 5))
         (pct (or (plist-get res :percent) 100)))
    (setq romacs-browser--zoom-percent pct)
    (force-mode-line-update)
    (message "%s" (propertize (format "Zoom: %d%%" pct) 'face 'romacs-browser-zoom-badge))
    pct))

(defun romacs-browser-zoom-in ()
  "Zoom this browser page in by `romacs-browser-zoom-step' from CEF's live level."
  (interactive nil romacs-browser-mode)
  (romacs-browser--zoom (list :delta (float romacs-browser-zoom-step))))

(defun romacs-browser-zoom-out ()
  "Zoom this browser page out by `romacs-browser-zoom-step' from CEF's live level."
  (interactive nil romacs-browser-mode)
  (romacs-browser--zoom (list :delta (- (float romacs-browser-zoom-step)))))

(defun romacs-browser-zoom-reset ()
  "Reset this browser page's zoom level to 100%."
  (interactive nil romacs-browser-mode)
  (romacs-browser--zoom (list :level 0.0)))

(defun romacs-browser-copy-url ()
  "Copy this page's URL to the kill ring, and say it."
  (interactive nil romacs-browser-mode)
  (let ((url (plist-get (romacs-browser-page-state (romacs-browser--page)) :url)))
    (kill-new url)
    (message "Copied %s" url)))

(defun romacs-browser--find (text backward)
  "Find TEXT in this page; search backwards when BACKWARD is non-nil.
Empty TEXT repeats `romacs-browser--find-text'."
  (let ((text (if (string-empty-p text) romacs-browser--find-text text)))
    (unless text (user-error "Nothing to find"))
    (setq romacs-browser--find-text text)
    (unless (romacs-browser--eval
             (format "window.find(%s, false, %s, true)"
                     (romacs-browser-json text) (if backward "true" "false")))
      (message "Not found: %s" text))))

(defun romacs-browser-find (text)
  "Find TEXT in this page, after the last match; empty TEXT repeats the
last find."
  (interactive (list (read-string (format-prompt "Find" romacs-browser--find-text)))
               romacs-browser-mode)
  (romacs-browser--find text nil))

(defun romacs-browser-find-backward (text)
  "Find TEXT in this page, before the last match; empty TEXT repeats the
last find."
  (interactive (list (read-string (format-prompt "Find backward" romacs-browser--find-text)))
               romacs-browser-mode)
  (romacs-browser--find text t))

;;;; Commands: keys

(defun romacs-browser-send-key ()
  "Send the key that ran this command to the page: an ESC before it (a
meta key typed as ESC KEY) makes it a meta key.  In Insert, Emacs
editing chords carry their Chromium editing commands."
  (interactive nil romacs-browser-mode)
  (let ((keys (this-command-keys-vector)) (event last-command-event))
    (when (and (> (length keys) 1) (eq (aref keys (- (length keys) 2)) 27))
      (setq event (if (integerp event) (logior event #x8000000) (intern (concat "M-" (symbol-name event))))))
    (romacs-browser--key (romacs-browser--page) event (eq romacs-browser-key-state 'insert))))

(defun romacs-browser-send-next-key ()
  "Read a key and send it to the page as it is, whatever Romacs binds it
to; as in `quoted-insert', C-g is read, not a quit."
  (interactive nil romacs-browser-mode)
  (let ((page (romacs-browser--page)))
    (romacs-browser--key page (let ((inhibit-quit t)) (read-event "Send key: ")))))

(defun romacs-browser--scroll (key)
  "Scroll this page by sending it KEY, a key symbol."
  (romacs-browser--key (romacs-browser--page) key))

(defun romacs-browser-scroll-line-down ()
  "Scroll the page down a line, as its Down key does."
  (interactive nil romacs-browser-mode)
  (romacs-browser--scroll 'down))

(defun romacs-browser-scroll-line-up ()
  "Scroll the page up a line, as its Up key does."
  (interactive nil romacs-browser-mode)
  (romacs-browser--scroll 'up))

(defun romacs-browser-scroll-left ()
  "Scroll the page left, as its Left key does."
  (interactive nil romacs-browser-mode)
  (romacs-browser--scroll 'left))

(defun romacs-browser-scroll-right ()
  "Scroll the page right, as its Right key does."
  (interactive nil romacs-browser-mode)
  (romacs-browser--scroll 'right))

(defun romacs-browser-scroll-page-down ()
  "Scroll the page down a screen, as its PageDown key does."
  (interactive nil romacs-browser-mode)
  (romacs-browser--scroll 'next))

(defun romacs-browser-scroll-page-up ()
  "Scroll the page up a screen, as its PageUp key does."
  (interactive nil romacs-browser-mode)
  (romacs-browser--scroll 'prior))

(defun romacs-browser-scroll-top ()
  "Scroll to the page's top, as its Home key does."
  (interactive nil romacs-browser-mode)
  (romacs-browser--scroll 'home))

(defun romacs-browser-scroll-bottom ()
  "Scroll to the page's end, as its End key does."
  (interactive nil romacs-browser-mode)
  (romacs-browser--scroll 'end))

;;;; Commands: states

(defun romacs-browser-insert ()
  "Enter Insert: keys go to the page.  With no text field focused, focus
the first one in view; with none in view, keys still go to the page."
  (interactive nil romacs-browser-mode)
  (let ((page (romacs-browser--page)))
    (unless (plist-get (romacs-browser-page-state page) :editable-focus)
      (let ((input (car (romacs-browser-elements page 'inputs))))
        (when input (romacs-browser-hint-act page input 'focus))))
    (romacs-browser--set-key-state 'insert)
    (romacs-browser--use-state-map)))

(defun romacs-browser-normal ()
  "Leave Insert or Passthrough for Normal, taking the focus from the
page's text field so its next state does not enter Insert again."
  (interactive nil romacs-browser-mode)
  (romacs-browser--set-key-state 'normal)
  (romacs-browser--use-state-map)
  (condition-case nil
      (let ((inhibit-quit nil))
        (romacs-browser--eval "document.activeElement && document.activeElement.blur(), true" 0.2))
    ((error quit) nil)))

(defun romacs-browser-passthrough ()
  "Toggle Passthrough, where keys go to the page but C-c, C-x, M-x and
C-g, for a web app's own shortcuts."
  (interactive nil romacs-browser-mode)
  (romacs-browser--set-key-state (if (eq romacs-browser-key-state 'passthrough) 'normal 'passthrough))
  (romacs-browser--use-state-map))

;;;; Commands: hints

(defun romacs-browser-hint (group action)
  "Label the page's elements of GROUP, read a label, and do ACTION to its
element.  GROUP is `links', `inputs' or `all'.  ACTION is `follow'
\(click it), `new-buffer' (open its link in a new buffer), `yank' (copy
its link's URL) or `focus' (focus it).  Following or focusing a text
field enters Insert."
  (let* ((page (romacs-browser--page))
         (element (romacs-browser-hint-select page group)))
    (when element
      (pcase action
        ((or 'follow 'focus)
         ;; The page reports the focus too, but only after this command:
         ;; Insert now, so the next key goes to the field.
         (when (eq (romacs-browser-hint-act page element action) 'editable)
           (romacs-browser--set-key-state 'insert)))
        ('new-buffer (if (plist-get element :href) (romacs-browser-open-url (plist-get element :href) t)
                       (romacs-browser-hint-act page element 'follow)))
        ('yank (let ((url (or (plist-get element :href) (plist-get element :name))))
                 (kill-new url) (message "Copied %s" url))))
      element)))

(defun romacs-browser-follow-hint ()
  "Click an element of the page chosen by its hint label."
  (interactive nil romacs-browser-mode)
  (romacs-browser-hint 'all 'follow))

(defun romacs-browser-follow-hint-new-buffer ()
  "Open a link of the page chosen by its hint label in a new buffer."
  (interactive nil romacs-browser-mode)
  (romacs-browser-hint 'links 'new-buffer))

(defun romacs-browser-copy-hint-url ()
  "Copy the URL of a link of the page chosen by its hint label."
  (interactive nil romacs-browser-mode)
  (romacs-browser-hint 'links 'yank))

;;;; Bookmarks

(defun romacs-browser-bookmark-make-record ()
  "This browser buffer's bookmark: its page's URL, named by its title."
  (let ((state (romacs-browser-page-state (romacs-browser--page))))
    `(,(plist-get state :title)
      (location . ,(plist-get state :url))
      (handler . romacs-browser-bookmark-jump))))

;;;###autoload
(defun romacs-browser-bookmark-jump (bookmark)
  "Open BOOKMARK's URL in a new browser buffer."
  (romacs-browser-open-url (bookmark-prop-get bookmark 'location) t))

(put 'romacs-browser-bookmark-jump 'bookmark-handler-type "Browser")

(provide 'romacs-browser-mode)
;;; romacs-browser-mode.el ends here

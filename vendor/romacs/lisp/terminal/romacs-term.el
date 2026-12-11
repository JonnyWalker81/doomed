;;; romacs-term.el --- Native Alacritty terminal for Romacs -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Native Alacritty terminal over Protocol v3.  Keys resolved to
;; `romacs-term-send-key' may take the native passthrough path.
;;
;; - Input mode: the window follows the cursor and keys reach the program
;;   through generated passthrough keymaps, except the keys in
;;   `romacs-term-keymap-exceptions' (or `romacs-term-alternate-exceptions'
;;   on the alternate screen), which keep their Emacs bindings.
;; - Free mode: the window is a plain read-only Emacs buffer that output
;;   does not move, to search, select and copy from.
;;
;; Each terminal owns exactly one user-visible buffer; alternate-screen
;; transitions swap text backing internally without changing buffer identity.

;;; Code:

(require 'romacs-key-hint)

(declare-function romacs--term-create "terminal.rs" (shell directory &optional columns rows))
(declare-function romacs--term-send "terminal.rs" (session bytes))
(declare-function romacs--term-follow "terminal.rs" (session follow &optional window))
(declare-function romacs--term-track "terminal.rs" ())
(declare-function romacs--term-paste "terminal.rs" (session text))
(declare-function romacs--term-close "terminal.rs" (session))
(declare-function romacs--term-running-p "terminal.rs" (session))
(declare-function romacs--term-send-event "terminal.rs" (session event))
(declare-function romacs--term-send-mouse "terminal.rs" (session button col row pressed))
(declare-function romacs--term-state "terminal.rs" (session))
(declare-function romacs--term-configure-passthrough "terminal.rs"
                  (mode-map passthrough-map alternate-map send-command track-hook))
(declare-function romacs-gui-control-key-events "romacs-editing" ())
(declare-function romacs-select-buffer "romacs-buffer-switch" (buffer &optional norecord))
(declare-function current-kill "simple" (n &optional do-not-move))
(declare-function read-from-kill-ring "simple" (prompt))
(declare-function event-modifiers "subr" (event))
(declare-function posn-col-row "subr" (position &optional use-window))

(defface romacs-term-dim '((t :inherit shadow))
  "What a terminal's mode line says around its state and keys.")

(defface romacs-term-running '((t :inherit success))
  "A terminal's mode in its mode line while its window takes input.")

(defface romacs-term-free '((t :inherit font-lock-keyword-face))
  "A terminal's mode in its mode line while its window is free.")

(defface romacs-term-exited '((t :inherit warning))
  "A terminal's state in its mode line once its program has exited.")

(defvar romacs-term-shell nil "Shell override; nil uses $SHELL, or /bin/sh when unset or empty.")
(defvar romacs-term-mode-hook nil "Normal hook run in a terminal buffer once it has its session.")
(defvar romacs-term-exit-hook nil "Normal hook run in a terminal buffer when its program exits.")
(defvar romacs-term-close-hook nil "Normal hook run in a terminal buffer when its native session closes.")
(defvar romacs-term-title-functions nil "Abnormal hook run with (TITLE) when a terminal's window title changes.")
(defvar romacs-term-track-directory t "Non-nil updates `default-directory' when the terminal directory changes.")
(defvar romacs-term-osc52-clipboard t "Non-nil stores OSC 52 clipboard writes in Emacs's kill ring.")
(defvar romacs-term-bell-function nil "Optional function of zero arguments called when a terminal rings the bell.")
(defvar romacs-term-attach-failed-functions nil "Abnormal hook run with (ERROR) when a terminal helper handshake fails.")

(defvar romacs-term--closing nil)
(defvar romacs-term-session nil
  "The terminal session owned by the current buffer, or nil.")
(defvar romacs-term-title nil
  "Latest window title reported by the terminal program, local to the buffer.")
(defvar kill-ring nil)

(defvar romacs-term-keymap-exceptions
  '("C-c" "C-x" "C-u" "C-g" "C-h" "C-l" "M-x" "M-o" "C-y" "M-y" "C-v" "M-v")
  "Keys that keep their Emacs bindings on the normal terminal screen.
Each entry is a `kbd' string.  Run `romacs-term-update-keymaps' after
changing this outside Customize.")

(defvar romacs-term-alternate-exceptions '("C-c" "C-x" "M-x" "C-g")
  "Keys that keep their Emacs bindings on the alternate terminal screen.
Each entry is a `kbd' string.  Run `romacs-term-update-keymaps' after
changing this outside Customize.")

(defun romacs-term--set-exceptions (symbol value)
  "Customize setter for exception lists: set SYMBOL to VALUE and rebuild maps."
  (set-default symbol value)
  (when romacs-term--passthrough-base (romacs-term-update-keymaps)))

(defvar romacs-term--passthrough-base nil
  "Generated passthrough bindings from `romacs-term-keymap-exceptions'.")
(defvar romacs-term--alternate-base nil
  "Generated alternate-screen bindings from `romacs-term-alternate-exceptions'.")

(defvar-keymap romacs-term-mode-map
  :doc "Keys that take precedence over terminal input and survive keymap updates."
  "C-c C-c" #'romacs-term-interrupt "C-c C-k" #'romacs-term-interrupt
  "C-c C-j" #'romacs-term-leave "C-q" #'romacs-term-send-next-key)

(defvar romacs-term-yank-map
  (let ((map (make-sparse-keymap)))
    (define-key map [25] 'romacs-term-yank)
    (define-key map [?\M-y] 'romacs-term-yank-pop)
    map)
  "Keys that paste kills on the normal screen and in free mode.")

(put 'romacs-term-interrupt :advertised-binding [3 3])

(defvar romacs-term-mouse-map
  (let ((map (make-sparse-keymap)))
    (dolist (prefix '("" "S-" "C-" "M-"))
      (dolist (button '("1" "2" "3"))
        (define-key map (vector (intern (concat prefix "down-mouse-" button))) 'romacs-term-mouse-down)
        (define-key map (vector (intern (concat prefix "mouse-" button))) 'romacs-term-mouse-up)
        (define-key map (vector (intern (concat prefix "drag-mouse-" button))) 'romacs-term-mouse-up))
      (define-key map (vector (intern (concat prefix "wheel-up"))) 'romacs-term-mouse-wheel)
      (define-key map (vector (intern (concat prefix "wheel-down"))) 'romacs-term-mouse-wheel))
    map)
  "Pointer bindings active only when a terminal program negotiates mouse mode.")

(defvar romacs-term-passthrough-map (make-sparse-keymap)
  "Keys active on the normal screen, below `romacs-term-mode-map'.")
(defvar romacs-term--passthrough (list 'keymap romacs-term-mode-map romacs-term-yank-map romacs-term-passthrough-map)
  "Local keymap for normal-screen input mode.")
(defvar romacs-term--passthrough-mouse (list 'keymap romacs-term-mouse-map romacs-term--passthrough)
  "Local keymap for normal-screen input mode with mouse reporting active.")
(defvar romacs-term-alternate-map (make-sparse-keymap)
  "Keys active on the alternate screen, below `romacs-term-mode-map'.")
(defvar romacs-term--alternate (list 'keymap romacs-term-mode-map romacs-term-alternate-map)
  "Local keymap for alternate-screen input mode.")
(defvar romacs-term--alternate-mouse (list 'keymap romacs-term-mouse-map romacs-term--alternate)
  "Local keymap for alternate-screen input mode with mouse reporting active.")
(defvar romacs-term-away-map
  (let ((map (make-sparse-keymap)))
    (define-key map [remap self-insert-command] 'romacs-term-send-key)
    (define-key map [13] 'romacs-term-send-key)
    (define-key map [return] 'romacs-term-send-key)
    (define-key map [9] 'romacs-term-send-key)
    (define-key map [127] 'romacs-term-send-key)
    map)
  "Keys in free mode that snap back to the cursor and send to the program.")
(defvar romacs-term--away
  (list 'keymap romacs-term-away-map romacs-term-mode-map romacs-term-yank-map)
  "Local keymap for free mode.")

(defun romacs-term--route-map (route)
  "Return the local keymap for key sequence ROUTE."
  (cond ((eq route 'passthrough) romacs-term--passthrough)
        ((eq route 'passthrough-mouse) romacs-term--passthrough-mouse)
        ((eq route 'alternate) romacs-term--alternate)
        ((eq route 'alternate-mouse) romacs-term--alternate-mouse)
        ((eq route 'away) romacs-term--away)
        (t romacs-term-mode-map)))

(defvar romacs-term--latches nil
  "Active key sequence route latches, innermost first: (BUFFER . ROUTE).")

(defun romacs-term--add-hook (hook function)
  "Add FUNCTION to HOOK's global value, falling back before `add-hook' loads."
  (if (fboundp 'add-hook)
      (add-hook hook function)
    (let ((value (and (boundp hook) (symbol-value hook))))
      (when (or (functionp value) (and (consp value) (eq (car value) 'lambda)))
        (setq value (list value)))
      (unless (memq function value)
        (set-default hook (cons function value))))))

(defun romacs-term-running-p ()
  "Return non-nil when the current buffer owns a running terminal."
  (and romacs-term-session (romacs--term-running-p romacs-term-session)))

(defun romacs-term-any-running-p ()
  "Return non-nil if any live buffer owns a running terminal."
  (let ((buffers (buffer-list)) (running nil))
    (while (and buffers (not running))
      (with-current-buffer (car buffers)
        (when (and (boundp 'romacs-term-session) romacs-term-session
                   (romacs--term-running-p romacs-term-session))
          (setq running t)))
      (setq buffers (cdr buffers)))
    running))

;;;; Keymaps

(defconst romacs-term--function-keys
  '(return tab backtab backspace escape up down left right home end
    prior next insert delete deletechar
    f1 f2 f3 f4 f5 f6 f7 f8 f9 f10 f11 f12)
  "Function keys encoded for a terminal.")

(defconst romacs-term--modifier-prefixes
  '("" "S-" "C-" "M-" "C-S-" "M-S-" "C-M-" "C-M-S-")
  "Modifier combinations bound for each function key.")

(defun romacs-term--descriptions (keys)
  "Convert KEYS (`kbd' strings) to `key-description' strings."
  (mapcar (lambda (key) (key-description (kbd key))) keys))

(defun romacs-term--excepted-p (key skip)
  "Return non-nil when KEY or its `function-key-map' translation is in SKIP."
  (let ((as (lookup-key (if (boundp 'local-function-key-map) local-function-key-map function-key-map) key)))
    (or (member (key-description key) skip)
        (and (arrayp as) (member (key-description as) skip)))))

(defun romacs-term--bind-ascii (map send skip)
  "Bind ASCII characters and their Meta forms to SEND in MAP unless in SKIP."
  (let ((code 0))
    (define-key map [27] (make-keymap))
    (while (< code 128)
      (unless (= code 27)
        (dolist (key (list (vector code) (vector (logior code #x8000000))))
          (unless (member (key-description key) skip)
            (define-key map key send))))
      (setq code (1+ code)))))

(defun romacs-term--bind-function-keys (map send skip)
  "Bind function keys and GUI control chords to SEND in MAP unless in SKIP."
  (dolist (name romacs-term--function-keys)
    (dolist (prefix romacs-term--modifier-prefixes)
      (let ((key (vector (intern (concat prefix (symbol-name name))))))
        (unless (romacs-term--excepted-p key skip)
          (define-key map key send)))))
  (dolist (pair (append (and (fboundp 'romacs-gui-control-key-events) (romacs-gui-control-key-events))
                        (list (cons (logior ?\s #x4000000) 0) (cons (logior ?\s #xc000000) #x8000000)
                              (cons (logior ?? #x4000000) 127) (cons (logior ?? #xc000000) #x800007f))))
    (unless (or (/= 0 (logand (cdr pair) #x1c00000))
                (romacs-term--excepted-p (vector (car pair)) skip)
                (member (key-description (vector (cdr pair))) skip))
      (define-key map (vector (car pair)) send))))

(defun romacs-term-passthrough-keymap (exceptions &optional command)
  "Return a full keymap binding COMMAND (`romacs-term-send-key' when nil)
to every key a terminal encodes except EXCEPTIONS (`kbd' strings).
Terminal buffers and browser pages build their key routes with it."
  (let ((map (make-keymap))
        (send (or command 'romacs-term-send-key))
        (skip (romacs-term--descriptions exceptions)))
    (romacs-term--bind-ascii map send skip)
    (romacs-term--bind-function-keys map send skip)
    (define-key map [remap self-insert-command] send)
    map))

(defun romacs-term-update-keymaps ()
  "Rebuild generated terminal keymaps from the exception lists.
User bindings in `romacs-term-mode-map' and `romacs-term-alternate-map' stay."
  (interactive)
  (setq romacs-term--passthrough-base (romacs-term-passthrough-keymap romacs-term-keymap-exceptions)
        romacs-term--alternate-base (romacs-term-passthrough-keymap romacs-term-alternate-exceptions))
  (set-keymap-parent romacs-term-passthrough-map romacs-term--passthrough-base)
  (set-keymap-parent romacs-term-alternate-map romacs-term--alternate-base))

(defun romacs-term--configure-passthrough ()
  "Register `romacs-term' keymap symbols with the native fast-path router."
  (when (fboundp 'romacs--term-configure-passthrough)
    (romacs--term-configure-passthrough
     'romacs-term-mode-map 'romacs-term--passthrough 'romacs-term--alternate
     'romacs-term-send-key 'romacs-term--track)))

(defun romacs-term--ensure-keymaps ()
  "Build generated keymaps once and install routing, tracking, and focus hooks."
  (unless (and romacs-term--passthrough-base (keymap-parent romacs-term-passthrough-map)) (romacs-term-update-keymaps))
  (romacs-term--configure-passthrough)
  (romacs-term--add-hook 'romacs--sequence-start-functions 'romacs-term--sequence-start)
  (romacs-term--add-hook 'romacs--sequence-end-functions 'romacs-term--sequence-end)
  (romacs-term--add-hook 'post-command-hook 'romacs-term--track)
  (romacs-term--add-hook 'focus-in-hook 'romacs-term--focus-in)
  (romacs-term--add-hook 'focus-out-hook 'romacs-term--focus-out))

;;;; Focus forwarding

(defun romacs-term--send-focus (focused)
  "Forward focus event FOCUSED to visible terminals requesting focus reporting."
  (let ((bytes (if focused "\e[I" "\e[O")))
    (dolist (buffer (buffer-list))
      (when (buffer-live-p buffer)
        (with-current-buffer buffer
          (when (and romacs-term-session (get-buffer-window buffer t))
            (condition-case nil
                (let ((state (romacs--term-state romacs-term-session)))
                  (when (and (plist-get state :running) (plist-get state :focus-events))
                    (romacs--term-send romacs-term-session bytes)))
              (error nil))))))))

(defun romacs-term--focus-in ()
  "Notify visible terminals with focus reporting that the frame gained focus."
  (romacs-term--send-focus t))

(defun romacs-term--focus-out ()
  "Notify visible terminals with focus reporting that the frame lost focus."
  (romacs-term--send-focus nil))

;;;; Routing

(defun romacs-term--route ()
  "Return the current buffer's input route symbol, or nil."
  (when (and romacs-term-session (eq (window-buffer (selected-window)) (current-buffer))
             (eq (current-local-map) romacs-term-mode-map))
    (let* ((state (romacs--term-state romacs-term-session))
           (mouse (/= (logand (or (plist-get state :mouse-mode) 0) 7) 0)))
      (cond ((not (and (plist-get state :running) (not (plist-get state :screen-pending)))) nil)
            ((not (plist-get state :following)) 'away)
            ((plist-get state :alternate) (if mouse 'alternate-mouse 'alternate))
            (t (if mouse 'passthrough-mouse 'passthrough))))))

(defun romacs-term--select (latch on)
  "Apply or release LATCH's route local map only over `romacs-term-mode-map'."
  (let ((buffer (car latch)) (route (cdr latch)))
    (when (and route (buffer-live-p buffer))
      (with-current-buffer buffer
        (let ((from (romacs-term--route-map (and (not on) route)))
              (to (romacs-term--route-map (and on route))))
          (when (eq (current-local-map) from) (use-local-map to)))))))

(defun romacs-term--sequence-start ()
  "Latch the route for the key sequence whose first event was just read."
  (condition-case nil
      (let ((latch (cons (current-buffer) (romacs-term--route))))
        (when romacs-term--latches (romacs-term--select (car romacs-term--latches) nil))
        (setq romacs-term--latches (cons latch romacs-term--latches))
        (romacs-term--select latch t))
    (error nil)))

(defun romacs-term--sequence-end ()
  "Release the current key sequence latch and restore any outer latch."
  (condition-case nil
      (when romacs-term--latches
        (romacs-term--select (car romacs-term--latches) nil)
        (setq romacs-term--latches (cdr romacs-term--latches))
        (when romacs-term--latches (romacs-term--select (car romacs-term--latches) t)))
    (error nil)))

(defvar romacs-term--motion-hinted nil
  "Whether this terminal has shown the free-mode hint once.")
(make-variable-buffer-local 'romacs-term--motion-hinted)

(defvar romacs-term--last-input-mode 'unset
  "Last `romacs-term-input-mode' reflected in the mode-line.")
(make-variable-buffer-local 'romacs-term--last-input-mode)
(defvar romacs-term--exit-notified nil
  "Non-nil once `romacs-term-exit-hook' has fired for this terminal.")
(make-variable-buffer-local 'romacs-term--exit-notified)

(defun romacs-term-check-exit (&optional exited)
  "Run `romacs-term-exit-hook' once if the current terminal has exited.
When EXITED is non-nil, treat the session as exited without re-querying."
  (when (and romacs-term-session (not romacs-term--exit-notified)
             (or exited (not (romacs-term-running-p))))
    (setq romacs-term--exit-notified t)
    (ignore-errors (romacs-term--sync-mode-line))
    (run-hooks 'romacs-term-exit-hook)))

(defun romacs-term--sync-mode-line ()
  "Refresh the mode-line when this terminal's input mode changes."
  (when romacs-term-session
    (let ((mode (romacs-term-input-mode)))
      (unless (eq mode romacs-term--last-input-mode)
        (setq romacs-term--last-input-mode mode)
        (when (fboundp 'force-mode-line-update)
          (force-mode-line-update))))))

(defun romacs-term--track ()
  "Mark terminal windows moved off the cursor as free and show the one-time hint."
  (condition-case nil
      (progn (romacs--term-track) (romacs-term--motion-hint) (romacs-term--sync-mode-line))
    (error nil)))

(defun romacs-term--away-keys ()
  "Return the command-resolved hint describing how to leave free mode."
  (romacs-key-hint "type or \\[romacs-term-leave] to return to input"))

(defun romacs-term--motion-hint ()
  "Show the free-mode return hint once when a command leaves the cursor."
  (when (and romacs-term-session (not romacs-term--motion-hinted)
             (eq (window-buffer (selected-window)) (current-buffer)))
    (let ((state (romacs--term-state romacs-term-session)))
      (when (and (plist-get state :running) (not (plist-get state :alternate))
                 (not (plist-get state :following)) (not (current-message)))
        (setq romacs-term--motion-hinted t)
        (message "Free mode: %s" (romacs-term--away-keys))))))

;;;; Pointer reporting

(defun romacs-term--mouse-mods (event)
  "Return VT mouse modifier bits for pointer EVENT."
  (if (fboundp 'event-modifiers)
      (let ((mods (event-modifiers event)) (bits 0))
        (when (memq 'shift mods) (setq bits (logior bits 4)))
        (when (memq 'meta mods) (setq bits (logior bits 8)))
        (when (memq 'control mods) (setq bits (logior bits 16)))
        bits)
    0))

(defun romacs-term--mouse-button (event)
  "Return VT base button code (0/1/2) for pointer EVENT, or nil."
  (let* ((sym (if (consp event) (car event) event))
         (name (and (symbolp sym) (symbol-name sym))))
    (cond ((not name) nil)
          ((string-match-p "mouse-1\\'" name) 0)
          ((string-match-p "mouse-2\\'" name) 1)
          ((string-match-p "mouse-3\\'" name) 2))))

(defvar romacs-term--mouse-presses nil
  "Active pointer presses keyed by VT base button: (BTN WIN BUF SESS GEN COL ROW).")

(defun romacs-term--mouse-pop-press (button)
  "Remove and return the recorded press entry for VT BUTTON, or nil."
  (let ((found nil) (rest nil))
    (dolist (entry romacs-term--mouse-presses)
      (if (and (not found) (eql (car entry) button))
          (setq found entry)
        (setq rest (cons entry rest))))
    (setq romacs-term--mouse-presses (nreverse rest))
    found))

(defun romacs-term--mouse-col-row (posn window)
  "Return 1-based terminal (COL . ROW) for pixel position POSN in WINDOW."
  (let* ((xy (nth 2 posn))
         (frame (window-frame window))
         (cw (max 1 (frame-char-width frame)))
         (ch (max 1 (frame-char-height frame))))
    (cons (1+ (if (consp xy) (/ (max 0 (car xy)) cw) 0))
          (1+ (if (consp xy) (/ (max 0 (cdr xy)) ch) 0)))))

(defun romacs-term--mouse-press (event button)
  "Send mouse BUTTON press for EVENT and record its session and screen generation."
  (let* ((posn (and (consp event) (car (cdr event))))
         (window (and (consp posn) (car posn))))
    (when (windowp window)
      (when (not (eq window (selected-window))) (select-window window))
      (let ((buffer (window-buffer window)))
        (with-current-buffer buffer
          (when romacs-term-session
            (let* ((state (romacs--term-state romacs-term-session))
                   (mouse (/= (logand (or (plist-get state :mouse-mode) 0) 7) 0)))
              (when mouse
                (let* ((col-row (romacs-term--mouse-col-row posn window))
                       (gen (plist-get state :screen-gen)))
                  (romacs-term--mouse-pop-press button)
                  (setq romacs-term--mouse-presses
                        (cons (list button window buffer romacs-term-session gen
                                    (car col-row) (cdr col-row))
                              romacs-term--mouse-presses))
                  (romacs--term-send-mouse
                   romacs-term-session (+ button (romacs-term--mouse-mods event))
                   (car col-row) (cdr col-row) t))))))))))

(defun romacs-term--mouse-release (event button)
  "Send mouse BUTTON release for EVENT to its press session and generation."
  (let ((press (romacs-term--mouse-pop-press button)))
    (when press
      (let* ((window (nth 1 press))
             (buffer (nth 2 press))
             (session (nth 3 press))
             (gen (nth 4 press))
             (start-posn (and (consp event) (car (cdr event))))
             (tail-posn (and (consp event) (consp (car (cdr (cdr event))))
                             (car (cdr (cdr event)))))
             (posn (or tail-posn start-posn)))
        (when (and (buffer-live-p buffer)
                   (eql (buffer-local-value 'romacs-term-session buffer) session))
          (let* ((state (romacs--term-state session))
                 (mouse (/= (logand (or (plist-get state :mouse-mode) 0) 7) 0)))
            (when (and mouse (eql (plist-get state :screen-gen) gen))
              (let ((col-row (if (and (consp posn) (eq (car posn) window))
                                 (romacs-term--mouse-col-row posn window)
                               (cons (nth 5 press) (nth 6 press)))))
                (romacs--term-send-mouse
                 session (+ button (romacs-term--mouse-mods event))
                 (car col-row) (cdr col-row) nil)))))))))

(defun romacs-term--mouse-wheel-send (event button)
  "Send mouse wheel BUTTON report for pointer EVENT."
  (let* ((posn (and (consp event) (car (cdr event))))
         (window (and (consp posn) (car posn))))
    (when (windowp window)
      (when (not (eq window (selected-window))) (select-window window))
      (with-current-buffer (window-buffer window)
        (when romacs-term-session
          (let ((col-row (romacs-term--mouse-col-row posn window)))
            (romacs--term-send-mouse
             romacs-term-session (+ button (romacs-term--mouse-mods event))
             (car col-row) (cdr col-row) t)))))))

(defun romacs-term-mouse-down (event)
  "Send mouse button press EVENT to a terminal with mouse reporting enabled."
  (interactive "e" romacs-term-mode)
  (let ((button (romacs-term--mouse-button event)))
    (when button (romacs-term--mouse-press event button))))

(defun romacs-term-mouse-up (event)
  "Send mouse button release EVENT to the terminal that received its press."
  (interactive "e" romacs-term-mode)
  (let ((button (romacs-term--mouse-button event)))
    (when button (romacs-term--mouse-release event button))))

(defun romacs-term-mouse-wheel (event)
  "Send mouse wheel EVENT to a terminal with mouse reporting enabled."
  (interactive "e" romacs-term-mode)
  (let* ((sym (if (consp event) (car event) event))
         (name (and (symbolp sym) (symbol-name sym)))
         (button (cond ((and name (string-match-p "wheel-up\\'" name)) 64)
                       ((and name (string-match-p "wheel-down\\'" name)) 65))))
    (when button (romacs-term--mouse-wheel-send event button))))

;;;; Commands

(defun romacs-term--session ()
  "Return the active terminal session shown in the selected window, or error."
  (unless romacs-term-session (signal 'user-error '("Not a terminal buffer")))
  (let ((state (romacs--term-state romacs-term-session)))
    (when (plist-get state :screen-pending)
      (signal 'user-error '("Wait for the active terminal screen")))
    (unless (eq (current-buffer) (window-buffer (selected-window)))
      (signal 'user-error '("Select a window showing this terminal"))))
  romacs-term-session)

(defun romacs-term-input-mode ()
  "Return the selected window's terminal mode: `input', `free', or nil."
  (when (romacs-term-running-p)
    (let ((state (romacs--term-state romacs-term-session)))
      (if (and (not (plist-get state :screen-pending)) (plist-get state :following))
          'input
        'free))))

(defun romacs-term--input-origin ()
  "Return (WINDOW BUFFER SESSION GEN) to verify view stability across prompts."
  (let* ((session (romacs-term--session))
         (state (romacs--term-state session)))
    (list (selected-window) (current-buffer) session (plist-get state :screen-gen))))

(defun romacs-term--snap (&optional origin)
  "Snap the selected window back to the terminal cursor and return its session."
  (let* ((session (romacs-term--session))
         (state (and origin (romacs--term-state session))))
    (when (and origin
               (not (and (eq (nth 0 origin) (selected-window))
                         (eq (nth 1 origin) (current-buffer))
                         (eq (nth 2 origin) session)
                         (eql (nth 3 origin) (plist-get state :screen-gen)))))
      (signal 'user-error '("The terminal view changed while reading input")))
    (romacs--term-follow session t)
    (romacs-term--sync-mode-line)
    session))

(defun romacs-term-leave ()
  "Toggle the selected terminal window between input mode and free mode."
  (interactive nil romacs-term-mode)
  (let* ((session (romacs-term--session))
         (state (romacs--term-state session)))
    (cond ((not (plist-get state :running)) (signal 'user-error '("The terminal has exited")))
          ((not (plist-get state :following)) (romacs-term--snap))
          (t (romacs--term-follow session nil)
             (setq romacs-term--motion-hinted t)
             (romacs-term--sync-mode-line)
             (message "Free mode: %s" (romacs-term--away-keys))))))

(defun romacs-term-send-key ()
  "Send the invoking key to the terminal, snapping the selected window back."
  (interactive nil romacs-term-mode)
  (let* ((keys (this-command-keys-vector))
         (event last-command-event))
    (when (and (> (length keys) 1) (eq (aref keys (- (length keys) 2)) 27))
      (setq event (if (integerp event)
                      (logior event #x8000000)
                    (intern (concat "M-" (symbol-name event))))))
    (romacs--term-send-event (romacs-term--snap) event)))

(defun romacs-term-send-next-key ()
  "Read one key (including C-g) and send it verbatim to the terminal."
  (interactive nil romacs-term-mode)
  (unless (romacs-term-running-p) (signal 'user-error '("The terminal has exited")))
  (let ((origin (romacs-term--input-origin))
        (event (let ((inhibit-quit t)) (read-event "Send key: "))))
    (romacs--term-send-event (romacs-term--snap origin) event)))

(defun romacs-term--paste (text origin)
  "Send TEXT to ORIGIN's view after running `yank-transform-functions'."
  (let ((functions (and (boundp 'yank-transform-functions) yank-transform-functions)))
    (while functions
      (setq text (funcall (car functions) text)
            functions (cdr functions)))
    (romacs--term-paste (romacs-term--snap origin) text)))

(defun romacs-term-yank (&optional arg)
  "Send the most recent kill (or ARGth kill) to the terminal."
  (interactive "P" romacs-term-mode)
  (let ((origin (romacs-term--input-origin)))
    (romacs-term--paste (current-kill (cond ((listp arg) 0) ((eq arg '-) -2) (t (1- arg))))
                        origin)))

(defun romacs-term-yank-pop ()
  "Choose a kill from the kill ring and send it to the terminal."
  (interactive nil romacs-term-mode)
  (let ((origin (romacs-term--input-origin)))
    (romacs-term--paste
     (if (fboundp 'read-from-kill-ring)
         (read-from-kill-ring "Send from kill-ring: ")
       (completing-read "Send from kill-ring: " kill-ring nil t))
     origin)))

(defun romacs-term-interrupt ()
  "Send Ctrl-C (ETX) to the terminal."
  (interactive nil romacs-term-mode)
  (romacs--term-send-event (romacs-term--session) 3))

(defun romacs-term--kill-query ()
  "Confirm before killing a buffer whose terminal process is still running."
  (or (not (romacs-term-running-p)) romacs-term--closing
      (yes-or-no-p (format "Buffer %S has a running process; kill it? "
                           (buffer-name (current-buffer))))))

(defun romacs-term--close ()
  "Close the current buffer's native session and run `romacs-term-close-hook'."
  (when romacs-term-session
    (romacs--term-close romacs-term-session)
    (setq romacs-term-session nil))
  (run-hooks 'romacs-term-close-hook))

(defun romacs-term--hint (&optional mode)
  "Return the command-resolved mode-line key hints for MODE (`input' or `free')."
  (romacs-key-hints (if (eq mode 'free)
                        '((romacs-term-leave . "input"))
                      '((romacs-term-interrupt . "interrupt")
                        (romacs-term-send-next-key . "quote")
                        (romacs-term-leave . "free")))
                    'romacs-term-dim nil "  "))

(defconst romacs-term--state-labels
  (list (cons 'input (propertize ":input" 'face 'romacs-term-running))
        (cons 'free (propertize ":free" 'face 'romacs-term-free))
        (cons nil (propertize ":exited" 'face 'romacs-term-exited)))
  "Propertized `mode-line-process' indicators for terminal states.")

(defvar romacs-term--mode-line-cue-function nil
  "Function of no arguments returning text to follow the mode-line indicator.
Nil for none; a higher layer sets it.")

(defun romacs-term--mode-line-process ()
  "Return the styled `mode-line-process' indicator for the current terminal,
followed by `romacs-term--mode-line-cue-function''s text."
  (concat (cdr (assq (romacs-term-input-mode) romacs-term--state-labels))
          (and romacs-term--mode-line-cue-function (funcall romacs-term--mode-line-cue-function))))

(defun romacs-term--buffer-name (arg)
  "Choose a terminal buffer name for prefix ARG (matching `eshell')."
  (cond ((numberp arg) (format "*romacs-term*<%d>" arg))
        (arg (generate-new-buffer-name "*romacs-term*"))
        (t "*romacs-term*")))

(defun romacs-term--retire (buffer)
  "Kill exited terminal BUFFER to make way for a fresh session."
  (when buffer
    (unless (eq (buffer-local-value 'major-mode buffer) 'romacs-term-mode)
      (signal 'user-error (list (format "Buffer %s is not a terminal" (buffer-name buffer)))))
    (kill-buffer buffer)))

(defun romacs-term--running-buffer (name)
  "Return buffer NAME if it exists and owns a running terminal."
  (let ((buffer (get-buffer name)))
    (when buffer
      (with-current-buffer buffer
        (when (romacs-term-running-p)
          buffer)))))

(defun romacs-term-mode ()
  "Major mode for native Romacs terminal buffers."
  (interactive)
  (unless (featurep 'romacs-term-attention)
    (require 'romacs-term-attention nil t))
  (setq major-mode 'romacs-term-mode
        mode-name "Term"
        buffer-file-name nil
        buffer-read-only t
        truncate-lines t)
  (use-local-map romacs-term-mode-map)
  (run-hooks 'after-change-major-mode-hook))

(put 'romacs-term-mode 'mode-class 'special)
(put 'romacs-term-mode 'derived-mode-parent 'special-mode)

(defvar romacs-term-remote-handler nil
  "Optional function `(SHELL DIRECTORY ARG)' opening a remote terminal.")

(defun romacs-term (&optional shell arg)
  "Switch to *romacs-term* or start SHELL in `default-directory'.
With numeric prefix ARG N, use *romacs-term*<N>; with \\[universal-argument],
create a new terminal buffer.  An exited terminal starts afresh."
  (interactive (list nil current-prefix-arg))
  (romacs-term--ensure-keymaps)
  (let* ((directory (or (and (boundp 'default-directory) default-directory) "/"))
         (remote (and (stringp directory) (fboundp 'file-remote-p) (file-remote-p directory))))
    (if (and remote (functionp romacs-term-remote-handler))
        (funcall romacs-term-remote-handler shell directory arg)
      (let* ((name (romacs-term--buffer-name arg))
             (running (romacs-term--running-buffer name)))
        (if running
            (progn (romacs-select-buffer running) running)
          (romacs-term--retire (get-buffer name))
          (romacs-term--start name shell directory))))))

(defvar romacs-term-open-function nil
  "Optional function `(SHELL DIRECTORY)' that opens a terminal session.")

(defun romacs-term--open (shell directory)
  "Start SHELL in DIRECTORY via `romacs-term-open-function' or directly."
  (if romacs-term-open-function
      (funcall romacs-term-open-function shell directory)
    (romacs--term-create shell directory)))

(defun romacs-term--prepare (directory)
  "Prepare the current buffer as a terminal buffer in DIRECTORY."
  (make-local-variable 'romacs-term-session)
  (make-local-variable 'romacs-term-title)
  (make-local-variable 'default-directory)
  (make-local-variable 'mode-line-process)
  (make-local-variable 'kill-buffer-hook)
  (make-local-variable 'kill-buffer-query-functions)
  (setq default-directory directory
        romacs-term-title nil
        romacs-term--exit-notified nil)
  (romacs-term-mode))

(defun romacs-term--bound ()
  "Finish buffer setup once `romacs-term-session' is bound."
  (romacs-term--ensure-keymaps)
  (setq kill-buffer-hook '(romacs-term--close)
        kill-buffer-query-functions '(romacs-term--kill-query)
        mode-line-process '(:eval (romacs-term--mode-line-process)))
  (romacs-term--sync-mode-line)
  (run-hooks 'romacs-term-mode-hook))

(defun romacs-term-create-buffer (name shell directory cols rows &optional focus)
  "Create terminal buffer NAME running SHELL in DIRECTORY of COLS by ROWS.
Display and select the buffer only when FOCUS is non-nil; return the buffer."
  (let* ((buffer (get-buffer-create name))
         (completed nil))
    (unwind-protect
        (progn
          (with-current-buffer buffer
            (romacs-term--prepare directory)
            (when focus (pop-to-buffer buffer))
            (setq romacs-term-session
                  (romacs--term-create (or shell romacs-term-shell "") directory cols rows))
            (romacs-term--bound))
          (setq completed t)
          buffer)
      (unless completed
        (when (buffer-live-p buffer)
          (with-current-buffer buffer (romacs-term--close))
          (let ((kill-buffer-query-functions nil) (kill-buffer-hook nil))
            (kill-buffer buffer)))))))

(defun romacs-term--start (name shell directory)
  "Create terminal buffer NAME running SHELL in DIRECTORY and display it."
  (let* ((buffer (get-buffer-create name))
         (completed nil))
    (unwind-protect
        (progn
          (with-current-buffer buffer (romacs-term--prepare directory))
          (romacs-select-buffer buffer)
          (with-current-buffer buffer
            (setq romacs-term-session (romacs-term--open (or shell romacs-term-shell "") directory))
            (romacs-term--bound))
          (setq completed t)
          buffer)
      (unless completed
        (when (buffer-live-p buffer)
          (with-current-buffer buffer (romacs-term--close))
          (let ((kill-buffer-query-functions nil) (kill-buffer-hook nil))
            (kill-buffer buffer)))))))

(when (fboundp 'custom-declare-variable)
  (custom-declare-variable
   'romacs-term-keymap-exceptions (list 'quote romacs-term-keymap-exceptions)
   (get 'romacs-term-keymap-exceptions 'variable-documentation)
   :type '(repeat string) :set 'romacs-term--set-exceptions :group 'terminals)
  (custom-declare-variable
   'romacs-term-alternate-exceptions (list 'quote romacs-term-alternate-exceptions)
   (get 'romacs-term-alternate-exceptions 'variable-documentation)
   :type '(repeat string) :set 'romacs-term--set-exceptions :group 'terminals)
  (custom-declare-variable
   'romacs-term-track-directory t
   (get 'romacs-term-track-directory 'variable-documentation)
   :type 'boolean :group 'terminals)
  (custom-declare-variable
   'romacs-term-osc52-clipboard t
   (get 'romacs-term-osc52-clipboard 'variable-documentation)
   :type 'boolean :group 'terminals))

(provide 'romacs-term)
;;; romacs-term.el ends here

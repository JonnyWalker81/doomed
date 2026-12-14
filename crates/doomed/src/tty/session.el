;;; session.el --- doomed's interactive terminal session -*- lexical-binding: t -*-

;; Taken once the batch loadup chain has run (main.rs `boot'): what GNU's
;; C does for an `emacs -nw' session on its initial terminal frame before
;; it calls `top-level' (init_display, init_tty), modelled on
;; lisp/session/romacs-gui-loadup.el without a window system.  The host
;; (tty/mod.rs) formats the display record's size and colours into this
;; text: %COLS%, %ROWS%, %CELLS%, %PLANES%.  The host then calls startup.el's
;; `normal-top-level', which reads early-init and init, runs the startup
;; hooks and visits the command line's files, as GNU's does.

(progn
  ;; GNU's C sets `noninteractive' from the command line: only batch keeps it.
  (setq noninteractive nil)
  ;; The frame is the initial terminal's (frame.el `terminal-frame'), and
  ;; no window system is initialized: `window-system' stays nil.
  (setq terminal-frame (selected-frame))
  ;; Romacs's display record (lisp/ui/romacs-frame.el), which frame.el's
  ;; and faces.el's display queries read: a text terminal's.
  (setq romacs-display
        `(:graphic nil :mouse t :selections nil :symbol-keys nil
          :screens 1 :pixel-width %COLS% :pixel-height %ROWS%
          :mm-width nil :mm-height nil
          :backing-store nil :save-under nil
          :planes %PLANES% :color-cells %CELLS%
          :visual-class ,(if (> %CELLS% 256) 'true-color 'static-color)
          :color ,(> %CELLS% 2) :grayscale nil
          :display-type ,(if (> %CELLS% 2) 'color 'mono) :background-mode dark))
  ;; emacs.c main logs an empty message, so every session has *Messages*
  ;; (startup.el normal-top-level puts it in `messages-buffer-mode').
  (let ((dir default-directory))
    (with-current-buffer (get-buffer-create messages-buffer-name)
      (messages-buffer-mode)
      (setq default-directory (or dir (expand-file-name "~/")))))
  ;; loadup.el preloads the terminal colour names xterm.el and its kin
  ;; define (`tty-color-define'); romacs's chain does not.
  (load "term/tty-colors" nil t)
  ;; The host decodes the terminal's mouse reports (input.rs), which GNU
  ;; leaves to xt-mouse.el's `xterm-mouse-mode': term/xterm.el's init, which
  ;; turns that mode on unless it was called, must leave them to the host.
  (defvar xterm-mouse-mode-called t)
  ;; frame.c make-terminal-frame, which `tty-create-frame-with-faces' calls
  ;; for every `make-frame' on a terminal: GNU 31 draws a child frame
  ;; (`parent-frame') over its parent, as corfu's popup needs; the VM's
  ;; frames do the same. One terminal shows one top-level frame here.
  (defun make-terminal-frame (parameters)
    (if (frame-live-p (alist-get 'parent-frame parameters))
        (romacs--create-frame parameters)
      (error "doomed shows one top-level frame on a terminal")))
  ;; frame.c syms_of_frame: GNU 31 says so, and corfu shows its popup in a
  ;; child frame only then (`corfu--popup-support-p').
  (provide 'tty-child-frames)
  ;; Rex carries OSC 52 writes to the host's clipboard, but its device
  ;; attributes do not say so (its primary DA leaves out 52, its secondary
  ;; reports version 0), so term/xterm.el keeps kills off the clipboard.
  ;; Turn that on for a terminal that names itself Rex, unless the user
  ;; chose the capabilities (`xterm-extra-capabilities').
  (defun doomed--rex-clipboard-h ()
    (when (and (eq (terminal-parameter nil 'terminal-initted) 'terminal-init-xterm)
               (eq (bound-and-true-p xterm-extra-capabilities) 'check)
               (equal (getenv "TERM_PROGRAM" (selected-frame)) "rex"))
      (set-terminal-parameter nil 'xterm--set-selection t)))
  (add-hook 'tty-setup-hook #'doomed--rex-clipboard-h)
  ;; term.c init_tty: a terminal's speed, which isearch and others consult.
  (setq baud-rate 38400)
  ;; startup.el command-line: the delayed settings take their standard
  ;; values in this session's context, now that it has a display.
  (let ((user-emacs-directory-warning nil))
    (mapc #'romacs--reevaluate-delayed-setting romacs-loadup-delayed-init-variables))
  (setq custom-delayed-init-variables t)
  ;; faces.el tty-create-frame-with-faces: the frame's faces for this
  ;; display, whose specs the chain computed on the headless one.
  (with-demoted-errors "Terminal faces: %S"
    (frame-set-background-mode (selected-frame) t)
    (face-set-after-frame-default (selected-frame)))
  (setq inhibit-startup-screen t))

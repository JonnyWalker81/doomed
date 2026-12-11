;;; echo.el --- the echo area in the terminal's mini-window -*- lexical-binding: t -*-

;; GNU's `message' shows its text in the mini-window at once (xdisp.c
;; message3_nolog), and read_char clears it as the next key is read
;; (`romacs--clear-echo').  Romacs's VM leaves the showing to its host: each
;; wait for a key calls `romacs--echo-sync' before it redisplays
;; (romacs-vm host_input.rs).  This is upstream romacs-vm-gui's echo.rs
;; Lisp without its toasts and per-command deferral: the terminal shows
;; the message in the mini-window's buffer, as GNU's terminal does.

(progn
  (defvar romacs--echo-shown nil
    "The message the mini-window shows, as `current-message' returned it.")
  (defun romacs--echo-display (text)
    "Show TEXT, or nothing, in the mini-window's buffer, leaving the
current buffer and its point as they were."
    (let ((old-buffer (current-buffer)) (old-point (point)) (inhibit-read-only t))
      (unwind-protect
          (progn (set-buffer (window-buffer (minibuffer-window)))
                 (unless (equal-including-properties (or text "") (buffer-string))
                   (erase-buffer) (and text (insert text))))
        (set-buffer old-buffer) (goto-char old-point)))
    (setq romacs--echo-shown (current-message)))
  (defun romacs--echo-printable (message)
    "MESSAGE with each raw byte as GNU's \\ooo escape."
    (let ((text (string-to-multibyte message)))
      (if (catch 'raw (mapc (lambda (c) (if (> c #x10ffff) (throw 'raw t))) text) nil)
          (string-to-multibyte
           (mapconcat (lambda (c) (if (> c #x10ffff) (format "\\%o" (logand c 255)) (string c)))
                      (substring-no-properties text) ""))
        text)))
  (defun romacs--echo-sync ()
    "Show the current message in the mini-window unless it shows it, or
a minibuffer is active there.  Non-nil when it changed what shows."
    (unless (romacs--echo-current-p)
      (let ((message (current-message)))
        (unless (or (eq message romacs--echo-shown) (> (minibuffer-depth) 0))
          (romacs--echo-display (and message (romacs--echo-printable message)))
          t)))))

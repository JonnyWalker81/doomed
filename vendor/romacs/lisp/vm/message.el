(progn
;;; message.el --- VM2: the *Messages* log of `message'  -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Evaluated once per VM with its prelude (prims/mod.rs `PRELUDES'), or by
;; prims/message.rs, in a VM without one, the first time `message'
;; logs.  GNU's xdisp.c message_dolog and message_log_check_duplicate:
;; append the text to `messages-buffer-name', combining a repeated line
;; as " [N times]" and trimming to `message-log-max' lines, without undo,
;; read-only checks or modification hooks.  Printing to the echo area logs
;; part lines, which the next message ends (message_log_maybe_newline).

;;; Code:

(defvar romacs--message-log-need-newline nil
  "Non-nil while the log's last line is a part line that printing to the
echo area wrote (xdisp.c message_log_need_newline).")

(defun romacs--message-log-end-line ()
  "End the part line printing left in the log, if any
\(message_log_maybe_newline)."
  (if (and romacs--message-log-need-newline message-log-max)
      (romacs--message-dolog-1 "" nil)))

(defun romacs--message-dolog (text &optional part)
  "Log TEXT, a message, as message_dolog does.
With PART nil, TEXT is a whole line, which ends a part line before it.
With PART non-nil it is a part line that printing to the echo area wrote
\(print.c strout): `extend' continues the part line before it, anything
else first ends that line."
  (if (not (eq part 'extend))
      (romacs--message-log-end-line))
  (romacs--message-dolog-1 text part))

(defun romacs--message-dolog-1 (text part)
  "Append TEXT to the buffer named `messages-buffer-name', and with PART nil
a newline.
A new buffer starts in `messages-buffer-mode' when that is defined.  Point
at the end of the buffer follows the new text; elsewhere it stays put, as
does a narrowing.  A whole line that repeats the previous one replaces it,
as \" [N times]\" when N > 1; past an integer `message-log-max', the
oldest lines are deleted."
  (if (not (stringp messages-buffer-name))
      (setq messages-buffer-name "*Messages*"))
  (let ((deactivate deactivate-mark))
    (save-current-buffer
      (let ((buffer (get-buffer messages-buffer-name)))
        (if buffer
            (set-buffer buffer)
          (set-buffer (get-buffer-create messages-buffer-name))
          (if (fboundp 'messages-buffer-mode) (messages-buffer-mode))))
      (setq buffer-undo-list t)
      (romacs--message-log-append text part message-log-max))
    (setq deactivate-mark deactivate)
    (setq romacs--message-log-need-newline (and part t))
    nil))

)
;;; message.el ends here

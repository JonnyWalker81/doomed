(progn
;;; window-change.el --- VM2: window change functions  -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; GNU window.c's run_window_change_functions, which redisplay_internal
;; runs before each redisplay: what changed since the last run in each
;; frame's windows (buffers, sizes, the selected window and frame) runs
;; `window-buffer-change-functions', `window-size-change-functions',
;; `window-selection-change-functions' and `window-state-change-functions',
;; buffer-locally with the window and then by default with the frame, then
;; `window-configuration-change-hook' and `window-state-change-hook'; then
;; the state is recorded for the next run, and for `window-old-buffer' and
;; its siblings.  The diff and the record are native
;; (`romacs--window-change-plan', `romacs--window-change-record'); this
;; file runs the calls a change made due.  GNU records the state in each
;; window and flags a frame
;; whose windows changed; here the record is a list per frame and a
;; frame's change is its windows differing from that record.  The host
;; calls `romacs--run-window-change-functions' before it redisplays
;; (host_input.rs), with redisplay inhibited, as GNU binds it.

;;; Code:

(defvar romacs--window-change-record nil
  "Per live frame, (FRAME OLD-SELECTED-WINDOW WINDOW-STATES), as GNU's
window_change_record left them; each window state (WINDOW BUFFER
PIXEL-WIDTH PIXEL-HEIGHT BODY-PIXEL-WIDTH BODY-PIXEL-HEIGHT).")

(defvar romacs--old-selected-window nil "window.c old_selected_window.")
(defvar romacs--old-selected-frame nil "window.c old_selected_frame.")

(defun romacs--window-change-call (function argument)
  "safe_calln: FUNCTION with ARGUMENT, an error reported, not raised."
  (condition-case err
      (funcall function argument)
    (error (message "Error in %S (%S): %S" function argument err))))

(defun romacs--window-change-locally (symbol buffer window)
  "run_window_change_functions_locally: BUFFER's own SYMBOL functions
with WINDOW, BUFFER current."
  (when (and (buffer-live-p buffer) (local-variable-p symbol buffer))
    (with-current-buffer buffer
      (dolist (function (buffer-local-value symbol buffer))
        (unless (eq function t) (romacs--window-change-call function window))))))

(defun romacs--window-change-globally (symbol frame)
  "run_window_change_functions_globally: SYMBOL's default functions with FRAME."
  (dolist (function (default-value symbol))
    (unless (eq function t) (romacs--window-change-call function frame))))

(defun romacs--run-window-configuration-change-hook (frame)
  "window.c run_window_configuration_change_hook: each of FRAME's windows'
buffer-local functions with the window selected, then the default ones."
  (let ((global (default-value 'window-configuration-change-hook)))
    (save-current-buffer
      (set-buffer (window-buffer (selected-window)))
      (let ((old-frame (selected-frame)))
        (unwind-protect
            (progn
              (unless (eq old-frame frame) (select-frame frame t))
              (dolist (window (window-list frame 'never))
                (let ((buffer (window-buffer window)))
                  (when (local-variable-p 'window-configuration-change-hook buffer)
                    (let ((old (selected-window)))
                      (unwind-protect
                          (progn
                            (select-window window t)
                            (dolist (function (buffer-local-value 'window-configuration-change-hook buffer))
                              (unless (eq function t) (romacs--window-change-call-0 function))))
                        (when (window-live-p old) (select-window old t)))))))
              (dolist (function global)
                (unless (eq function t) (romacs--window-change-call-0 function))))
          (when (and (frame-live-p old-frame) (not (eq old-frame (selected-frame))))
            (select-frame old-frame t)))))))

(defun romacs--window-change-call-0 (function)
  (condition-case err
      (funcall function)
    (error (message "Error in %S: %S" function err))))

(defun run-window-configuration-change-hook (&optional frame)
  "Run `window-configuration-change-hook' for FRAME.
If FRAME is omitted or nil, it defaults to the selected frame."
  (romacs--run-window-configuration-change-hook (or frame (selected-frame)))
  nil)

(defun romacs--run-window-change-functions ()
  "window.c run_window_change_functions, then window_change_record."
  (unwind-protect
      (let ((plan (romacs--window-change-plan)))
        (when plan (romacs--window-change-run plan)))
    (romacs--window-change-record)))

(defun romacs--window-change-run (plan)
  "Make PLAN's calls, those `romacs--window-change-plan' found due, in
order: a window's (local SYMBOL BUFFER WINDOW CHECK-LIVE) runs BUFFER's
own SYMBOL functions with WINDOW, while it lives when CHECK-LIVE; a
frame's (frame FRAME BUFFER SIZE SELECTION DELETED) its default ones
for what changed.  Then `window-state-change-hook', when a frame's state
changed."
  (let ((inhibit-redisplay t)
        (state-change-hook nil))
    (dolist (call plan)
      (if (eq (car call) 'local)
          (let ((window (nth 3 call)))
            (when (or (null (nth 4 call)) (window-live-p window))
              (save-current-buffer
                (romacs--window-change-locally (nth 1 call) (nth 2 call) window))))
        (when (and (frame-live-p (nth 1 call))
                   (apply #'romacs--window-change-frame (cdr call)))
          (setq state-change-hook t))))
    (when (and state-change-hook (default-value 'window-state-change-hook))
      (condition-case err (run-hooks 'window-state-change-hook)
        (error (message "Error in window-state-change-hook: %S" err))))))

(defun romacs--window-change-frame (frame buffer-change size-change selection-change deleted)
  "FRAME's default window change functions for what changed in its
windows (BUFFER-CHANGE, SIZE-CHANGE, SELECTION-CHANGE, DELETED windows),
then its `window-configuration-change-hook' when a window changed size
or went; non-nil when `window-state-change-hook' is due."
  (let ((state (or selection-change buffer-change deleted size-change)))
    (when (or buffer-change deleted)
      (romacs--window-change-globally 'window-buffer-change-functions frame))
    (when size-change
      (romacs--window-change-globally 'window-size-change-functions frame))
    (when selection-change
      (romacs--window-change-globally 'window-selection-change-functions frame))
    (when state
      (romacs--window-change-globally 'window-state-change-functions frame))
    (when (or size-change deleted)
      (romacs--run-window-configuration-change-hook frame))
    state))

(defun romacs--window-change-old (window index)
  (let* ((window (or window (selected-window)))
         (state (assq window (nth 2 (assq (window-frame window) romacs--window-change-record)))))
    (and state (nth index state))))

(defun romacs--window-old-buffers (frame)
  "The buffers FRAME's windows showed as the last change was recorded, its
windows deleted since among them."
  (mapcar #'cadr (nth 2 (assq frame romacs--window-change-record))))

(defun window-old-buffer (&optional window)
  "Return the old buffer displayed by WINDOW.
WINDOW must be a live window and defaults to the selected one."
  (romacs--window-change-old window 1))

(defun window-old-pixel-width (&optional window)
  "Return old total pixel width of WINDOW."
  (or (romacs--window-change-old window 2) 0))

(defun window-old-pixel-height (&optional window)
  "Return old total pixel height of WINDOW."
  (or (romacs--window-change-old window 3) 0))

(defun window-old-body-pixel-width (&optional window)
  "Return old width of WINDOW's text area in pixels."
  (or (romacs--window-change-old window 4) 0))

(defun window-old-body-pixel-height (&optional window)
  "Return old height of WINDOW's text area in pixels."
  (or (romacs--window-change-old window 5) 0))

(defun old-selected-window ()
  "Return the old selected window."
  romacs--old-selected-window)

(defun old-selected-frame ()
  "Return the old selected FRAME."
  romacs--old-selected-frame)

(defun frame-old-selected-window (&optional frame)
  "Return old selected window of FRAME."
  (nth 1 (assq (or frame (selected-frame)) romacs--window-change-record)))
)

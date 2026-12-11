;;; romacs-input-read.el --- Synchronous single-line floating prompt  -*- lexical-binding: t; -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Synchronous single-line floating glass prompt (`romacs-input-read-string')
;; built on `romacs-input.el' and `romacs-layer.el'.  Supports live
;; input-method activation and badge updates, live key hints, history,
;; GNU-compatible `:default' semantics, and transparent fallback to
;; `read-string' in batch or when glass is disabled.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'romacs-layer)
(require 'romacs-popup)
(require 'romacs-input-core)
(require 'romacs-pane-header)

(cl-defstruct (romacs-input--read (:constructor romacs-input--read-create))
  "Active state for one synchronous `romacs-input-read-string' invocation."
  owner window root buffer frame depth title placeholder rim hints
  history hist-list hist-idx saved-draft default min-columns max-columns max-lines
  overlay submitted result cancelled cancel-timer cancel-map)

(defvar-local romacs-input--read-state nil
  "Active `romacs-input--read' struct in a single-line prompt buffer.")

(defvar romacs-input--active-reads nil
  "Stack of active `romacs-input--read' structs, innermost first.")

(defun romacs-input--default-value (default)
  "Normalize DEFAULT (nil, string, or list) to GNU `read-string' semantics."
  (cond ((consp default) (or (car default) ""))
        ((stringp default) default)
        (t "")))

(defun romacs-input--history-symbol (history)
  "Extract the history list symbol from HISTORY argument, or nil."
  (cond ((null history) 'minibuffer-history)
        ((eq history t) nil)
        ((symbolp history) history)
        ((and (consp history) (symbolp (car history))) (car history))
        (t nil)))

(defun romacs-input--history-entries (history)
  "Copy of existing string entries from HISTORY, newest first."
  (let ((sym (romacs-input--history-symbol history)))
    (when (and sym (boundp sym) (listp (symbol-value sym)))
      (cl-remove-if-not #'stringp (symbol-value sym)))))

(defun romacs-input--history-record (history value)
  "Push non-empty VALUE onto HISTORY unless `history-add-new-input' is nil."
  (let ((sym (romacs-input--history-symbol history)))
    (when (and sym history-add-new-input (not (string-empty-p value)))
      (let ((cur (and (boundp sym) (symbol-value sym))))
        (unless (equal value (car-safe cur))
          (set sym (cons value cur)))))))

(defun romacs-input--im-badge (&optional override)
  "Active input-method badge for the current buffer, or nil.
When OVERRIDE is `off', return nil (for `input-method-deactivate-hook')."
  (unless (eq override 'off)
    (when-let* ((im (or (and (stringp override) override) current-input-method))
                (label (if (and (stringp current-input-method-title)
                                (not (string-empty-p current-input-method-title))
                                (not (stringp override)))
                           current-input-method-title
                         im)))
      (propertize label 'face 'romacs-input-badge))))

(defun romacs-input--read-header (state width &optional im-override)
  "Build 1-line header for single-line read STATE at WIDTH columns."
  (let* ((title (propertize (romacs-input--read-title state) 'face 'romacs-input-header))
         (badge (romacs-input--im-badge im-override))
         (left (if badge
                   (concat title (propertize " · " 'face 'romacs-input-hint) badge)
                 title))
         (cmds (or (romacs-input--read-hints state)
                   '((romacs-input-submit . "submit") (romacs-input-cancel . "cancel"))))
         (right (romacs-input-format-hints cmds (max 0 (- width (string-width left) 4)))))
    (romacs-input-format-header left right width)))

(defun romacs-input--read-refresh-header (state &optional im-override)
  "Update STATE's header line (with optional IM-OVERRIDE)."
  (when (buffer-live-p (romacs-input--read-buffer state))
    (with-current-buffer (romacs-input--read-buffer state)
      (let* ((frame (romacs-input--read-frame state))
             (cols (or (and (frame-live-p frame) (frame-text-cols frame))
                       (romacs-input--read-min-columns state) 48)))
        (setq-local header-line-format
                    (when header-line-format
                      (romacs-input--read-header state cols im-override)))))))

(defun romacs-input--read-fit (state &optional force)
  "Position and size STATE's single-line prompt over its anchor window."
  (let* ((win (romacs-input--read-window state))
         (buf (romacs-input--read-buffer state))
         (root (romacs-input--read-root state)))
    (when (and (buffer-live-p buf) (window-live-p win) (frame-live-p root))
      (let* ((edges (window-edges win t nil t))
             (cw (max 1 (frame-char-width root)))
             (ch (max 1 (frame-char-height root)))
             (border (if romacs-layer-glass romacs-input--padding 1))
             (geom (romacs-input-geometry
                    (- (nth 2 edges) (nth 0 edges)) (- (nth 3 edges) (nth 1 edges))
                    cw ch border buf 1 (romacs-input--read-max-lines state)
                    :min-columns (romacs-input--read-min-columns state)
                    :max-columns (romacs-input--read-max-columns state)
                    :header-lines 1))
             (cols (plist-get geom :columns))
             (lines (plist-get geom :lines))
             (hdr (plist-get geom :header))
             (params (romacs-input--frame-parameters (romacs-input--read-rim state)))
             (pos (if (plist-get geom :too-small)
                      `(window-bottom-center ,win 0 0 0)
                    `(window-bottom-center ,win 16 22 12)))
             (frame (romacs-layer-show buf :position pos :root root
                                       :columns cols :lines lines
                                       :max-lines (max 1 lines) :parameters params)))
        (when frame
          (setf (romacs-input--read-frame state) frame)
          (set-window-margins (frame-root-window frame) 1 1)
          (with-current-buffer buf
            (setq-local header-line-format
                        (when (> hdr 0) (romacs-input--read-header state cols))))
          (when (or force (plist-get geom :fits))
            (romacs-input--show-top (frame-root-window frame)))
          frame)))))

(defun romacs-input--read-pop-cancel-map (state)
  "Remove STATE's one-entry cancel map from `overriding-terminal-local-map'."
  (when-let* ((map (romacs-input--read-cancel-map state)))
    (setf (romacs-input--read-cancel-map state) nil)
    (internal-pop-keymap map 'overriding-terminal-local-map)))

(defun romacs-input--handle-cancel (event)
  "Handle queued internal cancellation EVENT for a single-line floating read."
  (interactive "e")
  (let ((state (and (consp event) (nth 1 event))))
    (when (romacs-input--read-p state)
      (romacs-input--read-pop-cancel-map state)
      (when (and (romacs-input--read-cancelled state)
                 (memq state romacs-input--active-reads)
                 (= (recursion-depth) (1+ (romacs-input--read-depth state))))
        (abort-recursive-edit)))))
(put 'romacs-input--handle-cancel 'completion-predicate #'ignore)

(defun romacs-input--read-enqueue-cancel (state)
  "Push terminal cancel binding and enqueue cancel event when at STATE's depth."
  (setf (romacs-input--read-cancel-timer state) nil)
  (when (and (romacs-input--read-cancelled state)
             (memq state romacs-input--active-reads)
             (= (recursion-depth) (1+ (romacs-input--read-depth state))))
    (unless (romacs-input--read-cancel-map state)
      (let ((map (make-sparse-keymap))
            (romacs-popup-hints-inhibit t))
        (define-key map [romacs-input-cancel] #'romacs-input--handle-cancel)
        (setf (romacs-input--read-cancel-map state) map)
        (internal-push-keymap map 'overriding-terminal-local-map)))
    (setq unread-command-events
          (append unread-command-events (list (list 'romacs-input-cancel state))))))

(defun romacs-input--read-schedule-cancel (state)
  "Mark STATE cancelled and schedule a zero-delay cancel event enqueue."
  (setf (romacs-input--read-cancelled state) t)
  (unless (timerp (romacs-input--read-cancel-timer state))
    (setf (romacs-input--read-cancel-timer state)
          (run-at-time 0 nil #'romacs-input--read-enqueue-cancel state))))

(defun romacs-input--read-check-anchor (&optional _frame)
  "Verify anchors of active single-line reads; refit or schedule cancellation."
  (dolist (state (copy-sequence romacs-input--active-reads))
    (let ((owner (romacs-input--read-owner state))
          (win (romacs-input--read-window state)))
      (cond
       ((or (not (buffer-live-p owner))
            (not (buffer-live-p (romacs-input--read-buffer state)))
            (not (window-live-p win))
            (not (eq (window-buffer win) owner)))
        (romacs-input--read-schedule-cancel state))
       ((not (romacs-input--read-cancelled state))
        (romacs-input--read-fit state))))))

(defun romacs-input--read-rearm-cancelled ()
  "Re-arm cancellation delivery after a nested minibuffer or command finishes."
  (dolist (state (copy-sequence romacs-input--active-reads))
    (when (romacs-input--read-cancelled state)
      (romacs-input--read-schedule-cancel state))))

(defun romacs-input--read-owner-killed ()
  "Schedule cancellation for any single-line read anchored to the dying buffer."
  (let ((dying (current-buffer)))
    (dolist (state (copy-sequence romacs-input--active-reads))
      (when (eq (romacs-input--read-owner state) dying)
        (romacs-input--read-schedule-cancel state)))))

(defun romacs-input--read-buffer-killed ()
  "Schedule cancellation when a single-line prompt buffer itself is killed."
  (when-let* ((state romacs-input--read-state)
              ((memq state romacs-input--active-reads))
              ((not (romacs-input--read-submitted state))))
    (romacs-input--read-schedule-cancel state)))

(defun romacs-input--read-on-change (_beg _end _len)
  "Sync placeholder and refit the active single-line floating input."
  (when-let* ((state romacs-input--read-state))
    (romacs-input-sync-placeholder
     (current-buffer) (romacs-input--read-overlay state)
     (romacs-input--read-placeholder state))
    (when (and (not (romacs-input--read-cancelled state))
               (romacs-input--read-frame state))
      (romacs-input--read-fit state))))

(defun romacs-input--read-im-activated ()
  "Refresh input-method badge after an input method activates."
  (when-let* ((state romacs-input--read-state))
    (romacs-input--read-refresh-header state)))

(defun romacs-input--read-im-deactivated ()
  "Clear input-method badge when an input method deactivates."
  (when-let* ((state romacs-input--read-state))
    (romacs-input--read-refresh-header state 'off)))

(defun romacs-input-submit ()
  "Submit the current single-line floating input."
  (interactive nil romacs-input-mode)
  (let ((state romacs-input--read-state))
    (unless (and state (memq state romacs-input--active-reads))
      (user-error "No active floating input"))
    (unless (= (recursion-depth) (1+ (romacs-input--read-depth state)))
      (user-error "Floating input is not active at this recursion level"))
    (when (romacs-input--read-cancelled state)
      (abort-recursive-edit))
    (let* ((raw (save-restriction (widen) (buffer-substring-no-properties (point-min) (point-max))))
           (val (if (string-empty-p raw)
                    (romacs-input--default-value (romacs-input--read-default state))
                  raw)))
      (romacs-input--history-record (romacs-input--read-history state) raw)
      (setf (romacs-input--read-submitted state) t
            (romacs-input--read-result state) val)
      (exit-recursive-edit))))

(defun romacs-input-cancel ()
  "Cancel the current single-line floating input, signaling `quit'."
  (interactive nil romacs-input-mode)
  (let ((state romacs-input--read-state))
    (unless (and state (memq state romacs-input--active-reads))
      (user-error "No active floating input"))
    (unless (= (recursion-depth) (1+ (romacs-input--read-depth state)))
      (user-error "Floating input is not active at this recursion level"))
    (setf (romacs-input--read-cancelled state) t)
    (abort-recursive-edit)))

(defun romacs-input-quit ()
  "Cancel the current single-line floating input via `C-g'.
Separate command from `romacs-input-cancel' so key hints show `ESC cancel'."
  (interactive nil romacs-input-mode)
  (romacs-input-cancel))

(defun romacs-input--history-step (delta)
  "Move DELTA steps through the current floating input's history."
  (let* ((state (or romacs-input--read-state (user-error "No active floating input")))
         (entries (romacs-input--read-hist-list state))
         (idx (romacs-input--read-hist-idx state))
         (next (if idx (+ idx delta) (if (> delta 0) 0 -1))))
    (cond
     ((not entries) (user-error "No history"))
     ((< next 0)
      (unless idx (user-error "End of history"))
      (setf (romacs-input--read-hist-idx state) nil)
      (erase-buffer)
      (insert (or (romacs-input--read-saved-draft state) "")))
     ((>= next (length entries))
      (user-error "Beginning of history"))
     (t
      (unless idx
        (setf (romacs-input--read-saved-draft state)
              (buffer-substring-no-properties (point-min) (point-max))))
      (setf (romacs-input--read-hist-idx state) next)
      (erase-buffer)
      (insert (nth next entries))))))

(defun romacs-input-history-previous ()
  "Recall the previous entry from the floating input's history."
  (interactive nil romacs-input-mode)
  (romacs-input--history-step 1))

(defun romacs-input-history-next ()
  "Recall the next entry from the floating input's history."
  (interactive nil romacs-input-mode)
  (romacs-input--history-step -1))

(defvar-keymap romacs-input-mode-map
  :doc "Keys of the single-line floating input buffer."
  "RET" #'romacs-input-submit
  "<escape>" #'romacs-input-cancel
  "C-g" #'romacs-input-quit
  "M-p" #'romacs-input-history-previous
  "M-n" #'romacs-input-history-next)

;;;###autoload
(define-derived-mode romacs-input-mode fundamental-mode "Input"
  "Major mode for a single-line window-anchored floating input."
  :interactive nil
  (setq-local mode-line-format nil
              truncate-lines nil
              word-wrap t
              cursor-type '(bar . 2)
              left-margin-width 1
              right-margin-width 1)
  (face-remap-add-relative 'default 'romacs-input-surface)
  (face-remap-add-relative 'header-line 'romacs-input-header)
  (romacs-layer-wrap-words (current-buffer))
  (display-line-numbers-mode -1))

(defun romacs-input--read-fallback (prompt initial history default inherit-input-method input-method)
  "Read via standard `read-string', activating and restoring INPUT-METHOD."
  (if (not input-method)
      (read-string prompt initial history default inherit-input-method)
    (let ((origin (current-buffer))
          (previous current-input-method))
      (unwind-protect
          (progn
            (activate-input-method input-method)
            (read-string prompt initial history default t))
        (when (buffer-live-p origin)
          (with-current-buffer origin
            (activate-input-method previous)))))))

(defun romacs-input--read-hooks (on owner)
  "Install or remove read-scoped hooks for OWNER."
  (when (or on (null romacs-input--active-reads))
    (dolist (pair '((window-configuration-change-hook . romacs-input--read-check-anchor)
                    (window-size-change-functions . romacs-input--read-check-anchor)
                    (minibuffer-exit-hook . romacs-input--read-rearm-cancelled)
                    (post-command-hook . romacs-input--read-rearm-cancelled)))
      (if on (add-hook (car pair) (cdr pair)) (remove-hook (car pair) (cdr pair)))))
  (when (and (buffer-live-p owner)
             (or on (not (cl-some (lambda (r) (eq (romacs-input--read-owner r) owner))
                                  romacs-input--active-reads))))
    (with-current-buffer owner
      (if on
          (add-hook 'kill-buffer-hook #'romacs-input--read-owner-killed nil t)
        (remove-hook 'kill-buffer-hook #'romacs-input--read-owner-killed t)))))

(defun romacs-input--read-setup-buffer (state initial method)
  "Initialize STATE's transient prompt buffer with INITIAL text and METHOD."
  (with-current-buffer (romacs-input--read-buffer state)
    (romacs-input-mode)
    (setq-local romacs-input--read-state state)
    (when method (activate-input-method method))
    (when (and initial (not (string-empty-p initial))) (insert initial))
    (let ((ov (make-overlay (point-min) (point-min) nil t nil)))
      (setf (romacs-input--read-overlay state) ov)
      (romacs-input-sync-placeholder (current-buffer) ov (romacs-input--read-placeholder state)))
    (add-hook 'kill-buffer-hook #'romacs-input--read-buffer-killed -50 t)
    (add-hook 'after-change-functions #'romacs-input--read-on-change nil t)
    (add-hook 'input-method-activate-hook #'romacs-input--read-im-activated nil t)
    (add-hook 'input-method-deactivate-hook #'romacs-input--read-im-deactivated nil t)))

(defun romacs-input--read-refresh-cursors (&rest _)
  "Refresh child-frame `cursor-color' on active floating reads after face changes."
  (when-let* ((cursor (romacs-input--cursor-color)))
    (dolist (state romacs-input--active-reads)
      (let ((frame (romacs-input--read-frame state)))
        (when (frame-live-p frame)
          (set-frame-parameter frame 'cursor-color cursor))))))

(add-hook 'romacs-chrome-faces-functions #'romacs-input--read-refresh-cursors 10)

(defun romacs-input--read-teardown (state)
  "Clean up STATE's timer, hooks, child frame, buffer, and conditional focus."
  (setq romacs-input--active-reads (delq state romacs-input--active-reads))
  (when (timerp (romacs-input--read-cancel-timer state))
    (cancel-timer (romacs-input--read-cancel-timer state))
    (setf (romacs-input--read-cancel-timer state) nil))
  (romacs-input--read-pop-cancel-map state)
  (romacs-input--read-hooks nil (romacs-input--read-owner state))
  (let* ((frame (romacs-input--read-frame state))
         (return-p (romacs-input-should-return-focus-p nil (romacs-floater-focused-frame) frame))
         (buf (romacs-input--read-buffer state)))
    (romacs-input--hide-frame frame)
    (when (buffer-live-p buf) (kill-buffer buf))
    (when return-p
      (romacs-input--restore-focus (romacs-input--read-owner state)
                                   (romacs-input--read-window state)
                                   (romacs-input--read-root state)))))

(defun romacs-input--read-run (state initial method)
  "Run STATE's graphical recursive edit and return the submitted string."
  (push state romacs-input--active-reads)
  (unwind-protect
      (progn
        (romacs-input--read-setup-buffer state initial method)
        (romacs-input--read-hooks t (romacs-input--read-owner state))
        (let ((frame (romacs-input--read-fit state t)))
          (unless frame (user-error "Cannot show floating input"))
          (select-frame-set-input-focus frame)
          (select-window (frame-root-window frame))
          (let ((romacs-pane-header-ignore-recursive-depth
                 (1+ romacs-pane-header-ignore-recursive-depth)))
            (recursive-edit))
          (unless (romacs-input--read-submitted state)
            (signal 'quit nil))
          (romacs-input--read-result state)))
    (romacs-input--read-teardown state)))

;;;###autoload
(cl-defun romacs-input-read-string
    (prompt &key initial history default inherit-input-method
            input-method window placeholder title rim hints
            (min-columns 36) (max-columns 68) (max-lines 3))
  "Read a string in a window-anchored floating glass prompt.
Falls back to `read-string' when floating glass inputs are inactive or when
the anchor window is too small on entry.  PROMPT is the fallback prompt and
default TITLE (trimmed of trailing `:').  INPUT-METHOD activates a specific
input method in the prompt buffer; INHERIT-INPUT-METHOD inherits the invoking
buffer's method.  DEFAULT follows GNU `read-string' (nil, string, or list)."
  (if (not (romacs-input-active-p t))
      (romacs-input--read-fallback prompt initial history default inherit-input-method input-method)
    (let* ((win (or window (romacs-input--default-anchor-window)))
           (owner (and (window-live-p win) (window-buffer win)))
           (root (and (window-live-p win) (romacs-layer--root-of (window-frame win))))
           (too-small (or (not (window-live-p win)) (not (frame-live-p root))
                          (let ((edges (window-edges win t nil t)))
                            (plist-get
                             (romacs-input-geometry
                              (- (nth 2 edges) (nth 0 edges)) (- (nth 3 edges) (nth 1 edges))
                              (frame-char-width root) (frame-char-height root)
                              romacs-input--padding "" 1 max-lines
                              :min-columns min-columns :max-columns max-columns :header-lines 1)
                             :too-small)))))
      (if too-small
          (romacs-input--read-fallback prompt initial history default inherit-input-method input-method)
        (let* ((method (or input-method (and inherit-input-method current-input-method)))
               (heading (or title (string-trim-right (string-trim (or prompt "")) ":")))
               (state (romacs-input--read-create
                       :owner owner :window win :root root
                       :buffer (generate-new-buffer " *romacs-input*")
                       :depth (recursion-depth) :title heading :placeholder placeholder
                       :rim rim :hints hints :history history
                       :hist-list (romacs-input--history-entries history)
                       :default default :min-columns min-columns
                       :max-columns max-columns :max-lines max-lines)))
          (romacs-input--read-run state initial method))))))

(provide 'romacs-input-read)
;;; romacs-input-read.el ends here

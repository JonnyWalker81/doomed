;;; lean-goal.el --- The Lean goal at point, in a window that follows it  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; `lean-goal-toggle' shows the goal at point in the *Lean Goal* window:
;; the tactic state Lean's server gives ($/lean/plainGoal), or, outside a
;; tactic block, the type expected at point ($/lean/plainTermGoal).
;; While the window shows, it follows the point of the Lean buffer that
;; last moved, once the point rests (`lean-goal-delay').  An answer to a
;; request older than the newest is dropped.

;;; Code:

(require 'cl-lib)
(require 'eglot)

(defvar lean-font-lock-keywords)

(defgroup lean-goal nil
  "The Lean goal at point."
  :group 'lean)

(defcustom lean-goal-delay 0.15
  "Seconds the point rests before the goal window follows it."
  :type 'number)

(defface lean-goal-heading '((t :inherit font-lock-comment-face))
  "Face of the goal window's headings: which goal, the expected type.")

(defconst lean-goal-buffer-name "*Lean Goal*"
  "The name of the goal window's buffer.")

(defvar lean-goal--request 0
  "The number of the newest goal request: answers to older ones are dropped.")

(defvar lean-goal--timer nil
  "The timer that asks for the goal once a Lean buffer's point rests.")

(defvar lean-mode-syntax-table)

(define-derived-mode lean-goal-mode special-mode "Lean Goal"
  "Major mode of the goal window: the goal at a Lean buffer's point, read
only, highlighted as Lean."
  (set-syntax-table lean-mode-syntax-table)
  (setq-local font-lock-defaults '(lean-font-lock-keywords))
  (setq-local truncate-lines nil))

(defun lean-goal--buffer ()
  "The goal window's buffer, made in `lean-goal-mode' when there is none."
  (or (get-buffer lean-goal-buffer-name)
      (with-current-buffer (get-buffer-create lean-goal-buffer-name)
        (lean-goal-mode)
        (current-buffer))))

(defun lean-goal--heading (text)
  "TEXT as a heading of the goal window."
  (propertize text 'font-lock-face 'lean-goal-heading))

(defun lean-goal--text (goal term)
  "The goal window's text: GOAL, Lean's tactic state (a plist whose :goals
are strings), or, when there is none, TERM, the expected type at point,
or nil."
  (let ((goals (append (plist-get goal :goals) nil)))
    (cond ((= (length goals) 1) (car goals))
          (goals (mapconcat (lambda (i)
                              (concat (lean-goal--heading (format "Goal %d of %d\n" (1+ i) (length goals)))
                                      (nth i goals)))
                            (number-sequence 0 (1- (length goals)))
                            "\n\n"))
          (goal (lean-goal--heading "No goals"))
          (term (concat (lean-goal--heading "Expected type\n") term))
          (t (lean-goal--heading "No goal here")))))

(defun lean-goal--show (id text)
  "Show TEXT in the goal window, when it exists and request ID is the
newest."
  (when-let* ((buffer (and (= id lean-goal--request) (get-buffer lean-goal-buffer-name))))
    (with-current-buffer buffer
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert text)
        (goto-char (point-min))))))

(defun lean-goal--failed (id error)
  "Show request ID's ERROR, a JSON-RPC error plist, in the goal window."
  (lean-goal--show id (propertize (format "Lean: %s" (plist-get error :message)) 'font-lock-face 'error)))

(defun lean-goal--late (id)
  "Say in the goal window that request ID had no answer in time: Lean is
still elaborating up to the point."
  (lean-goal--show id (lean-goal--heading "No answer from Lean yet")))

(defun lean-goal--ask-term (server params id)
  "Ask SERVER for the expected type at PARAMS, a position, request ID's
second step, while ID is the newest."
  (when (= id lean-goal--request)
    (eglot--async-request
     server :$/lean/plainTermGoal params
     :success-fn (lambda (term) (lean-goal--show id (lean-goal--text nil (plist-get term :goal))))
     :error-fn (lambda (error) (lean-goal--failed id error))
     :timeout-fn (lambda () (lean-goal--late id))
     :hint :$/lean/plainTermGoal)))

(defun lean-goal--ask (buffer)
  "Ask for the goal at BUFFER's point, when the goal window shows: the
tactic state first, then, outside a tactic block, the expected type.
Answers come once the server has BUFFER's edits, and are dropped when
BUFFER is gone or a newer request was made."
  (when (and (buffer-live-p buffer) (get-buffer-window lean-goal-buffer-name 'visible))
    (with-current-buffer buffer
      (let ((id (cl-incf lean-goal--request)))
        ;; A buffer without a file, as Org's source editing gives, has no
        ;; server even in a project that has one.
        (if-let* ((server (and (eglot-managed-p) (eglot-current-server))))
            (let ((params (eglot--TextDocumentPositionParams)))
              (eglot--async-request
               server :$/lean/plainGoal params
               :success-fn (lambda (goal)
                             (if goal
                                 (lean-goal--show id (lean-goal--text goal nil))
                               (lean-goal--ask-term server params id)))
               :error-fn (lambda (error) (lean-goal--failed id error))
               :timeout-fn (lambda () (lean-goal--late id))
               :hint :$/lean/plainGoal))
          (lean-goal--show id (lean-goal--heading "No Lean server serves this buffer")))))))

(defun lean-goal--follow ()
  "Ask for the goal at point once it rests, when the goal window shows
and this buffer is the one being edited: for `post-command-hook' and
`eglot-managed-mode-hook' in a Lean buffer.  Eglot runs the latter in
every buffer of a server that connects, background ones too."
  (when (and (eq (current-buffer) (window-buffer))
             (get-buffer-window lean-goal-buffer-name 'visible))
    (when (timerp lean-goal--timer) (cancel-timer lean-goal--timer))
    (setq lean-goal--timer (run-with-idle-timer lean-goal-delay nil #'lean-goal--ask (current-buffer)))))

(defun lean-goal-toggle ()
  "Show the goal at point in the *Lean Goal* window, which then follows
the point; hide that window when it shows."
  (interactive nil lean-mode)
  (if-let* ((window (get-buffer-window lean-goal-buffer-name)))
      (quit-window nil window)
    (display-buffer (lean-goal--buffer) '(nil (inhibit-same-window . t)))
    (lean-goal--ask (current-buffer))))

(provide 'lean-goal)
;;; lean-goal.el ends here

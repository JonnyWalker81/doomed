;;; romacs-startup.el --- VM2 launchable Rum workspace -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Host helpers keep VM2's own `window-child': GNU's window.el (loaded by
;; loadup.el) replaces it with Lisp over C primitives VM2 lacks
;; (`window-top-child'), and the GUI's selection and window commands must
;; not depend on how far window.el got.

;;; Code:

(fset 'romacs-gui--window-child (symbol-function 'window-child))
;; The default face's font: Iosevka at 14 points, which Romacs ships and
;; registers for itself (assets/fonts, ledger/divergences VM2-FONT-BUNDLED), so
;; every way of starting a session gets it without a launcher saying so;
;; its colours, and every other face's, are the stock theme's
;; (etc/themes/default-theme.el, lisp/ui/romacs-theme.el).
(defface default '((t (:family "Iosevka" :height 140))) "The launch font.")
(defface romacs-comment '((t (:inherit font-lock-comment-face))) "A dim annotation.")
(defface romacs-code '((t (:inherit font-lock-string-face))) "Source shown as text.")
(defface romacs-result '((t (:inherit font-lock-constant-face))) "An evaluation's result.")
(setq romacs-gui-quit-requested nil)
;; Pending confirmation consumes future GUI keys, not read-string's macro input.
(defvar romacs-gui-pending nil)
(defvar romacs-gui-visits nil)
(defvar romacs-gui-preserve-mode-line nil)
(defvar romacs-term--closing nil)
(declare-function romacs-checkpoint--clear "romacs-checkpoint-write" ())
(defun romacs-gui-running-terminal-p ()
  (and (fboundp 'romacs-term-running-p) (romacs-term-running-p)))
(defun romacs-gui-dirty-p ()
  (and buffer-file-name (buffer-modified-p)))
(defun romacs-gui-echo (text)
  "Show TEXT in the echo area, unlogged.
It is the echo area's message, which the host shows and keeps until the
next command (crates/romacs-vm-gui/src/echo.rs): text put in the
minibuffer's buffer behind its back is erased by the next idle pass."
  (let ((message-log-max nil)) (message "%s" text)))
(declare-function romacs-popup-dismiss "romacs-popup" (&optional buffer))
(defun romacs-gui-confirm (action)
  "Ask to confirm ACTION (`save', `quit' or `kill') with `y'/`n' in the
current buffer's local map, dismissing first a menu taking keys, whose
map over every key would take the answer."
  (when (fboundp 'romacs-popup-dismiss) (romacs-popup-dismiss))
  (when romacs-gui-pending (romacs-gui-answer-no))
  (setq romacs-gui-pending (list action (current-buffer) (if (fboundp 'current-local-map) (current-local-map) nil)))
  (let ((map (make-sparse-keymap)))
    (define-key map [121] 'romacs-gui-answer-yes)
    (define-key map [110] 'romacs-gui-answer-no)
    (define-key map [7] 'romacs-gui-answer-no)
    (use-local-map map))
  (romacs-gui-echo
   (substitute-command-keys
    (concat
     (if (eq action 'save)
         "File changed on disk; overwrite it?"
       (if (and (fboundp 'romacs-term-any-running-p) (romacs-term-any-running-p))
           "Running terminals exist; close processes and discard changes?"
         "Modified file buffers exist; discard unsaved changes?"))
     " (\\`y'/\\`n'; \\`C-g' cancels)"))))
(defun romacs-gui-answer-no ()
  (interactive)
  (when romacs-gui-pending
    (let ((pending romacs-gui-pending))
      (setq romacs-gui-pending nil)
      (when (buffer-live-p (car (cdr pending)))
        (with-current-buffer (car (cdr pending))
          (use-local-map (car (cdr (cdr pending))))))))
  (romacs-gui-echo "Cancelled"))
(defun romacs-gui--cancel-pending-unless (answer)
  "Cancel a pending confirmation before a command runs.
A confirmation belongs only to the next answer in the buffer that asked:
keep it when ANSWER is non-nil and that buffer is current."
  (when (and romacs-gui-pending
             (not (and answer (eq (current-buffer) (car (cdr romacs-gui-pending))))))
    (romacs-gui-answer-no)))
(defun romacs-gui-answer-yes ()
  (interactive)
  (let ((pending romacs-gui-pending))
    (romacs-gui-answer-no)
    (when pending
      (if (eq (car pending) 'save)
          (with-current-buffer (car (cdr pending))
            (romacs-gui-write-visited-buffer))
        (if (eq (car pending) 'quit)
          (romacs-gui-quit-confirmed)
        (let ((romacs-term--closing t))
          (romacs-gui-kill-confirmed (car (cdr pending)))))))))
(defun romacs-gui-live-visits ()
  "Remove dead buffers from the GUI visit registry."
  (let ((buffers romacs-gui-visits) (live nil))
    (while buffers
      (when (buffer-live-p (car buffers))
        (setq live (append live (list (car buffers)))))
      (setq buffers (cdr buffers)))
    (setq romacs-gui-visits live)))
(defun romacs-gui-kill-confirmed (buffer)
  "Kill captured BUFFER if live, honoring native query vetoes."
  (unwind-protect
      (when (buffer-live-p buffer)
        (unless (kill-buffer buffer)
          (romacs-gui-echo "Buffer retained: kill vetoed"))
        (unless (buffer-live-p buffer)
          (romacs-gui-echo "Buffer killed")))
    (romacs-gui-live-visits)))
(defun romacs-gui-quit-confirmed ()
  "End the session at the GUI's next turn, its unsaved text let go: the
crash checkpoint holding it goes too (romacs-checkpoint-write.el), as
this end runs no `kill-emacs-hook'."
  (when (fboundp 'romacs-checkpoint--clear) (romacs-checkpoint--clear))
  (setq romacs-gui-quit-requested t))
(defun romacs-gui-quit ()
  "Quit, asking first while a file buffer is modified (any visit, as
`save-buffers-kill-emacs' asks) or a terminal runs."
  (interactive)
  (let ((buffers (buffer-list)) (dirty nil))
    (while buffers
      (with-current-buffer (car buffers)
        (when (and buffer-file-name (romacs-gui-dirty-p)) (setq dirty t)))
      (setq buffers (cdr buffers)))
    (if (or dirty (and (fboundp 'romacs-term-any-running-p) (romacs-term-any-running-p)))
        (romacs-gui-confirm 'quit)
      (romacs-gui-quit-confirmed))))
(defun romacs-gui-kill-buffer ()
  (interactive)
  (if (or (and buffer-file-name (romacs-gui-dirty-p)) (romacs-gui-running-terminal-p))
      (romacs-gui-confirm 'kill)
    (romacs-gui-kill-confirmed (current-buffer))))
(defun romacs-gui-root ()
  (let ((w (selected-window)))
    (while (window-parent w) (setq w (window-parent w)))
    w))
(defun romacs-gui-leaves (w)
  (if (window-live-p w) (list w)
    (let ((child (romacs-gui--window-child w)) (leaves nil))
      (while child
        (setq leaves (append leaves (romacs-gui-leaves child)))
        (setq child (window-next-sibling child)))
      leaves)))
(defun romacs-gui-other-window ()
  (interactive)
  (let* ((leaves (romacs-gui-leaves (romacs-gui-root)))
         (tail (cdr (memq (selected-window) leaves))))
    (select-window (if tail (car tail) (car leaves)))))
(defun romacs-gui--reset-new-normals (w)
  "Clear the new normal sizes in W's subtree, as `window--resize-reset' does."
  (set-window-new-normal w nil)
  (let ((child (romacs-gui--window-child w)))
    (while child
      (romacs-gui--reset-new-normals child)
      (setq child (window-next-sibling child)))))
(defun romacs-gui-split (horizontal &optional window)
  "Split WINDOW, which defaults to the selected window, horizontally if HORIZONTAL."
  (let* ((w (or window (selected-window)))
         (size (if horizontal (window-pixel-width w) (window-pixel-height w)))
         (half (/ size 2))
         (parent (window-parent w))
         ;; window.el `split-window': both halves share W's normal size, or
         ;; a new parent's whole one.
         (normal (if (and parent (not window-combination-limit)
                          (if horizontal (window-left-child parent) (window-top-child parent)))
                     (window-normal-size w horizontal)
                   1.0)))
    (romacs-gui--reset-new-normals (romacs-gui-root))
    (set-window-new-pixel w (- size half))
    (set-window-new-normal w (* normal (/ (- size half) (float size))))
    (split-window-internal w half horizontal (* normal (/ half (float size))))))
(defun romacs-gui-split-below () (interactive) (romacs-gui-split nil))
(defun romacs-gui-split-right () (interactive) (romacs-gui-split t))
;; Prepare every node along the deletion axis, redistributing the removed
;; pixels into the first surviving sibling. Internal nodes need preparation too.
(defun romacs-gui-prepare-delete (w size horizontal omit)
  (set-window-new-pixel w size)
  (set-window-new-normal w nil)
  (let ((child (romacs-gui--window-child w)))
    (when child
      (let ((same (eq horizontal (< (window-pixel-width child) (window-pixel-width w))))
            (sum 0) (children nil))
        (while child
          (unless (eq child omit)
            (setq children (append children (list child)))
            (setq sum (+ sum (if horizontal (window-pixel-width child) (window-pixel-height child)))))
          (setq child (window-next-sibling child)))
        (let ((delta (- size sum)))
          (while children
            (setq child (car children))
            (let ((new (if same (+ (if horizontal (window-pixel-width child) (window-pixel-height child)) delta) size)))
              (romacs-gui-prepare-delete child new horizontal omit)
              ;; A child's normal size is its share of the combination.
              (when same (set-window-new-normal child (/ new (float size)))))
            (setq delta 0 children (cdr children))))))))
(defun romacs-gui-delete (w)
  (let ((parent (window-parent w)))
    ;; `signal', not `error': after loadup `error' is GNU's subr.el, which
    ;; needs the C `format-message' VM2 lacks.
    (unless parent (signal 'error (list "Cannot delete the only window")))
    (let* ((child (romacs-gui--window-child parent))
           (horizontal (< (window-pixel-width child) (window-pixel-width parent)))
           (root (romacs-gui-root)))
      (romacs-gui-prepare-delete root
        (if horizontal (window-pixel-width root) (window-pixel-height root)) horizontal w)
      (delete-window-internal w))))
(defun romacs-gui-delete-window () (interactive) (romacs-gui-delete (selected-window)))
(defun romacs-gui-delete-other-windows ()
  (interactive)
  (let ((keep (selected-window)) (leaves (romacs-gui-leaves (romacs-gui-root))))
    (while leaves
      (unless (eq (car leaves) keep) (romacs-gui-delete (car leaves)))
      (setq leaves (cdr leaves)))
    (select-window keep)))
(defvar last-command nil)
(defvar romacs-gui-goal-column nil)
(defun romacs-gui-vertical-motion (lines)
  (let ((origin (point)))
    (beginning-of-line)
    (unless (memq last-command '(romacs-gui-next-line romacs-gui-previous-line))
      (setq romacs-gui-goal-column (- origin (point))))
    (if (< lines 0)
        (when (= (point) (point-min))
          (goto-char origin)
          (signal 'beginning-of-buffer nil))
      (let ((start (point)))
        (end-of-line)
        (when (= (point) (point-max))
          (goto-char origin)
          (signal 'end-of-buffer nil))
        (goto-char start)))
    (unless (= (forward-line lines) 0)
      (signal (if (< lines 0) 'beginning-of-buffer 'end-of-buffer) nil))
    (let ((start (point)))
      (end-of-line)
      (goto-char (min (+ start romacs-gui-goal-column) (point))))))
(defun romacs-gui-next-line () (interactive) (romacs-gui-vertical-motion 1))
(defun romacs-gui-previous-line () (interactive) (romacs-gui-vertical-motion -1))
(defun romacs-gui-line (text face)
  (let ((start (point)))
    (insert text "\n")
    (put-text-property start (point) 'face face)))
(defvar romacs-gui--before-loadup nil)
(defun romacs-gui--bind-journey-keys (specs after-loadup)
  "Bind each (KEY GNU ROMACS) in SPECS in the global map.
When AFTER-LOADUP is non-nil, bind GNU if loadup redefined it compared to
`romacs-gui--before-loadup', else ROMACS.  Return a string of \"1\"/\"0\"
flags recording which entries took GNU's command."
  (let ((map (current-global-map)) (bits ""))
    (while specs
      (let* ((spec (car specs))
             (key (car spec))
             (gnu (car (cdr spec)))
             (romacs (car (cdr (cdr spec))))
             (defined (and after-loadup
                           (fboundp gnu)
                           (not (eq (symbol-function gnu)
                                    (cdr (assq gnu romacs-gui--before-loadup)))))))
        (define-key map key (if defined gnu romacs))
        (when after-loadup
          (setq bits (concat bits (if defined "1" "0")))))
      (setq specs (cdr specs)))
    bits))
(defvar romacs-gui-visit-errors nil)
(defun romacs-gui-visit-file (file name)
  "Report failed native lookup/adoption without aborting the session."
  (condition-case err
      (romacs-gui--visit-file file name)
    (error
     (romacs-gui--visit-error file err)
     (set-window-buffer (selected-window) (current-buffer))
     (current-buffer))))
(defun romacs-gui--visit-error (file err)
  "Record ERR visiting FILE in *romacs visit errors*, made current."
  (setq romacs-gui-visit-errors (cons (cons file err) romacs-gui-visit-errors))
  (set-buffer (get-buffer-create "*romacs visit errors*"))
  (goto-char (point-max))
  (insert (format "romacs could not visit %s:\n  %S\n" file err))
  (current-buffer))
(defvar romacs-gui-displayable-buffers nil
  "The buffers --loadup's file arguments visited, the last one first:
startup.el `command-line-1's `displayable-buffers', which
`romacs-gui-loadup-command-line-1' displays.")
(defun romacs-gui-visit-file-noselect (file)
  "Visit FILE as startup.el's `process-file-arg' does: GNU's
`find-file-noselect' visits it, it joins `file-name-history', the
buffer goes onto `romacs-gui-displayable-buffers' and becomes current,
and no window shows it yet.  A file the visitor refuses gives the
*romacs visit errors* buffer in its place."
  (let* ((file (expand-file-name (command-line-normalize-file-name file)))
         (buffer (condition-case err
                     (find-file-noselect file)
                   (error (romacs-gui--visit-error file err)))))
    (file-name-history--add file)
    (setq romacs-gui-displayable-buffers (cons buffer romacs-gui-displayable-buffers))
    (set-buffer buffer)))
(defun romacs-gui--visit-file (file name)
  "Select the shared file visitor's result, preserving native visit identity."
  (let ((buffer (romacs-find-file-noselect file name)))
    (romacs-select-buffer buffer)))
(defun romacs-gui-write-visited-buffer ()
  "Write after supersession verification or explicit overwrite consent."
  (write-region nil nil buffer-file-name nil t)
  ;; As GNU's basic-save-buffer-1 and -2: keep the coding the save used.
  (if buffer-file-coding-system-explicit
      (setcar buffer-file-coding-system-explicit last-coding-system-used))
  ;; `write-region' has reported the file as GNU's save does ("Wrote FILE").
  (setq buffer-file-coding-system last-coding-system-used))
(defun romacs-gui-save-buffer ()
  "Save modified visited text; ask before overwriting a superseded file."
  (interactive)
  (unless buffer-file-name
    (signal 'error (list "romacs-gui-save-buffer: this buffer is not visiting a file")))
  (when (or (romacs-gui-dirty-p) (not (file-attributes buffer-file-name 'integer)))
    (if (verify-visited-file-modtime (current-buffer))
        (romacs-gui-write-visited-buffer)
      (romacs-gui-confirm 'save))))
;; The workspace's keys, which a session with GNU's Lisp binds to GNU's
;; commands, and a confirmation's two answers: M-x has GNU's names for the
;; first, and nothing to answer for the second.
(let ((commands '(romacs-gui-answer-yes romacs-gui-answer-no romacs-gui-quit romacs-gui-kill-buffer
                  romacs-gui-other-window romacs-gui-split-below romacs-gui-split-right
                  romacs-gui-delete-window romacs-gui-delete-other-windows romacs-gui-next-line
                  romacs-gui-previous-line romacs-gui-save-buffer)))
  (while commands
    (put (car commands) 'completion-predicate 'ignore)
    (setq commands (cdr commands))))

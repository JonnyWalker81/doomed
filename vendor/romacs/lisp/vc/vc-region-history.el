;;; vc-region-history.el --- Foldable history of a region or function  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Romacs's native region and function history view (`vc-region-history-view'
;; and `vc-region-history-function').
;;
;; Streams commits touching a line range or function through the backend's
;; `region-history-stream' callback into a `vc-change-files-mode' buffer:
;; each commit is a foldable section carrying its formatted commit message,
;; highlighted trailers (`vc-commit.el') and syntax-highlighted, word-refined
;; diff hunks (`vc-change-syntax.el').
;;
;; Generic view: carries no backend literal or process call.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'vc)
(require 'romacs-sections)
(require 'romacs-ui)
(require 'romacs-icons)
(require 'romacs-key-hint)
(require 'vc-change)
(require 'vc-commit)

(declare-function vc-blame-revision "vc-blame" (root revision file &optional line))

(defgroup vc-region-history nil
  "Foldable history of a region or function."
  :group 'vc
  :prefix "vc-region-history-")

(defcustom vc-region-history-expand-initial 3
  "Number of most recent commits expanded by default in region history."
  :type 'natnum)

;;;; Buffer-local state

(defvar-local vc-region-history--root nil "Worktree root of this history view.")
(defvar-local vc-region-history--backend nil "VC backend of this history view.")
(defvar-local vc-region-history--file nil "Repository-relative file path.")
(defvar-local vc-region-history--spec nil "Spec plist: `(:lines FROM . TO)' or `(:function NAME)'.")
(defvar-local vc-region-history--commits nil "Commits arrived so far, newest first.")
(defvar-local vc-region-history--filter nil "Active filter substring/regexp, or nil.")
(defvar-local vc-region-history--hide-messages nil "Non-nil to hide commit message bodies.")
(defvar-local vc-region-history--stop nil "Stopper for the in-flight history stream.")
(defvar-local vc-region-history--generation 0 "Generation token dropping stale stream results.")
(defvar-local vc-region-history--done nil "Non-nil once streaming finished.")
(defvar-local vc-region-history--error nil "Error string from streaming, or nil.")

(defvar vc-region-history--filter-history nil "History of region-history filters.")
(defvar vc-region-history--function-history nil "History of function names.")

;;;; Pure formatting and filtering

(defun vc-region-history--spec-label (spec)
  "Human-readable badge text for SPEC."
  (pcase spec
    (`(:lines ,from . ,to)
     (if (= from to) (format "L%d" from) (format "L%d–%d" from to)))
    (`(:function ,name) (format "fn %s" name))
    (_ "")))

(defun vc-region-history-matches-p (commit filter)
  "Return non-nil if COMMIT matches FILTER (case-insensitive substring/regexp)."
  (if (or (null filter) (string-empty-p filter))
      t
    (let ((case-fold-search t)
          (haystack (string-join
                     (list (or (plist-get commit :short) "")
                           (or (plist-get commit :author) "")
                           (or (plist-get commit :subject) "")
                           (or (plist-get commit :body) "")
                           (or (plist-get commit :diff) ""))
                     "\n")))
      (condition-case nil
          (string-match-p filter haystack)
        (invalid-regexp (string-match-p (regexp-quote filter) haystack))))))

(defun vc-region-history--header (file spec count total done error filter)
  "Format the top header block of a region history buffer."
  (let* ((icon (and (romacs-icons-p 'vc) (romacs-icon 'commit)))
         (pill (romacs-ui-pill (vc-region-history--spec-label spec) :tone 'accent))
         (badge (and filter (romacs-ui-chip (format "filter: %s" filter) :tone 'info)))
         (status (cond
                  (error (propertize error 'face 'error))
                  ((not done)
                   (propertize (format "%d %s (reading...)" count (if (= count 1) "commit" "commits"))
                               'face 'shadow))
                  ((zerop count)
                   (propertize (if filter "No matching commits" "No history for this selection")
                               'face 'shadow))
                  (filter
                   (propertize (format "%d of %d commits" count total) 'face 'shadow))
                  (t
                   (propertize (format "%d %s" count (if (= count 1) "commit" "commits"))
                               'face 'shadow)))))
    (concat (if icon (concat icon " ") "")
            (propertize (or file "") 'face 'vc-change-title)
            "  " pill
            (if badge (concat "  " badge) "")
            "\n" status "\n"
            (romacs-ui-rule) "\n\n")))

(defun vc-region-history--commit-heading (commit now open)
  "Format COMMIT's foldable section heading line at NOW when OPEN or folded."
  (let* ((chevron (propertize (if open "▾" "▸") 'face 'shadow))
         (short (propertize (or (plist-get commit :short) "") 'face 'vc-change-id))
         (subject (propertize (or (plist-get commit :subject) "") 'face 'vc-commit-subject))
         (author (propertize (or (plist-get commit :author) "") 'face 'vc-commit-author))
         (age (propertize (vc-change-age (plist-get commit :time) now) 'face 'vc-commit-date))
         (added (or (plist-get commit :added) 0))
         (deleted (or (plist-get commit :deleted) 0))
         (counts (concat (propertize (format "+%d" added) 'face 'vc-change-added) " "
                         (propertize (format "−%d" deleted) 'face 'vc-change-removed))))
    (concat chevron " " short "  " subject "  " author " " age "  " counts)))

;;;; Buffer rendering

(defun vc-region-history--insert-commit (commit now expanded filter)
  "Insert COMMIT as a foldable section at point in the current buffer."
  (let* ((target (current-buffer))
         (file (or (plist-get commit :file) vc-region-history--file))
         (data (list :commit commit :file file))
         (diff (plist-get commit :diff)))
    (romacs-sections-insert
     (lambda (open) (vc-region-history--commit-heading commit now open))
     :data data
     :hidden (not expanded)
     :body (lambda ()
             (let ((meta (vc-commit-format-meta commit now))
                   (body (unless vc-region-history--hide-messages
                           (vc-commit-format-body (plist-get commit :body) filter "  "))))
               (insert "  " meta "\n")
               (when (and body (not (string-empty-p body)))
                 (insert "\n" body "\n"))
               (insert "\n"))
             (when (and diff (not (string-empty-p diff)))
               (with-temp-buffer
                 (insert diff)
                 (let ((src (current-buffer))
                       (hunks (vc-change--hunks (point-min) (point-max))))
                   (with-current-buffer target
                     (dolist (hunk hunks)
                       (vc-change--insert-hunk src hunk))))))
             (insert "\n")))))

(defun vc-region-history--visible-commits ()
  "Return commits matching the current filter in chronological newest-first order."
  (let ((all (reverse vc-region-history--commits)))
    (if vc-region-history--filter
        (seq-filter (lambda (c) (vc-region-history-matches-p c vc-region-history--filter)) all)
      all)))

(defun vc-region-history--replace-header ()
  "Redraw the buffer's header block above the commit sections."
  (let* ((inhibit-read-only t)
         (visible (vc-region-history--visible-commits))
         (end (if-let* ((first (car (romacs-sections-roots))))
                  (marker-position (romacs-section-start first))
                (point-max))))
    (save-excursion
      (goto-char (point-min))
      (insert (vc-region-history--header vc-region-history--file vc-region-history--spec
                                         (length visible) (length vc-region-history--commits)
                                         vc-region-history--done vc-region-history--error
                                         vc-region-history--filter))
      (delete-region (point) (+ (point) (- end (point-min)))))))

(defun vc-region-history--render ()
  "Render the full region history buffer from retained commits."
  (let* ((inhibit-read-only t)
         (now (float-time))
         (visible (vc-region-history--visible-commits))
         (idx 0))
    (erase-buffer)
    (romacs-sections-reset)
    (setq vc-change--refine-queue nil
          vc-change--refined (make-hash-table :test #'eq :weakness 'key))
    (insert (vc-region-history--header vc-region-history--file vc-region-history--spec
                                       (length visible) (length vc-region-history--commits)
                                       vc-region-history--done vc-region-history--error
                                       vc-region-history--filter))
    (dolist (commit visible)
      (vc-region-history--insert-commit commit now (< idx vc-region-history-expand-initial)
                                        vc-region-history--filter)
      (cl-incf idx))
    (goto-char (if-let* ((first (car (romacs-sections-roots))))
                   (romacs-section-start first)
                 (point-min)))
    (force-mode-line-update)))

(defun vc-region-history--append-commit (commit)
  "Append one newly streamed COMMIT to the buffer if it matches the filter."
  (push commit vc-region-history--commits)
  (when (vc-region-history-matches-p commit vc-region-history--filter)
    (let ((inhibit-read-only t)
          (count (length (romacs-sections-roots))))
      (save-excursion
        (goto-char (point-max))
        (vc-region-history--insert-commit commit (float-time)
                                          (< count vc-region-history-expand-initial)
                                          vc-region-history--filter))))
  (vc-region-history--replace-header)
  (force-mode-line-update))

;;;; Streaming lifecycle

(defun vc-region-history--stop ()
  "Stop any in-flight history stream and bump the generation."
  (let ((stop vc-region-history--stop))
    (setq vc-region-history--stop nil
          vc-region-history--generation (1+ vc-region-history--generation))
    (vc-change-cancel stop)))

(defun vc-region-history-refresh ()
  "Re-stream this region or function history from the backend."
  (interactive nil vc-region-history-mode)
  (vc-region-history--stop)
  (setq vc-region-history--commits nil
        vc-region-history--done nil
        vc-region-history--error nil)
  (vc-region-history--render)
  (let ((buffer (current-buffer))
        (gen vc-region-history--generation))
    (setq vc-region-history--stop
          (vc-call-backend
           vc-region-history--backend 'region-history-stream
           vc-region-history--root vc-region-history--file vc-region-history--spec
           (lambda (commit)
             (when (and (buffer-live-p buffer)
                        (eql gen (buffer-local-value 'vc-region-history--generation buffer)))
               (with-current-buffer buffer
                 (vc-region-history--append-commit commit))))
           (lambda (error)
             (when (and (buffer-live-p buffer)
                        (eql gen (buffer-local-value 'vc-region-history--generation buffer)))
               (with-current-buffer buffer
                 (setq vc-region-history--stop nil
                       vc-region-history--done t
                       vc-region-history--error error)
                 (vc-region-history--replace-header)
                 (force-mode-line-update))))))))

;;;; Interactive commands

(defun vc-region-history--commit-at-point ()
  "Return the commit plist of the section at point, or signal a `user-error'."
  (let ((sec (vc-change-file-section)))
    (or (and sec (plist-get (romacs-section-data sec) :commit))
        (user-error "No commit here"))))

(defun vc-region-history-show-commit ()
  "Open the full commit at point in `vc-change-show'."
  (interactive nil vc-region-history-mode)
  (let* ((commit (vc-region-history--commit-at-point))
         (id (plist-get commit :id))
         (parent (car (plist-get commit :parents)))
         (title (format "%s %s" (plist-get commit :short) (plist-get commit :subject))))
    (vc-change-show vc-region-history--root parent id title)))

(defun vc-region-history--visit-revision (rev file line)
  "Open FILE at revision REV at LINE in a read-only buffer."
  (let ((root vc-region-history--root)
        (backend vc-region-history--backend))
    (vc-call-backend
     backend 'change-file-content root rev file
     (lambda (out error)
       (if error
           (message "Cannot open %s @ %s: %s" file (vc-change-short rev) error)
         (let ((text (with-current-buffer out (buffer-string)))
               (buf (get-buffer-create (format "%s @ %s" (file-name-nondirectory file) (vc-change-short rev)))))
           (with-current-buffer buf
             (let ((inhibit-read-only t))
               (erase-buffer)
               (insert text))
             (setq default-directory root)
             (let ((buffer-file-name (expand-file-name file root)))
               (set-auto-mode))
             (setq buffer-read-only t)
             (set-buffer-modified-p nil))
           (pop-to-buffer buf)
           (goto-char (point-min))
           (forward-line (1- (max 1 line)))))))))

(defun vc-region-history-visit ()
  "Visit the file at the commit and line on a hunk, else open the full commit."
  (interactive nil vc-region-history-mode)
  (let* ((section (romacs-sections-at))
         (commit (vc-region-history--commit-at-point)))
    (if (vc-change-hunk-p section)
        (pcase-let* ((`(,side . ,line) (vc-change--hunk-line section (point)))
                     (rev (if (eq side 'base)
                              (or (car (plist-get commit :parents)) (plist-get commit :id))
                            (plist-get commit :id)))
                     (file (or (plist-get commit :file) vc-region-history--file)))
          (vc-region-history--visit-revision rev file line))
      (vc-region-history-show-commit))))

(defun vc-region-history-blame ()
  "Blame the file as it was at the commit at point."
  (interactive nil vc-region-history-mode)
  (let* ((commit (vc-region-history--commit-at-point))
         (file (or (plist-get commit :file) vc-region-history--file)))
    (vc-blame-revision vc-region-history--root (plist-get commit :id) file)))

(defun vc-region-history-copy-id ()
  "Copy the full commit id at point to the kill ring."
  (interactive nil vc-region-history-mode)
  (let ((id (plist-get (vc-region-history--commit-at-point) :id)))
    (kill-new id)
    (message "Copied %s" id)))

(defun vc-region-history-toggle-messages ()
  "Toggle displaying commit message bodies in this region history buffer."
  (interactive nil vc-region-history-mode)
  (setq vc-region-history--hide-messages (not vc-region-history--hide-messages))
  (vc-region-history--render))

(defun vc-region-history-filter (pattern)
  "Filter commits by message, author, trailer or diff matching PATTERN."
  (interactive
   (list (read-string "Filter commits (empty clears): "
                      vc-region-history--filter
                      'vc-region-history--filter-history))
   vc-region-history-mode)
  (let ((trimmed (string-trim pattern)))
    (setq vc-region-history--filter (unless (string-empty-p trimmed) trimmed))
    (vc-region-history--render)))

;;;; Mode and header line

(defconst vc-region-history--hints
  '((vc-region-history-visit . "visit / commit")
    (vc-region-history-show-commit . "full commit")
    (vc-region-history-toggle-messages . "messages")
    (vc-region-history-blame . "blame")
    (vc-region-history-filter . "filter")
    (romacs-sections-toggle . "fold")
    (romacs-sections-toggle-all . "fold all")
    (vc-region-history-copy-id . "copy id")
    (vc-region-history-refresh . "refresh"))
  "Header-line key hints for `vc-region-history-mode'.")

(defun vc-region-history--header-line ()
  "Persistent header line with live key hints for `vc-region-history-mode'."
  (romacs-key-hints-after " " vc-region-history--hints 'shadow))

(defvar-keymap vc-region-history-mode-map
  :doc "Keymap for `vc-region-history-mode'."
  :parent vc-change-files-mode-map
  "RET" #'vc-region-history-visit
  "c" #'vc-region-history-show-commit
  "m" #'vc-region-history-toggle-messages
  "b" #'vc-region-history-blame
  "w" #'vc-region-history-copy-id
  "/" #'vc-region-history-filter
  "g" #'vc-region-history-refresh)

(define-derived-mode vc-region-history-mode vc-change-files-mode "Region-History"
  "Foldable history of a file's line range or function.
\\{vc-region-history-mode-map}"
  :interactive nil
  (setq-local header-line-format '((:eval (vc-region-history--header-line)))
              revert-buffer-function (lambda (&rest _) (vc-region-history-refresh))
              truncate-lines nil
              word-wrap t)
  (add-hook 'kill-buffer-hook #'vc-region-history--stop nil t)
  (add-hook 'change-major-mode-hook #'vc-region-history--stop nil t))

;;;; Entry points

(defun vc-region-history--buffer-name (file spec)
  "Return the buffer name for FILE and SPEC."
  (format "*vc-history %s (%s)*" (file-name-nondirectory file) (vc-region-history--spec-label spec)))

(defun vc-region-history-show (root backend file spec)
  "Open a `vc-region-history-mode' buffer for FILE and SPEC in ROOT via BACKEND."
  (let* ((root (file-name-as-directory (expand-file-name root)))
         (buffer (get-buffer-create (vc-region-history--buffer-name file spec))))
    (with-current-buffer buffer
      (vc-region-history-mode)
      (setq default-directory root
            vc-region-history--root root
            vc-region-history--backend backend
            vc-region-history--file file
            vc-region-history--spec spec
            vc-region-history--filter nil)
      (vc-region-history-refresh))
    (pop-to-buffer buffer)
    buffer))

(defun vc-region-history--target-bounds ()
  "Return (FROM . TO) for the active region, current defun, or current line."
  (cond
   ((use-region-p)
    (cons (region-beginning) (max (region-beginning) (1- (region-end)))))
   ((when-let* ((bounds (bounds-of-thing-at-point 'defun)))
      (cons (car bounds) (max (car bounds) (1- (cdr bounds))))))
   (t
    (cons (line-beginning-position) (line-end-position)))))

;;;###autoload
(defun vc-region-history-function (name)
  "Show the commit history of function or symbol NAME in the current file."
  (interactive
   (let ((default (or (add-log-current-defun) (thing-at-point 'symbol t))))
     (list (read-string (if default (format "Function history (default %s): " default)
                          "Function history: ")
                        nil 'vc-region-history--function-history default))))
  (unless buffer-file-name (user-error "Buffer is not visiting a file"))
  (let ((name (string-trim name)))
    (when (string-empty-p name) (user-error "Function name cannot be empty"))
    (let ((backend (vc-responsible-backend buffer-file-name t)))
      (unless (and backend (vc-find-backend-function backend 'region-history-stream))
        (user-error "Backend does not support function history"))
      (let* ((root (vc-call-backend backend 'root buffer-file-name))
             (rel (file-relative-name (file-truename buffer-file-name) (file-truename root))))
        (vc-region-history-show root backend rel (list :function name))))))

;;;###autoload
(defun vc-region-history-view (&optional ask-function)
  "Show the history of the active region, current defun, or current line.
With prefix argument ASK-FUNCTION, prompt for a function or symbol name
instead (`vc-region-history-function').  Falls back to `vc-region-history'
for backends without `region-history-stream'."
  (interactive "P")
  (if ask-function
      (call-interactively #'vc-region-history-function)
    (let ((backend (and buffer-file-name (vc-responsible-backend buffer-file-name t))))
      (if (and backend (vc-find-backend-function backend 'region-history-stream))
          (pcase-let* ((`(,from . ,to) (vc-region-history--target-bounds))
                       (lfrom (line-number-at-pos from t))
                       (lto (line-number-at-pos to t))
                       (root (vc-call-backend backend 'root buffer-file-name))
                       (rel (file-relative-name (file-truename buffer-file-name) (file-truename root))))
            (vc-region-history-show root backend rel (cons :lines (cons lfrom lto))))
        (call-interactively #'vc-region-history)))))

(provide 'vc-region-history)
;;; vc-region-history.el ends here

;;; vc-commit.el --- Structured commit messages, trailers and inspector  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Pure parsing and theme-aware rendering of commit metadata, message
;; bodies and commit trailers (Reported-by, Signed-off-by, Co-authored-by,
;; Closes, Fixes, etc.), plus `vc-commit-mode', a calm read-only
;; inspector buffer for checking a commit's full message and diffstat.
;;
;; Generic view: carries no backend literal or process call; reads
;; commit details through `vc-call-backend' `commit-info'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'vc)
(require 'romacs-ui)
(require 'romacs-icons)
(require 'romacs-key-hint)

(declare-function vc-change-show "vc-change" (root base target &optional title))
(declare-function vc-change-cancel "vc-change" (handle))
(declare-function vc-change-short "vc-change" (id))
(declare-function vc-change-age "vc-change" (time now))

(defgroup vc-commit nil
  "Commit message formatting and inspection."
  :group 'vc
  :prefix "vc-commit-")

;;;; Faces

(defface vc-commit-subject '((t :inherit bold))
  "A commit's subject line.")

(defface vc-commit-author '((t :inherit font-lock-variable-name-face))
  "A commit author's name.")

(defface vc-commit-email '((t :inherit romacs-ui-muted))
  "A commit author's email address.")

(defface vc-commit-date '((t :inherit romacs-ui-muted))
  "A commit's date and relative age.")

(defface vc-commit-body '((t :inherit default))
  "A commit message's body text.")

(defface vc-commit-trailer-key '((t :inherit font-lock-keyword-face))
  "A trailer key such as Reported-by or Signed-off-by.")

(defface vc-commit-trailer-value '((t :inherit font-lock-string-face))
  "A trailer's value, such as a reporter or issue reference.")

(defface vc-commit-stat '((t :inherit romacs-ui-muted))
  "Diffstat summary lines in a commit inspector.")

(defface vc-commit-match '((t :inherit match))
  "Search match highlight inside a commit message.")

;;;; Pure trailer and body parsing

(defconst vc-commit--trailer-re
  "\\`\\([A-Za-z][A-Za-z0-9-]+\\):[ \t]+\\(.+\\)\\'"
  "Regexp matching an RFC-822 style commit trailer line.")

(defconst vc-commit--footer-re
  "\\`\\(Closes\\|Fixes\\|Resolves\\|Refs\\|Bug\\|See\\)[ \t]+\\([^ \t].*\\)\\'"
  "Regexp matching an issue-closing footer line without a colon.")

(defun vc-commit--parse-trailer-line (line)
  "Return (KEY . VALUE) if LINE is a commit trailer or issue footer, else nil."
  (let ((trimmed (string-trim line)))
    (cond
     ((string-match vc-commit--trailer-re trimmed)
      (cons (match-string 1 trimmed) (match-string 2 trimmed)))
     ((string-match vc-commit--footer-re trimmed)
      (cons (match-string 1 trimmed) (match-string 2 trimmed))))))

(defun vc-commit--trailer-paragraph-p (lines)
  "Return non-nil if LINES form a trailer paragraph."
  (and lines (cl-every #'vc-commit--parse-trailer-line lines)))

(defun vc-commit-parse-body (body)
  "Parse commit BODY into (:prose STRING :trailers ((KEY . VALUE) ...)).
Only trailing trailer paragraphs at the end of BODY are separated into
`:trailers'; earlier prose paragraphs stay verbatim in `:prose'."
  (let* ((trimmed (string-trim (or body "")))
         (paragraphs (if (string-empty-p trimmed) nil
                       (split-string trimmed "\n[ \t]*\n" t)))
         (trailers nil)
         (rev (reverse paragraphs)))
    (while (and rev
                (let ((lines (split-string (car rev) "\n" t)))
                  (when (vc-commit--trailer-paragraph-p lines)
                    (setq trailers (append (mapcar #'vc-commit--parse-trailer-line lines)
                                           trailers))
                    t)))
      (pop rev))
    (list :prose (string-join (nreverse rev) "\n\n")
          :trailers trailers)))

;;;; Pure formatting

(defun vc-commit--highlight (text regexp)
  "Return copy of TEXT with REGEXP matches highlighted in `vc-commit-match'."
  (if (or (null regexp) (string-empty-p regexp) (string-empty-p text))
      text
    (let ((out (copy-sequence text))
          (case-fold-search t)
          (start 0))
      (condition-case nil
          (while (and (< start (length out))
                      (string-match regexp out start))
            (let ((from (match-beginning 0))
                  (to (match-end 0)))
              (when (< from to)
                (add-face-text-property from to 'vc-commit-match nil out))
              (setq start (max (1+ from) to))))
        (invalid-regexp nil))
      out)))

(defun vc-commit--format-date (time now)
  "Format epoch TIME relative to NOW as `YYYY-MM-DD HH:MM (age)'."
  (if (not (numberp time))
      ""
    (format "%s (%s)"
            (format-time-string "%Y-%m-%d %H:%M" (seconds-to-time time))
            (vc-change-age time now))))

(defun vc-commit--format-trailers (trailers &optional highlight indent)
  "Format TRAILERS ((KEY . VALUE) ...) with aligned keys and optional INDENT."
  (when trailers
    (let ((pad (or indent ""))
          (width (apply #'max 0 (mapcar (lambda (tr) (string-width (car tr))) trailers))))
      (mapconcat
       (pcase-lambda (`(,key . ,val))
         (let ((k (propertize (concat key ":") 'face 'vc-commit-trailer-key))
               (gap (make-string (max 1 (1+ (- width (string-width key)))) ?\s))
               (v (propertize val 'face 'vc-commit-trailer-value)))
           (concat pad (vc-commit--highlight (concat k gap v) highlight))))
       trailers "\n"))))

(defun vc-commit-format-meta (info now)
  "Format INFO's author, email and date as a single compact metadata line."
  (let* ((author (or (plist-get info :author) ""))
         (email (plist-get info :email))
         (date (vc-commit--format-date (plist-get info :time) now)))
    (concat (propertize author 'face 'vc-commit-author)
            (if (and email (not (string-empty-p email)))
                (concat " " (propertize (format "<%s>" email) 'face 'vc-commit-email))
              "")
            (if (not (string-empty-p date))
                (concat "  " (propertize date 'face 'vc-commit-date))
              ""))))

(defun vc-commit-format-body (body &optional highlight indent)
  "Format commit BODY with prose and aligned trailers, indented by INDENT."
  (let* ((parsed (vc-commit-parse-body body))
         (prose (plist-get parsed :prose))
         (trailers (plist-get parsed :trailers))
         (pad (or indent ""))
         (parts nil))
    (unless (string-empty-p prose)
      (let* ((indented (if (string-empty-p pad) prose
                         (mapconcat (lambda (l) (if (string-empty-p l) "" (concat pad l)))
                                    (split-string prose "\n") "\n")))
             (faced (propertize indented 'face 'vc-commit-body)))
        (push (vc-commit--highlight faced highlight) parts)))
    (when trailers
      (push (vc-commit--format-trailers trailers highlight pad) parts))
    (string-join (nreverse parts) "\n\n")))

(defun vc-commit-format-change-header (info now &optional highlight collapsed)
  "Format INFO as a commit block for `vc-change-mode' headers.
When COLLAPSED is non-nil, show only the compact author/date metadata line."
  (let* ((meta (vc-commit-format-meta info now))
         (body (unless collapsed
                 (vc-commit-format-body (plist-get info :body) highlight "  "))))
    (concat meta "\n"
            (if (and body (not (string-empty-p body)))
                (concat "\n" body "\n")
              "")
            (romacs-ui-rule) "\n")))

(defun vc-commit--format-stat (stat)
  "Format diffstat text STAT with subtle diff colours on +/- bars."
  (when (and stat (not (string-empty-p (string-trim stat))))
    (mapconcat
     (lambda (line)
       (let ((out (propertize line 'face 'vc-commit-stat)))
         (when (string-match " \\([+]*\\)\\([-]*\\)\\'" out)
           (let ((p1 (match-beginning 1)) (p2 (match-end 1))
                 (m1 (match-beginning 2)) (m2 (match-end 2)))
             (when (< p1 p2) (put-text-property p1 p2 'face 'diff-added out))
             (when (< m1 m2) (put-text-property m1 m2 'face 'diff-removed out))))
         out))
     (split-string (string-trim-right stat) "\n")
     "\n")))

(defun vc-commit-format-view (info now &optional highlight)
  "Format INFO as the complete buffer text of `vc-commit-mode'."
  (let* ((id (or (plist-get info :id) ""))
         (subject (or (plist-get info :subject) ""))
         (parents (plist-get info :parents))
         (body (vc-commit-format-body (plist-get info :body) highlight))
         (stat (vc-commit--format-stat (plist-get info :stat)))
         (rows `(("Commit" . ,(propertize id 'face 'romacs-ui-muted))
                 ("Author" . ,(vc-commit-format-meta info now))
                 ,@(when parents
                     `(("Parent" . ,(propertize (mapconcat #'vc-change-short parents "  ")
                                                'face 'romacs-ui-muted)))))))
    (concat (vc-commit--highlight (propertize subject 'face 'vc-commit-subject) highlight) "\n"
            (romacs-ui-kv-block rows :label-width 8) "\n"
            (romacs-ui-rule) "\n"
            (if (string-empty-p body) "" (concat "\n" body "\n"))
            (if stat (concat "\n" (romacs-ui-rule :label "Changes") "\n\n" stat "\n") ""))))

;;;; Commit inspector mode

(defvar-local vc-commit--root nil "Worktree root of the inspected commit.")
(defvar-local vc-commit--backend nil "VC backend of the inspected commit.")
(defvar-local vc-commit--id nil "Full commit id being inspected.")
(defvar-local vc-commit--info nil "Last fetched commit-info plist.")
(defvar-local vc-commit--highlight nil "Active search regexp highlighted in the message.")
(defvar-local vc-commit--stop nil "Stopper for the in-flight backend query.")
(defvar-local vc-commit--generation 0 "Generation counter dropping stale replies.")
(defvar-local vc-commit--error nil "Error string from the last fetch, or nil.")

(defconst vc-commit--hints
  '((vc-commit-open-change . "diff")
    (vc-commit-copy-id . "copy id")
    (vc-commit-refresh . "refresh")
    (quit-window . "quit"))
  "Commands shown in the commit inspector header line.")

(defun vc-commit--header-line ()
  "Header line for `vc-commit-mode': short id, repo and live key hints."
  (let* ((icon (and (romacs-icons-p 'vc) (romacs-icon 'commit)))
         (short (if vc-commit--id (vc-change-short vc-commit--id) ""))
         (status (cond (vc-commit--error (propertize "  failed" 'face 'error))
                       (vc-commit--stop (propertize "  ..." 'face 'shadow))
                       (t "")))
         (title (concat " " (if icon (concat icon " ") "")
                        (propertize (string-replace "%" "%%" short) 'face 'vc-commit-subject)
                        (propertize (concat "  " (string-replace "%" "%%"
                                                                 (abbreviate-file-name (or vc-commit--root ""))))
                                    'face 'shadow)
                        status "   ")))
    (romacs-key-hints-after title vc-commit--hints 'shadow)))

(defun vc-commit--stop-fetch ()
  "Cancel any running commit fetch and advance the generation."
  (let ((stop vc-commit--stop))
    (setq vc-commit--stop nil
          vc-commit--generation (1+ vc-commit--generation))
    (vc-change-cancel stop)))

(defun vc-commit--render ()
  "Render the current state into the commit inspector buffer."
  (let ((inhibit-read-only t)
        (pos (point)))
    (erase-buffer)
    (cond
     (vc-commit--error
      (insert (propertize (concat "  " vc-commit--error "\n") 'face 'error)))
     (vc-commit--info
      (insert (vc-commit-format-view vc-commit--info (float-time) vc-commit--highlight)))
     (t
      (insert (propertize "  Reading commit...\n" 'face 'shadow))))
    (goto-char (min pos (point-max)))
    (force-mode-line-update)))

(defun vc-commit-refresh ()
  "Fetch and display the current commit's metadata, message and diffstat."
  (interactive nil vc-commit-mode)
  (vc-commit--stop-fetch)
  (setq vc-commit--error nil)
  (let ((buffer (current-buffer))
        (gen vc-commit--generation)
        (id vc-commit--id))
    (setq vc-commit--stop
          (vc-call-backend
           vc-commit--backend 'commit-info vc-commit--root id
           (lambda (info error)
             (when (and (buffer-live-p buffer)
                        (eql gen (buffer-local-value 'vc-commit--generation buffer)))
               (with-current-buffer buffer
                 (setq vc-commit--stop nil vc-commit--info info vc-commit--error error)
                 (vc-commit--render))))))
    (vc-commit--render)))

(defun vc-commit-open-change ()
  "Open the inspected commit's full diff in `vc-change-show'."
  (interactive nil vc-commit-mode)
  (unless vc-commit--id (user-error "No commit loaded"))
  (let* ((parent (car (plist-get vc-commit--info :parents)))
         (subject (or (plist-get vc-commit--info :subject) ""))
         (title (string-trim (concat (vc-change-short vc-commit--id) " " subject))))
    (vc-change-show vc-commit--root parent vc-commit--id title)))

(defun vc-commit-copy-id ()
  "Copy the inspected commit's full id to the kill ring."
  (interactive nil vc-commit-mode)
  (unless vc-commit--id (user-error "No commit loaded"))
  (kill-new vc-commit--id)
  (message "Copied %s" vc-commit--id))

(defvar-keymap vc-commit-mode-map
  :doc "Keymap for `vc-commit-mode'."
  :parent special-mode-map
  "RET" #'vc-commit-open-change
  "w" #'vc-commit-copy-id
  "g" #'vc-commit-refresh)

(define-derived-mode vc-commit-mode special-mode "Commit"
  "Inspect a single commit's full message, trailers and diffstat.
\\{vc-commit-mode-map}"
  :interactive nil
  (setq-local header-line-format '((:eval (vc-commit--header-line)))
              revert-buffer-function (lambda (&rest _) (vc-commit-refresh))
              truncate-lines nil
              word-wrap t)
  (add-hook 'kill-buffer-hook #'vc-commit--stop-fetch nil t)
  (add-hook 'change-major-mode-hook #'vc-commit--stop-fetch nil t))

(defun vc-commit-buffer-name (root)
  "Return the commit inspector buffer name for worktree ROOT."
  (format "*vc-commit %s*" (abbreviate-file-name (directory-file-name root))))

(defun vc-commit-show (root backend id &optional highlight select)
  "Display commit ID in ROOT from BACKEND in a `vc-commit-mode' buffer.
HIGHLIGHT is an optional regexp highlighted in the commit message.
When SELECT is non-nil, select the displayed window; otherwise leave focus
in the caller's window.  Return the buffer."
  (let* ((root (file-name-as-directory (expand-file-name root)))
         (buffer (get-buffer-create (vc-commit-buffer-name root))))
    (with-current-buffer buffer
      (unless (derived-mode-p 'vc-commit-mode)
        (vc-commit-mode))
      (let ((same (and (equal vc-commit--root root)
                       (equal vc-commit--id id)
                       vc-commit--info)))
        (setq default-directory root
              vc-commit--root root
              vc-commit--backend backend
              vc-commit--id id
              vc-commit--highlight highlight)
        (if same
            (vc-commit--render)
          (setq vc-commit--info nil)
          (vc-commit-refresh))))
    (if select
        (pop-to-buffer buffer)
      (display-buffer buffer '((display-buffer-reuse-window display-buffer-below-selected)
                               (window-height . 0.35))))
    buffer))

(provide 'vc-commit)
;;; vc-commit.el ends here

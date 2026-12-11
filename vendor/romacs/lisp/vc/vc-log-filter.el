;;; vc-log-filter.el --- Search and filter scopes for VC log graphs  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Pure scope manipulation, header badge formatting, interactive filter
;; popup (`vc-log-filter-map') and top-level log search / branch /
;; incoming / outgoing / mergebase commands backed by `vc-log-graph'.
;;
;; Generic view helpers: carry no backend literal or process call; all
;; backend queries go through `vc-call-backend'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'vc)
(require 'vc-change)
(require 'keymap-popup)
(require 'romacs-ui)

(defvar vc-log-graph--root)
(defvar vc-log-graph--backend)
(defvar vc-log-graph--scope)
(defvar vc-log-graph--base-scope)

(declare-function vc-log-graph-show "vc-log-graph" (root scope &optional title))
(declare-function vc-log-graph-refresh "vc-log-graph" (&optional keep))

(defconst vc-log-filter--keys
  '(:grep :author :pickaxe :diff-regexp :since :until
          :no-merges :case-sensitive :invert-grep)
  "Scope keys owned by log search and filter commands.")

(defvar vc-log-filter--grep-history nil "History of commit message searches.")
(defvar vc-log-filter--author-history nil "History of author filters.")
(defvar vc-log-filter--diff-history nil "History of diff searches.")
(defvar vc-log-filter--date-history nil "History of date filters.")

;;;; Pure scope helpers

(defun vc-log-filter-active-p (scope)
  "Return non-nil if SCOPE carries any active search or filter criterion."
  (cl-some (lambda (key) (plist-get scope key)) vc-log-filter--keys))

(defun vc-log-filter-set (scope key value)
  "Return a new scope plist from SCOPE with KEY set to VALUE.
When VALUE is nil or an empty string, KEY is omitted from the result."
  (let ((out nil)
        (drop (or (null value) (and (stringp value) (string-empty-p value))))
        (rest scope))
    (while rest
      (let ((k (car rest)) (v (cadr rest)))
        (unless (eq k key)
          (setq out (nconc out (list k v)))))
      (setq rest (cddr rest)))
    (if drop out (append out (list key value)))))

(defun vc-log-filter-clear-scope (base-scope)
  "Return a fresh copy of BASE-SCOPE with filter keys stripped."
  (let ((scope (copy-sequence base-scope)))
    (dolist (key vc-log-filter--keys)
      (setq scope (vc-log-filter-set scope key nil)))
    scope))

(defun vc-log-filter-badges (scope)
  "Format SCOPE's active filters as compact propertized header badges."
  (let ((badges nil))
    (cl-flet ((add (label val &optional tone)
                (push (romacs-ui-chip (if val (format "%s: %s" label val) label)
                                      :tone (or tone 'accent))
                      badges)))
      (when-let* ((g (plist-get scope :grep)))
        (add (if (plist-get scope :invert-grep) "!msg" "msg") g 'accent))
      (when-let* ((a (plist-get scope :author))) (add "author" a 'info))
      (when-let* ((s (plist-get scope :pickaxe))) (add "-S" s 'warning))
      (when-let* ((g (plist-get scope :diff-regexp))) (add "-G" g 'warning))
      (when-let* ((d (plist-get scope :since))) (add "since" d 'muted))
      (when-let* ((u (plist-get scope :until))) (add "until" u 'muted))
      (when (plist-get scope :no-merges) (add "no-merges" nil 'muted))
      (when (plist-get scope :case-sensitive) (add "case" nil 'muted)))
    (when badges
      (string-replace "%" "%%" (string-join (nreverse badges) " ")))))

(defun vc-log-filter-highlight-regexp (scope)
  "Return SCOPE's active message search pattern for highlighting, or nil."
  (when-let* ((g (plist-get scope :grep)))
    (unless (or (string-empty-p g) (plist-get scope :invert-grep))
      g)))

;;;; Interactive filter commands inside `vc-log-graph-mode'

(defun vc-log-filter--apply (key value)
  "Set filter KEY to VALUE in the current log graph and refresh it."
  (setq vc-log-graph--scope (vc-log-filter-set vc-log-graph--scope key value))
  (vc-log-graph-refresh)
  (force-mode-line-update))

(defun vc-log-filter--toggle (key)
  "Toggle boolean filter KEY in the current log graph and refresh it."
  (vc-log-filter--apply key (not (plist-get vc-log-graph--scope key))))

(defun vc-log-filter-grep (pattern)
  "Filter commits whose message matches PATTERN (empty clears)."
  (interactive
   (list (read-string "Message pattern (empty clears): "
                      (plist-get vc-log-graph--scope :grep)
                      'vc-log-filter--grep-history))
   vc-log-graph-mode)
  (vc-log-filter--apply :grep (string-trim pattern)))

(defun vc-log-filter-author (author)
  "Filter commits whose author matches AUTHOR (empty clears)."
  (interactive
   (list (read-string "Author pattern (empty clears): "
                      (plist-get vc-log-graph--scope :author)
                      'vc-log-filter--author-history))
   vc-log-graph-mode)
  (vc-log-filter--apply :author (string-trim author)))

(defun vc-log-filter-pickaxe (text)
  "Filter commits whose diff adds or removes occurrences of TEXT (empty clears)."
  (interactive
   (list (read-string "Diff string -S (empty clears): "
                      (plist-get vc-log-graph--scope :pickaxe)
                      'vc-log-filter--diff-history))
   vc-log-graph-mode)
  (vc-log-filter--apply :pickaxe (string-trim text)))

(defun vc-log-filter-diff-regexp (regexp)
  "Filter commits whose diff lines match REGEXP (empty clears)."
  (interactive
   (list (read-string "Diff regexp -G (empty clears): "
                      (plist-get vc-log-graph--scope :diff-regexp)
                      'vc-log-filter--diff-history))
   vc-log-graph-mode)
  (vc-log-filter--apply :diff-regexp (string-trim regexp)))

(defun vc-log-filter-file ()
  "Restrict the log to a repository file path, or clear the path filter."
  (interactive nil vc-log-graph-mode)
  (let* ((root vc-log-graph--root)
         (chosen (read-file-name "Path (repository root clears): " root root t))
         (rel (file-relative-name (file-truename chosen) (file-truename root))))
    (vc-log-filter--apply :file (unless (member rel '("." "./" "")) rel))))

(defun vc-log-filter-since (date)
  "Filter commits made since DATE (e.g. `2 weeks ago', empty clears)."
  (interactive
   (list (read-string "Since date (empty clears): "
                      (plist-get vc-log-graph--scope :since)
                      'vc-log-filter--date-history))
   vc-log-graph-mode)
  (vc-log-filter--apply :since (string-trim date)))

(defun vc-log-filter-toggle-all ()
  "Toggle listing all refs versus the base revision scope."
  (interactive nil vc-log-graph-mode)
  (vc-log-filter--toggle :all))

(defun vc-log-filter-toggle-no-merges ()
  "Toggle hiding merge commits in this log."
  (interactive nil vc-log-graph-mode)
  (vc-log-filter--toggle :no-merges))

(defun vc-log-filter-toggle-case ()
  "Toggle case-sensitive matching for message, author and diff filters."
  (interactive nil vc-log-graph-mode)
  (vc-log-filter--toggle :case-sensitive))

(defun vc-log-filter-toggle-invert ()
  "Toggle inverting the commit message match."
  (interactive nil vc-log-graph-mode)
  (vc-log-filter--toggle :invert-grep))

(defun vc-log-filter-clear ()
  "Clear all search and filter criteria, restoring the log's base scope."
  (interactive nil vc-log-graph-mode)
  (setq vc-log-graph--scope (vc-log-filter-clear-scope vc-log-graph--base-scope))
  (vc-log-graph-refresh)
  (force-mode-line-update))

(keymap-popup-define vc-log-filter-map
  "Search & Filter Log"
  :group "Message"
  "m" ("Message" vc-log-filter-grep)
  "a" ("Author" vc-log-filter-author)
  "d" ("Since date" vc-log-filter-since)
  :group "Changes & Scope"
  "S" ("Diff string" vc-log-filter-pickaxe)
  "G" ("Diff regexp" vc-log-filter-diff-regexp)
  "p" ("File path" vc-log-filter-file)
  "A" ("Toggle all refs" vc-log-filter-toggle-all)
  :group "Options"
  "M" ("Toggle hide merges" vc-log-filter-toggle-no-merges)
  "c" ("Toggle case sensitive" vc-log-filter-toggle-case)
  "v" ("Toggle invert match" vc-log-filter-toggle-invert)
  "x" ("Clear filters" vc-log-filter-clear))

;;;; Top-level entry points (log search, branches, incoming/outgoing, mergebase)

(defun vc-log-filter--here ()
  "Return (BACKEND ROOT) when `default-directory''s backend supports `log-graph'."
  (when-let* ((backend (vc-responsible-backend default-directory t))
              ((vc-find-backend-function backend 'log-graph)))
    (list backend (vc-call-backend backend 'root default-directory))))

;;;###autoload
(defun vc-log-graph-search (pattern &optional all)
  "Search commit messages for PATTERN in `vc-log-graph'; with ALL, across all refs.
Falls back to `vc-log-search' for backends without log graphs."
  (interactive
   (list (read-string "Search commit messages: " nil 'vc-log-filter--grep-history)
         current-prefix-arg))
  (pcase (vc-log-filter--here)
    (`(,_ ,root)
     (let ((scope (append (list :grep (string-trim pattern)) (and all '(:all t)))))
       (vc-log-graph-show root scope "search")))
    (_ (vc-log-search pattern))))

;;;###autoload
(defun vc-log-graph-branch (branch)
  "Show the commit log graph of BRANCH; falls back to `vc-print-root-branch-log'."
  (interactive
   (list (pcase (vc-log-filter--here)
           (`(,_ ,root) (vc-change-read-revision "Log of branch: " root))
           (_ (read-string "Log of branch: ")))))
  (pcase (vc-log-filter--here)
    (`(,_ ,root) (vc-log-graph-show root (list :revisions (list branch)) branch))
    (_ (vc-print-root-branch-log branch))))

;;;###autoload
(defun vc-log-graph-file-branch (branch)
  "Show the current file's commit log graph on BRANCH.
Falls back to `vc-print-fileset-branch-log' without a file or log-graph backend."
  (interactive
   (list (pcase (vc-log-filter--here)
           (`(,_ ,root) (vc-change-read-revision "File log on branch: " root))
           (_ (read-string "File log on branch: ")))))
  (pcase (and buffer-file-name (vc-log-filter--here))
    (`(,_ ,root)
     (let ((file (file-relative-name (file-truename buffer-file-name) (file-truename root))))
       (vc-log-graph-show root (list :revisions (list branch) :file file)
                          (format "%s @ %s" file branch))))
    (_ (vc-print-fileset-branch-log branch))))

(defun vc-log-filter--with-upstream (fn fallback)
  "Resolve HEAD's upstream and call FN with (ROOT UPSTREAM), else run FALLBACK."
  (pcase (vc-log-filter--here)
    (`(,backend ,root)
     (if (vc-find-backend-function backend 'log-upstream)
         (vc-call-backend
          backend 'log-upstream root
          (lambda (upstream error)
            (if (or error (null upstream) (string-empty-p upstream))
                (message "No upstream configured: %s" (or error "none"))
              (funcall fn root upstream))))
       (call-interactively fallback)))
    (_ (call-interactively fallback))))

;;;###autoload
(defun vc-log-graph-incoming ()
  "Show commits present on upstream that HEAD lacks, in `vc-log-graph'.
Falls back to `vc-root-log-incoming' for backends without log graphs."
  (interactive)
  (vc-log-filter--with-upstream
   (lambda (root upstream)
     (let ((head (vc-call-backend (vc-responsible-backend root) 'change-head-revision)))
       (vc-log-graph-show root (list :revisions (list upstream) :exclude (list head))
                          (format "incoming (%s)" upstream))))
   #'vc-root-log-incoming))

;;;###autoload
(defun vc-log-graph-outgoing ()
  "Show commits present on HEAD that upstream lacks, in `vc-log-graph'.
Falls back to `vc-root-log-outgoing' for backends without log graphs."
  (interactive)
  (vc-log-filter--with-upstream
   (lambda (root upstream)
     (let ((head (vc-call-backend (vc-responsible-backend root) 'change-head-revision)))
       (vc-log-graph-show root (list :revisions (list head) :exclude (list upstream))
                          (format "outgoing (%s)" upstream))))
   #'vc-root-log-outgoing))

;;;###autoload
(defun vc-log-graph-mergebase (rev1 rev2)
  "Show commits from the merge-base of REV1 and REV2 up to REV2 in `vc-log-graph'.
Falls back to `vc-log-mergebase' for backends without log graphs."
  (interactive
   (pcase (vc-log-filter--here)
     (`(,_ ,root)
      (let ((a (vc-change-read-revision "Merge-base first revision: " root)))
        (list a (vc-change-read-revision (format "Merge-base second revision (with %s): " a) root))))
     (_ (list (read-string "First revision: ") (read-string "Second revision: ")))))
  (pcase (vc-log-filter--here)
    (`(,backend ,root)
     (vc-call-backend
      backend 'change-merge-base root rev1 rev2
      (lambda (base error)
        (if error (message "%s" error)
          (vc-log-graph-show root (list :revisions (list rev2) :exclude (list base))
                             (format "%s...%s" rev1 rev2))))))
    (_ (vc-log-mergebase nil rev1 rev2))))

;;;###autoload
(defun vc-change-root-diff ()
  "Show the repository's uncommitted changes in `vc-change-show'.
With a prefix argument or a backend without `change-files', run `vc-root-diff'."
  (interactive)
  (let* ((backend (vc-responsible-backend default-directory t)))
    (if (and (not current-prefix-arg)
             backend
             (vc-find-backend-function backend 'change-files))
        (let ((root (vc-call-backend backend 'root default-directory)))
          (vc-change-show root (vc-call-backend backend 'change-head-revision) :worktree))
      (call-interactively #'vc-root-diff))))

;;;###autoload
(defun vc-change-mergebase (rev1 rev2)
  "Show the diff from the merge-base of REV1 and REV2 to REV2 in `vc-change-show'.
Falls back to `vc-diff-mergebase' for backends without `change-files'."
  (interactive
   (let ((backend (vc-responsible-backend default-directory t)))
     (if (and backend (vc-find-backend-function backend 'change-merge-base))
         (let* ((root (vc-change--root))
                (a (vc-change-read-revision "Diff merge-base first revision: " root)))
           (list a (vc-change-read-revision (format "Diff merge-base second revision (with %s): " a) root)))
       (list (read-string "First revision: ") (read-string "Second revision: ")))))
  (let ((backend (vc-responsible-backend default-directory t)))
    (if (and backend (vc-find-backend-function backend 'change-merge-base))
        (let ((root (vc-call-backend backend 'root default-directory)))
          (vc-call-backend
           backend 'change-merge-base root rev1 rev2
           (lambda (base error)
             (if error (message "%s" error)
               (vc-change-show root base rev2 (format "%s...%s" rev1 rev2))))))
      (vc-diff-mergebase nil rev1 rev2))))

(provide 'vc-log-filter)
;;; vc-log-filter.el ends here

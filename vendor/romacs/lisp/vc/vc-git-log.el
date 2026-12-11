;;; vc-git-log.el --- Git backend of the log graph  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The backend of the log graph (vc-log-graph.el) and commit inspector
;; (vc-commit.el).  One `git log --graph' streams a line per commit, and
;; one per stretch of graph between them; a line is read
;; (`vc-git-log-graph-parse') only once it is shown.  Git colours the
;; graph's lanes in six colours pinned here, each read back as a lane
;; number: the graph is git's own, re-faced by the view.

;;; Code:

(require 'vc-git)

(defconst vc-git--log-format "%x00%H%x00%h%x00%P%x00%D%x00%aN%x00%at%x00%s"
  "A commit's fields after its graph, each after a NUL: id, short id,
parents, refs, author, time and subject.")

(defconst vc-git--commit-info-format
  "%H%x00%h%x00%P%x00%D%x00%aN%x00%aE%x00%at%x00%cN%x00%ct%x00%s%x00%b%x00"
  "NUL-separated commit fields followed by diffstat after the final NUL.")

(defun vc-git--log-filter-args (scope)
  "Return git log filter flags for SCOPE's search and filter keys."
  (let* ((grep (plist-get scope :grep))
         (author (plist-get scope :author))
         (pickaxe (plist-get scope :pickaxe))
         (diff-re (plist-get scope :diff-regexp))
         (since (plist-get scope :since))
         (until (plist-get scope :until))
         (has-grep (and grep (not (string-empty-p grep))))
         (has-match (or has-grep author pickaxe diff-re)))
    (append
     (and has-grep '("--extended-regexp"))
     (and has-match (not (plist-get scope :case-sensitive)) '("--regexp-ignore-case"))
     (and has-grep (list (concat "--grep=" grep)))
     (and has-grep (plist-get scope :invert-grep) '("--invert-grep"))
     (and author (not (string-empty-p author)) (list (concat "--author=" author)))
     (and pickaxe (not (string-empty-p pickaxe)) (list "-S" pickaxe))
     (and diff-re (not (string-empty-p diff-re)) (list "-G" diff-re))
     (and since (not (string-empty-p since)) (list (concat "--since=" since)))
     (and until (not (string-empty-p until)) (list (concat "--until=" until)))
     (and (plist-get scope :no-merges) '("--no-merges")))))

(defun vc-git--log-args (scope)
  "The arguments listing SCOPE, a plist of :revisions, :all, :exclude,
:file and filter keys as `vc-log-graph-show' takes it."
  (let ((file (plist-get scope :file)) (all (plist-get scope :all)))
    (append (list "-c" "log.graphColors=red,green,yellow,blue,magenta,cyan"
                  "log" "--graph" "--color=always" "--no-show-signature" "--decorate=full"
                  (concat "--format=" vc-git--log-format))
            (vc-git--log-filter-args scope)
            (and file '("--follow"))
            (and all '("--all"))
            '("--end-of-options")
            (or (plist-get scope :revisions) (and (not all) '("HEAD")))
            (mapcar (lambda (rev) (concat "^" rev)) (plist-get scope :exclude))
            '("--")
            (and file (list file)))))

(defun vc-git-log-graph (root scope lines done)
  "Start listing SCOPE's commits in ROOT as a graph; return a stopper.
SCOPE is a plist as `vc-log-graph-show' takes it.  LINES gets the
output's lines as they come, a list at a time, each one for
`vc-git-log-graph-parse'; DONE gets nil once all came, or git's error."
  (let ((rest ""))
    (vc-git--async root (vc-git--log-args scope)
                   (lambda (_out error)
                     (unless (or error (string-empty-p rest)) (funcall lines (list rest)))
                     (funcall done error))
                   :filter (lambda (_process text)
                             (let ((parts (split-string (concat rest text) "\n")))
                               (setq rest (car (last parts)))
                               (when (cdr parts) (funcall lines (nbutlast parts))))))))

(defun vc-git--log-lane (code)
  "The lane an SGR CODE of the pinned graph colours paints, 0 to 5, or nil."
  (and (string-match "\\`\\(?:1;\\)?3\\([1-6]\\)\\'" code)
       (1- (string-to-number (match-string 1 code)))))

(defun vc-git--log-graph-text (text)
  "TEXT, a graph as git colours it, as plain text, its trailing blanks
cut: each coloured character has a `vc-log-lane' property, its lane."
  (let ((start 0) (lane nil) (pieces nil))
    (while (string-match "\e\\[\\([0-9;]*\\)m" text start)
      (let ((from (match-beginning 0)) (to (match-end 0)) (code (match-string 1 text)))
        (push (cons (substring text start from) lane) pieces)
        (setq lane (vc-git--log-lane code) start to)))
    (push (cons (substring text start) lane) pieces)
    (string-trim-right
     (mapconcat (pcase-lambda (`(,piece . ,lane)) (if lane (propertize piece 'vc-log-lane lane) piece))
                (nreverse pieces)))))

(defun vc-git--log-ref (text)
  "TEXT, one of git's full ref decorations, as (KIND . NAME): KIND
`current' (HEAD's branch), `head' (a detached HEAD), `branch', `remote',
`tag' or `other'."
  (cond ((string-prefix-p "HEAD -> " text)
         (cons 'current (string-remove-prefix "refs/heads/" (substring text 8))))
        ((equal text "HEAD") (cons 'head "HEAD"))
        ((string-prefix-p "tag: refs/tags/" text) (cons 'tag (substring text 15)))
        ((string-prefix-p "refs/heads/" text) (cons 'branch (substring text 11)))
        ((string-prefix-p "refs/remotes/" text) (cons 'remote (substring text 13)))
        (t (cons 'other (string-remove-prefix "refs/" text)))))

(defun vc-git-log-graph-parse (line)
  "LINE of `vc-git-log-graph' as a plist: :graph, its graph
\(`vc-git--log-graph-text'), and on a commit's line :id :short :parents
:refs :author :time :subject, :refs each (KIND . NAME)
\(`vc-git--log-ref')."
  (let ((cut (string-search "\0" line)))
    (if (not cut)
        (list :graph (vc-git--log-graph-text line))
      (pcase-let ((`(,id ,short ,parents ,refs ,author ,time . ,subject)
                   (split-string (substring line (1+ cut)) "\0")))
        (list :graph (vc-git--log-graph-text (substring line 0 cut))
              :id id :short short :parents (split-string (or parents "") " " t)
              :refs (mapcar #'vc-git--log-ref (split-string (or refs "") ", " t))
              :author author :time (and time (string-to-number time))
              :subject (string-join subject "\0"))))))

(defun vc-git-log-message (root id callback)
  "Start reading commit ID's message and what it changed from its first
parent, file by file, in ROOT; return a stopper.  CALLBACK gets the text
and nil, or nil and an error."
  (vc-git--async root (list "show" "--no-color" "--no-show-signature" "--stat" "--diff-merges=first-parent"
                            "--format=%B" "--end-of-options" id "--")
                 (vc-git--change-output callback #'string-trim)))

(defun vc-git--commit-info-parse (text)
  "Parse `vc-git--commit-info-format' output TEXT into a commit-info plist."
  (pcase-let ((`(,id ,short ,parents ,refs ,author ,email ,time ,committer ,ctime ,subject ,body . ,stat)
               (split-string text "\0")))
    (list :id id
          :short short
          :parents (split-string (or parents "") " " t)
          :refs (mapcar #'vc-git--log-ref (split-string (or refs "") ", " t))
          :author (or author "")
          :email (or email "")
          :time (and time (not (string-empty-p time)) (string-to-number time))
          :committer (or committer "")
          :commit-time (and ctime (not (string-empty-p ctime)) (string-to-number ctime))
          :subject (or subject "")
          :body (string-trim (or body ""))
          :stat (string-trim (string-join stat "\0")))))

(defun vc-git-commit-info (root id callback)
  "Start reading structured metadata, message and diffstat for commit ID in ROOT.
Return a stopper.  CALLBACK receives (INFO ERROR)."
  (vc-git--async root (list "show" "--no-color" "--no-show-signature" "--stat"
                            "--diff-merges=first-parent" "--decorate=full"
                            (concat "--format=" vc-git--commit-info-format)
                            "--end-of-options" id "--")
                 (vc-git--change-output callback #'vc-git--commit-info-parse)))

(defun vc-git-log-upstream (root callback)
  "Start resolving HEAD's upstream tracking ref in ROOT; return a stopper.
CALLBACK receives (REF ERROR), REF the upstream's short ref name."
  (vc-git--async root '("rev-parse" "--abbrev-ref" "--symbolic-full-name" "@{u}")
                 (vc-git--change-output callback #'string-trim)))

(provide 'vc-git-log)
;;; vc-git-log.el ends here

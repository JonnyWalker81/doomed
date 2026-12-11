;;; vc-git-review.el --- Git backend of the review list  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The review list's queries (vc-review.el): what work is in flight in a
;; repository, its worktrees and branches against a trunk.  Each runs git
;; asynchronously and hands its CALLBACK plain data; the parsers are pure.
;; Git runs with --no-optional-locks: probing another worktree must never
;; take its index lock while an agent commits there.

;;; Code:

(require 'cl-lib)
(require 'vc-git)

(defun vc-git--review-run (root args callback)
  "Run git ARGS in ROOT asynchronously, return the process.
CALLBACK gets the exit status and the standard output as a string; on a
non-zero exit, the standard error instead."
  (let* ((default-directory (file-name-as-directory root))
         (out (generate-new-buffer " *vc-git-review*" t))
         (err (generate-new-buffer " *vc-git-review-err*" t)))
    (make-process
     :name "vc-git-review" :buffer out :stderr err :noquery t :connection-type 'pipe
     :command (append (list vc-git-program "--no-optional-locks" "-c" "core.quotepath=false") args)
     :sentinel (lambda (process _event)
                 (when (memq (process-status process) '(exit signal))
                   (let* ((exit (process-exit-status process))
                          (text (with-current-buffer (if (zerop exit) out err) (buffer-string))))
                     ;; Standard error can land after the exit: never an
                     ;; empty failure.
                     (when (and (/= exit 0) (string-blank-p text))
                       (setq text (format "%s %s failed (exit %d)" vc-git-program (car args) exit)))
                     (kill-buffer out)
                     (kill-buffer err)
                     (funcall callback exit text)))))))

(defun vc-git--review-split (text)
  "TEXT's NUL-separated fields, the empty ones kept."
  (split-string text "\0"))

(defun vc-git-review-parse-trunk (text)
  "The trunk TEXT names, the output of for-each-ref over origin/HEAD and
refs/heads/ as REFNAME NUL SYMREF lines: origin/HEAD's branch (local when
there is one, else the remote's), else main, else master, else nil."
  (let ((heads nil) (origin nil))
    (dolist (line (split-string text "\n" t))
      (pcase-let ((`(,ref ,target) (vc-git--review-split line)))
        (if (equal ref "refs/remotes/origin/HEAD")
            (setq origin (and (string-prefix-p "refs/remotes/origin/" target)
                              (substring target (length "refs/remotes/origin/"))))
          (push (string-remove-prefix "refs/heads/" ref) heads))))
    (cond ((and origin (member origin heads)) origin)
          (origin (concat "origin/" origin))
          ((member "main" heads) "main")
          ((member "master" heads) "master"))))

(defun vc-git-review-trunk (root callback)
  "Find ROOT's trunk (`vc-git-review-parse-trunk'), call CALLBACK with it
or nil."
  (vc-git--review-run root '("for-each-ref" "--format=%(refname)%00%(symref)"
                             "refs/remotes/origin/HEAD" "refs/heads/")
                      (lambda (exit text)
                        (funcall callback (and (zerop exit) (vc-git-review-parse-trunk text))))))

(defun vc-git-review-parse-worktrees (text)
  "The worktrees of TEXT, `git worktree list --porcelain -z' output: each
a plist (:path :head :branch :main :prunable), :branch nil when detached,
:main t on the first, the main worktree."
  (let ((worktrees nil) (current nil))
    (dolist (field (vc-git--review-split text))
      (cond ((string-prefix-p "worktree " field)
             (setq current (list :path (substring field 9) :main (null worktrees)))
             (push current worktrees))
            ((null current))
            ((string-prefix-p "HEAD " field) (plist-put current :head (substring field 5)))
            ((string-prefix-p "branch refs/heads/" field)
             (plist-put current :branch (substring field (length "branch refs/heads/"))))
            ((string-prefix-p "prunable" field) (plist-put current :prunable t))))
    (nreverse worktrees)))

(defun vc-git--review-ref-format (trunk)
  "The for-each-ref format of a branch row, counted against TRUNK."
  (concat "--format=%(refname:lstrip=2)%00%(objectname)%00%(ahead-behind:" trunk
          ")%00%(committerdate:unix)%00%(subject)"))

(defun vc-git-review-parse-branches (text)
  "The branches of TEXT, for-each-ref output in the format
`vc-git--review-ref-format' gives: each a plist (:name :head :ahead
:behind :time :subject)."
  (mapcar (lambda (line)
            (pcase-let* ((`(,name ,head ,counts ,time . ,subject) (vc-git--review-split line))
                        (`(,ahead ,behind) (mapcar #'string-to-number (split-string (or counts "") " "))))
              (list :name name :head head :ahead ahead :behind behind
                    :time (and time (not (string-empty-p time)) (string-to-number time))
                    :subject (string-join subject "\0"))))
          (split-string text "\n" t)))

(defun vc-git-review-parse-commits (text)
  "TEXT, `git log --no-walk' lines of SHA NUL TIME NUL SUBJECT, as an
alist (SHA :time TIME :subject SUBJECT)."
  (mapcar (lambda (line)
            (pcase-let ((`(,sha ,time . ,subject) (vc-git--review-split line)))
              (list sha :time (string-to-number time) :subject (string-join subject "\0"))))
          (split-string text "\n" t)))

(defun vc-git--review-join (worktrees branches commits)
  "WORKTREES with what BRANCHES and COMMITS (detached heads') say of their
tips: :ahead :behind :time :subject."
  (let ((by-name (make-hash-table :test #'equal :size (length branches))))
    (dolist (branch branches) (puthash (plist-get branch :name) branch by-name))
    (mapcar (lambda (worktree)
              (let ((tip (if-let* ((name (plist-get worktree :branch)))
                             (gethash name by-name)
                           (cdr (assoc (plist-get worktree :head) commits)))))
                (append worktree
                        (list :ahead (plist-get tip :ahead) :behind (plist-get tip :behind)
                              :time (plist-get tip :time) :subject (plist-get tip :subject)))))
            worktrees)))

(defun vc-git--review-detached (root worktrees branches handle callback)
  "Call CALLBACK with (:worktrees :branches): WORKTREES joined with
BRANCHES and, in one more process when any is detached, their heads'
commits.  That process is added to HANDLE, the call's list of processes."
  (let ((heads (delq nil (mapcar (lambda (w) (and (not (plist-get w :branch)) (plist-get w :head)))
                                 worktrees)))
        (done (lambda (commits)
                (funcall callback (list :worktrees (vc-git--review-join worktrees branches commits)
                                        :branches branches)))))
    (if (null heads)
        (funcall done nil)
      (nconc handle
             (list (vc-git--review-run root (append '("log" "--no-walk=unsorted" "--format=%H%x00%ct%x00%s") heads)
                                       (lambda (exit text)
                                         (funcall done (and (zerop exit) (vc-git-review-parse-commits text))))))))))

(defun vc-git-review-work (root trunk callback)
  "Collect ROOT's work in flight against TRUNK, call CALLBACK with it.
Its argument is (:worktrees WORKTREES :branches BRANCHES), each worktree
from `vc-git-review-parse-worktrees' with its tip's :ahead :behind :time
:subject, each branch from `vc-git-review-parse-branches'; or (:error
MESSAGE).  Two processes run at once, returned as a list; a third for
detached heads runs once both are done, added to that list."
  (let (worktrees branches (left 2) failed handle)
    (cl-flet ((landed ()
                (when (zerop (cl-decf left))
                  (if failed
                      (funcall callback (list :error (string-trim failed)))
                    (vc-git--review-detached root worktrees branches handle callback)))))
      (setq handle
        (list
         (vc-git--review-run root '("worktree" "list" "--porcelain" "-z")
                             (lambda (exit text)
                               (if (zerop exit) (setq worktrees (vc-git-review-parse-worktrees text)) (setq failed text))
                               (landed)))
         (vc-git--review-run root (list "for-each-ref" (vc-git--review-ref-format trunk) "refs/heads/")
                             (lambda (exit text)
                               ;; A trunk git cannot find fails the whole query.
                               (if (zerop exit) (setq branches (vc-git-review-parse-branches text)) (setq failed text))
                               (landed))))))))

(defun vc-git--review-file (file)
  "FILE's text, trimmed, or nil when it cannot be read."
  (when (file-readable-p file)
    (with-temp-buffer
      (insert-file-contents file)
      (string-trim (buffer-string)))))

(defun vc-git-review-main-root (root)
  "The main worktree of the repository whose worktree ROOT is: ROOT,
unless its .git is a file naming a linked worktree's git directory, whose
commondir names the main one's.  Read from files, no process."
  (let* ((dotgit (expand-file-name ".git" root))
         (link (and (file-regular-p dotgit) (vc-git--review-file dotgit)))
         (gitdir (and link (string-prefix-p "gitdir: " link)
                      (expand-file-name (substring link 8) root)))
         (common (and gitdir (vc-git--review-file (expand-file-name "commondir" gitdir))))
         (main (and common (directory-file-name (expand-file-name common gitdir)))))
    (if (and main (equal (file-name-nondirectory main) ".git"))
        (file-name-directory main)
      root)))

(defun vc-git-review-parse-status (text)
  "What TEXT, `git status --porcelain' lines, says of a worktree:
`modified' when a tracked file changed, else `untracked' when there are
new files, else nil."
  (let ((lines (split-string text "\n" t)))
    (cond ((seq-some (lambda (line) (not (string-prefix-p "?? " line))) lines) 'modified)
          (lines 'untracked))))

(defun vc-git-review-dirty (root worktree callback)
  "Ask whether WORKTREE has uncommitted changes, new files included, from
ROOT; call CALLBACK with the answer of `vc-git-review-parse-status',
or `unknown' when git could not tell."
  (vc-git--review-run root (list "-C" worktree "status" "--porcelain" "-unormal")
                      (lambda (exit text)
                        (funcall callback (if (zerop exit) (vc-git-review-parse-status text) 'unknown)))))

(defun vc-git-review-counts (root trunk rev callback)
  "Count REV's commits ahead of and behind TRUNK in ROOT; call CALLBACK
with (:ahead N :behind M), or nil when git could not tell."
  (vc-git--review-run root (list "rev-list" "--left-right" "--count" (concat trunk "..." rev))
                      (lambda (exit text)
                        (funcall callback
                                 (pcase (and (zerop exit) (mapcar #'string-to-number (split-string text)))
                                   (`(,behind ,ahead) (list :ahead ahead :behind behind)))))))

(provide 'vc-git-review)
;;; vc-git-review.el ends here

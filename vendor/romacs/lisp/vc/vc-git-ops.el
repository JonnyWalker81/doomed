;;; vc-git-ops.el --- Git backend of the vc-ops popups  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The backend of vc-ops.el and its topic files (vc-ops-branch.el,
;; vc-ops-history.el, vc-ops-stash.el, vc-ops-remote.el): branches, worktrees,
;; merges, rebases, picks, resets, stashes, tags and remotes.  Git never
;; waits on a terminal or an editor: a password prompt fails, a message
;; git would ask for is the one it made.  Each action's CALLBACK gets nil,
;; or git's whole output, both streams, when it fails.  The parsers are
;; pure.

;;; Code:

(require 'cl-lib)
(require 'vc-git)

(defconst vc-git--ops-environment
  '("GIT_TERMINAL_PROMPT=0" "GIT_EDITOR=true" "GIT_SEQUENCE_EDITOR=true" "GIT_MERGE_AUTOEDIT=no")
  "What every operation's git runs with: no terminal prompt, no editor.")

(defun vc-git--ops-done (process out callback)
  "PROCESS ended: give CALLBACK nil, or OUT's text when it failed."
  (let ((text (and (buffer-live-p out) (string-trim (with-current-buffer out (buffer-string))))))
    (when (buffer-live-p out) (let ((kill-buffer-query-functions nil)) (kill-buffer out)))
    (funcall callback
             (unless (and (eq (process-status process) 'exit) (zerop (process-exit-status process)))
               (if (or (null text) (string-empty-p text))
                   (format "git ended: %s %s" (process-status process) (process-exit-status process))
                 text)))))

(defun vc-git--ops-run (root args callback &optional environment)
  "Run git ARGS in ROOT, its input closed; return a stopper.
CALLBACK gets nil, or git's output, both streams, when it fails.
ENVIRONMENT, variables as `process-environment' has them, comes first."
  (let* ((default-directory (file-name-as-directory root))
         (process-environment (append environment vc-git--ops-environment process-environment))
         (out (generate-new-buffer " *vc-git-ops*" t))
         (process (make-process
                   :name "vc-git-ops" :buffer out :noquery t :connection-type 'pipe :coding 'utf-8-unix
                   :command (append (list vc-git-program "--no-pager" "-c" "core.quotepath=false") args)
                   :sentinel (lambda (process _)
                               (unless (process-live-p process) (vc-git--ops-done process out callback))))))
    (process-send-eof process)
    (lambda () (when (process-live-p process) (delete-process process)))))

(defun vc-git--ops-then (fail then)
  "A git callback of (OUT ERROR) for a step of an operation: ERROR goes to
FAIL, OUT to THEN; what THEN signals goes to FAIL too, never to the
process's sentinel."
  (lambda (out error)
    (if error (funcall fail error)
      (condition-case err (funcall then out)
        (error (funcall fail (error-message-string err)))))))

(defun vc-git--ops-text (out)
  "OUT's text, a git output buffer's, its last newline dropped."
  (string-remove-suffix "\n" (with-current-buffer out (buffer-string))))

(defun vc-git-ops-parse-branches (text)
  "TEXT, `git for-each-ref' lines of REF NUL UPSTREAM NUL WORKTREE NUL
HEAD NUL AHEAD-BEHIND, as (:name :remote :upstream :worktree :current
:ahead) plists: :remote non-nil for a remote-tracking branch, :ahead the
commits it has that HEAD lacks.  A remote's HEAD is left out."
  (delq nil
        (mapcar (lambda (line)
                  (pcase-let ((`(,ref ,upstream ,worktree ,head ,counts) (split-string line "\0")))
                    (let ((remote (string-prefix-p "refs/remotes/" ref)))
                      (unless (and remote (string-suffix-p "/HEAD" ref))
                        (list :name (if remote (substring ref 13) (string-remove-prefix "refs/heads/" ref))
                              :remote remote
                              :upstream (and (not (string-empty-p (or upstream ""))) upstream)
                              :worktree (and (not (string-empty-p (or worktree ""))) worktree)
                              :current (equal head "*")
                              :ahead (and counts (string-to-number counts)))))))
                (split-string text "\n" t))))

(defun vc-git-ops-branches (root callback)
  "Start listing ROOT's branches and remotes; return a stopper.
CALLBACK gets (:branches BRANCHES :remotes NAMES) and nil, or nil and an
error; BRANCHES as `vc-git-ops-parse-branches' reads them, none before
the first commit."
  (let* ((join (vc-git--change-join 2 (lambda (results error)
                                        (funcall callback (and results (list :branches (car results) :remotes (cadr results)))
                                                 error))))
         (stops (list (vc-git--async root '("for-each-ref" "--format=%(refname)%00%(upstream:short)%00%(worktreepath)%00%(HEAD)%00%(ahead-behind:HEAD)"
                                            "refs/heads" "refs/remotes")
                                     (lambda (out _error)
                                       (funcall join 0 (and out (with-current-buffer out
                                                                  (vc-git-ops-parse-branches (buffer-string))))
                                                nil)))
                      (vc-git--async root '("remote")
                                     (vc-git--change-output (lambda (v e) (funcall join 1 v e))
                                                            (lambda (text) (split-string text "\n" t)))))))
    (lambda () (mapc #'funcall stops))))

(defun vc-git-ops-tags (root callback)
  "Start listing ROOT's tags, newest first; CALLBACK gets them and nil, or
nil and an error.  Return a stopper."
  (vc-git--async root '("for-each-ref" "--sort=-creatordate" "--format=%(refname:short)" "refs/tags")
                 (vc-git--change-output callback (lambda (text) (split-string text "\n" t)))))

(defun vc-git-ops-checkout (root revision callback)
  "Start checking out REVISION in ROOT; return a stopper.  A remote branch
no local branch is named as makes a local one tracking it; a commit or a
tag detaches HEAD.  CALLBACK gets nil or git's error."
  (let ((stop nil))
    (setq stop (vc-git--async
                root (list "for-each-ref" "--format=%(refname)" (concat "refs/heads/" revision)
                           (concat "refs/remotes/" revision))
                (vc-git--ops-then
                 callback
                 (lambda (out)
                   (let ((refs (split-string (vc-git--ops-text out) "\n" t)))
                     (setq stop (vc-git--ops-run
                                 root (if (and refs (not (member (concat "refs/heads/" revision) refs)))
                                          (list "checkout" "--track" revision)
                                        (list "checkout" revision "--"))
                                 callback)))))))
    (lambda () (funcall stop))))

(cl-defun vc-git-ops-branch-create (root name start callback &key checkout)
  "Start making branch NAME at START (nil: HEAD) in ROOT, checked out with
CHECKOUT; return a stopper.  CALLBACK gets nil or git's error."
  (vc-git--ops-run root (append (if checkout (list "checkout" "-b" name) (list "branch" name)) (and start (list start)))
                   callback))

(defun vc-git-ops-branch-rename (root old new callback)
  "Start renaming branch OLD to NEW in ROOT; CALLBACK gets nil or git's
error.  Return a stopper."
  (vc-git--ops-run root (list "branch" "-m" old new) callback))

(cl-defun vc-git-ops-branch-delete (root name callback &key force expect)
  "Start deleting branch NAME in ROOT, even unmerged with FORCE; with
EXPECT, a commit's id, only while NAME is at it, merged or not.
CALLBACK gets nil or git's error.  Return a stopper."
  (if (not expect)
      (vc-git--ops-run root (list "branch" (if force "-D" "-d") name) callback)
    (let ((stop nil))
      (setq stop (vc-git--ops-run
                  root (list "update-ref" "-m" "drop" "-d" (concat "refs/heads/" name) expect)
                  (lambda (error)
                    (if error (funcall callback error)
                      ;; Its upstream and the like go with it, as `branch -D' does.
                      (setq stop (vc-git--async root (list "config" "--remove-section" (concat "branch." name))
                                                (lambda (_out _error) (funcall callback nil))))))))
      (lambda () (funcall stop)))))

(defun vc-git-ops-branch-set-upstream (root branch upstream callback)
  "Start making UPSTREAM the upstream of BRANCH in ROOT; CALLBACK gets nil
or git's error.  Return a stopper."
  (vc-git--ops-run root (list "branch" (concat "--set-upstream-to=" upstream) branch) callback))

(defun vc-git-ops-worktrees (root callback)
  "Start listing the worktrees of ROOT's repository, the main one first,
as `vc-git-review-parse-worktrees' reads them; CALLBACK gets them and
nil, or nil and an error.  Return a stopper."
  (vc-git--async root '("worktree" "list" "--porcelain" "-z")
                 (vc-git--change-output callback #'vc-git-review-parse-worktrees)))

(cl-defun vc-git-ops-worktree-add (root path branch callback &key new start)
  "Start adding a worktree at PATH in ROOT's repository with BRANCH checked
out; with NEW, BRANCH is made there, at START (nil: HEAD).  CALLBACK gets
nil or git's error.  Return a stopper."
  (vc-git--ops-run root (append '("worktree" "add")
                                (if new (append (list "-b" branch path) (and start (list start)))
                                  (list path branch)))
                   callback))

(cl-defun vc-git-ops-worktree-remove (root path callback &key force)
  "Start removing the worktree at PATH of ROOT's repository, even with
changes with FORCE; CALLBACK gets nil or git's error.  Return a stopper."
  (vc-git--ops-run root (append '("worktree" "remove") (and force '("--force")) (list path)) callback))

(cl-defun vc-git-ops-merge (root revision callback &key no-ff squash)
  "Start merging REVISION into ROOT's HEAD, fast-forward when it can be
unless NO-FF; with SQUASH its changes are staged, not committed.
CALLBACK gets nil or git's output: conflicts too.  Return a stopper."
  (vc-git--ops-run root (append '("merge" "--no-edit") (and no-ff '("--no-ff")) (and squash '("--squash"))
                                (list revision))
                   callback))

(defun vc-git--ops-land-why-not (trunk old fork base)
  "Why TRUNK, found at OLD, cannot move up to a commit leaving it at
FORK, the work's view having compared from BASE; nil when it can."
  (cond ((and base (not (equal fork base))) "the trunk changed; reopen the view")
        ((not (equal fork old)) (format "%s has commits the work lacks: not a fast-forward" trunk))))

(cl-defun vc-git-ops-land (root revision trunk callback &key base)
  "Start moving TRUNK, a local branch named by its full ref, up to
REVISION, a commit's id, in ROOT's repository, only when that is a
fast-forward from the commit TRUNK is found at, and with BASE, only
while REVISION leaves TRUNK at BASE (`vc-git--ops-land-why-not'); then
from that commit only (`vc-git--ops-land-at').  CALLBACK gets nil or
why not.  Return a stopper."
  (let* ((stop nil)
         (check (lambda (old)
                  (setq stop (vc-git--async
                              root (list "merge-base" old revision)
                              (vc-git--ops-then
                               callback
                               (lambda (out)
                                 (if-let* ((why (vc-git--ops-land-why-not trunk old (string-trim (vc-git--ops-text out)) base)))
                                     (funcall callback why)
                                   (setq stop (vc-git--ops-land-at root revision trunk old callback))))))))))
    (setq stop (vc-git-change-resolve
                root (list (concat "refs/heads/" trunk))
                (vc-git--ops-then
                 callback
                 (lambda (ids)
                   (cond ((not revision) (funcall callback "No commit to land"))
                         ((not (car ids)) (funcall callback (format "No branch %s" trunk)))
                         (t (funcall check (car ids))))))))
    (lambda () (funcall stop))))

(defun vc-git--ops-land-at (root revision trunk old callback)
  "Move TRUNK, found at OLD, to REVISION in ROOT's repository: where a
worktree has it out, as a fast-forward merge there once TRUNK is seen
still at OLD; else its ref, from OLD only.  CALLBACK gets nil or why
not.  Return a stopper."
  (let ((stop nil) (ref (concat "refs/heads/" trunk)))
    (setq stop (vc-git-ops-worktrees
                root (vc-git--ops-then
                      callback
                      (lambda (worktrees)
                        (if-let* ((there (seq-find (lambda (w) (equal (plist-get w :branch) trunk)) worktrees)))
                            (setq stop (vc-git-change-resolve
                                        root (list ref)
                                        (vc-git--ops-then
                                         callback
                                         (lambda (ids)
                                           (if (equal (car ids) old)
                                               (setq stop (vc-git--ops-run (plist-get there :path)
                                                                           (list "merge" "--ff-only" revision) callback))
                                             (funcall callback (format "%s moved since; try again" trunk)))))))
                          (setq stop (vc-git--ops-run root (list "update-ref" "-m" (concat "land " revision) ref revision old)
                                                      callback)))))))
    (lambda () (funcall stop))))

(cl-defun vc-git-ops-rebase (root onto callback &key autosquash)
  "Start rebasing ROOT's HEAD onto ONTO, nil for its upstream; with
AUTOSQUASH, fixup and squash commits fold into theirs.  CALLBACK gets
nil or git's output: conflicts too.  Return a stopper."
  (vc-git--ops-run root (append '("rebase") (and autosquash '("--interactive" "--autosquash")) (and onto (list onto)))
                   callback))

(defun vc-git--ops-revisions (revision base)
  "REVISION, or the commits after BASE up to it."
  (if base (concat base ".." revision) revision))

(cl-defun vc-git-ops-cherry-pick (root revision callback &key base)
  "Start applying REVISION, or with BASE the commits after it up to
REVISION, onto ROOT's HEAD.  CALLBACK gets nil or git's output:
conflicts too.  Return a stopper."
  (vc-git--ops-run root (list "cherry-pick" (vc-git--ops-revisions revision base)) callback))

(cl-defun vc-git-ops-revert (root revision callback &key base)
  "Start committing the reverse of REVISION, or with BASE of each commit
after it up to REVISION, on ROOT's HEAD.  CALLBACK gets nil or git's
output: conflicts too.  Return a stopper."
  (vc-git--ops-run root (list "revert" "--no-edit" (vc-git--ops-revisions revision base)) callback))

(defun vc-git-ops-operation (root)
  "The operation in progress in ROOT (`vc-git-status-operation'), from
files, no process."
  (vc-git-status-operation (vc-git--status-git-dir root)))

(defun vc-git-ops-sequence (root operation action callback)
  "Start ACTION, `continue', `skip' or `abort', on OPERATION in progress
in ROOT (`vc-git-ops-operation').  CALLBACK gets nil or git's output.
Return a stopper."
  (let ((command (pcase operation
                   ('merge (and (not (eq action 'skip)) "merge"))
                   ((or 'rebase 'am 'cherry-pick 'revert) (symbol-name operation)))))
    (if command
        (vc-git--ops-run root (list command (concat "--" (symbol-name action))) callback)
      (funcall callback (format "Cannot %s a %s" action (or operation "repository without an operation")))
      #'ignore)))

(defun vc-git-ops-reset (root revision mode callback)
  "Start moving ROOT's HEAD to REVISION, MODE `soft' (the index and files
kept), `mixed' (the files kept) or `hard'.  CALLBACK gets nil or git's
error.  Return a stopper."
  (vc-git--ops-run root (list "reset" (concat "--" (symbol-name mode)) revision "--") callback))

(cl-defun vc-git-ops-stash-push (root message callback &key untracked staged keep-index)
  "Start stashing ROOT's changes with MESSAGE (nil: git's); UNTRACKED
takes the untracked files too, STAGED only the staged changes, KEEP-INDEX
leaves the staged ones in place.  CALLBACK gets nil or git's error.
Return a stopper."
  (vc-git--ops-run root (append '("stash" "push") (and message (list "-m" message)) (and untracked '("-u"))
                                (and staged '("--staged")) (and keep-index '("--keep-index")))
                   callback))

(defun vc-git-ops-occupied (tracked others exists)
  "The paths of TRACKED, a commit's files, that OTHERS, the untracked files
and directories (ending in a slash) of a worktree, are in the way of: a
file of the same path, or one in an untracked directory that EXISTS, a
predicate of a path, finds."
  (let ((files (make-hash-table :test #'equal)) (dirs nil))
    (dolist (other others) (if (string-suffix-p "/" other) (push other dirs) (puthash other t files)))
    (seq-filter (lambda (path)
                  (or (gethash path files)
                      (and (seq-some (lambda (dir) (string-prefix-p dir path)) dirs) (funcall exists path))))
                tracked)))

(defun vc-git-ops-overwritten (root revision callback)
  "Start listing REVISION's files that untracked files of ROOT, ignored
ones too, are in the way of: those moving the files to it overwrites.
CALLBACK gets them and nil, or nil and an error.  Return a stopper.  An
untracked directory is one entry, never walked: a build output's is cheap."
  (let* ((join (vc-git--change-join 2 (lambda (lists error)
                                        (funcall callback
                                                 (and lists (vc-git-ops-occupied
                                                             (car lists) (cadr lists)
                                                             (lambda (path) (file-exists-p (expand-file-name path root)))))
                                                 error))))
         (paths (lambda (index) (vc-git--change-output (lambda (v e) (funcall join index v e))
                                                       (lambda (text) (split-string text "\0" t)))))
         (stops (list (vc-git--async root (list "ls-tree" "-r" "-z" "--name-only" revision) (funcall paths 0))
                      (vc-git--async root '("ls-files" "-z" "--others" "--directory") (funcall paths 1)))))
    (lambda () (mapc #'funcall stops))))

(defun vc-git-ops-stash (root action name callback)
  "Start ACTION, `pop', `apply' or `drop', on stash NAME in ROOT.
CALLBACK gets nil or git's output: conflicts too.  Return a stopper."
  (vc-git--ops-run root (list "stash" (symbol-name action) name) callback))

(defun vc-git-ops-stashes (root callback)
  "Start listing ROOT's stashes, newest first, as (:name :id :subject)
plists; CALLBACK gets them and nil, or nil and an error.  Return a stopper."
  (vc-git--async root '("stash" "list" "--format=%gd%x1f%H%x1f%s")
                 (vc-git--change-output callback #'vc-git-status-parse-stashes)))

(cl-defun vc-git-ops-fetch (root remote callback &key all prune)
  "Start fetching REMOTE (nil: the current branch's, else origin) into
ROOT's repository, or every remote with ALL; PRUNE drops the remote
branches gone there.  CALLBACK gets nil or git's output.  Return a stopper."
  (vc-git--ops-run root (append '("fetch") (and prune '("--prune")) (if all '("--all") (and remote (list remote))))
                   callback))

(defun vc-git-ops-pull (root callback)
  "Start pulling ROOT's upstream into its branch, rebasing or merging as
configured.  CALLBACK gets nil or git's output.  Return a stopper."
  (vc-git--ops-run root '("pull") callback))

(cl-defun vc-git-ops-push (root branch callback &key remote force)
  "Start pushing BRANCH of ROOT to its upstream; or with REMOTE, to
REMOTE's branch of the same name, made its upstream.  The remote and its
branch are named outright, whatever push settings say; FORCE replaces
the upstream only as last fetched.  CALLBACK gets nil or git's output.
Return a stopper."
  (let ((stop nil) (local (concat "refs/heads/" branch)))
    (setq stop (if remote
                   (vc-git--ops-run root (list "push" "--set-upstream" remote (concat local ":" local)) callback)
                 (vc-git--async
                  root (list "for-each-ref" "--format=%(upstream:remotename)%00%(upstream:remoteref)%00%(upstream)" local)
                  (vc-git--ops-then
                   callback
                   (lambda (out)
                     (pcase-let ((`(,to ,ref ,tracking) (split-string (vc-git--ops-text out) "\0")))
                       (cond ((or (member to '(nil "" ".")) (member ref '(nil "")))
                              (funcall callback (format "%s has no remote upstream to push to" branch)))
                             (force (setq stop (vc-git--ops-push-lease root local to ref tracking callback)))
                             (t (setq stop (vc-git--ops-run root (list "push" to (concat local ":" ref)) callback))))))))))
    (lambda () (funcall stop))))

(defun vc-git--ops-push-lease (root local remote ref tracking callback)
  "Push LOCAL over REMOTE's REF only if that is as TRACKING, its
remote-tracking branch, last saw it; CALLBACK gets nil or git's output.
Return a stopper."
  (let ((stop nil))
    (setq stop (vc-git-change-resolve
                root (list tracking)
                (vc-git--ops-then
                 callback
                 (lambda (ids)
                   (if-let* ((seen (car ids)))
                       (setq stop (vc-git--ops-run root (list "push" (format "--force-with-lease=%s:%s" ref seen)
                                                              remote (concat local ":" ref))
                                                   callback))
                     (funcall callback (format "%s was never fetched: nothing to lease" tracking)))))))
    (lambda () (funcall stop))))

(defun vc-git-ops-push-tags (root remote callback)
  "Start pushing ROOT's tags to REMOTE; CALLBACK gets nil or git's output.
Return a stopper."
  (vc-git--ops-run root (list "push" remote "--tags") callback))

(cl-defun vc-git-ops-tag-create (root name revision callback &key message)
  "Start tagging REVISION NAME in ROOT, annotated with MESSAGE when given.
CALLBACK gets nil or git's error.  Return a stopper."
  (vc-git--ops-run root (append '("tag") (and message (list "--annotate" "--message" message)) (list name revision))
                   callback))

(defun vc-git-ops-tag-delete (root name callback)
  "Start deleting tag NAME in ROOT; CALLBACK gets nil or git's error.
Return a stopper."
  (vc-git--ops-run root (list "tag" "--delete" name) callback))

(provide 'vc-git-ops)
;;; vc-git-ops.el ends here

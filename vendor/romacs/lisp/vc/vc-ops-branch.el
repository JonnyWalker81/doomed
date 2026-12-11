;;; vc-ops-branch.el --- Branches and worktrees of a repository  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The branch popup: check out, create, rename, delete a branch and set
;; its upstream; add, remove and visit a worktree; show where HEAD or a
;; branch has been (vc-reflog.el).  Each runs through
;; `vc-ops-run'.  A branch is deleted only after asking when it has
;; commits HEAD lacks, never while a worktree has it out.  A worktree is
;; removed after asking, saying how many files of it changed and that its
;; ignored ones (build outputs) go too; never the main one or the one in
;; use, and looked at again right before, as agents switch branches in
;; theirs.  The review list drops an agent's work, worktree and branch,
;; with one question (`vc-ops-drop').

;;; Code:

(require 'vc-ops-core)

(declare-function vc-status "vc-status" (&optional directory))
(declare-function vc-reflog "vc-reflog" ())
(declare-function vc-reflog-branch "vc-reflog" (branch))

;;;; Branches

(defun vc-ops-checkout (revision)
  "Check out REVISION: a branch, a remote branch (a local branch tracking
it is made), a tag or a commit."
  (interactive (list (vc-change-read-revision "Check out: " (vc-ops-root))))
  (vc-ops-act (vc-ops-root) (format "Checking out %s" revision) (format "checked out %s" revision)
              'ops-checkout (list revision)))

(defun vc-ops--read-start (name)
  "Where branch NAME starts: the commit at point, else a revision read."
  (or (vc-ops-revision-at-point)
      (vc-change-read-revision (format "Start %s at: " name) (vc-ops-root))))

(defun vc-ops-branch-create (name start)
  "Make branch NAME at START: the commit at point, else one read."
  (interactive (let ((name (read-string "New branch: "))) (list name (vc-ops--read-start name))))
  (vc-ops-act (vc-ops-root) (format "Making %s" name) (format "made %s" name)
              'ops-branch-create (list name start)))

(defun vc-ops-branch-create-checkout (name start)
  "Make branch NAME at START (the commit at point, else one read) and
check it out."
  (interactive (let ((name (read-string "New branch to check out: "))) (list name (vc-ops--read-start name))))
  (vc-ops-act (vc-ops-root) (format "Making %s" name) (format "checked out new %s" name)
              'ops-branch-create (list name start) '(:checkout t)))

(defun vc-ops-branch-rename (old new)
  "Rename branch OLD to NEW."
  (interactive (let ((old (vc-ops-read-branch "Rename branch: ")))
                 (list old (read-string (format "Rename %s to: " old) old))))
  (vc-ops-act (vc-ops-root) (format "Renaming %s" old) (format "renamed %s to %s" old new)
              'ops-branch-rename (list old new)))

(defun vc-ops--delete-step (root name finish)
  "Delete branch NAME of ROOT's repository: refused while a worktree has
it out, asked first when it has commits HEAD lacks; then FINISH."
  (vc-ops-step
   finish root 'ops-branches
   (vc-ops-then
    finish
    (lambda (value)
      (let ((entry (seq-find (lambda (b) (and (not (plist-get b :remote)) (equal (plist-get b :name) name)))
                             (plist-get value :branches))))
        (cond ((not entry) (funcall finish (format "No branch %s" name)))
              ((plist-get entry :worktree)
               (funcall finish (format "%s is checked out in %s: remove that worktree first"
                                       name (abbreviate-file-name (plist-get entry :worktree)))))
              ((> (or (plist-get entry :ahead) 0) 0)
               (vc-ops-ask finish (format "%s has %d commits HEAD lacks; delete it anyway? " name (plist-get entry :ahead))
                           (lambda () (vc-ops-step finish root 'ops-branch-delete name finish :force t))))
              (t (vc-ops-step finish root 'ops-branch-delete name finish))))))))

(defun vc-ops-branch-delete (name)
  "Delete branch NAME; one with commits HEAD lacks only after asking, one a
worktree has checked out never."
  (interactive (list (vc-ops-read-branch "Delete branch: ")))
  (let ((root (vc-ops-root)))
    (vc-ops-run root (format "Deleting %s" name) (format "deleted %s" name)
                (lambda (finish) (vc-ops--delete-step root name finish)))))

(defun vc-ops-branch-set-upstream (branch upstream)
  "Make UPSTREAM, a remote branch, the upstream of BRANCH."
  (interactive (let ((branch (vc-ops-read-branch "Set the upstream of branch: ")))
                 (list branch (vc-ops-read-branch (format "Upstream of %s: " branch) t))))
  (vc-ops-act (vc-ops-root) (format "Setting %s's upstream" branch) (format "set %s's upstream to %s" branch upstream)
              'ops-branch-set-upstream (list branch upstream)))

;;;; Worktrees

(defun vc-ops--worktree-default (root branch)
  "Where a worktree of ROOT for BRANCH goes by default: beside ROOT."
  (let ((dir (directory-file-name root)))
    (concat dir "-" (replace-regexp-in-string "[^[:alnum:]._-]" "-" branch))))

(defun vc-ops-worktree-add (path branch &optional new)
  "Add a worktree at PATH with BRANCH checked out; with NEW (or a name no
branch has, interactively), BRANCH is made there at HEAD."
  (interactive (let* ((root (vc-ops-root))
                      (names nil)
                      (branch (vc-ops-read "Worktree of branch (new or existing): " 'ops-branches
                                           (lambda (value) (setq names (vc-ops-branch-names value))))))
                 (list (read-directory-name "Worktree at: " nil (vc-ops--worktree-default root branch))
                       branch (not (member branch names)))))
  (let ((path (directory-file-name (expand-file-name path))))
    (vc-ops-act (vc-ops-root) (format "Adding worktree %s" (abbreviate-file-name path))
                (format "added worktree %s" (abbreviate-file-name path))
                'ops-worktree-add (list path branch) (and new '(:new t)))))

(defun vc-ops--dirty-count (status)
  "How many files STATUS (the backend's `status') has changed, untracked
ones too."
  (length (seq-uniq (mapcar (lambda (f) (plist-get f :file)) (plist-get status :files)))))

(defun vc-ops--same-path-p (a b)
  "Whether paths A and B name the same directory."
  (equal (file-truename (directory-file-name (expand-file-name a)))
         (file-truename (directory-file-name (expand-file-name b)))))

(defun vc-ops--inside-p (directory path)
  "Whether DIRECTORY is PATH or inside it."
  (string-prefix-p (file-name-as-directory (file-truename (expand-file-name path)))
                   (file-name-as-directory (file-truename (expand-file-name directory)))))

(defun vc-ops--worktree-entry (root path expect here finish then)
  "Give THEN the worktree at PATH of ROOT's repository as it is now, a
plist of :path :branch and :head; refuse through FINISH when there is
none, it is the main one, it holds a directory of HERE (in use), or its
:branch or :head is not as EXPECT, a plist of both, says (nil: whatever
they are)."
  (vc-ops-step
   finish root 'ops-worktrees
   (vc-ops-then
    finish
    (lambda (worktrees)
      (let ((entry (seq-find (lambda (w) (vc-ops--same-path-p (plist-get w :path) path)) worktrees))
            (name (abbreviate-file-name path)))
        (cond ((not entry) (funcall finish (format "%s is no worktree here" name)))
              ((plist-get entry :main) (funcall finish (format "%s is the main worktree" name)))
              ((seq-some (lambda (dir) (vc-ops--inside-p dir path)) here)
               (funcall finish (format "%s is the worktree this runs in" name)))
              ((and expect (not (and (equal (plist-get entry :branch) (plist-get expect :branch))
                                     (equal (plist-get entry :head) (plist-get expect :head)))))
               (funcall finish (format "%s changed: it now has %s out; left alone"
                                       name (or (plist-get entry :branch) (vc-change-short (plist-get entry :head))))))
              (t (funcall then entry))))))))

(defun vc-ops--worktree-goes (name dirty)
  "What removing worktree NAME with DIRTY changed or untracked files takes."
  (format "worktree %s with %severy ignored file (build outputs)"
          name (if (zerop dirty) "" (format "%d changed or untracked files and " dirty))))

(defun vc-ops--remove-step (root path expect here question finish then)
  "Remove the worktree at PATH of ROOT's repository, as EXPECT says it is,
never one holding a directory of HERE (`vc-ops--worktree-entry'), after
asking QUESTION, a function of its count of changed files; looked at
anew right before, and refused if it changed meanwhile.  Then THEN."
  (vc-ops--worktree-entry
   root path expect here finish
   (lambda (entry)
     (vc-ops-step
      finish path 'status nil
      (vc-ops-then
       finish
       (lambda (status)
         (let ((dirty (vc-ops--dirty-count status)))
           (vc-ops-ask finish (funcall question dirty)
                       (lambda ()
                         (vc-ops--worktree-entry
                          root path entry here finish
                          (lambda (_entry)
                            (vc-ops-step finish root 'ops-worktree-remove path (vc-ops-after finish then)
                                         :force (> dirty 0)))))))))))))

(defun vc-ops-worktree-remove (path &optional expect)
  "Remove the worktree at PATH after asking, with every file in it: the
question says how many are changed or untracked, and that the ignored
ones, build outputs, go too.  Never the main worktree, nor the one this
runs in; with EXPECT, a plist of :branch and :head, nor one not as it says."
  (interactive (list (directory-file-name (read-directory-name "Remove worktree: " nil nil t))))
  (let* ((root (vc-ops-root)) (path (directory-file-name (expand-file-name path)))
         (name (abbreviate-file-name path)) (here (vc-ops-in-use)))
    (vc-ops-run root (format "Removing worktree %s" name) (format "removed worktree %s" name)
                (lambda (finish)
                  (vc-ops--remove-step root path expect here
                                       (lambda (dirty) (format "Remove %s? " (vc-ops--worktree-goes name dirty)))
                                       finish (lambda () (funcall finish nil)))))))

(defun vc-ops-worktree-visit (path)
  "Show the status of the worktree at PATH."
  (interactive (list (read-directory-name "Visit worktree: " nil nil t)))
  (vc-status path))

(defun vc-ops--drop-branch (root branch head finish)
  "Delete BRANCH of ROOT's repository only from HEAD, its commit when
chosen: refused once it moved or a worktree has it out.  Then FINISH."
  (vc-ops-step
   finish root 'ops-branches
   (vc-ops-then
    finish
    (lambda (value)
      (let ((entry (seq-find (lambda (b) (and (not (plist-get b :remote)) (equal (plist-get b :name) branch)))
                             (plist-get value :branches))))
        (cond ((not entry) (funcall finish (format "No branch %s" branch)))
              ((plist-get entry :worktree)
               (funcall finish (format "%s is checked out in %s; left alone"
                                       branch (abbreviate-file-name (plist-get entry :worktree)))))
              (t (vc-ops-step finish root 'ops-branch-delete branch finish :force t :expect head))))))))

(defun vc-ops-drop (root path branch head ahead)
  "Drop work, with one question listing what goes: the worktree at PATH
\=(nil: none), with every file in it, as long as it still has BRANCH
at HEAD out; and BRANCH (nil: none), only while still at HEAD, AHEAD
commits of it missing elsewhere.  ROOT is where this runs, of the same
repository; no worktree holding a directory in use is removed."
  (let ((name (and path (abbreviate-file-name path))) (here (vc-ops-in-use))
        (aside (if branch (format "branch %s%s" branch (vc-ops--commits ahead)) "")))
    (vc-ops-run
     root (format "Dropping %s" (or branch name)) (format "dropped %s" (or branch name))
     (lambda (finish)
       (let ((drop-branch (lambda () (if branch (vc-ops--drop-branch root branch head finish) (funcall finish nil)))))
         (if (not path)
             (vc-ops-ask finish (format "Drop %s? " aside) drop-branch)
           (vc-ops--remove-step
            root path (list :branch branch :head head) here
            (lambda (dirty) (format "Drop %s%s? " (vc-ops--worktree-goes name dirty)
                                    (if branch (concat ", and " aside) "")))
            finish drop-branch)))))))

(defun vc-ops--commits (count)
  "COUNT commits as a question's aside, or nothing when none."
  (if (and count (> count 0)) (format " (%d commits)" count) ""))

(keymap-popup-define vc-ops-branch-map
  "Branch"
  :group "Check out"
  "b" ("Check out" vc-ops-checkout)
  "c" ("New and check out" vc-ops-branch-create-checkout)
  :group "Branch"
  "n" ("New" vc-ops-branch-create)
  "m" ("Rename" vc-ops-branch-rename)
  "x" ("Delete" vc-ops-branch-delete)
  "u" ("Set upstream" vc-ops-branch-set-upstream)
  :group "Worktree"
  "w" ("Add worktree" vc-ops-worktree-add)
  "k" ("Remove worktree" vc-ops-worktree-remove)
  "v" ("Visit worktree" vc-ops-worktree-visit)
  :group "Reflog"
  "l" ("Where HEAD has been" vc-reflog)
  "L" ("Where a branch has been" vc-reflog-branch))

(provide 'vc-ops-branch)
;;; vc-ops-branch.el ends here

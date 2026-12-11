;;; vc-git-rebase.el --- Git backend of review marks and interactive rebase  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Where vc-change-marks.el keeps a repository's reviewed marks, and the
;; backend of vc-rebase.el: the commits an interactive rebase rewrites,
;; and the rebase itself, its plan written by us, never by an editor.

;;; Code:

(require 'cl-lib)
(require 'vc-git)

(defun vc-git--common-dir (root)
  "The git directory ROOT's worktrees share: its own (`vc-git--status-git-dir'),
or the one its commondir file names.  Read from files, no process."
  (let* ((own (vc-git--status-git-dir root))
         (common (vc-git--review-file (expand-file-name "commondir" own))))
    (file-name-as-directory (if common (expand-file-name common own) own))))

(defun vc-git-change-state-file (root)
  "The file ROOT's repository keeps its change views' reviewed marks in:
romacs/reviewed under the git directory its worktrees share."
  (expand-file-name "romacs/reviewed" (vc-git--common-dir root)))

(defun vc-git-rebase-parse-commits (text)
  "TEXT, `git log -z' of each commit's id NUL parents NUL message, as
\(:id :subject :message :merge) plists in its order, :merge non-nil for a
commit of more than one parent."
  (let ((fields (split-string text "\0")) (commits nil))
    (while (cddr fields)
      (let ((message (string-trim-right (nth 2 fields))))
        (push (list :id (car fields) :subject (car (split-string message "\n")) :message message
                    :merge (and (cdr (split-string (cadr fields) " " t)) t))
              commits))
      (setq fields (nthcdr 3 fields)))
    (nreverse commits)))

(defun vc-git--rebase-list (root ends callback)
  "List the commits between ENDS, (:head :base ...), in ROOT for CALLBACK,
as `vc-git-rebase-commits' gives them, refused when one is a merge.
Return a stopper."
  (let ((base (plist-get ends :base)) (head (plist-get ends :head)))
    (vc-git--async root (list "log" "-z" "--reverse" "--topo-order" "--format=%H%x00%P%x00%B"
                              (concat base ".." head) "--")
                   (vc-git--ops-then
                    (lambda (error) (funcall callback nil error))
                    (lambda (out)
                      (let ((commits (vc-git-rebase-parse-commits (with-current-buffer out (buffer-string)))))
                        (if (seq-some (lambda (c) (plist-get c :merge)) commits)
                            (funcall callback nil (format "The commits after %s contain merges; not supported yet"
                                                          (substring base 0 7)))
                          (funcall callback (append ends (list :commits commits)) nil))))))))

(defun vc-git-rebase-parse-ends (text)
  "TEXT, `git rev-parse BASE TARGET HEAD --symbolic-full-name HEAD'
lines, as (:head ID :branch NAME :base ID :target ID), NAME nil for a
detached HEAD."
  (pcase-let ((`(,base ,target ,head ,ref) (split-string text "\n" t)))
    (list :head head :branch (and (string-prefix-p "refs/heads/" ref) (substring ref 11))
          :base base :target target)))

(cl-defun vc-git-rebase-commits (root base callback &key target)
  "Start listing the commits after BASE up to ROOT's HEAD, oldest first,
as an interactive rebase rewrites them; refused unless BASE is in HEAD's
history, while one of them is a merge, and with TARGET, unless it is
HEAD.  CALLBACK gets (:head ID :branch NAME :base ID :commits COMMITS)
and nil, BASE named by its id, NAME HEAD's branch or nil, COMMITS as
`vc-git-rebase-parse-commits' reads them; or nil and an error.  Return a
stopper."
  (let* ((stop nil)
         (fail (lambda (error) (funcall callback nil error))))
    (setq stop (vc-git--async
                root (list "rev-parse" (concat base "^{commit}") (concat (or target "HEAD") "^{commit}")
                           "HEAD" "--symbolic-full-name" "HEAD")
                (vc-git--ops-then
                 fail
                 (lambda (out)
                   (let ((ends (vc-git-rebase-parse-ends (vc-git--ops-text out))))
                     (if (and target (not (equal (plist-get ends :target) (plist-get ends :head))))
                         (funcall fail (format "%s is not HEAD: only HEAD's commits are rewritten here" target))
                       (setq stop (vc-git--async
                                   root (list "merge-base" "--is-ancestor" (plist-get ends :base) (plist-get ends :head))
                                   (lambda (_out error)
                                     (if error (funcall fail (format "%s is not in HEAD's history" base))
                                       (setq stop (vc-git--rebase-list root ends callback))))))))))))
    (lambda () (funcall stop))))

(defconst vc-git--rebase-ident-format "--format=%an%n%ae%n%ad%n%B"
  "What tells a commit's rewrite: its author, author date and message.")

(defun vc-git-rebase-todo-text (todo files)
  "TODO, an interactive rebase's plan, as the text git reads: each item
\(pick ID), (edit ID), (fixup ID), (drop ID), or (message TEXT ID), the
commit before it given TEXT as its message, read from the next of FILES,
each (MESSAGE . EXPECTED), by a commit the plan runs.  It runs only while
HEAD is ID's rewrite, its author, date and message as EXPECTED holds
them; else it says so and leaves HEAD alone."
  (let ((git (shell-quote-argument vc-git-program)))
    (mapconcat (lambda (item)
                 (pcase item
                   (`(message ,_ ,id)
                    (pcase-let ((`(,message . ,expected) (pop files)))
                      (format (concat "exec if [ \"$(%s log -1 --date=raw %s HEAD)\" = \"$(cat %s)\" ]; "
                                      "then %s commit --amend --only --allow-empty --quiet --file=%s; "
                                      "else echo %s; fi\n")
                              git (shell-quote-argument vc-git--rebase-ident-format) (shell-quote-argument expected)
                              git (shell-quote-argument message)
                              (shell-quote-argument (format "New message of %s left out: HEAD is not its commit"
                                                            (substring id 0 (min 7 (length id))))))))
                   (`(,action ,id) (format "%s %s\n" action id))))
               todo "")))

(defun vc-git--rebase-expected (root ids callback)
  "Read what tells each of IDS' rewrites in ROOT (`vc-git--rebase-ident-format',
dates raw); CALLBACK gets an alist of ID to that text, or nil and an error.
Return a stopper."
  (if (null ids) (progn (funcall callback nil nil) #'ignore)
    (vc-git--async root (append (list "log" "--no-walk=unsorted" "-z" "--date=raw"
                                      (concat "--format=%H%x00" (substring vc-git--rebase-ident-format 9)))
                                ids (list "--"))
                   (vc-git--change-output
                    callback (lambda (text)
                               (let ((fields (split-string text "\0")) (pairs nil))
                                 (while (cdr fields)
                                   (push (cons (car fields) (cadr fields)) pairs)
                                   (setq fields (cddr fields)))
                                 pairs))))))

(defun vc-git--rebase-files (root todo expected)
  "Write TODO's messages and EXPECTED's text of their commits (an alist
of id to it), and the plan, to files under ROOT's own git directory, the
last ones gone first; return the plan's file."
  (let ((dir (file-name-as-directory (expand-file-name "romacs/rebase" (vc-git--status-git-dir root))))
        (coding-system-for-write 'utf-8-unix)
        (files nil))
    (when (file-directory-p dir)
      (dolist (file (directory-files dir t "\\`[^.]")) (delete-file file)))
    (make-directory dir t)
    (cl-loop for item in todo for n from 0
             when (eq (car item) 'message)
             do (let ((message (expand-file-name (format "message-%d" n) dir))
                      (expect (expand-file-name (format "expect-%d" n) dir)))
                  (write-region (nth 1 item) nil message nil 'silent)
                  (write-region (or (cdr (assoc (nth 2 item) expected)) "") nil expect nil 'silent)
                  (push (cons message expect) files)))
    (let ((plan (expand-file-name "todo" dir)))
      (write-region (vc-git-rebase-todo-text todo (nreverse files)) nil plan nil 'silent)
      plan)))

(defun vc-git--rebase-run (root base todo expected callback)
  "Rewrite ROOT's commits after BASE as TODO plans, EXPECTED telling the
rewrites the messages go to; CALLBACK gets nil or git's output.  Return
a stopper."
  (let ((plan (vc-git--rebase-files root todo expected)))
    (vc-git--ops-run root (list "-c" "rebase.missingCommitsCheck=error"
                                "rebase" "--interactive" "--no-autosquash" "--no-update-refs" base)
                     callback
                     (list (concat "GIT_SEQUENCE_EDITOR=cp " (shell-quote-argument plan))))))

(defun vc-git-ops-rebase-interactive (root base head branch todo callback)
  "Start rewriting the commits after BASE, an id, up to HEAD in ROOT as
TODO plans them (`vc-git-rebase-todo-text'), refused unless HEAD is
still HEAD on BRANCH (nil: detached) and nothing is in progress there.
The plan is copied over git's own, never edited; each new message is the
one TODO holds, given only to its commit's rewrite.  CALLBACK gets nil,
git stopped at an edit too, or git's output: conflicts too.  Return a
stopper."
  (let ((stop nil))
    (setq stop (vc-git--commit-head-check
                root head branch
                (lambda (error)
                  (cond (error (funcall callback (concat error "; plan again")))
                        ((vc-git-ops-operation root)
                         (funcall callback (format "A %s is in progress here" (vc-git-ops-operation root))))
                        (t (setq stop (vc-git--rebase-expected
                                       root (mapcar #'caddr (seq-filter (lambda (i) (eq (car i) 'message)) todo))
                                       (lambda (expected error)
                                         (if error (funcall callback error)
                                           (setq stop (condition-case err (vc-git--rebase-run root base todo expected callback)
                                                        (error (funcall callback (error-message-string err)) #'ignore))))))))))))
    (lambda () (funcall stop))))

(provide 'vc-git-rebase)
;;; vc-git-rebase.el ends here

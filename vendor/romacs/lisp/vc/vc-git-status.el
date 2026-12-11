;;; vc-git-status.el --- Git backend of the status buffer  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The status buffer's queries (vc-status.el): one `git status
;; --porcelain=v2' for the branch and the files, and beside it, at once,
;; HEAD's subject, the stashes and the commits ahead of and behind the
;; upstream; the operation in progress comes from files in the git
;; directory.  Staging, unstaging and committing run git without waiting
;; for it.  The parsers are pure.

;;; Code:

(require 'cl-lib)
(require 'vc-git)

(declare-function vc-git--log-ref "vc-git-log" (text))
(declare-function vc-git-review-main-root "vc-git-review" (root))

(defcustom vc-git-status-log-limit 50
  "The most unpushed or unpulled commits a status buffer lists."
  :type 'natnum
  :version "31.1")

(defcustom vc-git-status-recent-limit 10
  "The most recent commits a status buffer lists."
  :type 'natnum
  :version "31.1")

(defun vc-git--status-code (char)
  "The change status a porcelain v2 status CHAR names, nil for `.'."
  (pcase char
    (?. nil) (?A 'added) (?D 'deleted) (?R 'renamed) (?C 'copied) (?T 'typechange) (?U 'unmerged)
    (_ 'modified)))

(defun vc-git--status-entries (xy path old head index)
  "The status entries of a changed file PATH, XY its porcelain v2 codes:
a staged one (:section staged) when X says the index differs from HEAD,
an unstaged one when Y says the files differ from the index.  OLD is
the path PATH was renamed from; HEAD and INDEX its object names there."
  (let ((staged (vc-git--status-code (aref xy 0)))
        (unstaged (vc-git--status-code (aref xy 1))))
    (delq nil
          (list (and staged (list :section 'staged :file path :old old :status staged
                                  :old-oid (vc-git--change-oid head) :new-oid (vc-git--change-oid index)))
                (and unstaged (list :section 'unstaged :file path :status unstaged
                                    :old-oid (vc-git--change-oid index)))))))

(defun vc-git--status-header (line status)
  "STATUS, a plist, with what LINE, a porcelain v2 `# ' header, says."
  (pcase (split-string line " ")
    (`("#" "branch.oid" ,oid) (plist-put status :oid (unless (equal oid "(initial)") oid)))
    (`("#" "branch.head" ,head) (plist-put status :branch (unless (equal head "(detached)") head)))
    (`("#" "branch.upstream" ,upstream) (plist-put status :upstream upstream))
    (`("#" "branch.ab" ,ahead ,behind)
     (plist-put (plist-put status :ahead (abs (string-to-number ahead))) :behind (abs (string-to-number behind))))
    (`("#" "stash" ,count) (plist-put status :stash-count (string-to-number count)))
    (_ status)))

(defconst vc-git--status-record
  "\\`\\([12]\\) \\(..\\) \\S-+ \\S-+ \\S-+ \\S-+ \\(\\S-+\\) \\(\\S-+\\) "
  "A changed file's porcelain v2 record up to its path, or a rename's
score before it: kind, XY, the object names in HEAD and the index.")

(defun vc-git-status-parse (text)
  "TEXT, `git status --porcelain=v2 --branch --show-stash -z' output, as a
plist (:oid :branch :upstream :ahead :behind :stash-count :files).
:oid is nil on an unborn branch, :branch nil on a detached HEAD.  Each
of :files is a change-files plist with a :section, `staged',
`unstaged', `untracked' or `conflict'; a file changed in the index and
on disk has an entry in each."
  (let ((tokens (split-string text "\0" t)) (status (list :oid nil)) (files nil))
    (while tokens
      (let ((token (pop tokens)))
        (cond
         ((string-prefix-p "# " token) (setq status (vc-git--status-header token status)))
         ((string-prefix-p "? " token)
          (push (list :section 'untracked :file (substring token 2) :status 'untracked) files))
         ((string-match "\\`u \\(..\\) \\(?:\\S-+ \\)\\{8\\}" token)
          (push (list :section 'conflict :file (substring token (match-end 0)) :status 'unmerged
                      :conflict (match-string 1 token))
                files))
         ((string-match vc-git--status-record token)
          (let* ((renamed (equal (match-string 1 token) "2"))
                 (rest (substring token (match-end 0)))
                 (path (if renamed (substring rest (1+ (string-search " " rest))) rest))
                 (old (and renamed (pop tokens))))
            (setq files (append (reverse (vc-git--status-entries (match-string 2 token) path old
                                                                 (match-string 3 token) (match-string 4 token)))
                                files)))))))
    (plist-put status :files (nreverse files))))

(defun vc-git-status-parse-log (text)
  "TEXT, `git log' lines of ID US SUBJECT, as (:id ID :subject SUBJECT) plists."
  (mapcar (lambda (line)
            (pcase-let ((`(,id . ,subject) (split-string line "\x1f")))
              (list :id id :subject (string-join subject "\x1f"))))
          (split-string text "\n" t)))

(defun vc-git-status-parse-commits (text)
  "TEXT, `git log' lines of ID US SHORT US REFS US AUTHOR US TIME US SUBJECT,
as (:id :short :refs :author :time :subject) plists."
  (mapcar (lambda (line)
            (pcase-let ((`(,id ,short ,refs ,author ,time . ,subject) (split-string line "\x1f")))
              (list :id id :short short
                    :refs (mapcar #'vc-git--log-ref (split-string (or refs "") ", " t))
                    :author author
                    :time (and time (not (string-empty-p time)) (string-to-number time))
                    :subject (string-join subject "\x1f"))))
          (split-string text "\n" t)))

(defun vc-git-status-parse-stashes (text)
  "TEXT, `git stash list' lines of NAME US ID US SUBJECT, as (:name :id
:subject) plists."
  (mapcar (lambda (line)
            (pcase-let ((`(,name ,id . ,subject) (split-string line "\x1f")))
              (list :name name :id id :subject (string-join subject "\x1f"))))
          (split-string text "\n" t)))

(defun vc-git-status-parse-timed-stashes (text)
  "TEXT, `git stash list' lines of NAME US ID US TIME US SUBJECT, as
\(:name :id :time :subject) plists."
  (mapcar (lambda (line)
            (pcase-let ((`(,name ,id ,time . ,subject) (split-string line "\x1f")))
              (list :name name :id id
                    :time (and time (not (string-empty-p time)) (string-to-number time))
                    :subject (string-join subject "\x1f"))))
          (split-string text "\n" t)))

(defun vc-git-status-parse-describe (text)
  "TEXT, `git describe --tags --long' output, as (:name TAG :distance N), or nil."
  (let ((trimmed (string-trim text)))
    (when (string-match "\\`\\(.+\\)-\\([0-9]+\\)-g[0-9a-f]+\\'" trimmed)
      (list :name (match-string 1 trimmed) :distance (string-to-number (match-string 2 trimmed))))))

(defun vc-git-status-parse-numstat (text)
  "TEXT, `git diff --numstat -z' output, as a hash table from path to
\(:added N :deleted M :binary BOOL)."
  (let ((tokens (split-string text "\0"))
        (table (make-hash-table :test #'equal)))
    (while tokens
      (let ((token (pop tokens)))
        (unless (string-empty-p token)
          (pcase-let* ((`(,added ,deleted . ,rest) (split-string token "\t"))
                       (path (string-join rest "\t")))
            (when (string-empty-p path)
              (pop tokens)
              (setq path (pop tokens)))
            (when (and path (not (string-empty-p path)))
              (puthash path
                       (if (equal added "-")
                           (list :added 0 :deleted 0 :binary t)
                         (list :added (string-to-number added)
                               :deleted (string-to-number deleted) :binary nil))
                       table))))))
    table))

(defun vc-git--status-attach-stats (files unstaged staged)
  "FILES with :added, :deleted and :binary from UNSTAGED and STAGED tables."
  (mapcar (lambda (entry)
            (let* ((table (pcase (plist-get entry :section)
                            ('unstaged unstaged)
                            ('staged staged)))
                   (stat (and table (gethash (plist-get entry :file) table))))
              (if stat (append entry stat) entry)))
          files))

(defun vc-git--status-git-dir (root)
  "ROOT's own git directory: its .git, or where a linked worktree's .git
file points.  Read from files, no process."
  (let* ((dotgit (expand-file-name ".git" root))
         (link (and (file-regular-p dotgit) (vc-git--review-file dotgit))))
    (if (and link (string-prefix-p "gitdir: " link))
        (expand-file-name (substring link 8) root)
      dotgit)))

(defun vc-git-status-operation (git-dir)
  "The operation in progress in GIT-DIR, from the files git leaves there:
`rebase', `am', `merge', `cherry-pick', `revert', `bisect' or nil."
  (cl-flet ((there (name) (file-exists-p (expand-file-name name git-dir))))
    (cond ((there "rebase-merge") 'rebase)
          ((there "rebase-apply/applying") 'am)
          ((there "rebase-apply") 'rebase)
          ((there "MERGE_HEAD") 'merge)
          ((there "CHERRY_PICK_HEAD") 'cherry-pick)
          ((there "REVERT_HEAD") 'revert)
          ((there "BISECT_LOG") 'bisect))))

(defun vc-git--status-part (root args parse join index)
  "Run git ARGS in ROOT and give JOIN, at INDEX, its output read by PARSE,
or nil when git fails: no upstream, no HEAD yet.  Return a stopper."
  (vc-git--async root args
                 (lambda (out _error)
                   (funcall join index (and out (with-current-buffer out (funcall parse (buffer-string)))) nil))))

(defconst vc-git--status-commit-format "%H%x1f%h%x1f%D%x1f%aN%x1f%at%x1f%s"
  "Format of commit records read for status buffers.")

(defconst vc-git--status-queries
  ["git status" "git log (HEAD)" "git stash list" "git log (unpushed)"
   "git log (unpulled)" "git describe" "git log (upstream)" "git diff --numstat"]
  "What each of a status read's gits is called while it is waited on.")

(defun vc-git--status-fetch-stats (root files add-stop on-start done)
  "Fetch unstaged and staged numstats for FILES in ROOT.
Call ON-START when any diff starts, ADD-STOP for each stopper, and DONE
once with (UNSTAGED . STAGED) hash tables."
  (let* ((u-p (seq-some (lambda (f) (eq (plist-get f :section) 'unstaged)) files))
         (s-p (seq-some (lambda (f) (eq (plist-get f :section) 'staged)) files))
         (count (+ (if u-p 1 0) (if s-p 1 0))))
    (if (zerop count)
        (funcall done (cons nil nil))
      (let* ((unstaged nil) (staged nil) (left count) (finished nil) (local-stops nil)
             (finish (lambda (res) (unless finished (setq finished t) (funcall done res))))
             (step (lambda (which table)
                     (if (eq which 'u) (setq unstaged table) (setq staged table))
                     (when (zerop (cl-decf left)) (funcall finish (cons unstaged staged)))))
             (run (lambda (which args)
                    (let ((s (vc-git--async root args
                                            (lambda (out _err)
                                              (funcall step which (and out (with-current-buffer out
                                                                             (vc-git-status-parse-numstat (buffer-string)))))))))
                      (push s local-stops)
                      (funcall add-stop s)))))
        (funcall on-start)
        (condition-case nil
            (progn
              (when u-p (funcall run 'u '("diff" "--no-ext-diff" "--no-color" "-M" "--numstat" "-z" "--")))
              (when s-p (funcall run 's '("diff" "--no-ext-diff" "--no-color" "-M" "--cached" "--numstat" "-z" "--"))))
          (t (mapc #'funcall local-stops)
             (funcall finish (cons nil nil))))))))

(defun vc-git--status-assemble (root operation results)
  "Combine RESULTS of a status read in ROOT with OPERATION into one plist."
  (pcase-let* ((`(,status ,recent ,stashes ,unpushed ,unpulled ,tag ,upstream ,stats) results)
               (head (car recent))
               (files (vc-git--status-attach-stats (plist-get status :files) (car stats) (cdr stats)))
               (base (plist-put (copy-sequence status) :files files)))
    (append base (list :head head :subject (plist-get head :subject) :recent recent
                       :stashes stashes :unpushed unpushed :unpulled unpulled
                       :tag tag :upstream-commit (car upstream)
                       :operation operation :bisect (vc-git-ops-bisect-state root)
                       :main-root (vc-git-review-main-root root)))))

(defun vc-git--status-starters (root part on-status)
  "Return Phase 1 query starter thunks for ROOT, reporting to PART and ON-STATUS."
  (let ((fmt (concat "--format=" vc-git--status-commit-format))
        (limit (format "--max-count=%d" vc-git-status-log-limit))
        (recent-limit (format "--max-count=%d" vc-git-status-recent-limit)))
    (list (lambda () (vc-git--async root '("status" "--porcelain=v2" "--branch" "--show-stash" "-z")
                                    (vc-git--change-output on-status #'vc-git-status-parse)))
          (lambda () (vc-git--status-part root (list "log" recent-limit "--no-show-signature" "--decorate=full" fmt "HEAD" "--")
                                          #'vc-git-status-parse-commits part 1))
          (lambda () (vc-git--status-part root '("stash" "list" "--format=%gd%x1f%H%x1f%at%x1f%s")
                                          #'vc-git-status-parse-timed-stashes part 2))
          (lambda () (vc-git--status-part root (list "log" limit "--no-show-signature" "--decorate=full" fmt "@{upstream}..HEAD" "--")
                                          #'vc-git-status-parse-commits part 3))
          (lambda () (vc-git--status-part root (list "log" limit "--no-show-signature" "--decorate=full" fmt "HEAD..@{upstream}" "--")
                                          #'vc-git-status-parse-commits part 4))
          (lambda () (vc-git--status-part root '("describe" "--tags" "--long" "HEAD")
                                          #'vc-git-status-parse-describe part 5))
          (lambda () (vc-git--status-part root (list "log" "-1" "--no-show-signature" "--decorate=full" fmt "@{upstream}" "--")
                                          #'vc-git-status-parse-commits part 6)))))

(defun vc-git-status (root waiting callback)
  "Start reading ROOT's status; return a function that stops it.
CALLBACK gets a plist and nil, or nil and an error: the plist of
`vc-git-status-parse' with per-file numstats, :head, :subject, :recent,
:stashes, :unpushed, :unpulled, :tag, :upstream-commit, :operation,
:bisect and :main-root.  WAITING, nil or a function, gets the names of
the gits still running (`vc-git--status-queries')."
  (let* ((operation (vc-git-status-operation (vc-git--status-git-dir root)))
         (left (number-sequence 0 6))
         (stops nil)
         (stopped nil)
         (said (lambda ()
                 (when waiting
                   (funcall waiting (mapcar (lambda (i) (aref vc-git--status-queries i)) left)))))
         (join (vc-git--change-join
                8 (lambda (results error)
                    (funcall callback (and results (vc-git--status-assemble root operation results)) error))))
         (part (lambda (index value error)
                 (setq left (delq index left))
                 (when left (funcall said))
                 (funcall join index value error)))
         (on-status (lambda (value error)
                      (funcall part 0 value error)
                      (if (or error stopped (null value))
                          (funcall join 7 (cons nil nil) nil)
                        (vc-git--status-fetch-stats
                         root (plist-get value :files) (lambda (stop) (push stop stops))
                         (lambda () (push 7 left) (funcall said))
                         (lambda (stats) (funcall part 7 stats nil)))))))
    (condition-case failure
        (dolist (start (vc-git--status-starters root part on-status))
          (push (funcall start) stops))
      (t (setq stopped t waiting nil callback #'ignore)
         (mapc #'funcall stops)
         (signal (car failure) (cdr failure))))
    (funcall said)
    (lambda () (setq stopped t) (mapc #'funcall stops))))

(defun vc-git--status-run (root args callback &optional input)
  "Run git ARGS in ROOT, INPUT on its standard input; CALLBACK gets nil or
git's error.  Return a stopper."
  (vc-git--async root args (lambda (_out error) (funcall callback error)) :input input))

(defun vc-git--paths (files)
  "FILES as git reads paths on its standard input: each ended by a NUL."
  (mapconcat (lambda (file) (concat file "\0")) files ""))

(defun vc-git-stage (root files callback)
  "Start staging FILES of ROOT, a list of paths, as they are on disk, new
and deleted ones too; nothing else.  CALLBACK gets nil or an error.
Return a stopper."
  (vc-git--status-run root '("add" "-A" "--pathspec-from-file=-" "--pathspec-file-nul") callback
                      (vc-git--paths files)))

(defun vc-git-unstage (root files callback)
  "Start taking FILES of ROOT, a list of paths, out of the index back to
HEAD (out of it on an unborn branch); nothing else.  CALLBACK gets nil
or an error.  Return a stopper."
  (vc-git--status-run root '("reset" "-q" "--pathspec-from-file=-" "--pathspec-file-nul") callback
                      (vc-git--paths files)))

(defun vc-git-untracked-files (root directory callback)
  "Start listing the untracked files of ROOT under DIRECTORY, each one,
ignored ones left out.  CALLBACK gets the paths and nil, or nil and an
error.  Return a stopper."
  (vc-git--async root (list "ls-files" "-z" "--others" "--exclude-standard" "--" directory)
                 (vc-git--change-output callback (lambda (text) (split-string text "\0" t)))))

(defun vc-git-commit-message (root revision callback)
  "Start reading REVISION's message in ROOT; CALLBACK gets it and nil, or
nil and an error.  Return a stopper."
  (vc-git--async root (list "log" "-1" "--format=%B" revision "--")
                 (vc-git--change-output callback #'string-trim-right)))

(defun vc-git--commit-head-check (root head branch then)
  "Call THEN with nil when ROOT's HEAD is HEAD and on BRANCH (nil for a
detached HEAD), the branch compared by its full ref, else with why not.
Return a stopper."
  (vc-git--async root '("rev-parse" "HEAD" "--symbolic-full-name" "HEAD")
                 (lambda (out error)
                   (funcall then
                            (or error
                                (pcase (with-current-buffer out (split-string (buffer-string) "\n" t))
                                  (`(,id ,name)
                                   (unless (and (equal id head) (equal name (if branch (concat "refs/heads/" branch) "HEAD")))
                                     (format "HEAD moved since: it is %s on %s now"
                                             (substring id 0 7) (string-remove-prefix "refs/heads/" name))))
                                  (_ "HEAD could not be read")))))))

(cl-defun vc-git-commit (root message callback &key amend reword extend fixup squash head branch)
  "Start committing the index of ROOT with MESSAGE; return a stopper.
AMEND rewrites HEAD with the index and MESSAGE; REWORD only HEAD's
message; EXTEND adds the index to HEAD, its message kept; FIXUP or
SQUASH, a revision, commits the index to be folded into it later.  With
HEAD, an object name, git runs only while HEAD is still it, on BRANCH.
Git signs as configured, through the agent's graphical pinentry, and
never waits on an editor.  CALLBACK gets nil, or git's error output."
  (if head
      (let ((stop nil))
        (setq stop (vc-git--commit-head-check
                    root head branch
                    (lambda (error)
                      (if error (funcall callback error)
                        (setq stop (vc-git-commit root message callback :amend amend :reword reword
                                                  :extend extend :fixup fixup :squash squash))))))
        (lambda () (funcall stop)))
    (vc-git--commit-run root message callback amend reword extend fixup squash)))

(defun vc-git--commit-run (root message callback amend reword extend fixup squash)
  "Run the commit of `vc-git-commit' in ROOT with MESSAGE, its CALLBACK and
keys AMEND, REWORD, EXTEND, FIXUP and SQUASH."
  (let ((process-environment (cons "GIT_EDITOR=true" process-environment)))
    (vc-git--status-run root
                        (append '("commit")
                                (cond (fixup (list (concat "--fixup=" fixup) "--no-edit"))
                                      (squash (list (concat "--squash=" squash) "--no-edit"))
                                      (extend '("--amend" "--no-edit"))
                                      (reword '("--amend" "--only" "-F" "-"))
                                      (amend '("--amend" "-F" "-"))
                                      (t '("-F" "-"))))
                        callback
                        (and (not (or fixup squash extend)) message))))

(provide 'vc-git-status)
;;; vc-git-status.el ends here

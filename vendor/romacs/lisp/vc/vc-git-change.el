;;; vc-git-change.el --- Git backend of the change view  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; The backend of vc-change.el.  A change compares BASE with TARGET in the
;; worktree ROOT, each a revision, `:index' or `:worktree', BASE nil the
;; empty tree.  Every call runs git without waiting for it and returns a
;; function that stops it; its callback gets git's output.

;;; Code:

(require 'cl-lib)
(require 'vc-git)

(defconst vc-git--change-diff '("diff" "--no-ext-diff" "--no-color" "-M" "--src-prefix=a/" "--dst-prefix=b/")
  "The diff command every change runs, whatever the user's configuration.")

(defun vc-git--drain (pipe)
  "Read what is left of PIPE, a process's standard error, then close it."
  (let ((tries 40))
    (while (and (process-live-p pipe) (> tries 0) (accept-process-output pipe 0.05 nil t))
      (cl-decf tries)))
  (when (process-live-p pipe) (delete-process pipe)))

(defun vc-git--async-done (process out err callback okstatus &optional pipe)
  "PROCESS ended: give CALLBACK its output OUT, or the error in ERR, its
standard error's buffer, whole once PIPE, its standard error, is read."
  (when pipe (vc-git--drain pipe))
  (unwind-protect
      (if (and (eq (process-status process) 'exit)
               (memq (process-exit-status process) (or okstatus '(0))))
          (funcall callback out nil)
        ;; Git says some failures, as "nothing to commit", on its output.
        (funcall callback nil
                 (or (seq-some (lambda (buffer)
                                 (when (buffer-live-p buffer)
                                   (let ((text (string-trim (with-current-buffer buffer (buffer-string)))))
                                     (unless (string-empty-p text) text))))
                               (list err out))
                     (format "git ended: %s %s" (process-status process) (process-exit-status process)))))
    (let ((kill-buffer-query-functions nil))
      (mapc #'kill-buffer (seq-filter #'buffer-live-p (list out err))))))

(cl-defun vc-git--async (root args callback &key input okstatus (coding 'utf-8-unix) filter)
  "Run git with ARGS in ROOT, INPUT on its standard input; return a stopper.
INPUT is a string, or a buffer whose whole text, narrowed or not, is
sent before this returns.  CALLBACK gets the output buffer and nil when
git exits with a status in OKSTATUS (default 0), else nil and git's
error; the buffer dies after.  Output is decoded with CODING.  With
FILTER, a process filter, the output goes to it as it comes instead of
to the buffer.  The returned function stops git.  When git cannot start
or starting it is quit, this signals, nothing of it left behind."
  (let* ((default-directory (file-name-as-directory root))
         ;; Paths are paths, never pathspec patterns: `[id].tsx' is not `i.tsx'.
         (process-environment (append '("GIT_OPTIONAL_LOCKS=0" "GIT_LITERAL_PATHSPECS=1") process-environment))
         (out (generate-new-buffer " *vc-git-change*" t))
         (err (generate-new-buffer " *vc-git-change-error*" t))
         (stderr nil) (process nil))
    (condition-case failure
        (progn
          ;; A pipe of its own, so no "Process ... finished" lands in its text.
          (setq stderr (make-pipe-process :name "vc-git-change-error" :buffer err :noquery t
                                          :coding coding :sentinel #'ignore)
                process (make-process
                         :name "vc-git-change" :buffer out :stderr stderr :noquery t
                         :connection-type 'pipe :coding coding
                         :command (append (list vc-git-program "--no-pager" "-c" "core.quotepath=false") args)
                         :sentinel (lambda (process _)
                                     (unless (process-live-p process)
                                       (vc-git--async-done process out err callback okstatus stderr)))))
          ;; Set before any output is read: none is until this returns.
          (when filter (set-process-filter process filter))
          (when input
            (if (bufferp input)
                (with-current-buffer input
                  (save-restriction (widen) (process-send-region process (point-min) (point-max))))
              (process-send-string process input))
            (process-send-eof process)))
      (t
       (dolist (p (list process stderr)) (when (processp p) (set-process-sentinel p #'ignore) (delete-process p)))
       (let ((kill-buffer-query-functions nil)) (mapc #'kill-buffer (seq-filter #'buffer-live-p (list out err))))
       (signal (car failure) (cdr failure))))
    (lambda ()
      (when (process-live-p process) (delete-process process))
      (when (process-live-p stderr) (delete-process stderr)))))

(defun vc-git--change-rank (endpoint)
  "How far from the commits ENDPOINT is: a revision 0, the index 1, the files 2."
  (pcase endpoint (:worktree 2) (:index 1) (_ 0)))

(defun vc-git--change-args (base target)
  "The arguments after `git diff' comparing BASE with TARGET."
  (let* ((reverse (> (vc-git--change-rank base) (vc-git--change-rank target)))
         (from (or (if reverse target base) vc-git--empty-tree))
         (to (if reverse base target)))
    (append (and reverse '("-R"))
            (pcase (cons from to)
              (`(:index . :worktree) nil)
              (`(,(pred stringp) . :worktree) (list from))
              (`(,(pred stringp) . :index) (list "--cached" from))
              (`(,(pred stringp) . ,(pred stringp)) (list from to))
              (_ (error "Nothing to compare: %S with %S" base target))))))

(defun vc-git--change-status (letter)
  "The change status a --raw status LETTER names."
  (pcase letter
    (?A 'added) (?C 'copied) (?D 'deleted) (?R 'renamed) (?T 'typechange) (?U 'unmerged)
    (_ 'modified)))

(defun vc-git--change-oid (oid)
  "OID, or nil for git's all-zero name of no object."
  (unless (string-match-p "\\`0*\\'" oid) oid))

(defun vc-git--change-records (output)
  "OUTPUT of `git diff --raw --numstat -z' as change-files plists.
The raw records come first, then the numstat ones in the same order."
  (let ((tokens (split-string output "\0")) raws stats)
    (while tokens
      (let ((token (pop tokens)))
        (cond
         ((string-empty-p token))
         ((string-prefix-p ":" token)
          (let* ((fields (split-string (substring token 1) " "))
                 (status (vc-git--change-status (aref (nth 4 fields) 0)))
                 (paths (if (memq status '(renamed copied)) (list (pop tokens) (pop tokens)) (list (pop tokens)))))
            (push (list :file (car (last paths)) :old (and (cdr paths) (car paths)) :status status
                        :old-oid (vc-git--change-oid (nth 2 fields)) :new-oid (vc-git--change-oid (nth 3 fields)))
                  raws)))
         (t
          (pcase-let ((`(,added ,deleted ,path) (split-string token "\t")))
            (when (string-empty-p path) (pop tokens) (pop tokens))
            (push (if (equal added "-") (list :added 0 :deleted 0 :binary t)
                    (list :added (string-to-number added) :deleted (string-to-number deleted) :binary nil))
                  stats))))))
    (cl-mapcar (lambda (raw stat) (append raw stat))
               (nreverse raws) (append (nreverse stats) (make-list (length raws) nil)))))

(defun vc-git--change-untracked (output)
  "OUTPUT of `git ls-files -z --others' as change-files plists."
  (mapcar (lambda (file) (list :file file :status 'untracked :added nil :deleted nil :binary nil))
          (split-string output "\0" t)))

(defun vc-git--change-join (count callback)
  "A function of (INDEX VALUE ERROR) calling CALLBACK once COUNT values came.
CALLBACK gets the values in INDEX order and nil, or nil and the first error."
  ;; Not `values': a session makes it special, and a special variable is
  ;; never captured, so the function would see the global one.
  (let ((results (make-list count nil)) (left count) (failed nil))
    (lambda (index value error)
      (setf (nth index results) value)
      (setq failed (or failed error) left (1- left))
      (when (= left 0)
        (if failed (funcall callback nil failed) (funcall callback results nil))))))

(defun vc-git--change-output (callback parse)
  "A git callback giving CALLBACK its output read by PARSE, or the error."
  (lambda (out error)
    (funcall callback (and out (with-current-buffer out (funcall parse (buffer-string)))) error)))

(defun vc-git-change-files (root base target callback)
  "Start listing the files changed from BASE to TARGET in ROOT; return a stopper.
CALLBACK gets a list of (:file :old :status :added :deleted :binary
:old-oid :new-oid) plists and nil, or nil and an error.  For a TARGET of
`:worktree' the untracked files come too, from a second git."
  (let* ((untracked (and (eq target :worktree) (not (eq base :worktree))))
         (join (vc-git--change-join (if untracked 2 1)
                                    (lambda (lists error) (funcall callback (apply #'append lists) error))))
         (stops (list (vc-git--async
                       root (append vc-git--change-diff '("--raw" "--numstat" "-z" "--no-abbrev")
                                    (vc-git--change-args base target) '("--"))
                       (vc-git--change-output (lambda (v e) (funcall join 0 v e)) #'vc-git--change-records)))))
    (when untracked
      (push (vc-git--async root '("ls-files" "-z" "--others" "--exclude-standard")
                           (vc-git--change-output (lambda (v e) (funcall join 1 v e)) #'vc-git--change-untracked))
            stops))
    (lambda () (mapc #'funcall stops))))

(defun vc-git--change-only (file callback)
  "A git callback giving CALLBACK its output narrowed to FILE's patch, or
an error when FILE has none in it: never another file's patch."
  (lambda (out error)
    (let ((span (and out (with-current-buffer out (cdr (assoc file (vc-git--patch-spans)))))))
      (cond (error (funcall callback nil error))
            ((null span) (funcall callback nil (format "%s is not in this change; refresh the view" file)))
            (t (with-current-buffer out (narrow-to-region (car span) (cdr span)))
               (funcall callback out nil))))))

(defun vc-git-change-patch (root base target entry callback &optional full)
  "Start the patch of ENTRY, a change-files plist, from BASE to TARGET in ROOT.
CALLBACK gets the buffer holding the patch, live while it runs, and nil,
or nil and an error.  With FULL, the patch applies whole: binary
contents too.  Return a function that stops git."
  (let* ((file (plist-get entry :file))
         (diff (append vc-git--change-diff (and full '("--binary"))))
         (callback (vc-git--change-only file callback)))
    (if (eq (plist-get entry :status) 'untracked)
        (vc-git--async root (append (list (car diff) "--no-index") (cdr diff) (list "--" null-device file))
                       callback :okstatus '(0 1))
      (vc-git--async root (append diff (vc-git--change-args base target)
                                  (list "--") (delq nil (list (plist-get entry :old) file)))
                     callback))))

(defun vc-git-change-patches (root base target callback)
  "Start every file's patch from BASE to TARGET in ROOT, in one git.
CALLBACK gets the buffer holding them, live while it runs, an alist of
\(FILE START . END) each file's patch in it, and nil; or nil, nil and an
error.  Untracked files are not in it.  Return a function that stops git."
  (vc-git--async root (append vc-git--change-diff (vc-git--change-args base target) '("--"))
                 (lambda (out error)
                   (funcall callback out (and out (with-current-buffer out (vc-git--patch-spans))) error))))

(defun vc-git--patch-path (text prefix)
  "The path in TEXT, a patch header's path field, without PREFIX (a/ or b/)."
  (let* ((text (string-trim-right text "\t"))
         (path (if (string-prefix-p "\"" text)
                   (let ((read (read text)))
                     ;; Octal escapes read as bytes; other text is decoded already.
                     (if (multibyte-string-p read) read (decode-coding-string read 'utf-8)))
                 text)))
    (if (string-prefix-p prefix path) (substring path (length prefix)) path)))

(defun vc-git--patch-file (start end)
  "The file the patch between START and END is of, from its header lines."
  (save-excursion
    (goto-char start)
    (let ((header-end (save-excursion (if (re-search-forward "^@@" end t) (match-beginning 0) end))))
      (cond
       ((re-search-forward "^\\(?:rename\\|copy\\) to \\(.*\\)$" header-end t)
        (vc-git--patch-path (match-string 1) ""))
       ((re-search-forward "^\\+\\+\\+ \\(\\(?:\"b/\\|b/\\).*\\)$" header-end t)
        (vc-git--patch-path (match-string 1) "b/"))
       ((re-search-forward "^--- \\(\\(?:\"a/\\|a/\\).*\\)$" header-end t)
        (vc-git--patch-path (match-string 1) "a/"))
       ((progn (goto-char start) (looking-at "diff --git \\(.*\\)$"))
        (let ((both (match-string 1)))
          (if (string-suffix-p "\"" both)
              (vc-git--patch-path (substring both (1+ (string-match " \"b/" both))) "b/")
            (vc-git--patch-path (substring both (/ (+ (length both) 1) 2)) "b/"))))))))

(defun vc-git--patch-spans ()
  "Each file's patch in this buffer of `git diff' output: (FILE START . END).
A file in two patches in a row, as a type change is, spans both."
  (save-excursion
    (goto-char (point-min))
    (let ((starts nil) (spans nil))
      (while (re-search-forward "^diff --git " nil t)
        (push (match-beginning 0) starts))
      (setq starts (nreverse starts))
      (while starts
        (let* ((start (pop starts)) (end (or (car starts) (point-max)))
               (file (vc-git--patch-file start end)))
          (if (equal file (caar spans))
              (setcdr (cdar spans) end)
            (push (cons file (cons start end)) spans))))
      (nreverse spans))))

(defun vc-git-change-merge-base (root a b callback)
  "Start finding the best common ancestor of A and B in ROOT; return a stopper.
CALLBACK gets its full name and nil, or nil and an error."
  (vc-git--async root (list "merge-base" a b)
                 (vc-git--change-output callback #'string-trim)))

(defun vc-git-change-resolve (root revisions callback)
  "Start naming REVISIONS in ROOT by their full object names; return a stopper.
CALLBACK gets the names in order, nil for a revision there is none of
\(the parent of a root commit), and nil; or nil and an error."
  (vc-git--async root '("cat-file" "--batch-check=%(objectname)")
                 (vc-git--change-output
                  callback (lambda (text)
                             (mapcar (lambda (line) (unless (string-suffix-p " missing" line) line))
                                     (split-string text "\n" t))))
                 :input (mapconcat (lambda (rev) (concat rev "\n")) revisions "")))

(defun vc-git-change-parent (root revision callback)
  "Start naming REVISION and its first parent in ROOT; return a stopper.
CALLBACK gets (ID PARENT), PARENT nil for a root commit, and nil; or nil
and an error."
  (vc-git-change-resolve root (list revision (concat revision "^")) callback))

(defun vc-git-change-head-revision ()
  "The revision the worktree's files were checked out from: HEAD."
  "HEAD")

(defun vc-git-change-revisions (root callback)
  "Start listing the revision names of ROOT for prompts; return a stopper.
CALLBACK gets HEAD, then its branches, tags and remote refs, most
recently committed first, and nil; or nil and an error."
  (vc-git--async root '("for-each-ref" "--sort=-committerdate" "--format=%(refname:short)"
                        "refs/heads" "refs/tags" "refs/remotes")
                 (vc-git--change-output callback (lambda (text) (cons "HEAD" (split-string text "\n" t))))))

(cl-defun vc-git-apply-patch (root patch-buffer callback &key reverse cached index)
  "Start applying the patch in PATCH-BUFFER to ROOT's working tree; return a
stopper.  REVERSE takes it back out; CACHED applies it to the index
instead, INDEX to both.  PATCH-BUFFER is read before this returns.
CALLBACK gets nil, or git's error when the patch does not apply."
  (vc-git--async root (append '("apply" "--whitespace=nowarn")
                              (and reverse '("--reverse")) (and cached '("--cached")) (and index '("--index")))
                 (lambda (_out error) (funcall callback error))
                 :input patch-buffer))

(defun vc-git-change-file-content (root endpoint file callback)
  "Start reading FILE as ENDPOINT, a revision or `:index', has it in ROOT.
CALLBACK gets the buffer holding it, live while it runs, and nil, or nil
and an error.  Return a function that stops git."
  (vc-git--async root (list "cat-file" "blob" (concat (if (eq endpoint :index) "" endpoint) ":" file))
                 callback :coding 'undecided))

(provide 'vc-git-change)
;;; vc-git-change.el ends here

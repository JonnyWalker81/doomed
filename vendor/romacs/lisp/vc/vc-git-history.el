;;; vc-git-history.el --- Git backend of region and function history  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Async `git log -L' backend for `vc-region-history.el'.
;; Adjusts working-tree line ranges against `git diff --unified=0 HEAD'
;; asynchronously, then streams NUL-framed commit metadata and focused
;; patches from `git log -L<from>,<to>:<file>' or `-L:<func>:<file>'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'vc-git)

(defconst vc-git--history-record-sep "\x1e\x00"
  "Unambiguous record separator starting each commit in `git log -L'.")

(defconst vc-git--history-format
  "%x1e%x00%H%x00%h%x00%P%x00%D%x00%aN%x00%aE%x00%at%x00%s%x00%b%x00"
  "NUL-separated commit metadata fields preceding each `-L' patch.")

;;;; Pure line-range adjustment

(defconst vc-git--history-hunk-re
  "^@@ -\\([0-9]+\\)\\(?:,\\([0-9]+\\)\\)? \\+\\([0-9]+\\)\\(?:,\\([0-9]+\\)\\)? @@"
  "Regexp matching a unified diff hunk header (including omitted `,1').")

(defun vc-git--adjust-one-line (line hunks is-end)
  "Map working-tree LINE to its corresponding HEAD line given HUNKS.
HUNKS is a list of (HEADNO HEADCNT CURNO CURCNT).  When IS-END is
non-nil, a line inside a modified hunk maps to the hunk's end in HEAD."
  (let ((delta 0)
        (mapped nil))
    (dolist (h hunks)
      (unless mapped
        (pcase-let ((`(,headno ,headcnt ,curno ,curcnt) h))
          (cond
           ((if (= curcnt 0) (<= line curno) (< line curno))
            (setq mapped (- line delta)))
           ((and (> curcnt 0) (< line (+ curno curcnt)))
            (setq mapped (if is-end
                             (max 1 (+ headno (max 0 (1- headcnt))))
                           (max 1 headno))))
           (t
            (setq delta (+ delta (- curcnt headcnt))))))))
    (max 1 (or mapped (- line delta)))))

(defun vc-git--history-diff-hunks (diff-text)
  "Extract (HEADNO HEADCNT CURNO CURCNT) tuples from DIFF-TEXT."
  (let ((start 0)
        (hunks nil))
    (while (string-match vc-git--history-hunk-re diff-text start)
      (push (list (string-to-number (match-string 1 diff-text))
                  (if (match-string 2 diff-text) (string-to-number (match-string 2 diff-text)) 1)
                  (string-to-number (match-string 3 diff-text))
                  (if (match-string 4 diff-text) (string-to-number (match-string 4 diff-text)) 1))
            hunks)
      (setq start (match-end 0)))
    (nreverse hunks)))

(defun vc-git--adjust-line-range (diff-text lfrom lto)
  "Adjust working-tree line range LFROM..LTO against DIFF-TEXT to HEAD lines.
Return (HEAD-FROM . HEAD-TO), clamped so 1 <= HEAD-FROM <= HEAD-TO."
  (let* ((hunks (vc-git--history-diff-hunks (or diff-text "")))
         (from (vc-git--adjust-one-line lfrom hunks nil))
         (to (max from (vc-git--adjust-one-line lto hunks t))))
    (cons from to)))

;;;; Pure commit-record parser

(defun vc-git--history-diff-file (diff fallback)
  "Extract the file path from DIFF header lines, or return FALLBACK."
  (cond
   ((string-match "^\\+\\+\\+ b/\\(.+\\)$" diff) (match-string 1 diff))
   ((string-match "^--- a/\\(.+\\)$" diff) (match-string 1 diff))
   (t fallback)))

(defun vc-git--history-diff-counts (diff)
  "Count (ADDED . DELETED) patch lines inside DIFF's hunks."
  (let ((added 0) (deleted 0) (in-hunk nil))
    (dolist (line (split-string diff "\n"))
      (cond
       ((string-prefix-p "@@ " line) (setq in-hunk t))
       ((string-prefix-p "diff --git " line) (setq in-hunk nil))
       ((not in-hunk))
       ((and (string-prefix-p "+" line) (not (string-prefix-p "+++ " line)))
        (cl-incf added))
       ((and (string-prefix-p "-" line) (not (string-prefix-p "--- " line)))
        (cl-incf deleted))))
    (cons added deleted)))

(defun vc-git--history-parse-record (record fallback-file)
  "Parse one `-L' RECORD (after `vc-git--history-record-sep') into a plist.
FALLBACK-FILE is used when the patch header carries no file path."
  (pcase-let* ((`(,id ,short ,parents ,refs ,author ,email ,time ,subject ,body . ,diff-parts)
                (split-string record "\0"))
               (diff (string-trim (string-join diff-parts "\0")))
               (file (vc-git--history-diff-file diff fallback-file))
               (`(,added . ,deleted) (vc-git--history-diff-counts diff)))
    (list :id id
          :short short
          :parents (split-string (or parents "") " " t)
          :refs (mapcar #'vc-git--log-ref (split-string (or refs "") ", " t))
          :author (or author "")
          :email (or email "")
          :time (and time (not (string-empty-p time)) (string-to-number time))
          :subject (or subject "")
          :body (string-trim (or body ""))
          :file file
          :added added
          :deleted deleted
          :diff diff)))

(defun vc-git--history-split-stream (text)
  "Split accumulated stream TEXT into (COMPLETE-RECORDS . REMAINDER).
Each complete record excludes the leading `vc-git--history-record-sep'."
  (let ((parts (split-string text vc-git--history-record-sep)))
    (if (null (cdr parts))
        (cons nil text)
      (let* ((tail (car (last parts)))
             (middle (cdr (nbutlast parts))))
        (cons middle (concat vc-git--history-record-sep tail))))))

;;;; Async runner

(defun vc-git--history-arg (file spec)
  "Build the git `-L' argument for FILE and SPEC.
SPEC is `(:lines FROM . TO)' or `(:function NAME)'."
  (pcase spec
    (`(:lines ,from . ,to) (format "-L%d,%d:%s" from to file))
    (`(:function ,name) (format "-L:%s:%s" name file))
    (_ (error "Invalid region history spec: %S" spec))))

(defun vc-git--history-run-log (root file spec on-commit on-done)
  "Stream `git log -L' for FILE and SPEC in ROOT; return a stopper."
  (let ((rest ""))
    (vc-git--async
     root
     (list "log" "--no-color" "--no-show-signature" "--decorate=full"
           (concat "--format=" vc-git--history-format)
           (vc-git--history-arg file spec))
     (lambda (_out error)
       (when (and (not error) (string-prefix-p vc-git--history-record-sep rest))
         (let ((tail (substring rest (length vc-git--history-record-sep))))
           (unless (string-empty-p (string-trim tail))
             (funcall on-commit (vc-git--history-parse-record tail file)))))
       (funcall on-done error))
     :filter (lambda (_proc text)
               (pcase-let ((`(,records . ,left)
                            (vc-git--history-split-stream (concat rest text))))
                 (setq rest left)
                 (dolist (rec records)
                   (unless (string-empty-p (string-trim rec))
                     (funcall on-commit (vc-git--history-parse-record rec file)))))))))

(defun vc-git-region-history-stream (root file spec on-commit on-done)
  "Stream region or function history of FILE in ROOT for SPEC; return a stopper.
SPEC is `(:lines FROM . TO)' (adjusted against local working-tree edits)
or `(:function NAME)'.  ON-COMMIT receives each commit plist as it arrives;
ON-DONE receives nil or an error string when finished."
  (let ((current-stop nil)
        (cancelled nil))
    (pcase spec
      (`(:lines ,lfrom . ,lto)
       (setq current-stop
             (vc-git--async
              root (list "diff" "--no-ext-diff" "--no-color" "--unified=0" "HEAD" "--" file)
              (lambda (out error)
                (unless cancelled
                  (let* ((diff-text (and out (not error) (with-current-buffer out (buffer-string))))
                         (adj (vc-git--adjust-line-range diff-text lfrom lto)))
                    (setq current-stop
                          (vc-git--history-run-log root file (cons :lines adj) on-commit on-done))))))))
      (_
       (setq current-stop (vc-git--history-run-log root file spec on-commit on-done))))
    (lambda ()
      (setq cancelled t)
      (when (functionp current-stop) (funcall current-stop)))))

(provide 'vc-git-history)
;;; vc-git-history.el ends here

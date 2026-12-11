;;; romacs-remote-io.el --- Streaming remote file I/O and Dired listings -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Zero-temp-file `insert-file-contents' and `write-region', single-RPC Dired
;; `insert-directory', remote-side copy/rename, and `file-local-copy'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)

(declare-function romacs--remote-read-file "remote.rs" (filename &optional offset max-bytes))
(declare-function romacs--remote-read-file-text "remote.rs" (filename &optional offset max-bytes try-utf8))
(declare-function romacs--remote-write-file "remote.rs" (filename bytes &optional offset append atomic mode))
(declare-function romacs--remote-read-dir "remote.rs" (filename &optional with-attrs id-format))
(declare-function romacs--remote-stat "remote.rs" (filename &optional follow id-format))
(declare-function romacs--remote-copy "remote.rs" (from to &optional replace preserve-time))
(declare-function romacs--remote-rename "remote.rs" (from to &optional replace))
(declare-function romacs--remote-mkdir "remote.rs" (filename &optional parents mode))
(declare-function romacs--remote-delete "remote.rs" (filename &optional recursive is-dir))
(declare-function romacs--remote-file-p "remote.rs" (filename))
(declare-function romacs--remote-parse "remote.rs" (filename))

(defun romacs-remote--decode-bytes (bytes filename)
  "Decode unibyte BYTES for FILENAME using Emacs coding settings."
  (let ((coding (or coding-system-for-read
                    (car (find-operation-coding-system 'insert-file-contents filename))
                    'utf-8-unix)))
    (if (or (eq coding 'no-conversion) (eq coding 'raw-text) (not enable-multibyte-characters))
        (cons bytes coding)
      (cons (decode-coding-string bytes coding) coding))))

(defun romacs-remote--insert-file-contents (filename &optional visit beg end replace)
  "Stream remote FILENAME directly into the current buffer without temp files."
  (barf-if-buffer-read-only)
  (let* ((expanded (expand-file-name filename))
         (offset (or beg 0))
         (max-bytes (and end (- end offset)))
         (want-utf8 (and enable-multibyte-characters
                         (memq coding-system-for-read '(nil utf-8 utf-8-unix undecided))))
         (res (romacs--remote-read-file-text expanded offset max-bytes want-utf8))
         (raw (nth 0 res))
         (mtime (nth 2 res))
         (is-utf8 (nth 3 res))
         (decoded-pair (if is-utf8 (cons raw 'utf-8-unix) (romacs-remote--decode-bytes raw expanded)))
         (text (car decoded-pair))
         (coding (cdr decoded-pair))
         (inserted 0))
    (if replace
        (progn
          (delete-region (point-min) (point-max))
          (insert text)
          (setq inserted (length text)))
      (let ((start (point)))
        (insert text)
        (setq inserted (- (point) start))
        (goto-char start)))
    (setq last-coding-system-used coding)
    (when visit
      (setq buffer-file-name expanded)
      (set-visited-file-modtime mtime)
      (set-buffer-modified-p nil)
      (setq buffer-file-coding-system coding))
    (list expanded inserted)))

(defun romacs-remote--encode-region (start end filename)
  "Encode region START..END (or string START) for remote FILENAME."
  (let* ((raw (cond ((stringp start) start)
                    ((null start) (buffer-substring-no-properties (point-min) (point-max)))
                    (t (buffer-substring-no-properties start end))))
         (coding (or coding-system-for-write
                     buffer-file-coding-system
                     (cdr (find-operation-coding-system 'write-region filename))
                     'utf-8-unix)))
    (setq last-coding-system-used coding)
    (if (multibyte-string-p raw)
        (encode-coding-string raw coding)
      raw)))

(defun romacs-remote--write-region (start end filename &optional append visit _lockname mustbenew)
  "Stream buffer region START..END directly to remote FILENAME."
  (let* ((expanded (expand-file-name filename))
         (offset (and (integerp append) append))
         (append-flag (and append (not (integerp append)))))
    (when (and mustbenew (not (eq mustbenew 'excl)) (file-exists-p expanded))
      (unless (y-or-n-p (format "File %s exists; overwrite? " expanded))
        (signal 'file-already-exists (list "File exists" expanded))))
    (when (and (eq mustbenew 'excl) (file-exists-p expanded))
      (signal 'file-already-exists (list "File exists" expanded)))
    (let* ((bytes (romacs-remote--encode-region start end expanded))
           (res (romacs--remote-write-file expanded bytes offset append-flag (and (not append) (null offset))))
           (attr (cdr res)))
      (when (or (eq visit t) (stringp visit))
        (setq buffer-file-name (if (stringp visit) visit expanded))
        (when attr (set-visited-file-modtime (file-attribute-modification-time attr)))
        (set-buffer-modified-p nil))
      (unless (or (eq visit 'silent) (and (not (eq visit t)) (not (null visit))))
        (message "Wrote %s" expanded))
      nil)))

(defun romacs-remote--format-dired-time (mtime)
  "Format MTIME as a compact ls-style timestamp string."
  (format-time-string "%Y-%m-%d %H:%M" mtime))

(defun romacs-remote--insert-dired-entry (name attr)
  "Insert one formatted Dired line for NAME with `file-attributes' ATTR."
  (let* ((ftype (nth 0 attr))
         (nlinks (or (nth 1 attr) 1))
         (uid (format "%s" (or (nth 2 attr) "?")))
         (gid (format "%s" (or (nth 3 attr) "?")))
         (mtime (romacs-remote--format-dired-time (nth 5 attr)))
         (size (or (nth 7 attr) 0))
         (modes (or (nth 8 attr) "----------")))
    (insert (format "  %s %3d %-8s %-8s %8d %s " modes nlinks uid gid size mtime))
    (let ((beg (point)))
      (insert name)
      (put-text-property beg (point) 'dired-filename t))
    (when (stringp ftype)
      (insert " -> " ftype))
    (insert "\n")))

(defun romacs-remote--insert-directory (filename _switches &optional _wildcard full-directory-p)
  "Handle `insert-directory' via a single `romacs--remote-read-dir' RPC."
  (let ((expanded (expand-file-name filename)))
    (if (and full-directory-p (file-directory-p expanded))
        (let ((entries (romacs--remote-read-dir expanded t 'string)))
          (insert (format "  total %d\n" (length entries)))
          (dolist (entry entries)
            (when (cdr entry)
              (romacs-remote--insert-dired-entry (car entry) (cdr entry)))))
      (when-let* ((attr (romacs--remote-stat expanded nil 'string)))
        (romacs-remote--insert-dired-entry (file-name-nondirectory (directory-file-name expanded)) attr)))))

(defun romacs-remote--same-host-p (a b)
  "Return non-nil when A and B reside on the same remote connection."
  (let ((pa (nth 5 (romacs--remote-parse a)))
        (pb (nth 5 (romacs--remote-parse b))))
    (and pa pb (equal pa pb))))

(defun romacs-remote--copy-file
    (file newname &optional ok-if-already-exists keep-time _preserve-uid-gid _preserve-permissions)
  "Copy FILE to NEWNAME, staying remote-side when both share a host."
  (let ((from (expand-file-name file))
        (to (expand-file-name newname)))
    (when (and (file-directory-p to) (not (file-directory-p from)))
      (setq to (expand-file-name (file-name-nondirectory from) to)))
    (cond
     ((romacs-remote--same-host-p from to)
      (romacs--remote-copy from to ok-if-already-exists keep-time))
     ((and (romacs--remote-file-p from) (not (romacs--remote-file-p to)))
      (let* ((res (romacs--remote-read-file from))
             (coding-system-for-write 'no-conversion))
        (write-region (car res) nil to nil 'silent nil (not ok-if-already-exists))))
     ((and (not (romacs--remote-file-p from)) (romacs--remote-file-p to))
      (let ((bytes (with-temp-buffer
                     (set-buffer-multibyte nil)
                     (insert-file-contents-literally from)
                     (buffer-string))))
        (romacs--remote-write-file to bytes nil nil t)))
     (t
      (let ((res (romacs--remote-read-file from)))
        (romacs--remote-write-file to (car res) nil nil t))))))

(defun romacs-remote--copy-directory (directory newname &optional keep-time parents copy-contents)
  "Recursively copy DIRECTORY to NEWNAME across local or remote hosts."
  (let* ((src (file-name-as-directory (expand-file-name directory)))
         (dst (if copy-contents (expand-file-name newname)
                (expand-file-name (file-name-nondirectory (directory-file-name src)) newname))))
    (make-directory dst parents)
    (dolist (entry (directory-files src t))
      (let ((base (file-name-nondirectory entry)))
        (unless (member base '("." ".."))
          (if (file-directory-p entry)
              (romacs-remote--copy-directory entry dst keep-time t nil)
            (romacs-remote--copy-file entry (expand-file-name base dst) t keep-time)))))))

(defun romacs-remote--rename-file (file newname &optional ok-if-already-exists)
  "Rename FILE to NEWNAME, staying remote-side when both share a host."
  (let ((from (expand-file-name file))
        (to (expand-file-name newname)))
    (if (romacs-remote--same-host-p from to)
        (romacs--remote-rename from to ok-if-already-exists)
      (romacs-remote--copy-file from to ok-if-already-exists t)
      (delete-file from))))

(defun romacs-remote--file-local-copy (filename)
  "Stream remote FILENAME to a local temporary file and return its path."
  (let* ((expanded (expand-file-name filename))
         (ext (file-name-extension expanded t))
         (tmp (make-temp-file "romacs-remote-" nil ext))
         (res (romacs--remote-read-file expanded))
         (coding-system-for-write 'no-conversion))
    (write-region (car res) nil tmp nil 'silent)
    tmp))

(defun romacs-remote--load (file &optional noerror nomessage nosuffix must-suffix)
  "Load remote Emacs Lisp FILE by streaming it into a temporary local copy."
  (let ((local (condition-case err
                   (romacs-remote--file-local-copy file)
                 (error (if noerror nil (signal (car err) (cdr err)))))))
    (when local
      (unwind-protect
          (load local noerror nomessage nosuffix must-suffix)
        (ignore-errors (delete-file local))))))

(provide 'romacs-remote-io)
;;; romacs-remote-io.el ends here

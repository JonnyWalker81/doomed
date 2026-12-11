;;; romacs-remote.el --- Native multiplexed remote machine support -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Native Rust-backed replacement for GNU TRAMP.  All wire framing,
;; multiplexing, caching, path parsing, and process bridging run in
;; `crates/romacs-remote' via `romacs--remote-*' primitives; this layer
;; owns Emacs `file-name-handler-alist' integration, policy, and commands.

;;; Code:

(require 'cl-lib)
(require 'subr-x)

(declare-function romacs--remote-file-p "remote.rs" (filename))
(declare-function romacs--remote-parse "remote.rs" (filename))
(declare-function romacs--remote-make-name "remote.rs" (method user host port localname))
(declare-function romacs--remote-expand-file-name "remote.rs" (name &optional default-dir))
(declare-function romacs--remote-connected-p "remote.rs" (filename))
(declare-function romacs--remote-stat "remote.rs" (filename &optional follow id-format))
(declare-function romacs--remote-access "remote.rs" (filename mode))
(declare-function romacs--remote-truename "remote.rs" (filename))
(declare-function romacs--remote-read-link "remote.rs" (filename))
(declare-function romacs--remote-open-probe "remote.rs" (filename &optional find-vc))
(declare-function romacs--remote-read-dir "remote.rs" (filename &optional with-attrs id-format))
(declare-function romacs--remote-mkdir "remote.rs" (filename &optional parents mode))
(declare-function romacs--remote-delete "remote.rs" (filename &optional recursive is-dir))
(declare-function romacs--remote-symlink "remote.rs" (target linkname &optional replace))
(declare-function romacs--remote-hard-link "remote.rs" (target linkname &optional replace))
(declare-function romacs--remote-set-modes "remote.rs" (filename mode))
(declare-function romacs--remote-set-times "remote.rs" (filename asec ansec msec mnsec))
(declare-function romacs--remote-statvfs "remote.rs" (filename))
(declare-function romacs--remote-exec-path "remote.rs" (filename &optional extra))
(declare-function romacs--remote-invalidate "remote.rs" (filename))
(declare-function romacs--remote-connections "remote.rs" ())
(declare-function romacs--remote-disconnect "remote.rs" (key))
(declare-function romacs--remote-disconnect-all "remote.rs" ())
(declare-function romacs--remote-ping "remote.rs" (filename))
(declare-function romacs--remote-deploy "remote.rs" (filename &optional local-bin))
(declare-function romacs--remote-system-processes "remote.rs" (dir))
(declare-function romacs-remote--insert-file-contents "romacs-remote-io" (filename &optional visit beg end replace))
(declare-function romacs-remote--write-region "romacs-remote-io" (start end filename &optional append visit lockname mustbenew))
(declare-function romacs-remote--insert-directory "romacs-remote-io" (filename switches &optional wildcard full-directory-p))
(declare-function romacs-remote--copy-file "romacs-remote-io" (file newname &optional ok-if-already-exists keep-time preserve-uid-gid preserve-permissions))
(declare-function romacs-remote--copy-directory "romacs-remote-io" (directory newname &optional keep-time parents copy-contents))
(declare-function romacs-remote--rename-file "romacs-remote-io" (file newname &optional ok-if-already-exists))
(declare-function romacs-remote--file-local-copy "romacs-remote-io" (filename))
(declare-function romacs-remote--load "romacs-remote-io" (file &optional noerror nomessage nosuffix must-suffix))
(declare-function romacs-remote--process-file "romacs-remote-process" (program &optional infile buffer display &rest args))
(declare-function romacs-remote--make-process "romacs-remote-process" (&rest args))
(declare-function romacs-remote--start-file-process "romacs-remote-process" (name buffer program &rest program-args))
(declare-function romacs-remote--shell-command "romacs-remote-process" (command &optional output-buffer error-buffer))
(declare-function romacs-remote--watch-add "romacs-remote-process" (file flags callback))
(declare-function romacs-remote--watch-rm "romacs-remote-process" (descriptor))
(declare-function romacs-remote--watch-valid-p "romacs-remote-process" (descriptor))

(defgroup romacs-remote nil
  "Native multiplexed remote machine editing and execution."
  :group 'files
  :prefix "romacs-remote-")

(defcustom romacs-remote-mode t
  "Non-nil enables Romacs native remote file-name handling."
  :type 'boolean
  :group 'romacs-remote)

(defcustom romacs-remote-default-method "ssh"
  "Default transport method when none is specified in a remote path."
  :type '(choice (const "ssh") (const "tailscale") (const "docker") (const "podman") string)
  :group 'romacs-remote)

(defcustom romacs-remote-extra-exec-path '("/usr/local/bin" "/opt/homebrew/bin" "/run/current-system/sw/bin")
  "Additional remote directories appended to `exec-path' when present."
  :type '(repeat string)
  :group 'romacs-remote)

;; tramp.el's autoload cookie registers the handler under a copy of this
;; regexp (romacs-remote-tests.el checks that they agree).
;;;###autoload
(defconst romacs-remote-file-name-regexp
  "\\`/\\(?:ssh\\|sshx\\|scp\\|scpx\\|rsync\\|tailscale\\|ts\\|docker\\|podman\\|mock\\):[^/]*:\\|\\`/[^/:|][^/:|]+:"
  "Regexp matching remote file names handled by `romacs-remote'.")

(defun romacs-remote-file-p (filename)
  "Return non-nil when FILENAME is a remote file name."
  (and romacs-remote-mode
       (stringp filename)
       (fboundp 'romacs--remote-file-p)
       (romacs--remote-file-p filename)))

(defun romacs-remote-parse (filename)
  "Parse remote FILENAME into (METHOD USER HOST PORT LOCALNAME PREFIX KEY)."
  (and (stringp filename) (romacs--remote-parse filename)))

(defun romacs-remote--prefix (filename)
  "Return the remote prefix (such as \"/ssh:host:\") of FILENAME, or nil."
  (nth 5 (romacs-remote-parse filename)))

(defun romacs-remote--localname (filename)
  "Return the local path component of remote FILENAME."
  (or (nth 4 (romacs-remote-parse filename)) filename))

(defun romacs-remote--file-remote-p (file &optional identification connected)
  "Handle `file-remote-p' for FILE with IDENTIFICATION and CONNECTED."
  (when-let* ((parts (romacs-remote-parse file)))
    (when (or (not connected) (romacs--remote-connected-p file))
      (pcase identification
        ('method (nth 0 parts))
        ('user (nth 1 parts))
        ('host (nth 2 parts))
        ('localname (nth 4 parts))
        (_ (nth 5 parts))))))

(defun romacs-remote--expand-file-name (name &optional default-dir)
  "Handle `expand-file-name' for remote NAME and DEFAULT-DIR."
  (let ((dir (or default-dir default-directory)))
    (if (or (romacs-remote-file-p name) (romacs-remote-file-p dir))
        (romacs--remote-expand-file-name name dir)
      (let ((inhibit-file-name-handlers (cons #'romacs-remote-file-name-handler inhibit-file-name-handlers))
            (inhibit-file-name-operation 'expand-file-name))
        (expand-file-name name dir)))))

(defun romacs-remote--file-name-directory (filename)
  "Handle `file-name-directory' for remote FILENAME."
  (if-let* ((parts (romacs-remote-parse filename)))
      (let* ((prefix (nth 5 parts))
             (local (nth 4 parts))
             (dir (file-name-directory local)))
        (concat prefix (or dir "")))
    (file-name-directory filename)))

(defun romacs-remote--file-name-nondirectory (filename)
  "Handle `file-name-nondirectory' for remote FILENAME."
  (file-name-nondirectory (romacs-remote--localname filename)))

(defun romacs-remote--file-name-as-directory (filename)
  "Handle `file-name-as-directory' for remote FILENAME."
  (if-let* ((parts (romacs-remote-parse filename)))
      (let ((prefix (nth 5 parts))
            (local (nth 4 parts)))
        (if (string-empty-p local)
            (concat prefix "/")
          (concat prefix (file-name-as-directory local))))
    (file-name-as-directory filename)))

(defun romacs-remote--directory-file-name (filename)
  "Handle `directory-file-name' for remote FILENAME."
  (if-let* ((parts (romacs-remote-parse filename)))
      (let ((prefix (nth 5 parts))
            (local (nth 4 parts)))
        (if (member local '("" "/"))
            (concat prefix local)
          (concat prefix (directory-file-name local))))
    (directory-file-name filename)))

(defun romacs-remote--abbreviate-file-name (filename)
  "Handle `abbreviate-file-name' for remote FILENAME."
  (if-let* ((parts (romacs-remote-parse filename)))
      (let* ((prefix (nth 5 parts))
             (local (nth 4 parts))
             (conn (cl-find (nth 6 parts) (romacs--remote-connections)
                            :key (lambda (c) (plist-get c :key)) :test #'equal))
             (home (and conn (plist-get conn :home))))
        (if (and (stringp home) (not (string-empty-p home)) (not (string= home "/"))
                 (string-prefix-p (concat (directory-file-name home) "/") local))
            (concat prefix "~" (substring local (length (directory-file-name home))))
          filename))
    filename))

(defun romacs-remote--substitute-in-file-name (filename)
  "Handle `substitute-in-file-name' for remote FILENAME."
  (if-let* ((parts (romacs-remote-parse filename)))
      (let* ((prefix (nth 5 parts))
             (local (nth 4 parts)))
        (if (string-match "//+" local)
            (concat prefix (replace-regexp-in-string "//+" "/" local))
          filename))
    filename))

(defun romacs-remote--file-exists-p (filename)
  "Handle `file-exists-p' for remote FILENAME."
  (not (null (romacs--remote-stat (expand-file-name filename) t))))

(defun romacs-remote--file-directory-p (filename)
  "Handle `file-directory-p' for remote FILENAME."
  (eq t (car (romacs--remote-stat (expand-file-name filename) t))))

(defun romacs-remote--file-regular-p (filename)
  "Handle `file-regular-p' for remote FILENAME."
  (let ((attr (romacs--remote-stat (expand-file-name filename) t)))
    (and attr (null (car attr)) (string-prefix-p "-" (nth 8 attr)))))

(defun romacs-remote--file-symlink-p (filename)
  "Handle `file-symlink-p' for remote FILENAME."
  (romacs--remote-read-link (expand-file-name filename)))

(defun romacs-remote--file-attributes (filename &optional id-format)
  "Handle `file-attributes' for remote FILENAME in ID-FORMAT."
  (romacs--remote-stat (expand-file-name filename) nil id-format))

(defun romacs-remote--file-modes (filename &optional flag)
  "Handle `file-modes' for remote FILENAME with optional FLAG."
  (when-let* ((attr (romacs--remote-stat (expand-file-name filename) (not (eq flag 'nofollow)))))
    (file-modes-symbolic-to-number (nth 8 attr))))

(defun romacs-remote--file-newer-than-file-p (file1 file2)
  "Handle `file-newer-than-file-p' for FILE1 and FILE2."
  (let ((a1 (file-attributes file1))
        (a2 (file-attributes file2)))
    (cond ((null a1) nil)
          ((null a2) t)
          (t (time-less-p (file-attribute-modification-time a2)
                          (file-attribute-modification-time a1))))))

(defun romacs-remote--file-equal-p (file1 file2)
  "Handle `file-equal-p' for FILE1 and FILE2."
  (let ((p1 (romacs-remote--prefix (expand-file-name file1)))
        (p2 (romacs-remote--prefix (expand-file-name file2))))
    (and (equal p1 p2)
         (let ((a1 (file-attributes file1))
               (a2 (file-attributes file2)))
           (and a1 a2
                (equal (file-attribute-inode-number a1) (file-attribute-inode-number a2))
                (equal (file-attribute-device-number a1) (file-attribute-device-number a2)))))))

(defun romacs-remote--file-in-directory-p (file dir)
  "Handle `file-in-directory-p' for FILE and DIR."
  (let ((f (file-truename (expand-file-name file)))
        (d (file-name-as-directory (file-truename (expand-file-name dir)))))
    (string-prefix-p d f)))

(defun romacs-remote--directory-files (directory &optional full match nosort count)
  "Handle `directory-files' for remote DIRECTORY."
  (let* ((dir (file-name-as-directory (expand-file-name directory)))
         (names (romacs--remote-read-dir dir nil)))
    (when match
      (setq names (cl-remove-if-not (lambda (n) (string-match-p match n)) names)))
    (unless nosort (setq names (sort names #'string<)))
    (when (and count (> count 0)) (setq names (seq-take names count)))
    (if full (mapcar (lambda (n) (concat dir n)) names) names)))

(defun romacs-remote--directory-files-and-attributes
    (directory &optional full match nosort id-format count)
  "Handle `directory-files-and-attributes' for remote DIRECTORY."
  (let* ((dir (file-name-as-directory (expand-file-name directory)))
         (entries (romacs--remote-read-dir dir t id-format)))
    (when match
      (setq entries (cl-remove-if-not (lambda (e) (string-match-p match (car e))) entries)))
    (unless nosort (setq entries (sort entries (lambda (a b) (string< (car a) (car b))))))
    (when (and count (> count 0)) (setq entries (seq-take entries count)))
    (if full
        (mapcar (lambda (e) (cons (concat dir (car e)) (cdr e))) entries)
      entries)))

(defun romacs-remote--file-name-all-completions (file directory)
  "Handle `file-name-all-completions' for FILE in remote DIRECTORY."
  (let* ((dir (file-name-as-directory (expand-file-name directory)))
         (entries (condition-case nil (romacs--remote-read-dir dir t) (error nil)))
         (result nil))
    (dolist (entry entries)
      (let* ((name (car entry))
             (is-dir (eq t (cadr entry)))
             (cand (if is-dir (concat name "/") name)))
        (when (string-prefix-p file name)
          (push cand result))))
    (nreverse result)))

(defun romacs-remote--file-name-completion (file directory &optional predicate)
  "Handle `file-name-completion' for FILE in remote DIRECTORY."
  (let ((all (romacs-remote--file-name-all-completions file directory)))
    (try-completion file all
                    (when predicate
                      (lambda (c) (funcall predicate (expand-file-name c directory)))))))

(defun romacs-remote--vc-registered (file)
  "Handle `vc-registered' in one RTT using `romacs--remote-open-probe'."
  (let* ((expanded (expand-file-name file))
         (probe (condition-case nil (romacs--remote-open-probe expanded t) (error nil)))
         (kind (plist-get probe :vc-kind)))
    (when (and kind (memq kind vc-handled-backends))
      (vc-file-setprop expanded 'vc-backend kind)
      t)))

(defun romacs-remote--set-file-times (filename &optional timestamp _flag)
  "Handle `set-file-times' for remote FILENAME and TIMESTAMP."
  (let* ((ts (time-convert (or timestamp (current-time)) 1000000000))
         (ns (car ts))
         (sec (/ ns 1000000000))
         (rem (mod ns 1000000000)))
    (romacs--remote-set-times (expand-file-name filename) sec rem sec rem)
    t))

(defun romacs-remote--access-file (filename string)
  "Handle `access-file' for remote FILENAME with error prefix STRING."
  (let ((expanded (expand-file-name filename)))
    (unless (romacs--remote-access expanded 4)
      (signal 'file-error (list string "Permission denied" expanded))))
  nil)

(defun romacs-remote--verify-visited-file-modtime (&optional buf)
  "Handle `verify-visited-file-modtime' for remote buffer BUF."
  (with-current-buffer (or buf (current-buffer))
    (let ((mtime (visited-file-modtime))
          (file (buffer-file-name)))
      (cond ((or (null file) (equal mtime 0)) t)
            ((equal mtime -1) (not (file-exists-p file)))
            (t (when-let* ((attr (romacs--remote-stat file nil)))
                 (time-equal-p mtime (file-attribute-modification-time attr))))))))

(defun romacs-remote--set-visited-file-modtime (&optional time-list)
  "Handle `set-visited-file-modtime' for the current remote buffer."
  (let ((inhibit-file-name-handlers (cons #'romacs-remote-file-name-handler inhibit-file-name-handlers))
        (inhibit-file-name-operation 'set-visited-file-modtime))
    (if time-list
        (set-visited-file-modtime time-list)
      (when-let* ((file (buffer-file-name))
                  (attr (romacs--remote-stat file nil)))
        (set-visited-file-modtime (file-attribute-modification-time attr))))))

(defun romacs-remote--make-nearby-temp-file (prefix &optional dir-flag suffix)
  "Handle `make-nearby-temp-file' in the remote host's `/tmp'."
  (let* ((remote-prefix (romacs-remote--prefix default-directory))
         (name (format "%s/tmp/%s%x%s" remote-prefix prefix (random #x1000000) (or suffix ""))))
    (if dir-flag
        (romacs--remote-mkdir name t #o700)
      (romacs-remote--write-region "" nil name nil 'silent))
    name))

(defun romacs-remote--system-process-attrs (pid)
  "Return `process-attributes' alist for remote PID in `default-directory'."
  (cdr (assq pid (romacs--remote-system-processes default-directory))))

(defconst romacs-remote--handler-alist
  `((abbreviate-file-name . romacs-remote--abbreviate-file-name)
    (access-file . romacs-remote--access-file)
    (add-name-to-file . ,(lambda (file newname &optional ok) (romacs--remote-hard-link (romacs-remote--localname (expand-file-name file)) (expand-file-name newname) ok)))
    (copy-directory . romacs-remote--copy-directory)
    (copy-file . romacs-remote--copy-file)
    (delete-directory . ,(lambda (dir &optional rec _trash) (romacs--remote-delete (expand-file-name dir) rec t)))
    (delete-file . ,(lambda (file &optional _trash) (romacs--remote-delete (expand-file-name file) nil nil)))
    (directory-file-name . romacs-remote--directory-file-name)
    (directory-files . romacs-remote--directory-files)
    (directory-files-and-attributes . romacs-remote--directory-files-and-attributes)
    (dired-uncache . ,(lambda (dir) (romacs--remote-invalidate (expand-file-name dir))))
    (exec-path . ,(lambda () (romacs--remote-exec-path default-directory romacs-remote-extra-exec-path)))
    (expand-file-name . romacs-remote--expand-file-name)
    (file-accessible-directory-p . ,(lambda (f) (and (romacs-remote--file-directory-p f) (romacs--remote-access (expand-file-name f) 5))))
    (file-attributes . romacs-remote--file-attributes)
    (file-directory-p . romacs-remote--file-directory-p)
    (file-equal-p . romacs-remote--file-equal-p)
    (file-executable-p . ,(lambda (f) (romacs--remote-access (expand-file-name f) 1)))
    (file-exists-p . romacs-remote--file-exists-p)
    (file-in-directory-p . romacs-remote--file-in-directory-p)
    (file-local-copy . romacs-remote--file-local-copy)
    (file-local-name . romacs-remote--localname)
    (file-locked-p . ,(lambda (_f) nil))
    (file-modes . romacs-remote--file-modes)
    (file-name-all-completions . romacs-remote--file-name-all-completions)
    (file-name-as-directory . romacs-remote--file-name-as-directory)
    (file-name-case-insensitive-p . ,(lambda (_f) nil))
    (file-name-completion . romacs-remote--file-name-completion)
    (file-name-directory . romacs-remote--file-name-directory)
    (file-name-nondirectory . romacs-remote--file-name-nondirectory)
    (file-newer-than-file-p . romacs-remote--file-newer-than-file-p)
    (file-notify-add-watch . romacs-remote--watch-add)
    (file-notify-rm-watch . romacs-remote--watch-rm)
    (file-notify-valid-p . romacs-remote--watch-valid-p)
    (file-ownership-preserved-p . ,(lambda (_f &optional _g) t))
    (file-readable-p . ,(lambda (f) (romacs--remote-access (expand-file-name f) 4)))
    (file-regular-p . romacs-remote--file-regular-p)
    (file-remote-p . romacs-remote--file-remote-p)
    (file-symlink-p . romacs-remote--file-symlink-p)
    (file-system-info . ,(lambda (f) (romacs--remote-statvfs (expand-file-name f))))
    (file-truename . ,(lambda (f) (romacs--remote-truename (expand-file-name f))))
    (file-writable-p . ,(lambda (f) (let ((e (expand-file-name f))) (if (romacs--remote-stat e t) (romacs--remote-access e 2) (romacs--remote-access (file-name-directory e) 2)))))
    (insert-directory . romacs-remote--insert-directory)
    (insert-file-contents . romacs-remote--insert-file-contents)
    (list-system-processes . ,(lambda () (mapcar #'car (romacs--remote-system-processes default-directory))))
    (load . romacs-remote--load)
    (lock-file . ,(lambda (_f) nil))
    (make-directory . ,(lambda (dir &optional parents) (romacs--remote-mkdir (expand-file-name dir) parents)))
    (make-nearby-temp-file . romacs-remote--make-nearby-temp-file)
    (make-process . romacs-remote--make-process)
    (make-symbolic-link . ,(lambda (target link &optional ok) (romacs--remote-symlink target (expand-file-name link) ok)))
    (process-attributes . romacs-remote--system-process-attrs)
    (process-file . romacs-remote--process-file)
    (rename-file . romacs-remote--rename-file)
    (set-file-modes . ,(lambda (f m &optional _flag) (romacs--remote-set-modes (expand-file-name f) m)))
    (set-file-times . romacs-remote--set-file-times)
    (set-visited-file-modtime . romacs-remote--set-visited-file-modtime)
    (shell-command . romacs-remote--shell-command)
    (start-file-process . romacs-remote--start-file-process)
    (substitute-in-file-name . romacs-remote--substitute-in-file-name)
    (temporary-file-directory . ,(lambda () (concat (romacs-remote--prefix default-directory) "/tmp/")))
    (unhandled-file-name-directory . ignore)
    (unlock-file . ,(lambda (_f) nil))
    (vc-registered . romacs-remote--vc-registered)
    (verify-visited-file-modtime . romacs-remote--verify-visited-file-modtime)
    (write-region . romacs-remote--write-region))
  "Dispatch alist from Emacs file-name operations to `romacs-remote' handlers.")

;;;###autoload
(defun romacs-remote-file-name-handler (operation &rest args)
  "Dispatch Emacs file-name OPERATION on ARGS to the native remote client."
  (if (not romacs-remote-mode)
      (let ((inhibit-file-name-handlers (cons #'romacs-remote-file-name-handler inhibit-file-name-handlers))
            (inhibit-file-name-operation operation))
        (apply operation args))
    (let ((fn (cdr (assq operation romacs-remote--handler-alist))))
      (if fn
          (apply fn args)
        (let ((inhibit-file-name-handlers (cons #'romacs-remote-file-name-handler inhibit-file-name-handlers))
              (inhibit-file-name-operation operation))
          (apply operation args))))))

;;;###autoload
(defun romacs-remote-register-handler ()
  "Register `romacs-remote-file-name-handler' in `file-name-handler-alist'."
  (unless (rassq #'romacs-remote-file-name-handler file-name-handler-alist)
    (add-to-list 'file-name-handler-alist
                 (cons romacs-remote-file-name-regexp #'romacs-remote-file-name-handler)))
  (put #'romacs-remote-file-name-handler 'safe-magic t))

(require 'romacs-remote-io)
(require 'romacs-remote-process)
(romacs-remote-register-handler)

(provide 'romacs-remote)
;;; romacs-remote.el ends here

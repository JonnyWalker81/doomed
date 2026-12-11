;;; tramp.el --- Compatibility shim over native `romacs-remote' -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Thin compatibility layer preserving the public Emacs TRAMP entry points
;; (`tramp-file-name-handler', `tramp-tramp-file-p', `tramp-dissect-file-name',
;; `tramp-make-tramp-file-name', `tramp-file-local-name', `tramp-cleanup-*')
;; backed directly by `romacs-remote' (ledger/divergences/LISP-TRAMP.md).

;;; Code:

(require 'cl-lib)
(require 'romacs-remote)

(declare-function romacs--remote-make-name "remote.rs" (method user host port localname))
(declare-function romacs--remote-disconnect "remote.rs" (key))
(declare-function romacs--remote-disconnect-all "remote.rs" ())

(defgroup tramp nil
  "Compatibility options for `romacs-remote'."
  :group 'romacs-remote)

;;;###autoload
(defvar romacs-remote-mode t)
;;;###autoload
(defvaralias 'tramp-mode 'romacs-remote-mode)
;;;###autoload
(defvaralias 'tramp-default-method 'romacs-remote-default-method)
;;;###autoload
(defvaralias 'tramp-file-name-regexp 'romacs-remote-file-name-regexp)

;; As GNU's tramp.el registers its handler from loaddefs.el, so that every
;; session knows a remote file name, `emacs -Q' among them, and the first
;; one loads the library.  romacs-remote.el's own cookies run only in the
;; bundled scan of a full session; the regexp is
;; `romacs-remote-file-name-regexp', which that library defines.
;;;###autoload (autoload 'romacs-remote-file-name-handler "romacs-remote")
;;;###autoload (add-to-list 'file-name-handler-alist (cons "\\`/\\(?:ssh\\|sshx\\|scp\\|scpx\\|rsync\\|tailscale\\|ts\\|docker\\|podman\\|mock\\):[^/]*:\\|\\`/[^/:|][^/:|]+:" #'romacs-remote-file-name-handler))
;;;###autoload (put #'romacs-remote-file-name-handler 'safe-magic t)

(defvar tramp-verbose 3
  "Compatibility verbosity level (unused by native `romacs-remote').")

(defvar tramp-default-host (system-name)
  "Default host name for legacy TRAMP callers.")

(defvar tramp-default-user nil
  "Default user name for legacy TRAMP callers.")

(defvar tramp-remote-path '(tramp-default-remote-path "/bin" "/usr/bin" "/usr/local/bin")
  "Compatibility variable for packages inspecting `tramp-remote-path'.")

(defvar tramp-persistency-file-name nil
  "Compatibility variable (native `romacs-remote' requires no persistency file).")

(defvar tramp-pipe-process nil
  "Compatibility variable; `romacs-remote' always uses clean binary framing.")

(defvar tramp-use-ssh-controlmaster-options nil
  "Compatibility variable (`romacs-remote' multiplexes natively).")

(defvar tramp-use-connection-share t
  "Compatibility variable; `romacs-remote' shares one connection per host.")

(defvar tramp-version "romacs-remote-1.0"
  "Version identifier for TRAMP compatibility.")

;; GNU TRAMP's method table, which packages read (treemacs maps its
;; method names when tramp loads).  The methods `romacs-remote-file-name-regexp'
;; accepts, with no TRAMP connection parameters: romacs-remote connects natively.
(defvar tramp-methods
  (mapcar #'list '("ssh" "sshx" "scp" "scpx" "rsync" "tailscale" "ts" "docker" "podman"))
  "Alist of the methods `romacs-remote' handles, as GNU TRAMP's `tramp-methods'.")

(cl-defstruct (tramp-file-name
               (:constructor make-tramp-file-name
                             (&key method user domain host port localname hop)))
  "Compatibility struct matching GNU's `tramp-file-name'."
  method user domain host port localname hop)

;;;###autoload
(defun tramp-tramp-file-p (name)
  "Return non-nil if NAME is a remote file name."
  (romacs-remote-file-p name))

;;;###autoload
(defun tramp-file-local-name (name)
  "Return the local path component of remote NAME."
  (romacs-remote--localname name))

;;;###autoload
(defun tramp-dissect-file-name (name &optional _nodefault)
  "Dissect remote file NAME into a `tramp-file-name' struct."
  (let ((parts (romacs-remote-parse name)))
    (unless parts
      (signal 'file-error (list "Not a remote file name" name)))
    (make-tramp-file-name
     :method (nth 0 parts)
     :user (nth 1 parts)
     :host (nth 2 parts)
     :port (and (nth 3 parts) (number-to-string (nth 3 parts)))
     :localname (nth 4 parts))))

(defmacro with-parsed-tramp-file-name (filename var &rest body)
  "Parse a Tramp filename and make components available in the body.
GNU TRAMP's: VAR (or `v') is bound to the `tramp-file-name' of FILENAME,
and VAR-method, VAR-user, ... (or `method', `user', ...) to its slots."
  (declare (indent 2) (debug t))
  (let ((bindings
         (mapcar
          (lambda (elem)
            `(,(if var (intern (format "%s-%s" var elem)) elem)
              (,(intern (format "tramp-file-name-%s" elem))
               ,(or var 'v))))
          (cdr (mapcar #'car (cl-struct-slot-info 'tramp-file-name))))))
    `(let* ((,(or var 'v) (tramp-dissect-file-name ,filename))
            ,@bindings)
       (ignore ,@(mapcar #'car bindings))
       ,@body)))

;;;###autoload
(defun tramp-make-tramp-file-name (vec &optional localname _hop)
  "Construct a remote file name string from `tramp-file-name' VEC."
  (if (tramp-file-name-p vec)
      (let ((port (tramp-file-name-port vec)))
        (romacs--remote-make-name
         (tramp-file-name-method vec)
         (tramp-file-name-user vec)
         (tramp-file-name-host vec)
         (cond ((integerp port) port)
               ((stringp port) (string-to-number port))
               (t nil))
         (or localname (tramp-file-name-localname vec) "")))
    (romacs--remote-make-name vec localname nil nil "")))

;;;###autoload
(defun tramp-file-name-handler (operation &rest args)
  "Compatibility alias forwarding OPERATION and ARGS to `romacs-remote'."
  (apply #'romacs-remote-file-name-handler operation args))

(put #'tramp-file-name-handler 'safe-magic t)

;;;###autoload
(defun tramp-register-file-name-handlers ()
  "Register native `romacs-remote' handlers in `file-name-handler-alist'."
  (romacs-remote-register-handler))

;;;###autoload
(defun tramp-unload-file-name-handlers ()
  "Remove `romacs-remote' and TRAMP handlers from `file-name-handler-alist'."
  (setq file-name-handler-alist
        (cl-remove-if (lambda (entry)
                        (memq (cdr entry) '(romacs-remote-file-name-handler tramp-file-name-handler)))
                      file-name-handler-alist)))

;;;###autoload
(defun tramp-cleanup-connection (vec &optional _keep-debug _keep-password)
  "Close the `romacs-remote' connection identified by VEC."
  (interactive (list nil))
  (if (tramp-file-name-p vec)
      (romacs--remote-disconnect
       (nth 6 (romacs-remote-parse (tramp-make-tramp-file-name vec "/"))))
    (romacs--remote-disconnect-all)))

;;;###autoload
(defun tramp-cleanup-all-connections ()
  "Close all active `romacs-remote' connections."
  (interactive)
  (romacs--remote-disconnect-all))

;;;###autoload
(defun tramp-cleanup-all-buffers ()
  "Kill all buffers visiting remote files and close all remote connections."
  (interactive)
  (dolist (buf (buffer-list))
    (when (with-current-buffer buf
            (or (and buffer-file-name (romacs-remote-file-p buffer-file-name))
                (and default-directory (romacs-remote-file-p default-directory))))
      (kill-buffer buf)))
  (romacs--remote-disconnect-all))

;;;###autoload
(defun tramp-cleanup-this-connection ()
  "Close the `romacs-remote' connection for the current buffer."
  (interactive)
  (when-let* ((parts (romacs-remote-parse (or buffer-file-name default-directory))))
    (romacs--remote-disconnect (nth 6 parts))))

;;;###autoload
(defmacro without-remote-files (&rest body)
  "Execute BODY with remote file-name handlers disabled."
  (declare (indent 0) (debug t))
  `(let ((romacs-remote-mode nil)) ,@body))

(provide 'tramp)
(provide 'tramp-sh)
(provide 'tramp-cache)
(provide 'tramp-cmds)
(provide 'tramp-compat)
(provide 'tramp-integration)
(provide 'tramp-loaddefs)
;;; tramp.el ends here

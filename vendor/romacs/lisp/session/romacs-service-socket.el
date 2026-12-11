;;; romacs-service-socket.el --- Private socket directory of external services  -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Where `romacs-service' sockets live, and the checks that keep that
;; directory private: every component a real directory, the last ones
;; owned by this user and mode 0700.

;;; Code:

(require 'subr-x)
(require 'romacs-service-core)

(defcustom romacs-service-socket-directory nil
  "Override directory for private Romacs service sockets, or nil for default.
When nil, defaults to `$XDG_RUNTIME_DIR/romacs/services' (falling back to
`/tmp/romacs-UID/services')."
  :type '(choice (const :tag "Default runtime directory" nil) directory)
  :group 'romacs-service)

(defun romacs-service-socket-dir ()
  "Return the resolved directory where private service sockets live."
  (if (and (stringp romacs-service-socket-directory)
           (not (string-empty-p romacs-service-socket-directory)))
      (expand-file-name romacs-service-socket-directory)
    (romacs-service-core-socket-dir (getenv "XDG_RUNTIME_DIR") (user-uid))))

(defun romacs-service--mkdir-0700 (path parents)
  "Create directory PATH (with PARENTS if non-nil) under a 0700 umask."
  (let ((saved (default-file-modes)))
    (unwind-protect
        (progn
          (set-default-file-modes #o700)
          (make-directory path parents))
      (set-default-file-modes saved))))

(defun romacs-service--verify-no-symlinks (dir)
  "Signal an error if DIR or any of its existing ancestor components is a symlink."
  (let ((cur (directory-file-name (expand-file-name dir))))
    (while (and cur (not (equal cur "/")))
      (when (file-exists-p cur)
        (let ((attrs (file-attributes cur 'integer)))
          (unless (and attrs (eq (file-attribute-type attrs) t))
            (error "Service socket ancestor %s is not a real directory" cur))))
      (let ((parent (directory-file-name (file-name-directory cur))))
        (setq cur (if (equal parent cur) nil parent))))))

(defun romacs-service--ensure-private-dir (dir)
  "Create DIR privately if absent and verify it is a user-owned 0700 directory."
  (let ((path (directory-file-name (expand-file-name dir))))
    (romacs-service--verify-no-symlinks path)
    (unless (file-exists-p path)
      (romacs-service--mkdir-0700 path nil))
    (let ((attrs (file-attributes path 'integer)))
      (unless (and attrs (eq (file-attribute-type attrs) t))
        (error "Service socket path %s is not a real directory" path))
      (unless (eql (file-attribute-user-id attrs) (user-uid))
        (error "Service socket directory %s is not owned by uid %d" path (user-uid)))
      (set-file-modes path #o700)
      (let ((mode (logand (or (file-modes path) 0) #o777)))
        (unless (= mode #o700)
          (error "Service socket directory %s has unsafe mode %04o" path mode))))
    path))

(defun romacs-service--missing-ancestors (dir)
  "Return ordered list of non-existent directories needed to create DIR."
  (let ((cur (directory-file-name (expand-file-name dir)))
        (missing nil))
    (while (and cur (not (equal cur "/")) (not (file-exists-p cur)))
      (push cur missing)
      (let ((parent (directory-file-name (file-name-directory cur))))
        (setq cur (if (equal parent cur) nil parent))))
    missing))

(defun romacs-service-ensure-socket-dir ()
  "Create and verify the private mode-0700 service socket directory and return it."
  (if (and (stringp romacs-service-socket-directory)
           (not (string-empty-p romacs-service-socket-directory)))
      (let ((dir (directory-file-name (expand-file-name romacs-service-socket-directory))))
        (romacs-service--verify-no-symlinks dir)
        (dolist (part (romacs-service--missing-ancestors dir))
          (romacs-service--ensure-private-dir part))
        (romacs-service--ensure-private-dir dir))
    (let ((ancestors (romacs-service-core-private-ancestors (getenv "XDG_RUNTIME_DIR") (user-uid))))
      (dolist (dir ancestors)
        (romacs-service--ensure-private-dir dir))
      (car (last ancestors)))))

(provide 'romacs-service-socket)
;;; romacs-service-socket.el ends here

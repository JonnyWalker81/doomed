;;; romacs-remote-term.el --- GPU Alacritty terminals on remote hosts -*- lexical-binding: t -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; Launches native GPU-rendered `romacs-term' buffers on a remote host's
;; directory.  When the local `romacs-remote' binary is at hand, the terminal
;; runs its `pty-bridge', which opens or reattaches a persistent PTY owned by
;; the remote `romacs-remote' daemon: a dropped link or a killed buffer only
;; detaches, and reopening the terminal replays its recent output.  A remote
;; without the daemon falls back to `ssh -t' (sharing the SSH ControlMaster
;; socket) or `docker'/`podman' exec, which the bridge execs itself.
;; `romacs-remote-term-list' shows a host's persistent terminals and
;; `romacs-remote-term-kill' hangs one up.

;;; Code:

(require 'romacs-term)
(require 'romacs-term-compat)
(require 'romacs-remote)
(require 'tabulated-list)

(declare-function romacs-term-run-command "romacs-term-compat" (name program &rest args))
(declare-function romacs-select-buffer "romacs-buffer-switch" (buffer &optional norecord))

(defcustom romacs-remote-term-persistent t
  "Non-nil runs remote terminals in persistent PTYs of the remote daemon.
Nil always uses a plain `ssh -t' or container exec session, which ends
with its link."
  :type 'boolean
  :group 'romacs-remote)

(defface romacs-remote-term-name '((t :inherit font-lock-function-name-face))
  "Face for a persistent remote terminal's name."
  :group 'romacs-remote)

(defface romacs-remote-term-attached '((t :inherit success))
  "Face for a remote terminal some client is attached to."
  :group 'romacs-remote)

(defface romacs-remote-term-detached '((t :inherit warning))
  "Face for a running remote terminal no client is attached to."
  :group 'romacs-remote)

(defface romacs-remote-term-exited '((t :inherit shadow))
  "Face for a remote terminal whose shell has exited."
  :group 'romacs-remote)

(defvar-local romacs-remote-term--session nil
  "In a remote terminal buffer, its persistent PTY as (DIRECTORY . TARGET).
TARGET is the PTY's name, or its id as a string.")

(defvar-local romacs-remote-term--directory nil
  "In a remote terminal list buffer, the remote directory it lists.")

(defvar-local romacs-remote-term--generation 0
  "In a remote terminal list buffer, the number of its latest fetch.
A fetch's answer fills the buffer only while it is still the latest.")

(defun romacs-remote--ssh-control-path ()
  "Return the shared ControlPath used by `romacs-remote' SSH transports."
  (let ((dir (expand-file-name "romacs" (or (getenv "XDG_RUNTIME_DIR") "/tmp"))))
    (make-directory dir t)
    (format "ControlPath=%s/ssh-%%C" dir)))

(defun romacs-remote--term-command (shell directory)
  "Build (PROGRAM . ARGS) launching remote interactive SHELL in DIRECTORY.
This is the plain session, ending with its link."
  (let* ((parts (romacs-remote-parse directory))
         (method (nth 0 parts))
         (user (nth 1 parts))
         (host (nth 2 parts))
         (port (nth 3 parts))
         (local (let ((l (nth 4 parts))) (if (string-empty-p l) "~" l)))
         (sh-cmd (format "cd %s 2>/dev/null; exec %s -l"
                         (shell-quote-argument local)
                         (if (and (stringp shell) (not (string-empty-p shell)))
                             (shell-quote-argument shell)
                           "${SHELL:-/bin/sh}"))))
    (pcase method
      ((or "docker" "podman")
       (list method "exec" "-it" host "sh" "-c" sh-cmd))
      (_
       (let ((dest (if user (format "%s@%s" user host) host))
             (args (list "-t" "-o" "ControlMaster=auto" "-o" "ControlPersist=600"
                         "-o" (romacs-remote--ssh-control-path))))
         (when port (setq args (append args (list "-p" (number-to-string port)))))
         (cons "ssh" (append args (list dest sh-cmd))))))))

(defun romacs-remote-term--bridge ()
  "Return the local `romacs-remote' executable, or nil when there is none.
It is looked for beside the running Romacs, then on `exec-path'."
  (let ((sibling (expand-file-name "romacs-remote" invocation-directory)))
    (if (file-executable-p sibling)
        sibling
      (let ((default-directory temporary-file-directory))
        (executable-find "romacs-remote")))))

(defun romacs-remote-term--command (shell directory target bridge)
  "Build (PROGRAM . ARGS) for a terminal running SHELL in remote DIRECTORY.
With BRIDGE, the local `romacs-remote' executable, the command runs its
`pty-bridge' on the persistent PTY TARGET names, the arguments
\\=(\"--name\" NAME) or (\"--id\" ID), and the bridge execs the plain
session instead when the remote cannot hold one.  Without BRIDGE, the
command is the plain session."
  (let ((plain (romacs-remote--term-command shell directory)))
    (if bridge
        (append (list bridge "pty-bridge" directory) target
                (and (stringp shell) (not (string-empty-p shell))
                     (list "--shell" shell))
                (cons "--" plain))
      plain)))

(defun romacs-remote-term--base-name (directory)
  "Return the terminal buffer base name for remote DIRECTORY's connection.
It names the connection's method (unless ssh), user and port when given,
so two users or ports of one host never share a terminal buffer."
  (pcase-let ((`(,method ,user ,host ,port) (romacs-remote-parse directory)))
    (format "*romacs-term* [%s%s%s%s]"
            (if (member method '(nil "ssh")) "" (concat method ":"))
            (if user (concat user "@") "")
            (or host "remote")
            (if port (format "#%s" port) ""))))

(defun romacs-remote-term--pty-name (buffer-name base)
  "Return the persistent PTY name for terminal BUFFER-NAME with BASE name.
BASE itself is \"main\"; BASE<N> is \"N\"."
  (let ((prefix (concat base "<")))
    (if (and (string-prefix-p prefix buffer-name) (string-suffix-p ">" buffer-name))
        (substring buffer-name (length prefix) -1)
      "main")))

(defun romacs-remote-term--buffer-name (base pty-name)
  "Return the terminal buffer name with BASE name for PTY-NAME.
The inverse of `romacs-remote-term--pty-name'."
  (if (equal pty-name "main") base (format "%s<%s>" base pty-name)))

(defun romacs-remote-term--start (name shell dir &optional target)
  "Start a terminal buffer NAME running SHELL in remote DIR; return it.
TARGET, as in `romacs-remote-term--command', defaults to the PTY named
after buffer NAME."
  (let* ((bridge (and romacs-remote-term-persistent (romacs-remote-term--bridge)))
         (target (or target (list "--name" (romacs-remote-term--pty-name
                                             name (romacs-remote-term--base-name dir)))))
         (cmd (romacs-remote-term--command shell dir target bridge))
         (buf (let ((default-directory (expand-file-name "~")))
                (apply #'romacs-term-run-command name (car cmd) (cdr cmd)))))
    (with-current-buffer buf
      (setq default-directory (file-name-as-directory dir))
      (setq romacs-remote-term--session (and bridge (cons dir (cadr target)))))
    buf))

;;;###autoload
(defun romacs-remote-open-term (&optional shell directory arg)
  "Open a native GPU `romacs-term' session on the remote host of DIRECTORY.
Reuses an existing running terminal for that host unless ARG is non-nil;
numeric ARG N names terminal N.  The session runs in a persistent PTY of
the remote daemon when it can, so a terminal whose link dropped reopens
onto the same shell with its recent output."
  (interactive (list nil default-directory current-prefix-arg))
  (let* ((dir (expand-file-name (or directory default-directory)))
         (base (romacs-remote-term--base-name dir))
         (name (cond ((numberp arg) (format "%s<%d>" base arg))
                     (arg (generate-new-buffer-name base))
                     (t base)))
         (existing (get-buffer name)))
    (if (and existing (with-current-buffer existing (romacs-term-running-p)))
        (progn (romacs-select-buffer existing) existing)
      (when existing (kill-buffer existing))
      (romacs-remote-term--start name shell dir))))

(defun romacs-remote-term--run (directory args callback)
  "Run the local bridge with ARGS for remote DIRECTORY, asynchronously.
CALLBACK gets the exit status and the output text."
  (let ((bridge (or (romacs-remote-term--bridge)
                    (user-error "No local romacs-remote executable")))
        (out (generate-new-buffer " *romacs-remote-term*"))
        (default-directory temporary-file-directory))
    (make-process
     :name "romacs-remote-term" :buffer out :noquery t :connection-type 'pipe
     :command (append (list bridge) (list (car args) directory) (cdr args))
     :sentinel (lambda (proc _event)
                 (unless (process-live-p proc)
                   (let ((text (with-current-buffer out (buffer-string))))
                     (kill-buffer out)
                     (funcall callback (process-exit-status proc) text)))))))

(defun romacs-remote-term--parse-list (text)
  "Parse `pty-list' JSON TEXT into a list of plists."
  (append (json-parse-string text :object-type 'plist
                             :null-object nil :false-object nil)
          nil))

(defun romacs-remote-term--state (pty)
  "Return PTY's state as a string in its face."
  (cond ((not (plist-get pty :running))
         (propertize (format "exited %s" (or (plist-get pty :exit_code)
                                              (format "sig %s" (plist-get pty :signal))))
                     'face 'romacs-remote-term-exited))
        ((plist-get pty :attached)
         (propertize "attached" 'face 'romacs-remote-term-attached))
        (t (propertize "detached" 'face 'romacs-remote-term-detached))))

(defun romacs-remote-term--entry (pty)
  "Return the `tabulated-list-entries' row for PTY, keyed by PTY itself."
  (let ((name (or (plist-get pty :name) "")))
    (list pty
          (vector (propertize name 'face 'romacs-remote-term-name)
                  (romacs-remote-term--state pty)
                  (format "%sx%s" (plist-get pty :cols) (plist-get pty :rows))
                  (number-to-string (plist-get pty :pid))
                  (or (plist-get pty :title) "")
                  (or (plist-get pty :cwd) "")))))

(define-derived-mode romacs-remote-term-list-mode tabulated-list-mode "Remote-Terms"
  "Major mode listing a remote host's persistent terminals."
  (setq tabulated-list-format [("Name" 12 t) ("State" 12 t) ("Size" 8 nil)
                               ("PID" 8 nil) ("Title" 24 t) ("Directory" 0 t)])
  (setq tabulated-list-padding 1)
  (setq-local revert-buffer-function #'romacs-remote-term--revert)
  (tabulated-list-init-header))

(define-key romacs-remote-term-list-mode-map (kbd "RET") #'romacs-remote-term-list-open)
(define-key romacs-remote-term-list-mode-map (kbd "k") #'romacs-remote-term-kill)

(defun romacs-remote-term--show (buffer status text)
  "Fill list BUFFER from `pty-list' exit STATUS and output TEXT."
  (when (buffer-live-p buffer)
    (with-current-buffer buffer
      (if (/= status 0)
          (message "Remote terminals: %s" (string-trim text))
        (setq tabulated-list-entries
              (mapcar #'romacs-remote-term--entry (romacs-remote-term--parse-list text)))
        (tabulated-list-print t)))))

(defun romacs-remote-term--revert (&rest _)
  "Fetch the listed host's persistent terminals again.
The answer of an older fetch that comes in late is dropped."
  (let ((buffer (current-buffer))
        (generation (setq romacs-remote-term--generation
                          (1+ romacs-remote-term--generation))))
    (romacs-remote-term--run
     romacs-remote-term--directory '("pty-list")
     (lambda (status text)
       (when (and (buffer-live-p buffer)
                  (= generation (buffer-local-value 'romacs-remote-term--generation buffer)))
         (romacs-remote-term--show buffer status text))))))

(defun romacs-remote-term--remote-dir (directory)
  "Return DIRECTORY expanded, or signal a `user-error' when it is local."
  (let ((dir (expand-file-name directory)))
    (unless (file-remote-p dir)
      (user-error "Not a remote directory: %s" dir))
    dir))

;;;###autoload
(defun romacs-remote-term-list (&optional directory)
  "List the persistent terminals on the remote host of DIRECTORY.
Show and return the list buffer, which fills in when the host answers."
  (interactive (list default-directory))
  (let* ((dir (romacs-remote-term--remote-dir (or directory default-directory)))
         (buffer (get-buffer-create (format "*Remote Terminals* [%s]" (file-remote-p dir)))))
    (with-current-buffer buffer
      (unless (derived-mode-p 'romacs-remote-term-list-mode)
        (romacs-remote-term-list-mode))
      (setq romacs-remote-term--directory dir)
      (romacs-remote-term--revert))
    (pop-to-buffer buffer)
    buffer))

(defun romacs-remote-term--row ()
  "Return the PTY plist of the list row at point, or signal a `user-error'."
  (or (tabulated-list-get-id) (user-error "No terminal on this line")))

(defun romacs-remote-term--row-buffer-name (dir pty)
  "Return the terminal buffer name for listed PTY of remote DIR.
A named PTY gets its name's buffer; an unnamed one, its id."
  (romacs-remote-term--buffer-name (romacs-remote-term--base-name dir)
                                   (or (plist-get pty :name)
                                       (format "#%d" (plist-get pty :proc_id)))))

(defun romacs-remote-term-list-open ()
  "Open the terminal of the row at point, attaching by its PTY id.
A running shell is reattached; an exited one shows its last output."
  (interactive nil romacs-remote-term-list-mode)
  (let* ((pty (romacs-remote-term--row))
         (dir romacs-remote-term--directory)
         (name (romacs-remote-term--row-buffer-name dir pty))
         (existing (get-buffer name)))
    (if (and existing (with-current-buffer existing (romacs-term-running-p)))
        (romacs-select-buffer existing)
      (when existing (kill-buffer existing))
      (romacs-remote-term--start
       name nil dir (list "--id" (number-to-string (plist-get pty :proc_id)))))))

(defun romacs-remote-term--kill-target ()
  "Return (DIRECTORY . TARGET) of the persistent terminal to kill.
TARGET is a PTY id or name; the minibuffer asks when nothing names one."
  (cond ((derived-mode-p 'romacs-remote-term-list-mode)
         (cons romacs-remote-term--directory
               (number-to-string (plist-get (romacs-remote-term--row) :proc_id))))
        (romacs-remote-term--session romacs-remote-term--session)
        (t (cons (romacs-remote-term--remote-dir default-directory)
                 (read-string "Kill remote terminal (name): " nil nil "main")))))

;;;###autoload
(defun romacs-remote-term-kill (directory name)
  "Hang up the persistent terminal NAME on the remote host of DIRECTORY.
NAME is the PTY's name or its id.  Interactively, the terminal is the
list row at point, the current remote terminal, or one named in the
minibuffer; its shell gets SIGHUP."
  (interactive
   (let ((target (romacs-remote-term--kill-target)))
     (unless (y-or-n-p (format "Hang up remote terminal %s? " (cdr target)))
       (user-error "Cancelled"))
     (list (car target) (cdr target))))
  (let ((list-buffer (and (derived-mode-p 'romacs-remote-term-list-mode) (current-buffer))))
    (romacs-remote-term--run
     directory (list "pty-close" name)
     (lambda (status text)
       (if (= status 0)
           (message "Remote terminal %s hung up" name)
         (message "Remote terminal %s: %s" name (string-trim text)))
       (when (buffer-live-p list-buffer)
         (with-current-buffer list-buffer (romacs-remote-term--revert)))))))

(setq romacs-term-remote-handler #'romacs-remote-open-term)

(provide 'romacs-remote-term)
;;; romacs-remote-term.el ends here

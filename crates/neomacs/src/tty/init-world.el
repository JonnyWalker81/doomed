;;; init-world.el --- a session's state after its init file, as an image  -*- lexical-binding: t -*-

;; tty/init_world.rs: a builder runs `normal-top-level' up to the end of
;; the init file (`neomacs--init-world-capture'), and the image of what it
;; leaves serves later sessions, which take the rest of startup themselves
;; (`neomacs--init-world-resume'): `after-init-hook', the terminal's
;; initialization, the files on the command line, `emacs-startup-hook' and
;; `window-setup-hook', as GNU's `command-line' takes them after the init
;; file.  What a process makes for itself the image cannot hold, and the
;; resume re-establishes it: the environment lists (the builder's, as init
;; changed them: the launch's environment equals the builder's, which the
;; world's recipe keys), the startup buffers' directory, the timers' times,
;; the terminal's size, the command line, the start time.

(progn
  (defvar neomacs--init-world nil
    "What the init world's builder kept for a resume: a plist.")
  (defvar neomacs-init-world-restored nil
    "Non-nil in a session that started from the init world's image.")

  (defvar neomacs-init-world-capture-hook
    (list (lambda () (when (fboundp 'org-roam-db--close-all) (org-roam-db--close-all))))
    "Functions the init world's builder runs before the image: each lets go
of what this process holds that a restored session cannot (a database
connection), so the package makes its own again.")

  (defun neomacs--init-world-state-files ()
    "Files init reads that every session rewrites as it exits: the image
is not keyed on them, or no image would outlive the session after it.
Each is either a cache its package checks against its source (org-persist,
written for several Emacsen at once) or read again by the resume
(`neomacs--init-world-reload-state')."
    ;; A record names a file as it was opened: either name, through links
    ;; or not.
    (mapcan (lambda (f) (and f (delete-dups (list (expand-file-name f) (file-truename f)))))
            (list (and (boundp 'savehist-file) savehist-file)
                  (and (boundp 'org-persist-directory) org-persist-directory
                       (file-name-as-directory org-persist-directory)))))

  (defun neomacs--init-world-reload-state ()
    "What the image holds of the state files that a later session rewrote,
read again."
    ;; savehist-mode loads its file once, as it is turned on.
    (when (and (bound-and-true-p savehist-mode) (boundp 'savehist-file)
               (file-readable-p savehist-file))
      (condition-case err (load savehist-file nil t)
        (error (message "savehist: %S" err))))
    ;; org-persist reads its index when it next needs it, merged with
    ;; the disk's on every write.
    (when (boundp 'org-persist--index)
      (setq org-persist--index nil
            org-persist--index-hash nil
            org-persist--index-age nil)))

  (defun neomacs--init-world-stop ()
    "End the builder's `command-line' where the init file is loaded."
    ;; `normal-top-level' runs `startup--after-command-line' as it unwinds:
    ;; nothing of it that observes the session runs here.
    (setq inhibit-startup-hooks t)
    (throw 'neomacs--init-world t))

  (defun neomacs--init-world-capture ()
    "Run startup up to the end of the init file, then keep what a resume needs.
Non-nil when startup reached the end of the init file."
    (setq command-line-args (list (expand-file-name invocation-name invocation-directory)))
    (advice-add 'startup--command-line-after-init :override #'neomacs--init-world-stop
                '((name . neomacs--init-world)))
    (let ((reached (catch 'neomacs--init-world
                     (condition-case err (normal-top-level)
                       (error (message "neomacs init world: %S" err) nil))
                     nil)))
      (advice-remove 'startup--command-line-after-init 'neomacs--init-world)
      (setq inhibit-startup-hooks nil
            ;; startup.el names it after the process's pid: the resume's own.
            auto-save-list-file-name nil)
      (let ((builder default-directory))
        (setq neomacs--init-world
              (list :environment (copy-sequence process-environment)
                    :exec-path (copy-sequence exec-path)
                    :shell-file-name shell-file-name
                    :time (current-time)
                    :directory builder
                    ;; Buffers whose directory is not the builder's own
                    ;; (a file init visited) keep it.
                    :directories (delq nil (mapcar (lambda (b)
                                                     (let ((d (buffer-local-value 'default-directory b)))
                                                       (and d (not (equal d builder)) (cons b d))))
                                                   (buffer-list))))))
      ;; A database init opened is this process's: closed, as Emacs's exit
      ;; closes it; the package opens it again at its next use.
      (run-hooks 'neomacs-init-world-capture-hook)
      reached))

  (defun neomacs--init-world-resume (args cols rows)
    "The rest of startup in a session restored from the init world.
ARGS are the command line's arguments; COLS and ROWS the terminal's size."
    (let ((kept neomacs--init-world)
          (now (current-time)))
      ;; The environment lists as init left them; the launch's own
      ;; environment equals the builder's (the world's recipe).
      (setq process-environment (copy-sequence (plist-get kept :environment))
            exec-path (copy-sequence (plist-get kept :exec-path))
            shell-file-name (plist-get kept :shell-file-name))
      ;; normal-top-level: $PWD stays when it names the startup directory.
      (let ((pwd (getenv-internal "PWD" initial-environment)))
        (setq process-environment (seq-remove (lambda (e) (string-prefix-p "PWD=" e)) process-environment))
        (when (and pwd (ignore-errors (equal (file-attributes (file-name-as-directory pwd))
                                             (file-attributes (file-name-as-directory default-directory)))))
          (push (concat "PWD=" pwd) process-environment)))
      ;; Every buffer starts in this process's directory (world_reinit),
      ;; but those init gave another directory.
      (let ((here (abbreviate-file-name default-directory)))
        (dolist (b (buffer-list))
          (with-current-buffer b
            (setq default-directory (or (cdr (assq b (plist-get kept :directories))) here))))
        (setq-default default-directory here))
      ;; Each timer as far ahead of now as it was of the capture.
      (let ((delta (time-subtract now (plist-get kept :time))))
        (dolist (timer timer-list)
          (setf (timer--time timer) (time-add (timer--time timer) delta))))
      ;; The terminal's size, which the display record says.
      (setq romacs-display (plist-put (plist-put (copy-sequence romacs-display) :pixel-width cols) :pixel-height rows))
      (setq before-init-time now
            command-line-default-directory default-directory
            command-line-args (cons (expand-file-name invocation-name invocation-directory) args))
      (neomacs--init-world-reload-state)
      (setq neomacs--init-world nil
            neomacs-init-world-restored t)
      ;; normal-top-level, from where the builder stopped.
      (unwind-protect
          (startup--command-line-after-init)
        (startup--after-command-line face-font-rescale-alist))
      (startup--subprocess-terminal-environment))))

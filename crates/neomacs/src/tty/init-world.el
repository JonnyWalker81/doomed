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

  ;; A file init reads that later sessions rewrite (a history, a cache of
  ;; what the last session did) would stale the image after every working
  ;; session.  Such a file is not keyed when, and only when, the resume can
  ;; make what the image holds of it what init would have made of the file
  ;; as it is now: each entry of `neomacs-init-world-state' names the
  ;; variable that holds the file's name and the function that does that,
  ;; through the package's own load function or by resetting what the
  ;; package reads again when it next needs it.  Every other file stays
  ;; keyed: its change makes the image stale (`NEOMACS_WORLD_TRACE=1' names
  ;; each record that did).
  (defvar neomacs-init-world-state
    '(;; savehist-mode loads its file once, as it is turned on: loaded again.
      (savehist-file . neomacs--init-world-refresh-savehist)
      ;; transient.el's defvars read each file as the library loads: the
      ;; same forms again.  Nothing else reads them before a transient runs.
      (transient-history-file . neomacs--init-world-refresh-transient)
      (transient-values-file . neomacs--init-world-refresh-transient)
      (transient-levels-file . neomacs--init-world-refresh-transient)
      ;; treemacs restores its workspaces from the file once
      ;; (`treemacs--maybe-load-workspaces'): restored again if it had.
      (treemacs-persist-file . neomacs--init-world-refresh-treemacs)
      ;; Loaded when first needed (`bookmark-maybe-load-default-file',
      ;; `nsm-host-settings', org-persist's index): what was loaded is let
      ;; go, so the next need reads the file as it is now.
      (bookmark-default-file . neomacs--init-world-refresh-bookmark)
      (nsm-settings-file . neomacs--init-world-refresh-nsm)
      (org-persist-directory . neomacs--init-world-refresh-org-persist)
      ;; Read per LSP workspace (`dap--after-initialize'), never by init:
      ;; init only asks whether it exists, as `locate-user-emacs-file'
      ;; computes the default, whose answer is the same either way.
      (dap-breakpoints-file . ignore))
    "The state files the init world is not keyed on: (VARIABLE . REFRESH).
VARIABLE's value names a file (a directory when it ends in a slash) that
init may read and sessions rewrite; REFRESH, run as a restored session
resumes, makes the image's copy of it what init would make of the file
now.")

  (defun neomacs--init-world-state-files ()
    "The files `neomacs-init-world-state' names: the image is not keyed on them."
    ;; A record names a file as it was opened: either name, through links
    ;; or not.
    (let (files)
      (dolist (entry neomacs-init-world-state)
        (let* ((var (car entry))
               (f (and (boundp var) (symbol-value var))))
          (when (stringp f)
            (when (equal var 'org-persist-directory) (setq f (file-name-as-directory f)))
            (dolist (name (list (expand-file-name f) (file-truename f)))
              (unless (member name files) (push name files))))))
      files))

  (defun neomacs--init-world-reload-state ()
    "Refresh what the image holds of each state file (`neomacs-init-world-state')."
    (dolist (entry neomacs-init-world-state)
      (when (and (boundp (car entry)) (symbol-value (car entry)))
        (condition-case err (funcall (cdr entry) (car entry))
          (error (message "neomacs init world: refreshing %s: %S" (car entry) err))))))

  (defun neomacs--init-world-refresh-savehist (_var)
    (when (and (bound-and-true-p savehist-mode) (file-readable-p savehist-file))
      (load savehist-file nil t)))

  (defun neomacs--init-world-refresh-transient (var)
    (when (featurep 'transient)
      ;; transient-history-file holds transient-history's file, and so on.
      (set (intern (substring (symbol-name var) 0 -5))
           (transient--read-file-contents (symbol-value var)))))

  (defun neomacs--init-world-refresh-treemacs (_var)
    (when (and (fboundp 'treemacs--restore) (get 'treemacs :state-is-restored))
      (treemacs--restore)))

  (defun neomacs--init-world-refresh-bookmark (_var)
    (when (bound-and-true-p bookmark-bookmarks-timestamp)
      (setq bookmark-alist nil
            bookmark-bookmarks-timestamp nil)))

  (defun neomacs--init-world-refresh-nsm (_var)
    (when (boundp 'nsm-permanent-host-settings)
      (setq nsm-permanent-host-settings nil)))

  (defun neomacs--init-world-refresh-org-persist (_var)
    ;; org-persist reads its index when it next needs it, merged with the
    ;; disk's on every write.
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

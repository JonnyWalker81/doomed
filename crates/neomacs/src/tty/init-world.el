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

  (defvar neomacs-init-world-preload nil
    "Features to load into the init world besides those the init file loads.
A restored session has them at once, where it would otherwise load each
at its first use or in its first idle seconds.")

  (defvar neomacs--init-world-features nil
    "The features the init world holds.")

  (defun neomacs--init-world-preload-file ()
    "The file a session lists in what startup loaded that its image lacked."
    (expand-file-name "neomacs/preload-features.el" (or (getenv "XDG_CACHE_HOME") "~/.cache")))

  (defun neomacs--init-world-listed (key)
    "KEY's list in `neomacs--init-world-preload-file': `:features' startup
loaded that an image lacked, or `:avoid', those whose loading visits a file."
    (let ((file (neomacs--init-world-preload-file)))
      (and (file-readable-p file)
           (ignore-errors
             (with-temp-buffer
               (insert-file-contents file)
               (seq-filter #'symbolp (plist-get (read (current-buffer)) key)))))))

  (defun neomacs--init-world-list (features avoid)
    "Write FEATURES and AVOID to `neomacs--init-world-preload-file'."
    (ignore-errors
      (let ((file (neomacs--init-world-preload-file)))
        (make-directory (file-name-directory file) t)
        (with-temp-file file
          (let ((print-length nil) (print-level nil))
            (prin1 (list :features features :avoid avoid) (current-buffer)))))))

  (defun neomacs--init-world-refresh (&optional later)
    "Start the image's builder if the image is stale, in the launch's environment.
With LATER, a builder, ask again every 20 s for two minutes: its own
build has to end first."
    (let ((process-environment (seq-remove (lambda (e) (string-match-p "\\`ROMACS_WORLD_\\(BUILD\\|LOCK_FD\\)=" e))
                                           initial-environment))
          (exe (expand-file-name invocation-name invocation-directory))
          (cols (number-to-string (frame-width)))
          (rows (number-to-string (frame-height))))
      (if later
          (call-process "/bin/sh" nil 0 nil "-c"
                        "for i in 1 2 3 4 5 6; do sleep 20; \"$0\" --init-world-refresh \"$1\" \"$2\"; done" exe cols rows)
        (call-process exe nil 0 nil "--init-world-refresh" cols rows))))

  (defun neomacs--init-world-preload ()
    "Load what a session loads at startup or in its first idle seconds anyway.
Doom's `doom-incremental-packages' (magit, org and their dependencies,
which it otherwise loads one by one whenever the session is idle, and
drops when a key arrives meanwhile), `neomacs-init-world-preload', and
what earlier sessions found startup loading (`neomacs--init-world-note-loads').
As after startup: a library that asks whether init is over is told it is.

A feature whose loading visits a file (configuration that opens an Org
file once `org-agenda' is loaded) would make the image hold that file's
text and go stale with every change to it: such a feature is listed to
avoid, and the image built again without it."
    (let* ((avoid (neomacs--init-world-listed :avoid))
           (visited nil)
           (current nil)
           (watch (lambda (&rest _) (when current (add-to-list 'visited current))))
           (after-init-time (or after-init-time (current-time))))
      (advice-add 'find-file-noselect :before watch '((name . neomacs--init-world-preload)))
      (unwind-protect
          (dolist (feature (append (and (boundp 'doom-incremental-packages) (cdr doom-incremental-packages))
                                   neomacs-init-world-preload
                                   (neomacs--init-world-listed :features)))
            (unless (or (memq feature avoid) (featurep feature))
              (setq current feature)
              (condition-case err (require feature nil t)
                (error (message "neomacs init world: preloading %s: %S" feature err)))))
        (advice-remove 'find-file-noselect 'neomacs--init-world-preload))
      (when visited
        (neomacs--init-world-list (neomacs--init-world-listed :features) (append avoid visited))
        (neomacs--init-world-refresh t)))
    (setq neomacs--init-world-features (copy-sequence features)))

  (defun neomacs--init-world-loads-module-p (feature seen)
    "Whether loading FEATURE loads a dynamic module, itself or through a `require'.
A module's objects are its process's: an image cannot hold them."
    (let ((file (and (not (memq feature seen))
                     ;; What the image holds loaded without one.
                     (not (memq feature neomacs--init-world-features))
                     (ignore-errors (symbol-file feature 'provide)))))
      (and file
           (or (and module-file-suffix (string-suffix-p module-file-suffix file))
               (seq-some (lambda (entry)
                           (and (eq (car-safe entry) 'require)
                                (neomacs--init-world-loads-module-p (cdr entry) (cons feature seen))))
                         (cdr (assoc file load-history)))))))

  (defun neomacs--init-world-note-loads ()
    "List the features startup loaded that the image lacked, and rebuild it with them.
The list is a file the builder reads: an image built before it grew is stale."
    (let* ((listed (neomacs--init-world-listed :features))
           (avoid (neomacs--init-world-listed :avoid))
           (new (seq-filter (lambda (feature)
                              (and (not (memq feature neomacs--init-world-features))
                                   (not (memq feature listed))
                                   (not (memq feature avoid))
                                   ;; A theme is enabled, not required.
                                   (not (string-suffix-p "-theme" (symbol-name feature)))
                                   (locate-library (symbol-name feature))
                                   (not (neomacs--init-world-loads-module-p feature nil))))
                            features)))
      (when new
        (neomacs--init-world-list (append listed (reverse new)) avoid)
        (neomacs--init-world-refresh))))

  (defun neomacs--init-world-capture ()
    "Run startup up to the end of the init file, then keep what a resume needs.
Non-nil when startup reached the end of the init file."
    (setq command-line-args (list (expand-file-name invocation-name invocation-directory)))
    ;; `normal-top-level' compares every attribute of $PWD's directory with
    ;; the startup directory's, the home directory's size and modification
    ;; time among them, which any file made there changes: the image
    ;; would be stale at each launch.  $PWD is the launch's own, and the
    ;; resume asks the same question of it.
    (setq process-environment (seq-remove (lambda (e) (string-prefix-p "PWD=" e)) process-environment))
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
      (when reached (neomacs--init-world-preload))
      ;; A database init opened is this process's: closed, as Emacs's exit
      ;; closes it; the package opens it again at its next use.
      (run-hooks 'neomacs-init-world-capture-hook)
      ;; A process init or the preload started is this process's, which an
      ;; image cannot hold.  One that ends by itself (envrc's direnv export
      ;; in a directory with an `.envrc') gets a few seconds to finish and
      ;; run its sentinel; a server still running then (copilot's) is
      ;; deleted, as exiting Emacs deletes it, and its package starts it
      ;; again when the session needs it.
      (let ((deadline (+ (float-time) 5)))
        (while (and (seq-some #'process-live-p (process-list)) (< (float-time) deadline))
          (accept-process-output nil 0.05)))
      (mapc #'delete-process (process-list))
      ;; The killed children are reaped as the wait reads their exits.
      (dotimes (_ 20) (accept-process-output nil 0.05))
      reached))

  (defun neomacs--init-world-stage-trace ()
    "With NEOMACS_STAGE_TRACE set, say on stderr what each startup hook function costs.
Each function of the hooks startup runs from here on that takes a
millisecond or more: its hook, itself, when it started and how long it ran."
    (let ((start (float-time)))
      (dolist (hook '(after-init-hook tty-setup-hook emacs-startup-hook window-setup-hook doom-after-init-hook
                      doom-init-ui-hook doom-load-theme-hook doom-first-buffer-hook doom-first-file-hook
                      doom-first-input-hook doom-switch-buffer-hook doom-switch-window-hook find-file-hook
                      org-mode-hook text-mode-hook prog-mode-hook after-change-major-mode-hook
                      change-major-mode-after-body-hook window-configuration-change-hook
                      window-buffer-change-functions window-selection-change-functions post-command-hook))
        (when (and (boundp hook) (listp (default-value hook)))
          (set-default hook
                       (mapcar (lambda (f)
                                 (if (eq f t) f
                                   (lambda (&rest args)
                                     (let ((at (float-time)))
                                       (prog1 (apply f args)
                                         (let ((ms (* 1000 (- (float-time) at))))
                                           (when (>= ms 1)
                                             (princ (format "neomacs-stage: +%.0f ms %s %S %.1f ms\n" (* 1000 (- at start)) hook
                                                            (if (symbolp f) f 'lambda) ms)
                                                    #'external-debugging-output))))))))
                               (default-value hook)))))
      (when (functionp initial-buffer-choice)
        (let ((choice initial-buffer-choice))
          (setq initial-buffer-choice
                (lambda ()
                  (let ((at (float-time)))
                    (prog1 (funcall choice)
                      (princ (format "neomacs-stage: +%.0f ms initial-buffer-choice %.1f ms\n" (* 1000 (- at start))
                                     (* 1000 (- (float-time) at)))
                             #'external-debugging-output)))))))
      (add-hook 'window-setup-hook
                (lambda () (princ (format "neomacs-stage: +%.0f ms window-setup-hook starts\n" (* 1000 (- (float-time) start)))
                                  #'external-debugging-output)))))

  (defun neomacs--init-world-resume (args cols rows &optional session)
    "The rest of startup in a session restored from the init world.
ARGS are the command line's arguments; COLS and ROWS the terminal's size;
SESSION the environment variables that are this process's own."
    (let ((kept neomacs--init-world)
          (now (current-time)))
      ;; The environment lists as init left them; the launch's own
      ;; environment equals the builder's (the world's recipe).
      (setq process-environment (copy-sequence (plist-get kept :environment))
            exec-path (copy-sequence (plist-get kept :exec-path))
            shell-file-name (plist-get kept :shell-file-name))
      ;; What the terminal or the login gave this process (its window, its
      ;; agent socket), not the builder's.
      (dolist (name session)
        (unless (equal name "PWD")
          (let ((value (getenv-internal name initial-environment))
                (prefix (concat name "=")))
            (setq process-environment (seq-remove (lambda (e) (or (equal e name) (string-prefix-p prefix e))) process-environment))
            (when value (push (concat prefix value) process-environment)))))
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
      (when (getenv-internal "NEOMACS_STAGE_TRACE" initial-environment) (neomacs--init-world-stage-trace))
      ;; What startup and the first display loaded, not what the first
      ;; command goes on to load: once, before that command or after a moment.
      (let (noted)
        (letrec ((note (lambda ()
                         (remove-hook 'pre-command-hook note)
                         (unless noted
                           (setq noted t)
                           (neomacs--init-world-note-loads)))))
          (add-hook 'pre-command-hook note)
          (run-with-timer 0.5 nil note)))
      ;; normal-top-level, from where the builder stopped.
      (unwind-protect
          (startup--command-line-after-init)
        (startup--after-command-line face-font-rescale-alist))
      (startup--subprocess-terminal-environment))))

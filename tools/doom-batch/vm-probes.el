;;; vm-probes.el --- VM behaviours Doom needed fixed; output must match GNU's  -*- lexical-binding: t -*-
;; Run by tools/doom-batch/probes.sh under neomacs and GNU Emacs, which diffs them.

(defmacro probe (name &rest body)
  `(princ (format "%s: %S\n" ',name (condition-case err (progn ,@body) (error (list 'error err))))))

;; A head void when its function compiled is read again when reached
;; (Doom's package autoloads define a macro's autoload, then call it, in one body).
(defun late-a () (defmacro late-m (x) (list 'quote x)) (late-m void-arg))
(probe late-macro-defined-in-body (late-a))
(defun late-b () (late-n void-arg))
(defmacro late-n (x) (list 'quote x))
(probe late-macro-defined-after (late-b))
(defun late-c (x) (late-f x))
(defun late-f (x) (* 2 x))
(probe late-function (late-c 21))
(defun late-d () (late-void 1))
(probe late-still-void (late-d))
;; GNU's mutexes and condition variables, for the one thread.
(probe single-thread-mutex
  (let* ((m (make-mutex "m")) (c (make-condition-variable m "c")))
    (list (type-of m) (type-of c) (mutex-name m) (condition-name c) (eq (condition-mutex c) m)
          (condition-case e (mutex-unlock m) (error e))
          (progn (mutex-lock m) (mutex-lock m) (mutex-unlock m) (mutex-unlock m)
                 (condition-case e (mutex-unlock m) (error e)))
          (condition-case e (condition-notify c) (error e))
          (with-mutex m (condition-notify c t))
          (mutexp m) (condition-variable-p c))))
;; Functions GNU's simple.el has that evil calls; romacs's native line-move dropped them.
(probe line-move-to-column
  (with-temp-buffer (insert "abc\ndefgh\n") (goto-char 1) (forward-line 1) (line-move-to-column 3) (point)))
(probe buff-menu-preloaded (keymapp Buffer-menu-mode-map))
;; `require' insists on a suffix: a suffixless file earlier on load-path
;; (Doom's bin/org-capture) is passed over for the library after it.
(probe require-must-suffix
  (let* ((a (make-temp-file "probe-a" t)) (b (make-temp-file "probe-b" t))
         (load-path (list a b)))
    (with-temp-file (expand-file-name "probe-feat" a) (insert "#!/bin/sh\n"))
    (with-temp-file (expand-file-name "probe-feat.el" b) (insert ";;; -*- lexical-binding: t -*-\n(provide (quote probe-feat))\n"))
    (prog1 (list (require 'probe-feat) (file-name-nondirectory (symbol-file 'probe-feat 'provide)))
      (delete-directory a t) (delete-directory b t))))
;; A file's lexical-binding cookie decides its dialect: none (or nil) is
;; dynamic, GNU 31's default; romacs read every file lexically.
(defun probe--load-text (text)
  (let ((f (make-temp-file "probe-dialect" nil ".el")) (warning-minimum-log-level :emergency)
        (inhibit-message t) (warning-inhibit-types '((files missing-lexbind-cookie))))
    (with-temp-file f (insert text))
    (prog1 (load f nil t t) (delete-file f))))
(defvar probe-dialect nil)
(probe dialect-no-cookie
  (progn (probe--load-text "(setq probe-dialect (list lexical-binding (let (x) (add-to-list 'x 1) x) (let ((y 2)) (funcall (lambda () (boundp 'y))))))\n") probe-dialect))
(probe dialect-nil-cookie
  (progn (probe--load-text ";;; -*- lexical-binding: nil -*-\n(setq probe-dialect (list lexical-binding (let (x) (add-to-list 'x 1) x)))\n") probe-dialect))
(probe dialect-t-cookie
  (progn (probe--load-text ";;; x.el --- y  -*- mode: emacs-lisp; lexical-binding: t; -*-\n(setq probe-dialect (list lexical-binding (let ((y 2)) (funcall (lambda () (boundp 'y))))))\n") probe-dialect))
(probe dialect-shebang
  (progn (probe--load-text "#!/usr/bin/env emacs --script\n;; -*- lexical-binding: t -*-\n(setq probe-dialect lexical-binding)\n") probe-dialect))
;; GNU TRAMP's public method table and parse macro, over romacs-remote.
(probe tramp-public-api
  (progn (require 'tramp)
         (list (and (assoc "ssh" tramp-methods) t)
               (with-parsed-tramp-file-name "/ssh:alice@example.invalid:/etc/hosts" vec
                 (list vec-method vec-user vec-host vec-localname)))))
;; A file's load expands its forms' macros eagerly, through the compiler
;; macro that lets `eval-after-load' look inside a quoted FORM (Doom's
;; `modulep!' in a `use-package!' :config reads the module loading it).
(defvar probe-load-context 'call-time)
(defmacro probe-load-context () `',probe-load-context)
(probe eager-expansion-in-eval-after-load
  (require 'use-package)
  (let ((file (make-temp-file "probe-eager" nil ".el"
                              (concat ";;; -*- lexical-binding: t -*-\n"
                                      "(eval-after-load 'probe-eager-1 '(setq probe-eager-1 (probe-load-context)))\n"
                                      "(progn (eval-after-load 'probe-eager-2 '(setq probe-eager-2 (probe-load-context))))\n"
                                      "(setq use-package-expand-minimally t)\n"
                                      "(use-package probe-eager-3 :defer t :config (setq probe-eager-3 (probe-load-context)))\n"))))
    (defvar probe-eager-1 nil) (defvar probe-eager-2 nil) (defvar probe-eager-3 nil)
    (let ((probe-load-context 'load-time)) (load file nil t))
    (delete-file file)
    ;; Outside a load, `provide' runs the forms at once.
    (let ((load-file-name nil)) (dolist (f '(probe-eager-1 probe-eager-2 probe-eager-3)) (provide f)))
    (list probe-eager-1 probe-eager-2 probe-eager-3)))
;; A call compiled while its head is an autoload of a function reads the
;; cell again when reached, as eval_sub does: the head may be a macro by
;; then, or its file may define one (Doom's `use-package! :commands' of
;; evil-easymotion's `evilem-create', expanded in its after-load forms).
(autoload 'probe-auto-later "probe-auto-nonexistent" nil t)
(defvar probe-auto-closure (lambda () (probe-auto-later 1)))
(defmacro probe-auto-later (x) `'(,x later))
(probe late-macro-over-autoload-stub (funcall probe-auto-closure))
(defvar probe-auto-dir (make-temp-file "probe-auto" t))
(with-temp-file (expand-file-name "probe-auto-lib.el" probe-auto-dir)
  (insert ";;; -*- lexical-binding: t -*-\n(defmacro probe-auto-loaded (x) `'(,x loaded))\n"))
(push probe-auto-dir load-path)
(autoload 'probe-auto-loaded "probe-auto-lib" nil t)
(defvar probe-auto-loader (lambda () (probe-auto-loaded 2)))
(probe late-macro-loaded-by-autoload (funcall probe-auto-loader))
;; GNU makes `features' non-special (fns.c `Fmake_var_non_special'): a
;; `let' of it in lexical code is lexical.  treesit's font-lock validator
;; binds one around `display-warning', whose buffer's mode hooks `require'.
(probe features-not-special
  (list (special-variable-p 'features) (special-variable-p 'top-level) (special-variable-p 'values)
        (let ((features "not a list")) (list (stringp features) (featurep 'emacs) (condition-case e (require 'subr-x) (error e))))))
;; callint.c's reading codes (`c' too, which evil-surround's `cs' reads
;; with; in batch its prompt echoes to stderr, so the tty suite's
;; editing/surround checks that one).
(probe interactive-reading-codes
  (list (let ((unread-command-events (list ?\C-x ?\C-f))) (call-interactively (lambda (k) (interactive "k") k)))
        (let ((unread-command-events (list ?\C-x ?\C-f))) (call-interactively (lambda (k) (interactive "K") k)))
        (let ((current-prefix-arg 7)) (call-interactively (lambda (n) (interactive "N") n)))))
;; Org's date prompt (`org-read-date', the agenda) reads `calendar-setup',
;; which romacs's own calendar.el dropped.
(probe calendar-setup-defined
  (progn (require 'calendar) (list (boundp 'calendar-setup) (default-value 'calendar-setup))))

;; A child's exit shows in `process-status' with no wait in between: GNU's
;; SIGCHLD handler records it.  rustic's format-on-save loops on exactly this.
(probe process-status-sees-exit-unwaited
  (let ((p (let ((process-connection-type nil)) (start-process "probe-true" nil "true")))
        (end (+ (float-time) 3)))
    (while (and (eq (process-status p) 'run) (< (float-time) end)))
    (process-status p)))

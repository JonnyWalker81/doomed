;;; site-start.el --- the Doom sandbox's guards, before early-init  -*- lexical-binding: t -*-

;; GNU's startup loads `site-run-file' (this file) before early-init
;; (startup.el `command-line'); tools/doom-tty.py puts its directory first
;; on EMACSLOADPATH, so neomacs and GNU Emacs, the oracle, load it alike.
;; Each function named here would reach outside the sandbox when the
;; user's config calls it (the keychain, Copilot's login and server); it
;; says it was skipped instead, as tools/doom-batch/harness.el records it.

(dolist (name '(keychain-refresh-environment
                copilot-mode global-copilot-mode copilot-login copilot--start-agent
                jr/copilot-maybe-enable))
  (advice-add name :override
              (lambda (&rest _) (message "doom-sandbox: skipped %s" name) nil)
              '((name . doom-sandbox))))

;; No language server unless the run asks for one (DOOM_TTY_LSP, set by
;; tools/tty-check/dev_check.py, which reaps the servers it starts): the
;; config's `+lsp' modules would start rust-analyzer on any .rs file
;; (tools/bench/bench.py's; the Neovim side is held back the same way).
;; With servers allowed: the user's config-direnv.el holds `lsp' back
;; while `envrc--running', a variable of an envrc newer than the one
;; installed (0.12, e4f9fd7, which has no async export), so `lsp' signals
;; void-variable in every envrc buffer, in GNU as here.  Defined as
;; "no export running", which is what that envrc always does.
(when (getenv "DOOM_TTY_LSP")
  (defvar envrc--running nil))
(unless (getenv "DOOM_TTY_LSP")
  (dolist (name '(lsp! lsp lsp-deferred))
    (advice-add name :override
                (lambda (&rest _) (message "doom-sandbox: skipped %s" name) nil)
                '((name . doom-sandbox)))))

;; This file shadows the `site-start' the editor would load otherwise
;; (nix's, under GNU here): that one loads after the guards.
(let ((load-path (remove (directory-file-name (file-name-directory load-file-name)) load-path)))
  (load "site-start" t t))

;; tools/tty-check/doom_check.py's planted config error: the user's
;; config.el signals as it finishes loading, as a broken config would, and
;; the session must go on as GNU+Doom's does.  Doom loads it by DOOMDIR's
;; true name.  (`doom-load' drops the error unless the file's true name is
;; under `doom-user-dir', which a home-manager link into /nix/store is
;; not: GNU and neomacs both go on silently with the user's config.)
(when (getenv "DOOM_TTY_PLANT_CONFIG_ERROR")
  (advice-add 'load :after
              (lambda (file &rest _)
                (when (and (equal (file-name-base file) "config")
                           (string-prefix-p (file-truename (file-name-as-directory (getenv "DOOMDIR"))) file))
                  (message "doom-tty: raising the planted config error")
                  (error "doom-tty planted config error")))
              '((name . doom-tty-plant))))

;; tools/tty-check/dev_check.py waits, without typing, for Doom's idle
;; loader before its first key: `doom-load-packages-incrementally' drops a
;; package for the session when input arrives while it loads (its
;; `while-no-input' answers t, as when the load finished), in GNU as here.
;; This writes the named file once every incremental package is loaded.
(when-let* ((done (getenv "DOOM_TTY_IDLE_LOADED")))
  (add-hook 'doom-after-init-hook
            (lambda ()
              (let (timer)
                (setq timer
                      (run-with-timer
                       1 1 (lambda ()
                             (when (seq-every-p #'featurep (cdr doom-incremental-packages))
                               (cancel-timer timer)
                               (write-region "" nil done nil 'silent)))))))))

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

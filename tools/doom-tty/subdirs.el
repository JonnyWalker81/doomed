;;; subdirs.el --- keep tools/doom-tty first on load-path  -*- lexical-binding: t -*-

;; GNU loads each load-path directory's subdirs.el in order at startup.
;; nix's emacsWithPackages site-lisp has one that prepends that directory,
;; which would shadow site-start.el here; tools/doom-tty.py lists this
;; directory after it, so this one runs later and moves it back in front.
(let ((here (directory-file-name (file-name-directory load-file-name))))
  (setq load-path (cons here (delete here load-path))))

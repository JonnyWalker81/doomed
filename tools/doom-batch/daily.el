;;; daily.el --- the user's daily packages, loaded and asked to work  -*- lexical-binding: t -*-
;; Stage d of harness.el, after Doom and the user config have loaded.  Each
;; check writes "NAME<TAB>VALUE" to DOOM_HARNESS_RESULTS; doom-batch.py diffs
;; the file between neomacs and GNU Emacs.

(defun daily--result (name value)
  (let ((coding-system-for-write 'utf-8-unix))
    (write-region (format "%s\t%s\n" name (replace-regexp-in-string "\n" "\\\\n" (format "%S" value)))
                  nil (getenv "DOOM_HARNESS_RESULTS") 'append 'silent)))

(defmacro daily-check (name &rest body)
  "Record BODY's value as NAME, or the error it signals."
  (declare (indent 1))
  `(daily--result ',name (condition-case err
                             (handler-bind ((error #'doom-harness--note-signal))
                               (setq doom-harness--context nil)
                               ,@body)
                           (error (doom-harness--record "daily.el" ',name err)
                                  (list 'error err)))))

;;; evil
(daily-check evil-require (progn (require 'evil) (featurep 'evil)))
(daily-check evil-mode (progn (evil-mode 1) evil-mode))
(defun daily--evil (keys)
  "The text after typing KEYS in normal state over a fixed buffer."
  (let ((buf (get-buffer-create "*daily-evil*")))
    (switch-to-buffer buf)
    (erase-buffer)
    (insert "alpha beta\ngamma delta\nepsilon zeta\nfinal line\n")
    (goto-char (point-min))
    (text-mode)
    (evil-local-mode 1)
    (evil-normal-state)
    (execute-kbd-macro (kbd keys))
    (list (buffer-substring-no-properties (point-min) (point-max)) (point) evil-state)))
(daily-check evil-dd (daily--evil "dd"))
(daily-check evil-ciw (daily--evil "w ciw NEW <escape>"))
(daily-check evil-ciw-dot (daily--evil "ciwONE <escape> j0 ."))
(daily-check evil-dd-dot-u (daily--evil "dd . u"))
(daily-check evil-visual-yank-paste (daily--evil "vey G p"))

;;; magit
(daily-check magit-require (progn (require 'magit) (featurep 'magit)))
(defvar daily--repo (make-temp-file "daily-repo" t))
(daily-check magit-git-string
  (let ((default-directory (file-name-as-directory daily--repo))
        (process-environment (append '("GIT_AUTHOR_NAME=daily" "GIT_AUTHOR_EMAIL=d@example.invalid"
                                       "GIT_COMMITTER_NAME=daily" "GIT_COMMITTER_EMAIL=d@example.invalid"
                                       "GIT_CONFIG_GLOBAL=/dev/null" "GIT_CONFIG_NOSYSTEM=1")
                                     process-environment)))
    (call-process "git" nil nil nil "init" "-q" "-b" "main")
    (with-temp-file "README" (insert "hello\n"))
    (call-process "git" nil nil nil "add" "README")
    (call-process "git" nil nil nil "commit" "-q" "-m" "first commit")
    (list (magit-git-string "rev-parse" "--abbrev-ref" "HEAD")
          (magit-git-string "log" "-1" "--format=%s")
          (magit-git-lines "ls-files")
          (length (magit-rev-verify "HEAD^{commit}"))
          (and (magit-toplevel) t))))

;;; org
(daily-check org-require (progn (require 'org) (featurep 'org)))
(daily-check org-element-parse
  (with-temp-buffer
    (insert "#+title: Daily\n* TODO First :work:\nSCHEDULED: <2026-12-10 Thu>\nSome *bold* text.\n** Child\n- item one\n- [X] item two\n* DONE Second\n#+begin_src emacs-lisp\n(+ 1 2)\n#+end_src\n| a | b |\n|---+---|\n| 1 | 2 |\n")
    (org-mode)
    (let ((tree (org-element-parse-buffer)))
      (list (org-element-map tree 'headline
              (lambda (h) (list (org-element-property :raw-value h)
                                (org-element-property :todo-keyword h)
                                (org-element-property :level h)
                                (org-element-property :tags h))))
            (org-element-map tree '(src-block table item bold planning) #'org-element-type)
            (org-element-map tree 'keyword (lambda (k) (org-element-property :value k)))))))

;;; completion stack
(daily-check vertico-require (progn (require 'vertico) (vertico-mode 1) vertico-mode))
(daily-check orderless-filter
  (progn (require 'orderless) (orderless-filter "al be" '("alpha beta" "beta alpha" "gamma"))))
(daily-check consult-require (progn (require 'consult) (fboundp 'consult-line)))
(daily-check corfu-require (progn (require 'corfu) (global-corfu-mode 1) global-corfu-mode))

;;; lsp
(daily-check lsp-mode-require (progn (require 'lsp-mode) (fboundp 'lsp)))

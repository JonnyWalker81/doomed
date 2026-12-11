;;; romacs-menus-editing.el --- Curated editing menus  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; Mode menus for Org, programming, Emacs Lisp, Markdown, text and shell.
;; The mode-menu registry derives prefix pages from their real prefix keys.

;;; Code:

(require 'keymap-popup)
(require 'org)

(declare-function byte-compile-file "bytecomp" (filename &optional load))
(declare-function edebug-defun "loaddefs" (&optional noeval))
(declare-function eglot-code-actions "eglot" (beg &optional end action-kind interactive))
(declare-function eglot-format-buffer "eglot" ())
(declare-function eglot-rename "eglot" (newname))
(declare-function eldoc "eldoc")
(autoload 'ert "ert" nil t)
(declare-function executable-interpret "executable" (command))
(declare-function flymake-goto-next-error "flymake" (&optional n filter interactive))
(declare-function flymake-goto-prev-error "flymake" (&optional n filter interactive))
(declare-function flymake-show-buffer-diagnostics "flymake" (&optional diagnostic))
(declare-function ispell-word "ispell" (&optional following quietly _continue region))
(declare-function org-attach "org-attach" ())
(declare-function org-clock-in "org-clock" (&optional select start-time))
(declare-function org-clock-out "org-clock" (&optional switch-to-state fail-quietly at-time))
(declare-function org-export-dispatch "ox" (&optional arg))
(declare-function pp-macroexpand-last-sexp "pp" (arg))
(declare-function romacs-markdown-align-table "romacs-markdown-mode" ())
(declare-function romacs-markdown-ctrl-c-ctrl-c "romacs-markdown-mode" ())
(declare-function romacs-markdown-edit-code "romacs-markdown-code" ())
(declare-function romacs-markdown-follow-link "romacs-markdown-links" ())
(declare-function romacs-markdown-insert-item "romacs-markdown-mode" ())
(declare-function romacs-markdown-insert-link "romacs-markdown-links" (&optional arg))
(declare-function romacs-markdown-toggle-link-display "romacs-markdown" ())
(declare-function romacs-markdown-view-mode "romacs-markdown-mode" ())
(declare-function sh-beginning-of-command "sh-script" ())
(declare-function sh-case "sh-script")
(declare-function sh-end-of-command "sh-script" ())
(declare-function sh-execute-region "sh-script" (start end &optional flag))
(declare-function sh-for "sh-script")
(declare-function sh-function "sh-script")
(declare-function sh-if "sh-script")
(declare-function sh-send-line-or-region-and-step "sh-script" ())
(declare-function sh-show-shell "sh-script" ())
(declare-function sh-while "sh-script")
(declare-function smie-config-guess "smie" ())
(declare-function smie-config-set-indent "smie" ())
(declare-function smie-config-show-indent "smie" (&optional arg))

(defvaralias 'romacs-menus-org-map 'org-mode-map)

(keymap-popup-annotate org-mode-map
  :description "Org" :exit-key "C-g"
  :group "Structure & Outline"
  org-cycle "Cycle visibility"
  org-meta-return "Insert heading or item"
  org-narrow-to-subtree "Narrow to subtree"
  :group "TODO & Schedule"
  org-todo "Change TODO state"
  org-schedule "Schedule task"
  org-deadline "Set deadline"
  org-set-tags-command "Set tags"
  :group "Links & Attach"
  org-insert-link "Insert link"
  org-open-at-point "Open link"
  org-attach "Manage attachments"
  :row
  :group "Navigate & Headings"
  org-next-visible-heading "Next heading"
  org-previous-visible-heading "Previous heading"
  org-up-heading "Parent heading"
  :group "Blocks & Tables"
  org-edit-special "Edit block"
  org-ctrl-c-ctrl-c "Run or refresh"
  org-table-field-info ("Show table field" :if #'org-at-table-p)
  :group "Clock & Export"
  org-clock-in "Clock in"
  org-clock-out "Clock out"
  org-export-dispatch "Export document")

(keymap-popup-define romacs-menus-prog-map
  "Menu for navigating, editing and building programs."
  :description "Programming" :exit-key "C-g" :popup-key "?"
  :group "Navigate & Xref"
  "d" ("Find definition" xref-find-definitions)
  "b" ("Go back" xref-go-back)
  "r" ("Find references" xref-find-references)
  "i" ("Jump to symbol" imenu)
  :group "Edit & Format"
  ";" ("Toggle comment" comment-dwim)
  "=" ("Indent region" indent-region)
  "f" ("Fill paragraph" fill-paragraph)
  :group ("Diagnostics" :if (lambda () (bound-and-true-p flymake-mode)))
  "n" ("Next error" flymake-goto-next-error)
  "p" ("Previous error" flymake-goto-prev-error)
  "D" ("Show diagnostics" flymake-show-buffer-diagnostics)
  :group ("LSP" :if (lambda () (bound-and-true-p eglot--managed-mode)))
  "R" ("Rename symbol" eglot-rename)
  "a" ("Code actions" eglot-code-actions)
  "F" ("Format buffer" eglot-format-buffer)
  "h" ("Show documentation" eldoc)
  :group "Build"
  "c" ("Compile project" compile)
  "C" ("Compile again" recompile))

(keymap-popup-define romacs-menus-elisp-map
  "Menu for evaluating, navigating and testing Emacs Lisp."
  :description "Emacs Lisp" :exit-key "C-g" :popup-key "?"
  :group "Eval"
  "e" ("Eval defun" eval-defun)
  "s" ("Eval last sexp" eval-last-sexp)
  "B" ("Eval buffer" eval-buffer)
  "r" ("Eval region" eval-region)
  "m" ("Expand last macro" pp-macroexpand-last-sexp)
  :group "Navigate & Docs"
  "d" ("Find definition" xref-find-definitions)
  "b" ("Go back" xref-go-back)
  "h" ("Describe symbol" describe-symbol)
  "i" ("Jump to symbol" imenu)
  :group "Debug & Test"
  "D" ("Instrument defun" edebug-defun)
  "t" ("Run ERT tests" ert)
  "p" ("Check parentheses" check-parens)
  "c" ("Byte-compile file" byte-compile-file)
  :group "Edit"
  "=" ("Reindent sexp" indent-pp-sexp)
  ";" ("Toggle comment" comment-dwim)
  "M" ("Mark defun" mark-defun)
  "I" ("Indent region" indent-region))

(keymap-popup-define romacs-menus-markdown-map
  "Menu for navigating, editing and previewing Markdown."
  :description "Markdown" :exit-key "C-g" :popup-key "?"
  :group "Structure & Headings"
  "C-c C-n" ("Next heading" outline-next-visible-heading)
  "C-c C-p" ("Previous heading" outline-previous-visible-heading)
  "C-c C-u" ("Parent heading" outline-up-heading)
  "i" ("Jump to heading" imenu)
  :group "Links & Images"
  "C-c C-l" ("Insert link" romacs-markdown-insert-link)
  "C-c C-o" ("Follow link" romacs-markdown-follow-link)
  "C-c C-x C-l" ("Toggle link display" romacs-markdown-toggle-link-display)
  :group "Formatting & Lists"
  "l" ("Insert list item" romacs-markdown-insert-item)
  "f" ("Fill paragraph" fill-paragraph)
  "t" ("Align table" romacs-markdown-align-table)
  :group "Blocks & Preview"
  "C-c '" ("Edit code block" romacs-markdown-edit-code)
  "C-c C-c" ("Run or align" romacs-markdown-ctrl-c-ctrl-c)
  "v" ("Read-only preview" romacs-markdown-view-mode))

(keymap-popup-define romacs-menus--plain-text-map
  "Menu for formatting and navigating plain text."
  :description "Text" :exit-key "C-g" :popup-key "?"
  :group "Format & Fill"
  "f" ("Fill paragraph" fill-paragraph)
  "F" ("Fill region" fill-region)
  "c" ("Center region" center-region)
  "w" ("Set fill column" set-fill-column)
  :group "Paragraphs & Movement"
  "n" ("Next paragraph" forward-paragraph)
  "p" ("Previous paragraph" backward-paragraph)
  "m" ("Mark paragraph" mark-paragraph)
  :group "Spelling & Case"
  "s" ("Check spelling" ispell-word)
  "u" ("Uppercase text" upcase-dwim)
  "l" ("Lowercase text" downcase-dwim)
  "C" ("Capitalize text" capitalize-dwim))

(defun romacs-menus-text-map ()
  "Return the text menu, including Markdown on the first lazy lookup."
  (if (derived-mode-p 'romacs-markdown-mode)
      romacs-menus-markdown-map
    romacs-menus--plain-text-map))


(keymap-popup-define romacs-menus-sh-map
  "Menu for editing and running shell scripts."
  :description "Shell script" :exit-key "C-g" :popup-key "?"
  :group ("Structure & Constructs" :if (lambda () (derived-mode-p 'sh-mode)))
  "C-c (" ("Insert function" sh-function)
  "C-c C-i" ("Insert if statement" sh-if)
  "C-c C-f" ("Insert for loop" sh-for)
  "C-c C-w" ("Insert while loop" sh-while)
  "C-c C-c" ("Insert case statement" sh-case)
  :group ("Structure & Constructs" :if (lambda () (derived-mode-p 'bash-ts-mode)))
  "[" ("Start of function" beginning-of-defun)
  "]" ("End of function" end-of-defun)
  "m" ("Mark function" mark-defun)
  :group "Execute & Check"
  "x" ("Run script" executable-interpret)
  "r" ("Run region" sh-execute-region)
  "C-c C-n" ("Send and step" sh-send-line-or-region-and-step
             :if (lambda () (derived-mode-p 'sh-mode)))
  "C-c C-z" ("Show shell" sh-show-shell
             :if (lambda () (derived-mode-p 'sh-mode)))
  "D" ("Show diagnostics" flymake-show-buffer-diagnostics
       :if (lambda () (bound-and-true-p flymake-mode)))
  :group "Indent"
  "=" ("Indent region" indent-region)
  "s" ("Show indent rules" smie-config-show-indent
       :if (lambda () (derived-mode-p 'sh-mode)))
  "C-c =" ("Set indent rule" smie-config-set-indent
           :if (lambda () (derived-mode-p 'sh-mode)))
  "C-c >" ("Learn indentation" smie-config-guess
           :if (lambda () (derived-mode-p 'sh-mode)))
  :group "Navigate"
  "b" ("Start of command" sh-beginning-of-command)
  "e" ("End of command" sh-end-of-command)
  "i" ("Jump to symbol" imenu))

(provide 'romacs-menus-editing)
;;; romacs-menus-editing.el ends here

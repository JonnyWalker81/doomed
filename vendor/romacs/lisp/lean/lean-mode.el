;;; lean-mode.el --- Editing Lean 4, served by Lean's own language server  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; A major mode for Lean 4.  Eglot runs Lean's server for it: `lake
;; serve' in a Lake project, `lean --server' for a file alone, from the
;; toolchain the project pins (lean-toolchain.el).  The server gives the
;; diagnostics (Flymake), the colours past the keywords here (semantic
;; tokens), hover, completion and definitions; `lean-goal-toggle' shows
;; the goal at point.  The input method "Lean" types Lean's symbols
;; (\to →).  A file with no toolchain to serve it says so once and is
;; edited without a server.
;;
;; Upstream's lean4-mode names stay usable: `lean4-mode' and
;; `lean4-mode-hook' are this mode's.

;;; Code:

(require 'eglot)
(require 'lean-toolchain)
(require 'lean-goal)
(require 'lean-input)

(defgroup lean nil
  "Editing Lean 4."
  :group 'languages)

(defcustom lean-input-method "Lean"
  "The input method a Lean buffer starts with, or nil for none."
  :type '(choice (const :tag "None" nil) string))

(defcustom lean-start-server t
  "Whether a Lean buffer starts Lean's language server through Eglot."
  :type 'boolean)

(defvar lean-mode-syntax-table
  (let ((table (make-syntax-table)))
    ;; -- to the end of the line, and /- -/, nested.
    (modify-syntax-entry ?- ". 123" table)
    (modify-syntax-entry ?/ ". 14n" table)
    (modify-syntax-entry ?\n ">" table)
    (dolist (char '(?_ ?' ?! ??))
      (modify-syntax-entry char "_" table))
    (modify-syntax-entry ?. "." table)
    (modify-syntax-entry ?| "." table)
    (modify-syntax-entry ?« "(»" table)
    (modify-syntax-entry ?» ")«" table)
    (modify-syntax-entry ?⟨ "(⟩" table)
    (modify-syntax-entry ?⟩ ")⟨" table)
    table)
  "Syntax table of `lean-mode'.")

(defconst lean-declaration-keywords
  '("theorem" "lemma" "def" "abbrev" "instance" "structure" "class"
    "inductive" "coinductive" "axiom" "opaque")
  "Keywords that begin a declaration, its name, when it has one, after them.")

(defconst lean-keywords
  '("namespace" "section" "end" "open" "export" "import" "variable" "universe"
    "attribute" "set_option" "mutual" "deriving" "where" "extends" "with"
    "noncomputable" "private" "protected" "partial" "unsafe" "local" "scoped"
    "public" "meta" "nonrec" "termination_by" "decreasing_by" "omit" "include"
    "initialize" "builtin_initialize" "declare_syntax_cat" "example" "macro"
    "macro_rules" "syntax" "elab" "elab_rules" "notation" "infix" "infixl"
    "infixr" "prefix" "postfix"
    "fun" "λ" "let" "have" "show" "from" "if" "then" "else" "match" "do" "by"
    "at" "calc" "return" "for" "in" "unless" "try" "catch" "finally" "mut"
    "break" "continue" "suffices" "obtain" "forall" "exists" "∀" "∃")
  "Lean's other keywords.")

(defvar lean-font-lock-keywords
  `((,(concat "\\_<" (regexp-opt lean-declaration-keywords t)
              "\\_>[ \t\n]+\\(\\(?:\\sw\\|\\s_\\)\\(?:\\sw\\|\\s_\\|\\.\\)*\\)")
     (1 font-lock-keyword-face) (2 font-lock-function-name-face))
    (,(concat "\\_<" (regexp-opt (append lean-declaration-keywords lean-keywords) t) "\\_>")
     . font-lock-keyword-face)
    ("\\_<\\(sorry\\|admit\\)\\_>" . font-lock-warning-face)
    ("\\_<\\(Type\\|Prop\\|Sort\\)\\_>" . font-lock-type-face)
    ("^[ \t]*\\(#[a-z_]+\\)" 1 font-lock-preprocessor-face)
    ("@\\[[^]]*\\]" . font-lock-preprocessor-face)
    ("\\_<[0-9][0-9.]*\\_>" . font-lock-constant-face))
  "Keyword highlighting of `lean-mode': Lean's server colours the rest.")

;;; Indentation

(defconst lean--opener-regexp
  (concat "\\(?:\\_<\\(?:by\\|do\\|where\\|then\\|else\\|calc\\)\\|:=\\|=>\\)"
          "[ \t]*\\(?:--.*\\)?$")
  "What a line ends with that opens a block below it.")

(defun lean--indentation ()
  "The column the current line is indented to: the previous non-blank
line's, two more when that one opens a block (`lean--opener-regexp')."
  (save-excursion
    (beginning-of-line)
    (if (not (re-search-backward "[^ \t\n]" nil t))
        0
      (+ (current-indentation)
         (if (progn (beginning-of-line) (looking-at (concat ".*" lean--opener-regexp))) 2 0)))))

(defun lean-indent-line ()
  "Indent the current line to `lean--indentation', keeping point in
its text; a line inside a comment or string is left as it is."
  (unless (nth 8 (save-excursion (syntax-ppss (line-beginning-position))))
    (let ((offset (- (current-column) (current-indentation))))
      (indent-line-to (lean--indentation))
      (when (> offset 0) (move-to-column (+ (current-indentation) offset))))))

;;; The server

(defvar lean--told nil
  "The toolchain problems this session has already told, so each is told
once (`lean-toolchain-problem').")

(defun lean--root ()
  "The Lean project of the current buffer's file, else its directory."
  (or (lean-project-root default-directory) (file-name-as-directory default-directory)))

(defun lean--lsp-project (dir)
  "The project Eglot serves a Lean file in DIR as, for
`project-find-functions': the Lean project's root, while Eglot asks."
  (when-let* ((root (and eglot-lsp-context (lean-project-root dir))))
    (cons 'transient root)))

(defun lean--program (name)
  "The program NAME of the current buffer's toolchain; a `user-error'
saying what is missing when it has none."
  (let ((toolchain (lean-toolchain (lean--root))))
    (or (lean-toolchain-program toolchain name)
        (user-error "%s" (or (lean-toolchain-problem toolchain)
                             (format "Lean: this toolchain has no `%s'" name))))))

(defun lean--server-contact (_interactive)
  "How Eglot starts Lean's server for the current buffer: `lake serve' in
a Lake project, else `lean --server', from the buffer's toolchain."
  (if (lean-lake-project-p (lean--root))
      (list (lean--program "lake") "serve")
    (list (lean--program "lean") "--server")))

(defun lean--start-server ()
  "Start Lean's server for the current buffer through Eglot, when
`lean-start-server' says so and its toolchain can serve this local
file; else say what is missing, once a session.  For
`hack-local-variables-hook': directory and file variables, and the
mode's hooks, have had their say."
  (when (and lean-start-server buffer-file-name (not (file-remote-p default-directory))
             (file-directory-p default-directory))
    (if-let* ((problem (lean-toolchain-problem (lean-toolchain (lean--root)))))
        (unless (member problem lean--told)
          (push problem lean--told)
          (message "%s" problem))
      (eglot-ensure))))

;;; The mode

(defvar-keymap lean-mode-map
  :doc "Keys of `lean-mode'."
  "C-c C-i" #'lean-goal-toggle
  "C-c C-c" #'lean-build)

(defun lean-build ()
  "Build the current Lean project with `lake build', in a compilation
buffer."
  (interactive nil lean-mode)
  (let* ((lake (lean--program "lake"))
         (default-directory (lean--root)))
    (compile (concat (shell-quote-argument lake) " build"))))

;;;###autoload
(defvaralias 'lean4-mode-hook 'lean-mode-hook)

;;;###autoload
(define-derived-mode lean-mode prog-mode "Lean"
  "Major mode for Lean 4.
Lean's server, through Eglot, gives diagnostics, colours, hover,
completion and definitions; \\[lean-goal-toggle] shows the goal at point,
and \\[lean-build] builds the project.  The input method
`lean-input-method' types Lean's symbols: \\to gives →.

\\{lean-mode-map}"
  (setq-local comment-start "-- ")
  (setq-local comment-start-skip "\\(?:--+\\|/-+\\)[ \t]*")
  (setq-local comment-end "")
  (setq-local font-lock-defaults '(lean-font-lock-keywords))
  (setq-local indent-line-function #'lean-indent-line)
  ;; Indentation is meaning in Lean: RET indents the new line only.
  (setq-local electric-indent-inhibit t)
  (setq-local eglot-extend-to-xref t)
  ;; Lake may build before it answers: never wait for it while the file
  ;; opens, and Flymake shows its diagnostics as they come.
  (setq-local eglot-sync-connect nil)
  (add-hook 'project-find-functions #'lean--lsp-project nil t)
  (add-hook 'post-command-hook #'lean-goal--follow nil t)
  ;; A goal asked for before the server came is asked for again.
  (add-hook 'eglot-managed-mode-hook #'lean-goal--follow nil t)
  (when lean-input-method (activate-input-method lean-input-method))
  (add-hook 'hack-local-variables-hook #'lean--start-server nil t))

;;;###autoload
(defalias 'lean4-mode #'lean-mode)

;;;###autoload (add-to-list 'auto-mode-alist '("\\.lean\\'" . lean-mode))

(add-to-list 'eglot-server-programs '((lean-mode :language-id "lean4") . lean--server-contact))

(provide 'lean-mode)
;;; lean-mode.el ends here

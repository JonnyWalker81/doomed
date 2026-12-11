;;; nerd-icons.el --- nerd-icons' API over Romacs's icons  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>
;; Version: 0.1.0

;;; Commentary:
;; The API of nerd-icons (https://github.com/rainstormstudio/nerd-icons.el)
;; that packages such as doom-modeline and magit call, over Romacs's icons
;; (romacs-icons.el): each glyph set's function (`nerd-icons-mdicon', ...),
;; the icons of files, directories, modes and buffers, the faces themes
;; style, and the user-override alists packages add to.  The glyphs are
;; Romacs Icons', at the codepoints and under the names Nerd Fonts gives
;; them, in any glyph set's function.  `:v-adjust' changes nothing: Romacs
;; Icons centres each glyph in its cell.  While `romacs-icons-mode' is off,
;; every icon is "".

;;; Code:

(require 'romacs-icons)

(defgroup nerd-icons nil
  "nerd-icons' API over Romacs's icons."
  :group 'romacs-icons
  :prefix "nerd-icons-")

(defgroup nerd-icons-faces nil
  "nerd-icons' faces, over Romacs's icon hues."
  :group 'nerd-icons
  :group 'faces)

(defcustom nerd-icons-color-icons t
  "Whether icons have their colours."
  :type 'boolean)

(defcustom nerd-icons-scale-factor 1.0
  "How much larger than the text icons are."
  :type 'number)

(defcustom nerd-icons-default-adjust 0.0
  "Unused: Romacs Icons centres each glyph in its cell."
  :type 'number)

(defcustom nerd-icons-font-family "Romacs Icons"
  "The family icons are drawn in, which Romacs builds in."
  :type 'string)

;; nerd-icons' faces, each a Romacs hue's, for themes that style them.
(dolist (face '((red . red) (lred . red) (dred . red) (red-alt . red)
                (maroon . red) (lmaroon . red) (dmaroon . red)
                (orange . orange) (lorange . orange) (dorange . orange)
                (yellow . yellow) (lyellow . yellow) (dyellow . yellow)
                (green . green) (lgreen . green) (dgreen . green)
                (cyan . cyan) (cyan-alt . cyan) (lcyan . cyan) (dcyan . cyan)
                (blue . blue) (blue-alt . blue) (lblue . blue) (dblue . blue)
                (purple . magenta) (purple-alt . magenta) (lpurple . magenta) (dpurple . magenta)
                (pink . magenta) (lpink . magenta) (dpink . magenta)
                (silver . dim) (lsilver . dim) (dsilver . dim)))
  (custom-declare-face (intern (format "nerd-icons-%s" (car face)))
                       `((t :inherit ,(intern (format "romacs-icons-%s" (cdr face)))))
                       (format "nerd-icons' %s: `romacs-icons-%s'." (car face) (cdr face))
                       :group 'nerd-icons-faces))

(defvar nerd-icons-extension-icon-alist nil
  "Extra file-extension icon overrides, (EXT FN ICON-NAME . ARGS), checked
before `romacs-icons-file-extensions'.")

(defvar nerd-icons-regexp-icon-alist nil
  "Extra file-name regexp icon overrides, (REGEXP FN ICON-NAME . ARGS),
checked before `romacs-icons-file-names'.")

(defvar nerd-icons-dir-icon-alist nil
  "Extra directory-name regexp icon overrides, (REGEXP FN ICON-NAME . ARGS),
checked before `romacs-icons-directories'.")

(defvar nerd-icons-mode-icon-alist nil
  "Extra major-mode icon overrides, (MODE FN ICON-NAME . ARGS), checked
before `romacs-icons-modes'.")

(defvar nerd-icons-url-alist nil
  "Extra URL regexp icon overrides, (REGEXP FN ICON-NAME . ARGS), checked
by `nerd-icons-icon-for-url'.")

;;;; Icons

(defun nerd-icons--apply (spec overrides)
  "Call SPEC, (FN ICON-NAME . ARGS), with OVERRIDES taking precedence."
  (apply (car spec) (cadr spec) (append overrides (cddr spec))))

(defun nerd-icons--match (text alist)
  "First entry's spec in ALIST whose regexp matches TEXT, ignoring case."
  (let ((case-fold-search t))
    (cl-loop for (regexp . spec) in alist
             when (string-match-p regexp text) return spec)))

(defun nerd-icons--propertize (text face args)
  "TEXT, a glyph, in FACE and at ARGS' :height, as nerd-icons gives an icon."
  (let* ((height (* nerd-icons-scale-factor (or (plist-get args :height) 1.0)))
         (spec (append (and nerd-icons-color-icons face (list :inherit face))
                       (and (/= height 1.0) (list :height height)))))
    (propertize text 'face spec 'font-lock-face spec 'rear-nonsticky t)))

(defun nerd-icons--glyph (name args)
  "The glyph NAME, with ARGS' :face and :height; \"\" while icons are off."
  (let ((code (romacs-icons-glyph name)))
    (unless code
      (error "Unable to find icon with name `%s'" name))
    (if (romacs-icons-p)
        (nerd-icons--propertize (string code) (plist-get args :face) args)
      "")))

(defun nerd-icons--romacs (icon args)
  "ICON, a Romacs icon, with ARGS' :face for its own hue and ARGS' :height;
\"\" for none."
  (if (not icon)
      ""
    (let ((own (get-text-property 0 'face icon)))
      (nerd-icons--propertize (substring-no-properties icon)
                              (or (plist-get args :face) (and (consp own) (car own)))
                              args))))

(defun nerd-icons-icon-for-file (file &rest arg-overrides)
  "FILE's icon, with ARG-OVERRIDES' :face and :height."
  (let* ((name (file-name-nondirectory file))
         (ext (and nerd-icons-extension-icon-alist (file-name-extension name)))
         (spec (or (and nerd-icons-regexp-icon-alist (nerd-icons--match name nerd-icons-regexp-icon-alist))
                   (and ext (cdr (assoc (downcase ext) nerd-icons-extension-icon-alist))))))
    (if spec
        (nerd-icons--apply spec arg-overrides)
      (nerd-icons--romacs (romacs-icons-for-file file) arg-overrides))))

(defun nerd-icons-icon-for-dir (dir &rest arg-overrides)
  "DIR's icon, with ARG-OVERRIDES' :face and :height."
  (let* ((dir (or dir default-directory "/"))
         (spec (and nerd-icons-dir-icon-alist
                    (nerd-icons--match (file-name-nondirectory (directory-file-name dir))
                                       nerd-icons-dir-icon-alist))))
    (if spec
        (nerd-icons--apply spec arg-overrides)
      (nerd-icons--romacs (romacs-icons-for-directory dir) arg-overrides))))

(defun nerd-icons-icon-for-extension (ext &rest arg-overrides)
  "The icon of files with extension EXT, with ARG-OVERRIDES' :face and :height."
  (let ((spec (and ext nerd-icons-extension-icon-alist
                   (cdr (assoc (downcase ext) nerd-icons-extension-icon-alist)))))
    (if spec
        (nerd-icons--apply spec arg-overrides)
      (nerd-icons--romacs (if ext (romacs-icons-for-file (concat "_." ext)) (romacs-icons-for-kind 'file))
                          arg-overrides))))

(defun nerd-icons-icon-for-mode (mode &rest arg-overrides)
  "MODE's icon, else a file's, with ARG-OVERRIDES' :face and :height."
  (let ((spec (and nerd-icons-mode-icon-alist
                   (cdr (cl-some (lambda (m) (assq m nerd-icons-mode-icon-alist))
                                 (derived-mode-all-parents mode))))))
    (if spec
        (nerd-icons--apply spec arg-overrides)
      (nerd-icons--romacs (or (romacs-icons-for-mode mode) (romacs-icons-for-kind 'file)) arg-overrides))))

(defun nerd-icons-icon-for-buffer (&rest arg-overrides)
  "The current buffer's icon, with ARG-OVERRIDES' :face and :height."
  (let* ((file (buffer-file-name))
         (name (and file (file-name-nondirectory file)))
         (ext (and name nerd-icons-extension-icon-alist (file-name-extension name)))
         (spec (or (and name nerd-icons-regexp-icon-alist
                        (nerd-icons--match name nerd-icons-regexp-icon-alist))
                   (and ext (cdr (assoc (downcase ext) nerd-icons-extension-icon-alist)))))
         (file-icon (and (not spec) name (romacs-icons-p)
                         (romacs-icons--file name (romacs-icons--index)))))
    (cond (spec (nerd-icons--apply spec arg-overrides))
          (file-icon (nerd-icons--romacs file-icon arg-overrides))
          (t (apply #'nerd-icons-icon-for-mode major-mode arg-overrides)))))

(defun nerd-icons-icon-for-url (url &rest arg-overrides)
  "URL's icon from `nerd-icons-url-alist', else a web page's, with
ARG-OVERRIDES' :face and :height."
  (let ((spec (and url nerd-icons-url-alist (nerd-icons--match url nerd-icons-url-alist))))
    (if spec
        (nerd-icons--apply spec arg-overrides)
      (nerd-icons--glyph "nf-md-web" arg-overrides))))

(defun nerd-icons-dir-is-submodule (dir)
  "Whether DIR is a Git submodule's, or a linked worktree's: its .git is a file."
  (file-regular-p (expand-file-name ".git" dir)))

;;;; Glyph sets

(defvar nerd-icons-glyph-sets nil
  "The glyph sets, each a function `nerd-icons-SET'.")

(defvar nerd-icons--set-prefixes
  '((ipsicon "nf-iec-") (octicon "nf-oct-") (pomicon "nf-pom-") (powerline "nf-pl-" "nf-ple-")
    (faicon "nf-fa-" "nf-fae-") (wicon "nf-weather-") (sucicon "nf-seti-" "nf-custom-") (devicon "nf-dev-")
    (codicon "nf-cod-") (flicon "nf-linux-") (mdicon "nf-md-"))
  "Each glyph set's names' prefixes.")

;; Names the macro below makes at expansion.
(eval-and-compile
  (defun nerd-icons--function-name (name)
    "The function of glyph set NAME."
    (intern (concat "nerd-icons-" (symbol-name name))))

  (defun nerd-icons--family-name (name)
    "The function naming glyph set NAME's family."
    (intern (concat "nerd-icons-" (symbol-name name) "-family")))

  (defun nerd-icons--glyph-set-name (name)
    "The function naming glyph set NAME."
    (intern (concat "nerd-icons-" (symbol-name name) "-glyph-set")))

  (defun nerd-icons--insert-function-name (name)
    "The command inserting a glyph of set NAME."
    (intern (concat "nerd-icons-insert-" (symbol-name name)))))

(defmacro nerd-icons-define-icon (name _alist _family glyph-set)
  "Define glyph set NAME, called GLYPH-SET: `nerd-icons-NAME' and its kin."
  `(progn
     (add-to-list 'nerd-icons-glyph-sets ',name)
     (defun ,(nerd-icons--function-name name) (icon-name &rest args)
       ,(format "The %s glyph ICON-NAME, with ARGS' :face and :height." glyph-set)
       (nerd-icons--glyph icon-name args))
     (defun ,(nerd-icons--family-name name) () nerd-icons-font-family)
     (defun ,(nerd-icons--glyph-set-name name) () ,glyph-set)
     (defun ,(nerd-icons--insert-function-name name) (&optional arg)
       ,(format "Insert a %s glyph; with ARG, as an icon." glyph-set)
       (interactive "P")
       (nerd-icons-insert arg ',name))))

(nerd-icons-define-icon ipsicon nil nil "IEC Power Symbols")
(nerd-icons-define-icon octicon nil nil "Octicons")
(nerd-icons-define-icon pomicon nil nil "Pomicons")
(nerd-icons-define-icon powerline nil nil "Powerline Symbols")
(nerd-icons-define-icon faicon nil nil "Font Awesome")
(nerd-icons-define-icon wicon nil nil "Weather")
(nerd-icons-define-icon sucicon nil nil "Seti-UI + Custom")
(nerd-icons-define-icon devicon nil nil "Devicons")
(nerd-icons-define-icon codicon nil nil "Codicons")
(nerd-icons-define-icon flicon nil nil "Font Logos")
(nerd-icons-define-icon mdicon nil nil "Material Design Icons")

(defun nerd-icons-insert (&optional arg glyph-set)
  "Insert a glyph, read with completion; with ARG, as an icon in its face.
GLYPH-SET limits the glyphs to that set's."
  (interactive "P")
  (let* ((names (if glyph-set
                    (mapcan #'romacs-icons-glyph-names (cdr (assq glyph-set nerd-icons--set-prefixes)))
                  (romacs-icons-glyph-names)))
         (name (completing-read "Icon: " (lambda (string predicate action)
                                           (if (eq action 'metadata)
                                               '(metadata (category . romacs-icon)
                                                          (affixation-function . romacs-icons--affixate-glyphs))
                                             (complete-with-action action names string predicate)))
                                nil t)))
    (insert (if arg (nerd-icons--glyph name nil)
              (string (or (romacs-icons-glyph name) (user-error "No glyph named %s" name)))))))

(defun nerd-icons-install-fonts (&optional _pfx)
  "Nothing to install: Romacs Icons is built into Romacs."
  (interactive)
  (message "Romacs Icons, built into Romacs, draws nerd-icons' glyphs"))

(defun nerd-icons-set-font (&optional _font-family _frame)
  "Nothing to set: Romacs draws every icon in Romacs Icons."
  nil)

(provide 'nerd-icons)
;;; nerd-icons.el ends here

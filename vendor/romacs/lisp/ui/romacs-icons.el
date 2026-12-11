;;; romacs-icons.el --- Romacs's icons: characters of its own font  -*- lexical-binding: t -*-
;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:
;; An icon is a character of Romacs Icons (RomacsIcons.ttf, which
;; crates/romacs-icon-font builds from Symbols Nerd Font, assets/icons):
;; a glyph at its Nerd Fonts codepoint in a Private Use Area, under its
;; Nerd Fonts name (`romacs-icons-glyph', `romacs-icons-glyph-names').
;; The GUI host makes the font a Fontconfig application font at startup,
;; and the layout draws every Private Use character from it first, in
;; one column, so an icon is text in any face: `format-mode-line'
;; returns it, the glyph atlas caches it.
;;
;; `romacs-icon' gives a role's icon (`romacs-icons-roles': modified,
;; branch, ...), for the mode line and the agents.  `romacs-icons-for-file',
;; `-for-directory', `-for-mode' and `-for-buffer' give a file's, a
;; directory's, a mode's and a buffer's, from the tables in
;; romacs-icons-tables.el; `romacs-icons-for-completion' a completion
;; candidate's.  romacs-icons-surfaces.el shows them in dired and ibuffer,
;; romacs-complete.el in completion; lisp/ui/nerd-icons.el is nerd-icons'
;; API over them.
;;
;; `romacs-icons-mode' is the one switch: off, no icon shows.  Where the
;; font is not there (`--batch', a stripped install) or
;; `romacs-icons-source' is `text', `romacs-icon' gives the role's Unicode
;; symbol instead, and with `romacs-icons-ascii' its ASCII character; the
;; places icons show in show none.  ledger/divergences VM2-MODE-LINE.

;;; Code:

(require 'cl-lib)

(defgroup romacs-icons nil
  "Romacs's icons."
  :group 'faces
  :prefix "romacs-icons-")

(require 'romacs-icons-tables)

;;;; Faces

(defface romacs-icon '((t))
  "Icons, over the face of the text they are in.")

(defface romacs-icons-red
  '((((background light)) :inherit romacs-icon :foreground "#b5372f")
    (t :inherit romacs-icon :foreground "#e06c75"))
  "Red icons: Ruby, Git, Java, HTML.")

(defface romacs-icons-orange
  '((((background light)) :inherit romacs-icon :foreground "#a85f0e")
    (t :inherit romacs-icon :foreground "#d19a66"))
  "Orange icons: Rust, Makefiles, archives.")

(defface romacs-icons-yellow
  '((((background light)) :inherit romacs-icon :foreground "#8a6d00")
    (t :inherit romacs-icon :foreground "#e5c07b"))
  "Yellow icons: JavaScript, Python's, settings.")

(defface romacs-icons-green
  '((((background light)) :inherit romacs-icon :foreground "#2e7d32")
    (t :inherit romacs-icon :foreground "#98c379"))
  "Green icons: Vue, shells' configs, spreadsheets.")

(defface romacs-icons-cyan
  '((((background light)) :inherit romacs-icon :foreground "#00838f")
    (t :inherit romacs-icon :foreground "#56b6c2"))
  "Cyan icons: Go, Docker, links.")

(defface romacs-icons-blue
  '((((background light)) :inherit romacs-icon :foreground "#1e5fb4")
    (t :inherit romacs-icon :foreground "#61afef"))
  "Blue icons: C, TypeScript, Nix, directories.")

(defface romacs-icons-magenta
  '((((background light)) :inherit romacs-icon :foreground "#8e3ba8")
    (t :inherit romacs-icon :foreground "#c678dd"))
  "Magenta icons: Emacs Lisp, Haskell, shell scripts.")

(defface romacs-icons-dim
  '((((background light)) :inherit romacs-icon :foreground "#6b6f76")
    (t :inherit romacs-icon :foreground "#7f848e"))
  "Quiet icons: plain files, dotfiles, generated files.")

;;;; The switch

(defvar romacs-icons-refresh-hook nil
  "Run when where icons show changes: `romacs-icons-mode' toggled,
`romacs-icons-surfaces' set.")

(define-minor-mode romacs-icons-mode
  "Show icons: beside files, buffers and modes, in the mode line, in
completion.  Off, no icon shows anywhere; `romacs-icons-surfaces' turns
off one place's."
  :global t
  :init-value t
  (run-hooks 'romacs-icons-refresh-hook))

(defcustom romacs-icons-surfaces '(dired ibuffer completion vc)
  "The places icons show in while `romacs-icons-mode' is on: `dired',
beside each file; `ibuffer', beside each buffer; `completion', beside
files, buffers and modes as completion offers them; `vc', in the views of
version control (change views, branches, worktrees)."
  :type '(set (const dired) (const ibuffer) (const completion) (const vc))
  :set (lambda (symbol value)
         (set-default symbol value)
         (run-hooks 'romacs-icons-refresh-hook)))

(defcustom romacs-icons-source 'romacs
  "Where icons come from: `romacs', Romacs Icons where the font is there,
else each role's Unicode symbol; `text', always the symbol."
  :type '(choice (const romacs) (const text))
  :set (lambda (symbol value)
         (set-default symbol value)
         (run-hooks 'romacs-icons-refresh-hook)))

(defcustom romacs-icons-ascii nil
  "Non-nil to show each icon as its ASCII character, or nothing."
  :type 'boolean
  :set (lambda (symbol value)
         (set-default symbol value)
         (run-hooks 'romacs-icons-refresh-hook)))

(defvar romacs-icons--font 'unknown
  "Whether Romacs Icons is there, once a graphic display answered.")

(defun romacs-icons-font-p ()
  "Whether Romacs Icons can draw icons here."
  (when (eq romacs-icons--font 'unknown)
    (when (display-graphic-p)
      (setq romacs-icons--font (and (find-font (font-spec :family "Romacs Icons")) t))))
  (eq romacs-icons--font t))

(defun romacs-icons-p (&optional surface)
  "Whether icons show, as glyphs of Romacs Icons: `romacs-icons-mode' on,
the font there and wanted; with SURFACE, in that place of
`romacs-icons-surfaces' too."
  (and romacs-icons-mode (eq romacs-icons-source 'romacs) (not romacs-icons-ascii)
       (or (null surface) (memq surface romacs-icons-surfaces))
       (romacs-icons-font-p)))

;;;; Roles

(defvar romacs-icons-alist nil
  "Each role's icon as the pane headers read it: (NAME CODEPOINT TEXT ASCII),
`romacs-icons-roles' with each glyph as its codepoint
\(crates/romacs-vm/src/pane_header/).")

(defun romacs-icons--codepoint (glyph)
  "GLYPH's codepoint: GLYPH a character, or a glyph's Nerd Fonts name; nil
for a name Romacs Icons lacks."
  (if (characterp glyph) glyph (romacs-icons-glyph glyph)))

(defcustom romacs-icons-roles
  '((modified "nf-md-content_save_edit" "●" "*") (saved "nf-md-content_save_outline" "○" "-")
    (read-only "nf-md-lock" "⊘" "%") (remote "nf-md-earth" "⊕" "@")
    (narrow "nf-md-unfold_less_horizontal" "⧖" "N") (branch "nf-dev-git_branch" "⎇" "~")
    (tag "nf-md-tag_outline" "⌗" "#") (commit "nf-oct-git_commit" "●" "o") (error "nf-md-alert_circle_outline" "✖" "!")
    (warning "nf-md-alert_outline" "⚠" "!") (note "nf-md-information_outline" "ⓘ" "i")
    (check "nf-md-check_circle_outline" "✔" "+") (lsp "nf-oct-rocket" "⇄" "L")
    (process "nf-oct-gear" "⚙" "&") (agent "nf-md-robot" "◉" "A")
    (record "nf-md-record_rec" "⏺" "R") (overwrite "nf-md-pencil_box_outline" "⌧" "O")
    (search "nf-md-magnify" "⌕" "/") (region "nf-md-selection" "▭" "=")
    (keyboard "nf-md-keyboard_outline" "⌨" "K") (clock "nf-md-clock_outline" "◷" "T")
    (missing "nf-md-cancel" "⊘" "!") (vc-edited "nf-dev-git_compare" "±" "*")
    (vc-conflict "nf-oct-alert" "⚠" "!") (worktree "nf-oct-file_directory_fill" "▣" "W") (vc-untracked "nf-md-file_plus_outline" "+" "+")
    (vc-branch "nf-oct-git_branch" "⎇" "~") (vc-agent "nf-oct-sparkle_fill" "✦" "A")
    (vc-modified "nf-oct-dot_fill" "●" "*") (vc-ahead "nf-oct-arrow_up" "+" "+")
    (vc-behind "nf-oct-arrow_down" "-" "-")
    (vc-settled "nf-oct-check_circle" "≡" "=")
    (vc-stash "nf-md-archive_outline" "≡" "$") (vc-push "nf-md-tray_arrow_up" "↑" "^")
    (vc-pull "nf-md-tray_arrow_down" "↓" "v")
    (mail-inbox "nf-md-inbox_outline" "▣" "I") (mail-unread "nf-cod-circle_filled" "●" "*")
    (mail-flag "nf-md-flag" "⚑" "F") (mail-attach "nf-fa-paperclip" "‡" "@")
    (mail-replied "nf-md-reply" "↩" "R")
    (mail-spam "nf-md-alert_octagon_outline" "⊘" "!") (mail-sent "nf-md-send_outline" "→" ">")
    (mail-draft "nf-md-file_edit_outline" "✎" "D") (mail-today "nf-md-calendar_today" "◷" "T")
    (mail-all "nf-md-tray_full" "▤" "*") (mail-encrypted "nf-md-lock_outline" "⊘" "E")
    (mail-signed "nf-md-shield_check_outline" "✔" "S")
    ;; Modes', which show nothing without the font.
    (lisp "nf-custom-emacs" nil nil) (rust "nf-dev-rust" nil nil) (c "nf-custom-c" nil nil)
    (python "nf-dev-python" nil nil) (shell "nf-dev-terminal" nil nil)
    (text "nf-md-file_document_outline" nil nil) (org "nf-custom-orgmode" nil nil)
    (markdown "nf-oct-markdown" nil nil) (dired "nf-md-folder_outline" nil nil)
    (mail "nf-md-email_outline" nil nil) (chat "nf-md-chat" nil nil) (term "nf-md-console" nil nil)
    (web "nf-md-web" nil nil) (image "nf-md-image_outline" nil nil)
    (scratch "nf-md-note_text_outline" nil nil) (help "nf-md-help_circle_outline" nil nil)
    (default "nf-md-file_outline" nil nil) (javascript "nf-dev-javascript" nil nil)
    (typescript "nf-dev-typescript" nil nil) (go "nf-dev-go" nil nil) (java "nf-dev-java" nil nil)
    (nix "nf-dev-nixos" nil nil) (haskell "nf-dev-haskell" nil nil) (json "nf-md-code_json" nil nil)
    (html "nf-dev-html5" nil nil) (css "nf-dev-css3" nil nil) (lua "nf-dev-lua" nil nil)
    (conf "nf-md-cog_outline" nil nil) (data "nf-md-code_braces" nil nil)
    (calendar "nf-md-calendar_outline" nil nil) (info "nf-md-book_open_outline" nil nil)
    (database "nf-md-database_outline" nil nil)
    (board "nf-md-view_dashboard_outline" nil nil) (compose "nf-md-pencil_outline" nil nil)
    (history "nf-md-history" nil nil) (limits "nf-md-gauge" nil nil)
    (document "nf-md-book_open_page_variant" nil nil) (pass "nf-md-shield_key_outline" nil nil)
    (model "nf-md-cube_outline" nil nil) (shader "nf-fa-paint_brush" nil nil)
    (live "nf-fa-bolt" nil nil) (gnosis "nf-md-brain" nil nil)
    (study "nf-md-cards_outline" nil nil)
    ;; Romacs's own R, for a buffer no mode icon names.
    (romacs #xFE038 nil nil))
  "Each role's icon: (NAME GLYPH TEXT ASCII), GLYPH a glyph's Nerd Fonts
name in Romacs Icons (`romacs-icons-insert' lists them) or a character,
TEXT the Unicode symbol shown without that font and ASCII the character
shown with `romacs-icons-ascii'; a mode's icon has neither and shows
nothing without the font.  Set it with `setopt'."
  :type '(repeat (list symbol (choice string character)
                       (choice (const nil) string) (choice (const nil) string)))
  :set (lambda (symbol roles)
         (set-default symbol roles)
         (setq romacs-icons-alist
               (mapcar (lambda (role) (cons (car role) (cons (romacs-icons--codepoint (nth 1 role)) (nthcdr 2 role))))
                       roles))))

(defun romacs-icon (name &optional face)
  "The icon of role NAME (`romacs-icons-roles') as a string in FACE, or nil
where it has none here."
  (when-let* ((entry (assq name romacs-icons-alist))
              (text (cond (romacs-icons-ascii (nth 3 entry))
                          ((and (nth 1 entry) (romacs-icons-p)) (string (nth 1 entry)))
                          (t (nth 2 entry)))))
    (propertize text 'face (if face (list face 'romacs-icon) 'romacs-icon))))

;;;; Files, directories, modes and buffers

(defcustom romacs-icons-kinds
  '((file "nf-md-file_outline" romacs-icons-dim)
    (dotfile "nf-oct-gear" romacs-icons-dim)
    (directory "nf-custom-folder_oct" romacs-icons-blue)
    (symlink "nf-cod-file_symlink_file" romacs-icons-cyan))
  "Icons for what no table names: (KIND GLYPH FACE), a file, a file whose
name begins with a dot, a directory and a symbolic link."
  :type '(repeat (list symbol string (choice (const nil) face))))

(defvar romacs-icons--index nil
  "The tables' icons, indexed: (TABLES . INDEX), TABLES the values of the
tables INDEX was built from (`romacs-icons--tables').")

(defun romacs-icons--tables ()
  "The tables icons are picked from, in `romacs-icons--index' order."
  (list romacs-icons-file-names romacs-icons-file-prefixes romacs-icons-file-suffixes
        romacs-icons-file-extensions romacs-icons-directories romacs-icons-modes romacs-icons-kinds))

(defun romacs-icons--string (row)
  "ROW's icon, (KEY GLYPH FACE) as a string, or nil for a glyph Romacs Icons lacks."
  (when-let* ((code (romacs-icons--codepoint (nth 1 row))))
    (propertize (string code) 'face (if (nth 2 row) (list (nth 2 row) 'romacs-icon) 'romacs-icon))))

(defun romacs-icons--hash (rows test)
  "ROWS' icons by key, compared with TEST; the first row for a key wins."
  (let ((table (make-hash-table :test test :size (length rows))))
    (dolist (row rows table)
      (let ((key (if (stringp (car row)) (downcase (car row)) (car row))))
        (unless (gethash key table)
          (puthash key (romacs-icons--string row) table))))))

(defun romacs-icons--affixes (rows last)
  "ROWS' (KEY . ICON) by KEY's first character, or with LAST its last,
the longest KEY first."
  (let ((table (make-hash-table)))
    (dolist (row (reverse rows))
      (let ((key (downcase (car row))))
        (when (> (length key) 0)
          (push (cons key (romacs-icons--string row))
                (gethash (aref key (if last (1- (length key)) 0)) table)))))
    (maphash (lambda (char entries)
               (puthash char (sort entries (lambda (a b) (> (length (car a)) (length (car b))))) table))
             table)
    table))

(defun romacs-icons--index ()
  "The tables' icons, indexed as a plist, built again once a table changed."
  (let ((tables (romacs-icons--tables)))
    (unless (and romacs-icons--index (cl-every #'eq tables (car romacs-icons--index)))
      (setq romacs-icons--index
            (cons tables
                  (list :names (romacs-icons--hash romacs-icons-file-names 'equal)
                        :prefixes (romacs-icons--affixes romacs-icons-file-prefixes nil)
                        :suffixes (romacs-icons--affixes romacs-icons-file-suffixes t)
                        :extensions (romacs-icons--hash romacs-icons-file-extensions 'equal)
                        :directories (romacs-icons--hash romacs-icons-directories 'equal)
                        :modes (romacs-icons--hash romacs-icons-modes 'eq)
                        :kinds (romacs-icons--hash romacs-icons-kinds 'eq)
                        :by-mode (make-hash-table :test 'eq)
                        :dired-props (make-hash-table :test 'eq)))))
    (cdr romacs-icons--index)))

(defun romacs-icons--affix (key entries test)
  "The icon of the first of ENTRIES, (AFFIX . ICON), whose AFFIX KEY has by TEST."
  (let (found)
    (while (and entries (not found))
      (when (funcall test (caar entries) key)
        (setq found (cdar entries)))
      (setq entries (cdr entries)))
    found))

(defun romacs-icons--extension (name)
  "Bare file NAME's extension after its last dot (ignoring a leading dot), or nil."
  (let ((i (1- (length name))) found)
    (while (and (> i 0) (not found))
      (if (= (aref name i) ?.)
          (setq found (substring name (1+ i)))
        (setq i (1- i))))
    found))

(defun romacs-icons--file (name index)
  "The icon INDEX's tables give the file NAME, without its directory, or nil."
  (let* ((key (downcase name)) (length (length key)))
    (and (> length 0)
         (or (gethash key (plist-get index :names))
             (when-let* ((entries (gethash (aref key 0) (plist-get index :prefixes))))
               (romacs-icons--affix key entries #'string-prefix-p))
             (when-let* ((entries (gethash (aref key (1- length)) (plist-get index :suffixes))))
               (romacs-icons--affix key entries #'string-suffix-p))
             (when-let* ((extension (romacs-icons--extension key)))
               (gethash extension (plist-get index :extensions)))))))

(defun romacs-icons--mode (mode index)
  "The icon of MODE or of its nearest parent INDEX names, or nil."
  (let* ((cache (plist-get index :by-mode))
         (found (gethash mode cache 'unknown)))
    (when (eq found 'unknown)
      (let ((modes (plist-get index :modes)))
        (setq found (cl-some (lambda (m) (gethash m modes)) (derived-mode-all-parents mode))))
      ;; A mode not loaded yet has no parents to know.
      (when (or found (not (autoloadp (symbol-function mode))))
        (puthash mode found cache)))
    found))

(defun romacs-icons-for-kind (kind)
  "The icon of KIND, `file', `dotfile', `directory' or `symlink'
\(`romacs-icons-kinds'), or nil when Romacs Icons does not show
\(`romacs-icons-p')."
  (when (romacs-icons-p)
    (gethash kind (plist-get (romacs-icons--index) :kinds))))

(defun romacs-icons--file-or-kind (name index)
  "The icon INDEX gives the bare file NAME, else a dotfile's or file's."
  (or (romacs-icons--file name index)
      (gethash (if (string-prefix-p "." name) 'dotfile 'file) (plist-get index :kinds))))

(defun romacs-icons--directory (name index)
  "The icon INDEX gives the bare directory NAME, else a directory's."
  (or (gethash (downcase name) (plist-get index :directories))
      (gethash 'directory (plist-get index :kinds))))

(defun romacs-icons-for-file (file)
  "FILE's icon, by its name (`romacs-icons-file-names' and the tables after
it), or nil when Romacs Icons does not show (`romacs-icons-p')."
  (when (romacs-icons-p)
    (romacs-icons--file-or-kind (file-name-nondirectory file) (romacs-icons--index))))

(defun romacs-icons-for-directory (directory)
  "DIRECTORY's icon, by its name (`romacs-icons-directories'), or nil when
Romacs Icons does not show (`romacs-icons-p')."
  (when (romacs-icons-p)
    (romacs-icons--directory (file-name-nondirectory (directory-file-name directory))
                             (romacs-icons--index))))

(defun romacs-icons-for-mode (mode)
  "MODE's icon, or its nearest parent's (`romacs-icons-modes'); nil where
none has one or when Romacs Icons does not show (`romacs-icons-p')."
  (when (romacs-icons-p)
    (romacs-icons--mode mode (romacs-icons--index))))

(defun romacs-icons-for-buffer (&optional buffer)
  "BUFFER's icon: its file's where a table names the file, else its major
mode's, else a file's; nil when Romacs Icons does not show (`romacs-icons-p')."
  (when (romacs-icons-p)
    (let ((index (romacs-icons--index))
          (file (buffer-file-name buffer)))
      (or (and file (romacs-icons--file (file-name-nondirectory file) index))
          (romacs-icons--mode (buffer-local-value 'major-mode (or buffer (current-buffer))) index)
          (gethash 'file (plist-get index :kinds))))))

(defun romacs-icons-for-completion (category candidate)
  "What goes before CANDIDATE, of completion CATEGORY: its icon and a space,
two spaces for a candidate of a category with icons that has none, nil
for a category without icons.  A file's, a directory's, a buffer's, a
major mode command's."
  (when (eq category 'multi-category)
    (when-let* ((real (get-text-property 0 'multi-category candidate)))
      (setq category (car real) candidate (cdr real))))
  (when-let* ((icon (and (romacs-icons-p)
                         (pcase category
                           ((or 'file 'project-file 'recentf)
                            (if (string-suffix-p "/" candidate)
                                (romacs-icons-for-directory candidate)
                              (romacs-icons-for-file candidate)))
                           ((or 'buffer 'project-buffer)
                            (if-let* ((buffer (get-buffer candidate))) (romacs-icons-for-buffer buffer) ""))
                           ('command
                            (let ((symbol (intern-soft candidate)))
                              (or (and symbol (romacs-icons-for-mode symbol)) "")))))))
    (if (equal icon "") "  " (concat icon " "))))

;;;; Glyphs by name

(defun romacs-icons--affixate-glyphs (names)
  "NAMES of glyphs, each with its glyph before it."
  (mapcar (lambda (name) (list name (concat (string (romacs-icons-glyph name)) " ") "")) names))

(defun romacs-icons-insert (name)
  "Insert the glyph of Romacs Icons named NAME, read with completion over
every glyph's Nerd Fonts name."
  (interactive
   (let ((names (romacs-icons-glyph-names)))
     (list (completing-read "Icon: " (lambda (string predicate action)
                                       (if (eq action 'metadata)
                                           '(metadata (category . romacs-icon)
                                                      (affixation-function . romacs-icons--affixate-glyphs))
                                         (complete-with-action action names string predicate)))
                            nil t))))
  (insert (string (or (romacs-icons-glyph name) (user-error "No glyph named %s" name)))))

;; nerd-icons' API is built in (lisp/ui/nerd-icons.el): a package that
;; requires nerd-icons finds it, and package.el installs no copy.
(add-to-list 'package--builtin-versions '(nerd-icons 0 1 0))

(provide 'romacs-icons)
;;; romacs-icons.el ends here
